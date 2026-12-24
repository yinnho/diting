//! Per-script fetch options carried through V8 `ScriptOrigin::host_defined_options`
//! (`v8::PrimitiveArray`) and Continuation-Preserved Embedder Data (CPED).
//!
//! Mirrors WHATWG HTML §8.1.5 "script fetch options" + Chromium/Blink's
//! `ReferrerScriptInfo`:
//! - V8 preserves `host_defined_options` across closures, direct `eval()`, and
//!   `new Function()`, and keys its internal `CompilationCacheEval` on it so
//!   identical `new Function(...)` strings in scripts with different base URLs
//!   never alias (`crbug.com/990810`, `code-cache-base-url.html`).
//! - Storing a non-object `v8::String` encoding in CPED during top-level script
//!   evaluation lets built-in `Promise.prototype.then(eval)` / `.then(Function)`
//!   reactions recover the creating script's options (`HostMakeJobCallback`)
//!   without conflicting with iframe `incumbentWindow` objects in CPED.

use v8::Local;

const CPED_PREFIX: &str = "\u{001F}diting_sho\u{001F}";

/// HTML §8.1.5 script fetch options + base URL identity attached to a compiled
/// V8 classic script or ES module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptHostOptions {
    /// Script base URL (empty = inherit current document/realm base URL).
    pub base_url: String,
    /// Cryptographic CSP nonce inherited by dynamic `import()` / string timers.
    pub nonce: String,
    /// Credentials mode (`""`, `"same-origin"`, `"include"`, `"omit"`).
    pub credentials: String,
    /// Referrer policy token (`""` = inherit document/realm policy).
    pub referrer_policy: String,
    /// True for cross-origin classic scripts without `crossorigin` and
    /// cross-origin `importScripts()` (`base URL = null` per HTML §8.1.5.1).
    pub opaque_base: bool,
}

impl ScriptHostOptions {
    /// Encode as a 5-slot `v8::PrimitiveArray` suitable for
    /// `v8::ScriptOrigin::new(..., Some(opts.to_v8(scope)))`.
    pub fn to_v8<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Data> {
        let arr = v8::PrimitiveArray::new(scope, 5);
        let s0 = v8::String::new(scope, &self.base_url).unwrap_or_else(|| v8::String::empty(scope));
        let s1 = v8::String::new(scope, &self.nonce).unwrap_or_else(|| v8::String::empty(scope));
        let s2 =
            v8::String::new(scope, &self.credentials).unwrap_or_else(|| v8::String::empty(scope));
        let s3 = v8::String::new(scope, &self.referrer_policy)
            .unwrap_or_else(|| v8::String::empty(scope));
        let b4 = v8::Boolean::new(scope, self.opaque_base);
        arr.set(scope, 0, s0.into());
        arr.set(scope, 1, s1.into());
        arr.set(scope, 2, s2.into());
        arr.set(scope, 3, s3.into());
        arr.set(scope, 4, b4.into());
        arr.into()
    }

    /// Decode `host_defined_options` passed by V8 to
    /// `HostImportModuleDynamicallyCallback`.
    pub fn from_v8(scope: &mut v8::PinScope<'_, '_>, data: Local<'_, v8::Data>) -> Option<Self> {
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
        Some(Self {
            base_url,
            nonce,
            credentials,
            referrer_policy,
            opaque_base,
        })
    }

    /// Encode into a non-object `v8::String` for V8 CPED (`HostMakeJobCallback`).
    pub fn to_cped_string<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Value> {
        let mut buf = String::with_capacity(
            CPED_PREFIX.len()
                + self.base_url.len()
                + self.nonce.len()
                + self.credentials.len()
                + self.referrer_policy.len()
                + 8,
        );
        buf.push_str(CPED_PREFIX);
        buf.push_str(&self.base_url);
        buf.push('\u{001F}');
        buf.push_str(&self.nonce);
        buf.push('\u{001F}');
        buf.push_str(&self.credentials);
        buf.push('\u{001F}');
        buf.push_str(&self.referrer_policy);
        buf.push('\u{001F}');
        buf.push(if self.opaque_base { '1' } else { '0' });
        v8::String::new(scope, &buf)
            .unwrap_or_else(|| v8::String::empty(scope))
            .into()
    }

    /// Decode from V8 CPED when it carries a `ScriptHostOptions` string.
    pub fn from_cped_v8(scope: &mut v8::PinScope<'_, '_>) -> Option<Self> {
        let v = scope.get_continuation_preserved_embedder_data();
        if !v.is_string() {
            return None;
        }
        let s = v.to_rust_string_lossy(scope);
        let rest = s.strip_prefix(CPED_PREFIX)?;
        let mut parts = rest.split('\u{001F}');
        let base_url = parts.next()?.to_string();
        let nonce = parts.next()?.to_string();
        let credentials = parts.next()?.to_string();
        let referrer_policy = parts.next()?.to_string();
        let opaque_base = parts.next()? == "1";
        Some(Self {
            base_url,
            nonce,
            credentials,
            referrer_policy,
            opaque_base,
        })
    }

    /// Swap CPED to this script's options if CPED is not currently holding an
    /// object (such as an iframe `incumbentWindow`). Returns the prior CPED
    /// value when swapped so the caller can restore it after execution.
    pub fn enter_cped<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Value>> {
        let prev = scope.get_continuation_preserved_embedder_data();
        if prev.is_object() && !prev.is_null() {
            return None;
        }
        let next = self.to_cped_string(scope);
        scope.set_continuation_preserved_embedder_data(next);
        Some(prev)
    }

    /// Normalize a `<script crossorigin>` attribute string into HTML fetch
    /// credentials mode (`"include"` for `"use-credentials"`, else `"same-origin"`).
    pub fn credentials_from_crossorigin(crossorigin: Option<&str>) -> String {
        if crossorigin.is_some_and(|c| c.trim().eq_ignore_ascii_case("use-credentials")) {
            "include".to_string()
        } else {
            "same-origin".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ScriptHostOptions;
    use crate::vm::Vm;

    #[test]
    fn credentials_normalization_matches_html_spec() {
        assert_eq!(
            ScriptHostOptions::credentials_from_crossorigin(Some("use-credentials")),
            "include"
        );
        assert_eq!(
            ScriptHostOptions::credentials_from_crossorigin(Some("  USE-CREDENTIALS ")),
            "include"
        );
        assert_eq!(
            ScriptHostOptions::credentials_from_crossorigin(Some("anonymous")),
            "same-origin"
        );
        assert_eq!(
            ScriptHostOptions::credentials_from_crossorigin(None),
            "same-origin"
        );
    }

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
            let decoded_arr = ScriptHostOptions::from_v8(scope, encoded).expect("decode v8 array");
            let saved = expected.enter_cped(scope).expect("enter cped");
            let decoded_cped = ScriptHostOptions::from_cped_v8(scope).expect("decode cped");
            scope.set_continuation_preserved_embedder_data(saved);
            (decoded_arr, decoded_cped)
        });
        assert_eq!(from_arr, expected);
        assert_eq!(from_cped, expected);
    }
}
