//! Full `Arc`-shared cascade walk, compact unique-selector rule mapping,
//! persistent `StyleShareCache` LRU, and delta diff for [`StyleTree`].
//!
//! Used on cold frames, stylesheet/environment changes, CSS counters/quotes,
//! active CSS transitions/custom-property animations, or when an incremental
//! dirty walk exceeds its visit budget.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use diting_css::{ComputedStyle, ParsedRule};
use diting_dom::tree::{DIRTY_LAYOUT_MASK, DIRTY_STYLE_MASK, DomTree, Node, NodeId};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

use crate::cascade_walk::{
    CascadeBucketStorage, CascadeWalkCtx, StyleShareCache, StyleSink, visit_with_share_cache,
};
use crate::counters::CounterState;
use crate::style_memo::{self, CachedNodeBuckets};
use crate::style_tree::{SharedStyleMap, StyleNodeMeta, StyleTree};
use crate::style_tree_hash::{
    contains_inherit_ascii_ci, content_is_element_independent, is_css_inherited_prop,
    is_pure_childless_fixed_cb_toggle, resolve_inc_pseudo, scan_sheet_features,
    style_inherited_hash, synth_css_key,
};
use crate::style_tree_meta::{StyleMetaTable, WarmInPlaceSink};

const COMPACT_CSS_KEY_SALT: u64 = 0x434f_4d50_4143_5431;
const IFRAME_SHARE_LRU_CAP: usize = 24;
/// Total canonical `ComputedStyle` budget across all parked entries in
/// `IFRAME_SHARE_CACHE_LRU`. Keeps all 20 Speedometer suites warm (~3k styles
/// total) while bounding worst-case RSS on heavy multi-page browsing.
const IFRAME_SHARE_LRU_TOTAL_STYLES_CAP: usize = 12_000;

type CachedCanonHashes = Vec<Option<(u64, u64, bool)>>;

/// Pure-function environment key for reusing a [`StyleShareCache`] across
/// frames or identical-stylesheet iframes.
#[derive(Clone, PartialEq)]
pub(super) struct ShareCacheEnvKey {
    pub(super) rules_len: usize,
    pub(super) rules_fp: (u64, u64),
    pub(super) viewport_bits: (u32, u32),
    pub(super) registry: diting_css::props::RegistrySnapshot,
    pub(super) quirks: bool,
}

thread_local! {
    static IFRAME_SHARE_CACHE_LRU: RefCell<Vec<(ShareCacheEnvKey, StyleShareCache, CachedCanonHashes)>> =
        const { RefCell::new(Vec::new()) };
}

pub(super) fn clear_thread_iframe_share_cache() {
    IFRAME_SHARE_CACHE_LRU.with(|c| c.borrow_mut().clear());
}

pub(super) fn take_iframe_share_cache(
    key: &ShareCacheEnvKey,
) -> Option<(StyleShareCache, CachedCanonHashes)> {
    IFRAME_SHARE_CACHE_LRU.with(|c| {
        let mut v = c.borrow_mut();
        v.iter().position(|(k, _, _)| k == key).map(|pos| {
            let (_, sc, ch) = v.remove(pos);
            (sc, ch)
        })
    })
}

pub(super) fn put_iframe_share_cache(
    key: ShareCacheEnvKey,
    mut sc: StyleShareCache,
    mut ch: CachedCanonHashes,
) {
    sc.shrink_for_lru();
    ch.shrink_to_fit();
    let incoming = sc.canonical_len();
    IFRAME_SHARE_CACHE_LRU.with(|c| {
        let mut v = c.borrow_mut();
        if let Some(pos) = v.iter().position(|(k, _, _)| k == &key) {
            v.remove(pos);
        }
        let mut total: usize = v.iter().map(|(_, s, _)| s.canonical_len()).sum();
        while !v.is_empty()
            && (v.len() >= IFRAME_SHARE_LRU_CAP
                || total.saturating_add(incoming) > IFRAME_SHARE_LRU_TOTAL_STYLES_CAP)
        {
            let (_, evicted, _) = v.remove(0);
            total = total.saturating_sub(evicted.canonical_len());
        }
        v.push((key, sc, ch));
    });
}

pub(super) fn compute_rules_env_fp(
    rules: &[ParsedRule],
    rule_hashes: &[(u64, u64)],
    layer_ranks: &[u32],
) -> (u64, u64) {
    let mut h1 = FxHasher::with_seed(0x7363_656e_765f_3131usize);
    let mut h2 = FxHasher::with_seed(0x9e37_79b9_7f4a_7c15usize);
    rules.len().hash(&mut h1);
    rules.len().hash(&mut h2);
    for ((r, &(a, b)), &lr) in rules.iter().zip(rule_hashes).zip(layer_ranks) {
        a.hash(&mut h1);
        b.hash(&mut h1);
        lr.hash(&mut h1);
        r.base_url.as_deref().hash(&mut h1);

        b.hash(&mut h2);
        lr.hash(&mut h2);
        a.hash(&mut h2);
        if let Some(u) = r.base_url.as_deref() {
            u.len().hash(&mut h2);
            u.hash(&mut h2);
        } else {
            0u8.hash(&mut h2);
        }
    }
    (h1.finish(), h2.finish())
}

/// True when `v` contains a CSS `url(...)` whose target is relative (i.e. NOT
/// `data:`, `http://`, `https://`, `#`, or `about:`), meaning resolution could
/// depend on `current_doc_base_url()`.
fn value_has_relative_url(v: &str) -> bool {
    let bytes = v.as_bytes();
    if bytes.len() < 5 {
        return false;
    }
    let mut i = 0usize;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4].eq_ignore_ascii_case(b"url(") {
            let mut rest = v[i + 4..].trim_start();
            if let Some(stripped) = rest.strip_prefix('"').or_else(|| rest.strip_prefix('\'')) {
                rest = stripped.trim_start();
            }
            if !rest.is_empty() && !rest.starts_with(')') {
                let b = rest.as_bytes();
                let is_abs = b.starts_with(b"#")
                    || (b.len() >= 5 && b[..5].eq_ignore_ascii_case(b"data:"))
                    || (b.len() >= 7 && b[..7].eq_ignore_ascii_case(b"http://"))
                    || (b.len() >= 8 && b[..8].eq_ignore_ascii_case(b"https://"))
                    || (b.len() >= 6 && b[..6].eq_ignore_ascii_case(b"about:"));
                if !is_abs {
                    return true;
                }
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    false
}

/// Compact unique-selector mapping over a stylesheet's `ParsedRule` slice:
/// 1. Suppresses strictly shadowed byte-identical rules `(selector, decls, layer, base_url)`
///    and empty-declaration rules (`parsed_decls().is_empty()`).
/// 2. Collapses multiple surviving rules sharing the exact same `selector` string
///    into one selector-matching slot `ci` while expanding back to exact ascending
///    original rule indices `ri` during bucket build and incremental patching.
#[derive(Default)]
pub(crate) struct CompactRuleMap {
    pub(crate) unique_rep_rules: Box<[usize]>,
    pub(crate) rule_to_compact: Box<[u32]>,
    pub(crate) group_offsets: Box<[u32]>,
    pub(crate) group_rules: Box<[usize]>,
    pub(crate) is_identity: bool,
}

pub(super) struct CompactSheetFeatures {
    pub(super) has_explicit_inherit: bool,
    pub(super) has_custom_inherit: bool,
    pub(super) has_relative_url: bool,
}

impl CompactRuleMap {
    pub(super) fn build(
        rules: &[ParsedRule],
        rule_hashes: &[(u64, u64)],
    ) -> (Self, CompactSheetFeatures) {
        let n = rules.len();
        if n == 0 {
            let (has_explicit_inherit, has_custom_inherit, _) = scan_sheet_features(rules);
            return (
                Self {
                    is_identity: true,
                    ..Self::default()
                },
                CompactSheetFeatures {
                    has_explicit_inherit,
                    has_custom_inherit,
                    has_relative_url: false,
                },
            );
        }
        type SeenRuleKey<'a> = (&'a str, (u64, u64), u32, Option<&'a str>);
        let mut suppressed = vec![false; n];
        let mut seen: FxHashMap<SeenRuleKey<'_>, usize> =
            FxHashMap::with_capacity_and_hasher(n, Default::default());
        for (ri, r) in rules.iter().enumerate().rev() {
            if r.parsed_decls().is_empty() {
                suppressed[ri] = true;
                continue;
            }
            let k = (
                r.selector.as_str(),
                rule_hashes[ri],
                r.layer,
                r.base_url.as_deref(),
            );
            if let Some(&prev) = seen.get(&k)
                && rules[prev].declarations == r.declarations
            {
                suppressed[ri] = true;
            } else {
                seen.entry(k).or_insert(ri);
            }
        }
        let mut has_explicit_inherit = false;
        let mut has_custom_inherit = false;
        let mut has_relative_url = false;
        let mut sel_to_ci: FxHashMap<&str, u32> =
            FxHashMap::with_capacity_and_hasher(n, Default::default());
        let mut unique_rep_rules: Vec<usize> = Vec::with_capacity(n);
        let mut group_counts: Vec<u32> = Vec::with_capacity(n);
        let mut rule_to_compact = vec![u32::MAX; n];
        let mut surviving_total = 0usize;

        for (ri, r) in rules.iter().enumerate() {
            if suppressed[ri] {
                continue;
            }
            surviving_total += 1;
            let ci = match sel_to_ci.get(r.selector.as_str()) {
                Some(&existing) => {
                    group_counts[existing as usize] += 1;
                    existing
                }
                None => {
                    let next = unique_rep_rules.len() as u32;
                    sel_to_ci.insert(r.selector.as_str(), next);
                    unique_rep_rules.push(ri);
                    group_counts.push(1);
                    next
                }
            };
            rule_to_compact[ri] = ci;

            if !(has_explicit_inherit && has_custom_inherit && has_relative_url) {
                for d in r.parsed_decls() {
                    if !d.is_custom {
                        let name = d.name.as_str();
                        if !has_explicit_inherit
                            && !is_css_inherited_prop(name)
                            && contains_inherit_ascii_ci(&d.value)
                        {
                            has_explicit_inherit = true;
                        }
                        if !has_relative_url
                            && matches!(name, "background" | "background-image" | "mask-image")
                            && value_has_relative_url(&d.value)
                        {
                            has_relative_url = true;
                        }
                    } else {
                        if !has_custom_inherit && contains_inherit_ascii_ci(&d.value) {
                            has_explicit_inherit = true;
                            has_custom_inherit = true;
                        }
                        if !has_relative_url && value_has_relative_url(&d.value) {
                            has_relative_url = true;
                        }
                    }
                    if has_explicit_inherit && has_custom_inherit && has_relative_url {
                        break;
                    }
                }
            }
        }

        let is_identity = unique_rep_rules.len() == n;
        let (group_offsets, group_rules) = if is_identity {
            (Box::default(), Box::default())
        } else {
            let ulen = unique_rep_rules.len();
            let mut offsets = vec![0u32; ulen + 1];
            for i in 0..ulen {
                offsets[i + 1] = offsets[i] + group_counts[i];
            }
            let mut flat = vec![0usize; surviving_total];
            for (ri, &ci) in rule_to_compact.iter().enumerate() {
                if ci != u32::MAX {
                    let c = ci as usize;
                    let at = offsets[c] as usize;
                    flat[at] = ri;
                    offsets[c] = (at + 1) as u32;
                }
            }
            offsets.copy_within(0..ulen, 1);
            offsets[0] = 0;
            (offsets.into_boxed_slice(), flat.into_boxed_slice())
        };
        (
            Self {
                unique_rep_rules: unique_rep_rules.into_boxed_slice(),
                rule_to_compact: rule_to_compact.into_boxed_slice(),
                group_offsets,
                group_rules,
                is_identity,
            },
            CompactSheetFeatures {
                has_explicit_inherit,
                has_custom_inherit,
                has_relative_url,
            },
        )
    }

    #[inline]
    pub(crate) fn match_selectors<'a>(&self, rules: &'a [ParsedRule]) -> Vec<&'a str> {
        if self.is_identity {
            rules.iter().map(|r| r.selector.as_str()).collect()
        } else {
            self.unique_rep_rules
                .iter()
                .map(|&ri| rules[ri].selector.as_str())
                .collect()
        }
    }

    #[inline]
    pub(crate) fn match_css_key(&self, effective_css_key: u64) -> u64 {
        if self.is_identity {
            effective_css_key
        } else {
            let s = effective_css_key ^ COMPACT_CSS_KEY_SALT;
            if s == 0 { 1 } else { s }
        }
    }

    #[inline]
    pub(crate) fn rule_to_compact_opt(&self) -> Option<&[u32]> {
        (!self.is_identity).then_some(&self.rule_to_compact)
    }

    #[inline]
    pub(crate) fn group_for(&self, ci: usize) -> &[usize] {
        &self.group_rules[self.group_offsets[ci] as usize..self.group_offsets[ci + 1] as usize]
    }
}

#[inline]
pub(super) fn is_checkable_input_node(n: &Node) -> bool {
    n.first_child.is_none()
        && n.as_element().is_some_and(|e| {
            e.local.as_str().eq_ignore_ascii_case("input")
                && !n.get_attribute_ns("", "type").is_some_and(|ty| {
                    let t = ty.trim();
                    t.eq_ignore_ascii_case("button")
                        || t.eq_ignore_ascii_case("submit")
                        || t.eq_ignore_ascii_case("reset")
                        || t.eq_ignore_ascii_case("image")
                })
        })
}

pub(super) fn style_uses_counters_or_quotes(cs: &ComputedStyle) -> bool {
    if !cs.counter_reset.is_empty() || !cs.counter_increment.is_empty() || cs.quotes.is_some() {
        return true;
    }
    if let Some(pp) = cs.pseudos.as_deref() {
        for p in [pp.before.as_ref(), pp.after.as_ref()]
            .into_iter()
            .flatten()
        {
            if !p.counter_reset.is_empty()
                || !p.counter_increment.is_empty()
                || p.content
                    .as_ref()
                    .is_some_and(|cv| !cv.is_walk_independent())
            {
                return true;
            }
        }
    }
    false
}

#[inline]
pub(super) fn lookup_or_compute_hashes(
    cs: &Arc<ComputedStyle>,
    canon_sid: u32,
    canon_hashes: &mut Vec<Option<(u64, u64, bool)>>,
    arc_hashes: &mut FxHashMap<usize, (u64, u64, bool)>,
) -> (u64, u64, bool) {
    if canon_sid != 0 && cs.pseudos.is_none() && cs.zoom_accum == 1.0 && cs.animation.is_none() {
        let idx = canon_sid as usize;
        if idx >= canon_hashes.len() {
            canon_hashes.resize(idx + 1, None);
        }
        if let Some(hit) = canon_hashes[idx] {
            return hit;
        }
        let val = (
            style_memo::style_layout_fields_hash(cs),
            style_inherited_hash(cs),
            style_uses_counters_or_quotes(cs),
        );
        canon_hashes[idx] = Some(val);
        return val;
    }
    let ptr_key = Arc::as_ptr(cs) as usize;
    *arc_hashes.entry(ptr_key).or_insert_with(|| {
        (
            style_memo::style_layout_fields_hash(cs),
            style_inherited_hash(cs),
            style_uses_counters_or_quotes(cs),
        )
    })
}

/// Resolve one walk-independent `::before` / `::after` pseudo-element during
/// incremental style recalculation, reusing `share_cache` for canonical hosts.
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_inc_pseudo_cached(
    tree: &DomTree,
    nid: NodeId,
    rules: &[ParsedRule],
    bucket: &[(usize, u32)],
    pseudo_content_rule: &[bool],
    host: &ComputedStyle,
    root_fs: f32,
    viewport: (f32, f32),
    kind: usize,
    host_share_id: Option<u64>,
    share_cache: &mut StyleShareCache,
) -> Result<(Option<Arc<ComputedStyle>>, bool), ()> {
    if bucket.is_empty()
        || !bucket
            .iter()
            .any(|&(ri, _)| pseudo_content_rule.get(ri).copied().unwrap_or(false))
    {
        return Ok((None, true));
    }
    let canon_host = host_share_id.filter(|&id| StyleShareCache::is_canonical_id(id));
    if let Some(sid) = canon_host
        && let Some(hit) = share_cache.lookup_pseudo(sid, kind, root_fs.to_bits(), bucket)
    {
        return Ok((hit, true));
    }
    let resolved = resolve_inc_pseudo(
        tree,
        nid,
        rules,
        bucket,
        pseudo_content_rule,
        host,
        root_fs,
        viewport,
    )?;
    let elem_indep = resolved
        .as_ref()
        .and_then(|p| p.content.as_ref())
        .is_none_or(content_is_element_independent);
    let arc_opt = resolved.map(Arc::new);
    if let Some(sid) = canon_host
        && elem_indep
    {
        let backed = share_cache.insert_pseudo(
            sid,
            kind,
            root_fs.to_bits(),
            bucket,
            arc_opt.as_ref().map(Arc::clone),
        );
        return Ok((arc_opt, backed));
    }
    Ok((arc_opt, false))
}

/// Cached variant of `is_pure_childless_fixed_cb_toggle` avoiding two 1.7 KB
/// `ComputedStyle` clones per toggle for canonical shared style pairs.
#[allow(clippy::too_many_arguments)]
pub(super) fn is_pure_fixed_cb_toggle_cached(
    tree: &DomTree,
    has_shadows: bool,
    nid: NodeId,
    old_cs: &Arc<ComputedStyle>,
    new_cs: &Arc<ComputedStyle>,
    old_meta: &StyleNodeMeta,
    new_canon_sid: u32,
    new_has_pseudo: bool,
    new_zoomed: bool,
    fixed_cb_cache: &mut FxHashMap<(u32, u32), bool>,
) -> bool {
    let cache_key = (old_meta.share_id != 0
        && new_canon_sid != 0
        && !old_meta.has_pseudo
        && !new_has_pseudo
        && old_meta.zoom_accum_bits == 1.0f32.to_bits()
        && !new_zoomed
        && old_cs.animation.is_none()
        && new_cs.animation.is_none())
    .then_some((old_meta.share_id, new_canon_sid));
    let Some(k) = cache_key else {
        return is_pure_childless_fixed_cb_toggle(tree, has_shadows, nid, old_cs, new_cs);
    };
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
    if let Some(&hit) = fixed_cb_cache.get(&k) {
        return hit;
    }
    let mut a = (**old_cs).clone();
    let mut b = (**new_cs).clone();
    a.strip_paint_for_solve_eq();
    b.strip_paint_for_solve_eq();
    a.transform = None;
    b.transform = None;
    let eq = a == b;
    if fixed_cb_cache.len() < 256 {
        fixed_cb_cache.insert(k, eq);
    }
    eq
}

/// Single-pass cold-build `StyleSink` populating `StyleTree`'s maps, meta,
/// deltas, and flags directly during `cascade_walk::visit_with_share_cache`.
struct ColdStyleSink<'a> {
    styles: &'a mut SharedStyleMap,
    meta: &'a mut StyleMetaTable,
    pseudo_nodes: &'a mut FxHashSet<NodeId>,
    animated_nodes: &'a mut FxHashSet<NodeId>,
    always_check_nodes: &'a mut Vec<NodeId>,
    dirty_layout_nodes: &'a mut Vec<NodeId>,
    dirty_paint_nodes: &'a mut Vec<NodeId>,
    canon_hashes: &'a mut Vec<Option<(u64, u64, bool)>>,
    arc_hashes: FxHashMap<usize, (u64, u64, bool)>,
    run_gen: u32,
    has_shadows: bool,
    cache_persisted: bool,
    has_anim: bool,
    has_inline_inherit: bool,
    tree_has_inline_url: bool,
    tree_has_counters_or_quotes: bool,
    tree_has_slots: bool,
}

impl StyleSink for ColdStyleSink<'_> {
    const NEEDS_META: bool = true;

    fn with_capacity(_cap: usize) -> Self {
        unreachable!("ColdStyleSink is constructed directly")
    }

    #[inline]
    fn len(&self) -> usize {
        self.styles.len()
    }

    #[inline]
    fn get_style(&self, id: NodeId) -> Option<&ComputedStyle> {
        self.styles.get(&id).map(Arc::as_ref)
    }

    #[inline]
    fn insert_arc(&mut self, id: NodeId, style: Arc<ComputedStyle>) {
        self.styles.insert(id, style);
    }

    #[inline]
    fn insert_arc_meta(
        &mut self,
        nid: NodeId,
        cs: Arc<ComputedStyle>,
        raw_share_id: u64,
        inherit_face: Option<(u64, bool)>,
        child_root_fs: f32,
        attr_rev: u32,
        node_flags: u8,
    ) {
        if cs.animation.is_some() {
            self.has_anim = true;
            self.animated_nodes.insert(nid);
        }
        let is_uncacheable = (node_flags & 1) != 0;
        let has_inline_inherit = (node_flags & 2) != 0;
        if self.has_shadows && (node_flags & 4) != 0 {
            self.tree_has_slots = true;
        }
        if (node_flags & 8) != 0 {
            self.tree_has_inline_url = true;
        }
        if has_inline_inherit {
            self.has_inline_inherit = true;
        }
        if is_uncacheable {
            self.always_check_nodes.push(nid);
        }
        let canon_sid = if self.cache_persisted && StyleShareCache::is_canonical_id(raw_share_id) {
            raw_share_id as u32
        } else {
            0
        };
        let (inherit_face_id, inherit_face_var) = if self.cache_persisted {
            inherit_face.unwrap_or((0, false))
        } else {
            (0, false)
        };
        let (layout_hash, inherited_hash, uses_cq) =
            lookup_or_compute_hashes(&cs, canon_sid, self.canon_hashes, &mut self.arc_hashes);
        if uses_cq {
            self.tree_has_counters_or_quotes = true;
        }
        let has_pseudo = cs.pseudos.is_some();
        if has_pseudo {
            self.pseudo_nodes.insert(nid);
        }
        let zoom_accum_bits = cs.zoom_accum.to_bits();
        self.dirty_layout_nodes.push(nid);
        self.dirty_paint_nodes.push(nid);
        self.meta.insert(
            nid,
            StyleNodeMeta {
                layout_hash,
                inherited_hash,
                child_root_fs_bits: child_root_fs.to_bits(),
                zoom_accum_bits,
                attr_rev,
                nid_raw: nid.raw(),
                has_pseudo,
                is_uncacheable,
                has_inline_inherit,
                last_seen: self.run_gen,
                share_id: canon_sid,
                inherit_face_id,
                inherit_face_var,
            },
        );
        self.styles.insert(nid, cs);
    }

    fn apply_transitions(
        &mut self,
        _transitions: &[diting_css::CssTransition],
        _css_time: Option<f64>,
    ) {
    }
}

/// DFS-order warm sink retaining per-node `(cs, share_id, inherit_face,
/// child_root_fs, attr_rev, flags)` for zero-rescan diffing against previous
/// `StyleTree` state without per-node `fresh.get(&nid)` hash lookups.
struct WarmMetaEntry {
    nid: NodeId,
    cs: Arc<ComputedStyle>,
    canon_sid: u32,
    iface_id: u64,
    iface_var: bool,
    cfs_bits: u32,
    attr_rev: u32,
    node_flags: u8,
}

struct WarmMetaSink {
    styles: SharedStyleMap,
    entries: Vec<WarmMetaEntry>,
    cache_persisted: bool,
}

impl StyleSink for WarmMetaSink {
    const NEEDS_META: bool = true;

    fn with_capacity(cap: usize) -> Self {
        Self {
            styles: FxHashMap::with_capacity_and_hasher(cap, Default::default()),
            entries: Vec::with_capacity(cap),
            cache_persisted: false,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.styles.len()
    }

    #[inline]
    fn get_style(&self, id: NodeId) -> Option<&ComputedStyle> {
        self.styles.get(&id).map(Arc::as_ref)
    }

    #[inline]
    fn insert_arc(&mut self, id: NodeId, style: Arc<ComputedStyle>) {
        self.styles.insert(id, style);
    }

    #[inline]
    fn insert_arc_meta(
        &mut self,
        nid: NodeId,
        cs: Arc<ComputedStyle>,
        raw_share_id: u64,
        inherit_face: Option<(u64, bool)>,
        child_root_fs: f32,
        attr_rev: u32,
        node_flags: u8,
    ) {
        let canon_sid = if self.cache_persisted && StyleShareCache::is_canonical_id(raw_share_id) {
            raw_share_id as u32
        } else {
            0
        };
        let (iface_id, iface_var) = if self.cache_persisted {
            inherit_face.unwrap_or((0, false))
        } else {
            (0, false)
        };
        self.entries.push(WarmMetaEntry {
            nid,
            cs: Arc::clone(&cs),
            canon_sid,
            iface_id,
            iface_var,
            cfs_bits: child_root_fs.to_bits(),
            attr_rev,
            node_flags,
        });
        self.styles.insert(nid, cs);
    }

    fn apply_transitions(
        &mut self,
        transitions: &[diting_css::CssTransition],
        css_time: Option<f64>,
    ) {
        self.styles.apply_transitions(transitions, css_time);
    }
}

impl StyleTree {
    pub(super) fn return_share_cache_to_lru(&mut self) {
        if let (Some(env), Some(sc)) = (self.share_cache_env.take(), self.share_cache.take()) {
            let ch = std::mem::take(&mut self.canon_hashes);
            if self.within_root.is_some()
                && !self.sheet_has_relative_url
                && !self.tree_has_inline_url
            {
                put_iframe_share_cache(env, sc, ch);
            }
        } else {
            self.share_cache = None;
            self.share_cache_env = None;
            self.canon_hashes.clear();
        }
        self.fixed_cb_cache.clear();
    }

    pub(super) fn refresh_sheet_metadata(
        &mut self,
        rules: &[ParsedRule],
        css_key: Option<u64>,
        registry: diting_css::props::RegistrySnapshot,
        viewport_bits: (u32, u32),
        quirks: bool,
    ) {
        self.return_share_cache_to_lru();
        let rule_hashes: Vec<(u64, u64)> = rules.iter().map(style_memo::rule_fingerprint).collect();
        let layer_ranks = diting_css::rule_layer_ranks(rules);
        let eff_key = css_key
            .filter(|&k| k != 0)
            .unwrap_or_else(|| synth_css_key(&rule_hashes, &layer_ranks));
        let (compact_map, features) = CompactRuleMap::build(rules, &rule_hashes);
        let env_key = if !features.has_relative_url {
            let rules_fp = compute_rules_env_fp(rules, &rule_hashes, &layer_ranks);
            Some(ShareCacheEnvKey {
                rules_len: rules.len(),
                rules_fp,
                viewport_bits,
                registry: registry.clone(),
                quirks,
            })
        } else {
            None
        };
        if let Some(ref ek) = env_key {
            let mut sc = if self.within_root.is_some()
                && let Some((sc, ch)) = take_iframe_share_cache(ek)
            {
                self.canon_hashes = ch;
                sc
            } else {
                StyleShareCache::new()
            };
            sc.set_sheet_no_explicit_inherit(!features.has_explicit_inherit);
            self.share_cache = Some(sc);
            self.share_cache_env = env_key;
        }
        self.rule_hashes = rule_hashes;
        self.layer_ranks = layer_ranks;
        self.rules_len = rules.len();
        self.css_key = css_key;
        self.effective_css_key = eff_key;
        self.compact_map = compact_map;
        self.sheet_has_explicit_inherit = features.has_explicit_inherit;
        self.sheet_has_custom_inherit = features.has_custom_inherit;
        self.sheet_has_relative_url = features.has_relative_url;
        self.tree_has_inline_url = false;
        self.tree_has_counters_or_quotes = false;
        self.tree_has_slots = false;
        self.registry = registry;
        self.viewport_bits = viewport_bits;
        self.buckets = None;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn recalc_full_shared(
        &mut self,
        tree: &DomTree,
        rules: &[ParsedRule],
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        transitions: &[diting_css::CssTransition],
        viewport: (f32, f32),
        css_key: Option<u64>,
        anim_custom: Option<&crate::cascade::AnimCustomOverrides>,
        has_shadows: bool,
    ) -> &SharedStyleMap {
        let match_sels = self.compact_map.match_selectors(rules);
        let match_key = self.compact_map.match_css_key(self.effective_css_key);
        let (sets, _, new_rev, _) = match self.within_root {
            None => tree.rule_match_sets_incremental_patched(
                &match_sels,
                match_key,
                has_shadows,
                |_, _, _, _| {},
            ),
            Some(root) => tree.rule_match_sets_within_incremental_patched(
                &match_sels,
                root,
                match_key,
                |_, _, _, _| {},
            ),
        };
        let built = CachedNodeBuckets::build_from_sets_mapped(
            match_key,
            rules,
            new_rev,
            &sets,
            self.compact_map.rule_to_compact_opt(),
        );
        let storage = match self.within_root {
            None => CascadeBucketStorage::Cached(built),
            Some(r) => CascadeBucketStorage::CachedIframe(r, built),
        };
        self.run_full_walk_with_storage(
            tree,
            rules,
            keyframes,
            css_time,
            transitions,
            viewport,
            css_key,
            anim_custom,
            has_shadows,
            storage,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn recalc_full_shared_with_buckets(
        &mut self,
        tree: &DomTree,
        rules: &[ParsedRule],
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        transitions: &[diting_css::CssTransition],
        viewport: (f32, f32),
        anim_custom: Option<&crate::cascade::AnimCustomOverrides>,
        has_shadows: bool,
    ) -> &SharedStyleMap {
        let b = self
            .buckets
            .take()
            .expect("buckets present for full_shared_with_buckets");
        let storage = match self.within_root {
            None => CascadeBucketStorage::Cached(b),
            Some(r) => CascadeBucketStorage::CachedIframe(r, b),
        };
        let css_key = self.css_key;
        self.run_full_walk_with_storage(
            tree,
            rules,
            keyframes,
            css_time,
            transitions,
            viewport,
            css_key,
            anim_custom,
            has_shadows,
            storage,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_full_walk_with_storage(
        &mut self,
        tree: &DomTree,
        rules: &[ParsedRule],
        keyframes: &diting_css::KeyframesMap,
        css_time: Option<f64>,
        transitions: &[diting_css::CssTransition],
        viewport: (f32, f32),
        _css_key: Option<u64>,
        anim_custom: Option<&crate::cascade::AnimCustomOverrides>,
        has_shadows: bool,
        storage: CascadeBucketStorage,
    ) -> &SharedStyleMap {
        let had_previous = !self.styles.is_empty() && self.last_dom_tree_id == tree.tree_id();
        self.full_rebuild_last_sync = !had_previous;
        self.run_gen = self.run_gen.wrapping_add(1).max(1);
        let run_gen = self.run_gen;

        let walk_ctx = CascadeWalkCtx {
            tree,
            rules,
            buckets: &storage,
            has_pseudo: storage.has_pseudo(),
            has_shadows,
            keyframes,
            css_time,
            gated: None,
            viewport,
            styles_trace: false,
            anim_custom,
        };
        let mut memo: Option<style_memo::MemoRun> = None;

        let est_nodes = match &storage {
            CascadeBucketStorage::Cached(b) | CascadeBucketStorage::CachedIframe(_, b) => {
                b.estimated_node_count()
            }
            CascadeBucketStorage::Csr { .. } => 64,
        };
        let init_cap = self.styles.len().max(est_nodes);
        let root_nodes: Vec<NodeId> = match self.within_root {
            Some(root) if tree.with_node(root, |n| n.is_element()).unwrap_or(false) => vec![root],
            Some(root) => tree.children(root),
            None => tree.children(tree.document()),
        };

        let cache_persisted = anim_custom.is_none() && self.share_cache_env.is_some();
        let mut share_cache = if cache_persisted {
            self.share_cache.take().unwrap_or_else(StyleShareCache::new)
        } else {
            StyleShareCache::new()
        };

        self.always_check_nodes.clear();
        self.pseudo_nodes.clear();
        self.animated_nodes.clear();
        self.has_inline_inherit = false;
        self.tree_has_inline_url = false;

        let mut counters = CounterState::default();
        let mut has_anim = false;
        let mut tree_has_counters_or_quotes = false;
        let mut tree_has_slots = false;

        if !had_previous && transitions.is_empty() {
            self.styles.clear();
            self.meta.clear();
            self.styles.reserve(init_cap);
            self.meta.reserve_slots(init_cap);
            self.dirty_layout_nodes.reserve(init_cap);
            self.dirty_paint_nodes.reserve(init_cap);
            let mut sink = ColdStyleSink {
                styles: &mut self.styles,
                meta: &mut self.meta,
                pseudo_nodes: &mut self.pseudo_nodes,
                animated_nodes: &mut self.animated_nodes,
                always_check_nodes: &mut self.always_check_nodes,
                dirty_layout_nodes: &mut self.dirty_layout_nodes,
                dirty_paint_nodes: &mut self.dirty_paint_nodes,
                canon_hashes: &mut self.canon_hashes,
                arc_hashes: FxHashMap::with_capacity_and_hasher(64, Default::default()),
                run_gen,
                has_shadows,
                cache_persisted,
                has_anim: false,
                has_inline_inherit: false,
                tree_has_inline_url: false,
                tree_has_counters_or_quotes: false,
                tree_has_slots: false,
            };
            for &node in &root_nodes {
                visit_with_share_cache(
                    &walk_ctx,
                    node,
                    None,
                    diting_css::DEFAULT_ROOT_FONT_SIZE,
                    &mut sink,
                    &mut counters,
                    0,
                    1.0,
                    &mut memo,
                    Some(style_memo::ROOT_PARENT),
                    &mut share_cache,
                );
            }
            has_anim = sink.has_anim;
            self.has_inline_inherit = sink.has_inline_inherit;
            self.tree_has_inline_url = sink.tree_has_inline_url;
            tree_has_counters_or_quotes = sink.tree_has_counters_or_quotes;
            tree_has_slots = sink.tree_has_slots;
        } else if had_previous && transitions.is_empty() && !has_shadows {
            let prev_styles_len = self.styles.len();
            let prev_had_cq = self.tree_has_counters_or_quotes;
            let matched_old = {
                let mut sink = WarmInPlaceSink {
                    view: tree.read_view(),
                    styles: &mut self.styles,
                    meta: &mut self.meta,
                    pseudo_nodes: &mut self.pseudo_nodes,
                    animated_nodes: &mut self.animated_nodes,
                    always_check_nodes: &mut self.always_check_nodes,
                    dirty_layout_nodes: &mut self.dirty_layout_nodes,
                    dirty_paint_nodes: &mut self.dirty_paint_nodes,
                    pure_live_check_nodes: &mut self.pure_live_check_nodes,
                    canon_hashes: &mut self.canon_hashes,
                    arc_hashes: FxHashMap::with_capacity_and_hasher(128, Default::default()),
                    style_eq_cache: FxHashMap::with_capacity_and_hasher(128, Default::default()),
                    run_gen,
                    cache_persisted,
                    prev_had_cq,
                    matched_old: 0,
                    structural_change: false,
                    has_anim: false,
                    has_inline_inherit: false,
                    tree_has_inline_url: false,
                    tree_has_counters_or_quotes: false,
                };
                diting_css::with_custom_props_eq_memo(|| {
                    for &node in &root_nodes {
                        visit_with_share_cache(
                            &walk_ctx,
                            node,
                            None,
                            diting_css::DEFAULT_ROOT_FONT_SIZE,
                            &mut sink,
                            &mut counters,
                            0,
                            1.0,
                            &mut memo,
                            Some(style_memo::ROOT_PARENT),
                            &mut share_cache,
                        );
                    }
                });
                has_anim = sink.has_anim;
                self.has_inline_inherit = sink.has_inline_inherit;
                self.tree_has_inline_url = sink.tree_has_inline_url;
                tree_has_counters_or_quotes = sink.tree_has_counters_or_quotes;
                if sink.structural_change {
                    self.structural_change = true;
                }
                sink.matched_old
            };
            if matched_old < prev_styles_len {
                let meta = &mut self.meta;
                let removed_nodes = &mut self.removed_nodes;
                let mut any_removed = false;
                self.styles.retain(|&old_nid, _| {
                    if meta.get(old_nid).is_some_and(|m| m.last_seen == run_gen) {
                        true
                    } else {
                        removed_nodes.push(old_nid);
                        meta.remove(old_nid);
                        any_removed = true;
                        false
                    }
                });
                if any_removed {
                    self.structural_change = true;
                }
            }
        } else {
            let mut sink = WarmMetaSink {
                styles: FxHashMap::with_capacity_and_hasher(init_cap, Default::default()),
                entries: Vec::with_capacity(init_cap),
                cache_persisted,
            };
            for &node in &root_nodes {
                visit_with_share_cache(
                    &walk_ctx,
                    node,
                    None,
                    diting_css::DEFAULT_ROOT_FONT_SIZE,
                    &mut sink,
                    &mut counters,
                    0,
                    1.0,
                    &mut memo,
                    Some(style_memo::ROOT_PARENT),
                    &mut share_cache,
                );
            }
            let mut transitioned_nids: FxHashSet<NodeId> = FxHashSet::default();
            if !transitions.is_empty() && css_time.is_some() {
                let mut tmp: std::collections::HashMap<NodeId, ComputedStyle> =
                    std::collections::HashMap::with_capacity(transitions.len());
                for tr in transitions {
                    let nid = NodeId(tr.nid as u32);
                    if !tmp.contains_key(&nid)
                        && let Some(cs) = sink.styles.get(&nid)
                    {
                        tmp.insert(nid, (**cs).clone());
                    }
                }
                diting_css::sample_css_transitions(transitions, css_time, &mut tmp);
                for (k, v) in tmp {
                    if sink.styles.get(&k).is_none_or(|old| old.as_ref() != &v) {
                        sink.styles.insert(k, Arc::new(v));
                        transitioned_nids.insert(k);
                    }
                }
            }
            let fresh = sink.styles;
            let entries = sink.entries;
            let view = tree.read_view();
            let prev_had_cq = self.tree_has_counters_or_quotes;
            let mut matched_old = 0usize;
            let mut arc_hashes: FxHashMap<usize, (u64, u64, bool)> =
                FxHashMap::with_capacity_and_hasher(128, Default::default());
            if !had_previous {
                let n = fresh.len();
                self.meta.reserve_slots(n);
                self.dirty_layout_nodes.reserve(n);
                self.dirty_paint_nodes.reserve(n);
                for WarmMetaEntry {
                    nid,
                    cs: entry_cs,
                    canon_sid: raw_sid,
                    iface_id,
                    iface_var,
                    cfs_bits,
                    attr_rev: live_attr_rev,
                    node_flags: nflags,
                } in entries
                {
                    let is_trans =
                        !transitioned_nids.is_empty() && transitioned_nids.contains(&nid);
                    let new_cs = if is_trans {
                        let Some(s) = fresh.get(&nid) else {
                            continue;
                        };
                        s
                    } else {
                        &entry_cs
                    };
                    let canon_sid = if is_trans { 0 } else { raw_sid };
                    if new_cs.animation.is_some() {
                        has_anim = true;
                        self.animated_nodes.insert(nid);
                    }
                    if has_shadows && (nflags & 4) != 0 {
                        tree_has_slots = true;
                    }
                    if (nflags & 8) != 0 {
                        self.tree_has_inline_url = true;
                    }
                    let (new_layout_hash, new_inherited_hash, uses_cq) = lookup_or_compute_hashes(
                        new_cs,
                        canon_sid,
                        &mut self.canon_hashes,
                        &mut arc_hashes,
                    );
                    if uses_cq {
                        tree_has_counters_or_quotes = true;
                    }
                    let has_pseudo = new_cs.pseudos.is_some();
                    if has_pseudo {
                        self.pseudo_nodes.insert(nid);
                    }
                    let is_uncacheable = (nflags & 1) != 0;
                    let has_inline_inherit = (nflags & 2) != 0;
                    if has_inline_inherit {
                        self.has_inline_inherit = true;
                    }
                    if is_uncacheable {
                        self.always_check_nodes.push(nid);
                    }
                    self.dirty_layout_nodes.push(nid);
                    self.dirty_paint_nodes.push(nid);
                    self.meta.insert(
                        nid,
                        StyleNodeMeta {
                            layout_hash: new_layout_hash,
                            inherited_hash: new_inherited_hash,
                            child_root_fs_bits: cfs_bits,
                            zoom_accum_bits: new_cs.zoom_accum.to_bits(),
                            attr_rev: live_attr_rev,
                            nid_raw: nid.raw(),
                            has_pseudo,
                            is_uncacheable,
                            has_inline_inherit,
                            last_seen: run_gen,
                            share_id: canon_sid,
                            inherit_face_id: iface_id,
                            inherit_face_var: iface_var,
                        },
                    );
                }
            } else {
                let mut style_eq_cache: FxHashMap<(usize, usize), bool> =
                    FxHashMap::with_capacity_and_hasher(128, Default::default());
                diting_css::with_custom_props_eq_memo(|| {
                    for WarmMetaEntry {
                        nid,
                        cs: entry_cs,
                        canon_sid: raw_sid,
                        iface_id,
                        iface_var,
                        cfs_bits,
                        attr_rev: live_attr_rev,
                        node_flags: nflags,
                    } in entries
                    {
                        let is_trans =
                            !transitioned_nids.is_empty() && transitioned_nids.contains(&nid);
                        let new_cs = if is_trans {
                            let Some(s) = fresh.get(&nid) else {
                                continue;
                            };
                            s
                        } else {
                            &entry_cs
                        };
                        let canon_sid = if is_trans { 0 } else { raw_sid };
                        if new_cs.animation.is_some() {
                            has_anim = true;
                            self.animated_nodes.insert(nid);
                        }
                        if has_shadows && (nflags & 4) != 0 {
                            tree_has_slots = true;
                        }
                        if (nflags & 8) != 0 {
                            self.tree_has_inline_url = true;
                        }
                        let is_uncacheable = (nflags & 1) != 0;
                        let has_inline_inherit = (nflags & 2) != 0;
                        let ptr_key = Arc::as_ptr(new_cs) as usize;
                        if let Some(old_cs) = self.styles.get(&nid)
                            && Arc::ptr_eq(old_cs, new_cs)
                            && let Some(old_meta) = self.meta.get_mut(nid)
                        {
                            if old_meta.last_seen != run_gen {
                                matched_old += 1;
                            }
                            if prev_had_cq
                                && !tree_has_counters_or_quotes
                                && style_uses_counters_or_quotes(new_cs)
                            {
                                tree_has_counters_or_quotes = true;
                            }
                            let same_identity =
                                old_meta.nid_raw == nid.raw() && old_meta.attr_rev == live_attr_rev;
                            if !same_identity {
                                old_meta.is_uncacheable = is_uncacheable;
                                old_meta.has_inline_inherit = has_inline_inherit;
                                old_meta.attr_rev = live_attr_rev;
                                old_meta.nid_raw = nid.raw();
                            } else if (view.dirty_bits(nid) & DIRTY_LAYOUT_MASK) != 0
                                && view.get(nid).is_some_and(is_checkable_input_node)
                            {
                                self.pure_live_check_nodes.push(nid);
                            }
                            if old_meta.is_uncacheable {
                                self.always_check_nodes.push(nid);
                            }
                            if old_meta.has_inline_inherit {
                                self.has_inline_inherit = true;
                            }
                            if old_meta.has_pseudo {
                                self.pseudo_nodes.insert(nid);
                            }
                            old_meta.child_root_fs_bits = cfs_bits;
                            old_meta.last_seen = run_gen;
                            old_meta.share_id = canon_sid;
                            old_meta.inherit_face_id = iface_id;
                            old_meta.inherit_face_var = iface_var;
                            continue;
                        }
                        let (new_layout_hash, new_inherited_hash, uses_cq) =
                            lookup_or_compute_hashes(
                                new_cs,
                                canon_sid,
                                &mut self.canon_hashes,
                                &mut arc_hashes,
                            );
                        if uses_cq {
                            tree_has_counters_or_quotes = true;
                        }
                        let has_pseudo = new_cs.pseudos.is_some();
                        if has_pseudo {
                            self.pseudo_nodes.insert(nid);
                        }
                        if has_inline_inherit {
                            self.has_inline_inherit = true;
                        }
                        if is_uncacheable {
                            self.always_check_nodes.push(nid);
                        }
                        if let (Some(old_cs), Some(old_meta)) =
                            (self.styles.get(&nid), self.meta.get_mut(nid))
                        {
                            if old_meta.last_seen != run_gen {
                                matched_old += 1;
                            }
                            if old_meta.layout_hash != new_layout_hash
                                || (old_meta.attr_rev != live_attr_rev
                                    && (view.dirty_bits(nid) & DIRTY_LAYOUT_MASK) != 0
                                    && view.get(nid).is_some_and(is_checkable_input_node))
                            {
                                self.dirty_layout_nodes.push(nid);
                                self.dirty_paint_nodes.push(nid);
                            } else if !Arc::ptr_eq(old_cs, new_cs) {
                                let same = if old_meta.inherited_hash != new_inherited_hash {
                                    false
                                } else {
                                    let pair = (Arc::as_ptr(old_cs) as usize, ptr_key);
                                    *style_eq_cache
                                        .entry(pair)
                                        .or_insert_with(|| old_cs.as_ref() == new_cs.as_ref())
                                };
                                if !same {
                                    if old_meta.attr_rev == live_attr_rev
                                        && view.get(nid).is_some_and(is_checkable_input_node)
                                    {
                                        self.pure_live_check_nodes.push(nid);
                                    }
                                    self.dirty_paint_nodes.push(nid);
                                } else if old_meta.attr_rev == live_attr_rev
                                    && (view.dirty_bits(nid) & DIRTY_LAYOUT_MASK) != 0
                                    && view.get(nid).is_some_and(is_checkable_input_node)
                                {
                                    self.pure_live_check_nodes.push(nid);
                                }
                            } else if old_meta.attr_rev == live_attr_rev
                                && (view.dirty_bits(nid) & DIRTY_LAYOUT_MASK) != 0
                                && view.get(nid).is_some_and(is_checkable_input_node)
                            {
                                self.pure_live_check_nodes.push(nid);
                            }
                            *old_meta = StyleNodeMeta {
                                layout_hash: new_layout_hash,
                                inherited_hash: new_inherited_hash,
                                child_root_fs_bits: cfs_bits,
                                zoom_accum_bits: new_cs.zoom_accum.to_bits(),
                                attr_rev: live_attr_rev,
                                nid_raw: nid.raw(),
                                has_pseudo,
                                is_uncacheable,
                                has_inline_inherit,
                                last_seen: run_gen,
                                share_id: canon_sid,
                                inherit_face_id: iface_id,
                                inherit_face_var: iface_var,
                            };
                            continue;
                        }
                        self.dirty_layout_nodes.push(nid);
                        self.dirty_paint_nodes.push(nid);
                        self.structural_change = true;
                        self.meta.insert(
                            nid,
                            StyleNodeMeta {
                                layout_hash: new_layout_hash,
                                inherited_hash: new_inherited_hash,
                                child_root_fs_bits: cfs_bits,
                                zoom_accum_bits: new_cs.zoom_accum.to_bits(),
                                attr_rev: live_attr_rev,
                                nid_raw: nid.raw(),
                                has_pseudo,
                                is_uncacheable,
                                has_inline_inherit,
                                last_seen: run_gen,
                                share_id: canon_sid,
                                inherit_face_id: iface_id,
                                inherit_face_var: iface_var,
                            },
                        );
                    }
                });
            }
            drop(view);
            if had_previous && matched_old < self.styles.len() {
                for &old_nid in self.styles.keys() {
                    if !fresh.contains_key(&old_nid) {
                        self.removed_nodes.push(old_nid);
                        self.meta.remove(old_nid);
                        self.structural_change = true;
                    }
                }
            }
            self.styles = fresh;
        }

        if cache_persisted {
            self.share_cache = Some(share_cache);
        }

        match self.within_root {
            Some(root) => style_memo::clear_last_layout_summary_within(tree, root),
            None => style_memo::clear_last_layout_summary(tree),
        }

        // Retain our own `CachedNodeBuckets` for subsequent O(dirty) incremental syncs.
        match storage {
            CascadeBucketStorage::Cached(b) | CascadeBucketStorage::CachedIframe(_, b) => {
                self.buckets = Some(b);
            }
            CascadeBucketStorage::Csr { .. } => {
                self.buckets = None;
            }
        }

        let root_anchor = self.within_root.unwrap_or_else(|| tree.document());
        tree.clear_dirty_subtree(root_anchor, DIRTY_STYLE_MASK);
        self.tree_has_counters_or_quotes = tree_has_counters_or_quotes;
        self.tree_has_slots = tree_has_slots;
        self.last_has_animation = has_anim;
        self.last_had_anim_custom = anim_custom.is_some();
        self.last_had_transitions = !transitions.is_empty();
        self.record_dom_stamps(tree, css_time, has_shadows);

        if !had_previous
            || !self.dirty_layout_nodes.is_empty()
            || !self.dirty_paint_nodes.is_empty()
            || !self.removed_nodes.is_empty()
        {
            self.style_revision = self.style_revision.wrapping_add(1);
        }
        if !had_previous
            || !self.dirty_layout_nodes.is_empty()
            || !self.removed_nodes.is_empty()
            || self.structural_change
        {
            self.layout_revision = self.layout_revision.wrapping_add(1);
        }
        &self.styles
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_css::{CssMediaType, parse_stylesheet_full};
    use diting_dom::tree_sink::parse_html;

    #[test]
    fn style_share_cache_shrink_for_lru_preserves_hits_and_respects_budget() {
        clear_thread_iframe_share_cache();
        let tree = parse_html(
            "<html><body><div class='a'>x</div><div class='a'>y</div><div class='b'>z</div></body></html>",
        );
        let vp = (800.0, 600.0);
        let (rules, kf, _) = parse_stylesheet_full(
            ".a { color: rgb(1,2,3); padding: 4px; } .b { display: flex; }",
            vp,
            CssMediaType::Screen,
            &Default::default(),
        );
        let html = tree.query_selector("html").unwrap().unwrap();
        let mut st = StyleTree::new(Some(html));
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(5001));
        let prev_len = st.share_cache.as_ref().map_or(0, |c| c.canonical_len());
        assert!(prev_len >= 2);
        // Drop `StyleTree` -> returns cache to `IFRAME_SHARE_CACHE_LRU` via `shrink_for_lru`.
        drop(st);

        // Fresh StyleTree with identical sheet hits the parked LRU entry cleanly.
        let mut st2 = StyleTree::new(Some(html));
        let styles2 = st2.recalc_incremental(&tree, &rules, &kf, None, &[], vp, Some(5001));
        assert_eq!(styles2.len(), 6);
        assert!(
            st2.share_cache
                .as_ref()
                .is_some_and(|c| c.canonical_len() >= prev_len)
        );
        drop(st2);
        clear_thread_iframe_share_cache();
    }

    #[test]
    fn without_classic_scrollbars_detect_short_circuits() {
        let tree = parse_html(
            "<html><body><div id='sc' style='width:50px;height:50px;overflow:auto'><div style='height:400px'>x</div></div></body></html>",
        );
        let vp = (800.0, 600.0);
        let (rules, kf, _) =
            parse_stylesheet_full("", vp, CssMediaType::Screen, &Default::default());
        let fonts = crate::diting_fonts::font_book();
        let styles = crate::compute_styles_timed(&tree, &rules, &kf, None, &[], vp, None);
        let html = tree.query_selector("html").unwrap().unwrap();
        let sc = tree.get_element_by_id("sc").unwrap();

        let (classic_bars, overlay_bars) = (
            crate::scrollbars::with_scrollbars_hidden(false, || {
                let solved = crate::layout_solve(&tree, &styles, &fonts, vp.0, vp.1, None, None);
                let out = crate::scrollbars::detect(&solved, &tree, &styles, html);
                let _ = out;
                solved.used_scrollbars.get(&sc).copied().unwrap_or_default()
            }),
            crate::scrollbars::without_classic_scrollbars(|| {
                let solved = crate::layout_solve(&tree, &styles, &fonts, vp.0, vp.1, None, None);
                let out = crate::scrollbars::detect(&solved, &tree, &styles, html);
                assert!(
                    !out.any(),
                    "without_classic_scrollbars must short-circuit detect()"
                );
                solved.used_scrollbars.get(&sc).copied().unwrap_or_default()
            }),
        );
        assert!(
            classic_bars.right > 0.0,
            "classic mode should reserve scrollbar gutter"
        );
        assert_eq!(
            overlay_bars.right, 0.0,
            "overlay mode must not reserve classic gutter"
        );
    }
}
