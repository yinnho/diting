//! Phase D1l: Native per-OS installed-font presence metrics + layout/local/font
//! box measurement helpers + CSSOM View `offsetParent` walk.
//!
//! Replaces: `font_presence.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::domcore_elem_d2::elem_nav_op;
use super::domcore_node_d2::ops_obj;
use super::finalize_window::RawCb;
use super::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

pub(crate) fn font_presence_d1l_external_refs() -> [RawCb; 9] {
    [
        cb_installed_font_factor,
        cb_font_box,
        cb_iframe_doc,
        cb_iframe_viewport,
        cb_layout_box,
        cb_inline_px,
        cb_local_box,
        cb_display_none,
        cb_offset_parent,
    ]
}

const MAC_FONTS: &[&str] = &[
    "American Typewriter",
    "Andale Mono",
    "Apple Braille",
    "Apple SD Gothic Neo",
    "AppleGothic",
    "Apple Symbols",
    "Arial",
    "Arial Black",
    "Arial Narrow",
    "Arial Unicode MS",
    "Avenir",
    "Avenir Next",
    "Baskerville",
    "Big Caslon",
    "Brush Script MT",
    "Chalkboard",
    "Chalkduster",
    "Cochin",
    "Comic Sans MS",
    "Copperplate",
    "Courier New",
    "Futura",
    "Geneva",
    "Georgia",
    "Gill Sans",
    "Helvetica",
    "Helvetica Neue",
    "Hiragino Maru Gothic ProN",
    "Hiragino Sans",
    "Hiragino Sans CNS",
    "Hiragino Sans GB",
    "Hoefler Text",
    "Impact",
    "Kaiti SC",
    "Kaiti SC Black",
    "Lucida Grande",
    "Marker Felt",
    "Menlo",
    "Microsoft YaHei",
    "Monaco",
    "Apple Color Emoji",
    "Noto Color Emoji",
    "Optima",
    "Palatino",
    "Papyrus",
    "PingFang HK",
    "PingFang SC",
    "PingFang TC",
    "SimSun",
    "Snell Roundhand",
    "Songti SC",
    "STHeiti",
    "STHeiti Light",
    "STKaiti",
    "STSong",
    "Tahoma",
    "Times New Roman",
    "Trebuchet MS",
    "Verdana",
    "Yuanti SC",
    "Zapfino",
];

const WIN_FONTS: &[&str] = &[
    "Arial",
    "Arial Black",
    "Arial Narrow",
    "Bahnschrift",
    "Calibri",
    "Calibri Light",
    "Cambria",
    "Cambria Math",
    "Candara",
    "Comic Sans MS",
    "Consolas",
    "Constantia",
    "Corbel",
    "Courier New",
    "Century Gothic",
    "DengXian",
    "Ebrima",
    "FangSong",
    "Franklin Gothic Medium",
    "Gabriola",
    "Gadugi",
    "Garamond",
    "Georgia",
    "Impact",
    "Ink Free",
    "Javanese Text",
    "KaiTi",
    "Leelawadee UI",
    "Lucida Console",
    "Lucida Sans Unicode",
    "Malgun Gothic",
    "Marlett",
    "Microsoft Himalaya",
    "Microsoft JhengHei",
    "Microsoft New Tai Lue",
    "Microsoft Sans Serif",
    "Microsoft YaHei",
    "Microsoft Yi Baiti",
    "MingLiU-ExtB",
    "Mongolian Baiti",
    "MS Gothic",
    "MS PGothic",
    "MS PMincho",
    "MV Boli",
    "Myanmar Text",
    "Nirmala UI",
    "NSimSun",
    "Palatino Linotype",
    "Segoe Print",
    "Segoe Script",
    "Segoe UI",
    "Segoe UI Emoji",
    "Segoe UI Historic",
    "Segoe UI Symbol",
    "SimHei",
    "SimSun",
    "Sitka",
    "Sylfaen",
    "Symbol",
    "Tahoma",
    "Times New Roman",
    "Trebuchet MS",
    "Verdana",
    "Webdings",
    "Wingdings",
    "Yu Gothic",
];

const LINUX_FONTS: &[&str] = &[
    "Arial",
    "C059",
    "Cantarell",
    "Courier New",
    "DejaVu Sans",
    "DejaVu Sans Mono",
    "DejaVu Serif",
    "Droid Sans Fallback",
    "FreeSans",
    "FreeSerif",
    "Georgia",
    "Liberation Mono",
    "Liberation Sans",
    "Liberation Serif",
    "Noto Color Emoji",
    "Noto Mono",
    "Noto Sans",
    "Noto Sans CJK JP",
    "Noto Sans CJK SC",
    "Noto Serif",
    "Noto Serif CJK SC",
    "P052",
    "Times New Roman",
    "Trebuchet MS",
    "Ubuntu",
    "Ubuntu Mono",
    "Verdana",
    "WenQuanYi Micro Hei",
    "WenQuanYi Zen Hei",
];

fn fp_ops<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Object>> {
    read_patch_slot(scope, global, slot)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn font_platform(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> &'static str {
    let p = call_global(scope, global, "__ditingPlatformFromUA", &[])
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    match p.as_str() {
        "Win32" => "win",
        "MacIntel" | "iPhone" => "mac",
        _ => "linux",
    }
}

fn installed_font_factor_rust(plat: &str, name: &str) -> Option<f64> {
    let list = match plat {
        "win" => WIN_FONTS,
        "linux" => LINUX_FONTS,
        _ => MAC_FONTS,
    };
    if !list.contains(&name) {
        return None;
    }
    let mut h: i32 = 0;
    for cu in name.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(i32::from(cu));
    }
    let mut f = 0.92 + ((h as u32) % 23) as f64 / 100.0;
    if f > 0.99 && f < 1.01 {
        f += 0.03;
    }
    Some(f)
}

fn font_char_em(ch: char) -> f64 {
    match ch {
        'i' | 'l' | 'j' => 0.222,
        't' | 'f' => 0.278,
        'r' => 0.333,
        'm' | '@' => 0.833,
        'w' => 0.722,
        'M' | 'W' => 0.944,
        'L' | 'T' | 'J' | 'Z' | 'I' => 0.611,
        'O' | 'Q' | 'G' | 'D' | 'U' | 'H' | 'B' | 'N' | 'R' | 'S' | 'E' | 'K' => 0.722,
        'C' | 'P' | 'F' | 'A' | 'V' | 'X' | 'Y' => 0.667,
        'o' | '0' | '1' | '#' | 'e' | 'a' | 's' | 'c' | 'u' | 'n' | 'd' | 'g' | 'p' | 'q' | 'b'
        | 'h' => 0.556,
        c if c.is_ascii_uppercase() => 0.7,
        _ => 0.5,
    }
}

fn generic_font_scale(name: &str) -> Option<(f64, f64)> {
    match name {
        "serif" => Some((0.95, 1.15)),
        "sans-serif" | "system-ui" | "ui-sans-serif" => Some((1.0, 1.2)),
        "monospace" => Some((1.18, 1.21)),
        "cursive" => Some((1.02, 1.2)),
        "fantasy" => Some((1.04, 1.2)),
        _ => None,
    }
}

use super::v8_util::parse_js_float_prefix;

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

unsafe extern "C" fn cb_installed_font_factor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let name = args.get(0).to_rust_string_lossy(scope);
    let plat = font_platform(scope, global);
    match installed_font_factor_rust(plat, &name) {
        Some(f) => rv.set(v8::Number::new(scope, f).into()),
        None => rv.set_null(),
    }
}

fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle_lower.as_bytes();
    if nb.is_empty() || hb.len() < nb.len() {
        return false;
    }
    hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

fn raw_style_attr_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<String> {
    if let Some(nid_v) = get_prop(scope, el, "_nid").filter(|v| !v.is_null_or_undefined()) {
        if let Some(attr_opt) = nid_v
            .int32_value(scope)
            .and_then(|id| crate::dom_host::with_dom_host(scope, |h| h.get_attribute(id, "style")))
        {
            return attr_opt.filter(|s| !s.is_empty());
        }
        if let Some(ops) = ops_obj(scope, global) {
            let sk = v8_str(scope, "style");
            let v = call_method(scope, ops, "op_get_attribute", &[nid_v, sk.into()])?;
            return if v.is_string() {
                let s = v.to_rust_string_lossy(scope);
                (!s.is_empty()).then_some(s)
            } else {
                None
            };
        }
    }
    if !get_prop(scope, el, "getAttribute").is_some_and(|v| v.is_function()) {
        return None;
    }
    let sk = v8_str(scope, "style");
    call_method(scope, el, "getAttribute", &[sk.into()])
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
}

/// Normalize an `f32`-origin layout/zoom coordinate widened to `f64` back to
/// its shortest decimal `f64` (matching `f32::Display` + `parse::<f64>()` so
/// e.g. `52.6f32` surfaces as `52.6` rather than `52.599998474121094`), with
/// an O(1) zero-allocation fast path for exact integer / 1/64-px coordinates.
#[inline]
pub(super) fn clean_f32_coord(v: f64) -> f64 {
    if !v.is_finite() || v == 0.0 {
        return 0.0;
    }
    if v.abs() < 262_144.0 && (v * 64.0).fract() == 0.0 {
        return v;
    }
    use std::io::Write;
    let mut buf = [0u8; 32];
    let mut cur = std::io::Cursor::new(&mut buf[..]);
    if write!(cur, "{}", v as f32).is_ok() {
        let n = cur.position() as usize;
        if let Ok(s) = std::str::from_utf8(&buf[..n]) {
            if let Ok(parsed) = s.parse::<f64>() {
                return parsed;
            }
        }
    }
    v
}

#[inline]
pub(super) fn clean_rect4(r: [f64; 4]) -> (f64, f64, f64, f64) {
    (
        clean_f32_coord(r[0]),
        clean_f32_coord(r[1]),
        clean_f32_coord(r[2]),
        clean_f32_coord(r[3]),
    )
}

pub(super) fn parse_f64_array_str<const N: usize>(raw: &str, exact_len: bool) -> Option<[f64; N]> {
    let inner = raw.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut parts = inner.split(',');
    let mut out = [0.0f64; N];
    for dst in &mut out {
        let v = parts.next()?.trim().parse::<f64>().ok()?;
        if !v.is_finite() {
            return None;
        }
        *dst = v;
    }
    (!exact_len || parts.next().is_none()).then_some(out)
}

pub(super) fn parse_rect4_str(raw: &str) -> Option<(f64, f64, f64, f64)> {
    let inner = raw.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut parts = inner.split(',');
    let a0 = parts.next()?.trim().parse::<f64>().ok()?;
    let a1 = parts.next()?.trim().parse::<f64>().ok()?;
    let a2 = parts.next()?.trim().parse::<f64>().ok()?;
    let a3 = parts.next()?.trim().parse::<f64>().ok()?;
    if parts.next().is_some()
        || !a0.is_finite()
        || !a1.is_finite()
        || !a2.is_finite()
        || !a3.is_finite()
    {
        return None;
    }
    Some((a0, a1, a2, a3))
}

pub(super) fn has_element_child_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if let Some(has) = elem_nav_op(scope, global, el, 3) {
        return has != 0;
    }
    get_prop(scope, el, "children")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "length"))
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        > 0
}

pub(super) fn font_box_wh(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<(f64, f64)> {
    v8::tc_scope!(let tc, scope);
    // Avoid invoking `el.style` getter (which lazily allocates a
    // CSSStyleDeclaration + Proxy per element) unless `_style` already exists
    // or the element's raw `style` attribute actually mentions `display` or
    // `font`. On real pages 99%+ of elements have neither and exit in O(1).
    let style_obj = match get_prop(tc, el, "_style").filter(|v| !v.is_undefined()) {
        Some(v) => Local::<v8::Object>::try_from(v).ok()?,
        None => {
            if get_prop(tc, el, "_nid").is_some_and(|v| !v.is_null_or_undefined()) {
                let raw = raw_style_attr_fast(tc, global, el)?;
                if !contains_ascii_ci(&raw, "display") && !contains_ascii_ci(&raw, "font") {
                    return None;
                }
            }
            get_prop(tc, el, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())?
        }
    };
    let props =
        get_prop(tc, style_obj, "_props").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if get_prop(tc, props, "display").is_some_and(|v| v.to_rust_string_lossy(tc) == "none") {
        return Some((0.0, 0.0));
    }
    // Check `font-family` BEFORE checking child elements so non-font-probe
    // containers never even query the DOM tree.
    let fam_v = get_prop(tc, props, "font-family")
        .filter(|v| v.boolean_value(tc))
        .or_else(|| get_prop(tc, props, "fontFamily").filter(|v| v.boolean_value(tc)))?;
    for k in ["width", "height", "min-width", "min-height"] {
        if get_prop(tc, props, k).is_some_and(|v| v.boolean_value(tc)) {
            return None;
        }
    }
    if has_element_child_fast(tc, global, el) {
        return None;
    }
    let text = get_prop(tc, el, "textContent")
        .filter(|v| v.boolean_value(tc))
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_default();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let fs_raw = get_prop(tc, props, "font-size")
        .filter(|v| v.boolean_value(tc))
        .or_else(|| get_prop(tc, props, "fontSize").filter(|v| v.boolean_value(tc)))
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_default();
    let mut font_size = parse_js_float_prefix(&fs_raw);
    if !font_size.is_finite() || font_size == 0.0 {
        font_size = 16.0;
    }
    let fam_raw = fam_v.to_rust_string_lossy(tc);
    let plat = font_platform(tc, global);
    let mut chosen: Option<f64> = None;
    let mut generic: Option<&str> = None;
    for part in fam_raw.split(',') {
        let mut n = part.trim();
        if (n.starts_with('\'') && n.ends_with('\'')) || (n.starts_with('"') && n.ends_with('"')) {
            if n.len() >= 2 {
                n = &n[1..n.len() - 1];
            }
        } else {
            n = n.trim_matches(|c| c == '\'' || c == '"');
        }
        if n.is_empty() {
            continue;
        }
        if generic_font_scale(n).is_some() {
            if generic.is_none() {
                generic = Some(n);
            }
            continue;
        }
        if chosen.is_none() {
            if let Some(f) = installed_font_factor_rust(plat, n) {
                chosen = Some(f);
                break;
            }
        }
    }
    let gen_name = generic.unwrap_or_else(|| {
        if fam_raw.to_ascii_lowercase().contains("sans") {
            "sans-serif"
        } else {
            "serif"
        }
    });
    let (gw, gh) = generic_font_scale(gen_name).unwrap_or((0.95, 1.15));
    let ff = chosen.unwrap_or(1.0);
    let mut w_em = 0.0;
    for ch in trimmed.chars() {
        w_em += font_char_em(ch);
    }
    let w = js_round(w_em * font_size * gw * ff);
    let h = js_round(
        font_size
            * gh
            * if chosen.is_some() {
                1.0 + (ff - 1.0) * 0.45
            } else {
                1.0
            },
    );
    Some((w, h))
}

unsafe extern "C" fn cb_font_box(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    if let Some((w, h)) = font_box_wh(scope, global, el) {
        let out = v8::Object::new(scope);
        let wv = v8::Number::new(scope, w);
        let hv = v8::Number::new(scope, h);
        set_prop(scope, out, "w", wv.into());
        set_prop(scope, out, "h", hv.into());
        rv.set(out.into());
    } else {
        rv.set_null();
    }
}

fn iframe_doc_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !get_prop(scope, global, "__diting_iframeDocCount").is_some_and(|v| v.boolean_value(scope)) {
        return None;
    }
    if let Some(nid) = get_prop(scope, el, "_nid").filter(|v| !v.is_null_or_undefined()) {
        let is_conn = match nid
            .int32_value(scope)
            .and_then(|id| crate::dom_host::with_dom_host(scope, |h| h.is_connected(id)))
        {
            Some(c) => c,
            None => fp_ops(scope, global, slot)
                .and_then(|ops| call_method(scope, ops, "op_is_connected", &[nid]))
                .is_some_and(|v| v.boolean_value(scope)),
        };
        if is_conn {
            return None;
        }
    }
    let mut cur = Some(el);
    while let Some(n) = cur {
        if get_prop(scope, n, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
            return get_prop(scope, n, "_ownerDoc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
        cur = get_prop(scope, n, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    None
}

unsafe extern "C" fn cb_iframe_doc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    if let Some(doc) = iframe_doc_impl(scope, global, slot, el) {
        rv.set(doc.into());
    } else {
        rv.set_null();
    }
}

use super::v8_util::dom_raw_parse_arr;

fn dom_raw_parse_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    op: &str,
    a1: &str,
) -> Option<Local<'s, v8::Object>> {
    let op_s = v8_str(scope, op);
    let s1 = v8_str(scope, a1);
    let s2 = v8_str(scope, "");
    let raw = call_global(
        scope,
        global,
        "_domRaw",
        &[op_s.into(), s1.into(), s2.into()],
    )?;
    let val = if let Ok(s) = Local::<v8::String>::try_from(raw) {
        v8::json::parse(scope, s)?
    } else {
        raw
    };
    Local::<v8::Object>::try_from(val).ok()
}

fn iframe_viewport_wh<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'s, v8::Object>,
) -> (f64, f64) {
    if let Some(doc) = iframe_doc_impl(scope, global, slot, el) {
        if let Some(ifr) =
            get_prop(scope, doc, "_iframeEl").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(nid_v) = get_prop(scope, ifr, "_nid").filter(|v| !v.is_null_or_undefined())
            {
                let nid = nid_v.int32_value(scope).unwrap_or(0);
                v8::tc_scope!(let tc, scope);
                let wh_opt = match crate::dom_host::with_dom_host(tc, |h| h.layout_rect(nid)) {
                    Some(opt) => opt.map(|r| (clean_f32_coord(r[2]), clean_f32_coord(r[3]))),
                    None => dom_raw_parse_arr(tc, global, "layout_rect", &nid.to_string(), "")
                        .filter(|arr| arr.length() == 4)
                        .map(|arr| {
                            (
                                arr.get_index(tc, 2)
                                    .and_then(|v| v.number_value(tc))
                                    .unwrap_or(0.0),
                                arr.get_index(tc, 3)
                                    .and_then(|v| v.number_value(tc))
                                    .unwrap_or(0.0),
                            )
                        }),
                };
                if let Some((a2, a3)) = wh_opt {
                    if a2 > 0.0 && a3 > 0.0 {
                        if let Some(cs) = call_global(tc, global, "getComputedStyle", &[ifr.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let px_of = |sc: &mut v8::PinScope<'_, '_>, k: &str| {
                                let s = get_prop(sc, cs, k)
                                    .map(|v| v.to_rust_string_lossy(sc))
                                    .unwrap_or_default();
                                let n = parse_js_float_prefix(&s);
                                if n.is_finite() {
                                    n
                                } else {
                                    0.0
                                }
                            };
                            let w = a2
                                - px_of(tc, "borderLeftWidth")
                                - px_of(tc, "borderRightWidth")
                                - px_of(tc, "paddingLeft")
                                - px_of(tc, "paddingRight");
                            let h = a3
                                - px_of(tc, "borderTopWidth")
                                - px_of(tc, "borderBottomWidth")
                                - px_of(tc, "paddingTop")
                                - px_of(tc, "paddingBottom");
                            if w > 0.0 && h > 0.0 {
                                return (w, h);
                            }
                        }
                    }
                }
            }
        }
    }
    (300.0, 150.0)
}

unsafe extern "C" fn cb_iframe_viewport(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let (w, h) = match Local::<v8::Object>::try_from(args.get(0)) {
        Ok(el) => iframe_viewport_wh(scope, global, slot, el),
        Err(_) => (300.0, 150.0),
    };
    let out = v8::Object::new(scope);
    let wv = v8::Number::new(scope, w);
    let hv = v8::Number::new(scope, h);
    let arg_s = format!("{w},{h}");
    let av = v8_str(scope, &arg_s);
    set_prop(scope, out, "w", wv.into());
    set_prop(scope, out, "h", hv.into());
    set_prop(scope, out, "arg", av.into());
    rv.set(out.into());
}

fn layout_box_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let nid_v = get_prop(tc, el, "_nid").filter(|v| !v.is_null_or_undefined())?;
    let nid = nid_v.int32_value(tc).unwrap_or(0);
    let idoc = iframe_doc_impl(tc, global, slot, el);
    let (a0, a1, a2, a3) = if idoc.is_none() {
        if let Some(rect_opt) = crate::dom_host::with_dom_host(tc, |h| h.layout_rect(nid)) {
            let r = rect_opt?;
            if !r[0].is_finite() {
                return None;
            }
            clean_rect4(r)
        } else {
            let arr = dom_raw_parse_arr(tc, global, "layout_rect", &nid.to_string(), "")?;
            if arr.length() != 4 {
                return None;
            }
            let a0 = arr.get_index(tc, 0)?.number_value(tc)?;
            if !a0.is_finite() {
                return None;
            }
            (
                a0,
                arr.get_index(tc, 1)?.number_value(tc)?,
                arr.get_index(tc, 2)?.number_value(tc)?,
                arr.get_index(tc, 3)?.number_value(tc)?,
            )
        }
    } else {
        let (w, h) = iframe_viewport_wh(tc, global, slot, el);
        let arr = dom_raw_parse_arr(
            tc,
            global,
            "iframe_layout_rect",
            &nid.to_string(),
            &format!("{w},{h}"),
        )?;
        if arr.length() != 4 {
            return None;
        }
        let a0 = arr.get_index(tc, 0)?.number_value(tc)?;
        if !a0.is_finite() {
            return None;
        }
        (
            a0,
            arr.get_index(tc, 1)?.number_value(tc)?,
            arr.get_index(tc, 2)?.number_value(tc)?,
            arr.get_index(tc, 3)?.number_value(tc)?,
        )
    };
    let out = v8::Object::new(tc);
    let x = v8::Number::new(tc, a0);
    let y = v8::Number::new(tc, a1);
    let w = v8::Number::new(tc, a2);
    let h = v8::Number::new(tc, a3);
    set_prop(tc, out, "x", x.into());
    set_prop(tc, out, "y", y.into());
    set_prop(tc, out, "w", w.into());
    set_prop(tc, out, "h", h.into());
    Some(out)
}

unsafe extern "C" fn cb_layout_box(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    if let Some(o) = layout_box_impl(scope, global, slot, el) {
        rv.set(o.into());
    } else {
        rv.set_null();
    }
}

unsafe extern "C" fn cb_local_box(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    let local_o = {
        v8::tc_scope!(let tc, scope);
        (|| -> Option<(f64, f64, f64, f64)> {
            let nid_v = get_prop(tc, el, "_nid").filter(|v| !v.is_null_or_undefined())?;
            let nid = nid_v.int32_value(tc).unwrap_or(0);
            let idoc = iframe_doc_impl(tc, global, slot, el);
            let arr = if idoc.is_some() {
                let (w, h) = iframe_viewport_wh(tc, global, slot, el);
                dom_raw_parse_arr(
                    tc,
                    global,
                    "iframe_local_geom",
                    &nid.to_string(),
                    &format!("{w},{h}"),
                )
            } else {
                dom_raw_parse_arr(tc, global, "local_geom", &nid.to_string(), "")
            }?;
            if arr.length() != 10 {
                return None;
            }
            let a0 = arr.get_index(tc, 0)?.number_value(tc)?;
            if !a0.is_finite() {
                return None;
            }
            let a1 = arr.get_index(tc, 1)?.number_value(tc)?;
            let a2 = arr.get_index(tc, 2)?.number_value(tc)?;
            let a3 = arr.get_index(tc, 3)?.number_value(tc)?;
            Some((a0, a1, a2, a3))
        })()
    };
    if let Some((a0, a1, a2, a3)) = local_o {
        let out = v8::Object::new(scope);
        let x = v8::Number::new(scope, a0);
        let y = v8::Number::new(scope, a1);
        let w = v8::Number::new(scope, a2);
        let h = v8::Number::new(scope, a3);
        set_prop(scope, out, "x", x.into());
        set_prop(scope, out, "y", y.into());
        set_prop(scope, out, "w", w.into());
        set_prop(scope, out, "h", h.into());
        rv.set(out.into());
    } else if let Some(o) = layout_box_impl(scope, global, slot, el) {
        rv.set(o.into());
    } else {
        rv.set_null();
    }
}

pub(super) fn is_iframe_doc_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if !get_prop(scope, global, "__diting_iframeDocCount").is_some_and(|v| v.boolean_value(scope)) {
        return false;
    }
    if let Some(nid) = get_prop(scope, el, "_nid").filter(|v| !v.is_null_or_undefined()) {
        let is_conn = match nid
            .int32_value(scope)
            .and_then(|id| crate::dom_host::with_dom_host(scope, |h| h.is_connected(id)))
        {
            Some(c) => c,
            None => ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_is_connected", &[nid]))
                .is_some_and(|v| v.boolean_value(scope)),
        };
        if is_conn {
            return false;
        }
    }
    let mut cur = Some(el);
    while let Some(n) = cur {
        if get_prop(scope, n, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
            return get_prop(scope, n, "_ownerDoc").is_some_and(|v| v.is_object() && !v.is_null());
        }
        cur = get_prop(scope, n, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    false
}

pub(super) fn inline_px_rust(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    prop: &str,
    fallback: f64,
) -> f64 {
    v8::tc_scope!(let tc, scope);
    let Some(raw) = raw_style_attr_fast(tc, global, el) else {
        return fallback;
    };
    if !contains_ascii_ci(&raw, prop) {
        return fallback;
    }
    let ih = get_prop(tc, global, "innerHeight")
        .and_then(|v| v.number_value(tc))
        .filter(|n| n.is_finite() && *n != 0.0)
        .unwrap_or(720.0);
    let iw = get_prop(tc, global, "innerWidth")
        .and_then(|v| v.number_value(tc))
        .filter(|n| n.is_finite() && *n != 0.0)
        .unwrap_or(1280.0);
    let mut found: Option<f64> = None;
    for part in raw.split(';') {
        let Some((lhs, rhs)) = part.split_once(':') else {
            continue;
        };
        if !lhs.trim().eq_ignore_ascii_case(prop) {
            continue;
        }
        let mut val = rhs.trim().to_ascii_lowercase();
        if let Some(stripped) = val.strip_suffix("!important") {
            val = stripped.trim_end().to_string();
        }
        let n = if let Some(s) = val.strip_suffix("px") {
            parse_js_float_prefix(s)
        } else if let Some(s) = val.strip_suffix("rem") {
            parse_js_float_prefix(s) * 16.0
        } else if let Some(s) = val.strip_suffix("vh") {
            parse_js_float_prefix(s) * (ih / 100.0)
        } else if let Some(s) = val.strip_suffix("vw") {
            parse_js_float_prefix(s) * (iw / 100.0)
        } else if val == "0" {
            0.0
        } else {
            f64::NAN
        };
        if n.is_finite() && n >= 0.0 {
            found = Some(n);
        }
    }
    found.unwrap_or(fallback)
}

unsafe extern "C" fn cb_inline_px(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let fallback = args.get(2);
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(fallback);
        return;
    };
    let prop = args.get(1).to_rust_string_lossy(tc);
    let Some(raw) = raw_style_attr_fast(tc, global, el) else {
        rv.set(fallback);
        return;
    };
    if !raw.contains(&prop) {
        rv.set(fallback);
        return;
    }
    let res = inline_px_rust(tc, global, el, &prop, f64::NAN);
    if res.is_finite() {
        rv.set(v8::Number::new(tc, res).into());
    } else {
        rv.set(fallback);
    }
}

fn inline_style_display_is_none(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<v8::Object>,
) -> bool {
    let Some(raw) = raw_style_attr_fast(scope, global, el) else {
        return false;
    };
    if !contains_ascii_ci(&raw, "display") {
        return false;
    }
    let mut is_none: Option<(bool, bool)> = None;
    for part in raw.split(';') {
        let Some((lhs, rhs)) = part.split_once(':') else {
            continue;
        };
        if !lhs.trim().eq_ignore_ascii_case("display") {
            continue;
        }
        let lower = rhs.trim().to_ascii_lowercase();
        let imp = lower.ends_with("!important");
        let clean = lower.trim_end_matches("!important").trim();
        if !is_none.is_some_and(|(_, prev_imp)| prev_imp && !imp) {
            is_none = Some((clean == "none", imp));
        }
    }
    is_none.is_some_and(|(v, _)| v)
}

pub(super) fn display_none_rust(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let Some(nid_v) = get_prop(tc, el, "_nid").filter(|v| !v.is_null_or_undefined()) else {
        return false;
    };
    let nid = nid_v.int32_value(tc).unwrap_or(0);
    if let Some(disp) =
        crate::dom_host::with_dom_host(tc, |h| h.computed_style_prop(nid, "display|style_only"))
    {
        return if !disp.is_empty() {
            disp == "none"
        } else {
            inline_style_display_is_none(tc, global, el)
        };
    }
    // Fallback when no DomHost is installed: lightweight 3-property
    // `inner_text_style` read without V8 JSON parsing.
    let op_s = v8_str(tc, "inner_text_style");
    let s1 = v8_str(tc, &nid.to_string());
    let s2 = v8_str(tc, "");
    let raw = call_global(tc, global, "_domRaw", &[op_s.into(), s1.into(), s2.into()])
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .map(|s| s.to_rust_string_lossy(tc));
    if tc.has_terminated() || !tc.can_continue() {
        tc.rethrow();
        return false;
    }
    match raw.as_deref() {
        Some(s) if !s.is_empty() && s != "null" => s.contains("\"display\":\"none\""),
        _ => inline_style_display_is_none(tc, global, el),
    }
}

unsafe extern "C" fn cb_display_none(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let is_none = display_none_rust(scope, global, el);
    rv.set(v8::Boolean::new(scope, is_none).into());
}

unsafe extern "C" fn cb_offset_parent(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    let Some(nid_v) = get_prop(tc, el, "_nid").filter(|v| !v.is_null_or_undefined()) else {
        rv.set_null();
        return;
    };
    let Some(doc) =
        get_prop(tc, el, "ownerDocument").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set_null();
        return;
    };
    let doc_el = get_prop(tc, doc, "documentElement");
    let doc_body = get_prop(tc, doc, "body");
    if doc_el.is_some_and(|d| el.strict_equals(d)) || doc_body.is_some_and(|b| el.strict_equals(b))
    {
        rv.set_null();
        return;
    }
    let tag_self = get_prop(tc, el, "tagName")
        .map(|v| v.to_rust_string_lossy(tc).to_ascii_uppercase())
        .unwrap_or_default();
    if tag_self == "HTML" || tag_self == "BODY" {
        rv.set_null();
        return;
    }
    let read_disp_pos = |sc: &mut v8::PinScope<'_, '_>, nid: i32| -> Option<(String, String)> {
        if let Some((d, p)) = crate::dom_host::with_dom_host(sc, |h| {
            (
                h.computed_style_prop(nid, "display|style_only"),
                h.computed_style_prop(nid, "position|style_only"),
            )
        }) {
            return (!d.is_empty() || !p.is_empty()).then_some((d, p));
        }
        let st = dom_raw_parse_obj(sc, global, "computed_style", &nid.to_string())?;
        let d = get_prop(sc, st, "display")
            .map(|v| v.to_rust_string_lossy(sc))
            .unwrap_or_default();
        let p = get_prop(sc, st, "position")
            .map(|v| v.to_rust_string_lossy(sc))
            .unwrap_or_default();
        Some((d, p))
    };
    let self_nid = nid_v.int32_value(tc).unwrap_or(0);
    if let Some((disp, pos)) = read_disp_pos(tc, self_nid) {
        if disp == "none" || pos == "fixed" {
            rv.set_null();
            return;
        }
    }
    let mut cur =
        get_prop(tc, el, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    while let Some(p) = cur {
        if get_prop(tc, p, "nodeType").and_then(|v| v.int32_value(tc)) != Some(1) {
            rv.set_null();
            return;
        }
        if doc_body.is_some_and(|b| p.strict_equals(b)) {
            rv.set(p.into());
            return;
        }
        let pnid = get_prop(tc, p, "_nid")
            .and_then(|v| v.int32_value(tc))
            .unwrap_or(0);
        let dp = read_disp_pos(tc, pnid);
        if dp.as_ref().is_some_and(|(d, _)| d == "none") {
            rv.set_null();
            return;
        }
        let pt = get_prop(tc, p, "tagName")
            .map(|v| v.to_rust_string_lossy(tc).to_ascii_uppercase())
            .unwrap_or_default();
        if matches!(pt.as_str(), "TD" | "TH" | "TABLE") {
            rv.set(p.into());
            return;
        }
        if dp
            .as_ref()
            .is_some_and(|(_, pos)| !pos.is_empty() && pos != "static")
        {
            rv.set(p.into());
            return;
        }
        cur = get_prop(tc, p, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    rv.set_null();
}

pub fn install_font_presence(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 1);
    if let Some(ops) = get_prop(scope, global, "Deno")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "core"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "ops"))
    {
        state.set_index(scope, 0, ops);
    }
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let defs: &[(&str, RawCb, i32)] = &[
        ("_installedFontFactor", cb_installed_font_factor, 1),
        ("_ditingFontBox", cb_font_box, 1),
        ("_ditingIframeDoc", cb_iframe_doc, 1),
        ("_ditingIframeViewport", cb_iframe_viewport, 1),
        ("_ditingLayoutBox", cb_layout_box, 1),
        ("_ditingInlinePx", cb_inline_px, 3),
        ("_ditingLocalBox", cb_local_box, 1),
        ("_ditingDisplayNone", cb_display_none, 1),
        ("_ditingOffsetParent", cb_offset_parent, 1),
    ];
    for &(name, cb, len) in defs {
        let f = mk_fn(scope, cb, name, len, slot_v);
        install_hidden_val(scope, global, name, f.into());
    }
}
