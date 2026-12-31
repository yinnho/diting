//! ARM64 NEON 16-byte SIMD (`vqtbl1q_u8` Lemire `arXiv:2503.01662` + hoisted
//! `vceqq_u8`) scanners and zero-copy 0/1/2/3-attribute parser for
//! `fast_html_parse.rs`, with clean SWAR/scalar fallbacks on non-aarch64.

use std::mem::MaybeUninit;

use diting_dom::diting_html5ever::{LocalName, QualName, local_name, ns};
use diting_dom::tree::Attribute;

use super::super::fast_html_tables::{
    copy_str_fast, decode_html_text_known_special, find_stop_or_nul,
};
use super::attrs::{AttrStep, pack_le, parse_one_attr, parse_remaining_attrs, read_u64_le_at};
use super::{FastParseStats, ascii_bounded_str, is_ascii_ws};
use crate::dom_wrapper::{HTML_HAS_RADIO_INPUT, HTML_HAS_STYLE_ATTR};

/// Pre-hoisted NEON byte-scanner constants kept in vector registers across the
/// entire `parse_into_scratch_fast` loop (eliminates per-token `vdupq_n_u8`
/// splats and per-token 8-byte SWAR prologues on spans >= 8 bytes).
#[derive(Clone, Copy)]
pub(super) struct HoistedByteScanner {
    #[cfg(target_arch = "aarch64")]
    v_lt: std::arch::aarch64::uint8x16_t,
    #[cfg(target_arch = "aarch64")]
    v_qt: std::arch::aarch64::uint8x16_t,
}

impl HoistedByteScanner {
    #[inline(always)]
    pub(super) fn new() -> Self {
        Self {
            #[cfg(target_arch = "aarch64")]
            v_lt: unsafe { std::arch::aarch64::vdupq_n_u8(b'<') },
            #[cfg(target_arch = "aarch64")]
            v_qt: unsafe { std::arch::aarch64::vdupq_n_u8(b'"') },
        }
    }

    #[inline(always)]
    pub(super) fn find_lt(self, bytes: &[u8], start: usize) -> usize {
        #[cfg(target_arch = "aarch64")]
        {
            find_byte_neon_hoisted(bytes, start, b'<', self.v_lt)
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            find_byte_swar(bytes, start, b'<')
        }
    }

    #[inline(always)]
    pub(super) fn find_qt(self, bytes: &[u8], start: usize) -> usize {
        #[cfg(target_arch = "aarch64")]
        {
            find_byte_neon_hoisted(bytes, start, b'"', self.v_qt)
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            find_byte_swar(bytes, start, b'"')
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn find_byte_neon_hoisted(
    bytes: &[u8],
    start: usize,
    stop: u8,
    v_stop: std::arch::aarch64::uint8x16_t,
) -> usize {
    use std::arch::aarch64::{
        vceqq_u8, vget_lane_u64, vld1q_u8, vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16,
    };
    let len = bytes.len();
    let mut i = start;
    let ptr = bytes.as_ptr();
    // SAFETY: NEON is mandatory on aarch64; every 16-byte load is guarded by `i + 16 <= len`.
    unsafe {
        if i + 16 <= len {
            let m = vceqq_u8(vld1q_u8(ptr.add(i)), v_stop);
            let mask = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
                vreinterpretq_u16_u8(m),
            )));
            if mask != 0 {
                return i + (mask.trailing_zeros() >> 2) as usize;
            }
            i += 16;
            while i + 32 <= len {
                let m0 = vceqq_u8(vld1q_u8(ptr.add(i)), v_stop);
                let m1 = vceqq_u8(vld1q_u8(ptr.add(i + 16)), v_stop);
                let lo = vshrn_n_u16::<4>(vreinterpretq_u16_u8(m0));
                let mask0 = vget_lane_u64::<0>(vreinterpret_u64_u8(lo));
                if mask0 != 0 {
                    return i + (mask0.trailing_zeros() >> 2) as usize;
                }
                let hi = vshrn_n_u16::<4>(vreinterpretq_u16_u8(m1));
                let mask1 = vget_lane_u64::<0>(vreinterpret_u64_u8(hi));
                if mask1 != 0 {
                    return i + 16 + (mask1.trailing_zeros() >> 2) as usize;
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
        }
        while i < len {
            if *ptr.add(i) == stop {
                return i;
            }
            i += 1;
        }
    }
    len
}

#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
fn find_byte_swar(bytes: &[u8], start: usize, stop: u8) -> usize {
    const LO: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let len = bytes.len();
    let mut i = start;
    let ptr = bytes.as_ptr();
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
    while i < len {
        if unsafe { *ptr.add(i) } == stop {
            return i;
        }
        i += 1;
    }
    len
}

/// Daniel Lemire (`arXiv:2503.01662`) ARM64 NEON 16-byte `vqtbl1q_u8` nibble-LUT
/// classifier for `{stop, b'&', b'\r', 0}` where `stop` is `b'<'`, `b'"'`, or `b'\''`.
///
/// Zero false positives: all four low nibbles (`0x0`, `0xD`, `0x6`, `stop & 0xF`)
/// are pairwise distinct and paired with non-overlapping high-nibble bitmasks.
#[inline(always)]
pub(super) fn find_special_lemire(bytes: &[u8], start: usize, stop: u8) -> usize {
    let len = bytes.len();
    let mut i = start;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vandq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vqtbl1q_u8, vreinterpret_u64_u8,
            vreinterpretq_u16_u8, vshrn_n_u16, vshrq_n_u8, vtstq_u8,
        };
        // Bit assignment:
        // - 0x01: 0x00 ('\0')  hi=0, lo=0
        // - 0x02: 0x0D ('\r')  hi=0, lo=D
        // - 0x04: 0x26 ('&')   hi=2, lo=6
        // - 0x08: stop ('<'=0x3C, '"'=0x22, '\''=0x27)
        const LO_LT: [u8; 16] = [1, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 8, 2, 0, 0];
        const HI_LT: [u8; 16] = [3, 0, 4, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        const LO_DQ: [u8; 16] = [1, 0, 8, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 2, 0, 0];
        const HI_DQ: [u8; 16] = [3, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        const LO_SQ: [u8; 16] = [1, 0, 0, 0, 0, 0, 4, 8, 0, 0, 0, 0, 0, 2, 0, 0];
        const HI_SQ: [u8; 16] = [3, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let (lo_arr, hi_arr) = match stop {
            b'<' => (&LO_LT, &HI_LT),
            b'"' => (&LO_DQ, &HI_DQ),
            b'\'' => (&LO_SQ, &HI_SQ),
            _ => {
                return super::super::fast_html_tables::find_text_or_attr_special(
                    bytes, start, stop,
                );
            }
        };
        let ptr = bytes.as_ptr();
        // SAFETY: NEON is mandatory on aarch64; `i + 16 <= len` bounds every load.
        unsafe {
            let v_lo_mask = vdupq_n_u8(0x0F);
            let v_lo_lut = vld1q_u8(lo_arr.as_ptr());
            let v_hi_lut = vld1q_u8(hi_arr.as_ptr());
            while i + 16 <= len {
                let c = vld1q_u8(ptr.add(i));
                let lo = vqtbl1q_u8(v_lo_lut, vandq_u8(c, v_lo_mask));
                let hi = vqtbl1q_u8(v_hi_lut, vshrq_n_u8::<4>(c));
                let m = vtstq_u8(lo, hi);
                let mask = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
                    vreinterpretq_u16_u8(m),
                )));
                if mask != 0 {
                    return i + (mask.trailing_zeros() >> 2) as usize;
                }
                i += 16;
            }
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        return super::super::fast_html_tables::find_text_or_attr_special(bytes, start, stop);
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

/// Daniel Lemire (`arXiv:2503.01662`) ARM64 NEON 16-byte `vqtbl1q_u8` structural
/// scanner for HTML tag/attribute delimiters: `{<, >, ", ', =, /, ' ', \t, \n, \x0C, \r}`.
/// Exact zero-false-positive classification in 3 NEON ops per 16 bytes.
#[inline]
#[allow(dead_code)]
pub(super) fn find_tag_delim_lemire(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    let mut i = start;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vandq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vqtbl1q_u8, vreinterpret_u64_u8,
            vreinterpretq_u16_u8, vshrn_n_u16, vshrq_n_u8, vtstq_u8,
        };
        // Bit 0x01 (hi=0): \t(9), \n(A), \x0C(C), \r(D)
        // Bit 0x02 (hi=2): ' '(0), '"'(2), '\''(7), '/'(F)
        // Bit 0x04 (hi=3): '<'(C), '='(D), '>'(E)
        const LO_LUT: [u8; 16] = [2, 0, 2, 0, 0, 0, 0, 2, 0, 1, 1, 0, 5, 5, 4, 2];
        const HI_LUT: [u8; 16] = [1, 0, 2, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let ptr = bytes.as_ptr();
        unsafe {
            let v_lo_mask = vdupq_n_u8(0x0F);
            let v_lo_lut = vld1q_u8(LO_LUT.as_ptr());
            let v_hi_lut = vld1q_u8(HI_LUT.as_ptr());
            while i + 16 <= len {
                let c = vld1q_u8(ptr.add(i));
                let lo = vqtbl1q_u8(v_lo_lut, vandq_u8(c, v_lo_mask));
                let hi = vqtbl1q_u8(v_hi_lut, vshrq_n_u8::<4>(c));
                let m = vtstq_u8(lo, hi);
                let mask = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
                    vreinterpretq_u16_u8(m),
                )));
                if mask != 0 {
                    return i + (mask.trailing_zeros() >> 2) as usize;
                }
                i += 16;
            }
        }
    }
    while i < len {
        let b = bytes[i];
        if matches!(
            b,
            b'<' | b'>' | b'"' | b'\'' | b'=' | b'/' | b' ' | b'\t' | b'\n' | b'\r' | 0x0C
        ) {
            return i;
        }
        i += 1;
    }
    len
}

/// Parse a double-quoted HTML attribute value starting just after `"` using the
/// hoisted NEON `v_qt` register (`NO_SPECIAL == true`) or Lemire `vqtbl1q_u8`
/// (`NO_SPECIAL == false`).
#[inline(always)]
fn parse_dquote_val_hoisted<const NO_SPECIAL: bool>(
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
    let hit = find_special_lemire(bytes, start, b'"');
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

/// Stack-backed 0..=3 attribute accumulator avoiding `Option<Attribute>`
/// discriminant moves and `Option<AttrStep>` return copies.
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
    fn has_dup(&self, local: &LocalName) -> bool {
        for j in 0..self.len {
            // SAFETY: slots `0..self.len` are initialized.
            if unsafe { self.buf.get_unchecked(j).assume_init_ref() }
                .name
                .local
                == *local
            {
                return true;
            }
        }
        false
    }

    #[inline(always)]
    fn push_unchecked(&mut self, attr: Attribute) {
        debug_assert!(self.len < 3);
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
        // SAFETY: `self.buf[..n]` are initialized; `self.len = 0` prevents `Drop` double-free.
        unsafe {
            std::ptr::copy_nonoverlapping(self.buf.as_ptr() as *const Attribute, v.as_mut_ptr(), n);
            v.set_len(n);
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

/// Fast zero-copy attribute list parser for start tags using the hoisted NEON
/// quote scanner on the hottest lowercase HTML attributes (`class`, `type`,
/// `value`, `data-id`, `checked`, `href`, `id`, `style`), writing directly into
/// [`InlineAttrs3`] and spilling to `parse_remaining_attrs` only when `>= 4`
/// attributes appear.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn parse_tag_attrs_fast<const NO_SPECIAL: bool>(
    html: &str,
    bytes: &[u8],
    mut i: usize,
    in_svg: bool,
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
    const M4: u64 = 0x0000_0000_FFFF_FFFF;
    const M6: u64 = 0x0000_FFFF_FFFF_FFFF;
    const M7: u64 = 0x00FF_FFFF_FFFF_FFFF;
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
        // Inline hot-attribute prefix match using hoisted NEON `v_qt` (no 64B `AttrStep` move).
        let hot: Option<(LocalName, String, usize)> = if !in_svg && i + 8 <= len {
            let w = read_u64_le_at(bytes, i);
            match b0 {
                b'c' if (w & M7) == pack_le(b"class=\"") => {
                    let (v, ni) =
                        parse_dquote_val_hoisted::<NO_SPECIAL>(html, bytes, i + 7, scanner)?;
                    Some((local_name!("class"), v, ni))
                }
                b'c' if w == pack_le(b"checked>")
                    || (w == pack_le(b"checked ")
                        && i + 8 < len
                        && bytes[i + 8].is_ascii_alphabetic()) =>
                {
                    Some((local_name!("checked"), String::new(), i + 7))
                }
                b't' if (w & M6) == pack_le(b"type=\"") => {
                    let (v, ni) =
                        parse_dquote_val_hoisted::<NO_SPECIAL>(html, bytes, i + 6, scanner)?;
                    if is_input_tag && v.eq_ignore_ascii_case("radio") {
                        stats.html_flags |= HTML_HAS_RADIO_INPUT;
                    }
                    Some((local_name!("type"), v, ni))
                }
                b'v' if (w & M7) == pack_le(b"value=\"") => {
                    let (v, ni) =
                        parse_dquote_val_hoisted::<NO_SPECIAL>(html, bytes, i + 7, scanner)?;
                    Some((local_name!("value"), v, ni))
                }
                b'd' if w == pack_le(b"data-id=") && i + 8 < len && bytes[i + 8] == b'"' => {
                    let (v, ni) =
                        parse_dquote_val_hoisted::<NO_SPECIAL>(html, bytes, i + 9, scanner)?;
                    Some((atom_data_id.clone(), v, ni))
                }
                b'h' if (w & M6) == pack_le(b"href=\"") => {
                    let (v, ni) =
                        parse_dquote_val_hoisted::<NO_SPECIAL>(html, bytes, i + 6, scanner)?;
                    Some((local_name!("href"), v, ni))
                }
                b'i' if (w & M4) == pack_le(b"id=\"") => {
                    let (v, ni) =
                        parse_dquote_val_hoisted::<NO_SPECIAL>(html, bytes, i + 4, scanner)?;
                    stats.has_named_attr = true;
                    if !v.is_empty() {
                        stats.has_id_attr = true;
                    }
                    Some((local_name!("id"), v, ni))
                }
                b's' if (w & M7) == pack_le(b"style=\"") => {
                    let (v, ni) =
                        parse_dquote_val_hoisted::<NO_SPECIAL>(html, bytes, i + 7, scanner)?;
                    stats.has_style_attr = true;
                    stats.inline_style_count += 1;
                    stats.html_flags |= HTML_HAS_STYLE_ATTR;
                    Some((local_name!("style"), v, ni))
                }
                _ => None,
            }
        } else {
            None
        };
        let attr = if let Some((local, value, ni)) = hot {
            i = ni;
            Attribute {
                name: QualName::new(None, ns!(), local),
                value,
            }
        } else {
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
                AttrStep::End(next_i, sc) => return Some((acc.into_vec(), next_i, sc)),
                AttrStep::Attr(a, next_i) => {
                    i = next_i;
                    a
                }
            }
        };
        if acc.len < 3 {
            if acc.has_dup(&attr.name.local) {
                return None;
            }
            acc.push_unchecked(attr);
        } else {
            let (a0, a1, a2) = acc.take_all_3();
            return parse_remaining_attrs::<NO_SPECIAL>(
                html,
                bytes,
                i,
                in_svg,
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
        if i < len {
            let nb = bytes[i];
            if nb == b'>' {
                return Some((acc.into_vec(), i + 1, false));
            }
            if nb == b' ' {
                i += 1;
                if i < len && bytes[i] == b'>' {
                    return Some((acc.into_vec(), i + 1, false));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom_core::fast_html_parse::try_fast_replace_fragment_into;

    #[test]
    fn lemire_neon_scanners_match_scalar_across_all_256_bytes_and_alignments() {
        // Exhaustively verify every byte 0..=255 at every lane offset 0..32.
        for stop in *b"<\"'" {
            for pos in 0..33usize {
                for b in 0..=255u8 {
                    let mut buf = vec![b'a'; 48];
                    buf[pos] = b;
                    let got = find_special_lemire(&buf, 0, stop);
                    let want = buf
                        .iter()
                        .position(|&c| c == stop || c == b'&' || c == b'\r' || c == 0)
                        .unwrap_or(buf.len());
                    assert_eq!(got, want, "find_special_lemire stop={stop} pos={pos} b={b}");
                }
            }
        }
        for pos in 0..33usize {
            for b in 0..=255u8 {
                let mut buf = vec![b'z'; 48];
                buf[pos] = b;
                let got = find_tag_delim_lemire(&buf, 0);
                let want = buf
                    .iter()
                    .position(|&c| {
                        matches!(
                            c,
                            b'<' | b'>'
                                | b'"'
                                | b'\''
                                | b'='
                                | b'/'
                                | b' '
                                | b'\t'
                                | b'\n'
                                | b'\r'
                                | 0x0C
                        )
                    })
                    .unwrap_or(buf.len());
                assert_eq!(got, want, "find_tag_delim_lemire pos={pos} b={b}");
            }
        }
        let sc = HoistedByteScanner::new();
        for pos in 0..50usize {
            let mut buf = vec![b'x'; 64];
            buf[pos] = b'<';
            assert_eq!(sc.find_lt(&buf, 0), pos);
            buf[pos] = b'"';
            assert_eq!(sc.find_qt(&buf, 0), pos);
        }
    }

    #[test]
    fn wave17b_fast_html_parse_jquery_100_items_parity_and_bench() {
        let mut html = String::with_capacity(24_000);
        for i in 0..100usize {
            let cls = if i % 3 == 0 { "completed" } else { "" };
            let chk = if i % 3 == 0 { " checked" } else { "" };
            html.push_str(&format!(
                "\n\t\t\t<li data-id=\"1700000000{i:03}\" class=\"{cls}\">\n\t\t\t\t<div class=\"view\">\n\t\t\t\t\t<input class=\"toggle\" type=\"checkbox\"{chk}>\n\t\t\t\t\t<label>Something to do {i}</label>\n\t\t\t\t\t<button class=\"destroy\"></button>\n\t\t\t\t</div>\n\t\t\t\t<input class=\"edit\" value=\"Something to do {i}\">\n\t\t\t</li>"
            ));
        }

        // Parity check against html5ever.
        let dom_fast =
            diting_dom::parse_html("<!doctype html><html><body><ul id='u'></ul></body></html>");
        let u_fast = dom_fast.get_element_by_id("u").unwrap();
        let stats = try_fast_replace_fragment_into(&dom_fast, u_fast, &html, true)
            .expect("jQuery 100-item HTML must hit fast parser");
        assert!(stats.html_flags != 0);

        let dom_ref = diting_dom::parse_html(&format!(
            "<!doctype html><html><body><ul id='u'>{html}</ul></body></html>"
        ));
        let u_ref = dom_ref.get_element_by_id("u").unwrap();
        assert_eq!(dom_fast.inner_html(u_fast), dom_ref.inner_html(u_ref));

        // Parity check with entities (`NO_SPECIAL == false`, exercising Lemire vqtbl1q_u8).
        let html_ent = html.replace("Something to do 0", "Alpha &amp; Beta &lt;0&gt;");
        let dom_fe =
            diting_dom::parse_html("<!doctype html><html><body><ul id='u'></ul></body></html>");
        let u_fe = dom_fe.get_element_by_id("u").unwrap();
        try_fast_replace_fragment_into(&dom_fe, u_fe, &html_ent, true)
            .expect("entity HTML must hit Lemire fast parser");
        let dom_re = diting_dom::parse_html(&format!(
            "<!doctype html><html><body><ul id='u'>{html_ent}</ul></body></html>"
        ));
        let u_re = dom_re.get_element_by_id("u").unwrap();
        assert_eq!(dom_fe.inner_html(u_fe), dom_re.inner_html(u_re));

        // Microbenchmark: 200 iterations of 100-item jQuery HTML parse (260,000 nodes).
        let t0 = std::time::Instant::now();
        for _ in 0..200 {
            let st =
                super::super::with_fast_scratch(|sc| super::super::parse_into_scratch(sc, &html));
            assert!(st.is_some());
        }
        let elapsed_fast = t0.elapsed();
        let t1 = std::time::Instant::now();
        for _ in 0..200 {
            let st = super::super::with_fast_scratch(|sc| {
                super::super::parse_into_scratch(sc, &html_ent)
            });
            assert!(st.is_some());
        }
        let elapsed_ent = t1.elapsed();
        eprintln!(
            "wave17b_fast_html_200x100_items: no_special={elapsed_fast:?} with_entities_lemire={elapsed_ent:?}"
        );
    }
}
