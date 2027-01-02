//! Dynamic `<script>` evaluation, script-context registration, and retry-scheme
//! helpers split out of `script_prep.rs`.

use v8::{self, Local};

use crate::webidl::core::v8_util::prop_obj;
use crate::webidl::fetch::blob_form::{call_method, get_prop, v8_str};

pub(super) fn push_script_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    _ops: Local<'_, v8::Object>,
    base_url: &str,
    nonce: &str,
    referrer: Option<&str>,
) {
    crate::document::push_script_ctx(scope, base_url, nonce);
    if let Some(rf) = referrer.filter(|r| !r.is_empty()) {
        crate::document::register_script_ctx(scope, rf, base_url, nonce);
    }
}

pub(super) fn pop_script_ctx(scope: &mut v8::PinScope<'_, '_>, _ops: Local<'_, v8::Object>) {
    crate::document::pop_script_ctx(scope);
}

pub(super) fn doc_base_url_for_script(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script: Option<Local<'_, v8::Object>>,
) -> String {
    script
        .and_then(|s| get_prop(scope, s, "baseURI"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            prop_obj(scope, global, "document")
                .and_then(|d| get_prop(scope, d, "baseURI"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            prop_obj(scope, global, "location")
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "about:blank".to_string())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn global_eval_code(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
    code: Local<'_, v8::Value>,
    url: Option<Local<'_, v8::Value>>,
    nonce: &str,
    muted_errors: bool,
) {
    global_eval_code_opts(
        scope,
        global,
        ops,
        nid,
        code,
        url,
        nonce,
        muted_errors,
        url.is_some(),
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn global_eval_code_opts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
    code: Local<'_, v8::Value>,
    url: Option<Local<'_, v8::Value>>,
    nonce: &str,
    muted_errors: bool,
    ignore_destructive_writes: bool,
) {
    let prev = call_method(scope, ops, "op_current_script_swap", &[nid])
        .unwrap_or_else(|| v8::undefined(scope).into());
    let prev_idw = if ignore_destructive_writes {
        let cur = crate::webidl::core::v8_util::priv_get_i32(
            scope,
            global,
            b"diting#g:ignoreDestructiveWrites",
        )
        .unwrap_or(0);
        let nxt = v8::Integer::new(scope, cur + 1);
        crate::webidl::core::v8_util::priv_set(
            scope,
            global,
            b"diting#g:ignoreDestructiveWrites",
            nxt.into(),
        );
        Some(cur)
    } else {
        None
    };
    let url_s = url
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty());
    let base_s = url_s
        .clone()
        .unwrap_or_else(|| doc_base_url_for_script(scope, global, None));
    let origin_name = url_s.as_deref().unwrap_or(&base_s).to_string();
    let host_opts = diting_runtime::modules::ScriptHostOptions {
        base_url: if muted_errors {
            String::new()
        } else {
            base_s.clone()
        },
        nonce: nonce.to_string(),
        credentials: "same-origin".to_string(),
        referrer_policy: String::new(),
        opaque_base: muted_errors,
    };
    push_script_ctx(scope, ops, &base_s, nonce, Some(&origin_name));
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(code_str) = code.to_string(tc) {
            let name_v = v8_str(tc, &origin_name);
            let opts_v8 = diting_runtime::modules::host_options::to_v8(&host_opts, tc);
            let origin = v8::ScriptOrigin::new(
                tc,
                name_v.into(),
                0,
                0,
                !muted_errors,
                -1,
                None,
                false,
                false,
                false,
                Some(opts_v8),
            );
            let src_s = code_str.to_rust_string_lossy(tc);
            if let Some((compiled, pending_cache)) =
                diting_runtime::vm::code_cache::compile_classic_cached_deferred_store(
                    tc,
                    &src_s,
                    code_str,
                    Some(&origin),
                )
            {
                let sid = compiled.script_id();
                crate::document::register_script_id_options(tc, sid, host_opts.clone());
                crate::document::register_script_source(tc, sid, &src_s);
                let saved_cped = diting_runtime::modules::host_options::enter_cped(&host_opts, tc);
                let run_res = compiled.run(tc);
                if let Some(prev) = saved_cped {
                    tc.set_continuation_preserved_embedder_data(prev);
                }
                if let Some(pending) = pending_cache
                    && run_res.is_some()
                    && !tc.has_caught()
                    && !tc.is_execution_terminating()
                {
                    diting_runtime::vm::code_cache::store_classic_code_cache_after_run(
                        tc, compiled, pending,
                    );
                }
            }
        }
        if tc.has_caught() {
            let ex = tc.exception();
            let (line, col) = tc
                .message()
                .map(|m| {
                    (
                        m.get_line_number(tc).unwrap_or(0) as i32,
                        (m.get_start_column() as i32).saturating_add(1),
                    )
                })
                .unwrap_or((0, 0));
            diting_runtime::tc_reset_safe!(tc);
            ex.map(|e| (e, line, col))
        } else {
            None
        }
    };
    pop_script_ctx(scope, ops);
    if let Some(prev_val) = prev_idw {
        let pv = v8::Integer::new(scope, prev_val);
        crate::webidl::core::v8_util::priv_set(
            scope,
            global,
            b"diting#g:ignoreDestructiveWrites",
            pv.into(),
        );
    }
    if let Some((e, line, col)) = caught {
        if muted_errors {
            let mv = v8_str(scope, "Script error.");
            let sv = v8_str(scope, "");
            let z = v8::Integer::new(scope, 0);
            let nl: Local<v8::Value> = v8::null(scope).into();
            let _ = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:reportUncaught",
                &[mv.into(), sv.into(), z.into(), nl, z.into()],
            );
        } else {
            let lv = v8::Integer::new(scope, line);
            let cv = v8::Integer::new(scope, col);
            let u_arg: Local<v8::Value> = url.unwrap_or_else(|| v8_str(scope, "").into());
            let _ = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:reportUncaughtError",
                &[e, u_arg, lv.into(), cv.into()],
            );
        }
    }
    let _ = call_method(scope, ops, "op_current_script_swap", &[prev]);
}

pub(super) fn is_retryable_http_url(url: &str) -> bool {
    let t = url.trim_start();
    t.len() >= 7 && t[..7].eq_ignore_ascii_case("http://")
        || t.len() >= 8 && t[..8].eq_ignore_ascii_case("https://")
}

pub(super) fn dispatch_written_script_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
    enid_i: i32,
    with_anchor: bool,
) {
    let fire = |scope: &mut v8::PinScope<'_, '_>| {
        v8::tc_scope!(let tc, scope);
        if let Some(ec) = crate::webidl::core::v8_util::prop_fn(tc, global, "Event") {
            let ty = v8_str(tc, ev_type);
            if let Some(ev) = ec.new_instance(tc, &[ty.into()]) {
                let _ = crate::webidl::core::v8_util::priv_call(
                    tc,
                    global,
                    b"diting#g:markTrusted",
                    &[ev.into()],
                );
                let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
            }
        }
    };
    if with_anchor && enid_i > 0 {
        let prev = crate::webidl::core::v8_util::priv_get_i32(
            scope,
            global,
            b"diting#g:parserWriteAnchor",
        )
        .unwrap_or(0);
        crate::webidl::core::v8_util::priv_set_i32(
            scope,
            global,
            b"diting#g:parserWriteAnchor",
            enid_i,
        );
        fire(scope);
        crate::webidl::core::v8_util::priv_set_i32(
            scope,
            global,
            b"diting#g:parserWriteAnchor",
            prev,
        );
    } else {
        fire(scope);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn store_written_defer_result(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
    body: Option<Local<'_, v8::Value>>,
    url: &str,
    nonce: &str,
    muted: bool,
    failed: bool,
) -> bool {
    use crate::webidl::core::v8_util::{as_obj, priv_get_arr, prop_bool, prop_i32, set_prop_bool};
    use crate::webidl::fetch::blob_form::set_prop;
    if !prop_bool(scope, script, "_ditingWrittenDefer") {
        return false;
    }
    let Some(q) = priv_get_arr(scope, global, b"diting#g:writtenDeferQueue") else {
        return false;
    };
    let Some(nid_i) =
        crate::dom_wrapper::dom_node_nid_opt(scope, script).and_then(|v| v.int32_value(scope))
    else {
        return false;
    };
    for i in 0..q.length() {
        let Some(item) = q.get_index(scope, i).and_then(as_obj) else {
            continue;
        };
        if prop_i32(scope, item, "nid") == Some(nid_i) {
            set_prop_bool(scope, item, "ready", true);
            set_prop_bool(scope, item, "failed", failed);
            set_prop_bool(scope, item, "muted", muted);
            let uv = v8_str(scope, url);
            let nv = v8_str(scope, nonce);
            set_prop(scope, item, "url", uv.into());
            set_prop(scope, item, "nonce", nv.into());
            if let Some(b) = body {
                set_prop(scope, item, "body", b);
            }
            return true;
        }
    }
    false
}

/// Returns `true` if any parser-inserted `document.write("<script defer src>")`
/// script is still waiting for its network fetch before `DOMContentLoaded`.
pub fn has_pending_written_defer_scripts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    use crate::webidl::core::v8_util::{as_obj, priv_get_arr, prop_bool};
    let Some(q) = priv_get_arr(scope, global, b"diting#g:writtenDeferQueue") else {
        return false;
    };
    for i in 0..q.length() {
        if let Some(item) = q.get_index(scope, i).and_then(as_obj)
            && !prop_bool(scope, item, "ready")
        {
            return true;
        }
    }
    false
}

/// Execute all queued `document.write("<script defer src>")` scripts in
/// document insertion order right before `DOMContentLoaded` (HTML §4.12.1.1).
pub fn flush_written_defer_scripts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    use crate::webidl::core::v8_util::{
        as_obj, priv_get_arr, priv_set, prop_bool, prop_i32, prop_str,
    };
    let Some(q) = priv_get_arr(scope, global, b"diting#g:writtenDeferQueue") else {
        return;
    };
    let len = q.length();
    if len == 0 {
        return;
    }
    let empty = v8::Array::new(scope, 0);
    priv_set(scope, global, b"diting#g:writtenDeferQueue", empty.into());
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    for i in 0..len {
        let Some(item) = q.get_index(scope, i).and_then(as_obj) else {
            continue;
        };
        let Some(el) = prop_obj(scope, item, "script") else {
            continue;
        };
        if crate::webidl::iframe::iframe_scripts::is_script_moved_from_prep_doc(
            scope, global, el, None,
        ) {
            continue;
        }
        let nid_i = prop_i32(scope, item, "nid").unwrap_or(0);
        let nid_v: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
        let failed = prop_bool(scope, item, "failed") || !prop_bool(scope, item, "ready");
        let body = get_prop(scope, item, "body").filter(|v| !v.is_null_or_undefined());
        let nonce_s = prop_str(scope, item, "nonce").unwrap_or_default();
        let muted = prop_bool(scope, item, "muted");
        if !failed {
            if let Some(b) = body {
                let url = get_prop(scope, item, "url");
                global_eval_code_opts(scope, global, ops, nid_v, b, url, &nonce_s, muted, true);
            }
            dispatch_written_script_event(scope, global, el, "load", nid_i, false);
        } else {
            dispatch_written_script_event(scope, global, el, "error", nid_i, false);
        }
    }
}

pub(super) fn dispatch_simple_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(ec) = crate::webidl::core::v8_util::prop_fn(tc, global, "Event") {
        let ty = v8_str(tc, ev_type);
        if let Some(ev) = ec.new_instance(tc, &[ty.into()]) {
            let _ = crate::webidl::core::v8_util::priv_call(
                tc,
                global,
                b"diting#g:markTrusted",
                &[ev.into()],
            );
            let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
        }
    }
}

pub(super) fn release_script_rb(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
) {
    if crate::webidl::core::v8_util::prop_bool(scope, script, "_ditingScriptRB") {
        crate::webidl::core::v8_util::set_prop_bool(scope, script, "_ditingScriptRB", false);
        crate::webidl::perf::perf_api::bump_render_blockers(scope, global, -1);
    }
}
