//! Phase D2b tree mutators and queries for `Node` (`appendChild`,
//! `removeChild`, `replaceChild`, `insertBefore`, `contains`, `hasChildNodes`,
//! `cloneNode`, `compareDocumentPosition`).
//!
//! Split out of `domcore_node_d2.rs` so both files stay well below the
//! production-line ceiling while `domcore_node_external_refs()` keeps its
//! exact callback indices.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, v8_str};
use super::domcore_node_d2::{
    dom_checked, has_proto_fast, is_native_shadow_root, nid_val, ops_obj, sr_slot_arr, wrap_node,
};
use super::domcore_scan_d2::{
    post_insert_scan_reactions_ex, post_remove_scan_reactions_ex, scan_bits_of,
};
use super::svg_values_d1q::svg_throw_dom;

fn is_unwrappable_fragment(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    is_elem: bool,
) -> bool {
    if is_elem {
        return false;
    }
    get_prop(scope, node, "nodeType").and_then(|v| v.int32_value(scope)) == Some(11)
        && get_prop(scope, node, "nodeName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "#document-fragment")
        && !is_native_shadow_root(scope, global, node.into())
}

pub(crate) fn collect_array_like<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    list: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let len = get_prop(scope, list, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut out = Vec::with_capacity((len as usize).min(4_096));
    for i in 0..len {
        if (i & 1023) == 1023 && scope.is_execution_terminating() {
            break;
        }
        if let Some(o) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            out.push(o);
        }
    }
    out
}

fn check_can_have_children(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    parent_is_elem: bool,
    mth: &str,
) -> bool {
    if parent_is_elem {
        return true;
    }
    let nt = get_prop(scope, parent, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if !matches!(nt, 1 | 9 | 11) {
        svg_throw_dom(
            scope,
            &format!(
                "Failed to execute '{mth}' on 'Node': This node type does not support this method."
            ),
            "HierarchyRequestError",
        );
        return false;
    }
    true
}

fn check_is_child(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
    mth: &str,
) -> bool {
    let pnid = nid_val(scope, parent);
    let cnid = nid_val(scope, child);
    let same = if pnid.is_int32() && cnid.is_int32() {
        let p_i = pnid.int32_value(scope).unwrap_or(-1);
        p_i >= 0
            && ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_parent_node", &[cnid]))
                .and_then(|v| v.int32_value(scope))
                == Some(p_i)
    } else {
        match get_prop(scope, child, "parentNode") {
            Some(p) if p.is_object() => {
                p.strict_equals(parent.into())
                    || Local::<v8::Object>::try_from(p).ok().is_some_and(|po| {
                        let cn = nid_val(scope, po);
                        pnid.is_number() && cn.is_number() && pnid.strict_equals(cn)
                    })
            }
            _ => false,
        }
    };
    if !same {
        svg_throw_dom(
            scope,
            &format!("Failed to execute '{mth}' on 'Node': The node is not a child of this node."),
            "NotFoundError",
        );
        return false;
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn check_pre_insert_valid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    child_opt: Option<Local<'_, v8::Object>>,
    parent_is_elem: bool,
    is_replace: bool,
    mth: &str,
) -> bool {
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    // Reject Document (9), Attr (2), ShadowRoot, or unknown node types.
    if !matches!(nt, 1 | 3 | 4 | 7 | 8 | 10 | 11)
        || (nt == 11 && is_native_shadow_root(scope, global, node.into()))
    {
        svg_throw_dom(
            scope,
            &format!(
                "Failed to execute '{mth}' on 'Node': Nodes of type '{nt}' may not be inserted."
            ),
            "HierarchyRequestError",
        );
        return false;
    }
    // Host-including inclusive ancestor check: node cannot equal or contain parent.
    if node.strict_equals(parent.into()) {
        svg_throw_dom(
            scope,
            &format!(
                "Failed to execute '{mth}' on 'Node': The new child element contains the parent."
            ),
            "HierarchyRequestError",
        );
        return false;
    }
    if matches!(nt, 1 | 11) {
        let nnid = nid_val(scope, node);
        let pnid = nid_val(scope, parent);
        if nnid.is_int32() && pnid.is_int32() {
            if let Some(res) = dom_checked(scope, global, "contains", nnid, Some(pnid)) {
                if res
                    .to_string(scope)
                    .is_some_and(|s| s.to_rust_string_lossy(scope) == "true")
                {
                    svg_throw_dom(
                        scope,
                        &format!("Failed to execute '{mth}' on 'Node': The new child element contains the parent."),
                        "HierarchyRequestError",
                    );
                    return false;
                }
            }
        }
    }
    if parent_is_elem {
        if nt == 10 {
            svg_throw_dom(
                scope,
                &format!("Failed to execute '{mth}' on 'Node': Nodes of type '#document-type' may not be inserted inside nodes of type 'Element'."),
                "HierarchyRequestError",
            );
            return false;
        }
        return true;
    }
    let pt = get_prop(scope, parent, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if pt != 9 {
        if nt == 10 {
            svg_throw_dom(
                scope,
                &format!("Failed to execute '{mth}' on 'Node': Only a Document may contain a DocumentType."),
                "HierarchyRequestError",
            );
            return false;
        }
        return true;
    }
    // Parent is a Document (nodeType == 9): enforce WHATWG DOM §4.2.4 steps 5-6.
    if matches!(nt, 3 | 4) {
        svg_throw_dom(
            scope,
            &format!("Failed to execute '{mth}' on 'Node': Nodes of type '#text' may not be inserted inside nodes of type '#document'."),
            "HierarchyRequestError",
        );
        return false;
    }
    if nt == 1 || nt == 10 {
        let kids = get_prop(scope, parent, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        let ref_pos = child_opt.and_then(|ch| kids.iter().position(|k| k.strict_equals(ch.into())));
        if nt == 1 {
            for (idx, k) in kids.iter().enumerate() {
                if is_replace && ref_pos == Some(idx) {
                    continue;
                }
                let kt = get_prop(scope, *k, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if kt == 1 && !k.strict_equals(node.into()) {
                    svg_throw_dom(
                        scope,
                        &format!("Failed to execute '{mth}' on 'Node': Only one element on document allowed."),
                        "HierarchyRequestError",
                    );
                    return false;
                }
                if kt == 10 {
                    if let Some(rp) = ref_pos {
                        if (!is_replace && idx >= rp) || (is_replace && idx > rp) {
                            svg_throw_dom(
                                scope,
                                &format!("Failed to execute '{mth}' on 'Node': A DocumentType cannot follow an Element."),
                                "HierarchyRequestError",
                            );
                            return false;
                        }
                    }
                }
            }
        } else {
            // nt == 10 (DocumentType)
            for (idx, k) in kids.iter().enumerate() {
                if is_replace && ref_pos == Some(idx) {
                    continue;
                }
                let kt = get_prop(scope, *k, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if kt == 10 && !k.strict_equals(node.into()) {
                    svg_throw_dom(
                        scope,
                        &format!("Failed to execute '{mth}' on 'Node': Only one doctype on document allowed."),
                        "HierarchyRequestError",
                    );
                    return false;
                }
                if kt == 1 {
                    let elem_before = match ref_pos {
                        None => true,
                        Some(rp) => idx < rp,
                    };
                    if elem_before {
                        svg_throw_dom(
                            scope,
                            &format!("Failed to execute '{mth}' on 'Node': A DocumentType cannot follow an Element."),
                            "HierarchyRequestError",
                        );
                        return false;
                    }
                }
            }
        }
    }
    true
}

fn notify_frag_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    kids: &[Local<'_, v8::Object>],
) {
    if kids.is_empty()
        || !get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope))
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
    let prev_nid = get_prop(scope, kids[0], "previousSibling")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let next_nid = get_prop(scope, kids[kids.len() - 1], "nextSibling")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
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
            empty.into(),
            nl,
            nl,
            prev_nid,
            next_nid,
        ],
    );
}

fn is_iframe_doc_obj(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> bool {
    !nid_val(scope, obj).is_number()
        && get_prop(scope, obj, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9)
        && get_prop(scope, obj, "_iframeEl").is_some_and(|v| !v.is_undefined())
}

fn validate_fragment_for_doc(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    kids: &[Local<'_, v8::Object>],
    mth: &str,
) -> bool {
    if get_prop(scope, parent, "nodeType").and_then(|v| v.int32_value(scope)) != Some(9) {
        return true;
    }
    let mut frag_elems = 0usize;
    let mut frag_dts = 0usize;
    let mut saw_elem = false;
    for &k in kids {
        let kt = get_prop(scope, k, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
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
    true
}

fn pre_remove_for_move_or_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    c: Local<'_, v8::Object>,
    cnid: Local<'_, v8::Value>,
    ref_o: Option<Local<'_, v8::Object>>,
) {
    if !super::selection_text_d1n::has_live_ranges(scope, global) {
        return;
    }
    let old_p_opt = if cnid.is_int32() {
        ops_obj(scope, global)
            .and_then(|ops| call_method(scope, ops, "op_parent_node", &[cnid]))
            .and_then(|v| v.int32_value(scope))
            .filter(|&pid| pid >= 0)
            .and_then(|pid| {
                let pv = v8::Integer::new(scope, pid);
                Local::<v8::Object>::try_from(wrap_node(scope, global, pv.into())).ok()
            })
    } else {
        get_prop(scope, c, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let this_has_ranges = ref_o.is_some()
        && super::domcore_node_d2::nid_i32(scope, this).is_some_and(|pid| {
            super::selection_text_d1n::has_live_ranges_for_nid(scope, global, pid)
        });
    if old_p_opt.is_none() && !this_has_ranges {
        return;
    }
    let mut ins_idx = if this_has_ranges {
        ref_o.map_or(0, |ro| super::range_d1n::rng_node_index(scope, global, ro))
    } else {
        0
    };
    if let Some(old_p) = old_p_opt {
        let old_idx = super::range_d1n::rng_node_index(scope, global, c);
        super::selection_text_d1n::adjust_ranges_for_pre_remove(
            scope,
            global,
            old_p,
            c,
            Some(old_idx),
        );
        if this_has_ranges && old_p.strict_equals(this.into()) && old_idx < ins_idx {
            ins_idx -= 1;
        }
    }
    if this_has_ranges {
        super::selection_text_d1n::adjust_ranges_for_insert(scope, global, this, ins_idx, 1);
    }
}

fn invoke_custom_element_move_reactions(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
) {
    let has_ce = get_prop(scope, global, "customElements")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ce| get_prop(scope, ce, "_registry"))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .is_some_and(|m| m.size() > 0);
    if !has_ce {
        return;
    }
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(el) = stack.pop() {
        visited += 1;
        if visited > 16_384 {
            break;
        }
        if get_prop(scope, el, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
            let is_custom = get_prop(scope, el, "localName")
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope).contains('-'))
                || get_prop(scope, el, "connectedMoveCallback").is_some_and(|v| v.is_function());
            if is_custom {
                if let Some(f) = get_prop(scope, el, "connectedMoveCallback")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    v8::tc_scope!(let tc, scope);
                    let _ = f.call(tc, el.into(), &[]);
                } else {
                    if let Some(f) = get_prop(scope, el, "disconnectedCallback")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        v8::tc_scope!(let tc, scope);
                        let _ = f.call(tc, el.into(), &[]);
                    }
                    if let Some(f) = get_prop(scope, el, "connectedCallback")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        v8::tc_scope!(let tc, scope);
                        let _ = f.call(tc, el.into(), &[]);
                    }
                }
            }
        }
        if let Some(ch) =
            get_prop(scope, el, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let kids = collect_array_like(scope, ch);
            for k in kids.into_iter().rev() {
                stack.push(k);
            }
        }
    }
}

pub(crate) fn perform_atomic_move_before<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    mut ref_opt: Option<Local<'s, v8::Object>>,
) -> bool {
    if ref_opt.is_some_and(|r| r.strict_equals(node.into())) {
        ref_opt = get_prop(scope, node, "nextSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    let was_connected =
        get_prop(scope, node, "isConnected").is_some_and(|v| v.boolean_value(scope));
    let old_parent =
        get_prop(scope, node, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let nl: Local<v8::Value> = v8::null(scope).into();
    let old_prev = get_prop(scope, node, "previousSibling")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    let old_next = get_prop(scope, node, "nextSibling")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| nid_val(scope, o))
        .unwrap_or(nl);
    super::treewalker_api::pre_remove_node_iterators(scope, global, node);
    let nnid = nid_val(scope, node);
    pre_remove_for_move_or_insert(scope, global, parent, node, nnid, ref_opt);
    let hint = nnid.int32_value(scope).map(|id| (id, node));
    let scan_v = if let Some(ref_o) = ref_opt {
        let rnid = nid_val(scope, ref_o);
        super::dom_tokens_life_d1g::run_scan_op(scope, global, 1, nnid, rnid, true, hint)
    } else {
        let pnid = nid_val(scope, parent);
        super::dom_tokens_life_d1g::run_scan_op(scope, global, 0, pnid, nnid, true, hint)
    };
    let Some(sv) = scan_v else {
        return false;
    };
    if let Ok(sc) = Local::<v8::Object>::try_from(sv) {
        if let Some(nd) = get_prop(scope, sc, "nd") {
            let _ = call_global(scope, global, "_namedDelta", &[nd]);
        }
    }
    if get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope)) {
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
        let new_prev = get_prop(scope, node, "previousSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|o| nid_val(scope, o))
            .unwrap_or(nl);
        let new_next = get_prop(scope, node, "nextSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    super::face_d1q::sync_face_after_dom_mutation(scope, global, node.into());
    if was_connected && get_prop(scope, node, "isConnected").is_some_and(|v| v.boolean_value(scope))
    {
        invoke_custom_element_move_reactions(scope, global, node);
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn append_child_single(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    this_is_elem: bool,
    pnid: Local<'_, v8::Value>,
    c: Local<'_, v8::Object>,
    c_is_elem: bool,
    is_batch: bool,
) -> bool {
    if !check_pre_insert_valid(
        scope,
        global,
        this,
        c,
        None,
        this_is_elem,
        false,
        "appendChild",
    ) {
        return false;
    }
    let cnid = nid_val(scope, c);
    if super::selection_text_d1n::has_live_ranges(scope, global) {
        let old_p_opt = if cnid.is_int32() {
            ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_parent_node", &[cnid]))
                .and_then(|v| v.int32_value(scope))
                .filter(|&pid| pid >= 0)
                .and_then(|pid| {
                    let pv = v8::Integer::new(scope, pid);
                    Local::<v8::Object>::try_from(wrap_node(scope, global, pv.into())).ok()
                })
        } else {
            get_prop(scope, c, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        };
        if let Some(old_p) = old_p_opt {
            super::selection_text_d1n::adjust_ranges_for_pre_remove(scope, global, old_p, c, None);
        }
    }
    let hint = cnid.int32_value(scope).map(|id| (id, c));
    let Some(scan_v) =
        super::dom_tokens_life_d1g::run_scan_op(scope, global, 0, pnid, cnid, is_batch, hint)
    else {
        return false;
    };
    let c_v: Local<v8::Value> = c.into();
    post_insert_scan_reactions_ex(scope, global, sr_arr, c_v, scan_v, c_is_elem);
    true
}

pub(super) unsafe extern "C" fn cb_node_append_child(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let c_v = args.get(0);
    if !c_v.boolean_value(scope) {
        rv.set(c_v);
        return;
    }
    let Ok(c) = Local::<v8::Object>::try_from(c_v) else {
        rv.set(c_v);
        return;
    };
    let this = args.this();
    let batch = args.get(1);
    let global = scope.get_current_context().global(scope);
    let sr_arr = sr_slot_arr(scope, global);
    let ep = sr_arr
        .and_then(|a| a.get_index(scope, 3))
        .filter(|v| v.is_object());
    let this_is_elem = ep.is_some_and(|p| has_proto_fast(scope, this, p));
    if !check_can_have_children(scope, this, this_is_elem, "appendChild") {
        return;
    }
    if is_iframe_doc_obj(scope, this) {
        let ct = get_prop(scope, c, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if ct == 10 {
            super::blob_form_d1e::set_prop(scope, this, "_doctype", c_v);
            rv.set(c_v);
            return;
        }
        if ct == 1 {
            let tr = v8::Boolean::new(scope, true);
            super::blob_form_d1e::set_prop(scope, c, "_isIframeDocRoot", tr.into());
            super::blob_form_d1e::set_prop(scope, this, "_root", c_v);
            let mut head_v: Local<v8::Value> = v8::null(scope).into();
            let mut body_v: Local<v8::Value> = v8::null(scope).into();
            if let Some(ch) =
                get_prop(scope, c, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let clen = get_prop(scope, ch, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..clen {
                    if let Some(el) = ch
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let tn = get_prop(scope, el, "tagName")
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        if tn.eq_ignore_ascii_case("HEAD") && head_v.is_null() {
                            head_v = el.into();
                        } else if (tn.eq_ignore_ascii_case("BODY")
                            || tn.eq_ignore_ascii_case("FRAMESET"))
                            && body_v.is_null()
                        {
                            body_v = el.into();
                        }
                    }
                }
            }
            super::blob_form_d1e::set_prop(scope, this, "_head", head_v);
            super::blob_form_d1e::set_prop(scope, this, "_body", body_v);
            if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, od, "set", &[c_v, this.into()]);
            }
            rv.set(c_v);
            return;
        }
    }
    let pnid = nid_val(scope, this);
    let c_is_elem = ep.is_some_and(|p| has_proto_fast(scope, c, p));
    if is_unwrappable_fragment(scope, global, c, c_is_elem) {
        let kids = get_prop(scope, c, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        if !validate_fragment_for_doc(scope, this, &kids, "appendChild") {
            return;
        }
        for &k in &kids {
            if !check_pre_insert_valid(
                scope,
                global,
                this,
                k,
                None,
                this_is_elem,
                false,
                "appendChild",
            ) {
                return;
            }
        }
        let mut inserted: Vec<(Local<'_, v8::Value>, Local<'_, v8::Value>, bool)> =
            Vec::with_capacity(kids.len());
        for &k in &kids {
            let k_is_elem = ep.is_some_and(|p| has_proto_fast(scope, k, p));
            let knid = nid_val(scope, k);
            pre_remove_for_move_or_insert(scope, global, this, k, knid, None);
            let hint = knid.int32_value(scope).map(|id| (id, k));
            let Some(scan_v) =
                super::dom_tokens_life_d1g::run_scan_op(scope, global, 0, pnid, knid, true, hint)
            else {
                return;
            };
            inserted.push((k.into(), scan_v, k_is_elem));
        }
        notify_frag_insert(scope, global, this, &kids);
        for (k_v, scan_v, k_is_elem) in inserted {
            post_insert_scan_reactions_ex(scope, global, sr_arr, k_v, scan_v, k_is_elem);
        }
        rv.set(c_v);
        return;
    }
    let is_batch = batch.boolean_value(scope);
    if !append_child_single(
        scope,
        global,
        sr_arr,
        this,
        this_is_elem,
        pnid,
        c,
        c_is_elem,
        is_batch,
    ) {
        return;
    }
    rv.set(c_v);
}

pub(super) unsafe extern "C" fn cb_node_remove_child(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let c_v = args.get(0);
    if !c_v.boolean_value(scope) {
        rv.set(c_v);
        return;
    }
    let Ok(c) = Local::<v8::Object>::try_from(c_v) else {
        rv.set(c_v);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if is_iframe_doc_obj(scope, this) {
        let nl: Local<v8::Value> = v8::null(scope).into();
        if get_prop(scope, this, "_root").is_some_and(|r| r.strict_equals(c_v)) {
            let fl = v8::Boolean::new(scope, false);
            super::blob_form_d1e::set_prop(scope, c, "_isIframeDocRoot", fl.into());
            super::blob_form_d1e::set_prop(scope, this, "_root", nl);
            super::blob_form_d1e::set_prop(scope, this, "_head", nl);
            super::blob_form_d1e::set_prop(scope, this, "_body", nl);
            rv.set(c_v);
            return;
        }
        if get_prop(scope, this, "_doctype").is_some_and(|d| d.strict_equals(c_v)) {
            super::blob_form_d1e::set_prop(scope, this, "_doctype", nl);
            rv.set(c_v);
            return;
        }
        svg_throw_dom(
            scope,
            "Failed to execute 'removeChild' on 'Node': The node is not a child of this node.",
            "NotFoundError",
        );
        return;
    }
    let pnid = nid_val(scope, this);
    let cnid = nid_val(scope, c);
    let has_iters = get_prop(scope, global, "__diting_activeNodeIters")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .is_some_and(|a| a.length() > 0);
    let has_ranges = super::selection_text_d1n::has_live_ranges(scope, global);
    let expected_parent: Local<v8::Value> =
        if pnid.is_int32() && cnid.is_int32() && !has_iters && !has_ranges {
            pnid
        } else {
            if !check_is_child(scope, global, this, c, "removeChild") {
                return;
            }
            if has_iters {
                super::treewalker_api::pre_remove_node_iterators(scope, global, c);
            }
            if has_ranges {
                super::selection_text_d1n::adjust_ranges_for_pre_remove(
                    scope, global, this, c, None,
                );
            }
            v8::Integer::new(scope, -1).into()
        };
    let is_batch = args.get(1).boolean_value(scope);
    let Some(scan_v) = super::dom_tokens_life_d1g::run_scan_op(
        scope,
        global,
        2,
        cnid,
        expected_parent,
        is_batch,
        None,
    ) else {
        return;
    };
    if scan_v.is_int32() && scan_v.int32_value(scope) == Some(-1) {
        svg_throw_dom(
            scope,
            "Failed to execute 'removeChild' on 'Node': The node is not a child of this node.",
            "NotFoundError",
        );
        return;
    }
    if scan_v.is_int32() && scan_v.int32_value(scope) == Some(0) {
        if get_prop(scope, global, "customElements")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|ce| get_prop(scope, ce, "_registry"))
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
            .is_some_and(|m| m.size() > 0)
        {
            let nv: Local<v8::Value> = v8::null(scope).into();
            let _ = call_global(scope, global, "__disconnectCustomElementsIn", &[c_v, nv]);
        }
        super::face_d1q::sync_face_after_dom_mutation(scope, global, c_v);
        rv.set(c_v);
        return;
    }
    let sr_arr = sr_slot_arr(scope, global);
    let c_is_elem = sr_arr
        .and_then(|a| a.get_index(scope, 3))
        .filter(|v| v.is_object())
        .is_some_and(|p| has_proto_fast(scope, c, p));
    let mut bits = 0i32;
    let scan_ok = Local::<v8::Object>::try_from(scan_v).ok().filter(|o| {
        if let Some(b) = scan_bits_of(scope, *o) {
            bits = b;
            true
        } else {
            bits = 0x7ff;
            get_prop(scope, *o, "e").is_some_and(|e| e.is_array())
        }
    });
    if (bits & 0x004) != 0 {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
    post_remove_scan_reactions_ex(scope, global, sr_arr, c_v, scan_ok, bits, c_is_elem);
    rv.set(c_v);
}

pub(super) unsafe extern "C" fn cb_node_replace_child(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let new_v = args.get(0);
    let old_v = args.get(1);
    if !old_v.boolean_value(scope) || !new_v.boolean_value(scope) {
        rv.set(old_v);
        return;
    }
    let (Ok(new_c), Ok(old_c)) = (
        Local::<v8::Object>::try_from(new_v),
        Local::<v8::Object>::try_from(old_v),
    ) else {
        rv.set(old_v);
        return;
    };
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let sr_arr = sr_slot_arr(scope, global);
    let ep = sr_arr
        .and_then(|a| a.get_index(scope, 3))
        .filter(|v| v.is_object());
    let this_is_elem = ep.is_some_and(|p| has_proto_fast(scope, this, p));
    if !check_can_have_children(scope, this, this_is_elem, "replaceChild") {
        return;
    }
    if !check_is_child(scope, global, this, old_c, "replaceChild") {
        return;
    }
    if new_c.strict_equals(old_c.into()) {
        if !check_pre_insert_valid(
            scope,
            global,
            this,
            new_c,
            Some(old_c),
            this_is_elem,
            true,
            "replaceChild",
        ) {
            return;
        }
        super::treewalker_api::pre_remove_node_iterators(scope, global, old_c);
        if super::selection_text_d1n::has_live_ranges(scope, global) {
            let idx = super::range_d1n::rng_node_index(scope, global, old_c);
            super::selection_text_d1n::adjust_ranges_for_pre_remove(
                scope,
                global,
                this,
                old_c,
                Some(idx),
            );
            super::selection_text_d1n::adjust_ranges_for_insert(scope, global, this, idx, 1);
        }
        rv.set(old_v);
        return;
    }
    let new_is_elem = ep.is_some_and(|p| has_proto_fast(scope, new_c, p));
    if is_unwrappable_fragment(scope, global, new_c, new_is_elem) {
        let kids = get_prop(scope, new_c, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        for k in kids {
            if call_method(scope, this, "insertBefore", &[k.into(), old_v]).is_none() {
                return;
            }
        }
        if call_method(scope, this, "removeChild", &[old_v]).is_none() {
            return;
        }
        rv.set(old_v);
        return;
    }
    if !check_pre_insert_valid(
        scope,
        global,
        this,
        new_c,
        Some(old_c),
        this_is_elem,
        true,
        "replaceChild",
    ) {
        return;
    }
    let nnid = nid_val(scope, new_c);
    let onid = nid_val(scope, old_c);
    super::treewalker_api::pre_remove_node_iterators(scope, global, old_c);
    if super::selection_text_d1n::has_live_ranges(scope, global) {
        let old_p_opt = if nnid.is_int32() {
            ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_parent_node", &[nnid]))
                .and_then(|v| v.int32_value(scope))
                .filter(|&pid| pid >= 0)
                .and_then(|pid| {
                    let pv = v8::Integer::new(scope, pid);
                    Local::<v8::Object>::try_from(wrap_node(scope, global, pv.into())).ok()
                })
        } else {
            get_prop(scope, new_c, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        };
        let mut target_idx = super::range_d1n::rng_node_index(scope, global, old_c);
        if let Some(old_p) = old_p_opt {
            let old_idx = super::range_d1n::rng_node_index(scope, global, new_c);
            super::selection_text_d1n::adjust_ranges_for_pre_remove(
                scope,
                global,
                old_p,
                new_c,
                Some(old_idx),
            );
            if old_p.strict_equals(this.into()) && old_idx < target_idx {
                target_idx -= 1;
            }
        }
        super::selection_text_d1n::adjust_ranges_for_pre_remove(
            scope,
            global,
            this,
            old_c,
            Some(target_idx),
        );
        super::selection_text_d1n::adjust_ranges_for_insert(scope, global, this, target_idx, 1);
    }
    let hint = nnid.int32_value(scope).map(|id| (id, new_c));
    let Some(in_scan) =
        super::dom_tokens_life_d1g::run_scan_op(scope, global, 1, nnid, onid, true, hint)
    else {
        return;
    };
    let skip_p: Local<v8::Value> = v8::Integer::new(scope, -1).into();
    let Some(out_scan) =
        super::dom_tokens_life_d1g::run_scan_op(scope, global, 2, onid, skip_p, true, None)
    else {
        return;
    };
    let out_ok = Local::<v8::Object>::try_from(out_scan).ok().filter(|o| {
        scan_bits_of(scope, *o).is_some() || get_prop(scope, *o, "e").is_some_and(|e| e.is_array())
    });
    if let Some(sc) = out_ok {
        let _ = call_global(scope, global, "__diting_pruneRemovedFrames", &[sc.into()]);
    }
    let out_arg: Local<v8::Value> = out_ok
        .map(|s| s.into())
        .unwrap_or_else(|| v8::null(scope).into());
    let _ = call_global(
        scope,
        global,
        "__disconnectCustomElementsIn",
        &[old_v, out_arg],
    );
    if let Some(sc) = out_ok {
        if let Some(nd) = get_prop(scope, sc, "nd") {
            let _ = call_global(scope, global, "_namedDelta", &[nd]);
        }
    }
    if get_prop(scope, global, "__moCount").is_some_and(|v| v.boolean_value(scope)) {
        let added = v8::Array::new(scope, 1);
        added.set_index(scope, 0, nnid);
        let removed = v8::Array::new(scope, 1);
        removed.set_index(scope, 0, onid);
        let nl: Local<v8::Value> = v8::null(scope).into();
        let prev_nid = get_prop(scope, new_c, "previousSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|o| nid_val(scope, o))
            .unwrap_or(nl);
        let next_nid = get_prop(scope, new_c, "nextSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|o| nid_val(scope, o))
            .unwrap_or(nl);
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
                removed.into(),
                nl,
                nl,
                prev_nid,
                next_nid,
            ],
        );
    }
    post_insert_scan_reactions_ex(scope, global, sr_arr, new_v, in_scan, new_is_elem);
    rv.set(old_v);
}

pub(super) unsafe extern "C" fn cb_node_insert_before(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let n_v = args.get(0);
    if !n_v.boolean_value(scope) {
        rv.set(n_v);
        return;
    }
    let ref_v = args.get(1);
    let batch = args.get(2);
    let this = args.this();
    if !ref_v.boolean_value(scope) {
        if call_method(scope, this, "appendChild", &[n_v, batch]).is_some() {
            rv.set(n_v);
        }
        return;
    }
    let (Ok(n_o), Ok(ref_o)) = (
        Local::<v8::Object>::try_from(n_v),
        Local::<v8::Object>::try_from(ref_v),
    ) else {
        rv.set(n_v);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let sr_arr = sr_slot_arr(scope, global);
    let ep = sr_arr
        .and_then(|a| a.get_index(scope, 3))
        .filter(|v| v.is_object());
    let this_is_elem = ep.is_some_and(|p| has_proto_fast(scope, this, p));
    if !check_can_have_children(scope, this, this_is_elem, "insertBefore") {
        return;
    }
    if !check_is_child(scope, global, this, ref_o, "insertBefore") {
        return;
    }
    let n_is_elem = ep.is_some_and(|p| has_proto_fast(scope, n_o, p));
    if is_unwrappable_fragment(scope, global, n_o, n_is_elem) {
        let kids = get_prop(scope, n_o, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|cn| collect_array_like(scope, cn))
            .unwrap_or_default();
        if !validate_fragment_for_doc(scope, this, &kids, "insertBefore") {
            return;
        }
        for &k in &kids {
            if !check_pre_insert_valid(
                scope,
                global,
                this,
                k,
                Some(ref_o),
                this_is_elem,
                false,
                "insertBefore",
            ) {
                return;
            }
        }
        let rnid = nid_val(scope, ref_o);
        let mut inserted: Vec<(Local<'_, v8::Value>, Local<'_, v8::Value>, bool)> =
            Vec::with_capacity(kids.len());
        for &k in &kids {
            let k_is_elem = ep.is_some_and(|p| has_proto_fast(scope, k, p));
            let knid = nid_val(scope, k);
            pre_remove_for_move_or_insert(scope, global, this, k, knid, Some(ref_o));
            let hint = knid.int32_value(scope).map(|id| (id, k));
            let Some(scan_v) =
                super::dom_tokens_life_d1g::run_scan_op(scope, global, 1, knid, rnid, true, hint)
            else {
                return;
            };
            inserted.push((k.into(), scan_v, k_is_elem));
        }
        notify_frag_insert(scope, global, this, &kids);
        for (k_v, scan_v, k_is_elem) in inserted {
            post_insert_scan_reactions_ex(scope, global, sr_arr, k_v, scan_v, k_is_elem);
        }
        rv.set(n_v);
        return;
    }
    if !check_pre_insert_valid(
        scope,
        global,
        this,
        n_o,
        Some(ref_o),
        this_is_elem,
        false,
        "insertBefore",
    ) {
        return;
    }
    let nnid = nid_val(scope, n_o);
    let rnid = nid_val(scope, ref_o);
    if super::selection_text_d1n::has_live_ranges(scope, global) {
        let old_p_opt = if nnid.is_int32() {
            ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_parent_node", &[nnid]))
                .and_then(|v| v.int32_value(scope))
                .filter(|&pid| pid >= 0)
                .and_then(|pid| {
                    let pv = v8::Integer::new(scope, pid);
                    Local::<v8::Object>::try_from(wrap_node(scope, global, pv.into())).ok()
                })
        } else {
            get_prop(scope, n_o, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        };
        let this_has_ranges = super::domcore_node_d2::nid_i32(scope, this).is_some_and(|pid| {
            super::selection_text_d1n::has_live_ranges_for_nid(scope, global, pid)
        });
        if old_p_opt.is_some() || this_has_ranges {
            let mut ins_idx = if this_has_ranges {
                super::range_d1n::rng_node_index(scope, global, ref_o)
            } else {
                0
            };
            if let Some(old_p) = old_p_opt {
                let old_idx = super::range_d1n::rng_node_index(scope, global, n_o);
                super::selection_text_d1n::adjust_ranges_for_pre_remove(
                    scope,
                    global,
                    old_p,
                    n_o,
                    Some(old_idx),
                );
                if this_has_ranges && old_p.strict_equals(this.into()) && old_idx < ins_idx {
                    ins_idx -= 1;
                }
            }
            if this_has_ranges {
                super::selection_text_d1n::adjust_ranges_for_insert(
                    scope, global, this, ins_idx, 1,
                );
            }
        }
    }
    let hint = nnid.int32_value(scope).map(|id| (id, n_o));
    let is_batch = batch.boolean_value(scope);
    let Some(scan_v) =
        super::dom_tokens_life_d1g::run_scan_op(scope, global, 1, nnid, rnid, is_batch, hint)
    else {
        return;
    };
    post_insert_scan_reactions_ex(scope, global, sr_arr, n_v, scan_v, n_is_elem);
    rv.set(n_v);
}

pub(super) unsafe extern "C" fn cb_node_contains(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let o_v = args.get(0);
    if o_v.strict_equals(this.into()) {
        rv.set_bool(true);
        return;
    }
    let Ok(o) = Local::<v8::Object>::try_from(o_v) else {
        rv.set_bool(false);
        return;
    };
    let global = scope.get_current_context().global(scope);
    if is_iframe_doc_obj(scope, this) {
        if get_prop(scope, this, "_doctype").is_some_and(|d| d.strict_equals(o_v)) {
            rv.set_bool(true);
            return;
        }
        let hit = get_prop(scope, this, "_root")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|root| {
                root.strict_equals(o_v)
                    || call_method(scope, root, "contains", &[o_v])
                        .is_some_and(|v| v.boolean_value(scope))
            });
        rv.set_bool(hit);
        return;
    }
    let a1 = nid_val(scope, this);
    let a2 = nid_val(scope, o);
    let Some(res) = dom_checked(scope, global, "contains", a1, Some(a2)) else {
        return;
    };
    let ok = res
        .to_string(scope)
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "true");
    rv.set_bool(ok);
}

pub(super) unsafe extern "C" fn cb_node_has_child_nodes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let a1 = nid_val(scope, args.this());
    let Some(res) = dom_checked(scope, global, "has_child_nodes", a1, None) else {
        return;
    };
    let ok = res
        .to_string(scope)
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "true");
    rv.set_bool(ok);
}

pub(super) unsafe extern "C" fn cb_node_clone_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let deep = args.get(0).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    let t = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if t == 1 {
        let a1 = nid_val(scope, this);
        let dv = v8_str(scope, if deep { "true" } else { "false" });
        let Some(cn_s) = dom_checked(scope, global, "clone_node", a1, Some(dv.into())) else {
            return;
        };
        let cn_num = cn_s.number_value(scope).unwrap_or(f64::NAN);
        let nv = v8::Number::new(scope, cn_num);
        let c = wrap_node(scope, global, nv.into());
        if c.boolean_value(scope) {
            if deep {
                if let Ok(dst_o) = Local::<v8::Object>::try_from(c) {
                    preserve_cdata_wrappers_in_clone(scope, global, this, dst_o);
                }
            }
            let bt = v8::Boolean::new(scope, true);
            let _ = call_global(scope, global, "__upgradeCustomElementsIn", &[c, bt.into()]);
        }
        rv.set(c);
        return;
    }
    let Some(root_v) = call_global(scope, global, "_shallowCloneNode", &[this.into()]) else {
        return;
    };
    if !deep || !root_v.boolean_value(scope) {
        rv.set(root_v);
        return;
    }
    let Ok(root_o) = Local::<v8::Object>::try_from(root_v) else {
        rv.set(root_v);
        return;
    };
    let mut stack: Vec<(Local<v8::Object>, Local<v8::Object>)> = vec![(this, root_o)];
    while let Some((src, dst)) = stack.pop() {
        let src_tpl = get_prop(scope, src, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "template");
        let dst_tpl = get_prop(scope, dst, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "template");
        if src_tpl && dst_tpl {
            if let (Some(sc), Some(dc)) = (
                get_prop(scope, src, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                get_prop(scope, dst, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) {
                if let Some(tk) = get_prop(scope, sc, "childNodes")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    for kid in collect_array_like(scope, tk) {
                        if let Some(co) =
                            call_global(scope, global, "_shallowCloneNode", &[kid.into()])
                                .filter(|v| v.boolean_value(scope))
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let _ = call_method(scope, dc, "appendChild", &[co.into()]);
                            stack.push((kid, co));
                        }
                    }
                }
            }
        }
        if let Some(kids) =
            get_prop(scope, src, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for kid in collect_array_like(scope, kids) {
                if let Some(co) = call_global(scope, global, "_shallowCloneNode", &[kid.into()])
                    .filter(|v| v.boolean_value(scope))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = call_method(scope, dst, "appendChild", &[co.into()]);
                    stack.push((kid, co));
                }
            }
        }
    }
    rv.set(root_o.into());
}

pub(super) unsafe extern "C" fn cb_node_compare_doc_pos(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let other_v = args.get(0);
    let Ok(other) = Local::<v8::Object>::try_from(other_v) else {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    };
    let this = args.this();
    let n1 = nid_val(scope, this);
    let n2 = nid_val(scope, other);
    if n1.strict_equals(n2) {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(r1_v) = dom_checked(scope, global, "node_root", n1, None) else {
        return;
    };
    let Some(r2_v) = dom_checked(scope, global, "node_root", n2, None) else {
        return;
    };
    let r1 = r1_v.number_value(scope).unwrap_or(f64::NAN);
    let r2 = r2_v.number_value(scope).unwrap_or(f64::NAN);
    if r1 != r2 {
        let f1 = n1.number_value(scope).unwrap_or(0.0);
        let f2 = n2.number_value(scope).unwrap_or(0.0);
        let dir = if f1 < f2 { 4 } else { 2 };
        rv.set(v8::Integer::new(scope, 1 | 32 | dir).into());
        return;
    }
    if call_method(scope, this, "contains", &[other_v]).is_some_and(|v| v.boolean_value(scope)) {
        rv.set(v8::Integer::new(scope, 16 | 4).into());
        return;
    }
    if get_prop(scope, other, "contains").is_some_and(|v| v.is_function())
        && call_method(scope, other, "contains", &[this.into()])
            .is_some_and(|v| v.boolean_value(scope))
    {
        rv.set(v8::Integer::new(scope, 8 | 2).into());
        return;
    }
    let Some(ord_v) = dom_checked(scope, global, "compare_order", n1, Some(n2)) else {
        return;
    };
    let ord = ord_v.number_value(scope).unwrap_or(0.0);
    rv.set(v8::Integer::new(scope, if ord < 0.0 { 4 } else { 2 }).into());
}

fn preserve_cdata_wrappers_in_clone(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    src_root: Local<'_, v8::Object>,
    dst_root: Local<'_, v8::Object>,
) {
    let Some(cdata_set) = get_prop(scope, global, "__diting_cdataNids")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    if cdata_set.size() == 0 {
        return;
    }
    let Some(cd_ctor) = get_prop(scope, global, "CDATASection")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let cache = get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok());
    let mint =
        get_prop(scope, global, "__diting_ctorMint").unwrap_or_else(|| v8::undefined(scope).into());
    let mut stack: Vec<(Local<v8::Object>, Local<v8::Object>)> = vec![(src_root, dst_root)];
    while let Some((src, dst)) = stack.pop() {
        let (Some(sk), Some(dk)) = (
            get_prop(scope, src, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            get_prop(scope, dst, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) else {
            continue;
        };
        let s_list = collect_array_like(scope, sk);
        let d_list = collect_array_like(scope, dk);
        for (sc, dc) in s_list.into_iter().zip(d_list) {
            let s_nid = nid_val(scope, sc);
            if cdata_set.has(scope, s_nid).unwrap_or(false) {
                let d_nid = nid_val(scope, dc);
                if let Some(cd) = cd_ctor.new_instance(scope, &[mint, d_nid]) {
                    if let Some(c) = cache {
                        let _ = c.set(scope, d_nid, cd.into());
                    }
                    let _ = cdata_set.add(scope, d_nid);
                }
            } else if get_prop(scope, sc, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
            {
                stack.push((sc, dc));
            }
        }
    }
}
