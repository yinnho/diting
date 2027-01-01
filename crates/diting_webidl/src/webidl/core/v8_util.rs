//! Shared low-level V8 callback/property/promise/slot helpers for WebIDL
//! binding modules (single source of truth; eliminates verbatim copies across
//! `webidl/*.rs`).

use v8::{self, Local};

use crate::webidl::dom::dom_wrap_sel::mk_fn as mk_val_fn;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, alloc_patch_slot as raw_alloc_patch_slot, make_native_fn,
    read_patch_slot as raw_read_patch_slot,
};

/// Declare a V8 native function callback (`unsafe extern "C" fn`) without repeating
/// the `FunctionCallbackInfo` / `FunctionCallbackArguments` / `callback_scope!` /
/// `ReturnValue` / `global` preamble.
macro_rules! webidl_cb {
    (@entry $(#[$meta:meta])* $vis:vis fn $name:ident($info:ident) { $($body:tt)* }) => {
        $(#[$meta])*
        // SAFETY: Registered with V8 as a `FunctionCallback`; V8 guarantees
        // `info` is a valid, non-null `FunctionCallbackInfo` pointer for this call.
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            fn __inner(info: *const ::v8::FunctionCallbackInfo) {
                // SAFETY: V8 invokes native `FunctionCallback` entries with a valid,
                // non-null `FunctionCallbackInfo` for the duration of the call.
                let $info = unsafe { &*info };
                $($body)*
            }
            ::diting_runtime::op_reg::guard_ffi_fn(info, __inner);
        }
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident() { $($body:tt)* }) => {
        $(#[$meta])*
        // SAFETY: Registered with V8 as a `FunctionCallback`; `_info` is never dereferenced.
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            fn __inner(_info: *const ::v8::FunctionCallbackInfo) {
                $($body)*
            }
            ::diting_runtime::op_reg::guard_ffi_fn(info, __inner);
        }
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident) { $($body:tt)* }) => {
        $crate::webidl::core::v8_util::webidl_cb!(@entry $(#[$meta])* $vis fn $name(info) {
            // SAFETY: `info` is the active V8 `FunctionCallbackInfo` on this isolate thread.
            ::v8::callback_scope!(unsafe __cb_scope, info);
            // Coerce `PinnedRef<CallbackScope>` -> `&mut v8::PinScope` (`HandleScope`)
            // so nested `v8::ContextScope::new($scope, ctx)` clears cached context
            // (working around `rusty_v8 158.1.0` `CallbackScope::clear_cached_context` no-op).
            #[allow(unused_variables)]
            let $scope: &mut ::v8::PinScope<'_, '_> = &mut *__cb_scope;
            $($body)*
        });
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, mut $rv:ident) { $($body:tt)* }) => {
        $crate::webidl::core::v8_util::webidl_cb!(@entry $(#[$meta])* $vis fn $name(info) {
            let mut $rv = ::v8::ReturnValue::<::v8::Value>::from_function_callback_info(info);
            // SAFETY: `info` is the active V8 `FunctionCallbackInfo` on this isolate thread.
            ::v8::callback_scope!(unsafe __cb_scope, info);
            #[allow(unused_variables)]
            let $scope: &mut ::v8::PinScope<'_, '_> = &mut *__cb_scope;
            $($body)*
        });
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $args:ident) { $($body:tt)* }) => {
        $crate::webidl::core::v8_util::webidl_cb!(@entry $(#[$meta])* $vis fn $name(info) {
            let parts = info.get_parts();
            let $args =
                ::v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
            // SAFETY: `info` is the active V8 `FunctionCallbackInfo` on this isolate thread.
            ::v8::callback_scope!(unsafe __cb_scope, info);
            #[allow(unused_variables)]
            let $scope: &mut ::v8::PinScope<'_, '_> = &mut *__cb_scope;
            $($body)*
        });
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $args:ident, mut $rv:ident) { $($body:tt)* }) => {
        $crate::webidl::core::v8_util::webidl_cb!(@entry $(#[$meta])* $vis fn $name(info) {
            let parts = info.get_parts();
            let $args =
                ::v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
            let mut $rv = ::v8::ReturnValue::<::v8::Value>::from_function_callback_info(info);
            // SAFETY: `info` is the active V8 `FunctionCallbackInfo` on this isolate thread.
            ::v8::callback_scope!(unsafe __cb_scope, info);
            #[allow(unused_variables)]
            let $scope: &mut ::v8::PinScope<'_, '_> = &mut *__cb_scope;
            $($body)*
        });
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $global:ident, _) { $($body:tt)* }) => {
        $crate::webidl::core::v8_util::webidl_cb!(@entry $(#[$meta])* $vis fn $name(info) {
            // SAFETY: `info` is the active V8 `FunctionCallbackInfo` on this isolate thread.
            ::v8::callback_scope!(unsafe __cb_scope, info);
            let $scope: &mut ::v8::PinScope<'_, '_> = &mut *__cb_scope;
            let $global = $scope.get_current_context().global($scope);
            $($body)*
        });
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $global:ident, _, mut $rv:ident) { $($body:tt)* }) => {
        $crate::webidl::core::v8_util::webidl_cb!(@entry $(#[$meta])* $vis fn $name(info) {
            let mut $rv = ::v8::ReturnValue::<::v8::Value>::from_function_callback_info(info);
            // SAFETY: `info` is the active V8 `FunctionCallbackInfo` on this isolate thread.
            ::v8::callback_scope!(unsafe __cb_scope, info);
            let $scope: &mut ::v8::PinScope<'_, '_> = &mut *__cb_scope;
            let $global = $scope.get_current_context().global($scope);
            $($body)*
        });
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $global:ident, $args:ident) { $($body:tt)* }) => {
        $crate::webidl::core::v8_util::webidl_cb!(@entry $(#[$meta])* $vis fn $name(info) {
            let parts = info.get_parts();
            let $args =
                ::v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
            // SAFETY: `info` is the active V8 `FunctionCallbackInfo` on this isolate thread.
            ::v8::callback_scope!(unsafe __cb_scope, info);
            let $scope: &mut ::v8::PinScope<'_, '_> = &mut *__cb_scope;
            let $global = $scope.get_current_context().global($scope);
            $($body)*
        });
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($scope:ident, $global:ident, $args:ident, mut $rv:ident) { $($body:tt)* }) => {
        $crate::webidl::core::v8_util::webidl_cb!(@entry $(#[$meta])* $vis fn $name(info) {
            let parts = info.get_parts();
            let $args =
                ::v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
            let mut $rv = ::v8::ReturnValue::<::v8::Value>::from_function_callback_info(info);
            // SAFETY: `info` is the active V8 `FunctionCallbackInfo` on this isolate thread.
            ::v8::callback_scope!(unsafe __cb_scope, info);
            let $scope: &mut ::v8::PinScope<'_, '_> = &mut *__cb_scope;
            let $global = $scope.get_current_context().global($scope);
            $($body)*
        });
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($($params:tt)+) -> Option<()> { $($body:tt)* }) => {
        $crate::webidl::core::v8_util::webidl_cb!(
            $(#[$meta])*
            $vis fn $name($($params)+) {
                let _ = (|| -> ::core::option::Option<()> {
                    $($body)*
                    #[allow(unreachable_code)]
                    ::core::option::Option::Some(())
                })();
            }
        );
    };
}
pub(crate) use webidl_cb;

/// Zero-`CallbackScope`, zero-`OWNER`-TLS V8 native callback entry:
/// runs `$fast` inside `guard_v8_boundary` with `&v8::Isolate` (no `HandleScope`
/// allocation or TLS touch) and only falls back via `guard_ffi_fn` to a `#[cold]`
/// `v8::callback_scope!` `$slow` path when `$fast` returns `false`.
macro_rules! webidl_fast_cb {
    ($(#[$meta:meta])* $vis:vis fn $name:ident(
        fast($iso:ident, $fargs:ident, mut $frv:ident) { $($fast:tt)* }
        slow($scope:ident, $sargs:ident, mut $srv:ident) { $($slow:tt)* }
    )) => {
        $crate::webidl::core::v8_util::webidl_fast_cb!(
            $(#[$meta])* $vis fn $name(
                fast(_info, $iso, $fargs, mut $frv) { $($fast)* }
                slow($scope, $sargs, mut $srv) { $($slow)* }
            )
        );
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident(
        fast($iso:ident, $fargs:ident) { $($fast:tt)* }
        slow($scope:ident, $sargs:ident) { $($slow:tt)* }
    )) => {
        $(#[$meta])*
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            #[cold]
            #[inline(never)]
            fn __slow(info: *const ::v8::FunctionCallbackInfo) {
                let info = unsafe { &*info };
                let parts = info.get_parts();
                let $sargs = ::v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
                ::v8::callback_scope!(unsafe __cb_scope, info);
                #[allow(unused_variables)]
                let $scope: &mut ::v8::PinScope<'_, '_> = &mut *__cb_scope;
                $($slow)*
            }
            let handled = ::diting_runtime::op_reg::guard_v8_boundary(true, || {
                let info_ref = unsafe { &*info };
                let parts = info_ref.get_parts();
                let $fargs = ::v8::FunctionCallbackArguments::from_function_callback_info_parts(info_ref, &parts);
                let $iso = unsafe { ::v8::Isolate::ref_from_raw_isolate_ptr_unchecked(&parts.isolate) };
                $($fast)*
            });
            if !handled { ::diting_runtime::op_reg::guard_ffi_fn(info, __slow); }
        }
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident(
        fast($finfo:ident, $iso:ident, $fargs:ident, mut $frv:ident) { $($fast:tt)* }
        slow($scope:ident, $sargs:ident, mut $srv:ident) { $($slow:tt)* }
    )) => {
        $(#[$meta])*
        $vis unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            #[cold]
            #[inline(never)]
            fn __slow(info: *const ::v8::FunctionCallbackInfo) {
                let info = unsafe { &*info };
                let parts = info.get_parts();
                let $sargs = ::v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
                #[allow(unused_mut)]
                let mut $srv = ::v8::ReturnValue::<::v8::Value>::from_function_callback_info(info);
                ::v8::callback_scope!(unsafe __cb_scope, info);
                #[allow(unused_variables)]
                let $scope: &mut ::v8::PinScope<'_, '_> = &mut *__cb_scope;
                $($slow)*
            }
            let handled = ::diting_runtime::op_reg::guard_v8_boundary(true, || {
                let $finfo = unsafe { &*info };
                let parts = $finfo.get_parts();
                let $fargs = ::v8::FunctionCallbackArguments::from_function_callback_info_parts($finfo, &parts);
                let mut $frv = ::v8::ReturnValue::<::v8::Value>::from_function_callback_info($finfo);
                let $iso = unsafe { ::v8::Isolate::ref_from_raw_isolate_ptr_unchecked(&parts.isolate) };
                $($fast)*
            });
            if !handled { ::diting_runtime::op_reg::guard_ffi_fn(info, __slow); }
        }
    };
}
pub(crate) use webidl_fast_cb;

/// Create an internalized one-byte ASCII V8 string, hitting the per-Isolate
/// `PrivKeyMap::hot_istr` slot cache for the 96 hottest property names (zero
/// `StringHasher::HashSequentialString` / `StringTable::TryLookupKey`).
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn istr<'s>(scope: &v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    if bytes.is_empty() {
        return v8::String::empty(scope);
    }
    match priv_slot::hot_istr_slot(bytes) {
        Some(slot) => priv_slot::istr_hot_slot(scope, bytes, slot),
        None => {
            v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
        }
    }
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

#[inline]
fn idx_name<'s>(scope: &mut v8::PinScope<'s, '_>, mut idx: u32) -> Local<'s, v8::Name> {
    let mut buf = [0u8; 10];
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (idx % 10) as u8;
        idx /= 10;
        if idx == 0 {
            break;
        }
    }
    v8::String::new_from_one_byte(scope, &buf[pos..], v8::NewStringType::Normal)
        .unwrap_or_else(|| v8::String::empty(scope))
        .into()
}

/// Read an own element at `idx` from an internal `v8::Array` without walking
/// `Array.prototype` when a slot is a hole.
#[inline]
pub(crate) fn own_index<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Value>> {
    let key = idx_name(scope, idx);
    if !arr.has_own_property(scope, key).unwrap_or(false) {
        return None;
    }
    arr.get_index(scope, idx)
}

/// Shift element 0 out of an internal `v8::Array` without invoking
/// `Array.prototype.shift` or touching inherited prototype slots/setters.
pub(crate) fn arr_shift_own<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    let len = arr.length();
    if len == 0 {
        return None;
    }
    let first = own_index(scope, arr, 0);
    for i in 1..len {
        let dst_key = idx_name(scope, i - 1);
        if let Some(v) = own_index(scope, arr, i) {
            let _ = arr.create_data_property(scope, dst_key, v);
        } else {
            let _ = arr.delete_index(scope, i - 1);
        }
    }
    let _ = arr.delete_index(scope, len - 1);
    let len_key = istr(scope, b"length");
    let new_len = v8::Integer::new_from_unsigned(scope, len - 1);
    let _ = arr.set(scope, len_key.into(), new_len.into());
    first
}

/// Remove a single element at `idx` from an internal `v8::Array` without
/// invoking `Array.prototype.splice` or touching inherited prototype slots.
pub(crate) fn arr_splice_remove_one(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<'_, v8::Array>,
    idx: u32,
) {
    let len = arr.length();
    if idx >= len {
        return;
    }
    for i in (idx + 1)..len {
        let dst_key = idx_name(scope, i - 1);
        if let Some(v) = own_index(scope, arr, i) {
            let _ = arr.create_data_property(scope, dst_key, v);
        } else {
            let _ = arr.delete_index(scope, i - 1);
        }
    }
    let _ = arr.delete_index(scope, len - 1);
    let len_key = istr(scope, b"length");
    let new_len = v8::Integer::new_from_unsigned(scope, len - 1);
    let _ = arr.set(scope, len_key.into(), new_len.into());
}

/// Non-scriptable `v8::Private` slot holding the internal ops namespace.
pub const PRIV_OPS: &[u8] = b"diting#g:ops";

/// Read the engine-internal ops namespace stored in `v8::Private` (`diting#g:ops`)
/// on `global` (or its owning top global for child iframe contexts), falling back
/// to a test-installed `global._OPS` only when no private slot is present.
#[inline]
pub fn ops_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_obj(scope, global, PRIV_OPS)
        .or_else(|| {
            crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                .and_then(|tg| priv_get_obj(scope, tg, PRIV_OPS))
        })
        .or_else(|| {
            let k = istr(scope, b"_OPS");
            global.get(scope, k.into()).and_then(as_obj)
        })
}

/// Create a bare ECMAScript-only child `v8::Context` backed by
/// `BARE_CONTEXT_SNAPSHOT_INDEX` (falling back to an empty `v8::Context::new`
/// on non-snapshot isolates), inheriting `main_ctx`'s `RealmSlots`, security
/// token, microtask queue, and routing `eval`/`new Function` through V8's
/// codegen-from-strings callback (CSP / Trusted Types gate).
pub(crate) fn new_bare_child_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    main_ctx: Local<'_, v8::Context>,
) -> Local<'s, v8::Context> {
    let tok = main_ctx.get_security_token(scope);
    let mq = main_ctx
        .get_microtask_queue()
        .map(|q| (q as *const v8::MicrotaskQueue).cast_mut());
    let child_ctx = v8::Context::from_snapshot(
        scope,
        diting_runtime::vm::BARE_CONTEXT_SNAPSHOT_INDEX,
        v8::ContextOptions {
            microtask_queue: mq,
            ..Default::default()
        },
    )
    .unwrap_or_else(|| {
        let global_tmpl = v8::ObjectTemplate::new(scope);
        v8::Context::new(
            scope,
            v8::ContextOptions {
                global_template: Some(global_tmpl),
                microtask_queue: mq,
                ..Default::default()
            },
        )
    });
    diting_runtime::vm::inherit_realm_slots(main_ctx, child_ctx);
    child_ctx.set_security_token(tok);
    child_ctx.set_allow_generation_from_strings(false);
    child_ctx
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

#[cfg_attr(not(debug_assertions), inline(always))]
fn prop_key_fast<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::String> {
    if name.len() <= 32 && name.is_ascii() {
        istr(scope, name.as_bytes())
    } else {
        v8_str(scope, name)
    }
}

#[cfg_attr(not(debug_assertions), inline(always))]
fn get_prop_cached<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    if name.starts_with('_') {
        if name == "_OPS" {
            return ops_obj(scope, obj).map(Into::into);
        }
        if let Some(pk) = internal_priv_key(name) {
            return priv_get(scope, obj, pk);
        }
        if name == "_url" && priv_has(scope, obj, b"diting#iframeUrl") {
            return priv_get(scope, obj, b"diting#iframeUrl");
        }
    }
    let k = prop_key_fast(scope, name);
    obj.get(scope, k.into())
}

#[cfg_attr(not(debug_assertions), inline(always))]
fn set_prop_cached(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    if name.starts_with('_') {
        if let Some(pk) = internal_priv_key(name) {
            priv_set(scope, obj, pk, val);
            return;
        }
        if name == "_url" && priv_has(scope, obj, b"diting#iframeUrl") {
            priv_set(scope, obj, b"diting#iframeUrl", val);
            return;
        }
    }
    let k = prop_key_fast(scope, name);
    let _ = obj.set(scope, k.into(), val);
}

macro_rules! def_prop_cast {
    ($($(#[$m:meta])* $name:ident -> $ty:ty, $cast:ident;)+) => {
        $(
            $(#[$m])*
            #[cfg_attr(not(debug_assertions), inline(always))]
            pub(crate) fn $name<'s>(
                scope: &mut v8::PinScope<'s, '_>,
                obj: Local<'_, v8::Object>,
                name: &str,
            ) -> Option<Local<'s, $ty>> {
                get_prop_cached(scope, obj, name).and_then($cast)
            }
        )+
    };
}
def_prop_cast! {
    /// Read property `name` on `obj` as a `v8::Object`.
    prop_obj -> v8::Object, as_obj;
    /// Read property `name` on `obj` as a `v8::Function`.
    prop_fn -> v8::Function, as_fn;
    /// Read property `name` on `obj` as a `v8::Array`.
    prop_arr -> v8::Array, as_arr;
    /// Read property `name` on `obj` as a `v8::Map`.
    prop_map -> v8::Map, as_map;
    /// Read property `name` on `obj` as a `v8::Set`.
    prop_set -> v8::Set, as_set;
}

/// Read property `name` on `obj` as a Rust `String`, returning `None` if not a JS string.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn prop_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    get_prop_cached(scope, obj, name)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

/// Read property `name` on `obj` and coerce via `to_rust_string_lossy`.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn prop_str_lossy(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    get_prop_cached(scope, obj, name).map(|v| v.to_rust_string_lossy(scope))
}

/// Read property `name` on `obj`, run JS `ToString`, and return a Rust `String`.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn prop_to_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    get_prop_cached(scope, obj, name)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
}

macro_rules! def_prop_num {
    ($($(#[$m:meta])* $name:ident -> $ty:ty, $meth:ident;)+) => {
        $(
            $(#[$m])*
            #[cfg_attr(not(debug_assertions), inline(always))]
            pub(crate) fn $name(
                scope: &mut v8::PinScope<'_, '_>,
                obj: Local<'_, v8::Object>,
                name: &str,
            ) -> Option<$ty> {
                get_prop_cached(scope, obj, name).and_then(|v| v.$meth(scope))
            }
        )+
    };
}
def_prop_num! {
    /// Read property `name` on `obj` as `f64` via `number_value`.
    prop_f64 -> f64, number_value;
    /// Read property `name` on `obj` as `i32` via `int32_value`.
    prop_i32 -> i32, int32_value;
    /// Read property `name` on `obj` as `u32` via `uint32_value`.
    prop_u32 -> u32, uint32_value;
}

/// Read property `name` on `obj` as a JS boolean (`false` if missing/thrown).
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn prop_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    get_prop_cached(scope, obj, name).is_some_and(|v| v.boolean_value(scope))
}

/// Unwrap an op reply that is natively a `v8::Object` (zero-JSON path),
/// falling back to `v8::json::parse` when a JS test mocks `_OPS.op_fetch_url`
/// with a JSON string.
#[inline]
pub(crate) fn as_obj_or_parse_json<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let Ok(obj) = Local::<v8::Object>::try_from(val) {
        return Some(Local::new(scope, obj));
    }
    let s = Local::<v8::String>::try_from(val).ok()?;
    v8::tc_scope!(let tc, scope);
    let parsed = v8::json::parse(tc, s);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    parsed.and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

#[path = "priv_slot.rs"]
mod priv_slot;
pub(crate) use priv_slot::*;

macro_rules! def_idx_cast {
    ($($(#[$m:meta])* $name:ident -> $ty:ty, $cast:ident;)+) => {
        $(
            $(#[$m])*
            #[inline]
            pub(crate) fn $name<'s, 'a>(
                scope: &mut v8::PinScope<'s, '_>,
                arr: impl Into<Local<'a, v8::Object>>,
                idx: u32,
            ) -> Option<Local<'s, $ty>> {
                arr.into().get_index(scope, idx).and_then($cast)
            }
        )+
    };
}
def_idx_cast! {
    /// Read element `idx` from an array/object as a `v8::Object`.
    idx_obj -> v8::Object, as_obj;
    /// Read element `idx` from an array/object as a `v8::Function`.
    idx_fn -> v8::Function, as_fn;
    /// Read element `idx` from an array/object as a `v8::Array`.
    idx_arr -> v8::Array, as_arr;
    /// Read element `idx` from an array/object as a `v8::Map`.
    idx_map -> v8::Map, as_map;
    /// Read element `idx` from an array/object as a `v8::Set`.
    idx_set -> v8::Set, as_set;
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

macro_rules! def_idx_num {
    ($($(#[$m:meta])* $name:ident -> $ty:ty, $meth:ident;)+) => {
        $(
            $(#[$m])*
            #[inline]
            pub(crate) fn $name<'a>(
                scope: &mut v8::PinScope<'_, '_>,
                arr: impl Into<Local<'a, v8::Object>>,
                idx: u32,
            ) -> Option<$ty> {
                arr.into().get_index(scope, idx).and_then(|v| v.$meth(scope))
            }
        )+
    };
}
def_idx_num! {
    /// Read element `idx` from an array/object as `i32`.
    idx_i32 -> i32, int32_value;
    /// Read element `idx` from an array/object as `u32`.
    idx_u32 -> u32, uint32_value;
    /// Read element `idx` from an array/object as `f64`.
    idx_f64 -> f64, number_value;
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

macro_rules! def_set_prop_prim {
    ($($(#[$m:meta])* $name:ident ($val:ident : $ty:ty) => $make:expr;)+) => {
        $(
            $(#[$m])*
            #[cfg_attr(not(debug_assertions), inline(always))]
            pub(crate) fn $name(
                scope: &mut v8::PinScope<'_, '_>,
                obj: Local<'_, v8::Object>,
                name: &str,
                $val: $ty,
            ) {
                let v: Local<v8::Value> = ($make)(scope, $val).into();
                set_prop_cached(scope, obj, name, v);
            }
        )+
    };
}
def_set_prop_prim! {
    /// Set string property `name` on `obj`.
    set_prop_str(val: &str) => v8_str;
    /// Set boolean property `name` on `obj`.
    set_prop_bool(val: bool) => v8::Boolean::new;
    /// Set `i32` property `name` on `obj`.
    set_prop_i32(val: i32) => v8::Integer::new;
    /// Set `f64` property `name` on `obj`.
    set_prop_f64(val: f64) => v8::Number::new;
}

/// Read an object stored at index `idx` in a V8 callback context `Array`.
pub(crate) fn ctx_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    idx_obj(scope, ctx, idx)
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

/// Mark a JS value as native via `v8::Private` (zero JS call overhead).
pub(crate) fn mark_native_val(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    super::bootstrap::mark_native_direct(scope, val, None);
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

/// Install `v8::Private`-backed `on<ev>` event-handler accessors backed by
/// `state.h[i]` with zero JS `WeakMap` and zero `alloc_patch_slot`.
pub(crate) fn install_priv_event_handlers(
    scope: &mut v8::PinScope<'_, '_>,
    h: &crate::webidl::finalize::finalize_core::ObjHelpers<'_>,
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
        crate::webidl::finalize::finalize_window::define_accessor(
            scope, h, proto, fk, gf, sf, true, true,
        );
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

/// Return (or lazily create) the `v8::Private` lifted-accessor backing object on `obj`.
pub(crate) fn lift_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    Some(super::runtime_shims::ensure_lift_slot(scope, obj))
}

/// Return (or lazily create) the `v8::Private` lifted-accessor backing object on a JS value.
pub(crate) fn lift_slot_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let obj = Local::<v8::Object>::try_from(val).ok()?;
    Some(super::runtime_shims::ensure_lift_slot(scope, obj))
}

/// Fetch or create a V8 `Private::for_api` key by name (routed through the
/// per-Isolate `PrivKeyMap` cache for ASCII keys).
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    if name.is_ascii() {
        priv_key_bytes(scope, name.as_bytes())
    } else {
        let s = v8::String::new(scope, name).unwrap();
        v8::Private::for_api(scope, Some(s))
    }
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
    if let Some(hl) = priv_get_arr(scope, global, b"diting#g:hide_list") {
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
    let copy_len = ab.byte_length().min(data.len());
    if copy_len > 0 {
        let bs = ab.get_backing_store();
        for (slot, &b) in bs.iter().zip(data[..copy_len].iter()) {
            slot.set(b);
        }
    }
    v8::Uint8Array::new(scope, ab, 0, copy_len).unwrap_or_else(|| {
        let empty = v8::ArrayBuffer::new(scope, 0);
        v8::Uint8Array::new(scope, empty, 0, 0).expect("empty Uint8Array allocation")
    })
}

pub(crate) const PRIV_FETCH_SKIP_DOC_CSP: &str = "diting:fetch_skip_doc_csp";
pub(crate) const PRIV_FETCH_SW_HOP: &str = "diting:fetch_sw_hop";
pub(crate) const PRIV_FETCH_RESOURCE_TYPE: &str = "diting:fetch_resource_type";
pub(crate) const PRIV_FETCH_DESTINATION: &str = "diting:fetch_destination";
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
    if let Some(node_obj) = as_obj(node) {
        let k_od: Local<v8::Name> = istr(scope, b"_ownerDoc").into();
        if node_obj.has_own_property(scope, k_od) == Some(true) {
            let _ = node_obj.set(scope, k_od.into(), doc);
        }
    }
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
            let is_detached_foreign = priv_has(scope, doc_obj, b"diting#iframeEl")
                || has_own(scope, b"_isInertTemplateDoc")
                || (has_own(scope, b"_root") && !has_own(scope, b"_detachedDoc"));
            let is_sr =
                crate::webidl::dom::domcore_node::is_native_shadow_root(scope, global, node);
            // ShadowRoots inside detached HTML iframes / HTML `<template>` docs are
            // not connected to the main `DomTree` and preserve HTML tag casing, so
            // keep `FOREIGN_DOC_DETACHED` (1) instead of permanently poisoning the
            // realm's `.tagName`/`.nodeName` fast paths to `FOREIGN_DOC_NATIVE` (2).
            let sr_blocks_fast = is_sr && {
                let doc_is_html = priv_get_bool(scope, doc_obj, b"diting#iframeIsHtml")
                    || (has_own(scope, b"_isInertTemplateDoc")
                        && crate::webidl::dom::live_collections::is_html_document(scope, doc_obj));
                let connected_to_main = as_obj(node)
                    .and_then(|o| crate::dom_wrapper::dom_node_nid(scope, o))
                    .filter(|&n| n >= 0)
                    .is_some_and(|n| {
                        crate::dom_direct::with_dom_tree_ref(scope, |h| h.is_connected(n))
                            .unwrap_or(true)
                    });
                !doc_is_html || connected_to_main
            };
            let level = if is_detached_foreign && !sr_blocks_fast {
                crate::webidl::dom::domcore_node::FOREIGN_DOC_DETACHED
            } else {
                crate::webidl::dom::domcore_node::FOREIGN_DOC_NATIVE
            };
            crate::webidl::dom::domcore_node::raise_foreign_doc_state(scope, global, level);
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
        PRIV_FETCH_DESTINATION,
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
        $vis const $name: &[crate::webidl::finalize::finalize_window::RawCb] = &[$($cb),*];
    };
    (=> $($cb:expr),* $(,)?) => {
        pub(crate) const EXTERNAL_REFS: &[crate::webidl::finalize::finalize_window::RawCb] = &[$($cb),*];
    };
    ($($cb:expr),* $(,)?) => {
        pub(crate) const EXTERNAL_REFS: &[crate::webidl::finalize::finalize_window::RawCb] = &[$($cb),*];
    };
}
pub(crate) use ext_refs;

// Shared trivial V8 callbacks (registered once in `dispatch::external_refs`).
ext_refs!(=>
    cb_noop, cb_ret_null, cb_ret_false, cb_ret_true, cb_ret_zero, cb_ret_neg_one,
    cb_ret_empty_str, cb_ret_empty_arr, cb_ret_data, cb_illegal_ctor_named,
    cb_priv_handler_get, cb_priv_handler_set,
);

macro_rules! trivial_ret_cb {
    ($name:ident, |$args:ident, $rv:ident| $body:expr) => {
        pub(crate) unsafe extern "C" fn $name(info: *const ::v8::FunctionCallbackInfo) {
            ::diting_runtime::op_reg::guard_v8_boundary((), || {
                let info_ref = unsafe { &*info };
                let parts = info_ref.get_parts();
                #[allow(unused_variables)]
                let $args = ::v8::FunctionCallbackArguments::from_function_callback_info_parts(
                    info_ref, &parts,
                );
                let mut $rv =
                    ::v8::ReturnValue::<::v8::Value>::from_function_callback_info(info_ref);
                $body
            });
        }
    };
}

pub(crate) unsafe extern "C" fn cb_noop(_info: *const ::v8::FunctionCallbackInfo) {}
trivial_ret_cb!(cb_ret_null, |_args, rv| rv.set_null());
trivial_ret_cb!(cb_ret_false, |_args, rv| rv.set_bool(false));
trivial_ret_cb!(cb_ret_true, |_args, rv| rv.set_bool(true));
trivial_ret_cb!(cb_ret_zero, |_args, rv| rv.set_int32(0));
trivial_ret_cb!(cb_ret_neg_one, |_args, rv| rv.set_int32(-1));
trivial_ret_cb!(cb_ret_data, |args, rv| rv.set(args.data()));

webidl_cb!(pub(crate) fn cb_ret_empty_str(scope, mut rv) {
    rv.set(istr(scope, b"").into());
});

webidl_cb!(pub(crate) fn cb_ret_empty_arr(scope, mut rv) {
    rv.set(v8::Array::new(scope, 0).into());
});

webidl_cb!(pub(crate) fn cb_illegal_ctor_named(scope, args) {
    let name = args.data().to_rust_string_lossy(scope);
    super::convert::throw_type_error(
        scope,
        &format!("Failed to construct '{name}': Illegal constructor"),
    );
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

/// Slice `s` by UTF-16 code-unit offsets `[start, end)` (clamped to `s`'s
/// UTF-16 length; `end = None` slices to the end).
pub(crate) fn slice_utf16(s: &str, start: usize, end: Option<usize>) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    let a = start.min(units.len());
    let b = end.map_or(units.len(), |e| e.min(units.len()));
    if a >= b {
        String::new()
    } else {
        String::from_utf16_lossy(&units[a..b])
    }
}

/// Reset a `v8::TryCatch` scope only when it caught an ordinary JS exception,
/// never swallowing V8 Watchdog / `terminate_execution` termination.
pub(crate) use diting_runtime::tc_reset_safe;
