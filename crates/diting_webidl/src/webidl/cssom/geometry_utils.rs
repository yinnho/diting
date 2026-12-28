//! CSSOM View `GeometryUtils` mixin on `Element.prototype`, `Text.prototype`,
//! and `Document.prototype` (Cluster 11):
//! - `getBoxQuads(options?)`
//! - `convertQuadFromNode(quad, from, options?)`
//! - `convertRectFromNode(rect, from, options?)`
//! - `convertPointFromNode(point, from, options?)`

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{FunctionCallbackArguments, Local, ReturnValue};

use super::font_presence::is_iframe_doc_fast;
use crate::webidl::core::convert::{illegal_invocation, throw_type_error};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, prop_bool, prop_f64, prop_fn, prop_i32, prop_obj, prop_u32, webidl_cb,
};
use crate::webidl::core::value_families::{
    is_instance_of_global, parse_optional_dict, require_args,
};
use crate::webidl::dom::domcore_elem_box::{is_node_viewport_fixed, root_scroll_xy};
use crate::webidl::dom::domcore_node::nid_i32;
use crate::webidl::dom::intersection_geom::{
    cs_px, cs_str, has_display_none_in_chain, implicit_root_viewport, query_local_geom_full,
    rect_nums,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};
use crate::webidl::svg::svg_values::{svg_dmth, svg_proto};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_gu_get_box_quads, cb_gu_convert_quad, cb_gu_convert_rect, cb_gu_convert_point,
);

#[derive(Clone, Copy, PartialEq, Eq)]
enum CssBox {
    Margin,
    Border,
    Padding,
    Content,
}

fn parse_box_opt(
    scope: &mut v8::PinScope<'_, '_>,
    opt: Option<Local<'_, v8::Object>>,
    field: &str,
    dict_name: &str,
    pre: &str,
) -> Option<CssBox> {
    let Some(o) = opt else {
        return Some(CssBox::Border);
    };
    let k = v8_str(scope, field);
    let v = o.get(scope, k.into())?;
    if v.is_undefined() {
        return Some(CssBox::Border);
    }
    let s = v.to_string(scope)?.to_rust_string_lossy(scope);
    match s.as_str() {
        "margin" => Some(CssBox::Margin),
        "border" => Some(CssBox::Border),
        "padding" => Some(CssBox::Padding),
        "content" => Some(CssBox::Content),
        _ => {
            throw_type_error(
                scope,
                &format!(
                    "{pre}: Failed to read the '{field}' property from '{dict_name}': The provided value '{s}' is not a valid enum value of type CSSBoxType."
                ),
            );
            None
        }
    }
}

fn is_geometry_node(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> bool {
    is_instance_of_global(scope, global, val, "Element")
        || is_instance_of_global(scope, global, val, "Text")
        || is_instance_of_global(scope, global, val, "Document")
        || is_instance_of_global(scope, global, val, "CSSPseudoElement")
}

/// 2D affine matrix `[a, b, c, d, tx, ty]` mapping local `(x, y)` to viewport:
/// `vx = a*x + c*y + tx`, `vy = b*x + d*y + ty`.
#[derive(Clone, Copy)]
struct Affine2D {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

impl Affine2D {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    #[inline]
    fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.tx,
            self.b * x + self.d * y + self.ty,
        )
    }

    /// Compose `self ∘ inner` (apply `inner` first, then `self`).
    #[inline]
    fn compose(self, inner: Self) -> Self {
        Self {
            a: self.a * inner.a + self.c * inner.b,
            b: self.b * inner.a + self.d * inner.b,
            c: self.a * inner.c + self.c * inner.d,
            d: self.b * inner.c + self.d * inner.d,
            tx: self.a * inner.tx + self.c * inner.ty + self.tx,
            ty: self.b * inner.tx + self.d * inner.ty + self.ty,
        }
    }

    #[inline]
    fn apply_inv(self, vx: f64, vy: f64) -> (f64, f64) {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() < 1e-12 {
            return (vx - self.tx, vy - self.ty);
        }
        let dx = vx - self.tx;
        let dy = vy - self.ty;
        (
            (self.d * dx - self.c * dy) / det,
            (self.a * dy - self.b * dx) / det,
        )
    }
}

fn node_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if prop_i32(scope, node, "nodeType") == Some(9) {
        return Some(Local::new(scope, node));
    }
    if is_instance_of_global(scope, global, node.into(), "CSSPseudoElement")
        && let Some(host) = prop_obj(scope, node, "element")
    {
        return prop_obj(scope, host, "ownerDocument")
            .or_else(|| prop_obj(scope, global, "document"));
    }
    prop_obj(scope, node, "ownerDocument").or_else(|| prop_obj(scope, global, "document"))
}

fn throw_receiver_dom_exception(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    receiver: Local<'_, v8::Object>,
    name: &str,
    msg: &str,
) {
    let ctor = node_owner_doc(scope, global, receiver)
        .and_then(|d| prop_obj(scope, d, "defaultView"))
        .and_then(|w| prop_fn(scope, w, "DOMException"))
        .or_else(|| prop_fn(scope, global, "DOMException"));
    if let Some(c) = ctor {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        if let Some(ex) = c.new_instance(scope, &[mv.into(), nv.into()]) {
            scope.throw_exception(ex.into());
            return;
        }
    }
    crate::webidl::core::convert::throw_dom_exception(scope, msg, name);
}

fn collect_doc_chain<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    start: Local<'s, v8::Object>,
) -> Vec<(Local<'s, v8::Object>, Option<Local<'s, v8::Object>>)> {
    let mut out = Vec::new();
    let mut cur = start;
    for _ in 0..16 {
        let ife = prop_obj(scope, cur, "_iframeEl");
        out.push((cur, ife));
        let Some(el) = ife else { break };
        let Some(pdoc) =
            prop_obj(scope, el, "ownerDocument").or_else(|| prop_obj(scope, global, "document"))
        else {
            break;
        };
        if pdoc.strict_equals(cur.into()) {
            break;
        }
        cur = pdoc;
    }
    out
}

/// Checks CSSOM View / csswg#14170: every frame hop between `receiver` and
/// `other` up to their lowest common ancestor document must be same-origin,
/// preventing A-B-A frame path leaks. Throws receiver-realm `SecurityError`
/// and returns `false` when any hop is cross-origin.
fn check_same_origin_geometry_path(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    receiver: Local<'_, v8::Object>,
    other: Local<'_, v8::Object>,
    pre: &str,
) -> bool {
    let (Some(d1), Some(d2)) = (
        node_owner_doc(scope, global, receiver),
        node_owner_doc(scope, global, other),
    ) else {
        return true;
    };
    if d1.strict_equals(d2.into()) {
        return true;
    }
    let c1 = collect_doc_chain(scope, global, d1);
    let c2 = collect_doc_chain(scope, global, d2);
    // Find lowest common ancestor document index in c1 and c2.
    let mut lca1 = c1.len();
    let mut lca2 = c2.len();
    'outer: for (i, (doc_a, _)) in c1.iter().enumerate() {
        for (j, (doc_b, _)) in c2.iter().enumerate() {
            if doc_a.strict_equals((*doc_b).into()) {
                lca1 = i;
                lca2 = j;
                break 'outer;
            }
        }
    }
    let mut cross = false;
    for (doc, ife_opt) in c1.iter().take(lca1).chain(c2.iter().take(lca2)) {
        if let Some(ife) = ife_opt
            && !crate::webidl::dom::domcore_elem_scroll::cross_frame::is_same_origin_with_parent_iframe(
                scope, global, *ife, *doc,
            ) {
                cross = true;
                break;
            }
    }
    if cross {
        throw_receiver_dom_exception(
            scope,
            global,
            receiver,
            "SecurityError",
            &format!("{pre}: Geometry conversion across a cross-origin frame path is not allowed."),
        );
        return false;
    }
    true
}

fn node_computed_style<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(win) =
        prop_obj(scope, el, "ownerDocument").and_then(|d| prop_obj(scope, d, "defaultView"))
        && let Some(cs) = call_method(scope, win, "getComputedStyle", &[el.into()]).and_then(as_obj)
    {
        return Some(cs);
    }
    call_global(scope, global, "getComputedStyle", &[el.into()]).and_then(as_obj)
}

/// Full 2D affine mapping from `node`'s iframe viewport coordinates to the
/// top-level document's viewport coordinates (including nested iframe
/// borders, padding, scroll, and CSS transforms).
fn iframe_content_transform(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> Affine2D {
    let Some(mut cur_doc) = node_owner_doc(scope, global, node) else {
        return Affine2D::IDENTITY;
    };
    let mut total = Affine2D::IDENTITY;
    for _ in 0..16 {
        let Some(iframe_el) = prop_obj(scope, cur_doc, "_iframeEl") else {
            break;
        };
        let cs = node_computed_style(scope, global, iframe_el);
        let zoom = prop_f64(scope, iframe_el, "currentCSSZoom")
            .filter(|z| z.is_finite() && *z > 0.0)
            .unwrap_or(1.0);
        let (bl, bt, pl, pt) = cs.map_or((0.0, 0.0, 0.0, 0.0), |c| {
            (
                cs_px(scope, c, "borderLeftWidth") * zoom,
                cs_px(scope, c, "borderTopWidth") * zoom,
                cs_px(scope, c, "paddingLeft") * zoom,
                cs_px(scope, c, "paddingTop") * zoom,
            )
        });
        let hop = if let Some(lg) = query_local_geom_full(scope, global, iframe_el) {
            let [lx0, ly0, _lw, _lh, a, b, c, d, e, f] = lg;
            let (sx, sy) = if is_iframe_doc_fast(scope, global, iframe_el) {
                iframe_doc_scroll_xy(scope, global, iframe_el)
            } else if nid_i32(scope, iframe_el)
                .is_some_and(|id| is_node_viewport_fixed(scope, global, id))
            {
                (0.0, 0.0)
            } else {
                root_scroll_xy(scope, global)
            };
            let u0 = lx0 + bl + pl;
            let v0 = ly0 + bt + pt;
            let tx = a * u0 + c * v0 + e - sx;
            let ty = b * u0 + d * v0 + f - sy;
            Affine2D { a, b, c, d, tx, ty }
        } else if let Some(bcr) =
            call_method(scope, iframe_el, "getBoundingClientRect", &[]).and_then(as_obj)
        {
            let (bx, by, _, _) = rect_nums(scope, bcr);
            Affine2D {
                tx: bx + bl + pl,
                ty: by + bt + pt,
                ..Affine2D::IDENTITY
            }
        } else {
            Affine2D::IDENTITY
        };
        total = hop.compose(total);
        let Some(pdoc) = prop_obj(scope, iframe_el, "ownerDocument") else {
            break;
        };
        if pdoc.strict_equals(cur_doc.into()) {
            break;
        }
        cur_doc = pdoc;
    }
    total
}

fn iframe_doc_scroll_xy(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> (f64, f64) {
    let Some(doc) = node_owner_doc(scope, global, node) else {
        return (0.0, 0.0);
    };
    let Some(de) = prop_obj(scope, doc, "documentElement") else {
        return (0.0, 0.0);
    };
    let Some(rnid) = nid_i32(scope, de) else {
        return (0.0, 0.0);
    };
    crate::layout_host::with_layout_host_ref(scope, |h| {
        let (x, y) = h.scroll_pos(rnid, false);
        (
            if x.is_nan() { 0.0 } else { x },
            if y.is_nan() { 0.0 } else { y },
        )
    })
    .unwrap_or((0.0, 0.0))
}

fn box_insets(
    scope: &mut v8::PinScope<'_, '_>,
    cs: Local<'_, v8::Object>,
    css_box: CssBox,
    zoom: f64,
) -> (f64, f64, f64, f64) {
    // Returns (dx0, dy0, dx1, dy1) inset from the border box edges.
    let (dl, dt, dr, db) = match css_box {
        CssBox::Border => (0.0, 0.0, 0.0, 0.0),
        CssBox::Margin => (
            -cs_px(scope, cs, "marginLeft"),
            -cs_px(scope, cs, "marginTop"),
            -cs_px(scope, cs, "marginRight"),
            -cs_px(scope, cs, "marginBottom"),
        ),
        CssBox::Padding => (
            cs_px(scope, cs, "borderLeftWidth"),
            cs_px(scope, cs, "borderTopWidth"),
            cs_px(scope, cs, "borderRightWidth"),
            cs_px(scope, cs, "borderBottomWidth"),
        ),
        CssBox::Content => (
            cs_px(scope, cs, "borderLeftWidth") + cs_px(scope, cs, "paddingLeft"),
            cs_px(scope, cs, "borderTopWidth") + cs_px(scope, cs, "paddingTop"),
            cs_px(scope, cs, "borderRightWidth") + cs_px(scope, cs, "paddingRight"),
            cs_px(scope, cs, "borderBottomWidth") + cs_px(scope, cs, "paddingBottom"),
        ),
    };
    (dl * zoom, dt * zoom, dr * zoom, db * zoom)
}

/// Compute viewport-space quads for `node` in `css_box`, plus the local-to-viewport
/// affine matrix of its primary box origin.
fn node_viewport_quads(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    css_box: CssBox,
) -> (Vec<[(f64, f64); 4]>, Affine2D) {
    let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);

    // Document (nodeType == 9)
    if nt == 9 {
        let frame_m = iframe_content_transform(scope, global, node);
        let (vw, vh) = if is_iframe_doc_fast(scope, global, node) {
            prop_obj(scope, node, "documentElement")
                .and_then(|de| call_global(scope, global, "_ditingIframeViewport", &[de.into()]))
                .and_then(as_obj)
                .map(|ivp| {
                    let w = prop_f64(scope, ivp, "w").unwrap_or(300.0);
                    let h = prop_f64(scope, ivp, "h").unwrap_or(150.0);
                    (w, h)
                })
                .unwrap_or((300.0, 150.0))
        } else {
            implicit_root_viewport(scope, global)
        };
        let q = [
            frame_m.apply(0.0, 0.0),
            frame_m.apply(vw, 0.0),
            frame_m.apply(vw, vh),
            frame_m.apply(0.0, vh),
        ];
        return (vec![q], frame_m);
    }

    // CSSPseudoElement (e.g. el.pseudo("::before") / el.pseudo("::after"))
    if is_instance_of_global(scope, global, node.into(), "CSSPseudoElement") {
        let Some(host) = prop_obj(scope, node, "element") else {
            return (Vec::new(), Affine2D::IDENTITY);
        };
        let ptype = get_prop(scope, node, "type")
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !prop_bool(scope, host, "isConnected") || has_display_none_in_chain(scope, global, host)
        {
            return (Vec::new(), Affine2D::IDENTITY);
        }
        let pt_v = v8_str(scope, &ptype);
        let pcs = call_global(
            scope,
            global,
            "getComputedStyle",
            &[host.into(), pt_v.into()],
        )
        .and_then(as_obj);
        let Some(pcs) = pcs else {
            return (Vec::new(), Affine2D::IDENTITY);
        };
        let content = cs_str(scope, pcs, "content");
        let disp = cs_str(scope, pcs, "display");
        if content.is_empty() || content == "none" || content == "normal" || disp == "none" {
            return (Vec::new(), Affine2D::IDENTITY);
        }
        let zoom = prop_f64(scope, host, "currentCSSZoom")
            .filter(|z| z.is_finite() && *z > 0.0)
            .unwrap_or(1.0);
        let (host_quads, host_m) = node_viewport_quads(scope, global, host, CssBox::Content);
        let Some(hq) = host_quads.first() else {
            return (Vec::new(), Affine2D::IDENTITY);
        };
        let pw = cs_px(scope, pcs, "width") * zoom;
        let ph = cs_px(scope, pcs, "height") * zoom;
        let (dx0, dy0, dx1, dy1) = box_insets(scope, pcs, css_box, zoom);
        let (bx0, by0) = hq[0];
        let bw = if pw > 0.0 {
            pw
        } else {
            (hq[1].0 - hq[0].0).max(0.0)
        };
        let bh = if ph > 0.0 {
            ph
        } else {
            (hq[3].1 - hq[0].1).max(0.0)
        };
        let x0 = bx0 + dx0;
        let y0 = by0 + dy0;
        let x1 = (bx0 + bw - dx1).max(x0);
        let y1 = (by0 + bh - dy1).max(y0);
        let q = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
        let m = Affine2D {
            tx: x0,
            ty: y0,
            ..host_m
        };
        return (vec![q], m);
    }

    // Text node (nodeType == 3)
    if nt == 3 {
        let conn = prop_bool(scope, node, "isConnected");
        if !conn {
            return (Vec::new(), Affine2D::IDENTITY);
        }
        if let Some(pe) = prop_obj(scope, node, "parentElement")
            && has_display_none_in_chain(scope, global, pe)
        {
            return (Vec::new(), Affine2D::IDENTITY);
        }
        let doc =
            prop_obj(scope, node, "ownerDocument").or_else(|| prop_obj(scope, global, "document"));
        let frame_m = iframe_content_transform(scope, global, node);
        let mut quads = Vec::new();
        if let Some(range) = doc
            .and_then(|d| call_method(scope, d, "createRange", &[]))
            .and_then(as_obj)
        {
            let _ = call_method(scope, range, "selectNodeContents", &[node.into()]);
            if let Some(rects) = call_method(scope, range, "getClientRects", &[]).and_then(as_obj) {
                let len = prop_u32(scope, rects, "length").unwrap_or(0);
                for i in 0..len {
                    if let Some(r) = idx_obj(scope, rects, i) {
                        let (rx, ry, rw, rh) = rect_nums(scope, r);
                        quads.push([
                            frame_m.apply(rx, ry),
                            frame_m.apply(rx + rw, ry),
                            frame_m.apply(rx + rw, ry + rh),
                            frame_m.apply(rx, ry + rh),
                        ]);
                    }
                }
            }
        }
        let m = quads
            .first()
            .map(|q| Affine2D {
                tx: q[0].0,
                ty: q[0].1,
                ..frame_m
            })
            .unwrap_or(frame_m);
        return (quads, m);
    }

    // Element (nodeType == 1)
    let conn = crate::webidl::dom::domcore_elem_scroll::cross_frame::is_el_connected_any_frame(
        scope, global, node,
    );
    if !conn || has_display_none_in_chain(scope, global, node) {
        return (Vec::new(), Affine2D::IDENTITY);
    }
    let cs = node_computed_style(scope, global, node);
    let display = cs.map(|c| cs_str(scope, c, "display")).unwrap_or_default();
    if display == "none" || display == "contents" {
        return (Vec::new(), Affine2D::IDENTITY);
    }
    let zoom = prop_f64(scope, node, "currentCSSZoom")
        .filter(|z| z.is_finite() && *z > 0.0)
        .unwrap_or(1.0);
    let (dx0, dy0, dx1, dy1) = cs.map_or((0.0, 0.0, 0.0, 0.0), |c| {
        box_insets(scope, c, css_box, zoom)
    });
    let clamp_inner = matches!(css_box, CssBox::Padding | CssBox::Content);
    let frame_m = iframe_content_transform(scope, global, node);

    // Multi-fragment fallback via getClientRects() when > 1 rect (inline
    // line wraps and block multicol fragments).
    // CSS Break 3 §5.4: `box-decoration-break: slice` (initial) applies the
    // start box edge only to the first fragment and end edge only to the last
    // fragment (inline axis for inlines, block axis for fragmented blocks).
    if let Some(rects) = call_method(scope, node, "getClientRects", &[]).and_then(as_obj) {
        let len = prop_u32(scope, rects, "length").unwrap_or(0);
        if len > 1 {
            let is_inline = display == "inline";
            let is_clone = cs
                .map(|c| cs_str(scope, c, "boxDecorationBreak") == "clone")
                .unwrap_or(false);
            let mut quads = Vec::with_capacity(len as usize);
            for i in 0..len {
                if let Some(r) = idx_obj(scope, rects, i) {
                    let (rx, ry, rw, rh) = rect_nums(scope, r);
                    let (l_dx, r_dx, t_dy, b_dy) = if is_clone {
                        (dx0, dx1, dy0, dy1)
                    } else if is_inline {
                        (
                            if i == 0 { dx0 } else { 0.0 },
                            if i + 1 == len { dx1 } else { 0.0 },
                            dy0,
                            dy1,
                        )
                    } else {
                        (
                            dx0,
                            dx1,
                            if i == 0 { dy0 } else { 0.0 },
                            if i + 1 == len { dy1 } else { 0.0 },
                        )
                    };
                    let x0 = rx + l_dx;
                    let y0 = ry + t_dy;
                    let x1 = if clamp_inner {
                        (rx + rw - r_dx).max(x0)
                    } else {
                        rx + rw - r_dx
                    };
                    let y1 = if clamp_inner {
                        (ry + rh - b_dy).max(y0)
                    } else {
                        ry + rh - b_dy
                    };
                    quads.push([
                        frame_m.apply(x0, y0),
                        frame_m.apply(x1, y0),
                        frame_m.apply(x1, y1),
                        frame_m.apply(x0, y1),
                    ]);
                }
            }
            let m = quads
                .first()
                .map(|q| Affine2D {
                    tx: q[0].0,
                    ty: q[0].1,
                    ..frame_m
                })
                .unwrap_or(frame_m);
            return (quads, m);
        }
    }

    // Prefer `local_geom` (both main doc and same-origin iframes) so 2D CSS
    // transforms produce exact transformed quads.
    let is_iframe = is_iframe_doc_fast(scope, global, node);
    if let Some(lg) = query_local_geom_full(scope, global, node) {
        let [raw_lx0, raw_ly0, raw_lw, raw_lh, a, b, c, d, e, f] = lg;
        let is_identity = a == 1.0 && b == 0.0 && c == 0.0 && d == 1.0 && e == 0.0 && f == 0.0;
        let (lx0, ly0, lw, lh) = if is_identity {
            super::font_presence::clean_rect4([raw_lx0, raw_ly0, raw_lw, raw_lh])
        } else {
            (raw_lx0, raw_ly0, raw_lw, raw_lh)
        };
        let (sx, sy) = if is_iframe {
            let pos = cs
                .map(|st| cs_str(scope, st, "position"))
                .unwrap_or_default();
            if pos == "fixed" {
                (0.0, 0.0)
            } else {
                iframe_doc_scroll_xy(scope, global, node)
            }
        } else if nid_i32(scope, node).is_some_and(|id| is_node_viewport_fixed(scope, global, id)) {
            (0.0, 0.0)
        } else {
            root_scroll_xy(scope, global)
        };
        let u0 = lx0 + dx0;
        let v0 = ly0 + dy0;
        let u1 = if clamp_inner {
            (lx0 + lw - dx1).max(u0)
        } else {
            lx0 + lw - dx1
        };
        let v1 = if clamp_inner {
            (ly0 + lh - dy1).max(v0)
        } else {
            ly0 + lh - dy1
        };
        let map = |u: f64, v: f64| -> (f64, f64) {
            let lx = a * u + c * v + e - sx;
            let ly = b * u + d * v + f - sy;
            frame_m.apply(lx, ly)
        };
        let p1 = map(u0, v0);
        let p2 = map(u1, v0);
        let p3 = map(u1, v1);
        let p4 = map(u0, v1);
        let local_m = Affine2D {
            a: a * zoom,
            b: b * zoom,
            c: c * zoom,
            d: d * zoom,
            tx: a * u0 + c * v0 + e - sx,
            ty: b * u0 + d * v0 + f - sy,
        };
        let m = frame_m.compose(local_m);
        return (vec![[p1, p2, p3, p4]], m);
    }

    // Fallback: getBoundingClientRect() + CSS box offsets.
    let Some(bcr) = call_method(scope, node, "getBoundingClientRect", &[]).and_then(as_obj) else {
        return (Vec::new(), Affine2D::IDENTITY);
    };
    let (rx, ry, rw, rh) = rect_nums(scope, bcr);
    let x0 = rx + dx0;
    let y0 = ry + dy0;
    let x1 = if clamp_inner {
        (rx + rw - dx1).max(x0)
    } else {
        rx + rw - dx1
    };
    let y1 = if clamp_inner {
        (ry + rh - dy1).max(y0)
    } else {
        ry + rh - dy1
    };
    let q = [
        frame_m.apply(x0, y0),
        frame_m.apply(x1, y0),
        frame_m.apply(x1, y1),
        frame_m.apply(x0, y1),
    ];
    let local_m = Affine2D {
        a: zoom,
        d: zoom,
        tx: x0,
        ty: y0,
        ..Affine2D::IDENTITY
    };
    let m = frame_m.compose(local_m);
    (vec![q], m)
}

fn new_dom_point<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    x: f64,
    y: f64,
    z: f64,
    w: f64,
) -> Option<Local<'s, v8::Object>> {
    let ctor = prop_fn(scope, global, "DOMPoint")?;
    let xv = v8::Number::new(scope, x);
    let yv = v8::Number::new(scope, y);
    let zv = v8::Number::new(scope, z);
    let wv = v8::Number::new(scope, w);
    ctor.new_instance(scope, &[xv.into(), yv.into(), zv.into(), wv.into()])
}

fn new_dom_quad<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    pts: [(f64, f64, f64, f64); 4],
) -> Option<Local<'s, v8::Object>> {
    let ctor = prop_fn(scope, global, "DOMQuad")?;
    let p0 = new_dom_point(scope, global, pts[0].0, pts[0].1, pts[0].2, pts[0].3)?;
    let p1 = new_dom_point(scope, global, pts[1].0, pts[1].1, pts[1].2, pts[1].3)?;
    let p2 = new_dom_point(scope, global, pts[2].0, pts[2].1, pts[2].2, pts[2].3)?;
    let p3 = new_dom_point(scope, global, pts[3].0, pts[3].1, pts[3].2, pts[3].3)?;
    ctor.new_instance(scope, &[p0.into(), p1.into(), p2.into(), p3.into()])
}

fn read_point_init(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    pre: &str,
) -> Option<(f64, f64, f64, f64)> {
    if val.is_undefined() || val.is_null() {
        return Some((0.0, 0.0, 0.0, 1.0));
    }
    if !val.is_object() {
        throw_type_error(
            scope,
            &format!("{pre}: The provided value is not of type 'DOMPointInit'."),
        );
        return None;
    }
    let o = as_obj(val)?;
    let mut out = [0.0, 0.0, 0.0, 1.0];
    for (i, k) in ["x", "y", "z", "w"].iter().enumerate() {
        let ks = v8_str(scope, k);
        let v = o.get(scope, ks.into())?;
        if !v.is_undefined() {
            out[i] = v.number_value(scope)?;
        }
    }
    Some((out[0], out[1], out[2], out[3]))
}

webidl_cb!(fn cb_gu_get_box_quads(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    if !is_geometry_node(scope, global, this.into()) {
        illegal_invocation(scope);
        return None;
    }
    const PRE: &str = "Failed to execute 'getBoxQuads' on 'GeometryUtils'";
    let opt = parse_optional_dict(scope, args.get(0), "BoxQuadOptions", PRE)?;
    let css_box = parse_box_opt(scope, opt, "box", "BoxQuadOptions", PRE)?;
    let rel_node: Option<Local<v8::Object>> = if let Some(o) = opt {
        let rk = v8_str(scope, "relativeTo");
        let rv_val = o.get(scope, rk.into())?;
        if rv_val.is_undefined() || rv_val.is_null() {
            None
        } else {
            if !is_geometry_node(scope, global, rv_val) {
                throw_type_error(
                    scope,
                    &format!("{PRE}: Failed to read the 'relativeTo' property from 'BoxQuadOptions': The provided value is not of type '(Text or Element or Document)'."),
                );
                return None;
            }
            as_obj(rv_val)
        }
    } else {
        None
    };

    if let Some(rel) = rel_node
        && !check_same_origin_geometry_path(scope, global, this, rel, PRE) {
            return None;
        }
    let (quads, _) = node_viewport_quads(scope, global, this, css_box);
    if quads.is_empty() {
        rv.set(v8::Array::new(scope, 0).into());
        return None;
    }
    let rel_m = if let Some(rel) = rel_node {
        node_viewport_quads(scope, global, rel, CssBox::Border).1
    } else if let Some(od) = node_owner_doc(scope, global, this) {
        node_viewport_quads(scope, global, od, CssBox::Border).1
    } else {
        Affine2D::IDENTITY
    };
    let out = v8::Array::new(scope, quads.len() as i32);
    for (i, q) in quads.iter().enumerate() {
        let p0 = rel_m.apply_inv(q[0].0, q[0].1);
        let p1 = rel_m.apply_inv(q[1].0, q[1].1);
        let p2 = rel_m.apply_inv(q[2].0, q[2].1);
        let p3 = rel_m.apply_inv(q[3].0, q[3].1);
        if let Some(dq) = new_dom_quad(
            scope,
            global,
            [
                (p0.0, p0.1, 0.0, 1.0),
                (p1.0, p1.1, 0.0, 1.0),
                (p2.0, p2.1, 0.0, 1.0),
                (p3.0, p3.1, 0.0, 1.0),
            ],
        ) {
            out.set_index(scope, i as u32, dq.into());
        }
    }
    rv.set(out.into());
});

fn parse_convert_common<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'s>,
    pre: &str,
) -> Option<(Local<'s, v8::Object>, CssBox, CssBox)> {
    if !require_args(scope, args.length(), 2, pre) {
        return None;
    }
    let from_v = args.get(1);
    if !is_geometry_node(scope, global, from_v) {
        throw_type_error(
            scope,
            &format!("{pre}: parameter 2 is not of type '(Text or Element or Document)'."),
        );
        return None;
    }
    let from = as_obj(from_v)?;
    let opt = parse_optional_dict(scope, args.get(2), "ConvertCoordinateOptions", pre)?;
    let from_box = parse_box_opt(scope, opt, "fromBox", "ConvertCoordinateOptions", pre)?;
    let to_box = parse_box_opt(scope, opt, "toBox", "ConvertCoordinateOptions", pre)?;
    Some((from, from_box, to_box))
}

webidl_cb!(fn cb_gu_convert_point(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    if !is_geometry_node(scope, global, this.into()) {
        illegal_invocation(scope);
        return None;
    }
    const PRE: &str = "Failed to execute 'convertPointFromNode' on 'GeometryUtils'";
    let (from, from_box, to_box) = parse_convert_common(scope, global, &args, PRE)?;
    if !check_same_origin_geometry_path(scope, global, this, from, PRE) {
        return None;
    }
    let (x, y, z, w) = read_point_init(scope, args.get(0), PRE)?;
    let (from_quads, m_from) = node_viewport_quads(scope, global, from, from_box);
    let (to_quads, m_to) = node_viewport_quads(scope, global, this, to_box);
    if from_quads.is_empty() || to_quads.is_empty() {
        throw_receiver_dom_exception(
            scope,
            global,
            this,
            "NotFoundError",
            &format!("{PRE}: Either the source or target node has no CSS layout box."),
        );
        return None;
    }
    let (vx, vy) = m_from.apply(x, y);
    let (tx, ty) = m_to.apply_inv(vx, vy);
    rv_opt(&mut rv, new_dom_point(scope, global, tx, ty, z, w));
});

webidl_cb!(fn cb_gu_convert_quad(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    if !is_geometry_node(scope, global, this.into()) {
        illegal_invocation(scope);
        return None;
    }
    const PRE: &str = "Failed to execute 'convertQuadFromNode' on 'GeometryUtils'";
    let (from, from_box, to_box) = parse_convert_common(scope, global, &args, PRE)?;
    if !check_same_origin_geometry_path(scope, global, this, from, PRE) {
        return None;
    }
    let q_val = args.get(0);
    if !q_val.is_undefined() && !q_val.is_null() && !q_val.is_object() {
        throw_type_error(
            scope,
            &format!("{PRE}: The provided value is not of type 'DOMQuadInit'."),
        );
        return None;
    }
    let (from_quads, m_from) = node_viewport_quads(scope, global, from, from_box);
    let (to_quads, m_to) = node_viewport_quads(scope, global, this, to_box);
    if from_quads.is_empty() || to_quads.is_empty() {
        throw_receiver_dom_exception(
            scope,
            global,
            this,
            "NotFoundError",
            &format!("{PRE}: Either the source or target node has no CSS layout box."),
        );
        return None;
    }
    let mut pts = [(0.0, 0.0, 0.0, 1.0); 4];
    for (i, k) in ["p1", "p2", "p3", "p4"].iter().enumerate() {
        let pv = if let Some(qo) = as_obj(q_val) {
            let ks = v8_str(scope, k);

            qo.get(scope, ks.into())?
        } else {
            v8::undefined(scope).into()
        };
        let (x, y, z, w) = read_point_init(scope, pv, PRE)?;
        let (vx, vy) = m_from.apply(x, y);
        let (tx, ty) = m_to.apply_inv(vx, vy);
        pts[i] = (tx, ty, z, w);
    }
    rv_opt(&mut rv, new_dom_quad(scope, global, pts));
});

webidl_cb!(fn cb_gu_convert_rect(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    if !is_geometry_node(scope, global, this.into()) {
        illegal_invocation(scope);
        return None;
    }
    const PRE: &str = "Failed to execute 'convertRectFromNode' on 'GeometryUtils'";
    let (from, from_box, to_box) = parse_convert_common(scope, global, &args, PRE)?;
    if !check_same_origin_geometry_path(scope, global, this, from, PRE) {
        return None;
    }
    let r_val = args.get(0);
    if !r_val.is_object() || r_val.is_null() {
        throw_type_error(
            scope,
            &format!("{PRE}: parameter 1 is not of type 'DOMRectReadOnly'."),
        );
        return None;
    }
    let ro = as_obj(r_val)?;
    let (x, y, w, h) = rect_nums(scope, ro);
    let (from_quads, m_from) = node_viewport_quads(scope, global, from, from_box);
    let (to_quads, m_to) = node_viewport_quads(scope, global, this, to_box);
    if from_quads.is_empty() || to_quads.is_empty() {
        throw_receiver_dom_exception(
            scope,
            global,
            this,
            "NotFoundError",
            &format!("{PRE}: Either the source or target node has no CSS layout box."),
        );
        return None;
    }
    let corners = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
    let mut pts = [(0.0, 0.0, 0.0, 1.0); 4];
    for (i, (cx, cy)) in corners.iter().enumerate() {
        let (vx, vy) = m_from.apply(*cx, *cy);
        let (tx, ty) = m_to.apply_inv(vx, vy);
        pts[i] = (tx, ty, 0.0, 1.0);
    }
    rv_opt(&mut rv, new_dom_quad(scope, global, pts));
});

pub(crate) fn install_geometry_utils_on_proto(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
) {
    svg_dmth(scope, proto, "getBoxQuads", 0, cb_gu_get_box_quads, None);
    svg_dmth(
        scope,
        proto,
        "convertQuadFromNode",
        2,
        cb_gu_convert_quad,
        None,
    );
    svg_dmth(
        scope,
        proto,
        "convertRectFromNode",
        2,
        cb_gu_convert_rect,
        None,
    );
    svg_dmth(
        scope,
        proto,
        "convertPointFromNode",
        2,
        cb_gu_convert_point,
        None,
    );
}

pub fn install_geometry_utils(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    for iface in ["Element", "Text", "Document", "CSSPseudoElement"] {
        let Some((_, proto)) = svg_proto(scope, global, iface) else {
            continue;
        };
        install_geometry_utils_on_proto(scope, proto);
    }
}

// ============================================================================
// Document / ShadowRoot hit-testing with strict viewport bounds, root-last
// `documentElement`, and DOM shadow-host retargeting.
// ============================================================================

fn hit_node_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    call_method(scope, node, "getRootNode", &[]).and_then(as_obj)
}

fn hit_shadow_host<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if prop_i32(scope, root, "nodeType") != Some(11) {
        return None;
    }
    prop_obj(scope, root, "host")
}

fn is_shadow_inc_ancestor(
    scope: &mut v8::PinScope<'_, '_>,
    root: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) -> bool {
    let mut cur = target;
    for _ in 0..64 {
        if cur.strict_equals(root.into()) {
            return true;
        }
        let Some(host) = hit_shadow_host(scope, cur) else {
            return false;
        };
        let Some(next) = hit_node_root(scope, host) else {
            return false;
        };
        cur = next;
    }
    false
}

fn retarget_hit_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'s, v8::Object>,
    target_root: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let mut a = el;
    for _ in 0..64 {
        let Some(a_root) = hit_node_root(scope, a) else {
            break;
        };
        let Some(host) = hit_shadow_host(scope, a_root) else {
            break;
        };
        if is_shadow_inc_ancestor(scope, a_root, target_root) {
            break;
        }
        a = host;
    }
    a
}

fn hit_el_style_check(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    check_pe: bool,
) -> bool {
    let Some(cs) = call_global(scope, global, "getComputedStyle", &[el.into()]).and_then(as_obj)
    else {
        return true;
    };
    let gpv = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> String {
        let ks = v8_str(sc, k);
        call_method(sc, cs, "getPropertyValue", &[ks.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(sc))
            .unwrap_or_default()
    };
    if gpv(scope, "display") == "none" {
        return false;
    }
    if check_pe {
        if matches!(gpv(scope, "visibility").as_str(), "hidden" | "collapse") {
            return false;
        }
        if gpv(scope, "pointer-events") == "none" {
            return false;
        }
    }
    true
}

// mode: 0 = Document.elementFromPoint, 1 = Document.elementsFromPoint,
//       2 = ShadowRoot.elementFromPoint, 3 = ShadowRoot.elementsFromPoint
webidl_cb!(pub(crate) fn cb_doc_or_sr_from_point(scope, args, mut rv) -> Option<()> {
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let is_plural = (mode & 1) != 0;
    let is_sr = (mode & 2) != 0;
    if is_sr
        && !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            2,
            "ShadowRoot",
            if is_plural {
                "elementsFromPoint"
            } else {
                "elementFromPoint"
            },
        )
    {
        return None;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let receiver_ok = if is_sr {
        is_instance_of_global(scope, global, this.into(), "ShadowRoot")
    } else {
        is_instance_of_global(scope, global, this.into(), "Document")
    };
    if !receiver_ok {
        illegal_invocation(scope);
        return None;
    }
    let fn_s = v8_str(
        scope,
        if is_plural {
            "elementsFromPoint"
        } else {
            "elementFromPoint"
        },
    );
    let argc_v = v8::Integer::new(scope, args.length());
    let x_arg = args.get(0);
    let y_arg = args.get(1);
    call_global(
        scope,
        global,
        "__ditingPointArgs",
        &[fn_s.into(), argc_v.into(), x_arg, y_arg],
    )?;
    let xn = x_arg.to_number(scope)?;
    let yn = y_arg.to_number(scope)?;
    let (x, y) = (xn.value(), yn.value());
    let empty_ret = |sc: &mut v8::PinScope<'_, '_>, out: &mut ReturnValue<v8::Value>| {
        if is_plural {
            out.set(v8::Array::new(sc, 0).into());
        } else {
            out.set_null();
        }
    };
    let doc = if is_sr {
        let Some(host) = prop_obj(scope, this, "host") else {
            empty_ret(scope, &mut rv);
            return None;
        };
        if !prop_bool(scope, host, "isConnected") {
            empty_ret(scope, &mut rv);
            return None;
        }
        get_prop(scope, host, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, global, "document"))
            .and_then(as_obj)
            .unwrap_or(this)
    } else {
        this
    };
    // CSSOM View §6: a Document without a browsing context (defaultView === null)
    // has no viewport and must return null / [].
    let Some(view) = prop_obj(scope, doc, "defaultView") else {
        empty_ret(scope, &mut rv);
        return None;
    };
    let doc_el = prop_obj(scope, doc, "documentElement");
    let is_iframe_view = !view.strict_equals(global.into());
    let iframe_vp_opt = if is_iframe_view {
        doc_el.and_then(|de| {
            crate::webidl::dom::domcore_elem_box::resolve_iframe_vp_cached(scope, global, de)
        })
    } else {
        None
    };
    let (vw, vh) = if is_iframe_view {
        if let Some((iw, ih, _)) = iframe_vp_opt {
            (f64::from(iw), f64::from(ih))
        } else {
            (
                prop_f64(scope, view, "innerWidth")
                    .filter(|v| *v > 0.0 && v.is_finite())
                    .unwrap_or(300.0),
                prop_f64(scope, view, "innerHeight")
                    .filter(|v| *v > 0.0 && v.is_finite())
                    .unwrap_or(150.0),
            )
        }
    } else {
        (
            prop_f64(scope, global, "innerWidth")
                .filter(|v| *v > 0.0 && v.is_finite())
                .unwrap_or(1280.0),
            prop_f64(scope, global, "innerHeight")
                .filter(|v| *v > 0.0 && v.is_finite())
                .unwrap_or(720.0),
        )
    };
    if x < 0.0 || y < 0.0 || x >= vw || y >= vh {
        empty_ret(scope, &mut rv);
        return None;
    }
    let Some(root_el) = doc_el else {
        empty_ret(scope, &mut rv);
        return None;
    };

    // Fast cascade-free Rust hit-test path (D.3.3): checks root `display: none`
    // and resolves hit candidates over cached styles + warm `LayoutRun` with
    // ZERO JS `getComputedStyle` or `__ditingHitCandidates` calls.
    let mut out_els: Vec<Local<v8::Object>> = Vec::new();
    let rust_handled = if let Some(root_nid) = nid_i32(scope, root_el)
        && (!is_iframe_view || iframe_vp_opt.is_some())
        && let Some(hit_res) = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.hit_test_point(root_nid, iframe_vp_opt, x as f32, y as f32, is_plural)
        })
        .flatten()
    {
        match hit_res {
            crate::layout_host::HitTestPointResult::RootHidden => {
                empty_ret(scope, &mut rv);
                return None;
            }
            crate::layout_host::HitTestPointResult::Hits(ids) => {
                let mut wrapped = Vec::with_capacity(ids.len());
                for id in ids {
                    if let Some(el) =
                        crate::webidl::dom::dom_wrap_sel::wrap_el_nid_fast(scope, global, id)
                    {
                        wrapped.push(el);
                    }
                }
                let filtered = crate::webidl::dom::domhit::filter_inert_and_order_modals_vec(
                    scope, global, wrapped,
                );
                for el in filtered {
                    let retargeted = retarget_hit_node(scope, el, this);
                    if out_els
                        .last()
                        .is_none_or(|p| !p.strict_equals(retargeted.into()))
                    {
                        out_els.push(retargeted);
                    }
                }
                true
            }
        }
    } else {
        false
    };

    if !rust_handled {
        if !hit_el_style_check(scope, global, root_el, false) {
            empty_ret(scope, &mut rv);
            return None;
        }
        let Some(hc_fn) = prop_fn(scope, global, "__ditingHitCandidates") else {
            empty_ret(scope, &mut rv);
            return None;
        };
        let plural_v = v8::Boolean::new(scope, is_plural);
        let cands_v = hc_fn.call(scope, doc.into(), &[xn.into(), yn.into(), plural_v.into()])?;
        if cands_v.is_null() {
            empty_ret(scope, &mut rv);
            return None;
        }
        if let Some(arr) = as_arr(cands_v) {
            for i in 0..arr.length() {
                if let Some(el) = idx_obj(scope, arr, i) {
                    let retargeted = retarget_hit_node(scope, el, this);
                    // Consecutive-only dedup so elements split across stacking layers
                    // (e.g. a host element + its pseudo-element separated by another box)
                    // keep their full hit stack.
                    if out_els
                        .last()
                        .is_none_or(|p| !p.strict_equals(retargeted.into()))
                    {
                        out_els.push(retargeted);
                    }
                }
            }
        }
    }
    if !is_plural {
        if let Some(first) = out_els.first() {
            rv.set((*first).into());
        } else {
            rv.set(root_el.into());
        }
        return None;
    }
    out_els.retain(|p| !p.strict_equals(root_el.into()));
    out_els.push(root_el);
    let out = v8::Array::new(scope, out_els.len() as i32);
    for (i, el) in out_els.into_iter().enumerate() {
        out.set_index(scope, i as u32, el.into());
    }
    rv.set(out.into());
});
