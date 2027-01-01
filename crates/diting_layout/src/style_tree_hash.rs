//! Inherited-style hashing, stylesheet feature scanning, and attachment helpers
//! split out of [`crate::style_tree`] to keep `style_tree.rs` well under the
//! god-file line cap.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use diting_css::{ComputedStyle, Display, FontStyle, LineHeightSpec, ParsedRule};
use diting_dom::tree::{Attribute, DomTree, Node, NodeId};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

#[inline]
fn hash_f32_bits(v: f32, h: &mut FxHasher) {
    let norm = if v == 0.0 { 0.0f32 } else { v };
    norm.to_bits().hash(h);
}

#[inline]
fn hash_opt_f32_bits(v: Option<f32>, h: &mut FxHasher) {
    match v {
        None => 0u8.hash(h),
        Some(f) => {
            1u8.hash(h);
            hash_f32_bits(f, h);
        }
    }
}

/// Hash every field of `cs` that `diting_css::cascade_element_indexed` reads
/// from `parent: &ComputedStyle` during inheritance (plus `parent_blockifies`
/// propagation through `display: contents`).
///
/// Whenever two `ComputedStyle`s produce equal `style_inherited_hash` (and
/// equal `child_root_fs` + `zoom_accum`), and no stylesheet/inline declaration
/// uses the explicit `inherit` keyword on a non-inherited property, children
/// inherit identical defaults and clean subtrees can be skipped in O(1).
pub fn style_inherited_hash(cs: &ComputedStyle) -> u64 {
    let mut h = FxHasher::with_seed(0x696e_6865_7269_7431usize);
    let child_blockifies = if cs.display_contents {
        cs.parent_blockifies
    } else {
        matches!(cs.display, Some(Display::Flex | Display::Grid))
    };
    child_blockifies.hash(&mut h);
    cs.color.map(|c| (c.0, c.1, c.2, c.3)).hash(&mut h);
    cs.color_modern.as_ref().map(|m| m.to_css()).hash(&mut h);
    (cs.color_scheme.as_deref(), cs.scheme_dark_hint).hash(&mut h);
    hash_opt_f32_bits(cs.font_size, &mut h);
    (cs.font_family.as_deref(), cs.font_weight).hash(&mut h);
    match cs.font_style {
        None => 0u8.hash(&mut h),
        Some(FontStyle::Normal) => 1u8.hash(&mut h),
        Some(FontStyle::Italic) => 2u8.hash(&mut h),
        Some(FontStyle::Oblique(deg)) => {
            3u8.hash(&mut h);
            hash_f32_bits(deg, &mut h);
        }
    }
    hash_opt_f32_bits(cs.font_stretch, &mut h);
    (
        cs.text_align.as_ref().map(std::mem::discriminant),
        cs.text_align_last.as_ref().map(std::mem::discriminant),
        cs.direction.as_ref().map(std::mem::discriminant),
        cs.writing_mode.as_ref().map(std::mem::discriminant),
        cs.scrollbar_color
            .map(|(a, b)| ((a.0, a.1, a.2, a.3), (b.0, b.1, b.2, b.3))),
        cs.accent_color.map(|c| (c.0, c.1, c.2, c.3)),
        cs.list_style_type.as_ref().map(std::mem::discriminant),
        cs.list_style_position_inside,
    )
        .hash(&mut h);
    match cs.line_height {
        None => 0u8.hash(&mut h),
        Some(LineHeightSpec::Normal) => 1u8.hash(&mut h),
        Some(LineHeightSpec::Number(n)) => {
            2u8.hash(&mut h);
            hash_f32_bits(n, &mut h);
        }
        Some(LineHeightSpec::Px(p)) => {
            3u8.hash(&mut h);
            hash_f32_bits(p, &mut h);
        }
    }
    hash_opt_f32_bits(cs.word_spacing, &mut h);
    (
        cs.white_space.as_ref().map(std::mem::discriminant),
        cs.white_space_collapse.as_ref().map(std::mem::discriminant),
        cs.overflow_wrap.as_ref().map(std::mem::discriminant),
        cs.text_transform.as_ref().map(std::mem::discriminant),
        cs.font_variant_caps,
        cs.font_variant_alternates.as_deref(),
        cs.font_variant_emoji.as_ref().map(std::mem::discriminant),
        cs.font_variant_position
            .as_ref()
            .map(std::mem::discriminant),
        cs.quotes.as_deref(),
    )
        .hash(&mut h);
    if let Some(list) = cs.text_shadow.as_deref() {
        list.len().hash(&mut h);
        for ts in list {
            hash_f32_bits(ts.dx, &mut h);
            hash_f32_bits(ts.dy, &mut h);
            hash_f32_bits(ts.blur, &mut h);
            (ts.color.0, ts.color.1, ts.color.2, ts.color.3).hash(&mut h);
        }
    } else {
        0u8.hash(&mut h);
    }
    hash_opt_f32_bits(cs.zoom, &mut h);
    cs.custom.content_digest().hash(&mut h);
    (
        cs.lang.as_deref(),
        cs.visibility.as_ref().map(std::mem::discriminant),
        cs.pointer_events_none,
        cs.pointer_events_bounding_box,
        cs.caption_side_bottom,
    )
        .hash(&mut h);
    if let Some((x, y)) = cs.border_spacing {
        1u8.hash(&mut h);
        hash_f32_bits(x, &mut h);
        hash_f32_bits(y, &mut h);
    } else {
        0u8.hash(&mut h);
    }
    h.finish()
}

#[inline]
fn opt_f32_eq_bits(a: Option<f32>, b: Option<f32>) -> bool {
    let norm = |v: f32| {
        if v == 0.0 {
            0.0f32.to_bits()
        } else {
            v.to_bits()
        }
    };
    a.map(norm) == b.map(norm)
}

/// Exact equality over every inherited field of `ComputedStyle` EXCEPT `custom`.
pub(crate) fn inherited_non_custom_fields_eq(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    let a_blk = if a.display_contents {
        a.parent_blockifies
    } else {
        matches!(a.display, Some(Display::Flex | Display::Grid))
    };
    let b_blk = if b.display_contents {
        b.parent_blockifies
    } else {
        matches!(b.display, Some(Display::Flex | Display::Grid))
    };
    a_blk == b_blk
        && a.color == b.color
        && a.color_modern == b.color_modern
        && a.color_scheme == b.color_scheme
        && a.scheme_dark_hint == b.scheme_dark_hint
        && opt_f32_eq_bits(a.font_size, b.font_size)
        && a.font_family == b.font_family
        && a.font_weight == b.font_weight
        && a.font_style == b.font_style
        && opt_f32_eq_bits(a.font_stretch, b.font_stretch)
        && a.text_align == b.text_align
        && a.text_align_last == b.text_align_last
        && a.direction == b.direction
        && a.writing_mode == b.writing_mode
        && a.scrollbar_color == b.scrollbar_color
        && a.accent_color == b.accent_color
        && a.list_style_type == b.list_style_type
        && a.list_style_position_inside == b.list_style_position_inside
        && a.line_height == b.line_height
        && opt_f32_eq_bits(a.word_spacing, b.word_spacing)
        && a.white_space == b.white_space
        && a.white_space_collapse == b.white_space_collapse
        && a.overflow_wrap == b.overflow_wrap
        && a.text_transform == b.text_transform
        && a.font_variant_caps == b.font_variant_caps
        && a.font_variant_alternates == b.font_variant_alternates
        && a.font_variant_emoji == b.font_variant_emoji
        && a.font_variant_position == b.font_variant_position
        && a.quotes == b.quotes
        && a.text_shadow == b.text_shadow
        && opt_f32_eq_bits(a.zoom, b.zoom)
        && a.lang == b.lang
        && a.visibility == b.visibility
        && a.pointer_events_none == b.pointer_events_none
        && a.pointer_events_bounding_box == b.pointer_events_bounding_box
        && a.border_spacing == b.border_spacing
        && a.caption_side_bottom == b.caption_side_bottom
}

/// Exact equality over every field of `ComputedStyle` read from `parent` by
/// `diting_css::cascade_element_indexed` when no non-inherited property uses
/// the explicit `inherit` keyword.
pub(crate) fn inherited_fields_eq(a: &ComputedStyle, b: &ComputedStyle) -> bool {
    inherited_non_custom_fields_eq(a, b)
        && (a.custom.ptr_eq(&b.custom)
            || (a.custom.content_digest() == b.custom.content_digest() && a.custom == b.custom))
}

/// True when `old_cs` and `new_cs` differ in layout hash solely because
/// `creates_fixed_containing_block()` flipped (e.g. `transform: none <-> rotate(...)`
/// or `backdrop-filter: none <-> blur(...)`) on an element with no element
/// descendants and no shadow root, so no out-of-flow descendant can be
/// re-parented or shifted by static-position harvesting.
pub(crate) fn is_pure_childless_fixed_cb_toggle(
    tree: &DomTree,
    has_shadows: bool,
    nid: NodeId,
    old_cs: &ComputedStyle,
    new_cs: &ComputedStyle,
) -> bool {
    if old_cs.creates_fixed_containing_block() == new_cs.creates_fixed_containing_block() {
        return false;
    }
    {
        let view = tree.read_view();
        if has_shadows && view.shadow_root(nid).is_some() {
            return false;
        }
        let Some(node) = view.get(nid) else {
            return false;
        };
        let mut c = node.first_child;
        let mut steps = 0usize;
        while let Some(cid) = c {
            steps += 1;
            if steps > 64 {
                return false;
            }
            let Some(cn) = view.get(cid) else {
                return false;
            };
            if cn.is_element() {
                return false;
            }
            c = cn.next_sibling;
        }
    }
    let mut a = old_cs.clone();
    let mut b = new_cs.clone();
    a.strip_paint_for_solve_eq();
    b.strip_paint_for_solve_eq();
    a.transform = None;
    b.transform = None;
    a == b
}

/// True iff CSS `name: inherit` reads only fields covered by [`inherited_fields_eq`].
#[inline]
pub(crate) fn is_css_inherited_prop(name: &str) -> bool {
    matches!(
        name,
        "color"
            | "font-size"
            | "font-weight"
            | "font-style"
            | "font-stretch"
            | "font-width"
            | "font-family"
            | "font"
            | "line-height"
            | "word-spacing"
            | "white-space"
            | "font-variant-caps"
            | "font-variant-alternates"
            | "font-variant-emoji"
            | "font-variant-position"
            | "overflow-wrap"
            | "word-wrap"
            | "white-space-collapse"
            | "writing-mode"
            | "text-transform"
            | "text-align"
            | "text-align-last"
            | "direction"
            | "list-style-type"
            | "list-style-position"
            | "quotes"
            | "text-shadow"
            | "visibility"
            | "pointer-events"
            | "scrollbar-color"
            | "accent-color"
    )
}

/// Returns `(has_non_inherited_inherit, has_custom_inherit, has_counters_or_quotes)`.
pub(crate) fn scan_sheet_features(rules: &[ParsedRule]) -> (bool, bool, bool) {
    let mut has_explicit_inherit = false;
    let mut has_custom_inherit = false;
    let mut has_counters_or_quotes = false;
    for r in rules {
        for d in r.parsed_decls() {
            if !d.is_custom {
                let name = d.name.as_str();
                if matches!(name, "counter-reset" | "counter-increment" | "quotes")
                    || (name == "content"
                        && (d.value.contains("counter(")
                            || d.value.contains("counters(")
                            || d.value.contains("open-quote")
                            || d.value.contains("close-quote")))
                {
                    has_counters_or_quotes = true;
                }
                if !is_css_inherited_prop(name) && contains_inherit_ascii_ci(&d.value) {
                    has_explicit_inherit = true;
                }
            } else if contains_inherit_ascii_ci(&d.value) {
                has_explicit_inherit = true;
                has_custom_inherit = true;
            }
        }
        if has_explicit_inherit && has_custom_inherit && has_counters_or_quotes {
            break;
        }
    }
    (
        has_explicit_inherit,
        has_custom_inherit,
        has_counters_or_quotes,
    )
}

pub(crate) fn synth_css_key(rule_hashes: &[(u64, u64)], layer_ranks: &[u32]) -> u64 {
    let mut h = FxHasher::with_seed(0x7374_796c_655f_7472usize);
    rule_hashes.len().hash(&mut h);
    for (&(a, b), &lr) in rule_hashes.iter().zip(layer_ranks) {
        a.hash(&mut h);
        b.hash(&mut h);
        lr.hash(&mut h);
    }
    let out = h.finish();
    if out == 0 { 1 } else { out }
}

pub(crate) fn is_attached_under_root(
    tree: &DomTree,
    id: NodeId,
    within_root: Option<NodeId>,
) -> bool {
    let view = tree.read_view();
    if view.get(id).is_none() {
        return false;
    }
    match within_root {
        None => {
            drop(view);
            tree.is_connected(id)
        }
        Some(root) => {
            let mut cur = Some(id);
            let cap = tree.node_slot_count().saturating_add(16);
            for _ in 0..cap {
                let Some(c) = cur else { return false };
                if c == root {
                    return true;
                }
                cur = view
                    .get(c)
                    .and_then(|n| n.parent)
                    .or_else(|| view.shadow_host(c));
            }
            false
        }
    }
}

/// Zero-allocation ASCII case-insensitive check for `"inherit"` inside an
/// inline `style` attribute value.
#[inline]
pub(crate) fn contains_inherit_ascii_ci(s: &str) -> bool {
    let bytes = s.as_bytes();
    const NEEDLE: &[u8; 7] = b"inherit";
    if bytes.len() < NEEDLE.len() {
        return false;
    }
    bytes
        .windows(NEEDLE.len())
        .any(|w| w.eq_ignore_ascii_case(NEEDLE))
}

/// Zero-allocation ASCII case-insensitive check for `"var("` inside an inline
/// `style` attribute value.
#[inline]
pub(crate) fn contains_var_ascii_ci(s: &str) -> bool {
    let bytes = s.as_bytes();
    const NEEDLE: &[u8; 4] = b"var(";
    if bytes.len() < NEEDLE.len() {
        return false;
    }
    bytes
        .windows(NEEDLE.len())
        .any(|w| w.eq_ignore_ascii_case(NEEDLE))
}

/// Single-pass inspection of `node`'s element tag and attributes for
/// `(is_uncacheable, has_inline_inherit)` matching `dir="auto"`, `[popover]`,
/// `<dialog>`, and `style="...inherit..."` with zero heap allocations.
#[inline]
pub(crate) fn inspect_style_node_flags(node: &Node) -> (bool, bool) {
    let is_dialog = node
        .as_element()
        .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("dialog"));
    let mut is_uncacheable = is_dialog;
    let mut has_inline_inherit = false;
    let mut seen_dir = false;
    let mut seen_style = false;
    if let Some(attrs) = node.attrs() {
        for attr in attrs {
            match attr.name.local.as_str() {
                "dir" if !seen_dir => {
                    seen_dir = true;
                    if attr.value.trim().eq_ignore_ascii_case("auto") {
                        is_uncacheable = true;
                    }
                }
                "popover" => is_uncacheable = true,
                "style" if !seen_style => {
                    seen_style = true;
                    if contains_inherit_ascii_ci(&attr.value) {
                        has_inline_inherit = true;
                    }
                }
                _ => {}
            }
        }
    }
    (is_uncacheable, has_inline_inherit)
}

const SHADOWED_CSS_KEY_SALT: u64 = 0x5348_4144_4f57_4544;

/// Identify rules strictly shadowed by a strictly later byte-identical rule
/// sharing `(selector, declarations, layer, base_url)`.
///
/// In CSS cascading (both normal and `!important` declarations), a strictly
/// later rule `j > i` with identical selector, declarations, cascade layer,
/// and base URL matches the exact same elements at identical specificity and
/// layer rank, overwriting every property set by `i`.
///
/// Returns `None` when no shadowed duplicates exist.
pub(crate) fn build_shadowed_rule_mask(rules: &[ParsedRule]) -> Option<Box<[bool]>> {
    if rules.len() <= 1 {
        return None;
    }
    let mut seen: FxHashSet<(&str, &str, u32, Option<&str>)> =
        FxHashSet::with_capacity_and_hasher(rules.len(), Default::default());
    let mut mask: Option<Vec<bool>> = None;
    for (ri, r) in rules.iter().enumerate().rev() {
        let key = (
            r.selector.as_str(),
            r.declarations.as_str(),
            r.layer,
            r.base_url.as_deref(),
        );
        if !seen.insert(key) {
            let m = mask.get_or_insert_with(|| vec![false; rules.len()]);
            m[ri] = true;
        }
    }
    mask.map(Vec::into_boxed_slice)
}

/// Build the effective selector slice for rule matching, replacing shadowed
/// duplicate rules with `""` while preserving all surviving rule indices.
pub(crate) fn effective_rule_selectors<'a>(
    rules: &'a [ParsedRule],
    shadowed_mask: Option<&[bool]>,
) -> Vec<&'a str> {
    match shadowed_mask {
        None => rules.iter().map(|r| r.selector.as_str()).collect(),
        Some(mask) => rules
            .iter()
            .enumerate()
            .map(|(i, r)| {
                if mask.get(i).copied().unwrap_or(false) {
                    ""
                } else {
                    r.selector.as_str()
                }
            })
            .collect(),
    }
}

/// Salt `css_key` when shadowed duplicate suppression is active so the
/// suppressed match cache never aliases an unsuppressed raw caller.
#[inline]
pub(crate) fn salt_css_key(key: u64, has_shadowed: bool) -> u64 {
    if !has_shadowed {
        key
    } else {
        let s = key ^ SHADOWED_CSS_KEY_SALT;
        if s == 0 { 1 } else { s }
    }
}

/// Fast content hash of a `ComputedStyle` used as a prefilter for exact
/// `*a == *b` deduplication inside [`StyleShareCache`].
#[inline]
pub(crate) fn style_content_hash(cs: &ComputedStyle) -> u64 {
    let mut h = FxHasher::with_seed(0x7368_6172_655f_6373usize);
    cs.hash_layout_fields(&mut h);
    style_inherited_hash(cs).hash(&mut h);
    cs.background_color
        .map(|c| (c.0, c.1, c.2, c.3))
        .hash(&mut h);
    cs.border_color.map(|c| (c.0, c.1, c.2, c.3)).hash(&mut h);
    cs.svg_fill
        .as_ref()
        .map(std::mem::discriminant)
        .hash(&mut h);
    cs.svg_stroke
        .as_ref()
        .map(std::mem::discriminant)
        .hash(&mut h);
    hash_opt_f32_bits(cs.opacity, &mut h);
    cs.pseudos.is_some().hash(&mut h);
    h.finish()
}

/// True iff `cv` produces identical resolved text across any two distinct host
/// elements (i.e. contains only literal strings, never `attr()`, `counter()`,
/// or walk-dependent quotes).
pub(crate) fn content_is_element_independent(cv: &diting_css::ContentValue) -> bool {
    match cv {
        diting_css::ContentValue::Str(_) => true,
        diting_css::ContentValue::List(items) => items.iter().all(content_is_element_independent),
        _ => false,
    }
}

const STYLE_SHARE_CAP: usize = 2048;
const STYLE_KEY_CAP: usize = 4096;
const INHERIT_FACE_CAP: usize = 1024;
const PSEUDO_SHARE_CAP: usize = 512;
const MAX_SHARED_INLINE_STYLE_LEN: usize = 128;

const INHERIT_FACE_TAG: u64 = 1u64 << 62;
pub(crate) const CLEAN_PARENT_TAG: u64 = 1u64 << 63;

/// Canonical inherited-fields face `(face_id | INHERIT_FACE_TAG, has_var_inherit)`.
pub(crate) type InheritFace = (u64, bool);

#[derive(Clone)]
struct ShareKeyEntry {
    parent_share_id: u64,
    root_fs_bits: u32,
    flags: u8,
    tag: Box<str>,
    inline_style: Option<Box<str>>,
    matched: Box<[(usize, u32)]>,
    canonical_idx: usize,
}

#[derive(Clone)]
struct PseudoShareEntry {
    host_share_id: u64,
    kind: u8,
    root_fs_bits: u32,
    matched: Box<[(usize, u32)]>,
    result: Option<Arc<ComputedStyle>>,
}

/// Per-pass style-sharing cache: identical elements sharing `(parent_key,
/// root_fs, flags, tag, short_inline_style, matched_rules)` share the already
/// cascaded `Arc<ComputedStyle>` in O(1), collapse distinct parents with
/// identical inherited fields onto one canonical `inherit_face_id` whenever no
/// non-inherited property uses `inherit`, canonicalize equal outputs
/// (`*a == *b`) across tree depths, and share element-independent
/// `::before`/`::after` pseudos plus finalized `with_pseudos` `Arc`s.
#[derive(Clone)]
pub(crate) struct StyleShareCache {
    index: FxHashMap<u64, usize>,
    key_entries: Vec<ShareKeyEntry>,
    canonical_styles: Vec<Arc<ComputedStyle>>,
    canonical_faces: Vec<Option<InheritFace>>,
    style_dedup: FxHashMap<u64, Vec<usize>>,
    inherit_faces: Vec<(Arc<ComputedStyle>, bool)>,
    inherit_dedup: FxHashMap<u64, Vec<usize>>,
    rule_inherit_flags: Vec<u8>,
    pseudo_cache: FxHashMap<u64, PseudoShareEntry>,
    with_pseudos_cache: FxHashMap<(u64, usize, usize), Arc<ComputedStyle>>,
    sheet_no_explicit_inherit: bool,
    next_unique_id: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct ShareKey<'a> {
    pub(crate) parent_share_id: u64,
    pub(crate) root_fs_bits: u32,
    pub(crate) flags: u8,
    pub(crate) tag: &'a str,
    pub(crate) inline_style: Option<&'a str>,
    pub(crate) matched: &'a [(usize, u32)],
}

const RULE_FLAG_SCANNED: u8 = 1;
const RULE_FLAG_NON_INH_VAR: u8 = 2;
const RULE_FLAG_NON_INH_INHERIT: u8 = 4;
const RULE_FLAG_CUSTOM_INHERIT: u8 = 8;

impl StyleShareCache {
    pub(crate) fn new() -> Self {
        Self {
            index: FxHashMap::default(),
            key_entries: Vec::new(),
            canonical_styles: Vec::new(),
            canonical_faces: Vec::new(),
            style_dedup: FxHashMap::default(),
            inherit_faces: Vec::new(),
            inherit_dedup: FxHashMap::default(),
            rule_inherit_flags: Vec::new(),
            pseudo_cache: FxHashMap::default(),
            with_pseudos_cache: FxHashMap::default(),
            sheet_no_explicit_inherit: false,
            // Canonical shared IDs occupy `1..=STYLE_SHARE_CAP` (`0` = root);
            // unshared parents allocate distinct IDs in `1<<32 .. 1<<62`.
            next_unique_id: 1u64 << 32,
        }
    }

    #[inline]
    pub(crate) fn set_sheet_no_explicit_inherit(&mut self, no_explicit_inherit: bool) {
        self.sheet_no_explicit_inherit = no_explicit_inherit;
    }

    #[inline]
    pub(crate) fn canonical_len(&self) -> usize {
        self.canonical_styles.len()
    }

    /// Shrink internal tables before parking in `IFRAME_SHARE_CACHE_LRU` so
    /// cached entries hold zero excess vector/hashmap growth slack.
    pub(crate) fn shrink_for_lru(&mut self) {
        self.index.shrink_to_fit();
        self.key_entries.shrink_to_fit();
        self.canonical_styles.shrink_to_fit();
        self.canonical_faces.shrink_to_fit();
        for b in self.style_dedup.values_mut() {
            b.shrink_to_fit();
        }
        self.style_dedup.shrink_to_fit();
        self.inherit_faces.shrink_to_fit();
        for b in self.inherit_dedup.values_mut() {
            b.shrink_to_fit();
        }
        self.inherit_dedup.shrink_to_fit();
        self.rule_inherit_flags.shrink_to_fit();
        self.pseudo_cache.shrink_to_fit();
        self.with_pseudos_cache.shrink_to_fit();
    }

    #[inline]
    pub(crate) fn is_canonical_id(id: u64) -> bool {
        id > 0 && id <= (STYLE_SHARE_CAP as u64)
    }

    #[inline]
    pub(crate) fn alloc_unique_id(&mut self) -> u64 {
        let id = self.next_unique_id;
        self.next_unique_id += 1;
        id
    }

    /// Assign (or reuse) a canonical `(inherit_face_id, has_var_inherit)` for
    /// `style` so children of parents with different non-inherited boxes (e.g.
    /// width/padding/margin) still share styles in O(1), without scanning
    /// inherited `CustomProps` maps.
    pub(crate) fn register_inherit_face(
        &mut self,
        style: &Arc<ComputedStyle>,
        has_var_inh: bool,
    ) -> Option<InheritFace> {
        let ih = style_inherited_hash(style);
        if let Some(bucket) = self.inherit_dedup.get(&ih) {
            for &fi in bucket {
                if inherited_fields_eq(&self.inherit_faces[fi].0, style) {
                    self.inherit_faces[fi].1 |= has_var_inh;
                    return Some((
                        ((fi as u64) + 1) | INHERIT_FACE_TAG,
                        self.inherit_faces[fi].1,
                    ));
                }
            }
        }
        if self.inherit_faces.len() >= INHERIT_FACE_CAP {
            return None;
        }
        let fi = self.inherit_faces.len();
        self.inherit_faces.push((Arc::clone(style), has_var_inh));
        self.inherit_dedup.entry(ih).or_default().push(fi);
        Some((((fi as u64) + 1) | INHERIT_FACE_TAG, has_var_inh))
    }

    /// Lazily classify `rules[ri]` with bit flags (`RULE_FLAG_*`).
    #[inline]
    fn rule_inherit_flag(&mut self, rules: &[ParsedRule], ri: usize) -> u8 {
        if self.rule_inherit_flags.len() < rules.len() {
            self.rule_inherit_flags.resize(rules.len(), 0);
        }
        let cached =
            self.rule_inherit_flags.get(ri).copied().unwrap_or(
                RULE_FLAG_SCANNED | RULE_FLAG_NON_INH_INHERIT | RULE_FLAG_CUSTOM_INHERIT,
            );
        if cached != 0 {
            return cached;
        }
        let mut flag = RULE_FLAG_SCANNED;
        for d in rules[ri].parsed_decls() {
            if d.is_custom {
                if contains_inherit_ascii_ci(&d.value) {
                    flag |= RULE_FLAG_CUSTOM_INHERIT;
                }
            } else if !is_css_inherited_prop(d.name.as_str()) {
                if contains_inherit_ascii_ci(&d.value) {
                    flag |= RULE_FLAG_NON_INH_INHERIT;
                } else if d.has_var {
                    flag |= RULE_FLAG_NON_INH_VAR;
                }
            }
        }
        self.rule_inherit_flags[ri] = flag;
        flag
    }

    /// True iff cascading `matched` + `inline_style` cannot read any
    /// non-inherited field of `parent`.
    #[inline]
    pub(crate) fn can_use_inherit_face(
        &mut self,
        rules: &[ParsedRule],
        matched: &[(usize, u32)],
        inline_style: Option<&str>,
        parent_has_var_inherit: bool,
    ) -> bool {
        if self.sheet_no_explicit_inherit && !parent_has_var_inherit && inline_style.is_none() {
            return true;
        }
        if let Some(s) = inline_style
            && (contains_inherit_ascii_ci(s)
                || (parent_has_var_inherit && contains_var_ascii_ci(s)))
        {
            return false;
        }
        if self.sheet_no_explicit_inherit && !parent_has_var_inherit {
            return true;
        }
        for &(ri, _) in matched {
            let f = self.rule_inherit_flag(rules, ri);
            if (f & (RULE_FLAG_NON_INH_INHERIT | RULE_FLAG_CUSTOM_INHERIT)) != 0
                || (parent_has_var_inherit && (f & RULE_FLAG_NON_INH_VAR) != 0)
            {
                return false;
            }
        }
        true
    }

    /// Propagate whether any custom property in scope on this element could
    /// contain the keyword `"inherit"`, in O(matched.len()) with zero scans of
    /// inherited `CustomProps`.
    #[inline]
    pub(crate) fn compute_has_var_inherit(
        &mut self,
        rules: &[ParsedRule],
        matched: &[(usize, u32)],
        inline_style: Option<&str>,
        parent_has_var_inherit: bool,
    ) -> bool {
        if parent_has_var_inherit {
            return true;
        }
        if inline_style.is_some_and(contains_inherit_ascii_ci) {
            return true;
        }
        for &(ri, _) in matched {
            if (self.rule_inherit_flag(rules, ri) & RULE_FLAG_CUSTOM_INHERIT) != 0 {
                return true;
            }
        }
        false
    }

    /// Choose the broadest sound parent key for `ShareKey`: `0` for root,
    /// `parent_inherit_face` when safe, otherwise `parent_share_id`.
    #[inline]
    pub(crate) fn select_parent_key(
        &mut self,
        rules: &[ParsedRule],
        matched: &[(usize, u32)],
        inline_style: Option<&str>,
        parent_share_id: Option<u64>,
        parent_inherit_face: Option<InheritFace>,
    ) -> Option<u64> {
        if parent_share_id == Some(0) {
            return Some(0);
        }
        if let Some((face_id, has_var_inh)) = parent_inherit_face
            && self.can_use_inherit_face(rules, matched, inline_style, has_var_inh)
        {
            return Some(face_id);
        }
        parent_share_id
    }

    #[inline]
    pub(crate) fn key_hash(k: ShareKey<'_>) -> u64 {
        let mut h = FxHasher::default();
        k.parent_share_id.hash(&mut h);
        k.root_fs_bits.hash(&mut h);
        k.flags.hash(&mut h);
        k.tag.hash(&mut h);
        k.inline_style.hash(&mut h);
        k.matched.len().hash(&mut h);
        for &(ri, spec) in k.matched {
            ri.hash(&mut h);
            spec.hash(&mut h);
        }
        h.finish()
    }

    #[inline]
    pub(crate) fn lookup(
        &self,
        hash: u64,
        k: ShareKey<'_>,
    ) -> Option<(u64, Option<InheritFace>, &Arc<ComputedStyle>)> {
        let &idx = self.index.get(&hash)?;
        let e = &self.key_entries[idx];
        if e.parent_share_id == k.parent_share_id
            && e.root_fs_bits == k.root_fs_bits
            && e.flags == k.flags
            && &*e.tag == k.tag
            && e.inline_style.as_deref() == k.inline_style
            && e.matched.as_ref() == k.matched
        {
            Some((
                (e.canonical_idx as u64) + 1,
                self.canonical_faces[e.canonical_idx],
                &self.canonical_styles[e.canonical_idx],
            ))
        } else {
            None
        }
    }

    pub(crate) fn insert(
        &mut self,
        hash: u64,
        k: ShareKey<'_>,
        style: Arc<ComputedStyle>,
        has_var_inh: bool,
    ) -> (u64, Option<InheritFace>, Arc<ComputedStyle>) {
        // Content-deduplicate against existing canonical styles so identical
        // nested subtrees (e.g. deep TreeView levels) share one canonical ID.
        let ch = style_content_hash(&style);
        let mut found: Option<usize> = None;
        if let Some(bucket) = self.style_dedup.get(&ch) {
            for &ci in bucket {
                if (self.canonical_styles[ci].custom.ptr_eq(&style.custom)
                    || style.custom.len() <= 32)
                    && self.canonical_styles[ci].as_ref() == style.as_ref()
                {
                    found = Some(ci);
                    break;
                }
            }
        }
        let (canonical_idx, face, shared_arc) = if let Some(ci) = found {
            (
                ci,
                self.canonical_faces[ci],
                Arc::clone(&self.canonical_styles[ci]),
            )
        } else if self.canonical_styles.len() < STYLE_SHARE_CAP {
            let face = self.register_inherit_face(&style, has_var_inh);
            let ci = self.canonical_styles.len();
            self.canonical_styles.push(Arc::clone(&style));
            self.canonical_faces.push(face);
            self.style_dedup.entry(ch).or_default().push(ci);
            (ci, face, style)
        } else {
            let face = self.register_inherit_face(&style, has_var_inh);
            return (self.alloc_unique_id(), face, style);
        };

        if self.key_entries.len() < STYLE_KEY_CAP && !self.index.contains_key(&hash) {
            let idx = self.key_entries.len();
            self.key_entries.push(ShareKeyEntry {
                parent_share_id: k.parent_share_id,
                root_fs_bits: k.root_fs_bits,
                flags: k.flags,
                tag: Box::from(k.tag),
                inline_style: k.inline_style.map(Box::from),
                matched: k.matched.into(),
                canonical_idx,
            });
            self.index.insert(hash, idx);
        }
        ((canonical_idx as u64) + 1, face, shared_arc)
    }

    #[inline]
    fn pseudo_hash(
        host_share_id: u64,
        kind: u8,
        root_fs_bits: u32,
        matched: &[(usize, u32)],
    ) -> u64 {
        let mut h = FxHasher::with_seed(0x7073_6575_646f_3131usize);
        host_share_id.hash(&mut h);
        kind.hash(&mut h);
        root_fs_bits.hash(&mut h);
        matched.len().hash(&mut h);
        for &(ri, spec) in matched {
            ri.hash(&mut h);
            spec.hash(&mut h);
        }
        h.finish()
    }

    /// Look up a cached element-independent pseudo style for a canonical host.
    /// Returns `Some(None)` for cached no-content, `Some(Some(arc))` for cached
    /// generated box style, or `None` on miss.
    #[inline]
    pub(crate) fn lookup_pseudo(
        &self,
        host_share_id: u64,
        kind: usize,
        root_fs_bits: u32,
        matched: &[(usize, u32)],
    ) -> Option<Option<Arc<ComputedStyle>>> {
        if !Self::is_canonical_id(host_share_id) {
            return None;
        }
        let h = Self::pseudo_hash(host_share_id, kind as u8, root_fs_bits, matched);
        let e = self.pseudo_cache.get(&h)?;
        if e.host_share_id == host_share_id
            && e.kind == kind as u8
            && e.root_fs_bits == root_fs_bits
            && e.matched.as_ref() == matched
        {
            Some(e.result.as_ref().map(Arc::clone))
        } else {
            None
        }
    }

    pub(crate) fn insert_pseudo(
        &mut self,
        host_share_id: u64,
        kind: usize,
        root_fs_bits: u32,
        matched: &[(usize, u32)],
        result: Option<Arc<ComputedStyle>>,
    ) -> bool {
        if !Self::is_canonical_id(host_share_id) || self.pseudo_cache.len() >= PSEUDO_SHARE_CAP {
            return false;
        }
        let h = Self::pseudo_hash(host_share_id, kind as u8, root_fs_bits, matched);
        if self.pseudo_cache.contains_key(&h) {
            return false;
        }
        self.pseudo_cache.insert(
            h,
            PseudoShareEntry {
                host_share_id,
                kind: kind as u8,
                root_fs_bits,
                matched: matched.into(),
                result,
            },
        );
        true
    }

    /// Look up or create a shared finalized `Arc<ComputedStyle>` carrying
    /// `before`/`after` pseudos for an unzoomed canonical host whose pseudo
    /// `Arc`s live in `self.pseudo_cache` (guaranteed alive for the pass).
    pub(crate) fn get_or_insert_with_pseudos(
        &mut self,
        host_share_id: u64,
        base: &Arc<ComputedStyle>,
        before: Option<&Arc<ComputedStyle>>,
        after: Option<&Arc<ComputedStyle>>,
    ) -> Arc<ComputedStyle> {
        let bp = before.map_or(0, |a| Arc::as_ptr(a) as usize);
        let ap = after.map_or(0, |a| Arc::as_ptr(a) as usize);
        let key = (host_share_id, bp, ap);
        if let Some(hit) = self.with_pseudos_cache.get(&key) {
            return Arc::clone(hit);
        }
        let mut cloned = (**base).clone();
        cloned.pseudos = Some(Box::new(diting_css::PseudoPair {
            before: before.map(|a| (**a).clone()),
            after: after.map(|a| (**a).clone()),
            overflow_extent: None,
        }));
        let arc = Arc::new(cloned);
        if self.with_pseudos_cache.len() < PSEUDO_SHARE_CAP {
            self.with_pseudos_cache.insert(key, Arc::clone(&arc));
        }
        arc
    }
}

/// Sample active CSS keyframe animation onto `cs` during an incremental
/// style walk, re-evaluating dependent `var()` declarations when animated
/// custom properties change.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sample_inc_animation(
    cs: &mut Arc<ComputedStyle>,
    rules: &[ParsedRule],
    matched_idx: &[(usize, u32)],
    inline_opt: Option<&str>,
    parent_cs: Option<&ComputedStyle>,
    keyframes: &diting_css::KeyframesMap,
    css_time: Option<f64>,
    root_fs: f32,
    viewport: (f32, f32),
) {
    let anim_fonts = diting_css::FontCtx {
        own: cs.font_size.unwrap_or(root_fs),
        root: root_fs,
        viewport_w: viewport.0,
        viewport_h: viewport.1,
    };
    let mut direct_kf_props: Vec<&str> = Vec::new();
    if let Some(kf) = cs.animation.as_ref().and_then(|a| keyframes.get(&a.name)) {
        for st in &kf.stops {
            for (k, _) in &st.decls {
                if !k.starts_with("--") && !direct_kf_props.contains(&k.as_str()) {
                    direct_kf_props.push(k.as_str());
                }
            }
        }
    }
    if diting_css::sample_css_animation_with_ctx(
        Arc::make_mut(cs),
        keyframes,
        css_time,
        parent_cs,
        &anim_fonts,
    ) {
        let cs_mut = Arc::make_mut(cs);
        if let Some(with_var) = cs_mut.raw_custom_with_var.as_deref().cloned() {
            for (k, raw_v) in with_var {
                if let Some(sub) = diting_css::substitute_vars(raw_v.trim(), &cs_mut.custom, 0) {
                    let resolved =
                        match diting_css::props::compute_registered(&k, &sub, &anim_fonts) {
                            None => Some(sub),
                            Some(Some(c)) => Some(c),
                            Some(None) => None,
                        };
                    if let Some(rv) = resolved {
                        cs_mut.custom.insert(k, rv);
                    }
                }
            }
        }
        diting_css::reapply_var_decls(
            cs_mut,
            rules,
            matched_idx,
            inline_opt,
            &anim_fonts,
            parent_cs,
            &direct_kf_props,
        );
    }
}

/// Resolve one walk-independent `::before` / `::after` pseudo-element during
/// incremental style recalculation, returning `Err(())` when counter or
/// walk-dependent quotes require a full-tree walk.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_inc_pseudo(
    tree: &DomTree,
    nid: NodeId,
    rules: &[ParsedRule],
    bucket: &[(usize, u32)],
    pseudo_content_rule: &[bool],
    host: &ComputedStyle,
    root_fs: f32,
    viewport: (f32, f32),
) -> Result<Option<ComputedStyle>, ()> {
    if bucket.is_empty()
        || !bucket
            .iter()
            .any(|&(ri, _)| pseudo_content_rule.get(ri).copied().unwrap_or(false))
    {
        return Ok(None);
    }
    let mut p = diting_css::cascade_element_indexed(
        "span",
        tree,
        nid,
        rules,
        bucket,
        Some(host),
        None,
        root_fs,
        viewport,
    );
    if !p.counter_reset.is_empty()
        || !p.counter_increment.is_empty()
        || p.content
            .as_ref()
            .is_some_and(|cv| !cv.is_walk_independent())
    {
        return Err(());
    }
    let Some(cv) = p.content.as_ref() else {
        return Ok(None);
    };
    let mut counters = crate::counters::CounterState::default();
    let quotes = p.quotes.clone();
    let mut out_s = String::new();
    crate::counters::resolve_content_into(
        cv,
        tree,
        nid,
        &mut counters,
        quotes.as_deref().map(Vec::as_slice),
        &mut out_s,
    );
    p.content_resolved = Some(out_s.into_boxed_str());
    if p.display == Some(Display::Table) {
        p.display = Some(Display::Block);
    }
    p.zoom_accum = 1.0;
    Ok(Some(p))
}

/// Combined single-pass element attribute inspection for incremental style walks.
pub(crate) struct IncElemInspect<'a> {
    pub(crate) share_flags: Option<u8>,
    pub(crate) inline_style: Option<&'a str>,
    pub(crate) is_uncacheable: bool,
    pub(crate) has_inline_inherit: bool,
    pub(crate) has_inline_url: bool,
    pub(crate) is_checkable_input: bool,
}

#[inline]
pub(crate) fn inspect_inc_style_element<'a>(
    tag: &str,
    is_html_ns: bool,
    node: &'a Node,
    check_inline_url: bool,
) -> IncElemInspect<'a> {
    let is_dialog = tag.eq_ignore_ascii_case("dialog");
    let (is_input, is_td_th) = (
        tag.eq_ignore_ascii_case("input"),
        matches!(tag, "td" | "th"),
    );
    let is_td_th_tr = is_td_th || tag == "tr";
    let (mut is_uncacheable, mut shareable_ok) = (
        is_dialog,
        !(is_dialog
            || tag.eq_ignore_ascii_case("audio")
            || tag.eq_ignore_ascii_case("iframe")
            || tag == "bdi"),
    );
    let (mut extra_flags, mut inline_style) = (0u8, None);
    let (mut has_inline_inherit, mut has_inline_url, mut is_checkable_input) =
        (false, false, false);
    let (mut seen_dir, mut seen_style, mut seen_no_ns_type) = (false, false, false);
    if let Some(attrs) = node.attrs() {
        for attr in attrs {
            match attr.name.local.as_str() {
                "popover" => (is_uncacheable, shareable_ok) = (true, false),
                "dir" => {
                    if !seen_dir {
                        seen_dir = true;
                        is_uncacheable |= attr.value.trim().eq_ignore_ascii_case("auto");
                    }
                    shareable_ok = false;
                }
                "lang" | "xml:lang" => shareable_ok = false,
                "hidden" if attr.value.trim().eq_ignore_ascii_case("until-found") => {
                    shareable_ok = false;
                }
                "hidden" => extra_flags |= 1 << 3,
                "type" if is_input => {
                    if !seen_no_ns_type && attr.name.ns.is_empty() {
                        seen_no_ns_type = true;
                        is_checkable_input = node.first_child.is_none()
                            && (attr.value.eq_ignore_ascii_case("checkbox")
                                || attr.value.eq_ignore_ascii_case("radio"));
                    }
                    let t = attr.value.trim();
                    if t.eq_ignore_ascii_case("hidden") || t.eq_ignore_ascii_case("tel") {
                        shareable_ok = false;
                    }
                }
                "height" if is_td_th_tr => shareable_ok = false,
                "width" | "valign" | "nowrap" if is_td_th => shareable_ok = false,
                "clip-path" if !is_html_ns => shareable_ok = false,
                "style" if !seen_style => {
                    seen_style = true;
                    let s = attr.value.as_str();
                    inline_style = Some(s);
                    if s.len() > MAX_SHARED_INLINE_STYLE_LEN {
                        shareable_ok = false;
                    }
                    has_inline_inherit = contains_inherit_ascii_ci(s);
                    has_inline_url = check_inline_url
                        && s.len() >= 5
                        && s.as_bytes().contains(&b'(')
                        && s.as_bytes()
                            .windows(4)
                            .any(|w| w.eq_ignore_ascii_case(b"url("));
                }
                "href" if tag == "a" => extra_flags |= 1 << 2,
                _ => {}
            }
        }
    }
    IncElemInspect {
        share_flags: shareable_ok.then_some(extra_flags),
        inline_style,
        is_uncacheable,
        has_inline_inherit,
        has_inline_url,
        is_checkable_input,
    }
}

/// Returns `Some((extra_flags, short_inline_style))` iff every input
/// `cascade_element_indexed` reads from this element's DOM node is purely
/// determined by `(tag, is_html_ns, extra_flags, focus_visible,
/// short_inline_style, parent, root_fs, matched_idx)`.
#[inline]
pub(crate) fn shareable_element_flags<'a>(
    tag: &str,
    is_html_ns: bool,
    attrs: Option<&'a [Attribute]>,
) -> Option<(u8, Option<&'a str>)> {
    if tag.eq_ignore_ascii_case("dialog")
        || tag.eq_ignore_ascii_case("audio")
        || tag.eq_ignore_ascii_case("iframe")
        || tag == "bdi"
    {
        return None;
    }
    let (is_input, is_td_th) = (
        tag.eq_ignore_ascii_case("input"),
        matches!(tag, "td" | "th"),
    );
    let is_td_th_tr = is_td_th || tag == "tr";
    let (mut extra_flags, mut inline_style) = (0u8, None);
    if let Some(attrs) = attrs {
        for attr in attrs {
            match attr.name.local.as_str() {
                "popover" | "lang" | "xml:lang" | "dir" => return None,
                "hidden" if attr.value.trim().eq_ignore_ascii_case("until-found") => return None,
                "hidden" => extra_flags |= 1 << 3,
                "type" if is_input => {
                    let t = attr.value.trim();
                    if t.eq_ignore_ascii_case("hidden") || t.eq_ignore_ascii_case("tel") {
                        return None;
                    }
                }
                "height" if is_td_th_tr => return None,
                "width" | "valign" | "nowrap" if is_td_th => return None,
                "clip-path" if !is_html_ns => return None,
                "style" if inline_style.is_none() => {
                    if attr.value.len() > MAX_SHARED_INLINE_STYLE_LEN {
                        return None;
                    }
                    inline_style = Some(attr.value.as_str());
                }
                "href" if tag == "a" => extra_flags |= 1 << 2,
                _ => {}
            }
        }
    }
    Some((extra_flags, inline_style))
}

/// Parent-scoped last-sibling style reuse entry for cold `cascade_walk` passes
/// (`memo.is_none() && anim_custom.is_none() && gated.is_none()`): avoids
/// `StyleShareCache` hashing, HashMap lookup, pseudo evaluation, and
/// `WalkFrame` construction for consecutive identical direct siblings.
pub(crate) struct LastSiblingStyle {
    pub(crate) flags: u8,
    pub(crate) prev_nid: NodeId,
    pub(crate) has_inline: bool,
    pub(crate) final_cs: Arc<ComputedStyle>,
    pub(crate) my_share_id: u64,
    pub(crate) my_inherit_face: Option<InheritFace>,
    pub(crate) node_flags: u8,
}

impl LastSiblingStyle {
    /// True iff `child_id` has identical tag, namespace, focus-visible flag,
    /// shareable flags, inline `style`, normal matched rules, and pseudo
    /// matched rules as `self`, so `self.final_cs` can be reused directly.
    #[inline]
    pub(crate) fn matches_sibling(
        &self,
        view: &diting_dom::DomReadView<'_>,
        child_id: NodeId,
        cnode: &Node,
        normal_cur: &[(usize, u32)],
        normal_prev: &[(usize, u32)],
        pseudo_ok: impl FnOnce() -> bool,
    ) -> bool {
        let Some(cel) = cnode.as_element() else {
            return false;
        };
        let Some(pnode) = view.get(self.prev_nid) else {
            return false;
        };
        let Some(pel) = pnode.as_element() else {
            return false;
        };
        if cel.local != pel.local {
            return false;
        }
        let is_html_ns = &*cel.ns == "http://www.w3.org/1999/xhtml";
        let Some((extra_flags, inline_opt)) =
            shareable_element_flags(cel.local.as_str(), is_html_ns, cnode.attrs())
        else {
            return false;
        };
        let flags =
            (is_html_ns as u8) | ((view.is_focus_visible(child_id) as u8) << 1) | extra_flags;
        if flags != self.flags || inline_opt.is_some() != self.has_inline {
            return false;
        }
        if normal_cur != normal_prev {
            return false;
        }
        if self.has_inline && inline_opt != pnode.get_attribute("style") {
            return false;
        }
        pseudo_ok()
    }

    /// Construct a `LastSiblingStyle` from a completed `cascade_leave` frame
    /// when safe for direct sibling reuse on cold walks.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn from_leave(
        cold_direct: bool,
        zoomed: bool,
        pseudo_cacheable: bool,
        before_shared: bool,
        after_shared: bool,
        node_flags: u8,
        cs: &Arc<ComputedStyle>,
        share_sig: Option<(u8, bool)>,
        nid: NodeId,
        my_share_id: u64,
        my_inherit_face: Option<InheritFace>,
    ) -> Option<Self> {
        if !cold_direct
            || zoomed
            || !pseudo_cacheable
            || !before_shared
            || !after_shared
            || (node_flags & 5) != 0
            || cs.animation.is_some()
            || !cs.counter_reset.is_empty()
            || !cs.counter_increment.is_empty()
            || cs.quotes.is_some()
        {
            return None;
        }
        let (flags, has_inline) = share_sig?;
        Some(Self {
            flags,
            prev_nid: nid,
            has_inline,
            final_cs: Arc::clone(cs),
            my_share_id,
            my_inherit_face,
            node_flags,
        })
    }
}

/// Flat CSR-shaped rule buckets for one cascade pass, sized O(rows.len()) so
/// orphan/iframe subtrees or sparse pseudo-element hits never allocate dense
/// tables proportional to `DomTree::node_slot_count()`.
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
