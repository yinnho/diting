//! Native Rust `window.opener` and `sessionStorage` seeding bridge for CDP
//! cross-session popup targets (replaces inline JS polyfill in `cdp/popup.rs`,
//! keeping engine/DOM logic inside `diting_webidl` per ARCHITECTURE.md R3).

use crate::webidl::core::convert::throw_dom_exception;
use crate::webidl::core::v8_util::{
    as_arr, as_map, as_obj, idx_arr, idx_map, idx_str_lossy, priv_get_bool, priv_set_bool,
    prop_obj, prop_str, set_prop_bool, set_prop_str, tc_reset_safe, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::{Local, PropertyAttribute, PropertyDescriptor};

const PRIV_POPUP_SESSION_SEEDED: &[u8] = b"diting#popupSessionSeeded";
const PRIV_POPUP_EXPANDOS_SEEDED: &[u8] = b"diting#popupExpandosSeeded";
const PRIV_POPUP_ADOPT_SENT: &[u8] = b"diting#popupAdoptSent";

fn doc_csp_has_opaque_sandbox(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return false;
    };
    let Some(ser) = call_method(scope, ops, "op_csp_get_serialized", &[]).and_then(as_obj) else {
        return false;
    };
    let csp = prop_str(scope, ser, "csp").unwrap_or_default();
    if csp.is_empty() {
        return false;
    }
    csp.split(',').any(|pol| {
        pol.split(';').any(|dir| {
            let mut toks = dir.split_ascii_whitespace();
            toks.next()
                .is_some_and(|n| n.eq_ignore_ascii_case("sandbox"))
                && !toks.any(|t| t.eq_ignore_ascii_case("allow-same-origin"))
        })
    })
}

fn current_location_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    prop_obj(scope, global, "location")
        .and_then(|l| prop_str(scope, l, "origin"))
        .unwrap_or_default()
}

fn check_same_origin_opener(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    opener_origin: &str,
) -> bool {
    if !opener_origin.is_empty() && current_location_origin(scope, global) == opener_origin {
        return true;
    }
    throw_dom_exception(
        scope,
        "Blocked a frame from accessing a cross-origin frame.",
        "SecurityError",
    );
    false
}

webidl_cb!(pub(super) fn cb_popup_opener_ls_get(scope, global, args, mut rv) {
    let opener_origin = args.data().to_rust_string_lossy(scope);
    if !check_same_origin_opener(scope, global, &opener_origin) {
        return;
    }
    if let Some(ls) = get_prop(scope, global, "localStorage") {
        rv.set(ls);
    }
});

webidl_cb!(pub(super) fn cb_popup_opener_ss_get(scope, global, args, mut rv) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let opener_origin = idx_str_lossy(scope, cfg, 0).unwrap_or_default();
    if !check_same_origin_opener(scope, global, &opener_origin) {
        return None;
    }
    if let Some(ss) = cfg.get_index(scope, 1) {
        rv.set(ss);
    }
});

webidl_cb!(pub(super) fn cb_popup_opener_ss_len(scope, args, mut rv) -> Option<()> {
    let map = as_map(args.data())?;
    rv.set_uint32(map.size() as u32);
});

// Opener sessionStorage snapshot methods:
// 0: key(i), 1: getItem(k), 2: setItem(k, v), 3: removeItem(k), 4: clear()
webidl_cb!(pub(super) fn cb_popup_opener_ss_method(scope, args, mut rv) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let op = cfg
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let map = idx_map(scope, cfg, 1)?;
    match op {
        0 => {
            let idx = args.get(0).int32_value(scope).unwrap_or(-1);
            let arr = map.as_array(scope);
            let entries = arr.length() / 2;
            if idx >= 0 && (idx as u32) < entries
                && let Some(k) = arr.get_index(scope, (idx as u32) * 2) {
                    rv.set(k);
                    return None;
                }
            rv.set_null();
        }
        1 => {
            let ks = args.get(0).to_string(scope)?;
            if map.has(scope, ks.into()).unwrap_or(false)
                && let Some(v) = map.get(scope, ks.into()) {
                    rv.set(v);
                    return None;
                }
            rv.set_null();
        }
        2 => {
            let ks = args.get(0).to_string(scope)?;
            let vs = args.get(1).to_string(scope)?;
            let _ = map.set(scope, ks.into(), vs.into());
        }
        3 => {
            let ks = args.get(0).to_string(scope)?;
            let _ = map.delete(scope, ks.into());
        }
        4 => {
            map.clear();
        }
        _ => {}
    }
});

webidl_cb!(pub(super) fn cb_popup_opener_postmsg(scope, global, args) {
    let msg = args.get(0);
    let arg1 = args.get(1);
    let mut target_origin = "*".to_string();
    let mut tx_opt = (args.length() >= 3).then(|| args.get(2));
    if let Some(opts) = as_obj(arg1) {
        let to_v = get_prop(scope, opts, "targetOrigin");
        target_origin = match to_v {
            None => "/".to_string(),
            Some(v) if v.is_null_or_undefined() => "/".to_string(),
            Some(v) => v.to_rust_string_lossy(scope),
        };
        tx_opt = get_prop(scope, opts, "transfer");
    } else if !arg1.is_null_or_undefined() {
        target_origin = arg1.to_rust_string_lossy(scope);
    }

    let wire_token: u64;
    let mut payload = "null".to_string();
    if let Some(wire_payload) =
        crate::worker_wire::serialize_wire_value(scope, global, msg, tx_opt, true, &[])
    {
        wire_token = crate::worker_bridge::with_realm_bridge(scope, |b| {
            b.origin_ctx.popup_mailbox.put(wire_payload)
        })
        .flatten()
        .unwrap_or(0);
    } else {
        // If structured clone threw (e.g. DataCloneError), preserve the exception.
        return;
    }
    if wire_token == 0 {
        v8::tc_scope!(let tc, scope);
        if let Some(s) = v8::json::stringify(tc, msg) {
            payload = s.to_rust_string_lossy(tc);
        }
        tc_reset_safe!(tc);
    }
    let frame = format!(
        "\0__diting_cdp_ev__:{{\"method\":\"__diting_opener_postmsg\",\"params\":{{\"payload\":{},\"targetOrigin\":{},\"wireToken\":{}}}}}",
        super::bootstrap::json_escape_str(&payload),
        super::bootstrap::json_escape_str(&target_origin),
        wire_token
    );
    super::bootstrap::emit_cdp_raw_str(scope, global, &frame);
});

webidl_cb!(pub(super) fn cb_popup_opener_noop(_scope, _args) {});

fn is_passthrough_opener_prop(prop: &str) -> bool {
    prop.starts_with("__diting")
        || matches!(
            prop,
            "then"
                | "toString"
                | "valueOf"
                | "hasOwnProperty"
                | "isPrototypeOf"
                | "propertyIsEnumerable"
                | "toLocaleString"
                | "constructor"
                | "__proto__"
        )
}

fn emit_popup_adopt_once(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if priv_get_bool(scope, global, PRIV_POPUP_ADOPT_SENT) {
        return;
    }
    priv_set_bool(scope, global, PRIV_POPUP_ADOPT_SENT, true);
    let cur_href = prop_obj(scope, global, "location")
        .and_then(|l| prop_str(scope, l, "href"))
        .unwrap_or_default();
    let frame = format!(
        "\0__diting_cdp_ev__:{{\"method\":\"__diting_popup_adopt\",\"params\":{{\"url\":{}}}}}",
        super::bootstrap::json_escape_str(&cur_href),
    );
    super::bootstrap::emit_cdp_raw_str(scope, global, &frame);
}

webidl_cb!(pub(super) fn cb_popup_opener_proxy_get(scope, global, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    if !prop.is_string() {
        if let Some(v) = target.get_with_receiver(scope, prop, target) {
            rv.set(v);
        }
        return None;
    }
    let prop_name: Local<v8::Name> = prop.try_into().ok()?;
    let prop_s = prop.to_rust_string_lossy(scope);
    if target.has_own_property(scope, prop_name) == Some(true)
        || is_passthrough_opener_prop(&prop_s)
    {
        if let Some(v) = target.get_with_receiver(scope, prop, target) {
            rv.set(v);
        }
        return None;
    }
    let opener_origin = args.data().to_rust_string_lossy(scope);
    if !check_same_origin_opener(scope, global, &opener_origin) {
        return None;
    }
    emit_popup_adopt_once(scope, global);
    rv.set_undefined();
});

webidl_cb!(pub(super) fn cb_popup_opener_proxy_set(scope, global, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    let val = args.get(2);
    if !prop.is_string() {
        let ok = target.set(scope, prop, val).unwrap_or(false);
        rv.set_bool(ok);
        return None;
    }
    let prop_name: Local<v8::Name> = prop.try_into().ok()?;
    let prop_s = prop.to_rust_string_lossy(scope);
    if target.has_own_property(scope, prop_name) == Some(true)
        || is_passthrough_opener_prop(&prop_s)
    {
        let ok = target.set(scope, prop, val).unwrap_or(false);
        rv.set_bool(ok);
        return None;
    }
    let opener_origin = args.data().to_rust_string_lossy(scope);
    if !check_same_origin_opener(scope, global, &opener_origin) {
        return None;
    }
    emit_popup_adopt_once(scope, global);
    rv.set_bool(true);
});

// `__diting_cdp.installPopupOpener(openerOrigin, sessionSnapshotEntries)`:
// installs a native `window.opener` facade in a CDP popup target.
webidl_cb!(pub(super) fn cb_install_popup_opener(scope, global, args) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
        return;
    }
    let opener_origin = if args.get(0).is_string() {
        args.get(0).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let ss_map = v8::Map::new(scope);
    if let Some(entries) = as_arr(args.get(1)) {
        for i in 0..entries.length() {
            if let Some(pair) = idx_arr(scope, entries, i)
                && let (Some(k), Some(v)) = (pair.get_index(scope, 0), pair.get_index(scope, 1)) {
                    let _ = ss_map.set(scope, k, v);
                }
        }
    }

    let op_ss = v8::Object::new(scope);
    if let Some(len_get) = make_native_fn(
        scope,
        cb_popup_opener_ss_len,
        "get length",
        0,
        Some(ss_map.into()),
    ) {
        let lk = v8_str(scope, "length");
        let mut desc =
            PropertyDescriptor::new_from_get_set(len_get.into(), v8::undefined(scope).into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let _ = op_ss.define_property(scope, lk.into(), &desc);
    }
    for (name, arity, op) in [
        ("key", 1, 0),
        ("getItem", 1, 1),
        ("setItem", 2, 2),
        ("removeItem", 1, 3),
        ("clear", 0, 4),
    ] {
        let cfg = v8::Array::new(scope, 2);
        let ov = v8::Integer::new(scope, op);
        cfg.set_index(scope, 0, ov.into());
        cfg.set_index(scope, 1, ss_map.into());
        if let Some(f) = make_native_fn(
            scope,
            cb_popup_opener_ss_method,
            name,
            arity,
            Some(cfg.into()),
        ) {
            set_prop(scope, op_ss, name, f.into());
        }
    }

    let op = v8::Object::new(scope);
    set_prop_bool(scope, op, "closed", false);
    let nv: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, op, "opener", nv);
    set_prop_str(scope, op, "origin", &opener_origin);

    let orig_v = v8_str(scope, &opener_origin);
    if let Some(ls_get) = make_native_fn(
        scope,
        cb_popup_opener_ls_get,
        "get localStorage",
        0,
        Some(orig_v.into()),
    ) {
        let lk = v8_str(scope, "localStorage");
        let mut desc =
            PropertyDescriptor::new_from_get_set(ls_get.into(), v8::undefined(scope).into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let _ = op.define_property(scope, lk.into(), &desc);
    }
    let ss_cfg = v8::Array::new(scope, 2);
    ss_cfg.set_index(scope, 0, orig_v.into());
    ss_cfg.set_index(scope, 1, op_ss.into());
    if let Some(ss_get) = make_native_fn(
        scope,
        cb_popup_opener_ss_get,
        "get sessionStorage",
        0,
        Some(ss_cfg.into()),
    ) {
        let sk = v8_str(scope, "sessionStorage");
        let mut desc =
            PropertyDescriptor::new_from_get_set(ss_get.into(), v8::undefined(scope).into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let _ = op.define_property(scope, sk.into(), &desc);
    }
    if let Some(pm) = make_native_fn(scope, cb_popup_opener_postmsg, "postMessage", 2, None) {
        set_prop(scope, op, "postMessage", pm.into());
    }
    if let Some(f_focus) = make_native_fn(scope, cb_popup_opener_noop, "focus", 0, None) {
        set_prop(scope, op, "focus", f_focus.into());
    }
    if let Some(f_blur) = make_native_fn(scope, cb_popup_opener_noop, "blur", 0, None) {
        set_prop(scope, op, "blur", f_blur.into());
    }
    let handler = v8::Object::new(scope);
    if let Some(get_trap) = make_native_fn(
        scope,
        cb_popup_opener_proxy_get,
        "get",
        3,
        Some(orig_v.into()),
    ) {
        set_prop(scope, handler, "get", get_trap.into());
    }
    if let Some(set_trap) = make_native_fn(
        scope,
        cb_popup_opener_proxy_set,
        "set",
        4,
        Some(orig_v.into()),
    ) {
        set_prop(scope, handler, "set", set_trap.into());
    }
    let op_val: Local<v8::Value> = super::dispatch::new_platform_proxy(scope, op, handler)
        .map(Local::<v8::Value>::from)
        .unwrap_or_else(|| op.into());
    for k in ["top", "self", "window", "parent"] {
        set_prop(scope, op, k, op_val);
    }

    let ok = v8_str(scope, "opener");
    v8::tc_scope!(let tc, scope);
    let def_ok = global
        .define_own_property(tc, ok.into(), op_val, PropertyAttribute::NONE)
        .unwrap_or(false);
    if !def_ok || tc.has_caught() {
        tc_reset_safe!(tc);
        set_prop(tc, global, "opener", op_val);
    }
});

// `__diting_cdp.seedPopupSessionStorage(openerOrigin, entries)`:
// seeds `sessionStorage` once when the popup commits a document on the
// opener's origin, then emits `__diting_popup_session_seeded`.
webidl_cb!(pub(super) fn cb_seed_popup_session(scope, global, args) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
        return;
    }
    let opener_origin = if args.get(0).is_string() {
        args.get(0).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    if opener_origin.is_empty() || current_location_origin(scope, global) != opener_origin {
        return;
    }
    if priv_get_bool(scope, global, PRIV_POPUP_SESSION_SEEDED) {
        return;
    }
    priv_set_bool(scope, global, PRIV_POPUP_SESSION_SEEDED, true);
    let Some(ss) = prop_obj(scope, global, "sessionStorage") else {
        return;
    };
    if let Some(entries) = as_arr(args.get(1)) {
        v8::tc_scope!(let tc, scope);
        for i in 0..entries.length() {
            if let Some(pair) = idx_arr(tc, entries, i)
                && let (Some(k), Some(v)) = (pair.get_index(tc, 0), pair.get_index(tc, 1)) {
                    let cur = call_method(tc, ss, "getItem", &[k]);
                    if cur.is_none_or(|c| c.is_null()) {
                        let _ = call_method(tc, ss, "setItem", &[k, v]);
                    }
                }
        }
        tc_reset_safe!(tc);
    }
    super::bootstrap::emit_cdp_raw_str(
        scope,
        global,
        "\0__diting_cdp_ev__:{\"method\":\"__diting_popup_session_seeded\",\"params\":{}}",
    );
});

// `__diting_cdp.seedPopupWindowExpandos(openerOrigin, entries)`:
// propagates opener-assigned properties from the initial `about:blank` popup
// handle onto the committed popup `window` ONLY when same-origin and NOT
// opaque-origin sandboxed (HTML §7.4.2.3 Window reuse on initial navigation).
webidl_cb!(pub(super) fn cb_seed_popup_expandos(scope, global, args) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
        return;
    }
    let opener_origin = if args.get(0).is_string() {
        args.get(0).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    if priv_get_bool(scope, global, PRIV_POPUP_EXPANDOS_SEEDED) {
        return;
    }
    priv_set_bool(scope, global, PRIV_POPUP_EXPANDOS_SEEDED, true);
    if !opener_origin.is_empty()
        && current_location_origin(scope, global) == opener_origin
        && !doc_csp_has_opaque_sandbox(scope, global)
        && let Some(entries) = as_arr(args.get(1)) {
            v8::tc_scope!(let tc, scope);
            for i in 0..entries.length() {
                if let Some(pair) = idx_arr(tc, entries, i)
                    && let (Some(k), Some(v_raw)) = (pair.get_index(tc, 0), pair.get_index(tc, 1))
                        && let Some(vs) = v_raw.to_string(tc) {
                            if let Some(val) = v8::json::parse(tc, vs) {
                                let _ = global.set(tc, k, val);
                            }
                            tc_reset_safe!(tc);
                        }
            }
            tc_reset_safe!(tc);
        }
    super::bootstrap::emit_cdp_raw_str(
        scope,
        global,
        "\0__diting_cdp_ev__:{\"method\":\"__diting_popup_expandos_seeded\",\"params\":{}}",
    );
});
