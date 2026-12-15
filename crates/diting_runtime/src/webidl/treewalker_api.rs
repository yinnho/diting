//! Native WebIDL `TreeWalker`, `NodeIterator`, and `NodeFilter` (Phase C3b).
//! Replaces `platform/treewalker.impl.js`.

use super::convert::{fail, illegal_invocation, unsigned_long};
use super::finalize::{get_proto, obj_helpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::value_families::{
    build_iface, define_method_on, is_instance_of_global, object_create, require_args, seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn treewalker_external_refs() -> [RawCb; 14] {
    [
        cb_tw_illegal_ctor,
        cb_tw_prop_get,
        cb_tw_current_set,
        cb_tw_parent_node,
        cb_tw_traverse_children,
        cb_tw_traverse_siblings,
        cb_tw_prev_node,
        cb_tw_next_node,
        cb_ni_prop_get,
        cb_ni_detach,
        cb_ni_traverse,
        cb_doc_create_tw,
        cb_doc_create_ni,
        cb_nodefilter_noop,
    ]
}

unsafe extern "C" fn cb_nodefilter_noop(_info: *const FunctionCallbackInfo) {}

const SHOW_ALL: u32 = 0xFFFF_FFFF;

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
    obj.get(scope, k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn call_dom_walk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    op: &str,
    root: Local<'s, v8::Object>,
    cur: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let nk = v8::String::new(scope, "_nid").unwrap();
    let raw_rnid = root.get(scope, nk.into())?;
    let effective_root = if raw_rnid.is_number() {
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
    let dk = v8::String::new(scope, "_dom").unwrap();
    let wk = v8::String::new(scope, "_wrap").unwrap();
    let dom_fn = Local::<v8::Function>::try_from(global.get(scope, dk.into())?).ok()?;
    let wrap_fn = Local::<v8::Function>::try_from(global.get(scope, wk.into())?).ok()?;
    let rnid = effective_root.get(scope, nk.into())?;
    let cnid = cur.get(scope, nk.into())?;
    if !rnid.is_number() || !cnid.is_number() {
        return None;
    }
    let op_v: Local<v8::Value> = v8::String::new(scope, op).unwrap().into();
    let raw = dom_fn.call(scope, global.into(), &[op_v, rnid, cnid])?;
    let num = raw.number_value(scope)?;
    let num_v: Local<v8::Value> = v8::Number::new(scope, num).into();
    let wrapped = wrap_fn.call(scope, global.into(), &[num_v])?;
    Local::<v8::Object>::try_from(wrapped).ok()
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
    let act_k = v8::String::new(scope, "_active").unwrap();
    if state
        .get(scope, act_k.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        super::convert::throw_dom_exception(
            scope,
            "The iterator is already active.",
            "InvalidStateError",
        );
        return None;
    }
    let ntk = v8::String::new(scope, "nodeType").unwrap();
    let nt = node.get(scope, ntk.into())?.uint32_value(scope)?;
    let wtk = v8::String::new(scope, "whatToShow").unwrap();
    let wts = state
        .get(scope, wtk.into())?
        .uint32_value(scope)
        .unwrap_or(SHOW_ALL);
    if !(1..=32).contains(&nt) || ((wts >> (nt - 1)) & 1) == 0 {
        return Some(3);
    }
    let fk = v8::String::new(scope, "filter").unwrap();
    let filter = state.get(scope, fk.into())?;
    if filter.is_null_or_undefined() {
        return Some(1);
    }
    let tr = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    let _ = state.set(scope, act_k.into(), tr.into());
    let (res_opt, caught_exc): (Option<f64>, Option<Local<v8::Value>>) = {
        v8::tc_scope!(let tc, scope);
        let call_res: Option<Local<v8::Value>> =
            if let Ok(f) = Local::<v8::Function>::try_from(filter) {
                let undef: Local<v8::Value> = v8::undefined(tc).into();
                f.call(tc, undef, &[node.into()])
            } else if let Ok(fo) = Local::<v8::Object>::try_from(filter) {
                let ak = v8::String::new(tc, "acceptNode").unwrap();
                match fo.get(tc, ak.into()) {
                    None => None,
                    Some(av) => {
                        if let Ok(af) = Local::<v8::Function>::try_from(av) {
                            af.call(tc, fo.into(), &[node.into()])
                        } else {
                            super::convert::throw_type_error(
                                tc,
                                "NodeFilter object does not have a callable acceptNode property",
                            );
                            None
                        }
                    }
                }
            } else {
                super::convert::throw_type_error(tc, "NodeFilter is not an object or function");
                None
            };
        let num = call_res.and_then(|v| v.number_value(tc));
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            (None, ex)
        } else {
            (num, None)
        }
    };
    let _ = state.set(scope, act_k.into(), fl.into());
    if let Some(ex) = caught_exc {
        scope.throw_exception(ex);
        return None;
    }
    let n = res_opt?;
    Some(to_ushort(n))
}

unsafe extern "C" fn cb_tw_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
}

const TW_PROPS: &[&str] = &["root", "whatToShow", "filter", "currentNode"];
const NI_PROPS: &[&str] = &[
    "root",
    "referenceNode",
    "pointerBeforeReferenceNode",
    "whatToShow",
    "filter",
];

unsafe extern "C" fn cb_tw_prop_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(&prop) = TW_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, prop).unwrap();
    if let Some(v) = st.get(scope, k.into()) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_tw_current_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
    let ck = v8::String::new(scope, "currentNode").unwrap();
    let _ = st.set(scope, ck.into(), v);
}

unsafe extern "C" fn cb_tw_parent_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(mut node)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "currentNode"),
    ) else {
        rv.set(v8::null(scope).into());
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
            let ck = v8::String::new(scope, "currentNode").unwrap();
            let _ = st.set(scope, ck.into(), node.into());
            rv.set(node.into());
            return;
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_tw_traverse_children(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let is_first = data
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        == 0;
    let (edge, step) = if is_first {
        ("firstChild", "nextSibling")
    } else {
        ("lastChild", "previousSibling")
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(cur)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "currentNode"),
    ) else {
        rv.set(v8::null(scope).into());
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
            let ck = v8::String::new(scope, "currentNode").unwrap();
            let _ = st.set(scope, ck.into(), node.into());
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
                rv.set(v8::null(scope).into());
                return;
            };
            if parent.strict_equals(root.into()) || parent.strict_equals(cur.into()) {
                rv.set(v8::null(scope).into());
                return;
            }
            node = parent;
        };
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_tw_traverse_siblings(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let is_next = data
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        == 1;
    let (edge, step) = if is_next {
        ("firstChild", "nextSibling")
    } else {
        ("lastChild", "previousSibling")
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(mut node)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "currentNode"),
    ) else {
        rv.set(v8::null(scope).into());
        return;
    };
    if node.strict_equals(root.into()) {
        rv.set(v8::null(scope).into());
        return;
    }
    let mut steps = 0usize;
    loop {
        if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            rv.set(v8::null(scope).into());
            return;
        }
        steps += 1;
        let mut sibling = prop_node(scope, node, step);
        while let Some(sib) = sibling {
            if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
                rv.set(v8::null(scope).into());
                return;
            }
            steps += 1;
            node = sib;
            let Some(v) = node_verdict(scope, st, node) else {
                return;
            };
            if v == 1 {
                let ck = v8::String::new(scope, "currentNode").unwrap();
                let _ = st.set(scope, ck.into(), node.into());
                rv.set(node.into());
                return;
            }
            sibling = prop_node(scope, node, edge);
            if v == 2 || sibling.is_none() {
                sibling = prop_node(scope, node, step);
            }
        }
        let Some(parent) = prop_node(scope, node, "parentNode") else {
            rv.set(v8::null(scope).into());
            return;
        };
        node = parent;
        if node.strict_equals(root.into()) {
            rv.set(v8::null(scope).into());
            return;
        }
        let Some(v) = node_verdict(scope, st, node) else {
            return;
        };
        if v == 1 {
            rv.set(v8::null(scope).into());
            return;
        }
    }
}

unsafe extern "C" fn cb_tw_prev_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(mut node)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "currentNode"),
    ) else {
        rv.set(v8::null(scope).into());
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
                rv.set(v8::null(scope).into());
                return;
            }
            steps += 1;
            node = sib;
            let Some(mut v) = node_verdict(scope, st, node) else {
                return;
            };
            while v != 2 {
                if steps >= 262_144 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
                    rv.set(v8::null(scope).into());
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
                let ck = v8::String::new(scope, "currentNode").unwrap();
                let _ = st.set(scope, ck.into(), node.into());
                rv.set(node.into());
                return;
            }
            sibling = prop_node(scope, node, "previousSibling");
        }
        if node.strict_equals(root.into()) {
            rv.set(v8::null(scope).into());
            return;
        }
        let Some(parent) = prop_node(scope, node, "parentNode") else {
            rv.set(v8::null(scope).into());
            return;
        };
        node = parent;
        let Some(v) = node_verdict(scope, st, node) else {
            return;
        };
        if v == 1 {
            let ck = v8::String::new(scope, "currentNode").unwrap();
            let _ = st.set(scope, ck.into(), node.into());
            rv.set(node.into());
            return;
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_tw_next_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(cur)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "currentNode"),
    ) else {
        rv.set(v8::null(scope).into());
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
            let ck = v8::String::new(scope, "currentNode").unwrap();
            let _ = st.set(scope, ck.into(), node.into());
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
    rv.set(v8::null(scope).into());
}

// ---------------------------------------------------------------------------
// NodeIterator
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_ni_prop_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(&prop) = NI_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, prop).unwrap();
    if let Some(v) = st.get(scope, k.into()) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_ni_detach(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if wm_get(scope, wm, args.this().into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_none()
    {
        illegal_invocation(scope);
    }
}

unsafe extern "C" fn cb_ni_traverse(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let forward = data
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        == 1;
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(root), Some(mut node)) = (
        prop_node(scope, st, "root"),
        prop_node(scope, st, "referenceNode"),
    ) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let bk = v8::String::new(scope, "pointerBeforeReferenceNode").unwrap();
    let rk = v8::String::new(scope, "referenceNode").unwrap();
    let cnk = v8::String::new(scope, "_candNode").unwrap();
    let cbk = v8::String::new(scope, "_candBefore").unwrap();
    let ifk = v8::String::new(scope, "_inFlight").unwrap();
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
                rv.set(v8::null(scope).into());
                return;
            };
            node = next;
        }
        let _ = st.set(scope, cnk.into(), node.into());
        let _ = st.set(scope, cbk.into(), v8::Boolean::new(scope, before).into());
        let _ = st.set(scope, ifk.into(), tr.into());
        let Some(v) = node_verdict(scope, st, node) else {
            let _ = st.set(scope, ifk.into(), fl.into());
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
}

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

unsafe extern "C" fn cb_doc_create_tw(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((root, wts, filter)) = parse_create_args(scope, &args, "createTreeWalker") else {
        return;
    };
    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (Some(tp), Some(wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(w) = object_create(scope, tp) else {
        return;
    };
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
    wm_set(scope, wm, w.into(), st.into());
    rv.set(w.into());
}

unsafe extern "C" fn cb_doc_create_ni(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((root, wts, filter)) = parse_create_args(scope, &args, "createNodeIterator") else {
        return;
    };
    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (Some(np), Some(wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(it) = object_create(scope, np) else {
        return;
    };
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
    wm_set(scope, wm, it.into(), st.into());
    // Register live NodeIterator state via WeakRef for WHATWG DOM §6.1 pre-removing steps.
    let global = scope.get_current_context().global(scope);
    let list_k = v8::String::new_from_one_byte(
        scope,
        b"__diting_activeNodeIters",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let list = global
        .get(scope, list_k.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            let _ = global.define_own_property(
                scope,
                list_k.into(),
                a.into(),
                PropertyAttribute::DONT_ENUM,
            );
            a
        });
    let wr_k = v8::String::new(scope, "WeakRef").unwrap();
    let entry: Local<v8::Value> = global
        .get(scope, wr_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|wr| wr.new_instance(scope, &[st.into()]))
        .map(Into::into)
        .unwrap_or_else(|| st.into());
    let len = list.length();
    list.set_index(scope, len, entry);
    rv.set(it.into());
}

fn node_is_inclusive_ancestor(
    scope: &mut v8::PinScope<'_, '_>,
    anc: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    if anc.strict_equals(node.into()) {
        return true;
    }
    let ck = v8::String::new(scope, "contains").unwrap();
    anc.get(scope, ck.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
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
    let list_k = v8::String::new_from_one_byte(
        scope,
        b"__diting_activeNodeIters",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let Some(list) = global
        .get(scope, list_k.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = list.length();
    if len == 0 {
        return;
    }
    let deref_k = v8::String::new(scope, "deref").unwrap();
    let ifk = v8::String::new(scope, "_inFlight").unwrap();
    let mut alive: Vec<Local<v8::Value>> = Vec::with_capacity(len as usize);
    let mut pruned = false;
    for i in 0..len {
        let Some(entry) = list.get_index(scope, i) else {
            continue;
        };
        let Ok(eo) = Local::<v8::Object>::try_from(entry) else {
            pruned = true;
            continue;
        };
        let st_opt = if let Some(df) = eo
            .get(scope, deref_k.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            df.call(scope, eo.into(), &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
        let _ = global.define_own_property(
            scope,
            list_k.into(),
            fresh.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

const NODE_FILTER_CONSTS: &[&str] = &[
    "FILTER_ACCEPT",
    "FILTER_REJECT",
    "FILTER_SKIP",
    "SHOW_ALL",
    "SHOW_ELEMENT",
    "SHOW_ATTRIBUTE",
    "SHOW_TEXT",
    "SHOW_CDATA_SECTION",
    "SHOW_ENTITY_REFERENCE",
    "SHOW_ENTITY",
    "SHOW_PROCESSING_INSTRUCTION",
    "SHOW_COMMENT",
    "SHOW_DOCUMENT",
    "SHOW_DOCUMENT_TYPE",
    "SHOW_DOCUMENT_FRAGMENT",
    "SHOW_NOTATION",
];

pub fn install_treewalker_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let (Some(walkers), Some(iters)) = (new_weak_map(scope, global), new_weak_map(scope, global))
    else {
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
        let wslot = alloc_patch_slot(scope, global, walkers.into());
        for (i, &prop) in TW_PROPS.iter().enumerate() {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, walkers.into());
            pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
            let slot = alloc_patch_slot(scope, global, pair.into());
            let gf = make_native_fn(scope, cb_tw_prop_get, &format!("get {prop}"), 0, Some(slot));
            let sf = if prop == "currentNode" {
                make_native_fn(scope, cb_tw_current_set, "set currentNode", 1, Some(wslot))
            } else {
                None
            };
            let fk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
            define_accessor(scope, &h, tp, fk, gf, sf, true, true);
        }
        define_method_on(scope, tp, "parentNode", 0, cb_tw_parent_node, Some(wslot));
        for (name, flag) in [("firstChild", 0), ("lastChild", 1)] {
            let p = v8::Array::new(scope, 2);
            p.set_index(scope, 0, walkers.into());
            p.set_index(scope, 1, v8::Integer::new(scope, flag).into());
            let sl = alloc_patch_slot(scope, global, p.into());
            define_method_on(scope, tp, name, 0, cb_tw_traverse_children, Some(sl));
        }
        for (name, flag) in [("previousSibling", 0), ("nextSibling", 1)] {
            let p = v8::Array::new(scope, 2);
            p.set_index(scope, 0, walkers.into());
            p.set_index(scope, 1, v8::Integer::new(scope, flag).into());
            let sl = alloc_patch_slot(scope, global, p.into());
            define_method_on(scope, tp, name, 0, cb_tw_traverse_siblings, Some(sl));
        }
        define_method_on(scope, tp, "previousNode", 0, cb_tw_prev_node, Some(wslot));
        define_method_on(scope, tp, "nextNode", 0, cb_tw_next_node, Some(wslot));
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
        let islot = alloc_patch_slot(scope, global, iters.into());
        for (i, &prop) in NI_PROPS.iter().enumerate() {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, iters.into());
            pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
            let slot = alloc_patch_slot(scope, global, pair.into());
            if let Some(gf) =
                make_native_fn(scope, cb_ni_prop_get, &format!("get {prop}"), 0, Some(slot))
            {
                let fk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
                define_accessor(scope, &h, np, fk, Some(gf), None, true, true);
            }
        }
        define_method_on(scope, np, "detach", 0, cb_ni_detach, Some(islot));
        for (name, flag) in [("nextNode", 1), ("previousNode", 0)] {
            let p = v8::Array::new(scope, 2);
            p.set_index(scope, 0, iters.into());
            p.set_index(scope, 1, v8::Integer::new(scope, flag).into());
            let sl = alloc_patch_slot(scope, global, p.into());
            define_method_on(scope, np, name, 0, cb_ni_traverse, Some(sl));
        }
        seal_iface(scope, ctor_obj, np);
        np
    });

    // --- Document factories ---
    if let Some((_, doc_proto)) = get_proto(scope, global, "Document") {
        if let Some(tp) = tw_proto {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, tp.into());
            pair.set_index(scope, 1, walkers.into());
            let slot = alloc_patch_slot(scope, global, pair.into());
            define_method_on(
                scope,
                doc_proto,
                "createTreeWalker",
                1,
                cb_doc_create_tw,
                Some(slot),
            );
        }
        if let Some(np) = ni_proto {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, np.into());
            pair.set_index(scope, 1, iters.into());
            let slot = alloc_patch_slot(scope, global, pair.into());
            define_method_on(
                scope,
                doc_proto,
                "createNodeIterator",
                1,
                cb_doc_create_ni,
                Some(slot),
            );
        }
    }

    // --- NodeFilter callback interface function (no `.prototype`, non-constructible) ---
    let nfk = v8::String::new(scope, "NodeFilter").unwrap();
    let old_nf = global
        .get(scope, nfk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(nf_fn) = make_native_fn(scope, cb_nodefilter_noop, "NodeFilter", 0, None) {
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
