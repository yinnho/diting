//! Shared low-level V8 callback/property/promise/slot helpers for WebIDL
//! binding modules (single source of truth; eliminates verbatim copies across
//! `webidl/*.rs`).

use v8::{self, Local};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn as mk_val_fn;
use super::finalize_window::{
    alloc_patch_slot as raw_alloc_patch_slot, make_native_fn,
    read_patch_slot as raw_read_patch_slot, wm_get, RawCb,
};

/// Declare a V8 native function callback (`unsafe extern "C" fn`) without repeating
/// the `FunctionCallbackInfo` / `FunctionCallbackArguments` / `callback_scope!` /
/// `ReturnValue` / `global` preamble.
///
/// Supported parameter shapes (zero unused bindings in any arm):
/// - `()` — no-op callback (`_info`)
/// - `(scope)` — `v8::callback_scope!` only
/// - `(scope, mut rv)` — `scope` + `ReturnValue`
/// - `(scope, args)` — `scope` + `FunctionCallbackArguments`
/// - `(scope, args, mut rv)` — `scope` + `args` + `ReturnValue`
/// - `(scope, global, _)` — `scope` + `global` (no `args`)
/// - `(scope, global, _, mut rv)` — `scope` + `global` + `ReturnValue` (no `args`)
/// - `(scope, global, args)` — `scope` + `global` + `args`
/// - `(scope, global, args, mut rv)` — `scope` + `global` + `args` + `ReturnValue`
macro_rules! webidl_cb {
    ($(#[$meta:meta])* $vis:vis fn $name:ident() { $($body:tt)* }) => {
        $(#[$meta])*
        $vis unsafe extern "C" fn $name(_info: *const ::v8::FunctionCallbackInfo) {
            $($body)*
        }
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident) { $($body:tt)* }) => {
        $(#[$meta])*
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            let info = unsafe { &*info };
            ::v8::callback_scope!(unsafe $scope, info);
            $($body)*
        }
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, mut $rv:ident) { $($body:tt)* }) => {
        $(#[$meta])*
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            let info = unsafe { &*info };
            let mut $rv = ::v8::ReturnValue::<::v8::Value>::from_function_callback_info(info);
            ::v8::callback_scope!(unsafe $scope, info);
            $($body)*
        }
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $args:ident) { $($body:tt)* }) => {
        $(#[$meta])*
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            let info = unsafe { &*info };
            let parts = info.get_parts();
            let $args =
                ::v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
            ::v8::callback_scope!(unsafe $scope, info);
            $($body)*
        }
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $args:ident, mut $rv:ident) { $($body:tt)* }) => {
        $(#[$meta])*
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            let info = unsafe { &*info };
            let parts = info.get_parts();
            let $args =
                ::v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
            let mut $rv = ::v8::ReturnValue::<::v8::Value>::from_function_callback_info(info);
            ::v8::callback_scope!(unsafe $scope, info);
            $($body)*
        }
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $global:ident, _) { $($body:tt)* }) => {
        $(#[$meta])*
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            let info = unsafe { &*info };
            ::v8::callback_scope!(unsafe $scope, info);
            let $global = $scope.get_current_context().global($scope);
            $($body)*
        }
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $global:ident, _, mut $rv:ident) { $($body:tt)* }) => {
        $(#[$meta])*
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            let info = unsafe { &*info };
            let mut $rv = ::v8::ReturnValue::<::v8::Value>::from_function_callback_info(info);
            ::v8::callback_scope!(unsafe $scope, info);
            let $global = $scope.get_current_context().global($scope);
            $($body)*
        }
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $global:ident, $args:ident) { $($body:tt)* }) => {
        $(#[$meta])*
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            let info = unsafe { &*info };
            let parts = info.get_parts();
            let $args =
                ::v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
            ::v8::callback_scope!(unsafe $scope, info);
            let $global = $scope.get_current_context().global($scope);
            $($body)*
        }
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $global:ident, $args:ident, mut $rv:ident) { $($body:tt)* }) => {
        $(#[$meta])*
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            let info = unsafe { &*info };
            let parts = info.get_parts();
            let $args =
                ::v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
            let mut $rv = ::v8::ReturnValue::<::v8::Value>::from_function_callback_info(info);
            ::v8::callback_scope!(unsafe $scope, info);
            let $global = $scope.get_current_context().global($scope);
            $($body)*
        }
    };
}
pub(crate) use webidl_cb;

/// Create an internalized one-byte ASCII V8 string.
#[inline]
pub(crate) fn istr<'s>(scope: &v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

/// Checked downcast from a V8 value/object handle to `v8::Object`.
#[inline]
pub(crate) fn as_obj<'s>(val: impl Into<Local<'s, v8::Value>>) -> Option<Local<'s, v8::Object>> {
    Local::<v8::Object>::try_from(val.into()).ok()
}

/// Checked downcast from a V8 value/object handle to `v8::Function`.
#[inline]
pub(crate) fn as_fn<'s>(val: impl Into<Local<'s, v8::Value>>) -> Option<Local<'s, v8::Function>> {
    Local::<v8::Function>::try_from(val.into()).ok()
}

/// Checked downcast from a V8 value/object handle to `v8::Array`.
#[inline]
pub(crate) fn as_arr<'s>(val: impl Into<Local<'s, v8::Value>>) -> Option<Local<'s, v8::Array>> {
    Local::<v8::Array>::try_from(val.into()).ok()
}

/// Checked downcast from a V8 value/object handle to `v8::String`.
#[inline]
pub(crate) fn as_str<'s>(val: impl Into<Local<'s, v8::Value>>) -> Option<Local<'s, v8::String>> {
    Local::<v8::String>::try_from(val.into()).ok()
}

/// Checked downcast from a V8 value/object handle to `v8::Map`.
#[inline]
pub(crate) fn as_map<'s>(val: impl Into<Local<'s, v8::Value>>) -> Option<Local<'s, v8::Map>> {
    Local::<v8::Map>::try_from(val.into()).ok()
}

/// Checked downcast from a V8 value/object handle to `v8::Set`.
#[inline]
pub(crate) fn as_set<'s>(val: impl Into<Local<'s, v8::Value>>) -> Option<Local<'s, v8::Set>> {
    Local::<v8::Set>::try_from(val.into()).ok()
}

/// Read property `name` on `obj` as a `v8::Object`.
#[inline]
pub(crate) fn prop_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, obj, name).and_then(as_obj)
}

/// Read property `name` on `obj` as a `v8::Function`.
#[inline]
pub(crate) fn prop_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Function>> {
    get_prop(scope, obj, name).and_then(as_fn)
}

/// Read property `name` on `obj` as a `v8::Array`.
#[inline]
pub(crate) fn prop_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Array>> {
    get_prop(scope, obj, name).and_then(as_arr)
}

/// Read property `name` on `obj` as a `v8::Map`.
#[inline]
pub(crate) fn prop_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Map>> {
    get_prop(scope, obj, name).and_then(as_map)
}

/// Read property `name` on `obj` as a `v8::Set`.
#[inline]
pub(crate) fn prop_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Set>> {
    get_prop(scope, obj, name).and_then(as_set)
}

/// Read property `name` on `obj` as a Rust `String`, returning `None` if not a JS string.
#[inline]
pub(crate) fn prop_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    get_prop(scope, obj, name)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

/// Read property `name` on `obj` and coerce via `to_rust_string_lossy`.
#[inline]
pub(crate) fn prop_str_lossy(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    get_prop(scope, obj, name).map(|v| v.to_rust_string_lossy(scope))
}

/// Read property `name` on `obj`, run JS `ToString`, and return a Rust `String`.
#[inline]
pub(crate) fn prop_to_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    get_prop(scope, obj, name)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
}

/// Read property `name` on `obj` as `f64` via `number_value`.
#[inline]
pub(crate) fn prop_f64(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<f64> {
    get_prop(scope, obj, name).and_then(|v| v.number_value(scope))
}

/// Read property `name` on `obj` as `i32` via `int32_value`.
#[inline]
pub(crate) fn prop_i32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<i32> {
    get_prop(scope, obj, name).and_then(|v| v.int32_value(scope))
}

/// Read property `name` on `obj` as `u32` via `uint32_value`.
#[inline]
pub(crate) fn prop_u32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<u32> {
    get_prop(scope, obj, name).and_then(|v| v.uint32_value(scope))
}

/// Read property `name` on `obj` as a JS boolean (`false` if missing/thrown).
#[inline]
pub(crate) fn prop_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    get_prop(scope, obj, name).is_some_and(|v| v.boolean_value(scope))
}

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
fn priv_unwrapped<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if obj.is_proxy() {
        super::dispatch::unwrap_platform_proxy(scope, obj)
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

/// Read element `idx` from an array/object as a `v8::Object`.
#[inline]
pub(crate) fn idx_obj<'s, 'a>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: impl Into<Local<'a, v8::Object>>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    arr.into().get_index(scope, idx).and_then(as_obj)
}

/// Read element `idx` from an array/object as a `v8::Function`.
#[inline]
pub(crate) fn idx_fn<'s, 'a>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: impl Into<Local<'a, v8::Object>>,
    idx: u32,
) -> Option<Local<'s, v8::Function>> {
    arr.into().get_index(scope, idx).and_then(as_fn)
}

/// Read element `idx` from an array/object as a `v8::Array`.
#[inline]
pub(crate) fn idx_arr<'s, 'a>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: impl Into<Local<'a, v8::Object>>,
    idx: u32,
) -> Option<Local<'s, v8::Array>> {
    arr.into().get_index(scope, idx).and_then(as_arr)
}

/// Read element `idx` from an array/object as a `v8::Map`.
#[inline]
pub(crate) fn idx_map<'s, 'a>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: impl Into<Local<'a, v8::Object>>,
    idx: u32,
) -> Option<Local<'s, v8::Map>> {
    arr.into().get_index(scope, idx).and_then(as_map)
}

/// Read element `idx` from an array/object as a `v8::Set`.
#[inline]
pub(crate) fn idx_set<'s, 'a>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: impl Into<Local<'a, v8::Object>>,
    idx: u32,
) -> Option<Local<'s, v8::Set>> {
    arr.into().get_index(scope, idx).and_then(as_set)
}

/// Read element `idx` from an array/object as a Rust `String` (only if JS string).
#[inline]
pub(crate) fn idx_str<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    arr: impl Into<Local<'a, v8::Object>>,
    idx: u32,
) -> Option<String> {
    arr.into()
        .get_index(scope, idx)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

/// Read element `idx` from an array/object and coerce via `to_rust_string_lossy`.
#[inline]
pub(crate) fn idx_str_lossy<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    arr: impl Into<Local<'a, v8::Object>>,
    idx: u32,
) -> Option<String> {
    arr.into()
        .get_index(scope, idx)
        .map(|v| v.to_rust_string_lossy(scope))
}

/// Read element `idx` from an array/object as `i32`.
#[inline]
pub(crate) fn idx_i32<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    arr: impl Into<Local<'a, v8::Object>>,
    idx: u32,
) -> Option<i32> {
    arr.into()
        .get_index(scope, idx)
        .and_then(|v| v.int32_value(scope))
}

/// Read element `idx` from an array/object as `u32`.
#[inline]
pub(crate) fn idx_u32<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    arr: impl Into<Local<'a, v8::Object>>,
    idx: u32,
) -> Option<u32> {
    arr.into()
        .get_index(scope, idx)
        .and_then(|v| v.uint32_value(scope))
}

/// Read element `idx` from an array/object as `f64`.
#[inline]
pub(crate) fn idx_f64<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    arr: impl Into<Local<'a, v8::Object>>,
    idx: u32,
) -> Option<f64> {
    arr.into()
        .get_index(scope, idx)
        .and_then(|v| v.number_value(scope))
}

/// Read element `idx` from an array/object as a JS boolean (`false` if missing/thrown).
#[inline]
pub(crate) fn idx_bool<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    arr: impl Into<Local<'a, v8::Object>>,
    idx: u32,
) -> bool {
    arr.into()
        .get_index(scope, idx)
        .is_some_and(|v| v.boolean_value(scope))
}

/// Set string property `name` on `obj`.
#[inline]
pub(crate) fn set_prop_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: &str,
) {
    let sv = v8_str(scope, val);
    set_prop(scope, obj, name, sv.into());
}

/// Set boolean property `name` on `obj`.
#[inline]
pub(crate) fn set_prop_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: bool,
) {
    let bv = v8::Boolean::new(scope, val);
    set_prop(scope, obj, name, bv.into());
}

/// Set `i32` property `name` on `obj`.
#[inline]
pub(crate) fn set_prop_i32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: i32,
) {
    let iv = v8::Integer::new(scope, val);
    set_prop(scope, obj, name, iv.into());
}

/// Set `f64` property `name` on `obj`.
#[inline]
pub(crate) fn set_prop_f64(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: f64,
) {
    let nv = v8::Number::new(scope, val);
    set_prop(scope, obj, name, nv.into());
}

/// Read an object stored at index `idx` in a V8 callback context `Array`.
pub(crate) fn ctx_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    idx_obj(scope, ctx, idx)
}

/// Construct a fresh `new WeakMap()` from `global`.
pub(crate) fn new_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    prop_fn(scope, global, "WeakMap")?.new_instance(scope, &[])
}

/// Fetch `global[name].prototype` as a `v8::Object`.
pub(crate) fn get_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let ctor = prop_obj(scope, global, name)?;
    prop_obj(scope, ctor, "prototype")
}

/// Read a patch slot holding a `v8::Object` (takes `slot: i32`).
pub(crate) fn read_slot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Object>> {
    get_slot(scope, global, slot).and_then(as_obj)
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

/// Read a patch slot by `i32` index (uses Wave 6A cached `read_patch_slot`).
pub(crate) fn get_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    idx: i32,
) -> Option<Local<'s, v8::Value>> {
    if idx < 0 {
        return None;
    }
    let iv = v8::Integer::new(scope, idx);
    raw_read_patch_slot(scope, iv.into())
}

/// Pack `(slot, op)` into a 30-bit Smi: `(slot << 8) | (op & 0xFF)`.
#[inline]
pub(crate) const fn pack_data(slot: i32, op: i32) -> i32 {
    (slot << 8) | (op & 0xFF)
}

#[inline]
pub(crate) const fn unpack_slot(packed: i32) -> i32 {
    packed >> 8
}

#[inline]
pub(crate) const fn unpack_op(packed: i32) -> i32 {
    packed & 0xFF
}

/// Read an object value from a JS `WeakMap`.
#[inline]
pub(crate) fn wm_get_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    wm_get(scope, wm, key).and_then(as_obj)
}

/// Wrap `global[ctor_name].prototype[method_name]` with a native callback receiving
/// the original function's patch-slot index as `i32` data.
pub(crate) fn wrap_proto_method(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctor_name: &str,
    method_name: &str,
    arity: i32,
    cb: RawCb,
) {
    let Some(proto) = get_proto(scope, global, ctor_name) else {
        return;
    };
    let Some(orig) = prop_fn(scope, proto, method_name) else {
        return;
    };
    let slot = alloc_slot(scope, global, orig.into());
    let wrapped = mk_i32_fn(scope, cb, method_name, arity, slot);
    let k = v8_str(scope, method_name);
    let mut d = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
    d.set_configurable(true);
    d.set_enumerable(true);
    let _ = proto.define_property(scope, k.into(), &d);
    let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
}

/// Install WeakMap-backed `on<ev>` event-handler accessors backed by `state.h[i]`.
pub(super) fn install_wm_event_handlers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    h: &super::finalize::ObjHelpers<'_>,
    proto: Local<'_, v8::Object>,
    wm: Local<'_, v8::Object>,
    events: &[&str],
) {
    for (i, ev) in events.iter().enumerate() {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, wm.into());
        pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
        let slot = raw_alloc_patch_slot(scope, global, pair.into());
        let prop = format!("on{ev}");
        let gf = make_native_fn(
            scope,
            cb_wm_handler_get,
            &format!("get {prop}"),
            0,
            Some(slot),
        );
        let sf = make_native_fn(
            scope,
            cb_wm_handler_set,
            &format!("set {prop}"),
            1,
            Some(slot),
        );
        let fk: Local<v8::Name> = v8::String::new(scope, &prop).unwrap().into();
        super::finalize_window::define_accessor(scope, h, proto, fk, gf, sf, true, true);
    }
}

/// Install `v8::Private`-backed `on<ev>` event-handler accessors backed by
/// `state.h[i]` with zero JS `WeakMap` and zero `alloc_patch_slot`.
pub(super) fn install_priv_event_handlers(
    scope: &mut v8::PinScope<'_, '_>,
    h: &super::finalize::ObjHelpers<'_>,
    proto: Local<'_, v8::Object>,
    priv_name: &str,
    events: &[&str],
) {
    for (i, ev) in events.iter().enumerate() {
        let tag = format!("{priv_name}\0{i}");
        let data: Local<v8::Value> = v8::String::new(scope, &tag).unwrap().into();
        let prop = format!("on{ev}");
        let gf = make_native_fn(
            scope,
            cb_priv_handler_get,
            &format!("get {prop}"),
            0,
            Some(data),
        );
        let sf = make_native_fn(
            scope,
            cb_priv_handler_set,
            &format!("set {prop}"),
            1,
            Some(data),
        );
        let fk: Local<v8::Name> = v8::String::new(scope, &prop).unwrap().into();
        super::finalize_window::define_accessor(scope, h, proto, fk, gf, sf, true, true);
    }
}

/// Call `global.Promise.resolve(val)`.
pub(crate) fn promise_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let p = prop_obj(scope, global, "Promise")?;
    call_method(scope, p, "resolve", &[val])
}

/// Call `global.Promise.reject(err)`.
pub(crate) fn promise_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let p = prop_obj(scope, global, "Promise")?;
    call_method(scope, p, "reject", &[err])
}

/// Call `global.Date.now()` and return milliseconds (0.0 on failure).
pub(crate) fn date_now(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    prop_obj(scope, global, "Date")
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
    let reflect = prop_obj(scope, global, "Reflect")?;
    call_method(scope, reflect, method, call_args)
}

/// Call `Object.create(proto)` in the current context.
pub(crate) fn object_create<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let oc = prop_obj(scope, global, "Object")?;
    let cf = prop_fn(scope, oc, "create")?;
    cf.call(scope, oc.into(), &[proto.into()]).and_then(as_obj)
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
    call_global(scope, global, "__diting_liftSlot", &[obj.into()]).and_then(as_obj)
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
    get_slot(scope, global, slot).and_then(as_arr)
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
    let Some(obj_ctor) = prop_obj(scope, global, "Object") else {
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
    if let Some(hl) = prop_arr(scope, global, "__diting_hide_list") {
        let idx = hl.length();
        hl.set_index(scope, idx, k.into());
    }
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
pub(crate) const PRIV_OWNER_DOC: &[u8] = b"diting#owner_doc";
pub(crate) const PRIV_TOM_STATE: &[u8] = b"diting#tom_state";
pub(crate) const PRIV_EVX: &[u8] = b"diting#evx";

/// Read the hidden `ownerDocument` override stored directly on `node`.
#[inline]
pub(crate) fn owner_doc_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    priv_get_val(scope, node, PRIV_OWNER_DOC)
}

/// Record an `ownerDocument` override directly on `node`, maintaining the
/// foreign-document fast-path state flag in `domcore_node_d2`.
pub(crate) fn owner_doc_set(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Value>,
    doc: Local<'_, v8::Value>,
) {
    priv_set_val(scope, node, PRIV_OWNER_DOC, doc);
    if let Some(doc_obj) = as_obj(doc) {
        let k_doc = istr(scope, b"document");
        let is_main = global
            .get(scope, k_doc.into())
            .is_some_and(|md| !md.is_null_or_undefined() && doc.strict_equals(md));
        if !is_main {
            let has_own = |scope: &mut v8::PinScope<'_, '_>, name: &[u8]| {
                let k = istr(scope, name);
                doc_obj.has_own_property(scope, k.into()) == Some(true)
            };
            let is_sr = super::domcore_node_d2::is_native_shadow_root(scope, global, node);
            let level = if !is_sr
                && (has_own(scope, b"_iframeEl")
                    || has_own(scope, b"_isInertTemplateDoc")
                    || (has_own(scope, b"_root") && !has_own(scope, b"_detachedDoc")))
            {
                super::domcore_node_d2::FOREIGN_DOC_DETACHED
            } else {
                super::domcore_node_d2::FOREIGN_DOC_NATIVE
            };
            super::domcore_node_d2::raise_foreign_doc_state(scope, global, level);
        }
    }
}

/// Read the hidden Event internal state object (`_evx` replacement) on `obj`.
#[inline]
pub(crate) fn evx_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_val_obj(scope, obj, PRIV_EVX)
}

/// Store the hidden Event internal state object (`_evx` replacement) on `obj`.
#[inline]
pub(crate) fn evx_set(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Value>,
    state: Local<'_, v8::Object>,
) {
    priv_set_val(scope, obj, PRIV_EVX, state.into());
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

/// Declare a module's static V8 external-reference callback slice without
/// maintaining hardcoded `[RawCb; N]` array lengths.
macro_rules! ext_refs {
    ($vis:vis $name:ident => $($cb:expr),* $(,)?) => {
        $vis const $name: &[crate::webidl::finalize_window::RawCb] = &[$($cb),*];
    };
    (=> $($cb:expr),* $(,)?) => {
        pub(crate) const EXTERNAL_REFS: &[crate::webidl::finalize_window::RawCb] = &[$($cb),*];
    };
    ($($cb:expr),* $(,)?) => {
        pub(crate) const EXTERNAL_REFS: &[crate::webidl::finalize_window::RawCb] = &[$($cb),*];
    };
}
pub(crate) use ext_refs;

// Shared trivial V8 callbacks (registered once in `dispatch::external_refs`).
ext_refs!(=>
    cb_noop, cb_ret_null, cb_ret_false, cb_ret_true, cb_ret_zero, cb_ret_neg_one,
    cb_ret_empty_str, cb_ret_empty_arr, cb_ret_data, cb_illegal_ctor_named,
    cb_wm_handler_get, cb_wm_handler_set, cb_priv_handler_get, cb_priv_handler_set,
);

webidl_cb!(
    pub(crate) fn cb_noop() {}
);

webidl_cb!(pub(crate) fn cb_ret_null(_scope, mut rv) {
    rv.set_null();
});

webidl_cb!(pub(crate) fn cb_ret_false(_scope, mut rv) {
    rv.set_bool(false);
});

webidl_cb!(pub(crate) fn cb_ret_true(_scope, mut rv) {
    rv.set_bool(true);
});

webidl_cb!(pub(crate) fn cb_ret_zero(_scope, mut rv) {
    rv.set_int32(0);
});

webidl_cb!(pub(crate) fn cb_ret_neg_one(_scope, mut rv) {
    rv.set_int32(-1);
});

webidl_cb!(pub(crate) fn cb_ret_empty_str(scope, mut rv) {
    rv.set(istr(scope, b"").into());
});

webidl_cb!(pub(crate) fn cb_ret_empty_arr(scope, mut rv) {
    rv.set(v8::Array::new(scope, 0).into());
});

webidl_cb!(pub(crate) fn cb_ret_data(_scope, args, mut rv) {
    rv.set(args.data());
});

webidl_cb!(pub(crate) fn cb_illegal_ctor_named(scope, args) {
    let name = args.data().to_rust_string_lossy(scope);
    super::convert::throw_type_error(
        scope,
        &format!("Failed to construct '{name}': Illegal constructor"),
    );
});

webidl_cb!(pub(crate) fn cb_wm_handler_get(scope, args, mut rv) {
    let Some(data) = raw_read_patch_slot(scope, args.data()).and_then(as_arr) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let Some(wm) = idx_obj(scope, data, 0) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let idx = idx_u32(scope, data, 1).unwrap_or(0);
    let Some(st) = wm_get_obj(scope, wm, args.this().into()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let kh = istr(scope, b"h");
    if let Some(val) = st
        .get(scope, kh.into())
        .and_then(as_arr)
        .and_then(|a| a.get_index(scope, idx))
    {
        rv.set(val);
    }
});

webidl_cb!(pub(crate) fn cb_wm_handler_set(scope, args) {
    let Some(data) = raw_read_patch_slot(scope, args.data()).and_then(as_arr) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let Some(wm) = idx_obj(scope, data, 0) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let idx = idx_u32(scope, data, 1).unwrap_or(0);
    let Some(st) = wm_get_obj(scope, wm, args.this().into()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let kh = istr(scope, b"h");
    if let Some(arr) = st.get(scope, kh.into()).and_then(as_arr) {
        let v = args.get(0);
        let next: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        arr.set_index(scope, idx, next);
    }
});

fn parse_priv_handler_tag(
    scope: &mut v8::PinScope<'_, '_>,
    data: Local<'_, v8::Value>,
) -> Option<(String, u32)> {
    let s = data.to_rust_string_lossy(scope);
    let (k, idx_s) = s.split_once('\0')?;
    let idx = idx_s.parse::<u32>().ok()?;
    Some((k.to_string(), idx))
}

webidl_cb!(pub(crate) fn cb_priv_handler_get(scope, args, mut rv) {
    let Some((k, idx)) = parse_priv_handler_tag(scope, args.data()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let Some(st) = priv_get_obj(scope, args.this(), k.as_bytes()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let kh = istr(scope, b"h");
    if let Some(val) = st
        .get(scope, kh.into())
        .and_then(as_arr)
        .and_then(|a| a.get_index(scope, idx))
    {
        rv.set(val);
    }
});

webidl_cb!(pub(crate) fn cb_priv_handler_set(scope, args) {
    let Some((k, idx)) = parse_priv_handler_tag(scope, args.data()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let Some(st) = priv_get_obj(scope, args.this(), k.as_bytes()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let kh = istr(scope, b"h");
    if let Some(arr) = st.get(scope, kh.into()).and_then(as_arr) {
        let v = args.get(0);
        let next: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        arr.set_index(scope, idx, next);
    }
});
