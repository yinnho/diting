//! V8 encoding/decoding helpers for [`diting_runtime_core::modules::ScriptHostOptions`]
//! over `ScriptOrigin::host_defined_options` (`v8::PrimitiveArray`) and
//! Continuation-Preserved Embedder Data (CPED).

pub use diting_runtime_core::modules::ScriptHostOptions;
use v8::Local;

/// Encode [`ScriptHostOptions`] as a 5-slot `v8::PrimitiveArray` suitable for
/// `v8::ScriptOrigin::new(..., Some(host_options::to_v8(&opts, scope)))`.
pub fn to_v8<'s>(
    opts: &ScriptHostOptions,
    scope: &mut v8::PinScope<'s, '_>,
) -> Local<'s, v8::Data> {
    let arr = v8::PrimitiveArray::new(scope, 5);
    let s0 = v8::String::new(scope, &opts.base_url).unwrap_or_else(|| v8::String::empty(scope));
    let s1 = v8::String::new(scope, &opts.nonce).unwrap_or_else(|| v8::String::empty(scope));
    let s2 = v8::String::new(scope, &opts.credentials).unwrap_or_else(|| v8::String::empty(scope));
    let s3 =
        v8::String::new(scope, &opts.referrer_policy).unwrap_or_else(|| v8::String::empty(scope));
    let b4 = v8::Boolean::new(scope, opts.opaque_base);
    arr.set(scope, 0, s0.into());
    arr.set(scope, 1, s1.into());
    arr.set(scope, 2, s2.into());
    arr.set(scope, 3, s3.into());
    arr.set(scope, 4, b4.into());
    arr.into()
}

/// Decode `host_defined_options` passed by V8 to
/// `HostImportModuleDynamicallyCallback`.
pub fn from_v8(
    scope: &mut v8::PinScope<'_, '_>,
    data: Local<'_, v8::Data>,
) -> Option<ScriptHostOptions> {
    let arr = Local::<v8::FixedArray>::try_from(data).ok()?;
    if arr.length() < 5 {
        return None;
    }
    let get_str = |scope: &mut v8::PinScope<'_, '_>, idx: usize| -> String {
        arr.get(scope, idx)
            .and_then(|d| Local::<v8::Value>::try_from(d).ok())
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let base_url = get_str(scope, 0);
    let nonce = get_str(scope, 1);
    let credentials = get_str(scope, 2);
    let referrer_policy = get_str(scope, 3);
    let opaque_base = arr
        .get(scope, 4)
        .and_then(|d| Local::<v8::Value>::try_from(d).ok())
        .is_some_and(|v| v.boolean_value(scope));
    Some(ScriptHostOptions {
        base_url,
        nonce,
        credentials,
        referrer_policy,
        opaque_base,
    })
}

/// Encode [`ScriptHostOptions`] into a non-object `v8::String` for V8 CPED.
pub fn to_cped_string<'s>(
    opts: &ScriptHostOptions,
    scope: &mut v8::PinScope<'s, '_>,
) -> Local<'s, v8::Value> {
    let buf = opts.encode_cped_string();
    v8::String::new(scope, &buf)
        .unwrap_or_else(|| v8::String::empty(scope))
        .into()
}

/// Decode from V8 CPED when it carries a `ScriptHostOptions` string.
pub fn from_cped_v8(scope: &mut v8::PinScope<'_, '_>) -> Option<ScriptHostOptions> {
    let v = scope.get_continuation_preserved_embedder_data();
    if !v.is_string() {
        return None;
    }
    let s = v.to_rust_string_lossy(scope);
    ScriptHostOptions::decode_cped_string(&s)
}

/// Swap CPED to `opts` if CPED is not currently holding an object (such as an
/// iframe `incumbentWindow`). Returns the prior CPED value when swapped.
pub fn enter_cped<'s>(
    opts: &ScriptHostOptions,
    scope: &mut v8::PinScope<'s, '_>,
) -> Option<Local<'s, v8::Value>> {
    let prev = scope.get_continuation_preserved_embedder_data();
    if prev.is_object() && !prev.is_null() {
        return None;
    }
    let next = to_cped_string(opts, scope);
    scope.set_continuation_preserved_embedder_data(next);
    Some(prev)
}

/// Convenience extension trait for ergonomic `.to_v8(scope)` / `.enter_cped(scope)`
/// calls on [`ScriptHostOptions`] inside V8 crates.
pub trait ScriptHostOptionsV8Ext {
    fn to_v8<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Data>;
    fn to_cped_string<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Value>;
    fn enter_cped<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Value>>;
}

impl ScriptHostOptionsV8Ext for ScriptHostOptions {
    #[inline]
    fn to_v8<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Data> {
        to_v8(self, scope)
    }

    #[inline]
    fn to_cped_string<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Value> {
        to_cped_string(self, scope)
    }

    #[inline]
    fn enter_cped<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Value>> {
        enter_cped(self, scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::Vm;

    #[test]
    fn v8_primitive_array_and_cped_roundtrip_preserve_fields() {
        let mut vm = Vm::new();
        let expected = ScriptHostOptions {
            base_url: "https://example.test/dir/mod.js".to_string(),
            nonce: "nonce-123".to_string(),
            credentials: "include".to_string(),
            referrer_policy: "origin".to_string(),
            opaque_base: true,
        };
        let (from_arr, from_cped) = vm.with_scope(|scope| {
            let encoded = expected.to_v8(scope);
            let decoded_arr = from_v8(scope, encoded).expect("decode v8 array");
            let saved = expected.enter_cped(scope).expect("enter cped");
            let decoded_cped = from_cped_v8(scope).expect("decode cped");
            scope.set_continuation_preserved_embedder_data(saved);
            (decoded_arr, decoded_cped)
        });
        assert_eq!(from_arr, expected);
        assert_eq!(from_cped, expected);
    }
}
