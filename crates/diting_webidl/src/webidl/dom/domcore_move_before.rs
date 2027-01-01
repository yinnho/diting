//! split: atomic `moveBefore` helpers, fragment/pre-insertion validation,
//! WebIDL `Node` argument checking, `Document.prototype.adoptNode` spec wrapper,
//! and `Element.prototype.webkitMatchesSelector` override.

use crate::webidl::core::v8_util::{
    as_arr, as_obj, priv_set, prop_bool, prop_fn, prop_i32, prop_obj, prop_str_lossy,
    set_prop_bool, webidl_cb,
};
use v8::{FunctionCallbackArguments, Local, Name, PropertyAttribute, ReturnValue};

use super::domcore_node::{
    FOREIGN_DOC_NONE, foreign_doc_state, has_proto_fast, is_native_shadow_root, nid_val, wrap_node,
};
use super::domcore_node_tree::collect_array_like;
use crate::dom_wrapper::{DOM_BRAND_ELEMENT, dom_node_brand, dom_node_nid};
use crate::layout_host::DomScanPayload;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::svg::svg_values::{svg_throw_dom, svg_throw_type};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_doc_adopt_node_v2, cb_el_webkit_matches, cb_move_before_v2,
);

/// Returns `true` if `val` is a real DOM `Node` (same-realm, iframe Document,
/// or cross-realm iframe Node). Rejects plain JS objects like `{ nodeType: 1 }`.
pub(crate) fn is_dom_node(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> bool {
    let Some(obj) = as_obj(val) else {
        return false;
    };
    if dom_node_brand(scope, obj).is_some() {
        return true;
    }
    if crate::webidl::core::value_families::is_instance_of_global(scope, global, val, "Node") {
        return true;
    }
    if get_prop(scope, obj, "_iframeEl").is_some_and(|v| !v.is_undefined())
        && prop_i32(scope, obj, "nodeType") == Some(9)
    {
        return true;
    }
    if let Some(od) = prop_obj(scope, obj, "ownerDocument")
        && let Some(win) = get_prop(scope, od, "_win")
            .or_else(|| get_prop(scope, od, "defaultView"))
            .and_then(as_obj)
        && let Some(node_ctor) = prop_obj(scope, win, "Node")
        && obj.instance_of(scope, node_ctor).unwrap_or(false)
    {
        return true;
    }
    false
}

/// Validates a required `Node` argument at `idx` (0-based), throwing WebIDL
/// `TypeError` on missing argument or non-`Node` value.
pub(crate) fn req_dom_node_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'s>,
    idx: i32,
    iface: &str,
    mth: &str,
) -> Option<Local<'s, v8::Object>> {
    let min_args = idx + 1;
    if args.length() < min_args {
        svg_throw_type(
            scope,
            &format!(
                "Failed to execute '{mth}' on '{iface}': {min_args} argument{} required, but only {} present.",
                if min_args == 1 { "" } else { "s" },
                args.length()
            ),
        );
        return None;
    }
    let val = args.get(idx);
    if !is_dom_node(scope, global, val) {
        svg_throw_type(
            scope,
            &format!(
                "Failed to execute '{mth}' on '{iface}': parameter {} is not of type 'Node'.",
                idx + 1
            ),
        );
        return None;
    }
    as_obj(val)
}

/// Fast variant of [`req_dom_node_arg`]: checks the native `InternalField(1)`
/// DOM brand first (~2ns, zero prototype walk or `global.get("Node")`), falling
/// back to `Element.prototype` and full cross-realm `is_dom_node`.
pub(crate) fn req_dom_node_arg_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'s>,
    ep: Option<Local<'_, v8::Value>>,
    mth: &str,
) -> Option<(Local<'s, v8::Object>, bool)> {
    if args.length() >= 1
        && let Some(obj) = as_obj(args.get(0))
    {
        if let Some(brand) = dom_node_brand(scope, obj) {
            return Some((obj, (brand & DOM_BRAND_ELEMENT) != 0));
        }
        if ep.is_some_and(|p| has_proto_fast(scope, obj, p)) {
            return Some((obj, true));
        }
    }
    req_dom_node_arg(scope, global, args, 0, "Node", mth).map(|c| (c, false))
}

/// Validates a nullable `Node?` argument at `idx` (0-based): `null`/`undefined`
/// yields `Ok(None)`; a valid `Node` yields `Ok(Some(obj))`; anything else
/// throws WebIDL `TypeError` and yields `Err(())`.
pub(crate) fn opt_dom_node_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'s>,
    idx: i32,
    iface: &str,
    mth: &str,
    required: bool,
) -> Result<Option<Local<'s, v8::Object>>, ()> {
    if required && args.length() < idx + 1 {
        let min_args = idx + 1;
        svg_throw_type(
            scope,
            &format!(
                "Failed to execute '{mth}' on '{iface}': {min_args} argument{} required, but only {} present.",
                if min_args == 1 { "" } else { "s" },
                args.length()
            ),
        );
        return Err(());
    }
    let val = args.get(idx);
    if val.is_null_or_undefined() {
        return Ok(None);
    }
    if !is_dom_node(scope, global, val) {
        svg_throw_type(
            scope,
            &format!(
                "Failed to execute '{mth}' on '{iface}': parameter {} is not of type 'Node'.",
                idx + 1
            ),
        );
        return Err(());
    }
    Ok(as_obj(val))
}

/// Validates `(newChild, oldChild)` for `Node.prototype.replaceChild` (min 2 args).
pub(crate) fn req_replace_child_args<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "Node",
        "replaceChild",
    ) {
        return None;
    }
    let new_c = req_dom_node_arg(scope, global, args, 0, "Node", "replaceChild")?;
    let old_c = req_dom_node_arg(scope, global, args, 1, "Node", "replaceChild")?;
    Some((new_c, old_c))
}

/// Validates `(newNode, referenceNode)` for `Node.prototype.insertBefore` (min 2 args).
pub(crate) fn req_insert_before_args<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<(Local<'s, v8::Object>, Option<Local<'s, v8::Object>>)> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "Node",
        "insertBefore",
    ) {
        return None;
    }
    let n_o = req_dom_node_arg(scope, global, args, 0, "Node", "insertBefore")?;
    let ref_opt = opt_dom_node_arg(scope, global, args, 1, "Node", "insertBefore", true).ok()?;
    Some((n_o, ref_opt))
}

/// Fast Rust `DomTree` probe for DOM §4.2.4 pre-insertion validation: returns
/// `Some((is_host_including_inclusive_ancestor, node_type))` when both nodes
/// have valid `DomTree` `_nid`s.
#[inline]
pub(crate) fn probe_pre_insert_nids(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> Option<(bool, u8)> {
    if parent.strict_equals(node.into()) {
        return Some((true, 0));
    }
    let p = dom_node_nid(scope, parent).filter(|&i| i >= 0)?;
    let n = dom_node_nid(scope, node).filter(|&i| i >= 0)?;
    if let Some(res) =
        crate::dom_direct::with_dom_tree_ref(scope, |h| h.probe_pre_insert(p, n)).flatten()
    {
        return Some(res);
    }
    crate::webidl::html::reflect::probe_dom_pre_insert(scope, p as u32, n as u32)
}

/// Returns `true` if `node` is a host-including inclusive ancestor of `parent`
/// (DOM §4.2.2: follows both `parentNode` and `ShadowRoot.host`).
pub(crate) fn is_host_including_inclusive_ancestor(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    let node_v: Local<v8::Value> = node.into();
    if parent.strict_equals(node_v) {
        return true;
    }
    let nnid = nid_val(scope, node);
    if let Some(n_i) = nnid.int32_value(scope).filter(|&i| i >= 0)
        && let Some(p_i) = dom_node_nid(scope, parent).filter(|&i| i >= 0)
    {
        if p_i == n_i {
            return true;
        }
        if let Some((is_anc, _)) =
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.probe_pre_insert(p_i, n_i))
                .flatten()
                .or_else(|| {
                    crate::webidl::html::reflect::probe_dom_pre_insert(
                        scope, p_i as u32, n_i as u32,
                    )
                })
        {
            return is_anc;
        }
    }
    let mut cur = Some(parent);
    for _ in 0..4096 {
        let Some(c) = cur else {
            break;
        };
        if c.strict_equals(node_v) {
            return true;
        }
        if nnid.is_int32() {
            let cnid = nid_val(scope, c);
            if cnid.is_int32() && cnid.strict_equals(nnid) {
                return true;
            }
        }
        let next = get_prop(scope, c, "parentNode")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, c, "host").filter(|v| v.is_object() && !v.is_null()))
            .and_then(as_obj);
        cur = next.filter(|n| !n.strict_equals(c.into()));
    }
    false
}

pub(crate) fn notify_frag_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    frag_opt: Option<Local<'_, v8::Object>>,
    kids: &[Local<'_, v8::Object>],
) {
    if kids.is_empty()
        || !super::domcore_scan::frag_fast::mo_may_watch_child_list_pair(
            scope, global, parent, frag_opt,
        )
    {
        return;
    }
    let added = v8::Array::new(scope, kids.len() as i32);
    for (i, k) in kids.iter().enumerate() {
        let kn = nid_val(scope, *k);
        added.set_index(scope, i as u32, kn);
    }
    let empty = v8::Array::new(scope, 0);
    let nl: Local<v8::Value> = v8::null(scope).into();
    let cl = v8_str(scope, "childList");
    if let Some(frag) = frag_opt {
        let fnid = nid_val(scope, frag);
        let _ = call_global(
            scope,
            global,
            "__notifyMutation",
            &[cl.into(), fnid, empty.into(), added.into(), nl, nl, nl, nl],
        );
    }
    let prev_nid = prop_obj(scope, kids[0], "previousSibling")
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let next_nid = prop_obj(scope, kids[kids.len() - 1], "nextSibling")
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let pnid = nid_val(scope, parent);
    let _ = call_global(
        scope,
        global,
        "__notifyMutation",
        &[
            cl.into(),
            pnid,
            added.into(),
            empty.into(),
            nl,
            nl,
            prev_nid,
            next_nid,
        ],
    );
}

/// Validates inserting a `DocumentFragment`'s children into a `Document` per
/// WHATWG DOM §4.2.4 step 6 (both pre-insert and replace).
pub(crate) fn validate_fragment_for_doc(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    kids: &[Local<'_, v8::Object>],
    child_opt: Option<Local<'_, v8::Object>>,
    is_replace: bool,
    mth: &str,
) -> bool {
    if prop_i32(scope, parent, "nodeType") != Some(9) {
        return true;
    }
    let mut frag_elems = 0usize;
    let mut frag_dts = 0usize;
    let mut saw_elem = false;
    for &k in kids {
        let kt = prop_i32(scope, k, "nodeType").unwrap_or(0);
        if matches!(kt, 3 | 4) {
            svg_throw_dom(
                scope,
                &format!(
                    "Failed to execute '{mth}' on 'Node': Nodes of type '#text' may not be inserted inside nodes of type '#document'."
                ),
                "HierarchyRequestError",
            );
            return false;
        }
        if kt == 1 {
            frag_elems += 1;
            saw_elem = true;
        } else if kt == 10 {
            frag_dts += 1;
            if saw_elem {
                svg_throw_dom(
                    scope,
                    &format!(
                        "Failed to execute '{mth}' on 'Node': A DocumentType cannot follow an Element."
                    ),
                    "HierarchyRequestError",
                );
                return false;
            }
        }
    }
    if frag_elems > 1 || frag_dts > 1 {
        svg_throw_dom(
            scope,
            &format!(
                "Failed to execute '{mth}' on 'Node': Only one element or doctype on document allowed."
            ),
            "HierarchyRequestError",
        );
        return false;
    }
    if mth != "replaceChildren" && (frag_elems == 1 || frag_dts == 1) {
        let doc_kids = prop_obj(scope, parent, "childNodes")
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        let ref_pos =
            child_opt.and_then(|ch| doc_kids.iter().position(|k| k.strict_equals(ch.into())));
        for (idx, dk) in doc_kids.iter().enumerate() {
            if is_replace && ref_pos == Some(idx) {
                continue;
            }
            let dkt = prop_i32(scope, *dk, "nodeType").unwrap_or(0);
            if frag_elems == 1 {
                if dkt == 1 {
                    svg_throw_dom(
                        scope,
                        &format!(
                            "Failed to execute '{mth}' on 'Node': Only one element on document allowed."
                        ),
                        "HierarchyRequestError",
                    );
                    return false;
                }
                if dkt == 10
                    && let Some(rp) = ref_pos
                    && ((!is_replace && idx >= rp) || (is_replace && idx > rp))
                {
                    svg_throw_dom(
                        scope,
                        &format!(
                            "Failed to execute '{mth}' on 'Node': A DocumentType cannot follow an Element."
                        ),
                        "HierarchyRequestError",
                    );
                    return false;
                }
            }
            if frag_dts == 1 {
                if dkt == 10 {
                    svg_throw_dom(
                        scope,
                        &format!(
                            "Failed to execute '{mth}' on 'Node': Only one doctype on document allowed."
                        ),
                        "HierarchyRequestError",
                    );
                    return false;
                }
                if dkt == 1 && ref_pos.is_none_or(|rp| idx < rp) {
                    svg_throw_dom(
                        scope,
                        &format!(
                            "Failed to execute '{mth}' on 'Node': A DocumentType cannot follow an Element."
                        ),
                        "HierarchyRequestError",
                    );
                    return false;
                }
            }
        }
    }
    true
}

pub(crate) fn pre_remove_for_move_or_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    c: Local<'_, v8::Object>,
    cnid: Local<'_, v8::Value>,
    ref_o: Option<Local<'_, v8::Object>>,
) {
    if !super::selection_text::has_live_ranges(scope, global) {
        return;
    }
    let old_p_opt = if let Some(cnid_i) = cnid.is_int32().then(|| cnid.int32_value(scope)).flatten()
    {
        crate::dom_direct::with_dom_tree_ref(scope, |h| h.parent_node(cnid_i))
            .filter(|&pid| pid >= 0)
            .and_then(|pid| {
                let pv = v8::Integer::new(scope, pid);
                as_obj(wrap_node(scope, global, pv.into()))
            })
    } else {
        prop_obj(scope, c, "parentNode")
    };
    let this_has_ranges = ref_o.is_some()
        && super::domcore_node::nid_i32(scope, this)
            .is_some_and(|pid| super::selection_text::has_live_ranges_for_nid(scope, global, pid));
    if old_p_opt.is_none() && !this_has_ranges {
        return;
    }
    let mut ins_idx = if this_has_ranges {
        ref_o.map_or(0, |ro| super::range::rng_node_index(scope, global, ro))
    } else {
        0
    };
    if let Some(old_p) = old_p_opt {
        let old_idx = super::range::rng_node_index(scope, global, c);
        super::selection_text::adjust_ranges_for_pre_remove(scope, global, old_p, c, Some(old_idx));
        if this_has_ranges && old_p.strict_equals(this.into()) && old_idx < ins_idx {
            ins_idx -= 1;
        }
    }
    if this_has_ranges {
        super::selection_text::adjust_ranges_for_insert(scope, global, this, ins_idx, 1);
    }
}

fn invoke_custom_element_move_reactions(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
) {
    if !super::custom_elements::ce_registry_store::ce_store_has_any_defs(scope) {
        return;
    }
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(el) = stack.pop() {
        visited += 1;
        if visited > 16_384 {
            break;
        }
        if prop_i32(scope, el, "nodeType") == Some(1) {
            let is_custom = get_prop(scope, el, "localName")
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope).contains('-'))
                || get_prop(scope, el, "connectedMoveCallback").is_some_and(|v| v.is_function());
            if is_custom {
                if let Some(f) = prop_fn(scope, el, "connectedMoveCallback") {
                    v8::tc_scope!(let tc, scope);
                    let _ = f.call(tc, el.into(), &[]);
                } else {
                    if let Some(f) = prop_fn(scope, el, "disconnectedCallback") {
                        v8::tc_scope!(let tc, scope);
                        let _ = f.call(tc, el.into(), &[]);
                    }
                    if let Some(f) = prop_fn(scope, el, "connectedCallback") {
                        v8::tc_scope!(let tc, scope);
                        let _ = f.call(tc, el.into(), &[]);
                    }
                }
            }
        }
        if let Some(ch) = prop_obj(scope, el, "childNodes") {
            let kids = collect_array_like(scope, ch);
            for k in kids.into_iter().rev() {
                stack.push(k);
            }
        }
        if let Some(sr) = get_prop(scope, el, "_shadowRoot")
            .or_else(|| get_prop(scope, el, "shadowRoot"))
            .and_then(as_obj)
        {
            stack.push(sr);
        }
    }
}

fn collect_subtree_nonces<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'s, v8::Object>,
) -> Vec<(Local<'s, v8::Object>, String)> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    let nk = v8_str(scope, "nonce");
    let mut visited = 0usize;
    while let Some(el) = stack.pop() {
        visited += 1;
        if visited > 4096 {
            break;
        }
        if prop_i32(scope, el, "nodeType") == Some(1)
            && let Some(val) = call_method(scope, el, "getAttribute", &[nk.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
            && !val.is_empty()
        {
            out.push((el, val));
        }
        if let Some(ch) = prop_obj(scope, el, "childNodes") {
            for k in collect_array_like(scope, ch) {
                stack.push(k);
            }
        }
    }
    out
}

fn collect_selected_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'s, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(el) = stack.pop() {
        visited += 1;
        if visited > 4096 {
            break;
        }
        if prop_i32(scope, el, "nodeType") == Some(1) {
            let tag = prop_str_lossy(scope, el, "tagName").unwrap_or_default();
            if tag.eq_ignore_ascii_case("OPTION") && prop_bool(scope, el, "selected") {
                out.push(el);
            }
        }
        if let Some(ch) = prop_obj(scope, el, "childNodes") {
            for k in collect_array_like(scope, ch) {
                stack.push(k);
            }
        }
    }
    out
}

fn queue_slotchange_if_fallback_slot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_el: Local<'_, v8::Object>,
) {
    if prop_i32(scope, slot_el, "nodeType") != Some(1) {
        return;
    }
    let tag = prop_str_lossy(scope, slot_el, "tagName").unwrap_or_default();
    if !tag.eq_ignore_ascii_case("SLOT") {
        return;
    }
    let assigned_len = call_method(scope, slot_el, "assignedNodes", &[])
        .and_then(as_obj)
        .and_then(|a| get_prop(scope, a, "length"))
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if assigned_len > 0 {
        return;
    }
    let Some(cb) = v8::Function::builder(
        |sc: &mut v8::PinScope<'_, '_>,
         args: FunctionCallbackArguments<'_>,
         rv: ReturnValue<'_>| {
            diting_runtime::op_reg::guard_v8_fn(sc, args, rv, |sc, args, _rv| {
                let g = sc.get_current_context().global(sc);
                let Some(sl) = as_obj(args.data()) else {
                    return;
                };
                if let Some(ev_ctor) = prop_fn(sc, g, "Event") {
                    let nm = v8_str(sc, "slotchange");
                    let init = v8::Object::new(sc);
                    set_prop_bool(sc, init, "bubbles", true);
                    if let Some(ev) = ev_ctor.new_instance(sc, &[nm.into(), init.into()]) {
                        let _ = call_method(sc, sl, "dispatchEvent", &[ev.into()]);
                    }
                }
            });
        },
    )
    .data(slot_el.into())
    .build(scope) else {
        return;
    };
    let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
}

fn schedule_move_before_focus_fixup(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    focused: Local<'_, v8::Object>,
) {
    let Some(cb) = v8::Function::builder(
        |sc: &mut v8::PinScope<'_, '_>,
         args: FunctionCallbackArguments<'_>,
         rv: ReturnValue<'_>| {
            diting_runtime::op_reg::guard_v8_fn(sc, args, rv, |sc, args, _rv| {
                let g = sc.get_current_context().global(sc);
                let Some(f_el) = as_obj(args.data()) else {
                    return;
                };
                if !crate::webidl::core::v8_util::priv_get(sc, g, b"diting#g:focused")
                    .is_some_and(|v| v.strict_equals(f_el.into()))
                {
                    return;
                }
                let mut unfocusable = !prop_bool(sc, f_el, "isConnected");
                if !unfocusable {
                    let inert_k = v8_str(sc, "inert");
                    let hidden_k = v8_str(sc, "hidden");
                    let mut cur: Option<Local<v8::Object>> = Some(f_el);
                    for _ in 0..256 {
                        let Some(c) = cur else {
                            break;
                        };
                        if prop_i32(sc, c, "nodeType") == Some(1) {
                            let has_inert = call_method(sc, c, "hasAttribute", &[inert_k.into()])
                                .is_some_and(|v| v.boolean_value(sc));
                            let has_hidden = call_method(sc, c, "hasAttribute", &[hidden_k.into()])
                                .is_some_and(|v| v.boolean_value(sc));
                            if has_inert || has_hidden {
                                unfocusable = true;
                                break;
                            }
                            if let Some(cs) =
                                call_global(sc, g, "getComputedStyle", &[c.into()]).and_then(as_obj)
                            {
                                let disp = prop_str_lossy(sc, cs, "display").unwrap_or_default();
                                let vis = prop_str_lossy(sc, cs, "visibility").unwrap_or_default();
                                if disp == "none" || vis == "hidden" {
                                    unfocusable = true;
                                    break;
                                }
                            }
                        }
                        let next = get_prop(sc, c, "parentNode")
                            .filter(|v| v.is_object() && !v.is_null())
                            .or_else(|| {
                                get_prop(sc, c, "host").filter(|v| v.is_object() && !v.is_null())
                            })
                            .and_then(as_obj);
                        cur = next;
                    }
                }
                if unfocusable {
                    let _ = call_global(sc, g, "_fireBlurFamily", &[f_el.into()]);
                }
            });
        },
    )
    .data(focused.into())
    .build(scope) else {
        return;
    };
    let _ = call_global(scope, global, "requestAnimationFrame", &[cb.into()]);
}

pub(crate) fn perform_atomic_move_before<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    node: Local<'s, v8::Object>,
    mut ref_opt: Option<Local<'s, v8::Object>>,
) -> bool {
    if ref_opt.is_some_and(|r| r.strict_equals(node.into())) {
        ref_opt = prop_obj(scope, node, "nextSibling");
    }
    let was_connected = prop_bool(scope, node, "isConnected");
    let old_parent = prop_obj(scope, node, "parentNode");
    let saved_nonces = collect_subtree_nonces(scope, node);
    let saved_selected_opts = collect_selected_options(scope, node);
    let moved_focused =
        crate::webidl::core::v8_util::priv_get_obj(scope, global, b"diting#g:focused")
            .filter(|f| super::range_ops::is_shadow_including_descendant(scope, *f, node));
    let nl: Local<v8::Value> = v8::null(scope).into();
    let old_prev = prop_obj(scope, node, "previousSibling")
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let old_next = prop_obj(scope, node, "nextSibling")
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    super::treewalker_api::pre_remove_node_iterators(scope, global, node);
    let nnid = nid_val(scope, node);
    let tr_v = v8::Boolean::new(scope, true);
    let fl_v = v8::Boolean::new(scope, false);
    priv_set(scope, global, b"diting#g:inMoveBefore", tr_v.into());
    pre_remove_for_move_or_insert(scope, global, parent, node, nnid, ref_opt);
    priv_set(scope, global, b"diting#g:inMoveBefore", fl_v.into());
    let hint = nnid.int32_value(scope).map(|id| (id, node));
    let scan_v = if let Some(ref_o) = ref_opt {
        let rnid = nid_val(scope, ref_o);
        super::dom_tokens_life::run_scan_op(scope, global, 1, nnid, rnid, true, hint)
    } else {
        let pnid = nid_val(scope, parent);
        super::dom_tokens_life::run_scan_op(scope, global, 0, pnid, nnid, true, hint)
    };
    let Some(sv) = scan_v else {
        return false;
    };
    if !saved_nonces.is_empty() {
        let nk = v8_str(scope, "nonce");
        for (el, val) in saved_nonces {
            let cur = call_method(scope, el, "getAttribute", &[nk.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if cur != val {
                let vv = v8_str(scope, &val);
                let _ = call_method(scope, el, "setAttribute", &[nk.into(), vv.into()]);
            }
        }
    }
    if !saved_selected_opts.is_empty() {
        let tr = v8::Boolean::new(scope, true);
        for opt in saved_selected_opts {
            set_prop(scope, opt, "_selected", tr.into());
            if let Some(onid) = crate::dom_wrapper::dom_node_nid(scope, opt) {
                crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                    d.set_live_checked(onid, true)
                });
            }
        }
    }
    if let Some(sc) = as_obj(sv)
        && let Some(nd) = get_prop(scope, sc, "nd")
    {
        let _ = call_global(scope, global, "_namedDelta", &[nd]);
    }
    if super::domcore_scan::frag_fast::mo_may_watch_child_list_pair(
        scope, global, parent, old_parent,
    ) {
        let cl = v8_str(scope, "childList");
        let empty = v8::Array::new(scope, 0);
        let one = v8::Array::new(scope, 1);
        one.set_index(scope, 0, nnid);
        if let Some(op) = old_parent {
            let opn = nid_val(scope, op);
            let _ = call_global(
                scope,
                global,
                "__notifyMutation",
                &[
                    cl.into(),
                    opn,
                    empty.into(),
                    one.into(),
                    nl,
                    nl,
                    old_prev,
                    old_next,
                ],
            );
        }
        let new_prev = prop_obj(scope, node, "previousSibling")
            .map(|o| nid_val(scope, o))
            .unwrap_or(nl);
        let new_next = prop_obj(scope, node, "nextSibling")
            .map(|o| nid_val(scope, o))
            .unwrap_or(nl);
        let pnid = nid_val(scope, parent);
        let _ = call_global(
            scope,
            global,
            "__notifyMutation",
            &[
                cl.into(),
                pnid,
                one.into(),
                empty.into(),
                nl,
                nl,
                new_prev,
                new_next,
            ],
        );
    }
    crate::webidl::window::face::sync_face_after_dom_mutation(scope, global, node.into());
    if let Some(op) = old_parent
        && !op.strict_equals(parent.into())
    {
        queue_slotchange_if_fallback_slot(scope, global, op);
        queue_slotchange_if_fallback_slot(scope, global, parent);
    }
    if let Some(f_el) = moved_focused {
        schedule_move_before_focus_fixup(scope, global, f_el);
    }
    if was_connected && prop_bool(scope, node, "isConnected") {
        invoke_custom_element_move_reactions(scope, global, node);
    }
    crate::webidl::html::html_selectedcontent::on_move_before_selectedcontent(
        scope, global, old_parent, parent, node,
    );
    true
}

webidl_cb!(
    /// Spec-compliant `Document.prototype.adoptNode(node)` enforcing WebIDL `Node`
    /// checking, `NotSupportedError` for `Document`, `HierarchyRequestError` for
    /// `ShadowRoot`, and proper `Attr` detachment from `ownerElement`.
    fn cb_doc_adopt_node_v2(scope, args, mut rv) {
        if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Document", "adoptNode") {
            return;
        }
        let this = args.this();
        let global = scope.get_current_context().global(scope);
        if prop_i32(scope, this, "nodeType") != Some(9) {
            svg_throw_type(scope, "Illegal invocation");
            return;
        }
        let Some(node) = req_dom_node_arg(scope, global, &args, 0, "Document", "adoptNode") else {
            return;
        };
        let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);
        if nt == 9 {
            svg_throw_dom(
                scope,
                "Failed to execute 'adoptNode' on 'Document': The node provided is of type 'DOCUMENT_NODE', which may not be adopted.",
                "NotSupportedError",
            );
            return;
        }
        if nt == 11 && is_native_shadow_root(scope, global, node.into()) {
            svg_throw_dom(
                scope,
                "Failed to execute 'adoptNode' on 'Document': The node provided is a shadow root, which may not be adopted.",
                "HierarchyRequestError",
            );
            return;
        }
        if nt == 2 {
            // Attr node: preserve value, detach from ownerElement if attached, update ownerDocument.
            let val_snap = get_prop(scope, node, "value").filter(|v| v.is_string());
            if let Some(owner_el) = prop_obj(scope, node, "ownerElement") {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, owner_el, "removeAttributeNode", &[node.into()]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            if let Some(slot_o) =
                Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, node))
            {
                let nl: Local<v8::Value> = v8::null(scope).into();
                set_prop(scope, slot_o, "ownerElement", nl);
            }
            if let Some(vs) = val_snap {
                set_prop(scope, node, "_v", vs);
            }
            crate::webidl::core::v8_util::owner_doc_set(scope, global, node.into(), this.into());
            rv.set(node.into());
            return;
        }
        let old_doc_opt =
            get_prop(scope, node, "ownerDocument").filter(|v| v.is_object() && !v.is_null());
        let doc_changed = old_doc_opt.is_none_or(|od| !od.strict_equals(this.into()));
        let same_template_family = old_doc_opt.and_then(as_obj).is_some_and(|od| {
            let r1 = get_prop(scope, od, "_templateParentDoc")
                .filter(|v| v.is_object() && !v.is_null())
                .unwrap_or_else(|| od.into());
            let r2 = get_prop(scope, this, "_templateParentDoc")
                .filter(|v| v.is_object() && !v.is_null())
                .unwrap_or_else(|| this.into());
            r1.strict_equals(r2)
        });
        let out = crate::webidl::window::face::adopt_node_impl(scope, global, this, node.into());
        // HTML §4.12.3 template adopting steps & CSSOM constructable stylesheet
        // adoption steps: adopt every `<template>`'s content into the target
        // document's template owner doc, adopt shadow roots with their host,
        // and clear `adoptedStyleSheets` only when moving across unrelated
        // documents (NOT between a document and its inert template owner doc).
        let tpl_doc = crate::webidl::html::htmlelem_sub::appropriate_template_owner_doc(scope, global, this);
        let mut stack = vec![node];
        let mut visited = 0usize;
        while let Some(cur) = stack.pop() {
            visited += 1;
            if visited > 16_384 || ((visited & 0x3ff) == 0 && scope.is_execution_terminating()) {
                break;
            }
            if doc_changed
                && let Some(sr) = get_prop(scope, cur, "_shadowRoot")
                    .filter(|v| v.is_object() && !v.is_null())
                    .and_then(as_obj)
                {
                    let _ = crate::webidl::window::face::adopt_node_impl(scope, global, this, sr.into());
                    if !same_template_family {
                        let empty = v8::Array::new(scope, 0);
                        let _ = call_global(scope, global, "__adoptedSet", &[sr.into(), empty.into()]);
                    }
                    stack.push(sr);
                }
            let is_html_tpl = prop_i32(scope, cur, "nodeType") == Some(1)
                && prop_str_lossy(scope, cur, "localName").as_deref() == Some("template")
                && prop_str_lossy(scope, cur, "namespaceURI").as_deref()
                    == Some("http://www.w3.org/1999/xhtml");
            if is_html_tpl
                && let Some(content) = get_prop(scope, cur, "content")
                    .filter(|v| v.is_object() && !v.is_null())
                    .and_then(as_obj)
                {
                    let _ = crate::webidl::window::face::adopt_node_impl(scope, global, tpl_doc, content.into());
                    stack.push(content);
                }
            if let Some(cn) = prop_obj(scope, cur, "childNodes") {
                for ch in collect_array_like(scope, cn) {
                    stack.push(ch);
                }
            }
        }
        rv.set(out);
    }
);

fn throw_dom_in_receiver_realm(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    recv: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) {
    let doc = if prop_i32(scope, recv, "nodeType") == Some(9) {
        Some(recv)
    } else {
        prop_obj(scope, recv, "ownerDocument")
    };
    let realm_win = doc.and_then(|d| {
        prop_obj(scope, d, "_iframeEl")
            .and_then(|el| get_prop(scope, el, "_iframeWin"))
            .or_else(|| get_prop(scope, d, "_win"))
            .or_else(|| get_prop(scope, d, "defaultView"))
            .and_then(as_obj)
            .filter(|w| !w.strict_equals(global.into()))
    });
    if let Some(win) = realm_win
        && let Some(de_ctor) = prop_fn(scope, win, "DOMException")
    {
        let m = v8_str(scope, msg);
        let n = v8_str(scope, name);
        if let Some(ex) = de_ctor.new_instance(scope, &[m.into(), n.into()]) {
            scope.throw_exception(ex.into());
            return;
        }
    }
    svg_throw_dom(scope, msg, name);
}

fn composed_root_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    start: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    let mut cur = start;
    for _ in 0..4096 {
        if let Some(p) = prop_obj(scope, cur, "parentNode")
            && !p.strict_equals(cur.into())
        {
            cur = p;
            continue;
        }
        if prop_i32(scope, cur, "nodeType") == Some(11)
            && let Some(h) = prop_obj(scope, cur, "host")
            && !h.strict_equals(cur.into())
        {
            cur = h;
            continue;
        }
        if prop_bool(scope, cur, "_isIframeDocRoot")
            && let Some(od) = get_prop(scope, cur, "_ownerDoc")
                .or_else(|| get_prop(scope, cur, "ownerDocument"))
                .and_then(as_obj)
        {
            return od;
        }
        break;
    }
    cur
}

webidl_cb!(fn cb_move_before_v2(scope, global, args) -> Option<()> {
    let this = args.this();
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let host = match kind {
        1 => "Document",
        2 => "DocumentFragment",
        _ => "Element",
    };
    let expected_nt = match kind {
        1 => 9,
        2 => 11,
        _ => 1,
    };
    let this_nt = prop_i32(scope, this, "nodeType").unwrap_or(0);
    if this_nt != expected_nt {
        svg_throw_type(scope, "Illegal invocation");
        return None;
    }
    let node = req_dom_node_arg(scope, global, &args, 0, host, "moveBefore")?;
    let Ok(ref_opt) = opt_dom_node_arg(scope, global, &args, 1, host, "moveBefore", true) else {
        return None;
    };
    let ctx = format!("Failed to execute 'moveBefore' on '{host}'");
    let invalid_msg = format!(
        "{ctx}: State-preserving atomic move cannot be performed on nodes participating in an invalid hierarchy."
    );
    let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);
    // WHATWG DOM §4.2.4 ensure pre-move validity:
    // 1. node must be Element (1) or CharacterData (3, 4, 7, 8).
    if !matches!(nt, 1 | 3 | 4 | 7 | 8) {
        throw_dom_in_receiver_realm(scope, global, this, &invalid_msg, "HierarchyRequestError");
        return None;
    }
    // 2. node must have a parent.
    let has_parent =
        get_prop(scope, node, "parentNode").is_some_and(|p| p.is_object() && !p.is_null());
    if !has_parent {
        throw_dom_in_receiver_realm(scope, global, this, &invalid_msg, "HierarchyRequestError");
        return None;
    }
    // 3. Same shadow-including root.
    let nr = composed_root_obj(scope, node);
    let pr = composed_root_obj(scope, this);
    let same_root = super::range::rng_same(scope, nr.into(), pr.into());
    if !same_root {
        throw_dom_in_receiver_realm(scope, global, this, &invalid_msg, "HierarchyRequestError");
        return None;
    }
    // 4. node must not be a host-including inclusive ancestor of parent.
    if is_host_including_inclusive_ancestor(scope, this, node) {
        throw_dom_in_receiver_realm(scope, global, this, &invalid_msg, "HierarchyRequestError");
        return None;
    }
    // 5. If child is non-null, its parent must be parent.
    if let Some(ro) = ref_opt {
        let ref_ok = get_prop(scope, ro, "parentNode")
            .is_some_and(|p| super::range::rng_same(scope, p, this.into()));
        if !ref_ok {
            throw_dom_in_receiver_realm(
                scope,
                global,
                this,
                &format!(
                    "{ctx}: The node before which the new node is to be inserted is not a child of this node."
                ),
                "NotFoundError",
            );
            return None;
        }
    }
    // 6. Document parent constraints (no Text/CDATASection; at most one Element, never before DocumentType).
    if kind == 1 {
        if matches!(nt, 3 | 4) {
            throw_dom_in_receiver_realm(
                scope,
                global,
                this,
                &format!(
                    "{ctx}: Nodes of type '#text' may not be inserted inside nodes of type '#document'."
                ),
                "HierarchyRequestError",
            );
            return None;
        }
        if nt == 1 {
            let doc_kids = prop_obj(scope, this, "childNodes")
                .map(|cn| collect_array_like(scope, cn))
                .unwrap_or_default();
            let ref_pos = ref_opt.and_then(|ch| {
                doc_kids
                    .iter()
                    .position(|k| super::range::rng_same(scope, (*k).into(), ch.into()))
            });
            for (idx, dk) in doc_kids.iter().enumerate() {
                let dkt = prop_i32(scope, *dk, "nodeType").unwrap_or(0);
                if dkt == 1 && !super::range::rng_same(scope, (*dk).into(), node.into()) {
                    throw_dom_in_receiver_realm(
                        scope,
                        global,
                        this,
                        &format!("{ctx}: Only one element on document allowed."),
                        "HierarchyRequestError",
                    );
                    return None;
                }
                if dkt == 10 && ref_pos.is_some_and(|rp| idx >= rp) {
                    throw_dom_in_receiver_realm(
                        scope,
                        global,
                        this,
                        &format!("{ctx}: A DocumentType cannot follow an Element."),
                        "HierarchyRequestError",
                    );
                    return None;
                }
            }
        }
    }
    if kind == 1
        && get_prop(scope, this, "_iframeEl").is_some_and(|v| v.is_object() && !v.is_null())
    {
        // `_IframeDocument` has no native `_nid`; detach from old parent and link
        // directly under the iframe document via `_isIframeDocRoot` + `_ownerDoc`.
        if let Some(old_p) = prop_obj(scope, node, "parentNode")
            && !old_p.strict_equals(this.into()) {
                let tr_v = v8::Boolean::new(scope, true);
                let fl_v = v8::Boolean::new(scope, false);
                priv_set(scope, global, b"diting#g:inMoveBefore", tr_v.into());
                let _ = call_method(scope, old_p, "removeChild", &[node.into()]);
                priv_set(scope, global, b"diting#g:inMoveBefore", fl_v.into());
            }
        crate::dom_wrapper::set_iframe_doc_root_flag(scope, node, true);
        set_prop(scope, node, "_ownerDoc", this.into());
        super::domcore_node::raise_foreign_doc_state(
            scope,
            global,
            super::domcore_node::FOREIGN_DOC_DETACHED,
        );
        return None;
    }
    let _ = perform_atomic_move_before(scope, global, this, node, ref_opt);
});

webidl_cb!(fn cb_el_webkit_matches(scope, args, mut rv) {
    super::domcore_elem_query::el_matches_entry(scope, &args, &mut rv, "webkitMatchesSelector");
});

/// Late installer (called after `install_domcore` and `install_htmlelement_api`)
/// installing spec-hardened `Document.prototype.adoptNode`, `moveBefore`,
/// `Document.prototype.getSelection`, and `Element.prototype.webkitMatchesSelector`.
pub(crate) fn install_domcore_overrides(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(dp) = prop_obj(scope, global, "Document")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        if let Some(f) = make_native_fn(scope, cb_doc_adopt_node_v2, "adoptNode", 1, None) {
            let k: Local<Name> = v8_str(scope, "adoptNode").into();
            let _ = dp.define_own_property(scope, k, f.into(), PropertyAttribute::NONE);
        }
        let d1 = v8::Integer::new(scope, 1);
        if let Some(f) = make_native_fn(scope, cb_move_before_v2, "moveBefore", 2, Some(d1.into()))
        {
            let k: Local<Name> = v8_str(scope, "moveBefore").into();
            let _ = dp.define_own_property(scope, k, f.into(), PropertyAttribute::NONE);
        }
        if let Some(f) = make_native_fn(
            scope,
            super::selection::cb_doc_get_selection_v2,
            "getSelection",
            0,
            None,
        ) {
            let k: Local<Name> = v8_str(scope, "getSelection").into();
            let _ = dp.define_own_property(scope, k, f.into(), PropertyAttribute::NONE);
        }
    }
    if let Some(ep) = prop_obj(scope, global, "Element")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        if let Some(f) = make_native_fn(
            scope,
            cb_el_webkit_matches,
            "webkitMatchesSelector",
            1,
            None,
        ) {
            let k: Local<Name> = v8_str(scope, "webkitMatchesSelector").into();
            let _ = ep.define_own_property(scope, k, f.into(), PropertyAttribute::NONE);
        }
        let d0 = v8::Integer::new(scope, 0);
        if let Some(f) = make_native_fn(scope, cb_move_before_v2, "moveBefore", 2, Some(d0.into()))
        {
            let k: Local<Name> = v8_str(scope, "moveBefore").into();
            let _ = ep.define_own_property(scope, k, f.into(), PropertyAttribute::NONE);
        }
    }
    if let Some(dfp) = prop_obj(scope, global, "DocumentFragment")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        let d2 = v8::Integer::new(scope, 2);
        if let Some(f) = make_native_fn(scope, cb_move_before_v2, "moveBefore", 2, Some(d2.into()))
        {
            let k: Local<Name> = v8_str(scope, "moveBefore").into();
            let _ = dfp.define_own_property(scope, k, f.into(), PropertyAttribute::NONE);
        }
    }
    if let Some(fp) = prop_obj(scope, global, "HTMLFormElement")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
        && let Some(f) = make_native_fn(
            scope,
            crate::webidl::html::forms_act::cb_form_reset_v2,
            "reset",
            0,
            None,
        )
    {
        let k: Local<Name> = v8_str(scope, "reset").into();
        let _ = fp.define_own_property(scope, k, f.into(), PropertyAttribute::NONE);
    }
}

pub(crate) fn set_scan_els_flag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    scan_v: Local<'_, v8::Value>,
    key: &[u8],
    prop: &str,
    val: bool,
) {
    let Some(so) = as_obj(scan_v) else {
        return;
    };
    let k = v8::String::new_from_one_byte(scope, key, v8::NewStringType::Internalized).unwrap();
    let Some(arr) = so.get(scope, k.into()).and_then(as_arr) else {
        return;
    };
    let bv = v8::Boolean::new(scope, val);
    for i in 0..arr.length() {
        if let Some(nv) = arr.get_index(scope, i)
            && let Some(el) = as_obj(wrap_node(scope, global, nv))
        {
            set_prop(scope, el, prop, bv.into());
        }
    }
}

pub(crate) fn finish_fragment_insert_reactions<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    sr_arr: Option<Local<'s, v8::Array>>,
    this: Local<'s, v8::Object>,
    inserted: Vec<(Local<'s, v8::Value>, Local<'s, v8::Value>, bool)>,
) {
    use super::domcore_node_tree::{
        run_post_scan_csp_and_prefetch, run_pre_script_exec_hooks, scan_has_bit, sync_doc_base_uri,
    };
    let any_script = inserted
        .iter()
        .any(|(_, sv, _)| scan_has_bit(scope, *sv, 0x008));
    if any_script {
        for (_, sv, _) in &inserted {
            if scan_has_bit(scope, *sv, 0x010) {
                set_scan_els_flag(scope, global, *sv, b"l", "_ditingLinkPending", true);
            }
            set_scan_els_flag(scope, global, *sv, b"f", "_ditingIframePending", true);
        }
    }
    let prev_sc_batch = crate::webidl::html::html_selectedcontent::begin_multi_insert_select_steps(
        scope, global, this, &inserted,
    );
    let mut need_base_sync = false;
    let mut details_batch: Vec<Local<v8::Object>> = Vec::new();
    for &(k_v, scan_v, k_is_elem) in &inserted {
        if any_script {
            if scan_has_bit(scope, scan_v, 0x010) {
                set_scan_els_flag(scope, global, scan_v, b"l", "_ditingLinkPending", false);
            }
            set_scan_els_flag(scope, global, scan_v, b"f", "_ditingIframePending", false);
        }
        need_base_sync |= scan_has_bit(scope, scan_v, 0x1000);
        if scan_has_bit(scope, scan_v, 0x8000)
            && let Some(k_o) = as_obj(k_v)
        {
            details_batch.push(k_o);
        }
        if let Some(k_o) = as_obj(k_v) {
            run_pre_script_exec_hooks(scope, global, this, k_o, scan_v);
        }
        super::domcore_scan::post_insert_scan_reactions_ex_opts(
            scope, global, sr_arr, k_v, scan_v, k_is_elem, false,
        );
        if k_is_elem
            && let Some(k_o) = as_obj(k_v)
            && super::domcore_node::is_input_elem_fast(scope, global, k_o)
        {
            crate::webidl::html::forms_act::enforce_radio_group_exclusivity_on_insert(scope, k_o);
        }
        run_post_scan_csp_and_prefetch(scope, global, k_v, scan_v);
    }
    crate::webidl::html::html_selectedcontent::end_multi_insert_batch(scope, global, prev_sc_batch);
    if !details_batch.is_empty() {
        super::dom_shims_events::on_details_inserted_batch(scope, global, &details_batch, false);
    }
    if any_script {
        for (_, sv, _) in &inserted {
            if scan_has_bit(scope, *sv, 0x010) {
                set_scan_els_flag(scope, global, *sv, b"l", "_ditingLinkPending", false);
            }
            set_scan_els_flag(scope, global, *sv, b"f", "_ditingIframePending", false);
        }
    }
    if need_base_sync {
        sync_doc_base_uri(scope, global);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn try_append_fragment_bulk(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    pnid: i32,
    pbrand: i32,
    cnid: i32,
    cbrand: i32,
) -> bool {
    super::domcore_scan::try_append_fragment_bulk_impl(
        scope, global, sr_arr, this, pnid, pbrand, cnid, cbrand,
    )
}

/// Consume a pure-Rust [`DomScanPayload`] after `appendChild` / `insertBefore`
/// without allocating a V8 `DomScanPayload` object on the 99% plain-node path.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_single_insert_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    c: Local<'_, v8::Object>,
    c_is_elem: bool,
    payload: &DomScanPayload,
    kind: i32,
) {
    let _ = finish_single_insert_native_packed(
        scope, global, sr_arr, this, c, None, c_is_elem, payload, kind, false,
    );
}

/// Packed variant of [`finish_single_insert_native`] that reuses pre-unpacked
/// `(cnid, cbrand)` and fuses `classify_iframe_insert` + `subtree_has_doc_named_candidate`
/// into a single zero-allocation `DomReadView` walk. Returns `true` iff the caller
/// still needs to invoke `sync_node_non_main_doc_for_children`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_single_insert_native_packed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    c: Local<'_, v8::Object>,
    cnid_brand: Option<(i32, i32)>,
    c_is_elem: bool,
    payload: &DomScanPayload,
    kind: i32,
    check_named: bool,
) -> bool {
    let c_v: Local<v8::Value> = c.into();
    let mut need_named = check_named;
    if !payload.has_post_reactions() {
        let iframe_cls =
            if payload.conn || foreign_doc_state(scope, global) == Some(FOREIGN_DOC_NONE) {
                super::domcore_scan::IframeInsertClass::Plain
            } else if let Some((cnid, cbrand)) = cnid_brand {
                let (cls, has_named) = super::domcore_scan::classify_iframe_insert_and_named_nid(
                    scope,
                    global,
                    cnid,
                    cbrand,
                    check_named,
                );
                need_named = has_named;
                cls
            } else {
                super::domcore_scan::classify_iframe_insert(scope, global, c)
            };
        if iframe_cls != super::domcore_scan::IframeInsertClass::NeedsFullScan {
            if payload.conn {
                super::domhit_subres::on_connected_fast_insert(scope, global, c, c_is_elem);
                if c_is_elem && payload.has_sc_opt {
                    crate::webidl::html::html_selectedcontent::run_post_connect_subtree_sc(
                        scope, global, c,
                    );
                }
                let anim_st = sr_arr.and_then(|a| a.get_index(scope, 4)).and_then(as_arr);
                crate::webidl::anim::anim_lifecycle::schedule_anim_insert_direct(
                    scope, global, anim_st, c_v, c_is_elem,
                );
            } else if iframe_cls == super::domcore_scan::IframeInsertClass::CeOnly {
                super::domcore_scan::handle_foreign_doc_ce_insert(scope, global, c);
            }
            if c_is_elem && super::domcore_scan::ce_ever_fast(scope, global) {
                crate::webidl::window::face::sync_face_after_dom_mutation(scope, global, c_v);
            }
            let c_may_be_input = c_is_elem
                && cnid_brand.is_none_or(|(_, cb)| {
                    let tid = crate::dom_wrapper::dom_brand_tag_id(cb);
                    tid == 0 || tid == crate::dom_wrapper::HTML_TAG_INPUT
                });
            if c_may_be_input
                && super::domcore_node::elem_special_kind(scope, global, sr_arr, c)
                    == super::domcore_node::ELEM_KIND_INPUT
            {
                crate::webidl::html::forms_act::enforce_radio_group_exclusivity_on_insert(scope, c);
            }
            return need_named;
        }
    }
    let scan_v = super::dom_tokens_life::encode_dom_scan_payload(scope, payload, kind);
    let bits = payload.bits();
    if (bits & 0x800) != 0 {
        crate::webidl::html::html_controls_sel::maybe_ask_select_reset(
            scope,
            global,
            this,
            Some(c),
        );
    }
    if (bits & 0x008) != 0 {
        super::domcore_node_tree::run_pre_script_exec_hooks(scope, global, this, c, scan_v);
    }
    super::domcore_scan::post_insert_scan_reactions_ex(
        scope, global, sr_arr, c_v, scan_v, c_is_elem,
    );
    if c_is_elem
        && super::domcore_node::elem_special_kind(scope, global, sr_arr, c)
            == super::domcore_node::ELEM_KIND_INPUT
    {
        crate::webidl::html::forms_act::enforce_radio_group_exclusivity_on_insert(scope, c);
    }
    if (bits & 0x001) != 0 && (bits & 0x10010) != 0 {
        super::domcore_node_tree::run_post_scan_csp_and_prefetch(scope, global, c_v, scan_v);
    }
    if (bits & 0x1000) != 0 {
        super::domcore_node_tree::sync_doc_base_uri(scope, global);
    }
    need_named
}
