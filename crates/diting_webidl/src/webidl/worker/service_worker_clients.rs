//! Service Worker iframe client tracking, per-iframe `ServiceWorkerContainer`
//! attachment, active-scope lookup, and `Clients.matchAll` / `Clients.get`
//! resolution. Split out of `service_worker_fetch.rs` to stay under the
//! 1,500-line cap.

use v8::Local;

use super::service_worker::{
    RE_REG_OBJ, RE_SCOPE, RE_SW_OBJ, RE_UNREGISTERED, ST_CONTROLLER, ST_INTERNAL_DEPTH,
    def_own_val, doc_href_and_origin, ensure_sw_state, find_matching_reg_entry,
    make_sw_client_obj_for, make_worker_sw_container, peek_sw_state, sync_sw_from_host, url_origin,
};
use crate::webidl::core::v8_util::{
    as_arr, as_fn, idx_arr, idx_bool, idx_fn, idx_i32, idx_obj, idx_str_lossy, priv_get, priv_set,
    prop_obj, webidl_cb,
};
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::dom::domcore_node::ops_obj;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};

const SW_CLIENTS_PRIV: &[u8] = b"diting#swIframeClients";
const SW_CLIENT_SEQ_PRIV: &[u8] = b"diting#swClientSeq";

// pack: [0] fn, [1] top_nav, [2] iwin
webidl_cb!(fn cb_iframe_nav_method_proxy(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let f = idx_fn(scope, pack, 0)?;
    let top_nav = pack.get_index(scope, 1)?;
    let iwin = pack.get_index(scope, 2)?;
    let argc = args.length().max(0) as usize;
    let mut fwd = Vec::with_capacity(argc);
    for i in 0..argc {
        fwd.push(args.get(i as i32));
    }
    let prev_realm = crate::webidl::core::v8_util::priv_get(
        scope,
        global,
        crate::webidl::iframe::iframe_win_native::PRIV_CURRENT_REALM_WIN,
    )
    .unwrap_or_else(|| v8::undefined(scope).into());
    priv_set(
        scope,
        global,
        crate::webidl::iframe::iframe_win_native::PRIV_CURRENT_REALM_WIN,
        iwin,
    );
    let saved_inc = crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, iwin);
    let res = f.call(scope, top_nav, &fwd);
    crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved_inc);
    priv_set(
        scope,
        global,
        crate::webidl::iframe::iframe_win_native::PRIV_CURRENT_REALM_WIN,
        prev_realm,
    );
    if let Some(v) = res {
        rv.set(v);
    }
});

// pack: [0] top_nav, [1] swc, [2] iwin
webidl_cb!(fn cb_iframe_nav_proxy_get(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let top_nav = idx_obj(scope, pack, 0)?;
    let swc = pack.get_index(scope, 1)?;
    let iwin = pack.get_index(scope, 2)?;
    let prop = args.get(1);
    if prop.is_string() && prop.to_rust_string_lossy(scope) == "serviceWorker" {
        rv.set(swc);
        return None;
    }
    let reflect = prop_obj(scope, global, "Reflect")?;
    let val = call_method(
        scope,
        reflect,
        "get",
        &[top_nav.into(), prop, top_nav.into()],
    )?;
    let fn_ty = crate::webidl::core::v8_util::istr(scope, b"function");
    if val.is_function() && val.type_of(scope).strict_equals(fn_ty.into())
        && let Some(f) = as_fn(val) {
            let mpack = v8::Array::new(scope, 3);
            let _ = mpack.set_index(scope, 0, f.into());
            let _ = mpack.set_index(scope, 1, top_nav.into());
            let _ = mpack.set_index(scope, 2, iwin);
            let fname = if prop.is_string() {
                prop.to_rust_string_lossy(scope)
            } else {
                String::new()
            };
            let wrapped = mk_fn(scope, cb_iframe_nav_method_proxy, &fname, 0, mpack.into());
            rv.set(wrapped.into());
            return None;
        }
    rv.set(val);
});

fn make_iframe_navigator_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_nav: Local<'s, v8::Object>,
    swc: Local<'_, v8::Object>,
    iwin: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pack = v8::Array::new(scope, 3);
    let _ = pack.set_index(scope, 0, top_nav.into());
    let _ = pack.set_index(scope, 1, swc.into());
    let _ = pack.set_index(scope, 2, iwin.into());
    let traps = v8::Object::new(scope);
    let get_f = mk_fn(scope, cb_iframe_nav_proxy_get, "get", 3, pack.into());
    set_prop(scope, traps, "get", get_f.into());
    crate::webidl::core::dispatch::new_platform_proxy(scope, top_nav, traps).map(Into::into)
}

fn ensure_sw_iframe_clients<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    if let Some(a) = priv_get(scope, global, SW_CLIENTS_PRIV).and_then(as_arr) {
        return a;
    }
    let a = v8::Array::new(scope, 0);
    priv_set(scope, global, SW_CLIENTS_PRIV, a.into());
    a
}

fn next_sw_iframe_client_id(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    let cur = priv_get(scope, global, SW_CLIENT_SEQ_PRIV)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        + 1;
    let nv = v8::Integer::new(scope, cur);
    priv_set(scope, global, SW_CLIENT_SEQ_PRIV, nv.into());
    format!("client-iframe-{cur}")
}

pub(crate) fn is_sw_entry_active(
    scope: &mut v8::PinScope<'_, '_>,
    entry: Local<'_, v8::Array>,
) -> bool {
    if idx_bool(scope, entry, RE_UNREGISTERED) {
        return false;
    }
    idx_obj(scope, entry, RE_REG_OBJ)
        .and_then(|r| get_prop(scope, r, "active"))
        .is_some_and(|v| v.is_object() && !v.is_null())
}

/// Find the active, non-unregistered ServiceWorker registration whose scope
/// best matches `url` (respecting SW bypass flags and re-entrancy depth).
pub(crate) fn find_active_sw_entry_for_url<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) -> Option<Local<'s, v8::Array>> {
    let is_http = url
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || url
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"));
    if !is_http {
        return None;
    }
    if let Some(st) = peek_sw_state(scope, global)
        && idx_i32(scope, st, ST_INTERNAL_DEPTH).unwrap_or(0) > 0
    {
        return None;
    }
    let flags = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_sw_state_flags", &[]))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if (flags & 1) != 0 {
        return None;
    }
    if (flags & 2) != 0 {
        let g = scope.get_current_context().global(scope);
        sync_sw_from_host(scope, g);
    }
    if let Some(st) = peek_sw_state(scope, global)
        && let Some(entry) = find_matching_reg_entry(scope, global, st, url)
        && is_sw_entry_active(scope, entry)
    {
        return Some(entry);
    }
    // Cross-origin navigable lookup against the shared storage-partition SW
    // store (e.g. a cross-origin iframe controlled by an active SW registered
    // in another window of the same BrowserContext).
    let ops = ops_obj(scope, global)?;
    let uv = v8_str(scope, url);
    let raw = call_method(scope, ops, "op_sw_lookup_for_url", &[uv.into()])?;
    let arr = as_arr(raw)?;
    if arr.length() == 0 {
        return None;
    }
    let tup = idx_arr(scope, arr, 0)?;
    let sc = idx_str_lossy(scope, tup, 0).unwrap_or_default();
    let su = idx_str_lossy(scope, tup, 1).unwrap_or_default();
    let cd = idx_str_lossy(scope, tup, 2).unwrap_or_default();
    if sc.is_empty() {
        return None;
    }
    let cache = crate::webidl::core::v8_util::priv_get_map(scope, global, b"diting#g:swXoRegs")
        .unwrap_or_else(|| {
            let m = v8::Map::new(scope);
            crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:swXoRegs", m.into());
            m
        });
    let key_s = format!("{sc}\0{su}\0{}", cd.len());
    let kv = v8_str(scope, &key_s);
    if let Some(existing) = cache.get(scope, kv.into()).and_then(as_arr)
        && is_sw_entry_active(scope, existing)
    {
        return Some(existing);
    }
    let g = scope.get_current_context().global(scope);
    let hdrs = super::service_worker_fetch::decode_sw_resp_headers(scope, tup);
    let entry = super::service_worker::create_reg_and_sw_objects(
        scope,
        g,
        &sc,
        &su,
        &cd,
        true,
        None,
        hdrs.as_ref(),
    )
    .ok()?;
    let tv = v8::Boolean::new(scope, true);
    entry.set_index(scope, super::service_worker::RE_CLAIMED, tv.into());
    let _ = cache.set(scope, kv.into(), entry.into());
    is_sw_entry_active(scope, entry).then_some(entry)
}

/// Attach a per-iframe `ServiceWorkerContainer` (with isolated `onmessage` &
/// `controller`) onto `iwin.navigator.serviceWorker` and register the iframe
/// in the SW `Clients` list when `url` is `http(s):`.
pub(crate) fn attach_iframe_sw_controller(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    iwin: Local<'_, v8::Object>,
    url: &str,
    sw_entry_opt: Option<Local<'_, v8::Array>>,
) {
    let active_entry = sw_entry_opt.filter(|e| is_sw_entry_active(scope, *e));
    let swc = make_worker_sw_container(scope, global, iwin);
    if let Some(entry) = active_entry {
        if let Some(sw_obj) = entry.get_index(scope, RE_SW_OBJ) {
            let slot = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, swc);
            set_prop(scope, slot, "controller", sw_obj);
            let ck = v8_str(scope, "controller");
            if swc.has_own_property(scope, ck.into()).unwrap_or(false) {
                def_own_val(scope, swc, "controller", sw_obj, true);
            }
        }
        def_own_val(scope, iwin, "_swControllerEntry", entry.into(), false);
    }
    let cid = next_sw_iframe_client_id(scope, global);
    let cid_v = v8_str(scope, &cid);
    def_own_val(scope, iwin, "_swClientId", cid_v.into(), false);
    def_own_val(scope, iwin, "_swContainer", swc.into(), false);
    if let Some(top_nav) = prop_obj(scope, global, "navigator") {
        let cur_nav = prop_obj(scope, iwin, "navigator");
        let need_fresh_nav = cur_nav.is_none_or(|n| n.strict_equals(top_nav.into()));
        if need_fresh_nav {
            if let Some(prox) = make_iframe_navigator_proxy(scope, top_nav, swc, iwin) {
                set_prop(scope, iwin, "navigator", prox.into());
            }
        } else if let Some(existing) = cur_nav {
            if existing.is_proxy() {
                if let Some(prox) = make_iframe_navigator_proxy(scope, top_nav, swc, iwin) {
                    set_prop(scope, iwin, "navigator", prox.into());
                }
            } else {
                def_own_val(scope, existing, "serviceWorker", swc.into(), true);
            }
        }
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        const SW_CLIENTS_COMPACT_THRESHOLD: u32 = 32;
        const MAX_SW_IFRAME_CLIENTS: u32 = 256;
        let mut list = ensure_sw_iframe_clients(scope, global);
        if list.length() >= SW_CLIENTS_COMPACT_THRESHOLD {
            let kept = v8::Array::new(scope, 0);
            let mut kept_n = 0u32;
            for i in 0..list.length() {
                let Some(rec) = idx_arr(scope, list, i) else {
                    continue;
                };
                let (Some(rec_el), Some(rec_win)) =
                    (idx_obj(scope, rec, 1), idx_obj(scope, rec, 2))
                else {
                    continue;
                };
                if !crate::webidl::iframe::iframe_proxy::is_iframe_win_live(scope, rec_win)
                    || !prop_obj(scope, rec_el, "_iframeWin")
                        .is_some_and(|w| w.strict_equals(rec_win.into()))
                {
                    continue;
                }
                kept.set_index(scope, kept_n, rec.into());
                kept_n += 1;
            }
            if kept_n >= MAX_SW_IFRAME_CLIENTS {
                let drop_n = kept_n - (MAX_SW_IFRAME_CLIENTS - 1);
                let trimmed = v8::Array::new(scope, 0);
                let mut tn = 0u32;
                for i in drop_n..kept_n {
                    if let Some(rec) = kept.get_index(scope, i) {
                        trimmed.set_index(scope, tn, rec);
                        tn += 1;
                    }
                }
                priv_set(scope, global, SW_CLIENTS_PRIV, trimmed.into());
                list = trimmed;
            } else {
                priv_set(scope, global, SW_CLIENTS_PRIV, kept.into());
                list = kept;
            }
        }
        let rec = v8::Array::new(scope, 5);
        rec.set_index(scope, 0, cid_v.into());
        rec.set_index(scope, 1, el.into());
        rec.set_index(scope, 2, iwin.into());
        rec.set_index(scope, 3, swc.into());
        let entry_v: Local<v8::Value> = active_entry
            .map(Into::into)
            .unwrap_or_else(|| v8::null(scope).into());
        rec.set_index(scope, 4, entry_v);
        let len = list.length();
        list.set_index(scope, len, rec.into());
    }
}

/// Immediately evict an unloaded iframe (and any other dead entries) from
/// `diting#swIframeClients` so disposed `<iframe>`, `_IframeWindow`,
/// `_IframeDocument`, DOM subtrees, and shadow roots are never pinned waiting
/// for `SW_CLIENTS_COMPACT_THRESHOLD`.
pub(crate) fn evict_sw_iframe_client(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
) {
    let Some(list) = priv_get(scope, top_global, SW_CLIENTS_PRIV).and_then(as_arr) else {
        return;
    };
    let len = list.length();
    if len == 0 {
        return;
    }
    let mut kept_recs: Vec<Local<v8::Value>> = Vec::with_capacity(len as usize);
    let mut removed_any = false;
    for i in 0..len {
        let Some(rec) = idx_arr(scope, list, i) else {
            removed_any = true;
            continue;
        };
        let (Some(rec_el), Some(rec_win)) = (idx_obj(scope, rec, 1), idx_obj(scope, rec, 2)) else {
            removed_any = true;
            continue;
        };
        let matches_unloaded = win_opt.is_some_and(|w| rec_win.strict_equals(w.into()));
        if matches_unloaded
            || !crate::webidl::iframe::iframe_proxy::is_iframe_win_live(scope, rec_win)
            || !prop_obj(scope, rec_el, "_iframeWin")
                .is_some_and(|w| w.strict_equals(rec_win.into()))
        {
            removed_any = true;
            continue;
        }
        kept_recs.push(rec.into());
    }
    if removed_any {
        let kept = v8::Array::new(scope, kept_recs.len() as i32);
        for (idx, rec) in kept_recs.into_iter().enumerate() {
            kept.set_index(scope, idx as u32, rec);
        }
        priv_set(scope, top_global, SW_CLIENTS_PRIV, kept.into());
    }
}

pub(crate) fn sw_clients_match_all<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    entry: Local<'s, v8::Array>,
    include_uncontrolled: bool,
) -> Local<'s, v8::Array> {
    let st = ensure_sw_state(scope, global);
    let is_ctrl = st
        .get_index(scope, ST_CONTROLLER)
        .is_some_and(|c| c.strict_equals(entry.into()));
    let (doc_href, doc_origin) = doc_href_and_origin(scope, global);
    let sc = idx_str_lossy(scope, entry, RE_SCOPE).unwrap_or_default();
    let sw_origin = url_origin(scope, global, &sc);
    let out = v8::Array::new(scope, 0);
    let mut out_idx = 0u32;
    if sw_origin == doc_origin && (is_ctrl || include_uncontrolled) {
        let cl = make_sw_client_obj_for(
            scope,
            global,
            entry,
            "client-document-1",
            &doc_href,
            "top-level",
            None,
            None,
        );
        out.set_index(scope, out_idx, cl.into());
        out_idx += 1;
    }
    if let Some(list) = priv_get(scope, global, SW_CLIENTS_PRIV).and_then(as_arr) {
        let kept = v8::Array::new(scope, 0);
        let mut kept_n = 0u32;
        for i in 0..list.length() {
            let Some(rec) = idx_arr(scope, list, i) else {
                continue;
            };
            let Some(el) = idx_obj(scope, rec, 1) else {
                continue;
            };
            let Some(iwin) = idx_obj(scope, rec, 2) else {
                continue;
            };
            if !crate::webidl::iframe::iframe_proxy::is_iframe_win_live(scope, iwin)
                || !prop_obj(scope, el, "_iframeWin").is_some_and(|w| w.strict_equals(iwin.into()))
            {
                continue;
            }
            kept.set_index(scope, kept_n, rec.into());
            kept_n += 1;
            let Some(swc) = idx_obj(scope, rec, 3) else {
                continue;
            };
            let cid = idx_str_lossy(scope, rec, 0).unwrap_or_default();
            let u = get_prop(scope, iwin, "_url")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let ctrl_matches =
                idx_arr(scope, rec, 4).is_some_and(|c| c.strict_equals(entry.into()));
            if url_origin(scope, global, &u) == sw_origin && (ctrl_matches || include_uncontrolled)
            {
                let cl = make_sw_client_obj_for(
                    scope,
                    global,
                    entry,
                    &cid,
                    &u,
                    "nested",
                    Some(swc),
                    Some(iwin),
                );
                out.set_index(scope, out_idx, cl.into());
                out_idx += 1;
            }
        }
        priv_set(scope, global, SW_CLIENTS_PRIV, kept.into());
    }
    out
}

pub(crate) fn sw_clients_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    entry: Local<'s, v8::Array>,
    want: &str,
) -> Local<'s, v8::Value> {
    let (doc_href, doc_origin) = doc_href_and_origin(scope, global);
    let sc = idx_str_lossy(scope, entry, RE_SCOPE).unwrap_or_default();
    let sw_origin = url_origin(scope, global, &sc);
    if want == "client-document-1" && sw_origin == doc_origin {
        return make_sw_client_obj_for(
            scope,
            global,
            entry,
            "client-document-1",
            &doc_href,
            "top-level",
            None,
            None,
        )
        .into();
    }
    if let Some(list) = priv_get(scope, global, SW_CLIENTS_PRIV).and_then(as_arr) {
        for i in 0..list.length() {
            let Some(rec) = idx_arr(scope, list, i) else {
                continue;
            };
            if idx_str_lossy(scope, rec, 0).as_deref() != Some(want) {
                continue;
            }
            let Some(el) = idx_obj(scope, rec, 1) else {
                continue;
            };
            let Some(iwin) = idx_obj(scope, rec, 2) else {
                continue;
            };
            if !crate::webidl::iframe::iframe_proxy::is_iframe_win_live(scope, iwin)
                || !prop_obj(scope, el, "_iframeWin").is_some_and(|w| w.strict_equals(iwin.into()))
            {
                continue;
            }
            let Some(swc) = idx_obj(scope, rec, 3) else {
                continue;
            };
            let u = get_prop(scope, iwin, "_url")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if url_origin(scope, global, &u) == sw_origin {
                return make_sw_client_obj_for(
                    scope,
                    global,
                    entry,
                    want,
                    &u,
                    "nested",
                    Some(swc),
                    Some(iwin),
                )
                .into();
            }
        }
    }
    v8::undefined(scope).into()
}

/// Resolve the active controlling ServiceWorker entry and clientId for an
/// element (inside its owning iframe or top-level doc) or the current incumbent window.
pub(crate) fn sw_entry_for_element_or_incumbent<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el_opt: Option<Local<'_, v8::Object>>,
) -> Option<(Local<'s, v8::Array>, String)> {
    if let Some(st) = peek_sw_state(scope, global)
        && idx_i32(scope, st, ST_INTERNAL_DEPTH).unwrap_or(0) > 0
    {
        return None;
    }
    let flags = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_sw_state_flags", &[]))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if (flags & 1) != 0 {
        return None;
    }
    let el_win = el_opt
        .and_then(|el| prop_obj(scope, el, "ownerDocument"))
        .and_then(|doc| prop_obj(scope, doc, "_iframeEl"))
        .and_then(|fe| prop_obj(scope, fe, "_iframeWin"));
    let target_win = el_win
        .or_else(|| crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global))
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
    if let Some(iw) = target_win {
        let entry = get_prop(scope, iw, "_swControllerEntry")
            .and_then(as_arr)
            .filter(|e| is_sw_entry_active(scope, *e))?;
        let cid = get_prop(scope, iw, "_swClientId")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "client-document-1".to_string());
        return Some((entry, cid));
    }
    let st = peek_sw_state(scope, global)?;
    let ctrl = idx_arr(scope, st, ST_CONTROLLER).filter(|e| is_sw_entry_active(scope, *e))?;
    Some((ctrl, "client-document-1".to_string()))
}
