//! Native V8 bootstrap root (`install_bootstrap`), replacing `bootstrap.js`.
//!
//! Establishes:
//! - `_OPS` (captured `Deno.core.ops`), `_ditingMutationEpoch`, `_ditingEpochNow`,
//!   `_domRaw` / `__diting_domRaw`, `_dom`
//! - Tamper-proof `Function.prototype.toString` (`_markNative` / `__diting_markNative` /
//!   `_markNativeProto`) backed by `v8::Private` slots (zero JS `WeakSet`/`WeakMap`)
//! - `__def`, `__hideOwn` (using unpatched `Object.getOwnPropertyNames`),
//!   `__acc`, `__accRo`, `__diting_accPrivs`, `_domDeferred` / `__diting_domDeferred`
//! - `Window` + `Window[Symbol.hasInstance]`, `reportError`, `__ditingReorderProto`,
//!   and initial `__diting_hide_list` pre-computation.

use crate::webidl::core::v8_helpers::{def_hidden_fn, priv_set_fn, rv_opt};
use crate::webidl::core::v8_util::{priv_get_set, set_prop_str};
use v8::{
    GetPropertyNamesArgs, IndexFilter, KeyCollectionMode, Local, Name, PropertyDescriptor,
    PropertyFilter,
};

use super::v8_util::{cdp_ns_set, priv_get, priv_set, webidl_cb};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot};
use crate::webidl::svg::svg_values::svg_throw_type;

use super::popup_opener::{
    cb_install_popup_opener, cb_popup_opener_ls_get, cb_popup_opener_noop, cb_popup_opener_postmsg,
    cb_popup_opener_proxy_get, cb_popup_opener_proxy_set, cb_popup_opener_ss_get,
    cb_popup_opener_ss_len, cb_popup_opener_ss_method, cb_seed_popup_expandos,
    cb_seed_popup_session,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_install_popup_opener, cb_popup_opener_ls_get, cb_popup_opener_noop,
    cb_popup_opener_postmsg, cb_popup_opener_proxy_get, cb_popup_opener_proxy_set,
    cb_popup_opener_ss_get, cb_popup_opener_ss_len, cb_popup_opener_ss_method,
    cb_seed_popup_expandos, cb_seed_popup_session,
    cb_scrollbar_hit, cb_iframe_host_geom, cb_is_scroll_container, cb_emit_cdp_event,
    cb_emit_cdp_event_cap, cb_mint_cdp_emitter, cb_emit_cdp_json_cap, cb_mint_cdp_json_emitter,
    cb_popup_wire_encode_cap, cb_popup_wire_decode_cap, cb_mint_popup_wire,
    cb_cdp_binding_call, cb_mint_cdp_binding,
    cb_fn_to_string, cb_mark_native, cb_mark_native_proto, cb_def_fn, cb_hide_own_fn, cb_acc_fn,
    cb_acc_get, cb_acc_set, cb_acc_ro_fn, cb_acc_ro_get, cb_dom_deferred_fn,
    cb_window_has_instance, cb_report_error_or_reorder,
);

pub(crate) fn json_escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = std::fmt::Write::write_fmt(&mut out, format_args!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Build a null-prototype shallow/recursive plain clone of `val` (up to depth 6)
/// so `v8::json::stringify` cannot be hijacked by `Object.prototype.toJSON` or
/// `globalThis.JSON.stringify` overrides.
fn clone_json_safe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
    depth: u8,
) -> Local<'s, v8::Value> {
    if depth == 0
        || val.is_null_or_undefined()
        || val.is_boolean()
        || val.is_number()
        || val.is_string()
    {
        return val;
    }
    if let Ok(arr) = Local::<v8::Array>::try_from(val) {
        let len = arr.length().min(256);
        let out = v8::Array::new(scope, len as i32);
        for i in 0..len {
            if let Some(el) = arr.get_index(scope, i) {
                let clean = clone_json_safe(scope, el, depth - 1);
                let _ = out.set_index(scope, i, clean);
            }
        }
        return out.into();
    }
    if let Ok(obj) = Local::<v8::Object>::try_from(val) {
        let nl: Local<v8::Value> = v8::null(scope).into();
        let clean = v8::Object::with_prototype_and_properties(scope, nl, &[], &[]);
        let args = GetPropertyNamesArgs {
            mode: KeyCollectionMode::OwnOnly,
            property_filter: PropertyFilter::ONLY_ENUMERABLE | PropertyFilter::SKIP_SYMBOLS,
            index_filter: IndexFilter::IncludeIndices,
            ..Default::default()
        };
        if let Some(keys) = obj.get_own_property_names(scope, args) {
            let n = keys.length().min(64);
            for i in 0..n {
                let Some(k) = keys.get_index(scope, i) else {
                    continue;
                };
                if let Some(v) = obj.get(scope, k) {
                    if v.is_undefined() || v.is_function() || v.is_symbol() {
                        continue;
                    }
                    let cv = clone_json_safe(scope, v, depth - 1);
                    let _ = clean.set(scope, k, cv);
                }
            }
        }
        return clean.into();
    }
    v8::null(scope).into()
}

pub(super) fn emit_cdp_raw_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    s: &str,
) {
    if !s.starts_with('\0') {
        return;
    }
    let Some(ops) = crate::webidl::core::v8_util::ops_obj(scope, global) else {
        return;
    };
    let lv = v8_str(scope, "debug");
    let mv = v8_str(scope, s);
    let _ = call_method(scope, ops, "op_console_msg", &[lv.into(), mv.into()]);
}

fn emit_cdp_event_inner(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    msg: Local<'_, v8::Value>,
) {
    if !msg.is_string() {
        return;
    }
    let s = msg.to_rust_string_lossy(scope);
    if !s.starts_with('\0') {
        return;
    }
    let Some(ops) = crate::webidl::core::v8_util::ops_obj(scope, global) else {
        return;
    };
    let lv = v8_str(scope, "debug");
    let _ = call_method(scope, ops, "op_console_msg", &[lv.into(), msg]);
}

// Narrow CDP-only event sink (`__diting_cdp.emitCdpEvent(msg)`): forwards only
// internal NUL-prefixed CDP protocol/console-arg strings to `op_console_msg('debug', ...)`
// so CDP DOM observers survive `console.debug` clobbering without exposing `_OPS`.
webidl_cb!(fn cb_emit_cdp_event(scope, global, args) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        svg_throw_type(scope, "Illegal invocation");
        return;
    }
    emit_cdp_event_inner(scope, global, args.get(0));
});

// Unexported capability callback returned exclusively by `__diting_cdp.mintEventEmitter()`
// so privileged CDP init hooks (MutationObserver, popup/media hooks, console cargs)
// can keep emitting internal CDP events after privilege drops for page callbacks.
webidl_cb!(fn cb_emit_cdp_event_cap(scope, global, args) {
    emit_cdp_event_inner(scope, global, args.get(0));
});

webidl_cb!(fn cb_mint_cdp_emitter(scope, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        svg_throw_type(scope, "Illegal invocation");
        return;
    }
    if let Some(f) = make_native_fn(scope, cb_emit_cdp_event_cap, "", 1, None) {
        rv.set(f.into());
    } else {
        rv.set_undefined();
    }
});

// Unexported native JSON CDP event emitter returned by `__diting_cdp.mintEventJsonEmitter()`:
// serializes `{ method, params }` in Rust without touching mutable `JSON.stringify`
// or `Object.prototype.toJSON`, preventing zero-interaction NUL frame spoofing.
webidl_cb!(fn cb_emit_cdp_json_cap(scope, global, args) {
    let method_v = args.get(0);
    if !method_v.is_string() {
        return;
    }
    let method = method_v.to_rust_string_lossy(scope);
    if method.is_empty() || method.len() > 256 || method.bytes().any(|b| b < 0x20) {
        return;
    }
    let params_json = {
        v8::tc_scope!(let tc, scope);
        let clean = clone_json_safe(tc, args.get(1), 6);
        let s = v8::json::stringify(tc, clean).map(|v| v.to_rust_string_lossy(tc));
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            "{}".to_string()
        } else {
            s.unwrap_or_else(|| "{}".to_string())
        }
    };
    let frame = format!(
        "\0__diting_cdp_ev__:{{\"method\":{},\"params\":{}}}",
        json_escape_str(&method),
        params_json
    );
    emit_cdp_raw_str(scope, global, &frame);
});

webidl_cb!(fn cb_mint_cdp_json_emitter(scope, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        svg_throw_type(scope, "Illegal invocation");
        return;
    }
    if let Some(f) = make_native_fn(scope, cb_emit_cdp_json_cap, "", 2, None) {
        rv.set(f.into());
    } else {
        rv.set_undefined();
    }
});

// Unexported structured-clone wire encoder/decoder capabilities minted via
// `__diting_cdp.mintPopupWireEncode()` / `mintPopupWireDecode()` for cross-session
// CDP popup/opener `postMessage` (supporting `MessagePort` transfer, `CryptoKey`
// secure-context gating, `ImageBitmap`, `SharedArrayBuffer`, etc.).
webidl_cb!(fn cb_popup_wire_encode_cap(scope, global, args, mut rv) -> Option<()> {
    let tx_opt = (args.length() >= 2).then(|| args.get(1));
    let payload = crate::worker_wire::serialize_wire_value(
        scope,
        global,
        args.get(0),
        tx_opt,
        true,
        &[],
    )?;
    let tok = crate::worker_bridge::with_realm_bridge(scope, |b| {
        b.origin_ctx.popup_mailbox.put(payload)
    })
    .flatten()
    .unwrap_or(0);
    rv.set_double(tok as f64);
});

webidl_cb!(fn cb_popup_wire_decode_cap(scope, global, args, mut rv) {
    let a0 = args.get(0);
    if let Ok(ev_obj) = Local::<v8::Object>::try_from(a0) {
        if let Some(st) = crate::native::event::state_of(scope, ev_obj) {
            let tv = v8::Boolean::new(scope, true);
            st.set_index(scope, crate::native::event::S_TRUSTED, tv.into());
        }
        rv.set(ev_obj.into());
        return;
    }
    let tok = a0
        .number_value(scope)
        .filter(|n| n.is_finite() && *n > 0.0)
        .map(|n| n as u64)
        .unwrap_or(0);
    if tok == 0 {
        rv.set_undefined();
        return;
    }
    let payload_opt =
        crate::worker_bridge::with_realm_bridge(scope, |b| b.origin_ctx.popup_mailbox.take(tok))
            .flatten();
    if args.length() >= 2 && args.get(1).boolean_value(scope) {
        rv.set_undefined();
        return;
    }
    let Some(payload) = payload_opt else {
        rv.set_undefined();
        return;
    };
    let out = v8::Object::new(scope);
    match crate::worker_wire::deserialize_wire_value(scope, global, payload) {
        Some((data, ports)) => {
            let tv = v8::Boolean::new(scope, true);
            set_prop(scope, out, "ok", tv.into());
            set_prop(scope, out, "data", data);
            set_prop(scope, out, "ports", ports.into());
        }
        None => {
            let fv = v8::Boolean::new(scope, false);
            set_prop(scope, out, "ok", fv.into());
        }
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_mint_popup_wire(scope, args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        svg_throw_type(scope, "Illegal invocation");
        return;
    }
    let is_decode = args.data().int32_value(scope).unwrap_or(0) == 1;
    let built = if is_decode {
        make_native_fn(scope, cb_popup_wire_decode_cap, "", 2, None)
    } else {
        make_native_fn(scope, cb_popup_wire_encode_cap, "", 2, None)
    };
    if let Some(f) = built {
        rv.set(f.into());
    } else {
        rv.set_undefined();
    }
});

// Native `Runtime.addBinding` function minted via `__diting_cdp.mintBinding(name, nonce)`:
// keeps `nonce` in C++ callback data (inaccessible to JS & `fn.toString()`), validates
// `(payload: string)`, and emits directly to `_OPS.op_console_msg` without using
// `JSON.stringify` or `console.debug`.
webidl_cb!(fn cb_cdp_binding_call(scope, global, args) {
    if args.length() != 1 || !args.get(0).is_string() {
        svg_throw_type(scope, "Invalid arguments");
        return;
    }
    let Some(meta) = read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok()) else {
        return;
    };
    let Some(name) = meta.get_index(scope, 0).filter(|v| v.is_string()).map(|v| v.to_rust_string_lossy(scope)) else {
        return;
    };
    let Some(nonce) = meta.get_index(scope, 1).filter(|v| v.is_string()).map(|v| v.to_rust_string_lossy(scope)) else {
        return;
    };
    let payload = args.get(0).to_rust_string_lossy(scope);
    let frame_id_json = get_prop(scope, global, "__diting_current_win")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|w| get_prop(scope, w, "__diting_frame_id"))
        .or_else(|| get_prop(scope, global, "__diting_frame_id"))
        .filter(|v| v.is_string())
        .map(|v| json_escape_str(&v.to_rust_string_lossy(scope)))
        .unwrap_or_else(|| "null".to_string());
    let frame = format!(
        "\0__diting_binding__:{{\"name\":{},\"payload\":{},\"nonce\":{},\"frameId\":{}}}",
        json_escape_str(&name),
        json_escape_str(&payload),
        json_escape_str(&nonce),
        frame_id_json
    );
    emit_cdp_raw_str(scope, global, &frame);
});

webidl_cb!(fn cb_mint_cdp_binding(scope, global, args, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        svg_throw_type(scope, "Illegal invocation");
        return;
    }
    let name_v = args.get(0);
    let nonce_v = args.get(1);
    if !name_v.is_string() || !nonce_v.is_string() {
        rv.set_undefined();
        return;
    }
    let meta = v8::Array::new(scope, 2);
    meta.set_index(scope, 0, name_v);
    meta.set_index(scope, 1, nonce_v);
    let slot = alloc_patch_slot(scope, global, meta.into());
    let name_s = name_v.to_rust_string_lossy(scope);
    if let Some(f) = make_native_fn(scope, cb_cdp_binding_call, &name_s, 1, Some(slot)) {
        rv.set(f.into());
    } else {
        rv.set_undefined();
    }
});

// `bs_state` Array layout in `__diting_patch_slots`:
// 0: _origToString (Function.prototype.toString)
// 1: _getProto (Object.getPrototypeOf)
// 2: _functionToString (our installed Function.prototype.toString)
// 3: __gopnRaw (unpatched Object.getOwnPropertyNames)

const PRIV_NATIVE_FN: &[u8] = b"diting#nativeFn";
const PRIV_NATIVE_ALIAS: &[u8] = b"diting#nativeAlias";

pub(crate) fn mark_native_direct(
    scope: &mut v8::PinScope<'_, '_>,
    fn_v: Local<'_, v8::Value>,
    orig_v: Option<Local<'_, v8::Value>>,
) {
    if !fn_v.is_function() {
        return;
    }
    let Ok(fo) = Local::<v8::Object>::try_from(fn_v) else {
        return;
    };
    if let Some(ov) = orig_v.filter(|v| v.is_function()) {
        priv_set(scope, fo, PRIV_NATIVE_ALIAS, ov);
    } else {
        let t = v8::Boolean::new(scope, true);
        priv_set(scope, fo, PRIV_NATIVE_FN, t.into());
    }
}

pub(crate) fn current_mutation_epoch(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
) -> f64 {
    crate::dom_core::with_dom_core_ref(scope, |c| c.mutation_epoch()).unwrap_or(0) as f64
}

pub(crate) fn bump_mutation_epoch(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
) {
    let _ = crate::dom_core::with_dom_core_ref(scope, |c| c.bump_mutation_epoch());
}

webidl_cb!(fn cb_scrollbar_hit(scope, args, mut rv) {
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) else {
        rv.set_null();
        return;
    };
    let x = args.get(1).number_value(scope).unwrap_or(f64::NAN) as f32;
    let y = args.get(2).number_value(scope).unwrap_or(f64::NAN) as f32;
    if !x.is_finite() || !y.is_finite() {
        rv.set_null();
        return;
    }
    let ivp = if args.length() >= 4 && !args.get(3).is_null_or_undefined() {
        args.get(3).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    if let Some((ax, next)) =
        crate::layout_host::with_layout_host_ref(scope, |h| h.scrollbar_hit(nid, x, y, &ivp)).flatten()
    {
        let arr = v8::Array::new(scope, 2);
        let a0 = v8::Integer::new(scope, i32::from(ax));
        let a1 = v8::Number::new(scope, next);
        arr.set_index(scope, 0, a0.into());
        arr.set_index(scope, 1, a1.into());
        rv.set(arr.into());
    } else {
        rv.set_null();
    }
});

webidl_cb!(fn cb_iframe_host_geom(scope, args, mut rv) {
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) else {
        rv.set_null();
        return;
    };
    let parent_vp = if args.length() >= 2 && !args.get(1).is_null_or_undefined() {
        args.get(1).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    if let Some(g) =
        crate::layout_host::with_layout_host_ref(scope, |h| h.iframe_host_geom(nid, &parent_vp)).flatten()
    {
        let arr = v8::Array::new(scope, 15);
        for (i, v) in g.iter().enumerate() {
            let nv = v8::Number::new(scope, *v);
            arr.set_index(scope, i as u32, nv.into());
        }
        rv.set(arr.into());
    } else {
        rv.set_null();
    }
});

webidl_cb!(fn cb_is_scroll_container(scope, args, mut rv) {
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) else {
        rv.set_bool(false);
        return;
    };
    let ivp = if args.length() >= 2 && !args.get(1).is_null_or_undefined() {
        args.get(1).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let res = crate::layout_host::with_layout_host_ref(scope, |h| h.is_scroll_container(nid, &ivp))
        .unwrap_or(false);
    rv.set_bool(res);
});

pub(crate) fn check_dom_numeric_arg_val(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<'_, v8::Value>,
) -> bool {
    let empty_s = v8::String::empty(scope);
    check_dom_numeric_arg(scope, v, empty_s)
}

fn check_dom_numeric_arg(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<'_, v8::Value>,
    empty_s: Local<'_, v8::String>,
) -> bool {
    if v.is_null_or_undefined() || v.strict_equals(empty_s.into()) {
        svg_throw_type(scope, "Illegal invocation");
        return false;
    }
    let Some(n) = v.number_value(scope) else {
        // Pending JS exception (e.g. Symbol -> ToNumber TypeError)
        return false;
    };
    if n.is_nan() {
        svg_throw_type(scope, "Illegal invocation");
        return false;
    }
    true
}

webidl_cb!(fn cb_fn_to_string(scope, args, mut rv) -> Option<()> {
    let st = read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let this: Local<v8::Value> = args.this().into();

    if let Ok(this_o) = Local::<v8::Object>::try_from(this) {
        // 1. _nativeAlias -> _origToString.call(target)
        if let Some(target) = priv_get(scope, this_o, PRIV_NATIVE_ALIAS) {
            if let Some(orig_ts) = st
                .get_index(scope, 0)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                rv_opt(&mut rv, orig_ts.call(scope, target, &[]));
            }
            return None;
        }
        // 2. _nativeFn -> `function ${this.name || ''}() { [native code] }`
        if priv_get(scope, this_o, PRIV_NATIVE_FN).is_some() {
            let fname = get_prop(scope, this_o, "name")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let out = format!("function {fname}() {{ [native code] }}");
            rv.set(v8_str(scope, &out).into());
            return None;
        }
    }

    // 3. _origToString.call(this) with stack-frame normalization on throw
    let orig_ts = st
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(res) = orig_ts.call(tc, this, &[]) {
            rv.set(res);
            return None;
        }
        let ex = tc.exception();
        diting_runtime::tc_reset_safe!(tc);
        ex
    };
    if let Some(ex) = caught {
        if let Ok(eo) = Local::<v8::Object>::try_from(ex) {
            v8::tc_scope!(let tc, scope);
            if let Some(stack_s) = get_prop(tc, eo, "stack")
                .filter(|v| v.is_string())
                .and_then(|v| v.to_string(tc))
                .map(|s| s.to_rust_string_lossy(tc))
            {
                let mut lines: Vec<String> = stack_s.split('\n').map(|s| s.to_string()).collect();
                if lines.len() > 2
                    && (lines[2].contains("at Function.toString ")
                        || lines[2].contains("at Object.toString ")
                        || lines[2].contains("at toString "))
                {
                    lines.remove(2);
                }
                if lines.len() > 1 && (this.is_object() || this.is_function()) && !this.is_null()
                    && let (Some(gp), Some(self_ts)) = (
                        st.get_index(tc, 1)
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                        st.get_index(tc, 2),
                    ) {
                        let undef = v8::undefined(tc);
                        if gp
                            .call(tc, undef.into(), &[this])
                            .is_some_and(|p| p.strict_equals(self_ts))
                        {
                            lines[1] =
                                lines[1].replacen("at Object.toString", "at Function.toString", 1);
                        }
                    }
                set_prop_str(tc, eo, "stack", &lines.join("\n"));
            }
        }
        scope.throw_exception(ex);
    }
});

webidl_cb!(fn cb_mark_native(scope, args, mut rv) {
    let fn_v = args.get(0);
    let orig_v = if args.length() >= 2 {
        Some(args.get(1))
    } else {
        None
    };
    mark_native_direct(scope, fn_v, orig_v);
    rv.set(fn_v);
});

webidl_cb!(fn cb_mark_native_proto(scope, args) -> Option<()> {
    let p_v = args.get(0);
    if !p_v.boolean_value(scope) {
        return None;
    }
    let Ok(proto) = Local::<v8::Object>::try_from(p_v) else {
        return None;
    };
    let st = read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let gopn = st
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let undef = v8::undefined(scope);
    let names = gopn
        .call(scope, undef.into(), &[proto.into()])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    for i in 0..names.length() {
        let Some(kv) = names.get_index(scope, i) else {
            continue;
        };
        if kv
            .to_string(scope)
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "constructor")
        {
            continue;
        }
        let Ok(kn) = Local::<Name>::try_from(kv) else {
            continue;
        };
        let Some(d) = proto
            .get_own_property_descriptor(scope, kn)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        for field in ["value", "get", "set"] {
            if let Some(fv) = get_prop(scope, d, field).filter(|v| v.is_function()) {
                mark_native_direct(scope, fv, None);
            }
        }
    }
});

webidl_cb!(fn cb_def_fn(scope, args, mut rv) {
    let val = args.get(2);
    if let Ok(obj) = Local::<v8::Object>::try_from(args.get(0)) {
        let key_opt: Option<Local<Name>> = Local::<Name>::try_from(args.get(1))
            .ok()
            .or_else(|| args.get(1).to_string(scope).map(Into::into));
        if let Some(kn) = key_opt {
            let mut d = PropertyDescriptor::new_from_value_writable(val, true);
            d.set_enumerable(false);
            d.set_configurable(true);
            let _ = obj.define_property(scope, kn, &d);
        }
    }
    rv.set(val);
});

pub(crate) fn hide_own_underscore_props(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) {
    let names_opt = obj.get_own_property_names(
        scope,
        GetPropertyNamesArgs {
            mode: KeyCollectionMode::OwnOnly,
            property_filter: PropertyFilter::ONLY_ENUMERABLE,
            index_filter: IndexFilter::SkipIndices,
            ..Default::default()
        },
    );
    let Some(names) = names_opt else {
        return;
    };
    for i in 0..names.length() {
        let Some(kv) = names.get_index(scope, i) else {
            continue;
        };
        let Some(ks) = kv.to_string(scope) else {
            continue;
        };
        if !ks.to_rust_string_lossy(scope).starts_with('_') {
            continue;
        }
        let kn: Local<Name> = ks.into();
        let mut d = PropertyDescriptor::new();
        d.set_enumerable(false);
        let _ = obj.define_property(scope, kn, &d);
    }
}

webidl_cb!(fn cb_hide_own_fn(scope, args, mut rv) {
    let o_v = args.get(0);
    if let Ok(obj) = Local::<v8::Object>::try_from(o_v) {
        hide_own_underscore_props(scope, obj);
    }
    rv.set(o_v);
});

webidl_cb!(fn cb_acc_get(scope, args, mut rv) {
    let priv_k = args.data();
    if let Some(slot_o) = super::v8_util::priv_get_obj(
        scope,
        args.this(),
        super::runtime_shims::PRIV_LIFT_SLOT,
    ) {
        rv_opt(&mut rv, slot_o.get(scope, priv_k));
    }
});

webidl_cb!(fn cb_acc_set(scope, args) {
    let priv_k = args.data();
    let this = args.this();
    let val = args.get(0);
    let ks = priv_k.to_rust_string_lossy(scope);
    let ev_name = ks.strip_prefix("_on").filter(|n| !n.is_empty());
    let stored: Local<v8::Value> = if ev_name.is_some() && !val.is_object() {
        v8::null(scope).into()
    } else {
        val
    };
    if let Some(slot_o) = Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this))
    {
        let _ = slot_o.set(scope, priv_k, stored);
    }
    if let Some(ev_name) = ev_name {
        crate::native::event_target::sync_on_handler_listener(scope, this, ev_name, stored);
    }
});

webidl_cb!(fn cb_acc_fn(scope, args) -> Option<()> {
    let Ok(ctor_o) = Local::<v8::Object>::try_from(args.get(0)) else {
        return None;
    };
    let proto = get_prop(scope, ctor_o, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let Ok(names) = Local::<v8::Array>::try_from(args.get(1)) else {
        return None;
    };
    let global = scope.get_current_context().global(scope);
    let privs_set = priv_get_set(scope, global, b"diting#g:accPrivs");
    for i in 0..names.length() {
        let Some(ks) = names.get_index(scope, i).and_then(|v| v.to_string(scope)) else {
            continue;
        };
        let k_rust = ks.to_rust_string_lossy(scope);
        let priv_s = v8_str(scope, &format!("_{k_rust}"));
        if let Some(ps) = privs_set {
            let _ = ps.add(scope, priv_s.into());
        }
        let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_acc_get, "get", 0, Some(priv_s.into())),
            make_native_fn(scope, cb_acc_set, "set", 1, Some(priv_s.into())),
        ) else {
            continue;
        };
        let mut d = PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let kn: Local<Name> = ks.into();
        let _ = proto.define_property(scope, kn, &d);
    }
});

webidl_cb!(fn cb_acc_ro_get(scope, args, mut rv) {
    let priv_k = args.data();
    rv_opt(&mut rv, args.this().get(scope, priv_k));
});

webidl_cb!(fn cb_acc_ro_fn(scope, args) -> Option<()> {
    let Ok(ctor_o) = Local::<v8::Object>::try_from(args.get(0)) else {
        return None;
    };
    let proto = get_prop(scope, ctor_o, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let Ok(names) = Local::<v8::Array>::try_from(args.get(1)) else {
        return None;
    };
    let global = scope.get_current_context().global(scope);
    let privs_set = priv_get_set(scope, global, b"diting#g:accPrivs");
    for i in 0..names.length() {
        let Some(ks) = names.get_index(scope, i).and_then(|v| v.to_string(scope)) else {
            continue;
        };
        let k_rust = ks.to_rust_string_lossy(scope);
        let priv_s = v8_str(scope, &format!("_{k_rust}"));
        if let Some(ps) = privs_set {
            let _ = ps.add(scope, priv_s.into());
        }
        let Some(gf) = make_native_fn(scope, cb_acc_ro_get, "get", 0, Some(priv_s.into())) else {
            continue;
        };
        let undef = v8::undefined(scope);
        let mut d = PropertyDescriptor::new_from_get_set(gf.into(), undef.into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let kn: Local<Name> = ks.into();
        let _ = proto.define_property(scope, kn, &d);
    }
});

webidl_cb!(fn cb_dom_deferred_fn(scope, global, args) {
    let q = priv_get(scope, global, b"diting#g:dom_deferred")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            priv_set(scope, global, b"diting#g:dom_deferred", a.into());
            a
        });
    let len = q.length();
    q.set_index(scope, len, args.get(0));
});

webidl_cb!(fn cb_window_has_instance(scope, global, args, mut rv) {
    let obj = args.get(0);
    let this = args.this();
    let ctor_win = Local::<v8::Proxy>::try_from(this)
        .ok()
        .and_then(|p| Local::<v8::Object>::try_from(p.get_target(scope)).ok())
        .and_then(|t| {
            crate::webidl::core::v8_util::priv_get_obj(
                scope,
                t,
                crate::webidl::iframe::iframe_win_native::PRIV_FN_REALM_WIN,
            )
        });
    let is_top_global = obj.strict_equals(global.into());
    if let Some(cw) = ctor_win {
        if is_top_global {
            rv.set_bool(false);
            return;
        }
        if let Ok(oo) = Local::<v8::Object>::try_from(obj) {
            let backing = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, oo);
            rv.set_bool(backing.strict_equals(cw.into()));
            return;
        }
        rv.set_bool(false);
        return;
    }
    if is_top_global {
        rv.set_bool(true);
        return;
    }
    if let Ok(oo) = Local::<v8::Object>::try_from(obj) {
        let backing = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, oo);
        if !backing.strict_equals(oo.into()) {
            rv.set_bool(backing.strict_equals(global.into()));
            return;
        }
        if crate::webidl::core::v8_util::priv_get(
            scope,
            oo,
            crate::webidl::iframe::iframe_nav::PRIV_FRAME_EL,
        )
        .is_some()
        {
            rv.set_bool(false);
            return;
        }
        if get_prop(scope, oo, "window").is_some_and(|w| w.strict_equals(obj)) {
            rv.set_bool(true);
            return;
        }
    }
    rv.set_bool(false);
});

// mode in data: 0 = reportError(e), 1 = __ditingReorderProto(proto, order)
webidl_cb!(fn cb_report_error_or_reorder(scope, args) -> Option<()> {
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    if mode == 0 {
        if !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            1,
            "Window",
            "reportError",
        ) {
            return None;
        }
        if let Some(con) =
            get_prop(scope, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, con, "error", &[args.get(0)]);
        }
        return None;
    }
    let Ok(proto) = Local::<v8::Object>::try_from(args.get(0)) else {
        return None;
    };
    let Ok(order) = Local::<v8::Array>::try_from(args.get(1)) else {
        return None;
    };
    let names = proto.get_own_property_names(
        scope,
        GetPropertyNamesArgs {
            mode: KeyCollectionMode::OwnOnly,
            property_filter: PropertyFilter::ALL_PROPERTIES,
            index_filter: IndexFilter::IncludeIndices,
            ..Default::default()
        },
    )?;
    let mut saved: Vec<(String, Local<Name>, Local<v8::Object>)> = Vec::new();
    for i in 0..names.length() {
        let Some(kv) = names.get_index(scope, i).and_then(|v| v.to_string(scope)) else {
            continue;
        };
        let ks = kv.to_rust_string_lossy(scope);
        let kn: Local<Name> = kv.into();
        if let Some(d) = proto
            .get_own_property_descriptor(scope, kn)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            saved.push((ks, kn, d));
        }
    }
    for (_, kn, _) in &saved {
        v8::tc_scope!(let tc, scope);
        let _ = proto.delete(tc, (*kn).into());
    }
    let obj_ctor = get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let mut done = std::collections::HashSet::new();
    for i in 0..order.length() {
        let Some(os) = order
            .get_index(scope, i)
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
        else {
            continue;
        };
        if done.contains(&os) {
            continue;
        }
        if let Some((_, kn, d)) = saved.iter().find(|(s, _, _)| s == &os) {
            v8::tc_scope!(let tc, scope);
            if call_method(
                tc,
                obj_ctor,
                "defineProperty",
                &[proto.into(), (*kn).into(), (*d).into()],
            )
            .is_some()
            {
                done.insert(os);
            }
        }
    }
    for (ks, kn, d) in &saved {
        if !done.contains(ks) {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(
                tc,
                obj_ctor,
                "defineProperty",
                &[proto.into(), (*kn).into(), (*d).into()],
            );
        }
    }
});

/// Lightweight child-iframe `Function.prototype.toString` masking and private
/// `diting#g:markNative` hook so wrapped `Date` / `Intl.*` proxies and native
/// getters in child realms render authentic `[native code]` strings without
/// leaking any global helper properties or touching the parent realm.
pub(crate) fn install_child_fn_tostring(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(fn_proto) = get_prop(scope, global, "Function")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig_ts) = get_prop(scope, fn_proto, "toString") else {
        return;
    };
    let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(get_proto_fn) = get_prop(scope, obj_ctor, "getPrototypeOf") else {
        return;
    };
    let Some(gopn_raw) = get_prop(scope, obj_ctor, "getOwnPropertyNames") else {
        return;
    };
    let st = v8::Array::new(scope, 4);
    st.set_index(scope, 0, orig_ts);
    st.set_index(scope, 1, get_proto_fn);
    st.set_index(scope, 3, gopn_raw);
    let slot = alloc_patch_slot(scope, global, st.into());
    if let Some(ts_fn) = v8::Function::builder_raw(cb_fn_to_string)
        .data(slot)
        .length(0)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let ts_name = v8_str(scope, "toString");
        ts_fn.set_name(ts_name);
        st.set_index(scope, 2, ts_fn.into());
        mark_native_direct(scope, ts_fn.into(), None);
        let mut tsd = PropertyDescriptor::new_from_value_writable(ts_fn.into(), true);
        tsd.set_enumerable(false);
        tsd.set_configurable(true);
        let tsk: Local<Name> = ts_name.into();
        let _ = fn_proto.define_property(scope, tsk, &tsd);
    }
    if let Some(mn) = v8::Function::builder_raw(cb_mark_native)
        .length(2)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        priv_set(scope, global, b"diting#g:markNative", mn.into());
    }
}

pub fn install_bootstrap(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let ops: Local<v8::Value> = v8::Object::new(scope).into();

    let fn_ctor = get_prop(scope, global, "Function")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    let fn_proto = get_prop(scope, fn_ctor, "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    let orig_ts = get_prop(scope, fn_proto, "toString").unwrap();

    let obj_ctor = get_prop(scope, global, "Object")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    let get_proto_fn = get_prop(scope, obj_ctor, "getPrototypeOf").unwrap();
    let gopn_raw = get_prop(scope, obj_ctor, "getOwnPropertyNames").unwrap();

    let acc_privs = v8::Set::new(scope);

    let st = v8::Array::new(scope, 4);
    st.set_index(scope, 0, orig_ts);
    st.set_index(scope, 1, get_proto_fn);
    st.set_index(scope, 3, gopn_raw);

    let slot = alloc_patch_slot(scope, global, st.into());

    // Function.prototype.toString (non-constructible, length 0, name "toString", no prototype)
    if let Some(ts_fn) = v8::Function::builder_raw(cb_fn_to_string)
        .data(slot)
        .length(0)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let ts_name = v8_str(scope, "toString");
        ts_fn.set_name(ts_name);
        st.set_index(scope, 2, ts_fn.into());
        mark_native_direct(scope, ts_fn.into(), None);
        let mut tsd = PropertyDescriptor::new_from_value_writable(ts_fn.into(), true);
        tsd.set_enumerable(false);
        tsd.set_configurable(true);
        let tsk: Local<Name> = ts_name.into();
        let _ = fn_proto.define_property(scope, tsk, &tsd);
    }

    // _markNative / __diting_cdp.markNative & _markNativeProto
    if let Some(mn) = v8::Function::builder_raw(cb_mark_native)
        .length(2)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let nm = v8_str(scope, "_markNative");
        mn.set_name(nm);
        priv_set(scope, global, b"diting#g:markNative", mn.into());
        cdp_ns_set(scope, global, "markNative", mn.into());
    }
    if let Some(mnp) = make_native_fn(
        scope,
        cb_mark_native_proto,
        "_markNativeProto",
        1,
        Some(slot),
    ) {
        install_hidden_val(scope, global, "_markNativeProto", mnp.into());
    }

    // Store internal ops table exclusively in a non-scriptable `v8::Private`
    // slot (`diting#g:ops`) so untrusted page JS cannot call engine ops directly.
    priv_set(scope, global, b"diting#g:ops", ops);
    if let Some(sh) = make_native_fn(scope, cb_scrollbar_hit, "scrollbarHit", 4, None) {
        priv_set(scope, global, b"diting#g:scrollbarHit", sh.into());
    }
    if let Some(ig) = make_native_fn(scope, cb_iframe_host_geom, "iframeHostGeom", 2, None) {
        priv_set(scope, global, b"diting#g:iframeHostGeom", ig.into());
        cdp_ns_set(scope, global, "iframeHostGeom", ig.into());
    }
    if let Some(sc) = make_native_fn(scope, cb_is_scroll_container, "isScrollContainer", 2, None) {
        priv_set(scope, global, b"diting#g:isScrollContainer", sc.into());
    }
    if let Some(em) = make_native_fn(scope, cb_emit_cdp_event, "emitCdpEvent", 1, None) {
        cdp_ns_set(scope, global, "emitCdpEvent", em.into());
    }
    if let Some(me) = make_native_fn(scope, cb_mint_cdp_emitter, "mintEventEmitter", 0, None) {
        cdp_ns_set(scope, global, "mintEventEmitter", me.into());
    }
    if let Some(mj) = make_native_fn(
        scope,
        cb_mint_cdp_json_emitter,
        "mintEventJsonEmitter",
        0,
        None,
    ) {
        cdp_ns_set(scope, global, "mintEventJsonEmitter", mj.into());
    }
    let z_enc = v8::Integer::new(scope, 0);
    if let Some(mw_enc) = make_native_fn(
        scope,
        cb_mint_popup_wire,
        "mintPopupWireEncode",
        0,
        Some(z_enc.into()),
    ) {
        cdp_ns_set(scope, global, "mintPopupWireEncode", mw_enc.into());
    }
    let o_dec = v8::Integer::new(scope, 1);
    if let Some(mw_dec) = make_native_fn(
        scope,
        cb_mint_popup_wire,
        "mintPopupWireDecode",
        0,
        Some(o_dec.into()),
    ) {
        cdp_ns_set(scope, global, "mintPopupWireDecode", mw_dec.into());
    }
    if let Some(mb) = make_native_fn(scope, cb_mint_cdp_binding, "mintBinding", 2, None) {
        cdp_ns_set(scope, global, "mintBinding", mb.into());
    }
    if let Some(po) = make_native_fn(
        scope,
        cb_install_popup_opener,
        "installPopupOpener",
        2,
        None,
    ) {
        cdp_ns_set(scope, global, "installPopupOpener", po.into());
    }
    if let Some(ps) = make_native_fn(
        scope,
        cb_seed_popup_session,
        "seedPopupSessionStorage",
        2,
        None,
    ) {
        cdp_ns_set(scope, global, "seedPopupSessionStorage", ps.into());
    }
    if let Some(pe) = make_native_fn(
        scope,
        cb_seed_popup_expandos,
        "seedPopupWindowExpandos",
        2,
        None,
    ) {
        cdp_ns_set(scope, global, "seedPopupWindowExpandos", pe.into());
    }

    // __def, __hideOwn, __accPrivs, __acc, __accRo, _domDeferred, __ditingReorderProto
    def_hidden_fn(scope, global, "__def", 3, cb_def_fn);
    def_hidden_fn(scope, global, "__hideOwn", 1, cb_hide_own_fn);
    priv_set(scope, global, b"diting#g:accPrivs", acc_privs.into());
    def_hidden_fn(scope, global, "__acc", 2, cb_acc_fn);
    def_hidden_fn(scope, global, "__accRo", 2, cb_acc_ro_fn);
    priv_set_fn(
        scope,
        global,
        b"diting#g:domDeferred",
        "_domDeferred",
        1,
        cb_dom_deferred_fn,
    );
    let m1 = v8::Integer::new(scope, 1);
    if let Some(rp) = make_native_fn(
        scope,
        cb_report_error_or_reorder,
        "__ditingReorderProto",
        2,
        Some(m1.into()),
    ) {
        install_hidden_val(scope, global, "__ditingReorderProto", rp.into());
    }

    // Window & Window[Symbol.hasInstance]
    let win_ctor = get_prop(scope, global, "Window")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| {
            let tmpl = v8::FunctionTemplate::builder_raw(super::v8_util::cb_noop).build(scope);
            let wn = v8_str(scope, "Window");
            tmpl.set_class_name(wn);
            let wf = tmpl.get_function(scope)?;
            wf.set_name(wn);
            set_prop(scope, global, "Window", wf.into());
            Some(wf)
        });
    if let Some(wc) = win_ctor
        && let Some(hi_fn) = make_native_fn(
            scope,
            cb_window_has_instance,
            "[Symbol.hasInstance]",
            1,
            None,
        )
    {
        let sym: Local<Name> = v8::Symbol::get_has_instance(scope).into();
        let mut hd = PropertyDescriptor::new_from_value_writable(hi_fn.into(), false);
        hd.set_enumerable(false);
        hd.set_configurable(true);
        let wco: Local<v8::Object> = wc.into();
        let _ = wco.define_property(scope, sym, &hd);
    }

    // reportError & mark structuredClone / reportError native
    if get_prop(scope, global, "reportError")
        .filter(|v| v.boolean_value(scope))
        .is_none()
    {
        let m0 = v8::Integer::new(scope, 0);
        if let Some(re_fn) = make_native_fn(
            scope,
            cb_report_error_or_reorder,
            "reportError",
            1,
            Some(m0.into()),
        ) {
            set_prop(scope, global, "reportError", re_fn.into());
        }
    }
    for fn_name in ["structuredClone", "reportError"] {
        if let Some(f) = get_prop(scope, global, fn_name).filter(|v| v.is_function()) {
            mark_native_direct(scope, f, None);
        }
    }

    // Snapshot-time pre-computation of `__diting_hide_list`
    let hide_arr = v8::Array::new(scope, 0);
    if let Some(gnames) = global.get_own_property_names(
        scope,
        GetPropertyNamesArgs {
            mode: KeyCollectionMode::OwnOnly,
            property_filter: PropertyFilter::ALL_PROPERTIES,
            index_filter: IndexFilter::IncludeIndices,
            ..Default::default()
        },
    ) {
        let mut out_idx = 0u32;
        for i in 0..gnames.length() {
            let Some(kv) = gnames.get_index(scope, i).and_then(|v| v.to_string(scope)) else {
                continue;
            };
            let ks = kv.to_rust_string_lossy(scope);
            if ks.starts_with('_') || ks.contains("diting") || ks.contains("Diting") {
                hide_arr.set_index(scope, out_idx, kv.into());
                out_idx += 1;
            }
        }
    }
    priv_set(scope, global, b"diting#g:hide_list", hide_arr.into());
}
