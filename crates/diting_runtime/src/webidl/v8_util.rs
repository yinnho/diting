//! Shared low-level V8 callback/property/promise/slot helpers for WebIDL
//! binding modules (single source of truth; eliminates verbatim copies across
//! `webidl/*.rs`).

use v8::{self, Local};

use super::blob_form_d1e::{call_global, call_method, get_prop};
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
