//! A cache for storing the results of layout computation

#![allow(clippy::unusual_byte_groupings)]

use crate::geometry::Size;
use crate::style::AvailableSpace;
use crate::tree::{CollapsibleMarginSet, LayoutInput, LayoutOutput, RunMode, SizingMode};
use crate::RequestedAxis;

/// The number of cache entries for each node in the tree
const CACHE_SIZE: usize = 9;

// Manually written-out results of float to u32 bit casts because
// `f32::to_bits` is not yet const at our MSRV.

/// `f32::INFINITY` as a u32
const INFINITY_BITS: u32 = 0b_0_11111111_00000000000000000000000_u32;
/// `f32::NEG_INFINITY` as a u32
const NEG_INFINITY_BITS: u32 = 0b_1_11111111_00000000000000000000000_u32;

// The `CacheKey` encodes two f32s as a u64. We know that the f32s will always be
// non-negative, so we pack two extra bits encoding the `RequestedAxis` into the
// sign bits of the f32s. These constants help to encode and decode those bits.

/// The sign bit of the first f32
const SIGN_BIT_1: u64 = 1u64 << 63;
/// The sign bit of the second f32
const SIGN_BIT_2: u64 = 1u64 << 31;
/// Mask of both sign bits (used to compute NON_SIGN_BITS_MASK)
const BOTH_SIGN_BITS_MASK: u64 = SIGN_BIT_1 | SIGN_BIT_2;
/// Mask of excluding the sign bits (used when setting/getting the size excluding the packed bits)
const NON_SIGN_BITS_MASK: u64 = !BOTH_SIGN_BITS_MASK;

/// Mask which includes only the bits which encode the x-axis value that we can use to ignore the
/// y-axis value when comparing a cache key.
const X_AXIS_VALUE_MASK: u64 = (u32::MAX as u64) << 32;

/// Pack `Option<f32>` into `u32`
#[inline(always)]
fn option_cache_key(input: Option<f32>) -> u32 {
    match input {
        Some(value) => value.to_bits(),
        None => INFINITY_BITS,
    }
}

/// Pack `Size<Option<f32>>` into `u64`
#[inline(always)]
fn size_option_cache_key(input: Size<Option<f32>>) -> u64 {
    (option_cache_key(input.width) as u64) << 32 | option_cache_key(input.height) as u64
}

/// Pack `AvailableSpace` into `u32`
#[inline(always)]
fn available_space_cache_key(input: AvailableSpace) -> u32 {
    match input {
        AvailableSpace::Definite(value) => (-value).to_bits(),
        AvailableSpace::MinContent => NEG_INFINITY_BITS,
        AvailableSpace::MaxContent => INFINITY_BITS,
    }
}

/// Pack `Size<AvailableSpace>` into `u64`
#[inline(always)]
#[allow(dead_code)]
fn size_available_space_cache_key(input: Size<AvailableSpace>) -> u64 {
    (available_space_cache_key(input.width) as u64) << 32 | available_space_cache_key(input.height) as u64
}

/// Encodes combination of a `known_dimension` (Option<f32>) and `AvailableSpace` in
/// a single dimension into a cache key in a single dimension.
#[inline(always)]
fn mixed_cache_key(kd: Option<f32>, avs: AvailableSpace) -> u32 {
    kd.map(|kd| kd.to_bits()).unwrap_or_else(|| available_space_cache_key(avs))
}

/// Encodes combination of a `known_dimension` (Option<f32>) and `AvailableSpace` in
/// two dimensions into a cache key in a single dimension.
#[inline(always)]
fn size_mixed_cache_key(kd: Size<Option<f32>>, avs: Size<AvailableSpace>) -> u64 {
    (mixed_cache_key(kd.width, avs.width) as u64) << 32 | mixed_cache_key(kd.height, avs.height) as u64
}

/// Space-optimised cache key that packs bits into as small a size as possible
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CacheKey {
    /// The initial cached size of the node itself
    kd_available_space: u64,
    /// The initial cached size of the parent's node
    parent_size: u64,
    /// Packed definiteness bits (`bit 0 = width`, `bit 1 = height`). Normalized
    /// such that an axis without a known dimension is always `1`.
    known_dimensions_are_definite: u8,
}

impl CacheKey {
    /// Return the parent size with the extra bits that encode the requested axis masked out
    #[inline(always)]
    #[allow(dead_code)]
    fn parent_size(&self) -> u64 {
        self.parent_size & NON_SIGN_BITS_MASK
    }

    /// Return the parent size with the extra bits that encode the requested axis masked out
    /// And the y-axis value masked out
    #[inline(always)]
    #[allow(dead_code)]
    fn x_axis_parent_size(&self) -> u64 {
        self.parent_size & (X_AXIS_VALUE_MASK & NON_SIGN_BITS_MASK)
    }

    /// Return the bits that encode the requested axis
    #[inline(always)]
    #[allow(dead_code)]
    fn requested_axis_bits(&self) -> u64 {
        self.parent_size & BOTH_SIGN_BITS_MASK
    }

    /// Whether a cached entry with this key contains a valid size for the axis requested by `other`.
    /// Sizes computed for a single axis may contain garbage values in the other axis, so an entry
    /// is only usable if it was computed for the same axis (or for both axes).
    #[inline(always)]
    #[allow(dead_code)]
    fn size_is_valid_for(&self, other: &CacheKey) -> bool {
        (other.requested_axis_bits() & !self.parent_size) == 0
    }
}

impl From<&LayoutInput> for CacheKey {
    #[inline]
    fn from(input: &LayoutInput) -> Self {
        // Pack axis enum into spare bits in the known_dimensions and available_space values
        let extra_bits = match input.axis {
            RequestedAxis::Horizontal => SIGN_BIT_1,
            RequestedAxis::Vertical => SIGN_BIT_2,
            RequestedAxis::Both => SIGN_BIT_1 | SIGN_BIT_2,
        };
        let w_def = (input.known_dimensions_are_definite.width || input.known_dimensions.width.is_none()) as u8;
        let h_def = (input.known_dimensions_are_definite.height || input.known_dimensions.height.is_none()) as u8;

        Self {
            kd_available_space: size_mixed_cache_key(input.known_dimensions, input.available_space),
            parent_size: (size_option_cache_key(input.parent_size) & NON_SIGN_BITS_MASK) | extra_bits,
            known_dimensions_are_definite: w_def | (h_def << 1),
        }
    }
}

/// The layout inputs that affect a node's layout but are not part of the [`CacheKey`]: the
/// [`SizingMode`] and whether each of the node's vertical margins is collapsible, packed into a `u8`.
///
/// These are determined by the layout algorithm of the node's parent and by the node's own style,
/// so they only change for a given node when one of those changes. Rather than keying every entry
/// on them, a [`Cache`] records the single mode that all of its entries were computed with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CacheMode(u8);

impl CacheMode {
    /// Set if the sizing mode is `SizingMode::InherentSize`
    const INHERENT_SIZE_BIT: u8 = 0b001;
    /// Set if the node's top margin is collapsible
    const COLLAPSIBLE_START_MARGIN_BIT: u8 = 0b010;
    /// Set if the node's bottom margin is collapsible
    const COLLAPSIBLE_END_MARGIN_BIT: u8 = 0b100;

    /// The mode of a cache that has never been stored to. Which mode this is does not matter,
    /// as such a cache has no entries.
    const INITIAL: Self = Self(0);
}

impl From<&LayoutInput> for CacheMode {
    #[inline(always)]
    fn from(input: &LayoutInput) -> Self {
        let inherent_size = matches!(input.sizing_mode, SizingMode::InherentSize) as u8;
        let collapsible = input.vertical_margins_are_collapsible;
        Self(
            (inherent_size * Self::INHERENT_SIZE_BIT)
                | (collapsible.start as u8 * Self::COLLAPSIBLE_START_MARGIN_BIT)
                | (collapsible.end as u8 * Self::COLLAPSIBLE_END_MARGIN_BIT),
        )
    }
}

#[cfg(all(debug_assertions, feature = "std"))]
std::thread_local! {
    /// See [`cache_mode_change_evictions`]
    static MODE_CHANGE_EVICTIONS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

/// The number of times that the current thread has stored a result into a non-empty [`Cache`]
/// whose entries were computed with a different `sizing_mode` or `vertical_margins_are_collapsible`,
/// dropping those entries.
///
/// This is expected when the layout algorithm of a node's parent has changed since the node was
/// last laid out. It must not happen while laying out a tree whose caches started out empty: that
/// would mean that Taffy lays a node out with more than one mode in a single pass, with each
/// change of mode throwing away the node's cache. Taffy's test suite uses this function to check
/// that. Only available in debug builds.
#[doc(hidden)]
#[cfg(all(debug_assertions, feature = "std"))]
pub fn cache_mode_change_evictions() -> usize {
    MODE_CHANGE_EVICTIONS.with(|count| count.get())
}

/// Bitmask covering `known_dimensions_are_definite` bits (`bit 0 = width`, `bit 1 = height`).
const DEFINITE_BITS_MASK: u8 = 0b0011;
/// Bit set when `top_margin != ZERO || bottom_margin != ZERO || margins_can_collapse_through`.
const HAS_MARGIN_META_BIT: u8 = 0b0100;
/// Bit set when `margins_can_collapse_through` is true.
const COLLAPSE_THROUGH_BIT: u8 = 0b1000;

/// Compact 32-byte cold payload for a `RunMode::ComputeSize` cache slot.
/// Kept separate from the hot `measure_kd` / `measure_flags` arrays so misses
/// and probes scan only Cache Line 0.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MeasureRest {
    /// Encoded `parent_size` (non-sign bits) + `RequestedAxis` (sign bits 63 & 31).
    parent_size: u64,
    /// Measured outer border-box dimensions.
    size: Size<f32>,
    /// Collapsible top margin propagated out of the measured box.
    top_margin: CollapsibleMarginSet,
    /// Collapsible bottom margin propagated out of the measured box.
    bottom_margin: CollapsibleMarginSet,
}

impl MeasureRest {
    /// Placeholder payload for unoccupied `measure` slots.
    const EMPTY: Self = Self {
        parent_size: 0,
        size: Size::ZERO,
        top_margin: CollapsibleMarginSet::ZERO,
        bottom_margin: CollapsibleMarginSet::ZERO,
    };

    /// Build `(flags, MeasureRest)` from a key and `LayoutOutput`.
    #[inline(always)]
    fn from_key_and_output(key: CacheKey, out: &LayoutOutput) -> (u8, Self) {
        let has_margin_meta = out.margins_can_collapse_through
            || out.top_margin != CollapsibleMarginSet::ZERO
            || out.bottom_margin != CollapsibleMarginSet::ZERO;
        let flags = key.known_dimensions_are_definite
            | ((has_margin_meta as u8) * HAS_MARGIN_META_BIT)
            | ((out.margins_can_collapse_through as u8) * COLLAPSE_THROUGH_BIT);
        (
            flags,
            Self {
                parent_size: key.parent_size,
                size: out.size,
                top_margin: out.top_margin,
                bottom_margin: out.bottom_margin,
            },
        )
    }

    /// Reconstruct a `LayoutOutput` from this cached measurement and its packed flags.
    #[inline(always)]
    fn into_layout_output(self, flags: u8) -> LayoutOutput {
        let mut out = LayoutOutput::from_outer_size(self.size);
        out.top_margin = self.top_margin;
        out.bottom_margin = self.bottom_margin;
        out.margins_can_collapse_through = (flags & COLLAPSE_THROUGH_BIT) != 0;
        out
    }
}

/// Cached intermediate layout results
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct CacheEntry<T> {
    /// The key for the cache entry
    key: CacheKey,
    /// The cached size and baselines of the item
    content: T,
}

/// A cache for caching the results of a sizing a Grid Item or Flexbox Item.
///
/// Field layout is ordered hot-first (`#[repr(C)]`): metadata + `measure_flags`
/// + `measure_kd[0..6]` fit in Cache Line 0, so `Cache::get` scans without
/// touching the cold 32-byte `measure_rest` payloads until a `kd` match hits.
#[repr(C)]
#[derive(Debug, Clone)]
pub struct Cache {
    /// Bitmask of occupied measure slots (bit `i` is set iff slot `i` is populated)
    occupied_entries: u16,
    /// Tracks which measure entries have been used since the eviction cursor last passed them
    recently_used_entries: u16,
    /// Tracks if all cache entries are empty
    is_empty: bool,
    /// The `sizing_mode` and `vertical_margins_are_collapsible` inputs that all of the cache's
    /// entries were computed with. Results are only retrieved for inputs that have the same mode,
    /// and storing a result that was computed with a different mode drops the existing entries.
    mode: CacheMode,
    /// The next measure entry to consider replacing
    next_measure_entry: u8,
    /// Packed per-slot definiteness + margin-metadata flags
    measure_flags: [u8; CACHE_SIZE],
    /// Hot `kd_available_space` keys for the 9 measure slots (SoA layout)
    measure_kd: [u64; CACHE_SIZE],
    /// The cache entry for the node's final layout
    final_layout_entry: Option<CacheEntry<LayoutOutput>>,
    /// Cold payloads for the 9 measure slots (32 bytes each, zero padding)
    measure_rest: [MeasureRest; CACHE_SIZE],
}

impl PartialEq for Cache {
    fn eq(&self, other: &Self) -> bool {
        if self.is_empty != other.is_empty
            || self.mode != other.mode
            || self.occupied_entries != other.occupied_entries
            || self.recently_used_entries != other.recently_used_entries
            || self.next_measure_entry != other.next_measure_entry
            || self.final_layout_entry != other.final_layout_entry
        {
            return false;
        }
        let mut mask = self.occupied_entries;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if self.measure_kd[index] != other.measure_kd[index]
                || self.measure_flags[index] != other.measure_flags[index]
                || self.measure_rest[index] != other.measure_rest[index]
            {
                return false;
            }
        }
        true
    }
}

impl Default for Cache {
    fn default() -> Self {
        Self::new()
    }
}

impl Cache {
    /// Create a new empty cache
    pub const fn new() -> Self {
        Self {
            occupied_entries: 0,
            recently_used_entries: 0,
            is_empty: true,
            mode: CacheMode::INITIAL,
            next_measure_entry: 0,
            measure_flags: [0; CACHE_SIZE],
            measure_kd: [0; CACHE_SIZE],
            final_layout_entry: None,
            measure_rest: [MeasureRest::EMPTY; CACHE_SIZE],
        }
    }

    /// Cached `(top_margin, bottom_margin, margins_can_collapse_through)` from the
    /// most recent `RunMode::PerformLayout` pass, if still present.
    #[inline]
    pub fn final_layout_margins(&self) -> Option<(CollapsibleMarginSet, CollapsibleMarginSet, bool)> {
        self.final_layout_entry.as_ref().map(|e| {
            (e.content.top_margin, e.content.bottom_margin, e.content.margins_can_collapse_through)
        })
    }

    /// Try to retrieve a cached result from the cache
    #[inline]
    pub fn get(&mut self, input: &LayoutInput) -> Option<LayoutOutput> {
        if self.is_empty || self.mode != CacheMode::from(input) {
            return None;
        }
        match input.run_mode {
            RunMode::PerformLayout => {
                let entry = self.final_layout_entry.as_ref()?;
                let key = CacheKey::from(input);
                if entry.key == key {
                    Some(entry.content.clone())
                } else {
                    None
                }
            }
            RunMode::ComputeSize => {
                let mut mask = self.occupied_entries;
                if mask == 0 {
                    return None;
                }
                let key = CacheKey::from(input);
                let kd = key.kd_available_space;
                let def = key.known_dimensions_are_definite;
                let req_axis = key.parent_size & BOTH_SIGN_BITS_MASK;
                let need_y_parent = input.axis != RequestedAxis::Horizontal;
                const X_PARENT_MASK: u64 = X_AXIS_VALUE_MASK & NON_SIGN_BITS_MASK;
                let key_x_parent = key.parent_size & X_PARENT_MASK;
                let key_both_parent = key.parent_size & NON_SIGN_BITS_MASK;
                while mask != 0 {
                    let index = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    if self.measure_kd[index] == kd {
                        let flags = self.measure_flags[index];
                        if (flags & DEFINITE_BITS_MASK) == def {
                            let rest = self.measure_rest[index];
                            if (req_axis & !rest.parent_size) == 0 {
                                let parent_ok =
                                    if need_y_parent && (flags & HAS_MARGIN_META_BIT) != 0 {
                                        (rest.parent_size & NON_SIGN_BITS_MASK) == key_both_parent
                                    } else {
                                        (rest.parent_size & X_PARENT_MASK) == key_x_parent
                                    };
                                if parent_ok {
                                    let bit = 1u16 << index;
                                    if (self.recently_used_entries & bit) == 0 {
                                        self.recently_used_entries |= bit;
                                    }
                                    return Some(rest.into_layout_output(flags));
                                }
                            }
                        }
                    }
                }

                None
            }
            RunMode::PerformHiddenLayout => None,
        }
    }

    /// Store a `RunMode::ComputeSize` entry in the measure slots.
    #[inline]
    fn store_measure(&mut self, key: CacheKey, out: &LayoutOutput) {
        self.is_empty = false;
        let (flags, rest) = MeasureRest::from_key_and_output(key, out);
        let mut mask = self.occupied_entries;
        while mask != 0 {
            let index = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if self.measure_kd[index] == key.kd_available_space
                && (self.measure_flags[index] & DEFINITE_BITS_MASK) == key.known_dimensions_are_definite
                && self.measure_rest[index].parent_size == key.parent_size
            {
                self.measure_flags[index] = flags;
                self.measure_rest[index] = rest;
                self.recently_used_entries |= 1 << index;
                return;
            }
        }
        if (self.occupied_entries & (1 << self.next_measure_entry)) != 0 {
            while self.recently_used_entries & (1 << self.next_measure_entry) != 0 {
                self.recently_used_entries &= !(1 << self.next_measure_entry);
                self.next_measure_entry += 1;
                if self.next_measure_entry == CACHE_SIZE as u8 {
                    self.next_measure_entry = 0;
                }
            }
        }
        let entry_index = self.next_measure_entry as usize;
        self.measure_kd[entry_index] = key.kd_available_space;
        self.measure_flags[entry_index] = flags;
        self.measure_rest[entry_index] = rest;
        self.occupied_entries |= 1 << entry_index;
        self.recently_used_entries |= 1 << entry_index;
        self.next_measure_entry += 1;
        if self.next_measure_entry == CACHE_SIZE as u8 {
            self.next_measure_entry = 0;
        }
    }

    /// Store a computed size in the cache
    #[inline]
    pub fn store(&mut self, input: &LayoutInput, layout_output: LayoutOutput) {
        if input.run_mode == RunMode::PerformHiddenLayout {
            return;
        }
        let mode = CacheMode::from(input);
        if self.mode != mode {
            #[cfg(all(debug_assertions, feature = "std"))]
            if !self.is_empty {
                MODE_CHANGE_EVICTIONS.with(|count| count.set(count.get() + 1));
            }
            self.clear();
            self.mode = mode;
        }
        let key = CacheKey::from(input);
        match input.run_mode {
            RunMode::PerformLayout => {
                self.is_empty = false;
                self.final_layout_entry = Some(CacheEntry { key, content: layout_output });
            }
            RunMode::ComputeSize => {
                self.store_measure(key, &layout_output);
            }
            RunMode::PerformHiddenLayout => {}
        }
    }

    /// Store a computed layout by reference, avoiding `LayoutOutput::clone()` on
    /// `RunMode::ComputeSize` calls where only the compact measure payload is saved.
    #[inline]
    pub fn store_ref(&mut self, input: &LayoutInput, layout_output: &LayoutOutput) {
        if input.run_mode == RunMode::PerformHiddenLayout {
            return;
        }
        let mode = CacheMode::from(input);
        if self.mode != mode {
            #[cfg(all(debug_assertions, feature = "std"))]
            if !self.is_empty {
                MODE_CHANGE_EVICTIONS.with(|count| count.set(count.get() + 1));
            }
            self.clear();
            self.mode = mode;
        }
        let key = CacheKey::from(input);
        match input.run_mode {
            RunMode::PerformLayout => {
                self.is_empty = false;
                self.final_layout_entry = Some(CacheEntry { key, content: layout_output.clone() });
            }
            RunMode::ComputeSize => {
                self.store_measure(key, layout_output);
            }
            RunMode::PerformHiddenLayout => {}
        }
    }

    /// Clear all cache entries and reports clear operation outcome ([`ClearState`])
    #[inline]
    pub fn clear(&mut self) -> ClearState {
        if self.is_empty {
            return ClearState::AlreadyEmpty;
        }
        self.is_empty = true;
        self.final_layout_entry = None;
        self.occupied_entries = 0;
        self.recently_used_entries = 0;
        self.next_measure_entry = 0;
        ClearState::Cleared
    }

    /// Returns true if all cache entries are None, else false
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.final_layout_entry.is_none() && self.occupied_entries == 0
    }
}

/// Clear operation outcome. See [`Cache::clear`]
pub enum ClearState {
    /// Cleared some values
    Cleared,
    /// Everything was already cleared
    AlreadyEmpty,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Line;

    fn make_input(w: f32) -> LayoutInput {
        LayoutInput {
            run_mode: RunMode::ComputeSize,
            sizing_mode: SizingMode::InherentSize,
            axis: RequestedAxis::Both,
            known_dimensions: Size { width: Some(w), height: None },
            known_dimensions_are_definite: Size { width: true, height: true },
            parent_size: Size { width: Some(800.0), height: None },
            available_space: Size {
                width: AvailableSpace::Definite(w),
                height: AvailableSpace::MaxContent,
            },
            vertical_margins_are_collapsible: Line::FALSE,
        }
    }

    #[test]
    fn cache_store_ref_clear_and_eviction_roundtrip() {
        let mut cache = Cache::new();
        for i in 0..12 {
            let inp = make_input(100.0 + i as f32);
            let out = LayoutOutput::from_outer_size(Size { width: 100.0 + i as f32, height: 20.0 + i as f32 });
            cache.store_ref(&inp, &out);
            let got = cache.get(&inp).expect("just stored");
            assert_eq!(got.size, out.size);
        }
        assert!(matches!(cache.clear(), ClearState::Cleared));
        assert!(cache.is_empty());
        assert!(matches!(cache.clear(), ClearState::AlreadyEmpty));
        // Cleared cache must compare equal to a fresh Cache::new() (ignoring stale unoccupied slots)
        let mut cleared_same_mode = Cache::new();
        cleared_same_mode.mode = cache.mode;
        assert_eq!(cache, cleared_same_mode);
        assert_eq!(cache.get(&make_input(100.0)), None);
    }
}

