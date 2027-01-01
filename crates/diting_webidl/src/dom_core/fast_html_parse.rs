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

#[path = "fast_html_attrs.rs"]
mod attrs;
#[path = "fast_html_parse_pool.rs"]
mod pool_attrs;
// `pool_attrs::parse_tag_attrs_pooled` supersedes `simd::parse_tag_attrs_{fast,cold}`
// while `fast_html_simd.rs` stays unchanged for its SIMD scanner helpers and tests.
#[allow(dead_code)]
#[path = "fast_html_simd.rs"]
mod simd;

use std::cell::RefCell;
use std::mem::MaybeUninit;

use diting_dom::diting_html5ever::{LocalName, local_name};
use diting_dom::tree::{Attribute, BATCH_NONE, BatchNode, BatchNodeData};
use diting_dom::{DomTree, NodeData, NodeId};

use self::attrs::{match_hot_start_tag, read_u64_le_at};
use self::pool_attrs::{
    ParseBufPool, contains_amp_cr_or_nul_fast, find_stop_swar2_neon, parse_quoted_attr_val,
    parse_tag_attrs_cold_masked, parse_tag_attrs_masked,
};
use self::simd::{HoistedByteScanner, find_special_lemire};
use super::fast_html_tables::{
    SvgTagKind, TAG_CHAR_TABLE, TAG_FLAG_A, TAG_FLAG_BTN, TAG_FLAG_CLOSES_P, TAG_FLAG_DD_DT,
    TAG_FLAG_DETAILS, TAG_FLAG_FORM, TAG_FLAG_HEADING, TAG_FLAG_IMG, TAG_FLAG_INPUT, TAG_FLAG_LI,
    TAG_FLAG_P, TAG_FLAG_SELECT_OPT, TAG_HTML_FLAG_MASK, TagClass, copy_str_fast,
    decode_html_text_known_special, find_bogus_comment_end, find_comment_end, find_stop_or_nul,
    is_safe_context_tag, lookup_start_tag, lookup_svg_start_tag,
};
use crate::dom_wrapper::{
    HTML_HAS_ANY_TAG, HTML_HAS_CUSTOM_ELEM, HTML_HAS_DETAILS, HTML_HAS_IMG, HTML_HAS_INPUT,
    HTML_HAS_SELECT_OPT, HTML_HAS_STYLE,
};
use crate::layout_host::DomDetachedHtmlResult;

const HTML_NS_STR: &str = "http://www.w3.org/1999/xhtml";
const MAX_NESTING_DEPTH: usize = 128;

const TABLE_CTX_NONE: u8 = 0;
const TABLE_CTX_TABLE: u8 = 1;
const TABLE_CTX_SECTION: u8 = 2;
const TABLE_CTX_ROW: u8 = 3;

const OPEN_META_UPPER: u8 = 1 << 0;
const OPEN_META_SVG_ROOT: u8 = 1 << 1;
const OPEN_META_TABLE_SHIFT: u8 = 2;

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
    meta: u8,
    close_word: u64,
}

impl OpenEntry {
    #[inline(always)]
    fn is_upper(&self) -> bool {
        (self.meta & OPEN_META_UPPER) != 0
    }

    #[inline(always)]
    fn is_svg_root(&self) -> bool {
        (self.meta & OPEN_META_SVG_ROOT) != 0
    }

    #[inline(always)]
    fn saved_table_ctx(&self) -> u8 {
        (self.meta >> OPEN_META_TABLE_SHIFT) & 0x3
    }

    #[inline(always)]
    fn raw<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        let s = self.start as usize;
        &bytes[s..s + self.len as usize]
    }

    #[inline(always)]
    fn eq_lower(&self, bytes: &[u8], lower: &[u8]) -> bool {
        let r = self.raw(bytes);
        if !self.is_upper() {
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
    pub(crate) has_form_tag: bool,
}

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

/// Check HTML5 implicit-close conflicts against currently open ancestor tags.
/// Called only when `(tag_flags as u8) & active_conflicts != 0`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn has_implicit_close_conflict(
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

/// Slice `&html[start..end]` without redundant UTF-8 char-boundary checks when
/// caller guarantees both boundaries are ASCII bytes or string endpoints.
#[inline(always)]
fn ascii_bounded_str(html: &str, start: usize, end: usize) -> &str {
    debug_assert!(html.is_char_boundary(start) && html.is_char_boundary(end));
    // SAFETY: `start <= end <= html.len()` and both boundaries lie on ASCII bytes or endpoints.
    unsafe { html.get_unchecked(start..end) }
}

const NONE_IDX: u32 = BATCH_NONE;

pub(crate) struct FastParseScratch {
    nodes: Vec<BatchNode>,
    attrs_buf: Vec<Attribute>,
    ids: Vec<NodeId>,
    top_roots: Vec<NodeId>,
    pool: ParseBufPool,
    atom_data_id: LocalName,
    atom_data_priority: LocalName,
    atom_focusable: LocalName,
}

impl FastParseScratch {
    pub(crate) fn new() -> Self {
        Self {
            nodes: Vec::new(),
            attrs_buf: Vec::with_capacity(16),
            ids: Vec::new(),
            top_roots: Vec::new(),
            pool: ParseBufPool::default(),
            atom_data_id: LocalName::from("data-id"),
            atom_data_priority: LocalName::from("data-priority"),
            atom_focusable: LocalName::from("focusable"),
        }
    }

    fn reset(&mut self) {
        self.nodes.clear();
        self.attrs_buf.clear();
        self.ids.clear();
        self.top_roots.clear();
        if self.nodes.capacity() > 16384 {
            self.nodes.shrink_to(2048);
        }
        if self.attrs_buf.capacity() > 64 {
            self.attrs_buf.shrink_to(16);
        }
        if self.ids.capacity() > 16384 {
            self.ids.shrink_to(2048);
        }
        if self.top_roots.capacity() > 4096 {
            self.top_roots.shrink_to(512);
        }
    }
}

#[cold]
#[inline(never)]
fn grow_nodes_cold(nodes: &mut Vec<BatchNode>) {
    nodes.reserve(nodes.len().max(32));
}

#[inline(always)]
fn push_batch_node_slot(
    nodes: &mut Vec<BatchNode>,
    cur_first_child: &mut u32,
    cur_last_child: &mut u32,
    cur_child_count: &mut u32,
) -> (u32, u32) {
    let idx_usize = nodes.len();
    if idx_usize == nodes.capacity() {
        grow_nodes_cold(nodes);
    }
    let idx = idx_usize as u32;
    let prev_sibling = *cur_last_child;
    if prev_sibling == NONE_IDX {
        *cur_first_child = idx;
    } else {
        debug_assert!((prev_sibling as usize) < idx_usize);
        // SAFETY: `prev_sibling` was produced by an earlier `push_batch_node` in this parse.
        unsafe {
            nodes.get_unchecked_mut(prev_sibling as usize).next_sibling = idx;
        }
    }
    *cur_last_child = idx;
    *cur_child_count = cur_child_count.saturating_add(1);
    (idx, prev_sibling)
}

#[inline(always)]
fn push_batch_sole_text_child(nodes: &mut Vec<BatchNode>, parent_idx: u32, contents: String) {
    let idx_usize = nodes.len();
    if idx_usize == nodes.capacity() {
        grow_nodes_cold(nodes);
    }
    let idx = idx_usize as u32;
    // SAFETY: `idx_usize < nodes.capacity()` and `parent_idx < idx`.
    unsafe {
        let pp = nodes.as_mut_ptr().add(parent_idx as usize);
        (*pp).first_child = idx;
        (*pp).last_child = idx;
        (*pp).child_count = 1;
        let p = nodes.as_mut_ptr().add(idx_usize);
        std::ptr::addr_of_mut!((*p).data).write(BatchNodeData::Text(contents));
        std::ptr::addr_of_mut!((*p).parent).write(parent_idx);
        std::ptr::addr_of_mut!((*p).first_child).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).last_child).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).prev_sibling).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).next_sibling).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).child_count).write(0);
        nodes.set_len(idx_usize + 1);
    }
}

#[inline(always)]
fn push_batch_first_text_child(
    nodes: &mut Vec<BatchNode>,
    parent_idx: u32,
    contents: String,
) -> u32 {
    let idx_usize = nodes.len();
    if idx_usize == nodes.capacity() {
        grow_nodes_cold(nodes);
    }
    let idx = idx_usize as u32;
    // SAFETY: `idx_usize < nodes.capacity()`.
    unsafe {
        let p = nodes.as_mut_ptr().add(idx_usize);
        std::ptr::addr_of_mut!((*p).data).write(BatchNodeData::Text(contents));
        std::ptr::addr_of_mut!((*p).parent).write(parent_idx);
        std::ptr::addr_of_mut!((*p).first_child).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).last_child).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).prev_sibling).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).next_sibling).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).child_count).write(0);
        nodes.set_len(idx_usize + 1);
    }
    idx
}

#[inline(always)]
fn push_batch_text(
    nodes: &mut Vec<BatchNode>,
    contents: String,
    cur_parent: u32,
    cur_first_child: &mut u32,
    cur_last_child: &mut u32,
    cur_child_count: &mut u32,
) {
    let (idx, prev_sibling) =
        push_batch_node_slot(nodes, cur_first_child, cur_last_child, cur_child_count);
    let idx_usize = idx as usize;
    // SAFETY: `idx_usize < nodes.capacity()` after `push_batch_node_slot`.
    unsafe {
        let p = nodes.as_mut_ptr().add(idx_usize);
        std::ptr::addr_of_mut!((*p).data).write(BatchNodeData::Text(contents));
        std::ptr::addr_of_mut!((*p).parent).write(cur_parent);
        std::ptr::addr_of_mut!((*p).first_child).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).last_child).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).prev_sibling).write(prev_sibling);
        std::ptr::addr_of_mut!((*p).next_sibling).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).child_count).write(0);
        nodes.set_len(idx_usize + 1);
    }
}

#[inline(always)]
fn push_batch_html_elem(
    nodes: &mut Vec<BatchNode>,
    local: LocalName,
    attrs: Vec<Attribute>,
    cur_parent: u32,
    cur_first_child: &mut u32,
    cur_last_child: &mut u32,
    cur_child_count: &mut u32,
) -> u32 {
    let (idx, prev_sibling) =
        push_batch_node_slot(nodes, cur_first_child, cur_last_child, cur_child_count);
    let idx_usize = idx as usize;
    // SAFETY: `idx_usize < nodes.capacity()` after `push_batch_node_slot`.
    unsafe {
        let p = nodes.as_mut_ptr().add(idx_usize);
        std::ptr::addr_of_mut!((*p).data).write(BatchNodeData::HtmlElement { local, attrs });
        std::ptr::addr_of_mut!((*p).parent).write(cur_parent);
        std::ptr::addr_of_mut!((*p).first_child).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).last_child).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).prev_sibling).write(prev_sibling);
        std::ptr::addr_of_mut!((*p).next_sibling).write(NONE_IDX);
        std::ptr::addr_of_mut!((*p).child_count).write(0);
        nodes.set_len(idx_usize + 1);
    }
    idx
}

#[inline(always)]
fn push_batch_node(
    nodes: &mut Vec<BatchNode>,
    data: BatchNodeData,
    cur_parent: u32,
    cur_first_child: &mut u32,
    cur_last_child: &mut u32,
    cur_child_count: &mut u32,
) -> u32 {
    let (idx, prev_sibling) =
        push_batch_node_slot(nodes, cur_first_child, cur_last_child, cur_child_count);
    let idx_usize = idx as usize;
    // SAFETY: `idx_usize < nodes.capacity()` after `push_batch_node_slot`.
    unsafe {
        nodes.as_mut_ptr().add(idx_usize).write(BatchNode {
            data,
            parent: cur_parent,
            first_child: NONE_IDX,
            last_child: NONE_IDX,
            prev_sibling,
            next_sibling: NONE_IDX,
            child_count: 0,
        });
        nodes.set_len(idx_usize + 1);
    }
    idx
}

#[inline(always)]
fn with_fast_scratch<R>(
    scratch_cell: Option<&RefCell<FastParseScratch>>,
    f: impl FnOnce(&mut FastParseScratch) -> R,
) -> R {
    if let Some(cell) = scratch_cell
        && let Ok(mut guard) = cell.try_borrow_mut()
    {
        let res = f(&mut guard);
        guard.reset();
        return res;
    }
    let mut local = FastParseScratch::new();
    f(&mut local)
}

/// Core single-pass parser writing into flat reusable `FastParseScratch` nodes
/// (zero intermediate `DomTree`, zero `NodeData` cloning, zero rollback tombstones).
fn parse_into_scratch(scratch: &mut FastParseScratch, html: &str) -> Option<FastParseStats> {
    if html.len() > (u32::MAX as usize) {
        return None;
    }
    if !contains_amp_cr_or_nul_fast(html.as_bytes()) {
        parse_into_scratch_fast(scratch, html)
    } else {
        parse_into_scratch_slow(scratch, html)
    }
}

#[inline(never)]
fn parse_into_scratch_fast(scratch: &mut FastParseScratch, html: &str) -> Option<FastParseStats> {
    parse_into_scratch_inner::<true>(scratch, html)
}

#[cold]
#[inline(never)]
fn parse_into_scratch_slow(scratch: &mut FastParseScratch, html: &str) -> Option<FastParseStats> {
    parse_into_scratch_inner::<false>(scratch, html)
}

#[inline(always)]
fn parse_into_scratch_inner<const NO_SPECIAL: bool>(
    scratch: &mut FastParseScratch,
    html: &str,
) -> Option<FastParseStats> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    scratch.pool.recycle_batch_nodes(&mut scratch.nodes);
    scratch.attrs_buf.clear();
    let est = (len / 12).clamp(8, 16384);
    if scratch.nodes.capacity() < est {
        scratch.nodes.reserve(est);
    }
    let mut open_stack = [const { MaybeUninit::<OpenEntry>::uninit() }; MAX_NESTING_DEPTH];
    let mut open_len: usize = 0;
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
    let mut open_form: u32 = 0;
    let mut active_conflicts: u8 = 0;
    let scanner = HoistedByteScanner::new();
    let mut table_ctx: u8 = TABLE_CTX_NONE;
    let mut svg_depth: u32 = 0;

    while pos < len {
        if bytes[pos] != b'<' {
            let start = pos;
            let contents = if NO_SPECIAL {
                pos = find_stop_swar2_neon::<b'<'>(bytes, pos, scanner);
                if table_ctx != TABLE_CTX_NONE && !bytes[start..pos].iter().all(|&b| is_ascii_ws(b))
                {
                    return None;
                }
                scratch.pool.alloc_str(ascii_bounded_str(html, start, pos))
            } else {
                let hit = scanner.find_special_lt(bytes, pos);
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
                if table_ctx != TABLE_CTX_NONE && !bytes[start..pos].iter().all(|&b| is_ascii_ws(b))
                {
                    return None;
                }
                let text_raw = ascii_bounded_str(html, start, pos);
                if has_special {
                    decode_html_text_known_special(text_raw)?
                } else {
                    scratch.pool.alloc_str(text_raw)
                }
            };
            push_batch_text(
                &mut scratch.nodes,
                contents,
                cur_parent,
                &mut cur_first_child,
                &mut cur_last_child,
                &mut cur_child_count,
            );
            if pos >= len {
                break;
            }
            debug_assert_eq!(bytes[pos], b'<');
        }

        // bytes[pos] == b'<'
        let after_lt = pos + 1;
        if after_lt >= len {
            return None;
        }
        let b1 = bytes[after_lt];
        if b1 == b'!' {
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
            let contents = scratch
                .pool
                .alloc_str(ascii_bounded_str(html, body_start, end));
            push_batch_node(
                &mut scratch.nodes,
                BatchNodeData::Comment(contents),
                cur_parent,
                &mut cur_first_child,
                &mut cur_last_child,
                &mut cur_child_count,
            );
            pos = end + 3;
            continue;
        }
        if b1 == b'?' {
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
                &mut cur_first_child,
                &mut cur_last_child,
                &mut cur_child_count,
            );
            pos = end + 1;
            continue;
        }

        // End tag: `</tagName>`
        if b1 == b'/' {
            let start = after_lt + 1;
            if open_len == 0 {
                return None;
            }
            // SAFETY: `open_len > 0` and all entries in `0..open_len` are initialized.
            let top = unsafe { *open_stack.get_unchecked(open_len - 1).assume_init_ref() };
            let next_pos = if (top.close_word != 0
                && start + 8 <= len
                && (read_u64_le_at(bytes, start)
                    & unsafe { *CLOSE_MASKS.get_unchecked((top.len as usize) & 7) })
                    == top.close_word)
                || (!top.is_upper()
                    && start + (top.len as usize) < len
                    && bytes[start + (top.len as usize)] == b'>'
                    && &bytes[start..start + (top.len as usize)] == top.raw(bytes))
            {
                start + (top.len as usize) + 1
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
                if !top.eq_lower(bytes, close_bytes) {
                    return None;
                }
                i + 1
            };
            open_len -= 1;
            if cur_child_count != 0
                && let Some(p) = scratch.nodes.get_mut(top.node_idx as usize)
            {
                p.first_child = cur_first_child;
                p.last_child = cur_last_child;
                p.child_count = cur_child_count;
            }
            cur_parent = if open_len > 0 {
                // SAFETY: `open_len - 1` is initialized.
                unsafe { open_stack.get_unchecked(open_len - 1).assume_init_ref() }.node_idx
            } else {
                NONE_IDX
            };
            cur_first_child = top.parent_first_child;
            cur_last_child = top.parent_last_child;
            cur_child_count = top.parent_child_count;
            table_ctx = top.saved_table_ctx();
            if top.is_svg_root() {
                svg_depth = svg_depth.saturating_sub(1);
            }
            let open_flags = u16::from(top.flags);
            if (open_flags
                & (TAG_FLAG_P
                    | TAG_FLAG_A
                    | TAG_FLAG_BTN
                    | TAG_FLAG_HEADING
                    | TAG_FLAG_LI
                    | TAG_FLAG_DD_DT
                    | TAG_FLAG_FORM))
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
                } else if (open_flags & TAG_FLAG_FORM) != 0 {
                    open_form = open_form.saturating_sub(1);
                    if open_form == 0 {
                        active_conflicts &= !(TAG_FLAG_FORM as u8);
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

        // Dedicated straight-line fast path for hot lowercase HTML start tags
        // (`li`, `div`, `input`, `label`, `button`, `span`, `a`, `p`, `ul`):
        // avoids merging 11 runtime values with SVG/table/uppercase cold paths.
        if svg_depth == 0
            && table_ctx == TABLE_CTX_NONE
            && start + 8 <= len
            && let Some((local_name, tag_flags, is_void, tlen, delim, cw)) =
                match_hot_start_tag(b1, read_u64_le_at(bytes, start))
        {
            if ((tag_flags as u8) & active_conflicts) != 0 {
                // SAFETY: `open_stack[..open_len]` are initialized `OpenEntry` values.
                let open_slice = unsafe {
                    std::slice::from_raw_parts(open_stack.as_ptr() as *const OpenEntry, open_len)
                };
                if has_implicit_close_conflict(
                    bytes,
                    open_slice,
                    tag_flags,
                    open_p,
                    open_a,
                    open_btn,
                    open_heading,
                    open_form,
                ) {
                    return None;
                }
            }
            stats.html_flags |= HTML_HAS_ANY_TAG;
            let is_input_tag = (tag_flags & TAG_FLAG_INPUT) != 0;
            if is_input_tag {
                stats.html_flags |= HTML_HAS_INPUT;
            }
            let mut i = start + tlen;
            let (attrs, self_closing) = if delim == b'>' {
                i += 1;
                (Vec::new(), false)
            } else {
                i += 1; // `match_hot_start_tag` only returns `b' '` or `b'>'`.
                let (v, next_i, sc) = parse_tag_attrs_masked::<NO_SPECIAL, false>(
                    html,
                    bytes,
                    i,
                    is_input_tag,
                    scanner,
                    &mut scratch.pool,
                    &mut stats,
                    &mut name_buf,
                    &mut scratch.attrs_buf,
                    &scratch.atom_data_id,
                    &scratch.atom_data_priority,
                    &scratch.atom_focusable,
                )?;
                i = next_i;
                (v, sc)
            };
            if self_closing && !is_void {
                return None;
            }
            let elem_idx = push_batch_html_elem(
                &mut scratch.nodes,
                local_name,
                attrs,
                cur_parent,
                &mut cur_first_child,
                &mut cur_last_child,
                &mut cur_child_count,
            );
            if !is_void {
                if open_len >= MAX_NESTING_DEPTH {
                    return None;
                }
                // Short-circuit 1: immediate empty element (`<button class="destroy"></button>`).
                if i + 10 <= len
                    && bytes[i] == b'<'
                    && bytes[i + 1] == b'/'
                    && (read_u64_le_at(bytes, i + 2) & unsafe { *CLOSE_MASKS.get_unchecked(tlen) })
                        == cw
                {
                    pos = i + 2 + tlen + 1;
                    continue;
                }
                // Short-circuit 2: single-text-child leaf element (`<label>Something to do</label>`,
                // `<a>All</a>`, `<p>hi</p>`), OR container followed by leading text (zero wasted scan).
                let mut lead_text: Option<(usize, usize)> = None;
                if i < len && bytes[i] != b'<' {
                    let hit = if NO_SPECIAL {
                        find_stop_swar2_neon::<b'<'>(bytes, i, scanner)
                    } else {
                        scanner.find_special_lt(bytes, i)
                    };
                    if NO_SPECIAL || (hit < len && bytes[hit] == b'<') {
                        if hit + 10 <= len
                            && bytes[hit + 1] == b'/'
                            && (read_u64_le_at(bytes, hit + 2)
                                & unsafe { *CLOSE_MASKS.get_unchecked(tlen) })
                                == cw
                        {
                            let contents = scratch.pool.alloc_str(ascii_bounded_str(html, i, hit));
                            push_batch_sole_text_child(&mut scratch.nodes, elem_idx, contents);
                            pos = hit + 2 + tlen + 1;
                            continue;
                        }
                        lead_text = Some((i, hit));
                    }
                }
                if (tag_flags & (TAG_FLAG_P | TAG_FLAG_A | TAG_FLAG_BTN | TAG_FLAG_LI)) != 0 {
                    if (tag_flags & TAG_FLAG_LI) != 0 {
                        open_li += 1;
                        active_conflicts |= TAG_FLAG_LI as u8;
                    } else if (tag_flags & TAG_FLAG_BTN) != 0 {
                        open_btn += 1;
                        active_conflicts |= TAG_FLAG_BTN as u8;
                    } else if (tag_flags & TAG_FLAG_P) != 0 {
                        open_p += 1;
                        active_conflicts |= TAG_FLAG_CLOSES_P as u8;
                    } else {
                        open_a += 1;
                        active_conflicts |= TAG_FLAG_A as u8;
                    }
                }
                // SAFETY: `open_len < MAX_NESTING_DEPTH`.
                unsafe {
                    open_stack.get_unchecked_mut(open_len).write(OpenEntry {
                        node_idx: elem_idx,
                        start: start as u32,
                        parent_first_child: cur_first_child,
                        parent_last_child: cur_last_child,
                        parent_child_count: cur_child_count,
                        len: tlen as u8,
                        flags: tag_flags as u8,
                        meta: 0,
                        close_word: cw,
                    });
                }
                open_len += 1;
                cur_parent = elem_idx;
                if let Some((t_start, t_end)) = lead_text {
                    let contents = scratch
                        .pool
                        .alloc_str(ascii_bounded_str(html, t_start, t_end));
                    let tidx = push_batch_first_text_child(&mut scratch.nodes, elem_idx, contents);
                    cur_first_child = tidx;
                    cur_last_child = tidx;
                    cur_child_count = 1;
                    pos = t_end;
                    continue;
                }
                cur_first_child = NONE_IDX;
                cur_last_child = NONE_IDX;
                cur_child_count = 0;
            }
            pos = i;
            continue;
        }

        // General start tag path (non-hot HTML tags, uppercase, custom elements, SVG, tables).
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
        let (local_name, tag_flags, is_void, in_svg, is_svg_root, next_table_ctx) = if svg_depth > 0
        {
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
            let next_tctx = if table_ctx != TABLE_CTX_NONE {
                match (table_ctx, cls) {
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
            if ((tflags as u8) & active_conflicts) != 0 {
                // SAFETY: `open_stack[..open_len]` are initialized `OpenEntry` values.
                let open_slice = unsafe {
                    std::slice::from_raw_parts(open_stack.as_ptr() as *const OpenEntry, open_len)
                };
                if has_implicit_close_conflict(
                    bytes,
                    open_slice,
                    tflags,
                    open_p,
                    open_a,
                    open_btn,
                    open_heading,
                    open_form,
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
                    scanner,
                    &mut scratch.pool,
                    &mut stats,
                    &mut name_buf,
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
                    scanner,
                    &mut scratch.pool,
                    &mut stats,
                    &mut name_buf,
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
        if push_open && open_len >= MAX_NESTING_DEPTH {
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
            cur_parent,
            &mut cur_first_child,
            &mut cur_last_child,
            &mut cur_child_count,
        );
        if push_open {
            if precomputed_cw != 0
                && i + 10 <= len
                && bytes[i] == b'<'
                && bytes[i + 1] == b'/'
                && (read_u64_le_at(bytes, i + 2) & unsafe { *CLOSE_MASKS.get_unchecked(tlen & 7) })
                    == precomputed_cw
            {
                pos = i + 2 + tlen + 1;
                continue;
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
                } else if (tag_flags & TAG_FLAG_FORM) != 0 {
                    open_form += 1;
                    active_conflicts |= TAG_FLAG_FORM as u8;
                } else {
                    open_dd_dt += 1;
                    active_conflicts |= TAG_FLAG_DD_DT as u8;
                }
            }
            if is_svg_root {
                svg_depth += 1;
            }
            let meta = (u8::from(has_upper) * OPEN_META_UPPER)
                | (u8::from(is_svg_root) * OPEN_META_SVG_ROOT)
                | (table_ctx << OPEN_META_TABLE_SHIFT);
            // SAFETY: `open_len < MAX_NESTING_DEPTH`.
            unsafe {
                open_stack.get_unchecked_mut(open_len).write(OpenEntry {
                    node_idx: elem_idx,
                    start: start as u32,
                    parent_first_child: cur_first_child,
                    parent_last_child: cur_last_child,
                    parent_child_count: cur_child_count,
                    len: tlen as u8,
                    flags: tag_flags as u8,
                    meta,
                    close_word: precomputed_cw,
                });
            }
            open_len += 1;
            cur_parent = elem_idx;
            cur_first_child = NONE_IDX;
            cur_last_child = NONE_IDX;
            cur_child_count = 0;
            table_ctx = next_table_ctx;
        }
        pos = i;
    }

    if open_len != 0 {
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
fn attach_top_roots(
    dom: &DomTree,
    target: NodeId,
    roots: &[NodeId],
    detach_existing: bool,
    skip_fast_replace: bool,
) {
    if !skip_fast_replace {
        let can_replace = detach_existing
            || dom
                .with_node(target, |n| n.first_child.is_none())
                .unwrap_or(false);
        if can_replace && dom.replace_children_fast(target, roots).is_some() {
            dom.mark_style_dirty(target, true);
            dom.mark_layout_dirty(target);
            return;
        }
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

#[inline]
pub(crate) fn is_safe_fast_context_node(node: &diting_dom::tree::Node) -> bool {
    match &node.data {
        NodeData::Element { name, .. } => {
            &*name.ns == HTML_NS_STR && is_safe_context_tag(name.local.as_str())
        }
        NodeData::DocumentFragment => true,
        _ => false,
    }
}

/// Fast single-pass HTML fragment parser & optional combined child replacement
/// into `target` in `dom`, accepting an optional pre-scanned `(old_inline_styles,
/// old_stylesheet_elems, old_has_id)` summary from `mutate_html.rs` so the fused
/// single-borrow replacement skips scanning both old and new subtrees.
pub(crate) fn try_fast_replace_fragment_into_with_old_summary(
    scratch_cell: Option<&RefCell<FastParseScratch>>,
    dom: &DomTree,
    target: NodeId,
    html: &str,
    detach_existing: bool,
    old_style_summary: Option<(usize, usize, bool)>,
    ctx_verified_safe: bool,
) -> Option<FastParseStats> {
    if !ctx_verified_safe {
        if dom.is_xml_document() {
            return None;
        }
        let ok_ctx = dom
            .with_node(target, is_safe_fast_context_node)
            .unwrap_or(false);
        if !ok_ctx {
            return None;
        }
    }
    if html.is_empty() {
        if detach_existing {
            let mut empty_nodes = Vec::new();
            let mut empty_ids = Vec::new();
            let mut empty_roots = Vec::new();
            if !dom.materialize_and_replace_children_fast(
                target,
                &mut empty_nodes,
                &mut empty_ids,
                &mut empty_roots,
                0,
                false,
                false,
                true,
                old_style_summary,
            ) {
                attach_top_roots(dom, target, &[], true, false);
            }
        }
        return Some(FastParseStats::default());
    }
    let bytes = html.as_bytes();
    // Ultra-fast plain text fast path (no tags, entities, CR, or NUL).
    if bytes[0] != b'<' && find_special_lemire(bytes, 0, b'<') >= bytes.len() {
        let tid = dom.new_node(NodeData::Text {
            contents: copy_str_fast(html),
        });
        attach_top_roots(dom, target, &[tid], detach_existing, false);
        return Some(FastParseStats::default());
    }

    with_fast_scratch(scratch_cell, |scratch| {
        scratch.pool.take_from_dom(dom);
        let parsed = parse_into_scratch(scratch, html);
        let Some(stats) = parsed else {
            scratch.pool.recycle_batch_nodes(&mut scratch.nodes);
            scratch.pool.return_to_dom(dom);
            return None;
        };
        let new_has_named_doc_item =
            stats.has_named_attr && ((stats.html_flags & HTML_HAS_IMG) != 0 || stats.has_form_tag);
        let has_style_elem = (stats.html_flags & HTML_HAS_STYLE) != 0;
        if has_style_elem
            || !dom.materialize_and_replace_children_fast(
                target,
                &mut scratch.nodes,
                &mut scratch.ids,
                &mut scratch.top_roots,
                stats.inline_style_count,
                stats.has_id_attr,
                new_has_named_doc_item,
                detach_existing,
                old_style_summary,
            )
        {
            materialize_parsed_into_dom(dom, scratch);
            attach_top_roots(
                dom,
                target,
                &scratch.top_roots,
                detach_existing,
                has_style_elem,
            );
        }
        scratch.pool.return_to_dom(dom);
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
    try_fast_replace_fragment_into_with_old_summary(
        None,
        dom,
        target,
        html,
        detach_existing,
        None,
        false,
    )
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
    scratch_cell: Option<&RefCell<FastParseScratch>>,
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

    with_fast_scratch(scratch_cell, |scratch| {
        scratch.pool.take_from_dom(dom);
        let stats = if !rest.is_empty() {
            let Some(st) = parse_into_scratch(scratch, rest) else {
                scratch.pool.recycle_batch_nodes(&mut scratch.nodes);
                scratch.pool.return_to_dom(dom);
                return None;
            };
            st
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
        let has_style_elem = (stats.html_flags & HTML_HAS_STYLE) != 0;
        if !scratch.nodes.is_empty()
            && (has_style_elem
                || !dom.materialize_and_replace_children_fast(
                    body,
                    &mut scratch.nodes,
                    &mut scratch.ids,
                    &mut scratch.top_roots,
                    stats.inline_style_count,
                    stats.has_id_attr,
                    stats.has_named_attr
                        && ((stats.html_flags & HTML_HAS_IMG) != 0 || stats.has_form_tag),
                    false,
                    Some((0, 0, false)),
                ))
        {
            materialize_parsed_into_dom(dom, scratch);
            attach_top_roots(dom, body, &scratch.top_roots, false, has_style_elem);
        }
        scratch.pool.return_to_dom(dom);
        dom.append_child(target, head);
        dom.append_child(target, body);
        Some(DomDetachedHtmlResult {
            dt,
            quirks,
            detached,
            has_details: (stats.html_flags & HTML_HAS_DETAILS) != 0,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom_wrapper::{HTML_HAS_RADIO_INPUT, HTML_HAS_STYLE_ATTR};
    use diting_dom::diting_html5ever::{QualName, ns};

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
                if name.ns != ns!(html) {
                    out.push('{');
                    out.push_str(&name.ns);
                    out.push('}');
                }
                out.push_str(name.local.as_str());
                for a in attrs {
                    out.push(' ');
                    if let Some(ref p) = a.name.prefix {
                        out.push_str(p);
                        out.push(':');
                    }
                    if !a.name.ns.is_empty() {
                        out.push('{');
                        out.push_str(&a.name.ns);
                        out.push('}');
                    }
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
            "<table>text</table>",
            "<table><thead><tr><td>a</td></tr></thead>x</table>",
            "<svg><div>breakout</div></svg>",
            "<svg><foreignObject><div>x</div></foreignObject></svg>",
            "<svg><script>1</script></svg>",
            "<svg><a xlink:href=\"#\"></a></svg>",
            "<svg><feGaussianBlur stdDeviation=\"2\"/></svg>",
            "<svg><path markerWidth=\"4\"/></svg>",
            "<template><div>x</div></template>",
            "<form><form><input></form></form>",
            "<p><form><input></form></p>",
            "<p><table><tbody><tr><td>x</td></tr></tbody></table></p>",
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
            "<svg><div>breakout</div></svg>",
        ] {
            assert_template_fragment_parity(fallback_tpl, false);
        }
    }

    #[test]
    fn fast_fragment_svg_table_form_and_complex_dom_parity() {
        for ok_html in [
            r#"<form class="s"><input type="search" name="q" value=""><button type="reset">x</button></form>"#,
            r#"<form name="f1"><div class="wrap"><input type="text"></div></form>"#,
            r#"<table role="presentation"><thead><tr role="row"><th scope="col"><abbr title="Sun">S</abbr></th></tr></thead><tbody><tr><td><span>1</span></td></tr></tbody></table>"#,
            r#"<table><tbody><tr><td><table><tbody><tr><td>nested</td></tr></tbody></table></td></tr></tbody></table>"#,
            r#"<table>  <thead>  <tr>  <th>a</th>  </tr>  </thead>  <tbody>  <tr>  <td>b</td>  </tr>  </tbody>  </table>"#,
            r#"<svg><rect/></svg>"#,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="18" height="18" viewBox="0 0 18 18" preserveAspectRatio="xMidYMid meet" focusable="false" aria-hidden="true"><defs><style>.fill{fill:#464646}</style></defs><path d="M1 1.5v14Z" style="fill:#464646"></path><rect width="5" height="2" x="9" y="5" rx="0.25" /><clipPath id="cp"><circle cx="5" cy="5" r="4"/></clipPath><linearGradient id="lg"><stop offset="0" stop-color="#fff"/></linearGradient></svg>"##,
            r#"<svg/>"#,
            r#"<p><svg width="8" height="8"><path d="M0 0h8v8H0z"></path></svg>ok</p>"#,
            // Wide element (> 8 attrs) exercising SmallAttrs spill path + parity.
            r#"<td a1="1" a2="2" a3="3" a4="4" a5="5" a6="6" a7="7" a8="8" a9="9" a10="10">x</td>"#,
        ] {
            // Skip bare `<td>` which is rejected; test it inside table below.
            if ok_html.starts_with("<td ") {
                let wrapped = format!("<table><tbody><tr>{ok_html}</tr></tbody></table>");
                assert_fragment_parity(&wrapped, true);
            } else {
                assert_fragment_parity(ok_html, true);
            }
        }
        // Wide element with duplicate attr after spill (> 8 attrs) must roll back cleanly.
        assert_fragment_parity(
            r#"<div a1="1" a2="2" a3="3" a4="4" a5="5" a6="6" a7="7" a8="8" a9="9" a3="dup"></div>"#,
            false,
        );

        // Verify SVG `<style>` sets `HTML_HAS_STYLE` and bumps `within_stylesheet_epoch`.
        let dom = DomTree::new();
        let body = dom.new_plain_html_element(local_name!("body"), false);
        let ss0 = dom.within_stylesheet_epoch();
        let st = try_fast_replace_fragment_into(
            &dom,
            body,
            r#"<div class="main"><svg xmlns="http://www.w3.org/2000/svg"><defs><style>.a{fill:red}</style></defs><path d="M0 0"></path></svg></div>"#,
            false,
        )
        .expect("SVG with <style> hits fast path");
        assert_ne!(st.html_flags & HTML_HAS_STYLE, 0);
        assert!(
            dom.within_stylesheet_epoch() > ss0,
            "SVG <style> must bump within_stylesheet_epoch"
        );

        // Verify real Speedometer 3.1 Complex-DOM 702 KB `<body>` parity against html5ever
        // when present in the local benchmark workspace.
        for path in [
            "/Users/sophiehe/.gemini/antigravity-cli/brain/e8815681-9feb-4214-8981-e033ad3a1ea1/scratch/Speedometer/resources/todomvc/architecture-examples/lit-complex/dist/index.html",
            "/Users/sophiehe/.gemini/antigravity-cli/brain/e8815681-9feb-4214-8981-e033ad3a1ea1/scratch/Speedometer/resources/todomvc/architecture-examples/react-complex/dist/index.html",
        ] {
            let Ok(full) = std::fs::read_to_string(path) else {
                continue;
            };
            let Some(b_start) = full.find("<body>") else {
                continue;
            };
            let Some(b_end) = full.rfind("</body>") else {
                continue;
            };
            let body_html = &full[b_start + 6..b_end];

            let fast_dom = DomTree::new();
            let fast_body = fast_dom.new_plain_html_element(local_name!("body"), false);
            let t0 = std::time::Instant::now();
            let st = try_fast_replace_fragment_into(&fast_dom, fast_body, body_html, false);
            let fast_us = t0.elapsed().as_micros();
            assert!(st.is_some(), "Complex-DOM body must hit fast path: {path}");
            let st = st.unwrap();
            assert_ne!(st.html_flags & HTML_HAS_STYLE, 0);
            assert!(st.has_form_tag);

            let ref_dom = DomTree::new();
            let ref_body = ref_dom.new_plain_html_element(local_name!("body"), false);
            let t1 = std::time::Instant::now();
            let ctx = QualName::new(None, ns!(html), local_name!("body"));
            let parsed = diting_dom::parse_fragment_without_dsd_with_context(body_html, ctx);
            ref_dom.import_children_from(ref_body, &parsed, parsed.fragment_root());
            let ref_us = t1.elapsed().as_micros();
            eprintln!("Complex-DOM ({path}): fast={fast_us}us vs html5ever={ref_us}us");

            assert_eq!(
                serialize_children(&fast_dom, fast_body),
                serialize_children(&ref_dom, ref_body),
                "702KB Complex-DOM body must match html5ever byte-for-byte: {path}"
            );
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
            let res = try_fast_parse_detached_html(None, &dom, root, html, Vec::new());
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

    #[test]
    fn fast_parse_todomvc_jquery_100_items_parity_and_timing() {
        let mut html = String::with_capacity(28_000);
        for i in 0..100 {
            let cls = if i % 2 == 0 { "completed" } else { "" };
            let chk = if i % 2 == 0 { "checked" } else { "" };
            html.push_str(&format!(
                "\n<li class=\"{cls}\" data-id=\"id-{i}\">\n\t<div class=\"view\">\n\t\t<input class=\"toggle\" type=\"checkbox\" {chk}>\n\t\t<label>Something to do {i}</label>\n\t\t<button class=\"destroy\"></button>\n\t</div>\n\t<input class=\"edit\" value=\"Something to do {i}\">\n</li>\n"
            ));
        }
        assert_fragment_parity(&html, true);
        let mut scratch = FastParseScratch::new();
        // Warm up scratch buffers.
        assert!(parse_into_scratch(&mut scratch, &html).is_some());
        let iters = 200u32;
        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            assert!(parse_into_scratch(&mut scratch, &html).is_some());
        }
        let per_iter_us = t0.elapsed().as_micros() as f64 / f64::from(iters);
        eprintln!(
            "TodoMVC-jQuery 100-item parse_into_scratch ({} bytes, {} nodes): {per_iter_us:.1} us/iter",
            html.len(),
            scratch.nodes.len()
        );

        // Exact Speedometer 3.1 TodoMVC-jQuery Handlebars template (data-priority,
        // leading space in " completed", trailing space before `>` on uncompleted input,
        // 12-20 space indentation).
        let mut real_html = String::with_capacity(40_000);
        for i in 0..100 {
            let cls = if i % 2 == 0 { " completed" } else { "" };
            let chk = if i % 2 == 0 { "checked" } else { "" };
            let prio = i % 3;
            real_html.push_str(&format!(
                "\n            <li class=\"{cls}\" data-id=\"da727230-2bc8-4f73-b0df-bfe6697a07{i:02}\" data-priority=\"{prio}\">\n                <div class=\"view\">\n                    <input class=\"toggle\" type=\"checkbox\" {chk}>\n                    <label>Something to do {i}</label>\n                    <button class=\"destroy\"></button>\n                </div>\n                <input class=\"edit\" value=\"Something to do {i}\">\n            </li>"
            ));
        }
        assert_fragment_parity(&real_html, true);
        assert!(parse_into_scratch(&mut scratch, &real_html).is_some());
        let t1 = std::time::Instant::now();
        for _ in 0..iters {
            assert!(parse_into_scratch(&mut scratch, &real_html).is_some());
        }
        let real_us = t1.elapsed().as_micros() as f64 / f64::from(iters);
        eprintln!(
            "Speedometer 3.1 EXACT TodoMVC-jQuery 100-item ({} bytes, {} nodes): {real_us:.1} us/iter",
            real_html.len(),
            scratch.nodes.len()
        );
    }

    #[test]
    fn wave20b_todomvc_jquery_seen_mask_fast_parse_parity() {
        let mut real_html = String::with_capacity(40_000);
        for i in 0..100 {
            let cls = if i % 2 == 0 { " completed" } else { "" };
            let chk = if i % 2 == 0 { "checked" } else { "" };
            let prio = i % 3;
            real_html.push_str(&format!(
                "\n            <li class=\"{cls}\" data-id=\"da727230-2bc8-4f73-b0df-bfe6697a07{i:02}\" data-priority=\"{prio}\">\n                <div class=\"view\">\n                    <input class=\"toggle\" type=\"checkbox\" {chk}>\n                    <label>Something to do {i}</label>\n                    <button class=\"destroy\"></button>\n                </div>\n                <input class=\"edit\" value=\"Something to do {i}\">\n            </li>"
            ));
        }

        // Duplicate hot/cold attribute rejection via `seen_mask` + `HAS_COLD_ATTR`.
        assert_fragment_parity(r#"<div class="a" class="b"></div>"#, false);
        assert_fragment_parity(r#"<div class='a' class="b"></div>"#, false);
        assert_fragment_parity(r#"<div class="a" CLASS="b"></div>"#, false);
        assert_fragment_parity(r#"<input type="checkbox" checked checked>"#, false);

        // Steady-state 100-item replace + bulk-free cycles hit masked fast path.
        let dom =
            diting_dom::parse_html("<!doctype html><html><body><ul id='u'></ul></body></html>");
        let u = dom.get_element_by_id("u").unwrap();
        let scratch = RefCell::new(FastParseScratch::new());
        let mut last_roots: Vec<NodeId> = Vec::new();
        for iter in 0..6 {
            let stats = try_fast_replace_fragment_into_with_old_summary(
                Some(&scratch),
                &dom,
                u,
                &real_html,
                iter > 0,
                Some((0, 0, true)),
                true,
            )
            .expect("100-item TodoMVC HTML must hit masked fast path");
            assert_eq!(stats.html_flags, HTML_HAS_ANY_TAG | HTML_HAS_INPUT);
            if !last_roots.is_empty() {
                dom.free_detached_subtrees_bulk(&last_roots);
            }
            last_roots = dom.children(u);
        }

        // Exact DOM parity against html5ever after 6 churn iterations.
        let ref_dom = diting_dom::parse_html(&format!(
            "<!doctype html><html><body><ul id='u'>{real_html}</ul></body></html>"
        ));
        let u_ref = ref_dom.get_element_by_id("u").unwrap();
        assert_eq!(dom.inner_html(u), ref_dom.inner_html(u_ref));
    }

    #[test]
    fn wave23b_extended_hot_attrs_and_pooled_replace_bulk_free_cycle() {
        for ok in [
            r#"<input class="new-todo" placeholder="What needs to be done?" disabled>"#,
            r#"<input disabled class="x" placeholder="hi">"#,
            r#"<input disabled >"#,
            r#"<div role="listitem" slot="body"><span>ok</span></div>"#,
            r#"<button role="button" disabled></button>"#,
            r#"<input disabled="disabled" placeholder="p">"#,
        ] {
            assert_fragment_parity(ok, true);
        }
        for dup in [
            r#"<input placeholder="a" placeholder="b">"#,
            r#"<input disabled disabled>"#,
            r#"<div role="a" role="b"></div>"#,
            r#"<div slot="a" slot="b"></div>"#,
        ] {
            assert_fragment_parity(dup, false);
        }

        // End-to-end pooled innerHTML replace + bulk_free cycle (mimics TodoMVC-jQuery).
        let mut real_html = String::with_capacity(42_000);
        for i in 0..100 {
            let cls = if i % 2 == 0 { " completed" } else { "" };
            let chk = if i % 2 == 0 { "checked" } else { "" };
            let prio = i % 3;
            real_html.push_str(&format!(
                "\n            <li class=\"{cls}\" data-id=\"da727230-2bc8-4f73-b0df-bfe6697a07{i:02}\" data-priority=\"{prio}\">\n                <div class=\"view\">\n                    <input class=\"toggle\" type=\"checkbox\" {chk}>\n                    <label>Something to do {i}</label>\n                    <button class=\"destroy\"></button>\n                </div>\n                <input class=\"edit\" value=\"Something to do {i}\">\n            </li>"
            ));
        }
        let dom =
            diting_dom::parse_html("<!doctype html><html><body><ul id='u'></ul></body></html>");
        let u = dom.get_element_by_id("u").unwrap();
        let scratch = RefCell::new(FastParseScratch::new());
        let mut last_roots: Vec<NodeId> = Vec::new();
        // Warmup 2 iterations so pool reaches steady state.
        for iter in 0..2 {
            assert!(
                try_fast_replace_fragment_into_with_old_summary(
                    Some(&scratch),
                    &dom,
                    u,
                    &real_html,
                    iter > 0,
                    Some((0, 0, false)),
                    true,
                )
                .is_some()
            );
            if !last_roots.is_empty() {
                dom.free_detached_subtrees_bulk(&last_roots);
            }
            last_roots = dom.children(u);
        }
        let iters = 100u32;
        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            assert!(
                try_fast_replace_fragment_into_with_old_summary(
                    Some(&scratch),
                    &dom,
                    u,
                    &real_html,
                    true,
                    Some((0, 0, false)),
                    true,
                )
                .is_some()
            );
            dom.free_detached_subtrees_bulk(&last_roots);
            last_roots = dom.children(u);
        }
        let per_cycle_us = t0.elapsed().as_micros() as f64 / f64::from(iters);
        eprintln!(
            "wave23b pooled 100-item parse+materialize+bulk_free cycle: {per_cycle_us:.1} us/iter"
        );
    }
}
