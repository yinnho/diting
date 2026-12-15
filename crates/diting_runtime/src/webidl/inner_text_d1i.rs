//! Phase D1i: `innerText` UA tag tables, cascade pocket-read, and separator walk.
//!
//! Replaces `inner_text.js`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::RawCb;

pub(crate) fn inner_text_d1i_external_refs() -> [RawCb; 3] {
    [cb_it_cascade, cb_inner_text_display, cb_inner_text_collect]
}

fn is_skip_tag(tag: &str) -> bool {
    matches!(tag, "script" | "style" | "template" | "noscript")
}

fn is_pre_tag(tag: &str) -> bool {
    matches!(tag, "pre" | "textarea" | "listing")
}

pub fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "center"
            | "dd"
            | "details"
            | "dialog"
            | "dir"
            | "div"
            | "dl"
            | "dt"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "li"
            | "listing"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "section"
            | "summary"
            | "table"
            | "tfoot"
            | "tr"
            | "ul"
    )
}

fn is_block_display(d: &str) -> bool {
    matches!(
        d,
        "block"
            | "flow-root"
            | "list-item"
            | "flex"
            | "inline-flex"
            | "grid"
            | "inline-grid"
            | "table"
            | "table-row"
            | "table-row-group"
            | "table-header-group"
            | "table-footer-group"
            | "table-caption"
    )
}

fn it_word_joiner(c: char) -> bool {
    let cp = c as u32;
    if (0x30..=0x39).contains(&cp) {
        return true;
    }
    if matches!(c, '_' | '\'' | '\u{2019}' | ':' | '\u{00B7}') {
        return true;
    }
    if (0x3040..=0x30FF).contains(&cp)
        || (0x31F0..=0x31FF).contains(&cp)
        || (0x3400..=0x4DBF).contains(&cp)
        || (0x4E00..=0x9FFF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0x20000..=0x2A6DF).contains(&cp)
    {
        return false;
    }
    c.is_alphabetic() || c.is_numeric()
}

fn it_capitalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut joins = false;
    for c in s.chars() {
        if !joins && c.is_lowercase() {
            for u in c.to_uppercase() {
                out.push(u);
            }
        } else {
            out.push(c);
        }
        joins = it_word_joiner(c);
    }
    out
}

fn it_apply_transform(s: &str, tt: &str) -> String {
    match tt {
        "uppercase" => s.to_uppercase(),
        "lowercase" => s.to_lowercase(),
        "capitalize" => it_capitalize(s),
        _ => s.to_string(),
    }
}

fn collapse_html_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if matches!(c, ' ' | '\t' | '\r' | '\n' | '\x0C') {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            in_ws = false;
            out.push(c);
        }
    }
    out
}

fn it_cascade_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let nid = get_prop(tc, el, "_nid").filter(|v| !v.is_null_or_undefined())?;
    let nid_i = nid.int32_value(tc).unwrap_or(0);
    let cmd = v8_str(tc, "inner_text_style");
    let ns = v8_str(tc, &nid_i.to_string());
    let empty = v8_str(tc, "");
    let raw = call_global(
        tc,
        global,
        "_domRaw",
        &[cmd.into(), ns.into(), empty.into()],
    )
    .and_then(|v| Local::<v8::String>::try_from(v).ok())?;
    let raw_s = raw.to_rust_string_lossy(tc);
    if raw_s.is_empty() || raw_s == "null" {
        return None;
    }
    let parsed = v8::json::parse(tc, raw).and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if tc.has_caught() {
        tc.reset();
        None
    } else {
        parsed
    }
}

fn inner_text_display_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<String> {
    if let Some(s) = get_prop(scope, el, "style")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|st| get_prop(scope, st, "display"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        return Some(s.to_rust_string_lossy(scope));
    }
    let hk = v8_str(scope, "hidden");
    if let Some(hv) = call_method(scope, el, "getAttribute", &[hk.into()]) {
        if !hv.is_null_or_undefined() {
            return Some("none".to_string());
        }
    }
    if let Some(cs) = it_cascade_impl(scope, global, el) {
        if let Some(d) = get_prop(scope, cs, "display").filter(|v| !v.is_null_or_undefined()) {
            return Some(d.to_rust_string_lossy(scope));
        }
    }
    None
}

fn it_normalize_newlines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

fn collapse_inline_spaces_only(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if matches!(c, ' ' | '\t' | '\x0C') {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            in_ws = false;
            out.push(c);
        }
    }
    out
}

fn it_strip_trailing_spaces(scope: &mut v8::PinScope<'_, '_>, out: Local<'_, v8::Array>) {
    loop {
        let len = out.length();
        if len == 0 {
            return;
        }
        let Some(last) = out
            .get_index(scope, len - 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        let last_sep = get_prop(scope, last, "sep").is_some_and(|v| v.boolean_value(scope));
        let last_pre = get_prop(scope, last, "pre").is_some_and(|v| v.boolean_value(scope));
        let last_pre_nl = get_prop(scope, last, "preNl").is_some_and(|v| v.boolean_value(scope));
        if last_sep || last_pre || last_pre_nl {
            break;
        }
        let last_s = get_prop(scope, last, "s")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let trimmed = last_s.trim_end_matches([' ', '\t']);
        let tv = v8_str(scope, trimmed);
        set_prop(scope, last, "s", tv.into());
        if trimmed.is_empty() {
            let nl = v8::Integer::new_from_unsigned(scope, len - 1);
            set_prop(scope, out.into(), "length", nl.into());
            continue;
        }
        break;
    }
}

fn it_push_br(scope: &mut v8::PinScope<'_, '_>, out: Local<'_, v8::Array>) {
    it_strip_trailing_spaces(scope, out);
    let len = out.length();
    let item = v8::Object::new(scope);
    let sv = v8_str(scope, "\n");
    let fl = v8::Boolean::new(scope, false);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, item, "s", sv.into());
    set_prop(scope, item, "pre", fl.into());
    set_prop(scope, item, "preNl", tr.into());
    set_prop(scope, item, "sep", fl.into());
    out.set_index(scope, len, item.into());
}

fn it_push_sep(scope: &mut v8::PinScope<'_, '_>, out: Local<'_, v8::Array>, sep: &str) {
    loop {
        let len = out.length();
        if len == 0 {
            return;
        }
        let Some(last) = out
            .get_index(scope, len - 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        let last_s = get_prop(scope, last, "s")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let last_sep = get_prop(scope, last, "sep")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let last_pre = get_prop(scope, last, "pre")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let last_pre_nl = get_prop(scope, last, "preNl")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        if last_sep {
            if last_s.ends_with('\n') {
                return;
            }
            if sep == "\n" {
                let nl = v8::Integer::new_from_unsigned(scope, len - 1);
                set_prop(scope, out.into(), "length", nl.into());
                continue;
            }
            break;
        }
        if !last_pre && !last_pre_nl {
            let trimmed = last_s.trim_end_matches([' ', '\t']);
            let tv = v8_str(scope, trimmed);
            set_prop(scope, last, "s", tv.into());
            if trimmed.is_empty() {
                let nl = v8::Integer::new_from_unsigned(scope, len - 1);
                set_prop(scope, out.into(), "length", nl.into());
                continue;
            }
        }
        break;
    }
    let len = out.length();
    if len == 0 {
        return;
    }
    let item = v8::Object::new(scope);
    let sv = v8_str(scope, sep);
    let fl = v8::Boolean::new(scope, false);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, item, "s", sv.into());
    set_prop(scope, item, "pre", fl.into());
    set_prop(scope, item, "preNl", fl.into());
    set_prop(scope, item, "sep", tr.into());
    out.set_index(scope, len, item.into());
}

const MAX_INNER_TEXT_DEPTH: usize = 256;

fn inner_text_collect_rec(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node_val: Local<'_, v8::Value>,
    out: Local<'_, v8::Array>,
    st: Local<'_, v8::Object>,
    depth: usize,
) {
    if depth >= MAX_INNER_TEXT_DEPTH {
        return;
    }
    let Ok(node) = Local::<v8::Object>::try_from(node_val) else {
        return;
    };
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 3 || nt == 4 {
        if get_prop(scope, st, "hidden")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            return;
        }
        let raw = get_prop(scope, node, "data")
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if raw.is_empty() {
            return;
        }
        let tt = get_prop(scope, st, "tt")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let mut s = it_apply_transform(&raw, &tt);
        let pre_spaces = get_prop(scope, st, "pre")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let pre_nl = get_prop(scope, st, "preNl")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(pre_spaces);
        if pre_spaces && pre_nl {
            let norm = it_normalize_newlines(&s);
            let has_nl = norm.contains('\n');
            let item = v8::Object::new(scope);
            let sv = v8_str(scope, &norm);
            let tr = v8::Boolean::new(scope, true);
            let nl_b = v8::Boolean::new(scope, has_nl);
            set_prop(scope, item, "s", sv.into());
            set_prop(scope, item, "pre", tr.into());
            set_prop(scope, item, "preNl", nl_b.into());
            let idx = out.length();
            out.set_index(scope, idx, item.into());
            return;
        }
        if pre_nl {
            let norm = it_normalize_newlines(&s);
            let mut parts = norm.split('\n').peekable();
            while let Some(seg) = parts.next() {
                let mut piece = collapse_inline_spaces_only(seg);
                let len = out.length();
                if len > 0 {
                    let strip_lead = out
                        .get_index(scope, len - 1)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .is_some_and(|o| {
                            let ls = get_prop(scope, o, "s")
                                .map(|v| v.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                            let lp =
                                get_prop(scope, o, "pre").is_some_and(|v| v.boolean_value(scope));
                            let lsep =
                                get_prop(scope, o, "sep").is_some_and(|v| v.boolean_value(scope));
                            ls.ends_with('\n') || (!lp && !lsep && ls.ends_with(' '))
                        });
                    if strip_lead {
                        piece = piece.trim_start_matches(' ').to_string();
                    }
                }
                if parts.peek().is_some() {
                    piece = piece.trim_end_matches(' ').to_string();
                }
                if !piece.is_empty() {
                    let item = v8::Object::new(scope);
                    let sv = v8_str(scope, &piece);
                    let fl = v8::Boolean::new(scope, false);
                    set_prop(scope, item, "s", sv.into());
                    set_prop(scope, item, "pre", fl.into());
                    set_prop(scope, item, "preNl", fl.into());
                    let idx = out.length();
                    out.set_index(scope, idx, item.into());
                }
                if parts.peek().is_some() {
                    it_push_br(scope, out);
                }
            }
            return;
        }
        s = collapse_html_spaces(&s);
        let len = out.length();
        if len > 0 {
            let strip_lead = out
                .get_index(scope, len - 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|o| {
                    let ls = get_prop(scope, o, "s")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let lp = get_prop(scope, o, "pre").is_some_and(|v| v.boolean_value(scope));
                    let lsep = get_prop(scope, o, "sep").is_some_and(|v| v.boolean_value(scope));
                    ls.ends_with('\n') || (!lp && !lsep && ls.ends_with(' '))
                });
            if strip_lead {
                s = s.trim_start_matches(' ').to_string();
            }
        }
        if !s.is_empty() {
            let item = v8::Object::new(scope);
            let sv = v8_str(scope, &s);
            let fl = v8::Boolean::new(scope, false);
            set_prop(scope, item, "s", sv.into());
            set_prop(scope, item, "pre", fl.into());
            set_prop(scope, item, "preNl", fl.into());
            out.set_index(scope, len, item.into());
        }
        return;
    }
    if nt != 1 {
        return;
    }
    let tag = get_prop(scope, node, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if is_skip_tag(&tag) {
        return;
    }
    if tag == "br" {
        if !get_prop(scope, st, "hidden").is_some_and(|v| v.boolean_value(scope)) {
            it_push_br(scope, out);
        }
        return;
    }
    let cs = it_cascade_impl(scope, global, node);
    let style_obj =
        get_prop(scope, node, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let mut display: Option<String> = style_obj
        .and_then(|s| get_prop(scope, s, "display"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    if display.is_none() {
        let hk = v8_str(scope, "hidden");
        if let Some(hv) = call_method(scope, node, "getAttribute", &[hk.into()]) {
            if !hv.is_null_or_undefined() {
                display = Some("none".to_string());
            }
        }
    }
    if display.is_none() {
        if let Some(c) = cs {
            if let Some(d) = get_prop(scope, c, "display").filter(|v| !v.is_null_or_undefined()) {
                display = Some(d.to_rust_string_lossy(scope));
            }
        }
    }
    if display.as_deref() == Some("none") {
        return;
    }
    let cell = display.as_deref() == Some("table-cell")
        || (display.is_none() && (tag == "td" || tag == "th"));
    let blockish = cell
        || match display.as_deref() {
            Some(d) => is_block_display(d),
            None => is_block_tag(&tag),
        };
    let sep = if cell { "\t" } else { "\n" };

    let cs_vis = cs
        .and_then(|c| get_prop(scope, c, "visibility"))
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope));
    let style_vis = style_obj
        .and_then(|s| get_prop(scope, s, "visibility"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    let vis_declared = cs_vis.is_some() || style_vis.is_some();
    let visibility = cs_vis
        .or(style_vis)
        .unwrap_or_else(|| "visible".to_string());

    let ws = cs
        .and_then(|c| get_prop(scope, c, "white-space"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            style_obj
                .and_then(|s| get_prop(scope, s, "whiteSpace"))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();

    let tt = cs
        .and_then(|c| get_prop(scope, c, "text-transform"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            style_obj
                .and_then(|s| get_prop(scope, s, "textTransform"))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        });

    let prev_hidden =
        get_prop(scope, st, "hidden").unwrap_or_else(|| v8::Boolean::new(scope, false).into());
    let prev_pre =
        get_prop(scope, st, "pre").unwrap_or_else(|| v8::Boolean::new(scope, false).into());
    let prev_pre_nl =
        get_prop(scope, st, "preNl").unwrap_or_else(|| v8::Boolean::new(scope, false).into());
    let prev_tt = get_prop(scope, st, "tt").unwrap_or_else(|| v8::undefined(scope).into());

    if visibility == "hidden" || visibility == "collapse" {
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, st, "hidden", tr.into());
    } else if vis_declared && visibility == "visible" {
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, st, "hidden", fl.into());
    }
    if !ws.is_empty() {
        let p_nl = matches!(
            ws.as_str(),
            "pre" | "pre-wrap" | "pre-line" | "break-spaces"
        );
        let p_sp = matches!(ws.as_str(), "pre" | "pre-wrap" | "break-spaces");
        let v_nl = v8::Boolean::new(scope, p_nl);
        let v_sp = v8::Boolean::new(scope, p_sp);
        set_prop(scope, st, "preNl", v_nl.into());
        set_prop(scope, st, "pre", v_sp.into());
    } else if is_pre_tag(&tag) {
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, st, "preNl", tr.into());
        set_prop(scope, st, "pre", tr.into());
    }
    if let Some(ref tt_s) = tt {
        if !tt_s.is_empty() {
            let tv = v8_str(scope, tt_s);
            set_prop(scope, st, "tt", tv.into());
        }
    }

    if blockish && !cell {
        it_push_sep(scope, out, sep);
    }

    let kids: Option<Local<v8::Object>> = if tag == "slot"
        && get_prop(scope, node, "assignedNodes")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .is_some()
    {
        let opts = v8::Object::new(scope);
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, opts, "flatten", tr.into());
        let assigned = call_method(scope, node, "assignedNodes", &[opts.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let has_assigned = assigned
            .and_then(|a| get_prop(scope, a, "length"))
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            > 0;
        if has_assigned {
            assigned
        } else {
            get_prop(scope, node, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        }
    } else {
        let sr = get_prop(scope, node, "_shadowRoot")
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .or_else(|| get_prop(scope, node, "shadowRoot"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let container = sr.unwrap_or(node);
        get_prop(scope, container, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };

    if let Some(klist) = kids {
        let len = get_prop(scope, klist, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(child) = klist.get_index(scope, i) {
                inner_text_collect_rec(scope, global, child, out, st, depth + 1);
            }
        }
    }

    if blockish {
        it_push_sep(scope, out, sep);
    }
    set_prop(scope, st, "hidden", prev_hidden);
    set_prop(scope, st, "pre", prev_pre);
    set_prop(scope, st, "preNl", prev_pre_nl);
    set_prop(scope, st, "tt", prev_tt);
}

unsafe extern "C" fn cb_it_cascade(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let out = Local::<v8::Object>::try_from(args.get(0))
        .ok()
        .and_then(|el| it_cascade_impl(scope, global, el))
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(out);
}

unsafe extern "C" fn cb_inner_text_display(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let out = Local::<v8::Object>::try_from(args.get(0))
        .ok()
        .and_then(|el| inner_text_display_impl(scope, global, el))
        .map(|s| v8_str(scope, &s).into())
        .unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(out);
}

unsafe extern "C" fn cb_inner_text_collect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (Ok(out), Ok(st)) = (
        Local::<v8::Array>::try_from(args.get(1)),
        Local::<v8::Object>::try_from(args.get(2)),
    ) else {
        return;
    };
    inner_text_collect_rec(scope, global, args.get(0), out, st, 0);
}

pub fn install_inner_text(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let pre_set = v8::Set::new(scope);
    for t in ["pre", "textarea", "listing"] {
        let s = v8_str(scope, t);
        let _ = pre_set.add(scope, s.into());
    }
    let f_cas = mk_fn(scope, cb_it_cascade, "_itCascade", 1, undef);
    let f_disp = mk_fn(scope, cb_inner_text_display, "_innerTextDisplay", 1, undef);
    let f_col = mk_fn(scope, cb_inner_text_collect, "_innerTextCollect", 3, undef);

    install_hidden_val(scope, global, "_IT_PRE_TAGS", pre_set.into());
    install_hidden_val(scope, global, "_innerTextCollect", f_col.into());
    install_hidden_val(scope, global, "_innerTextDisplay", f_disp.into());
    install_hidden_val(scope, global, "_itCascade", f_cas.into());
}

/// HTML §8.1.4.2 "rendered text fragment": convert a string into a
/// `DocumentFragment` of `Text` nodes separated by HTML `<br>` elements for
/// every `\r\n`, `\r`, or `\n` sequence.
pub(crate) fn build_rendered_text_fragment<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
    input: &str,
) -> Option<Local<'s, v8::Object>> {
    let frag = call_method(scope, doc, "createDocumentFragment", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if input.is_empty() {
        return Some(frag);
    }
    let html_ns = v8_str(scope, "http://www.w3.org/1999/xhtml");
    let br_tag = v8_str(scope, "br");
    let mut buf = String::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' || c == '\n' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            if !buf.is_empty() {
                let tv = v8_str(scope, &buf);
                if let Some(tn) = call_method(scope, doc, "createTextNode", &[tv.into()]) {
                    let _ = call_method(scope, frag, "appendChild", &[tn]);
                }
                buf.clear();
            }
            if let Some(br) = call_method(
                scope,
                doc,
                "createElementNS",
                &[html_ns.into(), br_tag.into()],
            ) {
                let _ = call_method(scope, frag, "appendChild", &[br]);
            }
        } else {
            buf.push(c);
        }
    }
    if !buf.is_empty() {
        let tv = v8_str(scope, &buf);
        if let Some(tn) = call_method(scope, doc, "createTextNode", &[tv.into()]) {
            let _ = call_method(scope, frag, "appendChild", &[tn]);
        }
    }
    Some(frag)
}
