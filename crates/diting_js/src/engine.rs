//! Engine-agnostic JS backend contract and termination handle (Phase 0 decoupling seam).
//!
//! Crates above `diting_js` (`diting_page`, `diting`, `diting-browser`) consume
//! [`TerminationHandle`], [`EngineKind`], and [`EngineCapabilities`] instead of
//! naming `v8::*` types directly. Under the default `engine-v8` feature this
//! wraps V8 with zero overhead; Phases 3-6 plug the clean-room Yinglong backend
//! behind the `engine-yinglong` feature on this exact boundary.

#[cfg(not(any(feature = "engine-v8", feature = "engine-yinglong")))]
compile_error!(
    "diting_js requires at least one JS engine feature (`engine-v8` or `engine-yinglong`)"
);

#[cfg(all(feature = "engine-yinglong", not(feature = "engine-v8")))]
compile_error!(
    "standalone `engine-yinglong` backend plugs in during Phase 3 (`diting_runtime_yl` + `diting_webidl_yl`); keep `engine-v8` enabled in Phase 0"
);

use std::fmt;

/// Active JavaScript engine backend compiled into `diting_js`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EngineKind {
    /// Google V8 via `rusty_v8` (`engine-v8`, default throughout Phases 0-4).
    V8,
    /// Clean-room Yinglong JS engine (`engine-yinglong`, Phases 3-6).
    Yinglong,
}

impl EngineKind {
    /// Canonical lowercase identifier (`"v8"` or `"yinglong"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V8 => "v8",
            Self::Yinglong => "yinglong",
        }
    }
}

impl fmt::Display for EngineKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Static capability advertisement of the compiled JS engine backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineCapabilities {
    pub engine: EngineKind,
    pub version: &'static str,
    pub multi_realm: bool,
    pub shared_isolate: bool,
    pub inspector: bool,
    pub snapshot_backed: bool,
}

/// Return the compiled active JS engine kind.
#[inline]
pub const fn active_engine() -> EngineKind {
    #[cfg(feature = "engine-v8")]
    {
        EngineKind::V8
    }
    #[cfg(all(feature = "engine-yinglong", not(feature = "engine-v8")))]
    {
        EngineKind::Yinglong
    }
}

/// Return the active JS engine's canonical name (`"v8"` or `"yinglong"`).
#[inline]
pub const fn js_engine_name() -> &'static str {
    active_engine().as_str()
}

/// Return the active JS engine version string. Safe to call before any isolate
/// or runtime exists.
#[inline]
pub fn js_engine_version() -> &'static str {
    #[cfg(feature = "engine-v8")]
    {
        v8::V8::get_version()
    }
    #[cfg(all(feature = "engine-yinglong", not(feature = "engine-v8")))]
    {
        "yinglong-0.1.0"
    }
}

/// Return the compiled JS engine's static capability matrix.
#[inline]
pub fn engine_capabilities() -> EngineCapabilities {
    EngineCapabilities {
        engine: active_engine(),
        version: js_engine_version(),
        multi_realm: true,
        shared_isolate: true,
        inspector: cfg!(feature = "engine-v8"),
        snapshot_backed: cfg!(feature = "engine-v8"),
    }
}

/// Thread-safe, engine-agnostic handle for preemptively interrupting or
/// terminating active JS execution from watchdog, CDP, and teardown threads.
///
/// Replaces direct `v8::IsolateHandle` exports above `diting_js` so product
/// and page layers never take a type-level dependency on `v8`.
#[derive(Clone)]
pub struct TerminationHandle {
    #[cfg(feature = "engine-v8")]
    inner: v8::IsolateHandle,
}

impl fmt::Debug for TerminationHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminationHandle")
            .field("engine", &active_engine())
            .finish()
    }
}

impl TerminationHandle {
    /// Wrap a V8 thread-safe isolate handle inside `diting_js`.
    #[cfg(feature = "engine-v8")]
    #[inline]
    pub(crate) fn from_v8(inner: v8::IsolateHandle) -> Self {
        Self { inner }
    }

    /// Borrow the underlying V8 handle inside `diting_js` (e.g. for V8-only
    /// debug interrupt samplers).
    #[cfg(feature = "engine-v8")]
    #[inline]
    #[allow(dead_code)]
    pub(crate) fn as_v8(&self) -> &v8::IsolateHandle {
        &self.inner
    }

    /// Request preemptive termination of currently executing JS on the target
    /// runtime/isolate.
    #[inline]
    pub fn terminate_execution(&self) -> bool {
        #[cfg(feature = "engine-v8")]
        {
            self.inner.terminate_execution()
        }
    }

    /// Clear any pending termination signal once execution has unwound so the
    /// isolate/realm can safely execute subsequent scripts.
    #[inline]
    pub fn cancel_terminate_execution(&self) -> bool {
        #[cfg(feature = "engine-v8")]
        {
            self.inner.cancel_terminate_execution()
        }
    }

    /// Return `true` if a termination signal is currently active on the target
    /// runtime/isolate.
    #[inline]
    pub fn is_execution_terminating(&self) -> bool {
        #[cfg(feature = "engine-v8")]
        {
            self.inner.is_execution_terminating()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_metadata_and_termination_handle_contract() {
        assert_eq!(active_engine(), EngineKind::V8);
        assert_eq!(js_engine_name(), "v8");
        assert!(!js_engine_version().is_empty());
        let caps = engine_capabilities();
        assert_eq!(caps.engine, EngineKind::V8);
        assert_eq!(caps.version, js_engine_version());
        assert!(caps.multi_realm);
        assert!(caps.shared_isolate);

        let mut rt = crate::runtime::JsRuntime::new();
        let (handle, _active, _term) = rt.isolate_interrupt_state();
        assert!(!handle.is_execution_terminating());
        let dbg = format!("{handle:?}");
        assert!(dbg.contains("TerminationHandle"));
        assert!(dbg.contains("V8"));
    }
}
