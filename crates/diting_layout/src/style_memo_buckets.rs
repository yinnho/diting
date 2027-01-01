//! Persistent per-node rule buckets (`NodeRuleStore` + `CachedNodeBuckets`)
//! split out of [`super`] to keep `style_memo.rs` well below the 1,500-line
//! god-file cap.

use diting_css::ParsedRule;
use rustc_hash::FxHashMap;

/// Slot-shifted flat CSR (with lazy copy-on-write overrides for mutated slots)
/// or sparse per-node normal rule bucket storage so cold builds allocate 2 flat
/// vectors instead of O(nodes) heap `Vec`s while incremental patches mutate
/// only touched slots in O(dirty).
pub(crate) enum NodeRuleStore {
    Empty,
    ShiftedCsr {
        base: usize,
        offsets: Vec<u32>,
        entries: Vec<(usize, u32)>,
        overrides: FxHashMap<u32, Vec<(usize, u32)>>,
    },
    Sparse(FxHashMap<u32, Vec<(usize, u32)>>),
}

impl NodeRuleStore {
    fn from_sets(
        rules_len: usize,
        sets: &diting_dom::selector::RuleMatchSets,
        rule_to_compact: Option<&[u32]>,
    ) -> Self {
        let mut min_slot = usize::MAX;
        let mut max_slot = 0usize;
        let mut total_normal = 0usize;
        let mult_vec: Vec<u32> = if let Some(r2c) = rule_to_compact {
            let max_ci = r2c
                .iter()
                .copied()
                .filter(|&c| c != u32::MAX)
                .max()
                .map_or(0, |m| m as usize + 1);
            let mut m = vec![0u32; max_ci];
            for &ci in r2c {
                if ci != u32::MAX {
                    m[ci as usize] += 1;
                }
            }
            m
        } else {
            Vec::new()
        };
        for (&ci, hits) in &sets.hits {
            let mult = if rule_to_compact.is_some() {
                mult_vec.get(ci).copied().unwrap_or(0) as usize
            } else {
                1
            };
            if mult == 0 || hits.is_empty() {
                continue;
            }
            total_normal += hits.len() * mult;
            for &(slot, _) in hits {
                min_slot = min_slot.min(slot);
                max_slot = max_slot.max(slot);
            }
        }
        if total_normal == 0 {
            return Self::Empty;
        }
        let lookup_key = |ri: usize| -> Option<usize> {
            match rule_to_compact {
                Some(r2c) => (r2c[ri] != u32::MAX).then_some(r2c[ri] as usize),
                None => Some(ri),
            }
        };
        let span = max_slot - min_slot + 1;
        if span <= total_normal.saturating_mul(8).max(1024) {
            let mut offsets = vec![0u32; span + 1];
            for (&ci, hits) in &sets.hits {
                let c = if rule_to_compact.is_some() {
                    mult_vec.get(ci).copied().unwrap_or(0)
                } else {
                    1
                };
                if c == 0 {
                    continue;
                }
                for &(slot, _) in hits {
                    offsets[slot - min_slot + 1] += c;
                }
            }
            for i in 0..span {
                offsets[i + 1] += offsets[i];
            }
            let mut entries = vec![(0usize, 0u32); total_normal];
            for ri in 0..rules_len {
                if let Some(key) = lookup_key(ri)
                    && let Some(hits) = sets.hits.get(&key)
                {
                    for &(slot, spec) in hits {
                        let rel = slot - min_slot;
                        let at = offsets[rel] as usize;
                        entries[at] = (ri, spec);
                        offsets[rel] = (at + 1) as u32;
                    }
                }
            }
            offsets.copy_within(0..span, 1);
            offsets[0] = 0;
            Self::ShiftedCsr {
                base: min_slot,
                offsets,
                entries,
                overrides: FxHashMap::default(),
            }
        } else {
            let mut map: FxHashMap<u32, Vec<(usize, u32)>> =
                FxHashMap::with_capacity_and_hasher(total_normal.min(4096), Default::default());
            for ri in 0..rules_len {
                if let Some(key) = lookup_key(ri)
                    && let Some(hits) = sets.hits.get(&key)
                {
                    for &(slot, spec) in hits {
                        map.entry(slot as u32).or_default().push((ri, spec));
                    }
                }
            }
            Self::Sparse(map)
        }
    }

    #[inline]
    fn get(&self, slot: usize) -> &[(usize, u32)] {
        match self {
            Self::Empty => &[],
            Self::ShiftedCsr {
                base,
                offsets,
                entries,
                overrides,
            } => {
                if !overrides.is_empty()
                    && let Some(v) = overrides.get(&(slot as u32))
                {
                    return v.as_slice();
                }
                if slot < *base {
                    return &[];
                }
                let rel = slot - *base;
                if rel + 1 >= offsets.len() {
                    return &[];
                }
                &entries[offsets[rel] as usize..offsets[rel + 1] as usize]
            }
            Self::Sparse(map) => map.get(&(slot as u32)).map_or(&[], Vec::as_slice),
        }
    }

    #[inline]
    fn get_mut(&mut self, slot: usize) -> Option<&mut Vec<(usize, u32)>> {
        match self {
            Self::Empty => None,
            Self::ShiftedCsr {
                base,
                offsets,
                entries,
                overrides,
            } => {
                let k = slot as u32;
                if overrides.contains_key(&k) {
                    return overrides.get_mut(&k);
                }
                if slot < *base {
                    return None;
                }
                let rel = slot - *base;
                if rel + 1 >= offsets.len() {
                    return None;
                }
                let s = offsets[rel] as usize;
                let e = offsets[rel + 1] as usize;
                if s == e {
                    return None;
                }
                Some(overrides.entry(k).or_insert_with(|| entries[s..e].to_vec()))
            }
            Self::Sparse(map) => map.get_mut(&(slot as u32)),
        }
    }

    #[inline]
    fn clear_slot(&mut self, slot: usize) {
        match self {
            Self::Empty => {}
            Self::ShiftedCsr {
                base,
                offsets,
                overrides,
                ..
            } => {
                let k = slot as u32;
                if let Some(v) = overrides.get_mut(&k) {
                    v.clear();
                } else if slot >= *base {
                    let rel = slot - *base;
                    if rel + 1 < offsets.len() && offsets[rel] != offsets[rel + 1] {
                        overrides.insert(k, Vec::new());
                    }
                }
            }
            Self::Sparse(map) => {
                map.remove(&(slot as u32));
            }
        }
    }

    fn entry_mut(&mut self, slot: usize) -> &mut Vec<(usize, u32)> {
        self.entry_mut_with_extra(slot, 0)
    }

    fn reserve_overrides(&mut self, extra_slots: usize) {
        if extra_slots == 0 {
            return;
        }
        match self {
            Self::Empty => {
                *self = Self::Sparse(FxHashMap::with_capacity_and_hasher(
                    extra_slots,
                    Default::default(),
                ));
            }
            Self::ShiftedCsr { overrides, .. } => {
                overrides.reserve(extra_slots);
            }
            Self::Sparse(map) => {
                map.reserve(extra_slots);
            }
        }
    }

    fn entry_mut_with_extra(&mut self, slot: usize, extra: usize) -> &mut Vec<(usize, u32)> {
        if matches!(self, Self::Empty) {
            *self = Self::Sparse(FxHashMap::default());
        }
        match self {
            Self::ShiftedCsr {
                base,
                offsets,
                entries,
                overrides,
            } => overrides.entry(slot as u32).or_insert_with(|| {
                if slot >= *base {
                    let rel = slot - *base;
                    if rel + 1 < offsets.len() {
                        let slice = &entries[offsets[rel] as usize..offsets[rel + 1] as usize];
                        let mut v = Vec::with_capacity(slice.len() + extra);
                        v.extend_from_slice(slice);
                        return v;
                    }
                }
                Vec::with_capacity(extra)
            }),
            Self::Sparse(map) => map
                .entry(slot as u32)
                .or_insert_with(|| Vec::with_capacity(extra)),
            Self::Empty => unreachable!(),
        }
    }

    pub(crate) fn total_entries(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::ShiftedCsr {
                base,
                offsets,
                entries,
                overrides,
            } => {
                let mut total = entries.len();
                for (&k, v) in overrides {
                    let slot = k as usize;
                    let orig = if slot >= *base && slot - *base + 1 < offsets.len() {
                        let rel = slot - *base;
                        (offsets[rel + 1] - offsets[rel]) as usize
                    } else {
                        0
                    };
                    total = total + v.len() - orig;
                }
                total
            }
            Self::Sparse(map) => map.values().map(Vec::len).sum(),
        }
    }
}

/// Persistent per-node rule buckets cached on [`super::StyleMemo`] so
/// incremental cascades patch only the mutated node slots instead of iterating
/// all matched rules and rebuilding CSR buckets from scratch on every flush.
pub(crate) struct CachedNodeBuckets {
    pub(crate) css_key: u64,
    pub(crate) rules_len: usize,
    pub(crate) match_rev: u64,
    pub(crate) node_rules: NodeRuleStore,
    pub(crate) node_pseudo: [FxHashMap<u32, Vec<(usize, u32)>>; 2],
    pseudo_bloom: [[u64; 32]; 2],
    pub(crate) pseudo_content_rule: Vec<bool>,
    pub(crate) has_pseudo: bool,
    pub(crate) matched_rule_sets_len: usize,
    touched_normal: Vec<usize>,
    touched_pseudo: [Vec<u32>; 2],
}

fn rule_declares_content_or_counter_memo(rule: &ParsedRule) -> bool {
    rule.parsed_decls().iter().any(|d| {
        !d.is_custom
            && matches!(
                d.name.as_str(),
                "content" | "counter-reset" | "counter-increment"
            )
    })
}

impl CachedNodeBuckets {
    pub(crate) fn build_from_sets(
        css_key: u64,
        rules: &[ParsedRule],
        match_rev: u64,
        sets: &diting_dom::selector::RuleMatchSets,
    ) -> Self {
        Self::build_from_sets_mapped(css_key, rules, match_rev, sets, None)
    }

    pub(crate) fn build_from_sets_mapped(
        css_key: u64,
        rules: &[ParsedRule],
        match_rev: u64,
        sets: &diting_dom::selector::RuleMatchSets,
        rule_to_compact: Option<&[u32]>,
    ) -> Self {
        let node_rules = NodeRuleStore::from_sets(rules.len(), sets, rule_to_compact);
        let mut node_pseudo: [FxHashMap<u32, Vec<(usize, u32)>>; 2] =
            [FxHashMap::default(), FxHashMap::default()];
        let mut pseudo_bloom = [[0u64; 32]; 2];
        let mut pseudo_content_rule = Vec::new();
        let mut has_any_pseudo_hit = false;

        // Skip pseudo scan completely when no rule produced pseudo hits; when
        // sparse and unmapped, iterate sorted keys directly instead of probing
        // `sets.pseudo_hits` for every rule in the stylesheet.
        if !sets.pseudo_hits.is_empty() {
            let mut est_slots = [0usize; 2];
            for slots in sets.pseudo_hits.values() {
                est_slots[0] += slots[0].len();
                est_slots[1] += slots[1].len();
            }
            if est_slots[0] > 0 {
                node_pseudo[0].reserve(est_slots[0].min(2048));
            }
            if est_slots[1] > 0 {
                node_pseudo[1].reserve(est_slots[1].min(2048));
            }
            let mut push_slots = |ri: usize, slots: &[Vec<(usize, u32)>; 2]| {
                for (kind, hits) in slots.iter().enumerate() {
                    if !hits.is_empty() {
                        has_any_pseudo_hit = true;
                        for &(slot, spec) in hits {
                            pseudo_bloom[kind][(slot >> 6) & 31] |= 1u64 << (slot & 63);
                            node_pseudo[kind]
                                .entry(slot as u32)
                                .or_insert_with(|| Vec::with_capacity(2))
                                .push((ri, spec));
                        }
                    }
                }
            };
            if rule_to_compact.is_none() && sets.pseudo_hits.len().saturating_mul(4) < rules.len() {
                let mut keys: Vec<usize> = sets.pseudo_hits.keys().copied().collect();
                keys.sort_unstable();
                for ri in keys {
                    if ri < rules.len()
                        && let Some(slots) = sets.pseudo_hits.get(&ri)
                    {
                        push_slots(ri, slots);
                    }
                }
            } else {
                for ri in 0..rules.len() {
                    let key = match rule_to_compact {
                        Some(r2c) => {
                            let ci = r2c[ri];
                            if ci == u32::MAX {
                                continue;
                            }
                            ci as usize
                        }
                        None => ri,
                    };
                    if let Some(slots) = sets.pseudo_hits.get(&key) {
                        push_slots(ri, slots);
                    }
                }
            }
        }
        let mut has_pseudo = false;
        if has_any_pseudo_hit {
            let mut checked = vec![0u8; rules.len()];
            let mut any_content = false;
            for map in &node_pseudo {
                for vec in map.values() {
                    for &(ri, _) in vec.iter() {
                        let h = match checked[ri] {
                            0 => {
                                let v = rule_declares_content_or_counter_memo(&rules[ri]);
                                checked[ri] = if v { 2 } else { 1 };
                                v
                            }
                            s => s == 2,
                        };
                        if h {
                            any_content = true;
                        }
                    }
                }
            }
            if any_content {
                has_pseudo = true;
                pseudo_content_rule = checked.into_iter().map(|s| s == 2).collect();
            }
        }
        Self {
            css_key,
            rules_len: rules.len(),
            match_rev,
            node_rules,
            node_pseudo,
            pseudo_bloom,
            pseudo_content_rule,
            has_pseudo,
            matched_rule_sets_len: sets.hits.len(),
            touched_normal: Vec::new(),
            touched_pseudo: [Vec::new(), Vec::new()],
        }
    }

    pub(crate) fn apply_patch_op_mapped(
        &mut self,
        opcode: u8,
        arg1: &[usize],
        arg2: &[usize],
        triples: &[(usize, usize, u32)],
        rules: &[ParsedRule],
        compact: &crate::style_tree_full::CompactRuleMap,
    ) {
        if compact.is_identity || opcode == 0 {
            self.apply_patch_op(opcode, arg1, arg2, triples, rules);
            return;
        }
        match opcode {
            1 => {
                let cap: usize = arg1.iter().map(|&ci| compact.group_for(ci).len()).sum();
                let mut expanded = Vec::with_capacity(cap);
                for &ci in arg1 {
                    expanded.extend_from_slice(compact.group_for(ci));
                }
                expanded.sort_unstable();
                self.apply_patch_op(1, &expanded, arg2, &[], rules);
            }
            2..=4 => {
                let cap: usize = triples
                    .iter()
                    .map(|&(_, ci, _)| compact.group_for(ci).len())
                    .sum();
                let mut expanded = Vec::with_capacity(cap);
                for &(slot, ci, spec) in triples {
                    for &ri in compact.group_for(ci) {
                        expanded.push((slot, ri, spec));
                    }
                }
                self.apply_patch_op(opcode, &[], &[], &expanded, rules);
            }
            _ => {}
        }
    }

    #[inline]
    pub(crate) fn set_rules_len(&mut self, len: usize) {
        self.rules_len = len;
        if !self.pseudo_content_rule.is_empty() && self.pseudo_content_rule.len() < len {
            self.pseudo_content_rule.resize(len, false);
        }
    }

    /// Purge every matched entry whose rule index lies in `[start, end)` from
    /// each slot in `slots` (leaving rules outside `[start, end)` untouched).
    pub(crate) fn purge_rule_range(&mut self, slots: &[usize], start: usize, end: usize) {
        if slots.is_empty() || start >= end {
            return;
        }
        for &slot in slots {
            if let Some(v) = self.node_rules.get_mut(slot) {
                v.retain(|&(ri, _)| ri < start || ri >= end);
            }
            let k = slot as u32;
            for map in &mut self.node_pseudo {
                if let Some(v) = map.get_mut(&k) {
                    v.retain(|&(ri, _)| ri < start || ri >= end);
                    if v.is_empty() {
                        map.remove(&k);
                    }
                }
            }
        }
    }

    /// Build [`CachedNodeBuckets`] directly from outer-document `RuleMatchSets`
    /// (with optional `CompactRuleMap` expansion) plus shadow-root scoped rows
    /// using flat `ShiftedCsr` storage (zero per-node `Vec` allocations and zero
    /// sorting of outer-only slots).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_from_outer_and_shadow_rows(
        css_key: u64,
        rules: &[ParsedRule],
        outer_len: usize,
        match_rev: u64,
        outer_sets: &diting_dom::selector::RuleMatchSets,
        outer_rule_to_compact: Option<&[u32]>,
        shadow_normal_rows: &[(usize, usize, u32)],
        shadow_pseudo_rows: &[Vec<(usize, usize, u32)>; 2],
    ) -> Self {
        let mut min_slot = usize::MAX;
        let mut max_slot = 0usize;
        let mut total_normal = shadow_normal_rows.len();
        let mult_vec: Vec<u32> = if let Some(r2c) = outer_rule_to_compact {
            let max_ci = r2c
                .iter()
                .copied()
                .filter(|&c| c != u32::MAX)
                .max()
                .map_or(0, |m| m as usize + 1);
            let mut m = vec![0u32; max_ci];
            for &ci in r2c {
                if ci != u32::MAX {
                    m[ci as usize] += 1;
                }
            }
            m
        } else {
            Vec::new()
        };
        for (&ci, hits) in &outer_sets.hits {
            let mult = if outer_rule_to_compact.is_some() {
                mult_vec.get(ci).copied().unwrap_or(0) as usize
            } else {
                1
            };
            if mult == 0 || hits.is_empty() {
                continue;
            }
            total_normal += hits.len() * mult;
            for &(slot, _) in hits {
                min_slot = min_slot.min(slot);
                max_slot = max_slot.max(slot);
            }
        }
        for &(slot, _, _) in shadow_normal_rows {
            min_slot = min_slot.min(slot);
            max_slot = max_slot.max(slot);
        }
        let lookup_key = |ri: usize| -> Option<usize> {
            match outer_rule_to_compact {
                Some(r2c) => (r2c[ri] != u32::MAX).then_some(r2c[ri] as usize),
                None => Some(ri),
            }
        };
        let node_rules = if total_normal == 0 {
            NodeRuleStore::Empty
        } else {
            let span = max_slot - min_slot + 1;
            if span <= total_normal.saturating_mul(8).max(1024) {
                let mut offsets = vec![0u32; span + 1];
                for (&ci, hits) in &outer_sets.hits {
                    let c = if outer_rule_to_compact.is_some() {
                        mult_vec.get(ci).copied().unwrap_or(0)
                    } else {
                        1
                    };
                    if c == 0 {
                        continue;
                    }
                    for &(slot, _) in hits {
                        offsets[slot - min_slot + 1] += c;
                    }
                }
                for &(slot, _, _) in shadow_normal_rows {
                    offsets[slot - min_slot + 1] += 1;
                }
                for i in 0..span {
                    offsets[i + 1] += offsets[i];
                }
                let mut entries = vec![(0usize, 0u32); total_normal];
                for ri in 0..outer_len {
                    if let Some(key) = lookup_key(ri)
                        && let Some(hits) = outer_sets.hits.get(&key)
                    {
                        for &(slot, spec) in hits {
                            let rel = slot - min_slot;
                            let at = offsets[rel] as usize;
                            entries[at] = (ri, spec);
                            offsets[rel] = (at + 1) as u32;
                        }
                    }
                }
                let mut shadow_slots: Vec<usize> = Vec::with_capacity(shadow_normal_rows.len());
                for &(slot, ri, spec) in shadow_normal_rows {
                    let rel = slot - min_slot;
                    let at = offsets[rel] as usize;
                    entries[at] = (ri, spec);
                    offsets[rel] = (at + 1) as u32;
                    shadow_slots.push(slot);
                }
                offsets.copy_within(0..span, 1);
                offsets[0] = 0;
                let mut overrides: FxHashMap<u32, Vec<(usize, u32)>> = FxHashMap::default();
                if !shadow_slots.is_empty() {
                    shadow_slots.sort_unstable();
                    shadow_slots.dedup();
                    for slot in shadow_slots {
                        let rel = slot - min_slot;
                        let s = offsets[rel] as usize;
                        let e = offsets[rel + 1] as usize;
                        if e - s > 1 {
                            entries[s..e].sort_unstable_by_key(|&(ri, _)| ri);
                            if entries[s..e].windows(2).any(|w| w[0].0 == w[1].0) {
                                let mut deduped = entries[s..e].to_vec();
                                deduped.dedup_by(|b, a| {
                                    if a.0 == b.0 {
                                        if b.1 > a.1 {
                                            a.1 = b.1;
                                        }
                                        true
                                    } else {
                                        false
                                    }
                                });
                                overrides.insert(slot as u32, deduped);
                            }
                        }
                    }
                }
                NodeRuleStore::ShiftedCsr {
                    base: min_slot,
                    offsets,
                    entries,
                    overrides,
                }
            } else {
                let mut map: FxHashMap<u32, Vec<(usize, u32)>> =
                    FxHashMap::with_capacity_and_hasher(total_normal.min(4096), Default::default());
                for ri in 0..outer_len {
                    if let Some(key) = lookup_key(ri)
                        && let Some(hits) = outer_sets.hits.get(&key)
                    {
                        for &(slot, spec) in hits {
                            map.entry(slot as u32).or_default().push((ri, spec));
                        }
                    }
                }
                let mut shadow_slots: Vec<u32> = Vec::with_capacity(shadow_normal_rows.len());
                for &(slot, ri, spec) in shadow_normal_rows {
                    let k = slot as u32;
                    map.entry(k).or_default().push((ri, spec));
                    shadow_slots.push(k);
                }
                shadow_slots.sort_unstable();
                shadow_slots.dedup();
                for k in shadow_slots {
                    if let Some(v) = map.get_mut(&k)
                        && v.len() > 1
                    {
                        v.sort_unstable_by_key(|&(ri, _)| ri);
                        v.dedup_by_key(|(ri, _)| *ri);
                    }
                }
                NodeRuleStore::Sparse(map)
            }
        };

        let mut node_pseudo: [FxHashMap<u32, Vec<(usize, u32)>>; 2] =
            [FxHashMap::default(), FxHashMap::default()];
        let mut pseudo_bloom = [[0u64; 32]; 2];
        let mut pseudo_content_rule = Vec::new();
        let mut has_any_pseudo = false;
        if !outer_sets.pseudo_hits.is_empty() {
            for ri in 0..outer_len {
                if let Some(key) = lookup_key(ri)
                    && let Some(slots) = outer_sets.pseudo_hits.get(&key)
                {
                    for (kind, hits) in slots.iter().enumerate() {
                        if !hits.is_empty() {
                            has_any_pseudo = true;
                            for &(slot, spec) in hits {
                                pseudo_bloom[kind][(slot >> 6) & 31] |= 1u64 << (slot & 63);
                                node_pseudo[kind]
                                    .entry(slot as u32)
                                    .or_insert_with(|| Vec::with_capacity(2))
                                    .push((ri, spec));
                            }
                        }
                    }
                }
            }
        }
        if !shadow_pseudo_rows[0].is_empty() || !shadow_pseudo_rows[1].is_empty() {
            has_any_pseudo = true;
            for kind in 0..2 {
                let mut touched: Vec<u32> = Vec::with_capacity(shadow_pseudo_rows[kind].len());
                for &(slot, ri, spec) in &shadow_pseudo_rows[kind] {
                    pseudo_bloom[kind][(slot >> 6) & 31] |= 1u64 << (slot & 63);
                    let k = slot as u32;
                    node_pseudo[kind]
                        .entry(k)
                        .or_insert_with(|| Vec::with_capacity(2))
                        .push((ri, spec));
                    touched.push(k);
                }
                touched.sort_unstable();
                touched.dedup();
                for k in touched {
                    if let Some(v) = node_pseudo[kind].get_mut(&k)
                        && v.len() > 1
                    {
                        v.sort_unstable_by_key(|&(ri, _)| ri);
                        v.dedup_by_key(|(ri, _)| *ri);
                    }
                }
            }
        }
        let mut has_pseudo = false;
        if has_any_pseudo {
            let mut checked = vec![0u8; rules.len()];
            let mut any_content = false;
            for map in &node_pseudo {
                for vec in map.values() {
                    for &(ri, _) in vec.iter() {
                        if ri < rules.len() {
                            let h = match checked[ri] {
                                0 => {
                                    let v = rule_declares_content_or_counter_memo(&rules[ri]);
                                    checked[ri] = if v { 2 } else { 1 };
                                    v
                                }
                                s => s == 2,
                            };
                            if h {
                                any_content = true;
                            }
                        }
                    }
                }
            }
            if any_content {
                has_pseudo = true;
                pseudo_content_rule = checked.into_iter().map(|s| s == 2).collect();
            }
        }
        Self {
            css_key,
            rules_len: rules.len(),
            match_rev,
            node_rules,
            node_pseudo,
            pseudo_bloom,
            pseudo_content_rule,
            has_pseudo,
            matched_rule_sets_len: outer_sets.hits.len(),
            touched_normal: Vec::new(),
            touched_pseudo: [Vec::new(), Vec::new()],
        }
    }

    pub(crate) fn apply_patch_op(
        &mut self,
        opcode: u8,
        arg1: &[usize],
        arg2: &[usize],
        triples: &[(usize, usize, u32)],
        rules: &[ParsedRule],
    ) {
        match opcode {
            // 0: PurgeAll(slots)
            0 => {
                for &slot in arg1 {
                    self.node_rules.clear_slot(slot);
                    let k = slot as u32;
                    self.node_pseudo[0].remove(&k);
                    self.node_pseudo[1].remove(&k);
                }
            }
            // 1: PurgeRules(sorted_rules, slots)
            1 => {
                for &slot in arg2 {
                    if let Some(v) = self.node_rules.get_mut(slot) {
                        v.retain(|&(ri, _)| arg1.binary_search(&ri).is_err());
                    }
                    let k = slot as u32;
                    for map in &mut self.node_pseudo {
                        if let Some(v) = map.get_mut(&k) {
                            v.retain(|&(ri, _)| arg1.binary_search(&ri).is_err());
                            if v.is_empty() {
                                map.remove(&k);
                            }
                        }
                    }
                }
            }
            // 2: AddNormal((slot, ri, spec))
            2 => {
                if triples.len() >= 32 {
                    let mut counts: FxHashMap<u32, u32> = FxHashMap::default();
                    for &(slot, _, _) in triples {
                        *counts.entry(slot as u32).or_insert(0) += 1;
                    }
                    self.node_rules.reserve_overrides(counts.len());
                    for (&slot_u32, &extra) in &counts {
                        let v = self
                            .node_rules
                            .entry_mut_with_extra(slot_u32 as usize, extra as usize);
                        v.reserve(extra as usize);
                    }
                }
                for &(slot, ri, spec) in triples {
                    let v = self.node_rules.entry_mut(slot);
                    if v.last().is_some_and(|&(prev, _)| prev >= ri) {
                        self.touched_normal.push(slot);
                    }
                    v.push((ri, spec));
                }
            }
            // 3 / 4: AddPseudoBefore / AddPseudoAfter
            3 | 4 => {
                if triples.is_empty() {
                    return;
                }
                if self.pseudo_content_rule.len() < rules.len() {
                    self.pseudo_content_rule.resize(rules.len(), false);
                }
                let kind = usize::from(opcode == 4);
                for &(slot, ri, spec) in triples {
                    if ri < rules.len() && !self.pseudo_content_rule[ri] {
                        self.pseudo_content_rule[ri] =
                            rule_declares_content_or_counter_memo(&rules[ri]);
                    }
                    let k = slot as u32;
                    self.pseudo_bloom[kind][(slot >> 6) & 31] |= 1u64 << (slot & 63);
                    let v = self.node_pseudo[kind].entry(k).or_default();
                    if v.last().is_some_and(|&(prev, _)| prev >= ri) {
                        self.touched_pseudo[kind].push(k);
                    }
                    v.push((ri, spec));
                }
            }
            _ => {}
        }
    }

    pub(crate) fn finalize_patched(&mut self, new_rev: u64, matched_rule_sets_len: usize) {
        self.match_rev = new_rev;
        self.matched_rule_sets_len = matched_rule_sets_len;
        if !self.touched_normal.is_empty() {
            self.touched_normal.sort_unstable();
            self.touched_normal.dedup();
            for slot in self.touched_normal.drain(..) {
                if let Some(v) = self.node_rules.get_mut(slot) {
                    v.sort_unstable_by_key(|&(ri, _)| ri);
                    v.dedup_by_key(|(ri, _)| *ri);
                }
            }
        }
        for kind in 0..2 {
            if !self.touched_pseudo[kind].is_empty() {
                self.touched_pseudo[kind].sort_unstable();
                self.touched_pseudo[kind].dedup();
                for k in self.touched_pseudo[kind].drain(..) {
                    if let Some(v) = self.node_pseudo[kind].get_mut(&k) {
                        v.sort_unstable_by_key(|&(ri, _)| ri);
                        v.dedup_by_key(|(ri, _)| *ri);
                    }
                }
            }
        }
        self.has_pseudo = !self.node_pseudo[0].is_empty() || !self.node_pseudo[1].is_empty();
    }

    #[inline]
    pub(crate) fn get_normal(&self, slot: usize) -> &[(usize, u32)] {
        self.node_rules.get(slot)
    }

    #[inline]
    pub(crate) fn total_matched_entries(&self) -> usize {
        self.node_rules.total_entries()
    }

    #[inline]
    pub(crate) fn estimated_node_count(&self) -> usize {
        match &self.node_rules {
            NodeRuleStore::Empty => 64,
            NodeRuleStore::ShiftedCsr { offsets, .. } => {
                offsets.len().saturating_sub(1).clamp(64, 32_768)
            }
            NodeRuleStore::Sparse(map) => map.len().clamp(64, 32_768),
        }
    }

    #[inline]
    pub(crate) fn get_pseudo(&self, kind: usize, slot: usize) -> &[(usize, u32)] {
        if (self.pseudo_bloom[kind][(slot >> 6) & 31] & (1u64 << (slot & 63))) == 0 {
            return &[];
        }
        self.node_pseudo[kind]
            .get(&(slot as u32))
            .map_or(&[], Vec::as_slice)
    }
}
