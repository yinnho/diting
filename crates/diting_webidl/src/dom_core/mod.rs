//! Per-realm pure-DOM engine core (`DomCore`) owned directly by
//! [`crate::WebidlRealmState`] (and shared with `diting_js::JsState` via `Rc`).
//!
//! Holds all pure-DOM registries and mutation pipelines — mutation epoch,
//! `NamedRegistry`, `MoRegistry`, Custom Elements tables, script-started set,
//! attribute/text/HTML/tree mutators, and preorder scans — so DOM operations
//! execute directly in `diting_webidl` with ZERO `LayoutStyleHost` vtable dispatch.

pub(crate) mod fast_html_parse;
mod fast_html_tables;
pub(crate) mod mo;
pub(crate) mod mutate;
mod mutate_bulk;
mod mutate_html;
pub(crate) mod named_reg;
pub(crate) mod scan;

use std::borrow::Borrow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::ops::Deref;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use diting_dom::{DomTree, NodeId};

use crate::layout_host::{
    DomAttrWrite, DomBulkInsertResult, DomDetachedHtmlResult, DomHtmlWrite, DomMoBatch,
    DomMoObserve, DomMoRecord, DomNamedBatchItem, DomScanPayload, LayoutStyleHost,
};

static NEXT_EXT_SHEETS_INSTANCE: AtomicU64 = AtomicU64::new(1);

/// Monotonically versioned stylesheet body map shared between `DomCore` and
/// `diting_js::JsState`.
///
/// Implements `Deref<Target = HashMap<String, String>>` so all read-only callers
/// work unchanged while mutators maintain exact `total_bytes` and bump `rev`
/// only when an entry actually changes, turning `ext_sheets_fingerprint` into
/// an O(1) integer read.
#[derive(Clone, Debug)]
pub struct VersionedExtSheets {
    map: HashMap<String, String>,
    total_bytes: usize,
    rev: u64,
}

impl Default for VersionedExtSheets {
    fn default() -> Self {
        Self::new()
    }
}

impl VersionedExtSheets {
    pub fn new() -> Self {
        let id = NEXT_EXT_SHEETS_INSTANCE.fetch_add(1, Ordering::Relaxed);
        Self {
            map: HashMap::new(),
            total_bytes: 0,
            rev: id << 32,
        }
    }

    pub fn from_map(map: HashMap<String, String>) -> Self {
        let id = NEXT_EXT_SHEETS_INSTANCE.fetch_add(1, Ordering::Relaxed);
        let total_bytes = map.values().map(String::len).sum();
        Self {
            map,
            total_bytes,
            rev: id << 32,
        }
    }

    #[inline]
    pub fn rev(&self) -> u64 {
        self.rev
    }

    #[inline]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn insert(&mut self, key: String, value: String) -> Option<String> {
        if self.map.get(&key).is_some_and(|old| old == &value) {
            return Some(value);
        }
        let new_len = value.len();
        let prev = self.map.insert(key, value);
        self.total_bytes = self
            .total_bytes
            .saturating_sub(prev.as_ref().map_or(0, String::len))
            .saturating_add(new_len);
        self.rev = self.rev.wrapping_add(1);
        prev
    }

    pub fn remove<Q>(&mut self, key: &Q) -> Option<String>
    where
        String: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let prev = self.map.remove(key)?;
        self.total_bytes = self.total_bytes.saturating_sub(prev.len());
        self.rev = self.rev.wrapping_add(1);
        Some(prev)
    }

    pub fn clear(&mut self) {
        if !self.map.is_empty() {
            self.map.clear();
            self.total_bytes = 0;
            self.rev = self.rev.wrapping_add(1);
        }
    }

    pub fn retain<F>(&mut self, mut f: F)
    where
        F: FnMut(&String, &mut String) -> bool,
    {
        let before_len = self.map.len();
        let mut bytes = 0usize;
        self.map.retain(|k, v| {
            let keep = f(k, v);
            if keep {
                bytes = bytes.saturating_add(v.len());
            }
            keep
        });
        if self.map.len() != before_len || bytes != self.total_bytes {
            self.total_bytes = bytes;
            self.rev = self.rev.wrapping_add(1);
        }
    }

    pub fn replace_all(&mut self, map: HashMap<String, String>) {
        if self.map.is_empty() && map.is_empty() {
            return;
        }
        self.total_bytes = map.values().map(String::len).sum();
        self.map = map;
        self.rev = self.rev.wrapping_add(1);
    }
}

impl Deref for VersionedExtSheets {
    type Target = HashMap<String, String>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl<'a> IntoIterator for &'a VersionedExtSheets {
    type Item = (&'a String, &'a String);
    type IntoIter = std::collections::hash_map::Iter<'a, String, String>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.map.iter()
    }
}

#[derive(Clone, Copy, Default)]
pub struct CeNodeState {
    pub upgraded: bool,
    pub connected: bool,
    pub registry: u32,
}

/// Shared pure-DOM engine state for one browsing-context realm.
pub struct DomCore {
    pub mutation_epoch: Cell<u64>,
    pub(crate) named_reg: RefCell<named_reg::NamedRegistry>,
    pub ce_state: RefCell<HashMap<NodeId, CeNodeState>>,
    pub has_ce: Cell<bool>,
    pub ce_next_registry: Cell<u32>,
    pub ce_observed: RefCell<HashMap<u32, HashMap<String, Vec<String>>>>,
    pub ce_node_reg: RefCell<HashMap<NodeId, u32>>,
    pub mo_registry: RefCell<mo::MoRegistry>,
    pub has_mo: Cell<bool>,
    pub already_started_scripts: RefCell<HashSet<NodeId>>,
    pub ext_sheets: Rc<RefCell<VersionedExtSheets>>,
    pub sheet_link_claims: Rc<RefCell<HashMap<NodeId, String>>>,
    /// Per-realm reusable scratch buffers for `fast_html_parse` (zero TLS).
    pub(crate) fast_parse_scratch: RefCell<fast_html_parse::FastParseScratch>,
    /// 4-slot ring of `(dom_tree_id, target, within_ss_ep, main_ss_ep)` recording
    /// detached targets whose last `innerHTML` succeeded via `fast_html_parse`
    /// with zero `<style>`/`<link>` descendants, letting repeat `innerHTML`
    /// skip full descendant stylesheet scans in O(1) while both stylesheet
    /// epochs remain unchanged.
    no_ss_inner_html: Cell<[(u64, NodeId, u64, u64); 4]>,
    no_ss_cursor: Cell<u8>,
}

impl Default for DomCore {
    fn default() -> Self {
        Self::new()
    }
}

impl DomCore {
    pub fn new() -> Self {
        Self {
            mutation_epoch: Cell::new(0),
            named_reg: RefCell::new(named_reg::NamedRegistry::default()),
            ce_state: RefCell::new(HashMap::new()),
            has_ce: Cell::new(false),
            ce_next_registry: Cell::new(1),
            ce_observed: RefCell::new(HashMap::new()),
            ce_node_reg: RefCell::new(HashMap::new()),
            mo_registry: RefCell::new(mo::MoRegistry::new()),
            has_mo: Cell::new(false),
            already_started_scripts: RefCell::new(HashSet::new()),
            ext_sheets: Rc::new(RefCell::new(VersionedExtSheets::new())),
            sheet_link_claims: Rc::new(RefCell::new(HashMap::new())),
            fast_parse_scratch: RefCell::new(fast_html_parse::FastParseScratch::new()),
            no_ss_inner_html: Cell::new([(0, NodeId::new(0), 0, 0); 4]),
            no_ss_cursor: Cell::new(0),
        }
    }

    #[inline(always)]
    pub(crate) fn no_ss_target_matches(
        &self,
        tree_id: u64,
        target: NodeId,
        within_ss_ep: u64,
        main_ss_ep: u64,
    ) -> bool {
        let slots = self.no_ss_inner_html.get();
        for &(tid, nid, w_ep, m_ep) in &slots {
            if tid == tree_id && nid == target && w_ep == within_ss_ep && m_ep == main_ss_ep {
                return true;
            }
        }
        false
    }

    #[inline(always)]
    pub(crate) fn record_no_ss_target(
        &self,
        tree_id: u64,
        target: NodeId,
        within_ss_ep: u64,
        main_ss_ep: u64,
    ) {
        let mut slots = self.no_ss_inner_html.get();
        for slot in &mut slots {
            if slot.0 == tree_id && slot.1 == target {
                *slot = (tree_id, target, within_ss_ep, main_ss_ep);
                self.no_ss_inner_html.set(slots);
                return;
            }
        }
        let cur = (self.no_ss_cursor.get() as usize) & 3;
        slots[cur] = (tree_id, target, within_ss_ep, main_ss_ep);
        self.no_ss_cursor.set(((cur + 1) & 3) as u8);
        self.no_ss_inner_html.set(slots);
    }

    #[inline(always)]
    pub(crate) fn clear_no_ss_target(&self, tree_id: u64, target: NodeId) {
        let mut slots = self.no_ss_inner_html.get();
        let mut changed = false;
        for slot in &mut slots {
            if slot.0 == tree_id && slot.1 == target {
                slot.0 = 0;
                changed = true;
            }
        }
        if changed {
            self.no_ss_inner_html.set(slots);
        }
    }

    #[inline]
    pub fn mutation_epoch(&self) -> u64 {
        self.mutation_epoch.get()
    }

    #[inline]
    pub fn bump_mutation_epoch(&self) {
        self.mutation_epoch
            .set(self.mutation_epoch.get().wrapping_add(1));
    }

    // --- Script start state ---

    pub fn mark_script_started(&self, dom: &DomTree, nid: i32) -> bool {
        if nid < 0 {
            return false;
        }
        let id = NodeId::new(nid as u32);
        if !mutate::node_is_script(dom, id) {
            return false;
        }
        self.already_started_scripts.borrow_mut().insert(id);
        true
    }

    pub fn mark_script_subtree_started(&self, dom: &DomTree, root: NodeId) {
        mutate::mark_script_subtree_started(self, dom, root);
    }

    pub fn node_is_script(dom: &DomTree, id: NodeId) -> bool {
        mutate::node_is_script(dom, id)
    }

    // --- Named Access ---

    pub fn named_lookup_ex(&self, dom: &DomTree, name: &str, doc: bool) -> Vec<(i32, bool)> {
        let mut reg = self.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        reg.lookup(dom, name, doc)
            .into_iter()
            .map(|(n, via)| (n.raw() as i32, via == "name"))
            .collect()
    }

    pub fn named_prime(&self, dom: &DomTree) -> (Vec<String>, Vec<String>) {
        let mut reg = self.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        (reg.all_window_names(dom), reg.all_document_names(dom))
    }

    /// Prime the named registry and return only document-level named properties
    /// (`<form>`/`<img>`/`<iframe>`/`<embed>`/`<object>`), skipping the window
    /// name list because `WindowProperties` resolves lazily via its Proxy traps.
    pub fn named_prime_document(&self, dom: &DomTree) -> Vec<String> {
        let mut reg = self.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        reg.all_document_names(dom)
    }

    pub fn named_resolve_batch(&self, dom: &DomTree, names: &[String]) -> Vec<DomNamedBatchItem> {
        let mut reg = self.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        names
            .iter()
            .map(|name| {
                let has_window = !reg.lookup(dom, name, false).is_empty();
                let doc_matches = reg
                    .lookup(dom, name, true)
                    .into_iter()
                    .map(|(nid, via)| (nid.raw() as i32, via == "name"))
                    .collect();
                DomNamedBatchItem {
                    has_window,
                    doc_matches,
                }
            })
            .collect()
    }

    // --- Custom Elements ---

    pub fn ce_registry_alloc(&self) -> u32 {
        let id = self.ce_next_registry.get();
        self.ce_next_registry.set(id + 1);
        id
    }

    pub fn ce_define_observed(&self, rid: u32, name: &str, observed: &[String]) {
        self.ce_observed
            .borrow_mut()
            .entry(rid)
            .or_default()
            .insert(name.to_string(), observed.to_vec());
    }

    pub fn ce_query(&self, nid: i32) -> (bool, bool, u32) {
        if nid < 0 {
            return (false, false, 0);
        }
        let st = self
            .ce_state
            .borrow()
            .get(&NodeId::new(nid as u32))
            .copied()
            .unwrap_or_default();
        (st.upgraded, st.connected, st.registry)
    }

    pub fn ce_mark(
        &self,
        dom: &DomTree,
        nid: i32,
        upgraded: bool,
        connected: bool,
        rid: Option<u32>,
    ) {
        if nid >= 0 {
            mutate::ce_mark(self, dom, NodeId::new(nid as u32), upgraded, connected, rid);
        }
    }

    pub fn ce_bind(&self, nid: i32, rid: u32) {
        if nid >= 0 {
            self.ce_node_reg
                .borrow_mut()
                .insert(NodeId::new(nid as u32), rid);
        }
    }

    pub fn ce_bind_query(&self, nid: i32) -> i64 {
        if nid < 0 {
            return -1;
        }
        self.ce_node_reg
            .borrow()
            .get(&NodeId::new(nid as u32))
            .copied()
            .map_or(-1, i64::from)
    }

    pub fn ce_upgrade_attrs(
        &self,
        dom: &DomTree,
        nid: i32,
    ) -> Vec<(String, String, Option<String>)> {
        if nid < 0 {
            return Vec::new();
        }
        mutate::ce_upgrade_attrs(self, dom, NodeId::new(nid as u32))
    }

    // --- MutationObserver ---

    pub fn mo_new(&self) -> i32 {
        mo::mo_new(self)
    }

    pub fn mo_observe(&self, moid: u32, target: u32, opts: DomMoObserve) -> i32 {
        mo::mo_observe(self, moid, target, opts)
    }

    pub fn mo_disconnect(&self, moid: u32) -> i32 {
        mo::mo_disconnect(self, moid)
    }

    pub fn mo_prune_subtree_and_ids(
        &self,
        dead_nids: &HashSet<u32>,
        dead_moids: &HashSet<u32>,
    ) -> (Vec<u32>, i32) {
        mo::mo_prune_subtree_and_ids(self, dead_nids, dead_moids)
    }

    pub fn mo_has_observer_on_chain(&self, dom: &DomTree, target: NodeId) -> bool {
        mo::mo_has_observer_on_chain(self, dom, target)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn mo_notify(
        &self,
        dom: &DomTree,
        kind: &str,
        target: u32,
        added: &[i32],
        removed: &[i32],
        attr_name: Option<&str>,
        old_value: Option<&str>,
        prev: i32,
        next: i32,
    ) -> bool {
        mo::mo_notify(
            self, dom, kind, target, added, removed, attr_name, old_value, prev, next,
        )
    }

    pub fn mo_has_pending_records(&self) -> bool {
        mo::mo_has_pending_records(self)
    }

    pub fn mo_has_full_child_list_observer(&self) -> bool {
        mo::mo_has_full_child_list_observer(self)
    }

    pub fn mo_collect_pending_nids(&self, out: &mut std::collections::HashSet<i32>) -> bool {
        mo::mo_collect_pending_nids(self, out)
    }

    pub fn mo_flush_drain(&self) -> Vec<DomMoBatch> {
        mo::mo_flush_drain(self)
    }

    pub fn mo_take_records(&self, moid: u32) -> Vec<DomMoRecord> {
        mo::mo_take_records(self, moid)
    }

    // --- Core DOM mutations & scans ---

    pub fn clone_node(&self, dom: &DomTree, nid: i32, deep: bool) -> i32 {
        if nid < 0 {
            return -1;
        }
        let source = NodeId::new(nid as u32);
        match dom.clone_node(source, deep) {
            Some(cloned) => {
                mutate::propagate_script_start_state(self, dom, source, cloned);
                cloned.raw() as i32
            }
            None => -1,
        }
    }

    pub fn set_attribute(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        nid: i32,
        name: &str,
        value: &str,
        ns: &str,
    ) -> DomAttrWrite {
        mutate::set_attribute(self, dom, host, nid, name, value, ns)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_attribute_ns_strict(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        nid: i32,
        name: &str,
        value: &str,
        ns: &str,
        replace_prefix: bool,
    ) -> DomAttrWrite {
        mutate::set_attribute_ns_strict(self, dom, host, nid, name, value, ns, replace_prefix)
    }

    pub fn remove_attribute(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        nid: i32,
        name: &str,
        has_ns: bool,
        ns: &str,
    ) -> DomAttrWrite {
        mutate::remove_attribute(self, dom, host, nid, name, has_ns, ns)
    }

    pub fn set_text_content(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        nid: i32,
        text: &str,
    ) -> bool {
        mutate::set_text_content(self, dom, host, nid, text)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_element_text_fast_checked(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        nid: i32,
        text: &str,
        is_live: &dyn Fn(i32) -> bool,
        can_detach_live: bool,
        detached_out: &mut Vec<i32>,
    ) -> bool {
        mutate::set_element_text_fast_checked(
            self,
            dom,
            host,
            nid,
            text,
            is_live,
            can_detach_live,
            detached_out,
        )
    }

    pub fn set_inner_html(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        nid: i32,
        html: &str,
        allow_dsd: bool,
    ) -> DomHtmlWrite {
        self.set_inner_html_opts(dom, host, nid, html, allow_dsd, true)
    }

    pub fn set_inner_html_opts(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        nid: i32,
        html: &str,
        allow_dsd: bool,
        collect_detached_nids: bool,
    ) -> DomHtmlWrite {
        if nid < 0 {
            return DomHtmlWrite::default();
        }
        mutate_html::set_inner_html_impl(
            self,
            dom,
            host,
            NodeId::new(nid as u32),
            html,
            allow_dsd,
            None,
            collect_detached_nids,
        )
    }

    pub fn set_contextual_fragment(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        target: i32,
        ctx: Option<i32>,
        html: &str,
    ) -> Result<DomHtmlWrite, String> {
        if target < 0 {
            return Ok(DomHtmlWrite::default());
        }
        let ctx_nid = ctx.filter(|&c| c >= 0).map(|c| NodeId::new(c as u32));
        if dom.is_xml_document() {
            return mutate_html::set_xml_fragment_impl(
                self,
                dom,
                host,
                NodeId::new(target as u32),
                ctx_nid,
                html,
                true,
            );
        }
        Ok(mutate_html::set_inner_html_impl(
            self,
            dom,
            host,
            NodeId::new(target as u32),
            html,
            false,
            Some(ctx_nid),
            true,
        ))
    }

    pub fn set_xml_fragment(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        target: i32,
        ctx: Option<i32>,
        xml: &str,
    ) -> Result<DomHtmlWrite, String> {
        if target < 0 {
            return Ok(DomHtmlWrite::default());
        }
        let ctx_nid = ctx.filter(|&c| c >= 0).map(|c| NodeId::new(c as u32));
        mutate_html::set_xml_fragment_impl(
            self,
            dom,
            host,
            NodeId::new(target as u32),
            ctx_nid,
            xml,
            false,
        )
    }

    pub fn parse_detached_html(
        &self,
        dom: &DomTree,
        target: i32,
        html: &str,
        allow_dsd: bool,
    ) -> Option<DomDetachedHtmlResult> {
        if target < 0 {
            return None;
        }
        Some(mutate_html::parse_detached_html(
            self,
            dom,
            NodeId::new(target as u32),
            html,
            allow_dsd,
        ))
    }

    pub fn parse_detached_xml(
        &self,
        dom: &DomTree,
        xml: &str,
    ) -> Result<crate::layout_host::DomDetachedXmlResult, String> {
        mutate_html::parse_detached_xml(self, dom, xml)
    }

    pub fn scan_append(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        parent: i32,
        child: i32,
        batch: bool,
    ) -> DomScanPayload {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            mutate::scan_append(self, dom, host, parent, child, batch)
        }))
        .unwrap_or_default()
    }

    pub fn scan_insert_before(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        new_node: i32,
        ref_node: i32,
        batch: bool,
    ) -> DomScanPayload {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            mutate::scan_insert_before(self, dom, host, new_node, ref_node, batch)
        }))
        .unwrap_or_default()
    }

    pub fn scan_remove(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        child: i32,
        expected_parent: i32,
        batch: bool,
    ) -> Option<DomScanPayload> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            mutate::scan_remove(self, dom, host, child, expected_parent, batch)
        }))
        .unwrap_or_else(|_| Some(DomScanPayload::default()))
    }

    pub fn scan_subtree(&self, dom: &DomTree, nid: i32) -> DomScanPayload {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            mutate::scan_subtree(self, dom, nid)
        }))
        .unwrap_or_default()
    }

    pub fn append_fragment_bulk(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        parent: i32,
        frag: i32,
    ) -> Option<DomBulkInsertResult> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            mutate::append_fragment_bulk(self, dom, host, parent, frag)
        }))
        .unwrap_or(None)
    }

    pub fn append_child_detached_fast(
        &self,
        dom: &DomTree,
        host: Option<&dyn LayoutStyleHost>,
        parent: i32,
        child: i32,
        allow_reparent: bool,
    ) -> bool {
        mutate::append_child_detached_fast(self, dom, host, parent, child, allow_reparent)
    }
}

// ---- Fast TLS realm accessors (zero Rc-clone, zero vtable) -----------------

#[inline]
pub(crate) fn with_dom_core_tree_host_by_addr<R>(
    addr: usize,
    f: impl FnOnce(&DomCore, &DomTree, Option<&dyn LayoutStyleHost>) -> R,
) -> Option<R> {
    crate::realm_state::with_active_realm_addr(addr, |st| {
        let dom_guard = st.dom_tree.borrow();
        let dom = dom_guard.as_ref()?;
        let core_guard = st.dom_core.borrow();
        let host_guard = st.layout_host.borrow();
        let host_ref = host_guard.as_deref();
        Some(f(core_guard.as_ref(), dom, host_ref))
    })
    .flatten()
}

#[cold]
#[inline(never)]
fn with_dom_core_ref_cold<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&DomCore) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) = crate::realm_state::with_active_realm_ref(scope, |st| {
        let guard = st.dom_core.borrow();
        (f_opt.take().unwrap())(guard.as_ref())
    }) {
        return Some(res);
    }
    let st = crate::realm_state::realm_from_scope(scope)?;
    let core = st.dom_core.borrow().clone();
    Some((f_opt.take().unwrap())(core.as_ref()))
}

#[inline]
pub(crate) fn with_dom_core_ref<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&DomCore) -> R,
) -> Option<R> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let st_ptr = fp.realm_state.get();
        if !st_ptr.is_null() {
            let st = unsafe { &*st_ptr };
            let guard = st.dom_core.borrow();
            return Some(f(guard.as_ref()));
        }
    }
    with_dom_core_ref_cold(scope, f)
}

#[cold]
#[inline(never)]
fn with_dom_core_and_tree_cold<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&DomCore, &DomTree) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) = crate::realm_state::with_active_realm_ref(scope, |st| {
        let dom_guard = st.dom_tree.borrow();
        let dom = dom_guard.as_ref()?;
        let core_guard = st.dom_core.borrow();
        Some((f_opt.take().unwrap())(core_guard.as_ref(), dom))
    }) {
        return res;
    }
    let st = crate::realm_state::realm_from_scope(scope)?;
    let dom = st.dom_tree.borrow().clone()?;
    let core = st.dom_core.borrow().clone();
    Some((f_opt.take().unwrap())(core.as_ref(), &dom))
}

#[inline]
pub(crate) fn with_dom_core_and_tree<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&DomCore, &DomTree) -> R,
) -> Option<R> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let st_ptr = fp.realm_state.get();
        if !st_ptr.is_null() {
            let st = unsafe { &*st_ptr };
            let dom_guard = st.dom_tree.borrow();
            let dom = dom_guard.as_ref()?;
            let core_guard = st.dom_core.borrow();
            return Some(f(core_guard.as_ref(), dom));
        }
    }
    with_dom_core_and_tree_cold(scope, f)
}

#[cold]
#[inline(never)]
fn with_dom_core_tree_host_cold<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&DomCore, &DomTree, Option<&dyn LayoutStyleHost>) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) = crate::realm_state::with_active_realm_ref(scope, |st| {
        let dom_guard = st.dom_tree.borrow();
        let dom = dom_guard.as_ref()?;
        let core_guard = st.dom_core.borrow();
        let host_guard = st.layout_host.borrow();
        let host_ref = host_guard.as_deref();
        Some((f_opt.take().unwrap())(core_guard.as_ref(), dom, host_ref))
    }) {
        return res;
    }
    let st = crate::realm_state::realm_from_scope(scope)?;
    let dom = st.dom_tree.borrow().clone()?;
    let core = st.dom_core.borrow().clone();
    let host = st.layout_host.borrow().clone();
    Some((f_opt.take().unwrap())(
        core.as_ref(),
        &dom,
        host.as_deref(),
    ))
}

#[inline]
pub(crate) fn with_dom_core_tree_host<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&DomCore, &DomTree, Option<&dyn LayoutStyleHost>) -> R,
) -> Option<R> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let st_ptr = fp.realm_state.get();
        if !st_ptr.is_null() {
            let st = unsafe { &*st_ptr };
            let dom_guard = st.dom_tree.borrow();
            let dom = dom_guard.as_ref()?;
            let core_guard = st.dom_core.borrow();
            let host_guard = st.layout_host.borrow();
            return Some(f(core_guard.as_ref(), dom, host_guard.as_deref()));
        }
    }
    with_dom_core_tree_host_cold(scope, f)
}

#[cfg(test)]
mod versioned_ext_sheets_tests {
    use super::VersionedExtSheets;
    use std::collections::HashMap;

    #[test]
    fn versioned_ext_sheets_tracks_rev_and_total_bytes_without_noop_bumps() {
        let mut s = VersionedExtSheets::new();
        let r0 = s.rev();
        assert_eq!(s.total_bytes(), 0);
        assert!(s.is_empty());

        // Real insert bumps rev and updates total_bytes.
        assert_eq!(s.insert("a.css".into(), "body{}".into()), None);
        let r1 = s.rev();
        assert_ne!(r1, r0);
        assert_eq!(s.total_bytes(), 6);

        // Identical re-insert is a no-op (rev unchanged, total_bytes unchanged).
        assert_eq!(
            s.insert("a.css".into(), "body{}".into()),
            Some("body{}".into())
        );
        assert_eq!(s.rev(), r1);
        assert_eq!(s.total_bytes(), 6);

        // Updating value bumps rev and adjusts total_bytes.
        s.insert("a.css".into(), "body{color:red}".into());
        let r2 = s.rev();
        assert_ne!(r2, r1);
        assert_eq!(s.total_bytes(), 15);

        // Removing missing key is a no-op.
        assert_eq!(s.remove("missing.css"), None);
        assert_eq!(s.rev(), r2);

        // Removing present key bumps rev and decrements total_bytes.
        assert_eq!(s.remove("a.css"), Some("body{color:red}".into()));
        let r3 = s.rev();
        assert_ne!(r3, r2);
        assert_eq!(s.total_bytes(), 0);

        // Clearing empty map is a no-op.
        s.clear();
        assert_eq!(s.rev(), r3);

        // replace_all updates rev and total_bytes; retain only bumps on actual removal.
        let mut m = HashMap::new();
        m.insert("x".into(), "1234".into());
        m.insert("y".into(), "56789".into());
        s.replace_all(m);
        let r4 = s.rev();
        assert_ne!(r4, r3);
        assert_eq!(s.total_bytes(), 9);

        s.retain(|_, _| true);
        assert_eq!(s.rev(), r4);
        assert_eq!(s.total_bytes(), 9);

        s.retain(|k, _| k == "x");
        assert_ne!(s.rev(), r4);
        assert_eq!(s.total_bytes(), 4);
    }
}
