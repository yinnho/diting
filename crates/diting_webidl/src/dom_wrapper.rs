//! Native DOM wrapper table (`DomWrapperTable`), V8 internal-field accessors,
//! and zero-JS-constructor private allocators.
//!
//! Layout on every native DOM wrapper (`internal_field_count() >= 2`):
//! - `InternalField(0)`: `nid` (`i32`, generational `NodeId` raw value).
//! - `InternalField(1)`: `DOM_BRAND_MAGIC | DOM_BRAND_NODE | <subtype flags>`.
//!
//! Generational safety: `NodeId` is `[7 bits generation][24 bits slot]`. The
//! dense table indexes by `slot_idx = (nid as usize) & 0x00FF_FFFF` (capped at
//! `DENSE_SLOT_CAP`) and verifies `stored_nid == nid` on every read/update so a
//! recycled arena slot can never alias a stale wrapper.

mod table;
pub(crate) use table::*;

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute,
    PropertyDescriptor, ReturnValue,
};

use crate::webidl::dispatch::unwrap_platform_proxy;

type RawCb = unsafe extern "C" fn(*const FunctionCallbackInfo);

/// Zero-GC, zero-`PinScope` ASCII reader for 1-byte V8 strings (including
/// `ConsString`s such as `'card item-' + i`): copies directly via
/// `write_one_byte_v2` without flattening on the V8 heap. Returns `None` for
/// two-byte, non-ASCII, or `> buf.len()` strings so callers fall back cleanly.
#[inline]
pub(crate) fn v8_str_ascii_fast<'b>(
    isolate: &v8::Isolate,
    s: Local<'_, v8::String>,
    buf: &'b mut [u8],
) -> Option<&'b str> {
    if !s.is_onebyte() {
        return None;
    }
    let len = s.length();
    if len > buf.len() {
        return None;
    }
    if len == 0 {
        return Some("");
    }
    s.write_one_byte_v2(isolate, 0, &mut buf[..len], v8::WriteFlags::empty());
    let slice = &buf[..len];
    if slice.is_ascii() {
        // SAFETY: `is_ascii()` guarantees every byte is < 0x80 (valid UTF-8).
        Some(unsafe { std::str::from_utf8_unchecked(slice) })
    } else {
        None
    }
}

/// High-byte magic tag in `InternalField(1)` that fits in a signed 31-bit V8
/// Smi (`<= 0x3FFF_FFFF`) and is disjoint from WebIDL `dispatch.rs` brand IDs,
/// `URLPattern`, and geometry objects.
pub const DOM_BRAND_MAGIC: i32 = 0x2A00_0000;
pub const DOM_BRAND_MAGIC_MASK: i32 = 0x3F00_0000;

/// Unique internal-field count reserved exclusively for native 48-bit packed
/// DOM wrappers created by private Rust `ObjectTemplate`s / `cb_dom_alloc`.
/// No other object in the runtime uses count 3 (`2` = WebIDL/legacy DOM ctors,
/// `4` = native `NodeList`, `5` = `DOMQuad`/`DOMRect`, `18` = `DOMMatrix`).
pub(crate) const DOM_PACKED_FIELD_COUNT: usize = 3;
/// External-pointer tag (`0 <= tag <= V8_EMBEDDER_DATA_TAG_COUNT - 1`) for
/// `set_aligned_pointer_in_internal_field` / `get_aligned_pointer_from_internal_field`.
pub(crate) const DOM_PTR_TAG: u16 = 0;
/// 3-bit non-zero magic in bits `45..=47` of the 48-bit aligned pointer payload
/// (bits `48..=63` are strictly zero to satisfy V8's `kExternalPointerPayloadMask`).
const DOM_PACKED_MAGIC: usize = 0b101;
const DOM_PACKED_HAS_NID_BIT: usize = 1 << 44;

pub const DOM_BRAND_NODE: i32 = 1 << 0;
pub const DOM_BRAND_ELEMENT: i32 = 1 << 1;
pub const DOM_BRAND_HTML: i32 = 1 << 2;
pub const DOM_BRAND_SVG: i32 = 1 << 3;
pub const DOM_BRAND_MATHML: i32 = 1 << 4;
pub const DOM_BRAND_TEXT: i32 = 1 << 5;
pub const DOM_BRAND_COMMENT: i32 = 1 << 6;
pub const DOM_BRAND_DOCUMENT: i32 = 1 << 7;
pub const DOM_BRAND_FRAGMENT: i32 = 1 << 8;
pub const DOM_BRAND_SHADOW_ROOT: i32 = 1 << 9;
pub const DOM_BRAND_DOCTYPE: i32 = 1 << 10;
pub const DOM_BRAND_PI: i32 = 1 << 11;
pub const DOM_BRAND_CDATA: i32 = 1 << 12;
pub const DOM_BRAND_ATTR: i32 = 1 << 13;

/// Bits `14..=21` of `InternalField(1)` pack a `KNOWN_HTML_TAG_ID` (`1..=111`,
/// `0` = unknown/non-HTML/prefixed) for zero-`DomHost` `tagName`, `nodeName`,
/// `localName`, and special-tag (`<script>`/`<style>`/`<input>`) checks.
pub const DOM_TAG_ID_SHIFT: i32 = 14;
pub const DOM_TAG_ID_MASK: i32 = 0xFF << DOM_TAG_ID_SHIFT;

pub(crate) const HTML_TAG_INPUT: u8 = 9;
pub(crate) const HTML_TAG_FORM: u8 = 11;
pub(crate) const HTML_TAG_SELECT: u8 = 12;
pub(crate) const HTML_TAG_SCRIPT: u8 = 17;
pub(crate) const HTML_TAG_STYLE: u8 = 18;
pub(crate) const HTML_TAG_LINK: u8 = 19;
pub(crate) const HTML_TAG_HEAD: u8 = 21;
pub(crate) const HTML_TAG_TEMPLATE: u8 = 26;
pub(crate) const HTML_TAG_IFRAME: u8 = 28;

macro_rules! define_known_html_tags {
    ($(($id:expr, $lo:literal, $up:literal)),* $(,)?) => {
        pub(super) const KNOWN_HTML_TAGS: &[(&str, &str)] = &[$(($lo, $up)),*];

        /// Map an exact lowercase ASCII HTML element local name (no prefix) to its
        /// 1-based `KNOWN_HTML_TAG_ID` (`0` if unknown / uppercase / prefixed).
        #[inline]
        pub(crate) fn known_html_tag_id(lower: &str) -> u8 {
            match lower {
                $($lo => $id,)*
                _ => 0,
            }
        }
    };
}

define_known_html_tags!(
    (1, "div", "DIV"),
    (2, "span", "SPAN"),
    (3, "p", "P"),
    (4, "a", "A"),
    (5, "li", "LI"),
    (6, "ul", "UL"),
    (7, "ol", "OL"),
    (8, "img", "IMG"),
    (9, "input", "INPUT"),
    (10, "button", "BUTTON"),
    (11, "form", "FORM"),
    (12, "select", "SELECT"),
    (13, "option", "OPTION"),
    (14, "optgroup", "OPTGROUP"),
    (15, "textarea", "TEXTAREA"),
    (16, "label", "LABEL"),
    (17, "script", "SCRIPT"),
    (18, "style", "STYLE"),
    (19, "link", "LINK"),
    (20, "meta", "META"),
    (21, "head", "HEAD"),
    (22, "body", "BODY"),
    (23, "html", "HTML"),
    (24, "title", "TITLE"),
    (25, "base", "BASE"),
    (26, "template", "TEMPLATE"),
    (27, "slot", "SLOT"),
    (28, "iframe", "IFRAME"),
    (29, "frame", "FRAME"),
    (30, "dialog", "DIALOG"),
    (31, "details", "DETAILS"),
    (32, "video", "VIDEO"),
    (33, "audio", "AUDIO"),
    (34, "source", "SOURCE"),
    (35, "track", "TRACK"),
    (36, "canvas", "CANVAS"),
    (37, "area", "AREA"),
    (38, "table", "TABLE"),
    (39, "tr", "TR"),
    (40, "td", "TD"),
    (41, "th", "TH"),
    (42, "tbody", "TBODY"),
    (43, "thead", "THEAD"),
    (44, "tfoot", "TFOOT"),
    (45, "caption", "CAPTION"),
    (46, "col", "COL"),
    (47, "colgroup", "COLGROUP"),
    (48, "section", "SECTION"),
    (49, "header", "HEADER"),
    (50, "footer", "FOOTER"),
    (51, "nav", "NAV"),
    (52, "main", "MAIN"),
    (53, "article", "ARTICLE"),
    (54, "aside", "ASIDE"),
    (55, "h1", "H1"),
    (56, "h2", "H2"),
    (57, "h3", "H3"),
    (58, "h4", "H4"),
    (59, "h5", "H5"),
    (60, "h6", "H6"),
    (61, "br", "BR"),
    (62, "hr", "HR"),
    (63, "strong", "STRONG"),
    (64, "em", "EM"),
    (65, "b", "B"),
    (66, "i", "I"),
    (67, "u", "U"),
    (68, "s", "S"),
    (69, "small", "SMALL"),
    (70, "sub", "SUB"),
    (71, "sup", "SUP"),
    (72, "pre", "PRE"),
    (73, "code", "CODE"),
    (74, "blockquote", "BLOCKQUOTE"),
    (75, "figure", "FIGURE"),
    (76, "figcaption", "FIGCAPTION"),
    (77, "dl", "DL"),
    (78, "dt", "DT"),
    (79, "dd", "DD"),
    (80, "fieldset", "FIELDSET"),
    (81, "legend", "LEGEND"),
    (82, "output", "OUTPUT"),
    (83, "object", "OBJECT"),
    (84, "embed", "EMBED"),
    (85, "picture", "PICTURE"),
    (86, "summary", "SUMMARY"),
    (87, "time", "TIME"),
    (88, "mark", "MARK"),
    (89, "progress", "PROGRESS"),
    (90, "meter", "METER"),
    (91, "datalist", "DATALIST"),
    (92, "map", "MAP"),
    (93, "noscript", "NOSCRIPT"),
    (94, "ins", "INS"),
    (95, "del", "DEL"),
    (96, "abbr", "ABBR"),
    (97, "cite", "CITE"),
    (98, "dfn", "DFN"),
    (99, "kbd", "KBD"),
    (100, "q", "Q"),
    (101, "samp", "SAMP"),
    (102, "var", "VAR"),
    (103, "wbr", "WBR"),
    (104, "bdi", "BDI"),
    (105, "bdo", "BDO"),
    (106, "data", "DATA"),
    (107, "address", "ADDRESS"),
    (108, "hgroup", "HGROUP"),
    (109, "search", "SEARCH"),
    (110, "menu", "MENU"),
    (111, "frameset", "FRAMESET"),
);

#[inline]
pub fn html_tag_pair(tag_id: u8) -> Option<(&'static str, &'static str)> {
    (tag_id > 0)
        .then(|| KNOWN_HTML_TAGS.get((tag_id - 1) as usize).copied())
        .flatten()
}

#[inline]
pub(crate) fn dom_brand_with_tag(brand: i32, tag_id: u8) -> i32 {
    (brand & !DOM_TAG_ID_MASK) | ((i32::from(tag_id)) << DOM_TAG_ID_SHIFT)
}

#[inline]
pub(crate) fn dom_brand_tag_id(brand: i32) -> u8 {
    ((brand >> DOM_TAG_ID_SHIFT) & 0xFF) as u8
}

/// Derive DOM `Node.nodeType` directly from `InternalField(1)` brand flags
/// without touching `DomHost` or `DomTree`. Returns `0` for untyped nodes.
#[inline]
pub(crate) fn dom_brand_to_node_type(brand: i32) -> i32 {
    if (brand & DOM_BRAND_ELEMENT) != 0 {
        1
    } else if (brand & DOM_BRAND_CDATA) != 0 {
        4
    } else if (brand & DOM_BRAND_TEXT) != 0 {
        3
    } else if (brand & DOM_BRAND_COMMENT) != 0 {
        8
    } else if (brand & DOM_BRAND_DOCUMENT) != 0 {
        9
    } else if (brand & DOM_BRAND_DOCTYPE) != 0 {
        10
    } else if (brand & (DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT)) != 0 {
        11
    } else if (brand & DOM_BRAND_PI) != 0 {
        7
    } else if (brand & DOM_BRAND_ATTR) != 0 {
        2
    } else {
        0
    }
}

pub(crate) fn dom_wrapper_external_refs() -> [RawCb; 4] {
    [
        cb_dom_alloc,
        cb_plain_alloc,
        cb_node_nid_get,
        cb_node_nid_set,
    ]
}

#[inline]
pub(super) fn istr<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

#[inline]
fn dom_alloc_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::domAlloc");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn plain_alloc_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::plainAlloc");
    v8::Private::for_api(scope, Some(k))
}

// ============================================================================
// 48-bit aligned pointer packing & internal-field read/write helpers
// ============================================================================

const KIND_TO_BRAND: [i32; 16] = [
    DOM_BRAND_NODE,
    DOM_BRAND_NODE | DOM_BRAND_ELEMENT | DOM_BRAND_HTML,
    DOM_BRAND_NODE | DOM_BRAND_ELEMENT | DOM_BRAND_SVG,
    DOM_BRAND_NODE | DOM_BRAND_ELEMENT | DOM_BRAND_MATHML,
    DOM_BRAND_NODE | DOM_BRAND_ELEMENT,
    DOM_BRAND_NODE | DOM_BRAND_TEXT,
    DOM_BRAND_NODE | DOM_BRAND_TEXT | DOM_BRAND_CDATA,
    DOM_BRAND_NODE | DOM_BRAND_COMMENT,
    DOM_BRAND_NODE | DOM_BRAND_DOCUMENT,
    DOM_BRAND_NODE | DOM_BRAND_FRAGMENT,
    DOM_BRAND_NODE | DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT,
    DOM_BRAND_NODE | DOM_BRAND_DOCTYPE,
    DOM_BRAND_NODE | DOM_BRAND_PI,
    DOM_BRAND_NODE | DOM_BRAND_ATTR,
    DOM_BRAND_NODE,
    DOM_BRAND_NODE,
];

#[inline(always)]
fn dom_brand_to_kind(brand_flags: i32) -> usize {
    if (brand_flags & DOM_BRAND_ELEMENT) != 0 {
        if (brand_flags & DOM_BRAND_HTML) != 0 {
            1
        } else if (brand_flags & DOM_BRAND_SVG) != 0 {
            2
        } else if (brand_flags & DOM_BRAND_MATHML) != 0 {
            3
        } else {
            4
        }
    } else if (brand_flags & DOM_BRAND_CDATA) != 0 {
        6
    } else if (brand_flags & DOM_BRAND_TEXT) != 0 {
        5
    } else if (brand_flags & DOM_BRAND_COMMENT) != 0 {
        7
    } else if (brand_flags & DOM_BRAND_DOCUMENT) != 0 {
        8
    } else if (brand_flags & DOM_BRAND_SHADOW_ROOT) != 0 {
        10
    } else if (brand_flags & DOM_BRAND_FRAGMENT) != 0 {
        9
    } else if (brand_flags & DOM_BRAND_DOCTYPE) != 0 {
        11
    } else if (brand_flags & DOM_BRAND_PI) != 0 {
        12
    } else if (brand_flags & DOM_BRAND_ATTR) != 0 {
        13
    } else {
        0
    }
}

/// Pack `(nid_opt, brand_flags)` into a 48-bit 2-byte-aligned payload:
/// - bit `0`: `0` (aligned pointer tag)
/// - bits `1..=31`: `nid` (`u32`, bit 31 = 0)
/// - bits `32..=39`: `KNOWN_HTML_TAG_ID` (`u8`)
/// - bits `40..=43`: `kind` (`0..=13`, index into `KIND_TO_BRAND`)
/// - bit `44`: `has_nid` (`1` when `nid_opt` is `Some`)
/// - bits `45..=47`: `DOM_PACKED_MAGIC` (`0b101`), bits `48..=63` = `0`
#[inline(always)]
pub(crate) fn pack_dom_aligned(nid_opt: Option<i32>, brand_flags: i32) -> usize {
    let kind = dom_brand_to_kind(brand_flags);
    let tag_id = usize::from(dom_brand_tag_id(brand_flags));
    let (has_nid, nid_bits) = match nid_opt {
        Some(n) if n >= 0 => (DOM_PACKED_HAS_NID_BIT, ((n as u32) as usize) << 1),
        _ => (0, 0),
    };
    (DOM_PACKED_MAGIC << 45) | has_nid | (kind << 40) | (tag_id << 32) | nid_bits
}

#[inline(always)]
pub(crate) fn unpack_dom_aligned(packed: usize) -> Option<(Option<i32>, i32)> {
    if (packed >> 45) != DOM_PACKED_MAGIC {
        return None;
    }
    let kind = (packed >> 40) & 0x0F;
    let tag_id = ((packed >> 32) & 0xFF) as i32;
    let brand = KIND_TO_BRAND[kind] | (tag_id << DOM_TAG_ID_SHIFT);
    let nid = if (packed & DOM_PACKED_HAS_NID_BIT) != 0 {
        Some(((packed as u32) >> 1) as i32)
    } else {
        None
    };
    Some((nid, brand))
}

#[inline(always)]
pub(crate) fn stamp_dom_packed(obj: Local<'_, v8::Object>, nid_opt: Option<i32>, brand_flags: i32) {
    let packed = pack_dom_aligned(nid_opt, brand_flags);
    obj.set_aligned_pointer_in_internal_field(0, packed as *const std::ffi::c_void, DOM_PTR_TAG);
}

/// Zero-`PinScope` 2-FFI fast path reading `(nid, brand)` from a packed 3-field
/// native DOM wrapper. Returns `None` for non-packed objects, proxies (`count == 0`),
/// legacy 2-field wrappers, or `Attr` (`has_nid == 0`).
#[inline(always)]
pub(crate) fn dom_node_nid_and_brand_fast(obj: Local<'_, v8::Object>) -> Option<(i32, i32)> {
    if obj.internal_field_count() != DOM_PACKED_FIELD_COUNT {
        return None;
    }
    let packed = unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize;
    let (nid_opt, brand) = unpack_dom_aligned(packed)?;
    Some((nid_opt?, brand))
}

/// Zero-`PinScope` 2-FFI fast path reading `brand` from a packed 3-field DOM wrapper.
#[inline(always)]
pub(crate) fn dom_node_brand_fast(obj: Local<'_, v8::Object>) -> Option<i32> {
    if obj.internal_field_count() != DOM_PACKED_FIELD_COUNT {
        return None;
    }
    let packed = unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize;
    unpack_dom_aligned(packed).map(|(_, brand)| brand)
}

/// Stamp `nid` and `brand_flags` onto a native DOM wrapper object (either a
/// packed 3-field wrapper or a legacy 2-field constructor wrapper).
#[inline]
pub fn write_dom_fields(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    nid: i32,
    brand_flags: i32,
) {
    if obj.internal_field_count() == DOM_PACKED_FIELD_COUNT {
        stamp_dom_packed(obj, (nid >= 0).then_some(nid), brand_flags);
        return;
    }
    let nid_v = v8::Integer::new(scope, nid);
    let brand_v = v8::Integer::new(scope, DOM_BRAND_MAGIC | DOM_BRAND_NODE | brand_flags);
    obj.set_internal_field(0, nid_v.into());
    obj.set_internal_field(1, brand_v.into());
}

#[inline]
fn dom_node_brand_legacy2(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    let raw = obj.get_internal_field(scope, 1)?;
    let val: Local<v8::Value> = raw.try_into().ok()?;
    if !val.is_int32() {
        return None;
    }
    let b = val.int32_value(scope)?;
    ((b & DOM_BRAND_MAGIC_MASK) == DOM_BRAND_MAGIC).then_some(b & !DOM_BRAND_MAGIC_MASK)
}

#[inline]
fn dom_node_nid_and_brand_legacy2(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<(i32, i32)> {
    let brand = dom_node_brand_legacy2(scope, obj)?;
    let raw = obj.get_internal_field(scope, 0)?;
    let val: Local<v8::Value> = raw.try_into().ok()?;
    if !val.is_int32() {
        return None;
    }
    Some((val.int32_value(scope)?, brand))
}

/// True iff `obj` (already unwrapped from any platform Proxy) carries our
/// native DOM wrapper internal fields.
#[inline]
pub fn is_dom_wrapper_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed =
            unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize;
        return (packed >> 45) == DOM_PACKED_MAGIC;
    }
    count == 2 && dom_node_brand_legacy2(scope, obj).is_some()
}

/// Read brand flags from an unwrapped native DOM wrapper (2 FFI on hot path).
#[inline]
pub fn dom_node_brand_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed =
            unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize;
        return unpack_dom_aligned(packed).map(|(_, brand)| brand);
    }
    if count == 2 {
        return dom_node_brand_legacy2(scope, obj);
    }
    None
}

/// Read `(nid, brand)` from an unwrapped native DOM wrapper (2 FFI on hot path).
#[inline]
pub(crate) fn dom_node_nid_and_brand_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<(i32, i32)> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed =
            unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize;
        let (nid_opt, brand) = unpack_dom_aligned(packed)?;
        return Some((nid_opt?, brand));
    }
    if count == 2 {
        return dom_node_nid_and_brand_legacy2(scope, obj);
    }
    None
}

/// Read brand flags from any native DOM wrapper (handling platform proxies like
/// `<form>` / `<select>`). Skips `is_proxy()` on non-zero internal-field objects
/// because V8 `Proxy` always reports `internal_field_count() == 0`.
#[inline]
pub(crate) fn dom_node_brand(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed =
            unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize;
        return unpack_dom_aligned(packed).map(|(_, brand)| brand);
    }
    if count == 2 {
        return dom_node_brand_legacy2(scope, obj);
    }
    if count == 0 && obj.is_proxy() {
        return unwrap_platform_proxy(scope, obj).and_then(|t| dom_node_brand_unwrapped(scope, t));
    }
    None
}

/// Read `(nid, brand)` from any native DOM wrapper (handling platform proxies).
#[inline]
pub(crate) fn dom_node_nid_and_brand(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<(i32, i32)> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed =
            unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize;
        let (nid_opt, brand) = unpack_dom_aligned(packed)?;
        return Some((nid_opt?, brand));
    }
    if count == 2 {
        return dom_node_nid_and_brand_legacy2(scope, obj);
    }
    if count == 0 && obj.is_proxy() {
        return unwrap_platform_proxy(scope, obj)
            .and_then(|t| dom_node_nid_and_brand_unwrapped(scope, t));
    }
    None
}

/// Read `nid` from an unwrapped native DOM wrapper.
#[inline]
pub fn dom_node_nid_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    dom_node_nid_and_brand_unwrapped(scope, obj).map(|(nid, _)| nid)
}

/// Fast path to read a DOM node's `nid` (`i32`):
/// 1. Direct packed 3-field native wrapper -> 2 FFI, zero JS property lookup.
/// 2. Legacy 2-field wrapper or platform proxy (`<form>` / `<select>`).
/// 3. Legacy/mock plain JS objects -> fall back to `obj._nid`.
#[inline]
pub fn dom_node_nid(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> Option<i32> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed =
            unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize;
        if let Some((nid_opt, _)) = unpack_dom_aligned(packed) {
            return nid_opt;
        }
    } else if count == 2 {
        if let Some((nid, _)) = dom_node_nid_and_brand_legacy2(scope, obj) {
            return Some(nid);
        }
        if dom_node_brand_legacy2(scope, obj).is_some() {
            return None;
        }
    } else if count == 0 && obj.is_proxy() {
        if let Some(target) = unwrap_platform_proxy(scope, obj) {
            if let Some((nid, _)) = dom_node_nid_and_brand_unwrapped(scope, target) {
                return Some(nid);
            }
            if is_dom_wrapper_unwrapped(scope, target) {
                return None;
            }
        }
    }
    let k = istr(scope, b"_nid");
    let v = obj.get(scope, k.into())?;
    v.is_number().then(|| v.int32_value(scope)).flatten()
}

/// Fast path returning `Local<v8::Value>` for callers that pass `nid` to V8
/// helpers (`undefined` when absent).
#[inline]
pub fn dom_node_nid_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed =
            unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize;
        if let Some((nid_opt, _)) = unpack_dom_aligned(packed) {
            return match nid_opt {
                Some(nid) => v8::Integer::new(scope, nid).into(),
                None => v8::undefined(scope).into(),
            };
        }
    } else if count == 2 {
        if dom_node_brand_legacy2(scope, obj).is_some() {
            if let Some(raw) = obj.get_internal_field(scope, 0) {
                if let Ok(val) = Local::<v8::Value>::try_from(raw) {
                    if val.is_int32() {
                        return val;
                    }
                }
            }
            return v8::undefined(scope).into();
        }
    } else if count == 0 && obj.is_proxy() {
        if let Some(target) = unwrap_platform_proxy(scope, obj) {
            if let Some((nid, _)) = dom_node_nid_and_brand_unwrapped(scope, target) {
                return v8::Integer::new(scope, nid).into();
            }
            if is_dom_wrapper_unwrapped(scope, target) {
                return v8::undefined(scope).into();
            }
        }
    }
    let k = istr(scope, b"_nid");
    obj.get(scope, k.into())
        .unwrap_or_else(|| v8::undefined(scope).into())
}

// ============================================================================
// Private native allocators & Node.prototype._nid compatibility accessor
// ============================================================================

/// Internal allocator callback backing every native DOM wrapper prototype.
/// Never exposed on `globalThis`; allocates a 3-field packed wrapper and stamps
/// the 48-bit aligned pointer `(nid, brand)` into `InternalField(0)`.
pub(crate) unsafe extern "C" fn cb_dom_alloc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let a0 = args.get(0);
    let a1 = args.get(1);
    if this.internal_field_count() == DOM_PACKED_FIELD_COUNT {
        let nid_opt = a0.is_int32().then(|| a0.int32_value(scope)).flatten();
        let brand = a1.int32_value(scope).unwrap_or(0);
        stamp_dom_packed(this, nid_opt, brand);
        return;
    }
    this.set_internal_field(0, a0.into());
    this.set_internal_field(1, a1.into());
}

/// Internal allocator callback for non-DOM illegal constructors (`NodeList`,
/// `ImageBitmap`, `Selection`) that need 0 internal fields and an O(1) cached
/// `initial_map` without passing a mint token to their public constructor.
pub(crate) unsafe extern "C" fn cb_plain_alloc(_info: *const FunctionCallbackInfo) {}

/// `Node.prototype._nid` getter (non-enumerable, hidden from `Object.getOwnPropertyNames`
/// via WebIDL prototype filtering). Exposes `nid` to CDP / internal JS callers
/// with ZERO own `_nid` property on DOM instances.
unsafe extern "C" fn cb_node_nid_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if let Some((nid, _)) = dom_node_nid_and_brand(scope, this) {
        rv.set_int32(nid);
        return;
    }
    rv.set_undefined();
}

/// `Node.prototype._nid` setter: updates `nid` on native DOM wrappers, or
/// defines a non-enumerable own `_nid` on plain fallback objects.
unsafe extern "C" fn cb_node_nid_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let val = args.get(0);
    let target = if this.internal_field_count() > 0 || !this.is_proxy() {
        Some(this)
    } else {
        unwrap_platform_proxy(scope, this)
    };
    if let Some(obj) = target {
        let count = obj.internal_field_count();
        if count == DOM_PACKED_FIELD_COUNT {
            let packed =
                unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) } as usize;
            if (packed >> 45) == DOM_PACKED_MAGIC {
                if val.is_number() {
                    if let Some(nid) = val.int32_value(scope).filter(|&n| n >= 0) {
                        let new_packed = (packed & !0xFFFF_FFFF)
                            | DOM_PACKED_HAS_NID_BIT
                            | (((nid as u32) as usize) << 1);
                        obj.set_aligned_pointer_in_internal_field(
                            0,
                            new_packed as *const std::ffi::c_void,
                            DOM_PTR_TAG,
                        );
                    }
                }
                return;
            }
        } else if count == 2 && dom_node_brand_legacy2(scope, obj).is_some() {
            if val.is_number() {
                if let Some(nid) = val.int32_value(scope) {
                    obj.set_internal_field(0, v8::Integer::new(scope, nid).into());
                }
            }
            return;
        }
    }
    let k: Local<Name> = istr(scope, b"_nid").into();
    v8::tc_scope!(let tc, scope);
    let _ = this.define_own_property(tc, k, val, PropertyAttribute::DONT_ENUM);
}

/// Install the non-enumerable `_nid` getter/setter on `Node.prototype`.
pub fn install_node_nid_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    node_proto: Local<'_, v8::Object>,
) {
    let g = v8::Function::builder_raw(cb_node_nid_get)
        .length(0)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    let s = v8::Function::builder_raw(cb_node_nid_set)
        .length(1)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    let (Some(g), Some(s)) = (g, s) else {
        return;
    };
    let gn = istr(scope, b"get _nid");
    let sn = istr(scope, b"set _nid");
    g.set_name(gn);
    s.set_name(sn);
    let mut desc = PropertyDescriptor::new_from_get_set(g.into(), s.into());
    desc.set_enumerable(false);
    desc.set_configurable(true);
    let k: Local<Name> = istr(scope, b"_nid").into();
    let _ = node_proto.define_property(scope, k, &desc);
}

/// Build a C++ `ObjectTemplate` (+ paired constructor `Function` keeping its
/// `prototype` alive) whose `.new_instance(scope)` allocates a 3-field packed
/// DOM wrapper inheriting `proto` directly in C++ with ZERO `cb_dom_alloc` call.
pub(crate) fn build_dom_obj_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::ObjectTemplate>, Local<'s, v8::Function>)> {
    let tmpl = v8::FunctionTemplate::builder_raw(cb_dom_alloc).build(scope);
    let inst = tmpl.instance_template(scope);
    inst.set_internal_field_count(DOM_PACKED_FIELD_COUNT);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    Some((inst, alloc_fn))
}

/// Allocate a packed 3-field native DOM wrapper directly from a cached C++
/// `ObjectTemplate` with ZERO JS construct call and stamp `(nid, brand_flags)`.
#[inline]
pub(crate) fn alloc_dom_node_from_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tmpl: Local<'_, v8::ObjectTemplate>,
    nid: i32,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let obj = tmpl.new_instance(scope)?;
    stamp_dom_packed(obj, (nid >= 0).then_some(nid), brand_flags);
    Some(obj)
}

/// Build and attach a private 2-internal-field DOM allocator `Function` onto
/// `proto` (stored under `v8::Private::for_api("diting::domAlloc")`).
/// Hot runtime wrappers allocate via [`build_dom_obj_template`] (3-field packed
/// aligned-pointer layout); this 2-field allocator preserves the snapshot API
/// contract for [`alloc_dom_node`].
pub fn attach_dom_allocator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let tmpl = v8::FunctionTemplate::builder_raw(cb_dom_alloc).build(scope);
    tmpl.instance_template(scope).set_internal_field_count(2);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    let key = dom_alloc_priv_key(scope);
    let _ = proto.set_private(scope, key, alloc_fn.into());
    Some(alloc_fn)
}

/// Retrieve (or lazily build) the private 2-internal-field allocator attached
/// to `proto`.
#[inline]
pub(crate) fn get_or_attach_dom_allocator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let key = dom_alloc_priv_key(scope);
    if let Some(existing) = proto
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        return Some(existing);
    }
    attach_dom_allocator(scope, proto)
}

/// Mint a native DOM node wrapper whose `[[Prototype]]` is `proto`, with
/// `InternalField(0) = nid` and `InternalField(1) = magic | DOM_BRAND_NODE | brand_flags`.
/// Executes ZERO JS constructors and defines ZERO own properties!
#[inline]
pub fn alloc_dom_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    nid: i32,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let alloc_fn = get_or_attach_dom_allocator(scope, proto)?;
    let nid_v: Local<v8::Value> = v8::Integer::new(scope, nid).into();
    let brand_v: Local<v8::Value> =
        v8::Integer::new(scope, DOM_BRAND_MAGIC | DOM_BRAND_NODE | brand_flags).into();
    alloc_fn.new_instance(scope, &[nid_v, brand_v])
}

/// Mint a native DOM wrapper (e.g. `Attr`) whose `[[Prototype]]` is `proto`,
/// with `InternalField(0) = undefined` (no `DomTree` nid) and
/// `InternalField(1) = magic | DOM_BRAND_NODE | brand_flags`.
#[inline]
pub fn alloc_dom_node_no_nid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let alloc_fn = get_or_attach_dom_allocator(scope, proto)?;
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let brand_v: Local<v8::Value> =
        v8::Integer::new(scope, DOM_BRAND_MAGIC | DOM_BRAND_NODE | brand_flags).into();
    alloc_fn.new_instance(scope, &[undef, brand_v])
}

/// Mint a native DOM node wrapper given a DOM interface constructor `ctor`
/// (resolving its `.prototype` once to its private native allocator — NEVER
/// invoking `ctor`!).
#[inline]
pub(crate) fn alloc_dom_node_from_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctor: Local<'_, v8::Object>,
    nid: i32,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let pk = istr(scope, b"prototype");
    let proto = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    alloc_dom_node(scope, proto, nid, brand_flags)
}

/// Build and attach a private 0-internal-field allocator `Function` onto
/// `proto` (used by non-DOM illegal constructors like `NodeList`, `Selection`,
/// and `ImageBitmap`).
pub(crate) fn attach_plain_allocator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let tmpl = v8::FunctionTemplate::builder_raw(cb_plain_alloc).build(scope);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    let key = plain_alloc_priv_key(scope);
    let _ = proto.set_private(scope, key, alloc_fn.into());
    Some(alloc_fn)
}

/// Save an interface prototype under a private API key on `global` (immune to
/// user-land global deletion/monkey-patching).
pub(crate) fn store_priv_proto(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    priv_name: &'static [u8],
    proto: Local<'_, v8::Object>,
) {
    let k =
        v8::String::new_from_one_byte(scope, priv_name, v8::NewStringType::Internalized).unwrap();
    let pk = v8::Private::for_api(scope, Some(k));
    let _ = global.set_private(scope, pk, proto.into());
}

/// Read an interface prototype saved via [`store_priv_proto`].
pub(crate) fn get_priv_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    priv_name: &'static [u8],
) -> Option<Local<'s, v8::Object>> {
    let k =
        v8::String::new_from_one_byte(scope, priv_name, v8::NewStringType::Internalized).unwrap();
    let pk = v8::Private::for_api(scope, Some(k));
    global
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

/// Allocate an authentic instance inheriting from `proto` without invoking any
/// public constructor.
#[inline]
pub(crate) fn alloc_plain_instance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let key = plain_alloc_priv_key(scope);
    let alloc_fn = proto
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| attach_plain_allocator(scope, proto))?;
    alloc_fn.new_instance(scope, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom_host::{DomAttrWrite, DomHost, DomIoStyleProps, DomScanPayload, DomWrapMeta};
    use diting_runtime::vm::{SharedIsolate, Vm};
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::rc::Rc;

    struct MiniDomHost {
        parents: HashMap<i32, i32>,
        first_children: HashMap<i32, i32>,
        next_siblings: HashMap<i32, i32>,
        connected: HashSet<i32>,
        freed_roots: Rc<RefCell<Vec<i32>>>,
    }

    impl DomHost for MiniDomHost {
        fn node_type(&self, _: i32) -> i32 {
            1
        }
        fn parent_node(&self, nid: i32) -> i32 {
            self.parents.get(&nid).copied().unwrap_or(-1)
        }
        fn first_child(&self, nid: i32) -> i32 {
            self.first_children.get(&nid).copied().unwrap_or(-1)
        }
        fn last_child(&self, _: i32) -> i32 {
            -1
        }
        fn next_sibling(&self, nid: i32) -> i32 {
            self.next_siblings.get(&nid).copied().unwrap_or(-1)
        }
        fn prev_sibling(&self, _: i32) -> i32 {
            -1
        }
        fn is_connected(&self, nid: i32) -> bool {
            self.connected.contains(&nid)
        }
        fn child_count(&self, _: i32) -> i32 {
            0
        }
        fn child_nids(&self, _: i32) -> Vec<i32> {
            Vec::new()
        }
        fn scroll_x(&self, _: i32, _: bool) -> f64 {
            0.0
        }
        fn scroll_y(&self, _: i32, _: bool) -> f64 {
            0.0
        }
        fn mutation_epoch(&self) -> u64 {
            0
        }
        fn bump_mutation_epoch(&self) {}
        fn dom_mutation_epoch(&self) -> u64 {
            0
        }
        fn has_mutation_observers(&self) -> bool {
            false
        }
        fn probe_pre_insert(&self, _: i32, _: i32) -> Option<(bool, u8)> {
            None
        }
        fn raw_tag_name(&self, _: i32) -> String {
            "div".into()
        }
        fn node_name(&self, _: i32) -> String {
            "DIV".into()
        }
        fn namespace_uri(&self, _: i32) -> Option<String> {
            None
        }
        fn tag_name_for_doc(&self, _: i32, _: bool) -> String {
            "DIV".into()
        }
        fn wrap_meta(&self, _: i32) -> DomWrapMeta {
            DomWrapMeta::default()
        }
        fn get_attribute(&self, _: i32, _: &str) -> Option<String> {
            None
        }
        fn attributes_info(&self, _: i32) -> Vec<crate::dom_host::DomAttrRow> {
            Vec::new()
        }
        fn attribute_count(&self, _: i32) -> usize {
            0
        }
        fn attribute_at(&self, _: i32, _: usize) -> Option<crate::dom_host::DomAttrRow> {
            None
        }
        fn attribute_by_qname(&self, _: i32, _: &str) -> Option<crate::dom_host::DomAttrRow> {
            None
        }
        fn text_content(&self, _: i32) -> String {
            String::new()
        }
        fn get_element_by_id(&self, _: &str) -> i32 {
            -1
        }
        fn document_url(&self) -> String {
            String::new()
        }
        fn document_is_quirks(&self) -> bool {
            false
        }
        fn create_element(&self, _: &str, _: &str) -> i32 {
            -1
        }
        fn create_text_node(&self, _: &str) -> i32 {
            -1
        }
        fn create_comment_node(&self, _: &str) -> i32 {
            -1
        }
        fn create_document_fragment(&self) -> i32 {
            -1
        }
        fn set_attribute(&self, _: i32, _: &str, _: &str, _: &str) -> DomAttrWrite {
            DomAttrWrite::default()
        }
        fn remove_attribute(&self, _: i32, _: &str, _: bool, _: &str) -> DomAttrWrite {
            DomAttrWrite::default()
        }
        fn set_text_content(&self, _: i32, _: &str) -> bool {
            false
        }
        fn set_element_text_fast(&self, _: i32, _: &str) -> bool {
            false
        }
        fn dom_raw(&self, _: &str, _: &str, _: &str) -> String {
            String::new()
        }
        fn free_subtree(&self, root: i32) -> bool {
            self.freed_roots.borrow_mut().push(root);
            true
        }
        fn scan_append(&self, _: i32, _: i32, _: bool) -> DomScanPayload {
            DomScanPayload::default()
        }
        fn scan_insert_before(&self, _: i32, _: i32, _: bool) -> DomScanPayload {
            DomScanPayload::default()
        }
        fn scan_remove(&self, _: i32, _: i32, _: bool) -> Option<DomScanPayload> {
            None
        }
        fn scan_subtree(&self, _: i32) -> DomScanPayload {
            DomScanPayload::default()
        }
        fn append_fragment_bulk(
            &self,
            _: i32,
            _: i32,
        ) -> Option<crate::dom_host::DomBulkInsertResult> {
            None
        }
        fn matches_selector(&self, _: i32, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn query_selector(&self, _: i32, _: &str) -> Result<i32, String> {
            Ok(-1)
        }
        fn query_selector_all(&self, _: i32, _: &str) -> Result<Vec<i32>, String> {
            Ok(Vec::new())
        }
        fn closest_selector(&self, _: i32, _: &str) -> Result<i32, String> {
            Ok(-1)
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_json(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn layout_rect(&self, _: i32) -> Option<[f64; 4]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            None
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            None
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn observer_geom_stamp(&self) -> String {
            String::new()
        }
        fn stylesheet_epoch(&self) -> u64 {
            0
        }
        fn has_inline_style(&self) -> bool {
            false
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn shadow_root_of(&self, _: i32) -> i32 {
            -1
        }
        fn shadow_root_meta(&self, _: i32) -> Option<crate::dom_host::DomShadowRootMeta> {
            None
        }
        fn shadow_host_of(&self, _: i32) -> i32 {
            -1
        }
        fn tree_scope_root(&self, _: i32) -> i32 {
            -1
        }
        fn shadow_including_root(&self, _: i32) -> i32 {
            -1
        }
        fn shadow_including_elements(&self, _: i32, _: &str) -> Vec<i32> {
            Vec::new()
        }
        fn node_root(&self, nid: i32) -> i32 {
            nid
        }
        fn compare_order(&self, _: i32, _: i32) -> i32 {
            0
        }
        fn next_in_subtree(&self, _: i32, _: i32) -> i32 {
            -1
        }
        fn prev_in_subtree(&self, _: i32, _: i32) -> i32 {
            -1
        }
        fn next_after_subtree(&self, _: i32, _: i32) -> i32 {
            -1
        }
        fn element_children(&self, _: i32) -> Vec<i32> {
            Vec::new()
        }
        fn element_nav(&self, _: i32, kind: i32) -> i32 {
            if matches!(kind, 0 | 3) {
                0
            } else {
                -1
            }
        }
        fn attribute_names(&self, _: i32) -> Vec<String> {
            Vec::new()
        }
        fn clone_node(&self, _: i32, _: bool) -> i32 {
            -1
        }
        fn template_contents(&self, _: i32) -> i32 {
            -1
        }
        fn doctype_info(&self, _: i32) -> Option<(String, String, String)> {
            None
        }
        fn inner_html(&self, _: i32) -> String {
            String::new()
        }
        fn outer_html(&self, _: i32) -> String {
            String::new()
        }
        fn get_html(&self, _: i32, _: bool, _: &[i32]) -> String {
            String::new()
        }
        fn set_inner_html(&self, _: i32, _: &str, _: bool) -> crate::dom_host::DomHtmlWrite {
            crate::dom_host::DomHtmlWrite::default()
        }
        fn create_document(&self) -> i32 {
            -1
        }
        fn document_node_id(&self) -> i32 {
            0
        }
        fn document_element(&self) -> i32 {
            -1
        }
        fn document_referrer(&self) -> String {
            String::new()
        }
        fn document_base_url(&self) -> String {
            String::new()
        }
        fn document_encoding(&self) -> String {
            "UTF-8".into()
        }
        fn document_content_type(&self) -> String {
            String::new()
        }
        fn set_document_title(&self, _: &str) {}
        fn document_write(&self, _: &str) -> Vec<(i32, i32)> {
            Vec::new()
        }
        fn document_write_reset(&self) {}
        fn current_script_nid(&self) -> i32 {
            0
        }
        fn mark_script_started(&self, _: i32) -> bool {
            false
        }
        fn named_lookup(&self, _: &str) -> Vec<i32> {
            Vec::new()
        }
        fn named_lookup_ex(&self, _: &str, _: bool) -> Vec<(i32, bool)> {
            Vec::new()
        }
        fn named_prime(&self) -> (Vec<String>, Vec<String>) {
            (Vec::new(), Vec::new())
        }
        fn named_resolve_batch(&self, _: &[String]) -> Vec<crate::dom_host::DomNamedBatchItem> {
            Vec::new()
        }
        fn set_live_value(&self, _: i32, _: &str) {}
        fn set_popover_open(&self, _: i32, _: bool) {}
        fn focus_state(&self) -> (i32, bool, bool) {
            (-1, false, true)
        }
        fn set_focus_visible(&self, _: i32, _: bool, _: bool, _: i32) {}
        fn ce_registry_alloc(&self) -> u32 {
            1
        }
        fn ce_define_observed(&self, _: u32, _: &str, _: &[String]) {}
        fn ce_query(&self, _: i32) -> (bool, bool, u32) {
            (false, false, 0)
        }
        fn ce_mark(&self, _: i32, _: bool, _: bool, _: Option<u32>) {}
        fn ce_bind(&self, _: i32, _: u32) {}
        fn ce_bind_query(&self, _: i32) -> i64 {
            -1
        }
        fn ce_upgrade_attrs(&self, _: i32) -> Vec<(String, String, Option<String>)> {
            Vec::new()
        }
        fn dom_custom_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all(&self, _: i32) -> Vec<(String, String)> {
            Vec::new()
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_info(&self, _: &str) -> Option<(String, bool, String)> {
            None
        }
        fn registered_prop_names(&self) -> Vec<String> {
            Vec::new()
        }
        fn local_geom(&self, _: i32) -> Option<[f64; 10]> {
            None
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn assigned_nodes(&self, _: i32) -> Option<Vec<i32>> {
            None
        }
        fn push_script_ctx(&self, _: &str, _: &str) {}
        fn pop_script_ctx(&self) {}
        fn register_script_ctx(&self, _: &str, _: &str, _: &str) {}
        fn mo_new(&self) -> i32 {
            1
        }
        fn mo_observe(&self, _: u32, _: u32, _: crate::dom_host::DomMoObserve) -> i32 {
            0
        }
        fn mo_disconnect(&self, _: u32) -> i32 {
            0
        }
        fn mo_notify(
            &self,
            _: &str,
            _: u32,
            _: &[i32],
            _: &[i32],
            _: Option<&str>,
            _: Option<&str>,
            _: i32,
            _: i32,
        ) -> bool {
            false
        }
        fn mo_flush_drain(&self) -> Vec<crate::dom_host::DomMoBatch> {
            Vec::new()
        }
        fn mo_take_records(&self, _: u32) -> Vec<crate::dom_host::DomMoRecord> {
            Vec::new()
        }
    }

    #[test]
    fn dom_wrapper_table_generational_safety_and_overflow() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let mut tbl = DomWrapperTable::new();
            let nid_gen1 = (1 << 24) | 7;
            let nid_gen2 = (2 << 24) | 7;
            let o1 = v8::Object::new(scope);
            let o2 = v8::Object::new(scope);
            tbl.insert_strong(scope, nid_gen1, o1);

            assert!(tbl
                .get(scope, nid_gen1)
                .is_some_and(|v| v.strict_equals(o1.into())));
            assert!(
                tbl.get(scope, nid_gen2).is_none(),
                "different 7-bit generation on same 24-bit slot must never alias"
            );
            assert!(tbl.is_live(nid_gen1));
            assert!(!tbl.is_live(nid_gen2));

            tbl.insert_strong(scope, nid_gen2, o2);
            assert!(tbl
                .get(scope, nid_gen2)
                .is_some_and(|v| v.strict_equals(o2.into())));
            assert!(tbl.get(scope, nid_gen1).is_none());

            // Overflow HashMap path: negative nid and slot >= DENSE_SLOT_CAP.
            let neg_nid = -5;
            let big_nid = (DENSE_SLOT_CAP as i32) + 42;
            let o_neg = v8::Object::new(scope);
            let o_big = v8::Object::new(scope);
            tbl.insert_strong(scope, neg_nid, o_neg);
            tbl.insert_strong(scope, big_nid, o_big);
            assert!(tbl
                .get(scope, neg_nid)
                .is_some_and(|v| v.strict_equals(o_neg.into())));
            assert!(tbl
                .get(scope, big_nid)
                .is_some_and(|v| v.strict_equals(o_big.into())));

            tbl.demote_nids(scope, &[neg_nid, big_nid]);
            assert!(tbl.is_weak(neg_nid));
            assert!(tbl.is_weak(big_nid));
            tbl.promote_nids(scope, &[neg_nid, big_nid], None);
            assert!(!tbl.is_weak(neg_nid));
            assert!(!tbl.is_weak(big_nid));
            assert!(tbl
                .get(scope, big_nid)
                .is_some_and(|v| v.strict_equals(o_big.into())));
            tbl.clear();
        });
    }

    #[test]
    fn dom_wrapper_table_promote_demote_and_weak_finalizer_gc() {
        let mut vm = Vm::new();
        let freed = Rc::new(RefCell::new(Vec::<i32>::new()));
        let mut parents = HashMap::new();
        let mut first_children = HashMap::new();
        parents.insert(11, 10);
        first_children.insert(10, 11);
        let host = Rc::new(MiniDomHost {
            parents,
            first_children,
            next_siblings: HashMap::new(),
            connected: HashSet::new(),
            freed_roots: freed.clone(),
        });
        crate::set_dom_host(&mut vm, host);

        // Insert strong wrappers for parent (10) and child (11), demote both,
        // then promote parent (10) back to Strong so child GC cannot free root 10.
        vm.with_scope(|scope| {
            let p = v8::Object::new(scope);
            let c = v8::Object::new(scope);
            wrapper_insert_strong(scope, 10, p);
            wrapper_insert_strong(scope, 11, c);
            wrapper_demote_nids(scope, &[10, 11]);
            wrapper_promote_nids(scope, &[10], None);
        });

        vm.shrink_heap();
        assert!(
            freed.borrow().is_empty(),
            "root 10 is still strongly rooted so collecting child 11 must not free subtree"
        );

        // Now demote root 10 too; dropping all JS references and forcing GC
        // must fire v8::Weak's finalizer and invoke DomHost::free_subtree(10).
        vm.with_scope(|scope| {
            wrapper_demote_nids(scope, &[10]);
        });
        for _ in 0..3 {
            vm.shrink_heap();
            if !freed.borrow().is_empty() {
                break;
            }
        }
        assert_eq!(*freed.borrow(), vec![10]);
    }

    #[test]
    fn shared_isolate_teardown_cancels_weak_finalizers_without_uaf() {
        let shared = SharedIsolate::new();
        let mut vm_a = Vm::new_in_shared_isolate(shared.clone());
        let mut vm_b = Vm::new_in_shared_isolate(shared.clone());

        let freed_a = Rc::new(RefCell::new(Vec::<i32>::new()));
        let host_a = Rc::new(MiniDomHost {
            parents: HashMap::new(),
            first_children: HashMap::new(),
            next_siblings: HashMap::new(),
            connected: HashSet::new(),
            freed_roots: freed_a.clone(),
        });
        crate::set_dom_host(&mut vm_a, host_a);

        vm_a.with_scope(|scope| {
            for nid in 1..=32 {
                let o = v8::Object::new(scope);
                wrapper_insert_strong(scope, nid, o);
                wrapper_demote_nids(scope, &[nid]);
            }
        });

        // Drop context A BEFORE GC runs on the shared isolate; RealmSlots drop
        // must clear DomWrapperTable and cancel all pending v8::Weak finalizers.
        drop(vm_a);

        vm_b.shrink_heap();
        assert_eq!(
            vm_b.eval_string("1 + 2").unwrap(),
            "3",
            "sibling context on SharedIsolate stays healthy after teardown + GC"
        );
        assert!(
            freed_a.borrow().is_empty(),
            "cancelled weak finalizers from dropped context must not run"
        );
    }

    #[test]
    fn packed_48bit_aligned_pointer_and_template_gc_safety() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let proto = v8::Object::new(scope);
            let (tmpl, alloc_fn) = build_dom_obj_template(scope, proto).unwrap();
            let g_tmpl = v8::Global::new(scope, tmpl);
            let _g_fn = v8::Global::new(scope, alloc_fn);
            let g_proto = v8::Global::new(scope, proto);

            let kinds = [
                (0, Some(1)),
                (
                    dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, 1),
                    Some((7 << 24) | 42),
                ),
                (DOM_BRAND_ELEMENT | DOM_BRAND_SVG, Some(100)),
                (DOM_BRAND_ELEMENT | DOM_BRAND_MATHML, Some(101)),
                (DOM_BRAND_ELEMENT, Some(102)),
                (DOM_BRAND_TEXT, Some(103)),
                (DOM_BRAND_TEXT | DOM_BRAND_CDATA, Some(104)),
                (DOM_BRAND_COMMENT, Some(105)),
                (DOM_BRAND_DOCUMENT, Some(0)),
                (DOM_BRAND_FRAGMENT, Some(106)),
                (DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT, Some(107)),
                (DOM_BRAND_DOCTYPE, Some(108)),
                (DOM_BRAND_PI, Some(109)),
                (DOM_BRAND_ATTR, None),
            ];
            for (brand, nid_opt) in kinds {
                let packed = pack_dom_aligned(nid_opt, brand);
                assert_eq!(packed & 1, 0, "aligned pointer must have LSB=0");
                assert_eq!(packed >> 48, 0, "payload must fit in 48 bits");
                let (got_nid, got_brand) = unpack_dom_aligned(packed).unwrap();
                assert_eq!(got_nid, nid_opt);
                assert_eq!(got_brand, DOM_BRAND_NODE | brand);
            }

            let l_tmpl = Local::new(scope, &g_tmpl);
            let el = alloc_dom_node_from_template(
                scope,
                l_tmpl,
                (5 << 24) | 99,
                dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, 1),
            )
            .unwrap();
            assert_eq!(el.internal_field_count(), DOM_PACKED_FIELD_COUNT);
            assert!(el
                .get_prototype(scope)
                .is_some_and(|p| p.strict_equals(Local::new(scope, &g_proto).into())));
            assert_eq!(
                dom_node_nid_and_brand_fast(el),
                Some((
                    (5 << 24) | 99,
                    DOM_BRAND_NODE | DOM_BRAND_ELEMENT | DOM_BRAND_HTML | (1 << DOM_TAG_ID_SHIFT)
                ))
            );
            assert!(is_dom_wrapper_unwrapped(scope, el));

            // Non-DOM objects and proxies must safely return None / false without UB.
            let plain = v8::Object::new(scope);
            assert!(!is_dom_wrapper_unwrapped(scope, plain));
            assert_eq!(dom_node_nid_and_brand(scope, plain), None);
            let proxy: Local<v8::Object> = v8::Proxy::new(scope, plain, v8::Object::new(scope))
                .unwrap()
                .into();
            assert_eq!(proxy.internal_field_count(), 0);
            assert_eq!(dom_node_nid_and_brand(scope, proxy), None);
        });
    }
}
