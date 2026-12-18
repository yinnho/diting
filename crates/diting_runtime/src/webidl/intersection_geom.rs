//! Pure geometry, margin parsing, layout-viewport, and ancestor clipping
//! helpers split out of `intersection_api.rs` (Cluster 1 / god-file hygiene).

use super::blob_form_d1e::{call_global, get_prop, v8_str};
use super::convert::{boolean, dom_string, double, fail, throw_dom_exception};
use super::finalize_window::{wm_get, wm_set};
use super::font_presence_d1l::display_none_rust;
use super::value_families::{call_method, is_instance_of_global, object_create};
use v8::{Local, PropertyAttribute};

/// Parse and normalize one CSS margin token (`px`, `%`, or absolute CSS length
/// `cm`/`mm`/`q`/`in`/`pt`/`pc`, converted to truncated `px` per W3C IO / Chrome).
fn normalize_margin_token(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let (num_s, unit, factor): (&str, &str, Option<f64>) = if let Some(r) = lower.strip_suffix("px")
    {
        (r, "px", None)
    } else if let Some(r) = lower.strip_suffix('%') {
        (r, "%", None)
    } else if let Some(r) = lower.strip_suffix("cm") {
        (r, "px", Some(96.0 / 2.54))
    } else if let Some(r) = lower.strip_suffix("mm") {
        (r, "px", Some(96.0 / 25.4))
    } else if let Some(r) = lower.strip_suffix('q') {
        (r, "px", Some(96.0 / 101.6))
    } else if let Some(r) = lower.strip_suffix("in") {
        (r, "px", Some(96.0))
    } else if let Some(r) = lower.strip_suffix("pt") {
        (r, "px", Some(96.0 / 72.0))
    } else {
        (lower.strip_suffix("pc")?, "px", Some(16.0))
    };

    let unsigned = num_s
        .strip_prefix('-')
        .or_else(|| num_s.strip_prefix('+'))
        .unwrap_or(num_s);
    let b = unsigned.as_bytes();
    if b.is_empty() {
        return None;
    }
    let mut i = 0usize;
    let mut has_digit = false;
    while i < b.len() && b[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac = i;
        while i < b.len() && b[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
        if !has_digit || i == frac {
            return None;
        }
    }
    if !has_digit || i != b.len() {
        return None;
    }

    if let Some(scale) = factor {
        let n = num_s.parse::<f64>().ok()?;
        if !n.is_finite() {
            return None;
        }
        let px = (n * scale).trunc() as i64;
        Some(format!("{px}px"))
    } else {
        // Keep exact original sign/digits for `px` and `%` (Chrome truth).
        let orig_num = &raw[..num_s.len()];
        Some(format!("{orig_num}{unit}"))
    }
}

pub(super) fn parse_margin(
    scope: &mut v8::PinScope<'_, '_>,
    raw: &str,
    pre: &str,
) -> Option<String> {
    let toks: Vec<&str> = raw.split_whitespace().collect();
    if toks.is_empty() {
        return Some("0px 0px 0px 0px".to_string());
    }
    if toks.len() > 4 {
        throw_dom_exception(
            scope,
            &format!("{pre}: rootMargin must be specified in absolute length units or percent."),
            "SyntaxError",
        );
        return None;
    }
    let mut norm = Vec::with_capacity(toks.len());
    for tok in toks {
        let Some(n) = normalize_margin_token(tok) else {
            throw_dom_exception(
                scope,
                &format!(
                    "{pre}: rootMargin must be specified in absolute length units or percent."
                ),
                "SyntaxError",
            );
            return None;
        };
        norm.push(n);
    }
    let t = &norm[0];
    let r = norm.get(1).unwrap_or(t);
    let b = norm.get(2).unwrap_or(t);
    let l = norm.get(3).unwrap_or(r);
    Some(format!("{t} {r} {b} {l}"))
}

pub(super) fn parse_margin_px(raw: &str, vw: f64, vh: f64) -> (f64, f64, f64, f64) {
    let mut vals = [0.0f64; 4];
    for (i, tok) in raw.split_whitespace().take(4).enumerate() {
        let base = if i == 0 || i == 2 { vh } else { vw };
        if let Some(n) = tok.strip_suffix("px").and_then(|s| s.parse::<f64>().ok()) {
            vals[i] = n;
        } else if let Some(p) = tok.strip_suffix('%').and_then(|s| s.parse::<f64>().ok()) {
            vals[i] = base * (p / 100.0);
        }
    }
    (vals[0], vals[1], vals[2], vals[3])
}

pub(super) fn ro_rect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rect: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    if rect.is_null_or_undefined() {
        return v8::null(scope).into();
    }
    let dk = v8::String::new(scope, "DOMRectReadOnly").unwrap();
    global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| call_method(scope, c, "fromRect", &[rect]))
        .unwrap_or_else(|| v8::null(scope).into())
}

pub(super) fn make_rect_init<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    for (k, v) in [("x", x), ("y", y), ("width", w), ("height", h)] {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = o.set(scope, ks.into(), v8::Number::new(scope, v).into());
    }
    o
}

pub(super) fn rect_nums(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
) -> (f64, f64, f64, f64) {
    let xk = v8::String::new(scope, "x").unwrap();
    let yk = v8::String::new(scope, "y").unwrap();
    let wk = v8::String::new(scope, "width").unwrap();
    let hk = v8::String::new(scope, "height").unwrap();
    let x = obj
        .get(scope, xk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let y = obj
        .get(scope, yk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let w = obj
        .get(scope, wk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let h = obj
        .get(scope, hk.into())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    (x, y, w, h)
}

/// Layout viewport dimensions for implicit root (excluding classic scrollbars):
/// `document.documentElement.clientWidth/clientHeight` with fallback to
/// `window.innerWidth/innerHeight` only when unavailable.
pub(super) fn implicit_root_viewport(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
) -> (f64, f64) {
    if let Some(Some((vw, vh))) =
        crate::dom_host::with_dom_host(scope, |h| h.implicit_root_viewport())
    {
        if vw.is_finite() && vw > 0.0 && vh.is_finite() && vh > 0.0 {
            return (vw, vh);
        }
    }
    let dk = v8::String::new(scope, "document").unwrap();
    let dek = v8::String::new(scope, "documentElement").unwrap();
    let cwk = v8::String::new(scope, "clientWidth").unwrap();
    let chk = v8::String::new(scope, "clientHeight").unwrap();
    let doc_el = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| d.get(scope, dek.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());

    let cw = doc_el
        .and_then(|de| de.get(scope, cwk.into()))
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n.is_finite() && n > 0.0);
    let ch = doc_el
        .and_then(|de| de.get(scope, chk.into()))
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n.is_finite() && n > 0.0);

    let iwk = v8::String::new(scope, "innerWidth").unwrap();
    let ihk = v8::String::new(scope, "innerHeight").unwrap();
    let vw = cw
        .or_else(|| {
            global
                .get(scope, iwk.into())
                .and_then(|v| v.number_value(scope))
                .filter(|&n| n.is_finite() && n > 0.0)
        })
        .unwrap_or(1280.0);
    let vh = ch
        .or_else(|| {
            global
                .get(scope, ihk.into())
                .and_then(|v| v.number_value(scope))
                .filter(|&n| n.is_finite() && n > 0.0)
        })
        .unwrap_or(720.0);
    (vw, vh)
}

#[derive(Clone, Copy)]
pub(super) struct ClipBox {
    pub pos_fixed: bool,
    pub ox_clips: bool,
    pub oy_clips: bool,
    pub is_scroll_container: bool,
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

pub(super) fn elem_overflow_clip_box_from_cs(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
    cs: Local<v8::Object>,
) -> Option<ClipBox> {
    let pos_fixed = cs_str(scope, cs, "position") == "fixed";
    let ox = cs_str(scope, cs, "overflowX");
    let oy = cs_str(scope, cs, "overflowY");
    let ox_clips = !ox.is_empty() && ox != "visible";
    let oy_clips = !oy.is_empty() && oy != "visible";
    let is_scroll_container = matches!(ox.as_str(), "hidden" | "scroll" | "auto" | "overlay")
        || matches!(oy.as_str(), "hidden" | "scroll" | "auto" | "overlay");
    let bcr = call_method(scope, el, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let (bx, by, bw, bh) = rect_nums(scope, bcr);
    if ox_clips || oy_clips {
        if let Some(g) =
            super::domcore_elem_box_d2::query_client_offset_geom(scope, global, el, false)
        {
            let z = super::domcore_elem_box_d2::query_node_css_zoom(scope, global, el);
            return Some(ClipBox {
                pos_fixed,
                ox_clips,
                oy_clips,
                is_scroll_container,
                x: bx + g[1] * z,
                y: by + g[0] * z,
                w: g[2] * z,
                h: g[3] * z,
            });
        }
    }
    Some(ClipBox {
        pos_fixed,
        ox_clips,
        oy_clips,
        is_scroll_container,
        x: bx,
        y: by,
        w: bw,
        h: bh,
    })
}

/// Walk one step up the flat tree (`assignedSlot` -> `parentNode` / `ShadowRoot.host`).
pub(super) fn flat_tree_parent<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ask = v8::String::new(scope, "assignedSlot").unwrap();
    if let Some(slot) = node
        .get(scope, ask.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if !slot.strict_equals(node.into()) {
            return Some(slot);
        }
    }
    let pnk = v8::String::new(scope, "parentNode").unwrap();
    let pn = node
        .get(scope, pnk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if pn.strict_equals(node.into()) {
        return None;
    }
    let ntk = v8::String::new(scope, "nodeType").unwrap();
    let nt = pn
        .get(scope, ntk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 1 {
        return Some(pn);
    }
    // ShadowRoot (nodeType == 11 with a `.host` Element)
    let hk = v8::String::new(scope, "host").unwrap();
    pn.get(scope, hk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|h| !h.strict_equals(node.into()))
}

/// True iff `node` is a strict shadow-including descendant of `ancestor`
/// (returns `false` when `node === ancestor`, per W3C IO §3.2.8).
pub(super) fn is_shadow_including_descendant(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    ancestor: Local<'_, v8::Object>,
) -> bool {
    if node.strict_equals(ancestor.into()) {
        return false;
    }
    let pnk = v8::String::new(scope, "parentNode").unwrap();
    let hk = v8::String::new(scope, "host").unwrap();
    let mut cur = node
        .get(scope, pnk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for _ in 0..4096 {
        let Some(p) = cur else {
            return false;
        };
        if p.strict_equals(ancestor.into()) {
            return true;
        }
        let next = p
            .get(scope, pnk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                p.get(scope, hk.into())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
        cur = next.filter(|n| !n.strict_equals(p.into()));
    }
    false
}

/// True iff `el` is connected to an active document (not detached and not in a
/// document created via `document.implementation.createHTMLDocument` with
/// `defaultView === null`).
pub(super) fn is_target_in_active_document(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    if let Some(nid) = super::domcore_node_d2::nid_i32(scope, el) {
        if crate::dom_host::with_dom_host(scope, |h| h.is_connected(nid)) == Some(true) {
            return true;
        }
    }
    let conn_k = v8::String::new(scope, "isConnected").unwrap();
    let is_conn = el
        .get(scope, conn_k.into())
        .is_none_or(|v| v.boolean_value(scope));
    if !is_conn {
        return false;
    }
    let odk = v8::String::new(scope, "ownerDocument").unwrap();
    if let Some(doc) = el
        .get(scope, odk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let dvk = v8::String::new(scope, "defaultView").unwrap();
        if let Some(dv) = doc.get(scope, dvk.into()) {
            if dv.is_null() {
                return false;
            }
        }
    }
    true
}

pub(super) fn has_display_none_in_chain(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let mut cur = Some(el);
    for _ in 0..4096 {
        let Some(node) = cur else {
            return false;
        };
        if display_none_rust(scope, global, node) {
            return true;
        }
        cur = flat_tree_parent(scope, node);
    }
    false
}

/// Snap sub-epsilon negative intervals (`clip_hi < clip_lo` due to IEEE-754
/// percentage rounding like `-91%` + `-9%`) to an empty non-negative line.
#[inline]
pub(super) fn snap_margin_collapse(lo: f64, hi: f64) -> (f64, f64) {
    if hi < lo && (lo - hi) < 1e-6 {
        (lo, lo)
    } else {
        (lo, hi)
    }
}

pub(super) struct RootClipContext<'s> {
    pub root_el: Option<Local<'s, v8::Object>>,
    pub root_has_box: bool,
    /// `rootBounds` after `rootMargin` (reported on `IntersectionObserverEntry.rootBounds`).
    pub rb_x0: f64,
    pub rb_y0: f64,
    pub rb_x1: f64,
    pub rb_y1: f64,
    /// Intersection clip rect after `rootMargin` + root `scrollMargin` (used for clipping).
    pub clip_x0: f64,
    pub clip_y0: f64,
    pub clip_x1: f64,
    pub clip_y1: f64,
    pub scroll_margin: String,
}

pub(super) struct TargetGeom {
    pub active: bool,
    pub rx: f64,
    pub ry: f64,
    pub rw: f64,
    pub rh: f64,
    pub ix0: f64,
    pub iy0: f64,
    pub iw: f64,
    pub ih: f64,
    pub overlaps: bool,
    pub ratio: f64,
    pub zero_root_bounds: bool,
    pub used_iframe: bool,
}

pub(super) fn evaluate_target_intersection(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    root_ctx: &RootClipContext<'_>,
    to: Local<v8::Object>,
    cache: &mut super::intersection_api::IoPassCache,
) -> TargetGeom {
    let active = is_target_in_active_document(scope, to);
    if !active {
        return TargetGeom {
            active: false,
            rx: 0.0,
            ry: 0.0,
            rw: 0.0,
            rh: 0.0,
            ix0: 0.0,
            iy0: 0.0,
            iw: 0.0,
            ih: 0.0,
            overlaps: false,
            ratio: 0.0,
            zero_root_bounds: true,
            used_iframe: false,
        };
    }

    if super::intersection_proj_d2::needs_iframe_projection(scope, global, root_ctx, to) {
        let (rx, ry, rw, rh) = cache.bcr(scope, to);
        return super::intersection_proj_d2::evaluate_iframe_chain_projection(
            scope, global, root_ctx, to, rx, ry, rw, rh, cache,
        );
    }

    let in_root_tree = root_ctx
        .root_el
        .is_none_or(|r| is_shadow_including_descendant(scope, to, r));
    let has_box = root_ctx.root_has_box && !cache.has_display_none_chain(scope, global, to);
    if !has_box {
        return TargetGeom {
            active: true,
            rx: 0.0,
            ry: 0.0,
            rw: 0.0,
            rh: 0.0,
            ix0: 0.0,
            iy0: 0.0,
            iw: 0.0,
            ih: 0.0,
            overlaps: false,
            ratio: 0.0,
            zero_root_bounds: true,
            used_iframe: false,
        };
    }

    let (rx, ry, rw, rh) = cache.bcr(scope, to);
    if !in_root_tree {
        return TargetGeom {
            active: true,
            rx,
            ry,
            rw,
            rh,
            ix0: 0.0,
            iy0: 0.0,
            iw: 0.0,
            ih: 0.0,
            overlaps: false,
            ratio: 0.0,
            zero_root_bounds: false,
            used_iframe: false,
        };
    }

    let tstyle = cache.eval_target_style(scope, global, to);
    if tstyle.deg_3d {
        return TargetGeom {
            active: true,
            rx,
            ry,
            rw,
            rh,
            ix0: 0.0,
            iy0: 0.0,
            iw: 0.0,
            ih: 0.0,
            overlaps: false,
            ratio: 0.0,
            zero_root_bounds: false,
            used_iframe: false,
        };
    }

    let mut ix0 = rx.max(root_ctx.clip_x0);
    let mut iy0 = ry.max(root_ctx.clip_y0);
    let mut ix1 = (rx + rw).min(root_ctx.clip_x1);
    let mut iy1 = (ry + rh).min(root_ctx.clip_y1);

    if let Some(ref cp_raw) = tstyle.clip_path {
        if let Some((px0, py0, px1, py1)) =
            super::intersection_proj_d2::parse_clip_path_bbox(cp_raw, rx, ry, rw, rh)
        {
            ix0 = ix0.max(px0);
            iy0 = iy0.max(py0);
            ix1 = ix1.min(px1);
            iy1 = iy1.min(py1);
        }
    }

    if !tstyle.pos_fixed || root_ctx.root_el.is_some() {
        if let Some(first_anc) = flat_tree_parent(scope, to) {
            match cache.eval_ancestor_chain_clip(
                scope,
                global,
                first_anc,
                root_ctx.root_el,
                &root_ctx.scroll_margin,
            ) {
                None => {
                    ix1 = ix0 - 1.0;
                }
                Some((ax0, ay0, ax1, ay1)) => {
                    ix0 = ix0.max(ax0);
                    iy0 = iy0.max(ay0);
                    ix1 = ix1.min(ax1);
                    iy1 = iy1.min(ay1);
                }
            }
        }
    }

    let overlaps = ix0 <= ix1 && iy0 <= iy1;
    let iw = if overlaps { (ix1 - ix0).max(0.0) } else { 0.0 };
    let ih = if overlaps { (iy1 - iy0).max(0.0) } else { 0.0 };
    let area = rw * rh;
    let ratio = if !overlaps {
        0.0
    } else if area <= 0.0
        || ((ix0 - rx).abs() < 0.05
            && (ix1 - (rx + rw)).abs() < 0.05
            && (iy0 - ry).abs() < 0.05
            && (iy1 - (ry + rh)).abs() < 0.05)
    {
        1.0
    } else {
        ((iw * ih) / area).clamp(0.0, 1.0)
    };

    TargetGeom {
        active: true,
        rx,
        ry,
        rw,
        rh,
        ix0,
        iy0,
        iw,
        ih,
        overlaps,
        ratio,
        zero_root_bounds: false,
        used_iframe: false,
    }
}

pub(super) struct ParsedIoInit<'s> {
    pub delay: f64,
    pub root: Local<'s, v8::Value>,
    pub root_margin: String,
    pub scroll_margin: String,
    pub thresholds: Vec<f32>,
    pub track_visibility: bool,
}

fn throw_enumerable_range_error(scope: &mut v8::PinScope<'_, '_>, pre: &str, msg: &str) {
    let m = v8::String::new(scope, msg).unwrap();
    let e = v8::Exception::range_error(scope, m);
    if let Ok(obj) = Local::<v8::Object>::try_from(e) {
        let mk = v8::String::new(scope, "message").unwrap();
        let full = v8::String::new(scope, &format!("{pre}: {msg}")).unwrap();
        let _ = obj.define_own_property(scope, mk.into(), full.into(), PropertyAttribute::NONE);
    }
    scope.throw_exception(e);
}

pub(super) fn parse_io_init<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    opt: Option<Local<'_, v8::Object>>,
    pre: &str,
) -> Option<ParsedIoInit<'s>> {
    let mut delay = 0.0_f64;
    let mut root: Local<'s, v8::Value> = v8::null(scope).into();
    let mut root_margin = "0px 0px 0px 0px".to_string();
    let mut scroll_margin = "0px 0px 0px 0px".to_string();
    let mut thresholds: Vec<f32> = vec![0.0];
    let mut track_visibility = false;

    if let Some(o) = opt {
        let rd = |k: &str| {
            format!("{pre}: Failed to read the '{k}' property from 'IntersectionObserverInit'")
        };
        let k = v8::String::new(scope, "delay").unwrap();
        let v = o.get(scope, k.into())?;
        if !v.is_undefined() {
            delay = double(scope, v, &rd("delay"))?;
        }
        let k = v8::String::new(scope, "root").unwrap();
        let v = o.get(scope, k.into())?;
        if !v.is_null_or_undefined() {
            if !is_instance_of_global(scope, global, v, "Element")
                && !is_instance_of_global(scope, global, v, "Document")
            {
                fail(
                    scope,
                    "The provided value is not of type '(Document or Element)'.",
                    Some(&rd("root")),
                );
                return None;
            }
            root = v;
        }
        let k = v8::String::new(scope, "rootMargin").unwrap();
        let v = o.get(scope, k.into())?;
        if !v.is_undefined() {
            let s = dom_string(scope, v, &rd("rootMargin"))?;
            root_margin = parse_margin(scope, &s, pre)?;
        }
        let k = v8::String::new(scope, "scrollMargin").unwrap();
        let v = o.get(scope, k.into())?;
        if !v.is_undefined() {
            let s = dom_string(scope, v, &rd("scrollMargin"))?;
            scroll_margin = parse_margin(scope, &s, pre)?;
        }
        let k = v8::String::new(scope, "threshold").unwrap();
        let v = o.get(scope, k.into())?;
        if !v.is_undefined() {
            let raw_list: Vec<Local<v8::Value>> =
                if v.is_object() && !v.is_null() && !v.is_function() {
                    let is_iter = Local::<v8::Object>::try_from(v)
                        .ok()
                        .and_then(|vo| {
                            let sym = v8::Symbol::get_iterator(scope);
                            vo.get(scope, sym.into())
                        })
                        .is_some_and(|f| f.is_function());
                    if is_iter {
                        super::blob_form_d1e::collect_iterable(scope, v)?
                    } else {
                        vec![v]
                    }
                } else {
                    vec![v]
                };
            let tp = rd("threshold");
            let mut parsed = Vec::with_capacity(raw_list.len());
            for el in raw_list {
                let n = double(scope, el, &tp)?;
                if !(0.0..=1.0).contains(&n) {
                    throw_enumerable_range_error(
                        scope,
                        pre,
                        "Threshold values must be numbers between 0 and 1",
                    );
                    return None;
                }
                parsed.push(n as f32);
            }
            parsed.sort_by(|a, b| a.total_cmp(b));
            if parsed.is_empty() {
                parsed.push(0.0);
            }
            thresholds = parsed;
        }
        let k = v8::String::new(scope, "trackVisibility").unwrap();
        let v = o.get(scope, k.into())?;
        if !v.is_undefined() {
            track_visibility = boolean(scope, v);
        }
    }

    Some(ParsedIoInit {
        delay,
        root,
        root_margin,
        scroll_margin,
        thresholds,
        track_visibility,
    })
}

pub(super) fn build_root_clip_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    cache: &mut super::intersection_api::IoPassCache,
) -> RootClipContext<'s> {
    let (vw, vh) = cache.viewport(scope, global);
    let root_k = v8::String::new(scope, "root").unwrap();
    let root_el = st
        .get(scope, root_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|o| is_instance_of_global(scope, global, (*o).into(), "Element"));
    let root_has_box = root_el.is_none_or(|el| {
        is_target_in_active_document(scope, el) && !cache.has_display_none_chain(scope, global, el)
    });
    if !root_has_box {
        return RootClipContext {
            root_el,
            root_has_box: false,
            rb_x0: 0.0,
            rb_y0: 0.0,
            rb_x1: 0.0,
            rb_y1: 0.0,
            clip_x0: 0.0,
            clip_y0: 0.0,
            clip_x1: 0.0,
            clip_y1: 0.0,
            scroll_margin: String::new(),
        };
    }
    let root_cs = root_el.and_then(|el| {
        call_global(scope, global, "getComputedStyle", &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    });
    let root_cb = root_el
        .zip(root_cs)
        .and_then(|(el, cs)| elem_overflow_clip_box_from_cs(scope, global, el, cs));
    let (rb_x, rb_y, rb_w, rb_h) = root_cb
        .map(|cb| (cb.x, cb.y, cb.w, cb.h))
        .unwrap_or((0.0, 0.0, vw, vh));
    let rmk = v8::String::new(scope, "rootMargin").unwrap();
    let rm_str = st
        .get(scope, rmk.into())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let (mt, mr, mb, ml) = parse_margin_px(&rm_str, rb_w, rb_h);
    let (mut rb_x0, mut rb_x1) = snap_margin_collapse(rb_x - ml, rb_x + rb_w + mr);
    let (mut rb_y0, mut rb_y1) = snap_margin_collapse(rb_y - mt, rb_y + rb_h + mb);
    if let Some(cs) = root_cs {
        if let Some((px0, py0, px1, py1)) = super::intersection_proj_d2::elem_clip_path_bbox_from_cs(
            scope, cs, rb_x, rb_y, rb_w, rb_h,
        ) {
            rb_x0 = rb_x0.max(px0 - ml);
            rb_x1 = rb_x1.min(px1 + mr);
            rb_y0 = rb_y0.max(py0 - mt);
            rb_y1 = rb_y1.min(py1 + mb);
        }
    }

    let smk = v8::String::new(scope, "scrollMargin").unwrap();
    let sm_str = st
        .get(scope, smk.into())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let root_is_scroller = root_el.is_none() || root_cb.is_some_and(|cb| cb.is_scroll_container);
    let (clip_x0, clip_x1, clip_y0, clip_y1) = if root_is_scroller {
        let (smt, smr, smb, sml) = parse_margin_px(&sm_str, rb_w, rb_h);
        let (cx0, cx1) = snap_margin_collapse(rb_x0 - sml, rb_x1 + smr);
        let (cy0, cy1) = snap_margin_collapse(rb_y0 - smt, rb_y1 + smb);
        (cx0, cx1, cy0, cy1)
    } else {
        (rb_x0, rb_x1, rb_y0, rb_y1)
    };
    RootClipContext {
        root_el,
        root_has_box: true,
        rb_x0,
        rb_y0,
        rb_x1,
        rb_y1,
        clip_x0,
        clip_y0,
        clip_x1,
        clip_y1,
        scroll_margin: sm_str,
    }
}

// ---------------------------------------------------------------------------
// Shared CSS box-model & ResizeObserver geometry helpers
// ---------------------------------------------------------------------------

pub(super) fn css_parse_px(s: &str) -> f64 {
    let t = s.trim();
    let num = t.strip_suffix("px").unwrap_or(t).trim();
    num.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
}

pub(super) fn cs_str(scope: &mut v8::PinScope<'_, '_>, cs: Local<v8::Object>, k: &str) -> String {
    get_prop(scope, cs, k)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

pub(super) fn cs_px(scope: &mut v8::PinScope<'_, '_>, cs: Local<v8::Object>, k: &str) -> f64 {
    css_parse_px(&cs_str(scope, cs, k))
}

pub(super) fn accum_css_zoom(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
) -> f64 {
    let mut z = 1.0f64;
    let mut cur = Some(el);
    for _ in 0..256 {
        let Some(node) = cur else {
            break;
        };
        if let Some(cs) = call_global(scope, global, "getComputedStyle", &[node.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Ok(n) = cs_str(scope, cs, "zoom").trim().parse::<f64>() {
                if n.is_finite() && n > 0.0 {
                    z *= n;
                }
            }
        }
        cur = flat_tree_parent(scope, node);
    }
    if z.is_finite() && z > 0.0 {
        z
    } else {
        1.0
    }
}

pub(super) fn query_local_geom_full(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
) -> Option<[f64; 10]> {
    let nid = super::domcore_node_d2::nid_i32(scope, el)?;
    if let Some(raw) =
        crate::dom_host::with_dom_host(scope, |h| h.dom_raw("local_geom", &nid.to_string(), ""))
    {
        return super::font_presence_d1l::parse_f64_array_str(&raw, false);
    }
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "local_geom");
    let a1 = v8_str(tc, &nid.to_string());
    let emp = v8_str(tc, "");
    let raw = call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), emp.into()])?;
    let val = if let Ok(s) = Local::<v8::String>::try_from(raw) {
        v8::json::parse(tc, s)?
    } else {
        raw
    };
    let arr = Local::<v8::Array>::try_from(val).ok()?;
    if arr.length() < 10 {
        return None;
    }
    let mut out = [0.0f64; 10];
    for (i, dst) in out.iter_mut().enumerate() {
        let v = arr.get_index(tc, i as u32)?.number_value(tc)?;
        if !v.is_finite() {
            return None;
        }
        *dst = v;
    }
    Some(out)
}

fn svg_attr_wh(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<v8::Object>,
    tag_lc: &str,
) -> Option<(f64, f64)> {
    let attr_f = |sc: &mut v8::PinScope<'_, '_>, name: &str| -> Option<f64> {
        let nm = v8_str(sc, name);
        let s = call_method(sc, el, "getAttribute", &[nm.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(sc))?;
        let n = css_parse_px(&s);
        n.is_finite().then_some(n)
    };
    match tag_lc {
        "circle" => {
            let r = attr_f(scope, "r")?;
            Some(((r * 2.0).max(0.0), (r * 2.0).max(0.0)))
        }
        "ellipse" => Some((
            (attr_f(scope, "rx").unwrap_or(0.0) * 2.0).max(0.0),
            (attr_f(scope, "ry").unwrap_or(0.0) * 2.0).max(0.0),
        )),
        "rect" | "image" | "foreignobject" => Some((
            attr_f(scope, "width")?.max(0.0),
            attr_f(scope, "height")?.max(0.0),
        )),
        "line" => Some((
            (attr_f(scope, "x2").unwrap_or(0.0) - attr_f(scope, "x1").unwrap_or(0.0)).abs(),
            (attr_f(scope, "y2").unwrap_or(0.0) - attr_f(scope, "y1").unwrap_or(0.0)).abs(),
        )),
        _ => None,
    }
}

fn is_replaced_inline_tag(tag_uc: &str) -> bool {
    matches!(
        tag_uc,
        "IMG"
            | "INPUT"
            | "BUTTON"
            | "SELECT"
            | "TEXTAREA"
            | "CANVAS"
            | "VIDEO"
            | "AUDIO"
            | "IFRAME"
            | "OBJECT"
            | "EMBED"
            | "SVG"
            | "MATH"
            | "PROGRESS"
            | "METER"
    )
}

use super::intersection_api::observer_cache::{RoMetrics, RoPassCache};

pub(super) fn measure_resize_target(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    target: Local<v8::Object>,
    cache: &mut RoPassCache,
) -> RoMetrics {
    let target_nid = super::domcore_node_d2::nid_i32(scope, target);
    if let Some(m) = target_nid.and_then(|id| cache.metrics.get(&id).copied()) {
        return m;
    }
    let zero = RoMetrics {
        pad_l: 0.0,
        pad_t: 0.0,
        cw: 0.0,
        ch: 0.0,
        c_inl: 0.0,
        c_blk: 0.0,
        b_inl: 0.0,
        b_blk: 0.0,
        dp_inl: 0.0,
        dp_blk: 0.0,
    };
    let connected = target_nid
        .and_then(|id| crate::dom_host::with_dom_host(scope, |h| h.is_connected(id)))
        .filter(|&c| c)
        .unwrap_or_else(|| {
            get_prop(scope, target, "isConnected").is_some_and(|v| v.boolean_value(scope))
        });
    if !connected || cache.has_display_none_chain(scope, global, target) {
        if let Some(id) = target_nid {
            cache.metrics.insert(id, zero);
        }
        return zero;
    }
    let cs = call_global(scope, global, "getComputedStyle", &[target.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let display = cs.map(|c| cs_str(scope, c, "display")).unwrap_or_default();
    if display == "none" || display == "contents" {
        if let Some(id) = target_nid {
            cache.metrics.insert(id, zero);
        }
        return zero;
    }
    let wm = cs
        .map(|c| cs_str(scope, c, "writingMode"))
        .unwrap_or_default();
    let is_vert = matches!(
        wm.as_str(),
        "vertical-rl" | "vertical-lr" | "sideways-rl" | "sideways-lr"
    );
    let dpr = cache.dpr(scope, global);
    let zoom = if super::font_presence_d1l::is_iframe_doc_fast(scope, global, target) {
        accum_css_zoom(scope, global, target)
    } else {
        super::domcore_elem_box_d2::query_node_css_zoom(scope, global, target)
    };
    let ns = get_prop(scope, target, "namespaceURI")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let tag = get_prop(scope, target, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let tag_lc = tag.to_ascii_lowercase();
    if ns == "http://www.w3.org/2000/svg" && tag_lc != "svg" {
        let (sw, sh) = svg_attr_wh(scope, target, &tag_lc)
            .or_else(|| {
                query_local_geom_full(scope, global, target)
                    .map(|g| (g[2].max(0.0) / zoom, g[3].max(0.0) / zoom))
            })
            .or_else(|| {
                call_method(scope, target, "getBoundingClientRect", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .map(|r| {
                        let (_, _, w, h) = rect_nums(scope, r);
                        (w / zoom, h / zoom)
                    })
            })
            .unwrap_or((0.0, 0.0));
        let (inl, blk) = if is_vert { (sh, sw) } else { (sw, sh) };
        let scale = dpr * zoom;
        let out = RoMetrics {
            pad_l: 0.0,
            pad_t: 0.0,
            cw: sw,
            ch: sh,
            c_inl: inl,
            c_blk: blk,
            b_inl: inl,
            b_blk: blk,
            dp_inl: (inl * scale).round(),
            dp_blk: (blk * scale).round(),
        };
        if let Some(id) = target_nid {
            cache.metrics.insert(id, out);
        }
        return out;
    }
    if display == "inline" && !is_replaced_inline_tag(&tag.to_ascii_uppercase()) {
        if let Some(id) = target_nid {
            cache.metrics.insert(id, zero);
        }
        return zero;
    }
    let (raw_bw, raw_bh) = query_local_geom_full(scope, global, target)
        .map(|g| (g[2].max(0.0), g[3].max(0.0)))
        .or_else(|| {
            call_method(scope, target, "getBoundingClientRect", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|r| {
                    let (_, _, w, h) = rect_nums(scope, r);
                    (w, h)
                })
        })
        .unwrap_or((0.0, 0.0));
    let bw = (raw_bw / zoom).max(0.0);
    let bh = (raw_bh / zoom).max(0.0);
    let (pt, pr, pb, pl, bt, br, bb, bl) =
        cs.map_or((0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0), |c| {
            (
                cs_px(scope, c, "paddingTop"),
                cs_px(scope, c, "paddingRight"),
                cs_px(scope, c, "paddingBottom"),
                cs_px(scope, c, "paddingLeft"),
                cs_px(scope, c, "borderTopWidth"),
                cs_px(scope, c, "borderRightWidth"),
                cs_px(scope, c, "borderBottomWidth"),
                cs_px(scope, c, "borderLeftWidth"),
            )
        });
    let may_have_scrollbar = cs.is_none_or(|c| {
        matches!(tag_lc.as_str(), "html" | "body" | "textarea" | "select")
            || matches!(
                cs_str(scope, c, "overflowX").as_str(),
                "scroll" | "auto" | "hidden" | "overlay"
            )
            || matches!(
                cs_str(scope, c, "overflowY").as_str(),
                "scroll" | "auto" | "hidden" | "overlay"
            )
    });
    let (sb_x, sb_y) =
        if may_have_scrollbar {
            super::domcore_elem_box_d2::query_client_offset_geom(scope, global, target, false)
                .map_or((0.0, 0.0), |g| {
                    let inner_w = (bw - bl - br).max(0.0);
                    let inner_h = (bh - bt - bb).max(0.0);
                    let dx = inner_w - g[2];
                    let dy = inner_h - g[3];
                    (
                        if dx > 1.5 { dx } else { 0.0 },
                        if dy > 1.5 { dy } else { 0.0 },
                    )
                })
        } else {
            (0.0, 0.0)
        };
    let cw = (bw - bl - br - pl - pr - sb_x).max(0.0);
    let ch = (bh - bt - bb - pt - pb - sb_y).max(0.0);
    let (c_inl, c_blk, b_inl, b_blk) = if is_vert {
        (ch, cw, bh, bw)
    } else {
        (cw, ch, bw, bh)
    };
    let scale = dpr * zoom;
    let out = RoMetrics {
        pad_l: pl,
        pad_t: pt,
        cw,
        ch,
        c_inl,
        c_blk,
        b_inl,
        b_blk,
        dp_inl: (c_inl * scale).round(),
        dp_blk: (c_blk * scale).round(),
    };
    if let Some(id) = target_nid {
        cache.metrics.insert(id, out);
    }
    out
}

fn mk_frozen_ro_size<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    size_proto: Local<'_, v8::Object>,
    size_wm: Local<'_, v8::Object>,
    inline_sz: f64,
    block_sz: f64,
) -> Local<'s, v8::Value> {
    let arr = v8::Array::new(scope, 1);
    if let Some(sz) = object_create(scope, size_proto) {
        let vals = v8::Array::new(scope, 2);
        vals.set_index(scope, 0, v8::Number::new(scope, inline_sz).into());
        vals.set_index(scope, 1, v8::Number::new(scope, block_sz).into());
        wm_set(scope, size_wm, sz.into(), vals.into());
        arr.set_index(scope, 0, sz.into());
    }
    if let Some(obj_c) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(frozen) = call_method(scope, obj_c, "freeze", &[arr.into()]) {
            return frozen;
        }
    }
    arr.into()
}

pub(super) fn build_resize_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    sent: Option<Local<v8::Object>>,
    boxes: Option<Local<v8::Object>>,
    target: Local<v8::Object>,
    cache: &mut RoPassCache,
) -> Option<Local<'s, v8::Object>> {
    let m = measure_resize_target(scope, global, target, cache);
    let box_mode = boxes
        .and_then(|wm| wm_get(scope, wm, target.into()))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "content-box".to_string());
    let key = match box_mode.as_str() {
        "border-box" => format!("b:{:.4}x{:.4}", m.b_inl, m.b_blk),
        "device-pixel-content-box" => format!("d:{}x{}", m.dp_inl, m.dp_blk),
        _ => format!("c:{:.4}x{:.4}", m.c_inl, m.c_blk),
    };
    if let Some(wm) = sent {
        if let Some(prev) = wm_get(scope, wm, target.into()) {
            if prev.is_string() && prev.to_rust_string_lossy(scope) == key {
                return None;
            }
        }
        let ks = v8_str(scope, &key);
        wm_set(scope, wm, target.into(), ks.into());
    }
    let entry_proto = Local::<v8::Object>::try_from(ctx.get_index(scope, 0)?).ok()?;
    let entry_wm = Local::<v8::Object>::try_from(ctx.get_index(scope, 1)?).ok()?;
    let size_proto = Local::<v8::Object>::try_from(ctx.get_index(scope, 2)?).ok()?;
    let size_wm = Local::<v8::Object>::try_from(ctx.get_index(scope, 3)?).ok()?;
    let cr = get_prop(scope, global, "DOMRectReadOnly")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| {
            let x = v8::Number::new(scope, m.pad_l);
            let y = v8::Number::new(scope, m.pad_t);
            let w = v8::Number::new(scope, m.cw);
            let h = v8::Number::new(scope, m.ch);
            c.new_instance(scope, &[x.into(), y.into(), w.into(), h.into()])
        })
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    let cbox = mk_frozen_ro_size(scope, global, size_proto, size_wm, m.c_inl, m.c_blk);
    let bbox = mk_frozen_ro_size(scope, global, size_proto, size_wm, m.b_inl, m.b_blk);
    let dbox = mk_frozen_ro_size(scope, global, size_proto, size_wm, m.dp_inl, m.dp_blk);
    let entry = object_create(scope, entry_proto)?;
    let vals = v8::Array::new(scope, 5);
    vals.set_index(scope, 0, target.into());
    vals.set_index(scope, 1, cr);
    vals.set_index(scope, 2, cbox);
    vals.set_index(scope, 3, bbox);
    vals.set_index(scope, 4, dbox);
    wm_set(scope, entry_wm, entry.into(), vals.into());
    Some(entry)
}

pub(super) fn color_is_visible(raw: &str) -> bool {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s == "transparent" || s == "none" {
        return false;
    }
    if let Some(args) = super::intersection_proj_d2::extract_fn_args(&s, "rgba")
        .or_else(|| super::intersection_proj_d2::extract_fn_args(&s, "rgb"))
    {
        if let Some((_, alpha_s)) = args.split_once('/') {
            let a = alpha_s.trim();
            if let Some(p) = a.strip_suffix('%') {
                return p.trim().parse::<f64>().is_ok_and(|v| v > 0.0);
            }
            return a.parse::<f64>().is_ok_and(|v| v > 0.0);
        }
        let parts: Vec<&str> = args.split(',').map(str::trim).collect();
        if parts.len() == 4 {
            return parts[3].parse::<f64>().is_ok_and(|v| v > 0.0);
        }
    }
    true
}

pub(super) fn mat4_is_3d(m: &[f64; 16]) -> bool {
    const EPS: f64 = 1e-5;
    m[2].abs() > EPS
        || m[3].abs() > EPS
        || m[6].abs() > EPS
        || m[7].abs() > EPS
        || m[8].abs() > EPS
        || m[9].abs() > EPS
        || (m[10] - 1.0).abs() > EPS
        || m[11].abs() > EPS
        || m[14].abs() > EPS
        || (m[15] - 1.0).abs() > EPS
}

pub(super) fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ',' if depth == 0 => {
                out.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

pub(super) fn extract_shadow_lengths(part: &str) -> (bool, Vec<f64>) {
    let mut is_inset = false;
    let mut nums = Vec::new();
    let mut depth = 0i32;
    let mut tok_start: Option<usize> = None;
    for (i, ch) in part
        .char_indices()
        .chain(std::iter::once((part.len(), ' ')))
    {
        if ch == '(' {
            depth += 1;
            tok_start = None;
        } else if ch == ')' {
            depth = (depth - 1).max(0);
            tok_start = None;
        } else if depth == 0 && ch.is_ascii_whitespace() {
            if let Some(st) = tok_start.take() {
                let tok = &part[st..i];
                if tok.eq_ignore_ascii_case("inset") {
                    is_inset = true;
                } else if let Some(v) = super::intersection_proj_d2::parse_len_pct(tok, 0.0) {
                    nums.push(v);
                }
            }
        } else if depth == 0 && tok_start.is_none() {
            tok_start = Some(i);
        }
    }
    (is_inset, nums)
}

pub(super) fn expand_for_filter_css(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    filter_raw: &str,
    base: (f64, f64, f64, f64),
) -> Option<(f64, f64, f64, f64)> {
    let lower = filter_raw.trim().to_ascii_lowercase();
    if lower.is_empty() || lower == "none" {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = base;
    let mut changed = false;
    if let Some(args) = super::intersection_proj_d2::extract_fn_args(filter_raw, "blur") {
        if let Some(r) = super::intersection_proj_d2::parse_len_pct(args, 0.0) {
            let pad = (r.abs() * 3.0).max(0.0);
            if pad > 0.0 {
                x0 -= pad;
                y0 -= pad;
                x1 += pad;
                y1 += pad;
                changed = true;
            }
        }
    }
    if let Some(args) = super::intersection_proj_d2::extract_fn_args(filter_raw, "drop-shadow") {
        let (_, nums) = extract_shadow_lengths(args);
        if nums.len() >= 2 {
            let ox = nums[0];
            let oy = nums[1];
            let blur = nums.get(2).copied().unwrap_or(0.0).abs() * 3.0;
            x0 = x0.min(base.0 + ox - blur);
            y0 = y0.min(base.1 + oy - blur);
            x1 = x1.max(base.2 + ox + blur);
            y1 = y1.max(base.3 + oy + blur);
            changed = true;
        }
    }
    if let Some(url_arg) = super::intersection_proj_d2::extract_fn_args(filter_raw, "url") {
        let cleaned = url_arg.trim().trim_matches('"').trim_matches('\'');
        if let Some(hash) = cleaned.rfind('#') {
            let fid = &cleaned[hash + 1..];
            if !fid.is_empty() {
                let fid_v = v8::String::new(scope, fid).unwrap();
                if let Some(fel) = call_method(scope, doc, "getElementById", &[fid_v.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let sel = v8::String::new(scope, "*").unwrap();
                    if let Some(kids) = call_method(scope, fel, "querySelectorAll", &[sel.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let klen = get_prop(scope, kids, "length")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        let dxk = v8::String::new(scope, "dx").unwrap();
                        let dyk = v8::String::new(scope, "dy").unwrap();
                        let sdk = v8::String::new(scope, "stdDeviation").unwrap();
                        for i in 0..klen.min(32) {
                            let Some(prim) = kids
                                .get_index(scope, i)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            else {
                                continue;
                            };
                            let tag = get_prop(scope, prim, "localName")
                                .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                                .unwrap_or_default();
                            let attr_f = |sc: &mut v8::PinScope<'_, '_>, k: Local<v8::String>| {
                                call_method(sc, prim, "getAttribute", &[k.into()])
                                    .filter(|v| v.is_string())
                                    .and_then(|v| {
                                        v.to_rust_string_lossy(sc)
                                            .split_whitespace()
                                            .next()
                                            .and_then(|t| t.parse::<f64>().ok())
                                    })
                                    .unwrap_or(0.0)
                            };
                            if tag == "feoffset" {
                                let dx = attr_f(scope, dxk);
                                let dy = attr_f(scope, dyk);
                                x0 = x0.min(base.0 + dx);
                                y0 = y0.min(base.1 + dy);
                                x1 = x1.max(base.2 + dx);
                                y1 = y1.max(base.3 + dy);
                                changed = true;
                            } else if tag == "fegaussianblur" {
                                let pad = attr_f(scope, sdk).abs() * 3.0;
                                if pad > 0.0 {
                                    x0 -= pad;
                                    y0 -= pad;
                                    x1 += pad;
                                    y1 += pad;
                                    changed = true;
                                }
                            } else if tag == "fedropshadow" {
                                let dx = attr_f(scope, dxk);
                                let dy = attr_f(scope, dyk);
                                let pad = attr_f(scope, sdk).abs() * 3.0;
                                x0 = x0.min(base.0 + dx - pad);
                                y0 = y0.min(base.1 + dy - pad);
                                x1 = x1.max(base.2 + dx + pad);
                                y1 = y1.max(base.3 + dy + pad);
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
    }
    changed.then_some((x0, y0, x1, y1))
}
