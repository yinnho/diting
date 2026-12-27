//! Helper utilities for `bidi::script`: strict parameter validation, realm &
//! child-iframe resolution, target-realm eval/call builders, and RemoteValue
//! / exception serialization.

use std::collections::HashSet;

use diting::diting_js::runtime::{EvalOutcome, ExceptionInfo, RemoteObjectInfo};
use serde_json::{Value, json};

use crate::session::{CallOnRequest, HandleParts, SessionCommand, send_command};

use super::super::envelope::BidiError;
use super::super::hub::{self, BidiChildFrame, BidiContextSlot, BidiHub, BidiTargetRef};
use super::super::remote_value::{BIDI_SERIALIZE_HELPER_JS, js_string_literal};

pub(super) const MAX_SAFE_JS_UINT: u64 = 9_007_199_254_740_991;
pub(super) const SERIALIZE_TIMEOUT_MS: u64 = 15_000;

/// Lazy isolated-world prototype proxy installer for BiDi sandboxes when CDP's
/// `POPUP_HOOK_JS` is not mounted on the tab; hooks native `world_membrane`.
pub(super) const ENSURE_ISO_PROTO_JS: &str = r#"if(__c&&typeof __c.getIsoProto!=='function'){var _O=Object,_gopd=_O.getOwnPropertyDescriptor,_gopn=_O.getOwnPropertyNames,_gpo=_O.getPrototypeOf,_cr=_O.create,_ho=_O.prototype.hasOwnProperty,_S=Set,_sA=_S.prototype.add,_sH=_S.prototype.has,_sE=_S.prototype.forEach,_P=Proxy,_rG=Reflect.get,_rD=Reflect.defineProperty,_rO=Reflect.ownKeys,_fS=Function.prototype.toString,_cl=Function.prototype.call.bind(Function.prototype.call),_bd=Function.prototype.call.bind(Function.prototype.bind),_b=new _S();var _aP=function(o){if(!o)return;var ks=_gopn(o);for(var i=0;i<ks.length;i++)if(ks[i].indexOf('__diting')!==0)_cl(_sA,_b,ks[i]);};if(typeof Window==='function')_aP(Window.prototype);if(typeof EventTarget==='function')_aP(EventTarget.prototype);var _gks=_gopn(globalThis);for(var _i=0;_i<_gks.length;_i++){var _k=_gks[_i];if(_k.indexOf('__diting')===0)continue;var _d=_gopd(globalThis,_k);if(!_d)continue;if(!_d.enumerable)_cl(_sA,_b,_k);else if(_d.get){try{if(_cl(_fS,_d.get).indexOf('[native code]')!==-1)_cl(_sA,_b,_k);}catch(e){}}else if(typeof _d.value==='function'){try{if(_cl(_fS,_d.value).indexOf('[native code]')!==-1)_cl(_sA,_b,_k);}catch(e){}}}['undefined','NaN','Infinity','eval','window','self','globalThis','top','parent','frames','document','location','navigator','history','screen','console','performance','crypto','localStorage','sessionStorage','caches','indexedDB','visualViewport','CSS','isSecureContext','origin','devicePixelRatio','innerWidth','innerHeight','outerWidth','outerHeight','scrollX','scrollY','pageXOffset','pageYOffset','screenX','screenY','screenLeft','screenTop','name','status','closed','length','opener','frameElement','customElements','speechSynthesis','navigation','scheduler','trustedTypes','cookieStore','setTimeout','clearTimeout','setInterval','clearInterval','requestAnimationFrame','cancelAnimationFrame','requestIdleCallback','cancelIdleCallback','queueMicrotask','structuredClone','fetch','atob','btoa','getComputedStyle','matchMedia','getSelection','scrollTo','scroll','scrollBy','postMessage','reportError','createImageBitmap','alert','confirm','prompt','open','close','focus','blur','print','stop','find','addEventListener','removeEventListener','dispatchEvent'].forEach(function(k){_cl(_sA,_b,k);});__c.isoBuiltins=_b;__c.getIsoProto=function(id,hw0){var __gw=__c.iso_worlds||(__c.iso_worlds=_cr(null));if(__gw[id])return __gw[id];var hw=hw0||globalThis,bag=_cr(null),bnd=_cr(null),_op=_O.prototype;var ok=function(p){return typeof p==='string'&&p.indexOf('__diting')!==0&&_cl(_sH,_b,p);};var fd=function(o,p){for(var c=o;c&&c!==_op;c=_gpo(c)){var d=_gopd(c,p);if(d)return d;}};var wf=function(p,v){return(typeof v==='function'&&!('prototype' in v)&&!(p.length>0&&p.charCodeAt(0)>=65&&p.charCodeAt(0)<=90))?(bnd[p]||(bnd[p]=_bd(v,hw))):v;};var pp=new _P(bag,{has:function(t,p){return _cl(_ho,t,p)||(typeof p!=='symbol'&&ok(p))||(p in t);},get:function(t,p,r){return _cl(_ho,t,p)?t[p]:typeof p==='symbol'?_rG(t,p,r):ok(p)?wf(p,_rG(hw,p,hw)):(p in t)?_rG(t,p,r):undefined;},set:function(t,p,v,r){if(r&&r!==pp){if(p==='location'||p==='name'||p==='status'){var d=fd(hw,p);if(d&&typeof d.set==='function'){_cl(d.set,hw,v);return true;}}return _rD(r,p,{value:v,writable:true,enumerable:true,configurable:true});}t[p]=v;return true;},deleteProperty:function(t,p){delete t[p];return true;},getOwnPropertyDescriptor:function(t,p){if(_cl(_ho,t,p))return _gopd(t,p);if(typeof p!=='string'||!ok(p))return undefined;var d=fd(hw,p);if(!d)return undefined;return{value:d.get?_cl(d.get,hw):wf(p,'value' in d?d.value:_rG(hw,p,hw)),writable:true,enumerable:!!d.enumerable,configurable:true};},ownKeys:function(t){var o=_rO(t),s=new _S(o);_cl(_sE,_b,function(k){if(!_cl(_sH,s,k)){_cl(_sA,s,k);o.push(k);}});return o;}});bag.__hostWin=hw;__gw[id]=pp;delete bag.__hostWin;return pp;};}"#;

pub(super) type RemoteReplyVal = (
    EvalOutcome,
    Option<RemoteObjectInfo>,
    Vec<(String, String, String)>,
    bool,
);

#[derive(Debug, Clone)]
pub(super) struct EvalSerOpts {
    pub max_depth: Option<u64>,
    pub max_dom_depth: Option<u64>,
    pub include_shadow_tree: String,
    pub ownership: String,
    pub user_activation: bool,
}

pub(super) fn inv(msg: impl Into<String>) -> BidiError {
    BidiError::invalid_argument(msg)
}

/// Deterministic positive V8 isolated-world id for a BiDi sandbox key,
/// disjoint from CDP's sequential world ids (`1, 2, ...`).
pub(super) fn sandbox_world_id(key: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.as_bytes() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    1_000_000_000_i64 + (h % 1_000_000_000) as i64
}

/// Per-(frame, sandbox) handle bucket key so `script.disown` and `{ handle }`
/// stay strictly scoped to the owning realm.
pub(super) fn target_handle_bucket(target: &BidiTargetRef) -> String {
    match (&target.frame_id, &target.sandbox) {
        (None, None) => "__main__".to_string(),
        (None, Some(sb)) => format!("sb:{sb}"),
        (Some(fid), None) => format!("fr:{fid}"),
        (Some(fid), Some(sb)) => format!("fr:{fid}:sb:{sb}"),
    }
}

pub(super) fn opt_array_capped<'a>(
    params: &'a Value,
    key: &str,
    max: usize,
) -> Result<&'a [Value], BidiError> {
    let Some(v) = params.get(key) else {
        return Ok(&[]);
    };
    let arr = v
        .as_array()
        .ok_or_else(|| inv(format!("'{key}' must be an array")))?;
    if arr.len() > max {
        return Err(inv(format!("'{key}' exceeds maximum length ({max})")));
    }
    Ok(arr)
}

pub(super) fn req_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, BidiError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| inv(format!("missing string '{key}'")))
}

pub(super) fn opt_str<'a>(params: &'a Value, key: &str) -> Result<Option<&'a str>, BidiError> {
    match params.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| inv(format!("'{key}' must be a string"))),
    }
}

pub(super) fn req_bool(params: &Value, key: &str) -> Result<bool, BidiError> {
    params
        .get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| inv(format!("missing boolean '{key}'")))
}

fn opt_depth(
    opts: &serde_json::Map<String, Value>,
    key: &str,
    default: Option<u64>,
) -> Result<Option<u64>, BidiError> {
    match opts.get(key) {
        None => Ok(default),
        Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .filter(|&n| n <= MAX_SAFE_JS_UINT)
            .map(Some)
            .ok_or_else(|| inv(format!("'{key}' must be a non-negative safe integer"))),
    }
}

/// Parse an optional non-empty array of strings (`contexts` / `userContexts`).
/// Allows empty string entries so downstream context/userContext lookup maps
/// `""` to `no such frame` / `no such user context` per W3C BiDi.
pub(super) fn parse_opt_non_empty_list(
    params: &Value,
    field: &str,
) -> Result<Option<Vec<String>>, BidiError> {
    let Some(val) = params.get(field) else {
        return Ok(None);
    };
    let arr = val
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| inv(format!("'{field}' must be a non-empty array")))?;
    arr.iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| inv(format!("every entry in '{field}' must be a string")))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

pub(super) fn parse_eval_ser_opts(params: &Value) -> Result<EvalSerOpts, BidiError> {
    let ownership = match params.get("resultOwnership") {
        None => "none",
        Some(v) => match v.as_str() {
            Some(s @ ("none" | "root")) => s,
            _ => return Err(inv("'resultOwnership' must be 'none' or 'root'")),
        },
    }
    .to_string();
    let (mut max_depth, mut max_dom_depth, mut include_shadow_tree) = (None, Some(0), "none");
    if let Some(raw_opts) = params.get("serializationOptions") {
        let opts = raw_opts
            .as_object()
            .ok_or_else(|| inv("'serializationOptions' must be an object"))?;
        max_depth = opt_depth(opts, "maxObjectDepth", None)?;
        max_dom_depth = opt_depth(opts, "maxDomDepth", Some(0))?;
        if let Some(v) = opts.get("includeShadowTree") {
            include_shadow_tree = match v.as_str() {
                Some(s @ ("none" | "open" | "all")) => s,
                _ => return Err(inv("'includeShadowTree' must be 'none', 'open', or 'all'")),
            };
        }
    }
    let user_activation = match params.get("userActivation") {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| inv("'userActivation' must be a boolean"))?,
    };
    Ok(EvalSerOpts {
        max_depth,
        max_dom_depth,
        include_shadow_tree: include_shadow_tree.to_string(),
        ownership,
        user_activation,
    })
}

pub(super) async fn eval_remote(
    engine: &str,
    script: String,
    (await_promise, return_by_value, timeout_ms, privileged): (bool, bool, Option<u64>, bool),
) -> Result<RemoteReplyVal, BidiError> {
    send_command(engine, |reply| {
        if privileged {
            SessionCommand::EvalRemotePrivileged {
                script,
                await_promise,
                return_by_value,
                timeout_ms,
                reply,
            }
        } else {
            SessionCommand::EvalRemote {
                script,
                await_promise,
                return_by_value,
                timeout_ms,
                reply,
            }
        }
    })
    .await
    .map_err(BidiError::from_session_err)
}

pub(super) async fn call_on_cmd(
    engine: &str,
    declaration: String,
    object_id: Option<String>,
    (await_promise, return_by_value, timeout_ms, privileged): (bool, bool, Option<u64>, bool),
) -> Result<RemoteReplyVal, BidiError> {
    let args = CallOnRequest {
        declaration,
        object_id,
        arguments: Vec::new(),
        by_value: false,
        await_promise,
        return_by_value,
        timeout_ms,
        receiver: None,
        arg_ids: Vec::new(),
    };
    send_command(engine, |reply| {
        if privileged {
            SessionCommand::CallOnPrivileged { args, reply }
        } else {
            SessionCommand::CallOn { args, reply }
        }
    })
    .await
    .map_err(BidiError::from_session_err)
}

/// Scoped RAII guard enabling V8 `set_allow_generation_from_strings(true)` on
/// the target engine session while an async BiDi `script.evaluate` /
/// `script.callFunction` (`awaitPromise: true`) waits for promise settlement,
/// restoring CSP enforcement immediately upon completion or cancellation.
pub(super) struct BidiCodegenGuard {
    engine: Option<String>,
}

impl BidiCodegenGuard {
    pub(super) async fn enter(engine: &str) -> Self {
        let ok = call_on_cmd(
            engine,
            "__DITING_BIDI_CODEGEN_ENTER__".to_string(),
            None,
            (false, false, Some(SERIALIZE_TIMEOUT_MS), true),
        )
        .await
        .is_ok();
        Self {
            engine: ok.then(|| engine.to_string()),
        }
    }

    pub(super) async fn release(mut self) {
        if let Some(eng) = self.engine.take() {
            let _ = call_on_cmd(
                &eng,
                "__DITING_BIDI_CODEGEN_EXIT__".to_string(),
                None,
                (false, false, Some(SERIALIZE_TIMEOUT_MS), true),
            )
            .await;
        }
    }
}

impl Drop for BidiCodegenGuard {
    fn drop(&mut self) {
        if let Some(eng) = self.engine.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let _ = call_on_cmd(
                    &eng,
                    "__DITING_BIDI_CODEGEN_EXIT__".to_string(),
                    None,
                    (false, false, Some(SERIALIZE_TIMEOUT_MS), true),
                )
                .await;
            });
        }
    }
}

pub(super) async fn release_object_id(engine: &str, oid: &str) {
    let mut it = oid.split('.');
    let realm = it.next().and_then(|s| s.parse::<i64>().ok());
    let number = it.next().and_then(|s| s.parse::<i64>().ok());
    let canonical = realm.is_some() && number.is_some() && it.next().is_none();
    let _ = send_command(engine, |reply| SessionCommand::ReleaseObject {
        object_id: oid.to_string(),
        parts: HandleParts::Parts {
            realm,
            number,
            canonical,
        },
        reply,
    })
    .await;
}

pub(super) fn realm_info_with_uc(slot: &BidiContextSlot, sandbox: Option<&str>) -> Value {
    let mut obj = hub::realm_info_json(slot, sandbox);
    obj["userContext"] = json!(slot.user_context);
    obj
}

pub(super) fn child_realm_info_json(child: &BidiChildFrame, sandbox: Option<&str>) -> Value {
    let origin = diting::whatwg_url_origin_str(&child.url).unwrap_or_else(|| "null".to_string());
    let realm_id = match sandbox {
        Some(sb) => child
            .sandbox_realms
            .get(sb)
            .cloned()
            .unwrap_or_else(|| child.realm_id.clone()),
        None => child.realm_id.clone(),
    };
    let mut obj = json!({
        "realm": realm_id,
        "origin": origin,
        "type": "window",
        "context": child.frame_id,
        "userContext": child.user_context,
    });
    if let Some(sb) = sandbox {
        obj["sandbox"] = json!(sb);
    }
    obj
}

/// Discover live child `<iframe>` frames across all top-level contexts in `sid`
/// and synchronize `session.extras.child_frames` while preserving existing
/// `realm_id` and `sandbox_realms` entries. Never holds `BidiHub` across `.await`.
pub(super) async fn sync_child_frames_for_session(
    hub: &BidiHub,
    sid: &str,
) -> Result<(), BidiError> {
    let tops: Vec<(String, String, String)> = {
        let guard = hub.lock().await;
        let session = guard
            .sessions
            .get(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        session
            .context_order
            .iter()
            .filter_map(|cid| {
                session.contexts.get(cid).map(|s| {
                    (
                        s.context_id.clone(),
                        s.engine_session.clone(),
                        s.user_context.clone(),
                    )
                })
            })
            .collect()
    };

    let list_decl = "function(){var c=globalThis.__diting_cdp;var a=(c&&typeof c.listFrames==='function')?c.listFrames():[];var fh=c&&c.wdReg&&c.wdReg.__bidiInstallFrameHooks;if(typeof fh==='function'&&c.findIframeById&&c.iframeHandles){for(var i=0;i<a.length;i++){var id=a[i]&&a[i].frameId;if(!id)continue;try{var fe=c.findIframeById(id),h=fe?c.iframeHandles(fe,true):null;if(h&&h.win)fh(h.win,id);}catch(e){}}}var t=c&&c.wdReg&&c.wdReg.__bidiToJson;return typeof t==='function'?t(a):a;}";
    type ChildFrameRow = (String, String, String);
    let mut discovered: Vec<(String, String, Vec<ChildFrameRow>)> = Vec::new();
    for (top_cid, engine, uc) in tops {
        let Ok((out, _, _, _)) = call_on_cmd(
            &engine,
            list_decl.to_string(),
            None,
            (false, true, Some(1500), true),
        )
        .await
        else {
            continue;
        };
        let arr_opt = match out.info.value {
            Some(Value::Array(arr)) => Some(arr),
            Some(Value::String(s)) => serde_json::from_str::<Vec<Value>>(&s).ok(),
            _ => None,
        };
        let mut rows = Vec::new();
        if let Some(arr) = arr_opt {
            let mut seen = HashSet::from([top_cid.clone()]);
            for item in arr.into_iter().take(256) {
                let gs = |k| item.get(k).and_then(Value::as_str).unwrap_or_default();
                let fid = gs("frameId");
                if fid.is_empty() || !seen.insert(fid.to_string()) {
                    continue;
                }
                let rp = gs("parentFrameId");
                let pid = if rp.is_empty() || rp == fid {
                    top_cid.as_str()
                } else {
                    rp
                };
                let url = Some(gs("url"))
                    .filter(|u| !u.is_empty())
                    .unwrap_or("about:blank");
                rows.push((fid.to_string(), pid.to_string(), url.to_string()));
            }
        }
        discovered.push((top_cid, uc, rows));
    }

    let mut guard = hub.lock().await;
    let Some(session) = guard.sessions.get_mut(sid) else {
        return Ok(());
    };
    for (top_cid, uc, rows) in discovered {
        if !session.contexts.contains_key(&top_cid) {
            continue;
        }
        let live_ids: HashSet<String> = rows.iter().map(|r| r.0.clone()).collect();
        session
            .extras
            .child_frames
            .retain(|fid, cf| cf.top_context_id != top_cid || live_ids.contains(fid));
        for (fid, pid, url) in rows {
            if let Some(existing) = session.extras.child_frames.get_mut(&fid) {
                existing.parent_context_id = pid;
                existing.url = url;
            } else {
                session.extras.child_frames.insert(
                    fid.clone(),
                    BidiChildFrame {
                        frame_id: fid,
                        parent_context_id: pid,
                        top_context_id: top_cid.clone(),
                        user_context: uc.clone(),
                        url,
                        realm_id: hub::new_realm_id(),
                        sandbox_realms: Default::default(),
                        pending_nav: None,
                    },
                );
            }
        }
    }
    Ok(())
}

/// Resolve `params["target"]` per W3C BiDi rules:
/// - `context` takes precedence over `realm` when both are provided.
/// - Lazily syncs live child iframes if `context` is not yet known.
/// - Atomically emits `script.realmCreated` on first creation of a sandbox.
pub(super) async fn resolve_script_target(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<BidiTargetRef, BidiError> {
    let target = params
        .get("target")
        .ok_or_else(|| inv("missing required 'target' parameter"))?;
    let obj = target
        .as_object()
        .ok_or_else(|| inv("'target' must be an object"))?;

    if obj.contains_key("context") {
        let cid = obj
            .get("context")
            .and_then(Value::as_str)
            .ok_or_else(|| inv("'context' must be a string"))?;
        let sb_opt = match obj.get("sandbox") {
            None => None,
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| inv("'sandbox' must be a string"))?,
            ),
        };
        let known = {
            let guard = hub.lock().await;
            guard.sessions.get(sid).is_some_and(|s| {
                s.contexts.contains_key(cid) || s.extras.child_frames.contains_key(cid)
            })
        };
        if !known {
            sync_child_frames_for_session(hub, sid).await?;
        }
        if let Some(sb) = sb_opt.filter(|s| !s.is_empty()) {
            let mut guard = hub.lock().await;
            if let Some(session) = guard.sessions.get_mut(sid) {
                if let Some(slot) = session.contexts.get_mut(cid) {
                    if !slot.sandbox_realms.contains_key(sb) {
                        slot.sandbox_realms
                            .insert(sb.to_string(), hub::new_realm_id());
                        let uc = slot.user_context.clone();
                        let info = realm_info_with_uc(slot, Some(sb));
                        hub::emit_event_locked(
                            session,
                            Some(cid),
                            Some(&uc),
                            "script.realmCreated",
                            info,
                        );
                    }
                } else if let Some(child) = session.extras.child_frames.get_mut(cid)
                    && !child.sandbox_realms.contains_key(sb)
                {
                    child
                        .sandbox_realms
                        .insert(sb.to_string(), hub::new_realm_id());
                    let uc = child.user_context.clone();
                    let info = child_realm_info_json(child, Some(sb));
                    hub::emit_event_locked(
                        session,
                        Some(cid),
                        Some(&uc),
                        "script.realmCreated",
                        info,
                    );
                }
            }
        }
        let mut sanitized = json!({ "context": cid });
        if let Some(sb) = sb_opt {
            sanitized["sandbox"] = json!(sb);
        }
        return hub::resolve_target(hub, sid, &sanitized).await;
    }

    if let Some(rv) = obj.get("realm") {
        if !rv.is_string() {
            return Err(inv("'realm' must be a string"));
        }
        return hub::resolve_target(hub, sid, target).await;
    }

    Err(inv("target must specify 'context' or 'realm'"))
}

pub(super) fn user_activation_js(win_expr: &str, enabled: bool) -> String {
    if !enabled {
        return String::new();
    }
    format!(
        "try{{var __ua={win_expr}.navigator&&{win_expr}.navigator.userActivation;if(__ua){{__ua._hasBeenActive=true;__ua._isActive=true;}}}}catch(e){{}}"
    )
}

fn install_frame_console_js(win_expr: &str, fid_lit: &str) -> String {
    format!(
        "try{{var __wdr=__c&&__c.wdReg;if(__wdr&&typeof __wdr.__bidiInstallFrameHooks==='function')__wdr.__bidiInstallFrameHooks({win_expr},{fid_lit});else if(__wdr&&typeof __wdr.__bidiInstallConsole==='function')__wdr.__bidiInstallConsole({win_expr},{fid_lit});}}catch(e){{}}"
    )
}

fn ensure_frame_preloads_js(el_expr: &str, win_expr: &str) -> String {
    format!(
        "try{{var __rp=__c&&__c.wdReg&&__c.wdReg.__bidiRunPreloadsOnFrame;if(typeof __rp==='function')__rp({el_expr},{win_expr});}}catch(e){{}}"
    )
}

pub(super) fn build_sandbox_eval_decl(sb: &str, expression: &str, user_activation: bool) -> String {
    let wid = sandbox_world_id(sb);
    let expr_lit = js_string_literal(expression);
    let ua_js = user_activation_js("globalThis", user_activation);
    format!(
        "function(){{var __c=globalThis.__diting_cdp;{ua_js}{ENSURE_ISO_PROTO_JS}var __p=__c.getIsoProto({wid},globalThis);if(!__p.__bidiConBound){{__p.__bidiConBound=true;try{{__c.callIsolatedWorld({wid},null,__p,'function(c){{try{{Object.defineProperty(globalThis,\"console\",{{value:c,writable:true,configurable:true,enumerable:true}});}}catch(e){{}}}}',undefined,[globalThis.console]);}}catch(e){{}}}}return __c.evalIsolatedWorld({wid},null,__p,{expr_lit});}}"
    )
}

pub(super) fn build_frame_eval_decl(
    fid: &str,
    sandbox: Option<&str>,
    expression: &str,
    user_activation: bool,
) -> String {
    let fid_lit = js_string_literal(fid);
    let expr_lit = js_string_literal(expression);
    let con_js = install_frame_console_js("__w", &fid_lit);
    let ua_js = user_activation_js("__w", user_activation);
    if let Some(sb) = sandbox {
        let wid = sandbox_world_id(&format!("{fid}\0{sb}"));
        format!(
            "function(){{var __c=globalThis.__diting_cdp;var __f=__c&&__c.findIframeById&&__c.findIframeById({fid_lit});if(!__f)throw new Error('__DITING_BIDI_NO_SUCH_FRAME__');var __h=__c.iframeHandles?__c.iframeHandles(__f,true):null;var __d=(__h&&__h.doc)||__f.contentDocument;var __w=(__h&&__h.win)||__f.contentWindow;if(!__w||!__d)throw new Error('__DITING_BIDI_NO_SUCH_FRAME__');{con_js}{ua_js}{ENSURE_ISO_PROTO_JS}var __p=__c.getIsoProto({wid},__w);var __isoDoc=__p.document||__d;return __c.evalIsolatedWorld({wid},__isoDoc,__p,{expr_lit});}}"
        )
    } else {
        let pre_js = ensure_frame_preloads_js("__f", "__w");
        format!(
            "function(){{var __c=globalThis.__diting_cdp;var __f=__c&&__c.findIframeById&&__c.findIframeById({fid_lit});if(!__f)throw new Error('__DITING_BIDI_NO_SUCH_FRAME__');var __h=__c.iframeHandles?__c.iframeHandles(__f,true):null;var __w=(__h&&__h.win)||__f.contentWindow;if(!__w)throw new Error('__DITING_BIDI_NO_SUCH_FRAME__');{con_js}{pre_js}{ua_js}return __c.evalInFrame(__w,{expr_lit});}}"
        )
    }
}

pub(super) fn build_non_main_call_decl(
    frame_id: Option<&str>,
    sandbox: Option<&str>,
    function_decl: &str,
    this_expr: Option<&str>,
    arg_exprs: &[String],
    has_refs: bool,
    user_activation: bool,
) -> String {
    let inner_wrapper = format!(
        "function(__diting_r){{var __diting_a=[{}];var __diting_t=({});var __diting_f=(function(){{return (\n{function_decl}\n);}})();if(typeof __diting_f!=='function')throw new TypeError('Given expression does not evaluate to a function');return __diting_f.apply(__diting_t,__diting_a);}}",
        arg_exprs.join(","),
        this_expr.unwrap_or("undefined"),
    );
    let wrapper_lit = js_string_literal(&inner_wrapper);
    let pass_args = if has_refs { "[this]" } else { "[[]]" };
    match (frame_id, sandbox) {
        (Some(fid), Some(sb)) => {
            let fid_lit = js_string_literal(fid);
            let wid = sandbox_world_id(&format!("{fid}\0{sb}"));
            let con_js = install_frame_console_js("__w", &fid_lit);
            let ua_js = user_activation_js("__w", user_activation);
            format!(
                "function(){{var __c=globalThis.__diting_cdp;var __f=__c&&__c.findIframeById&&__c.findIframeById({fid_lit});if(!__f)throw new Error('__DITING_BIDI_NO_SUCH_FRAME__');var __h=__c.iframeHandles?__c.iframeHandles(__f,true):null;var __d=(__h&&__h.doc)||__f.contentDocument;var __w=(__h&&__h.win)||__f.contentWindow;if(!__w||!__d)throw new Error('__DITING_BIDI_NO_SUCH_FRAME__');{con_js}{ua_js}{ENSURE_ISO_PROTO_JS}var __p=__c.getIsoProto({wid},__w);var __isoDoc=__p.document||__d;return __c.callIsolatedWorld({wid},__isoDoc,__p,{wrapper_lit},undefined,{pass_args});}}"
            )
        }
        (Some(fid), None) => {
            let fid_lit = js_string_literal(fid);
            let con_js = install_frame_console_js("__w", &fid_lit);
            let pre_js = ensure_frame_preloads_js("__f", "__w");
            let ua_js = user_activation_js("__w", user_activation);
            format!(
                "function(){{var __c=globalThis.__diting_cdp;var __f=__c&&__c.findIframeById&&__c.findIframeById({fid_lit});if(!__f)throw new Error('__DITING_BIDI_NO_SUCH_FRAME__');var __h=__c.iframeHandles?__c.iframeHandles(__f,true):null;var __w=(__h&&__h.win)||__f.contentWindow;if(!__w)throw new Error('__DITING_BIDI_NO_SUCH_FRAME__');{con_js}{pre_js}{ua_js}return __c.callInFrame(__w,{wrapper_lit},undefined,{pass_args});}}"
            )
        }
        (None, Some(sb)) => {
            let wid = sandbox_world_id(sb);
            let ua_js = user_activation_js("globalThis", user_activation);
            format!(
                "function(){{var __c=globalThis.__diting_cdp;{ua_js}{ENSURE_ISO_PROTO_JS}var __p=__c.getIsoProto({wid},globalThis);if(!__p.__bidiConBound){{__p.__bidiConBound=true;try{{__c.callIsolatedWorld({wid},null,__p,'function(c){{try{{Object.defineProperty(globalThis,\"console\",{{value:c,writable:true,configurable:true,enumerable:true}});}}catch(e){{}}}}',undefined,[globalThis.console]);}}catch(e){{}}}}return __c.callIsolatedWorld({wid},null,__p,{wrapper_lit},undefined,{pass_args});}}"
            )
        }
        (None, None) => unreachable!("main world uses unprivileged CallOn"),
    }
}

pub(super) fn primitive_info_to_remote_value(info: &RemoteObjectInfo) -> Value {
    match info.js_type.as_str() {
        "undefined" => json!({ "type": "undefined" }),
        "object" if info.subtype.as_deref() == Some("null") => json!({ "type": "null" }),
        "boolean" => {
            json!({ "type": "boolean", "value": info.value.as_ref().and_then(Value::as_bool).unwrap_or(false) })
        }
        "string" => {
            json!({ "type": "string", "value": info.value.as_ref().and_then(Value::as_str).unwrap_or(&info.description) })
        }
        "number" => info
            .unserializable_value
            .as_ref()
            .map(|s| json!({ "type": "number", "value": s }))
            .or_else(|| {
                info.value
                    .as_ref()
                    .map(|v| json!({ "type": "number", "value": v }))
            })
            .unwrap_or_else(|| json!({ "type": "number", "value": 0 })),
        "bigint" => {
            let raw = info
                .unserializable_value
                .as_deref()
                .unwrap_or(&info.description);
            json!({ "type": "bigint", "value": raw.strip_suffix('n').unwrap_or(raw) })
        }
        "symbol" => json!({ "type": "symbol" }),
        "function" => json!({ "type": "function" }),
        _ => json!({ "type": "undefined" }),
    }
}

pub(super) fn primitive_exception_text(info: &RemoteObjectInfo, fallback: &str) -> String {
    match info.js_type.as_str() {
        "undefined" => "undefined".to_string(),
        "object" if info.subtype.as_deref() == Some("null") => "null".to_string(),
        "boolean" => info
            .value
            .as_ref()
            .and_then(Value::as_bool)
            .map_or("false", |b| if b { "true" } else { "false" })
            .to_string(),
        "string" => info
            .value
            .as_ref()
            .and_then(Value::as_str)
            .unwrap_or(&info.description)
            .to_string(),
        "number" => {
            if let Some(ref s) = info.unserializable_value {
                if s == "-0" {
                    "0".to_string()
                } else {
                    s.clone()
                }
            } else if let Some(ref v) = info.value {
                v.to_string()
            } else {
                fallback.to_string()
            }
        }
        "bigint" => {
            let raw = info
                .unserializable_value
                .as_deref()
                .unwrap_or(&info.description);
            raw.strip_suffix('n').unwrap_or(raw).to_string()
        }
        _ => fallback.to_string(),
    }
}

/// Serialize a held remote object to W3C BiDi `RemoteValue` via a pure-JS JSON
/// string return (bypassing `JSON.stringify` / `.toJSON` page overrides). When
/// `want_exc_text` is true, also returns `String(this)` for `exceptionDetails.text`.
pub(super) async fn serialize_outcome_info(
    engine: &str,
    info: &RemoteObjectInfo,
    opts: &EvalSerOpts,
    target: &BidiTargetRef,
    want_exc_text: bool,
) -> Result<(Value, Option<String>), BidiError> {
    let Some(ref oid) = info.object_id else {
        let rv = primitive_info_to_remote_value(info);
        let txt = want_exc_text.then(|| primitive_exception_text(info, &info.description));
        return Ok((rv, txt));
    };
    let opts_json = json!({
        "maxDepth": opts.max_depth.map(|n| n.min(512)),
        "maxDomDepth": opts.max_dom_depth.map(|n| n.min(64)),
        "includeShadowTree": opts.include_shadow_tree,
        "ownership": opts.ownership,
        "contextId": target.context_id,
        "topContextId": target.top_context_id,
        "handleBucket": target_handle_bucket(target),
    });
    let decl = if want_exc_text {
        format!(
            "function(){{\"use strict\";{BIDI_SERIALIZE_HELPER_JS}\
             var __B=__bidiWd&&__bidiWd.__bidiBuiltins;\
             var __rv=__bidiSerialize(this,{opts_json});\
             var __et=null;\
             try{{__et=(typeof this==='symbol')?(__B?__B.SymbolToString.call(this):Symbol.prototype.toString.call(this)):String(this);}}catch(e){{__et=null;}}\
             var __toJ=(__bidiWd&&typeof __bidiWd.__bidiToJson==='function')?__bidiWd.__bidiToJson:JSON.stringify;\
             var __w=__B?__B.ObjectCreate(null):{{}};\
             __w.rv=__rv;__w.et=__et;\
             return __toJ(__w);}}"
        )
    } else {
        format!(
            "function(){{\"use strict\";{BIDI_SERIALIZE_HELPER_JS}return __bidiSerializeJson(this,{opts_json});}}"
        )
    };
    let res = call_on_cmd(
        engine,
        decl,
        Some(oid.clone()),
        (false, true, Some(SERIALIZE_TIMEOUT_MS), true),
    )
    .await;
    release_object_id(engine, oid).await;
    let (wrapped, _, _, _) = res?;
    if let Some(ex) = wrapped.exception {
        return Err(BidiError::unknown_error(format!(
            "failed to serialize RemoteValue: {}",
            ex.description
        )));
    }
    let parsed = match wrapped.info.value {
        Some(Value::String(s)) => match serde_json::from_str::<Value>(&s) {
            Ok(v) => v,
            Err(orig_err) => parse_deep_json_value(&s).map_err(|_| {
                BidiError::unknown_error(format!("invalid serialized JSON: {orig_err}"))
            })?,
        },
        Some(other) => other,
        None => json!({ "type": "undefined" }),
    };
    if want_exc_text {
        let rv = parsed
            .get("rv")
            .cloned()
            .unwrap_or_else(|| json!({ "type": "undefined" }));
        let et = parsed.get("et").and_then(Value::as_str).map(str::to_string);
        Ok((rv, et))
    } else {
        Ok((parsed, None))
    }
}

pub(super) fn build_exception_details(
    exc: &ExceptionInfo,
    exception_rv: Value,
    custom_text: Option<String>,
) -> (Value, String, Value) {
    let text = custom_text.unwrap_or_else(|| {
        if !exc.description.is_empty() {
            exc.description.clone()
        } else {
            exc.text().to_string()
        }
    });
    let (line_num, col_num) = exc
        .own_frame()
        .map(|f| (f.line.saturating_sub(1), f.column.saturating_sub(1)))
        .unwrap_or((0, 0));
    let call_frames: Vec<Value> = exc
        .frames
        .iter()
        .map(|f| {
            let fn_name = f.text.trim().split_once(" (").map_or("", |(h, _)| h);
            let url = if matches!(
                f.script.as_str(),
                "<anonymous>" | "<script>" | "<eval-script>"
            ) {
                ""
            } else if let Some((base, sfx)) = f.script.rsplit_once("#inline-")
                && !sfx.is_empty()
                && sfx.bytes().all(|b| b.is_ascii_digit())
            {
                base
            } else {
                f.script.as_str()
            };
            json!({
                "columnNumber": f.column.saturating_sub(1),
                "functionName": fn_name,
                "lineNumber": f.line.saturating_sub(1),
                "url": url,
            })
        })
        .collect();
    let stack_trace = json!({ "callFrames": call_frames });
    let details = json!({
        "columnNumber": col_num,
        "exception": exception_rv,
        "lineNumber": line_num,
        "stackTrace": stack_trace,
        "text": text,
    });
    (details, text, stack_trace)
}

/// Iterative (non-recursive) JSON parser used as a fallback when a deeply
/// nested BiDi RemoteValue exceeds `serde_json`'s default 128-level recursion
/// cap (e.g. `script/evaluate/nesting_depth.py::test_nested_arrays`).
/// Capped at 2048 levels and delegates scalar tokens to `serde_json::from_str`.
fn parse_deep_json_value(input: &str) -> Result<Value, &'static str> {
    const MAX_DEPTH: usize = 2048;
    enum Frame {
        Array(Vec<Value>),
        Object(serde_json::Map<String, Value>, Option<String>),
    }
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut stack: Vec<Frame> = Vec::new();
    let mut expect_value = true;
    let mut root: Option<Value> = None;

    let skip_ws = |idx: &mut usize| {
        while *idx < len && matches!(bytes[*idx], b' ' | b'\t' | b'\r' | b'\n') {
            *idx += 1;
        }
    };
    let scan_string = |idx: &mut usize| -> Result<String, &'static str> {
        let start = *idx;
        if *idx >= len || bytes[*idx] != b'"' {
            return Err("expected string");
        }
        *idx += 1;
        let mut esc = false;
        while *idx < len {
            let b = bytes[*idx];
            *idx += 1;
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                return serde_json::from_str::<String>(&input[start..*idx])
                    .map_err(|_| "invalid string");
            }
        }
        Err("unterminated string")
    };

    loop {
        skip_ws(&mut i);
        if expect_value {
            if i >= len {
                return Err("unexpected eof");
            }
            match bytes[i] {
                b'[' => {
                    if stack.len() >= MAX_DEPTH {
                        return Err("max depth exceeded");
                    }
                    i += 1;
                    skip_ws(&mut i);
                    if i < len && bytes[i] == b']' {
                        i += 1;
                        let val = Value::Array(Vec::new());
                        if !push_deep_val(&mut stack, &mut root, val)? {
                            return Err("unexpected value");
                        }
                        expect_value = false;
                    } else {
                        stack.push(Frame::Array(Vec::new()));
                    }
                }
                b'{' => {
                    if stack.len() >= MAX_DEPTH {
                        return Err("max depth exceeded");
                    }
                    i += 1;
                    skip_ws(&mut i);
                    if i < len && bytes[i] == b'}' {
                        i += 1;
                        let val = Value::Object(serde_json::Map::new());
                        if !push_deep_val(&mut stack, &mut root, val)? {
                            return Err("unexpected value");
                        }
                        expect_value = false;
                    } else {
                        let key = scan_string(&mut i)?;
                        skip_ws(&mut i);
                        if i >= len || bytes[i] != b':' {
                            return Err("expected colon");
                        }
                        i += 1;
                        stack.push(Frame::Object(serde_json::Map::new(), Some(key)));
                    }
                }
                b'"' => {
                    let s = scan_string(&mut i)?;
                    if !push_deep_val(&mut stack, &mut root, Value::String(s))? {
                        return Err("unexpected value");
                    }
                    expect_value = false;
                }
                _ => {
                    let start = i;
                    while i < len
                        && !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b',' | b']' | b'}')
                    {
                        i += 1;
                    }
                    let val: Value =
                        serde_json::from_str(&input[start..i]).map_err(|_| "invalid scalar")?;
                    if !push_deep_val(&mut stack, &mut root, val)? {
                        return Err("unexpected value");
                    }
                    expect_value = false;
                }
            }
        } else if stack.is_empty() {
            if i < len {
                return Err("trailing tokens");
            }
            return root.ok_or("empty input");
        } else {
            if i >= len {
                return Err("unexpected eof");
            }
            match bytes[i] {
                b',' => {
                    i += 1;
                    skip_ws(&mut i);
                    match stack.last_mut() {
                        Some(Frame::Array(_)) => {
                            expect_value = true;
                        }
                        Some(Frame::Object(_, key_slot)) => {
                            if key_slot.is_some() {
                                return Err("unexpected comma");
                            }
                            let key = scan_string(&mut i)?;
                            skip_ws(&mut i);
                            if i >= len || bytes[i] != b':' {
                                return Err("expected colon");
                            }
                            i += 1;
                            *key_slot = Some(key);
                            expect_value = true;
                        }
                        None => return Err("unexpected comma"),
                    }
                }
                b']' => {
                    i += 1;
                    let Some(Frame::Array(arr)) = stack.pop() else {
                        return Err("mismatched ]");
                    };
                    if !push_deep_val(&mut stack, &mut root, Value::Array(arr))? {
                        return Err("unexpected value");
                    }
                }
                b'}' => {
                    i += 1;
                    let Some(Frame::Object(map, None)) = stack.pop() else {
                        return Err("mismatched }");
                    };
                    if !push_deep_val(&mut stack, &mut root, Value::Object(map))? {
                        return Err("unexpected value");
                    }
                }
                _ => return Err("unexpected token"),
            }
        }
    }

    fn push_deep_val(
        stack: &mut [Frame],
        root: &mut Option<Value>,
        val: Value,
    ) -> Result<bool, &'static str> {
        match stack.last_mut() {
            Some(Frame::Array(arr)) => {
                arr.push(val);
                Ok(true)
            }
            Some(Frame::Object(map, key_slot)) => {
                let k = key_slot.take().ok_or("missing object key")?;
                map.insert(k, val);
                Ok(true)
            }
            None => {
                if root.is_some() {
                    return Ok(false);
                }
                *root = Some(val);
                Ok(true)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_deeply_nested_remote_value_arrays_beyond_serde_limit() {
        let mut s = String::from(r#"{"type":"number","value":42}"#);
        for _ in 0..220 {
            s = format!(r#"{{"type":"array","value":[{s}]}}"#);
        }
        assert!(serde_json::from_str::<Value>(&s).is_err());
        let parsed = parse_deep_json_value(&s).expect("deep JSON must parse");
        let mut cur = &parsed;
        for _ in 0..220 {
            assert_eq!(cur["type"], "array");
            cur = &cur["value"][0];
        }
        assert_eq!(cur, &json!({"type": "number", "value": 42}));
    }
}
