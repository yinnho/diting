//! Single-pass direct-into-[`DomTree`] fast HTML fragment & detached document parser.
//!
//! Handles clean, balanced, standard HTML fragments (e.g. TodoMVC templates,
//! Lit/Vue/Angular/Svelte templates with `<!-- ... -->` or `<?...>` comments,
//! SPA component renders, `DOMParser.parseFromString(..., "text/html")`) in a
//! single byte scan without constructing an intermediate `html5ever` `DomTree`
//! or running `import_children_from`.
//!
//! On **any** HTML5 edge case (abrupt/bogus-closed/unclosed comments, doctypes
//! in fragments, CDATA, special/table/form/select/script/style/template/SVG/
//! MathML tags, unclosed or misnested tags, implicit-close pairs like
//! `<p><div>` or `<a><a>`, non-void `/>`, NUL bytes, duplicate attributes, or
//! unknown/ambiguous named entities), cleanly discards its scratch buffer and
//! returns `None` so the caller falls back to full `html5ever` parsing with
//! 100% spec parity.

use std::cell::RefCell;

use diting_dom::diting_html5ever::{LocalName, QualName, local_name, ns};
use diting_dom::tree::{Attribute, BATCH_NONE, BatchNode};
use diting_dom::{DomTree, NodeData, NodeId};

use super::fast_html_tables::{
    ATTR_FLAG_ID, ATTR_FLAG_IS, ATTR_FLAG_NAMED, ATTR_FLAG_STYLE, ATTR_FLAG_TYPE, ATTR_NAME_TABLE,
    TAG_CHAR_TABLE, TAG_FLAG_A, TAG_FLAG_BTN, TAG_FLAG_CLOSES_P, TAG_FLAG_DD_DT, TAG_FLAG_DETAILS,
    TAG_FLAG_HEADING, TAG_FLAG_IMG, TAG_FLAG_INPUT, TAG_FLAG_LI, TAG_FLAG_P, TAG_FLAG_SELECT_OPT,
    TAG_HTML_FLAG_MASK, TagClass, contains_amp_cr_or_nul, find_bogus_comment_end, find_byte_fast,
    find_comment_end, find_stop_or_nul, find_text_or_attr_special, is_safe_context_tag,
    lookup_attr_name, lookup_start_tag,
};
use crate::dom_wrapper::{
    HTML_HAS_ANY_TAG, HTML_HAS_CUSTOM_ELEM, HTML_HAS_DETAILS, HTML_HAS_IMG, HTML_HAS_INPUT,
    HTML_HAS_RADIO_INPUT, HTML_HAS_SELECT_OPT, HTML_HAS_STYLE_ATTR,
};
use crate::layout_host::DomDetachedHtmlResult;

const HTML_NS_STR: &str = "http://www.w3.org/1999/xhtml";
const MAX_NESTING_DEPTH: usize = 128;

/// Byte masks for matching `tag>` packed in little-endian `u64` (`len` in `1..=7`).
const CLOSE_MASKS: [u64; 8] = [
    0,
    0x0000_0000_0000_FFFF,
    0x0000_0000_00FF_FFFF,
    0x0000_0000_FFFF_FFFF,
    0x0000_00FF_FFFF_FFFF,
    0x0000_FFFF_FFFF_FFFF,
    0x00FF_FFFF_FFFF_FFFF,
    0xFFFF_FFFF_FFFF_FFFF,
];

/// Compact 32-byte open-element stack entry storing saved parent child-list
/// cursors (flushed to `scratch.nodes` once on close) and a packed `tag>` word
/// for lowercase tags of length `<= 7` so closing tags avoid `bcmp` calls.
#[derive(Clone, Copy)]
struct OpenEntry {
    node_idx: u32,
    start: u32,
    parent_first_child: u32,
    parent_last_child: u32,
    parent_child_count: u32,
    len: u8,
    flags: u8,
    upper: bool,
    close_word: u64,
}

impl OpenEntry {
    #[inline(always)]
    fn raw<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        let s = self.start as usize;
        &bytes[s..s + self.len as usize]
    }

    #[inline(always)]
    fn eq_lower(&self, bytes: &[u8], lower: &[u8]) -> bool {
        let r = self.raw(bytes);
        if !self.upper {
            r == lower
        } else {
            r.eq_ignore_ascii_case(lower)
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FastParseStats {
    pub(crate) has_named_attr: bool,
    pub(crate) has_id_attr: bool,
    pub(crate) inline_style_count: usize,
    #[allow(dead_code)]
    pub(crate) has_style_attr: bool,
    pub(crate) html_flags: u16,
    pub(crate) has_is_attr: bool,
}

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

/// Check HTML5 implicit-close conflicts against currently open ancestor tags.
/// Called only when `(tag_flags as u8) & active_conflicts != 0`.
#[cold]
#[inline(never)]
fn has_implicit_close_conflict(
    bytes: &[u8],
    open_stack: &[OpenEntry],
    tag_flags: u16,
    open_p: u32,
    open_a: u32,
    open_btn: u32,
    open_heading: u32,
) -> bool {
    if open_p > 0 && (tag_flags & TAG_FLAG_CLOSES_P) != 0 {
        return true;
    }
    if (tag_flags & TAG_FLAG_A) != 0 {
        return open_a > 0;
    }
    if (tag_flags & TAG_FLAG_BTN) != 0 {
        return open_btn > 0;
    }
    if (tag_flags & TAG_FLAG_HEADING) != 0 {
        return open_heading > 0;
    }
    if (tag_flags & TAG_FLAG_LI) != 0 {
        for t in open_stack.iter().rev() {
            if t.eq_lower(bytes, b"li") {
                return true;
            }
            if t.eq_lower(bytes, b"ul") || t.eq_lower(bytes, b"ol") || t.eq_lower(bytes, b"menu") {
                break;
            }
        }
        return false;
    }
    if (tag_flags & TAG_FLAG_DD_DT) != 0 {
        for t in open_stack.iter().rev() {
            if t.eq_lower(bytes, b"dd") || t.eq_lower(bytes, b"dt") {
                return true;
            }
            if t.eq_lower(bytes, b"dl") {
                break;
            }
        }
    }
    false
}

/// Slice `&html[start..end]` without redundant UTF-8 char-boundary checks when
/// caller guarantees both boundaries are ASCII bytes or string endpoints.
#[inline(always)]
fn ascii_bounded_str(html: &str, start: usize, end: usize) -> &str {
    debug_assert!(html.is_char_boundary(start) && html.is_char_boundary(end));
    // SAFETY: `start <= end <= html.len()` and both boundaries lie on ASCII bytes or endpoints.
    unsafe { html.get_unchecked(start..end) }
}

/// Parse a quoted HTML attribute value starting just after the opening quote `q`.
#[inline(always)]
fn parse_quoted_attr_val<const NO_SPECIAL: bool>(
    html: &str,
    bytes: &[u8],
    start: usize,
    q: u8,
) -> Option<(String, usize)> {
    let len = bytes.len();
    // Ultra-fast 0-byte empty quoted value shortcut (e.g. `class=""`, `value=""`),
    // bypassing SIMD setup and lane-mask transfer completely.
    if start < len && bytes[start] == q {
        return Some((String::new(), start + 1));
    }
    if NO_SPECIAL {
        let hit = find_byte_fast(bytes, start, q);
        if hit >= len {
            return None;
        }
        return Some((ascii_bounded_str(html, start, hit).to_string(), hit + 1));
    }
    let hit = find_text_or_attr_special(bytes, start, q);
    if hit >= len {
        return None;
    }
    let b = bytes[hit];
    let (v_end, v_special) = if b == q {
        (hit, false)
    } else if b == 0 {
        return None;
    } else {
        let end = find_stop_or_nul(bytes, hit + 1, q);
        if end >= len || bytes[end] == 0 {
            return None;
        }
        (end, true)
    };
    let val = if v_special {
        decode_html_text_known_special(ascii_bounded_str(html, start, v_end))?
    } else {
        ascii_bounded_str(html, start, v_end).to_string()
    };
    Some((val, v_end + 1))
}

/// Decode common HTML5 character references and normalize `\r\n`/`\r` -> `\n`.
/// Caller guarantees `raw` contains no NUL bytes and at least one `&` or `\r`.
/// Returns `None` on any entity outside the exact fast table so callers fall
/// back cleanly to `html5ever`.
fn decode_html_text_known_special(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    let mut seg_start = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' {
            out.push_str(&raw[seg_start..i]);
            out.push('\n');
            i += 1;
            if i < bytes.len() && bytes[i] == b'\n' {
                i += 1;
            }
            seg_start = i;
            continue;
        }
        if b != b'&' {
            i += 1;
            continue;
        }
        // Literal '&' when at EOF or not followed by '#' or ASCII letter.
        let next = bytes.get(i + 1).copied();
        let Some(nb) = next else {
            i += 1;
            continue;
        };
        if nb != b'#' && !nb.is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        // Must have a ';' within 16 bytes for fast entities; else bail to html5ever.
        let scan_end = (i + 16).min(bytes.len());
        let semi_rel = bytes[i + 1..scan_end].iter().position(|&c| c == b';')?;
        let semi = i + 1 + semi_rel;
        let ent = &raw[i + 1..semi];
        let ch: char = if nb == b'#' {
            let num = &bytes[i + 2..semi];
            let cp = if let Some(&first) = num.first()
                && (first == b'x' || first == b'X')
            {
                let hex = &num[1..];
                if hex.is_empty() || hex.len() > 6 {
                    return None;
                }
                let mut acc = 0u32;
                for &c in hex {
                    let d = match c {
                        b'0'..=b'9' => (c - b'0') as u32,
                        b'a'..=b'f' => (c - b'a' + 10) as u32,
                        b'A'..=b'F' => (c - b'A' + 10) as u32,
                        _ => return None,
                    };
                    acc = (acc << 4) | d;
                }
                acc
            } else {
                if num.is_empty() || num.len() > 7 {
                    return None;
                }
                let mut acc = 0u32;
                for &c in num {
                    if !c.is_ascii_digit() {
                        return None;
                    }
                    acc = acc * 10 + (c - b'0') as u32;
                }
                acc
            };
            // Defer NUL, Windows-1252 C1 remaps (0x80..=0x9F), surrogates, and out-of-range.
            if cp == 0
                || (0x80..=0x9F).contains(&cp)
                || (0xD800..=0xDFFF).contains(&cp)
                || cp > 0x10_FFFF
            {
                return None;
            }
            char::from_u32(cp)?
        } else {
            match ent {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => '\u{00A0}',
                _ => return None,
            }
        };
        out.push_str(&raw[seg_start..i]);
        out.push(ch);
        i = semi + 1;
        seg_start = i;
    }
    out.push_str(&raw[seg_start..]);
    Some(out)
}

const NONE_IDX: u32 = BATCH_NONE;

struct FastParseScratch {
    nodes: Vec<BatchNode>,
    open_stack: Vec<OpenEntry>,
    attrs_buf: Vec<Attribute>,
    ids: Vec<NodeId>,
    top_roots: Vec<NodeId>,
    atom_data_id: LocalName,
    atom_data_priority: LocalName,
}

impl FastParseScratch {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            open_stack: Vec::with_capacity(16),
            attrs_buf: Vec::with_capacity(16),
            ids: Vec::new(),
            top_roots: Vec::new(),
            atom_data_id: LocalName::from("data-id"),
            atom_data_priority: LocalName::from("data-priority"),
        }
    }

    fn reset(&mut self) {
        self.nodes.clear();
        self.open_stack.clear();
        self.attrs_buf.clear();
        self.ids.clear();
        self.top_roots.clear();
        if self.nodes.capacity() > 8192 {
            self.nodes.shrink_to(2048);
        }
        if self.attrs_buf.capacity() > 64 {
            self.attrs_buf.shrink_to(16);
        }
        if self.ids.capacity() > 8192 {
            self.ids.shrink_to(2048);
        }
        if self.top_roots.capacity() > 4096 {
            self.top_roots.shrink_to(512);
        }
    }
}

thread_local! {
    static FAST_PARSE_SCRATCH: RefCell<FastParseScratch> = RefCell::new(FastParseScratch::new());
}

fn with_fast_scratch<R>(f: impl FnOnce(&mut FastParseScratch) -> R) -> R {
    FAST_PARSE_SCRATCH.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let res = f(&mut guard);
            guard.reset();
            res
        } else {
            let mut local = FastParseScratch::new();
            f(&mut local)
        }
    })
}

/// Core single-pass parser writing into flat reusable `FastParseScratch` nodes
/// (zero intermediate `DomTree`, zero `NodeData` cloning, zero rollback tombstones).
fn parse_into_scratch(scratch: &mut FastParseScratch, html: &str) -> Option<FastParseStats> {
    if html.len() > (u32::MAX as usize) {
        return None;
    }
    if !contains_amp_cr_or_nul(html.as_bytes()) {
        parse_into_scratch_inner::<true>(scratch, html)
    } else {
        parse_into_scratch_inner::<false>(scratch, html)
    }
}

fn parse_into_scratch_inner<const NO_SPECIAL: bool>(
    scratch: &mut FastParseScratch,
    html: &str,
) -> Option<FastParseStats> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    scratch.nodes.clear();
    scratch.open_stack.clear();
    scratch.attrs_buf.clear();
    let est = (len / 12).clamp(8, 4096);
    if scratch.nodes.capacity() < est {
        scratch.nodes.reserve(est);
    }
    let mut pos = 0usize;
    let mut cur_parent = NONE_IDX;
    let mut cur_first_child = NONE_IDX;
    let mut cur_last_child = NONE_IDX;
    let mut cur_child_count = 0u32;
    let mut stats = FastParseStats::default();
    let mut name_buf = [0u8; 64];
    let mut open_p: u32 = 0;
    let mut open_a: u32 = 0;
    let mut open_btn: u32 = 0;
    let mut open_heading: u32 = 0;
    let mut open_li: u32 = 0;
    let mut open_dd_dt: u32 = 0;
    let mut active_conflicts: u8 = 0;

    macro_rules! push_node {
        ($data:expr) => {{
            let idx = scratch.nodes.len() as u32;
            let prev_sibling = cur_last_child;
            if prev_sibling == NONE_IDX {
                cur_first_child = idx;
            } else if let Some(prev) = scratch.nodes.get_mut(prev_sibling as usize) {
                prev.next_sibling = idx;
            }
            cur_last_child = idx;
            cur_child_count = cur_child_count.saturating_add(1);
            scratch.nodes.push(BatchNode {
                data: $data,
                parent: cur_parent,
                first_child: NONE_IDX,
                last_child: NONE_IDX,
                prev_sibling,
                next_sibling: NONE_IDX,
                child_count: 0,
            });
            idx
        }};
    }

    while pos < len {
        if bytes[pos] != b'<' {
            let start = pos;
            let contents = if NO_SPECIAL {
                pos = find_byte_fast(bytes, pos, b'<');
                ascii_bounded_str(html, start, pos).to_string()
            } else {
                let hit = find_text_or_attr_special(bytes, pos, b'<');
                let (end_pos, has_special) = if hit < len {
                    let b = bytes[hit];
                    if b == b'<' {
                        (hit, false)
                    } else if b == 0 {
                        return None;
                    } else {
                        let end = find_stop_or_nul(bytes, hit + 1, b'<');
                        if end < len && bytes[end] == 0 {
                            return None;
                        }
                        (end, true)
                    }
                } else {
                    (len, false)
                };
                pos = end_pos;
                let text_raw = ascii_bounded_str(html, start, pos);
                if has_special {
                    decode_html_text_known_special(text_raw)?
                } else {
                    text_raw.to_string()
                }
            };
            push_node!(NodeData::Text { contents });
            if pos >= len {
                break;
            }
            // Fall through directly: `pos < len` implies `bytes[pos] == b'<'`.
            debug_assert_eq!(bytes[pos], b'<');
        }

        // bytes[pos] == b'<'
        let after_lt = pos + 1;
        if after_lt >= len {
            return None;
        }
        let b1 = bytes[after_lt];
        if b1 == b'!' {
            // Standard HTML5 comment `<!-- ... -->`. Reject doctypes/CDATA/
            // bogus declarations, abrupt closes (`<!-->`, `<!--->`), `--!>`,
            // unclosed EOF, and `\r`/`\0` for 100% html5ever parity.
            if after_lt + 2 >= len || bytes[after_lt + 1] != b'-' || bytes[after_lt + 2] != b'-' {
                return None;
            }
            let body_start = after_lt + 3;
            if body_start >= len
                || bytes[body_start] == b'>'
                || (bytes[body_start] == b'-'
                    && body_start + 1 < len
                    && bytes[body_start + 1] == b'>')
            {
                return None;
            }
            let end = find_comment_end::<NO_SPECIAL>(bytes, body_start)?;
            let contents = ascii_bounded_str(html, body_start, end).to_string();
            push_node!(NodeData::Comment { contents });
            pos = end + 3;
            continue;
        }
        if b1 == b'?' {
            // HTML5 bogus comment `<?...>` (used by Lit 3.0 as `<?lit$...$>`
            // and `<?>`). Reject `<?...?>` processing instructions (Chrome 157
            // `chrome157_pi` rule in `diting_html5ever`), unclosed EOF, and `\r`/`\0`.
            let end = find_bogus_comment_end::<NO_SPECIAL>(bytes, after_lt + 1)?;
            if end > after_lt + 1 && bytes[end - 1] == b'?' {
                return None;
            }
            let contents = ascii_bounded_str(html, after_lt, end).to_string();
            push_node!(NodeData::Comment { contents });
            pos = end + 1;
            continue;
        }

        // End tag: `</tagName>`
        if b1 == b'/' {
            let start = after_lt + 1;
            // Fast path 1: packed u64 word check for lowercase `tag>` (len <= 7).
            let (open, next_pos) = if let Some(&top) = scratch.open_stack.last()
                && top.close_word != 0
                && start + 8 <= len
                && (u64::from_le_bytes(bytes[start..start + 8].try_into().unwrap())
                    & CLOSE_MASKS[top.len as usize])
                    == top.close_word
            {
                let next = start + (top.len as usize) + 1;
                scratch.open_stack.pop();
                (top, next)
            } else if let Some(&top) = scratch.open_stack.last()
                && !top.upper
                && start + (top.len as usize) < len
                && bytes[start + (top.len as usize)] == b'>'
                && &bytes[start..start + (top.len as usize)] == top.raw(bytes)
            {
                let next = start + (top.len as usize) + 1;
                scratch.open_stack.pop();
                (top, next)
            } else {
                let mut i = start;
                if i >= len || !bytes[i].is_ascii_alphabetic() {
                    return None;
                }
                let mut tag_bits = if bytes[i] < b'a' { 2u8 } else { 0u8 };
                let mut tlen = 1usize;
                for &b in &bytes[start + 1..] {
                    let c = TAG_CHAR_TABLE[b as usize];
                    if c == 0 {
                        break;
                    }
                    tag_bits |= c;
                    tlen += 1;
                }
                i = start + tlen;
                if tlen == 0 || tlen > name_buf.len() {
                    return None;
                }
                let close_bytes = if (tag_bits & 2) == 0 {
                    &bytes[start..i]
                } else {
                    for (dst, &src) in name_buf[..tlen].iter_mut().zip(&bytes[start..i]) {
                        *dst = src.to_ascii_lowercase();
                    }
                    &name_buf[..tlen]
                };
                while i < len && is_ascii_ws(bytes[i]) {
                    i += 1;
                }
                if i >= len || bytes[i] != b'>' {
                    return None;
                }
                let top = scratch.open_stack.pop()?;
                if !top.eq_lower(bytes, close_bytes) {
                    return None;
                }
                (top, i + 1)
            };
            if cur_child_count != 0
                && let Some(p) = scratch.nodes.get_mut(open.node_idx as usize)
            {
                p.first_child = cur_first_child;
                p.last_child = cur_last_child;
                p.child_count = cur_child_count;
            }
            cur_parent = scratch.open_stack.last().map_or(NONE_IDX, |e| e.node_idx);
            cur_first_child = open.parent_first_child;
            cur_last_child = open.parent_last_child;
            cur_child_count = open.parent_child_count;
            let open_flags = u16::from(open.flags);
            if (open_flags
                & (TAG_FLAG_P
                    | TAG_FLAG_A
                    | TAG_FLAG_BTN
                    | TAG_FLAG_HEADING
                    | TAG_FLAG_LI
                    | TAG_FLAG_DD_DT))
                != 0
            {
                if (open_flags & TAG_FLAG_LI) != 0 {
                    open_li = open_li.saturating_sub(1);
                    if open_li == 0 {
                        active_conflicts &= !(TAG_FLAG_LI as u8);
                    }
                } else if (open_flags & TAG_FLAG_BTN) != 0 {
                    open_btn = open_btn.saturating_sub(1);
                    if open_btn == 0 {
                        active_conflicts &= !(TAG_FLAG_BTN as u8);
                    }
                } else if (open_flags & TAG_FLAG_P) != 0 {
                    open_p = open_p.saturating_sub(1);
                    if open_p == 0 {
                        active_conflicts &= !(TAG_FLAG_CLOSES_P as u8);
                    }
                } else if (open_flags & TAG_FLAG_A) != 0 {
                    open_a = open_a.saturating_sub(1);
                    if open_a == 0 {
                        active_conflicts &= !(TAG_FLAG_A as u8);
                    }
                } else if (open_flags & TAG_FLAG_HEADING) != 0 {
                    open_heading = open_heading.saturating_sub(1);
                    if open_heading == 0 {
                        active_conflicts &= !(TAG_FLAG_HEADING as u8);
                    }
                } else {
                    open_dd_dt = open_dd_dt.saturating_sub(1);
                    if open_dd_dt == 0 {
                        active_conflicts &= !(TAG_FLAG_DD_DT as u8);
                    }
                }
            }
            pos = next_pos;
            continue;
        }

        // Start tag: `<tagName ...>`
        if !b1.is_ascii_alphabetic() {
            return None;
        }
        let start = after_lt;
        let mut tag_bits = if b1 < b'a' { 2u8 } else { 0u8 };
        let mut tlen = 1usize;
        for &b in &bytes[start + 1..] {
            let c = TAG_CHAR_TABLE[b as usize];
            if c == 0 {
                break;
            }
            tag_bits |= c;
            tlen += 1;
        }
        let has_upper = (tag_bits & 2) != 0;
        let has_hyphen = (tag_bits & 4) != 0;
        let mut i = start + tlen;
        if tlen > 30 || i >= len {
            return None;
        }
        let delim = bytes[i];
        // Reject malformed delimiter right after tag name (e.g. `<div:foo>`, `<div=1>`).
        if delim != b' ' && delim != b'>' && delim != b'/' && !is_ascii_ws(delim) {
            return None;
        }
        let tag_str = if !has_upper {
            ascii_bounded_str(html, start, i)
        } else {
            for (dst, &src) in name_buf[..tlen].iter_mut().zip(&bytes[start..i]) {
                *dst = src.to_ascii_lowercase();
            }
            std::str::from_utf8(&name_buf[..tlen]).ok()?
        };
        let (cls, local_name, tag_flags) = lookup_start_tag(tag_str);
        if cls == TagClass::Reject {
            return None;
        }
        if ((tag_flags as u8) & active_conflicts) != 0
            && has_implicit_close_conflict(
                bytes,
                &scratch.open_stack,
                tag_flags,
                open_p,
                open_a,
                open_btn,
                open_heading,
            )
        {
            return None;
        }
        stats.html_flags |= HTML_HAS_ANY_TAG;
        if has_hyphen {
            stats.html_flags |= HTML_HAS_CUSTOM_ELEM;
        }
        let is_input_tag = (tag_flags & TAG_FLAG_INPUT) != 0;
        if (tag_flags & TAG_HTML_FLAG_MASK) != 0 {
            if is_input_tag {
                stats.html_flags |= HTML_HAS_INPUT;
            } else if (tag_flags & TAG_FLAG_IMG) != 0 {
                stats.html_flags |= HTML_HAS_IMG;
            } else if (tag_flags & TAG_FLAG_DETAILS) != 0 {
                stats.html_flags |= HTML_HAS_DETAILS;
            } else if (tag_flags & TAG_FLAG_SELECT_OPT) != 0 {
                stats.html_flags |= HTML_HAS_SELECT_OPT;
            }
        }
        let push_open = cls == TagClass::Normal;
        if push_open && scratch.open_stack.len() >= MAX_NESTING_DEPTH {
            return None;
        }

        // Parse attributes (skip loop entirely for bare `<tag>`).
        let mut attrs: Vec<Attribute> = Vec::new();
        let mut self_closing = false;
        if delim == b'>' {
            i += 1;
        } else {
            if delim == b' ' {
                i += 1;
            }
            loop {
                while i < len && is_ascii_ws(bytes[i]) {
                    i += 1;
                }
                if i >= len {
                    return None;
                }
                if bytes[i] == b'>' {
                    i += 1;
                    break;
                }
                if bytes[i] == b'/' {
                    if i + 1 < len && bytes[i + 1] == b'>' {
                        self_closing = true;
                        i += 2;
                        break;
                    }
                    return None;
                }
                // Read attribute name via 256-byte table lookup (branchless upper flag).
                let a_start = i;
                let mut a_bits = 0u8;
                let mut alen = 0usize;
                for &b in &bytes[a_start..] {
                    let c = ATTR_NAME_TABLE[b as usize];
                    if c >= 2 {
                        if c == 3 {
                            return None;
                        }
                        break;
                    }
                    a_bits |= c;
                    alen += 1;
                }
                i = a_start + alen;
                if alen == 0 || alen > name_buf.len() {
                    return None;
                }
                let aname = if a_bits == 0 {
                    ascii_bounded_str(html, a_start, i)
                } else {
                    for (dst, &src) in name_buf[..alen].iter_mut().zip(&bytes[a_start..i]) {
                        *dst = src.to_ascii_lowercase();
                    }
                    std::str::from_utf8(&name_buf[..alen]).ok()?
                };
                let (attr_local, attr_flags) =
                    lookup_attr_name(aname, &scratch.atom_data_id, &scratch.atom_data_priority);
                // Duplicate attribute check (HTML5 discards duplicates; defer to html5ever).
                if !scratch.attrs_buf.is_empty()
                    && scratch.attrs_buf.iter().any(|a| a.name.local == attr_local)
                {
                    return None;
                }
                if (attr_flags & (ATTR_FLAG_NAMED | ATTR_FLAG_STYLE | ATTR_FLAG_IS)) != 0 {
                    if (attr_flags & ATTR_FLAG_NAMED) != 0 {
                        stats.has_named_attr = true;
                    }
                    if (attr_flags & ATTR_FLAG_STYLE) != 0 {
                        stats.has_style_attr = true;
                        stats.inline_style_count += 1;
                        stats.html_flags |= HTML_HAS_STYLE_ATTR;
                    }
                    if (attr_flags & ATTR_FLAG_IS) != 0 {
                        stats.has_is_attr = true;
                    }
                }

                // Hot path: immediate `="..."` without whitespace around `=`.
                let val = if i + 1 < len && bytes[i] == b'=' && bytes[i + 1] == b'"' {
                    let (v, next_i) =
                        parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 2, b'"')?;
                    i = next_i;
                    v
                } else {
                    while i < len && is_ascii_ws(bytes[i]) {
                        i += 1;
                    }
                    if i < len && bytes[i] == b'=' {
                        i += 1;
                        while i < len && is_ascii_ws(bytes[i]) {
                            i += 1;
                        }
                        if i >= len {
                            return None;
                        }
                        let q = bytes[i];
                        if q == b'"' || q == b'\'' {
                            let (v, next_i) =
                                parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 1, q)?;
                            i = next_i;
                            v
                        } else {
                            let v_start = i;
                            let mut v_special = false;
                            while i < len && !is_ascii_ws(bytes[i]) && bytes[i] != b'>' {
                                let b = bytes[i];
                                if matches!(b, b'"' | b'\'' | b'<' | b'=' | b'`' | b'/' | 0) {
                                    return None;
                                }
                                if !NO_SPECIAL && (b == b'&' || b == b'\r') {
                                    v_special = true;
                                }
                                i += 1;
                            }
                            if i == v_start {
                                return None;
                            }
                            if v_special {
                                decode_html_text_known_special(ascii_bounded_str(html, v_start, i))?
                            } else {
                                ascii_bounded_str(html, v_start, i).to_string()
                            }
                        }
                    } else {
                        String::new()
                    }
                };
                if (attr_flags & (ATTR_FLAG_ID | ATTR_FLAG_TYPE)) != 0 {
                    if (attr_flags & ATTR_FLAG_ID) != 0 && !val.is_empty() {
                        stats.has_id_attr = true;
                    }
                    if is_input_tag
                        && (attr_flags & ATTR_FLAG_TYPE) != 0
                        && val.eq_ignore_ascii_case("radio")
                    {
                        stats.html_flags |= HTML_HAS_RADIO_INPUT;
                    }
                }
                let attr = Attribute {
                    name: QualName::new(None, ns!(), attr_local),
                    value: val,
                };
                // Skip a single separating ASCII space immediately (covers both
                // `attr1="a" attr2="b"` and trailing space before `>`).
                if i < len && bytes[i] == b' ' {
                    i += 1;
                }
                let next_is_gt = i < len && bytes[i] == b'>';
                if next_is_gt && scratch.attrs_buf.is_empty() {
                    // Single-attribute tag (`<div class="view">`): allocate exact
                    // 1-slot Vec directly with zero scratch traffic or `reserve_exact`.
                    attrs = vec![attr];
                    i += 1;
                    break;
                }
                scratch.attrs_buf.push(attr);
                if next_is_gt {
                    i += 1;
                    break;
                }
            }
            if !scratch.attrs_buf.is_empty() {
                attrs = if scratch.attrs_buf.len() == 1 {
                    vec![scratch.attrs_buf.pop().unwrap()]
                } else {
                    // Exact-sized single allocation while retaining `scratch.attrs_buf`
                    // capacity across elements (avoids 33% over-alloc on 2-attr tags
                    // and 2nd realloc on 4+ attrs).
                    let mut v = Vec::with_capacity(scratch.attrs_buf.len());
                    v.append(&mut scratch.attrs_buf);
                    v
                };
            }
        }

        // Non-void HTML elements are NOT self-closing in HTML5 (`<div/>` stays open).
        if self_closing && cls != TagClass::Void {
            return None;
        }

        let elem_idx = push_node!(NodeData::Element {
            name: QualName::new(None, ns!(html), local_name),
            attrs,
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        if push_open {
            if (tag_flags
                & (TAG_FLAG_P
                    | TAG_FLAG_A
                    | TAG_FLAG_BTN
                    | TAG_FLAG_HEADING
                    | TAG_FLAG_LI
                    | TAG_FLAG_DD_DT))
                != 0
            {
                if (tag_flags & TAG_FLAG_LI) != 0 {
                    open_li += 1;
                    active_conflicts |= TAG_FLAG_LI as u8;
                } else if (tag_flags & TAG_FLAG_BTN) != 0 {
                    open_btn += 1;
                    active_conflicts |= TAG_FLAG_BTN as u8;
                } else if (tag_flags & TAG_FLAG_P) != 0 {
                    open_p += 1;
                    active_conflicts |= TAG_FLAG_CLOSES_P as u8;
                } else if (tag_flags & TAG_FLAG_A) != 0 {
                    open_a += 1;
                    active_conflicts |= TAG_FLAG_A as u8;
                } else if (tag_flags & TAG_FLAG_HEADING) != 0 {
                    open_heading += 1;
                    active_conflicts |= TAG_FLAG_HEADING as u8;
                } else {
                    open_dd_dt += 1;
                    active_conflicts |= TAG_FLAG_DD_DT as u8;
                }
            }
            let close_word = if !has_upper && tlen <= 7 && start + 8 <= len {
                let shift = (tlen as u32) * 8;
                let name_mask = (1u64 << shift) - 1;
                let raw = u64::from_le_bytes(bytes[start..start + 8].try_into().unwrap());
                (raw & name_mask) | ((b'>' as u64) << shift)
            } else {
                0
            };
            scratch.open_stack.push(OpenEntry {
                node_idx: elem_idx,
                start: start as u32,
                parent_first_child: cur_first_child,
                parent_last_child: cur_last_child,
                parent_child_count: cur_child_count,
                len: tlen as u8,
                flags: tag_flags as u8,
                upper: has_upper,
                close_word,
            });
            cur_parent = elem_idx;
            cur_first_child = NONE_IDX;
            cur_last_child = NONE_IDX;
            cur_child_count = 0;
        }
        pos = i;
    }

    if !scratch.open_stack.is_empty() {
        return None;
    }
    Some(stats)
}

/// Move all parsed `BatchNode` values directly into `dom` in a single `RefCell`
/// borrow (zero `NodeData` cloning, zero per-node `with_node_mut` churn).
#[inline]
fn materialize_parsed_into_dom(dom: &DomTree, scratch: &mut FastParseScratch) {
    dom.materialize_nodes_batch(&mut scratch.nodes, &mut scratch.ids, &mut scratch.top_roots);
}

#[inline]
fn attach_top_roots(dom: &DomTree, target: NodeId, roots: &[NodeId], detach_existing: bool) {
    let can_replace = detach_existing
        || dom
            .with_node(target, |n| n.first_child.is_none())
            .unwrap_or(false);
    if can_replace && dom.replace_children_fast(target, roots).is_some() {
        dom.mark_style_dirty(target, true);
        dom.mark_layout_dirty(target);
        return;
    }
    if detach_existing && dom.replace_children_fast(target, &[]).is_none() {
        for c in dom.children(target) {
            dom.detach(c);
        }
    }
    for &r in roots {
        dom.append_child(target, r);
    }
}

/// Fast single-pass HTML fragment parser & optional combined child replacement
/// into `target` in `dom`, accepting an optional pre-scanned `(old_inline_styles,
/// old_stylesheet_elems, old_has_id)` summary from `mutate_html.rs` so the fused
/// single-borrow replacement skips scanning both old and new subtrees.
pub(crate) fn try_fast_replace_fragment_into_with_old_summary(
    dom: &DomTree,
    target: NodeId,
    html: &str,
    detach_existing: bool,
    old_style_summary: Option<(usize, usize, bool)>,
) -> Option<FastParseStats> {
    if dom.is_xml_document() {
        return None;
    }
    let ok_ctx = dom
        .with_node(target, |node| match &node.data {
            NodeData::Element { name, .. } => {
                &*name.ns == HTML_NS_STR && is_safe_context_tag(name.local.as_str())
            }
            NodeData::DocumentFragment => true,
            _ => false,
        })
        .unwrap_or(false);
    if !ok_ctx {
        return None;
    }
    if html.is_empty() {
        if detach_existing {
            attach_top_roots(dom, target, &[], true);
        }
        return Some(FastParseStats::default());
    }
    let bytes = html.as_bytes();
    // Ultra-fast plain text fast path (no tags, entities, CR, or NUL).
    if bytes[0] != b'<' && find_text_or_attr_special(bytes, 0, b'<') >= bytes.len() {
        let tid = dom.new_node(NodeData::Text {
            contents: html.to_string(),
        });
        attach_top_roots(dom, target, &[tid], detach_existing);
        return Some(FastParseStats::default());
    }

    with_fast_scratch(|scratch| {
        let stats = parse_into_scratch(scratch, html)?;
        let new_has_named_doc_item = stats.has_named_attr && (stats.html_flags & HTML_HAS_IMG) != 0;
        if !dom.materialize_and_replace_children_fast(
            target,
            &mut scratch.nodes,
            &mut scratch.ids,
            &mut scratch.top_roots,
            stats.inline_style_count,
            stats.has_id_attr,
            new_has_named_doc_item,
            detach_existing,
            old_style_summary,
        ) {
            materialize_parsed_into_dom(dom, scratch);
            attach_top_roots(dom, target, &scratch.top_roots, detach_existing);
        }
        Some(stats)
    })
}

/// Fast single-pass HTML fragment parser & optional combined child replacement
/// into `target` in `dom`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn try_fast_replace_fragment_into(
    dom: &DomTree,
    target: NodeId,
    html: &str,
    detach_existing: bool,
) -> Option<FastParseStats> {
    try_fast_replace_fragment_into_with_old_summary(dom, target, html, detach_existing, None)
}

/// Fast single-pass HTML fragment parser appending into `target` in `dom`.
#[allow(dead_code)]
pub(crate) fn try_fast_parse_fragment_into(
    dom: &DomTree,
    target: NodeId,
    html: &str,
) -> Option<FastParseStats> {
    try_fast_replace_fragment_into(dom, target, html, false)
}

/// Fast single-pass `DOMParser.parseFromString(html, "text/html")` path into an
/// existing detached `<html>` root (`target`). Handles clean body fragments with
/// optional leading `<!DOCTYPE html>` and falls back to `html5ever` on any
/// document-structure tags (`<html>`, `<head>`, `<body>`, `<script>`, etc.).
pub(crate) fn try_fast_parse_detached_html(
    dom: &DomTree,
    target: NodeId,
    html: &str,
    detached: Vec<i32>,
) -> Option<DomDetachedHtmlResult> {
    const ASCII_WS: [char; 5] = [' ', '\t', '\n', '\r', '\x0C'];
    let mut rest = html.trim_start_matches(ASCII_WS);
    let (dt, quirks) = if rest.starts_with("<!") {
        let gt = rest.find('>')?;
        let inner = &rest[2..gt];
        if inner.as_bytes().contains(&0) {
            return None;
        }
        let mut parts = inner.split(ASCII_WS).filter(|s| !s.is_empty());
        let kw = parts.next()?;
        let name = parts.next()?;
        if !kw.eq_ignore_ascii_case("doctype")
            || !name.eq_ignore_ascii_case("html")
            || parts.next().is_some()
        {
            return None;
        }
        rest = rest[gt + 1..].trim_start_matches(ASCII_WS);
        (
            Some(["html".to_string(), String::new(), String::new()]),
            false,
        )
    } else {
        (None, true)
    };

    // Leading comments/bogus-comments before `<body>` attach to `#document`, not `<body>`.
    if rest.starts_with("<!--") || rest.starts_with("<?") {
        return None;
    }

    with_fast_scratch(|scratch| {
        let stats = if !rest.is_empty() {
            parse_into_scratch(scratch, rest)?
        } else {
            FastParseStats::default()
        };
        dom.with_node_mut(target, |n| {
            if let NodeData::Element { attrs, .. } = &mut n.data {
                attrs.clear();
            }
        });
        let head = dom.new_plain_html_element(local_name!("head"), false);
        let body = dom.new_plain_html_element(local_name!("body"), false);
        if !scratch.nodes.is_empty()
            && !dom.materialize_and_replace_children_fast(
                body,
                &mut scratch.nodes,
                &mut scratch.ids,
                &mut scratch.top_roots,
                stats.inline_style_count,
                stats.has_id_attr,
                stats.has_named_attr && (stats.html_flags & HTML_HAS_IMG) != 0,
                false,
                Some((0, 0, false)),
            )
        {
            materialize_parsed_into_dom(dom, scratch);
            attach_top_roots(dom, body, &scratch.top_roots, false);
        }
        dom.append_child(target, head);
        dom.append_child(target, body);
        Some(DomDetachedHtmlResult {
            dt,
            quirks,
            detached,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serialize_children(dom: &DomTree, parent: NodeId) -> String {
        let mut out = String::new();
        for c in dom.children(parent) {
            serialize_node(dom, c, &mut out);
        }
        out
    }

    fn serialize_node(dom: &DomTree, id: NodeId, out: &mut String) {
        dom.with_node(id, |n| match &n.data {
            NodeData::Element { name, attrs, .. } => {
                out.push('<');
                out.push_str(name.local.as_str());
                for a in attrs {
                    out.push(' ');
                    out.push_str(a.name.local.as_str());
                    out.push_str("=\"");
                    out.push_str(&a.value);
                    out.push('"');
                }
                out.push('>');
                for c in dom.children(id) {
                    serialize_node(dom, c, out);
                }
                out.push_str("</");
                out.push_str(name.local.as_str());
                out.push('>');
            }
            NodeData::Text { contents } => {
                out.push_str("T(");
                out.push_str(contents);
                out.push(')');
            }
            NodeData::Comment { contents } => {
                out.push_str("C(");
                out.push_str(contents);
                out.push(')');
            }
            _ => out.push('?'),
        });
    }

    fn assert_template_fragment_parity(html: &str, expect_fast: bool) {
        let fast_dom = DomTree::new();
        let fast_frag = fast_dom.new_node(NodeData::DocumentFragment);
        let res = try_fast_parse_fragment_into(&fast_dom, fast_frag, html);
        assert_eq!(res.is_some(), expect_fast, "template html={html:?}");
        if expect_fast {
            let ref_dom = DomTree::new();
            let ref_frag = ref_dom.new_node(NodeData::DocumentFragment);
            let parsed = diting_dom::parse_template_fragment_without_dsd(html);
            ref_dom.import_children_from(ref_frag, &parsed, parsed.fragment_root());
            assert_eq!(
                serialize_children(&fast_dom, fast_frag),
                serialize_children(&ref_dom, ref_frag),
                "template parity mismatch for {html:?}"
            );
        } else {
            assert!(
                fast_dom.children(fast_frag).is_empty(),
                "rollback must leave template fragment untouched for {html:?}"
            );
        }
    }

    fn assert_fragment_parity(html: &str, expect_fast: bool) {
        let fast_dom = DomTree::new();
        let fast_div = fast_dom.new_plain_html_element(LocalName::from("div"), false);
        fast_dom.append_child(fast_dom.document(), fast_div);
        let res = try_fast_parse_fragment_into(&fast_dom, fast_div, html);
        assert_eq!(res.is_some(), expect_fast, "html={html:?}");
        if expect_fast {
            let ref_dom = DomTree::new();
            let ref_div = ref_dom.new_plain_html_element(LocalName::from("div"), false);
            ref_dom.append_child(ref_dom.document(), ref_div);
            let ctx_name = QualName::new(None, ns!(html), LocalName::from("div"));
            let parsed = diting_dom::parse_fragment_without_dsd_with_context(html, ctx_name);
            ref_dom.import_children_from(ref_div, &parsed, parsed.fragment_root());
            assert_eq!(
                serialize_children(&fast_dom, fast_div),
                serialize_children(&ref_dom, ref_div),
                "parity mismatch for {html:?}"
            );
        } else {
            assert!(
                fast_dom.children(fast_div).is_empty(),
                "rollback must leave target untouched for {html:?}"
            );
        }
    }

    #[test]
    fn fast_fragment_todomvc_and_entities_match_html5ever() {
        assert_fragment_parity("", true);
        assert_fragment_parity("plain text", true);
        assert_fragment_parity(
            "A &amp; B &lt;3&gt; &quot;ok&quot; &#39;x&#x21; &nbsp;",
            true,
        );
        assert_fragment_parity("a & b", true);
        assert_fragment_parity(
            r#"<li data-id="1" class="completed"><div class="view"><input class="toggle" type="checkbox" checked><label>Buy milk &amp; eggs</label><button class="destroy"></button></div></li>"#,
            true,
        );
        assert_fragment_parity("<strong>3</strong> items left", true);
        assert_fragment_parity(
            "<div data-k=val id='x'><br/><hr><img src=\"a.png\"></div>",
            true,
        );
        assert_fragment_parity("<UL CLASS=\"L\"><LI>One</LI><LI>Two</LI></UL>", true);
        assert_fragment_parity("line1\r\nline2\rline3", true);
    }

    #[test]
    fn fast_fragment_rejects_edge_cases_and_rolls_back_cleanly() {
        for tricky in [
            "<!DOCTYPE html><div>hi</div>",
            "<![CDATA[x]]>",
            "<!bogus>",
            "<?pi x?>",
            "<!-->",
            "<!--->",
            "<!-- a --!> b -->",
            "<!----!>",
            "<!-- a ---!> b -->",
            "<!-- unclosed",
            "<!--",
            "<!---",
            "<!-- a\rb -->",
            "<!-- a\r\nb -->",
            "<!-- a\0b -->",
            "<?unclosed",
            "<?a\rb>",
            "<?a\0b>",
            "<div>unclosed",
            "<div><span></div></span>",
            "<div/>",
            "<p><div>block in p</div></p>",
            "<a><a>nested a</a></a>",
            "<button><button>nested</button></button>",
            "<li><li>nested li</li></li>",
            "<script>alert(1)</script>",
            "<style>.a{}</style>",
            "<table><tr><td>x</td></tr></table>",
            "<svg><rect/></svg>",
            "<template><div>x</div></template>",
            "<form><input></form>",
            "<select><option>a</option></select>",
            "<div a=\"1\" a=\"2\">dup</div>",
            "<span>&mdash;</span>",
            "<span>&#128;</span>",
            "<span>\0nul</span>",
            "<pre>\nkeep</pre>",
            "<p><li>a</li></p>",
            "<p><dd>a</dd></p>",
            "<p><dt>a</dt></p>",
            "<p><center>a</center></p>",
        ] {
            assert_fragment_parity(tricky, false);
        }
    }

    #[test]
    fn fast_fragment_comments_and_lit_markers_match_html5ever() {
        for ok_html in [
            "<!-- comment --><div>hi</div>",
            "<!--?lit$123$-->",
            "<!---->",
            "<!----->",
            "<!---a-->",
            "<!-- a -- b -->",
            "<!-- a --- b -->",
            "<!-- a --! b -->",
            "<!-- a --!-->",
            "<!-- a <!-- b -->",
            "<!-- a <!-->",
            "<!-- a <!--->",
            "<!-- a <!---->",
            "<!-- UTF-8 你好 🎉 --><span>ok</span>",
            "<div><!-- a -->text<!-- b --></div>",
            "<div>&amp;<!-- c -->&lt;</div>",
            "<?lit$123456$>",
            "<?>",
            "<?a < b><span>&amp;</span>",
            "<div><?lit$1$><!--?lit$2$--><!----></div>",
        ] {
            assert_fragment_parity(ok_html, true);
        }
        // Rejections must also hold when mixed with `&` (`NO_SPECIAL = false` path).
        for reject_html in [
            "&amp;<!-->",
            "&amp;<!--->",
            "&amp;<!-- a --!> b -->",
            "&amp;<!-- unclosed",
            "&amp;<!-- a\rb -->",
            "&amp;<!-- a\0b -->",
            "&amp;<?unclosed",
            "&amp;<?a\rb>",
            "&amp;<?a\0b>",
        ] {
            assert_fragment_parity(reject_html, false);
        }
    }

    #[test]
    fn fast_template_document_fragment_lit_and_table_fallback_parity() {
        // Lit-style `<!--?lit$...$-->`, Vue `<!---->`, and all 9 actual compiled
        // Speedometer 3.1 `TodoMVC-Lit` / `TodoMVC-Lit-Complex-DOM` templates.
        for ok_tpl in [
            r#"<li class="completed"><!--?lit$1$--><div class="view"><input class="toggle" type="checkbox"><label><!--?lit$2$-->hello</label></div></li>"#,
            r#"<!----><div class="vue"><!----></div>"#,
            r#"<li class$lit$="lit$123456$"><div class="view"><input class="toggle" type="checkbox" .checked$lit$="lit$123456$" @change$lit$="lit$123456$"> <label @dblclick$lit$="lit$123456$"><?lit$123456$></label> <button @click$lit$="lit$123456$" class="destroy"></button></div><input class="edit" type="text" @change$lit$="lit$123456$" @keyup$lit$="lit$123456$" @blur$lit$="lit$123456$" .value$lit$="lit$123456$"></li>"#,
            r#"<?lit$123456$><ul class="todo-list"><?lit$123456$></ul>"#,
            r#"<input @change$lit$="lit$123456$" id="toggle-all" type="checkbox" class="toggle-all" .checked$lit$="lit$123456$"> <label for="toggle-all">Mark all as complete</label>"#,
            r#"<todo-item data-priority$lit$="lit$123456$" .todoId$lit$="lit$123456$" .text$lit$="lit$123456$" .completed$lit$="lit$123456$"></todo-item>"#,
            r#"<input @change$lit$="lit$123456$" @keydown$lit$="lit$123456$" class="new-todo" autofocus autocomplete="off" placeholder="What needs to be done?">"#,
            r#"<span class="todo-count"><strong><?lit$123456$></strong> items left</span><ul class="filters"><li><?lit$123456$></li><li><?lit$123456$></li><li><?lit$123456$></li></ul><?lit$123456$><?>"#,
            r#"<button @click$lit$="lit$123456$" class="clear-completed">Clear Completed</button>"#,
            r##"<a class$lit$="lit$123456$" href$lit$="#/lit$123456$"><?lit$123456$></a>"##,
            r#"<section><header class="header"><h1>todos</h1><todo-form .todoList$lit$="lit$123456$"></todo-form></header><main class="main"><todo-list class="show-priority" .todoList$lit$="lit$123456$"></todo-list></main><todo-footer class$lit$="lit$123456$" .todoList$lit$="lit$123456$"></todo-footer></section>"#,
        ] {
            assert_template_fragment_parity(ok_tpl, true);
        }

        // Table-internal / select / active / foreign tags in `<template>` must fall back.
        for fallback_tpl in [
            "<tr><td>x</td></tr>",
            "<td>x</td>",
            "<thead><tr><th>h</th></tr></thead>",
            "<option>a</option>",
            "<caption>c</caption>",
            "<col>",
            "<colgroup><col></colgroup>",
            "<!-- c --><tr><td>x</td></tr>",
            "<script>1</script>",
            "<style>.a{}</style>",
            "<template><span>x</span></template>",
            "<svg><rect/></svg>",
        ] {
            assert_template_fragment_parity(fallback_tpl, false);
        }
    }

    #[test]
    fn fast_fragment_rejects_all_html5_p_auto_closing_tags_inside_p() {
        for tag in [
            "address",
            "article",
            "aside",
            "blockquote",
            "center",
            "details",
            "dialog",
            "dir",
            "div",
            "dl",
            "fieldset",
            "figcaption",
            "figure",
            "footer",
            "form",
            "h1",
            "h2",
            "h3",
            "h4",
            "h5",
            "h6",
            "header",
            "hgroup",
            "li",
            "main",
            "menu",
            "nav",
            "ol",
            "p",
            "pre",
            "search",
            "section",
            "summary",
            "table",
            "ul",
            "dd",
            "dt",
        ] {
            let html = format!("<p><{tag}>a</{tag}></p>");
            assert_fragment_parity(&html, false);
        }
        assert_fragment_parity("<p><hr></p>", false);

        // Valid nesting where `<p>` is inside `<li>`/`<dd>`/`<dt>`/`<center>`
        // still uses the fast path with full html5ever parity.
        for valid in [
            "<li><p>a</p></li>",
            "<dd><p>a</p></dd>",
            "<dt><p>a</p></dt>",
            "<center><p>a</p></center>",
        ] {
            assert_fragment_parity(valid, true);
        }
    }

    #[test]
    fn fast_detached_html_domparser_parity() {
        for (html, expect_fast, expect_quirks, expect_dt) in [
            (r#"<li class="a"><span>hi</span></li>"#, true, true, false),
            (
                "<!DOCTYPE html>\n  <div id=\"app\">ok</div>",
                true,
                false,
                true,
            ),
            ("   \n\t  ", true, true, false),
            (
                "<html><head></head><body>hi</body></html>",
                false,
                true,
                false,
            ),
            ("<!-- c --><div>hi</div>", false, true, false),
            ("<!DOCTYPE html><!-- c --><div>hi</div>", false, false, true),
            ("<?x><div>hi</div>", false, true, false),
            (
                "<div><!-- inside -->hi</div><!-- trailing -->",
                true,
                true,
                false,
            ),
        ] {
            let dom = DomTree::new();
            let root = dom.new_plain_html_element(LocalName::from("html"), false);
            let res = try_fast_parse_detached_html(&dom, root, html, Vec::new());
            assert_eq!(res.is_some(), expect_fast, "html={html:?}");
            if let Some(r) = res {
                assert_eq!(r.quirks, expect_quirks, "quirks for {html:?}");
                assert_eq!(r.dt.is_some(), expect_dt, "dt for {html:?}");
                let ref_parsed = diting_dom::parse_html_with_options(html, false, false);
                let ref_html = ref_parsed
                    .children(ref_parsed.document())
                    .into_iter()
                    .find(|&c| {
                        ref_parsed
                            .with_node(c, |n| {
                                matches!(&n.data, NodeData::Element { name, .. } if name.local.as_str() == "html")
                            })
                            .unwrap_or(false)
                    })
                    .unwrap();
                assert_eq!(
                    serialize_children(&dom, root),
                    serialize_children(&ref_parsed, ref_html),
                    "detached parity mismatch for {html:?}"
                );
            }
        }
    }

    #[test]
    fn fast_replace_todomvc_jquery_100_items_parity_and_no_ss_epoch_bump() {
        let mut html = String::with_capacity(24_000);
        let titles = [
            "Something &amp; &quot;quoted&quot; &#x27;single&#x27; &#x60;tick&#x60;",
            "Купить молоко и хлеб",
            "牛乳と卵を買う",
            "Todo item plain ASCII",
        ];
        for i in 0..100 {
            let cls = if i % 3 == 0 { "completed" } else { "" };
            let chk = if i % 3 == 0 { " checked" } else { "" };
            let title = titles[i % titles.len()];
            html.push_str(&format!(
                "\n            <li class=\"{cls}\" data-id=\"da727230-2bc8-4f73-b0df-bfe6697a07{i:02}\" data-priority=\"{}\">\n                <div class=\"view\">\n                    <input class=\"toggle\" type=\"checkbox\"{chk}>\n                    <label>{title}</label>\n                    <button class=\"destroy\"></button>\n                </div>\n                <input class=\"edit\" value=\"{title}\">\n            </li>\n",
                i % 5
            ));
        }

        // Detached iframe subtree (`ul.todo-list` under detached `<html><body><ul>`).
        let dom = DomTree::new();
        let iframe_html = dom.new_plain_html_element(local_name!("html"), false);
        let body = dom.new_plain_html_element(local_name!("body"), false);
        let ul = dom.new_plain_html_element(local_name!("ul"), false);
        dom.append_child(iframe_html, body);
        dom.append_child(body, ul);

        let first = try_fast_replace_fragment_into(&dom, ul, &html, false);
        assert!(
            first.is_some(),
            "jQuery 100-item Handlebars HTML must hit fast path"
        );
        assert!(!first.unwrap().has_named_attr);
        assert!(!first.unwrap().has_style_attr);

        // Verify `has_style_attr` and `has_named_attr` tracking in fused attr lookup.
        let style_dom = DomTree::new();
        let host = style_dom.new_plain_html_element(local_name!("div"), false);
        let st = try_fast_replace_fragment_into(
            &style_dom,
            host,
            r#"<div ID="a" STYLE="color:red">hi</div>"#,
            false,
        )
        .expect("styled div hits fast path");
        assert!(st.has_named_attr);
        assert!(st.has_style_attr);

        // Replace existing 100 items in place: stylesheet epoch must NOT bump.
        let ss_before = dom.within_stylesheet_epoch();
        let second = try_fast_replace_fragment_into(&dom, ul, &html, true);
        assert!(second.is_some());
        assert_eq!(dom.within_stylesheet_epoch(), ss_before);

        // Byte-for-byte parity with html5ever.
        let ref_dom = DomTree::new();
        let ref_ul = ref_dom.new_plain_html_element(local_name!("ul"), false);
        let ctx_name = QualName::new(None, ns!(html), local_name!("ul"));
        let parsed = diting_dom::parse_fragment_without_dsd_with_context(&html, ctx_name);
        ref_dom.import_children_from(ref_ul, &parsed, parsed.fragment_root());
        assert_eq!(
            serialize_children(&dom, ul),
            serialize_children(&ref_dom, ref_ul),
            "jQuery 100-item Handlebars HTML must match html5ever byte-for-byte"
        );
    }

    #[test]
    fn fast_parse_fused_html_flags_and_is_attr_parity() {
        let dom = DomTree::new();
        let host = dom.new_plain_html_element(local_name!("div"), false);

        // Plain text -> zero flags, no `is` attr.
        let plain = try_fast_replace_fragment_into(&dom, host, "hello world", true).unwrap();
        assert_eq!(plain.html_flags, 0);
        assert!(!plain.has_is_attr);

        // TodoMVC checkbox item -> ANY_TAG | INPUT, no radio/style/is/custom/img/details/select.
        let todo = try_fast_replace_fragment_into(
            &dom,
            host,
            r#"<li><div class="view"><input class="toggle" type="checkbox"><label>radio style is=x</label></div></li>"#,
            true,
        )
        .unwrap();
        assert_eq!(todo.html_flags, HTML_HAS_ANY_TAG | HTML_HAS_INPUT);
        assert!(!todo.has_is_attr);
        assert!(!todo.has_id_attr);

        // Uppercase radio input + inline style + img + details + selectedcontent + custom elem + `is`.
        let rich = try_fast_replace_fragment_into(
            &dom,
            host,
            r#"<INPUT TYPE="RADIO"><img src="a.png"><details><summary>s</summary></details><selectedcontent></selectedcontent><my-widget IS="x-btn" STYLE="opacity:0" ID="w1"></my-widget>"#,
            true,
        )
        .unwrap();
        assert_eq!(
            rich.html_flags,
            HTML_HAS_ANY_TAG
                | HTML_HAS_INPUT
                | HTML_HAS_RADIO_INPUT
                | HTML_HAS_IMG
                | HTML_HAS_DETAILS
                | HTML_HAS_SELECT_OPT
                | HTML_HAS_CUSTOM_ELEM
                | HTML_HAS_STYLE_ATTR
        );
        assert!(rich.has_is_attr);
        assert!(rich.has_id_attr);
        assert_eq!(rich.inline_style_count, 1);
    }

    #[test]
    fn fast_parse_attrs_buf_0_1_2_3_5_attrs_empty_vals_and_dup_rollback() {
        for html in [
            r#"<div></div>"#,
            r#"<div class="view"></div>"#,
            r#"<li class=""></li>"#,
            r#"<img src="a.png"/>"#,
            r#"<input class="edit" value="">"#,
            r#"<input class="edit" value="hello">"#,
            r#"<li class="" data-id="1" data-priority="2"></li>"#,
            r#"<input type="text" class="a" id="b" name="c" value="d" disabled>"#,
        ] {
            assert_fragment_parity(html, true);
        }
        // Duplicate attribute on 2nd or 5th attr must bail without poisoning scratch.
        assert_fragment_parity(r#"<div a="1" b="2" c="3" d="4" b="5"></div>"#, false);
        assert_fragment_parity(r#"<div class="after-rollback">ok</div>"#, true);
    }
}
