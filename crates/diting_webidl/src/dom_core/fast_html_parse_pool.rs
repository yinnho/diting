//! Fast HTML/SVG attribute parser with 1-bit `seen_mask` duplicate detection
//! across the 11 hot HTML attributes (`class`, `type`, `value`, `data-id`,
//! `data-priority`, `href`, `id`, `style`, `name`, `for`, `checked`),
//! falling back cleanly to `attrs::parse_one_attr` /
//! `attrs::parse_remaining_attrs` on any exotic or >=4th attribute.

use std::mem::MaybeUninit;

use diting_dom::diting_html5ever::{LocalName, QualName, local_name, ns};
use diting_dom::tree::Attribute;

use super::super::fast_html_tables::{
    copy_str_fast, decode_html_text_known_special, find_byte_fast, find_stop_or_nul,
};
use super::attrs::{AttrStep, pack_le, parse_one_attr, parse_remaining_attrs, read_u64_le_at};
use super::simd::{HoistedByteScanner, find_special_lemire};
use super::{FastParseStats, ascii_bounded_str, is_ascii_ws};
use crate::dom_wrapper::{HTML_HAS_RADIO_INPUT, HTML_HAS_STYLE_ATTR};

/// Parse a quoted HTML attribute value starting just after the opening quote `q`.
#[inline(always)]
pub(super) fn parse_quoted_attr_val<const NO_SPECIAL: bool>(
    html: &str,
    bytes: &[u8],
    start: usize,
    q: u8,
) -> Option<(String, usize)> {
    let len = bytes.len();
    if start < len && bytes[start] == q {
        return Some((String::new(), start + 1));
    }
    if NO_SPECIAL {
        let hit = find_byte_fast(bytes, start, q);
        if hit >= len {
            return None;
        }
        return Some((copy_str_fast(ascii_bounded_str(html, start, hit)), hit + 1));
    }
    let hit = find_special_lemire(bytes, start, q);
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
        copy_str_fast(ascii_bounded_str(html, start, v_end))
    };
    Some((val, v_end + 1))
}

/// Parse a double-quoted HTML attribute value starting just after `"` using
/// hoisted SIMD/SWAR scanners.
#[inline(always)]
fn parse_dquote_val_fast<const NO_SPECIAL: bool>(
    html: &str,
    bytes: &[u8],
    start: usize,
    scanner: HoistedByteScanner,
) -> Option<(String, usize)> {
    let len = bytes.len();
    if start < len && bytes[start] == b'"' {
        return Some((String::new(), start + 1));
    }
    if NO_SPECIAL {
        let hit = scanner.find_qt(bytes, start);
        if hit >= len {
            return None;
        }
        return Some((copy_str_fast(ascii_bounded_str(html, start, hit)), hit + 1));
    }
    let hit = scanner.find_special_qt(bytes, start);
    if hit >= len {
        return None;
    }
    let b = bytes[hit];
    let (v_end, v_special) = if b == b'"' {
        (hit, false)
    } else if b == 0 {
        return None;
    } else {
        let end = find_stop_or_nul(bytes, hit + 1, b'"');
        if end >= len || bytes[end] == 0 {
            return None;
        }
        (end, true)
    };
    let val = if v_special {
        decode_html_text_known_special(ascii_bounded_str(html, start, v_end))?
    } else {
        copy_str_fast(ascii_bounded_str(html, start, v_end))
    };
    Some((val, v_end + 1))
}

struct InlineAttrs3 {
    buf: [MaybeUninit<Attribute>; 3],
    len: usize,
}

impl InlineAttrs3 {
    #[inline(always)]
    fn new() -> Self {
        Self {
            buf: [const { MaybeUninit::uninit() }; 3],
            len: 0,
        }
    }

    #[inline(always)]
    fn push_unchecked(&mut self, attr: Attribute) {
        debug_assert!(self.len < 3);
        // SAFETY: `self.len < 3`.
        unsafe { self.buf.get_unchecked_mut(self.len) }.write(attr);
        self.len += 1;
    }

    #[inline(always)]
    fn into_vec(mut self) -> Vec<Attribute> {
        let n = self.len;
        if n == 0 {
            return Vec::new();
        }
        self.len = 0;
        let mut v = Vec::with_capacity(n);
        // SAFETY: `self.buf[..n]` are initialized and `v` has capacity >= `n`.
        unsafe {
            std::ptr::copy_nonoverlapping(self.buf.as_ptr() as *const Attribute, v.as_mut_ptr(), n);
            v.set_len(n);
        }
        v
    }

    #[inline(always)]
    fn take_one(mut self) -> Attribute {
        debug_assert_eq!(self.len, 1);
        self.len = 0;
        // SAFETY: slot 0 is initialized and `self.len` reset to 0 before return.
        unsafe { self.buf[0].assume_init_read() }
    }

    #[inline(always)]
    fn take_two(mut self) -> (Attribute, Attribute) {
        debug_assert_eq!(self.len, 2);
        self.len = 0;
        // SAFETY: slots 0..2 are initialized and `self.len` reset to 0 before return.
        unsafe {
            (
                self.buf[0].assume_init_read(),
                self.buf[1].assume_init_read(),
            )
        }
    }

    #[inline(always)]
    fn take_all_3(mut self) -> (Attribute, Attribute, Attribute) {
        debug_assert_eq!(self.len, 3);
        self.len = 0;
        // SAFETY: all 3 slots initialized and `self.len` reset to 0 before return.
        unsafe {
            (
                self.buf[0].assume_init_read(),
                self.buf[1].assume_init_read(),
                self.buf[2].assume_init_read(),
            )
        }
    }
}

impl Drop for InlineAttrs3 {
    fn drop(&mut self) {
        for j in 0..self.len {
            // SAFETY: slots `0..self.len` remain initialized on early bailout.
            unsafe {
                self.buf[j].assume_init_drop();
            }
        }
    }
}

#[inline(always)]
fn attr_vec_1(a0: Attribute) -> Vec<Attribute> {
    let mut v = Vec::<Attribute>::with_capacity(1);
    // SAFETY: `v` is empty with capacity >= 1.
    unsafe {
        v.as_mut_ptr().write(a0);
        v.set_len(1);
    }
    v
}

#[inline(always)]
fn attr_vec_2(a0: Attribute, a1: Attribute) -> Vec<Attribute> {
    let mut v = Vec::<Attribute>::with_capacity(2);
    // SAFETY: `v` is empty with capacity >= 2.
    unsafe {
        let p = v.as_mut_ptr();
        p.write(a0);
        p.add(1).write(a1);
        v.set_len(2);
    }
    v
}

#[inline(always)]
fn attr_vec_3(a0: Attribute, a1: Attribute, a2: Attribute) -> Vec<Attribute> {
    let mut v = Vec::<Attribute>::with_capacity(3);
    // SAFETY: `v` is empty with capacity >= 3.
    unsafe {
        let p = v.as_mut_ptr();
        p.write(a0);
        p.add(1).write(a1);
        p.add(2).write(a2);
        v.set_len(3);
    }
    v
}

/// Cold out-of-line entry point for SVG / non-hot HTML start tags so
/// `parse_tag_attrs_masked` is inlined only once inside `parse_into_scratch_inner`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn parse_tag_attrs_cold_masked<const NO_SPECIAL: bool, const IN_SVG: bool>(
    html: &str,
    bytes: &[u8],
    i: usize,
    is_input_tag: bool,
    scanner: HoistedByteScanner,
    stats: &mut FastParseStats,
    name_buf: &mut [u8; 64],
    attrs_buf: &mut Vec<Attribute>,
    atom_data_id: &LocalName,
    atom_data_priority: &LocalName,
    atom_focusable: &LocalName,
) -> Option<(Vec<Attribute>, usize, bool)> {
    parse_tag_attrs_masked::<NO_SPECIAL, IN_SVG>(
        html,
        bytes,
        i,
        is_input_tag,
        scanner,
        stats,
        name_buf,
        attrs_buf,
        atom_data_id,
        atom_data_priority,
        atom_focusable,
    )
}

/// Fast attribute list parser using a 1-bit `seen_mask` for O(1) duplicate
/// detection across the 11 hot HTML attributes.
#[cfg_attr(not(debug_assertions), inline(always))]
#[allow(clippy::too_many_arguments)]
pub(super) fn parse_tag_attrs_masked<const NO_SPECIAL: bool, const IN_SVG: bool>(
    html: &str,
    bytes: &[u8],
    mut i: usize,
    is_input_tag: bool,
    scanner: HoistedByteScanner,
    stats: &mut FastParseStats,
    name_buf: &mut [u8; 64],
    attrs_buf: &mut Vec<Attribute>,
    atom_data_id: &LocalName,
    atom_data_priority: &LocalName,
    atom_focusable: &LocalName,
) -> Option<(Vec<Attribute>, usize, bool)> {
    let len = bytes.len();
    let mut acc = InlineAttrs3::new();
    const HAS_COLD_ATTR: u16 = 1 << 15;
    let mut seen_mask: u16 = 0;

    const M4: u64 = 0x0000_0000_FFFF_FFFF;
    const M5: u64 = 0x0000_00FF_FFFF_FFFF;
    const M6: u64 = 0x0000_FFFF_FFFF_FFFF;
    const M7: u64 = 0x00FF_FFFF_FFFF_FFFF;
    const K_CLASS: u8 = 0;
    const K_TYPE: u8 = 1;
    const K_VALUE: u8 = 2;
    const K_DATA_ID: u8 = 3;
    const K_DATA_PRIORITY: u8 = 4;
    const K_HREF: u8 = 5;
    const K_ID: u8 = 6;
    const K_STYLE: u8 = 7;
    const K_NAME: u8 = 8;
    const K_FOR: u8 = 9;
    const K_CHECKED: u8 = 10;

    loop {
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
            return Some((acc.into_vec(), i + 1, false));
        }
        if b0 == b'/' {
            if i + 1 < len && bytes[i + 1] == b'>' {
                return Some((acc.into_vec(), i + 2, true));
            }
            return None;
        }

        let hot_head: Option<(u8, usize)> = if !IN_SVG && i + 8 <= len {
            let w = read_u64_le_at(bytes, i);
            match b0 {
                b'c' if (w & M7) == pack_le(b"class=\"") => Some((K_CLASS, i + 7)),
                b'c' if w == pack_le(b"checked>")
                    || (w == pack_le(b"checked ")
                        && i + 8 < len
                        && (bytes[i + 8] == b'>' || bytes[i + 8].is_ascii_alphabetic())) =>
                {
                    Some((K_CHECKED, i + 7))
                }
                b't' if (w & M6) == pack_le(b"type=\"") => Some((K_TYPE, i + 6)),
                b'v' if (w & M7) == pack_le(b"value=\"") => Some((K_VALUE, i + 7)),
                b'd' if w == pack_le(b"data-id=") && i + 8 < len && bytes[i + 8] == b'"' => {
                    Some((K_DATA_ID, i + 9))
                }
                b'd' if w == pack_le(b"data-pri")
                    && i + 15 <= len
                    && read_u64_le_at(bytes, i + 7) == pack_le(b"iority=\"") =>
                {
                    Some((K_DATA_PRIORITY, i + 15))
                }
                b'h' if (w & M6) == pack_le(b"href=\"") => Some((K_HREF, i + 6)),
                b'i' if (w & M4) == pack_le(b"id=\"") => Some((K_ID, i + 4)),
                b's' if (w & M7) == pack_le(b"style=\"") => Some((K_STYLE, i + 7)),
                b'n' if (w & M6) == pack_le(b"name=\"") => Some((K_NAME, i + 6)),
                b'f' if (w & M5) == pack_le(b"for=\"") => Some((K_FOR, i + 5)),
                _ => None,
            }
        } else {
            None
        };

        let attr = if let Some((kind, vstart)) = hot_head {
            let bit = 1u16 << kind;
            if (seen_mask & bit) != 0 {
                return None;
            }
            seen_mask |= bit;
            let value = if kind == K_CHECKED {
                i = vstart;
                String::new()
            } else {
                let (v, ni) = parse_dquote_val_fast::<NO_SPECIAL>(html, bytes, vstart, scanner)?;
                i = ni;
                if kind == K_TYPE {
                    if is_input_tag && v.eq_ignore_ascii_case("radio") {
                        stats.html_flags |= HTML_HAS_RADIO_INPUT;
                    }
                } else if kind == K_ID {
                    stats.has_named_attr = true;
                    if !v.is_empty() {
                        stats.has_id_attr = true;
                    }
                } else if kind == K_STYLE {
                    stats.has_style_attr = true;
                    stats.inline_style_count += 1;
                    stats.html_flags |= HTML_HAS_STYLE_ATTR;
                } else if kind == K_NAME {
                    stats.has_named_attr = true;
                }
                v
            };
            let local = match kind {
                K_CLASS => local_name!("class"),
                K_TYPE => local_name!("type"),
                K_VALUE => local_name!("value"),
                K_DATA_ID => atom_data_id.clone(),
                K_DATA_PRIORITY => atom_data_priority.clone(),
                K_HREF => local_name!("href"),
                K_ID => local_name!("id"),
                K_STYLE => local_name!("style"),
                K_NAME => local_name!("name"),
                K_FOR => local_name!("for"),
                _ => local_name!("checked"),
            };
            Attribute {
                name: QualName::new(None, ns!(), local),
                value,
            }
        } else {
            seen_mask |= HAS_COLD_ATTR;
            match parse_one_attr::<NO_SPECIAL>(
                html,
                bytes,
                i,
                IN_SVG,
                is_input_tag,
                stats,
                name_buf,
                atom_data_id,
                atom_data_priority,
                atom_focusable,
            )? {
                AttrStep::End(next_i, sc) => return Some((acc.into_vec(), next_i, sc)),
                AttrStep::Attr(a, next_i) => {
                    i = next_i;
                    a
                }
            }
        };

        if acc.len == 0 && i < len {
            let nb = bytes[i];
            if nb == b'>' {
                return Some((attr_vec_1(attr), i + 1, false));
            }
            if nb == b' ' {
                i += 1;
                if i < len && bytes[i] == b'>' {
                    return Some((attr_vec_1(attr), i + 1, false));
                }
            }
            acc.push_unchecked(attr);
            continue;
        }
        if acc.len == 1 {
            // Only compare `LocalName`s if a cold attr was parsed; pure hot
            // attrs are already proven unique by `seen_mask`.
            if (seen_mask & HAS_COLD_ATTR) != 0
                && unsafe { acc.buf.get_unchecked(0).assume_init_ref() }
                    .name
                    .local
                    == attr.name.local
            {
                return None;
            }
            if i < len {
                let nb = bytes[i];
                if nb == b'>' {
                    return Some((attr_vec_2(acc.take_one(), attr), i + 1, false));
                }
                if nb == b' ' {
                    i += 1;
                    if i < len && bytes[i] == b'>' {
                        return Some((attr_vec_2(acc.take_one(), attr), i + 1, false));
                    }
                }
            }
            acc.push_unchecked(attr);
            continue;
        }
        if acc.len == 2 {
            if (seen_mask & HAS_COLD_ATTR) != 0 {
                let dup = unsafe {
                    acc.buf.get_unchecked(0).assume_init_ref().name.local == attr.name.local
                        || acc.buf.get_unchecked(1).assume_init_ref().name.local == attr.name.local
                };
                if dup {
                    return None;
                }
            }
            if i < len {
                let nb = bytes[i];
                if nb == b'>' {
                    let (a0, a1) = acc.take_two();
                    return Some((attr_vec_3(a0, a1, attr), i + 1, false));
                }
                if nb == b' ' {
                    i += 1;
                    if i < len && bytes[i] == b'>' {
                        let (a0, a1) = acc.take_two();
                        return Some((attr_vec_3(a0, a1, attr), i + 1, false));
                    }
                }
            }
            acc.push_unchecked(attr);
            continue;
        }
        let (a0, a1, a2) = acc.take_all_3();
        return parse_remaining_attrs::<NO_SPECIAL>(
            html,
            bytes,
            i,
            IN_SVG,
            is_input_tag,
            stats,
            name_buf,
            attrs_buf,
            atom_data_id,
            atom_data_priority,
            atom_focusable,
            a0,
            a1,
            a2,
            attr,
        );
    }
}
