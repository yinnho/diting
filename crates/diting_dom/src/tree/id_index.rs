//! Element id index.
//!
//! `update_id_index` records an id when an attribute changes.
//! `get_element_by_id` trusts that entry only when the node is still in
//! the light tree; otherwise it rescans document order and refreshes it.

use diting_html5ever::{LocalName, QualName, local_name, ns};
use rustc_hash::FxHashMap;

use super::{Attribute, DomTree, DomTreeInner, Node, NodeData, NodeId, WithinIdCache};

/// Lazy O(1) exact null-namespace attribute index for `[attr="val"]` and
/// `tag[attr="val"]` queries on large trees. Entries store nodes in document
/// preorder under `root`; removals never require invalidation because lookups
/// verify liveness, strict descendance under the query root, and current attr.
pub(crate) struct ExactAttrCache {
    pub(crate) root: NodeId,
    pub(crate) attr_local: LocalName,
    pub(crate) map: FxHashMap<String, Vec<NodeId>>,
}

/// Register `id_index` and `named_doc_item_nodes` for a newly allocated
/// element carrying non-empty attributes (`DomTree::new_node`).
#[cold]
#[inline(never)]
pub(super) fn register_new_node_attrs_cold(inner: &mut DomTreeInner, id: NodeId) {
    let mut found_id: Option<String> = None;
    let mut named_item = false;
    if let Some(Some(node)) = inner.nodes.get(id.index())
        && let NodeData::Element { name, attrs, .. } = &node.data
    {
        named_item = is_named_doc_item_candidate(name, attrs);
        if let Some(id_attr) = attrs
            .iter()
            .find(|a| a.name.local == local_name!("id") && a.name.ns.is_empty())
            && !id_attr.value.is_empty()
        {
            found_id = Some(id_attr.value.clone());
        }
    }
    if named_item {
        inner.named_doc_item_nodes.insert(id);
    }
    if let Some(val) = found_id {
        if let Some(&existing) = inner.id_index.get(&val) {
            if existing != id {
                inner.id_index.remove(&val);
                inner.fast_aux.bump_id_index_gen();
                inner.dup_ids.insert(val);
            }
        } else if !inner.dup_ids.contains(&val) {
            inner.id_index.insert(val, id);
            inner.fast_aux.bump_id_index_gen();
        }
    }
}

/// True iff an element can contribute to HTML Document named property access
/// (`<embed|form|iframe|img name="non-empty">` or `<object name|id="non-empty">`).
#[inline]
pub(super) fn is_named_doc_item_candidate(name: &QualName, attrs: &[Attribute]) -> bool {
    if name.ns != ns!(html) || attrs.is_empty() {
        return false;
    }
    let local = name.local.as_str();
    if matches!(local, "embed" | "form" | "iframe" | "img") {
        attrs
            .iter()
            .any(|a| a.name.local == local_name!("name") && !a.value.is_empty())
    } else if local == "object" {
        attrs.iter().any(|a| {
            (a.name.local == local_name!("name") || a.name.local == local_name!("id"))
                && !a.value.is_empty()
        })
    } else {
        false
    }
}

#[inline]
pub(super) fn exact_attr_hash_before(inner: &DomTreeInner, id: NodeId) -> Option<u64> {
    let cache = inner.exact_attr_cache.as_deref()?;
    let node = inner.nodes.get(id.index()).and_then(Option::as_ref)?;
    if !node.is_element() {
        return None;
    }
    node.get_attribute_ns("", cache.attr_local.as_str())
        .map(fnv1a_64)
}

#[inline]
pub(super) fn on_node_mut_done(inner: &mut DomTreeInner, id: NodeId, exact_before: Option<u64>) {
    let Some(node) = inner.nodes.get(id.index()).and_then(Option::as_ref) else {
        return;
    };
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return;
    };
    if let Some(cache) = inner.exact_attr_cache.as_deref() {
        let exact_after = node
            .get_attribute_ns("", cache.attr_local.as_str())
            .map(fnv1a_64);
        if exact_before != exact_after {
            inner.exact_attr_cache = None;
        }
    }
    let is_cand = is_named_doc_item_candidate(name, attrs);
    if is_cand {
        inner.named_doc_item_nodes.insert(id);
    } else if !inner.named_doc_item_nodes.is_empty() {
        inner.named_doc_item_nodes.remove(&id);
    }
}

#[inline]
pub(super) fn maybe_invalidate_exact_attr_on_attr_write(inner: &mut DomTreeInner, name: &str) {
    let Some(cache) = inner.exact_attr_cache.as_deref() else {
        return;
    };
    let local = name.rsplit_once(':').map_or(name, |(_, l)| l);
    if cache.attr_local.as_str() == local || cache.attr_local.as_str().eq_ignore_ascii_case(local) {
        inner.exact_attr_cache = None;
    }
}

#[inline]
fn node_has_null_local(node: &Node, attr_local: &LocalName) -> bool {
    match &node.data {
        NodeData::Element { attrs, .. } => {
            !attrs.is_empty()
                && attrs
                    .iter()
                    .any(|a| a.name.local == *attr_local && a.name.ns.is_empty())
        }
        _ => false,
    }
}

/// Bounded conservative check: returns `false` only if `root`'s entire light
/// subtree has <= 64 nodes and zero null-namespace `attr_local` attributes.
fn subtree_may_have_null_local(inner: &DomTreeInner, root: NodeId, attr_local: &LocalName) -> bool {
    let Some(root_node) = inner.nodes.get(root.index()).and_then(Option::as_ref) else {
        return false;
    };
    if node_has_null_local(root_node, attr_local) {
        return true;
    }
    let Some(mut cur) = root_node.first_child else {
        return false;
    };
    const MAX_CHECK: usize = 64;
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > MAX_CHECK {
            return true;
        }
        let Some(node) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
            return true;
        };
        if node_has_null_local(node, attr_local) {
            return true;
        }
        if let Some(fc) = node.first_child
            && fc != cur
        {
            cur = fc;
            continue;
        }
        if let Some(ns) = node.next_sibling
            && ns != cur
        {
            cur = ns;
            continue;
        }
        let mut p_opt = node.parent;
        loop {
            let Some(p) = p_opt else {
                return false;
            };
            if p == root {
                return false;
            }
            let Some(pn) = inner.nodes.get(p.index()).and_then(Option::as_ref) else {
                return true;
            };
            if let Some(ns) = pn.next_sibling
                && ns != p
            {
                cur = ns;
                break;
            }
            p_opt = pn.parent.filter(|&gp| gp != p);
        }
    }
}

#[inline]
pub(super) fn maybe_invalidate_exact_attr_on_insert(inner: &mut DomTreeInner, root: NodeId) {
    let Some(cache) = inner.exact_attr_cache.as_deref() else {
        return;
    };
    if subtree_may_have_null_local(inner, root, &cache.attr_local) {
        inner.exact_attr_cache = None;
    }
}

#[inline]
pub(super) fn maybe_invalidate_exact_attr_on_insert_slice(
    inner: &mut DomTreeInner,
    roots: &[NodeId],
) {
    if roots.is_empty() || inner.exact_attr_cache.is_none() {
        return;
    }
    let attr_local = inner
        .exact_attr_cache
        .as_deref()
        .unwrap()
        .attr_local
        .clone();
    for &r in roots {
        if subtree_may_have_null_local(inner, r, &attr_local) {
            inner.exact_attr_cache = None;
            return;
        }
    }
}

#[inline]
pub(super) fn maybe_invalidate_exact_attr_on_flat_nodes(
    inner: &mut DomTreeInner,
    nodes: &[NodeId],
) {
    if nodes.is_empty() || inner.exact_attr_cache.is_none() {
        return;
    }
    let attr_local = inner
        .exact_attr_cache
        .as_deref()
        .unwrap()
        .attr_local
        .clone();
    if nodes.len() > 64 {
        inner.exact_attr_cache = None;
        return;
    }
    for &id in nodes {
        if inner
            .nodes
            .get(id.index())
            .and_then(Option::as_ref)
            .is_some_and(|n| node_has_null_local(n, &attr_local))
        {
            inner.exact_attr_cache = None;
            return;
        }
    }
}

/// Remove `root` and any descendants whose `id` attribute currently maps to
/// them in `inner.id_index` without allocating `descendants()` or cloning `id`
/// strings.
pub(super) fn remove_subtree_ids_from_index(inner: &mut DomTreeInner, root: NodeId) {
    if inner.id_index.is_empty() {
        return;
    }
    let d = &mut *inner;
    let nodes = d.nodes.as_slice();
    let id_index = &mut d.id_index;
    let fast_aux = &mut d.fast_aux;
    let cap = nodes.len().saturating_add(16);
    let mut stack = [NodeId::new(0); 32];
    let mut sp = 0usize;
    let mut overflow: Vec<NodeId> = Vec::new();
    let mut cur = root;
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > cap {
            break;
        }
        if let Some(Some(node)) = nodes.get(cur.index()) {
            if let Some(id_val) = node.get_attribute_ns("", "id")
                && id_index.get(id_val) == Some(&cur)
            {
                id_index.remove(id_val);
                fast_aux.bump_id_index_gen();
                if id_index.is_empty() {
                    return;
                }
            }
            let fc = node.first_child.filter(|&c| c != cur);
            let ns = if cur == root {
                None
            } else {
                node.next_sibling.filter(|&s| s != cur)
            };
            if let Some(ch) = fc {
                if let Some(sib) = ns {
                    if sp < stack.len() {
                        stack[sp] = sib;
                        sp += 1;
                    } else {
                        overflow.push(sib);
                    }
                }
                cur = ch;
                continue;
            }
            if let Some(sib) = ns {
                cur = sib;
                continue;
            }
        }
        if let Some(next) = overflow.pop() {
            cur = next;
        } else if sp > 0 {
            sp -= 1;
            cur = stack[sp];
        } else {
            break;
        }
    }
}

#[inline]
fn is_strict_descendant_of(inner: &DomTreeInner, node: NodeId, ancestor: NodeId) -> bool {
    if node == ancestor {
        return false;
    }
    let mut cur = inner
        .nodes
        .get(node.index())
        .and_then(Option::as_ref)
        .and_then(|n| n.parent);
    let cap = inner.nodes.len();
    let mut hops = 0usize;
    while let Some(p) = cur {
        if p == ancestor {
            return true;
        }
        hops += 1;
        if hops > cap {
            return false;
        }
        cur = inner
            .nodes
            .get(p.index())
            .and_then(Option::as_ref)
            .and_then(|n| n.parent);
    }
    false
}

#[inline]
fn matches_exact_candidate(
    inner: &DomTreeInner,
    nid: NodeId,
    root: NodeId,
    attr_local: &LocalName,
    val: &str,
    tag_opt: Option<&str>,
) -> bool {
    if !super::dirty_bits::is_live_slot(inner, nid) {
        return false;
    }
    let Some(node) = inner.nodes.get(nid.index()).and_then(Option::as_ref) else {
        return false;
    };
    let NodeData::Element { name, attrs, .. } = &node.data else {
        return false;
    };
    if let Some(tag) = tag_opt
        && name.local.as_str() != tag
    {
        return false;
    }
    let vb = val.as_bytes();
    if !attrs
        .iter()
        .any(|a| a.name.local == *attr_local && a.name.ns.is_empty() && a.value.as_bytes() == vb)
    {
        return false;
    }
    is_strict_descendant_of(inner, nid, root)
}

fn build_exact_attr_map(
    inner: &DomTreeInner,
    root: NodeId,
    attr_local: &LocalName,
) -> (FxHashMap<String, Vec<NodeId>>, usize) {
    let mut map: FxHashMap<String, Vec<NodeId>> = FxHashMap::default();
    let Some(mut cur) = inner
        .nodes
        .get(root.index())
        .and_then(Option::as_ref)
        .and_then(|n| n.first_child)
    else {
        return (map, 0);
    };
    let cap = inner.nodes.len().saturating_add(16);
    let mut visited = 0usize;
    loop {
        visited += 1;
        if visited > cap {
            break;
        }
        let Some(node) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
            break;
        };
        if let NodeData::Element { attrs, .. } = &node.data
            && !attrs.is_empty()
        {
            for a in attrs {
                if a.name.local == *attr_local && a.name.ns.is_empty() {
                    map.entry(a.value.clone()).or_default().push(cur);
                    break;
                }
            }
        }
        if let Some(fc) = node.first_child
            && fc != cur
        {
            cur = fc;
            continue;
        }
        if let Some(ns) = node.next_sibling
            && ns != cur
        {
            cur = ns;
            continue;
        }
        let mut p_opt = node.parent;
        loop {
            let Some(p) = p_opt else {
                return (map, visited);
            };
            if p == root {
                return (map, visited);
            }
            let Some(pn) = inner.nodes.get(p.index()).and_then(Option::as_ref) else {
                return (map, visited);
            };
            if let Some(ns) = pn.next_sibling
                && ns != p
            {
                cur = ns;
                break;
            }
            p_opt = pn.parent.filter(|&gp| gp != p);
        }
    }
    (map, visited)
}

/// Bit-63 sentinel stored in `WithinIdCache::main_struct_gen` when `root` is
/// outside the connected main document light tree (detached iframes,
/// DocumentFragments, and all ShadowRoots). In that regime `within_id_struct_gen`
/// is 100% authoritative, so main-document `structure_epoch_gen` bumps never
/// invalidate the cache.
const DETACHED_MAIN_GEN_SENTINEL: u64 = 1u64 << 63;
/// Bit-62 flag set when the cached subtree contains zero duplicate non-empty
/// `id` attributes, enabling exact in-place updates on single-node ID writes
/// and `innerHTML` replacements without rescanning the full subtree.
const NO_DUPS_FLAG: u64 = 1u64 << 62;
const MAIN_GEN_MASK: u64 = !(DETACHED_MAIN_GEN_SENTINEL | NO_DUPS_FLAG);

#[inline]
fn is_detached_cache(cache: &WithinIdCache) -> bool {
    (cache.main_struct_gen & DETACHED_MAIN_GEN_SENTINEL) != 0
}

#[inline]
fn cache_has_no_dups(cache: &WithinIdCache) -> bool {
    (cache.main_struct_gen & NO_DUPS_FLAG) != 0
}

#[inline]
fn within_cache_valid(cache: &WithinIdCache, inner: &DomTreeInner) -> bool {
    cache.struct_gen == inner.within_id_struct_gen
        && (is_detached_cache(cache)
            || (cache.main_struct_gen & MAIN_GEN_MASK)
                == (inner.structure_epoch_gen & MAIN_GEN_MASK))
}

#[inline]
pub(super) fn node_has_non_empty_id(node: &Node) -> bool {
    match &node.data {
        NodeData::Element { attrs, .. } => attrs.iter().any(|a| {
            a.name.local == diting_html5ever::local_name!("id")
                && a.name.ns.is_empty()
                && !a.value.is_empty()
        }),
        _ => false,
    }
}

/// Conservative bounded light-tree check: returns `false` iff `root`'s entire
/// light subtree has at most 16 nodes and zero non-empty null-namespace `id`
/// attributes (O(1) for leaves like Text, Comment, or childless Elements).
#[inline]
pub(super) fn subtree_may_have_id(inner: &DomTreeInner, root: NodeId) -> bool {
    let Some(root_node) = inner.nodes.get(root.index()).and_then(Option::as_ref) else {
        return false;
    };
    if node_has_non_empty_id(root_node) {
        return true;
    }
    let Some(fc) = root_node.first_child else {
        return false;
    };
    subtree_may_have_id_slow(inner, root, fc)
}

fn subtree_may_have_id_slow(inner: &DomTreeInner, root: NodeId, first_child: NodeId) -> bool {
    const MAX_CHECK: usize = 16;
    let mut cur = first_child;
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > MAX_CHECK {
            return true;
        }
        let Some(node) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
            return true;
        };
        if node_has_non_empty_id(node) {
            return true;
        }
        if let Some(fc) = node.first_child
            && fc != cur
        {
            cur = fc;
            continue;
        }
        if let Some(ns) = node.next_sibling
            && ns != cur
        {
            cur = ns;
            continue;
        }
        let mut p_opt = node.parent;
        loop {
            let Some(p) = p_opt else {
                return false;
            };
            if p == root {
                return false;
            }
            let Some(pn) = inner.nodes.get(p.index()).and_then(Option::as_ref) else {
                return true;
            };
            if let Some(ns) = pn.next_sibling
                && ns != p
            {
                cur = ns;
                break;
            }
            p_opt = pn.parent.filter(|&gp| gp != p);
        }
    }
}

#[inline]
pub(super) fn note_within_id_subtree_mutation(inner: &mut DomTreeInner, node_id: NodeId) {
    if !subtree_may_have_id(inner, node_id) {
        return;
    }
    let prev_gen = inner.within_id_struct_gen;
    inner.within_id_struct_gen = prev_gen.wrapping_add(1);
    let has_parent = inner
        .nodes
        .get(node_id.index())
        .and_then(Option::as_ref)
        .is_some_and(|n| n.parent.is_some());
    if has_parent && let Some(mut cache) = inner.within_id_cache.take() {
        if cache.struct_gen == prev_gen
            && is_detached_cache(&cache)
            && node_id != cache.root
            && !is_strict_descendant_of(inner, node_id, cache.root)
            && !is_strict_descendant_of(inner, cache.root, node_id)
        {
            cache.struct_gen = inner.within_id_struct_gen;
        }
        inner.within_id_cache = Some(cache);
    }
}

/// True iff `node` reaches `inner.document` via light-tree `parent` pointers
/// alone (never crossing `ShadowRoot -> host`). O(1) false for detached roots,
/// DocumentFragments, and ShadowRoots.
#[inline]
pub(super) fn is_in_main_light_tree(inner: &DomTreeInner, node: NodeId) -> bool {
    let doc = inner.document;
    let mut cur = node;
    for _ in 0..=inner.nodes.len() {
        if cur == doc {
            return true;
        }
        let Some(p) = inner
            .nodes
            .get(cur.index())
            .and_then(Option::as_ref)
            .and_then(|n| n.parent)
        else {
            return false;
        };
        cur = p;
    }
    false
}

/// If a previously detached `within_id_cache.root` was just attached into the
/// connected main light tree, drop the detached-sentinel cache so subsequent
/// main-light-tree mutations cannot serve stale hits.
#[inline]
pub(super) fn invalidate_detached_cache_if_connected_light(inner: &mut DomTreeInner) {
    let detached_root = inner
        .within_id_cache
        .as_deref()
        .filter(|c| is_detached_cache(c))
        .map(|c| c.root);
    if let Some(root) = detached_root
        && is_in_main_light_tree(inner, root)
    {
        inner.within_id_cache = None;
    }
}

pub(super) enum WithinIdReplaceState {
    Invalidate,
    NoOp,
    InPlace {
        cache: Box<WithinIdCache>,
        removed_any: bool,
    },
}

/// Inspect `within_id_cache` BEFORE unlinking `target`'s existing children so
/// detached unique-ID caches (such as iframe documents during `innerHTML`) can
/// prune removed IDs and insert newly materialized IDs in place without
/// rescanning the entire subtree.
pub(super) fn prepare_within_id_cache_for_replace(
    inner: &mut DomTreeInner,
    target: NodeId,
    old_has_id: bool,
    new_has_id: bool,
) -> WithinIdReplaceState {
    if !old_has_id && !new_has_id {
        return WithinIdReplaceState::NoOp;
    }
    let Some(mut cache) = inner.within_id_cache.take() else {
        return WithinIdReplaceState::Invalidate;
    };
    if cache.struct_gen != inner.within_id_struct_gen
        || !is_detached_cache(&cache)
        || !cache_has_no_dups(&cache)
        || cache.map.len() > 256
    {
        inner.within_id_cache = Some(cache);
        return WithinIdReplaceState::Invalidate;
    }
    if target != cache.root && !is_strict_descendant_of(inner, target, cache.root) {
        // Disjoint detached subtree: replacing `target`'s children cannot alter
        // `cache.root`. Keep `cache` synced even as `within_id_struct_gen` bumps.
        inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
        cache.struct_gen = inner.within_id_struct_gen;
        inner.within_id_cache = Some(cache);
        return WithinIdReplaceState::NoOp;
    }
    let mut removed_any = false;
    if old_has_id && !cache.map.is_empty() {
        cache.map.retain(|_, &mut v| {
            if is_strict_descendant_of(inner, v, target) {
                removed_any = true;
                false
            } else {
                true
            }
        });
    }
    if !removed_any && !new_has_id {
        inner.within_id_cache = Some(cache);
        return WithinIdReplaceState::NoOp;
    }
    WithinIdReplaceState::InPlace { cache, removed_any }
}

/// Complete an in-place `within_id_cache` update after `new_ids` (in exact
/// preorder) have been materialized under `target`. On any duplicate-ID
/// collision, leaves `cache.struct_gen` stale so the next lookup rebuilds in
/// exact document order.
pub(super) fn finish_within_id_cache_for_replace(
    inner: &mut DomTreeInner,
    state: WithinIdReplaceState,
    new_ids: &[NodeId],
    new_has_id: bool,
) {
    match state {
        WithinIdReplaceState::NoOp => {}
        WithinIdReplaceState::Invalidate => {
            inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
        }
        WithinIdReplaceState::InPlace {
            mut cache,
            removed_any,
        } => {
            if removed_any || new_has_id {
                inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
            }
            let mut collided = false;
            if new_has_id {
                for &nid in new_ids {
                    let Some(Some(node)) = inner.nodes.get(nid.index()) else {
                        continue;
                    };
                    let NodeData::Element { attrs, .. } = &node.data else {
                        continue;
                    };
                    if attrs.is_empty() {
                        continue;
                    }
                    for a in attrs {
                        if a.name.local == diting_html5ever::local_name!("id")
                            && a.name.ns.is_empty()
                        {
                            if !a.value.is_empty() {
                                if cache.map.contains_key(a.value.as_str()) {
                                    collided = true;
                                } else {
                                    cache.map.insert(a.value.clone(), nid);
                                }
                            }
                            break;
                        }
                    }
                    if collided {
                        break;
                    }
                }
            }
            if !collided {
                cache.struct_gen = inner.within_id_struct_gen;
            }
            inner.within_id_cache = Some(cache);
        }
    }
}

/// Fast preorder search for the first element carrying null-ns `id` under
/// `root` (inclusive) without allocating or mutating `within_id_cache`.
/// Returns `Some(result)` if the search completed within `limit` nodes, or
/// `None` if `root` exceeded `limit` nodes without matching.
fn find_first_id_in_subtree_bounded(
    inner: &DomTreeInner,
    root: NodeId,
    id: &str,
    limit: usize,
) -> Option<Option<NodeId>> {
    let nodes = inner.nodes.as_slice();
    let cap = nodes.len().min(limit);
    let mut stack = [NodeId::new(0); 64];
    let mut sp = 0usize;
    let mut spill: Vec<NodeId> = Vec::new();
    let mut cur = root;
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > cap {
            return (steps > nodes.len()).then_some(None);
        }
        let Some(node) = nodes.get(cur.index()).and_then(Option::as_ref) else {
            return Some(None);
        };
        if let NodeData::Element { attrs, .. } = &node.data
            && !attrs.is_empty()
        {
            for a in attrs {
                if a.name.local == diting_html5ever::local_name!("id") && a.name.ns.is_empty() {
                    if a.value == id {
                        return Some(Some(cur));
                    }
                    break;
                }
            }
        }
        let fc = node.first_child.filter(|&c| c != cur);
        let ns = if cur == root {
            None
        } else {
            node.next_sibling.filter(|&s| s != cur)
        };
        if let Some(child) = fc {
            if let Some(sib) = ns {
                if sp < stack.len() {
                    stack[sp] = sib;
                    sp += 1;
                } else {
                    spill.push(sib);
                }
            }
            cur = child;
        } else if let Some(sib) = ns {
            cur = sib;
        } else if let Some(next) = spill.pop() {
            cur = next;
        } else if sp > 0 {
            sp -= 1;
            cur = stack[sp];
        } else {
            return Some(None);
        }
    }
}

#[inline]
fn find_first_id_in_subtree(inner: &DomTreeInner, root: NodeId, id: &str) -> Option<NodeId> {
    find_first_id_in_subtree_bounded(inner, root, id, usize::MAX).flatten()
}

#[inline]
pub(super) fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in s.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub(super) fn update_id_index_inner(
    inner: &mut DomTreeInner,
    node_id: NodeId,
    old_id: Option<&str>,
    new_id: Option<&str>,
) {
    let prev_gen = inner.within_id_struct_gen;
    inner.within_id_struct_gen = prev_gen.wrapping_add(1);
    if let Some(mut cache) = inner.within_id_cache.take() {
        if cache.struct_gen == prev_gen && is_detached_cache(&cache) && cache_has_no_dups(&cache) {
            if old_id == new_id
                || (node_id != cache.root && !is_strict_descendant_of(inner, node_id, cache.root))
            {
                cache.struct_gen = inner.within_id_struct_gen;
            } else {
                if let Some(old) = old_id.filter(|s| !s.is_empty())
                    && cache.map.get(old) == Some(&node_id)
                {
                    cache.map.remove(old);
                }
                match new_id.filter(|s| !s.is_empty()) {
                    None => {
                        cache.struct_gen = inner.within_id_struct_gen;
                    }
                    Some(new) if !cache.map.contains_key(new) => {
                        cache.map.insert(new.to_string(), node_id);
                        cache.struct_gen = inner.within_id_struct_gen;
                    }
                    Some(_) => {}
                }
            }
        }
        inner.within_id_cache = Some(cache);
    }
    update_main_id_index_only(inner, node_id, old_id, new_id);
}

pub(super) fn update_main_id_index_only(
    inner: &mut DomTreeInner,
    node_id: NodeId,
    old_id: Option<&str>,
    new_id: Option<&str>,
) {
    if let Some(old) = old_id
        && inner.id_index.get(old) == Some(&node_id)
    {
        inner.id_index.remove(old);
        inner.fast_aux.bump_id_index_gen();
    }
    if let Some(new) = new_id.filter(|s| !s.is_empty())
        && !inner.dup_ids.contains(new)
    {
        if inner.id_index.get(new).is_some_and(|&ex| ex != node_id) {
            inner.id_index.remove(new);
            inner.fast_aux.bump_id_index_gen();
            inner.dup_ids.insert(new.to_string());
        } else {
            inner.id_index.insert(new.to_string(), node_id);
            inner.fast_aux.bump_id_index_gen();
        }
    }
}

impl DomTree {
    fn rebuild_id_index(&self) {
        let doc = self.document();
        let all = self.descendants(doc);
        let mut inner = self.inner.borrow_mut();
        inner.id_index.clear();
        inner.fast_aux.bump_id_index_gen();
        inner.dup_ids.clear();
        for node_id in all {
            let id_val = inner
                .nodes
                .get(node_id.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.get_attribute_ns("", "id"))
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(id_str) = id_val
                && !inner.dup_ids.contains(&id_str)
            {
                match inner.id_index.entry(id_str) {
                    std::collections::hash_map::Entry::Occupied(e) => {
                        let (dup_key, _) = e.remove_entry();
                        inner.dup_ids.insert(dup_key);
                    }
                    std::collections::hash_map::Entry::Vacant(e) => {
                        e.insert(node_id);
                    }
                }
            }
        }
        inner.id_index_complete = true;
    }

    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        let (indexed, is_dup, complete) = {
            let inner = self.inner.borrow();
            (
                inner.id_index.get(id).copied(),
                inner.dup_ids.contains(id),
                inner.id_index_complete,
            )
        };
        if complete
            && !is_dup
            && indexed.is_some_and(|node| {
                self.containing_shadow_root(node).is_none()
                    && self.is_in_document(node)
                    && self
                        .with_node(node, |n| n.get_attribute_ns("", "id") == Some(id))
                        .unwrap_or(false)
            })
        {
            return indexed;
        }
        // O(1) guaranteed miss when the index is complete and `id` is not a dup.
        if !is_dup && indexed.is_none() && complete {
            return None;
        }
        if !complete {
            self.rebuild_id_index();
            let (re_idx, re_dup) = {
                let inner = self.inner.borrow();
                (inner.id_index.get(id).copied(), inner.dup_ids.contains(id))
            };
            if !re_dup {
                return re_idx;
            }
            // Fall through knowing `id` IS a duplicate after rebuild — never
            // re-insert into `id_index` (must preserve `id_index ∩ dup_ids == ∅`).
            return self
                .descendants(self.document())
                .into_iter()
                .find(|node_id| {
                    self.with_node(*node_id, |node| node.get_attribute_ns("", "id") == Some(id))
                        .unwrap_or(false)
                });
        }

        let found = self
            .descendants(self.document())
            .into_iter()
            .find(|node_id| {
                self.with_node(*node_id, |node| node.get_attribute_ns("", "id") == Some(id))
                    .unwrap_or(false)
            });
        if !is_dup {
            let mut inner = self.inner.borrow_mut();
            if let Some(node) = found {
                inner.id_index.insert(id.to_string(), node);
                inner.fast_aux.bump_id_index_gen();
            } else {
                // Evict stale detached entry so subsequent lookups hit O(1) miss.
                if inner.id_index.remove(id).is_some() {
                    inner.fast_aux.bump_id_index_gen();
                }
            }
        }
        found
    }

    pub fn update_id_index(&self, node_id: NodeId, old_id: Option<&str>, new_id: Option<&str>) {
        let mut inner = self.inner.borrow_mut();
        update_id_index_inner(&mut inner, node_id, old_id, new_id);
    }

    /// O(1) lazy-indexed `getElementById` scoped to a detached/iframe subtree
    /// rooted at `root` (including `root` itself, matching HTML Document order
    /// and staying within `root`'s light tree).
    /// Fast O(1) negative check for HTML Document named items inside `root`.
    /// Returns `false` iff zero live `<embed|form|iframe|img|object>` elements
    /// with a candidate `name` (or `<object id>`) exist under `root` (without
    /// crossing an HTML `<template>` element).
    #[inline]
    pub fn subtree_has_named_doc_item_candidates(&self, root: NodeId) -> bool {
        let inner = self.inner.borrow();
        let len = inner.named_doc_item_nodes.len();
        if len == 0 {
            return false;
        }
        if len > 64 {
            return true;
        }
        let cap = inner.nodes.len();
        for &cid in &inner.named_doc_item_nodes {
            if !super::dirty_bits::is_live_slot(&inner, cid) {
                continue;
            }
            if cid == root {
                return true;
            }
            let mut cur = inner
                .nodes
                .get(cid.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.parent);
            let mut hops = 0usize;
            while let Some(p) = cur {
                if p == root {
                    return true;
                }
                hops += 1;
                if hops > cap {
                    break;
                }
                let Some(pn) = inner.nodes.get(p.index()).and_then(Option::as_ref) else {
                    break;
                };
                if let NodeData::Element { name, .. } = &pn.data
                    && name.ns == ns!(html)
                    && name.local == local_name!("template")
                {
                    break;
                }
                cur = pn.parent;
            }
        }
        false
    }

    /// Cached O(1) first-match lookup for case-sensitive exact null-namespace
    /// attribute selectors (`[attr="val"]` / `tag[attr="val"]`).
    pub fn query_exact_attr_first(
        &self,
        root: NodeId,
        attr_local: &LocalName,
        val: &str,
        tag_opt: Option<&str>,
    ) -> Option<NodeId> {
        let mut inner = self.inner.borrow_mut();
        if !super::dirty_bits::is_live_slot(&inner, root) {
            return None;
        }
        let cache_covers = inner.exact_attr_cache.as_deref().is_some_and(|c| {
            c.attr_local == *attr_local
                && (c.root == root || is_strict_descendant_of(&inner, root, c.root))
        });
        if cache_covers {
            let cache = inner.exact_attr_cache.as_deref()?;
            let list = cache.map.get(val)?;
            for &nid in list {
                if matches_exact_candidate(&inner, nid, root, attr_local, val, tag_opt) {
                    return Some(nid);
                }
            }
            return None;
        }
        let (map, visited) = build_exact_attr_map(&inner, root, attr_local);
        let hit = map.get(val).and_then(|list| {
            list.iter()
                .copied()
                .find(|&nid| matches_exact_candidate(&inner, nid, root, attr_local, val, tag_opt))
        });
        if visited >= 64 || inner.exact_attr_cache.is_none() {
            inner.exact_attr_cache = Some(Box::new(ExactAttrCache {
                root,
                attr_local: attr_local.clone(),
                map,
            }));
        }
        hit
    }

    /// Cached O(1) all-matches lookup for case-sensitive exact null-namespace
    /// attribute selectors (`[attr="val"]` / `tag[attr="val"]`).
    pub fn query_exact_attr_all(
        &self,
        root: NodeId,
        attr_local: &LocalName,
        val: &str,
        tag_opt: Option<&str>,
    ) -> Vec<NodeId> {
        let mut inner = self.inner.borrow_mut();
        if !super::dirty_bits::is_live_slot(&inner, root) {
            return Vec::new();
        }
        let cache_covers = inner.exact_attr_cache.as_deref().is_some_and(|c| {
            c.attr_local == *attr_local
                && (c.root == root || is_strict_descendant_of(&inner, root, c.root))
        });
        if cache_covers {
            let Some(cache) = inner.exact_attr_cache.as_deref() else {
                return Vec::new();
            };
            let Some(list) = cache.map.get(val) else {
                return Vec::new();
            };
            return list
                .iter()
                .copied()
                .filter(|&nid| matches_exact_candidate(&inner, nid, root, attr_local, val, tag_opt))
                .collect();
        }
        let (map, visited) = build_exact_attr_map(&inner, root, attr_local);
        let hits = map
            .get(val)
            .map(|list| {
                list.iter()
                    .copied()
                    .filter(|&nid| {
                        matches_exact_candidate(&inner, nid, root, attr_local, val, tag_opt)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if visited >= 64 || inner.exact_attr_cache.is_none() {
            inner.exact_attr_cache = Some(Box::new(ExactAttrCache {
                root,
                attr_local: attr_local.clone(),
                map,
            }));
        }
        hits
    }
}

#[inline]
pub(super) fn inner_html_old_scan_hints_inner(inner: &DomTreeInner) -> (bool, bool, bool) {
    let can_skip_old_id = match inner.within_id_cache.as_deref() {
        None => true,
        Some(c) => {
            c.struct_gen != inner.within_id_struct_gen
                || (is_detached_cache(c) && cache_has_no_dups(c) && c.map.len() <= 256)
        }
    };
    (
        inner.inline_style_count > 0,
        inner.stylesheet_elem_count > 0,
        can_skip_old_id,
    )
}

impl DomTree {
    /// Single-borrow pre-scan hints for `set_inner_html_impl`:
    /// `(has_connected_inline_styles, has_connected_stylesheets, can_skip_detached_old_id_scan)`.
    #[inline]
    pub fn inner_html_old_scan_hints(&self) -> (bool, bool, bool) {
        let inner = self.inner.borrow();
        inner_html_old_scan_hints_inner(&inner)
    }

    pub fn get_element_by_id_within(&self, root: NodeId, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        let mut main_tree_root = false;
        {
            let inner = self.inner.borrow();
            if inner.generations.get(root.index()).copied() != Some(root.generation())
                || inner
                    .nodes
                    .get(root.index())
                    .and_then(Option::as_ref)
                    .is_none()
            {
                return None;
            }
            if root == inner.document {
                main_tree_root = true;
            } else if let Some(cache) = inner.within_id_cache.as_deref()
                && within_cache_valid(cache, &inner)
            {
                if cache.root == root {
                    return cache.map.get(id).copied();
                }
                if is_strict_descendant_of(&inner, root, cache.root) {
                    match cache.map.get(id).copied() {
                        None => return None,
                        Some(hit) if hit == root || is_strict_descendant_of(&inner, hit, root) => {
                            return Some(hit);
                        }
                        Some(_) if cache_has_no_dups(cache) => return None,
                        Some(_) => return find_first_id_in_subtree(&inner, root, id),
                    }
                }
                if is_in_main_light_tree(&inner, root) {
                    main_tree_root = true;
                } else if (inner.subdoc_roots.contains(&cache.root)
                    || inner.shadow_roots.contains_key(&cache.root))
                    && !inner.subdoc_roots.contains(&root)
                    && !inner.shadow_roots.contains_key(&root)
                    && let Some(hit) = find_first_id_in_subtree_bounded(&inner, root, id, 64)
                {
                    return hit;
                }
            } else if is_in_main_light_tree(&inner, root) {
                main_tree_root = true;
            }
        }
        if main_tree_root {
            let found = self.get_element_by_id(id);
            let inner = self.inner.borrow();
            if root == inner.document {
                return found;
            }
            let hit = found?;
            if hit == root || is_strict_descendant_of(&inner, hit, root) {
                return Some(hit);
            }
            if !inner.dup_ids.contains(id) {
                return None;
            }
            return find_first_id_in_subtree(&inner, root, id);
        }
        let mut inner = self.inner.borrow_mut();
        let struct_gen = inner.within_id_struct_gen;
        let mut main_struct_gen = if is_in_main_light_tree(&inner, root) {
            inner.structure_epoch_gen & MAIN_GEN_MASK
        } else {
            DETACHED_MAIN_GEN_SENTINEL
        };
        let mut cache = inner.within_id_cache.take().unwrap_or_else(|| {
            Box::new(WithinIdCache {
                root,
                struct_gen,
                main_struct_gen,
                map: FxHashMap::default(),
            })
        });
        cache.root = root;
        cache.struct_gen = struct_gen;
        cache.map.clear();

        let nodes = inner.nodes.as_slice();
        let max_nodes = nodes.len();
        let mut stack = [NodeId::new(0); 64];
        let mut sp = 0usize;
        let mut spill: Vec<NodeId> = Vec::new();
        let mut cur = root;
        let mut steps = 0usize;
        let mut has_dups = false;
        loop {
            steps += 1;
            if steps > max_nodes {
                has_dups = true;
                break;
            }
            let Some(node) = nodes.get(cur.index()).and_then(Option::as_ref) else {
                break;
            };
            if let NodeData::Element { attrs, .. } = &node.data
                && !attrs.is_empty()
            {
                for a in attrs {
                    if a.name.local == diting_html5ever::local_name!("id") && a.name.ns.is_empty() {
                        if !a.value.is_empty() {
                            if cache.map.contains_key(a.value.as_str()) {
                                has_dups = true;
                            } else {
                                cache.map.insert(a.value.clone(), cur);
                            }
                        }
                        break;
                    }
                }
            }
            let fc = node.first_child.filter(|&c| c != cur);
            let ns = if cur == root {
                None
            } else {
                node.next_sibling.filter(|&s| s != cur)
            };
            if let Some(child) = fc {
                if let Some(sib) = ns {
                    if sp < stack.len() {
                        stack[sp] = sib;
                        sp += 1;
                    } else {
                        spill.push(sib);
                    }
                }
                cur = child;
            } else if let Some(sib) = ns {
                cur = sib;
            } else if let Some(next) = spill.pop() {
                cur = next;
            } else if sp > 0 {
                sp -= 1;
                cur = stack[sp];
            } else {
                break;
            }
        }
        if !has_dups {
            main_struct_gen |= NO_DUPS_FLAG;
        }
        cache.main_struct_gen = main_struct_gen;
        let found = cache.map.get(id).copied();
        inner.within_id_cache = Some(cache);
        found
    }

    /// Strict-descendant variant of [`Self::get_element_by_id_within`] for
    /// `root.querySelector("#id")` on detached/iframe subtrees.
    pub fn get_descendant_by_id_within(&self, root: NodeId, id: &str) -> Option<NodeId> {
        let hit = self.get_element_by_id_within(root, id)?;
        if hit != root {
            return Some(hit);
        }
        // Rare case: `root` itself carries `id`; scan strict descendants in tree order.
        let inner = self.inner.borrow();
        let max_nodes = inner.nodes.len();
        let mut stack = Vec::new();
        if let Some(node) = inner.nodes.get(root.index()).and_then(Option::as_ref) {
            let mut child = node.last_child;
            let mut ksteps = 0usize;
            while let Some(cid) = child {
                ksteps += 1;
                if ksteps > max_nodes {
                    break;
                }
                stack.push(cid);
                child = inner
                    .nodes
                    .get(cid.index())
                    .and_then(Option::as_ref)
                    .and_then(|c| c.prev_sibling);
            }
        }
        let mut steps = 0usize;
        while let Some(cur) = stack.pop() {
            steps += 1;
            if steps > max_nodes {
                break;
            }
            let Some(node) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
                continue;
            };
            if node.get_attribute_ns("", "id") == Some(id) {
                return Some(cur);
            }
            let mut child = node.last_child;
            let mut ksteps = 0usize;
            while let Some(cid) = child {
                ksteps += 1;
                if ksteps > max_nodes {
                    break;
                }
                stack.push(cid);
                child = inner
                    .nodes
                    .get(cid.index())
                    .and_then(Option::as_ref)
                    .and_then(|c| c.prev_sibling);
            }
        }
        None
    }

    /// Drop subtree-scoped id/match caches and clear focus/hover/active anchors
    /// pointing inside an unloaded iframe subtree root.
    pub fn invalidate_iframe_subtree_caches(&self, root: NodeId) {
        let mut inner = self.inner.borrow_mut();
        if inner
            .within_id_cache
            .as_ref()
            .is_some_and(|c| c.root == root)
        {
            inner.within_id_cache = None;
        }
        if inner
            .within_match_cache
            .as_ref()
            .is_some_and(|c| c.root == root)
        {
            inner.within_match_cache = None;
            inner.within_match_dirty.clear();
        }
        let in_root = |inner: &DomTreeInner, target: Option<NodeId>| -> bool {
            let Some(mut cur) = target else { return false };
            for _ in 0..=inner.nodes.len() {
                if cur == root {
                    return true;
                }
                if cur == inner.document {
                    return false;
                }
                let Some(n) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
                    return false;
                };
                if let Some(p) = n.parent {
                    cur = p;
                } else if let Some(sr) = inner.shadow_roots.get(&cur) {
                    cur = sr.host;
                } else {
                    return false;
                }
            }
            false
        };
        if in_root(&inner, inner.focused_node) {
            inner.focused_node = None;
        }
        if in_root(&inner, inner.hovered_node) {
            inner.hovered_node = None;
        }
        if in_root(&inner, inner.active_node) {
            inner.active_node = None;
            inner.active_control = None;
            inner.active_self_only = false;
        } else if in_root(&inner, inner.active_control) {
            inner.active_control = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use diting_html5ever::{LocalName, QualName, ns};

    use crate::tree::Attribute;
    use crate::{DomTree, NodeData, NodeId, ShadowRootMode, parse_html};

    fn mk_el(tree: &DomTree, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let converted = attrs
            .iter()
            .map(|(k, v)| Attribute {
                name: QualName::new(None, ns!(), LocalName::from(*k)),
                value: (*v).to_string(),
            })
            .collect();
        tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: converted,
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        })
    }

    #[test]
    fn within_id_index_and_simple_selectors_match_spec_across_mutations() {
        let tree = parse_html("<html><body><div id='host-box' class='card'></div></body></html>");
        let root = mk_el(&tree, "html", &[("id", "frame-root")]);
        tree.set_subdoc_root(root, true);
        let body = mk_el(&tree, "body", &[]);
        let first = mk_el(&tree, "div", &[("id", "dup"), ("class", "card hot")]);
        let second = mk_el(&tree, "span", &[("id", "dup"), ("class", "hot")]);
        let target = mk_el(&tree, "button", &[("id", "btn"), ("data-k", "1")]);
        let host = mk_el(&tree, "div", &[("id", "shadow-host")]);
        tree.append_child(root, body);
        tree.append_child(body, first);
        tree.append_child(body, second);
        tree.append_child(body, target);
        tree.append_child(body, host);

        // Shadow DOM encapsulation: ID inside shadow tree must not leak to get_element_by_id_within.
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let inner = mk_el(&tree, "div", &[("id", "secret-shadow-id")]);
        tree.append_child(sr, inner);

        assert_eq!(
            tree.get_element_by_id_within(root, "frame-root"),
            Some(root)
        );
        assert_eq!(tree.get_descendant_by_id_within(root, "frame-root"), None);
        assert_eq!(tree.get_element_by_id_within(root, "dup"), Some(first));
        assert_eq!(tree.get_element_by_id_within(root, "btn"), Some(target));
        assert_eq!(
            tree.get_element_by_id_within(root, "secret-shadow-id"),
            None
        );
        assert_eq!(tree.get_element_by_id_within(root, "host-box"), None);

        // Simple selector fast paths on detached/iframe subtree match tree order & strict descendants.
        assert_eq!(
            tree.query_selector_from(root, "#btn").unwrap(),
            Some(target)
        );
        assert_eq!(tree.query_selector_from(root, "#frame-root").unwrap(), None);
        assert_eq!(
            tree.query_selector_all_from(root, ".hot").unwrap(),
            vec![first, second]
        );
        assert_eq!(
            tree.query_selector_all_from(root, "span.hot").unwrap(),
            vec![second]
        );
        assert_eq!(
            tree.query_selector_all_from(root, "[data-k]").unwrap(),
            vec![target]
        );
        assert_eq!(
            tree.query_selector_all_from(root, "#dup").unwrap(),
            vec![first, second]
        );
        // Invalid selectors still error.
        assert!(tree.query_selector_from(root, ".123invalid").is_err());
        assert!(tree.query_selector_all_from(root, "#123invalid").is_err());

        // Dynamic ID mutation and detachment invalidate within_id_cache immediately.
        tree.set_attribute_noted(first, "id", "renamed");
        assert_eq!(tree.get_element_by_id_within(root, "dup"), Some(second));
        assert_eq!(tree.get_element_by_id_within(root, "renamed"), Some(first));
        tree.detach(second);
        assert_eq!(tree.get_element_by_id_within(root, "dup"), None);
    }

    #[test]
    fn detached_state_flips_do_not_bump_main_layout_epoch() {
        let tree = parse_html("<html><body><button id='main-btn'>M</button></body></html>");
        let main_btn = tree.get_element_by_id("main-btn").unwrap();
        let iframe_root = mk_el(&tree, "html", &[]);
        let iframe_btn = mk_el(&tree, "button", &[("id", "sub-btn")]);
        tree.append_child(iframe_root, iframe_btn);
        tree.set_subdoc_root(iframe_root, true);

        let main_le0 = tree.layout_epoch();
        let within_e0 = tree.within_epoch();

        // Focusing, hovering, and activating inside the detached iframe must NOT bump main layout_epoch.
        tree.set_focused_node(Some(iframe_btn));
        tree.set_focus_visible_ex(Some(iframe_btn), true, Some(true), false);
        tree.set_hovered_node(Some(iframe_btn));
        tree.set_active_node_mode(Some(iframe_btn), false);
        tree.set_active_control(Some(iframe_btn));
        tree.set_active_node_mode(None, false);
        tree.set_hovered_node(None);
        tree.set_focused_node(None);

        assert_eq!(
            tree.layout_epoch(),
            main_le0,
            "detached iframe interaction state flips must not invalidate main-document layout_epoch"
        );
        assert!(
            tree.within_epoch() > within_e0,
            "detached iframe interaction state flips must bump within_epoch"
        );

        // Connected main-document focus MUST bump main layout_epoch.
        tree.set_focused_node(Some(main_btn));
        assert!(tree.layout_epoch() > main_le0);
        let main_le1 = tree.layout_epoch();
        // Moving focus from main-document node into detached iframe MUST also bump main layout_epoch
        // so the old main element loses :focus!
        tree.set_focused_node(Some(iframe_btn));
        assert!(tree.layout_epoch() > main_le1);
    }

    #[test]
    fn within_id_cache_survives_main_doc_and_idless_detached_mutations_and_stays_exact() {
        let tree = parse_html("<html><body><div id='main-box'></div></body></html>");
        let main_box = tree.get_element_by_id("main-box").unwrap();

        let iframe_root = mk_el(&tree, "html", &[]);
        let body = mk_el(&tree, "body", &[]);
        let ul = mk_el(&tree, "ul", &[("id", "todo-list")]);
        let item_a = mk_el(&tree, "li", &[("class", "item")]);
        tree.append_child(iframe_root, body);
        tree.append_child(body, ul);
        tree.append_child(ul, item_a);
        tree.set_subdoc_root(iframe_root, true);

        // Warm within_id_cache for detached iframe root.
        assert_eq!(
            tree.get_element_by_id_within(iframe_root, "todo-list"),
            Some(ul)
        );
        let gen0 = tree.inner.borrow().within_id_struct_gen;

        // 1. Connected main-document mutations bump `structure_epoch_gen` but MUST NOT
        // invalidate or rebuild the detached iframe's `within_id_cache`.
        let sgen0 = tree.structure_epoch();
        let main_child = mk_el(&tree, "span", &[("id", "runner-progress")]);
        tree.append_child(main_box, main_child);
        assert!(tree.structure_epoch() > sgen0);
        assert_eq!(tree.inner.borrow().within_id_struct_gen, gen0);
        assert_eq!(
            tree.get_element_by_id_within(iframe_root, "todo-list"),
            Some(ul)
        );
        assert!(tree.inner.borrow().within_id_cache.is_some());

        // 2. ID-less detached append/insert/detach/append_child_detached_fast MUST NOT bump.
        let plain_li = mk_el(&tree, "li", &[("class", "row")]);
        let plain_span = mk_el(&tree, "span", &[]);
        assert!(tree.append_child_detached_fast(plain_li, plain_span, false));
        tree.append_child(ul, plain_li);
        let plain_li2 = mk_el(&tree, "li", &[]);
        tree.insert_before(plain_li, plain_li2);
        tree.detach(plain_li2);
        assert_eq!(tree.inner.borrow().within_id_struct_gen, gen0);

        // 3. Moving an ID-bearing node INTO or OUT OF iframe MUST bump immediately.
        let id_li = mk_el(&tree, "li", &[("id", "dyn-item")]);
        tree.append_child(ul, id_li);
        assert_ne!(tree.inner.borrow().within_id_struct_gen, gen0);
        assert_eq!(
            tree.get_element_by_id_within(iframe_root, "dyn-item"),
            Some(id_li)
        );
        // Move `id_li` out of iframe into main document.
        tree.append_child(main_box, id_li);
        assert_eq!(tree.get_element_by_id_within(iframe_root, "dyn-item"), None);

        // 4. Splicing a detached DocumentFragment into connected main doc invalidates
        // `within_id_cache` on that fragment.
        let frag = tree.new_node(NodeData::DocumentFragment);
        let frag_el = mk_el(&tree, "b", &[("id", "in-frag")]);
        tree.append_child(frag, frag_el);
        assert_eq!(
            tree.get_element_by_id_within(frag, "in-frag"),
            Some(frag_el)
        );
        assert!(tree.splice_fragment_children(main_box, frag));
        assert_eq!(tree.get_element_by_id_within(frag, "in-frag"), None);

        // 5. Connected ShadowRoot keeps its cache across main-doc mutations & ID-less
        // shadow mutations, and invalidates on ID-bearing shadow mutations.
        let sr = tree
            .attach_shadow_root(main_box, ShadowRootMode::Open)
            .unwrap();
        let sr_el = mk_el(&tree, "div", &[("id", "shadow-btn")]);
        tree.append_child(sr, sr_el);
        assert_eq!(tree.get_element_by_id_within(sr, "shadow-btn"), Some(sr_el));
        let sr_gen0 = tree.inner.borrow().within_id_struct_gen;
        let sr_plain = mk_el(&tree, "span", &[]);
        tree.append_child(sr, sr_plain);
        assert_eq!(tree.inner.borrow().within_id_struct_gen, sr_gen0);
        let sr_id2 = mk_el(&tree, "p", &[("id", "shadow-p")]);
        tree.append_child(sr, sr_id2);
        assert_ne!(tree.inner.borrow().within_id_struct_gen, sr_gen0);
        assert_eq!(tree.get_element_by_id_within(sr, "shadow-p"), Some(sr_id2));

        // 6. Caching a detached element, then attaching it to main doc and adding an ID
        // under it must never return a stale detached cache.
        let det = mk_el(&tree, "section", &[]);
        assert_eq!(tree.get_element_by_id_within(det, "later"), None);
        tree.append_child(main_box, det);
        let later = mk_el(&tree, "div", &[("id", "later")]);
        tree.append_child(det, later);
        assert_eq!(tree.get_element_by_id_within(det, "later"), Some(later));
    }

    #[test]
    fn exact_attr_cache_stays_exact_across_removals_unrelated_inserts_and_attr_writes() {
        let mut html = String::from("<!DOCTYPE html><html><body><ul id='list'>");
        for i in 0..160 {
            html.push_str(&format!(
                "<li data-id='{i}' class='item'><span>Item {i}</span></li>"
            ));
        }
        html.push_str("</ul><div id='count'></div></body></html>");
        let tree = parse_html(&html);
        let doc = tree.document();
        let ul = tree.get_element_by_id("list").unwrap();
        let count = tree.get_element_by_id("count").unwrap();
        let data_id = LocalName::from("data-id");

        // Warm cache on document root, then query both doc and subtree `ul`.
        let li_42 = tree
            .query_exact_attr_first(doc, &data_id, "42", None)
            .unwrap();
        assert_eq!(
            tree.query_exact_attr_first(ul, &data_id, "42", Some("li")),
            Some(li_42)
        );
        assert_eq!(
            tree.query_exact_attr_first(ul, &data_id, "42", Some("div")),
            None
        );
        assert!(tree.inner.borrow().exact_attr_cache.is_some());

        // Unrelated attribute write + unrelated subtree insert MUST preserve cache!
        tree.set_attribute_fast(li_42, "class", "item completed", false, false);
        let badge = mk_el(&tree, "strong", &[]);
        tree.append_child(count, badge);
        assert!(tree.inner.borrow().exact_attr_cache.is_some());
        assert_eq!(
            tree.query_exact_attr_first(doc, &data_id, "42", None),
            Some(li_42)
        );

        // Detaching/removing `li_42` MUST NOT return stale `li_42`, while keeping cache alive.
        tree.detach(li_42);
        assert!(tree.inner.borrow().exact_attr_cache.is_some());
        assert_eq!(tree.query_exact_attr_first(doc, &data_id, "42", None), None);
        assert!(
            tree.query_exact_attr_all(doc, &data_id, "42", None)
                .is_empty()
        );

        // Mutating `data-id` or inserting a new `data-id` element invalidates & reflects immediately.
        let li_99 = tree
            .query_exact_attr_first(doc, &data_id, "99", None)
            .unwrap();
        tree.set_attribute_fast(li_99, "data-id", "42", false, false);
        assert!(tree.inner.borrow().exact_attr_cache.is_none());
        assert_eq!(
            tree.query_exact_attr_first(doc, &data_id, "42", None),
            Some(li_99)
        );
        let extra = mk_el(&tree, "li", &[("data-id", "42")]);
        tree.append_child(ul, extra);
        assert_eq!(
            tree.query_exact_attr_all(doc, &data_id, "42", Some("li")),
            vec![li_99, extra]
        );
    }

    #[test]
    fn named_doc_item_candidates_track_exact_lifecycle_and_template_boundary() {
        let tree = parse_html("<html><body><div id='a'><img><form></form></div></body></html>");
        let doc = tree.document();
        assert!(!tree.subtree_has_named_doc_item_candidates(doc));

        let img = tree.query_selector("img").unwrap().unwrap();
        tree.set_attribute_fast(img, "name", "hero", false, false);
        assert!(tree.subtree_has_named_doc_item_candidates(doc));

        // Detached iframe root without named items returns false even while main doc has one.
        let iframe_root = mk_el(&tree, "html", &[]);
        let iframe_div = mk_el(&tree, "div", &[]);
        tree.append_child(iframe_root, iframe_div);
        assert!(!tree.subtree_has_named_doc_item_candidates(iframe_root));

        // Removing the attribute or freeing the node clears the set cleanly.
        tree.set_attribute_fast(img, "name", "", false, false);
        assert!(!tree.subtree_has_named_doc_item_candidates(doc));

        let obj = mk_el(&tree, "object", &[("id", "obj1")]);
        tree.append_child(iframe_div, obj);
        assert!(tree.subtree_has_named_doc_item_candidates(iframe_root));
        assert!(!tree.subtree_has_named_doc_item_candidates(doc));
        tree.detach(iframe_root);
        assert!(tree.free_detached_subtrees_bulk(&[iframe_root]));
        assert!(!tree.subtree_has_named_doc_item_candidates(doc));
        assert!(tree.inner.borrow().named_doc_item_nodes.is_empty());
    }

    #[test]
    fn within_id_cache_inplace_update_subroot_main_delegation_and_duplicate_fallback() {
        use crate::tree::{BATCH_NONE, BatchNode, BatchNodeData};

        let tree = parse_html(
            "<html><body><div id='main-only'><span id='dup-main'>1</span></div><span id='dup-main'>2</span></body></html>",
        );
        let doc = tree.document();
        let main_only = tree.get_element_by_id("main-only").unwrap();
        let main_spans = tree.query_selector_all("span").unwrap();

        let iframe_root = mk_el(&tree, "html", &[]);
        let body = mk_el(&tree, "body", &[]);
        let todoapp = mk_el(&tree, "section", &[("id", "todoapp")]);
        let ul = mk_el(&tree, "ul", &[("id", "todo-list")]);
        let footer = mk_el(&tree, "footer", &[("id", "footer")]);
        let old_count = mk_el(&tree, "span", &[("id", "todo-count")]);
        let old_clear = mk_el(&tree, "button", &[("id", "clear-completed")]);
        tree.append_child(iframe_root, body);
        tree.append_child(body, todoapp);
        tree.append_child(todoapp, ul);
        tree.append_child(todoapp, footer);
        tree.append_child(footer, old_count);
        tree.append_child(footer, old_clear);
        tree.set_subdoc_root(iframe_root, true);

        // Warm detached unique-ID cache for iframe_root.
        assert_eq!(
            tree.get_element_by_id_within(iframe_root, "todo-list"),
            Some(ul)
        );
        {
            let inner = tree.inner.borrow();
            let c = inner.within_id_cache.as_deref().unwrap();
            assert_eq!(c.root, iframe_root);
            assert!(super::cache_has_no_dups(c));
        }

        // 1. Sub-root queries inside `iframe_root`, main-doc queries (including duplicate IDs),
        // and tiny detached fragments must all return exact hits WITHOUT evicting `iframe_root`.
        assert_eq!(
            tree.get_element_by_id_within(todoapp, "todo-count"),
            Some(old_count)
        );
        assert_eq!(tree.get_element_by_id_within(footer, "todo-list"), None);
        assert_eq!(
            tree.get_element_by_id_within(doc, "main-only"),
            Some(main_only)
        );
        assert_eq!(
            tree.get_element_by_id_within(main_only, "dup-main"),
            Some(main_spans[0])
        );
        assert_eq!(
            tree.get_element_by_id_within(main_spans[1], "dup-main"),
            Some(main_spans[1])
        );
        let tiny_frag = mk_el(&tree, "div", &[]);
        let tiny_child = mk_el(&tree, "b", &[("id", "tiny-id")]);
        tree.append_child(tiny_frag, tiny_child);
        assert_eq!(
            tree.get_element_by_id_within(tiny_frag, "tiny-id"),
            Some(tiny_child)
        );
        assert_eq!(
            tree.inner
                .borrow()
                .within_id_cache
                .as_deref()
                .map(|c| c.root),
            Some(iframe_root),
            "sub-root, main-doc, and tiny detached queries must not evict iframe within_id_cache"
        );

        // 2. Replacing footer children via `materialize_and_replace_children_fast` updates
        // `within_id_cache` IN PLACE (cache stays synced with `within_id_struct_gen`!).
        let mk_batch_el = |tag: &str, id: Option<&str>| -> BatchNode {
            let mut attrs = Vec::new();
            if let Some(v) = id {
                attrs.push(Attribute {
                    name: QualName::new(None, ns!(), LocalName::from("id")),
                    value: v.to_string(),
                });
            }
            BatchNode {
                data: BatchNodeData::HtmlElement {
                    local: LocalName::from(tag),
                    attrs,
                },
                parent: BATCH_NONE,
                first_child: BATCH_NONE,
                last_child: BATCH_NONE,
                prev_sibling: BATCH_NONE,
                next_sibling: BATCH_NONE,
                child_count: 0,
            }
        };
        let mut specs = vec![mk_batch_el("span", Some("todo-count"))];
        let mut ids = Vec::new();
        let mut roots = Vec::new();
        assert!(tree.materialize_and_replace_children_fast(
            footer,
            &mut specs,
            &mut ids,
            &mut roots,
            0,
            true,
            false,
            true,
            Some((0, 0, true)),
        ));
        let new_count = ids[0];
        {
            let inner = tree.inner.borrow();
            let c = inner.within_id_cache.as_deref().unwrap();
            assert_eq!(c.root, iframe_root);
            assert_eq!(
                c.struct_gen, inner.within_id_struct_gen,
                "footer innerHTML must update within_id_cache in place without invalidating it"
            );
            assert_eq!(c.map.get("todo-count").copied(), Some(new_count));
            assert_eq!(c.map.get("clear-completed").copied(), None);
            assert_eq!(c.map.get("todo-list").copied(), Some(ul));
        }

        // 3. `set_attribute_fast("id", ...)` on an iframe element updates `within_id_cache` in place.
        let sizzle_li = mk_el(&tree, "li", &[]);
        tree.append_child(ul, sizzle_li);
        tree.set_attribute_fast(sizzle_li, "id", "sizzle-temp", false, false);
        {
            let inner = tree.inner.borrow();
            let c = inner.within_id_cache.as_deref().unwrap();
            assert_eq!(c.struct_gen, inner.within_id_struct_gen);
            assert_eq!(c.map.get("sizzle-temp").copied(), Some(sizzle_li));
        }
        assert_eq!(
            tree.get_element_by_id_within(iframe_root, "sizzle-temp"),
            Some(sizzle_li)
        );

        // 4. Inserting a colliding duplicate ID invalidates cleanly and resolves document order.
        let mut dup_specs = vec![mk_batch_el("div", Some("todo-list"))];
        assert!(tree.materialize_and_replace_children_fast(
            footer,
            &mut dup_specs,
            &mut ids,
            &mut roots,
            0,
            true,
            false,
            true,
            Some((0, 0, true)),
        ));
        let dup_in_footer = ids[0];
        {
            let inner = tree.inner.borrow();
            let c = inner.within_id_cache.as_deref().unwrap();
            assert_ne!(
                c.struct_gen, inner.within_id_struct_gen,
                "duplicate ID collision must invalidate cache for exact preorder rebuild"
            );
        }
        assert_eq!(
            tree.get_element_by_id_within(iframe_root, "todo-list"),
            Some(ul)
        );
        assert_eq!(
            tree.get_element_by_id_within(footer, "todo-list"),
            Some(dup_in_footer)
        );
        assert_eq!(
            tree.get_element_by_id_within(iframe_root, "todo-count"),
            None
        );
    }
}
