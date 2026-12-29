//! Navigator persona written into a live realm: user agent, fingerprint
//! seed, language, and platform. Each write executes script, so this is
//! not the wiring module.

use super::JsRuntime;

impl JsRuntime {
    pub fn set_user_agent(&mut self, ua: &str) {
        // After the UA lands, refresh the platform persona (GPU pool, screen,
        // dpr, hw/memory). The runtime constructor ran __diting_init before
        // any UA was known, so the persona materialized from the linux
        // default — leaving Mesa GL strings behind a macOS UA.
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            if let Some(v) = v8::String::new(tc, ua) {
                diting_webidl::global_priv_set(tc, g, b"diting#g:ua", v.into());
            }
            if let Some(k) = v8::String::new(tc, "_fpCache") {
                let nv = v8::null(tc);
                let _ = g.set(tc, k.into(), nv.into());
            }
            let uv = v8::undefined(tc);
            diting_webidl::global_priv_set(tc, g, b"diting#g:hw_plat", uv.into());
            let _ = diting_webidl::global_priv_call(tc, g, b"diting#g:setPersona", &[]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Re-pin the hardware-persona seed on a freshly booted realm. The realm
    /// is rebuilt per navigation and `__diting_init` self-deletes after
    /// drawing, so cross-page continuity of screen/dpr/GPU/canvas comes from
    /// the Page handing the same seed back every time (see Page::fp_seed).
    pub fn set_fingerprint_seed(&mut self, seed: u64) {
        let s32 = (seed & 0xFFFF_FFFF) as u32;
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let g = tc.get_current_context().global(tc);
            let arg = v8::Integer::new_from_unsigned(tc, s32);
            let _ = diting_webidl::global_priv_call(tc, g, b"diting#g:setFpSeed", &[arg.into()]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }

    /// Move only the navigator.language(s) persona (the `__diting_lang`
    /// global behind the bootstrap live getters). Deliberately does NOT
    /// re-pin the ICU default: `set_default_locale` is process-global and
    /// the per-isolate Intl cache is sticky anyway (obscura #734), so a
    /// mid-session re-pin could not take effect and would contaminate
    /// sibling isolates (obscura #778 hazard). Intl locale-argument
    /// binding follows via the bootstrap wrapper reading this same global.
    pub fn set_navigator_language(&mut self, lang: &str) {
        let clean;
        let lang = if lang.contains('\0') {
            clean = lang.replace('\0', "");
            clean.as_str()
        } else {
            lang
        };
        let lang_opt = (!lang.is_empty()).then(|| lang.to_string());
        self.worker_supervisor
            .update_env(|e| e.navigator_lang = lang_opt);
        self.worker_supervisor.broadcast_env_overrides();
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            if let Some(v) = v8::String::new(scope, lang) {
                diting_webidl::global_priv_set(scope, g, b"diting#g:lang", v.into());
            }
        });
    }

    /// Move only the navigator.platform persona (the CDP `platform` field of
    /// setUserAgentOverride — per protocol it targets navigator.platform
    /// only, never the UA string, the transport headers, or
    /// userAgentData.platform, which is userAgentMetadata territory).
    pub fn set_navigator_platform(&mut self, platform: &str) {
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            if let Some(v) = v8::String::new(scope, platform) {
                diting_webidl::global_priv_set(scope, g, b"diting#g:platform_override", v.into());
            }
        });
    }

    /// Pin or clear the native `navigator.geolocation` override (`[lat, lon, acc]`).
    /// When `None`, `getCurrentPosition`/`watchPosition` report `PERMISSION_DENIED`
    /// instead of fabricating coordinates; when `Some`, native getters return the
    /// configured coordinates while keeping `Function.prototype.toString` native.
    pub fn set_geolocation(&mut self, geo: Option<(f64, f64, f64)>) {
        self.runtime.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            match geo {
                Some((lat, lon, acc)) => {
                    let arr = v8::Array::new(scope, 3);
                    let v0 = v8::Number::new(scope, lat);
                    let v1 = v8::Number::new(scope, lon);
                    let v2 = v8::Number::new(scope, acc);
                    let _ = arr.set_index(scope, 0, v0.into());
                    let _ = arr.set_index(scope, 1, v1.into());
                    let _ = arr.set_index(scope, 2, v2.into());
                    diting_webidl::global_priv_set(scope, g, b"diting#g:geo_override", arr.into());
                }
                None => {
                    let uv = v8::undefined(scope);
                    diting_webidl::global_priv_set(scope, g, b"diting#g:geo_override", uv.into());
                }
            }
        });
    }

    pub fn set_language(&mut self, lang: &str) {
        let clean;
        let sanitized = if lang.contains('\0') {
            clean = lang.replace('\0', "");
            clean.as_str()
        } else {
            lang
        };
        self.set_navigator_language(sanitized);
        // Pin ICU's default locale to the SAME source (obscura#734 lineage):
        // V8's Intl follows the process locale otherwise, so a non-matching
        // LANG leaves Intl.DateTimeFormat().resolvedOptions().locale (and
        // every Intl default) disagreeing with navigator.language and the
        // Accept-Language header the net layer sends - a three-way locale
        // mismatch that's a hard headless tell. Take the first q-weights-
        // stripped BCP-47 tag (the same fold __ditingLangList does for
        // navigator.language), rejecting embedded NUL so `CString::new`
        // inside `v8::icu::set_default_locale` can never panic.
        let first_tag = sanitized
            .split(',')
            .next()
            .and_then(|t| t.split(';').next())
            .map(|t| t.trim())
            .filter(|t| !t.is_empty() && !t.contains('\0'))
            .unwrap_or("zh-CN");
        v8::icu::set_default_locale(first_tag);
    }
}
