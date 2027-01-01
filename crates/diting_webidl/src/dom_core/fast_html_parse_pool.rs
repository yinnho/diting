//! Fast HTML/SVG attribute parser with 1-bit `seen_mask` duplicate detection
//! across the 15 hot HTML attributes (`class`, `type`, `value`, `data-id`,
//! `data-priority`, `href`, `id`, `style`, `name`, `for`, `checked`,
//! `placeholder`, `disabled`, `role`, `slot`), bounded `String`/`Vec<Attribute>`
//! buffer recycling (`ParseBufPool`), and Apple-Silicon-tuned 2-word SWAR +
//! NEON scanners.

use std::mem::MaybeUninit;

use diting_dom::DomTree;
use diting_dom::diting_html5ever::{LocalName, QualName, local_name, ns};
use diting_dom::tree::{
    Attribute, BatchNode, BatchNodeData, POOL_ATTRS2_CAP, POOL_ATTRS3_CAP, POOL_STR32_CAP,
    POOL_STR64_CAP,
};

use super::super::fast_html_tables::{
    copy_str_fast, decode_html_text_known_special, find_byte_fast, find_stop_or_nul,
};
use super::attrs::{AttrStep, pack_le, parse_one_attr, parse_remaining_attrs, read_u64_le_at};
use super::simd::{HoistedByteScanner, find_special_lemire};
use super::{FastParseStats, ascii_bounded_str, is_ascii_ws};
use crate::dom_wrapper::{HTML_HAS_RADIO_INPUT, HTML_HAS_STYLE_ATTR};

#[cfg(test)]
thread_local! {
    static TEST_COLD_STR_ALLOCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TEST_COLD_ATTRS_ALLOCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_cold_alloc_counts() {
    TEST_COLD_STR_ALLOCS.with(|c| c.set(0));
    TEST_COLD_ATTRS_ALLOCS.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn cold_alloc_counts() -> (usize, usize) {
    (
        TEST_COLD_STR_ALLOCS.with(|c| c.get()),
        TEST_COLD_ATTRS_ALLOCS.with(|c| c.get()),
    )
}

/// Short inline memcpy for `1 <= len <= 32` avoiding external `_platform_memmove`
/// dylib calls.
#[inline(always)]
unsafe fn copy_short_le32(src: *const u8, dst: *mut u8, len: usize) {
    debug_assert!(len > 0 && len <= 32);
    unsafe {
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
    }
}

/// Short inline memcpy for `33 <= len <= 64` avoiding external
/// `_platform_memmove` dylib calls (e.g. 36-byte TodoMVC UUID `data-id`).
#[inline(always)]
unsafe fn copy_short_33_to_64(src: *const u8, dst: *mut u8, len: usize) {
    debug_assert!(len > 32 && len <= 64);
    unsafe {
        let a = std::ptr::read_unaligned(src as *const u128);
        let b = std::ptr::read_unaligned(src.add(16) as *const u128);
        let c = std::ptr::read_unaligned(src.add(len - 32) as *const u128);
        let d = std::ptr::read_unaligned(src.add(len - 16) as *const u128);
        std::ptr::write_unaligned(dst as *mut u128, a);
        std::ptr::write_unaligned(dst.add(16) as *mut u128, b);
        std::ptr::write_unaligned(dst.add(len - 32) as *mut u128, c);
        std::ptr::write_unaligned(dst.add(len - 16) as *mut u128, d);
    }
}

#[cold]
#[inline(never)]
fn alloc_str_cap_cold(s: &str, cap: usize) -> String {
    #[cfg(test)]
    TEST_COLD_STR_ALLOCS.with(|c| c.set(c.get() + 1));
    let len = s.len();
    debug_assert!(len > 0 && len <= cap);
    // SAFETY: `cap >= len > 0` and `cap <= isize::MAX`; bytes come from valid UTF-8 `&str`.
    unsafe {
        let layout = std::alloc::Layout::from_size_align_unchecked(cap, 1);
        let dst = std::alloc::alloc(layout);
        if dst.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        if len <= 32 {
            copy_short_le32(s.as_ptr(), dst, len);
        } else if len <= 64 {
            copy_short_33_to_64(s.as_ptr(), dst, len);
        } else {
            std::ptr::copy_nonoverlapping(s.as_ptr(), dst, len);
        }
        String::from_raw_parts(dst, len, cap)
    }
}

#[cold]
#[inline(never)]
fn alloc_attrs_vec_cold(cap: usize) -> Vec<Attribute> {
    #[cfg(test)]
    TEST_COLD_ATTRS_ALLOCS.with(|c| c.set(c.get() + 1));
    Vec::with_capacity(cap)
}

/// Scratch-local buffer pool swapped out of [`DomTree`] for the duration of a
/// single `fast_html_parse` pass and swapped back on exit (zero cross-call
/// retention on `FastParseScratch`).
#[derive(Default)]
pub(super) struct ParseBufPool {
    pub(super) str_32: Vec<String>,
    pub(super) str_64: Vec<String>,
    pub(super) attrs_2: Vec<Vec<Attribute>>,
    pub(super) attrs_3: Vec<Vec<Attribute>>,
}

impl ParseBufPool {
    #[inline]
    pub(super) fn take_from_dom(&mut self, dom: &DomTree) {
        dom.take_node_buf_pool(
            &mut self.str_32,
            &mut self.str_64,
            &mut self.attrs_2,
            &mut self.attrs_3,
        );
    }

    #[inline]
    pub(super) fn return_to_dom(&mut self, dom: &DomTree) {
        dom.return_node_buf_pool(
            &mut self.str_32,
            &mut self.str_64,
            &mut self.attrs_2,
            &mut self.attrs_3,
        );
    }

    #[inline(always)]
    pub(super) fn alloc_str(&mut self, s: &str) -> String {
        let len = s.len();
        if len == 0 {
            return String::new();
        }
        if len <= 32 {
            if let Some(mut buf) = self.str_32.pop() {
                debug_assert!(buf.capacity() >= 32 && buf.is_empty());
                // SAFETY: `buf.capacity() >= 32 >= len`; `s` is valid UTF-8.
                unsafe {
                    copy_short_le32(s.as_ptr(), buf.as_mut_ptr(), len);
                    buf.as_mut_vec().set_len(len);
                }
                return buf;
            }
            if let Some(mut buf) = self.str_64.pop() {
                debug_assert!(buf.capacity() >= 64 && buf.is_empty());
                // SAFETY: `buf.capacity() >= 64 >= 32 >= len`; `s` is valid UTF-8.
                unsafe {
                    copy_short_le32(s.as_ptr(), buf.as_mut_ptr(), len);
                    buf.as_mut_vec().set_len(len);
                }
                return buf;
            }
            return alloc_str_cap_cold(s, 32);
        }
        if len <= 64 {
            if let Some(mut buf) = self.str_64.pop() {
                debug_assert!(buf.capacity() >= 64 && buf.is_empty());
                // SAFETY: `buf.capacity() >= 64 >= len > 32`; `s` is valid UTF-8.
                unsafe {
                    copy_short_33_to_64(s.as_ptr(), buf.as_mut_ptr(), len);
                    buf.as_mut_vec().set_len(len);
                }
                return buf;
            }
            return alloc_str_cap_cold(s, 64);
        }
        copy_str_fast(s)
    }

    #[inline(always)]
    fn take_attrs_vec2(&mut self) -> Vec<Attribute> {
        if let Some(v) = self.attrs_2.pop() {
            debug_assert!(v.capacity() >= 2 && v.is_empty());
            v
        } else if let Some(v) = self.attrs_3.pop() {
            debug_assert!(v.capacity() >= 3 && v.is_empty());
            v
        } else {
            alloc_attrs_vec_cold(2)
        }
    }

    #[inline(always)]
    fn take_attrs_vec3(&mut self) -> Vec<Attribute> {
        if let Some(v) = self.attrs_3.pop() {
            debug_assert!(v.capacity() >= 3 && v.is_empty());
            v
        } else {
            alloc_attrs_vec_cold(3)
        }
    }

    #[inline(always)]
    pub(super) fn recycle_string(&mut self, mut s: String) {
        let cap = s.capacity();
        if cap >= 32 {
            if cap < 64 {
                if self.str_32.len() < POOL_STR32_CAP {
                    s.clear();
                    self.str_32.push(s);
                }
            } else if cap <= 128 && self.str_64.len() < POOL_STR64_CAP {
                s.clear();
                self.str_64.push(s);
            }
        }
    }

    #[inline]
    pub(super) fn recycle_batch_nodes(&mut self, nodes: &mut Vec<BatchNode>) {
        if nodes.is_empty() {
            return;
        }
        for node in nodes.drain(..) {
            match node.data {
                BatchNodeData::HtmlElement { mut attrs, .. }
                | BatchNodeData::SvgElement { mut attrs, .. } => {
                    let cap = attrs.capacity();
                    if cap != 0 {
                        for a in attrs.drain(..) {
                            self.recycle_string(a.value);
                        }
                        if cap == 2 {
                            if self.attrs_2.len() < POOL_ATTRS2_CAP {
                                self.attrs_2.push(attrs);
                            }
                        } else if (3..=8).contains(&cap) && self.attrs_3.len() < POOL_ATTRS3_CAP {
                            self.attrs_3.push(attrs);
                        }
                    }
                }
                BatchNodeData::Text(s) | BatchNodeData::Comment(s) => {
                    self.recycle_string(s);
                }
            }
        }
    }
}

/// 64-byte unrolled NEON pre-scan checking whether `bytes` contains `&`, `\r`,
/// or `\0` (4× throughput over 16-byte loop on 40 KB TodoMVC templates),
/// delegating short inputs (`< 64` bytes) to `fast_html_tables::contains_amp_cr_or_nul`.
#[inline]
pub(super) fn contains_amp_cr_or_nul_fast(bytes: &[u8]) -> bool {
    let len = bytes.len();
    if len < 64 {
        return super::super::fast_html_tables::contains_amp_cr_or_nul(bytes);
    }
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{vceqq_u8, vdupq_n_u8, vld1q_u8, vmaxvq_u8, vorrq_u8};
        let ptr = bytes.as_ptr();
        let mut i = 0usize;
        // SAFETY: NEON is mandatory on aarch64; every load is bounds-checked.
        unsafe {
            let v_amp = vdupq_n_u8(b'&');
            let v_cr = vdupq_n_u8(b'\r');
            let v_nul = vdupq_n_u8(0);
            while i + 64 <= len {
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
                if vmaxvq_u8(vorrq_u8(vorrq_u8(m0, m1), vorrq_u8(m2, m3))) != 0 {
                    return true;
                }
                i += 64;
            }
        }
        super::super::fast_html_tables::contains_amp_cr_or_nul(&bytes[i..])
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        super::super::fast_html_tables::contains_amp_cr_or_nul(bytes)
    }
}

/// Minimal 2-register NEON stop-byte scanner (`<` and `"`) for the
/// `NO_SPECIAL = true` fast path, avoiding the 5 unused Lemire LUT registers
/// (80 bytes of vector register pressure) carried by `HoistedByteScanner`.
#[derive(Clone, Copy)]
pub(super) struct FastStopScanner {
    #[cfg(target_arch = "aarch64")]
    v_lt: std::arch::aarch64::uint8x16_t,
    #[cfg(target_arch = "aarch64")]
    v_qt: std::arch::aarch64::uint8x16_t,
}

impl FastStopScanner {
    #[inline(always)]
    pub(super) fn new() -> Self {
        Self {
            #[cfg(target_arch = "aarch64")]
            v_lt: unsafe { std::arch::aarch64::vdupq_n_u8(b'<') },
            #[cfg(target_arch = "aarch64")]
            v_qt: unsafe { std::arch::aarch64::vdupq_n_u8(b'"') },
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn find_byte_neon_tail<const STOP: u8>(
    ptr: *const u8,
    mut i: usize,
    len: usize,
    v_stop: std::arch::aarch64::uint8x16_t,
) -> usize {
    use std::arch::aarch64::{
        vceqq_u8, vget_lane_u64, vld1q_u8, vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16,
    };
    unsafe {
        while i + 32 <= len {
            let m0 = vceqq_u8(vld1q_u8(ptr.add(i)), v_stop);
            let m1 = vceqq_u8(vld1q_u8(ptr.add(i + 16)), v_stop);
            let lo = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
                vreinterpretq_u16_u8(m0),
            )));
            if lo != 0 {
                return i + (lo.trailing_zeros() >> 2) as usize;
            }
            let hi = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
                vreinterpretq_u16_u8(m1),
            )));
            if hi != 0 {
                return i + 16 + (hi.trailing_zeros() >> 2) as usize;
            }
            i += 32;
        }
        if i + 16 <= len {
            let m = vceqq_u8(vld1q_u8(ptr.add(i)), v_stop);
            let mask = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
                vreinterpretq_u16_u8(m),
            )));
            if mask != 0 {
                return i + (mask.trailing_zeros() >> 2) as usize;
            }
            i += 16;
        }
        while i < len {
            if *ptr.add(i) == STOP {
                return i;
            }
            i += 1;
        }
    }
    len
}

/// Apple-Silicon-tuned 2×8-byte GPR SWAR + hoisted NEON scanner for a
/// compile-time stop byte (`b'<'` or `b'"'`). Resolves 1–16 byte runs (`"view"`,
/// `" completed"`, `"\n            "`) in pure GPR without NEON->GPR stall,
/// 17–32 byte runs (`"\n                    "`, `"Something to do 99"`) in ONE
/// hoisted 16-byte NEON compare (zero per-call `vdupq_n_u8`), and 33–48 byte
/// runs (36-byte TodoMVC UUIDs) in a second hoisted NEON compare without
/// re-entering SWAR fallback.
#[inline(always)]
pub(super) fn find_stop_swar2_neon<const STOP: u8>(
    bytes: &[u8],
    start: usize,
    fast_scan: FastStopScanner,
) -> usize {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let s_stop: u64 = u64::from(STOP) * LO;
    let len = bytes.len();
    let ptr = bytes.as_ptr();
    if start + 16 <= len {
        // SAFETY: `start + 16 <= len` covers both 8-byte unaligned loads.
        let w0 = unsafe { (ptr.add(start) as *const u64).read_unaligned().to_le() };
        let x0 = w0 ^ s_stop;
        let m0 = (x0.wrapping_sub(LO) & !x0) & HI;
        if m0 != 0 {
            return start + (m0.trailing_zeros() >> 3) as usize;
        }
        let w1 = unsafe { (ptr.add(start + 8) as *const u64).read_unaligned().to_le() };
        let x1 = w1 ^ s_stop;
        let m1 = (x1.wrapping_sub(LO) & !x1) & HI;
        if m1 != 0 {
            return start + 8 + (m1.trailing_zeros() >> 3) as usize;
        }
        #[cfg(target_arch = "aarch64")]
        {
            use std::arch::aarch64::{
                vceqq_u8, vget_lane_u64, vld1q_u8, vreinterpret_u64_u8, vreinterpretq_u16_u8,
                vshrn_n_u16,
            };
            let v_stop = if STOP == b'<' {
                fast_scan.v_lt
            } else {
                fast_scan.v_qt
            };
            let i0 = start + 16;
            // SAFETY: NEON is mandatory on aarch64; every load is bounds-checked.
            unsafe {
                if i0 + 16 <= len {
                    let m = vceqq_u8(vld1q_u8(ptr.add(i0)), v_stop);
                    let mask = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
                        vreinterpretq_u16_u8(m),
                    )));
                    if mask != 0 {
                        return i0 + (mask.trailing_zeros() >> 2) as usize;
                    }
                    let i1 = i0 + 16;
                    if i1 + 16 <= len {
                        let m2 = vceqq_u8(vld1q_u8(ptr.add(i1)), v_stop);
                        let mask2 = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
                            vreinterpretq_u16_u8(m2),
                        )));
                        if mask2 != 0 {
                            return i1 + (mask2.trailing_zeros() >> 2) as usize;
                        }
                        return find_byte_neon_tail::<STOP>(ptr, i1 + 16, len, v_stop);
                    }
                    return find_byte_neon_tail::<STOP>(ptr, i1, len, v_stop);
                }
                return find_byte_neon_tail::<STOP>(ptr, i0, len, v_stop);
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let _ = fast_scan;
            let mut i = start + 16;
            while i + 8 <= len {
                // SAFETY: `i + 8 <= len`.
                let w = unsafe { (ptr.add(i) as *const u64).read_unaligned().to_le() };
                let x = w ^ s_stop;
                let m = (x.wrapping_sub(LO) & !x) & HI;
                if m != 0 {
                    return i + (m.trailing_zeros() >> 3) as usize;
                }
                i += 8;
            }
            while i < len {
                // SAFETY: `i < len`.
                if unsafe { *ptr.add(i) } == STOP {
                    return i;
                }
                i += 1;
            }
            return len;
        }
    }
    let _ = fast_scan;
    let mut i = start;
    while i + 8 <= len {
        // SAFETY: `i + 8 <= len`.
        let w = unsafe { (ptr.add(i) as *const u64).read_unaligned().to_le() };
        let x = w ^ s_stop;
        let m = (x.wrapping_sub(LO) & !x) & HI;
        if m != 0 {
            return i + (m.trailing_zeros() >> 3) as usize;
        }
        i += 8;
    }
    while i < len {
        // SAFETY: `i < len`.
        if unsafe { *ptr.add(i) } == STOP {
            return i;
        }
        i += 1;
    }
    len
}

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
/// 2-word SWAR + hoisted NEON scanners and pooled `String` allocation.
#[inline(always)]
fn parse_dquote_val_fast<const NO_SPECIAL: bool>(
    html: &str,
    bytes: &[u8],
    start: usize,
    fast_scan: FastStopScanner,
    slow_scan: Option<&HoistedByteScanner>,
    pool: &mut ParseBufPool,
) -> Option<(String, usize)> {
    let len = bytes.len();
    if start < len && bytes[start] == b'"' {
        return Some((String::new(), start + 1));
    }
    if NO_SPECIAL {
        let hit = find_stop_swar2_neon::<b'"'>(bytes, start, fast_scan);
        if hit >= len {
            return None;
        }
        return Some((pool.alloc_str(ascii_bounded_str(html, start, hit)), hit + 1));
    }
    let hit = match slow_scan {
        Some(sc) => sc.find_special_qt(bytes, start),
        None => find_special_lemire(bytes, start, b'"'),
    };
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
        pool.alloc_str(ascii_bounded_str(html, start, v_end))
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
    fn into_vec(mut self, pool: &mut ParseBufPool) -> Vec<Attribute> {
        let n = self.len;
        if n == 0 {
            return Vec::new();
        }
        self.len = 0;
        let mut v = if n <= 2 {
            pool.take_attrs_vec2()
        } else {
            pool.take_attrs_vec3()
        };
        // SAFETY: `self.buf[..n]` are initialized and `v` has capacity >= `n`.
        unsafe {
            std::ptr::copy_nonoverlapping(self.buf.as_ptr() as *const Attribute, v.as_mut_ptr(), n);
            v.set_len(n);
        }
        v
    }

    #[inline(always)]
    fn into_vec_with_last(mut self, last: Attribute, pool: &mut ParseBufPool) -> Vec<Attribute> {
        let n = self.len;
        self.len = 0;
        let total = n + 1;
        let mut v = if total <= 2 {
            pool.take_attrs_vec2()
        } else {
            pool.take_attrs_vec3()
        };
        // SAFETY: `self.buf[..n]` are initialized and `v` has capacity >= `n + 1`.
        unsafe {
            let dst = v.as_mut_ptr();
            if n != 0 {
                std::ptr::copy_nonoverlapping(self.buf.as_ptr() as *const Attribute, dst, n);
            }
            dst.add(n).write(last);
            v.set_len(total);
        }
        v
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
fn attr_vec_1(a0: Attribute, pool: &mut ParseBufPool) -> Vec<Attribute> {
    let mut v = pool.take_attrs_vec2();
    // SAFETY: `v` is empty with capacity >= 2 >= 1.
    unsafe {
        v.as_mut_ptr().write(a0);
        v.set_len(1);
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
    fast_scan: FastStopScanner,
    slow_scan: Option<&HoistedByteScanner>,
    pool: &mut ParseBufPool,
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
        fast_scan,
        slow_scan,
        pool,
        stats,
        name_buf,
        attrs_buf,
        atom_data_id,
        atom_data_priority,
        atom_focusable,
    )
}

/// Fast attribute list parser using a 1-bit `seen_mask` for O(1) duplicate
/// detection across the 15 hot HTML attributes with direct single-pass dispatch
/// (zero intermediate `kind` tag encode, zero stats branches on non-stats attrs,
/// and zero 15-way jump table).
#[cfg_attr(not(debug_assertions), inline(always))]
#[allow(clippy::too_many_arguments)]
pub(super) fn parse_tag_attrs_masked<const NO_SPECIAL: bool, const IN_SVG: bool>(
    html: &str,
    bytes: &[u8],
    mut i: usize,
    is_input_tag: bool,
    fast_scan: FastStopScanner,
    slow_scan: Option<&HoistedByteScanner>,
    pool: &mut ParseBufPool,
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
    const B_CLASS: u16 = 1 << 0;
    const B_TYPE: u16 = 1 << 1;
    const B_VALUE: u16 = 1 << 2;
    const B_DATA_ID: u16 = 1 << 3;
    const B_DATA_PRIORITY: u16 = 1 << 4;
    const B_HREF: u16 = 1 << 5;
    const B_ID: u16 = 1 << 6;
    const B_STYLE: u16 = 1 << 7;
    const B_NAME: u16 = 1 << 8;
    const B_FOR: u16 = 1 << 9;
    const B_CHECKED: u16 = 1 << 10;
    const B_PLACEHOLDER: u16 = 1 << 11;
    const B_DISABLED: u16 = 1 << 12;
    const B_ROLE: u16 = 1 << 13;
    const B_SLOT: u16 = 1 << 14;

    macro_rules! hot_dq_plain {
        ($bit:expr, $vstart:expr, $local:expr) => {{
            if (seen_mask & $bit) != 0 {
                return None;
            }
            seen_mask |= $bit;
            let (v, ni) = parse_dquote_val_fast::<NO_SPECIAL>(
                html, bytes, $vstart, fast_scan, slow_scan, pool,
            )?;
            i = ni;
            Some(Attribute {
                name: QualName::new(None, ns!(), $local),
                value: v,
            })
        }};
    }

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
            return Some((acc.into_vec(pool), i + 1, false));
        }
        if b0 == b'/' {
            if i + 1 < len && bytes[i + 1] == b'>' {
                return Some((acc.into_vec(pool), i + 2, true));
            }
            return None;
        }

        let hot_attr: Option<Attribute> = if !IN_SVG && i + 8 <= len {
            let w = read_u64_le_at(bytes, i);
            match b0 {
                b'c' if (w & M7) == pack_le(b"class=\"") => {
                    hot_dq_plain!(B_CLASS, i + 7, local_name!("class"))
                }
                b'c' if w == pack_le(b"checked>")
                    || (w == pack_le(b"checked ")
                        && i + 8 < len
                        && (bytes[i + 8] == b'>' || bytes[i + 8].is_ascii_alphabetic())) =>
                {
                    if (seen_mask & B_CHECKED) != 0 {
                        return None;
                    }
                    seen_mask |= B_CHECKED;
                    i += 7;
                    Some(Attribute {
                        name: QualName::new(None, ns!(), local_name!("checked")),
                        value: String::new(),
                    })
                }
                b't' if (w & M6) == pack_le(b"type=\"") => {
                    if (seen_mask & B_TYPE) != 0 {
                        return None;
                    }
                    seen_mask |= B_TYPE;
                    let (v, ni) = parse_dquote_val_fast::<NO_SPECIAL>(
                        html,
                        bytes,
                        i + 6,
                        fast_scan,
                        slow_scan,
                        pool,
                    )?;
                    i = ni;
                    if is_input_tag && v.eq_ignore_ascii_case("radio") {
                        stats.html_flags |= HTML_HAS_RADIO_INPUT;
                    }
                    Some(Attribute {
                        name: QualName::new(None, ns!(), local_name!("type")),
                        value: v,
                    })
                }
                b'v' if (w & M7) == pack_le(b"value=\"") => {
                    hot_dq_plain!(B_VALUE, i + 7, local_name!("value"))
                }
                b'd' if w == pack_le(b"data-id=") && i + 8 < len && bytes[i + 8] == b'"' => {
                    hot_dq_plain!(B_DATA_ID, i + 9, atom_data_id.clone())
                }
                b'd' if w == pack_le(b"data-pri")
                    && i + 15 <= len
                    && read_u64_le_at(bytes, i + 7) == pack_le(b"iority=\"") =>
                {
                    hot_dq_plain!(B_DATA_PRIORITY, i + 15, atom_data_priority.clone())
                }
                b'd' if w == pack_le(b"disabled")
                    && i + 8 < len
                    && (bytes[i + 8] == b'>'
                        || (bytes[i + 8] == b' '
                            && i + 9 < len
                            && (bytes[i + 9] == b'>' || bytes[i + 9].is_ascii_alphabetic()))) =>
                {
                    if (seen_mask & B_DISABLED) != 0 {
                        return None;
                    }
                    seen_mask |= B_DISABLED;
                    i += 8;
                    Some(Attribute {
                        name: QualName::new(None, ns!(), local_name!("disabled")),
                        value: String::new(),
                    })
                }
                b'h' if (w & M6) == pack_le(b"href=\"") => {
                    hot_dq_plain!(B_HREF, i + 6, local_name!("href"))
                }
                b'i' if (w & M4) == pack_le(b"id=\"") => {
                    if (seen_mask & B_ID) != 0 {
                        return None;
                    }
                    seen_mask |= B_ID;
                    let (v, ni) = parse_dquote_val_fast::<NO_SPECIAL>(
                        html,
                        bytes,
                        i + 4,
                        fast_scan,
                        slow_scan,
                        pool,
                    )?;
                    i = ni;
                    stats.has_named_attr = true;
                    if !v.is_empty() {
                        stats.has_id_attr = true;
                    }
                    Some(Attribute {
                        name: QualName::new(None, ns!(), local_name!("id")),
                        value: v,
                    })
                }
                b's' if (w & M7) == pack_le(b"style=\"") => {
                    if (seen_mask & B_STYLE) != 0 {
                        return None;
                    }
                    seen_mask |= B_STYLE;
                    let (v, ni) = parse_dquote_val_fast::<NO_SPECIAL>(
                        html,
                        bytes,
                        i + 7,
                        fast_scan,
                        slow_scan,
                        pool,
                    )?;
                    i = ni;
                    stats.has_style_attr = true;
                    stats.inline_style_count += 1;
                    stats.html_flags |= HTML_HAS_STYLE_ATTR;
                    Some(Attribute {
                        name: QualName::new(None, ns!(), local_name!("style")),
                        value: v,
                    })
                }
                b's' if (w & M6) == pack_le(b"slot=\"") => {
                    hot_dq_plain!(B_SLOT, i + 6, local_name!("slot"))
                }
                b'n' if (w & M6) == pack_le(b"name=\"") => {
                    if (seen_mask & B_NAME) != 0 {
                        return None;
                    }
                    seen_mask |= B_NAME;
                    let (v, ni) = parse_dquote_val_fast::<NO_SPECIAL>(
                        html,
                        bytes,
                        i + 6,
                        fast_scan,
                        slow_scan,
                        pool,
                    )?;
                    i = ni;
                    stats.has_named_attr = true;
                    Some(Attribute {
                        name: QualName::new(None, ns!(), local_name!("name")),
                        value: v,
                    })
                }
                b'f' if (w & M5) == pack_le(b"for=\"") => {
                    hot_dq_plain!(B_FOR, i + 5, local_name!("for"))
                }
                b'p' if w == pack_le(b"placehol")
                    && i + 13 <= len
                    && read_u64_le_at(bytes, i + 5) == pack_le(b"holder=\"") =>
                {
                    hot_dq_plain!(B_PLACEHOLDER, i + 13, local_name!("placeholder"))
                }
                b'r' if (w & M6) == pack_le(b"role=\"") => {
                    hot_dq_plain!(B_ROLE, i + 6, local_name!("role"))
                }
                _ => None,
            }
        } else {
            None
        };

        let attr = if let Some(a) = hot_attr {
            a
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
                AttrStep::End(next_i, sc) => return Some((acc.into_vec(pool), next_i, sc)),
                AttrStep::Attr(a, next_i) => {
                    i = next_i;
                    a
                }
            }
        };

        if acc.len == 0 && i < len {
            let nb = bytes[i];
            if nb == b'>' {
                return Some((attr_vec_1(attr, pool), i + 1, false));
            }
            if nb == b' ' {
                i += 1;
                if i < len && bytes[i] == b'>' {
                    return Some((attr_vec_1(attr, pool), i + 1, false));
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
                    return Some((acc.into_vec_with_last(attr, pool), i + 1, false));
                }
                if nb == b' ' {
                    i += 1;
                    if i < len && bytes[i] == b'>' {
                        return Some((acc.into_vec_with_last(attr, pool), i + 1, false));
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
                    return Some((acc.into_vec_with_last(attr, pool), i + 1, false));
                }
                if nb == b' ' {
                    i += 1;
                    if i < len && bytes[i] == b'>' {
                        return Some((acc.into_vec_with_last(attr, pool), i + 1, false));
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
