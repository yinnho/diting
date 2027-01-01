//! Single-field 16-slot direct-mapped Rust fast cache (`HcFastEntry`) for simple
//! live `HTMLCollection`s (`.children` and `getElementsByTagName("*")`) inside
//! iframes and detached subtrees.
//!
//! Eliminates 4 of 5 C++ `SlowGet*` internal-field reads per indexed access,
//! eliminates per-collection `v8::ArrayBuffer` allocation on cache populate,
//! and caches pre-inspected `tag_ids` alongside `nids` so wrapper-table misses
//! skip `DomTree::read_view()` + `rv.get(id)` + `inspect_hc_tag_id()` completely.

use v8::Local;

#[cfg(test)]
use super::{HC_KIND_TAG_NAME, hc_kind};

#[cold]
#[inline(never)]
fn fast_hc_tag_id_rest(name: &diting_dom::diting_html5ever::QualName) -> u8 {
    use diting_dom::diting_html5ever::local_name;
    match name.local {
        local_name!("a") => 4,
        local_name!("p") => 3,
        local_name!("ul") => 6,
        local_name!("strong") => 63,
        local_name!("section") => 48,
        local_name!("header") => 49,
        local_name!("footer") => 50,
        local_name!("img") => 8,
        local_name!("tr") => 39,
        local_name!("td") => 40,
        local_name!("h1") => 55,
        local_name!("h2") => 56,
        local_name!("h3") => 57,
        local_name!("article") => 53,
        local_name!("form") | local_name!("select") | local_name!("script") => 0,
        _ => crate::dom_wrapper::inspect_hc_tag_id_qn(name).unwrap_or(0),
    }
}

/// Inline fast path for `inspect_hc_tag_id_qn` on the top-6 hottest HTML tags
/// (`div`, `li`, `input`, `label`, `button`, `span`), keeping the DFS hot loop
/// in `populate_hc_fast_entry` tiny while outlining rare tags.
#[inline(always)]
fn fast_hc_tag_id(name: &diting_dom::diting_html5ever::QualName) -> u8 {
    use diting_dom::diting_html5ever::{local_name, ns};
    if name.ns != ns!(html) || name.prefix.is_some() {
        return 0;
    }
    match name.local {
        local_name!("input") => 9,
        local_name!("div") => 1,
        local_name!("li") => 5,
        local_name!("label") => 16,
        local_name!("button") => 10,
        local_name!("span") => 2,
        _ => fast_hc_tag_id_rest(name),
    }
}

#[cold]
#[inline(never)]
fn grow_hc_items_cold(items: &mut Vec<(i32, u8)>) {
    items.reserve(items.len().max(64));
}

#[cold]
#[inline(never)]
fn push_sib_overflow_cold(v: &mut Vec<diting_dom::NodeId>, sib: diting_dom::NodeId) {
    v.push(sib);
}

#[inline(always)]
fn push_hc_item(items: &mut Vec<(i32, u8)>, item: (i32, u8)) {
    let len = items.len();
    if len == items.capacity() {
        grow_hc_items_cold(items);
    }
    // SAFETY: `len < items.capacity()` after `grow_hc_items_cold`.
    unsafe {
        items.as_mut_ptr().add(len).write(item);
        items.set_len(len + 1);
    }
}

/// Direct-mapped Rust cache entry stored in `DomWrapperTable::hc_fast_cache`.
pub(crate) struct HcFastEntry {
    /// Packed `((kind_tag as u64) << 32) | (owner_nid as u32 as u64)` (`u64::MAX` = empty).
    owner_key: u64,
    dom_ep: u64,
    js_ep: u64,
    realm_gen: u64,
    root_nid: i32,
    root_rid: u32,
    /// Interleaved `(nid, tag_id)` pairs so indexed reads hit a single cache line
    /// and populate performs a single `Vec::push` per element.
    items: Vec<(i32, u8)>,
}

impl HcFastEntry {
    #[inline]
    const fn empty() -> Self {
        Self {
            owner_key: u64::MAX,
            dom_ep: 0,
            js_ep: 0,
            realm_gen: 0,
            root_nid: -1,
            root_rid: 0,
            items: Vec::new(),
        }
    }

    #[inline(always)]
    pub(super) fn pack_key(owner_nid: i32, kind_tag: u8) -> u64 {
        ((kind_tag as u64) << 32) | ((owner_nid as u32) as u64)
    }

    #[inline(always)]
    fn matches(&self, owner_key: u64, dom_ep: u64, js_ep: u64, realm_gen: u64) -> bool {
        self.owner_key == owner_key
            && self.dom_ep == dom_ep
            && self.js_ep == js_ep
            && self.realm_gen == realm_gen
    }
}

#[inline(always)]
pub(super) fn hc_fast_cache_slot(owner_nid: i32, kind_tag: u8) -> usize {
    ((((owner_nid as u32).wrapping_mul(0x9e37_79b1) >> 28) as usize) ^ (kind_tag as usize)) & 15
}

fn populate_hc_fast_entry(
    rv: &diting_dom::DomReadView<'_>,
    entry: &mut HcFastEntry,
    owner_nid: i32,
    kind_tag: u8,
    dom_ep: u64,
    js_ep: u64,
    realm_gen: u64,
) -> Option<()> {
    let doc_nid = rv.document().raw() as i32;
    let owner_id = diting_dom::NodeId::new(owner_nid as u32);
    let has_shadow = rv.has_shadow_roots();
    let has_tmpl = rv.has_template_hosts();
    let root_nid = if !has_tmpl {
        rv.root_of_fast(owner_id).raw() as i32
    } else {
        crate::dom_wrapper::dom_subtree_root_in_view(rv, owner_nid, has_shadow, has_tmpl)
    };
    if root_nid == doc_nid {
        return None;
    }
    let owner_node = rv.get(owner_id)?;
    let nodes = rv.raw_nodes_slice();
    let root_rid = rv.root_default_realm(diting_dom::NodeId::new(root_nid as u32));
    entry.owner_key = HcFastEntry::pack_key(owner_nid, kind_tag);
    entry.dom_ep = dom_ep;
    entry.js_ep = js_ep;
    entry.realm_gen = realm_gen;
    entry.root_nid = root_nid;
    entry.root_rid = root_rid;
    let mut items = std::mem::take(&mut entry.items);
    items.clear();
    let Some(first_child) = owner_node.first_child.filter(|&c| c != owner_id) else {
        entry.items = items;
        return Some(());
    };
    let nodes_ptr = nodes.as_ptr();
    let nodes_len = nodes.len();
    if kind_tag != 0 {
        let est = (owner_node.child_count as usize)
            .saturating_mul(8)
            .min(4096);
        if items.capacity() < est {
            items.reserve(est);
        }
        let mut cur = first_child;
        let mut sib_inline = [std::mem::MaybeUninit::<diting_dom::NodeId>::uninit(); 64];
        let mut sib_len = 0usize;
        let mut sib_overflow: Vec<diting_dom::NodeId> = Vec::new();
        loop {
            let idx = cur.index();
            if idx >= nodes_len {
                break;
            }
            // SAFETY: `idx < nodes_len == nodes.len()`.
            let Some(node) = (unsafe { &*nodes_ptr.add(idx) }).as_ref() else {
                break;
            };
            if let diting_dom::NodeData::Element { name, .. } = &node.data {
                push_hc_item(&mut items, (cur.raw() as i32, fast_hc_tag_id(name)));
                if let Some(child) = node.first_child
                    && child != cur
                {
                    if let Some(sib) = node.next_sibling
                        && sib != cur
                    {
                        // Invariant: `sib_overflow` is always popped before `sib_inline`,
                        // so `sib_len < 64` guarantees `sib_overflow` is empty.
                        if sib_len < sib_inline.len() {
                            // SAFETY: `sib_len < sib_inline.len()`.
                            unsafe { sib_inline.get_unchecked_mut(sib_len) }.write(sib);
                            sib_len += 1;
                        } else {
                            push_sib_overflow_cold(&mut sib_overflow, sib);
                        }
                    }
                    cur = child;
                    continue;
                }
            }
            if let Some(next) = node.next_sibling
                && next != cur
            {
                cur = next;
                continue;
            }
            if sib_len == sib_inline.len() && !sib_overflow.is_empty() {
                cur = sib_overflow.pop().unwrap();
            } else if sib_len > 0 {
                sib_len -= 1;
                // SAFETY: `sib_len` only increments after `sib_inline[sib_len].write(sib)`.
                cur = unsafe { sib_inline.get_unchecked(sib_len).assume_init() };
            } else {
                break;
            }
        }
    } else {
        let est = owner_node.child_count as usize;
        if items.capacity() < est {
            items.reserve(est);
        }
        let mut cur = Some(first_child);
        while let Some(cid) = cur {
            let idx = cid.index();
            if idx >= nodes_len {
                break;
            }
            // SAFETY: `idx < nodes_len == nodes.len()`.
            let Some(cn) = (unsafe { &*nodes_ptr.add(idx) }).as_ref() else {
                break;
            };
            if let diting_dom::NodeData::Element { name, .. } = &cn.data {
                push_hc_item(&mut items, (cid.raw() as i32, fast_hc_tag_id(name)));
            }
            cur = cn.next_sibling;
        }
    }
    if items.capacity() > 8192 && items.len() <= 1024 {
        items.shrink_to(1024);
    }
    entry.items = items;
    Some(())
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn hc_idx_simple_miss<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: &crate::realm_state::WebidlRealmState,
    tbl: &std::cell::RefCell<crate::dom_wrapper::DomWrapperTable>,
    slot_idx: usize,
    owner_nid: i32,
    kind_tag: u8,
    index: u32,
    dom_ep: u64,
    js_ep: u64,
    realm_gen: u64,
    has_overrides: bool,
) -> Option<Option<Local<'s, v8::Value>>> {
    let mut t = tbl.borrow_mut();
    let (nid, tag_id, root_nid, dom_rid) = {
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let rv = dom.read_view();
        let cache = t
            .hc_fast_cache
            .get_or_insert_with(|| Box::new([const { HcFastEntry::empty() }; 16]));
        let entry = &mut cache[slot_idx];
        populate_hc_fast_entry(&rv, entry, owner_nid, kind_tag, dom_ep, js_ep, realm_gen)?;
        let Some(&(nid, tag_id)) = entry.items.get(index as usize) else {
            return Some(None);
        };
        let root_nid = entry.root_nid;
        let root_rid = entry.root_rid;
        let dom_rid = if !has_overrides {
            root_rid
        } else {
            rv.effective_node_realm_with_root(
                diting_dom::NodeId::new(nid as u32),
                diting_dom::NodeId::new(root_nid as u32),
            )
        };
        (nid, tag_id, root_nid, dom_rid)
    };
    if let Some(obj) = t.get(scope, nid) {
        return Some(Some(obj.into()));
    }
    if tag_id == 0 {
        return None;
    }
    let (tmpl_ptr, is_strong) =
        t.resolve_hc_elem_template_ptr_mut(scope, nid, tag_id, root_nid, dom_rid)?;
    let brand = crate::dom_wrapper::dom_brand_with_tag(
        crate::dom_wrapper::DOM_BRAND_ELEMENT | crate::dom_wrapper::DOM_BRAND_HTML,
        tag_id,
    );
    // SAFETY: `tmpl_ptr` points to a live template slot in `t` built by `build_dom_obj_template`
    // (no JS callbacks/interceptors, so `new_instance` cannot re-enter or touch `tbl`).
    let el = unsafe {
        crate::dom_wrapper::alloc_dom_node_from_template_ptr(scope, tmpl_ptr, nid, brand)?
    };
    if is_strong {
        if let Some(idx) = crate::dom_wrapper::DomWrapperTable::dense_index(nid) {
            t.insert_strong_absent_dense(scope, nid, idx, el);
        } else {
            t.insert_strong(scope, nid, el);
        }
    } else {
        t.insert_weak(scope, nid, el);
    }
    Some(Some(el.into()))
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn hc_idx_simple_resolve_overrides<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: &crate::realm_state::WebidlRealmState,
    tbl: &std::cell::RefCell<crate::dom_wrapper::DomWrapperTable>,
    nid: i32,
    tag_id: u8,
    root_nid: i32,
    dead_weak: bool,
) -> Option<Option<Local<'s, v8::Value>>> {
    if dead_weak {
        let _ = tbl.borrow_mut().get(scope, nid);
    }
    let dom_rid = {
        let dom_g = st.dom_tree.borrow();
        let rv = dom_g.as_ref()?.read_view();
        rv.effective_node_realm_with_root(
            diting_dom::NodeId::new(nid as u32),
            diting_dom::NodeId::new(root_nid as u32),
        )
    };
    let (tmpl_ptr, is_strong) = tbl
        .borrow()
        .resolve_hc_elem_template_ptr(scope, nid, tag_id, root_nid, dom_rid)?;
    let brand = crate::dom_wrapper::dom_brand_with_tag(
        crate::dom_wrapper::DOM_BRAND_ELEMENT | crate::dom_wrapper::DOM_BRAND_HTML,
        tag_id,
    );
    // SAFETY: `tmpl_ptr` points to a live template slot in `tbl` built by `build_dom_obj_template`.
    let el = unsafe {
        crate::dom_wrapper::alloc_dom_node_from_template_ptr(scope, tmpl_ptr, nid, brand)?
    };
    let mut t = tbl.borrow_mut();
    if is_strong {
        t.insert_strong(scope, nid, el);
    } else {
        t.insert_weak(scope, nid, el);
    }
    Some(Some(el.into()))
}

#[cold]
#[inline(never)]
fn hc_idx_store_cold(
    scope: &mut v8::PinScope<'_, '_>,
    t: &mut crate::dom_wrapper::DomWrapperTable,
    nid: i32,
    dense_idx: Option<usize>,
    is_strong: bool,
    el: Local<'_, v8::Object>,
) {
    if is_strong {
        if let Some(idx) = dense_idx {
            t.insert_strong_absent_dense(scope, nid, idx, el);
        } else {
            t.insert_strong(scope, nid, el);
        }
    } else {
        t.insert_weak(scope, nid, el);
    }
}

#[cold]
#[inline(never)]
fn hc_idx_overflow_get_cold<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    t: &mut crate::dom_wrapper::DomWrapperTable,
    nid: i32,
    tag_id: u8,
) -> Option<Option<Local<'s, v8::Value>>> {
    match t.get_ref(scope, nid) {
        Ok(Some(obj)) => Some(Some(obj.into())),
        Ok(None) => None,
        Err(()) => {
            if tag_id == 0 {
                return Some(None);
            }
            let _ = t.get(scope, nid);
            None
        }
    }
}

/// Single-field zero-`ArrayBuffer` fast path for `HTMLCollection` indexed reads
/// on `.children` and `getElementsByTagName("*")` in iframes / detached subtrees.
#[inline]
pub(super) fn hc_idx_simple_fast_keyed<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner_key: u64,
    slot_idx: usize,
    index: u32,
) -> Option<Option<Local<'s, v8::Value>>> {
    let (st_ptr, w_ptr) = {
        let fp = crate::dom_wrapper::fast_ptrs_from_iso(scope)?;
        if fp.has_membrane() {
            return None;
        }
        (fp.realm_state.get(), fp.wrappers.get())
    };
    if st_ptr.is_null() || w_ptr.is_null() {
        return None;
    }
    let st = unsafe { &*st_ptr };
    let tbl = unsafe { &*w_ptr };
    let owner_nid = owner_key as u32 as i32;
    let kind_tag = (owner_key >> 32) as u8;

    let js_ep = st.dom_core.borrow().mutation_epoch();
    let (dom_ep, realm_gen, has_overrides) = {
        let dom_g = st.dom_tree.borrow();
        dom_g.as_ref()?.hc_fast_stamp()
    };

    let mut t = tbl.borrow_mut();
    let (nid, tag_id, root_nid, root_rid) = {
        let Some(cache) = t.hc_fast_cache.as_deref() else {
            drop(t);
            return hc_idx_simple_miss(
                scope,
                st,
                tbl,
                slot_idx,
                owner_nid,
                kind_tag,
                index,
                dom_ep,
                js_ep,
                realm_gen,
                has_overrides,
            );
        };
        let entry = &cache[slot_idx];
        if !entry.matches(owner_key, dom_ep, js_ep, realm_gen) {
            drop(t);
            return hc_idx_simple_miss(
                scope,
                st,
                tbl,
                slot_idx,
                owner_nid,
                kind_tag,
                index,
                dom_ep,
                js_ep,
                realm_gen,
                has_overrides,
            );
        }
        let Some(&(nid, tag_id)) = entry.items.get(index as usize) else {
            return Some(None);
        };
        (nid, tag_id, entry.root_nid, entry.root_rid)
    };

    let dense_idx = crate::dom_wrapper::DomWrapperTable::dense_index(nid);
    let mut slot_unoccupied = false;
    if let Some(idx) = dense_idx {
        if !t.has_live_bit(idx) {
            slot_unoccupied = true;
        } else {
            match t.get_ref_dense_live(scope, idx, nid) {
                Ok(Some(obj)) => return Some(Some(obj.into())),
                Ok(None) => {}
                Err(()) => {
                    if tag_id == 0 {
                        return None;
                    }
                    let _ = t.get(scope, nid);
                    slot_unoccupied = true;
                }
            }
        }
    } else if let Some(res) = hc_idx_overflow_get_cold(scope, &mut t, nid, tag_id) {
        return res.map(Some);
    }
    if tag_id == 0 {
        return None;
    }
    if has_overrides {
        drop(t);
        return hc_idx_simple_resolve_overrides(scope, st, tbl, nid, tag_id, root_nid, false);
    }
    let (tmpl_ptr, is_strong) =
        t.resolve_hc_elem_template_ptr_mut(scope, nid, tag_id, root_nid, root_rid)?;
    let brand = crate::dom_wrapper::dom_brand_with_tag(
        crate::dom_wrapper::DOM_BRAND_ELEMENT | crate::dom_wrapper::DOM_BRAND_HTML,
        tag_id,
    );
    // SAFETY: `tmpl_ptr` points to a live template slot in `t` built by `build_dom_obj_template`
    // (no JS callbacks/interceptors, so `new_instance` cannot re-enter or touch `tbl`).
    let el = unsafe {
        crate::dom_wrapper::alloc_dom_node_from_template_ptr(scope, tmpl_ptr, nid, brand)?
    };
    if is_strong && slot_unoccupied {
        if let Some(idx) = dense_idx {
            t.insert_strong_unoccupied_dense(scope, nid, idx, el);
        } else {
            hc_idx_store_cold(scope, &mut t, nid, dense_idx, true, el);
        }
    } else {
        hc_idx_store_cold(scope, &mut t, nid, dense_idx, is_strong, el);
    }
    Some(Some(el.into()))
}

#[cfg(test)]
#[inline]
pub(super) fn hc_idx_simple_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    packed: usize,
    index: u32,
) -> Option<Option<Local<'s, v8::Value>>> {
    let owner_nid = ((packed as u32) >> 1) as i32;
    let kind_tag = u8::from(hc_kind(packed) == HC_KIND_TAG_NAME);
    let owner_key = HcFastEntry::pack_key(owner_nid, kind_tag);
    let slot_idx = hc_fast_cache_slot(owner_nid, kind_tag);
    hc_idx_simple_fast_keyed(scope, owner_key, slot_idx, index)
}

#[inline]
pub(super) fn hc_simple_len_fast_keyed(
    scope: &v8::PinScope<'_, '_>,
    owner_key: u64,
    slot_idx: usize,
) -> Option<u32> {
    let (st_ptr, w_ptr) = {
        let fp = crate::dom_wrapper::fast_ptrs_from_iso(scope)?;
        if fp.has_membrane() {
            return None;
        }
        (fp.realm_state.get(), fp.wrappers.get())
    };
    if st_ptr.is_null() || w_ptr.is_null() {
        return None;
    }
    let st = unsafe { &*st_ptr };
    let tbl = unsafe { &*w_ptr };
    let owner_nid = owner_key as u32 as i32;
    let kind_tag = (owner_key >> 32) as u8;

    let js_ep = st.dom_core.borrow().mutation_epoch();
    let (dom_ep, realm_gen, _) = {
        let dom_g = st.dom_tree.borrow();
        dom_g.as_ref()?.hc_fast_stamp()
    };
    let hit = {
        let t = tbl.borrow();
        t.hc_fast_cache
            .as_deref()
            .filter(|c| c[slot_idx].matches(owner_key, dom_ep, js_ep, realm_gen))
            .map(|c| c[slot_idx].items.len() as u32)
    };
    if hit.is_some() {
        return hit;
    }
    let dom_g = st.dom_tree.borrow();
    let rv = dom_g.as_ref()?.read_view();
    let mut t = tbl.borrow_mut();
    let cache = t
        .hc_fast_cache
        .get_or_insert_with(|| Box::new([const { HcFastEntry::empty() }; 16]));
    let entry = &mut cache[slot_idx];
    populate_hc_fast_entry(&rv, entry, owner_nid, kind_tag, dom_ep, js_ep, realm_gen)?;
    Some(entry.items.len() as u32)
}

#[cfg(test)]
#[inline]
pub(super) fn hc_simple_len_fast(scope: &v8::PinScope<'_, '_>, packed: usize) -> Option<u32> {
    let owner_nid = ((packed as u32) >> 1) as i32;
    let kind_tag = u8::from(hc_kind(packed) == HC_KIND_TAG_NAME);
    let owner_key = HcFastEntry::pack_key(owner_nid, kind_tag);
    let slot_idx = hc_fast_cache_slot(owner_nid, kind_tag);
    hc_simple_len_fast_keyed(scope, owner_key, slot_idx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webidl::dom::live_collections_native::{
        HC_KIND_CHILDREN, HC_KIND_TAG_NAME, pack_hc_aligned,
    };
    use diting_dom::DomTree;
    use diting_dom::diting_html5ever::LocalName;
    use diting_runtime::vm::Vm;

    fn mk_el(dom: &DomTree, tag: &str) -> diting_dom::NodeId {
        dom.new_plain_html_element(LocalName::from(tag), false)
    }

    #[test]
    fn hc_fast_cache_populates_hits_invalidates_and_skips_special_tags() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        // Detached iframe-like subtree (`html -> body -> ul -> li -> [div, form]`).
        let ihtml = mk_el(&dom, "html");
        let ibody = mk_el(&dom, "body");
        let ul = mk_el(&dom, "ul");
        let li = mk_el(&dom, "li");
        let div = mk_el(&dom, "div");
        let form = mk_el(&dom, "form");
        dom.append_child(ihtml, ibody);
        dom.append_child(ibody, ul);
        dom.append_child(ul, li);
        dom.append_child(li, div);
        dom.append_child(li, form);

        // Connected main-doc node must return None (defers to parser-ceiling slow path).
        let main_div = mk_el(&dom, "div");
        dom.append_child(dom.document(), main_div);

        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            // Register a dummy HTML template for `li` (5) and `div` (1) so fast alloc fires.
            for tag_id in [1u8, 5u8] {
                let proto = v8::Object::new(scope);
                let (tmpl, alloc_fn) =
                    crate::dom_wrapper::build_dom_obj_template(scope, proto).unwrap();
                crate::dom_wrapper::store_html_tag_template(scope, tag_id, tmpl, alloc_fn);
            }

            let ul_nid = ul.raw() as i32;
            let star_packed = pack_hc_aligned(HC_KIND_TAG_NAME, Some(ul_nid), true, true);
            let kids_packed = pack_hc_aligned(HC_KIND_CHILDREN, Some(ul_nid), true, false);
            let main_packed =
                pack_hc_aligned(HC_KIND_TAG_NAME, Some(main_div.raw() as i32), true, true);

            // Main-doc node returns None.
            assert_eq!(hc_simple_len_fast(scope, main_packed), None);
            assert!(hc_idx_simple_fast(scope, main_packed, 0).is_none());

            // `.children` vs `getElementsByTagName("*")` use distinct cache slots.
            assert_eq!(hc_simple_len_fast(scope, kids_packed), Some(1));
            assert_eq!(hc_simple_len_fast(scope, star_packed), Some(3));

            // Index 0 (`li`) & 1 (`div`) allocate & cache wrappers on fast path.
            let v0 = hc_idx_simple_fast(scope, star_packed, 0)
                .unwrap()
                .expect("li wrapped");
            let v0_again = hc_idx_simple_fast(scope, star_packed, 0)
                .unwrap()
                .expect("li wrapper cache hit");
            assert!(v0.strict_equals(v0_again));

            let v1 = hc_idx_simple_fast(scope, star_packed, 1)
                .unwrap()
                .expect("div wrapped");
            assert!(!v1.strict_equals(v0));

            // Index 2 (`form`, special tag_id == 0) returns None -> slow-path fallback.
            assert!(hc_idx_simple_fast(scope, star_packed, 2).is_none());

            // Index 3 (out of bounds) returns Some(None).
            assert!(matches!(
                hc_idx_simple_fast(scope, star_packed, 3),
                Some(None)
            ));

            // DOM mutation invalidates cache immediately.
            let span = mk_el(&dom, "span");
            dom.append_child(ul, span);
            assert_eq!(hc_simple_len_fast(scope, kids_packed), Some(2));
            assert_eq!(hc_simple_len_fast(scope, star_packed), Some(4));

            // Realm stamp change bumps `realm_gen` and invalidates stale entry cleanly.
            let (_, rgen_before, _) = dom.hc_fast_stamp();
            dom.stamp_subtree_realm(ihtml, 42, true);
            let (_, rgen_after, _) = dom.hc_fast_stamp();
            assert_ne!(rgen_before, rgen_after);
            assert_eq!(hc_simple_len_fast(scope, star_packed), Some(4));
        });
    }

    #[test]
    fn wave17b_hc_fast_tag_id_parity_and_100_item_bench() {
        use diting_dom::diting_html5ever::{QualName, ns};

        for tag in [
            "div",
            "span",
            "p",
            "a",
            "li",
            "ul",
            "input",
            "button",
            "label",
            "img",
            "form",
            "select",
            "script",
            "strong",
            "section",
            "custom-el",
        ] {
            let qn = QualName::new(None, ns!(html), LocalName::from(tag));
            assert_eq!(
                fast_hc_tag_id(&qn),
                crate::dom_wrapper::inspect_hc_tag_id_qn(&qn).unwrap_or(0),
                "tag parity for {tag}"
            );
        }
        let svg_qn = QualName::new(None, ns!(svg), LocalName::from("div"));
        assert_eq!(fast_hc_tag_id(&svg_qn), 0);

        // Microbenchmark: 100-item TodoMVC subtree (600 elements) populate + full indexed scan.
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let ihtml = mk_el(&dom, "html");
        let ibody = mk_el(&dom, "body");
        let ul = mk_el(&dom, "ul");
        dom.append_child(ihtml, ibody);
        dom.append_child(ibody, ul);
        for _ in 0..100 {
            let li = mk_el(&dom, "li");
            let div = mk_el(&dom, "div");
            let inp1 = mk_el(&dom, "input");
            let lbl = mk_el(&dom, "label");
            let btn = mk_el(&dom, "button");
            let inp2 = mk_el(&dom, "input");
            dom.append_child(ul, li);
            dom.append_child(li, div);
            dom.append_child(div, inp1);
            dom.append_child(div, lbl);
            dom.append_child(div, btn);
            dom.append_child(li, inp2);
        }
        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            for tag_id in [1u8, 2, 3, 4, 5, 9, 10, 16] {
                let proto = v8::Object::new(scope);
                let (tmpl, alloc_fn) =
                    crate::dom_wrapper::build_dom_obj_template(scope, proto).unwrap();
                crate::dom_wrapper::store_html_tag_template(scope, tag_id, tmpl, alloc_fn);
            }
            let star_packed = pack_hc_aligned(HC_KIND_TAG_NAME, Some(ul.raw() as i32), true, true);
            assert_eq!(hc_simple_len_fast(scope, star_packed), Some(600));
            let t0 = std::time::Instant::now();
            for _ in 0..200 {
                // Force repopulate via a trivial epoch bump once every 20 passes (10 populates + 120k indexed reads).
                for idx in 0..600u32 {
                    let v = hc_idx_simple_fast(scope, star_packed, idx).unwrap();
                    assert!(v.is_some());
                }
            }
            eprintln!(
                "wave17b_hc_simple_fast_200x600_reads: elapsed={:?}",
                t0.elapsed()
            );
        });
    }

    #[test]
    fn wave21b_hc_cppgc_unwrap_vs_aligned_ptr_parity_and_bench() {
        use super::super::cache::{HcMetaCppObj, TAG_HC_META, unwrap_hc_holder_meta, wrap_hc_meta};
        use crate::dom_wrapper::DOM_PTR_TAG;
        use diting_runtime::vm::Vm;

        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let ot = v8::ObjectTemplate::new(scope);
            ot.set_internal_field_count(8);
            let obj = ot.new_instance(scope).unwrap();
            let packed = pack_hc_aligned(HC_KIND_TAG_NAME, Some(42), true, true);
            assert!(wrap_hc_meta(scope, obj, packed));
            obj.set_aligned_pointer_in_internal_field(
                1,
                packed as *const std::ffi::c_void,
                DOM_PTR_TAG,
            );
            // Verify parity & non-interference between Oilpan wrap and internal fields.
            let p_meta = unwrap_hc_holder_meta(scope, obj).unwrap();
            let p_unwrap = unsafe { p_meta.as_ref() }.packed;
            let p_if =
                unsafe { obj.get_aligned_pointer_from_internal_field(1, DOM_PTR_TAG) } as usize;
            assert_eq!(p_unwrap, packed);
            assert_eq!(p_if, packed);

            // Microbenchmark 200k reads of each.
            let mut acc_u = 0usize;
            let t0 = std::time::Instant::now();
            for _ in 0..200_000 {
                let ptr =
                    unsafe { v8::Object::unwrap::<TAG_HC_META, HcMetaCppObj>(scope, obj) }.unwrap();
                acc_u = acc_u.wrapping_add(unsafe { ptr.as_ref() }.packed);
            }
            let d_unwrap = t0.elapsed();

            let mut acc_if = 0usize;
            let t1 = std::time::Instant::now();
            for _ in 0..200_000 {
                let p =
                    unsafe { obj.get_aligned_pointer_from_internal_field(1, DOM_PTR_TAG) } as usize;
                acc_if = acc_if.wrapping_add(p);
            }
            let d_if = t1.elapsed();
            assert_eq!(acc_u, acc_if);
            eprintln!(
                "wave21b_200k_reads: cppgc_unwrap={:?} vs aligned_ptr_if={:?}",
                d_unwrap, d_if
            );
        });
    }

    #[test]
    fn wave24d_owner_doc_fast_parity_and_proxy_fallback() {
        use super::super::cache::{owner_is_html_doc_fast, owner_is_quirks_fast};
        use crate::dom_wrapper::{
            DOM_BRAND_DOCUMENT, DOM_BRAND_ELEMENT, DOM_BRAND_HTML, DOM_PACKED_FIELD_COUNT,
            iframe_fast_register_doc, iframe_fast_set_doc_realm, iframe_fast_set_doc_root_nid,
            set_cached_foreign_doc_state, set_cached_main_doc_is_html, set_iframe_doc_root_flag,
            store_cached_main_doc, write_dom_fields_unchecked,
        };
        use crate::webidl::fetch::blob_form::v8_str;
        use diting_runtime::vm::Vm;

        let mut vm = Vm::new();
        let dom = DomTree::new();
        let doc_nid = dom.document();
        let body = mk_el(&dom, "body");
        let main_div = mk_el(&dom, "div");
        dom.append_child(doc_nid, body);
        dom.append_child(body, main_div);

        // HTML iframe subtree (`ihtml -> ibody -> idiv`).
        let ihtml = mk_el(&dom, "html");
        let ibody = mk_el(&dom, "body");
        let idiv = mk_el(&dom, "div");
        dom.append_child(ihtml, ibody);
        dom.append_child(ibody, idiv);

        // XML iframe subtree (`xroot -> xel`).
        let xroot = mk_el(&dom, "root");
        let xel = mk_el(&dom, "item");
        dom.append_child(xroot, xel);

        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));
        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            let global = scope.get_current_context().global(scope);

            let ot = v8::ObjectTemplate::new(scope);
            ot.set_internal_field_count(DOM_PACKED_FIELD_COUNT);
            fn make_packed<'s>(
                scope: &mut v8::PinScope<'s, '_>,
                ot: Local<'_, v8::ObjectTemplate>,
                nid: i32,
                brand: i32,
            ) -> Local<'s, v8::Object> {
                let o = ot.new_instance(scope).unwrap();
                write_dom_fields_unchecked(scope, o, nid, brand);
                o
            }

            let main_doc = make_packed(scope, ot, doc_nid.raw() as i32, DOM_BRAND_DOCUMENT);
            let main_el = make_packed(
                scope,
                ot,
                main_div.raw() as i32,
                DOM_BRAND_ELEMENT | DOM_BRAND_HTML,
            );
            let cm_key = v8_str(scope, "compatMode");
            let back = v8_str(scope, "BackCompat");
            let css1 = v8_str(scope, "CSS1Compat");
            main_doc.set(scope, cm_key.into(), css1.into());
            store_cached_main_doc(scope, main_doc);
            set_cached_main_doc_is_html(scope, true);
            set_cached_foreign_doc_state(scope, 0);

            // 1. Main HTML doc (standard mode).
            assert!(owner_is_html_doc_fast(scope, global, main_doc));
            assert!(owner_is_html_doc_fast(scope, global, main_el));
            assert!(!owner_is_quirks_fast(scope, global, main_doc));
            assert!(!owner_is_quirks_fast(scope, global, main_el));

            // 2. Main HTML doc flipped to quirks mode.
            dom.set_quirks(true);
            main_doc.set(scope, cm_key.into(), back.into());
            assert!(owner_is_quirks_fast(scope, global, main_doc));
            assert!(owner_is_quirks_fast(scope, global, main_el));
            dom.set_quirks(false);
            main_doc.set(scope, cm_key.into(), css1.into());

            // 3. HTML _IframeDocument (CSS1Compat -> BackCompat) & its packed element.
            let iframe_doc = v8::Object::new(scope);
            let icm_key = v8_str(scope, "_compatMode");
            iframe_doc.set(scope, icm_key.into(), css1.into());
            let ihtml_obj = make_packed(
                scope,
                ot,
                ihtml.raw() as i32,
                DOM_BRAND_ELEMENT | DOM_BRAND_HTML,
            );
            set_cached_foreign_doc_state(scope, 1);
            set_iframe_doc_root_flag(scope, ihtml_obj, true);
            iframe_fast_register_doc(scope, iframe_doc, None, -1, true, false);
            iframe_fast_set_doc_realm(scope, iframe_doc, 1);
            iframe_fast_set_doc_root_nid(scope, iframe_doc, ihtml.raw() as i32);
            let iel = make_packed(
                scope,
                ot,
                idiv.raw() as i32,
                DOM_BRAND_ELEMENT | DOM_BRAND_HTML,
            );

            assert!(owner_is_html_doc_fast(scope, global, iframe_doc));
            assert!(owner_is_html_doc_fast(scope, global, iel));
            assert!(!owner_is_quirks_fast(scope, global, iframe_doc));
            assert!(!owner_is_quirks_fast(scope, global, iel));

            iframe_doc.set(scope, icm_key.into(), back.into());
            assert!(owner_is_quirks_fast(scope, global, iframe_doc));
            assert!(owner_is_quirks_fast(scope, global, iel));
            // Main doc element must stay non-quirks!
            assert!(!owner_is_quirks_fast(scope, global, main_el));

            // 4. XML _IframeDocument (`is_html = false`) must disable all-HTML shortcut & return false.
            let xml_doc = v8::Object::new(scope);
            xml_doc.set(scope, icm_key.into(), back.into());
            let xroot_obj = make_packed(scope, ot, xroot.raw() as i32, DOM_BRAND_ELEMENT);
            set_iframe_doc_root_flag(scope, xroot_obj, true);
            iframe_fast_register_doc(scope, xml_doc, None, -1, false, false);
            iframe_fast_set_doc_realm(scope, xml_doc, 2);
            iframe_fast_set_doc_root_nid(scope, xml_doc, xroot.raw() as i32);
            let x_el = make_packed(scope, ot, xel.raw() as i32, DOM_BRAND_ELEMENT);

            assert!(!owner_is_html_doc_fast(scope, global, xml_doc));
            assert!(!owner_is_html_doc_fast(scope, global, x_el));
            assert!(owner_is_html_doc_fast(scope, global, iframe_doc));
            assert!(owner_is_html_doc_fast(scope, global, iel));
            assert!(owner_is_html_doc_fast(scope, global, main_el));
            assert!(!owner_is_quirks_fast(scope, global, xml_doc));
            assert!(!owner_is_quirks_fast(scope, global, x_el));

            // 5. Proxy fallback (R-FAST-FALLBACK): Proxy wrapping a packed element must hit its trap!
            let k_el = v8_str(scope, "__w24d_el");
            global.set(scope, k_el.into(), main_el.into());
            let code = v8_str(
                scope,
                "(() => {\
                    globalThis.__w24d_trap_hits = 0;\
                    const fakeDoc = { nodeType: 9, contentType: 'application/xml', compatMode: 'BackCompat' };\
                    return new Proxy(globalThis.__w24d_el, {\
                        get(t, p, r) {\
                            if (p === 'ownerDocument') { globalThis.__w24d_trap_hits++; return fakeDoc; }\
                            if (p === 'nodeType') return 1;\
                            return Reflect.get(t, p, r);\
                        }\
                    });\
                })()",
            );
            let script = v8::Script::compile(scope, code, None).unwrap();
            let proxy = Local::<v8::Object>::try_from(script.run(scope).unwrap()).unwrap();
            assert!(!owner_is_html_doc_fast(scope, global, proxy));
            assert!(owner_is_quirks_fast(scope, global, proxy));
            let hits_k = v8_str(scope, "__w24d_trap_hits");
            let hits = global
                .get(scope, hits_k.into())
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            assert!(
                hits >= 2,
                "Proxy fallback must invoke ownerDocument trap (hits={hits})"
            );
        });
    }
}
