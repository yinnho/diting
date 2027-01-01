//! Flat CSR-shaped rule buckets for one cascade pass, sized `O(rows.len())` so
//! orphan/iframe subtrees or sparse pseudo-element hits never allocate dense
//! tables proportional to `DomTree::node_slot_count()`.
//!
//! Split out of `style_tree_hash.rs` to keep both modules cohesive and well
//! below the 1,500-line god-file cap.

use rustc_hash::FxHashMap;

pub(crate) struct RuleBuckets {
    index: BucketIndex,
    pub(crate) entries: Vec<(usize, u32)>,
}

enum BucketIndex {
    Empty,
    Dense { base: usize, offsets: Vec<u32> },
    Sparse(FxHashMap<u32, (u32, u32)>),
}

impl RuleBuckets {
    pub(crate) fn build(rows: &[(usize, usize, u32)]) -> Self {
        if rows.is_empty() {
            return Self {
                index: BucketIndex::Empty,
                entries: Vec::new(),
            };
        }
        let mut min_slot = usize::MAX;
        let mut max_slot = 0usize;
        for &(slot, _, _) in rows {
            if slot < min_slot {
                min_slot = slot;
            }
            if slot > max_slot {
                max_slot = slot;
            }
        }
        let span = max_slot - min_slot + 1;
        if span <= rows.len().saturating_mul(8).max(1024) {
            let mut offsets = vec![0u32; span + 1];
            for &(slot, _, _) in rows {
                offsets[slot - min_slot + 1] += 1;
            }
            for i in 0..span {
                offsets[i + 1] += offsets[i];
            }
            let mut entries = vec![(0usize, 0u32); rows.len()];
            let mut cursor = offsets[..span].to_vec();
            for &(slot, ri, spec) in rows {
                let rel = slot - min_slot;
                let at = cursor[rel] as usize;
                entries[at] = (ri, spec);
                cursor[rel] = (at + 1) as u32;
            }
            Self {
                index: BucketIndex::Dense {
                    base: min_slot,
                    offsets,
                },
                entries,
            }
        } else {
            let mut counts: FxHashMap<u32, u32> =
                FxHashMap::with_capacity_and_hasher(rows.len().min(4096), Default::default());
            for &(slot, _, _) in rows {
                *counts.entry(slot as u32).or_insert(0) += 1;
            }
            let mut map: FxHashMap<u32, (u32, u32)> =
                FxHashMap::with_capacity_and_hasher(counts.len(), Default::default());
            let mut cursor: FxHashMap<u32, u32> =
                FxHashMap::with_capacity_and_hasher(counts.len(), Default::default());
            let mut running = 0u32;
            for (slot, count) in counts {
                map.insert(slot, (running, running + count));
                cursor.insert(slot, running);
                running += count;
            }
            let mut entries = vec![(0usize, 0u32); rows.len()];
            for &(slot, ri, spec) in rows {
                let cur = cursor.get_mut(&(slot as u32)).expect("slot counted");
                let at = *cur as usize;
                entries[at] = (ri, spec);
                *cur = (at + 1) as u32;
            }
            Self {
                index: BucketIndex::Sparse(map),
                entries,
            }
        }
    }

    #[inline]
    pub(crate) fn get(&self, slot: usize) -> &[(usize, u32)] {
        match &self.index {
            BucketIndex::Empty => &[],
            BucketIndex::Dense { base, offsets } => {
                if slot < *base {
                    return &[];
                }
                let rel = slot - *base;
                if rel + 1 >= offsets.len() {
                    return &[];
                }
                &self.entries[offsets[rel] as usize..offsets[rel + 1] as usize]
            }
            BucketIndex::Sparse(map) => match map.get(&(slot as u32)) {
                Some(&(s, e)) => &self.entries[s as usize..e as usize],
                None => &[],
            },
        }
    }
}
