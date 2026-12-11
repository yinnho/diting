// dom_cmd 样式三族：sheets/geometry/scroll_style + style 写路径判定 — split out of the god file (ratchet, #75).

#[cfg(feature = "screenshot")]
use std::collections::HashMap;

#[cfg(not(feature = "screenshot"))]
use diting_dom::DomTree;
#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeData, NodeId};

#[cfg(feature = "screenshot")]
use super::cssom_value::{self, cb_inline_for, computed_style_value};
#[cfg(feature = "screenshot")]
use super::dom::parse_nid;
use super::dom::DomCmd;
#[cfg(feature = "screenshot")]
use super::layout_run::{
    ensure_layout_run, ensure_layout_run_needed, ensure_styles_needed, flat_parent,
    iframe_layout_run, is_element_scroller, is_in_viewport_fixed_subtree, is_viewport_fixed,
    parse_iframe_viewport, sticky_shifts,
};
use super::text_geom;
use super::JsState;

#[cfg(feature = "screenshot")]
fn border_sides_px(style: &diting_css::ComputedStyle) -> [f32; 4] {
    if style.border_style.is_none() {
        return [0.0; 4];
    }
    let side = |l: Option<diting_css::Length>| match l {
        Some(diting_css::Length::Px(v)) => v.max(0.0),
        _ => 0.0,
    };
    [
        side(style.border_width.top),
        side(style.border_width.right),
        side(style.border_width.bottom),
        side(style.border_width.left),
    ]
}

#[cfg(feature = "screenshot")]
fn padding_sides_px(style: &diting_css::ComputedStyle) -> [f32; 4] {
    let side = |l: Option<diting_css::Length>| match l {
        Some(diting_css::Length::Px(v)) => v.max(0.0),
        _ => 0.0,
    };
    [
        side(style.padding.top),
        side(style.padding.right),
        side(style.padding.bottom),
        side(style.padding.left),
    ]
}

#[cfg(feature = "screenshot")]
fn is_non_replaced_inline(dom: &DomTree, nid: NodeId, style: &diting_css::ComputedStyle) -> bool {
    if style.display != Some(diting_css::Display::Inline)
        || style.display_contents
        || style.display_inline_list_item
        || matches!(
            style.position,
            Some(diting_css::PositionMode::Absolute | diting_css::PositionMode::Fixed)
        )
        || style.float_side.is_some()
        || style.parent_blockifies
    {
        return false;
    }
    let tag = dom
        .with_node(nid, |n| {
            n.as_element()
                .map(|e| e.local.to_ascii_lowercase().to_string())
        })
        .flatten();
    let Some(t) = tag.as_deref() else {
        return false;
    };
    if style.display_from_ua && cssom_value::ua_display_cssom(Some(t)).is_some() {
        return false;
    }
    !matches!(
        t,
        "img"
            | "input"
            | "button"
            | "select"
            | "textarea"
            | "canvas"
            | "video"
            | "iframe"
            | "object"
            | "embed"
            | "svg"
            | "audio"
            | "progress"
            | "meter"
    )
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn hit_point_clipped_by_ancestors(
    dom: &DomTree,
    rects: &HashMap<NodeId, [f32; 4]>,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    shifts: &HashMap<NodeId, [f32; 2]>,
    doc_el: Option<NodeId>,
    doc_body: Option<NodeId>,
    sx: f32,
    sy: f32,
    x: f32,
    y: f32,
    nid: NodeId,
) -> bool {
    use diting_css::{Overflow, PositionMode};
    let mut need_transform_cb = false;
    let mut need_positioned = false;
    if let Some(st) = styles.get(&nid) {
        match st.position {
            Some(PositionMode::Fixed) => need_transform_cb = true,
            Some(PositionMode::Absolute) => need_positioned = true,
            _ => {}
        }
    }
    let mut cur = flat_parent(dom, nid);
    while let Some(anc) = cur {
        if anc == dom.document() || Some(anc) == doc_el {
            break;
        }
        let Some(ast) = styles.get(&anc) else {
            cur = flat_parent(dom, anc);
            continue;
        };
        let is_xf_cb = ast.effective_transform().is_some()
            || ast.filter.is_some()
            || ast.perspective.is_some();
        let is_pos_cb = is_xf_cb || !matches!(ast.position, None | Some(PositionMode::Static));
        if need_transform_cb && !is_xf_cb {
            cur = flat_parent(dom, anc);
            continue;
        }
        if need_positioned && !is_pos_cb {
            cur = flat_parent(dom, anc);
            continue;
        }
        need_transform_cb = false;
        need_positioned = false;
        match ast.position {
            Some(PositionMode::Fixed) => need_transform_cb = true,
            Some(PositionMode::Absolute) => need_positioned = true,
            _ => {}
        }
        let body_prop = Some(anc) == doc_body
            && diting_layout::body_overflow_propagates(dom, styles, anc, |id| {
                rects.contains_key(&id)
            });
        if !body_prop && ast.clips_descendants() {
            if let Some(&[ax, ay, aw, ah]) = rects.get(&anc) {
                let (anc_sx, anc_sy) = if is_in_viewport_fixed_subtree(dom, styles, anc) {
                    (0.0, 0.0)
                } else {
                    (sx, sy)
                };
                let ash = shifts.get(&anc).copied().unwrap_or([0.0, 0.0]);
                let [bt, br, bb, bl] = border_sides_px(ast);
                let cx0 = ax + ash[0] - anc_sx + bl;
                let cx1 = (ax + ash[0] - anc_sx + aw - br).max(cx0);
                let cy0 = ay + ash[1] - anc_sy + bt;
                let cy1 = (ay + ash[1] - anc_sy + ah - bb).max(cy0);
                let (ox, oy) = ast.resolved_overflow();
                if ox != Overflow::Visible && (x < cx0 || x >= cx1) {
                    return true;
                }
                if oy != Overflow::Visible && (y < cy0 || y >= cy1) {
                    return true;
                }
            }
        }
        cur = flat_parent(dom, anc);
    }
    false
}

/// Native Rust hit-test over the cached layout run (`rects` + `sticky_shifts` +
/// `local_geom` transform inverse check + `paint_order` ranking). Replaces the
/// JS-side full-DOM `querySelectorAll('*')` + N×`getBoundingClientRect()` loop
/// that caused multi-second stalls on heavy SPAs running grid white-screen probes.
#[cfg(feature = "screenshot")]
pub(super) fn hit_test_point_impl(gs: &JsState, dom: &DomTree, x: f32, y: f32) -> Option<Vec<i32>> {
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let (sx, sy) = gs.scroll_offset;
    let shifts = sticky_shifts(gs, dom);
    let doc_el = dom.children(dom.document()).into_iter().find(|id| {
        dom.with_node(*id, |n| n.as_element().is_some())
            .unwrap_or(false)
    });
    let doc_body = doc_el.and_then(|html| {
        dom.children(html).into_iter().find(|id| {
            dom.with_node(*id, |n| match &n.data {
                NodeData::Element { name, .. } => {
                    name.ns == diting_html5ever::ns!(html)
                        && (name.local.as_str() == "body" || name.local.as_str() == "frameset")
                }
                _ => false,
            })
            .unwrap_or(false)
        })
    });
    let guard = gs.layout_cache.borrow();
    let (_, (rects, order, styles, _, local_geom, _, _)) =
        guard.as_ref().filter(|(e, _)| *e == epoch)?;
    let mut cands: Vec<NodeId> = Vec::new();
    for (&nid, &[rx, ry, rw, rh]) in rects.iter() {
        if Some(nid) == doc_el || Some(nid) == doc_body {
            continue;
        }
        if rw == 0.0 || rh == 0.0 {
            continue;
        }
        if styles.get(&nid).is_some_and(|s| {
            s.pointer_events_none
                || matches!(
                    s.visibility,
                    Some(diting_css::Visibility::Hidden | diting_css::Visibility::Collapse)
                )
        }) {
            continue;
        }
        let (eff_sx, eff_sy) = if is_in_viewport_fixed_subtree(dom, styles, nid) {
            (0.0, 0.0)
        } else {
            (sx, sy)
        };
        let gx = x + eff_sx;
        let gy = y + eff_sy;
        let sh = shifts.get(&nid).copied().unwrap_or([0.0, 0.0]);
        let left = rx + sh[0] - eff_sx;
        let top = ry + sh[1] - eff_sy;
        if !(x >= left && x < left + rw && y >= top && y < top + rh) {
            continue;
        }
        if let Some(([lx0, ly0, lw, lh], [a, b, c, d, e, f])) = local_geom.get(&nid).copied() {
            if b != 0.0 || c != 0.0 {
                let det = a * d - b * c;
                if det != 0.0 {
                    let tx = e + sh[0];
                    let ty = f + sh[1];
                    let lx = (d * (gx - tx) - c * (gy - ty)) / det;
                    let ly = (a * (gy - ty) - b * (gx - tx)) / det;
                    if lx < lx0 || lx >= lx0 + lw || ly < ly0 || ly >= ly0 + lh {
                        continue;
                    }
                }
            }
        }
        if hit_point_clipped_by_ancestors(
            dom, rects, styles, &shifts, doc_el, doc_body, sx, sy, x, y, nid,
        ) {
            continue;
        }
        cands.push(nid);
    }
    if cands.len() > 1 {
        let rank_of = |nid: NodeId| -> i32 {
            let mut cur = Some(nid);
            while let Some(id) = cur {
                if let Some(pos) = order.iter().position(|&o| o == id) {
                    return pos as i32;
                }
                cur = flat_parent(dom, id);
            }
            -1
        };
        let mut ranked: Vec<(i32, NodeId)> =
            cands.into_iter().map(|id| (rank_of(id), id)).collect();
        ranked.sort_by(|(ra, a), (rb, b)| rb.cmp(ra).then_with(|| b.raw().cmp(&a.raw())));
        return Some(ranked.into_iter().map(|(_, id)| id.raw() as i32).collect());
    }
    Some(cands.into_iter().map(|id| id.raw() as i32).collect())
}

/// `op_dom` family: external stylesheets, resource timings, CSS rule parsing.
pub(crate) fn dom_cmd_sheets(
    gs: &JsState,
    _dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        // External stylesheet bodies (absolute URL → CSS text) fetched at
        // navigation. document.styleSheets reads this to build real
        // CSSStyleSheet entries for <link rel=stylesheet> elements — the
        // fetch itself lives in Page's navigation pipeline, this is the
        // retention side.
        "ext_sheets" => {
            let map = gs.ext_sheets.borrow();
            let mut obj = serde_json::Map::with_capacity(map.len());
            for (k, v) in map.iter() {
                obj.insert(k.clone(), serde_json::Value::String(v.clone()));
            }
            serde_json::Value::Object(obj).to_string()
        }
        // Real per-request resource timings (#126): epoch-stamped fetch
        // records from the navigation pipeline. The JS side converts them
        // into the resource clock and merges with its own fetch/XHR
        // entries; requests without a real measurement never appear.
        "resource_timings" => {
            let list = gs.resource_timings.borrow();
            serde_json::to_string(
                &list
                    .iter()
                    .map(|r| {
                        serde_json::json!({
                            "name": r.name,
                            "initiatorType": r.initiator,
                            "start": r.start_epoch_ms,
                            "duration": r.duration_ms,
                            "status": r.status,
                            "bodySize": r.body_size,
                            "renderBlocking": r.render_blocking,
                        })
                    })
                    .collect::<Vec<_>>(),
            )
            .unwrap_or_else(|_| "[]".to_string())
        }
        // clearResourceTimings(): the buffer spans BOTH faces (Rust-recorded
        // subresources + JS-recorded fetch/XHR), so the clear crosses too.
        "resource_timings_clear" => {
            gs.resource_timings.borrow_mut().clear();
            "true".to_string()
        }
        // Stylesheet body for a link that entered the live document (or
        // re-href'd inside it) after navigation — fetched by the bootstrap's
        // dynamic-link loader and parked here so both layout_run_all's
        // cascade join and document.styleSheets see it. The layout cache
        // must drop: a new sheet can flip any rule match, which the tree
        // epoch cannot express (same reasoning as the attribute-write
        // commands at the top of this dispatcher).
        "ext_sheet_put" => {
            if arg2.is_empty()
                && (arg1.starts_with("\u{0}adopted_shadow:")
                    || arg1.starts_with("\u{0}style:")
                    || arg1.starts_with("\u{0}link:"))
            {
                gs.ext_sheets.borrow_mut().remove(&arg1);
            } else {
                gs.ext_sheets.borrow_mut().insert(arg1, arg2);
            }
            #[cfg(feature = "screenshot")]
            {
                gs.drop_layout();
            }
            "null".to_string()
        }
        "has_ext_sheet" => {
            if gs.ext_sheets.borrow().contains_key(&arg1) {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        _ => {
            if let Some(res) = super::fonts::handle_font_dom_cmd(gs, _dom, cmd, &arg1, &arg2) {
                res
            } else {
                return Err((arg1, arg2));
            }
        }
    })
}

/// `op_dom` family: layout geometry: rects, paint order, local geometry, event offsets.
pub(crate) fn dom_cmd_geometry(
    gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        "text_rects" | "elem_rects" => text_geom::run(gs, dom, cmd, &arg1, &arg2),
        // Real layout geometry for one element, from the diting_css +
        // diting_layout pipeline. Memoized per tree epoch; a stale epoch
        // (any node allocation/free since the last run) re-lays-out. Returns
        // "[x,y,width,height]" or "null". Gated behind the screenshot
        // feature because diting_layout pulls taffy/swash; without it the
        // bootstrap falls back to its synthetic hit-test grid.
        #[cfg(feature = "screenshot")]
        "layout_rect" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let (rect, has_epoch, missing_in_borrowed) = gs
                .layout_cache
                .borrow()
                .as_ref()
                .map(|(e, (m, _, styles, ..))| {
                    if *e == epoch {
                        let r = m.get(&nid).copied();
                        // When burst cooldown borrowed a pre-mutation layout run,
                        // a newly inserted connected node was never styled in that
                        // run. Reporting `[0,0,0,0]` would misreport a visible
                        // newly mounted element as `display:none` and break
                        // viewport visibility checks (`getBoundingClientRect()`).
                        // Returning `"null"` falls back to the fast CSS/mock box
                        // estimator until the post-cooldown solve runs fresh.
                        let missing_borrowed = r.is_none()
                            && gs.layout_burst_borrowed.get()
                            && !styles.contains_key(&nid)
                            && dom.is_connected(nid);
                        (r, true, missing_borrowed)
                    } else {
                        (None, false, false)
                    }
                })
                .unwrap_or((None, false, false));
            match rect {
                // Sticky v1: the border-box rect carries the scroll-dependent
                // shift so gBCR/offsetTop track the visual position (the
                // same in-flow + sticky pairing the paint side applies).
                // Plain elements read a zero entry — bytes unchanged.
                Some([x, y, w, h]) => {
                    let sh = *sticky_shifts(gs, dom).get(&nid).unwrap_or(&[0.0, 0.0]);
                    format!("[{},{},{},{}]", x + sh[0], y + sh[1], w, h)
                }
                None => {
                    // A valid layout run for this epoch says the element has
                    // NO box (display:none, detached, or composed-tree-hidden:
                    // an unslotted light child / a slot element) — Chrome
                    // answers an all-zero DOMRect there. "null" stays reserved
                    // for an invalid nid, a failed layout run, or a connected
                    // node inserted during a borrowed burst cooldown, where
                    // the JS side falls back to the mock/CSS box estimator.
                    if has_epoch && !missing_in_borrowed {
                        "[0,0,0,0]".into()
                    } else {
                        "null".into()
                    }
                }
            }
        }
        // Elements in paint order (ascending), from the same layout run as
        // `layout_rect`. Backs elementFromPoint: document order is not paint
        // order once positioned z-index siblings hoist out of it (obscura
        // #738). Boxless inline wrappers are absent — the JS side ranks
        // them with their nearest boxed ancestor.
        #[cfg(feature = "screenshot")]
        "paint_order" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("[]".into());
            }
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let order = gs
                .layout_cache
                .borrow()
                .as_ref()
                .and_then(
                    |(e, (_, o, ..))| {
                        if *e == epoch {
                            Some(o.clone())
                        } else {
                            None
                        }
                    },
                );
            let order = order.unwrap_or_default();
            let mut s = String::with_capacity(order.len() * 8 + 2);
            s.push('[');
            for (i, id) in order.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&id.raw().to_string());
            }
            s.push(']');
            s
        }
        // Per-element LOCAL geometry (blitz #663 family): the pre-map
        // border box and the element's TOTAL accumulated paint map as
        // "[x,y,w,h,a,b,c,d,e,f]", or "null" for a boxless element or a
        // failed run. Backs offsetX/Y inverse mapping and exact-shape hit
        // testing — the JS side rejects hit points that fall inside the
        // element's axis-aligned bounding box but outside the true
        // transformed shape.
        #[cfg(feature = "screenshot")]
        "local_geom" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let guard = gs.layout_cache.borrow();
            let geom = guard.as_ref().and_then(|(e, run)| {
                if *e == epoch {
                    run.4.get(&nid).copied()
                } else {
                    None
                }
            });
            drop(guard);
            match geom {
                // Sticky v1: shift the border box and prepend the shift onto
                // the TOTAL map's e/f (T·M — a document-space translate, the
                // same fold the paint side composes into a bracket), so
                // offset inverse-mapping and exact-shape hit tests land on
                // the visual geometry.
                Some(([x, y, w, h], [a, b, c, d, e, f])) => {
                    let sh = *sticky_shifts(gs, dom).get(&nid).unwrap_or(&[0.0, 0.0]);
                    format!(
                        "[{},{},{},{},{},{},{},{},{},{}]",
                        x + sh[0],
                        y + sh[1],
                        w,
                        h,
                        a,
                        b,
                        c,
                        d,
                        e + sh[0],
                        f + sh[1]
                    )
                }
                None => "null".into(),
            }
        }
        // getBoundingClientRect / getClientRects inside a fabricated iframe
        // document (obscura #976): a sync-created contentDocument is an
        // orphan Rust DOM subtree the main run's rect map never covers, so
        // the main-document `layout_rect` answered all zeros. This sub-run
        // answers in the IFRAME'S OWN viewport (the 300x150 default box the
        // fabricated _IframeWindow publishes), matching Chrome — which
        // measures iframe-doc elements against the iframe's viewport with no
        // coordinate stitching into the host page. arg1 must belong to an
        // orphan subtree; the walk reaching the document node means a
        // main-document element was misrouted here (the JS side only calls
        // this through the iframe-doc marker) and gets "null".
        #[cfg(feature = "screenshot")]
        "iframe_layout_rect" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            let mut root = nid;
            while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
                root = p;
            }
            if root == dom.document() {
                return Ok("null".into());
            }
            let (vw, vh) = parse_iframe_viewport(&arg2);
            let run = iframe_layout_run(gs, dom, root, vw, vh);
            match run.0.get(&nid) {
                Some(&[x, y, w, h]) => format!("[{},{},{},{}]", x, y, w, h),
                // A fresh run without the nid = boxless element in the iframe
                // doc (display:none, …) — the same all-zero DOMRect contract
                // the main-document `layout_rect` serves.
                None => "[0,0,0,0]".into(),
            }
        }
        // The event-coordinate surface (offsetX/Y inverse mapping, exact
        // hit shapes) inside a fabricated iframe document — same 10-tuple
        // wire format as `local_geom`, served from the iframe-subtree run.
        #[cfg(feature = "screenshot")]
        "iframe_local_geom" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            let mut root = nid;
            while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
                root = p;
            }
            if root == dom.document() {
                return Ok("null".into());
            }
            let (vw, vh) = parse_iframe_viewport(&arg2);
            let run = iframe_layout_run(gs, dom, root, vw, vh);
            match run.4.get(&nid) {
                Some(&([x, y, w, h], [a, b, c, d, e, f])) => {
                    format!(
                        "[{},{},{},{},{},{},{},{},{},{}]",
                        x, y, w, h, a, b, c, d, e, f
                    )
                }
                None => "null".into(),
            }
        }
        // Pre-transform content-box + affine paint matrix + border/padding inset
        // for an <iframe> host element in either the main document (arg2 == "")
        // or a parent iframe document (arg2 == "pw,ph"):
        // `[bx, by, cw, ch, a, b, c, d, ex, ey, shx, shy, bl_pl, bt_pt, fixed]`.
        #[cfg(feature = "screenshot")]
        "iframe_host_geom" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            let mut root = nid;
            while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
                root = p;
            }
            let in_main = root == dom.document();
            let extract =
                |run: &super::layout_run::LayoutRun, sh: [f32; 2], fixed: f32| -> String {
                    let (box_rect, mat) = match run.4.get(&nid) {
                        Some(&(r, m)) => (r, m),
                        None => match run.0.get(&nid) {
                            Some(&r) => (r, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
                            None => return "null".into(),
                        },
                    };
                    let [bx, by, bw, bh] = box_rect;
                    let [bt, br, bb, bl] = run.2.get(&nid).map(border_sides_px).unwrap_or([0.0; 4]);
                    let [pt, pr, pb, pl] =
                        run.2.get(&nid).map(padding_sides_px).unwrap_or([0.0; 4]);
                    let cw = (bw - bl - br - pl - pr).max(0.0);
                    let ch = (bh - bt - bb - pt - pb).max(0.0);
                    let [a, b, c, d, ex, ey] = mat;
                    format!(
                        "[{bx},{by},{cw},{ch},{a},{b},{c},{d},{ex},{ey},{},{},{},{},{fixed}]",
                        sh[0],
                        sh[1],
                        bl + pl,
                        bt + pt
                    )
                };
            if in_main {
                let epoch = dom.layout_epoch();
                ensure_layout_run(gs, dom, epoch);
                let sh = *sticky_shifts(gs, dom).get(&nid).unwrap_or(&[0.0, 0.0]);
                let guard = gs.layout_cache.borrow();
                match guard.as_ref().filter(|(e, _)| *e == epoch) {
                    Some((_, run)) => {
                        let fixed = if is_in_viewport_fixed_subtree(dom, &run.2, nid) {
                            1.0
                        } else {
                            0.0
                        };
                        extract(run, sh, fixed)
                    }
                    None => "null".into(),
                }
            } else {
                let (pw, ph) = parse_iframe_viewport(&arg2);
                let run = iframe_layout_run(gs, dom, root, pw, ph);
                extract(&run, [0.0, 0.0], 0.0)
            }
        }
        // offsetX/offsetY for a hit at a document-space point (arg2
        // "docX,docY" — client + scroll) on element arg1 (blitz #663
        // family): the point inverse-maps through the element's TOTAL
        // accumulated map into its local space, minus the padding-edge
        // origin. Singular or non-finite maps answer "null"; the JS side
        // keeps its constructor defaults there.
        #[cfg(feature = "screenshot")]
        "event_offset" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            let Some((px, py)) = arg2.split_once(',').and_then(|(xs, ys)| {
                let x = xs.trim().parse::<f32>().ok()?;
                let y = ys.trim().parse::<f32>().ok()?;
                Some((x, y))
            }) else {
                return Ok("null".into());
            };
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let guard = gs.layout_cache.borrow();
            let Some((_, run)) = guard.as_ref().filter(|(e, _)| *e == epoch) else {
                return Ok("null".into());
            };
            let Some(&([bx, by, _, _], [a, b, c, d, ex, ey])) = run.4.get(&nid) else {
                return Ok("null".into());
            };
            let det = a * d - b * c;
            if det.abs() < 1e-9 {
                return Ok("null".into());
            }
            let lx = (d * (px - ex) - c * (py - ey)) / det;
            let ly = (a * (py - ey) - b * (px - ex)) / det;
            if !lx.is_finite() || !ly.is_finite() {
                return Ok("null".into());
            }
            // Padding edge = border box origin + border + padding on each
            // axis. Px dominates click targets; percent/calc sides answer
            // 0 there (v1 boundary — those elements keep working, just
            // without the sub-box nudge).
            let edge = |len: &Option<diting_css::Length>| match len {
                Some(diting_css::Length::Px(v)) => *v,
                _ => 0.0,
            };
            if let Some(style) = run.2.get(&nid) {
                let ox = lx - bx - edge(&style.border_width.left) - edge(&style.padding.left);
                let oy = ly - by - edge(&style.border_width.top) - edge(&style.padding.top);
                format!("[{},{}]", ox, oy)
            } else {
                format!("[{},{}]", lx - bx, ly - by)
            }
        }
        #[cfg(feature = "screenshot")]
        "is_viewport_fixed" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("0".into());
            }
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("0".into());
            };
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let is_fixed = gs
                .layout_cache
                .borrow()
                .as_ref()
                .filter(|(e, _)| *e == epoch)
                .is_some_and(|(_, run)| is_in_viewport_fixed_subtree(dom, &run.2, nid));
            if is_fixed {
                "1".into()
            } else {
                "0".into()
            }
        }
        // CSSOM View §7.1 / §7.2 box metrics: `[clientTop, clientLeft, clientWidth,
        // clientHeight, offsetTop, offsetLeft]` from pre-transform layout geometry.
        #[cfg(feature = "screenshot")]
        "client_offset_geom" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let shifts = sticky_shifts(gs, dom);
            let guard = gs.layout_cache.borrow();
            let Some((_, run)) = guard.as_ref().filter(|(e, _)| *e == epoch) else {
                return Ok("null".into());
            };
            let box_rect = run
                .4
                .get(&nid)
                .map(|(r, _)| *r)
                .or_else(|| run.0.get(&nid).copied());
            let Some([bx, by, bw, bh]) = box_rect else {
                if gs.layout_burst_borrowed.get()
                    && !run.2.contains_key(&nid)
                    && dom.is_connected(nid)
                {
                    return Ok("null".into());
                }
                return Ok("[0,0,0,0,0,0]".into());
            };
            let scrolls = dom.scroll_offsets();
            let unscrolled_shift = |id: NodeId| -> [f32; 2] {
                let mut sh = shifts.get(&id).copied().unwrap_or([0.0, 0.0]);
                if !scrolls.is_empty() {
                    let gated = {
                        let mut g = false;
                        let mut c = Some(id);
                        while let Some(a) = c {
                            if run.2.get(&a).is_some_and(|s| {
                                s.position == Some(diting_css::PositionMode::Fixed)
                                    || s.effective_transform().is_some()
                            }) {
                                g = true;
                                break;
                            }
                            c = dom.get_node(a).and_then(|nd| nd.parent);
                        }
                        g
                    };
                    if !gated {
                        let mut cur = dom.get_node(id).and_then(|nd| nd.parent);
                        while let Some(anc) = cur {
                            if let Some(o) = scrolls.get(&anc) {
                                if (o[0] != 0.0 || o[1] != 0.0)
                                    && is_element_scroller(dom, &run.0, &run.2, anc)
                                {
                                    sh[0] += o[0];
                                    sh[1] += o[1];
                                }
                            }
                            cur = dom.get_node(anc).and_then(|nd| nd.parent);
                        }
                    }
                }
                sh
            };
            let sh = unscrolled_shift(nid);
            let (lx, ly) = (bx + sh[0], by + sh[1]);
            let style = run.2.get(&nid);
            let (ct, cl, cw, ch) = match style {
                Some(st) if is_non_replaced_inline(dom, nid, st) => (0, 0, 0, 0),
                Some(st) => {
                    let [bt, br, bb, bl] = border_sides_px(st);
                    // Classic scrollbars/gutters sit inside the border and
                    // outside the client box (CSSOM View §7.1).
                    let [ut, ur, ub, ul] = st
                        .used_scrollbar
                        .map_or([0.0; 4], |u| [u.top, u.right, u.bottom, u.left]);
                    (
                        (bt + ut).round() as i32,
                        (bl + ul).round() as i32,
                        (bw - bl - br - ul - ur).max(0.0).round() as i32,
                        (bh - bt - bb - ut - ub).max(0.0).round() as i32,
                    )
                }
                None => (0, 0, bw.max(0.0).round() as i32, bh.max(0.0).round() as i32),
            };
            let mut ox = 0.0f32;
            let mut oy = 0.0f32;
            if let Some(op_nid) = parse_nid(&arg2) {
                let is_body = dom
                    .with_node(op_nid, |n| {
                        n.as_element()
                            .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("body"))
                    })
                    .unwrap_or(false);
                let op_pos = run.2.get(&op_nid).and_then(|s| s.position);
                let is_static_body =
                    is_body && matches!(op_pos, None | Some(diting_css::PositionMode::Static));
                if !is_static_body {
                    if let Some([px, py, _, _]) = run
                        .4
                        .get(&op_nid)
                        .map(|(r, _)| *r)
                        .or_else(|| run.0.get(&op_nid).copied())
                    {
                        let psh = unscrolled_shift(op_nid);
                        if is_body {
                            ox = px + psh[0];
                            oy = py + psh[1];
                        } else {
                            let [pbt, _, _, pbl] =
                                run.2.get(&op_nid).map(border_sides_px).unwrap_or([0.0; 4]);
                            ox = px + psh[0] + pbl;
                            oy = py + psh[1] + pbt;
                        }
                    }
                }
            }
            let ot = (ly - oy).round() as i32;
            let ol = (lx - ox).round() as i32;
            format!("[{ct},{cl},{cw},{ch},{ot},{ol}]")
        }
        _ => return Err((arg1, arg2)),
    })
}

/// `op_dom` family: scroll extents/containers and computed style.
#[cfg_attr(not(feature = "screenshot"), allow(unused_variables))] // only the null stubs remain
pub(crate) fn dom_cmd_scroll_style(
    gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        // CSSOM scrollWidth/scrollHeight for one element as "[w,h]", from
        // the same layout run as `layout_rect`: the element's own box
        // unioned with every laid-out DOM descendant's overflow extent
        // relative to the element's origin (blitz #444 — scroll ranges that
        // ignore overflowing content clamp agents out of the bottom of the
        // page). html/body additionally clamp up to the viewport: Chrome's
        // scrolling area is never smaller than the window, while its
        // client* stay the viewport contract. Element boxes carry the
        // content extent (blocks include their text, abspos kids have their
        // own rects), so the element-rect walk approximates the CSSOM
        // scrollable overflow region without per-margin-box geometry.
        #[cfg(feature = "screenshot")]
        "scroll_extent" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            let mut root = nid;
            while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
                root = p;
            }
            if root != dom.document() && !arg2.is_empty() {
                let (vw, vh) = parse_iframe_viewport(&arg2);
                let run = iframe_layout_run(gs, dom, root, vw, vh);
                let Some(&[ox, oy, ow, oh]) = run.0.get(&nid) else {
                    return Ok("null".into());
                };
                let (mut max_w, mut max_h) = (ow, oh);
                let mut stack = dom.children(nid);
                while let Some(cur) = stack.pop() {
                    if is_viewport_fixed(dom, &run.2, cur, nid) {
                        continue;
                    }
                    stack.extend(dom.children(cur));
                    if let Some(&[x, y, w, h]) = run.0.get(&cur) {
                        max_w = max_w.max((x + w - ox).max(0.0));
                        max_h = max_h.max((y + h - oy).max(0.0));
                    }
                }
                return Ok(format!("[{max_w},{max_h}]"));
            }
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let guard = gs.layout_cache.borrow();
            let Some((_, (rects, _, styles, items, _, _, _))) =
                guard.as_ref().filter(|(e, _)| *e == epoch)
            else {
                return Ok("null".into());
            };
            let Some(&[ox, oy, ow, oh]) = rects.get(&nid) else {
                return Ok("null".into());
            };
            let is_root = dom
                .with_node(nid, |n| {
                    n.as_element()
                        .map(|e| matches!(e.local.to_ascii_lowercase().as_str(), "html" | "body"))
                })
                .flatten()
                .unwrap_or(false);
            // The scrolling area never undercuts the client box: the border
            // box less any classic bars/gutters the box reserves.
            let reserved = styles
                .get(&nid)
                .and_then(|st| st.used_scrollbar)
                .filter(|_| !is_root)
                .unwrap_or_default();
            let mut max_w = ow - reserved.left - reserved.right;
            let mut max_h = oh - reserved.top - reserved.bottom;
            let mut stack = dom.children(nid);
            while let Some(cur) = stack.pop() {
                // blitz#841: a viewport-fixed box never contributes to any
                // scroller's overflow — its containing block is the viewport,
                // so its (possibly transformed) rect must stay out of the
                // union. The whole subtree skips: everything under it is
                // pinned with it.
                if is_viewport_fixed(dom, styles, cur, nid) {
                    continue;
                }
                stack.extend(dom.children(cur));
                if let Some(&[x, y, w, h]) = rects.get(&cur) {
                    max_w = max_w.max((x + w - ox).max(0.0));
                    max_h = max_h.max((y + h - oy).max(0.0));
                }
            }
            // An rtl box overflows leftwards; this engine lays the overflow
            // out left-anchored, so mirror it back into a width.
            if !is_root {
                if let Some(st) = styles.get(&nid) {
                    if st.direction == Some(diting_css::TextDirection::Rtl) {
                        let [_, br, _, bl] = border_sides_px(st);
                        let u = st.used_scrollbar.unwrap_or_default();
                        max_w = ow.max(max_w - (bl + u.left) + br + u.right);
                    }
                }
            }
            if is_root {
                let (mut vw, mut vh) = gs.viewport;
                // The scrolling area is never smaller than the client box:
                // the window less whatever the viewport's bars/gutters take.
                let html = dom
                    .children(dom.document())
                    .into_iter()
                    .find(|c| styles.contains_key(c));
                if let Some(u) = html
                    .and_then(|h| styles.get(&h))
                    .and_then(|st| st.used_scrollbar)
                {
                    vw = (vw - u.left - u.right).max(0.0);
                    vh = (vh - u.top - u.bottom).max(0.0);
                }
                max_w = max_w.max(vw);
                max_h = max_h.max(vh);
                // The element walk can't see bare text — html/body stretch
                // to the viewport, so a text-only body's ink never lifts the
                // union past vh and the page can't scroll past its first
                // screenful. Fold the Text items' wrap-model extent in (the
                // same fold `band_frame` applies, so JS scrollHeight and the
                // pump's clamp agree on the range).
                let (ink_w, ink_h) = diting_layout::paint::text_ink_extent(items);
                max_w = max_w.max(ink_w);
                max_h = max_h.max(ink_h);
            }
            // Viewport overflow propagation (blitz#880, css-overflow-3
            // §3.3): hidden/clip carried by the root element — its own or
            // handed up by the first body child — makes the viewport itself
            // unscrollable, so the scrolling area collapses to exactly the
            // viewport (Chrome: scrollingElement.scrollHeight ==
            // clientHeight there). Only the root-element query collapses;
            // body keeps its content extent (its used overflow became
            // `visible`). Same clamp `band_frame` applies, so the JS range
            // and the pump's stay in agreement.
            let is_html = dom
                .with_node(nid, |n| {
                    n.as_element()
                        .map(|e| e.local.to_ascii_lowercase().as_str() == "html")
                })
                .flatten()
                .unwrap_or(false);
            if is_html {
                let eff = diting_layout::effective_viewport_overflow(dom, styles, nid, |id| {
                    rects.contains_key(&id)
                });
                if matches!(
                    eff,
                    diting_css::Overflow::Hidden | diting_css::Overflow::Clip
                ) {
                    let (vw, vh) = gs.viewport;
                    max_w = vw;
                    max_h = vh;
                }
            }
            format!("[{},{}]", max_w, max_h)
        }
        // What the viewport (the `html` root of this document) reserves for
        // classic scrollbars/gutters, as `[vbar, hbar, left, right, top,
        // bottom]` px: the bar thicknesses actually showing, then the edge
        // reservations (bars plus `scrollbar-gutter`). The root's client box
        // is the window less the bars; its layout box is the window less the
        // reservations.
        #[cfg(feature = "screenshot")]
        "viewport_bars" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            let mut root = nid;
            while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
                root = p;
            }
            let fmt = |html: Option<NodeId>, styles: &HashMap<NodeId, diting_css::ComputedStyle>| {
                let u = html
                    .and_then(|h| styles.get(&h))
                    .and_then(|s| s.used_scrollbar)
                    .unwrap_or_default();
                format!(
                    "[{},{},{},{},{},{}]",
                    if u.vertical { u.thickness } else { 0.0 },
                    if u.horizontal { u.thickness } else { 0.0 },
                    u.left,
                    u.right,
                    u.top,
                    u.bottom
                )
            };
            let html_of = |styles: &HashMap<NodeId, diting_css::ComputedStyle>| {
                dom.children(root)
                    .into_iter()
                    .find(|c| styles.contains_key(c))
            };
            if root != dom.document() && !arg2.is_empty() {
                let (vw, vh) = parse_iframe_viewport(&arg2);
                let run = iframe_layout_run(gs, dom, root, vw, vh);
                return Ok(fmt(html_of(&run.2), &run.2));
            }
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let guard = gs.layout_cache.borrow();
            let Some((_, run)) = guard.as_ref().filter(|(e, _)| *e == epoch) else {
                return Ok("null".into());
            };
            fmt(html_of(&run.2), &run.2)
        }
        // Sticky v2: gate for the bootstrap's scrollTop/scrollLeft setters —
        // is this element a real scroll container the shift walk will
        // honor? "1"/"0"; bare builds answer "null" (falls through to the
        // catch-all below) and the JS side treats that as not-a-scroller.
        #[cfg(feature = "screenshot")]
        "is_scroll_container" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("0".into());
            }
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("0".into());
            };
            let mut root = nid;
            while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
                root = p;
            }
            if root != dom.document() && !arg2.is_empty() {
                let (vw, vh) = parse_iframe_viewport(&arg2);
                let run = iframe_layout_run(gs, dom, root, vw, vh);
                return Ok(if is_element_scroller(dom, &run.0, &run.2, nid) {
                    "1".into()
                } else {
                    "0".into()
                });
            }
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let guard = gs.layout_cache.borrow();
            let Some((_, (rects, _, styles, _, _, _, _))) =
                guard.as_ref().filter(|(e, _)| *e == epoch)
            else {
                return Ok("0".into());
            };
            if is_element_scroller(dom, rects, styles, nid) {
                "1".into()
            } else {
                "0".into()
            }
        }
        // Whole-subtree innerText in one native walk. The JS getter keeps
        // its per-node walker as a fallback for a cold/invalid node, but the
        // fetch hot path no longer pays several bridge crossings per node.
        #[cfg(feature = "screenshot")]
        "inner_text" => {
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            match super::inner_text::inner_text_native(gs, dom, nid) {
                Some(text) => serde_json::to_string(&text).unwrap_or_else(|_| "null".into()),
                None => "null".into(),
            }
        }
        // innerText's cascade read. The walk only consults display,
        // white-space, and text-transform; the full computed-style table
        // is a hundred properties plus used geometry, and building it once
        // per node held a GitHub-sized innerText past the fetch deadline.
        // Spellings come from the same serializer as `computed_style`.
        // visibility is not in that table, so it stays absent here too.
        #[cfg(feature = "screenshot")]
        "inner_text_style" => {
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            inner_text_style_json(gs, dom, nid)
        }
        // Compact Mock-layout width sizing hint from the cached CSS cascade:
        // returns an explicit CSS pixel width (e.g. "240"), "shrink" for
        // inline-level / boxless / multi-item horizontal flex-bar items,
        // "block" for viewport-spanning block containers, or "null".
        #[cfg(feature = "screenshot")]
        "mock_box_width" => {
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            super::mock_box::mock_box_width_hint(gs, dom, nid)
        }
        #[cfg(feature = "screenshot")]
        "mock_offset_top" => {
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            super::mock_box::mock_offset_top(gs, dom, nid)
        }
        // Cascaded computed values for one element as a single JSON object,
        // from the same style+layout run as layout_rect — the layer
        // getComputedStyle was missing: only inline styles were consulted,
        // so values from a <style> block (z-index, position, …) read back
        // as the initial value (obscura #738's companion trap). Snapshot
        // shape follows upstream's op_computed_style: one call returns the
        // whole table, so a style object costs one native round-trip
        // instead of one per property. Covers the layout-decision
        // properties the ComputedStyle carries (inline style attr is
        // folded in by compute_styles); unknown properties stay absent and
        // the JS caller falls through to its own tables. Used value for
        // width/height stays the bounding rect's job, so those are
        // deliberately not in the table.
        #[cfg(feature = "screenshot")]
        "computed_style" => {
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            // Pseudo-element face (batch 102): arg2 routes to the host's
            // cascaded ::before/::after styles. The JS wrapper validates the
            // argument (TypeError for anything not `::name` or a legacy
            // single-colon form), so anything non-empty reaching here answers
            // either a pseudo cascade or — for pseudos with no matching rule
            // and for `::name` forms the engine doesn't model — an
            // initial-value table, matching Chrome's no-throw posture.
            let pseudo_kind = match arg2.trim().to_ascii_lowercase().as_str() {
                "" => 0u8,
                "::before" | ":before" => 1,
                "::after" | ":after" => 2,
                _ => 3,
            };
            let cssom_tag = dom
                .with_node(nid, |n| {
                    n.as_element()
                        .map(|e| e.local.as_str().to_ascii_lowercase())
                })
                .flatten();
            let epoch = dom.layout_epoch();
            ensure_layout_run_needed(gs, dom, epoch, Some(nid));
            let viewport = gs.viewport;
            let style_and_cb = if gs.layout_policy.uses_real_layout() {
                gs.layout_cache.borrow().as_ref().and_then(|(e, r)| {
                    if *e != epoch {
                        return None;
                    }
                    let (rects, _, styles, _, local_geom, _, _) = r;
                    let style = styles.get(&nid).cloned();
                    // #242: percentage padding/margin resolves to used px against
                    // the containing block — Chrome's gCS posture. Pseudos share
                    // the host's containing block.
                    let cb = cb_inline_for(dom, rects, styles, nid, 8);
                    let cb_block = cssom_value::content_block_for(dom, rects, styles, nid, 8);
                    let sticky_port =
                        super::layout_run::sticky_scrollport(dom, rects, styles, nid, viewport);
                    let origin_box = local_geom.get(&nid).map(|(b, _)| (b[2], b[3]));
                    let placed = match (
                        local_geom.get(&nid).map(|(b, _)| *b),
                        cssom_value::cb_pad_box(dom, rects, styles, nid, viewport),
                    ) {
                        (Some(border), Some(cb_box)) => {
                            Some(cssom_value::PlacedBox { border, cb: cb_box })
                        }
                        _ => None,
                    };
                    style.map(|s| (s, cb, cb_block, origin_box, placed, sticky_port))
                })
            } else {
                // Mock keeps the cascade and skips the box tree, so there is
                // no containing-block width to resolve percentages against.
                gs.style_cache.borrow().as_ref().and_then(|(e, styles)| {
                    if *e != epoch {
                        return None;
                    }
                    styles
                        .get(&nid)
                        .cloned()
                        .map(|s| (s, None, None, None, None, viewport))
                })
            };
            match style_and_cb {
                Some((s, cb, cb_block, origin_box, placed, sticky_port)) => {
                    // The pseudo cascade lives on the host's ComputedStyle;
                    // a pseudo with no rule serializes the initial-value
                    // table rather than an empty declaration.
                    let pseudo_style = match pseudo_kind {
                        1 => s.pseudos.as_ref().and_then(|p| p.before.as_ref()).cloned(),
                        2 => s.pseudos.as_ref().and_then(|p| p.after.as_ref()).cloned(),
                        _ => None,
                    };
                    let (target, tag) = match pseudo_style {
                        Some(ps) => (ps, None),
                        None if pseudo_kind == 0 => (s, cssom_tag),
                        None => (diting_css::ComputedStyle::default(), None),
                    };
                    let mut obj = serde_json::Map::with_capacity(
                        cssom_value::COMPUTED_STYLE_PROPS.len() + target.custom.len(),
                    );
                    for prop in cssom_value::COMPUTED_STYLE_PROPS {
                        if let Some(v) = computed_style_value(&target, prop, tag.as_deref(), cb) {
                            obj.insert((*prop).to_string(), serde_json::Value::String(v));
                        }
                    }
                    // Custom properties ride the same snapshot (case-sensitive
                    // keys — the JS lookup skips its kebab-lowercase step for
                    // `--` names): getComputedStyle(el).getPropertyValue('--x').
                    for (k, v) in target.custom.iter() {
                        obj.insert(k.clone(), serde_json::Value::String(v.clone()));
                    }
                    for (k, v) in diting_css::props::missing_initials(&target.custom) {
                        obj.insert(k, serde_json::Value::String(v));
                    }
                    if pseudo_kind == 0 && (target.zoom_accum - 1.0).abs() > 1e-6 {
                        obj.insert(
                            "_zoom_accum".to_string(),
                            serde_json::Value::String(target.zoom_accum.to_string()),
                        );
                    }
                    // Insets and a resolved transform-origin. Pseudos have no
                    // box of their own, so they keep the specified spelling.
                    if pseudo_kind == 0 {
                        let used = cssom_value::used_geometry(
                            &target,
                            cb,
                            cb_block,
                            origin_box,
                            placed.as_ref(),
                            sticky_port,
                        );
                        if let Some(origin) = used.transform_origin {
                            obj.insert(
                                "transform-origin".to_string(),
                                serde_json::Value::String(origin),
                            );
                        }
                        for (name, value) in [
                            ("left", used.left),
                            ("top", used.top),
                            ("right", used.right),
                            ("bottom", used.bottom),
                        ] {
                            obj.insert(name.to_string(), serde_json::Value::String(value));
                        }
                        // A grid container's template rows/columns resolve to
                        // the used track list. A block keeps the specified
                        // spelling (`repeat()`, `1fr`), and so does
                        // `display: none`, which never becomes a grid box.
                        if target.display == Some(diting_css::Display::Grid) {
                            let tracks =
                                gs.geometry_cache
                                    .borrow()
                                    .as_ref()
                                    .and_then(|(e, solved, _)| {
                                        if *e == epoch {
                                            solved.used_grid_templates(nid)
                                        } else {
                                            None
                                        }
                                    });
                            if let Some((rows, cols)) = tracks {
                                obj.insert(
                                    "grid-template-rows".to_string(),
                                    serde_json::Value::String(rows),
                                );
                                obj.insert(
                                    "grid-template-columns".to_string(),
                                    serde_json::Value::String(cols),
                                );
                            }
                        }
                    }
                    serde_json::Value::Object(obj).to_string()
                }
                None => "null".into(),
            }
        }
        #[cfg(not(feature = "screenshot"))]
        "computed_style" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "inner_text_style" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "mock_box_width" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "mock_offset_top" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "layout_rect" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "paint_order" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "scroll_extent" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "viewport_bars" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "local_geom" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "event_offset" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "iframe_layout_rect" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "iframe_local_geom" => "null".into(),
        #[cfg(not(feature = "screenshot"))]
        "iframe_host_geom" => "null".into(),
        _ => return Err((arg1, arg2)),
    })
}

/// display / white-space / text-transform for one element, as a small
/// JSON object. `null` when the style cache has no row for it (the JS
/// walk then uses the tag defaults). Containing-block size is unused:
/// none of these three properties resolve a percentage.
#[cfg(feature = "screenshot")]
fn inner_text_style_json(gs: &JsState, dom: &DomTree, nid: diting_dom::NodeId) -> String {
    let cssom_tag = dom
        .with_node(nid, |n| {
            n.as_element()
                .map(|e| e.local.as_str().to_ascii_lowercase())
        })
        .flatten();
    let epoch = dom.layout_epoch();
    ensure_styles_needed(gs, dom, epoch, Some(nid));
    let style =
        gs.layout_cache
            .borrow()
            .as_ref()
            .and_then(|(e, run)| (*e == epoch).then(|| run.2.get(&nid).cloned()).flatten())
            .or_else(|| {
                gs.style_cache.borrow().as_ref().and_then(|(e, styles)| {
                    (*e == epoch).then(|| styles.get(&nid).cloned()).flatten()
                })
            });
    let Some(style) = style else {
        return "null".into();
    };
    let live_inline = gs.layout_burst_borrowed.get();
    let mut obj = serde_json::Map::with_capacity(3);
    for prop in ["display", "white-space", "text-transform"] {
        if prop == "display" && live_inline {
            if let Some(d) = super::mock_box::inline_display_override(dom, nid) {
                obj.insert("display".to_string(), serde_json::Value::String(d));
                continue;
            }
        }
        if let Some(v) = computed_style_value(&style, prop, cssom_tag.as_deref(), None) {
            obj.insert((*prop).to_string(), serde_json::Value::String(v));
        }
    }
    serde_json::Value::Object(obj).to_string()
}

/// Inline style string as an effective property map (lowercased names,
/// trimmed values, last declaration wins; colon-less garbage stays raw).
#[cfg(feature = "screenshot")]
pub(super) fn style_property_map(style: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for decl in diting_runtime::webidl::css_rules_parse_d1m::split_css_decls(style) {
        let (n, v) = decl.split_once(':').unwrap_or((decl.as_str(), ""));
        let n = n.trim().to_ascii_lowercase();
        if !n.is_empty() {
            map.insert(n, v.trim().to_string());
        }
    }
    map
}

/// Is a style-attribute write paint-only — every property whose effective
/// declaration differs (added, removed, or VALUE-changed) sits inside the
/// paint-only set {transform, opacity, translate, rotate, scale}? Those
/// feed no layout input, so the solve survives and only the collect half
/// re-runs. Anything else (padding, width, …) feeds the solve: a same-name
/// value rewrite used to pass a name-set diff vacuously and served the
/// stale solve (#220's two-rounds-different-heights); a missing side gets
/// the full drop.
#[cfg(feature = "screenshot")]
pub(crate) fn style_write_is_paint_only(old: Option<&str>, new: Option<&str>) -> bool {
    const PAINT_ONLY: [&str; 5] = ["transform", "opacity", "translate", "rotate", "scale"];
    let (Some(old), Some(new)) = (old, new) else {
        return false;
    };
    let old = style_property_map(old);
    let new = style_property_map(new);
    old.keys()
        .chain(new.keys())
        .all(|n| old.get(n) == new.get(n) || PAINT_ONLY.contains(&n.as_str()))
}

/// Can an attribute write never change computed style or layout on its own?
/// The inert set is focus/a11y/script hooks (obscura#983); the escape hatch
/// is the rule pool — a stylesheet selecting on the name (`[data-x]`)
/// disqualifies it. `None` for the pool means no layout run has happened
/// yet, so no cache exists to invalidate and skipping is free.
#[cfg(feature = "screenshot")]
pub(crate) fn attr_write_is_layout_inert(
    name: &str,
    selector_names: Option<&std::collections::HashSet<String>>,
) -> bool {
    let n = name.to_ascii_lowercase();
    let inert = matches!(
        n.as_str(),
        "tabindex" | "title" | "role" | "accesskey" | "draggable" | "spellcheck"
    ) || n.starts_with("data-")
        || n.starts_with("aria-");
    inert && !selector_names.is_some_and(|s| s.contains(n.as_str()))
}
