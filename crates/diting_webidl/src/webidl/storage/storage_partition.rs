//! Web Storage origin/sandbox/opaque-URL access checks, third-party `StorageKey`
//! partitioning, UTF-16 quota measurement, and same-partition `StorageEvent`
//! fan-out across same-tab browsing contexts.
//!
//! Split out of `storage_api.rs` and shared with `BroadcastChannel` partitioning.

use super::storage_api::storage_origin;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_obj, istr, priv_get, priv_get_arr, prop_obj,
};
use crate::webidl::core::value_families::call_method;
use v8::Local;

pub(crate) enum StorageAccessErr {
    Sandboxed,
    OpaqueData,
}

pub(crate) fn win_raw_url(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>) -> String {
    if let Some(u) = priv_get(scope, win, b"diting#iframeUrl")
        .filter(|v| v.is_string() && v.boolean_value(scope))
    {
        return u.to_rust_string_lossy(scope);
    }
    let uk = istr(scope, b"_url");
    if let Some(u) = win
        .has_own_property(scope, uk.into())
        .unwrap_or(false)
        .then(|| win.get(scope, uk.into()))
        .flatten()
        .filter(|v| v.is_string() && v.boolean_value(scope))
    {
        return u.to_rust_string_lossy(scope);
    }
    let lk = istr(scope, b"location");
    let hk = istr(scope, b"href");
    win.get(scope, lk.into())
        .and_then(as_obj)
        .and_then(|loc| loc.get(scope, hk.into()))
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

use crate::webidl::iframe::iframe_nav::url_inherits_parent_origin;

fn is_data_url(u: &str) -> bool {
    u.len() >= 5 && u.as_bytes()[..5].eq_ignore_ascii_case(b"data:")
}

fn frame_el_lacks_allow_same_origin(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> bool {
    let Some(fe) = crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, win) else {
        return false;
    };
    let sb = istr(scope, b"sandbox");
    let has_sb = call_method(scope, fe, "hasAttribute", &[sb.into()])
        .is_some_and(|v| v.boolean_value(scope));
    if !has_sb {
        return false;
    }
    let raw = call_method(scope, fe, "getAttribute", &[sb.into()])
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    !raw.split_ascii_whitespace()
        .any(|tok| tok.eq_ignore_ascii_case("allow-same-origin"))
}

fn raw_parent_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cur: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(fe) = crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, cur) {
        let pwk = istr(scope, b"_parentWin");
        if let Some(pw) = fe.get(scope, pwk.into()).and_then(as_obj) {
            return Some(pw);
        }
        return Some(scope.get_current_context().global(scope));
    }
    let pk = istr(scope, b"parent");
    cur.get(scope, pk.into()).and_then(as_obj)
}

pub(crate) fn check_win_storage_access(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> Result<(), StorageAccessErr> {
    let fek = istr(scope, b"frameElement");
    let mut cur = win;
    let mut inherits = true;
    for _ in 0..16 {
        if inherits && frame_el_lacks_allow_same_origin(scope, cur) {
            return Err(StorageAccessErr::Sandboxed);
        }
        let u = win_raw_url(scope, cur);
        let is_subframe = crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, cur).is_some()
            || (cur.has_own_property(scope, fek.into()).unwrap_or(false)
                && cur
                    .get(scope, fek.into())
                    .is_some_and(|v| !v.is_null_or_undefined()));
        if inherits && is_subframe && is_data_url(&u) {
            return Err(StorageAccessErr::OpaqueData);
        }
        if !url_inherits_parent_origin(&u) {
            inherits = false;
            break;
        }
        let Some(next) = raw_parent_win(scope, cur) else {
            break;
        };
        if next.strict_equals(cur.into()) {
            break;
        }
        cur = next;
    }
    let _ = inherits;
    Ok(())
}

pub(crate) fn schemeful_site_for_origin(origin: &str) -> String {
    let Ok(u) = url::Url::parse(origin) else {
        return origin.to_string();
    };
    let scheme = u.scheme();
    let Some(host) = u.host_str() else {
        return origin.to_string();
    };
    let host_lc = host.trim_end_matches('.').to_ascii_lowercase();
    if u.host()
        .is_some_and(|h| matches!(h, url::Host::Ipv4(_) | url::Host::Ipv6(_)))
        || !host_lc.contains('.')
    {
        return format!("{scheme}://{host_lc}");
    }
    let reg = diting_runtime::registrable_domain(&host_lc).unwrap_or_else(|| {
        let labels: Vec<&str> = host_lc.split('.').collect();
        let n = labels.len();
        format!("{}.{}", labels[n - 2], labels[n - 1])
    });
    format!("{scheme}://{reg}")
}

pub(crate) fn resolve_win_origin(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> Option<String> {
    let mut cur = win;
    for _ in 0..16 {
        let u = win_raw_url(scope, cur);
        if !url_inherits_parent_origin(&u) {
            if let Some(o) = diting_runtime::whatwg_url_origin_str(&u)
                && !o.is_empty()
                && o != "null"
            {
                return Some(o);
            }
            return storage_origin(scope, cur);
        }
        let Some(next) = raw_parent_win(scope, cur) else {
            return storage_origin(scope, cur);
        };
        if next.strict_equals(cur.into()) {
            return storage_origin(scope, cur);
        }
        cur = next;
    }
    None
}

/// Returns `(serialized_origin, partitioned_storage_key)` for `win`, or `None` for
/// standalone unsandboxed `about:blank`.
pub(crate) fn win_storage_identity(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<(String, String)> {
    let frame_origin = resolve_win_origin(scope, win)?;
    if !win.strict_equals(global.into())
        && let Some(fe) = crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, win)
        && crate::webidl::core::v8_util::prop_bool(scope, fe, "_isAuxPopup")
    {
        return Some((frame_origin.clone(), frame_origin));
    }
    let Some(top_origin) =
        resolve_win_origin(scope, global).or_else(|| storage_origin(scope, global))
    else {
        return Some((frame_origin.clone(), frame_origin));
    };
    let top_site = schemeful_site_for_origin(&top_origin);
    let frame_site = schemeful_site_for_origin(&frame_origin);
    let mut cross_site_ancestor = false;
    let mut cur = win;
    for _ in 0..16 {
        let Some(next) = raw_parent_win(scope, cur) else {
            break;
        };
        if next.strict_equals(cur.into()) || next.strict_equals(global.into()) {
            break;
        }
        if let Some(anc_orig) = resolve_win_origin(scope, next)
            && schemeful_site_for_origin(&anc_orig) != top_site
        {
            cross_site_ancestor = true;
            break;
        }
        cur = next;
    }
    let storage_key = if frame_site != top_site {
        format!("{frame_origin}^0{top_site}")
    } else if cross_site_ancestor {
        format!("{frame_origin}^31")
    } else {
        frame_origin.clone()
    };
    Some((frame_origin, storage_key))
}

pub(crate) fn storage_ctx_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    priv_get_arr(scope, global, b"diting#g:storageCtx")
}

pub(crate) fn storage_backing_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Array>,
) -> Local<'s, v8::Object> {
    idx_obj(scope, backing, 2).unwrap_or_else(|| scope.get_current_context().global(scope))
}

fn collect_tab_windows<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'s, v8::Object>,
    seen: Local<'_, v8::Set>,
    out: &mut Vec<Local<'s, v8::Object>>,
) {
    if seen.has(scope, win.into()).unwrap_or(false) {
        return;
    }
    let _ = seen.add(scope, win.into());
    out.push(win);
    let dk = istr(scope, b"document");
    let Some(doc) = win.get(scope, dk.into()).and_then(as_obj) else {
        return;
    };
    let q: Local<v8::Value> = istr(scope, b"iframe").into();
    let Some(frames) = call_method(scope, doc, "querySelectorAll", &[q]).and_then(as_obj) else {
        return;
    };
    let lk = istr(scope, b"length");
    let len = frames
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let cwk = istr(scope, b"contentWindow");
    for i in 0..len {
        if let Some(fr) = idx_obj(scope, frames, i) {
            let child = crate::webidl::core::v8_util::priv_get_obj(scope, fr, b"diting#iframeWin")
                .or_else(|| prop_obj(scope, fr, "_iframeWin"))
                .or_else(|| {
                    fr.get(scope, cwk.into()).and_then(as_obj).map(|cw| {
                        crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, cw)
                    })
                });
            if let Some(cw) = child
                && !cw.is_proxy()
            {
                collect_tab_windows(scope, cw, seen, out);
            }
        }
    }
}

pub(crate) fn storage_notify(
    scope: &mut v8::PinScope<'_, '_>,
    backing: Local<'_, v8::Array>,
    persistent: bool,
    key: Option<&str>,
    old_val: Option<&str>,
    new_val: Option<&str>,
) {
    let global = scope.get_current_context().global(scope);
    let source_win = storage_backing_owner(scope, backing);
    v8::tc_scope!(let tc, scope);
    if check_win_storage_access(tc, source_win).is_err() {
        return;
    }
    let source_ident = win_storage_identity(tc, global, source_win);
    let url_str = {
        let lk = istr(tc, b"location");
        source_win
            .get(tc, lk.into())
            .and_then(as_obj)
            .and_then(|loc| {
                let hk = istr(tc, b"href");
                loc.get(tc, hk.into())
            })
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_else(|| win_raw_url(tc, source_win))
    };
    fn opt_s<'s>(sc: &mut v8::PinScope<'s, '_>, s: Option<&str>) -> Local<'s, v8::Value> {
        match s {
            Some(x) => v8::String::new(sc, x).unwrap().into(),
            None => v8::null(sc).into(),
        }
    }
    let k_val = opt_s(tc, key);
    let o_val = opt_s(tc, old_val);
    let n_val = opt_s(tc, new_val);
    let url_v: Local<v8::Value> = v8::String::new(tc, &url_str).unwrap().into();

    if let Some(cb) = priv_get(tc, global, b"diting#g:onStorageMutation").and_then(as_fn) {
        let origin_s = source_ident
            .as_ref()
            .map(|(orig, _)| orig.as_str())
            .unwrap_or("");
        let orig_v: Local<v8::Value> = v8::String::new(tc, origin_s).unwrap().into();
        let loc_v: Local<v8::Value> = v8::Boolean::new(tc, persistent).into();
        let _ = cb.call(tc, global.into(), &[orig_v, loc_v, k_val, o_val, n_val]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }

    let sek = istr(tc, b"StorageEvent");
    let Some(se_ctor) = global.get(tc, sek.into()).and_then(as_fn) else {
        return;
    };
    let seen = v8::Set::new(tc);
    let mut all_wins = Vec::new();
    collect_tab_windows(tc, global, seen, &mut all_wins);

    let area_prop = if persistent {
        "localStorage"
    } else {
        "sessionStorage"
    };
    for win in all_wins {
        if win.strict_equals(source_win.into()) {
            continue;
        }
        v8::tc_scope!(let itc, tc);
        if check_win_storage_access(itc, win).is_err() {
            continue;
        }
        let cand_ident = win_storage_identity(itc, global, win);
        let same_partition = match (&source_ident, &cand_ident) {
            (Some(a), Some(b)) => a == b,
            (None, None) => true,
            _ => false,
        };
        if !same_partition {
            continue;
        }
        let ak = v8::String::new(itc, area_prop).unwrap();
        let area = win
            .get(itc, ak.into())
            .unwrap_or_else(|| v8::null(itc).into());
        if itc.has_caught() {
            diting_runtime::tc_reset_safe!(itc);
            continue;
        }
        let init = v8::Object::new(itc);
        for (k, v) in [
            ("key", k_val),
            ("oldValue", o_val),
            ("newValue", n_val),
            ("url", url_v),
            ("storageArea", area),
        ] {
            let ks = v8::String::new(itc, k).unwrap();
            let _ = init.set(itc, ks.into(), v);
        }
        let st_s: Local<v8::Value> = istr(itc, b"storage").into();
        if let Some(ev) = se_ctor.new_instance(itc, &[st_s, init.into()]) {
            // HTML §11.2.1: queue a task to dispatch the StorageEvent asynchronously.
            // Store the backing window (`win`) rather than a pre-fetched `WindowProxy`
            // so if the frame navigates cross-origin before the task runs we drop
            // the stale event instead of invoking `dispatchEvent` on a cross-origin proxy.
            let pack = v8::Array::new(itc, 2);
            pack.set_index(itc, 0, ev.into());
            pack.set_index(itc, 1, win.into());
            if let Some(cb) = v8::Function::builder(
                |scope: &mut v8::PinScope<'_, '_>,
                 args: v8::FunctionCallbackArguments<'_>,
                 rv: v8::ReturnValue<'_>| {
                    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
                        let Some(arr) = as_arr(args.data()) else {
                            return;
                        };
                        let (Some(ev), Some(win)) =
                            (arr.get_index(scope, 0), idx_obj(scope, arr, 1))
                        else {
                            return;
                        };
                        let global = scope.get_current_context().global(scope);
                        let is_subframe = !win.strict_equals(global.into());
                        if is_subframe
                            && !crate::webidl::iframe::iframe_proxy::is_iframe_win_live(scope, win)
                        {
                            return;
                        }
                        let et = if is_subframe {
                            crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(
                                scope, global, win,
                            )
                        } else {
                            win
                        };
                        let saved_inc = if is_subframe {
                            Some(crate::webidl::iframe::iframe_nav::swap_incumbent_window(
                                scope,
                                global,
                                win.into(),
                            ))
                        } else {
                            None
                        };
                        let _ = call_method(scope, et, "dispatchEvent", &[ev]);
                        if let Some(prev) = saved_inc {
                            crate::webidl::iframe::iframe_nav::restore_incumbent_window(
                                scope, global, prev,
                            );
                        }
                        // Reflect iframe `<body onstorage="...">` onto iframe window if no JS `window.onstorage` ran,
                        // enforcing iframe sandbox `allow-scripts` + CSP `script-src-attr` inside the real child context.
                        if !win.strict_equals(global.into()) {
                            let pending_code: Option<String> = {
                                v8::tc_scope!(let btc, scope);
                                let ok = istr(btc, b"onstorage");
                                let has_fn = win
                                    .get(btc, ok.into())
                                    .is_some_and(|v| v.is_function());
                                let mut out_code = None;
                                if !has_fn {
                                    let dk = istr(btc, b"document");
                                    let bk = istr(btc, b"body");
                                    if let Some(doc_obj) = win.get(btc, dk.into()).and_then(as_obj)
                                        && let Some(body) = doc_obj.get(btc, bk.into()).and_then(as_obj)
                                        {
                                            let ak = istr(btc, b"onstorage");
                                            if let Some(code) = call_method(btc, body, "getAttribute", &[ak.into()])
                                                .filter(|v| v.is_string())
                                                .map(|v| v.to_rust_string_lossy(btc))
                                                .filter(|s| !s.is_empty())
                                            {
                                                let allowed = crate::webidl::security::csp_report::check_iframe_script_attr_csp(
                                                    btc,
                                                    global,
                                                    doc_obj,
                                                    Some(body),
                                                    &code,
                                                );
                                                if allowed {
                                                    out_code = Some(code);
                                                }
                                            }
                                        }
                                }
                                if btc.has_caught() && !btc.has_terminated() {
                                    btc.reset();
                                }
                                out_code
                            };
                            if let Some(code) = pending_code
                                && let Some(child_ctx) =
                                    crate::webidl::iframe::iframe_context::ensure_child_context_for_win(
                                        scope, global, win,
                                    )
                                {
                                    let saved_inc = crate::webidl::iframe::iframe_nav::swap_incumbent_window(
                                        scope,
                                        global,
                                        win.into(),
                                    );
                                    let ev_g = v8::Global::new(scope, ev);
                                    {
                                        let cscope = &mut v8::ContextScope::new(scope, child_ctx);
                                        v8::tc_scope!(let ctc, cscope);
                                        let wrapped = format!("(function(event){{\n{code}\n}})");
                                        if let Some(src_s) = v8::String::new(ctc, &wrapped)
                                            && let Some(script) = v8::Script::compile(ctc, src_s, None)
                                                && let Some(fn_v) = script.run(ctc).and_then(as_fn) {
                                                    let recv = child_ctx.global(ctc);
                                                    let ev_l = Local::new(ctc, &ev_g);
                                                    let _ = fn_v.call(ctc, recv.into(), &[ev_l]);
                                                }
                                        if ctc.has_caught() && !ctc.has_terminated() {
                                            ctc.reset();
                                        }
                                    }
                                    crate::webidl::iframe::iframe_nav::restore_incumbent_window(
                                        scope, global, saved_inc,
                                    );
                                }
                        }
                    });
                },
            )
            .data(pack.into())
            .build(itc)
            {
                let stk = istr(itc, b"setTimeout");
                if let Some(st) = global
                    .get(itc, stk.into())
                    .and_then(as_fn)
                {
                    let z = v8::Integer::new(itc, 0);
                    let _ = st.call(itc, global.into(), &[cb.into(), z.into()]);
                }
            }
        }
    }
}

pub(crate) fn storage_used_bytes_excluding(
    scope: &mut v8::PinScope<'_, '_>,
    data: Local<'_, v8::Object>,
    exclude_key: Local<'_, v8::String>,
) -> usize {
    let Some(keys) = data.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) else {
        return 0;
    };
    let mut total = 0usize;
    for i in 0..keys.length() {
        let Some(kv) = keys.get_index(scope, i).and_then(|v| v.to_string(scope)) else {
            continue;
        };
        if kv.strict_equals(exclude_key.into()) {
            continue;
        }
        let k_units = kv.length();
        let v_units = data
            .get(scope, kv.into())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.length())
            .unwrap_or(0);
        total = total.saturating_add(k_units.saturating_add(v_units).saturating_mul(2));
    }
    total
}
