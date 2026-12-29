//! Zero-clone pure-Rust fast paths for `Element` box geometry (`offsetWidth`,
//! `offsetHeight`, `clientWidth`, `clientHeight`), `currentCSSZoom`, and
//! `display: inline` / `display: none` queries across both main-document and
//! cached-iframe subdocuments.
//!
//! Loaded from `scrollbar_items.rs` via `#[path = "scrollbar_items_fast.rs"]`.

#[cfg(feature = "screenshot")]
use diting_dom::tree::{DomTree, NodeId};

#[cfg(feature = "screenshot")]
use super::super::dom_style::{
    LocalGeomView, RectMapView, compute_client_wh_only, computed_display_is_inline_for_client,
    has_display_none_direct, is_svg_descendant,
};
#[cfg(feature = "screenshot")]
use super::super::layout_run::incremental::{clean_f32_coord, contains_ascii_ci, subtree_doc_root};

#[cfg(feature = "screenshot")]
#[inline]
fn is_replaced_client_tag_str(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("img")
        || tag.eq_ignore_ascii_case("iframe")
        || tag.eq_ignore_ascii_case("input")
        || tag.eq_ignore_ascii_case("textarea")
        || tag.eq_ignore_ascii_case("select")
        || tag.eq_ignore_ascii_case("button")
        || tag.eq_ignore_ascii_case("canvas")
        || tag.eq_ignore_ascii_case("video")
        || tag.eq_ignore_ascii_case("audio")
        || tag.eq_ignore_ascii_case("svg")
        || tag.eq_ignore_ascii_case("object")
        || tag.eq_ignore_ascii_case("embed")
}

#[cfg(feature = "screenshot")]
#[inline]
fn style_attr_has_font_family_or_shorthand(raw: &str) -> bool {
    let b = raw.as_bytes();
    let mut i = 0usize;
    while i + 4 <= b.len() {
        if b[i..i + 4].eq_ignore_ascii_case(b"font") {
            let after = b.get(i + 4).copied();
            if matches!(after, Some(b':' | b' ' | b'\t' | b'\n' | b'\r')) {
                return true;
            }
            if (i + 11 <= b.len() && b[i..i + 11].eq_ignore_ascii_case(b"font-family"))
                || (i + 10 <= b.len() && b[i..i + 10].eq_ignore_ascii_case(b"fontfamily"))
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[cfg(feature = "screenshot")]
#[inline]
fn style_attr_has_display_none(raw: &str) -> bool {
    if !contains_ascii_ci(raw, "display") {
        return false;
    }
    let mut is_none = false;
    for decl in raw.split(';') {
        if let Some((lhs, rhs)) = decl.split_once(':')
            && lhs.trim().eq_ignore_ascii_case("display")
        {
            let v = rhs.trim();
            let v = if v.len() >= 10 && v[v.len() - 10..].eq_ignore_ascii_case("!important") {
                v[..v.len() - 10].trim()
            } else {
                v
            };
            is_none = v.eq_ignore_ascii_case("none");
        }
    }
    is_none
}

/// Zero-clone single-node style query over main-document and iframe caches
/// (`SharedStylesRef` for iframes, warm `layout_cache`/`style_cache` for main doc).
#[cfg(feature = "screenshot")]
fn with_node_style_fast<R>(
    gs: &super::super::JsState,
    dom: &DomTree,
    nid: NodeId,
    iframe_vp: Option<(f32, f32, bool)>,
    check_containers: bool,
    f: impl FnOnce(&diting_css::ComputedStyle) -> R,
) -> Option<R> {
    if let Some((vw, vh, no_scroll)) = iframe_vp {
        if vw <= 0.0 || vh <= 0.0 {
            return None;
        }
        let root = subtree_doc_root(dom, nid);
        if root == dom.document() {
            return None;
        }
        let mut f = Some(f);
        if let Some(res) = super::super::layout_run::with_iframe_styles_shared(
            gs,
            dom,
            root,
            vw,
            vh,
            no_scroll,
            |styles| styles.get(&nid).map(|s| (f.take().unwrap())(s)),
        ) {
            return res;
        }
        let f = f.expect("unused when shared returned None");
        if let Some(run) =
            super::super::layout_run::cached_iframe_layout_run(gs, dom, root, vw, vh, no_scroll)
        {
            return run.2.get(&nid).map(|s| f(s));
        }
        let styles = super::super::layout_run::iframe_styles_only(gs, dom, root, vw, vh);
        return styles.get(&nid).map(|s| f(s));
    }
    if !dom.is_connected(nid) {
        return None;
    }
    let mut epoch = dom.main_doc_layout_epoch();
    let mut f = Some(f);
    {
        let guard = gs.layout_cache.borrow();
        if let Some((e, run)) = guard.as_ref()
            && *e == epoch
            && !gs.layout_burst_borrowed.get()
            && let Some(s) = run.2.get(&nid)
        {
            return Some((f.take().unwrap())(s));
        }
    }
    epoch = super::super::layout_run::ensure_styles_needed(gs, dom, epoch, Some(nid));
    if check_containers && gs.layout_policy.uses_real_layout() {
        let has_containers = gs
            .sheet_parse_cache
            .borrow()
            .as_ref()
            .is_some_and(|(_, parsed)| !parsed.2.is_empty());
        if has_containers {
            let inside_container = {
                let guard = gs.style_cache.borrow();
                guard.as_ref().is_some_and(|(e, styles)| {
                    if *e != epoch {
                        return false;
                    }
                    let mut cur = super::super::layout_run::flat_parent(dom, nid);
                    while let Some(anc) = cur {
                        if styles.get(&anc).is_some_and(|cs| {
                            cs.container_type != diting_css::ContainerType::Normal
                        }) {
                            return true;
                        }
                        cur = super::super::layout_run::flat_parent(dom, anc);
                    }
                    false
                })
            };
            if inside_container {
                epoch =
                    super::super::layout_run::ensure_layout_run_needed(gs, dom, epoch, Some(nid));
            }
        }
    }
    {
        let guard = gs.layout_cache.borrow();
        if let Some((e, run)) = guard.as_ref()
            && *e == epoch
            && let Some(s) = run.2.get(&nid)
        {
            return Some((f.take().unwrap())(s));
        }
    }
    let guard = gs.style_cache.borrow();
    if let Some((e, styles)) = guard.as_ref()
        && *e == epoch
        && let Some(s) = styles.get(&nid)
    {
        return Some((f.take().unwrap())(s));
    }
    None
}

#[cfg(feature = "screenshot")]
pub(crate) fn css_zoom_in_val(
    gs: &super::super::JsState,
    dom: &DomTree,
    nid: NodeId,
    iframe_vp: Option<(f32, f32, bool)>,
) -> f64 {
    match with_node_style_fast(gs, dom, nid, iframe_vp, false, |s| s.zoom_accum) {
        Some(z) if z.is_finite() && z > 0.0 => f64::from(z),
        _ => 1.0,
    }
}

#[cfg(feature = "screenshot")]
pub(crate) fn is_inline_display_val(
    gs: &super::super::JsState,
    dom: &DomTree,
    nid: NodeId,
    iframe_vp: Option<(f32, f32, bool)>,
) -> Option<bool> {
    with_node_style_fast(gs, dom, nid, iframe_vp, true, |s| {
        computed_display_is_inline_for_client(dom, nid, s)
    })
}

#[cfg(feature = "screenshot")]
pub(crate) fn is_display_none_in_val(
    gs: &super::super::JsState,
    dom: &DomTree,
    nid: NodeId,
    iframe_vp: Option<(f32, f32, bool)>,
) -> Option<bool> {
    with_node_style_fast(gs, dom, nid, iframe_vp, true, |s| {
        s.display == Some(diting_css::Display::None)
    })
}

#[cfg(feature = "screenshot")]
pub(crate) fn has_display_none_chain_in_val(
    gs: &super::super::JsState,
    dom: &DomTree,
    nid: NodeId,
    iframe_vp: Option<(f32, f32, bool)>,
) -> Option<bool> {
    if let Some((vw, vh, no_scroll)) = iframe_vp {
        if vw <= 0.0 || vh <= 0.0 {
            return None;
        }
        let root = subtree_doc_root(dom, nid);
        if root == dom.document() {
            return None;
        }
        if let Some(res) = super::super::layout_run::with_iframe_styles_shared(
            gs,
            dom,
            root,
            vw,
            vh,
            no_scroll,
            |styles| has_display_none_direct(dom, &styles, root, nid),
        ) {
            return res;
        }
        if let Some(run) =
            super::super::layout_run::cached_iframe_layout_run(gs, dom, root, vw, vh, no_scroll)
        {
            return has_display_none_direct(dom, &run.2, root, nid);
        }
        let styles = super::super::layout_run::iframe_styles_only(gs, dom, root, vw, vh);
        return has_display_none_direct(dom, &*styles, root, nid);
    }
    if !dom.is_connected(nid) {
        return None;
    }
    let epoch = super::super::layout_run::ensure_styles_needed(
        gs,
        dom,
        dom.main_doc_layout_epoch(),
        Some(nid),
    );
    {
        let guard = gs.layout_cache.borrow();
        if let Some((e, run)) = guard.as_ref()
            && *e == epoch
        {
            return has_display_none_direct(dom, &run.2, dom.document(), nid);
        }
    }
    let guard = gs.style_cache.borrow();
    if let Some((e, styles)) = guard.as_ref()
        && *e == epoch
    {
        return has_display_none_direct(dom, styles, dom.document(), nid);
    }
    None
}

/// Unified single-call pure-Rust fast path for `offsetWidth` (`0`),
/// `offsetHeight` (`1`), `clientWidth` (`5`), and `clientHeight` (`6`) across
/// both connected main-document elements and cached live iframes.
#[cfg(feature = "screenshot")]
pub(crate) fn fast_elem_box_size_val(
    gs: &super::super::JsState,
    dom: &DomTree,
    nid: NodeId,
    mode: u8,
) -> Option<f64> {
    use diting_webidl::layout_host::IframeVpLookup;
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let is_client = mode >= 5;
    let axis_w = mode == 0 || mode == 5;
    let (is_root_tag, is_replaced, may_need_font_box) = dom
        .with_node(nid, |n| {
            let el = n.as_element()?;
            let tag = el.local.as_str();
            if tag.eq_ignore_ascii_case("html") || tag.eq_ignore_ascii_case("body") {
                return Some((true, false, false));
            }
            let replaced = is_client && is_replaced_client_tag_str(tag);
            let font_box = n.get_attribute("style").is_some_and(|raw| {
                style_attr_has_font_family_or_shorthand(raw) || style_attr_has_display_none(raw)
            });
            Some((false, replaced, font_box))
        })
        .flatten()?;
    if is_root_tag || may_need_font_box {
        return None;
    }

    match super::super::layout_run::iframe_run::lookup_iframe_viewport(gs, dom, nid) {
        IframeVpLookup::MainDoc => {
            let epoch =
                super::super::layout_run::ensure_layout_run(gs, dom, dom.main_doc_layout_epoch());
            let guard = gs.layout_cache.borrow();
            let (_, run) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
            let st = run.2.get(&nid);
            if is_client {
                if !is_replaced
                    && st.is_some_and(|s| computed_display_is_inline_for_client(dom, nid, s))
                {
                    return Some(0.0);
                }
                let box_rect = run
                    .4
                    .get(&nid)
                    .map(|(r, _)| *r)
                    .or_else(|| run.0.get(&nid).copied());
                let Some([_, _, bw, bh]) = box_rect else {
                    if gs.layout_burst_borrowed.get() && !run.2.contains_key(&nid) {
                        return None;
                    }
                    return Some(0.0);
                };
                let (cw, ch) =
                    compute_client_wh_only(dom, nid, bw, bh, st.map(std::sync::Arc::as_ref));
                return Some(f64::from(if axis_w { cw } else { ch }));
            }
            if st.is_some_and(|s| s.display == Some(diting_css::Display::None)) {
                return Some(0.0);
            }
            let dim_opt = run
                .4
                .get(&nid)
                .map(|(r, _)| f64::from(if axis_w { r[2] } else { r[3] }))
                .or_else(|| {
                    run.0
                        .get(&nid)
                        .map(|r| clean_f32_coord(f64::from(if axis_w { r[2] } else { r[3] })))
                });
            let Some(raw) = dim_opt else {
                if gs.layout_burst_borrowed.get() && !run.2.contains_key(&nid) {
                    return None;
                }
                if !gs.layout_paint_ready.get() && is_svg_descendant(dom, nid) {
                    return None;
                }
                return Some(0.0);
            };
            if !raw.is_finite() {
                return None;
            }
            let z = st
                .map(|s| s.zoom_accum)
                .filter(|z| z.is_finite() && *z > 0.0)
                .unwrap_or(1.0);
            if (z - 1.0).abs() <= 1e-6 {
                return Some(raw.round());
            }
            let hidden = has_display_none_direct(dom, &run.2, dom.document(), nid)?;
            if hidden {
                return Some(raw.round());
            }
            let z_clean = clean_f32_coord(f64::from(z));
            Some((raw / z_clean).round())
        }
        IframeVpLookup::CachedIframe {
            root_nid,
            w: vw,
            h: vh,
            no_scroll,
        } => {
            let root = NodeId::new(root_nid as u32);
            super::super::layout_run::with_iframe_layout_shared(
                gs,
                dom,
                root,
                vw,
                vh,
                no_scroll,
                |out, styles| {
                    let st = styles.get(&nid);
                    if is_client {
                        if !is_replaced
                            && st
                                .is_some_and(|s| computed_display_is_inline_for_client(dom, nid, s))
                        {
                            return Some(0.0);
                        }
                        let box_rect = out
                            .local_geom
                            .get_local(&nid)
                            .map(|(r, _)| r)
                            .or_else(|| out.rects.get_rect(&nid));
                        let Some([_, _, bw, bh]) = box_rect else {
                            if is_svg_descendant(dom, nid) {
                                return None;
                            }
                            return Some(0.0);
                        };
                        let (cw, ch) = compute_client_wh_only(dom, nid, bw, bh, st);
                        return Some(f64::from(if axis_w { cw } else { ch }));
                    }
                    if st.is_some_and(|s| s.display == Some(diting_css::Display::None)) {
                        return Some(0.0);
                    }
                    let dim_opt = out
                        .local_geom
                        .get_local(&nid)
                        .map(|(r, _)| f64::from(if axis_w { r[2] } else { r[3] }))
                        .or_else(|| {
                            out.rects
                                .get_rect(&nid)
                                .map(|r| f64::from(if axis_w { r[2] } else { r[3] }))
                        });
                    let Some(raw) = dim_opt else {
                        if is_svg_descendant(dom, nid) {
                            return None;
                        }
                        return Some(0.0);
                    };
                    if !raw.is_finite() {
                        return None;
                    }
                    let z = st
                        .map(|s| s.zoom_accum)
                        .filter(|z| z.is_finite() && *z > 0.0)
                        .unwrap_or(1.0);
                    if (z - 1.0).abs() <= 1e-6 {
                        return Some(raw.round());
                    }
                    let hidden = has_display_none_direct(dom, &styles, root, nid)?;
                    if hidden {
                        return Some(raw.round());
                    }
                    let z_clean = clean_f32_coord(f64::from(z));
                    Some((raw / z_clean).round())
                },
            )
            .flatten()
        }
        IframeVpLookup::UncachedSubtree { .. } => None,
    }
}
