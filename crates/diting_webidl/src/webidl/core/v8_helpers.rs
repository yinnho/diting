//! Concise V8 property/method/accessor installation helpers shared across all
//! WebIDL domain modules (`G1` slimming — single source of truth).

use v8::{self, Local, Name, PropertyAttribute, ReturnValue};

use super::v8_util::{istr, priv_set};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::v8_str;
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};
use crate::webidl::window::tail_dom_canvas::define_accessor;

/// Define an own property with a 1-byte internalized ASCII key and explicit attributes.
#[inline]
pub(crate) fn def_own<'o>(
    scope: &mut v8::PinScope<'_, '_>,
    obj: impl Into<Local<'o, v8::Object>>,
    key: &[u8],
    val: Local<'_, v8::Value>,
    attr: PropertyAttribute,
) {
    let k = istr(scope, key);
    let _ = obj.into().define_own_property(scope, k.into(), val, attr);
}

/// Define a non-enumerable own property (`DONT_ENUM`) with a 1-byte internalized ASCII key.
#[inline]
pub(crate) fn def_own_ne<'o>(
    scope: &mut v8::PinScope<'_, '_>,
    obj: impl Into<Local<'o, v8::Object>>,
    key: &[u8],
    val: Local<'_, v8::Value>,
) {
    def_own(scope, obj, key, val, PropertyAttribute::DONT_ENUM);
}

/// Install a native function as a non-enumerable own property on `obj`.
#[inline]
pub(crate) fn def_fn_ne<'o>(
    scope: &mut v8::PinScope<'_, '_>,
    obj: impl Into<Local<'o, v8::Object>>,
    name: &str,
    len: i32,
    cb: RawCb,
) {
    if let Some(f) = make_native_fn(scope, cb, name, len, None) {
        def_own_ne(scope, obj, name.as_bytes(), f.into());
    }
}

/// Install a native function as a hidden global value (`install_hidden_val`).
#[inline]
pub(crate) fn def_hidden_fn(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    len: i32,
    cb: RawCb,
) {
    if let Some(f) = make_native_fn(scope, cb, name, len, None) {
        install_hidden_val(scope, global, name, f.into());
    }
}

/// Install a read-only getter accessor (`enumerable: true, configurable: true`) on `obj`.
#[inline]
pub(crate) fn def_getter(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    name: &str,
    cb: RawCb,
) {
    if let Some(g) = make_native_fn(scope, cb, &format!("get {name}"), 0, None) {
        let k: Local<Name> = istr(scope, name.as_bytes()).into();
        define_accessor(scope, obj, k, Some(g), None);
    }
}

/// Set property by 1-byte internalized ASCII key.
#[inline]
pub(crate) fn set_istr<'o>(
    scope: &mut v8::PinScope<'_, '_>,
    obj: impl Into<Local<'o, v8::Object>>,
    key: &[u8],
    val: Local<'_, v8::Value>,
) {
    let k = istr(scope, key);
    let _ = obj.into().set(scope, k.into(), val);
}

/// Set `ReturnValue` when `opt` is `Some`.
#[inline]
pub(crate) fn rv_opt<'v, T: Into<Local<'v, v8::Value>>>(
    rv: &mut ReturnValue<'_, v8::Value>,
    opt: Option<T>,
) {
    if let Some(v) = opt {
        rv.set(v.into());
    }
}

/// Set `ReturnValue` to a newly allocated V8 string.
#[inline]
pub(crate) fn rv_str(
    rv: &mut ReturnValue<'_, v8::Value>,
    scope: &mut v8::PinScope<'_, '_>,
    s: &str,
) {
    let vs = v8_str(scope, s);
    rv.set(vs.into());
}

/// Install a native function directly into a hidden `v8::Private` slot on `target`.
#[inline]
pub(crate) fn priv_set_fn(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    priv_key: &[u8],
    name: &str,
    len: i32,
    cb: RawCb,
) {
    if let Some(f) = make_native_fn(scope, cb, name, len, None) {
        priv_set(scope, target, priv_key, f.into());
    }
}

/// Exact ECMAScript `Math.round(x)` (half-towards-+Infinity, finite-safe).
#[inline]
pub(crate) fn js_round(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        return 0.0;
    }
    if !x.is_finite() {
        return x;
    }
    let f = x.floor();
    let r = if x - f >= 0.5 { f + 1.0 } else { f };
    if r == 0.0 {
        0.0
    } else {
        r
    }
}
