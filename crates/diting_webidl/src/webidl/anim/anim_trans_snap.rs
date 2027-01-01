//! Before-change CSS transition snapshot gate for mutation paths (`style.*`,
//! `cssText`, `className`, `classList`, `setAttribute("class"|"style")`).
//!
//! Ensures stylesheet-declared transitions (e.g. `.tile { transition: transform 90ms }`)
//! capture their pre-write computed style on the very first mutation of a connected
//! element without requiring a prior `getComputedStyle(el)` flush, while keeping
//! zero-allocation O(1) bypasses for pages without transitions and elements already
//! snapped or known to have `transition-duration: 0s`.

use v8::Local;

use super::anim_lifecycle::PRIV_TRANS_LAST;
use super::anim_transition::{
    contains_ascii_ci, ensure_before_change_snapshot, is_in_trans_style_probe,
};
use crate::webidl::core::v8_util::priv_get_obj;

struct TransMutCache {
    sheet_stamp: (u64, u64, u64, u64, u64),
    sheet_has_trans: bool,
    no_trans: [(u64, u64, u64, u64, u64, i32); 64],
}

impl TransMutCache {
    const fn new() -> Self {
        Self {
            sheet_stamp: (u64::MAX, 0, 0, 0, 0),
            sheet_has_trans: false,
            no_trans: [(u64::MAX, 0, 0, 0, 0, -1); 64],
        }
    }
}

thread_local! {
    static TRANS_MUT_CACHE: std::cell::RefCell<TransMutCache> =
        const { std::cell::RefCell::new(TransMutCache::new()) };
}

#[inline]
pub(crate) fn is_transition_watched_prop(kebab: &str) -> bool {
    matches!(
        kebab,
        "opacity"
            | "color"
            | "background-color"
            | "transform"
            | "left"
            | "top"
            | "right"
            | "bottom"
            | "width"
            | "height"
    )
}

#[inline]
pub(crate) fn mark_trans_snap_bit_for_el(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    set: bool,
) {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        && nid >= 0
    {
        let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
            st.set_trans_snap_bit(nid, set);
        });
    }
}

#[inline]
pub(crate) fn clear_trans_inserted_for_el(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        && nid >= 0
    {
        let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
            st.clear_trans_inserted_this_turn(nid);
        });
    }
}

/// Fast O(1) cached check for whether any `<style>`, external, or adopted
/// stylesheet in `st` may declare CSS `transition` rules.
pub(crate) fn sheet_may_have_transition_realm(st: &crate::realm_state::WebidlRealmState) -> bool {
    let dom_g = st.dom_tree.borrow();
    let Some(dom) = dom_g.as_ref() else {
        return false;
    };
    let core_g = st.dom_core.borrow();
    let ext_rev = core_g.ext_sheets.borrow().rev();
    let stamp = (
        dom.tree_id(),
        dom.within_stylesheet_epoch(),
        dom.stylesheet_epoch(),
        ext_rev,
        st.cssom_anim_gen.get(),
    );
    let cached = TRANS_MUT_CACHE.with(|c| {
        let cache = c.borrow();
        (cache.sheet_stamp == stamp).then_some(cache.sheet_has_trans)
    });
    if let Some(hit) = cached {
        return hit;
    }
    let mut found = core_g
        .ext_sheets
        .borrow()
        .values()
        .any(|css| contains_ascii_ci(css, "transition"));
    if !found && dom.stylesheet_elem_count() > 0 {
        let rv = dom.read_view();
        let n_slots = rv.node_slot_count();
        for slot in 0..n_slots {
            let Some(id) = dom.live_node_id_at_slot(slot) else {
                continue;
            };
            let is_style = rv.get(id).is_some_and(|n| {
                n.as_element()
                    .is_some_and(|q| q.local.as_str().eq_ignore_ascii_case("style"))
            });
            if !is_style {
                continue;
            }
            let mut c_opt = rv.get(id).and_then(|n| n.first_child);
            while let Some(cid) = c_opt {
                let Some(cn) = rv.get(cid) else { break };
                if cn
                    .text_content_of_text_node()
                    .is_some_and(|t| contains_ascii_ci(t, "transition"))
                {
                    found = true;
                    break;
                }
                c_opt = cn.next_sibling;
            }
            if found {
                break;
            }
        }
    }
    if !found && st.has_adopted_sheets.get() {
        found = true;
    }
    TRANS_MUT_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        cache.sheet_stamp = stamp;
        cache.sheet_has_trans = found;
    });
    found
}

fn trans_elem_key_realm(
    st: &crate::realm_state::WebidlRealmState,
    nid: i32,
) -> Option<(u64, u64, u64, u64, u64, i32)> {
    let dom_g = st.dom_tree.borrow();
    let dom = dom_g.as_ref()?;
    let ext_rev = st.dom_core.borrow().ext_sheets.borrow().rev();
    Some((
        dom.tree_id(),
        dom.layout_epoch(),
        dom.within_epoch(),
        ext_rev,
        st.cssom_anim_gen.get(),
        nid,
    ))
}

/// Zero-V8-scope check for whether a watched CSS/class/style mutation on `nid`
/// needs a one-time before-change transition snapshot before overwriting DOM.
#[inline]
pub(crate) fn may_need_mutation_trans_snap_realm(
    st: &crate::realm_state::WebidlRealmState,
    nid: i32,
) -> bool {
    if nid < 0 || st.has_trans_snap_bit(nid) || st.is_trans_inserted_this_turn(nid) {
        return false;
    }
    if !sheet_may_have_transition_realm(st) {
        return false;
    }
    let connected = {
        let dom_g = st.dom_tree.borrow();
        dom_g
            .as_ref()
            .is_some_and(|d| d.is_connected(diting_dom::NodeId::new(nid as u32)))
    };
    if !connected {
        return false;
    }
    let Some(elem_key) = trans_elem_key_realm(st, nid) else {
        return false;
    };
    let slot_i = ((nid as u32).wrapping_mul(2654435761) as usize) & 63;
    !TRANS_MUT_CACHE.with(|c| c.borrow().no_trans[slot_i] == elem_key)
}

/// Zero-V8-scope check from a raw `&v8::Isolate` (for V8 Fast API callbacks).
#[inline]
pub(crate) fn may_need_mutation_trans_snap_iso(isolate: &v8::Isolate, nid: i32) -> bool {
    let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(isolate) else {
        return false;
    };
    let rp = fp.realm_state.get();
    if rp.is_null() {
        return false;
    }
    // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate.
    let st = unsafe { &*rp };
    may_need_mutation_trans_snap_realm(st, nid)
}

#[inline]
pub(crate) fn may_need_mutation_trans_snap_scope(scope: &v8::PinScope<'_, '_>, nid: i32) -> bool {
    crate::realm_state::with_active_realm_ref(scope, |st| {
        may_need_mutation_trans_snap_realm(st, nid)
    })
    .unwrap_or(false)
}

/// Snapshot before-change computed style before a `style.*`, `cssText`, `class`,
/// or `style` attribute write on an already-connected element whose stylesheet
/// may declare CSS transitions.
pub(crate) fn ensure_before_change_snapshot_for_mutation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if is_in_trans_style_probe() {
        return;
    }
    let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
    else {
        return;
    };
    if nid < 0 || !may_need_mutation_trans_snap_scope(scope, nid) {
        return;
    }
    let elem_key =
        crate::realm_state::with_active_realm_ref(scope, |st| trans_elem_key_realm(st, nid))
            .flatten();
    ensure_before_change_snapshot(scope, global, el, true);
    if priv_get_obj(scope, el, PRIV_TRANS_LAST).is_none()
        && let Some(key) = elem_key
    {
        let slot_i = ((nid as u32).wrapping_mul(2654435761) as usize) & 63;
        TRANS_MUT_CACHE.with(|c| c.borrow_mut().no_trans[slot_i] = key);
    }
}
