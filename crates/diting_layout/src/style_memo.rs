//! Per-element cascade memo (#66 follow-up). x.com's compose page re-ran
//! the whole cascade 79 times in 45s (81ms each, ~2300 elements) while each
//! DOM epoch touched a handful of nodes. The memo hands an element its
//! previous `cascade_element` output when every input that function reads
//! is unchanged:
//!
//! - per run (any change clears every entry): the rule table itself, each
//!   rule's layer rank (per-thread parse state), the `@property` registry,
//!   the viewport — except that a changed rule table (insertRule) remaps
//!   entries onto equal rules at their new indexes instead of clearing;
//! - per element: tag, the full attribute list (inline style, lang, dir,
//!   href, the td/th presentational hints all live there), the matched
//!   rule indices + specificity after @container gating, the root font
//!   size, and the parent's face *version*.
//!
//! A face is the style an element hands its children (cascade output after
//! the animation sample). Its version stays put while the face compares
//! equal to the previous run's and takes a fresh, never-reused number
//! otherwise — so a child hits only when its parent handed down exactly
//! the value it saw last time, whatever happened in between (removal,
//! reinsertion, slot reuse). `dir=auto` reads the subtree's text and
//! slot-assigned children inherit from a post-processed style; both always
//! recompute. Pseudo-elements, counters, animation sampling, zoom scaling
//! and transitions run every pass on top of the (memoized) cascade output.

use diting_css::{ComputedStyle, ParsedRule};
use diting_dom::tree::{Attribute, DomTree, NodeId};
use std::collections::HashMap;

/// Parent version of a root element (no parent face). Real versions start
/// at 1.
pub(crate) const ROOT_PARENT: u64 = 0;
/// Recorded for elements whose parent face is not memo-tracked: no live
/// version ever equals it.
const UNTRACKED_PARENT: u64 = u64::MAX;

#[derive(Default)]
struct StyleMemo {
    /// Slot 0: the plain document pass; slot 1: the @container gated pass
    /// (a different rule table every epoch would thrash a shared slot).
    faces: [Option<FaceMemo>; 2],
    next_version: u64,
    /// (hits, misses) of the last finished run — test probe.
    last_stats: (usize, usize),
    /// (hits, misses) of pseudo-element lookups on the last finished run.
    last_pseudo_stats: (usize, usize),
}

struct FaceMemo {
    /// 128-bit per-rule fingerprints `(h1, h2)` — tracks rule-table identity
    /// and `insertRule` index remapping at 16 bytes/rule without cloning every
    /// `ParsedRule`'s selector and declaration strings.
    rule_hashes: Vec<(u64, u64)>,
    layer_ranks: Vec<u32>,
    registry: diting_css::props::RegistrySnapshot,
    viewport: (u32, u32),
    /// Sparse element-only map keyed by `NodeId::index() as u32` — skips
    /// text/comment/document slots and avoids dense power-of-2 Vec doubling.
    entries: HashMap<u32, Entry>,
}

/// Deterministic 128-bit fingerprint of an element's attribute list using two
/// domain-separated `DefaultHasher` lanes over length-delimited
/// `(ns, prefix, local, value)` tuples in slice order.
fn attrs_fingerprint(attrs: &[Attribute]) -> (u64, u64) {
    use std::hash::{Hash, Hasher};

    let mut h1 = std::collections::hash_map::DefaultHasher::new();
    let mut h2 = std::collections::hash_map::DefaultHasher::new();
    0x6174_7472_5f6c_6131u64.hash(&mut h1);
    0x6174_7472_5f6c_6132u64.hash(&mut h2);
    (attrs.len() as u64).hash(&mut h1);
    (attrs.len() as u64).hash(&mut h2);
    for attr in attrs {
        let ns = attr.name.ns.as_str();
        let prefix = attr.name.prefix.as_deref().unwrap_or("");
        let local = attr.name.local.as_str();
        let value = attr.value.as_str();
        for s in [ns, prefix, local, value] {
            (s.len() as u64).hash(&mut h1);
            h1.write(s.as_bytes());
            (s.len() as u64).hash(&mut h2);
            h2.write(s.as_bytes());
        }
    }
    (h1.finish(), h2.finish())
}

fn pack_matched(matched: &[(usize, u32)]) -> Box<[(u32, u32)]> {
    matched
        .iter()
        .map(|&(ri, spec)| (u32::try_from(ri).unwrap_or(u32::MAX), spec))
        .collect()
}

fn matched_eq(stored: &[(u32, u32)], live: &[(usize, u32)]) -> bool {
    stored.len() == live.len()
        && stored
            .iter()
            .zip(live)
            .all(|(&(si, ss), &(li, ls))| si != u32::MAX && si as usize == li && ss == ls)
}

/// Deterministic 128-bit fingerprint of a `ParsedRule` (SipHash-1-3 + FNV-1a
/// over length-delimited `(layer, selector, declarations)`).
fn rule_fingerprint(r: &ParsedRule) -> (u64, u64) {
    use std::hash::{Hash, Hasher};
    let mut h1 = std::collections::hash_map::DefaultHasher::new();
    r.layer.hash(&mut h1);
    r.selector.len().hash(&mut h1);
    r.selector.as_bytes().hash(&mut h1);
    r.declarations.len().hash(&mut h1);
    r.declarations.as_bytes().hash(&mut h1);

    let mut h2: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(&mut h2, &r.layer.to_le_bytes());
    mix(&mut h2, &(r.selector.len() as u64).to_le_bytes());
    mix(&mut h2, r.selector.as_bytes());
    mix(&mut h2, &(r.declarations.len() as u64).to_le_bytes());
    mix(&mut h2, r.declarations.as_bytes());

    (h1.finish(), h2)
}

impl FaceMemo {
    /// Carry the entries across a changed rule table (insertRule): each old
    /// rule index moves to a new index holding an equal rule (selector,
    /// declarations, layer id) at an equal layer rank. cascade_element sees
    /// only that content, in matched-list order, so an entry whose remapped
    /// list equals the new matched list cascades identically. An old rule
    /// with no such twin poisons the lists that name it (`usize::MAX` never
    /// equals a live index): those entries miss, but keep their face for
    /// the version comparison.
    fn remap(mut self, rule_hashes: Vec<(u64, u64)>, layer_ranks: Vec<u32>) -> FaceMemo {
        let mut new_pos: HashMap<(u64, u64), usize> = HashMap::with_capacity(rule_hashes.len());
        for (j, &fp) in rule_hashes.iter().enumerate() {
            new_pos.entry(fp).or_insert(j);
        }
        let map: Vec<u32> = self
            .rule_hashes
            .iter()
            .zip(&self.layer_ranks)
            .map(|(fp, rank)| match new_pos.get(fp) {
                Some(&j) if layer_ranks[j] == *rank => u32::try_from(j).unwrap_or(u32::MAX),
                _ => u32::MAX,
            })
            .collect();
        for e in self.entries.values_mut() {
            for m in e.matched.iter_mut() {
                m.0 = map.get(m.0 as usize).copied().unwrap_or(u32::MAX);
            }
            if let Some(pseudos) = e.pseudos.as_deref_mut() {
                for p in pseudos.iter_mut().flatten() {
                    for m in p.matched.iter_mut() {
                        m.0 = map.get(m.0 as usize).copied().unwrap_or(u32::MAX);
                    }
                }
            }
        }
        self.rule_hashes = rule_hashes;
        self.layer_ranks = layer_ranks;
        self
    }
}

struct PseudoEntry {
    matched: Box<[(u32, u32)]>,
    host_version: u64,
    style: ComputedStyle,
}

struct Entry {
    tag: Box<str>,
    attrs_hash: (u64, u64),
    matched: Box<[(u32, u32)]>,
    parent_version: u64,
    root_fs: u32,
    cacheable: bool,
    raw: ComputedStyle,
    /// The face when the animation sample changed it; `None` = same as raw.
    face: Option<Box<ComputedStyle>>,
    version: u64,
    /// Cacheable generated-content faces (`::before` slot 0, `::after` slot
    /// 1). Only counter/content-free pseudos are stored; anything that can
    /// mutate or read the walk's counter/quote state recomputes every pass.
    pseudos: Option<Box<[Option<PseudoEntry>; 2]>>,
}

impl Entry {
    fn face(&self) -> &ComputedStyle {
        self.face.as_deref().unwrap_or(&self.raw)
    }
}

/// One cascade run's view of the memo; [`MemoRun::finish`] stores it back.
pub(crate) struct MemoRun {
    slot: usize,
    face: FaceMemo,
    next_version: u64,
    pub(crate) hits: usize,
    pub(crate) misses: usize,
    pub(crate) pseudo_hits: usize,
    pub(crate) pseudo_misses: usize,
}

/// Element-level inputs gathered by the visit before it cascades.
pub(crate) struct ElemKey<'a> {
    pub(crate) nid: NodeId,
    pub(crate) tag: &'a str,
    pub(crate) matched: &'a [(usize, u32)],
    /// `None` when the parent face is not memo-tracked (slot inheritance).
    pub(crate) parent_version: Option<u64>,
    pub(crate) root_fs: f32,
}

impl MemoRun {
    pub(crate) fn begin(
        tree: &DomTree,
        slot: usize,
        rules: &[ParsedRule],
        viewport: (f32, f32),
    ) -> MemoRun {
        let mut memo = tree
            .take_style_memo()
            .and_then(|b| b.downcast::<StyleMemo>().ok())
            .map(|b| *b)
            .unwrap_or_default();
        let layer_ranks = diting_css::rule_layer_ranks(rules);
        let registry = diting_css::props::registry_snapshot();
        let viewport = (viewport.0.to_bits(), viewport.1.to_bits());
        let face = match memo.faces[slot].take() {
            Some(f) if f.viewport == viewport && f.registry == registry => {
                let same_rules = f.layer_ranks == layer_ranks
                    && f.rule_hashes.len() == rules.len()
                    && f.rule_hashes
                        .iter()
                        .zip(rules)
                        .all(|(&fp, r)| fp == rule_fingerprint(r));
                if same_rules {
                    f
                } else {
                    let rule_hashes = rules.iter().map(rule_fingerprint).collect();
                    f.remap(rule_hashes, layer_ranks)
                }
            }
            _ => FaceMemo {
                rule_hashes: rules.iter().map(rule_fingerprint).collect(),
                layer_ranks,
                registry,
                viewport,
                entries: HashMap::new(),
            },
        };
        let run = MemoRun {
            slot,
            face,
            next_version: memo.next_version.max(1),
            hits: 0,
            misses: 0,
            pseudo_hits: 0,
            pseudo_misses: 0,
        };
        tree.set_style_memo(Box::new(memo));
        run
    }

    pub(crate) fn finish(mut self, tree: &DomTree) {
        self.face.entries.shrink_to_fit();
        let mut memo = tree
            .take_style_memo()
            .and_then(|b| b.downcast::<StyleMemo>().ok())
            .map(|b| *b)
            .unwrap_or_default();
        memo.faces[self.slot] = Some(self.face);
        memo.next_version = self.next_version;
        memo.last_stats = (self.hits, self.misses);
        memo.last_pseudo_stats = (self.pseudo_hits, self.pseudo_misses);
        tree.set_style_memo(Box::new(memo));
    }

    /// The previous cascade output when every input matches.
    pub(crate) fn lookup(&self, tree: &DomTree, k: &ElemKey) -> Option<ComputedStyle> {
        let pv = k.parent_version?;
        let e = self.face.entries.get(&(k.nid.index() as u32))?;
        let same = e.cacheable
            && e.parent_version == pv
            && e.root_fs == k.root_fs.to_bits()
            && &*e.tag == k.tag
            && matched_eq(&e.matched, k.matched)
            && tree
                .with_node(k.nid, |n| {
                    n.attrs()
                        .is_some_and(|a| attrs_fingerprint(a) == e.attrs_hash)
                })
                .unwrap_or(false);
        same.then(|| e.raw.clone())
    }

    /// Record this run's result and return the element's face version for
    /// its children. `raw` is `Some` on a miss (the fresh cascade output),
    /// `None` on a hit (the entry already holds it).
    pub(crate) fn record(
        &mut self,
        tree: &DomTree,
        k: &ElemKey,
        raw: Option<ComputedStyle>,
        face: &ComputedStyle,
    ) -> u64 {
        let idx = k.nid.index() as u32;
        let old_version = self.face.entries.get(&idx).map(|e| e.version);
        let stable;
        match raw {
            None => {
                self.hits += 1;
                let e = self
                    .face
                    .entries
                    .get_mut(&idx)
                    .expect("memo hit without an entry");
                stable = if face.animation.is_none() && e.face.is_none() {
                    // No sampler on either side: face == raw == last face.
                    true
                } else {
                    face == e.face()
                };
                e.face = if face.animation.is_some() && *face != e.raw {
                    Some(Box::new(face.clone()))
                } else {
                    None
                };
            }
            Some(raw) => {
                self.misses += 1;
                stable = self
                    .face
                    .entries
                    .get(&idx)
                    .is_some_and(|e| e.face() == face);
                let (attrs_hash, cacheable) = tree
                    .with_node(k.nid, |n| {
                        let dir_auto = n
                            .get_attribute("dir")
                            .is_some_and(|d| d.trim().eq_ignore_ascii_case("auto"));
                        // A popover's UA display flips with its open state, which
                        // is tree state outside the attribute list the memo keys on.
                        let popover = n.get_attribute("popover").is_some();
                        (
                            n.attrs().map(attrs_fingerprint).unwrap_or_default(),
                            !dir_auto && !popover,
                        )
                    })
                    .unwrap_or_default();
                let face_copy =
                    (face.animation.is_some() && *face != raw).then(|| Box::new(face.clone()));
                self.face.entries.insert(
                    idx,
                    Entry {
                        tag: Box::from(k.tag),
                        attrs_hash,
                        matched: pack_matched(k.matched),
                        parent_version: k.parent_version.unwrap_or(UNTRACKED_PARENT),
                        root_fs: k.root_fs.to_bits(),
                        cacheable,
                        raw,
                        face: face_copy,
                        version: 0,
                        pseudos: None,
                    },
                );
            }
        }
        let version = match (stable, old_version) {
            (true, Some(v)) => v,
            _ => {
                let v = self.next_version;
                self.next_version += 1;
                v
            }
        };
        if let Some(e) = self.face.entries.get_mut(&idx) {
            e.version = version;
        }
        version
    }

    /// Previous pseudo-element cascade when the host face version and the
    /// gated pseudo-rule list are unchanged. `kind` is 0 for ::before and 1
    /// for ::after.
    pub(crate) fn lookup_pseudo(
        &self,
        nid: NodeId,
        kind: usize,
        matched: &[(usize, u32)],
        host_version: u64,
    ) -> Option<ComputedStyle> {
        let p = self
            .face
            .entries
            .get(&(nid.index() as u32))?
            .pseudos
            .as_deref()?
            .get(kind)?
            .as_ref()?;
        (p.host_version == host_version && matched_eq(&p.matched, matched)).then(|| p.style.clone())
    }

    /// Store or invalidate one pseudo-element face. Uncacheable pseudos are
    /// explicitly cleared so a previously cacheable shape cannot go stale.
    pub(crate) fn record_pseudo(
        &mut self,
        nid: NodeId,
        kind: usize,
        matched: &[(usize, u32)],
        host_version: u64,
        style: &ComputedStyle,
        cacheable: bool,
    ) {
        let Some(entry) = self.face.entries.get_mut(&(nid.index() as u32)) else {
            return;
        };
        if cacheable {
            let pair = entry.pseudos.get_or_insert_with(Box::default);
            if let Some(slot) = pair.get_mut(kind) {
                *slot = Some(PseudoEntry {
                    matched: pack_matched(matched),
                    host_version,
                    style: style.clone(),
                });
            }
        } else {
            let drop_box = if let Some(pair) = entry.pseudos.as_deref_mut() {
                if let Some(slot) = pair.get_mut(kind) {
                    *slot = None;
                }
                pair[0].is_none() && pair[1].is_none()
            } else {
                false
            };
            if drop_box {
                entry.pseudos = None;
            }
        }
    }
}

/// Drop the tree's cascade memo (the next run recomputes every element).
pub fn clear_style_memo(tree: &DomTree) {
    drop(tree.take_style_memo());
}

/// (hits, misses) of the tree's last memoized cascade run.
#[cfg(test)]
pub(crate) fn last_stats(tree: &DomTree) -> (usize, usize) {
    let memo = tree.take_style_memo();
    let stats = memo
        .as_ref()
        .and_then(|b| b.downcast_ref::<StyleMemo>())
        .map_or((0, 0), |m| m.last_stats);
    if let Some(b) = memo {
        tree.set_style_memo(b);
    }
    stats
}

/// (hits, misses) of pseudo-element memo lookups on the last cascade run.
#[cfg(test)]
pub(crate) fn last_pseudo_stats(tree: &DomTree) -> (usize, usize) {
    let memo = tree.take_style_memo();
    let stats = memo
        .as_ref()
        .and_then(|b| b.downcast_ref::<StyleMemo>())
        .map_or((0, 0), |m| m.last_pseudo_stats);
    if let Some(b) = memo {
        tree.set_style_memo(b);
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compute_styles_timed;
    use diting_css::{parse_stylesheet_full, CssMediaType};
    use diting_dom::tree_sink::parse_html;
    use diting_html5ever::{ns, LocalName, Namespace, Prefix, QualName};

    fn mk_attr(ns: Namespace, prefix: Option<&str>, local: &str, value: &str) -> Attribute {
        Attribute {
            name: QualName {
                prefix: prefix.map(Prefix::from),
                ns,
                local: LocalName::from(local),
            },
            value: value.to_string(),
        }
    }

    #[test]
    fn entry_size_stays_compact() {
        let entry_sz = std::mem::size_of::<Entry>();
        let style_sz = std::mem::size_of::<ComputedStyle>();
        assert!(
            entry_sz <= 2560,
            "Entry must stay compact (one inline ComputedStyle + boxed optional fields), got {entry_sz} B"
        );
        assert!(
            entry_sz <= style_sz + 160,
            "Entry ({entry_sz} B) must not embed extra inline ComputedStyle fields over ComputedStyle ({style_sz} B)"
        );
    }

    #[test]
    fn sparse_storage_skips_text_and_comment_nodes() {
        let html = r#"<html><body><!-- c1 -->t1<!-- c2 --><div id="a">t2<!-- c3 --><span>t3</span></div><!-- c4 -->t4</body></html>"#;
        let tree = parse_html(html);
        let vp = (800.0, 600.0);
        let (rules, kf, _) = parse_stylesheet_full(
            "div { color: rgb(1, 2, 3); }",
            vp,
            CssMediaType::Screen,
            &Default::default(),
        );
        let _ = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));

        // Count element nodes vs non-element slots in the DOM.
        let mut elem_indices = std::collections::HashSet::new();
        let mut stack = vec![tree.document()];
        while let Some(nid) = stack.pop() {
            if tree.with_node(nid, |n| n.is_element()).unwrap_or(false) {
                elem_indices.insert(nid.index() as u32);
            }
            stack.extend(tree.children(nid));
        }
        assert!(
            tree.node_slot_count() > elem_indices.len() + 5,
            "fixture must contain non-element (text/comment/doc) slots"
        );

        let boxed = tree.take_style_memo().expect("style memo stored");
        let memo = boxed.downcast_ref::<StyleMemo>().expect("StyleMemo type");
        let face = memo.faces[0].as_ref().expect("slot 0 populated");
        assert_eq!(
            face.entries.len(),
            elem_indices.len(),
            "sparse map must store only element entries, zero text/comment slots"
        );
        for &k in face.entries.keys() {
            assert!(
                elem_indices.contains(&k),
                "non-element node index {k} must not appear in StyleMemo"
            );
        }
        tree.set_style_memo(boxed);
    }

    #[test]
    fn attrs_hash_detects_name_value_prefix_and_order_changes() {
        let base = vec![
            mk_attr(ns!(), None, "data-a", "1"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let same = vec![
            mk_attr(ns!(), None, "data-a", "1"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let val_diff = vec![
            mk_attr(ns!(), None, "data-a", "9"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let name_diff = vec![
            mk_attr(ns!(), None, "data-x", "1"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let ns_diff = vec![
            mk_attr(ns!(xml), None, "data-a", "1"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let pfx_diff = vec![
            mk_attr(ns!(), Some("xml"), "data-a", "1"),
            mk_attr(ns!(), None, "data-b", "2"),
        ];
        let reordered = vec![
            mk_attr(ns!(), None, "data-b", "2"),
            mk_attr(ns!(), None, "data-a", "1"),
        ];
        let sep_a = vec![mk_attr(ns!(), None, "ab", "c")];
        let sep_b = vec![mk_attr(ns!(), None, "a", "bc")];

        assert_eq!(attrs_fingerprint(&base), attrs_fingerprint(&same));
        assert_ne!(attrs_fingerprint(&base), attrs_fingerprint(&val_diff));
        assert_ne!(attrs_fingerprint(&base), attrs_fingerprint(&name_diff));
        assert_ne!(attrs_fingerprint(&base), attrs_fingerprint(&ns_diff));
        assert_ne!(attrs_fingerprint(&base), attrs_fingerprint(&pfx_diff));
        assert_ne!(attrs_fingerprint(&base), attrs_fingerprint(&reordered));
        assert_ne!(attrs_fingerprint(&sep_a), attrs_fingerprint(&sep_b));

        // End-to-end memo invalidation on attribute mutation with identical matched rules.
        let tree = parse_html(
            r#"<html><body><div id="t" style="color: rgb(10, 0, 0)">x</div></body></html>"#,
        );
        let t = tree.get_element_by_id("t").unwrap();
        let vp = (800.0, 600.0);
        let (rules, kf, _) = parse_stylesheet_full(
            "div { margin: 1px; }",
            vp,
            CssMediaType::Screen,
            &Default::default(),
        );
        let s1 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        assert_eq!(s1[&t].color, Some(diting_css::Color(10, 0, 0, 255)));

        // Unchanged attribute hits cleanly.
        let _ = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        let (hits, misses) = last_stats(&tree);
        assert!(
            hits > 0 && misses == 0,
            "expected full hit: {hits}/{misses}"
        );

        // Changing inline style attribute mutates attrs_hash with identical matched rule list.
        tree.set_attribute_noted(t, "style", "color: rgb(0, 20, 0)");
        let s2 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        assert_eq!(s2[&t].color, Some(diting_css::Color(0, 20, 0, 255)));
        let (_, misses_after) = last_stats(&tree);
        assert_eq!(
            misses_after, 1,
            "inline style attribute edit must invalidate only target"
        );
    }

    #[test]
    fn pseudo_entries_box_lazily_and_hit_cleanly() {
        let html =
            r#"<html><body><div id="plain">a</div><div id="deco" class="d">b</div></body></html>"#;
        let tree = parse_html(html);
        let plain = tree.get_element_by_id("plain").unwrap();
        let deco = tree.get_element_by_id("deco").unwrap();
        let vp = (800.0, 600.0);
        let css = r#"
            .d::before { content: "B"; color: rgb(1, 2, 3); }
            .d::after { content: "A"; color: rgb(4, 5, 6); }
        "#;
        let (rules, kf, _) =
            parse_stylesheet_full(css, vp, CssMediaType::Screen, &Default::default());

        let s1 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        assert_eq!(last_pseudo_stats(&tree), (0, 2));

        let s2 = compute_styles_timed(&tree, &rules, &kf, None, &[], vp, Some(1));
        assert_eq!(last_pseudo_stats(&tree), (2, 0));
        assert_eq!(s1[&deco], s2[&deco]);

        let boxed = tree.take_style_memo().expect("memo stored");
        let memo = boxed.downcast_ref::<StyleMemo>().expect("StyleMemo");
        let face = memo.faces[0].as_ref().expect("slot 0");
        assert!(
            face.entries[&(plain.index() as u32)].pseudos.is_none(),
            "element without pseudos must not allocate pseudo box"
        );
        let deco_pseudos = face.entries[&(deco.index() as u32)]
            .pseudos
            .as_deref()
            .expect("decorated element must cache pseudos");
        assert!(deco_pseudos[0].is_some() && deco_pseudos[1].is_some());
        tree.set_style_memo(boxed);

        // Clearing both pseudo slots as uncacheable frees the outer Box back to None.
        let mut run = MemoRun::begin(&tree, 0, &rules, vp);
        run.record_pseudo(deco, 0, &[], 0, &ComputedStyle::default(), false);
        run.record_pseudo(deco, 1, &[], 0, &ComputedStyle::default(), false);
        assert!(
            run.face.entries[&(deco.index() as u32)].pseudos.is_none(),
            "clearing all pseudo slots must drop the boxed pair"
        );
        run.finish(&tree);
    }
}
