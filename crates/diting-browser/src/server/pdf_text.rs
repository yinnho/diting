//! Salvage-grade PDF text extraction.
//!
//! Parses just enough of the file to walk the page tree and replay the
//! text-showing operators (`Tj`/`TJ`/`'`/`"`), decoding string bytes through
//! each font's ToUnicode CMap (cp1252 fallback when a font ships none, with
//! `/Differences` glyph names filling the codes the CMap leaves blank).
//! TeX-toolchain PDFs position words with moves instead of space glyphs, so
//! the interpreter also tracks the text line origin (`Tm`/`Td`) and turns
//! inter-word moves into spaces, wrapped lines into paragraph joins —
//! without that, "Attention Is All You Need" extracts as one camel hump. Not
//! a renderer: stream order is the reading order, which for pdftex/InDesign
//! output matches the common extractors closely enough for n-gram recall
//! scoring.
//!
//! Why salvage and not xref-driven: benchmark PDFs are PDF 1.5 hybrids —
//! cross-reference streams plus object streams (`/ObjStm`) holding a third of
//! the objects compressed. Linear-scanning `N G obj … endobj` covers the
//! uncompressed half; expanding the object streams recovers the rest, and no
//! xref table has to be trusted. `endstream` inside compressed data is warded
//! off by honouring a numeric `/Length` first and zlib-validating the slice.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;

mod interpret;
use interpret::{font_map_for, interpret_content, FontMap};

/// Extract text from a PDF, or `None` when nothing parseable came out.
pub fn pdf_to_text(bytes: &[u8]) -> Option<String> {
    if !bytes.starts_with(b"%PDF") {
        return None;
    }
    let mut objects = HashMap::new();
    let mut total_inflated = 0usize;
    scan_objects(bytes, &mut objects, &mut total_inflated);
    if objects.is_empty() {
        return None;
    }
    expand_object_streams(&mut objects);

    let mut pages = Vec::new();
    let mut walk = PageWalkBudget::default();
    let catalog = objects.values().find_map(|o| {
        o.dict
            .as_ref()
            .filter(|d| d.name("Type") == Some("Catalog"))
    });
    match catalog.and_then(|c| c.ref_of("Pages")) {
        Some((root, _)) => collect_pages(root, &objects, None, &mut pages, &mut walk, 0),
        None => {
            // Truncated headless PDF (benchmark serves one: no /Catalog, no
            // xref, cut mid-file). Every surviving /Type /Page in object
            // order — for TeX-toolchain output that is page order.
            let mut nums: Vec<u32> = objects
                .iter()
                .filter(|(_, o)| {
                    o.dict
                        .as_ref()
                        .is_some_and(|d| d.name("Type") == Some("Page"))
                })
                .map(|(n, _)| *n)
                .collect();
            nums.sort_unstable();
            for n in nums {
                if walk.exhausted(&pages) {
                    break;
                }
                collect_pages(n, &objects, None, &mut pages, &mut walk, 0);
            }
        }
    }
    if pages.is_empty() {
        return None;
    }

    // Font decode tables: resource name (e.g. "F1") is page-scoped, but the
    // underlying font objects are file-unique — decode by object number so
    // every page shares the work.
    let mut fonts: HashMap<u32, FontMap> = HashMap::new();
    let mut cmaps: HashMap<u32, (usize, std::sync::Arc<HashMap<u32, String>>)> = HashMap::new();
    let mut out = String::new();
    let debug =
        diting::env_knobs::parse_env_bool(std::env::var("DITING_PDF_DEBUG").ok().as_deref(), false);
    if debug {
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!(
                "pdf_text: {} objects, {} pages\n",
                objects.len(),
                pages.len()
            ),
        );
    }
    for page in &pages {
        if out.len() >= MAX_PDF_TEXT_BYTES {
            break;
        }
        let mut content = Vec::new();
        for c in &page.contents {
            content.extend_from_slice(c);
        }
        if content.is_empty() {
            continue;
        }
        // Resolve ToUnicode tables on first use per font object.
        for font_obj in page.fonts.values() {
            font_map_for(*font_obj, &objects, &mut fonts, &mut cmaps);
            if debug {
                if let Some(m) = fonts.get(font_obj) {
                    let d = objects.get(font_obj).and_then(|o| o.dict.as_ref());
                    let w = match d.and_then(|d| d.get("Widths")) {
                        Some(Value::Array(_)) => "inline".to_string(),
                        Some(Value::Ref(n, _)) => {
                            match objects.get(n).and_then(|o| o.value.as_ref()) {
                                Some(Value::Array(_)) => format!("ref{n}:array"),
                                other => format!("ref{n}:{other:?}"),
                            }
                        }
                        other => format!("{other:?}"),
                    };
                    let _ = std::io::Write::write_fmt(
                        &mut std::io::stderr(),
                        format_args!(
                            "  font {font_obj}: {} entries, code_len {}, widths {}, base={:?}, Widths={}\n",
                            m.map.len(),
                            m.code_len,
                            m.widths.len(),
                            d.and_then(|d| d.name("BaseFont")),
                            w
                        ),
                    );
                }
            }
        }
        interpret_content(&content, &page.fonts, &mut fonts, &mut out);
        out.push_str("\n\n");
    }
    let text = normalize(&out);
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

// ---------------------------------------------------------------- objects

#[derive(Default, Debug)]
pub(super) struct PdfObj {
    pub(super) dict: Option<PdfDict>,
    /// Non-dict object body — `/Widths 17 0 R` points at a bare `[ … ]`.
    pub(super) value: Option<Value>,
    /// Stream bytes, already decompressed when the filter was FlateDecode.
    pub(super) stream: Option<Vec<u8>>,
}

#[derive(Default, Debug, Clone)]
pub(super) struct PdfDict {
    entries: HashMap<String, Value>,
}

impl PdfDict {
    pub(super) fn get(&self, key: &str) -> Option<&Value> {
        self.entries.get(key)
    }
    pub(super) fn name(&self, key: &str) -> Option<&str> {
        match self.get(key) {
            Some(Value::Name(n)) => Some(n.as_str()),
            _ => None,
        }
    }
    pub(super) fn num(&self, key: &str) -> Option<f64> {
        match self.get(key) {
            Some(Value::Num(n)) => Some(*n),
            _ => None,
        }
    }
    pub(super) fn ref_of(&self, key: &str) -> Option<(u32, u32)> {
        match self.get(key) {
            Some(Value::Ref(n, g)) => Some((*n, *g)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) enum Value {
    Name(String),
    Str(Vec<u8>),
    Num(f64),
    Ref(u32, u32),
    Bool,
    Null,
    Array(Vec<Value>),
    Dict(PdfDict),
}

/// Linear scan for `N G obj … endobj`, storing each object's dictionary and
/// (decompressed) stream.
fn scan_objects(bytes: &[u8], objects: &mut HashMap<u32, PdfObj>, total_inflated: &mut usize) {
    let mut pos = 0;
    while let Some(at) = find(bytes, pos, b"obj") {
        // `obj` must follow `N G ` — walk back over two integers. The one
        // hugging `obj` is the generation; the one before it is the number.
        let (gen, _after_gen) = match trailing_number_before(bytes, at) {
            Some(x) => x,
            None => {
                pos = at + 3;
                continue;
            }
        };
        let (num, after_num) = match trailing_number_before(bytes, _after_gen) {
            Some(x) => x,
            None => {
                pos = at + 3;
                continue;
            }
        };
        let _ = after_num;
        let mut lex = Lexer {
            b: bytes,
            pos: at + 3,
        };
        lex.skip_ws();
        let mut value = None;
        let dict = match lex.parse_value() {
            Some(Value::Dict(d)) => Some(d),
            Some(v) => {
                value = Some(v);
                None
            }
            None => None,
        };
        let mut obj = PdfObj {
            dict,
            value,
            ..Default::default()
        };
        lex.skip_ws();
        if lex.starts_with(b"stream") {
            if let Some(stream) = slice_stream(&lex, bytes, obj.dict.as_ref(), total_inflated) {
                obj.stream = Some(stream);
            }
        }
        let num_key = num as u32;
        // Linearized files repeat first-page objects (content stream in the
        // head section, page dict in the main body). First occurrence wins,
        // but a dict that arrives late merges into a stream-bearing entry —
        // that dict is the page object that references the stream.
        match objects.entry(num_key) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert(obj);
            }
            std::collections::hash_map::Entry::Occupied(mut o) => {
                if o.get().stream.is_some()
                    && o.get().dict.is_none()
                    && obj.stream.is_none()
                    && obj.dict.is_some()
                {
                    o.get_mut().dict = obj.dict;
                }
            }
        }
        // Skip past this object; endobj hunt is unreliable inside binary, so
        // jump over the stream when present.
        pos = find(bytes, at + 3, b"endobj")
            .map(|e| e + 6)
            .unwrap_or(bytes.len());
        let _ = gen;
    }
}

/// The integer that ends right before `at` (ignoring one space). Returns
/// (value, start-of-that-integer).
fn trailing_number_before(bytes: &[u8], at: usize) -> Option<(usize, usize)> {
    let mut i = at;
    while i > 0 && (bytes[i - 1] == b' ') {
        i -= 1;
    }
    let end = i;
    while i > 0 && bytes[i - 1].is_ascii_digit() {
        i -= 1;
    }
    if i == end {
        return None;
    }
    let n: usize = std::str::from_utf8(&bytes[i..end]).ok()?.parse().ok()?;
    Some((n, i))
}

fn slice_stream(
    lex: &Lexer,
    bytes: &[u8],
    dict: Option<&PdfDict>,
    total_inflated: &mut usize,
) -> Option<Vec<u8>> {
    let mut start = lex.pos.saturating_add(6); // past `stream`
    if start > bytes.len() {
        return None;
    }
    while start < bytes.len() && (bytes[start] == b'\r' || bytes[start] == b'\n') {
        start += 1;
    }
    let raw: &[u8] = match dict.and_then(|d| d.num("Length")) {
        Some(len) if len.is_finite() && len >= 0.0 => {
            let end = start.saturating_add(len as usize).min(bytes.len());
            &bytes[start..end]
        }
        _ => {
            let end = find(bytes, start, b"endstream")?;
            let mut e = end;
            // strip the EOL that precedes endstream
            while e > start && (bytes[e - 1] == b'\n' || bytes[e - 1] == b'\r') {
                e -= 1;
            }
            &bytes[start..e]
        }
    };
    decode_stream(raw, dict, total_inflated)
}

fn decode_stream(
    raw: &[u8],
    dict: Option<&PdfDict>,
    total_inflated: &mut usize,
) -> Option<Vec<u8>> {
    let remaining_total = MAX_PDF_TOTAL_INFLATE_BYTES.saturating_sub(*total_inflated);
    if remaining_total == 0 {
        return None;
    }
    let filter = dict.and_then(|d| d.name("Filter")).map(|s| s.to_string());
    let decoded = match filter.as_deref() {
        None | Some("Identity") => Some(raw[..raw.len().min(remaining_total)].to_vec()),
        // Best-effort: a stream whose declared /Length overshot into the
        // next object still decodes up to the corruption — keep that prefix
        // (linear cost) instead of retrying shorter slices (quadratic).
        Some("FlateDecode") => inflate_best_effort(raw, remaining_total),
        // DCTDecode/CCITTFaxDecode/JBIG2 are images — no text to lose.
        Some(_) => None,
    }?;
    *total_inflated = total_inflated.saturating_add(decoded.len());
    Some(decoded)
}

/// Hard caps on inflated PDF streams and extracted text so a crafted zip-bomb
/// or multi-stream / DAG-page PDF cannot OOM or wedge `/fetch` text extraction.
const MAX_PDF_INFLATE_BYTES: usize = 16 * 1024 * 1024;
const MAX_PDF_TOTAL_INFLATE_BYTES: usize = 64 * 1024 * 1024;
const MAX_PDF_PAGES: usize = 10_000;
const MAX_PDF_PAGE_VISITS: usize = 50_000;
const MAX_PDF_TOTAL_CONTENT_BYTES: usize = 64 * 1024 * 1024;
pub(super) const MAX_PDF_TEXT_BYTES: usize = 16 * 1024 * 1024;
const MAX_PDF_PARSE_DEPTH: usize = 64;

/// Inflate everything the decoder manages before any corruption; `None`
/// only when not a byte came out.
fn inflate_best_effort(raw: &[u8], budget: usize) -> Option<Vec<u8>> {
    let cap = MAX_PDF_INFLATE_BYTES.min(budget);
    let mut out = Vec::new();
    let mut z = flate2::read::ZlibDecoder::new(raw);
    let mut buf = [0u8; 16384];
    loop {
        let remaining = cap.saturating_sub(out.len());
        if remaining == 0 {
            break;
        }
        let want = buf.len().min(remaining);
        match z.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Expand `/Type /ObjStm` streams into the object table. Objects inside an
/// object stream may not themselves be streams (spec), so dicts land whole.
fn expand_object_streams(objects: &mut HashMap<u32, PdfObj>) {
    const MAX_OBJSTM_EXPANDED_OBJECTS: usize = 65_536;
    const MAX_OBJSTM_PARSED_BYTES: usize = 32 * 1024 * 1024;
    let streams: Vec<(u32, Vec<u8>, usize, usize)> = objects
        .iter()
        .filter(|(_, o)| {
            o.dict
                .as_ref()
                .is_some_and(|d| d.name("Type") == Some("ObjStm"))
        })
        .filter_map(|(num, o)| {
            let d = o.dict.as_ref()?;
            let n_f = d.num("N")?;
            let first_f = d.num("First")?;
            if !n_f.is_finite() || n_f < 0.0 || !first_f.is_finite() || first_f < 0.0 {
                return None;
            }
            let s = o.stream.as_ref()?;
            let n = (n_f as usize).min(s.len()).min(MAX_OBJSTM_EXPANDED_OBJECTS);
            let first = first_f as usize;
            Some((*num, s.clone(), n, first))
        })
        .collect();
    let mut total_expanded = 0usize;
    let mut total_parsed_bytes = 0usize;
    for (_num, body, count, first) in streams {
        if total_expanded >= MAX_OBJSTM_EXPANDED_OBJECTS
            || total_parsed_bytes >= MAX_OBJSTM_PARSED_BYTES
            || first >= body.len()
        {
            break;
        }
        let mut lex = Lexer {
            b: &body[..first],
            pos: 0,
        };
        let mut placements: Vec<(u32, usize)> = Vec::with_capacity(count.min(4_096));
        let mut prev_off: Option<usize> = None;
        for _ in 0..count {
            if total_expanded + placements.len() >= MAX_OBJSTM_EXPANDED_OBJECTS {
                break;
            }
            let Some(Value::Num(onum)) = lex.parse_value() else {
                break;
            };
            let Some(Value::Num(off)) = lex.parse_value() else {
                break;
            };
            if !onum.is_finite() || onum < 0.0 || !off.is_finite() || off < 0.0 {
                break;
            }
            let off_u = off as usize;
            // Enforce strictly increasing offsets (PDF 1.7 §7.5.7) so duplicate
            // or overlapping `off` entries cannot re-parse the same megabyte
            // dict hundreds of thousands of times (quadratic OOM/CPU bomb).
            if prev_off.is_some_and(|prev| off_u <= prev) {
                continue;
            }
            if first.checked_add(off_u).is_none_or(|p| p >= body.len()) {
                continue;
            }
            prev_off = Some(off_u);
            placements.push((onum as u32, off_u));
        }
        for idx in 0..placements.len() {
            if total_expanded >= MAX_OBJSTM_EXPANDED_OBJECTS
                || total_parsed_bytes >= MAX_OBJSTM_PARSED_BYTES
            {
                break;
            }
            let (onum, off) = placements[idx];
            let pos = first + off;
            let end = placements
                .get(idx + 1)
                .map(|(_, next_off)| (first + *next_off).min(body.len()))
                .unwrap_or(body.len());
            if pos >= end {
                continue;
            }
            let mut sub = Lexer {
                b: &body[..end],
                pos,
            };
            if let Some(v) = sub.parse_value() {
                total_parsed_bytes = total_parsed_bytes.saturating_add(sub.pos.saturating_sub(pos));
                total_expanded += 1;
                let dict = match v {
                    Value::Dict(d) => Some(d),
                    _ => None,
                };
                // An ObjStm placement is structural truth; a linear-scan
                // false positive (compressed bytes happening to spell
                // "N 0 obj") must not shadow it. Fill a dict-less impostor.
                match objects.entry(onum) {
                    std::collections::hash_map::Entry::Vacant(vac) => {
                        vac.insert(PdfObj {
                            dict,
                            ..Default::default()
                        });
                    }
                    std::collections::hash_map::Entry::Occupied(mut occ) => {
                        if occ.get().dict.is_none() {
                            occ.get_mut().dict = dict;
                        }
                    }
                }
            }
        }
    }
}

// ------------------------------------------------------------------ lexer

pub(super) struct Lexer<'a> {
    pub(super) b: &'a [u8],
    pub(super) pos: usize,
}

impl<'a> Lexer<'a> {
    pub(super) fn skip_ws(&mut self) {
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            if c == b'%' {
                while self.pos < self.b.len() && self.b[self.pos] != b'\n' {
                    self.pos += 1;
                }
            } else if c.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn starts_with(&self, kw: &[u8]) -> bool {
        self.b.get(self.pos..).is_some_and(|s| s.starts_with(kw))
    }

    pub(super) fn parse_value(&mut self) -> Option<Value> {
        self.parse_value_depth(0)
    }

    fn parse_value_depth(&mut self, depth: usize) -> Option<Value> {
        if depth >= MAX_PDF_PARSE_DEPTH {
            return None;
        }
        self.skip_ws();
        let c = *self.b.get(self.pos)?;
        match c {
            b'<' if self.b.get(self.pos + 1) == Some(&b'<') => self.parse_dict(depth + 1),
            b'<' => self.parse_hex_string(),
            b'(' => self.parse_literal_string(),
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    match self.b.get(self.pos) {
                        Some(b']') => {
                            self.pos += 1;
                            return Some(Value::Array(items));
                        }
                        Some(_) => items.push(self.parse_value_depth(depth + 1)?),
                        None => return Some(Value::Array(items)),
                    }
                }
            }
            b'/' => self.parse_name(),
            b't' | b'f' | b'n' => self.parse_keyword(),
            b'+' | b'-' | b'.' | b'0'..=b'9' => self.parse_number_or_ref(),
            _ => {
                self.pos += 1;
                None
            }
        }
    }

    fn parse_dict(&mut self, depth: usize) -> Option<Value> {
        if depth >= MAX_PDF_PARSE_DEPTH {
            return None;
        }
        self.pos += 2; // <<
        let mut d = PdfDict::default();
        loop {
            self.skip_ws();
            match self.b.get(self.pos) {
                Some(b'>') if self.b.get(self.pos + 1) == Some(&b'>') => {
                    self.pos += 2;
                    return Some(Value::Dict(d));
                }
                Some(b'/') => {
                    let key = match self.parse_name()? {
                        Value::Name(n) => n,
                        _ => continue,
                    };
                    // A value may be absent (malformed); treat as Null.
                    let before = self.pos;
                    let v = self.parse_value_depth(depth + 1).unwrap_or(Value::Null);
                    if matches!(v, Value::Null) && before == self.pos {
                        self.pos += 1;
                    }
                    d.entries.insert(key, v);
                }
                Some(_) => {
                    self.pos += 1;
                }
                None => return Some(Value::Dict(d)),
            }
        }
    }

    fn parse_name(&mut self) -> Option<Value> {
        self.pos += 1; // /
        let start = self.pos;
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            if c.is_ascii_whitespace()
                || matches!(c, b'/' | b'<' | b'>' | b'[' | b']' | b'(' | b')')
            {
                break;
            }
            self.pos += 1;
        }
        if start == self.pos {
            return None;
        }
        Some(Value::Name(
            String::from_utf8_lossy(&self.b[start..self.pos]).into_owned(),
        ))
    }

    fn parse_hex_string(&mut self) -> Option<Value> {
        self.pos += 1; // <
        let start = self.pos;
        while self.pos < self.b.len() && self.b[self.pos] != b'>' {
            self.pos += 1;
        }
        let hex = &self.b[start..self.pos];
        if self.pos < self.b.len() {
            self.pos += 1; // >
        }
        let mut out = Vec::with_capacity(hex.len() / 2 + 1);
        let mut nib: Option<u8> = None;
        for &h in hex {
            let d = (h as char).to_digit(16);
            match (nib, d) {
                (Some(hi), Some(lo)) => {
                    out.push(hi * 16 + lo as u8);
                    nib = None;
                }
                (None, Some(lo)) => nib = Some(lo as u8),
                _ => {}
            }
        }
        if let Some(hi) = nib {
            out.push(hi * 16);
        }
        Some(Value::Str(out))
    }

    fn parse_literal_string(&mut self) -> Option<Value> {
        self.pos += 1; // (
        let mut out = Vec::new();
        let mut depth = 1usize;
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            match c {
                b'\\' => {
                    self.pos += 1;
                    let e = *self.b.get(self.pos)?;
                    match e {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' | b'f' => {}
                        b'0'..=b'7' => {
                            // up to three octal digits
                            let mut v = (e - b'0') as u32;
                            let mut k = 1;
                            while k < 3 && self.pos + 1 < self.b.len() {
                                let d = self.b[self.pos + 1];
                                if (b'0'..=b'7').contains(&d) {
                                    self.pos += 1;
                                    v = v * 8 + (d - b'0') as u32;
                                    k += 1;
                                } else {
                                    break;
                                }
                            }
                            out.push((v & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                    self.pos += 1;
                }
                b'(' => {
                    depth += 1;
                    out.push(c);
                    self.pos += 1;
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        self.pos += 1;
                        return Some(Value::Str(out));
                    }
                    out.push(c);
                    self.pos += 1;
                }
                _ => {
                    out.push(c);
                    self.pos += 1;
                }
            }
        }
        Some(Value::Str(out))
    }

    fn parse_keyword(&mut self) -> Option<Value> {
        let start = self.pos;
        while self.pos < self.b.len() && self.b[self.pos].is_ascii_alphabetic() {
            self.pos += 1;
        }
        match &self.b[start..self.pos] {
            b"true" => Some(Value::Bool),
            b"false" => Some(Value::Bool),
            b"null" => Some(Value::Null),
            _ => {
                self.pos = start;
                None
            }
        }
    }

    fn parse_number_or_ref(&mut self) -> Option<Value> {
        let start = self.pos;
        if matches!(self.b.get(self.pos), Some(b'+') | Some(b'-')) {
            self.pos += 1;
        }
        while self
            .b
            .get(self.pos)
            .is_some_and(|c| c.is_ascii_digit() || *c == b'.')
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.b[start..self.pos]).ok()?;
        let n: f64 = s.parse().ok()?;
        // `N G R` reference?
        let save = self.pos;
        self.skip_ws();
        if self.b[self.pos..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count()
            > 0
        {
            let gstart = self.pos;
            while self.pos < self.b.len() && self.b[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            let g: f64 = std::str::from_utf8(&self.b[gstart..self.pos])
                .ok()?
                .parse()
                .ok()?;
            self.skip_ws();
            if self.b.get(self.pos) == Some(&b'R')
                && !self
                    .b
                    .get(self.pos + 1)
                    .is_some_and(|c| c.is_ascii_alphabetic())
            {
                self.pos += 1;
                return Some(Value::Ref(n as u32, g as u32));
            }
        }
        self.pos = save;
        Some(Value::Num(n))
    }
}

// Byte-scan helper shared with the DOCX salvage family (docx_text.rs).
pub(super) fn find(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || from >= hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

// ------------------------------------------------------------------ pages

const MAX_PDF_TOTAL_FONT_ENTRIES: usize = 65_536;
const MAX_PAGE_CONTENT_STREAMS: usize = 256;

struct PageInfo {
    contents: Vec<Vec<u8>>,
    /// resource name → font object number (shared across DAG-revisited pages)
    fonts: std::sync::Arc<HashMap<String, u32>>,
}

#[derive(Default)]
struct PageWalkBudget {
    visiting: HashSet<u32>,
    visits: usize,
    content_bytes: usize,
    total_font_entries: usize,
    font_maps: HashMap<u32, std::sync::Arc<HashMap<String, u32>>>,
}

impl PageWalkBudget {
    fn exhausted(&self, pages: &[PageInfo]) -> bool {
        pages.len() >= MAX_PDF_PAGES
            || self.visits >= MAX_PDF_PAGE_VISITS
            || self.content_bytes >= MAX_PDF_TOTAL_CONTENT_BYTES
    }
}

fn collect_pages<'a>(
    node: u32,
    objects: &'a HashMap<u32, PdfObj>,
    inherited: Option<&'a PdfDict>,
    out: &mut Vec<PageInfo>,
    walk: &mut PageWalkBudget,
    depth: usize,
) {
    if depth > 64 || walk.exhausted(out) || !walk.visiting.insert(node) {
        return;
    }
    walk.visits += 1;
    let Some(obj) = objects.get(&node) else {
        walk.visiting.remove(&node);
        return;
    };
    let Some(dict) = obj.dict.as_ref() else {
        walk.visiting.remove(&node);
        return;
    };
    let resources: Option<&'a PdfDict> = dict
        .get("Resources")
        .and_then(|v| resolve_dict_ref(v, objects))
        .or(inherited);
    match dict.name("Type") {
        Some("Page") => {
            let mut contents = Vec::new();
            let mut push_stream = |s: &Vec<u8>| {
                if s.is_empty() || contents.len() >= MAX_PAGE_CONTENT_STREAMS {
                    return;
                }
                if walk.content_bytes.saturating_add(s.len()) <= MAX_PDF_TOTAL_CONTENT_BYTES {
                    walk.content_bytes += s.len();
                    contents.push(s.clone());
                }
            };
            match dict.get("Contents") {
                Some(Value::Ref(n, _)) => {
                    if let Some(s) = objects.get(n).and_then(|o| o.stream.as_ref()) {
                        push_stream(s);
                    }
                }
                Some(Value::Array(items)) => {
                    for it in items.iter().take(MAX_PAGE_CONTENT_STREAMS) {
                        if let Value::Ref(n, _) = it {
                            if let Some(s) = objects.get(n).and_then(|o| o.stream.as_ref()) {
                                push_stream(s);
                            }
                        }
                    }
                }
                _ => {}
            }
            let fonts = if let Some(res) = resources {
                match res.get("Font") {
                    Some(Value::Ref(font_dict_id, _)) => {
                        if let Some(cached) = walk.font_maps.get(font_dict_id) {
                            std::sync::Arc::clone(cached)
                        } else {
                            let mut map = HashMap::new();
                            if let Some(fd) =
                                objects.get(font_dict_id).and_then(|o| o.dict.as_ref())
                            {
                                for (name, v) in &fd.entries {
                                    if walk.total_font_entries >= MAX_PDF_TOTAL_FONT_ENTRIES {
                                        break;
                                    }
                                    if let Value::Ref(n, _) = v {
                                        map.insert(name.clone(), *n);
                                        walk.total_font_entries += 1;
                                    }
                                }
                            }
                            let arc = std::sync::Arc::new(map);
                            walk.font_maps
                                .insert(*font_dict_id, std::sync::Arc::clone(&arc));
                            arc
                        }
                    }
                    Some(Value::Dict(fd)) => {
                        let mut map = HashMap::new();
                        for (name, v) in &fd.entries {
                            if walk.total_font_entries >= MAX_PDF_TOTAL_FONT_ENTRIES {
                                break;
                            }
                            if let Value::Ref(n, _) = v {
                                map.insert(name.clone(), *n);
                                walk.total_font_entries += 1;
                            }
                        }
                        std::sync::Arc::new(map)
                    }
                    _ => std::sync::Arc::new(HashMap::new()),
                }
            } else {
                std::sync::Arc::new(HashMap::new())
            };
            out.push(PageInfo { contents, fonts });
        }
        Some("Pages") => {
            if let Some(Value::Array(kids)) = dict.get("Kids") {
                for kid in kids {
                    if walk.exhausted(out) {
                        break;
                    }
                    if let Value::Ref(n, _) = kid {
                        collect_pages(*n, objects, resources, out, walk, depth + 1);
                    }
                }
            }
        }
        _ => {}
    }
    walk.visiting.remove(&node);
}

fn resolve_dict_ref<'a>(v: &'a Value, objects: &'a HashMap<u32, PdfObj>) -> Option<&'a PdfDict> {
    match v {
        Value::Dict(d) => Some(d),
        Value::Ref(n, _) => objects.get(n).and_then(|o| o.dict.as_ref()),
        _ => None,
    }
}

/// Resolve a dict value, following one indirect-reference hop — `/Resources
/// 5835 0 R` and `/Font 5836 0 R` are usually indirect, and the referenced
/// object may itself have come out of an object stream.
pub(super) fn resolve_dict_obj(v: &Value, objects: &HashMap<u32, PdfObj>) -> Option<PdfDict> {
    match v {
        Value::Dict(d) => Some(d.clone()),
        Value::Ref(n, _) => objects.get(n).and_then(|o| o.dict.clone()),
        _ => None,
    }
}

// Whitespace/control squash shared with the DOCX salvage family.
pub(super) fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = 0;
    for ch in s.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            blank += 1;
            if blank <= 2 {
                out.push(ch);
            }
        } else {
            blank = 0;
            if ch.is_control() {
                out.push(' ');
            } else {
                out.push(ch);
            }
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pdf_with(content: &str, tounicode: &str) -> Vec<u8> {
        let cmap = tounicode.as_bytes().to_vec();
        let stream = content.as_bytes().to_vec();
        format!(
            "%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
             2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
             3 0 obj\n<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n\
             4 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n\
             5 0 obj\n<< /Type /Font /Subtype /Type1 /ToUnicode 6 0 R >>\nendobj\n\
             6 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n\
             trailer\n<< /Root 1 0 R >>\n%%EOF\n",
            stream.len(),
            content,
            cmap.len(),
            tounicode
        )
        .into_bytes()
    }

    #[test]
    fn extracts_simple_text_with_tounicode() {
        let pdf = pdf_with(
            "BT /F1 12 Tf (Hi) Tj ( there) Tj ET",
            "/CMapType 2 def\n1 begincodespacerange\n<00> <ff>\nendcodespacerange\n\
             1 beginbfchar\n<48> <0048>\n<69> <0069>\n<20> <0020>\n\
             <74> <0074>\n<68> <0068>\n<65> <0065>\n<72> <0072>\nendbfchar",
        );
        let text = pdf_to_text(&pdf).unwrap();
        assert!(text.contains("Hi there"), "got: {text:?}");
    }

    #[test]
    fn tj_array_and_fallback_decode() {
        let pdf = pdf_with("BT /F1 12 Tf [(A) -20 (B)] TJ ET", "");
        let text = pdf_to_text(&pdf).unwrap();
        assert!(text.contains("AB"), "got: {text:?}");
    }

    /// macOS Quartz PDFs declare `/Encoding /MacRomanEncoding`, where
    /// 0xDE/0xDF are the fi/fl ligatures — cp1252 reads them as Þ/þ.
    #[test]
    fn mac_roman_encoding_decodes_ligatures() {
        let content = "BT /F1 12 Tf (simple PDF ) Tj <DE> Tj (le) Tj ET";
        let stream = content.as_bytes().to_vec();
        let pdf = format!(
            "%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
             2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
             3 0 obj\n<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n\
             4 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n\
             5 0 obj\n<< /Type /Font /Subtype /TrueType /Encoding /MacRomanEncoding >>\nendobj\n\
             trailer\n<< /Root 1 0 R >>\n%%EOF\n",
            stream.len(),
            content,
        )
        .into_bytes();
        let text = pdf_to_text(&pdf).unwrap();
        assert!(text.contains("simple PDF file"), "got: {text:?}");
    }

    #[test]
    fn rejects_non_pdf() {
        assert!(pdf_to_text(b"<html>not a pdf</html>").is_none());
    }

    /// pdftex emits words as TJ fragments with move numbers instead of space
    /// glyphs — the numbers ARE the spaces.
    #[test]
    fn tj_word_gaps_become_spaces() {
        let pdf = pdf_with(
            "BT /F1 10 Tf [(The) -300 (goal) -300 (of) -300 (reducing)] TJ ET",
            "",
        );
        let text = pdf_to_text(&pdf).unwrap();
        assert!(text.contains("The goal of reducing"), "got: {text:?}");
    }

    /// Small adjustments are kerning, not words.
    #[test]
    fn tj_kerning_stays_glued() {
        let pdf = pdf_with("BT /F1 10 Tf [(A) -20 (V) -20 (A)] TJ ET", "");
        let text = pdf_to_text(&pdf).unwrap();
        assert!(text.contains("AVA"), "got: {text:?}");
    }

    /// Per-word `Td` positioning on the same line (dvips style). `Td` offsets
    /// are from the previous line origin, so the moves are large even for a
    /// one-word gap.
    #[test]
    fn td_word_moves_become_spaces() {
        let pdf = pdf_with(
            "BT /F1 10 Tf (The) Tj 20 0 Td (goal) Tj 24 0 Td (of) Tj ET",
            "",
        );
        let text = pdf_to_text(&pdf).unwrap();
        assert!(text.contains("The goal of"), "got: {text:?}");
    }

    /// A sentence wrapped across two lines of the same column must come back
    /// joined — verbatim fact checks span the wrap.
    #[test]
    fn wrapped_line_joins_paragraph() {
        let pdf = pdf_with(
            "BT /F1 10 Tf 1 0 0 1 50 700 Tm (forms the) Tj ET \
             BT /F1 10 Tf 1 0 0 1 50 686 Tm (foundation) Tj ET",
            "",
        );
        let text = pdf_to_text(&pdf).unwrap();
        assert!(text.contains("forms the foundation"), "got: {text:?}");
    }

    /// Same baseline but a distant column start: a line break, not a wall of
    /// spaces.
    #[test]
    fn column_switch_breaks_line() {
        let pdf = pdf_with(
            "BT /F1 10 Tf 1 0 0 1 50 700 Tm (alpha) Tj ET \
             BT /F1 10 Tf 1 0 0 1 300 700 Tm (beta) Tj ET",
            "",
        );
        let text = pdf_to_text(&pdf).unwrap();
        assert!(text.contains("alpha\nbeta"), "got: {text:?}");
    }

    /// Ligature codes live in `/Differences` when the font ships no
    /// ToUnicode; cp1252 alone decodes 0xDE as Þ ("PDF Þle").
    #[test]
    fn differences_map_ligatures() {
        let content = "BT /F1 12 Tf (PDF ) Tj <DE> Tj (le) Tj ET";
        let stream = content.as_bytes().to_vec();
        let pdf = format!(
            "%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
             2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
             3 0 obj\n<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n\
             4 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n\
             5 0 obj\n<< /Type /Font /Subtype /Type1 /Encoding << /Type /Encoding /Differences [222 /fi /fl] >> >>\nendobj\n\
             trailer\n<< /Root 1 0 R >>\n%%EOF\n",
            stream.len(),
            content,
        )
        .into_bytes();
        let text = pdf_to_text(&pdf).unwrap();
        assert!(text.contains("PDF file"), "got: {text:?}");
    }

    /// Real-fixture smoke test — opt-in via env because the fixture lives
    /// outside the repo (2MB arXiv paper). Skipped when unset.
    #[test]
    fn salvage_against_local_fixture() {
        let Ok(path) = std::env::var("DITING_PDF_FIXTURE") else {
            return;
        };
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(_) => return,
        };
        let text = if bytes.starts_with(b"PK\x03\x04") {
            crate::server::docx_text::docx_to_text(&bytes).expect("fixture must extract")
        } else {
            pdf_to_text(&bytes).expect("fixture must extract")
        };
        assert!(!text.trim().is_empty(), "extraction empty");
        if let Ok(dump) = std::env::var("DITING_PDF_DUMP") {
            let _ = std::fs::write(&dump, &text);
            eprintln!("dumped {} chars to {dump}", text.len());
            return;
        }
        assert!(text.len() > 10_000, "len {}", text.len());
        let compact: String = text
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        assert!(
            compact.contains("attentionisallyouneed"),
            "title missing in compact form"
        );
    }

    #[test]
    fn malformed_pdfs_do_not_panic_oom_or_overflow() {
        // 1. Unclosed hex string at EOF previously pushed `pos` past `b.len()` and panicked in `starts_with`.
        assert!(pdf_to_text(b"%PDF-1.4\n1 0 obj\n<abc").is_none());

        // 2. Deeply nested arrays/dicts previously overflowed the native stack.
        let mut deep = b"%PDF-1.4\n1 0 obj\n".to_vec();
        deep.extend(std::iter::repeat_n(b'[', 4096));
        deep.extend(std::iter::repeat_n(b']', 4096));
        assert!(pdf_to_text(&deep).is_none());

        // 3. Adversarial ObjStm /N count previously OOM-preallocated 32GB+.
        let objstm = b"%PDF-1.4\n1 0 obj\n<< /Type /ObjStm /N 2147483647 /First 0 /Length 4 >>\nstream\n1 0\nendstream\nendobj\n";
        assert!(pdf_to_text(objstm).is_none());

        // 4. ToUnicode CMap bfrange near u32::MAX previously panicked on overflow.
        let cmap = "beginbfrange\n<0000> <0002> <FFFFFFFF>\nendbfrange\n";
        let pdf = format!(
            "%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
             2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n\
             3 0 obj\n<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n\
             4 0 obj\n<< /Length 25 >>\nstream\nBT /F1 12 Tf <0001> Tj ET\nendstream\nendobj\n\
             5 0 obj\n<< /Type /Font /Subtype /Type0 /ToUnicode 6 0 R >>\nendobj\n\
             6 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n\
             trailer\n<< /Root 1 0 R >>\n%%EOF\n",
            cmap.len(),
            cmap
        )
        .into_bytes();
        let _ = pdf_to_text(&pdf);

        // 5. /Length 1e30 previously overflowed `start + len as usize` and panicked slicing `&bytes[start..end]`.
        let huge_len = b"%PDF-1.4\n1 0 obj\n<< /Length 1e30 >>\nstream\nabc\nendstream\nendobj\n";
        assert!(pdf_to_text(huge_len).is_none());

        // 6. Cyclic /Pages /Kids [2 0 R 2 0 R] previously spun 2^64 times; 30-level DAG OOM'd.
        let cyclic_pages = b"%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Kids [2 0 R 2 0 R] >> endobj\n";
        assert!(pdf_to_text(cyclic_pages).is_none());

        let mut dag = String::from("%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        for i in 2..32u32 {
            dag.push_str(&format!(
                "{i} 0 obj << /Type /Pages /Kids [{n} 0 R {n} 0 R] >> endobj\n",
                n = i + 1
            ));
        }
        dag.push_str("32 0 obj << /Type /Page /Contents 33 0 R >> endobj\n33 0 obj << /Length 14 >> stream\nBT (x) Tj ET\nendstream endobj\n");
        let _ = pdf_to_text(dag.as_bytes());

        // 7. /Differences and /FirstChar near u32::MAX previously panicked on u32 addition overflow.
        let u32_max_font = b"%PDF-1.4\n\
            1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
            2 0 obj << /Type /Pages /Kids [3 0 R] >> endobj\n\
            3 0 obj << /Type /Page /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >> endobj\n\
            4 0 obj << /Length 22 >> stream\nBT /F1 12 Tf (A) Tj ET\nendstream endobj\n\
            5 0 obj << /Type /Font /Encoding << /Differences [ 4294967295 /a /b ] >> /FirstChar 4294967295 /Widths [ 500 500 ] >> endobj\n";
        assert_eq!(pdf_to_text(u32_max_font).as_deref(), Some("A"));
    }

    #[test]
    fn round60_pdf_objstm_duplicate_offsets_and_cmap_bombs_bounded() {
        // 1. Duplicate/overlapping offsets in /ObjStm must not re-parse the same dict N times.
        let mut pairs = String::new();
        for onum in 10..210u32 {
            pairs.push_str(&format!("{onum} 0 "));
        }
        let first = pairs.len();
        let mut body = pairs.into_bytes();
        body.extend_from_slice(b"<< /Type /Page /Test 1 >>");
        let mut objects = HashMap::new();
        let mut d = PdfDict::default();
        d.entries
            .insert("Type".into(), Value::Name("ObjStm".into()));
        d.entries.insert("N".into(), Value::Num(200.0));
        d.entries.insert("First".into(), Value::Num(first as f64));
        objects.insert(
            1,
            PdfObj {
                dict: Some(d),
                stream: Some(body),
                value: None,
            },
        );
        expand_object_streams(&mut objects);
        // Only the first entry at offset 0 (obj 10) is expanded; duplicate offset-0 entries skipped.
        assert!(objects.contains_key(&10));
        assert!(!objects.contains_key(&11));
        assert!(!objects.contains_key(&209));
    }
}
