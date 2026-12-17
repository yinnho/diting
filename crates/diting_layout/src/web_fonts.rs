//! Web Font (`@font-face` / `FontFace` / `FontFaceSet`) payload validation,
//! CSS Fonts 4 descriptor matching, and active per-layout font measurement.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

use base64::Engine as _;
use diting_css::{ComputedStyle, FontStyle};
use diting_dom::tree::{DomTree, NodeId};
use diting_swash::shape::ShapeContext;
use diting_swash::FontRef;

/// Decoded/validated font payload.
#[derive(Clone, Debug)]
pub enum DecodedFont {
    /// Raw SFNT (TTF/OTF/TTC) bytes directly shapeable by `diting_swash`.
    Sfnt(Arc<Vec<u8>>),
    /// Validated compressed web font (e.g. WOFF2 whose header + brotli stream
    /// verified cleanly).
    ValidatedOnly,
}

impl DecodedFont {
    pub fn sfnt_bytes(&self) -> Option<Arc<Vec<u8>>> {
        match self {
            DecodedFont::Sfnt(b) => Some(Arc::clone(b)),
            DecodedFont::ValidatedOnly => None,
        }
    }
}

/// Validate a font payload (TTF/OTF/TTC, WOFF2, or WOFF1).
pub fn decode_font_bytes(bytes: &[u8]) -> Option<DecodedFont> {
    if bytes.len() < 12 {
        return None;
    }
    let tag = &bytes[..4];
    // TTF / OTF / TTC
    if matches!(
        tag,
        b"\x00\x01\x00\x00" | b"OTTO" | b"true" | b"typ1" | b"ttcf"
    ) {
        return FontRef::from_index(bytes, 0).map(|_| DecodedFont::Sfnt(Arc::new(bytes.to_vec())));
    }
    // WOFF2
    if tag == b"wOF2" {
        return validate_woff2(bytes).then_some(DecodedFont::ValidatedOnly);
    }
    // WOFF1
    if tag == b"wOFF" && bytes.len() >= 44 {
        let len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let num_tables = u16::from_be_bytes([bytes[12], bytes[13]]);
        if len == bytes.len() && num_tables > 0 {
            return Some(DecodedFont::ValidatedOnly);
        }
    }
    None
}

fn read_uint_base128(data: &[u8], pos: &mut usize) -> Option<u32> {
    let mut accum: u32 = 0;
    for i in 0..5 {
        let b = *data.get(*pos)?;
        *pos += 1;
        if i == 0 && b == 0x80 {
            return None;
        }
        if (accum & 0xFE00_0000) != 0 {
            return None;
        }
        accum = (accum << 7) | u32::from(b & 0x7F);
        if (b & 0x80) == 0 {
            return Some(accum);
        }
    }
    None
}

/// Maximum decompressed WOFF2 stream size accepted during validation (64 MiB).
/// Prevents a tiny crafted Brotli bomb in `@font-face` / `FontFace` from
/// exhausting memory while validating a font payload whose decompressed bytes
/// are immediately discarded.
const MAX_WOFF2_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

struct LimitedSink {
    written: usize,
    limit: usize,
}

impl std::io::Write for LimitedSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let next = self.written.saturating_add(buf.len());
        if next > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "woff2 decompressed payload exceeds limit",
            ));
        }
        self.written = next;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn validate_woff2(bytes: &[u8]) -> bool {
    if bytes.len() < 48 {
        return false;
    }
    let length = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    let num_tables = u16::from_be_bytes([bytes[12], bytes[13]]) as usize;
    let total_sfnt_size = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    let total_compressed_size =
        u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) as usize;
    if length != bytes.len()
        || num_tables == 0
        || total_sfnt_size == 0
        || total_sfnt_size > MAX_WOFF2_DECOMPRESSED_BYTES
        || total_compressed_size == 0
    {
        return false;
    }
    let mut pos = 48usize;
    for _ in 0..num_tables {
        let Some(&flags) = bytes.get(pos) else {
            return false;
        };
        pos += 1;
        let known_idx = flags & 0x3F;
        if known_idx == 0x3F {
            if pos + 4 > bytes.len() {
                return false;
            }
            pos += 4;
        }
        let Some(_orig_len) = read_uint_base128(bytes, &mut pos) else {
            return false;
        };
        let transform_ver = (flags >> 6) & 0x03;
        // glyf (10) and loca (11) carry transformLength when transform_ver == 0;
        // other tables carry transformLength when transform_ver != 0.
        let has_transform_len = if known_idx == 10 || known_idx == 11 {
            transform_ver == 0
        } else {
            transform_ver != 0
        };
        if has_transform_len && read_uint_base128(bytes, &mut pos).is_none() {
            return false;
        }
    }
    let Some(comp_end) = pos.checked_add(total_compressed_size) else {
        return false;
    };
    if comp_end > bytes.len() {
        return false;
    }
    let compressed = &bytes[pos..comp_end];
    let mut input = Cursor::new(compressed);
    let mut sink = LimitedSink {
        written: 0,
        limit: MAX_WOFF2_DECOMPRESSED_BYTES,
    };
    brotli_decompressor::BrotliDecompress(&mut input, &mut sink).is_ok() && sink.written > 0
}

/// Decode a `data:` URL containing a font payload.
pub fn decode_data_url_font(url: &str) -> Option<DecodedFont> {
    let rest = url.trim().strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let is_base64 = meta
        .split(';')
        .any(|part| part.trim().eq_ignore_ascii_case("base64"));
    let raw = if is_base64 {
        let cleaned: String = payload
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        base64::engine::general_purpose::STANDARD
            .decode(cleaned.as_bytes())
            .ok()?
    } else {
        percent_decode(payload)?
    };
    decode_font_bytes(&raw)
}

fn percent_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hi = (b[i + 1] as char).to_digit(16)?;
            let lo = (b[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(out)
}

/// Look up a locally installed system font by family name.
pub fn resolve_local_font(name: &str) -> Option<DecodedFont> {
    let clean = name.trim().trim_matches('"').trim_matches('\'');
    if clean.is_empty() {
        return None;
    }
    let low = clean.to_ascii_lowercase();
    let candidates: &[&str] = match low.as_str() {
        "menlo" => &["/System/Library/Fonts/Menlo.ttc"],
        "courier new" => &[
            "/System/Library/Fonts/Supplemental/Courier New.ttf",
            "/Library/Fonts/Courier New.ttf",
        ],
        "courier" => &["/System/Library/Fonts/Courier.ttc"],
        "arial" => &[
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/Library/Fonts/Arial.ttf",
            "/usr/share/fonts/truetype/msttcorefonts/Arial.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ],
        "helvetica" => &[
            "/System/Library/Fonts/Helvetica.ttc",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ],
        "liberation sans" => &[
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
        ],
        "times new roman" => &[
            "/System/Library/Fonts/Supplemental/Times New Roman.ttf",
            "/Library/Fonts/Times New Roman.ttf",
            "/usr/share/fonts/truetype/msttcorefonts/Times_New_Roman.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSerif-Regular.ttf",
        ],
        "dejavu sans mono" => &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
            "/Library/Fonts/DejaVuSansMono.ttf",
        ],
        "dejavu sans" => &[
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
        ],
        "liberation mono" => &[
            "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
            "/usr/share/fonts/liberation-mono/LiberationMono-Regular.ttf",
        ],
        "consolas" => &["/Library/Fonts/Consolas.ttf"],
        _ => &[],
    };
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            if let Some(dec) = decode_font_bytes(&bytes) {
                return Some(dec);
            }
        }
    }
    // Minimal Linux/container environments often ship without desktop font
    // packages; fall back to our bundled sans/mono TTF for core web-safe names.
    match low.as_str() {
        "arial" | "helvetica" | "liberation sans" | "dejavu sans" => {
            decode_font_bytes(crate::diting_fonts::bundled_regular_bytes())
        }
        "courier" | "courier new" | "liberation mono" | "dejavu sans mono" => {
            decode_font_bytes(crate::diting_fonts::bundled_mono_bytes())
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Descriptor ranges & CSS Fonts 4 matching
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WebFontStyle {
    Normal,
    Italic,
    Oblique(f32, f32),
}

#[derive(Debug, Clone)]
pub struct WebFontFace {
    pub family: String,
    pub weight: (f32, f32),
    pub stretch: (f32, f32),
    pub style: WebFontStyle,
    pub unicode_ranges: Vec<(u32, u32)>,
    pub bytes: Option<Arc<Vec<u8>>>,
    pub is_manual: bool,
    pub order: u64,
}

impl WebFontFace {
    pub fn covers_char(&self, ch: char) -> bool {
        let cp = ch as u32;
        self.unicode_ranges
            .iter()
            .any(|&(lo, hi)| cp >= lo && cp <= hi)
    }
}

/// Evaluate simple arithmetic inside `calc(...)` (numbers, `%`, or angle units).
pub fn eval_simple_calc(expr: &str) -> Option<(f32, &'static str)> {
    let inner = expr
        .trim()
        .strip_prefix("calc(")
        .or_else(|| {
            let low = expr.trim();
            if low.len() > 6 && low.as_bytes()[..5].eq_ignore_ascii_case(b"calc(") {
                Some(&low[5..])
            } else {
                None
            }
        })?
        .strip_suffix(')')?
        .trim();
    let mut unit: Option<&'static str> = None;
    let mut acc = 0.0f32;
    let mut sign = 1.0f32;
    let mut expect_term = true;
    let mut i = 0;
    let bytes = inner.as_bytes();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if !expect_term {
            if bytes[i] == b'+' {
                sign = 1.0;
                i += 1;
                expect_term = true;
                continue;
            } else if bytes[i] == b'-' {
                sign = -1.0;
                i += 1;
                expect_term = true;
                continue;
            } else {
                return None;
            }
        }
        let start = i;
        if bytes[i] == b'+' || bytes[i] == b'-' {
            i += 1;
        }
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'+'
            && bytes[i] != b'-'
        {
            i += 1;
        }
        let tok = &inner[start..i];
        let (val, u) = parse_calc_atom(tok)?;
        if let Some(prev) = unit {
            if prev != u {
                return None;
            }
        } else {
            unit = Some(u);
        }
        acc += sign * val;
        expect_term = false;
    }
    if expect_term || !acc.is_finite() {
        return None;
    }
    Some((acc, unit.unwrap_or("")))
}

fn parse_calc_atom(tok: &str) -> Option<(f32, &'static str)> {
    let low = tok.trim().to_ascii_lowercase();
    if let Some(n) = low.strip_suffix('%') {
        return n
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v, "%"));
    }
    if let Some(n) = low.strip_suffix("deg") {
        return n
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v, "deg"));
    }
    if let Some(n) = low.strip_suffix("rad") {
        return n
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v * 180.0 / std::f32::consts::PI, "deg"));
    }
    if let Some(n) = low.strip_suffix("grad") {
        return n
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v * 0.9, "deg"));
    }
    if let Some(n) = low.strip_suffix("turn") {
        return n
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| (v * 360.0, "deg"));
    }
    low.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| (v, ""))
}

fn split_paren_tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => {
                depth += 1;
                if start.is_none() {
                    start = Some(idx);
                }
            }
            ')' => depth = (depth - 1).max(0),
            c if depth == 0 && c.is_whitespace() => {
                if let Some(st) = start.take() {
                    out.push(&s[st..idx]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(idx);
                }
            }
        }
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

fn parse_weight_atom(tok: &str) -> Option<f32> {
    let low = tok.trim().to_ascii_lowercase();
    let v = match low.as_str() {
        "normal" => 400.0,
        "bold" => 700.0,
        _ if low.starts_with("calc(") => {
            let (n, u) = eval_simple_calc(&low)?;
            if !u.is_empty() {
                return None;
            }
            n
        }
        _ => low.parse::<f32>().ok()?,
    };
    (v.is_finite() && (1.0..=1000.0).contains(&v)).then_some(v)
}

pub fn parse_weight_range(raw: &str) -> Option<(f32, f32)> {
    let toks = split_paren_tokens(raw.trim());
    match toks.as_slice() {
        [one] if one.eq_ignore_ascii_case("auto") => Some((400.0, 400.0)),
        [one] => parse_weight_atom(one).map(|v| (v, v)),
        [a, b] => {
            let wa = parse_weight_atom(a)?;
            let wb = parse_weight_atom(b)?;
            Some((wa.min(wb), wa.max(wb)))
        }
        _ => None,
    }
}

fn parse_stretch_atom(tok: &str) -> Option<f32> {
    let low = tok.trim().to_ascii_lowercase();
    let v = match low.as_str() {
        "ultra-condensed" => 50.0,
        "extra-condensed" => 62.5,
        "condensed" => 75.0,
        "semi-condensed" => 87.5,
        "normal" => 100.0,
        "semi-expanded" => 112.5,
        "expanded" => 125.0,
        "extra-expanded" => 150.0,
        "ultra-expanded" => 200.0,
        _ if low.starts_with("calc(") => {
            let (n, u) = eval_simple_calc(&low)?;
            if u != "%" {
                return None;
            }
            n
        }
        _ => low.strip_suffix('%')?.parse::<f32>().ok()?,
    };
    (v.is_finite() && v >= 0.0).then_some(v)
}

pub fn parse_stretch_range(raw: &str) -> Option<(f32, f32)> {
    let toks = split_paren_tokens(raw.trim());
    match toks.as_slice() {
        [one] if one.eq_ignore_ascii_case("auto") => Some((100.0, 100.0)),
        [one] => parse_stretch_atom(one).map(|v| (v, v)),
        [a, b] => {
            let sa = parse_stretch_atom(a)?;
            let sb = parse_stretch_atom(b)?;
            Some((sa.min(sb), sa.max(sb)))
        }
        _ => None,
    }
}

fn parse_angle_atom(tok: &str) -> Option<f32> {
    let low = tok.trim().to_ascii_lowercase();
    let deg = if low.starts_with("calc(") {
        let (n, u) = eval_simple_calc(&low)?;
        if u != "deg" {
            return None;
        }
        n
    } else {
        let (n, u) = parse_calc_atom(&low)?;
        if u != "deg" {
            return None;
        }
        n
    };
    (deg.is_finite() && (-90.0..=90.0).contains(&deg)).then_some(deg)
}

pub fn parse_style_range(raw: &str) -> Option<WebFontStyle> {
    let toks = split_paren_tokens(raw.trim());
    match toks.as_slice() {
        [one] if one.eq_ignore_ascii_case("normal") || one.eq_ignore_ascii_case("auto") => {
            Some(WebFontStyle::Normal)
        }
        [one] if one.eq_ignore_ascii_case("italic") => Some(WebFontStyle::Italic),
        [one] if one.eq_ignore_ascii_case("oblique") => Some(WebFontStyle::Oblique(14.0, 14.0)),
        [k, a] if k.eq_ignore_ascii_case("oblique") => {
            let da = parse_angle_atom(a)?;
            Some(WebFontStyle::Oblique(da, da))
        }
        [k, a, b] if k.eq_ignore_ascii_case("oblique") => {
            let da = parse_angle_atom(a)?;
            let db = parse_angle_atom(b)?;
            Some(WebFontStyle::Oblique(da.min(db), da.max(db)))
        }
        _ => None,
    }
}

pub fn parse_unicode_ranges(raw: &str) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let p = part.trim();
        let Some(rest) = p.strip_prefix("U+").or_else(|| p.strip_prefix("u+")) else {
            continue;
        };
        if let Some((a, b)) = rest.split_once('-') {
            if let (Ok(lo), Ok(hi)) = (u32::from_str_radix(a, 16), u32::from_str_radix(b, 16)) {
                if lo <= hi && hi <= 0x10_FFFF {
                    out.push((lo, hi));
                }
            }
        } else if rest.contains('?') {
            let lo_s = rest.replace('?', "0");
            let hi_s = rest.replace('?', "F");
            if let (Ok(lo), Ok(hi)) = (
                u32::from_str_radix(&lo_s, 16),
                u32::from_str_radix(&hi_s, 16),
            ) {
                out.push((lo, hi.min(0x10_FFFF)));
            }
        } else if let Ok(cp) = u32::from_str_radix(rest, 16) {
            if cp <= 0x10_FFFF {
                out.push((cp, cp));
            }
        }
    }
    if out.is_empty() {
        out.push((0, 0x10_FFFF));
    }
    out
}

fn stretch_score(range: (f32, f32), req: f32) -> (u8, i32) {
    let (lo, hi) = range;
    if req >= lo && req <= hi {
        return (0, 0);
    }
    let dist_lo = ((req - hi).abs() * 100.0).round() as i32;
    let dist_hi = ((lo - req).abs() * 100.0).round() as i32;
    if req <= 100.0 {
        if hi < req {
            (1, dist_lo)
        } else {
            (2, dist_hi)
        }
    } else if lo > req {
        (1, dist_hi)
    } else {
        (2, dist_lo)
    }
}

fn style_score(face: WebFontStyle, req: FontStyle) -> (u8, i32) {
    match req {
        FontStyle::Normal => match face {
            WebFontStyle::Normal => (0, 0),
            WebFontStyle::Oblique(lo, hi) if lo <= 0.0 && hi >= 0.0 => (0, 0),
            WebFontStyle::Oblique(lo, hi) => {
                if lo >= 0.0 {
                    (1, (lo * 100.0).round() as i32)
                } else {
                    (2, (-hi * 100.0).round() as i32)
                }
            }
            WebFontStyle::Italic => (3, 0),
        },
        FontStyle::Italic => match face {
            WebFontStyle::Italic => (0, 0),
            WebFontStyle::Oblique(lo, hi) => {
                let target = 11.0;
                if hi >= target {
                    (1, ((lo.max(target) - target) * 100.0).round() as i32)
                } else {
                    (2, ((target - hi) * 100.0).round() as i32)
                }
            }
            WebFontStyle::Normal => (3, 0),
        },
        FontStyle::Oblique(deg) => match face {
            WebFontStyle::Oblique(lo, hi) if deg >= lo && deg <= hi => (0, 0),
            WebFontStyle::Oblique(lo, hi) => {
                if deg >= 0.0 {
                    if lo > deg {
                        (1, ((lo - deg) * 100.0).round() as i32)
                    } else {
                        (2, ((deg - hi) * 100.0).round() as i32)
                    }
                } else if hi < deg {
                    (1, ((deg - hi) * 100.0).round() as i32)
                } else {
                    (2, ((lo - deg) * 100.0).round() as i32)
                }
            }
            WebFontStyle::Italic => (3, 0),
            WebFontStyle::Normal => (4, 0),
        },
    }
}

fn weight_score(range: (f32, f32), req: f32) -> (u8, i32) {
    let (lo, hi) = range;
    if req >= lo && req <= hi {
        return (0, 0);
    }
    let d_below = ((req - hi).abs() * 100.0).round() as i32;
    let d_above = ((lo - req).abs() * 100.0).round() as i32;
    if (400.0..=500.0).contains(&req) {
        if lo > req && lo <= 500.0 {
            (1, d_above)
        } else if hi < req {
            (2, d_below)
        } else {
            (3, d_above)
        }
    } else if req < 400.0 {
        if hi < req {
            (1, d_below)
        } else {
            (2, d_above)
        }
    } else if lo > req {
        (1, d_above)
    } else {
        (2, d_below)
    }
}

/// Select all indices in `faces` matching `family` with the best CSS Fonts 4
/// `(stretch, style, weight)` capability, ordered highest-priority first
/// (manual faces before CSS faces, later insertion order before earlier).
pub fn match_best_faces(
    faces: &[WebFontFace],
    family: &str,
    req_weight: f32,
    req_style: FontStyle,
    req_stretch: f32,
) -> Vec<usize> {
    let fam_low = family
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .to_ascii_lowercase();
    type MatchScore = ((u8, i32), (u8, i32), (u8, i32));
    let mut best_score: Option<MatchScore> = None;
    let mut winners: Vec<usize> = Vec::new();
    for (idx, f) in faces.iter().enumerate() {
        if f.family != fam_low {
            continue;
        }
        let sc = (
            stretch_score(f.stretch, req_stretch),
            style_score(f.style, req_style),
            weight_score(f.weight, req_weight),
        );
        match best_score {
            None => {
                best_score = Some(sc);
                winners.push(idx);
            }
            Some(cur) if sc < cur => {
                best_score = Some(sc);
                winners.clear();
                winners.push(idx);
            }
            Some(cur) if sc == cur => {
                winners.push(idx);
            }
            _ => {}
        }
    }
    // Reverse priority: manual faces win over CSS faces; later order wins.
    winners.sort_by(|&a, &b| {
        faces[b]
            .is_manual
            .cmp(&faces[a].is_manual)
            .then_with(|| faces[b].order.cmp(&faces[a].order))
    });
    winners
}

// ---------------------------------------------------------------------------
// Active per-layout web-font thread-local context
// ---------------------------------------------------------------------------

thread_local! {
    static ACTIVE_FACES: RefCell<Vec<WebFontFace>> = const { RefCell::new(Vec::new()) };
    static CURRENT_BOUND: RefCell<Vec<WebFontFace>> = const { RefCell::new(Vec::new()) };
    static WEB_SHAPE_CTX: RefCell<ShapeContext> = RefCell::new(ShapeContext::new());
}

/// Reset thread-local web-font shaping and bound-face caches on the calling
/// thread before OS memory reclamation runs.
pub(crate) fn clear_thread_caches() {
    WEB_SHAPE_CTX.with(|ctx| {
        *ctx.borrow_mut() = ShapeContext::new();
    });
    ACTIVE_FACES.with(|slot| {
        let mut s = slot.borrow_mut();
        s.clear();
        s.shrink_to_fit();
    });
    CURRENT_BOUND.with(|slot| {
        let mut s = slot.borrow_mut();
        s.clear();
        s.shrink_to_fit();
    });
}

pub fn with_web_fonts<R>(faces: &[WebFontFace], f: impl FnOnce() -> R) -> R {
    if faces.is_empty() {
        return f();
    }
    struct Guard(Vec<WebFontFace>);
    impl Drop for Guard {
        fn drop(&mut self) {
            ACTIVE_FACES.with_borrow_mut(|slot| *slot = std::mem::take(&mut self.0));
            CURRENT_BOUND.with_borrow_mut(|slot| slot.clear());
        }
    }
    let prev = ACTIVE_FACES.with_borrow_mut(|slot| std::mem::replace(slot, faces.to_vec()));
    let _guard = Guard(prev);
    f()
}

pub(crate) fn has_active_web_fonts() -> bool {
    ACTIVE_FACES.with_borrow(|slot| !slot.is_empty())
}

/// Bind the resolved custom web-font candidates for DOM node `id` while `f`
/// runs, so `FontBook::advance_width` measures with the winning web font(s).
pub(crate) fn with_node_web_font<R>(
    tree: &DomTree,
    id: NodeId,
    styles: &HashMap<NodeId, ComputedStyle>,
    f: impl FnOnce() -> R,
) -> R {
    if !has_active_web_fonts() {
        return f();
    }
    let mut fam_raw: Option<&str> = None;
    let mut weight = 400.0f32;
    let mut style = FontStyle::Normal;
    let mut stretch = 100.0f32;
    let mut cur = Some(id);
    while let Some(nid) = cur {
        if let Some(cs) = styles.get(&nid) {
            if fam_raw.is_none() {
                fam_raw = cs.font_family.as_deref();
            }
            if let Some(w) = cs.font_weight {
                weight = f32::from(w);
            }
            if let Some(st) = cs.font_style {
                style = st;
            }
            if let Some(sr) = cs.font_stretch {
                stretch = sr;
            }
            if fam_raw.is_some() {
                break;
            }
        }
        cur = tree.with_node(nid, |n| n.parent).flatten();
    }
    let Some(fams) = fam_raw else {
        return f();
    };
    with_resolved_web_font(fams, weight, style, stretch, f)
}

/// Bind active web fonts directly from a cascaded `ComputedStyle`.
pub(crate) fn with_style_web_font<R>(
    style_opt: Option<&ComputedStyle>,
    f: impl FnOnce() -> R,
) -> R {
    if !has_active_web_fonts() {
        return f();
    }
    let Some(cs) = style_opt else {
        return f();
    };
    let Some(fams) = cs.font_family.as_deref() else {
        return f();
    };
    let weight = cs.font_weight.map(f32::from).unwrap_or(400.0);
    let style = cs.font_style.unwrap_or(FontStyle::Normal);
    let stretch = cs.font_stretch.unwrap_or(100.0);
    with_resolved_web_font(fams, weight, style, stretch, f)
}

fn with_resolved_web_font<R>(
    fams: &str,
    weight: f32,
    style: FontStyle,
    stretch: f32,
    f: impl FnOnce() -> R,
) -> R {
    let resolved: Vec<WebFontFace> = ACTIVE_FACES.with_borrow(|faces| {
        let mut out = Vec::new();
        for fam in fams.split(',') {
            for idx in match_best_faces(faces, fam, weight, style, stretch) {
                if faces[idx].bytes.is_some() {
                    out.push(faces[idx].clone());
                }
            }
        }
        out
    });
    if resolved.is_empty() {
        return f();
    }
    struct BoundGuard(Vec<WebFontFace>);
    impl Drop for BoundGuard {
        fn drop(&mut self) {
            CURRENT_BOUND.with_borrow_mut(|slot| *slot = std::mem::take(&mut self.0));
        }
    }
    let prev = CURRENT_BOUND.with_borrow_mut(|slot| std::mem::replace(slot, resolved));
    let _g = BoundGuard(prev);
    f()
}

/// If a custom web font is currently bound for the active text node, shape
/// `text` at `font_size` using the winning web font(s). Returns `None` if no
/// bound web font covers `text`.
pub(crate) fn try_advance_width(text: &str, font_size: f32) -> Option<f32> {
    if font_size <= 0.0 || text.is_empty() {
        return None;
    }
    CURRENT_BOUND.with_borrow(|bound| {
        if bound.is_empty() {
            return None;
        }
        let mut total = 0.0f32;
        let mut matched_any = false;
        let mut cur_idx: Option<usize> = None;
        let mut seg_start = 0usize;
        let flush = |face_idx: usize, seg: &str, total: &mut f32| {
            if let Some(bytes) = bound[face_idx].bytes.as_deref() {
                if let Some(font) = FontRef::from_index(bytes, 0) {
                    WEB_SHAPE_CTX.with_borrow_mut(|ctx| {
                        let mut shaper = ctx.builder(font).size(font_size).build();
                        shaper.add_str(seg);
                        shaper.shape_with(|cluster| *total += cluster.advance());
                    });
                }
            }
        };
        for (byte_i, ch) in text.char_indices() {
            let hit = bound.iter().position(|f| {
                f.covers_char(ch)
                    && f.bytes
                        .as_deref()
                        .and_then(|b| FontRef::from_index(b, 0))
                        .is_some_and(|fr| fr.charmap().map(ch) != 0)
            });
            if hit != cur_idx {
                if let Some(prev) = cur_idx {
                    flush(prev, &text[seg_start..byte_i], &mut total);
                }
                cur_idx = hit;
                seg_start = byte_i;
            }
            if hit.is_some() {
                matched_any = true;
            }
        }
        if let Some(prev) = cur_idx {
            flush(prev, &text[seg_start..], &mut total);
        }
        matched_any.then_some(total)
    })
}

#[cfg(test)]
mod woff2_tests {
    use super::*;

    fn build_minimal_woff2(total_sfnt_size: u32, compressed: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 48];
        out[0..4].copy_from_slice(b"wOF2");
        out[4..8].copy_from_slice(b"\x00\x01\x00\x00");
        out[12..14].copy_from_slice(&1u16.to_be_bytes()); // numTables = 1
        out[16..20].copy_from_slice(&total_sfnt_size.to_be_bytes());
        out[20..24].copy_from_slice(&(compressed.len() as u32).to_be_bytes());
        // 1 table directory entry: known_idx = 0 (cmap), transform_ver = 0 -> no transformLength,
        // orig_len = 4 (base128 = 0x04).
        out.push(0x00);
        out.push(0x04);
        out.extend_from_slice(compressed);
        let total_len = out.len() as u32;
        out[8..12].copy_from_slice(&total_len.to_be_bytes());
        out
    }

    #[test]
    fn round40_woff2_rejects_oversized_sfnt_and_bounds_brotli_decompression() {
        // Valid 4-byte brotli stream decoding to b"test" (RFC 7932 meta-block):
        // WBITS=16 (0), ISLAST=1 (1), ISLASTEMPTY=0 (0), MNIBBLES=4 (00),
        // MLEN-1=3 (0011), ISUNCOMPRESSED=1 (1) -> low bits of byte 0..2,
        // byte-aligned payload "test". Simpler: raw uncompressed brotli stream of 4 bytes:
        // byte 0 = 0x1b (WBITS=16:0, ISLAST=1:1, ISLASTEMPTY=0:0, MNIBBLES=00 -> 0b00_0_1_0 = 0x02;
        // actually use a known valid brotli-encoded "hello" vector).
        let valid_br: &[u8] = &[0x0b, 0x02, 0x80, 0x68, 0x65, 0x6c, 0x6c, 0x6f, 0x03];
        let good = build_minimal_woff2(1024, valid_br);
        assert!(
            matches!(decode_font_bytes(&good), Some(DecodedFont::ValidatedOnly)),
            "valid small WOFF2 should validate"
        );

        let huge_header = build_minimal_woff2(u32::MAX, valid_br);
        assert!(
            decode_font_bytes(&huge_header).is_none(),
            "oversized totalSfntSize must be rejected before decompression"
        );

        // LimitedSink must reject writes past its cap without allocating.
        let mut sink = LimitedSink {
            written: 0,
            limit: 16,
        };
        assert!(std::io::Write::write_all(&mut sink, &[0u8; 16]).is_ok());
        assert_eq!(sink.written, 16);
        assert!(std::io::Write::write_all(&mut sink, &[0u8; 1]).is_err());
    }
}
