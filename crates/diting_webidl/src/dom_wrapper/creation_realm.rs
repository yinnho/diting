//! Refcounted creation-realm prototype registry for `<iframe>` and frameless
//! documents (WHATWG DOM node & attribute creation-realm preservation).
//!
//! Each `_IframeWindow` allocates a nonzero `realm_id: u32` (`0` = main/top
//! realm) and registers its `host_proto -> child_proto` `v8::Map` here.
//! While an iframe is live, `live_win` points weakly to `_IframeWindow` so
//! wrappers use full `win_child_proto` (including `child_ctx.Object.prototype`
//! and lazy `.constructor`). Once the iframe unloads (`mark_disposed`),
//! `live_win` is cleared and `proto_map` survives ONLY while `live_nodes > 0 ||
//! live_attrs > 0`; `drain_pending_gc_for_state` purges freed DOM subtrees and
//! drops the `v8::Global<v8::Map>` automatically the instant refcounts hit 0.

use std::collections::HashMap;
use v8::Local;

use super::table::{with_wrappers_ref, with_wrappers_ref_mut};
use super::table_gc::collect_subtree_nids;
use crate::dom_direct::{DirectDom, with_dom_tree_ref};

pub(crate) struct RealmProtoEntry {
    pub(crate) proto_map: v8::Global<v8::Map>,
    pub(crate) live_win: Option<v8::Weak<v8::Object>>,
    pub(crate) live_nodes: u32,
    pub(crate) live_attrs: u32,
    pub(crate) disposed: bool,
}

pub(crate) struct CreationRealmRegistry {
    next_realm_id: u32,
    realm_protos: HashMap<u32, RealmProtoEntry>,
    node_creation_realm: HashMap<i32, u32>,
    attr_creation_realm: HashMap<(i32, String, String), u32>,
    node_attr_keys: HashMap<i32, Vec<(String, String)>>,
}

impl Default for CreationRealmRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CreationRealmRegistry {
    pub(crate) fn new() -> Self {
        Self {
            next_realm_id: 1,
            realm_protos: HashMap::new(),
            node_creation_realm: HashMap::new(),
            attr_creation_realm: HashMap::new(),
            node_attr_keys: HashMap::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.next_realm_id = 1;
        self.realm_protos.clear();
        self.node_creation_realm.clear();
        self.attr_creation_realm.clear();
        self.node_attr_keys.clear();
    }

    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        !self.realm_protos.is_empty()
    }

    #[inline]
    pub(crate) fn has_any_tracked_nodes_or_attrs(&self) -> bool {
        !self.node_creation_realm.is_empty() || !self.attr_creation_realm.is_empty()
    }

    pub(crate) fn register_realm(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        win: Local<'_, v8::Object>,
        proto_map: Local<'_, v8::Map>,
    ) -> u32 {
        let mut rid = self.next_realm_id.max(1);
        while self.realm_protos.contains_key(&rid) {
            rid = rid.wrapping_add(1).max(1);
        }
        self.next_realm_id = rid.wrapping_add(1).max(1);
        let entry = RealmProtoEntry {
            proto_map: v8::Global::new(scope, proto_map),
            live_win: Some(v8::Weak::new(scope, win)),
            live_nodes: 0,
            live_attrs: 0,
            disposed: false,
        };
        self.realm_protos.insert(rid, entry);
        rid
    }

    pub(crate) fn mark_disposed(&mut self, rid: u32) {
        if rid == 0 {
            return;
        }
        let should_drop = if let Some(entry) = self.realm_protos.get_mut(&rid) {
            entry.disposed = true;
            entry.live_win = None;
            entry.live_nodes == 0 && entry.live_attrs == 0
        } else {
            false
        };
        if should_drop {
            self.realm_protos.remove(&rid);
        }
    }

    fn dec_node_ref(&mut self, rid: u32) {
        let should_drop = if let Some(entry) = self.realm_protos.get_mut(&rid) {
            entry.live_nodes = entry.live_nodes.saturating_sub(1);
            entry.disposed && entry.live_nodes == 0 && entry.live_attrs == 0
        } else {
            false
        };
        if should_drop {
            self.realm_protos.remove(&rid);
        }
    }

    fn dec_attr_ref(&mut self, rid: u32) {
        if rid == 0 {
            return;
        }
        let should_drop = if let Some(entry) = self.realm_protos.get_mut(&rid) {
            entry.live_attrs = entry.live_attrs.saturating_sub(1);
            entry.disposed && entry.live_nodes == 0 && entry.live_attrs == 0
        } else {
            false
        };
        if should_drop {
            self.realm_protos.remove(&rid);
        }
    }

    pub(crate) fn set_node_realm(&mut self, nid: i32, rid: u32) {
        if nid < 0 || rid == 0 || !self.realm_protos.contains_key(&rid) {
            return;
        }
        if let Some(&old_rid) = self.node_creation_realm.get(&nid) {
            if old_rid == rid {
                return;
            }
            self.dec_node_ref(old_rid);
        }
        self.node_creation_realm.insert(nid, rid);
        if let Some(entry) = self.realm_protos.get_mut(&rid) {
            entry.live_nodes = entry.live_nodes.saturating_add(1);
        }
    }

    #[inline]
    pub(crate) fn node_realm(&self, nid: i32) -> u32 {
        if self.node_creation_realm.is_empty() || nid < 0 {
            return 0;
        }
        self.node_creation_realm.get(&nid).copied().unwrap_or(0)
    }

    /// Record an attribute's creation realm as a sparse override whenever it
    /// differs from the owning element's `node_realm(nid)`. Same-realm writes
    /// (99.9% of iframe `innerHTML`/`setAttribute`/`className`/`classList`)
    /// inherit `node_realm(nid)` with zero HashMap or String allocations.
    pub(crate) fn record_attr_realm(&mut self, nid: i32, ns: &str, local: &str, rid: u32) {
        if nid < 0 {
            return;
        }
        if rid == self.node_realm(nid) {
            return;
        }
        if rid != 0 && !self.realm_protos.contains_key(&rid) {
            return;
        }
        let key = (nid, ns.to_string(), local.to_string());
        if self.attr_creation_realm.contains_key(&key) {
            return;
        }
        self.attr_creation_realm.insert(key, rid);
        self.node_attr_keys
            .entry(nid)
            .or_default()
            .push((ns.to_string(), local.to_string()));
        if rid != 0
            && let Some(entry) = self.realm_protos.get_mut(&rid)
        {
            entry.live_attrs = entry.live_attrs.saturating_add(1);
        }
    }

    pub(crate) fn attr_realm(&self, nid: i32, ns: &str, local: &str) -> u32 {
        if nid < 0 {
            return 0;
        }
        if !self.attr_creation_realm.is_empty() && self.node_attr_keys.contains_key(&nid) {
            let key = (nid, ns.to_string(), local.to_string());
            if let Some(&rid) = self.attr_creation_realm.get(&key) {
                return rid;
            }
        }
        self.node_realm(nid)
    }

    pub(crate) fn remove_attr_realm(&mut self, nid: i32, ns: &str, local: &str) {
        if self.attr_creation_realm.is_empty() || nid < 0 || !self.node_attr_keys.contains_key(&nid)
        {
            return;
        }
        let key = (nid, ns.to_string(), local.to_string());
        if let Some(rid) = self.attr_creation_realm.remove(&key) {
            if let Some(keys) = self.node_attr_keys.get_mut(&nid) {
                keys.retain(|(k_ns, k_loc)| k_ns != ns || k_loc != local);
                if keys.is_empty() {
                    self.node_attr_keys.remove(&nid);
                }
            }
            self.dec_attr_ref(rid);
        }
    }

    pub(crate) fn purge_freed_nids(&mut self, nids: &[i32]) {
        if !self.has_any_tracked_nodes_or_attrs() {
            return;
        }
        for &nid in nids {
            if let Some(rid) = self.node_creation_realm.remove(&nid) {
                self.dec_node_ref(rid);
            }
            if let Some(keys) = self.node_attr_keys.remove(&nid) {
                for (ns, local) in keys {
                    if let Some(rid) = self.attr_creation_realm.remove(&(nid, ns, local)) {
                        self.dec_attr_ref(rid);
                    }
                }
            }
        }
    }

    pub(crate) fn lookup<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        rid: u32,
    ) -> Option<(Local<'s, v8::Map>, Option<Local<'s, v8::Object>>)> {
        let entry = self.realm_protos.get(&rid)?;
        let map = Local::new(scope, &entry.proto_map);
        let live_win = if entry.disposed {
            None
        } else {
            entry.live_win.as_ref().and_then(|w| w.to_local(scope))
        };
        Some((map, live_win))
    }
}

#[inline]
pub(crate) fn has_creation_realms(scope: &v8::PinScope<'_, '_>) -> bool {
    with_wrappers_ref(scope, |tbl| tbl.borrow().creation_realms.is_active()).unwrap_or(false)
}

pub(crate) fn register_creation_realm(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
    proto_map: Local<'_, v8::Map>,
) -> u32 {
    with_wrappers_ref_mut(scope, |scope, tbl| {
        tbl.borrow_mut()
            .creation_realms
            .register_realm(scope, win, proto_map)
    })
    .unwrap_or(0)
}

pub(crate) fn mark_creation_realm_disposed(scope: &v8::PinScope<'_, '_>, rid: u32) {
    if rid == 0 {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().creation_realms.mark_disposed(rid);
    });
}

pub(crate) fn lookup_creation_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rid: u32,
) -> Option<(Local<'s, v8::Map>, Option<Local<'s, v8::Object>>)> {
    if rid == 0 {
        return None;
    }
    with_wrappers_ref_mut(scope, |scope, tbl| {
        tbl.borrow().creation_realms.lookup(scope, rid)
    })
    .flatten()
}

pub(crate) fn record_node_creation_realm(scope: &v8::PinScope<'_, '_>, nid: i32, rid: u32) {
    if nid < 0 || rid == 0 {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut().creation_realms.set_node_realm(nid, rid);
    });
}

#[inline]
pub(crate) fn node_creation_realm(scope: &v8::PinScope<'_, '_>, nid: i32) -> u32 {
    if nid < 0 {
        return 0;
    }
    with_wrappers_ref(scope, |tbl| tbl.borrow().creation_realms.node_realm(nid)).unwrap_or(0)
}

pub(crate) fn record_attr_creation_realm(
    scope: &v8::PinScope<'_, '_>,
    nid: i32,
    ns: &str,
    local: &str,
    rid: u32,
) {
    if nid < 0 {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut()
            .creation_realms
            .record_attr_realm(nid, ns, local, rid);
    });
}

#[inline]
pub(crate) fn attr_creation_realm(
    scope: &v8::PinScope<'_, '_>,
    nid: i32,
    ns: &str,
    local: &str,
) -> u32 {
    if nid < 0 {
        return 0;
    }
    with_wrappers_ref(scope, |tbl| {
        tbl.borrow().creation_realms.attr_realm(nid, ns, local)
    })
    .unwrap_or(0)
}

pub(crate) fn remove_attr_creation_realm(
    scope: &v8::PinScope<'_, '_>,
    nid: i32,
    ns: &str,
    local: &str,
) {
    if nid < 0 {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        tbl.borrow_mut()
            .creation_realms
            .remove_attr_realm(nid, ns, local);
    });
}

/// Stamp creation realm `rid` onto every node in the DOM subtree rooted at
/// `root_nid` (optionally excluding `root_nid` itself). Attributes parsed with
/// those elements inherit `node_realm(nid)` automatically with zero per-attr
/// allocations.
pub(crate) fn stamp_subtree_creation_realm(
    scope: &v8::PinScope<'_, '_>,
    root_nid: i32,
    rid: u32,
    include_root: bool,
) {
    if root_nid < 0 || rid == 0 {
        return;
    }
    let Some(nids) = with_dom_tree_ref(scope, |dom| collect_subtree_nids(dom, root_nid)) else {
        return;
    };
    if nids.is_empty() {
        return;
    }
    let _ = with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        for nid in nids {
            if !include_root && nid == root_nid {
                continue;
            }
            t.creation_realms.set_node_realm(nid, rid);
        }
    });
}

/// Zero-V8-FFI helper for Fast API attribute setters (`fast_el_set_attr`,
/// `fast_el_class_name_set`): returns `true` iff any creation realm is active
/// AND either `nid` has a non-main creation realm (may need a `0` override on
/// cross-realm write) or `nid` is not connected to the main document.
#[inline]
pub(crate) fn needs_attr_realm_slow_path_by_addr(addr: usize, nid: i32) -> bool {
    crate::realm_state::with_active_realm_addr(addr, |st| {
        let cr = &st.dom_wrappers.borrow().creation_realms;
        if !cr.is_active() {
            return false;
        }
        if cr.node_realm(nid) != 0 {
            return true;
        }
        let dom_opt = st.dom_tree.borrow().clone();
        dom_opt.is_none_or(|d| !DirectDom(&d).is_connected(nid))
    })
    .unwrap_or(false)
}

/// Called from `drain_pending_gc_for_state` right before `dom.free_subtree(root)`
/// to purge every freed node & attribute from `CreationRealmRegistry` and drop
/// any disposed `RealmProtoEntry` whose refcounts reach 0.
pub(super) fn purge_subtree_creation_realms_for_state(
    state: &crate::realm_state::WebidlRealmState,
    dom: DirectDom<'_>,
    root: i32,
) {
    let any = state
        .dom_wrappers
        .borrow()
        .creation_realms
        .has_any_tracked_nodes_or_attrs();
    if !any {
        return;
    }
    let nids = collect_subtree_nids(dom, root);
    state
        .dom_wrappers
        .borrow_mut()
        .creation_realms
        .purge_freed_nids(&nids);
}
