//! O(path) Shadow DOM & Iframe event path builder, pure-Rust retargeting,
//! lazy `composedPath()` materialization, and shadow-aware dispatch loops
//! (DOM Standard §2.9).
//!
//! Split out of `event_target_dispatch.rs` and `event_hooks.rs` to stay well
//! below the 1,500-line module ceiling while eliminating per-ancestor V8
//! `parentNode` walks and throwaway `composedPath()` array allocations.

use super::event::{S_BUBBLES, S_PATH, S_STOPPED, S_TARGET};
use super::event_target_dispatch::{DispatchCtx, EventView, invoke};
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

struct ActiveDispatchPathEntry {
    token: i32,
    first_override: Option<v8::Global<v8::Object>>,
    nids: Vec<i32>,
    append_global: bool,
    tail: Vec<v8::Global<v8::Object>>,
}

thread_local! {
    static ACTIVE_DISPATCH_PATHS: std::cell::RefCell<Vec<ActiveDispatchPathEntry>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static NEXT_ACTIVE_PATH_TOKEN: std::cell::Cell<i32> = const { std::cell::Cell::new(1) };
}

fn alloc_active_path_token(stack: &[ActiveDispatchPathEntry]) -> i32 {
    NEXT_ACTIVE_PATH_TOKEN.with(|next| {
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
    })
}

pub(super) struct ActivePathGuard {
    token: i32,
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
        let token = ACTIVE_DISPATCH_PATHS.with(|cell| {
            let mut stack = cell.borrow_mut();
            let tok = alloc_active_path_token(&stack);
            stack.push(ActiveDispatchPathEntry {
                token: tok,
                first_override: fo_g,
                nids,
                append_global,
                tail: tail_g,
            });
            tok
        });
        (Self { token }, token)
    }
}

impl Drop for ActivePathGuard {
    fn drop(&mut self) {
        let tok = self.token;
        if tok > 0 {
            ACTIVE_DISPATCH_PATHS.with(|cell| {
                let mut stack = cell.borrow_mut();
                if stack.last().is_some_and(|e| e.token == tok) {
                    let _ = stack.pop();
                } else if let Some(pos) = stack.iter().rposition(|e| e.token == tok) {
                    stack.remove(pos);
                }
            });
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
    let (first_override, nids, append_global, tail) = ACTIVE_DISPATCH_PATHS.with(|cell| {
        let stack = cell.borrow();
        let entry = stack.iter().rev().find(|e| e.token == token)?;
        let fo = entry.first_override.as_ref().map(|g| Local::new(scope, g));
        let tail_l: Vec<Local<'s, v8::Object>> =
            entry.tail.iter().map(|g| Local::new(scope, g)).collect();
        Some((fo, entry.nids.clone(), entry.append_global, tail_l))
    })?;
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

#[inline]
fn same_http_origin_fast(a: &str, b: &str) -> bool {
    fn split_origin(u: &str) -> Option<(&str, &str)> {
        let (scheme, rest) = u.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return None;
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let auth = &rest[..end];
        if auth.is_empty() || auth.contains('@') {
            return None;
        }
        Some((scheme, auth))
    }
    let (Some((sa, aa)), Some((sb, ab))) = (split_origin(a), split_origin(b)) else {
        return false;
    };
    sa.eq_ignore_ascii_case(sb) && aa.eq_ignore_ascii_case(ab)
}

/// Fast pure-Rust same-origin `WindowProxy` resolution for direct child
/// iframes in the main document, skipping `is_same_origin_with_host` /
/// `location` / `URL` parsing on every same-origin iframe event dispatch.
fn fast_iframe_event_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    od: Local<'_, v8::Object>,
    w: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    let fast_same_origin = (|| -> bool {
        let Some((el_nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el) else {
            return false;
        };
        if el_nid < 0 || crate::webidl::core::v8_util::owner_doc_get(scope, el.into()).is_some() {
            return false;
        }
        let ok_dom = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            h.is_connected(el_nid) && !h.has_attribute_ns(el_nid, "", "sandbox")
        });
        if ok_dom != Some(true) {
            return false;
        }
        let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 256];
        let url_v =
            crate::webidl::core::v8_util::priv_get(scope, od, b"diting#iframeUrl").or_else(|| {
                let uk = crate::webidl::core::v8_util::istr(scope, b"_url");
                od.get(scope, uk.into())
            });
        let frame_url_cow = match url_v.and_then(|v| Local::<v8::String>::try_from(v).ok()) {
            Some(s) if s.length() > 0 => Some(s.to_rust_cow_lossy(scope, &mut buf)),
            _ => None,
        };
        let Some(fu) = frame_url_cow.as_deref() else {
            return false;
        };
        let fu_t = fu.trim();
        if fu_t.is_empty()
            || fu_t.eq_ignore_ascii_case("about:blank")
            || fu_t.eq_ignore_ascii_case("about:srcdoc")
            || (fu_t.len() >= 11 && fu_t[..11].eq_ignore_ascii_case("javascript:"))
        {
            return true;
        }
        let Some(host_url) = crate::document::document_url(scope) else {
            return false;
        };
        same_http_origin_fast(fu_t, &host_url)
    })();
    if fast_same_origin
        && let Some(p) =
            crate::webidl::core::v8_util::priv_get_obj(scope, el, b"diting#iframeWinProxy")
    {
        return p;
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
    for idx in 0..4096usize {
        nids.push(cur_id.raw() as i32);
        let (step, has_inline) = {
            let view = d.0.read_view();
            let Some(cur_node) = view.get(cur_id) else {
                tail_nid = cur_id.raw() as i32;
                break;
            };
            let hi = on_key
                .is_some_and(|k| cur_node.is_element() && cur_node.get_attribute(k).is_some());
            let s = if let Some(p) = cur_node.parent {
                if has_any_sr
                    && (cur_node.is_element() || cur_node.is_text())
                    && view.shadow_root(p).is_some()
                {
                    (Some(p), true)
                } else {
                    (Some(p), false)
                }
            } else if has_any_sr && let Some(host_id) = view.shadow_host(cur_id) {
                path_touched_shadow = true;
                if composed || light_tree_contains_nid(&view, host_id, start_id) {
                    (Some(host_id), false)
                } else {
                    tail_nid = cur_id.raw() as i32;
                    (None, false)
                }
            } else {
                tail_nid = cur_id.raw() as i32;
                tail_is_doc = cur_node.is_document();
                (None, false)
            };
            (s, hi)
        };
        if idx < 64 {
            if has_inline {
                inline_attr_mask |= 1u64 << idx;
            }
        } else {
            inline_attr_overflow.push(has_inline);
        }
        match step {
            (Some(p), true) => {
                path_touched_shadow = true;
                if let Some(slot_id) = d.0.assigned_slot(cur_id) {
                    cur_id = slot_id;
                } else {
                    cur_id = p;
                }
            }
            (Some(next_id), false) => {
                cur_id = next_id;
            }
            (None, _) => {
                broke_early = true;
                break;
            }
        }
    }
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
        });
    }
    let has_iframes = crate::dom_wrapper::has_child_iframes(scope);
    let Some(start_nid) = crate::dom_wrapper::dom_node_nid(scope, target) else {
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
        });
    };

    let mut raw = crate::dom_direct::with_dom_tree_ref(scope, |d| {
        walk_dom_event_path_raw(d, start_nid, composed, on_key)
    })?;
    let has_shadow_meta = !raw.meta.is_empty();
    let n_dom = raw.nids.len();
    let mut lazy_objs: Vec<Option<Local<'s, v8::Object>>> = Vec::with_capacity(n_dom + 2);
    let mut kinds: Vec<event_hooks::PathTargetKind<'s>> = Vec::with_capacity(n_dom + 2);
    lazy_objs.push(Some(target));
    kinds.push(event_hooks::PathTargetKind::DomNode {
        nid: raw.nids[0],
        has_inline_attr: raw.has_inline_attr(0),
    });

    if has_shadow_meta {
        for i in 1..n_dom {
            let pnid = raw.nids[i];
            let obj = crate::dom_wrapper::wrapper_get_fast(scope, pnid).or_else(|| {
                as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                    scope, global, pnid,
                ))
            })?;
            lazy_objs.push(Some(obj));
            kinds.push(event_hooks::PathTargetKind::DomNode {
                nid: pnid,
                has_inline_attr: raw.has_inline_attr(i),
            });
        }
    } else {
        for i in 1..n_dom {
            let pnid = raw.nids[i];
            let has_inline = raw.has_inline_attr(i);
            let obj = if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, pnid) {
                Some(hit)
            } else if has_inline || (i + 1 == n_dom && (raw.tail_is_doc || !raw.connected_main)) {
                as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                    scope, global, pnid,
                ))
            } else {
                None
            };
            lazy_objs.push(obj);
            kinds.push(event_hooks::PathTargetKind::DomNode {
                nid: pnid,
                has_inline_attr: has_inline,
            });
        }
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
            if let Some(Some(tail_obj)) = lazy_objs.last().copied()
                && let Some(od) = get_prop(scope, tail_obj, "_ownerDoc")
                    .filter(|v| v.boolean_value(scope))
                    .and_then(as_obj)
            {
                lazy_objs.push(Some(od));
                kinds.push(event_hooks::PathTargetKind::IframeDoc);
                tail_objs.push(od);
                if has_shadow_meta {
                    raw.meta.push(light_meta);
                }
                if let Some(el) =
                    crate::webidl::core::v8_util::priv_get_obj(scope, od, b"diting#iframeEl")
                {
                    let active = iframe_doc_is_fully_active(scope, global, od);
                    all_targets_fully_active = active;
                    if let Some(w) =
                        crate::webidl::core::v8_util::priv_get_obj(scope, el, b"diting#iframeWin")
                    {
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
    })
}

// ---------------------------------------------------------------------------
// Pure-Rust O(depth) retargeting & closed-shadow composedPath filtering
// ---------------------------------------------------------------------------

#[inline]
fn find_shadow_link(links: &[ShadowScopeLink], sr_nid: i32) -> Option<ShadowScopeLink> {
    links.iter().copied().find(|l| l.sr_nid == sr_nid)
}

#[inline]
pub(super) fn can_access_sr(
    links: &[ShadowScopeLink],
    cur_scope_root: i32,
    target_sr: i32,
) -> bool {
    let mut r = cur_scope_root;
    for _ in 0..64 {
        if r < 0 {
            return false;
        }
        if r == target_sr {
            return true;
        }
        match find_shadow_link(links, r) {
            Some(link) => r = link.host_scope_root_nid,
            None => return false,
        }
    }
    false
}

/// Retarget `(orig_nid, orig_scope_root)` against `cur_scope_root` in O(shadow_depth)
/// pure Rust integer arithmetic. Returns `(retargeted_nid, retargeted_is_in_shadow)`.
#[inline]
fn retarget_nid(
    links: &[ShadowScopeLink],
    orig_nid: i32,
    orig_scope_root: i32,
    cur_scope_root: i32,
) -> (i32, bool) {
    let mut cand = orig_nid;
    let mut root = orig_scope_root;
    for _ in 0..64 {
        let Some(link) = find_shadow_link(links, root) else {
            return (cand, false);
        };
        if can_access_sr(links, cur_scope_root, root) {
            return (cand, true);
        }
        cand = link.host_nid;
        root = link.host_scope_root_nid;
    }
    (cand, false)
}

/// Build the closed-shadow-filtered `composedPath()` V8 array for `cur_scope_root`
/// purely from precomputed `meta` + `shadow_links` (zero V8 property lookups!).
pub(super) fn build_closed_visible_path_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    path: &[Local<'s, v8::Object>],
    meta: &[PathNodeMeta],
    links: &[ShadowScopeLink],
    cur_scope_root: i32,
) -> Local<'s, v8::Value> {
    let mut hidden_srs: [i32; 16] = [-1; 16];
    let mut hidden_len = 0usize;
    let mut hidden_overflow: Vec<i32> = Vec::new();
    for m in meta {
        if m.is_closed_sr && !can_access_sr(links, cur_scope_root, m.nid) {
            if hidden_len < hidden_srs.len() {
                if !hidden_srs[..hidden_len].contains(&m.nid) {
                    hidden_srs[hidden_len] = m.nid;
                    hidden_len += 1;
                }
            } else if !hidden_overflow.contains(&m.nid) {
                hidden_overflow.push(m.nid);
            }
        }
    }
    if hidden_len == 0 {
        let elems: Vec<Local<v8::Value>> = path.iter().map(|o| (*o).into()).collect();
        return v8::Array::new_with_elements(scope, &elems).into();
    }
    let is_hidden = |sr: i32| -> bool {
        hidden_srs[..hidden_len].contains(&sr)
            || (!hidden_overflow.is_empty() && hidden_overflow.contains(&sr))
    };
    let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(path.len());
    'outer: for (idx, &obj) in path.iter().enumerate() {
        let mut r = meta[idx].scope_root_nid;
        for _ in 0..64 {
            if r < 0 {
                break;
            }
            if is_hidden(r) {
                continue 'outer;
            }
            match find_shadow_link(links, r) {
                Some(link) => r = link.host_scope_root_nid,
                None => break,
            }
        }
        elems.push(obj.into());
    }
    v8::Array::new_with_elements(scope, &elems).into()
}

/// Resolve a retargeted `NodeId` to its `Local<v8::Object>`, preferring an O(path)
/// hit in `path` (all shadow hosts are already in `path` for composed events) or
/// `wrapper_get_fast` / `wrap_nid_fast`.
#[inline]
fn resolve_retargeted_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    path: &[Local<'s, v8::Object>],
    meta: &[PathNodeMeta],
    target: Local<'s, v8::Object>,
    rt_nid: i32,
) -> Local<'s, v8::Object> {
    if meta.first().is_some_and(|m| m.nid == rt_nid) {
        return target;
    }
    for (idx, m) in meta.iter().enumerate() {
        if m.nid == rt_nid {
            return path[idx];
        }
    }
    if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, rt_nid) {
        return hit;
    }
    as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
        scope, global, rt_nid,
    ))
    .unwrap_or(target)
}

pub(super) struct ShadowDispatchOutcome<'s> {
    pub(super) clear_targets: bool,
    pub(super) final_rel_override: Option<Local<'s, v8::Object>>,
}

/// O(path) Shadow DOM & inactive-iframe event dispatch (DOM Standard §2.9).
/// - Skips the capture walk when `!any_capture && bubbles` (and visits only
///   `at_host_target` entries when `!any_capture && !bubbles`).
/// - Precomputes `retargeted_target[i]` & `in_shadow[i]` in pure Rust when
///   `fast_meta` is present (zero O(depth²) V8 `parentNode` walks).
/// - Allocates zero `composedPath()` arrays unless a listener/handler actually
///   invokes (and at most 1 array total when no closed shadow roots exist).
#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_shadow<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'a, v8::Object>,
    ctx: DispatchCtx<'a, '_>,
    ev: &EventView<'a>,
    target: Local<'a, v8::Object>,
    path: &[Local<'a, v8::Object>],
    kinds: &[event_hooks::PathTargetKind<'a>],
    meta: Option<&[PathNodeMeta]>,
    shadow_links: &[ShadowScopeLink],
    has_closed_shadow: bool,
    orig_target_in_shadow: bool,
    rel_obj: Option<Local<'a, v8::Object>>,
    any_capture: bool,
    host_empty_stack: &mut Option<bool>,
    active_cache: &mut ActiveCheckCache<'a>,
    any_listener_ran: &mut bool,
) -> ShadowDispatchOutcome<'a> {
    let all_targets_fully_active = ctx.all_targets_fully_active;
    let bubbles = ev.truthy(scope, S_BUBBLES);
    let len = path.len();
    let fast_meta = meta.filter(|m| m.len() == len && !m.is_empty() && m[0].nid >= 0);

    // Precompute per-entry retargeted target & hide_win_event in O(path).
    let mut rt_objs: Vec<Local<'a, v8::Object>> = Vec::with_capacity(len);
    let mut rt_in_shadow: Vec<bool> = Vec::with_capacity(len);
    let mut path_in_shadow: Vec<bool> = Vec::with_capacity(len);
    let mut at_host_target: Vec<bool> = Vec::with_capacity(len);

    if let Some(m) = fast_meta {
        let orig_nid = m[0].nid;
        let orig_scope = m[0].scope_root_nid;
        for (mi, &cur_obj) in m.iter().zip(path.iter()) {
            let (rt_nid, r_in_s) =
                retarget_nid(shadow_links, orig_nid, orig_scope, mi.scope_root_nid);
            let rt_o = resolve_retargeted_obj(scope, global, path, m, target, rt_nid);
            let is_at_target = rt_o.strict_equals(cur_obj.into());
            rt_objs.push(rt_o);
            rt_in_shadow.push(r_in_s);
            path_in_shadow.push(mi.in_shadow);
            at_host_target.push(is_at_target);
        }
    } else {
        for &cur in path {
            let in_s = event_hooks::is_in_shadow_tree(scope, cur);
            let rt_o = event_hooks::retarget_for_current(scope, target, cur);
            let r_in_s = event_hooks::is_in_shadow_tree(scope, rt_o);
            let is_at_target = rt_o.strict_equals(cur.into());
            rt_objs.push(rt_o);
            rt_in_shadow.push(r_in_s);
            path_in_shadow.push(in_s);
            at_host_target.push(is_at_target);
        }
    }

    let final_rel_override = if !orig_target_in_shadow && rel_obj.is_some() {
        event_hooks::pre_dispatch_retarget_related(scope, ev.obj, target)
    } else {
        None
    };

    let clear_targets = if let Some(&last_item) = path.last() {
        let last_rt_shadow = rt_in_shadow.last().copied().unwrap_or(false);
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
            return rt_objs[i].strict_equals(rt_r.into());
        }
        false
    };

    // 1. Capture phase: root down to path[1].
    //    When `!any_capture`:
    //    - If `bubbles`: skip capture loop completely!
    //    - If `!bubbles`: visit ONLY shadow-host entries where `at_host_target[i]`
    //      is true (non-bubbling composed events still fire AT_TARGET bubble
    //      listeners on shadow hosts per DOM §2.9).
    if any_capture {
        for i in (1..len).rev() {
            if scope.is_execution_terminating() || ev.truthy(scope, S_STOPPED) {
                break;
            }
            if check_suppressed(scope, i) {
                continue;
            }
            let cur = path[i];
            let kind = kinds
                .get(i)
                .copied()
                .unwrap_or(event_hooks::PathTargetKind::Generic);
            let hide = path_in_shadow[i] || rt_in_shadow[i];
            let phase = if at_host_target[i] { 2 } else { 1 };
            let scope_root = fast_meta.map_or(-1, |m| m[i].scope_root_nid);
            invoke(
                scope,
                ctx,
                ev,
                cur,
                kind,
                Some(rt_objs[i]),
                scope_root,
                &mut lazy_path,
                phase,
                true,
                hide,
                host_empty_stack,
                active_cache,
                any_listener_ran,
            );
            if scope.is_execution_terminating() {
                break;
            }
            if at_host_target[i] && !bubbles && !ev.truthy(scope, S_STOPPED) {
                invoke(
                    scope,
                    ctx,
                    ev,
                    cur,
                    kind,
                    Some(rt_objs[i]),
                    scope_root,
                    &mut lazy_path,
                    2,
                    false,
                    hide,
                    host_empty_stack,
                    active_cache,
                    any_listener_ran,
                );
            }
        }
    } else if !bubbles {
        for i in (1..len).rev() {
            if !at_host_target[i] {
                continue;
            }
            if scope.is_execution_terminating() || ev.truthy(scope, S_STOPPED) {
                break;
            }
            if check_suppressed(scope, i) {
                continue;
            }
            let cur = path[i];
            let kind = kinds
                .get(i)
                .copied()
                .unwrap_or(event_hooks::PathTargetKind::Generic);
            let hide = path_in_shadow[i] || rt_in_shadow[i];
            let scope_root = fast_meta.map_or(-1, |m| m[i].scope_root_nid);
            invoke(
                scope,
                ctx,
                ev,
                cur,
                kind,
                Some(rt_objs[i]),
                scope_root,
                &mut lazy_path,
                2,
                false,
                hide,
                host_empty_stack,
                active_cache,
                any_listener_ran,
            );
        }
    }

    // 2. Target phase: path[0].
    if !scope.is_execution_terminating()
        && !ev.truthy(scope, S_STOPPED)
        && !check_suppressed(scope, 0)
    {
        let scope_root = fast_meta.map_or(-1, |m| m[0].scope_root_nid);
        let kind0 = kinds
            .first()
            .copied()
            .unwrap_or(event_hooks::PathTargetKind::Generic);
        if any_capture {
            invoke(
                scope,
                ctx,
                ev,
                path[0],
                kind0,
                Some(target),
                scope_root,
                &mut lazy_path,
                2,
                true,
                path_in_shadow[0],
                host_empty_stack,
                active_cache,
                any_listener_ran,
            );
        }
        if !scope.is_execution_terminating() && !ev.truthy(scope, S_STOPPED) {
            invoke(
                scope,
                ctx,
                ev,
                path[0],
                kind0,
                Some(target),
                scope_root,
                &mut lazy_path,
                2,
                false,
                path_in_shadow[0],
                host_empty_stack,
                active_cache,
                any_listener_ran,
            );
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
            let cur = path[i];
            let kind = kinds
                .get(i)
                .copied()
                .unwrap_or(event_hooks::PathTargetKind::Generic);
            let hide = path_in_shadow[i] || rt_in_shadow[i];
            let phase = if at_host_target[i] { 2 } else { 3 };
            let scope_root = fast_meta.map_or(-1, |m| m[i].scope_root_nid);
            invoke(
                scope,
                ctx,
                ev,
                cur,
                kind,
                Some(rt_objs[i]),
                scope_root,
                &mut lazy_path,
                phase,
                false,
                hide,
                host_empty_stack,
                active_cache,
                any_listener_ran,
            );
        }
    }

    if !scope.is_execution_terminating()
        && let Some(&final_rt) = rt_objs.last()
    {
        ev.set(scope, S_TARGET, final_rt.into());
    }

    ShadowDispatchOutcome {
        clear_targets,
        final_rel_override,
    }
}
