//! Phase D2b: Native `Element` selector/collection queries (`querySelector*`,
//! `getElementsBy*`, `matches`, `closest`), `insertAdjacent*`,
//! `__diting_resolveInlineHandler`, `slot`/`tabIndex`/ARIA reflectors,
//! and `attachShadow`/`shadowRoot`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::set_str;
use super::dom_shims_d1c::install_hidden_val;
use super::domcore_node_d2::{nid_val, ops_obj, wrap_elem, wrap_node};
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::htmlelem_core_d2::{def_own_hidden, push_hide_list};
use super::svg_values_d1q::{svg_dacc, svg_dmth, svg_throw_dom, svg_throw_type};

pub(crate) fn domcore_elem_query_external_refs() -> [RawCb; 19] {
    [
        cb_el_query_selector,
        cb_el_query_selector_all,
        cb_el_by_tag_name,
        cb_el_by_tag_name_ns,
        cb_el_by_class_name,
        cb_el_matches,
        cb_el_closest,
        cb_el_insert_adj_html,
        cb_el_insert_adj_elem,
        cb_el_insert_adj_text,
        cb_resolve_inline_handler,
        cb_refl_str_get,
        cb_refl_str_set,
        cb_refl_null_get,
        cb_refl_null_set,
        cb_tab_index_get,
        cb_tab_index_set,
        cb_attach_shadow,
        cb_shadow_root_get,
    ]
}

// ---------- Selector & collection queries -----------------------------------

fn call_selector_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ops: Local<'_, v8::Object>,
    op_name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let mut syntax_msg: Option<String> = None;
    let mut other_ex: Option<Local<'s, v8::Value>> = None;
    {
        v8::tc_scope!(let tc, scope);
        let res = call_method(tc, ops, op_name, args);
        if !tc.has_caught() {
            return res;
        }
        let ex = tc.exception();
        tc.reset();
        if let Some(eo) = ex.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
            let name = get_prop(tc, eo, "name")
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default();
            if name == "SyntaxError" {
                syntax_msg = Some(
                    get_prop(tc, eo, "message")
                        .map(|v| v.to_rust_string_lossy(tc))
                        .unwrap_or_else(|| "Invalid selector".to_string()),
                );
            } else {
                other_ex = ex;
            }
        } else {
            other_ex = ex;
        }
    }
    if let Some(msg) = syntax_msg {
        svg_throw_dom(scope, &msg, "SyntaxError");
    } else if let Some(e) = other_ex {
        scope.throw_exception(e);
    }
    None
}

pub(crate) fn frag_query_selector<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Option<Local<'s, v8::Object>>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let Some(r) = root else {
        let sel_s = sel.to_string(scope)?;
        let neg = v8::Integer::new(scope, -1);
        query_selector_on(scope, global, global, neg.into(), sel_s.into())?;
        return Some(v8::null(scope).into());
    };
    let hit = call_method(scope, r, "matches", &[sel])?;
    if hit.boolean_value(scope) {
        return Some(r.into());
    }
    if let Some(res) = call_method(scope, r, "querySelector", &[sel]) {
        if res.boolean_value(scope) {
            return Some(res);
        }
    }
    Some(v8::null(scope).into())
}

pub(crate) fn frag_query_selector_all<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Option<Local<'s, v8::Object>>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let Some(r) = root else {
        let sel_s = sel.to_string(scope)?;
        let neg = v8::Integer::new(scope, -1);
        query_selector_all_on(scope, global, neg.into(), sel_s.into())?;
        let empty = v8::Array::new(scope, 0);
        return Some(
            call_global(scope, global, "__diting_mkNodeList", &[empty.into()])
                .unwrap_or(empty.into()),
        );
    };
    let hit_v = call_method(scope, r, "matches", &[sel])?;
    let root_hit = hit_v.boolean_value(scope);
    let res = call_method(scope, r, "querySelectorAll", &[sel])?;
    if !root_hit {
        return Some(res);
    }
    let out = v8::Array::new(scope, 0);
    out.set_index(scope, 0, r.into());
    if let Ok(ro) = Local::<v8::Object>::try_from(res) {
        let len = get_prop(scope, ro, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(el) = ro.get_index(scope, i) {
                out.set_index(scope, i + 1, el);
            }
        }
    }
    Some(call_global(scope, global, "__diting_mkNodeList", &[out.into()]).unwrap_or(out.into()))
}

pub(crate) fn query_selector_on<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    root_nid: Local<'s, v8::Value>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let sel_s = sel.to_string(scope)?;
    let ops = ops_obj(scope, global)?;
    let id = call_selector_op(scope, ops, "op_query_selector", &[root_nid, sel_s.into()])?;
    if call_global(scope, global, "_parserScriptHidden", &[id])
        .is_some_and(|v| v.boolean_value(scope))
    {
        let nl = call_method(scope, this, "querySelectorAll", &[sel_s.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
        return Some(
            nl.get_index(scope, 0)
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8::null(scope).into()),
        );
    }
    Some(wrap_elem(scope, global, id))
}

pub(crate) fn query_selector_all_on<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root_nid: Local<'s, v8::Value>,
    sel: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let sel_s = sel.to_string(scope)?;
    let ops = ops_obj(scope, global)?;
    let raw_ids = call_selector_op(
        scope,
        ops,
        "op_query_selector_all",
        &[root_nid, sel_s.into()],
    )?;
    let raw_arr: Local<v8::Value> = if raw_ids.boolean_value(scope) {
        raw_ids
    } else {
        v8::Array::new(scope, 0).into()
    };
    let vis = call_global(scope, global, "_parserVisibleIds", &[raw_arr])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| v8::Array::new(scope, 0));
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    for i in 0..vis.length() {
        if let Some(iv) = vis.get_index(scope, i) {
            let w = wrap_elem(scope, global, iv);
            if w.boolean_value(scope) {
                out.set_index(scope, oi, w);
                oi += 1;
            }
        }
    }
    call_global(scope, global, "_nodeList", &[out.into()])
}

unsafe extern "C" fn cb_el_query_selector(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    if let Some(res) = query_selector_on(scope, global, this, nid, args.get(0)) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_el_query_selector_all(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, args.this());
    if let Some(res) = query_selector_all_on(scope, global, nid, args.get(0)) {
        rv.set(res);
    }
}

pub(crate) unsafe extern "C" fn cb_el_by_tag_name(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(qn_js) = args.get(0).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(col) = super::live_collections::make_live_html_collection(
        scope,
        global,
        args.this(),
        "tagName",
        Some(qn_js.into()),
        None,
    ) {
        rv.set(col);
    }
}

pub(crate) unsafe extern "C" fn cb_el_by_tag_name_ns(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let ns_arg = args.get(0);
    let ns_v: Local<v8::Value> = if ns_arg.is_null_or_undefined() {
        v8::null(scope).into()
    } else {
        let Some(s) = ns_arg.to_string(scope) else {
            return;
        };
        s.into()
    };
    let Some(ln_js) = args.get(1).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(col) = super::live_collections::make_live_html_collection(
        scope,
        global,
        args.this(),
        "tagNameNS",
        Some(ns_v),
        Some(ln_js.into()),
    ) {
        rv.set(col);
    }
}

pub(crate) unsafe extern "C" fn cb_el_by_class_name(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(col) = call_global(
        scope,
        global,
        "_getElementsByClassName",
        &[args.this().into(), args.get(0)],
    ) {
        rv.set(col);
    }
}

unsafe extern "C" fn cb_el_matches(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let s_arg = args.get(0);
    if s_arg.is_string() {
        let s_rust = s_arg
            .to_string(scope)
            .map(|x| x.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let st = s_rust.trim();
        if st == ":valid" || st == ":invalid" {
            let ln = get_prop(scope, this, "localName")
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if matches!(ln.as_str(), "input" | "select" | "textarea" | "button") {
                let wv =
                    get_prop(scope, this, "willValidate").is_some_and(|v| v.boolean_value(scope));
                let matched = if !wv {
                    false
                } else {
                    let valid = get_prop(scope, this, "validity")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|vs| get_prop(scope, vs, "valid"))
                        .is_some_and(|v| v.boolean_value(scope));
                    if st == ":valid" {
                        valid
                    } else {
                        !valid
                    }
                };
                rv.set_bool(matched);
                return;
            }
        }
        if s_rust.contains(":popover-open") {
            let showing = get_prop(scope, this, "_popoverState")
                .and_then(|v| v.to_string(scope))
                .is_some_and(|x| x.to_rust_string_lossy(scope) == "showing");
            if !showing {
                rv.set_bool(false);
                return;
            }
            let rest = s_rust.replace(":popover-open", "");
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                rv.set_bool(true);
                return;
            }
            let rv_s = v8_str(scope, trimmed);
            if let Some(r) = call_method(scope, this, "matches", &[rv_s.into()]) {
                rv.set_bool(r.boolean_value(scope));
            }
            return;
        }
        if s_rust.contains(":modal") {
            let modal = get_prop(scope, this, "_dialogModal").is_some_and(|v| v.is_true());
            if !modal {
                rv.set_bool(false);
                return;
            }
            let rest = s_rust.replace(":modal", "");
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                rv.set_bool(true);
                return;
            }
            let rv_s = v8_str(scope, trimmed);
            if let Some(r) = call_method(scope, this, "matches", &[rv_s.into()]) {
                rv.set_bool(r.boolean_value(scope));
            }
            return;
        }
    }
    let Some(s_coerced) = s_arg.to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    if let Some(ops) = ops_obj(scope, global) {
        if let Some(res) =
            call_selector_op(scope, ops, "op_matches_selector", &[nid, s_coerced.into()])
        {
            rv.set_bool(res.boolean_value(scope));
        }
    }
}

unsafe extern "C" fn cb_el_closest(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let s_arg = args.get(0);
    if s_arg.is_string() {
        let s_rust = s_arg
            .to_string(scope)
            .map(|x| x.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if s_rust.contains(":popover-open") || s_rust.contains(":modal") {
            let mut cur = Some(this);
            let mut steps = 0usize;
            while let Some(el) = cur {
                if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
                    break;
                }
                steps += 1;
                if get_prop(scope, el, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
                    && get_prop(scope, el, "matches").is_some_and(|v| v.is_function())
                {
                    let Some(m) = call_method(scope, el, "matches", &[s_arg]) else {
                        return;
                    };
                    if m.boolean_value(scope) {
                        rv.set(el.into());
                        return;
                    }
                }
                cur = get_prop(scope, el, "parentNode")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .filter(|next| !next.strict_equals(el.into()));
            }
            rv.set_null();
            return;
        }
    }
    let Some(s_coerced) = s_arg.to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let nid = nid_val(scope, this);
    let Some(ops) = ops_obj(scope, global) else {
        rv.set_null();
        return;
    };
    let Some(res) = call_selector_op(scope, ops, "op_closest_selector", &[nid, s_coerced.into()])
    else {
        return;
    };
    if res.int32_value(scope).unwrap_or(-1) >= 0 {
        rv.set(wrap_node(scope, global, res));
    } else {
        rv.set_null();
    }
}

// ---------- insertAdjacentHTML / Element / Text -----------------------------

fn insert_adj_node_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    dst_parent: Local<'_, v8::Value>,
    ref_nid: Option<i32>,
    cid: Local<'s, v8::Value>,
) -> bool {
    let bf: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let wrapped = wrap_node(scope, global, cid);
    let scan_v = if let Some(rn) = ref_nid.filter(|&r| r >= 0) {
        let rv_nid: Local<v8::Value> = v8::Integer::new(scope, rn).into();
        call_global(scope, global, "_scanInsertBefore", &[cid, rv_nid, bf])
    } else {
        call_global(scope, global, "_scanAppend", &[dst_parent, cid, bf])
    };
    let Some(sv) = scan_v else {
        return false;
    };
    super::domcore_node_d2::post_insert_scan_reactions(scope, global, wrapped, sv);
    true
}

unsafe extern "C" fn cb_el_insert_adj_html(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let this_nid = nid_val(scope, this);
    if !this_nid.is_number() {
        svg_throw_type(scope, "Illegal invocation");
        return;
    }
    let Some(pos_raw_js) = args.get(0).to_string(scope) else {
        return;
    };
    let Some(html_js) = args.get(1).to_string(scope) else {
        return;
    };
    let pos_raw = pos_raw_js.to_rust_string_lossy(scope);
    let pos = pos_raw.to_ascii_lowercase();
    if !matches!(
        pos.as_str(),
        "beforebegin" | "afterbegin" | "beforeend" | "afterend"
    ) {
        svg_throw_dom(
            scope,
            &format!(
                "Failed to execute 'insertAdjacentHTML' on 'Element': The value provided ('{pos_raw}') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'."
            ),
            "SyntaxError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let needs_parent = pos == "beforebegin" || pos == "afterend";
    let parent_nid_i32 = call_method(scope, ops, "op_parent_node", &[this_nid])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if needs_parent {
        if parent_nid_i32 < 0 {
            svg_throw_dom(
                scope,
                "Failed to execute 'insertAdjacentHTML' on 'Element': The element has no parent.",
                "NoModificationAllowedError",
            );
            return;
        }
        let p_nid_v: Local<v8::Value> = v8::Integer::new(scope, parent_nid_i32).into();
        let p_type = call_method(scope, ops, "op_node_type", &[p_nid_v])
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if p_type == 9 {
            svg_throw_dom(
                scope,
                "Failed to execute 'insertAdjacentHTML' on 'Element': The element has no parent.",
                "NoModificationAllowedError",
            );
            return;
        }
    }
    let ctx_nid_v: Local<v8::Value> = if needs_parent {
        v8::Integer::new(scope, parent_nid_i32).into()
    } else {
        this_nid
    };
    let ctx_type = call_method(scope, ops, "op_node_type", &[ctx_nid_v])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let tag = if ctx_type == 1 {
        let raw = call_method(scope, ops, "op_tag_name", &[ctx_nid_v])
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "body".to_string());
        if raw == "html" {
            "body".to_string()
        } else {
            raw
        }
    } else {
        "body".to_string()
    };
    let holder_nid_v: Local<v8::Value> = if tag == "template" {
        let cdf = v8_str(scope, "create_document_fragment");
        let Some(fid) = call_global(scope, global, "_dom", &[cdf.into()])
            .and_then(|v| v.int32_value(scope))
            .filter(|&id| id >= 0)
        else {
            return;
        };
        v8::Integer::new(scope, fid).into()
    } else {
        let tv = v8_str(scope, &tag);
        let xhtml_ns = v8_str(scope, "http://www.w3.org/1999/xhtml");
        let Some(eid) = call_method(
            scope,
            ops,
            "op_create_element",
            &[tv.into(), xhtml_ns.into()],
        )
        .and_then(|v| v.int32_value(scope))
        .filter(|&id| id >= 0) else {
            return;
        };
        v8::Integer::new(scope, eid).into()
    };
    let sih = v8_str(scope, "set_inner_html");
    if call_global(
        scope,
        global,
        "_dom",
        &[sih.into(), holder_nid_v, html_js.into()],
    )
    .is_none()
    {
        return;
    }
    let Some(child_ids_arr) = call_method(scope, ops, "op_child_nodes", &[holder_nid_v])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let mut child_ids = Vec::with_capacity(child_ids_arr.length() as usize);
    for i in 0..child_ids_arr.length() {
        if let Some(cid) = child_ids_arr.get_index(scope, i) {
            child_ids.push(cid);
        }
    }
    if child_ids.is_empty() {
        return;
    }
    match pos.as_str() {
        "beforebegin" => {
            let p_nid_v: Local<v8::Value> = v8::Integer::new(scope, parent_nid_i32).into();
            let ref_id = this_nid.int32_value(scope);
            for cid in child_ids {
                if !insert_adj_node_native(scope, global, p_nid_v, ref_id, cid) {
                    return;
                }
            }
        }
        "afterbegin" => {
            let first_id = call_method(scope, ops, "op_first_child", &[this_nid])
                .and_then(|v| v.int32_value(scope));
            for cid in child_ids {
                if !insert_adj_node_native(scope, global, this_nid, first_id, cid) {
                    return;
                }
            }
        }
        "beforeend" => {
            for cid in child_ids {
                if !insert_adj_node_native(scope, global, this_nid, None, cid) {
                    return;
                }
            }
        }
        _ => {
            let p_nid_v: Local<v8::Value> = v8::Integer::new(scope, parent_nid_i32).into();
            let next_id = call_method(scope, ops, "op_next_sibling", &[this_nid])
                .and_then(|v| v.int32_value(scope));
            for cid in child_ids {
                if !insert_adj_node_native(scope, global, p_nid_v, next_id, cid) {
                    return;
                }
            }
        }
    }
}

pub(super) fn replace_html_child_outer_html<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    html_js: Local<'_, v8::String>,
) {
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let this_nid = nid_val(scope, el);
    let Some(ref_id) = this_nid.int32_value(scope) else {
        return;
    };
    let parent_nid_i32 = call_method(scope, ops, "op_parent_node", &[this_nid])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if parent_nid_i32 < 0 {
        return;
    }
    let tv = v8_str(scope, "html");
    let xhtml_ns = v8_str(scope, "http://www.w3.org/1999/xhtml");
    let Some(eid) = call_method(
        scope,
        ops,
        "op_create_element",
        &[tv.into(), xhtml_ns.into()],
    )
    .and_then(|v| v.int32_value(scope))
    .filter(|&id| id >= 0) else {
        return;
    };
    let holder_nid_v: Local<v8::Value> = v8::Integer::new(scope, eid).into();
    let sih = v8_str(scope, "set_inner_html");
    if call_global(
        scope,
        global,
        "_dom",
        &[sih.into(), holder_nid_v, html_js.into()],
    )
    .is_none()
    {
        return;
    }
    if let Some(child_ids_arr) = call_method(scope, ops, "op_child_nodes", &[holder_nid_v])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let p_nid_v: Local<v8::Value> = v8::Integer::new(scope, parent_nid_i32).into();
        for i in 0..child_ids_arr.length() {
            if let Some(cid) = child_ids_arr.get_index(scope, i) {
                if !insert_adj_node_native(scope, global, p_nid_v, Some(ref_id), cid) {
                    return;
                }
            }
        }
    }
    let _ = call_method(scope, el, "remove", &[]);
}

unsafe extern "C" fn cb_el_insert_adj_elem(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(pos_raw_js) = args.get(0).to_string(scope) else {
        return;
    };
    let pos_raw = pos_raw_js.to_rust_string_lossy(scope);
    let pos = pos_raw.to_ascii_lowercase();
    let elem = args.get(1);
    let is_elem = Local::<v8::Object>::try_from(elem)
        .ok()
        .and_then(|o| get_prop(scope, o, "nodeType"))
        .and_then(|v| v.int32_value(scope))
        == Some(1);
    if !is_elem {
        svg_throw_type(
            scope,
            "Failed to execute 'insertAdjacentElement' on 'Element': parameter 2 is not of type 'Element'.",
        );
        return;
    }
    let parent =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    match pos.as_str() {
        "beforebegin" => {
            let Some(p) = parent else {
                rv.set_null();
                return;
            };
            if call_method(scope, p, "insertBefore", &[elem, this.into()]).is_none() {
                return;
            }
        }
        "afterbegin" => {
            let first =
                get_prop(scope, this, "firstChild").unwrap_or_else(|| v8::null(scope).into());
            if call_method(scope, this, "insertBefore", &[elem, first]).is_none() {
                return;
            }
        }
        "beforeend" => {
            if call_method(scope, this, "appendChild", &[elem]).is_none() {
                return;
            }
        }
        "afterend" => {
            let Some(p) = parent else {
                rv.set_null();
                return;
            };
            let next =
                get_prop(scope, this, "nextSibling").unwrap_or_else(|| v8::null(scope).into());
            if call_method(scope, p, "insertBefore", &[elem, next]).is_none() {
                return;
            }
        }
        _ => {
            svg_throw_dom(
                scope,
                &format!(
                    "Failed to execute 'insertAdjacentElement' on 'Element': The value provided ('{pos_raw}') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'."
                ),
                "SyntaxError",
            );
            return;
        }
    }
    rv.set(elem);
}

unsafe extern "C" fn cb_el_insert_adj_text(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(pos_raw_js) = args.get(0).to_string(scope) else {
        return;
    };
    let pos_raw = pos_raw_js.to_rust_string_lossy(scope);
    let pos = pos_raw.to_ascii_lowercase();
    let Some(txt_s) = args.get(1).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(node) = call_method(scope, doc, "createTextNode", &[txt_s.into()]) else {
        return;
    };
    let parent =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    match pos.as_str() {
        "beforebegin" => {
            if let Some(p) = parent {
                let _ = call_method(scope, p, "insertBefore", &[node, this.into()]);
            }
        }
        "afterbegin" => {
            let first =
                get_prop(scope, this, "firstChild").unwrap_or_else(|| v8::null(scope).into());
            let _ = call_method(scope, this, "insertBefore", &[node, first]);
        }
        "beforeend" => {
            let _ = call_method(scope, this, "appendChild", &[node]);
        }
        "afterend" => {
            if let Some(p) = parent {
                let next =
                    get_prop(scope, this, "nextSibling").unwrap_or_else(|| v8::null(scope).into());
                let _ = call_method(scope, p, "insertBefore", &[node, next]);
            }
        }
        _ => {
            svg_throw_dom(
                scope,
                &format!(
                    "Failed to execute 'insertAdjacentText' on 'Element': The value provided ('{pos_raw}') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'."
                ),
                "SyntaxError",
            );
        }
    }
}

// ---------- Inline handler, reflectors & Shadow DOM -------------------------

unsafe extern "C" fn cb_resolve_inline_handler(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    let name_v = args.get(1);
    let Ok(name_nm) = Local::<Name>::try_from(name_v) else {
        rv.set_null();
        return;
    };
    let cache = get_prop(scope, el, "__inlineHandlerCache")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| {
            let o = v8::Object::new(scope);
            def_own_hidden(scope, el, "__inlineHandlerCache", o.into());
            o
        });
    if cache.has_own_property(scope, name_nm).unwrap_or(false) {
        if let Some(hit) = cache.get(scope, name_v) {
            rv.set(hit);
            return;
        }
    }
    let src = if get_prop(scope, el, "getAttribute").is_some_and(|v| v.is_function()) {
        call_method(scope, el, "getAttribute", &[name_v]).filter(|v| v.boolean_value(scope))
    } else {
        None
    };
    let nl: Local<v8::Value> = v8::null(scope).into();
    let Some(src_v) = src else {
        let _ = cache.set(scope, name_v, nl);
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let mut compile_err: Option<Local<v8::Value>> = None;
    let fn_val = {
        v8::tc_scope!(let tc, scope);
        let compiled = get_prop(tc, global, "Function")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|fc| {
                let ev_p = v8_str(tc, "event");
                fc.new_instance(tc, &[ev_p.into(), src_v])
            })
            .map(|o| o.into());
        if tc.has_caught() {
            compile_err = tc.exception();
            tc.reset();
        }
        compiled.unwrap_or(nl)
    };
    let _ = cache.set(scope, name_v, fn_val);
    if let Some(err) = compile_err {
        v8::tc_scope!(let tc, scope);
        let msg = Local::<v8::Object>::try_from(err)
            .ok()
            .and_then(|o| get_prop(tc, o, "message"))
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_else(|| err.to_rust_string_lossy(tc));
        if let Some(ee_ctor) =
            get_prop(tc, global, "ErrorEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let init = v8::Object::new(tc);
            let mv = v8_str(tc, &msg);
            let tr = v8::Boolean::new(tc, true);
            set_prop(tc, init, "message", mv.into());
            set_prop(tc, init, "error", err);
            set_prop(tc, init, "cancelable", tr.into());
            let ty = v8_str(tc, "error");
            if let Some(ev) = ee_ctor.new_instance(tc, &[ty.into(), init.into()]) {
                let _ = call_method(tc, global, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    rv.set(fn_val);
}

pub(crate) fn invalidate_inline_handler(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr_name: &str,
    was_present: bool,
) {
    if !attr_name.starts_with("on") || attr_name.len() <= 2 {
        return;
    }
    let ks = v8_str(scope, attr_name);
    if let Some(cache) = get_prop(scope, el, "__inlineHandlerCache")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = cache.delete(scope, ks.into());
    }
    if !was_present {
        return;
    }
    if let Some(store) =
        get_prop(scope, el, "__onHandlers").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = store.delete(scope, ks.into());
    }
    let is_body_or_fs = get_prop(scope, el, "localName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| matches!(s.to_rust_string_lossy(scope).as_str(), "body" | "frameset"));
    if is_body_or_fs {
        let ev_name = v8_str(scope, &attr_name[2..]);
        let in_body_set = get_prop(scope, global, "_BODY_WINDOW_EVENT_SET")
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .is_some_and(|set| set.has(scope, ev_name.into()).unwrap_or(false));
        if in_body_set {
            if let Some(wstore) = get_prop(scope, global, "__windowOnHandlers")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = wstore.delete(scope, ks.into());
            }
        }
    }
}

unsafe extern "C" fn cb_refl_str_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(attr) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let Some(v) = call_method(scope, args.this(), "getAttribute", &[attr]) else {
        return;
    };
    if v.is_null() {
        rv.set(v8_str(scope, "").into());
    } else {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_refl_str_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(attr) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let Some(sv) = args.get(0).to_string(scope) else {
        return;
    };
    let _ = call_method(scope, args.this(), "setAttribute", &[attr, sv.into()]);
}

pub(crate) unsafe extern "C" fn cb_refl_null_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(attr) = read_patch_slot(scope, args.data()) else {
        return;
    };
    if let Some(v) = call_method(scope, args.this(), "getAttribute", &[attr]) {
        rv.set(v);
    }
}

pub(crate) unsafe extern "C" fn cb_refl_null_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(attr) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let val = args.get(0);
    if val.is_null_or_undefined() {
        let _ = call_method(scope, args.this(), "removeAttribute", &[attr]);
    } else if let Some(sv) = val.to_string(scope) {
        let _ = call_method(scope, args.this(), "setAttribute", &[attr, sv.into()]);
    }
}

unsafe extern "C" fn cb_tab_index_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let tk = v8_str(scope, "tabindex");
    if let Some(raw_s) = call_method(scope, this, "getAttribute", &[tk.into()])
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
    {
        let s = raw_s.to_rust_string_lossy(scope);
        let trimmed = s.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
        let (sign, rest) = if let Some(r) = trimmed.strip_prefix('-') {
            (-1i64, r)
        } else if let Some(r) = trimmed.strip_prefix('+') {
            (1i64, r)
        } else {
            (1i64, trimmed)
        };
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            if let Ok(u) = digits.parse::<i64>() {
                let signed = u.saturating_mul(sign);
                if (i32::MIN as i64..=i32::MAX as i64).contains(&signed) {
                    rv.set(v8::Integer::new(scope, signed as i32).into());
                    return;
                }
            }
        }
    }
    let ln = get_prop(scope, this, "localName")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let dflt = if matches!(ln.as_str(), "a" | "area") {
        0
    } else if ln == "link" {
        let hk = v8_str(scope, "href");
        if call_method(scope, this, "hasAttribute", &[hk.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            0
        } else {
            -1
        }
    } else if matches!(
        ln.as_str(),
        "button" | "input" | "select" | "textarea" | "iframe"
    ) {
        0
    } else {
        -1
    };
    rv.set(v8::Integer::new(scope, dflt).into());
}

unsafe extern "C" fn cb_tab_index_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(i) = args.get(0).int32_value(scope) else {
        return;
    };
    let tk = v8_str(scope, "tabindex");
    let sv = v8_str(scope, &i.to_string());
    let _ = call_method(scope, args.this(), "setAttribute", &[tk.into(), sv.into()]);
}

pub(crate) const SR_CTOR_SLOT_KEY: &str = "__diting_sr_ctor_slot";

unsafe extern "C" fn cb_attach_shadow(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let opts_v = args.get(0);
    let mode_s = Local::<v8::Object>::try_from(opts_v)
        .ok()
        .and_then(|o| get_prop(scope, o, "mode"))
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if mode_s != "open" && mode_s != "closed" {
        svg_throw_type(
            scope,
            "Failed to execute attachShadow on Element: the mode value is not a valid ShadowRootMode.",
        );
        return;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let ns_ok = get_prop(scope, this, "namespaceURI")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml");
    let ln = get_prop(scope, this, "localName")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let ln_v = v8_str(scope, &ln);
    let allowed = ns_ok
        && (get_prop(scope, global, "__diting_shadowHostNames")
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .and_then(|s| s.has(scope, ln_v.into()))
            .unwrap_or(false)
            || super::custom_elements_core_d1n::is_valid_ce_name(&ln));
    if !allowed {
        svg_throw_dom(
            scope,
            "Failed to execute attachShadow on Element: this element does not support attachShadow",
            "NotSupportedError",
        );
        return;
    }
    if get_prop(scope, this, "_shadowRoot").is_some_and(|v| v.boolean_value(scope)) {
        svg_throw_dom(
            scope,
            "Failed to execute attachShadow on Element: the element already hosts a shadow tree.",
            "NotSupportedError",
        );
        return;
    }
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let nid = nid_val(scope, this);
    let mv = v8_str(scope, &mode_s);
    let Some(rn_v) = call_method(scope, ops, "op_shadow_attach", &[nid, mv.into()]) else {
        return;
    };
    let rn = rn_v.int32_value(scope).unwrap_or(-1);
    if rn == -2 {
        svg_throw_dom(
            scope,
            "Failed to execute attachShadow on Element: the element already hosts a shadow tree.",
            "NotSupportedError",
        );
        return;
    }
    if rn < 0 {
        svg_throw_dom(
            scope,
            "Failed to execute attachShadow on Element: this element does not support attachShadow",
            "NotSupportedError",
        );
        return;
    }
    let Some(sr_ctor) = get_prop(scope, global, SR_CTOR_SLOT_KEY)
        .and_then(|sv| read_patch_slot(scope, sv))
        .or_else(|| get_prop(scope, global, "ShadowRoot"))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(shadow) = sr_ctor.new_instance(scope, &[rn_v, this.into(), opts_v]) else {
        return;
    };
    {
        let opts_obj = Local::<v8::Object>::try_from(opts_v).ok();
        let del_f = opts_obj
            .and_then(|o| get_prop(scope, o, "delegatesFocus"))
            .is_some_and(|v| v.boolean_value(scope));
        let clon = opts_obj
            .and_then(|o| get_prop(scope, o, "clonable"))
            .is_some_and(|v| v.boolean_value(scope));
        let ser = opts_obj
            .and_then(|o| get_prop(scope, o, "serializable"))
            .is_some_and(|v| v.boolean_value(scope));
        let man = opts_obj
            .and_then(|o| get_prop(scope, o, "slotAssignment"))
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "manual");
        let cmd = v8_str(scope, "set_shadow_flags");
        let rn_s = v8_str(scope, &rn.to_string());
        let fl_s = v8_str(
            scope,
            &format!(
                "{}|{}|{}|{}",
                u8::from(del_f),
                u8::from(clon),
                u8::from(ser),
                u8::from(man)
            ),
        );
        let _ = call_method(
            scope,
            ops,
            "op_dom",
            &[cmd.into(), rn_s.into(), fl_s.into()],
        );
    }
    if let Some(cache) =
        get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let _ = cache.set(scope, rn_v, shadow.into());
    }
    def_own_hidden(scope, this, "_shadowRoot", shadow.into());
    rv.set(shadow.into());
}

unsafe extern "C" fn cb_shadow_root_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let mut sr_opt = get_prop(scope, this, "_shadowRoot")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if sr_opt.is_none() {
        let Some(ops) = ops_obj(scope, global) else {
            rv.set_null();
            return;
        };
        let cmd = v8_str(scope, "shadow_root_of");
        let ns = nid_val(scope, this)
            .to_string(scope)
            .unwrap_or_else(|| v8_str(scope, "undefined"));
        let emp = v8_str(scope, "");
        let got = call_method(scope, ops, "op_dom", &[cmd.into(), ns.into(), emp.into()])
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "-1".to_string());
        if got == "-1" {
            rv.set_null();
            return;
        }
        let mut fields = got.split('|');
        if let (Some(rn_str), Some(mode_str)) = (fields.next(), fields.next()) {
            let del_f = fields.next() == Some("1");
            let clon = fields.next() == Some("1");
            let ser = fields.next() == Some("1");
            let slot_a = fields.next().unwrap_or("named");
            if let Ok(rn_num) = rn_str.parse::<f64>() {
                if let Some(sr_ctor) = get_prop(scope, global, SR_CTOR_SLOT_KEY)
                    .and_then(|sv| read_patch_slot(scope, sv))
                    .or_else(|| get_prop(scope, global, "ShadowRoot"))
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let rnv = v8::Number::new(scope, rn_num);
                    let opts = v8::Object::new(scope);
                    set_str(scope, opts, "mode", mode_str);
                    set_str(scope, opts, "slotAssignment", slot_a);
                    let df_v = v8::Boolean::new(scope, del_f);
                    let cl_v = v8::Boolean::new(scope, clon);
                    let sr_v = v8::Boolean::new(scope, ser);
                    let df_k: Local<Name> = v8_str(scope, "delegatesFocus").into();
                    let cl_k: Local<Name> = v8_str(scope, "clonable").into();
                    let sr_k: Local<Name> = v8_str(scope, "serializable").into();
                    let _ = opts.set(scope, df_k.into(), df_v.into());
                    let _ = opts.set(scope, cl_k.into(), cl_v.into());
                    let _ = opts.set(scope, sr_k.into(), sr_v.into());
                    if let Some(sr) =
                        sr_ctor.new_instance(scope, &[rnv.into(), this.into(), opts.into()])
                    {
                        if let Some(cache) = get_prop(scope, global, "_cache")
                            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                        {
                            let _ = cache.set(scope, rnv.into(), sr.into());
                        }
                        def_own_hidden(scope, this, "_shadowRoot", sr.into());
                        sr_opt = Some(sr);
                    }
                }
            }
        }
    }
    if let Some(sr) = sr_opt {
        let is_open = get_prop(scope, sr, "mode")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "open");
        if is_open {
            rv.set(sr.into());
            return;
        }
    }
    rv.set_null();
}

const ARIA_PROPS: [(&str, &str); 46] = [
    ("ariaAtomic", "aria-atomic"),
    ("ariaAutoComplete", "aria-autocomplete"),
    ("ariaBrailleLabel", "aria-braillelabel"),
    ("ariaBrailleRoleDescription", "aria-brailleroledescription"),
    ("ariaBusy", "aria-busy"),
    ("ariaChecked", "aria-checked"),
    ("ariaColCount", "aria-colcount"),
    ("ariaColIndex", "aria-colindex"),
    ("ariaColIndexText", "aria-colindextext"),
    ("ariaColSpan", "aria-colspan"),
    ("ariaCurrent", "aria-current"),
    ("ariaDescription", "aria-description"),
    ("ariaDisabled", "aria-disabled"),
    ("ariaExpanded", "aria-expanded"),
    ("ariaHasPopup", "aria-haspopup"),
    ("ariaHidden", "aria-hidden"),
    ("ariaInvalid", "aria-invalid"),
    ("ariaKeyShortcuts", "aria-keyshortcuts"),
    ("ariaLabel", "aria-label"),
    ("ariaLevel", "aria-level"),
    ("ariaLive", "aria-live"),
    ("ariaModal", "aria-modal"),
    ("ariaMultiLine", "aria-multiline"),
    ("ariaMultiSelectable", "aria-multiselectable"),
    ("ariaOrientation", "aria-orientation"),
    ("ariaPlaceholder", "aria-placeholder"),
    ("ariaPosInSet", "aria-posinset"),
    ("ariaPressed", "aria-pressed"),
    ("ariaReadOnly", "aria-readonly"),
    ("ariaRelevant", "aria-relevant"),
    ("ariaRequired", "aria-required"),
    ("ariaRoleDescription", "aria-roledescription"),
    ("ariaRowCount", "aria-rowcount"),
    ("ariaRowIndex", "aria-rowindex"),
    ("ariaRowIndexText", "aria-rowindextext"),
    ("ariaRowSpan", "aria-rowspan"),
    ("ariaSelected", "aria-selected"),
    ("ariaSetSize", "aria-setsize"),
    ("ariaSort", "aria-sort"),
    ("ariaValueMax", "aria-valuemax"),
    ("ariaValueMin", "aria-valuemin"),
    ("ariaValueNow", "aria-valuenow"),
    ("ariaValueText", "aria-valuetext"),
    ("role", "role"),
    ("slot", "slot"),
    ("tabIndex", "tabindex"),
];

pub(crate) fn install_element_queries_and_aria(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    svg_dmth(scope, ep, "querySelector", 1, cb_el_query_selector, None);
    svg_dmth(
        scope,
        ep,
        "querySelectorAll",
        1,
        cb_el_query_selector_all,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "getElementsByTagName",
        1,
        cb_el_by_tag_name,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "getElementsByTagNameNS",
        2,
        cb_el_by_tag_name_ns,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "getElementsByClassName",
        1,
        cb_el_by_class_name,
        None,
    );
    svg_dmth(scope, ep, "matches", 1, cb_el_matches, None);
    svg_dmth(scope, ep, "closest", 1, cb_el_closest, None);
    svg_dmth(
        scope,
        ep,
        "insertAdjacentHTML",
        2,
        cb_el_insert_adj_html,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "insertAdjacentElement",
        2,
        cb_el_insert_adj_elem,
        None,
    );
    svg_dmth(
        scope,
        ep,
        "insertAdjacentText",
        2,
        cb_el_insert_adj_text,
        None,
    );
}

pub(crate) fn install_element_aria_and_shadow(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    if let Some(rih) = make_native_fn(
        scope,
        cb_resolve_inline_handler,
        "_resolveInlineHandler",
        2,
        None,
    ) {
        install_hidden_val(scope, global, "__diting_resolveInlineHandler", rih.into());
        push_hide_list(scope, global, "__diting_resolveInlineHandler");
    }

    // slot, tabIndex & 43 ARIAMixin properties
    {
        let ss = v8_str(scope, "slot");
        let sslot = alloc_patch_slot(scope, global, ss.into());
        svg_dacc(
            scope,
            ep,
            "slot",
            cb_refl_str_get,
            Some(cb_refl_str_set),
            Some(sslot),
        );
    }
    svg_dacc(
        scope,
        ep,
        "tabIndex",
        cb_tab_index_get,
        Some(cb_tab_index_set),
        None,
    );
    for &(prop, attr) in &ARIA_PROPS[..43] {
        let pk: Local<Name> = v8_str(scope, prop).into();
        if ep.has_own_property(scope, pk).unwrap_or(false) {
            continue;
        }
        let as_v = v8_str(scope, attr);
        let aslot = alloc_patch_slot(scope, global, as_v.into());
        svg_dacc(
            scope,
            ep,
            prop,
            cb_refl_null_get,
            Some(cb_refl_null_set),
            Some(aslot),
        );
    }

    svg_dmth(scope, ep, "attachShadow", 1, cb_attach_shadow, None);
    svg_dacc(scope, ep, "shadowRoot", cb_shadow_root_get, None, None);
}
