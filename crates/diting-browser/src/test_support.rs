//! Env-knob test guards for the product crate's single test binary.
//!
//! A bin crate compiles every `#[cfg(test)]` module into ONE test target,
//! so one lock here serializes every test that flips a process env knob
//! across download/server/screenshot. The engine (crates/diting) carries
//! its own guards inside diting_net for its own tests — `cfg(test)` can't
//! cross crates, and the knobs are read live from env at call time
//! (`allow_file_access()` ORs the env var in), so a product-side set under
//! lock is behaviorally identical to the engine's flag+env guard
//! (1f7486c pattern, split-lore noted in ARCHITECTURE.md §4).

/// Set `DITING_ALLOW_FILE_ACCESS` for the duration of a test: the
/// gate is off by default and the env half is read live, so the drop guard
/// removing the var restores the closed posture even on panic (tests run
/// without `--allow-file-access`, so the in-process flag half stays unset).
/// Screenshot-feature-only: its callers are the file:// collector tests,
/// which vanish with the module on a bare build.
/// Set a process env var inside serialized unit tests (Edition 2024 requires
/// `unsafe` for env mutation; centralizing here keeps face modules 100% safe).
pub(crate) fn set_env(k: impl AsRef<std::ffi::OsStr>, v: impl AsRef<std::ffi::OsStr>) {
    // SAFETY: callers serialize process-env mutations under a test mutex.
    unsafe { std::env::set_var(k, v) };
}

/// Remove a process env var inside serialized unit tests.
pub(crate) fn remove_env(k: impl AsRef<std::ffi::OsStr>) {
    // SAFETY: callers serialize process-env mutations under a test mutex.
    unsafe { std::env::remove_var(k) };
}

#[cfg(feature = "screenshot")]
pub(crate) fn file_access_guard(enabled: bool) -> impl Drop {
    let guard = FILE_ACCESS_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if enabled {
        set_env("DITING_ALLOW_FILE_ACCESS", "1");
    } else {
        remove_env("DITING_ALLOW_FILE_ACCESS");
    }
    FileAccessGuard(Some(guard))
}

#[cfg(feature = "screenshot")]
static FILE_ACCESS_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Holds the env lock for the test's duration; dropping releases both.
#[cfg(feature = "screenshot")]
struct FileAccessGuard(Option<std::sync::MutexGuard<'static, ()>>);

#[cfg(feature = "screenshot")]
impl Drop for FileAccessGuard {
    fn drop(&mut self) {
        remove_env("DITING_ALLOW_FILE_ACCESS");
        drop(self.0.take());
    }
}

static WORKFLOW_DIR_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Points `DITING_WORKFLOW_DIR` at a scratch directory for the test's
/// duration (flow tests: on-disk overrides and additions against the baked
/// built-ins). Dropping removes the var, restoring default resolution, even
/// on panic.
pub(crate) fn workflow_dir_env_guard() -> WorkflowDirGuard {
    let guard = WORKFLOW_DIR_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // Held without a value until the test sets its own; the drop guard only
    // has to undo whatever the test leaves behind.
    remove_env("DITING_WORKFLOW_DIR");
    WorkflowDirGuard(Some(guard))
}

pub(crate) struct WorkflowDirGuard(Option<std::sync::MutexGuard<'static, ()>>);

impl Drop for WorkflowDirGuard {
    fn drop(&mut self) {
        remove_env("DITING_WORKFLOW_DIR");
        drop(self.0.take());
    }
}

static TRANSCRIPT_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Clears `DITING_OCR_BIN` / `DITING_ASR_MODEL` for the test's duration
/// (flow transcript ops: the no-tool error receipt is part of the
/// contract) and restores whatever the invoking shell had on drop —
/// a live-flow dev shell legitimately carries both.
pub(crate) fn transcript_env_guard() -> TranscriptEnvGuard {
    let guard = TRANSCRIPT_ENV_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let saved: Vec<(&'static str, Option<String>)> = ["DITING_OCR_BIN", "DITING_ASR_MODEL"]
        .into_iter()
        .map(|k| (k, std::env::var(k).ok()))
        .collect();
    for (k, _) in &saved {
        remove_env(k);
    }
    TranscriptEnvGuard(Some(guard), saved)
}

pub(crate) struct TranscriptEnvGuard(
    Option<std::sync::MutexGuard<'static, ()>>,
    Vec<(&'static str, Option<String>)>,
);

impl Drop for TranscriptEnvGuard {
    fn drop(&mut self) {
        for (k, v) in &self.1 {
            match v {
                Some(s) => set_env(k, s),
                None => remove_env(k),
            }
        }
        drop(self.0.take());
    }
}
