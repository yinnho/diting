//! Declarative WebIDL interface binding helpers & macros (`Wave 9A`).
//!
//! Replaces hand-rolled `v8::PropertyDescriptor` + `make_native_fn` +
//! `Object.defineProperty` boilerplate across native WebIDL modules with a
//! single declarative descriptor table and zero-overhead installer.

use v8::{Local, Name, PropertyAttribute, PropertyDescriptor};

use super::v8_util::istr;
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};

/// Declarative method entry for a WebIDL interface prototype or constructor.
#[derive(Clone, Copy)]
pub(crate) struct MethodSpec {
    pub(crate) name: &'static str,
    pub(crate) cb: RawCb,
    pub(crate) length: i32,
    pub(crate) data: Option<i32>,
}

/// Declarative getter/setter accessor entry for a WebIDL interface prototype.
#[derive(Clone, Copy)]
pub(crate) struct AccessorSpec {
    pub(crate) name: &'static str,
    pub(crate) getter: Option<RawCb>,
    pub(crate) setter: Option<RawCb>,
    pub(crate) data: Option<i32>,
}

/// Install a slice of declarative WebIDL methods onto `target` with standard
/// WebIDL attributes (`writable: true, enumerable: true, configurable: true`).
pub(crate) fn install_methods(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    methods: &[MethodSpec],
) {
    for m in methods {
        let data_v = m.data.map(|d| v8::Integer::new(scope, d).into());
        if let Some(f) = make_native_fn(scope, m.cb, m.name, m.length, data_v) {
            let k: Local<Name> = istr(scope, m.name.as_bytes()).into();
            let mut desc = PropertyDescriptor::new_from_value_writable(f.into(), true);
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let _ = target.define_property(scope, k, &desc);
        }
    }
}

/// Install a slice of declarative WebIDL accessors onto `target` with standard
/// WebIDL attributes (`enumerable: true, configurable: true`) and proper
/// `"get <name>"` / `"set <name>"` function names & arity (`0` / `1`).
pub(crate) fn install_accessors(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    accessors: &[AccessorSpec],
) {
    for a in accessors {
        let g = a.getter.and_then(|cb| {
            let d = a.data.map(|v| v8::Integer::new(scope, v).into());
            make_native_fn(scope, cb, &format!("get {}", a.name), 0, d)
        });
        let s = a.setter.and_then(|cb| {
            let d = a.data.map(|v| v8::Integer::new(scope, v).into());
            make_native_fn(scope, cb, &format!("set {}", a.name), 1, d)
        });
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let mut desc = match (g, s) {
            (Some(gv), Some(sv)) => PropertyDescriptor::new_from_get_set(gv.into(), sv.into()),
            (Some(gv), None) => PropertyDescriptor::new_from_get_set(gv.into(), undef),
            (None, Some(sv)) => PropertyDescriptor::new_from_get_set(undef, sv.into()),
            (None, None) => continue,
        };
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<Name> = istr(scope, a.name.as_bytes()).into();
        let _ = target.define_property(scope, k, &desc);
    }
}

/// Install `[Symbol.toStringTag]` on `proto` (`configurable: true, enumerable: false, writable: false`).
#[allow(dead_code)]
pub(crate) fn install_to_string_tag(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    tag: &str,
) {
    let sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
    if let Some(val) = v8::String::new(scope, tag) {
        let _ = proto.define_own_property(
            scope,
            sym,
            val.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
    }
}

/// Declarative shorthand for installing WebIDL methods on a target object.
#[macro_export]
macro_rules! webidl_methods {
    ($scope:expr, $target:expr, [
        $( ($name:expr, $cb:expr, $len:expr $(, $data:expr)? ) ),* $(,)?
    ]) => {{
        const SPECS: &[$crate::webidl::core::bind::MethodSpec] = &[
            $(
                $crate::webidl::core::bind::MethodSpec {
                    name: $name,
                    cb: $cb,
                    length: $len,
                    data: $crate::webidl_opt_data!($($data)?),
                },
            )*
        ];
        $crate::webidl::core::bind::install_methods($scope, $target, SPECS);
    }};
}

/// Declarative shorthand for installing WebIDL getter/setter accessors on a target object.
#[macro_export]
macro_rules! webidl_accessors {
    ($scope:expr, $target:expr, [
        $( ($name:expr, get = $get:expr $(, set = $set:expr)? $(, data = $data:expr)? ) ),* $(,)?
    ]) => {{
        const SPECS: &[$crate::webidl::core::bind::AccessorSpec] = &[
            $(
                $crate::webidl::core::bind::AccessorSpec {
                    name: $name,
                    getter: Some($get),
                    setter: $crate::webidl_opt_data!($($set)?),
                    data: $crate::webidl_opt_data!($($data)?),
                },
            )*
        ];
        $crate::webidl::core::bind::install_accessors($scope, $target, SPECS);
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! webidl_opt_data {
    () => {
        None
    };
    ($v:expr) => {
        Some($v)
    };
}
