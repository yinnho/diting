//! Persistent parent-chain scope for CSS custom properties (`--*`).
//!
//! Design systems (GitHub Primer, Tailwind, Material) declare hundreds of
//! custom properties on `:root` and override a handful on descendants.
//! Representing `ComputedStyle::custom` as an `Arc`-linked parent chain turns
//! inheritance into an O(1) refcount bump and per-element overrides into a
//! tiny local overlay map instead of cloning the full ancestor map.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::Hasher as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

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
    let bytes = s.as_bytes();
    if bytes.len() < 6 {
        return false;
    }
    const REVE_LOWER: u32 = u32::from_le_bytes(*b"reve");
    let last = bytes.len() - 6;
    let mut i = 0usize;
    while i <= last {
        // Check trailing `'t'` first to reject common `'r'` prefixes (`rgb(`, `rem`, `red`, `row`) early.
        if (bytes[i + 5] | 0x20) == b't' && (bytes[i + 4] | 0x20) == b'r' {
            let w = u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
            if (w | 0x2020_2020) == REVE_LOWER {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[inline(always)]
fn fx_hash_key(name: &str) -> u64 {
    let mut h = FxHasher::default();
    h.write(name.as_bytes());
    h.finish()
}

#[inline(always)]
fn bloom_bit_from_key_hash(key_hash: u64) -> u64 {
    let mut x = key_hash;
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    1u64 << (x & 63)
}

/// Fast 64-bit single-bit Bloom hash for a CSS custom property name (`--*`).
/// Used both for O(1) miss rejection in [`CustomProps::get`] and for
/// Blink-CL-9025431 independent inherited custom-property tracking.
#[inline(always)]
pub fn custom_prop_bloom_bit(name: &str) -> u64 {
    bloom_bit_from_key_hash(fx_hash_key(name))
}

/// Deterministic order-independent SplitMix64-mixed hash for one `(name, value)`
/// custom-property entry reusing the precomputed key hash so `CustomScope`
/// computes Bloom bit and `(len, sum, xor)` content digests with ONE key hash.
#[inline]
fn entry_digest_hash_prehashed(key_hash: u64, key_len: usize, val: &str) -> u64 {
    let mut fh = FxHasher::default();
    fh.write_u64(key_hash);
    fh.write_usize(key_len);
    fh.write_usize(val.len());
    fh.write(val.as_bytes());
    let mut h = fh.finish();
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

#[inline]
fn apply_digest_delta_prehashed(
    len: &mut usize,
    sum: &mut u64,
    xor: &mut u64,
    key_hash: u64,
    key_len: usize,
    old_val: Option<&str>,
    new_val: Option<&str>,
) {
    if old_val == new_val {
        return;
    }
    if let Some(ov) = old_val {
        let e = entry_digest_hash_prehashed(key_hash, key_len, ov);
        *len = len.saturating_sub(1);
        *sum = sum.wrapping_sub(e);
        *xor ^= e.rotate_left(17);
    }
    if let Some(nv) = new_val {
        let e = entry_digest_hash_prehashed(key_hash, key_len, nv);
        *len += 1;
        *sum = sum.wrapping_add(e);
        *xor ^= e.rotate_left(17);
    }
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
    apply_digest_delta_prehashed(len, sum, xor, fx_hash_key(key), key.len(), old_val, new_val);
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
    /// 64-bit Bloom bitmask of keys stored in `self.local`.
    local_key_mask: u64,
    /// 64-bit Bloom bitmask of keys stored anywhere in `self` or its ancestors.
    chain_key_mask: u64,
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
    /// Returns `None` immediately on a Bloom miss or on a tombstone masking
    /// an ancestor binding.
    #[inline]
    pub fn get(&self, key: &str) -> Option<&String> {
        let top = self.0.as_deref()?;
        let bit = custom_prop_bloom_bit(key);
        if (top.chain_key_mask & bit) == 0 {
            return None;
        }
        let mut cur = Some(top);
        while let Some(scope) = cur {
            if (scope.local_key_mask & bit) != 0
                && let Some(entry) = scope.local.get(key)
            {
                return entry.as_ref();
            }
            let parent = scope.parent.as_deref()?;
            if (parent.chain_key_mask & bit) == 0 {
                return None;
            }
            cur = Some(parent);
        }
        None
    }

    /// 64-bit Bloom mask covering every custom property key written in this chain.
    #[inline]
    pub fn chain_key_mask(&self) -> u64 {
        self.0.as_deref().map_or(0, |s| s.chain_key_mask)
    }

    /// Stable pointer identity of the top `Arc<CustomScope>` (`0` when empty).
    #[inline]
    pub fn scope_ptr_id(&self) -> usize {
        self.0.as_ref().map_or(0, |a| Arc::as_ptr(a) as usize)
    }

    /// Compute the 64-bit Bloom mask of custom-property keys whose effective
    /// values differ between `self` and `other` (`0` iff equal).
    ///
    /// Used by incremental style recalculation (Blink CL 9025431) so
    /// descendants whose `used_var_mask & diff_key_mask == 0` propagate the
    /// updated `CustomProps` chain directly without re-cascading.
    pub fn diff_key_mask(&self, other: &Self) -> u64 {
        match (&self.0, &other.0) {
            (None, None) => 0,
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => 0,
            (None, Some(b)) => {
                if b.effective_len == 0 {
                    0
                } else {
                    b.chain_key_mask
                }
            }
            (Some(a), None) => {
                if a.effective_len == 0 {
                    0
                } else {
                    a.chain_key_mask
                }
            }
            (Some(a), Some(b)) => {
                if a.effective_len == b.effective_len
                    && a.hash_sum == b.hash_sum
                    && a.hash_xor == b.hash_xor
                    && self == other
                {
                    return 0;
                }
                // Fast path: both are flat root scopes (zero heap allocations).
                if a.parent.is_none() && b.parent.is_none() {
                    let mut mask = 0u64;
                    for (k, va) in &a.local {
                        if b.local.get(k) != Some(va) {
                            mask |= custom_prop_bloom_bit(k);
                            if mask == u64::MAX {
                                return u64::MAX;
                            }
                        }
                    }
                    for (k, vb) in &b.local {
                        if vb.is_some() && !a.local.contains_key(k) {
                            mask |= custom_prop_bloom_bit(k);
                            if mask == u64::MAX {
                                return u64::MAX;
                            }
                        }
                    }
                    return mask;
                }
                // Shared-ancestor fast path (zero heap allocations): walk both
                // chains on the stack and diff only local overlays above the
                // shared `Arc` ancestor.
                const STACK_CAP: usize = (MAX_CHAIN_DEPTH as usize) + 2;
                let mut a_chain: [Option<&CustomScope>; STACK_CAP] = [None; STACK_CAP];
                let mut a_len = 0usize;
                let mut cur_a = Some(a.as_ref());
                while let Some(s) = cur_a {
                    if a_len < STACK_CAP {
                        a_chain[a_len] = Some(s);
                        a_len += 1;
                    }
                    cur_a = s.parent.as_deref();
                }
                let mut b_chain: [Option<&CustomScope>; STACK_CAP] = [None; STACK_CAP];
                let mut b_len = 0usize;
                let mut cur_b = Some(b.as_ref());
                while let Some(s) = cur_b {
                    if b_len < STACK_CAP {
                        b_chain[b_len] = Some(s);
                        b_len += 1;
                    }
                    cur_b = s.parent.as_deref();
                }
                let mut stop_pair: Option<(usize, usize)> = None;
                'ptr_scan: for (bi, sb_opt) in b_chain[..b_len].iter().enumerate() {
                    let sb = sb_opt.unwrap();
                    for (ai, sa_opt) in a_chain[..a_len].iter().enumerate() {
                        if std::ptr::eq(sa_opt.unwrap(), sb) {
                            stop_pair = Some((ai, bi));
                            break 'ptr_scan;
                        }
                    }
                }
                if let Some((stop_a, stop_b)) = stop_pair {
                    let mut mask = 0u64;
                    for sa_opt in &a_chain[..stop_a] {
                        for k in sa_opt.unwrap().local.keys() {
                            let bit = custom_prop_bloom_bit(k);
                            if (mask & bit) == 0
                                && Self::scope_get_with_bit(a, k, bit)
                                    != Self::scope_get_with_bit(b, k, bit)
                            {
                                mask |= bit;
                                if mask == u64::MAX {
                                    return u64::MAX;
                                }
                            }
                        }
                    }
                    for sb_opt in &b_chain[..stop_b] {
                        for k in sb_opt.unwrap().local.keys() {
                            let bit = custom_prop_bloom_bit(k);
                            if (mask & bit) == 0
                                && Self::scope_get_with_bit(a, k, bit)
                                    != Self::scope_get_with_bit(b, k, bit)
                            {
                                mask |= bit;
                                if mask == u64::MAX {
                                    return u64::MAX;
                                }
                            }
                        }
                    }
                    return mask;
                }
                // General disjoint multi-level chains: check every key written
                // in either chain against both chains' effective values.
                let mut mask = 0u64;
                for sa_opt in &a_chain[..a_len] {
                    for k in sa_opt.unwrap().local.keys() {
                        let bit = custom_prop_bloom_bit(k);
                        if (mask & bit) == 0
                            && Self::scope_get_with_bit(a, k, bit)
                                != Self::scope_get_with_bit(b, k, bit)
                        {
                            mask |= bit;
                            if mask == u64::MAX {
                                return u64::MAX;
                            }
                        }
                    }
                }
                for sb_opt in &b_chain[..b_len] {
                    for k in sb_opt.unwrap().local.keys() {
                        let bit = custom_prop_bloom_bit(k);
                        if (mask & bit) == 0
                            && Self::scope_get_with_bit(a, k, bit)
                                != Self::scope_get_with_bit(b, k, bit)
                        {
                            mask |= bit;
                            if mask == u64::MAX {
                                return u64::MAX;
                            }
                        }
                    }
                }
                mask
            }
        }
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

    /// Fast internal variant taking an `FxHashMap` directly (zero SipHash),
    /// fusing no-op filtering and digest/Bloom updates into a single pass.
    pub(crate) fn with_overlay_fx(&self, mut local: FxHashMap<String, Option<String>>) -> Self {
        if local.is_empty() {
            return self.clone();
        }
        match self.0.as_ref() {
            None => {
                // Root scope invariant: never store tombstones.
                let mut effective_len = 0usize;
                let mut hash_sum = 0u64;
                let mut hash_xor = 0u64;
                let mut local_key_mask = 0u64;
                let mut may_contain_revert = false;
                local.retain(|k, v| {
                    let Some(val) = v.as_deref() else {
                        return false;
                    };
                    if !may_contain_revert && value_has_revert_ci(val) {
                        may_contain_revert = true;
                    }
                    let kh = fx_hash_key(k);
                    local_key_mask |= bloom_bit_from_key_hash(kh);
                    apply_digest_delta_prehashed(
                        &mut effective_len,
                        &mut hash_sum,
                        &mut hash_xor,
                        kh,
                        k.len(),
                        None,
                        Some(val),
                    );
                    true
                });
                if local.is_empty() {
                    return Self(None);
                }
                Self(Some(Arc::new(CustomScope {
                    parent: None,
                    local,
                    effective_len,
                    hash_sum,
                    hash_xor,
                    local_key_mask,
                    chain_key_mask: local_key_mask,
                    depth: 1,
                    may_contain_revert,
                })))
            }
            Some(parent_arc) => {
                if parent_arc.depth >= MAX_CHAIN_DEPTH {
                    local.retain(|k, v| Self::scope_get(parent_arc, k) != v.as_deref());
                    if local.is_empty() {
                        return self.clone();
                    }
                    return self.flatten_with(local);
                }
                // Single fused pass: drop no-op entries matching inherited values
                // while computing digest delta & Bloom mask with ONE chain walk per key.
                let mut effective_len = parent_arc.effective_len;
                let mut hash_sum = parent_arc.hash_sum;
                let mut hash_xor = parent_arc.hash_xor;
                let mut local_key_mask = 0u64;
                let mut may_contain_revert = parent_arc.may_contain_revert;
                local.retain(|k, v| {
                    let kh = fx_hash_key(k);
                    let bit = bloom_bit_from_key_hash(kh);
                    let old_val = Self::scope_get_with_bit(parent_arc, k, bit);
                    let new_val = v.as_deref();
                    if old_val == new_val {
                        return false;
                    }
                    local_key_mask |= bit;
                    if !may_contain_revert
                        && let Some(nv) = new_val
                        && value_has_revert_ci(nv)
                    {
                        may_contain_revert = true;
                    }
                    apply_digest_delta_prehashed(
                        &mut effective_len,
                        &mut hash_sum,
                        &mut hash_xor,
                        kh,
                        k.len(),
                        old_val,
                        new_val,
                    );
                    true
                });
                if local.is_empty() {
                    return self.clone();
                }
                Self(Some(Arc::new(CustomScope {
                    parent: Some(Arc::clone(parent_arc)),
                    local,
                    effective_len,
                    hash_sum,
                    hash_xor,
                    local_key_mask,
                    chain_key_mask: parent_arc.chain_key_mask | local_key_mask,
                    depth: parent_arc.depth + 1,
                    may_contain_revert,
                })))
            }
        }
    }

    /// Build a child scope from borrowed-key `(key, new_value)` pairs produced
    /// by `resolve_custom_properties_layered`, performing at most ONE parent
    /// chain lookup and ONE key hash per entry — and allocating zero `String`s
    /// for keys or values that already match the inherited scope.
    pub(crate) fn with_resolved_entries_cow<'a>(
        &self,
        cap_hint: usize,
        entries: impl Iterator<Item = (&'a str, Option<Cow<'a, str>>)>,
    ) -> Self {
        match self.0.as_ref() {
            None => {
                let mut local: FxHashMap<String, Option<String>> = FxHashMap::default();
                let mut effective_len = 0usize;
                let mut hash_sum = 0u64;
                let mut hash_xor = 0u64;
                let mut local_key_mask = 0u64;
                let mut may_contain_revert = false;
                for (k, v) in entries {
                    let Some(val) = v else {
                        continue;
                    };
                    if local.is_empty() {
                        local.reserve(cap_hint);
                    }
                    let val_str = val.as_ref();
                    if !may_contain_revert && value_has_revert_ci(val_str) {
                        may_contain_revert = true;
                    }
                    let kh = fx_hash_key(k);
                    local_key_mask |= bloom_bit_from_key_hash(kh);
                    apply_digest_delta_prehashed(
                        &mut effective_len,
                        &mut hash_sum,
                        &mut hash_xor,
                        kh,
                        k.len(),
                        None,
                        Some(val_str),
                    );
                    local.insert(k.to_string(), Some(val.into_owned()));
                }
                if local.is_empty() {
                    return Self(None);
                }
                Self(Some(Arc::new(CustomScope {
                    parent: None,
                    local,
                    effective_len,
                    hash_sum,
                    hash_xor,
                    local_key_mask,
                    chain_key_mask: local_key_mask,
                    depth: 1,
                    may_contain_revert,
                })))
            }
            Some(parent_arc) => {
                let will_flatten = parent_arc.depth >= MAX_CHAIN_DEPTH;
                let mut local: FxHashMap<String, Option<String>> = FxHashMap::default();
                let mut effective_len = parent_arc.effective_len;
                let mut hash_sum = parent_arc.hash_sum;
                let mut hash_xor = parent_arc.hash_xor;
                let mut local_key_mask = 0u64;
                let mut may_contain_revert = parent_arc.may_contain_revert;
                for (k, v) in entries {
                    let kh = fx_hash_key(k);
                    let bit = bloom_bit_from_key_hash(kh);
                    let old_val = Self::scope_get_with_bit(parent_arc, k, bit);
                    let new_val = v.as_deref();
                    if old_val == new_val {
                        continue;
                    }
                    if local.is_empty() {
                        local.reserve(cap_hint.min(64));
                    }
                    if !will_flatten {
                        local_key_mask |= bit;
                        if !may_contain_revert
                            && let Some(nv) = new_val
                            && value_has_revert_ci(nv)
                        {
                            may_contain_revert = true;
                        }
                        apply_digest_delta_prehashed(
                            &mut effective_len,
                            &mut hash_sum,
                            &mut hash_xor,
                            kh,
                            k.len(),
                            old_val,
                            new_val,
                        );
                    }
                    local.insert(k.to_string(), v.map(Cow::into_owned));
                }
                if local.is_empty() {
                    return self.clone();
                }
                if will_flatten {
                    return self.flatten_with(local);
                }
                Self(Some(Arc::new(CustomScope {
                    parent: Some(Arc::clone(parent_arc)),
                    local,
                    effective_len,
                    hash_sum,
                    hash_xor,
                    local_key_mask,
                    chain_key_mask: parent_arc.chain_key_mask | local_key_mask,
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
            let bit = custom_prop_bloom_bit(&key);
            let mut len = scope.effective_len;
            let mut sum = scope.hash_sum;
            let mut xor = scope.hash_xor;
            let old_val = Self::scope_get_with_bit(scope, &key, bit);
            apply_digest_delta(&mut len, &mut sum, &mut xor, &key, old_val, Some(&value));
            scope.effective_len = len;
            scope.hash_sum = sum;
            scope.hash_xor = xor;
            scope.local_key_mask |= bit;
            scope.chain_key_mask |= bit;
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
            let bit = custom_prop_bloom_bit(key);
            let mut len = scope.effective_len;
            let mut sum = scope.hash_sum;
            let mut xor = scope.hash_xor;
            let old_val = Self::scope_get_with_bit(scope, key, bit);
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
                        scope.local_key_mask |= bit;
                        scope.chain_key_mask |= bit;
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

    #[inline]
    fn scope_get_with_bit<'a>(scope: &'a CustomScope, key: &str, bit: u64) -> Option<&'a str> {
        if (scope.chain_key_mask & bit) == 0 {
            return None;
        }
        let mut cur = Some(scope);
        while let Some(s) = cur {
            if (s.local_key_mask & bit) != 0
                && let Some(entry) = s.local.get(key)
            {
                return entry.as_deref();
            }
            let parent = s.parent.as_deref()?;
            if (parent.chain_key_mask & bit) == 0 {
                return None;
            }
            cur = Some(parent);
        }
        None
    }

    #[inline]
    fn scope_get<'a>(scope: &'a CustomScope, key: &str) -> Option<&'a str> {
        Self::scope_get_with_bit(scope, key, custom_prop_bloom_bit(key))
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

    #[inline]
    fn scope_pair_key(a: &CustomScope, b: &CustomScope) -> (usize, usize) {
        let pa = std::ptr::from_ref(a) as usize;
        let pb = std::ptr::from_ref(b) as usize;
        if pa <= pb { (pa, pb) } else { (pb, pa) }
    }

    /// Compare two non-empty, equal-digest chains without `O(N * depth)`
    /// probing or repeated full-chain flattening:
    /// 0. Parallel top-down peel while local overlay maps match and parents
    ///    share identical digests — hits `Arc::ptr_eq`, `EQ_MEMO` ancestor
    ///    pairs, or direct root-scope equality with ZERO heap allocations.
    /// 1. Peel any shared `Arc` ancestor OR memoized/root equal ancestor pair
    ///    even across different chain depths (zero heap allocations, verifies
    ///    only local delta keys above the proven-equal ancestor pair).
    /// 2. If one side is a flat root scope, probe it directly (1 alloc instead
    ///    of 2); otherwise flatten `b` once in O(N) FxHash and verify `a`.
    fn chains_eq_inner(
        a: &CustomScope,
        b: &CustomScope,
        mut memo: Option<&mut FxHashMap<(usize, usize), bool>>,
    ) -> bool {
        debug_assert_eq!(a.effective_len, b.effective_len);

        // Step 0: parallel top-down peel when local overlays match (the
        // common case when `:root` is recreated on recalc and every descendant
        // overrides 1-2 local properties on top of the new `:root`).
        let mut ca = a;
        let mut cb = b;
        let mut peeled_keys = [(0usize, 0usize); (MAX_CHAIN_DEPTH as usize) + 2];
        let mut peeled_len = 0usize;
        loop {
            if std::ptr::eq(ca, cb) {
                if let Some(map) = memo.as_deref_mut() {
                    for &k in &peeled_keys[..peeled_len] {
                        map.insert(k, true);
                    }
                }
                return true;
            }
            if let Some(map) = memo.as_deref()
                && !(std::ptr::eq(ca, a) && std::ptr::eq(cb, b))
            {
                let k = Self::scope_pair_key(ca, cb);
                if let Some(&hit) = map.get(&k) {
                    if hit {
                        if let Some(map_mut) = memo.as_deref_mut() {
                            for &pk in &peeled_keys[..peeled_len] {
                                map_mut.insert(pk, true);
                            }
                        }
                        return true;
                    }
                    break;
                }
            }
            match (ca.parent.as_deref(), cb.parent.as_deref()) {
                (None, None) => {
                    let eq = ca.local.len() == cb.local.len() && ca.local == cb.local;
                    if let Some(map) = memo.as_deref_mut() {
                        if ca.local.len() > 8 {
                            map.insert(Self::scope_pair_key(ca, cb), eq);
                        }
                        if eq {
                            for &pk in &peeled_keys[..peeled_len] {
                                map.insert(pk, true);
                            }
                        }
                    }
                    if eq {
                        return true;
                    }
                    break;
                }
                (Some(pa), Some(pb))
                    if pa.effective_len == pb.effective_len
                        && pa.hash_sum == pb.hash_sum
                        && pa.hash_xor == pb.hash_xor
                        && ca.local.len() == cb.local.len()
                        && ca.local == cb.local =>
                {
                    if memo.is_some()
                        && !(std::ptr::eq(ca, a) && std::ptr::eq(cb, b))
                        && peeled_len < peeled_keys.len()
                    {
                        peeled_keys[peeled_len] = Self::scope_pair_key(ca, cb);
                        peeled_len += 1;
                    }
                    ca = pa;
                    cb = pb;
                }
                _ => break,
            }
        }

        // Step 1: collect both ancestor chains on the stack (depth <= 24) and
        // look for either a shared `Arc` pointer OR a proven-equal ancestor
        // pair (from `EQ_MEMO` or direct zero-alloc root-scope comparison).
        const STACK_CAP: usize = (MAX_CHAIN_DEPTH as usize) + 2;
        let mut a_chain: [Option<&CustomScope>; STACK_CAP] = [None; STACK_CAP];
        let mut a_len = 0usize;
        let mut cur_a = Some(a);
        while let Some(s) = cur_a {
            if a_len < STACK_CAP {
                a_chain[a_len] = Some(s);
                a_len += 1;
            }
            cur_a = s.parent.as_deref();
        }
        let mut b_chain: [Option<&CustomScope>; STACK_CAP] = [None; STACK_CAP];
        let mut b_len = 0usize;
        let mut cur_b = Some(b);
        while let Some(s) = cur_b {
            if b_len < STACK_CAP {
                b_chain[b_len] = Some(s);
                b_len += 1;
            }
            cur_b = s.parent.as_deref();
        }

        let mut stop_pair: Option<(usize, usize)> = None;
        'ptr_scan: for (bi, sb_opt) in b_chain[..b_len].iter().enumerate() {
            let sb = sb_opt.unwrap();
            for (ai, sa_opt) in a_chain[..a_len].iter().enumerate() {
                if std::ptr::eq(sa_opt.unwrap(), sb) {
                    stop_pair = Some((ai, bi));
                    break 'ptr_scan;
                }
            }
        }

        if stop_pair.is_none() {
            // Check memoized-equal ancestor pairs first, then direct root-scope
            // equality (zero heap allocation, caches `(root_a, root_b)` in memo).
            'memo_scan: for (ai, sa_opt) in a_chain[..a_len].iter().enumerate() {
                let sa = sa_opt.unwrap();
                if sa.effective_len == 0 {
                    continue;
                }
                for (bi, sb_opt) in b_chain[..b_len].iter().enumerate() {
                    if ai == 0 && bi == 0 {
                        continue;
                    }
                    let sb = sb_opt.unwrap();
                    if sa.effective_len != sb.effective_len
                        || sa.hash_sum != sb.hash_sum
                        || sa.hash_xor != sb.hash_xor
                    {
                        continue;
                    }
                    let k = Self::scope_pair_key(sa, sb);
                    if let Some(map) = memo.as_deref()
                        && let Some(&hit) = map.get(&k)
                    {
                        if hit {
                            stop_pair = Some((ai, bi));
                            break 'memo_scan;
                        }
                        continue;
                    }
                    if sa.parent.is_none() && sb.parent.is_none() {
                        let eq = sa.local.len() == sb.local.len() && sa.local == sb.local;
                        if let Some(map) = memo.as_deref_mut()
                            && sa.local.len() > 8
                        {
                            map.insert(k, eq);
                        }
                        if eq {
                            stop_pair = Some((ai, bi));
                            break 'memo_scan;
                        }
                    }
                }
            }
        }

        if let Some((stop_a, stop_b)) = stop_pair {
            for sa_opt in &a_chain[..stop_a] {
                for k in sa_opt.unwrap().local.keys() {
                    if Self::scope_get(a, k) != Self::scope_get(b, k) {
                        return false;
                    }
                }
            }
            for sb_opt in &b_chain[..stop_b] {
                for k in sb_opt.unwrap().local.keys() {
                    if Self::scope_get(a, k) != Self::scope_get(b, k) {
                        return false;
                    }
                }
            }
            return true;
        }

        // Step 2: truly disjoint chains with no equal ancestor pair.
        // If either side is already a flat root scope (invariant: no tombstones),
        // probe its `local` map directly without allocating `flat_b`.
        if a.parent.is_none() || b.parent.is_none() {
            let (chained, root) = if b.parent.is_none() { (a, b) } else { (b, a) };
            let cap = chained.effective_len.max(chained.local.len());
            let mut seen: FxHashSet<&str> =
                FxHashSet::with_capacity_and_hasher(cap, Default::default());
            let mut matched = 0usize;
            let mut cur = Some(chained);
            while let Some(scope) = cur {
                for (k, v) in &scope.local {
                    if seen.insert(k.as_str())
                        && let Some(val) = v.as_deref()
                    {
                        if root.local.get(k.as_str()).and_then(Option::as_deref) != Some(val) {
                            return false;
                        }
                        matched += 1;
                    }
                }
                cur = scope.parent.as_deref();
            }
            return matched == root.effective_len;
        }

        // Both sides are multi-level chains with no equal ancestor pair:
        // flatten `b` once in O(N) FxHash, then verify `a` in O(N).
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
        let mut local_key_mask = 0u64;
        let mut may_contain_revert = false;
        for (k, v) in &flat {
            if let Some(val) = v.as_deref() {
                may_contain_revert |= value_has_revert_ci(val);
                local_key_mask |= custom_prop_bloom_bit(k);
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
            local_key_mask,
            chain_key_mask: local_key_mask,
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
                let bit = custom_prop_bloom_bit(&k);
                let mut len = scope.effective_len;
                let mut sum = scope.hash_sum;
                let mut xor = scope.hash_xor;
                let old_val = Self::scope_get_with_bit(scope, &k, bit);
                apply_digest_delta(&mut len, &mut sum, &mut xor, &k, old_val, Some(&v));
                scope.effective_len = len;
                scope.hash_sum = sum;
                scope.hash_xor = xor;
                scope.local_key_mask |= bit;
                scope.chain_key_mask |= bit;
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
                        && a.local.len() == b.local.len()
                        && a.local == b.local
                    {
                        return true;
                    }
                    if EQ_MEMO_DEPTH.load(Ordering::Relaxed) == 0 {
                        return Self::chains_eq_inner(a, b, None);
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
                            Self::chains_eq_inner(a, b, Some(map))
                        };
                        map.insert(key, res);
                        res
                    } else if both_root {
                        a.local == b.local
                    } else {
                        Self::chains_eq_inner(a, b, None)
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

    #[test]
    fn chains_eq_peels_memoized_disjoint_root_across_many_distinct_children() {
        let mut root1 = CustomProps::new();
        let mut root2 = CustomProps::new();
        for i in 0..80 {
            root1.insert(format!("--tok-{i}"), format!("v{i}"));
            root2.insert(format!("--tok-{i}"), format!("v{i}"));
        }
        // Build 200 distinct child pairs over disjoint equal `:root` scopes,
        // including mismatched-depth pairs (`d1 + d2` vs `d_both`).
        let mut pairs = Vec::with_capacity(200);
        for i in 0..200 {
            let mut da = HashMap::new();
            da.insert("--item-id".into(), Some(format!("{i}")));
            let mut db = HashMap::new();
            db.insert("--item-id".into(), Some(format!("{i}")));
            let c1 = root1.with_overlay(da);
            let c2 = root2.with_overlay(db);
            pairs.push((c1, c2));
        }
        let mut d1 = HashMap::new();
        d1.insert("--a".into(), Some("1".into()));
        let mut d2 = HashMap::new();
        d2.insert("--b".into(), Some("2".into()));
        let mut dboth = HashMap::new();
        dboth.insert("--a".into(), Some("1".into()));
        dboth.insert("--b".into(), Some("2".into()));
        let deep_a = root1.with_overlay(d1).with_overlay(d2);
        let shallow_b = root2.with_overlay(dboth);

        with_custom_props_eq_memo(|| {
            // Comparing the first pair caches `(root1, root2) -> true` in EQ_MEMO.
            for (c1, c2) in &pairs {
                assert_eq!(c1, c2);
            }
            assert_eq!(deep_a, shallow_b);
            let r1_ptr = Arc::as_ptr(root1.0.as_ref().unwrap()) as usize;
            let r2_ptr = Arc::as_ptr(root2.0.as_ref().unwrap()) as usize;
            let rkey = if r1_ptr <= r2_ptr {
                (r1_ptr, r2_ptr)
            } else {
                (r2_ptr, r1_ptr)
            };
            EQ_MEMO.with(|m| {
                let guard = m.borrow();
                assert_eq!(guard.as_ref().unwrap().get(&rkey), Some(&true));
            });
        });

        // Also verify without EQ_MEMO (zero-alloc top-down peel + root compare).
        assert_eq!(deep_a, shallow_b);
        assert_eq!(pairs[0].0, pairs[0].1);
        assert_ne!(pairs[0].0, pairs[1].1);
    }

    #[test]
    #[ignore = "Wave 14D Target 2 microbench: CustomProps::eq over 2000 disjoint-root children"]
    fn bench_wave14d_custom_props_chains_eq() {
        let mut root1 = CustomProps::new();
        let mut root2 = CustomProps::new();
        for i in 0..64 {
            root1.insert(format!("--var-{i:02}"), format!("value-{i}"));
            root2.insert(format!("--var-{i:02}"), format!("value-{i}"));
        }
        let mut pairs = Vec::with_capacity(2000);
        for i in 0..2000 {
            let mut da = HashMap::new();
            da.insert("--row".into(), Some(format!("{i}")));
            let mut db = HashMap::new();
            db.insert("--row".into(), Some(format!("{i}")));
            pairs.push((root1.with_overlay(da), root2.with_overlay(db)));
        }

        // Measure new memoized-peel path (as in StyleTree::recalc_incremental).
        let t_memo = std::time::Instant::now();
        let mut eq_cnt = 0usize;
        for _ in 0..20 {
            with_custom_props_eq_memo(|| {
                for (a, b) in &pairs {
                    if a == b {
                        eq_cnt += 1;
                    }
                }
            });
        }
        let dt_memo = t_memo.elapsed();

        // Measure new zero-alloc top-down peel WITHOUT EQ_MEMO.
        let t_nomemo = std::time::Instant::now();
        for _ in 0..20 {
            for (a, b) in &pairs {
                if a == b {
                    eq_cnt += 1;
                }
            }
        }
        let dt_nomemo = t_nomemo.elapsed();

        // Simulate legacy flatten-both-chains baseline on the exact same 2000 pairs.
        let t_legacy = std::time::Instant::now();
        for _ in 0..20 {
            for (a, b) in &pairs {
                let sa = a.0.as_deref().unwrap();
                let sb = b.0.as_deref().unwrap();
                let mut flat_b: FxHashMap<&str, Option<&str>> =
                    FxHashMap::with_capacity_and_hasher(sb.effective_len, Default::default());
                let mut cb = Some(sb);
                while let Some(sc) = cb {
                    for (k, v) in &sc.local {
                        flat_b.entry(k.as_str()).or_insert_with(|| v.as_deref());
                    }
                    cb = sc.parent.as_deref();
                }
                let mut seen_a: FxHashSet<&str> =
                    FxHashSet::with_capacity_and_hasher(sa.effective_len, Default::default());
                let mut matched = 0usize;
                let mut ca = Some(sa);
                while let Some(sc) = ca {
                    for (k, v) in &sc.local {
                        if seen_a.insert(k.as_str())
                            && let Some(val) = v.as_deref()
                            && flat_b.get(k.as_str()).copied().flatten() == Some(val)
                        {
                            matched += 1;
                        }
                    }
                    ca = sc.parent.as_deref();
                }
                if matched == sb.effective_len {
                    eq_cnt += 1;
                }
            }
        }
        let dt_legacy = t_legacy.elapsed();
        assert_eq!(eq_cnt, 2000 * 20 * 3);
        eprintln!(
            "=== WAVE14D T2 CUSTOM_PROPS (20x2000 64-var chains) === legacy_flatten={:?} new_nomemo={:?} new_memo={:?} speedup_memo={:.1}x",
            dt_legacy,
            dt_nomemo,
            dt_memo,
            dt_legacy.as_secs_f64() / dt_memo.as_secs_f64()
        );
    }
}
