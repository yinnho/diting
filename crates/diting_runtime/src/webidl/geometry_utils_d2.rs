//! CSSOM View `GeometryUtils` mixin on `Element.prototype`, `Text.prototype`,
//! and `Document.prototype` (Cluster 11):
//! - `getBoxQuads(options?)`
//! - `convertQuadFromNode(quad, from, options?)`
//! - `convertRectFromNode(rect, from, options?)`
//! - `convertPointFromNode(point, from, options?)`

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, v8_str};
use super::convert::{illegal_invocation, throw_type_error};
use super::domcore_elem_box_d2::{is_node_viewport_fixed, root_scroll_xy};
use super::domcore_node_d2::nid_i32;
use super::finalize_window::RawCb;
use super::font_presence_d1l::is_iframe_doc_fast;
use super::intersection_geom::{
    cs_px, cs_str, has_display_none_in_chain, implicit_root_viewport, query_local_geom_full,
    rect_nums,
};
use super::svg_values_d1q::{svg_dmth, svg_proto};
use super::value_families::{is_instance_of_global, parse_optional_dict, require_args};

pub(crate) fn geometry_utils_external_refs() -> [RawCb; 4] {
    [
        cb_gu_get_box_quads,
        cb_gu_convert_quad,
        cb_gu_convert_rect,
        cb_gu_convert_point,
    ]
}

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

fn iframe_content_offset(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> (f64, f64) {
    if !is_iframe_doc_fast(scope, global, node) {
        return (0.0, 0.0);
    }
    let Some(iframe_el) = call_global(scope, global, "_ditingIframeDoc", &[node.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "_iframeEl"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return (0.0, 0.0);
    };
    let Some(bcr) = call_method(scope, iframe_el, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return (0.0, 0.0);
    };
    let (bx, by, _, _) = rect_nums(scope, bcr);
    let cs = call_global(scope, global, "getComputedStyle", &[iframe_el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let (bl, bt, pl, pt) = cs.map_or((0.0, 0.0, 0.0, 0.0), |c| {
        (
            cs_px(scope, c, "borderLeftWidth"),
            cs_px(scope, c, "borderTopWidth"),
            cs_px(scope, c, "paddingLeft"),
            cs_px(scope, c, "paddingTop"),
        )
    });
    (bx + bl + pl, by + bt + pt)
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
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);

    // Document (nodeType == 9)
    if nt == 9 {
        let (ox, oy) = iframe_content_offset(scope, global, node);
        let (vw, vh) = if is_iframe_doc_fast(scope, global, node) {
            get_prop(scope, node, "documentElement")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|de| call_global(scope, global, "_ditingIframeViewport", &[de.into()]))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|ivp| {
                    let w = get_prop(scope, ivp, "w")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(300.0);
                    let h = get_prop(scope, ivp, "h")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(150.0);
                    (w, h)
                })
                .unwrap_or((300.0, 150.0))
        } else {
            implicit_root_viewport(scope, global)
        };
        let q = [(ox, oy), (ox + vw, oy), (ox + vw, oy + vh), (ox, oy + vh)];
        let m = Affine2D {
            tx: ox,
            ty: oy,
            ..Affine2D::IDENTITY
        };
        return (vec![q], m);
    }

    // Text node (nodeType == 3)
    if nt == 3 {
        let conn = get_prop(scope, node, "isConnected").is_some_and(|v| v.boolean_value(scope));
        if !conn {
            return (Vec::new(), Affine2D::IDENTITY);
        }
        if let Some(pe) = get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if has_display_none_in_chain(scope, global, pe) {
                return (Vec::new(), Affine2D::IDENTITY);
            }
        }
        let doc = get_prop(scope, node, "ownerDocument")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                get_prop(scope, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
        let (ox, oy) = iframe_content_offset(scope, global, node);
        let mut quads = Vec::new();
        if let Some(range) = doc
            .and_then(|d| call_method(scope, d, "createRange", &[]))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, range, "selectNodeContents", &[node.into()]);
            if let Some(rects) = call_method(scope, range, "getClientRects", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, rects, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(r) = rects
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let (rx, ry, rw, rh) = rect_nums(scope, r);
                        quads.push([
                            (ox + rx, oy + ry),
                            (ox + rx + rw, oy + ry),
                            (ox + rx + rw, oy + ry + rh),
                            (ox + rx, oy + ry + rh),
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
                ..Affine2D::IDENTITY
            })
            .unwrap_or(Affine2D::IDENTITY);
        return (quads, m);
    }

    // Element (nodeType == 1)
    let conn = get_prop(scope, node, "isConnected").is_some_and(|v| v.boolean_value(scope));
    if !conn || has_display_none_in_chain(scope, global, node) {
        return (Vec::new(), Affine2D::IDENTITY);
    }
    let cs = call_global(scope, global, "getComputedStyle", &[node.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let display = cs.map(|c| cs_str(scope, c, "display")).unwrap_or_default();
    if display == "none" || display == "contents" {
        return (Vec::new(), Affine2D::IDENTITY);
    }
    let zoom = get_prop(scope, node, "currentCSSZoom")
        .and_then(|v| v.number_value(scope))
        .filter(|z| z.is_finite() && *z > 0.0)
        .unwrap_or(1.0);
    let (dx0, dy0, dx1, dy1) = cs.map_or((0.0, 0.0, 0.0, 0.0), |c| {
        box_insets(scope, c, css_box, zoom)
    });
    let clamp_inner = matches!(css_box, CssBox::Padding | CssBox::Content);
    let (ox, oy) = iframe_content_offset(scope, global, node);

    // Inline multi-fragment fallback via getClientRects() when > 1 rect.
    if display == "inline" {
        if let Some(rects) = call_method(scope, node, "getClientRects", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, rects, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if len > 1 {
                let mut quads = Vec::with_capacity(len as usize);
                for i in 0..len {
                    if let Some(r) = rects
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let (rx, ry, rw, rh) = rect_nums(scope, r);
                        let x0 = ox + rx + dx0;
                        let y0 = oy + ry + dy0;
                        let x1 = if clamp_inner {
                            (ox + rx + rw - dx1).max(x0)
                        } else {
                            ox + rx + rw - dx1
                        };
                        let y1 = if clamp_inner {
                            (oy + ry + rh - dy1).max(y0)
                        } else {
                            oy + ry + rh - dy1
                        };
                        quads.push([(x0, y0), (x1, y0), (x1, y1), (x0, y1)]);
                    }
                }
                let m = quads
                    .first()
                    .map(|q| Affine2D {
                        tx: q[0].0,
                        ty: q[0].1,
                        ..Affine2D::IDENTITY
                    })
                    .unwrap_or(Affine2D::IDENTITY);
                return (quads, m);
            }
        }
    }

    // Prefer `local_geom` so 2D CSS transforms produce exact transformed quads.
    let is_iframe = is_iframe_doc_fast(scope, global, node);
    if !is_iframe {
        if let Some(lg) = query_local_geom_full(scope, global, node) {
            let [lx0, ly0, lw, lh, a, b, c, d, e, f] = lg;
            let (sx, sy) = if nid_i32(scope, node)
                .is_some_and(|id| is_node_viewport_fixed(scope, global, id))
            {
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
                (ox + a * u + c * v + e - sx, oy + b * u + d * v + f - sy)
            };
            let p1 = map(u0, v0);
            let p2 = map(u1, v0);
            let p3 = map(u1, v1);
            let p4 = map(u0, v1);
            let m = Affine2D {
                a: a * zoom,
                b: b * zoom,
                c: c * zoom,
                d: d * zoom,
                tx: p1.0,
                ty: p1.1,
            };
            return (vec![[p1, p2, p3, p4]], m);
        }
    }

    // Fallback: getBoundingClientRect() + CSS box offsets.
    let Some(bcr) = call_method(scope, node, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return (Vec::new(), Affine2D::IDENTITY);
    };
    let (rx, ry, rw, rh) = rect_nums(scope, bcr);
    let x0 = ox + rx + dx0;
    let y0 = oy + ry + dy0;
    let x1 = if clamp_inner {
        (ox + rx + rw - dx1).max(x0)
    } else {
        ox + rx + rw - dx1
    };
    let y1 = if clamp_inner {
        (oy + ry + rh - dy1).max(y0)
    } else {
        oy + ry + rh - dy1
    };
    let q = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
    let m = Affine2D {
        a: zoom,
        d: zoom,
        tx: x0,
        ty: y0,
        ..Affine2D::IDENTITY
    };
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
    let ctor = get_prop(scope, global, "DOMPoint")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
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
    let ctor =
        get_prop(scope, global, "DOMQuad").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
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
    let o = Local::<v8::Object>::try_from(val).ok()?;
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

unsafe extern "C" fn cb_gu_get_box_quads(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_geometry_node(scope, global, this.into()) {
        illegal_invocation(scope);
        return;
    }
    const PRE: &str = "Failed to execute 'getBoxQuads' on 'GeometryUtils'";
    let Some(opt) = parse_optional_dict(scope, args.get(0), "BoxQuadOptions", PRE) else {
        return;
    };
    let Some(css_box) = parse_box_opt(scope, opt, "box", "BoxQuadOptions", PRE) else {
        return;
    };
    let rel_node: Option<Local<v8::Object>> = if let Some(o) = opt {
        let rk = v8_str(scope, "relativeTo");
        let Some(rv_val) = o.get(scope, rk.into()) else {
            return;
        };
        if rv_val.is_undefined() || rv_val.is_null() {
            None
        } else {
            if !is_geometry_node(scope, global, rv_val) {
                throw_type_error(
                    scope,
                    &format!("{PRE}: Failed to read the 'relativeTo' property from 'BoxQuadOptions': The provided value is not of type '(Text or Element or Document)'."),
                );
                return;
            }
            Local::<v8::Object>::try_from(rv_val).ok()
        }
    } else {
        None
    };

    let (quads, _) = node_viewport_quads(scope, global, this, css_box);
    if quads.is_empty() {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    }
    let rel_m = if let Some(rel) = rel_node {
        node_viewport_quads(scope, global, rel, CssBox::Border).1
    } else if let Some(od) =
        get_prop(scope, this, "ownerDocument").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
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
}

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
    let from = Local::<v8::Object>::try_from(from_v).ok()?;
    let opt = parse_optional_dict(scope, args.get(2), "ConvertCoordinateOptions", pre)?;
    let from_box = parse_box_opt(scope, opt, "fromBox", "ConvertCoordinateOptions", pre)?;
    let to_box = parse_box_opt(scope, opt, "toBox", "ConvertCoordinateOptions", pre)?;
    Some((from, from_box, to_box))
}

unsafe extern "C" fn cb_gu_convert_point(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_geometry_node(scope, global, this.into()) {
        illegal_invocation(scope);
        return;
    }
    const PRE: &str = "Failed to execute 'convertPointFromNode' on 'GeometryUtils'";
    let Some((from, from_box, to_box)) = parse_convert_common(scope, global, &args, PRE) else {
        return;
    };
    let Some((x, y, z, w)) = read_point_init(scope, args.get(0), PRE) else {
        return;
    };
    let m_from = node_viewport_quads(scope, global, from, from_box).1;
    let m_to = node_viewport_quads(scope, global, this, to_box).1;
    let (vx, vy) = m_from.apply(x, y);
    let (tx, ty) = m_to.apply_inv(vx, vy);
    if let Some(pt) = new_dom_point(scope, global, tx, ty, z, w) {
        rv.set(pt.into());
    }
}

unsafe extern "C" fn cb_gu_convert_quad(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_geometry_node(scope, global, this.into()) {
        illegal_invocation(scope);
        return;
    }
    const PRE: &str = "Failed to execute 'convertQuadFromNode' on 'GeometryUtils'";
    let Some((from, from_box, to_box)) = parse_convert_common(scope, global, &args, PRE) else {
        return;
    };
    let q_val = args.get(0);
    if !q_val.is_undefined() && !q_val.is_null() && !q_val.is_object() {
        throw_type_error(
            scope,
            &format!("{PRE}: The provided value is not of type 'DOMQuadInit'."),
        );
        return;
    }
    let m_from = node_viewport_quads(scope, global, from, from_box).1;
    let m_to = node_viewport_quads(scope, global, this, to_box).1;
    let mut pts = [(0.0, 0.0, 0.0, 1.0); 4];
    for (i, k) in ["p1", "p2", "p3", "p4"].iter().enumerate() {
        let pv = if let Ok(qo) = Local::<v8::Object>::try_from(q_val) {
            let ks = v8_str(scope, k);
            let Some(v) = qo.get(scope, ks.into()) else {
                return;
            };
            v
        } else {
            v8::undefined(scope).into()
        };
        let Some((x, y, z, w)) = read_point_init(scope, pv, PRE) else {
            return;
        };
        let (vx, vy) = m_from.apply(x, y);
        let (tx, ty) = m_to.apply_inv(vx, vy);
        pts[i] = (tx, ty, z, w);
    }
    if let Some(dq) = new_dom_quad(scope, global, pts) {
        rv.set(dq.into());
    }
}

unsafe extern "C" fn cb_gu_convert_rect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_geometry_node(scope, global, this.into()) {
        illegal_invocation(scope);
        return;
    }
    const PRE: &str = "Failed to execute 'convertRectFromNode' on 'GeometryUtils'";
    let Some((from, from_box, to_box)) = parse_convert_common(scope, global, &args, PRE) else {
        return;
    };
    let r_val = args.get(0);
    if !r_val.is_object() || r_val.is_null() {
        throw_type_error(
            scope,
            &format!("{PRE}: parameter 1 is not of type 'DOMRectReadOnly'."),
        );
        return;
    }
    let Ok(ro) = Local::<v8::Object>::try_from(r_val) else {
        return;
    };
    let (x, y, w, h) = rect_nums(scope, ro);
    let m_from = node_viewport_quads(scope, global, from, from_box).1;
    let m_to = node_viewport_quads(scope, global, this, to_box).1;
    let corners = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
    let mut pts = [(0.0, 0.0, 0.0, 1.0); 4];
    for (i, (cx, cy)) in corners.iter().enumerate() {
        let (vx, vy) = m_from.apply(*cx, *cy);
        let (tx, ty) = m_to.apply_inv(vx, vy);
        pts[i] = (tx, ty, 0.0, 1.0);
    }
    if let Some(dq) = new_dom_quad(scope, global, pts) {
        rv.set(dq.into());
    }
}

pub fn install_geometry_utils(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    for iface in ["Element", "Text", "Document"] {
        let Some((_, proto)) = svg_proto(scope, global, iface) else {
            continue;
        };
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
}

// ============================================================================
// Document / ShadowRoot hit-testing with strict viewport bounds, root-last
// `documentElement`, and DOM shadow-host retargeting.
// ============================================================================

fn hit_node_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    call_method(scope, node, "getRootNode", &[]).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn hit_shadow_host<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if get_prop(scope, root, "nodeType").and_then(|v| v.int32_value(scope)) != Some(11) {
        return None;
    }
    get_prop(scope, root, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    let Some(cs) = call_global(scope, global, "getComputedStyle", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
pub(super) unsafe extern "C" fn cb_doc_or_sr_from_point(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let is_plural = (mode & 1) != 0;
    let is_sr = (mode & 2) != 0;
    if is_sr
        && !super::finalize_ladders::check_min_args(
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
        return;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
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
    if call_global(
        scope,
        global,
        "__ditingPointArgs",
        &[fn_s.into(), argc_v.into(), x_arg, y_arg],
    )
    .is_none()
    {
        return;
    }
    let Some(xn) = x_arg.to_number(scope) else {
        return;
    };
    let Some(yn) = y_arg.to_number(scope) else {
        return;
    };
    let (x, y) = (xn.value(), yn.value());
    let empty_ret = |sc: &mut v8::PinScope<'_, '_>, out: &mut ReturnValue<v8::Value>| {
        if is_plural {
            out.set(v8::Array::new(sc, 0).into());
        } else {
            out.set_null();
        }
    };
    let doc = if is_sr {
        let Some(host) =
            get_prop(scope, this, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            empty_ret(scope, &mut rv);
            return;
        };
        if !get_prop(scope, host, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
            empty_ret(scope, &mut rv);
            return;
        }
        get_prop(scope, host, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, global, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap_or(this)
    } else {
        this
    };
    let vw = get_prop(scope, global, "innerWidth")
        .and_then(|v| v.number_value(scope))
        .filter(|v| *v > 0.0 && v.is_finite())
        .unwrap_or(1280.0);
    let vh = get_prop(scope, global, "innerHeight")
        .and_then(|v| v.number_value(scope))
        .filter(|v| *v > 0.0 && v.is_finite())
        .unwrap_or(720.0);
    if x < 0.0 || y < 0.0 || x >= vw || y >= vh {
        empty_ret(scope, &mut rv);
        return;
    }
    let doc_el =
        get_prop(scope, doc, "documentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let Some(root_el) = doc_el else {
        empty_ret(scope, &mut rv);
        return;
    };
    if !hit_el_style_check(scope, global, root_el, false) {
        empty_ret(scope, &mut rv);
        return;
    }
    let Some(hc_fn) = get_prop(scope, global, "__ditingHitCandidates")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        empty_ret(scope, &mut rv);
        return;
    };
    let Some(cands_v) = hc_fn.call(scope, doc.into(), &[xn.into(), yn.into()]) else {
        return;
    };
    if cands_v.is_null() {
        empty_ret(scope, &mut rv);
        return;
    }
    let mut out_els: Vec<Local<v8::Object>> = Vec::new();
    if let Ok(arr) = Local::<v8::Array>::try_from(cands_v) {
        for i in 0..arr.length() {
            if let Some(el) = arr
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let retargeted = retarget_hit_node(scope, el, this);
                if !out_els.iter().any(|p| p.strict_equals(retargeted.into())) {
                    out_els.push(retargeted);
                }
            }
        }
    }
    let doc_body = get_prop(scope, doc, "body")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|b| hit_el_style_check(scope, global, *b, true));
    if !is_plural {
        if let Some(first) = out_els.first() {
            rv.set((*first).into());
        } else if let Some(b) = doc_body {
            rv.set(b.into());
        } else {
            rv.set(root_el.into());
        }
        return;
    }
    if let Some(b) = doc_body {
        if !out_els.iter().any(|p| p.strict_equals(b.into())) {
            out_els.push(b);
        }
    }
    out_els.retain(|p| !p.strict_equals(root_el.into()));
    out_els.push(root_el);
    let out = v8::Array::new(scope, out_els.len() as i32);
    for (i, el) in out_els.into_iter().enumerate() {
        out.set_index(scope, i as u32, el.into());
    }
    rv.set(out.into());
}
