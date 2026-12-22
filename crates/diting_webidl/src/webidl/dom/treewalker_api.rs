//! Native WebIDL `TreeWalker`, `NodeIterator`, and `NodeFilter` (Phase C3b).
//! Replaces `platform/treewalker.impl.js`.

use crate::webidl::core::convert::{fail, illegal_invocation, unsigned_long};
use crate::webidl::core::v8_helpers::{rv_opt, set_istr};
use crate::webidl::core::v8_util::{
    as_fn, as_obj, istr, priv_get_arr, priv_get_obj, priv_set, webidl_cb,
};
use crate::webidl::core::value_families::{
    build_iface, define_method_on, is_instance_of_global, object_create, require_args, seal_iface,
};
use crate::webidl::finalize::finalize_core::{get_proto, obj_helpers};
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn};
use v8::{FunctionCallbackArguments, Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_tw_illegal_ctor, cb_tw_prop_get, cb_tw_current_set, cb_tw_parent_node,
    cb_tw_traverse_children, cb_tw_traverse_siblings, cb_tw_prev_node, cb_tw_next_node,
    cb_ni_prop_get, cb_ni_detach, cb_ni_traverse, cb_doc_create_tw, cb_doc_create_ni,
);

const SHOW_ALL: u32 = 0xFFFF_FFFF;
const PRIV_TW_STATE: &[u8] = b"diting#tw_state";
const PRIV_NI_STATE: &[u8] = b"diting#ni_state";

fn to_ushort(n: f64) -> u16 {
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    n.trunc().rem_euclid(65536.0) as u16
}

fn prop_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, name).unwrap();
    obj.get(scope, k.into()).and_then(as_obj)
}

fn call_dom_walk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    op: &str,
    root: Local<'s, v8::Object>,
    cur: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let effective_root = if crate::dom_wrapper::dom_node_nid(scope, root).is_some() {
        root
    } else {
        let iframe_root = prop_node(scope, root, "_root")?;
        // `_IframeDocument` has no own `_nid`; its documentElement (`_root`)
        // anchors the DomTree subtree.
        match op {
            "next_in_subtree" if cur.strict_equals(root.into()) => return Some(iframe_root),
            "next_after_subtree" if cur.strict_equals(root.into()) => return None,
            "prev_in_subtree" if cur.strict_equals(root.into()) => return None,
            "prev_in_subtree" if cur.strict_equals(iframe_root.into()) => return Some(root),
            _ => iframe_root,
        }
    };
    let rnid_i = crate::dom_wrapper::dom_node_nid(scope, effective_root)?;
    let cnid_i = crate::dom_wrapper::dom_node_nid(scope, cur)?;
    let num = crate::dom_direct::with_dom_tree_ref(scope, |h| match op {
        "next_in_subtree" => h.next_in_subtree(cnid_i, rnid_i),
        "next_after_subtree" => h.next_after_subtree(cnid_i, rnid_i),
        "prev_in_subtree" => h.prev_in_subtree(cnid_i, rnid_i),
        _ => -1,
    })?;
    if num < 0 {
        return None;
    }
    let num_v: Local<v8::Value> = v8::Integer::new(scope, num).into();
    let wrapped = super::domcore_node::wrap_node(scope, global, num_v);
    as_obj(wrapped)
}

/// Filter verdict per WHATWG DOM §6 ("filter"): returns the WebIDL `unsigned short`
/// (`1` = FILTER_ACCEPT, `2` = FILTER_REJECT, `3` = FILTER_SKIP, or any other `u16`
/// such as `0` when the callback returns `false`).
/// Returns `None` if an exception was thrown (including `InvalidStateError` for
/// recursive invocation or `TypeError` when `acceptNode` is missing/non-callable).
fn node_verdict(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<v8::Object>,
    node: Local<v8::Object>,
) -> Option<u16> {
    let act_k = istr(scope, b"_active");
    let ifk = istr(scope, b"_inFlight");
    let fl = v8::Boolean::new(scope, false);
    if state
        .get(scope, act_k.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        let _ = state.set(scope, ifk.into(), fl.into());
        crate::webidl::core::convert::throw_dom_exception(
            scope,
            "The iterator is already active.",
            "InvalidStateError",
        );
        return None;
    }
    let ntk = istr(scope, b"nodeType");
    let nt = node.get(scope, ntk.into())?.uint32_value(scope)?;
    let wtk = istr(scope, b"whatToShow");
    let wts = state
        .get(scope, wtk.into())?
        .uint32_value(scope)
        .unwrap_or(SHOW_ALL);
    if !(1..=32).contains(&nt) || ((wts >> (nt - 1)) & 1) == 0 {
        return Some(3);
    }
    let fk = istr(scope, b"filter");
    let filter = state.get(scope, fk.into())?;
    if filter.is_null_or_undefined() {
        return Some(1);
    }
    let global = scope.get_current_context().global(scope);
    let mut cb_ctx: Option<Local<v8::Context>> = None;
    if let Some(fo) = as_obj(filter) {
        if let Some(cw) =
            crate::webidl::iframe::iframe_context::object_iframe_win(scope, global, fo)
        {
            if !crate::webidl::dom::events_handlers::iframe_win_is_fully_active(scope, global, cw) {
                let _ = state.set(scope, ifk.into(), fl.into());
                crate::webidl::core::convert::throw_type_error(
                    scope,
                    "Cannot invoke NodeFilter from a detached browsing context",
                );
                return None;
            }
        }
        cb_ctx = crate::webidl::iframe::iframe_context::object_realm_context(scope, global, fo)
            .filter(|c| *c != scope.get_current_context());
    }
    let tr = v8::Boolean::new(scope, true);
    let _ = state.set(scope, act_k.into(), tr.into());
    let (res_opt, caught_exc): (Option<f64>, Option<v8::Global<v8::Value>>) =
        if let Some(ctx) = cb_ctx {
            v8::scope!(let hs, scope);
            let cs = &mut v8::ContextScope::new(hs, ctx);
            v8::tc_scope!(let tc, cs);
            let call_res: Option<Local<v8::Value>> = if let Some(f) = as_fn(filter) {
                let undef: Local<v8::Value> = v8::undefined(tc).into();
                f.call(tc, undef, &[node.into()])
            } else if let Some(fo) = as_obj(filter) {
                let ak = istr(tc, b"acceptNode");
                match fo.get(tc, ak.into()) {
                    None => None,
                    Some(av) => {
                        if let Some(af) = as_fn(av) {
                            af.call(tc, fo.into(), &[node.into()])
                        } else {
                            crate::webidl::core::convert::throw_type_error(
                                tc,
                                "NodeFilter object does not have a callable acceptNode property",
                            );
                            None
                        }
                    }
                }
            } else {
                crate::webidl::core::convert::throw_type_error(
                    tc,
                    "NodeFilter is not an object or function",
                );
                None
            };
            let num = call_res.and_then(|v| v.number_value(tc));
            if tc.has_caught() {
                let ex = tc.exception().map(|e| v8::Global::new(tc, e));
                tc.reset();
                (None, ex)
            } else {
                (num, None)
            }
        } else {
            v8::tc_scope!(let tc, scope);
            let call_res: Option<Local<v8::Value>> = if let Some(f) = as_fn(filter) {
                let undef: Local<v8::Value> = v8::undefined(tc).into();
                f.call(tc, undef, &[node.into()])
            } else if let Some(fo) = as_obj(filter) {
                let ak = istr(tc, b"acceptNode");
                match fo.get(tc, ak.into()) {
                    None => None,
                    Some(av) => {
                        if let Some(af) = as_fn(av) {
                            af.call(tc, fo.into(), &[node.into()])
                        } else {
                            crate::webidl::core::convert::throw_type_error(
                                tc,
                                "NodeFilter object does not have a callable acceptNode property",
                            );
                            None
                        }
                    }
                }
            } else {
                crate::webidl::core::convert::throw_type_error(
                    tc,
                    "NodeFilter is not an object or function",
                );
                None
            };
            let num = call_res.and_then(|v| v.number_value(tc));
            if tc.has_caught() {
                let ex = tc.exception().map(|e| v8::Global::new(tc, e));
                tc.reset();
                (None, ex)
            } else {
                (num, None)
            }
        };
    let _ = state.set(scope, act_k.into(), fl.into());
    if let Some(ex_g) = caught_exc {
        let _ = state.set(scope, ifk.into(), fl.into());
        let ex = Local::new(scope, &ex_g);
        scope.throw_exception(ex);
        return None;
    }
    let n = res_opt?;
    Some(to_ushort(n))
}

webidl_cb!(fn cb_tw_illegal_ctor(scope, args) {
    let name = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "TreeWalker"
    } else {
        "NodeIterator"
    };
    fail(
        scope,
        "Illegal constructor",
        Some(&format!("Failed to construct '{name}'")),
    );
});

const TW_PROPS: &[&str] = &["root", "whatToShow", "filter", "currentNode"];
const NI_PROPS: &[&str] = &[
    "root",
    "referenceNode",
    "pointerBeforeReferenceNode",
    "whatToShow",
    "filter",
];

webidl_cb!(fn cb_tw_prop_get(scope, args, mut rv) {
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let Some(&prop) = TW_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_TW_STATE) else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, prop).unwrap();
    rv_opt(&mut rv, st.get(scope, k.into()));
});

webidl_cb!(fn cb_tw_current_set(scope, args) {
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_TW_STATE) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let v = args.get(0);
    if !is_instance_of_global(scope, global, v, "Node") {
        fail(
            scope,
            "Failed to convert value to 'Node'.",
            Some("Failed to set the 'currentNode' property on 'TreeWalker'"),
        );
        return;
    }
    set_istr(scope, st, b"currentNode", v);
});

webidl_cb!(fn cb_tw_parent_node(scope, args, mut rv) {
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_TW_STATE) else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(mut node)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "currentNode"),
    ) else {
        rv.set_null();
        return;
    };
    const MAX_TW_STEPS: usize = 262_144;
    let mut steps = 0usize;
    while !node.strict_equals(root.into()) {
        if steps >= MAX_TW_STEPS || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        let Some(parent) = prop_node(scope, node, "parentNode") else {
            break;
        };
        node = parent;
        let Some(v) = node_verdict(scope, st, node) else {
            return;
        };
        if v == 1 {
            set_istr(scope, st, b"currentNode", node.into());
            rv.set(node.into());
            return;
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_tw_traverse_children(scope, args, mut rv) {
    let is_first = args.data().int32_value(scope).unwrap_or(0) == 0;
    let (edge, step) = if is_first {
        ("firstChild", "nextSibling")
    } else {
        ("lastChild", "previousSibling")
    };
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_TW_STATE) else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(cur)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "currentNode"),
    ) else {
        rv.set_null();
        return;
    };
    let mut node_opt = prop_node(scope, cur, edge);
    let mut steps = 0usize;
    while let Some(mut node) = node_opt {
        if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        let Some(v) = node_verdict(scope, st, node) else {
            return;
        };
        if v == 1 {
            set_istr(scope, st, b"currentNode", node.into());
            rv.set(node.into());
            return;
        }
        if v == 3 {
            if let Some(child) = prop_node(scope, node, edge) {
                node_opt = Some(child);
                continue;
            }
        }
        node_opt = loop {
            if let Some(sib) = prop_node(scope, node, step) {
                break Some(sib);
            }
            let Some(parent) = prop_node(scope, node, "parentNode") else {
                rv.set_null();
                return;
            };
            if parent.strict_equals(root.into()) || parent.strict_equals(cur.into()) {
                rv.set_null();
                return;
            }
            node = parent;
        };
    }
    rv.set_null();
});

webidl_cb!(fn cb_tw_traverse_siblings(scope, args, mut rv) {
    let is_next = args.data().int32_value(scope).unwrap_or(0) == 1;
    let (edge, step) = if is_next {
        ("firstChild", "nextSibling")
    } else {
        ("lastChild", "previousSibling")
    };
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_TW_STATE) else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(mut node)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "currentNode"),
    ) else {
        rv.set_null();
        return;
    };
    if node.strict_equals(root.into()) {
        rv.set_null();
        return;
    }
    let mut steps = 0usize;
    loop {
        if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            rv.set_null();
            return;
        }
        steps += 1;
        let mut sibling = prop_node(scope, node, step);
        while let Some(sib) = sibling {
            if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
                rv.set_null();
                return;
            }
            steps += 1;
            node = sib;
            let Some(v) = node_verdict(scope, st, node) else {
                return;
            };
            if v == 1 {
                set_istr(scope, st, b"currentNode", node.into());
                rv.set(node.into());
                return;
            }
            sibling = prop_node(scope, node, edge);
            if v == 2 || sibling.is_none() {
                sibling = prop_node(scope, node, step);
            }
        }
        let Some(parent) = prop_node(scope, node, "parentNode") else {
            rv.set_null();
            return;
        };
        node = parent;
        if node.strict_equals(root.into()) {
            rv.set_null();
            return;
        }
        let Some(v) = node_verdict(scope, st, node) else {
            return;
        };
        if v == 1 {
            rv.set_null();
            return;
        }
    }
});

webidl_cb!(fn cb_tw_prev_node(scope, args, mut rv) {
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_TW_STATE) else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(mut node)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "currentNode"),
    ) else {
        rv.set_null();
        return;
    };
    let mut steps = 0usize;
    while !node.strict_equals(root.into()) {
        if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        let mut sibling = prop_node(scope, node, "previousSibling");
        while let Some(sib) = sibling {
            if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
                rv.set_null();
                return;
            }
            steps += 1;
            node = sib;
            let Some(mut v) = node_verdict(scope, st, node) else {
                return;
            };
            while v != 2 {
                if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
                    rv.set_null();
                    return;
                }
                steps += 1;
                let Some(last) = prop_node(scope, node, "lastChild") else {
                    break;
                };
                node = last;
                let Some(nv) = node_verdict(scope, st, node) else {
                    return;
                };
                v = nv;
            }
            if v == 1 {
                set_istr(scope, st, b"currentNode", node.into());
                rv.set(node.into());
                return;
            }
            sibling = prop_node(scope, node, "previousSibling");
        }
        if node.strict_equals(root.into()) {
            rv.set_null();
            return;
        }
        let Some(parent) = prop_node(scope, node, "parentNode") else {
            rv.set_null();
            return;
        };
        node = parent;
        let Some(v) = node_verdict(scope, st, node) else {
            return;
        };
        if v == 1 {
            set_istr(scope, st, b"currentNode", node.into());
            rv.set(node.into());
            return;
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_tw_next_node(scope, args, mut rv) {
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_TW_STATE) else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(cur)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "currentNode"),
    ) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let mut node_opt = call_dom_walk(scope, global, "next_in_subtree", root, cur);
    let mut steps = 0usize;
    while let Some(node) = node_opt {
        if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        let Some(v) = node_verdict(scope, st, node) else {
            return;
        };
        if v == 1 {
            set_istr(scope, st, b"currentNode", node.into());
            rv.set(node.into());
            return;
        }
        let op = if v == 2 {
            "next_after_subtree"
        } else {
            "next_in_subtree"
        };
        node_opt = call_dom_walk(scope, global, op, root, node);
    }
    rv.set_null();
});

// ---------------------------------------------------------------------------
// NodeIterator
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_ni_prop_get(scope, args, mut rv) {
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let Some(&prop) = NI_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_NI_STATE) else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, prop).unwrap();
    rv_opt(&mut rv, st.get(scope, k.into()));
});

webidl_cb!(fn cb_ni_detach(scope, args) {
    if priv_get_obj(scope, args.this(), PRIV_NI_STATE).is_none() {
        illegal_invocation(scope);
    }
});

webidl_cb!(fn cb_ni_traverse(scope, args, mut rv) {
    let forward = args.data().int32_value(scope).unwrap_or(0) == 1;
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_NI_STATE) else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(mut node)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "referenceNode"),
    ) else {
        rv.set_null();
        return;
    };
    let bk = istr(scope, b"pointerBeforeReferenceNode");
    let rk = istr(scope, b"referenceNode");
    let cnk = istr(scope, b"_candNode");
    let cbk = istr(scope, b"_candBefore");
    let ifk = istr(scope, b"_inFlight");
    let mut before = st
        .get(scope, bk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    let global = scope.get_current_context().global(scope);
    let fl = v8::Boolean::new(scope, false);
    let tr = v8::Boolean::new(scope, true);
    let accepted_node;
    loop {
        if forward == before {
            before = !before;
        } else {
            let op = if forward {
                "next_in_subtree"
            } else {
                "prev_in_subtree"
            };
            let Some(next) = call_dom_walk(scope, global, op, root, node) else {
                let _ = st.set(scope, ifk.into(), fl.into());
                rv.set_null();
                return;
            };
            node = next;
        }
        let _ = st.set(scope, cnk.into(), node.into());
        let _ = st.set(scope, cbk.into(), v8::Boolean::new(scope, before).into());
        let _ = st.set(scope, ifk.into(), tr.into());
        let Some(v) = node_verdict(scope, st, node) else {
            return;
        };
        let cand_node = prop_node(scope, st, "_candNode").unwrap_or(node);
        let cand_before = st
            .get(scope, cbk.into())
            .map(|x| x.boolean_value(scope))
            .unwrap_or(before);
        if v == 1 {
            accepted_node = node;
            node = cand_node;
            before = cand_before;
            break;
        }
        node = cand_node;
        before = cand_before;
    }
    let _ = st.set(scope, ifk.into(), fl.into());
    let _ = st.set(scope, rk.into(), node.into());
    let _ = st.set(scope, bk.into(), v8::Boolean::new(scope, before).into());
    rv.set(accepted_node.into());
});

// ---------------------------------------------------------------------------
// Document.prototype.{createTreeWalker, createNodeIterator}
// ---------------------------------------------------------------------------

fn parse_create_args<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &FunctionCallbackArguments<'s>,
    fn_name: &str,
) -> Option<(Local<'s, v8::Value>, u32, Local<'s, v8::Value>)> {
    let pre = format!("Failed to execute '{fn_name}' on 'Document'");
    if !require_args(scope, args.length(), 1, &pre) {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let root = args.get(0);
    if !is_instance_of_global(scope, global, root, "Node") {
        fail(scope, "parameter 1 is not of type 'Node'.", Some(&pre));
        return None;
    }
    let wts = if args.length() < 2 || args.get(1).is_undefined() {
        SHOW_ALL
    } else {
        unsigned_long(scope, args.get(1), &pre)? as u32
    };
    let filter_raw = args.get(2);
    let filter: Local<v8::Value> = if filter_raw.is_null_or_undefined() {
        v8::null(scope).into()
    } else if filter_raw.is_object() || filter_raw.is_function() {
        filter_raw
    } else {
        fail(scope, "parameter 3 is not of type 'Object'.", Some(&pre));
        return None;
    };
    Some((root, wts, filter))
}

webidl_cb!(fn cb_doc_create_tw(scope, args, mut rv) -> Option<()> {
    let (root, wts, filter) = parse_create_args(scope, &args, "createTreeWalker")?;
    let global = scope.get_current_context().global(scope);
    let tp = priv_get_obj(scope, global, b"diting#s:tw_proto")?;
    let w = object_create(scope, tp)?;
    let st = v8::Object::new(scope);
    let pairs: [(&str, Local<v8::Value>); 4] = [
        ("root", root),
        ("currentNode", root),
        (
            "whatToShow",
            v8::Integer::new_from_unsigned(scope, wts).into(),
        ),
        ("filter", filter),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, ks.into(), v);
    }
    priv_set(scope, w, PRIV_TW_STATE, st.into());
    rv.set(w.into());
});

webidl_cb!(fn cb_doc_create_ni(scope, args, mut rv) -> Option<()> {
    let (root, wts, filter) = parse_create_args(scope, &args, "createNodeIterator")?;
    let global = scope.get_current_context().global(scope);
    let np = priv_get_obj(scope, global, b"diting#s:ni_proto")?;
    let it = object_create(scope, np)?;
    let st = v8::Object::new(scope);
    let pairs: [(&str, Local<v8::Value>); 5] = [
        ("root", root),
        ("referenceNode", root),
        (
            "pointerBeforeReferenceNode",
            v8::Boolean::new(scope, true).into(),
        ),
        (
            "whatToShow",
            v8::Integer::new_from_unsigned(scope, wts).into(),
        ),
        ("filter", filter),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, ks.into(), v);
    }
    priv_set(scope, it, PRIV_NI_STATE, st.into());
    // Register live NodeIterator state via WeakRef for WHATWG DOM §6.1 pre-removing steps.
    let global = scope.get_current_context().global(scope);
    let list = priv_get_arr(scope, global, b"diting#g:activeNodeIters")
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            priv_set(scope, global, b"diting#g:activeNodeIters", a.into());
            a
        });
    let wr_k = istr(scope, b"WeakRef");
    let entry: Local<v8::Value> = global
        .get(scope, wr_k.into())
        .and_then(as_fn)
        .and_then(|wr| wr.new_instance(scope, &[st.into()]))
        .map(Into::into)
        .unwrap_or_else(|| st.into());
    let len = list.length();
    list.set_index(scope, len, entry);
    rv.set(it.into());
});

fn node_is_inclusive_ancestor(
    scope: &mut v8::PinScope<'_, '_>,
    anc: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    if anc.strict_equals(node.into()) {
        return true;
    }
    let ck = istr(scope, b"contains");
    anc.get(scope, ck.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, anc.into(), &[node.into()]))
        .is_some_and(|v| v.boolean_value(scope))
}

fn adjust_iter_pair(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    removed: Local<'_, v8::Object>,
    node_key: &str,
    before_key: &str,
) {
    let Some(ref_node) = prop_node(scope, st, node_key) else {
        return;
    };
    if !node_is_inclusive_ancestor(scope, removed, ref_node) {
        return;
    }
    let rk = v8::String::new(scope, node_key).unwrap();
    let bk = v8::String::new(scope, before_key).unwrap();
    let before = st
        .get(scope, bk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if before {
        // Find first node following the last inclusive descendant of `removed` within `root`.
        let mut cur = removed;
        let mut next_opt: Option<Local<v8::Object>> = None;
        for _ in 0..4096 {
            if let Some(sib) = prop_node(scope, cur, "nextSibling") {
                next_opt = Some(sib);
                break;
            }
            let Some(p) = prop_node(scope, cur, "parentNode") else {
                break;
            };
            if p.strict_equals(root.into()) {
                break;
            }
            cur = p;
        }
        if let Some(next) = next_opt {
            let _ = st.set(scope, rk.into(), next.into());
            return;
        }
        let _ = st.set(scope, bk.into(), v8::Boolean::new(scope, false).into());
    }
    // `before` is false (or fell through when no following node existed):
    // move referenceNode to previousSibling's last inclusive descendant, or parentNode.
    let new_ref = if let Some(mut prev) = prop_node(scope, removed, "previousSibling") {
        for _ in 0..4096 {
            let Some(lc) = prop_node(scope, prev, "lastChild") else {
                break;
            };
            prev = lc;
        }
        Some(prev)
    } else {
        prop_node(scope, removed, "parentNode")
    };
    if let Some(nr) = new_ref {
        let _ = st.set(scope, rk.into(), nr.into());
    }
}

/// WHATWG DOM §6.1 NodeIterator pre-removing steps: adjust `referenceNode`
/// and `pointerBeforeReferenceNode` (plus any in-flight traversal candidate)
/// for any live iterator whose target node is an inclusive descendant of
/// `removed` (while `removed` is a strict descendant of `root`).
pub(crate) fn pre_remove_node_iterators(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    removed: Local<'_, v8::Object>,
) {
    let Some(list) = priv_get_arr(scope, global, b"diting#g:activeNodeIters") else {
        return;
    };
    let len = list.length();
    if len == 0 {
        return;
    }
    let deref_k = istr(scope, b"deref");
    let ifk = istr(scope, b"_inFlight");
    let mut alive: Vec<Local<v8::Value>> = Vec::with_capacity(len as usize);
    let mut pruned = false;
    for i in 0..len {
        let Some(entry) = list.get_index(scope, i) else {
            continue;
        };
        let Some(eo) = as_obj(entry) else {
            pruned = true;
            continue;
        };
        let st_opt = if let Some(df) = eo.get(scope, deref_k.into()).and_then(as_fn) {
            df.call(scope, eo.into(), &[]).and_then(as_obj)
        } else {
            Some(eo)
        };
        let Some(st) = st_opt else {
            pruned = true;
            continue;
        };
        alive.push(entry);
        let Some(root) = prop_node(scope, st, "root") else {
            continue;
        };
        if removed.strict_equals(root.into()) || !node_is_inclusive_ancestor(scope, root, removed) {
            continue;
        }
        adjust_iter_pair(
            scope,
            st,
            root,
            removed,
            "referenceNode",
            "pointerBeforeReferenceNode",
        );
        if st
            .get(scope, ifk.into())
            .is_some_and(|v| v.boolean_value(scope))
        {
            adjust_iter_pair(scope, st, root, removed, "_candNode", "_candBefore");
        }
    }
    if pruned {
        let fresh = v8::Array::new(scope, alive.len() as i32);
        for (idx, item) in alive.into_iter().enumerate() {
            fresh.set_index(scope, idx as u32, item);
        }
        priv_set(scope, global, b"diting#g:activeNodeIters", fresh.into());
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

#[rustfmt::skip]
const NODE_FILTER_CONSTS: &[&str] = &[
    "FILTER_ACCEPT", "FILTER_REJECT", "FILTER_SKIP", "SHOW_ALL", "SHOW_ELEMENT",
    "SHOW_ATTRIBUTE", "SHOW_TEXT", "SHOW_CDATA_SECTION", "SHOW_ENTITY_REFERENCE", "SHOW_ENTITY",
    "SHOW_PROCESSING_INSTRUCTION", "SHOW_COMMENT", "SHOW_DOCUMENT", "SHOW_DOCUMENT_TYPE",
    "SHOW_DOCUMENT_FRAGMENT", "SHOW_NOTATION",
];

pub fn install_treewalker_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };

    // --- TreeWalker ---
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let tw_proto = build_iface(
        scope,
        global,
        "TreeWalker",
        0,
        cb_tw_illegal_ctor,
        Some(zero),
    )
    .map(|(ctor_obj, tp)| {
        for (i, &prop) in TW_PROPS.iter().enumerate() {
            let iv: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
            let gf = make_native_fn(scope, cb_tw_prop_get, &format!("get {prop}"), 0, Some(iv));
            let sf = if prop == "currentNode" {
                make_native_fn(scope, cb_tw_current_set, "set currentNode", 1, None)
            } else {
                None
            };
            let fk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
            define_accessor(scope, &h, tp, fk, gf, sf, true, true);
        }
        define_method_on(scope, tp, "parentNode", 0, cb_tw_parent_node, None);
        for (name, flag) in [("firstChild", 0), ("lastChild", 1)] {
            let fv: Local<v8::Value> = v8::Integer::new(scope, flag).into();
            define_method_on(scope, tp, name, 0, cb_tw_traverse_children, Some(fv));
        }
        for (name, flag) in [("previousSibling", 0), ("nextSibling", 1)] {
            let fv: Local<v8::Value> = v8::Integer::new(scope, flag).into();
            define_method_on(scope, tp, name, 0, cb_tw_traverse_siblings, Some(fv));
        }
        define_method_on(scope, tp, "previousNode", 0, cb_tw_prev_node, None);
        define_method_on(scope, tp, "nextNode", 0, cb_tw_next_node, None);
        seal_iface(scope, ctor_obj, tp);
        tp
    });

    // --- NodeIterator ---
    let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    let ni_proto = build_iface(
        scope,
        global,
        "NodeIterator",
        0,
        cb_tw_illegal_ctor,
        Some(one),
    )
    .map(|(ctor_obj, np)| {
        for (i, &prop) in NI_PROPS.iter().enumerate() {
            let iv: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
            if let Some(gf) =
                make_native_fn(scope, cb_ni_prop_get, &format!("get {prop}"), 0, Some(iv))
            {
                let fk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
                define_accessor(scope, &h, np, fk, Some(gf), None, true, true);
            }
        }
        define_method_on(scope, np, "detach", 0, cb_ni_detach, None);
        for (name, flag) in [("nextNode", 1), ("previousNode", 0)] {
            let fv: Local<v8::Value> = v8::Integer::new(scope, flag).into();
            define_method_on(scope, np, name, 0, cb_ni_traverse, Some(fv));
        }
        seal_iface(scope, ctor_obj, np);
        np
    });

    // --- Document factories ---
    if let Some((_, doc_proto)) = get_proto(scope, global, "Document") {
        if let Some(tp) = tw_proto {
            priv_set(scope, global, b"diting#s:tw_proto", tp.into());
            define_method_on(
                scope,
                doc_proto,
                "createTreeWalker",
                1,
                cb_doc_create_tw,
                None,
            );
        }
        if let Some(np) = ni_proto {
            priv_set(scope, global, b"diting#s:ni_proto", np.into());
            define_method_on(
                scope,
                doc_proto,
                "createNodeIterator",
                1,
                cb_doc_create_ni,
                None,
            );
        }
    }

    // --- NodeFilter callback interface function (no `.prototype`, non-constructible) ---
    let nfk = istr(scope, b"NodeFilter");
    let old_nf = global.get(scope, nfk.into()).and_then(as_obj);
    if let Some(nf_fn) = make_native_fn(
        scope,
        crate::webidl::core::v8_util::cb_noop,
        "NodeFilter",
        0,
        None,
    ) {
        let nf_obj: Local<v8::Object> = nf_fn.into();
        if let Some(prev) = old_nf {
            for &k in NODE_FILTER_CONSTS {
                let ks = v8::String::new(scope, k).unwrap();
                if let Some(v) = prev.get(scope, ks.into()) {
                    if v.is_number() {
                        let _ = nf_obj.define_own_property(
                            scope,
                            ks.into(),
                            v,
                            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
                        );
                    }
                }
            }
        }
        let _ = global.define_own_property(
            scope,
            nfk.into(),
            nf_obj.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }
}
