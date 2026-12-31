//! Compile-time byte, tag, and attribute lookup tables for `fast_html_parse.rs`.

use std::sync::OnceLock;

use diting_dom::diting_html5ever::{LocalName, Namespace, local_name, ns};
use diting_dom::tree::Attribute;

pub(super) const TAG_FLAG_P: u16 = 1 << 0;
pub(super) const TAG_FLAG_A: u16 = 1 << 1;
pub(super) const TAG_FLAG_BTN: u16 = 1 << 2;
pub(super) const TAG_FLAG_HEADING: u16 = 1 << 3;
pub(super) const TAG_FLAG_CLOSES_P: u16 = 1 << 4;
pub(super) const TAG_FLAG_LI: u16 = 1 << 5;
pub(super) const TAG_FLAG_DD_DT: u16 = 1 << 6;
pub(super) const TAG_FLAG_FORM: u16 = 1 << 7;
pub(super) const TAG_FLAG_IMG: u16 = 1 << 8;
pub(super) const TAG_FLAG_INPUT: u16 = 1 << 9;
pub(super) const TAG_FLAG_DETAILS: u16 = 1 << 10;
pub(super) const TAG_FLAG_SELECT_OPT: u16 = 1 << 11;
pub(super) const TAG_HTML_FLAG_MASK: u16 =
    TAG_FLAG_IMG | TAG_FLAG_INPUT | TAG_FLAG_DETAILS | TAG_FLAG_SELECT_OPT;

pub(super) const ATTR_FLAG_NAMED: u8 = 1 << 0;
pub(super) const ATTR_FLAG_STYLE: u8 = 1 << 1;
pub(super) const ATTR_FLAG_ID: u8 = 1 << 2;
pub(super) const ATTR_FLAG_IS: u8 = 1 << 3;
pub(super) const ATTR_FLAG_TYPE: u8 = 1 << 4;

/// 256-byte lookup table for tag-name characters:
/// `0` = stop, `1` = lowercase/digit, `3` = ASCII uppercase (bit 1), `5` = hyphen (bit 2).
pub(super) const TAG_CHAR_TABLE: [u8; 256] = {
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
    t[b'-' as usize] = 5;
    let mut b = b'A';
    while b <= b'Z' {
        t[b as usize] = 3;
        b += 1;
    }
    t
};

/// 256-byte lookup table for attribute-name characters:
/// `0` = valid lowercase ASCII, `1` = uppercase ASCII, `2` = terminator, `3` = reject.
pub(super) const ATTR_NAME_TABLE: [u8; 256] = {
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TagClass {
    Normal,
    Void,
    SvgRoot,
    Table,
    TableSection,
    TableRow,
    TableCell,
    Reject,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SvgTagKind {
    Normal,
    Style,
    Svg,
    Reject,
}

macro_rules! dyn_atom {
    ($lit:literal) => {{
        static A: OnceLock<LocalName> = OnceLock::new();
        A.get_or_init(|| LocalName::from($lit)).clone()
    }};
}

/// Fused single-match start-tag classifier + compile-time `LocalName` atom +
/// HTML5 implicit-close flag bitmask. Top hot tags stay inline; colder tags
/// live in `lookup_start_tag_cold` to keep `parse_into_scratch` compact in I-cache.
#[inline(always)]
pub(super) fn lookup_start_tag(tag: &str) -> (TagClass, LocalName, u16) {
    match tag {
        "div" => (TagClass::Normal, local_name!("div"), TAG_FLAG_CLOSES_P),
        "span" => (TagClass::Normal, local_name!("span"), 0),
        "li" => (
            TagClass::Normal,
            local_name!("li"),
            TAG_FLAG_LI | TAG_FLAG_CLOSES_P,
        ),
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
        "svg" => (TagClass::SvgRoot, local_name!("svg"), 0),
        "strong" => (TagClass::Normal, local_name!("strong"), 0),
        _ => lookup_start_tag_cold(tag),
    }
}

/// Fused SVG foreign-content start-tag classifier + compile-time `LocalName`.
/// Only allows pure SVG tags that never trigger HTML breakout or HTML
/// integration points (`foreignObject`, `desc`, `title`, `script` all reject).
#[inline(always)]
pub(super) fn lookup_svg_start_tag(tag: &str) -> (SvgTagKind, LocalName) {
    match tag {
        "path" => (SvgTagKind::Normal, local_name!("path")),
        "rect" => (SvgTagKind::Normal, local_name!("rect")),
        "defs" => (SvgTagKind::Normal, local_name!("defs")),
        "style" => (SvgTagKind::Style, local_name!("style")),
        "svg" => (SvgTagKind::Svg, local_name!("svg")),
        "g" => (SvgTagKind::Normal, local_name!("g")),
        "circle" => (SvgTagKind::Normal, local_name!("circle")),
        "line" => (SvgTagKind::Normal, local_name!("line")),
        "polygon" => (SvgTagKind::Normal, local_name!("polygon")),
        "polyline" => (SvgTagKind::Normal, local_name!("polyline")),
        "ellipse" => (SvgTagKind::Normal, local_name!("ellipse")),
        _ => lookup_svg_start_tag_cold(tag),
    }
}

#[inline(never)]
fn lookup_svg_start_tag_cold(tag: &str) -> (SvgTagKind, LocalName) {
    match tag {
        "use" => (SvgTagKind::Normal, local_name!("use")),
        "symbol" => (SvgTagKind::Normal, local_name!("symbol")),
        "mask" => (SvgTagKind::Normal, local_name!("mask")),
        "stop" => (SvgTagKind::Normal, local_name!("stop")),
        "pattern" => (SvgTagKind::Normal, local_name!("pattern")),
        "marker" => (SvgTagKind::Normal, local_name!("marker")),
        "text" => (SvgTagKind::Normal, local_name!("text")),
        "tspan" => (SvgTagKind::Normal, local_name!("tspan")),
        "clippath" => (SvgTagKind::Normal, local_name!("clipPath")),
        "lineargradient" => (SvgTagKind::Normal, local_name!("linearGradient")),
        "radialgradient" => (SvgTagKind::Normal, local_name!("radialGradient")),
        _ => (SvgTagKind::Reject, local_name!("")),
    }
}

/// Fused SVG foreign-content attribute lookup (including `xmlns` namespace
/// normalization and SVG camelCase attribute adjustments). Returns `None` on
/// rare SVG filter/animation attributes that need HTML5 case adjustment so the
/// caller falls back cleanly to `html5ever`.
#[inline(always)]
pub(super) fn lookup_svg_attr_name(
    s: &str,
    atom_focusable: &LocalName,
) -> Option<(Namespace, LocalName, u8)> {
    match s {
        "d" => Some((ns!(), local_name!("d"), 0)),
        "class" => Some((ns!(), local_name!("class"), 0)),
        "width" => Some((ns!(), local_name!("width"), 0)),
        "height" => Some((ns!(), local_name!("height"), 0)),
        "x" => Some((ns!(), local_name!("x"), 0)),
        "y" => Some((ns!(), local_name!("y"), 0)),
        "rx" => Some((ns!(), local_name!("rx"), 0)),
        "xmlns" => Some((ns!(xmlns), local_name!("xmlns"), 0)),
        "style" => Some((ns!(), local_name!("style"), ATTR_FLAG_STYLE)),
        "focusable" => Some((ns!(), atom_focusable.clone(), 0)),
        "aria-hidden" => Some((ns!(), local_name!("aria-hidden"), 0)),
        "id" => Some((ns!(), local_name!("id"), ATTR_FLAG_NAMED | ATTR_FLAG_ID)),
        "viewbox" => Some((ns!(), local_name!("viewBox"), 0)),
        _ => lookup_svg_attr_name_cold(s),
    }
}

#[inline(never)]
fn lookup_svg_attr_name_cold(s: &str) -> Option<(Namespace, LocalName, u8)> {
    match s {
        "ry" => Some((ns!(), local_name!("ry"), 0)),
        "cx" => Some((ns!(), local_name!("cx"), 0)),
        "cy" => Some((ns!(), local_name!("cy"), 0)),
        "r" => Some((ns!(), local_name!("r"), 0)),
        "fill" => Some((ns!(), local_name!("fill"), 0)),
        "stroke" => Some((ns!(), local_name!("stroke"), 0)),
        "stroke-width" => Some((ns!(), local_name!("stroke-width"), 0)),
        "stroke-linecap" => Some((ns!(), local_name!("stroke-linecap"), 0)),
        "stroke-linejoin" => Some((ns!(), local_name!("stroke-linejoin"), 0)),
        "fill-rule" => Some((ns!(), local_name!("fill-rule"), 0)),
        "clip-rule" => Some((ns!(), local_name!("clip-rule"), 0)),
        "clip-path" => Some((ns!(), local_name!("clip-path"), 0)),
        "transform" => Some((ns!(), local_name!("transform"), 0)),
        "opacity" => Some((ns!(), local_name!("opacity"), 0)),
        "points" => Some((ns!(), local_name!("points"), 0)),
        "offset" => Some((ns!(), local_name!("offset"), 0)),
        "stop-color" => Some((ns!(), local_name!("stop-color"), 0)),
        "stop-opacity" => Some((ns!(), local_name!("stop-opacity"), 0)),
        "role" => Some((ns!(), local_name!("role"), 0)),
        "aria-label" => Some((ns!(), local_name!("aria-label"), 0)),
        "aria-labelledby" => Some((ns!(), local_name!("aria-labelledby"), 0)),
        "aria-describedby" => Some((ns!(), local_name!("aria-describedby"), 0)),
        "tabindex" => Some((ns!(), local_name!("tabindex"), 0)),
        "name" => Some((ns!(), local_name!("name"), ATTR_FLAG_NAMED)),
        "is" => Some((ns!(), dyn_atom!("is"), ATTR_FLAG_IS)),
        "preserveaspectratio" => Some((ns!(), local_name!("preserveAspectRatio"), 0)),
        // Defer all other HTML5 `adjust_svg_attributes` camelCase names to html5ever.
        "attributename"
        | "attributetype"
        | "basefrequency"
        | "baseprofile"
        | "calcmode"
        | "clippathunits"
        | "diffuseconstant"
        | "edgemode"
        | "filterunits"
        | "glyphref"
        | "gradienttransform"
        | "gradientunits"
        | "kernelmatrix"
        | "kernelunitlength"
        | "keypoints"
        | "keysplines"
        | "keytimes"
        | "lengthadjust"
        | "limitingconeangle"
        | "markerheight"
        | "markerunits"
        | "markerwidth"
        | "maskcontentunits"
        | "maskunits"
        | "numoctaves"
        | "pathlength"
        | "patterncontentunits"
        | "patterntransform"
        | "patternunits"
        | "pointsatx"
        | "pointsaty"
        | "pointsatz"
        | "preservealpha"
        | "primitiveunits"
        | "refx"
        | "refy"
        | "repeatcount"
        | "repeatdur"
        | "requiredextensions"
        | "requiredfeatures"
        | "specularconstant"
        | "specularexponent"
        | "spreadmethod"
        | "startoffset"
        | "stddeviation"
        | "stitchtiles"
        | "surfacescale"
        | "systemlanguage"
        | "tablevalues"
        | "targetx"
        | "targety"
        | "textlength"
        | "viewtarget"
        | "xchannelselector"
        | "ychannelselector"
        | "zoomandpan" => None,
        _ => Some((ns!(), LocalName::from(s), 0)),
    }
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
        "dt" => (
            TagClass::Normal,
            local_name!("dt"),
            TAG_FLAG_DD_DT | TAG_FLAG_CLOSES_P,
        ),
        "dd" => (
            TagClass::Normal,
            local_name!("dd"),
            TAG_FLAG_DD_DT | TAG_FLAG_CLOSES_P,
        ),
        "center" => (TagClass::Normal, local_name!("center"), TAG_FLAG_CLOSES_P),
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
        "abbr" => (TagClass::Normal, local_name!("abbr"), 0),
        "form" => (
            TagClass::Normal,
            local_name!("form"),
            TAG_FLAG_FORM | TAG_FLAG_CLOSES_P,
        ),
        "table" => (TagClass::Table, local_name!("table"), TAG_FLAG_CLOSES_P),
        "thead" => (TagClass::TableSection, local_name!("thead"), 0),
        "tbody" => (TagClass::TableSection, local_name!("tbody"), 0),
        "tfoot" => (TagClass::TableSection, local_name!("tfoot"), 0),
        "tr" => (TagClass::TableRow, local_name!("tr"), 0),
        "td" => (TagClass::TableCell, local_name!("td"), 0),
        "th" => (TagClass::TableCell, local_name!("th"), 0),
        "selectedcontent" => (
            TagClass::Normal,
            dyn_atom!("selectedcontent"),
            TAG_FLAG_SELECT_OPT,
        ),
        // Special HTML5 tree-builder / rawtext / foreign / active tags: defer to html5ever.
        "html" | "head" | "body" | "frameset" | "frame" | "noframes" | "iframe" | "script"
        | "style" | "template" | "math" | "caption" | "colgroup" | "col" | "select"
        | "optgroup" | "option" | "textarea" | "title" | "noscript" | "noembed" | "plaintext"
        | "xmp" | "listing" | "pre" | "base" | "basefont" | "bgsound" | "link" | "meta"
        | "object" | "embed" | "applet" | "marquee" | "isindex" | "keygen" | "image" | "nobr"
        | "ruby" | "rt" | "rp" | "rb" | "rtc" | "menuitem" => {
            (TagClass::Reject, local_name!(""), 0)
        }
        _ => (TagClass::Normal, LocalName::from(tag), 0),
    }
}

/// Fused compile-time static `LocalName` atom + flag lookup for HTML attributes.
/// Top hot attributes stay inline (with thread-local cached `"data-id"` and
/// `"data-priority"` atoms); colder attributes live in `lookup_attr_name_cold`.
#[inline(always)]
pub(super) fn lookup_attr_name(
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
        "data-index" => (dyn_atom!("data-index"), 0),
        "data-action" => (dyn_atom!("data-action"), 0),
        "data-state" => (dyn_atom!("data-state"), 0),
        "data-value" => (dyn_atom!("data-value"), 0),
        "data-key" => (dyn_atom!("data-key"), 0),
        "data-item" => (dyn_atom!("data-item"), 0),
        "data-testid" => (dyn_atom!("data-testid"), 0),
        "aria-label" => (local_name!("aria-label"), 0),
        "aria-hidden" => (local_name!("aria-hidden"), 0),
        "aria-checked" => (local_name!("aria-checked"), 0),
        "aria-expanded" => (local_name!("aria-expanded"), 0),
        "aria-selected" => (local_name!("aria-selected"), 0),
        "aria-disabled" => (local_name!("aria-disabled"), 0),
        "aria-controls" => (local_name!("aria-controls"), 0),
        "aria-describedby" => (local_name!("aria-describedby"), 0),
        "aria-labelledby" => (local_name!("aria-labelledby"), 0),
        "aria-current" => (local_name!("aria-current"), 0),
        "aria-invalid" => (local_name!("aria-invalid"), 0),
        "scope" => (local_name!("scope"), 0),
        "autocomplete" => (local_name!("autocomplete"), 0),
        "autofocus" => (local_name!("autofocus"), 0),
        _ => (LocalName::from(s), 0),
    }
}

/// Returns `true` when `local` is a safe HTML container element for fast
/// fragment parsing (no special HTML5 tokenizer/insertion-mode state).
#[inline]
pub(super) fn is_safe_context_tag(local: &str) -> bool {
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

/// Returns `true` if `bytes` contains any `&`, `\r`, or NUL byte.
/// When `false`, the parser runs on the single-byte SIMD fast path with zero
/// entity decoding or CR/NUL branches.
#[inline]
pub(super) fn contains_amp_cr_or_nul(bytes: &[u8]) -> bool {
    let len = bytes.len();
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vceqq_u8, vdupq_n_u8, vld1q_u8, vmaxvq_u8, vorrq_u8};
        // SAFETY: NEON is mandatory on aarch64; bounds checked before every load.
        unsafe {
            let v_amp = vdupq_n_u8(b'&');
            let v_cr = vdupq_n_u8(b'\r');
            let v_nul = vdupq_n_u8(0);
            let ptr = bytes.as_ptr();
            // Accumulate NEON matches across 1024-byte blocks before reducing
            // to GPR via `vmaxvq_u8`, avoiding a NEON->GPR stall every 64 bytes
            // on the common clean-HTML path while preserving fast early exit.
            while i + 64 <= len {
                let block_end = (i + 1024).min(len & !63);
                let mut acc = vdupq_n_u8(0);
                while i < block_end {
                    let c0 = vld1q_u8(ptr.add(i));
                    let c1 = vld1q_u8(ptr.add(i + 16));
                    let c2 = vld1q_u8(ptr.add(i + 32));
                    let c3 = vld1q_u8(ptr.add(i + 48));
                    let m0 = vorrq_u8(
                        vorrq_u8(vceqq_u8(c0, v_amp), vceqq_u8(c0, v_cr)),
                        vceqq_u8(c0, v_nul),
                    );
                    let m1 = vorrq_u8(
                        vorrq_u8(vceqq_u8(c1, v_amp), vceqq_u8(c1, v_cr)),
                        vceqq_u8(c1, v_nul),
                    );
                    let m2 = vorrq_u8(
                        vorrq_u8(vceqq_u8(c2, v_amp), vceqq_u8(c2, v_cr)),
                        vceqq_u8(c2, v_nul),
                    );
                    let m3 = vorrq_u8(
                        vorrq_u8(vceqq_u8(c3, v_amp), vceqq_u8(c3, v_cr)),
                        vceqq_u8(c3, v_nul),
                    );
                    acc = vorrq_u8(acc, vorrq_u8(vorrq_u8(m0, m1), vorrq_u8(m2, m3)));
                    i += 64;
                }
                if vmaxvq_u8(acc) != 0 {
                    return true;
                }
            }
            while i + 16 <= len {
                let c = vld1q_u8(ptr.add(i));
                let m = vorrq_u8(
                    vorrq_u8(vceqq_u8(c, v_amp), vceqq_u8(c, v_cr)),
                    vceqq_u8(c, v_nul),
                );
                if vmaxvq_u8(m) != 0 {
                    return true;
                }
                i += 16;
            }
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        const LO: u64 = 0x0101_0101_0101_0101;
        const HI: u64 = 0x8080_8080_8080_8080;
        const S_AMP: u64 = (b'&' as u64) * LO;
        const S_CR: u64 = (b'\r' as u64) * LO;
        while i + 8 <= len {
            let w = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
            let x1 = w ^ S_AMP;
            let x2 = w ^ S_CR;
            let m = ((x1.wrapping_sub(LO) & !x1)
                | (x2.wrapping_sub(LO) & !x2)
                | (w.wrapping_sub(LO) & !w))
                & HI;
            if m != 0 {
                return true;
            }
            i += 8;
        }
    }
    while i < len {
        let b = bytes[i];
        if b == b'&' || b == b'\r' || b == 0 {
            return true;
        }
        i += 1;
    }
    false
}

/// Single-byte SWAR+SIMD scan from `start` for `stop` (used when input has no
/// `&`, `\r`, or NUL bytes). Runs an 8-byte GPR SWAR probe first so short HTML
/// tokens (`<= 8` bytes: indentation, `"view"`, `"edit"`, `"toggle"`, `"id-N"`)
/// avoid NEON-to-GPR cross-domain transfer latency on Apple Silicon.
#[inline(always)]
pub(super) fn find_byte_fast(bytes: &[u8], start: usize, stop: u8) -> usize {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let len = bytes.len();
    let mut i = start;
    let ptr = bytes.as_ptr();
    if i + 8 <= len {
        // SAFETY: `i + 8 <= len` guarantees 8 readable bytes at `ptr.add(i)`.
        let w = unsafe { (ptr.add(i) as *const u64).read_unaligned().to_le() };
        let x = w ^ (u64::from(stop) * LO);
        let m = (x.wrapping_sub(LO) & !x) & HI;
        if m != 0 {
            return i + (m.trailing_zeros() >> 3) as usize;
        }
        i += 8;
    }
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vceqq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vreinterpret_u64_u8,
            vreinterpretq_u16_u8, vshrn_n_u16,
        };
        // SAFETY: NEON is mandatory on aarch64; `i + 16 <= len` bounds every load.
        unsafe {
            let v_stop = vdupq_n_u8(stop);
            while i + 16 <= len {
                let c = vld1q_u8(ptr.add(i));
                let m = vceqq_u8(c, v_stop);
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
        let s_stop = u64::from(stop) * LO;
        while i + 8 <= len {
            let w = unsafe { (ptr.add(i) as *const u64).read_unaligned().to_le() };
            let x = w ^ s_stop;
            let m = (x.wrapping_sub(LO) & !x) & HI;
            if m != 0 {
                return i + (m.trailing_zeros() >> 3) as usize;
            }
            i += 8;
        }
    }
    while i < len {
        // SAFETY: `i < len`.
        if unsafe { *ptr.add(i) } == stop {
            return i;
        }
        i += 1;
    }
    len
}

/// Find the closing `-->` of an HTML5 comment starting at `start` (immediately
/// after `<!--`). Returns `None` on unclosed EOF, `--!>` before `-->`, or any
/// `\r`/`\0` byte inside the body so the caller falls back cleanly to html5ever.
#[inline]
pub(super) fn find_comment_end<const NO_SPECIAL: bool>(
    bytes: &[u8],
    start: usize,
) -> Option<usize> {
    let len = bytes.len();
    let mut i = start;
    if NO_SPECIAL {
        while i < len {
            let hit = find_byte_fast(bytes, i, b'-');
            if hit >= len || hit + 2 >= len {
                return None;
            }
            if bytes[hit + 1] == b'-' {
                let b2 = bytes[hit + 2];
                if b2 == b'>' {
                    return Some(hit);
                }
                if b2 == b'!' && hit + 3 < len && bytes[hit + 3] == b'>' {
                    return None;
                }
            }
            i = hit + 1;
        }
        return None;
    }
    while i < len {
        let b = bytes[i];
        if b == b'-' {
            if i + 2 < len && bytes[i + 1] == b'-' {
                let b2 = bytes[i + 2];
                if b2 == b'>' {
                    return Some(i);
                }
                if b2 == b'!' && i + 3 < len && bytes[i + 3] == b'>' {
                    return None;
                }
            }
        } else if b == b'\r' || b == 0 {
            return None;
        }
        i += 1;
    }
    None
}

/// Find the closing `>` of an HTML5 bogus comment (`<?...>`) starting after `?`.
/// Returns `None` on unclosed EOF or any `\r`/`\0` byte inside the body.
#[inline]
pub(super) fn find_bogus_comment_end<const NO_SPECIAL: bool>(
    bytes: &[u8],
    start: usize,
) -> Option<usize> {
    let len = bytes.len();
    if NO_SPECIAL {
        let hit = find_byte_fast(bytes, start, b'>');
        return (hit < len).then_some(hit);
    }
    let mut i = start;
    while i < len {
        let b = bytes[i];
        if b == b'>' {
            return Some(i);
        }
        if b == b'\r' || b == 0 {
            return None;
        }
        i += 1;
    }
    None
}

/// SIMD/SWAR scan from `start` for the first byte in `{stop, b'&', b'\r', 0}`.
#[inline]
pub(super) fn find_text_or_attr_special(bytes: &[u8], start: usize, stop: u8) -> usize {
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
            let w = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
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
pub(super) fn find_stop_or_nul(bytes: &[u8], start: usize, stop: u8) -> usize {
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
            let w = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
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

/// Fast `String` clone bypassing external `_platform_memmove` dylib calls and
/// `RawVec` overflow/zero checks for short HTML values & indentation text nodes.
#[inline(always)]
pub(super) fn copy_str_fast(s: &str) -> String {
    let len = s.len();
    if len == 0 {
        return String::new();
    }
    let src = s.as_ptr();
    // SAFETY: `len > 0` and `len <= isize::MAX` (invariant of `&str`), so `Layout`
    // with align 1 is always valid; every branch writes `[0..len)` from valid UTF-8.
    unsafe {
        let layout = std::alloc::Layout::from_size_align_unchecked(len, 1);
        let dst = std::alloc::alloc(layout);
        if dst.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        if len <= 32 {
            if len >= 16 {
                let a = std::ptr::read_unaligned(src as *const u128);
                let b = std::ptr::read_unaligned(src.add(len - 16) as *const u128);
                std::ptr::write_unaligned(dst as *mut u128, a);
                std::ptr::write_unaligned(dst.add(len - 16) as *mut u128, b);
            } else if len >= 8 {
                let a = std::ptr::read_unaligned(src as *const u64);
                let b = std::ptr::read_unaligned(src.add(len - 8) as *const u64);
                std::ptr::write_unaligned(dst as *mut u64, a);
                std::ptr::write_unaligned(dst.add(len - 8) as *mut u64, b);
            } else if len >= 4 {
                let a = std::ptr::read_unaligned(src as *const u32);
                let b = std::ptr::read_unaligned(src.add(len - 4) as *const u32);
                std::ptr::write_unaligned(dst as *mut u32, a);
                std::ptr::write_unaligned(dst.add(len - 4) as *mut u32, b);
            } else {
                *dst = *src;
                *dst.add(len >> 1) = *src.add(len >> 1);
                *dst.add(len - 1) = *src.add(len - 1);
            }
        } else {
            std::ptr::copy_nonoverlapping(src, dst, len);
        }
        String::from_raw_parts(dst, len, len)
    }
}

const SMALL_ATTRS_CAP: usize = 8;

/// Stack-buffered attribute accumulator for `<= 8` attributes (99.99% of HTML
/// & SVG tags), spilling to `scratch.attrs_buf` only for wider elements.
pub(super) struct SmallAttrs<'a> {
    inline: [std::mem::MaybeUninit<Attribute>; SMALL_ATTRS_CAP],
    len: usize,
    spill: &'a mut Vec<Attribute>,
    spilled: bool,
}

impl<'a> SmallAttrs<'a> {
    #[inline(always)]
    pub(super) fn new(spill: &'a mut Vec<Attribute>) -> Self {
        debug_assert!(spill.is_empty());
        Self {
            inline: [const { std::mem::MaybeUninit::uninit() }; SMALL_ATTRS_CAP],
            len: 0,
            spill,
            spilled: false,
        }
    }

    #[inline(always)]
    pub(super) fn has_dup(&self, local: &LocalName) -> bool {
        if self.len == 0 {
            return false;
        }
        if !self.spilled {
            for j in 0..self.len {
                // SAFETY: slots `0..self.len` are initialized while `!self.spilled`.
                if unsafe { self.inline.get_unchecked(j).assume_init_ref() }
                    .name
                    .local
                    == *local
                {
                    return true;
                }
            }
            false
        } else {
            self.spill.iter().any(|a| a.name.local == *local)
        }
    }

    #[inline(always)]
    pub(super) fn push(&mut self, attr: Attribute) {
        if !self.spilled && self.len < SMALL_ATTRS_CAP {
            self.inline[self.len].write(attr);
            self.len += 1;
        } else {
            self.push_spill(attr);
        }
    }

    #[cold]
    #[inline(never)]
    fn push_spill(&mut self, attr: Attribute) {
        if !self.spilled {
            self.spill.reserve(SMALL_ATTRS_CAP + 4);
            for j in 0..self.len {
                // SAFETY: slots `0..self.len` are initialized; ownership moves into `self.spill`.
                let a = unsafe { self.inline[j].assume_init_read() };
                self.spill.push(a);
            }
            self.spilled = true;
        }
        self.spill.push(attr);
    }

    #[inline(always)]
    pub(super) fn into_vec(mut self) -> Vec<Attribute> {
        let n = self.len;
        if n == 0 {
            return Vec::new();
        }
        self.len = 0;
        if !self.spilled {
            let mut v = Vec::with_capacity(n);
            // SAFETY: `self.inline[..n]` are initialized; ownership moves into `v`
            // and `self.len = 0` prevents `Drop` from double-dropping them.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.inline.as_ptr() as *const Attribute,
                    v.as_mut_ptr(),
                    n,
                );
                v.set_len(n);
            }
            v
        } else {
            self.spilled = false;
            let k = self.spill.len();
            let mut v = Vec::with_capacity(k);
            // SAFETY: moves `k` initialized elements from `self.spill` into `v`.
            unsafe {
                std::ptr::copy_nonoverlapping(self.spill.as_ptr(), v.as_mut_ptr(), k);
                v.set_len(k);
                self.spill.set_len(0);
            }
            v
        }
    }
}

impl Drop for SmallAttrs<'_> {
    fn drop(&mut self) {
        if self.spilled {
            self.spill.clear();
        } else if self.len > 0 {
            for j in 0..self.len {
                // SAFETY: slots `0..self.len` remain initialized on early bailout.
                unsafe {
                    self.inline[j].assume_init_drop();
                }
            }
        }
    }
}

/// Decode common HTML5 character references and normalize `\r\n`/`\r` -> `\n`.
/// Caller guarantees `raw` contains no NUL bytes and at least one `&` or `\r`.
/// Returns `None` on any entity outside the exact fast table so callers fall
/// back cleanly to `html5ever`.
pub(super) fn decode_html_text_known_special(raw: &str) -> Option<String> {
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
        let next = bytes.get(i + 1).copied();
        let Some(nb) = next else {
            i += 1;
            continue;
        };
        if nb != b'#' && !nb.is_ascii_alphabetic() {
            i += 1;
            continue;
        }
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
