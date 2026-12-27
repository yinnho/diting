//! `Node` query and cloning callbacks (`contains`, `hasChildNodes`, `cloneNode`,
//! `compareDocumentPosition`) split out of [`super::domcore_node_tree`].

use crate::webidl::core::v8_util::{priv_get, webidl_cb};
use v8::Local;

use super::dom_wrap_sel::wrap_nid_fast;
use super::domcore_move_before::{opt_dom_node_arg, req_dom_node_arg};
use super::domcore_node::{
    is_script_elem_fast, maybe_mark_parser_script_started_before_mutation, nid_i32, nid_val,
};
use super::domcore_node_tree::{collect_array_like, host_walk_up, is_iframe_doc_obj};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

webidl_cb!(pub(crate) fn cb_node_contains(scope, args, mut rv) {
    let raw_this = args.this();
    let this = crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw_this)
        .unwrap_or(raw_this);
    let global = scope.get_current_context().global(scope);
    let Ok(o_opt) = opt_dom_node_arg(scope, global, &args, 0, "Node", "contains", true) else {
        return;
    };
    let Some(o_raw) = o_opt else {
        rv.set_bool(false);
        return;
    };
    let o =
        crate::webidl::core::dispatch::unwrap_membrane_only(scope, o_raw).unwrap_or(o_raw);
    let o_v: Local<v8::Value> = o.into();
    if o_v.strict_equals(this.into()) {
        rv.set_bool(true);
        return;
    }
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
    if let (Some(n1), Some(n2)) = (
        a1.int32_value(scope).filter(|&n| n >= 0),
        a2.int32_value(scope).filter(|&n| n >= 0),
    ) {
        let found = crate::dom_direct::with_dom_tree_ref(scope, |h| host_walk_up(h, n2, n1) == n1)
            .unwrap_or(false);
        rv.set_bool(found);
        return;
    }
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, a1) {
        return;
    }
    rv.set_bool(false);
});

webidl_cb!(pub(crate) fn cb_node_has_child_nodes(scope, args, mut rv) {
    let raw_this = args.this();
    let this = crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw_this)
        .unwrap_or(raw_this);
    if is_iframe_doc_obj(scope, this) {
        let has = get_prop(scope, this, "_root")
            .is_some_and(|v| v.is_object() && !v.is_null())
            || get_prop(scope, this, "_doctype")
                .is_some_and(|v| v.is_object() && !v.is_null());
        rv.set_bool(has);
        return;
    }
    let a1 = nid_val(scope, this);
    if let Some(nid) = a1.int32_value(scope).filter(|&n| n >= 0) {
        let has = crate::dom_direct::with_dom_tree_ref(scope, |h| h.first_child(nid) >= 0)
            .unwrap_or(false);
        rv.set_bool(has);
        return;
    }
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, a1) {
        return;
    }
    rv.set_bool(false);
});

webidl_cb!(pub(crate) fn cb_node_clone_node(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let deep = args.get(0).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    let t = get_prop(scope, this, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if t == 2 {
        let name_v = get_prop(scope, this, "name").unwrap_or_else(|| v8_str(scope, "").into());
        let val_v = get_prop(scope, this, "value").unwrap_or_else(|| v8_str(scope, "").into());
        let ns_v = get_prop(scope, this, "namespaceURI").unwrap_or_else(|| v8::null(scope).into());
        let pfx_v = get_prop(scope, this, "prefix").unwrap_or_else(|| v8::null(scope).into());
        if let Some(attr) = crate::webidl::core::v8_util::priv_call(
            scope,
            global,
            b"diting#g:mkAttr",
            &[name_v, val_v, ns_v, pfx_v],
        ) {
            if let Some(od) = get_prop(scope, this, "ownerDocument")
                .filter(|v| v.is_object() && !v.is_null())
            {
                crate::webidl::core::v8_util::owner_doc_set(scope, global, attr, od);
            }
            rv.set(attr);
            return None;
        }
    }
    if t == 10 {
        let nm = get_prop(scope, this, "name").unwrap_or_else(|| v8_str(scope, "").into());
        let pb = get_prop(scope, this, "publicId").unwrap_or_else(|| v8_str(scope, "").into());
        let sy = get_prop(scope, this, "systemId").unwrap_or_else(|| v8_str(scope, "").into());
        let owner_doc = get_prop(scope, this, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, global, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let Some(dt) = owner_doc
            .and_then(|d| get_prop(scope, d, "implementation"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|imp| call_method(scope, imp, "createDocumentType", &[nm, pb, sy]))
        {
            rv.set(dt);
            return None;
        }
    }
    if t == 1 {
        let a1 = nid_val(scope, this);
        if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, a1) {
            return None;
        }
        let nid_i = a1.int32_value(scope).unwrap_or(-1);
        let cn_nid =
            crate::dom_core::with_dom_core_and_tree(scope, |c, dom| c.clone_node(dom, nid_i, deep))?;
        let c = wrap_nid_fast(scope, global, cn_nid);
        if c.boolean_value(scope) {
            if let Ok(dst_o) = Local::<v8::Object>::try_from(c) {
                if is_script_elem_fast(scope, global, this) {
                    maybe_mark_parser_script_started_before_mutation(scope, global, this);
                    if get_prop(scope, this, "_ditingScriptStarted")
                        .is_some_and(|v| v.boolean_value(scope))
                    {
                        let tr = v8::Boolean::new(scope, true);
                        crate::webidl::fetch::blob_form::set_prop(
                            scope,
                            dst_o,
                            "_ditingScriptStarted",
                            tr.into(),
                        );
                        if let Some(dnid_i) = nid_i32(scope, dst_o) {
                            let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
                                c.mark_script_started(dom, dnid_i)
                            });
                        }
                    }
                }
                if deep {
                    preserve_cdata_wrappers_in_clone(scope, global, this, dst_o);
                }
                let main_doc = get_prop(scope, global, "document");
                if let Some(src_doc) = get_prop(scope, this, "ownerDocument")
                    .filter(|v| v.is_object() && !v.is_null())
                    .filter(|v| !main_doc.is_some_and(|md| v.strict_equals(md)))
                {
                    let iframe_win = Local::<v8::Object>::try_from(src_doc)
                        .ok()
                        .and_then(|d| get_prop(scope, d, "_win"))
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    let mut stk = vec![dst_o];
                    while let Some(cur) = stk.pop() {
                        crate::webidl::core::v8_util::owner_doc_set(
                            scope,
                            global,
                            cur.into(),
                            src_doc,
                        );
                        if let Some(win) = iframe_win {
                            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_iframe(
                                scope, global, win, cur,
                            );
                        }
                        if deep
                            && let Some(cn) = get_prop(scope, cur, "childNodes")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                for ch in collect_array_like(scope, cn) {
                                    stk.push(ch);
                                }
                            }
                    }
                }
            }
            let bt = v8::Boolean::new(scope, true);
            let _ = call_global(scope, global, "__upgradeCustomElementsIn", &[c, bt.into()]);
        }
        rv.set(c);
        return None;
    }
    let root_v = call_global(scope, global, "_shallowCloneNode", &[this.into()])?;
    if !deep || !root_v.boolean_value(scope) {
        rv.set(root_v);
        return None;
    }
    let Ok(root_o) = Local::<v8::Object>::try_from(root_v) else {
        rv.set(root_v);
        return None;
    };
    let mut stack: Vec<(Local<v8::Object>, Local<v8::Object>)> = vec![(this, root_o)];
    while let Some((src, dst)) = stack.pop() {
        let src_tpl = get_prop(scope, src, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "template");
        let dst_tpl = get_prop(scope, dst, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "template");
        if src_tpl && dst_tpl
            && let (Some(sc), Some(dc)) = (
                get_prop(scope, src, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                get_prop(scope, dst, "content").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            )
                && let Some(tk) = get_prop(scope, sc, "childNodes")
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
});

fn node_root_f64<'s>(scope: &mut v8::PinScope<'s, '_>, nv: Local<'s, v8::Value>) -> Option<f64> {
    if let Some(id) = nv.int32_value(scope).filter(|&x| x >= 0)
        && let Some(r) = crate::dom_direct::with_dom_tree_ref(scope, |h| h.node_root(id) as f64)
    {
        return Some(r);
    }
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, nv) {
        return None;
    }
    Some(nv.number_value(scope).unwrap_or(f64::NAN))
}

webidl_cb!(pub(crate) fn cb_node_compare_doc_pos(scope, global, args, mut rv) -> Option<()> {
    let other = req_dom_node_arg(scope, global, &args, 0, "Node", "compareDocumentPosition")?;
    let other_v: Local<v8::Value> = other.into();
    let this = args.this();
    if this.strict_equals(other_v) {
        rv.set_int32(0);
        return None;
    }
    let this_is_idoc = is_iframe_doc_obj(scope, this);
    let other_is_idoc = is_iframe_doc_obj(scope, other);
    if this_is_idoc || other_is_idoc {
        if this_is_idoc
            && call_method(scope, this, "contains", &[other_v])
                .is_some_and(|v| v.boolean_value(scope))
        {
            rv.set_int32(16 | 4);
            return None;
        }
        if other_is_idoc
            && call_method(scope, other, "contains", &[this.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            rv.set_int32(8 | 2);
            return None;
        }
        rv.set_int32(1 | 32 | if this_is_idoc { 4 } else { 2 });
        return None;
    }
    let n1 = nid_val(scope, this);
    let n2 = nid_val(scope, other);
    if n1.strict_equals(n2) {
        rv.set_int32(0);
        return None;
    }
    let (Some(r1), Some(r2)) = (node_root_f64(scope, n1), node_root_f64(scope, n2)) else {
        return None;
    };
    if r1 != r2 {
        // Two nodes whose Rust DomTree roots differ may still be siblings under
        // the same `_IframeDocument` (e.g. its `_doctype` and `_root` subtree).
        fn idoc_of<'s>(
            sc: &mut v8::PinScope<'s, '_>,
            node: Local<'_, v8::Object>,
        ) -> Option<Local<'s, v8::Object>> {
            let d = get_prop(sc, node, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            if !is_iframe_doc_obj(sc, d) {
                return None;
            }
            call_method(sc, d, "contains", &[node.into()])
                .is_some_and(|v| v.boolean_value(sc))
                .then_some(d)
        }
        if let (Some(d1), Some(d2)) = (idoc_of(scope, this), idoc_of(scope, other))
            && d1.strict_equals(d2.into()) {
                let dt_opt = get_prop(scope, d1, "_doctype");
                if dt_opt.is_some_and(|dt| dt.strict_equals(this.into())) {
                    rv.set_int32(4);
                    return None;
                }
                if dt_opt.is_some_and(|dt| dt.strict_equals(other_v)) {
                    rv.set_int32(2);
                    return None;
                }
            }
        let f1 = n1.number_value(scope).unwrap_or(0.0);
        let f2 = n2.number_value(scope).unwrap_or(0.0);
        let dir = if f1 < f2 { 4 } else { 2 };
        rv.set_int32(1 | 32 | dir);
        return None;
    }
    if call_method(scope, this, "contains", &[other_v]).is_some_and(|v| v.boolean_value(scope)) {
        rv.set_int32(16 | 4);
        return None;
    }
    if get_prop(scope, other, "contains").is_some_and(|v| v.is_function())
        && call_method(scope, other, "contains", &[this.into()])
            .is_some_and(|v| v.boolean_value(scope))
    {
        rv.set_int32(8 | 2);
        return None;
    }
    if !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, n1)
        || !crate::webidl::core::bootstrap::check_dom_numeric_arg_val(scope, n2)
    {
        return None;
    }
    let i1 = n1.int32_value(scope).unwrap_or(0);
    let i2 = n2.int32_value(scope).unwrap_or(0);
    let ord = crate::dom_direct::with_dom_tree_ref(scope, |h| h.compare_order(i1, i2))?;
    rv.set_int32(if ord < 0 { 4 } else { 2 });
});

fn preserve_cdata_wrappers_in_clone(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    src_root: Local<'_, v8::Object>,
    dst_root: Local<'_, v8::Object>,
) {
    let Some(cdata_set) = priv_get(scope, global, b"diting#g:cdataNids")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    if cdata_set.size() == 0 {
        return;
    }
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
                if let Some(d_nid_i) = d_nid.int32_value(scope)
                    && let Some(cd) = super::dom_wrap_sel::mint_cdata(scope, global, d_nid_i)
                {
                    crate::dom_wrapper::wrapper_birth(scope, d_nid_i, cd);
                    let _ = cdata_set.add(scope, d_nid);
                }
            } else if get_prop(scope, sc, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
            {
                stack.push((sc, dc));
            }
        }
    }
}
