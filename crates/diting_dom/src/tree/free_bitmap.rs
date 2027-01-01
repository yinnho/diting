//! O(1) amortized lowest-slot free-list bitmap for [`super::DomTreeInner`].
//!
//! Replaces `Vec<u32>` + periodic `sort_unstable_by` compaction: every `pop()`
//! hands out the smallest freed arena slot index, keeping allocations packed in
//! L1/L2-hot low slots across benchmark iterations with zero sorting and
//! inherent idempotency against duplicate pushes.

use super::{GEN_MASK_U8, GEN_SHIFT, NodeId, SLOT_MASK};

#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(debug_assertions), inline(always))]
unsafe fn fill_32_consecutive_node_ids(base: u32, gens: *const u8, out: *mut NodeId) {
    use std::arch::aarch64::{
        uint32x4_t, vaddq_u32, vandq_u8, vdupq_n_u8, vdupq_n_u32, vget_high_u8, vget_high_u16,
        vget_low_u8, vget_low_u16, vld1q_u8, vld1q_u32, vmovl_u8, vmovl_u16, vorrq_u32,
        vshlq_n_u32, vst1q_u32,
    };
    const OFF0: [u32; 4] = [0, 1, 2, 3];
    const OFF1: [u32; 4] = [4, 5, 6, 7];
    const OFF2: [u32; 4] = [8, 9, 10, 11];
    const OFF3: [u32; 4] = [12, 13, 14, 15];
    // SAFETY: caller proved `base + 31 <= SLOT_MASK`, `gens` has `>= base + 32`
    // readable bytes, `out` has `>= 32` writable `NodeId` slots.
    unsafe {
        let gen_mask = vdupq_n_u8(GEN_MASK_U8);
        let o0 = vld1q_u32(OFF0.as_ptr());
        let o1 = vld1q_u32(OFF1.as_ptr());
        let o2 = vld1q_u32(OFF2.as_ptr());
        let o3 = vld1q_u32(OFF3.as_ptr());
        let out_u32 = out.cast::<u32>();
        let mut chunk = 0usize;
        while chunk < 32 {
            let bvec: uint32x4_t = vdupq_n_u32(base + chunk as u32);
            let g16 = vandq_u8(vld1q_u8(gens.add(base as usize + chunk)), gen_mask);
            let lo16 = vmovl_u8(vget_low_u8(g16));
            let hi16 = vmovl_u8(vget_high_u8(g16));
            let g0 = vshlq_n_u32::<{ GEN_SHIFT as i32 }>(vmovl_u16(vget_low_u16(lo16)));
            let g1 = vshlq_n_u32::<{ GEN_SHIFT as i32 }>(vmovl_u16(vget_high_u16(lo16)));
            let g2 = vshlq_n_u32::<{ GEN_SHIFT as i32 }>(vmovl_u16(vget_low_u16(hi16)));
            let g3 = vshlq_n_u32::<{ GEN_SHIFT as i32 }>(vmovl_u16(vget_high_u16(hi16)));
            vst1q_u32(out_u32.add(chunk), vorrq_u32(g0, vaddq_u32(bvec, o0)));
            vst1q_u32(out_u32.add(chunk + 4), vorrq_u32(g1, vaddq_u32(bvec, o1)));
            vst1q_u32(out_u32.add(chunk + 8), vorrq_u32(g2, vaddq_u32(bvec, o2)));
            vst1q_u32(out_u32.add(chunk + 12), vorrq_u32(g3, vaddq_u32(bvec, o3)));
            chunk += 16;
        }
    }
}

#[cfg(not(target_arch = "aarch64"))]
#[cfg_attr(not(debug_assertions), inline(always))]
unsafe fn fill_32_consecutive_node_ids(base: u32, gens: *const u8, out: *mut NodeId) {
    // SAFETY: caller proved `base + 31 <= SLOT_MASK`, `gens` has `>= base + 32`
    // readable bytes, and `out` has `>= 32` writable `NodeId` slots.
    unsafe {
        let mut bit = 0u32;
        while bit < 32 {
            let slot = base | bit;
            let g = *gens.add(slot as usize);
            out.add(bit as usize).write(NodeId::from_slot(slot, g));
            bit += 1;
        }
    }
}

#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(debug_assertions), inline(always))]
unsafe fn fill_64_consecutive_node_ids(base: u32, gens: *const u8, out: *mut NodeId) {
    use std::arch::aarch64::{
        uint32x4_t, vaddq_u32, vandq_u8, vdupq_n_u8, vdupq_n_u32, vget_high_u8, vget_high_u16,
        vget_low_u8, vget_low_u16, vld1q_u8, vld1q_u32, vmovl_u8, vmovl_u16, vorrq_u32,
        vshlq_n_u32, vst1q_u32,
    };
    const OFF0: [u32; 4] = [0, 1, 2, 3];
    const OFF1: [u32; 4] = [4, 5, 6, 7];
    const OFF2: [u32; 4] = [8, 9, 10, 11];
    const OFF3: [u32; 4] = [12, 13, 14, 15];
    // SAFETY: caller proved `base + 63 <= SLOT_MASK`, `gens` has `>= base + 64`
    // readable bytes, `out` has `>= 64` writable `NodeId` (`#[repr(transparent)] u32`) slots.
    unsafe {
        let gen_mask = vdupq_n_u8(GEN_MASK_U8);
        let o0 = vld1q_u32(OFF0.as_ptr());
        let o1 = vld1q_u32(OFF1.as_ptr());
        let o2 = vld1q_u32(OFF2.as_ptr());
        let o3 = vld1q_u32(OFF3.as_ptr());
        let out_u32 = out.cast::<u32>();
        let mut chunk = 0usize;
        while chunk < 64 {
            let bvec: uint32x4_t = vdupq_n_u32(base + chunk as u32);
            let g16 = vandq_u8(vld1q_u8(gens.add(base as usize + chunk)), gen_mask);
            let lo16 = vmovl_u8(vget_low_u8(g16));
            let hi16 = vmovl_u8(vget_high_u8(g16));
            let g0 = vshlq_n_u32::<{ GEN_SHIFT as i32 }>(vmovl_u16(vget_low_u16(lo16)));
            let g1 = vshlq_n_u32::<{ GEN_SHIFT as i32 }>(vmovl_u16(vget_high_u16(lo16)));
            let g2 = vshlq_n_u32::<{ GEN_SHIFT as i32 }>(vmovl_u16(vget_low_u16(hi16)));
            let g3 = vshlq_n_u32::<{ GEN_SHIFT as i32 }>(vmovl_u16(vget_high_u16(hi16)));
            vst1q_u32(out_u32.add(chunk), vorrq_u32(g0, vaddq_u32(bvec, o0)));
            vst1q_u32(out_u32.add(chunk + 4), vorrq_u32(g1, vaddq_u32(bvec, o1)));
            vst1q_u32(out_u32.add(chunk + 8), vorrq_u32(g2, vaddq_u32(bvec, o2)));
            vst1q_u32(out_u32.add(chunk + 12), vorrq_u32(g3, vaddq_u32(bvec, o3)));
            chunk += 16;
        }
    }
}

#[cfg(not(target_arch = "aarch64"))]
#[cfg_attr(not(debug_assertions), inline(always))]
unsafe fn fill_64_consecutive_node_ids(base: u32, gens: *const u8, out: *mut NodeId) {
    // SAFETY: caller proved `base + 63 <= SLOT_MASK`, `gens` has `>= base + 64`
    // readable bytes, and `out` has `>= 64` writable `NodeId` slots.
    unsafe {
        let mut bit = 0u32;
        while bit < 64 {
            let slot = base | bit;
            let g = *gens.add(slot as usize);
            out.add(bit as usize).write(NodeId::from_slot(slot, g));
            bit += 1;
        }
    }
}

#[derive(Default)]
pub(crate) struct FreeSlotBitmap {
    words: Vec<u64>,
    min_word: usize,
    len: usize,
}

impl FreeSlotBitmap {
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            words: Vec::new(),
            min_word: 0,
            len: 0,
        }
    }

    #[cold]
    #[inline(never)]
    fn grow_to(&mut self, w: usize) {
        self.words.resize(w + 1, 0);
    }

    #[inline]
    pub(crate) fn reserve_slots(&mut self, max_slot: usize) {
        let need_words = (max_slot >> 6) + 1;
        if self.words.len() < need_words {
            self.words.resize(need_words, 0);
        }
    }

    #[inline(always)]
    pub(crate) fn push(&mut self, slot: u32) {
        let s = slot as usize;
        let w = s >> 6;
        let bit = 1u64 << (s & 63);
        if w >= self.words.len() {
            self.grow_to(w);
        }
        let word = &mut self.words[w];
        if (*word & bit) == 0 {
            *word |= bit;
            if self.len == 0 || w < self.min_word {
                self.min_word = w;
            }
            self.len += 1;
        }
    }

    /// Push a slot known to lie within the pre-reserved `words` range and not
    /// already present in the bitmap (just cleared from `Some(node)` -> `None`).
    /// Caller MUST call [`Self::finish_batch_push`] once after the loop.
    #[inline(always)]
    pub(crate) fn push_reserved_unique(&mut self, slot: u32, min_word: &mut usize) {
        let s = slot as usize;
        let w = s >> 6;
        let bit = 1u64 << (s & 63);
        debug_assert!(w < self.words.len());
        debug_assert_eq!(self.words[w] & bit, 0);
        self.words[w] |= bit;
        *min_word = (*min_word).min(w);
    }

    #[inline(always)]
    pub(crate) fn words_len(&self) -> usize {
        self.words.len()
    }

    #[inline(always)]
    pub(crate) fn words_mut_ptr(&mut self) -> *mut u64 {
        self.words.as_mut_ptr()
    }

    /// Commit `added` slots recorded via [`Self::push_reserved_unique`].
    #[inline]
    pub(crate) fn finish_batch_push(&mut self, added: usize, min_word: usize) {
        if added == 0 {
            return;
        }
        if self.len == 0 || min_word < self.min_word {
            self.min_word = min_word;
        }
        self.len += added;
    }

    #[inline(always)]
    pub(crate) fn pop(&mut self) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        let mut w = self.min_word;
        let words = self.words.as_mut_slice();
        let wlen = words.len();
        while w < wlen {
            let word = words[w];
            if word != 0 {
                let tz = word.trailing_zeros();
                let next_word = word & (word - 1);
                words[w] = next_word;
                self.len -= 1;
                self.min_word = if next_word != 0 { w } else { w + 1 };
                return Some(((w << 6) as u32) | tz);
            }
            w += 1;
        }
        self.min_word = wlen;
        None
    }

    /// Pop up to `count` lowest free slots in strictly ascending order,
    /// invoking `f(slot)` for each popped slot. Returns the number popped.
    #[inline]
    pub(crate) fn pop_n_with(&mut self, count: usize, mut f: impl FnMut(u32)) -> usize {
        let take = count.min(self.len);
        if take == 0 {
            return 0;
        }
        let mut popped = 0usize;
        let mut w = self.min_word;
        let words = self.words.as_mut_slice();
        let wlen = words.len();
        while popped < take && w < wlen {
            let mut word = words[w];
            if word != 0 {
                let base = (w << 6) as u32;
                let rem = take - popped;
                if word == u64::MAX && rem >= 64 {
                    words[w] = 0;
                    for bit in 0..64u32 {
                        f(base | bit);
                    }
                    popped += 64;
                    w += 1;
                    continue;
                }
                if rem >= 64 {
                    words[w] = 0;
                    while word != 0 {
                        let tz = word.trailing_zeros();
                        word &= word - 1;
                        f(base | tz);
                        popped += 1;
                    }
                } else {
                    while word != 0 && popped < take {
                        let tz = word.trailing_zeros();
                        word &= word - 1;
                        f(base | tz);
                        popped += 1;
                    }
                    words[w] = word;
                    if popped == take {
                        self.min_word = if word != 0 { w } else { w + 1 };
                        self.len -= take;
                        return take;
                    }
                }
            }
            w += 1;
        }
        self.min_word = w;
        self.len -= popped;
        popped
    }

    /// Pop up to `count` lowest free slots directly into `out` as generation-
    /// tagged [`NodeId`]s, using NEON vector fill on full 64-slot words and
    /// zero `count_ones()` stalls on partial words.
    ///
    /// # Safety
    /// - Every set bit in `self` MUST be `< gens.len()`.
    /// - `out` MUST be valid for writing `count.min(self.len())` `NodeId` values.
    #[inline]
    pub(crate) unsafe fn pop_n_into_node_ids(
        &mut self,
        count: usize,
        gens: &[u8],
        out: *mut NodeId,
    ) -> usize {
        let take = count.min(self.len);
        if take == 0 {
            return 0;
        }
        let mut written = 0usize;
        let mut w = self.min_word;
        let words_ptr = self.words.as_mut_ptr();
        let wlen = self.words.len();
        let gens_ptr = gens.as_ptr();
        let mut out_ptr = out;
        while written < take && w < wlen {
            // SAFETY: `w < wlen == self.words.len()`.
            let mut word = unsafe { *words_ptr.add(w) };
            if word != 0 {
                let base = (w << 6) as u32;
                let rem = take - written;
                let safe_base = base + 63 <= SLOT_MASK;
                if word == u64::MAX && rem >= 64 && safe_base {
                    // SAFETY: `w < wlen` and all 64 bits set => `base + 63 < gens.len()`.
                    unsafe {
                        *words_ptr.add(w) = 0;
                        fill_64_consecutive_node_ids(base, gens_ptr, out_ptr);
                        out_ptr = out_ptr.add(64);
                    }
                    written += 64;
                    w += 1;
                    continue;
                }
                if rem >= 64 {
                    // SAFETY: `w < wlen`.
                    unsafe {
                        *words_ptr.add(w) = 0;
                    }
                    if safe_base {
                        if (word as u32) == u32::MAX {
                            // SAFETY: low 32 bits all set => `base + 31 < gens.len()`.
                            unsafe {
                                fill_32_consecutive_node_ids(base, gens_ptr, out_ptr);
                                out_ptr = out_ptr.add(32);
                            }
                            written += 32;
                            word &= !0xFFFF_FFFFu64;
                        }
                        if (word >> 32) == u32::MAX as u64 {
                            // SAFETY: high 32 bits all set => `base + 63 < gens.len()`.
                            unsafe {
                                fill_32_consecutive_node_ids(base | 32, gens_ptr, out_ptr);
                                out_ptr = out_ptr.add(32);
                            }
                            written += 32;
                            word &= 0xFFFF_FFFFu64;
                        }
                        while word != 0 {
                            let tz0 = word.trailing_zeros();
                            let w1 = word & (word - 1);
                            let slot0 = base | tz0;
                            if w1 != 0 {
                                let tz1 = w1.trailing_zeros();
                                word = w1 & (w1 - 1);
                                let slot1 = base | tz1;
                                // SAFETY: both set bits `< gens.len()`, `safe_base` ensures `slot <= SLOT_MASK`.
                                unsafe {
                                    let g0 = *gens_ptr.add(slot0 as usize);
                                    let g1 = *gens_ptr.add(slot1 as usize);
                                    out_ptr.write(NodeId::new(
                                        (((g0 & GEN_MASK_U8) as u32) << GEN_SHIFT) | slot0,
                                    ));
                                    out_ptr.add(1).write(NodeId::new(
                                        (((g1 & GEN_MASK_U8) as u32) << GEN_SHIFT) | slot1,
                                    ));
                                    out_ptr = out_ptr.add(2);
                                }
                                written += 2;
                            } else {
                                // SAFETY: set bit `< gens.len()`.
                                unsafe {
                                    let g0 = *gens_ptr.add(slot0 as usize);
                                    out_ptr.write(NodeId::new(
                                        (((g0 & GEN_MASK_U8) as u32) << GEN_SHIFT) | slot0,
                                    ));
                                    out_ptr = out_ptr.add(1);
                                }
                                written += 1;
                                break;
                            }
                        }
                    } else {
                        while word != 0 {
                            let tz = word.trailing_zeros();
                            word &= word - 1;
                            let slot = base | tz;
                            // SAFETY: set bit `< gens.len()` and `written < take`.
                            unsafe {
                                let g = *gens_ptr.add(slot as usize);
                                out_ptr.write(NodeId::from_slot(slot, g));
                                out_ptr = out_ptr.add(1);
                            }
                            written += 1;
                        }
                    }
                } else {
                    if safe_base && rem >= 32 && (word as u32) == u32::MAX {
                        // SAFETY: low 32 bits all set and `rem >= 32`.
                        unsafe {
                            fill_32_consecutive_node_ids(base, gens_ptr, out_ptr);
                            out_ptr = out_ptr.add(32);
                        }
                        written += 32;
                        word &= !0xFFFF_FFFFu64;
                    }
                    while word != 0 && written < take {
                        let tz = word.trailing_zeros();
                        word &= word - 1;
                        let slot = base | tz;
                        // SAFETY: set bit `< gens.len()` and `written < take`.
                        unsafe {
                            let g = *gens_ptr.add(slot as usize);
                            out_ptr.write(NodeId::from_slot(slot, g));
                            out_ptr = out_ptr.add(1);
                        }
                        written += 1;
                    }
                    // SAFETY: `w < wlen`.
                    unsafe {
                        *words_ptr.add(w) = word;
                    }
                    if written == take {
                        self.min_word = if word != 0 { w } else { w + 1 };
                        self.len -= take;
                        return take;
                    }
                }
            }
            w += 1;
        }
        self.min_word = w;
        self.len -= written;
        written
    }

    /// Clear every free bit at slot index `>= new_len` and shrink `words`
    /// accordingly, preserving exact `len` and `min_word` invariants. Used
    /// when trailing `None` slots are truncated from `DomTreeInner::nodes`.
    pub(crate) fn truncate_from(&mut self, new_len: usize) {
        let full_words = new_len >> 6;
        if full_words >= self.words.len() {
            return;
        }
        let rem_bits = new_len & 63;
        let mut removed = 0usize;
        if rem_bits != 0 {
            let keep_mask = (1u64 << rem_bits) - 1;
            let tail = self.words[full_words] & !keep_mask;
            removed += tail.count_ones() as usize;
            self.words[full_words] &= keep_mask;
            for &w in &self.words[full_words + 1..] {
                removed += w.count_ones() as usize;
            }
            self.words.truncate(full_words + 1);
        } else {
            for &w in &self.words[full_words..] {
                removed += w.count_ones() as usize;
            }
            self.words.truncate(full_words);
        }
        self.len -= removed;
        if self.min_word > self.words.len() {
            self.min_word = self.words.len();
        }
    }

    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[allow(dead_code)]
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.words.clear();
        self.min_word = 0;
        self.len = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::FreeSlotBitmap;

    #[test]
    fn lowest_slot_ordering_and_duplicate_idempotency() {
        let mut bm = FreeSlotBitmap::new();
        assert!(bm.is_empty());
        assert_eq!(bm.len(), 0);
        assert_eq!(bm.pop(), None);

        for &s in &[65535u32, 4096, 65, 64, 63, 0, 64, 0, 4096, 65535, 128, 63] {
            bm.push(s);
        }
        assert_eq!(bm.len(), 7);
        assert!(!bm.is_empty());

        let mut popped = Vec::new();
        while let Some(s) = bm.pop() {
            popped.push(s);
        }
        assert_eq!(popped, vec![0, 63, 64, 65, 128, 4096, 65535]);
        assert!(bm.is_empty());
        assert_eq!(bm.pop(), None);
    }

    #[test]
    fn empty_repopulate_and_min_word_tracking() {
        let mut bm = FreeSlotBitmap::new();
        bm.push(4096);
        assert_eq!(bm.pop(), Some(4096));
        assert!(bm.is_empty());

        // Pushing a much higher slot after emptying must not scan from word 0.
        bm.push(65535);
        assert_eq!(bm.len(), 1);
        assert_eq!(bm.pop(), Some(65535));
        assert!(bm.is_empty());

        // Push high, pop partial, then push low below min_word.
        bm.push(1024);
        bm.push(1025);
        assert_eq!(bm.pop(), Some(1024));
        bm.push(3);
        bm.push(63);
        bm.push(64);
        assert_eq!(bm.pop(), Some(3));
        assert_eq!(bm.pop(), Some(63));
        assert_eq!(bm.pop(), Some(64));
        assert_eq!(bm.pop(), Some(1025));
        assert_eq!(bm.pop(), None);
    }

    #[test]
    fn pop_n_with_across_word_boundaries_and_clear() {
        let mut bm = FreeSlotBitmap::new();
        bm.reserve_slots(200);
        for s in (0..150u32).rev() {
            if s % 3 == 0 || s == 63 || s == 64 || s == 65 {
                bm.push(s);
            }
        }
        let total = bm.len();
        let mut first_half = Vec::new();
        let n1 = bm.pop_n_with(20, |s| first_half.push(s));
        assert_eq!(n1, 20);
        assert_eq!(bm.len(), total - 20);

        let mut rest = Vec::new();
        let n2 = bm.pop_n_with(1000, |s| rest.push(s));
        assert_eq!(n2, total - 20);
        assert!(bm.is_empty());

        let mut all = first_half;
        all.extend(rest);
        assert!(all.windows(2).all(|w| w[0] < w[1]));
        assert!(all.contains(&0));
        assert!(all.contains(&63));
        assert!(all.contains(&64));
        assert!(all.contains(&65));

        bm.push(10);
        bm.push(200);
        bm.clear();
        assert!(bm.is_empty());
        assert_eq!(bm.pop(), None);
        bm.push(5);
        assert_eq!(bm.pop(), Some(5));
    }

    #[test]
    fn truncate_from_clears_tail_bits_and_preserves_len_and_order() {
        let mut bm = FreeSlotBitmap::new();
        for &s in &[1u32, 63, 64, 65, 127, 128, 500] {
            bm.push(s);
        }
        assert_eq!(bm.len(), 7);
        bm.truncate_from(65);
        assert_eq!(bm.len(), 3);
        let mut rem = Vec::new();
        while let Some(s) = bm.pop() {
            rem.push(s);
        }
        assert_eq!(rem, vec![1, 63, 64]);
        assert!(bm.is_empty());

        for &s in &[0u32, 63, 64, 192] {
            bm.push(s);
        }
        bm.truncate_from(64);
        assert_eq!(bm.len(), 2);
        assert_eq!(bm.pop(), Some(0));
        assert_eq!(bm.pop(), Some(63));
        assert_eq!(bm.pop(), None);
    }

    #[test]
    fn pop_n_into_node_ids_matches_scalar_full_partial_and_high_gens() {
        use super::super::NodeId;
        let mut bm = FreeSlotBitmap::new();
        // Mix full 64-slot words (0..64, 64..128, 256..320) with sparse words (128..192).
        for s in 0..128u32 {
            bm.push(s);
        }
        for s in (128..192u32).step_by(3) {
            bm.push(s);
        }
        for s in 256..320u32 {
            bm.push(s);
        }
        let gens: Vec<u8> = (0..384u32).map(|i| ((i * 7 + 3) & 0xff) as u8).collect();
        let mut out: Vec<NodeId> = Vec::with_capacity(bm.len());
        let first = unsafe {
            bm.pop_n_into_node_ids(150, &gens, out.spare_capacity_mut().as_mut_ptr().cast())
        };
        unsafe {
            out.set_len(first);
        }
        assert_eq!(first, 150);

        let mut out2: Vec<NodeId> = Vec::with_capacity(200);
        let rest = unsafe {
            bm.pop_n_into_node_ids(200, &gens, out2.spare_capacity_mut().as_mut_ptr().cast())
        };
        unsafe {
            out2.set_len(rest);
        }
        out.extend_from_slice(&out2);
        assert!(bm.is_empty());

        let mut expected = Vec::new();
        for s in 0..128u32 {
            expected.push(NodeId::from_slot(s, gens[s as usize]));
        }
        for s in (128..192u32).step_by(3) {
            expected.push(NodeId::from_slot(s, gens[s as usize]));
        }
        for s in 256..320u32 {
            expected.push(NodeId::from_slot(s, gens[s as usize]));
        }
        assert_eq!(out, expected);
    }

    #[test]
    fn wave25e1_pop_n_into_node_ids_half_words_and_2bit_unrolled_exact() {
        use super::super::NodeId;
        let mut bm = FreeSlotBitmap::new();
        // Low 32 bits full + sparse high 32 bits in word 0.
        for s in 0..32u32 {
            bm.push(s);
        }
        for &s in &[35u32, 40, 41, 63] {
            bm.push(s);
        }
        // Sparse low 32 bits + high 32 bits full in word 1.
        for &s in &[64u32, 66, 79, 95] {
            bm.push(s);
        }
        for s in 96..128u32 {
            bm.push(s);
        }
        // Odd count of sparse bits in word 2 (tests odd trailing bit after 2-bit unroll).
        for &s in &[129u32, 130, 145, 170, 191] {
            bm.push(s);
        }
        let gens: Vec<u8> = (0..256u32).map(|i| ((i * 13 + 5) & 0xff) as u8).collect();
        let total = bm.len();
        let mut out: Vec<NodeId> = Vec::with_capacity(total);
        // Pop in chunks that cross 32-bit half-word and 64-bit word boundaries.
        for &chunk in &[33usize, 10, 34, total] {
            let start = out.len();
            let got = unsafe { bm.pop_n_into_node_ids(chunk, &gens, out.as_mut_ptr().add(start)) };
            unsafe {
                out.set_len(start + got);
            }
        }
        assert!(bm.is_empty());

        let mut expected = Vec::new();
        for s in 0..32u32 {
            expected.push(NodeId::from_slot(s, gens[s as usize]));
        }
        for &s in &[35u32, 40, 41, 63, 64, 66, 79, 95] {
            expected.push(NodeId::from_slot(s, gens[s as usize]));
        }
        for s in 96..128u32 {
            expected.push(NodeId::from_slot(s, gens[s as usize]));
        }
        for &s in &[129u32, 130, 145, 170, 191] {
            expected.push(NodeId::from_slot(s, gens[s as usize]));
        }
        assert_eq!(out, expected);
    }
}
