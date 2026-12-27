//! Native `Element` animation (`animate`, `getAnimations`) and
//! `ParentNode` / `ChildNode` mutators (`remove`, `append`, `prepend`,
//! `replaceChildren`, `before`, `after`, `replaceWith`).
//!
//! Split partner of `domcore_elem_box_d2.rs`.

use v8::{FunctionCallbackArguments, Local, Name, PropertyDescriptor};

use super::domcore_node::nid_val;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, prop_bool, prop_i32, prop_obj, prop_u32, webidl_cb,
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
    let doc = prop_obj(scope, global, "document")?;
    for i in 0..args.length() {
        let n = args.get(i);
        if let Some(no) = as_obj(n) {
            let raw = crate::webidl::core::dispatch::unwrap_membrane_only(scope, no).unwrap_or(no);
            if crate::dom_wrapper::dom_node_nid(scope, raw).is_some() {
                out.push(raw);
                continue;
            }
        }
        let s = n.to_string(scope)?;
        let tn = call_method(scope, doc, "createTextNode", &[s.into()]).and_then(as_obj)?;
        out.push(tn);
    }
    Some(out)
}

webidl_cb!(pub(crate) fn cb_el_remove(scope, args) {
    let this = args.this();
    if let Some(p) = prop_obj(scope, this, "parentNode") {
        let _ = call_method(scope, p, "removeChild", &[this.into()]);
    }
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

webidl_cb!(pub(crate) fn cb_el_append(scope, global, args) -> Option<()> {
    let conv = convert_nodes(scope, global, &args)?;
    if conv.is_empty() {
        return None;
    }
    let this = args.this();
    if let Some(node) = convert_nodes_into_node(scope, global, conv) {
        let _ = call_method(scope, this, "appendChild", &[node.into()]);
    }
});

webidl_cb!(pub(crate) fn cb_el_prepend(scope, global, args) -> Option<()> {
    let conv = convert_nodes(scope, global, &args)?;
    if conv.is_empty() {
        return None;
    }
    let this = args.this();
    let ref_v = get_prop(scope, this, "firstChild").unwrap_or_else(|| v8::null(scope).into());
    let has_ref = ref_v.boolean_value(scope);
    if let Some(node) = convert_nodes_into_node(scope, global, conv) {
        if has_ref {
            let _ = call_method(scope, this, "insertBefore", &[node.into(), ref_v]);
        } else {
            let _ = call_method(scope, this, "appendChild", &[node.into()]);
        }
    }
});

/// Single-borrow Rust fast path for `Element.prototype.replaceChildren(...nodes)`.
///
/// Bypasses temporary `DocumentFragment` construction and `2N + M` JS
/// `appendChild`/`removeChild` round-trips when no observers, live ranges,
/// node iterators, custom elements, animations, or special elements are active.
/// Returns `false` without mutating on any edge case so the caller runs the
/// exact spec slow path.
fn try_replace_children_bulk(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    conv: &[Local<'_, v8::Object>],
) -> bool {
    use crate::dom_wrapper::{
        DOM_BRAND_CDATA, DOM_BRAND_COMMENT, DOM_BRAND_ELEMENT, DOM_BRAND_TEXT,
        dom_node_nid_and_brand, is_doc_root_nid,
    };
    use crate::webidl::core::v8_util::{owner_doc_get, priv_get, priv_get_arr, priv_get_bool};

    let Some((parent_nid, parent_brand)) = dom_node_nid_and_brand(scope, this) else {
        return false;
    };
    if parent_nid < 0 || (parent_brand & DOM_BRAND_ELEMENT) == 0 {
        return false;
    }
    if prop_bool(scope, global, "__moCount")
        || super::selection_text::has_live_ranges(scope, global)
        || priv_get_arr(scope, global, b"diting#g:activeNodeIters").is_some_and(|a| a.length() > 0)
        || super::domcore_scan::ce_ever_fast(scope, global)
        || priv_get_bool(scope, global, b"diting#g:faceEver")
        || crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global)
    {
        return false;
    }
    let has_fs = crate::dom_wrapper::cached_main_doc_fast(scope).is_some_and(|d| {
        priv_get(scope, d, b"diting#d:fullscreenEl").is_some_and(|v| v.is_object())
    });
    if has_fs
        || priv_get_arr(scope, global, b"diting#g:openCloseables").is_some_and(|a| a.length() > 0)
        || priv_get_arr(scope, global, b"diting#g:modalDialogs").is_some_and(|a| a.length() > 0)
    {
        return false;
    }

    let check_owner_doc = !matches!(
        crate::dom_wrapper::cached_realm_doc_flags(scope),
        Some((0, _))
    );
    let mut dest_doc_cache: Option<Option<Local<v8::Object>>> = None;
    let mut new_ids = Vec::with_capacity(conv.len());
    let mut new_i32s = Vec::with_capacity(conv.len());
    for &obj in conv {
        let Some((cnid, cbrand)) = dom_node_nid_and_brand(scope, obj) else {
            return false;
        };
        if cnid < 0
            || (cbrand & (DOM_BRAND_ELEMENT | DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) == 0
            || (cbrand & DOM_BRAND_CDATA) != 0
            || is_doc_root_nid(scope, cnid)
        {
            return false;
        }
        if check_owner_doc && let Some(od) = owner_doc_get(scope, obj.into()) {
            let dest_doc = *dest_doc_cache.get_or_insert_with(|| {
                crate::webidl::iframe::iframe_scripts::node_owning_doc(scope, global, this)
            });
            if !dest_doc.is_some_and(|dd| od.strict_equals(dd.into())) {
                return false;
            }
        }
        new_ids.push(diting_dom::NodeId::new(cnid as u32));
        new_i32s.push(cnid);
    }

    let Some((old_children, parent_is_connected)) =
        crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            let res =
                dom.replace_children_fast(diting_dom::NodeId::new(parent_nid as u32), &new_ids)?;
            c.bump_mutation_epoch();
            if let Some(host) = h {
                host.invalidate_layout(res.1);
            }
            Some(res)
        })
        .flatten()
    else {
        return false;
    };

    if !old_children.is_empty() {
        let old_nids: Vec<i32> = old_children.into_iter().map(|id| id.raw() as i32).collect();
        crate::dom_wrapper::wrapper_demote_subtrees(scope, &old_nids);
    }
    if !new_i32s.is_empty()
        && (parent_is_connected || crate::dom_wrapper::wrapper_is_in_live_iframe(scope, parent_nid))
    {
        crate::dom_wrapper::wrapper_promote_subtrees(scope, &new_i32s);
    }
    crate::dom_wrapper::drain_pending_gc(scope);
    true
}

webidl_cb!(pub(crate) fn cb_el_replace_children(scope, global, args) -> Option<()> {
    let conv = convert_nodes(scope, global, &args)?;
    let raw_this = args.this();
    let this = crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw_this)
        .unwrap_or(raw_this);
    if try_replace_children_bulk(scope, global, this, &conv) {
        return None;
    }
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
    if !prop_bool(scope, global, "__moCount") {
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
        if prop_bool(scope, global, "__moCount") {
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
    svg_dmth(scope, ep, "remove", 0, cb_el_remove, None);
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
