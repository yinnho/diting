//! O(path) Shadow DOM & Iframe event path builder, pure-Rust retargeting,
//! lazy `composedPath()` materialization, and shadow-aware dispatch loops
//! (DOM Standard §2.9).
//!
//! Split out of `event_target_dispatch.rs` and `event_hooks.rs` to stay well
//! below the 1,500-line module ceiling while eliminating per-ancestor V8
//! `parentNode` walks and throwaway `composedPath()` array allocations.

use super::event::{S_BUBBLES, S_PATH, S_STOPPED, S_TARGET};
use super::event_target::listeners::{self, TypeBucketHandle};
use super::event_target_dispatch::{
    DispatchCtx, EventView, InvokeStep, ListLookupCache, RunState, invoke_with_cache,
};
use super::event_target_dispatch_helpers::{
    build_closed_visible_path_fast, dom_mutation_epoch_fast, is_legacy_anim_or_trans_event,
    resolve_retargeted_obj, retarget_nid,
};
use crate::webidl::core::v8_util::{as_obj, priv_get_val, prop_bool, prop_i32, prop_obj};
use crate::webidl::dom::event_hooks;
use crate::webidl::dom::events_handlers::{iframe_doc_is_fully_active, target_is_fully_active};
use crate::webidl::fetch::blob_form::get_prop;
use v8::Local;

/// Per-dispatch memoization for iframe `target_is_fully_active` and
/// `iframe_win_is_fully_active` checks. Invalidated immediately after any user
/// JS listener runs so mid-dispatch iframe detaches or `popup.close()` are
/// always observed with 100% spec parity.
pub(super) struct ActiveCheckCache<'a> {
    pub(super) target_active: Option<bool>,
    pub(super) cb_win_active: Option<(Local<'a, v8::Object>, bool)>,
}

impl<'a> ActiveCheckCache<'a> {
    pub(super) fn new(
        known_target_active: Option<bool>,
        known_cb_win: Option<Local<'a, v8::Object>>,
    ) -> Self {
        Self {
            target_active: known_target_active,
            cb_win_active: known_cb_win.map(|w| (w, true)),
        }
    }

    #[inline]
    pub(super) fn invalidate(&mut self) {
        self.target_active = None;
        self.cb_win_active = None;
    }

    #[inline]
    pub(super) fn check_target(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        target: Local<'_, v8::Object>,
    ) -> bool {
        if let Some(ok) = self.target_active {
            return ok;
        }
        let ok = target_is_fully_active(scope, global, target);
        self.target_active = Some(ok);
        ok
    }

    #[inline]
    pub(super) fn check_cb_win(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
        cw: Local<'a, v8::Object>,
    ) -> bool {
        if let Some((cached, ok)) = self.cb_win_active
            && cached.strict_equals(cw.into())
        {
            return ok;
        }
        let ok = crate::webidl::dom::events_handlers::iframe_win_is_fully_active(scope, global, cw);
        self.cb_win_active = Some((cw, ok));
        ok
    }
}

fn build_v8_path_array<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    path: &[Local<'a, v8::Object>],
) -> Local<'a, v8::Value> {
    if path.len() <= 16 {
        let u: Local<v8::Value> = v8::undefined(scope).into();
        let mut elems = [u; 16];
        for (i, o) in path.iter().enumerate() {
            elems[i] = (*o).into();
        }
        v8::Array::new_with_elements(scope, &elems[..path.len()]).into()
    } else {
        let elems: Vec<Local<v8::Value>> = path.iter().map(|o| (*o).into()).collect();
        v8::Array::new_with_elements(scope, &elems).into()
    }
}

// ---------------------------------------------------------------------------
// Active dispatch path stack for zero-allocation lazy `composedPath()`
// ---------------------------------------------------------------------------

/// Largest positive 31-bit signed V8 Smi (`2^30 - 1`) so path tokens never
/// allocate a `HeapNumber` while avoiding 0-based slot reuse.
const MAX_ACTIVE_PATH_TOKEN: i32 = 0x3FFF_FFFF;

use crate::realm_state::ActiveDispatchPathEntry;

thread_local! {
    static ACTIVE_DISPATCH_PATHS_FALLBACK: std::cell::RefCell<Vec<ActiveDispatchPathEntry>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static NEXT_ACTIVE_PATH_TOKEN_FALLBACK: std::cell::Cell<i32> = const { std::cell::Cell::new(1) };
}

#[inline]
fn alloc_active_path_token_in(
    next: &std::cell::Cell<i32>,
    stack: &[ActiveDispatchPathEntry],
) -> i32 {
    let mut tok = next.get();
    loop {
        let candidate = if !(1..=MAX_ACTIVE_PATH_TOKEN).contains(&tok) {
            1
        } else {
            tok
        };
        tok = if candidate == MAX_ACTIVE_PATH_TOKEN {
            1
        } else {
            candidate + 1
        };
        if !stack.iter().any(|e| e.token == candidate) {
            next.set(tok);
            return candidate;
        }
    }
}

#[inline]
fn pop_active_path_from(stack: &mut Vec<ActiveDispatchPathEntry>, tok: i32) {
    if stack.last().is_some_and(|e| e.token == tok) {
        let _ = stack.pop();
    } else if let Some(pos) = stack.iter().rposition(|e| e.token == tok) {
        stack.remove(pos);
    }
}

#[cold]
#[inline(never)]
fn push_active_path_fallback(
    fo_g: Option<v8::Global<v8::Object>>,
    nids: Vec<i32>,
    append_global: bool,
    tail_g: Vec<v8::Global<v8::Object>>,
) -> i32 {
    ACTIVE_DISPATCH_PATHS_FALLBACK.with(|cell| {
        let mut stack = cell.borrow_mut();
        let tok =
            NEXT_ACTIVE_PATH_TOKEN_FALLBACK.with(|next| alloc_active_path_token_in(next, &stack));
        stack.push(ActiveDispatchPathEntry {
            token: tok,
            first_override: fo_g,
            nids,
            append_global,
            tail: tail_g,
        });
        tok
    })
}

#[cold]
#[inline(never)]
fn pop_active_path_fallback(tok: i32) {
    ACTIVE_DISPATCH_PATHS_FALLBACK.with(|cell| {
        pop_active_path_from(&mut cell.borrow_mut(), tok);
    });
}

pub(super) struct ActivePathGuard {
    token: i32,
    isolate_addr: usize,
    used_realm: bool,
}

impl ActivePathGuard {
    pub(super) fn push(
        scope: &mut v8::PinScope<'_, '_>,
        first_override: Option<Local<'_, v8::Object>>,
        nids: Vec<i32>,
        append_global: bool,
        tail: &[Local<'_, v8::Object>],
    ) -> (Self, i32) {
        let fo_g = first_override.map(|o| v8::Global::new(scope, o));
        let tail_g: Vec<v8::Global<v8::Object>> =
            tail.iter().map(|o| v8::Global::new(scope, *o)).collect();
        if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
            let rp = fp.realm_state.get();
            if !rp.is_null() {
                // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
                let st = unsafe { &*rp };
                let mut stack = st.active_dispatch_paths.borrow_mut();
                let tok = alloc_active_path_token_in(&st.next_active_path_token, &stack);
                stack.push(ActiveDispatchPathEntry {
                    token: tok,
                    first_override: fo_g,
                    nids,
                    append_global,
                    tail: tail_g,
                });
                let addr = diting_runtime::isolate_identity(scope);
                return (
                    Self {
                        token: tok,
                        isolate_addr: addr,
                        used_realm: true,
                    },
                    tok,
                );
            }
        }
        let tok = push_active_path_fallback(fo_g, nids, append_global, tail_g);
        (
            Self {
                token: tok,
                isolate_addr: 0,
                used_realm: false,
            },
            tok,
        )
    }

    #[inline(always)]
    pub(super) fn finish(mut self, scope: &v8::Isolate) {
        let tok = self.token;
        self.token = 0;
        if tok <= 0 {
            return;
        }
        if self.used_realm {
            if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
                let rp = fp.realm_state.get();
                if !rp.is_null() {
                    // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
                    let st = unsafe { &*rp };
                    pop_active_path_from(&mut st.active_dispatch_paths.borrow_mut(), tok);
                    return;
                }
            }
            let _ = crate::realm_state::with_active_realm_addr(self.isolate_addr, |st| {
                pop_active_path_from(&mut st.active_dispatch_paths.borrow_mut(), tok);
            });
        } else {
            pop_active_path_fallback(tok);
        }
    }
}

impl Drop for ActivePathGuard {
    fn drop(&mut self) {
        let tok = self.token;
        if tok > 0 {
            if self.used_realm {
                let _ = crate::realm_state::with_active_realm_addr(self.isolate_addr, |st| {
                    pop_active_path_from(&mut st.active_dispatch_paths.borrow_mut(), tok);
                });
            } else {
                pop_active_path_fallback(tok);
            }
        }
    }
}

/// Materialize `event.composedPath()` on demand from an active non-shadow
/// dispatch token stored in `S_PATH`.
pub(crate) fn materialize_active_path<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    token: i32,
) -> Option<Local<'s, v8::Array>> {
    if token <= 0 {
        return None;
    }
    let extract = |stack: &[ActiveDispatchPathEntry]| {
        let entry = stack.iter().rev().find(|e| e.token == token)?;
        let fo = entry.first_override.as_ref().map(|g| Local::new(scope, g));
        let tail_l: Vec<Local<'s, v8::Object>> =
            entry.tail.iter().map(|g| Local::new(scope, g)).collect();
        Some((fo, entry.nids.clone(), entry.append_global, tail_l))
    };
    let found = if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
            let st = unsafe { &*rp };
            extract(&st.active_dispatch_paths.borrow())
        } else {
            ACTIVE_DISPATCH_PATHS_FALLBACK.with(|cell| extract(&cell.borrow()))
        }
    } else {
        ACTIVE_DISPATCH_PATHS_FALLBACK.with(|cell| extract(&cell.borrow()))
    };
    let (first_override, nids, append_global, tail) = found?;
    let global = scope.get_current_context().global(scope);
    let total = nids.len()
        + tail.len()
        + usize::from(append_global)
        + usize::from(nids.is_empty() && first_override.is_some());
    let mut elems: Vec<Local<'s, v8::Value>> = Vec::with_capacity(total);
    if !nids.is_empty() {
        if let Some(fo) = first_override {
            elems.push(fo.into());
        } else if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, nids[0]) {
            elems.push(hit.into());
        } else {
            elems.push(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                scope, global, nids[0],
            ));
        }
        for &nid in &nids[1..] {
            if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, nid) {
                elems.push(hit.into());
            } else {
                elems.push(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                    scope, global, nid,
                ));
            }
        }
    } else if let Some(fo) = first_override {
        elems.push(fo.into());
    }
    for t in tail {
        elems.push(t.into());
    }
    if append_global {
        elems.push(global.into());
    }
    Some(v8::Array::new_with_elements(scope, &elems))
}

/// Fast zero-allocation same-origin `WindowProxy` resolution for direct child
/// iframes in the main document, skipping `document_url` heap allocation,
/// `is_same_origin_with_host`, and URL parsing on every iframe event dispatch.
fn fast_iframe_event_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    _od: Local<'_, v8::Object>,
    w: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    // fast-path: non-packed/proxy/detached/foreign iframes fall back to `event_target_for_iframe_win`.
    if !el.is_proxy()
        && crate::dom_wrapper::iframe_fast_is_win_xo_or_sb(scope, w) == Some(false)
        && !crate::webidl::iframe::iframe_context::any_iframe_domain_set(scope)
        && crate::dom_wrapper::dom_node_nid_and_brand_fast(el).is_some_and(|(el_nid, _)| {
            el_nid >= 0
                && crate::webidl::core::v8_util::owner_doc_get(scope, el.into()).is_none()
                && crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                    h.is_connected(el_nid) && !h.has_attribute_ns(el_nid, "", "sandbox")
                }) == Some(true)
        })
    {
        let pk_blk = crate::realm_state::cached_extra_priv(scope, 0, b"diting#iframeBlocked");
        let blocked = el
            .get_private(scope, pk_blk)
            .is_some_and(|v| !v.is_undefined() && v.boolean_value(scope));
        if !blocked {
            let pk_win = crate::realm_state::cached_extra_priv(scope, 1, b"diting#iframeWin");
            let win_ok = el
                .get_private(scope, pk_win)
                .and_then(as_obj)
                .is_some_and(|ew| ew.strict_equals(w.into()));
            let dom_ok = win_ok
                && crate::dom_wrapper::cached_main_doc_fast(scope).is_some_and(|md| {
                    let dk = crate::realm_state::cached_ev_misc_key(scope, 1);
                    md.has_own_property(scope, dk.into()) != Some(true)
                });
            if dom_ok {
                let pk_prox =
                    crate::realm_state::cached_extra_priv(scope, 2, b"diting#iframeWinProxy");
                if let Some(p) = el.get_private(scope, pk_prox).and_then(as_obj) {
                    return p;
                }
            }
        }
    }
    crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(scope, global, w)
}

/// Lazy `event.composedPath()` backing (`S_PATH`): never allocates a V8 Array
/// for ancestors with zero listeners/handlers, uses a zero-alloc Smi token on
/// non-shadow fast paths, and caches closed-shadow arrays by `cur_scope_root_nid`.
pub(super) enum LazyPath<'a, 'p> {
    Token,
    Shared {
        path: &'p [Local<'a, v8::Object>],
        built: Option<Local<'a, v8::Value>>,
        stamped: bool,
    },
    ClosedShadow {
        path: &'p [Local<'a, v8::Object>],
        meta: &'p [PathNodeMeta],
        shadow_links: &'p [ShadowScopeLink],
        cache: Vec<(i32, Local<'a, v8::Value>)>,
    },
    SlowShadow {
        path: &'p [Local<'a, v8::Object>],
    },
}

impl<'a, 'p> LazyPath<'a, 'p> {
    pub(super) fn materialize_for(
        &mut self,
        scope: &mut v8::PinScope<'a, '_>,
        ev: &EventView<'a>,
        cur_target: Local<'a, v8::Object>,
        cur_scope_root_nid: i32,
    ) {
        match self {
            LazyPath::Token => {}
            LazyPath::Shared {
                path,
                built,
                stamped,
            } => {
                if !*stamped {
                    let arr = *built.get_or_insert_with(|| build_v8_path_array(scope, path));
                    ev.set(scope, S_PATH, arr);
                    *stamped = true;
                }
            }
            LazyPath::ClosedShadow {
                path,
                meta,
                shadow_links,
                cache,
            } => {
                if let Some(&(_, cached)) = cache.iter().find(|&&(sr, _)| sr == cur_scope_root_nid)
                {
                    ev.set(scope, S_PATH, cached);
                    return;
                }
                let vis = build_closed_visible_path_fast(
                    scope,
                    path,
                    meta,
                    shadow_links,
                    cur_scope_root_nid,
                );
                cache.push((cur_scope_root_nid, vis));
                ev.set(scope, S_PATH, vis);
            }
            LazyPath::SlowShadow { path } => {
                let vis = event_hooks::visible_composed_path_for_current(scope, path, cur_target);
                ev.set(scope, S_PATH, vis.into());
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PathNodeMeta {
    pub(super) nid: i32,
    pub(super) scope_root_nid: i32,
    pub(super) in_shadow: bool,
    pub(super) is_closed_sr: bool,
}

#[derive(Clone, Copy)]
pub(super) struct ShadowScopeLink {
    pub(super) sr_nid: i32,
    pub(super) host_nid: i32,
    pub(super) host_scope_root_nid: i32,
    pub(super) is_closed: bool,
}

pub(super) struct FastEventPath<'s> {
    /// Fully wrapped path (populated only when `has_shadow == true`).
    pub(super) path: Vec<Local<'s, v8::Object>>,
    /// Lazily-wrapped path for non-shadow fast dispatches (`None` = unwrapped
    /// intermediate DOM node with no JS wrapper and no inline `on*` attr).
    pub(super) lazy_objs: Vec<Option<Local<'s, v8::Object>>>,
    pub(super) kinds: Vec<event_hooks::PathTargetKind<'s>>,
    pub(super) raw_nids: Vec<i32>,
    pub(super) append_global: bool,
    pub(super) tail_objs: Vec<Local<'s, v8::Object>>,
    pub(super) meta: Vec<PathNodeMeta>,
    pub(super) shadow_links: Vec<ShadowScopeLink>,
    pub(super) has_shadow: bool,
    pub(super) has_closed_shadow: bool,
    pub(super) orig_target_in_shadow: bool,
    pub(super) all_targets_fully_active: bool,
    pub(super) iframe_win: Option<Local<'s, v8::Object>>,
    pub(super) start_nid: Option<i32>,
    pub(super) has_listener_mask: u64,
    pub(super) has_listener_overflow: Vec<bool>,
    pub(super) path_listener_epoch: u64,
    pub(super) path_dom_mut_epoch: u64,
}

impl FastEventPath<'_> {
    #[inline(always)]
    pub(super) fn has_listener(&self, idx: usize) -> bool {
        if self.path_listener_epoch == 0 {
            return true;
        }
        if idx < 64 {
            (self.has_listener_mask & (1u64 << idx)) != 0
        } else {
            self.has_listener_overflow
                .get(idx - 64)
                .copied()
                .unwrap_or(true)
        }
    }
}

#[inline]
fn light_tree_contains_nid(
    view: &diting_dom::DomReadView<'_>,
    ancestor: diting_dom::NodeId,
    node: diting_dom::NodeId,
) -> bool {
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(c) = cur else {
            return false;
        };
        if c == ancestor {
            return true;
        }
        cur = view.get(c).and_then(|n| n.parent);
    }
    false
}

#[inline]
fn tree_scope_root_view(
    view: &diting_dom::DomReadView<'_>,
    id: diting_dom::NodeId,
) -> diting_dom::NodeId {
    let mut cur = id;
    for _ in 0..4096 {
        match view.get(cur).and_then(|n| n.parent) {
            Some(p) => cur = p,
            None => return cur,
        }
    }
    cur
}

fn record_shadow_chain(
    d: crate::dom_direct::DirectDom<'_>,
    view: &diting_dom::DomReadView<'_>,
    mut sr_id: diting_dom::NodeId,
    links: &mut Vec<ShadowScopeLink>,
) -> bool {
    let mut saw_closed = false;
    for _ in 0..64 {
        let sr_nid = sr_id.raw() as i32;
        if let Some(existing) = links.iter().find(|l| l.sr_nid == sr_nid) {
            if existing.is_closed {
                saw_closed = true;
            }
            break;
        }
        let Some(host_id) = view.shadow_host(sr_id) else {
            break;
        };
        let is_closed = matches!(
            d.0.shadow_root_info(sr_id).map(|i| i.mode),
            Some(diting_dom::ShadowRootMode::Closed)
        );
        if is_closed {
            saw_closed = true;
        }
        let host_scope_root = tree_scope_root_view(view, host_id);
        links.push(ShadowScopeLink {
            sr_nid,
            host_nid: host_id.raw() as i32,
            host_scope_root_nid: host_scope_root.raw() as i32,
            is_closed,
        });
        if view.shadow_host(host_scope_root).is_some() {
            sr_id = host_scope_root;
        } else {
            break;
        }
    }
    saw_closed
}

struct DomWalkPathRaw {
    nids: Vec<i32>,
    inline_attr_mask: u64,
    inline_attr_overflow: Vec<bool>,
    meta: Vec<PathNodeMeta>,
    shadow_links: Vec<ShadowScopeLink>,
    has_closed_shadow: bool,
    orig_in_shadow: bool,
    tail_nid: i32,
    tail_is_doc: bool,
    connected_main: bool,
    dom_mut_epoch: u64,
}

impl DomWalkPathRaw {
    #[inline]
    fn has_inline_attr(&self, idx: usize) -> bool {
        if idx < 64 {
            (self.inline_attr_mask & (1u64 << idx)) != 0
        } else {
            self.inline_attr_overflow
                .get(idx - 64)
                .copied()
                .unwrap_or(false)
        }
    }
}

fn walk_dom_event_path_raw(
    d: crate::dom_direct::DirectDom<'_>,
    start_nid: i32,
    composed: bool,
    on_key: Option<&str>,
) -> DomWalkPathRaw {
    let dom_mut_epoch = d.0.mutation_epoch();
    let has_any_sr = d.0.has_shadow_roots();
    let start_id = diting_dom::NodeId::new(start_nid as u32);
    let mut nids: Vec<i32> = Vec::with_capacity(16);
    let mut inline_attr_mask: u64 = 0;
    let mut inline_attr_overflow: Vec<bool> = Vec::new();
    let mut tail_nid = start_nid;
    let mut tail_is_doc = false;
    let mut path_touched_shadow = false;
    let mut broke_early = false;

    let mut cur_id = start_id;
    let mut view_opt = Some(d.0.read_view());
    for idx in 0..4096usize {
        nids.push(cur_id.raw() as i32);
        let view = view_opt.get_or_insert_with(|| d.0.read_view());
        let Some(cur_node) = view.get(cur_id) else {
            tail_nid = cur_id.raw() as i32;
            break;
        };
        let has_inline =
            on_key.is_some_and(|k| cur_node.is_element() && cur_node.get_attribute(k).is_some());
        if idx < 64 {
            if has_inline {
                inline_attr_mask |= 1u64 << idx;
            }
        } else {
            inline_attr_overflow.push(has_inline);
        }
        if let Some(p) = cur_node.parent {
            if has_any_sr
                && (cur_node.is_element() || cur_node.is_text())
                && view.shadow_root(p).is_some()
            {
                path_touched_shadow = true;
                // Drop `DomReadView` only on the rare shadow-host slotted child
                // step so `assigned_slot` can take a mutable borrow if needed.
                view_opt = None;
                cur_id = d.0.assigned_slot(cur_id).unwrap_or(p);
            } else {
                cur_id = p;
            }
        } else if has_any_sr && let Some(host_id) = view.shadow_host(cur_id) {
            path_touched_shadow = true;
            if composed || light_tree_contains_nid(view, host_id, start_id) {
                cur_id = host_id;
            } else {
                tail_nid = cur_id.raw() as i32;
                broke_early = true;
                break;
            }
        } else {
            tail_nid = cur_id.raw() as i32;
            tail_is_doc = cur_node.is_document();
            broke_early = true;
            break;
        }
    }
    drop(view_opt);
    if has_any_sr && !broke_early {
        path_touched_shadow = true;
    }

    let connected_main = d.is_connected(start_nid);
    let mut meta: Vec<PathNodeMeta> = Vec::new();
    let mut shadow_links: Vec<ShadowScopeLink> = Vec::new();
    let mut has_closed_shadow = false;
    let mut orig_in_shadow = false;

    if path_touched_shadow {
        let view = d.0.read_view();
        let len = nids.len();
        meta.resize(
            len,
            PathNodeMeta {
                nid: -1,
                scope_root_nid: -1,
                in_shadow: false,
                is_closed_sr: false,
            },
        );
        for i in (0..len).rev() {
            let nid = nids[i];
            let id = diting_dom::NodeId::new(nid as u32);
            let scope_root = if i + 1 < len
                && view.get(id).and_then(|n| n.parent)
                    == Some(diting_dom::NodeId::new(nids[i + 1] as u32))
            {
                diting_dom::NodeId::new(meta[i + 1].scope_root_nid as u32)
            } else {
                tree_scope_root_view(&view, id)
            };
            let sr_nid = scope_root.raw() as i32;
            let in_shadow = view.shadow_host(scope_root).is_some();
            if in_shadow && record_shadow_chain(d, &view, scope_root, &mut shadow_links) {
                has_closed_shadow = true;
            }
            let is_closed_sr = in_shadow
                && nid == sr_nid
                && shadow_links
                    .iter()
                    .any(|l| l.sr_nid == sr_nid && l.is_closed);
            meta[i] = PathNodeMeta {
                nid,
                scope_root_nid: sr_nid,
                in_shadow,
                is_closed_sr,
            };
        }
        orig_in_shadow = meta.first().is_some_and(|m| m.in_shadow);
        if !orig_in_shadow && shadow_links.is_empty() {
            meta.clear();
        }
    }

    DomWalkPathRaw {
        nids,
        inline_attr_mask,
        inline_attr_overflow,
        meta,
        shadow_links,
        has_closed_shadow,
        orig_in_shadow,
        tail_nid,
        tail_is_doc,
        connected_main,
        dom_mut_epoch,
    }
}

#[inline]
pub(super) fn resolve_lazy_target<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    slot: Option<Local<'a, v8::Object>>,
    nid_opt: Option<i32>,
    any_listener_ran: bool,
    capture_pass: bool,
    on_key: Option<&str>,
) -> Option<Local<'a, v8::Object>> {
    if let Some(o) = slot {
        return Some(o);
    }
    if !any_listener_ran {
        return None;
    }
    let nid = nid_opt?;
    if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, nid) {
        return Some(hit);
    }
    if !capture_pass
        && let Some(k) = on_key
        && nid >= 0
        && crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
            d.0.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                n.is_element() && n.get_attribute(k).is_some()
            })
            .unwrap_or(false)
        }) == Some(true)
    {
        return Local::<v8::Object>::try_from(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
            scope, global, nid,
        ))
        .ok();
    }
    None
}

/// Fast Rust event-path builder for main-document, iframe, AND Shadow DOM trees.
/// Walks WHATWG DOM §2.9 propagation path in ONE `DomTree` borrow with zero
/// `cb_eh_parent` V8 bounces, skips wrapping unwrapped intermediate ancestors
/// on non-shadow paths, and tags each target with its `PathTargetKind`.
pub(super) fn build_fast_event_path<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    target: Local<'s, v8::Object>,
    ty_str: &str,
    on_key: Option<&str>,
    composed: bool,
) -> Option<FastEventPath<'s>> {
    let fast_nid = crate::dom_wrapper::dom_node_nid_and_brand_fast(target)
        .map(|(n, _)| n)
        .filter(|&n| n >= 0);
    if fast_nid.is_none() {
        if priv_get_val(
            scope,
            target.into(),
            crate::webidl::storage::idb_keys::PRIV_ET_PARENT,
        )
        .is_some_and(|v| v.boolean_value(scope))
        {
            return None;
        }
        if target.strict_equals(global.into()) {
            return Some(FastEventPath {
                path: Vec::new(),
                lazy_objs: vec![Some(target)],
                kinds: vec![event_hooks::PathTargetKind::MainWin],
                raw_nids: Vec::new(),
                append_global: true,
                tail_objs: Vec::new(),
                meta: Vec::new(),
                shadow_links: Vec::new(),
                has_shadow: false,
                has_closed_shadow: false,
                orig_target_in_shadow: false,
                all_targets_fully_active: true,
                iframe_win: None,
                start_nid: None,
                has_listener_mask: u64::MAX,
                has_listener_overflow: Vec::new(),
                path_listener_epoch: 0,
                path_dom_mut_epoch: 0,
            });
        }
    }
    let has_iframes = crate::dom_wrapper::has_child_iframes(scope);
    let Some(start_nid) = fast_nid.or_else(|| crate::dom_wrapper::dom_node_nid(scope, target))
    else {
        if has_iframes {
            if prop_i32(scope, target, "nodeType") == Some(9)
                && get_prop(scope, target, "_iframeEl").is_some_and(|v| !v.is_undefined())
            {
                return None;
            }
            let active = target_is_fully_active(scope, global, target);
            let iwin = event_hooks::iframe_win_for_target(scope, global, target);
            let kind = match iwin {
                Some(w) if target.is_proxy() || target.strict_equals(w.into()) => {
                    event_hooks::PathTargetKind::IframeWin(w)
                }
                _ => event_hooks::PathTargetKind::Generic,
            };
            let meta = if !active {
                vec![PathNodeMeta {
                    nid: -1,
                    scope_root_nid: -1,
                    in_shadow: false,
                    is_closed_sr: false,
                }]
            } else {
                Vec::new()
            };
            return Some(FastEventPath {
                path: if !active { vec![target] } else { Vec::new() },
                lazy_objs: if active {
                    vec![Some(target)]
                } else {
                    Vec::new()
                },
                kinds: vec![kind],
                raw_nids: Vec::new(),
                append_global: false,
                tail_objs: Vec::new(),
                meta,
                shadow_links: Vec::new(),
                has_shadow: !active,
                has_closed_shadow: false,
                orig_target_in_shadow: false,
                all_targets_fully_active: active,
                iframe_win: iwin,
                start_nid: None,
                has_listener_mask: u64::MAX,
                has_listener_overflow: Vec::new(),
                path_listener_epoch: 0,
                path_dom_mut_epoch: 0,
            });
        }
        return Some(FastEventPath {
            path: Vec::new(),
            lazy_objs: vec![Some(target)],
            kinds: vec![event_hooks::PathTargetKind::Generic],
            raw_nids: Vec::new(),
            append_global: false,
            tail_objs: Vec::new(),
            meta: Vec::new(),
            shadow_links: Vec::new(),
            has_shadow: false,
            has_closed_shadow: false,
            orig_target_in_shadow: false,
            all_targets_fully_active: true,
            iframe_win: None,
            start_nid: None,
            has_listener_mask: u64::MAX,
            has_listener_overflow: Vec::new(),
            path_listener_epoch: 0,
            path_dom_mut_epoch: 0,
        });
    };

    let mut raw = crate::dom_direct::with_dom_tree_ref(scope, |d| {
        walk_dom_event_path_raw(d, start_nid, composed, on_key)
    })?;
    let path_listener_epoch = listeners::listener_mut_epoch(scope);
    let has_shadow_meta = !raw.meta.is_empty();
    let n_dom = raw.nids.len();
    let mut lazy_objs: Vec<Option<Local<'s, v8::Object>>> = Vec::with_capacity(n_dom + 2);
    let mut kinds: Vec<event_hooks::PathTargetKind<'s>> = Vec::with_capacity(n_dom + 2);
    lazy_objs.push(Some(target));
    kinds.push(event_hooks::PathTargetKind::DomNode {
        nid: raw.nids[0],
        has_inline_attr: raw.has_inline_attr(0),
    });

    // Single `DomWrapperTable` borrow fetches existing wrappers for `raw.nids[1..]`
    // AND builds the `has_listener` bitmask across ALL `raw.nids[0..]`.
    let (has_listener_mask, has_listener_overflow) =
        crate::dom_wrapper::lookup_path_wrappers_and_listeners(scope, &raw.nids, &mut lazy_objs);
    for i in 1..n_dom {
        let pnid = raw.nids[i];
        let has_inline = raw.has_inline_attr(i);
        if lazy_objs[i].is_none()
            && (has_shadow_meta
                || has_inline
                || (i + 1 == n_dom && (raw.tail_is_doc || !raw.connected_main)))
        {
            let wrapped = as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                scope, global, pnid,
            ));
            if has_shadow_meta && wrapped.is_none() {
                return None;
            }
            lazy_objs[i] = wrapped;
        }
        kinds.push(event_hooks::PathTargetKind::DomNode {
            nid: pnid,
            has_inline_attr: has_inline,
        });
    }

    let mut all_targets_fully_active = true;
    let mut iframe_win: Option<Local<'s, v8::Object>> = None;
    let mut append_global = false;
    let mut tail_objs: Vec<Local<'s, v8::Object>> = Vec::new();
    let light_meta = PathNodeMeta {
        nid: -1,
        scope_root_nid: -1,
        in_shadow: false,
        is_closed_sr: false,
    };

    if !raw.connected_main && has_iframes {
        if crate::dom_wrapper::is_doc_root_nid(scope, raw.tail_nid) {
            let od_opt = crate::dom_wrapper::iframe_fast_doc_for_root_nid(scope, raw.tail_nid)
                .or_else(|| {
                    lazy_objs.last().copied().flatten().and_then(|tail_obj| {
                        get_prop(scope, tail_obj, "_ownerDoc")
                            .filter(|v| v.boolean_value(scope))
                            .and_then(as_obj)
                    })
                });
            if let Some(od) = od_opt {
                lazy_objs.push(Some(od));
                kinds.push(event_hooks::PathTargetKind::IframeDoc);
                tail_objs.push(od);
                if has_shadow_meta {
                    raw.meta.push(light_meta);
                }
                let el_opt =
                    crate::dom_wrapper::iframe_fast_doc_iframe_el(scope, od).or_else(|| {
                        crate::webidl::core::v8_util::priv_get_obj(scope, od, b"diting#iframeEl")
                    });
                if let Some(el) = el_opt {
                    let active = crate::dom_wrapper::iframe_fast_doc_is_fully_active(scope, od)
                        .unwrap_or_else(|| iframe_doc_is_fully_active(scope, global, od));
                    all_targets_fully_active = active;
                    let w_opt = crate::dom_wrapper::iframe_fast_doc_win(scope, od).or_else(|| {
                        crate::webidl::core::v8_util::priv_get_obj(scope, el, b"diting#iframeWin")
                    });
                    if let Some(w) = w_opt {
                        if active
                            || prop_bool(scope, el, "isConnected")
                            || prop_bool(scope, el, "_isAuxPopup")
                            || prop_bool(scope, el, "_iframeUnloading")
                        {
                            iframe_win = Some(w);
                        }
                        if ty_str != "load" && active {
                            let et = fast_iframe_event_target(scope, global, el, od, w);
                            if !et.strict_equals(global.into()) {
                                lazy_objs.push(Some(et));
                                kinds.push(event_hooks::PathTargetKind::IframeWin(w));
                                tail_objs.push(et);
                                if has_shadow_meta {
                                    raw.meta.push(light_meta);
                                }
                            } else if let Some(dv) = prop_obj(scope, od, "defaultView")
                                && !dv.strict_equals(global.into())
                            {
                                lazy_objs.push(Some(dv));
                                kinds.push(event_hooks::PathTargetKind::IframeWin(w));
                                tail_objs.push(dv);
                                if has_shadow_meta {
                                    raw.meta.push(light_meta);
                                }
                            }
                        }
                    } else if ty_str != "load"
                        && active
                        && let Some(dv) = prop_obj(scope, od, "defaultView")
                        && !dv.strict_equals(global.into())
                    {
                        lazy_objs.push(Some(dv));
                        kinds.push(event_hooks::PathTargetKind::Generic);
                        tail_objs.push(dv);
                        if has_shadow_meta {
                            raw.meta.push(light_meta);
                        }
                    }
                }
            }
        } else {
            let tail_obj = lazy_objs.last().and_then(|o| *o).unwrap_or(target);
            let foreign_od = crate::webidl::core::v8_util::owner_doc_get(scope, target.into())
                .and_then(as_obj)
                .or_else(|| {
                    crate::webidl::core::v8_util::owner_doc_get(scope, tail_obj.into())
                        .and_then(as_obj)
                })
                .or_else(|| prop_obj(scope, target, "ownerDocument"));
            if let Some(od) = foreign_od
                && let Some(el) = prop_obj(scope, od, "_iframeEl")
            {
                all_targets_fully_active = iframe_doc_is_fully_active(scope, global, od);
                if (all_targets_fully_active
                    || prop_bool(scope, el, "isConnected")
                    || prop_bool(scope, el, "_isAuxPopup")
                    || prop_bool(scope, el, "_iframeUnloading"))
                    && let Some(w) = prop_obj(scope, el, "_iframeWin")
                {
                    iframe_win = Some(w);
                }
            }
        }
    } else if raw.tail_is_doc {
        let is_main_tail = if let Some(doc) = crate::dom_wrapper::cached_main_doc_fast(scope) {
            lazy_objs
                .last()
                .and_then(|o| *o)
                .is_some_and(|last| last.strict_equals(doc.into()))
        } else {
            get_prop(scope, global, "document").is_some_and(|d| {
                lazy_objs
                    .last()
                    .and_then(|o| *o)
                    .is_some_and(|last| last.strict_equals(d))
            })
        };
        if is_main_tail {
            if let Some(k) = kinds.last_mut() {
                *k = event_hooks::PathTargetKind::MainDoc;
            }
            if ty_str != "load" {
                lazy_objs.push(Some(global));
                kinds.push(event_hooks::PathTargetKind::MainWin);
                append_global = true;
                if has_shadow_meta {
                    raw.meta.push(light_meta);
                }
            }
        }
    }

    let has_shadow = has_shadow_meta || !all_targets_fully_active;
    let mut path = Vec::new();
    if has_shadow {
        path = Vec::with_capacity(lazy_objs.len());
        for (idx, opt_o) in lazy_objs.iter().enumerate() {
            if let Some(o) = opt_o {
                path.push(*o);
            } else if let Some(&pnid) = raw.nids.get(idx) {
                let obj = as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                    scope, global, pnid,
                ))?;
                path.push(obj);
            }
        }
        lazy_objs.clear();
        if !has_shadow_meta {
            raw.meta = (0..path.len())
                .map(|i| PathNodeMeta {
                    nid: raw.nids.get(i).copied().unwrap_or(-1),
                    scope_root_nid: raw.tail_nid,
                    in_shadow: false,
                    is_closed_sr: false,
                })
                .collect();
        }
    }

    Some(FastEventPath {
        path,
        lazy_objs,
        kinds,
        raw_nids: raw.nids,
        append_global,
        tail_objs,
        meta: raw.meta,
        shadow_links: raw.shadow_links,
        has_shadow,
        has_closed_shadow: raw.has_closed_shadow,
        orig_target_in_shadow: raw.orig_in_shadow,
        all_targets_fully_active,
        iframe_win,
        start_nid: Some(start_nid),
        has_listener_mask,
        has_listener_overflow,
        path_listener_epoch,
        path_dom_mut_epoch: raw.dom_mut_epoch,
    })
}

pub(super) struct ShadowDispatchOutcome<'s> {
    pub(super) clear_targets: bool,
    pub(super) final_rel_override: Option<Local<'s, v8::Object>>,
}

/// O(path) Shadow DOM & inactive-iframe event dispatch (DOM Standard §2.9).
/// - Uses stack `[_; 32]` buffers (zero heap Vecs for typical depth <= 32).
/// - Memoizes `retarget_nid` + `resolve_retargeted_obj` across adjacent nodes
///   sharing the same `scope_root_nid`, using integer `rt_nid == mi.nid` checks.
/// - Skips listener-free/inline-free `DomNode` ancestors in O(1) via
///   `DomWrapperTable::listener_bits` + epoch guards, and caches capture->bubble
///   buckets when `listener_mut_epoch` is unchanged.
#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_shadow<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    ctx: DispatchCtx<'a, '_>,
    ev: &EventView<'a>,
    target: Local<'a, v8::Object>,
    fp: &FastEventPath<'a>,
    used_fast_path: bool,
    rel_obj: Option<Local<'a, v8::Object>>,
    any_capture: bool,
    host_empty_stack: &mut Option<bool>,
    active_cache: &mut ActiveCheckCache<'a>,
    any_listener_ran: &mut bool,
) -> ShadowDispatchOutcome<'a> {
    let path = fp.path.as_slice();
    let kinds = fp.kinds.as_slice();
    let meta = used_fast_path.then_some(fp.meta.as_slice());
    let shadow_links = fp.shadow_links.as_slice();
    let has_closed_shadow = fp.has_closed_shadow;
    let orig_target_in_shadow = fp.orig_target_in_shadow;
    let all_targets_fully_active = ctx.all_targets_fully_active;
    let bubbles = ev.truthy(scope, S_BUBBLES);
    let len = path.len();
    let fast_meta = meta.filter(|m| m.len() == len && !m.is_empty() && m[0].nid >= 0);

    // Stack-backed retargeting buffers for typical DOM depth <= 32 (zero heap allocs).
    let mut rt_inline: [Local<'a, v8::Object>; 32] = [target; 32];
    let mut rt_heap: Vec<Local<'a, v8::Object>> = if len > 32 {
        Vec::with_capacity(len)
    } else {
        Vec::new()
    };
    let mut rt_in_shadow_mask = 0u64;
    let mut path_in_shadow_mask = 0u64;
    let mut at_host_target_mask = 0u64;
    let mut flags_overflow: Vec<u8> = if len > 64 {
        Vec::with_capacity(len - 64)
    } else {
        Vec::new()
    };

    if let Some(m) = fast_meta {
        let orig_nid = m[0].nid;
        let orig_scope = m[0].scope_root_nid;
        let mut prev_scope = i32::MIN;
        let mut prev_rt_nid = orig_nid;
        let mut prev_r_in_s = false;
        let mut prev_rt_o = target;
        for (i, (mi, &cur_obj)) in m.iter().zip(path.iter()).enumerate() {
            let (rt_nid, r_in_s, rt_o) = if mi.scope_root_nid == prev_scope {
                (prev_rt_nid, prev_r_in_s, prev_rt_o)
            } else {
                let (rn, ris) = retarget_nid(shadow_links, orig_nid, orig_scope, mi.scope_root_nid);
                let ro = resolve_retargeted_obj(scope, global, path, m, target, rn);
                prev_scope = mi.scope_root_nid;
                prev_rt_nid = rn;
                prev_r_in_s = ris;
                prev_rt_o = ro;
                (rn, ris, ro)
            };
            let is_at_target = if mi.nid >= 0 {
                rt_nid == mi.nid
            } else {
                rt_o.strict_equals(cur_obj.into())
            };
            if len <= 32 {
                rt_inline[i] = rt_o;
            } else {
                rt_heap.push(rt_o);
            }
            if i < 64 {
                if r_in_s {
                    rt_in_shadow_mask |= 1u64 << i;
                }
                if mi.in_shadow {
                    path_in_shadow_mask |= 1u64 << i;
                }
                if is_at_target {
                    at_host_target_mask |= 1u64 << i;
                }
            } else {
                flags_overflow.push(
                    u8::from(r_in_s)
                        | (u8::from(mi.in_shadow) << 1)
                        | (u8::from(is_at_target) << 2),
                );
            }
        }
    } else {
        for (i, &cur) in path.iter().enumerate() {
            let in_s = event_hooks::is_in_shadow_tree(scope, cur);
            let rt_o = event_hooks::retarget_for_current(scope, target, cur);
            let r_in_s = event_hooks::is_in_shadow_tree(scope, rt_o);
            let is_at_target = rt_o.strict_equals(cur.into());
            if len <= 32 {
                rt_inline[i] = rt_o;
            } else {
                rt_heap.push(rt_o);
            }
            if i < 64 {
                if r_in_s {
                    rt_in_shadow_mask |= 1u64 << i;
                }
                if in_s {
                    path_in_shadow_mask |= 1u64 << i;
                }
                if is_at_target {
                    at_host_target_mask |= 1u64 << i;
                }
            } else {
                flags_overflow
                    .push(u8::from(r_in_s) | (u8::from(in_s) << 1) | (u8::from(is_at_target) << 2));
            }
        }
    }

    let rt_slice: &[Local<'a, v8::Object>] = if len <= 32 {
        &rt_inline[..len]
    } else {
        rt_heap.as_slice()
    };
    let flag_rt_in_shadow = |i: usize| -> bool {
        if i < 64 {
            (rt_in_shadow_mask & (1u64 << i)) != 0
        } else {
            (flags_overflow[i - 64] & 1) != 0
        }
    };
    let flag_path_in_shadow = |i: usize| -> bool {
        if i < 64 {
            (path_in_shadow_mask & (1u64 << i)) != 0
        } else {
            (flags_overflow[i - 64] & 2) != 0
        }
    };
    let flag_at_host_target = |i: usize| -> bool {
        if i < 64 {
            (at_host_target_mask & (1u64 << i)) != 0
        } else {
            (flags_overflow[i - 64] & 4) != 0
        }
    };

    let final_rel_override = if !orig_target_in_shadow && rel_obj.is_some() {
        event_hooks::pre_dispatch_retarget_related(scope, ev.obj, target)
    } else {
        None
    };

    let clear_targets = if let Some(&last_item) = path.last() {
        let last_rt_shadow = flag_rt_in_shadow(len - 1);
        let last_rel_shadow = rel_obj.is_some_and(|rel| {
            let rrel = event_hooks::retarget_for_current(scope, rel, last_item);
            event_hooks::is_in_shadow_tree(scope, rrel)
        });
        last_rt_shadow || last_rel_shadow
    } else {
        false
    };

    let mut lazy_path = if !has_closed_shadow {
        LazyPath::Shared {
            path,
            built: None,
            stamped: false,
        }
    } else if let Some(m) = fast_meta {
        LazyPath::ClosedShadow {
            path,
            meta: m,
            shadow_links,
            cache: Vec::new(),
        }
    } else {
        LazyPath::SlowShadow { path }
    };

    let is_legacy_ev = is_legacy_anim_or_trans_event(ctx.ty_s);
    let target_is_proxy = target.is_proxy();
    let cap_listener_epoch = listeners::listener_mut_epoch(scope);
    let mut cap_empty_mask = 0u64;
    let mut cap_lists: [Option<TypeBucketHandle<'a>>; 32] = [None; 32];

    // Helper check for relatedTarget / inactive-iframe suppression (O(1) no-op
    // when `all_targets_fully_active && rel_obj.is_none()`).
    let check_suppressed = |scope: &mut v8::PinScope<'a, '_>, i: usize| -> bool {
        let cur = path[i];
        if !all_targets_fully_active && !target_is_fully_active(scope, global, cur) {
            return true;
        }
        if let Some(rel) = rel_obj {
            if target.strict_equals(rel.into()) {
                return false;
            }
            let rt_r = event_hooks::retarget_for_current(scope, rel, cur);
            return rt_slice[i].strict_equals(rt_r.into());
        }
        false
    };

    let mut step_invoke =
        |sc: &mut v8::PinScope<'a, '_>, i: usize, phase: i32, cap: bool, hide: bool| {
            let kind = kinds
                .get(i)
                .copied()
                .unwrap_or(event_hooks::PathTargetKind::Generic);
            let cur_l_ep = listeners::listener_mut_epoch(sc);
            let dom_unchanged = !*any_listener_ran
                || ctx.on_key.is_none()
                || (fp.path_dom_mut_epoch != 0
                    && dom_mutation_epoch_fast(sc) == fp.path_dom_mut_epoch);
            if used_fast_path
                && ctx.native_hooks
                && !is_legacy_ev
                && (i > 0 || !target_is_proxy)
                && cur_l_ep == fp.path_listener_epoch
                && let event_hooks::PathTargetKind::DomNode {
                    has_inline_attr, ..
                } = kind
                && !fp.has_listener(i)
                && (cap || (!has_inline_attr && dom_unchanged))
            {
                if cap && i < 32 {
                    cap_empty_mask |= 1u64 << i;
                }
                return;
            }
            let scope_root = fast_meta.map_or(-1, |m| m[i].scope_root_nid);
            let step = InvokeStep {
                target: path[i],
                kind,
                retargeted: Some(rt_slice[i]),
                scope_root,
                phase,
                capture: cap,
                hide_win_event: hide,
                dom_mut_unchanged: dom_unchanged,
            };
            let cap_valid = any_capture && cur_l_ep == cap_listener_epoch;
            let mut is_empty = false;
            let mode = if !cap_valid || i >= 32 {
                ListLookupCache::None
            } else if cap {
                ListLookupCache::Record(&mut cap_lists[i], &mut is_empty)
            } else if (cap_empty_mask & (1u64 << i)) != 0 {
                ListLookupCache::Reuse(None)
            } else if cap_lists[i].is_some() {
                ListLookupCache::Reuse(cap_lists[i])
            } else {
                ListLookupCache::None
            };
            let mut run = RunState {
                lazy_path: &mut lazy_path,
                host_empty_stack,
                active_cache,
                any_listener_ran,
            };
            invoke_with_cache(sc, ctx, ev, step, &mut run, mode);
            if cap && is_empty && i < 32 && listeners::listener_mut_epoch(sc) == cap_listener_epoch
            {
                cap_empty_mask |= 1u64 << i;
            }
        };

    // 1. Capture phase: root down to path[1].
    if any_capture {
        for i in (1..len).rev() {
            if scope.is_execution_terminating() || ev.truthy(scope, S_STOPPED) {
                break;
            }
            if check_suppressed(scope, i) {
                continue;
            }
            let hide = flag_path_in_shadow(i) || flag_rt_in_shadow(i);
            let at_host = flag_at_host_target(i);
            let phase = if at_host { 2 } else { 1 };
            step_invoke(scope, i, phase, true, hide);
            if scope.is_execution_terminating() {
                break;
            }
            if at_host && !bubbles && !ev.truthy(scope, S_STOPPED) {
                step_invoke(scope, i, 2, false, hide);
            }
        }
    } else if !bubbles {
        for i in (1..len).rev() {
            if !flag_at_host_target(i) {
                continue;
            }
            if scope.is_execution_terminating() || ev.truthy(scope, S_STOPPED) {
                break;
            }
            if check_suppressed(scope, i) {
                continue;
            }
            let hide = flag_path_in_shadow(i) || flag_rt_in_shadow(i);
            step_invoke(scope, i, 2, false, hide);
        }
    }

    // 2. Target phase: path[0].
    if !scope.is_execution_terminating()
        && !ev.truthy(scope, S_STOPPED)
        && !check_suppressed(scope, 0)
    {
        let hide0 = flag_path_in_shadow(0);
        if any_capture {
            step_invoke(scope, 0, 2, true, hide0);
        }
        if !scope.is_execution_terminating() && !ev.truthy(scope, S_STOPPED) {
            step_invoke(scope, 0, 2, false, hide0);
        }
    }

    // 3. Bubble phase: path[1..len].
    if bubbles && !scope.is_execution_terminating() {
        for i in 1..len {
            if scope.is_execution_terminating() || ev.truthy(scope, S_STOPPED) {
                break;
            }
            if check_suppressed(scope, i) {
                continue;
            }
            let hide = flag_path_in_shadow(i) || flag_rt_in_shadow(i);
            let phase = if flag_at_host_target(i) { 2 } else { 3 };
            step_invoke(scope, i, phase, false, hide);
        }
    }

    if !scope.is_execution_terminating()
        && let Some(&final_rt) = rt_slice.last()
    {
        ev.set(scope, S_TARGET, final_rt.into());
    }

    ShadowDispatchOutcome {
        clear_targets,
        final_rel_override,
    }
}
