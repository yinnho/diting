//! Native WebIDL `TreeWalker`, `NodeIterator`, and `NodeFilter` (Phase C3b).
//! Replaces `platform/treewalker.impl.js`.

use crate::webidl::core::convert::{fail, illegal_invocation, unsigned_long};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, istr, priv_get_arr, priv_get_obj, priv_set, webidl_cb,
};
use crate::webidl::core::value_families::{
    build_iface, define_method_on, is_instance_of_global, object_create, require_args, seal_iface,
};
use crate::webidl::finalize::finalize_core::{get_proto, obj_helpers};
use crate::webidl::finalize::finalize_window::{
    define_accessor, make_native_fn, make_native_fn_fast,
};
use v8::{FunctionCallbackArguments, Local, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_tw_illegal_ctor, cb_tw_prop_get, cb_tw_current_set, cb_tw_parent_node,
    cb_tw_traverse_children, cb_tw_traverse_siblings, cb_tw_prev_node, cb_tw_next_node,
    cb_ni_prop_get, cb_ni_detach, cb_ni_traverse, cb_doc_create_tw, cb_doc_create_ni,
);

const SHOW_ALL: u32 = 0xFFFF_FFFF;
const PRIV_NI_STATE: &[u8] = b"diting#ni_state";

// Packed 10-field native TreeWalker layout (disjoint from RESERVED_PACKED_FIELD_COUNTS 3/6/7/8
// and all other native field counts): F0=magic|flags|root_nid, F1=magic|has_cur|cur_nid,
// F2=wts<<1 (DOM_PTR_TAG aligned pointers), F3=root, F4=currentNode, F5=filter.
const TW_PACKED_FIELD_COUNT: usize = 10;
const TW_MAGIC: usize = 0x545;
const TW_MAGIC_SHIFT: u32 = 36;
const TW_FLAG_HAS_NID: usize = 1 << 32;
const TW_FLAG_HAS_FILTER: usize = 1 << 33;
const TW_FLAG_ACTIVE: usize = 1 << 34;
const TW_FLD_ROOT: usize = 3;
const TW_FLD_CURRENT: usize = 4;
const TW_FLD_FILTER: usize = 5;

#[inline(always)]
fn tw_pack_nid(nid: i32, extra_flags: usize) -> usize {
    let nid_bits = if nid >= 0 {
        TW_FLAG_HAS_NID | (((nid as u32) as usize) << 1)
    } else {
        0
    };
    (TW_MAGIC << TW_MAGIC_SHIFT) | extra_flags | nid_bits
}

#[inline(always)]
fn tw_unpack_nid(word: usize) -> i32 {
    if (word & TW_FLAG_HAS_NID) != 0 {
        ((word as u32) >> 1) as i32
    } else {
        -1
    }
}

#[inline(always)]
fn tw_read_meta(obj: Local<'_, v8::Object>) -> Option<(usize, i32, i32, u32)> {
    if obj.internal_field_count() != TW_PACKED_FIELD_COUNT {
        return None;
    }
    let tag = crate::dom_wrapper::DOM_PTR_TAG;
    // SAFETY: `TW_PACKED_FIELD_COUNT` (10) is exclusive to `TreeWalker` stamped with `DOM_PTR_TAG`.
    let f0 = unsafe { obj.get_aligned_pointer_from_internal_field(0, tag) as usize };
    if (f0 >> TW_MAGIC_SHIFT) != TW_MAGIC {
        return None;
    }
    let f1 = unsafe { obj.get_aligned_pointer_from_internal_field(1, tag) as usize };
    let f2 = unsafe { obj.get_aligned_pointer_from_internal_field(2, tag) as usize };
    Some((f0, tw_unpack_nid(f0), tw_unpack_nid(f1), (f2 >> 1) as u32))
}

#[inline(always)]
fn tw_set_aligned(obj: Local<'_, v8::Object>, slot: i32, val: usize) {
    obj.set_aligned_pointer_in_internal_field(
        slot,
        val as *const std::ffi::c_void,
        crate::dom_wrapper::DOM_PTR_TAG,
    );
}

#[inline(always)]
fn tw_get_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    slot: usize,
) -> Option<Local<'s, v8::Value>> {
    obj.get_internal_field(scope, slot)
        .and_then(|d| Local::<v8::Value>::try_from(d).ok())
}

#[inline(always)]
fn tw_slot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    slot: usize,
) -> Option<Local<'s, v8::Object>> {
    tw_get_val(scope, obj, slot).and_then(as_obj)
}

#[inline(always)]
fn tw_node_data_matches_wts(
    data: &diting_dom::NodeData,
    dom: crate::dom_direct::DirectDom<'_>,
    id: diting_dom::NodeId,
    wts: u32,
    check_cdata: bool,
) -> bool {
    let nt: u32 = match data {
        diting_dom::NodeData::Element { .. } => 1,
        diting_dom::NodeData::Text { .. } => {
            if check_cdata && dom.0.is_cdata(id) {
                4
            } else {
                3
            }
        }
        diting_dom::NodeData::ProcessingInstruction { .. } => 7,
        diting_dom::NodeData::Comment { .. } => 8,
        diting_dom::NodeData::Document => 9,
        diting_dom::NodeData::Doctype { .. } => 10,
        diting_dom::NodeData::DocumentFragment => 11,
    };
    ((wts >> (nt - 1)) & 1) != 0
}

#[inline(always)]
fn tw_fast_params(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    meta: (usize, i32, i32, u32),
) -> Option<(i32, i32, u32)> {
    let (f0, rn, cn, wts) = meta;
    if (f0 & (TW_FLAG_HAS_FILTER | TW_FLAG_ACTIVE)) != 0 || cn < 0 {
        return None;
    }
    if rn >= 0 {
        return Some((rn, cn, wts));
    }
    let root = tw_slot_obj(scope, this, TW_FLD_ROOT)?;
    let eff_rn = crate::dom_wrapper::iframe_fast_doc_root_nid(scope, root)?;
    Some((eff_rn, cn, wts))
}

#[inline(always)]
fn tw_next_fast_params(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    meta: (usize, i32, i32, u32),
) -> Option<(i32, i32, u32, bool)> {
    if let Some((rn, cn, wts)) = tw_fast_params(scope, this, meta) {
        return Some((rn, cn, wts, false));
    }
    let (f0, rn, cn, wts) = meta;
    if (f0 & (TW_FLAG_HAS_FILTER | TW_FLAG_ACTIVE)) != 0 || rn >= 0 || cn >= 0 {
        return None;
    }
    let root = tw_slot_obj(scope, this, TW_FLD_ROOT)?;
    let eff_rn = crate::dom_wrapper::iframe_fast_doc_root_nid(scope, root)?;
    tw_slot_obj(scope, this, TW_FLD_CURRENT)?
        .strict_equals(root.into())
        .then_some((eff_rn, eff_rn, wts, true))
}

use super::custom_elements_core::{adjust_iter_pair, node_is_inclusive_ancestor};
use super::domcore_sub::{TwFastHit, tw_make_hit, tw_wrap_hit_node};

#[inline]
fn tw_commit_hit(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    hit: Option<TwFastHit>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let Some(h) = hit else {
        rv.set_null();
        return true;
    };
    let Some(node_v) = tw_wrap_hit_node(scope, h) else {
        return false;
    };
    if node_v.is_object() && !node_v.is_null() {
        this.set_internal_field(TW_FLD_CURRENT, node_v.into());
        tw_set_aligned(this, 1, tw_pack_nid(h.0, 0));
        rv.set(node_v);
    } else {
        rv.set_null();
    }
    true
}

#[inline]
fn tw_set_current_obj(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) {
    let nid = crate::dom_wrapper::dom_node_nid_and_brand_fast(node)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, node))
        .unwrap_or(-1);
    this.set_internal_field(TW_FLD_CURRENT, Local::<v8::Value>::from(node).into());
    tw_set_aligned(this, 1, tw_pack_nid(nid, 0));
}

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

fn invoke_filter_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    filter: Local<'_, v8::Value>,
    node: Local<'_, v8::Object>,
) -> (Option<f64>, Option<v8::Global<v8::Value>>) {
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
        diting_runtime::tc_reset_safe!(tc);
        (None, ex)
    } else {
        (num, None)
    }
}

enum FilterCallErr {
    DetachedContext,
    Exception(v8::Global<v8::Value>),
}

fn invoke_filter_callback(
    scope: &mut v8::PinScope<'_, '_>,
    filter: Local<'_, v8::Value>,
    node: Local<'_, v8::Object>,
) -> Result<Option<f64>, FilterCallErr> {
    let global = scope.get_current_context().global(scope);
    let mut cb_ctx: Option<Local<v8::Context>> = None;
    if let Some(fo) = as_obj(filter) {
        if let Some(cw) =
            crate::webidl::iframe::iframe_context::object_iframe_win(scope, global, fo)
            && !crate::webidl::dom::events_handlers::iframe_win_is_fully_active(scope, global, cw)
        {
            return Err(FilterCallErr::DetachedContext);
        }
        cb_ctx = crate::webidl::iframe::iframe_context::object_realm_context(scope, global, fo)
            .filter(|c| *c != scope.get_current_context());
    }
    let (res_opt, caught_exc) = if let Some(ctx) = cb_ctx {
        v8::scope!(let hs, scope);
        let cs = &mut v8::ContextScope::new(hs, ctx);
        invoke_filter_in_scope(cs, filter, node)
    } else {
        invoke_filter_in_scope(scope, filter, node)
    };
    if let Some(ex_g) = caught_exc {
        return Err(FilterCallErr::Exception(ex_g));
    }
    Ok(res_opt)
}

#[inline]
fn tw_stop(scope: &v8::PinScope<'_, '_>, steps: &mut usize) -> bool {
    if *steps >= 262_144 || ((*steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
        return true;
    }
    *steps += 1;
    false
}

fn finish_filter_res(
    scope: &mut v8::PinScope<'_, '_>,
    res: Result<Option<f64>, FilterCallErr>,
    ni_state: Option<Local<'_, v8::Object>>,
) -> Option<u16> {
    match res {
        Ok(Some(n)) => Some(to_ushort(n)),
        Ok(None) => None,
        Err(err) => {
            if let Some(st) = ni_state {
                let ifk = istr(scope, b"_inFlight");
                let fl = v8::Boolean::new(scope, false);
                let _ = st.set(scope, ifk.into(), fl.into());
            }
            match err {
                FilterCallErr::DetachedContext => crate::webidl::core::convert::throw_type_error(
                    scope,
                    "Cannot invoke NodeFilter from a detached browsing context",
                ),
                FilterCallErr::Exception(ex_g) => {
                    let ex = Local::new(scope, &ex_g);
                    scope.throw_exception(ex);
                }
            }
            None
        }
    }
}

/// Filter verdict per WHATWG DOM §6 ("filter") for packed `TreeWalker`.
fn tw_node_verdict(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    node: Local<v8::Object>,
) -> Option<u16> {
    let (f0, _, _, wts) = tw_read_meta(this)?;
    if (f0 & TW_FLAG_ACTIVE) != 0 {
        crate::webidl::core::convert::throw_dom_exception(
            scope,
            "The iterator is already active.",
            "InvalidStateError",
        );
        return None;
    }
    let ntk = istr(scope, b"nodeType");
    let nt = node.get(scope, ntk.into())?.uint32_value(scope)?;
    if !(1..=32).contains(&nt) || ((wts >> (nt - 1)) & 1) == 0 {
        return Some(3);
    }
    if (f0 & TW_FLAG_HAS_FILTER) == 0 {
        return Some(1);
    }
    let filter = tw_get_val(scope, this, TW_FLD_FILTER)?;
    if filter.is_null_or_undefined() {
        return Some(1);
    }
    tw_set_aligned(this, 0, f0 | TW_FLAG_ACTIVE);
    let res = invoke_filter_callback(scope, filter, node);
    tw_set_aligned(this, 0, f0 & !TW_FLAG_ACTIVE);
    finish_filter_res(scope, res, None)
}

/// Filter verdict per WHATWG DOM §6 ("filter") for `NodeIterator` (object state).
fn node_verdict(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<v8::Object>,
    node: Local<v8::Object>,
) -> Option<u16> {
    let act_k = istr(scope, b"_active");
    let fl = v8::Boolean::new(scope, false);
    if state
        .get(scope, act_k.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        let ifk = istr(scope, b"_inFlight");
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
    let tr = v8::Boolean::new(scope, true);
    let _ = state.set(scope, act_k.into(), tr.into());
    let res = invoke_filter_callback(scope, filter, node);
    let _ = state.set(scope, act_k.into(), fl.into());
    finish_filter_res(scope, res, Some(state))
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
    let this = args.this();
    let Some((_, _, _, wts)) = tw_read_meta(this) else {
        illegal_invocation(scope);
        return;
    };
    match args.data().uint32_value(scope).unwrap_or(u32::MAX) {
        0 => rv_opt(&mut rv, tw_get_val(scope, this, TW_FLD_ROOT)),
        1 => rv.set(v8::Integer::new_from_unsigned(scope, wts).into()),
        2 => rv_opt(&mut rv, tw_get_val(scope, this, TW_FLD_FILTER)),
        3 => rv_opt(&mut rv, tw_get_val(scope, this, TW_FLD_CURRENT)),
        _ => illegal_invocation(scope),
    }
});

fn tw_current_set_impl(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
) {
    if tw_read_meta(this).is_none() {
        illegal_invocation(scope);
        return;
    }
    // fast-path: non-proxy DOM Node writes internal fields directly; slow path below handles proxies/throws.
    if let Some(o) = as_obj(v)
        && let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(o)
    {
        this.set_internal_field(TW_FLD_CURRENT, v.into());
        tw_set_aligned(this, 1, tw_pack_nid(nid, 0));
        return;
    }
    let is_node = as_obj(v).is_some_and(|o| crate::dom_wrapper::dom_node_brand_fast(o).is_some())
        || is_instance_of_global(scope, scope.get_current_context().global(scope), v, "Node");
    if !is_node {
        fail(
            scope,
            "Failed to convert value to 'Node'.",
            Some("Failed to set the 'currentNode' property on 'TreeWalker'"),
        );
        return;
    }
    let nid = as_obj(v)
        .and_then(|o| crate::dom_wrapper::dom_node_nid(scope, o))
        .unwrap_or(-1);
    this.set_internal_field(TW_FLD_CURRENT, v.into());
    tw_set_aligned(this, 1, tw_pack_nid(nid, 0));
}

webidl_cb!(fn cb_tw_current_set(scope, args) {
    tw_current_set_impl(scope, args.this(), args.get(0));
});

struct SyncCFunctionInfo(v8::fast_api::CFunctionInfo);
unsafe impl Sync for SyncCFunctionInfo {}
struct SyncCFunction(v8::fast_api::CFunction);
unsafe impl Sync for SyncCFunction {}

extern "C" fn fast_tw_current_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    // fast-path: non-proxy DOM Node + packed TreeWalker writes internal fields directly; fallback handles proxies/throws.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if tw_read_meta(recv).is_some()
            && let Some(o) = as_obj(val)
            && let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(o)
        {
            recv.set_internal_field(TW_FLD_CURRENT, val.into());
            tw_set_aligned(recv, 1, tw_pack_nid(nid, 0));
            return;
        }
        v8::callback_scope!(unsafe scope, opts);
        tw_current_set_impl(scope, recv, val);
    }));
}

static INFO_TW_CURRENT_SET: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

static FAST_TW_CURRENT_SET: SyncCFunction = SyncCFunction(v8::fast_api::CFunction::new(
    fast_tw_current_set as *const std::ffi::c_void,
    &INFO_TW_CURRENT_SET.0,
));

pub(crate) fn tw_current_set_cfunc() -> &'static v8::fast_api::CFunction {
    &FAST_TW_CURRENT_SET.0
}

webidl_cb!(fn cb_tw_parent_node(scope, args, mut rv) {
    let this = args.this();
    let Some(meta) = tw_read_meta(this) else {
        illegal_invocation(scope);
        return;
    };
    if let Some((root_nid, cur_nid, wts)) = tw_fast_params(scope, this, meta)
        && (meta.1 >= 0 || cur_nid != root_nid)
    {
        if cur_nid == root_nid || wts == 0 {
            rv.set_null();
            return;
        }
        let has_iframes = crate::dom_wrapper::has_child_iframes(scope);
        let check_cdata = ((wts >> 2) & 1) != ((wts >> 3) & 1);
        let fast_res = crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
            let view = d.0.read_view();
            let root_id = diting_dom::NodeId::new(root_nid as u32);
            let mut node = diting_dom::NodeId::new(cur_nid as u32);
            for _ in 0..262_144usize {
                if node == root_id {
                    return if meta.1 < 0 { Err(()) } else { Ok(None) };
                }
                let Some(parent) = view.get(node).and_then(|n| n.parent) else {
                    if has_iframes {
                        return Err(());
                    }
                    return Ok(None);
                };
                node = parent;
                if let Some(nd) = view.get(node)
                    && tw_node_data_matches_wts(&nd.data, d, node, wts, check_cdata)
                {
                    return Ok(Some(tw_make_hit(&view, d, node, &nd.data, node)));
                }
            }
            Ok(None)
        });
        if let Some(Ok(hit)) = fast_res
            && tw_commit_hit(scope, this, hit, &mut rv)
        {
            return;
        }
    }
    let (Some(root), Some(mut node)) = (
        tw_slot_obj(scope, this, TW_FLD_ROOT),
        tw_slot_obj(scope, this, TW_FLD_CURRENT),
    ) else {
        rv.set_null();
        return;
    };
    let mut steps = 0usize;
    while !node.strict_equals(root.into()) && !tw_stop(scope, &mut steps) {
        let Some(parent) = prop_node(scope, node, "parentNode") else {
            break;
        };
        node = parent;
        let Some(v) = tw_node_verdict(scope, this, node) else {
            return;
        };
        if v == 1 {
            tw_set_current_obj(scope, this, node);
            rv.set(node.into());
            return;
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_tw_traverse_children(scope, args, mut rv) {
    let is_first = args.data().int32_value(scope).unwrap_or(0) == 0;
    let this = args.this();
    let Some(meta) = tw_read_meta(this) else {
        illegal_invocation(scope);
        return;
    };
    if let Some((root_nid, cur_nid, wts)) = tw_fast_params(scope, this, meta) {
        if wts == 0 {
            rv.set_null();
            return;
        }
        let check_cdata = ((wts >> 2) & 1) != ((wts >> 3) & 1);
        let hit = crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
            let view = d.0.read_view();
            let root_id = diting_dom::NodeId::new(root_nid as u32);
            let cur_id = diting_dom::NodeId::new(cur_nid as u32);
            let edge = |n: &diting_dom::tree::Node| {
                if is_first { n.first_child } else { n.last_child }
            };
            let step = |n: &diting_dom::tree::Node| {
                if is_first {
                    n.next_sibling
                } else {
                    n.prev_sibling
                }
            };
            let mut node_opt = view.get(cur_id).and_then(edge);
            let mut steps = 0usize;
            while let Some(mut node) = node_opt {
                if steps >= 262_144 {
                    break;
                }
                steps += 1;
                if let Some(nd) = view.get(node)
                    && tw_node_data_matches_wts(&nd.data, d, node, wts, check_cdata)
                {
                    return Some(tw_make_hit(&view, d, node, &nd.data, node));
                }
                if let Some(child) = view.get(node).and_then(edge) {
                    node_opt = Some(child);
                    continue;
                }
                node_opt = loop {
                    if let Some(sib) = view.get(node).and_then(step) {
                        break Some(sib);
                    }
                    let parent = view.get(node).and_then(|n| n.parent)?;
                    if parent == root_id || parent == cur_id {
                        return None;
                    }
                    node = parent;
                };
            }
            None
        })
        .flatten();
        if tw_commit_hit(scope, this, hit, &mut rv) {
            return;
        }
    }
    let (edge, step) = if is_first {
        ("firstChild", "nextSibling")
    } else {
        ("lastChild", "previousSibling")
    };
    let (Some(root), Some(cur)) = (
        tw_slot_obj(scope, this, TW_FLD_ROOT),
        tw_slot_obj(scope, this, TW_FLD_CURRENT),
    ) else {
        rv.set_null();
        return;
    };
    let mut node_opt = prop_node(scope, cur, edge);
    let mut steps = 0usize;
    while let Some(mut node) = node_opt {
        if tw_stop(scope, &mut steps) {
            break;
        }
        let Some(v) = tw_node_verdict(scope, this, node) else {
            return;
        };
        if v == 1 {
            tw_set_current_obj(scope, this, node);
            rv.set(node.into());
            return;
        }
        if v == 3
            && let Some(child) = prop_node(scope, node, edge)
        {
            node_opt = Some(child);
            continue;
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
    let this = args.this();
    let Some(meta) = tw_read_meta(this) else {
        illegal_invocation(scope);
        return;
    };
    if let Some((root_nid, cur_nid, wts)) = tw_fast_params(scope, this, meta)
        && (meta.1 >= 0 || cur_nid != root_nid)
    {
        if cur_nid == root_nid || wts == 0 {
            rv.set_null();
            return;
        }
        let has_iframes = crate::dom_wrapper::has_child_iframes(scope);
        let check_cdata = ((wts >> 2) & 1) != ((wts >> 3) & 1);
        let fast_res = crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
            let view = d.0.read_view();
            let root_id = diting_dom::NodeId::new(root_nid as u32);
            let mut node = diting_dom::NodeId::new(cur_nid as u32);
            let edge = |n: &diting_dom::tree::Node| {
                if is_next { n.first_child } else { n.last_child }
            };
            let step = |n: &diting_dom::tree::Node| {
                if is_next {
                    n.next_sibling
                } else {
                    n.prev_sibling
                }
            };
            let mut steps = 0usize;
            loop {
                if steps >= 262_144 {
                    return Ok(None);
                }
                steps += 1;
                let mut sibling = view.get(node).and_then(step);
                while let Some(sib) = sibling {
                    if steps >= 262_144 {
                        return Ok(None);
                    }
                    steps += 1;
                    node = sib;
                    if let Some(nd) = view.get(node)
                        && tw_node_data_matches_wts(&nd.data, d, node, wts, check_cdata)
                    {
                        return Ok(Some(tw_make_hit(&view, d, node, &nd.data, node)));
                    }
                    sibling = view
                        .get(node)
                        .and_then(edge)
                        .or_else(|| view.get(node).and_then(step));
                }
                let Some(parent) = view.get(node).and_then(|n| n.parent) else {
                    if has_iframes {
                        return Err(());
                    }
                    return Ok(None);
                };
                node = parent;
                if node == root_id {
                    return if meta.1 < 0 { Err(()) } else { Ok(None) };
                }
                if view
                    .get(node)
                    .is_some_and(|nd| tw_node_data_matches_wts(&nd.data, d, node, wts, check_cdata))
                {
                    return Ok(None);
                }
            }
        });
        if let Some(Ok(hit)) = fast_res
            && tw_commit_hit(scope, this, hit, &mut rv)
        {
            return;
        }
    }
    let (edge, step) = if is_next {
        ("firstChild", "nextSibling")
    } else {
        ("lastChild", "previousSibling")
    };
    let (Some(root), Some(mut node)) = (
        tw_slot_obj(scope, this, TW_FLD_ROOT),
        tw_slot_obj(scope, this, TW_FLD_CURRENT),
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
        if tw_stop(scope, &mut steps) {
            rv.set_null();
            return;
        }
        let mut sibling = prop_node(scope, node, step);
        while let Some(sib) = sibling {
            if tw_stop(scope, &mut steps) {
                rv.set_null();
                return;
            }
            node = sib;
            let Some(v) = tw_node_verdict(scope, this, node) else {
                return;
            };
            if v == 1 {
                tw_set_current_obj(scope, this, node);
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
        let Some(v) = tw_node_verdict(scope, this, node) else {
            return;
        };
        if v == 1 {
            rv.set_null();
            return;
        }
    }
});

webidl_cb!(fn cb_tw_prev_node(scope, args, mut rv) {
    let this = args.this();
    let Some(meta) = tw_read_meta(this) else {
        illegal_invocation(scope);
        return;
    };
    if let Some((root_nid, cur_nid, wts)) = tw_fast_params(scope, this, meta) {
        if (meta.1 >= 0 && cur_nid == root_nid) || wts == 0 {
            rv.set_null();
            return;
        }
        let has_iframes = crate::dom_wrapper::has_child_iframes(scope);
        let check_cdata = ((wts >> 2) & 1) != ((wts >> 3) & 1);
        let fast_res = crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
            let view = d.0.read_view();
            let cap = view.node_slot_count();
            let root_id = diting_dom::NodeId::new(root_nid as u32);
            let mut node = diting_dom::NodeId::new(cur_nid as u32);
            for _ in 0..262_144usize {
                if node == root_id {
                    return if meta.1 < 0 { Err(()) } else { Ok(None) };
                }
                let Some(cur_node) = view.get(node) else {
                    return Ok(None);
                };
                if let Some(prev) = cur_node.prev_sibling {
                    node = prev;
                    for _ in 0..=cap {
                        match view.get(node).and_then(|n| n.last_child) {
                            Some(lc) => node = lc,
                            None => break,
                        }
                    }
                } else if let Some(parent) = cur_node.parent {
                    node = parent;
                } else {
                    if has_iframes {
                        return Err(());
                    }
                    return Ok(None);
                }
                if let Some(nd) = view.get(node)
                    && tw_node_data_matches_wts(&nd.data, d, node, wts, check_cdata)
                {
                    return Ok(Some(tw_make_hit(&view, d, node, &nd.data, node)));
                }
                if node == root_id {
                    return if meta.1 < 0 { Err(()) } else { Ok(None) };
                }
            }
            Ok(None)
        });
        if let Some(Ok(hit)) = fast_res
            && tw_commit_hit(scope, this, hit, &mut rv)
        {
            return;
        }
    }
    let (Some(root), Some(mut node)) = (
        tw_slot_obj(scope, this, TW_FLD_ROOT),
        tw_slot_obj(scope, this, TW_FLD_CURRENT),
    ) else {
        rv.set_null();
        return;
    };
    let mut steps = 0usize;
    while !node.strict_equals(root.into()) && !tw_stop(scope, &mut steps) {
        let mut sibling = prop_node(scope, node, "previousSibling");
        while let Some(sib) = sibling {
            if tw_stop(scope, &mut steps) {
                rv.set_null();
                return;
            }
            node = sib;
            let Some(mut v) = tw_node_verdict(scope, this, node) else {
                return;
            };
            while v != 2 {
                if tw_stop(scope, &mut steps) {
                    rv.set_null();
                    return;
                }
                let Some(last) = prop_node(scope, node, "lastChild") else {
                    break;
                };
                node = last;
                let Some(nv) = tw_node_verdict(scope, this, node) else {
                    return;
                };
                v = nv;
            }
            if v == 1 {
                tw_set_current_obj(scope, this, node);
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
        let Some(v) = tw_node_verdict(scope, this, node) else {
            return;
        };
        if v == 1 {
            tw_set_current_obj(scope, this, node);
            rv.set(node.into());
            return;
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_tw_next_node(scope, args, mut rv) {
    let this = args.this();
    let Some(meta) = tw_read_meta(this) else {
        illegal_invocation(scope);
        return;
    };
    // Pure-Rust bitmask fast path when `filter == null` (e.g. Lit's hot
    // `createTreeWalker(document, 129)` on both main `Document` and `_IframeDocument`):
    // reads packed internal fields directly, walks DomReadView in a single borrow,
    // and wraps ONLY the accepted node.
    if let Some((root_nid, cur_nid, wts, include_start)) = tw_next_fast_params(scope, this, meta) {
        if wts == 0 {
            rv.set_null();
            return;
        }
        let check_cdata = ((wts >> 2) & 1) != ((wts >> 3) & 1);
        let hit = crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
            let view = d.0.read_view();
            let cap = view.node_slot_count();
            let root_id = diting_dom::NodeId::new(root_nid as u32);
            let mut cur_id = diting_dom::NodeId::new(cur_nid as u32);
            let mut cur_node = view.get(cur_id)?;
            if include_start && tw_node_data_matches_wts(&cur_node.data, d, cur_id, wts, check_cdata)
            {
                return Some(tw_make_hit(&view, d, cur_id, &cur_node.data, cur_id));
            }
            for _ in 0..262_144usize {
                let next_id = if let Some(child) = cur_node.first_child {
                    child
                } else {
                    let mut n_id = cur_id;
                    let mut n_ref = cur_node;
                    let mut found = None;
                    for _ in 0..=cap {
                        if n_id == root_id {
                            break;
                        }
                        if let Some(sib) = n_ref.next_sibling {
                            found = Some(sib);
                            break;
                        }
                        let p = n_ref.parent?;
                        n_id = p;
                        n_ref = view.get(p)?;
                    }
                    found?
                };
                cur_id = next_id;
                cur_node = view.get(cur_id)?;
                if tw_node_data_matches_wts(&cur_node.data, d, cur_id, wts, check_cdata) {
                    return Some(tw_make_hit(&view, d, cur_id, &cur_node.data, cur_id));
                }
            }
            None
        })
        .flatten();
        if tw_commit_hit(scope, this, hit, &mut rv) {
            return;
        }
    }
    let (Some(root), Some(cur)) = (
        tw_slot_obj(scope, this, TW_FLD_ROOT),
        tw_slot_obj(scope, this, TW_FLD_CURRENT),
    ) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let mut node_opt = call_dom_walk(scope, global, "next_in_subtree", root, cur);
    let mut steps = 0usize;
    while let Some(node) = node_opt {
        if tw_stop(scope, &mut steps) {
            break;
        }
        let Some(v) = tw_node_verdict(scope, this, node) else {
            return;
        };
        if v == 1 {
            tw_set_current_obj(scope, this, node);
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
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_NI_STATE) else { illegal_invocation(scope); return; };
    let (Some(root), Some(mut node)) = (prop_node(scope, st, "root"), prop_node(scope, st, "referenceNode")) else { rv.set_null(); return; };
    let (bk, rk, cnk, cbk, ifk) = (istr(scope, b"pointerBeforeReferenceNode"), istr(scope, b"referenceNode"), istr(scope, b"_candNode"), istr(scope, b"_candBefore"), istr(scope, b"_inFlight"));
    let mut before = st.get(scope, bk.into()).map(|v| v.boolean_value(scope)).unwrap_or(true);
    let global = scope.get_current_context().global(scope);
    let (fl, tr) = (v8::Boolean::new(scope, false), v8::Boolean::new(scope, true));
    let accepted_node;
    loop {
        if forward == before {
            before = !before;
        } else {
            let Some(next) = call_dom_walk(scope, global, if forward { "next_in_subtree" } else { "prev_in_subtree" }, root, node) else {
                let _ = st.set(scope, ifk.into(), fl.into());
                rv.set_null();
                return;
            };
            node = next;
        }
        let _ = st.set(scope, cnk.into(), node.into());
        let _ = st.set(scope, cbk.into(), v8::Boolean::new(scope, before).into());
        let _ = st.set(scope, ifk.into(), tr.into());
        let Some(v) = node_verdict(scope, st, node) else { return; };
        let cand_node = prop_node(scope, st, "_candNode").unwrap_or(node);
        let cand_before = st.get(scope, cbk.into()).map(|x| x.boolean_value(scope)).unwrap_or(before);
        if v == 1 {
            accepted_node = node;
            (node, before) = (cand_node, cand_before);
            break;
        }
        (node, before) = (cand_node, cand_before);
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
    let root_is_node = as_obj(root)
        .is_some_and(|o| crate::dom_wrapper::dom_node_brand_fast(o).is_some())
        || is_instance_of_global(scope, global, root, "Node");
    if !root_is_node {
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
    let alloc = priv_get_obj(scope, global, b"diting#s:tw_alloc").and_then(as_fn).or_else(|| {
        let tp = priv_get_obj(scope, global, b"diting#s:tw_proto")?;
        let tmpl = v8::FunctionTemplate::builder_raw(crate::dom_wrapper::cb_dom_alloc).build(scope);
        tmpl.instance_template(scope).set_internal_field_count(TW_PACKED_FIELD_COUNT);
        let f = tmpl.get_function(scope)?;
        f.set(scope, istr(scope, b"prototype").into(), tp.into());
        priv_set(scope, global, b"diting#s:tw_alloc", f.into());
        Some(f)
    })?;
    let w = alloc.new_instance(scope, &[])?;
    let root_nid = as_obj(root).and_then(|o| {
        crate::dom_wrapper::dom_node_nid_and_brand_fast(o)
            .map(|(n, _)| n)
            .or_else(|| crate::dom_wrapper::dom_node_nid(scope, o))
    }).unwrap_or(-1);
    let flags = if filter.is_null_or_undefined() { 0 } else { TW_FLAG_HAS_FILTER };
    tw_set_aligned(w, 0, tw_pack_nid(root_nid, flags));
    tw_set_aligned(w, 1, tw_pack_nid(root_nid, 0));
    tw_set_aligned(w, 2, (wts as usize) << 1);
    w.set_internal_field(TW_FLD_ROOT, root.into());
    w.set_internal_field(TW_FLD_CURRENT, root.into());
    w.set_internal_field(TW_FLD_FILTER, filter.into());
    rv.set(w.into());
});

webidl_cb!(fn cb_doc_create_ni(scope, args, mut rv) -> Option<()> {
    let (root, wts, filter) = parse_create_args(scope, &args, "createNodeIterator")?;
    let global = scope.get_current_context().global(scope);
    let np = priv_get_obj(scope, global, b"diting#s:ni_proto")?;
    let it = object_create(scope, np)?;
    let st = v8::Object::new(scope);
    for (k, v) in [
        ("root", root), ("referenceNode", root),
        ("pointerBeforeReferenceNode", v8::Boolean::new(scope, true).into()),
        ("whatToShow", v8::Integer::new_from_unsigned(scope, wts).into()),
        ("filter", filter),
    ] {
        let _ = st.set(scope, istr(scope, k.as_bytes()).into(), v);
    }
    priv_set(scope, it, PRIV_NI_STATE, st.into());
    let list = priv_get_arr(scope, global, b"diting#g:activeNodeIters").unwrap_or_else(|| {
        let a = v8::Array::new(scope, 0);
        priv_set(scope, global, b"diting#g:activeNodeIters", a.into());
        a
    });
    let entry: Local<v8::Value> = global.get(scope, istr(scope, b"WeakRef").into())
        .and_then(as_fn).and_then(|wr| wr.new_instance(scope, &[st.into()]))
        .map(Into::into).unwrap_or_else(|| st.into());
    let len = list.length();
    list.set_index(scope, len, entry);
    rv.set(it.into());
});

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
    let (deref_k, ifk) = (istr(scope, b"deref"), istr(scope, b"_inFlight"));
    let (mut alive, mut pruned) = (Vec::with_capacity(len as usize), false);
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
            let sf = (prop == "currentNode")
                .then(|| {
                    make_native_fn_fast(
                        scope,
                        cb_tw_current_set,
                        std::slice::from_ref(&FAST_TW_CURRENT_SET.0),
                        "set currentNode",
                        1,
                        None,
                    )
                })
                .flatten();
            define_accessor(
                scope,
                &h,
                tp,
                istr(scope, prop.as_bytes()).into(),
                gf,
                sf,
                true,
                true,
            );
        }
        define_method_on(scope, tp, "parentNode", 0, cb_tw_parent_node, None);
        for (name, flag, cb) in [
            ("firstChild", 0, cb_tw_traverse_children as _),
            ("lastChild", 1, cb_tw_traverse_children as _),
            ("previousSibling", 0, cb_tw_traverse_siblings as _),
            ("nextSibling", 1, cb_tw_traverse_siblings as _),
        ] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, flag).into();
            define_method_on(scope, tp, name, 0, cb, Some(dv));
        }
        define_method_on(scope, tp, "previousNode", 0, cb_tw_prev_node, None);
        define_method_on(scope, tp, "nextNode", 0, cb_tw_next_node, None);
        seal_iface(scope, ctor_obj, tp);
        tp
    });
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
                define_accessor(
                    scope,
                    &h,
                    np,
                    istr(scope, prop.as_bytes()).into(),
                    Some(gf),
                    None,
                    true,
                    true,
                );
            }
        }
        define_method_on(scope, np, "detach", 0, cb_ni_detach, None);
        for (name, flag) in [("nextNode", 1), ("previousNode", 0)] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, flag).into();
            define_method_on(scope, np, name, 0, cb_ni_traverse, Some(dv));
        }
        seal_iface(scope, ctor_obj, np);
        np
    });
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
                let ks = istr(scope, k.as_bytes());
                if let Some(v) = prev.get(scope, ks.into())
                    && v.is_number()
                {
                    let _ = nf_obj.define_own_property(
                        scope,
                        ks.into(),
                        v,
                        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
                    );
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

#[cfg(test)]
mod tests {
    #[test]
    fn v8_turbofan_treewalker_current_node_fast_api_and_bad_receivers() {
        use super::install_treewalker_api;
        use diting_runtime::vm::Vm;

        let mut vm = Vm::new();
        let _realm = crate::attach_realm_state(&mut vm);
        let tree = diting_dom::parse_html(
            "<!doctype html><body><div id='r'><span></span><!--lit$1--><b></b><!--lit$2--></div></body>",
        );
        let root_id = tree.get_element_by_id("r").expect("root div");
        let root_nid = root_id.raw() as i32;
        let first_el_nid = tree
            .with_node(root_id, |n| n.first_child)
            .flatten()
            .expect("span")
            .raw() as i32;
        crate::set_dom_tree(&mut vm, Some(tree));

        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            let global = scope.get_current_context().global(scope);
            let prep = v8::String::new(
                scope,
                r#"
                globalThis.Node = function Node() {};
                globalThis.Document = function Document() {};
                globalThis.__spanProto = Object.create(Node.prototype);
                __spanProto.__kind = 'span';
                globalThis.__bProto = Object.create(Node.prototype);
                __bProto.__kind = 'b';
                globalThis.__commentProto = Object.create(Node.prototype);
                __commentProto.__kind = 'comment';
                globalThis.__divProto = Object.create(Node.prototype);
                __divProto.__kind = 'div';
                "#,
            )
            .unwrap();
            v8::Script::compile(scope, prep, None).unwrap().run(scope).unwrap();
            install_treewalker_api(scope, global);

            fn get_proto<'s>(
                sc: &mut v8::PinScope<'s, '_>,
                global: v8::Local<'_, v8::Object>,
                name: &str,
            ) -> v8::Local<'s, v8::Object> {
                let k = v8::String::new(sc, name).unwrap();
                global
                    .get(sc, k.into())
                    .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                    .unwrap()
            }
            let div_proto = get_proto(scope, global, "__divProto");
            let span_proto = get_proto(scope, global, "__spanProto");
            let b_proto = get_proto(scope, global, "__bProto");
            let cmt_proto = get_proto(scope, global, "__commentProto");

            let (cmt_t, cmt_f) = crate::dom_wrapper::build_dom_obj_template(scope, cmt_proto).unwrap();
            crate::dom_wrapper::store_leaf_dom_template(scope, 0, cmt_t, cmt_f);
            for (tag, proto) in [("div", div_proto), ("span", span_proto), ("b", b_proto)] {
                let tid = crate::dom_wrapper::known_html_tag_id(tag);
                let (t, f) = crate::dom_wrapper::build_dom_obj_template(scope, proto).unwrap();
                crate::dom_wrapper::store_html_tag_template(scope, tid, t, f);
            }

            let div_tid = crate::dom_wrapper::known_html_tag_id("div");
            let span_tid = crate::dom_wrapper::known_html_tag_id("span");
            let root_tmpl = crate::dom_wrapper::cached_html_tag_template(scope, div_tid).unwrap();
            let span_tmpl = crate::dom_wrapper::cached_html_tag_template(scope, span_tid).unwrap();
            let root_el = crate::dom_wrapper::alloc_dom_node_from_template(
                scope,
                root_tmpl,
                root_nid,
                crate::dom_wrapper::dom_brand_with_tag(
                    crate::dom_wrapper::DOM_BRAND_ELEMENT | crate::dom_wrapper::DOM_BRAND_HTML,
                    div_tid,
                ),
            )
            .unwrap();
            let span_el = crate::dom_wrapper::alloc_dom_node_from_template(
                scope,
                span_tmpl,
                first_el_nid,
                crate::dom_wrapper::dom_brand_with_tag(
                    crate::dom_wrapper::DOM_BRAND_ELEMENT | crate::dom_wrapper::DOM_BRAND_HTML,
                    span_tid,
                ),
            )
            .unwrap();
            crate::dom_wrapper::wrapper_insert_strong(scope, root_nid, root_el);
            crate::dom_wrapper::wrapper_insert_strong(scope, first_el_nid, span_el);
            let rk = v8::String::new(scope, "__root").unwrap();
            let sk = v8::String::new(scope, "__span").unwrap();
            let _ = global.set(scope, rk.into(), root_el.into());
            let _ = global.set(scope, sk.into(), span_el.into());

            let src = v8::String::new(
                scope,
                r#"
                (() => {
                    const doc = new Document();
                    const tw = doc.createTreeWalker(__root, 129);
                    function hotReset(n) {
                        for (let i = 0; i < n; i++) {
                            tw.currentNode = (i & 1) ? __span : __root;
                        }
                    }
                    // Exceed TurboFan tier-up threshold (15,000 iterations).
                    hotReset(15000);
                    tw.currentNode = __root;
                    if (tw.currentNode !== __root) throw new Error('currentNode mismatch');

                    // Single-borrow fast wrap must resolve cached span, Comment, b, and Comment via templates.
                    const seen = [];
                    let cur;
                    while ((cur = tw.nextNode())) {
                        seen.push(cur.__kind);
                    }
                    if (seen.join(',') !== 'span,comment,b,comment') {
                        throw new Error('walk=' + seen.join(','));
                    }

                    // Bad receiver and non-Node value must throw TypeError after TurboFan tier-up.
                    const set = Object.getOwnPropertyDescriptor(TreeWalker.prototype, 'currentNode').set;
                    let badRecvThrew = false;
                    try { set.call({}, __root); } catch (e) { badRecvThrew = e instanceof TypeError; }
                    if (!badRecvThrew) throw new Error('bad receiver did not throw');

                    let nonNodeThrew = false;
                    try { tw.currentNode = { nodeType: 1 }; } catch (e) { nonNodeThrew = e instanceof TypeError; }
                    if (!nonNodeThrew) throw new Error('non-Node did not throw');
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
            let out = v8::Script::compile(scope, src, None)
                .unwrap()
                .run(scope)
                .unwrap()
                .to_rust_string_lossy(scope);
            assert_eq!(out, "ok");
        });
    }

    #[test]
    fn iframe_document_root_fast_walk_detached_fragment_and_doc_root() {
        use super::install_treewalker_api;
        use diting_dom::NodeData;
        use diting_dom::diting_html5ever::local_name;
        use diting_runtime::vm::Vm;

        let mut vm = Vm::new();
        let _realm = crate::attach_realm_state(&mut vm);
        let tree = diting_dom::parse_html("<!doctype html><body></body>");
        // Detached iframe documentElement `<html><body><!--i1--><span>hi</span></body></html>`.
        let html_id = tree.new_plain_html_element(local_name!("html"), false);
        let body_id = tree.new_plain_html_element(local_name!("body"), false);
        let icmt_id = tree.new_node(NodeData::Comment {
            contents: "i1".to_string(),
        });
        let ispan_id = tree.new_plain_html_element(local_name!("span"), false);
        let itxt_id = tree.new_node(NodeData::Text {
            contents: "hi".to_string(),
        });
        tree.append_child(ispan_id, itxt_id);
        tree.append_child(body_id, icmt_id);
        tree.append_child(body_id, ispan_id);
        tree.append_child(html_id, body_id);

        // Detached Lit template DocumentFragment: `<!--lit$1--><div>txt<span></span><!--lit$2--></div>`.
        let frag_id = tree.new_node(NodeData::DocumentFragment);
        let fcmt1 = tree.new_node(NodeData::Comment {
            contents: "lit$1".to_string(),
        });
        let fdiv = tree.new_plain_html_element(local_name!("div"), false);
        let ftxt = tree.new_node(NodeData::Text {
            contents: "skip-me".to_string(),
        });
        let fspan = tree.new_plain_html_element(local_name!("span"), false);
        let fcmt2 = tree.new_node(NodeData::Comment {
            contents: "lit$2".to_string(),
        });
        tree.append_child(fdiv, ftxt);
        tree.append_child(fdiv, fspan);
        tree.append_child(fdiv, fcmt2);
        tree.append_child(frag_id, fcmt1);
        tree.append_child(frag_id, fdiv);

        let html_nid = html_id.raw() as i32;
        let frag_nid = frag_id.raw() as i32;
        crate::set_dom_tree(&mut vm, Some(tree));

        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            let global = scope.get_current_context().global(scope);
            let prep = v8::String::new(
                scope,
                r#"
                globalThis.Node = function Node() {};
                globalThis.Document = function Document() {};
                Document.prototype = Object.create(Node.prototype);
                for (const k of ['html', 'body', 'div', 'span', 'comment', 'frag']) {
                    const p = Object.create(Node.prototype);
                    p.__kind = k;
                    globalThis['__' + k + 'Proto'] = p;
                }
                globalThis.__iframeDoc = Object.create(Document.prototype);
                __iframeDoc.__kind = 'iframeDoc';
                "#,
            )
            .unwrap();
            v8::Script::compile(scope, prep, None).unwrap().run(scope).unwrap();
            install_treewalker_api(scope, global);

            fn get_obj<'s>(
                sc: &mut v8::PinScope<'s, '_>,
                global: v8::Local<'_, v8::Object>,
                name: &str,
            ) -> v8::Local<'s, v8::Object> {
                let k = v8::String::new(sc, name).unwrap();
                global
                    .get(sc, k.into())
                    .and_then(|v| v8::Local::<v8::Object>::try_from(v).ok())
                    .unwrap()
            }
            let iframe_doc = get_obj(scope, global, "__iframeDoc");
            let iframe_win = v8::Object::new(scope);
            let proto_map = v8::Map::new(scope);
            let rid = crate::dom_wrapper::register_creation_realm(scope, iframe_win, proto_map);
            let cmt_p = get_obj(scope, global, "__commentProto");
            let frag_p = get_obj(scope, global, "__fragProto");
            let (ct, cf) = crate::dom_wrapper::build_dom_obj_template(scope, cmt_p).unwrap();
            crate::dom_wrapper::store_realm_leaf_template(scope, rid, 0, ct, cf);
            let (ft, ff) = crate::dom_wrapper::build_dom_obj_template(scope, frag_p).unwrap();
            crate::dom_wrapper::store_leaf_dom_template(scope, 2, ft, ff);
            for (tag, pname) in [
                ("html", "__htmlProto"),
                ("body", "__bodyProto"),
                ("div", "__divProto"),
                ("span", "__spanProto"),
            ] {
                let tid = crate::dom_wrapper::known_html_tag_id(tag);
                let p = get_obj(scope, global, pname);
                let (t, f) = crate::dom_wrapper::build_dom_obj_template(scope, p).unwrap();
                crate::dom_wrapper::store_realm_html_tag_template(scope, rid, tid, t, f);
            }

            let html_tid = crate::dom_wrapper::known_html_tag_id("html");
            let html_tmpl =
                crate::dom_wrapper::cached_realm_html_tag_template(scope, rid, html_tid).unwrap();
            let html_el = crate::dom_wrapper::alloc_dom_node_from_template(
                scope,
                html_tmpl,
                html_nid,
                crate::dom_wrapper::dom_brand_with_tag(
                    crate::dom_wrapper::DOM_BRAND_ELEMENT | crate::dom_wrapper::DOM_BRAND_HTML,
                    html_tid,
                ),
            )
            .unwrap();
            let frag_tmpl = crate::dom_wrapper::cached_leaf_dom_template(scope, 2).unwrap();
            let frag_el = crate::dom_wrapper::alloc_dom_node_from_template(
                scope,
                frag_tmpl,
                frag_nid,
                crate::dom_wrapper::DOM_BRAND_FRAGMENT,
            )
            .unwrap();
            crate::dom_wrapper::wrapper_insert_strong(scope, html_nid, html_el);
            crate::dom_wrapper::wrapper_insert_weak(scope, frag_nid, frag_el);
            crate::dom_wrapper::stamp_subtree_creation_realm(scope, html_nid, rid, true);
            crate::dom_wrapper::stamp_subtree_creation_realm(scope, frag_nid, rid, true);
            crate::dom_wrapper::set_iframe_doc_root_flag(scope, html_el, true);

            crate::dom_wrapper::iframe_fast_register_doc(
                scope, iframe_doc, None, -1, true, false,
            );
            crate::dom_wrapper::iframe_fast_set_doc_root_nid(scope, iframe_doc, html_nid);
            crate::dom_wrapper::iframe_fast_set_doc_realm(scope, iframe_doc, rid);
            let fk = v8::String::new(scope, "__frag").unwrap();
            let _ = global.set(scope, fk.into(), frag_el.into());
            // Verify fast path does NOT need `_root` JS property lookup at all on `nextNode()`!

            let src = v8::String::new(
                scope,
                r#"
                (() => {
                    const tw = __iframeDoc.createTreeWalker(__iframeDoc, 129, null);
                    // 1. Walk starting at `_IframeDocument` (no `_nid`, `include_start = true`).
                    const docSeen = [];
                    let n;
                    while ((n = tw.nextNode())) docSeen.push(n.__kind);
                    if (docSeen.join(',') !== 'html,body,comment,span') {
                        throw new Error('docWalk=' + docSeen.join(','));
                    }
                    // 2. Lit hot path: `currentNode = detachedFragment`, walk elements + comments, skip text.
                    tw.currentNode = __frag;
                    const fragSeen = [];
                    while ((n = tw.nextNode())) fragSeen.push(n.__kind);
                    if (fragSeen.join(',') !== 'comment,div,span,comment') {
                        throw new Error('fragWalk=' + fragSeen.join(','));
                    }
                    // 3. Reverse walk inside detached fragment skips Text and stops at null (not fragment root).
                    const revSeen = [];
                    while ((n = tw.previousNode())) revSeen.push(n.__kind);
                    if (revSeen.join(',') !== 'span,div,comment') {
                        throw new Error('revWalk=' + revSeen.join(','));
                    }
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
            let out = v8::Script::compile(scope, src, None)
                .unwrap()
                .run(scope)
                .unwrap()
                .to_rust_string_lossy(scope);
            assert_eq!(out, "ok");
        });
    }
}
