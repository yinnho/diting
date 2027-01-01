//! Single-borrow CSS transition before-change snapshot (`computed_style_transition_snap`).
//!
//! Replaces 10 separate `computed_style_prop(nid, "{p}|vp=...|style_only")` calls
//! during `on_computed_style_flush` and `ensure_before_change_snapshot` with one
//! cache check, zero `format!` allocations, zero repeated `collect_ancestor_cssom_slice`
//! HashMap cloning, and `Cow::Borrowed` defaults for static/default properties.

use std::borrow::Cow;

use diting_css::{Display, Length, PositionMode};
use diting_dom::{DomTree, NodeId};
use diting_webidl::layout_host::TransitionStyleSnap;

use super::super::JsState;
use super::super::cssom_used::{format_calc_pct_px, is_replaced_tag};
use super::super::cssom_value::{self, cb_inline_for, computed_style_value};
use super::super::dom_style::SharedStylesRef;
use super::{
    LayoutRefs, cssom_ua_tag, ensure_computed_style_caches, select_target_style, side_needs_cb,
};

#[inline]
fn has_positive_transition_duration(s: &diting_css::ComputedStyle) -> bool {
    s.transition
        .as_ref()
        .is_some_and(|t| t.duration.is_finite() && t.duration > 0.0)
}

#[inline]
fn format_num_cow(v: f32) -> String {
    let clean = if v == 0.0 || v.abs() < 1e-6 { 0.0 } else { v };
    let r = (clean * 10000.0).round() / 10000.0;
    if (r - r.trunc()).abs() < 1e-6 {
        format!("{}", r as i64)
    } else {
        let mut s = format!("{r:.4}");
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
        s
    }
}

#[inline]
fn spell_dim_cow(l: &Option<Length>, expr: Option<&str>) -> Cow<'static, str> {
    if let Some(e) = expr {
        return Cow::Owned(e.to_string());
    }
    match l {
        None | Some(Length::Auto) => Cow::Borrowed("auto"),
        Some(Length::Px(v)) => {
            if *v == 0.0 || v.abs() < 1e-6 {
                Cow::Borrowed("0px")
            } else {
                Cow::Owned(format!("{}px", format_num_cow(*v)))
            }
        }
        Some(Length::Percent(p)) => Cow::Owned(format!("{}%", format_num_cow(*p))),
        Some(Length::Calc { percent, px }) => Cow::Owned(format_calc_pct_px(*percent, *px)),
        Some(Length::MinContent) => Cow::Borrowed("min-content"),
        Some(Length::MaxContent) => Cow::Borrowed("max-content"),
        Some(Length::FitContent) => Cow::Borrowed("fit-content"),
    }
}

#[inline]
fn opacity_cow(s: &diting_css::ComputedStyle) -> Cow<'static, str> {
    match s.opacity {
        None => Cow::Borrowed("1"),
        Some(v) if (v - 1.0).abs() < 1e-6 => Cow::Borrowed("1"),
        Some(v) if v.abs() < 1e-6 => Cow::Borrowed("0"),
        Some(v) => Cow::Owned(format_num_cow(v)),
    }
}

#[inline]
fn color_cow(s: &diting_css::ComputedStyle) -> Cow<'static, str> {
    if let Some(m) = s.color_modern {
        return Cow::Owned(m.to_css());
    }
    match s.color.as_ref() {
        None => Cow::Borrowed("rgb(0, 0, 0)"),
        Some(c) if c.0 == 0 && c.1 == 0 && c.2 == 0 && c.3 == 255 => Cow::Borrowed("rgb(0, 0, 0)"),
        Some(c) if c.0 == 255 && c.1 == 255 && c.2 == 255 && c.3 == 255 => {
            Cow::Borrowed("rgb(255, 255, 255)")
        }
        Some(_) => computed_style_value(s, "color", None, None)
            .map(Cow::Owned)
            .unwrap_or(Cow::Borrowed("rgb(0, 0, 0)")),
    }
}

#[inline]
fn bg_color_cow(s: &diting_css::ComputedStyle) -> Cow<'static, str> {
    if let Some(m) = s.background_color_modern {
        return Cow::Owned(m.to_css());
    }
    match s.background_color.as_ref() {
        None => Cow::Borrowed("rgba(0, 0, 0, 0)"),
        Some(c) if c.0 == 0 && c.1 == 0 && c.2 == 0 && c.3 == 0 => {
            Cow::Borrowed("rgba(0, 0, 0, 0)")
        }
        Some(c) if c.0 == 255 && c.1 == 255 && c.2 == 255 && c.3 == 255 => {
            Cow::Borrowed("rgb(255, 255, 255)")
        }
        Some(_) => computed_style_value(s, "background-color", None, None)
            .map(Cow::Owned)
            .unwrap_or(Cow::Borrowed("rgba(0, 0, 0, 0)")),
    }
}

#[inline]
fn transform_cow(s: &diting_css::ComputedStyle) -> Cow<'static, str> {
    if s.transform.is_none() && s.transform_3d.is_none() {
        return Cow::Borrowed("none");
    }
    if let Some(v) = computed_style_value(s, "transform", None, None) {
        return Cow::Owned(v);
    }
    if let Some(t) = s.transform.as_ref() {
        let tx = spell_dim_cow(&Some(t.tx), None);
        let ty = spell_dim_cow(&Some(t.ty), None);
        let linear_ident = (t.a - 1.0).abs() < 1e-6
            && t.b.abs() < 1e-6
            && t.c.abs() < 1e-6
            && (t.d - 1.0).abs() < 1e-6;
        if linear_ident {
            return Cow::Owned(format!("translate({tx}, {ty})"));
        }
        return Cow::Owned(format!(
            "translate({tx}, {ty}) matrix({}, {}, {}, {}, 0, 0)",
            format_num_cow(t.a),
            format_num_cow(t.b),
            format_num_cow(t.c),
            format_num_cow(t.d),
        ));
    }
    Cow::Borrowed("none")
}

/// True iff any of the 4 inset properties (`left`/`top`/`right`/`bottom`)
/// actually require solved `LayoutRefs` (`rects` / `local_geom` / ancestor `styles`).
#[inline]
fn insets_need_layout_refs(s: &diting_css::ComputedStyle) -> bool {
    match s.position {
        Some(PositionMode::Absolute | PositionMode::Fixed) => true,
        Some(PositionMode::Relative) => {
            side_needs_cb(&s.left)
                || side_needs_cb(&s.right)
                || side_needs_cb(&s.top)
                || side_needs_cb(&s.bottom)
        }
        Some(PositionMode::Sticky) => {
            side_needs_cb(&s.left)
                || side_needs_cb(&s.right)
                || side_needs_cb(&s.top)
                || side_needs_cb(&s.bottom)
        }
        _ => false,
    }
}

#[inline]
fn is_unrendered_option_in<F>(dom: &DomTree, nid: NodeId, mut style_of: F) -> bool
where
    F: FnMut(NodeId) -> Option<Option<Display>>,
{
    let is_opt = dom
        .with_node(nid, |n| {
            n.as_element().is_some_and(|q| {
                q.local.as_str().eq_ignore_ascii_case("option")
                    || q.local.as_str().eq_ignore_ascii_case("optgroup")
            })
        })
        .unwrap_or(false);
    if !is_opt {
        return false;
    }
    let mut cur = dom.with_node(nid, |n| n.parent).flatten();
    while let Some(p) = cur {
        let is_sel = dom
            .with_node(p, |n| {
                n.as_element()
                    .is_some_and(|q| q.local.as_str().eq_ignore_ascii_case("select"))
            })
            .unwrap_or(false);
        if is_sel {
            let multiple_or_sized = dom
                .with_node(p, |n| {
                    n.get_attribute("multiple").is_some()
                        || n.get_attribute("size")
                            .and_then(|v| v.trim().parse::<u32>().ok())
                            .is_some_and(|sz| sz > 1)
                })
                .unwrap_or(false);
            if !multiple_or_sized {
                return true;
            }
            if style_of(p) == Some(Some(Display::None)) {
                return true;
            }
            return false;
        }
        cur = dom.with_node(p, |n| n.parent).flatten();
    }
    false
}

fn element_has_box_fast<F>(
    dom: &DomTree,
    nid: NodeId,
    s: &diting_css::ComputedStyle,
    mut style_display: F,
) -> bool
where
    F: FnMut(NodeId) -> Option<Option<Display>>,
{
    if s.display == Some(Display::None) || s.display_contents {
        return false;
    }
    if is_unrendered_option_in(dom, nid, &mut style_display) {
        return false;
    }
    let mut cur = dom.with_node(nid, |n| n.parent).flatten();
    while let Some(p) = cur {
        if style_display(p) == Some(Some(Display::None)) {
            return false;
        }
        cur = dom.with_node(p, |n| n.parent).flatten();
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn extract_10_props<F>(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    s: &diting_css::ComputedStyle,
    vp: (f32, f32),
    layout_refs: Option<LayoutRefs<'_>>,
    style_display: F,
) -> [Cow<'static, str>; 10]
where
    F: FnMut(NodeId) -> Option<Option<Display>>,
{
    let (target, _, _, inv_z) = select_target_style(gs, dom, nid, s, 0, "", vp);

    let opacity = opacity_cow(&target);
    let color = color_cow(&target);
    let bg = bg_color_cow(&target);
    let transform = transform_cow(&target);

    let (left, top, right, bottom) = if matches!(target.position, None | Some(PositionMode::Static))
        && target.left.is_none()
        && target.top.is_none()
        && target.right.is_none()
        && target.bottom.is_none()
    {
        (
            Cow::Borrowed("auto"),
            Cow::Borrowed("auto"),
            Cow::Borrowed("auto"),
            Cow::Borrowed("auto"),
        )
    } else {
        let (cb_uz, cb_block_uz, placed_uz, sticky_port_uz) = match &layout_refs {
            Some(lr) => match s.position {
                Some(PositionMode::Relative) => {
                    let cb = if side_needs_cb(&s.left) || side_needs_cb(&s.right) {
                        cb_inline_for(dom, lr.rects, lr.styles, nid, 8).map(|v| v * inv_z)
                    } else {
                        None
                    };
                    let cb_block = if side_needs_cb(&s.top) || side_needs_cb(&s.bottom) {
                        cssom_value::content_block_for(dom, lr.rects, lr.styles, nid, 8)
                            .map(|v| v * inv_z)
                    } else {
                        None
                    };
                    (cb, cb_block, None, (vp.0 * inv_z, vp.1 * inv_z))
                }
                Some(PositionMode::Sticky) => {
                    let sp = super::super::layout_run::sticky_scrollport(
                        dom, lr.rects, lr.styles, nid, vp,
                    );
                    (None, None, None, (sp.0 * inv_z, sp.1 * inv_z))
                }
                Some(PositionMode::Absolute | PositionMode::Fixed) => {
                    let placed = cssom_value::placed_box_for(
                        dom,
                        lr.rects,
                        lr.styles,
                        lr.local_geom,
                        nid,
                        vp,
                    )
                    .map(|p| p.scale(inv_z));
                    (None, None, placed, (vp.0 * inv_z, vp.1 * inv_z))
                }
                _ => (None, None, None, (vp.0 * inv_z, vp.1 * inv_z)),
            },
            None => (None, None, None, (vp.0 * inv_z, vp.1 * inv_z)),
        };
        let used = cssom_value::used_geometry(
            &target,
            cb_uz,
            cb_block_uz,
            None,
            placed_uz.as_ref(),
            sticky_port_uz,
        );
        (
            if used.left == "auto" {
                Cow::Borrowed("auto")
            } else {
                Cow::Owned(used.left)
            },
            if used.top == "auto" {
                Cow::Borrowed("auto")
            } else {
                Cow::Owned(used.top)
            },
            if used.right == "auto" {
                Cow::Borrowed("auto")
            } else {
                Cow::Owned(used.right)
            },
            if used.bottom == "auto" {
                Cow::Borrowed("auto")
            } else {
                Cow::Owned(used.bottom)
            },
        )
    };

    // Match `resolve_single_extra_prop` for `width`/`height` in `style_only` mode:
    // only non-auto specified widths/heights on boxless or non-replaced inline
    // elements differ from the `"auto"` fallback.
    let w_is_auto =
        matches!(target.width, None | Some(Length::Auto)) && target.width_expr.is_none();
    let h_is_auto = matches!(target.height, None | Some(Length::Auto));
    let (width, height) = if w_is_auto && h_is_auto {
        (Cow::Borrowed("auto"), Cow::Borrowed("auto"))
    } else {
        let tag = cssom_ua_tag(dom, nid);
        let non_replaced_inline = target.display == Some(Display::Inline)
            && !target.display_contents
            && !target.display_inline_flex
            && !target.display_inline_grid
            && !target.display_inline_table
            && !is_replaced_tag(tag);
        let emit_specified =
            non_replaced_inline || !element_has_box_fast(dom, nid, s, style_display);
        if emit_specified {
            (
                spell_dim_cow(&target.width, target.width_expr.as_deref()),
                spell_dim_cow(&target.height, None),
            )
        } else {
            (Cow::Borrowed("auto"), Cow::Borrowed("auto"))
        }
    };

    [
        opacity, color, bg, transform, left, top, right, bottom, width, height,
    ]
}

#[allow(clippy::too_many_arguments)] // Internal transition snapshot helper takes borrowed state, DOM, style, viewport, and optional layout refs.
fn snap_from_style_ref<F>(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    s: &diting_css::ComputedStyle,
    vp: (f32, f32),
    need_snap: bool,
    require_duration: bool,
    layout_refs: Option<LayoutRefs<'_>>,
    style_display: F,
) -> TransitionStyleSnap
where
    F: FnMut(NodeId) -> Option<Option<Display>>,
{
    let has_pos = has_positive_transition_duration(s);
    if !need_snap || (require_duration && !has_pos) {
        return TransitionStyleSnap {
            has_positive_duration: has_pos,
            values: None,
        };
    }
    let values = extract_10_props(gs, dom, nid, s, vp, layout_refs, style_display);
    TransitionStyleSnap {
        has_positive_duration: has_pos,
        values: Some(values),
    }
}

#[inline]
fn iframe_snap_no_layout(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    styles: SharedStylesRef<'_>,
    vp: (f32, f32),
    need_snap: bool,
    require_duration: bool,
) -> Option<TransitionStyleSnap> {
    let s = styles.get(&nid)?;
    Some(snap_from_style_ref(
        gs,
        dom,
        nid,
        s,
        vp,
        need_snap,
        require_duration,
        None,
        |id| styles.get(&id).map(|st| st.display),
    ))
}

pub(crate) fn computed_style_transition_snap_impl(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    iframe_vp: Option<(f32, f32, bool)>,
    need_snap: bool,
    require_duration: bool,
) -> Option<TransitionStyleSnap> {
    let is_iframe_node = iframe_vp.is_some() && !dom.is_connected(nid);
    if is_iframe_node {
        let tree_root = super::super::layout_run::incremental::subtree_doc_root(dom, nid);
        if tree_root != dom.document() {
            let (vw, vh, no_scroll) = iframe_vp.unwrap_or((300.0, 150.0, false));
            let warm_layout = super::super::layout_run::has_warm_iframe_layout_shared(
                gs, dom, tree_root, vw, vh, no_scroll,
            );
            if warm_layout {
                enum IframeStep {
                    Done(TransitionStyleSnap),
                    NeedLayoutSlice(
                        std::collections::HashMap<NodeId, [f32; 4]>,
                        diting_layout::SharedStyleMap,
                        std::collections::HashMap<NodeId, ([f32; 4], [f32; 6])>,
                    ),
                    Fallback,
                }
                let step = super::super::layout_run::with_iframe_layout_shared(
                    gs,
                    dom,
                    tree_root,
                    vw,
                    vh,
                    no_scroll,
                    |out, styles| {
                        let Some(s) = styles.get(&nid) else {
                            return IframeStep::Fallback;
                        };
                        let has_pos = has_positive_transition_duration(s);
                        if !need_snap || (require_duration && !has_pos) {
                            return IframeStep::Done(TransitionStyleSnap {
                                has_positive_duration: has_pos,
                                values: None,
                            });
                        }
                        if !insets_need_layout_refs(s) {
                            let values = extract_10_props(gs, dom, nid, s, (vw, vh), None, |id| {
                                styles.get(&id).map(|st| st.display)
                            });
                            return IframeStep::Done(TransitionStyleSnap {
                                has_positive_duration: has_pos,
                                values: Some(values),
                            });
                        }
                        if !out.rects.contains_key(&nid)
                            && super::super::dom_style::is_svg_descendant(dom, nid)
                        {
                            return IframeStep::Fallback;
                        }
                        let (rects, s_map, local_geom) =
                            super::super::dom_style::collect_ancestor_cssom_slice(
                                dom,
                                tree_root,
                                nid,
                                Some(&out.rects),
                                styles,
                                Some(&out.local_geom),
                            );
                        IframeStep::NeedLayoutSlice(rects, s_map, local_geom)
                    },
                );
                match step {
                    Some(IframeStep::Done(snap)) => return Some(snap),
                    Some(IframeStep::NeedLayoutSlice(rects, styles, local_geom)) => {
                        let s = styles.get(&nid)?;
                        return Some(snap_from_style_ref(
                            gs,
                            dom,
                            nid,
                            s,
                            (vw, vh),
                            need_snap,
                            require_duration,
                            Some(LayoutRefs {
                                rects: &rects,
                                styles: &styles,
                                local_geom: &local_geom,
                            }),
                            |id| styles.get(&id).map(|st| st.display),
                        ));
                    }
                    Some(IframeStep::Fallback) | None => {}
                }
            } else if let Some(res) = super::super::layout_run::with_iframe_styles_shared(
                gs,
                dom,
                tree_root,
                vw,
                vh,
                no_scroll,
                |styles| {
                    iframe_snap_no_layout(
                        gs,
                        dom,
                        nid,
                        styles,
                        (vw, vh),
                        need_snap,
                        require_duration,
                    )
                },
            ) {
                return res;
            }
            if let Some(run) = super::super::layout_run::cached_iframe_layout_run(
                gs, dom, tree_root, vw, vh, no_scroll,
            ) {
                let (rects, _, styles, _, local_geom, _, _) = &*run;
                let s = styles.get(&nid)?;
                return Some(snap_from_style_ref(
                    gs,
                    dom,
                    nid,
                    s,
                    (vw, vh),
                    need_snap,
                    require_duration,
                    Some(LayoutRefs {
                        rects,
                        styles,
                        local_geom,
                    }),
                    |id| styles.get(&id).map(|st| st.display),
                ));
            }
            let styles = super::super::layout_run::iframe_styles_only(gs, dom, tree_root, vw, vh);
            let s = styles.get(&nid)?;
            return Some(snap_from_style_ref(
                gs,
                dom,
                nid,
                s,
                (vw, vh),
                need_snap,
                require_duration,
                None,
                |id| styles.get(&id).map(|st| st.display),
            ));
        }
    }

    let vp = gs.viewport;
    let epoch = ensure_computed_style_caches(gs, dom, nid, dom.layout_epoch(), true);
    if gs.layout_policy.uses_real_layout() {
        let guard = gs.layout_cache.borrow();
        if let Some((e, r)) = guard.as_ref()
            && *e == epoch
        {
            let (rects, _, styles, _, local_geom, _, _) = r;
            if let Some(s) = styles.get(&nid) {
                return Some(snap_from_style_ref(
                    gs,
                    dom,
                    nid,
                    s,
                    vp,
                    need_snap,
                    require_duration,
                    Some(LayoutRefs {
                        rects,
                        styles,
                        local_geom,
                    }),
                    |id| styles.get(&id).map(|st| st.display),
                ));
            }
        }
        drop(guard);
    }
    let guard = gs.style_cache.borrow();
    if let Some((e, styles)) = guard.as_ref()
        && *e == epoch
        && let Some(s) = styles.get(&nid)
    {
        return Some(snap_from_style_ref(
            gs,
            dom,
            nid,
            s,
            vp,
            need_snap,
            require_duration,
            None,
            |id| styles.get(&id).map(|st| st.display),
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::JsRuntime;
    use diting_webidl::layout_host::IframeVpLookup;

    fn find_el_by_id_anywhere(dom: &DomTree, want_id: &str) -> NodeId {
        let rv = dom.read_view();
        for slot in 0..rv.node_slot_count() {
            if let Some(id) = dom.live_node_id_at_slot(slot)
                && rv
                    .get(id)
                    .is_some_and(|n| n.get_attribute("id") == Some(want_id))
            {
                return id;
            }
        }
        panic!("element with id={want_id} not found in DomTree");
    }

    #[test]
    fn computed_style_transition_snap_matches_computed_style_prop_main_and_iframe() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            r#"<!DOCTYPE html><html><body style="margin:0">
                <style>
                    #m-static { opacity: 0.5; color: rgb(10, 20, 30); background-color: rgb(40, 50, 60); transform: translate(12px, 34px); transition: opacity 0.25s; }
                    #m-abs { position: absolute; left: 15px; top: 25px; width: 80px; height: 40px; }
                    #m-none { display: none; width: 123px; height: 45px; }
                </style>
                <div id="m-static"></div>
                <div id="m-abs"></div>
                <div id="m-none"></div>
                <iframe id="f" style="width:400px;height:300px;border:0"></iframe>
            </body></html>"#,
        ));
        rt.set_url("http://example.com/trans-snap");
        rt.evaluate(
            r#"
            const f = document.getElementById('f');
            const d = f.contentDocument;
            d.head.innerHTML = `<style>
                #i-static { opacity: 0.75; color: rgb(1, 2, 3); background-color: rgb(4, 5, 6); transition: color 0.5s; }
                #i-rel { position: relative; left: 10px; top: 20px; }
                #i-inline { display: inline; width: 99px; height: 33px; }
            </style>`;
            d.body.innerHTML = `<div id="i-static"></div><div id="i-rel"></div><span id="i-inline">x</span>`;
            getComputedStyle(document.getElementById('m-static')).opacity;
            f.contentWindow.getComputedStyle(d.getElementById('i-static')).opacity;
            d.getElementById('i-rel').offsetWidth;
            "#,
        )
        .unwrap();

        let watched = [
            ("opacity", "1"),
            ("color", "rgb(0, 0, 0)"),
            ("background-color", "rgba(0, 0, 0, 0)"),
            ("transform", "none"),
            ("left", "auto"),
            ("top", "auto"),
            ("right", "auto"),
            ("bottom", "auto"),
            ("width", "auto"),
            ("height", "auto"),
        ];

        rt.with_state(|gs| {
            let dom = gs.dom.as_ref().unwrap();
            for (id_str, expect_pos_dur) in
                [("m-static", true), ("m-abs", false), ("m-none", false)]
            {
                let nid = dom.get_element_by_id(id_str).unwrap();
                let dur_only =
                    computed_style_transition_snap_impl(gs, dom, nid, None, false, false).unwrap();
                assert_eq!(dur_only.has_positive_duration, expect_pos_dur, "{id_str}");
                assert!(dur_only.values.is_none());

                let req_dur =
                    computed_style_transition_snap_impl(gs, dom, nid, None, true, true).unwrap();
                assert_eq!(req_dur.values.is_some(), expect_pos_dur, "{id_str}");

                let full =
                    computed_style_transition_snap_impl(gs, dom, nid, None, true, false).unwrap();
                let vals = full.values.unwrap();
                for (i, (prop, def)) in watched.iter().enumerate() {
                    let single = super::super::computed_style_prop_str(
                        gs,
                        dom,
                        nid,
                        &format!("{prop}|style_only"),
                    );
                    let expected = if single.is_empty() {
                        *def
                    } else {
                        single.as_str()
                    };
                    assert_eq!(vals[i].as_ref(), expected, "{id_str}.{prop}");
                }
            }

            let ivp = Some((400.0f32, 300.0f32, false));
            for (id_str, expect_pos_dur) in
                [("i-static", true), ("i-rel", false), ("i-inline", false)]
            {
                let nid = find_el_by_id_anywhere(dom, id_str);
                let dur_only =
                    computed_style_transition_snap_impl(gs, dom, nid, ivp, false, false).unwrap();
                assert_eq!(dur_only.has_positive_duration, expect_pos_dur, "{id_str}");
                assert!(dur_only.values.is_none());

                let full =
                    computed_style_transition_snap_impl(gs, dom, nid, ivp, true, false).unwrap();
                assert_eq!(full.has_positive_duration, expect_pos_dur);
                let vals = full.values.unwrap();
                for (i, (prop, def)) in watched.iter().enumerate() {
                    let single = super::super::computed_style_prop_str(
                        gs,
                        dom,
                        nid,
                        &format!("{prop}|vp=400,300|style_only"),
                    );
                    let expected = if single.is_empty() {
                        *def
                    } else {
                        single.as_str()
                    };
                    assert_eq!(vals[i].as_ref(), expected, "iframe {id_str}.{prop}");
                }
            }
        });
    }

    #[test]
    fn iframe_vp_cache_survives_iframe_dom_and_canvas_draws_invalidates_on_main_doc() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            r#"<!DOCTYPE html><html><body style="margin:0">
                <div id="host-box" style="width:100px;height:50px"></div>
                <iframe id="f" style="width:420px;height:280px;border:0"></iframe>
            </body></html>"#,
        ));
        rt.set_url("http://example.com/iframe-vp-cache");
        rt.evaluate(
            r#"(() => {
                const f = document.getElementById('f');
                const d = f.contentDocument;
                d.body.innerHTML = '<div id="box" style="width:80px;height:40px"></div><canvas id="c" width="50" height="50"></canvas>';
                const box = d.getElementById('box');
                const _w = box.offsetWidth;
            })()"#,
        )
        .unwrap();

        let child_nid = rt.with_state(|gs| find_el_by_id_anywhere(gs.dom.as_ref().unwrap(), "box"));

        rt.with_state(|gs| {
            let dom = gs.dom.as_ref().unwrap();
            assert!(matches!(
                super::super::super::layout_run::iframe_run::lookup_iframe_viewport(
                    gs,
                    dom,
                    child_nid
                ),
                IframeVpLookup::CachedIframe { w, h, .. }
                    if (w - 420.0).abs() < 1.0 && (h - 280.0).abs() < 1.0
            ));
        });

        rt.evaluate(
            r#"(() => {
                const d = document.getElementById('f').contentDocument;
                const p = d.createElement('p');
                p.textContent = 'mutated inside iframe';
                d.body.appendChild(p);
                const ctx = d.getElementById('c').getContext('2d');
                ctx.fillStyle = 'red';
                ctx.fillRect(0, 0, 20, 20);
            })()"#,
        )
        .unwrap();
        rt.with_state(|gs| {
            gs.drop_canvas_paint(false);
            let dom = gs.dom.as_ref().unwrap();
            assert!(
                matches!(
                    super::super::super::layout_run::iframe_run::lookup_iframe_viewport(
                        gs,
                        dom,
                        child_nid
                    ),
                    IframeVpLookup::CachedIframe { w, h, .. }
                        if (w - 420.0).abs() < 1.0 && (h - 280.0).abs() < 1.0
                ),
                "iframe DOM mutations and canvas draws must NOT invalidate lookup_iframe_viewport"
            );
        });

        rt.evaluate("document.getElementById('f').style.width = '500px';")
            .unwrap();
        rt.with_state(|gs| {
            let dom = gs.dom.as_ref().unwrap();
            assert!(
                matches!(
                    super::super::super::layout_run::iframe_run::lookup_iframe_viewport(
                        gs, dom, child_nid
                    ),
                    IframeVpLookup::UncachedSubtree { .. }
                ),
                "main-document layout mutation MUST invalidate lookup_iframe_viewport"
            );
        });
    }

    #[test]
    fn live_nodelist_len_iframe_collections_fragment_scroll_and_megamorphic_node_type() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            r#"<!DOCTYPE html><html><body>
                <div id="top-a" name="item"></div>
                <label for="inp1">L1</label>
                <label><input id="inp1" type="checkbox"></label>
                <iframe id="f" style="width:400px;height:300px;border:0"></iframe>
            </body></html>"#,
        ));
        rt.set_url("http://example.com/nl-fast");
        let res = rt
            .evaluate(
                r#"JSON.stringify((() => {
                    const f = document.getElementById('f');
                    const d = f.contentDocument;
                    d.body.innerHTML =
                        '<div id="sec" name="alpha"></div>' +
                        '<a name="beta"></a>' +
                        '<label for="cb1">A</label><label><input id="cb1" type="checkbox"></label>' +
                        '<span class="cls">1</span><span class="cls">2</span>';

                    const byNameMiss = d.getElementsByName('/active');
                    const byNameHit = d.getElementsByName('alpha');
                    const nMiss0 = byNameMiss.length;
                    const nHit0 = byNameHit.length;
                    const extra = d.createElement('input');
                    extra.setAttribute('name', 'alpha');
                    d.body.appendChild(extra);
                    const nHit1 = byNameHit.length;
                    const item1 = byNameHit.item(1) === extra;

                    const mainLabels = document.getElementById('inp1').labels;
                    const iframeLabels = d.getElementById('cb1').labels;
                    const ml0 = mainLabels.length;
                    const il0 = iframeLabels.length;
                    const extraLbl = d.createElement('label');
                    extraLbl.setAttribute('for', 'cb1');
                    d.body.appendChild(extraLbl);
                    const il1 = iframeLabels.length;

                    const docChildrenLen = d.childNodes.length;
                    const htmlTagLen = d.getElementsByTagName('html').length;
                    const clsLen = d.getElementsByClassName('cls').length;

                    let sivCount = 0;
                    const sec = d.getElementById('sec');
                    sec.scrollIntoView = () => { sivCount += 1; };
                    f.contentWindow.location.hash = '#/active';
                    f.contentWindow.location.hash = '#sec';
                    f.contentWindow.location.hash = '#beta';

                    const nodes = [
                        d.createElement('div'),
                        d.createElement('span'),
                        d.createElement('li'),
                        d.createElement('input'),
                        d.createElement('a'),
                        d.createTextNode('hi'),
                        d.createComment('c'),
                        d.createDocumentFragment(),
                        document.getElementById('top-a'),
                        sec,
                    ];
                    const readNt = (n) => n.nodeType;
                    const readConn = (n) => n.isConnected;
                    const readNv = (n) => n.nodeValue;
                    const readFc = (n) => n.firstChild;
                    let ntSum = 0;
                    let connCount = 0;
                    for (let iter = 0; iter < 50; iter++) {
                        for (const n of nodes) {
                            ntSum += readNt(n);
                            if (readConn(n)) connCount++;
                            readNv(n);
                            readFc(n);
                        }
                    }
                    const protoNt = Object.create(Text.prototype).nodeType;

                    return {
                        nMiss0, nHit0, nHit1, item1,
                        ml0, il0, il1,
                        docChildrenLen, htmlTagLen, clsLen,
                        sivCount,
                        ntSum, connCount, protoNt,
                    };
                })())"#,
            )
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(res.as_str().unwrap()).unwrap();
        assert_eq!(v["nMiss0"], 0);
        assert_eq!(v["nHit0"], 1);
        assert_eq!(v["nHit1"], 2);
        assert_eq!(v["item1"], true);
        assert_eq!(v["ml0"], 2);
        assert_eq!(v["il0"], 2);
        assert_eq!(v["il1"], 3);
        assert!(v["docChildrenLen"].as_u64().unwrap() >= 1);
        assert_eq!(v["htmlTagLen"], 1);
        assert_eq!(v["clsLen"], 2);
        assert_eq!(v["sivCount"], 1);
        assert_eq!(v["ntSum"], 1450);
        assert_eq!(v["connCount"], 100);
        assert_eq!(v["protoNt"], 3);
    }
}
