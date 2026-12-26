//! HTTP route handlers, split by surface (ARCHITECTURE.md P2 batch 2).
//! The crate root keeps the axum Router wiring, the shared AppError face,
//! and the process-level handlers (status/health/doctor).
pub(crate) mod acquisition;
pub(crate) mod live_ws;
#[cfg(feature = "screenshot")]
pub(crate) mod outputs;
#[cfg(feature = "authoring")]
pub(crate) mod render;
pub(crate) mod sessions;
pub(crate) mod sessions_accounts_qr;
