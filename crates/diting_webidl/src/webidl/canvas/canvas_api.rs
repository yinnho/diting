//! Native WebIDL Canvas2D object & state surfaces (Phase C3a).
//!
//! Replaces `platform/canvasobjects.impl.js` and `platform/canvasstate.impl.js`:
//! - `CanvasGradient`, `CanvasPattern` + `createLinearGradient`,
//!   `createRadialGradient`, `createConicGradient`, `createPattern`
//! - `CanvasRenderingContext2D` state attributes (19 accessors) and methods
//!   (`getLineDash`, `setLineDash`, `isContextLost`, `getContextAttributes`,
//!   `drawFocusIfNeeded`, `reset`, `roundRect`).

use super::canvas_font::PRIV_C2D_FONT;
use crate::webidl::core::convert::{
    boolean, dom_string, double, fail, illegal_invocation, sequence, throw_dom_exception,
    throw_range_error,
};
use crate::webidl::core::v8_helpers::{rv_opt, set_istr};
use crate::webidl::core::v8_util::{as_arr, as_obj, istr, priv_get_obj, priv_set, webidl_cb};
use crate::webidl::core::value_families::{
    build_iface, call_method, define_method_on, is_instance_of_global, object_create, require_args,
    seal_iface,
};
use crate::webidl::finalize::finalize_core::{get_proto, obj_helpers};
use crate::webidl::finalize::finalize_window::{
    define_accessor, make_native_fn, make_native_fn_fast,
};
use v8::{Local, Name};

const PRIV_C2D_GRAD: &[u8] = b"diting#c2d_grad";
const PRIV_C2D_PAT: &[u8] = b"diting#c2d_pat";
pub(crate) const PRIV_C2D_ATTR: &[u8] = b"diting#c2d_attr";
const PRIV_C2D_STYLE: &[u8] = b"diting#c2d_style";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_canvas_illegal_ctor, cb_gradient_add_stop, cb_ctx_linear_grad, cb_ctx_radial_grad,
    cb_ctx_conic_grad, cb_ctx_create_pattern, cb_pattern_set_transform, cb_ctx_state_get,
    cb_ctx_state_set, cb_ctx_hot_style_get, cb_ctx_hot_style_set, cb_ctx_get_line_dash,
    cb_ctx_set_line_dash, cb_ctx_is_lost, cb_ctx_get_attrs, cb_ctx_draw_focus, cb_ctx_reset,
    cb_ctx_round_rect,
);

// ---------------------------------------------------------------------------
// CanvasGradient & CanvasPattern
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_canvas_illegal_ctor(scope, args) {
    let name = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "CanvasGradient"
    } else {
        "CanvasPattern"
    };
    fail(
        scope,
        "Illegal constructor",
        Some(&format!("Failed to construct '{name}'")),
    );
});

pub(super) fn check_ctx_receiver(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
) -> bool {
    if super::canvas2d_raster::c2d_id_fast(this).is_some() {
        return true;
    }
    let global = scope.get_current_context().global(scope);
    if is_instance_of_global(scope, global, this.into(), "CanvasRenderingContext2D")
        || is_instance_of_global(
            scope,
            global,
            this.into(),
            "OffscreenCanvasRenderingContext2D",
        )
    {
        return true;
    }
    if crate::dom_wrapper::has_child_iframes(scope)
        && let Some(tg) =
            crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
        && (is_instance_of_global(scope, tg, this.into(), "CanvasRenderingContext2D")
            || is_instance_of_global(scope, tg, this.into(), "OffscreenCanvasRenderingContext2D"))
    {
        return true;
    }
    if crate::dom_wrapper::has_child_iframes(scope)
        && let Some(proto) = this.get_prototype(scope)
        && let Some(hp) = crate::webidl::iframe::iframe_proto::host_proto_of(scope, proto)
    {
        let tg = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or(global);
        for name in [
            "CanvasRenderingContext2D",
            "OffscreenCanvasRenderingContext2D",
        ] {
            if let Some((_, p)) = get_proto(scope, tg, name)
                && hp.strict_equals(p.into())
            {
                return true;
            }
        }
    }
    illegal_invocation(scope);
    false
}

/// Return the private-slot host object for a Canvas2D context: for 6-field
/// packed contexts, store lazy cold slots (`PRIV_C2D_ATTR`, `PRIV_C2D_STYLE`)
/// on internal-field 1 (`st`) so `ctx`'s own V8 Map never mutates or triggers
/// `MigrateToMap` across canvases.
#[inline]
pub(super) fn c2d_slot_holder<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if this.internal_field_count() == super::canvas2d_raster::C2D_PACKED_FIELD_COUNT
        && let Some(raw) = this.get_internal_field(scope, 1)
        && let Ok(val) = Local::<v8::Value>::try_from(raw)
        && let Ok(st) = Local::<v8::Object>::try_from(val)
    {
        return st;
    }
    Local::new(scope, this)
}

fn is_valid_color(scope: &mut v8::PinScope<'_, '_>, raw: &str) -> bool {
    if raw.is_empty() {
        return false;
    }
    let x = raw.trim();
    if x.eq_ignore_ascii_case("currentcolor") || x.eq_ignore_ascii_case("transparent") {
        return true;
    }
    let global = scope.get_current_context().global(scope);
    let ck = istr(scope, b"CSS");
    if let Some(css) = global.get(scope, ck.into()).and_then(as_obj) {
        let prop_v: Local<v8::Value> = istr(scope, b"color").into();
        let val_v: Local<v8::Value> = v8::String::new(scope, x).unwrap().into();
        v8::tc_scope!(let tc, scope);
        if let Some(res) = call_method(tc, css, "supports", &[prop_v, val_v]) {
            return res.boolean_value(tc);
        }
    }
    if let Some(hex) = x.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    if !x.is_empty() && x.bytes().all(|b| b.is_ascii_alphabetic()) {
        return true;
    }
    if let Some(paren) = x.find('(')
        && x.ends_with(')')
        && x.len() > paren + 2
    {
        let fn_name = x[..paren].to_ascii_lowercase();
        return matches!(
            fn_name.as_str(),
            "rgb" | "rgba" | "hsl" | "hsla" | "hwb" | "lab" | "lch" | "oklab" | "oklch" | "color"
        );
    }
    false
}

webidl_cb!(fn cb_gradient_add_stop(scope, args) -> Option<()> {
    let Some(g) = priv_get_obj(scope, args.this(), PRIV_C2D_GRAD) else {
        illegal_invocation(scope);
        return None;
    };
    const PRE: &str = "Failed to execute 'addColorStop' on 'CanvasGradient'";
    if !require_args(scope, args.length(), 2, PRE) {
        return None;
    }
    let o = double(scope, args.get(0), PRE)?;
    if !(0.0..=1.0).contains(&o) {
        let o_str = v8::Number::new(scope, o)
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| o.to_string());
        throw_dom_exception(
            scope,
            &format!("{PRE}: The provided value ({o_str}) is outside the range (0.0, 1.0)."),
            "IndexSizeError",
        );
        return None;
    }
    let c = dom_string(scope, args.get(1), PRE)?;
    if !is_valid_color(scope, &c) {
        throw_dom_exception(
            scope,
            &format!("{PRE}: The value provided ('{c}') could not be parsed as a color."),
            "SyntaxError",
        );
        return None;
    }
    let sk = istr(scope, b"stops");
    if let Some(stops) = g.get(scope, sk.into()).and_then(as_arr) {
        let idx = stops.length();
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, v8::Number::new(scope, o).into());
        pair.set_index(scope, 1, v8::String::new(scope, &c).unwrap().into());
        stops.set_index(scope, idx, pair.into());
    }
});

const PRIV_CANVAS_GP: &[u8] = b"diting#s:canvas_gp";
const PRIV_CANVAS_PP: &[u8] = b"diting#s:canvas_pp";

fn make_gradient<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _proto_slot: Local<'_, v8::Value>,
    kind: &str,
    nums: &[f64],
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let proto = priv_get_obj(scope, global, PRIV_CANVAS_GP)?;
    let g = object_create(scope, proto)?;
    let st = v8::Object::new(scope);
    let kk = istr(scope, b"kind");
    let vk = istr(scope, b"vals");
    let sk = istr(scope, b"stops");
    let vals = v8::Array::new(scope, nums.len() as i32);
    for (i, &n) in nums.iter().enumerate() {
        vals.set_index(scope, i as u32, v8::Number::new(scope, n).into());
    }
    let _ = st.set(
        scope,
        kk.into(),
        v8::String::new(scope, kind).unwrap().into(),
    );
    let _ = st.set(scope, vk.into(), vals.into());
    let _ = st.set(scope, sk.into(), v8::Array::new(scope, 0).into());
    priv_set(scope, g, PRIV_C2D_GRAD, st.into());
    Some(g.into())
}

webidl_cb!(fn cb_ctx_linear_grad(scope, args, mut rv) -> Option<()> {
    if !check_ctx_receiver(scope, args.this()) {
        return None;
    }
    const PRE: &str = "Failed to execute 'createLinearGradient' on 'CanvasRenderingContext2D'";
    if !require_args(scope, args.length(), 4, PRE) {
        return None;
    }
    let mut nums = [0.0; 4];
    for (i, slot) in nums.iter_mut().enumerate() {
        let n = (double(scope, args.get(i as i32), PRE))?;
        *slot = n;
    }
    rv_opt(&mut rv, make_gradient(scope, args.data(), "linear", &nums));
});

webidl_cb!(fn cb_ctx_radial_grad(scope, args, mut rv) -> Option<()> {
    if !check_ctx_receiver(scope, args.this()) {
        return None;
    }
    const PRE: &str = "Failed to execute 'createRadialGradient' on 'CanvasRenderingContext2D'";
    if !require_args(scope, args.length(), 6, PRE) {
        return None;
    }
    let mut nums = [0.0; 6];
    for (i, slot) in nums.iter_mut().enumerate() {
        let n = (double(scope, args.get(i as i32), PRE))?;
        *slot = n;
    }
    if nums[2] < 0.0 {
        throw_dom_exception(
            scope,
            &format!("{PRE}: The r0 provided is less than 0."),
            "IndexSizeError",
        );
        return None;
    }
    if nums[5] < 0.0 {
        throw_dom_exception(
            scope,
            &format!("{PRE}: The r1 provided is less than 0."),
            "IndexSizeError",
        );
        return None;
    }
    rv_opt(&mut rv, make_gradient(scope, args.data(), "radial", &nums));
});

webidl_cb!(fn cb_ctx_conic_grad(scope, args, mut rv) -> Option<()> {
    if !check_ctx_receiver(scope, args.this()) {
        return None;
    }
    const PRE: &str = "Failed to execute 'createConicGradient' on 'CanvasRenderingContext2D'";
    if !require_args(scope, args.length(), 3, PRE) {
        return None;
    }
    let mut nums = [0.0; 3];
    for (i, slot) in nums.iter_mut().enumerate() {
        let n = (double(scope, args.get(i as i32), PRE))?;
        *slot = n;
    }
    rv_opt(&mut rv, make_gradient(scope, args.data(), "conic", &nums));
});

const IMAGE_SOURCE_CTORS: &[&str] = &[
    "HTMLCanvasElement",
    "HTMLImageElement",
    "HTMLVideoElement",
    "ImageBitmap",
    "OffscreenCanvas",
    "SVGImageElement",
    "VideoFrame",
];
const PATTERN_REPS: &[&str] = &["repeat", "no-repeat", "repeat-x", "repeat-y"];

webidl_cb!(fn cb_ctx_create_pattern(scope, args, mut rv) -> Option<()> {
    if !check_ctx_receiver(scope, args.this()) {
        return None;
    }
    const PRE: &str = "Failed to execute 'createPattern' on 'CanvasRenderingContext2D'";
    if !require_args(scope, args.length(), 2, PRE) {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let img = args.get(0);
    let is_src = img.is_object()
        && !img.is_null()
        && IMAGE_SOURCE_CTORS
            .iter()
            .any(|&c| is_instance_of_global(scope, global, img, c));
    if !is_src {
        fail(
            scope,
            "The provided value is not of type '(CSSImageValue or HTMLCanvasElement or HTMLImageElement or HTMLVideoElement or ImageBitmap or OffscreenCanvas or SVGImageElement or VideoFrame)'.",
            Some(PRE),
        );
        return None;
    }
    let rep_arg = args.get(1);
    let rep_str = if rep_arg.is_null_or_undefined() {
        "repeat".to_string()
    } else {
        let r = dom_string(scope, rep_arg, PRE)?;
        if r.is_empty() {
            "repeat".to_string()
        } else if PATTERN_REPS.contains(&r.as_str()) {
            r
        } else {
            throw_dom_exception(
                scope,
                &format!("{PRE}: The provided type ('{r}') is not one of 'repeat', 'no-repeat', 'repeat-x', or 'repeat-y'."),
                "SyntaxError",
            );
            return None;
        }
    };

    if let Some(img_obj) = as_obj(img) {
        if is_instance_of_global(scope, global, img, "HTMLCanvasElement") {
            let wk = istr(scope, b"width");
            let hk = istr(scope, b"height");
            let w = img_obj
                .get(scope, wk.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let h = img_obj
                .get(scope, hk.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            if w == 0.0 || h == 0.0 {
                throw_dom_exception(
                    scope,
                    &format!("{PRE}: The image argument is a canvas element with a width or height of 0."),
                    "InvalidStateError",
                );
                return None;
            }
        }
        if is_instance_of_global(scope, global, img, "HTMLImageElement") {
            let ck = istr(scope, b"complete");
            if let Some(cv) = img_obj.get(scope, ck.into())
                && cv.is_boolean() && !cv.boolean_value(scope) {
                    rv.set_null();
                    return None;
                }
        }
    }

    let global = scope.get_current_context().global(scope);
    let proto = priv_get_obj(scope, global, PRIV_CANVAS_PP)?;
    let p = object_create(scope, proto)?;
    let st = v8::Object::new(scope);
    let ik = istr(scope, b"image");
    let rk = istr(scope, b"repetition");
    let tk = istr(scope, b"transform");
    let _ = st.set(scope, ik.into(), img);
    let _ = st.set(
        scope,
        rk.into(),
        v8::String::new(scope, &rep_str).unwrap().into(),
    );
    let _ = st.set(scope, tk.into(), v8::null(scope).into());
    priv_set(scope, p, PRIV_C2D_PAT, st.into());
    rv.set(p.into());
});

webidl_cb!(fn cb_pattern_set_transform(scope, args) {
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_C2D_PAT) else {
        illegal_invocation(scope);
        return;
    };
    let m = args.get(0);
    if !m.is_undefined() && !m.is_null() && (!m.is_object() || m.is_function()) {
        fail(
            scope,
            "The provided value is not of type 'DOMMatrix2DInit'.",
            Some("Failed to execute 'setTransform' on 'CanvasPattern'"),
        );
        return;
    }
    let tk = istr(scope, b"transform");
    let val: Local<v8::Value> = if m.is_undefined() {
        v8::null(scope).into()
    } else {
        m
    };
    let _ = st.set(scope, tk.into(), val);
});

// ---------------------------------------------------------------------------
// CanvasRenderingContext2D state attributes & methods
// ---------------------------------------------------------------------------

#[rustfmt::skip]
pub(crate) const STATE_ATTRS: &[&str] = &[
    "lang", "direction", "fontKerning", "fontStretch", "fontVariantCaps", "letterSpacing",
    "textRendering", "wordSpacing", "filter", "imageSmoothingQuality", "shadowColor",
    "imageSmoothingEnabled", "shadowOffsetX", "shadowOffsetY", "shadowBlur",
    "miterLimit", "lineDashOffset",
];

pub(crate) fn fill_state_defaults(scope: &mut v8::PinScope<'_, '_>, s: Local<v8::Object>) {
    let str_fields: [(&str, &str); 11] = [
        ("lang", "inherit"),
        ("direction", "inherit"),
        ("fontKerning", "auto"),
        ("fontStretch", "normal"),
        ("fontVariantCaps", "normal"),
        ("letterSpacing", "0px"),
        ("textRendering", "auto"),
        ("wordSpacing", "0px"),
        ("filter", "none"),
        ("imageSmoothingQuality", "low"),
        ("shadowColor", "rgba(0, 0, 0, 0)"),
    ];
    for (k, v) in str_fields {
        let ks = v8::String::new(scope, k).unwrap();
        let vs = v8::String::new(scope, v).unwrap();
        let _ = s.set(scope, ks.into(), vs.into());
    }
    let k_ise = istr(scope, b"imageSmoothingEnabled");
    let _ = s.set(scope, k_ise.into(), v8::Boolean::new(scope, true).into());
    let num_fields: [(&str, f64); 5] = [
        ("shadowOffsetX", 0.0),
        ("shadowOffsetY", 0.0),
        ("shadowBlur", 0.0),
        ("miterLimit", 10.0),
        ("lineDashOffset", 0.0),
    ];
    for (k, n) in num_fields {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = s.set(scope, ks.into(), v8::Number::new(scope, n).into());
    }
    let k_ld = istr(scope, b"lineDash");
    let _ = s.set(scope, k_ld.into(), v8::Array::new(scope, 0).into());
}

fn get_or_init_ctx_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !check_ctx_receiver(scope, this) {
        return None;
    }
    let holder = c2d_slot_holder(scope, this);
    if let Some(existing) = priv_get_obj(scope, holder, PRIV_C2D_ATTR) {
        return Some(existing);
    }
    let s = v8::Object::new(scope);
    fill_state_defaults(scope, s);
    priv_set(scope, holder, PRIV_C2D_ATTR, s.into());
    Some(s)
}

fn is_css_length(s: &str) -> bool {
    let b = s.as_bytes();
    if b.is_empty() {
        return false;
    }
    let mut i = 0;
    if b[i] == b'+' || b[i] == b'-' {
        i += 1;
    }
    let start_num = i;
    let mut has_digit = false;
    while i < b.len() && b[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
        if !has_digit || (start_num + 1 == frac_start && i == frac_start) {
            return false;
        }
    }
    if !has_digit {
        return false;
    }
    let unit = s[i..].to_ascii_lowercase();
    matches!(
        unit.as_str(),
        "px" | "em"
            | "rem"
            | "pt"
            | "pc"
            | "cm"
            | "mm"
            | "in"
            | "ex"
            | "ch"
            | "vw"
            | "vh"
            | "vmin"
            | "vmax"
            | "q"
    )
}

fn is_valid_filter(s: &str) -> bool {
    if s == "none" {
        return true;
    }
    let Some(paren) = s.find('(') else {
        return false;
    };
    paren > 0
        && s.ends_with(')')
        && s[..paren]
            .bytes()
            .all(|b| b.is_ascii_alphabetic() || b == b'-')
}

webidl_cb!(fn cb_ctx_state_get(scope, args, mut rv) -> Option<()> {
    let idx = args.data().uint32_value(scope).unwrap_or(u32::MAX) as usize;
    let Some(&name) = STATE_ATTRS.get(idx) else {
        illegal_invocation(scope);
        return None;
    };
    let st = get_or_init_ctx_state(scope, args.this())?;
    let k = istr(scope, name.as_bytes());
    rv_opt(&mut rv, st.get(scope, k.into()));
});

fn enum_allowed(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "direction" => &["ltr", "rtl", "inherit"],
        "fontKerning" => &["auto", "normal", "none"],
        "fontStretch" => &[
            "ultra-condensed",
            "extra-condensed",
            "condensed",
            "semi-condensed",
            "normal",
            "semi-expanded",
            "expanded",
            "extra-expanded",
            "ultra-expanded",
        ],
        "fontVariantCaps" => &[
            "normal",
            "small-caps",
            "all-small-caps",
            "petite-caps",
            "all-petite-caps",
            "unicase",
            "titling-caps",
        ],
        "imageSmoothingQuality" => &["low", "medium", "high"],
        "textRendering" => &[
            "auto",
            "optimizeSpeed",
            "optimizeLegibility",
            "geometricPrecision",
        ],
        _ => return None,
    })
}

webidl_cb!(fn cb_ctx_state_set(scope, args) -> Option<()> {
    let idx = args.data().uint32_value(scope).unwrap_or(u32::MAX) as usize;
    let Some(&name) = STATE_ATTRS.get(idx) else {
        illegal_invocation(scope);
        return None;
    };
    let this = args.this();
    let st = get_or_init_ctx_state(scope, this)?;
    let v = args.get(0);
    let k = istr(scope, name.as_bytes());
    if let Some(allowed) = enum_allowed(name) {
        let s = v.to_string(scope)?;
        let rs = s.to_rust_string_lossy(scope);
        if allowed.contains(&rs.as_str()) {
            let _ = st.set(scope, k.into(), s.into());
            super::canvas2d_raster::bump_c2d_attr_ver(scope, this);
        }
        return None;
    }
    let mut changed = false;
    match name {
        "lang" => {
            if let Some(s) = v.to_string(scope) {
                let _ = st.set(scope, k.into(), s.into());
                changed = true;
            }
        }
        "letterSpacing" | "wordSpacing" => {
            let s = v.to_string(scope)?;
            let rs = s.to_rust_string_lossy(scope);
            if is_css_length(&rs) {
                let _ = st.set(scope, k.into(), s.into());
                changed = true;
            }
        }
        "filter" => {
            let s = v.to_string(scope)?;
            let trimmed = s.to_rust_string_lossy(scope).trim().to_string();
            if is_valid_filter(&trimmed) {
                let _ = st.set(
                    scope,
                    k.into(),
                    v8::String::new(scope, &trimmed).unwrap().into(),
                );
                changed = true;
            }
        }
        "shadowColor" => {
            let s = v.to_string(scope)?;
            let trimmed = s.to_rust_string_lossy(scope).trim().to_string();
            if !trimmed.is_empty() {
                let _ = st.set(
                    scope,
                    k.into(),
                    v8::String::new(scope, &trimmed).unwrap().into(),
                );
                changed = true;
            }
        }
        "imageSmoothingEnabled" => {
            let b = boolean(scope, v);
            let _ = st.set(scope, k.into(), v8::Boolean::new(scope, b).into());
            changed = true;
        }
        "shadowOffsetX" | "shadowOffsetY" | "lineDashOffset" => {
            if let Some(n) = v.number_value(scope)
                && n.is_finite()
            {
                let _ = st.set(scope, k.into(), v8::Number::new(scope, n).into());
                changed = true;
            }
        }
        "shadowBlur" => {
            if let Some(n) = v.number_value(scope)
                && n.is_finite()
                && n >= 0.0
            {
                let _ = st.set(scope, k.into(), v8::Number::new(scope, n).into());
                changed = true;
            }
        }
        "miterLimit" => {
            if let Some(n) = v.number_value(scope)
                && n.is_finite()
                && n > 0.0
            {
                let _ = st.set(scope, k.into(), v8::Number::new(scope, n).into());
                changed = true;
            }
        }
        _ => {}
    }
    if changed {
        super::canvas2d_raster::bump_c2d_attr_ver(scope, this);
    }
});

webidl_cb!(fn cb_ctx_get_line_dash(scope, args, mut rv) -> Option<()> {
    let st = get_or_init_ctx_state(scope, args.this())?;
    let lk = istr(scope, b"lineDash");
    let out = v8::Array::new(scope, 0);
    if let Some(arr) = st.get(scope, lk.into()).and_then(as_arr) {
        for i in 0..arr.length() {
            if let Some(v) = arr.get_index(scope, i) {
                out.set_index(scope, i, v);
            }
        }
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_ctx_set_line_dash(scope, args) -> Option<()> {
    let st = get_or_init_ctx_state(scope, args.this())?;
    const PRE: &str = "Failed to execute 'setLineDash' on 'CanvasRenderingContext2D'";
    if !require_args(scope, args.length(), 1, PRE) {
        return None;
    }
    let items = sequence(scope, args.get(0), PRE)?;
    let mut nums = Vec::with_capacity(items.len());
    for item in items {
        let n = item.number_value(scope)?;
        if !n.is_finite() || n < 0.0 {
            return None;
        }
        nums.push(n);
    }
    let total = if nums.len() % 2 == 1 {
        nums.len() * 2
    } else {
        nums.len()
    };
    let out = v8::Array::new(scope, total as i32);
    for (i, &n) in nums.iter().enumerate() {
        out.set_index(scope, i as u32, v8::Number::new(scope, n).into());
    }
    if nums.len() % 2 == 1 {
        for (i, &n) in nums.iter().enumerate() {
            out.set_index(
                scope,
                (nums.len() + i) as u32,
                v8::Number::new(scope, n).into(),
            );
        }
    }
    set_istr(scope, st, b"lineDash", out.into());
    if let Some(id) = super::canvas2d_raster::c2d_id_of(scope, args.this()) {
        let has_dash = !nums.is_empty();
        let _ = super::canvas2d_raster::with_c2d_native_mut(id, |ns| {
            ns.has_line_dash = has_dash;
            ns.attr_ver = ns.attr_ver.wrapping_add(1);
        });
    } else {
        super::canvas2d_raster::bump_c2d_attr_ver(scope, args.this());
    }
});

// ---------------------------------------------------------------------------
// Native-mirrored hot style accessors (`fillStyle`, `strokeStyle`,
// `globalAlpha`, `lineWidth`, `globalCompositeOperation`, `textAlign`,
// `textBaseline`, `lineCap`, `lineJoin`)
// ---------------------------------------------------------------------------

pub(super) const HOT_STYLE_ATTRS: [&str; 9] = [
    "fillStyle",
    "strokeStyle",
    "globalAlpha",
    "lineWidth",
    "globalCompositeOperation",
    "textAlign",
    "textBaseline",
    "lineCap",
    "lineJoin",
];

#[rustfmt::skip]
pub(super) const COMPOSITE_OPS: &[&str] = &[
    "source-over", "source-in", "source-out", "source-atop",
    "destination-over", "destination-in", "destination-out", "destination-atop",
    "lighter", "copy", "xor", "multiply", "screen", "overlay", "darken", "lighten",
    "color-dodge", "color-burn", "hard-light", "soft-light", "difference",
    "exclusion", "hue", "saturation", "color", "luminosity",
];

pub(super) const TEXT_ALIGN_VALS: &[&str] = &["start", "end", "left", "right", "center"];
pub(super) const TEXT_BASELINE_VALS: &[&str] = &[
    "top",
    "hanging",
    "middle",
    "alphabetic",
    "ideographic",
    "bottom",
];
pub(super) const LINE_CAP_VALS: &[&str] = &["butt", "round", "square"];
pub(super) const LINE_JOIN_VALS: &[&str] = &["round", "bevel", "miter"];

#[inline]
fn get_or_init_style_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let holder = c2d_slot_holder(scope, this);
    if let Some(existing) = priv_get_obj(scope, holder, PRIV_C2D_STYLE) {
        return existing;
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let s = v8::Object::with_prototype_and_properties(scope, null_v, &[], &[]);
    priv_set(scope, holder, PRIV_C2D_STYLE, s.into());
    s
}

webidl_cb!(fn cb_ctx_hot_style_get(scope, args, mut rv) -> Option<()> {
    let idx = args.data().uint32_value(scope).unwrap_or(u32::MAX);
    if idx >= HOT_STYLE_ATTRS.len() as u32 {
        illegal_invocation(scope);
        return None;
    }
    let this = args.this();
    // Zero-TLS fast path: cached `fillStyle`/`strokeStyle` V8 string in packed slots 3/4.
    if idx <= 1
        && this.internal_field_count() == super::canvas2d_raster::C2D_PACKED_FIELD_COUNT
        && let Some(raw) = this.get_internal_field(scope, (3 + idx) as usize)
        && let Ok(val) = Local::<v8::Value>::try_from(raw)
        && val.is_string()
    {
        rv.set(val);
        return None;
    }
    let id_opt = super::canvas2d_raster::c2d_id_fast(this)
        .or_else(|| super::canvas2d_raster::c2d_id_of(scope, this));
    if let Some(id) = id_opt {
        match idx {
            0 | 1 => {
                let is_fill = idx == 0;
                let res = super::canvas2d_raster::with_c2d_native(id, |ns| {
                    let is_obj = if is_fill { ns.fill_is_obj } else { ns.stroke_is_obj };
                    if is_obj {
                        None
                    } else {
                        Some(if is_fill {
                            ns.last_fill_str.clone()
                        } else {
                            ns.last_stroke_str.clone()
                        })
                    }
                });
                match res {
                    Some(Some(s)) => {
                        let raw = s.as_str();
                        let val: Option<Local<v8::Value>> = if raw == "#000000" {
                            Some(istr(scope, b"#000000").into())
                        } else {
                            v8::String::new(scope, raw).map(Into::into)
                        };
                        if let Some(vs) = val {
                            if this.internal_field_count()
                                == super::canvas2d_raster::C2D_PACKED_FIELD_COUNT
                            {
                                this.set_internal_field((3 + idx) as usize, vs.into());
                            }
                            rv.set(vs);
                        }
                    }
                    Some(None) => {
                        let key = if is_fill { b"fillStyle".as_slice() } else { b"strokeStyle".as_slice() };
                        let holder = c2d_slot_holder(scope, this);
                        if let Some(slot) = priv_get_obj(scope, holder, PRIV_C2D_STYLE) {
                            let k = istr(scope, key);
                            rv_opt(&mut rv, slot.get(scope, k.into()));
                        } else {
                            rv.set(istr(scope, b"#000000").into());
                        }
                    }
                    None => rv.set(istr(scope, b"#000000").into()),
                }
            }
            2 => {
                let ga = super::canvas2d_raster::with_c2d_native(id, |ns| ns.global_alpha)
                    .unwrap_or(1.0);
                rv.set_double(ga);
            }
            3 => {
                let lw = super::canvas2d_raster::with_c2d_native(id, |ns| ns.line_width)
                    .unwrap_or(1.0);
                rv.set_double(lw);
            }
            4 => {
                let op = super::canvas2d_raster::with_c2d_native(id, |ns| ns.global_composite_op)
                    .unwrap_or("source-over");
                rv.set(istr(scope, op.as_bytes()).into());
            }
            5 => {
                let al = super::canvas2d_raster::with_c2d_native(id, |ns| ns.text_align)
                    .unwrap_or("start");
                rv.set(istr(scope, al.as_bytes()).into());
            }
            6 => {
                let bl = super::canvas2d_raster::with_c2d_native(id, |ns| ns.text_baseline)
                    .unwrap_or("alphabetic");
                rv.set(istr(scope, bl.as_bytes()).into());
            }
            7 => {
                let lc = super::canvas2d_raster::with_c2d_native(id, |ns| ns.line_cap)
                    .unwrap_or("butt");
                rv.set(istr(scope, lc.as_bytes()).into());
            }
            8 => {
                let lj = super::canvas2d_raster::with_c2d_native(id, |ns| ns.line_join)
                    .unwrap_or("miter");
                rv.set(istr(scope, lj.as_bytes()).into());
            }
            _ => {}
        }
        return None;
    }
    if !check_ctx_receiver(scope, this) {
        return None;
    }
    let name = HOT_STYLE_ATTRS[idx as usize];
    let holder = c2d_slot_holder(scope, this);
    if let Some(slot) = priv_get_obj(scope, holder, PRIV_C2D_STYLE) {
        let k = istr(scope, name.as_bytes());
        if let Some(v) = slot.get(scope, k.into())
            && !v.is_undefined()
        {
            rv.set(v);
            return None;
        }
    }
    match idx {
        0 | 1 => rv.set(istr(scope, b"#000000").into()),
        2 | 3 => rv.set_double(1.0),
        4 => rv.set(istr(scope, b"source-over").into()),
        5 => rv.set(istr(scope, b"start").into()),
        6 => rv.set(istr(scope, b"alphabetic").into()),
        7 => rv.set(istr(scope, b"butt").into()),
        8 => rv.set(istr(scope, b"miter").into()),
        _ => {}
    }
});

#[inline]
pub(super) fn set_hot_style_val(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    idx: u32,
    v: Local<'_, v8::Value>,
) {
    let is_packed = this.internal_field_count() == super::canvas2d_raster::C2D_PACKED_FIELD_COUNT;
    // Zero-TLS fast path: repeating the exact same `fillStyle`/`strokeStyle` string
    // (e.g. Chart.js per-point scatter draw) returns without touching any `thread_local!`.
    if idx <= 1
        && is_packed
        && v.is_string()
        && let Some(raw) = this.get_internal_field(scope, (3 + idx) as usize)
        && let Ok(prev) = Local::<v8::Value>::try_from(raw)
        && prev.strict_equals(v)
    {
        return;
    }
    let id_opt = super::canvas2d_raster::c2d_id_fast(this)
        .or_else(|| super::canvas2d_raster::c2d_id_of(scope, this));
    if let Some(id) = id_opt {
        match idx {
            0 | 1 => {
                let is_fill = idx == 0;
                let slot_i = (3 + idx) as usize;
                if let Ok(s) = Local::<v8::String>::try_from(v) {
                    let mut buf = [0u8; 64];
                    if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut buf) {
                        super::canvas2d_raster::set_c2d_paint_str_by_id(id, is_fill, ascii);
                    } else {
                        let raw = s.to_rust_string_lossy(scope);
                        super::canvas2d_raster::set_c2d_paint_str_by_id(id, is_fill, &raw);
                    }
                    if is_packed {
                        this.set_internal_field(slot_i, v.into());
                    }
                } else if v.is_object() {
                    let slot = get_or_init_style_slot(scope, this);
                    let key = if is_fill {
                        b"fillStyle".as_slice()
                    } else {
                        b"strokeStyle".as_slice()
                    };
                    set_istr(scope, slot, key, v);
                    if is_packed {
                        this.set_internal_field(slot_i, v8::undefined(scope).into());
                    }
                    let _ = super::canvas2d_raster::with_c2d_native_mut(id, |ns| {
                        if is_fill {
                            ns.fill_is_obj = true;
                            ns.fill_rgba = None;
                        } else {
                            ns.stroke_is_obj = true;
                            ns.stroke_rgba = None;
                        }
                    });
                } else if let Some(s) = v.to_string(scope) {
                    let raw = s.to_rust_string_lossy(scope);
                    super::canvas2d_raster::set_c2d_paint_str_by_id(id, is_fill, &raw);
                    if is_packed {
                        this.set_internal_field(slot_i, s.into());
                    }
                }
            }
            2 => {
                if let Some(n) = v.number_value(scope)
                    && n.is_finite()
                    && (0.0..=1.0).contains(&n)
                {
                    let _ = super::canvas2d_raster::with_c2d_native_mut(id, |ns| {
                        ns.global_alpha = n;
                    });
                }
            }
            3 => {
                if let Some(n) = v.number_value(scope)
                    && n.is_finite()
                    && n > 0.0
                {
                    let _ = super::canvas2d_raster::with_c2d_native_mut(id, |ns| {
                        ns.line_width = n;
                    });
                }
            }
            4..=8 => {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                let allowed = match idx {
                    4 => COMPOSITE_OPS,
                    5 => TEXT_ALIGN_VALS,
                    6 => TEXT_BASELINE_VALS,
                    7 => LINE_CAP_VALS,
                    _ => LINE_JOIN_VALS,
                };
                let mut buf = [0u8; 32];
                let matched = if let Some(ascii) =
                    crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut buf)
                {
                    allowed.iter().copied().find(|&op| op == ascii)
                } else {
                    let raw = s.to_rust_string_lossy(scope);
                    allowed.iter().copied().find(|&op| op == raw)
                };
                if let Some(val) = matched {
                    let _ = super::canvas2d_raster::with_c2d_native_mut(id, |ns| match idx {
                        4 => {
                            ns.global_composite_op = val;
                            ns.global_composite_default = val == "source-over";
                        }
                        5 => ns.text_align = val,
                        6 => ns.text_baseline = val,
                        7 => ns.line_cap = val,
                        _ => ns.line_join = val,
                    });
                }
            }
            _ => {}
        }
        return;
    }
    if !check_ctx_receiver(scope, this) {
        return;
    }
    let slot = get_or_init_style_slot(scope, this);
    let name = HOT_STYLE_ATTRS[idx as usize];
    set_istr(scope, slot, name.as_bytes(), v);
}

webidl_cb!(pub(super) fn cb_ctx_hot_style_set(scope, args) -> Option<()> {
    let idx = args.data().uint32_value(scope).unwrap_or(u32::MAX);
    if idx >= HOT_STYLE_ATTRS.len() as u32 {
        illegal_invocation(scope);
        return None;
    }
    set_hot_style_val(scope, args.this(), idx, args.get(0));
});

webidl_cb!(fn cb_ctx_is_lost(scope, args, mut rv) {
    if !check_ctx_receiver(scope, args.this()) {
        return;
    }
    rv.set_bool(false);
});

webidl_cb!(fn cb_ctx_get_attrs(scope, args, mut rv) {
    if !check_ctx_receiver(scope, args.this()) {
        return;
    }
    let out = v8::Object::new(scope);
    let tm = v8::Object::new(scope);
    let mk = istr(scope, b"mode");
    let _ = tm.set(scope, mk.into(), istr(scope, b"standard").into());
    let pairs: [(&str, Local<v8::Value>); 6] = [
        ("alpha", v8::Boolean::new(scope, true).into()),
        ("colorSpace", istr(scope, b"srgb").into()),
        ("colorType", istr(scope, b"unorm8").into()),
        ("desynchronized", v8::Boolean::new(scope, false).into()),
        ("toneMapping", tm.into()),
        ("willReadFrequently", v8::Boolean::new(scope, false).into()),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = out.set(scope, ks.into(), v);
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_ctx_draw_focus(scope, args) {
    if !check_ctx_receiver(scope, args.this()) {
        return;
    }
    const PRE: &str = "Failed to execute 'drawFocusIfNeeded' on 'CanvasRenderingContext2D'";
    require_args(scope, args.length(), 1, PRE);
});

webidl_cb!(fn cb_ctx_reset(scope, args) -> Option<()> {
    let this = args.this();
    let st = get_or_init_ctx_state(scope, this)?;
    fill_state_defaults(scope, st);

    let global = scope.get_current_context().global(scope);
    let undef = v8::undefined(scope);
    let is_packed = this.internal_field_count() == super::canvas2d_raster::C2D_PACKED_FIELD_COUNT;
    if !is_packed {
        priv_set(scope, this, PRIV_C2D_FONT, undef.into());
    }
    if let Some(c2d_st) = super::canvas2d_raster::c2d_state(scope, global, this) {
        super::canvas2d_gpu::reset_gpu_canvas(scope, c2d_st);
        if let Some(ab) = super::canvas2d_raster::c2d_ab_of(scope, this, c2d_st) {
            let store = ab.get_backing_store();
            if !store.is_empty() {
                // SAFETY: `store` is a `&[Cell<u8>]` on the single-threaded V8 isolate;
                // `Cell<u8>` has identical layout to `u8`.
                unsafe {
                    std::ptr::write_bytes(store.as_ptr() as *mut u8, 0, store.len());
                }
            }
            super::canvas2d_raster::mark_c2d_dirty(scope, c2d_st);
        }
        if let Some(c2d_id) = super::canvas2d_raster::c2d_id_of(scope, this) {
            super::canvas2d_raster::reset_c2d_native(c2d_id);
        }
        let null_v: Local<v8::Value> = v8::null(scope).into();
        set_istr(scope, c2d_st, b"attrSnap", null_v);
        let empty_stack = v8::Array::new(scope, 0);
        set_istr(scope, c2d_st, b"stack", empty_stack.into());
        if this.internal_field_count() == super::canvas2d_raster::C2D_PACKED_FIELD_COUNT {
            this.set_internal_field(3, undef.into());
            this.set_internal_field(4, undef.into());
            this.set_internal_field(5, empty_stack.into());
        }
    }
    let props: [(&str, Local<v8::Value>); 10] = [
        ("fillStyle", istr(scope, b"#000000").into()),
        ("strokeStyle", istr(scope, b"#000000").into()),
        ("lineWidth", v8::Number::new(scope, 1.0).into()),
        ("globalAlpha", v8::Number::new(scope, 1.0).into()),
        (
            "globalCompositeOperation",
            istr(scope, b"source-over").into(),
        ),
        ("font", istr(scope, b"10px sans-serif").into()),
        ("textAlign", istr(scope, b"start").into()),
        ("textBaseline", istr(scope, b"alphabetic").into()),
        ("lineCap", istr(scope, b"butt").into()),
        ("lineJoin", istr(scope, b"miter").into()),
    ];
    for (k, v) in props {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = this.set(scope, ks.into(), v);
    }
});

webidl_cb!(fn cb_ctx_round_rect(scope, args) {
    let this = args.this();
    if !check_ctx_receiver(scope, this) {
        return;
    }
    const PRE: &str = "Failed to execute 'roundRect' on 'CanvasRenderingContext2D'";
    if !require_args(scope, args.length(), 4, PRE) {
        return;
    }
    let mut rect = [0.0; 4];
    for (i, slot) in rect.iter_mut().enumerate() {
        let Some(n) = args.get(i as i32).number_value(scope) else {
            return;
        };
        if !n.is_finite() {
            return;
        }
        *slot = n;
    }
    let r_arg = args.get(4);
    let mut raw_list: Vec<Local<v8::Value>> = Vec::new();
    if r_arg.is_undefined() {
        raw_list.push(v8::Number::new(scope, 0.0).into());
    } else if r_arg.is_array() {
        if let Some(arr) = as_arr(r_arg) {
            let len = arr.length();
            if len == 0 || len > 4 {
                throw_range_error(
                    scope,
                    &format!(
                        "{PRE}: {len} radii provided. Between one and four radii are necessary."
                    ),
                );
                return;
            }
            for i in 0..len {
                if let Some(el) = arr.get_index(scope, i) {
                    raw_list.push(el);
                }
            }
        }
    } else {
        raw_list.push(r_arg);
    }
    if raw_list.is_empty() || raw_list.len() > 4 {
        throw_range_error(
            scope,
            &format!(
                "{PRE}: {} radii provided. Between one and four radii are necessary.",
                raw_list.len()
            ),
        );
        return;
    }
    let mut rad = Vec::with_capacity(raw_list.len());
    for q in raw_list {
        let n = if q.is_object() && !q.is_null() && !q.is_function() {
            let Some(qo) = as_obj(q) else {
                return;
            };
            let xk = istr(scope, b"x");
            let Some(xv) = qo.get(scope, xk.into()) else {
                return;
            };
            let Some(n) = xv.number_value(scope) else {
                return;
            };
            n
        } else {
            let Some(n) = q.number_value(scope) else {
                return;
            };
            n
        };
        if !n.is_finite() {
            return;
        }
        rad.push(n);
    }
    if let Some(&neg) = rad.iter().find(|&&n| n < 0.0) {
        let n_str = v8::Number::new(scope, neg)
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| neg.to_string());
        throw_range_error(scope, &format!("{PRE}: Radius value {n_str} is negative."));
        return;
    }
    let (tl, tr, br, bl) = match rad.len() {
        1 => (rad[0], rad[0], rad[0], rad[0]),
        2 => (rad[0], rad[1], rad[0], rad[1]),
        3 => (rad[0], rad[1], rad[2], rad[1]),
        _ => (rad[0], rad[1], rad[2], rad[3]),
    };
    let [x, y, w, h] = rect;
    if let Some(c2d_id) = super::canvas2d_raster::c2d_id_fast(this) {
        use super::path2d::C2dPathCmd;
        let cmds = [
            C2dPathCmd::MoveTo(x + tl, y),
            C2dPathCmd::LineTo(x + w - tr, y),
            C2dPathCmd::ArcTo(x + w, y, x + w, y + tr, tr),
            C2dPathCmd::LineTo(x + w, y + h - br),
            C2dPathCmd::ArcTo(x + w, y + h, x + w - br, y + h, br),
            C2dPathCmd::LineTo(x + bl, y + h),
            C2dPathCmd::ArcTo(x, y + h, x, y + h - bl, bl),
            C2dPathCmd::LineTo(x, y + tl),
            C2dPathCmd::ArcTo(x, y, x + tl, y, tl),
            C2dPathCmd::ClosePath,
        ];
        if super::canvas2d_raster::with_c2d_native_mut(c2d_id, |ns| {
            if ns.p2d_deferred {
                super::canvas2d_gpu::materialize_deferred_p2d_native(ns);
            }
            for cmd in cmds {
                ns.exec_path_cmd(cmd);
            }
        })
        .is_some()
        {
            return;
        }
    }
    fn n<'s>(sc: &mut v8::PinScope<'s, '_>, v: f64) -> Local<'s, v8::Value> {
        v8::Number::new(sc, v).into()
    }
    let a = [n(scope, x + tl), n(scope, y)];
    let _ = call_method(scope, this, "moveTo", &a);
    let a = [n(scope, x + w - tr), n(scope, y)];
    let _ = call_method(scope, this, "lineTo", &a);
    let a = [
        n(scope, x + w),
        n(scope, y),
        n(scope, x + w),
        n(scope, y + tr),
        n(scope, tr),
    ];
    let _ = call_method(scope, this, "arcTo", &a);
    let a = [n(scope, x + w), n(scope, y + h - br)];
    let _ = call_method(scope, this, "lineTo", &a);
    let a = [
        n(scope, x + w),
        n(scope, y + h),
        n(scope, x + w - br),
        n(scope, y + h),
        n(scope, br),
    ];
    let _ = call_method(scope, this, "arcTo", &a);
    let a = [n(scope, x + bl), n(scope, y + h)];
    let _ = call_method(scope, this, "lineTo", &a);
    let a = [
        n(scope, x),
        n(scope, y + h),
        n(scope, x),
        n(scope, y + h - bl),
        n(scope, bl),
    ];
    let _ = call_method(scope, this, "arcTo", &a);
    let a = [n(scope, x), n(scope, y + tl)];
    let _ = call_method(scope, this, "lineTo", &a);
    let a = [
        n(scope, x),
        n(scope, y),
        n(scope, x + tl),
        n(scope, y),
        n(scope, tl),
    ];
    let _ = call_method(scope, this, "arcTo", &a);
    let _ = call_method(scope, this, "closePath", &[]);
});

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub fn install_canvas_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some((_, ctx_proto)) = get_proto(scope, global, "CanvasRenderingContext2D") else {
        return;
    };

    // CanvasGradient & gradient factories
    {
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        if let Some((ctor_obj, gp)) = build_iface(
            scope,
            global,
            "CanvasGradient",
            0,
            cb_canvas_illegal_ctor,
            Some(zero),
        ) {
            define_method_on(scope, gp, "addColorStop", 2, cb_gradient_add_stop, None);
            seal_iface(scope, ctor_obj, gp);

            priv_set(scope, global, PRIV_CANVAS_GP, gp.into());
            define_method_on(
                scope,
                ctx_proto,
                "createLinearGradient",
                4,
                cb_ctx_linear_grad,
                None,
            );
            define_method_on(
                scope,
                ctx_proto,
                "createRadialGradient",
                6,
                cb_ctx_radial_grad,
                None,
            );
            define_method_on(
                scope,
                ctx_proto,
                "createConicGradient",
                3,
                cb_ctx_conic_grad,
                None,
            );
        }
    }

    // CanvasPattern & createPattern
    {
        let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        if let Some((ctor_obj, pp)) = build_iface(
            scope,
            global,
            "CanvasPattern",
            0,
            cb_canvas_illegal_ctor,
            Some(one),
        ) {
            define_method_on(scope, pp, "setTransform", 0, cb_pattern_set_transform, None);
            seal_iface(scope, ctor_obj, pp);

            priv_set(scope, global, PRIV_CANVAS_PP, pp.into());
            define_method_on(
                scope,
                ctx_proto,
                "createPattern",
                2,
                cb_ctx_create_pattern,
                None,
            );
        }
    }

    // CanvasRenderingContext2D native-mirrored hot style accessors
    for (i, &name) in HOT_STYLE_ATTRS.iter().enumerate() {
        let idx_v: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
        let gname = format!("get {name}");
        let sname = format!("set {name}");
        let gf = make_native_fn(scope, cb_ctx_hot_style_get, &gname, 0, Some(idx_v));
        let sf = match super::canvas2d_fast_api::hot_style_set_fast_cfunc(i) {
            Some(cf) => make_native_fn_fast(
                scope,
                cb_ctx_hot_style_set,
                cf.as_slice(),
                &sname,
                1,
                Some(idx_v),
            ),
            None => make_native_fn(scope, cb_ctx_hot_style_set, &sname, 1, Some(idx_v)),
        };
        let fk: Local<Name> = v8::String::new(scope, name).unwrap().into();
        define_accessor(scope, &h, ctx_proto, fk, gf, sf, true, true);
    }

    // CanvasRenderingContext2D state accessors & methods
    for (i, &name) in STATE_ATTRS.iter().enumerate() {
        let idx_v: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
        let gname = format!("get {name}");
        let sname = format!("set {name}");
        let gf = make_native_fn(scope, cb_ctx_state_get, &gname, 0, Some(idx_v));
        let sf = make_native_fn(scope, cb_ctx_state_set, &sname, 1, Some(idx_v));
        let fk: Local<Name> = v8::String::new(scope, name).unwrap().into();
        define_accessor(scope, &h, ctx_proto, fk, gf, sf, true, true);
    }
    define_method_on(
        scope,
        ctx_proto,
        "getLineDash",
        0,
        cb_ctx_get_line_dash,
        None,
    );
    define_method_on(
        scope,
        ctx_proto,
        "setLineDash",
        1,
        cb_ctx_set_line_dash,
        None,
    );
    define_method_on(scope, ctx_proto, "isContextLost", 0, cb_ctx_is_lost, None);
    define_method_on(
        scope,
        ctx_proto,
        "getContextAttributes",
        0,
        cb_ctx_get_attrs,
        None,
    );
    define_method_on(
        scope,
        ctx_proto,
        "drawFocusIfNeeded",
        1,
        cb_ctx_draw_focus,
        None,
    );
    define_method_on(scope, ctx_proto, "reset", 0, cb_ctx_reset, None);
    define_method_on(scope, ctx_proto, "roundRect", 4, cb_ctx_round_rect, None);
}
