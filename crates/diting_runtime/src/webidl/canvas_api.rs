//! Native WebIDL Canvas2D object & state surfaces (Phase C3a).
//!
//! Replaces `platform/canvasobjects.impl.js` and `platform/canvasstate.impl.js`:
//! - `CanvasGradient`, `CanvasPattern` + `createLinearGradient`,
//!   `createRadialGradient`, `createConicGradient`, `createPattern`
//! - `CanvasRenderingContext2D` state attributes (19 accessors) and methods
//!   (`getLineDash`, `setLineDash`, `isContextLost`, `getContextAttributes`,
//!   `drawFocusIfNeeded`, `reset`, `roundRect`).

use super::convert::{
    boolean, dom_string, double, fail, illegal_invocation, sequence, throw_dom_exception,
};
use super::finalize::{get_proto, obj_helpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::value_families::{
    build_iface, call_method, define_method_on, is_instance_of_global, object_create, require_args,
    seal_iface,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

pub(crate) fn canvas_api_external_refs() -> [RawCb; 16] {
    [
        cb_canvas_illegal_ctor,
        cb_gradient_add_stop,
        cb_ctx_linear_grad,
        cb_ctx_radial_grad,
        cb_ctx_conic_grad,
        cb_ctx_create_pattern,
        cb_pattern_set_transform,
        cb_ctx_state_get,
        cb_ctx_state_set,
        cb_ctx_get_line_dash,
        cb_ctx_set_line_dash,
        cb_ctx_is_lost,
        cb_ctx_get_attrs,
        cb_ctx_draw_focus,
        cb_ctx_reset,
        cb_ctx_round_rect,
    ]
}

// ---------------------------------------------------------------------------
// CanvasGradient & CanvasPattern
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_canvas_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
}

fn check_ctx_receiver(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>) -> bool {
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
    illegal_invocation(scope);
    false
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
    let ck = v8::String::new(scope, "CSS").unwrap();
    if let Some(css) = global
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let prop_v: Local<v8::Value> = v8::String::new(scope, "color").unwrap().into();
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
    if let Some(paren) = x.find('(') {
        if x.ends_with(')') && x.len() > paren + 2 {
            let fn_name = x[..paren].to_ascii_lowercase();
            return matches!(
                fn_name.as_str(),
                "rgb"
                    | "rgba"
                    | "hsl"
                    | "hsla"
                    | "hwb"
                    | "lab"
                    | "lch"
                    | "oklab"
                    | "oklch"
                    | "color"
            );
        }
    }
    false
}

unsafe extern "C" fn cb_gradient_add_stop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(g) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'addColorStop' on 'CanvasGradient'";
    if !require_args(scope, args.length(), 2, PRE) {
        return;
    }
    let Some(o) = double(scope, args.get(0), PRE) else {
        return;
    };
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
        return;
    }
    let Some(c) = dom_string(scope, args.get(1), PRE) else {
        return;
    };
    if !is_valid_color(scope, &c) {
        throw_dom_exception(
            scope,
            &format!("{PRE}: The value provided ('{c}') could not be parsed as a color."),
            "SyntaxError",
        );
        return;
    }
    let sk = v8::String::new(scope, "stops").unwrap();
    if let Some(stops) = g
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let idx = stops.length();
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, v8::Number::new(scope, o).into());
        pair.set_index(scope, 1, v8::String::new(scope, &c).unwrap().into());
        stops.set_index(scope, idx, pair.into());
    }
}

fn make_gradient<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data_slot: Local<'_, v8::Value>,
    kind: &str,
    nums: &[f64],
) -> Option<Local<'s, v8::Value>> {
    let data = Local::<v8::Array>::try_from(read_patch_slot(scope, data_slot)?).ok()?;
    let proto = Local::<v8::Object>::try_from(data.get_index(scope, 0)?).ok()?;
    let wm = Local::<v8::Object>::try_from(data.get_index(scope, 1)?).ok()?;
    let g = object_create(scope, proto)?;
    let st = v8::Object::new(scope);
    let kk = v8::String::new(scope, "kind").unwrap();
    let vk = v8::String::new(scope, "vals").unwrap();
    let sk = v8::String::new(scope, "stops").unwrap();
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
    wm_set(scope, wm, g.into(), st.into());
    Some(g.into())
}

unsafe extern "C" fn cb_ctx_linear_grad(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    if !check_ctx_receiver(scope, args.this()) {
        return;
    }
    const PRE: &str = "Failed to execute 'createLinearGradient' on 'CanvasRenderingContext2D'";
    if !require_args(scope, args.length(), 4, PRE) {
        return;
    }
    let mut nums = [0.0; 4];
    for (i, slot) in nums.iter_mut().enumerate() {
        let Some(n) = double(scope, args.get(i as i32), PRE) else {
            return;
        };
        *slot = n;
    }
    if let Some(g) = make_gradient(scope, args.data(), "linear", &nums) {
        rv.set(g);
    }
}

unsafe extern "C" fn cb_ctx_radial_grad(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    if !check_ctx_receiver(scope, args.this()) {
        return;
    }
    const PRE: &str = "Failed to execute 'createRadialGradient' on 'CanvasRenderingContext2D'";
    if !require_args(scope, args.length(), 6, PRE) {
        return;
    }
    let mut nums = [0.0; 6];
    for (i, slot) in nums.iter_mut().enumerate() {
        let Some(n) = double(scope, args.get(i as i32), PRE) else {
            return;
        };
        *slot = n;
    }
    if nums[2] < 0.0 {
        throw_dom_exception(
            scope,
            &format!("{PRE}: The r0 provided is less than 0."),
            "IndexSizeError",
        );
        return;
    }
    if nums[5] < 0.0 {
        throw_dom_exception(
            scope,
            &format!("{PRE}: The r1 provided is less than 0."),
            "IndexSizeError",
        );
        return;
    }
    if let Some(g) = make_gradient(scope, args.data(), "radial", &nums) {
        rv.set(g);
    }
}

unsafe extern "C" fn cb_ctx_conic_grad(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    if !check_ctx_receiver(scope, args.this()) {
        return;
    }
    const PRE: &str = "Failed to execute 'createConicGradient' on 'CanvasRenderingContext2D'";
    if !require_args(scope, args.length(), 3, PRE) {
        return;
    }
    let mut nums = [0.0; 3];
    for (i, slot) in nums.iter_mut().enumerate() {
        let Some(n) = double(scope, args.get(i as i32), PRE) else {
            return;
        };
        *slot = n;
    }
    if let Some(g) = make_gradient(scope, args.data(), "conic", &nums) {
        rv.set(g);
    }
}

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

unsafe extern "C" fn cb_ctx_create_pattern(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    if !check_ctx_receiver(scope, args.this()) {
        return;
    }
    const PRE: &str = "Failed to execute 'createPattern' on 'CanvasRenderingContext2D'";
    if !require_args(scope, args.length(), 2, PRE) {
        return;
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
        return;
    }
    let rep_arg = args.get(1);
    let rep_str = if rep_arg.is_null_or_undefined() {
        "repeat".to_string()
    } else {
        let Some(r) = dom_string(scope, rep_arg, PRE) else {
            return;
        };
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
            return;
        }
    };

    if let Ok(img_obj) = Local::<v8::Object>::try_from(img) {
        if is_instance_of_global(scope, global, img, "HTMLCanvasElement") {
            let wk = v8::String::new(scope, "width").unwrap();
            let hk = v8::String::new(scope, "height").unwrap();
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
                return;
            }
        }
        if is_instance_of_global(scope, global, img, "HTMLImageElement") {
            let ck = v8::String::new(scope, "complete").unwrap();
            if let Some(cv) = img_obj.get(scope, ck.into()) {
                if cv.is_boolean() && !cv.boolean_value(scope) {
                    rv.set(v8::null(scope).into());
                    return;
                }
            }
        }
    }

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (Some(proto), Some(wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(p) = object_create(scope, proto) else {
        return;
    };
    let st = v8::Object::new(scope);
    let ik = v8::String::new(scope, "image").unwrap();
    let rk = v8::String::new(scope, "repetition").unwrap();
    let tk = v8::String::new(scope, "transform").unwrap();
    let _ = st.set(scope, ik.into(), img);
    let _ = st.set(
        scope,
        rk.into(),
        v8::String::new(scope, &rep_str).unwrap().into(),
    );
    let _ = st.set(scope, tk.into(), v8::null(scope).into());
    wm_set(scope, wm, p.into(), st.into());
    rv.set(p.into());
}

unsafe extern "C" fn cb_pattern_set_transform(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
    let tk = v8::String::new(scope, "transform").unwrap();
    let val: Local<v8::Value> = if m.is_undefined() {
        v8::null(scope).into()
    } else {
        m
    };
    let _ = st.set(scope, tk.into(), val);
}

// ---------------------------------------------------------------------------
// CanvasRenderingContext2D state attributes & methods
// ---------------------------------------------------------------------------

pub(super) const STATE_ATTRS: &[&str] = &[
    "lang",
    "direction",
    "fontKerning",
    "fontStretch",
    "fontVariantCaps",
    "letterSpacing",
    "textRendering",
    "wordSpacing",
    "filter",
    "imageSmoothingQuality",
    "shadowColor",
    "lineCap",
    "lineJoin",
    "imageSmoothingEnabled",
    "shadowOffsetX",
    "shadowOffsetY",
    "shadowBlur",
    "miterLimit",
    "lineDashOffset",
];

pub(super) fn fill_state_defaults(scope: &mut v8::PinScope<'_, '_>, s: Local<v8::Object>) {
    let str_fields: [(&str, &str); 13] = [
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
        ("lineCap", "butt"),
        ("lineJoin", "miter"),
    ];
    for (k, v) in str_fields {
        let ks = v8::String::new(scope, k).unwrap();
        let vs = v8::String::new(scope, v).unwrap();
        let _ = s.set(scope, ks.into(), vs.into());
    }
    let k_ise = v8::String::new(scope, "imageSmoothingEnabled").unwrap();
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
    let k_ld = v8::String::new(scope, "lineDash").unwrap();
    let _ = s.set(scope, k_ld.into(), v8::Array::new(scope, 0).into());
}

fn get_or_init_ctx_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !check_ctx_receiver(scope, this) {
        return None;
    }
    if let Some(existing) =
        wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(existing);
    }
    let s = v8::Object::new(scope);
    fill_state_defaults(scope, s);
    wm_set(scope, wm, this.into(), s.into());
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

unsafe extern "C" fn cb_ctx_state_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(&name) = STATE_ATTRS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = get_or_init_ctx_state(scope, wm, args.this()) else {
        return;
    };
    let k = v8::String::new(scope, name).unwrap();
    if let Some(v) = st.get(scope, k.into()) {
        rv.set(v);
    }
}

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
        "lineCap" => &["butt", "round", "square"],
        "lineJoin" => &["round", "bevel", "miter"],
        "textRendering" => &[
            "auto",
            "optimizeSpeed",
            "optimizeLegibility",
            "geometricPrecision",
        ],
        _ => return None,
    })
}

unsafe extern "C" fn cb_ctx_state_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(&name) = STATE_ATTRS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = get_or_init_ctx_state(scope, wm, args.this()) else {
        return;
    };
    let v = args.get(0);
    let k = v8::String::new(scope, name).unwrap();
    if let Some(allowed) = enum_allowed(name) {
        let Some(s) = v.to_string(scope) else { return };
        let rs = s.to_rust_string_lossy(scope);
        if allowed.contains(&rs.as_str()) {
            let _ = st.set(scope, k.into(), s.into());
        }
        return;
    }
    match name {
        "lang" => {
            if let Some(s) = v.to_string(scope) {
                let _ = st.set(scope, k.into(), s.into());
            }
        }
        "letterSpacing" | "wordSpacing" => {
            let Some(s) = v.to_string(scope) else { return };
            let rs = s.to_rust_string_lossy(scope);
            if is_css_length(&rs) {
                let _ = st.set(scope, k.into(), s.into());
            }
        }
        "filter" => {
            let Some(s) = v.to_string(scope) else { return };
            let trimmed = s.to_rust_string_lossy(scope).trim().to_string();
            if is_valid_filter(&trimmed) {
                let _ = st.set(
                    scope,
                    k.into(),
                    v8::String::new(scope, &trimmed).unwrap().into(),
                );
            }
        }
        "shadowColor" => {
            let Some(s) = v.to_string(scope) else { return };
            let trimmed = s.to_rust_string_lossy(scope).trim().to_string();
            if !trimmed.is_empty() {
                let _ = st.set(
                    scope,
                    k.into(),
                    v8::String::new(scope, &trimmed).unwrap().into(),
                );
            }
        }
        "imageSmoothingEnabled" => {
            let b = boolean(scope, v);
            let _ = st.set(scope, k.into(), v8::Boolean::new(scope, b).into());
        }
        "shadowOffsetX" | "shadowOffsetY" | "lineDashOffset" => {
            if let Some(n) = v.number_value(scope) {
                if n.is_finite() {
                    let _ = st.set(scope, k.into(), v8::Number::new(scope, n).into());
                }
            }
        }
        "shadowBlur" => {
            if let Some(n) = v.number_value(scope) {
                if n.is_finite() && n >= 0.0 {
                    let _ = st.set(scope, k.into(), v8::Number::new(scope, n).into());
                }
            }
        }
        "miterLimit" => {
            if let Some(n) = v.number_value(scope) {
                if n.is_finite() && n > 0.0 {
                    let _ = st.set(scope, k.into(), v8::Number::new(scope, n).into());
                }
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_ctx_get_line_dash(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = get_or_init_ctx_state(scope, wm, args.this()) else {
        return;
    };
    let lk = v8::String::new(scope, "lineDash").unwrap();
    let out = v8::Array::new(scope, 0);
    if let Some(arr) = st
        .get(scope, lk.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..arr.length() {
            if let Some(v) = arr.get_index(scope, i) {
                out.set_index(scope, i, v);
            }
        }
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_ctx_set_line_dash(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = get_or_init_ctx_state(scope, wm, args.this()) else {
        return;
    };
    const PRE: &str = "Failed to execute 'setLineDash' on 'CanvasRenderingContext2D'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(items) = sequence(scope, args.get(0), PRE) else {
        return;
    };
    let mut nums = Vec::with_capacity(items.len());
    for item in items {
        let Some(n) = item.number_value(scope) else {
            return;
        };
        if !n.is_finite() || n < 0.0 {
            return;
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
    let lk = v8::String::new(scope, "lineDash").unwrap();
    let _ = st.set(scope, lk.into(), out.into());
}

unsafe extern "C" fn cb_ctx_is_lost(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    if !check_ctx_receiver(scope, args.this()) {
        return;
    }
    rv.set(v8::Boolean::new(scope, false).into());
}

unsafe extern "C" fn cb_ctx_get_attrs(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    if !check_ctx_receiver(scope, args.this()) {
        return;
    }
    let out = v8::Object::new(scope);
    let tm = v8::Object::new(scope);
    let mk = v8::String::new(scope, "mode").unwrap();
    let _ = tm.set(
        scope,
        mk.into(),
        v8::String::new(scope, "standard").unwrap().into(),
    );
    let pairs: [(&str, Local<v8::Value>); 6] = [
        ("alpha", v8::Boolean::new(scope, true).into()),
        ("colorSpace", v8::String::new(scope, "srgb").unwrap().into()),
        (
            "colorType",
            v8::String::new(scope, "unorm8").unwrap().into(),
        ),
        ("desynchronized", v8::Boolean::new(scope, false).into()),
        ("toneMapping", tm.into()),
        ("willReadFrequently", v8::Boolean::new(scope, false).into()),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = out.set(scope, ks.into(), v);
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_ctx_draw_focus(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    if !check_ctx_receiver(scope, args.this()) {
        return;
    }
    const PRE: &str = "Failed to execute 'drawFocusIfNeeded' on 'CanvasRenderingContext2D'";
    require_args(scope, args.length(), 1, PRE);
}

unsafe extern "C" fn cb_ctx_reset(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(st) = get_or_init_ctx_state(scope, wm, this) else {
        return;
    };
    fill_state_defaults(scope, st);

    let global = scope.get_current_context().global(scope);
    if let Some(font_wm) = super::blob_form_d1e::get_prop(scope, global, "_dFontSlots")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, font_wm, "delete", &[this.into()]);
    }
    if let Some(c2d_st) = super::canvas2d_raster_d1o::c2d_state(scope, global, this) {
        if let Some(ab) = super::blob_form_d1e::get_prop(scope, c2d_st, "ab")
            .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
        {
            let store = ab.get_backing_store();
            for byte in store.iter() {
                byte.set(0);
            }
        }
        super::canvas2d_raster_d1o::write_mat(scope, c2d_st, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        let null_v: Local<v8::Value> = v8::null(scope).into();
        super::blob_form_d1e::set_prop(scope, c2d_st, "p2d", null_v);
        super::blob_form_d1e::set_prop(scope, c2d_st, "clip", null_v);
        let empty_stack = v8::Array::new(scope, 0);
        super::blob_form_d1e::set_prop(scope, c2d_st, "stack", empty_stack.into());
    }
    let props: [(&str, Local<v8::Value>); 8] = [
        (
            "fillStyle",
            v8::String::new(scope, "#000000").unwrap().into(),
        ),
        (
            "strokeStyle",
            v8::String::new(scope, "#000000").unwrap().into(),
        ),
        ("lineWidth", v8::Number::new(scope, 1.0).into()),
        ("globalAlpha", v8::Number::new(scope, 1.0).into()),
        (
            "globalCompositeOperation",
            v8::String::new(scope, "source-over").unwrap().into(),
        ),
        (
            "font",
            v8::String::new(scope, "10px sans-serif").unwrap().into(),
        ),
        ("textAlign", v8::String::new(scope, "start").unwrap().into()),
        (
            "textBaseline",
            v8::String::new(scope, "alphabetic").unwrap().into(),
        ),
    ];
    for (k, v) in props {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = this.set(scope, ks.into(), v);
    }
}

fn throw_range_error(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = v8::String::new(scope, msg).unwrap();
    let e = v8::Exception::range_error(scope, m);
    scope.throw_exception(e);
}

unsafe extern "C" fn cb_ctx_round_rect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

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
        if let Ok(arr) = Local::<v8::Array>::try_from(r_arg) {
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
            let Ok(qo) = Local::<v8::Object>::try_from(q) else {
                return;
            };
            let xk = v8::String::new(scope, "x").unwrap();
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
}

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
    if let Some(grads) = new_weak_map(scope, global) {
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        if let Some((ctor_obj, gp)) = build_iface(
            scope,
            global,
            "CanvasGradient",
            0,
            cb_canvas_illegal_ctor,
            Some(zero),
        ) {
            let gslot = alloc_patch_slot(scope, global, grads.into());
            define_method_on(
                scope,
                gp,
                "addColorStop",
                2,
                cb_gradient_add_stop,
                Some(gslot),
            );
            seal_iface(scope, ctor_obj, gp);

            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, gp.into());
            pair.set_index(scope, 1, grads.into());
            let pslot = alloc_patch_slot(scope, global, pair.into());
            define_method_on(
                scope,
                ctx_proto,
                "createLinearGradient",
                4,
                cb_ctx_linear_grad,
                Some(pslot),
            );
            define_method_on(
                scope,
                ctx_proto,
                "createRadialGradient",
                6,
                cb_ctx_radial_grad,
                Some(pslot),
            );
            define_method_on(
                scope,
                ctx_proto,
                "createConicGradient",
                3,
                cb_ctx_conic_grad,
                Some(pslot),
            );
        }
    }

    // CanvasPattern & createPattern
    if let Some(pats) = new_weak_map(scope, global) {
        let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        if let Some((ctor_obj, pp)) = build_iface(
            scope,
            global,
            "CanvasPattern",
            0,
            cb_canvas_illegal_ctor,
            Some(one),
        ) {
            let pslot = alloc_patch_slot(scope, global, pats.into());
            define_method_on(
                scope,
                pp,
                "setTransform",
                0,
                cb_pattern_set_transform,
                Some(pslot),
            );
            seal_iface(scope, ctor_obj, pp);

            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, pp.into());
            pair.set_index(scope, 1, pats.into());
            let mk_slot = alloc_patch_slot(scope, global, pair.into());
            define_method_on(
                scope,
                ctx_proto,
                "createPattern",
                2,
                cb_ctx_create_pattern,
                Some(mk_slot),
            );
        }
    }

    // CanvasRenderingContext2D state accessors & methods
    if let Some(state_wm) = new_weak_map(scope, global) {
        super::dom_shims_d1c::install_hidden_val(
            scope,
            global,
            "__diting_c2d_attr_wm",
            state_wm.into(),
        );
        for (i, &name) in STATE_ATTRS.iter().enumerate() {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, state_wm.into());
            pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
            let slot = alloc_patch_slot(scope, global, pair.into());
            let gname = format!("get {name}");
            let sname = format!("set {name}");
            let gf = make_native_fn(scope, cb_ctx_state_get, &gname, 0, Some(slot));
            let sf = make_native_fn(scope, cb_ctx_state_set, &sname, 1, Some(slot));
            let fk: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, &h, ctx_proto, fk, gf, sf, true, true);
        }
        let wm_slot = alloc_patch_slot(scope, global, state_wm.into());
        define_method_on(
            scope,
            ctx_proto,
            "getLineDash",
            0,
            cb_ctx_get_line_dash,
            Some(wm_slot),
        );
        define_method_on(
            scope,
            ctx_proto,
            "setLineDash",
            1,
            cb_ctx_set_line_dash,
            Some(wm_slot),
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
        define_method_on(scope, ctx_proto, "reset", 0, cb_ctx_reset, Some(wm_slot));
        define_method_on(scope, ctx_proto, "roundRect", 4, cb_ctx_round_rect, None);
    }
}
