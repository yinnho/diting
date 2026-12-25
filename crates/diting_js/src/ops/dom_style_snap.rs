//! Computed-style and `innerText` style JSON snapshots.
//! Split out of `dom_style.rs` (god-file ratchet) and extended with `var()`
//! substitution for unmodeled CSS properties (`background-attachment`,
//! `perspective-origin`, shorthands, etc.).

#[cfg(feature = "screenshot")]
mod unmodeled_var;

#[cfg(feature = "screenshot")]
use std::borrow::Cow;
#[cfg(feature = "screenshot")]
use std::collections::{HashMap, HashSet};
#[cfg(all(test, feature = "screenshot"))]
use std::sync::Arc;

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};

#[cfg(all(test, feature = "screenshot"))]
use self::unmodeled_var::push_json_kv;
#[cfg(feature = "screenshot")]
use self::unmodeled_var::{cond_prop_bit, populate_unmodeled_var_props};
#[cfg(feature = "screenshot")]
use super::cssom_value::{self, cb_inline_for, computed_style_value};
#[cfg(feature = "screenshot")]
use super::layout_run::{ensure_layout_run_needed, ensure_styles_needed};
#[cfg(all(test, feature = "screenshot"))]
use super::state::CachedUnmodeledVarRule;
#[cfg(feature = "screenshot")]
use super::JsState;

#[cfg(all(test, feature = "screenshot"))]
fn cached_unmodeled_var_rules(gs: &JsState) -> Option<Arc<Vec<CachedUnmodeledVarRule>>> {
    unmodeled_var::cached_unmodeled_var_rules_with_key(gs).map(|(_, arc)| arc)
}

#[cfg(feature = "screenshot")]
fn cssom_ua_tag(dom: &DomTree, nid: NodeId) -> Option<&'static str> {
    dom.with_node(nid, |n| {
        let local = n.as_element()?.local.as_str();
        Some(if local.eq_ignore_ascii_case("table") {
            "table"
        } else if local.eq_ignore_ascii_case("tr") {
            "tr"
        } else if local.eq_ignore_ascii_case("td") {
            "td"
        } else if local.eq_ignore_ascii_case("th") {
            "th"
        } else if local.eq_ignore_ascii_case("thead") {
            "thead"
        } else if local.eq_ignore_ascii_case("tbody") {
            "tbody"
        } else if local.eq_ignore_ascii_case("tfoot") {
            "tfoot"
        } else if local.eq_ignore_ascii_case("col") {
            "col"
        } else if local.eq_ignore_ascii_case("colgroup") {
            "colgroup"
        } else if local.eq_ignore_ascii_case("caption") {
            "caption"
        } else if local.eq_ignore_ascii_case("li") {
            "li"
        } else {
            return None;
        })
    })
    .flatten()
}

#[cfg(feature = "screenshot")]
#[inline]
fn side_needs_cb(l: &Option<diting_css::Length>) -> bool {
    matches!(
        l,
        Some(diting_css::Length::Percent(_) | diting_css::Length::Calc { .. })
    )
}

#[cfg(feature = "screenshot")]
#[inline]
fn style_needs_cb_inline(s: &diting_css::ComputedStyle) -> bool {
    side_needs_cb(&s.padding.top)
        || side_needs_cb(&s.padding.right)
        || side_needs_cb(&s.padding.bottom)
        || side_needs_cb(&s.padding.left)
        || side_needs_cb(&s.margin.top)
        || side_needs_cb(&s.margin.right)
        || side_needs_cb(&s.margin.bottom)
        || side_needs_cb(&s.margin.left)
}

#[cfg(all(test, feature = "screenshot"))]
fn parse_pseudo_and_vp(arg2: &str) -> (u8, Option<&str>) {
    let (pseudo_kind, _, vp_override, _) = parse_pseudo_vp_and_mode(arg2);
    (pseudo_kind, vp_override)
}

#[cfg(feature = "screenshot")]
fn parse_pseudo_vp_and_mode(arg2: &str) -> (u8, &str, Option<&str>, bool) {
    let (rest, style_only) = match arg2.strip_suffix("|style_only") {
        Some(r) => (r, true),
        None => (arg2, false),
    };
    let (pseudo_raw, vp_override) = match rest.split_once("|vp=") {
        Some((p, vp)) => (p.trim(), Some(vp)),
        None => (rest.trim(), None),
    };
    let pseudo_kind = match pseudo_raw.to_ascii_lowercase().as_str() {
        "" => 0u8,
        "::before" | ":before" => 1,
        "::after" | ":after" => 2,
        "::first-letter" | ":first-letter" => 4,
        "::first-line" | ":first-line" => 5,
        _ => 3,
    };
    (pseudo_kind, pseudo_raw, vp_override, style_only)
}

#[cfg(feature = "screenshot")]
fn is_iframe_subtree(dom: &DomTree, nid: NodeId, vp_override: Option<&str>) -> (NodeId, bool) {
    if vp_override.is_none() {
        return (nid, false);
    }
    let mut tree_root = nid;
    while let Some(p) = dom.with_node(tree_root, |n| n.parent).flatten() {
        tree_root = p;
    }
    // Shadow-DOM nodes stop at their ShadowRoot (`parent == None`) even though
    // `dom.is_connected(nid)` is true — only treat orphan iframe subtrees (which
    // also pass `|vp=w,h` from `computed_style_d1q.rs`) as iframe nodes.
    let is_iframe = !dom.is_connected(nid) && tree_root != dom.document();
    (tree_root, is_iframe)
}

#[cfg(feature = "screenshot")]
fn resolve_custom_prop_value(
    custom: &diting_css::CustomProps,
    prop: &str,
    fctx: &diting_css::FontCtx,
    is_iframe_node: bool,
) -> Option<String> {
    if let Some(v) = custom.get(prop) {
        return Some(v.clone());
    }
    if !is_iframe_node {
        return diting_css::props::initial_with_fonts(prop, fctx);
    }
    None
}

#[cfg(feature = "screenshot")]
fn borrow_custom_and_font(
    s: &diting_css::ComputedStyle,
    pseudo_kind: u8,
) -> (Option<&diting_css::CustomProps>, Option<f32>) {
    match pseudo_kind {
        1 => match s.pseudos.as_ref().and_then(|p| p.before.as_ref()) {
            Some(ps) => (Some(&ps.custom), ps.font_size),
            None => (None, None),
        },
        2 => match s.pseudos.as_ref().and_then(|p| p.after.as_ref()) {
            Some(ps) => (Some(&ps.custom), ps.font_size),
            None => (None, None),
        },
        0 => (Some(&s.custom), s.font_size),
        _ => (None, None),
    }
}

#[cfg(feature = "screenshot")]
fn font_ctx_for(
    s: &diting_css::ComputedStyle,
    font_size: Option<f32>,
    viewport: (f32, f32),
) -> diting_css::FontCtx {
    let z = if s.zoom_accum.is_finite() && s.zoom_accum > 0.0 {
        s.zoom_accum
    } else {
        1.0
    };
    let inv_z = if (z - 1.0).abs() > 1e-6 { 1.0 / z } else { 1.0 };
    diting_css::FontCtx {
        own: font_size.map_or(16.0, |fs| fs * inv_z),
        root: 16.0,
        viewport_w: viewport.0,
        viewport_h: viewport.1,
    }
}

#[cfg(feature = "screenshot")]
fn with_style_for_custom<R>(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    vp_override: Option<&str>,
    f: impl FnOnce(&diting_css::ComputedStyle, (f32, f32), bool) -> R,
) -> Option<R> {
    let (tree_root, is_iframe_node) = is_iframe_subtree(dom, nid, vp_override);
    if is_iframe_node {
        let (vw, vh) = vp_override
            .map(super::layout_run::parse_iframe_viewport)
            .unwrap_or((300.0, 150.0));
        let run = super::layout_run::iframe_layout_run(gs, dom, tree_root, vw, vh);
        let style = run.2.get(&nid)?;
        return Some(f(style, (vw, vh), true));
    }
    let epoch = dom.layout_epoch();
    ensure_styles_needed(gs, dom, epoch, Some(nid));
    let vp = gs.viewport;
    let layout_guard = gs.layout_cache.borrow();
    if let Some((e, run)) = layout_guard.as_ref() {
        if *e == epoch {
            if let Some(s) = run.2.get(&nid) {
                return Some(f(s, vp, false));
            }
        }
    }
    drop(layout_guard);
    let style_guard = gs.style_cache.borrow();
    if let Some((e, styles)) = style_guard.as_ref() {
        if *e == epoch {
            if let Some(s) = styles.get(&nid) {
                return Some(f(s, vp, false));
            }
        }
    }
    None
}

#[cfg(feature = "screenshot")]
fn enter_session_props(gs: &JsState, is_iframe_node: bool) -> diting_css::props::PropsScopeGuard {
    if is_iframe_node {
        return diting_css::props::PropsScopeGuard::enter(None, &[]);
    }
    let eff = gs.effective_props_snap.borrow();
    let sheet_guard = gs.sheet_parse_cache.borrow();
    let sheet_snap = eff
        .as_ref()
        .or_else(|| sheet_guard.as_ref().map(|(_, p)| &p.3));
    let reg_guard = gs.registered_props.borrow();
    diting_css::props::PropsScopeGuard::enter(sheet_snap, &reg_guard)
}

#[cfg(feature = "screenshot")]
fn custom_prop_lookup_parts(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    pseudo_kind: u8,
    vp_override: Option<&str>,
    prop: &str,
) -> String {
    with_style_for_custom(gs, dom, nid, vp_override, |s, vp, is_iframe_node| {
        let (custom, font_size) = borrow_custom_and_font(s, pseudo_kind);
        if let Some(v) = custom.and_then(|c| c.get(prop)) {
            return v.clone();
        }
        if is_iframe_node {
            return String::new();
        }
        let fctx = font_ctx_for(s, font_size, vp);
        super::dom_style::lookup_registered_initial(gs, prop, &fctx)
    })
    .unwrap_or_default()
}

#[cfg(all(test, feature = "screenshot"))]
fn custom_prop_lookup(gs: &JsState, dom: &DomTree, nid: NodeId, arg2: &str, prop: &str) -> String {
    let (pseudo_kind, vp_override) = parse_pseudo_and_vp(arg2);
    custom_prop_lookup_parts(gs, dom, nid, pseudo_kind, vp_override, prop)
}

#[cfg(all(test, feature = "screenshot"))]
fn custom_props_all_json(gs: &JsState, dom: &DomTree, nid: NodeId, arg2: &str) -> String {
    let (pseudo_kind, vp_override) = parse_pseudo_and_vp(arg2);
    with_style_for_custom(gs, dom, nid, vp_override, |s, vp, is_iframe_node| {
        let (custom_opt, font_size) = borrow_custom_and_font(s, pseudo_kind);
        let cap = custom_opt.map_or(32, |c| c.len() * 32 + 32);
        let mut out = String::with_capacity(cap);
        out.push('{');
        let mut first = true;
        if let Some(custom) = custom_opt {
            for (k, v) in custom.iter() {
                push_json_kv(&mut out, &mut first, k, v);
            }
        }
        if !is_iframe_node {
            let fctx = font_ctx_for(s, font_size, vp);
            let _guard = enter_session_props(gs, false);
            let empty_custom;
            let custom_ref = match custom_opt {
                Some(c) => c,
                None => {
                    empty_custom = diting_css::CustomProps::new();
                    &empty_custom
                }
            };
            for (k, v) in diting_css::props::missing_initials_with_fonts(custom_ref, &fctx) {
                push_json_kv(&mut out, &mut first, &k, &v);
            }
        }
        out.push('}');
        out
    })
    .unwrap_or_else(|| "{}".to_string())
}

#[cfg(feature = "screenshot")]
struct LayoutInputs {
    cb: Option<f32>,
    cb_block: Option<f32>,
    origin_box: Option<(f32, f32)>,
    placed: Option<cssom_value::PlacedBox>,
    sticky_port: (f32, f32),
    extras: cssom_value::ResolvedExtras,
    pseudo_host_cb: Option<(f32, f32)>,
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn compute_layout_inputs(
    dom: &DomTree,
    rects: &HashMap<NodeId, [f32; 4]>,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    local_geom: &HashMap<NodeId, ([f32; 4], [f32; 6])>,
    nid: NodeId,
    s: &diting_css::ComputedStyle,
    pseudo_kind: u8,
    vp: (f32, f32),
) -> LayoutInputs {
    use diting_css::PositionMode;
    let target_ref = match pseudo_kind {
        0 => Some(s),
        1 => s.pseudos.as_ref().and_then(|p| p.before.as_ref()),
        2 => s.pseudos.as_ref().and_then(|p| p.after.as_ref()),
        _ => None,
    };
    let is_rel = pseudo_kind == 0 && s.position == Some(PositionMode::Relative);
    let need_cb_inline = target_ref.is_some_and(style_needs_cb_inline)
        || (is_rel && (side_needs_cb(&s.left) || side_needs_cb(&s.right)));
    let cb = if need_cb_inline {
        cb_inline_for(dom, rects, styles, nid, 8)
    } else {
        None
    };
    let cb_block = if is_rel && (side_needs_cb(&s.top) || side_needs_cb(&s.bottom)) {
        cssom_value::content_block_for(dom, rects, styles, nid, 8)
    } else {
        None
    };
    let sticky_port = if pseudo_kind == 0 && s.position == Some(PositionMode::Sticky) {
        super::layout_run::sticky_scrollport(dom, rects, styles, nid, vp)
    } else {
        vp
    };
    let origin_box = if pseudo_kind == 0 {
        local_geom.get(&nid).map(|(b, _)| (b[2], b[3]))
    } else {
        None
    };
    let placed = if pseudo_kind == 0
        && matches!(
            s.position,
            Some(PositionMode::Absolute | PositionMode::Fixed)
        ) {
        cssom_value::placed_box_for(dom, rects, styles, local_geom, nid, vp)
    } else {
        None
    };
    let extras = cssom_value::compute_resolved_extras(
        dom,
        rects,
        styles,
        local_geom,
        nid,
        s,
        pseudo_kind,
        placed.as_ref(),
    );
    let pseudo_host_cb = if matches!(pseudo_kind, 1 | 2) {
        super::cssom_used::host_content_box_for_pseudo(dom, rects, styles, nid)
    } else {
        None
    };
    LayoutInputs {
        cb,
        cb_block,
        origin_box,
        placed,
        sticky_port,
        extras,
        pseudo_host_cb,
    }
}

#[cfg(feature = "screenshot")]
fn ensure_computed_style_caches(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    epoch: u64,
    style_only: bool,
) {
    let mut use_layout = !style_only;
    if gs.layout_policy.uses_real_layout() {
        let layout_fresh = gs
            .layout_cache
            .borrow()
            .as_ref()
            .is_some_and(|(e, _)| *e == epoch)
            && !gs.layout_burst_borrowed.get();
        if style_only && !layout_fresh {
            ensure_styles_needed(gs, dom, epoch, Some(nid));
            // `@container` rules can alter non-layout properties (`color`,
            // `display`, ...) for descendants of a `container-type != normal`
            // ancestor. Upgrade to layout ONLY when the parsed stylesheet
            // actually has `@container` rules and `nid` has a container ancestor.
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
                        let mut cur = super::layout_run::flat_parent(dom, nid);
                        while let Some(anc) = cur {
                            if styles.get(&anc).is_some_and(|cs| {
                                cs.container_type != diting_css::ContainerType::Normal
                            }) {
                                return true;
                            }
                            cur = super::layout_run::flat_parent(dom, anc);
                        }
                        false
                    })
                };
                if inside_container {
                    use_layout = true;
                }
            }
        }
        if layout_fresh || use_layout {
            ensure_layout_run_needed(gs, dom, epoch, Some(nid));
        }
    } else {
        ensure_styles_needed(gs, dom, epoch, Some(nid));
    }
}

#[cfg(feature = "screenshot")]
fn select_target_style<'a>(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    s: &'a diting_css::ComputedStyle,
    pseudo_kind: u8,
    pseudo_raw: &str,
    viewport: (f32, f32),
) -> (Cow<'a, diting_css::ComputedStyle>, f32, bool, f32) {
    let z = if s.zoom_accum.is_finite() && s.zoom_accum > 0.0 {
        s.zoom_accum
    } else {
        1.0
    };
    let has_zoom = (z - 1.0).abs() > 1e-6;
    let inv_z = if has_zoom { 1.0 / z } else { 1.0 };
    let mut target: Cow<'a, diting_css::ComputedStyle> = match pseudo_kind {
        0 => Cow::Borrowed(s),
        1 => match s.pseudos.as_ref().and_then(|p| p.before.as_ref()) {
            Some(ps) => Cow::Borrowed(ps),
            None => {
                let mut ps = super::first_pseudo::resolve_first_pseudo_style(
                    gs, dom, nid, s, "::before", viewport,
                );
                super::first_pseudo::blockify_if_flex_or_grid_host(s, &mut ps);
                Cow::Owned(ps)
            }
        },
        2 => match s.pseudos.as_ref().and_then(|p| p.after.as_ref()) {
            Some(ps) => Cow::Borrowed(ps),
            None => {
                let mut ps = super::first_pseudo::resolve_first_pseudo_style(
                    gs, dom, nid, s, "::after", viewport,
                );
                super::first_pseudo::blockify_if_flex_or_grid_host(s, &mut ps);
                Cow::Owned(ps)
            }
        },
        3..=5 => Cow::Owned(super::first_pseudo::resolve_first_pseudo_style(
            gs, dom, nid, s, pseudo_raw, viewport,
        )),
        _ => Cow::Owned(diting_css::ComputedStyle::default()),
    };
    if matches!(pseudo_kind, 1 | 2) {
        let needs_blockify = (matches!(
            s.display,
            Some(diting_css::Display::Flex | diting_css::Display::Grid)
        ) || s.display_inline_flex
            || s.display_inline_grid)
            && !target.display_contents
            && target.display != Some(diting_css::Display::None)
            && matches!(
                target.display,
                None | Some(diting_css::Display::Inline | diting_css::Display::InlineBlock)
            );
        if needs_blockify {
            super::first_pseudo::blockify_if_flex_or_grid_host(s, target.to_mut());
        }
    }
    if has_zoom {
        diting_css::scale_computed_px(target.to_mut(), inv_z);
    }
    (target, z, has_zoom, inv_z)
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn collect_computed_style_entries(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    s: &diting_css::ComputedStyle,
    cssom_tag: Option<&'static str>,
    pseudo_kind: u8,
    pseudo_raw: &str,
    is_iframe_node: bool,
    _epoch: u64,
    viewport: (f32, f32),
    inputs: LayoutInputs,
) -> Vec<(String, String)> {
    let (target, z, has_zoom, inv_z) =
        select_target_style(gs, dom, nid, s, pseudo_kind, pseudo_raw, viewport);
    let tag = if pseudo_kind == 0 { cssom_tag } else { None };
    let cb_uz = inputs.cb.map(|v| v * inv_z);
    let cb_block_uz = inputs.cb_block.map(|v| v * inv_z);
    let origin_box_uz = inputs.origin_box.map(|(w, h)| (w * inv_z, h * inv_z));
    let placed_uz = inputs.placed.map(|p| p.scale(inv_z));
    let sticky_port_uz = (inputs.sticky_port.0 * inv_z, inputs.sticky_port.1 * inv_z);

    let used = (pseudo_kind == 0).then(|| {
        cssom_value::used_geometry(
            &target,
            cb_uz,
            cb_block_uz,
            origin_box_uz,
            placed_uz.as_ref(),
            sticky_port_uz,
        )
    });
    let struct_epoch = dom.structure_epoch();
    let grid_tracks = if pseudo_kind == 0 && target.display == Some(diting_css::Display::Grid) {
        gs.geometry_cache
            .borrow()
            .as_ref()
            .and_then(|(e, solved, _)| {
                (*e == struct_epoch)
                    .then(|| solved.used_grid_templates(nid))
                    .flatten()
            })
    } else {
        None
    };

    let mut out: Vec<(String, String)> =
        Vec::with_capacity(cssom_value::COMPUTED_STYLE_PROPS.len() + 8);
    let mut emitted_cond: u16 = 0;

    for &prop in cssom_value::COMPUTED_STYLE_PROPS {
        if pseudo_kind == 0 {
            if prop == "transform-origin" {
                if let Some(origin) = used.as_ref().and_then(|u| u.transform_origin.as_deref()) {
                    out.push((prop.to_string(), origin.to_string()));
                    continue;
                }
            } else if prop == "grid-template-rows" {
                if let Some((rows, _)) = grid_tracks.as_ref() {
                    out.push((prop.to_string(), rows.clone()));
                    continue;
                }
            } else if prop == "grid-template-columns" {
                if let Some((_, cols)) = grid_tracks.as_ref() {
                    out.push((prop.to_string(), cols.clone()));
                    continue;
                }
            }
        }
        if let Some(v) = computed_style_value(&target, prop, tag, cb_uz) {
            if let Some(bit) = cond_prop_bit(prop) {
                emitted_cond |= bit;
            }
            out.push((prop.to_string(), v));
        }
    }

    let pseudo_host_cb_uz = inputs.pseudo_host_cb.map(|(w, h)| (w * inv_z, h * inv_z));
    cssom_value::apply_resolved_extras_for_pseudo(
        &mut out,
        &target,
        tag,
        &inputs.extras,
        inv_z,
        pseudo_kind,
        pseudo_host_cb_uz,
    );
    if pseudo_kind == 0 && (dom.is_modal_dialog(nid) || dom.is_popover_open(nid)) {
        out.push(("overlay".to_string(), "auto".to_string()));
    }
    if pseudo_kind == 0 && has_zoom {
        out.push(("_zoom_accum".to_string(), z.to_string()));
    }

    if pseudo_kind == 0 {
        if let Some(tr) = target.transition.as_ref() {
            if tr.duration.max(0.0) + tr.delay > 0.0 {
                let fctx = diting_css::FontCtx {
                    own: target.font_size.unwrap_or(16.0),
                    root: 16.0,
                    viewport_w: viewport.0,
                    viewport_h: viewport.1,
                };
                match tr.property.as_deref() {
                    Some(p) if p.starts_with("--") => {
                        let _props_guard = enter_session_props(gs, is_iframe_node);
                        if let Some(v) =
                            resolve_custom_prop_value(&target.custom, p, &fctx, is_iframe_node)
                        {
                            out.push((p.to_string(), v));
                        }
                    }
                    None => {
                        let _props_guard = enter_session_props(gs, is_iframe_node);
                        let mut emitted_tr: HashSet<String> = HashSet::new();
                        for p in diting_css::props::registered_prop_names() {
                            if p.starts_with("--") {
                                if let Some(v) = resolve_custom_prop_value(
                                    &target.custom,
                                    &p,
                                    &fctx,
                                    is_iframe_node,
                                ) {
                                    if emitted_tr.insert(p.clone()) {
                                        out.push((p, v));
                                    }
                                }
                            }
                        }
                        if tr.behavior_allow_discrete && target.custom.len() <= 64 {
                            for (k, v) in target.custom.iter() {
                                if !emitted_tr.contains(k.as_str()) {
                                    out.push((k.clone(), v.clone()));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(used) = used {
            out.push(("left".to_string(), used.left));
            out.push(("top".to_string(), used.top));
            out.push(("right".to_string(), used.right));
            out.push(("bottom".to_string(), used.bottom));
        }
        populate_unmodeled_var_props(
            gs,
            dom,
            nid,
            &target.custom,
            is_iframe_node,
            emitted_cond,
            origin_box_uz,
            target.font_size.unwrap_or(16.0),
            viewport,
            &mut out,
        );
    }
    out
}

/// Cascaded computed values for one element as typed `(property, value)` pairs
/// (zero JSON serialization/parsing). Omits bulk inherited `--*` custom
/// properties (resolved lazily via `dom_custom_prop_for` / `dom_custom_props_all_for`).
#[cfg(feature = "screenshot")]
pub(super) fn computed_style_snapshot_entries(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    arg2: &str,
) -> Option<Vec<(String, String)>> {
    let (pseudo_kind, pseudo_raw, vp_override, style_only) = parse_pseudo_vp_and_mode(arg2);
    let cssom_tag = if pseudo_kind == 0 {
        cssom_ua_tag(dom, nid)
    } else {
        None
    };
    let (tree_root, is_iframe_node) = is_iframe_subtree(dom, nid, vp_override);
    let epoch = dom.layout_epoch();
    if is_iframe_node {
        let (vw, vh, no_scroll) = vp_override
            .map(super::layout_run::parse_iframe_viewport_opts)
            .unwrap_or((300.0, 150.0, false));
        let run = super::layout_run::iframe_layout_run_opts(gs, dom, tree_root, vw, vh, no_scroll);
        let (rects, _, styles, _, local_geom, _, _) = &*run;
        let s = styles.get(&nid)?;
        let inputs = compute_layout_inputs(
            dom,
            rects,
            styles,
            local_geom,
            nid,
            s,
            pseudo_kind,
            (vw, vh),
        );
        return Some(collect_computed_style_entries(
            gs,
            dom,
            nid,
            s,
            cssom_tag,
            pseudo_kind,
            pseudo_raw,
            true,
            epoch,
            (vw, vh),
            inputs,
        ));
    }

    let vp = gs.viewport;
    let effective_style_only = style_only && !matches!(pseudo_kind, 1 | 2);
    ensure_computed_style_caches(gs, dom, nid, epoch, effective_style_only);
    if gs.layout_policy.uses_real_layout() {
        let guard = gs.layout_cache.borrow();
        if let Some((e, r)) = guard.as_ref() {
            if *e == epoch {
                let (rects, _, styles, _, local_geom, _, _) = r;
                if let Some(s) = styles.get(&nid) {
                    let inputs = compute_layout_inputs(
                        dom,
                        rects,
                        styles,
                        local_geom,
                        nid,
                        s,
                        pseudo_kind,
                        vp,
                    );
                    return Some(collect_computed_style_entries(
                        gs,
                        dom,
                        nid,
                        s,
                        cssom_tag,
                        pseudo_kind,
                        pseudo_raw,
                        false,
                        epoch,
                        vp,
                        inputs,
                    ));
                }
            }
        }
        drop(guard);
    }
    let guard = gs.style_cache.borrow();
    if let Some((e, styles)) = guard.as_ref() {
        if *e == epoch {
            if let Some(s) = styles.get(&nid) {
                let extras =
                    cssom_value::compute_style_only_extras(dom, styles, nid, s, pseudo_kind);
                let inputs = LayoutInputs {
                    cb: None,
                    cb_block: None,
                    origin_box: None,
                    placed: None,
                    sticky_port: vp,
                    extras,
                    pseudo_host_cb: None,
                };
                return Some(collect_computed_style_entries(
                    gs,
                    dom,
                    nid,
                    s,
                    cssom_tag,
                    pseudo_kind,
                    pseudo_raw,
                    false,
                    epoch,
                    vp,
                    inputs,
                ));
            }
        }
    }
    None
}

#[cfg(all(test, feature = "screenshot"))]
fn computed_style_snapshot_json(gs: &JsState, dom: &DomTree, nid: NodeId, arg2: &str) -> String {
    let Some(entries) = computed_style_snapshot_entries(gs, dom, nid, arg2) else {
        return "null".into();
    };
    let mut out = String::with_capacity(4096);
    out.push('{');
    let mut first = true;
    for (k, v) in entries {
        push_json_kv(&mut out, &mut first, &k, &v);
    }
    out.push('}');
    out
}

/// Parse `computed_style_prop` `arg2`:
/// `"<prop>[|<pseudo>][|vp=<w>,<h>][|style_only]"`.
#[cfg(feature = "screenshot")]
fn parse_prop_arg2(arg2: &str) -> (&str, u8, &str, Option<&str>, bool) {
    let mut parts = arg2.split('|');
    let prop = parts.next().unwrap_or("").trim();
    let mut pseudo_kind = 0u8;
    let mut pseudo_raw = "";
    let mut vp_override = None;
    let mut style_only = false;
    for part in parts {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if p == "style_only" {
            style_only = true;
        } else if let Some(vp) = p.strip_prefix("vp=") {
            vp_override = Some(vp);
        } else {
            pseudo_raw = p;
            pseudo_kind = match p.to_ascii_lowercase().as_str() {
                "::before" | ":before" => 1,
                "::after" | ":after" => 2,
                "::first-letter" | ":first-letter" => 4,
                "::first-line" | ":first-line" => 5,
                _ => 3,
            };
        }
    }
    (prop, pseudo_kind, pseudo_raw, vp_override, style_only)
}

#[cfg(feature = "screenshot")]
struct LayoutRefs<'a> {
    rects: &'a HashMap<NodeId, [f32; 4]>,
    styles: &'a HashMap<NodeId, diting_css::ComputedStyle>,
    local_geom: &'a HashMap<NodeId, ([f32; 4], [f32; 6])>,
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn resolve_single_prop_from_style(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    prop: &str,
    s: &diting_css::ComputedStyle,
    pseudo_kind: u8,
    pseudo_raw: &str,
    _epoch: u64,
    vp: (f32, f32),
    layout_refs: Option<LayoutRefs<'_>>,
    style_map: Option<&HashMap<NodeId, diting_css::ComputedStyle>>,
) -> String {
    use diting_css::PositionMode;
    let (target, z, has_zoom, inv_z) =
        select_target_style(gs, dom, nid, s, pseudo_kind, pseudo_raw, vp);
    if prop == "_zoom_accum" {
        return if pseudo_kind == 0 && has_zoom {
            z.to_string()
        } else {
            String::new()
        };
    }
    if pseudo_kind == 0 {
        if prop == "overlay" {
            return if dom.is_modal_dialog(nid) || dom.is_popover_open(nid) {
                "auto".to_string()
            } else {
                "none".to_string()
            };
        }
        if prop == "transform-origin" {
            if let Some(lr) = &layout_refs {
                if let Some(origin_box) = lr
                    .local_geom
                    .get(&nid)
                    .map(|(b, _)| (b[2] * inv_z, b[3] * inv_z))
                {
                    let used = cssom_value::used_geometry(
                        &target,
                        None,
                        None,
                        Some(origin_box),
                        None,
                        (0.0, 0.0),
                    );
                    if let Some(origin) = used.transform_origin {
                        return origin;
                    }
                }
            }
        } else if matches!(prop, "left" | "top" | "right" | "bottom") {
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
                        let sp =
                            super::layout_run::sticky_scrollport(dom, lr.rects, lr.styles, nid, vp);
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
            return match prop {
                "left" => used.left,
                "top" => used.top,
                "right" => used.right,
                _ => used.bottom,
            };
        } else if matches!(prop, "grid-template-rows" | "grid-template-columns")
            && target.display == Some(diting_css::Display::Grid)
        {
            let struct_epoch = dom.structure_epoch();
            if let Some((rows, cols)) =
                gs.geometry_cache
                    .borrow()
                    .as_ref()
                    .and_then(|(e, solved, _)| {
                        (*e == struct_epoch)
                            .then(|| solved.used_grid_templates(nid))
                            .flatten()
                    })
            {
                return if prop == "grid-template-rows" {
                    rows
                } else {
                    cols
                };
            }
        }
    }

    let is_cb_prop = matches!(
        prop,
        "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-block-start"
            | "padding-block-end"
            | "padding-inline-start"
            | "padding-inline-end"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-block-start"
            | "margin-block-end"
            | "margin-inline-start"
            | "margin-inline-end"
    );
    let tag = if pseudo_kind == 0 && matches!(prop, "display" | "width" | "height") {
        cssom_ua_tag(dom, nid)
    } else {
        None
    };
    let all_styles = layout_refs.as_ref().map(|lr| lr.styles).or(style_map);
    if matches!(
        prop,
        "min-width"
            | "min-height"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "width"
            | "height"
    ) {
        if let Some(ov) = super::cssom_used::resolve_single_extra_prop(
            dom,
            layout_refs.as_ref().map(|lr| lr.rects),
            all_styles,
            layout_refs.as_ref().map(|lr| lr.local_geom),
            nid,
            s,
            &target,
            tag,
            pseudo_kind,
            vp,
            inv_z,
            prop,
        ) {
            return ov;
        }
    }
    let has_box = pseudo_kind != 0 || super::cssom_used::element_has_box(dom, all_styles, nid, s);
    let cb_uz = if has_box && is_cb_prop && style_needs_cb_inline(&target) {
        layout_refs
            .as_ref()
            .and_then(|lr| cb_inline_for(dom, lr.rects, lr.styles, nid, 8))
            .map(|v| v * inv_z)
    } else {
        None
    };
    computed_style_value(&target, prop, tag, cb_uz).unwrap_or_default()
}

/// Fast single-property computed-style lookup directly from `&ComputedStyle`
/// without building the 200-property JSON snapshot or running
/// `populate_unmodeled_var_props`.
///
/// Calling convention (`op_dom` command `"computed_style_prop"`):
/// - `arg1`: decimal `NodeId` raw string (same as `"computed_style"`).
/// - `arg2`: `"<prop_name>[|<pseudo>][|vp=<w>,<h>][|style_only]"`, e.g.
///   `"display"`, `"display|style_only"`, `"color|::before|style_only"`,
///   `"padding-top|vp=300,150"`, `"--brand|style_only"`.
/// - Returns: resolved computed string for the modeled property (or `--*`
///   custom property), or `""` when the node is missing or the property is
///   unset/unmodeled in `ComputedStyle`.
#[cfg(feature = "screenshot")]
pub(super) fn computed_style_prop_str(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    arg2: &str,
) -> String {
    let (prop_raw, pseudo_kind, pseudo_raw, vp_override, style_only) = parse_prop_arg2(arg2);
    if prop_raw.is_empty() {
        return String::new();
    }
    if prop_raw.starts_with("--") {
        return custom_prop_lookup_parts(gs, dom, nid, pseudo_kind, vp_override, prop_raw);
    }
    let prop: Cow<'_, str> = if prop_raw.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(prop_raw.to_ascii_lowercase())
    } else {
        Cow::Borrowed(prop_raw)
    };
    let (tree_root, is_iframe_node) = is_iframe_subtree(dom, nid, vp_override);
    let epoch = dom.layout_epoch();
    if is_iframe_node {
        let (vw, vh, no_scroll) = vp_override
            .map(super::layout_run::parse_iframe_viewport_opts)
            .unwrap_or((300.0, 150.0, false));
        let run = super::layout_run::iframe_layout_run_opts(gs, dom, tree_root, vw, vh, no_scroll);
        let (rects, _, styles, _, local_geom, _, _) = &*run;
        let Some(s) = styles.get(&nid) else {
            return String::new();
        };
        return resolve_single_prop_from_style(
            gs,
            dom,
            nid,
            &prop,
            s,
            pseudo_kind,
            pseudo_raw,
            epoch,
            (vw, vh),
            Some(LayoutRefs {
                rects,
                styles,
                local_geom,
            }),
            Some(styles),
        );
    }

    let vp = gs.viewport;
    let effective_style_only = style_only
        && !(matches!(pseudo_kind, 1 | 2) && matches!(prop.as_ref(), "width" | "height"));
    ensure_computed_style_caches(gs, dom, nid, epoch, effective_style_only);
    if gs.layout_policy.uses_real_layout() {
        let guard = gs.layout_cache.borrow();
        if let Some((e, r)) = guard.as_ref() {
            if *e == epoch {
                let (rects, _, styles, _, local_geom, _, _) = r;
                if let Some(s) = styles.get(&nid) {
                    return resolve_single_prop_from_style(
                        gs,
                        dom,
                        nid,
                        &prop,
                        s,
                        pseudo_kind,
                        pseudo_raw,
                        epoch,
                        vp,
                        Some(LayoutRefs {
                            rects,
                            styles,
                            local_geom,
                        }),
                        Some(styles),
                    );
                }
            }
        }
        drop(guard);
    }
    let guard = gs.style_cache.borrow();
    if let Some((e, styles)) = guard.as_ref() {
        if *e == epoch {
            if let Some(s) = styles.get(&nid) {
                return resolve_single_prop_from_style(
                    gs,
                    dom,
                    nid,
                    &prop,
                    s,
                    pseudo_kind,
                    pseudo_raw,
                    epoch,
                    vp,
                    None,
                    Some(styles),
                );
            }
        }
    }
    String::new()
}

/// Lightweight accumulated CSS `zoom` factor for one element (for
/// `Element.currentCSSZoom` and `IntersectionObserver` clipping) without
/// building the full `computed_style` JSON snapshot.
#[cfg(feature = "screenshot")]
pub(super) fn css_zoom_val(gs: &JsState, dom: &DomTree, nid: NodeId) -> f64 {
    let epoch = dom.layout_epoch();
    ensure_styles_needed(gs, dom, epoch, Some(nid));
    let zoom = gs
        .layout_cache
        .borrow()
        .as_ref()
        .and_then(|(e, run)| {
            (*e == epoch)
                .then(|| run.2.get(&nid).map(|s| s.zoom_accum))
                .flatten()
        })
        .or_else(|| {
            gs.style_cache.borrow().as_ref().and_then(|(e, styles)| {
                (*e == epoch)
                    .then(|| styles.get(&nid).map(|s| s.zoom_accum))
                    .flatten()
            })
        });
    match zoom {
        Some(z) if z.is_finite() && z > 0.0 => f64::from(z),
        _ => 1.0,
    }
}

/// `display` / `white-space` / `text-transform` for one element, as typed Rust fields.
#[cfg(feature = "screenshot")]
pub(super) fn inner_text_style_typed(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
) -> Option<diting_webidl::layout_host::DomInnerTextStyle> {
    let cssom_tag = cssom_ua_tag(dom, nid);
    let epoch = dom.layout_epoch();
    ensure_styles_needed(gs, dom, epoch, Some(nid));
    let live_inline = gs.layout_burst_borrowed.get();
    let build =
        |style: &diting_css::ComputedStyle| -> diting_webidl::layout_host::DomInnerTextStyle {
            let display = if live_inline {
                super::mock_box::inline_display_override(dom, nid)
                    .or_else(|| computed_style_value(style, "display", cssom_tag, None))
            } else {
                computed_style_value(style, "display", cssom_tag, None)
            };
            let white_space = computed_style_value(style, "white-space", cssom_tag, None);
            let text_transform = computed_style_value(style, "text-transform", cssom_tag, None);
            diting_webidl::layout_host::DomInnerTextStyle {
                display,
                white_space,
                text_transform,
            }
        };
    let layout_guard = gs.layout_cache.borrow();
    if let Some((e, run)) = layout_guard.as_ref() {
        if *e == epoch {
            if let Some(style) = run.2.get(&nid) {
                return Some(build(style));
            }
        }
    }
    drop(layout_guard);
    let style_guard = gs.style_cache.borrow();
    if let Some((e, styles)) = style_guard.as_ref() {
        if *e == epoch {
            if let Some(style) = styles.get(&nid) {
                return Some(build(style));
            }
        }
    }
    None
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::*;
    use crate::runtime::JsRuntime;

    #[test]
    fn computed_style_snapshot_omits_custom_props_and_lazy_ops_resolve_them() {
        let dom = diting_dom::parse_html(
            r#"<!doctype html><html><head><style>
                :root { --a: 10px; --b: rgb(1, 2, 3); --c: var(--a); }
                #x { color: var(--b); background-attachment: var(--att); --att: fixed; }
                #x::before { content: "hi"; --p: 42px; }
            </style></head><body><div id="x"></div></body></html>"#,
        );
        let nid = dom.query_selector("#x").unwrap().unwrap();
        let gs = JsState::new();

        let snap_raw = computed_style_snapshot_json(&gs, &dom, nid, "");
        let snap: serde_json::Value = serde_json::from_str(&snap_raw).unwrap();
        assert_eq!(snap["color"], "rgb(1, 2, 3)");
        assert_eq!(snap["background-attachment"], "fixed");
        assert!(snap.get("--a").is_none(), "base snapshot must omit --a");
        assert!(snap.get("--b").is_none(), "base snapshot must omit --b");
        assert!(snap.get("--att").is_none(), "base snapshot must omit --att");

        assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--a"), "10px");
        assert_eq!(
            custom_prop_lookup(&gs, &dom, nid, "", "--b"),
            "rgb(1, 2, 3)"
        );
        assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--c"), "10px");
        assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--att"), "fixed");
        assert_eq!(custom_prop_lookup(&gs, &dom, nid, "", "--missing"), "");
        assert_eq!(
            custom_prop_lookup(&gs, &dom, nid, "::before", "--p"),
            "42px"
        );

        let all_raw = custom_props_all_json(&gs, &dom, nid, "");
        let all: serde_json::Value = serde_json::from_str(&all_raw).unwrap();
        assert_eq!(all["--a"], "10px");
        assert_eq!(all["--b"], "rgb(1, 2, 3)");
        assert_eq!(all["--c"], "10px");
        assert_eq!(all["--att"], "fixed");
    }

    #[test]
    fn cached_var_rules_reuses_arc_and_skips_custom_only_rules() {
        let dom = diting_dom::parse_html(
            r#"<!doctype html><html><head><style>
                :root { --t1: 1px; --t2: var(--t1); --t3: var(--t2); }
                #x { color: red; background-attachment: var(--att); --att: local; }
            </style></head><body><div id="x"></div></body></html>"#,
        );
        let nid = dom.query_selector("#x").unwrap().unwrap();
        let gs = JsState::new();

        let _ = computed_style_snapshot_json(&gs, &dom, nid, "");
        let first = cached_unmodeled_var_rules(&gs).expect("cache populated");
        let second = cached_unmodeled_var_rules(&gs).expect("cache hit");
        assert!(Arc::ptr_eq(&first, &second), "must reuse cached Arc");
        assert!(
            !first.iter().any(|(sel, _)| sel == ":root"),
            "custom-only :root rule must be filtered out"
        );
        assert!(
            first.iter().any(|(sel, decls)| sel == "#x"
                && decls.iter().any(|(p, _, _)| p == "background-attachment")),
            "unmodeled var() rule must be retained"
        );

        gs.release_layout_quiet();
        assert!(gs.var_rules_cache.borrow().is_none());
    }

    #[test]
    fn session_props_isolation_prevents_cross_session_tls_leak() {
        let dom_a =
            diting_dom::parse_html("<!doctype html><html><body><div id='a'></div></body></html>");
        let dom_b =
            diting_dom::parse_html("<!doctype html><html><body><div id='b'></div></body></html>");
        let nid_a = dom_a.query_selector("#a").unwrap().unwrap();
        let nid_b = dom_b.query_selector("#b").unwrap().unwrap();

        let gs_a = JsState::new();
        gs_a.registered_props.borrow_mut().push((
            "--only-a".to_string(),
            "<color>".to_string(),
            true,
            Some("rgb(10, 20, 30)".to_string()),
        ));
        let gs_b = JsState::new();
        gs_b.registered_props.borrow_mut().push((
            "--only-b".to_string(),
            "<length>".to_string(),
            false,
            Some("12px".to_string()),
        ));

        // Warm both sessions on the same thread, then query out of order.
        let _ = computed_style_snapshot_json(&gs_a, &dom_a, nid_a, "");
        let _ = computed_style_snapshot_json(&gs_b, &dom_b, nid_b, "");

        assert_eq!(
            custom_prop_lookup(&gs_a, &dom_a, nid_a, "", "--only-a"),
            "rgb(10, 20, 30)"
        );
        assert_eq!(custom_prop_lookup(&gs_a, &dom_a, nid_a, "", "--only-b"), "");
        assert_eq!(
            custom_prop_lookup(&gs_b, &dom_b, nid_b, "", "--only-b"),
            "12px"
        );
        assert_eq!(custom_prop_lookup(&gs_b, &dom_b, nid_b, "", "--only-a"), "");
    }

    #[test]
    fn get_computed_style_lazy_custom_props_and_bounded_cache_in_js() {
        let mut divs = String::new();
        for i in 0..90 {
            divs.push_str(&format!("<div id='d{i}'></div>"));
        }
        let html = format!(
            "<!doctype html><html><head><style>:root {{ --brand: rgb(7, 8, 9); --sz: 24px; }}</style></head><body>{divs}</body></html>"
        );
        let dom = diting_dom::parse_html(&html);
        let mut rt = JsRuntime::new();
        rt.set_dom(dom);
        rt.set_url("http://example.com/test");

        let val = rt
            .evaluate(
                r#"(() => {
                    const els = [];
                    for (let i = 0; i < 90; i++) {
                        const el = document.getElementById('d' + i);
                        els.push(el);
                        getComputedStyle(el).color;
                    }
                    const csLast = getComputedStyle(els[89]);
                    const brand = csLast.getPropertyValue('--brand');
                    const szBracket = csLast['--sz'];
                    const missing = csLast.getPropertyValue('--nope');
                    const lenBefore = csLast.length;
                    const names = Array.from(csLast);
                    return {
                        brand,
                        szBracket,
                        missing,
                        hasBrandInList: names.includes('--brand'),
                        hasSzInList: names.includes('--sz'),
                        lenMatches: lenBefore === names.length,
                        noLegacyGlobal: globalThis.__diting_cs_st === undefined,
                        nids: els.map(el => globalThis._nodeId(el)),
                    };
                })()"#,
            )
            .unwrap();
        assert_eq!(val["brand"], "rgb(7, 8, 9)");
        assert_eq!(val["szBracket"], "24px");
        assert_eq!(val["missing"], "");
        assert_eq!(val["hasBrandInList"], true);
        assert_eq!(val["hasSzInList"], true);
        assert_eq!(val["lenMatches"], true);
        assert_eq!(val["noLegacyGlobal"], true);
        let nids: Vec<u32> = val["nids"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as u32)
            .collect();
        let retained = nids
            .iter()
            .filter(|&&n| rt.cs_cache_has_elem_nid(n))
            .count();
        let oldest_evicted = !rt.cs_cache_has_elem_nid(nids[0]);
        let newest_kept = rt.cs_cache_has_elem_nid(nids[89]);
        assert_eq!(retained, 64);
        assert!(oldest_evicted);
        assert!(newest_kept);
    }

    #[test]
    fn css_zoom_str_reads_zoom_accum_and_var_rules_skip_modeled_props() {
        let mut extra_rules = String::new();
        for i in 0..320 {
            extra_rules.push_str(&format!(".unused-{i} {{ color: var(--brand); }}\n"));
        }
        let html = format!(
            r#"<!doctype html><html><head><style>
                :root {{ --brand: rgb(11, 22, 33); --att: local; }}
                {extra_rules}
                #outer {{ zoom: 1.5; }}
                #inner {{ color: var(--brand); background-attachment: var(--att); }}
            </style></head><body>
                <div id="plain"></div>
                <div id="outer"><div id="inner"></div></div>
            </body></html>"#
        );
        let dom = diting_dom::parse_html(&html);
        let plain = dom.query_selector("#plain").unwrap().unwrap();
        let inner = dom.query_selector("#inner").unwrap().unwrap();
        let gs = JsState::new();

        assert_eq!(css_zoom_val(&gs, &dom, plain), 1.0);
        assert_eq!(css_zoom_val(&gs, &dom, inner), 1.5);

        let snap_raw = computed_style_snapshot_json(&gs, &dom, inner, "");
        let snap: serde_json::Value = serde_json::from_str(&snap_raw).unwrap();
        assert_eq!(snap["color"], "rgb(11, 22, 33)");
        assert_eq!(snap["background-attachment"], "local");
    }

    #[test]
    fn style_only_get_computed_style_skips_layout_solve_and_upgrades_on_layout_prop() {
        let html = r#"<!doctype html><html><head><style>
            #wrap { width: 400px; }
            #box {
                display: block;
                color: rgb(1, 2, 3);
                padding-top: 10%;
                width: 200px;
                height: 100px;
            }
        </style></head><body style="margin:0"><div id="wrap"><div id="box">hi</div></div></body></html>"#;
        let dom = diting_dom::parse_html(html);
        let mut rt = JsRuntime::new();
        rt.set_dom(dom);
        rt.set_url("http://example.com/test");

        let non_layout = rt
            .evaluate(
                r#"(() => {
                    const cs = getComputedStyle(document.getElementById('box'));
                    return [cs.display, cs.color, cs.visibility, cs.position];
                })()"#,
            )
            .unwrap();
        assert_eq!(
            non_layout,
            serde_json::json!(["block", "rgb(1, 2, 3)", "visible", "static"])
        );
        rt.with_state(|st| {
            assert_eq!(
                st.solves.get(),
                0,
                "non-layout getComputedStyle properties must not trigger Taffy layout solve"
            );
            assert!(st.layout_cache.borrow().is_none());
            assert!(st.style_cache.borrow().is_some());
        });

        // Requesting layout-dependent properties in the same epoch upgrades cleanly.
        let layout_props = rt
            .evaluate(
                r#"(() => {
                    const cs = getComputedStyle(document.getElementById('box'));
                    return [cs.paddingTop, cs.transformOrigin, cs.width];
                })()"#,
            )
            .unwrap();
        // content-box: border-box height is 100px + 40px padding-top = 140px -> transform-origin y = 70px.
        assert_eq!(
            layout_props,
            serde_json::json!(["40px", "100px 70px", "200px"])
        );
        rt.with_state(|st| {
            assert_eq!(st.solves.get(), 1);
            assert!(
                !st.layout_paint_ready.get(),
                "layout upgrade from getComputedStyle stays geometry-only (no PaintItems)"
            );
        });
    }

    #[test]
    fn style_only_get_computed_style_upgrades_for_container_query_descendant() {
        let html = r#"<!doctype html><html><head><style>
            #c { container-type: inline-size; width: 300px; }
            #plain { color: rgb(4, 5, 6); }
            @container (min-width: 200px) {
                #inside { color: rgb(9, 8, 7); }
            }
        </style></head><body><div id="plain"></div><div id="c"><div id="inside"></div></div></body></html>"#;
        let dom = diting_dom::parse_html(html);
        let mut rt = JsRuntime::new();
        rt.set_dom(dom);
        rt.set_url("http://example.com/test");

        let plain_color = rt
            .evaluate("getComputedStyle(document.getElementById('plain')).color")
            .unwrap();
        assert_eq!(plain_color, "rgb(4, 5, 6)");
        rt.with_state(|st| {
            assert_eq!(
                st.solves.get(),
                0,
                "element outside container-type ancestor stays style-only"
            );
        });

        let inside_color = rt
            .evaluate("getComputedStyle(document.getElementById('inside')).color")
            .unwrap();
        assert_eq!(inside_color, "rgb(9, 8, 7)");
    }

    #[test]
    fn emitted_prop_partition_covers_all_computed_style_props() {
        let default_style = diting_css::ComputedStyle::default();
        let mut seen = HashSet::new();
        for &prop in cssom_value::COMPUTED_STYLE_PROPS {
            assert!(
                seen.insert(prop),
                "duplicate property in COMPUTED_STYLE_PROPS: {prop}"
            );
            let always = unmodeled_var::is_always_emitted_prop(prop);
            let cond = cond_prop_bit(prop).is_some();
            assert!(
                always ^ cond,
                "property {prop} must be classified as either always-emitted or conditional (always={always}, cond={cond})"
            );
            if always {
                assert!(
                    computed_style_value(&default_style, prop, None, None).is_some(),
                    "always-emitted property {prop} returned None for default ComputedStyle"
                );
            }
        }
    }

    #[test]
    fn streaming_json_escapes_special_chars_and_resolves_indexed_unmodeled_vars() {
        let mut filler = String::new();
        for i in 0..1600 {
            filler.push_str(&format!(
                ".primer-{i} {{ padding-top: var(--sp); background-attachment: var(--att); }}\n"
            ));
        }
        let html = format!(
            r#"<!doctype html><html><head><style>
                :root {{ --sp: 8px; --att: fixed; --rep: no-repeat; --bg: rgb(12, 34, 56); }}
                {filler}
                #target::before {{ content: "a\"b\\c\nd"; }}
                :where(#target, .alias) {{ background-attachment: var(--att); background-repeat: var(--rep); }}
                #target {{ background-color: var(--bg); }}
            </style></head><body><div id="target" style="perspective-origin: 25% 75%"></div></body></html>"#
        );
        let dom = diting_dom::parse_html(&html);
        let nid = dom.query_selector("#target").unwrap().unwrap();
        let gs = JsState::new();

        let snap_raw = computed_style_snapshot_json(&gs, &dom, nid, "");
        let snap: serde_json::Value = serde_json::from_str(&snap_raw).expect("valid JSON snapshot");
        assert_eq!(snap["background-color"], "rgb(12, 34, 56)");
        assert_eq!(snap["background-attachment"], "fixed");
        assert_eq!(snap["background-repeat"], "no-repeat");
        // JsState::new() viewport is 1920x1000 (body width 1904 -> 25% = 476px);
        // `#target::before` contributes one 23.168px line box -> 75% = 17.376px.
        assert_eq!(snap["perspective-origin"], "476px 17.376px");

        // Verify always-emitted padding-top rules were stripped out of var_rules_cache.
        let rules = cached_unmodeled_var_rules(&gs).expect("var rules cached");
        assert!(
            rules
                .iter()
                .all(|(_, decls)| decls.iter().all(|(p, _, _)| p != "padding-top")),
            "always-emitted modeled properties must be filtered out of var_rules_cache"
        );

        // Verify pseudo content string with quotes, backslashes, and control chars parses as valid JSON.
        let before_raw = computed_style_snapshot_json(&gs, &dom, nid, "::before");
        let before: serde_json::Value =
            serde_json::from_str(&before_raw).expect("valid JSON pseudo snapshot");
        assert!(
            before["content"]
                .as_str()
                .is_some_and(|s| s.contains('a') && s.contains('d')),
            "pseudo content serialized cleanly: {:?}",
            before["content"]
        );
    }

    #[test]
    fn computed_style_prop_fast_path_matches_snapshot_and_handles_modes() {
        let html = r#"<!doctype html><html><head><style>
            :root { --accent: rgb(10, 20, 30); }
            #wrap { width: 400px; }
            #z { zoom: 2; }
            #box {
                display: flex;
                position: relative;
                left: 12px;
                color: var(--accent);
                padding-top: 10%;
                width: 200px;
                height: 100px;
            }
            #box::before { content: "hi"; color: rgb(4, 5, 6); }
            #grid { display: grid; grid-template-columns: 100px 200px; width: 300px; }
        </style></head><body style="margin:0">
            <div id="wrap"><div id="box">hi</div></div>
            <div id="z"><div id="zchild" style="font-size: 20px">z</div></div>
            <div id="grid"><div>a</div><div>b</div></div>
            <ul><li id="li1">item</li></ul>
        </body></html>"#;
        let dom = diting_dom::parse_html(html);
        let box_id = dom.query_selector("#box").unwrap().unwrap();
        let zchild = dom.query_selector("#zchild").unwrap().unwrap();
        let grid_id = dom.query_selector("#grid").unwrap().unwrap();
        let li_id = dom.query_selector("#li1").unwrap().unwrap();
        let gs = JsState::new();

        // style_only must not trigger Taffy solve.
        assert_eq!(
            computed_style_prop_str(&gs, &dom, box_id, "display|style_only"),
            "flex"
        );
        assert_eq!(
            computed_style_prop_str(&gs, &dom, box_id, "color|style_only"),
            "rgb(10, 20, 30)"
        );
        assert_eq!(
            computed_style_prop_str(&gs, &dom, li_id, "display|style_only"),
            "list-item"
        );
        assert_eq!(
            computed_style_prop_str(&gs, &dom, box_id, "--accent|style_only"),
            "rgb(10, 20, 30)"
        );
        assert_eq!(
            computed_style_prop_str(&gs, &dom, box_id, "content|::before|style_only"),
            "\"hi\""
        );
        assert_eq!(
            computed_style_prop_str(&gs, &dom, box_id, "color|::before|style_only"),
            "rgb(4, 5, 6)"
        );
        // Unmodeled / unset property returns "".
        assert_eq!(
            computed_style_prop_str(&gs, &dom, box_id, "background-attachment|style_only"),
            ""
        );
        assert_eq!(
            computed_style_prop_str(&gs, &dom, box_id, "visibility|style_only"),
            ""
        );
        assert_eq!(
            gs.solves.get(),
            0,
            "style_only prop queries must skip layout solve"
        );

        // Zoomed element unzooms px values and exposes `_zoom_accum`.
        assert_eq!(
            computed_style_prop_str(&gs, &dom, zchild, "font-size|style_only"),
            "20px"
        );
        assert_eq!(
            computed_style_prop_str(&gs, &dom, zchild, "_zoom_accum|style_only"),
            "2"
        );
        assert_eq!(
            computed_style_prop_str(&gs, &dom, box_id, "_zoom_accum|style_only"),
            ""
        );

        // Full-layout prop queries resolve used percentage padding, insets, transform-origin, and grid tracks.
        assert_eq!(
            computed_style_prop_str(&gs, &dom, box_id, "padding-top"),
            "40px"
        );
        assert_eq!(computed_style_prop_str(&gs, &dom, box_id, "left"), "12px");
        assert_eq!(computed_style_prop_str(&gs, &dom, box_id, "right"), "-12px");
        assert_eq!(
            computed_style_prop_str(&gs, &dom, box_id, "transform-origin"),
            "100px 70px"
        );
        assert_eq!(
            computed_style_prop_str(&gs, &dom, grid_id, "grid-template-columns"),
            "100px 200px"
        );
        assert_eq!(gs.solves.get(), 1);
    }
}
