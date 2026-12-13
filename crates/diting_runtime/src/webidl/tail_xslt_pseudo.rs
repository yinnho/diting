//! Native Rust implementation of `tail_members.js` Part 4 (Phase D1b):
//! `XSLTProcessor`, Chrome 157 `Iterator.prototype.{join, includes}`,
//! `CSSPseudoElement` + `Element.prototype.pseudo`, and the unified
//! `install_tail_members` entry point.

use super::convert::{illegal_invocation as illegal, throw_type_error as fail};
use super::finalize::obj_helpers;
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::htmlelement_api::get_own_desc;
use super::tail_canvas_range::install_tail_canvas_range;
use super::tail_chrome157::install_tail_chrome157;
use super::tail_dom_canvas::{
    alloc_pair_slot, alloc_patch_slot, def_method_if_missing, def_ro_if_missing,
    install_tail_dom_canvas, new_wm, obj_create_proto, proto_of, read_patch_slot, require_args,
    seat_proto_order,
};
use super::tail_media_css::install_tail_media_css;
use super::tail_transports::install_tail_transports;
use super::tail_xr_events::install_tail_xr_events;
use super::value_families::is_instance_of_global;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn tail_xslt_pseudo_external_refs() -> [RawCb; 12] {
    [
        cb_xslt_import,
        cb_xslt_transform_doc,
        cb_xslt_transform_frag,
        cb_xslt_set_param,
        cb_xslt_get_param,
        cb_xslt_remove_param,
        cb_xslt_clear_params,
        cb_xslt_reset,
        cb_iter_join,
        cb_iter_includes,
        cb_pseudo_get,
        cb_elem_pseudo,
    ]
}

// ---------------------------------------------------------------------------
// 1. XSLTProcessor
// ---------------------------------------------------------------------------

fn xslt_use<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    wm_slot: i32,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !is_instance_of_global(scope, global, this.into(), "XSLTProcessor") {
        illegal(scope);
        return None;
    }
    let wm = read_patch_slot(scope, global, wm_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if let Some(v) = wm_get(scope, wm, this.into()) {
        if let Ok(o) = Local::<v8::Object>::try_from(v) {
            return Some(o);
        }
    }
    let rec = v8::Object::new(scope);
    let sk = v8::String::new(scope, "sheet").unwrap();
    let pk = v8::String::new(scope, "params").unwrap();
    let nv = v8::null(scope);
    let params = v8::Map::new(scope);
    rec.set(scope, sk.into(), nv.into());
    rec.set(scope, pk.into(), params.into());
    wm_set(scope, wm, this.into(), rec.into());
    Some(rec)
}

fn is_dom_node(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>) -> bool {
    let Ok(o) = Local::<v8::Object>::try_from(v) else {
        return false;
    };
    matches!(node_type_num(scope, o), 1..=11)
}

fn node_type_num(scope: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>) -> i32 {
    let k = v8::String::new(scope, "nodeType").unwrap();
    o.get(scope, k.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

fn node_local_name(scope: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>) -> String {
    let lk = v8::String::new(scope, "localName").unwrap();
    if let Some(v) = o.get(scope, lk.into()) {
        if v.is_string() {
            let s = v.to_rust_string_lossy(scope);
            if !s.is_empty() {
                return s;
            }
        }
    }
    let nk = v8::String::new(scope, "nodeName").unwrap();
    let raw = o
        .get(scope, nk.into())
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    match raw.rsplit_once(':') {
        Some((_, tail)) => tail.to_string(),
        None => raw,
    }
}

fn nodes_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ck = v8::String::new(scope, "content").unwrap();
    let cnk = v8::String::new(scope, "childNodes").unwrap();
    let lk = v8::String::new(scope, "length").unwrap();
    if let Some(content) = node
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(cn) = content
            .get(scope, cnk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = cn
                .get(scope, lk.into())
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if len > 0 {
                return Some(cn);
            }
        }
    }
    node.get(scope, cnk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn xslt_select(
    scope: &mut v8::PinScope<'_, '_>,
    src: Option<Local<v8::Object>>,
    sel: &str,
) -> String {
    let Some(s) = src else {
        return String::new();
    };
    if sel.is_empty() {
        return String::new();
    }
    let tck = v8::String::new(scope, "textContent").unwrap();
    if node_local_name(scope, s) == sel {
        return s
            .get(scope, tck.into())
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
    }
    let gk = v8::String::new(scope, "getElementsByTagName").unwrap();
    let Some(gf) = s
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return String::new();
    };
    let Some(sel_s) = v8::String::new(scope, sel) else {
        return String::new();
    };
    let Some(list) = gf
        .call(scope, s.into(), &[sel_s.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return String::new();
    };
    let Some(first) = list
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return String::new();
    };
    first
        .get(scope, tck.into())
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn xslt_fill<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'s, v8::Object>,
    ce_fn: Local<'s, v8::Function>,
    ct_fn: Local<'s, v8::Function>,
    src: Option<Local<'s, v8::Object>>,
    parent: Local<'s, v8::Object>,
    node: Local<'s, v8::Object>,
    ancestors: &mut Vec<Local<'s, v8::Object>>,
) {
    if ancestors.len() >= 64 || ancestors.iter().any(|a| a.strict_equals(node.into())) {
        return;
    }
    ancestors.push(node);
    let Some(kids) = nodes_of(scope, node) else {
        ancestors.pop();
        return;
    };
    let lk = v8::String::new(scope, "length").unwrap();
    let len = kids
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(65536);
    let apk = v8::String::new(scope, "appendChild").unwrap();
    let Some(append_fn) = parent
        .get(scope, apk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        ancestors.pop();
        return;
    };
    for i in 0..len {
        let Some(c) = kids
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let nt = node_type_num(scope, c);
        if nt == 3 {
            let dk = v8::String::new(scope, "data").unwrap();
            if let Some(dv) = c.get(scope, dk.into()) {
                let dstr = dv.to_rust_string_lossy(scope);
                if !dstr.trim().is_empty() {
                    if let Some(tn) = ct_fn.call(scope, doc.into(), &[dv]) {
                        let _ = append_fn.call(scope, parent.into(), &[tn]);
                    }
                }
            }
        } else if nt == 1 {
            let ln = node_local_name(scope, c);
            if ln == "value-of" {
                let gak = v8::String::new(scope, "getAttribute").unwrap();
                let sk = v8::String::new(scope, "select").unwrap();
                let sel = c
                    .get(scope, gak.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|f| f.call(scope, c.into(), &[sk.into()]))
                    .filter(|v| !v.is_null_or_undefined())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let text = xslt_select(scope, src, &sel);
                let Some(ts) = v8::String::new(scope, &text) else {
                    ancestors.pop();
                    return;
                };
                if let Some(tn) = ct_fn.call(scope, doc.into(), &[ts.into()]) {
                    let _ = append_fn.call(scope, parent.into(), &[tn]);
                }
            } else {
                let Some(lns) = v8::String::new(scope, &ln) else {
                    ancestors.pop();
                    return;
                };
                if let Some(elem) = ce_fn
                    .call(scope, doc.into(), &[lns.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    xslt_fill(scope, doc, ce_fn, ct_fn, src, elem, c, ancestors);
                    let _ = append_fn.call(scope, parent.into(), &[elem.into()]);
                }
            }
        }
    }
    ancestors.pop();
}

fn xslt_produce<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    sheet: Local<'s, v8::Object>,
    source: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let dek = v8::String::new(scope, "documentElement").unwrap();
    let root = if node_type_num(scope, sheet) == 9 {
        Local::<v8::Object>::try_from(sheet.get(scope, dek.into())?).ok()?
    } else {
        sheet
    };
    if node_local_name(scope, root) != "stylesheet" {
        return None;
    }
    let root_kids = nodes_of(scope, root)?;
    let lk = v8::String::new(scope, "length").unwrap();
    let rlen = root_kids
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut tmpl = None;
    for i in 0..rlen {
        if let Some(c) = root_kids
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if node_type_num(scope, c) == 1 && node_local_name(scope, c) == "template" {
                tmpl = Some(c);
                break;
            }
        }
    }
    let tmpl = tmpl?;
    let src = if node_type_num(scope, source) == 9 {
        source
            .get(scope, dek.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    } else {
        Some(source)
    };
    let tmpl_kids = nodes_of(scope, tmpl)?;
    let tlen = tmpl_kids
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut elems = Vec::new();
    for i in 0..tlen {
        if let Some(c) = tmpl_kids
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if node_type_num(scope, c) == 1 {
                elems.push(c);
            }
        }
    }
    if elems.len() != 1 {
        return None;
    }
    let dk = v8::String::new(scope, "document").unwrap();
    let doc = Local::<v8::Object>::try_from(global.get(scope, dk.into())?).ok()?;
    let cek = v8::String::new(scope, "createElement").unwrap();
    let ctk = v8::String::new(scope, "createTextNode").unwrap();
    let ce_fn = Local::<v8::Function>::try_from(doc.get(scope, cek.into())?).ok()?;
    let ct_fn = Local::<v8::Function>::try_from(doc.get(scope, ctk.into())?).ok()?;
    let ln = node_local_name(scope, elems[0]);
    let lns = v8::String::new(scope, &ln)?;
    let out_el =
        Local::<v8::Object>::try_from(ce_fn.call(scope, doc.into(), &[lns.into()])?).ok()?;
    let mut ancestors = Vec::new();
    xslt_fill(
        scope,
        doc,
        ce_fn,
        ct_fn,
        src,
        out_el,
        elems[0],
        &mut ancestors,
    );
    let doc_out = v8::Object::new(scope);
    let ntk = v8::String::new(scope, "nodeType").unwrap();
    let nine = v8::Integer::new(scope, 9);
    doc_out.set(scope, ntk.into(), nine.into());
    doc_out.set(scope, dek.into(), out_el.into());
    Some(doc_out)
}

fn param_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ns: Local<v8::Value>,
    name: Local<v8::Value>,
) -> Option<Local<'s, v8::String>> {
    let ns_s = if ns.is_null_or_undefined() {
        String::new()
    } else {
        ns.to_string(scope)?.to_rust_string_lossy(scope)
    };
    let nm_s = name.to_string(scope)?.to_rust_string_lossy(scope);
    let combined = format!("{ns_s}\0{nm_s}");
    v8::String::new(scope, &combined)
}

unsafe extern "C" fn cb_xslt_import(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(rec) = xslt_use(scope, global, wm_slot, args.this()) else {
        return;
    };
    if !require_args(scope, &args, 1, "importStylesheet", "XSLTProcessor") {
        return;
    }
    let node = args.get(0);
    if !is_dom_node(scope, node) {
        fail(
            scope,
            "Failed to execute 'importStylesheet' on 'XSLTProcessor': parameter 1 is not of type 'Node'.",
        );
        return;
    }
    let sk = v8::String::new(scope, "sheet").unwrap();
    rec.set(scope, sk.into(), node);
}

unsafe extern "C" fn cb_xslt_transform_doc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(rec) = xslt_use(scope, global, wm_slot, args.this()) else {
        return;
    };
    if !require_args(scope, &args, 1, "transformToDocument", "XSLTProcessor") {
        return;
    }
    let source = args.get(0);
    if !is_dom_node(scope, source) {
        fail(
            scope,
            "Failed to execute 'transformToDocument' on 'XSLTProcessor': parameter 1 is not of type 'Node'.",
        );
        return;
    }
    let mut rv = ReturnValue::from_function_callback_info(info);
    let sk = v8::String::new(scope, "sheet").unwrap();
    if let Some(sheet) = rec
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Ok(src_obj) = Local::<v8::Object>::try_from(source) {
            if let Some(doc_out) = xslt_produce(scope, global, sheet, src_obj) {
                rv.set(doc_out.into());
                return;
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_xslt_transform_frag(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(rec) = xslt_use(scope, global, wm_slot, args.this()) else {
        return;
    };
    if !require_args(scope, &args, 2, "transformToFragment", "XSLTProcessor") {
        return;
    }
    let source = args.get(0);
    if !is_dom_node(scope, source) {
        fail(
            scope,
            "Failed to execute 'transformToFragment' on 'XSLTProcessor': parameter 1 is not of type 'Node'.",
        );
        return;
    }
    let owner_v = args.get(1);
    let owner = Local::<v8::Object>::try_from(owner_v).ok();
    if owner.map(|o| node_type_num(scope, o) != 9).unwrap_or(true) {
        fail(
            scope,
            "Failed to execute 'transformToFragment' on 'XSLTProcessor': parameter 2 is not of type 'Document'.",
        );
        return;
    }
    let owner = owner.unwrap();
    let mut rv = ReturnValue::from_function_callback_info(info);
    let sk = v8::String::new(scope, "sheet").unwrap();
    let Some(sheet) = rec
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set(v8::null(scope).into());
        return;
    };
    let Ok(src_obj) = Local::<v8::Object>::try_from(source) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let Some(made) = xslt_produce(scope, global, sheet, src_obj) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let dek = v8::String::new(scope, "documentElement").unwrap();
    let Some(de) = made
        .get(scope, dek.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set(v8::null(scope).into());
        return;
    };
    let cfk = v8::String::new(scope, "createDocumentFragment").unwrap();
    let Some(cf) = owner
        .get(scope, cfk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        rv.set(v8::null(scope).into());
        return;
    };
    let Some(frag) = cf
        .call(scope, owner.into(), &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let cnk = v8::String::new(scope, "cloneNode").unwrap();
    let apk = v8::String::new(scope, "appendChild").unwrap();
    if let (Some(cn_fn), Some(ap_fn)) = (
        de.get(scope, cnk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        frag.get(scope, apk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        let tv = v8::Boolean::new(scope, true);
        if let Some(cloned) = cn_fn.call(scope, de.into(), &[tv.into()]) {
            let _ = ap_fn.call(scope, frag.into(), &[cloned]);
        }
    }
    rv.set(frag.into());
}

unsafe extern "C" fn cb_xslt_set_param(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(rec) = xslt_use(scope, global, wm_slot, args.this()) else {
        return;
    };
    if !require_args(scope, &args, 3, "setParameter", "XSLTProcessor") {
        return;
    }
    let Some(k) = param_key(scope, args.get(0), args.get(1)) else {
        return;
    };
    let pk = v8::String::new(scope, "params").unwrap();
    if let Some(m) = rec
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let _ = m.set(scope, k.into(), args.get(2));
    }
}

unsafe extern "C" fn cb_xslt_get_param(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(rec) = xslt_use(scope, global, wm_slot, args.this()) else {
        return;
    };
    if !require_args(scope, &args, 2, "getParameter", "XSLTProcessor") {
        return;
    }
    let Some(k) = param_key(scope, args.get(0), args.get(1)) else {
        return;
    };
    let pk = v8::String::new(scope, "params").unwrap();
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(m) = rec
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        if let Some(v) = m.get(scope, k.into()) {
            if !v.is_undefined() {
                rv.set(v);
                return;
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_xslt_remove_param(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(rec) = xslt_use(scope, global, wm_slot, args.this()) else {
        return;
    };
    if !require_args(scope, &args, 2, "removeParameter", "XSLTProcessor") {
        return;
    }
    let Some(k) = param_key(scope, args.get(0), args.get(1)) else {
        return;
    };
    let pk = v8::String::new(scope, "params").unwrap();
    if let Some(m) = rec
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let _ = m.delete(scope, k.into());
    }
}

unsafe extern "C" fn cb_xslt_clear_params(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(rec) = xslt_use(scope, global, wm_slot, args.this()) else {
        return;
    };
    let pk = v8::String::new(scope, "params").unwrap();
    if let Some(m) = rec
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        m.clear();
    }
}

unsafe extern "C" fn cb_xslt_reset(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(rec) = xslt_use(scope, global, wm_slot, args.this()) else {
        return;
    };
    let sk = v8::String::new(scope, "sheet").unwrap();
    let nv = v8::null(scope);
    rec.set(scope, sk.into(), nv.into());
    let pk = v8::String::new(scope, "params").unwrap();
    if let Some(m) = rec
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        m.clear();
    }
}

// ---------------------------------------------------------------------------
// 2. Chrome 157 Iterator.prototype.{join, includes}
// ---------------------------------------------------------------------------

fn iter_close_suppress<'s>(scope: &mut v8::PinScope<'s, '_>, iter: Local<'_, v8::Value>) {
    let Ok(obj) = Local::<v8::Object>::try_from(iter) else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let rk = v8::String::new(tc, "return").unwrap();
    if let Some(ret_fn) = obj
        .get(tc, rk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = ret_fn.call(tc, iter, &[]);
    }
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_iter_join(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !this.is_object() && !this.is_function() {
        fail(scope, "Iterator.prototype.join called on non-object");
        return;
    }
    let sep = if args.length() > 0 && !args.get(0).is_undefined() {
        let Some(s) = args.get(0).to_string(scope) else {
            iter_close_suppress(scope, this.into());
            return;
        };
        s.to_rust_string_lossy(scope)
    } else {
        ",".to_string()
    };
    let nk = v8::String::new(scope, "next").unwrap();
    let dk = v8::String::new(scope, "done").unwrap();
    let vk = v8::String::new(scope, "value").unwrap();
    const MAX_JOIN_BYTES: usize = 64 * 1024 * 1024;
    let mut out = String::new();
    let mut utf16_len: usize = 0;
    let sep_u16 = sep.encode_utf16().count();
    let mut first = true;
    let mut steps = 0usize;
    loop {
        if (steps & 0x3ff) == 0 && scope.is_execution_terminating() {
            return;
        }
        steps += 1;
        v8::scope!(let sub, scope);
        let Some(next_val) = this.get(sub, nk.into()) else {
            return;
        };
        let Ok(next_fn) = Local::<v8::Function>::try_from(next_val) else {
            fail(sub, "this.next is not a function");
            return;
        };
        let Some(step_val) = next_fn.call(sub, this.into(), &[]) else {
            return;
        };
        let Ok(step) = Local::<v8::Object>::try_from(step_val) else {
            fail(sub, "Iterator result is not an object");
            return;
        };
        let Some(done_v) = step.get(sub, dk.into()) else {
            return;
        };
        if done_v.boolean_value(sub) {
            break;
        }
        let Some(val) = step.get(sub, vk.into()) else {
            return;
        };
        let piece = if !val.is_null_or_undefined() {
            let v_res = {
                v8::tc_scope!(let tc, sub);
                match val.to_string(tc) {
                    Some(vs) => Ok(vs),
                    None => {
                        let ex = tc.exception();
                        tc.reset();
                        Err(ex)
                    }
                }
            };
            let vs = match v_res {
                Ok(vs) => vs,
                Err(ex) => {
                    iter_close_suppress(sub, this.into());
                    if let Some(e) = ex {
                        sub.throw_exception(e);
                    }
                    return;
                }
            };
            Some((vs.length(), vs.to_rust_string_lossy(sub)))
        } else {
            None
        };
        let add_u16 = (if first { 0 } else { sep_u16 }) + piece.as_ref().map_or(0, |(n, _)| *n);
        let add_bytes =
            (if first { 0 } else { sep.len() }) + piece.as_ref().map_or(0, |(_, s)| s.len());
        if utf16_len.saturating_add(add_u16) > v8::String::MAX_LENGTH
            || out.len().saturating_add(add_bytes) > MAX_JOIN_BYTES
        {
            iter_close_suppress(sub, this.into());
            let msg = v8::String::new(sub, "Invalid string length").unwrap();
            let err = v8::Exception::range_error(sub, msg);
            sub.throw_exception(err);
            return;
        }
        if !first {
            out.push_str(&sep);
        }
        first = false;
        if let Some((_, ps)) = piece {
            out.push_str(&ps);
        }
        utf16_len += add_u16;
    }
    let Some(res) = v8::String::new(scope, &out) else {
        let msg = v8::String::new(scope, "Invalid string length").unwrap();
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
        return;
    };
    ReturnValue::from_function_callback_info(info).set(res.into());
}

unsafe extern "C" fn cb_iter_includes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let target = args.get(0);
    let this = args.this();
    let nk = v8::String::new(scope, "next").unwrap();
    let dk = v8::String::new(scope, "done").unwrap();
    let vk = v8::String::new(scope, "value").unwrap();
    let mut rv = ReturnValue::from_function_callback_info(info);
    let mut steps = 0usize;
    loop {
        if (steps & 0x3ff) == 0 && scope.is_execution_terminating() {
            return;
        }
        steps += 1;
        v8::scope!(let sub, scope);
        let Some(next_val) = this.get(sub, nk.into()) else {
            return;
        };
        let Ok(next_fn) = Local::<v8::Function>::try_from(next_val) else {
            fail(sub, "this.next is not a function");
            return;
        };
        let Some(step_val) = next_fn.call(sub, this.into(), &[]) else {
            return;
        };
        let Ok(step) = Local::<v8::Object>::try_from(step_val) else {
            fail(sub, "Iterator result is not an object");
            return;
        };
        let Some(done_v) = step.get(sub, dk.into()) else {
            return;
        };
        if done_v.boolean_value(sub) {
            break;
        }
        let Some(val) = step.get(sub, vk.into()) else {
            return;
        };
        if val.same_value_zero(target) {
            rv.set(v8::Boolean::new(sub, true).into());
            return;
        }
    }
    rv.set(v8::Boolean::new(scope, false).into());
}

// ---------------------------------------------------------------------------
// 3. CSSPseudoElement & Element.prototype.pseudo
// ---------------------------------------------------------------------------

const PSEUDO_KEYS: [&str; 3] = ["type", "element", "parent"];

unsafe extern "C" fn cb_pseudo_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 2;
    let key_idx = (packed & 0x3) as usize;
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(rec) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(&key) = PSEUDO_KEYS.get(key_idx) else {
        return;
    };
    let kk = v8::String::new(scope, key).unwrap();
    if let Some(v) = rec.get(scope, kk.into()) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

unsafe extern "C" fn cb_elem_pseudo(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let pair_idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(pair) =
        read_patch_slot(scope, global, pair_idx).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(slots_wm) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(cache_wm) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let parent = args.this();
    let on_el = is_instance_of_global(scope, global, parent.into(), "Element");
    let pseudo_rec =
        wm_get(scope, slots_wm, parent.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let on_pseudo = pseudo_rec.is_some();
    if !on_el && !on_pseudo {
        illegal(scope);
        return;
    }
    if args.length() < 1 {
        let iface = if on_el { "Element" } else { "CSSPseudoElement" };
        fail(
            scope,
            &format!(
                "Failed to execute 'pseudo' on '{iface}': 1 argument required, but only 0 present."
            ),
        );
        return;
    }
    let Some(ts) = args.get(0).to_string(scope) else {
        return;
    };
    let t = ts.to_rust_string_lossy(scope);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !matches!(
        t.as_str(),
        "::before" | "::after" | "::marker" | "::backdrop" | "::view-transition"
    ) {
        rv.set(v8::null(scope).into());
        return;
    }
    let map = match wm_get(scope, cache_wm, parent.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        Some(m) => m,
        None => {
            let m = v8::Map::new(scope);
            wm_set(scope, cache_wm, parent.into(), m.into());
            m
        }
    };
    if let Some(cached) = map.get(scope, ts.into()) {
        if !cached.is_undefined() {
            rv.set(cached);
            return;
        }
    }
    let Some(cp) = proto_of(scope, global, "CSSPseudoElement") else {
        return;
    };
    let Some(obj) = obj_create_proto(scope, cp) else {
        return;
    };
    let element: Local<v8::Value> = if on_el {
        parent.into()
    } else {
        let ek = v8::String::new(scope, "element").unwrap();
        pseudo_rec
            .and_then(|r| r.get(scope, ek.into()))
            .unwrap_or_else(|| parent.into())
    };
    let rec = v8::Object::new(scope);
    let k0 = v8::String::new(scope, "type").unwrap();
    let k1 = v8::String::new(scope, "element").unwrap();
    let k2 = v8::String::new(scope, "parent").unwrap();
    rec.set(scope, k0.into(), ts.into());
    rec.set(scope, k1.into(), element);
    rec.set(scope, k2.into(), parent.into());
    wm_set(scope, slots_wm, obj.into(), rec.into());
    let _ = map.set(scope, ts.into(), obj.into());
    rv.set(obj.into());
}

// ---------------------------------------------------------------------------
// Unified entry point replacing `tail_members.js`
// ---------------------------------------------------------------------------

pub fn install_tail_members(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    install_tail_dom_canvas(scope, global, wm);
    install_tail_canvas_range(scope, global, wm);
    install_tail_media_css(scope, global, wm);
    install_tail_transports(scope, global, wm);
    install_tail_chrome157(scope, global);
    install_tail_xr_events(scope, global, wm);

    // XSLTProcessor
    if let Some(xp) = proto_of(scope, global, "XSLTProcessor") {
        if let Some(xwm) = new_wm(scope, global) {
            let slot = alloc_patch_slot(scope, global, xwm.into());
            let d = v8::Integer::new(scope, slot);
            def_method_if_missing(
                scope,
                xp,
                "importStylesheet",
                1,
                cb_xslt_import,
                Some(d.into()),
            );
            def_method_if_missing(
                scope,
                xp,
                "transformToDocument",
                1,
                cb_xslt_transform_doc,
                Some(d.into()),
            );
            def_method_if_missing(
                scope,
                xp,
                "transformToFragment",
                2,
                cb_xslt_transform_frag,
                Some(d.into()),
            );
            def_method_if_missing(
                scope,
                xp,
                "setParameter",
                3,
                cb_xslt_set_param,
                Some(d.into()),
            );
            def_method_if_missing(
                scope,
                xp,
                "getParameter",
                2,
                cb_xslt_get_param,
                Some(d.into()),
            );
            def_method_if_missing(
                scope,
                xp,
                "removeParameter",
                2,
                cb_xslt_remove_param,
                Some(d.into()),
            );
            def_method_if_missing(
                scope,
                xp,
                "clearParameters",
                0,
                cb_xslt_clear_params,
                Some(d.into()),
            );
            def_method_if_missing(scope, xp, "reset", 0, cb_xslt_reset, Some(d.into()));
            seat_proto_order(
                scope,
                xp,
                &[
                    "clearParameters",
                    "getParameter",
                    "importStylesheet",
                    "removeParameter",
                    "reset",
                    "setParameter",
                    "transformToDocument",
                    "transformToFragment",
                    "constructor",
                ],
            );
        }
    }

    // Iterator.prototype.{join, includes}
    if let Some(ip) = proto_of(scope, global, "Iterator") {
        def_method_if_missing(scope, ip, "join", 1, cb_iter_join, None);
        def_method_if_missing(scope, ip, "includes", 1, cb_iter_includes, None);
    }

    // CSSPseudoElement & Element.prototype.pseudo
    if let (Some(cp), Some(ep)) = (
        proto_of(scope, global, "CSSPseudoElement"),
        proto_of(scope, global, "Element"),
    ) {
        if let (Some(slots_wm), Some(cache_wm)) = (new_wm(scope, global), new_wm(scope, global)) {
            let s_slot = alloc_patch_slot(scope, global, slots_wm.into());
            for (i, name) in PSEUDO_KEYS.iter().enumerate() {
                let d = v8::Integer::new(scope, (s_slot << 2) | i as i32);
                def_ro_if_missing(scope, cp, name, cb_pseudo_get, Some(d.into()));
            }
            let pair_slot = alloc_pair_slot(scope, global, slots_wm.into(), cache_wm.into());
            let pair_smi = v8::Integer::new(scope, pair_slot);
            def_method_if_missing(
                scope,
                cp,
                "pseudo",
                1,
                cb_elem_pseudo,
                Some(pair_smi.into()),
            );
            def_method_if_missing(
                scope,
                ep,
                "pseudo",
                1,
                cb_elem_pseudo,
                Some(pair_smi.into()),
            );
            if let Some(helpers) = obj_helpers(scope, global) {
                let ck: Local<Name> = v8::String::new(scope, "constructor").unwrap().into();
                if let Some(cdesc) = get_own_desc(scope, &helpers, cp, "constructor") {
                    let cfgk = v8::String::new(scope, "configurable").unwrap();
                    if cdesc
                        .get(scope, cfgk.into())
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false)
                    {
                        let _ = cp.delete(scope, ck.into());
                        let _ = helpers.def.call(
                            scope,
                            helpers.object.into(),
                            &[cp.into(), ck.into(), cdesc.into()],
                        );
                    }
                }
            }
            let tag_sym = v8::Symbol::get_to_string_tag(scope);
            if cp.has_own_property(scope, tag_sym.into()) != Some(true) {
                let tv = v8::String::new(scope, "CSSPseudoElement").unwrap();
                let _ = cp.define_own_property(
                    scope,
                    tag_sym.into(),
                    tv.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
}
