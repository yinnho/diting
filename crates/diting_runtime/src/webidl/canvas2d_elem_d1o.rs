//! Phase D1o: Native `CanvasRenderingContext2D` interface installation, `font`
//! prototype accessor, `__diting_canvasGetContext`, `__diting_canvasToDataURL`,
//! `__diting_canvasToBlob`, and `__diting_flush_canvas_bitmaps`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::canvas2d_draw_d1o::{c2d_state, init_c2d_state, install_c2d_draw_methods, js_round};
use super::canvas2d_text_d1o::{
    cb_c2d_fill_text, cb_c2d_measure_text, cb_c2d_stroke_text, install_text_metrics,
};
use super::finalize_window::{make_native_fn, new_weak_map, wm_get, wm_set, RawCb};
use super::value_families::{build_iface, seal_iface};
use super::webrtc_media_d1n::lift_slot;

pub(crate) fn canvas2d_elem_external_refs() -> [RawCb; 9] {
    [
        cb_c2d_ctor,
        cb_c2d_canvas_get,
        cb_c2d_font_acc,
        cb_c2d_parse_color,
        cb_gl_proxy_get,
        cb_canvas_get_context,
        cb_canvas_to_data_url_raw,
        cb_canvas_to_blob_raw,
        cb_flush_canvas_bitmaps,
    ]
}

fn throw_type_err(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let s = v8_str(scope, msg);
    let e = v8::Exception::type_error(scope, s);
    scope.throw_exception(e);
}

const NAMED_COLORS: &[(&str, [u8; 4])] = &[
    ("aliceblue", [240, 248, 255, 255]),
    ("antiquewhite", [250, 235, 215, 255]),
    ("aqua", [0, 255, 255, 255]),
    ("aquamarine", [127, 255, 212, 255]),
    ("azure", [240, 255, 255, 255]),
    ("beige", [245, 245, 220, 255]),
    ("bisque", [255, 228, 196, 255]),
    ("black", [0, 0, 0, 255]),
    ("blanchedalmond", [255, 235, 205, 255]),
    ("blue", [0, 0, 255, 255]),
    ("blueviolet", [138, 43, 226, 255]),
    ("brown", [165, 42, 42, 255]),
    ("burlywood", [222, 184, 135, 255]),
    ("cadetblue", [95, 158, 160, 255]),
    ("chartreuse", [127, 255, 0, 255]),
    ("chocolate", [210, 105, 30, 255]),
    ("coral", [255, 127, 80, 255]),
    ("cornflowerblue", [100, 149, 237, 255]),
    ("cornsilk", [255, 248, 220, 255]),
    ("crimson", [220, 20, 60, 255]),
    ("cyan", [0, 255, 255, 255]),
    ("darkblue", [0, 0, 139, 255]),
    ("darkcyan", [0, 139, 139, 255]),
    ("darkgoldenrod", [184, 134, 11, 255]),
    ("darkgray", [169, 169, 169, 255]),
    ("darkgreen", [0, 100, 0, 255]),
    ("darkgrey", [169, 169, 169, 255]),
    ("darkkhaki", [189, 183, 107, 255]),
    ("darkmagenta", [139, 0, 139, 255]),
    ("darkolivegreen", [85, 107, 47, 255]),
    ("darkorange", [255, 140, 0, 255]),
    ("darkorchid", [153, 50, 204, 255]),
    ("darkred", [139, 0, 0, 255]),
    ("darksalmon", [233, 150, 122, 255]),
    ("darkseagreen", [143, 188, 143, 255]),
    ("darkslateblue", [72, 61, 139, 255]),
    ("darkslategray", [47, 79, 79, 255]),
    ("darkslategrey", [47, 79, 79, 255]),
    ("darkturquoise", [0, 206, 209, 255]),
    ("darkviolet", [148, 0, 211, 255]),
    ("deeppink", [255, 20, 147, 255]),
    ("deepskyblue", [0, 191, 255, 255]),
    ("dimgray", [105, 105, 105, 255]),
    ("dimgrey", [105, 105, 105, 255]),
    ("dodgerblue", [30, 144, 255, 255]),
    ("firebrick", [178, 34, 34, 255]),
    ("floralwhite", [255, 250, 240, 255]),
    ("forestgreen", [34, 139, 34, 255]),
    ("fuchsia", [255, 0, 255, 255]),
    ("gainsboro", [220, 220, 220, 255]),
    ("ghostwhite", [248, 248, 255, 255]),
    ("gold", [255, 215, 0, 255]),
    ("goldenrod", [218, 165, 32, 255]),
    ("gray", [128, 128, 128, 255]),
    ("green", [0, 128, 0, 255]),
    ("greenyellow", [173, 255, 47, 255]),
    ("grey", [128, 128, 128, 255]),
    ("honeydew", [240, 255, 240, 255]),
    ("hotpink", [255, 105, 180, 255]),
    ("indianred", [205, 92, 92, 255]),
    ("indigo", [75, 0, 130, 255]),
    ("ivory", [255, 255, 240, 255]),
    ("khaki", [240, 230, 140, 255]),
    ("lavender", [230, 230, 250, 255]),
    ("lavenderblush", [255, 240, 245, 255]),
    ("lawngreen", [124, 252, 0, 255]),
    ("lemonchiffon", [255, 250, 205, 255]),
    ("lightblue", [173, 216, 230, 255]),
    ("lightcoral", [240, 128, 128, 255]),
    ("lightcyan", [224, 255, 255, 255]),
    ("lightgoldenrodyellow", [250, 250, 210, 255]),
    ("lightgray", [211, 211, 211, 255]),
    ("lightgreen", [144, 238, 144, 255]),
    ("lightgrey", [211, 211, 211, 255]),
    ("lightpink", [255, 182, 193, 255]),
    ("lightsalmon", [255, 160, 122, 255]),
    ("lightseagreen", [32, 178, 170, 255]),
    ("lightskyblue", [135, 206, 250, 255]),
    ("lightslategray", [119, 136, 153, 255]),
    ("lightslategrey", [119, 136, 153, 255]),
    ("lightsteelblue", [176, 196, 222, 255]),
    ("lightyellow", [255, 255, 224, 255]),
    ("lime", [0, 255, 0, 255]),
    ("limegreen", [50, 205, 50, 255]),
    ("linen", [250, 240, 230, 255]),
    ("magenta", [255, 0, 255, 255]),
    ("maroon", [128, 0, 0, 255]),
    ("mediumaquamarine", [102, 205, 170, 255]),
    ("mediumblue", [0, 0, 205, 255]),
    ("mediumorchid", [186, 85, 211, 255]),
    ("mediumpurple", [147, 112, 219, 255]),
    ("mediumseagreen", [60, 179, 113, 255]),
    ("mediumslateblue", [123, 104, 238, 255]),
    ("mediumspringgreen", [0, 250, 154, 255]),
    ("mediumturquoise", [72, 209, 204, 255]),
    ("mediumvioletred", [199, 21, 133, 255]),
    ("midnightblue", [25, 25, 112, 255]),
    ("mintcream", [245, 255, 250, 255]),
    ("mistyrose", [255, 228, 225, 255]),
    ("moccasin", [255, 228, 181, 255]),
    ("navajowhite", [255, 222, 173, 255]),
    ("navy", [0, 0, 128, 255]),
    ("oldlace", [253, 245, 230, 255]),
    ("olive", [128, 128, 0, 255]),
    ("olivedrab", [107, 142, 35, 255]),
    ("orange", [255, 165, 0, 255]),
    ("orangered", [255, 69, 0, 255]),
    ("orchid", [218, 112, 214, 255]),
    ("palegoldenrod", [238, 232, 170, 255]),
    ("palegreen", [152, 251, 152, 255]),
    ("paleturquoise", [175, 238, 238, 255]),
    ("palevioletred", [219, 112, 147, 255]),
    ("papayawhip", [255, 239, 213, 255]),
    ("peachpuff", [255, 218, 185, 255]),
    ("peru", [205, 133, 63, 255]),
    ("pink", [255, 192, 203, 255]),
    ("plum", [221, 160, 221, 255]),
    ("powderblue", [176, 224, 230, 255]),
    ("purple", [128, 0, 128, 255]),
    ("rebeccapurple", [102, 51, 153, 255]),
    ("red", [255, 0, 0, 255]),
    ("rosybrown", [188, 143, 143, 255]),
    ("royalblue", [65, 105, 225, 255]),
    ("saddlebrown", [139, 69, 19, 255]),
    ("salmon", [250, 128, 114, 255]),
    ("sandybrown", [244, 164, 96, 255]),
    ("seagreen", [46, 139, 87, 255]),
    ("seashell", [255, 245, 238, 255]),
    ("sienna", [160, 82, 45, 255]),
    ("silver", [192, 192, 192, 255]),
    ("skyblue", [135, 206, 235, 255]),
    ("slateblue", [106, 90, 205, 255]),
    ("slategray", [112, 128, 144, 255]),
    ("slategrey", [112, 128, 144, 255]),
    ("snow", [255, 250, 250, 255]),
    ("springgreen", [0, 255, 127, 255]),
    ("steelblue", [70, 130, 180, 255]),
    ("tan", [210, 180, 140, 255]),
    ("teal", [0, 128, 128, 255]),
    ("thistle", [216, 191, 216, 255]),
    ("tomato", [255, 99, 71, 255]),
    ("transparent", [0, 0, 0, 0]),
    ("turquoise", [64, 224, 208, 255]),
    ("violet", [238, 130, 238, 255]),
    ("wheat", [245, 222, 179, 255]),
    ("white", [255, 255, 255, 255]),
    ("whitesmoke", [245, 245, 245, 255]),
    ("yellow", [255, 255, 0, 255]),
    ("yellowgreen", [154, 205, 50, 255]),
];

fn js_parse_float(raw: &str) -> f64 {
    let s = raw.trim_start();
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut has_d = false;
    while i < b.len() && b[i].is_ascii_digit() {
        has_d = true;
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            has_d = true;
            i += 1;
        }
    }
    if !has_d {
        return f64::NAN;
    }
    let mant_end = i;
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > exp_start {
            i = j;
        } else {
            i = mant_end;
        }
    }
    s[..i].parse::<f64>().unwrap_or(f64::NAN)
}

fn parse_named_color(css: &str) -> [u8; 4] {
    NAMED_COLORS
        .binary_search_by_key(&css, |&(k, _)| k)
        .ok()
        .map(|i| NAMED_COLORS[i].1)
        .unwrap_or([0, 0, 0, 255])
}

pub(super) fn parse_css_color(raw: &str) -> [u8; 4] {
    let css = raw.trim().to_ascii_lowercase();
    if css.is_empty() || css == "none" {
        return [0, 0, 0, 0];
    }
    if let Some(hex) = css.strip_prefix('#') {
        if hex.len() == 3 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let h = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).unwrap_or(0) * 17;
            return [h(0), h(1), h(2), 255];
        }
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let h = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0);
            return [h(0), h(2), h(4), 255];
        }
        if hex.len() == 8 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let h = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0);
            return [h(0), h(2), h(4), h(6)];
        }
    }
    if let Some(paren) = css.find('(') {
        if css.ends_with(')') && !css[paren + 1..css.len() - 1].contains(')') {
            let fn_name = &css[..paren];
            if matches!(fn_name, "rgb" | "rgba" | "hsl" | "hsla") {
                let body = &css[paren + 1..css.len() - 1];
                let parts: Vec<&str> = body.split('/').collect();
                let mut alpha = 1.0;
                if parts.len() == 2 {
                    let a = parts[1].trim();
                    alpha = if a == "none" {
                        0.0
                    } else if a.ends_with('%') {
                        js_parse_float(a) / 100.0
                    } else {
                        js_parse_float(a)
                    };
                }
                let chans: Vec<&str> = if parts[0].contains(',') {
                    parts[0]
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect()
                } else {
                    parts[0].split_whitespace().collect()
                };
                if chans.len() >= 3 && alpha.is_finite() {
                    let num = |tok: &str, scale255: bool| -> f64 {
                        if tok == "none" {
                            return 0.0;
                        }
                        let pct = tok.ends_with('%');
                        let mut v = js_parse_float(tok);
                        if !v.is_finite() {
                            return f64::NAN;
                        }
                        if pct {
                            v = if scale255 {
                                v * 255.0 / 100.0
                            } else {
                                v / 100.0
                            };
                        }
                        v
                    };
                    let (mut r, mut g, mut b) = (
                        num(chans[0], true),
                        num(chans[1], true),
                        num(chans[2], true),
                    );
                    if fn_name.starts_with('h') {
                        let mut h = if chans[0] == "none" {
                            0.0
                        } else {
                            js_parse_float(chans[0])
                        };
                        let s = num(chans[1], false);
                        let l = num(chans[2], false);
                        if !h.is_finite() || !s.is_finite() || !l.is_finite() {
                            return parse_named_color(&css);
                        }
                        h = ((h % 360.0) + 360.0) % 360.0;
                        let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
                        let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
                        let m = l - c / 2.0;
                        let [s0, s1, s2] = if h < 60.0 {
                            [c, x, 0.0]
                        } else if h < 120.0 {
                            [x, c, 0.0]
                        } else if h < 180.0 {
                            [0.0, c, x]
                        } else if h < 240.0 {
                            [0.0, x, c]
                        } else if h < 300.0 {
                            [x, 0.0, c]
                        } else {
                            [c, 0.0, x]
                        };
                        r = (s0 + m) * 255.0;
                        g = (s1 + m) * 255.0;
                        b = (s2 + m) * 255.0;
                    }
                    if r.is_finite() && g.is_finite() && b.is_finite() {
                        let a8 = if chans.len() >= 4 && parts.len() == 1 {
                            num(chans[3], false) * 255.0
                        } else {
                            js_round(alpha * 255.0)
                        };
                        let clamp8 = |v: f64| -> u8 { js_round(v).clamp(0.0, 255.0) as u8 };
                        return [clamp8(r), clamp8(g), clamp8(b), clamp8(a8)];
                    }
                }
            }
        }
    }
    parse_named_color(&css)
}

fn b64_encode(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n =
            (u32::from(bytes[i]) << 16) | (u32::from(bytes[i + 1]) << 8) | u32::from(bytes[i + 2]);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push(T[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = u32::from(bytes[i]) << 16;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = (u32::from(bytes[i]) << 16) | (u32::from(bytes[i + 1]) << 8);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

pub(super) fn get_ops_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, global, "_OPS")
        .or_else(|| get_prop(scope, global, "__diting_ops"))
        .or_else(|| {
            get_prop(scope, global, "Deno")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "core"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "ops"))
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn def_hidden_own(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, name);
    let _ = obj.define_own_property(scope, k.into(), val, PropertyAttribute::DONT_ENUM);
}

fn canvas_dim_or_default(
    scope: &mut v8::PinScope<'_, '_>,
    canvas: Local<'_, v8::Object>,
    prop: &str,
    def_val: i32,
) -> i32 {
    get_prop(scope, canvas, prop)
        .and_then(|v| v.int32_value(scope))
        .filter(|&n| n != 0)
        .unwrap_or(def_val)
}

fn mint_c2d<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    canvas: Local<'_, v8::Object>,
    existing_this: Option<Local<'s, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    let ctx = if let Some(t) = existing_this {
        t
    } else {
        let p = get_prop(scope, global, "CanvasRenderingContext2D")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))?;
        let oc = get_prop(scope, global, "Object")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
        call_method(scope, oc, "create", &[p])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())?
    };
    if let Some(ls) = lift_slot(scope, global, ctx) {
        set_prop(scope, ls, "canvas", canvas.into());
    }
    let w = canvas_dim_or_default(scope, canvas, "width", 300);
    let h = canvas_dim_or_default(scope, canvas, "height", 150);
    init_c2d_state(scope, global, ctx, w, h, true);
    Some(ctx)
}

unsafe extern "C" fn cb_c2d_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if args.new_target().is_undefined() {
        throw_type_err(
            scope,
            "Class constructor CanvasRenderingContext2D cannot be invoked without 'new'",
        );
        return;
    }
    let c_arg = args.get(0);
    if c_arg.is_null_or_undefined() || !c_arg.is_object() {
        throw_type_err(
            scope,
            "Failed to construct 'CanvasRenderingContext2D': Illegal constructor",
        );
        return;
    }
    let Ok(canvas) = Local::<v8::Object>::try_from(c_arg) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let _ = mint_c2d(scope, global, canvas, Some(args.this()));
}

unsafe extern "C" fn cb_c2d_parse_color(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let raw = if args.get(0).is_null_or_undefined() {
        String::new()
    } else {
        args.get(0).to_rust_string_lossy(scope)
    };
    let [r, g, b, a] = parse_css_color(&raw);
    let arr = v8::Array::new(scope, 4);
    arr.set_index(scope, 0, v8::Integer::new(scope, i32::from(r)).into());
    arr.set_index(scope, 1, v8::Integer::new(scope, i32::from(g)).into());
    arr.set_index(scope, 2, v8::Integer::new(scope, i32::from(b)).into());
    arr.set_index(scope, 3, v8::Integer::new(scope, i32::from(a)).into());
    rv.set(arr.into());
}

unsafe extern "C" fn cb_c2d_font_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        get_prop(scope, global, "_dFontSlots").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if args.data().int32_value(scope).unwrap_or(0) == 0 {
        // get font
        let s = wm_get(scope, wm, args.this().into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|sp| get_prop(scope, sp, "serial"))
            .unwrap_or_else(|| v8_str(scope, "10px sans-serif").into());
        rv.set(s);
    } else {
        // set font(v)
        let v = args.get(0);
        if let Some(sp) = call_global(scope, global, "_ditingParseFont", &[v])
            .filter(|x| !x.is_null_or_undefined())
        {
            wm_set(scope, wm, args.this().into(), sp);
        }
    }
}

unsafe extern "C" fn cb_gl_proxy_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let target = args.get(0);
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(res) = call_method(scope, refl, "get", &[target, prop, target]) {
            rv.set(res);
        }
    }
}

unsafe extern "C" fn cb_canvas_get_context(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();

    // Fold pre-ctx own data `width`/`height` into HTML attribute if `setAttribute` exists
    if get_prop(scope, this, "setAttribute").is_some_and(|v| v.is_function()) {
        if let Some(oc) =
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for dim in ["width", "height"] {
                let dk = v8_str(scope, dim);
                if let Some(desc) = call_method(
                    scope,
                    oc,
                    "getOwnPropertyDescriptor",
                    &[this.into(), dk.into()],
                )
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let vk = v8_str(scope, "value");
                    let has_val = desc.has(scope, vk.into()).unwrap_or(false);
                    let cfg = get_prop(scope, desc, "configurable")
                        .is_some_and(|v| v.boolean_value(scope));
                    if has_val && cfg {
                        let raw_n = get_prop(scope, desc, "value")
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(f64::NAN);
                        let mut vi = if raw_n.is_finite() && raw_n >= 0.0 {
                            raw_n.floor() as i32
                        } else {
                            0
                        };
                        if vi > 32767 {
                            vi = 32767;
                        }
                        let vs = v8_str(scope, &vi.to_string());
                        let _ = call_method(scope, this, "setAttribute", &[dk.into(), vs.into()]);
                        v8::tc_scope!(let tc, scope);
                        this.delete(tc, dk.into());
                    }
                }
            }
        }
    }

    let type_arg = args.get(0);
    if !type_arg.is_string() {
        rv.set_null();
        return;
    }
    let type_s = type_arg.to_rust_string_lossy(scope);
    let ctx_norm = if type_s == "experimental-webgl" {
        "webgl"
    } else {
        type_s.as_str()
    };
    if let Some(existing_t) =
        get_prop(scope, this, "_ctxType").filter(|v| !v.is_null_or_undefined() && v.is_string())
    {
        if existing_t.to_rust_string_lossy(scope) != ctx_norm {
            rv.set_null();
            return;
        }
    }

    if type_s == "2d" {
        if let Some(existing) = get_prop(scope, this, "_ctx").filter(|v| !v.is_null_or_undefined())
        {
            rv.set(existing);
            return;
        }
        if let Some(ctx) = mint_c2d(scope, global, this, None) {
            let nv = v8_str(scope, ctx_norm);
            def_hidden_own(scope, this, "_ctxType", nv.into());
            def_hidden_own(scope, this, "_ctx", ctx.into());
            rv.set(ctx.into());
            return;
        }
        rv.set_null();
        return;
    }

    if matches!(type_s.as_str(), "webgl" | "experimental-webgl" | "webgl2") {
        if let Some(existing_gl) =
            get_prop(scope, this, "_glCtx").filter(|v| !v.is_null_or_undefined())
        {
            rv.set(existing_gl);
            return;
        }
        let iface_name = if type_s == "webgl2" {
            "WebGL2RenderingContext"
        } else {
            "WebGLRenderingContext"
        };
        let (Some(gl_proto), Some(oc)) = (
            get_prop(scope, global, iface_name)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype")),
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) else {
            rv.set_null();
            return;
        };
        let base = v8::Object::new(scope);
        let _ = call_method(scope, oc, "setPrototypeOf", &[base.into(), gl_proto]);

        // Parse WebGLContextAttributes BEFORE installing on `this` so TypeError leaves `this` clean
        let attrs_out = v8::Object::new(scope);
        let opt_arg = args.get(1);
        if !opt_arg.is_null_or_undefined() && opt_arg.is_object() {
            if let Ok(o) = Local::<v8::Object>::try_from(opt_arg) {
                for k in [
                    "alpha",
                    "antialias",
                    "depth",
                    "desynchronized",
                    "failIfMajorPerformanceCaveat",
                    "premultipliedAlpha",
                    "preserveDrawingBuffer",
                    "stencil",
                    "xrCompatible",
                ] {
                    if let Some(v) = get_prop(scope, o, k).filter(|x| !x.is_undefined()) {
                        let bv = v8::Boolean::new(scope, v.boolean_value(scope));
                        set_prop(scope, attrs_out, k, bv.into());
                    }
                }
                if let Some(pp_v) =
                    get_prop(scope, o, "powerPreference").filter(|x| !x.is_undefined())
                {
                    let Some(pp_v8) = pp_v.to_string(scope) else {
                        return;
                    };
                    let pp = pp_v8.to_rust_string_lossy(scope);
                    if !matches!(pp.as_str(), "default" | "high-performance" | "low-power") {
                        throw_type_err(
                            scope,
                            &format!(
                                "Failed to execute 'getContext' on 'HTMLCanvasElement': Failed to read the 'powerPreference' property from 'WebGLContextAttributes': The provided value '{pp}' is not a valid enum value of type WebGLPowerPreference."
                            ),
                        );
                        return;
                    }
                    set_prop(scope, attrs_out, "powerPreference", pp_v8.into());
                }
            }
        }

        let handler = v8::Object::new(scope);
        if let Some(gf) = make_native_fn(scope, cb_gl_proxy_get, "get", 2, None) {
            set_prop(scope, handler, "get", gf.into());
        }
        let Some(gl_proxy) = super::dispatch::new_platform_proxy(scope, base, handler) else {
            rv.set_null();
            return;
        };
        if let Some(wm) =
            get_prop(scope, global, "_glBaseOf").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            wm_set(scope, wm, gl_proxy.into(), base.into());
        }
        if let Some(wm) = get_prop(scope, global, "_glCanvasMap")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            wm_set(scope, wm, base.into(), this.into());
        }
        if let Some(wm) =
            get_prop(scope, global, "_glAttrs").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let iw = get_prop(scope, this, "width")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(300)
                .clamp(0, 16384);
            let ih = get_prop(scope, this, "height")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(150)
                .clamp(0, 16384);
            let iwv = v8::Integer::new(scope, iw);
            let ihv = v8::Integer::new(scope, ih);
            set_prop(scope, attrs_out, "_initVpW", iwv.into());
            set_prop(scope, attrs_out, "_initVpH", ihv.into());
            wm_set(scope, wm, base.into(), attrs_out.into());
        }
        let nv = v8_str(scope, ctx_norm);
        def_hidden_own(scope, this, "_ctxType", nv.into());
        def_hidden_own(scope, this, "_glCtx", gl_proxy.into());
        rv.set(gl_proxy.into());
        return;
    }

    rv.set_null();
}

enum EncodedCanvas {
    Jpeg(Vec<u8>),
    Png(Vec<u8>),
}

fn encode_canvas_bytes(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    canvas: Local<'_, v8::Object>,
    type_val: Local<'_, v8::Value>,
    qual_val: Local<'_, v8::Value>,
) -> Option<EncodedCanvas> {
    let ops = get_ops_obj(scope, global)?;
    let jt = if type_val.is_null_or_undefined() {
        String::new()
    } else {
        type_val
            .to_rust_string_lossy(scope)
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
    };
    let is_jpeg = matches!(jt.as_str(), "image/jpeg" | "image/jpg" | "jpeg" | "jpg");
    let q = if qual_val.is_number() {
        qual_val
            .number_value(scope)
            .filter(|&n| n.is_finite() && (0.0..=1.0).contains(&n))
            .unwrap_or(0.92)
    } else {
        0.92
    };

    if let Some(ctx) =
        get_prop(scope, canvas, "_ctx").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(st) = c2d_state(scope, global, ctx) {
            let has_op = if is_jpeg {
                get_prop(scope, ops, "op_canvas_jpeg").is_some_and(|v| v.is_function())
            } else {
                get_prop(scope, ops, "op_canvas_png").is_some_and(|v| v.is_function())
            };
            if has_op {
                let w = get_prop(scope, st, "w")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(300);
                let h = get_prop(scope, st, "h")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(150);
                if let Some(ab) = get_prop(scope, st, "ab")
                    .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
                {
                    let px = v8::Uint8Array::new(scope, ab, 0, ab.byte_length())?;
                    let wv = v8::Integer::new(scope, w);
                    let hv = v8::Integer::new(scope, h);
                    if is_jpeg {
                        let qv = v8::Number::new(scope, q);
                        let jpg_opt = {
                            v8::tc_scope!(let tc, scope);
                            call_method(
                                tc,
                                ops,
                                "op_canvas_jpeg",
                                &[wv.into(), hv.into(), px.into(), qv.into()],
                            )
                            .filter(|_| !tc.has_caught())
                        };
                        if let Some(jv) = jpg_opt {
                            let bytes = super::fetch_helpers_d1j::read_bytes_from_val(scope, jv);
                            return Some(EncodedCanvas::Jpeg(bytes));
                        }
                    }
                    let png_opt = {
                        v8::tc_scope!(let tc, scope);
                        call_method(tc, ops, "op_canvas_png", &[wv.into(), hv.into(), px.into()])
                            .filter(|_| !tc.has_caught())
                    };
                    if let Some(pv) = png_opt {
                        let bytes = super::fetch_helpers_d1j::read_bytes_from_val(scope, pv);
                        return Some(EncodedCanvas::Png(bytes));
                    }
                }
            }
        }
    }

    // Blank canvas fallback via `op_canvas_png`
    if get_prop(scope, ops, "op_canvas_png").is_some_and(|v| v.is_function()) {
        let w = canvas_dim_or_default(scope, canvas, "width", 300).max(0);
        let h = canvas_dim_or_default(scope, canvas, "height", 150).max(0);
        let blen = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n <= 64 * 1024 * 1024)?;
        let ab = v8::ArrayBuffer::new(scope, blen);
        let px = v8::Uint8Array::new(scope, ab, 0, blen)?;
        let wv = v8::Integer::new(scope, w);
        let hv = v8::Integer::new(scope, h);
        let png_opt = {
            v8::tc_scope!(let tc, scope);
            call_method(tc, ops, "op_canvas_png", &[wv.into(), hv.into(), px.into()])
                .filter(|_| !tc.has_caught())
        };
        if let Some(pv) = png_opt {
            let bytes = super::fetch_helpers_d1j::read_bytes_from_val(scope, pv);
            return Some(EncodedCanvas::Png(bytes));
        }
    }
    None
}

unsafe extern "C" fn cb_canvas_to_data_url_raw(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(enc) = encode_canvas_bytes(scope, global, args.this(), args.get(0), args.get(1)) {
        let s = match enc {
            EncodedCanvas::Jpeg(b) => format!("data:image/jpeg;base64,{}", b64_encode(&b)),
            EncodedCanvas::Png(b) => format!("data:image/png;base64,{}", b64_encode(&b)),
        };
        rv.set(v8_str(scope, &s).into());
        return;
    }
    let fp_k = v8_str(scope, "canvasFingerprint");
    if let Some(fp) = call_global(scope, global, "_fp", &[fp_k.into()]) {
        rv.set(fp);
    }
}

unsafe extern "C" fn cb_canvas_to_blob_raw(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(cb) = Local::<v8::Function>::try_from(args.get(0)).ok() else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(blob_ctor) =
        get_prop(scope, global, "Blob").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    if let Some(enc) = encode_canvas_bytes(scope, global, args.this(), args.get(1), args.get(2)) {
        let (bytes, mime) = match enc {
            EncodedCanvas::Jpeg(b) => (b, "image/jpeg"),
            EncodedCanvas::Png(b) => (b, "image/png"),
        };
        let u8a = super::fetch_helpers_d1j::vec_to_u8_array(scope, &bytes);
        let bparts = v8::Array::new_with_elements(scope, &[u8a.into()]);
        let opts = v8::Object::new(scope);
        let mv = v8_str(scope, mime);
        set_prop(scope, opts, "type", mv.into());
        if let Some(blob) = blob_ctor.new_instance(scope, &[bparts.into(), opts.into()]) {
            let _ = cb.call(scope, undef, &[blob.into()]);
        }
        return;
    }
    let empty = v8_str(scope, "");
    let bparts = v8::Array::new_with_elements(scope, &[empty.into()]);
    if let Some(blob) = blob_ctor.new_instance(scope, &[bparts.into()]) {
        let _ = cb.call(scope, undef, &[blob.into()]);
    }
}

unsafe extern "C" fn cb_flush_canvas_bitmaps(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(ops) = get_ops_obj(scope, global) else {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    };
    if !get_prop(scope, ops, "op_canvas_store").is_some_and(|v| v.is_function()) {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    }
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    };
    let sel = v8_str(scope, "canvas");
    let Some(els) = call_method(scope, doc, "querySelectorAll", &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set(v8::Integer::new(scope, 0).into());
        return;
    };
    let len = get_prop(scope, els, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut count = 0i32;
    for i in 0..len {
        let Some(el) = els
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(nid) = get_prop(scope, el, "_nid").filter(|v| !v.is_undefined()) else {
            continue;
        };
        let Some(ctx) =
            get_prop(scope, el, "_ctx").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(st) = c2d_state(scope, global, ctx) else {
            continue;
        };
        let w = get_prop(scope, st, "w")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let h = get_prop(scope, st, "h")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let Some(ab) =
            get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
        else {
            continue;
        };
        let Some(px) = v8::Uint8Array::new(scope, ab, 0, ab.byte_length()) else {
            continue;
        };
        let wv = v8::Integer::new(scope, w);
        let hv = v8::Integer::new(scope, h);
        v8::tc_scope!(let tc, scope);
        if call_method(
            tc,
            ops,
            "op_canvas_store",
            &[nid, wv.into(), hv.into(), px.into()],
        )
        .filter(|_| !tc.has_caught())
        .is_some_and(|v| v.boolean_value(tc))
        {
            count += 1;
        }
    }
    rv.set(v8::Integer::new(scope, count).into());
}

unsafe extern "C" fn cb_c2d_canvas_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !super::value_families::is_instance_of_global(
        scope,
        global,
        this.into(),
        "OffscreenCanvasRenderingContext2D",
    ) && !super::value_families::is_instance_of_global(
        scope,
        global,
        this.into(),
        "CanvasRenderingContext2D",
    ) {
        super::convert::illegal_invocation(scope);
        return;
    }
    if let Some(ls) = lift_slot(scope, global, this) {
        if let Some(c) = get_prop(scope, ls, "canvas") {
            rv.set(c);
            return;
        }
    }
    rv.set_null();
}

pub fn install_offscreen_canvas2d(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(p) = get_prop(scope, global, "OffscreenCanvasRenderingContext2D")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    install_c2d_draw_methods(scope, global, p, false);
    for (name, len, cb) in [
        ("fillText", 3, cb_c2d_fill_text as RawCb),
        ("strokeText", 3, cb_c2d_stroke_text as RawCb),
        ("measureText", 1, cb_c2d_measure_text as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            let k = v8_str(scope, name);
            let _ = p.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
    if let Some(gf) = make_native_fn(scope, cb_c2d_canvas_get, "get canvas", 0, None) {
        def_acc_on(scope, global, p, "canvas", gf, None);
    }
    let z = v8::Integer::new(scope, 0);
    let one = v8::Integer::new(scope, 1);
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_c2d_font_acc, "get font", 0, Some(z.into())),
        make_native_fn(scope, cb_c2d_font_acc, "set font", 1, Some(one.into())),
    ) {
        def_acc_on(scope, global, p, "font", gf, Some(sf));
    }
    if let (Some(c2d_p), Some(oc)) = (
        get_prop(scope, global, "CanvasRenderingContext2D")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        let copy_keys = [
            "textAlign",
            "textBaseline",
            "globalCompositeOperation",
            "strokeStyle",
            "fillStyle",
            "globalAlpha",
            "lineWidth",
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
            "createLinearGradient",
            "createRadialGradient",
            "createConicGradient",
            "createPattern",
            "getLineDash",
            "setLineDash",
            "isContextLost",
            "getContextAttributes",
            "reset",
            "roundRect",
        ];
        for name in copy_keys {
            let k = v8_str(scope, name);
            if let Some(desc) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[c2d_p.into(), k.into()],
            )
            .filter(|v| v.is_object())
            {
                let _ = call_method(scope, oc, "defineProperty", &[p.into(), k.into(), desc]);
            }
        }
    }
}

pub fn install_canvas2d(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_text_metrics(scope, global);

    if let Some(c2d_wm) = new_weak_map(scope, global) {
        super::dom_shims_d1c::install_hidden_val(scope, global, "__diting_c2d_wm", c2d_wm.into());
    }

    if let Some((ctor, p)) = build_iface(
        scope,
        global,
        "CanvasRenderingContext2D",
        1,
        cb_c2d_ctor,
        None,
    ) {
        install_c2d_draw_methods(scope, global, p, true);

        for (name, len, cb) in [
            ("fillText", 3, cb_c2d_fill_text as RawCb),
            ("strokeText", 3, cb_c2d_stroke_text as RawCb),
            ("measureText", 1, cb_c2d_measure_text as RawCb),
            ("_parseColor", 1, cb_c2d_parse_color as RawCb),
        ] {
            if let Some(f) = make_native_fn(scope, cb, name, len, None) {
                let k = v8_str(scope, name);
                let _ =
                    p.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
            }
        }

        // `font` prototype accessor (`rw:ec`, backed by `_dFontSlots`)
        let z = v8::Integer::new(scope, 0);
        let one = v8::Integer::new(scope, 1);
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_c2d_font_acc, "get font", 0, Some(z.into())),
            make_native_fn(scope, cb_c2d_font_acc, "set font", 1, Some(one.into())),
        ) {
            def_acc_on(scope, global, p, "font", gf, Some(sf));
        }

        seal_iface(scope, ctor, p);
    }

    for (name, len, cb) in [
        (
            "__diting_canvasGetContext",
            1,
            cb_canvas_get_context as RawCb,
        ),
        (
            "__diting_canvasToDataURL",
            2,
            cb_canvas_to_data_url_raw as RawCb,
        ),
        ("__diting_canvasToBlob", 3, cb_canvas_to_blob_raw as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            super::dom_shims_d1c::install_hidden_val(scope, global, name, f.into());
        }
    }

    if let Some(flush_fn) = make_native_fn(
        scope,
        cb_flush_canvas_bitmaps,
        "__diting_flush_canvas_bitmaps",
        0,
        None,
    ) {
        super::dom_shims_d1c::install_hidden_val(
            scope,
            global,
            "__diting_flush_canvas_bitmaps",
            flush_fn.into(),
        );
    }
}
