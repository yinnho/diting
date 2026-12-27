//! Interactive browser sessions for agent-style browsing.
//!
//! Each session lives on its own OS thread with a persistent Browser + Page.
//! Commands are dispatched via channels, results returned via oneshot.
//! Sessions auto-expire after 8 minutes of inactivity.
//!
//! Split (ARCHITECTURE.md P2): [`manager`] owns the actor and the
//! per-session thread, [`commands`] is the command protocol, [`state`]
//! holds handles/errors/snapshot backends, [`interact`] the page
//! interaction executors, [`record`] recording/replay. The re-exports
//! below are exactly the externally consumed face (`main.rs`,
//! `flow.rs`); the response types stay reachable inside the module via
//! their defining submodules.

mod commands;
mod interact;
mod interact_actions;
mod manager;
mod record;
#[cfg(feature = "screenshot")]
mod screenshot;
pub(crate) mod snapshot;
mod state;
#[cfg(test)]
mod tests;
pub(crate) mod webmcp_bridge;

#[cfg(test)]
pub use commands::MAX_PAGE_RANGE_SEGMENTS;
#[cfg(any(test, not(all(feature = "screenshot", feature = "authoring"))))]
pub use commands::parse_pdf_page_ranges;
pub use commands::{
    CallOnRequest, CdpCookieOp, DragWaypoint, EmulateOp, HandleParts, InspectorHandle,
    PageNavigation, PageOp, PrintToPdfError, SameDocumentKind, ScrollDirection, SessionCommand,
    SessionEvent,
};
pub(crate) use interact::{mouse_button_code, mouse_button_mask};
pub use manager::{SESSIONS, SessionManager};
pub(crate) use manager::{
    clone_session_unlocked, close_session_and_wait, evict_dormant_for_account_best_effort,
    pause_eval, run_session_actor_task, send_command, send_command_readonly, send_screenshot,
    to_cdp_cookie, wait_cooperative,
};
pub use record::replay_bash;
pub(crate) use state::NavFrameShared;
pub use state::{ConsoleFilter, SessionError};
