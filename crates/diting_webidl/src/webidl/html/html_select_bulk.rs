//! Fast pure-Rust `<select>` option bulk operations (`HTMLOptionsCollection.length`,
//! large-select `ask for a reset`) avoiding O(N²) V8 wrapper allocation when
//! `options.length = 100000`.

use diting_dom::{DomTree, NodeId};
use v8::Local;

use crate::webidl::core::v8_util::as_obj;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

pub(crate) fn select_option_nids_tree(tree: &DomTree, sel_nid: i32) -> Vec<i32> {
    fn walk(
        tree: &DomTree,
        parent: NodeId,
        in_optgroup: bool,
        depth: usize,
        out: &mut Vec<i32>,
        guard: &mut usize,
    ) {
        if depth >= 128 {
            return;
        }
        let mut cur = tree.with_node(parent, |n| n.first_child).flatten();
        while let Some(cid) = cur {
            *guard += 1;
            if *guard > 300_000 {
                break;
            }
            let (next, kind) = tree
                .with_node(cid, |n| {
                    let k = match n.as_element() {
                        Some(e) if e.ns.as_str() == "http://www.w3.org/1999/xhtml" => {
                            match e.local.as_str() {
                                "option" => 1u8,
                                "optgroup" => 2u8,
                                "select" | "hr" => 3u8,
                                _ => 4u8,
                            }
                        }
                        Some(_) => 4u8,
                        None => 0u8,
                    };
                    (n.next_sibling, k)
                })
                .unwrap_or((None, 0));
            match kind {
                1 => out.push(cid.raw() as i32),
                2 if !in_optgroup => walk(tree, cid, true, depth + 1, out, guard),
                4 => walk(tree, cid, in_optgroup, depth + 1, out, guard),
                _ => {}
            }
            cur = next;
        }
    }
    let mut out = Vec::new();
    if sel_nid < 0 {
        return out;
    }
    let mut guard = 0usize;
    walk(
        tree,
        NodeId::new(sel_nid as u32),
        false,
        0,
        &mut out,
        &mut guard,
    );
    out
}

pub(crate) fn bulk_append_empty_options_tree(
    tree: &DomTree,
    sel_nid: i32,
    count: u32,
) -> Option<bool> {
    if sel_nid < 0 || count == 0 {
        return None;
    }
    let pid = NodeId::new(sel_nid as u32);
    let conn = tree.is_connected(pid);
    let dd = crate::dom_direct::DirectDom(tree);
    for _ in 0..count {
        let oid = dd.create_element("option", "http://www.w3.org/1999/xhtml");
        if oid >= 0 {
            tree.append_child(pid, NodeId::new(oid as u32));
        }
    }
    Some(conn)
}

pub(crate) fn bulk_remove_nodes_tree(tree: &DomTree, nids: &[i32]) -> Option<bool> {
    if nids.is_empty() {
        return None;
    }
    let mut any_conn = false;
    for &nid in nids {
        if nid < 0 {
            continue;
        }
        let id = NodeId::new(nid as u32);
        if tree.is_connected(id) {
            any_conn = true;
        }
        if tree.with_node(id, |n| n.parent).flatten().is_some() {
            tree.remove_child(id);
        }
    }
    Some(any_conn)
}

/// Fast path for `select_ask_for_reset` when a `<select>` holds >256 options:
/// scans native `DomTree` nodes and wraps only options carrying `selected`,
/// live checked state, or an existing V8 wrapper. Returns `true` if handled.
pub(crate) fn try_select_ask_for_reset_large(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    select_el: Local<'_, v8::Object>,
    display_size: u32,
) -> bool {
    let Some(sel_nid) = crate::dom_wrapper::dom_node_nid(scope, select_el) else {
        return false;
    };
    let Some((cand_nids, first_en_nid)) = crate::dom_direct::with_dom_tree_ref(scope, |d| {
        let nids = select_option_nids_tree(d.tree(), sel_nid);
        if nids.len() <= 256 {
            return None;
        }
        let mut cands = Vec::new();
        let mut first_en = None;
        for &oid in &nids {
            if first_en.is_none() && d.get_attribute(oid, "disabled").is_none() {
                first_en = Some(oid);
            }
            if d.get_attribute(oid, "selected").is_some()
                || d.get_live_checked(oid) >= 0
                || crate::dom_wrapper::wrapper_is_live(scope, oid)
            {
                cands.push(oid);
            }
        }
        Some((cands, first_en))
    })
    .flatten() else {
        return false;
    };
    let mut sel: Vec<Local<v8::Object>> = Vec::new();
    for oid in cand_nids {
        if let Some(o) = as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
            scope, global, oid,
        )) {
            let is_sel = if let Some(s) = get_prop(scope, o, "_selected") {
                if !s.is_undefined() {
                    s.boolean_value(scope)
                } else if let Some(is) = get_prop(scope, o, "_initSelected") {
                    if !is.is_undefined() {
                        is.boolean_value(scope)
                    } else {
                        let sk = v8_str(scope, "selected");
                        call_method(scope, o, "hasAttribute", &[sk.into()])
                            .is_some_and(|v| v.boolean_value(scope))
                    }
                } else {
                    let sk = v8_str(scope, "selected");
                    call_method(scope, o, "hasAttribute", &[sk.into()])
                        .is_some_and(|v| v.boolean_value(scope))
                }
            } else {
                let sk = v8_str(scope, "selected");
                call_method(scope, o, "hasAttribute", &[sk.into()])
                    .is_some_and(|v| v.boolean_value(scope))
            };
            if is_sel {
                sel.push(o);
            }
        }
    }
    if sel.len() > 1 {
        let sk = v8_str(scope, "_selected");
        let fl = v8::Boolean::new(scope, false);
        for &o in &sel[..sel.len() - 1] {
            let _ = call_global(scope, global, "__def", &[o.into(), sk.into(), fl.into()]);
            if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, o) {
                crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                    d.set_live_checked(nid, false)
                });
            }
        }
    } else if sel.is_empty() && display_size <= 1 {
        if let Some(fid) = first_en_nid {
            if let Some(first_en) = as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                scope, global, fid,
            )) {
                let tr = v8::Boolean::new(scope, true);
                let sk = v8_str(scope, "_selected");
                let _ = call_global(
                    scope,
                    global,
                    "__def",
                    &[first_en.into(), sk.into(), tr.into()],
                );
                crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                    d.set_live_checked(fid, true)
                });
            }
        }
    }
    let _ = call_global(scope, global, "_mirrorSelectLabel", &[select_el.into()]);
    crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
    true
}
