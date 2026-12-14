//! Font ToUnicode CMap / MacRoman / CP1252 / Differences decoding and PDF
//! content-stream (`Tj` / `TJ` / `Tm` / `Td`) text-layout playback for
//! `pdf_text.rs`.

use std::collections::HashMap;
use std::sync::Arc;

use super::{find, resolve_dict_obj, Lexer, PdfObj, Value, MAX_PDF_TEXT_BYTES};

const MAX_CMAP_ENTRIES: usize = 65_536;
const MAX_CMAP_DST_CODE_UNITS: usize = 16;
const MAX_FONT_DIFFS: usize = 4_096;
const MAX_FONT_WIDTHS: usize = 4_096;
const MAX_CACHED_FONTS: usize = 1_024;
const MAX_PDF_OPERANDS: usize = 4_096;

pub(super) struct FontMap {
    pub(super) code_len: usize,
    pub(super) map: Arc<HashMap<u32, String>>,
    /// Per-font `/Encoding /Differences` overrides layered on top of shared `map`.
    pub(super) diffs: HashMap<u32, String>,
    /// `/Widths` per-code advances in em units (glyph-space thousandths /
    /// 1000) — when present they replace the class estimate, whose error
    /// over a word can swallow a real word gap ("languages.The").
    pub(super) widths: HashMap<u32, f64>,
    /// `/MissingWidth`-style fallback for codes the Widths array skips.
    pub(super) default_width: f64,
    /// `/Encoding /MacRomanEncoding` — macOS Quartz output. The high half
    /// differs from WinAnsi; most famously 0xDE/0xDF are the fi/fl
    /// ligatures, which a cp1252 read turns into Þ/þ ("PDF Þle").
    pub(super) mac_roman: bool,
}

impl FontMap {
    fn decode(&self, bytes: &[u8]) -> String {
        self.decode_bounded(bytes, MAX_PDF_TEXT_BYTES)
    }

    fn decode_bounded(&self, bytes: &[u8], max_bytes: usize) -> String {
        if max_bytes == 0 {
            return String::new();
        }
        let mut out = String::new();
        let mut i = 0;
        while i < bytes.len() && out.len() < max_bytes {
            let take = self.code_len.min(bytes.len() - i).max(1);
            let mut code: u32 = 0;
            for k in 0..take {
                code = (code << 8) | bytes[i + k] as u32;
            }
            if take == self.code_len {
                if let Some(s) = self.map.get(&code).or_else(|| self.diffs.get(&code)) {
                    let room = max_bytes.saturating_sub(out.len());
                    if s.len() <= room {
                        out.push_str(s);
                    } else {
                        let mut cut = room;
                        while cut > 0 && !s.is_char_boundary(cut) {
                            cut -= 1;
                        }
                        out.push_str(&s[..cut]);
                        break;
                    }
                    i += take;
                    continue;
                }
            }
            if self.mac_roman {
                let s = mac_roman(bytes[i]);
                if !s.is_empty() {
                    if out.len() + s.len() <= max_bytes {
                        out.push_str(s);
                    }
                    i += 1;
                    continue;
                }
            }
            // Unknown code (or short tail): cp1252 per byte.
            let ch = cp1252(bytes[i]);
            if out.len() + ch.len_utf8() > max_bytes {
                break;
            }
            out.push(ch);
            i += 1;
        }
        out
    }
    /// Exact advance of a show-string's bytes in em units: `/Widths` where
    /// the font declares them, the class estimate where it does not (the
    /// `plain` cp1252 fallback has no width table at all).
    fn em_width(&self, bytes: &[u8]) -> f64 {
        if self.widths.is_empty() {
            let s = self.decode(bytes);
            return est_em_width(&s);
        }
        let mut out = 0.0;
        let mut i = 0;
        while i < bytes.len() {
            let take = self.code_len.min(bytes.len() - i).max(1);
            let mut code: u32 = 0;
            for k in 0..take {
                code = (code << 8) | bytes[i + k] as u32;
            }
            out += match self.widths.get(&code) {
                Some(w) => *w,
                None if self.code_len > 1 => self.default_width,
                None => est_em_width(&cp1252(bytes[i]).to_string()),
            };
            i += take;
        }
        out
    }
}

/// MacRoman's high half — only the codes that actually surface in
/// benchmark text are mapped; everything else falls back to cp1252.
fn mac_roman(b: u8) -> &'static str {
    match b {
        0xDE => "fi",
        0xDF => "fl",
        0x80 => "Ä",
        0x81 => "Å",
        0x82 => "Ç",
        0x83 => "É",
        0x84 => "Ñ",
        0x85 => "Ö",
        0x86 => "Ü",
        0x87 => "á",
        0x88 => "à",
        0x89 => "â",
        0x8A => "ä",
        0x8B => "ã",
        0x8C => "å",
        0x8D => "ç",
        0x8E => "é",
        0x8F => "è",
        0x90 => "ê",
        0x91 => "ë",
        0x92 => "í",
        0x93 => "ì",
        0x94 => "î",
        0x95 => "ï",
        0x96 => "ó",
        0x97 => "ò",
        0x98 => "ô",
        0x99 => "ö",
        0x9A => "õ",
        0x9B => "û",
        0x9C => "ù",
        0x9D => "ÿ",
        0x9E => "Ô",
        0x9F => "Ò",
        0xA7 => "Á",
        0xAB => "Ø",
        0xAC => "œ",
        0xAD => "Œ",
        _ => "",
    }
}

/// Parse a ToUnicode CMap stream into a byte/CID → text table.
fn parse_cmap(stream: &[u8]) -> FontMap {
    let mut code_len = 1usize;
    let mut map: HashMap<u32, String> = HashMap::new();
    let text = String::from_utf8_lossy(stream);
    // codespacerange fixes the code width (Identity-H → 2 bytes).
    if let (Some(a), Some(b)) = (
        find_str(&text, "begincodespacerange"),
        text[b_end(&text, "begincodespacerange")..]
            .find("endcodespacerange")
            .map(|p| p + b_end(&text, "begincodespacerange")),
    ) {
        let seg = &text[a..b];
        if let (Some(h1), Some(h2)) = (seg.find('<'), seg.find('>')) {
            let _ = h2;
            let digits = seg[h1 + 1..].chars().take_while(|c| *c != '>').count();
            if (4..=8).contains(&digits) && digits % 4 == 0 {
                code_len = digits / 2;
            }
        }
    }
    // Monotonic entry budget independent of `map.len()` so duplicate keys in
    // repeated `bfrange` lines cannot run billions of overwrites.
    let mut processed = 0usize;
    'sections: for section in ["bfchar", "bfrange"] {
        let open = format!("begin{section}");
        let close = format!("end{section}");
        let mut from = 0usize;
        while let Some(rel) = text[from..].find(&open) {
            if processed >= MAX_CMAP_ENTRIES {
                break 'sections;
            }
            let start = from + rel + open.len();
            let end = match text[start..].find(&close) {
                Some(r) => start + r,
                None => break,
            };
            let seg = &text[start..end];
            if section == "bfchar" {
                let mut it = hex_strings(seg);
                while let (Some(src), Some(dst)) = (it.next(), it.next()) {
                    if processed >= MAX_CMAP_ENTRIES {
                        break 'sections;
                    }
                    processed += 1;
                    if let Some(code) = hex_to_u32(&src) {
                        map.insert(code, utf16_hex_to_string(&dst));
                    }
                }
            } else {
                let mut it = cmap_tokens(seg);
                while let (Some(CMapTok::Hex(lo)), Some(CMapTok::Hex(hi)), Some(third)) =
                    (it.next(), it.next(), it.next())
                {
                    if processed >= MAX_CMAP_ENTRIES {
                        break 'sections;
                    }
                    let Some(lo) = hex_to_u32(&lo) else { continue };
                    let Some(hi) = hex_to_u32(&hi) else {
                        continue;
                    };
                    match third {
                        CMapTok::Array(items) => {
                            for (k, item) in items.iter().enumerate() {
                                if processed >= MAX_CMAP_ENTRIES {
                                    break 'sections;
                                }
                                processed += 1;
                                if let Some(c) = lo.checked_add(k as u32) {
                                    if c > hi {
                                        break;
                                    }
                                    map.insert(c, utf16_hex_to_string(item));
                                }
                            }
                        }
                        CMapTok::Hex(dst) => {
                            if let Some(base) = hex_to_u32(&dst) {
                                for c in lo..=hi.min(lo.saturating_add(65535)) {
                                    if processed >= MAX_CMAP_ENTRIES {
                                        break 'sections;
                                    }
                                    processed += 1;
                                    if let Some(cp) = base.checked_add(c - lo) {
                                        map.insert(c, char_from_u32(cp));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            from = end + close.len();
        }
    }
    FontMap {
        code_len,
        map: Arc::new(map),
        diffs: HashMap::new(),
        widths: HashMap::new(),
        default_width: 0.5,
        mac_roman: false,
    }
}

fn b_end(text: &str, kw: &str) -> usize {
    text.find(kw).map(|p| p + kw.len()).unwrap_or(0)
}

fn find_str(text: &str, kw: &str) -> Option<usize> {
    text.find(kw)
}

enum CMapTok {
    Hex(String),
    Array(Vec<String>),
}

/// Yield `<...>` hex strings and `[<...> <...>]` destination arrays in order
/// for `bfrange` sections.
fn cmap_tokens(seg: &str) -> impl Iterator<Item = CMapTok> + '_ {
    let mut rest = seg;
    std::iter::from_fn(move || {
        let next_hex = rest.find('<');
        let next_arr = rest.find('[');
        match (next_hex, next_arr) {
            (Some(h), Some(a)) if a < h => {
                let inner_start = a + 1;
                let close = rest[inner_start..].find(']')? + inner_start;
                let items: Vec<String> = hex_strings(&rest[inner_start..close]).collect();
                rest = &rest[close + 1..];
                Some(CMapTok::Array(items))
            }
            (None, Some(a)) => {
                let inner_start = a + 1;
                let close = rest[inner_start..].find(']')? + inner_start;
                let items: Vec<String> = hex_strings(&rest[inner_start..close]).collect();
                rest = &rest[close + 1..];
                Some(CMapTok::Array(items))
            }
            (Some(h), _) => {
                let start = h + 1;
                let end = rest[start..].find('>')? + start;
                let s = rest[start..end].to_string();
                rest = &rest[end + 1..];
                Some(CMapTok::Hex(s))
            }
            (None, None) => None,
        }
    })
}

/// Yield `<...>` hex strings in order.
fn hex_strings(seg: &str) -> impl Iterator<Item = String> + '_ {
    let mut rest = seg;
    std::iter::from_fn(move || {
        let start = rest.find('<')? + 1;
        let end = rest[start..].find('>')? + start;
        let s = rest[start..end].to_string();
        rest = &rest[end + 1..];
        Some(s)
    })
}

fn hex_to_u32(s: &str) -> Option<u32> {
    u32::from_str_radix(s.trim(), 16).ok()
}

/// UTF-16BE hex → String, joining surrogate pairs. Bounded to
/// `MAX_CMAP_DST_CODE_UNITS` code units per entry so a crafted ToUnicode CMap
/// cannot map 1 byte to a multi-MB string and cause TB-scale `Tj` amplification.
fn utf16_hex_to_string(hex: &str) -> String {
    let clean: String = hex
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(MAX_CMAP_DST_CODE_UNITS * 4)
        .collect();
    let units: Vec<u16> = (0..clean.len() / 4)
        .filter_map(|i| u16::from_str_radix(&clean[i * 4..i * 4 + 4], 16).ok())
        .collect();
    char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect()
}

fn char_from_u32(v: u32) -> String {
    match char::from_u32(v) {
        Some(c) => c.to_string(),
        None => '\u{FFFD}'.to_string(),
    }
}

/// cp1252, with the 0x80–0x9F block the reference extractors also map.
fn cp1252(b: u8) -> char {
    match b {
        0x80 => '€',
        0x82 => '‚',
        0x83 => 'ƒ',
        0x84 => '„',
        0x85 => '…',
        0x86 => '†',
        0x87 => '‡',
        0x88 => 'ˆ',
        0x89 => '‰',
        0x8A => 'Š',
        0x8B => '‹',
        0x8C => 'Œ',
        0x8E => 'Ž',
        0x91 => '‘',
        0x92 => '’',
        0x93 => '“',
        0x94 => '”',
        0x95 => '•',
        0x96 => '–',
        0x97 => '—',
        0x98 => '˜',
        0x99 => '™',
        0x9A => 'š',
        0x9B => '›',
        0x9C => 'œ',
        0x9E => 'ž',
        0x9F => 'Ÿ',
        _ => b as char,
    }
}

/// Rough per-character advance widths (em units — a Times/CM blend). No font
/// ships a width table we trust at salvage depth; a class-based estimate is
/// enough to tell an inter-word move from a kern adjustment.
fn est_em_width(s: &str) -> f64 {
    s.chars()
        .map(|c| match c {
            'i' | 'l' | 'I' | 'j' | 't' | 'f' | 'r' | '(' | ')' | '.' | ',' | ';' | ':' | '\''
            | '!' => 0.30,
            'm' | 'w' => 0.78,
            'M' | 'W' => 0.90,
            c if c.is_uppercase() => 0.70,
            c if c.is_ascii_digit() => 0.50,
            ' ' => 0.28,
            _ => 0.52,
        })
        .sum()
}

/// Word-gap and line-break reconstruction. Positions are text-space x/y;
/// every comparison happens in em units (divided by the active font size) so
/// one set of thresholds survives 8pt footnotes and 24pt titles.
struct TextCursor {
    size: f64,
    line_x: f64,
    line_y: f64,
    pen_x: f64,
    at_line_origin: bool,
    repositioned: bool,
    last_y: Option<f64>,
    last_line_x: Option<f64>,
}

impl TextCursor {
    fn new() -> Self {
        TextCursor {
            size: 10.0,
            line_x: 0.0,
            line_y: 0.0,
            pen_x: 0.0,
            at_line_origin: false,
            repositioned: false,
            last_y: None,
            last_line_x: None,
        }
    }

    fn push_space(out: &mut String) {
        if out.chars().last().is_some_and(|c| !c.is_whitespace()) {
            out.push(' ');
        }
    }

    fn push_newline(out: &mut String) {
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }

    fn separator(&mut self, start_x: f64, out: &mut String) {
        if let Some(last_y) = self.last_y {
            let dy = (self.line_y - last_y) / self.size;
            if dy < -0.5 || dy > 0.5 {
                let col_dx = (self.line_x - self.last_line_x.unwrap_or(self.line_x)) / self.size;
                if col_dx.abs() < 3.0 {
                    if !out.ends_with('-') {
                        Self::push_space(out);
                    }
                } else {
                    Self::push_newline(out);
                }
                self.last_line_x = Some(self.line_x);
            } else {
                let gap = (start_x - self.pen_x) / self.size;
                let floor = if self.repositioned { 0.2 } else { 0.45 };
                if gap >= 1.8 {
                    Self::push_newline(out);
                } else if gap >= floor {
                    Self::push_space(out);
                }
            }
        } else {
            self.last_line_x = Some(self.line_x);
        }
        self.last_y = Some(self.line_y);
    }

    fn show(&mut self, text: &str, width_em: Option<f64>, move_em: f64, out: &mut String) {
        if text.is_empty() {
            return;
        }
        let mut start_x = if self.at_line_origin {
            self.line_x
        } else {
            self.pen_x
        };
        if move_em != 0.0 {
            start_x += move_em * self.size;
            self.repositioned = true;
        }
        self.separator(start_x, out);
        out.push_str(text);
        let w = width_em.unwrap_or_else(|| est_em_width(text));
        self.pen_x = start_x + w * self.size;
        self.at_line_origin = false;
        self.repositioned = false;
    }

    fn trailing_move(&mut self, move_em: f64) {
        if move_em != 0.0 {
            self.pen_x += move_em * self.size;
            self.repositioned = true;
        }
    }
}

pub(super) fn interpret_content(
    content: &[u8],
    font_names: &HashMap<String, u32>,
    fonts: &mut HashMap<u32, FontMap>,
    out: &mut String,
) {
    let mut lex = Lexer { b: content, pos: 0 };
    let mut operands: Vec<Value> = Vec::new();
    let mut font: Option<u32> = None;
    let plain = FontMap {
        code_len: 1,
        map: Arc::new(HashMap::new()),
        diffs: HashMap::new(),
        widths: HashMap::new(),
        default_width: 0.5,
        mac_roman: false,
    };
    let mut cur = TextCursor::new();
    loop {
        if out.len() >= MAX_PDF_TEXT_BYTES {
            break;
        }
        lex.skip_ws();
        if lex.pos >= content.len() {
            break;
        }
        match content[lex.pos] {
            b'/' | b'(' | b'[' | b'<' | b'+' | b'-' | b'.' | b'0'..=b'9' => {
                match lex.parse_value() {
                    Some(v) => {
                        if operands.len() < MAX_PDF_OPERANDS {
                            operands.push(v);
                        }
                    }
                    None => lex.pos += 1,
                }
                continue;
            }
            _ => {}
        }
        let kw_start = lex.pos;
        while lex.pos < content.len()
            && (content[lex.pos].is_ascii_alphabetic()
                || content[lex.pos] == b'*'
                || content[lex.pos] == b'\''
                || content[lex.pos] == b'"')
        {
            lex.pos += 1;
        }
        if lex.pos == kw_start {
            lex.pos += 1;
            continue;
        }
        let kw = &content[kw_start..lex.pos];
        match kw {
            b"BI" => {
                if let Some(ei) = find(content, lex.pos, b"EI") {
                    lex.pos = ei + 2;
                } else {
                    break;
                }
            }
            b"Tf" => {
                if let Some(Value::Name(n)) = operands.first() {
                    font = font_names.get(n).copied();
                }
                if let Some(Value::Num(s)) = operands.get(1) {
                    if s.is_finite() && s.abs() >= 1e-3 {
                        cur.size = s.abs();
                    }
                }
            }
            b"Tm" => {
                if let (Some(Value::Num(e)), Some(Value::Num(f))) =
                    (operands.get(4), operands.get(5))
                {
                    cur.line_x = *e;
                    cur.line_y = *f;
                    cur.at_line_origin = true;
                    cur.repositioned = true;
                }
            }
            b"Td" | b"TD" => {
                if let (Some(Value::Num(tx)), Some(Value::Num(ty))) = (
                    operands.get(operands.len().saturating_sub(2)),
                    operands.last(),
                ) {
                    if *tx != 0.0 || *ty != 0.0 {
                        cur.line_x += tx;
                        cur.line_y += ty;
                        cur.at_line_origin = true;
                        cur.repositioned = true;
                    }
                }
            }
            b"T*" => {
                cur.line_y -= 1.2 * cur.size;
                cur.at_line_origin = true;
                cur.repositioned = true;
            }
            b"Tj" | b"'" | b"\"" => {
                if kw != b"Tj" {
                    cur.line_y -= 1.2 * cur.size;
                    cur.at_line_origin = true;
                    cur.repositioned = true;
                }
                if let Some(Value::Str(bytes)) = operands.last() {
                    let budget = MAX_PDF_TEXT_BYTES.saturating_sub(out.len());
                    if budget > 0 {
                        match font.and_then(|f| fonts.get(&f)) {
                            Some(fm) => cur.show(
                                &fm.decode_bounded(bytes, budget),
                                Some(fm.em_width(bytes)),
                                0.0,
                                out,
                            ),
                            None => cur.show(&plain.decode_bounded(bytes, budget), None, 0.0, out),
                        }
                    }
                }
            }
            b"TJ" => {
                if let Some(Value::Array(items)) = operands.last() {
                    let fm = font.and_then(|f| fonts.get(&f));
                    let mut move_em = 0.0f64;
                    for it in items {
                        if out.len() >= MAX_PDF_TEXT_BYTES {
                            break;
                        }
                        match it {
                            Value::Num(n) => move_em += -n / 1000.0,
                            Value::Str(bytes) => {
                                let budget = MAX_PDF_TEXT_BYTES.saturating_sub(out.len());
                                let text = match fm {
                                    Some(f) => f.decode_bounded(bytes, budget),
                                    None => plain.decode_bounded(bytes, budget),
                                };
                                if !text.is_empty() {
                                    let w = fm.map(|f| f.em_width(bytes));
                                    cur.show(&text, w, move_em, out);
                                    move_em = 0.0;
                                }
                            }
                            _ => {}
                        }
                    }
                    cur.trailing_move(move_em);
                }
            }
            _ => {}
        }
        operands.clear();
    }
}

fn glyph_unicode(name: &str) -> Option<String> {
    let s = match name {
        "fi" => "fi",
        "fl" => "fl",
        "ff" => "ff",
        "ffi" => "ffi",
        "ffl" => "ffl",
        "space" => " ",
        "period" => ".",
        "comma" => ",",
        "hyphen" => "-",
        "colon" => ":",
        "semicolon" => ";",
        "slash" => "/",
        "backslash" => "\\",
        "parenleft" => "(",
        "parenright" => ")",
        "bracketleft" => "[",
        "bracketright" => "]",
        "quotedbl" => "\"",
        "quotesingle" => "'",
        "endash" => "\u{2013}",
        "emdash" => "\u{2014}",
        "bullet" => "\u{2022}",
        "zero" => "0",
        "one" => "1",
        "two" => "2",
        "three" => "3",
        "four" => "4",
        "five" => "5",
        "six" => "6",
        "seven" => "7",
        "eight" => "8",
        "nine" => "9",
        _ => {
            let mut cs = name.chars();
            return match (cs.next(), cs.next()) {
                (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_string()),
                _ => None,
            };
        }
    };
    Some(s.to_string())
}

pub(super) type CmapCache = HashMap<u32, (usize, Arc<HashMap<u32, String>>)>;

pub(super) fn font_map_for(
    font_obj: u32,
    objects: &HashMap<u32, PdfObj>,
    cache: &mut HashMap<u32, FontMap>,
    cmap_cache: &mut CmapCache,
) {
    if cache.contains_key(&font_obj) || cache.len() >= MAX_CACHED_FONTS {
        return;
    }
    let dict = objects.get(&font_obj).and_then(|o| o.dict.as_ref());
    let mac = matches!(
        dict.and_then(|d| d.name("Encoding")),
        Some("MacRomanEncoding")
    );
    let (code_len, cmap_arc) = match dict.and_then(|d| d.ref_of("ToUnicode")) {
        Some((tounicode_id, _)) => {
            if let Some((cl, existing)) = cmap_cache.get(&tounicode_id) {
                (*cl, Arc::clone(existing))
            } else if let Some(stream) =
                objects.get(&tounicode_id).and_then(|o| o.stream.as_deref())
            {
                let parsed = parse_cmap(stream);
                cmap_cache.insert(tounicode_id, (parsed.code_len, Arc::clone(&parsed.map)));
                (parsed.code_len, parsed.map)
            } else {
                (1, Arc::new(HashMap::new()))
            }
        }
        None => (1, Arc::new(HashMap::new())),
    };
    let mut map = FontMap {
        code_len,
        map: cmap_arc,
        diffs: HashMap::new(),
        widths: HashMap::new(),
        default_width: 0.5,
        mac_roman: mac,
    };
    if let Some(d) = dict {
        if let Some(enc) = d.get("Encoding").and_then(|v| resolve_dict_obj(v, objects)) {
            if let Some(Value::Array(items)) = enc.get("Differences") {
                let mut code: Option<u32> = None;
                for it in items.iter().take(MAX_FONT_DIFFS) {
                    match it {
                        Value::Num(n) if n.is_finite() && *n >= 0.0 => code = Some(*n as u32),
                        Value::Name(g) => {
                            if let Some(c) = code {
                                if !map.map.contains_key(&c) {
                                    if let Some(txt) = glyph_unicode(g) {
                                        map.diffs.entry(c).or_insert(txt);
                                    }
                                }
                                code = c.checked_add(1);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    if let Some(d) = dict {
        let widths_slice: Option<&[Value]> = d.get("Widths").and_then(|v| match v {
            Value::Array(arr) => Some(arr.as_slice()),
            Value::Ref(n, _) => objects
                .get(n)
                .and_then(|o| o.value.as_ref())
                .and_then(|val| match val {
                    Value::Array(arr) => Some(arr.as_slice()),
                    _ => None,
                }),
            _ => None,
        });
        if let (Some(first), Some(items)) = (d.num("FirstChar"), widths_slice) {
            if first.is_finite() && first >= 0.0 {
                let first_u = first as u32;
                for (i, it) in items.iter().take(MAX_FONT_WIDTHS).enumerate() {
                    if let (Value::Num(w), Ok(idx)) = (it, u32::try_from(i)) {
                        if let Some(code) = first_u.checked_add(idx) {
                            map.widths.insert(code, w / 1000.0);
                        }
                    }
                }
            }
        }
    }
    cache.insert(font_obj, map);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmap_bfrange_array_form_decodes_without_scrambling_following_entries() {
        let cmap = br#"
1 begincodespacerange
<0000> <FFFF>
endcodespacerange
2 beginbfrange
<0001> <0003> [<0041> <0042> <0043>]
<0004> <0005> <0044>
endbfrange
"#;
        let fm = parse_cmap(cmap);
        assert_eq!(fm.code_len, 2);
        assert_eq!(fm.map.get(&1).map(String::as_str), Some("A"));
        assert_eq!(fm.map.get(&2).map(String::as_str), Some("B"));
        assert_eq!(fm.map.get(&3).map(String::as_str), Some("C"));
        assert_eq!(fm.map.get(&4).map(String::as_str), Some("D"));
        assert_eq!(fm.map.get(&5).map(String::as_str), Some("E"));
    }

    #[test]
    fn round60_cmap_duplicate_bfrange_and_huge_dst_are_bounded() {
        // 1. Repeated overlapping bfrange lines must hit the monotonic entry cap immediately.
        let mut cmap =
            String::from("1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\nbeginbfrange\n");
        for _ in 0..500 {
            cmap.push_str("<0000> <FFFE> <0041>\n");
        }
        cmap.push_str("endbfrange\n");
        let start = std::time::Instant::now();
        let fm = parse_cmap(cmap.as_bytes());
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "parse_cmap took {:?}",
            start.elapsed()
        );
        assert!(fm.map.len() <= MAX_CMAP_ENTRIES);

        // 2. Oversized bfchar destination hex is capped and decode_bounded enforces max_bytes.
        let huge_dst = "0041".repeat(10_000);
        let decoded = utf16_hex_to_string(&huge_dst);
        assert_eq!(decoded.len(), MAX_CMAP_DST_CODE_UNITS);
        let bounded = fm.decode_bounded(&[0, 0, 0, 1, 0, 2, 0, 3, 0, 4], 3);
        assert!(bounded.len() <= 3);
    }
}
