// JsState 脊柱：拦截决议/资源计时/blob 存/吸附位移缓存的状态面 + 会话限流 — split out of the god file (ratchet, #75).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use diting_dom::{DomTree, NodeId};
use diting_net::{CookieJar, HttpClient};

#[cfg(feature = "screenshot")]
use super::layout_run::{LayoutIdentity, LayoutRun};

// The interception types live in diting_net (the transport layer owns the
// pause/resume contract); re-exported here so `ops::` paths keep working.
pub use diting_net::{INTERCEPT_RESOLUTION_TIMEOUT_MS, InterceptResolution, InterceptedRequest};

/// One live `window.alert`/`confirm`/`prompt` call waiting for an interactive
/// CDP `Page.handleJavaScriptDialog` answer.
pub struct DialogPause {
    pub kind: String,
    pub message: String,
    pub default_prompt: String,
    pub url: String,
    pub resolver: std::sync::mpsc::SyncSender<(bool, Option<String>)>,
}

/// (epoch, subtree root, viewport w bits, viewport h bits, has_paint,
/// text_ink_extent, run, normalized eff_base) — the iframe sub-run memo key,
/// see `JsState::iframe_layout_cache`.
#[cfg(feature = "screenshot")]
type IframeLayoutCache = std::cell::RefCell<
    Option<(
        u64,
        NodeId,
        u32,
        u32,
        bool,
        (f32, f32),
        std::rc::Rc<LayoutRun>,
        String,
    )>,
>;
/// (epoch, subtree root, viewport w bits, viewport h bits, styles) — style-only
/// iframe cascade cache for `getComputedStyle` / custom-property reads without
/// forcing a full Taffy layout solve.
#[cfg(feature = "screenshot")]
type IframeStyleCache = std::cell::RefCell<
    Option<(
        u64,
        NodeId,
        u32,
        u32,
        std::rc::Rc<diting_layout::SharedStyleMap>,
    )>,
>;
/// (epoch, solved geometry, paint-stripped cascade digest) — see
/// `JsState::geometry_cache`.
#[cfg(feature = "screenshot")]
type GeometryCache =
    std::cell::RefCell<Option<(u64, diting_layout::SolvedGeometry, LayoutIdentity)>>;

/// One REAL per-request timing sample for the JS `performance` resource
/// buffer (#126): captured around the actual stylesheet/script fetches in
/// the navigation pipeline, epoch-stamped so the JS side can convert into
/// the resource clock (`start - performance.timeOrigin`, clamped ≥0 —
/// pre-init fetches genuinely complete before timeOrigin). Nothing here
/// is fabricated; requests we cannot time simply get no record.
pub use diting_webidl::ResourceTimingRecord;

/// (epoch, layout_rev, root_scroll_x/y, viewport_w/h, scroll_gen) key
/// with the memoized sticky shifts — see the `sticky_shift_cache` field.
#[cfg(feature = "screenshot")]
type StickyShiftCache = Option<(
    (u64, u64, f32, f32, f32, f32, u64),
    std::rc::Rc<HashMap<NodeId, [f32; 2]>>,
)>;

/// Arc-shared parsed stylesheet triple (rules, keyframes, container rules) —
/// the `sheet_parse_cache` payload, aliased so layout_run.rs and the field
/// agree without spelling the tuple twice (clippy type_complexity).
#[cfg(feature = "screenshot")]
pub(crate) type ParsedSheets = std::sync::Arc<(
    Vec<diting_css::ParsedRule>,
    diting_css::KeyframesMap,
    Vec<diting_css::ContainerRule>,
    diting_css::props::RegistrySnapshot,
)>;

/// Arc-shared parsed shadow-root stylesheet tuple `(rules, keyframes, @property snapshot)`
/// cached per unique shadow sheet text + media/viewport key so multi-shadow-root pages
/// do not re-parse identical component stylesheets on every cascade.
#[cfg(feature = "screenshot")]
pub(crate) type ParsedShadowSheet = std::sync::Arc<(
    Vec<diting_css::ParsedRule>,
    diting_css::KeyframesMap,
    diting_css::props::RegistrySnapshot,
)>;

/// Bounded LRU cache (cap 32) for parsed shadow-root stylesheets so repeated
/// iframe / component iterations never accumulate stale multi-MB rule pools.
#[cfg(feature = "screenshot")]
pub(crate) const SHADOW_SHEET_CACHE_CAP: usize = 32;

#[cfg(feature = "screenshot")]
#[derive(Default)]
pub(crate) struct BoundedShadowSheetCache {
    entries: Vec<(u64, ParsedShadowSheet)>,
}

#[cfg(feature = "screenshot")]
impl BoundedShadowSheetCache {
    pub(crate) fn get(&mut self, key: u64) -> Option<ParsedShadowSheet> {
        let pos = self.entries.iter().position(|(k, _)| *k == key)?;
        let entry = self.entries.remove(pos);
        let out = std::sync::Arc::clone(&entry.1);
        self.entries.push(entry);
        Some(out)
    }

    pub(crate) fn insert(&mut self, key: u64, val: ParsedShadowSheet) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries.remove(pos);
        } else if self.entries.len() >= SHADOW_SHEET_CACHE_CAP {
            self.entries.remove(0);
        }
        self.entries.push((key, val));
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.entries.shrink_to_fit();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Cached 1-level iframe viewport `(w, h, no_scroll, host_layout_epoch,
/// host_layout_rev, host_vw_bits, host_vh_bits)` keyed by iframe root `NodeId`.
#[cfg(feature = "screenshot")]
type IframeVpCache =
    std::cell::RefCell<rustc_hash::FxHashMap<NodeId, (f32, f32, bool, u64, u64, u32, u32)>>;

/// Memoized scan of whether active stylesheets mention `scroll-margin` or
/// `scroll-padding` (`(main_doc_stamp, iframe_doc_stamp)`).
#[cfg(feature = "screenshot")]
type ScrollSnapCssCache = std::cell::RefCell<(
    Option<(u64, usize, usize, bool)>,
    Option<(NodeId, u64, usize, usize, bool)>,
)>;

/// One pre-filtered stylesheet rule carrying only non-`--*` declarations that
/// mention `var(`, `background-attachment`, or `perspective-origin`:
/// `(selector, Vec<(prop, value_without_important, is_important)>)`.
#[cfg(feature = "screenshot")]
pub(crate) type CachedUnmodeledVarRule = (String, Vec<(String, String, bool)>);

/// Cached pre-filtered `var(` rules keyed by the active `sheet_parse_cache`
/// hash so repeated `getComputedStyle(el)` calls borrow the shared `Arc` with
/// zero rule/declaration cloning.
#[cfg(feature = "screenshot")]
pub(crate) type UnmodeledVarRulesCache =
    std::cell::RefCell<Option<(u64, Arc<Vec<CachedUnmodeledVarRule>>)>>;

/// Short-lived per-realm iframe reporting metadata `(reporting_endpoints,
/// report_to, status_code)` for enforced `frame-ancestors` violation reports.
pub(crate) type FrameReportMeta = std::cell::RefCell<HashMap<String, (String, String, u16)>>;

pub(crate) type RegisteredPropEntry = (String, String, bool, Option<String>);

#[derive(Debug, Clone, Default)]
pub struct StoredSwRegistration {
    pub scope_url: String,
    pub script_url: String,
    pub script_code: String,
    pub resp_csp: String,
    pub resp_csp_ro: String,
    pub resp_reporting_endpoints: String,
    pub resp_report_to: String,
    pub resp_referrer_policy: String,
}

/// Aborts a background tokio task when the last owning handle drops.
#[derive(Debug)]
pub struct AbortOnDrop(pub tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Shared result of a speculative `<link rel="preload" as="script">` or parser
/// `<script src>` background fetch handed off into `JsState` so dynamic
/// `<script>` and `<link rel="preload" as="script">` reuse the t=0 download
/// without issuing duplicate wire requests (W3C Preload §3).
#[derive(Debug, Clone)]
pub enum DocumentPreloadOutcome {
    Ok(Arc<diting_net::Response>, f64),
    Failed(String),
    Aborted,
}

/// Cloneable receiver for an in-flight or completed document-scoped script preload.
#[derive(Debug, Clone)]
pub struct DocumentScriptPreload {
    pub rx: tokio::sync::watch::Receiver<Option<DocumentPreloadOutcome>>,
    pub _abort_guard: Option<Arc<AbortOnDrop>>,
}

pub(crate) enum StreamChunkEvent {
    Chunk(bytes::Bytes),
    Done,
    Error(String, diting_net::NetFailure),
}

pub(crate) struct StreamCacheMeta {
    pub(crate) origin: String,
    pub(crate) url: String,
    pub(crate) cookie_fp: Option<u64>,
    pub(crate) effective_mode: String,
    pub(crate) status_text: String,
    pub(crate) req_headers: HashMap<String, String>,
    pub(crate) content_encoding: String,
    pub(crate) tao_passed: bool,
    pub(crate) next_hop_protocol: String,
}

pub(crate) struct StreamChannelState {
    pub(crate) rx: tokio::sync::mpsc::Receiver<StreamChunkEvent>,
    pub(crate) peeked: Option<StreamChunkEvent>,
}

/// Live streaming HTTP response body handed back to JS as a `ReadableStream`
/// when `fetch()` receives a chunked/unbounded or abortable response.
pub(crate) struct LiveFetchStream {
    pub(crate) channel: tokio::sync::Mutex<Option<StreamChannelState>>,
    pub(crate) aborted: tokio::sync::watch::Sender<bool>,
    pub(crate) net_done: tokio::sync::watch::Sender<Option<usize>>,
    pub(crate) recorded: std::sync::atomic::AtomicBool,
    pub(crate) bytes: tokio::sync::Mutex<Vec<u8>>,
    pub(crate) received_bytes: std::sync::atomic::AtomicUsize,
    pub(crate) body_limit: usize,
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) status: u16,
    pub(crate) response_headers: HashMap<String, String>,
    pub(crate) request_headers: HashMap<String, String>,
    pub(crate) final_url: String,
    pub(crate) redirects: Vec<diting_net::RedirectHop>,
    pub(crate) started: f64,
    pub(crate) post_data: Option<String>,
    pub(crate) intercept_row_id: Option<String>,
    pub(crate) worker_wid: Option<String>,
    pub(crate) http_cache: Option<std::sync::Arc<diting_net::HttpCache>>,
    pub(crate) cache_meta: Option<StreamCacheMeta>,
}

/// Stamp memoizing `ensure_sheet_props_parsed` so `@property` metadata lookups
/// never force a full-DOM style cascade on ordinary DOM mutations.
#[cfg(feature = "screenshot")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SheetPropsStamp {
    pub(super) sheet_epoch: u64,
    pub(super) ext_len: usize,
    pub(super) ext_bytes: usize,
    pub(super) has_shadow: bool,
    pub(super) env_hash: u64,
    pub(super) expect_cache: bool,
}

pub struct JsState {
    pub dom: Option<DomTree>,
    /// The document this realm is committed to. The page owns the `Rc` and
    /// attaches it at `init_js`; until then a fresh realm holds a blank
    /// document the constructor's `__diting_init` can read.
    pub document: Rc<crate::Document>,
    pub blocked_urls: Vec<String>,
    pub csp: std::rc::Rc<std::cell::RefCell<crate::security::CspPolicyList>>,
    pub csp_report_only_headers: std::cell::RefCell<(String, String, String)>,
    /// Per-realm iframe reporting metadata populated by
    /// `op_csp_report_frame_ancestors` and consumed by `op_csp_allows_framing`
    /// (bounded to 256 entries, cleared automatically on navigation/drop).
    pub(crate) frame_report_meta: FrameReportMeta,
    /// Per-realm depth counter suppressing spurious `connect-src` checks during
    /// `ServiceWorkerContainer.prototype.register` (which already validated
    /// `worker-src`).
    pub(crate) skip_connect_csp_depth: std::cell::Cell<u32>,
    pub bypass_service_worker: std::cell::Cell<bool>,
    pub cache_disabled: std::cell::Cell<bool>,
    pub sw_registrations: std::cell::RefCell<Vec<StoredSwRegistration>>,
    pub cookie_jar: Option<Arc<CookieJar>>,
    pub http_client: Option<Arc<HttpClient>>,
    pub pending_navigation: Option<(String, String, String)>,
    // Session-history jump queued by page JS (history.back/forward/go past
    // this document's boundaries) — an absolute entry index into the page's
    // real history, consumed by `Page::process_pending_navigation`.
    pub pending_history_jump: Option<i32>,
    pub intercept_tx: Option<tokio::sync::mpsc::Sender<InterceptedRequest>>,
    pub intercept_enabled: bool,
    // Queue of (level, message) console calls made by page JS via the
    // `op_console_msg` op. Drained by the CDP layer after each dispatch and
    // emitted as `Runtime.consoleAPICalled` events so console output is
    // visible to Playwright/Puppeteer instead of only the tracing log.
    pub pending_console_calls: Vec<(String, String, String)>,
    /// Set when page JS called `document.open()` or `document.write()`. That
    /// parse is a fresh document whose `load` fires again. Playwright's
    /// setContent waits on it, including an empty write after open. Drained
    /// by the CDP layer after the console drain so the setContent tag
    /// clears the frame's lifecycle before the new load events land.
    pub pending_write_nav: std::cell::Cell<bool>,
    /// Pure-DOM per-realm core state (mutation epoch, named-access registry,
    /// Custom Elements tables, MutationObserver registry, script-started set),
    /// shared via `Rc` with `diting_webidl::WebidlRealmState` so pure-DOM
    /// mutations run directly in `diting_webidl` with zero `LayoutStyleHost` vtable hops.
    pub(crate) dom_core: Rc<diting_webidl::DomCore>,
    /// Dialog policy applied by `op_dialog` to subsequent window.confirm/
    /// prompt calls (alert has no answer). Default false = auto-dismiss, so
    /// dialogs can never block: the thread that would show the dialog is the
    /// same one running the page script. Flipped via the session_dialog
    /// command; each dialog is recorded into `pending_console_calls` at
    /// level "dialog" so session_console shows what the page asked.
    pub dialog_accept: bool,
    /// Text returned by window.prompt when a dialog is accepted and this is
    /// set; unset falls back to the call's default argument (or "").
    pub dialog_prompt_text: Option<String>,
    /// Interactive CDP dialog interception channel. When armed by a CDP session
    /// with `Page.enable`, `op_dialog` sends a [`DialogPause`] and waits for
    /// `Page.handleJavaScriptDialog` (bounded by a timeout so unhandled dialogs
    /// never deadlock); when `None`, `op_dialog` answers instantly from policy.
    pub dialog_intercept: Option<tokio::sync::mpsc::Sender<DialogPause>>,
    /// Optional localStorage partition prefix (e.g. CDP `(client, browserContextId)`).
    /// When `Some`, localStorage is isolated per partition in memory instead of
    /// sharing the process-global origin map.
    pub storage_partition: Option<String>,
    /// The document's input stream for `document.write()`, created on the
    /// first call. Why the calls share one parser is in `write_stream`.
    pub(crate) write_stream: std::cell::RefCell<Option<crate::write_stream::DocumentWriteStream>>,
    /// Single-entry xpath snapshot cache: the native evaluator rebuilds a
    /// full-tree snapshot per `document.evaluate` call otherwise, which is
    /// O(tree) every time — xpath-heavy scraping flows regressed badly.
    /// Keyed on the tree's mutation epoch + the context's topmost ancestor;
    /// any content write invalidates. One entry because scraping flows
    /// evaluate batches of expressions against the same document.
    pub(crate) xpath_snapshot_cache:
        std::cell::RefCell<Option<(u64, NodeId, Rc<crate::xpath_eval::Built>)>>,
    /// A stylesheet link's in-flight-or-completed fetch URL — HTML's
    /// per-(element, URL) load dedup. Native page state like the script
    /// started flags: the fetch-or-skip decision is engine bookkeeping,
    /// not author-visible object state, and nid-keying survives wrapper
    /// re-creation exactly like the CE tables.
    pub(crate) sheet_link_claims: Rc<RefCell<std::collections::HashMap<NodeId, String>>>,
    /// Scripts whose async IDL was set (the spec's force-async flag cleared).
    /// In-order execution applies when the async content attribute is absent
    /// AND the flag is cleared — the `s.async = false` lazy-loader idiom.
    pub(crate) script_async_cleared: RefCell<HashSet<NodeId>>,
    /// The in-order execution queue: dynamically inserted classic scripts
    /// with async=false wait here in insertion order. A script may execute
    /// only when every predecessor has completed (fetch success OR failure —
    /// the slot completes either way, matching the spec's "the script is
    /// ready" path for erroring fetches).
    pub(crate) script_iorder: RefCell<std::collections::VecDeque<NodeId>>,
    /// In-order scripts whose fetch has settled, awaiting their turn.
    pub(crate) script_iorder_ready: RefCell<HashSet<NodeId>>,
    /// document.currentScript's backing slot: the nid of the classic script
    /// mid-execution, 0 otherwise. Single-threaded execution means one slot
    /// serves every realm — only one script is ever mid-eval at a time. The
    /// slot is runtime-execution state rather than tree state, but its
    /// primary writer is the Rust script runner (page/scripts.rs), so the
    /// store lives here behind a typed facade instead of riding
    /// string-injected evals. Modules never touch it (spec: currentScript
    /// stays null inside module evaluation).
    pub(crate) current_script: Rc<RefCell<u32>>,
    /// Per-realm active script `(base_url, nonce)` stack & referrer table,
    /// shared directly with `WebidlRealmState` and `DitingModuleLoader`.
    pub(crate) script_ctx: Rc<RefCell<diting_webidl::ScriptCtxRegistry>>,
    /// Mirrors `!css_transitions.is_empty()` for zero-vtable checks in `diting_webidl`.
    pub(crate) has_css_transitions: Rc<std::cell::Cell<bool>>,
    /// Window-global import-map state shared by parser-discovered scripts,
    /// dynamically inserted import maps, and the module loader.
    pub(crate) import_map: Rc<RefCell<crate::import_map::ImportMap>>,

    /// In-flight dynamic `<script src>` fetches. Dynamic scripts fetch via the
    /// op-level client, invisible to the page-level http_client's
    /// active_requests() counter — without this, the post-script settle loop
    /// exits at its 500ms deadline while a slow external script is still in
    /// flight, and the CDP consumer snapshots before the script (and its
    /// load event) lands (upstream a6bb741).
    pub(crate) dynamic_script_fetches: std::cell::Cell<u32>,
    /// Passive on_request/on_response registry owned by the page this realm
    /// renders. JS fetch()/XHR requests fire it so page-scoped observers see
    /// script-initiated traffic too (upstream #408). None when the runtime
    /// has no owning page (bare module-loader runtimes).
    pub(crate) callbacks: Option<std::sync::Arc<diting_net::CallbackRegistry>>,
    /// Response bodies retained for script-initiated requests (fetch/XHR),
    /// keyed `fetch-{N}` — the same id the paired `js_network_events` entry
    /// carries, so CDP `Network.getResponseBody` resolves. Stored as UTF-8 text
    /// or raw binary bytes (lazily base64-encoded on read) and LRU-bounded.
    pub(crate) network_response_bodies: std::collections::HashMap<String, RetainedNetworkBody>,
    pub(crate) network_response_body_order: std::collections::VecDeque<String>,
    pub(crate) network_response_body_bytes: usize,
    pub(crate) network_response_body_counter: u64,
    /// True while a CDP client has `Network.enable` active on the owning page,
    /// unlocking the full CDP response-body buffer budget.
    pub(crate) cdp_network_enabled: bool,
    /// Network events recorded for script-initiated requests (fetch/XHR),
    /// drained into the owning Page's `network_events` by
    /// `Page::sync_js_network_events` so the CDP layer emits
    /// requestWillBeSent / responseReceived for them (upstream #406).
    pub(crate) js_network_events: std::collections::VecDeque<JsNetworkEvent>,
    /// Live page-facing WebSocket sockets (registry + channels, op land
    /// owned); see `diting_js::ws`.
    pub(crate) ws_registry: crate::ws::WsRegistry,
    /// Live page-facing streaming EventSource connections; see `diting_js::sse`.
    pub(crate) sse_registry: crate::sse::SseRegistry,
    /// Box-tree posture copied from `Page` at realm build. Direct runtimes
    /// (the op tests) start at `OnDemand`, which is today's solve-on-read.
    /// A `Page` overwrites this in `init_js`; its own default is `Mock`.
    pub(super) layout_policy: crate::LayoutPolicy,
    /// Skip external `<link rel="stylesheet">` / `<style>@import</style>`
    /// fetches when caller opted into `disable_css` (headless DOM/text fetch).
    pub(super) disable_css: bool,
    /// Cascaded styles for a `Mock` page, keyed by tree epoch. Kept off
    /// `layout_cache`: a fresh layout cache with a missing rect means the
    /// element has no box, and `Mock` must answer "no layout" instead.
    #[cfg(feature = "screenshot")]
    pub(super) style_cache: std::cell::RefCell<Option<(u64, diting_layout::SharedStyleMap)>>,
    /// Mock cascade already ran once in this realm. A grown tree must not
    /// rebuild it on every later scrollHeight (see `ensure_layout_run`).
    #[cfg(feature = "screenshot")]
    pub(super) mock_cascade_done: std::cell::Cell<bool>,
    /// `(finished_at, cooldown, burst_count)` of the last full real-layout
    /// solve on this realm so rapid mutate+read bursts (>= 3 consecutive
    /// solves within 500ms) on large trees (e.g. Tabulator's row-insert loop)
    /// reuse the fresh layout box tree within an adaptive burst window
    /// proportional to the solve cost instead of flushing taffy dozens of
    /// times in one synchronous JS turn.
    #[cfg(feature = "screenshot")]
    pub(super) last_layout_solve_at:
        std::cell::Cell<Option<(std::time::Instant, std::time::Duration, u32)>>,
    /// True while `layout_cache` holds an earlier `LayoutRun` re-stamped onto a
    /// newer DOM epoch during an active burst cooldown window. Once the
    /// cooldown elapses, the next `ensure_layout_run` call must re-solve fresh
    /// for the current epoch instead of treating the re-stamped epoch as clean.
    #[cfg(feature = "screenshot")]
    pub(super) layout_burst_borrowed: std::cell::Cell<bool>,
    /// Memoized diting-layout run for the live DOM tree, keyed by the
    /// tree's epoch (see DomTree::epoch): element rects, the paint order,
    /// and the cascaded ComputedStyle per element. Filled on the first
    /// `layout_rect` / `paint_order` / `computed_style` op after each
    /// mutation; backs getBoundingClientRect, elementFromPoint and
    /// getComputedStyle.
    #[cfg(feature = "screenshot")] // the layout ops run only in the screenshot-gated pipeline
    pub(super) layout_cache: std::cell::RefCell<Option<(u64, LayoutRun)>>,
    /// Whether `layout_cache` currently carries full paint items (`Vec<PaintItem>`,
    /// sticky/scroller spans, and compiled SVG ops). Geometry-only layout solves
    /// set this to `false` so non-screenshot queries skip SVG/paint compilation;
    /// `/screenshot` (`band.rs`) and `text_geom` lazily upgrade against the
    /// cached `geometry_cache` on demand.
    #[cfg(feature = "screenshot")]
    pub(super) layout_paint_ready: std::cell::Cell<bool>,
    /// Bare-text ink extent `(width, height)` computed during the latest
    /// geometry-only or paint-enabled layout collect so `scrollHeight` and
    /// `text_ink_extent` work without collecting `Vec<PaintItem>`.
    #[cfg(feature = "screenshot")]
    pub(super) layout_text_ink_extent: std::cell::Cell<(f32, f32)>,
    /// Memoized taffy solve for the live DOM tree, keyed by the same epoch
    /// — the geometry half of a layout run (see `SolvedGeometry`). A
    /// paint-only style write (transform/opacity, everything a timeline
    /// seek lands) drops `layout_cache` but keeps this one: the solve
    /// provably ignores those properties, so the next run re-collects
    /// against the cached tree instead of re-solving the full page.
    ///
    /// The third slot is the paint-stripped cascade the solve was built
    /// from. A class or id write also keeps this cache; the next run
    /// reuses the solve only when that identity still matches, so a
    /// color class does not re-solve and a width class does.
    #[cfg(feature = "screenshot")]
    pub(super) geometry_cache: GeometryCache,
    /// Memoized layout run for an orphan subtree (a fabricated iframe
    /// document, obscura #976 family), keyed (epoch, subtree root, viewport
    /// w/h bits). Kept apart from `layout_cache` on purpose: a sub-run's
    /// rects answer in the iframe's OWN viewport (the iframe element's
    /// laid-out size on the host page, defaulting to the 300x150 box the
    /// fabricated windows publish), never the main page's.
    #[cfg(feature = "screenshot")]
    pub(super) iframe_layout_cache: IframeLayoutCache,
    /// Style-only cascade memo for the active fabricated iframe subtree root,
    /// keyed `(epoch, subtree root, vw bits, vh bits)`.
    #[cfg(feature = "screenshot")]
    pub(super) iframe_style_cache: IframeStyleCache,
    /// Cached 1-level iframe viewport measurements keyed by iframe root `NodeId`
    /// and stamped with `(host_layout_epoch, host_layout_rev, host_viewport)`.
    #[cfg(feature = "screenshot")]
    pub(super) iframe_vp_cache: IframeVpCache,
    /// Memoized `scroll-margin` / `scroll-padding` stylesheet presence stamps.
    #[cfg(feature = "screenshot")]
    pub(super) scroll_snap_css_cache: ScrollSnapCssCache,
    /// Per-document incremental layout session scaffolding (LRU cap 4 for iframes).
    #[cfg(feature = "screenshot")]
    pub(super) incremental_sessions:
        std::cell::RefCell<super::layout_run::incremental::IncrementalLayoutSessions>,
    /// Full taffy solves this state has run — a test probe, so the
    /// paint-only path can assert it stays flat across seeks.
    #[cfg(feature = "screenshot")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub solves: std::cell::Cell<u64>,
    /// Band paints this state has produced — a test probe, so the video
    /// pump's static-frame reuse can assert held frames skip the paint.
    #[cfg(feature = "screenshot")]
    #[cfg_attr(not(test), allow(dead_code))]
    pub band_paints: std::cell::Cell<u64>,
    /// External stylesheet bodies fetched at navigation (absolute URL →
    /// decoded CSS text). Joined into the cascade by [`layout_run_all`]
    /// and served to the JS side as `document.styleSheets` rule content.
    pub(crate) ext_sheets: Rc<std::cell::RefCell<diting_webidl::dom_core::VersionedExtSheets>>,
    pub(crate) web_fonts: std::cell::RefCell<super::fonts::WebFontRegistry>,
    /// Document-scoped script preloads (`<link rel="preload" as="script">` and
    /// already-fetched parser `<script src>` responses) keyed by
    /// `(absolute_url, ResourceType)` so `<link rel="preload" as="script">` and
    /// dynamic `<script src>` reuse the t=0 download (W3C Preload §3).
    pub(crate) document_script_preloads: std::cell::RefCell<
        std::collections::HashMap<(String, diting_net::ResourceType), DocumentScriptPreload>,
    >,
    /// Per-document `CSS.registerProperty` entries `(name, syntax, inherits, initial)`
    /// kept on the realm state so custom-property definitions never leak across
    /// navigations or concurrent realms through the thread-local cascade registry.
    pub(crate) registered_props: std::cell::RefCell<Vec<RegisteredPropEntry>>,
    /// Parsed-sheet memo for `layout_run_all`, keyed by the css_key (the
    /// collected css bytes + viewport + media identity — exactly the parse
    /// inputs). A layout run used to re-parse every stylesheet from text on
    /// each epoch bump; a page whose text mutates per animation frame (the
    /// Anubis PoW progress bar) then spent its whole budget in the parser
    /// while JS starved. Rules are cloned out (selector compile stays lazy),
    /// so a cache hit costs a Vec copy, not a re-parse.
    #[cfg(feature = "screenshot")]
    pub(super) sheet_parse_cache: std::cell::RefCell<Option<(u64, ParsedSheets)>>,
    #[cfg(feature = "screenshot")]
    pub(super) var_rules_cache: UnmodeledVarRulesCache,
    #[cfg(feature = "screenshot")]
    pub(super) shadow_sheet_parse_cache: std::cell::RefCell<BoundedShadowSheetCache>,
    /// Parsed stylesheet cache for fabricated iframe subtrees, keyed by
    /// `(css_bytes, viewport, media_type, media_overrides)` digest so repeated
    /// DOM mutations inside an iframe do not re-parse unchanged stylesheets.
    #[cfg(feature = "screenshot")]
    pub(super) iframe_sheet_parse_cache: std::cell::RefCell<Option<(u64, ParsedShadowSheet)>>,
    /// Merged light + shadow `@property` registry snapshot for the most recent
    /// cascade when shadow stylesheets declare `@property` rules.
    #[cfg(feature = "screenshot")]
    pub(super) effective_props_snap:
        std::cell::RefCell<Option<diting_css::props::RegistrySnapshot>>,
    #[cfg(feature = "screenshot")]
    pub(super) sheet_props_stamp: std::cell::Cell<Option<SheetPropsStamp>>,
    /// Real per-request timings backing
    /// `performance.getEntriesByType('resource')` (#126). Populated by the
    /// navigation pipeline (stylesheet + script fetches); the JS fetch/XHR
    /// shims add their own entries locally in the resource clock.
    pub(crate) resource_timings: Rc<std::cell::RefCell<Vec<ResourceTimingRecord>>>,
    pub(crate) pending_async_rt: std::sync::Arc<std::sync::Mutex<Vec<ResourceTimingRecord>>>,
    pub(crate) codecs: std::cell::RefCell<super::compression::CodecRegistry>,
    pub(crate) text_decoders:
        std::cell::RefCell<std::collections::HashMap<u32, diting_net::StreamTextDecoder>>,
    pub(crate) preflight_cache: std::sync::Arc<std::sync::Mutex<super::cors::CorsPreflightCache>>,
    pub(crate) http_cache: std::sync::Arc<diting_net::HttpCache>,
    pub(crate) basic_auth_store:
        std::sync::Arc<std::sync::Mutex<super::fetch_auth::BasicAuthStore>>,
    /// Viewport the layout pipeline should anchor the initial containing
    /// block to, published by the JS persona (`__diting_setPersona`) so
    /// getBoundingClientRect agrees with window.innerWidth/innerHeight.
    /// Defaults to the bootstrap's pre-persona 1920x1000.
    #[cfg(feature = "screenshot")]
    pub viewport: (f32, f32),
    /// Emulated media environment pushed via CDP `Emulation.setEmulatedMedia`
    /// (Playwright's `page.emulateMedia`): the media type + `prefers-*`
    /// overrides the @media cascade re-parses against — the Rust face of the
    /// JS `matchMedia` truth tables (two faces, one truth).
    #[cfg(feature = "screenshot")]
    pub(crate) media_type: diting_css::CssMediaType,
    #[cfg(feature = "screenshot")]
    pub(crate) media_overrides: diting_css::MediaOverrides,
    /// The root scroller's offset, mirrored from the bootstrap's
    /// scrollTop/scrollLeft setters (viewport roots only) so the CDP frame
    /// pump can paint the viewport band without re-serializing the DOM.
    /// Layout is scroll-blind, so this never feeds the layout cache.
    #[cfg(feature = "screenshot")]
    pub scroll_offset: (f32, f32),
    /// CSS animation clock in seconds. `None` = static render, which samples
    /// every animation at its end state (animated SVGs show the finished
    /// diagram, not the blank t=0 frame). When the video pump drives it, the
    /// sampler interpolates keyframes at that time. Sampled props are
    /// paint-only (opacity/transform/stroke-dashoffset), so advancing it only
    /// drops the paint caches, never the taffy solve (#395).
    #[cfg(feature = "screenshot")]
    pub(crate) css_time: Option<f64>,
    /// Live wall-clock CSS animation elapsed time (seconds) driven by
    /// `anim_lifecycle` while active `@keyframes` animations are running.
    #[cfg(feature = "screenshot")]
    pub(crate) live_css_time: std::cell::Cell<Option<f64>>,
    /// Sparse live WAAPI / `CSSTransition` `--*` custom-property overrides
    /// injected into the single Rust cascade pass so `var()` and inheritance
    /// resolve identically for animated and static custom properties.
    #[cfg(feature = "screenshot")]
    pub(crate) anim_custom_overrides:
        std::cell::RefCell<Option<std::sync::Arc<diting_layout::AnimCustomOverrides>>>,
    /// Max (delay + duration) over every element's computed `animation`,
    /// recomputed each layout run. The video pump uses it as the timeline
    /// extent for CSS-animated pages (no `__timelines` needed).
    #[cfg(feature = "screenshot")]
    pub css_extent: std::cell::Cell<f64>,
    /// Registered property transitions (CSS transitions batch): the JS
    /// face snapshots a tracked-property style write and registers one
    /// entry per (nid, property); a re-trigger on the same pair replaces
    /// the old entry. Sampled at the exit of compute_styles_timed.
    #[cfg(feature = "screenshot")]
    pub(crate) css_transitions: std::cell::RefCell<Vec<diting_css::CssTransition>>,
    /// Monotonic wall-clock start instant paired 1:1 with `css_transitions`.
    #[cfg(feature = "screenshot")]
    pub(crate) css_transition_live_starts: std::cell::RefCell<Vec<std::time::Instant>>,
    /// Layout invalidation revision: bumped wherever `layout_cache` is
    /// dropped. The DomTree epoch is a tree-shape stamp — attribute-level
    /// writes (style/class/attr) clear the cache without allocating nodes,
    /// so the epoch alone never sees them. Consumers deciding "did layout
    /// change" from the epoch (the screencast damage signature) must fold
    /// this rev in, or a style change freezes the cast while layout probes
    /// report fresh geometry (the AginxOS five-mutation report).
    #[cfg(feature = "screenshot")]
    pub layout_rev: std::cell::Cell<u64>,
    /// Style-only revision counter bumped on layout/style invalidations
    /// (`drop_layout`, `drop_paint_only`) but NOT on pure `<canvas>` pixel
    /// commits (`drop_canvas_paint`), so `scan_demanded_css_once` skips
    /// redundant whole-DOM style scans during canvas animation frames.
    #[cfg(feature = "screenshot")]
    pub css_style_rev: std::cell::Cell<u64>,
    /// True once `observer_geom_stamp` has been sampled in this realm so
    /// subsequent attribute writes keep bumping `layout_rev` even before a solve.
    #[cfg(feature = "screenshot")]
    pub(crate) geom_stamp_observed: std::cell::Cell<bool>,
    /// Process-wide generation stamp of this realm (#189). The tree epoch
    /// and `layout_rev` are per-realm counters that restart at 0 on every
    /// navigation, so two equally static documents can collide on
    /// (epoch, rev, scroll, viewport) — and every damage-signature consumer
    /// (the screencast pump's skip logic, the HTTP /screenshot frame cache)
    /// would then reuse the previous page's frame. This stamp never
    /// repeats within a process.
    #[cfg(feature = "screenshot")]
    pub realm_gen: std::cell::Cell<u64>,
    /// Attribute names referenced by attribute selectors in the last parsed
    /// rule pool, lowercased (obscura#983). Lets a write to a layout-inert
    /// attribute skip the layout-cache drop; `None` until the first layout
    /// run (no caches exist yet, so skipping is free either way).
    #[cfg(feature = "screenshot")]
    pub(crate) attr_selector_names: std::cell::RefCell<Option<std::collections::HashSet<String>>>,
    /// Absolute-URL → fetched image body, filled on demand by the CDP
    /// viewport capture / screencast pump so band paint renders real rasters
    /// instead of placeholders (the outerHTML re-render path pre-fetches;
    /// the live-tree path fills lazily). Bounded entry-wise; every insert
    /// also invalidates `layout_cache` (placeholder boxes vs real intrinsic
    /// sizes can reflow).
    #[cfg(feature = "screenshot")]
    pub(crate) image_bytes: std::cell::RefCell<HashMap<String, std::sync::Arc<Vec<u8>>>>,
    /// Insertion order for `image_bytes` (FIFO eviction at the entry cap —
    /// clearing wholesale would thrash pages with more images than the cap).
    #[cfg(feature = "screenshot")]
    pub(crate) image_order: std::cell::RefCell<std::collections::VecDeque<String>>,
    /// Persistent decoded image dimensions & RGBA8 pixel cache (32 MiB cap)
    /// reused across layout solves on the same page. Tier 1
    /// `release_layout_run_quiet` drops decoded RGBA8 pixel buffers while
    /// keeping lightweight dimensions warm; navigation and Tier 2
    /// `release_layout_quiet` clear both.
    #[cfg(feature = "screenshot")]
    pub(crate) image_decode_cache: diting_layout::PersistentImageCache,
    /// Canvas playback bitmaps (#210), keyed by the canvas element's nid.
    /// The 2D buffer lives in the JS realm, so the host pushes a snapshot in
    /// before it renders (`op_canvas_store`); `layout_collect_with_images`
    /// layers these over the solve's `<img>` map and the replaced-element
    /// branch paints them like any other bitmap. A store that changes pixels
    /// goes through `drop_paint_only` — canvas draw is a paint-only
    /// invalidation (geometry never moves), which also moves `layout_rev` so
    /// the damage signature lets the screencast/screenshot caches see it.
    #[cfg(feature = "screenshot")]
    pub canvas_images: std::cell::RefCell<HashMap<NodeId, diting_layout::DecodedImage>>,
    /// Sticky (v2): per-node scroll-dependent shift map ([dx, dy] in
    /// document space), memoized per (epoch, layout_rev, root scroll,
    /// viewport, scroll_gen) — scroll and viewport moves don't bump the
    /// epoch, layout_rev covers attr-level writes the epoch can't see (the
    /// same pairing as the screencast damage signature), and scroll_gen
    /// covers element-scroller writes, which bump neither. Cleared
    /// alongside the layout caches in drop_layout. See `sticky_shifts`.
    #[cfg(feature = "screenshot")]
    pub(crate) sticky_shift_cache: std::cell::RefCell<StickyShiftCache>,
    pub(crate) fetch_streams: RefCell<HashMap<u64, Arc<LiveFetchStream>>>,
    pub(crate) evicted_fetch_streams: RefCell<std::collections::VecDeque<u64>>,
    pub(crate) next_fetch_stream_id: std::cell::Cell<u64>,
    pub scrollbars_hidden: std::cell::Cell<bool>,
}

/// Source of `JsState::realm_gen` (#189): a fresh stamp per realm, never
/// reused within a process.
#[cfg(feature = "screenshot")]
static REALM_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl Default for JsState {
    fn default() -> Self {
        Self::new()
    }
}

/// A script-initiated request as a CDP-shaped network event. Static
/// navigation subresources go through Page::record_network_event; this is
/// the parallel channel for script-initiated requests, which run in the V8
/// op layer and would otherwise never surface as Network events (#406).
#[cfg_attr(not(test), allow(dead_code))] // tests assert every field; /network endpoint is the pending reader
#[derive(Debug, Clone)]
pub struct JsNetworkEvent {
    /// Matches the `fetch-{N}` id under which the body is stored, so CDP
    /// Network.getResponseBody resolves for the same request.
    pub request_id: String,
    pub url: String,
    pub method: String,
    pub status: u16,
    pub response_headers: HashMap<String, String>,
    /// The outbound header set of the final hop as the walk shaped it (#97):
    /// script customs (x-s, x-s-common …) plus the browser-default set the
    /// engine joined in. Lowercased. Failed rows leave it empty — a failure
    /// is often blocked before any wire (SSRF/CORS-refused at preflight).
    pub request_headers: HashMap<String, String>,
    pub body_size: usize,
    pub timestamp: f64,
    /// Why a `status: 0` entry never produced a servable response — SSRF
    /// block, CORS refusal, transport failure. Chrome DevTools annotates
    /// failed rows with the reason; without it a page whose API calls all
    /// die here reads as "never issued a request" (the taobao shop-SPA
    /// report chased exactly that ghost).
    pub error: Option<String>,
    /// What `error` was, as a value — `None` on a row that did not fail.
    pub failure: Option<diting_net::NetFailure>,
    /// Where the request actually landed when redirects carried it (#203);
    /// equal to `url` when it went straight through. `url` stays the
    /// REQUESTED address on both success and failure rows so a bounced
    /// submit can still be found by its original URL.
    pub final_url: String,
    /// Hops followed in order, each with the 3xx status (#203).
    pub redirects: Vec<diting_net::RedirectHop>,
    /// Request dispatch, unix seconds (#229). `timestamp` is response
    /// completion (walk return), so the pair reconstructs which request
    /// left first — completion order alone cannot.
    pub started: f64,
    /// Request body text (if non-empty) for `Network.getRequestPostData`.
    pub post_data: Option<String>,
}

/// A response body retained for `Network.getResponseBody`. Bodies are
/// classified with the Chromium DevTools policy (see
/// `diting_net::decode_devtools_body`): replacement-free text is stored as a
/// string (`base64_encoded = false`, declared-GBK pages included, matching
/// Chrome); opaque or undecodable bodies are stored base64.
#[derive(Debug, Clone)]
pub struct StoredNetworkResponseBody {
    pub body: String,
    pub base64_encoded: bool,
}

/// Compact internal storage for `JsState.network_response_bodies`: keeps
/// binary payloads as raw bytes (`1.0x`) instead of eagerly base64-encoding
/// (`1.33x`), encoding to base64 only if `get_network_response_body` is read.
#[derive(Debug, Clone)]
pub(crate) enum RetainedNetworkBody {
    Text(String),
    Binary(Vec<u8>),
}

impl RetainedNetworkBody {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Text(s) => s.len(),
            Self::Binary(b) => b.len(),
        }
    }

    pub(crate) fn to_stored(&self) -> StoredNetworkResponseBody {
        use base64::Engine as _;
        match self {
            Self::Text(s) => StoredNetworkResponseBody {
                body: s.clone(),
                base64_encoded: false,
            },
            Self::Binary(b) => StoredNetworkResponseBody {
                body: base64::engine::general_purpose::STANDARD.encode(b),
                base64_encoded: true,
            },
        }
    }

    pub(crate) fn into_stored(self) -> StoredNetworkResponseBody {
        use base64::Engine as _;
        match self {
            Self::Text(s) => StoredNetworkResponseBody {
                body: s,
                base64_encoded: false,
            },
            Self::Binary(b) => StoredNetworkResponseBody {
                body: base64::engine::general_purpose::STANDARD.encode(&b),
                base64_encoded: true,
            },
        }
    }
}

pub(crate) use diting_env::env_knobs::network_body_entry_limit as response_body_entry_limit;

/// Hard ceiling on a single JS fetch()/XHR response body (upstream #581).
/// Unlike the two limits above — which bound what is *retained* for CDP —
/// this one bounds the initial allocation itself: page JS can fetch() any
/// URL, so a server streaming gigabytes must fail as a network error
/// instead of OOMing the process (plus the UTF-8 and base64 copies that
/// follow the raw buffer). Bulk transfer is the streaming download layer's
/// job, not page fetch(). `0` disables the cap, matching the 0-disables
/// convention of the two limits above. Shared with the ES module loader
/// (obscura #849) so page-controlled remote code has one size policy.
pub(crate) fn fetch_body_byte_limit() -> usize {
    diting_net::response_body_byte_limit()
}

impl JsState {
    pub(crate) fn record_frame_report_meta(
        &self,
        frame_url: String,
        reporting_endpoints: String,
        report_to: String,
        status: u16,
    ) {
        const MAX_FRAME_REPORT_META: usize = 256;
        let mut map = self.frame_report_meta.borrow_mut();
        if map.len() >= MAX_FRAME_REPORT_META && !map.contains_key(&frame_url) {
            map.clear();
        }
        map.insert(frame_url, (reporting_endpoints, report_to, status));
    }

    pub(crate) fn take_frame_report_meta(&self, frame_url: &str) -> Option<(String, String, u16)> {
        self.frame_report_meta.borrow_mut().remove(frame_url)
    }

    pub(crate) fn adjust_skip_connect_csp(&self, push: bool) {
        let cur = self.skip_connect_csp_depth.get();
        self.skip_connect_csp_depth.set(if push {
            cur.saturating_add(1)
        } else {
            cur.saturating_sub(1)
        });
    }

    /// Record the page's layout posture without dropping a memo. `init_js`
    /// calls this on a realm that has not painted yet.
    pub(crate) fn adopt_layout_policy(&mut self, policy: crate::LayoutPolicy) {
        self.layout_policy = policy;
    }

    /// Change the posture and drop any memoized box tree so the next
    /// geometry read or paint follows it.
    pub(crate) fn set_layout_policy(&mut self, policy: crate::LayoutPolicy) {
        if self.layout_policy == policy {
            return;
        }
        self.layout_policy = policy;
        #[cfg(feature = "screenshot")]
        self.drop_layout();
    }

    pub(crate) fn set_disable_css(&mut self, disabled: bool) {
        self.disable_css = disabled;
    }

    pub(crate) fn set_scrollbars_hidden(&self, hidden: bool) {
        let prev = self.scrollbars_hidden.replace(hidden);
        #[cfg(feature = "screenshot")]
        if prev != hidden {
            self.drop_layout();
        }
        #[cfg(not(feature = "screenshot"))]
        let _ = prev;
    }

    /// Read `layout_rev` and arm `geom_stamp_observed` so subsequent connected
    /// attribute writes (e.g. style/class updates during video/screencast
    /// damage tracking) continue updating `layout_rev` even before a layout
    /// solve has run.
    #[cfg(feature = "screenshot")]
    #[inline]
    pub fn observe_layout_rev(&self) -> u64 {
        self.geom_stamp_observed.set(true);
        self.layout_rev.get()
    }

    /// True when any layout/style/geometry cache, solve, mock cascade, or
    /// geometry stamp observer has been activated on this realm. When `false`,
    /// pure-DOM mutations can skip `is_connected` walks and cache-drop writes.
    #[cfg(feature = "screenshot")]
    #[inline]
    pub(crate) fn has_layout_observers(&self) -> bool {
        self.solves.get() > 0
            || self.mock_cascade_done.get()
            || self.geom_stamp_observed.get()
            || self.layout_cache.borrow().is_some()
            || self.style_cache.borrow().is_some()
            || self.geometry_cache.borrow().is_some()
            || self.iframe_layout_cache.borrow().is_some()
            || self.iframe_style_cache.borrow().is_some()
            || !self.incremental_sessions.borrow().is_empty()
            || self.attr_selector_names.borrow().is_some()
    }

    #[cfg(feature = "screenshot")]
    fn invalidate_layout_caches_for_burst(&self) {
        let keep_for_burst = self.dom.as_ref().is_some_and(|d| d.len() > 600)
            && self
                .last_layout_solve_at
                .get()
                .is_some_and(|(t, cooldown, _)| t.elapsed() < cooldown);
        if keep_for_burst {
            if let Some((ref mut e, _)) = *self.layout_cache.borrow_mut() {
                *e = u64::MAX;
                self.layout_burst_borrowed.set(true);
            }
            if let Some((ref mut e, _)) = *self.style_cache.borrow_mut() {
                *e = u64::MAX;
                self.layout_burst_borrowed.set(true);
            }
        } else {
            *self.layout_cache.borrow_mut() = None;
            self.layout_paint_ready.set(false);
            self.layout_text_ink_extent.set((0.0, 0.0));
            *self.style_cache.borrow_mut() = None;
            self.layout_burst_borrowed.set(false);
        }
        *self.iframe_layout_cache.borrow_mut() = None;
        *self.iframe_style_cache.borrow_mut() = None;
    }

    /// Drop the memoized layout run and stamp the invalidation revision.
    /// Every cache-drop site must go through here — a bare cache drop hides
    /// the invalidation from epoch-keyed consumers like the screencast
    /// pump's damage signature.
    #[cfg(feature = "screenshot")]
    pub(crate) fn drop_layout(&self) {
        self.invalidate_layout_caches_for_burst();
        *self.geometry_cache.borrow_mut() = None;
        *self.sticky_shift_cache.borrow_mut() = None;
        self.iframe_vp_cache.borrow_mut().clear();
        self.layout_rev.set(self.layout_rev.get().wrapping_add(1));
        self.css_style_rev
            .set(self.css_style_rev.get().wrapping_add(1));
    }

    /// Effective CSS animation clock: explicit `set_css_time` wins over the
    /// live wall-clock animation driver.
    #[cfg(feature = "screenshot")]
    pub(crate) fn effective_css_time(&self) -> Option<f64> {
        self.css_time.or_else(|| self.live_css_time.get())
    }

    /// The paint-only invalidation (#395): a transform/opacity style write
    /// changes pixels but not geometry — the taffy solve provably ignores
    /// both (`to_taffy_style` maps only geometry families), so the solve
    /// cache survives and only the collected half re-runs. `layout_rev`
    /// still moves: the pixels DID change, and damage-signature consumers
    /// key on it.
    #[cfg(feature = "screenshot")]
    pub(crate) fn drop_paint_only(&self) {
        self.invalidate_layout_caches_for_burst();
        self.layout_rev.set(self.layout_rev.get().wrapping_add(1));
        self.css_style_rev
            .set(self.css_style_rev.get().wrapping_add(1));
    }

    /// Detached-node invalidation: a mutation on a node not connected to
    /// `dom.document()` cannot affect main-document layout, style, or paint,
    /// but may belong to a fabricated `_IframeDocument` orphan subtree. Clear
    /// only `iframe_layout_cache` (O(1)) and keep main-document caches warm.
    #[cfg(feature = "screenshot")]
    pub(crate) fn drop_iframe_layout(&self) {
        *self.iframe_layout_cache.borrow_mut() = None;
        *self.iframe_style_cache.borrow_mut() = None;
    }

    /// Canvas pixel-buffer commit invalidation: new RGBA pixels in a `<canvas>`
    /// never change CSS computed styles or Taffy box geometry, only rendered
    /// paint items. Keep geometry-only caches and style caches intact, and
    /// never invalidate main-document caches when an iframe `<canvas>` draws.
    #[cfg(feature = "screenshot")]
    pub(crate) fn drop_canvas_paint(&self, is_main_connected: bool) {
        self.layout_rev.set(self.layout_rev.get().wrapping_add(1));
        if is_main_connected {
            if self.layout_paint_ready.get() {
                self.layout_paint_ready.set(false);
                // Drop old paint items (releasing previous canvas pixel Arcs)
                // while keeping `styles_map` + `rects` warm so the next
                // `ensure_paint_layout_run` takes its lazy-collect fast path
                // with zero CSS re-cascade or Taffy re-solve.
                if let Some((_, run)) = self.layout_cache.borrow_mut().as_mut() {
                    run.3.clear();
                }
            }
        } else {
            let has_paint = self
                .iframe_layout_cache
                .borrow()
                .as_ref()
                .is_some_and(|e| e.4);
            if has_paint {
                *self.iframe_layout_cache.borrow_mut() = None;
            }
        }
    }

    /// #278 Tier 1 on-demand layout release: drop heavy per-run geometry,
    /// paint, computed-style, decoded RGBA8 image pixels, and XPath caches
    /// WITHOUT moving `layout_rev`, while keeping CSS parse (`sheet_parse_cache`,
    /// `var_rules_cache`, `shadow_sheet_parse_cache`), lightweight image
    /// dimensions (`image_decode_cache` dims), and selector-match/style-memo
    /// caches on `DomTree` warm. Prevents 1s background timers that read
    /// layout/style from thrashing full CSS re-parses and selector-index
    /// rebuilds every tick, while reclaiming per-run maps and up to 32 MiB of
    /// decoded pixel buffers immediately after commands/screenshots.
    #[cfg(feature = "screenshot")]
    pub fn release_layout_run_quiet(&self) {
        *self.layout_cache.borrow_mut() = None;
        self.layout_paint_ready.set(false);
        self.layout_text_ink_extent.set((0.0, 0.0));
        if let Some((t, _, _)) = self.last_layout_solve_at.get() {
            self.last_layout_solve_at
                .set(Some((t, std::time::Duration::ZERO, 0)));
        }
        self.layout_burst_borrowed.set(false);
        *self.geometry_cache.borrow_mut() = None;
        *self.style_cache.borrow_mut() = None;
        *self.iframe_layout_cache.borrow_mut() = None;
        *self.iframe_style_cache.borrow_mut() = None;
        self.iframe_vp_cache.borrow_mut().clear();
        self.incremental_sessions.borrow_mut().clear();
        *self.sticky_shift_cache.borrow_mut() = None;
        *self.xpath_snapshot_cache.borrow_mut() = None;
        self.image_decode_cache.clear_rgba();
    }

    /// #278 Tier 2 (full) on-demand layout release: clear all per-run caches
    /// via [`Self::release_layout_run_quiet`] plus parsed stylesheet caches
    /// and `DomTree` idle match/style-memo caches, WITHOUT moving the
    /// invalidation rev. A release changes no pixels — the next solve
    /// rebuilds byte-identical output from the same DOM and viewport — so
    /// damage-signature consumers (the band frame cache, #189) keep hitting
    /// across it.
    #[cfg(feature = "screenshot")]
    pub fn release_layout_quiet(&self) {
        self.release_layout_run_quiet();
        self.last_layout_solve_at.set(None);
        *self.sheet_parse_cache.borrow_mut() = None;
        *self.effective_props_snap.borrow_mut() = None;
        self.sheet_props_stamp.set(None);
        *self.var_rules_cache.borrow_mut() = None;
        self.web_fonts.borrow_mut().clear_parse_caches();
        self.image_decode_cache.clear();
        {
            let mut shadow_cache = self.shadow_sheet_parse_cache.borrow_mut();
            shadow_cache.clear();
            shadow_cache.shrink_to_fit();
        }
        *self.iframe_sheet_parse_cache.borrow_mut() = None;
        *self.scroll_snap_css_cache.borrow_mut() = (None, None);
        if let Some(dom) = self.dom.as_ref() {
            dom.clear_idle_caches();
        }
        super::layout_run::clear_thread_sheet_piece_cache();
    }

    /// Whether any Tier 1 per-run layout, geometry, style, decoded RGBA8 image,
    /// or XPath cache currently holds heap data that
    /// [`Self::release_layout_run_quiet`] can reclaim.
    #[cfg(feature = "screenshot")]
    pub fn has_layout_run_caches(&self) -> bool {
        self.layout_cache.borrow().is_some()
            || self.geometry_cache.borrow().is_some()
            || self.style_cache.borrow().is_some()
            || self.iframe_layout_cache.borrow().is_some()
            || self.iframe_style_cache.borrow().is_some()
            || !self.iframe_vp_cache.borrow().is_empty()
            || !self.incremental_sessions.borrow().is_empty()
            || self.sticky_shift_cache.borrow().is_some()
            || self.xpath_snapshot_cache.borrow().is_some()
            || self.image_decode_cache.has_rgba()
    }

    /// Whether any Tier 2 stylesheet-parse cache currently holds heap data
    /// that [`Self::release_layout_quiet`] can reclaim after deep quiet.
    #[cfg(feature = "screenshot")]
    pub fn has_layout_parse_caches(&self) -> bool {
        self.sheet_parse_cache.borrow().is_some()
            || self.var_rules_cache.borrow().is_some()
            || !self.shadow_sheet_parse_cache.borrow().is_empty()
            || self.iframe_sheet_parse_cache.borrow().is_some()
            || self.web_fonts.borrow().has_parse_caches()
            || !self.image_decode_cache.is_empty()
    }

    /// Whether a layout or style solve ran within `within`, even if a
    /// subsequent DOM mutation or Tier 1 release already dropped the per-run
    /// caches. Used by the session actor's Tier 2 deep-quiet guard.
    #[cfg(feature = "screenshot")]
    pub fn has_recent_layout_solve(&self, within: std::time::Duration) -> bool {
        self.last_layout_solve_at
            .get()
            .is_some_and(|(t, _, _)| t.elapsed() < within)
    }

    /// Whether any memoized layout, style, parse, or XPath cache currently
    /// holds heap data that [`Self::release_layout_quiet`] can reclaim.
    #[cfg(feature = "screenshot")]
    pub fn has_layout_caches(&self) -> bool {
        self.has_layout_run_caches() || self.has_layout_parse_caches()
    }

    pub(crate) fn realm_shared_handles(&self) -> diting_webidl::RealmSharedHandles {
        diting_webidl::RealmSharedHandles {
            document: Rc::clone(&self.document),
            current_script: Rc::clone(&self.current_script),
            resource_timings: Rc::clone(&self.resource_timings),
            pending_async_rt: std::sync::Arc::clone(&self.pending_async_rt),
            script_ctx: Rc::clone(&self.script_ctx),
            has_css_transitions: Rc::clone(&self.has_css_transitions),
        }
    }

    pub fn new() -> Self {
        let dom_core = Rc::new(diting_webidl::DomCore::new());
        let ext_sheets = Rc::clone(&dom_core.ext_sheets);
        let sheet_link_claims = Rc::clone(&dom_core.sheet_link_claims);
        JsState {
            dom: None,
            document: crate::Document::new(),
            blocked_urls: Vec::new(),
            csp: std::rc::Rc::new(std::cell::RefCell::new(
                crate::security::CspPolicyList::default(),
            )),
            csp_report_only_headers: std::cell::RefCell::new(Default::default()),
            frame_report_meta: std::cell::RefCell::new(HashMap::new()),
            skip_connect_csp_depth: std::cell::Cell::new(0),
            bypass_service_worker: std::cell::Cell::new(false),
            cache_disabled: std::cell::Cell::new(false),
            sw_registrations: std::cell::RefCell::new(Vec::new()),
            cookie_jar: None,
            http_client: None,
            pending_navigation: None,
            pending_history_jump: None,
            intercept_tx: None,
            intercept_enabled: false,
            pending_console_calls: Vec::new(),
            pending_write_nav: std::cell::Cell::new(false),
            dom_core,
            dialog_accept: false,
            dialog_prompt_text: None,
            dialog_intercept: None,
            storage_partition: None,
            write_stream: std::cell::RefCell::new(None),
            xpath_snapshot_cache: std::cell::RefCell::new(None),
            sheet_link_claims,
            script_async_cleared: RefCell::new(HashSet::new()),
            script_iorder: RefCell::new(std::collections::VecDeque::new()),
            script_iorder_ready: RefCell::new(HashSet::new()),
            current_script: Rc::new(RefCell::new(0)),
            script_ctx: Rc::new(RefCell::new(diting_webidl::ScriptCtxRegistry::default())),
            has_css_transitions: Rc::new(std::cell::Cell::new(false)),
            import_map: Rc::new(RefCell::new(crate::import_map::ImportMap::default())),

            dynamic_script_fetches: std::cell::Cell::new(0),
            callbacks: None,
            network_response_bodies: std::collections::HashMap::new(),
            network_response_body_order: std::collections::VecDeque::new(),
            network_response_body_bytes: 0,
            network_response_body_counter: 0,
            cdp_network_enabled: false,
            js_network_events: std::collections::VecDeque::new(),
            ws_registry: Default::default(),
            sse_registry: Default::default(),
            fetch_streams: RefCell::new(HashMap::new()),
            evicted_fetch_streams: RefCell::new(std::collections::VecDeque::new()),
            next_fetch_stream_id: std::cell::Cell::new(1),
            scrollbars_hidden: std::cell::Cell::new(false),
            layout_policy: crate::LayoutPolicy::OnDemand,
            disable_css: false,
            #[cfg(feature = "screenshot")]
            style_cache: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            mock_cascade_done: std::cell::Cell::new(false),
            #[cfg(feature = "screenshot")]
            last_layout_solve_at: std::cell::Cell::new(None),
            #[cfg(feature = "screenshot")]
            layout_burst_borrowed: std::cell::Cell::new(false),
            // Memoized diting-layout rects for the live DOM tree, keyed by
            // the tree's epoch (see DomTree::epoch). Filled on the first
            // `layout_rect` op after each mutation; backs getBoundingClientRect.
            #[cfg(feature = "screenshot")]
            layout_cache: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            layout_paint_ready: std::cell::Cell::new(false),
            #[cfg(feature = "screenshot")]
            layout_text_ink_extent: std::cell::Cell::new((0.0, 0.0)),
            #[cfg(feature = "screenshot")]
            geometry_cache: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            iframe_layout_cache: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            iframe_style_cache: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            iframe_vp_cache: std::cell::RefCell::new(rustc_hash::FxHashMap::default()),
            #[cfg(feature = "screenshot")]
            scroll_snap_css_cache: std::cell::RefCell::new((None, None)),
            #[cfg(feature = "screenshot")]
            incremental_sessions: std::cell::RefCell::new(
                super::layout_run::incremental::IncrementalLayoutSessions::default(),
            ),
            #[cfg(feature = "screenshot")]
            solves: std::cell::Cell::new(0),
            #[cfg(feature = "screenshot")]
            band_paints: std::cell::Cell::new(0),
            #[cfg(feature = "screenshot")]
            viewport: (1920.0, 1000.0),
            #[cfg(feature = "screenshot")]
            media_type: diting_css::CssMediaType::Screen,
            #[cfg(feature = "screenshot")]
            media_overrides: diting_css::MediaOverrides::default(),
            #[cfg(feature = "screenshot")]
            scroll_offset: (0.0, 0.0),
            #[cfg(feature = "screenshot")]
            sticky_shift_cache: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            css_time: None,
            #[cfg(feature = "screenshot")]
            live_css_time: std::cell::Cell::new(None),
            #[cfg(feature = "screenshot")]
            anim_custom_overrides: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            css_extent: std::cell::Cell::new(0.0),
            #[cfg(feature = "screenshot")]
            css_transitions: std::cell::RefCell::new(Vec::new()),
            #[cfg(feature = "screenshot")]
            css_transition_live_starts: std::cell::RefCell::new(Vec::new()),
            #[cfg(feature = "screenshot")]
            layout_rev: std::cell::Cell::new(0),
            #[cfg(feature = "screenshot")]
            css_style_rev: std::cell::Cell::new(0),
            #[cfg(feature = "screenshot")]
            geom_stamp_observed: std::cell::Cell::new(false),
            #[cfg(feature = "screenshot")]
            realm_gen: std::cell::Cell::new(
                REALM_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            ),
            #[cfg(feature = "screenshot")]
            attr_selector_names: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            image_bytes: std::cell::RefCell::new(HashMap::new()),
            #[cfg(feature = "screenshot")]
            image_order: std::cell::RefCell::new(std::collections::VecDeque::new()),
            #[cfg(feature = "screenshot")]
            image_decode_cache: diting_layout::PersistentImageCache::new(),
            #[cfg(feature = "screenshot")]
            canvas_images: std::cell::RefCell::new(HashMap::new()),
            // External stylesheet bodies fetched at navigation, keyed by
            // absolute URL. The layout run joins them with the live <style>
            // blocks in document order — without this table an author sheet
            // that arrives over <link> never reaches the cascade, so
            // getComputedStyle answers initial values and every rect-based
            // consumer (gBCR, elementFromPoint) sees unstyled geometry.
            ext_sheets,
            web_fonts: std::cell::RefCell::new(super::fonts::WebFontRegistry::new()),
            document_script_preloads: std::cell::RefCell::new(std::collections::HashMap::new()),
            registered_props: std::cell::RefCell::new(Vec::new()),
            #[cfg(feature = "screenshot")]
            sheet_parse_cache: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            var_rules_cache: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            shadow_sheet_parse_cache: std::cell::RefCell::new(BoundedShadowSheetCache::default()),
            #[cfg(feature = "screenshot")]
            iframe_sheet_parse_cache: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            effective_props_snap: std::cell::RefCell::new(None),
            #[cfg(feature = "screenshot")]
            sheet_props_stamp: std::cell::Cell::new(None),
            resource_timings: Rc::new(std::cell::RefCell::new(Vec::new())),
            pending_async_rt: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            codecs: std::cell::RefCell::new(super::compression::CodecRegistry::default()),
            text_decoders: std::cell::RefCell::new(std::collections::HashMap::new()),
            preflight_cache: std::sync::Arc::new(std::sync::Mutex::new(
                super::cors::CorsPreflightCache::default(),
            )),
            http_cache: std::sync::Arc::new(diting_net::HttpCache::for_session()),
            basic_auth_store: std::sync::Arc::new(std::sync::Mutex::new(
                super::fetch_auth::BasicAuthStore::default(),
            )),
        }
    }

    /// Push a script-initiated network event with O(1) ring-buffer eviction at
    /// `MAX_JS_NETWORK_EVENTS` (4096).
    pub(crate) fn push_js_network_event(&mut self, ev: JsNetworkEvent) {
        const MAX_JS_NETWORK_EVENTS: usize = 4096;
        while self.js_network_events.len() >= MAX_JS_NETWORK_EVENTS {
            self.js_network_events.pop_front();
        }
        self.js_network_events.push_back(ev);
    }
}

pub type SharedState = Rc<RefCell<JsState>>;

#[cfg(test)]
mod tests {
    use super::JsState;

    #[test]
    fn frame_report_meta_is_session_isolated_and_bounded() {
        let a = JsState::new();
        let b = JsState::new();
        a.record_frame_report_meta(
            "https://frame.test/1".into(),
            "default=\"https://r.test\"".into(),
            "grp".into(),
            403,
        );
        assert!(b.take_frame_report_meta("https://frame.test/1").is_none());
        assert_eq!(
            a.take_frame_report_meta("https://frame.test/1"),
            Some((
                "default=\"https://r.test\"".to_string(),
                "grp".to_string(),
                403
            ))
        );
        assert!(a.take_frame_report_meta("https://frame.test/1").is_none());

        for i in 0..300usize {
            a.record_frame_report_meta(
                format!("https://frame.test/{i}"),
                "ep".into(),
                "".into(),
                200,
            );
        }
        assert!(a.frame_report_meta.borrow().len() <= 256);
    }

    #[test]
    fn skip_connect_csp_depth_is_session_isolated() {
        let a = JsState::new();
        let b = JsState::new();
        a.adjust_skip_connect_csp(true);
        assert_eq!(a.skip_connect_csp_depth.get(), 1);
        assert_eq!(b.skip_connect_csp_depth.get(), 0);
        a.adjust_skip_connect_csp(false);
        assert_eq!(a.skip_connect_csp_depth.get(), 0);
        a.adjust_skip_connect_csp(false);
        assert_eq!(a.skip_connect_csp_depth.get(), 0);
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn two_tier_release_splits_run_and_parse_caches_quietly() {
        let dom = diting_dom::parse_html(
            "<html><head><style>.box{width:40px;color:red}</style></head>\
             <body><div id='b' class='box'>hi</div></body></html>",
        );
        let mut gs = JsState {
            layout_policy: crate::LayoutPolicy::OnDemand,
            disable_css: false,
            ..Default::default()
        };
        let b = dom.query_selector("#b").unwrap().unwrap();
        let epoch = dom.layout_epoch();
        gs.dom = Some(dom);

        {
            let dom = gs.dom.as_ref().unwrap();
            crate::ops::layout_run::ensure_layout_run(&gs, dom, epoch);
            // Seed a DomTree idle style_memo sentinel after the incremental run
            // (which clears stale legacy digests and stores its own StyleTree
            // in `incremental_sessions`) so we verify Tier 1 keeps DomTree idle
            // caches warm while Tier 2 reclaims them.
            dom.set_style_memo(Box::new(1u8));
        }
        assert!(gs.has_layout_run_caches());
        assert!(gs.has_layout_parse_caches());
        assert!(gs.has_layout_caches());
        assert!(gs.has_recent_layout_solve(std::time::Duration::from_secs(5)));

        let rev_before = gs.layout_rev.get();
        gs.release_layout_run_quiet();
        assert_eq!(
            gs.layout_rev.get(),
            rev_before,
            "Tier 1 release must be rev-quiet"
        );
        assert!(
            !gs.has_layout_run_caches(),
            "Tier 1 must drop heavy per-run layout/geometry/style caches"
        );
        assert!(
            gs.has_layout_parse_caches(),
            "Tier 1 must keep stylesheet parse caches warm"
        );
        assert!(gs.has_layout_caches());
        assert!(
            gs.has_recent_layout_solve(std::time::Duration::from_secs(5)),
            "Tier 1 must preserve last solve timestamp for Tier 2 deep-quiet guard"
        );
        // DomTree style_memo survives Tier 1 so repeat cascades stay warm.
        {
            let dom = gs.dom.as_ref().unwrap();
            let memo = dom.take_style_memo();
            assert!(
                memo.is_some(),
                "Tier 1 must preserve DomTree style_memo for active layout timers"
            );
            if let Some(m) = memo {
                dom.set_style_memo(m);
            }
            // Re-query style with warm parse caches, then run full Tier 2 release.
            crate::ops::layout_run::ensure_styles_needed(&gs, dom, epoch, Some(b));
        }
        assert!(gs.has_layout_run_caches());
        gs.release_layout_quiet();
        assert_eq!(
            gs.layout_rev.get(),
            rev_before,
            "Tier 2 release must also be rev-quiet"
        );
        assert!(!gs.has_layout_run_caches());
        assert!(!gs.has_layout_parse_caches());
        assert!(!gs.has_layout_caches());
        assert!(!gs.has_recent_layout_solve(std::time::Duration::from_secs(5)));
        assert!(
            gs.dom.as_ref().unwrap().take_style_memo().is_none(),
            "Tier 2 must clear DomTree idle caches"
        );
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn bounded_shadow_sheet_cache_enforces_lru_cap_32() {
        use super::{BoundedShadowSheetCache, SHADOW_SHEET_CACHE_CAP};
        let mut cache = BoundedShadowSheetCache::default();
        let mk = || {
            std::sync::Arc::new((
                Vec::new(),
                diting_css::KeyframesMap::default(),
                diting_css::props::RegistrySnapshot::default(),
            ))
        };
        for i in 0..(SHADOW_SHEET_CACHE_CAP as u64) {
            cache.insert(i, mk());
        }
        assert_eq!(cache.len(), SHADOW_SHEET_CACHE_CAP);
        // Touch key 0 so it becomes MRU and key 1 becomes LRU.
        assert!(cache.get(0).is_some());
        cache.insert(999, mk());
        assert_eq!(cache.len(), SHADOW_SHEET_CACHE_CAP);
        assert!(cache.get(0).is_some(), "MRU key 0 must stay cached");
        assert!(
            cache.get(1).is_none(),
            "LRU key 1 must be evicted at cap 32"
        );
        assert!(
            cache.get(999).is_some(),
            "newly inserted key must be present"
        );
    }
}
