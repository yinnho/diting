//! The session command protocol: [`SessionCommand`] (what the async side
//! sends down each session's channel) and the reply/response types that
//! cross back. Split from the session module root (ARCHITECTURE.md P2);
//! behavior unchanged.
use diting::diting_js::runtime::{EvalOutcome, RemoteObjectInfo};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::state::{ConsoleFilter, SessionError};

/// The reply an `EvalRemote`/`CallOn` carries: the settled outcome, the
/// pre-by-value info when an exception met `return_by_value`, and the
/// page-side drain (console calls, write-nav) the face projects outward.
pub type RemoteReply = oneshot::Sender<
    Result<
        (
            EvalOutcome,
            Option<RemoteObjectInfo>,
            Vec<(String, String, String)>,
            bool,
        ),
        String,
    >,
>;

/// A page-state pin an `Emulation.*` setter sends — every field already
/// read and checked on the face; the session thread only applies it.
pub enum EmulateOp {
    /// `Emulation.setEmulatedMedia`: `(prefers-color-scheme: dark)`-style
    /// features plus the media type.
    EmulatedMedia {
        features: Vec<(String, String)>,
        media: Option<String>,
    },
    /// `Emulation.setTouchEmulationEnabled`.
    TouchEmulation { enabled: bool, max_points: u32 },
    /// `Emulation.setTimezoneOverride`: `None` clears the pin.
    Timezone { timezone: Option<String> },
    /// `Emulation.setLocaleOverride`: `None` clears back to the persona.
    Locale { locale: Option<String> },
    /// `Emulation.setUserAgentOverride`.
    UserAgent {
        user_agent: String,
        accept_language: Option<String>,
        platform: Option<String>,
    },
    /// `Emulation.setDeviceMetricsOverride` — the viewport pin and the
    /// screen panel it sits on, both already checked.
    DeviceMetrics {
        width: f32,
        height: f32,
        mobile: bool,
        ratio: f64,
        panel: Option<(f32, f32)>,
        orientation: Option<(&'static str, i64)>,
    },
    /// `Emulation.clearDeviceMetricsOverride`.
    ClearDeviceMetrics,
    /// `Emulation.setScrollbarsHidden`.
    ScrollbarsHidden { hidden: bool },
}

/// The answer to [`SessionCommand::NavigateCdp`]: how the navigation
/// went, the request rows it filed, the console calls the load made,
/// and — when it failed — how. The console calls ride the reply because
/// the face must tell them after the new document's contexts are
/// announced; pushed on their own they would race ahead of the
/// announcement and be dropped for naming a context nobody knows.
pub type NavigateCdpReply = oneshot::Sender<
    Result<
        (
            Result<SessionNavResponse, String>,
            Vec<diting::diting_browser::page::NetworkEvent>,
            diting::diting_net::NetFailure,
            Vec<(String, String, String)>,
        ),
        String,
    >,
>;

/// Something the page did on its own, pushed to whoever subscribed — not
/// the answer to a command. The faces project it in their own words.
#[derive(Clone, Debug)]
pub enum SessionEvent {
    /// A console call: its level (`log`, `warn`, `error`, ...), text and
    /// the URL of the script that made it.
    Console {
        level: String,
        text: String,
        url: String,
    },
    /// A request the page filed: one finished row, which the faces tell
    /// as the request, its response and its end.
    Network(Box<diting::diting_browser::page::NetworkEvent>),
    /// The page followed a navigation it asked for itself (a link clicked,
    /// `location` assigned), outside any command.
    Navigated(Box<PageNavigation>),
    /// The page moved to another URL without loading a document: a route
    /// pushed or replaced, a fragment set, history stepped inside it.
    SameDocument { url: String, kind: SameDocumentKind },
    /// `document.write` rewrote the document: its DOMContentLoaded and
    /// load fire again, as a browser's do.
    WriteNav,
    /// A navigation answered at commit (`SessionNavResponse::parser_parked`)
    /// has since grafted its parser tail, run its scripts and reached
    /// DOMContentLoaded.
    ParserTailSettled {
        title: String,
        has_inflight_iframes: bool,
        has_pending_parser_media: bool,
    },
    /// Deferred parser-discovered media/image/track subresources finished
    /// loading on the page's `HttpClient` and fired `window` `load`.
    ParserMediaSettled,
    /// A navigation response captured as a file download (`Content-Disposition:
    /// attachment` or `<a download>`).
    Download(Box<diting::diting_browser::page::PageDownload>),
    /// Intercepted `<input type=file>` activation (`Page.fileChooserOpened`),
    /// drained natively from V8 right before command replies so input/eval
    /// commands never issue a second actor round-trip behind pending navigations.
    FileChooserOpened { mode: String, backend_node_id: i64 },
    /// Synchronization barrier so a CDP command can wait until `push.rs` has
    /// flushed all queued `SessionEvent`s to the client's outbox before sending
    /// the command's JSON-RPC response.
    Barrier(std::sync::Arc<std::sync::Mutex<Option<oneshot::Sender<()>>>>),
}

/// What moved the page within its document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameDocumentKind {
    /// Only the `#fragment` differs from where the page was.
    Fragment,
    /// The path or query changed: a route the page set through `history`.
    History,
}

/// How a navigation the page started went, with the request rows it filed
/// — claimed with it, so a face can tell them before the navigation.
#[derive(Clone, Debug)]
pub struct PageNavigation {
    /// Where the page is now; `None` when the navigation failed.
    pub landed: Option<(String, String)>,
    /// `(unreachable_url, error_text)` when an HTTP(S) navigation failed and
    /// committed `chrome-error://chromewebdata/`.
    pub error_doc: Option<(String, String)>,
    /// The page stepped through its session history, so a browser serves
    /// the document from where it was kept and requests nothing.
    pub history: bool,
    pub rows: Vec<diting::diting_browser::page::NetworkEvent>,
}

/// A `Page.*`/`Network.*` page-level op — fields already read and
/// checked on the face; the session thread applies them (the init-script
/// registry is the actor's own `cdp_init_scripts`).
pub enum PageOp {
    /// `Page.addScriptToEvaluateOnNewDocument`: register the source for
    /// every new document, and run it now when asked. The identifier is
    /// the face's — it is wire vocabulary.
    AddInitScript {
        identifier: String,
        source: String,
        run_immediately: bool,
    },
    /// `Page.removeScriptToEvaluateOnNewDocument`.
    RemoveInitScript {
        identifier: String,
    },
    /// `Network.setBlockedURLs`: the whole list replaces the old one.
    BlockedUrls {
        urls: Vec<String>,
    },
    /// `Network.setExtraHTTPHeaders`: the whole set replaces the old one.
    ExtraHeaders {
        headers: std::collections::HashMap<String, String>,
    },
    /// `Fetch.enable`/`disable`: arm or disarm the page's request
    /// interception channel. `Some` routes page fetches — document,
    /// script-loaded subresources — through the CDP bridge as
    /// `InterceptedRequest`s the bridge answers per request; `None`
    /// disarms and lets in-flight pauses fall through to the real request.
    FetchIntercept {
        tx: Option<tokio::sync::mpsc::Sender<diting::diting_net::InterceptedRequest>>,
    },
    /// Interactive CDP dialog interception: `Some` pauses `alert`/`confirm`/
    /// `prompt` and forwards a `DialogPause` to the CDP bridge; `None` restores
    /// instant policy answers.
    DialogIntercept {
        tx: Option<tokio::sync::mpsc::Sender<diting::diting_js::ops::DialogPause>>,
    },
    /// `Network.setCacheDisabled`: bypass the in-memory HTTP GET cache.
    CacheDisabled {
        disabled: bool,
    },
    /// `Network.clearBrowserCache`: clear both shared context HTTP cache and page memory cache.
    ClearCache,
    /// `Network.setBypassServiceWorker`: bypass active Service Worker fetch interception.
    BypassServiceWorker {
        bypass: bool,
    },
    /// `Security.setIgnoreCertificateErrors`: toggle TLS certificate verification.
    IgnoreCertErrors {
        ignore: bool,
    },
    Offline {
        offline: bool,
    },
    /// Enable parser-time image/media/track fetches for CDP Network observation.
    FetchParserMedia {
        enabled: bool,
    },
    /// `Page.setBypassCSP`: toggle CSP enforcement bypass on this page.
    BypassCsp {
        enabled: bool,
    },
    /// `Browser.setDownloadBehavior` / `Page.setDownloadBehavior`: toggle
    /// header-stage attachment/download body discard when policy is `"deny"`.
    DownloadDenied {
        denied: bool,
    },
    /// `Page.stopLoading`: cancel deferred parser-media `load` dispatch and
    /// transition `document.readyState` to `"complete"` without firing `load`.
    StopLoading,
    ResetNavigationHistory,
    CommitErrorDocument {
        unreachable_url: String,
        error_text: String,
    },
}

/// CDP `Network.*` / `Storage.*` cookie operations executed against the
/// session page's live `CookieJar`.
pub enum CdpCookieOp {
    /// `Network.getCookies` (`all: false`, optional `urls`) or
    /// `Network.getAllCookies` / `Storage.getCookies` (`all: true`).
    Get {
        urls: Option<Vec<String>>,
        all: bool,
    },
    /// `Network.setCookie`: inserts or updates one cookie and returns
    /// `{ "success": true }`.
    SetOne(diting::diting_net::cookies::CookieInfo),
    /// `Network.setCookies` / `Storage.setCookies`: inserts a batch.
    SetMany(Vec<diting::diting_net::cookies::CookieInfo>),
    /// `Network.deleteCookies`: removes matching cookies.
    Delete {
        name: String,
        url: Option<String>,
        domain: Option<String>,
        path: Option<String>,
    },
    /// `Network.clearBrowserCookies` / `Storage.clearCookies`.
    Clear,
}

/// A wire `objectId` as the face already read it — the parts Chrome's
/// reader took, never the spelling. The session thread asks the engine
/// what the pair names; wire tolerance stays on the face.
pub enum HandleParts {
    /// No id at all — Chrome's "Invalid remote object id".
    NoId,
    /// The realm and number Chrome's reader took (either may be empty),
    /// and whether the spelling passed the canonical check.
    Parts {
        realm: Option<i64>,
        number: Option<i64>,
        canonical: bool,
    },
}

/// Atomic, zero-JS-compile login-state capture returned by
/// [`SessionCommand::LoginSnapshot`] in a single actor round-trip.
#[derive(Debug, Clone)]
pub struct LoginSnapshotData {
    pub url: String,
    pub cookies: Vec<String>,
    pub cookies_v2: Vec<diting::diting_net::cookies::CookieInfo>,
    pub local_storage: std::collections::HashMap<String, String>,
    pub session_storage: std::collections::HashMap<String, String>,
    pub viewport: Option<(f32, f32, bool)>,
    pub dialog_policy: String,
    pub dialog_prompt_text: Option<String>,
}

/// Everything `Runtime.callFunctionOn`/`DOM.*` needs to run one remote
/// call — the declaration, the receiver and arguments as the wire spelled
/// them (the engine's own handle keys — the face canonicalizes nothing),
/// plus each id's [`HandleParts`] so the session thread can run Chrome's
/// dead-handle order without seeing a wire spelling.
pub struct CallOnRequest {
    pub declaration: String,
    pub object_id: Option<String>,
    pub arguments: Vec<Value>,
    /// The engine call's own by-value flag — DOM commands want the
    /// result serialized directly; `Runtime.callFunctionOn` leaves it
    /// false and settles by value afterwards instead.
    pub by_value: bool,
    pub await_promise: bool,
    pub return_by_value: bool,
    pub timeout_ms: Option<u64>,
    pub receiver: Option<HandleParts>,
    pub arg_ids: Vec<Option<HandleParts>>,
}

/// Result of a native input dispatch: `(result_value, console_calls, write_nav)`.
pub type NativeInputReply =
    oneshot::Sender<Result<(Value, Vec<(String, String, String)>, bool), String>>;

/// `(status, headers, body)` returned by `Network.loadNetworkResource`.
pub type LoadedNetworkResource = (u16, std::collections::HashMap<String, String>, Vec<u8>);

/// `(final_url, status, headers, body, network_event)` returned by `Page.getAppManifest`.
pub type LoadedManifestResource = (
    String,
    u16,
    std::collections::HashMap<String, String>,
    Vec<u8>,
    Option<diting::diting_browser::page::NetworkEvent>,
);

/// `(pause_tx, paused_flag)` returned when attaching the native V8 Inspector.
pub type InspectorHandle = (
    std::sync::mpsc::Sender<diting::diting_js::InspectorCommand>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
);

/// One real pointer waypoint supplied by a human takeover client (`/live`)
/// for `POST /session/:id/drag` so the session replays genuine hand motion
/// instead of discarding it for a synthetic path.
#[derive(Clone, Debug)]
pub struct DragWaypoint {
    pub x: f64,
    pub y: f64,
    pub delay_ms: u64,
}

/// Differential viewport frame payload returned by
/// [`SessionCommand::LiveFrameDiff`] for the `/session/:id/live/ws` human
/// takeover WebSocket stream.
#[cfg_attr(not(feature = "screenshot"), allow(dead_code))]
#[derive(Clone, Debug)]
pub struct LiveDiffPayload {
    pub unchanged: bool,
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub dirty_x: u32,
    pub dirty_y: u32,
    pub dirty_w: u32,
    pub dirty_h: u32,
    pub render_ms: u32,
    pub png: Vec<u8>,
    pub mobile: bool,
    pub challenge_active: bool,
    pub challenge_box: Option<[f32; 4]>,
}

pub enum SessionCommand {
    Navigate {
        url: String,
        wait_until: Option<diting::diting_browser::lifecycle::WaitUntil>,
        reply: oneshot::Sender<Result<SessionNavResponse, String>>,
    },
    /// The result of the navigation the session performed while it was
    /// created. The command itself navigates nowhere: it is ordered behind
    /// that create-time load, so a face such as CDP can wait for the first
    /// document and read its URL/title without issuing the same navigation
    /// a second time.
    InitialNavigation {
        reply: oneshot::Sender<Result<SessionNavResponse, String>>,
    },
    /// [`SessionCommand::Navigate`] for a face that has to tell the page's
    /// requests before it tells the navigation: the rows filed while it
    /// ran come back with the answer, claimed here so they are not pushed
    /// again.
    NavigateCdp {
        url: String,
        /// The face answers at commit and takes the rest of the load as
        /// [`SessionEvent::ParserTailSettled`] when a parser-blocking head
        /// script is still downloading.
        park: bool,
        reply: NavigateCdpReply,
    },
    /// [`SessionCommand::NavigateCdp`] carrying optional HTTP method, body,
    /// and initiating document URL (for popups and `<form target="_blank">`).
    NavigateCdpOpts {
        url: String,
        park: bool,
        method: Option<String>,
        body: Option<String>,
        initiator_url: Option<String>,
        reply: NavigateCdpReply,
    },
    /// [`SessionCommand::NavigateCdp`] for a step inside the session
    /// history (`Page.navigateToHistoryEntry`): the entry at `index` is
    /// navigated to, the cursor moves with it.
    NavigateHistoryCdp {
        index: usize,
        reply: NavigateCdpReply,
    },
    /// The session history as `Page.getNavigationHistory` reports it:
    /// the entry URLs in visit order and the cursor's position.
    NavigationHistory {
        reply: oneshot::Sender<Result<(Vec<String>, usize), String>>,
    },
    /// Load literal HTML as the page's content (local, free — no network,
    /// no page budget, no rate gate). Same load path as a navigation so
    /// DOM/JS state machinery treats it as a real page.
    SetContent {
        html: String,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    State {
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Structured interactive snapshot (role/name/ref JSON). Rebuilds the
    /// same element_map `/state` does so `ref=eN` works with Click/Input.
    Snapshot {
        reply: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    Click {
        index: usize,
        reply: oneshot::Sender<Result<SessionClickResponse, String>>,
    },
    Input {
        index: usize,
        text: String,
        /// events:"full" — per-character keydown/keypress/input/keyup cycle
        /// for strict keyboard listeners (keypress-submit login forms).
        full_events: bool,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    /// Programmatic file selection (Playwright setInputFiles semantics).
    /// Selector-addressed because file inputs are routinely hidden — the
    /// interactive index from State may not include them at all.
    SetFiles {
        /// None = feed the PENDING FILE CHOOSER (#239): the INPUT[type=file]
        /// the page most recently click()-ed (widget buttons arm it on
        /// click; the engine has no native picker).
        selector: Option<String>,
        files: Vec<Value>,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    Scroll {
        direction: ScrollDirection,
        amount: u32,
        reply: oneshot::Sender<Result<bool, String>>,
    },
    /// Targeted scroll with pixel deltas (`dx`/`dy`), optional coordinates
    /// `(x, y)`, or optional CSS `selector` (backwards-compatible superset of
    /// [`Self::Scroll`]).
    ScrollTarget {
        dx: f64,
        dy: f64,
        x: Option<f64>,
        y: Option<f64>,
        selector: Option<String>,
        direction: ScrollDirection,
        amount: u32,
        reply: oneshot::Sender<Result<bool, String>>,
    },
    Eval {
        script: String,
        /// Await budget for the script's promise, ms (default 5000, clamped
        /// 100..120000). Slow page-side work — uploads through the page's
        /// own fetch — legitimately outlives the default; without this the
        /// caller hit a silent `result: null` at the 5s mark (0.4.1 taobao
        /// report) instead of a truthable EVAL_TIMEOUT error.
        timeout_ms: Option<u64>,
        reply: oneshot::Sender<Result<Value, SessionError>>,
    },
    /// Host-privileged variant of [`Self::Eval`] for trusted internal CDP/MCP
    /// scripts only (never untrusted user/page expressions).
    EvalPrivileged {
        script: String,
        timeout_ms: Option<u64>,
        reply: oneshot::Sender<Result<Value, SessionError>>,
    },
    /// Replace the session's document-start preload group (empty = clear).
    /// Sources run before each new document's own scripts — including inline
    /// `<script>` tags — which is the only hook that beats pages whose
    /// signing layer captures `window.fetch`/XHR natives at parse time
    /// (issue #96: xhs's inline jsvmp). Applied immediately and re-applied
    /// before every navigation. Reply: `{"count": N}`.
    SetPreload {
        scripts: Vec<String>,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    /// Arm generic network-event match rules on this session (`POST /session/:id/net-watch`).
    SetNetWatch {
        rules: Value,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    /// Read (`drain=false`) or drain (`drain=true`) recorded net-watch hits.
    NetWatchHits {
        drain: bool,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    /// The session's current page URL — the cheap identity probe behind
    /// GET /sessions (State is a full indexed page walk, too heavy to
    /// fan out per listing entry).
    Url {
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Pin the viewport (width/height/mobile). None width/height keeps the
    /// current dimension (Chrome's setDeviceMetricsOverride semantics),
    /// both-None with mobile flips only the pointer persona.
    Viewport {
        width: Option<u32>,
        height: Option<u32>,
        mobile: bool,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    /// Export the session's cookies as a JSON string
    /// `{"url":...,"cookies":["name=value; Domain=...; Path=...; ...", ...]}`.
    /// Full Set-Cookie form so a clone opened on a sibling domain keeps its
    /// login state. Round-trips with `session_create`'s `cookies` field.
    Cookies {
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Metadata-only cookie read-back (#102):
    /// `{"url":...,"cookies":[{name,domain,path,secure,httpOnly,sameSite,
    /// expires,hostOnly}, ...]}` — which auth state exists, without a
    /// single cookie value leaving the server. The observability twin of
    /// `Cookies` (which exists to round-trip login state, values and all).
    CookieMeta {
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// The cookie mutation ring (#203): every observed write, replacement
    /// and expiry-delete, oldest first — each row carrying the source
    /// ("http" response Set-Cookie incl. redirect hops / "js" document.cookie
    /// write / "import" seeded state), the URL the write rode on, and the
    /// full metadata of what changed. No values, ever. The "who deleted
    /// unb/sn, which hop minted the SSO" answer.
    CookieTrace {
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Snapshot localStorage/sessionStorage for the page's current origin as
    /// `{"url","origin","local_storage":{k:v},"session_storage":{k:v}}`.
    /// Round-trips with `session_create`'s `storage` field to replay a
    /// logged-in session when cookies alone aren't enough.
    Storage {
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Recent console output (log/warn/error/...) from the page, ring-buffered
    /// (500 entries). Drained from the engine's console queue after every
    /// command, so output from clicks/evals/navigation alike shows up here.
    /// Read-only, so not recorded in the action log. The filter narrows what
    /// comes back; entries themselves are kept intact in the ring.
    Console {
        filter: ConsoleFilter,
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Inspect or flip the dialog policy for window.alert/confirm/prompt.
    /// action "list" reports the policy plus every level-"dialog" ring
    /// entry; "accept"/"dismiss" set it for subsequent dialogs (dialogs
    /// never block — they are auto-answered and logged). prompt_text sets
    /// what window.prompt returns once accepted; omitted keeps the current.
    Dialog {
        action: String,
        prompt_text: Option<String>,
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Click at viewport coordinates via the real mouse chain
    /// (pointerdown/mousedown → pointerup/mouseup → click on whatever
    /// elementFromPoint hits there). click_count 2 adds dblclick, 3+ sets
    /// detail — the shape canvas/map pages listen for.
    ClickXY {
        x: f64,
        y: f64,
        button: String,
        click_count: u32,
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Coordinate click/tap with optional explicit `touch` mode override
    /// (`Some(true)` forces touch tap, `Some(false)` forces mouse chain,
    /// `None` auto-selects touch when mobile viewport or touch emulation is active).
    ClickXYTouch {
        x: f64,
        y: f64,
        button: String,
        click_count: u32,
        touch: Option<bool>,
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Press at `from`, glide through `points` (when non-empty) or `steps`
    /// interpolated mousemove events (`delay_ms` between each), release at `to`
    /// — drags a marker/canvas/slider handle the way a real pointer would.
    Drag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        steps: u32,
        delay_ms: u64,
        /// Humanized trajectory (easing + wobble + timing jitter). `false`
        /// keeps the exact linear interpolation legacy callers/tests assert on.
        humanize: bool,
        /// Optional recorded pointer trajectory (e.g. from `/live` human drag).
        /// When non-empty, replayed verbatim (within wall-clock bounds) instead
        /// of synthesizing a curve between `from` and `to`.
        points: Vec<DragWaypoint>,
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Acknowledged by the session thread right before it exits. The closer
    /// waits on this to learn the thread actually stopped - without it, close
    /// replies ok while the thread is still pinned inside V8 (a runaway eval)
    /// and keeps burning CPU.
    Close { reply: oneshot::Sender<()> },
    /// Export the session's recorded action log as JSONL (one
    /// RecordedAction per line) — the raw material for replay scripts.
    Export {
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Snapshot the page's network request log (the sniffer surface). With
    /// `media_only`, the reply is `{"url","media":[{url,kind,status,mime,via}]}`
    /// — playback links extracted from requests the page actually issued
    /// (via "network"), merged with DOM-observed media-element and player
    /// iframe sources the engine never fetches (via "dom" candidates);
    /// otherwise `{"url","total","requests":[...]}` compact rows, plus an
    /// `xhr` array of background API responses when `include_bodies` is set
    /// (Scrapling's capture_xhr insight: the page's own API face is the
    /// clean structured read). `include_headers` adds each request's
    /// outbound header set to the rows (#97) — off by default, headers can
    /// carry tokens.
    Network {
        media_only: bool,
        include_bodies: bool,
        include_headers: bool,
        url_contains: Option<String>,
        body_max_chars: usize,
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Export the current page's traffic as a HAR 1.2 JSON document
    /// (retained response bodies included).
    Har {
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Render the session's CURRENT DOM state — mutations from clicks,
    /// inputs, evals included — to a PNG through the diting pipeline.
    /// Read-only, so not recorded in the action log. Width/height default
    /// to the session's live viewport (a session_viewport override shows up
    /// in the pixels). `dpr` (#185) rasterizes at device resolution — the
    /// bitmap comes back width·dpr tall·dpr with CSS geometry intact; a
    /// render-only knob, page JS still sees window.devicePixelRatio 1.
    /// Reply is a JSON string with image_base64.
    Screenshot {
        width: Option<u32>,
        height: Option<u32>,
        full_page: bool,
        selector: Option<String>,
        selector_all: bool,
        dpr: Option<f32>,
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Raw live RGBA capture for CDP `Page.captureScreenshot` and
    /// `Page.startScreencast` (zero intermediate PNG/base64 round-trips).
    #[cfg(feature = "screenshot")]
    CaptureRgba {
        full_page: bool,
        scale: f32,
        clip: Option<(f32, f32, f32, f32)>,
        reply: CaptureRgbaReply,
    },
    /// Render the session's live DOM to a real multi-page vector-text PDF via
    /// `diting_authoring::pages` (CDP `Page.printToPDF`).
    #[cfg(all(feature = "screenshot", feature = "authoring"))]
    PrintToPdf {
        paper_w_in: f64,
        paper_h_in: f64,
        margin_top: f64,
        margin_bottom: f64,
        margin_left: f64,
        margin_right: f64,
        scale: f64,
        page_ranges: String,
        reply: oneshot::Sender<Result<Result<Vec<u8>, PrintToPdfError>, String>>,
    },
    /// Poll until a CSS selector matches or a JS predicate turns truthy,
    /// driving the page's event loop between checks so async work (fetches,
    /// timers, promise chains) actually progresses — a plain sleep does not
    /// run page JS. Read-only, so not recorded in the action log. Reply is
    /// `{"matched":true,"elapsed_ms":N,"detail":{...}}`; timeout replies Err.
    Wait {
        selector: Option<String>,
        predicate: Option<String>,
        timeout_ms: u64,
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// One-call risk-control report: every anti-bot challenge the session's
    /// traffic hit, as structured rows (URL-shaped walls plus the
    /// 200-status MTop JSON bodies taobao's x5 answers with). Read-only, so
    /// not recorded in the action log. Reply is
    /// `{"url", "total", "events":[{url,method,status,kind,via}], "handoff"}`;
    /// `handoff` is present only when there is something to hand off.
    Challenges {
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// The decision-layer fact sheet (issue #73): classify where the
    /// session landed — challenge/captcha/login/empty/landed/unknown —
    /// from signals the engine already holds (current URL, risk-control
    /// rows, main-document status/size, console errors). Read-only, no
    /// page evals. Reply is the verdict.rs fact sheet:
    /// `{verdict, url, facts, signals, elapsed_ms[, account][, handoff]}`.
    Verdict {
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// A script run with the remote-object machinery behind it — the
    /// shape `Runtime.evaluate` needs and plain `Eval` cannot carry:
    /// the reply is the outcome itself (handle or value, exception
    /// beside it), and the by-value read already done. Wire wrapping —
    /// RemoteObject fields, exceptionDetails — is the face's.
    EvalRemote {
        script: String,
        await_promise: bool,
        return_by_value: bool,
        timeout_ms: Option<u64>,
        /// The settled outcome, plus — only when `return_by_value` met an
        /// exception — the info as it was before the by-value read, so the
        /// face can still show the thrown handle the way Chrome does. The
        /// last two are the page-side drain a CDP command owes its face:
        /// console calls (level, text, url) and whether a document.write
        /// asked for a load.
        reply: RemoteReply,
    },
    /// Host-privileged variant of [`Self::EvalRemote`] for trusted internal
    /// CDP bridge scripts (`DOM.*`, `CSS.*`, `Runtime.addBinding`, etc.).
    EvalRemotePrivileged {
        script: String,
        await_promise: bool,
        return_by_value: bool,
        timeout_ms: Option<u64>,
        reply: RemoteReply,
    },
    /// `Runtime.callFunctionOn` as an IR command: the declaration, the
    /// receiver and arguments as the wire spelled them (the engine's own
    /// handle keys — the face canonicalizes nothing), plus each id's
    /// [`HandleParts`] so the session thread can run Chrome's dead-handle
    /// order without seeing a wire spelling.
    CallOn {
        args: CallOnRequest,
        reply: RemoteReply,
    },
    /// Host-privileged variant of [`Self::CallOn`] for trusted internal CDP
    /// bridge scripts only.
    CallOnPrivileged {
        args: CallOnRequest,
        reply: RemoteReply,
    },
    /// `Runtime.releaseObject`: let a held handle go. The id crosses as
    /// the wire spelled it (the engine's own key) plus its
    /// [`HandleParts`] for the dead-handle check on the session thread.
    ReleaseObject {
        object_id: String,
        parts: HandleParts,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// An `Emulation.*` page-state pin — see [`EmulateOp`].
    Emulate {
        op: EmulateOp,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// The body a request's response left behind, by the request id the
    /// rows carry; `None` when the page kept none (too big, evicted, or
    /// not a request of this page).
    ResponseBody {
        request_id: String,
        reply: oneshot::Sender<
            Result<Option<diting::diting_browser::page::StoredResponseBody>, String>,
        >,
    },
    /// Fetch a parser-blocking body `<link rel="stylesheet">` via the page's
    /// real `HttpClient` (stealth TLS, cookies, proxy, extra headers) for
    /// `Page.setDocumentContent`.
    FetchBlockingStylesheet {
        url: String,
        reply: oneshot::Sender<Result<Option<String>, String>>,
    },
    /// Request body (POST/PUT/PATCH) kept for `Network.getRequestPostData`.
    RequestPostData {
        request_id: String,
        reply: oneshot::Sender<Result<Option<String>, String>>,
    },
    /// Fetch a URL through the page's HTTP client for `Network.loadNetworkResource`.
    LoadNetworkResource {
        url: String,
        reply: oneshot::Sender<Result<LoadedNetworkResource, String>>,
    },
    /// Fetch a Web App Manifest through the page's HTTP client and record a `Manifest` network row.
    LoadAppManifest {
        url: String,
        reply: oneshot::Sender<Result<LoadedManifestResource, String>>,
    },
    /// Attach the native V8 Inspector to the page's live isolate.
    AttachInspector {
        sink: diting::diting_js::NotificationSink,
        reply: oneshot::Sender<Result<InspectorHandle, String>>,
    },
    /// Dispatch a CDP JSON message into the native V8 Inspector session.
    V8Inspector {
        call_id: i32,
        message: String,
        reply: oneshot::Sender<Result<String, String>>,
    },
    /// Push this session's page events to `sink` from now on, whether or
    /// not a command is in flight. The subscription ends when the
    /// receiver is dropped.
    Subscribe {
        sink: mpsc::Sender<SessionEvent>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// A `Page.*`/`Network.*` page-level op — see [`PageOp`].
    Page {
        op: PageOp,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// Build or query the native WAI-ARIA accessibility tree in V8 (Wave L2).
    Accessibility {
        req: Box<diting::diting_js::runtime::AxRequest>,
        reply: oneshot::Sender<Result<diting::diting_js::runtime::AxResponse, String>>,
    },
    /// Unified single-stack native V8 input executor (Wave L3: CDP `Input.*`,
    /// WebDriver `click`/`clear`/`sendKeys`, Firecrawl actions).
    DispatchInput {
        op: Box<diting::diting_js::NativeInputOp>,
        timeout_ms: Option<u64>,
        reply: NativeInputReply,
    },
    /// Real-time native input op from the `/live` WebSocket takeover face
    /// (mouse down/move/up, touch, wheel, key, insertText).
    #[cfg_attr(not(feature = "screenshot"), allow(dead_code))]
    LiveInput {
        op: diting::diting_js::NativeInputOp,
        reply: oneshot::Sender<Result<(), String>>,
    },
    /// Differential viewport PNG capture for the `/live` WebSocket stream.
    /// Read-only / passive: watching a paused or dormant session never wakes it.
    #[cfg_attr(not(feature = "screenshot"), allow(dead_code))]
    LiveFrameDiff {
        reset: bool,
        reply: oneshot::Sender<Result<LiveDiffPayload, String>>,
    },
    /// `Page.getLayoutMetrics`: the raw metric numbers off the page;
    /// shaping them into Chrome's layout/visual/content triplet is the
    /// face's.
    PageMetrics {
        reply: oneshot::Sender<Result<Value, String>>,
    },
    /// CDP `Network.*` / `Storage.*` cookie jar operations.
    CdpCookies {
        op: CdpCookieOp,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    /// Rasterize a live `<iframe>` subdocument for `Page.captureScreenshot`.
    #[cfg(feature = "screenshot")]
    SubdocRaster {
        root_nid: u32,
        width: f32,
        height: f32,
        scale: f32,
        reply: SubdocRasterReply,
    },
    /// Atomic native login-state capture for snapshot persistence, account
    /// write-back, and session cloning (replaces 4 sequential RPCs and avoids
    /// V8 script compilation).
    LoginSnapshot {
        reply: oneshot::Sender<Result<LoginSnapshotData, String>>,
    },
    /// Dispatch a CDP `Runtime.evaluate` / `Runtime.callFunctionOn` expression
    /// directly onto a Dedicated Worker's independent `v8::Isolate` thread without
    /// blocking the owning Page's session actor.
    StartWorkerEval {
        wid: String,
        expr: String,
        is_call: bool,
        args_json: String,
        await_promise: bool,
        reply: oneshot::Sender<Result<oneshot::Receiver<Result<String, String>>, String>>,
    },
}

impl SessionCommand {
    /// Whether this command is a passive inspection read that neither mutates
    /// page state nor kicks off async page work. Passive reads clear any
    /// cancelled pump `host_wait`, but do NOT lift background timer throttling,
    /// reset the idle/shrink clock, arm a 1500ms post-command hot drain, or
    /// grant a `#66` full-speed probe window.
    pub(super) fn is_passive_read(&self) -> bool {
        if matches!(self, SessionCommand::LiveInput { .. }) {
            return false;
        }
        !self.should_persist_after_success()
            || matches!(
                self,
                SessionCommand::ReleaseObject { .. } | SessionCommand::Close { .. }
            )
    }

    /// Whether completing this command may have mutated login state (cookies,
    /// storage, URL, viewport, or dialog policy) and therefore warrants
    /// refreshing the persisted snapshot / account record. Pure inspection
    /// reads (`Network`, `Cookies`, `Storage`, `Console`, `Verdict`, etc.)
    /// skip the post-command persistence round-trip.
    pub(super) fn should_persist_after_success(&self) -> bool {
        match self {
            SessionCommand::State { .. }
            | SessionCommand::Snapshot { .. }
            | SessionCommand::Url { .. }
            | SessionCommand::Cookies { .. }
            | SessionCommand::CookieMeta { .. }
            | SessionCommand::CookieTrace { .. }
            | SessionCommand::Storage { .. }
            | SessionCommand::Console { .. }
            | SessionCommand::Export { .. }
            | SessionCommand::Network { .. }
            | SessionCommand::Har { .. }
            | SessionCommand::Screenshot { .. }
            | SessionCommand::LiveFrameDiff { .. }
            | SessionCommand::Challenges { .. }
            | SessionCommand::Verdict { .. }
            | SessionCommand::NavigationHistory { .. }
            | SessionCommand::PageMetrics { .. }
            | SessionCommand::ResponseBody { .. }
            | SessionCommand::RequestPostData { .. }
            | SessionCommand::NetWatchHits { .. }
            | SessionCommand::LoginSnapshot { .. } => false,
            SessionCommand::LiveInput { op, .. }
                if matches!(
                    op,
                    diting::diting_js::NativeInputOp::Mouse(diting::diting_js::NativeMouseEvent {
                        kind: diting::diting_js::NativeMouseKind::Move,
                        ..
                    }) | diting::diting_js::NativeInputOp::Touch {
                        kind: diting::diting_js::NativeTouchKind::Move,
                        ..
                    } | diting::diting_js::NativeInputOp::Wheel { .. }
                ) =>
            {
                false
            }
            #[cfg(feature = "screenshot")]
            SessionCommand::SubdocRaster { .. } | SessionCommand::CaptureRgba { .. } => false,
            #[cfg(all(feature = "screenshot", feature = "authoring"))]
            SessionCommand::PrintToPdf { .. } => false,
            SessionCommand::Dialog { action, .. } if action == "list" => false,
            _ => true,
        }
    }
}

#[cfg(feature = "screenshot")]
pub type CaptureRgbaReply = oneshot::Sender<Result<(u32, u32, Vec<u8>), String>>;

#[cfg(feature = "screenshot")]
pub type SubdocRasterReply = oneshot::Sender<Result<Option<(u32, u32, Vec<u8>)>, String>>;

/// Typed error returned by [`SessionCommand::PrintToPdf`] and
/// [`parse_pdf_page_ranges`] so the CDP face maps invalid page ranges (`-32602`)
/// and range-overflow refusals (`-32000`) identically to Chrome.
#[derive(Debug)]
pub enum PrintToPdfError {
    InvalidParams(String),
    Refused(String),
    #[cfg(all(feature = "screenshot", feature = "authoring"))]
    Failed(String),
}

/// Upper bound on comma-separated segments in a `pageRanges` spec.
pub const MAX_PAGE_RANGE_SEGMENTS: usize = 1024;

/// Parse a 1-based Chrome `pageRanges` specification (e.g. `"1-3, 5, 8-"`)
/// against `total_pages`, deduplicating in first-seen order.
pub fn parse_pdf_page_ranges(
    spec: &str,
    total_pages: usize,
) -> Result<Vec<usize>, PrintToPdfError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Ok((1..=total_pages).collect());
    }
    let mut pages = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (idx, part) in trimmed.split(',').enumerate() {
        if idx >= MAX_PAGE_RANGE_SEGMENTS {
            return Err(PrintToPdfError::InvalidParams(
                "Invalid page range".to_string(),
            ));
        }
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = part.split_once('-') {
            let start: usize = if start_s.trim().is_empty() {
                1
            } else {
                start_s
                    .trim()
                    .parse()
                    .map_err(|_| PrintToPdfError::InvalidParams("Invalid page range".to_string()))?
            };
            let end: usize = if end_s.trim().is_empty() {
                total_pages
            } else {
                end_s
                    .trim()
                    .parse()
                    .map_err(|_| PrintToPdfError::InvalidParams("Invalid page range".to_string()))?
            };
            if start == 0 || end < start {
                return Err(PrintToPdfError::InvalidParams(
                    "Invalid page range".to_string(),
                ));
            }
            if start > total_pages {
                return Err(PrintToPdfError::Refused(
                    "Page range exceeds page count".to_string(),
                ));
            }
            for p in start..=end.min(total_pages) {
                if seen.insert(p) {
                    pages.push(p);
                }
            }
        } else {
            let p: usize = part
                .parse()
                .map_err(|_| PrintToPdfError::InvalidParams("Invalid page range".to_string()))?;
            if p == 0 {
                return Err(PrintToPdfError::InvalidParams(
                    "Invalid page range".to_string(),
                ));
            }
            if p > total_pages {
                return Err(PrintToPdfError::Refused(
                    "Page range exceeds page count".to_string(),
                ));
            }
            if seen.insert(p) {
                pages.push(p);
            }
        }
    }
    if pages.is_empty() {
        return Err(PrintToPdfError::Refused(
            "Page range exceeds page count".to_string(),
        ));
    }
    Ok(pages)
}

#[derive(Debug, Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum ScrollDirection {
    Up,
    Down,
}

// ---------------------------------------------------------------------------
// Response types
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct SessionNavResponse {
    pub url: String,
    pub title: Option<String>,
    /// Short challenge tag ("punish") when the navigation itself landed on
    /// an anti-bot wall — risk-control pages answer like ordinary pages, so
    /// the flag is the machine-readable verdict. Absent when it didn't.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
    /// The HTTP redirect trail of this navigation (#102):
    /// `redirected_from[0]` is the URL you asked for, `url` is where the
    /// document came from — a login bounce, a parameter-error rewrite and
    /// a direct landing are distinguishable from the trail alone. Absent
    /// when the navigation involved no redirect.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub redirected_from: Vec<String>,
    /// Names of builtin document-start recipes applied for this
    /// navigation. Host auto-mount is off (platform policy lives in
    /// flow); this field stays for the wire shape and is empty unless
    /// a future opt-in remounts a recipe by host. User-set / recipe=
    /// preloads are not listed here.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub preloads: Vec<String>,
    /// A history jump that stayed inside the live document (pushState
    /// entry): no new document, so no new loader or contexts.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub same_document: bool,
    /// Same-document `history.pushState` / fragment move that already happened
    /// during the navigation's load turn (so `Page.navigatedWithinDocument` is
    /// emitted strictly after `Page.frameNavigated`, never racing ahead of it).
    #[serde(skip)]
    pub post_load_same_doc: Option<(String, SameDocumentKind)>,
    /// True when one or more child `<iframe>` subdocument fetches are still in
    /// flight at the end of `NavigateCdp` (e.g. paused under `Fetch.enable`),
    /// so the CDP bridge should defer `Page.loadEventFired` / `load` lifecycle
    /// until the subframe completes.
    #[serde(skip)]
    pub has_inflight_iframes: bool,
    /// True when parser-discovered media/image/track subresources were
    /// spawned on the page's background loader so `DOMContentLoaded` returns
    /// immediately and `Page.stopLoading` can cancel them cleanly.
    #[serde(skip)]
    pub has_pending_parser_media: bool,
    /// The navigation committed at a parser-blocking head script that is
    /// still downloading: the answer goes out now, the rest of the load
    /// follows as [`SessionEvent::ParserTailSettled`].
    #[serde(skip)]
    pub parser_parked: bool,
}

#[derive(Debug, Serialize)]
pub struct SessionClickResponse {
    pub url: String,
    pub clicked: bool,
    /// Why a click refused to fire (issue #46): one of `gone`/`detached`/
    /// `stale_ref`/`disabled`/`not_visible`/`covered_by`. Absent on success — a
    /// click that dispatched never lies about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Human-readable stale-ref or refusal explanation (e.g. which ref `eN`
    /// was expected and why it could not be interacted with).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Present with `reason: "covered_by"`: the element that would eat the
    /// real click (`<div id=… class=…>`), so the agent can dismiss it or
    /// click it instead of guessing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub covered_by: Option<String>,
    /// Post-click landed page text (body.innerText, capped), so the client
    /// can diff before/after in one response — same evidence contract as the
    /// stateless /click.
    pub text_after: Option<String>,
}

/// One live session, as reported by [`SessionManager::list`].
#[derive(Debug, Serialize)]
pub struct SessionListEntry {
    pub session_id: String,
    /// Seconds since the session last answered a command.
    pub idle_secs: u64,
    /// Idle budget left before auto-eviction. Absent for `keepalive`
    /// sessions, which never auto-evict.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in_secs: Option<u64>,
    /// True when the session is exempt from the idle reaper.
    pub keepalive: bool,
    /// Account name when this session runs as a named login identity
    /// (see account.rs); absent for anonymous sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// True when the login state is snapshotted and the session revives by
    /// the same id after eviction or restart.
    pub persistent: bool,
    /// Current known page URL: live entries read their actor-published
    /// `NavFrameShared` cache lock-free; dormant shells report their snapshot URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// True when this entry is a dormant shell — registered at boot without
    /// running page JS (hosted-incident 10-14); a working command revives
    /// it, read-only probes report [`SessionError::Dormant`].
    #[serde(default)]
    pub dormant: bool,
    /// OS thread name (`diting-iso-w<N>`) hosting this live session so native
    /// CPU samples map directly to the offending session without guessing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_thread: Option<String>,
    /// Active `SharedIsolate` realm id when known (non-zero).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realm_id: Option<u64>,
}
