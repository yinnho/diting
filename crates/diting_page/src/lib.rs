pub mod context;
pub mod fork_virtual_url;
pub mod lifecycle;
pub mod page;
pub mod profiles;

pub use context::BrowserContext;
pub use diting_js::LayoutPolicy;
#[cfg(feature = "screenshot")]
pub use page::CaptureRgbaRequest;
pub use page::{
    ExportedDom, NavigationRecord, Page, ParserMediaGate, RenderedMarkdownOptions,
    split_blocking_body_stylesheet,
};

static DEFAULT_SCROLLBARS_HIDDEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Configure whether new [`Page`]s hide classic scrollbars by default
/// (`--hide-scrollbars` / `DITING_HIDE_SCROLLBARS=1`).
pub fn set_default_scrollbars_hidden(hidden: bool) {
    DEFAULT_SCROLLBARS_HIDDEN.store(hidden, std::sync::atomic::Ordering::Release);
}

/// Process-wide startup scrollbar visibility default.
pub fn default_scrollbars_hidden() -> bool {
    DEFAULT_SCROLLBARS_HIDDEN.load(std::sync::atomic::Ordering::Acquire)
}

/// Serializes this crate's tests that read or mutate
/// `DITING_ALLOW_PRIVATE_NETWORK` — process env is shared across parallel
/// test threads. Each engine crate's test binary is its own process since
/// #58, so each carries its own lock (diting_net's is test-only and
/// invisible here).
#[cfg(test)]
pub(crate) static PRIVATE_NET_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
