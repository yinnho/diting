//! Flat DOM traversal, visibility/inert state, and WAI-ARIA role mapping.

use v8::Local;

use super::super::subresource_boot::{
    call_method, el_get_attr, el_has_attr, get_fn, get_obj, get_prop, get_str_opt, s_val,
};

pub(crate) fn norm_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0C') {
            if !out.is_empty() {
                in_ws = true;
            }
        } else {
            if in_ws {
                out.push(' ');
                in_ws = false;
            }
            out.push(ch);
        }
    }
    out
}

pub(super) fn is_skip_tag(tag: &str) -> bool {
    matches!(
        tag,
        "SCRIPT"
            | "STYLE"
            | "HEAD"
            | "META"
            | "LINK"
            | "TITLE"
            | "NOSCRIPT"
            | "TEMPLATE"
            | "BASE"
            | "PARAM"
            | "SOURCE"
            | "TRACK"
    )
}

pub(super) fn is_name_from_content_role(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "link"
            | "heading"
            | "checkbox"
            | "radio"
            | "switch"
            | "tab"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "option"
            | "treeitem"
            | "cell"
            | "columnheader"
            | "rowheader"
            | "gridcell"
            | "tooltip"
            | "caption"
            | "legend"
            | "summary"
            | "LabelText"
    )
}

pub(super) fn is_labelable_tag(tag: &str) -> bool {
    matches!(
        tag,
        "INPUT" | "TEXTAREA" | "SELECT" | "BUTTON" | "METER" | "OUTPUT" | "PROGRESS"
    )
}

fn is_valid_role(tok: &str) -> bool {
    matches!(
        tok,
        "alert"
            | "alertdialog"
            | "application"
            | "article"
            | "banner"
            | "blockquote"
            | "button"
            | "caption"
            | "cell"
            | "checkbox"
            | "code"
            | "columnheader"
            | "combobox"
            | "complementary"
            | "contentinfo"
            | "definition"
            | "deletion"
            | "dialog"
            | "directory"
            | "document"
            | "emphasis"
            | "feed"
            | "figure"
            | "form"
            | "generic"
            | "grid"
            | "gridcell"
            | "group"
            | "heading"
            | "img"
            | "image"
            | "insertion"
            | "link"
            | "list"
            | "listbox"
            | "listitem"
            | "log"
            | "main"
            | "marquee"
            | "math"
            | "menu"
            | "menubar"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "meter"
            | "navigation"
            | "none"
            | "note"
            | "option"
            | "paragraph"
            | "presentation"
            | "progressbar"
            | "radio"
            | "radiogroup"
            | "region"
            | "row"
            | "rowgroup"
            | "rowheader"
            | "scrollbar"
            | "search"
            | "searchbox"
            | "separator"
            | "slider"
            | "spinbutton"
            | "status"
            | "strong"
            | "subscript"
            | "superscript"
            | "switch"
            | "tab"
            | "table"
            | "tablist"
            | "tabpanel"
            | "term"
            | "textbox"
            | "time"
            | "timer"
            | "toolbar"
            | "tooltip"
            | "tree"
            | "treegrid"
            | "treeitem"
    )
}

fn get_shadow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let sr = get_obj(tc, el, "shadowRoot").or_else(|| get_obj(tc, el, "_shadowRoot"));
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    sr
}

pub(super) fn get_style<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let gcs = get_obj(tc, el, "ownerDocument")
        .and_then(|d| get_obj(tc, d, "defaultView"))
        .and_then(|v| get_fn(tc, v, "getComputedStyle"))
        .or_else(|| get_fn(tc, global, "getComputedStyle"))?;
    let res = gcs
        .call(tc, global.into(), &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    res
}

pub(super) fn node_type(scope: &mut v8::PinScope<'_, '_>, node: Local<'_, v8::Object>) -> i32 {
    get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

pub(super) fn tag_upper(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    get_str_opt(scope, el, "tagName").unwrap_or_default()
}

fn child_nodes_vec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let Some(list) = get_obj(scope, node, "childNodes") else {
        return Vec::new();
    };
    let len = get_prop(scope, list, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        if let Some(c) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            out.push(c);
        }
    }
    out
}

fn slot_assigned<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot_el: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let root = {
        v8::tc_scope!(let tc, scope);
        let r = call_method(tc, slot_el, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            r
        }
    };
    let Some(host) = root.and_then(|r| get_obj(scope, r, "host")) else {
        return Vec::new();
    };
    let want = el_get_attr(scope, slot_el, "name").unwrap_or_default();
    let mut out = Vec::new();
    for c in child_nodes_vec(scope, host) {
        let nt = node_type(scope, c);
        if nt == 1 {
            if el_get_attr(scope, c, "slot").unwrap_or_default() == want {
                out.push(c);
            }
        } else if nt == 3 && want.is_empty() {
            out.push(c);
        }
    }
    out
}

pub(super) fn flat_children<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let nt = node_type(scope, node);
    if nt == 9 {
        if let Some(r) = get_obj(scope, node, "_root") {
            return vec![r];
        }
        return child_nodes_vec(scope, node);
    }
    if nt == 11 {
        return child_nodes_vec(scope, node);
    }
    if nt != 1 {
        return Vec::new();
    }
    if tag_upper(scope, node) == "SLOT" {
        let assigned = slot_assigned(scope, node);
        if !assigned.is_empty() {
            return assigned;
        }
        return child_nodes_vec(scope, node);
    }
    if let Some(sr) = get_shadow(scope, node) {
        return child_nodes_vec(scope, sr);
    }
    child_nodes_vec(scope, node)
}

fn flat_parent<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if node_type(scope, node) == 11 {
        return get_obj(scope, node, "host");
    }
    let p = get_obj(scope, node, "parentNode")?;
    if node_type(scope, p) == 1 {
        if let Some(sr) = get_shadow(scope, p) {
            let want = if node_type(scope, node) == 1 {
                el_get_attr(scope, node, "slot").unwrap_or_default()
            } else {
                String::new()
            };
            let qv = s_val(scope, "slot");
            let slots = {
                v8::tc_scope!(let tc, scope);
                let r = call_method(tc, sr, "querySelectorAll", &[qv.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                if tc.has_caught() {
                    tc.reset();
                    None
                } else {
                    r
                }
            };
            if let Some(list) = slots {
                let len = get_prop(scope, list, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(sl) = list
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if el_get_attr(scope, sl, "name").unwrap_or_default() == want {
                            return Some(sl);
                        }
                    }
                }
            }
            return None;
        }
    }
    Some(p)
}

fn shadow_rule_display(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    let root = {
        v8::tc_scope!(let tc, scope);
        let r = call_method(tc, el, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            r
        }
    };
    let Some(root) = root else {
        return String::new();
    };
    if node_type(scope, root) != 11 {
        return String::new();
    }
    let qv = s_val(scope, "style");
    let styles = {
        v8::tc_scope!(let tc, scope);
        let r = call_method(tc, root, "querySelectorAll", &[qv.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            r
        }
    };
    let Some(styles) = styles else {
        return String::new();
    };
    let slen = get_prop(scope, styles, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut found = String::new();
    for i in 0..slen {
        let Some(st) = styles
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(rules) = get_obj(scope, st, "sheet").and_then(|sh| get_obj(scope, sh, "cssRules"))
        else {
            continue;
        };
        let rlen = get_prop(scope, rules, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for j in 0..rlen {
            let Some(rule) = rules
                .get_index(scope, j)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let Some(sel) = get_str_opt(scope, rule, "selectorText").filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(disp) = get_obj(scope, rule, "style")
                .and_then(|st| get_str_opt(scope, st, "display"))
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            v8::tc_scope!(let tc, scope);
            let sv = s_val(tc, &sel);
            let matched =
                call_method(tc, el, "matches", &[sv.into()]).is_some_and(|v| v.boolean_value(tc));
            if tc.has_caught() {
                tc.reset();
            } else if matched {
                found = disp;
            }
        }
    }
    found
}

pub(super) fn is_display_none_self(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    cs: Option<Local<'_, v8::Object>>,
) -> bool {
    if node_type(scope, el) != 1 {
        return false;
    }
    let tag = tag_upper(scope, el);
    if is_skip_tag(&tag) {
        return true;
    }
    if tag == "OPTION" || tag == "OPTGROUP" {
        return false;
    }
    if tag == "INPUT"
        && el_get_attr(scope, el, "type")
            .unwrap_or_default()
            .eq_ignore_ascii_case("hidden")
    {
        return true;
    }
    if let Some(inline_disp) = get_obj(scope, el, "style")
        .and_then(|st| get_str_opt(scope, st, "display"))
        .filter(|s| !s.is_empty())
    {
        return inline_disp == "none";
    }
    let sr_disp = shadow_rule_display(scope, el);
    if !sr_disp.is_empty() {
        return sr_disp == "none";
    }
    let comp_disp = cs.and_then(|c| get_str_opt(scope, c, "display"));
    if comp_disp.as_deref() == Some("none") {
        return true;
    }
    if el_has_attr(scope, el, "hidden")
        && !el_get_attr(scope, el, "hidden")
            .unwrap_or_default()
            .eq_ignore_ascii_case("until-found")
        && comp_disp
            .as_deref()
            .is_none_or(|d| d.is_empty() || d == "none")
    {
        return true;
    }
    false
}

pub(super) fn is_content_vis_hidden(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    cs: Option<Local<'_, v8::Object>>,
) -> bool {
    if node_type(scope, el) != 1 {
        return false;
    }
    let disp = cs
        .and_then(|c| get_str_opt(scope, c, "display"))
        .filter(|s| !s.is_empty())
        .or_else(|| get_obj(scope, el, "style").and_then(|st| get_str_opt(scope, st, "display")))
        .unwrap_or_default();
    if disp == "contents" {
        return false;
    }
    if let Some(icv) =
        get_obj(scope, el, "style").and_then(|st| get_str_opt(scope, st, "contentVisibility"))
    {
        if icv == "visible" {
            return false;
        }
        if icv == "hidden" {
            return true;
        }
    }
    if el_get_attr(scope, el, "hidden")
        .unwrap_or_default()
        .eq_ignore_ascii_case("until-found")
    {
        return true;
    }
    cs.and_then(|c| get_str_opt(scope, c, "contentVisibility"))
        .as_deref()
        == Some("hidden")
}

pub(super) fn is_inert_self(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    node_type(scope, el) == 1 && el_has_attr(scope, el, "inert")
}

pub(super) fn effective_visibility(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    cs: Option<Local<'_, v8::Object>>,
    inherited_hidden: bool,
) -> bool {
    if let Some(iv) =
        get_obj(scope, el, "style").and_then(|st| get_str_opt(scope, st, "visibility"))
    {
        if iv == "visible" {
            return false;
        }
        if iv == "hidden" || iv == "collapse" {
            return true;
        }
    }
    if let Some(cv) = cs.and_then(|c| get_str_opt(scope, c, "visibility")) {
        if cv == "hidden" || cv == "collapse" {
            return true;
        }
    }
    inherited_hidden
}

#[derive(Clone, Copy, Default)]
pub(super) struct AncestorState {
    pub(super) vis_hidden: bool,
    pub(super) aria_hidden: bool,
    pub(super) inert: bool,
    pub(super) not_rendered: bool,
}

pub(super) fn compute_ancestor_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> AncestorState {
    let mut chain: Vec<Local<'_, v8::Object>> = Vec::new();
    let seen = v8::Set::new(scope);
    let mut cur = flat_parent(scope, el);
    while let Some(p) = cur {
        if node_type(scope, p) == 9 || chain.len() >= 512 {
            break;
        }
        if seen.has(scope, p.into()).unwrap_or(false) {
            break;
        }
        let _ = seen.add(scope, p.into());
        if node_type(scope, p) == 1 {
            chain.push(p);
        }
        cur = flat_parent(scope, p);
    }
    let mut st = AncestorState::default();
    for a in chain.into_iter().rev() {
        let acs = get_style(scope, global, a);
        if is_display_none_self(scope, a, acs) || is_content_vis_hidden(scope, a, acs) {
            st.not_rendered = true;
        }
        if is_inert_self(scope, a) {
            st.inert = true;
        }
        if el_get_attr(scope, a, "aria-hidden").as_deref() == Some("true") {
            st.aria_hidden = true;
        }
        st.vis_hidden = effective_visibility(scope, a, acs, st.vis_hidden);
    }
    st
}

pub(super) fn is_block_el(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    cs: Option<Local<'_, v8::Object>>,
) -> bool {
    if let Some(disp) = cs.and_then(|c| get_str_opt(scope, c, "display")) {
        if matches!(
            disp.as_str(),
            "block"
                | "flex"
                | "grid"
                | "table"
                | "table-row"
                | "table-cell"
                | "table-caption"
                | "list-item"
                | "flow-root"
        ) {
            return true;
        }
        if matches!(
            disp.as_str(),
            "inline" | "inline-block" | "inline-flex" | "contents"
        ) {
            return false;
        }
    }
    let tag = tag_upper(scope, el);
    matches!(
        tag.as_str(),
        "DIV"
            | "P"
            | "LI"
            | "UL"
            | "OL"
            | "SECTION"
            | "ARTICLE"
            | "HEADER"
            | "FOOTER"
            | "NAV"
            | "MAIN"
            | "ASIDE"
            | "BLOCKQUOTE"
            | "PRE"
            | "TABLE"
            | "TR"
            | "TD"
            | "TH"
            | "BR"
            | "HR"
            | "H1"
            | "H2"
            | "H3"
            | "H4"
            | "H5"
            | "H6"
    )
}

fn has_section_ancestor(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let mut cur = get_obj(scope, el, "parentElement");
    let mut guard = 0;
    while let Some(p) = cur {
        guard += 1;
        if guard > 512 {
            break;
        }
        let t = tag_upper(scope, p);
        if matches!(t.as_str(), "ARTICLE" | "ASIDE" | "MAIN" | "NAV" | "SECTION") {
            return true;
        }
        cur = get_obj(scope, p, "parentElement");
    }
    false
}

/// First valid WAI-ARIA token in `role` attribute (`img` normalized to `image`).
pub(crate) fn explicit_role(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<String> {
    let attr = el_get_attr(scope, el, "role")?;
    let norm = norm_ascii(&attr).to_ascii_lowercase();
    for tok in norm.split(' ') {
        if is_valid_role(tok) {
            return Some(if tok == "img" {
                "image".to_string()
            } else {
                tok.to_string()
            });
        }
    }
    None
}

/// HTML-AAM implicit ARIA role for an element.
pub(crate) fn implicit_role(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> &'static str {
    let tag = tag_upper(scope, el);
    match tag.as_str() {
        "IFRAME" => "Iframe",
        "H1" | "H2" | "H3" | "H4" | "H5" | "H6" => "heading",
        "A" | "AREA" => {
            if el_has_attr(scope, el, "href") {
                "link"
            } else {
                "generic"
            }
        }
        "BUTTON" | "SUMMARY" => "button",
        "TEXTAREA" => "textbox",
        "INPUT" => {
            let tp = el_get_attr(scope, el, "type")
                .unwrap_or_else(|| "text".to_string())
                .to_ascii_lowercase();
            match tp.as_str() {
                "button" | "submit" | "reset" | "image" | "file" => "button",
                "checkbox" => "checkbox",
                "radio" => "radio",
                "range" => "slider",
                "search" => "searchbox",
                "number" => "spinbutton",
                "hidden" => "none",
                _ => "textbox",
            }
        }
        "SELECT" => {
            let sz = el_get_attr(scope, el, "size")
                .and_then(|s| s.trim().parse::<i32>().ok())
                .unwrap_or(0);
            if el_has_attr(scope, el, "multiple") || sz > 1 {
                "listbox"
            } else {
                "combobox"
            }
        }
        "OPTION" => "option",
        "IMG" => {
            let empty_alt = el_get_attr(scope, el, "alt").as_deref() == Some("");
            if empty_alt
                && el_get_attr(scope, el, "aria-label").is_none_or(|s| s.is_empty())
                && el_get_attr(scope, el, "aria-labelledby").is_none_or(|s| s.is_empty())
            {
                "none"
            } else {
                "image"
            }
        }
        "NAV" => "navigation",
        "MAIN" => "main",
        "HEADER" => {
            if has_section_ancestor(scope, el) {
                "generic"
            } else {
                "banner"
            }
        }
        "FOOTER" => {
            if has_section_ancestor(scope, el) {
                "generic"
            } else {
                "contentinfo"
            }
        }
        "ASIDE" => "complementary",
        "ARTICLE" => "article",
        "SEARCH" => "search",
        "SECTION" => {
            if el_get_attr(scope, el, "aria-label").is_some_and(|s| !s.is_empty())
                || el_get_attr(scope, el, "aria-labelledby").is_some_and(|s| !s.is_empty())
            {
                "region"
            } else {
                "generic"
            }
        }
        "FORM" => {
            if el_get_attr(scope, el, "aria-label").is_some_and(|s| !s.is_empty())
                || el_get_attr(scope, el, "aria-labelledby").is_some_and(|s| !s.is_empty())
            {
                "form"
            } else {
                "generic"
            }
        }
        "UL" | "OL" | "MENU" => "list",
        "LI" => "listitem",
        "DL" => "DescriptionList",
        "DT" => "term",
        "DD" => "definition",
        "TABLE" => "table",
        "THEAD" | "TBODY" | "TFOOT" => "rowgroup",
        "TR" => "row",
        "TH" => {
            if el_get_attr(scope, el, "scope")
                .unwrap_or_default()
                .eq_ignore_ascii_case("row")
            {
                "rowheader"
            } else {
                "columnheader"
            }
        }
        "TD" => "cell",
        "DIALOG" => "dialog",
        "HR" => "separator",
        "PROGRESS" => "progressbar",
        "METER" => "meter",
        "P" => "paragraph",
        "BLOCKQUOTE" => "blockquote",
        "LABEL" => "LabelText",
        "FIELDSET" => "group",
        "LEGEND" => "legend",
        "FIGURE" => "figure",
        "FIGCAPTION" => "figcaption",
        "OUTPUT" => "status",
        "MATH" => "math",
        "SVG" | "svg" => "image",
        _ => "generic",
    }
}

/// Unified effective WAI-ARIA role (`explicit_role` or `implicit_role`).
pub(crate) fn compute_role(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    explicit_role(scope, el).unwrap_or_else(|| implicit_role(scope, el).to_string())
}
