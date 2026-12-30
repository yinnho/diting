//! Diting engine leaf crate (#58): the `DITING_*` runtime knobs and the
//! claimed Chrome target. Every upper engine crate reads both; nothing here
//! depends on the rest of the engine.

pub mod atomic_fs;
pub mod chrome_target;
// Engine runtime knobs (DITING_* env), owned by the engine since the
// workspace split; the product re-exports them from `config`.
pub mod env_knobs;
// Shared HTTP-date parsing/formatting and O(1) civil calendar conversions.
pub mod http_date;
// Single-source-of-truth browser locale / Accept-Language resolution.
pub mod locale;
// Single-source-of-truth file extension → MIME type table.
pub mod mime;
// Priority-ordered proxy routing rules (user-configured domain/wildcard rules).
pub mod proxy_rules;
// Per-host route memory (direct-fail sentences + proxy-win marks), shared by
// every transport and persisted under app_data_dir.
pub mod route_table;
// Proxy routing policy (DITING_PROXY_MODE), NO_PROXY bypass, CN direct
// classification, and CN geo-redirect detection.
pub mod routing;

/// Serializes all tests in `diting_env` that read or mutate process
/// environment variables (`set_var` / `remove_var`).
#[cfg(test)]
pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
