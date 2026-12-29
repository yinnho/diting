//! `@layer` cascade layers (CSS Cascade 5).
//!
//! The stylesheet parser records, for every rule, the id of the layer it was
//! written in (0 = unlayered); the cascade turns that id into a rank:
//! later layers beat earlier ones, unlayered author rules beat every layer,
//! and `!important` inverts the whole order (earlier layer wins, unlayered
//! loses). Layer order is the order of first appearance (`@layer a, b;`
//! statements establish it before any block); nested layers sort before their
//! parent's own rules, which are the parent's implicit last sub-layer.
//!
//! Thread-local like the `@property` registry: one document's sheets are
//! parsed in one pass on the session thread, and `reset` opens that pass.

use std::cell::RefCell;

#[derive(Debug)]
struct Node {
    parent: usize,
    /// `Some(name)` for a named layer segment; `None` for an anonymous `@layer {}`.
    name: Option<String>,
    children: Vec<usize>,
}

#[derive(Debug)]
struct Table {
    nodes: Vec<Node>,
    stack: Vec<usize>,
    ranks: Option<Vec<u32>>,
}

impl Default for Table {
    fn default() -> Self {
        Self::new()
    }
}

impl Table {
    fn new() -> Self {
        Table {
            nodes: vec![Node {
                parent: 0,
                name: None,
                children: Vec::new(),
            }],
            stack: Vec::new(),
            ranks: None,
        }
    }

    fn child(&mut self, parent: usize, name: &str) -> usize {
        if let Some(&c) = self.nodes[parent]
            .children
            .iter()
            .find(|&&c| self.nodes[c].name.as_deref() == Some(name))
        {
            return c;
        }
        let id = self.nodes.len();
        self.nodes.push(Node {
            parent,
            name: Some(name.to_string()),
            children: Vec::new(),
        });
        self.nodes[parent].children.push(id);
        self.ranks = None;
        id
    }

    fn child_anon(&mut self, parent: usize) -> usize {
        let id = self.nodes.len();
        self.nodes.push(Node {
            parent,
            name: None,
            children: Vec::new(),
        });
        self.nodes[parent].children.push(id);
        self.ranks = None;
        id
    }

    fn top(&self) -> usize {
        self.stack.last().copied().unwrap_or(0)
    }

    fn compute_ranks(&mut self) -> &[u32] {
        if self.ranks.is_none() {
            let mut ranks = vec![0u32; self.nodes.len()];
            let mut next = 0u32;
            // Iterative post-order from the root's children.
            let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
            while let Some((n, i)) = stack.pop() {
                if i < self.nodes[n].children.len() {
                    stack.push((n, i + 1));
                    stack.push((self.nodes[n].children[i], 0));
                } else if n != 0 {
                    ranks[n] = next;
                    next += 1;
                }
            }
            self.ranks = Some(ranks);
        }
        self.ranks.as_deref().unwrap_or(&[])
    }

    fn rank_of(&mut self, id: u32) -> u32 {
        if id == 0 {
            return u32::MAX;
        }
        self.compute_ranks()
            .get(id as usize)
            .copied()
            .unwrap_or(u32::MAX)
    }

    fn finalize_rank(&mut self, raw_id: u32) -> u32 {
        if raw_id == 0 {
            0
        } else {
            self.rank_of(raw_id).saturating_add(1)
        }
    }

    fn snapshot(&self) -> LayerSnapshot {
        if self.nodes.len() <= 1 {
            return LayerSnapshot::default();
        }
        let nodes = self.nodes[1..]
            .iter()
            .map(|n| SnapshotNode {
                parent: n.parent as u32,
                name: n.name.clone(),
            })
            .collect();
        LayerSnapshot { nodes }
    }
}

/// One layer node recorded in chronological creation order during a single
/// stylesheet parse.
///
/// Root node `0` is implicit, so `nodes[i]` corresponds to piece-local raw
/// layer id `i + 1`. Every node satisfies `parent <= i`, guaranteeing that
/// replaying `nodes` in order visits every parent before its children.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SnapshotNode {
    parent: u32,
    name: Option<String>,
}

/// Compact, self-contained snapshot of the `@layer` declaration tree created
/// while parsing a single stylesheet piece.
///
/// Captures nodes in exact chronological first-appearance order while keeping
/// anonymous `@layer {}` blocks distinct from named layers so merging across
/// pieces never collides anonymous layers. Replaying pieces' snapshots in
/// document order via [`LayerMerger`] or [`merge_layer_pieces`] produces the
/// exact same layer tree and cascade ranks as concatenated parsing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayerSnapshot {
    nodes: Vec<SnapshotNode>,
}

impl LayerSnapshot {
    /// True when no `@layer` statement or block was seen while parsing this piece.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Number of non-root layer nodes recorded in this snapshot.
    #[inline]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }
}

/// Per-piece `@layer` metadata returned by
/// [`crate::parse_stylesheet_piece_with_layers`].
///
/// Rules returned alongside this struct already carry valid standalone baked
/// `layer` ranks (usable without remapping when at most one piece in a
/// document uses `@layer`). When two or more pieces carry `@layer`
/// declarations, pass each piece's `&data.table` into [`LayerMerger`] or
/// [`merge_layer_pieces`] in document order and call [`Self::apply_remap`] on
/// the piece's rules and container rules.
///
/// For pieces with no `@layer` rules or declarations, `table` and both raw-id
/// vectors are empty (zero heap allocation).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayerPieceData {
    /// Ordered `@layer` tree created while parsing this piece.
    pub table: LayerSnapshot,
    /// Piece-local raw layer id (`0` = unlayered, `1..=table.len()`) for each
    /// top-level [`crate::ParsedRule`] emitted by this piece. Empty when every
    /// top-level rule in this piece is unlayered (`0`).
    pub rule_raw_layers: Vec<u32>,
    /// Piece-local raw layer ids for each [`crate::ContainerRule::rules`] slice
    /// emitted by this piece. Empty when no container rule contains layered
    /// rules; an empty inner `Vec` likewise indicates all rules in that
    /// container are unlayered (`0`).
    pub container_rule_raw_layers: Vec<Vec<u32>>,
}

#[inline]
fn remap_baked_rank(remap: &[u32], raw: u32) -> u32 {
    if raw == 0 {
        0
    } else {
        remap.get(raw as usize).copied().unwrap_or(0)
    }
}

impl LayerPieceData {
    /// True when this piece contains no `@layer` statements or blocks.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// Piece-local raw layer id for top-level rule `idx` (`0` = unlayered).
    #[inline]
    pub fn raw_rule_layer(&self, idx: usize) -> u32 {
        self.rule_raw_layers.get(idx).copied().unwrap_or(0)
    }

    /// Rewrite `rules` emitted by this piece with finalized global layer ranks
    /// from `remap` (produced by [`LayerMerger::finalize`] or
    /// [`merge_layer_pieces`]).
    pub fn apply_remap_rules(&self, rules: &mut [crate::ParsedRule], remap: &[u32]) {
        if self.rule_raw_layers.is_empty() {
            return;
        }
        debug_assert_eq!(rules.len(), self.rule_raw_layers.len());
        for (rule, &raw) in rules.iter_mut().zip(&self.rule_raw_layers) {
            rule.layer = remap_baked_rank(remap, raw);
        }
    }

    /// Rewrite `@container` rules emitted by this piece with finalized global
    /// layer ranks from `remap`.
    pub fn apply_remap_containers(&self, containers: &mut [crate::ContainerRule], remap: &[u32]) {
        if self.container_rule_raw_layers.is_empty() {
            return;
        }
        debug_assert_eq!(containers.len(), self.container_rule_raw_layers.len());
        for (container, raw_list) in containers.iter_mut().zip(&self.container_rule_raw_layers) {
            if raw_list.is_empty() {
                continue;
            }
            debug_assert_eq!(container.rules.len(), raw_list.len());
            for (rule, &raw) in container.rules.iter_mut().zip(raw_list) {
                rule.layer = remap_baked_rank(remap, raw);
            }
        }
    }

    /// Rewrite both top-level `rules` and `@container` `containers` emitted by
    /// this piece with finalized global layer ranks from `remap`.
    pub fn apply_remap(
        &self,
        rules: &mut [crate::ParsedRule],
        containers: &mut [crate::ContainerRule],
        remap: &[u32],
    ) {
        self.apply_remap_rules(rules, remap);
        self.apply_remap_containers(containers, remap);
    }

    pub(crate) fn capture_and_finalize(
        rules: &mut [crate::ParsedRule],
        containers: &mut [crate::ContainerRule],
    ) -> Self {
        TABLE.with(|cell| {
            let mut t = cell.borrow_mut();
            let table = t.snapshot();
            if table.is_empty() {
                return Self::default();
            }
            let has_layered_rule = rules.iter().any(|r| r.layer != 0);
            let rule_raw_layers = if has_layered_rule {
                let mut raw = Vec::with_capacity(rules.len());
                for r in rules.iter_mut() {
                    raw.push(r.layer);
                    r.layer = t.finalize_rank(r.layer);
                }
                raw
            } else {
                Vec::new()
            };
            let has_layered_container = containers
                .iter()
                .any(|c| c.rules.iter().any(|r| r.layer != 0));
            let container_rule_raw_layers = if has_layered_container {
                let mut all_raw = Vec::with_capacity(containers.len());
                for c in containers.iter_mut() {
                    if c.rules.iter().any(|r| r.layer != 0) {
                        let mut c_raw = Vec::with_capacity(c.rules.len());
                        for r in &mut c.rules {
                            c_raw.push(r.layer);
                            r.layer = t.finalize_rank(r.layer);
                        }
                        all_raw.push(c_raw);
                    } else {
                        all_raw.push(Vec::new());
                    }
                }
                all_raw
            } else {
                Vec::new()
            };
            Self {
                table,
                rule_raw_layers,
                container_rule_raw_layers,
            }
        })
    }
}

/// Incremental builder that merges multiple pieces' [`LayerSnapshot`]s in
/// document order into one combined CSS Cascade 5 layer tree without touching
/// thread-local state.
#[derive(Debug, Default)]
pub struct LayerMerger {
    table: Table,
    piece_maps: Vec<Vec<u32>>,
}

impl LayerMerger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Pre-allocate storage for `piece_count` snapshots.
    pub fn with_capacity(piece_count: usize) -> Self {
        Self {
            table: Table::new(),
            piece_maps: Vec::with_capacity(piece_count),
        }
    }

    /// Replay one piece's [`LayerSnapshot`] into the combined tree in document
    /// order. Returns this piece's index into the `Vec<Vec<u32>>` produced by
    /// [`Self::finalize`].
    pub fn push(&mut self, snapshot: &LayerSnapshot) -> usize {
        let piece_idx = self.piece_maps.len();
        if snapshot.nodes.is_empty() {
            self.piece_maps.push(vec![0]);
            return piece_idx;
        }
        let mut map = Vec::with_capacity(snapshot.nodes.len() + 1);
        map.push(0u32);
        for node in &snapshot.nodes {
            let global_parent = map.get(node.parent as usize).copied().unwrap_or(0) as usize;
            let global_id = match &node.name {
                Some(name) => self.table.child(global_parent, name),
                None => self.table.child_anon(global_parent),
            };
            map.push(global_id as u32);
        }
        self.piece_maps.push(map);
        piece_idx
    }

    /// Finalize the combined layer tree into per-piece remap tables.
    ///
    /// For piece `p` and piece-local raw layer id `raw`:
    /// - `remaps[p][0] == 0` (unlayered)
    /// - `remaps[p][raw as usize] == global_rank(global_id) + 1` (baked rank
    ///   suitable for [`crate::ParsedRule::layer`]).
    pub fn finalize(mut self) -> Vec<Vec<u32>> {
        self.table.compute_ranks();
        for map in &mut self.piece_maps {
            for slot in map.iter_mut() {
                *slot = self.table.finalize_rank(*slot);
            }
        }
        self.piece_maps
    }
}

/// Merge multiple pieces' [`LayerSnapshot`]s in document order and return, for
/// each piece, a remap table mapping piece-local raw layer id -> finalized
/// global baked rank (`remap[0] == 0`, `remap[id] == global_rank + 1`).
///
/// Matches the exact CSS Cascade 5 layer ordering produced by parsing all
/// pieces sequentially in a single pass via [`crate::parse_stylesheet_pieces`].
pub fn merge_layer_pieces(snapshots: &[&LayerSnapshot]) -> Vec<Vec<u32>> {
    let mut merger = LayerMerger::with_capacity(snapshots.len());
    for snap in snapshots {
        merger.push(snap);
    }
    merger.finalize()
}

thread_local! {
    static TABLE: RefCell<Table> = RefCell::new(Table::new());
}

/// A new stylesheet parse starts.
pub(crate) fn reset() {
    TABLE.with(|t| *t.borrow_mut() = Table::new());
}

/// Clear the calling thread's `@layer` tree and cached rank vector before OS
/// memory reclamation runs.
pub fn clear_thread_layer_table() {
    reset();
}

/// Run `f` with a fresh, isolated thread-local `@layer` table, restoring the
/// caller's table on return or unwind (used when parsing embedded SVG `<style>`
/// sheets during main-thread layout).
pub fn with_isolated_layers<R>(f: impl FnOnce() -> R) -> R {
    struct Guard(Option<Table>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(prev) = self.0.take() {
                TABLE.with(|t| *t.borrow_mut() = prev);
            }
        }
    }
    let prev = TABLE.with(|t| std::mem::take(&mut *t.borrow_mut()));
    let _guard = Guard(Some(prev));
    f()
}

/// `@layer a, b.c;` — declare names (relative to the enclosing layer) so
/// their order is fixed before any block of the same name appears.
pub(crate) fn declare_list(prelude: &str) {
    TABLE.with(|t| {
        let mut t = t.borrow_mut();
        for name in prelude.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            let mut cur = t.top();
            for seg in name.split('.') {
                cur = t.child(cur, seg.trim());
            }
        }
    });
}

/// Snapshot the calling thread's current `@layer` tree.
pub fn layer_snapshot() -> LayerSnapshot {
    TABLE.with(|t| t.borrow().snapshot())
}

/// Enter the layer a `@layer name { … }` block writes into (an empty name is
/// an anonymous layer).
pub(crate) fn enter(name: &str) {
    TABLE.with(|t| {
        let mut t = t.borrow_mut();
        let mut cur = t.top();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            cur = t.child_anon(cur);
        } else {
            for seg in trimmed.split('.') {
                cur = t.child(cur, seg.trim());
            }
        }
        t.stack.push(cur);
    });
}

pub(crate) fn leave() {
    TABLE.with(|t| {
        t.borrow_mut().stack.pop();
    });
}

/// The layer id a rule written right now belongs to (0 = unlayered).
pub(crate) fn current() -> u32 {
    TABLE.with(|t| t.borrow().top() as u32)
}

/// Bake a parse-time layer id into a self-contained cascade token: `0` stays
/// `0` (unlayered), and layered rules store `rank(id) + 1` so cached
/// `ParsedRule` slices never depend on thread-local `TABLE` after parse ends.
pub(crate) fn finalize_rank(raw_id: u32) -> u32 {
    if raw_id == 0 {
        0
    } else {
        rank(raw_id).saturating_add(1)
    }
}

/// Read a finalized `ParsedRule::layer` token (`0` = unlayered = `u32::MAX`).
pub(crate) fn baked_rank(baked: u32) -> u32 {
    if baked == 0 { u32::MAX } else { baked - 1 }
}

/// Cascade rank of a raw parse-time layer id: unlayered is the top (`u32::MAX`);
/// otherwise the node's position in a post-order walk (children before the
/// parent's own rules, siblings in declaration order).
pub(crate) fn rank(id: u32) -> u32 {
    if id == 0 {
        return u32::MAX;
    }
    TABLE.with(|t| t.borrow_mut().rank_of(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Color, ContainerRule, CssMediaType, DEFAULT_ROOT_FONT_SIZE, KeyframesMap, MediaOverrides,
        ParsedRule, cascade_element, parse_stylesheet_piece_with_layers, parse_stylesheet_pieces,
        rule_layer_ranks,
    };

    const VP: (f32, f32) = (1280.0, 720.0);

    fn merge_pieces_via_api(
        pieces: &[(&str, Option<&str>)],
    ) -> (
        Vec<ParsedRule>,
        KeyframesMap,
        Vec<ContainerRule>,
        Vec<LayerPieceData>,
    ) {
        let overrides = MediaOverrides::default();
        let mut parsed = Vec::with_capacity(pieces.len());
        for &(css, base_url) in pieces {
            parsed.push(parse_stylesheet_piece_with_layers(
                css,
                base_url,
                VP,
                CssMediaType::Screen,
                &overrides,
            ));
        }

        // Verify LayerMerger does not touch thread-local TABLE.
        reset();
        declare_list("tls_sentinel");
        let tls_before = layer_snapshot();

        let mut merger = LayerMerger::with_capacity(parsed.len());
        let mut handles = Vec::with_capacity(parsed.len());
        for (_, _, _, data) in &parsed {
            handles.push(merger.push(&data.table));
        }
        let remaps = merger.finalize();

        let snap_refs: Vec<&LayerSnapshot> = parsed.iter().map(|(_, _, _, d)| &d.table).collect();
        let one_shot_remaps = merge_layer_pieces(&snap_refs);
        assert_eq!(remaps, one_shot_remaps);
        assert_eq!(layer_snapshot(), tls_before);

        let mut all_rules = Vec::new();
        let mut all_kf = KeyframesMap::new();
        let mut all_containers = Vec::new();
        let mut all_data = Vec::with_capacity(parsed.len());

        for (handle, (rules, kf, containers, data)) in handles.into_iter().zip(parsed) {
            let r_start = all_rules.len();
            let c_start = all_containers.len();
            all_rules.extend(rules);
            all_containers.extend(containers);
            all_kf.extend(kf);
            data.apply_remap(
                &mut all_rules[r_start..],
                &mut all_containers[c_start..],
                &remaps[handle],
            );
            all_data.push(data);
        }

        (all_rules, all_kf, all_containers, all_data)
    }

    fn assert_pieces_match_concatenated(
        pieces: &[(&str, Option<&str>)],
    ) -> (Vec<ParsedRule>, Vec<ContainerRule>, Vec<LayerPieceData>) {
        let overrides = MediaOverrides::default();
        let (concat_rules, concat_kf, concat_containers) =
            parse_stylesheet_pieces(pieces, VP, CssMediaType::Screen, &overrides);
        let (merged_rules, merged_kf, merged_containers, piece_data) = merge_pieces_via_api(pieces);

        assert_eq!(
            merged_rules, concat_rules,
            "merged top-level rules (including baked layer ranks) must match concatenated parse"
        );
        assert_eq!(
            rule_layer_ranks(&merged_rules),
            rule_layer_ranks(&concat_rules)
        );
        assert_eq!(
            merged_containers, concat_containers,
            "merged @container rules (including baked layer ranks) must match concatenated parse"
        );
        assert_eq!(merged_kf, concat_kf);
        (merged_rules, merged_containers, piece_data)
    }

    #[test]
    fn clear_thread_layer_table_drops_nodes_and_cached_ranks() {
        reset();
        declare_list("reset, base, components, utilities");
        enter("components.card");
        let id = current();
        assert_ne!(rank(id), u32::MAX);
        TABLE.with(|t| {
            let t = t.borrow();
            assert!(t.nodes.len() > 1);
            assert!(t.ranks.is_some());
        });

        clear_thread_layer_table();

        TABLE.with(|t| {
            let t = t.borrow();
            assert_eq!(t.nodes.len(), 1);
            assert!(t.ranks.is_none());
            assert!(t.stack.is_empty());
        });
    }

    #[test]
    fn merge_declared_order_in_sheet1_rules_in_sheet2() {
        let pieces = [
            (
                "@layer base, theme;",
                Some("https://example.test/order.css"),
            ),
            (
                "@layer theme, base;\n@layer theme { .btn { color: red; } }\n@layer base { .btn { color: blue; } }",
                Some("https://example.test/styles.css"),
            ),
        ];
        let (rules, _, data) = assert_pieces_match_concatenated(&pieces);
        assert!(!data[0].is_empty());
        assert!(data[0].rule_raw_layers.is_empty());
        assert_eq!(rules.len(), 2);
        // Sheet 1 declared `base` before `theme`, so `theme` beats `base`
        // even though sheet 2 re-declared `@layer theme, base;` and wrote
        // `@layer theme` first.
        assert!(baked_rank(rules[0].layer) > baked_rank(rules[1].layer));
    }

    #[test]
    fn merge_nested_dot_and_block_layers_across_sheets() {
        let pieces = [
            ("@layer a.b, a.c;", None),
            (
                "@layer a { @layer d { .ad { color: #111; } } @layer b { .ab { color: #222; } } }",
                None,
            ),
            (
                "@layer a.c.deep { .acd { color: #333; } } @layer a.b.sub { .abs { color: #444; } }",
                None,
            ),
            (
                "@layer a { .a { color: #555; } } @layer a.c { .ac { color: #666; } } .unlayered { color: #777; }",
                None,
            ),
        ];
        let (rules, _, _) = assert_pieces_match_concatenated(&pieces);
        let rank_of = |sel: &str| {
            baked_rank(
                rules
                    .iter()
                    .find(|r| r.selector == sel)
                    .expect("rule present")
                    .layer,
            )
        };
        // Exact CSS Cascade 5 post-order:
        // a.b.sub < a.b < a.c.deep < a.c < a.d < a < unlayered
        assert!(rank_of(".abs") < rank_of(".ab"));
        assert!(rank_of(".ab") < rank_of(".acd"));
        assert!(rank_of(".acd") < rank_of(".ac"));
        assert!(rank_of(".ac") < rank_of(".ad"));
        assert!(rank_of(".ad") < rank_of(".a"));
        assert!(rank_of(".a") < rank_of(".unlayered"));
        assert_eq!(rank_of(".unlayered"), u32::MAX);
    }

    #[test]
    fn merge_anonymous_layers_across_sheets_never_collide() {
        let pieces = [
            (
                "@layer a { .a1 { color: #111; } }\n\
                 @layer { .anon1 { color: #222; } @layer inner { .anon1_inner { color: #223; } } }\n\
                 @layer framework { @layer { .fw_anon1 { color: #333; } } .fw1 { color: #334; } }",
                None,
            ),
            (
                "@layer { .anon2 { color: #444; } @layer inner { .anon2_inner { color: #445; } } }\n\
                 @layer a { .a2 { color: #555; } }\n\
                 @layer framework { @layer { .fw_anon2 { color: #666; } } @layer sub { .fw_sub { color: #667; } } }",
                None,
            ),
        ];
        let (rules, _, _) = assert_pieces_match_concatenated(&pieces);
        let rank_of = |sel: &str| {
            baked_rank(
                rules
                    .iter()
                    .find(|r| r.selector == sel)
                    .expect("rule present")
                    .layer,
            )
        };
        // Named layer `a` is shared across both sheets.
        assert_eq!(rank_of(".a1"), rank_of(".a2"));
        // Top-level anonymous layers from sheet 1 and sheet 2 stay distinct and ordered,
        // and their identically named `inner` sublayers do not merge either.
        assert!(rank_of(".a1") < rank_of(".anon1_inner"));
        assert!(rank_of(".anon1_inner") < rank_of(".anon1"));
        assert!(rank_of(".anon1") < rank_of(".fw_anon1"));
        assert!(rank_of(".fw_anon1") < rank_of(".fw_anon2"));
        assert!(rank_of(".fw_anon2") < rank_of(".fw_sub"));
        assert!(rank_of(".fw_sub") < rank_of(".fw1"));
        assert!(rank_of(".fw1") < rank_of(".anon2_inner"));
        assert!(rank_of(".anon2_inner") < rank_of(".anon2"));
    }

    #[test]
    fn merge_container_rules_inside_and_wrapping_layers_across_sheets() {
        let pieces = [
            (
                "@layer base, theme;\n\
                 @layer theme {\n\
                   @container card (min-width: 300px) {\n\
                     .c-theme { color: red; }\n\
                     @container (min-height: 200px) { .c-nested { color: purple; } }\n\
                   }\n\
                 }\n\
                 @container (min-width: 100px) { .c-unlayered { color: black; } }",
                Some("https://example.test/s1.css"),
            ),
            (
                "@container card (min-width: 300px) {\n\
                   @layer base { .c-base { color: blue; } }\n\
                   @layer { .c-anon { color: green; } }\n\
                 }",
                Some("https://example.test/s2.css"),
            ),
        ];
        let (_, containers, data) = assert_pieces_match_concatenated(&pieces);
        assert!(!data[0].container_rule_raw_layers.is_empty());
        assert!(!data[1].container_rule_raw_layers.is_empty());

        let container_rank = |sel: &str| {
            containers
                .iter()
                .flat_map(|c| c.rules.iter())
                .find(|r| r.selector == sel)
                .map(|r| baked_rank(r.layer))
                .expect("container rule present")
        };
        // base < theme < anon < unlayered
        assert!(container_rank(".c-base") < container_rank(".c-theme"));
        assert_eq!(container_rank(".c-theme"), container_rank(".c-nested"));
        assert!(container_rank(".c-theme") < container_rank(".c-anon"));
        assert_eq!(container_rank(".c-unlayered"), u32::MAX);
    }

    #[test]
    fn merge_unlayered_mixed_with_layered_and_zero_overhead_for_non_layered() {
        let pieces = [
            ("", None),
            (
                ".plain1 { color: #111; } @container (min-width: 200px) { .cp { width: 10px; } }",
                None,
            ),
            (
                "@layer reset, ui;\n.unlayered-after-decl { color: #222; }",
                None,
            ),
            (
                "@layer ui { .u { color: #333; } } .mid { color: #444; } @layer reset { .r { color: #555; } }",
                None,
            ),
            (".plain2 { color: #666; }", None),
        ];
        let (rules, _, data) = assert_pieces_match_concatenated(&pieces);
        // Empty and non-layered pieces allocate zero layer metadata.
        assert!(data[0].is_empty());
        assert!(data[0].rule_raw_layers.is_empty());
        assert!(data[0].container_rule_raw_layers.is_empty());
        assert!(data[1].is_empty());
        assert!(data[1].rule_raw_layers.is_empty());
        assert!(data[1].container_rule_raw_layers.is_empty());
        assert!(data[4].is_empty());
        // Declaration-only piece has a non-empty snapshot, empty raw-layer vecs.
        assert!(!data[2].is_empty());
        assert!(data[2].rule_raw_layers.is_empty());
        assert_eq!(data[2].raw_rule_layer(0), 0);
        // Unlayered rules stay 0 across all pieces.
        for sel in [".plain1", ".unlayered-after-decl", ".mid", ".plain2"] {
            let r = rules.iter().find(|r| r.selector == sel).unwrap();
            assert_eq!(r.layer, 0, "{sel} must remain unlayered");
        }
    }

    #[test]
    fn merge_nested_css_and_conditional_at_rules_with_layers() {
        let pieces = [
            (
                "@media (min-width: 9999px) { @layer dead { .dead { color: red; } } }\n\
                 @media screen { @layer base, override; }\n\
                 @supports (display: flex) { .card { color: #111; @layer override { &:hover { color: #222; } } } }",
                None,
            ),
            (
                "@scope (.root) { @layer base { .item { color: #333; } } }\n\
                 @layer base { .card:hover { color: #444; } }",
                None,
            ),
        ];
        assert_pieces_match_concatenated(&pieces);
    }

    #[test]
    fn single_layered_piece_standalone_ranks_match_merged_ranks() {
        let css = "@layer b, a;\n\
                   @layer a { .x { color: red; } @layer sub { .y { color: blue; } } }\n\
                   @layer b { .z { color: green; } }\n\
                   .u { color: black; }";
        let overrides = MediaOverrides::default();
        let (standalone_rules, _, standalone_containers, data) =
            parse_stylesheet_piece_with_layers(css, None, VP, CssMediaType::Screen, &overrides);
        let remaps = merge_layer_pieces(&[&data.table]);
        let mut remapped_rules = standalone_rules.clone();
        let mut remapped_containers = standalone_containers.clone();
        data.apply_remap(&mut remapped_rules, &mut remapped_containers, &remaps[0]);
        assert_eq!(standalone_rules, remapped_rules);
        assert_eq!(standalone_containers, remapped_containers);
    }

    #[test]
    fn merge_matches_cascade_important_and_revert_layer_across_sheets() {
        let pieces = [
            (
                "@layer base, theme;\n\
                 @layer theme {\n\
                   .box { color: #112233; background-color: #aa0000 !important; margin-top: revert-layer; }\n\
                 }",
                None,
            ),
            (
                "@layer base {\n\
                   .box { color: #445566; background-color: #00bb00 !important; margin-top: 12px; }\n\
                 }",
                None,
            ),
        ];
        let overrides = MediaOverrides::default();
        let (concat_rules, _, _) =
            parse_stylesheet_pieces(&pieces, VP, CssMediaType::Screen, &overrides);
        let (merged_rules, _, _, _) = merge_pieces_via_api(&pieces);
        assert_eq!(merged_rules, concat_rules);

        let tree = diting_dom::tree_sink::parse_html(r#"<div id="target" class="box"></div>"#);
        let node = tree.get_element_by_id("target").expect("div node");

        let run_cascade = |rules: &[ParsedRule]| {
            let matched: Vec<(&ParsedRule, u32)> = rules
                .iter()
                .filter_map(|rule| {
                    tree.compile_rule_selector(&rule.selector)
                        .map(|c| (rule, c.specificity()))
                })
                .collect();
            cascade_element(
                "div",
                &tree,
                node,
                &matched,
                None,
                None,
                DEFAULT_ROOT_FONT_SIZE,
                VP,
            )
        };

        let cs_concat = run_cascade(&concat_rules);
        let cs_merged = run_cascade(&merged_rules);
        assert_eq!(cs_merged, cs_concat);
        // Normal declaration: theme beats base -> #112233.
        assert_eq!(cs_merged.color, Some(Color(0x11, 0x22, 0x33, 0xff)));
        // !important inverts layer order: base beats theme -> #00bb00.
        assert_eq!(
            cs_merged.background_color,
            Some(Color(0x00, 0xbb, 0x00, 0xff))
        );
        // revert-layer in theme rolls back to base -> 12px.
        assert_eq!(cs_merged.margin.top, Some(crate::Length::Px(12.0)));
    }
}
