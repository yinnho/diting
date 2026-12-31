//! Epoch-keyed query result caches split out of [`super`]:
//! - `QsaEpochCache`: 8-slot `querySelectorAll` result cache with structure-epoch
//!   survival for pure tag / `*` selectors across attribute and text edits.
//! - `ClassEpochIndex`: lazy per-epoch `.class` inverted index built on the 3rd
//!   `.class` query at the same `(tree_id, mutation_epoch, root, is_quirks)` for
//!   large trees (`dom.len() >= 256`), accelerating repeated Complex-DOM scans.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use diting_dom::{DomReadView, DomTree, NodeId};
use v8::Local;

use super::{find_class_attr, is_css_ws, walk_elem_raw};

pub(super) const QSA_CACHE_MAX_KEY: usize = 64;
const QSA_CACHE_SLOTS: usize = 8;
const QSA_CACHE_MAX_IDS: usize = 256;

#[inline]
pub(super) fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

struct QsaSlot(u32, u64, u8, bool, [u8; QSA_CACHE_MAX_KEY], Vec<NodeId>);

struct QsaEpochCache {
    tree_id: u64,
    mut_epoch: u64,
    struct_epoch: (u64, u64),
    is_quirks: bool,
    len: u8,
    next: u8,
    slots: [QsaSlot; QSA_CACHE_SLOTS],
}

impl QsaEpochCache {
    const fn new() -> Self {
        const E: QsaSlot = QsaSlot(0, 0, 0, false, [0; QSA_CACHE_MAX_KEY], Vec::new());
        Self {
            tree_id: 0,
            mut_epoch: u64::MAX,
            struct_epoch: (u64::MAX, u64::MAX),
            is_quirks: false,
            len: 0,
            next: 0,
            slots: [E; QSA_CACHE_SLOTS],
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn lookup(
        &self,
        tree_id: u64,
        mut_epoch: u64,
        struct_epoch: (u64, u64),
        is_quirks: bool,
        root: u32,
        h: u64,
        sel: &[u8],
        struct_only: bool,
    ) -> Option<Vec<NodeId>> {
        if self.tree_id != tree_id
            || self.is_quirks != is_quirks
            || self.struct_epoch != struct_epoch
        {
            return None;
        }
        let mut_ok = self.mut_epoch == mut_epoch;
        if !struct_only && !mut_ok {
            return None;
        }
        self.slots[..self.len as usize]
            .iter()
            .find(|s| {
                (s.3 || mut_ok)
                    && s.1 == h
                    && s.0 == root
                    && s.2 as usize == sel.len()
                    && &s.4[..sel.len()] == sel
            })
            .map(|s| s.5.clone())
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn store(
        &mut self,
        tree_id: u64,
        mut_epoch: u64,
        struct_epoch: (u64, u64),
        is_quirks: bool,
        root: u32,
        h: u64,
        sel: &[u8],
        struct_only: bool,
        ids: &[NodeId],
    ) {
        if ids.len() > QSA_CACHE_MAX_IDS {
            return;
        }
        if self.tree_id != tree_id
            || self.is_quirks != is_quirks
            || self.struct_epoch != struct_epoch
        {
            (
                self.tree_id,
                self.mut_epoch,
                self.struct_epoch,
                self.is_quirks,
                self.len,
                self.next,
            ) = (tree_id, mut_epoch, struct_epoch, is_quirks, 0, 0);
        } else if self.mut_epoch != mut_epoch {
            // Pure attribute/text edit: retain `struct_only` (tag / `*`) slots!
            let mut dst = 0usize;
            for src in 0..self.len as usize {
                if self.slots[src].3 {
                    if dst != src {
                        self.slots.swap(dst, src);
                    }
                    dst += 1;
                }
            }
            (self.mut_epoch, self.len, self.next) = (mut_epoch, dst as u8, 0);
        }
        let idx = if (self.len as usize) < QSA_CACHE_SLOTS {
            let i = self.len as usize;
            self.len += 1;
            i
        } else {
            let i = self.next as usize;
            self.next = ((i + 1) & (QSA_CACHE_SLOTS - 1)) as u8;
            i
        };
        let s = &mut self.slots[idx];
        (s.0, s.1, s.2, s.3) = (root, h, sel.len() as u8, struct_only);
        s.4[..sel.len()].copy_from_slice(sel);
        s.5.clear();
        s.5.extend_from_slice(ids);
    }
}

#[derive(Default)]
struct FnvStrHasher(u64);

impl Hasher for FnvStrHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        self.0 = fnv1a_64(bytes);
    }
}

type FnvStrMap<V> = HashMap<String, V, BuildHasherDefault<FnvStrHasher>>;

struct ClassEpochIndex {
    key: (u64, u64, u32, bool),
    misses: u8,
    map: Option<FnvStrMap<Vec<NodeId>>>,
}

impl ClassEpochIndex {
    const fn new() -> Self {
        Self {
            key: (0, u64::MAX, 0, false),
            misses: 0,
            map: None,
        }
    }

    fn build(&mut self, rv: &DomReadView<'_>, root: NodeId) {
        let mut map: FnvStrMap<Vec<NodeId>> =
            HashMap::with_capacity_and_hasher(64, Default::default());
        let mut dummy = Vec::new();
        walk_elem_raw::<true>(
            rv,
            root,
            |cur, _node, _name, attrs| {
                let Some(ca) = find_class_attr(attrs) else {
                    return false;
                };
                for tok in ca.value.split(|c: char| c.is_ascii() && is_css_ws(c as u8)) {
                    if tok.is_empty() {
                        continue;
                    }
                    if let Some(v) = map.get_mut(tok) {
                        if v.last() != Some(&cur) {
                            v.push(cur);
                        }
                    } else {
                        map.insert(tok.to_string(), vec![cur]);
                    }
                }
                false
            },
            &mut dummy,
        );
        self.map = Some(map);
    }
}

thread_local! {
    static QSA_EPOCH_CACHE: RefCell<QsaEpochCache> = const { RefCell::new(QsaEpochCache::new()) };
    static CLASS_EPOCH_IDX: RefCell<ClassEpochIndex> = const { RefCell::new(ClassEpochIndex::new()) };
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn qsa_cache_lookup(
    tree_id: u64,
    mut_epoch: u64,
    struct_epoch: (u64, u64),
    is_quirks: bool,
    root: u32,
    h: u64,
    sel: &[u8],
    struct_only: bool,
) -> Option<Vec<NodeId>> {
    QSA_EPOCH_CACHE.with(|c| {
        c.try_borrow().ok().and_then(|g| {
            g.lookup(
                tree_id,
                mut_epoch,
                struct_epoch,
                is_quirks,
                root,
                h,
                sel,
                struct_only,
            )
        })
    })
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn qsa_cache_store(
    tree_id: u64,
    mut_epoch: u64,
    struct_epoch: (u64, u64),
    is_quirks: bool,
    root: u32,
    h: u64,
    sel: &[u8],
    struct_only: bool,
    ids: &[NodeId],
) {
    QSA_EPOCH_CACHE.with(|c| {
        if let Ok(mut g) = c.try_borrow_mut() {
            g.store(
                tree_id,
                mut_epoch,
                struct_epoch,
                is_quirks,
                root,
                h,
                sel,
                struct_only,
                ids,
            );
        }
    });
}

#[inline]
pub(super) fn try_class_idx<R>(
    dom: &DomTree,
    rv: &DomReadView<'_>,
    root: NodeId,
    is_quirks: bool,
    cls: &str,
    read_hit: impl FnOnce(Option<&[NodeId]>) -> R,
) -> Option<R> {
    if dom.len() < 1024 {
        return None;
    }
    let key = (dom.tree_id(), dom.mutation_epoch(), root.raw(), is_quirks);
    CLASS_EPOCH_IDX.with(|cell| {
        let Ok(mut idx) = cell.try_borrow_mut() else {
            return None;
        };
        if idx.key == key {
            if let Some(ref map) = idx.map {
                return Some(read_hit(map.get(cls).map(Vec::as_slice)));
            }
            if idx.misses >= 3 {
                idx.build(rv, root);
                return idx
                    .map
                    .as_ref()
                    .map(|m| read_hit(m.get(cls).map(Vec::as_slice)));
            }
            idx.misses += 1;
            None
        } else {
            (idx.key, idx.misses, idx.map) = (key, 1, None);
            None
        }
    })
}

#[inline]
fn fmt_u32_ascii(mut n: u32, buf: &mut [u8; 16]) -> &[u8] {
    let mut i = 16usize;
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            return &buf[i..];
        }
    }
}

/// Construct a tamper-proof static `NodeList` directly in Rust from a slice of
/// V8 elements via a native 2-internal-field `IndexedPropertyHandler` instance
/// (zero per-index `v8::String` / `define_own_property` / `LookupIterator`
/// overhead), with snapshot-bake and pre-hardening fallbacks.
pub(crate) fn build_static_nodelist_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    receiver: Local<'_, v8::Object>,
    elems: &[Local<'s, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    use crate::webidl::core::v8_util;
    let nl: Local<'s, v8::Value> = if (elems.is_empty() || elems.len() > 8)
        && let Some(nl_obj) =
            super::super::collections_api::try_build_static_nodelist_native(scope, global, elems)
    {
        nl_obj.into()
    } else if v8_util::priv_get(scope, global, b"diting#g:mkCollection").is_some()
        && let Some(nl_obj) = super::super::dom_shims_events::alloc_nodelist_obj(scope, global)
    {
        let len = elems.len().min(1_000_000) as u32;
        let items_copy = v8::Array::new_with_elements(scope, &elems[..len as usize]);
        let mut num_buf = [0u8; 16];
        for (i, &v) in elems[..len as usize].iter().enumerate() {
            let digits = fmt_u32_ascii(i as u32, &mut num_buf);
            if let Some(ik) =
                v8::String::new_from_one_byte(scope, digits, v8::NewStringType::Normal)
            {
                let _ = nl_obj.define_own_property(
                    scope,
                    ik.into(),
                    v,
                    v8::PropertyAttribute::READ_ONLY,
                );
            }
        }
        let len_pk = v8_util::priv_key_bytes(scope, b"diting#static-nl-len");
        let items_pk = v8_util::priv_key_bytes(scope, b"diting#static-nl-items");
        let _ = nl_obj.set_private(
            scope,
            len_pk,
            v8::Integer::new_from_unsigned(scope, len).into(),
        );
        let _ = nl_obj.set_private(scope, items_pk, items_copy.into());
        nl_obj.into()
    } else {
        let out = v8::Array::new_with_elements(scope, elems);
        let k = v8_util::istr(scope, b"_nodeList");
        let f = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
        f.call(scope, global.into(), &[out.into()])?
    };
    if crate::dom_wrapper::has_creation_realms(scope) {
        let rid = crate::webidl::iframe::iframe_proto::receiver_realm_id(scope, receiver);
        if rid != 0
            && let Ok(nl_obj) = Local::<v8::Object>::try_from(nl)
        {
            let top_g =
                crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                    .unwrap_or_else(|| Local::new(scope, global));
            crate::webidl::iframe::iframe_proto::reproto_host_obj_to_realm(
                scope, top_g, rid, nl_obj,
            );
        }
    }
    Some(nl)
}
