//! Native `SVGElement` inheritance skeleton, `__diting_domNative`,
//! initial SVG element prototypes (`getBBox`/`getTotalLength`/`getPointAtLength`/
//! `SVGAElement.relList`/`SVGStyleElement`/`viewBox`), and `HTMLCanvasElement`
//! prototype methods & `width`/`height` buffer-resizing reflectors.
//!
//! Replaces lines 792–1015, 1148–1151 of `htmlelem.js`.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_obj, priv_call, priv_get_fn, priv_get_map, priv_set, prop_bool, prop_fn, prop_i32, prop_obj,
    prop_str_lossy, webidl_cb,
};
use v8::Local;

use super::htmlelem_core::{
    build_elem_sub_ctor, cb_elem_sheet_get, def_own_hidden, new_target_name,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::svg::svg_values::{
    el_get_attr, el_has_attr, el_rm_attr, el_set_attr, get_num, is_proto_in_chain, mk_svg_matrix,
    set_num, svg_dacc, svg_dmth, svg_proto, svg_throw_type,
};

pub(crate) use super::html_dialog::install_html_dialog;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_svg_element_ctor, cb_svg_pass_ctor, cb_svg_point_init_ctor, cb_svg_gfx_bbox,
    cb_svg_gfx_ctm, cb_svg_gfx_screen_ctm, cb_svg_geom_total_len, cb_svg_geom_pt_at_len,
    cb_svg_str_refl_get, cb_svg_str_refl_set, cb_svg_a_rellist_get, cb_svg_style_dis_get,
    cb_svg_style_dis_set, cb_svg_viewbox_get, cb_canvas_get_ctx, cb_canvas_to_data_url,
    cb_canvas_to_blob, cb_canvas_dim_get, cb_canvas_dim_set,
);

webidl_cb!(fn cb_svg_element_ctor(scope, args) {
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'SVGElement': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let nm = new_target_name(scope, args.new_target(), "SVGElement");
    svg_throw_type(
        scope,
        &format!("Failed to construct '{nm}': Illegal constructor"),
    );
});

webidl_cb!(fn cb_svg_pass_ctor(scope, args) {
    let nm = new_target_name(scope, args.new_target(), "SVGElement");
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            &format!("Failed to construct '{nm}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."),
        );
        return;
    }
    svg_throw_type(
        scope,
        &format!("Failed to construct '{nm}': Illegal constructor"),
    );
});

fn mint_svg_sub<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    base_ctor: Local<'_, v8::Function>,
) -> Option<(Local<'s, v8::Function>, Local<'s, v8::Object>)> {
    let (c, p) = build_elem_sub_ctor(scope, global, name, base_ctor, cb_svg_pass_ctor, None)?;
    set_prop(scope, global, name, c.into());
    Some((c, p))
}

webidl_cb!(fn cb_svg_point_init_ctor(scope, args) {
    let x = if args.get(0).is_undefined() {
        0.0
    } else {
        args.get(0)
            .number_value(scope)
            .filter(|v| !v.is_nan() && *v != 0.0)
            .unwrap_or(0.0)
    };
    let y = if args.get(1).is_undefined() {
        0.0
    } else {
        args.get(1)
            .number_value(scope)
            .filter(|v| !v.is_nan() && *v != 0.0)
            .unwrap_or(0.0)
    };
    let ps = v8::Object::new(scope);
    set_num(scope, ps, "x", x);
    set_num(scope, ps, "y", y);
    set_prop(scope, args.this(), "_ps", ps.into());
});

webidl_cb!(fn cb_svg_gfx_bbox(scope, mut rv) {
    let o = v8::Object::new(scope);
    for k in ["x", "y", "width", "height"] {
        set_num(scope, o, k, 0.0);
    }
    rv.set(o.into());
});

const SVG_NS: &str = "http://www.w3.org/2000/svg";

#[inline]
fn svg_mat_mul(x: [f64; 6], y: [f64; 6]) -> [f64; 6] {
    [
        x[0] * y[0] + x[2] * y[1],
        x[1] * y[0] + x[3] * y[1],
        x[0] * y[2] + x[2] * y[3],
        x[1] * y[2] + x[3] * y[3],
        x[0] * y[4] + x[2] * y[5] + x[4],
        x[1] * y[4] + x[3] * y[5] + x[5],
    ]
}

fn parse_svg_len_attr(raw: &str) -> Option<f64> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let num_part = t.strip_suffix("px").unwrap_or(t).trim();
    num_part.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_svg_transform_matrix(src: &str) -> [f64; 6] {
    let mut acc = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut rest = src;
    while let Some(open) = rest.find('(') {
        let head = rest[..open].trim_end();
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(')') else {
            break;
        };
        let body = &after_open[..close];
        rest = &after_open[close + 1..];
        let fn_name = head
            .rsplit_once(|c: char| !c.is_ascii_alphabetic())
            .map(|(_, w)| w)
            .unwrap_or(head);
        let nums: Vec<f64> = body
            .trim()
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|t| !t.is_empty())
            .filter_map(|t| t.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .collect();
        let nz = |i: usize| -> f64 { nums.get(i).copied().unwrap_or(0.0) };
        let item = match fn_name {
            "matrix" if nums.len() >= 6 => [nz(0), nz(1), nz(2), nz(3), nz(4), nz(5)],
            "translate" if !nums.is_empty() => [1.0, 0.0, 0.0, 1.0, nz(0), nz(1)],
            "scale" if !nums.is_empty() => {
                let sx = nz(0);
                let sy = if nums.len() > 1 { nz(1) } else { sx };
                [sx, 0.0, 0.0, sy, 0.0, 0.0]
            }
            "rotate" if !nums.is_empty() => {
                let a = nz(0);
                let cx = nz(1);
                let cy = nz(2);
                let (s, c) = (a * std::f64::consts::PI / 180.0).sin_cos();
                [c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy]
            }
            "skewX" if !nums.is_empty() => {
                let tn = (nz(0) * std::f64::consts::PI / 180.0).tan();
                [1.0, 0.0, tn, 1.0, 0.0, 0.0]
            }
            "skewY" if !nums.is_empty() => {
                let tn = (nz(0) * std::f64::consts::PI / 180.0).tan();
                [1.0, tn, 0.0, 1.0, 0.0, 0.0]
            }
            _ => continue,
        };
        acc = svg_mat_mul(acc, item);
    }
    acc
}

fn svg_viewbox_matrix(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    vp_w: f64,
    vp_h: f64,
) -> [f64; 6] {
    let ident = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    if vp_w <= 0.0 || vp_h <= 0.0 {
        return ident;
    }
    let Some(raw) = el_get_attr(scope, el, "viewBox") else {
        return ident;
    };
    let nums: Vec<f64> = raw
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .collect();
    if nums.len() != 4 || nums[2] <= 0.0 || nums[3] <= 0.0 {
        return ident;
    }
    let (min_x, min_y, vb_w, vb_h) = (nums[0], nums[1], nums[2], nums[3]);
    let par_raw = el_get_attr(scope, el, "preserveAspectRatio").unwrap_or_default();
    let mut tokens = par_raw.split_whitespace().peekable();
    if tokens.peek().copied() == Some("defer") {
        tokens.next();
    }
    let align = tokens.next().unwrap_or("xMidYMid");
    let meet_or_slice = tokens.next().unwrap_or("meet");
    let sx = vp_w / vb_w;
    let sy = vp_h / vb_h;
    if align == "none" {
        return [sx, 0.0, 0.0, sy, -min_x * sx, -min_y * sy];
    }
    let s = if meet_or_slice == "slice" {
        sx.max(sy)
    } else {
        sx.min(sy)
    };
    let ax = if align.starts_with("xMin") {
        0.0
    } else if align.starts_with("xMax") {
        1.0
    } else {
        0.5
    };
    let ay = if align.ends_with("YMin") {
        0.0
    } else if align.ends_with("YMax") {
        1.0
    } else {
        0.5
    };
    let e = ax * (vp_w - vb_w * s) - min_x * s;
    let f = ay * (vp_h - vb_h * s) - min_y * s;
    [s, 0.0, 0.0, s, e, f]
}

fn compute_svg_ctm(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    screen: bool,
) -> Option<[f64; 6]> {
    if !prop_bool(scope, this, "isConnected")
        || crate::webidl::dom::intersection_geom::has_display_none_in_chain(scope, global, this)
    {
        return None;
    }
    let mut chain: Vec<Local<v8::Object>> = Vec::with_capacity(8);
    let mut cur = this;
    for _ in 0..256 {
        chain.push(cur);
        let Some(parent) = prop_obj(scope, cur, "parentElement") else {
            break;
        };
        if prop_str_lossy(scope, parent, "namespaceURI").as_deref() != Some(SVG_NS) {
            break;
        }
        cur = parent;
    }
    chain.reverse();

    let is_viewport_el = |sc: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>| -> bool {
        matches!(
            prop_str_lossy(sc, el, "localName").as_deref(),
            Some("svg" | "symbol")
        )
    };

    let start_idx = if screen {
        0
    } else {
        // Nearest strictly-enclosing viewport element, or the outermost element itself.
        chain[..chain.len().saturating_sub(1)]
            .iter()
            .rposition(|&el| is_viewport_el(scope, el))
            .unwrap_or(0)
    };

    let root = chain[start_idx];
    let mut m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut root_w = el_get_attr(scope, root, "width")
        .as_deref()
        .and_then(parse_svg_len_attr)
        .unwrap_or(0.0);
    let mut root_h = el_get_attr(scope, root, "height")
        .as_deref()
        .and_then(parse_svg_len_attr)
        .unwrap_or(0.0);

    if screen
        && let Some(rect) = call_method(scope, root, "getBoundingClientRect", &[]).and_then(as_obj)
    {
        let left = get_num(scope, rect, "left").unwrap_or(0.0);
        let top = get_num(scope, rect, "top").unwrap_or(0.0);
        let rw = get_num(scope, rect, "width").unwrap_or(0.0);
        let rh = get_num(scope, rect, "height").unwrap_or(0.0);
        if left.is_finite() && top.is_finite() {
            m = svg_mat_mul(m, [1.0, 0.0, 0.0, 1.0, left, top]);
        }
        if rw > 0.0 {
            root_w = rw;
        }
        if rh > 0.0 {
            root_h = rh;
        }
    }

    for (offset, &el) in chain[start_idx..].iter().enumerate() {
        let is_vp = is_viewport_el(scope, el);
        if offset > 0 && is_vp {
            let x = el_get_attr(scope, el, "x")
                .as_deref()
                .and_then(parse_svg_len_attr)
                .unwrap_or(0.0);
            let y = el_get_attr(scope, el, "y")
                .as_deref()
                .and_then(parse_svg_len_attr)
                .unwrap_or(0.0);
            if x != 0.0 || y != 0.0 {
                m = svg_mat_mul(m, [1.0, 0.0, 0.0, 1.0, x, y]);
            }
        }
        if (offset > 0 || screen || chain.len() == 1)
            && let Some(tf) = el_get_attr(scope, el, "transform")
            && !tf.trim().is_empty()
        {
            m = svg_mat_mul(m, parse_svg_transform_matrix(&tf));
        }
        if is_vp {
            let (vw, vh) = if offset == 0 {
                (root_w, root_h)
            } else {
                (
                    el_get_attr(scope, el, "width")
                        .as_deref()
                        .and_then(parse_svg_len_attr)
                        .unwrap_or(0.0),
                    el_get_attr(scope, el, "height")
                        .as_deref()
                        .and_then(parse_svg_len_attr)
                        .unwrap_or(0.0),
                )
            };
            m = svg_mat_mul(m, svg_viewbox_matrix(scope, el, vw, vh));
        }
    }
    Some(m)
}

fn ctm_common<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    screen: bool,
) -> Local<'s, v8::Value> {
    let global = scope.get_current_context().global(scope);
    if let Some((_, gfx_p)) = svg_proto(scope, global, "SVGGraphicsElement")
        && !is_proto_in_chain(scope, this.into(), gfx_p)
    {
        svg_throw_type(scope, "Illegal invocation");
        return v8::undefined(scope).into();
    }
    match compute_svg_ctm(scope, global, this, screen) {
        Some(m) => mk_svg_matrix(scope, global, m).into(),
        None => v8::null(scope).into(),
    }
}

webidl_cb!(fn cb_svg_gfx_ctm(scope, args, mut rv) {
    let out = ctm_common(scope, args.this(), false);
    rv.set(out);
});

webidl_cb!(fn cb_svg_gfx_screen_ctm(scope, args, mut rv) {
    let out = ctm_common(scope, args.this(), true);
    rv.set(out);
});

webidl_cb!(fn cb_svg_geom_total_len(scope, args, mut rv) {
    let nid = crate::dom_wrapper::dom_node_nid(scope, args.this()).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    if let Some(ops) = prop_obj(scope, global, "_OPS") {
        let nv = v8::Integer::new(scope, nid);
        rv_opt(&mut rv, call_method(scope, ops, "op_svg_path_len", &[nv.into()]));
    }
});

webidl_cb!(fn cb_svg_geom_pt_at_len(scope, args, mut rv) -> Option<()> {
    const PRE: &str = "Failed to execute 'getPointAtLength' on 'SVGGeometryElement'";
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "SVGGeometryElement",
        "getPointAtLength",
    ) {
        return None;
    }
    let len_f32 = crate::webidl::core::convert::float(scope, args.get(0), PRE)?;
    let len = f64::from(len_f32);
    let nid = crate::dom_wrapper::dom_node_nid(scope, args.this()).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let mut px = 0.0;
    let mut py = 0.0;
    if let Some(ops) = prop_obj(scope, global, "_OPS") {
        let nv = v8::Integer::new(scope, nid);
        let lv = v8::Number::new(scope, len);
        if let Some(r_str) = call_method(scope, ops, "op_svg_path_point", &[nv.into(), lv.into()])
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            && let Some((xs, ys)) = r_str.split_once('\0') {
                px = xs.parse::<f64>().unwrap_or(0.0);
                py = ys.parse::<f64>().unwrap_or(0.0);
            }
    }
    let st = v8::Object::new(scope);
    set_num(scope, st, "x", px);
    set_num(scope, st, "y", py);
    rv_opt(&mut rv, priv_call(scope, global, b"diting#g:svgPoint", &[st.into()]));
});

webidl_cb!(fn cb_svg_str_refl_get(scope, args, mut rv) {
    let attr = args
        .data()
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let val = el_get_attr(scope, args.this(), &attr).unwrap_or_default();
    rv.set(v8_str(scope, &val).into());
});

webidl_cb!(fn cb_svg_str_refl_set(scope, args) {
    let ak = args.data();
    if !ak.is_string() {
        return;
    }
    let _ = call_method(scope, args.this(), "setAttribute", &[ak, args.get(0)]);
});

webidl_cb!(pub(crate) fn cb_svg_a_rellist_get(scope, args, mut rv) {
    let this = args.this();
    if let Some(rl) = get_prop(scope, this, "_relList")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        rv.set(rl);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(dtl) = prop_fn(scope, global, "DOMTokenList") {
        let rk = v8_str(scope, "rel");
        if let Some(inst) = dtl.new_instance(scope, &[this.into(), rk.into()]) {
            def_own_hidden(scope, this, "_relList", inst.into());
            rv.set(inst.into());
        }
    }
});

webidl_cb!(fn cb_svg_style_dis_get(scope, args, mut rv) {
    rv.set_bool(el_has_attr(scope, args.this(), "disabled"));
});

webidl_cb!(fn cb_svg_style_dis_set(scope, args) {
    if args.get(0).boolean_value(scope) {
        el_set_attr(scope, args.this(), "disabled", "");
    } else {
        el_rm_attr(scope, args.this(), "disabled");
    }
});

webidl_cb!(fn cb_svg_viewbox_get(scope, args, mut rv) {
    let raw = el_get_attr(scope, args.this(), "viewBox").unwrap_or_default();
    let parts_v: Vec<&str> = raw
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .collect();
    let mut v = [0.0; 4];
    if parts_v.len() == 4 {
        let mut parsed = [0.0; 4];
        let mut ok = true;
        for (i, p) in parts_v.iter().enumerate() {
            match p.parse::<f64>() {
                Ok(n) if !n.is_nan() => parsed[i] = n,
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            v = parsed;
        }
    }
    let rect = v8::Object::new(scope);
    set_num(scope, rect, "x", v[0]);
    set_num(scope, rect, "y", v[1]);
    set_num(scope, rect, "width", v[2]);
    set_num(scope, rect, "height", v[3]);
    let out = v8::Object::new(scope);
    set_prop(scope, out, "baseVal", rect.into());
    set_prop(scope, out, "animVal", rect.into());
    rv.set(out.into());
});

// ---------- HTMLCanvasElement methods & width/height ------------------------

webidl_cb!(fn cb_canvas_get_ctx(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "HTMLCanvasElement",
        "getContext",
    ) {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let f = priv_get_fn(scope, global, b"diting#g:canvasGetContext")?;
    rv_opt(&mut rv, crate::webidl::finalize::finalize_ladders::call_forwarded(scope, f, args.this().into(), &args));
});

webidl_cb!(fn cb_canvas_to_data_url(scope, global, args, mut rv) -> Option<()> {
    let f = priv_get_fn(scope, global, b"diting#g:canvasToDataURL")?;
    rv_opt(&mut rv, f.call(scope, args.this().into(), &[args.get(0), args.get(1)]));
});

webidl_cb!(fn cb_canvas_to_blob(scope, global, args, mut rv) -> Option<()> {
    let f = priv_get_fn(scope, global, b"diting#g:canvasToBlob")?;
    rv_opt(&mut rv, f.call(
        scope,
        args.this().into(),
        &[args.get(0), args.get(1), args.get(2)],
    ));
});

fn parse_js_int10(s: &str) -> Option<i64> {
    let t = s.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let (sign, rest) = if let Some(p) = t.strip_prefix('-') {
        (-1i64, p)
    } else if let Some(p) = t.strip_prefix('+') {
        (1i64, p)
    } else {
        (1i64, t)
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<i64>().ok().map(|v| v * sign)
}

webidl_cb!(fn cb_canvas_dim_get(scope, args, mut rv) {
    let is_w = args.data().int32_value(scope).unwrap_or(0) == 0;
    let dim = if is_w { "width" } else { "height" };
    let fallback = if is_w { 300 } else { 150 };
    let val = el_get_attr(scope, args.this(), dim)
        .and_then(|s| parse_js_int10(&s))
        .filter(|&v| (0..=i32::MAX as i64).contains(&v))
        .map(|v| v as i32)
        .unwrap_or(fallback);
    rv.set_int32(val);
});

webidl_cb!(fn cb_canvas_dim_set(scope, args) -> Option<()> {
    let is_w = args.data().int32_value(scope).unwrap_or(0) == 0;
    let dim = if is_w { "width" } else { "height" };
    let raw = args.get(0).number_value(scope)?;
    let fallback = if is_w { 300 } else { 150 };
    let u = super::reflect::to_uint32(raw);
    let vi = if u > i32::MAX as u32 {
        fallback
    } else {
        u as i32
    };
    let this = args.this();
    el_set_attr(scope, this, dim, &vi.to_string());
    if let Some(ctx) = prop_obj(scope, this, "_ctx")
        && get_prop(scope, ctx, "_resize").is_some_and(|x| x.is_function()) {
            let clamped = vi.min(32767);
            let w_v = if is_w {
                v8::Integer::new(scope, clamped).into()
            } else {
                let cur_w = prop_i32(scope, this, "width").unwrap_or(300).min(32767);
                v8::Integer::new(scope, cur_w).into()
            };
            let h_v = if !is_w {
                v8::Integer::new(scope, clamped).into()
            } else {
                let cur_h = prop_i32(scope, this, "height").unwrap_or(150).min(32767);
                v8::Integer::new(scope, cur_h).into()
            };
            let _ = call_method(scope, ctx, "_resize", &[w_v, h_v]);
        }
});

// ---------- Installer -------------------------------------------------------

pub(crate) fn install_svg_and_canvas(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some((elem_ctor, _)) = svg_proto(scope, global, "Element") else {
        return;
    };
    let Some((svg_el_ctor, _)) = build_elem_sub_ctor(
        scope,
        global,
        "SVGElement",
        elem_ctor,
        cb_svg_element_ctor,
        None,
    ) else {
        return;
    };
    set_prop(scope, global, "SVGElement", svg_el_ctor.into());

    // __diting_domNative
    {
        let dn = v8::Object::new(scope);
        for k in ["HTMLElement", "HTMLFormElement", "SVGElement"] {
            if let Some(c) = get_prop(scope, global, k) {
                set_prop(scope, dn, k, c);
            }
        }
        priv_set(scope, global, b"diting#g:domNative", dn.into());
    }

    // SVGGraphicsElement
    let Some((gfx_ctor, gfx_p)) = mint_svg_sub(scope, global, "SVGGraphicsElement", svg_el_ctor)
    else {
        return;
    };
    svg_dmth(scope, gfx_p, "getBBox", 0, cb_svg_gfx_bbox, None);
    svg_dmth(scope, gfx_p, "getScreenCTM", 0, cb_svg_gfx_screen_ctm, None);
    svg_dmth(scope, gfx_p, "getCTM", 0, cb_svg_gfx_ctm, None);

    // SVGPoint initial class shell (later finalized by install_svg_root)
    if let Some((pt_c, _)) = crate::webidl::core::value_families::build_iface(
        scope,
        global,
        "SVGPoint",
        0,
        cb_svg_point_init_ctor,
        None,
    ) {
        set_prop(scope, global, "SVGPoint", pt_c.into());
    }

    let Some((geom_ctor, geom_p)) = mint_svg_sub(scope, global, "SVGGeometryElement", gfx_ctor)
    else {
        return;
    };
    svg_dmth(
        scope,
        geom_p,
        "getTotalLength",
        0,
        cb_svg_geom_total_len,
        None,
    );
    svg_dmth(
        scope,
        geom_p,
        "getPointAtLength",
        1,
        cb_svg_geom_pt_at_len,
        None,
    );

    let Some((svg_svg_ctor, _)) = mint_svg_sub(scope, global, "SVGSVGElement", gfx_ctor) else {
        return;
    };
    let Some((tc_ctor, tc_p)) = mint_svg_sub(scope, global, "SVGTextContentElement", gfx_ctor)
    else {
        return;
    };
    svg_dmth(scope, tc_p, "getExtentOfChar", 0, cb_svg_gfx_bbox, None);
    svg_dmth(
        scope,
        tc_p,
        "getSubStringLength",
        0,
        crate::webidl::core::v8_util::cb_ret_zero,
        None,
    );
    svg_dmth(
        scope,
        tc_p,
        "getComputedTextLength",
        0,
        crate::webidl::core::v8_util::cb_ret_zero,
        None,
    );

    let Some((tp_ctor, _)) = mint_svg_sub(scope, global, "SVGTextPositioningElement", tc_ctor)
    else {
        return;
    };
    let Some((anim_ctor, _)) = mint_svg_sub(scope, global, "SVGAnimationElement", svg_el_ctor)
    else {
        return;
    };
    let Some((feds_ctor, _)) = mint_svg_sub(scope, global, "SVGFEDropShadowElement", svg_el_ctor)
    else {
        return;
    };

    let svg_tag_map = priv_get_map(scope, global, b"diting#g:svgTagMap");

    let defs: &[(&str, Local<v8::Function>, &[&str])] = &[
        ("SVGGElement", gfx_ctor, &["g"]),
        ("SVGDefsElement", gfx_ctor, &["defs"]),
        ("SVGSwitchElement", gfx_ctor, &["switch"]),
        ("SVGImageElement", gfx_ctor, &["image"]),
        ("SVGUseElement", gfx_ctor, &["use"]),
        ("SVGAElement", gfx_ctor, &["a"]),
        ("SVGForeignObjectElement", gfx_ctor, &["foreignObject"]),
        ("SVGClipPathElement", svg_el_ctor, &["clipPath"]),
        ("SVGPathElement", geom_ctor, &["path"]),
        ("SVGRectElement", geom_ctor, &["rect"]),
        ("SVGCircleElement", geom_ctor, &["circle"]),
        ("SVGEllipseElement", geom_ctor, &["ellipse"]),
        ("SVGLineElement", geom_ctor, &["line"]),
        ("SVGPolylineElement", geom_ctor, &["polyline"]),
        ("SVGPolygonElement", geom_ctor, &["polygon"]),
        ("SVGTextElement", tp_ctor, &["text"]),
        ("SVGTSpanElement", tp_ctor, &["tspan"]),
        (
            "SVGAnimateElement",
            anim_ctor,
            &["animate", "set", "animateMotion", "animateTransform"],
        ),
        ("SVGTitleElement", svg_el_ctor, &["title"]),
        ("SVGDescElement", svg_el_ctor, &["desc"]),
        ("SVGStyleElement", svg_el_ctor, &["style"]),
        ("SVGSymbolElement", gfx_ctor, &["symbol"]),
        ("SVGMarkerElement", svg_el_ctor, &["marker"]),
        ("SVGPatternElement", svg_el_ctor, &["pattern"]),
        ("SVGStopElement", svg_el_ctor, &["stop"]),
    ];
    for &(name, base, tags) in defs {
        if let Some((c, _)) = mint_svg_sub(scope, global, name, base)
            && let Some(m) = svg_tag_map
        {
            for &t in tags {
                let tk = v8_str(scope, t);
                let _ = m.set(scope, tk.into(), c.into());
            }
        }
    }
    if let Some(m) = svg_tag_map {
        let ftk = v8_str(scope, "feDropShadow");
        let _ = m.set(scope, ftk.into(), feds_ctor.into());
    }

    if let Some((grad_ctor, _)) = mint_svg_sub(scope, global, "SVGGradientElement", svg_el_ctor) {
        if let Some((lin, _)) = mint_svg_sub(scope, global, "SVGLinearGradientElement", grad_ctor)
            && let Some(m) = svg_tag_map
        {
            let tk = v8_str(scope, "linearGradient");
            let _ = m.set(scope, tk.into(), lin.into());
        }
        if let Some((rad, _)) = mint_svg_sub(scope, global, "SVGRadialGradientElement", grad_ctor)
            && let Some(m) = svg_tag_map
        {
            let tk = v8_str(scope, "radialGradient");
            let _ = m.set(scope, tk.into(), rad.into());
        }
    }
    if let Some(m) = svg_tag_map {
        let tk = v8_str(scope, "svg");
        let _ = m.set(scope, tk.into(), svg_svg_ctor.into());
    }

    let href_slot: Local<v8::Value> = v8_str(scope, "href").into();
    let type_slot: Local<v8::Value> = v8_str(scope, "type").into();
    let rel_slot: Local<v8::Value> = v8_str(scope, "rel").into();

    if let Some((_, p)) = svg_proto(scope, global, "SVGAElement") {
        svg_dacc(
            scope,
            p,
            "href",
            cb_svg_str_refl_get,
            Some(cb_svg_str_refl_set),
            Some(href_slot),
        );
        svg_dacc(
            scope,
            p,
            "type",
            cb_svg_str_refl_get,
            Some(cb_svg_str_refl_set),
            Some(type_slot),
        );
        svg_dacc(
            scope,
            p,
            "rel",
            cb_svg_str_refl_get,
            Some(cb_svg_str_refl_set),
            Some(rel_slot),
        );
        svg_dacc(scope, p, "relList", cb_svg_a_rellist_get, None, None);
    }
    for cn in [
        "SVGUseElement",
        "SVGImageElement",
        "SVGPatternElement",
        "SVGGradientElement",
    ] {
        if let Some((_, p)) = svg_proto(scope, global, cn) {
            svg_dacc(
                scope,
                p,
                "href",
                cb_svg_str_refl_get,
                Some(cb_svg_str_refl_set),
                Some(href_slot),
            );
        }
    }
    if let Some((_, p)) = svg_proto(scope, global, "SVGStyleElement") {
        svg_dacc(
            scope,
            p,
            "disabled",
            cb_svg_style_dis_get,
            Some(cb_svg_style_dis_set),
            None,
        );
        svg_dacc(
            scope,
            p,
            "type",
            cb_svg_str_refl_get,
            Some(cb_svg_str_refl_set),
            Some(type_slot),
        );
        svg_dacc(scope, p, "sheet", cb_elem_sheet_get, None, None);
    }
    for cn in ["SVGSVGElement", "SVGMarkerElement", "SVGPatternElement"] {
        if let Some((_, p)) = svg_proto(scope, global, cn) {
            svg_dacc(scope, p, "viewBox", cb_svg_viewbox_get, None, None);
        }
    }

    // HTMLCanvasElement methods & width/height
    if let Some((_, cp)) = svg_proto(scope, global, "HTMLCanvasElement") {
        svg_dmth(scope, cp, "getContext", 1, cb_canvas_get_ctx, None);
        svg_dmth(scope, cp, "toDataURL", 2, cb_canvas_to_data_url, None);
        svg_dmth(scope, cp, "toBlob", 3, cb_canvas_to_blob, None);
        let i0 = v8::Integer::new(scope, 0);
        let i1 = v8::Integer::new(scope, 1);
        svg_dacc(
            scope,
            cp,
            "width",
            cb_canvas_dim_get,
            Some(cb_canvas_dim_set),
            Some(i0.into()),
        );
        svg_dacc(
            scope,
            cp,
            "height",
            cb_canvas_dim_get,
            Some(cb_canvas_dim_set),
            Some(i1.into()),
        );
    }
}
