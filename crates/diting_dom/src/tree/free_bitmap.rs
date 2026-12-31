//! O(1) amortized lowest-slot free-list bitmap for [`super::DomTreeInner`].
//!
//! Replaces `Vec<u32>` + periodic `sort_unstable_by` compaction: every `pop()`
//! hands out the smallest freed arena slot index, keeping allocations packed in
//! L1/L2-hot low slots across benchmark iterations with zero sorting and
//! inherent idempotency against duplicate pushes.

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

    /// Unchecked variant of [`Self::push_reserved_unique`] for hot bulk-free
    /// loops that already asserted `(slot_cap - 1) >> 6 < self.words_len()`.
    ///
    /// # Safety
    /// `(slot as usize) >> 6` MUST be `< self.words.len()`.
    #[inline(always)]
    pub(crate) unsafe fn push_reserved_unique_unchecked(
        &mut self,
        slot: u32,
        min_word: &mut usize,
    ) {
        let s = slot as usize;
        let w = s >> 6;
        let bit = 1u64 << (s & 63);
        debug_assert!(w < self.words.len());
        // SAFETY: caller proved `w < self.words.len()`.
        let word = unsafe { self.words.get_unchecked_mut(w) };
        debug_assert_eq!(*word & bit, 0);
        *word |= bit;
        *min_word = (*min_word).min(w);
    }

    #[inline(always)]
    pub(crate) fn words_len(&self) -> usize {
        self.words.len()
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
        let mut remaining = take;
        let mut w = self.min_word;
        let words = self.words.as_mut_slice();
        let wlen = words.len();
        while remaining > 0 && w < wlen {
            let mut word = words[w];
            if word != 0 {
                let base = (w << 6) as u32;
                if word == u64::MAX && remaining >= 64 {
                    words[w] = 0;
                    for bit in 0..64u32 {
                        f(base | bit);
                    }
                    remaining -= 64;
                    w += 1;
                    continue;
                }
                let cnt = word.count_ones() as usize;
                if cnt <= remaining {
                    words[w] = 0;
                    while word != 0 {
                        let tz = word.trailing_zeros();
                        word &= word - 1;
                        f(base | tz);
                    }
                    remaining -= cnt;
                } else {
                    for _ in 0..remaining {
                        let tz = word.trailing_zeros();
                        word &= word - 1;
                        f(base | tz);
                    }
                    words[w] = word;
                    self.min_word = w;
                    self.len -= take;
                    return take;
                }
            }
            w += 1;
        }
        self.min_word = w;
        let popped = take - remaining;
        self.len -= popped;
        popped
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
}
