//! Native WebIDL `XPathResult`, `XPathExpression`, `XPathEvaluator`, and
//! `Document.prototype.{createExpression, createNSResolver, evaluate}` (Phase C3c-2).
//! Replaces `platform/gen/xpath.gen.js` and `platform/xpath.impl.js`.

use super::convert::{dom_string, fail, illegal_invocation, new_dom_exception, unsigned_long};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::value_families::{
    build_iface, define_method_on, is_instance_of_global, object_create, require_args, require_new,
    seal_iface,
};
use super::xpath_bridge::{
    ctx_obj, is_iter, is_one, is_snap, resolve_map, run_native, sync_version,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn xpath_external_refs() -> [RawCb; 10] {
    [
        cb_xpath_illegal_ctor,
        cb_xpath_illegal_expr_ctor,
        cb_xpath_eval_ctor,
        cb_xpath_noop,
        cb_xpath_res_getter,
        cb_xpath_res_iterate_next,
        cb_xpath_res_snapshot_item,
        cb_xpath_expr_evaluate,
        cb_doc_xpath_method,
        cb_eval_method,
    ]
}

const XPATH_CONSTS: &[(&str, i32)] = &[
    ("ANY_TYPE", 0),
    ("NUMBER_TYPE", 1),
    ("STRING_TYPE", 2),
    ("BOOLEAN_TYPE", 3),
    ("UNORDERED_NODE_ITERATOR_TYPE", 4),
    ("ORDERED_NODE_ITERATOR_TYPE", 5),
    ("UNORDERED_NODE_SNAPSHOT_TYPE", 6),
    ("ORDERED_NODE_SNAPSHOT_TYPE", 7),
    ("ANY_UNORDERED_NODE_TYPE", 8),
    ("FIRST_ORDERED_NODE_TYPE", 9),
];

fn rslot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if this.is_object() {
        if let Some(o) = ctx_obj(scope, ctx, 1)
            .and_then(|wm| wm_get(scope, wm, this))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(o);
        }
    }
    illegal_invocation(scope);
    None
}

fn is_node_like<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let o = Local::<v8::Object>::try_from(v).ok()?;
    let ntk = v8::String::new(scope, "nodeType").unwrap();
    o.get(scope, ntk.into())
        .map(|t| t.is_number())
        .unwrap_or(false)
        .then_some(o)
}

fn check_context_node(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<v8::Object>,
    pre: &str,
) -> bool {
    let ntk = v8::String::new(scope, "nodeType").unwrap();
    let t = node
        .get(scope, ntk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if t == 11 || t == 10 {
        let name = if t == 11 {
            "#document-fragment".to_string()
        } else {
            let nnk = v8::String::new(scope, "nodeName").unwrap();
            node.get(scope, nnk.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        };
        let exc = new_dom_exception(
            scope,
            &format!(
                "{pre}: The node provided is '{name}', which is not a valid context node type."
            ),
            "NotSupportedError",
        );
        scope.throw_exception(exc);
        return false;
    }
    true
}

fn check_resolver<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    r: Local<'s, v8::Value>,
    idx: usize,
    pre: &str,
) -> Result<Option<Local<'s, v8::Value>>, ()> {
    if r.is_null_or_undefined() {
        return Ok(None);
    }
    if !r.is_object() && !r.is_function() {
        fail(
            scope,
            &format!("parameter {idx} is not of type 'Object'."),
            Some(pre),
        );
        return Err(());
    }
    Ok(Some(r))
}

fn do_create_expression<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    args: &FunctionCallbackArguments<'s>,
    pre: &str,
) -> Option<Local<'s, v8::Value>> {
    if !require_args(scope, args.length(), 1, pre) {
        return None;
    }
    let src = dom_string(scope, args.get(0), pre)?;
    let resolver = check_resolver(scope, args.get(1), 2, pre).ok()?;
    resolve_map(scope, &src, resolver, pre)?;
    let xep = ctx_obj(scope, ctx, 5)?;
    let e = object_create(scope, xep)?;
    let slot = v8::Object::new(scope);
    let sk = v8::String::new(scope, "src").unwrap();
    let rk = v8::String::new(scope, "resolver").unwrap();
    slot.set(
        scope,
        sk.into(),
        v8::String::new(scope, &src).unwrap().into(),
    );
    slot.set(
        scope,
        rk.into(),
        resolver.unwrap_or_else(|| v8::null(scope).into()),
    );
    let expr_wm = ctx_obj(scope, ctx, 2)?;
    wm_set(scope, expr_wm, e.into(), slot.into());
    Some(e.into())
}

fn do_create_ns_resolver<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &FunctionCallbackArguments<'s>,
    pre: &str,
) -> Option<Local<'s, v8::Value>> {
    if !require_args(scope, args.length(), 1, pre) {
        return None;
    }
    let n = args.get(0);
    if is_node_like(scope, n).is_none() {
        fail(scope, "parameter 1 is not of type 'Node'.", Some(pre));
        return None;
    }
    Some(n)
}

fn do_evaluate<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    args: &FunctionCallbackArguments<'s>,
    pre: &str,
) -> Option<Local<'s, v8::Value>> {
    if !require_args(scope, args.length(), 2, pre) {
        return None;
    }
    let Some(node) = is_node_like(scope, args.get(1)) else {
        fail(scope, "parameter 2 is not of type 'Node'.", Some(pre));
        return None;
    };
    let resolver = check_resolver(scope, args.get(2), 3, pre).ok()?;
    if !check_context_node(scope, node, pre) {
        return None;
    }
    let ty_arg = args.get(3);
    let ty = if ty_arg.is_undefined() {
        0
    } else {
        (unsigned_long(scope, ty_arg, pre)? as u32) & 0xffff
    };
    let src = dom_string(scope, args.get(0), pre)?;
    run_native(scope, ctx, &src, node, ty, pre, resolver)
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_xpath_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    fail(
        scope,
        "Illegal constructor",
        Some("Failed to construct 'XPathResult'"),
    );
}

unsafe extern "C" fn cb_xpath_illegal_expr_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    fail(
        scope,
        "Illegal constructor",
        Some("Failed to construct 'XPathExpression'"),
    );
}

unsafe extern "C" fn cb_xpath_eval_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !require_new(scope, &args, "Failed to construct 'XPathEvaluator'") {
        return;
    }
    if let Some(wm) = read_patch_slot(scope, args.data())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|ctx| ctx_obj(scope, ctx, 3))
    {
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        wm_set(scope, wm, args.this().into(), tv);
    }
}

unsafe extern "C" fn cb_xpath_noop(_info: *const FunctionCallbackInfo) {}

/// XPathResult getters: 0=resultType, 1=numberValue, 2=stringValue,
/// 3=booleanValue, 4=singleNodeValue, 5=invalidIteratorState, 6=snapshotLength.
unsafe extern "C" fn cb_xpath_res_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(ctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(s) = rslot(scope, ctx, args.this().into()) else {
        return;
    };
    let tk = v8::String::new(scope, "type").unwrap();
    let ty = s
        .get(scope, tk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let vk = v8::String::new(scope, "value").unwrap();
    let nk = v8::String::new(scope, "nodes").unwrap();
    match tag {
        0 => rv.set(v8::Integer::new(scope, ty).into()),
        1..=3 => {
            if ty != tag {
                let (prop, kind) = match tag {
                    1 => ("numberValue", "number"),
                    2 => ("stringValue", "string"),
                    _ => ("booleanValue", "boolean"),
                };
                fail(
                    scope,
                    &format!("The result type is not a {kind}."),
                    Some(&format!(
                        "Failed to read the '{prop}' property from 'XPathResult'"
                    )),
                );
                return;
            }
            if let Some(v) = s.get(scope, vk.into()) {
                rv.set(v);
            }
        }
        4 => {
            if !is_one(ty) {
                fail(
                    scope,
                    "The result type is not a single node.",
                    Some("Failed to read the 'singleNodeValue' property from 'XPathResult'"),
                );
                return;
            }
            let out = s
                .get(scope, nk.into())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .filter(|a| a.length() > 0)
                .and_then(|a| a.get_index(scope, 0))
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(out);
        }
        5 => {
            let invk = v8::String::new(scope, "invalid").unwrap();
            let inv = s
                .get(scope, invk.into())
                .map(|v| v.is_true())
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, inv).into());
        }
        6 => {
            if !is_snap(ty) {
                fail(
                    scope,
                    "The result type is not a snapshot.",
                    Some("Failed to read the 'snapshotLength' property from 'XPathResult'"),
                );
                return;
            }
            let len = s
                .get(scope, nk.into())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .map(|a| a.length())
                .unwrap_or(0);
            rv.set(v8::Integer::new_from_unsigned(scope, len).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_xpath_res_iterate_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(s) = rslot(scope, ctx, args.this().into()) else {
        return;
    };
    let tk = v8::String::new(scope, "type").unwrap();
    let ty = s
        .get(scope, tk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if !is_iter(ty) {
        fail(
            scope,
            "The result type is not an iterator.",
            Some("Failed to execute 'iterateNext' on 'XPathResult'"),
        );
        return;
    }
    let invk = v8::String::new(scope, "invalid").unwrap();
    let verk = v8::String::new(scope, "version").unwrap();
    let inv = s
        .get(scope, invk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let saved_ver = s
        .get(scope, verk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if inv || sync_version(scope, ctx) != saved_ver {
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        s.set(scope, invk.into(), tv);
        let exc = new_dom_exception(
            scope,
            "Failed to execute 'iterateNext' on 'XPathResult': The document has mutated since the result was returned.",
            "InvalidStateError",
        );
        scope.throw_exception(exc);
        return;
    }
    let ik = v8::String::new(scope, "idx").unwrap();
    let nk = v8::String::new(scope, "nodes").unwrap();
    let idx = s
        .get(scope, ik.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if let Some(arr) = s
        .get(scope, nk.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if idx < arr.length() {
            let next_i: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, idx + 1).into();
            s.set(scope, ik.into(), next_i);
            if let Some(item) = arr.get_index(scope, idx) {
                rv.set(item);
                return;
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_xpath_res_snapshot_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(s) = rslot(scope, ctx, args.this().into()) else {
        return;
    };
    let pre = "Failed to execute 'snapshotItem' on 'XPathResult'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let tk = v8::String::new(scope, "type").unwrap();
    let ty = s
        .get(scope, tk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if !is_snap(ty) {
        fail(scope, "The result type is not a snapshot.", Some(pre));
        return;
    }
    let Some(i_f) = unsigned_long(scope, args.get(0), pre) else {
        return;
    };
    let i = i_f as u32;
    let nk = v8::String::new(scope, "nodes").unwrap();
    if let Some(arr) = s
        .get(scope, nk.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if i < arr.length() {
            if let Some(item) = arr.get_index(scope, i) {
                rv.set(item);
                return;
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_xpath_expr_evaluate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let this_v: Local<v8::Value> = args.this().into();
    let Some(s) = this_v
        .is_object()
        .then(|| ctx_obj(scope, ctx, 2))
        .flatten()
        .and_then(|wm| wm_get(scope, wm, this_v))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let pre = "Failed to execute 'evaluate' on 'XPathExpression'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(node) = is_node_like(scope, args.get(0)) else {
        fail(scope, "parameter 1 is not of type 'Node'.", Some(pre));
        return;
    };
    if !check_context_node(scope, node, pre) {
        return;
    }
    let ty_arg = args.get(1);
    let ty = if ty_arg.is_undefined() {
        0
    } else {
        let Some(v) = unsigned_long(scope, ty_arg, pre) else {
            return;
        };
        (v as u32) & 0xffff
    };
    let sk = v8::String::new(scope, "src").unwrap();
    let rk = v8::String::new(scope, "resolver").unwrap();
    let src = s
        .get(scope, sk.into())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let resolver = s
        .get(scope, rk.into())
        .filter(|v| !v.is_null_or_undefined());
    if let Some(res) = run_native(scope, ctx, &src, node, ty, pre, resolver) {
        ReturnValue::from_function_callback_info(info).set(res);
    }
}

/// Document.prototype.{createExpression(0), createNSResolver(1), evaluate(2)}.
unsafe extern "C" fn cb_doc_xpath_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(ctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(scope, global, args.this().into(), "Document") {
        illegal_invocation(scope);
        return;
    }
    let res = match tag {
        0 => do_create_expression(
            scope,
            ctx,
            &args,
            "Failed to execute 'createExpression' on 'Document'",
        ),
        1 => do_create_ns_resolver(
            scope,
            &args,
            "Failed to execute 'createNSResolver' on 'Document'",
        ),
        2 => do_evaluate(
            scope,
            ctx,
            &args,
            "Failed to execute 'evaluate' on 'Document'",
        ),
        _ => None,
    };
    if let Some(v) = res {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

/// XPathEvaluator.prototype.{createExpression(0), createNSResolver(1), evaluate(2)}.
unsafe extern "C" fn cb_eval_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(ctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (pre, req) = match tag {
        0 => (
            "Failed to execute 'createExpression' on 'XPathEvaluator'",
            1,
        ),
        1 => (
            "Failed to execute 'createNSResolver' on 'XPathEvaluator'",
            1,
        ),
        2 => ("Failed to execute 'evaluate' on 'XPathEvaluator'", 2),
        _ => return,
    };
    if !require_args(scope, args.length(), req, pre) {
        return;
    }
    let this_v: Local<v8::Value> = args.this().into();
    let branded = this_v.is_object()
        && ctx_obj(scope, ctx, 3)
            .and_then(|wm| wm_get(scope, wm, this_v))
            .map(|v| v.is_true())
            .unwrap_or(false);
    if !branded {
        illegal_invocation(scope);
        return;
    }
    let res = match tag {
        0 => do_create_expression(scope, ctx, &args, pre),
        1 => do_create_ns_resolver(scope, &args, pre),
        2 => do_evaluate(scope, ctx, &args, pre),
        _ => None,
    };
    if let Some(v) = res {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub fn install_xpath_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let (Some(res_wm), Some(expr_wm), Some(eval_wm)) = (
        new_weak_map(scope, global),
        new_weak_map(scope, global),
        new_weak_map(scope, global),
    ) else {
        return;
    };

    let Some((xr_ctor, rp)) =
        build_iface(scope, global, "XPathResult", 0, cb_xpath_illegal_ctor, None)
    else {
        return;
    };
    let Some((xe_ctor, xep)) = build_iface(
        scope,
        global,
        "XPathExpression",
        0,
        cb_xpath_illegal_expr_ctor,
        None,
    ) else {
        return;
    };

    let state = v8::Object::new(scope);
    let vk = v8::String::new(scope, "version").unwrap();
    let mk = v8::String::new(scope, "mo").unwrap();
    state.set(scope, vk.into(), v8::Integer::new(scope, 0).into());
    state.set(scope, mk.into(), v8::null(scope).into());
    let Some(noop) = make_native_fn(scope, cb_xpath_noop, "", 0, None) else {
        return;
    };

    let ctx = v8::Array::new(scope, 7);
    ctx.set_index(scope, 0, state.into());
    ctx.set_index(scope, 1, res_wm.into());
    ctx.set_index(scope, 2, expr_wm.into());
    ctx.set_index(scope, 3, eval_wm.into());
    ctx.set_index(scope, 4, rp.into());
    ctx.set_index(scope, 5, xep.into());
    ctx.set_index(scope, 6, noop.into());
    let ctx_slot = alloc_patch_slot(scope, global, ctx.into());

    for &(name, tag) in &[
        ("resultType", 0),
        ("numberValue", 1),
        ("stringValue", 2),
        ("booleanValue", 3),
        ("singleNodeValue", 4),
        ("invalidIteratorState", 5),
        ("snapshotLength", 6),
    ] {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, v8::Integer::new(scope, tag).into());
        pair.set_index(scope, 1, ctx.into());
        let pslot = alloc_patch_slot(scope, global, pair.into());
        if let Some(g) = make_native_fn(
            scope,
            cb_xpath_res_getter,
            &format!("get {name}"),
            0,
            Some(pslot),
        ) {
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, &h, rp, k, Some(g), None, true, true);
        }
    }
    for &(name, val) in XPATH_CONSTS {
        let k = v8::String::new(scope, name).unwrap();
        let v: Local<v8::Value> = v8::Integer::new(scope, val).into();
        let _ = xr_ctor.define_own_property(
            scope,
            k.into(),
            v,
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
        );
        let _ = rp.define_own_property(
            scope,
            k.into(),
            v,
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
        );
    }
    define_method_on(
        scope,
        rp,
        "iterateNext",
        0,
        cb_xpath_res_iterate_next,
        Some(ctx_slot),
    );
    define_method_on(
        scope,
        rp,
        "snapshotItem",
        1,
        cb_xpath_res_snapshot_item,
        Some(ctx_slot),
    );
    seal_iface(scope, xr_ctor, rp);

    define_method_on(
        scope,
        xep,
        "evaluate",
        1,
        cb_xpath_expr_evaluate,
        Some(ctx_slot),
    );
    seal_iface(scope, xe_ctor, xep);

    let Some((ev_ctor, evp)) = build_iface(
        scope,
        global,
        "XPathEvaluator",
        0,
        cb_xpath_eval_ctor,
        Some(ctx_slot),
    ) else {
        return;
    };
    let methods: &[(&str, i32, i32)] = &[
        ("createExpression", 1, 0),
        ("createNSResolver", 1, 1),
        ("evaluate", 2, 2),
    ];
    for &(name, len, tag) in methods {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, v8::Integer::new(scope, tag).into());
        pair.set_index(scope, 1, ctx.into());
        let pslot = alloc_patch_slot(scope, global, pair.into());
        define_method_on(scope, evp, name, len, cb_eval_method, Some(pslot));
    }
    seal_iface(scope, ev_ctor, evp);

    let dk = v8::String::new(scope, "Document").unwrap();
    let pk = v8::String::new(scope, "prototype").unwrap();
    if let Some(dp) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for &(name, len, tag) in methods {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, v8::Integer::new(scope, tag).into());
            pair.set_index(scope, 1, ctx.into());
            let pslot = alloc_patch_slot(scope, global, pair.into());
            define_method_on(scope, dp, name, len, cb_doc_xpath_method, Some(pslot));
        }
    }
}
