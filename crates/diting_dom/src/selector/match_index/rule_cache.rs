//! Bounded thread-local LRU cache for compiled [`RuleIndex`] instances across
//! iframe roots and repeated document navigations.
//!
//! `RuleIndex` is immutable once compiled, so multiple iframes or iterations
//! sharing the same selector list and quirks mode reuse the compiled selector
//! ASTs, dependency tables, and invalidation table via O(1) `Arc::clone`.

use std::cell::RefCell;
use std::sync::Arc;

use crate::tree::DomTree;

use super::{RuleIndex, hash_selector_pair, selector_hashes_box};

const RULE_INDEX_LRU_CAP: usize = 24;

struct RuleIndexLruEntry {
    fp: (usize, u64, u64),
    quirks: bool,
    index: Arc<RuleIndex>,
    selector_hashes: Arc<[(u64, u64)]>,
}

thread_local! {
    static RULE_INDEX_LRU: RefCell<Vec<RuleIndexLruEntry>> = const { RefCell::new(Vec::new()) };
}

/// Drop all cached compiled `RuleIndex` entries on the current thread.
pub fn clear_thread_rule_index_cache() {
    RULE_INDEX_LRU.with(|c| c.borrow_mut().clear());
}

/// Fetch a cached immutable `(Arc<RuleIndex>, Arc<[(u64, u64)]>)` for
/// `(incoming_fp, quirks)` or compile and insert on miss.
pub(in crate::selector) fn get_or_compile_rule_index(
    tree: &DomTree,
    rule_selectors: &[&str],
    incoming_fp: (usize, u64, u64),
    quirks: bool,
) -> (Arc<RuleIndex>, Arc<[(u64, u64)]>) {
    if rule_selectors.is_empty() {
        return (
            Arc::new(tree.compile_rule_index(rule_selectors)),
            Arc::from([]),
        );
    }
    let first_h = hash_selector_pair(rule_selectors[0]);
    let last_h = hash_selector_pair(rule_selectors[rule_selectors.len() - 1]);
    if let Some(hit) = RULE_INDEX_LRU.with(|c| {
        let mut v = c.borrow_mut();
        v.iter()
            .position(|e| {
                e.quirks == quirks
                    && e.fp == incoming_fp
                    && e.selector_hashes.first().copied() == Some(first_h)
                    && e.selector_hashes.last().copied() == Some(last_h)
            })
            .map(|pos| {
                let entry = v.remove(pos);
                let out = (Arc::clone(&entry.index), Arc::clone(&entry.selector_hashes));
                v.push(entry);
                out
            })
    }) {
        return hit;
    }

    let index = Arc::new(tree.compile_rule_index(rule_selectors));
    let hashes: Arc<[(u64, u64)]> = Arc::from(selector_hashes_box(rule_selectors));
    RULE_INDEX_LRU.with(|c| {
        let mut v = c.borrow_mut();
        if v.len() >= RULE_INDEX_LRU_CAP {
            v.remove(0);
        }
        v.push(RuleIndexLruEntry {
            fp: incoming_fp,
            quirks,
            index: Arc::clone(&index),
            selector_hashes: Arc::clone(&hashes),
        });
    });
    (index, hashes)
}
