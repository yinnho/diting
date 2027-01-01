//! Zero-`LookupIterator` side-table helpers for `_IframeDocument`, frameless
//! foreign documents, `ownerDocument`, `isConnected`, and `is_fully_active`.

use v8::Local;

use super::super::{
    with_fast_ptrs, with_wrappers_ref, with_wrappers_ref_mut, wrapper_get_from_tbl,
};
use super::{IframeDocEntry, IframeFastCache};
use crate::dom_direct::DirectDom;

pub(crate) enum IframeChildElemFast<'s> {
    Wrapped(Local<'s, v8::Object>),
    UnwrappedNid(i32),
    Null,
    Miss,
}

/// Fast pure-Rust `ownerDocument` / connectivity inspection for a DOM node `nid`.
pub(crate) enum FastOwnerDocResult<'s> {
    /// Connected to main document (`FOREIGN_DOC_DETACHED` -> ownerDocument is main doc).
    MainDoc,
    /// Connected to a live iframe document root -> return this `_IframeDocument`.
    ForeignDoc(Local<'s, v8::Object>),
    /// Need slow-path JS lookup; carries `(top_nid, saw_doc, start_is_doc_root, iframe_root_needs_doc)`.
    Slow {
        top_nid: i32,
        saw_doc: bool,
        start_is_doc_root: bool,
        iframe_root_needs_doc: bool,
    },
    /// Fast path unavailable.
    Unavailable,
}

#[cold]
#[inline(never)]
fn with_fast_realm_cold<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&crate::realm_state::WebidlRealmState) -> R,
) -> Option<R> {
    let addr = diting_runtime::isolate_identity(scope);
    let mut f_opt = Some(f);
    if let Some(res) =
        crate::realm_state::with_active_realm_addr(addr, |st| (f_opt.take().unwrap())(st))
    {
        return Some(res);
    }
    let st = crate::realm_state::realm_from_context(scope.get_current_context())?;
    Some((f_opt.take().unwrap())(&st))
}

#[cold]
#[inline(never)]
fn with_fast_realm_iso_cold<R>(
    iso: &v8::Isolate,
    f: impl FnOnce(&crate::realm_state::WebidlRealmState) -> R,
) -> Option<R> {
    let addr = diting_runtime::isolate_identity(iso);
    crate::realm_state::with_active_realm_addr(addr, f)
}

#[inline(always)]
pub(crate) fn with_fast_realm<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&crate::realm_state::WebidlRealmState) -> R,
) -> Option<R> {
    if let Some(ptr) = with_fast_ptrs(scope, |fp| fp.realm_state.get())
        && !ptr.is_null()
    {
        return Some(f(unsafe { &*ptr }));
    }
    with_fast_realm_cold(scope, f)
}

#[inline(always)]
pub(crate) fn with_fast_dom_tree<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(DirectDom<'_>) -> R,
) -> Option<R> {
    with_fast_realm(scope, |st| {
        let guard = st.dom_tree.borrow();
        guard.as_ref().map(|dom| f(DirectDom(dom)))
    })
    .flatten()
}

#[inline(always)]
pub(crate) fn with_fast_dom_tree_iso<R>(
    iso: &v8::Isolate,
    f: impl FnOnce(DirectDom<'_>) -> R,
) -> Option<R> {
    let run = |st: &crate::realm_state::WebidlRealmState| {
        let guard = st.dom_tree.borrow();
        guard.as_ref().map(|dom| f(DirectDom(dom)))
    };
    if let Some(ptr) = with_fast_ptrs(iso, |fp| fp.realm_state.get())
        && !ptr.is_null()
    {
        return run(unsafe { &*ptr });
    }
    with_fast_realm_iso_cold(iso, run).flatten()
}

#[inline(always)]
pub(crate) fn with_fast_dom_core_tree<R>(
    iso: &v8::Isolate,
    f: impl FnOnce(
        &crate::dom_core::DomCore,
        &diting_dom::DomTree,
        &dyn crate::layout_host::LayoutStyleHost,
    ) -> R,
) -> Option<R> {
    let run = |st: &crate::realm_state::WebidlRealmState| {
        let core = st.dom_core.borrow();
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let host_g = st.layout_host.borrow();
        let host = host_g.as_ref()?;
        Some(f(&core, dom, host.as_ref()))
    };
    if let Some(ptr) = with_fast_ptrs(iso, |fp| fp.realm_state.get())
        && !ptr.is_null()
    {
        return run(unsafe { &*ptr });
    }
    with_fast_realm_iso_cold(iso, run).flatten()
}

#[cold]
#[inline(never)]
fn with_fast_realm_mut_cold<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>, &crate::realm_state::WebidlRealmState) -> R,
) -> Option<R> {
    let addr = diting_runtime::isolate_identity(scope);
    let mut f_opt = Some(f);
    if let Some(res) =
        crate::realm_state::with_active_realm_addr(addr, |st| (f_opt.take().unwrap())(scope, st))
    {
        return Some(res);
    }
    let st = crate::realm_state::ensure_realm_from_scope(scope)?;
    Some((f_opt.take().unwrap())(scope, &st))
}

#[inline(always)]
pub(crate) fn with_fast_realm_mut<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>, &crate::realm_state::WebidlRealmState) -> R,
) -> Option<R> {
    if let Some(ptr) = with_fast_ptrs(scope, |fp| fp.realm_state.get())
        && !ptr.is_null()
    {
        return Some(f(scope, unsafe { &*ptr }));
    }
    with_fast_realm_mut_cold(scope, f)
}

impl IframeFastCache {
    pub(super) fn prune_dead_docs(&mut self) {
        self.docs.retain(|d| !d.unloaded && !d.doc.is_empty());
    }

    #[inline]
    pub(super) fn find_doc(&self, doc: Local<'_, v8::Object>) -> Option<&IframeDocEntry> {
        self.docs.iter().rev().find(|d| d.doc == doc)
    }

    #[inline]
    pub(super) fn find_doc_mut(
        &mut self,
        doc: Local<'_, v8::Object>,
    ) -> Option<&mut IframeDocEntry> {
        self.docs.iter_mut().rev().find(|d| d.doc == doc)
    }

    #[inline]
    pub(crate) fn invalidate_root_nid(&mut self, root_nid: i32) {
        if root_nid < 0 || self.docs.is_empty() {
            return;
        }
        for d in &mut self.docs {
            if d.root_nid == root_nid {
                d.root_nid = -1;
            }
        }
    }

    pub(crate) fn set_doc_root_nid(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        doc: Local<'_, v8::Object>,
        root_nid: i32,
    ) {
        if root_nid < 0 {
            return;
        }
        for d in &mut self.docs {
            if d.doc == doc {
                d.root_nid = root_nid;
                return;
            }
        }
        self.prune_dead_docs();
        self.docs.push(IframeDocEntry {
            doc: v8::Weak::new(scope, doc),
            rid: 0,
            root_nid,
            iframe_el_nid: -1,
            iframe_el: None,
            win: None,
            is_html: true,
            is_iframe_doc: false,
            is_aux_popup: false,
            unloaded: false,
            doc_allocs: Vec::new(),
        });
    }

    #[inline]
    pub(crate) fn doc_for_root_nid<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        root_nid: i32,
    ) -> Option<Local<'s, v8::Object>> {
        if root_nid < 0 {
            return None;
        }
        for d in self.docs.iter().rev() {
            if d.root_nid == root_nid
                && !d.unloaded
                && let Some(loc) = d.doc.to_local(scope)
            {
                return Some(loc);
            }
        }
        None
    }

    #[inline]
    pub(crate) fn doc_for_rid<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        rid: u32,
    ) -> Option<Local<'s, v8::Object>> {
        if rid == 0 {
            return None;
        }
        for d in self.docs.iter().rev() {
            if d.rid == rid
                && d.is_iframe_doc
                && !d.unloaded
                && let Some(loc) = d.doc.to_local(scope)
            {
                return Some(loc);
            }
        }
        None
    }
}

pub(crate) fn iframe_fast_register_doc(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    iframe_el: Option<Local<'_, v8::Object>>,
    iframe_el_nid: i32,
    is_html: bool,
    is_aux_popup: bool,
) {
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let c = &mut t.iframe_fast;
        c.prune_dead_docs();
        if iframe_el_nid >= 0 {
            c.docs
                .retain(|prev| prev.iframe_el_nid != iframe_el_nid || prev.doc == doc);
        }
        let el_w = iframe_el.map(|el| v8::Weak::new(scope, el));
        if let Some(existing) = c.find_doc_mut(doc) {
            existing.iframe_el_nid = iframe_el_nid;
            existing.iframe_el = el_w;
            existing.is_html = is_html;
            existing.is_iframe_doc = true;
            existing.is_aux_popup = is_aux_popup;
            existing.unloaded = false;
            return;
        }
        c.docs.push(IframeDocEntry {
            doc: v8::Weak::new(scope, doc),
            rid: 0,
            root_nid: -1,
            iframe_el_nid,
            iframe_el: el_w,
            win: None,
            is_html,
            is_iframe_doc: true,
            is_aux_popup,
            unloaded: false,
            doc_allocs: Vec::new(),
        });
    });
}

pub(crate) fn iframe_fast_set_doc_realm(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    rid: u32,
) {
    if rid == 0 {
        return;
    }
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let c = &mut t.iframe_fast;
        if let Some(existing) = c.find_doc_mut(doc) {
            existing.rid = rid;
            return;
        }
        c.prune_dead_docs();
        c.docs.push(IframeDocEntry {
            doc: v8::Weak::new(scope, doc),
            rid,
            root_nid: -1,
            iframe_el_nid: -1,
            iframe_el: None,
            win: None,
            is_html: false,
            is_iframe_doc: false,
            is_aux_popup: false,
            unloaded: false,
            doc_allocs: Vec::new(),
        });
    });
}

pub(crate) fn iframe_fast_set_doc_win(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    rid: u32,
) {
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        let c = &mut t.iframe_fast;
        let win_w = Some(v8::Weak::new(scope, win));
        if let Some(existing) = c.find_doc_mut(doc) {
            existing.win = win_w;
            if rid != 0 {
                existing.rid = rid;
            }
            return;
        }
        c.prune_dead_docs();
        c.docs.push(IframeDocEntry {
            doc: v8::Weak::new(scope, doc),
            rid,
            root_nid: -1,
            iframe_el_nid: -1,
            iframe_el: None,
            win: win_w,
            is_html: true,
            is_iframe_doc: true,
            is_aux_popup: false,
            unloaded: false,
            doc_allocs: Vec::new(),
        });
    });
}

pub(crate) fn iframe_fast_set_doc_root_nid(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    root_nid: i32,
) {
    if root_nid < 0 {
        return;
    }
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if t.is_iframe_root(root_nid) {
            t.iframe_fast.set_doc_root_nid(scope, doc, root_nid);
        }
    });
}

pub(crate) fn iframe_fast_mark_doc_unloaded(
    scope: &v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
) {
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        t.iframe_fast
            .docs
            .retain(|d| d.doc != doc && !d.unloaded && !d.doc.is_empty());
    });
}

#[inline]
pub(crate) fn iframe_fast_doc_realm_id(
    scope: &v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<u32> {
    if let Some(brand) = super::super::super::dom_node_brand_fast(doc)
        && (brand & super::super::super::DOM_BRAND_DOCUMENT) == 0
    {
        return Some(0);
    }
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        if t.main_doc.as_ref().is_some_and(|md| *md == doc) {
            return Some(0);
        }
        t.iframe_fast
            .find_doc(doc)
            .and_then(|d| (d.rid != 0).then_some(d.rid))
    })
    .flatten()
}

#[inline]
pub(crate) fn iframe_fast_doc_is_html_and_rid(
    scope: &v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<(bool, u32)> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let d = t.iframe_fast.find_doc(doc)?;
        (d.is_iframe_doc && d.rid != 0).then_some((d.is_html, d.rid))
    })
    .flatten()
}

#[inline]
pub(crate) fn iframe_fast_doc_alloc_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
    slot: usize,
) -> Option<Local<'s, v8::Function>> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let d = t.iframe_fast.find_doc(doc)?;
        d.doc_allocs
            .get(slot)
            .and_then(|o| o.as_ref())
            .and_then(|w| w.to_local(scope))
    })
    .flatten()
}

pub(crate) fn iframe_fast_doc_alloc_set(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    slot: usize,
    alloc_fn: Local<'_, v8::Function>,
) {
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if let Some(d) = t.iframe_fast.find_doc_mut(doc) {
            if d.doc_allocs.len() <= slot {
                d.doc_allocs.resize_with(slot + 1, || None);
            }
            d.doc_allocs[slot] = Some(v8::Weak::new(scope, alloc_fn));
        }
    });
}

#[inline]
pub(crate) fn iframe_fast_doc_root_nid(
    scope: &v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<i32> {
    with_wrappers_ref(scope, |tbl| {
        let t = tbl.borrow();
        let d = t.iframe_fast.find_doc(doc)?;
        let rnid = d.root_nid;
        (rnid >= 0 && t.is_iframe_root(rnid)).then_some(rnid)
    })
    .flatten()
}

#[inline]
pub(crate) fn iframe_fast_doc_root_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let rnid = {
            let t = tbl.borrow();
            let d = t.iframe_fast.find_doc(doc)?;
            let r = d.root_nid;
            if r < 0 || !t.is_iframe_root(r) {
                return None;
            }
            r
        };
        wrapper_get_from_tbl(scope, tbl, rnid)
    })
    .flatten()
}

#[inline]
pub(crate) fn iframe_fast_doc_iframe_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let d = t.iframe_fast.find_doc(doc)?;
        d.iframe_el.as_ref().and_then(|w| w.to_local(scope))
    })
    .flatten()
}

#[inline]
pub(crate) fn iframe_fast_doc_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let d = t.iframe_fast.find_doc(doc)?;
        d.win.as_ref().and_then(|w| w.to_local(scope))
    })
    .flatten()
}

/// Single-hop zero-`LookupIterator` lookup for `_IframeDocument.{head, body}`.
#[inline]
pub(crate) fn iframe_fast_doc_head_or_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
    is_head: bool,
) -> IframeChildElemFast<'s> {
    with_fast_realm_mut(scope, |scope, st| {
        let rnid = {
            let t = st.dom_wrappers.borrow();
            let Some(d) = t.iframe_fast.find_doc(doc) else {
                return IframeChildElemFast::Miss;
            };
            if d.root_nid < 0 || !t.is_iframe_root(d.root_nid) {
                return IframeChildElemFast::Miss;
            }
            d.root_nid
        };
        let found_nid = {
            let dom_g = st.dom_tree.borrow();
            let Some(dom) = dom_g.as_ref() else {
                return IframeChildElemFast::Miss;
            };
            let view = dom.read_view();
            let Some(root_node) = view.get(diting_dom::NodeId::new(rnid as u32)) else {
                return IframeChildElemFast::Miss;
            };
            let mut cur = root_node.first_child;
            let cap = view.node_slot_count();
            let mut steps = 0usize;
            let mut hit: Option<i32> = None;
            while let Some(cid) = cur {
                steps += 1;
                if steps > cap {
                    break;
                }
                let Some(node) = view.get(cid) else {
                    break;
                };
                if let Some(q) = node.as_element()
                    && q.prefix.as_deref().is_none_or(str::is_empty)
                {
                    let loc = q.local.as_str();
                    let matched = if is_head {
                        loc == "head" || loc.eq_ignore_ascii_case("head")
                    } else {
                        loc == "body"
                            || loc == "frameset"
                            || loc.eq_ignore_ascii_case("body")
                            || loc.eq_ignore_ascii_case("frameset")
                    };
                    if matched {
                        hit = Some(cid.raw() as i32);
                        break;
                    }
                }
                cur = node.next_sibling;
            }
            hit
        };
        match found_nid {
            Some(cid) => match wrapper_get_from_tbl(scope, &st.dom_wrappers, cid) {
                Some(obj) => IframeChildElemFast::Wrapped(obj),
                None => IframeChildElemFast::UnwrappedNid(cid),
            },
            None => IframeChildElemFast::Null,
        }
    })
    .unwrap_or(IframeChildElemFast::Miss)
}

/// Zero-`LookupIterator` check for `iframe_doc_is_fully_active(doc)`.
#[inline]
pub(crate) fn iframe_fast_doc_is_fully_active(
    scope: &v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<bool> {
    with_fast_realm(scope, |st| {
        let el_nid = {
            let t = st.dom_wrappers.borrow();
            if t.main_doc.as_ref().is_some_and(|md| *md == doc) {
                return Some(true);
            }
            let d = t.iframe_fast.find_doc(doc)?;
            if d.unloaded || d.is_aux_popup || !d.is_iframe_doc || d.iframe_el_nid < 0 {
                return None;
            }
            d.iframe_el_nid
        };
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        crate::dom_direct::DirectDom(dom)
            .is_connected(el_nid)
            .then_some(true)
    })
    .flatten()
}

/// Zero-`LookupIterator` check for `target_is_fully_active(target)` on a packed DOM node `nid`.
#[inline]
pub(crate) fn iframe_fast_node_is_fully_active(
    scope: &v8::PinScope<'_, '_>,
    nid: i32,
) -> Option<bool> {
    if nid < 0 {
        return None;
    }
    with_fast_realm(scope, |st| {
        let (doc_nid, top_nid) = {
            let dom_g = st.dom_tree.borrow();
            let dom = dom_g.as_ref()?;
            let view = dom.read_view();
            let doc_nid = view.document().raw() as i32;
            let has_shadow = view.has_shadow_roots();
            let mut cur = diting_dom::NodeId::new(nid as u32);
            for _ in 0..256 {
                let raw = cur.raw() as i32;
                if raw == doc_nid {
                    return Some(true);
                }
                let node = view.get(cur)?;
                if let Some(p) = node.parent {
                    cur = p;
                    continue;
                }
                if has_shadow && let Some(host) = view.shadow_host(cur) {
                    cur = host;
                    continue;
                }
                break;
            }
            (doc_nid, cur.raw() as i32)
        };
        if top_nid == doc_nid {
            return Some(true);
        }
        let el_nid = {
            let t = st.dom_wrappers.borrow();
            if !t.is_iframe_root(top_nid) {
                return None;
            }
            let d = t
                .iframe_fast
                .docs
                .iter()
                .rev()
                .find(|d| d.root_nid == top_nid && !d.unloaded)?;
            if d.is_aux_popup || !d.is_iframe_doc || d.iframe_el_nid < 0 {
                return None;
            }
            d.iframe_el_nid
        };
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        crate::dom_direct::DirectDom(dom)
            .is_connected(el_nid)
            .then_some(true)
    })
    .flatten()
}

#[inline]
pub(crate) fn iframe_fast_resolve_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
    fstate: Option<i32>,
) -> FastOwnerDocResult<'s> {
    if nid < 0 {
        return FastOwnerDocResult::Unavailable;
    }
    with_fast_realm_mut(scope, |scope, st| {
        let (doc_nid, top_nid, saw_doc) = {
            let dom_g = st.dom_tree.borrow();
            let Some(dom) = dom_g.as_ref() else {
                return FastOwnerDocResult::Unavailable;
            };
            let view = dom.read_view();
            let doc_nid = view.document().raw() as i32;
            let mut cur = diting_dom::NodeId::new(nid as u32);
            let mut saw_doc = false;
            for _ in 0..256 {
                let raw = cur.raw() as i32;
                if raw == doc_nid {
                    return if fstate == Some(1) {
                        FastOwnerDocResult::MainDoc
                    } else {
                        FastOwnerDocResult::Slow {
                            top_nid: doc_nid,
                            saw_doc: true,
                            start_is_doc_root: false,
                            iframe_root_needs_doc: false,
                        }
                    };
                }
                let Some(node) = view.get(cur) else {
                    break;
                };
                if matches!(node.data, diting_dom::NodeData::Document) {
                    saw_doc = true;
                    break;
                }
                let Some(p) = node.parent else {
                    break;
                };
                cur = p;
            }
            (doc_nid, cur.raw() as i32, saw_doc)
        };
        if top_nid == doc_nid && fstate == Some(1) {
            return FastOwnerDocResult::MainDoc;
        }
        let t = st.dom_wrappers.borrow();
        if t.is_iframe_root(top_nid) {
            if let Some(doc) = t.iframe_fast.doc_for_root_nid(scope, top_nid) {
                return FastOwnerDocResult::ForeignDoc(doc);
            }
            return FastOwnerDocResult::Slow {
                top_nid,
                saw_doc: false,
                start_is_doc_root: t.is_doc_root_nid(nid),
                iframe_root_needs_doc: true,
            };
        }
        FastOwnerDocResult::Slow {
            top_nid,
            saw_doc,
            start_is_doc_root: t.is_doc_root_nid(nid),
            iframe_root_needs_doc: false,
        }
    })
    .unwrap_or(FastOwnerDocResult::Unavailable)
}

#[inline]
pub(crate) fn iframe_fast_doc_for_rid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rid: u32,
) -> Option<Local<'s, v8::Object>> {
    if rid == 0 {
        return None;
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        tbl.borrow().iframe_fast.doc_for_rid(scope, rid)
    })
    .flatten()
}

/// Zero-V8-property lookup of the `_IframeDocument` owning an iframe's document
/// root `NodeId` (`root_nid`) via `iframe_root_realms` + `iframe_fast`.
#[inline]
pub(crate) fn iframe_fast_doc_for_root_nid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root_nid: i32,
) -> Option<Local<'s, v8::Object>> {
    if root_nid < 0 {
        return None;
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        let rid = t.iframe_root_realms.get(&root_nid).copied()?;
        t.iframe_fast.doc_for_rid(scope, rid)
    })
    .flatten()
}

/// Fast pure-Rust `Node.prototype.isConnected` check covering main `Document`,
/// detached native `Document`s, Shadow DOM (`view.shadow_host`), live `_IframeDocument`
/// roots (`is_iframe_root`), and provably disconnected plain nodes (`!is_doc_root_nid`).
#[inline]
pub(crate) fn iframe_fast_node_is_connected(
    scope: &v8::PinScope<'_, '_>,
    nid: i32,
) -> Option<bool> {
    if nid < 0 {
        return None;
    }
    with_fast_realm(scope, |st| {
        let (top_nid, top_needs_js) = {
            let dom_g = st.dom_tree.borrow();
            let dom = dom_g.as_ref()?;
            let view = dom.read_view();
            let doc_nid = view.document().raw() as i32;
            let has_shadow = view.has_shadow_roots();
            let mut cur = diting_dom::NodeId::new(nid as u32);
            let mut top_needs_js = false;
            for _ in 0..256 {
                let raw = cur.raw() as i32;
                if raw == doc_nid {
                    return Some(true);
                }
                let Some(node) = view.get(cur) else {
                    return Some(false);
                };
                if matches!(node.data, diting_dom::NodeData::Document) {
                    return Some(true);
                }
                if let Some(p) = node.parent {
                    cur = p;
                    continue;
                }
                if has_shadow && let Some(host) = view.shadow_host(cur) {
                    cur = host;
                    continue;
                }
                top_needs_js = matches!(
                    node.data,
                    diting_dom::NodeData::DocumentFragment | diting_dom::NodeData::Doctype { .. }
                );
                break;
            }
            (cur.raw() as i32, top_needs_js)
        };
        let t = st.dom_wrappers.borrow();
        if t.is_iframe_root(top_nid) {
            return Some(true);
        }
        if !top_needs_js && !t.is_doc_root_nid(top_nid) {
            return Some(false);
        }
        None
    })
    .flatten()
}

#[inline]
pub(crate) fn mark_non_html_doc_present(scope: &v8::PinScope<'_, '_>) {
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().has_non_html_doc = true;
    });
}

/// Cached per-realm `DOMParser` document `ObjectTemplate` (`0` = HTML, `1` = XML).
#[inline]
pub(crate) fn cached_dp_doc_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: usize,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    if slot == 1 {
        mark_non_html_doc_present(scope);
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        let t = tbl.borrow();
        if !t.is_in_top_ctx(scope) {
            return None;
        }
        t.dp_doc_templates
            .get(slot)
            .and_then(|o| o.as_ref())
            .map(|(g, _)| Local::new(scope, g))
    })
    .flatten()
}

#[inline]
pub(crate) fn store_dp_doc_template(
    scope: &mut v8::PinScope<'_, '_>,
    slot: usize,
    tmpl: Local<'_, v8::ObjectTemplate>,
    alloc_fn: Local<'_, v8::Function>,
) {
    let _ = with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if slot == 1 {
            t.has_non_html_doc = true;
        }
        if !t.is_in_top_ctx(scope) {
            return;
        }
        t.ensure_top_ctx_recorded(scope);
        if let Some(entry) = t.dp_doc_templates.get_mut(slot) {
            *entry = Some((
                v8::Global::new(scope, tmpl),
                v8::Global::new(scope, alloc_fn),
            ));
        }
    });
}

/// Cached internalized `"__parserScriptCeiling"` V8 string key for live
/// `HTMLCollection` / `NodeList` cache-stamp checks (eliminates hashing 21
/// bytes in V8's string table on every indexed read).
#[inline]
pub(crate) fn cached_parser_ceil_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> Local<'s, v8::String> {
    if let Some(hit) = with_wrappers_ref(scope, |tbl| {
        tbl.borrow()
            .parser_ceil_key
            .as_ref()
            .map(|g| Local::new(scope, g))
    })
    .flatten()
    {
        return hit;
    }
    let key = super::super::super::istr(scope, b"__parserScriptCeiling");
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().parser_ceil_key = Some(v8::Global::new(scope, key));
    });
    key
}
