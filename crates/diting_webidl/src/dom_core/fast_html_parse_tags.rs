//! Cold and general tag-parsing helpers for [`super`] (`fast_html_parse`):
//! - Open-element stack entries (`OpenEntry`) and HTML5 implicit-close conflict checks
//! - Comments and bogus comments (`parse_comment_or_bogus_cold`)
//! - Non-fast closing tags (`parse_end_tag_slow`)
//! - General start tags (non-hot HTML tags, uppercase, custom elements, SVG, tables)

use std::mem::MaybeUninit;

use diting_dom::tree::BatchNodeData;

use super::attrs::read_u64_le_at;
use super::pool_attrs::{FastStopScanner, parse_tag_attrs_cold_masked};
use super::simd::HoistedByteScanner;
use super::{
    FastParseScratch, FastParseStats, MAX_NESTING_DEPTH, ascii_bounded_str, is_ascii_ws,
    push_batch_node,
};
use crate::dom_core::fast_html_tables::{
    SvgTagKind, TAG_CHAR_TABLE, TAG_FLAG_A, TAG_FLAG_BTN, TAG_FLAG_CLOSES_P, TAG_FLAG_DD_DT,
    TAG_FLAG_DETAILS, TAG_FLAG_FORM, TAG_FLAG_HEADING, TAG_FLAG_IMG, TAG_FLAG_INPUT, TAG_FLAG_LI,
    TAG_FLAG_P, TAG_FLAG_SELECT_OPT, TAG_HTML_FLAG_MASK, TagClass, find_bogus_comment_end,
    find_comment_end, lookup_start_tag, lookup_svg_start_tag,
};
use crate::dom_wrapper::{
    HTML_HAS_ANY_TAG, HTML_HAS_CUSTOM_ELEM, HTML_HAS_DETAILS, HTML_HAS_IMG, HTML_HAS_INPUT,
    HTML_HAS_SELECT_OPT, HTML_HAS_STYLE,
};

pub(super) const TABLE_CTX_NONE: u8 = 0;
pub(super) const TABLE_CTX_TABLE: u8 = 1;
pub(super) const TABLE_CTX_SECTION: u8 = 2;
pub(super) const TABLE_CTX_ROW: u8 = 3;

pub(super) const OPEN_META_UPPER: u8 = 1 << 0;
pub(super) const OPEN_META_SVG_ROOT: u8 = 1 << 1;
pub(super) const OPEN_META_TABLE_SHIFT: u8 = 2;

/// Byte masks for matching `tag>` packed in little-endian `u64` (`len` in `1..=7`).
pub(super) const CLOSE_MASKS: [u64; 8] = [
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
pub(super) struct OpenEntry {
    pub(super) node_idx: u32,
    pub(super) start: u32,
    pub(super) parent_first_child: u32,
    pub(super) parent_last_child: u32,
    pub(super) parent_child_count: u32,
    pub(super) len: u8,
    pub(super) flags: u8,
    pub(super) meta: u8,
    pub(super) close_word: u64,
}

impl OpenEntry {
    #[inline(always)]
    pub(super) fn is_upper(&self) -> bool {
        (self.meta & OPEN_META_UPPER) != 0
    }

    #[inline(always)]
    pub(super) fn is_svg_root(&self) -> bool {
        (self.meta & OPEN_META_SVG_ROOT) != 0
    }

    #[inline(always)]
    pub(super) fn saved_table_ctx(&self) -> u8 {
        (self.meta >> OPEN_META_TABLE_SHIFT) & 0x3
    }

    #[inline(always)]
    pub(super) fn raw<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        let s = self.start as usize;
        &bytes[s..s + self.len as usize]
    }

    #[inline(always)]
    pub(super) fn eq_lower(&self, bytes: &[u8], lower: &[u8]) -> bool {
        let r = self.raw(bytes);
        if !self.is_upper() {
            r == lower
        } else {
            r.eq_ignore_ascii_case(lower)
        }
    }
}

/// Check HTML5 implicit-close conflicts against currently open ancestor tags.
/// Called only when `(tag_flags as u8) & active_conflicts != 0`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn has_implicit_close_conflict(
    bytes: &[u8],
    open_stack: &[OpenEntry],
    tag_flags: u16,
    open_p: u32,
    open_a: u32,
    open_btn: u32,
    open_heading: u32,
    open_form: u32,
) -> bool {
    if open_p > 0 && (tag_flags & TAG_FLAG_CLOSES_P) != 0 {
        return true;
    }
    if open_form > 0 && (tag_flags & TAG_FLAG_FORM) != 0 {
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

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn parse_comment_or_bogus_cold<const NO_SPECIAL: bool>(
    scratch: &mut FastParseScratch,
    html: &str,
    bytes: &[u8],
    after_lt: usize,
    b1: u8,
    cur_parent: u32,
    cur_first_child: &mut u32,
    cur_last_child: &mut u32,
    cur_child_count: &mut u32,
) -> Option<usize> {
    let len = bytes.len();
    if b1 == b'!' {
        if after_lt + 2 >= len || bytes[after_lt + 1] != b'-' || bytes[after_lt + 2] != b'-' {
            return None;
        }
        let body_start = after_lt + 3;
        if body_start >= len
            || bytes[body_start] == b'>'
            || (bytes[body_start] == b'-' && body_start + 1 < len && bytes[body_start + 1] == b'>')
        {
            return None;
        }
        let end = find_comment_end::<NO_SPECIAL>(bytes, body_start)?;
        let contents = scratch
            .pool
            .alloc_str(ascii_bounded_str(html, body_start, end));
        push_batch_node(
            &mut scratch.nodes,
            BatchNodeData::Comment(contents),
            cur_parent,
            cur_first_child,
            cur_last_child,
            cur_child_count,
        );
        return Some(end + 3);
    }
    let end = find_bogus_comment_end::<NO_SPECIAL>(bytes, after_lt + 1)?;
    if end > after_lt + 1 && bytes[end - 1] == b'?' {
        return None;
    }
    let contents = scratch
        .pool
        .alloc_str(ascii_bounded_str(html, after_lt, end));
    push_batch_node(
        &mut scratch.nodes,
        BatchNodeData::Comment(contents),
        cur_parent,
        cur_first_child,
        cur_last_child,
        cur_child_count,
    );
    Some(end + 1)
}

#[cold]
#[inline(never)]
pub(super) fn parse_end_tag_slow(
    bytes: &[u8],
    start: usize,
    top: OpenEntry,
    name_buf: &mut [u8; 64],
) -> Option<usize> {
    let len = bytes.len();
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
    if !top.eq_lower(bytes, close_bytes) {
        return None;
    }
    Some(i + 1)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn parse_general_start_tag<const NO_SPECIAL: bool>(
    scratch: &mut FastParseScratch,
    html: &str,
    bytes: &[u8],
    start: usize,
    b1: u8,
    fast_scan: FastStopScanner,
    slow_scan: Option<&HoistedByteScanner>,
    stats: &mut FastParseStats,
    name_buf: &mut [u8; 64],
    open_stack: &mut [MaybeUninit<OpenEntry>; MAX_NESTING_DEPTH],
    open_len: &mut usize,
    cur_parent: &mut u32,
    cur_first_child: &mut u32,
    cur_last_child: &mut u32,
    cur_child_count: &mut u32,
    open_p: &mut u32,
    open_a: &mut u32,
    open_btn: &mut u32,
    open_heading: &mut u32,
    open_li: &mut u32,
    open_dd_dt: &mut u32,
    open_form: &mut u32,
    active_conflicts: &mut u8,
    table_ctx: &mut u8,
    svg_depth: &mut u32,
) -> Option<usize> {
    let len = bytes.len();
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
    let end_i = start + tlen;
    if tlen > 30 || end_i >= len {
        return None;
    }
    let delim = bytes[end_i];
    if delim != b' ' && delim != b'>' && delim != b'/' && !is_ascii_ws(delim) {
        return None;
    }
    let tag_str = if !has_upper {
        ascii_bounded_str(html, start, end_i)
    } else {
        for (dst, &src) in name_buf[..tlen].iter_mut().zip(&bytes[start..end_i]) {
            *dst = src.to_ascii_lowercase();
        }
        std::str::from_utf8(&name_buf[..tlen]).ok()?
    };
    let (local_name, tag_flags, is_void, in_svg, is_svg_root, next_table_ctx) = if *svg_depth > 0 {
        let (svg_kind, ln) = lookup_svg_start_tag(tag_str);
        match svg_kind {
            SvgTagKind::Reject => return None,
            SvgTagKind::Style => {
                stats.html_flags |= HTML_HAS_STYLE;
                (ln, 0u16, false, true, false, TABLE_CTX_NONE)
            }
            SvgTagKind::Svg => (ln, 0u16, false, true, true, TABLE_CTX_NONE),
            SvgTagKind::Normal => (ln, 0u16, false, true, false, TABLE_CTX_NONE),
        }
    } else {
        let (cls, ln, tflags) = lookup_start_tag(tag_str);
        let next_tctx = if *table_ctx != TABLE_CTX_NONE {
            match (*table_ctx, cls) {
                (TABLE_CTX_TABLE, TagClass::TableSection) => TABLE_CTX_SECTION,
                (TABLE_CTX_SECTION, TagClass::TableRow) => TABLE_CTX_ROW,
                (TABLE_CTX_ROW, TagClass::TableCell) => TABLE_CTX_NONE,
                _ => return None,
            }
        } else {
            match cls {
                TagClass::Normal | TagClass::Void | TagClass::SvgRoot => TABLE_CTX_NONE,
                TagClass::Table => TABLE_CTX_TABLE,
                TagClass::TableSection
                | TagClass::TableRow
                | TagClass::TableCell
                | TagClass::Reject => return None,
            }
        };
        if ((tflags as u8) & *active_conflicts) != 0 {
            // SAFETY: `open_stack[..*open_len]` are initialized `OpenEntry` values.
            let open_slice = unsafe {
                std::slice::from_raw_parts(open_stack.as_ptr() as *const OpenEntry, *open_len)
            };
            if has_implicit_close_conflict(
                bytes,
                open_slice,
                tflags,
                *open_p,
                *open_a,
                *open_btn,
                *open_heading,
                *open_form,
            ) {
                return None;
            }
        }
        let is_svg_r = cls == TagClass::SvgRoot;
        (
            ln,
            tflags,
            cls == TagClass::Void,
            is_svg_r,
            is_svg_r,
            next_tctx,
        )
    };
    let precomputed_cw = if !has_upper && tlen <= 7 && start + 8 <= len {
        let shift = (tlen as u32) * 8;
        let name_mask = (1u64 << shift) - 1;
        (read_u64_le_at(bytes, start) & name_mask) | ((b'>' as u64) << shift)
    } else {
        0
    };
    let mut i = start + tlen;

    stats.html_flags |= HTML_HAS_ANY_TAG;
    if !in_svg && has_hyphen {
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
    if (tag_flags & TAG_FLAG_FORM) != 0 {
        stats.has_form_tag = true;
    }

    let (attrs, self_closing) = if delim == b'>' {
        i += 1;
        (Vec::new(), false)
    } else {
        if delim == b' ' {
            i += 1;
        }
        let (v, next_i, sc) = if in_svg {
            parse_tag_attrs_cold_masked::<NO_SPECIAL, true>(
                html,
                bytes,
                i,
                is_input_tag,
                fast_scan,
                slow_scan,
                &mut scratch.pool,
                stats,
                name_buf,
                &mut scratch.attrs_buf,
                &scratch.atom_data_id,
                &scratch.atom_data_priority,
                &scratch.atom_focusable,
            )?
        } else {
            parse_tag_attrs_cold_masked::<NO_SPECIAL, false>(
                html,
                bytes,
                i,
                is_input_tag,
                fast_scan,
                slow_scan,
                &mut scratch.pool,
                stats,
                name_buf,
                &mut scratch.attrs_buf,
                &scratch.atom_data_id,
                &scratch.atom_data_priority,
                &scratch.atom_focusable,
            )?
        };
        i = next_i;
        (v, sc)
    };

    if self_closing && !is_void && !in_svg {
        return None;
    }
    let push_open = !is_void && !(in_svg && self_closing);
    if push_open && *open_len >= MAX_NESTING_DEPTH {
        return None;
    }

    let elem_data = if in_svg {
        BatchNodeData::SvgElement {
            local: local_name,
            attrs,
        }
    } else {
        BatchNodeData::HtmlElement {
            local: local_name,
            attrs,
        }
    };
    let elem_idx = push_batch_node(
        &mut scratch.nodes,
        elem_data,
        *cur_parent,
        cur_first_child,
        cur_last_child,
        cur_child_count,
    );
    if push_open {
        if precomputed_cw != 0
            && i + 10 <= len
            && bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && (read_u64_le_at(bytes, i + 2) & unsafe { *CLOSE_MASKS.get_unchecked(tlen & 7) })
                == precomputed_cw
        {
            return Some(i + 2 + tlen + 1);
        }
        if (tag_flags
            & (TAG_FLAG_P
                | TAG_FLAG_A
                | TAG_FLAG_BTN
                | TAG_FLAG_HEADING
                | TAG_FLAG_LI
                | TAG_FLAG_DD_DT
                | TAG_FLAG_FORM))
            != 0
        {
            if (tag_flags & TAG_FLAG_LI) != 0 {
                *open_li += 1;
                *active_conflicts |= TAG_FLAG_LI as u8;
            } else if (tag_flags & TAG_FLAG_BTN) != 0 {
                *open_btn += 1;
                *active_conflicts |= TAG_FLAG_BTN as u8;
            } else if (tag_flags & TAG_FLAG_P) != 0 {
                *open_p += 1;
                *active_conflicts |= TAG_FLAG_CLOSES_P as u8;
            } else if (tag_flags & TAG_FLAG_A) != 0 {
                *open_a += 1;
                *active_conflicts |= TAG_FLAG_A as u8;
            } else if (tag_flags & TAG_FLAG_HEADING) != 0 {
                *open_heading += 1;
                *active_conflicts |= TAG_FLAG_HEADING as u8;
            } else if (tag_flags & TAG_FLAG_FORM) != 0 {
                *open_form += 1;
                *active_conflicts |= TAG_FLAG_FORM as u8;
            } else {
                *open_dd_dt += 1;
                *active_conflicts |= TAG_FLAG_DD_DT as u8;
            }
        }
        if is_svg_root {
            *svg_depth += 1;
        }
        let meta = (u8::from(has_upper) * OPEN_META_UPPER)
            | (u8::from(is_svg_root) * OPEN_META_SVG_ROOT)
            | (*table_ctx << OPEN_META_TABLE_SHIFT);
        // SAFETY: `*open_len < MAX_NESTING_DEPTH`.
        unsafe {
            open_stack.get_unchecked_mut(*open_len).write(OpenEntry {
                node_idx: elem_idx,
                start: start as u32,
                parent_first_child: *cur_first_child,
                parent_last_child: *cur_last_child,
                parent_child_count: *cur_child_count,
                len: tlen as u8,
                flags: tag_flags as u8,
                meta,
                close_word: precomputed_cw,
            });
        }
        *open_len += 1;
        *cur_parent = elem_idx;
        *cur_first_child = super::NONE_IDX;
        *cur_last_child = super::NONE_IDX;
        *cur_child_count = 0;
        *table_ctx = next_table_ctx;
    }
    Some(i)
}
