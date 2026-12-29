//! Persistent parent-chain scope for CSS custom properties (`--*`).
//!
//! Design systems (GitHub Primer, Tailwind, Material) declare hundreds of
//! custom properties on `:root` and override a handful on descendants.
//! Representing `ComputedStyle::custom` as an `Arc`-linked parent chain turns
//! inheritance into an O(1) refcount bump and per-element overrides into a
//! tiny local overlay map instead of cloning the full ancestor map.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustc_hash::{FxHashMap, FxHashSet};

/// Maximum parent-chain depth before flattening into a fresh root scope.
/// Bounds worst-case `get()` lookup to O(MAX_CHAIN_DEPTH) on deep trees.
const MAX_CHAIN_DEPTH: u16 = 24;

/// Number of active [`with_custom_props_eq_memo`] scopes across threads.
/// Checked with a single relaxed load before touching TLS `EQ_MEMO` so
/// comparisons outside diff passes pay zero `_tlv_get_addr` / `RefCell` cost.
static EQ_MEMO_DEPTH: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Scoped `(old_ptr, new_ptr) -> eq` cache active only during a
    /// `StyleTree` diff pass where all compared `Arc<CustomScope>` pointers
    /// remain alive until the guard drops (preventing pointer-reuse ABA).
    static EQ_MEMO: RefCell<Option<FxHashMap<(usize, usize), bool>>> = const { RefCell::new(None) };
}

struct EqMemoGuard {
    prev: Option<FxHashMap<(usize, usize), bool>>,
}

impl Drop for EqMemoGuard {
    fn drop(&mut self) {
        EQ_MEMO.with(|m| {
            *m.borrow_mut() = self.prev.take();
        });
        EQ_MEMO_DEPTH.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Run `f` with a scoped `(Arc_ptr_a, Arc_ptr_b) -> bool` memo table for
/// [`CustomProps::eq`]. Caller MUST guarantee that all `CustomProps` compared
/// inside `f` stay alive for the duration of `f` so freed addresses cannot be
/// reused while the memo is active.
pub fn with_custom_props_eq_memo<R>(f: impl FnOnce() -> R) -> R {
    EQ_MEMO_DEPTH.fetch_add(1, Ordering::Relaxed);
    let prev = EQ_MEMO.with(|m| {
        m.borrow_mut()
            .replace(FxHashMap::with_capacity_and_hasher(64, Default::default()))
    });
    let _guard = EqMemoGuard { prev };
    f()
}

#[inline]
fn value_has_revert_ci(s: &str) -> bool {
    s.as_bytes()
        .windows(6)
        .any(|w| w.eq_ignore_ascii_case(b"revert"))
}

/// Deterministic order-independent SplitMix64-mixed hash for one `(name, value)`
/// custom-property entry so `CustomScope` maintains O(1) `(len, sum, xor)`
/// content digests across overlay chains without iterating inherited maps.
#[inline]
fn entry_digest_hash(key: &str, val: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in key.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= 0xff;
    h = h.wrapping_mul(0x0000_0100_0000_01b3);
    for &b in val.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

#[inline]
fn apply_digest_delta(
    len: &mut usize,
    sum: &mut u64,
    xor: &mut u64,
    key: &str,
    old_val: Option<&str>,
    new_val: Option<&str>,
) {
    if old_val == new_val {
        return;
    }
    if let Some(ov) = old_val {
        let e = entry_digest_hash(key, ov);
        *len = len.saturating_sub(1);
        *sum = sum.wrapping_sub(e);
        *xor ^= e.rotate_left(17);
    }
    if let Some(nv) = new_val {
        let e = entry_digest_hash(key, nv);
        *len += 1;
        *sum = sum.wrapping_add(e);
        *xor ^= e.rotate_left(17);
    }
}

#[derive(Debug)]
struct CustomScope {
    parent: Option<Arc<CustomScope>>,
    /// `Some(v)` binds `--k` to `v`; `None` is a tombstone masking any
    /// ancestor binding (for removed or `inherits: false` `@property` names).
    /// Invariant: root scopes (`parent.is_none()`) never store `None` entries.
    local: FxHashMap<String, Option<String>>,
    /// Number of effective (non-shadowed, non-tombstoned) bindings in this chain.
    effective_len: usize,
    /// Additive component of the order-independent 128-bit content digest.
    hash_sum: u64,
    /// Rotated-XOR component of the order-independent 128-bit content digest.
    hash_xor: u64,
    /// Chain depth (root scope = 1).
    depth: u16,
    /// Conservative over-approximation: true if any value written in this
    /// scope or an ancestor contains ASCII-case-insensitive `"revert"`.
    /// Fits inside alignment padding after `depth`.
    may_contain_revert: bool,
}

/// Persistent parent-chain custom-property map (`--*`).
#[derive(Clone, Default, Debug)]
pub struct CustomProps(Option<Arc<CustomScope>>);

/// Iterator over effective `(name, value)` pairs of a [`CustomProps`] chain.
pub enum CustomPropsIter<'a> {
    Empty,
    Single(std::collections::hash_map::Iter<'a, String, Option<String>>),
    Chained(std::vec::IntoIter<(&'a String, &'a String)>),
}

impl<'a> Iterator for CustomPropsIter<'a> {
    type Item = (&'a String, &'a String);

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Empty => None,
            Self::Single(it) => it.find_map(|(k, v)| v.as_ref().map(|val| (k, val))),
            Self::Chained(it) => it.next(),
        }
    }
}

/// Iterator over effective values of a [`CustomProps`] chain.
pub struct CustomPropsValues<'a>(CustomPropsIter<'a>);

impl<'a> Iterator for CustomPropsValues<'a> {
    type Item = &'a String;

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(_, v)| v)
    }
}

impl CustomProps {
    /// Create an empty custom-property map (zero allocation).
    pub fn new() -> Self {
        Self(None)
    }

    /// Look up the effective value of `key`, walking up the parent chain.
    /// Returns `None` immediately on a tombstone masking an ancestor binding.
    pub fn get(&self, key: &str) -> Option<&String> {
        let mut cur = self.0.as_deref();
        while let Some(scope) = cur {
            if let Some(entry) = scope.local.get(key) {
                return entry.as_ref();
            }
            cur = scope.parent.as_deref();
        }
        None
    }

    /// True if `key` has an effective (non-tombstoned) binding.
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// True when both instances share the exact same underlying scope pointer
    /// (or both are empty `None`).
    pub fn ptr_eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Conservative O(1) gate for the cascade's `revert` / `revert-layer` scan:
    /// false guarantees no effective value in the chain contains `"revert"`.
    pub(crate) fn may_contain_revert(&self) -> bool {
        self.0.as_deref().is_some_and(|s| s.may_contain_revert)
    }

    /// O(1) order-independent content digest `(effective_len, sum, xor)` over
    /// all effective `(name, value)` bindings in the chain, invariant across
    /// different overlay/flattening topologies.
    #[inline]
    pub fn content_digest(&self) -> (usize, u64, u64) {
        self.0
            .as_deref()
            .map_or((0, 0, 0), |s| (s.effective_len, s.hash_sum, s.hash_xor))
    }

    /// True if there are no effective (non-tombstoned) custom properties (O(1)).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of effective (non-shadowed, non-tombstoned) entries (O(1)).
    #[inline]
    pub fn len(&self) -> usize {
        self.0.as_deref().map_or(0, |s| s.effective_len)
    }

    /// Iterate over all effective `(name, value)` pairs.
    /// Zero-allocation fast path when empty or backed by a single root scope.
    pub fn iter(&self) -> CustomPropsIter<'_> {
        let Some(top) = self.0.as_deref() else {
            return CustomPropsIter::Empty;
        };
        if top.parent.is_none() {
            return CustomPropsIter::Single(top.local.iter());
        }
        CustomPropsIter::Chained(self.collect_effective_pairs().into_iter())
    }

    /// Iterate over all effective values.
    /// Zero-allocation fast path when empty or backed by a single root scope.
    pub fn values(&self) -> CustomPropsValues<'_> {
        CustomPropsValues(self.iter())
    }

    /// Push a local delta overlay (`Some(v)` = set, `None` = tombstone) on top
    /// of `self` without cloning ancestor maps. Flattens into a fresh root
    /// scope when chain depth reaches [`MAX_CHAIN_DEPTH`].
    pub fn with_overlay(&self, local: HashMap<String, Option<String>>) -> Self {
        if local.is_empty() {
            return self.clone();
        }
        let mut fx = FxHashMap::with_capacity_and_hasher(local.len(), Default::default());
        fx.extend(local);
        self.with_overlay_fx(fx)
    }

    /// Fast internal variant taking an `FxHashMap` directly (zero SipHash).
    pub(crate) fn with_overlay_fx(&self, mut local: FxHashMap<String, Option<String>>) -> Self {
        if local.is_empty() {
            return self.clone();
        }
        match self.0.as_ref() {
            None => {
                // Root scope invariant: never store tombstones.
                local.retain(|_, v| v.is_some());
                if local.is_empty() {
                    return Self(None);
                }
                let mut effective_len = 0usize;
                let mut hash_sum = 0u64;
                let mut hash_xor = 0u64;
                let mut may_contain_revert = false;
                for (k, v) in &local {
                    if let Some(val) = v.as_deref() {
                        may_contain_revert |= value_has_revert_ci(val);
                        apply_digest_delta(
                            &mut effective_len,
                            &mut hash_sum,
                            &mut hash_xor,
                            k,
                            None,
                            Some(val),
                        );
                    }
                }
                Self(Some(Arc::new(CustomScope {
                    parent: None,
                    local,
                    effective_len,
                    hash_sum,
                    hash_xor,
                    depth: 1,
                    may_contain_revert,
                })))
            }
            Some(parent_arc) => {
                // Drop no-op entries that already match the inherited value so
                // redundant overrides reuse `parent_arc` with O(1) refcount
                // sharing and zero chain growth.
                local.retain(|k, v| Self::scope_get(parent_arc, k) != v.as_deref());
                if local.is_empty() {
                    return self.clone();
                }
                if parent_arc.depth >= MAX_CHAIN_DEPTH {
                    return self.flatten_with(local);
                }
                let mut effective_len = parent_arc.effective_len;
                let mut hash_sum = parent_arc.hash_sum;
                let mut hash_xor = parent_arc.hash_xor;
                let mut may_contain_revert = parent_arc.may_contain_revert;
                for (k, v) in &local {
                    let old_val = Self::scope_get(parent_arc, k);
                    if let Some(nv) = v.as_deref() {
                        may_contain_revert |= value_has_revert_ci(nv);
                    }
                    apply_digest_delta(
                        &mut effective_len,
                        &mut hash_sum,
                        &mut hash_xor,
                        k,
                        old_val,
                        v.as_deref(),
                    );
                }
                Self(Some(Arc::new(CustomScope {
                    parent: Some(Arc::clone(parent_arc)),
                    local,
                    effective_len,
                    hash_sum,
                    hash_xor,
                    depth: parent_arc.depth + 1,
                    may_contain_revert,
                })))
            }
        }
    }

    /// Insert or overwrite a single binding. Mutates the top scope in place
    /// when uniquely owned (`Arc::strong_count == 1`); otherwise pushes an
    /// overlay scope.
    pub fn insert(&mut self, key: String, value: String) {
        let has_rev = value_has_revert_ci(&value);
        if let Some(scope) = self.0.as_mut().and_then(Arc::get_mut) {
            let mut len = scope.effective_len;
            let mut sum = scope.hash_sum;
            let mut xor = scope.hash_xor;
            let old_val = Self::scope_get(scope, &key);
            apply_digest_delta(&mut len, &mut sum, &mut xor, &key, old_val, Some(&value));
            scope.effective_len = len;
            scope.hash_sum = sum;
            scope.hash_xor = xor;
            scope.local.insert(key, Some(value));
            scope.may_contain_revert |= has_rev;
            return;
        }
        let mut local = FxHashMap::with_capacity_and_hasher(1, Default::default());
        local.insert(key, Some(value));
        *self = self.with_overlay_fx(local);
    }

    /// Remove `key` from the effective map (masking any ancestor binding with
    /// a tombstone). Mutates in place when uniquely owned.
    pub fn remove(&mut self, key: &str) {
        if !self.contains_key(key) {
            return;
        }
        let mut mutated = false;
        let mut became_empty = false;
        if let Some(scope) = self.0.as_mut().and_then(Arc::get_mut) {
            let mut len = scope.effective_len;
            let mut sum = scope.hash_sum;
            let mut xor = scope.hash_xor;
            let old_val = Self::scope_get(scope, key);
            apply_digest_delta(&mut len, &mut sum, &mut xor, key, old_val, None);
            scope.effective_len = len;
            scope.hash_sum = sum;
            scope.hash_xor = xor;
            match scope.parent.as_deref() {
                None => {
                    scope.local.remove(key);
                    became_empty = scope.local.is_empty();
                }
                Some(parent) => {
                    if Self::scope_contains(parent, key) {
                        scope.local.insert(key.to_string(), None);
                    } else {
                        scope.local.remove(key);
                    }
                }
            }
            mutated = true;
        }
        if became_empty {
            self.0 = None;
        }
        if mutated {
            return;
        }
        let mut local = FxHashMap::with_capacity_and_hasher(1, Default::default());
        local.insert(key.to_string(), None);
        *self = self.with_overlay_fx(local);
    }

    fn scope_get<'a>(scope: &'a CustomScope, key: &str) -> Option<&'a str> {
        let mut cur = Some(scope);
        while let Some(s) = cur {
            if let Some(entry) = s.local.get(key) {
                return entry.as_deref();
            }
            cur = s.parent.as_deref();
        }
        None
    }

    fn scope_contains(scope: &CustomScope, key: &str) -> bool {
        Self::scope_get(scope, key).is_some()
    }

    fn collect_effective_pairs(&self) -> Vec<(&String, &String)> {
        let Some(top) = self.0.as_deref() else {
            return Vec::new();
        };
        let cap = top.effective_len.max(top.local.len());
        let mut seen: FxHashSet<&str> =
            FxHashSet::with_capacity_and_hasher(cap, Default::default());
        let mut out: Vec<(&String, &String)> = Vec::with_capacity(top.effective_len);
        let mut cur = Some(top);
        while let Some(scope) = cur {
            for (k, v) in &scope.local {
                if seen.insert(k.as_str())
                    && let Some(val) = v.as_ref()
                {
                    out.push((k, val));
                }
            }
            cur = scope.parent.as_deref();
        }
        out
    }

    /// Compare two non-empty, equal-digest chains without `O(N * depth)`
    /// SipHash probing:
    /// 1. Peel any shared `Arc` ancestor tail (zero heap allocation, checks
    ///    only local delta keys above the lowest common ancestor).
    /// 2. If chains share no `Arc` ancestor, flatten `b` once into an
    ///    `FxHashMap<&str, &str>` and verify `a` in a single `O(N)` pass.
    fn chains_eq(a: &CustomScope, b: &CustomScope) -> bool {
        debug_assert_eq!(a.effective_len, b.effective_len);
        // Step 1: check for a shared ancestor pointer on the stack (depth <= 24).
        let mut a_ptrs = [0usize; (MAX_CHAIN_DEPTH as usize) + 2];
        let mut a_len = 0usize;
        let mut cur = Some(a);
        while let Some(s) = cur {
            if a_len < a_ptrs.len() {
                a_ptrs[a_len] = std::ptr::from_ref(s) as usize;
                a_len += 1;
            }
            cur = s.parent.as_deref();
        }
        let mut common_ptr = 0usize;
        let mut cur_b = Some(b);
        while let Some(s) = cur_b {
            let p = std::ptr::from_ref(s) as usize;
            if a_ptrs[..a_len].contains(&p) {
                common_ptr = p;
                break;
            }
            cur_b = s.parent.as_deref();
        }
        if common_ptr != 0 {
            let mut sa = Some(a);
            while let Some(s) = sa {
                if std::ptr::from_ref(s) as usize == common_ptr {
                    break;
                }
                for k in s.local.keys() {
                    if Self::scope_get(a, k) != Self::scope_get(b, k) {
                        return false;
                    }
                }
                sa = s.parent.as_deref();
            }
            let mut sb = Some(b);
            while let Some(s) = sb {
                if std::ptr::from_ref(s) as usize == common_ptr {
                    break;
                }
                for k in s.local.keys() {
                    if Self::scope_get(a, k) != Self::scope_get(b, k) {
                        return false;
                    }
                }
                sb = s.parent.as_deref();
            }
            return true;
        }

        // Step 2: disjoint chains (e.g. cold `:root` recreated during full
        // recalc). Flatten `b` once in O(N) FxHash, then verify `a` in O(N).
        let cap_b = b.effective_len.max(b.local.len());
        let mut flat_b: FxHashMap<&str, Option<&str>> =
            FxHashMap::with_capacity_and_hasher(cap_b, Default::default());
        let mut cb = Some(b);
        while let Some(scope) = cb {
            for (k, v) in &scope.local {
                flat_b.entry(k.as_str()).or_insert_with(|| v.as_deref());
            }
            cb = scope.parent.as_deref();
        }
        let cap_a = a.effective_len.max(a.local.len());
        let mut seen_a: FxHashSet<&str> =
            FxHashSet::with_capacity_and_hasher(cap_a, Default::default());
        let mut matched = 0usize;
        let mut ca = Some(a);
        while let Some(scope) = ca {
            for (k, v) in &scope.local {
                if seen_a.insert(k.as_str())
                    && let Some(val) = v.as_deref()
                {
                    if flat_b.get(k.as_str()).copied().flatten() != Some(val) {
                        return false;
                    }
                    matched += 1;
                }
            }
            ca = scope.parent.as_deref();
        }
        matched == b.effective_len
    }

    fn flatten_with(&self, overlay: FxHashMap<String, Option<String>>) -> Self {
        let cap = self.len().saturating_add(overlay.len());
        let mut flat: FxHashMap<String, Option<String>> =
            FxHashMap::with_capacity_and_hasher(cap, Default::default());
        {
            let mut seen: FxHashSet<&str> =
                FxHashSet::with_capacity_and_hasher(cap, Default::default());
            seen.extend(overlay.keys().map(String::as_str));
            let mut cur = self.0.as_deref();
            while let Some(scope) = cur {
                for (k, v) in &scope.local {
                    if seen.insert(k.as_str())
                        && let Some(val) = v.as_ref()
                    {
                        flat.insert(k.clone(), Some(val.clone()));
                    }
                }
                cur = scope.parent.as_deref();
            }
        }
        for (k, v) in overlay {
            if v.is_some() {
                flat.insert(k, v);
            }
        }
        if flat.is_empty() {
            return Self(None);
        }
        let mut effective_len = 0usize;
        let mut hash_sum = 0u64;
        let mut hash_xor = 0u64;
        let mut may_contain_revert = false;
        for (k, v) in &flat {
            if let Some(val) = v.as_deref() {
                may_contain_revert |= value_has_revert_ci(val);
                apply_digest_delta(
                    &mut effective_len,
                    &mut hash_sum,
                    &mut hash_xor,
                    k,
                    None,
                    Some(val),
                );
            }
        }
        Self(Some(Arc::new(CustomScope {
            parent: None,
            local: flat,
            effective_len,
            hash_sum,
            hash_xor,
            depth: 1,
            may_contain_revert,
        })))
    }
}

impl Extend<(String, String)> for CustomProps {
    fn extend<T: IntoIterator<Item = (String, String)>>(&mut self, iter: T) {
        let iter = iter.into_iter();
        if let Some(scope) = self.0.as_mut().and_then(Arc::get_mut) {
            for (k, v) in iter {
                scope.may_contain_revert |= value_has_revert_ci(&v);
                let mut len = scope.effective_len;
                let mut sum = scope.hash_sum;
                let mut xor = scope.hash_xor;
                let old_val = Self::scope_get(scope, &k);
                apply_digest_delta(&mut len, &mut sum, &mut xor, &k, old_val, Some(&v));
                scope.effective_len = len;
                scope.hash_sum = sum;
                scope.hash_xor = xor;
                scope.local.insert(k, Some(v));
            }
            return;
        }
        let (lower, _) = iter.size_hint();
        let mut local = FxHashMap::with_capacity_and_hasher(lower, Default::default());
        for (k, v) in iter {
            local.insert(k, Some(v));
        }
        if !local.is_empty() {
            *self = self.with_overlay_fx(local);
        }
    }
}

impl FromIterator<(String, String)> for CustomProps {
    fn from_iter<T: IntoIterator<Item = (String, String)>>(iter: T) -> Self {
        let mut cp = Self::new();
        cp.extend(iter);
        cp
    }
}

impl PartialEq for CustomProps {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => true,
            (None, Some(b)) => b.effective_len == 0,
            (Some(a), None) => a.effective_len == 0,
            (Some(a), Some(b)) => {
                if a.effective_len != b.effective_len
                    || a.hash_sum != b.hash_sum
                    || a.hash_xor != b.hash_xor
                {
                    return false;
                }
                if a.effective_len == 0 {
                    return true;
                }
                let both_root = a.parent.is_none() && b.parent.is_none();
                if both_root {
                    if a.local.len() != b.local.len() {
                        return false;
                    }
                    if a.local.len() <= 8 || EQ_MEMO_DEPTH.load(Ordering::Relaxed) == 0 {
                        return a.local == b.local;
                    }
                } else {
                    if let (Some(pa), Some(pb)) = (&a.parent, &b.parent)
                        && Arc::ptr_eq(pa, pb)
                        && a.local.len() <= 8
                        && b.local.len() <= 8
                        && a.local == b.local
                    {
                        return true;
                    }
                    if EQ_MEMO_DEPTH.load(Ordering::Relaxed) == 0 {
                        return Self::chains_eq(a, b);
                    }
                }
                let pa = Arc::as_ptr(a) as usize;
                let pb = Arc::as_ptr(b) as usize;
                let key = if pa <= pb { (pa, pb) } else { (pb, pa) };
                EQ_MEMO.with(|m| {
                    let mut guard = m.borrow_mut();
                    if let Some(map) = guard.as_mut() {
                        if let Some(&hit) = map.get(&key) {
                            return hit;
                        }
                        let res = if both_root {
                            a.local == b.local
                        } else {
                            Self::chains_eq(a, b)
                        };
                        map.insert(key, res);
                        res
                    } else if both_root {
                        a.local == b.local
                    } else {
                        Self::chains_eq(a, b)
                    }
                })
            }
        }
    }
}

impl Eq for CustomProps {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inheritance_shadowing_and_zero_clone_sharing() {
        let mut root = CustomProps::new();
        assert!(root.is_empty());
        assert_eq!(root.len(), 0);

        root.insert("--a".into(), "1".into());
        root.insert("--b".into(), "2".into());
        assert!(!root.is_empty());
        assert_eq!(root.len(), 2);

        // Sibling clone shares the exact same Arc pointer.
        let sib1 = root.clone();
        let sib2 = root.clone();
        assert!(root.ptr_eq(&sib1));
        assert!(sib1.ptr_eq(&sib2));
        assert_eq!(sib1, sib2);

        // Empty overlay keeps the same Arc pointer.
        let same = sib1.with_overlay(HashMap::new());
        assert!(sib1.ptr_eq(&same));

        // Child shadows --b and adds --c without mutating parent.
        let mut delta = HashMap::new();
        delta.insert("--b".into(), Some("20".into()));
        delta.insert("--c".into(), Some("3".into()));
        let child = sib1.with_overlay(delta);

        assert!(!child.ptr_eq(&sib1));
        assert_eq!(sib1.get("--b").map(String::as_str), Some("2"));
        assert_eq!(sib1.get("--c"), None);

        assert_eq!(child.get("--a").map(String::as_str), Some("1"));
        assert_eq!(child.get("--b").map(String::as_str), Some("20"));
        assert_eq!(child.get("--c").map(String::as_str), Some("3"));
        assert_eq!(child.len(), 3);

        let pairs: HashMap<&str, &str> = child
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(pairs.len(), 3);
        assert_eq!(pairs["--a"], "1");
        assert_eq!(pairs["--b"], "20");
        assert_eq!(pairs["--c"], "3");
    }

    #[test]
    fn tombstones_mask_ancestors_and_compare_equal_to_empty() {
        let mut root = CustomProps::new();
        root.insert("--non-inh".into(), "10px".into());
        root.insert("--inh".into(), "red".into());

        // Masking --non-inh via tombstone (inherits: false @property).
        let mut tomb = HashMap::new();
        tomb.insert("--non-inh".into(), None);
        let child = root.with_overlay(tomb);

        assert_eq!(child.get("--non-inh"), None);
        assert!(!child.contains_key("--non-inh"));
        assert_eq!(child.get("--inh").map(String::as_str), Some("red"));
        assert_eq!(child.len(), 1);
        assert!(!child.is_empty());

        // Grandchild re-binds --non-inh on top of tombstone.
        let mut gc_delta = HashMap::new();
        gc_delta.insert("--non-inh".into(), Some("20px".into()));
        let grandchild = child.with_overlay(gc_delta);
        assert_eq!(
            grandchild.get("--non-inh").map(String::as_str),
            Some("20px")
        );
        assert_eq!(grandchild.len(), 2);

        // Masking all inherited keys yields an effectively empty map that
        // compares equal to CustomProps::new().
        let mut all_gone = HashMap::new();
        all_gone.insert("--inh".into(), None);
        let empty_chain = child.with_overlay(all_gone);
        assert!(empty_chain.is_empty());
        assert_eq!(empty_chain.len(), 0);
        assert_eq!(empty_chain.iter().count(), 0);
        assert_eq!(empty_chain, CustomProps::new());
        assert_eq!(CustomProps::new(), empty_chain);
    }

    #[test]
    fn partial_eq_across_different_chain_topologies() {
        // Topology A: single root scope.
        let mut flat = CustomProps::new();
        flat.insert("--x".into(), "1".into());
        flat.insert("--y".into(), "2".into());

        // Topology B: multi-level chain with shadow + tombstone + re-insert.
        let mut base = CustomProps::new();
        base.insert("--x".into(), "old".into());
        base.insert("--z".into(), "gone".into());
        let mut d1 = HashMap::new();
        d1.insert("--x".into(), Some("1".into()));
        d1.insert("--z".into(), None);
        let mid = base.with_overlay(d1);
        let mut d2 = HashMap::new();
        d2.insert("--y".into(), Some("2".into()));
        let chained = mid.with_overlay(d2);

        assert_eq!(flat, chained);
        assert_eq!(chained, flat);

        // Topology C: different chained shape with same effective bindings.
        let mut base2 = CustomProps::new();
        base2.insert("--y".into(), "2".into());
        let mut d3 = HashMap::new();
        d3.insert("--x".into(), Some("1".into()));
        let chained2 = base2.with_overlay(d3);
        assert_eq!(chained, chained2);

        // Divergence breaks equality.
        let mut diff = chained2.clone();
        diff.insert("--y".into(), "3".into());
        assert_ne!(chained, diff);
        assert_ne!(flat, diff);
    }

    #[test]
    fn depth_flattening_bounds_chain_and_preserves_effective_state() {
        let mut cur = CustomProps::new();
        cur.insert("--keep".into(), "root".into());
        cur.insert("--drop".into(), "temp".into());

        // Hold a clone at each step so overlays push rather than mutating in place.
        let mut snapshots = Vec::new();
        for i in 0..(MAX_CHAIN_DEPTH as usize + 5) {
            snapshots.push(cur.clone());
            let mut delta = HashMap::new();
            delta.insert(format!("--k{i}"), Some(format!("v{i}")));
            if i == 3 {
                delta.insert("--drop".into(), None);
            }
            if i == 10 {
                delta.insert("--keep".into(), Some("updated".into()));
            }
            cur = cur.with_overlay(delta);
        }

        // Depth must have been flattened back down below MAX_CHAIN_DEPTH.
        let depth = cur.0.as_ref().map_or(0, |s| s.depth);
        assert!(depth <= MAX_CHAIN_DEPTH, "depth was {depth}");

        assert_eq!(cur.get("--keep").map(String::as_str), Some("updated"));
        assert_eq!(cur.get("--drop"), None);
        let total = MAX_CHAIN_DEPTH as usize + 5;
        for i in 0..total {
            assert_eq!(
                cur.get(&format!("--k{i}")).map(String::as_str),
                Some(format!("v{i}").as_str())
            );
        }
        assert_eq!(cur.len(), total + 1);

        // Earlier snapshots remain untouched.
        assert_eq!(snapshots[0].get("--keep").map(String::as_str), Some("root"));
        assert_eq!(snapshots[0].get("--drop").map(String::as_str), Some("temp"));
    }

    #[test]
    fn unique_owner_mutates_in_place_and_may_contain_revert_tracks_values() {
        let mut cp = CustomProps::new();
        assert!(!cp.may_contain_revert());

        cp.insert("--a".into(), "10px".into());
        let ptr_before = Arc::as_ptr(cp.0.as_ref().unwrap());
        cp.insert("--b".into(), "20px".into());
        let ptr_after = Arc::as_ptr(cp.0.as_ref().unwrap());
        assert_eq!(ptr_before, ptr_after, "unique owner mutates in place");
        assert!(!cp.may_contain_revert());

        let shared = cp.clone();
        cp.insert("--c".into(), "ReVeRt-layer".into());
        assert!(!shared.may_contain_revert());
        assert!(cp.may_contain_revert());
        assert_eq!(shared.get("--c"), None);
        assert_eq!(cp.get("--c").map(String::as_str), Some("ReVeRt-layer"));

        // Removing a key only in the unique child scope doesn't affect parent.
        cp.remove("--c");
        assert_eq!(cp.get("--c"), None);
        assert_eq!(cp, shared);
        assert_eq!(cp.content_digest(), shared.content_digest());
    }

    #[test]
    fn content_digest_is_topology_invariant_across_overlays_and_tombstones() {
        let mut flat = CustomProps::new();
        flat.insert("--a".into(), "1".into());
        flat.insert("--b".into(), "2".into());

        let mut base = CustomProps::new();
        base.insert("--a".into(), "old".into());
        base.insert("--gone".into(), "bye".into());
        let mut d1 = HashMap::new();
        d1.insert("--a".into(), Some("1".into()));
        d1.insert("--gone".into(), None);
        let mid = base.with_overlay(d1);
        let mut d2 = HashMap::new();
        d2.insert("--b".into(), Some("2".into()));
        let chained = mid.with_overlay(d2);

        assert_eq!(flat.content_digest(), chained.content_digest());
        assert_eq!(flat.len(), 2);
        assert_eq!(chained.len(), 2);

        let mut emptied = chained.clone();
        emptied.remove("--a");
        emptied.remove("--b");
        assert!(emptied.is_empty());
        assert_eq!(
            emptied.content_digest(),
            CustomProps::new().content_digest()
        );
        assert_eq!(emptied, CustomProps::new());
    }

    #[test]
    fn noop_overlay_reuses_parent_arc() {
        let mut root = CustomProps::new();
        for i in 0..64 {
            root.insert(format!("--tok-{i}"), format!("{i}px"));
        }
        let mut noop = HashMap::new();
        noop.insert("--tok-0".into(), Some("0px".into()));
        noop.insert("--tok-63".into(), Some("63px".into()));
        noop.insert("--missing".into(), None);
        let child = root.with_overlay(noop);
        assert!(
            root.ptr_eq(&child),
            "redundant overlay must reuse parent Arc without allocating"
        );
    }

    #[test]
    fn chains_eq_shared_ancestor_and_disjoint_chains_with_eq_memo() {
        let mut root1 = CustomProps::new();
        let mut root2 = CustomProps::new();
        for i in 0..400 {
            root1.insert(format!("--antd-{i}"), format!("val-{i}"));
            root2.insert(format!("--antd-{i}"), format!("val-{i}"));
        }
        let mut d1 = HashMap::new();
        d1.insert("--antd-1".into(), Some("override-1".into()));
        let mut d2 = HashMap::new();
        d2.insert("--antd-2".into(), Some("override-2".into()));
        let mut d_both = HashMap::new();
        d_both.insert("--antd-1".into(), Some("override-1".into()));
        d_both.insert("--antd-2".into(), Some("override-2".into()));

        // Shared ancestor tail peel: two different overlay shapes on `root1`.
        let shared_a = root1.with_overlay(d1.clone()).with_overlay(d2.clone());
        let shared_b = root1.with_overlay(d_both.clone());
        assert!(!shared_a.ptr_eq(&shared_b));
        assert_eq!(shared_a, shared_b);

        // Disjoint chains (e.g. cold `:root` rebuilt on full recalc).
        let disjoint_b = root2.with_overlay(d1).with_overlay(d2);
        assert!(!shared_a.ptr_eq(&disjoint_b));
        with_custom_props_eq_memo(|| {
            for _ in 0..500 {
                assert_eq!(shared_a, disjoint_b);
            }
        });

        // Different value with same parent still reports inequality.
        let mut diff = HashMap::new();
        diff.insert("--antd-2".into(), Some("different".into()));
        let diff_chain = root1.with_overlay(diff);
        assert_ne!(shared_a, diff_chain);
    }

    #[test]
    fn shallow_root_and_nested_eq_memo_depth_guards() {
        let mut a = CustomProps::new();
        let mut b = CustomProps::new();
        let mut c = CustomProps::new();
        for i in 0..6 {
            a.insert(format!("--k{i}"), format!("v{i}"));
            b.insert(format!("--k{i}"), format!("v{i}"));
            c.insert(
                format!("--k{i}"),
                if i == 5 {
                    "other".into()
                } else {
                    format!("v{i}")
                },
            );
        }
        assert!(!a.ptr_eq(&b));
        assert_eq!(a, b);
        assert_ne!(a, c);

        let before = EQ_MEMO_DEPTH.load(Ordering::Relaxed);
        with_custom_props_eq_memo(|| {
            assert!(EQ_MEMO_DEPTH.load(Ordering::Relaxed) > before);
            with_custom_props_eq_memo(|| {
                assert!(EQ_MEMO_DEPTH.load(Ordering::Relaxed) >= before + 2);
                assert_eq!(a, b);
                assert_ne!(a, c);
            });
            assert!(EQ_MEMO_DEPTH.load(Ordering::Relaxed) > before);
        });
        assert_eq!(EQ_MEMO_DEPTH.load(Ordering::Relaxed), before);
    }
}
