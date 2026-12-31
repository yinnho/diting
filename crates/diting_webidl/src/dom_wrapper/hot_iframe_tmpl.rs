//! Compact L1-hot single-iframe HTML tag + leaf template cache owned by
//! [`crate::dom_wrapper::table::DomWrapperTable`].
//!
//! Split out of `table_gc_fast.rs` to keep both files well below the 1,500-line
//! cap while keeping the hot-path lookup methods `#[inline(always)]`.

use v8::Local;

pub(super) const HOT_IF_TAG_CAP: usize = 32;
const HOT_IF_LEAF_CAP: usize = crate::dom_wrapper::table::LEAF_DOM_SLOT_COUNT;
const HOT_IF_SLOTS: usize = HOT_IF_TAG_CAP + HOT_IF_LEAF_CAP;

#[inline(always)]
pub(super) fn hot_if_slot(tag_id: u8, leaf_slot: Option<usize>) -> Option<usize> {
    match leaf_slot {
        None if (tag_id as usize) < HOT_IF_TAG_CAP => Some(tag_id as usize),
        Some(ls) if ls < HOT_IF_LEAF_CAP => Some(HOT_IF_TAG_CAP + ls),
        _ => None,
    }
}

/// Compact L1-hot single-iframe HTML tag + leaf template cache owned by `DomWrapperTable`.
///
/// Eliminates repeated `realm_dense -> ctx_templates -> html_tag_templates /
/// leaf_templates` pointer chases when wrapping elements or leaf nodes inside
/// an active `<iframe>`. Every non-null pointer in `ptrs` / `ctx_ptr` is backed
/// by a live `v8::Global` in `owners` / `ctx_owner` (zero UAF even across
/// disposal), and `clear()` drops all globals on `insert_iframe_root` /
/// `remove_iframe_root` / `clear()` (zero cross-iteration memory retention).
pub(in crate::dom_wrapper) struct HotIframeTmplCache {
    root_nid: i32,
    rid: u32,
    ctx_ptr: *const v8::Context,
    ptrs: [*const v8::ObjectTemplate; HOT_IF_SLOTS],
    /// 1-based index into `owners` for `Local::new` callers (0 = miss).
    owner_idx: [u8; HOT_IF_SLOTS],
    ctx_owner: Option<v8::Global<v8::Context>>,
    pub(super) owners: Vec<v8::Global<v8::ObjectTemplate>>,
}

impl HotIframeTmplCache {
    pub(in crate::dom_wrapper) const fn new() -> Self {
        Self {
            root_nid: -1,
            rid: 0,
            ctx_ptr: std::ptr::null(),
            ptrs: [std::ptr::null(); HOT_IF_SLOTS],
            owner_idx: [0; HOT_IF_SLOTS],
            ctx_owner: None,
            owners: Vec::new(),
        }
    }

    pub(in crate::dom_wrapper) fn clear(&mut self) {
        if self.root_nid == -1 && self.owners.is_empty() && self.ctx_owner.is_none() {
            return;
        }
        self.root_nid = -1;
        self.rid = 0;
        self.ctx_ptr = std::ptr::null();
        self.ptrs = [std::ptr::null(); HOT_IF_SLOTS];
        self.owner_idx = [0; HOT_IF_SLOTS];
        self.ctx_owner = None;
        self.owners.clear();
    }

    pub(super) fn insert(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        root_nid: i32,
        rid: u32,
        slot_idx: usize,
        tmpl_global: &v8::Global<v8::ObjectTemplate>,
    ) -> *const v8::ObjectTemplate {
        let cur_ctx = scope.get_current_context();
        let ctx_matches = !self.ctx_ptr.is_null()
            // SAFETY: `self.ctx_ptr` points to `self.ctx_owner`, a live
            // `v8::Global<v8::Context>` owned by this cache in `scope`'s isolate.
            && unsafe { &*self.ctx_ptr } == &*cur_ctx;
        if self.root_nid != root_nid || self.rid != rid || !ctx_matches {
            self.clear();
            let g_ctx = v8::Global::new(scope, cur_ctx);
            // SAFETY: `g_ctx` was just created in `scope`; its GlobalHandles
            // slot address stays fixed until `g_ctx` is dropped in `clear()`.
            self.ctx_ptr = unsafe { g_ctx.open(scope) as *const v8::Context };
            self.ctx_owner = Some(g_ctx);
            self.root_nid = root_nid;
            self.rid = rid;
        }
        if !self.ptrs[slot_idx].is_null() {
            return self.ptrs[slot_idx];
        }
        let loc = Local::new(scope, tmpl_global);
        let g_tmpl = v8::Global::new(scope, loc);
        // SAFETY: `g_tmpl` was just created in `scope`; its GlobalHandles
        // slot address stays fixed until dropped in `clear()`.
        let own_ptr = unsafe { g_tmpl.open(scope) as *const v8::ObjectTemplate };
        self.owners.push(g_tmpl);
        self.ptrs[slot_idx] = own_ptr;
        self.owner_idx[slot_idx] = self.owners.len() as u8;
        own_ptr
    }

    #[inline(always)]
    fn matches_ctx(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        root_nid: i32,
        rid: u32,
        single_ctx: bool,
    ) -> bool {
        self.root_nid == root_nid
            && self.rid == rid
            && !self.ctx_ptr.is_null()
            // SAFETY: `self.ctx_ptr` points to `self.ctx_owner`, live in this isolate.
            && (single_ctx || unsafe { &*self.ctx_ptr } == &*scope.get_current_context())
    }

    #[inline(always)]
    pub(super) fn get_ptr(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        root_nid: i32,
        rid: u32,
        slot_idx: usize,
        single_ctx: bool,
    ) -> Option<*const v8::ObjectTemplate> {
        let p = self.ptrs[slot_idx];
        (!p.is_null() && self.matches_ctx(scope, root_nid, rid, single_ctx)).then_some(p)
    }

    #[inline(always)]
    pub(super) fn get_local<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        root_nid: i32,
        rid: u32,
        slot_idx: usize,
        single_ctx: bool,
    ) -> Option<Local<'s, v8::ObjectTemplate>> {
        let slot = self.owner_idx[slot_idx];
        (slot != 0 && self.matches_ctx(scope, root_nid, rid, single_ctx))
            .then(|| Local::new(scope, &self.owners[(slot - 1) as usize]))
    }
}
