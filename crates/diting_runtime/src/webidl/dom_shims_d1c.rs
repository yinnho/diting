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

use super::dom_form_shims_d1c::{
    cb_filelist_ctor, cb_filelist_item, cb_filelist_iter, cb_filelist_len, cb_input_format_number,
    cb_input_parse_number, cb_make_filelist,
};
pub use super::dom_form_shims_d1c::{install_form_state, install_html_input_conv};
use super::finalize_window::{make_native_fn, RawCb};
use super::htmlelement_api::has_own;
use super::v8_util::{as_arr, as_fn, as_obj, idx_obj, istr, webidl_cb};
use super::value_families::push_hide_list;
use v8::{Local, PropertyAttribute};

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

unsafe extern "C" fn cb_unused_0(_info: *const v8::FunctionCallbackInfo) {}
unsafe extern "C" fn cb_unused_1(_info: *const v8::FunctionCallbackInfo) {}
unsafe extern "C" fn cb_unused_2(_info: *const v8::FunctionCallbackInfo) {}
unsafe extern "C" fn cb_unused_3(_info: *const v8::FunctionCallbackInfo) {}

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
    super::bootstrap_d2::bump_mutation_epoch(scope, global);
}

// ---------------------------------------------------------------------------
// 1. dom_op_tables.js
// ---------------------------------------------------------------------------

pub fn install_dom_op_tables(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let mut_cmds = make_string_set(
        scope,
        &[
            "set_inner_html",
            "set_html_unsafe",
            "set_contextual_fragment",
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
            "nav_activation",
            "history_urls",
            "document_element",
            "document_doctype",
            "named_lookup",
            "named_prime",
            "ce_query",
            "ce_registry_alloc",
            "shadow_including_elements",
            "document_write",
            "document_write_reset",
            "set_contextual_fragment",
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

webidl_cb!(fn cb_shallow_clone_node(scope, args, mut rv) {
    let Some(node) = as_obj(args.get(0)) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let global = scope.get_current_context().global(scope);
    let dk = istr(scope, b"document");
    let Some(doc) = global.get(scope, dk.into()).and_then(as_obj) else {
        return;
    };
    let ntk = istr(scope, b"nodeType");
    let nt = node
        .get(scope, ntk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
if nt == 3 || nt == 8 {
        let datak = istr(scope, b"data");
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
        if let Some(f) = doc.get(scope, fk.into()).and_then(as_fn) {
            if let Some(out) = f.call(scope, doc.into(), &[text]) {
                rv.set(out);
            }
        }
        return;
    }
    if nt == 11 {
        let fk = istr(scope, b"createDocumentFragment");
        if let Some(f) = doc.get(scope, fk.into()).and_then(as_fn) {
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
    let nsk = istr(scope, b"namespaceURI");
    let ns_v = node.get(scope, nsk.into());
    let non_html_ns = ns_v.filter(|v| {
        v.boolean_value(scope) && v.to_rust_string_lossy(scope) != "http://www.w3.org/1999/xhtml"
    });
    let el_val = if let Some(ns) = non_html_ns {
        let nnk = istr(scope, b"nodeName");
        let nn = node
            .get(scope, nnk.into())
            .unwrap_or_else(|| v8::String::empty(scope).into());
        let fk = istr(scope, b"createElementNS");
        doc.get(scope, fk.into())
            .and_then(as_fn)
            .and_then(|f| f.call(scope, doc.into(), &[ns, nn]))
    } else {
        let lnk = istr(scope, b"localName");
        let nnk = istr(scope, b"nodeName");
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
        let fk = istr(scope, b"createElement");
        doc.get(scope, fk.into())
            .and_then(as_fn)
            .and_then(|f| f.call(scope, doc.into(), &[tag]))
    };
    let Some(el) = el_val.and_then(as_obj) else {
        return;
    };
    let gank = istr(scope, b"getAttributeNames");
    let gak = istr(scope, b"getAttribute");
    let sak = istr(scope, b"setAttribute");
    if let (Some(gan_f), Some(ga_f), Some(sa_f)) = (
        node.get(scope, gank.into()).and_then(as_fn),
        node.get(scope, gak.into()).and_then(as_fn),
        el.get(scope, sak.into()).and_then(as_fn),
    ) {
        if let Some(names) = gan_f.call(scope, node.into(), &[]).and_then(as_arr) {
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
    let sk = istr(scope, b"style");
    let ctk = istr(scope, b"cssText");
    if let (Some(src_st), Some(dst_st)) = (
        node.get(scope, sk.into()).and_then(as_obj),
        el.get(scope, sk.into()).and_then(as_obj),
    ) {
        if let Some(ct) = src_st.get(scope, ctk.into()) {
            if ct.boolean_value(scope) {
                dst_st.set(scope, ctk.into(), ct);
            }
        }
    }
    rv.set(el.into());
});

pub fn install_shallow_clone(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_shallow_clone_node, "_shallowCloneNode", 1, None) {
        install_hidden_val(scope, global, "_shallowCloneNode", f.into());
    }
}

// ---------------------------------------------------------------------------
// 3. mirror_select.js
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_mirror_select_label(scope, args) {
    let Some(sel) = as_obj(args.get(0)) else {
        return;
    };
    let qak = istr(scope, b"querySelectorAll");
    let opt_s = istr(scope, b"option");
    let opts = sel
        .get(scope, qak.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, sel.into(), &[opt_s.into()]))
        .and_then(as_obj);
    let mut chosen: Option<Local<v8::Object>> = None;
    let emp_k = istr(scope, b"_selEmpty");
    let sel_empty = sel
        .get(scope, emp_k.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if let Some(list) = opts {
        let lk = istr(scope, b"length");
        let len = list
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        let selk = istr(scope, b"selected");
        for i in 0..len {
            if let Some(o) = idx_obj(scope, list, i) {
                if o.get(scope, selk.into())
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false)
                {
                    chosen = Some(o);
                    break;
                }
            }
        }
        if chosen.is_none() && !sel_empty && len > 0 {
            let disk = istr(scope, b"disabled");
            for i in 0..len {
                if let Some(o) = idx_obj(scope, list, i) {
                    if !o
                        .get(scope, disk.into())
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false)
                    {
                        chosen = Some(o);
                        break;
                    }
                }
            }
        }
    }
    let label = if let Some(o) = chosen {
        let gak = istr(scope, b"getAttribute");
        let lk = istr(scope, b"label");
        let attr = o
            .get(scope, gak.into())
            .and_then(as_fn)
            .and_then(|f| f.call(scope, o.into(), &[lk.into()]));
        // HTML5 §4.10.10: `option.label` uses the `label` content attribute
        // ONLY when present AND non-empty; an empty `label=""` falls back to
        // the element's child text.
        let non_empty_attr = attr
            .filter(|v| !v.is_null() && v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope));
        let raw = non_empty_attr.unwrap_or_else(|| {
            let tck = istr(scope, b"textContent");
            o.get(scope, tck.into())
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        });
        raw.trim().to_string()
    } else {
        String::new()
    };
    let global = scope.get_current_context().global(scope);
    bump_mutation_epoch(scope, global);
    let ok = istr(scope, b"_OPS");
    let fk = istr(scope, b"op_set_live_value");
    let nk = istr(scope, b"_nid");
    if let Some(ops) = global.get(scope, ok.into()).and_then(as_obj) {
        if let Some(f) = ops.get(scope, fk.into()).and_then(as_fn) {
            let nid = sel
                .get(scope, nk.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            let ls = v8::String::new(scope, &label).unwrap();
            let _ = f.call(scope, ops.into(), &[nid, ls.into()]);
        }
    }
});

pub fn install_mirror_select(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_mirror_select_label, "_mirrorSelectLabel", 1, None) {
        install_hidden_val(scope, global, "_mirrorSelectLabel", f.into());
    }
}

// ---------------------------------------------------------------------------
// 4. document_membership.js
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_node_in_document(scope, args, mut rv) {
    let ntk = istr(scope, b"nodeType");
    let pk = istr(scope, b"parentNode");
    let mut cur = args.get(0);
    let mut steps = 0;
    let mut found = false;
    while steps < 200 {
        steps += 1;
        let Some(obj) = as_obj(cur) else {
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
    rv.set(v8::Boolean::new(scope, found).into());
});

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
    let k = istr(scope, b"__diting_shadowHostNames");
    global.set(scope, k.into(), hosts.into());
}

// ---------------------------------------------------------------------------
// 5. dom_parse.js
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_dom_parse(scope, global, args, mut rv) {
    let dk = istr(scope, b"_dom");
    let Some(df) = global.get(scope, dk.into()).and_then(as_fn) else {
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
});

pub fn install_dom_parse(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_dom_parse, "_domParse", 3, None) {
        install_hidden_val(scope, global, "_domParse", f.into());
    }
}

// ---------------------------------------------------------------------------
// 6. scan_bridge.js
// ---------------------------------------------------------------------------

// kind: 0=_scanAppend, 1=_scanInsertBefore, 2=_scanRemove, 3=_scanSubtree
webidl_cb!(fn cb_scan_op(scope, args, mut rv) {
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let batch = match kind {
        0 | 1 => args.get(2).boolean_value(scope),
        2 => args.get(1).boolean_value(scope),
        _ => false,
    };
    let a1: Local<v8::Value> = if kind == 2 {
        v8::Integer::new(scope, -1).into()
    } else {
        args.get(1)
    };
    if let Some(scan_val) =
        super::dom_tokens_life_d1g::run_scan_op(scope, global, kind, args.get(0), a1, batch, None)
    {
        rv.set(scan_val);
    }
});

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

webidl_cb!(fn cb_hover_active_bridge(scope, args) {
    let is_active = args.data().int32_value(scope).unwrap_or(0) != 0;
    let cmd = if is_active { "set_active" } else { "set_hover" };
    let nk = istr(scope, b"_nid");
    let nid_of = |sc: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>| -> Option<String> {
        let o = as_obj(v)?;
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
    let rk = istr(scope, b"__diting_domRaw");
    if let Some(rf) = global.get(scope, rk.into()).and_then(as_fn) {
        let c = v8::String::new(scope, cmd).unwrap();
        let n = v8::String::new(scope, &nid).unwrap();
        let f = v8::String::new(scope, flag).unwrap();
        let _ = rf.call(scope, global.into(), &[c.into(), n.into(), f.into()]);
    }
});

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

webidl_cb!(fn cb_used_size(scope, args, mut rv) {
    let name = args.get(1).to_rust_string_lossy(scope);
    let horizontal = name == "width" || name == "inline-size";
    let vertical = name == "height" || name == "block-size";
    if !horizontal && !vertical {
        rv.set(v8::null(scope).into());
        return;
    }
    let Some(el) = as_obj(args.get(0)) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let ck = istr(scope, b"isConnected");
    if !el
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        rv.set(v8::null(scope).into());
        return;
    }
    let Some(read_fn) = as_fn(args.get(2)) else {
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
        let sk = istr(scope, b"style");
        let gk = istr(scope, b"getPropertyValue");
        let inline_v = el
            .get(scope, sk.into())
            .and_then(as_obj)
            .and_then(|st| {
                let gf = as_fn(st.get(scope, gk.into())?)?;
                let ns = v8::String::new(scope, &name).unwrap();
                gf.call(scope, st.into(), &[ns.into()])
            })
            .filter(|v| v.boolean_value(scope));
        let out = inline_v.unwrap_or_else(|| istr(scope, b"auto").into());
        rv.set(out);
        return;
    }
    if display == "inline" {
        let tk = istr(scope, b"tagName");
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
            let auto = istr(scope, b"auto");
            rv.set(auto.into());
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let lbk = istr(scope, b"_ditingLocalBox");
    let local_box = global
        .get(scope, lbk.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, global.into(), &[el.into()]))
        .and_then(as_obj);
    let (w, h) = if let Some(lb) = local_box {
        let wk = istr(scope, b"w");
        let hk = istr(scope, b"h");
        (
            lb.get(scope, wk.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0),
            lb.get(scope, hk.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0),
        )
    } else {
        let rk = istr(scope, b"getBoundingClientRect");
        let rect = el
            .get(scope, rk.into())
            .and_then(as_fn)
            .and_then(|f| f.call(scope, el.into(), &[]))
            .and_then(as_obj);
        if let Some(r) = rect {
            let wk = istr(scope, b"width");
            let hk = istr(scope, b"height");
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
});

pub fn install_computed_size(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_used_size, "__usedSize", 3, None) {
        let k = istr(scope, b"__usedSize");
        global.set(scope, k.into(), f.into());
    }
}
