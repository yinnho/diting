//! Native `TextMetrics`, `FontMetricsHost` bridge, and Canvas 2D text
//! measurement & rasterization (`measureText`, `fillText`, `strokeText`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;
use v8::{FunctionCallbackArguments, Local, PropertyAttribute};

use super::canvas_font::PRIV_C2D_FONT;
use super::canvas2d_blit::{
    TM_PACKED_FIELD_COUNT, r4, tm_compute_metric, tm_pack_meta, tm_read_packed_meta,
};
use super::canvas2d_clip::C2dClip;
use super::canvas2d_draw::{c2d_state, js_round};
use super::canvas2d_elem::get_ops_obj;
use super::canvas2d_fast_api::{get_istr, read_color_prop_cached, read_f64_istr};
use super::canvas2d_raster::{
    BlendStyle, CachedC2dFont, c2d_ab_of, c2d_blit_rgba_tile, c2d_blit_rgba_u8_tile, c2d_id_of,
    mark_c2d_dirty_native, with_c2d_native, with_c2d_native_mut,
};
use crate::webidl::core::value_families::{build_iface, seal_iface};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::media::audio_nodes::def_acc_on;

/// Request passed from `CanvasRenderingContext2D.prototype.measureText` to Layer 2's
/// pure-Rust font metrics engine (`diting_js::font_metrics`).
pub struct FontMeasureReq<'a> {
    pub fams: &'a [(&'a str, bool)],
    pub px: f64,
    pub weight: i32,
    pub weight_num: bool,
    pub italic_tok: bool,
    pub bold_tok: bool,
    pub small_caps: bool,
    pub text_utf16: &'a [u16],
    pub installed_factor: &'a mut dyn FnMut(&str) -> Option<f64>,
}

/// Output from Layer 2's pure-Rust font metrics engine.
#[derive(Clone, Copy)]
pub struct FontMeasureOut {
    pub width: f64,
    pub vmet: Option<[i32; 2]>,
}

/// Process-static font metrics host registered by `diting_js`.
#[derive(Clone, Copy)]
pub struct FontMetricsHost {
    pub measure: fn(&mut FontMeasureReq<'_>) -> FontMeasureOut,
}

static FONT_METRICS_HOST: OnceLock<FontMetricsHost> = OnceLock::new();

pub fn register_font_metrics_host(host: FontMetricsHost) {
    let _ = FONT_METRICS_HOST.set(host);
}

#[rustfmt::skip]
const TM_KEYS: [&str; 10] = [
    "width", "actualBoundingBoxLeft", "actualBoundingBoxRight", "fontBoundingBoxAscent",
    "fontBoundingBoxDescent", "actualBoundingBoxAscent", "actualBoundingBoxDescent",
    "hangingBaseline", "alphabeticBaseline", "ideographicBaseline",
];

crate::webidl::core::v8_util::ext_refs!(=>
    cb_tm_get, cb_c2d_measure_text, cb_c2d_fill_text, cb_c2d_stroke_text,
);

use crate::webidl::core::convert::throw_type_error as throw_type_err;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_obj, istr, priv_get_obj, priv_get_val, priv_set, prop_arr,
    prop_bool, prop_f64, prop_i32, prop_obj, prop_str_lossy, webidl_cb,
};

const PRIV_C2D_TM: &[u8] = b"diting#c2d_tm";
const PRIV_TM_PROTO: &[u8] = b"diting#tm_proto";
const PRIV_TM_ALLOC: &[u8] = b"diting#tm_alloc";

struct CachedGlyphTile {
    tw: i32,
    th: i32,
    tbl: f64,
    rgba: Vec<u8>,
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
struct GlyphTileStyle {
    font_size: i32,
    bold: bool,
    mono: bool,
    rgba: [u8; 4],
}

type MeasureCacheVal = (f64, Option<[i32; 2]>);

struct CanvasTextCaches {
    measure: HashMap<u64, HashMap<String, MeasureCacheVal>>,
    measure_len: usize,
    installed_factors: HashMap<&'static str, HashMap<String, Option<f64>>>,
    installed_factors_len: usize,
    tiles: HashMap<GlyphTileStyle, HashMap<String, CachedGlyphTile>>,
    tile_count: usize,
    tile_bytes: usize,
}

impl CanvasTextCaches {
    fn new() -> Self {
        Self {
            measure: HashMap::new(),
            measure_len: 0,
            installed_factors: HashMap::new(),
            installed_factors_len: 0,
            tiles: HashMap::new(),
            tile_count: 0,
            tile_bytes: 0,
        }
    }
}

#[inline]
fn read_ascii_prop_or<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &[u8],
    buf: &'a mut [u8; 32],
    default: &'static str,
) -> &'a str {
    let Some(v) = get_istr(scope, obj, key) else {
        return default;
    };
    if let Ok(s) = Local::<v8::String>::try_from(v)
        && let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, buf)
    {
        return ascii;
    }
    default
}

thread_local! {
    static TEXT_CACHES: RefCell<CanvasTextCaches> = RefCell::new(CanvasTextCaches::new());
}

const MAX_MEASURE_CACHE: usize = 512;
const MAX_GLYPH_TILES: usize = 512;
const MAX_GLYPH_TILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_SINGLE_GLYPH_TILE_BYTES: usize = 65_536;

#[inline]
fn hash_cached_font(
    px: f64,
    fams: &[(String, bool)],
    weight: i32,
    weight_num: bool,
    italic: bool,
    bold: bool,
    small_caps: bool,
) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ px.to_bits();
    let flags = (weight as u64)
        ^ (u64::from(weight_num) << 33)
        ^ (u64::from(italic) << 34)
        ^ (u64::from(bold) << 35)
        ^ (u64::from(small_caps) << 36);
    h = (h ^ flags).wrapping_mul(0x0100_0000_01b3);
    for (name, quoted) in fams {
        for &b in name.as_bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        h = (h ^ (u64::from(*quoted) | 0x80)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

pub(crate) fn unpack_font_slot(
    scope: &mut v8::PinScope<'_, '_>,
    raw_input: String,
    sp: Local<'_, v8::Object>,
) -> CachedC2dFont {
    let serial = prop_str_lossy(scope, sp, "serial").unwrap_or_else(|| "10px sans-serif".into());
    let px = prop_f64(scope, sp, "px").unwrap_or(10.0);
    let weight = prop_i32(scope, sp, "weight").unwrap_or(0);
    let weight_num = prop_bool(scope, sp, "weightNum");
    let italic = prop_bool(scope, sp, "italic");
    let small_caps = prop_bool(scope, sp, "smallCaps");
    let mut fams = Vec::new();
    let mut fl_joined = String::new();
    if let Some(fa) = prop_arr(scope, sp, "fams") {
        for i in 0..fa.length() {
            if let Some(fo) = idx_obj(scope, fa, i) {
                let n = prop_str_lossy(scope, fo, "n").unwrap_or_default();
                let q = prop_bool(scope, fo, "q");
                if !fl_joined.is_empty() {
                    fl_joined.push(' ');
                }
                fl_joined.push_str(&n);
                fams.push((n, q));
            }
        }
    }
    let fl_lc = fl_joined.to_ascii_lowercase();
    let fam_class = family_ratio_class(&fl_lc);
    let bold = weight >= 600;
    let raster_size = parse_px_size(&serial);
    let raster_bold = bold
        || serial.contains("bold")
        || serial.contains("600")
        || serial.contains("700")
        || serial.contains("800")
        || serial.contains("900");
    let sl = serial.to_ascii_lowercase();
    let raster_mono = sl.contains("mono") || sl.contains("courier") || sl.contains("consol");
    let sig = hash_cached_font(px, &fams, weight, weight_num, italic, bold, small_caps);
    CachedC2dFont {
        raw_input,
        serial,
        px,
        fam_class,
        fams,
        weight,
        weight_num,
        italic,
        bold,
        small_caps,
        raster_size,
        raster_bold,
        raster_mono,
        sig,
    }
}

pub(crate) fn cache_parsed_font_slot(
    scope: &mut v8::PinScope<'_, '_>,
    c2d_id: u64,
    raw_input: String,
    sp: Local<'_, v8::Object>,
) {
    let cf = std::rc::Rc::new(unpack_font_slot(scope, raw_input, sp));
    super::canvas2d_raster::c2d_font_lru_put(&cf);
    let _ = with_c2d_native_mut(c2d_id, |ns| ns.font = Some(cf));
}

#[inline]
fn font_platform_cached(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    c2d_id: u64,
) -> &'static str {
    if let Some(Some(p)) = with_c2d_native(c2d_id, |ns| ns.font_platform) {
        return p;
    }
    let raw = call_global(scope, global, "__ditingPlatformFromUA", &[])
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let plat: &'static str = match raw.as_str() {
        "Win32" => "win",
        "MacIntel" | "iPhone" => "mac",
        _ => "linux",
    };
    let _ = with_c2d_native_mut(c2d_id, |ns| ns.font_platform = Some(plat));
    plat
}

fn is_js_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

fn has_descender_char(s: &str) -> bool {
    s.bytes().any(|b| {
        matches!(
            b,
            b'g' | b'j'
                | b'p'
                | b'q'
                | b'y'
                | b','
                | b';'
                | b'('
                | b')'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'|'
        )
    })
}

webidl_cb!(fn cb_tm_get(scope, args, mut rv) {
    let Some(idx) = args.data().uint32_value(scope) else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    let this = args.this();
    if let Some(bits) = tm_read_packed_meta(this) {
        let Some(w_val) = this
            .get_internal_field(scope, 1)
            .and_then(|d| Local::<v8::Value>::try_from(d).ok())
        else {
            throw_type_err(scope, "Illegal invocation");
            return;
        };
        if idx == 0 {
            rv.set(w_val);
            return;
        }
        let width = w_val.number_value(scope).unwrap_or(0.0);
        let size = this
            .get_internal_field(scope, 2)
            .and_then(|d| Local::<v8::Value>::try_from(d).ok())
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        rv.set_double(tm_compute_metric(bits, idx, width, size));
        return;
    }
    let this_val: Local<v8::Value> = this.into();
    let Some(val) = priv_get_val(scope, this_val, PRIV_C2D_TM) else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
        let bs = ab.get_backing_store();
        let off = (idx as usize) * 8;
        if off + 8 <= bs.len() {
            let v = f64::from_ne_bytes([
                bs[off].get(),
                bs[off + 1].get(),
                bs[off + 2].get(),
                bs[off + 3].get(),
                bs[off + 4].get(),
                bs[off + 5].get(),
                bs[off + 6].get(),
                bs[off + 7].get(),
            ]);
            rv.set_double(v);
            return;
        }
    }
    if let Some(arr) = as_arr(val)
        && let Some(item) = arr.get_index(scope, idx)
    {
        rv.set(item);
        return;
    }
    throw_type_err(scope, "Illegal invocation");
});

#[allow(clippy::too_many_arguments)]
pub(crate) fn mint_text_metrics<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    width: f64,
    size: f64,
    family_class: &str,
    text: &str,
    baseline: &str,
    align: &str,
    vmet: Option<[i32; 2]>,
) -> Option<Local<'s, v8::Object>> {
    let tm_proto: Local<v8::Value> = priv_get_obj(scope, global, PRIV_TM_PROTO)
        .map(Into::into)
        .or_else(|| {
            let p = prop_obj(scope, global, "TextMetrics")
                .and_then(|c| get_prop(scope, c, "prototype"))?;
            if let Some(po) = as_obj(p) {
                priv_set(scope, global, PRIV_TM_PROTO, po.into());
            }
            Some(p)
        })?;
    let ink = size > 0.0 && text.chars().any(|c| !is_js_ws(c));
    if let Some(packed_f0) = tm_pack_meta(
        family_class,
        baseline,
        align,
        ink,
        ink && has_descender_char(text),
        vmet,
    ) {
        let alloc = priv_get_obj(scope, global, PRIV_TM_ALLOC)
            .and_then(as_fn)
            .or_else(|| {
                let tmpl = v8::FunctionTemplate::builder_raw(crate::dom_wrapper::cb_dom_alloc)
                    .build(scope);
                tmpl.instance_template(scope)
                    .set_internal_field_count(TM_PACKED_FIELD_COUNT);
                let f = tmpl.get_function(scope)?;
                let pk = istr(scope, b"prototype");
                let _ = f.set(scope, pk.into(), tm_proto);
                priv_set(scope, global, PRIV_TM_ALLOC, f.into());
                Some(f)
            });
        if let Some(f) = alloc
            && let Some(o) = f.new_instance(scope, &[])
        {
            o.set_aligned_pointer_in_internal_field(
                0,
                packed_f0 as *const std::ffi::c_void,
                crate::dom_wrapper::DOM_PTR_TAG,
            );
            let wv: Local<v8::Value> = v8::Number::new(scope, width + 0.0).into();
            let sv: Local<v8::Value> = v8::Number::new(scope, size).into();
            o.set_internal_field(1, wv.into());
            o.set_internal_field(2, sv.into());
            return Some(o);
        }
    }
    let o = v8::Object::with_prototype_and_properties(scope, tm_proto, &[], &[]);

    let (r0, r1) = match family_class {
        "mono" => (0.928, 0.236),
        "times" => (0.891, 0.216),
        _ => (0.905, 0.212),
    };
    let (a, d) = if let Some([va, vd]) = vmet {
        (va as f64, vd as f64)
    } else {
        (js_round(size * r0), js_round(size * r1))
    };
    let hang = 0.8 * a;
    let shift = match baseline {
        "top" => 0.77539 * size,
        "hanging" => hang,
        "middle" => 0.77539 * size / 2.0 - (d + 0.03711 * size) / 2.0,
        "alphabetic" => 0.0,
        "ideographic" => -d,
        "bottom" => -(d + 0.03711 * size),
        _ => 0.0,
    };
    let base = match align {
        "center" => width / 2.0,
        "right" | "end" => width,
        _ => 0.0,
    };
    let lsb = 0.08008 * size;
    let rsb = 0.03711 * size;
    let desc = if has_descender_char(text) {
        0.21045 * size
    } else {
        0.01172 * size
    };

    let vals = [
        width + 0.0,
        if ink { r4(base - lsb) } else { 0.0 },
        if ink { r4(width - base - rsb) } else { 0.0 },
        r4(a - shift),
        r4(d + shift),
        if ink { r4(0.71582 * size - shift) } else { 0.0 },
        if ink { r4(desc + shift) } else { 0.0 },
        if size > 0.0 { r4(hang - shift) } else { 0.0 },
        r4(-shift),
        if size > 0.0 { r4(-d - shift) } else { 0.0 },
    ];
    let ab = v8::ArrayBuffer::new(scope, 80);
    {
        let bs = ab.get_backing_store();
        for (i, &n) in vals.iter().enumerate() {
            let bytes = n.to_ne_bytes();
            let off = i * 8;
            for (k, &b) in bytes.iter().enumerate() {
                bs[off + k].set(b);
            }
        }
    }
    priv_set(scope, o, PRIV_C2D_TM, ab.into());
    Some(o)
}

fn family_ratio_class(fl_lc: &str) -> &'static str {
    if fl_lc.contains("mono")
        || fl_lc.contains("courier")
        || fl_lc.contains("menlo")
        || fl_lc.contains("consolas")
    {
        "mono"
    } else if !fl_lc.contains("sans")
        && (fl_lc.contains("times") || fl_lc.contains("georgia") || fl_lc.contains("serif"))
    {
        "times"
    } else {
        "arial"
    }
}

type ParsedFallbackFont = (f64, String, Vec<(String, bool)>, i32, bool, bool, bool);

fn parse_fallback_font_str(font_str: &str) -> ParsedFallbackFont {
    // Defensive fallback when `_dFontSlots` has no parsed spec for `this`.
    let bytes = font_str.as_bytes();
    let mut size_hit: Option<(usize, usize, f64, &str)> = None;
    let mut idx = 0;
    while idx < bytes.len() {
        let boundary = idx == 0 || bytes[idx - 1].is_ascii_whitespace();
        if boundary && (bytes[idx].is_ascii_digit() || bytes[idx] == b'.') {
            let start = idx;
            let mut j = idx;
            let mut has_d = false;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                has_d = true;
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'.' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    has_d = true;
                    j += 1;
                }
            }
            if has_d {
                let ustart = j;
                while j < bytes.len() && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'%') {
                    j += 1;
                }
                let unit = &font_str[ustart..j];
                let word_end =
                    j == bytes.len() || !(bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_');
                let ul = unit.to_ascii_lowercase();
                if word_end
                    && matches!(ul.as_str(), "px" | "pt" | "em" | "rem" | "%")
                    && let Ok(num) = font_str[start..ustart].parse::<f64>()
                {
                    let unit_static = match ul.as_str() {
                        "px" => "px",
                        "pt" => "pt",
                        "em" => "em",
                        "rem" => "rem",
                        _ => "%",
                    };
                    size_hit = Some((start, j, num, unit_static));
                    break;
                }
            }
        }
        idx += 1;
    }

    let mut pre_part = String::new();
    let mut fam_part = font_str.to_string();
    let mut px = 10.0;
    if let Some((s_idx, e_idx, num, unit)) = size_hit {
        pre_part = font_str[..s_idx].to_string();
        let mut tail = font_str[e_idx..].trim_start();
        if let Some(after_slash) = tail.strip_prefix('/') {
            let t2 = after_slash.trim_start();
            let mut k = 0;
            let tb = t2.as_bytes();
            while k < tb.len() && (tb[k].is_ascii_digit() || tb[k] == b'.') {
                k += 1;
            }
            let u0 = k;
            while k < tb.len() && (tb[k].is_ascii_alphabetic() || tb[k] == b'%') {
                k += 1;
            }
            let u_lc = t2[u0..k].to_ascii_lowercase();
            let rest = if matches!(u_lc.as_str(), "px" | "pt" | "em" | "rem" | "%") {
                &t2[k..]
            } else {
                &t2[u0..]
            };
            tail = rest.trim_start();
        }
        fam_part = tail.trim().to_string();
        px = match unit {
            "px" => num,
            "pt" => num * (4.0 / 3.0),
            "em" | "rem" => num * 16.0,
            _ => 10.0,
        };
    }

    let fams: Vec<(String, bool)> = fam_part
        .split(',')
        .map(|tok| {
            let raw = tok.trim();
            let unq = raw
                .strip_prefix('"')
                .or_else(|| raw.strip_prefix('\''))
                .unwrap_or(raw);
            let unq = unq
                .strip_suffix('"')
                .or_else(|| unq.strip_suffix('\''))
                .unwrap_or(unq);
            let quoted =
                !raw.is_empty() && !unq.is_empty() && raw.as_bytes()[0] != unq.as_bytes()[0];
            (unq.to_string(), quoted)
        })
        .collect();

    let pre_l = pre_part.to_ascii_lowercase();
    let words: Vec<&str> = pre_l.split_whitespace().collect();
    let small_caps = words.contains(&"small-caps");
    let mut wv = 0;
    for w in &words {
        if w.len() == 3
            && w.bytes().all(|b| b.is_ascii_digit())
            && let Ok(n) = w.parse::<i32>()
        {
            wv = n;
            break;
        }
    }
    let ital_tok = words.contains(&"italic") || words.contains(&"oblique");
    let bold_tok =
        words.contains(&"bold") || words.contains(&"bolder") || (!small_caps && wv >= 600);
    (
        px,
        fam_part,
        fams,
        wv,
        wv > 0,
        ital_tok,
        bold_tok || (small_caps && (words.contains(&"bold") || words.contains(&"bolder"))),
    )
}

fn resolve_fallback_cached_font(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    c2d_id: u64,
) -> std::rc::Rc<CachedC2dFont> {
    if let Some(sp) = priv_get_obj(scope, this, PRIV_C2D_FONT) {
        let cf = std::rc::Rc::new(unpack_font_slot(scope, String::new(), sp));
        let _ = with_c2d_native_mut(c2d_id, |ns| ns.font = Some(std::rc::Rc::clone(&cf)));
        return cf;
    }
    let font_s = prop_str_lossy(scope, this, "font").unwrap_or_default();
    let (px, fam_part, fams, weight, weight_num, italic, bold) = parse_fallback_font_str(&font_s);
    let small_caps = font_s
        .to_ascii_lowercase()
        .split_whitespace()
        .any(|w| w == "small-caps");
    let fam_class = family_ratio_class(&fam_part.to_lowercase());
    let raster_size = parse_px_size(&font_s);
    let fl = font_s.to_ascii_lowercase();
    let raster_bold = bold
        || font_s.contains("bold")
        || font_s.contains("600")
        || font_s.contains("700")
        || font_s.contains("800")
        || font_s.contains("900");
    let raster_mono = fl.contains("mono") || fl.contains("courier") || fl.contains("consol");
    let sig = hash_cached_font(px, &fams, weight, weight_num, italic, bold, small_caps);
    let serial = if font_s.is_empty() {
        "10px sans-serif".to_string()
    } else {
        font_s
    };
    std::rc::Rc::new(CachedC2dFont {
        raw_input: String::new(),
        serial,
        px,
        fam_class,
        fams,
        weight,
        weight_num,
        italic,
        bold,
        small_caps,
        raster_size,
        raster_bold,
        raster_mono,
        sig,
    })
}

webidl_cb!(pub(crate) fn cb_c2d_measure_text(scope, args, mut rv) -> Option<()> {
    if args.length() < 1 {
        throw_type_err(
            scope,
            "Failed to execute 'measureText' on 'CanvasRenderingContext2D': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let t_v8 = args.get(0).to_string(scope)?;
    let utf16_len = t_v8.length();
    let mut ascii_buf = [0u8; 128];
    let mut owned_utf16: Vec<u16> = Vec::new();
    let owned_str;
    let text_is_ascii: bool;
    let text_str: &str =
        if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, t_v8, &mut ascii_buf) {
            text_is_ascii = true;
            ascii
        } else {
            text_is_ascii = false;
            owned_utf16.resize(utf16_len, 0);
            t_v8.write_v2(scope, 0, &mut owned_utf16, v8::WriteFlags::empty());
            owned_str = String::from_utf16_lossy(&owned_utf16);
            owned_str.as_str()
        };

    let c2d_id = c2d_id_of(scope, this).unwrap_or(0);
    let mut fallback_font: Option<std::rc::Rc<CachedC2dFont>> = None;
    let native_meta = with_c2d_native(c2d_id, |ns| {
        (
            ns.font.as_ref().map(|f| (f.px, f.fam_class, f.sig)),
            ns.text_baseline,
            ns.text_align,
            ns.font_platform,
        )
    });
    let (px, fam_class, font_sig) = if let Some((Some(meta), _, _, _)) = native_meta {
        meta
    } else {
        let cf = resolve_fallback_cached_font(scope, this, c2d_id);
        let meta = (cf.px, cf.fam_class, cf.sig);
        fallback_font = Some(cf);
        meta
    };

    let mut bl_buf = [0u8; 32];
    let mut al_buf = [0u8; 32];
    let (baseline, align, cached_plat) = if let Some((_, bl, al, plat)) = native_meta {
        (bl, al, plat)
    } else {
        (
            read_ascii_prop_or(scope, this, b"textBaseline", &mut bl_buf, "alphabetic"),
            read_ascii_prop_or(scope, this, b"textAlign", &mut al_buf, "start"),
            None,
        )
    };

    let zero = px <= 0.0;
    let (w, vmet) = if zero {
        (0.0, None)
    } else if let Some(host) = FONT_METRICS_HOST.get() {
        let plat = cached_plat.unwrap_or_else(|| font_platform_cached(scope, global, c2d_id));
        let plat_mix = match plat.as_bytes().first().copied().unwrap_or(0) {
            b'w' => 1u64,
            b'm' => 2u64,
            _ => 3u64,
        };
        let cache_sig = font_sig ^ (plat_mix.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let hit = if text_str.len() <= 96 {
            TEXT_CACHES.with(|tc| {
                tc.borrow()
                    .measure
                    .get(&cache_sig)
                    .and_then(|m| m.get(text_str))
                    .copied()
            })
        } else {
            None
        };
        if let Some(res) = hit {
            res
        } else {
            let cached_font = match fallback_font {
                Some(cf) => cf,
                None => with_c2d_native(c2d_id, |ns| ns.font.clone())
                    .flatten()
                    .unwrap_or_else(|| resolve_fallback_cached_font(scope, this, c2d_id)),
            };
            let fam_refs: Vec<(&str, bool)> = cached_font
                .fams
                .iter()
                .map(|(s, q)| (s.as_str(), *q))
                .collect();
            let mut stack_utf16 = [0u16; 128];
            let text_utf16: &[u16] = if text_is_ascii {
                for (dst, &b) in stack_utf16.iter_mut().zip(text_str.as_bytes()) {
                    *dst = u16::from(b);
                }
                &stack_utf16[..text_str.len()]
            } else {
                &owned_utf16
            };
            let mut factor_cb = |name: &str| -> Option<f64> {
                let cached = TEXT_CACHES.with(|tc| {
                    tc.borrow()
                        .installed_factors
                        .get(plat)
                        .and_then(|m| m.get(name))
                        .copied()
                });
                if let Some(v) = cached {
                    return v;
                }
                let nv = v8_str(scope, name);
                let val = call_global(scope, global, "_installedFontFactor", &[nv.into()])
                    .filter(|v| !v.is_null_or_undefined())
                    .and_then(|v| v.number_value(scope));
                TEXT_CACHES.with(|tc| {
                    let mut guard = tc.borrow_mut();
                    if guard.installed_factors_len < 256 {
                        let entry = guard.installed_factors.entry(plat).or_default();
                        if entry.insert(name.to_string(), val).is_none() {
                            guard.installed_factors_len += 1;
                        }
                    }
                });
                val
            };
            let out = (host.measure)(&mut FontMeasureReq {
                fams: &fam_refs,
                px,
                weight: cached_font.weight,
                weight_num: cached_font.weight_num,
                italic_tok: cached_font.italic,
                bold_tok: cached_font.bold,
                small_caps: cached_font.small_caps,
                text_utf16,
                installed_factor: &mut factor_cb,
            });
            let res = (out.width, out.vmet);
            if text_str.len() <= 96 {
                TEXT_CACHES.with(|tc| {
                    let mut guard = tc.borrow_mut();
                    if guard.measure_len >= MAX_MEASURE_CACHE {
                        guard.measure.clear();
                        guard.measure_len = 0;
                    }
                    let entry = guard.measure.entry(cache_sig).or_default();
                    if entry.insert(text_str.to_string(), res).is_none() {
                        guard.measure_len += 1;
                    }
                });
            }
            res
        }
    } else {
        let scale = (js_round(px / 10.0) as i32).max(1) as f64;
        (
            js_round(utf16_len as f64 * 6.0 * scale * 100.0) / 100.0,
            None,
        )
    };

    if let Some(tm) = mint_text_metrics(
        scope,
        global,
        if zero { 0.0 } else { w },
        if zero { 0.0 } else { px },
        fam_class,
        text_str,
        baseline,
        align,
        vmet,
    ) {
        rv.set(tm.into());
    }
});

fn parse_px_size(font_s: &str) -> i32 {
    let b = font_s.as_bytes();
    for i in 0..b.len() {
        if b[i].is_ascii_digit() {
            let mut j = i;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j < b.len() && b[j] == b'.' {
                j += 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
            }
            if font_s[j..].starts_with("px")
                && let Ok(v) = font_s[i..j].parse::<f64>()
            {
                return js_round(v) as i32;
            }
        }
    }
    10
}

/// Zero-`CallbackScope` single-borrow fast path for `fillText`/`strokeText` when
/// the swash glyph tile is already in `TEXT_CACHES` and the canvas is CPU-backed.
#[inline]
pub(super) fn try_fast_fill_text_native(c2d_id: u64, str_s: &str, x: f64, y: f64) -> bool {
    if str_s.is_empty() || !x.is_finite() || !y.is_finite() {
        return true;
    }
    if str_s.len() > 96 {
        return false;
    }
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.clip.is_empty() || ns.w <= 0 || ns.h <= 0 || ns.global_alpha <= 0.0 {
            return true;
        }
        if ns.fill_rgba.is_some_and(|c| c[3] == 0) {
            return true;
        }
        if ns.gpu_active || !ns.global_composite_default {
            return false;
        }
        let (Some(rgba), Some(store)) = (ns.fill_rgba, ns.backing_store.as_deref()) else {
            return false;
        };
        let (font_size, bold, mono) = ns.font.as_ref().map_or((10, false, false), |f| {
            (f.raster_size, f.raster_bold, f.raster_mono)
        });
        let tile_style = GlyphTileStyle {
            font_size,
            bold,
            mono,
            rgba,
        };
        let hit_and_wrote = TEXT_CACHES.with(|tc| {
            let guard = tc.borrow();
            let ct = guard.tiles.get(&tile_style)?.get(str_s)?;
            if ct.tw <= 0 || ct.th <= 0 {
                return Some(None);
            }
            let top = match ns.text_baseline {
                "top" | "hanging" => y,
                "middle" => y - ct.th as f64 / 2.0,
                "bottom" | "ideographic" => y - ct.th as f64,
                _ => y - ct.tbl,
            };
            let left = match ns.text_align {
                "center" => x - ct.tw as f64 / 2.0,
                "right" | "end" => x - ct.tw as f64,
                _ => x,
            };
            let x0 = js_round(left) as i64;
            let y0 = js_round(top) as i64;
            let wrote = c2d_blit_rgba_u8_tile(
                store,
                &ns.clip,
                ns.w,
                ns.h,
                &ct.rgba,
                ct.tw,
                ct.th,
                x0,
                y0,
                ns.global_alpha,
            );
            Some(wrote.then_some((y0 as i32, (y0 + i64::from(ct.th)) as i32)))
        });
        match hit_and_wrote {
            Some(Some((dy0, dy1))) => {
                ns.bump_dirty_rows(dy0, dy1);
                true
            }
            Some(None) => true,
            None => false,
        }
    })
    .unwrap_or(false)
}

pub(super) fn fill_text_core(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    text_val: Local<'_, v8::Value>,
    x: f64,
    y: f64,
) {
    let Some(t_v8) = text_val.to_string(scope) else {
        return;
    };
    let mut text_buf = [0u8; 128];
    let owned_str;
    let str_s: &str =
        if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, t_v8, &mut text_buf) {
            ascii
        } else {
            owned_str = t_v8.to_rust_string_lossy(scope);
            owned_str.as_str()
        };
    if str_s.is_empty() {
        return;
    }
    let c2d_id = c2d_id_of(scope, this).unwrap_or(0);
    if c2d_id == 0 && !super::canvas_api::check_ctx_receiver(scope, this) {
        return;
    }
    if c2d_id != 0 && try_fast_fill_text_native(c2d_id, str_s, x, y) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(st) = c2d_state(scope, global, this) else {
        return;
    };
    let (w, h, clip, native_ga, native_bl, native_al) = with_c2d_native(c2d_id, |ns| {
        (
            ns.w,
            ns.h,
            ns.clip.clone(),
            Some(ns.global_alpha),
            Some(ns.text_baseline),
            Some(ns.text_align),
        )
    })
    .unwrap_or_else(|| {
        (
            prop_i32(scope, st, "w").unwrap_or(300),
            prop_i32(scope, st, "h").unwrap_or(150),
            C2dClip::None,
            None,
            None,
            None,
        )
    });
    if clip.is_empty() || w <= 0 || h <= 0 {
        return;
    }
    let [r, g, b, a] = read_color_prop_cached(scope, this, b"fillStyle", c2d_id, true);
    let g_alpha = native_ga.unwrap_or_else(|| read_f64_istr(scope, this, b"globalAlpha", 1.0));
    if a == 0 || g_alpha <= 0.0 {
        return;
    }
    let (font_size, is_bold, is_mono) = if let Some(Some((fs, bd, mn))) =
        with_c2d_native(c2d_id, |ns| {
            ns.font
                .as_ref()
                .map(|f| (f.raster_size, f.raster_bold, f.raster_mono))
        }) {
        (fs, bd, mn)
    } else {
        let font_s = prop_str_lossy(scope, this, "font").unwrap_or_default();
        let fs = parse_px_size(&font_s);
        let bd = font_s.contains("bold")
            || font_s.contains("600")
            || font_s.contains("700")
            || font_s.contains("800")
            || font_s.contains("900");
        let fl = font_s.to_ascii_lowercase();
        let mn = fl.contains("mono") || fl.contains("courier") || fl.contains("consol");
        (fs, bd, mn)
    };
    let Some(ab) = c2d_ab_of(scope, this, st) else {
        return;
    };

    // Fast path: blit cached swash glyph tile directly in Rust (zero V8 FFI/allocs).
    let cacheable = str_s.len() <= 96;
    let tile_style = GlyphTileStyle {
        font_size,
        bold: is_bold,
        mono: is_mono,
        rgba: [r, g, b, a],
    };
    if cacheable {
        let cached_dims = TEXT_CACHES.with(|tc| {
            tc.borrow()
                .tiles
                .get(&tile_style)
                .and_then(|m| m.get(str_s))
                .map(|ct| (ct.tw, ct.th, ct.tbl))
        });
        if let Some((tw, th, tbl)) = cached_dims {
            if tw > 0 && th > 0 {
                let mut bl_buf = [0u8; 32];
                let bl = native_bl.unwrap_or_else(|| {
                    read_ascii_prop_or(scope, this, b"textBaseline", &mut bl_buf, "alphabetic")
                });
                let top = match bl {
                    "top" | "hanging" => y,
                    "middle" => y - th as f64 / 2.0,
                    "bottom" | "ideographic" => y - th as f64,
                    _ => y - tbl,
                };
                let mut al_buf = [0u8; 32];
                let al = native_al.unwrap_or_else(|| {
                    read_ascii_prop_or(scope, this, b"textAlign", &mut al_buf, "start")
                });
                let left = match al {
                    "center" => x - tw as f64 / 2.0,
                    "right" | "end" => x - tw as f64,
                    _ => x,
                };
                let x0 = js_round(left) as i64;
                let y0 = js_round(top) as i64;
                let is_gpu = with_c2d_native(c2d_id, |ns| ns.gpu_active).unwrap_or(false);
                if is_gpu {
                    let gpu_rgba = TEXT_CACHES.with(|tc| {
                        tc.borrow()
                            .tiles
                            .get(&tile_style)
                            .and_then(|m| m.get(str_s))
                            .map(|ct| ct.rgba.clone())
                    });
                    if let Some(rgba) = gpu_rgba
                        && super::canvas2d_gpu::try_gpu_blit_rgba_u8(
                            scope, this, st, x0, y0, tw, th, g_alpha, &rgba,
                        )
                    {
                        return;
                    }
                }
                super::canvas2d_gpu::ensure_cpu_synced(scope, st);
                let store = ab.get_backing_store();
                let wrote = TEXT_CACHES.with(|tc| {
                    let guard = tc.borrow();
                    guard
                        .tiles
                        .get(&tile_style)
                        .and_then(|m| m.get(str_s))
                        .is_some_and(|ct| {
                            c2d_blit_rgba_u8_tile(
                                &store, &clip, w, h, &ct.rgba, ct.tw, ct.th, x0, y0, g_alpha,
                            )
                        })
                });
                if wrote {
                    let _ = with_c2d_native_mut(c2d_id, |ns| {
                        ns.bump_dirty_rows(y0 as i32, (y0 + i64::from(th)) as i32);
                    });
                }
            }
            return;
        }
    }

    // Try real glyph raster via `_OPS.op_canvas_text` when screenshot feature is present.
    let ops_opt = get_ops_obj(scope, global);

    if let Some(ops) = ops_opt
        && get_prop(scope, ops, "op_canvas_text").is_some_and(|v| v.is_function())
    {
        let rgba_ab = v8::ArrayBuffer::new(scope, 4);
        {
            let bs = rgba_ab.get_backing_store();
            bs[0].set(r);
            bs[1].set(g);
            bs[2].set(b);
            bs[3].set(a);
        }
        let Some(rgba_u8) = v8::Uint8Array::new(scope, rgba_ab, 0, 4) else {
            return;
        };
        let fs_v = v8::Integer::new(scope, font_size);
        let bd_v = v8::Boolean::new(scope, is_bold);
        let mn_v = v8::Boolean::new(scope, is_mono);
        let tile_opt = {
            v8::tc_scope!(let tc, scope);
            call_method(
                tc,
                ops,
                "op_canvas_text",
                &[
                    t_v8.into(),
                    fs_v.into(),
                    bd_v.into(),
                    mn_v.into(),
                    rgba_u8.into(),
                ],
            )
            .filter(|_| !tc.has_caught())
            .and_then(as_obj)
        };
        if let Some(tile) = tile_opt {
            let tw = prop_i32(scope, tile, "width").unwrap_or(0);
            let th = prop_i32(scope, tile, "height").unwrap_or(0);
            let tbl = prop_f64(scope, tile, "baseline").unwrap_or(0.0);
            if tw > 0
                && th > 0
                && let Some(td_view) = get_prop(scope, tile, "data")
                    .and_then(|v| Local::<v8::ArrayBufferView>::try_from(v).ok())
                && let Some(td_ab) = td_view.buffer(scope)
            {
                let td_off = td_view.byte_offset();
                let td_len = td_view.byte_length();
                let td_store = td_ab.get_backing_store();
                let td_end = td_off.saturating_add(td_len).min(td_store.len());
                let td = &td_store[td_off.min(td_end)..td_end];
                if cacheable && td.len() <= MAX_SINGLE_GLYPH_TILE_BYTES {
                    let bytes: Vec<u8> = td.iter().map(std::cell::Cell::get).collect();
                    let blen = bytes.len();
                    TEXT_CACHES.with(|tc| {
                        let mut guard = tc.borrow_mut();
                        if guard.tile_count >= MAX_GLYPH_TILES
                            || guard.tile_bytes.saturating_add(blen) > MAX_GLYPH_TILE_BYTES
                        {
                            guard.tiles.clear();
                            guard.tile_count = 0;
                            guard.tile_bytes = 0;
                        }
                        let entry = guard.tiles.entry(tile_style).or_default();
                        if let Some(old) = entry.insert(
                            str_s.to_string(),
                            CachedGlyphTile {
                                tw,
                                th,
                                tbl,
                                rgba: bytes,
                            },
                        ) {
                            guard.tile_bytes = guard.tile_bytes.saturating_sub(old.rgba.len());
                        } else {
                            guard.tile_count += 1;
                        }
                        guard.tile_bytes += blen;
                    });
                }
                let mut bl_buf = [0u8; 32];
                let bl =
                    read_ascii_prop_or(scope, this, b"textBaseline", &mut bl_buf, "alphabetic");
                let top = match bl {
                    "top" | "hanging" => y,
                    "middle" => y - th as f64 / 2.0,
                    "bottom" | "ideographic" => y - th as f64,
                    _ => y - tbl,
                };
                let mut al_buf = [0u8; 32];
                let al = read_ascii_prop_or(scope, this, b"textAlign", &mut al_buf, "start");
                let left = match al {
                    "center" => x - tw as f64 / 2.0,
                    "right" | "end" => x - tw as f64,
                    _ => x,
                };
                let x0 = js_round(left) as i64;
                let y0 = js_round(top) as i64;
                if super::canvas2d_gpu::try_gpu_blit_rgba(
                    scope, this, st, x0, y0, tw, th, g_alpha, td,
                ) {
                    return;
                }
                super::canvas2d_gpu::ensure_cpu_synced(scope, st);
                let store = ab.get_backing_store();
                if c2d_blit_rgba_tile(&store, &clip, w, h, td, tw, th, x0, y0, g_alpha) {
                    let _ = with_c2d_native_mut(c2d_id, |ns| {
                        ns.bump_dirty_rows(y0 as i32, (y0 + i64::from(th)) as i32);
                    });
                }
            }
            return;
        }
    }

    if !x.is_finite() || !y.is_finite() {
        return;
    }
    // Persona-deterministic fallback glyph stamp when screenshot feature is absent
    let Some((cx0, cy0, cx1, cy1)) = clip.rect_bounds(w, h) else {
        return;
    };
    let scale = (js_round(font_size as f64 / 10.0) as i32).clamp(1, 256);
    let mut cx = js_round(x) as i64;
    let y_base = js_round(y) as i64;
    if y_base < 0 || y_base.saturating_sub(7 * (scale as i64)) >= h as i64 {
        return;
    }
    let units: Vec<u16> = str_s.encode_utf16().collect();
    let style = BlendStyle::new([r, g, b, a], g_alpha);
    super::canvas2d_gpu::ensure_cpu_synced(scope, st);
    let store = ab.get_backing_store();
    let cm = clip.mask_slice();
    let mut wrote = false;
    for code_u16 in units {
        if cx >= w as i64 {
            break;
        }
        if cx.saturating_add(6 * (scale as i64)) < 0 {
            cx = cx.saturating_add(6 * (scale as i64));
            continue;
        }
        let code = i32::from(code_u16);
        for row in 0..7 {
            for col in 0..5 {
                let iv1 = v8::Integer::new(scope, code * 100 + row * 10 + col);
                let iv2 = v8::Integer::new(scope, code * 200 + row * 7 + col);
                let r1 = call_global(scope, global, "_fpRand", &[iv1.into()])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let r2 = call_global(scope, global, "_fpRand", &[iv2.into()])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let on = (r1 > 0.45 && (1..6).contains(&row) && (1..4).contains(&col)) || r2 > 0.7;
                if on {
                    let bx = cx.saturating_add((col * scale) as i64);
                    let by = y_base
                        .saturating_sub((7 * scale) as i64)
                        .saturating_add((row * scale) as i64);
                    let sy_lo = (cy0 as i64).saturating_sub(by).clamp(0, scale as i64);
                    let sy_hi = (cy1 as i64).saturating_sub(by).clamp(0, scale as i64);
                    let sx_lo = (cx0 as i64).saturating_sub(bx).clamp(0, scale as i64);
                    let sx_hi = (cx1 as i64).saturating_sub(bx).clamp(0, scale as i64);
                    if sy_lo < sy_hi && sx_lo < sx_hi {
                        if let Some(mask) = cm {
                            for sy in sy_lo..sy_hi {
                                for sx in sx_lo..sx_hi {
                                    wrote = true;
                                    style.set_pixel_mask(
                                        &store,
                                        mask,
                                        w,
                                        h,
                                        bx.saturating_add(sx) as i32,
                                        by.saturating_add(sy) as i32,
                                    );
                                }
                            }
                        } else {
                            let x0_span = bx.saturating_add(sx_lo) as i32;
                            let x1_span = bx.saturating_add(sx_hi) as i32;
                            for sy in sy_lo..sy_hi {
                                if style.fill_span_unclipped(
                                    &store,
                                    w,
                                    h,
                                    by.saturating_add(sy) as i32,
                                    x0_span,
                                    x1_span,
                                ) {
                                    wrote = true;
                                }
                            }
                        }
                    }
                }
            }
        }
        cx = cx.saturating_add(6 * (scale as i64));
    }
    if wrote {
        mark_c2d_dirty_native(c2d_id);
    }
}

fn fill_text_impl(scope: &mut v8::PinScope<'_, '_>, args: &FunctionCallbackArguments<'_>) {
    let Some(x) = args.get(1).number_value(scope) else {
        return;
    };
    let Some(y) = args.get(2).number_value(scope) else {
        return;
    };
    fill_text_core(scope, args.this(), args.get(0), x, y);
}

#[inline(never)]
fn cb_c2d_fill_text_slow(info: &v8::FunctionCallbackInfo) {
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe cb_scope, info);
    let scope: &mut v8::PinScope<'_, '_> = &mut *cb_scope;
    let iface = if args.data().int32_value(scope).unwrap_or(0) == 1 {
        "OffscreenCanvasRenderingContext2D"
    } else {
        "CanvasRenderingContext2D"
    };
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        3,
        iface,
        "fillText",
    ) {
        return;
    }
    fill_text_impl(scope, &args);
}

webidl_cb!(@entry pub(crate) fn cb_c2d_fill_text(info) {
    let parts = info.get_parts();
    if parts.length >= 3 {
        let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
        if let Some(c2d_id) = super::canvas2d_raster::c2d_id_fast(args.this())
            && let Ok(s) = Local::<v8::String>::try_from(args.get(0))
            && let Ok(xn) = Local::<v8::Number>::try_from(args.get(1))
            && let Ok(yn) = Local::<v8::Number>::try_from(args.get(2))
        {
            let (x, y) = (xn.value(), yn.value());
            if !x.is_finite() || !y.is_finite() {
                return;
            }
            // SAFETY: `parts.isolate` is the active V8 isolate for this callback.
            let isolate = unsafe { v8::Isolate::ref_from_raw_isolate_ptr_unchecked(&parts.isolate) };
            let mut buf = [0u8; 128];
            if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut buf)
                && (ascii.is_empty() || try_fast_fill_text_native(c2d_id, ascii, x, y))
            {
                return;
            }
        }
    }
    cb_c2d_fill_text_slow(info);
});

webidl_cb!(pub(crate) fn cb_c2d_stroke_text(scope, args) {
    let iface = if args.data().int32_value(scope).unwrap_or(0) == 1 {
        "OffscreenCanvasRenderingContext2D"
    } else {
        "CanvasRenderingContext2D"
    };
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 3, iface, "strokeText") {
        return;
    }
    fill_text_impl(scope, &args);
});

pub(crate) fn install_text_metrics(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let _cb_d_0: v8::Local<v8::Value> =
        crate::webidl::core::v8_util::istr(scope, b"TextMetrics").into();
    if let Some((ctor, p)) = build_iface(
        scope,
        global,
        "TextMetrics",
        0,
        crate::webidl::core::v8_util::cb_illegal_ctor_named,
        Some(_cb_d_0),
    ) {
        for (i, &key) in TM_KEYS.iter().enumerate() {
            let iv: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
            let gname = format!("get {key}");
            if let Some(gf) = make_native_fn(scope, cb_tm_get, &gname, 0, Some(iv)) {
                def_acc_on(scope, global, p, key, gf, None);
            }
        }
        let tag_sym = v8::Symbol::get_to_string_tag(scope);
        let tv = v8_str(scope, "TextMetrics");
        let _ = p.define_own_property(
            scope,
            tag_sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        seal_iface(scope, ctor, p);
    }
}
