//! Native Rust implementations of 10 DOM/form/input helper JS files (Phase D1c):
//! - `dom_op_tables.js` (`_DOM_MUTATION_COMMANDS`, `_domStrA1`, `_domNumA2`)
//! - `shallow_clone.js` (`_shallowCloneNode`)
//! - `mirror_select.js` (`_mirrorSelectLabel`)
//! - `document_membership.js` (`_nodeInDocument`, `__diting_shadowHostNames`)
//! - `dom_parse.js` (`_domParse`)
//! - `scan_bridge.js` (`_scanAppend`, `_scanInsertBefore`, `_scanRemove`, `_scanSubtree`)
//! - `hover_bridges.js` (`__diting_setHoverTree`, `__diting_setActiveTree`)
//! - `computed_size.js` (`__usedSize`)
//! - `form_state.js` (`_fileInputs`, `FileList`, `_makeFileList`)
//! - `htmlinputconv.js` (`_INPUT_*`, `_inputParseNumber`, `_inputFormatNumber`)

use super::convert::{illegal_invocation as illegal, throw_type_error as fail};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::htmlelement_api::has_own;
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, new_wm, obj_create_proto, read_patch_slot,
};
use super::value_families::push_hide_list;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn dom_shims_d1c_external_refs() -> [RawCb; 18] {
    [
        cb_shallow_clone_node,
        cb_mirror_select_label,
        cb_node_in_document,
        cb_dom_parse,
        cb_scan_op,
        cb_hover_active_bridge,
        cb_used_size,
        cb_filelist_ctor,
        cb_make_filelist,
        cb_filelist_len,
        cb_filelist_item,
        cb_filelist_iter,
        cb_input_parse_number,
        cb_input_format_number,
        cb_unused_0,
        cb_unused_1,
        cb_unused_2,
        cb_unused_3,
    ]
}

unsafe extern "C" fn cb_unused_0(_info: *const FunctionCallbackInfo) {}
unsafe extern "C" fn cb_unused_1(_info: *const FunctionCallbackInfo) {}
unsafe extern "C" fn cb_unused_2(_info: *const FunctionCallbackInfo) {}
unsafe extern "C" fn cb_unused_3(_info: *const FunctionCallbackInfo) {}

pub(super) fn install_hidden_val(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    name: &str,
    val: Local<v8::Value>,
) {
    if has_own(scope, global, name) {
        return;
    }
    let k = v8::String::new(scope, name).unwrap();
    let _ = global.define_own_property(scope, k.into(), val, PropertyAttribute::DONT_ENUM);
    push_hide_list(scope, global, name);
}

fn make_string_set<'s>(scope: &mut v8::PinScope<'s, '_>, items: &[&str]) -> Local<'s, v8::Set> {
    let set = v8::Set::new(scope);
    for &s in items {
        let vs = v8::String::new(scope, s).unwrap();
        let _ = set.add(scope, vs.into());
    }
    set
}

fn bump_mutation_epoch(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let ek = v8::String::new(scope, "_ditingMutationEpoch").unwrap();
    let cur = global
        .get(scope, ek.into())
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let next = v8::Number::new(scope, cur + 1.0);
    global.set(scope, ek.into(), next.into());
}

// ---------------------------------------------------------------------------
// 1. dom_op_tables.js
// ---------------------------------------------------------------------------

pub fn install_dom_op_tables(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let mut_cmds = make_string_set(
        scope,
        &[
            "set_inner_html",
            "document_write_reset",
            "ext_sheet_put",
            "set_media_env",
            "set_viewport",
            "set_focused",
            "set_hover",
            "set_active",
            "set_css_target",
        ],
    );
    let str_a1 = make_string_set(
        scope,
        &[
            "create_document_fragment",
            "create_document",
            "document_node_id",
            "document_title",
            "set_document_title",
            "document_referrer",
            "document_url",
            "document_base_url",
            "document_encoding",
            "document_content_type",
            "document_referrer_policy",
            "history_pos",
            "history_total",
            "document_element",
            "document_doctype",
            "named_lookup",
            "named_prime",
            "ce_query",
            "ce_registry_alloc",
            "document_write",
            "document_write_reset",
            "set_css_target",
            "add_css_transition",
        ],
    );
    let num_a2 = make_string_set(scope, &["compare_order"]);
    install_hidden_val(scope, global, "_DOM_MUTATION_COMMANDS", mut_cmds.into());
    install_hidden_val(scope, global, "_domStrA1", str_a1.into());
    install_hidden_val(scope, global, "_domNumA2", num_a2.into());
}

// ---------------------------------------------------------------------------
// 2. shallow_clone.js
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_shallow_clone_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(node) = Local::<v8::Object>::try_from(args.get(0)) else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    let global = scope.get_current_context().global(scope);
    let dk = v8::String::new(scope, "document").unwrap();
    let Some(doc) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ntk = v8::String::new(scope, "nodeType").unwrap();
    let nt = node
        .get(scope, ntk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if nt == 3 || nt == 8 {
        let datak = v8::String::new(scope, "data").unwrap();
        let fallback_k =
            v8::String::new(scope, if nt == 3 { "textContent" } else { "nodeValue" }).unwrap();
        let text = match node.get(scope, datak.into()) {
            Some(v) if !v.is_null_or_undefined() => v,
            _ => node
                .get(scope, fallback_k.into())
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8::String::empty(scope).into()),
        };
        let fn_name = if nt == 3 {
            "createTextNode"
        } else {
            "createComment"
        };
        let fk = v8::String::new(scope, fn_name).unwrap();
        if let Some(f) = doc
            .get(scope, fk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(out) = f.call(scope, doc.into(), &[text]) {
                rv.set(out);
            }
        }
        return;
    }
    if nt == 11 {
        let fk = v8::String::new(scope, "createDocumentFragment").unwrap();
        if let Some(f) = doc
            .get(scope, fk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(out) = f.call(scope, doc.into(), &[]) {
                rv.set(out);
            }
        }
        return;
    }
    if nt != 1 {
        rv.set(v8::null(scope).into());
        return;
    }
    let nsk = v8::String::new(scope, "namespaceURI").unwrap();
    let ns_v = node.get(scope, nsk.into());
    let non_html_ns = ns_v.filter(|v| {
        v.boolean_value(scope) && v.to_rust_string_lossy(scope) != "http://www.w3.org/1999/xhtml"
    });
    let el_val = if let Some(ns) = non_html_ns {
        let nnk = v8::String::new(scope, "nodeName").unwrap();
        let nn = node
            .get(scope, nnk.into())
            .unwrap_or_else(|| v8::String::empty(scope).into());
        let fk = v8::String::new(scope, "createElementNS").unwrap();
        doc.get(scope, fk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|f| f.call(scope, doc.into(), &[ns, nn]))
    } else {
        let lnk = v8::String::new(scope, "localName").unwrap();
        let nnk = v8::String::new(scope, "nodeName").unwrap();
        let tag = node
            .get(scope, lnk.into())
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| {
                let raw = node
                    .get(scope, nnk.into())
                    .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                    .unwrap_or_default();
                v8::String::new(scope, &raw).unwrap().into()
            });
        let fk = v8::String::new(scope, "createElement").unwrap();
        doc.get(scope, fk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|f| f.call(scope, doc.into(), &[tag]))
    };
    let Some(el) = el_val.and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        return;
    };
    let gank = v8::String::new(scope, "getAttributeNames").unwrap();
    let gak = v8::String::new(scope, "getAttribute").unwrap();
    let sak = v8::String::new(scope, "setAttribute").unwrap();
    if let (Some(gan_f), Some(ga_f), Some(sa_f)) = (
        node.get(scope, gank.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        node.get(scope, gak.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        el.get(scope, sak.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        if let Some(names) = gan_f
            .call(scope, node.into(), &[])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for i in 0..names.length() {
                let Some(nm) = names.get_index(scope, i) else {
                    continue;
                };
                if let Some(val) = ga_f.call(scope, node.into(), &[nm]) {
                    if !val.is_null() {
                        let _ = sa_f.call(scope, el.into(), &[nm, val]);
                    }
                }
            }
        }
    }
    let sk = v8::String::new(scope, "style").unwrap();
    let ctk = v8::String::new(scope, "cssText").unwrap();
    if let (Some(src_st), Some(dst_st)) = (
        node.get(scope, sk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        el.get(scope, sk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        if let Some(ct) = src_st.get(scope, ctk.into()) {
            if ct.boolean_value(scope) {
                dst_st.set(scope, ctk.into(), ct);
            }
        }
    }
    rv.set(el.into());
}

pub fn install_shallow_clone(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_shallow_clone_node, "_shallowCloneNode", 1, None) {
        install_hidden_val(scope, global, "_shallowCloneNode", f.into());
    }
}

// ---------------------------------------------------------------------------
// 3. mirror_select.js
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_mirror_select_label(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(sel) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let qak = v8::String::new(scope, "querySelectorAll").unwrap();
    let opt_s = v8::String::new(scope, "option").unwrap();
    let opts = sel
        .get(scope, qak.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| f.call(scope, sel.into(), &[opt_s.into()]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let mut chosen: Option<Local<v8::Object>> = None;
    if let Some(list) = opts {
        let lk = v8::String::new(scope, "length").unwrap();
        let len = list
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        let selk = v8::String::new(scope, "selected").unwrap();
        for i in 0..len {
            if let Some(o) = list
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if o.get(scope, selk.into())
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false)
                {
                    chosen = Some(o);
                    break;
                }
            }
        }
        if chosen.is_none() && len > 0 {
            chosen = list
                .get_index(scope, 0)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
    }
    let label = if let Some(o) = chosen {
        let gak = v8::String::new(scope, "getAttribute").unwrap();
        let lk = v8::String::new(scope, "label").unwrap();
        let attr = o
            .get(scope, gak.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|f| f.call(scope, o.into(), &[lk.into()]));
        let raw = match attr {
            Some(v) if !v.is_null() => {
                if v.boolean_value(scope) {
                    v.to_rust_string_lossy(scope)
                } else {
                    String::new()
                }
            }
            _ => {
                let tck = v8::String::new(scope, "textContent").unwrap();
                o.get(scope, tck.into())
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            }
        };
        raw.trim().to_string()
    } else {
        String::new()
    };
    let global = scope.get_current_context().global(scope);
    bump_mutation_epoch(scope, global);
    let ok = v8::String::new(scope, "_OPS").unwrap();
    let fk = v8::String::new(scope, "op_set_live_value").unwrap();
    let nk = v8::String::new(scope, "_nid").unwrap();
    if let Some(ops) = global
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(f) = ops
            .get(scope, fk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let nid = sel
                .get(scope, nk.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            let ls = v8::String::new(scope, &label).unwrap();
            let _ = f.call(scope, ops.into(), &[nid, ls.into()]);
        }
    }
}

pub fn install_mirror_select(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_mirror_select_label, "_mirrorSelectLabel", 1, None) {
        install_hidden_val(scope, global, "_mirrorSelectLabel", f.into());
    }
}

// ---------------------------------------------------------------------------
// 4. document_membership.js
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_node_in_document(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ntk = v8::String::new(scope, "nodeType").unwrap();
    let pk = v8::String::new(scope, "parentNode").unwrap();
    let mut cur = args.get(0);
    let mut steps = 0;
    let mut found = false;
    while steps < 200 {
        steps += 1;
        let Ok(obj) = Local::<v8::Object>::try_from(cur) else {
            break;
        };
        if obj
            .get(scope, ntk.into())
            .and_then(|v| v.int32_value(scope))
            == Some(9)
        {
            found = true;
            break;
        }
        let Some(next) = obj.get(scope, pk.into()) else {
            break;
        };
        cur = next;
    }
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, found).into());
}

pub fn install_document_membership(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_node_in_document, "_nodeInDocument", 1, None) {
        install_hidden_val(scope, global, "_nodeInDocument", f.into());
    }
    let hosts = make_string_set(
        scope,
        &[
            "article",
            "aside",
            "blockquote",
            "body",
            "div",
            "footer",
            "h1",
            "h2",
            "h3",
            "h4",
            "h5",
            "h6",
            "header",
            "main",
            "nav",
            "p",
            "section",
            "span",
        ],
    );
    let k = v8::String::new(scope, "__diting_shadowHostNames").unwrap();
    global.set(scope, k.into(), hosts.into());
}

// ---------------------------------------------------------------------------
// 5. dom_parse.js
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_dom_parse(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let dk = v8::String::new(scope, "_dom").unwrap();
    let Some(df) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        rv.set(v8::null(scope).into());
        return;
    };
    let a0 = args.get(0);
    let a1 = args.get(1);
    let a2 = args.get(2);
    v8::tc_scope!(let tc, scope);
    let Some(raw) = df.call(tc, global.into(), &[a0, a1, a2]) else {
        tc.reset();
        rv.set(v8::null(tc).into());
        return;
    };
    let Some(s) = raw.to_string(tc) else {
        tc.reset();
        rv.set(v8::null(tc).into());
        return;
    };
    match v8::json::parse(tc, s) {
        Some(parsed) => rv.set(parsed),
        None => {
            tc.reset();
            rv.set(v8::null(tc).into());
        }
    }
}

pub fn install_dom_parse(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_dom_parse, "_domParse", 3, None) {
        install_hidden_val(scope, global, "_domParse", f.into());
    }
}

// ---------------------------------------------------------------------------
// 6. scan_bridge.js
// ---------------------------------------------------------------------------

// kind: 0=_scanAppend, 1=_scanInsertBefore, 2=_scanRemove, 3=_scanSubtree
unsafe extern "C" fn cb_scan_op(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "_OPS").unwrap();
    let Some(ops) = global
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let (op_name, hook_name, mutates) = match kind {
        0 => ("op_scan_append", Some("_wrapPromote"), true),
        1 => ("op_scan_insert_before", Some("_wrapPromote"), true),
        2 => ("op_scan_remove", Some("_wrapDemote"), true),
        3 => ("op_scan_subtree", None, false),
        _ => return,
    };
    let fk = v8::String::new(scope, op_name).unwrap();
    let Some(op_fn) = ops
        .get(scope, fk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let scan = match kind {
        0 | 1 => {
            let b = v8::Boolean::new(scope, args.get(2).boolean_value(scope));
            op_fn.call(scope, ops.into(), &[args.get(0), args.get(1), b.into()])
        }
        2 => {
            let b = v8::Boolean::new(scope, args.get(1).boolean_value(scope));
            op_fn.call(scope, ops.into(), &[args.get(0), b.into()])
        }
        3 => op_fn.call(scope, ops.into(), &[args.get(0)]),
        _ => None,
    };
    let Some(scan_val) = scan else {
        return;
    };
    if mutates {
        bump_mutation_epoch(scope, global);
    }
    if let Some(hk) = hook_name {
        let k = v8::String::new(scope, hk).unwrap();
        if let Some(hf) = global
            .get(scope, k.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if hf.call(scope, global.into(), &[scan_val]).is_none() {
                return;
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(scan_val);
}

pub fn install_scan_bridge(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    for (kind, name, len) in [
        (0, "_scanAppend", 3),
        (1, "_scanInsertBefore", 3),
        (2, "_scanRemove", 2),
        (3, "_scanSubtree", 1),
    ] {
        let d = v8::Integer::new(scope, kind);
        if let Some(f) = make_native_fn(scope, cb_scan_op, name, len, Some(d.into())) {
            install_hidden_val(scope, global, name, f.into());
        }
    }
}

// ---------------------------------------------------------------------------
// 7. hover_bridges.js
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_hover_active_bridge(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let is_active = args.data().int32_value(scope).unwrap_or(0) != 0;
    let cmd = if is_active { "set_active" } else { "set_hover" };
    let nk = v8::String::new(scope, "_nid").unwrap();
    let nid_of = |sc: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>| -> Option<String> {
        let o = Local::<v8::Object>::try_from(v).ok()?;
        let nid = o.get(sc, nk.into())?;
        if nid.is_undefined() {
            return None;
        }
        Some(nid.to_string(sc)?.to_rust_string_lossy(sc))
    };
    let call_pair = if let Some(nid) = nid_of(scope, args.get(1)) {
        Some((nid, "1"))
    } else {
        nid_of(scope, args.get(0)).map(|nid| (nid, "0"))
    };
    let Some((nid, flag)) = call_pair else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let rk = v8::String::new(scope, "__diting_domRaw").unwrap();
    if let Some(rf) = global
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let c = v8::String::new(scope, cmd).unwrap();
        let n = v8::String::new(scope, &nid).unwrap();
        let f = v8::String::new(scope, flag).unwrap();
        let _ = rf.call(scope, global.into(), &[c.into(), n.into(), f.into()]);
    }
}

pub fn install_hover_bridges(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    for (flag, name) in [(0, "__diting_setHoverTree"), (1, "__diting_setActiveTree")] {
        let d = v8::Integer::new(scope, flag);
        if let Some(f) = make_native_fn(scope, cb_hover_active_bridge, name, 2, Some(d.into())) {
            let k = v8::String::new(scope, name).unwrap();
            global.set(scope, k.into(), f.into());
        }
    }
}

// ---------------------------------------------------------------------------
// 8. computed_size.js (__usedSize)
// ---------------------------------------------------------------------------

fn parse_px(s: &str) -> f64 {
    let trimmed = s.trim_start();
    let mut end = 0;
    let bytes = trimmed.as_bytes();
    if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
        end += 1;
    }
    let mut saw_digit = false;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
        saw_digit = true;
    }
    if end < bytes.len() && bytes[end] == b'.' {
        end += 1;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
            saw_digit = true;
        }
    }
    if !saw_digit {
        return 0.0;
    }
    if end < bytes.len() && (bytes[end] == b'e' || bytes[end] == b'E') {
        let save = end;
        end += 1;
        if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
            end += 1;
        }
        let exp_start = end;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end == exp_start {
            end = save;
        }
    }
    match trimmed[..end].parse::<f64>() {
        Ok(n) if n.is_finite() => n,
        _ => 0.0,
    }
}

fn format_px(n: f64) -> String {
    let clamped = n.max(0.0);
    let rounded = (clamped * 1000.0).round() / 1000.0;
    if rounded == 0.0 {
        "0px".to_string()
    } else if rounded.fract() == 0.0 {
        format!("{}px", rounded as i64)
    } else {
        format!("{rounded}px")
    }
}

unsafe extern "C" fn cb_used_size(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let name = args.get(1).to_rust_string_lossy(scope);
    let horizontal = name == "width" || name == "inline-size";
    let vertical = name == "height" || name == "block-size";
    if !horizontal && !vertical {
        rv.set(v8::null(scope).into());
        return;
    }
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let ck = v8::String::new(scope, "isConnected").unwrap();
    if !el
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        rv.set(v8::null(scope).into());
        return;
    }
    let Ok(read_fn) = Local::<v8::Function>::try_from(args.get(2)) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let undef = v8::undefined(scope);
    let read_prop = |sc: &mut v8::PinScope<'_, '_>, p: &str| -> String {
        let ps = v8::String::new(sc, p).unwrap();
        read_fn
            .call(sc, undef.into(), &[ps.into()])
            .map(|v| v.to_rust_string_lossy(sc))
            .unwrap_or_default()
    };
    let display = read_prop(scope, "display");
    if display == "none" || display == "contents" {
        let sk = v8::String::new(scope, "style").unwrap();
        let gk = v8::String::new(scope, "getPropertyValue").unwrap();
        let inline_v = el
            .get(scope, sk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|st| {
                let gf = Local::<v8::Function>::try_from(st.get(scope, gk.into())?).ok()?;
                let ns = v8::String::new(scope, &name).unwrap();
                gf.call(scope, st.into(), &[ns.into()])
            })
            .filter(|v| v.boolean_value(scope));
        let out = inline_v.unwrap_or_else(|| v8::String::new(scope, "auto").unwrap().into());
        rv.set(out);
        return;
    }
    if display == "inline" {
        let tk = v8::String::new(scope, "tagName").unwrap();
        let tag = el
            .get(scope, tk.into())
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_uppercase())
            .unwrap_or_default();
        let replaced = matches!(
            tag.as_str(),
            "IMG"
                | "VIDEO"
                | "CANVAS"
                | "SVG"
                | "IFRAME"
                | "EMBED"
                | "OBJECT"
                | "INPUT"
                | "SELECT"
                | "TEXTAREA"
                | "BUTTON"
                | "METER"
                | "PROGRESS"
        );
        if !replaced {
            let auto = v8::String::new(scope, "auto").unwrap();
            rv.set(auto.into());
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let lbk = v8::String::new(scope, "_ditingLocalBox").unwrap();
    let local_box = global
        .get(scope, lbk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| f.call(scope, global.into(), &[el.into()]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let (w, h) = if let Some(lb) = local_box {
        let wk = v8::String::new(scope, "w").unwrap();
        let hk = v8::String::new(scope, "h").unwrap();
        (
            lb.get(scope, wk.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0),
            lb.get(scope, hk.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0),
        )
    } else {
        let rk = v8::String::new(scope, "getBoundingClientRect").unwrap();
        let rect = el
            .get(scope, rk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|f| f.call(scope, el.into(), &[]))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let Some(r) = rect {
            let wk = v8::String::new(scope, "width").unwrap();
            let hk = v8::String::new(scope, "height").unwrap();
            (
                r.get(scope, wk.into())
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0),
                r.get(scope, hk.into())
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0),
            )
        } else {
            (0.0, 0.0)
        }
    };
    let border = |sc: &mut v8::PinScope<'_, '_>, side: &str| -> f64 {
        let st = read_prop(sc, &format!("border-{side}-style"));
        if st == "none" || st == "hidden" {
            0.0
        } else {
            parse_px(&read_prop(sc, &format!("border-{side}-width")))
        }
    };
    let edges = if horizontal {
        parse_px(&read_prop(scope, "padding-left"))
            + parse_px(&read_prop(scope, "padding-right"))
            + border(scope, "left")
            + border(scope, "right")
    } else {
        parse_px(&read_prop(scope, "padding-top"))
            + parse_px(&read_prop(scope, "padding-bottom"))
            + border(scope, "top")
            + border(scope, "bottom")
    };
    let border_box = read_prop(scope, "box-sizing") == "border-box";
    let full = if horizontal { w } else { h };
    let formatted = format_px(if border_box { full } else { full - edges });
    let s = v8::String::new(scope, &formatted).unwrap();
    rv.set(s.into());
}

pub fn install_computed_size(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_used_size, "__usedSize", 3, None) {
        let k = v8::String::new(scope, "__usedSize").unwrap();
        global.set(scope, k.into(), f.into());
    }
}

// ---------------------------------------------------------------------------
// 9. form_state.js (_fileInputs, FileList, _makeFileList)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_filelist_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let nt = args.new_target();
    let name = Local::<v8::Object>::try_from(nt)
        .ok()
        .and_then(|o| {
            let nk = v8::String::new(scope, "name").unwrap();
            o.get(scope, nk.into())
        })
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "?".to_string());
    fail(
        scope,
        &format!("Failed to construct '{name}': Illegal constructor"),
    );
}

fn fl_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    wm_slot: i32,
    this: Local<v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if !this.is_object() {
        illegal(scope);
        return None;
    }
    let wm = read_patch_slot(scope, global, wm_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if let Some(v) = wm_get(scope, wm, this) {
        if let Ok(o) = Local::<v8::Object>::try_from(v) {
            return Some(o);
        }
    }
    illegal(scope);
    None
}

unsafe extern "C" fn cb_make_filelist(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(pair) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(proto) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(list) = obj_create_proto(scope, proto) else {
        return;
    };
    let fs = args.get(0);
    wm_set(scope, wm, list.into(), fs);
    if let Ok(fs_obj) = Local::<v8::Object>::try_from(fs) {
        let lk = v8::String::new(scope, "length").unwrap();
        let len = fs_obj
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(item) = fs_obj.get_index(scope, i) {
                list.set_index(scope, i, item);
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(list.into());
}

unsafe extern "C" fn cb_filelist_len(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(s) = fl_state(scope, global, wm_slot, args.this().into()) else {
        return;
    };
    let lk = v8::String::new(scope, "length").unwrap();
    if let Some(v) = s.get(scope, lk.into()) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

unsafe extern "C" fn cb_filelist_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(s) = fl_state(scope, global, wm_slot, args.this().into()) else {
        return;
    };
    if args.length() < 1 {
        fail(
            scope,
            "Failed to execute 'item' on 'FileList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(n) = args.get(0).number_value(scope) else {
        return;
    };
    let i = if n.is_finite() {
        (n.trunc() as i64) as u32
    } else {
        0
    };
    let lk = v8::String::new(scope, "length").unwrap();
    let len = s
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if i < len {
        if let Some(v) = s.get_index(scope, i) {
            rv.set(v);
            return;
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_filelist_iter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(s) = fl_state(scope, global, wm_slot, args.this().into()) else {
        return;
    };
    let ak = v8::String::new(scope, "Array").unwrap();
    let pk = v8::String::new(scope, "prototype").unwrap();
    let vk = v8::String::new(scope, "values").unwrap();
    if let Some(vf) = global
        .get(scope, ak.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| a.get(scope, pk.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| p.get(scope, vk.into()))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(it) = vf.call(scope, s.into(), &[]) {
            ReturnValue::from_function_callback_info(info).set(it);
        }
    }
}

pub fn install_form_state(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let fik = v8::String::new(scope, "_fileInputs").unwrap();
    let file_inputs = global
        .get(scope, fik.into())
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| {
            let o = v8::Object::new(scope);
            global.set(scope, fik.into(), o.into());
            o.into()
        });
    install_hidden_val(scope, global, "_fileInputs", file_inputs);
    let Some(fl_ctor) = make_ctor(scope, cb_filelist_ctor, "FileList", 0, None) else {
        return;
    };
    let flk = v8::String::new(scope, "FileList").unwrap();
    if global
        .get(scope, flk.into())
        .map(|v| v.is_undefined())
        .unwrap_or(true)
    {
        global.set(scope, flk.into(), fl_ctor.into());
    }
    let pk = v8::String::new(scope, "prototype").unwrap();
    let Some(proto) = fl_ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let wsmi = v8::Integer::new(scope, wm_slot);
    if let Some(len_g) = make_native_fn(scope, cb_filelist_len, "get length", 0, Some(wsmi.into()))
    {
        let lk: Local<Name> = v8::String::new(scope, "length").unwrap().into();
        define_accessor(scope, proto, lk, Some(len_g), None);
    }
    if let Some(item_f) = make_native_fn(scope, cb_filelist_item, "item", 1, Some(wsmi.into())) {
        let ik = v8::String::new(scope, "item").unwrap();
        let _ = proto.define_own_property(scope, ik.into(), item_f.into(), PropertyAttribute::NONE);
    }
    if let Some(iter_f) = make_native_fn(scope, cb_filelist_iter, "values", 0, Some(wsmi.into())) {
        let sym = v8::Symbol::get_iterator(scope);
        let _ = proto.define_own_property(
            scope,
            sym.into(),
            iter_f.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }
    let tag_sym = v8::Symbol::get_to_string_tag(scope);
    let tv = v8::String::new(scope, "FileList").unwrap();
    let _ = proto.define_own_property(
        scope,
        tag_sym.into(),
        tv.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, proto.into());
    pair.set_index(scope, 1, wm.into());
    let pslot = alloc_patch_slot(scope, global, pair.into());
    let psmi = v8::Integer::new(scope, pslot);
    if let Some(mk_f) = make_native_fn(
        scope,
        cb_make_filelist,
        "_makeFileList",
        1,
        Some(psmi.into()),
    ) {
        install_hidden_val(scope, global, "_makeFileList", mk_f.into());
    }
}

// ---------------------------------------------------------------------------
// 10. htmlinputconv.js (pure Rust calendar & input number/date codecs)
// ---------------------------------------------------------------------------

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

// Howard Hinnant civil_from_days / days_from_civil (exact UTC epoch days).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

fn utc_ms(y: i64, m: u32, d: u32, h: u32, mi: u32, s: u32, ms: u32) -> f64 {
    let days = days_from_civil(y, m, d);
    (days * 86_400_000
        + i64::from(h) * 3_600_000
        + i64::from(mi) * 60_000
        + i64::from(s) * 1_000
        + i64::from(ms)) as f64
}

fn iso_week1_monday_ms(y: i64) -> i64 {
    let jan4_days = days_from_civil(y, 1, 4);
    // 1970-01-01 was Thursday (dow=3 when Mon=0..Sun=6).
    let dow = (jan4_days + 3).rem_euclid(7);
    (jan4_days - dow) * 86_400_000
}

fn parse_u32_exact(s: &str, min_len: usize, max_len: usize) -> Option<u32> {
    if s.len() < min_len || s.len() > max_len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn parse_time_part(s: &str) -> Option<(u32, u32, u32, u32)> {
    let (hms, frac) = match s.split_once('.') {
        Some((a, b)) => {
            if b.is_empty() || b.len() > 3 || !b.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let mut pad = String::from(b);
            while pad.len() < 3 {
                pad.push('0');
            }
            (a, pad.parse::<u32>().ok()?)
        }
        None => (s, 0),
    };
    let mut parts = hms.split(':');
    let h = parse_u32_exact(parts.next()?, 2, 2)?;
    let mi = parse_u32_exact(parts.next()?, 2, 2)?;
    let sec = match parts.next() {
        Some(sp) => parse_u32_exact(sp, 2, 2)?,
        None => {
            if s.contains('.') {
                return None;
            }
            0
        }
    };
    if parts.next().is_some() || h > 23 || mi > 59 || sec > 59 {
        return None;
    }
    Some((h, mi, sec, frac))
}

fn parse_date_part(s: &str) -> Option<(i64, u32, u32)> {
    let mut parts = s.split('-');
    let ys = parts.next()?;
    let ms = parts.next()?;
    let ds = parts.next()?;
    if parts.next().is_some() || ys.len() < 4 || !ys.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let y = ys.parse::<i64>().ok()?;
    let mo = parse_u32_exact(ms, 2, 2)?;
    let d = parse_u32_exact(ds, 2, 2)?;
    if (1..=12).contains(&mo) && d >= 1 && d <= days_in_month(y, mo) {
        Some((y, mo, d))
    } else {
        None
    }
}

unsafe extern "C" fn cb_input_parse_number(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ty = args.get(0).to_rust_string_lossy(scope);
    let raw_v = args.get(1);
    let v = if raw_v.is_null_or_undefined() {
        String::new()
    } else {
        match raw_v.to_string(scope) {
            Some(s) => s.to_rust_string_lossy(scope),
            None => return,
        }
    };
    let out: f64 = match ty.as_str() {
        "number" | "range" => {
            if v.is_empty() {
                f64::NAN
            } else {
                let vs = v8::String::new(scope, &v).unwrap();
                match vs.number_value(scope) {
                    Some(n) if n.is_finite() => n,
                    _ => f64::NAN,
                }
            }
        }
        "date" => match parse_date_part(&v) {
            Some((y, mo, d)) => utc_ms(y, mo, d, 0, 0, 0, 0),
            None => f64::NAN,
        },
        "month" => {
            let mut it = v.split('-');
            match (it.next(), it.next(), it.next()) {
                (Some(ys), Some(ms), None)
                    if ys.len() >= 4 && ys.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    if let (Ok(y), Some(mo)) = (ys.parse::<i64>(), parse_u32_exact(ms, 2, 2)) {
                        if (1..=12).contains(&mo) {
                            ((y - 1970) * 12 + i64::from(mo - 1)) as f64
                        } else {
                            f64::NAN
                        }
                    } else {
                        f64::NAN
                    }
                }
                _ => f64::NAN,
            }
        }
        "week" => match v.split_once("-W") {
            Some((ys, ws)) if ys.len() >= 4 && ys.bytes().all(|b| b.is_ascii_digit()) => {
                if let (Ok(y), Some(w)) = (ys.parse::<i64>(), parse_u32_exact(ws, 2, 2)) {
                    if (1..=53).contains(&w) {
                        (iso_week1_monday_ms(y) + i64::from(w - 1) * 604_800_000) as f64
                    } else {
                        f64::NAN
                    }
                } else {
                    f64::NAN
                }
            }
            _ => f64::NAN,
        },
        "time" => match parse_time_part(&v) {
            Some((h, mi, s, ms)) => (((h * 60 + mi) * 60 + s) * 1000 + ms) as f64,
            None => f64::NAN,
        },
        "datetime-local" => match v.split_once('T') {
            Some((dp, tp)) => match (parse_date_part(dp), parse_time_part(tp)) {
                (Some((y, mo, d)), Some((h, mi, s, ms))) => utc_ms(y, mo, d, h, mi, s, ms),
                _ => f64::NAN,
            },
            None => f64::NAN,
        },
        _ => f64::NAN,
    };
    ReturnValue::from_function_callback_info(info).set(v8::Number::new(scope, out).into());
}

unsafe extern "C" fn cb_input_format_number(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let ty = args.get(0).to_rust_string_lossy(scope);
    let n_val = args.get(1);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !matches!(
        ty.as_str(),
        "date" | "month" | "week" | "time" | "datetime-local"
    ) {
        if let Some(s) = n_val.to_string(scope) {
            rv.set(s.into());
        }
        return;
    }
    let n = n_val.number_value(scope).unwrap_or(f64::NAN);
    let ms_i = n.trunc() as i64;
    let formatted = match ty.as_str() {
        "date" => {
            let days = ms_i.div_euclid(86_400_000);
            let (y, m, d) = civil_from_days(days);
            format!("{:04}-{:02}-{:02}", y.unsigned_abs(), m, d)
        }
        "month" => {
            let total = n.floor() as i64;
            let y = 1970 + total.div_euclid(12);
            let mo = total.rem_euclid(12) + 1;
            format!("{:04}-{:02}", y.unsigned_abs(), mo)
        }
        "week" => {
            let days = ms_i.div_euclid(86_400_000);
            let dow = (days + 3).rem_euclid(7);
            let thu_days = days - dow + 3;
            let (ty_y, _, _) = civil_from_days(thu_days);
            let mon_ms = (days - dow) * 86_400_000;
            let w =
                ((mon_ms - iso_week1_monday_ms(ty_y)) as f64 / 604_800_000.0).round() as i64 + 1;
            format!("{:04}-W{:02}", ty_y.unsigned_abs(), w.unsigned_abs())
        }
        "time" => {
            let mut rem = ms_i.rem_euclid(86_400_000);
            let ms = rem % 1000;
            rem /= 1000;
            let s = rem % 60;
            rem /= 60;
            let mi = rem % 60;
            let h = rem / 60;
            let mut out = format!("{h:02}:{mi:02}");
            if s != 0 || ms != 0 {
                out.push_str(&format!(":{s:02}"));
                if ms != 0 {
                    out.push_str(&format!(".{ms:03}"));
                }
            }
            out
        }
        "datetime-local" => {
            let days = ms_i.div_euclid(86_400_000);
            let (y, mo, d) = civil_from_days(days);
            let mut rem = ms_i.rem_euclid(86_400_000);
            let ms = rem % 1000;
            rem /= 1000;
            let s = rem % 60;
            rem /= 60;
            let mi = rem % 60;
            let h = rem / 60;
            let mut out = format!("{:04}-{mo:02}-{d:02}T{h:02}:{mi:02}", y.unsigned_abs());
            if s != 0 || ms != 0 {
                out.push_str(&format!(":{s:02}"));
                if ms != 0 {
                    out.push_str(&format!(".{ms:03}"));
                }
            }
            out
        }
        _ => String::new(),
    };
    let s = v8::String::new(scope, &formatted).unwrap();
    rv.set(s.into());
}

fn make_num_table<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    entries: &[(&str, f64)],
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    for &(k, v) in entries {
        let ks = v8::String::new(scope, k).unwrap();
        let nv = v8::Number::new(scope, v);
        o.set(scope, ks.into(), nv.into());
    }
    o
}

pub fn install_html_input_conv(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let num_types = make_num_table(
        scope,
        &[
            ("date", 1.0),
            ("month", 1.0),
            ("week", 1.0),
            ("time", 1.0),
            ("datetime-local", 1.0),
            ("number", 1.0),
            ("range", 1.0),
        ],
    );
    let date_types = make_num_table(
        scope,
        &[
            ("date", 1.0),
            ("month", 1.0),
            ("week", 1.0),
            ("time", 1.0),
            ("datetime-local", 1.0),
        ],
    );
    let step_scale = make_num_table(
        scope,
        &[
            ("date", 86_400_000.0),
            ("datetime-local", 1000.0),
            ("month", 1.0),
            ("number", 1.0),
            ("range", 1.0),
            ("time", 1000.0),
            ("week", 604_800_000.0),
        ],
    );
    let step_default = make_num_table(
        scope,
        &[
            ("date", 1.0),
            ("datetime-local", 60.0),
            ("month", 1.0),
            ("number", 1.0),
            ("range", 1.0),
            ("time", 60.0),
            ("week", 1.0),
        ],
    );
    install_hidden_val(scope, global, "_INPUT_NUM_TYPES", num_types.into());
    install_hidden_val(scope, global, "_INPUT_DATE_TYPES", date_types.into());
    install_hidden_val(scope, global, "_INPUT_STEP_SCALE", step_scale.into());
    install_hidden_val(scope, global, "_INPUT_STEP_DEFAULT", step_default.into());
    if let Some(pf) = make_native_fn(scope, cb_input_parse_number, "_inputParseNumber", 2, None) {
        install_hidden_val(scope, global, "_inputParseNumber", pf.into());
    }
    if let Some(ff) = make_native_fn(scope, cb_input_format_number, "_inputFormatNumber", 2, None) {
        install_hidden_val(scope, global, "_inputFormatNumber", ff.into());
    }
}
