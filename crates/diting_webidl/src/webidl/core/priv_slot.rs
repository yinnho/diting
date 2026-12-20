//! Hidden `v8::Private` per-object & per-global slot helpers (invisible to JS,
//! V8 152 snapshot-serializable, zero ephemeron `WeakMap` overhead, zero
//! `globalThis.__diting_*` property pollution).

use v8::{self, Local};

use super::{as_arr, as_fn, as_map, as_obj, as_set, istr};
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};

/// Internalized `v8::Private` key for hidden per-object slots (invisible to JS,
/// zero ephemeron WeakMap overhead, zero `alloc_patch_slot`).
#[inline]
pub(crate) fn priv_key_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &[u8],
) -> Local<'s, v8::Private> {
    let k = istr(scope, name);
    v8::Private::for_api(scope, Some(k))
}

#[inline]
pub(super) fn priv_unwrapped<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if obj.is_proxy() {
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, obj)
    } else {
        None
    }
}

/// Read hidden `v8::Private` slot `name` on `obj` (`None` if absent or `undefined`).
#[inline]
pub(crate) fn priv_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let pk = priv_key_bytes(scope, name);
    let v = if let Some(t) = priv_unwrapped(scope, obj) {
        t.get_private(scope, pk)
    } else {
        obj.get_private(scope, pk)
    };
    v.filter(|v| !v.is_undefined())
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Object`.
#[inline]
pub(crate) fn priv_get_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Object>> {
    priv_get(scope, obj, name).and_then(as_obj)
}

/// Read hidden `v8::Private` slot `name` on an arbitrary JS value (`None` for primitives/null).
#[inline]
pub(crate) fn priv_get_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    name: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let obj = Local::<v8::Object>::try_from(val).ok()?;
    priv_get(scope, obj, name)
}

/// Read hidden `v8::Private` slot `name` on an arbitrary JS value as a `v8::Object`.
#[inline]
pub(crate) fn priv_get_val_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    name: &[u8],
) -> Option<Local<'s, v8::Object>> {
    priv_get_val(scope, val, name).and_then(as_obj)
}

/// Set hidden `v8::Private` slot `name` on `obj`.
#[inline]
pub(crate) fn priv_set(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    val: Local<'_, v8::Value>,
) {
    let pk = priv_key_bytes(scope, name);
    if let Some(t) = priv_unwrapped(scope, obj) {
        let _ = t.set_private(scope, pk, val);
    } else {
        let _ = obj.set_private(scope, pk, val);
    }
}

/// Set hidden `v8::Private` slot `name` on an arbitrary JS value (no-op for primitives/null).
#[inline]
pub(crate) fn priv_set_val(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Value>,
    name: &[u8],
    val: Local<'_, v8::Value>,
) {
    if let Ok(obj) = Local::<v8::Object>::try_from(target) {
        priv_set(scope, obj, name, val);
    }
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Array`.
#[inline]
pub(crate) fn priv_get_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Array>> {
    priv_get(scope, obj, name).and_then(as_arr)
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Function`.
#[inline]
pub(crate) fn priv_get_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Function>> {
    priv_get(scope, obj, name).and_then(as_fn)
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `bool` (`false` if absent).
#[inline]
pub(crate) fn priv_get_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> bool {
    priv_get(scope, obj, name).is_some_and(|v| v.boolean_value(scope))
}

/// Read hidden `v8::Private` slot `name` on `obj` as an `i32`.
#[inline]
pub(crate) fn priv_get_i32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<i32> {
    priv_get(scope, obj, name).and_then(|v| v.int32_value(scope))
}

/// Set hidden `v8::Private` slot `name` on `obj` to a boolean.
#[inline]
pub(crate) fn priv_set_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    val: bool,
) {
    let bv = v8::Boolean::new(scope, val);
    priv_set(scope, obj, name, bv.into());
}

/// Set hidden `v8::Private` slot `name` on `obj` to an `i32`.
#[inline]
pub(crate) fn priv_set_i32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    val: i32,
) {
    let iv = v8::Integer::new(scope, val);
    priv_set(scope, obj, name, iv.into());
}

/// Call a function stored at hidden `v8::Private` slot `name` on `obj`.
#[inline]
pub(crate) fn priv_call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = priv_get_fn(scope, obj, name)?;
    f.call(scope, obj.into(), args)
}

/// Delete hidden `v8::Private` slot `name` on `obj`.
#[inline]
pub(crate) fn priv_delete(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) {
    let pk = priv_key_bytes(scope, name);
    if let Some(t) = priv_unwrapped(scope, obj) {
        let _ = t.delete_private(scope, pk);
    } else {
        let _ = obj.delete_private(scope, pk);
    }
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Map`.
#[inline]
pub(crate) fn priv_get_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Map>> {
    priv_get(scope, obj, name).and_then(as_map)
}

/// Read hidden `v8::Private` slot `name` on `obj` as a `v8::Set`.
#[inline]
pub(crate) fn priv_get_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Set>> {
    priv_get(scope, obj, name).and_then(as_set)
}

/// Read hidden `v8::Private` slot `name` on `obj` as `f64`.
#[inline]
pub(crate) fn priv_get_f64(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<f64> {
    priv_get(scope, obj, name).and_then(|v| v.number_value(scope))
}

/// Read hidden `v8::Private` slot `name` on `obj` as `u32`.
#[inline]
pub(crate) fn priv_get_u32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<u32> {
    priv_get(scope, obj, name).and_then(|v| v.uint32_value(scope))
}

/// Return (or lazily create) a `v8::Map` at hidden `v8::Private` slot `name` on `obj`.
pub(crate) fn priv_ensure_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Local<'s, v8::Map> {
    if let Some(m) = priv_get_map(scope, obj, name) {
        return m;
    }
    let m = v8::Map::new(scope);
    priv_set(scope, obj, name, m.into());
    m
}

/// Call a function stored at hidden `v8::Private` slot `name` on the current context's `global`.
#[inline]
pub(crate) fn priv_call_cur<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &[u8],
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    priv_call(scope, global, name, args)
}

/// Install a native function directly onto `global`'s hidden `v8::Private` slot `name`.
pub(crate) fn priv_install_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    priv_name: &[u8],
    fn_name: &str,
    len: i32,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Function>> {
    let f = make_native_fn(scope, cb, fn_name, len, data)?;
    priv_set(scope, global, priv_name, f.into());
    Some(f)
}

/// Install a zero-arity unnamed native function onto `global`'s hidden `v8::Private` slot `name`.
pub(crate) fn priv_install_fn0<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    priv_name: &[u8],
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    let _ = priv_install_fn(scope, global, priv_name, "", 0, cb, data);
}

/// Test whether `obj` carries hidden `v8::Private` slot `name`.
#[inline]
pub(crate) fn priv_has(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> bool {
    let pk = priv_key_bytes(scope, name);
    if let Some(t) = priv_unwrapped(scope, obj) {
        t.has_private(scope, pk).unwrap_or(false)
    } else {
        obj.has_private(scope, pk).unwrap_or(false)
    }
}

/// Test whether an arbitrary JS value carries hidden `v8::Private` slot `name`.
#[inline]
pub(crate) fn priv_has_val(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    name: &[u8],
) -> bool {
    Local::<v8::Object>::try_from(val)
        .ok()
        .is_some_and(|obj| priv_has(scope, obj, name))
}
