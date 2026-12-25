//! Additional CDP domains and commands:
//! - `Runtime`: `getProperties`, `addBinding`, `removeBinding`, `releaseObjectGroup`,
//!   `discardConsoleEntries`, `compileScript`, `runScript`, `globalLexicalScopeNames`
//! - `Network` / `Storage`: cookie jar commands + `Network.clearBrowserCache`
//! - `Page`: `setDocumentContent`, `getResourceTree`
//! - `Performance`: `getMetrics`
//! - `Schema`: `getDomains`
//! - `DOMStorage`: `enable`, `disable`, `getDOMStorageItems`, `setDOMStorageItem`,
//!   `removeDOMStorageItem`, `clear`

use diting::diting_net::cookies::CookieInfo;
use serde_json::{json, Value};
use url::Url;

use super::objects;
use super::params::{
    invalid_params, kinds, object, optional_boolean, optional_integer, optional_number,
    optional_string, string, texts, Kind,
};
use super::runtime::{engine_failure, side_value, value_of, words};
use super::{
    lifecycle, loader_of, local_of, now_secs, ok, page_of, page_of_mut, session_msg, side_frames,
    to_sessions, Failure, Out, SharedHub, CONTEXT_ID,
};
use crate::session::{send_command, CallOnRequest, CdpCookieOp, PageOp, SessionCommand};

/// Every page-level method routed here from `cdp/mod.rs`.
pub(super) fn handles(method: &str) -> bool {
    matches!(
        method,
        "Runtime.getProperties"
            | "Runtime.addBinding"
            | "Runtime.removeBinding"
            | "Runtime.releaseObjectGroup"
            | "Runtime.discardConsoleEntries"
            | "Runtime.globalLexicalScopeNames"
            | "Network.getCookies"
            | "Network.getAllCookies"
            | "Network.setCookie"
            | "Network.setCookies"
            | "Network.deleteCookies"
            | "Network.clearBrowserCookies"
            | "Network.clearBrowserCache"
            | "Storage.getCookies"
            | "Storage.setCookies"
            | "Storage.clearCookies"
            | "Page.setDocumentContent"
            | "Page.getResourceTree"
            | "Page.searchInResource"
            | "Performance.getMetrics"
            | "Schema.getDomains"
            | "DOMStorage.enable"
            | "DOMStorage.disable"
            | "DOMStorage.getDOMStorageItems"
            | "DOMStorage.setDOMStorageItem"
            | "DOMStorage.removeDOMStorageItem"
            | "DOMStorage.clear"
    )
}

fn parse_cookie_param(raw: &Value) -> Result<CookieInfo, Failure> {
    if !raw.is_object() {
        return Err(invalid_params());
    }
    let name = string(raw, "name")?.to_string();
    let value = string(raw, "value")?.to_string();
    let url_str = optional_string(raw, "url")?;
    let parsed_url = url_str.and_then(|u| Url::parse(u).ok());
    let domain = optional_string(raw, "domain")?
        .map(str::to_string)
        .or_else(|| {
            parsed_url
                .as_ref()
                .and_then(|u| u.host_str().map(str::to_string))
        })
        .unwrap_or_default();
    let path = optional_string(raw, "path")?
        .map(str::to_string)
        .or_else(|| {
            parsed_url.as_ref().map(|u| {
                let p = u.path();
                if p.is_empty() {
                    "/".to_string()
                } else {
                    p.to_string()
                }
            })
        })
        .unwrap_or_else(|| "/".to_string());
    let secure = optional_boolean(raw, "secure")?
        .unwrap_or_else(|| parsed_url.as_ref().is_some_and(|u| u.scheme() == "https"));
    let http_only = optional_boolean(raw, "httpOnly")?.unwrap_or(false);
    let same_site = optional_string(raw, "sameSite")?.unwrap_or("").to_string();
    let raw_expires = optional_number(raw, "expires")?.filter(|e| e.is_finite() && *e >= 0.0);
    let expires = raw_expires.map(|e| e.floor() as i64);
    let host_only = optional_boolean(raw, "hostOnly")?;
    if crate::server::validate_cookie_syntax(&name, &value, &domain, &path).is_err() {
        return Err(invalid_params());
    }
    Ok(CookieInfo {
        name,
        value,
        domain,
        path,
        secure,
        http_only,
        same_site,
        expires,
        expires_f64: raw_expires,
        host_only,
    })
}

fn parse_cookie_list(params: &Value) -> Result<Vec<CookieInfo>, Failure> {
    let arr = params
        .get("cookies")
        .and_then(Value::as_array)
        .ok_or_else(invalid_params)?;
    arr.iter().map(parse_cookie_param).collect()
}

/// Browser-level `Storage.getCookies` / `Storage.setCookies` / `Storage.clearCookies`
/// forwarded from `target::browser_method` (used by Playwright `context.*Cookies`).
pub(super) async fn browser_storage_cookies(
    hub: SharedHub,
    _client: u64,
    id: &Value,
    session: Option<&str>,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let ctx = optional_string(params, "browserContextId")?.unwrap_or(CONTEXT_ID);
    let (engines, ctx_jar) = {
        let guard = hub.lock().await;
        let engines: Vec<String> = guard
            .pages
            .values()
            .filter(|p| p.context == ctx)
            .map(|p| p.engine_session.clone())
            .collect();
        let jar = guard.contexts.jar(ctx);
        (engines, jar)
    };
    let result = match method {
        "Storage.getCookies" => {
            if let Some(jar) = ctx_jar {
                let list: Vec<Value> = jar
                    .get_all_cookies()
                    .iter()
                    .map(crate::session::to_cdp_cookie)
                    .collect();
                json!({ "cookies": list })
            } else if let Some(engine) = engines.first() {
                send_command(engine, |reply| SessionCommand::CdpCookies {
                    op: CdpCookieOp::Get {
                        urls: None,
                        all: true,
                    },
                    reply,
                })
                .await
                .map_err(|e| engine_failure(session_msg(e)))?
            } else {
                json!({ "cookies": [] })
            }
        }
        "Storage.setCookies" => {
            let cookies = parse_cookie_list(params)?;
            if let Some(jar) = ctx_jar {
                jar.set_cookies_from_cdp(cookies);
            } else {
                for engine in &engines {
                    send_command(engine, |reply| SessionCommand::CdpCookies {
                        op: CdpCookieOp::SetMany(cookies.clone()),
                        reply,
                    })
                    .await
                    .map_err(|e| engine_failure(session_msg(e)))?;
                }
            }
            json!({})
        }
        "Storage.clearCookies" => {
            if let Some(jar) = ctx_jar {
                jar.clear();
            } else {
                for engine in &engines {
                    send_command(engine, |reply| SessionCommand::CdpCookies {
                        op: CdpCookieOp::Clear,
                        reply,
                    })
                    .await
                    .map_err(|e| engine_failure(session_msg(e)))?;
                }
            }
            json!({})
        }
        _ => return Err(Failure::NotFound(method.to_string())),
    };
    Ok(Out::from_frames(vec![ok(id, session, result)]))
}

pub(super) fn binding_install_js(name_lit: &str, nonce_lit: &str) -> String {
    format!(
        "(function(){{\
            var name = {name_lit};\
            var fn = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintBinding === 'function')\
                ? globalThis.__diting_cdp.mintBinding(name, {nonce_lit})\
                : null;\
            if (typeof fn !== 'function') return;\
            globalThis[name] = fn;\
            (globalThis.__diting_bindings || (globalThis.__diting_bindings = Object.create(null)))[name] = true;\
            (globalThis.__diting_live_bindings || (globalThis.__diting_live_bindings = Object.create(null)))[name] = fn;\
        }})();"
    )
}

#[optimize(size)]
pub(super) async fn handle(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    if matches!(method, "DOMStorage.enable" | "DOMStorage.disable") {
        let mut guard = hub.lock().await;
        if let Some(slot) = guard.sessions.get_mut(session) {
            slot.dom_storage_on = method == "DOMStorage.enable";
        }
        return Ok(Out::from_frames(vec![ok(id, Some(session), json!({}))]));
    }
    if method == "Network.clearBrowserCache" {
        let (engine, ctx_cache) = {
            let guard = hub.lock().await;
            let page = page_of(&guard, session)?;
            (
                page.engine_session.clone(),
                guard.contexts.cache(&page.context),
            )
        };
        if let Some(cache) = ctx_cache {
            cache.clear();
        }
        let _ = send_command(&engine, |reply| SessionCommand::Page {
            op: crate::session::PageOp::ClearCache,
            reply,
        })
        .await;
        return Ok(Out::from_frames(vec![ok(id, Some(session), json!({}))]));
    }
    if method == "Runtime.discardConsoleEntries" {
        return Ok(Out::from_frames(vec![ok(id, Some(session), json!({}))]));
    }
    if method == "Runtime.releaseObjectGroup" {
        let group = string(params, "objectGroup")?;
        let (engine, ids) = {
            let mut guard = hub.lock().await;
            let page = page_of_mut(&mut guard, session)?;
            let key = format!("{session}:{group}");
            let ids = page.object_groups.remove(&key).unwrap_or_default();
            (page.engine_session.clone(), ids)
        };
        for object_id in ids {
            let parts = objects::handle_parts(&object_id);
            let _ = send_command(&engine, |reply| SessionCommand::ReleaseObject {
                object_id,
                parts,
                reply,
            })
            .await;
        }
        return Ok(Out::from_frames(vec![ok(id, Some(session), json!({}))]));
    }
    if method == "Schema.getDomains" {
        let domains: Vec<Value> = [
            "Accessibility",
            "Audits",
            "Browser",
            "CSS",
            "DOM",
            "DOMSnapshot",
            "DOMStorage",
            "Emulation",
            "Fetch",
            "Input",
            "Log",
            "Network",
            "Page",
            "Performance",
            "Runtime",
            "Schema",
            "Security",
            "Storage",
            "Target",
            "WebMCP",
        ]
        .into_iter()
        .map(|name| json!({ "name": name, "version": "1.3" }))
        .collect();
        return Ok(Out::from_frames(vec![ok(
            id,
            Some(session),
            json!({ "domains": domains }),
        )]));
    }

    let (engine, local, target_id) = {
        let guard = hub.lock().await;
        let local = local_of(&guard, session);
        let page = page_of(&guard, session)?;
        (page.engine_session.clone(), local, page.target_id.clone())
    };
    let mut out = Out::default();

    let (result, side) = match method {
        "Runtime.getProperties" => {
            let object_id = string(params, "objectId")?;
            let own_only = optional_boolean(params, "ownProperties")?.unwrap_or(false);
            let accessor_only =
                optional_boolean(params, "accessorPropertiesOnly")?.unwrap_or(false);
            let non_indexed_only =
                optional_boolean(params, "nonIndexedPropertiesOnly")?.unwrap_or(false);
            kinds(params, &[("generatePreview", Kind::Bool)])?;
            let declaration = format!(
                "function() {{\
                    var target = this;\
                    var ownOnly = {own_only};\
                    var accOnly = {accessor_only};\
                    var nonIdx = {non_indexed_only};\
                    var MAX_PROPS = 10000;\
                    var MAX_PROTO_HOPS = 64;\
                    var MAX_STR_CHARS = 16384;\
                    function clip(s) {{\
                        s = String(s);\
                        return s.length > MAX_STR_CHARS ? s.slice(0, MAX_STR_CHARS) : s;\
                    }}\
                    function describe(v) {{\
                        if (v === undefined) return {{ type: 'undefined' }};\
                        if (v === null) return {{ type: 'object', subtype: 'null', value: null }};\
                        var t = typeof v;\
                        if (t === 'boolean') return {{ type: 'boolean', value: v }};\
                        if (t === 'string') return {{ type: 'string', value: clip(v) }};\
                        if (t === 'number') {{\
                            if (Number.isNaN(v)) return {{ type: 'number', unserializableValue: 'NaN', description: 'NaN' }};\
                            if (v === Infinity) return {{ type: 'number', unserializableValue: 'Infinity', description: 'Infinity' }};\
                            if (v === -Infinity) return {{ type: 'number', unserializableValue: '-Infinity', description: '-Infinity' }};\
                            if (Object.is(v, -0)) return {{ type: 'number', unserializableValue: '-0', description: '-0' }};\
                            return {{ type: 'number', value: v, description: String(v) }};\
                        }}\
                        if (t === 'bigint') {{ var bs = clip(v.toString()) + 'n'; return {{ type: 'bigint', unserializableValue: bs, description: bs }}; }}\
                        if (t === 'symbol') return {{ type: 'symbol', description: clip(v) }};\
                        if (t === 'function') {{\
                            var fd = 'function () {{ [native code] }}';\
                            try {{ fd = clip(Function.prototype.toString.call(v)); }} catch (_) {{}}\
                            return {{ type: 'function', className: 'Function', description: fd }};\
                        }}\
                        var cn = 'Object';\
                        try {{ cn = (v.constructor && v.constructor.name) || 'Object'; }} catch (_) {{}}\
                        var out = {{ type: 'object', className: clip(cn), description: clip(cn) }};\
                        try {{\
                            if (Array.isArray(v)) {{ out.subtype = 'array'; out.description = 'Array(' + v.length + ')'; }}\
                            else if (v instanceof Date) {{ out.subtype = 'date'; out.description = clip(v); }}\
                            else if (v instanceof RegExp) {{ out.subtype = 'regexp'; out.description = clip(v); }}\
                            else if (v instanceof Map) {{ out.subtype = 'map'; out.description = 'Map(' + v.size + ')'; }}\
                            else if (v instanceof Set) {{ out.subtype = 'set'; out.description = 'Set(' + v.size + ')'; }}\
                            else if (v instanceof Error) {{ out.subtype = 'error'; out.description = clip(v.stack || v); }}\
                            else if (typeof Node !== 'undefined' && v instanceof Node) {{ out.subtype = 'node'; }}\
                        }} catch (_) {{}}\
                        return out;\
                    }}\
                    var result = [];\
                    var seen = Object.create(null);\
                    var seenProtos = [];\
                    var cur = target;\
                    var isOwn = true;\
                    var hops = 0;\
                    while (cur != null && hops < MAX_PROTO_HOPS && result.length < MAX_PROPS) {{\
                        if (seenProtos.indexOf(cur) !== -1) break;\
                        seenProtos.push(cur);\
                        hops++;\
                        var names = [];\
                        try {{ names = Object.getOwnPropertyNames(cur); }} catch (_) {{ break; }}\
                        for (var i = 0; i < names.length && result.length < MAX_PROPS; i++) {{\
                            var k = names[i];\
                            if (seen[k]) continue;\
                            if (nonIdx && /^(0|[1-9][0-9]*)$/.test(k)) continue;\
                            var d;\
                            try {{ d = Object.getOwnPropertyDescriptor(cur, k); }} catch (_) {{ continue; }}\
                            if (!d) continue;\
                            var isAcc = ('get' in d || 'set' in d);\
                            if (accOnly && !isAcc) continue;\
                            seen[k] = 1;\
                            var entry = {{\
                                name: k,\
                                configurable: !!d.configurable,\
                                enumerable: !!d.enumerable,\
                                isOwn: isOwn\
                            }};\
                            if (isAcc) {{\
                                if (d.get) entry.get = describe(d.get);\
                                if (d.set) entry.set = describe(d.set);\
                            }} else {{\
                                entry.writable = !!d.writable;\
                                entry.value = describe(d.value);\
                            }}\
                            result.push(entry);\
                        }}\
                        if (ownOnly) break;\
                        try {{ cur = Object.getPrototypeOf(cur); }} catch (_) {{ break; }}\
                        isOwn = false;\
                    }}\
                    var internal = [];\
                    try {{\
                        var proto = Object.getPrototypeOf(target);\
                        internal.push({{ name: '[[Prototype]]', value: describe(proto) }});\
                    }} catch (e) {{}}\
                    return {{ result: result, internalProperties: internal }};\
                }}"
            );
            let (prop_frame, prop_iso, prop_child_inits) = {
                let guard = hub.lock().await;
                if let Ok(page) = page_of(&guard, session) {
                    let pf = page.object_frames.get(object_id).cloned();
                    let p_val = json!({ "objectId": object_id });
                    let piso = super::frames::isolated_world_info(page, &p_val);
                    let c_inits = if pf.is_some() && piso.is_none() {
                        page.init_scripts
                            .iter()
                            .map(|(_, _, eid, src)| (eid.clone(), src.clone()))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    (pf, piso, c_inits)
                } else {
                    (None, None, Vec::new())
                }
            };
            let prop_needs_bridge = prop_frame.is_some() || prop_iso.is_some();
            let wrapped_decl = match (&prop_frame, &prop_iso) {
                (cf, Some(iso)) => {
                    super::frames::wrap_call_on_for_isolated_world(cf.as_deref(), iso, &declaration)
                }
                (Some(fid), None) => {
                    super::frames::wrap_call_on_for_frame(fid, &declaration, &prop_child_inits)
                }
                (None, None) => declaration,
            };
            let (outcome, _pre, calls, write_nav) = send_command(&engine, |reply| {
                let req = CallOnRequest {
                    declaration: wrapped_decl,
                    object_id: Some(object_id.to_string()),
                    arguments: Vec::new(),
                    by_value: true,
                    await_promise: false,
                    return_by_value: false,
                    timeout_ms: None,
                    receiver: Some(objects::handle_parts(object_id)),
                    arg_ids: Vec::new(),
                };
                if prop_needs_bridge {
                    SessionCommand::CallOnPrivileged { args: req, reply }
                } else {
                    SessionCommand::CallOn { args: req, reply }
                }
            })
            .await
            .map_err(|err| engine_failure(session_msg(err)))?;
            let mut val = value_of(&outcome).map_err(words)?;
            let mut minted_oids: Vec<String> = Vec::new();
            if let Some(props) = val.get_mut("result").and_then(Value::as_array_mut) {
                let mut minted = 0usize;
                let sub_raw = "function(k){ var d = Object.getOwnPropertyDescriptor(this, k); return d && !('get' in d || 'set' in d) ? d.value : undefined; }";
                let sub_decl = match (&prop_frame, &prop_iso) {
                    (cf, Some(iso)) => {
                        super::frames::wrap_call_on_for_isolated_world(cf.as_deref(), iso, sub_raw)
                    }
                    (Some(fid), None) => {
                        super::frames::wrap_call_on_for_frame(fid, sub_raw, &prop_child_inits)
                    }
                    (None, None) => sub_raw.to_string(),
                };
                for prop in props.iter_mut() {
                    if minted >= 64 {
                        break;
                    }
                    let is_own = prop.get("isOwn").and_then(Value::as_bool).unwrap_or(false);
                    let prop_name = prop.get("name").and_then(Value::as_str).map(str::to_string);
                    let needs_id = prop.get("value").is_some_and(|v| {
                        let t = v.get("type").and_then(Value::as_str).unwrap_or("");
                        let sub = v.get("subtype").and_then(Value::as_str);
                        ((t == "object" && sub != Some("null")) || t == "function")
                            && v.get("objectId").is_none()
                    });
                    if is_own && needs_id {
                        if let Some(key) = prop_name {
                            if let Ok((sub_out, _, _, _)) = send_command(&engine, |reply| {
                                let req = CallOnRequest {
                                    declaration: sub_decl.clone(),
                                    object_id: Some(object_id.to_string()),
                                    arguments: vec![json!({ "value": key })],
                                    by_value: false,
                                    await_promise: false,
                                    return_by_value: false,
                                    timeout_ms: Some(2_000),
                                    receiver: Some(objects::handle_parts(object_id)),
                                    arg_ids: vec![None],
                                };
                                if prop_needs_bridge {
                                    SessionCommand::CallOnPrivileged { args: req, reply }
                                } else {
                                    SessionCommand::CallOn { args: req, reply }
                                }
                            })
                            .await
                            {
                                if let Some(oid) = sub_out.info.object_id {
                                    if let Some(vobj) =
                                        prop.get_mut("value").and_then(Value::as_object_mut)
                                    {
                                        vobj.insert("objectId".to_string(), json!(oid));
                                    }
                                    minted_oids.push(oid);
                                    minted += 1;
                                }
                            }
                        }
                    }
                }
            }
            if !minted_oids.is_empty() && prop_needs_bridge {
                let mut guard = hub.lock().await;
                if let Ok(page) = page_of_mut(&mut guard, session) {
                    let wid = prop_iso.as_ref().map(|i| i.id);
                    for oid in &minted_oids {
                        objects::record_object_tracking(
                            page,
                            session,
                            None,
                            prop_frame.as_deref(),
                            wid,
                            oid,
                        );
                    }
                }
            }
            (val, side_value(calls, write_nav, params))
        }
        "Runtime.addBinding" => {
            const MAX_BINDING_NAME_LEN: usize = 256;
            const MAX_BINDINGS_PER_PAGE: usize = 256;
            let name = string(params, "name")?;
            if name.is_empty() || name.len() > MAX_BINDING_NAME_LEN {
                return Err(super::params::invalid("Invalid binding name"));
            }
            let ctx_id = optional_integer(params, "executionContextId")?;
            let ctx_name = optional_string(params, "executionContextName")?
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let name_lit = serde_json::to_string(name).map_err(|e| Failure::from(e.to_string()))?;
            let ident = format!("__binding:{name}");
            enum BindMode {
                Global(String),
                MainOnly,
                ChildFrame(String),
                IsoWorlds(Vec<(i64, Option<String>)>),
            }
            let (nonce_lit, bind_mode): (String, BindMode) = {
                let mut guard = hub.lock().await;
                let page_nonce = page_of(&guard, session)
                    .map(|p| p.binding_nonce.clone())
                    .unwrap_or_default();
                let nonce_lit =
                    serde_json::to_string(&page_nonce).unwrap_or_else(|_| "\"\"".into());
                let source = binding_install_js(&name_lit, &nonce_lit);
                if let Ok(page) = page_of(&guard, session) {
                    if !page.bindings.contains_key(name)
                        && page.bindings.len() >= MAX_BINDINGS_PER_PAGE
                    {
                        return Err(Failure::from(format!(
                            "Runtime.addBinding: binding limit ({MAX_BINDINGS_PER_PAGE}) exceeded"
                        )));
                    }
                    if let Some(cid) = ctx_id {
                        if !page.worlds.iter().any(|w| w.id == cid) {
                            return Err(Failure::from("Cannot find context with specified id"));
                        }
                    }
                }
                if let Some(slot) = guard.sessions.get_mut(session) {
                    slot.bindings.insert(name.to_string());
                }
                let mode = if let Ok(page) = page_of_mut(&mut guard, session) {
                    if let Some(cid) = ctx_id {
                        let w = page.worlds.iter().find(|w| w.id == cid).cloned();
                        match w {
                            Some(w) if w.name.is_some() => {
                                page.bindings
                                    .insert(name.to_string(), (Some(w.id), w.name.clone()));
                                BindMode::IsoWorlds(vec![(w.id, w.frame_id)])
                            }
                            Some(w) if w.frame_id.is_some() => {
                                page.bindings.insert(name.to_string(), (Some(w.id), None));
                                BindMode::ChildFrame(w.frame_id.unwrap_or_default())
                            }
                            _ => {
                                page.bindings.insert(name.to_string(), (Some(cid), None));
                                BindMode::MainOnly
                            }
                        }
                    } else if let Some(wn) = ctx_name {
                        // World-name scoped binding: NEVER leak into main world
                        // `globalThis` or global `init_scripts` / `__diting_bindings`.
                        page.bindings
                            .insert(name.to_string(), (None, Some(wn.clone())));
                        let targets: Vec<(i64, Option<String>)> = page
                            .worlds
                            .iter()
                            .filter(|w| w.name.as_deref() == Some(wn.as_str()))
                            .map(|w| (w.id, w.frame_id.clone()))
                            .collect();
                        BindMode::IsoWorlds(targets)
                    } else {
                        page.bindings.insert(name.to_string(), (None, None));
                        page.init_scripts
                            .retain(|(_, _, eng_id, _)| eng_id != &ident);
                        page.init_scripts.push((
                            String::new(),
                            ident.clone(),
                            ident.clone(),
                            source.clone(),
                        ));
                        BindMode::Global(source)
                    }
                } else {
                    BindMode::Global(source)
                };
                (nonce_lit, mode)
            };
            match bind_mode {
                BindMode::IsoWorlds(targets) => {
                    for (wid, frame_id_opt) in targets {
                        let host_js = if let Some(ref fid) = frame_id_opt {
                            let fid_lit =
                                serde_json::to_string(fid).unwrap_or_else(|_| "\"\"".into());
                            format!(
                                "(function(){{ var __c = globalThis.__diting_cdp; var f = __c && __c.findIframeById && __c.findIframeById({fid_lit}); var h = f && __c.iframeHandles ? __c.iframeHandles(f, true) : null; return (h && h.win) || (f && f.contentWindow) || globalThis; }})()"
                            )
                        } else {
                            "globalThis".to_string()
                        };
                        let iso_js = format!(
                            "(function(){{\
                                {helper}\
                                var __iso = __getIsoProto({wid}, {host_js});\
                                var name = {name_lit};\
                                var fn = (globalThis.__diting_cdp && typeof globalThis.__diting_cdp.mintBinding === 'function')\
                                    ? globalThis.__diting_cdp.mintBinding(name, {nonce_lit})\
                                    : null;\
                                if (typeof fn === 'function') __iso[name] = fn;\
                            }})()",
                            helper = super::frames::ISOLATED_WORLD_HELPER,
                        );
                        let _ =
                            send_command(&engine, |reply| SessionCommand::EvalRemotePrivileged {
                                script: iso_js,
                                await_promise: false,
                                return_by_value: true,
                                timeout_ms: None,
                                reply,
                            })
                            .await;
                    }
                }
                BindMode::ChildFrame(fid) => {
                    let fid_lit = serde_json::to_string(&fid).unwrap_or_else(|_| "\"\"".into());
                    let js = format!(
                        "(function(){{\
                            var __c = globalThis.__diting_cdp;\
                            var f = __c && __c.findIframeById && __c.findIframeById({fid_lit});\
                            var h = f && __c.iframeHandles ? __c.iframeHandles(f, true) : null;\
                            var w = (h && h.win) || (f && f.contentWindow);\
                            var fn = (__c && typeof __c.mintBinding === 'function') ? __c.mintBinding({name_lit}, {nonce_lit}) : null;\
                            if (w && typeof fn === 'function') w[{name_lit}] = fn;\
                        }})()"
                    );
                    let _ = send_command(&engine, |reply| SessionCommand::EvalRemotePrivileged {
                        script: js,
                        await_promise: false,
                        return_by_value: true,
                        timeout_ms: None,
                        reply,
                    })
                    .await;
                }
                BindMode::MainOnly => {
                    let js = format!(
                        "(function(){{\
                            var __c = globalThis.__diting_cdp;\
                            var fn = (__c && typeof __c.mintBinding === 'function') ? __c.mintBinding({name_lit}, {nonce_lit}) : null;\
                            if (typeof fn === 'function') globalThis[{name_lit}] = fn;\
                        }})()"
                    );
                    let _ = send_command(&engine, |reply| SessionCommand::EvalRemotePrivileged {
                        script: js,
                        await_promise: false,
                        return_by_value: true,
                        timeout_ms: None,
                        reply,
                    })
                    .await;
                }
                BindMode::Global(source) => {
                    send_command(&engine, |reply| SessionCommand::Page {
                        op: PageOp::AddInitScript {
                            identifier: ident,
                            source,
                            run_immediately: true,
                        },
                        reply,
                    })
                    .await
                    .map_err(|err| engine_failure(session_msg(err)))?;
                }
            }
            (json!({}), None)
        }
        "Runtime.removeBinding" => {
            let name = string(params, "name")?;
            let ident = format!("__binding:{name}");
            let (still_owned, child_frame_ids) = {
                let mut guard = hub.lock().await;
                if let Some(slot) = guard.sessions.get_mut(session) {
                    slot.bindings.remove(name);
                }
                let still = guard
                    .sessions
                    .values()
                    .any(|s| s.on(&target_id) && s.bindings.contains(name));
                let mut fids = Vec::new();
                if !still {
                    if let Ok(page) = page_of_mut(&mut guard, session) {
                        page.bindings.remove(name);
                        page.init_scripts
                            .retain(|(_, _, eng_id, _)| eng_id != &ident);
                        fids = page.child_frames.iter().map(|f| f.id.clone()).collect();
                    }
                }
                (still, fids)
            };
            if !still_owned {
                let _ = send_command(&engine, |reply| SessionCommand::Page {
                    op: PageOp::RemoveInitScript { identifier: ident },
                    reply,
                })
                .await;
                let name_lit =
                    serde_json::to_string(name).map_err(|e| Failure::from(e.to_string()))?;
                let fids_lit = serde_json::to_string(&child_frame_ids)
                    .map_err(|e| Failure::from(e.to_string()))?;
                let _ = send_command(&engine, |reply| SessionCommand::EvalRemotePrivileged {
                    script: format!(
                        "(function(){{\
                            delete globalThis[{name_lit}];\
                            if (globalThis.__diting_bindings) delete globalThis.__diting_bindings[{name_lit}];\
                            if (globalThis.__diting_live_bindings) delete globalThis.__diting_live_bindings[{name_lit}];\
                            var __c = globalThis.__diting_cdp;\
                            var __gw = __c && __c.iso_worlds;\
                            if (__gw) {{ for (var __k in __gw) {{ try {{ delete __gw[__k][{name_lit}]; }} catch (e) {{}} }} }}\
                            var __fids = {fids_lit};\
                            if (__c && __c.findIframeById && __c.iframeHandles) {{\
                                for (var __i = 0; __i < __fids.length; __i++) {{\
                                    try {{\
                                        var __f = __c.findIframeById(__fids[__i]);\
                                        var __h = __f && __c.iframeHandles(__f, false);\
                                        var __w = (__h && __h.win) || (__f && __f.contentWindow);\
                                        if (__w) delete __w[{name_lit}];\
                                    }} catch (e) {{}}\
                                }}\
                            }}\
                        }})()"
                    ),
                    await_promise: false,
                    return_by_value: true,
                    timeout_ms: None,
                    reply,
                })
                .await;
            }
            (json!({}), None)
        }
        "Runtime.globalLexicalScopeNames" => {
            let _ctx_id = optional_integer(params, "executionContextId")?;
            (json!({ "names": [] }), None)
        }
        "Network.getCookies" => {
            let urls = texts(params, "urls")?.map(|v| v.into_iter().map(str::to_string).collect());
            let val = send_command(&engine, |reply| SessionCommand::CdpCookies {
                op: CdpCookieOp::Get { urls, all: false },
                reply,
            })
            .await
            .map_err(|err| engine_failure(session_msg(err)))?;
            (val, None)
        }
        "Network.getAllCookies" | "Storage.getCookies" => {
            let _ctx = optional_string(params, "browserContextId")?;
            let val = send_command(&engine, |reply| SessionCommand::CdpCookies {
                op: CdpCookieOp::Get {
                    urls: None,
                    all: true,
                },
                reply,
            })
            .await
            .map_err(|err| engine_failure(session_msg(err)))?;
            (val, None)
        }
        "Network.setCookie" => {
            let cookie = parse_cookie_param(params)?;
            let val = send_command(&engine, |reply| SessionCommand::CdpCookies {
                op: CdpCookieOp::SetOne(cookie),
                reply,
            })
            .await
            .map_err(|err| engine_failure(session_msg(err)))?;
            (val, None)
        }
        "Network.setCookies" | "Storage.setCookies" => {
            let _ctx = optional_string(params, "browserContextId")?;
            let cookies = parse_cookie_list(params)?;
            let val = send_command(&engine, |reply| SessionCommand::CdpCookies {
                op: CdpCookieOp::SetMany(cookies),
                reply,
            })
            .await
            .map_err(|err| engine_failure(session_msg(err)))?;
            (val, None)
        }
        "Network.deleteCookies" => {
            let name = string(params, "name")?.to_string();
            let url = optional_string(params, "url")?.map(str::to_string);
            let domain = optional_string(params, "domain")?.map(str::to_string);
            let path = optional_string(params, "path")?.map(str::to_string);
            let val = send_command(&engine, |reply| SessionCommand::CdpCookies {
                op: CdpCookieOp::Delete {
                    name,
                    url,
                    domain,
                    path,
                },
                reply,
            })
            .await
            .map_err(|err| engine_failure(session_msg(err)))?;
            (val, None)
        }
        "Network.clearBrowserCookies" | "Storage.clearCookies" => {
            let _ctx = optional_string(params, "browserContextId")?;
            let val = send_command(&engine, |reply| SessionCommand::CdpCookies {
                op: CdpCookieOp::Clear,
                reply,
            })
            .await
            .map_err(|err| engine_failure(session_msg(err)))?;
            (val, None)
        }
        "Page.setDocumentContent" => {
            let frame_id = string(params, "frameId")?;
            let html = string(params, "html")?;
            let is_main = frame_id == target_id;
            let has_child = if is_main {
                false
            } else {
                let guard = hub.lock().await;
                page_of(&guard, session)
                    .map(|p| p.child_frames.iter().any(|f| f.id == frame_id))
                    .unwrap_or(false)
            };
            if !is_main && !has_child {
                return Err(Failure::from("No frame for given id found"));
            }
            let base_url = {
                let guard = hub.lock().await;
                page_of(&guard, session)
                    .map(|p| p.url.clone())
                    .unwrap_or_default()
            };
            let paused_sheet = if is_main {
                diting::diting_browser::split_blocking_body_stylesheet(html, &base_url)
            } else {
                None
            };
            let initial_html = paused_sheet
                .as_ref()
                .map(|(prefix, _, _)| prefix.as_str())
                .unwrap_or(html);
            let html_lit =
                serde_json::to_string(initial_html).map_err(|e| Failure::from(e.to_string()))?;
            let set_loading = if paused_sheet.is_some() {
                "try { Object.defineProperty(document, 'readyState', { value: 'loading', configurable: true }); } catch (e) {}"
            } else {
                "try { delete document.readyState; } catch (e) {}"
            };
            let script = if is_main {
                format!(
                    "(function(){{\
                        globalThis.__diting_in_parser_mutation = true;\
                        try {{\
                            var __curDom = globalThis.__diting_cdp && globalThis.__diting_cdp.dom;\
                            if (__curDom && __curDom.reg) {{\
                                globalThis.__diting_cdp_front_next = Math.max(globalThis.__diting_cdp_front_next || 1, __curDom.reg.frontNext || 1);\
                                globalThis.__diting_cdp_backend_next = Math.max(globalThis.__diting_cdp_backend_next || 1, __curDom.reg.backendNext || 1);\
                            }}\
                            if (globalThis.__diting_cdp) globalThis.__diting_cdp.dom = null;\
                            var __old = document.documentElement;\
                            Document.prototype.open.call(document);\
                            Document.prototype.write.call(document, {html_lit});\
                            Document.prototype.close.call(document);\
                            if (__old && document.documentElement === __old) {{\
                                try {{\
                                    var __fresh = __old.cloneNode(true);\
                                    document.removeChild(__old);\
                                    document.appendChild(__fresh);\
                                }} catch (e) {{}}\
                            }}\
                            {set_loading}\
                            if (!document.title) {{\
                                var __t = document.querySelector && document.querySelector('title');\
                                if (__t && __t.textContent) document.title = __t.textContent;\
                            }}\
                            return document.title || '';\
                        }} finally {{\
                            globalThis.__diting_in_parser_mutation = false;\
                        }}\
                    }})()"
                )
            } else {
                let fid_lit =
                    serde_json::to_string(frame_id).map_err(|e| Failure::from(e.to_string()))?;
                format!(
                    "(function(){{\
                        var __c = globalThis.__diting_cdp; var f = __c && __c.findIframeById && __c.findIframeById({fid_lit});\
                        var __h = f && __c.iframeHandles ? __c.iframeHandles(f, true) : null;\
                        var d = __h && __h.doc;\
                        if (!f || !d) throw new Error('No frame for given id found');\
                        globalThis.__diting_in_parser_mutation = true;\
                        try {{\
                            Document.prototype.open.call(d);\
                            Document.prototype.write.call(d, {html_lit});\
                            Document.prototype.close.call(d);\
                        }} finally {{\
                            globalThis.__diting_in_parser_mutation = false;\
                        }}\
                        return d.title || '';\
                    }})()"
                )
            };
            let (outcome, _pre, calls, _write_nav) =
                send_command(&engine, |reply| SessionCommand::EvalRemotePrivileged {
                    script,
                    await_promise: false,
                    return_by_value: true,
                    timeout_ms: None,
                    reply,
                })
                .await
                .map_err(|err| engine_failure(session_msg(err)))?;
            let new_title = outcome
                .info
                .value
                .as_ref()
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let ts = now_secs();
            let (fid, loader, had_dom_bps) = {
                let mut guard = hub.lock().await;
                let mut destroyed_worlds: Vec<(i64, Option<String>)> = Vec::new();
                let mut dispose_iso: Vec<i64> = Vec::new();
                let (fid, loader, frame_val) = {
                    let page = page_of_mut(&mut guard, session)?;
                    if is_main {
                        page.title = new_title;
                        page.child_frames.clear();
                        page.object_frames.clear();
                        let mut dead_child_wids = Vec::new();
                        page.worlds.retain(|w| {
                            if w.frame_id.is_some() {
                                dead_child_wids.push(w.id);
                                destroyed_worlds.push((w.id, w.owner_session.clone()));
                                if w.name.is_some() {
                                    dispose_iso.push(w.id);
                                }
                                false
                            } else {
                                true
                            }
                        });
                        if !dead_child_wids.is_empty() {
                            page.object_worlds
                                .retain(|_, wid| !dead_child_wids.contains(wid));
                        }
                        let fval = super::frame_of(page);
                        (page.target_id.clone(), loader_of(page), fval)
                    } else {
                        let cf = page
                            .child_frames
                            .iter()
                            .find(|f| f.id == frame_id)
                            .cloned()
                            .ok_or_else(|| Failure::from("No frame for given id found"))?;
                        let loader = format!("{}-ldr{}", cf.id, cf.loader);
                        let fval = super::frames::child_frame_object(&cf);
                        (cf.id, loader, fval)
                    }
                };
                if !dispose_iso.is_empty() {
                    super::frames::spawn_dispose_iso_worlds(engine.clone(), dispose_iso);
                }
                for (dead, owner_sess) in destroyed_worlds {
                    to_sessions(
                        &guard,
                        &mut out,
                        local,
                        &target_id,
                        |slot| {
                            slot.runtime_on
                                && owner_sess.as_deref().is_none_or(|o| o == slot.id.as_str())
                        },
                        "Runtime.executionContextDestroyed",
                        || json!({ "executionContextId": dead, "executionContextUniqueId": super::unique_id(dead) }),
                    );
                }
                let mut had_dom_bps = false;
                if is_main {
                    for slot in guard.sessions.values_mut() {
                        if slot.on(&target_id) {
                            slot.dom_doc_published = false;
                            slot.dom_gen += 1;
                            if !slot.dom_breakpoints.is_empty() {
                                slot.dom_breakpoints.clear();
                                had_dom_bps = true;
                            }
                        }
                    }
                }
                to_sessions(
                    &guard,
                    &mut out,
                    local,
                    &target_id,
                    |slot| slot.page_on,
                    "Page.documentOpened",
                    || json!({ "frame": frame_val }),
                );
                to_sessions(
                    &guard,
                    &mut out,
                    local,
                    &target_id,
                    |slot| slot.page_on && slot.lifecycle_on,
                    "Page.lifecycleEvent",
                    || lifecycle(&fid, &loader, "init", ts),
                );
                super::page_side::navigation_console_frames(
                    &mut guard, local, &target_id, &calls, &mut out,
                );
                to_sessions(
                    &guard,
                    &mut out,
                    local,
                    &target_id,
                    |slot| slot.dom_on,
                    "DOM.documentUpdated",
                    || json!({}),
                );
                if paused_sheet.is_none() {
                    to_sessions(
                        &guard,
                        &mut out,
                        local,
                        &target_id,
                        |slot| slot.page_on,
                        "Page.domContentEventFired",
                        || json!({ "timestamp": ts }),
                    );
                    to_sessions(
                        &guard,
                        &mut out,
                        local,
                        &target_id,
                        |slot| slot.page_on && slot.lifecycle_on,
                        "Page.lifecycleEvent",
                        || lifecycle(&fid, &loader, "DOMContentLoaded", ts),
                    );
                    to_sessions(
                        &guard,
                        &mut out,
                        local,
                        &target_id,
                        |slot| slot.page_on,
                        "Page.loadEventFired",
                        || json!({ "timestamp": ts }),
                    );
                    to_sessions(
                        &guard,
                        &mut out,
                        local,
                        &target_id,
                        |slot| slot.page_on && slot.lifecycle_on,
                        "Page.lifecycleEvent",
                        || lifecycle(&fid, &loader, "load", ts),
                    );
                }
                (fid, loader, had_dom_bps)
            };
            if had_dom_bps {
                super::dom_debugger::sync_target(&hub, &target_id).await;
            }
            if let Some((_, sheet_url, tail_html)) = paused_sheet {
                spawn_body_stylesheet_resume(
                    hub.clone(),
                    target_id.clone(),
                    engine.clone(),
                    fid,
                    loader,
                    sheet_url,
                    tail_html,
                );
            }
            (json!({}), None)
        }
        "Page.searchInResource" => {
            super::resources::search_in_resource(&hub, session, &engine, &target_id, params).await?
        }
        "Page.getResourceTree" => {
            super::resources::get_resource_tree(&hub, session, &engine, params).await?
        }
        "Performance.getMetrics" => {
            let (perf_enabled, is_paused) = {
                let guard = hub.lock().await;
                let enabled = guard
                    .sessions
                    .get(session)
                    .map(|s| s.perf_enabled)
                    .unwrap_or(false);
                let paused = page_of(&guard, session)
                    .ok()
                    .and_then(|p| p.v8_inspector.as_ref())
                    .is_some_and(|(_, p)| p.load(std::sync::atomic::Ordering::SeqCst));
                (enabled, paused)
            };
            if !perf_enabled {
                return Ok(Out::from_frames(vec![ok(
                    id,
                    Some(session),
                    json!({ "metrics": [] }),
                )]));
            }
            if is_paused || crate::session::pause_eval::is_active_js(&engine) {
                let frames_count = {
                    let guard = hub.lock().await;
                    page_of(&guard, session)
                        .map(|p| (p.child_frames.len() + 1) as f64)
                        .unwrap_or(1.0)
                };
                let metrics = json!([
                    { "name": "Timestamp", "value": now_secs() },
                    { "name": "Documents", "value": 1.0 },
                    { "name": "Frames", "value": frames_count },
                    { "name": "JSEventListeners", "value": 0.0 },
                    { "name": "Nodes", "value": 1.0 },
                    { "name": "LayoutCount", "value": 1.0 },
                    { "name": "RecalcStyleCount", "value": 1.0 },
                    { "name": "LayoutDuration", "value": 0.0 },
                    { "name": "RecalcStyleDuration", "value": 0.0 },
                    { "name": "ScriptDuration", "value": 0.0 },
                    { "name": "TaskDuration", "value": 0.0 },
                    { "name": "JSHeapUsedSize", "value": 0.0 },
                    { "name": "JSHeapTotalSize", "value": 0.0 }
                ]);
                return Ok(Out::from_frames(vec![ok(
                    id,
                    Some(session),
                    json!({ "metrics": metrics }),
                )]));
            }
            let (outcome, _, calls, write_nav) =
                send_command(&engine, |reply| SessionCommand::EvalRemote {
                    script: "(function(){\
                        var nodes = 0;\
                        var stack = [document];\
                        while (stack.length) {\
                            var cur = stack.pop(); nodes++;\
                            if (cur.childNodes) for (var i = 0; i < cur.childNodes.length; i++) stack.push(cur.childNodes[i]);\
                        }\
                        var frames = document.querySelectorAll('iframe,frame').length + 1;\
                        var mem = (performance && performance.memory) || {};\
                        return {\
                            nodes: nodes,\
                            documents: 1,\
                            frames: frames,\
                            jsUsed: mem.usedJSHeapSize || 0,\
                            jsTotal: mem.totalJSHeapSize || 0,\
                            now: (performance && typeof performance.now === 'function') ? performance.now() / 1000 : 0\
                        };\
                    })()".into(),
                    await_promise: false,
                    return_by_value: true,
                    timeout_ms: None,
                    reply,
                })
                .await
                .map_err(|err| engine_failure(session_msg(err)))?;
            let m = value_of(&outcome).unwrap_or_else(|_| json!({}));
            let metrics = json!([
                { "name": "Timestamp", "value": now_secs() },
                { "name": "Documents", "value": m["documents"].as_f64().unwrap_or(1.0) },
                { "name": "Frames", "value": m["frames"].as_f64().unwrap_or(1.0) },
                { "name": "JSEventListeners", "value": 0.0 },
                { "name": "Nodes", "value": m["nodes"].as_f64().unwrap_or(1.0) },
                { "name": "LayoutCount", "value": 1.0 },
                { "name": "RecalcStyleCount", "value": 1.0 },
                { "name": "LayoutDuration", "value": 0.0 },
                { "name": "RecalcStyleDuration", "value": 0.0 },
                { "name": "ScriptDuration", "value": 0.0 },
                { "name": "TaskDuration", "value": m["now"].as_f64().unwrap_or(0.0).max(0.0) },
                { "name": "JSHeapUsedSize", "value": m["jsUsed"].as_f64().unwrap_or(0.0) },
                { "name": "JSHeapTotalSize", "value": m["jsTotal"].as_f64().unwrap_or(0.0) }
            ]);
            (
                json!({ "metrics": metrics }),
                side_value(calls, write_nav, params),
            )
        }
        "DOMStorage.getDOMStorageItems"
        | "DOMStorage.setDOMStorageItem"
        | "DOMStorage.removeDOMStorageItem"
        | "DOMStorage.clear" => {
            let sid = object(params, "storageId")?.ok_or_else(invalid_params)?;
            let is_local = optional_boolean(sid, "isLocalStorage")?.ok_or_else(invalid_params)?;
            let _origin = optional_string(sid, "securityOrigin")?;
            let store = if is_local {
                "window.localStorage"
            } else {
                "window.sessionStorage"
            };
            let script = match method {
                "DOMStorage.getDOMStorageItems" => format!(
                    "(function(){{\
                        var s = {store}, out = [];\
                        for (var i = 0; i < s.length; i++) {{ var k = s.key(i); out.push([k, s.getItem(k)]); }}\
                        return {{ entries: out }};\
                    }})()"
                ),
                "DOMStorage.setDOMStorageItem" => {
                    let key = serde_json::to_string(string(params, "key")?)
                        .map_err(|e| Failure::from(e.to_string()))?;
                    let val = serde_json::to_string(string(params, "value")?)
                        .map_err(|e| Failure::from(e.to_string()))?;
                    format!("(function(){{ {store}.setItem({key}, {val}); return {{}}; }})()")
                }
                "DOMStorage.removeDOMStorageItem" => {
                    let key = serde_json::to_string(string(params, "key")?)
                        .map_err(|e| Failure::from(e.to_string()))?;
                    format!("(function(){{ {store}.removeItem({key}); return {{}}; }})()")
                }
                _ => format!("(function(){{ {store}.clear(); return {{}}; }})()"),
            };
            let (outcome, _, calls, write_nav) =
                send_command(&engine, |reply| SessionCommand::EvalRemote {
                    script,
                    await_promise: false,
                    return_by_value: true,
                    timeout_ms: None,
                    reply,
                })
                .await
                .map_err(|err| engine_failure(session_msg(err)))?;
            let val = value_of(&outcome).map_err(words)?;
            (val, side_value(calls, write_nav, params))
        }
        _ => return Err(Failure::NotFound(method.to_string())),
    };

    if let Some(side) = side {
        let mut guard = hub.lock().await;
        side_frames(&mut guard, local, session, &side, &mut out);
    }
    out.frames.push(ok(id, Some(session), result));
    Ok(out)
}

fn spawn_body_stylesheet_resume(
    hub: SharedHub,
    target_id: String,
    engine: String,
    fid: String,
    loader: String,
    stylesheet_url: String,
    tail_html: String,
) {
    tokio::spawn(async move {
        let css_text = send_command(&engine, |reply| SessionCommand::FetchBlockingStylesheet {
            url: stylesheet_url,
            reply,
        })
        .await
        .ok()
        .flatten();
        let cleaned_tail = tail_html
            .replace("</body>", "")
            .replace("</BODY>", "")
            .replace("</html>", "")
            .replace("</HTML>", "");
        let css_lit = serde_json::to_string(&css_text.unwrap_or_default())
            .unwrap_or_else(|_| "\"\"".to_string());
        let tail_lit = serde_json::to_string(&cleaned_tail).unwrap_or_else(|_| "\"\"".to_string());
        let script = format!(
            "(function(){{\
                var css = {css_lit};\
                if (css) {{\
                    var st = document.createElement('style');\
                    st.textContent = css;\
                    (document.head || document.documentElement).appendChild(st);\
                }}\
                var tail = {tail_lit};\
                if (tail && document.body) {{\
                    var tmp = document.createElement('div');\
                    tmp.innerHTML = tail;\
                    while (tmp.firstChild) document.body.appendChild(tmp.firstChild);\
                }}\
                try {{ delete document.readyState; }} catch (e) {{}}\
            }})()"
        );
        let _ = send_command(&engine, |reply| SessionCommand::Eval {
            script,
            timeout_ms: Some(2_000),
            reply,
        })
        .await;

        let ts = now_secs();
        let guard = hub.lock().await;
        if !guard.pages.contains_key(&target_id) {
            return;
        }
        let mut out = Out::default();
        to_sessions(
            &guard,
            &mut out,
            0,
            &target_id,
            |slot| slot.page_on,
            "Page.domContentEventFired",
            || json!({ "timestamp": ts }),
        );
        to_sessions(
            &guard,
            &mut out,
            0,
            &target_id,
            |slot| slot.page_on && slot.lifecycle_on,
            "Page.lifecycleEvent",
            || lifecycle(&fid, &loader, "DOMContentLoaded", ts),
        );
        to_sessions(
            &guard,
            &mut out,
            0,
            &target_id,
            |slot| slot.page_on,
            "Page.loadEventFired",
            || json!({ "timestamp": ts }),
        );
        to_sessions(
            &guard,
            &mut out,
            0,
            &target_id,
            |slot| slot.page_on && slot.lifecycle_on,
            "Page.lifecycleEvent",
            || lifecycle(&fid, &loader, "load", ts),
        );
        super::hub::drain_spill(out.spill);
    });
}
