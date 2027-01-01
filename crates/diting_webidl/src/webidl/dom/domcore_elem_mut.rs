//! Native `Element` animation (`animate`, `getAnimations`) and
//! `ParentNode` / `ChildNode` mutators (`remove`, `append`, `prepend`,
//! `replaceChildren`, `before`, `after`, `replaceWith`).
//!
//! Split partner of `domcore_elem_box_d2.rs`.

#[path = "domcore_elem_mut_fast.rs"]
mod fast;

pub(crate) use fast::maybe_install_child_node_tc_fast;

#[cfg(test)]
use fast::DIRECT_APPEND_HITS;

use v8::{FunctionCallbackArguments, Local, Name, PropertyDescriptor};

use super::domcore_node::nid_val;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, prop_i32, prop_obj, prop_u32, webidl_cb,
};
use crate::webidl::crypto::crypto_keys::set_str;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::svg::svg_values::{set_num, svg_dmth, svg_proto};

// ---------- animate / getAnimations -----------------------------------------

webidl_cb!(pub(crate) fn cb_anim_end_timer(scope, args) -> Option<()> {
    let arr = as_arr(args.data())?;
    let (Some(el), Some(dur_s)) = (arr.get_index(scope, 0), arr.get_index(scope, 1)) else {
        return None;
    };
    let global = scope.get_current_context().global(scope);
    if call_global(scope, global, "_nodeInDocument", &[el]).is_some_and(|v| v.boolean_value(scope))
    {
        let ev_n = v8_str(scope, "animationend");
        let emp = v8_str(scope, "");
        let _ = call_global(
            scope,
            global,
            "_dispatchAnimationEvent",
            &[el, ev_n.into(), emp.into(), dur_s],
        );
    }
});

webidl_cb!(pub(crate) fn cb_anim_timing(scope, args, mut rv) {
    let o = v8::Object::new(scope);
    set_prop(scope, o, "duration", args.data());
    rv.set(o.into());
});

webidl_cb!(pub(crate) fn cb_el_animate(scope, args, mut rv) {
    let this = args.this();
    let opt = args.get(1);
    let dur_v: Local<v8::Value> = if opt.is_number() {
        opt
    } else {
        as_obj(opt)
            .and_then(|o| get_prop(scope, o, "duration"))
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::Integer::new(scope, 0).into())
    };
    let global = scope.get_current_context().global(scope);
    if call_global(scope, global, "_nodeInDocument", &[this.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        let dur_ms = dur_v
            .number_value(scope)
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        let dur_sec = (dur_ms / 1000.0).max(0.0);
        let ev_s = v8_str(scope, "animationstart");
        let emp = v8_str(scope, "");
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(
            scope,
            global,
            "_dispatchAnimationEvent",
            &[this.into(), ev_s.into(), emp.into(), z.into()],
        );
        let payload = v8::Array::new(scope, 2);
        payload.set_index(scope, 0, this.into());
        let dsv = v8::Number::new(scope, dur_sec);
        payload.set_index(scope, 1, dsv.into());
        if let Some(cb) = v8::Function::builder_raw(cb_anim_end_timer)
            .data(payload.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let ms_v = v8::Number::new(scope, dur_sec * 1000.0);
            let _ = call_global(scope, global, "setTimeout", &[cb.into(), ms_v.into()]);
        }
    }
    let out = v8::Object::new(scope);
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let u = v8::undefined(scope);
        let _ = res.resolve(scope, u.into());
        let fin_p = res.get_promise(scope);
        set_prop(scope, out, "finished", fin_p.into());
    }
    set_num(scope, out, "currentTime", 0.0);
    set_str(scope, out, "playState", "finished");
    let eff = v8::Object::new(scope);
    if let Some(tfn) = v8::Function::builder_raw(cb_anim_timing)
        .data(dur_v)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        set_prop(scope, eff, "getComputedTiming", tfn.into());
    }
    set_prop(scope, out, "effect", eff.into());
    for m in [
        "cancel",
        "finish",
        "play",
        "pause",
        "reverse",
        "addEventListener",
        "removeEventListener",
    ] {
        if let Some(nf) = v8::Function::builder_raw(crate::webidl::core::v8_util::cb_noop)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            set_prop(scope, out, m, nf.into());
        }
    }
    let nl = v8::null(scope);
    set_prop(scope, out, "onfinish", nl.into());
    set_prop(scope, out, "oncancel", nl.into());
    rv.set(out.into());
});

// ---------- ParentNode & ChildNode mutators ---------------------------------

fn convert_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<Vec<Local<'s, v8::Object>>> {
    let mut out = Vec::with_capacity(args.length() as usize);
    let mut doc_opt: Option<Local<v8::Object>> = None;
    let has_mem = crate::dom_wrapper::has_membrane_objects(scope);
    for i in 0..args.length() {
        let n = args.get(i);
        if let Some(no) = as_obj(n) {
            let raw = if has_mem {
                crate::webidl::core::dispatch::unwrap_membrane_only(scope, no).unwrap_or(no)
            } else {
                no
            };
            if crate::dom_wrapper::dom_node_nid_and_brand_fast(raw).is_some()
                || crate::dom_wrapper::dom_node_nid(scope, raw).is_some()
            {
                out.push(raw);
                continue;
            }
        }
        let doc = match doc_opt {
            Some(d) => d,
            None => {
                let d = prop_obj(scope, global, "document")?;
                doc_opt = Some(d);
                d
            }
        };
        let s = n.to_string(scope)?;
        let tn = call_method(scope, doc, "createTextNode", &[s.into()]).and_then(as_obj)?;
        out.push(tn);
    }
    Some(out)
}

pub(crate) fn cb_el_remove_slow_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) {
    if let Some(p) = prop_obj(scope, this, "parentNode") {
        let _ = call_method(scope, p, "removeChild", &[this.into()]);
    }
}

webidl_cb!(pub(crate) fn cb_el_remove(scope, args) {
    super::domcore_elem_fast_api::remove_child_node_in_scope(scope, args.this());
});

fn convert_nodes_into_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    conv: Vec<Local<'s, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    if conv.len() == 1 {
        return Some(conv[0]);
    }
    let doc = prop_obj(scope, global, "document")?;
    let frag = call_method(scope, doc, "createDocumentFragment", &[]).and_then(as_obj)?;
    for n in conv {
        call_method(scope, frag, "appendChild", &[n.into()])?;
    }
    Some(frag)
}

webidl_cb!(pub(crate) fn cb_el_append(scope, args, mut rv) {
    if fast::try_el_append_prepend_direct(scope, &args, &mut rv, false) {
        return;
    }
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let Some(conv) = convert_nodes(scope, global, &args) else {
        return;
    };
    if !conv.is_empty()
        && let Some(node) = convert_nodes_into_node(scope, global, conv)
    {
        let _ = call_method(scope, args.this(), "appendChild", &[node.into()]);
    }
});

webidl_cb!(pub(crate) fn cb_el_prepend(scope, args, mut rv) {
    if fast::try_el_append_prepend_direct(scope, &args, &mut rv, true) {
        return;
    }
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let Some(conv) = convert_nodes(scope, global, &args) else {
        return;
    };
    if conv.is_empty() {
        return;
    }
    let this = args.this();
    let ref_v = get_prop(scope, this, "firstChild").unwrap_or_else(|| v8::null(scope).into());
    if let Some(node) = convert_nodes_into_node(scope, global, conv) {
        if ref_v.boolean_value(scope) {
            let _ = call_method(scope, this, "insertBefore", &[node.into(), ref_v]);
        } else {
            let _ = call_method(scope, this, "appendChild", &[node.into()]);
        }
    }
});

fn subtree_intersects_ce_state(
    dom: &diting_dom::DomTree,
    parent_id: diting_dom::NodeId,
    new_ids: &[diting_dom::NodeId],
    ce_states: &std::collections::HashMap<diting_dom::NodeId, crate::dom_core::CeNodeState>,
) -> bool {
    let rv = dom.read_view();
    let check_root = |root: diting_dom::NodeId| -> bool {
        let mut cur = root;
        let mut steps = 0usize;
        loop {
            steps += 1;
            if steps > 200_000 {
                return true;
            }
            if ce_states.contains_key(&cur) {
                return true;
            }
            if let Some(child) = rv.get(cur).and_then(|n| n.first_child)
                && child != cur
            {
                cur = child;
                continue;
            }
            loop {
                if cur == root {
                    return false;
                }
                let node = rv.get(cur);
                if let Some(next) = node.and_then(|n| n.next_sibling) {
                    cur = next;
                    break;
                }
                match node.and_then(|n| n.parent) {
                    Some(p) if p != cur => cur = p,
                    _ => return false,
                }
            }
        }
    };
    let mut old_cur = rv.get(parent_id).and_then(|n| n.first_child);
    let mut sibs = 0usize;
    while let Some(oid) = old_cur {
        sibs += 1;
        if sibs > 200_000 || check_root(oid) {
            return true;
        }
        old_cur = rv.get(oid).and_then(|n| n.next_sibling);
    }
    for &nid in new_ids {
        if check_root(nid) {
            return true;
        }
    }
    false
}

/// Collect any ALREADY-wrapped strict descendants of `roots` using an already
/// borrowed `DomReadView` and `DomWrapperTable` (zero per-node `RefCell`
/// borrows or TLS lookups). Used to keep `PRIV_OWNER_DOC` coherent on
/// cross-document `replaceChildren` adoption.
fn collect_wrapped_descendants_in_borrow(
    rv: &diting_dom::DomReadView<'_>,
    wrappers: &crate::dom_wrapper::DomWrapperTable,
    roots: &[i32],
    out: &mut Vec<i32>,
) {
    for &root_i in roots {
        if root_i < 0 {
            continue;
        }
        let root = diting_dom::NodeId::new(root_i as u32);
        let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
            continue;
        };
        let mut steps = 0usize;
        loop {
            steps += 1;
            if steps > 200_000 {
                break;
            }
            let cid = cur.raw() as i32;
            if wrappers.is_live_ref(cid) {
                out.push(cid);
            }
            if let Some(child) = rv.get(cur).and_then(|n| n.first_child)
                && child != cur
            {
                cur = child;
                continue;
            }
            loop {
                if cur == root {
                    break;
                }
                let node = rv.get(cur);
                if let Some(next) = node.and_then(|n| n.next_sibling) {
                    cur = next;
                    break;
                }
                match node.and_then(|n| n.parent) {
                    Some(p) if p != cur => cur = p,
                    _ => {
                        cur = root;
                        break;
                    }
                }
            }
            if cur == root {
                break;
            }
        }
    }
}

#[cfg(test)]
static BULK_RC_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Single-borrow Rust fast path for `Element.prototype.replaceChildren(...nodes)`
/// (and empty `element.textContent = ""` clearing element children).
///
/// Bypasses `convert_nodes`, temporary `DocumentFragment` construction, and
/// `2N + M` JS `appendChild`/`removeChild` round-trips when no observers, live
/// ranges, node iterators, active animations, custom-element descendants, or
/// special elements are involved. Fuses doc-root validation, MO/focus/CE checks,
/// `replace_children_fast`, and wrapped-descendant collection into ONE realm
/// borrow.
fn try_replace_children_bulk_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    objs: &[Local<'s, v8::Object>],
    new_ids: &[diting_dom::NodeId],
    new_i32s: &[i32],
    has_elem_arg: bool,
) -> bool {
    use crate::dom_wrapper::{
        DOM_BRAND_ELEMENT, dom_node_nid, dom_node_nid_and_brand, dom_node_nid_and_brand_fast,
    };
    use crate::webidl::core::v8_util::{
        PRIV_OWNER_DOC, as_map, priv_get, priv_get_arr, priv_get_bool, priv_get_obj,
        priv_key_bytes, priv_set,
    };

    let Some((parent_nid, parent_brand)) =
        dom_node_nid_and_brand_fast(this).or_else(|| dom_node_nid_and_brand(scope, this))
    else {
        return false;
    };
    if parent_nid < 0 || (parent_brand & DOM_BRAND_ELEMENT) == 0 {
        return false;
    }
    let sr_arr = super::domcore_node::sr_slot_arr(scope, global);
    let has_live_range_map = sr_arr
        .and_then(|a| a.get_index(scope, 6))
        .and_then(as_map)
        .is_some_and(|m| m.size() > 0);
    let anim_st = sr_arr.and_then(|a| a.get_index(scope, 4)).and_then(as_arr);
    let has_active_anims = anim_st.is_some_and(|st| {
        crate::webidl::anim::anim_lifecycle::st_map(
            scope,
            st,
            crate::webidl::anim::anim_lifecycle::ST_ANIM_TRACKED,
        )
        .is_some_and(|m| m.size() > 0)
            || crate::webidl::anim::anim_lifecycle::st_map(
                scope,
                st,
                crate::webidl::anim::anim_lifecycle::ST_TRANS_TRACKED,
            )
            .is_some_and(|m| m.size() > 0)
    });
    if has_live_range_map
        || super::selection::sel_has_composed_or_shadow(scope, global)
        || super::events_handlers::has_active_pointer_captures(scope, global)
        || priv_get_arr(scope, global, b"diting#g:activeNodeIters").is_some_and(|a| a.length() > 0)
        || has_active_anims
    {
        return false;
    }
    let focused_nid: Option<i32> =
        if let Some(fo) = priv_get_obj(scope, global, b"diting#g:focused") {
            if priv_get_bool(scope, global, b"diting#g:inMoveBefore") {
                return false;
            }
            match dom_node_nid(scope, fo) {
                Some(fnid) if fnid >= 0 => Some(fnid),
                _ => return false,
            }
        } else {
            None
        };
    let main_doc_cached = crate::dom_wrapper::cached_main_doc_fast(scope);
    let has_fs = main_doc_cached.is_some_and(|d| {
        priv_get(scope, d, b"diting#d:fullscreenEl").is_some_and(|v| v.is_object())
    });
    if has_fs
        || priv_get_arr(scope, global, b"diting#g:openCloseables").is_some_and(|a| a.length() > 0)
        || priv_get_arr(scope, global, b"diting#g:modalDialogs").is_some_and(|a| a.length() > 0)
    {
        return false;
    }

    let doc_flags = crate::dom_wrapper::cached_realm_doc_flags(scope);
    let check_owner_doc = !matches!(doc_flags, Some((0, _)));
    let parent_id = diting_dom::NodeId::new(parent_nid as u32);
    let mut wrapped_descs: Vec<i32> = Vec::new();
    let run_core = |c: &crate::dom_core::DomCore,
                    dom: &diting_dom::DomTree,
                    h: Option<&dyn crate::layout_host::LayoutStyleHost>,
                    wrappers_opt: Option<&crate::dom_wrapper::DomWrapperTable>,
                    wrapped_descs: &mut Vec<i32>|
     -> Option<(Vec<diting_dom::NodeId>, bool, bool)> {
        if has_elem_arg
            && let Some(w) = wrappers_opt
            && new_i32s.iter().any(|&cnid| w.is_doc_root_nid(cnid))
        {
            return None;
        }
        if c.has_mo.get() {
            if c.mo_has_observer_on_chain(dom, parent_id) {
                return None;
            }
            let rv = dom.read_view();
            for &nid in new_ids {
                if let Some(op) = rv.get(nid).and_then(|n| n.parent)
                    && op != parent_id
                    && c.mo_has_observer_on_chain(dom, op)
                {
                    return None;
                }
            }
        }
        let mut clear_focus = false;
        if let Some(fnid) = focused_nid {
            let fid = diting_dom::NodeId::new(fnid as u32);
            let rv = dom.read_view();
            let mut cur = Some(fid);
            let mut hops = 0usize;
            while let Some(id) = cur {
                hops += 1;
                if hops > 65_536 || new_ids.contains(&id) {
                    return None;
                }
                if id == parent_id && fid != parent_id {
                    clear_focus = true;
                }
                cur = rv.get(id).and_then(|n| n.parent);
            }
        }
        {
            let ce_states = c.ce_state.borrow();
            if !ce_states.is_empty()
                && subtree_intersects_ce_state(dom, parent_id, new_ids, &ce_states)
            {
                return None;
            }
        }
        let res = dom.replace_children_fast(parent_id, new_ids)?;
        if clear_focus && let Some(fnid) = focused_nid {
            let fid = diting_dom::NodeId::new(fnid as u32);
            if dom.focused_node() == Some(fid) {
                dom.set_focused_node(None);
            }
        }
        c.bump_mutation_epoch();
        if let Some(host) = h {
            host.invalidate_layout(res.1);
        }
        if check_owner_doc
            && !new_i32s.is_empty()
            && let Some(w) = wrappers_opt
        {
            let rv = dom.read_view();
            collect_wrapped_descendants_in_borrow(&rv, w, new_i32s, wrapped_descs);
        }
        Some((res.0, res.1, clear_focus))
    };

    let mut did_wrapper_checks = false;
    let realm_res = crate::dom_wrapper::with_fast_realm(scope, |st| {
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let core_g = st.dom_core.borrow();
        let host_g = st.layout_host.borrow();
        let wrappers_g = st.dom_wrappers.borrow();
        did_wrapper_checks = true;
        run_core(
            core_g.as_ref(),
            dom,
            host_g.as_deref(),
            Some(&wrappers_g),
            &mut wrapped_descs,
        )
    });
    let Some((old_children, parent_is_connected, clear_focus)) = (match realm_res {
        Some(res) => res,
        None => {
            if has_elem_arg
                && new_i32s
                    .iter()
                    .any(|&cnid| crate::dom_wrapper::is_doc_root_nid(scope, cnid))
            {
                return false;
            }
            crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
                run_core(c, dom, h, None, &mut wrapped_descs)
            })
            .flatten()
        }
    }) else {
        return false;
    };

    if clear_focus {
        let nl: Local<v8::Value> = v8::null(scope).into();
        priv_set(scope, global, b"diting#g:focused", nl);
    }

    // Cross-document adoption: keep `PRIV_OWNER_DOC` coherent on `objs`
    // and any ALREADY-wrapped descendants without wrapping unwrapped nodes.
    if check_owner_doc && !objs.is_empty() {
        let dest_opt = if parent_is_connected && matches!(doc_flags, Some((1, _))) {
            main_doc_cached.map(|d| (d, true)).or_else(|| {
                crate::webidl::iframe::iframe_scripts::node_owning_doc(scope, global, this)
                    .map(|d| (d, true))
            })
        } else {
            let fstate = doc_flags.map(|(f, _)| i32::from(f));
            match crate::dom_wrapper::iframe_fast_resolve_owner_doc(scope, parent_nid, fstate) {
                crate::dom_wrapper::FastOwnerDocResult::MainDoc => {
                    main_doc_cached.map(|d| (d, true))
                }
                crate::dom_wrapper::FastOwnerDocResult::ForeignDoc(d) => Some((d, false)),
                _ => crate::webidl::iframe::iframe_scripts::node_owning_doc(scope, global, this)
                    .map(|d| {
                        let is_main = if let Some(md) = main_doc_cached
                            && !d.is_proxy()
                        {
                            md.strict_equals(d.into())
                        } else {
                            super::dom_wrap_sel::is_main_document_fast(scope, global, d)
                        };
                        (d, is_main)
                    }),
            }
        };
        if let Some((dest_doc, dest_is_main)) = dest_opt {
            let dest_val: Local<v8::Value> = dest_doc.into();
            let od_pk = priv_key_bytes(scope, PRIV_OWNER_DOC);
            if dest_is_main {
                for &obj in objs {
                    if let Some(v) = obj.get_private(scope, od_pk)
                        && v.is_object()
                        && !v.strict_equals(dest_val)
                    {
                        let _ = obj.set_private(scope, od_pk, dest_val);
                    }
                }
            } else {
                // Direct `set_private` skips the redundant `get_private` FFI per
                // adopted node (100% of freshly parsed `DOMParser` nodes lack it).
                for &obj in objs {
                    let _ = obj.set_private(scope, od_pk, dest_val);
                }
            }
            if !did_wrapper_checks {
                let _ = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                    let rv = h.0.read_view();
                    for &root_i in new_i32s {
                        if root_i < 0 {
                            continue;
                        }
                        let root = diting_dom::NodeId::new(root_i as u32);
                        let Some(mut cur) = rv.get(root).and_then(|n| n.first_child) else {
                            continue;
                        };
                        let mut steps = 0usize;
                        loop {
                            steps += 1;
                            if steps > 200_000 {
                                break;
                            }
                            let cid = cur.raw() as i32;
                            if crate::dom_wrapper::wrapper_is_live(scope, cid) {
                                wrapped_descs.push(cid);
                            }
                            if let Some(child) = rv.get(cur).and_then(|n| n.first_child)
                                && child != cur
                            {
                                cur = child;
                                continue;
                            }
                            loop {
                                if cur == root {
                                    break;
                                }
                                let node = rv.get(cur);
                                if let Some(next) = node.and_then(|n| n.next_sibling) {
                                    cur = next;
                                    break;
                                }
                                match node.and_then(|n| n.parent) {
                                    Some(p) if p != cur => cur = p,
                                    _ => {
                                        cur = root;
                                        break;
                                    }
                                }
                            }
                            if cur == root {
                                break;
                            }
                        }
                    }
                });
            }
            for dnid in wrapped_descs {
                if let Some(w) = crate::dom_wrapper::wrapper_get_fast(scope, dnid) {
                    if dest_is_main {
                        if let Some(v) = w.get_private(scope, od_pk)
                            && v.is_object()
                            && !v.strict_equals(dest_val)
                        {
                            let _ = w.set_private(scope, od_pk, dest_val);
                        }
                    } else {
                        let _ = w.set_private(scope, od_pk, dest_val);
                    }
                }
            }
        }
    }

    if !old_children.is_empty() {
        let old_nids: Vec<i32> = old_children.into_iter().map(|id| id.raw() as i32).collect();
        crate::dom_wrapper::wrapper_demote_subtrees(scope, &old_nids);
    }
    let in_live_iframe =
        !parent_is_connected && crate::dom_wrapper::wrapper_is_in_live_iframe(scope, parent_nid);
    if !new_i32s.is_empty() && (parent_is_connected || in_live_iframe) {
        crate::dom_wrapper::wrapper_promote_subtrees(scope, new_i32s);
        if crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global) {
            crate::webidl::anim::anim_lifecycle::schedule_anim_insert_direct(
                scope,
                global,
                anim_st,
                this.into(),
                true,
            );
        }
    }
    crate::dom_wrapper::drain_pending_gc(scope);
    #[cfg(test)]
    BULK_RC_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    true
}

/// Fast single-borrow clear for `element.textContent = ""` when `this` has
/// non-Text (element) children (e.g. Perf-Dashboard `ComponentBase.renderReplace`).
#[inline]
pub(super) fn try_replace_children_bulk_empty(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    try_replace_children_bulk_inner(scope, global, this, &[], &[], &[], false)
}

/// Single-pass `replaceChildren(...args)` fast path avoiding `convert_nodes`'s
/// double `(nid, brand)` unpack and throwaway `Vec` when all args are clean
/// DOM wrappers (with stack arrays for `<= 16` args).
fn try_replace_children_bulk_args<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
    args: &FunctionCallbackArguments<'s>,
) -> bool {
    use crate::dom_wrapper::{
        DOM_BRAND_CDATA, DOM_BRAND_COMMENT, DOM_BRAND_ELEMENT, DOM_BRAND_TEXT,
        dom_node_nid_and_brand, dom_node_nid_and_brand_fast,
    };

    let nargs = args.length().max(0) as usize;
    if nargs == 0 {
        return try_replace_children_bulk_inner(scope, global, this, &[], &[], &[], false);
    }
    let has_mem = crate::dom_wrapper::has_membrane_objects(scope);
    let mut has_elem_arg = false;
    if nargs <= 16 {
        let mut objs = [this; 16];
        let mut new_ids = [diting_dom::NodeId::new(0); 16];
        let mut new_i32s = [0i32; 16];
        for i in 0..nargs {
            let Some(no) = as_obj(args.get(i as i32)) else {
                return false;
            };
            let raw = if has_mem {
                crate::webidl::core::dispatch::unwrap_membrane_only(scope, no).unwrap_or(no)
            } else {
                no
            };
            let Some((cnid, cbrand)) =
                dom_node_nid_and_brand_fast(raw).or_else(|| dom_node_nid_and_brand(scope, raw))
            else {
                return false;
            };
            if cnid < 0
                || (cbrand & (DOM_BRAND_ELEMENT | DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) == 0
                || (cbrand & DOM_BRAND_CDATA) != 0
            {
                return false;
            }
            if (cbrand & DOM_BRAND_ELEMENT) != 0 {
                has_elem_arg = true;
            }
            objs[i] = raw;
            new_ids[i] = diting_dom::NodeId::new(cnid as u32);
            new_i32s[i] = cnid;
        }
        return try_replace_children_bulk_inner(
            scope,
            global,
            this,
            &objs[..nargs],
            &new_ids[..nargs],
            &new_i32s[..nargs],
            has_elem_arg,
        );
    }
    let mut objs = Vec::with_capacity(nargs);
    let mut new_ids = Vec::with_capacity(nargs);
    let mut new_i32s = Vec::with_capacity(nargs);
    for i in 0..nargs {
        let Some(no) = as_obj(args.get(i as i32)) else {
            return false;
        };
        let raw = if has_mem {
            crate::webidl::core::dispatch::unwrap_membrane_only(scope, no).unwrap_or(no)
        } else {
            no
        };
        let Some((cnid, cbrand)) =
            dom_node_nid_and_brand_fast(raw).or_else(|| dom_node_nid_and_brand(scope, raw))
        else {
            return false;
        };
        if cnid < 0
            || (cbrand & (DOM_BRAND_ELEMENT | DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) == 0
            || (cbrand & DOM_BRAND_CDATA) != 0
        {
            return false;
        }
        if (cbrand & DOM_BRAND_ELEMENT) != 0 {
            has_elem_arg = true;
        }
        objs.push(raw);
        new_ids.push(diting_dom::NodeId::new(cnid as u32));
        new_i32s.push(cnid);
    }
    try_replace_children_bulk_inner(
        scope,
        global,
        this,
        &objs,
        &new_ids,
        &new_i32s,
        has_elem_arg,
    )
}

webidl_cb!(pub(crate) fn cb_el_replace_children(scope, global, args) -> Option<()> {
    let raw_this = args.this();
    let this = if crate::dom_wrapper::has_membrane_objects(scope) {
        crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw_this).unwrap_or(raw_this)
    } else {
        raw_this
    };
    if try_replace_children_bulk_args(scope, global, this, &args) {
        return None;
    }
    let conv = convert_nodes(scope, global, &args)?;
    let this_is_elem = prop_i32(scope, this, "nodeType") == Some(1);
    // DOM §4.2.5 replaceChildren: validate pre-insertion of the converted
    // nodes/fragment BEFORE removing any existing children.
    let single_or_frag: Option<Local<v8::Object>> = if conv.is_empty() {
        None
    } else if conv.len() == 1 {
        Some(conv[0])
    } else {
        let doc = prop_obj(scope, this, "ownerDocument")
            .or_else(|| prop_obj(scope, global, "document"))?;
        let frag = call_method(scope, doc, "createDocumentFragment", &[]).and_then(as_obj)?;
        for n in &conv {
            call_method(scope, frag, "appendChild", &[(*n).into()])?;
        }
        Some(frag)
    };
    if let Some(candidate) = single_or_frag
        && !super::domcore_node_tree::check_pre_insert_valid(
            scope,
            global,
            this,
            candidate,
            None,
            this_is_elem,
            false,
            "replaceChildren",
        ) {
            return None;
        }
    let rc_has_mo = match single_or_frag {
        Some(cand) => super::domcore_scan::frag_fast::mo_may_watch_child_list_objs(
            scope,
            global,
            &[this, cand],
        ),
        None => {
            super::domcore_scan::frag_fast::mo_may_watch_child_list_objs(scope, global, &[this])
        }
    };
    if !rc_has_mo {
        let mut prev: Option<Local<v8::Value>> = None;
        let mut steps = 0usize;
        while let Some(c) = get_prop(scope, this, "firstChild").filter(|v| v.boolean_value(scope)) {
            if prev.is_some_and(|p| p.strict_equals(c))
                || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
            {
                break;
            }
            prev = Some(c);
            steps += 1;
            call_method(scope, this, "removeChild", &[c])?;
        }
        if let Some(candidate) = single_or_frag {
            call_method(scope, this, "appendChild", &[candidate.into()])?;
        }
        return None;
    }
    // Flatten `DocumentFragment` children for the single atomic `childList`
    // MutationObserver record while emitting removal records for any nodes
    // reparented out of OTHER parents.
    let mut flat_added: Vec<Local<v8::Object>> = Vec::new();
    if let Some(candidate) = single_or_frag {
        if prop_i32(scope, candidate, "nodeType") == Some(11) {
            if let Some(cn) = prop_obj(scope, candidate, "childNodes") {
                let clen = prop_u32(scope, cn, "length").unwrap_or(0).min(100_000);
                for i in 0..clen {
                    if let Some(k) = idx_obj(scope, cn, i) {
                        flat_added.push(k);
                    }
                }
            }
        } else {
            flat_added.push(candidate);
        }
    }
    let old_nids = v8::Array::new(scope, 0);
    if let Some(cn) = prop_obj(scope, this, "childNodes") {
        const MAX_REPLACE_CHILDREN_SNAP: u32 = 100_000;
        let clen = prop_u32(scope, cn, "length")
            .unwrap_or(0)
            .min(MAX_REPLACE_CHILDREN_SNAP);
        for i in 0..clen {
            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                break;
            }
            if let Some(no) = idx_obj(scope, cn, i) {
                let nv = nid_val(scope, no);
                old_nids.set_index(scope, i, nv);
            }
        }
    }
    // Emit normal removal from any OTHER parent (outside `this`) before replacing.
    for n in &flat_added {
        if let Some(op) = prop_obj(scope, *n, "parentNode")
            && !op.strict_equals(this.into()) && prop_i32(scope, op, "nodeType") != Some(11) {
                call_method(scope, op, "removeChild", &[(*n).into()])?;
            }
    }
    let bt = v8::Boolean::new(scope, true);
    let mut prev: Option<Local<v8::Value>> = None;
    let mut steps = 0usize;
    while let Some(c) = get_prop(scope, this, "firstChild").filter(|v| v.boolean_value(scope)) {
        if prev.is_some_and(|p| p.strict_equals(c))
            || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
        {
            break;
        }
        prev = Some(c);
        steps += 1;
        call_method(scope, this, "removeChild", &[c, bt.into()])?;
    }
    let added = v8::Array::new(scope, flat_added.len() as i32);
    for (i, n) in flat_added.iter().enumerate() {
        let nv = nid_val(scope, *n);
        added.set_index(scope, i as u32, nv);
        call_method(scope, this, "appendChild", &[(*n).into(), bt.into()])?;
    }
    if added.length() > 0 || old_nids.length() > 0 {
        let nl: Local<v8::Value> = v8::null(scope).into();
        let cl = v8_str(scope, "childList");
        let pnid = nid_val(scope, this);
        let _ = call_global(
            scope,
            global,
            "__notifyMutation",
            &[
                cl.into(),
                pnid,
                added.into(),
                old_nids.into(),
                nl,
                nl,
                nl,
                nl,
            ],
        );
    }
});

// mode: 0 = before, 1 = after, 2 = replaceWith
webidl_cb!(pub(crate) fn cb_el_before_after_replace(scope, args) -> Option<()> {
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let raw_this = args.this();
    if (mode == 0 || mode == 1)
        && args.length() == 1
        && !crate::dom_wrapper::has_membrane_objects(scope)
        && let Ok(c_obj) = Local::<v8::Object>::try_from(args.get(0))
        && fast::try_before_after_single_direct(scope, raw_this, c_obj, mode)
    {
        return None;
    }
    let this = crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw_this)
        .unwrap_or(raw_this);
    let parent = prop_obj(scope, this, "parentNode")?;
    let global = scope.get_current_context().global(scope);
    let conv = convert_nodes(scope, global, &args)?;
    let in_conv = |cand: Local<'_, v8::Value>| -> bool {
        conv.iter().any(|n| {
            let nv: Local<v8::Value> = (*n).into();
            nv.strict_equals(cand)
        })
    };
    let mut cur = if mode == 0 {
        Some(this.into())
    } else {
        get_prop(scope, this, "nextSibling")
    };
    let mut steps = 0usize;
    let mut prev: Option<Local<v8::Value>> = None;
    while let Some(c) = cur.filter(|v| !v.is_null_or_undefined()) {
        if !in_conv(c) {
            break;
        }
        if prev.is_some_and(|p| p.strict_equals(c))
            || steps >= 65_536
            || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
        {
            cur = None;
            break;
        }
        prev = Some(c);
        steps += 1;
        cur = as_obj(c).and_then(|co| get_prop(scope, co, "nextSibling"));
    }
    let ref_v = cur
        .filter(|v| !v.is_null_or_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    if mode == 2 && !in_conv(this.into()) {
        if conv.len() == 1 {
            let nt = prop_i32(scope, conv[0], "nodeType").unwrap_or(0);
            if nt != 11 {
                let _ = call_method(
                    scope,
                    parent,
                    "replaceChild",
                    &[conv[0].into(), this.into()],
                );
                return None;
            }
        }
        if super::domcore_scan::frag_fast::mo_may_watch_child_list_objs(scope, global, &[parent]) {
            let nl: Local<v8::Value> = v8::null(scope).into();
            let prev_nid = prop_obj(scope, this, "previousSibling")
                .map(|o| nid_val(scope, o))
                .unwrap_or(nl);
            let next_nid = prop_obj(scope, this, "nextSibling")
                .map(|o| nid_val(scope, o))
                .unwrap_or(nl);
            let removed = v8::Array::new(scope, 1);
            let this_nid = nid_val(scope, this);
            removed.set_index(scope, 0, this_nid);
            let bt = v8::Boolean::new(scope, true);
            let _ = call_method(scope, parent, "removeChild", &[this.into(), bt.into()]);
            let added = v8::Array::new(scope, 0);
            let mut ai = 0u32;
            for n in conv {
                let nt = prop_i32(scope, n, "nodeType").unwrap_or(0);
                if nt == 11 {
                    if let Some(cn) = prop_obj(scope, n, "childNodes") {
                        let flen = prop_u32(scope, cn, "length").unwrap_or(0);
                        for j in 0..flen {
                            if let Some(ch) = idx_obj(scope, cn, j) {
                                let nv = nid_val(scope, ch);
                                added.set_index(scope, ai, nv);
                                ai += 1;
                            }
                        }
                    }
                    call_method(scope, parent, "insertBefore", &[n.into(), ref_v])?;
                } else {
                    let nv = nid_val(scope, n);
                    added.set_index(scope, ai, nv);
                    ai += 1;
                    call_method(scope, parent, "insertBefore", &[n.into(), ref_v, bt.into()])?;
                }
            }
            let cl = v8_str(scope, "childList");
            let pnid = nid_val(scope, parent);
            let _ = call_global(
                scope,
                global,
                "__notifyMutation",
                &[
                    cl.into(),
                    pnid,
                    added.into(),
                    removed.into(),
                    nl,
                    nl,
                    prev_nid,
                    next_nid,
                ],
            );
            return None;
        }
        let _ = call_method(scope, parent, "removeChild", &[this.into()]);
    }
    for n in conv {
        call_method(scope, parent, "insertBefore", &[n.into(), ref_v])?;
    }
});

pub(crate) fn install_element_anim_and_mutators(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    let i0 = v8::Integer::new(scope, 0);
    let i1 = v8::Integer::new(scope, 1);
    let i2 = v8::Integer::new(scope, 2);
    svg_dmth(scope, ep, "animate", 1, cb_el_animate, None);
    svg_dmth(
        scope,
        ep,
        "getAnimations",
        0,
        crate::webidl::core::v8_util::cb_ret_empty_arr,
        None,
    );
    if let Some(rm_fn) = crate::webidl::finalize::finalize_window::make_native_fn_fast(
        scope,
        cb_el_remove,
        super::domcore_elem_fast_api::FAST_CHILD_NODE_REMOVE.as_slice(),
        "remove",
        0,
        None,
    ) {
        let mut d = PropertyDescriptor::new_from_value_writable(rm_fn.into(), true);
        d.set_enumerable(true);
        d.set_configurable(true);
        let mk: Local<Name> = v8_str(scope, "remove").into();
        let _ = ep.define_property(scope, mk, &d);
    }
    svg_dmth(scope, ep, "append", 0, cb_el_append, None);
    svg_dmth(scope, ep, "prepend", 0, cb_el_prepend, None);
    svg_dmth(
        scope,
        ep,
        "replaceChildren",
        0,
        cb_el_replace_children,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "replaceWith",
        0,
        cb_el_before_after_replace,
        Some(i2.into()),
    );
    svg_dmth(
        scope,
        ep,
        "before",
        0,
        cb_el_before_after_replace,
        Some(i0.into()),
    );
    svg_dmth(
        scope,
        ep,
        "after",
        0,
        cb_el_before_after_replace,
        Some(i1.into()),
    );

    // ChildNode mixin on CharacterData.prototype (exact same Function objects)
    if let Some((_, cdp)) = svg_proto(scope, global, "CharacterData") {
        for m in ["before", "after", "replaceWith", "remove"] {
            if let Some(fv) = get_prop(scope, ep, m) {
                let mut d = PropertyDescriptor::new_from_value_writable(fv, true);
                d.set_enumerable(true);
                d.set_configurable(true);
                let mk: Local<Name> = v8_str(scope, m).into();
                let _ = cdp.define_property(scope, mk, &d);
            }
        }
    }
}

#[cfg(test)]
mod dom_hotpath_tests {
    use std::rc::Rc;

    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;

    use crate::layout_host::{
        DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, DomSyncedFontFace,
        LayoutStyleHost, RegisteredPropReply, WritePlacement,
    };

    struct TestLayoutHost(bool);

    impl LayoutStyleHost for TestLayoutHost {
        fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
            (0.0, 0.0)
        }
        fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
            false
        }
        fn has_layout_observers(&self) -> bool {
            false
        }
        fn invalidate_layout(&self, _: bool) {}
        fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
        fn csp_meta(&self, _: Option<&str>) -> bool {
            self.0
        }
        fn set_viewport(&self, _: f32, _: f32) {}
        fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
        fn document_base_url(&self) -> String {
            "https://example.test/".to_string()
        }
        fn document_write(&self, _: Option<&str>) -> Vec<WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
            RegisteredPropReply::Entries(Vec::new())
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
        fn layout_rect(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
            None
        }
        fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
            None
        }
        fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            None
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            Some((1280.0, 720.0))
        }
        fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
            DomFallbackBoxGeom::default()
        }
        fn is_viewport_fixed(&self, _: i32) -> bool {
            false
        }
        fn is_scroll_container(&self, _: i32, _: &str) -> bool {
            false
        }
        fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
            None
        }
        fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
            None
        }
        fn paint_order(&self) -> Vec<i32> {
            Vec::new()
        }
        fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
            None
        }
        fn observer_geom_stamp(&self) -> String {
            "0".to_string()
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn inner_text_style(&self, _: i32) -> Option<DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<DomFontCssRule> {
            Vec::new()
        }
    }

    fn boot_full_dom_vm() -> Vm {
        crate::init_runtime();
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        crate::set_layout_host(&mut vm, Rc::new(TestLayoutHost(false)));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        vm
    }

    #[test]
    fn speedometer_dom_hotpaths_iframe_cleandata_es5_domparser_and_mutations() {
        let mut vm = boot_full_dom_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // Add stylesheet so `has_any_anim_or_transition_source` is true
                    // (matching every Speedometer 3.1 benchmark).
                    const st = document.createElement('style');
                    st.textContent = '.completed { opacity: 0.5; }';
                    document.head.appendChild(st);

                    // Create iframe like Speedometer's benchmark-runner.mjs.
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    const fw = fr.contentWindow;
                    const fd = fr.contentDocument;

                    // 1. TodoMVC-jQuery: innerHTML + cleanData(getElementsByTagName("*"))
                    const ul = fd.createElement('ul');
                    fd.body.appendChild(ul);
                    const tpl = (n) => {
                        let s = '';
                        for (let i = 0; i < n; i++) {
                            s += `<li data-id="${i}" class="item"><div class="view"><input class="toggle" type="checkbox"><label>Task ${i} &amp; ok</label><button class="destroy"></button></div></li>`;
                        }
                        return s;
                    };
                    for (let r = 0; r < 4; r++) {
                        const all = ul.getElementsByTagName('*');
                        let seen = 0;
                        for (let i = 0, el; (el = all[i]) !== undefined; i++) {
                            if (el.nodeType === 1) seen++;
                        }
                        if (r > 0 && seen !== 25) throw new Error('expected 25 elems, got ' + seen);
                        ul.innerHTML = tpl(5);
                    }
                    // Verify child-realm prototype identity via cached per-realm ObjectTemplate.
                    const firstLi = ul.getElementsByTagName('*')[0];
                    const secondLi = ul.getElementsByTagName('li')[1];
                    if (Object.getPrototypeOf(firstLi) !== fw.HTMLLIElement.prototype) {
                        throw new Error('firstLi wrong proto');
                    }
                    if (Object.getPrototypeOf(secondLi) !== fw.HTMLLIElement.prototype) {
                        throw new Error('secondLi wrong proto');
                    }
                    if (!(secondLi instanceof fw.HTMLLIElement) || (secondLi instanceof window.HTMLLIElement)) {
                        throw new Error('cross-realm instanceof mismatch');
                    }
                    fw.HTMLLIElement.prototype._probe = 42;
                    if (secondLi._probe !== 42) throw new Error('proto mutation not visible');
                    const createdLi = fd.createElement('li');
                    if (Object.getPrototypeOf(createdLi) !== fw.HTMLLIElement.prototype) {
                        throw new Error('iframe createElement wrong proto');
                    }

                    // 2. TodoMVC-JavaScript-ES5: DOMParser + replaceChildren(...body.childNodes)
                    const dp = new fw.DOMParser();
                    const htmlDoc = dp.parseFromString(tpl(4), 'text/html');
                    if (Object.getPrototypeOf(htmlDoc) !== HTMLDocument.prototype) {
                        throw new Error('DOMParser HTML proto mismatch');
                    }
                    if (htmlDoc.nodeType !== 9 || htmlDoc.nodeName !== '#document' || htmlDoc.contentType !== 'text/html') {
                        throw new Error('DOMParser HTML metadata mismatch');
                    }
                    if (htmlDoc.location !== null) throw new Error('DOMParser location not null');
                    const locDesc = Object.getOwnPropertyDescriptor(htmlDoc, 'location');
                    if (!locDesc || locDesc.configurable !== false || locDesc.enumerable !== true) {
                        throw new Error('DOMParser location descriptor mismatch');
                    }
                    const xmlDoc = dp.parseFromString('<root><item>x</item></root>', 'application/xml');
                    if (Object.getPrototypeOf(xmlDoc) !== Document.prototype || xmlDoc.contentType !== 'application/xml') {
                        throw new Error('DOMParser XML proto/mime mismatch');
                    }
                    ul.replaceChildren(...htmlDoc.body.childNodes);
                    if (ul.children.length !== 4) throw new Error('replaceChildren count=' + ul.children.length);
                    if (ul.firstElementChild.ownerDocument !== fd) throw new Error('replaceChildren ownerDoc');
                    const htmlDoc2 = dp.parseFromString(tpl(3), 'text/html');
                    ul.replaceChildren(...htmlDoc2.body.childNodes);
                    if (ul.children.length !== 3) throw new Error('replaceChildren2 count=' + ul.children.length);

                    // 3. Perf-Dashboard / WebComponents: textContent clearing elements,
                    //    appendChild(frag) inside iframe, removeChild, insertAdjacentHTML.
                    const box = fd.createElement('div');
                    box.innerHTML = '<span>old1</span><b>old2</b>';
                    fd.body.appendChild(box);
                    box.textContent = 'fresh';
                    if (box.childNodes.length !== 1 || box.textContent !== 'fresh') {
                        throw new Error('textContent replace failed: ' + box.textContent);
                    }
                    box.textContent = '';
                    if (box.childNodes.length !== 0) throw new Error('textContent clear failed');

                    const frag = fd.createDocumentFragment();
                    for (let i = 0; i < 3; i++) {
                        const d = fd.createElement('div');
                        const cb = fd.createElement('input');
                        cb.type = 'checkbox';
                        d.appendChild(cb);
                        frag.appendChild(d);
                    }
                    box.appendChild(frag);
                    if (box.children.length !== 3 || frag.childNodes.length !== 0) {
                        throw new Error('iframe appendChild(frag) failed');
                    }
                    const doomed = box.firstElementChild;
                    box.removeChild(doomed);
                    if (box.children.length !== 2 || doomed.parentNode !== null) {
                        throw new Error('removeChild failed');
                    }
                    box.insertAdjacentHTML('beforeend', '<em>adj</em>');
                    if (box.lastElementChild.tagName !== 'EM') throw new Error('insertAdjacentHTML failed');

                    // Dispose iframe cleanly.
                    fr.remove();
                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
    }

    #[test]
    fn bulk_replace_children_hits_under_focus_ce_and_cross_doc_adoption() {
        let mut vm = boot_full_dom_vm();
        let before_hits = super::BULK_RC_HITS.load(std::sync::atomic::Ordering::Relaxed);
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // Register a custom element so `ce_ever_fast` is permanently true
                    // (simulating TodoMVC-ES5 running after TodoMVC-WebComponents / Lit).
                    let ceConn = 0, ceDisconn = 0;
                    class ProbeEl extends HTMLElement {
                        connectedCallback() { ceConn++; }
                        disconnectedCallback() { ceDisconn++; }
                    }
                    customElements.define('x-probe-rc', ProbeEl);

                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    const fw = fr.contentWindow;
                    const fd = fr.contentDocument;

                    const input = fd.createElement('input');
                    input.className = 'new-todo';
                    const ul = fd.createElement('ul');
                    ul.className = 'todo-list';
                    fd.body.appendChild(input);
                    fd.body.appendChild(ul);

                    const makeHtml = (n) => {
                        let s = '';
                        for (let i = 0; i < n; i++) {
                            s += `<li data-id="${i}"><div class="view"><input class="toggle" type="checkbox"><label>Item ${i}</label><button class="destroy"></button></div></li>`;
                        }
                        return s;
                    };
                    const dp = new fw.DOMParser();

                    // Phase 1 (Adding100Items): external input focused during replaceChildren.
                    input.focus();
                    if (fd.activeElement !== input) throw new Error('expected input focused');
                    const d1 = dp.parseFromString(makeHtml(5), 'text/html');
                    // Pre-wrap one descendant to verify its ownerDocument is also adopted.
                    const preWrappedLabel = d1.body.firstElementChild.querySelector('label');
                    ul.replaceChildren(...d1.body.childNodes);
                    if (fd.activeElement !== input) throw new Error('external focus lost');
                    if (ul.children.length !== 5) throw new Error('phase1 len=' + ul.children.length);
                    if (ul.firstElementChild.ownerDocument !== fd) throw new Error('phase1 li ownerDoc');
                    if (preWrappedLabel.ownerDocument !== fd) throw new Error('phase1 preWrapped ownerDoc');
                    // Detach pre-wrapped label and verify adopted ownerDocument persists.
                    preWrappedLabel.remove();
                    if (preWrappedLabel.ownerDocument !== fd) throw new Error('detached preWrapped ownerDoc');

                    // Phase 2 (CompletingAllItems): element INSIDE ul focused during replaceChildren.
                    const toggle = ul.querySelector('.toggle');
                    toggle.focus();
                    if (fd.activeElement !== toggle) throw new Error('expected toggle focused');
                    const d2 = dp.parseFromString(makeHtml(4), 'text/html');
                    ul.replaceChildren(...d2.body.childNodes);
                    if (fd.activeElement !== fd.body) throw new Error('inside focus not cleared');
                    if (ul.children.length !== 4) throw new Error('phase2 len=' + ul.children.length);

                    // Phase 3 (DeletingAllItems): clearing ul with empty replaceChildren().
                    const destroy = ul.querySelector('.destroy');
                    destroy.focus();
                    ul.replaceChildren();
                    if (fd.activeElement !== fd.body) throw new Error('empty clear focus not cleared');
                    if (ul.children.length !== 0) throw new Error('phase3 len=' + ul.children.length);

                    // Phase 4: direct static NodeList & live HTMLCollection in iframe.
                    const d3 = dp.parseFromString(makeHtml(3), 'text/html');
                    ul.replaceChildren(...d3.body.childNodes);
                    const qsa = ul.querySelectorAll('.toggle');
                    if (!(qsa instanceof fw.NodeList) || qsa.length !== 3 || qsa.item(1) !== qsa[1]) {
                        throw new Error('iframe static NodeList mismatch');
                    }
                    const spread = [...qsa];
                    if (spread.length !== 3 || spread[2] !== qsa[2]) throw new Error('qsa spread mismatch');
                    const emptyQsa = ul.querySelectorAll('.does-not-exist');
                    if (!(emptyQsa instanceof fw.NodeList) || emptyQsa.length !== 0 || emptyQsa.item(0) !== null) {
                        throw new Error('empty static NodeList mismatch');
                    }
                    const byCls = ul.getElementsByClassName('toggle');
                    if (byCls.length !== 3 || byCls[0] !== qsa[0]) throw new Error('live className mismatch');

                    // Phase 5: custom elements still trigger lifecycle callbacks via slow path.
                    const host = document.createElement('div');
                    document.body.appendChild(host);
                    const ce = document.createElement('x-probe-rc');
                    host.replaceChildren(ce);
                    if (ceConn !== 1) throw new Error('ce connectedCallback missed: ' + ceConn);
                    host.replaceChildren();
                    if (ceDisconn !== 1) throw new Error('ce disconnectedCallback missed: ' + ceDisconn);
                    host.remove();
                    fr.remove();
                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
        let after_hits = super::BULK_RC_HITS.load(std::sync::atomic::Ordering::Relaxed);
        // Phases 1, 2, 3, 4 must ALL hit `try_replace_children_bulk` (>= 4 hits).
        assert!(
            after_hits - before_hits >= 4,
            "expected >= 4 bulk replaceChildren hits, got {}",
            after_hits - before_hits
        );
    }

    #[test]
    fn fast_set_attribute_iframe_svg_long_paths_mo_and_realms() {
        let mut vm = boot_full_dom_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // Verify Element.prototype.setAttribute is NOT monkey-patched by CSP wrapper.
                    if (Element.prototype.setAttribute.__ditingCspWrapped) {
                        throw new Error('setAttribute must not carry V8 CSP wrapper');
                    }
                    // Arity & invalid name checks.
                    const probe = document.createElement('div');
                    let threwArity = false;
                    try { probe.setAttribute('x'); } catch (e) { threwArity = e instanceof TypeError; }
                    if (!threwArity) throw new Error('expected TypeError for <2 args');
                    let threwInvalid = false;
                    try { probe.setAttribute('bad name', '1'); } catch (e) {
                        threwInvalid = e.name === 'InvalidCharacterError'
                            || String(e.message).startsWith('InvalidCharacterError:');
                    }
                    if (!threwInvalid) throw new Error('expected InvalidCharacterError');
                    // Non-string value coercion + HTML uppercase ASCII folding vs SVG case preservation.
                    probe.setAttribute('DATA-NUM', 42);
                    if (probe.getAttribute('data-num') !== '42') throw new Error('HTML uppercase attr fold failed');
                    const svgCase = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
                    svgCase.setAttribute('viewBox', '0 0 100 50');
                    if (svgCase.getAttribute('viewBox') !== '0 0 100 50') throw new Error('SVG viewBox case failed');

                    // Same-value setAttribute MUST still emit MutationObserver attributes records.
                    const moDiv = document.createElement('div');
                    moDiv.setAttribute('data-k', 'same');
                    const moRecords = [];
                    const mo = new MutationObserver((recs) => { moRecords.push(...recs); });
                    mo.observe(moDiv, { attributes: true, attributeOldValue: true });
                    moDiv.setAttribute('data-k', 'same');
                    const taken = mo.takeRecords();
                    if (taken.length !== 1 || taken[0].attributeName !== 'data-k' || taken[0].oldValue !== 'same') {
                        throw new Error('MO failed on identical setAttribute: ' + taken.length);
                    }
                    mo.disconnect();

                    // Hot-loop TurboFan FAST_EL_SET_ATTR inside an iframe on SVG elements
                    // (both new attrs and repeated updates, including >2500-byte <path d>).
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    const fw = fr.contentWindow;
                    const fd = fr.contentDocument;
                    const SVG_NS = 'http://www.w3.org/2000/svg';
                    const svg = fd.createElementNS(SVG_NS, 'svg');
                    const path = fd.createElementNS(SVG_NS, 'path');
                    const rect = fd.createElementNS(SVG_NS, 'rect');
                    svg.appendChild(path);
                    svg.appendChild(rect);
                    fd.body.appendChild(svg);

                    const longTail = ' L 10 20'.repeat(350); // > 2800 bytes
                    for (let i = 0; i < 600; i++) {
                        path.setAttribute('d', 'M 0 ' + i + longTail);
                        rect.setAttribute('x', String(i));
                        rect.setAttribute('y', String(i + 1));
                        rect.setAttribute('width', String(10 + (i % 5)));
                        rect.setAttribute('transform', 'translate(' + i + ', 0)');
                    }
                    if (!path.getAttribute('d').startsWith('M 0 599 L 10 20') || path.getAttribute('d').length < 2800) {
                        throw new Error('long SVG d mismatch');
                    }
                    if (rect.getAttribute('x') !== '599' || rect.getAttribute('transform') !== 'translate(599, 0)') {
                        throw new Error('rect attr mismatch');
                    }
                    // Creation realm of newly added attr on iframe element must belong to iframe realm.
                    const attrNode = rect.getAttributeNode('transform');
                    if (!(attrNode instanceof fw.Attr)) {
                        throw new Error('iframe attr creation realm mismatch');
                    }
                    // setAttributeNS + removeAttribute fast paths.
                    rect.setAttributeNS(null, 'fill', 'steelblue');
                    if (rect.getAttribute('fill') !== 'steelblue') throw new Error('setAttributeNS fill mismatch');
                    rect.removeAttribute('fill');
                    if (rect.hasAttribute('fill')) throw new Error('removeAttribute fill failed');

                    // aria-* and style/onclick special paths still work cleanly.
                    probe.setAttribute('aria-label', 'hello');
                    if (probe.getAttribute('aria-label') !== 'hello') throw new Error('aria-label failed');
                    probe.setAttribute('style', 'color: red');
                    if (probe.getAttribute('style') !== 'color: red') throw new Error('style attr failed');

                    fr.remove();
                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
    }

    #[test]
    fn wave15a_css_style_zero_csp_fast_api_and_active_csp_guard() {
        let mut vm = boot_full_dom_vm();
        let hits_before = crate::webidl::cssom::css_decl::props_fast::FAST_HOT_PROP_HITS
            .load(std::sync::atomic::Ordering::Relaxed);
        let res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    // Target 1a: zero CSP -> no CSP wrapper on CSSStyleDeclaration.prototype.
                    if (CSSStyleDeclaration.prototype.setProperty.__ditingCspWrapped) {
                        throw new Error('setProperty should not be wrapped by CSP');
                    }
                    // Register a Custom Element (like TodoMVC-WebComponents) and run inside an iframe.
                    class XProbeStyle extends HTMLElement {}
                    customElements.define('x-probe-style', XProbeStyle);

                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    const fw = fr.contentWindow;
                    const fd = fr.contentDocument;
                    const el = fd.createElement('div');
                    fd.body.appendChild(el);
                    const s = el.style;
                    function hotStyleLoop(decl, n) {
                        for (let i = 0; i < n; i++) {
                            decl.display = (i & 1) ? 'none' : 'block';
                            decl.opacity = (i & 1) ? '0.5' : '1';
                        }
                    }
                    hotStyleLoop(s, 15000);
                    if (s.display !== 'none' || s.opacity !== '0.5') {
                        throw new Error('hot style props mismatch: ' + s.display + '/' + s.opacity);
                    }
                    const attrNode = el.getAttributeNode('style');
                    if (!(attrNode instanceof fw.Attr)) {
                        throw new Error('iframe style Attr creation realm mismatch');
                    }
                    s.setProperty('color', 'red');
                    if (s.color !== 'red') throw new Error('setProperty color mismatch');
                    s.cssText = 'width: 42px; height: 10px;';
                    if (s.width !== '42px' || s.height !== '10px') {
                        throw new Error('cssText mismatch: ' + el.getAttribute('style'));
                    }
                    fr.remove();
                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
        let hits_after = crate::webidl::cssom::css_decl::props_fast::FAST_HOT_PROP_HITS
            .load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            hits_after - hits_before > 1000,
            "expected TurboFan Fast API hits on el.style.<prop> inside iframe with active CE, got {}",
            hits_after - hits_before
        );

        // Target 1b: active CSP `style-src 'none'` blocks `setAttribute('style', ...)`
        // and emits a violation, while CSSOM (`el.style.display`, `setProperty`, `cssText`)
        // bypasses `style-src-attr` (CSP3 §4.2.2) and marks `clonedCssom`.
        crate::set_layout_host(&mut vm, Rc::new(TestLayoutHost(true)));
        vm.eval_string(
            r#"
            globalThis.__blockedStyleCount = 0;
            globalThis._OPS = {
                op_fetch_url: () => Promise.resolve('{}'),
                op_csp_has_policies: () => true,
                op_csp_allows_inline: (kind) => {
                    if (kind === 'style-attr') { globalThis.__blockedStyleCount++; return false; }
                    return true;
                },
                op_csp_check_element: (kind) => {
                    if (kind === 'style-attr') { globalThis.__blockedStyleCount++; return false; }
                    return true;
                },
                op_csp_allows_url: () => true,
                op_csp_drain_violations: () => [],
            };
            "#,
        )
        .unwrap();
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let k = crate::webidl::core::v8_util::istr(scope, b"_OPS");
            if let Some(ops) = g.get(scope, k.into()) {
                crate::webidl::core::v8_util::priv_set(
                    scope,
                    g,
                    crate::webidl::core::v8_util::PRIV_OPS,
                    ops,
                );
            }
            crate::webidl::security::csp_report::ensure_ops_fetch_hooked(scope, g);
        });
        let csp_res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    // Even after install_csp_report runs with real _OPS, CSSStyleDeclaration.prototype
                    // MUST stay unwrapped so TurboFan Fast APIs keep firing!
                    if (CSSStyleDeclaration.prototype.setProperty.__ditingCspWrapped) {
                        throw new Error('setProperty was monkey-patched by install_csp_report');
                    }
                    const d = document.createElement('div');
                    document.body.appendChild(d);
                    d.setAttribute('style', 'color: red');
                    if (globalThis.__blockedStyleCount !== 1 || (d.getAttribute('style') || '') !== '' || d.style.color !== '') {
                        throw new Error('setAttribute(style) was not blocked: count=' + globalThis.__blockedStyleCount + ' val=' + d.getAttribute('style'));
                    }
                    // CSSOM writes must bypass style-src-attr (0 additional blocks) and persist.
                    d.style.display = 'none';
                    d.style.setProperty('color', 'blue');
                    d.style.cssText = 'background: yellow;';
                    if (globalThis.__blockedStyleCount !== 1) {
                        throw new Error('CSSOM write falsely blocked by style-src-attr: ' + globalThis.__blockedStyleCount);
                    }
                    if (d.style.background !== 'yellow') {
                        throw new Error('CSSOM write did not persist: ' + d.getAttribute('style'));
                    }
                    const cl = d.cloneNode(true);
                    document.body.appendChild(cl);
                    if (globalThis.__blockedStyleCount !== 1 || cl.style.background !== 'yellow') {
                        throw new Error('cloned CSSOM node blocked: count=' + globalThis.__blockedStyleCount);
                    }
                    d.remove();
                    cl.remove();
                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(csp_res, "OK");
    }

    #[test]
    fn wave15a_direct_el_append_prepend_shadow_root_and_before_after() {
        let mut vm = boot_full_dom_vm();
        let before_hits = super::DIRECT_APPEND_HITS.load(std::sync::atomic::Ordering::Relaxed);
        let res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    let ceConn = 0;
                    class XItem extends HTMLElement {
                        connectedCallback() { ceConn++; }
                    }
                    customElements.define('x-w15-item', XItem);

                    const tpl = document.createElement('template');
                    tpl.innerHTML = '<header>H</header><x-w15-item></x-w15-item><footer>F</footer>';

                    const host = document.createElement('div');
                    const sr = host.attachShadow({ mode: 'open' });
                    document.body.appendChild(host);

                    // 1. shadowRoot.append(templateClone) -> direct native fragment path (zero Function::Call).
                    sr.append(tpl.content.cloneNode(true));
                    if (sr.children.length !== 3 || ceConn !== 1) {
                        throw new Error('shadowRoot.append(frag) failed: len=' + sr.children.length + ' ce=' + ceConn);
                    }

                    // 2. shadowRoot.append(node) & shadowRoot.prepend(node) & multi-arg append
                    const tail = document.createElement('span');
                    tail.textContent = 'tail';
                    sr.append(tail);
                    const head = document.createElement('b');
                    head.textContent = 'head';
                    sr.prepend(head);
                    const a = document.createElement('i');
                    const b = document.createElement('u');
                    sr.append(a, b);
                    const tags = Array.from(sr.children).map(e => e.tagName).join(',');
                    if (tags !== 'B,HEADER,X-W15-ITEM,FOOTER,SPAN,I,U') {
                        throw new Error('shadowRoot order mismatch: ' + tags);
                    }

                    // 3. Single primitive text append + before/after single-node fast path.
                    const box = document.createElement('div');
                    document.body.appendChild(box);
                    box.append('hello');
                    if (box.textContent !== 'hello') throw new Error('prim append mismatch');
                    const mid = document.createElement('p');
                    box.append(mid);
                    const bef = document.createElement('em');
                    const aft = document.createElement('strong');
                    mid.before(bef);
                    mid.after(aft);
                    const btags = Array.from(box.childNodes).map(n => n.nodeName).join(',');
                    if (btags !== '#text,EM,P,STRONG') {
                        throw new Error('before/after order mismatch: ' + btags);
                    }

                    // 4. Inside iframe (doc_flags == 1): shadowRoot.append(templateClone) + multi-arg append.
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    const fd = fr.contentDocument;
                    const iHost = fd.createElement('div');
                    const iSr = iHost.attachShadow({ mode: 'open' });
                    fd.body.appendChild(iHost);
                    const iTpl = fd.createElement('template');
                    iTpl.innerHTML = '<div>1</div><span>2</span>';
                    iSr.append(iTpl.content.cloneNode(true));
                    const iC = fd.createElement('em');
                    const iD = fd.createElement('b');
                    iSr.append(iC, iD);
                    if (iSr.children.length !== 4) {
                        throw new Error('iframe shadowRoot.append mismatch: ' + iSr.children.length);
                    }

                    // 5. <script> and <head> still execute safely via slow path.
                    const sc = document.createElement('script');
                    sc.append('/* safe */');
                    if (sc.textContent !== '/* safe */') throw new Error('script append failed');

                    fr.remove();
                    box.remove();
                    host.remove();
                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
        let after_hits = super::DIRECT_APPEND_HITS.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            after_hits - before_hits >= 8,
            "expected >= 8 direct append/prepend/before/after hits, got {}",
            after_hits - before_hits
        );
    }

    #[test]
    fn wave15a_iframe_content_doc_win_and_img_src_fast_paths() {
        let mut vm = boot_full_dom_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    // 1. Main-doc iframe + nested iframe contentDocument/contentWindow fast path.
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    for (let i = 0; i < 200; i++) {
                        if (!fr.contentDocument || !fr.contentWindow) {
                            throw new Error('main iframe contentDocument/Window null at ' + i);
                        }
                    }
                    const fd = fr.contentDocument;
                    const inner = fd.createElement('iframe');
                    fd.body.appendChild(inner);
                    if (!inner.contentDocument || !inner.contentWindow) {
                        throw new Error('nested iframe contentDocument/Window null');
                    }

                    // 2. Img.src in main doc & iframe (zero CSP): sets attr cleanly without leaking own props.
                    const img1 = document.createElement('img');
                    document.body.appendChild(img1);
                    img1.src = 'images/logo.png';
                    if (img1.getAttribute('src') !== 'images/logo.png') {
                        throw new Error('main img.src attr mismatch: ' + img1.getAttribute('src'));
                    }
                    if (Object.getOwnPropertyNames(img1).includes('_ditingRtBooted')) {
                        throw new Error('img.src should not stamp own _ditingRtBooted property');
                    }
                    const img2 = fd.createElement('img');
                    fd.body.appendChild(img2);
                    img2.src = 'https://example.test/pic.png';
                    if (img2.getAttribute('src') !== 'https://example.test/pic.png') {
                        throw new Error('iframe img.src attr mismatch');
                    }

                    // 3. Sandboxed iframe returns null contentDocument and XO restricted contentWindow.
                    const sb = document.createElement('iframe');
                    sb.setAttribute('sandbox', '');
                    document.body.appendChild(sb);
                    if (sb.contentDocument !== null) {
                        throw new Error('sandboxed iframe contentDocument must be null');
                    }
                    const sbWin = sb.contentWindow;
                    if (!sbWin) throw new Error('sandboxed iframe contentWindow must be non-null');
                    let threwXo = false;
                    let xoInfo = 'no-throw';
                    try { xoInfo = 'returned:' + typeof sbWin.document; } catch (e) {
                        xoInfo = (e && e.name) + ':' + String(e);
                        threwXo = (e && e.name === 'SecurityError') || String(e).includes('SecurityError');
                    }
                    if (!threwXo) throw new Error('sandboxed contentWindow.document must throw SecurityError (got ' + xoInfo + ')');

                    // 4. Blocked iframe (`_iframeBlocked = true`, e.g. frame-ancestors / XFO):
                    //    contentDocument returns null while contentWindow returns restricted XO face.
                    const blk = document.createElement('iframe');
                    document.body.appendChild(blk);
                    void blk.contentDocument; // ensure pair exists
                    globalThis.__blkFrame = blk;
                    sb.remove();
                    fr.remove();
                    img1.remove();
                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let blk = super::prop_obj(scope, g, "__blkFrame").expect("__blkFrame");
            let tr = v8::Boolean::new(scope, true);
            crate::webidl::html::htmlelem_core::def_own_hidden(
                scope,
                blk,
                "_iframeBlocked",
                tr.into(),
            );
        });
        let blk_res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    const blk = globalThis.__blkFrame;
                    if (blk.contentDocument !== null) {
                        throw new Error('blocked iframe contentDocument must be null');
                    }
                    const bw = blk.contentWindow;
                    if (!bw) throw new Error('blocked iframe contentWindow must be non-null');
                    let threw = false;
                    try { void bw.document; } catch (e) {
                        threw = (e && e.name === 'SecurityError') || String(e).includes('SecurityError');
                    }
                    if (!threw) throw new Error('blocked iframe contentWindow.document must throw SecurityError');
                    blk.remove();
                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(blk_res, "OK");
    }

    #[test]
    fn wave15a_microbenchmarks() {
        let mut vm = boot_full_dom_vm();
        let report = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    class XBench extends HTMLElement {}
                    customElements.define('x-w15-bench', XBench);
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    const fd = fr.contentDocument;
                    const fw = fr.contentWindow;

                    // 1. Iframe el.style.display with active CE
                    const el = fd.createElement('div');
                    fd.body.appendChild(el);
                    const s = el.style;
                    function benchStyle(decl, n) {
                        for (let i = 0; i < n; i++) {
                            decl.display = (i & 1) ? 'none' : 'block';
                        }
                    }
                    benchStyle(s, 5000); // warmup
                    const t1a = performance.now();
                    benchStyle(s, 50000);
                    const t1b = performance.now();

                    // 2. ShadowRoot.append(templateClone) & ShadowRoot.append(node)
                    const host = fd.createElement('div');
                    const sr = host.attachShadow({ mode: 'open' });
                    fd.body.appendChild(host);
                    const tpl = fd.createElement('template');
                    tpl.innerHTML = '<li><span>item</span></li>';
                    function benchSrAppend(n) {
                        for (let i = 0; i < n; i++) {
                            const c = tpl.content.cloneNode(true);
                            sr.append(c);
                        }
                    }
                    benchSrAppend(200); // warmup
                    sr.replaceChildren();
                    const t2a = performance.now();
                    benchSrAppend(2000);
                    const t2b = performance.now();

                    // 3a. iframe.contentDocument
                    function benchCdoc(f, n) {
                        let c = 0;
                        for (let i = 0; i < n; i++) {
                            if (f.contentDocument) c++;
                        }
                        return c;
                    }
                    benchCdoc(fr, 2000);
                    const t3a = performance.now();
                    benchCdoc(fr, 20000);
                    const t3b = performance.now();

                    // 3b. img.src = ... (zero CSP in iframe)
                    const img = fd.createElement('img');
                    fd.body.appendChild(img);
                    function benchImgSrc(im, n) {
                        for (let i = 0; i < n; i++) {
                            im.src = 'data:image/gif;base64,R0lGODlhAQABAAAAACw=';
                        }
                    }
                    benchImgSrc(img, 200);
                    const t3c = performance.now();
                    benchImgSrc(img, 2000);
                    const t3d = performance.now();

                    // 4a. main window performance.now()
                    function benchNow(p, n) {
                        let acc = 0;
                        for (let i = 0; i < n; i++) acc += p.now();
                        return acc;
                    }
                    benchNow(performance, 5000);
                    const t4a = performance.now();
                    benchNow(performance, 100000);
                    const t4b = performance.now();

                    // 4b. iframe performance.now()
                    const ip = fw.performance;
                    benchNow(ip, 5000);
                    const t4c = performance.now();
                    benchNow(ip, 100000);
                    const t4d = performance.now();

                    fr.remove();
                    return [
                        'style_display_50k_ms=' + (t1b - t1a).toFixed(2),
                        'sr_append_frag_2k_ms=' + (t2b - t2a).toFixed(2),
                        'iframe_cdoc_20k_ms=' + (t3b - t3a).toFixed(2),
                        'img_src_2k_ms=' + (t3d - t3c).toFixed(2),
                        'main_perf_now_100k_ms=' + (t4b - t4a).toFixed(2),
                        'iframe_perf_now_100k_ms=' + (t4d - t4c).toFixed(2),
                    ].join(' | ');
                })()
                "#,
            )
            .unwrap();
        eprintln!("[Wave 15A Microbench] {report}");
        assert!(report.contains("style_display_50k_ms="));
    }
}
