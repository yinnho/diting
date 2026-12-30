//! Computed-style and `innerText` style JSON snapshots.
//! Split out of `dom_style.rs` (god-file ratchet) and extended with `var()`
//! substitution for unmodeled CSS properties (`background-attachment`,
//! `perspective-origin`, shorthands, etc.).

#[cfg(feature = "screenshot")]
pub(super) mod trans_snap;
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
use super::JsState;
#[cfg(feature = "screenshot")]
use super::cssom_value::{self, cb_inline_for, computed_style_value};
#[cfg(feature = "screenshot")]
use super::layout_run::{ensure_layout_run_needed, ensure_styles_needed};
#[cfg(all(test, feature = "screenshot"))]
use super::state::CachedUnmodeledVarRule;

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
    let tree_root = super::layout_run::incremental::subtree_doc_root(dom, nid);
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
        let (vw, vh, no_scroll) = vp_override
            .map(super::layout_run::parse_iframe_viewport_opts)
            .unwrap_or((300.0, 150.0, false));
        let mut f = Some(f);
        if let Some(res) = super::layout_run::with_iframe_styles_shared(
            gs,
            dom,
            tree_root,
            vw,
            vh,
            no_scroll,
            |styles| {
                styles
                    .get(&nid)
                    .map(|s| f.take().expect("called once")(s, (vw, vh), true))
            },
        ) {
            return res;
        }
        let f = f.expect("unused when shared returned None");
        if let Some(run) =
            super::layout_run::cached_iframe_layout_run(gs, dom, tree_root, vw, vh, no_scroll)
        {
            let style = run.2.get(&nid)?;
            return Some(f(style, (vw, vh), true));
        }
        let styles = super::layout_run::iframe_styles_only(gs, dom, tree_root, vw, vh);
        let style = styles.get(&nid)?;
        return Some(f(style, (vw, vh), true));
    }
    let epoch = ensure_styles_needed(gs, dom, dom.layout_epoch(), Some(nid));
    let vp = gs.viewport;
    let layout_guard = gs.layout_cache.borrow();
    if let Some((e, run)) = layout_guard.as_ref()
        && *e == epoch
        && let Some(s) = run.2.get(&nid)
    {
        return Some(f(s, vp, false));
    }
    drop(layout_guard);
    let style_guard = gs.style_cache.borrow();
    if let Some((e, styles)) = style_guard.as_ref()
        && *e == epoch
        && let Some(s) = styles.get(&nid)
    {
        return Some(f(s, vp, false));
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
    styles: &diting_layout::SharedStyleMap,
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
    mut epoch: u64,
    style_only: bool,
) -> u64 {
    let mut use_layout = !style_only;
    if gs.layout_policy.uses_real_layout() {
        let layout_fresh = gs
            .layout_cache
            .borrow()
            .as_ref()
            .is_some_and(|(e, _)| *e == epoch)
            && !gs.layout_burst_borrowed.get();
        if style_only && !layout_fresh {
            epoch = ensure_styles_needed(gs, dom, epoch, Some(nid));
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
            epoch = ensure_layout_run_needed(gs, dom, epoch, Some(nid));
        }
    } else {
        epoch = ensure_styles_needed(gs, dom, epoch, Some(nid));
    }
    epoch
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
            .or_else(|| {
                let inc = gs.incremental_sessions.borrow();
                inc.main
                    .as_ref()
                    .filter(|m| m.last_epoch == dom.layout_epoch())
                    .and_then(|m| {
                        m.session
                            .solved_geometry()
                            .and_then(|solved| solved.used_grid_templates(nid))
                    })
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
            } else if prop == "grid-template-columns"
                && let Some((_, cols)) = grid_tracks.as_ref()
            {
                out.push((prop.to_string(), cols.clone()));
                continue;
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
        if let Some(tr) = target.transition.as_ref()
            && tr.duration.max(0.0) + tr.delay > 0.0
        {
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
                        if p.starts_with("--")
                            && let Some(v) =
                                resolve_custom_prop_value(&target.custom, &p, &fctx, is_iframe_node)
                            && emitted_tr.insert(p.clone())
                        {
                            out.push((p, v));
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
        let effective_style_only = style_only && !matches!(pseudo_kind, 1 | 2);
        let use_layout = !effective_style_only
            || super::layout_run::has_warm_iframe_layout_shared(
                gs, dom, tree_root, vw, vh, no_scroll,
            );
        if use_layout {
            let slice_opt = super::layout_run::with_iframe_layout_shared(
                gs,
                dom,
                tree_root,
                vw,
                vh,
                no_scroll,
                |out, styles| {
                    if !out.rects.contains_key(&nid)
                        && super::dom_style::is_svg_descendant(dom, nid)
                    {
                        return None;
                    }
                    Some(super::dom_style::collect_ancestor_cssom_slice(
                        dom,
                        tree_root,
                        nid,
                        Some(&out.rects),
                        styles,
                        Some(&out.local_geom),
                    ))
                },
            );
            if let Some(Some((rects, styles, local_geom))) = slice_opt {
                let s = styles.get(&nid)?;
                let inputs = compute_layout_inputs(
                    dom,
                    &rects,
                    &styles,
                    &local_geom,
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
        } else if let Some((_, styles, _)) = super::layout_run::with_iframe_styles_shared(
            gs,
            dom,
            tree_root,
            vw,
            vh,
            no_scroll,
            |styles| {
                super::dom_style::collect_ancestor_cssom_slice(
                    dom, tree_root, nid, None, styles, None,
                )
            },
        ) {
            let s = styles.get(&nid)?;
            let extras = cssom_value::compute_style_only_extras(dom, &styles, nid, s, pseudo_kind);
            let inputs = LayoutInputs {
                cb: None,
                cb_block: None,
                origin_box: None,
                placed: None,
                sticky_port: (vw, vh),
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
                true,
                epoch,
                (vw, vh),
                inputs,
            ));
        }
        let run_opt = if effective_style_only {
            super::layout_run::cached_iframe_layout_run(gs, dom, tree_root, vw, vh, no_scroll)
        } else {
            Some(super::layout_run::iframe_layout_run_for_node(
                gs, dom, tree_root, nid, vw, vh, no_scroll,
            ))
        };
        if let Some(run) = run_opt {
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
        let styles = super::layout_run::iframe_styles_only(gs, dom, tree_root, vw, vh);
        let s = styles.get(&nid)?;
        let extras = cssom_value::compute_style_only_extras(dom, &styles, nid, s, pseudo_kind);
        let inputs = LayoutInputs {
            cb: None,
            cb_block: None,
            origin_box: None,
            placed: None,
            sticky_port: (vw, vh),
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
            true,
            epoch,
            (vw, vh),
            inputs,
        ));
    }

    let vp = gs.viewport;
    let effective_style_only = style_only && !matches!(pseudo_kind, 1 | 2);
    let epoch = ensure_computed_style_caches(gs, dom, nid, epoch, effective_style_only);
    if gs.layout_policy.uses_real_layout() {
        let guard = gs.layout_cache.borrow();
        if let Some((e, r)) = guard.as_ref()
            && *e == epoch
        {
            let (rects, _, styles, _, local_geom, _, _) = r;
            if let Some(s) = styles.get(&nid) {
                let inputs =
                    compute_layout_inputs(dom, rects, styles, local_geom, nid, s, pseudo_kind, vp);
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
        drop(guard);
    }
    let guard = gs.style_cache.borrow();
    if let Some((e, styles)) = guard.as_ref()
        && *e == epoch
        && let Some(s) = styles.get(&nid)
    {
        let extras = cssom_value::compute_style_only_extras(dom, styles, nid, s, pseudo_kind);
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
    styles: &'a diting_layout::SharedStyleMap,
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
    style_map: Option<&diting_layout::SharedStyleMap>,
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
            if let Some(lr) = &layout_refs
                && let Some(origin_box) = lr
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
            let grid_tpl = gs
                .geometry_cache
                .borrow()
                .as_ref()
                .and_then(|(e, solved, _)| {
                    (*e == struct_epoch)
                        .then(|| solved.used_grid_templates(nid))
                        .flatten()
                })
                .or_else(|| {
                    let inc = gs.incremental_sessions.borrow();
                    inc.main
                        .as_ref()
                        .filter(|m| m.last_epoch == dom.layout_epoch())
                        .and_then(|m| {
                            m.session
                                .solved_geometry()
                                .and_then(|solved| solved.used_grid_templates(nid))
                        })
                });
            if let Some((rows, cols)) = grid_tpl {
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
    ) && let Some(ov) = super::cssom_used::resolve_single_extra_prop(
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
    let cb_uz = if is_cb_prop
        && style_needs_cb_inline(&target)
        && (pseudo_kind != 0 || super::cssom_used::element_has_box(dom, all_styles, nid, s))
    {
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
        let effective_style_only = style_only
            && !(matches!(pseudo_kind, 1 | 2) && matches!(prop.as_ref(), "width" | "height"));
        let use_layout = !effective_style_only
            || super::layout_run::has_warm_iframe_layout_shared(
                gs, dom, tree_root, vw, vh, no_scroll,
            );
        if use_layout {
            let slice_opt = super::layout_run::with_iframe_layout_shared(
                gs,
                dom,
                tree_root,
                vw,
                vh,
                no_scroll,
                |out, styles| {
                    if !out.rects.contains_key(&nid)
                        && super::dom_style::is_svg_descendant(dom, nid)
                    {
                        return None;
                    }
                    Some(super::dom_style::collect_ancestor_cssom_slice(
                        dom,
                        tree_root,
                        nid,
                        Some(&out.rects),
                        styles,
                        Some(&out.local_geom),
                    ))
                },
            );
            if let Some(Some((rects, styles, local_geom))) = slice_opt {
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
                        rects: &rects,
                        styles: &styles,
                        local_geom: &local_geom,
                    }),
                    Some(&styles),
                );
            }
        } else if let Some((_, styles, _)) = super::layout_run::with_iframe_styles_shared(
            gs,
            dom,
            tree_root,
            vw,
            vh,
            no_scroll,
            |styles| {
                super::dom_style::collect_ancestor_cssom_slice(
                    dom, tree_root, nid, None, styles, None,
                )
            },
        ) {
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
                None,
                Some(&styles),
            );
        }
        let run_opt = if effective_style_only {
            super::layout_run::cached_iframe_layout_run(gs, dom, tree_root, vw, vh, no_scroll)
        } else {
            Some(super::layout_run::iframe_layout_run_for_node(
                gs, dom, tree_root, nid, vw, vh, no_scroll,
            ))
        };
        if let Some(run) = run_opt {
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
        let styles = super::layout_run::iframe_styles_only(gs, dom, tree_root, vw, vh);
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
            None,
            Some(&styles),
        );
    }

    let vp = gs.viewport;
    let effective_style_only = style_only
        && !(matches!(pseudo_kind, 1 | 2) && matches!(prop.as_ref(), "width" | "height"));
    let epoch = ensure_computed_style_caches(gs, dom, nid, epoch, effective_style_only);
    if gs.layout_policy.uses_real_layout() {
        let guard = gs.layout_cache.borrow();
        if let Some((e, r)) = guard.as_ref()
            && *e == epoch
        {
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
        drop(guard);
    }
    let guard = gs.style_cache.borrow();
    if let Some((e, styles)) = guard.as_ref()
        && *e == epoch
        && let Some(s) = styles.get(&nid)
    {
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
    String::new()
}

/// Lightweight accumulated CSS `zoom` factor for one element (for
/// `Element.currentCSSZoom` and `IntersectionObserver` clipping) without
/// building the full `computed_style` JSON snapshot.
#[cfg(feature = "screenshot")]
pub(super) fn css_zoom_val(gs: &JsState, dom: &DomTree, nid: NodeId) -> f64 {
    let epoch = ensure_styles_needed(gs, dom, dom.layout_epoch(), Some(nid));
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
    let epoch = ensure_styles_needed(gs, dom, dom.layout_epoch(), Some(nid));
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
    if let Some((e, run)) = layout_guard.as_ref()
        && *e == epoch
        && let Some(style) = run.2.get(&nid)
    {
        return Some(build(style));
    }
    drop(layout_guard);
    let style_guard = gs.style_cache.borrow();
    if let Some((e, styles)) = style_guard.as_ref()
        && *e == epoch
        && let Some(style) = styles.get(&nid)
    {
        return Some(build(style));
    }
    None
}

#[cfg(all(test, feature = "screenshot"))]
mod tests;
