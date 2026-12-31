//! Refcounted creation-realm prototype registry for `<iframe>` and frameless
//! documents (WHATWG DOM node & attribute creation-realm preservation).
//!
//! Each `_IframeWindow` allocates a nonzero `realm_id: u32` (`0` = main/top
//! realm) and registers its `host_proto -> child_proto` `v8::Map` here.
//! While an iframe is live, `live_win` points weakly to `_IframeWindow` so
//! wrappers use full `win_child_proto` (including `child_ctx.Object.prototype`
//! and lazy `.constructor`). Once the iframe unloads (`mark_disposed`),
//! `live_win` is cleared and `proto_map` survives ONLY while `live_nodes > 0 ||
//! live_attrs > 0`; `drain_pending_gc_for_state` purges freed DOM subtrees and
//! drops the `v8::Global<v8::Map>` automatically the instant refcounts hit 0.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use v8::Local;

use super::table::{
    DENSE_SLOT_CAP, with_fast_dom_tree, with_fast_realm, with_wrappers_ref, with_wrappers_ref_mut,
    wrapper_get_fast,
};
use super::{HTML_TAG_FORM, HTML_TAG_SELECT, KNOWN_HTML_TAGS};

const SLOT_INDEX_MASK: usize = 0x00FF_FFFF;
const REALM_DENSE_CAP: usize = 512;
const MAX_CTX_TEMPLATES_PER_REALM: usize = 4;

struct CachedTmpl {
    tmpl: v8::Global<v8::ObjectTemplate>,
    _alloc_fn: v8::Global<v8::Function>,
    /// Fixed persistent-handle slot pointer of `tmpl` (never moves while `tmpl`
    /// is alive), letting hot wrapper allocators skip per-call `Local::new`.
    ptr: *const v8::ObjectTemplate,
}

struct RealmCtxTemplates {
    _ctx: v8::Global<v8::Context>,
    /// Fixed persistent-handle slot pointer of `_ctx`, letting hot lookups
    /// compare `&*ctx_ptr == &*cur_ctx` directly (`v8__Data__EQ`) with ZERO
    /// `Global::assert_access_allowed` / TLS / Mutex overhead.
    ctx_ptr: *const v8::Context,
    /// True iff stored while the isolate had no child `v8::Context`s.
    is_top_ctx: bool,
    /// Per-realm cached C++ `ObjectTemplate` (+ paired ctor `Function` keeping
    /// its child `.prototype` rooted) for plain known HTML tags (`tag_id - 1`),
    /// cleared immediately on `mark_disposed`.
    html_tag_templates: Vec<Option<CachedTmpl>>,
    /// Per-realm cached C++ `ObjectTemplate` for leaf nodes:
    /// 0=Comment, 1=Text, 2=DocumentFragment, 3=HTMLDocument, 4=Document, 5=Node, 6=ShadowRoot.
    leaf_templates: [Option<CachedTmpl>; super::table::LEAF_DOM_SLOT_COUNT],
}

#[inline(always)]
fn find_ctx_templates<'a>(
    entry: &'a RealmProtoEntry,
    scope: &mut v8::PinScope<'_, '_>,
    single_ctx_fast: bool,
) -> Option<&'a RealmCtxTemplates> {
    if entry.disposed || entry.ctx_templates.is_empty() {
        return None;
    }
    if single_ctx_fast && entry.ctx_templates.len() == 1 && entry.ctx_templates[0].is_top_ctx {
        return Some(&entry.ctx_templates[0]);
    }
    let cur_ctx = scope.get_current_context();
    let cur_ref: &v8::Context = &cur_ctx;
    let li = entry.last_ctx_idx.get() as usize;
    if let Some(c) = entry.ctx_templates.get(li)
        // SAFETY: `c._ctx` is a live `v8::Global<v8::Context>` owned by this
        // isolate's `CreationRealmRegistry` and borrowed immutably for this call;
        // `scope` proves the isolate is active on the current thread.
        && unsafe { &*c.ctx_ptr } == cur_ref
    {
        return Some(c);
    }
    let (idx, c) = entry
        .ctx_templates
        .iter()
        .enumerate()
        // SAFETY: Same as above.
        .find(|(_, c)| unsafe { &*c.ctx_ptr } == cur_ref)?;
    entry.last_ctx_idx.set(idx as u8);
    Some(c)
}

#[inline]
fn ensure_ctx_templates_idx(
    entry: &mut RealmProtoEntry,
    scope: &mut v8::PinScope<'_, '_>,
    is_top_ctx: bool,
) -> Option<usize> {
    let cur_ctx = scope.get_current_context();
    let cur_ref: &v8::Context = &cur_ctx;
    if let Some(i) = entry
        .ctx_templates
        .iter()
        // SAFETY: `c._ctx` is live in `scope`'s isolate.
        .position(|c| unsafe { &*c.ctx_ptr } == cur_ref)
    {
        return Some(i);
    }
    if entry.ctx_templates.len() >= MAX_CTX_TEMPLATES_PER_REALM {
        return None;
    }
    let g_ctx = v8::Global::new(scope, cur_ctx);
    // SAFETY: `g_ctx` was just created in `scope`; its GlobalHandles slot address
    // stays fixed until `g_ctx` is dropped.
    let ctx_ptr = unsafe { g_ctx.open(scope) as *const v8::Context };
    entry.ctx_templates.push(RealmCtxTemplates {
        _ctx: g_ctx,
        ctx_ptr,
        is_top_ctx,
        html_tag_templates: Vec::new(),
        leaf_templates: [const { None }; super::table::LEAF_DOM_SLOT_COUNT],
    });
    Some(entry.ctx_templates.len() - 1)
}

#[inline]
fn make_cached_tmpl(
    scope: &mut v8::PinScope<'_, '_>,
    tmpl: Local<'_, v8::ObjectTemplate>,
    alloc_fn: Local<'_, v8::Function>,
) -> CachedTmpl {
    let g_tmpl = v8::Global::new(scope, tmpl);
    // SAFETY: `g_tmpl` was just created in `scope`; its GlobalHandles slot
    // address stays fixed until `g_tmpl` is dropped.
    let ptr = unsafe { g_tmpl.open(scope) as *const v8::ObjectTemplate };
    CachedTmpl {
        tmpl: g_tmpl,
        _alloc_fn: v8::Global::new(scope, alloc_fn),
        ptr,
    }
}

pub(crate) struct RealmProtoEntry {
    pub(crate) proto_map: v8::Global<v8::Map>,
    pub(crate) live_win: Option<v8::Weak<v8::Object>>,
    /// Per-V8-Context template caches (typically len 1–2: top + child iframe
    /// contexts) so `new_instance` hits cached `ObjectTemplate`s from BOTH
    /// top-level and child-iframe execution contexts without context mismatch.
    ctx_templates: Vec<RealmCtxTemplates>,
    last_ctx_idx: Cell<u8>,
    pub(crate) live_nodes: u32,
    pub(crate) live_attrs: u32,
    pub(crate) disposed: bool,
    pub(crate) dom_backed: bool,
    /// Lazily populated on the first reap pass after disposal with the exact
    /// surviving `nid`s belonging to this realm, turning all subsequent reaps
    /// from O(`node_dense.len()`) into O(bounded cursor probe).
    disposed_nids: Option<Vec<i32>>,
    reap_cursor: usize,
}

pub(crate) struct CreationRealmRegistry {
    next_realm_id: u32,
    /// Dense O(1) realm prototype table for `rid < REALM_DENSE_CAP` (zero SipHash).
    realm_dense: Vec<Option<RealmProtoEntry>>,
    realm_overflow: HashMap<u32, RealmProtoEntry>,
    active_realm_count: usize,
    disposed_realm_count: usize,
    /// Dense `(stored_nid, rid)` slot table (`rid == 0` means empty), indexed by
    /// `nid & 0x00FF_FFFF` < `DENSE_SLOT_CAP`, with generational verification.
    node_dense: Vec<(i32, u32)>,
    node_overflow: HashMap<i32, u32>,
    node_count: usize,
    attr_creation_realm: HashMap<(i32, String, String), u32>,
    node_attr_keys: HashMap<i32, Vec<(String, String)>>,
}

impl Default for CreationRealmRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CreationRealmRegistry {
    pub(crate) fn new() -> Self {
        Self {
            next_realm_id: 1,
            realm_dense: Vec::new(),
            realm_overflow: HashMap::new(),
            active_realm_count: 0,
            disposed_realm_count: 0,
            node_dense: Vec::new(),
            node_overflow: HashMap::new(),
            node_count: 0,
            attr_creation_realm: HashMap::new(),
            node_attr_keys: HashMap::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.next_realm_id = 1;
        self.realm_dense.clear();
        self.realm_overflow.clear();
        self.active_realm_count = 0;
        self.disposed_realm_count = 0;
        self.node_dense.clear();
        self.node_overflow.clear();
        self.node_count = 0;
        self.attr_creation_realm.clear();
        self.node_attr_keys.clear();
    }

    #[inline(always)]
    fn dense_index(nid: i32) -> Option<usize> {
        if nid < 0 {
            return None;
        }
        let idx = (nid as usize) & SLOT_INDEX_MASK;
        (idx < DENSE_SLOT_CAP).then_some(idx)
    }

    #[inline(always)]
    fn proto_get(&self, rid: u32) -> Option<&RealmProtoEntry> {
        let idx = rid as usize;
        if idx < REALM_DENSE_CAP {
            self.realm_dense.get(idx).and_then(Option::as_ref)
        } else {
            self.realm_overflow.get(&rid)
        }
    }

    #[inline(always)]
    fn proto_get_mut(&mut self, rid: u32) -> Option<&mut RealmProtoEntry> {
        let idx = rid as usize;
        if idx < REALM_DENSE_CAP {
            self.realm_dense.get_mut(idx).and_then(Option::as_mut)
        } else {
            self.realm_overflow.get_mut(&rid)
        }
    }

    #[inline(always)]
    fn proto_contains(&self, rid: u32) -> bool {
        self.proto_get(rid).is_some()
    }

    fn proto_insert(&mut self, rid: u32, entry: RealmProtoEntry) {
        let new_disposed = entry.disposed;
        let idx = rid as usize;
        let prev = if idx < REALM_DENSE_CAP {
            if idx >= self.realm_dense.len() {
                self.realm_dense.resize_with(idx + 1, || None);
            }
            self.realm_dense[idx].replace(entry)
        } else {
            self.realm_overflow.insert(rid, entry)
        };
        match prev {
            None => self.active_realm_count += 1,
            Some(old) if old.disposed => {
                self.disposed_realm_count = self.disposed_realm_count.saturating_sub(1);
            }
            Some(_) => {}
        }
        if new_disposed {
            self.disposed_realm_count += 1;
        }
    }

    fn proto_remove(&mut self, rid: u32) {
        let idx = rid as usize;
        let removed = if idx < REALM_DENSE_CAP {
            self.realm_dense.get_mut(idx).and_then(Option::take)
        } else {
            self.realm_overflow.remove(&rid)
        };
        if let Some(entry) = removed {
            self.active_realm_count = self.active_realm_count.saturating_sub(1);
            if entry.disposed {
                self.disposed_realm_count = self.disposed_realm_count.saturating_sub(1);
            }
        }
    }

    #[inline(always)]
    pub(crate) fn has_disposed_realms(&self) -> bool {
        self.disposed_realm_count > 0
    }

    #[inline(always)]
    pub(crate) fn is_active(&self) -> bool {
        self.active_realm_count > 0
    }

    #[inline(always)]
    #[allow(dead_code)]
    pub(crate) fn active_realm_count(&self) -> usize {
        self.active_realm_count
    }

    #[inline(always)]
    #[allow(dead_code)]
    pub(crate) fn tracked_node_count(&self) -> usize {
        self.node_count
    }

    /// Reap any stale `node_dense`/`node_overflow` entries belonging to
    /// already-disposed realms whose `NodeId` has already been freed from
    /// `DomTree`, dropping any disposed `RealmProtoEntry` whose refcounts reach 0.
    ///
    /// Cost is O(1) when no disposed realms exist, and O(surviving disposed
    /// nodes) on every repeat call after each disposed realm's one-time index
    /// pass (eliminating repeated full-arena `node_dense` scans across multi-suite
    /// iframe churn).
    pub(crate) fn reap_stale_disposed_realms(&mut self, view: &diting_dom::DomReadView<'_>) {
        if self.disposed_realm_count == 0 {
            return;
        }
        let mut zero_ref_rids: Vec<u32> = Vec::new();
        let mut indexed_rids: Vec<u32> = Vec::new();
        let mut unindexed_rids: Vec<u32> = Vec::new();
        let mut unindexed_mask = [0u64; REALM_DENSE_CAP / 64];
        let mut has_unindexed_overflow = false;
        for (idx, slot) in self.realm_dense.iter().enumerate() {
            if let Some(entry) = slot
                && entry.disposed
            {
                let rid = idx as u32;
                if entry.live_nodes == 0
                    && entry.live_attrs == 0
                    && (!entry.dom_backed || view.realm_ref_count(rid) == 0)
                {
                    zero_ref_rids.push(rid);
                } else if entry.live_nodes == 0 {
                    // Only `dom_backed` or `live_attrs` refs remain; no `node_dense` scan needed.
                } else if entry.disposed_nids.is_some() {
                    indexed_rids.push(rid);
                } else {
                    unindexed_rids.push(rid);
                    unindexed_mask[idx >> 6] |= 1u64 << (idx & 63);
                }
            }
        }
        for (&rid, entry) in &self.realm_overflow {
            if entry.disposed {
                if entry.live_nodes == 0
                    && entry.live_attrs == 0
                    && (!entry.dom_backed || view.realm_ref_count(rid) == 0)
                {
                    zero_ref_rids.push(rid);
                } else if entry.live_nodes == 0 {
                } else if entry.disposed_nids.is_some() {
                    indexed_rids.push(rid);
                } else {
                    unindexed_rids.push(rid);
                    has_unindexed_overflow = true;
                }
            }
        }
        for rid in zero_ref_rids {
            self.proto_remove(rid);
        }
        if indexed_rids.is_empty() && unindexed_rids.is_empty() {
            return;
        }

        const LIVE_PROBE_LIMIT: usize = 64;
        const LIVE_BURST_STOP: usize = 256;
        let mut dead_nids: Vec<i32> = Vec::new();
        for &rid in &indexed_rids {
            let Some((mut list, cursor)) = self
                .proto_get_mut(rid)
                .and_then(|e| e.disposed_nids.take().map(|l| (l, e.reap_cursor)))
            else {
                continue;
            };
            let full_pass = list.len() <= LIVE_PROBE_LIMIT;
            let mut i = if full_pass || cursor >= list.len() {
                0
            } else {
                cursor
            };
            let mut found_dead = 0usize;
            let mut consecutive_live = 0usize;
            while i < list.len() {
                let nid = list[i];
                let still_ours = if let Some(didx) = Self::dense_index(nid) {
                    self.node_dense
                        .get(didx)
                        .is_some_and(|&(sn, sr)| sr == rid && sn == nid)
                } else {
                    self.node_overflow.get(&nid).copied() == Some(rid)
                };
                if !still_ours {
                    list.swap_remove(i);
                    found_dead += 1;
                    consecutive_live = 0;
                } else if view.get(diting_dom::NodeId::new(nid as u32)).is_none() {
                    dead_nids.push(nid);
                    list.swap_remove(i);
                    found_dead += 1;
                    consecutive_live = 0;
                } else {
                    i += 1;
                    consecutive_live += 1;
                    if !full_pass {
                        let limit = if found_dead == 0 {
                            LIVE_PROBE_LIMIT
                        } else {
                            LIVE_BURST_STOP
                        };
                        if consecutive_live >= limit {
                            break;
                        }
                    }
                }
            }
            let next_cursor = if i >= list.len() { 0 } else { i };
            if let Some(entry) = self.proto_get_mut(rid) {
                entry.disposed_nids = Some(list);
                entry.reap_cursor = next_cursor;
            }
        }

        if !unindexed_rids.is_empty() {
            for &rid in &unindexed_rids {
                if let Some(entry) = self.proto_get_mut(rid) {
                    entry.disposed_nids = Some(Vec::new());
                }
            }
            if self.node_count > 0 {
                let is_unindexed = |rid: u32| -> bool {
                    let idx = rid as usize;
                    if idx < REALM_DENSE_CAP {
                        ((unindexed_mask[idx >> 6] >> (idx & 63)) & 1) != 0
                    } else {
                        has_unindexed_overflow && unindexed_rids.contains(&rid)
                    }
                };
                let mut live_pairs: Vec<(u32, i32)> = Vec::new();
                for &(nid, rid) in &self.node_dense {
                    if rid != 0 && is_unindexed(rid) {
                        if view.get(diting_dom::NodeId::new(nid as u32)).is_none() {
                            dead_nids.push(nid);
                        } else {
                            live_pairs.push((rid, nid));
                        }
                    }
                }
                if !self.node_overflow.is_empty() {
                    for (&nid, &rid) in &self.node_overflow {
                        if rid != 0 && is_unindexed(rid) {
                            if view.get(diting_dom::NodeId::new(nid as u32)).is_none() {
                                dead_nids.push(nid);
                            } else {
                                live_pairs.push((rid, nid));
                            }
                        }
                    }
                }
                for (rid, nid) in live_pairs {
                    if let Some(entry) = self.proto_get_mut(rid)
                        && let Some(ref mut list) = entry.disposed_nids
                    {
                        list.push(nid);
                    }
                }
            }
        }

        if !dead_nids.is_empty() {
            self.purge_nids_slice(&dead_nids);
        }
        for rid in indexed_rids.into_iter().chain(unindexed_rids) {
            let drop_now = self.proto_get(rid).is_some_and(|e| {
                e.disposed
                    && e.live_nodes == 0
                    && e.live_attrs == 0
                    && (!e.dom_backed || view.realm_ref_count(rid) == 0)
            });
            if drop_now {
                self.proto_remove(rid);
            }
        }
    }

    /// O(disposed_realms) fast drop for disposed `dom_backed` realms whose last
    /// `DomTree` root/override refcount just hit zero during bulk free.
    pub(crate) fn drop_dead_disposed_realms_with_view(
        &mut self,
        view: &diting_dom::DomReadView<'_>,
    ) {
        if self.disposed_realm_count == 0 {
            return;
        }
        let mut to_drop = Vec::new();
        for (idx, slot) in self.realm_dense.iter().enumerate() {
            if let Some(e) = slot
                && e.disposed
                && e.live_nodes == 0
                && e.live_attrs == 0
                && (!e.dom_backed || view.realm_ref_count(idx as u32) == 0)
            {
                to_drop.push(idx as u32);
            }
        }
        for (&rid, e) in &self.realm_overflow {
            if e.disposed
                && e.live_nodes == 0
                && e.live_attrs == 0
                && (!e.dom_backed || view.realm_ref_count(rid) == 0)
            {
                to_drop.push(rid);
            }
        }
        for rid in to_drop {
            self.proto_remove(rid);
        }
    }

    #[inline(always)]
    pub(crate) fn mark_dom_backed(&mut self, rid: u32) -> bool {
        if let Some(entry) = self.proto_get_mut(rid) {
            entry.dom_backed = true;
            true
        } else {
            false
        }
    }

    #[inline(always)]
    pub(crate) fn has_any_tracked_nodes_or_attrs(&self) -> bool {
        self.node_count > 0 || !self.attr_creation_realm.is_empty()
    }

    pub(crate) fn register_realm(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        win: Local<'_, v8::Object>,
        proto_map: Local<'_, v8::Map>,
    ) -> u32 {
        let mut rid = self.next_realm_id.max(1);
        while self.proto_contains(rid) {
            rid = rid.wrapping_add(1).max(1);
        }
        self.next_realm_id = rid.wrapping_add(1).max(1);
        let entry = RealmProtoEntry {
            proto_map: v8::Global::new(scope, proto_map),
            live_win: Some(v8::Weak::new(scope, win)),
            ctx_templates: Vec::new(),
            last_ctx_idx: Cell::new(0),
            live_nodes: 0,
            live_attrs: 0,
            disposed: false,
            dom_backed: false,
            disposed_nids: None,
            reap_cursor: 0,
        };
        self.proto_insert(rid, entry);
        rid
    }

    pub(crate) fn mark_disposed_with_view(
        &mut self,
        rid: u32,
        view: Option<&diting_dom::DomReadView<'_>>,
    ) {
        if rid == 0 {
            return;
        }
        let (newly_disposed, should_drop) = if let Some(entry) = self.proto_get_mut(rid) {
            let newly = !entry.disposed;
            entry.disposed = true;
            entry.live_win = None;
            entry.ctx_templates.clear();
            let dom_zero = !entry.dom_backed || view.is_some_and(|v| v.realm_ref_count(rid) == 0);
            (
                newly,
                entry.live_nodes == 0 && entry.live_attrs == 0 && dom_zero,
            )
        } else {
            (false, false)
        };
        if newly_disposed {
            self.disposed_realm_count += 1;
        }
        if should_drop {
            self.proto_remove(rid);
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn mark_disposed(&mut self, rid: u32) {
        self.mark_disposed_with_view(rid, None);
    }

    #[inline(always)]
    pub(super) fn cached_html_tag_entry(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        rid: u32,
        tag_id: u8,
        single_ctx_fast: bool,
    ) -> Option<(&v8::Global<v8::ObjectTemplate>, *const v8::ObjectTemplate)> {
        if rid == 0 || tag_id == 0 || tag_id == HTML_TAG_FORM || tag_id == HTML_TAG_SELECT {
            return None;
        }
        find_ctx_templates(self.proto_get(rid)?, scope, single_ctx_fast)?
            .html_tag_templates
            .get((tag_id - 1) as usize)
            .and_then(Option::as_ref)
            .map(|c| (&c.tmpl, c.ptr))
    }

    #[inline(always)]
    pub(super) fn cached_leaf_entry(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        rid: u32,
        slot: usize,
        single_ctx_fast: bool,
    ) -> Option<(&v8::Global<v8::ObjectTemplate>, *const v8::ObjectTemplate)> {
        if rid == 0 || slot >= super::table::LEAF_DOM_SLOT_COUNT {
            return None;
        }
        find_ctx_templates(self.proto_get(rid)?, scope, single_ctx_fast)?.leaf_templates[slot]
            .as_ref()
            .map(|c| (&c.tmpl, c.ptr))
    }

    #[inline]
    pub(crate) fn cached_html_tag_template_fast<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        rid: u32,
        tag_id: u8,
        single_ctx_fast: bool,
    ) -> Option<Local<'s, v8::ObjectTemplate>> {
        let (g, _) = self.cached_html_tag_entry(scope, rid, tag_id, single_ctx_fast)?;
        Some(Local::new(scope, g))
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn cached_html_tag_template<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        rid: u32,
        tag_id: u8,
    ) -> Option<Local<'s, v8::ObjectTemplate>> {
        self.cached_html_tag_template_fast(scope, rid, tag_id, false)
    }

    #[inline]
    pub(crate) fn store_html_tag_template_with_top(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        rid: u32,
        tag_id: u8,
        tmpl: Local<'_, v8::ObjectTemplate>,
        alloc_fn: Local<'_, v8::Function>,
        is_top_ctx: bool,
    ) {
        if rid == 0 || tag_id == 0 || tag_id == HTML_TAG_FORM || tag_id == HTML_TAG_SELECT {
            return;
        }
        let Some(entry) = self.proto_get_mut(rid) else {
            return;
        };
        if entry.disposed {
            return;
        }
        let Some(ct_idx) = ensure_ctx_templates_idx(entry, scope, is_top_ctx) else {
            return;
        };
        let ct = &mut entry.ctx_templates[ct_idx];
        let idx = (tag_id - 1) as usize;
        if ct.html_tag_templates.len() <= idx {
            ct.html_tag_templates
                .resize_with(KNOWN_HTML_TAGS.len(), || None);
        }
        ct.html_tag_templates[idx] = Some(make_cached_tmpl(scope, tmpl, alloc_fn));
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn store_html_tag_template(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        rid: u32,
        tag_id: u8,
        tmpl: Local<'_, v8::ObjectTemplate>,
        alloc_fn: Local<'_, v8::Function>,
    ) {
        self.store_html_tag_template_with_top(scope, rid, tag_id, tmpl, alloc_fn, false);
    }

    #[inline]
    pub(crate) fn cached_leaf_template_fast<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        rid: u32,
        slot: usize,
        single_ctx_fast: bool,
    ) -> Option<Local<'s, v8::ObjectTemplate>> {
        let (g, _) = self.cached_leaf_entry(scope, rid, slot, single_ctx_fast)?;
        Some(Local::new(scope, g))
    }

    #[inline]
    pub(crate) fn store_leaf_template_with_top(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        rid: u32,
        slot: usize,
        tmpl: Local<'_, v8::ObjectTemplate>,
        alloc_fn: Local<'_, v8::Function>,
        is_top_ctx: bool,
    ) {
        if rid == 0 || slot >= super::table::LEAF_DOM_SLOT_COUNT {
            return;
        }
        let Some(entry) = self.proto_get_mut(rid) else {
            return;
        };
        if entry.disposed {
            return;
        }
        let Some(ct_idx) = ensure_ctx_templates_idx(entry, scope, is_top_ctx) else {
            return;
        };
        entry.ctx_templates[ct_idx].leaf_templates[slot] =
            Some(make_cached_tmpl(scope, tmpl, alloc_fn));
    }

    #[inline]
    fn dec_node_ref_by(&mut self, rid: u32, count: u32) {
        let should_drop = if let Some(entry) = self.proto_get_mut(rid) {
            entry.live_nodes = entry.live_nodes.saturating_sub(count);
            entry.disposed && !entry.dom_backed && entry.live_nodes == 0 && entry.live_attrs == 0
        } else {
            false
        };
        if should_drop {
            self.proto_remove(rid);
        }
    }

    #[inline]
    fn dec_node_ref(&mut self, rid: u32) {
        self.dec_node_ref_by(rid, 1);
    }

    fn dec_attr_ref(&mut self, rid: u32) {
        if rid == 0 {
            return;
        }
        let should_drop = if let Some(entry) = self.proto_get_mut(rid) {
            entry.live_attrs = entry.live_attrs.saturating_sub(1);
            entry.disposed && !entry.dom_backed && entry.live_nodes == 0 && entry.live_attrs == 0
        } else {
            false
        };
        if should_drop {
            self.proto_remove(rid);
        }
    }

    #[inline]
    fn stamp_one_unchecked(&mut self, nid: i32, rid: u32) -> bool {
        let mut dec_old: Option<u32> = None;
        if let Some(idx) = Self::dense_index(nid) {
            if idx >= self.node_dense.len() {
                let target = (idx + 1)
                    .max(self.node_dense.len().saturating_mul(2))
                    .min(DENSE_SLOT_CAP);
                self.node_dense.resize(target, (0, 0));
            }
            let (old_nid, old_rid) = self.node_dense[idx];
            if old_rid != 0 {
                if old_nid == nid && old_rid == rid {
                    return false;
                }
                dec_old = Some(old_rid);
            } else {
                self.node_count += 1;
            }
            self.node_dense[idx] = (nid, rid);
        } else if let Some(&old_rid) = self.node_overflow.get(&nid) {
            if old_rid == rid {
                return false;
            }
            dec_old = Some(old_rid);
            self.node_overflow.insert(nid, rid);
        } else {
            self.node_overflow.insert(nid, rid);
            self.node_count += 1;
        }
        if let Some(old_rid) = dec_old {
            self.dec_node_ref(old_rid);
        }
        true
    }

    pub(crate) fn set_node_realm(&mut self, nid: i32, rid: u32) {
        if nid < 0 || rid == 0 || !self.proto_contains(rid) {
            return;
        }
        if self.stamp_one_unchecked(nid, rid)
            && let Some(entry) = self.proto_get_mut(rid)
        {
            entry.live_nodes = entry.live_nodes.saturating_add(1);
            if let Some(ref mut list) = entry.disposed_nids {
                list.push(nid);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_node_realm_batch(&mut self, nids: &[i32], rid: u32, skip_nid: Option<i32>) {
        if rid == 0 || nids.is_empty() || !self.proto_contains(rid) {
            return;
        }
        let mut added: u32 = 0;
        for &nid in nids {
            if nid >= 0 && skip_nid != Some(nid) && self.stamp_one_unchecked(nid, rid) {
                added = added.saturating_add(1);
            }
        }
        if added > 0
            && let Some(entry) = self.proto_get_mut(rid)
        {
            entry.live_nodes = entry.live_nodes.saturating_add(added);
            if entry.disposed {
                entry.disposed_nids = None;
            }
        }
    }

    #[inline(always)]
    pub(crate) fn node_realm(&self, nid: i32) -> u32 {
        if self.node_count == 0 || nid < 0 {
            return 0;
        }
        if let Some(idx) = Self::dense_index(nid) {
            if let Some(&(stored_nid, rid)) = self.node_dense.get(idx)
                && rid != 0
                && stored_nid == nid
            {
                return rid;
            }
            return 0;
        }
        self.node_overflow.get(&nid).copied().unwrap_or(0)
    }

    #[inline]
    fn remove_node_realm(&mut self, nid: i32) -> Option<u32> {
        if self.node_count == 0 || nid < 0 {
            return None;
        }
        if let Some(idx) = Self::dense_index(nid) {
            if let Some(slot) = self.node_dense.get_mut(idx)
                && slot.1 != 0
                && slot.0 == nid
            {
                let rid = slot.1;
                *slot = (0, 0);
                self.node_count = self.node_count.saturating_sub(1);
                return Some(rid);
            }
            return None;
        }
        self.node_overflow.remove(&nid).inspect(|_| {
            self.node_count = self.node_count.saturating_sub(1);
        })
    }

    /// Record an attribute's creation realm as a sparse override whenever it
    /// differs from the owning element's `node_realm(nid)`. Same-realm writes
    /// (99.9% of iframe `innerHTML`/`setAttribute`/`className`/`classList`)
    /// inherit `node_realm(nid)` with zero HashMap or String allocations.
    pub(crate) fn record_attr_realm_with_node_rid(
        &mut self,
        nid: i32,
        ns: &str,
        local: &str,
        rid: u32,
        node_rid: u32,
    ) {
        if nid < 0 {
            return;
        }
        if rid == node_rid {
            return;
        }
        if rid != 0 && !self.proto_contains(rid) {
            return;
        }
        let key = (nid, ns.to_string(), local.to_string());
        if self.attr_creation_realm.contains_key(&key) {
            return;
        }
        self.attr_creation_realm.insert(key, rid);
        self.node_attr_keys
            .entry(nid)
            .or_default()
            .push((ns.to_string(), local.to_string()));
        if rid != 0
            && let Some(entry) = self.proto_get_mut(rid)
        {
            entry.live_attrs = entry.live_attrs.saturating_add(1);
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn record_attr_realm(&mut self, nid: i32, ns: &str, local: &str, rid: u32) {
        let node_rid = self.node_realm(nid);
        self.record_attr_realm_with_node_rid(nid, ns, local, rid, node_rid);
    }

    pub(crate) fn attr_realm_with_node_rid(
        &self,
        nid: i32,
        ns: &str,
        local: &str,
        node_rid: u32,
    ) -> u32 {
        if nid < 0 {
            return 0;
        }
        if !self.attr_creation_realm.is_empty() && self.node_attr_keys.contains_key(&nid) {
            let key = (nid, ns.to_string(), local.to_string());
            if let Some(&rid) = self.attr_creation_realm.get(&key) {
                return rid;
            }
        }
        node_rid
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn attr_realm(&self, nid: i32, ns: &str, local: &str) -> u32 {
        self.attr_realm_with_node_rid(nid, ns, local, self.node_realm(nid))
    }

    pub(crate) fn remove_attr_realm(&mut self, nid: i32, ns: &str, local: &str) {
        if self.attr_creation_realm.is_empty() || nid < 0 || !self.node_attr_keys.contains_key(&nid)
        {
            return;
        }
        let key = (nid, ns.to_string(), local.to_string());
        if let Some(rid) = self.attr_creation_realm.remove(&key) {
            if let Some(keys) = self.node_attr_keys.get_mut(&nid) {
                keys.retain(|(k_ns, k_loc)| k_ns != ns || k_loc != local);
                if keys.is_empty() {
                    self.node_attr_keys.remove(&nid);
                }
            }
            self.dec_attr_ref(rid);
        }
    }

    #[cfg(test)]
    pub(crate) fn purge_freed_nids(&mut self, nids: &[i32]) {
        self.purge_nids_slice(nids);
    }

    /// Batched purge over a pre-collected slice of `nid`s (e.g. visited during
    /// `has_live_in_subtree_view`), collapsing consecutive same-realm refcount
    /// decrements into a single `proto_get_mut` per realm run.
    pub(super) fn purge_nids_slice(&mut self, nids: &[i32]) {
        if nids.is_empty() || !self.has_any_tracked_nodes_or_attrs() {
            return;
        }
        let has_attr_keys = !self.node_attr_keys.is_empty();
        let mut run_rid: u32 = 0;
        let mut run_count: u32 = 0;
        for &nid in nids {
            if let Some(rid) = self.remove_node_realm(nid) {
                if rid == run_rid {
                    run_count = run_count.saturating_add(1);
                } else {
                    if run_count > 0 {
                        self.dec_node_ref_by(run_rid, run_count);
                    }
                    run_rid = rid;
                    run_count = 1;
                }
            }
            if has_attr_keys && let Some(keys) = self.node_attr_keys.remove(&nid) {
                for (ns, local) in keys {
                    if let Some(rid) = self.attr_creation_realm.remove(&(nid, ns, local)) {
                        self.dec_attr_ref(rid);
                    }
                }
            }
        }
        if run_count > 0 {
            self.dec_node_ref_by(run_rid, run_count);
        }
    }

    pub(crate) fn lookup<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        rid: u32,
    ) -> Option<(Local<'s, v8::Map>, Option<Local<'s, v8::Object>>)> {
        let entry = self.proto_get(rid)?;
        let map = Local::new(scope, &entry.proto_map);
        let live_win = if entry.disposed {
            None
        } else {
            entry.live_win.as_ref().and_then(|w| w.to_local(scope))
        };
        Some((map, live_win))
    }
}

#[inline]
pub(crate) fn has_creation_realms(scope: &v8::PinScope<'_, '_>) -> bool {
    with_wrappers_ref(scope, |tbl| tbl.borrow().creation_realms.is_active()).unwrap_or(false)
}

/// Reap any stale `node_dense`/`node_overflow` entries for already-disposed
/// creation realms whose `DomTree` nodes are already gone.
pub(crate) fn reap_stale_disposed_creation_realms(scope: &v8::PinScope<'_, '_>) {
    let has_disposed = with_wrappers_ref(scope, |tbl| {
        tbl.borrow().creation_realms.has_disposed_realms()
    })
    .unwrap_or(false);
    if !has_disposed {
        return;
    }
    let _ = with_fast_realm(scope, |st| {
        let dom_g = st.dom_tree.borrow();
        let Some(dom) = dom_g.as_ref() else {
            return;
        };
        let view = dom.read_view();
        st.dom_wrappers
            .borrow_mut()
            .creation_realms
            .reap_stale_disposed_realms(&view);
    });
}

#[allow(dead_code)]
pub(crate) fn creation_realm_stats(scope: &v8::PinScope<'_, '_>) -> (usize, usize) {
    with_wrappers_ref(scope, |tbl| {
        let cr = &tbl.borrow().creation_realms;
        (cr.active_realm_count(), cr.tracked_node_count())
    })
    .unwrap_or((0, 0))
}

pub(crate) fn register_creation_realm(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
    proto_map: Local<'_, v8::Map>,
) -> u32 {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        tbl.borrow_mut()
            .creation_realms
            .register_realm(scope, win, proto_map)
    })
    .unwrap_or(0)
}

pub(crate) fn mark_creation_realm_disposed(scope: &v8::PinScope<'_, '_>, rid: u32) {
    if rid == 0 {
        return;
    }
    let _ = with_fast_realm(scope, |st| {
        let dom_g = st.dom_tree.borrow();
        let view = dom_g.as_ref().map(|d| d.read_view());
        st.dom_wrappers
            .borrow_mut()
            .creation_realms
            .mark_disposed_with_view(rid, view.as_ref());
    });
}

pub(crate) fn lookup_creation_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rid: u32,
) -> Option<(Local<'s, v8::Map>, Option<Local<'s, v8::Object>>)> {
    if rid == 0 {
        return None;
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        tbl.borrow().creation_realms.lookup(scope, rid)
    })
    .flatten()
}

pub(crate) fn record_node_creation_realm(scope: &v8::PinScope<'_, '_>, nid: i32, rid: u32) {
    if nid < 0 || rid == 0 {
        return;
    }
    let _ = with_fast_realm(scope, |st| {
        let dom_opt = st.dom_tree.borrow().clone();
        if let Some(dom) = dom_opt {
            if st
                .dom_wrappers
                .borrow_mut()
                .creation_realms
                .mark_dom_backed(rid)
            {
                dom.set_node_realm(diting_dom::NodeId::new(nid as u32), rid);
            }
        } else {
            st.dom_wrappers
                .borrow_mut()
                .creation_realms
                .set_node_realm(nid, rid);
        }
    });
}

#[inline]
pub(crate) fn node_creation_realm(scope: &v8::PinScope<'_, '_>, nid: i32) -> u32 {
    if nid < 0 {
        return 0;
    }
    with_fast_realm(scope, |st| {
        let tbl = st.dom_wrappers.borrow();
        let cr = &tbl.creation_realms;
        if !cr.is_active() {
            return 0;
        }
        let r = cr.node_realm(nid);
        if r != 0 {
            return r;
        }
        drop(tbl);
        let dom_g = st.dom_tree.borrow();
        dom_g.as_ref().map_or(0, |d| {
            d.read_view()
                .effective_node_realm(diting_dom::NodeId::new(nid as u32))
        })
    })
    .unwrap_or(0)
}

pub(crate) fn record_attr_creation_realm(
    scope: &v8::PinScope<'_, '_>,
    nid: i32,
    ns: &str,
    local: &str,
    rid: u32,
) {
    if nid < 0 {
        return;
    }
    let _ = with_fast_realm(scope, |st| {
        let tbl_rid = st.dom_wrappers.borrow().creation_realms.node_realm(nid);
        let node_rid = if tbl_rid != 0 {
            tbl_rid
        } else {
            st.dom_tree.borrow().as_ref().map_or(0, |d| {
                d.read_view()
                    .effective_node_realm(diting_dom::NodeId::new(nid as u32))
            })
        };
        st.dom_wrappers
            .borrow_mut()
            .creation_realms
            .record_attr_realm_with_node_rid(nid, ns, local, rid, node_rid);
    });
}

#[inline]
pub(crate) fn attr_creation_realm(
    scope: &v8::PinScope<'_, '_>,
    nid: i32,
    ns: &str,
    local: &str,
) -> u32 {
    if nid < 0 {
        return 0;
    }
    with_fast_realm(scope, |st| {
        let tbl = st.dom_wrappers.borrow();
        let cr = &tbl.creation_realms;
        if !cr.is_active() {
            return 0;
        }
        if !cr.attr_creation_realm.is_empty() && cr.node_attr_keys.contains_key(&nid) {
            let key = (nid, ns.to_string(), local.to_string());
            if let Some(&rid) = cr.attr_creation_realm.get(&key) {
                return rid;
            }
        }
        let r = cr.node_realm(nid);
        if r != 0 {
            return r;
        }
        drop(tbl);
        st.dom_tree.borrow().as_ref().map_or(0, |d| {
            d.read_view()
                .effective_node_realm(diting_dom::NodeId::new(nid as u32))
        })
    })
    .unwrap_or(0)
}

pub(crate) fn remove_attr_creation_realm(
    scope: &v8::PinScope<'_, '_>,
    nid: i32,
    ns: &str,
    local: &str,
) {
    if nid < 0 {
        return;
    }
    let _ = with_fast_realm(scope, |st| {
        let check_disposed = {
            let mut tbl = st.dom_wrappers.borrow_mut();
            tbl.creation_realms.remove_attr_realm(nid, ns, local);
            tbl.creation_realms.has_disposed_realms()
        };
        if check_disposed && let Some(dom) = st.dom_tree.borrow().as_ref() {
            let view = dom.read_view();
            st.dom_wrappers
                .borrow_mut()
                .creation_realms
                .drop_dead_disposed_realms_with_view(&view);
        }
    });
}

/// Stamp creation realm `rid` onto every node in the DOM subtree rooted at
/// `root_nid` (optionally excluding `root_nid` itself). Attributes parsed with
/// those elements inherit `node_realm(nid)` automatically with zero per-attr
/// allocations.
pub(crate) fn stamp_subtree_creation_realm(
    scope: &v8::PinScope<'_, '_>,
    root_nid: i32,
    rid: u32,
    include_root: bool,
) {
    if root_nid < 0 || rid == 0 {
        return;
    }
    let _ = with_fast_realm(scope, |st| {
        if !st
            .dom_wrappers
            .borrow_mut()
            .creation_realms
            .mark_dom_backed(rid)
        {
            return;
        }
        let dom_g = st.dom_tree.borrow();
        if let Some(dom) = dom_g.as_ref() {
            dom.stamp_subtree_realm(diting_dom::NodeId::new(root_nid as u32), rid, include_root);
        }
    });
}

#[inline]
pub(crate) fn cached_realm_html_tag_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rid: u32,
    tag_id: u8,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    if rid == 0 || tag_id == 0 {
        return None;
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        t.creation_realms
            .cached_html_tag_template_fast(scope, rid, tag_id, t.single_v8_ctx_fast())
    })
    .flatten()
}

#[inline]
pub(crate) fn store_realm_html_tag_template(
    scope: &mut v8::PinScope<'_, '_>,
    rid: u32,
    tag_id: u8,
    tmpl: Local<'_, v8::ObjectTemplate>,
    alloc_fn: Local<'_, v8::Function>,
) {
    if rid == 0 || tag_id == 0 {
        return;
    }
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let top = t.single_v8_ctx_fast();
        t.creation_realms
            .store_html_tag_template_with_top(scope, rid, tag_id, tmpl, alloc_fn, top);
    });
}

#[inline]
pub(crate) fn cached_realm_leaf_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rid: u32,
    slot: usize,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    if rid == 0 || slot >= super::table::LEAF_DOM_SLOT_COUNT {
        return None;
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        t.creation_realms
            .cached_leaf_template_fast(scope, rid, slot, t.single_v8_ctx_fast())
    })
    .flatten()
}

#[inline]
pub(crate) fn store_realm_leaf_template(
    scope: &mut v8::PinScope<'_, '_>,
    rid: u32,
    slot: usize,
    tmpl: Local<'_, v8::ObjectTemplate>,
    alloc_fn: Local<'_, v8::Function>,
) {
    if rid == 0 || slot >= super::table::LEAF_DOM_SLOT_COUNT {
        return;
    }
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let top = t.single_v8_ctx_fast();
        t.creation_realms
            .store_leaf_template_with_top(scope, rid, slot, tmpl, alloc_fn, top);
    });
}

/// After `wrapper_birth` or `reproto_host_obj_to_realm` stamps a creation
/// realm's genuine mirror prototype (`PRIV_HOST_PROTO`) onto a plain HTML
/// element or `Text` node, cache a per-realm `ObjectTemplate` so subsequent
/// wraps/creations of that tag in that realm mint directly with the child
/// prototype (ZERO `set_prototype` and ZERO V8 hidden-class transitions).
pub(crate) fn maybe_cache_realm_template_from_obj(
    scope: &mut v8::PinScope<'_, '_>,
    nid_i32: i32,
    obj: Local<'_, v8::Object>,
) {
    if with_fast_realm(scope, |st| st.layout_host.borrow().is_some()) != Some(true)
        || !has_creation_realms(scope)
    {
        return;
    }
    let rid = node_creation_realm(scope, nid_i32);
    if rid == 0 {
        return;
    }
    let Some(brand) = super::dom_node_brand_fast(obj) else {
        return;
    };
    if (brand & super::DOM_BRAND_HTML) != 0 {
        let tag_id = super::dom_brand_tag_id(brand);
        if tag_id == 0
            || tag_id == HTML_TAG_FORM
            || tag_id == HTML_TAG_SELECT
            || cached_realm_html_tag_template(scope, rid, tag_id).is_some()
        {
            return;
        }
        let Some(proto) = obj
            .get_prototype(scope)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        if !crate::webidl::core::v8_util::priv_has(
            scope,
            proto,
            crate::webidl::iframe::iframe_proto::PRIV_HOST_PROTO,
        ) {
            return;
        }
        if let Some((tmpl, alloc_fn)) = super::build_dom_obj_template(scope, proto) {
            store_realm_html_tag_template(scope, rid, tag_id, tmpl, alloc_fn);
        }
    } else {
        let leaf_slot = if (brand & (super::DOM_BRAND_TEXT | super::DOM_BRAND_CDATA))
            == super::DOM_BRAND_TEXT
        {
            1
        } else if (brand & super::DOM_BRAND_COMMENT) != 0 {
            0
        } else if (brand & super::DOM_BRAND_SHADOW_ROOT) != 0 {
            super::table::LEAF_SLOT_SHADOW_ROOT
        } else if (brand & super::DOM_BRAND_FRAGMENT) != 0 {
            2
        } else {
            return;
        };
        if cached_realm_leaf_template(scope, rid, leaf_slot).is_some() {
            return;
        }
        let Some(proto) = obj
            .get_prototype(scope)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        if !crate::webidl::core::v8_util::priv_has(
            scope,
            proto,
            crate::webidl::iframe::iframe_proto::PRIV_HOST_PROTO,
        ) {
            return;
        }
        if let Some((tmpl, alloc_fn)) = super::build_dom_obj_template(scope, proto) {
            store_realm_leaf_template(scope, rid, leaf_slot, tmpl, alloc_fn);
        }
    }
}

/// Zero-V8-FFI helper for Fast API attribute setters (`fast_el_set_attr`,
/// `fast_el_class_name_set`): returns `true` iff any creation realm is active
/// AND either `nid` has a non-main creation realm (may need a `0` override on
/// cross-realm write) or `nid` is not connected to the main document.
#[inline]
pub(crate) fn needs_attr_realm_slow_path_by_addr(addr: usize, nid: i32) -> bool {
    crate::realm_state::with_active_realm_addr(addr, |st| {
        let tbl = st.dom_wrappers.borrow();
        let cr = &tbl.creation_realms;
        if !cr.is_active() {
            return false;
        }
        if cr.node_realm(nid) != 0 {
            return true;
        }
        drop(tbl);
        let dom_g = st.dom_tree.borrow();
        let Some(d) = dom_g.as_ref() else {
            return true;
        };
        let rv = d.read_view();
        let id = diting_dom::NodeId::new(nid as u32);
        rv.effective_node_realm(id) != 0 || !rv.is_connected(id)
    })
    .unwrap_or(false)
}

#[inline]
pub(crate) fn cached_iframe_root_realm(scope: &v8::PinScope<'_, '_>, root_nid: i32) -> Option<u32> {
    if root_nid < 0 {
        return None;
    }
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        t.is_iframe_root(root_nid)
            .then(|| t.iframe_root_realms.get(&root_nid).copied())
            .flatten()
    })
    .flatten()
}

#[inline]
pub(crate) fn store_iframe_root_realm(scope: &v8::PinScope<'_, '_>, root_nid: i32, rid: u32) {
    if root_nid < 0 || rid == 0 {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        if t.is_iframe_root(root_nid) {
            t.iframe_root_realms.insert(root_nid, rid);
        }
    });
}

/// Return all currently materialized live JS wrappers in the DOM subtree rooted at `root_nid`.
pub(crate) fn collect_live_subtree_wrappers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root_nid: i32,
) -> Vec<Local<'s, v8::Object>> {
    if root_nid < 0 {
        return Vec::new();
    }
    let nids = with_fast_dom_tree(scope, |dom| {
        super::table_gc::collect_subtree_nids(dom, root_nid)
    })
    .unwrap_or_else(|| vec![root_nid]);
    let mut out = Vec::new();
    for n in nids {
        if let Some(w) = wrapper_get_fast(scope, n) {
            out.push(w);
        }
    }
    out
}

/// RAII guard for `gc_defer_depth` so early returns or unwinds never leave DOM GC disabled.
pub(crate) struct GcDeferGuard {
    depth: Option<Rc<Cell<u32>>>,
}

impl Drop for GcDeferGuard {
    fn drop(&mut self) {
        if let Some(d) = self.depth.take() {
            d.set(d.get().saturating_sub(1));
        }
    }
}

pub(crate) fn defer_pending_gc_guard(scope: &v8::PinScope<'_, '_>) -> GcDeferGuard {
    let depth = with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        t.gc_defer_depth
            .set(t.gc_defer_depth.get().saturating_add(1));
        Rc::clone(&t.gc_defer_depth)
    });
    GcDeferGuard { depth }
}

/// Move MO-pinned subtree roots back onto `pending_gc` once MutationObserver records drain.
pub(crate) fn requeue_deferred_mo_gc(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let Ok(mut mo_q) = t.deferred_mo_gc.try_borrow_mut() else {
            return;
        };
        if mo_q.is_empty() {
            return;
        }
        if let Ok(mut q) = t.pending_gc.queue.try_borrow_mut() {
            q.extend(mo_q.drain(..));
            t.pending_gc.flag.set(true);
            t.pending_gc.auto_drain_ready.set(true);
            t.pending_gc.needs_arm.set(true);
        }
    });
}
