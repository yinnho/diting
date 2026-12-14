//! Shared low-level V8 callback/property/promise/slot helpers for WebIDL
//! binding modules (single source of truth; eliminates verbatim copies across
//! `webidl/*.rs`).

use v8::{self, Local};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn as mk_val_fn;
use super::finalize_window::{
    alloc_patch_slot as raw_alloc_patch_slot, make_native_fn,
    read_patch_slot as raw_read_patch_slot, RawCb,
};
use super::tail_dom_canvas::read_patch_slot;

/// Read an object stored at index `idx` in a V8 callback context `Array`.
pub(crate) fn ctx_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    Local::<v8::Object>::try_from(ctx.get_index(scope, idx)?).ok()
}

/// Construct a fresh `new WeakMap()` from `global`.
pub(crate) fn new_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, "WeakMap").unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    ctor.new_instance(scope, &[])
}

/// Fetch `global[name].prototype` as a `v8::Object`.
pub(crate) fn get_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, name).unwrap();
    let ctor = Local::<v8::Object>::try_from(global.get(scope, k.into())?).ok()?;
    let pk = v8::String::new(scope, "prototype").unwrap();
    Local::<v8::Object>::try_from(ctor.get(scope, pk.into())?).ok()
}

/// Read a patch slot holding a `v8::Object` (takes `slot: i32`).
pub(crate) fn read_slot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Object>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

/// Mark a JS value as native via `__diting_markNative(val)`.
pub(crate) fn mark_native_val(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let _ = call_global(scope, global, "__diting_markNative", &[val]);
}

/// Build a native V8 function carrying an `i32` data tag.
pub(crate) fn mk_i32_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: i32,
) -> Local<'s, v8::Function> {
    let dv = v8::Integer::new(scope, data);
    make_native_fn(scope, cb, name, len, Some(dv.into())).unwrap()
}

/// Allocate a patch slot and return its `i32` index.
pub(crate) fn alloc_slot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> i32 {
    raw_alloc_patch_slot(scope, global, val)
        .int32_value(scope)
        .unwrap_or(0)
}

/// Read a patch slot by `i32` index.
pub(crate) fn get_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    idx: i32,
) -> Option<Local<'s, v8::Value>> {
    let iv = v8::Integer::new(scope, idx);
    raw_read_patch_slot(scope, iv.into())
}

/// Call `global.Promise.resolve(val)`.
pub(crate) fn promise_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let p =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, p, "resolve", &[val])
}

/// Call `global.Promise.reject(err)`.
pub(crate) fn promise_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let p =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, p, "reject", &[err])
}

/// Call `global.Date.now()` and return milliseconds (0.0 on failure).
pub(crate) fn date_now(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

/// Call `Reflect[method](...call_args)` in the current context.
pub(crate) fn reflect_call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    method: &str,
    call_args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let rk = v8::String::new(scope, "Reflect").unwrap();
    let reflect = Local::<v8::Object>::try_from(global.get(scope, rk.into())?).ok()?;
    call_method(scope, reflect, method, call_args)
}

/// Call `Object.create(proto)` in the current context.
pub(crate) fn object_create<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "Object").unwrap();
    let ck = v8::String::new(scope, "create").unwrap();
    let oc = Local::<v8::Object>::try_from(global.get(scope, ok.into())?).ok()?;
    let cf = Local::<v8::Function>::try_from(oc.get(scope, ck.into())?).ok()?;
    Local::<v8::Object>::try_from(cf.call(scope, oc.into(), &[proto.into()])?).ok()
}

/// Pack `(slot, op)` into a fresh 2-element patch slot array.
pub(crate) fn mk_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: Local<'_, v8::Value>,
    op: i32,
) -> Local<'s, v8::Value> {
    let a = v8::Array::new(scope, 2);
    a.set_index(scope, 0, slot);
    let ov = v8::Integer::new(scope, op);
    a.set_index(scope, 1, ov.into());
    raw_alloc_patch_slot(scope, global, a.into())
}

/// Call `__diting_liftSlot(obj)` and unwrap the resulting object.
pub(crate) fn lift_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    call_global(scope, global, "__diting_liftSlot", &[obj.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

/// Fetch or create a V8 `Private::for_api` key by name.
pub(crate) fn priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let s = v8::String::new(scope, name).unwrap();
    v8::Private::for_api(scope, Some(s))
}

/// Create an already-rejected `Promise` carrying `err`.
pub(crate) fn rejected_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    err: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let _ = resolver.reject(scope, err);
    Some(resolver.get_promise(scope).into())
}

/// True when `s` is non-empty and every byte is an ASCII decimal digit.
pub(crate) fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// Convert a JS iterable's `Symbol.iterator` function + receiver into a
/// `Vec<String>` per WebIDL §3.2.21, throwing Chrome-shaped `TypeError`s on
/// non-object iterator / non-callable `next` / non-object step result, and
/// checking `scope.is_execution_terminating()` so infinite iterators honor
/// the watchdog.
pub(crate) fn collect_string_sequence_from_iter(
    scope: &mut v8::PinScope<'_, '_>,
    iter_fn: Local<'_, v8::Function>,
    target: Local<'_, v8::Object>,
    err_prefix: &str,
) -> Option<Vec<String>> {
    let iter_v = iter_fn.call(scope, target.into(), &[])?;
    let Ok(iter_obj) = Local::<v8::Object>::try_from(iter_v) else {
        super::convert::throw_type_error(
            scope,
            &format!("{err_prefix}: Iterator result is not an object."),
        );
        return None;
    };
    const MAX_STRING_SEQUENCE_LEN: usize = 65_536;
    let mut out = Vec::new();
    let mut steps = 0usize;
    loop {
        if (steps & 1023) == 1023 && scope.is_execution_terminating() {
            return None;
        }
        if out.len() >= MAX_STRING_SEQUENCE_LEN {
            super::convert::throw_range_error(
                scope,
                &format!("{err_prefix}: Sequence length exceeds maximum supported limit."),
            );
            return None;
        }
        steps += 1;
        let next_fn_v = get_prop(scope, iter_obj, "next")?;
        let Ok(next_fn) = Local::<v8::Function>::try_from(next_fn_v) else {
            super::convert::throw_type_error(
                scope,
                &format!("{err_prefix}: Iterator next is not callable."),
            );
            return None;
        };
        let step_v = next_fn.call(scope, iter_obj.into(), &[])?;
        let Ok(step_obj) = Local::<v8::Object>::try_from(step_v) else {
            super::convert::throw_type_error(
                scope,
                &format!("{err_prefix}: Iterator result is not an object."),
            );
            return None;
        };
        let done_v = get_prop(scope, step_obj, "done")?;
        if done_v.boolean_value(scope) {
            break;
        }
        let val_v = get_prop(scope, step_obj, "value")?;
        let val_s = val_v.to_string(scope)?;
        out.push(val_s.to_rust_string_lossy(scope));
    }
    Some(out)
}

/// Read a patch slot holding a `v8::Array` (takes `slot: i32`).
pub(crate) fn read_slot_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

/// Canonical WebIDL / ES `Array` index parser (`"0"` or `[1-9][0-9]*` `< 2^32 - 1`).
pub(crate) fn parse_array_index(s: &str) -> Option<u32> {
    if s == "0" {
        return Some(0);
    }
    let b = s.as_bytes();
    if b.is_empty() || b[0] == b'0' || !b.iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let n = s.parse::<u64>().ok()?;
    (n < 4_294_967_295).then_some(n as u32)
}

/// ES `parseFloat` prefix scanner: trims leading whitespace, parses `[+-]?` +
/// decimal mantissa + optional valid `[eE][+-]?\d+`, returning `NaN` on empty.
pub(crate) fn parse_js_float_prefix(s: &str) -> f64 {
    let trimmed = s.trim_start();
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut has_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
    }
    if !has_digit {
        return f64::NAN;
    }
    let save = i;
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            i = save;
        }
    }
    trimmed[..i].parse::<f64>().unwrap_or(f64::NAN)
}

/// Define an enumerable, configurable accessor property via `Object.defineProperty`.
pub(crate) fn def_acc_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    getter: Local<'_, v8::Function>,
    setter: Option<Local<'_, v8::Function>>,
) {
    let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let desc = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "get", getter.into());
    if let Some(sf) = setter {
        set_prop(scope, desc, "set", sf.into());
    }
    set_prop(scope, desc, "enumerable", tr.into());
    set_prop(scope, desc, "configurable", tr.into());
    let k = v8_str(scope, name);
    let _ = call_method(
        scope,
        obj_ctor,
        "defineProperty",
        &[proto.into(), k.into(), desc.into()],
    );
}

/// Define a non-enumerable live accessor on `global` and register `name` in `__diting_hide_list`.
pub(crate) fn define_hidden_live_accessor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    get_cb: RawCb,
    set_cb: RawCb,
    data: Local<'s, v8::Value>,
) {
    let k = v8_str(scope, name);
    if global.has_own_property(scope, k.into()).unwrap_or(false) {
        return;
    }
    let g = mk_val_fn(scope, get_cb, &format!("get {name}"), 0, data);
    let s = mk_val_fn(scope, set_cb, &format!("set {name}"), 1, data);
    let mut desc = v8::PropertyDescriptor::new_from_get_set(g.into(), s.into());
    desc.set_enumerable(false);
    desc.set_configurable(true);
    let _ = global.define_property(scope, k.into(), &desc);
    if let Some(hl) = get_prop(scope, global, "__diting_hide_list")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let idx = hl.length();
        hl.set_index(scope, idx, k.into());
    }
}

/// Call `_domRaw(op, a1, a2)`, parse any JSON string result, and return as `v8::Array`.
pub(crate) fn dom_raw_parse_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    op: &str,
    a1: &str,
    a2: &str,
) -> Option<Local<'s, v8::Array>> {
    let op_s = v8_str(scope, op);
    let s1 = v8_str(scope, a1);
    let s2 = v8_str(scope, a2);
    let raw = call_global(
        scope,
        global,
        "_domRaw",
        &[op_s.into(), s1.into(), s2.into()],
    )?;
    let val = if let Ok(s) = Local::<v8::String>::try_from(raw) {
        v8::json::parse(scope, s)?
    } else {
        raw
    };
    Local::<v8::Array>::try_from(val).ok()
}

/// Copy bytes out of a V8 `ArrayBufferView` or `ArrayBuffer`, safely respecting
/// `byte_offset`/`byte_length` and detached backing stores.
pub(crate) fn bytes_from_buffer_source(val: Local<'_, v8::Value>) -> Option<Vec<u8>> {
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(val) {
        let len = view.byte_length();
        let mut buf = vec![0u8; len];
        if len > 0 {
            let n = view.copy_contents(&mut buf);
            buf.truncate(n);
        }
        return Some(buf);
    }
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
        let bs = ab.get_backing_store();
        let len = ab.byte_length().min(bs.len());
        return Some(bs.iter().take(len).map(std::cell::Cell::get).collect());
    }
    None
}

/// Allocate a fresh V8 `Uint8Array` backed by a copy of `data`.
pub(crate) fn uint8_array_from_slice<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: &[u8],
) -> Local<'s, v8::Uint8Array> {
    let ab = v8::ArrayBuffer::new(scope, data.len());
    if !data.is_empty() {
        let bs = ab.get_backing_store();
        for (slot, &b) in bs.iter().zip(data.iter()) {
            slot.set(b);
        }
    }
    v8::Uint8Array::new(scope, ab, 0, data.len()).unwrap()
}

pub(crate) const PRIV_FETCH_SKIP_DOC_CSP: &str = "diting:fetch_skip_doc_csp";
pub(crate) const PRIV_FETCH_SW_HOP: &str = "diting:fetch_sw_hop";
pub(crate) const PRIV_FETCH_RESOURCE_TYPE: &str = "diting:fetch_resource_type";
pub(crate) const PRIV_FETCH_WORKER_WID: &str = "diting:fetch_worker_wid";
pub(crate) const PRIV_FETCH_WORKER_OPAQUE: &str = "diting:fetch_worker_opaque";
pub(crate) const PRIV_FETCH_FORCE_PREFLIGHT: &str = "diting:fetch_force_preflight";
pub(crate) const PRIV_FETCH_EXPLICIT_SIGNAL: &str = "diting:fetch_explicit_signal";
pub(crate) const PRIV_SW_REDIR_COUNT: &str = "diting:sw_redir_count";
pub(crate) const PRIV_XHR_IS_WORKER: &str = "diting:xhr_is_worker";
pub(crate) const PRIV_XHR_WORKER_WID: &str = "diting:xhr_worker_wid";
pub(crate) const PRIV_WS_WORKER_FLAG: &str = "diting:ws_worker_flag";

pub(crate) fn set_priv_val(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = priv_key(scope, name);
    let _ = obj.set_private(scope, k, val);
}

pub(crate) fn get_priv_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let k = priv_key(scope, name);
    obj.get_private(scope, k)
        .filter(|v| !v.is_undefined() && !v.is_null())
}

pub(crate) fn set_priv_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: bool,
) {
    let bv = v8::Boolean::new(scope, val);
    set_priv_val(scope, obj, name, bv.into());
}

pub(crate) fn get_priv_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    let k = priv_key(scope, name);
    obj.get_private(scope, k).is_some_and(|v| v.is_true())
}

pub(crate) fn set_priv_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: &str,
) {
    let sv = v8::String::new(scope, val).unwrap();
    set_priv_val(scope, obj, name, sv.into());
}

pub(crate) fn copy_fetch_internal_privs(
    scope: &mut v8::PinScope<'_, '_>,
    src: Local<'_, v8::Object>,
    dst: Local<'_, v8::Object>,
) {
    for name in [
        PRIV_FETCH_SKIP_DOC_CSP,
        PRIV_FETCH_RESOURCE_TYPE,
        PRIV_FETCH_WORKER_WID,
        PRIV_FETCH_WORKER_OPAQUE,
        PRIV_FETCH_FORCE_PREFLIGHT,
    ] {
        if let Some(v) = get_priv_val(scope, src, name) {
            set_priv_val(scope, dst, name, v);
        }
    }
}
