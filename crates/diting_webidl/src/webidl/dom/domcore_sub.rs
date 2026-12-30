//! Native `DocumentFragment`, `DocumentType`, `HTMLDocument`,
//! `ShadowRoot` (incl. `adoptedStyleSheets` & 刀66 members), `XMLDocument`,
//! `MathMLElement`, `EventTarget` prototype linkage, `__diting_dom_deferred`
//! drain, and [`install_domcore`].
//!
//! Replaces lines 2061–2164, 2210–2284, 2304–2351, 2485–2493, 2670–2698 of `domcore.js`.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    owner_doc_get, priv_call, priv_get, priv_get_bool, priv_get_set, priv_set, priv_set_bool,
    webidl_cb,
};
use v8::{Local, Name, PropertyDescriptor};

use super::dom_wrap_sel::wrap_nid_fast;
use super::domcore_chardata::{cb_const_int_get, cb_const_str_get};
use super::domcore_doc::install_document;
use super::domcore_elem::install_element;
use super::domcore_node::{
    cb_dom_nid_ctor, install_node_and_chardata, is_native_shadow_root, nid_i32, nid_val,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::html::htmlelem_core::{build_elem_sub_ctor, def_own_hidden, new_target_name};
use crate::webidl::svg::svg_values::{
    svg_dacc, svg_dmth, svg_proto, svg_throw_dom, svg_throw_type,
};

const PRIV_SR_SEL: &[u8] = b"diting#sr_sel";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_doc_frag_ctor, cb_frag_by_id, cb_frag_clone_node, cb_doctype_ctor, cb_doctype_get,
    cb_htmldoc_ctor, cb_mathml_ctor, cb_shadow_root_ctor, cb_sr_get, cb_sr_inner_html_set,
    cb_sr_clone_node, cb_sr_set_html_unsafe, cb_sr_get_html, cb_sr_adopted_get,
    cb_sr_adopted_set, cb_sr_k66_null_get, cb_sr_k66_noop_set, cb_sr_onslotchange_get,
    cb_sr_onslotchange_set, cb_sr_get_selection,
);

crate::webidl::core::v8_util::ext_refs!(pub(crate) EXTRA_EXTERNAL_REFS => cb_sr_from_point);

// ---------- DocumentFragment ------------------------------------------------

webidl_cb!(fn cb_doc_frag_ctor(scope, args) -> Option<()> {
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'DocumentFragment': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let nid_i = crate::dom_direct::with_dom_tree(scope, |h| h.create_document_fragment())?;
    let this = args.this();
    crate::dom_wrapper::write_dom_fields(
        scope,
        this,
        nid_i,
        crate::dom_wrapper::DOM_BRAND_FRAGMENT,
    );
    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, this);
});

webidl_cb!(fn cb_frag_by_id(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "DocumentFragment",
        "getElementById",
    ) {
        return None;
    }
    let ns = args.get(0).to_string(scope)?;
    if ns.length() == 0 {
        rv.set_null();
        return None;
    }
    let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 128];
    let needle = ns.to_rust_cow_lossy(scope, &mut buf);
    let raw_this = args.this();
    if let Some((frag_nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, raw_this)
        && frag_nid >= 0
        && (brand
            & (crate::dom_wrapper::DOM_BRAND_FRAGMENT | crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT))
            != 0
        && (!needle.contains('\u{FFFD}') || !crate::dom_wrapper::has_surrogate_attrs(scope))
        && let Some(found) = crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
            d.0.get_element_by_id_within(diting_dom::NodeId::new(frag_nid as u32), needle.as_ref())
        })
    {
        if let Some(found_nid) = found {
            let global = scope.get_current_context().global(scope);
            let top_g = if crate::dom_wrapper::has_child_iframes(scope) {
                crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                    .unwrap_or(global)
            } else {
                global
            };
            let res = wrap_nid_fast(scope, top_g, found_nid.raw() as i32);
            let final_v = if raw_this.is_proxy() {
                crate::webidl::core::world_membrane::wrap_if_receiver_is_membrane(
                    scope, global, raw_this, res,
                )
            } else {
                res
            };
            rv.set(final_v);
        } else {
            rv.set_null();
        }
        return None;
    }
    let mut stack: Vec<Local<v8::Object>> = Vec::new();
    if let Some(cn) = get_prop(scope, raw_this, "childNodes")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, cn, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in (0..len).rev() {
            if let Some(o) = cn
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                stack.push(o);
            }
        }
    }
    while let Some(node) = stack.pop() {
        let raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, node).unwrap_or(node);
        if get_prop(scope, raw, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
            && crate::webidl::svg::svg_values::el_get_attr(scope, raw, "id").as_deref()
                == Some(needle.as_ref())
        {
            rv.set(node.into());
            return None;
        }
        if let Some(cn) =
            get_prop(scope, raw, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, cn, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in (0..len).rev() {
                if let Some(o) = cn
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    stack.push(o);
                }
            }
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_frag_clone_node(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let deep = args.get(0).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    let scan_ce = deep && super::domcore_scan::ce_ever_fast(scope, global);
    let check_is = scan_ce && super::custom_elements_core::ce_extends_ever(scope, global);
    if let Some((nid_i, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
        && let Some((cn_nid, ce_nids)) =
            crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
                let cn = c.clone_node(dom, nid_i, deep);
                if cn < 0 {
                    return (-1, Vec::new());
                }
                let ce_nids = if scan_ce {
                    super::custom_elements_core::ce_collect_candidate_nids_in_dom(
                        dom,
                        c,
                        diting_dom::NodeId::new(cn as u32),
                        false,
                        check_is,
                    )
                } else {
                    Vec::new()
                };
                (cn, ce_nids)
            })
            .filter(|(n, _)| *n >= 0)
    {
        let c = wrap_nid_fast(scope, global, cn_nid);
        if !ce_nids.is_empty() && c.boolean_value(scope) {
            let known_main = !crate::dom_wrapper::has_child_iframes(scope)
                && owner_doc_get(scope, this.into()).is_none();
            super::custom_elements_core::upgrade_ce_nids_direct(scope, global, &ce_nids, known_main);
        }
        rv.set(c);
        return None;
    }
    let a1 = nid_val(scope, this);
    if !a1.is_null_or_undefined() {
        if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, a1) {
            return None;
        }
        let nid_i = a1.int32_value(scope).unwrap_or(-1);
        if let Some(cn_nid) =
            crate::dom_core::with_dom_core_and_tree(scope, |c, dom| c.clone_node(dom, nid_i, deep))
            && cn_nid >= 0
        {
            let c = wrap_nid_fast(scope, global, cn_nid);
            if deep
                && c.boolean_value(scope)
                && super::domcore_scan::ce_ever_fast(scope, global)
                && super::custom_elements_core::subtree_may_have_custom_elements(
                    scope, cn_nid, false,
                )
            {
                let bf = v8::Boolean::new(scope, false);
                let _ = call_global(scope, global, "__upgradeCustomElementsIn", &[c, bf.into()]);
            }
            rv.set(c);
            return None;
        }
    }
    let doc = get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let frag = call_method(scope, doc, "createDocumentFragment", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if deep
        && let Some(kids) =
            get_prop(scope, this, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, kids, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let bt = v8::Boolean::new(scope, true);
            for i in 0..len {
                if let Some(ko) = kids
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    && let Some(cl) = call_method(scope, ko, "cloneNode", &[bt.into()])
                        .filter(|v| v.boolean_value(scope))
                    {
                        let _ = call_method(scope, frag, "appendChild", &[cl]);
                    }
            }
        }
    rv.set(frag.into());
});

// ---------- DocumentType / HTMLDocument / MathMLElement ---------------------

webidl_cb!(fn cb_doctype_ctor(scope, args) {
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'DocumentType': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    svg_throw_type(
        scope,
        "Failed to construct 'DocumentType': Illegal constructor",
    );
});

// mode: 0=_name, 1=_publicId, 2=_systemId, 3=nodeValue(null), 4=ownerDocument
webidl_cb!(fn cb_doctype_get(scope, args, mut rv) {
    let this = args.this();
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => {
            rv_opt(&mut rv, get_prop(scope, this, "_name"));
        }
        1 => {
            rv_opt(&mut rv, get_prop(scope, this, "_publicId"));
        }
        2 => {
            rv_opt(&mut rv, get_prop(scope, this, "_systemId"));
        }
        3 => rv.set_null(),
        _ => {
            let global = scope.get_current_context().global(scope);
            let od_hit = owner_doc_get(scope, this.into()).filter(|v| v.is_object());
            if let Some(od) = od_hit
                .or_else(|| {
                    get_prop(scope, this, "_ownerDocument").filter(|v| v.boolean_value(scope))
                })
                .or_else(|| get_prop(scope, global, "document"))
            {
                rv.set(od);
            }
        }
    }
});

webidl_cb!(fn cb_htmldoc_ctor(scope, args) {
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'HTMLDocument': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let nm = new_target_name(scope, args.new_target(), "HTMLDocument");
    svg_throw_type(
        scope,
        &format!("Failed to construct '{nm}': Illegal constructor"),
    );
});

webidl_cb!(fn cb_mathml_ctor(scope, args) {
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'MathMLElement': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let nm = new_target_name(scope, args.new_target(), "?");
    svg_throw_type(
        scope,
        &format!("Failed to construct '{nm}': Illegal constructor"),
    );
});

// ---------- ShadowRoot ------------------------------------------------------

webidl_cb!(fn cb_shadow_root_ctor(scope, args) {
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'ShadowRoot': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let nm = new_target_name(scope, args.new_target(), "ShadowRoot");
    svg_throw_type(
        scope,
        &format!("Failed to construct '{nm}': Illegal constructor"),
    );
});

// 0=_host, 1=_mode, 2=innerHTML, 3=_delegatesFocus, 4=_slotAssignment,
// 5=_clonable, 6=_serializable, 7=activeElement(null), 8=styleSheets([])
webidl_cb!(fn cb_sr_get(scope, args, mut rv) {
    let this = args.this();
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => {
            rv_opt(&mut rv, get_prop(scope, this, "_host"));
        }
        1 => {
            rv_opt(&mut rv, get_prop(scope, this, "_mode"));
        }
        2 => {
            let Some(nid_i) = nid_i32(scope, this) else {
                crate::webidl::core::convert::illegal_invocation(scope);
                return;
            };
            let s = crate::dom_direct::with_dom_tree_ref(scope, |h| h.inner_html(nid_i)).unwrap_or_default();
            rv.set(v8_str(scope, &s).into());
        }
        3 => {
            rv_opt(&mut rv, get_prop(scope, this, "_delegatesFocus"));
        }
        4 => {
            rv_opt(&mut rv, get_prop(scope, this, "_slotAssignment"));
        }
        5 => {
            rv_opt(&mut rv, get_prop(scope, this, "_clonable"));
        }
        6 => {
            rv_opt(&mut rv, get_prop(scope, this, "_serializable"));
        }
        7 => {
            let global = scope.get_current_context().global(scope);
            let focused = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:focused")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if let Some(mut cur) = focused {
                for _ in 0..64 {
                    let Some(root) = call_method(scope, cur, "getRootNode", &[])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        break;
                    };
                    if root.strict_equals(this.into()) {
                        rv.set(cur.into());
                        return;
                    }
                    if let Some(host) = get_prop(scope, root, "host")
                        .filter(|v| v.is_object() && !v.is_null())
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        cur = host;
                    } else {
                        break;
                    }
                }
            }
            rv.set_null();
        }
        _ => rv.set(v8::Array::new(scope, 0).into()),
    }
});

fn flush_slotchange_cb(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, _args, _rv| {
        let global = scope.get_current_context().global(scope);
        priv_set_bool(scope, global, b"diting#g:slotChangeArmed", false);
        let Some(set_obj) = priv_get_set(scope, global, b"diting#g:pendingSlotChange") else {
            return;
        };
        let arr = set_obj.as_array(scope);
        set_obj.clear();
        let Some(ev_ctor) =
            get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            return;
        };
        let ty = v8_str(scope, "slotchange");
        for i in 0..arr.length() {
            let Some(nid_v) = arr.get_index(scope, i) else {
                continue;
            };
            let Some(slot_obj) = Some::<Local<v8::Value>>(
                crate::webidl::dom::dom_wrap_sel::wrap_val_fast(scope, global, nid_v),
            )
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
                continue;
            };
            let init = v8::Object::new(scope);
            let bt = v8::Boolean::new(scope, true);
            let bk: Local<Name> = v8_str(scope, "bubbles").into();
            let _ = init.set(scope, bk.into(), bt.into());
            if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into(), init.into()]) {
                let _ = call_method(scope, slot_obj, "dispatchEvent", &[ev.into()]);
            }
        }
    });
}

pub(crate) fn enqueue_slotchange_i32s(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sc_nids: &[i32],
) {
    if sc_nids.is_empty() {
        return;
    }
    let set_obj = match priv_get_set(scope, global, b"diting#g:pendingSlotChange") {
        Some(s) => s,
        None => {
            let s = v8::Set::new(scope);
            priv_set(scope, global, b"diting#g:pendingSlotChange", s.into());
            s
        }
    };
    for &nid in sc_nids {
        let nv: Local<v8::Value> = v8::Integer::new(scope, nid).into();
        let _ = set_obj.add(scope, nv);
    }
    let armed = priv_get_bool(scope, global, b"diting#g:slotChangeArmed");
    if !armed {
        priv_set_bool(scope, global, b"diting#g:slotChangeArmed", true);
        if let Some(cb) = v8::Function::new(scope, flush_slotchange_cb) {
            diting_runtime::vm::enqueue_current_microtask(scope, cb);
        }
    }
}

pub(crate) fn enqueue_slotchange_nids(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sc_val: Local<'_, v8::Value>,
) {
    let Ok(sc_arr) = Local::<v8::Array>::try_from(sc_val) else {
        return;
    };
    if sc_arr.length() == 0 {
        return;
    }
    let set_obj = match priv_get_set(scope, global, b"diting#g:pendingSlotChange") {
        Some(s) => s,
        None => {
            let s = v8::Set::new(scope);
            priv_set(scope, global, b"diting#g:pendingSlotChange", s.into());
            s
        }
    };
    for i in 0..sc_arr.length() {
        if let Some(v) = sc_arr.get_index(scope, i) {
            let _ = set_obj.add(scope, v);
        }
    }
    let armed = priv_get_bool(scope, global, b"diting#g:slotChangeArmed");
    if !armed {
        priv_set_bool(scope, global, b"diting#g:slotChangeArmed", true);
        if let Some(cb) = v8::Function::new(scope, flush_slotchange_cb) {
            diting_runtime::vm::enqueue_current_microtask(scope, cb);
        }
    }
}

pub(crate) fn set_sr_html_and_notify(
    scope: &mut v8::PinScope<'_, '_>,
    cmd_name: &str,
    this: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let sv = if val.is_null_or_undefined() {
        v8_str(scope, "")
    } else {
        let Some(s) = val.to_string(scope) else {
            return;
        };
        s
    };
    let global = scope.get_current_context().global(scope);
    if let Some(nid_i) = nid_i32(scope, this) {
        let allow_dsd = cmd_name == "set_html_unsafe";
        let sv_rust = sv.to_rust_string_lossy(scope);
        let had_frames = get_prop(scope, global, "length")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            > 0
            || priv_get(scope, global, b"diting#g:iframeDocCount")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                > 0;
        if let Some((hw, removed_frames, inserted_frames)) =
            crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
                let collect_frames =
                    |dom: &diting_dom::DomTree, sr_id: diting_dom::NodeId| -> Vec<i32> {
                        crate::dom_core::scan::shadow_including_elements(dom, sr_id)
                            .into_iter()
                            .filter(|&id| {
                                id != sr_id
                                && dom
                                    .with_node(id, |node| {
                                        matches!(
                                            &node.data,
                                            diting_dom::NodeData::Element { name, .. }
                                                if matches!(name.local.as_str(), "iframe" | "frame")
                                        )
                                    })
                                    .unwrap_or(false)
                            })
                            .map(|id| id.raw() as i32)
                            .collect()
                    };
                let removed_frames = if had_frames && nid_i >= 0 {
                    collect_frames(dom, diting_dom::NodeId::new(nid_i as u32))
                } else {
                    Vec::new()
                };
                let hw = c.set_inner_html(dom, h, nid_i, &sv_rust, allow_dsd);
                let inserted_frames = if nid_i >= 0 {
                    let sr_id = diting_dom::NodeId::new(nid_i as u32);
                    if dom.shadow_including_root(sr_id) == Some(dom.document()) {
                        collect_frames(dom, sr_id)
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };
                (hw, removed_frames, inserted_frames)
            })
        {
            if crate::dom_wrapper::has_creation_realms(scope) {
                let mut rid = crate::dom_wrapper::node_creation_realm(scope, nid_i);
                if rid == 0 {
                    rid = crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, this);
                }
                if rid != 0 {
                    crate::dom_wrapper::stamp_subtree_creation_realm(scope, nid_i, rid, false);
                }
            }
            if !hw.detached.is_empty() {
                crate::dom_wrapper::wrapper_demote_nids(scope, &hw.detached);
                crate::dom_wrapper::queue_detached_roots_for_gc(scope, &hw.detached_roots);
            }
            if !hw.sc.is_empty() {
                enqueue_slotchange_i32s(scope, global, &hw.sc);
            }
            if !removed_frames.is_empty() {
                let pruned = v8::Array::new(scope, removed_frames.len() as i32);
                for (i, fid) in removed_frames.iter().enumerate() {
                    let fv = v8::Integer::new(scope, *fid);
                    pruned.set_index(scope, i as u32, fv.into());
                }
                let payload = v8::Object::new(scope);
                set_prop(scope, payload, "e", pruned.into());
                let _ = priv_call(
                    scope,
                    global,
                    b"diting#g:pruneRemovedFrames",
                    &[payload.into()],
                );
            }
            if !inserted_frames.is_empty() {
                let f_arr = v8::Array::new(scope, inserted_frames.len() as i32);
                for (i, fid) in inserted_frames.iter().enumerate() {
                    let fv = v8::Integer::new(scope, *fid);
                    f_arr.set_index(scope, i as u32, fv.into());
                }
                let scan_obj = v8::Object::new(scope);
                set_prop(scope, scan_obj, "f", f_arr.into());
                let tr = v8::Boolean::new(scope, true);
                set_prop(scope, scan_obj, "c", tr.into());
                super::domcore_scan::register_iframes_in_host(
                    scope,
                    global,
                    this.into(),
                    scan_obj.into(),
                );
            }
        }
    }
    super::dom_shims_events::on_details_inserted_subtree(scope, global, this, true);
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:scanInsertedSubtreeForCsp",
        &[this.into()],
    );
}

webidl_cb!(fn cb_sr_inner_html_set(scope, args) {
    set_sr_html_and_notify(scope, "set_inner_html", args.this(), args.get(0));
});

webidl_cb!(fn cb_sr_clone_node(scope) {
    svg_throw_dom(
        scope,
        "Failed to execute cloneNode on Node: ShadowRoot nodes are not clonable.",
        "NotSupportedError",
    );
});

webidl_cb!(fn cb_sr_set_html_unsafe(scope, global, args) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "ShadowRoot",
        "setHTMLUnsafe",
    ) {
        return;
    }
    let this = args.this();
    let run_scripts = args.length() > 1
        && crate::webidl::core::v8_util::as_obj(args.get(1))
            .and_then(|o| get_prop(scope, o, "runScripts"))
            .is_some_and(|v| v.boolean_value(scope));
    set_sr_html_and_notify(scope, "set_html_unsafe", this, args.get(0));
    if run_scripts {
        crate::webidl::html::html_insert::run_inserted_scripts_async(scope, global, &[this]);
    }
});

webidl_cb!(fn cb_sr_get_html(scope, global, args, mut rv) {
    if let Some(v) = super::domcore_elem::get_node_html_with_options_native(
        scope,
        global,
        args.this(),
        args.get(0),
    ) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_sr_adopted_get(scope, global, args, mut rv) {
    let v = crate::webidl::cssom::adopted_sheets::get_or_create_adopted_proxy(scope, global, args.this());
    rv.set(v);
});

webidl_cb!(fn cb_sr_adopted_set(scope, args) {
    let this = args.this();
    let val = args.get(0);
    // Fast identity/empty check for plain JS arrays: avoids ObservableArray
    // Proxy creation, iterable collection, and CSS sheet re-analysis when
    // Lit/WebComponents assign `[]` to a fresh root or re-assign identical
    // already-adopted CSSStyleSheet objects in the same order.
    if val.is_array()
        && !val.is_proxy()
        && let Ok(arr) = Local::<v8::Array>::try_from(val)
    {
        let iter_sym = v8::Symbol::get_iterator(scope);
        if arr.has_own_property(scope, iter_sym.into()) != Some(true) {
            let bk = crate::webidl::core::v8_util::istr(scope, b"_adoptedStyleSheets");
            let backing = this
                .get(scope, bk.into())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            let new_len = arr.length();
            if new_len == 0 && backing.is_none_or(|b| b.length() == 0) {
                return;
            }
            if new_len > 0
                && new_len <= 64
                && let Some(b) = backing
                && b.length() == new_len
            {
                let mut same = true;
                for i in 0..new_len {
                    let Some(a_v) = arr.get_index(scope, i) else {
                        return;
                    };
                    match b.get_index(scope, i) {
                        Some(b_v)
                            if a_v.is_object() && !a_v.is_null() && a_v.strict_equals(b_v) => {}
                        _ => {
                            same = false;
                            break;
                        }
                    }
                }
                if same {
                    return;
                }
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let _ = crate::webidl::cssom::adopted_sheets::set_adopted_stylesheets_direct(
        scope, global, this, val, false,
    );
});

fn guard_sr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    if !is_native_shadow_root(scope, global, this.into()) {
        svg_throw_type(scope, "Illegal invocation");
        return false;
    }
    true
}

webidl_cb!(fn cb_sr_k66_null_get(scope, global, args, mut rv) {
    if guard_sr(scope, global, args.this()) {
        rv.set_null();
    }
});

webidl_cb!(fn cb_sr_k66_noop_set(scope, global, args) {
    let _ = guard_sr(scope, global, args.this());
});

webidl_cb!(fn cb_sr_onslotchange_get(scope, args, mut rv) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if !guard_sr(scope, global, this) {
        return;
    }
    let key: Local<Name> = v8_str(scope, "onslotchange").into();
    if let Some(st) =
        get_prop(scope, this, "__onHandlers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && st.has_own_property(scope, key).unwrap_or(false)
            && let Some(v) = st.get(scope, key.into()) {
                rv.set(v);
                return;
            }
    rv.set_null();
});

webidl_cb!(fn cb_sr_onslotchange_set(scope, args) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if !guard_sr(scope, global, this) {
        return;
    }
    let fn_v: Local<v8::Value> = if args.get(0).is_function() {
        crate::native::event_target::stamp_incumbent_on_handler(scope, args.get(0));
        args.get(0)
    } else {
        v8::null(scope).into()
    };
    let st = get_prop(scope, this, "__onHandlers")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| {
            let o = v8::Object::new(scope);
            def_own_hidden(scope, this, "__onHandlers", o.into());
            o
        });
    set_prop(scope, st, "onslotchange", fn_v);
    crate::native::event_target::sync_on_handler_listener(scope, this, "slotchange", fn_v);
});

webidl_cb!(fn cb_sr_get_selection(scope, args, mut rv) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if !guard_sr(scope, global, this) {
        return;
    }
    if let Some(hit) = priv_get(scope, this, PRIV_SR_SEL) {
        rv.set(hit);
        return;
    }
    if let Some(inst) = super::selection::mint_selection(scope, global, this.into()) {
        priv_set(scope, this, PRIV_SR_SEL, inst.into());
        rv.set(inst.into());
    }
});

// mode: 0 = elementFromPoint, 1 = elementsFromPoint
webidl_cb!(fn cb_sr_from_point(scope, args, mut rv) {
    let mname = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "elementFromPoint"
    } else {
        "elementsFromPoint"
    };
    let global = scope.get_current_context().global(scope);
    let recv = get_prop(scope, global, "document")
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| args.this().into());
    if let Some((_, dp)) = svg_proto(scope, global, "Document")
        && let Some(f) =
            get_prop(scope, dp, mname).and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let mut argv = Vec::with_capacity(args.length() as usize);
            for i in 0..args.length() {
                argv.push(args.get(i));
            }
            rv_opt(&mut rv, f.call(scope, recv, &argv));
        }
});

// ---------- Top-level `install_domcore` -------------------------------------

pub fn install_domcore(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    super::domcore_elem_fast_api::install_dom_exc_alloc(scope, global);
    super::domcore_elem_fast_api::install_domrect_fast_getters(scope, global);
    let Some(node_ctor) = install_node_and_chardata(scope, global) else {
        return;
    };
    if let Some(np) = get_prop(scope, node_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        super::domcore_elem_fast_api::install_node_contains_fast(scope, np);
    }
    let Some((el_ctor, ep)) = install_element(scope, global, node_ctor) else {
        return;
    };
    super::domcore_elem_fast_api::install_el_has_attr_fast(scope, ep);
    let Some((doc_ctor, dp)) = install_document(scope, global, node_ctor) else {
        return;
    };

    // DocumentFragment extends Node
    let (frag_ctor, fp) = build_elem_sub_ctor(
        scope,
        global,
        "DocumentFragment",
        node_ctor,
        cb_doc_frag_ctor,
        None,
    )
    .unwrap();
    let i11 = v8::Integer::new(scope, 11);
    svg_dacc(
        scope,
        fp,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i11.into()),
    );
    let dfn = v8_str(scope, "#document-fragment");
    svg_dacc(
        scope,
        fp,
        "nodeName",
        cb_const_str_get,
        None,
        Some(dfn.into()),
    );
    for prop in ["children", "firstElementChild", "lastElementChild"] {
        let pk: Local<Name> = v8_str(scope, prop).into();
        if let Some(d_v) = ep.get_own_property_descriptor(scope, pk)
            && let Some(obj_c) = get_prop(scope, global, "Object")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, obj_c, "defineProperty", &[fp.into(), pk.into(), d_v]);
        }
    }
    let frag_tag = v8::Integer::new(scope, 2);
    svg_dmth(
        scope,
        fp,
        "querySelector",
        1,
        super::domcore_elem_query::cb_el_query_selector,
        Some(frag_tag.into()),
    );
    svg_dmth(
        scope,
        fp,
        "querySelectorAll",
        1,
        super::domcore_elem_query::cb_el_query_selector_all,
        Some(frag_tag.into()),
    );
    svg_dmth(scope, fp, "getElementById", 1, cb_frag_by_id, None);
    svg_dmth(scope, fp, "cloneNode", 0, cb_frag_clone_node, None);
    set_prop(scope, global, "DocumentFragment", frag_ctor.into());

    // DocumentType extends Node
    let (dt_ctor, dtp) = build_elem_sub_ctor(
        scope,
        global,
        "DocumentType",
        node_ctor,
        cb_doctype_ctor,
        None,
    )
    .unwrap();
    priv_set(scope, global, b"diting#g:dtCtorSlot", dt_ctor.into());
    let i10 = v8::Integer::new(scope, 10);
    svg_dacc(
        scope,
        dtp,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i10.into()),
    );
    let i0 = v8::Integer::new(scope, 0);
    let i1 = v8::Integer::new(scope, 1);
    let i2 = v8::Integer::new(scope, 2);
    let i3 = v8::Integer::new(scope, 3);
    let i4 = v8::Integer::new(scope, 4);
    svg_dacc(
        scope,
        dtp,
        "nodeName",
        cb_doctype_get,
        None,
        Some(i0.into()),
    );
    svg_dacc(scope, dtp, "name", cb_doctype_get, None, Some(i0.into()));
    svg_dacc(
        scope,
        dtp,
        "publicId",
        cb_doctype_get,
        None,
        Some(i1.into()),
    );
    svg_dacc(
        scope,
        dtp,
        "systemId",
        cb_doctype_get,
        None,
        Some(i2.into()),
    );
    svg_dacc(
        scope,
        dtp,
        "nodeValue",
        cb_doctype_get,
        Some(crate::webidl::core::v8_util::cb_noop),
        Some(i3.into()),
    );
    svg_dacc(
        scope,
        dtp,
        "ownerDocument",
        cb_doctype_get,
        None,
        Some(i4.into()),
    );
    set_prop(scope, global, "DocumentType", dt_ctor.into());

    // HTMLDocument extends Document + globalThis.self = globalThis
    if let Some((hd_ctor, _)) = build_elem_sub_ctor(
        scope,
        global,
        "HTMLDocument",
        doc_ctor,
        cb_htmldoc_ctor,
        None,
    ) {
        set_prop(scope, global, "HTMLDocument", hd_ctor.into());
    }
    set_prop(scope, global, "self", global.into());

    // ShadowRoot extends DocumentFragment
    if let Some((sr_ctor, srp)) = build_elem_sub_ctor(
        scope,
        global,
        "ShadowRoot",
        frag_ctor,
        cb_shadow_root_ctor,
        None,
    ) {
        priv_set(scope, global, b"diting#g:srCtorSlot", sr_ctor.into());
        for (prop, code) in [
            ("host", 0),
            ("mode", 1),
            ("delegatesFocus", 3),
            ("slotAssignment", 4),
            ("clonable", 5),
            ("serializable", 6),
            ("activeElement", 7),
            ("styleSheets", 8),
        ] {
            let cv = v8::Integer::new(scope, code);
            svg_dacc(scope, srp, prop, cb_sr_get, None, Some(cv.into()));
        }
        svg_dacc(
            scope,
            srp,
            "innerHTML",
            cb_sr_get,
            Some(cb_sr_inner_html_set),
            Some(i2.into()),
        );
        svg_dmth(scope, srp, "cloneNode", 0, cb_sr_clone_node, None);
        svg_dmth(scope, srp, "setHTMLUnsafe", 1, cb_sr_set_html_unsafe, None);
        svg_dmth(scope, srp, "getHTML", 0, cb_sr_get_html, None);

        // adoptedStyleSheets (configurable: true, non-enumerable as in domcore.js:2247)
        if let (Some(ag), Some(as_fn)) = (
            make_native_fn(scope, cb_sr_adopted_get, "get adoptedStyleSheets", 0, None),
            make_native_fn(scope, cb_sr_adopted_set, "set adoptedStyleSheets", 1, None),
        ) {
            let mut ad = PropertyDescriptor::new_from_get_set(ag.into(), as_fn.into());
            ad.set_enumerable(false);
            ad.set_configurable(true);
            let ak: Local<Name> = v8_str(scope, "adoptedStyleSheets").into();
            let _ = srp.define_property(scope, ak, &ad);
        }

        // 刀66 ShadowRoot members
        svg_dacc(
            scope,
            srp,
            "fullscreenElement",
            cb_sr_k66_null_get,
            Some(cb_sr_k66_noop_set),
            None,
        );
        svg_dacc(
            scope,
            srp,
            "pictureInPictureElement",
            cb_sr_k66_null_get,
            None,
            None,
        );
        svg_dacc(
            scope,
            srp,
            "pointerLockElement",
            cb_sr_k66_null_get,
            None,
            None,
        );
        svg_dacc(
            scope,
            srp,
            "onslotchange",
            cb_sr_onslotchange_get,
            Some(cb_sr_onslotchange_set),
            None,
        );
        svg_dmth(scope, srp, "getSelection", 0, cb_sr_get_selection, None);
        svg_dmth(
            scope,
            srp,
            "elementFromPoint",
            2,
            cb_sr_from_point,
            Some(i0.into()),
        );
        svg_dmth(
            scope,
            srp,
            "elementsFromPoint",
            2,
            cb_sr_from_point,
            Some(i1.into()),
        );
        set_prop(scope, global, "ShadowRoot", sr_ctor.into());
    }

    // XMLDocument extends Document & MathMLElement extends Element
    if get_prop(scope, global, "XMLDocument")
        .filter(|v| !v.is_undefined())
        .is_none()
    {
        let xd_ns = v8_str(scope, "XMLDocument");
        if let Some((xd_ctor, _)) = build_elem_sub_ctor(
            scope,
            global,
            "XMLDocument",
            doc_ctor,
            cb_dom_nid_ctor,
            Some(xd_ns.into()),
        ) {
            set_prop(scope, global, "XMLDocument", xd_ctor.into());
        }
    }
    if let Some((mm_ctor, _)) = build_elem_sub_ctor(
        scope,
        global,
        "MathMLElement",
        el_ctor,
        cb_mathml_ctor,
        None,
    ) {
        set_prop(scope, global, "MathMLElement", mm_ctor.into());
    }

    // Snapshot-bound intrinsic DOM constructors (immutable regardless of global
    // monkey-patching; every prototype carries its private native allocator):
    // 0:Comment, 1:CDATASection, 2:ProcessingInstruction, 3:DocumentFragment,
    // 4:Text, 5:HTMLDocument, 6:Node, 7:DocumentType, 8:ShadowRoot,
    // 9:MathMLElement, 10:Element, 11:Document
    {
        let leaf_arr = v8::Array::new(scope, 12);
        for (idx, cn) in [
            "Comment",
            "CDATASection",
            "ProcessingInstruction",
            "DocumentFragment",
            "Text",
            "HTMLDocument",
            "Node",
            "DocumentType",
            "ShadowRoot",
            "MathMLElement",
            "Element",
            "Document",
        ]
        .iter()
        .enumerate()
        {
            if let Some(c) = get_prop(scope, global, cn) {
                leaf_arr.set_index(scope, idx as u32, c);
            }
        }
        priv_set(scope, global, b"diting#g:domLeafCtors", leaf_arr.into());
    }

    // ParentNode mixin: share Element.prototype.{append, prepend, replaceChildren}
    for target_p in [dp, fp] {
        for m in ["append", "prepend", "replaceChildren"] {
            if let Some(fv) = get_prop(scope, ep, m) {
                let mut d = PropertyDescriptor::new_from_value_writable(fv, true);
                d.set_enumerable(true);
                d.set_configurable(true);
                let mk: Local<Name> = v8_str(scope, m).into();
                let _ = target_p.define_property(scope, mk, &d);
            }
        }
    }

    // Node.prototype.__proto__ = EventTarget.prototype
    if let (Some((_, np)), Some((_, etp))) = (
        svg_proto(scope, global, "Node"),
        svg_proto(scope, global, "EventTarget"),
    ) {
        let _ = np.set_prototype(scope, etp.into());
    }

    // Drain `__diting_dom_deferred`
    if let Some(q) = priv_get(scope, global, b"diting#g:dom_deferred")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let u = v8::undefined(scope);
        for i in 0..q.length() {
            if let Some(f) = q
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = f.call(scope, u.into(), &[]);
            }
        }
    }
}
