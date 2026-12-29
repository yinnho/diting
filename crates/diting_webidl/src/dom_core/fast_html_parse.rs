//! Single-pass direct-into-[`DomTree`] fast HTML fragment & detached document parser.
//!
//! Handles clean, balanced, standard HTML fragments (e.g. TodoMVC templates,
//! SPA component renders, `DOMParser.parseFromString(..., "text/html")`) in a
//! single byte scan without constructing an intermediate `html5ever` `DomTree`
//! or running `import_children_from`.
//!
//! On **any** HTML5 edge case (comments, doctypes in fragments, CDATA/PI,
//! special/table/form/select/script/style/template/SVG/MathML tags, unclosed or
//! misnested tags, implicit-close pairs like `<p><div>` or `<a><a>`, non-void
//! `/>`, NUL bytes, duplicate attributes, or unknown/ambiguous named entities),
//! cleanly removes its temporary detached `DocumentFragment` and returns `None`
//! so the caller falls back to full `html5ever` parsing with 100% spec parity.

use std::cell::RefCell;
use std::sync::OnceLock;

use diting_dom::diting_html5ever::{LocalName, QualName, local_name, ns};
use diting_dom::tree::{Attribute, BATCH_NONE, BatchNode};
use diting_dom::{DomTree, NodeData, NodeId};

use crate::dom_wrapper::{
    HTML_HAS_ANY_TAG, HTML_HAS_CUSTOM_ELEM, HTML_HAS_DETAILS, HTML_HAS_IMG, HTML_HAS_INPUT,
    HTML_HAS_RADIO_INPUT, HTML_HAS_SELECT_OPT, HTML_HAS_STYLE_ATTR,
};
use crate::layout_host::DomDetachedHtmlResult;

const HTML_NS_STR: &str = "http://www.w3.org/1999/xhtml";
const MAX_NESTING_DEPTH: usize = 128;

const TAG_FLAG_P: u16 = 1 << 0;
const TAG_FLAG_A: u16 = 1 << 1;
const TAG_FLAG_BTN: u16 = 1 << 2;
const TAG_FLAG_HEADING: u16 = 1 << 3;
const TAG_FLAG_CLOSES_P: u16 = 1 << 4;
const TAG_FLAG_LI: u16 = 1 << 5;
const TAG_FLAG_DD_DT: u16 = 1 << 6;
const TAG_FLAG_IMG: u16 = 1 << 8;
const TAG_FLAG_INPUT: u16 = 1 << 9;
const TAG_FLAG_DETAILS: u16 = 1 << 10;
const TAG_FLAG_SELECT_OPT: u16 = 1 << 11;
const TAG_HTML_FLAG_MASK: u16 =
    TAG_FLAG_IMG | TAG_FLAG_INPUT | TAG_FLAG_DETAILS | TAG_FLAG_SELECT_OPT;

const ATTR_FLAG_NAMED: u8 = 1 << 0;
const ATTR_FLAG_STYLE: u8 = 1 << 1;
const ATTR_FLAG_ID: u8 = 1 << 2;
const ATTR_FLAG_IS: u8 = 1 << 3;
const ATTR_FLAG_TYPE: u8 = 1 << 4;

/// 256-byte lookup table for tag-name characters:
/// `0` = stop, `1` = lowercase/digit, `2` = ASCII uppercase, `3` = hyphen.
const TAG_CHAR_TABLE: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut b = b'a';
    while b <= b'z' {
        t[b as usize] = 1;
        b += 1;
    }
    let mut b = b'0';
    while b <= b'9' {
        t[b as usize] = 1;
        b += 1;
    }
    t[b'-' as usize] = 3;
    let mut b = b'A';
    while b <= b'Z' {
        t[b as usize] = 2;
        b += 1;
    }
    t
};

/// 256-byte lookup table for attribute-name characters:
/// `0` = valid lowercase ASCII, `1` = uppercase ASCII, `2` = terminator, `3` = reject.
const ATTR_NAME_TABLE: [u8; 256] = {
    let mut t = [3u8; 256];
    let mut i = 1usize;
    while i < 128 {
        t[i] = 0;
        i += 1;
    }
    let mut b = b'A';
    while b <= b'Z' {
        t[b as usize] = 1;
        b += 1;
    }
    t[b' ' as usize] = 2;
    t[b'\t' as usize] = 2;
    t[b'\n' as usize] = 2;
    t[b'\r' as usize] = 2;
    t[0x0C] = 2;
    t[b'=' as usize] = 2;
    t[b'>' as usize] = 2;
    t[b'/' as usize] = 2;
    t[b'<' as usize] = 3;
    t[b'"' as usize] = 3;
    t[b'\'' as usize] = 3;
    t[b':' as usize] = 3;
    t
};

/// Compact 12-byte fused open-element stack entry replacing separate
/// `idx_stack` (`Vec<usize>`) + 32-byte `InlineTag` buffer copies.
#[derive(Clone, Copy)]
struct OpenEntry {
    node_idx: u32,
    start: u32,
    len: u8,
    flags: u8,
    upper: bool,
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

/// Fused single-match start-tag classifier + compile-time `LocalName` atom +
/// HTML5 implicit-close flag bitmask. Top hot tags stay inline; colder tags
/// live in `lookup_start_tag_cold` to keep `parse_into_scratch` compact in I-cache.
#[inline(always)]
fn lookup_start_tag(tag: &str) -> (TagClass, LocalName, u16) {
    match tag {
        "div" => (TagClass::Normal, local_name!("div"), TAG_FLAG_CLOSES_P),
        "span" => (TagClass::Normal, local_name!("span"), 0),
        "li" => (TagClass::Normal, local_name!("li"), TAG_FLAG_LI),
        "input" => (TagClass::Void, local_name!("input"), TAG_FLAG_INPUT),
        "label" => (TagClass::Normal, local_name!("label"), 0),
        "button" => (TagClass::Normal, local_name!("button"), TAG_FLAG_BTN),
        "ul" => (TagClass::Normal, local_name!("ul"), TAG_FLAG_CLOSES_P),
        "a" => (TagClass::Normal, local_name!("a"), TAG_FLAG_A),
        "p" => (
            TagClass::Normal,
            local_name!("p"),
            TAG_FLAG_P | TAG_FLAG_CLOSES_P,
        ),
        "strong" => (TagClass::Normal, local_name!("strong"), 0),
        _ => lookup_start_tag_cold(tag),
    }
}

macro_rules! dyn_atom {
    ($lit:literal) => {{
        static A: OnceLock<LocalName> = OnceLock::new();
        A.get_or_init(|| LocalName::from($lit)).clone()
    }};
}

#[inline(never)]
fn lookup_start_tag_cold(tag: &str) -> (TagClass, LocalName, u16) {
    match tag {
        "ol" => (TagClass::Normal, local_name!("ol"), TAG_FLAG_CLOSES_P),
        "section" => (TagClass::Normal, local_name!("section"), TAG_FLAG_CLOSES_P),
        "header" => (TagClass::Normal, local_name!("header"), TAG_FLAG_CLOSES_P),
        "footer" => (TagClass::Normal, local_name!("footer"), TAG_FLAG_CLOSES_P),
        "main" => (TagClass::Normal, local_name!("main"), TAG_FLAG_CLOSES_P),
        "nav" => (TagClass::Normal, local_name!("nav"), TAG_FLAG_CLOSES_P),
        "article" => (TagClass::Normal, local_name!("article"), TAG_FLAG_CLOSES_P),
        "aside" => (TagClass::Normal, local_name!("aside"), TAG_FLAG_CLOSES_P),
        "h1" => (
            TagClass::Normal,
            local_name!("h1"),
            TAG_FLAG_HEADING | TAG_FLAG_CLOSES_P,
        ),
        "h2" => (
            TagClass::Normal,
            local_name!("h2"),
            TAG_FLAG_HEADING | TAG_FLAG_CLOSES_P,
        ),
        "h3" => (
            TagClass::Normal,
            local_name!("h3"),
            TAG_FLAG_HEADING | TAG_FLAG_CLOSES_P,
        ),
        "h4" => (
            TagClass::Normal,
            local_name!("h4"),
            TAG_FLAG_HEADING | TAG_FLAG_CLOSES_P,
        ),
        "h5" => (
            TagClass::Normal,
            local_name!("h5"),
            TAG_FLAG_HEADING | TAG_FLAG_CLOSES_P,
        ),
        "h6" => (
            TagClass::Normal,
            local_name!("h6"),
            TAG_FLAG_HEADING | TAG_FLAG_CLOSES_P,
        ),
        "em" => (TagClass::Normal, local_name!("em"), 0),
        "b" => (TagClass::Normal, local_name!("b"), 0),
        "i" => (TagClass::Normal, local_name!("i"), 0),
        "small" => (TagClass::Normal, local_name!("small"), 0),
        "code" => (TagClass::Normal, local_name!("code"), 0),
        "br" => (TagClass::Void, local_name!("br"), 0),
        "hr" => (TagClass::Void, local_name!("hr"), TAG_FLAG_CLOSES_P),
        "img" => (TagClass::Void, local_name!("img"), TAG_FLAG_IMG),
        "area" => (TagClass::Void, local_name!("area"), 0),
        "param" => (TagClass::Void, local_name!("param"), 0),
        "source" => (TagClass::Void, local_name!("source"), 0),
        "track" => (TagClass::Void, local_name!("track"), 0),
        "wbr" => (TagClass::Void, local_name!("wbr"), 0),
        "dl" => (TagClass::Normal, local_name!("dl"), TAG_FLAG_CLOSES_P),
        "dt" => (TagClass::Normal, local_name!("dt"), TAG_FLAG_DD_DT),
        "dd" => (TagClass::Normal, local_name!("dd"), TAG_FLAG_DD_DT),
        "figure" => (TagClass::Normal, local_name!("figure"), TAG_FLAG_CLOSES_P),
        "figcaption" => (
            TagClass::Normal,
            local_name!("figcaption"),
            TAG_FLAG_CLOSES_P,
        ),
        "blockquote" => (
            TagClass::Normal,
            local_name!("blockquote"),
            TAG_FLAG_CLOSES_P,
        ),
        "details" => (
            TagClass::Normal,
            local_name!("details"),
            TAG_FLAG_CLOSES_P | TAG_FLAG_DETAILS,
        ),
        "summary" => (TagClass::Normal, local_name!("summary"), TAG_FLAG_CLOSES_P),
        "dialog" => (TagClass::Normal, local_name!("dialog"), TAG_FLAG_CLOSES_P),
        "fieldset" => (TagClass::Normal, local_name!("fieldset"), TAG_FLAG_CLOSES_P),
        "legend" => (TagClass::Normal, local_name!("legend"), 0),
        "address" => (TagClass::Normal, local_name!("address"), TAG_FLAG_CLOSES_P),
        "hgroup" => (TagClass::Normal, local_name!("hgroup"), TAG_FLAG_CLOSES_P),
        "menu" => (TagClass::Normal, local_name!("menu"), TAG_FLAG_CLOSES_P),
        "dir" => (TagClass::Normal, local_name!("dir"), TAG_FLAG_CLOSES_P),
        "search" => (TagClass::Normal, dyn_atom!("search"), TAG_FLAG_CLOSES_P),
        "time" => (TagClass::Normal, local_name!("time"), 0),
        "mark" => (TagClass::Normal, local_name!("mark"), 0),
        "u" => (TagClass::Normal, local_name!("u"), 0),
        "s" => (TagClass::Normal, local_name!("s"), 0),
        "sub" => (TagClass::Normal, local_name!("sub"), 0),
        "sup" => (TagClass::Normal, local_name!("sup"), 0),
        "canvas" => (TagClass::Normal, local_name!("canvas"), 0),
        "picture" => (TagClass::Normal, local_name!("picture"), 0),
        "video" => (TagClass::Normal, local_name!("video"), 0),
        "audio" => (TagClass::Normal, local_name!("audio"), 0),
        "selectedcontent" => (
            TagClass::Normal,
            dyn_atom!("selectedcontent"),
            TAG_FLAG_SELECT_OPT,
        ),
        // Special HTML5 tree-builder / rawtext / foreign / active tags: defer to html5ever.
        "html" | "head" | "body" | "frameset" | "frame" | "noframes" | "iframe" | "script"
        | "style" | "template" | "svg" | "math" | "table" | "caption" | "colgroup" | "col"
        | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th" | "form" | "select" | "optgroup"
        | "option" | "textarea" | "title" | "noscript" | "noembed" | "plaintext" | "xmp"
        | "listing" | "pre" | "base" | "basefont" | "bgsound" | "link" | "meta" | "object"
        | "embed" | "applet" | "marquee" | "isindex" | "keygen" | "image" | "nobr" | "ruby"
        | "rt" | "rp" | "rb" | "rtc" | "menuitem" => (TagClass::Reject, local_name!(""), 0),
        _ => (TagClass::Normal, LocalName::from(tag), 0),
    }
}

/// Fused compile-time static `LocalName` atom + flag lookup for HTML attributes.
/// Top hot attributes stay inline (with thread-local cached `"data-id"` and
/// `"data-priority"` atoms); colder attributes live in `lookup_attr_name_cold`.
#[inline(always)]
fn lookup_attr_name(
    s: &str,
    atom_data_id: &LocalName,
    atom_data_priority: &LocalName,
) -> (LocalName, u8) {
    match s {
        "class" => (local_name!("class"), 0),
        "data-id" => (atom_data_id.clone(), 0),
        "data-priority" => (atom_data_priority.clone(), 0),
        "type" => (local_name!("type"), ATTR_FLAG_TYPE),
        "value" => (local_name!("value"), 0),
        "checked" => (local_name!("checked"), 0),
        "id" => (local_name!("id"), ATTR_FLAG_NAMED | ATTR_FLAG_ID),
        "name" => (local_name!("name"), ATTR_FLAG_NAMED),
        "href" => (local_name!("href"), 0),
        "style" => (local_name!("style"), ATTR_FLAG_STYLE),
        _ => lookup_attr_name_cold(s),
    }
}

#[inline(never)]
fn lookup_attr_name_cold(s: &str) -> (LocalName, u8) {
    match s {
        "src" => (local_name!("src"), 0),
        "disabled" => (local_name!("disabled"), 0),
        "placeholder" => (local_name!("placeholder"), 0),
        "for" => (local_name!("for"), 0),
        "title" => (local_name!("title"), 0),
        "role" => (local_name!("role"), 0),
        "tabindex" => (local_name!("tabindex"), 0),
        "rel" => (local_name!("rel"), 0),
        "alt" => (local_name!("alt"), 0),
        "width" => (local_name!("width"), 0),
        "height" => (local_name!("height"), 0),
        "target" => (local_name!("target"), 0),
        "hidden" => (local_name!("hidden"), 0),
        "selected" => (local_name!("selected"), 0),
        "readonly" => (local_name!("readonly"), 0),
        "required" => (local_name!("required"), 0),
        "lang" => (local_name!("lang"), 0),
        "dir" => (local_name!("dir"), 0),
        "slot" => (local_name!("slot"), 0),
        "is" => (dyn_atom!("is"), ATTR_FLAG_IS),
        "action" => (local_name!("action"), 0),
        "method" => (local_name!("method"), 0),
        "min" => (local_name!("min"), 0),
        "max" => (local_name!("max"), 0),
        "step" => (local_name!("step"), 0),
        "data-priority" => (dyn_atom!("data-priority"), 0),
        "data-index" => (dyn_atom!("data-index"), 0),
        "data-action" => (dyn_atom!("data-action"), 0),
        "data-state" => (dyn_atom!("data-state"), 0),
        "data-value" => (dyn_atom!("data-value"), 0),
        "data-key" => (dyn_atom!("data-key"), 0),
        "data-item" => (dyn_atom!("data-item"), 0),
        "data-testid" => (dyn_atom!("data-testid"), 0),
        "aria-label" => (dyn_atom!("aria-label"), 0),
        "aria-hidden" => (dyn_atom!("aria-hidden"), 0),
        "aria-checked" => (dyn_atom!("aria-checked"), 0),
        "aria-expanded" => (dyn_atom!("aria-expanded"), 0),
        "aria-selected" => (dyn_atom!("aria-selected"), 0),
        "aria-disabled" => (dyn_atom!("aria-disabled"), 0),
        "aria-controls" => (dyn_atom!("aria-controls"), 0),
        "aria-describedby" => (dyn_atom!("aria-describedby"), 0),
        "aria-labelledby" => (dyn_atom!("aria-labelledby"), 0),
        "aria-current" => (dyn_atom!("aria-current"), 0),
        "autocomplete" => (dyn_atom!("autocomplete"), 0),
        "autofocus" => (dyn_atom!("autofocus"), 0),
        _ => (LocalName::from(s), 0),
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

/// SIMD/SWAR scan from `start` for the first byte in `{stop, b'&', b'\r', 0}`.
#[inline]
fn find_text_or_attr_special(bytes: &[u8], start: usize, stop: u8) -> usize {
    let len = bytes.len();
    let mut i = start;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vceqq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vorrq_u8, vreinterpret_u64_u8,
            vreinterpretq_u16_u8, vshrn_n_u16,
        };
        // SAFETY: NEON is mandatory on aarch64; `i + 16 <= len` bounds every load.
        unsafe {
            let v_stop = vdupq_n_u8(stop);
            let v_amp = vdupq_n_u8(b'&');
            let v_cr = vdupq_n_u8(b'\r');
            let v_nul = vdupq_n_u8(0);
            let ptr = bytes.as_ptr();
            while i + 16 <= len {
                let c = vld1q_u8(ptr.add(i));
                let m = vorrq_u8(
                    vorrq_u8(vceqq_u8(c, v_stop), vceqq_u8(c, v_amp)),
                    vorrq_u8(vceqq_u8(c, v_cr), vceqq_u8(c, v_nul)),
                );
                let narrow = vshrn_n_u16::<4>(vreinterpretq_u16_u8(m));
                let mask = vget_lane_u64::<0>(vreinterpret_u64_u8(narrow));
                if mask != 0 {
                    return i + (mask.trailing_zeros() >> 2) as usize;
                }
                i += 16;
            }
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        const LO: u64 = 0x0101_0101_0101_0101;
        const HI: u64 = 0x8080_8080_8080_8080;
        let s_stop = u64::from(stop) * LO;
        const S_AMP: u64 = (b'&' as u64) * LO;
        const S_CR: u64 = (b'\r' as u64) * LO;
        while i + 8 <= len {
            let w = u64::from_le_bytes([
                bytes[i],
                bytes[i + 1],
                bytes[i + 2],
                bytes[i + 3],
                bytes[i + 4],
                bytes[i + 5],
                bytes[i + 6],
                bytes[i + 7],
            ]);
            let x0 = w ^ s_stop;
            let x1 = w ^ S_AMP;
            let x2 = w ^ S_CR;
            let m = ((x0.wrapping_sub(LO) & !x0)
                | (x1.wrapping_sub(LO) & !x1)
                | (x2.wrapping_sub(LO) & !x2)
                | (w.wrapping_sub(LO) & !w))
                & HI;
            if m != 0 {
                return i + (m.trailing_zeros() >> 3) as usize;
            }
            i += 8;
        }
    }
    let hi = stop.max(b'&');
    while i < len {
        let b = bytes[i];
        if b <= hi && (b == stop || b == b'&' || b == b'\r' || b == 0) {
            return i;
        }
        i += 1;
    }
    len
}

/// SIMD/SWAR scan from `start` for the first byte in `{stop, 0}` (used after
/// `has_special` is already set so `&` and `\r` no longer interrupt the scan).
#[inline]
fn find_stop_or_nul(bytes: &[u8], start: usize, stop: u8) -> usize {
    let len = bytes.len();
    let mut i = start;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vceqq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vorrq_u8, vreinterpret_u64_u8,
            vreinterpretq_u16_u8, vshrn_n_u16,
        };
        // SAFETY: NEON is mandatory on aarch64; `i + 16 <= len` bounds every load.
        unsafe {
            let v_stop = vdupq_n_u8(stop);
            let v_nul = vdupq_n_u8(0);
            let ptr = bytes.as_ptr();
            while i + 16 <= len {
                let c = vld1q_u8(ptr.add(i));
                let m = vorrq_u8(vceqq_u8(c, v_stop), vceqq_u8(c, v_nul));
                let narrow = vshrn_n_u16::<4>(vreinterpretq_u16_u8(m));
                let mask = vget_lane_u64::<0>(vreinterpret_u64_u8(narrow));
                if mask != 0 {
                    return i + (mask.trailing_zeros() >> 2) as usize;
                }
                i += 16;
            }
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        const LO: u64 = 0x0101_0101_0101_0101;
        const HI: u64 = 0x8080_8080_8080_8080;
        let s_stop = u64::from(stop) * LO;
        while i + 8 <= len {
            let w = u64::from_le_bytes([
                bytes[i],
                bytes[i + 1],
                bytes[i + 2],
                bytes[i + 3],
                bytes[i + 4],
                bytes[i + 5],
                bytes[i + 6],
                bytes[i + 7],
            ]);
            let x0 = w ^ s_stop;
            let m = ((x0.wrapping_sub(LO) & !x0) | (w.wrapping_sub(LO) & !w)) & HI;
            if m != 0 {
                return i + (m.trailing_zeros() >> 3) as usize;
            }
            i += 8;
        }
    }
    while i < len {
        let b = bytes[i];
        if b == stop || b == 0 {
            return i;
        }
        i += 1;
    }
    len
}

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

/// Returns `true` when `local` is a safe HTML container element for fast
/// fragment parsing (no special HTML5 tokenizer/insertion-mode state).
#[inline]
fn is_safe_context_tag(local: &str) -> bool {
    !matches!(
        local,
        "html"
            | "head"
            | "frameset"
            | "frame"
            | "noframes"
            | "iframe"
            | "script"
            | "style"
            | "template"
            | "svg"
            | "math"
            | "table"
            | "caption"
            | "colgroup"
            | "col"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "td"
            | "th"
            | "form"
            | "select"
            | "optgroup"
            | "option"
            | "textarea"
            | "title"
            | "noscript"
            | "noembed"
            | "plaintext"
            | "xmp"
            | "listing"
            | "pre"
            | "object"
            | "embed"
            | "ruby"
            | "rt"
            | "rp"
            | "p"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TagClass {
    Normal,
    Void,
    Reject,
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
fn parse_quoted_attr_val(html: &str, bytes: &[u8], start: usize, q: u8) -> Option<(String, usize)> {
    let len = bytes.len();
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
    let val = if start == v_end {
        String::new()
    } else if v_special {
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
    ids: Vec<NodeId>,
    top_roots: Vec<NodeId>,
    last_top_root: u32,
    atom_data_id: LocalName,
    atom_data_priority: LocalName,
}

impl FastParseScratch {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            open_stack: Vec::with_capacity(16),
            ids: Vec::new(),
            top_roots: Vec::new(),
            last_top_root: NONE_IDX,
            atom_data_id: LocalName::from("data-id"),
            atom_data_priority: LocalName::from("data-priority"),
        }
    }

    fn reset(&mut self) {
        self.nodes.clear();
        self.open_stack.clear();
        self.ids.clear();
        self.top_roots.clear();
        self.last_top_root = NONE_IDX;
        if self.nodes.capacity() > 8192 {
            self.nodes.shrink_to(2048);
        }
        if self.ids.capacity() > 8192 {
            self.ids.shrink_to(2048);
        }
        if self.top_roots.capacity() > 4096 {
            self.top_roots.shrink_to(512);
        }
    }

    #[inline(always)]
    fn push_node(&mut self, parent: u32, data: NodeData) -> u32 {
        let idx = self.nodes.len() as u32;
        let prev_sibling = if parent != NONE_IDX {
            let p = &mut self.nodes[parent as usize];
            let prev = p.last_child;
            if prev == NONE_IDX {
                p.first_child = idx;
            }
            p.last_child = idx;
            p.child_count = p.child_count.saturating_add(1);
            prev
        } else {
            let prev = self.last_top_root;
            self.last_top_root = idx;
            prev
        };
        if prev_sibling != NONE_IDX {
            self.nodes[prev_sibling as usize].next_sibling = idx;
        }
        self.nodes.push(BatchNode {
            data,
            parent,
            first_child: NONE_IDX,
            last_child: NONE_IDX,
            prev_sibling,
            next_sibling: NONE_IDX,
            child_count: 0,
        });
        idx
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
    let bytes = html.as_bytes();
    let len = bytes.len();
    if len > (u32::MAX as usize) {
        return None;
    }
    scratch.nodes.clear();
    scratch.open_stack.clear();
    scratch.last_top_root = NONE_IDX;
    let est = (len / 12).clamp(8, 4096);
    if scratch.nodes.capacity() < est {
        scratch.nodes.reserve(est);
    }
    let mut pos = 0usize;
    let mut cur_parent = NONE_IDX;
    let mut stats = FastParseStats::default();
    let mut name_buf = [0u8; 64];
    let mut open_p: u32 = 0;
    let mut open_a: u32 = 0;
    let mut open_btn: u32 = 0;
    let mut open_heading: u32 = 0;
    let mut open_li: u32 = 0;
    let mut open_dd_dt: u32 = 0;
    let mut active_conflicts: u8 = 0;

    while pos < len {
        if bytes[pos] != b'<' {
            let start = pos;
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
            let contents = if has_special {
                decode_html_text_known_special(text_raw)?
            } else {
                text_raw.to_string()
            };
            scratch.push_node(cur_parent, NodeData::Text { contents });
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
        if b1 == b'!' || b1 == b'?' {
            return None;
        }

        // End tag: `</tagName>`
        if b1 == b'/' {
            let start = after_lt + 1;
            // Fast path: match the expected top-of-stack lowercase tag + `>` directly.
            let (open_flags, next_pos) = if let Some(&open) = scratch.open_stack.last()
                && !open.upper
                && start + (open.len as usize) < len
                && bytes[start + (open.len as usize)] == b'>'
                && &bytes[start..start + (open.len as usize)] == open.raw(bytes)
            {
                let of = u16::from(open.flags);
                let next = start + (open.len as usize) + 1;
                scratch.open_stack.pop();
                (of, next)
            } else {
                let mut i = start;
                if i >= len || !bytes[i].is_ascii_alphabetic() {
                    return None;
                }
                let mut has_upper = bytes[i].is_ascii_uppercase();
                i += 1;
                while i < len {
                    let c = TAG_CHAR_TABLE[bytes[i] as usize];
                    if c == 0 {
                        break;
                    }
                    if c == 2 {
                        has_upper = true;
                    }
                    i += 1;
                }
                let tlen = i - start;
                if tlen == 0 || tlen > name_buf.len() {
                    return None;
                }
                let close_bytes = if !has_upper {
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
                let open = scratch.open_stack.pop()?;
                if !open.eq_lower(bytes, close_bytes) {
                    return None;
                }
                (u16::from(open.flags), i + 1)
            };
            if (open_flags
                & (TAG_FLAG_P
                    | TAG_FLAG_A
                    | TAG_FLAG_BTN
                    | TAG_FLAG_HEADING
                    | TAG_FLAG_LI
                    | TAG_FLAG_DD_DT))
                != 0
            {
                if (open_flags & TAG_FLAG_P) != 0 {
                    open_p = open_p.saturating_sub(1);
                    if open_p == 0 {
                        active_conflicts &= !(TAG_FLAG_CLOSES_P as u8);
                    }
                } else if (open_flags & TAG_FLAG_LI) != 0 {
                    open_li = open_li.saturating_sub(1);
                    if open_li == 0 {
                        active_conflicts &= !(TAG_FLAG_LI as u8);
                    }
                } else if (open_flags & TAG_FLAG_A) != 0 {
                    open_a = open_a.saturating_sub(1);
                    if open_a == 0 {
                        active_conflicts &= !(TAG_FLAG_A as u8);
                    }
                } else if (open_flags & TAG_FLAG_BTN) != 0 {
                    open_btn = open_btn.saturating_sub(1);
                    if open_btn == 0 {
                        active_conflicts &= !(TAG_FLAG_BTN as u8);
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
            cur_parent = scratch.open_stack.last().map_or(NONE_IDX, |e| e.node_idx);
            pos = next_pos;
            continue;
        }

        // Start tag: `<tagName ...>`
        if !b1.is_ascii_alphabetic() {
            return None;
        }
        let start = after_lt;
        let mut has_upper = b1.is_ascii_uppercase();
        let mut has_hyphen = false;
        let mut i = start + 1;
        while i < len {
            let c = TAG_CHAR_TABLE[bytes[i] as usize];
            if c == 0 {
                break;
            }
            if c == 2 {
                has_upper = true;
            } else if c == 3 {
                has_hyphen = true;
            }
            i += 1;
        }
        let tlen = i - start;
        if tlen > 30 {
            return None;
        }
        // Reject malformed delimiter right after tag name (e.g. `<div:foo>`, `<div=1>`).
        if i >= len || (!is_ascii_ws(bytes[i]) && bytes[i] != b'>' && bytes[i] != b'/') {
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
        if bytes[i] == b'>' {
            i += 1;
        } else {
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
                // Read attribute name via 256-byte table lookup.
                let a_start = i;
                let mut a_upper = false;
                while i < len {
                    match ATTR_NAME_TABLE[bytes[i] as usize] {
                        0 => i += 1,
                        1 => {
                            a_upper = true;
                            i += 1;
                        }
                        2 => break,
                        _ => return None,
                    }
                }
                let alen = i - a_start;
                if alen == 0 || alen > name_buf.len() {
                    return None;
                }
                let aname = if !a_upper {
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
                if !attrs.is_empty() && attrs.iter().any(|a| a.name.local == attr_local) {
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
                    let (v, next_i) = parse_quoted_attr_val(html, bytes, i + 2, b'"')?;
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
                            let (v, next_i) = parse_quoted_attr_val(html, bytes, i + 1, q)?;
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
                                if b == b'&' || b == b'\r' {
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
                let next_is_gt = i < len && bytes[i] == b'>';
                if attrs.is_empty() {
                    let cap = if next_is_gt || (i < len && bytes[i] == b'/') {
                        1
                    } else {
                        3
                    };
                    attrs.reserve_exact(cap);
                }
                attrs.push(Attribute {
                    name: QualName::new(None, ns!(), attr_local),
                    value: val,
                });
                if next_is_gt {
                    i += 1;
                    break;
                }
            }
        }

        // Non-void HTML elements are NOT self-closing in HTML5 (`<div/>` stays open).
        if self_closing && cls != TagClass::Void {
            return None;
        }

        let elem_idx = scratch.push_node(
            cur_parent,
            NodeData::Element {
                name: QualName::new(None, ns!(html), local_name),
                attrs,
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            },
        );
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
                if (tag_flags & TAG_FLAG_P) != 0 {
                    open_p += 1;
                    active_conflicts |= TAG_FLAG_CLOSES_P as u8;
                } else if (tag_flags & TAG_FLAG_LI) != 0 {
                    open_li += 1;
                    active_conflicts |= TAG_FLAG_LI as u8;
                } else if (tag_flags & TAG_FLAG_A) != 0 {
                    open_a += 1;
                    active_conflicts |= TAG_FLAG_A as u8;
                } else if (tag_flags & TAG_FLAG_BTN) != 0 {
                    open_btn += 1;
                    active_conflicts |= TAG_FLAG_BTN as u8;
                } else if (tag_flags & TAG_FLAG_HEADING) != 0 {
                    open_heading += 1;
                    active_conflicts |= TAG_FLAG_HEADING as u8;
                } else {
                    open_dd_dt += 1;
                    active_conflicts |= TAG_FLAG_DD_DT as u8;
                }
            }
            scratch.open_stack.push(OpenEntry {
                node_idx: elem_idx,
                start: start as u32,
                len: tlen as u8,
                flags: tag_flags as u8,
                upper: has_upper,
            });
            cur_parent = elem_idx;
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
    if find_text_or_attr_special(bytes, 0, b'<') >= bytes.len() {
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
            _ => out.push('?'),
        });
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
            "<!-- comment --><div>hi</div>",
            "<!DOCTYPE html><div>hi</div>",
            "<?pi x?>",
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
        ] {
            assert_fragment_parity(tricky, false);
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
}
