//! Per-realm WebIDL state (`WebidlRealmState`) attached to `diting_runtime::Vm`
//! via [`diting_runtime::RealmAttachment`].
//!
//! Keeps a single fast thread-local mirror (`ACTIVE_WEBIDL_REALM`) swapped on
//! `ActiveRealmGuard::enter`/`Drop`, giving hot DOM/CSS/WebIDL callbacks
//! zero-`Rc`-clone, zero-vtable direct access to `DomTree`, `DomWrapperTable`,
//! `LayoutStyleHost`, and worker/worklet registries.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use diting_runtime::vm::{
    RealmAttachment, Vm, get_or_init_realm_attachment, realm_attachment_from_context,
    realm_attachment_from_scope,
};

use crate::arena::{ArenaHandle, NativeArena};
use crate::document::{Document, RealmSharedHandles, ResourceTimingRecord, ScriptCtxRegistry};
use crate::dom_core::DomCore;
use crate::dom_wrapper::DomWrapperTable;
use crate::layout_host::LayoutStyleHostHandle;
use crate::webidl::core::url_core::UrlComponents;
use crate::webidl::cssom::computed_style::ComputedStyleCache;
use crate::webidl::cssom::css_decl::CssDeclState;
use crate::webidl::dom::dom_tokens_life::DomTokenListState;
use crate::webidl::fetch::blob_form::BlobState;
use crate::webidl::fetch::form_data::{FormDataIterState, FormDataState};
use crate::webidl::fetch::headers_api::{HeadersIterState, HeadersState};
use crate::webidl::html::transfer_usp::{UrlSearchParamsState, UspIterState};
use crate::webidl::iframe::iframe_context::IframeContextRegistry;
use crate::webidl::worker::worker_module_v8::WorkerModuleRegistry;
use crate::webidl::worker::worklet::WorkletRegistry;

/// Active non-shadow `EventTarget.dispatchEvent` path entry for zero-allocation
/// lazy `Event.prototype.composedPath()` materialization (stored per-realm).
pub(crate) struct ActiveDispatchPathEntry {
    pub(crate) token: i32,
    pub(crate) first_override: Option<v8::Global<v8::Object>>,
    pub(crate) nids: Vec<i32>,
    pub(crate) append_global: bool,
    pub(crate) tail: Vec<v8::Global<v8::Object>>,
}

/// Cached parsed iframe URL for `iframe_loc_fast` (4-slot per-realm MRU).
pub(crate) struct CachedParsedUrl {
    pub(crate) raw: String,
    pub(crate) parsed: Option<UrlComponents>,
}

/// Cached form-control NID snapshot for `HTMLFormControlsCollection.namedItem`.
pub(crate) struct CtrlNidEntry {
    pub(crate) key: (u64, i32, u64, u64, i32, u32),
    pub(crate) nids: Vec<i32>,
}

#[derive(Default)]
pub(crate) struct CtrlNidCache {
    pub(crate) next: usize,
    pub(crate) entries: [Option<CtrlNidEntry>; 4],
}

/// All WebIDL/DOM per-realm state owned by one browsing-context `Vm`.
pub struct WebidlRealmState {
    pub(crate) dom_tree: RefCell<Option<diting_dom::DomTree>>,
    pub(crate) dom_core: RefCell<Rc<DomCore>>,
    pub(crate) layout_host: RefCell<Option<LayoutStyleHostHandle>>,
    pub(crate) document: RefCell<Rc<Document>>,
    pub(crate) current_script: RefCell<Rc<RefCell<u32>>>,
    pub(crate) resource_timings: RefCell<Rc<RefCell<Vec<ResourceTimingRecord>>>>,
    pub(crate) pending_async_rt:
        RefCell<std::sync::Arc<std::sync::Mutex<Vec<ResourceTimingRecord>>>>,
    pub(crate) script_ctx: RefCell<Rc<RefCell<ScriptCtxRegistry>>>,
    pub(crate) has_css_transitions: RefCell<Rc<Cell<bool>>>,
    pub active_css_anims: Rc<Cell<u32>>,
    pub raf_frame_ms: Cell<i32>,
    pub(crate) dom_wrappers: Rc<RefCell<DomWrapperTable>>,
    pub(crate) fast_ptrs: Rc<crate::dom_wrapper::IsolateFastPtrs>,
    pub(crate) headers: RefCell<NativeArena<HeadersState>>,
    pub(crate) headers_iters: RefCell<NativeArena<HeadersIterState>>,
    pub(crate) urls: RefCell<NativeArena<UrlComponents>>,
    pub(crate) url_search_params: RefCell<NativeArena<UrlSearchParamsState>>,
    pub(crate) usp_iters: RefCell<NativeArena<UspIterState>>,
    pub(crate) dom_token_lists: RefCell<NativeArena<DomTokenListState>>,
    pub(crate) blobs: RefCell<NativeArena<BlobState>>,
    pub(crate) form_datas: RefCell<NativeArena<FormDataState>>,
    pub(crate) form_data_iters: RefCell<NativeArena<FormDataIterState>>,
    pub(crate) css_decls: RefCell<NativeArena<CssDeclState>>,
    pub(crate) url_patterns: RefCell<NativeArena<diting_urlpattern::UrlPattern>>,
    pub(crate) cs_cache: RefCell<ComputedStyleCache>,
    pub(crate) font_face_seq: Cell<u64>,
    /// Native Rust event-loop readiness bit: `true` while `_mtQueue` has queued
    /// macrotasks pending direct execution in `Vm::poll` / `Vm::poll_event_loop`.
    pub(crate) native_mt_pending: Cell<bool>,
    /// Earliest pending timer deadline in Unix-epoch milliseconds (`f64::INFINITY`
    /// when `_timerHeap` is empty), driving a single reusable Tokio `Sleep` in
    /// the host reactor with zero `op_sleep` / JS `Promise` / patrol churn.
    pub(crate) native_timer_deadline_ms: Cell<f64>,
    /// When `true` (strict sub-500ms UI compositor / `ui-check` mode), `timer_wake`
    /// fires at most one due timer per `pump_native_turn_in` pass so each callback
    /// gets its own fresh watchdog window.
    pub(crate) single_timer_per_turn: Cell<bool>,
    /// True while inside `JsRuntime::pump_due_event_loop_once`, enabling single-timer
    /// slicing and per-turn `setInterval` coalescing.
    pub(crate) in_reactive_turn: Cell<bool>,
    /// Interval IDs that have already fired once during the active reactive turn.
    pub(crate) turn_fired_intervals: RefCell<std::collections::HashSet<i64>>,
    pub(crate) worker_modules: RefCell<Option<Rc<RefCell<WorkerModuleRegistry>>>>,
    pub(crate) worklets: RefCell<Option<Rc<RefCell<WorkletRegistry>>>>,
    pub(crate) iframe_contexts: RefCell<Option<Rc<RefCell<IframeContextRegistry>>>>,
    pub(crate) ce_registries:
        RefCell<crate::webidl::dom::custom_elements::ce_registry_store::CeRegistryStore>,
    pub(crate) sw_contexts: RefCell<std::collections::HashMap<String, v8::Global<v8::Context>>>,
    /// Weak handles tracking live `CompressionStream`/`DecompressionStream`
    /// wrappers so GC'd abandoned streams enqueue their `CodecRegistry` IDs
    /// into `dead_codec_ids` for reclamation on the next codec allocation.
    pub(crate) codec_weaks: Rc<RefCell<std::collections::HashMap<i32, v8::Weak<v8::Object>>>>,
    pub(crate) dead_codec_ids: Rc<RefCell<Vec<i32>>>,
    /// Nesting depth while executing inside a cross-origin or opaque-sandboxed
    /// child iframe context (`is_xo_or_sb`). When `> 0`, V8 codegen/Wasm
    /// callbacks deny attempts to compile code inside the parent/main realm.
    pub(crate) xo_child_depth: Cell<u32>,
    /// V8 `script_id`s compiled inside cross-origin or opaque-sandboxed child
    /// iframes so async microtasks, timers, and event listeners originating
    /// from an isolated child cannot invoke parent-realm `Function`/`eval`/Wasm
    /// after `exec_script_in_child` returns.
    pub(crate) xo_child_script_ids: RefCell<std::collections::HashSet<i32>>,
    /// True when the embedding page opted into `disable_css` (skip external
    /// `<link rel="stylesheet">` and `<style>@import</style>` / CSS URL fetches).
    pub(crate) disable_css: Cell<bool>,
    /// Fast O(1) Rust realm flags replacing repeated hot-path V8 `get_private` /
    /// property lookups in `getComputedStyle`, `dispatchEvent`, `new Event`, and
    /// timer macrotask depth accounting.
    pub(crate) has_before_event_listener: Cell<bool>,
    pub(crate) has_waapi_or_reg_props: Cell<bool>,
    /// True only when at least one live WAAPI / `CSSTransition` animation in
    /// `actx[5]` animates a `--*` custom property (O(1) gate for
    /// `sync_live_custom_anim_overrides`).
    pub(crate) has_live_custom_prop_anim: Cell<bool>,
    /// DOM `nid`s targeted by animations in `actx[5]` (O(1) gate for
    /// `sample_waapi_prop_inner` so non-animated elements skip scanning `live`).
    pub(crate) live_anim_nids: RefCell<std::collections::HashSet<i32>>,
    /// True if any live animation targets a non-DOM object without a `nid`.
    pub(crate) live_anim_has_non_nid: Cell<bool>,
    pub(crate) has_adopted_sheets: Cell<bool>,
    pub(crate) is_window_realm: Cell<i8>,
    pub(crate) anim_override_epoch: Cell<u64>,
    pub(crate) anim_in_flush: Cell<bool>,
    pub(crate) anim_custom_pushed: Cell<bool>,
    pub(crate) reg_sheet_checked_epoch: Cell<u64>,
    pub(crate) reg_sheet_has_any: Cell<bool>,
    pub(crate) cssom_anim_gen: Cell<u64>,
    pub(crate) mt_depth: Cell<f64>,
    pub(crate) perf_time_origin: Cell<f64>,
    pub(crate) perf_coi: Cell<bool>,
    pub(crate) perf_last_now: Cell<f64>,
    pub(crate) ev_is_trusted_getter: RefCell<Option<v8::Global<v8::Function>>>,
    /// Cached `ObjectTemplate` (`internal_field_count = 1`) for fast direct Rust
    /// `Event` / `MouseEvent` / `FocusEvent` API wrapper allocation without
    /// rebuilding a template on every `el.click()` / `focus()` / synthetic event.
    pub(crate) ev_api_tmpl: RefCell<Option<v8::Global<v8::ObjectTemplate>>>,
    /// Cached internalized `v8::String` keys for hot `Event` / `CustomEvent`
    /// construction: `[bubbles, cancelable, composed, detail, isTrusted]`.
    pub(crate) ev_init_keys: RefCell<Option<[v8::Global<v8::String>; 5]>>,
    pub(crate) has_stamped_incumbent: Cell<bool>,
    /// Cached `v8::Private` handles for hot Event/EventTarget paths:
    /// 0=`diting#ev-state`, 1=`diting#et-listeners`, 2=`diting#event-hooks`,
    /// 3=`diting#current-event`, 4=`diting#et-proto`.
    pub(crate) ev_priv_cache: RefCell<[Option<v8::Global<v8::Private>>; 5]>,
    /// Extra cached `v8::Private` handles for hot iframe/DOM/CSSOM/CSP paths
    /// (zero TLS, zero `StringTable::TryLookupKey`):
    /// 0=`diting#iframeBlocked`, 1=`diting#iframeWin`, 2=`diting#iframeWinProxy`,
    /// 3=`diting#classList`, 4=`diting#elStyle`, 5=`diting#iframeCssDeclProto`,
    /// 6=`diting#iframeHasCsp`, 7=`diting#frameOn`, 8=`diting#g:incumbentWindow`.
    pub(crate) ev_extra_privs: RefCell<[Option<v8::Global<v8::Private>>; 9]>,
    /// Cached internalized `v8::String` keys for `addEventListener` / `removeEventListener`
    /// options dictionaries: `[capture, once, passive, signal]`.
    pub(crate) ev_opts_keys: RefCell<Option<[v8::Global<v8::String>; 4]>>,
    /// Cached internalized `v8::String` keys for hot Event/Iframe dispatch paths:
    /// 0=`_ditingClickInProgress`, 1=`_domainSet`, 2=`navigator`,
    /// 3=`userActivation`, 4=`_hasBeenActive`, 5=`_isActive`,
    /// 6=`parent`, 7=`defaultView`, 8=`__windowOnHandlers`.
    pub(crate) ev_misc_keys: RefCell<Option<[v8::Global<v8::String>; 9]>>,
    /// Cached native-hooks flag (`-1`=unknown, `0`=custom JS hooks, `1`=native hooks)
    /// paired with the global object on which `hooks_set` registered them.
    pub(crate) ev_hooks_is_native: Cell<i8>,
    pub(crate) ev_hooks_global: RefCell<Option<v8::Global<v8::Object>>>,
    /// Cached `(global, EventTarget.prototype)` pair for `event_target::receiver`.
    pub(crate) ev_et_proto: RefCell<Option<(v8::Global<v8::Object>, v8::Global<v8::Value>)>>,
    /// Monotonic per-realm listener mutation epoch (zero TLS on hot `dispatchEvent`).
    pub(crate) listener_mut_epoch: Cell<u64>,
    /// Active non-shadow dispatch path stack + token cursor (zero TLS).
    pub(crate) active_dispatch_paths: RefCell<Vec<ActiveDispatchPathEntry>>,
    pub(crate) next_active_path_token: Cell<i32>,
    /// 1-slot per-realm cache for `doc_has_csp_cached` `(tree_id, struct_epoch, val)`.
    pub(crate) csp_flag_cache: Cell<(u64, u64, u8)>,
    /// 4-slot per-realm MRU parsed-URL cache for `iframe_loc_fast`.
    pub(crate) frame_loc_url_cache: RefCell<[Option<CachedParsedUrl>; 4]>,
    /// 4-slot per-realm form-control NID cache for `collections_static_nl`.
    pub(crate) ctrl_nid_cache: RefCell<CtrlNidCache>,
    /// Cached `CSSStyleDeclaration` shared `ObjectTemplate` arena handle + top prototype.
    pub(crate) css_decl_tmpl_handle: Cell<Option<ArenaHandle>>,
    pub(crate) css_decl_top_proto:
        RefCell<Option<(v8::Global<v8::Object>, v8::Global<v8::Object>)>>,
    /// Reusable per-realm scratch pools for DOM wrapper GC/demotion (zero TLS).
    pub(crate) demote_free_pool: RefCell<Vec<diting_dom::NodeId>>,
    pub(crate) checked_roots_pool: RefCell<crate::dom_wrapper::FxIntSet>,
    /// Per-NID bitset marking elements whose `PRIV_TRANS_LAST` before-change
    /// snapshot is already populated (O(1) fast-API bypass check).
    pub(crate) trans_snap_bits: RefCell<Vec<u64>>,
    /// Connected elements newly inserted in the current JS turn before
    /// `cb_anim_microtask_drain`, suppressing spurious spawn-turn transitions.
    pub(crate) trans_inserted_nids: RefCell<crate::dom_wrapper::FxIntSet>,
}

impl Default for WebidlRealmState {
    fn default() -> Self {
        Self::new()
    }
}

impl WebidlRealmState {
    /// Fast check for whether the active realm has any WAAPI animations or
    /// JS-registered custom properties that could dynamically override static
    /// computed styles (used by a11y precomputed style fast path).
    pub fn has_waapi_or_reg_props(&self) -> bool {
        self.has_waapi_or_reg_props.get()
    }

    /// O(1) count of currently running (non-paused, non-finished) CSS
    /// animations and transitions in this realm.
    pub fn active_css_anim_count(&self) -> u32 {
        self.active_css_anims.get()
    }

    /// True while any CSS animation or CSS transition is actively running in
    /// this realm (returns `false` once idle so static pages consume 0% CPU).
    pub fn has_active_css_animations(&self) -> bool {
        self.active_css_anims.get() > 0 || self.has_css_transitions.borrow().get()
    }

    pub(crate) fn has_trans_snap_bit(&self, nid: i32) -> bool {
        if nid < 0 {
            return false;
        }
        let u = nid as usize;
        let bits = self.trans_snap_bits.borrow();
        bits.get(u >> 6)
            .is_some_and(|w| (w & (1u64 << (u & 63))) != 0)
    }

    pub(crate) fn set_trans_snap_bit(&self, nid: i32, set: bool) {
        if nid < 0 {
            return;
        }
        let u = nid as usize;
        let word = u >> 6;
        let mask = 1u64 << (u & 63);
        let mut bits = self.trans_snap_bits.borrow_mut();
        if set {
            if bits.len() <= word {
                bits.resize(word + 1, 0);
            }
            bits[word] |= mask;
        } else if let Some(w) = bits.get_mut(word) {
            *w &= !mask;
        }
    }

    pub(crate) fn is_trans_inserted_this_turn(&self, nid: i32) -> bool {
        let s = self.trans_inserted_nids.borrow();
        !s.is_empty() && s.contains(&nid)
    }

    pub(crate) fn mark_trans_inserted_this_turn(&self, nid: i32) {
        if nid >= 0 {
            self.trans_inserted_nids.borrow_mut().insert(nid);
        }
    }

    pub(crate) fn clear_trans_inserted_this_turn(&self, nid: i32) {
        let mut s = self.trans_inserted_nids.borrow_mut();
        if !s.is_empty() {
            s.remove(&nid);
        }
    }

    pub(crate) fn clear_all_trans_inserted(&self) {
        let mut s = self.trans_inserted_nids.borrow_mut();
        if !s.is_empty() {
            s.clear();
        }
    }

    /// Current `requestAnimationFrame` cadence in milliseconds (default `8`).
    pub fn raf_frame_ms(&self) -> i32 {
        self.raf_frame_ms.get()
    }

    /// Configure the `requestAnimationFrame` cadence in milliseconds (clamped
    /// to `1..=1000`; default `8` preserves headless/WPT timing).
    pub fn set_raf_frame_ms(&self, ms: i32) {
        self.raf_frame_ms.set(ms.clamp(1, 1000));
    }

    pub fn new() -> Self {
        let shared = RealmSharedHandles::default();
        let dom_wrappers = DomWrapperTable::new();
        let fast_ptrs = Rc::clone(&dom_wrappers.fast_ptrs);
        Self {
            dom_tree: RefCell::new(None),
            dom_core: RefCell::new(Rc::new(DomCore::new())),
            layout_host: RefCell::new(None),
            document: RefCell::new(shared.document),
            current_script: RefCell::new(shared.current_script),
            resource_timings: RefCell::new(shared.resource_timings),
            pending_async_rt: RefCell::new(shared.pending_async_rt),
            script_ctx: RefCell::new(shared.script_ctx),
            has_css_transitions: RefCell::new(shared.has_css_transitions),
            active_css_anims: Rc::new(Cell::new(0)),
            raf_frame_ms: Cell::new(8),
            dom_wrappers: Rc::new(RefCell::new(dom_wrappers)),
            fast_ptrs,
            headers: RefCell::new(NativeArena::new()),
            headers_iters: RefCell::new(NativeArena::new()),
            urls: RefCell::new(NativeArena::new()),
            url_search_params: RefCell::new(NativeArena::new()),
            usp_iters: RefCell::new(NativeArena::new()),
            dom_token_lists: RefCell::new(NativeArena::new()),
            blobs: RefCell::new(NativeArena::new()),
            form_datas: RefCell::new(NativeArena::new()),
            form_data_iters: RefCell::new(NativeArena::new()),
            css_decls: RefCell::new(NativeArena::new()),
            url_patterns: RefCell::new(NativeArena::new()),
            cs_cache: RefCell::new(ComputedStyleCache::new()),
            font_face_seq: Cell::new(1),
            native_mt_pending: Cell::new(false),
            native_timer_deadline_ms: Cell::new(f64::INFINITY),
            single_timer_per_turn: Cell::new(false),
            in_reactive_turn: Cell::new(false),
            turn_fired_intervals: RefCell::new(std::collections::HashSet::new()),
            worker_modules: RefCell::new(None),
            worklets: RefCell::new(None),
            iframe_contexts: RefCell::new(None),
            ce_registries: RefCell::new(
                crate::webidl::dom::custom_elements::ce_registry_store::CeRegistryStore::new(),
            ),
            sw_contexts: RefCell::new(std::collections::HashMap::new()),
            codec_weaks: Rc::new(RefCell::new(std::collections::HashMap::new())),
            dead_codec_ids: Rc::new(RefCell::new(Vec::new())),
            xo_child_depth: Cell::new(0),
            xo_child_script_ids: RefCell::new(std::collections::HashSet::new()),
            disable_css: Cell::new(false),
            has_before_event_listener: Cell::new(false),
            has_waapi_or_reg_props: Cell::new(false),
            has_live_custom_prop_anim: Cell::new(false),
            live_anim_nids: RefCell::new(std::collections::HashSet::new()),
            live_anim_has_non_nid: Cell::new(false),
            has_adopted_sheets: Cell::new(false),
            is_window_realm: Cell::new(-1),
            anim_override_epoch: Cell::new(0),
            anim_in_flush: Cell::new(false),
            anim_custom_pushed: Cell::new(false),
            reg_sheet_checked_epoch: Cell::new(u64::MAX),
            reg_sheet_has_any: Cell::new(false),
            cssom_anim_gen: Cell::new(0),
            mt_depth: Cell::new(0.0),
            perf_time_origin: Cell::new(f64::NAN),
            perf_coi: Cell::new(false),
            perf_last_now: Cell::new(f64::NEG_INFINITY),
            ev_is_trusted_getter: RefCell::new(None),
            ev_api_tmpl: RefCell::new(None),
            ev_init_keys: RefCell::new(None),
            has_stamped_incumbent: Cell::new(false),
            ev_priv_cache: RefCell::new([const { None }; 5]),
            ev_extra_privs: RefCell::new([const { None }; 9]),
            ev_opts_keys: RefCell::new(None),
            ev_misc_keys: RefCell::new(None),
            ev_hooks_is_native: Cell::new(-1),
            ev_hooks_global: RefCell::new(None),
            ev_et_proto: RefCell::new(None),
            listener_mut_epoch: Cell::new(1),
            active_dispatch_paths: RefCell::new(Vec::new()),
            next_active_path_token: Cell::new(1),
            csp_flag_cache: Cell::new((0, 0, 0)),
            frame_loc_url_cache: RefCell::new([const { None }; 4]),
            ctrl_nid_cache: RefCell::new(CtrlNidCache::default()),
            css_decl_tmpl_handle: Cell::new(None),
            css_decl_top_proto: RefCell::new(None),
            demote_free_pool: RefCell::new(Vec::new()),
            checked_roots_pool: RefCell::new(crate::dom_wrapper::FxIntSet::default()),
            trans_snap_bits: RefCell::new(Vec::new()),
            trans_inserted_nids: RefCell::new(crate::dom_wrapper::FxIntSet::default()),
        }
    }

    pub fn set_dom_core(&self, core: Rc<DomCore>) {
        *self.dom_core.borrow_mut() = core;
    }

    pub fn set_layout_host(&self, host: LayoutStyleHostHandle) {
        *self.layout_host.borrow_mut() = Some(host);
    }

    pub fn set_dom_tree(&self, dom: Option<diting_dom::DomTree>) {
        *self.dom_tree.borrow_mut() = dom;
        self.trans_snap_bits.borrow_mut().clear();
        self.trans_inserted_nids.borrow_mut().clear();
    }

    pub fn set_document(&self, doc: Rc<Document>) {
        *self.document.borrow_mut() = doc;
    }

    pub fn set_shared(&self, h: RealmSharedHandles) {
        *self.document.borrow_mut() = h.document;
        *self.current_script.borrow_mut() = h.current_script;
        *self.resource_timings.borrow_mut() = h.resource_timings;
        *self.pending_async_rt.borrow_mut() = h.pending_async_rt;
        *self.script_ctx.borrow_mut() = h.script_ctx;
        *self.has_css_transitions.borrow_mut() = h.has_css_transitions;
    }

    fn clear_common(&self) {
        self.ce_registries.borrow_mut().clear();
        self.dom_wrappers.borrow_mut().clear();
        self.headers.borrow_mut().clear();
        self.headers_iters.borrow_mut().clear();
        self.urls.borrow_mut().clear();
        self.url_search_params.borrow_mut().clear();
        self.usp_iters.borrow_mut().clear();
        self.dom_token_lists.borrow_mut().clear();
        self.blobs.borrow_mut().clear();
        self.form_datas.borrow_mut().clear();
        self.form_data_iters.borrow_mut().clear();
        self.css_decls.borrow_mut().clear();
        self.url_patterns.borrow_mut().clear();
        self.codec_weaks.borrow_mut().clear();
        self.dead_codec_ids.borrow_mut().clear();
        self.cs_cache.borrow_mut().clear();
        self.xo_child_script_ids.borrow_mut().clear();
        self.native_mt_pending.set(false);
        self.native_timer_deadline_ms.set(f64::INFINITY);
        self.single_timer_per_turn.set(false);
        self.in_reactive_turn.set(false);
        self.turn_fired_intervals.borrow_mut().clear();
        self.has_before_event_listener.set(false);
        self.has_waapi_or_reg_props.set(false);
        self.has_live_custom_prop_anim.set(false);
        self.live_anim_nids.borrow_mut().clear();
        self.live_anim_has_non_nid.set(false);
        self.has_adopted_sheets.set(false);
        self.is_window_realm.set(-1);
        self.anim_override_epoch.set(0);
        self.anim_in_flush.set(false);
        self.anim_custom_pushed.set(false);
        self.reg_sheet_checked_epoch.set(u64::MAX);
        self.reg_sheet_has_any.set(false);
        self.cssom_anim_gen.set(0);
        self.mt_depth.set(0.0);
        self.perf_time_origin.set(f64::NAN);
        self.perf_coi.set(false);
        self.perf_last_now.set(f64::NEG_INFINITY);
        *self.ev_is_trusted_getter.borrow_mut() = None;
        *self.ev_api_tmpl.borrow_mut() = None;
        *self.ev_init_keys.borrow_mut() = None;
        self.has_stamped_incumbent.set(false);
        *self.ev_priv_cache.borrow_mut() = [const { None }; 5];
        *self.ev_extra_privs.borrow_mut() = [const { None }; 9];
        *self.ev_opts_keys.borrow_mut() = None;
        *self.ev_misc_keys.borrow_mut() = None;
        self.ev_hooks_is_native.set(-1);
        *self.ev_hooks_global.borrow_mut() = None;
        *self.ev_et_proto.borrow_mut() = None;
        self.listener_mut_epoch.set(1);
        self.active_dispatch_paths.borrow_mut().clear();
        self.next_active_path_token.set(1);
        self.csp_flag_cache.set((0, 0, 0));
        *self.frame_loc_url_cache.borrow_mut() = [const { None }; 4];
        *self.ctrl_nid_cache.borrow_mut() = CtrlNidCache::default();
        self.css_decl_tmpl_handle.set(None);
        *self.css_decl_top_proto.borrow_mut() = None;
        if let Ok(mut v) = self.demote_free_pool.try_borrow_mut() {
            v.clear();
        }
        self.trans_snap_bits.borrow_mut().clear();
        self.trans_inserted_nids.borrow_mut().clear();
        if let Ok(mut s) = self.checked_roots_pool.try_borrow_mut() {
            s.clear();
        }
        self.dom_tree.borrow_mut().take();
        *self.dom_core.borrow_mut() = Rc::new(DomCore::new());
        self.layout_host.borrow_mut().take();
        self.active_css_anims.set(0);
        self.raf_frame_ms.set(8);
        self.set_shared(RealmSharedHandles::default());
    }

    pub(crate) fn mark_interval_fired_this_turn(&self, id: i64) -> bool {
        self.turn_fired_intervals.borrow_mut().insert(id)
    }

    pub(crate) fn has_interval_fired_this_turn(&self, id: i64) -> bool {
        self.turn_fired_intervals.borrow().contains(&id)
    }

    pub(crate) fn clear_turn_fired_intervals(&self) {
        self.turn_fired_intervals.borrow_mut().clear();
    }
}

thread_local! {
    static ACTIVE_WEBIDL_REALM: RefCell<Option<(usize, Rc<WebidlRealmState>)>> =
        const { RefCell::new(None) };
}

impl RealmAttachment for WebidlRealmState {
    fn activate(self: Rc<Self>, isolate_addr: usize) {
        ACTIVE_WEBIDL_REALM.with(|cell| {
            let mut slot = cell.borrow_mut();
            if let Some((_, prev)) = slot.as_ref() {
                prev.fast_ptrs.active.set(false);
            }
            self.fast_ptrs.active.set(true);
            *slot = Some((isolate_addr, self));
        });
    }

    fn deactivate(&self) {
        self.fast_ptrs.active.set(false);
        ACTIVE_WEBIDL_REALM.with(|cell| {
            if let Some((_, prev)) = cell.borrow_mut().take() {
                prev.fast_ptrs.active.set(false);
            }
        });
    }

    fn drain_gc(&self) {
        crate::dom_wrapper::drain_pending_gc_for_state(self);
        self.ce_registries
            .borrow_mut()
            .drain_gc(&self.dom_core.borrow(), self.dom_tree.borrow().as_ref());
        self.headers.borrow_mut().drain_gc();
        self.headers_iters.borrow_mut().drain_gc();
        self.urls.borrow_mut().drain_gc();
        self.url_search_params.borrow_mut().drain_gc();
        self.usp_iters.borrow_mut().drain_gc();
        self.dom_token_lists.borrow_mut().drain_gc();
        self.blobs.borrow_mut().drain_gc();
        self.form_datas.borrow_mut().drain_gc();
        self.form_data_iters.borrow_mut().drain_gc();
        self.css_decls.borrow_mut().drain_gc();
        self.url_patterns.borrow_mut().drain_gc();
    }

    fn pump_native_turn(&self, scope: &mut v8::PinScope<'_, '_>) -> bool {
        let mt_ready = self.native_mt_pending.get();
        let timer_dl = self.native_timer_deadline_ms.get();
        let timer_ready =
            timer_dl.is_finite() && timer_dl <= crate::webidl::perf::timer_wheel::now_epoch_ms();
        if !mt_ready && !timer_ready {
            return false;
        }
        crate::webidl::perf::timer_wheel::pump_native_turn_in(scope, self)
    }

    fn next_native_timer_delay_ms(&self) -> Option<u64> {
        if self.native_mt_pending.get() {
            return Some(0);
        }
        let dl = self.native_timer_deadline_ms.get();
        if !dl.is_finite() {
            return None;
        }
        let rem = (dl - crate::webidl::perf::timer_wheel::now_epoch_ms()).max(0.0);
        Some(rem.ceil().min(u64::MAX as f64) as u64)
    }

    fn clear_with_scope(&self, scope: &mut v8::PinScope<'_, '_, ()>) {
        self.ce_registries.borrow_mut().clear();
        if let Some(reg) = self.worker_modules.borrow_mut().take() {
            reg.borrow_mut().clear_with_scope(scope);
        }
        if let Some(reg) = self.worklets.borrow_mut().take() {
            reg.borrow_mut().clear_with_scope(scope);
        }
        if let Some(reg) = self.iframe_contexts.borrow_mut().take() {
            reg.borrow_mut().clear_with_scope(scope);
        }
        let sw_ctxs: Vec<v8::Global<v8::Context>> = self
            .sw_contexts
            .borrow_mut()
            .drain()
            .map(|(_, c)| c)
            .collect();
        for ctx_g in sw_ctxs {
            let local_ctx = v8::Local::new(scope, &ctx_g);
            local_ctx.clear_all_slots();
        }
        self.clear_common();
    }

    fn clear_globals(&self) {
        self.ce_registries.borrow_mut().clear();
        if let Some(reg) = self.worker_modules.borrow_mut().take() {
            reg.borrow_mut().clear();
        }
        if let Some(reg) = self.worklets.borrow_mut().take() {
            reg.borrow_mut().clear();
        }
        if let Some(reg) = self.iframe_contexts.borrow_mut().take() {
            reg.borrow_mut().clear();
        }
        self.sw_contexts.borrow_mut().clear();
        self.clear_common();
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Downcast an `Rc<dyn RealmAttachment>` into `Rc<WebidlRealmState>`.
#[inline]
fn downcast_rc(att: Rc<dyn RealmAttachment>) -> Option<Rc<WebidlRealmState>> {
    let any_rc: Rc<dyn Any> = att;
    Rc::downcast::<WebidlRealmState>(any_rc).ok()
}

/// Zero-`Rc`-clone fast borrow of the active realm's [`WebidlRealmState`] keyed
/// by isolate address (safe inside V8 Fast API callbacks).
#[inline]
pub(crate) fn with_active_realm_addr<R>(
    addr: usize,
    f: impl FnOnce(&WebidlRealmState) -> R,
) -> Option<R> {
    ACTIVE_WEBIDL_REALM.with(|cell| {
        let guard = cell.borrow();
        let (cached_addr, st) = guard.as_ref()?;
        (*cached_addr == addr).then(|| f(st))
    })
}

/// Fast per-realm cached `v8::Private` handle for hot Event/EventTarget slots
/// (`0=ev-state, 1=et-listeners, 2=event-hooks, 3=current-event, 4=et-proto`).
#[inline]
pub(crate) fn cached_ev_priv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
    name: &[u8],
) -> v8::Local<'s, v8::Private> {
    if let Some(Some(pk)) = with_active_realm_ref(scope, |st| {
        st.ev_priv_cache.borrow()[slot]
            .as_ref()
            .map(|g| v8::Local::new(scope, g))
    }) {
        return pk;
    }
    let k = v8::String::new_from_one_byte(scope, name, v8::NewStringType::Internalized).unwrap();
    let pk = v8::Private::for_api(scope, Some(k));
    let _ = with_active_realm_ref(scope, |st| {
        st.ev_priv_cache.borrow_mut()[slot] = Some(v8::Global::new(scope, pk));
    });
    pk
}

/// Fast zero-TLS per-realm cached `v8::Private` handle for hot iframe/DOM/CSSOM/CSP
/// slots (`0=iframeBlocked, 1=iframeWin, 2=iframeWinProxy, 3=classList,
/// 4=elStyle, 5=iframeCssDeclProto, 6=iframeHasCsp, 7=frameOn, 8=incumbentWindow`).
#[inline(always)]
pub(crate) fn cached_extra_priv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
    name: &[u8],
) -> v8::Local<'s, v8::Private> {
    if let Some(Some(pk)) = with_active_realm_ref(scope, |st| {
        st.ev_extra_privs.borrow()[slot]
            .as_ref()
            .map(|g| v8::Local::new(scope, g))
    }) {
        return pk;
    }
    cached_extra_priv_cold(scope, slot, name)
}

#[cold]
#[inline(never)]
fn cached_extra_priv_cold<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
    name: &[u8],
) -> v8::Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(scope, name, v8::NewStringType::Internalized).unwrap();
    let pk = v8::Private::for_api(scope, Some(k));
    let _ = with_active_realm_ref(scope, |st| {
        st.ev_extra_privs.borrow_mut()[slot] = Some(v8::Global::new(scope, pk));
    });
    pk
}

/// Cached internalized `v8::String` keys `[bubbles, cancelable, composed, detail, isTrusted]`
/// stored on `WebidlRealmState::ev_init_keys` (zero TLS).
#[inline]
pub(crate) fn cached_ev_init_keys<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> [v8::Local<'s, v8::String>; 5] {
    if let Some(Some(keys)) = with_active_realm_ref(scope, |st| {
        st.ev_init_keys.borrow().as_ref().map(|ks| {
            [
                v8::Local::new(scope, &ks[0]),
                v8::Local::new(scope, &ks[1]),
                v8::Local::new(scope, &ks[2]),
                v8::Local::new(scope, &ks[3]),
                v8::Local::new(scope, &ks[4]),
            ]
        })
    }) {
        return keys;
    }
    let mk = |sc: &mut v8::PinScope<'s, '_>, b: &[u8]| {
        v8::String::new_from_one_byte(sc, b, v8::NewStringType::Internalized).unwrap()
    };
    let keys = [
        mk(scope, b"bubbles"),
        mk(scope, b"cancelable"),
        mk(scope, b"composed"),
        mk(scope, b"detail"),
        mk(scope, b"isTrusted"),
    ];
    let _ = with_active_realm_ref(scope, |st| {
        *st.ev_init_keys.borrow_mut() = Some([
            v8::Global::new(scope, keys[0]),
            v8::Global::new(scope, keys[1]),
            v8::Global::new(scope, keys[2]),
            v8::Global::new(scope, keys[3]),
            v8::Global::new(scope, keys[4]),
        ]);
    });
    keys
}

/// Cached internalized `v8::String` keys `[capture, once, passive, signal]` for
/// `EventTarget.prototype.{addEventListener, removeEventListener}` options.
#[inline]
pub(crate) fn cached_ev_opts_keys<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> [v8::Local<'s, v8::String>; 4] {
    if let Some(Some(keys)) = with_active_realm_ref(scope, |st| {
        st.ev_opts_keys.borrow().as_ref().map(|ks| {
            [
                v8::Local::new(scope, &ks[0]),
                v8::Local::new(scope, &ks[1]),
                v8::Local::new(scope, &ks[2]),
                v8::Local::new(scope, &ks[3]),
            ]
        })
    }) {
        return keys;
    }
    let mk = |sc: &mut v8::PinScope<'s, '_>, b: &[u8]| {
        v8::String::new_from_one_byte(sc, b, v8::NewStringType::Internalized).unwrap()
    };
    let keys = [
        mk(scope, b"capture"),
        mk(scope, b"once"),
        mk(scope, b"passive"),
        mk(scope, b"signal"),
    ];
    let _ = with_active_realm_ref(scope, |st| {
        *st.ev_opts_keys.borrow_mut() = Some([
            v8::Global::new(scope, keys[0]),
            v8::Global::new(scope, keys[1]),
            v8::Global::new(scope, keys[2]),
            v8::Global::new(scope, keys[3]),
        ]);
    });
    keys
}

const EV_MISC_KEY_NAMES: [&[u8]; 9] = [
    b"_ditingClickInProgress",
    b"_domainSet",
    b"navigator",
    b"userActivation",
    b"_hasBeenActive",
    b"_isActive",
    b"parent",
    b"defaultView",
    b"__windowOnHandlers",
];

/// Cached internalized `v8::String` key for hot Event/Iframe dispatch slots (`0..9`).
#[inline(always)]
pub(crate) fn cached_ev_misc_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
) -> v8::Local<'s, v8::String> {
    if let Some(Some(k)) = with_active_realm_ref(scope, |st| {
        st.ev_misc_keys
            .borrow()
            .as_ref()
            .map(|ks| v8::Local::new(scope, &ks[slot]))
    }) {
        return k;
    }
    cached_ev_misc_key_cold(scope, slot)
}

#[cold]
#[inline(never)]
fn cached_ev_misc_key_cold<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
) -> v8::Local<'s, v8::String> {
    let ks = EV_MISC_KEY_NAMES
        .map(|b| v8::String::new_from_one_byte(scope, b, v8::NewStringType::Internalized).unwrap());
    let _ = with_active_realm_ref(scope, |st| {
        *st.ev_misc_keys.borrow_mut() = Some([
            v8::Global::new(scope, ks[0]),
            v8::Global::new(scope, ks[1]),
            v8::Global::new(scope, ks[2]),
            v8::Global::new(scope, ks[3]),
            v8::Global::new(scope, ks[4]),
            v8::Global::new(scope, ks[5]),
            v8::Global::new(scope, ks[6]),
            v8::Global::new(scope, ks[7]),
            v8::Global::new(scope, ks[8]),
        ]);
    });
    ks[slot]
}

/// Zero-TLS check whether `diting#event-hooks` on `global` is the canonical
/// native hooks object (`Some(true)`), a custom JS hooks object (`Some(false)`),
/// or not yet cached for `global` (`None`).
#[inline(always)]
pub(crate) fn cached_ev_hooks_is_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
) -> Option<bool> {
    with_active_realm_ref(scope, |st| {
        let flag = st.ev_hooks_is_native.get();
        if flag < 0 {
            return None;
        }
        let matches = st
            .ev_hooks_global
            .borrow()
            .as_ref()
            .is_some_and(|g| v8::Local::new(scope, g).strict_equals(global.into()));
        matches.then_some(flag != 0)
    })
    .flatten()
}

pub(crate) fn set_ev_hooks_is_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    is_native: Option<bool>,
) {
    let _ = with_active_realm_ref(scope, |st| match is_native {
        Some(v) => {
            st.ev_hooks_is_native.set(i8::from(v));
            *st.ev_hooks_global.borrow_mut() = Some(v8::Global::new(scope, global));
        }
        None => {
            st.ev_hooks_is_native.set(-1);
            *st.ev_hooks_global.borrow_mut() = None;
        }
    });
}

/// Zero-TLS cached `EventTarget.prototype` lookup for `global`.
#[inline]
pub(crate) fn cached_ev_et_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: v8::Local<'_, v8::Object>,
) -> Option<v8::Local<'s, v8::Value>> {
    with_active_realm_ref(scope, |st| {
        st.ev_et_proto.borrow().as_ref().and_then(|(g, p)| {
            v8::Local::new(scope, g)
                .strict_equals(global.into())
                .then(|| v8::Local::new(scope, p))
        })
    })
    .flatten()
}

pub(crate) fn set_ev_et_proto(
    scope: &mut v8::PinScope<'_, '_>,
    global: v8::Local<'_, v8::Object>,
    proto: v8::Local<'_, v8::Value>,
) {
    let _ = with_active_realm_ref(scope, |st| {
        *st.ev_et_proto.borrow_mut() = Some((
            v8::Global::new(scope, global),
            v8::Global::new(scope, proto),
        ));
    });
}

#[cold]
#[inline(never)]
fn with_active_realm_ref_cold<R>(
    scope: &v8::Isolate,
    f: impl FnOnce(&WebidlRealmState) -> R,
) -> Option<R> {
    let addr = diting_runtime::isolate_identity(scope);
    with_active_realm_addr(addr, f)
}

/// Zero-`Rc`-clone, zero-TLS fast borrow of the active realm's [`WebidlRealmState`].
#[inline(always)]
pub(crate) fn with_active_realm_ref<R>(
    scope: &v8::Isolate,
    f: impl FnOnce(&WebidlRealmState) -> R,
) -> Option<R> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let ptr = fp.realm_state.get();
        if !ptr.is_null() {
            // SAFETY: `fp.alive && fp.active` guarantees `ptr` points to the
            // live active `WebidlRealmState` for this isolate on this thread.
            return Some(f(unsafe { &*ptr }));
        }
    }
    with_active_realm_ref_cold(scope, f)
}

#[cold]
#[inline(never)]
fn active_realm_fast_cold(scope: &v8::Isolate) -> Option<Rc<WebidlRealmState>> {
    let addr = diting_runtime::isolate_identity(scope);
    ACTIVE_WEBIDL_REALM.with(|cell| {
        let guard = cell.borrow();
        let (cached_addr, st) = guard.as_ref()?;
        (*cached_addr == addr).then(|| st.clone())
    })
}

/// Clone the active realm's [`WebidlRealmState`] via `IsolateFastPtrs` (zero TLS)
/// with TLS fallback on multi-realm isolates.
#[inline(always)]
pub(crate) fn active_realm_fast(scope: &v8::Isolate) -> Option<Rc<WebidlRealmState>> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let ptr = fp.realm_state.get();
        if !ptr.is_null() {
            // SAFETY: `ptr` was stored via `Rc::as_ptr(&st)` in `sync_isolate_fast_ptrs`
            // and `fp.alive && fp.active` guarantees `ACTIVE_WEBIDL_REALM` keeps
            // its strong count >= 1 on this thread.
            unsafe {
                Rc::increment_strong_count(ptr);
                return Some(Rc::from_raw(ptr));
            }
        }
    }
    active_realm_fast_cold(scope)
}

/// Recover [`WebidlRealmState`] from an entered `PinScope` (fast TLS first,
/// then `Context::get_slot::<RealmSlots>()`).
#[inline]
pub(crate) fn realm_from_scope(scope: &v8::PinScope<'_, '_>) -> Option<Rc<WebidlRealmState>> {
    if let Some(st) = active_realm_fast(scope) {
        return Some(st);
    }
    realm_attachment_from_scope(scope).and_then(downcast_rc)
}

/// Recover [`WebidlRealmState`] from a `v8::Context`.
#[inline]
pub(crate) fn realm_from_context(ctx: v8::Local<'_, v8::Context>) -> Option<Rc<WebidlRealmState>> {
    realm_attachment_from_context(ctx).and_then(downcast_rc)
}

/// Recover or lazily attach a [`WebidlRealmState`] to the active realm.
pub(crate) fn ensure_realm_from_scope(
    scope: &v8::PinScope<'_, '_>,
) -> Option<Rc<WebidlRealmState>> {
    if let Some(st) = active_realm_fast(scope) {
        return Some(st);
    }
    get_or_init_realm_attachment(scope, || Rc::new(WebidlRealmState::new())).and_then(downcast_rc)
}

/// Ensure `vm` has a [`WebidlRealmState`] attached and return its handle.
pub fn attach_realm_state(vm: &mut Vm) -> Rc<WebidlRealmState> {
    if let Some(att) = vm.realm_attachment()
        && let Some(st) = downcast_rc(att)
    {
        return st;
    }
    let st = Rc::new(WebidlRealmState::new());
    vm.set_realm_attachment(st.clone());
    st
}

/// Install a shared [`DomCore`] on `vm` (auto-attaching [`WebidlRealmState`]).
pub fn set_dom_core(vm: &mut Vm, core: Rc<DomCore>) {
    let st = attach_realm_state(vm);
    st.set_dom_core(core);
}

/// Update the shared [`DomCore`] on an already-attached `vm` using shared `&Vm`.
pub fn set_dom_core_ref(vm: &Vm, core: Rc<DomCore>) {
    if let Some(att) = vm.realm_attachment()
        && let Some(st) = downcast_rc(att)
    {
        st.set_dom_core(core);
    }
}

/// Install a [`LayoutStyleHostHandle`] on `vm` (auto-attaching [`WebidlRealmState`]).
pub fn set_layout_host(vm: &mut Vm, host: LayoutStyleHostHandle) {
    let st = attach_realm_state(vm);
    st.set_layout_host(host);
}

/// Install or clear the live [`diting_dom::DomTree`] directly on `vm` so hot
/// WebIDL callbacks read/mutate `DomTree` without `&dyn LayoutStyleHost` vtable calls.
pub fn set_dom_tree(vm: &mut Vm, dom: Option<diting_dom::DomTree>) {
    let st = attach_realm_state(vm);
    st.set_dom_tree(dom);
}

/// Update the live [`diting_dom::DomTree`] on an already-attached `vm` using
/// shared `&Vm` access (used by `JsRuntime::set_dom` / `take_dom`).
pub fn set_dom_tree_ref(vm: &Vm, dom: Option<diting_dom::DomTree>) {
    if let Some(att) = vm.realm_attachment()
        && let Some(st) = downcast_rc(att)
    {
        st.set_dom_tree(dom);
    }
}

/// Install all non-layout shared realm handles on `vm`.
pub fn set_realm_shared(vm: &mut Vm, handles: RealmSharedHandles) {
    let st = attach_realm_state(vm);
    st.set_shared(handles);
}

/// Update the live [`Document`] handle on an already-attached `vm`.
pub fn set_document_ref(vm: &Vm, doc: Rc<Document>) {
    if let Some(att) = vm.realm_attachment()
        && let Some(st) = downcast_rc(att)
    {
        st.set_document(doc);
    }
}

/// Toggle `disable_css` on an already-attached `vm`.
pub fn set_disable_css_ref(vm: &Vm, disabled: bool) {
    if let Some(att) = vm.realm_attachment()
        && let Some(st) = downcast_rc(att)
    {
        st.disable_css.set(disabled);
    }
}

/// Read the O(1) active CSS animation/transition counter on an attached `vm`.
pub fn active_css_anim_count_ref(vm: &Vm) -> u32 {
    vm.realm_attachment()
        .and_then(downcast_rc)
        .map_or(0, |st| st.active_css_anim_count())
}

/// True when the attached `vm` has any active CSS animations or transitions.
pub fn has_active_css_animations_ref(vm: &Vm) -> bool {
    vm.realm_attachment()
        .and_then(downcast_rc)
        .is_some_and(|st| st.has_active_css_animations())
}

/// Read the configured `requestAnimationFrame` cadence in milliseconds on an
/// attached `vm` (defaults to `8`).
pub fn raf_frame_ms_ref(vm: &Vm) -> i32 {
    vm.realm_attachment()
        .and_then(downcast_rc)
        .map_or(8, |st| st.raf_frame_ms())
}

/// Configure `requestAnimationFrame` cadence in milliseconds on an attached `vm`.
pub fn set_raf_frame_ms_ref(vm: &Vm, ms: i32) {
    if let Some(att) = vm.realm_attachment()
        && let Some(st) = downcast_rc(att)
    {
        st.set_raf_frame_ms(ms);
    }
}

/// Configure whether timer-wheel wakes pop at most one due timer per native
/// event-loop turn (enabled by strict sub-500ms UI compositor watchdogs).
pub fn set_single_timer_per_turn_ref(vm: &Vm, enabled: bool) {
    if let Some(att) = vm.realm_attachment()
        && let Some(st) = downcast_rc(att)
    {
        st.single_timer_per_turn.set(enabled);
    }
}

/// RAII scope guard for one `pump_due_event_loop_once` reactive turn: slices
/// due timers one per pass and coalesces overdue `setInterval` ticks so no
/// interval ID fires more than once before the compositor paints.
pub struct ReactiveTurnGuard {
    state: Rc<WebidlRealmState>,
    prev_in_turn: bool,
}

impl Drop for ReactiveTurnGuard {
    fn drop(&mut self) {
        self.state.in_reactive_turn.set(self.prev_in_turn);
        if !self.prev_in_turn {
            self.state.clear_turn_fired_intervals();
        }
    }
}

pub fn enter_reactive_turn_ref(vm: &Vm) -> Option<ReactiveTurnGuard> {
    let att = vm.realm_attachment()?;
    let state = downcast_rc(att)?;
    let prev_in_turn = state.in_reactive_turn.replace(true);
    if !prev_in_turn {
        state.clear_turn_fired_intervals();
    }
    Some(ReactiveTurnGuard {
        state,
        prev_in_turn,
    })
}

/// True when the active realm has opted into skipping external CSS subresources.
#[inline]
pub(crate) fn is_css_disabled(scope: &v8::PinScope<'_, '_>) -> bool {
    with_active_realm_ref(scope, |r| r.disable_css.get()).unwrap_or_else(|| {
        realm_from_context(scope.get_current_context()).is_some_and(|r| r.disable_css.get())
    })
}

/// True when the active realm is currently executing inside a cross-origin or
/// opaque-sandboxed child `<iframe>` context.
#[inline]
pub(crate) fn is_in_xo_child(scope: &v8::PinScope<'_, '_>) -> bool {
    with_active_realm_ref(scope, |r| r.xo_child_depth.get() > 0).unwrap_or_else(|| {
        realm_from_context(scope.get_current_context()).is_some_and(|r| r.xo_child_depth.get() > 0)
    })
}

const MAX_XO_CHILD_SCRIPT_IDS: usize = 16_384;

/// Record a V8 `script_id` compiled in a cross-origin or opaque-sandboxed child
/// iframe so async callbacks (`Promise.then`, timers, event listeners) from that
/// script are recognized as untrusted child callers even after synchronous
/// `exec_script_in_child` returns.
pub(crate) fn record_xo_child_script_id(scope: &v8::PinScope<'_, '_>, script_id: i32) {
    if script_id <= 0 {
        return;
    }
    if let Some(r) = ensure_realm_from_scope(scope) {
        let mut set = r.xo_child_script_ids.borrow_mut();
        if set.len() < MAX_XO_CHILD_SCRIPT_IDS {
            set.insert(script_id);
        }
    }
}

#[inline]
pub(crate) fn has_xo_child_script_ids(scope: &v8::PinScope<'_, '_>) -> bool {
    with_active_realm_ref(scope, |r| !r.xo_child_script_ids.borrow().is_empty()).unwrap_or_else(
        || {
            realm_from_context(scope.get_current_context())
                .is_some_and(|r| !r.xo_child_script_ids.borrow().is_empty())
        },
    )
}

#[inline]
pub(crate) fn is_xo_child_script_id(scope: &v8::PinScope<'_, '_>, script_id: i32) -> bool {
    script_id > 0
        && with_active_realm_ref(scope, |r| {
            r.xo_child_script_ids.borrow().contains(&script_id)
        })
        .unwrap_or_else(|| {
            realm_from_context(scope.get_current_context())
                .is_some_and(|r| r.xo_child_script_ids.borrow().contains(&script_id))
        })
}

/// RAII scope guard incrementing `xo_child_depth` while `is_xo` is true so
/// parent-realm `Function`/`eval`/`WebAssembly` codegen is denied if a
/// cross-origin/sandboxed iframe reaches a parent constructor.
pub(crate) struct XoChildGuard(Rc<WebidlRealmState>);

impl Drop for XoChildGuard {
    fn drop(&mut self) {
        self.0
            .xo_child_depth
            .set(self.0.xo_child_depth.get().saturating_sub(1));
    }
}

pub(crate) fn enter_xo_child_guard(
    scope: &v8::PinScope<'_, '_>,
    is_xo: bool,
) -> Option<XoChildGuard> {
    if !is_xo {
        return None;
    }
    ensure_realm_from_scope(scope).map(|r| {
        r.xo_child_depth
            .set(r.xo_child_depth.get().saturating_add(1));
        XoChildGuard(r)
    })
}

pub fn realm_has_waapi_or_reg_props(scope: &v8::PinScope<'_, '_>) -> bool {
    with_active_realm_ref(scope, |st| st.has_waapi_or_reg_props.get()).unwrap_or(true)
}

thread_local! {
    static LISTENER_MUT_EPOCH_FALLBACK: Cell<u64> = const { Cell::new(1) };
}

#[cold]
#[inline(never)]
fn listener_mut_epoch_fallback() -> u64 {
    LISTENER_MUT_EPOCH_FALLBACK.with(Cell::get)
}

#[cold]
#[inline(never)]
fn bump_listener_mut_epoch_fallback() {
    LISTENER_MUT_EPOCH_FALLBACK.with(|c| c.set(c.get().wrapping_add(1)));
}

/// Zero-TLS monotonic per-realm listener mutation epoch (falls back to TLS
/// only when no [`WebidlRealmState`] is attached to the isolate).
#[inline(always)]
pub(crate) fn listener_mut_epoch(scope: &v8::Isolate) -> u64 {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
            return unsafe { &*rp }.listener_mut_epoch.get();
        }
    }
    listener_mut_epoch_fallback()
}

/// Zero-TLS monotonic increment of the active realm's listener mutation epoch.
#[inline(always)]
pub(crate) fn bump_listener_mut_epoch(scope: &v8::Isolate) {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
            let c = &unsafe { &*rp }.listener_mut_epoch;
            c.set(c.get().wrapping_add(1));
            return;
        }
    }
    bump_listener_mut_epoch_fallback();
}
