//! Pure-Rust fast `scrollIntoView` walk, zero-scroll early exit, and logical
//! scroll alignment helpers (split out of `domcore_elem_scroll.rs` to keep the
//! parent module well under the 1,500-line cap).

use v8::Local;

use super::super::domcore_elem_box::{
    is_native_scroll_container, is_viewport_root, query_client_offset_geom,
    resolve_iframe_vp_cached,
};
use super::super::domcore_node::nid_i32;
use super::super::intersection_geom::{cs_str, flat_tree_parent, implicit_root_viewport};
use super::{
    cross_frame, has_no_layout_box, is_smooth_active, negative_axes_from_wm,
    perform_scroll_to_coords_ex, promises, rect_quad, scroll_max, writing_mode_and_rtl,
};
use crate::webidl::cssom::font_presence::is_iframe_doc_fast;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

/// CSSOM View §6.2 "Determine the scroll-into-view position" for one physical axis
/// (including oversized-element `nearest` alignment).
pub(super) fn align_delta(
    e_start: f64,
    e_size: f64,
    c_start: f64,
    c_size: f64,
    align: &str,
) -> f64 {
    let e_end = e_start + e_size;
    let c_end = c_start + c_size;
    match align {
        "center" => e_start + e_size / 2.0 - (c_start + c_size / 2.0),
        "end" => e_end - c_end,
        "nearest" => {
            if (e_start <= c_start && e_end >= c_end) || (e_start >= c_start && e_end <= c_end) {
                0.0
            } else if (e_start < c_start && e_end < c_end && e_size > c_size)
                || (e_start > c_start && e_end > c_end && e_size <= c_size)
            {
                e_end - c_end
            } else {
                e_start - c_start
            }
        }
        _ => e_start - c_start,
    }
}

fn flip_align(a: &str) -> &str {
    match a {
        "start" => "end",
        "end" => "start",
        other => other,
    }
}

fn map_logical_to_physical<'a>(
    wm: &str,
    is_rtl: bool,
    block: &'a str,
    inline: &'a str,
) -> (&'a str, &'a str) {
    match wm {
        "vertical-rl" | "sideways-rl" => (
            flip_align(block),
            if is_rtl { flip_align(inline) } else { inline },
        ),
        "vertical-lr" => (block, if is_rtl { flip_align(inline) } else { inline }),
        "sideways-lr" => (block, if is_rtl { inline } else { flip_align(inline) }),
        _ => (if is_rtl { flip_align(inline) } else { inline }, block),
    }
}

fn scroll_padding_len(raw: &str, basis: f64) -> f64 {
    let t = raw.trim();
    if t.is_empty() || t == "auto" {
        return 0.0;
    }
    if let Some(p) = t.strip_suffix('%') {
        return p
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(|n| (basis * n / 100.0).max(0.0))
            .unwrap_or(0.0);
    }
    super::super::intersection_geom::css_parse_px(t).max(0.0)
}

fn expand_4_sides(raw: &str) -> Option<[String; 4]> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    match parts.as_slice() {
        [a] => Some([
            (*a).to_string(),
            (*a).to_string(),
            (*a).to_string(),
            (*a).to_string(),
        ]),
        [tb, lr] => Some([
            (*tb).to_string(),
            (*lr).to_string(),
            (*tb).to_string(),
            (*lr).to_string(),
        ]),
        [t, lr, b] => Some([
            (*t).to_string(),
            (*lr).to_string(),
            (*b).to_string(),
            (*lr).to_string(),
        ]),
        [t, r, b, l] => Some([
            (*t).to_string(),
            (*r).to_string(),
            (*b).to_string(),
            (*l).to_string(),
        ]),
        _ => None,
    }
}

/// Reads `scroll-margin-*` / `scroll-padding-*` from `getComputedStyle`, falling
/// back to matching `document.styleSheets` rules when the cascade hasn't populated
/// scroll-snap box properties from stylesheet rules yet.
fn resolve_scroll_box_sides(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    base: &str,
    camel_sides: [&str; 4],
    kebab_sides: [&str; 4],
) -> [String; 4] {
    let mut vals: [String; 4] = Default::default();
    let mut any_non_default = false;
    if let Some(cs) = call_global(scope, global, "getComputedStyle", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for i in 0..4 {
            let v = cs_str(scope, cs, camel_sides[i]);
            if !v.is_empty() && v != "0px" && v != "auto" {
                any_non_default = true;
            }
            vals[i] = v;
        }
    }
    if any_non_default {
        return vals;
    }
    let base_k = v8_str(scope, base);
    let side_ks = [
        v8_str(scope, kebab_sides[0]),
        v8_str(scope, kebab_sides[1]),
        v8_str(scope, kebab_sides[2]),
        v8_str(scope, kebab_sides[3]),
    ];
    let probe_decl = |sc: &mut v8::PinScope<'_, '_>,
                      decl: Local<'_, v8::Object>|
     -> Option<(String, [String; 4])> {
        let gpv = |sc: &mut v8::PinScope<'_, '_>, k: Local<'_, v8::String>| -> String {
            call_method(sc, decl, "getPropertyValue", &[k.into()])
                .map(|v| v.to_rust_string_lossy(sc).trim().to_string())
                .unwrap_or_default()
        };
        let sh = gpv(sc, base_k);
        let mut sides: [String; 4] = Default::default();
        let mut any = !sh.is_empty();
        for i in 0..4 {
            let v = gpv(sc, side_ks[i]);
            if !v.is_empty() {
                any = true;
                sides[i] = v;
            }
        }
        any.then_some((sh, sides))
    };
    let probe_rule_decl = |sc: &mut v8::PinScope<'_, '_>,
                           decl: Local<'_, v8::Object>|
     -> Option<(String, [String; 4])> {
        if let Some(res) = crate::webidl::cssom::css_decl::with_decl_state(sc, decl, |ds| {
            let mut sh = String::new();
            let mut sides: [String; 4] = Default::default();
            let mut any = false;
            for (k, v, _) in &ds.entries {
                if k == base {
                    let t = v.trim();
                    if !t.is_empty() {
                        sh = t.to_string();
                        any = true;
                    }
                } else {
                    for (side_out, &kebab) in sides.iter_mut().zip(&kebab_sides) {
                        if k == kebab {
                            let t = v.trim();
                            if !t.is_empty() {
                                *side_out = t.to_string();
                                any = true;
                            }
                        }
                    }
                }
            }
            any.then_some((sh, sides))
        }) {
            return res;
        }
        probe_decl(sc, decl)
    };
    let apply_decl = |sh: &str, sides: &[String; 4], out: &mut [String; 4]| {
        if !sh.is_empty()
            && let Some(s4) = expand_4_sides(sh)
        {
            *out = s4;
        }
        for i in 0..4 {
            if !sides[i].is_empty() {
                out[i] = sides[i].clone();
            }
        }
    };
    let doc_obj = get_prop(scope, el, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, global, "document"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(sheets) = doc_obj
        .and_then(|d| get_prop(scope, d, "styleSheets"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let slen = get_prop(scope, sheets, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(64);
        for si in 0..slen {
            let Some(rules) = sheets
                .get_index(scope, si)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|sh| get_prop(scope, sh, "cssRules"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let rlen = get_prop(scope, rules, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0)
                .min(256);
            for ri in 0..rlen {
                let Some(rule) = rules
                    .get_index(scope, ri)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                // Check rule.style in pure Rust BEFORE calling `el.matches(sel)`
                // so unrelated rules never invoke JS property lookups or selector matching.
                let Some(st) = get_prop(scope, rule, "style")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let Some((sh, sides)) = probe_rule_decl(scope, st) else {
                    continue;
                };
                let Some(sel) = get_prop(scope, rule, "selectorText").filter(|v| v.is_string())
                else {
                    continue;
                };
                let matched = {
                    v8::tc_scope!(let tc, scope);
                    call_method(tc, el, "matches", &[sel]).is_some_and(|v| v.boolean_value(tc))
                };
                if matched {
                    apply_decl(&sh, &sides, &mut vals);
                }
            }
        }
    }
    if let Some(st) =
        get_prop(scope, el, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && let Some((sh, sides)) = probe_decl(scope, st)
    {
        apply_decl(&sh, &sides, &mut vals);
    }
    vals
}

fn scroll_margin_sides(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> (f64, f64, f64, f64) {
    let s = resolve_scroll_box_sides(
        scope,
        global,
        el,
        "scroll-margin",
        [
            "scrollMarginTop",
            "scrollMarginRight",
            "scrollMarginBottom",
            "scrollMarginLeft",
        ],
        [
            "scroll-margin-top",
            "scroll-margin-right",
            "scroll-margin-bottom",
            "scroll-margin-left",
        ],
    );
    (
        super::super::intersection_geom::css_parse_px(&s[0]),
        super::super::intersection_geom::css_parse_px(&s[1]),
        super::super::intersection_geom::css_parse_px(&s[2]),
        super::super::intersection_geom::css_parse_px(&s[3]),
    )
}

fn scroll_padding_sides(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cw: f64,
    ch: f64,
) -> (f64, f64, f64, f64) {
    let s = resolve_scroll_box_sides(
        scope,
        global,
        el,
        "scroll-padding",
        [
            "scrollPaddingTop",
            "scrollPaddingRight",
            "scrollPaddingBottom",
            "scrollPaddingLeft",
        ],
        [
            "scroll-padding-top",
            "scroll-padding-right",
            "scroll-padding-bottom",
            "scroll-padding-left",
        ],
    );
    (
        scroll_padding_len(&s[0], ch),
        scroll_padding_len(&s[1], cw),
        scroll_padding_len(&s[2], ch),
        scroll_padding_len(&s[3], cw),
    )
}

pub(super) struct ScrollAlignCfg<'a> {
    pub(super) is_root: bool,
    pub(super) scrollport: (f64, f64, f64, f64),
    pub(super) sm: (f64, f64, f64, f64),
    pub(super) pending_shift: (f64, f64),
    pub(super) block: &'a str,
    pub(super) inline: &'a str,
    pub(super) behavior: &'a str,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scroll_container_to_rect_opts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    scroller: Local<'s, v8::Object>,
    target_rect: (f64, f64, f64, f64),
    cfg: &ScrollAlignCfg<'_>,
    group_entry: Option<Local<'s, v8::Value>>,
    skip_scroll_padding: bool,
    assume_default_ltr_htb: bool,
) -> ((f64, f64), bool) {
    let ScrollAlignCfg {
        is_root,
        scrollport,
        sm,
        pending_shift,
        block,
        inline,
        behavior,
    } = *cfg;
    let (et_raw, el_raw, ew_raw, eh_raw) = target_rect;
    let et = et_raw - pending_shift.1 - sm.0;
    let el_l = el_raw - pending_shift.0 - sm.3;
    let ew = (ew_raw + sm.3 + sm.1).max(0.0);
    let eh = (eh_raw + sm.0 + sm.2).max(0.0);

    let (mut ct, mut cl, mut cw, mut ch) = scrollport;
    if !skip_scroll_padding {
        let (spt, spr, spb, spl) = scroll_padding_sides(scope, global, scroller, cw, ch);
        ct += spt;
        cl += spl;
        cw = (cw - spl - spr).max(0.0);
        ch = (ch - spt - spb).max(0.0);
    }

    let (horiz_align, vert_align, neg_x, neg_y) = if assume_default_ltr_htb {
        (inline, block, false, false)
    } else {
        let (wm, is_rtl) = writing_mode_and_rtl(scope, global, scroller);
        let (ha, va) = map_logical_to_physical(&wm, is_rtl, block, inline);
        let (nx, ny) = negative_axes_from_wm(&wm, is_rtl);
        (ha, va, nx, ny)
    };

    let cur_st = get_prop(scope, scroller, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let next_st = if neg_y {
        let max_y = scroll_max(scope, global, scroller, is_root, false).unwrap_or(0.0);
        let cur_phys = max_y + cur_st;
        let t0 = et - ct;
        let dt = align_delta(t0, eh, cur_phys, ch, vert_align);
        (dt != 0.0).then(|| (cur_st + dt).clamp(-max_y, 0.0))
    } else {
        let dt = align_delta(et, eh, ct, ch, vert_align);
        (dt != 0.0).then_some(cur_st + dt)
    };

    let cur_sl = get_prop(scope, scroller, "scrollLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let next_sl = if neg_x {
        let max_x = scroll_max(scope, global, scroller, is_root, true).unwrap_or(0.0);
        let cur_phys = max_x + cur_sl;
        let t0 = el_l - cl;
        let dl = align_delta(t0, ew, cur_phys, cw, horiz_align);
        (dl != 0.0).then(|| (cur_sl + dl).clamp(-max_x, 0.0))
    } else {
        let dl = align_delta(el_l, ew, cl, cw, horiz_align);
        (dl != 0.0).then_some(cur_sl + dl)
    };

    if next_sl.is_some() || next_st.is_some() {
        let (_, delta, started_smooth) = perform_scroll_to_coords_ex(
            scope,
            global,
            scroller,
            next_sl,
            next_st,
            behavior,
            group_entry,
        );
        return (delta, started_smooth);
    }
    ((0.0, 0.0), false)
}

pub(super) fn scroll_container_to_rect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    scroller: Local<'s, v8::Object>,
    target_rect: (f64, f64, f64, f64),
    cfg: &ScrollAlignCfg<'_>,
    group_entry: Option<Local<'s, v8::Value>>,
) -> ((f64, f64), bool) {
    scroll_container_to_rect_opts(
        scope,
        global,
        scroller,
        target_rect,
        cfg,
        group_entry,
        false,
        false,
    )
}

fn scroll_container_to_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    scroller: Local<'s, v8::Object>,
    target: Local<'_, v8::Object>,
    cfg: &ScrollAlignCfg<'_>,
    group_entry: Option<Local<'s, v8::Value>>,
) -> ((f64, f64), bool) {
    let Some(r) = rect_quad(scope, target) else {
        return ((0.0, 0.0), false);
    };
    scroll_container_to_rect(scope, global, scroller, r, cfg, group_entry)
}

/// Pure-Rust check that neither the document's `documentElement` nor its
/// direct `<body>` child (quirks-mode `scrollingElement`) has an active smooth
/// scroll — skipping JS `ownerDocument` / `scrollingElement` / `compatMode`
/// `LookupIterator` chains on the hot zero-scroll `focus()` path.
/// Returns `None` if no `documentElement` exists or `DomTree` is unavailable.
fn root_has_no_active_smooth_fast(
    scope: &mut v8::PinScope<'_, '_>,
    doc_root_nid: Option<i32>,
) -> Option<bool> {
    let (de_nid, body_nid) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let view = h.0.read_view();
        let anchor = match doc_root_nid {
            Some(r) => diting_dom::NodeId::new(r as u32),
            None => view.document(),
        };
        let cap = view.node_slot_count().saturating_add(16);
        let anchor_node = view.get(anchor)?;
        let de_id = if anchor_node.is_element() {
            anchor
        } else {
            let mut cur = anchor_node.first_child;
            let mut found = None;
            for _ in 0..cap {
                let cid = cur?;
                let n = view.get(cid)?;
                if n.is_element() {
                    found = Some(cid);
                    break;
                }
                cur = n.next_sibling;
            }
            found?
        };
        let mut body = None;
        let mut bcur = view.get(de_id).and_then(|n| n.first_child);
        for _ in 0..cap {
            let Some(cid) = bcur else { break };
            let Some(n) = view.get(cid) else { break };
            if n.as_element().is_some_and(|e| {
                e.local.as_str() == "body" && &*e.ns == "http://www.w3.org/1999/xhtml"
            }) {
                body = Some(cid.raw() as i32);
                break;
            }
            bcur = n.next_sibling;
        }
        Some((de_id.raw() as i32, body))
    })
    .flatten()?;
    if crate::dom_wrapper::wrapper_get_fast(scope, de_nid)
        .is_some_and(|w| is_smooth_active(scope, w))
    {
        return Some(false);
    }
    if let Some(bn) = body_nid
        && crate::dom_wrapper::wrapper_get_fast(scope, bn)
            .is_some_and(|w| is_smooth_active(scope, w))
    {
        return Some(false);
    }
    Some(true)
}

#[inline]
fn fast_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(od) = crate::webidl::core::v8_util::owner_doc_get(scope, el.into())
        .and_then(crate::webidl::core::v8_util::as_obj)
    {
        return Some(od);
    }
    let fstate = super::super::domcore_node::foreign_doc_state(scope, global);
    if fstate == Some(super::super::domcore_node::FOREIGN_DOC_NONE) {
        if let Some(md) = crate::dom_wrapper::cached_main_doc_fast(scope).or_else(|| {
            super::super::dom_wrap_sel::cached_main_document(scope, global)
                .and_then(crate::webidl::core::v8_util::as_obj)
        }) {
            return Some(md);
        }
    } else if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .filter(|&(n, _)| n >= 0)
        .map(|(n, _)| n)
        .or_else(|| nid_i32(scope, el))
    {
        match crate::dom_wrapper::iframe_fast_resolve_owner_doc(scope, nid, fstate) {
            crate::dom_wrapper::FastOwnerDocResult::ForeignDoc(doc) => return Some(doc),
            crate::dom_wrapper::FastOwnerDocResult::MainDoc => {
                if let Some(md) = crate::dom_wrapper::cached_main_doc_fast(scope).or_else(|| {
                    super::super::dom_wrap_sel::cached_main_document(scope, global)
                        .and_then(crate::webidl::core::v8_util::as_obj)
                }) {
                    return Some(md);
                }
            }
            _ => {}
        }
    }
    get_prop(scope, el, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, global, "document"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn resolve_doc_scroll_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> (Option<Local<'s, v8::Object>>, Option<Local<'s, v8::Object>>) {
    let owner_doc = fast_owner_doc(scope, global, el);
    let root = owner_doc
        .and_then(|d| {
            get_prop(scope, d, "scrollingElement")
                .filter(|v| v.is_object() && !v.is_null())
                .or_else(|| get_prop(scope, d, "documentElement"))
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    (owner_doc, root)
}

/// Pure-Rust check that a 1-level iframe's enclosing `<iframe>` box is already
/// completely visible inside the main viewport with zero scrollable ancestors
/// and no active smooth scroll — guaranteeing `propagate_scroll_into_view_to_parent`
/// is a zero-delta no-op for `block == "nearest" && inline == "nearest"`.
fn parent_frame_needs_no_scroll(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner_doc: Local<'_, v8::Object>,
) -> bool {
    let Some(frame_el) =
        crate::webidl::core::v8_util::priv_get(scope, owner_doc, b"diting#iframeEl")
            .and_then(crate::webidl::core::v8_util::as_obj)
            .or_else(|| {
                get_prop(scope, owner_doc, "_iframeEl")
                    .filter(|v| v.is_object() && !v.is_null())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            })
    else {
        return true;
    };
    let Some(fnid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(frame_el)
        .filter(|&(n, _)| n >= 0)
        .map(|(n, _)| n)
        .or_else(|| nid_i32(scope, frame_el))
    else {
        return false;
    };
    if crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(fnid)) != Some(true) {
        return false;
    }
    let Some(parent_plan) =
        crate::layout_host::with_layout_host_ref(scope, |h| h.scroll_into_view_plan(fnid, None))
            .flatten()
    else {
        return false;
    };
    if !parent_plan.has_box
        || !parent_plan.scroll_ancestors.is_empty()
        || parent_plan.has_scroll_snap_box_css
        || parent_plan.root_non_default_scroll
        || parent_plan.hit_fixed
    {
        return false;
    }
    let [ft, fl, fw, fh] = parent_plan.target_rect;
    let (pvw, pvh) = parent_plan.viewport;
    if align_delta(ft, fh, 0.0, pvh, "nearest") != 0.0
        || align_delta(fl, fw, 0.0, pvw, "nearest") != 0.0
    {
        return false;
    }
    if let Some(no_smooth) = root_has_no_active_smooth_fast(scope, None) {
        return no_smooth;
    }
    let main_root = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| {
            get_prop(scope, d, "scrollingElement")
                .filter(|v| v.is_object() && !v.is_null())
                .or_else(|| get_prop(scope, d, "documentElement"))
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    main_root.is_none_or(|r| !is_smooth_active(scope, r))
}

/// Direct Rust `scrollIntoView({ block: "nearest", inline: "nearest" })` entry
/// point for `HTMLElement.prototype.focus()` — skips JS options object
/// allocation, prototype lookup, and `v8::Promise` creation on zero-scroll
/// early exits.
pub(crate) fn scroll_into_view_for_focus<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
) {
    if scope.is_execution_terminating() {
        return;
    }
    let _ = execute_scroll_into_view_inner(
        scope, global, this, "nearest", "nearest", "all", "auto", false,
    );
}

/// Fast pure-Rust `Element.prototype.scrollIntoView` executor (D.3.2).
/// Uses `LayoutStyleHost::scroll_into_view_plan` to skip JS `getComputedStyle`
/// ancestor walks, stylesheet rule scans, and `querySelectorAll("img[loading]")`
/// when unnecessary, falling back to the JS walk only when layout is unavailable.
#[allow(clippy::too_many_arguments)]
pub(super) fn execute_scroll_into_view<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
    block: &str,
    inline: &str,
    container: &str,
    behavior: &str,
) -> Option<Local<'s, v8::Promise>> {
    execute_scroll_into_view_inner(
        scope, global, this, block, inline, container, behavior, true,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_scroll_into_view_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
    block: &str,
    inline: &str,
    container: &str,
    behavior: &str,
    need_promise: bool,
) -> Option<Local<'s, v8::Promise>> {
    let mut doc_root_nid: Option<i32> = None;
    let fast_nid = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
        .filter(|&(n, _)| n >= 0)
        .map(|(n, _)| n)
        .or_else(|| nid_i32(scope, this));
    let plan_opt = fast_nid.and_then(|nid| {
        let ivp = match crate::layout_host::with_layout_host_ref(scope, |h| {
            h.cached_iframe_viewport(nid)
        })
        .flatten()
        {
            Some(crate::layout_host::IframeVpLookup::MainDoc) => None,
            Some(crate::layout_host::IframeVpLookup::CachedIframe {
                root_nid,
                w,
                h,
                no_scroll,
            }) => {
                doc_root_nid = Some(root_nid);
                Some((w, h, no_scroll))
            }
            _ => {
                let ivp = resolve_iframe_vp_cached(scope, global, this);
                if ivp.is_some()
                    && !crate::dom_wrapper::wrapper_is_in_live_iframe(scope, nid)
                    && !get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
                {
                    return None;
                }
                ivp
            }
        };
        crate::layout_host::with_layout_host_ref(scope, |h| h.scroll_into_view_plan(nid, ivp))
            .flatten()
    });

    if let Some(plan) = plan_opt {
        if !plan.has_box {
            return if need_promise {
                promises::make_resolved_scroll_promise(scope, false)
            } else {
                None
            };
        }

        // Ultra-fast zero-scroll early exit (hot path for `cb_el_focus` on visible inputs):
        // zero JS `getComputedStyle`, zero `styleSheets` scan, zero `querySelectorAll`,
        // zero `scrollingElement` / `ownerDocument` LookupIterator, and zero Promise alloc
        // when invoked from `focus()`.
        let [et, el, ew, eh] = plan.target_rect;
        let (vw, vh) = plan.viewport;
        let mut cached_doc_root = None;
        if plan.scroll_ancestors.is_empty()
            && !plan.has_scroll_snap_box_css
            && !plan.root_non_default_scroll
            && !plan.hit_fixed
            && align_delta(et, eh, 0.0, vh, block) == 0.0
            && align_delta(el, ew, 0.0, vw, inline) == 0.0
        {
            let fast_no_smooth = if !plan.is_iframe || doc_root_nid.is_some() {
                root_has_no_active_smooth_fast(scope, doc_root_nid)
            } else {
                None
            };
            let no_smooth = match fast_no_smooth {
                Some(v) => v,
                None => {
                    let dr = resolve_doc_scroll_root(scope, global, this);
                    let Some(r) = dr.1 else {
                        return if need_promise {
                            promises::make_resolved_scroll_promise(scope, false)
                        } else {
                            None
                        };
                    };
                    let ok = !is_smooth_active(scope, r);
                    cached_doc_root = Some(dr);
                    ok
                }
            };
            if no_smooth {
                if !plan.is_iframe {
                    crate::webidl::perf::screen_cdp::scroll_visual_viewport_to_rect(
                        scope,
                        global,
                        (et, el, ew, eh),
                        block,
                        inline,
                    );
                    if plan.has_lazy_img {
                        crate::webidl::html::htmlelem_img_srcset::trigger_lazy_imgs_in_view(
                            scope, global, this,
                        );
                    }
                    return if need_promise {
                        promises::make_resolved_scroll_promise(scope, false)
                    } else {
                        None
                    };
                }
                let parent_ok = container == "nearest"
                    || (block == "nearest"
                        && inline == "nearest"
                        && cached_doc_root
                            .as_ref()
                            .and_then(|(od, _)| *od)
                            .or_else(|| fast_owner_doc(scope, global, this))
                            .is_some_and(|od| parent_frame_needs_no_scroll(scope, global, od)));
                if parent_ok {
                    if plan.has_lazy_img {
                        crate::webidl::html::htmlelem_img_srcset::trigger_lazy_imgs_in_view(
                            scope, global, this,
                        );
                    }
                    return if need_promise {
                        promises::make_resolved_scroll_promise(scope, false)
                    } else {
                        None
                    };
                }
            }
        }

        let (owner_doc, Some(root)) =
            cached_doc_root.unwrap_or_else(|| resolve_doc_scroll_root(scope, global, this))
        else {
            return if need_promise {
                promises::make_resolved_scroll_promise(scope, false)
            } else {
                None
            };
        };

        // General Rust-planned fast path: only wrap actual scrollable ancestors.
        let (outer_promise, outer_res_fn) = promises::new_deferred_promise(scope, global)?;
        let grp_state = v8::Array::new(scope, 2);
        let z0 = v8::Integer::new(scope, 0);
        let fl0 = v8::Boolean::new(scope, false);
        grp_state.set_index(scope, 0, z0.into());
        grp_state.set_index(scope, 1, fl0.into());
        let grp_pair = v8::Array::new(scope, 2);
        grp_pair.set_index(scope, 0, outer_res_fn.into());
        grp_pair.set_index(scope, 1, grp_state.into());
        let mut smooth_count: i32 = 0;

        let sm = if plan.has_scroll_snap_box_css {
            scroll_margin_sides(scope, global, this)
        } else {
            (0.0, 0.0, 0.0, 0.0)
        };
        let skip_sp = !plan.has_scroll_snap_box_css;
        let mut scrolled_nearest = false;
        let mut pending_shift = (0.0f64, 0.0f64);
        let mut cur_target_rect = (et, el, ew, eh);
        let mut moved_any = false;

        for anc in &plan.scroll_ancestors {
            let Some(node) = super::super::dom_wrap_sel::wrap_el_nid_fast(scope, global, anc.nid)
            else {
                continue;
            };
            if node.strict_equals(root.into()) || is_viewport_root(scope, node) {
                continue;
            }
            let [ct, cl, cw, ch] = anc.scrollport;
            if cw > 0.0 || ch > 0.0 {
                let trect = if moved_any {
                    rect_quad(scope, this).unwrap_or(cur_target_rect)
                } else {
                    cur_target_rect
                };
                let cfg = ScrollAlignCfg {
                    is_root: false,
                    scrollport: (ct, cl, cw, ch),
                    sm,
                    pending_shift,
                    block,
                    inline,
                    behavior,
                };
                let (delta, started) = scroll_container_to_rect_opts(
                    scope,
                    global,
                    node,
                    trect,
                    &cfg,
                    Some(grp_pair.into()),
                    skip_sp,
                    false,
                );
                if started {
                    smooth_count += 1;
                    pending_shift.0 += delta.0;
                    pending_shift.1 += delta.1;
                } else if delta.0 != 0.0 || delta.1 != 0.0 {
                    cur_target_rect.0 -= delta.1;
                    cur_target_rect.1 -= delta.0;
                    moved_any = true;
                }
            }
            if container == "nearest" {
                scrolled_nearest = true;
                break;
            }
        }

        if !plan.hit_fixed && !scrolled_nearest {
            let trect = if moved_any {
                rect_quad(scope, this).unwrap_or(cur_target_rect)
            } else {
                cur_target_rect
            };
            let root_cfg = ScrollAlignCfg {
                is_root: true,
                scrollport: (0.0, 0.0, vw, vh),
                sm,
                pending_shift,
                block,
                inline,
                behavior,
            };
            let assume_default = !plan.root_non_default_scroll;
            let (delta, started) = scroll_container_to_rect_opts(
                scope,
                global,
                root,
                trect,
                &root_cfg,
                Some(grp_pair.into()),
                skip_sp,
                assume_default,
            );
            if started {
                smooth_count += 1;
                pending_shift.0 += delta.0;
                pending_shift.1 += delta.1;
            } else if delta.0 != 0.0 || delta.1 != 0.0 {
                cur_target_rect.0 -= delta.1;
                cur_target_rect.1 -= delta.0;
                moved_any = true;
            }
        }

        if !scrolled_nearest && !plan.is_iframe {
            let trect = if moved_any {
                rect_quad(scope, this).unwrap_or(cur_target_rect)
            } else {
                cur_target_rect
            };
            crate::webidl::perf::screen_cdp::scroll_visual_viewport_to_rect(
                scope, global, trect, block, inline,
            );
        }

        if container == "all"
            && !scrolled_nearest
            && plan.is_iframe
            && let Some(odoc) = owner_doc
        {
            let trect = if moved_any {
                rect_quad(scope, this).unwrap_or(cur_target_rect)
            } else {
                cur_target_rect
            };
            cross_frame::propagate_scroll_into_view_to_parent(
                scope,
                global,
                odoc,
                trect,
                pending_shift,
                sm,
                block,
                inline,
                behavior,
                grp_pair.into(),
                &mut smooth_count,
            );
        }

        if plan.has_lazy_img {
            crate::webidl::html::htmlelem_img_srcset::trigger_lazy_imgs_in_view(
                scope, global, this,
            );
        }
        if smooth_count == 0 {
            promises::resolve_scroll_fn(scope, outer_res_fn, false);
        } else {
            let sc_v = v8::Integer::new(scope, smooth_count);
            grp_state.set_index(scope, 0, sc_v.into());
        }
        return Some(outer_promise);
    }

    // Fallback when layout is unavailable (`Mock` policy, `display: contents`, etc.).
    execute_scroll_into_view_fallback(
        scope,
        global,
        this,
        block,
        inline,
        container,
        behavior,
        need_promise,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_scroll_into_view_fallback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
    block: &str,
    inline: &str,
    container: &str,
    behavior: &str,
    need_promise: bool,
) -> Option<Local<'s, v8::Promise>> {
    if has_no_layout_box(scope, global, this) {
        return if need_promise {
            promises::make_resolved_scroll_promise(scope, false)
        } else {
            None
        };
    }
    let owner_doc = fast_owner_doc(scope, global, this);
    let doc_root = owner_doc
        .and_then(|d| get_prop(scope, d, "documentElement"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let Some(root) = owner_doc
        .and_then(|d| {
            get_prop(scope, d, "scrollingElement")
                .filter(|v| v.is_object() && !v.is_null())
                .or_else(|| get_prop(scope, d, "documentElement"))
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return if need_promise {
            promises::make_resolved_scroll_promise(scope, false)
        } else {
            None
        };
    };

    let (outer_promise, outer_res_fn) = promises::new_deferred_promise(scope, global)?;
    let grp_state = v8::Array::new(scope, 2);
    let z0 = v8::Integer::new(scope, 0);
    let fl0 = v8::Boolean::new(scope, false);
    grp_state.set_index(scope, 0, z0.into());
    grp_state.set_index(scope, 1, fl0.into());
    let grp_pair = v8::Array::new(scope, 2);
    grp_pair.set_index(scope, 0, outer_res_fn.into());
    grp_pair.set_index(scope, 1, grp_state.into());
    let mut smooth_count: i32 = 0;

    let sm = scroll_margin_sides(scope, global, this);
    let mut hit_fixed = false;
    let mut scrolled_nearest = false;
    let mut pending_shift = (0.0f64, 0.0f64);
    let mut cur = this;
    let mut steps = 0usize;
    loop {
        if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        steps += 1;
        let next_cb =
            promises::containing_block_step(scope, global, cur, doc_root, flat_tree_parent);
        let node = match next_cb {
            promises::ContainingBlock::Viewport => {
                hit_fixed = true;
                break;
            }
            promises::ContainingBlock::Root => break,
            promises::ContainingBlock::Element(anc) => anc,
        };
        if node.strict_equals(root.into()) {
            break;
        }
        if is_native_scroll_container(scope, global, node) && !is_viewport_root(scope, node) {
            if let Some((bt, bl, bw, bh)) = rect_quad(scope, node) {
                let (ct, cl, cw, ch) =
                    if let Some(g) = query_client_offset_geom(scope, global, node, false) {
                        (bt + g[0], bl + g[1], g[2], g[3])
                    } else {
                        (bt, bl, bw, bh)
                    };
                if cw > 0.0 || ch > 0.0 {
                    let cfg = ScrollAlignCfg {
                        is_root: false,
                        scrollport: (ct, cl, cw, ch),
                        sm,
                        pending_shift,
                        block,
                        inline,
                        behavior,
                    };
                    let (delta, started) = scroll_container_to_target(
                        scope,
                        global,
                        node,
                        this,
                        &cfg,
                        Some(grp_pair.into()),
                    );
                    if started {
                        smooth_count += 1;
                        pending_shift.0 += delta.0;
                        pending_shift.1 += delta.1;
                    }
                }
            }
            if container == "nearest" {
                scrolled_nearest = true;
                break;
            }
        }
        cur = node;
    }

    if !hit_fixed && !scrolled_nearest {
        let (vw, vh) = if let Some((iw, ih, _)) = resolve_iframe_vp_cached(scope, global, root) {
            (f64::from(iw), f64::from(ih))
        } else {
            implicit_root_viewport(scope, global)
        };
        let root_cfg = ScrollAlignCfg {
            is_root: true,
            scrollport: (0.0, 0.0, vw, vh),
            sm,
            pending_shift,
            block,
            inline,
            behavior,
        };
        let (delta, started) =
            scroll_container_to_target(scope, global, root, this, &root_cfg, Some(grp_pair.into()));
        if started {
            smooth_count += 1;
            pending_shift.0 += delta.0;
            pending_shift.1 += delta.1;
        }
    }

    if !scrolled_nearest
        && !is_iframe_doc_fast(scope, global, root)
        && let Some(trect) = rect_quad(scope, this)
    {
        crate::webidl::perf::screen_cdp::scroll_visual_viewport_to_rect(
            scope, global, trect, block, inline,
        );
    }

    if container == "all"
        && !scrolled_nearest
        && let Some(odoc) = owner_doc
        && let Some(trect) = rect_quad(scope, this)
    {
        cross_frame::propagate_scroll_into_view_to_parent(
            scope,
            global,
            odoc,
            trect,
            pending_shift,
            sm,
            block,
            inline,
            behavior,
            grp_pair.into(),
            &mut smooth_count,
        );
    }

    crate::webidl::html::htmlelem_img_srcset::trigger_lazy_imgs_in_view(scope, global, this);
    if smooth_count == 0 {
        promises::resolve_scroll_fn(scope, outer_res_fn, false);
    } else {
        let sc_v = v8::Integer::new(scope, smooth_count);
        grp_state.set_index(scope, 0, sc_v.into());
    }
    Some(outer_promise)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout_host::{
        DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, DomSyncedFontFace,
        LayoutStyleHost, RegisteredPropReply, WritePlacement,
    };
    use std::rc::Rc;

    struct NoopScrollHost;
    impl LayoutStyleHost for NoopScrollHost {
        fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
            (0.0, 0.0)
        }
        fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
            false
        }
        fn has_layout_observers(&self) -> bool {
            false
        }
        fn invalidate_layout(&self, _: bool) {}
        fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
        fn csp_meta(&self, _: Option<&str>) -> bool {
            false
        }
        fn set_viewport(&self, _: f32, _: f32) {}
        fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
        fn document_base_url(&self) -> String {
            "https://example.test/".to_string()
        }
        fn document_write(&self, _: Option<&str>) -> Vec<WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
            RegisteredPropReply::Info(None)
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
        fn layout_rect(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
            None
        }
        fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
            None
        }
        fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            None
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            Some((1280.0, 720.0))
        }
        fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
            DomFallbackBoxGeom::default()
        }
        fn is_viewport_fixed(&self, _: i32) -> bool {
            false
        }
        fn is_scroll_container(&self, _: i32, _: &str) -> bool {
            false
        }
        fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
            None
        }
        fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
            None
        }
        fn paint_order(&self) -> Vec<i32> {
            Vec::new()
        }
        fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
            None
        }
        fn observer_geom_stamp(&self) -> String {
            String::new()
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn inner_text_style(&self, _: i32) -> Option<DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<DomFontCssRule> {
            Vec::new()
        }
    }

    #[test]
    fn fast_owner_doc_resolves_iframe_element_without_priv_owner_doc() {
        let (mut vm, _dom, _core) =
            crate::webidl::iframe::iframe_cleanup_extra::tests::boot_iframe_vm_with_host(Rc::new(
                NoopScrollHost,
            ));

        // 1. Warm top-doc `<div>` template cache, then create an iframe with a parsed
        //    `<div>` (which does NOT stamp `PRIV_OWNER_DOC` on every child node) AND
        //    verify child-context script access still receives the child prototype.
        let setup = r#"
        (() => {
            const topDiv = document.createElement('div');
            topDiv.id = 'topDiv';
            document.body.appendChild(topDiv);

            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const fd = f.contentDocument;
            fd.body.innerHTML = '<div id="innerTarget"></div>';
            const inner = fd.getElementById('innerTarget');

            // Evaluate inside the child iframe realm to verify top-ctx `<div>`
            // template never leaks into `child_ctx` when wrapping a fresh parsed node.
            fd.body.insertAdjacentHTML('beforeend', '<div id="childOnly"></div>');
            const childSivType = f.contentWindow.eval(
                'typeof document.getElementById("childOnly").scrollIntoView'
            );
            const childProtoOk = f.contentWindow.eval(
                'Object.getPrototypeOf(document.getElementById("childOnly")) === HTMLDivElement.prototype'
            );

            globalThis.__topDiv = topDiv;
            globalThis.__iframeDoc = fd;
            globalThis.__innerTarget = inner;
            return childSivType + ':' + childProtoOk;
        })()
        "#;
        assert_eq!(vm.eval_string(setup).unwrap(), "function:true");

        // 2. Verify `fast_owner_doc` resolves `iframe.contentDocument` even when
        //    `PRIV_OWNER_DOC` is absent on `innerTarget`, and still resolves `top.document`
        //    for `topDiv`.
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let main_doc = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .expect("main document");
            let iframe_doc = get_prop(scope, global, "__iframeDoc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .expect("iframe document");
            let top_div = get_prop(scope, global, "__topDiv")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .expect("topDiv");
            let inner = get_prop(scope, global, "__innerTarget")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .expect("innerTarget");

            // Explicitly ensure PRIV_OWNER_DOC is absent (reproducing parsed iframe nodes).
            let pk = crate::webidl::core::v8_util::priv_key_bytes(
                scope,
                crate::webidl::core::v8_util::PRIV_OWNER_DOC,
            );
            let _ = inner.delete_private(scope, pk);
            assert!(
                crate::webidl::core::v8_util::owner_doc_get(scope, inner.into()).is_none(),
                "precondition: innerTarget has no direct PRIV_OWNER_DOC override"
            );

            let got_inner = fast_owner_doc(scope, global, inner).expect("inner owner doc");
            assert!(
                got_inner.strict_equals(iframe_doc.into()),
                "fast_owner_doc MUST return iframe.contentDocument, never main document"
            );
            assert!(!got_inner.strict_equals(main_doc.into()));

            let got_top = fast_owner_doc(scope, global, top_div).expect("top owner doc");
            assert!(
                got_top.strict_equals(main_doc.into()),
                "fast_owner_doc must still resolve main document for top-level elements"
            );
        });
    }
}
