//! Packed single-load start-tag and HTML/SVG attribute fast-path parsers split
//! out of `fast_html_parse.rs` so both modules stay compact and well below the
//! 1,500-line ceiling.

use diting_dom::diting_html5ever::{LocalName, QualName, local_name, ns};
use diting_dom::tree::Attribute;

use super::super::fast_html_tables::{
    ATTR_FLAG_ID, ATTR_FLAG_IS, ATTR_FLAG_NAMED, ATTR_FLAG_STYLE, ATTR_FLAG_TYPE, ATTR_NAME_TABLE,
    SmallAttrs, TAG_FLAG_A, TAG_FLAG_BTN, TAG_FLAG_CLOSES_P, TAG_FLAG_INPUT, TAG_FLAG_LI,
    TAG_FLAG_P, copy_str_fast, decode_html_text_known_special, lookup_attr_name,
    lookup_svg_attr_name,
};
use super::{FastParseStats, ascii_bounded_str, is_ascii_ws, parse_quoted_attr_val};
use crate::dom_wrapper::{HTML_HAS_RADIO_INPUT, HTML_HAS_STYLE_ATTR};

pub(super) const fn pack_le(b: &[u8]) -> u64 {
    let mut out = 0u64;
    let mut k = 0usize;
    while k < b.len() {
        out |= (b[k] as u64) << (k * 8);
        k += 1;
    }
    out
}

pub(super) const fn pack_cw(tag: &[u8]) -> u64 {
    pack_le(tag) | ((b'>' as u64) << (tag.len() * 8))
}

#[inline(always)]
pub(super) fn read_u64_le_at(bytes: &[u8], off: usize) -> u64 {
    debug_assert!(off + 8 <= bytes.len());
    // SAFETY: Caller verified `off + 8 <= bytes.len()`.
    unsafe {
        (bytes.as_ptr().add(off) as *const u64)
            .read_unaligned()
            .to_le()
    }
}

/// Packed single-load classifier for the hottest lowercase HTML start tags,
/// returning `(LocalName, tag_flags, is_void, tlen, delim, close_word)`.
#[inline(always)]
pub(super) fn match_hot_start_tag(
    b1: u8,
    w: u64,
) -> Option<(LocalName, u16, bool, usize, u8, u64)> {
    const M2: u64 = 0x0000_0000_0000_FFFF;
    const M3: u64 = 0x0000_0000_00FF_FFFF;
    const M4: u64 = 0x0000_0000_FFFF_FFFF;
    const M5: u64 = 0x0000_00FF_FFFF_FFFF;
    const M6: u64 = 0x0000_FFFF_FFFF_FFFF;
    const M7: u64 = 0x00FF_FFFF_FFFF_FFFF;
    match b1 {
        b'l' => {
            if (w & M3) == pack_le(b"li ") {
                Some((
                    local_name!("li"),
                    TAG_FLAG_LI | TAG_FLAG_CLOSES_P,
                    false,
                    2,
                    b' ',
                    pack_cw(b"li"),
                ))
            } else if (w & M3) == pack_le(b"li>") {
                Some((
                    local_name!("li"),
                    TAG_FLAG_LI | TAG_FLAG_CLOSES_P,
                    false,
                    2,
                    b'>',
                    pack_cw(b"li"),
                ))
            } else if (w & M6) == pack_le(b"label>") {
                Some((local_name!("label"), 0, false, 5, b'>', pack_cw(b"label")))
            } else if (w & M6) == pack_le(b"label ") {
                Some((local_name!("label"), 0, false, 5, b' ', pack_cw(b"label")))
            } else {
                None
            }
        }
        b'd' => {
            if (w & M4) == pack_le(b"div ") {
                Some((
                    local_name!("div"),
                    TAG_FLAG_CLOSES_P,
                    false,
                    3,
                    b' ',
                    pack_cw(b"div"),
                ))
            } else if (w & M4) == pack_le(b"div>") {
                Some((
                    local_name!("div"),
                    TAG_FLAG_CLOSES_P,
                    false,
                    3,
                    b'>',
                    pack_cw(b"div"),
                ))
            } else {
                None
            }
        }
        b'i' if (w & M6) == pack_le(b"input ") => {
            Some((local_name!("input"), TAG_FLAG_INPUT, true, 5, b' ', 0))
        }
        b'b' => {
            if (w & M7) == pack_le(b"button ") {
                Some((
                    local_name!("button"),
                    TAG_FLAG_BTN,
                    false,
                    6,
                    b' ',
                    pack_cw(b"button"),
                ))
            } else if (w & M7) == pack_le(b"button>") {
                Some((
                    local_name!("button"),
                    TAG_FLAG_BTN,
                    false,
                    6,
                    b'>',
                    pack_cw(b"button"),
                ))
            } else {
                None
            }
        }
        b's' => {
            if (w & M5) == pack_le(b"span ") {
                Some((local_name!("span"), 0, false, 4, b' ', pack_cw(b"span")))
            } else if (w & M5) == pack_le(b"span>") {
                Some((local_name!("span"), 0, false, 4, b'>', pack_cw(b"span")))
            } else if (w & M7) == pack_le(b"strong>") {
                Some((local_name!("strong"), 0, false, 6, b'>', pack_cw(b"strong")))
            } else {
                None
            }
        }
        b'a' => {
            if (w & M2) == pack_le(b"a ") {
                Some((local_name!("a"), TAG_FLAG_A, false, 1, b' ', pack_cw(b"a")))
            } else if (w & M2) == pack_le(b"a>") {
                Some((local_name!("a"), TAG_FLAG_A, false, 1, b'>', pack_cw(b"a")))
            } else {
                None
            }
        }
        b'p' => {
            if (w & M2) == pack_le(b"p>") {
                Some((
                    local_name!("p"),
                    TAG_FLAG_P | TAG_FLAG_CLOSES_P,
                    false,
                    1,
                    b'>',
                    pack_cw(b"p"),
                ))
            } else if (w & M2) == pack_le(b"p ") {
                Some((
                    local_name!("p"),
                    TAG_FLAG_P | TAG_FLAG_CLOSES_P,
                    false,
                    1,
                    b' ',
                    pack_cw(b"p"),
                ))
            } else {
                None
            }
        }
        b'u' => {
            if (w & M3) == pack_le(b"ul ") {
                Some((
                    local_name!("ul"),
                    TAG_FLAG_CLOSES_P,
                    false,
                    2,
                    b' ',
                    pack_cw(b"ul"),
                ))
            } else if (w & M3) == pack_le(b"ul>") {
                Some((
                    local_name!("ul"),
                    TAG_FLAG_CLOSES_P,
                    false,
                    2,
                    b'>',
                    pack_cw(b"ul"),
                ))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(super) enum AttrStep {
    Attr(Attribute, usize),
    End(usize, bool),
}

/// Parse a single HTML/SVG attribute or tag terminator (`>` / `/>`), using a
/// single 64-bit packed prefix load for the hottest lowercase HTML attributes
/// (`class="`, `type="`, `value="`, `data-id="`, `checked`, `href="`, `id="`,
/// `style="`) before falling back to `ATTR_NAME_TABLE`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn parse_one_attr<const NO_SPECIAL: bool>(
    html: &str,
    bytes: &[u8],
    mut i: usize,
    in_svg: bool,
    is_input_tag: bool,
    stats: &mut FastParseStats,
    name_buf: &mut [u8; 64],
    atom_data_id: &LocalName,
    atom_data_priority: &LocalName,
    atom_focusable: &LocalName,
) -> Option<AttrStep> {
    let len = bytes.len();
    if i < len && bytes[i] <= b' ' {
        while i < len && is_ascii_ws(bytes[i]) {
            i += 1;
        }
    }
    if i >= len {
        return None;
    }
    let b0 = bytes[i];
    if b0 == b'>' {
        return Some(AttrStep::End(i + 1, false));
    }
    if b0 == b'/' {
        if i + 1 < len && bytes[i + 1] == b'>' {
            return Some(AttrStep::End(i + 2, true));
        }
        return None;
    }
    if !in_svg && i + 8 <= len {
        const M4: u64 = 0x0000_0000_FFFF_FFFF;
        const M6: u64 = 0x0000_FFFF_FFFF_FFFF;
        const M7: u64 = 0x00FF_FFFF_FFFF_FFFF;
        let w = read_u64_le_at(bytes, i);
        match b0 {
            b'c' => {
                if (w & M7) == pack_le(b"class=\"") {
                    let (v, next_i) =
                        parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 7, b'"')?;
                    return Some(AttrStep::Attr(
                        Attribute {
                            name: QualName::new(None, ns!(), local_name!("class")),
                            value: v,
                        },
                        next_i,
                    ));
                }
                if w == pack_le(b"checked>")
                    || (w == pack_le(b"checked ")
                        && i + 8 < len
                        && (bytes[i + 8] == b'>' || bytes[i + 8].is_ascii_alphabetic()))
                {
                    return Some(AttrStep::Attr(
                        Attribute {
                            name: QualName::new(None, ns!(), local_name!("checked")),
                            value: String::new(),
                        },
                        i + 7,
                    ));
                }
            }
            b't' if (w & M6) == pack_le(b"type=\"") => {
                let (v, next_i) = parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 6, b'"')?;
                if is_input_tag && v.eq_ignore_ascii_case("radio") {
                    stats.html_flags |= HTML_HAS_RADIO_INPUT;
                }
                return Some(AttrStep::Attr(
                    Attribute {
                        name: QualName::new(None, ns!(), local_name!("type")),
                        value: v,
                    },
                    next_i,
                ));
            }
            b'v' if (w & M7) == pack_le(b"value=\"") => {
                let (v, next_i) = parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 7, b'"')?;
                return Some(AttrStep::Attr(
                    Attribute {
                        name: QualName::new(None, ns!(), local_name!("value")),
                        value: v,
                    },
                    next_i,
                ));
            }
            b'd' => {
                if w == pack_le(b"data-id=") && i + 8 < len && bytes[i + 8] == b'"' {
                    let (v, next_i) =
                        parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 9, b'"')?;
                    return Some(AttrStep::Attr(
                        Attribute {
                            name: QualName::new(None, ns!(), atom_data_id.clone()),
                            value: v,
                        },
                        next_i,
                    ));
                }
                if w == pack_le(b"data-pri")
                    && i + 15 <= len
                    && read_u64_le_at(bytes, i + 7) == pack_le(b"iority=\"")
                {
                    let (v, next_i) =
                        parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 15, b'"')?;
                    return Some(AttrStep::Attr(
                        Attribute {
                            name: QualName::new(None, ns!(), atom_data_priority.clone()),
                            value: v,
                        },
                        next_i,
                    ));
                }
            }
            b'n' if (w & M6) == pack_le(b"name=\"") => {
                let (v, next_i) = parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 6, b'"')?;
                stats.has_named_attr = true;
                return Some(AttrStep::Attr(
                    Attribute {
                        name: QualName::new(None, ns!(), local_name!("name")),
                        value: v,
                    },
                    next_i,
                ));
            }
            b'f' if (w & 0x0000_00FF_FFFF_FFFF) == pack_le(b"for=\"") => {
                let (v, next_i) = parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 5, b'"')?;
                return Some(AttrStep::Attr(
                    Attribute {
                        name: QualName::new(None, ns!(), local_name!("for")),
                        value: v,
                    },
                    next_i,
                ));
            }
            b'h' if (w & M6) == pack_le(b"href=\"") => {
                let (v, next_i) = parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 6, b'"')?;
                return Some(AttrStep::Attr(
                    Attribute {
                        name: QualName::new(None, ns!(), local_name!("href")),
                        value: v,
                    },
                    next_i,
                ));
            }
            b'i' if (w & M4) == pack_le(b"id=\"") => {
                let (v, next_i) = parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 4, b'"')?;
                stats.has_named_attr = true;
                if !v.is_empty() {
                    stats.has_id_attr = true;
                }
                return Some(AttrStep::Attr(
                    Attribute {
                        name: QualName::new(None, ns!(), local_name!("id")),
                        value: v,
                    },
                    next_i,
                ));
            }
            b's' if (w & M7) == pack_le(b"style=\"") => {
                let (v, next_i) = parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 7, b'"')?;
                stats.has_style_attr = true;
                stats.inline_style_count += 1;
                stats.html_flags |= HTML_HAS_STYLE_ATTR;
                return Some(AttrStep::Attr(
                    Attribute {
                        name: QualName::new(None, ns!(), local_name!("style")),
                        value: v,
                    },
                    next_i,
                ));
            }
            _ => {}
        }
    }
    parse_one_attr_slow::<NO_SPECIAL>(
        html,
        bytes,
        i,
        in_svg,
        is_input_tag,
        stats,
        name_buf,
        atom_data_id,
        atom_data_priority,
        atom_focusable,
    )
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn parse_one_attr_slow<const NO_SPECIAL: bool>(
    html: &str,
    bytes: &[u8],
    mut i: usize,
    in_svg: bool,
    is_input_tag: bool,
    stats: &mut FastParseStats,
    name_buf: &mut [u8; 64],
    atom_data_id: &LocalName,
    atom_data_priority: &LocalName,
    atom_focusable: &LocalName,
) -> Option<AttrStep> {
    let len = bytes.len();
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
    let (attr_ns, attr_local, attr_flags) = if !in_svg {
        let (al, af) = lookup_attr_name(aname, atom_data_id, atom_data_priority);
        (ns!(), al, af)
    } else {
        lookup_svg_attr_name(aname, atom_focusable)?
    };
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
    let val = if i + 1 < len && bytes[i] == b'=' && bytes[i + 1] == b'"' {
        let (v, next_i) = parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 2, b'"')?;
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
                let (v, next_i) = parse_quoted_attr_val::<NO_SPECIAL>(html, bytes, i + 1, q)?;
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
                    copy_str_fast(ascii_bounded_str(html, v_start, i))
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
        if is_input_tag && (attr_flags & ATTR_FLAG_TYPE) != 0 && val.eq_ignore_ascii_case("radio") {
            stats.html_flags |= HTML_HAS_RADIO_INPUT;
        }
    }
    Some(AttrStep::Attr(
        Attribute {
            name: QualName::new(None, attr_ns, attr_local),
            value: val,
        },
        i,
    ))
}

/// Out-of-line 4+ attribute parser keeping the 408-byte `SmallAttrs` stack
/// buffer completely out of `parse_into_scratch_inner`'s stack frame.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn parse_remaining_attrs<const NO_SPECIAL: bool>(
    html: &str,
    bytes: &[u8],
    mut i: usize,
    in_svg: bool,
    is_input_tag: bool,
    stats: &mut FastParseStats,
    name_buf: &mut [u8; 64],
    attrs_buf: &mut Vec<Attribute>,
    atom_data_id: &LocalName,
    atom_data_priority: &LocalName,
    atom_focusable: &LocalName,
    attr0: Attribute,
    attr1: Attribute,
    attr2: Attribute,
    attr3: Attribute,
) -> Option<(Vec<Attribute>, usize, bool)> {
    let len = bytes.len();
    let mut small = SmallAttrs::new(attrs_buf);
    small.push(attr0);
    small.push(attr1);
    small.push(attr2);
    if small.has_dup(&attr3.name.local) {
        return None;
    }
    small.push(attr3);
    if i < len && bytes[i] == b' ' {
        i += 1;
    }
    if i < len && bytes[i] == b'>' {
        return Some((small.into_vec(), i + 1, false));
    }
    let self_closing;
    loop {
        match parse_one_attr::<NO_SPECIAL>(
            html,
            bytes,
            i,
            in_svg,
            is_input_tag,
            stats,
            name_buf,
            atom_data_id,
            atom_data_priority,
            atom_focusable,
        )? {
            AttrStep::End(next_i, sc) => {
                i = next_i;
                self_closing = sc;
                break;
            }
            AttrStep::Attr(attr, next_i) => {
                if small.has_dup(&attr.name.local) {
                    return None;
                }
                small.push(attr);
                i = next_i;
                if i < len && bytes[i] == b' ' {
                    i += 1;
                }
                if i < len && bytes[i] == b'>' {
                    i += 1;
                    self_closing = false;
                    break;
                }
            }
        }
    }
    Some((small.into_vec(), i, self_closing))
}
