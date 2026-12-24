//! Worker `importScripts()` synchronous loader and runtime split out of
//! `worker_scope.rs`.

use super::worker_classic::{extract_data_url_mime, ClassicEvalResult};
use super::worker_core::call_method;
use super::worker_module_eval::eval_script_in_worker_context;
use crate::webidl::core::convert::throw_dom_exception;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, prop_bool, prop_fn, prop_i32, prop_obj, prop_str, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use diting_runtime::modules::is_javascript_mime_essence as is_worker_js_mime;
use v8::Local;

pub(crate) fn make_import_scripts_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    import_shim: Local<'s, v8::Value>,
) -> Local<'s, v8::Function> {
    let pair = v8::Array::new(scope, 3);
    let sv = v8::Integer::new(scope, slot);
    pair.set_index(scope, 0, sv.into());
    pair.set_index(scope, 1, import_shim);
    pair.set_index(scope, 2, global.into());
    make_native_fn(
        scope,
        cb_import_scripts_call,
        "importScripts",
        0,
        Some(pair.into()),
    )
    .unwrap()
}

fn load_import_script_sync<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    url: &str,
) -> Option<(Local<'s, v8::Value>, String)> {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("blob:") || lower.starts_with("filesystem:") {
        let (caller_origin, caller_part) = super::worker_core::context_partition_key(scope, global);
        if let Some(entry) = crate::worker_bridge::blob_registry_get_for_context(
            scope,
            url,
            &caller_origin,
            &caller_part,
        ) {
            if !entry.mime.trim().is_empty() && !is_worker_js_mime(&entry.mime) {
                return None;
            }
            let s = String::from_utf8_lossy(&entry.bytes);
            return Some((v8_str(scope, &s).into(), url.to_string()));
        }
        if let Some(bo) = prop_obj(scope, global, "__blobObjs")
            .and_then(|m| get_prop(scope, m, url))
            .and_then(as_obj)
        {
            let btype = prop_str(scope, bo, "type").unwrap_or_default();
            if !btype.trim().is_empty() && !is_worker_js_mime(&btype) {
                return None;
            }
            if let Some(bv) = get_prop(scope, bo, "_bytes") {
                if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(bv) {
                    let mut raw = vec![0u8; view.byte_length()];
                    view.copy_contents(&mut raw);
                    let s = String::from_utf8_lossy(&raw);
                    return Some((v8_str(scope, &s).into(), url.to_string()));
                }
            }
        }
        return None;
    }
    if lower.starts_with("data:") {
        let dmime = extract_data_url_mime(url);
        if dmime.is_empty() || !is_worker_js_mime(&dmime) {
            return None;
        }
        v8::tc_scope!(let tc, scope);
        let uv = v8_str(tc, url);
        return call_global(tc, global, "_decodeDataScriptUrl", &[uv.into()])
            .filter(|v| v.is_string() && !tc.has_caught())
            .map(|t| (t, url.to_string()));
    }
    if !lower.starts_with("http:") && !lower.starts_with("https:") {
        return None;
    }
    v8::tc_scope!(let tc, scope);
    let ops = crate::webidl::dom::domcore_node::ops_obj(tc, global)?;
    let page_origin = prop_obj(tc, global, "location")
        .and_then(|l| get_prop(tc, l, "origin"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_default();
    let uv = v8_str(tc, url);
    let mv = v8_str(tc, "GET");
    // Bound synchronous importScripts network wait below the 8s V8 script
    // watchdog so a slow/stalled remote worker chunk throws a catchable JS
    // error instead of terminating the page's event loop.
    let hv = v8_str(tc, r#"{"__diting_sync_timeout_ms":"4000"}"#);
    let bv = v8_str(tc, "");
    let pov = v8_str(tc, &page_origin);
    let mode = v8_str(tc, "no-cors");
    let creds = v8_str(tc, "same-origin");
    let parsed = call_method(
        tc,
        ops,
        "op_fetch_url_sync",
        &[
            uv.into(),
            mv.into(),
            hv.into(),
            bv.into(),
            pov.into(),
            mode.into(),
            creds.into(),
        ],
    )
    .and_then(|v| crate::webidl::core::v8_util::as_obj_or_parse_json(tc, v))?;
    if tc.has_caught() {
        return None;
    }
    if prop_bool(tc, parsed, "blocked") || prop_bool(tc, parsed, "corsBlocked") {
        return None;
    }
    let status = prop_i32(tc, parsed, "status").unwrap_or(0);
    if !(200..300).contains(&status) {
        return None;
    }
    let mut ct_val = String::new();
    let mut nosniff = false;
    if let Some(hdrs) = prop_obj(tc, parsed, "headers") {
        if let Some(keys) = hdrs.get_own_property_names(tc, Default::default()) {
            for i in 0..keys.length() {
                if let Some(k) = keys.get_index(tc, i) {
                    let ks = k.to_rust_string_lossy(tc);
                    if ks.eq_ignore_ascii_case("content-type") {
                        if let Some(cv) = hdrs.get(tc, k) {
                            ct_val = cv.to_rust_string_lossy(tc);
                        }
                    } else if ks.eq_ignore_ascii_case("x-content-type-options") {
                        if let Some(cv) = hdrs.get(tc, k) {
                            if cv
                                .to_rust_string_lossy(tc)
                                .split(',')
                                .any(|p| p.trim().eq_ignore_ascii_case("nosniff"))
                            {
                                nosniff = true;
                            }
                        }
                    }
                }
            }
        }
    }
    if (!ct_val.trim().is_empty() && !is_worker_js_mime(&ct_val))
        || (nosniff && !is_worker_js_mime(&ct_val))
    {
        return None;
    }
    let final_url = get_prop(tc, parsed, "final_url")
        .filter(|v| v.is_string() && v.boolean_value(tc))
        .or_else(|| get_prop(tc, parsed, "url").filter(|v| v.is_string() && v.boolean_value(tc)))
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_else(|| url.to_string());
    let b64_str = get_prop(tc, parsed, "bodyBase64")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_default();
    let raw_bytes =
        crate::webidl::core::b64::decode_forgiving(b64_str.as_bytes()).unwrap_or_default();
    let utf8_bytes = raw_bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(&raw_bytes);
    let decoded = String::from_utf8_lossy(utf8_bytes);
    let text: Local<v8::Value> = v8_str(tc, &decoded).into();
    if tc.has_caught() {
        return None;
    }
    Some((text, final_url))
}

pub(crate) fn make_module_reject_import_scripts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Local<'s, v8::Value> {
    let flag = v8::Boolean::new(scope, false);
    make_native_fn(
        scope,
        cb_import_scripts_call,
        "importScripts",
        0,
        Some(flag.into()),
    )
    .unwrap()
    .into()
}

fn strict_resolve_import_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw: &str,
    shim: Local<'_, v8::Object>,
) -> Option<String> {
    let worker_url = prop_str(scope, shim, "_url").filter(|s| !s.is_empty());
    let try_parse = |sc: &mut v8::PinScope<'_, '_>, u: &str, b: Option<&str>| -> Option<String> {
        v8::tc_scope!(let tc, sc);
        let u_ctor = prop_fn(tc, global, "URL")?;
        let uv = v8_str(tc, u);
        let inst = match b {
            Some(base_s) => {
                let bv = v8_str(tc, base_s);
                u_ctor.new_instance(tc, &[uv.into(), bv.into()])
            }
            None => u_ctor.new_instance(tc, &[uv.into()]),
        };
        if tc.has_caught() {
            tc.reset();
            return None;
        }
        inst.and_then(|o| get_prop(tc, o, "href"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(tc))
    };
    if let Some(ref wu) = worker_url {
        if let Some(href) = try_parse(scope, raw, Some(wu)) {
            return Some(href);
        }
        if raw.starts_with('/') {
            if let Some(rest) = wu
                .strip_prefix("blob:")
                .or_else(|| wu.strip_prefix("BLOB:"))
                .or_else(|| wu.strip_prefix("filesystem:"))
                .or_else(|| wu.strip_prefix("FILESYSTEM:"))
            {
                if let Ok(parsed) = url::Url::parse(rest) {
                    let origin_base = format!("{}/", parsed.origin().ascii_serialization());
                    if let Some(href) = try_parse(scope, raw, Some(&origin_base)) {
                        return Some(href);
                    }
                }
            }
        }
        return None;
    }
    let page_href = prop_obj(scope, global, "location")
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty());
    try_parse(scope, raw, page_href.as_deref())
}

webidl_cb!(pub(crate) fn cb_import_scripts_call(scope, args) {
    if args.data().is_boolean() {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to execute 'importScripts' on 'WorkerGlobalScope': Module scripts don't support importScripts().",
        );
        return;
    }
    let cur_global = scope.get_current_context().global(scope);
    let Some(pair) = as_arr(args.data()) else {
        return;
    };
    let Some(shim) = idx_obj(scope, pair, 1) else {
        return;
    };
    let global = idx_obj(scope, pair, 2).unwrap_or(cur_global);

    // HTML §10.2.5.1 step 2-4: stringify & parse ALL URLs upfront before fetching or executing any.
    let argc = args.length();
    if argc == 0 {
        return;
    }
    let mut raw_urls = Vec::with_capacity(argc as usize);
    for i in 0..argc {
        let Some(js_s) = args.get(i).to_string(scope) else {
            return;
        };
        raw_urls.push(js_s.to_rust_string_lossy(scope));
    }
    let blob_objs = prop_obj(scope, global, "__blobObjs");
    type ImportScriptTarget<'s> = (String, String, Option<Option<Local<'s, v8::Value>>>);
    let mut resolved_targets: Vec<ImportScriptTarget<'_>> = Vec::with_capacity(raw_urls.len());
    for raw in raw_urls {
        let Some(u) = strict_resolve_import_url(scope, global, &raw, shim) else {
            throw_dom_exception(
                scope,
                &format!(
                    "Failed to execute 'importScripts' on 'WorkerGlobalScope': The URL '{raw}' is invalid."
                ),
                "SyntaxError",
            );
            return;
        };
        let prepared_blob = {
            let ul = u.to_ascii_lowercase();
            ul.starts_with("blob:") || ul.starts_with("filesystem:")
        }
        .then(|| {
            let (caller_origin, caller_part) =
                super::worker_core::context_partition_key(scope, global);
            if let Some(entry) = crate::worker_bridge::blob_registry_get_for_context(
                scope,
                &u,
                &caller_origin,
                &caller_part,
            ) {
                if entry.mime.trim().is_empty() || is_worker_js_mime(&entry.mime) {
                    let s = String::from_utf8_lossy(&entry.bytes);
                    Some(v8_str(scope, &s).into())
                } else {
                    None
                }
            } else {
                blob_objs
                    .and_then(|bo| get_prop(scope, bo, &u))
                    .and_then(as_obj)
                    .and_then(|b| {
                        let mime_ok = prop_str(scope, b, "type")
                            .is_none_or(|t| t.trim().is_empty() || is_worker_js_mime(&t));
                        if !mime_ok {
                            return None;
                        }
                        let bv = get_prop(scope, b, "_bytes")?;
                        let view = Local::<v8::ArrayBufferView>::try_from(bv).ok()?;
                        let mut bytes = vec![0u8; view.byte_length()];
                        view.copy_contents(&mut bytes);
                        let s = String::from_utf8_lossy(&bytes);
                        Some(v8_str(scope, &s).into())
                    })
            }
        });
        resolved_targets.push((raw, u, prepared_blob));
    }

    let wself_raw = prop_obj(scope, shim, "_workerRaw");
    let worker_origin = wself_raw
        .and_then(|ws| get_prop(scope, ws, "origin"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();

    for (raw, u, prepared_blob) in resolved_targets {
        let loaded_opt: Option<(Local<v8::Value>, String)> = match prepared_blob {
            Some(snap) => snap.map(|t| (t, u.clone())),
            None => prop_obj(scope, shim, "_imported")
                .and_then(|m| get_prop(scope, m, &u))
                .filter(|v| v.is_string())
                .map(|t| (t, u.clone()))
                .or_else(|| {
                    let (loaded, final_url) = load_import_script_sync(scope, global, &u)?;
                    if final_url == u {
                        let imp_map = prop_obj(scope, shim, "_imported").unwrap_or_else(|| {
                            let m = v8::Object::new(scope);
                            set_prop(scope, shim, "_imported", m.into());
                            m
                        });
                        set_prop(scope, imp_map, &u, loaded);
                    }
                    Some((loaded, final_url))
                }),
        };
        let Some((text_v, final_url)) = loaded_opt else {
            throw_dom_exception(
                scope,
                &format!(
                    "Failed to execute 'importScripts' on 'WorkerGlobalScope': The script at '{raw}' failed to load."
                ),
                "NetworkError",
            );
            return;
        };
        let lower_final = final_url.to_ascii_lowercase();
        let muted_errors = (lower_final.starts_with("http:") || lower_final.starts_with("https:"))
            && (worker_origin == "null"
                || (!worker_origin.is_empty()
                    && url::Url::parse(&final_url)
                        .ok()
                        .map(|p| p.origin().ascii_serialization())
                        .is_some_and(|fo| fo != worker_origin)));
        let code_s = text_v.to_rust_string_lossy(scope);
        if let Some(ws_raw) = wself_raw {
            if let Some(res) = eval_script_in_worker_context(
                scope,
                global,
                ws_raw,
                &code_s,
                Some(&final_url),
                !muted_errors,
            ) {
                if !matches!(res, ClassicEvalResult::Ok) {
                    if muted_errors {
                        throw_dom_exception(
                            scope,
                            &format!(
                                "Failed to execute 'importScripts' on 'WorkerGlobalScope': The script at '{raw}' failed to execute."
                            ),
                            "NetworkError",
                        );
                    }
                    return;
                }
                continue;
            }
        }
        if let Some(src) = text_v.to_string(scope) {
            let compiled = diting_runtime::vm::with_internal_codegen_allowed(scope, |s| {
                let name = v8_str(s, &final_url);
                let host_opts = diting_runtime::modules::ScriptHostOptions {
                    base_url: if muted_errors {
                        String::new()
                    } else {
                        final_url.clone()
                    },
                    credentials: "same-origin".to_string(),
                    opaque_base: muted_errors,
                    ..Default::default()
                };
                let host_opts_v8 = host_opts.to_v8(s);
                let origin = v8::ScriptOrigin::new(
                    s,
                    name.into(),
                    0,
                    0,
                    !muted_errors,
                    -1,
                    None,
                    false,
                    false,
                    false,
                    Some(host_opts_v8),
                );
                v8::Script::compile(s, src, Some(&origin))
            });
            let Some(script) = compiled else {
                return;
            };
            if script.run(scope).is_none() {
                return;
            }
        }
    }
});
