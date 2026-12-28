//! Pure-Rust `scrollIntoView` planning helpers split out of `layout_host_impl.rs`
//! via `#[path = "layout_host_scroll_plan.rs"]`.

#[cfg(feature = "screenshot")]
use diting_dom::NodeId;
#[cfg(feature = "screenshot")]
use diting_webidl::layout_host::{ScrollAncestorInfo, ScrollIntoViewPlan};

#[cfg(feature = "screenshot")]
fn sheets_have_scroll_snap_box_css(
    gs: &super::super::JsState,
    dom: &diting_dom::DomTree,
    iframe_root: Option<NodeId>,
) -> bool {
    let ext_fp = {
        let ext = gs.ext_sheets.borrow();
        (ext.len(), ext.values().map(String::len).sum::<usize>())
    };
    if let Some(root) = iframe_root {
        let stamp = (root, dom.within_stylesheet_epoch(), ext_fp.0, ext_fp.1);
        {
            let cache = gs.scroll_snap_css_cache.borrow();
            if let Some((cr, cep, clen, cbytes, val)) = cache.1
                && cr == stamp.0
                && cep == stamp.1
                && clen == stamp.2
                && cbytes == stamp.3
            {
                return val;
            }
        }
        let found =
            super::super::layout_run::iframe_run::iframe_has_scroll_snap_box_css(gs, dom, root);
        gs.scroll_snap_css_cache.borrow_mut().1 = Some((stamp.0, stamp.1, stamp.2, stamp.3, found));
        return found;
    }

    let stamp = (dom.stylesheet_epoch(), ext_fp.0, ext_fp.1);
    {
        let cache = gs.scroll_snap_css_cache.borrow();
        if let Some((cep, clen, cbytes, val)) = cache.0
            && cep == stamp.0
            && clen == stamp.1
            && cbytes == stamp.2
        {
            return val;
        }
    }
    let found = super::super::layout_run::svg_geom::main_doc_has_scroll_snap_box_css(gs, dom);
    gs.scroll_snap_css_cache.borrow_mut().0 = Some((stamp.0, stamp.1, stamp.2, found));
    found
}

#[cfg(feature = "screenshot")]
fn node_inline_has_scroll_snap(dom: &diting_dom::DomTree, nid: NodeId) -> bool {
    use super::super::layout_run::incremental::contains_ascii_ci;
    dom.with_node(nid, |n| {
        n.get_attribute("style").is_some_and(|s| {
            contains_ascii_ci(s, "scroll-margin") || contains_ascii_ci(s, "scroll-padding")
        })
    })
    .unwrap_or(false)
}

#[cfg(feature = "screenshot")]
fn subtree_has_lazy_img(dom: &diting_dom::DomTree, nid: NodeId) -> bool {
    super::super::layout_run::svg_geom::subtree_has_lazy_img_fast(dom, nid)
}

#[cfg(feature = "screenshot")]
fn style_has_non_default_scroll_props(st: Option<&diting_css::ComputedStyle>) -> bool {
    let Some(s) = st else {
        return false;
    };
    s.scroll_behavior_smooth
        || matches!(s.direction, Some(diting_css::TextDirection::Rtl))
        || matches!(
            s.writing_mode,
            Some(
                diting_css::WritingMode::VerticalRl
                    | diting_css::WritingMode::VerticalLr
                    | diting_css::WritingMode::SidewaysRl
                    | diting_css::WritingMode::SidewaysLr
            )
        )
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn build_scroll_into_view_plan<
    R: super::super::dom_style::RectMapView + ?Sized,
    S: super::super::dom_style::StyleMapView + ?Sized,
>(
    gs: &super::super::JsState,
    dom: &diting_dom::DomTree,
    rects: &R,
    styles: &S,
    doc_root: NodeId,
    viewport: (f64, f64),
    is_iframe: bool,
    nid: NodeId,
    vp_rect_of: &dyn Fn(NodeId) -> [f64; 4],
) -> Option<ScrollIntoViewPlan> {
    use super::super::dom_style::{
        border_sides_px, has_display_none_direct, is_element_scroller_view, is_non_replaced_inline,
        root_html_node,
    };
    use super::super::layout_run::incremental::{cb_parent_rust, doc_body_node};
    use diting_css::{Display, PositionMode};

    if has_display_none_direct(dom, styles, doc_root, nid)? {
        return Some(ScrollIntoViewPlan {
            has_box: false,
            target_rect: [0.0; 4],
            viewport,
            hit_fixed: false,
            root_non_default_scroll: false,
            has_scroll_snap_box_css: false,
            has_lazy_img: false,
            is_iframe,
            scroll_ancestors: Vec::new(),
        });
    }
    if !rects.contains_rect(&nid) || styles.get_style(&nid).is_some_and(|s| s.display_contents) {
        return None;
    }
    let [rl, rt, rw, rh] = vp_rect_of(nid);
    let target_rect = [rt, rl, rw, rh];
    let html_root = root_html_node(dom, doc_root, styles);
    let body_node = doc_body_node(dom, html_root);
    let is_quirks = dom.is_quirks();
    let stop_root = if is_quirks {
        body_node.or(html_root)
    } else {
        html_root
    };

    let mut hit_fixed = false;
    let mut scroll_ancestors: Vec<ScrollAncestorInfo> = Vec::new();
    let mut cur = nid;
    for _ in 0..4096 {
        let cur_is_fixed = styles
            .get_style(&cur)
            .is_some_and(|s| s.position == Some(PositionMode::Fixed));
        let next = cb_parent_rust(dom, styles, cur, doc_root, true, true);
        let Some(anc) = next else {
            if cur_is_fixed {
                hit_fixed = true;
            }
            break;
        };
        if Some(anc) == html_root || Some(anc) == stop_root {
            if cur_is_fixed && Some(anc) == html_root {
                hit_fixed = true;
            }
            break;
        }
        if is_element_scroller_view(dom, rects, styles, anc) {
            let [bl, bt, bw, bh] = vp_rect_of(anc);
            let ast = styles.get_style(&anc);
            let (ct, cl, cw, ch) = match ast {
                Some(s) if !is_non_replaced_inline(dom, anc, s) => {
                    let [b_t, b_r, b_b, b_l] = if matches!(s.display, Some(Display::Table)) {
                        [0.0; 4]
                    } else {
                        border_sides_px(s)
                    };
                    let u = s.used_scrollbar.unwrap_or_default();
                    let z = if s.zoom_accum.is_finite() && s.zoom_accum > 0.0 {
                        f64::from(s.zoom_accum)
                    } else {
                        1.0
                    };
                    let inv_z = if (z - 1.0).abs() > 1e-6 { 1.0 / z } else { 1.0 };
                    let gt = (f64::from(b_t + u.top) * inv_z).round();
                    let gl = (f64::from(b_l + u.left) * inv_z).round();
                    let gw =
                        ((bw - f64::from(b_l + b_r + u.left + u.right)).max(0.0) * inv_z).round();
                    let gh =
                        ((bh - f64::from(b_t + b_b + u.top + u.bottom)).max(0.0) * inv_z).round();
                    (bt + gt, bl + gl, gw, gh)
                }
                _ => (bt, bl, bw, bh),
            };
            scroll_ancestors.push(ScrollAncestorInfo {
                nid: anc.raw() as i32,
                scrollport: [ct, cl, cw, ch],
            });
        }
        cur = anc;
    }

    let root_non_default_scroll =
        style_has_non_default_scroll_props(html_root.and_then(|hr| styles.get_style(&hr)))
            || (is_quirks
                && style_has_non_default_scroll_props(
                    body_node.and_then(|b| styles.get_style(&b)),
                ));

    let has_scroll_snap_box_css = node_inline_has_scroll_snap(dom, nid)
        || html_root.is_some_and(|hr| node_inline_has_scroll_snap(dom, hr))
        || (is_quirks && body_node.is_some_and(|b| node_inline_has_scroll_snap(dom, b)))
        || scroll_ancestors
            .iter()
            .any(|a| node_inline_has_scroll_snap(dom, NodeId::new(a.nid as u32)))
        || sheets_have_scroll_snap_box_css(gs, dom, is_iframe.then_some(doc_root));

    let has_lazy_img = subtree_has_lazy_img(dom, nid);

    Some(ScrollIntoViewPlan {
        has_box: true,
        target_rect,
        viewport,
        hit_fixed,
        root_non_default_scroll,
        has_scroll_snap_box_css,
        has_lazy_img,
        is_iframe,
        scroll_ancestors,
    })
}

#[cfg(feature = "screenshot")]
pub(super) fn scroll_into_view_plan_impl(
    gs: &super::super::JsState,
    dom: &diting_dom::DomTree,
    nid: NodeId,
    iframe_vp: Option<(f32, f32, bool)>,
) -> Option<ScrollIntoViewPlan> {
    use super::super::dom_style::root_html_node;
    use super::super::hit_test::sticky_shifts;
    use super::super::layout_run::incremental::{
        clean_f32_coord, iframe_node_viewport_rect, main_node_viewport_rect, subtree_doc_root,
    };
    use super::super::layout_run::{
        ensure_layout_run, iframe_layout_run_opts, with_iframe_layout_shared,
    };

    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    if let Some((vw, vh, no_scroll)) = iframe_vp {
        if vw <= 0.0 || vh <= 0.0 {
            return None;
        }
        let root = subtree_doc_root(dom, nid);
        if root == dom.document() {
            return None;
        }
        let scrolls = dom.scroll_offsets();
        if let Some(plan) =
            with_iframe_layout_shared(gs, dom, root, vw, vh, no_scroll, |out, styles| {
                let html_root = root_html_node(dom, root, &styles);
                let vp_rect_of = |id: NodeId| {
                    iframe_node_viewport_rect(
                        dom, &out.rects, &styles, root, html_root, &scrolls, id,
                    )
                };
                build_scroll_into_view_plan(
                    gs,
                    dom,
                    &out.rects,
                    &styles,
                    root,
                    (f64::from(vw), f64::from(vh)),
                    true,
                    nid,
                    &vp_rect_of,
                )
            })
        {
            return plan;
        }
        let run = iframe_layout_run_opts(gs, dom, root, vw, vh, no_scroll);
        let html_root = root_html_node(dom, root, &run.2);
        let vp_rect_of = |id: NodeId| {
            iframe_node_viewport_rect(dom, &*run.0, &run.2, root, html_root, &scrolls, id)
        };
        return build_scroll_into_view_plan(
            gs,
            dom,
            &*run.0,
            &run.2,
            root,
            (f64::from(vw), f64::from(vh)),
            true,
            nid,
            &vp_rect_of,
        );
    }
    if !dom.is_connected(nid) {
        return Some(ScrollIntoViewPlan {
            has_box: false,
            target_rect: [0.0; 4],
            viewport: (f64::from(gs.viewport.0), f64::from(gs.viewport.1)),
            hit_fixed: false,
            root_non_default_scroll: false,
            has_scroll_snap_box_css: false,
            has_lazy_img: false,
            is_iframe: false,
            scroll_ancestors: Vec::new(),
        });
    }
    let epoch = ensure_layout_run(gs, dom, dom.main_doc_layout_epoch());
    let shifts = sticky_shifts(gs, dom);
    let root_scroll = (
        clean_f32_coord(f64::from(gs.scroll_offset.0)),
        clean_f32_coord(f64::from(gs.scroll_offset.1)),
    );
    let guard = gs.layout_cache.borrow();
    let (_, run) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    let html_root = root_html_node(dom, dom.document(), &run.2);
    let (mut vw, mut vh) = (f64::from(gs.viewport.0), f64::from(gs.viewport.1));
    if !gs.scrollbars_hidden.get()
        && let Some(u) = html_root
            .and_then(|hr| run.2.get(&hr))
            .and_then(|s| s.used_scrollbar)
    {
        if u.vertical {
            vw = (vw - f64::from(u.thickness)).max(0.0);
        }
        if u.horizontal {
            vh = (vh - f64::from(u.thickness)).max(0.0);
        }
    }
    let vp_rect_of =
        |id: NodeId| main_node_viewport_rect(dom, &run.0, &run.2, &shifts, root_scroll, id);
    build_scroll_into_view_plan(
        gs,
        dom,
        &run.0,
        &run.2,
        dom.document(),
        (vw, vh),
        false,
        nid,
        &vp_rect_of,
    )
}
