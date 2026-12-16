//! Plain-text `Selection.prototype.toString()` serialization and cross-shadow
//! range projection helpers split out of `selection_d1n.rs` (Phase D1n-1).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::range_d1n::{
    node_nid, rng_ancestor_nids, rng_cmp, rng_node_length, rng_root_nid, rng_same,
};
use super::value_families::call_method;
use v8::Local;

pub(super) fn node_type(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> i32 {
    get_prop(scope, n, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

fn node_name(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> String {
    get_prop(scope, n, "nodeName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

pub(super) fn is_text_node(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> bool {
    let t = node_type(scope, n);
    t == 3 || t == 4
}

pub(super) fn sel_is_block(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> bool {
    if node_type(scope, n) != 1 {
        return false;
    }
    let t = node_name(scope, n);
    matches!(
        t.as_str(),
        "DIV"
            | "P"
            | "UL"
            | "OL"
            | "LI"
            | "DL"
            | "DT"
            | "DD"
            | "TABLE"
            | "SECTION"
            | "ARTICLE"
            | "ASIDE"
            | "HEADER"
            | "FOOTER"
            | "MAIN"
            | "NAV"
            | "BLOCKQUOTE"
            | "PRE"
            | "FIGURE"
            | "FIGCAPTION"
            | "FORM"
            | "FIELDSET"
            | "ADDRESS"
            | "DETAILS"
            | "SUMMARY"
            | "BODY"
            | "HTML"
    ) || (t.as_str() >= "H1" && t.as_str() <= "H6")
}

fn sel_block_newlines(scope: &mut v8::PinScope<'_, '_>, n: Local<'_, v8::Object>) -> usize {
    let t = node_name(scope, n);
    let margined = matches!(
        t.as_str(),
        "P" | "BLOCKQUOTE"
            | "PRE"
            | "FIGURE"
            | "FIGCAPTION"
            | "UL"
            | "OL"
            | "DL"
            | "DD"
            | "DT"
            | "FORM"
            | "FIELDSET"
    ) || (t.as_str() >= "H1" && t.as_str() <= "H6");
    if margined {
        2
    } else {
        1
    }
}

fn computed_style_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    prop: &str,
) -> String {
    let Some(cs) = call_global(scope, global, "getComputedStyle", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return String::new();
    };
    let pk = v8_str(scope, prop);
    call_method(scope, cs, "getPropertyValue", &[pk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
        .unwrap_or_default()
}

fn elem_inline_or_computed_us(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> String {
    if let Some(st) =
        get_prop(scope, el, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let pk = v8_str(scope, "user-select");
        if let Some(v) = call_method(scope, st, "getPropertyValue", &[pk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        {
            return v;
        }
    }
    computed_style_prop(scope, global, el, "user-select")
}

fn is_node_user_select_none(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    let mut cur = if node_type(scope, node) == 1 {
        Some(node)
    } else {
        get_prop(scope, node, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    for _ in 0..128 {
        let Some(el) = cur else {
            break;
        };
        if node_type(scope, el) == 1 {
            let us = elem_inline_or_computed_us(scope, global, el);
            if us == "none" {
                return true;
            }
            if matches!(us.as_str(), "text" | "all" | "contain") {
                return false;
            }
        }
        cur = get_prop(scope, el, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    false
}

fn elem_is_hidden_for_sel(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if get_prop(scope, el, "hidden").is_some_and(|v| v.boolean_value(scope)) {
        return true;
    }
    let disp = computed_style_prop(scope, global, el, "display");
    if disp == "none" {
        return true;
    }
    let tn = node_name(scope, el);
    if matches!(
        tn.as_str(),
        "SCRIPT" | "STYLE" | "TEMPLATE" | "HEAD" | "TITLE" | "META" | "LINK"
    ) && (disp.is_empty() || disp == "none")
    {
        return true;
    }
    let cv = computed_style_prop(scope, global, el, "content-visibility");
    cv == "hidden"
}

fn sel_is_block_css(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    n: Local<'_, v8::Object>,
) -> bool {
    if node_type(scope, n) != 1 {
        return false;
    }
    if sel_is_block(scope, n) {
        return true;
    }
    matches!(
        computed_style_prop(scope, global, n, "display").as_str(),
        "block"
            | "flex"
            | "grid"
            | "list-item"
            | "table"
            | "flow-root"
            | "table-row"
            | "table-caption"
    )
}

fn node_preserves_ws(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    let mut cur =
        get_prop(scope, node, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for _ in 0..64 {
        let Some(el) = cur else { break };
        if node_type(scope, el) == 1 {
            if matches!(node_name(scope, el).as_str(), "PRE" | "TEXTAREA") {
                return true;
            }
            let ws = computed_style_prop(scope, global, el, "white-space");
            if matches!(ws.as_str(), "pre" | "pre-wrap" | "break-spaces") {
                return true;
            }
            if !ws.is_empty() && ws != "inherit" {
                return false;
            }
        }
        cur = get_prop(scope, el, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    false
}

fn collapse_html_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0C') {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    out
}

struct Seg<'s> {
    node: Local<'s, v8::Object>,
    from: i32,
    to: i32,
}

fn walk_sel_segments<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'s, v8::Object>,
    start: (Local<'_, v8::Object>, u32),
    end: (Local<'_, v8::Object>, u32),
    segs: &mut Vec<Seg<'s>>,
) {
    let init_us_none = is_node_user_select_none(scope, global, node);
    walk_sel_segments_depth(scope, global, node, start, end, segs, init_us_none, 0);
}

#[allow(clippy::too_many_arguments)]
fn walk_sel_segments_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'s, v8::Object>,
    start: (Local<'_, v8::Object>, u32),
    end: (Local<'_, v8::Object>, u32),
    segs: &mut Vec<Seg<'s>>,
    mut us_none: bool,
    depth: usize,
) {
    if depth >= 256 || scope.is_execution_terminating() {
        return;
    }
    let (sc, so) = start;
    let (ec, eo) = end;
    let t = node_type(scope, node);
    if t == 1 {
        if elem_is_hidden_for_sel(scope, global, node) {
            return;
        }
        let us = elem_inline_or_computed_us(scope, global, node);
        if us == "none" {
            us_none = true;
        } else if matches!(us.as_str(), "text" | "all" | "contain") {
            us_none = false;
        }
        if node_name(scope, node) == "BR" {
            if !us_none
                && computed_style_prop(scope, global, node, "display") != "contents"
                && rng_cmp(scope, global, node, 0, sc, so) >= 0
                && rng_cmp(scope, global, node, 1, ec, eo) <= 0
            {
                segs.push(Seg {
                    node,
                    from: -1,
                    to: -1,
                });
            }
            return;
        }
    } else if t == 3 || t == 4 {
        if !us_none
            && !rng_same(scope, node.into(), sc.into())
            && !rng_same(scope, node.into(), ec.into())
            && rng_cmp(scope, global, node, 0, sc, so) >= 0
        {
            let nlen = rng_node_length(scope, node);
            if rng_cmp(scope, global, node, nlen, ec, eo) <= 0 {
                segs.push(Seg {
                    node,
                    from: 0,
                    to: -1,
                });
            }
        }
        return;
    }
    if let Some(kids) =
        get_prop(scope, node, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(100_000);
        for i in 0..len {
            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                break;
            }
            if let Some(ch) = kids
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                walk_sel_segments_depth(scope, global, ch, start, end, segs, us_none, depth + 1);
            }
        }
    }
}

fn sel_segments<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    r: Local<'_, v8::Object>,
) -> Vec<Seg<'s>> {
    let mut segs = Vec::new();
    let Some(sc) = get_prop(scope, r, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return segs;
    };
    let Some(ec) = get_prop(scope, r, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return segs;
    };
    let so = get_prop(scope, r, "_so")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let eo = get_prop(scope, r, "_eo")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let text_hidden = |s: &mut v8::PinScope<'_, '_>, tn: Local<'_, v8::Object>| -> bool {
        if is_node_user_select_none(s, global, tn) {
            return true;
        }
        let mut cur =
            get_prop(s, tn, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        for _ in 0..128 {
            let Some(el) = cur else { break };
            if node_type(s, el) == 1 && elem_is_hidden_for_sel(s, global, el) {
                return true;
            }
            cur = get_prop(s, el, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
        false
    };
    if rng_same(scope, sc.into(), ec.into()) && is_text_node(scope, sc) {
        if so < eo && !text_hidden(scope, sc) {
            segs.push(Seg {
                node: sc,
                from: so as i32,
                to: eo as i32,
            });
        }
        return segs;
    }
    if is_text_node(scope, sc) && !text_hidden(scope, sc) {
        segs.push(Seg {
            node: sc,
            from: so as i32,
            to: -1,
        });
    }
    if let Some(cac) = get_prop(scope, r, "commonAncestorContainer")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        walk_sel_segments(scope, global, cac, (sc, so), (ec, eo), &mut segs);
    }
    if !rng_same(scope, sc.into(), ec.into()) && is_text_node(scope, ec) && !text_hidden(scope, ec)
    {
        segs.push(Seg {
            node: ec,
            from: 0,
            to: eo as i32,
        });
    }
    segs
}

fn sel_exit_block<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    a: Local<'s, v8::Object>,
    stop_nid: Option<i64>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur: Option<Local<'s, v8::Object>> = Some(a);
    for _ in 0..4096 {
        let n = cur?;
        if let Some(stop) = stop_nid {
            if node_nid(scope, n) == stop {
                return None;
            }
        }
        if sel_is_block_css(scope, global, n) {
            return Some(n);
        }
        cur = get_prop(scope, n, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    None
}

fn lca_nid(
    scope: &mut v8::PinScope<'_, '_>,
    a: Local<'_, v8::Object>,
    b: Local<'_, v8::Object>,
) -> Option<i64> {
    let set = rng_ancestor_nids(scope, a);
    let mut cur: Option<Local<v8::Object>> = Some(b);
    for _ in 0..4096 {
        let n = cur?;
        let nid = node_nid(scope, n);
        if set.contains(&nid) {
            return Some(nid);
        }
        cur = get_prop(scope, n, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    None
}

pub(super) fn slice_utf16(s: &str, from: i32, to: i32) -> String {
    if from < 0 {
        return s.to_string();
    }
    let units: Vec<u16> = s.encode_utf16().collect();
    let s_idx = (from as usize).min(units.len());
    let e_idx = if to < 0 {
        units.len()
    } else {
        (to as usize).min(units.len())
    };
    if s_idx >= e_idx {
        return String::new();
    }
    String::from_utf16_lossy(&units[s_idx..e_idx])
}

pub(super) fn sel_plain_text(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    r: Local<'_, v8::Object>,
) -> String {
    let segs = sel_segments(scope, global, r);
    if segs.is_empty() {
        return String::new();
    }
    let mut s = String::new();
    let mut at_line_start = true;
    let mut prev_text_node: Option<Local<v8::Object>> = None;
    let mut had_leading_ws_before_block = false;
    for seg in &segs {
        if is_text_node(scope, seg.node) {
            let raw = get_prop(scope, seg.node, "data")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let piece = slice_utf16(&raw, seg.from, seg.to);
            let pre = node_preserves_ws(scope, global, seg.node);
            let txt = if pre { piece } else { collapse_html_ws(&piece) };
            if let Some(prev) = prev_text_node {
                let stop = lca_nid(scope, prev, seg.node);
                let ex_blk = sel_exit_block(scope, global, prev, stop);
                let en_blk = sel_exit_block(scope, global, seg.node, stop);
                if (ex_blk.is_some() || en_blk.is_some()) && (!txt.trim().is_empty() || pre) {
                    let prev_pre = node_preserves_ws(scope, global, prev);
                    while s.ends_with(' ') && !prev_pre {
                        s.pop();
                    }
                    let nl = ex_blk
                        .map(|b| sel_block_newlines(scope, b))
                        .unwrap_or(0)
                        .max(en_blk.map(|b| sel_block_newlines(scope, b)).unwrap_or(0))
                        .max(1);
                    if !s.is_empty() || had_leading_ws_before_block {
                        for _ in 0..nl {
                            s.push('\n');
                        }
                    }
                    at_line_start = true;
                }
            }
            if !pre && txt == " " {
                if s.is_empty() && seg.from == 0 && seg.to < 0 {
                    // Track leading inter-tag whitespace before a child block (e.g. script-and-style-elements.html).
                    if prev_text_node.is_none() {
                        prev_text_node = Some(seg.node);
                        had_leading_ws_before_block = true;
                    }
                    continue;
                }
                if at_line_start {
                    continue;
                }
            }
            let slice_out = if !pre && at_line_start {
                txt.trim_start_matches(' ')
            } else {
                txt.as_str()
            };
            if !slice_out.is_empty() {
                s.push_str(slice_out);
                at_line_start = false;
                prev_text_node = Some(seg.node);
                had_leading_ws_before_block = false;
            }
        } else if node_name(scope, seg.node) == "BR" {
            s.push('\n');
            at_line_start = true;
        }
    }
    // Trim trailing collapsible space at end of selection if last text wasn't preformatted.
    if let Some(last_tn) = prev_text_node {
        if !node_preserves_ws(scope, global, last_tn) {
            let trimmed = s.trim_end_matches(' ');
            if trimmed.len() != s.len() {
                // Keep trailing space only if range explicitly ended mid-text node.
                let last_seg = segs.iter().rev().find(|sg| is_text_node(scope, sg.node));
                if last_seg.is_some_and(|sg| sg.to < 0) {
                    s.truncate(trimmed.len());
                }
            }
        }
    }
    let last = segs[segs.len() - 1].node;
    let sc_opt = get_prop(scope, r, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let ec_opt = get_prop(scope, r, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let so = get_prop(scope, r, "_so")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let eo = get_prop(scope, r, "_eo")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if let (Some(sc), Some(ec)) = (sc_opt, ec_opt) {
        let collapsed = rng_same(scope, sc.into(), ec.into()) && so == eo;
        if is_text_node(scope, last) && !collapsed {
            let root_nid = rng_root_nid(scope, global, sc);
            if let Some(blk) = sel_exit_block(scope, global, last, root_nid) {
                if let Some(par) = get_prop(scope, blk, "parentNode")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let exit_off = super::range_d1n::rng_node_index(scope, global, blk) + 1;
                    let cmp = rng_cmp(scope, global, par, exit_off, ec, eo);
                    let has_vis_after = has_visible_sibling_after(scope, global, par, exit_off)
                        || (cmp < 0
                            && node_type(scope, ec) == 1
                            && has_visible_sibling_after(scope, global, ec, eo));
                    if cmp <= 0 && has_vis_after {
                        for _ in 0..sel_block_newlines(scope, blk) {
                            s.push('\n');
                        }
                    }
                }
            }
        }
    }
    s
}

fn has_visible_sibling_after(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    from_idx: u32,
) -> bool {
    let Some(kids) =
        get_prop(scope, parent, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let len = get_prop(scope, kids, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in from_idx..len {
        let Some(k) = kids
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let nt = node_type(scope, k);
        if nt == 1 && !elem_is_hidden_for_sel(scope, global, k) {
            return true;
        }
        if nt == 3 || nt == 4 {
            let raw = get_prop(scope, k, "data")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !raw.trim().is_empty() {
                return true;
            }
        }
    }
    false
}

fn rng_max_off_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    map: Local<'_, v8::Map>,
) -> Local<'s, v8::Map> {
    let ks = v8::String::new(scope, "diting::rngMaxOff").unwrap();
    let pk = v8::Private::for_api(scope, Some(ks));
    if let Some(m) = map
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        return m;
    }
    let m = v8::Map::new(scope);
    let _ = map.set_private(scope, pk, m.into());
    m
}

fn bump_nid_max_off(
    scope: &mut v8::PinScope<'_, '_>,
    map: Local<'_, v8::Map>,
    nid_i: i32,
    off: u32,
) {
    let mo = rng_max_off_map(scope, map);
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    let cur = mo
        .get(scope, key)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if off > cur {
        let nv = v8::Integer::new_from_unsigned(scope, off);
        let _ = mo.set(scope, key, nv.into());
    }
}

fn nid_max_off(scope: &mut v8::PinScope<'_, '_>, map: Local<'_, v8::Map>, nid_i: i32) -> u32 {
    let mo = rng_max_off_map(scope, map);
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    mo.get(scope, key)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
}

fn rng_wr_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k =
        v8::String::new_from_one_byte(scope, b"diting:range_wr", v8::NewStringType::Internalized)
            .unwrap();
    v8::Private::for_api(scope, Some(k))
}

fn rng_nids_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k =
        v8::String::new_from_one_byte(scope, b"diting:range_nids", v8::NewStringType::Internalized)
            .unwrap();
    v8::Private::for_api(scope, Some(k))
}

fn bucket_remove_wr(
    scope: &mut v8::PinScope<'_, '_>,
    map: Local<'_, v8::Map>,
    nid_i: i32,
    wr: Local<'_, v8::Value>,
) {
    if nid_i < 0 {
        return;
    }
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    if let Some(set) = map
        .get(scope, key)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = set.delete(scope, wr);
        if set.size() == 0 {
            let _ = map.delete(scope, key);
        }
    }
}

fn bucket_add_wr(
    scope: &mut v8::PinScope<'_, '_>,
    map: Local<'_, v8::Map>,
    nid_i: i32,
    wr: Local<'_, v8::Value>,
) {
    if nid_i < 0 {
        return;
    }
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    if let Some(set) = map
        .get(scope, key)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = set.add(scope, wr);
        return;
    }
    let set = v8::Set::new(scope);
    let _ = set.add(scope, wr);
    let _ = map.set(scope, key, set.into());
}

pub(crate) fn register_live_range_node(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    range: Local<'_, v8::Object>,
    _node_val: Local<'_, v8::Value>,
) {
    let Some(arr) = super::domcore_node_d2::sr_slot_arr(scope, global) else {
        return;
    };
    let (Some(map), Some(wr_ctor)) = (
        arr.get_index(scope, 6)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        arr.get_index(scope, 7)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return;
    };
    let sc_nid = get_prop(scope, range, "_sc")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
        .unwrap_or(-1);
    let ec_nid = get_prop(scope, range, "_ec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
        .unwrap_or(-1);
    let so = get_prop(scope, range, "_so")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let eo = get_prop(scope, range, "_eo")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    if sc_nid >= 0 {
        bump_nid_max_off(scope, map, sc_nid, so);
    }
    if ec_nid >= 0 {
        bump_nid_max_off(scope, map, ec_nid, eo);
    }
    let npk = rng_nids_priv(scope);
    let prev_pair = range
        .get_private(scope, npk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let prev_sc = prev_pair
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let prev_ec = prev_pair
        .and_then(|a| a.get_index(scope, 1))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if prev_sc == sc_nid && prev_ec == ec_nid && prev_pair.is_some() {
        return;
    }
    let wpk = rng_wr_priv(scope);
    let wr: Local<v8::Value> = match range.get_private(scope, wpk).filter(|v| v.is_object()) {
        Some(existing) => existing,
        None => {
            let rv: Local<v8::Value> = range.into();
            let Some(new_wr) = wr_ctor.new_instance(scope, &[rv]) else {
                return;
            };
            let _ = range.set_private(scope, wpk, new_wr.into());
            new_wr.into()
        }
    };
    if prev_sc >= 0 && prev_sc != sc_nid && prev_sc != ec_nid {
        bucket_remove_wr(scope, map, prev_sc, wr);
    }
    if prev_ec >= 0 && prev_ec != prev_sc && prev_ec != sc_nid && prev_ec != ec_nid {
        bucket_remove_wr(scope, map, prev_ec, wr);
    }
    if sc_nid >= 0 && sc_nid != prev_sc && sc_nid != prev_ec {
        bucket_add_wr(scope, map, sc_nid, wr);
    }
    if ec_nid >= 0 && ec_nid != sc_nid && ec_nid != prev_sc && ec_nid != prev_ec {
        bucket_add_wr(scope, map, ec_nid, wr);
    }
    let pair = match prev_pair {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 2);
            let _ = range.set_private(scope, npk, a.into());
            a
        }
    };
    pair.set_index(scope, 0, v8::Integer::new(scope, sc_nid).into());
    pair.set_index(scope, 1, v8::Integer::new(scope, ec_nid).into());
}

pub(crate) fn adjust_ranges_for_replace_data(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nid_i: i32,
    offset: u32,
    count: u32,
    ins_len: u32,
) {
    if nid_i < 0 {
        return;
    }
    let ranges = live_ranges_for_nid(scope, global, nid_i);
    if ranges.is_empty() {
        return;
    }
    let end_replaced = offset.saturating_add(count);
    for r_obj in ranges {
        let sc_match = get_prop(scope, r_obj, "_sc")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(nid_i);
        let ec_match = get_prop(scope, r_obj, "_ec")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(nid_i);
        if sc_match {
            let so = get_prop(scope, r_obj, "_so")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let next_so = if so > offset && so <= end_replaced {
                Some(offset)
            } else if so > end_replaced {
                Some((so - count).saturating_add(ins_len))
            } else {
                None
            };
            if let Some(nso) = next_so {
                let v = v8::Integer::new_from_unsigned(scope, nso);
                set_prop(scope, r_obj, "_so", v.into());
            }
        }
        if ec_match {
            let eo = get_prop(scope, r_obj, "_eo")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let next_eo = if eo > offset && eo <= end_replaced {
                Some(offset)
            } else if eo > end_replaced {
                Some((eo - count).saturating_add(ins_len))
            } else {
                None
            };
            if let Some(neo) = next_eo {
                let v = v8::Integer::new_from_unsigned(scope, neo);
                set_prop(scope, r_obj, "_eo", v.into());
            }
        }
    }
}

// ============================================================================
// Live Range tree-root check + DOM mutation updates (WHATWG DOM §4.2.3/§4.4/§4.11)
// ============================================================================

fn root_obj_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    mut n: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    for _ in 0..4096 {
        let Some(p) =
            get_prop(scope, n, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        n = p;
    }
    n
}

pub(super) fn same_tree_root(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    a: Local<'_, v8::Object>,
    b: Local<'_, v8::Object>,
) -> bool {
    if rng_same(scope, a.into(), b.into()) {
        return true;
    }
    if let (Some(ra), Some(rb)) = (
        rng_root_nid(scope, global, a),
        rng_root_nid(scope, global, b),
    ) {
        return ra == rb;
    }
    let a_loc = v8::Local::new(scope, a);
    let b_loc = v8::Local::new(scope, b);
    let ra = root_obj_of(scope, a_loc);
    let rb = root_obj_of(scope, b_loc);
    rng_same(scope, ra.into(), rb.into())
}

pub(crate) fn has_live_ranges(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    if super::domcore_node_d2::sr_slot_arr(scope, global)
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .is_some_and(|m| m.size() > 0)
    {
        return true;
    }
    if get_prop(scope, global, "__diting_focused").is_some_and(|v| v.is_object() && !v.is_null()) {
        return true;
    }
    super::events_handlers_d1g::has_active_pointer_captures(scope, global)
}

fn live_ranges_for_nid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid_i: i32,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    if nid_i < 0 {
        return out;
    }
    let Some(arr) = super::domcore_node_d2::sr_slot_arr(scope, global) else {
        return out;
    };
    let (Some(map), Some(deref_fn)) = (
        arr.get_index(scope, 6)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        arr.get_index(scope, 8)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return out;
    };
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    let Some(set) = map
        .get(scope, key)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return out;
    };
    let items = set.as_array(scope);
    let len = items.length();
    let mut stale: Vec<Local<v8::Value>> = Vec::new();
    for i in 0..len {
        let Some(wr) = items.get_index(scope, i) else {
            continue;
        };
        let Some(target) = deref_fn.call(scope, wr, &[]).filter(|v| v.is_object()) else {
            stale.push(wr);
            continue;
        };
        let Ok(r_obj) = Local::<v8::Object>::try_from(target) else {
            stale.push(wr);
            continue;
        };
        let sc_m = get_prop(scope, r_obj, "_sc")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(nid_i);
        let ec_m = get_prop(scope, r_obj, "_ec")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(nid_i);
        if !sc_m && !ec_m {
            stale.push(wr);
            continue;
        }
        out.push(r_obj);
    }
    for wr in stale {
        let _ = set.delete(scope, wr);
    }
    if set.size() == 0 {
        let _ = map.delete(scope, key);
    }
    out
}

fn collect_subtree_nids(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    out: &mut Vec<i32>,
) {
    let Some(root_nid) = super::domcore_node_d2::nid_i32(scope, node).filter(|&id| id >= 0) else {
        return;
    };
    let Some(ops) = super::domcore_node_d2::ops_obj(scope, global) else {
        out.push(root_nid);
        return;
    };
    let Some(cn_fn) = get_prop(scope, ops, "op_child_nodes")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        out.push(root_nid);
        return;
    };
    let mut stack = vec![root_nid];
    while let Some(nid) = stack.pop() {
        if out.len() >= 16_384 || scope.is_execution_terminating() {
            break;
        }
        out.push(nid);
        let nv: Local<v8::Value> = v8::Integer::new(scope, nid).into();
        if let Some(arr) = cn_fn
            .call(scope, ops.into(), &[nv])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let len = arr.length().min(16_384);
            for i in (0..len).rev() {
                if let Some(cid) = arr.get_index(scope, i).and_then(|v| v.int32_value(scope)) {
                    if cid >= 0 {
                        stack.push(cid);
                    }
                }
            }
        }
    }
}

pub(crate) fn has_live_ranges_for_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nid_i: i32,
) -> bool {
    if nid_i < 0 {
        return false;
    }
    let Some(map) = super::domcore_node_d2::sr_slot_arr(scope, global)
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return false;
    };
    if map.size() == 0 {
        return false;
    }
    let key: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
    map.has(scope, key).unwrap_or(false)
}

/// WHATWG DOM §4.2.3 remove steps 3-6: adjust live ranges before `child` at
/// `old_idx` is removed from `parent`.
pub(crate) fn adjust_ranges_for_pre_remove(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
    old_idx_opt: Option<u32>,
) {
    // Non-atomic removal (removeChild / insertBefore / appendChild / replaceChild):
    // apply HTML focus fixup on removal (silently clear focus) and release any
    // active pointer capture inside the removed subtree. Atomic `moveBefore`
    // sets `__diting_inMoveBefore` to preserve both.
    if !get_prop(scope, global, "__diting_inMoveBefore").is_some_and(|v| v.boolean_value(scope)) {
        if let Some(focused) = get_prop(scope, global, "__diting_focused")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if super::range_ops_d1n::is_shadow_including_descendant(scope, focused, child) {
                let nl: Local<v8::Value> = v8::null(scope).into();
                set_prop(scope, global, "__diting_focused", nl);
                let cmd = v8_str(scope, "set_focused");
                let ns = super::domcore_node_d2::nid_val(scope, focused)
                    .to_string(scope)
                    .unwrap_or_else(|| v8_str(scope, "0"));
                let s0 = v8_str(scope, "0");
                let _ = call_global(
                    scope,
                    global,
                    "_domRaw",
                    &[cmd.into(), ns.into(), s0.into()],
                );
            }
        }
        if super::events_handlers_d1g::has_active_pointer_captures(scope, global) {
            super::events_handlers_d1g::release_pointer_capture_subtree(scope, global, child);
        }
    }
    let old_idx_lazy = |sc: &mut v8::PinScope<'_, '_>| -> u32 {
        old_idx_opt.unwrap_or_else(|| super::range_d1n::rng_node_index(sc, global, child))
    };
    // Only check shadow-including composed selection when the active selection
    // actually touches a shadow tree (zero overhead in light-DOM mutations).
    if super::selection_d1n::sel_has_composed_or_shadow(scope, global) {
        let oi = old_idx_lazy(scope);
        super::range_ops_d1n::adjust_composed_selection_for_pre_remove(
            scope, global, parent, child, oi,
        );
    }
    let Some(map) = super::domcore_node_d2::sr_slot_arr(scope, global)
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    if map.size() == 0 {
        return;
    }
    let mut sub_nids = Vec::new();
    collect_subtree_nids(scope, global, child, &mut sub_nids);
    let mut hit_sub = Vec::new();
    for &nid in &sub_nids {
        let k: Local<v8::Value> = v8::Integer::new(scope, nid).into();
        if map.has(scope, k).unwrap_or(false) {
            hit_sub.push(nid);
        }
    }
    let p_nid = super::domcore_node_d2::nid_i32(scope, parent);
    let hit_parent = p_nid.is_some_and(|id| {
        id >= 0 && {
            let k: Local<v8::Value> = v8::Integer::new(scope, id).into();
            map.has(scope, k).unwrap_or(false)
        }
    });
    if hit_sub.is_empty() && !hit_parent {
        return;
    }
    let old_idx =
        old_idx_opt.unwrap_or_else(|| super::range_d1n::rng_node_index(scope, global, child));
    let idx_v = v8::Integer::new_from_unsigned(scope, old_idx);
    let sub_set: std::collections::HashSet<i32> = if hit_sub.is_empty() {
        std::collections::HashSet::new()
    } else {
        sub_nids.iter().copied().collect()
    };
    let mut moved_ranges: Vec<Local<v8::Object>> = Vec::new();
    for nid in hit_sub {
        for r in live_ranges_for_nid(scope, global, nid) {
            let sc_in = get_prop(scope, r, "_sc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                .is_some_and(|id| sub_set.contains(&id));
            let ec_in = get_prop(scope, r, "_ec")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                .is_some_and(|id| sub_set.contains(&id));
            if sc_in {
                set_prop(scope, r, "_sc", parent.into());
                set_prop(scope, r, "_so", idx_v.into());
            }
            if ec_in {
                set_prop(scope, r, "_ec", parent.into());
                set_prop(scope, r, "_eo", idx_v.into());
            }
            if sc_in || ec_in {
                moved_ranges.push(r);
            }
        }
        let dk: Local<v8::Value> = v8::Integer::new(scope, nid).into();
        let _ = map.delete(scope, dk);
        let mo = rng_max_off_map(scope, map);
        let _ = mo.delete(scope, dk);
    }
    if hit_parent {
        if let Some(p_nid) = p_nid {
            if nid_max_off(scope, map, p_nid) > old_idx {
                for r in live_ranges_for_nid(scope, global, p_nid) {
                    let sc_p = get_prop(scope, r, "_sc")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                        == Some(p_nid);
                    if sc_p {
                        let so = get_prop(scope, r, "_so")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        if so > old_idx {
                            let nv = v8::Integer::new_from_unsigned(scope, so - 1);
                            set_prop(scope, r, "_so", nv.into());
                        }
                    }
                    let ec_p = get_prop(scope, r, "_ec")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                        == Some(p_nid);
                    if ec_p {
                        let eo = get_prop(scope, r, "_eo")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        if eo > old_idx {
                            let nv = v8::Integer::new_from_unsigned(scope, eo - 1);
                            set_prop(scope, r, "_eo", nv.into());
                        }
                    }
                }
            }
        }
    }
    for r in moved_ranges {
        register_live_range_node(scope, global, r, parent.into());
    }
}

/// WHATWG DOM §4.2.3 insert steps 7.2-7.3: adjust live ranges on `parent` when
/// `count` children are inserted at `ins_idx`.
pub(crate) fn adjust_ranges_for_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    ins_idx: u32,
    count: u32,
) {
    if count == 0 || !has_live_ranges(scope, global) {
        return;
    }
    let Some(p_nid) = super::domcore_node_d2::nid_i32(scope, parent) else {
        return;
    };
    let Some(map) = super::domcore_node_d2::sr_slot_arr(scope, global)
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let prev_max = nid_max_off(scope, map, p_nid);
    if prev_max <= ins_idx {
        return;
    }
    let mut new_max = prev_max;
    for r in live_ranges_for_nid(scope, global, p_nid) {
        let sc_p = get_prop(scope, r, "_sc")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(p_nid);
        if sc_p {
            let so = get_prop(scope, r, "_so")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if so > ins_idx {
                let next_so = so.saturating_add(count);
                new_max = new_max.max(next_so);
                let nv = v8::Integer::new_from_unsigned(scope, next_so);
                set_prop(scope, r, "_so", nv.into());
            }
        }
        let ec_p = get_prop(scope, r, "_ec")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
            == Some(p_nid);
        if ec_p {
            let eo = get_prop(scope, r, "_eo")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if eo > ins_idx {
                let next_eo = eo.saturating_add(count);
                new_max = new_max.max(next_eo);
                let nv = v8::Integer::new_from_unsigned(scope, next_eo);
                set_prop(scope, r, "_eo", nv.into());
            }
        }
    }
    bump_nid_max_off(scope, map, p_nid, new_max);
}

/// WHATWG DOM §4.11 split steps 7-9: adjust live ranges when `node` is split at
/// `offset` into `new_node` (and inserted into `parent_opt` after `node_idx`).
pub(crate) fn adjust_ranges_for_split_text(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    offset: u32,
    new_node: Local<'_, v8::Object>,
    parent_opt: Option<(Local<'_, v8::Object>, u32)>,
) {
    if !has_live_ranges(scope, global) {
        return;
    }
    if let Some(n_nid) = super::domcore_node_d2::nid_i32(scope, node) {
        for r in live_ranges_for_nid(scope, global, n_nid) {
            let sc_m = get_prop(scope, r, "_sc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(n_nid);
            let ec_m = get_prop(scope, r, "_ec")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(n_nid);
            let mut moved = false;
            if sc_m {
                let so = get_prop(scope, r, "_so")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                if so > offset {
                    if parent_opt.is_some() {
                        set_prop(scope, r, "_sc", new_node.into());
                        let nv = v8::Integer::new_from_unsigned(scope, so - offset);
                        set_prop(scope, r, "_so", nv.into());
                        moved = true;
                    } else {
                        let nv = v8::Integer::new_from_unsigned(scope, offset);
                        set_prop(scope, r, "_so", nv.into());
                    }
                }
            }
            if ec_m {
                let eo = get_prop(scope, r, "_eo")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                if eo > offset {
                    if parent_opt.is_some() {
                        set_prop(scope, r, "_ec", new_node.into());
                        let nv = v8::Integer::new_from_unsigned(scope, eo - offset);
                        set_prop(scope, r, "_eo", nv.into());
                        moved = true;
                    } else {
                        let nv = v8::Integer::new_from_unsigned(scope, offset);
                        set_prop(scope, r, "_eo", nv.into());
                    }
                }
            }
            if moved {
                register_live_range_node(scope, global, r, new_node.into());
            }
        }
    }
    if let Some((parent, node_idx)) = parent_opt {
        let target_off = node_idx.saturating_add(1);
        if let Some(p_nid) = super::domcore_node_d2::nid_i32(scope, parent) {
            if let Some(map) = super::domcore_node_d2::sr_slot_arr(scope, global)
                .and_then(|arr| arr.get_index(scope, 6))
                .and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
                if nid_max_off(scope, map, p_nid) >= target_off {
                    let mut bumped = false;
                    for r in live_ranges_for_nid(scope, global, p_nid) {
                        let sc_p = get_prop(scope, r, "_sc")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                            == Some(p_nid);
                        if sc_p {
                            let so = get_prop(scope, r, "_so")
                                .and_then(|v| v.uint32_value(scope))
                                .unwrap_or(0);
                            if so == target_off {
                                let nv =
                                    v8::Integer::new_from_unsigned(scope, so.saturating_add(1));
                                set_prop(scope, r, "_so", nv.into());
                                bumped = true;
                            }
                        }
                        let ec_p = get_prop(scope, r, "_ec")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                            == Some(p_nid);
                        if ec_p {
                            let eo = get_prop(scope, r, "_eo")
                                .and_then(|v| v.uint32_value(scope))
                                .unwrap_or(0);
                            if eo == target_off {
                                let nv =
                                    v8::Integer::new_from_unsigned(scope, eo.saturating_add(1));
                                set_prop(scope, r, "_eo", nv.into());
                                bumped = true;
                            }
                        }
                    }
                    if bumped {
                        bump_nid_max_off(scope, map, p_nid, target_off.saturating_add(1));
                    }
                }
            }
        }
    }
}

/// WHATWG DOM §4.4 normalize step 2.4: retarget live ranges referencing `sib`
/// (or `(parent, sib_idx)`) into `(first_text, prev_len + off)` before `sib` is removed.
pub(crate) fn adjust_ranges_for_normalize_merge(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    first_text: Local<'_, v8::Object>,
    sib: Local<'_, v8::Object>,
    sib_idx: u32,
    prev_len: u32,
) {
    if !has_live_ranges(scope, global) {
        return;
    }
    if let Some(s_nid) = super::domcore_node_d2::nid_i32(scope, sib) {
        for r in live_ranges_for_nid(scope, global, s_nid) {
            let sc_m = get_prop(scope, r, "_sc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(s_nid);
            let ec_m = get_prop(scope, r, "_ec")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(s_nid);
            if sc_m {
                let so = get_prop(scope, r, "_so")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                set_prop(scope, r, "_sc", first_text.into());
                let nv = v8::Integer::new_from_unsigned(scope, so.saturating_add(prev_len));
                set_prop(scope, r, "_so", nv.into());
            }
            if ec_m {
                let eo = get_prop(scope, r, "_eo")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                set_prop(scope, r, "_ec", first_text.into());
                let nv = v8::Integer::new_from_unsigned(scope, eo.saturating_add(prev_len));
                set_prop(scope, r, "_eo", nv.into());
            }
            if sc_m || ec_m {
                register_live_range_node(scope, global, r, first_text.into());
            }
        }
    }
    if let Some(p_nid) = super::domcore_node_d2::nid_i32(scope, parent) {
        let pl_v = v8::Integer::new_from_unsigned(scope, prev_len);
        for r in live_ranges_for_nid(scope, global, p_nid) {
            let sc_p = get_prop(scope, r, "_sc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(p_nid);
            let ec_p = get_prop(scope, r, "_ec")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| super::domcore_node_d2::nid_i32(scope, o))
                == Some(p_nid);
            let mut moved = false;
            if sc_p
                && get_prop(scope, r, "_so").and_then(|v| v.uint32_value(scope)) == Some(sib_idx)
            {
                set_prop(scope, r, "_sc", first_text.into());
                set_prop(scope, r, "_so", pl_v.into());
                moved = true;
            }
            if ec_p
                && get_prop(scope, r, "_eo").and_then(|v| v.uint32_value(scope)) == Some(sib_idx)
            {
                set_prop(scope, r, "_ec", first_text.into());
                set_prop(scope, r, "_eo", pl_v.into());
                moved = true;
            }
            if moved {
                register_live_range_node(scope, global, r, first_text.into());
            }
        }
    }
}
