//! Pure-Rust `CustomElementRegistry` backing store (`CeRegistryStore`) owned by
//! [`crate::realm_state::WebidlRealmState`].
//!
//! Replaces per-registry JS `Map`s (`_registry`, `_byCtor`, `_whenDefinedResolvers`,
//! `_extendsByCtor`, `_defining`) on all hot paths and captures lifecycle callbacks
//! (`connectedCallback`, `disconnectedCallback`, `connectedMoveCallback`,
//! `adoptedCallback`, `attributeChangedCallback`, `observedAttributes`,
//! `disabledFeatures`, `formAssociated`) ONCE at `customElements.define()` time
//! per HTML §4.13.4 step 14.
//!
//! GC & leak invariants:
//! - Child iframe registries are synchronously purged in `iframe_context.rs`
//!   (`dispose_for_win_depth` + `dispose_id`), immediately dropping every
//!   `v8::Global` belonging to a disposed child `v8::Context`.
//! - Standalone scoped `new CustomElementRegistry()` instances are tracked via
//!   `v8::Weak::with_guaranteed_finalizer` and reclaimed in `drain_gc()`.
//! - `WebidlRealmState::clear_common()` calls `CeRegistryStore::clear()` BEFORE
//!   V8 Isolate teardown so no `v8::Global` or `v8::Weak` outlives its Isolate.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::rc::Rc;

use v8::Local;

use crate::dom_core::DomCore;
use crate::dom_wrapper::{with_fast_realm, with_fast_realm_mut};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{as_fn, as_map, as_obj, istr, prop_obj};
use crate::webidl::fetch::blob_form::v8_str;
use crate::webidl::html::htmlelem_core::def_own_hidden;

const PRIV_CE_RID_BYTES: &[u8] = b"diting#ceRid";

#[allow(dead_code)] // Captured per HTML §4.13.4 step 14; consumed by attachInternals follow-up.
pub(crate) const CE_DISABLED_INTERNALS: u8 = 1 << 0;
pub(crate) const CE_DISABLED_SHADOW: u8 = 1 << 1;

/// Lightweight non-cryptographic FxHasher for internal CE tables (zero extra deps).
#[derive(Default)]
pub(crate) struct CeFxHasher(u64);

impl CeFxHasher {
    const K: u64 = 0x517cc1b727220a95;

    #[inline(always)]
    fn add_word(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for CeFxHasher {
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let w = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
            self.add_word(w);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let w = u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as u64;
            self.add_word(w);
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let w = u16::from_ne_bytes(bytes[..2].try_into().unwrap()) as u64;
            self.add_word(w);
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add_word(b as u64);
        }
    }

    #[inline(always)]
    fn write_u32(&mut self, i: u32) {
        self.add_word(i as u64);
    }

    #[inline(always)]
    fn write_i32(&mut self, i: i32) {
        self.add_word(i as u32 as u64);
    }

    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub(crate) type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<CeFxHasher>>;
pub(crate) type FxSet<K> = HashSet<K, BuildHasherDefault<CeFxHasher>>;

/// Custom-element definition captured ONCE at `customElements.define()` time
/// per HTML §4.13.4 step 14.
pub(crate) struct CeDef {
    pub(crate) def_id: u32,
    pub(crate) name: Box<str>,
    pub(crate) ctor: v8::Global<v8::Function>,
    pub(crate) proto: v8::Global<v8::Object>,
    pub(crate) connected_cb: Option<v8::Global<v8::Function>>,
    pub(crate) disconnected_cb: Option<v8::Global<v8::Function>>,
    #[allow(dead_code)] // Captured per HTML §4.13.4 step 14; wired by moveBefore follow-up.
    pub(crate) connected_move_cb: Option<v8::Global<v8::Function>>,
    #[allow(dead_code)] // Captured per HTML §4.13.4 step 14; wired by adoptNode follow-up.
    pub(crate) adopted_cb: Option<v8::Global<v8::Function>>,
    pub(crate) attr_changed_cb: Option<v8::Global<v8::Function>>,
    pub(crate) observed_attrs: FxSet<Box<str>>,
    pub(crate) extends: Option<Box<str>>,
    pub(crate) form_associated: bool,
    pub(crate) disabled_features: u8,
}

/// Pure-Rust backing state for a single `CustomElementRegistry` instance.
pub(crate) struct CeRegistryData {
    pub(crate) rid: u32,
    pub(crate) by_name: FxMap<Box<str>, Rc<CeDef>>,
    pub(crate) by_def_id: Vec<Rc<CeDef>>,
    pub(crate) by_ctor: Vec<(v8::Global<v8::Function>, Box<str>)>,
    pub(crate) when_defined: FxMap<Box<str>, Vec<v8::Global<v8::Function>>>,
    pub(crate) defining: bool,
    pub(crate) has_extends: bool,
    /// Owning child iframe `ctx_id` (from `IframeContextRegistry`), or `0` for
    /// main-window / standalone scoped registries.
    pub(crate) owner_iframe_ctx_id: u32,
    /// Weak handle to the JS `CustomElementRegistry` object; schedules cleanup
    /// into `dead_rids` when a standalone scoped registry is GC'd.
    pub(crate) weak_reg: Option<v8::Weak<v8::Object>>,
    /// Strong handle kept ONLY while at least one DOM node in `DomCore::ce_node_reg`
    /// is explicitly bound to this scoped registry via `ce_bind`, ensuring
    /// `el.customElementRegistry` stays alive even if JS drops its direct ref.
    pub(crate) strong_bound_reg: Option<v8::Global<v8::Object>>,
}

impl CeRegistryData {
    fn new(rid: u32, weak_reg: Option<v8::Weak<v8::Object>>, owner_iframe_ctx_id: u32) -> Self {
        Self {
            rid,
            by_name: FxMap::default(),
            by_def_id: Vec::new(),
            by_ctor: Vec::new(),
            when_defined: FxMap::default(),
            defining: false,
            has_extends: false,
            owner_iframe_ctx_id,
            weak_reg,
            strong_bound_reg: None,
        }
    }

    #[inline]
    pub(crate) fn def_by_id(&self, def_id: u32) -> Option<&Rc<CeDef>> {
        self.by_def_id.get(def_id as usize)
    }

    fn find_by_ctor_val(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        cls_v: Local<'_, v8::Value>,
    ) -> Option<&Rc<CeDef>> {
        for (ctor_g, name) in &self.by_ctor {
            if Local::new(scope, ctor_g).strict_equals(cls_v) {
                return self.by_name.get(name.as_ref());
            }
        }
        None
    }

    fn find_by_proto(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        proto_v: Local<'_, v8::Value>,
    ) -> Option<&Rc<CeDef>> {
        self.by_def_id
            .iter()
            .find(|def| Local::new(scope, &def.proto).strict_equals(proto_v))
    }
}

/// Realm-wide table of all live `CustomElementRegistry` instances and per-node
/// `(rid, def_id)` upgrade bindings.
pub(crate) struct CeRegistryStore {
    pub(crate) registries: FxMap<u32, CeRegistryData>,
    /// Upgraded DOM `nid` -> `(rid, def_id)` for O(1) lifecycle callback lookup
    /// with zero `DomTree` borrow and zero JS `LookupIterator`.
    pub(crate) node_defs: FxMap<i32, (u32, u32)>,
    /// GC-collected standalone scoped registry IDs pushed by V8 weak finalizers.
    pub(crate) dead_rids: Rc<RefCell<Vec<u32>>>,
    /// Cached `v8::Private` key for `diting#ceRid` (cleared before Isolate drop).
    priv_ce_rid: Option<v8::Global<v8::Private>>,
    has_any_defs: bool,
    has_any_extends: bool,
}

impl Default for CeRegistryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CeRegistryStore {
    pub(crate) fn new() -> Self {
        Self {
            registries: FxMap::default(),
            node_defs: FxMap::default(),
            dead_rids: Rc::new(RefCell::new(Vec::new())),
            priv_ce_rid: None,
            has_any_defs: false,
            has_any_extends: false,
        }
    }

    #[inline]
    pub(crate) fn has_any_defs(&self) -> bool {
        self.has_any_defs
    }

    #[inline]
    pub(crate) fn has_any_extends(&self) -> bool {
        self.has_any_extends
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn registry_count(&self) -> usize {
        self.registries.len()
    }

    #[inline]
    #[allow(dead_code)]
    pub(crate) fn total_def_count(&self) -> usize {
        self.registries.values().map(|r| r.by_name.len()).sum()
    }

    fn refresh_flags(&mut self) {
        self.has_any_defs = self.registries.values().any(|r| !r.by_name.is_empty());
        self.has_any_extends = self.registries.values().any(|r| r.has_extends);
    }

    fn remove_rids_inner(&mut self, dead: &[u32], dom_core: Option<&DomCore>) {
        if dead.is_empty() {
            return;
        }
        let mut removed_any = false;
        for &rid in dead {
            if self.registries.remove(&rid).is_some() {
                removed_any = true;
            }
        }
        if removed_any {
            self.node_defs.retain(|_, (r, _)| !dead.contains(r));
            self.refresh_flags();
        }
        if let Some(core) = dom_core {
            {
                let mut obs = core.ce_observed.borrow_mut();
                for &rid in dead {
                    obs.remove(&rid);
                }
            }
            {
                let mut cs = core.ce_state.borrow_mut();
                if !cs.is_empty() {
                    cs.retain(|_, st| !dead.contains(&st.registry));
                }
                core.has_ce.set(!cs.is_empty());
            }
            {
                let mut nr = core.ce_node_reg.borrow_mut();
                if !nr.is_empty() {
                    nr.retain(|_, r| !dead.contains(r));
                }
            }
        }
    }

    /// Reclaim GC-collected scoped registries and prune stale `node_defs`
    /// entries for freed `DomTree` nodes.
    pub(crate) fn drain_gc(&mut self, dom_core: &DomCore, dom_tree: Option<&diting_dom::DomTree>) {
        let dead: Vec<u32> = self
            .dead_rids
            .try_borrow_mut()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default();
        if !dead.is_empty() {
            self.remove_rids_inner(&dead, Some(dom_core));
        }
        // Release `strong_bound_reg` for any registry that no longer has live
        // explicit node bindings in `DomCore::ce_node_reg`.
        let any_strong = self
            .registries
            .values()
            .any(|r| r.strong_bound_reg.is_some());
        if any_strong {
            let nr = dom_core.ce_node_reg.borrow();
            for reg in self.registries.values_mut() {
                if reg.strong_bound_reg.is_some() && !nr.values().any(|&r| r == reg.rid) {
                    reg.strong_bound_reg = None;
                }
            }
        }
        // Bound `node_defs` growth on long-lived pages once detached nodes are freed.
        if self.node_defs.len() > 256
            && let Some(dom) = dom_tree
        {
            self.node_defs.retain(|&nid, _| {
                nid >= 0 && dom.get_node(diting_dom::NodeId::new(nid as u32)).is_some()
            });
        }
    }

    /// Drop every V8 handle (`Global` / `Weak` / `Private`) BEFORE V8 Isolate teardown.
    pub(crate) fn clear(&mut self) {
        self.registries.clear();
        self.node_defs.clear();
        if let Ok(mut dead) = self.dead_rids.try_borrow_mut() {
            dead.clear();
        }
        self.priv_ce_rid = None;
        self.has_any_defs = false;
        self.has_any_extends = false;
    }
}

/// Result of looking up a lifecycle callback (`connectedCallback` /
/// `disconnectedCallback`) in [`CeRegistryStore`].
pub(crate) enum CeCallbackLookup<'s> {
    /// Element belongs to a defined `CeDef`; `None` means the callback was
    /// `undefined` at `define()` time (must NOT fall back to dynamic lookup).
    Defined(Option<Local<'s, v8::Function>>),
    /// Element has no `CeDef` recorded in `CeRegistryStore`.
    UnknownDef,
}

/// Result of looking up `attributeChangedCallback` for `(el, attr_local)` in
/// [`CeRegistryStore`].
pub(crate) enum CeAttrCallbackLookup<'s> {
    /// Element is not upgraded, attribute is not observed, or callback absent.
    Skip,
    /// Invoke this define-time captured `attributeChangedCallback`.
    Call(Local<'s, v8::Function>),
    /// No `CeDef` recorded in `CeRegistryStore` (caller may run standalone fallback).
    UnknownDef,
}

#[inline]
fn priv_ce_rid_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    if let Some(Some(pk)) = with_fast_realm_mut(scope, |scope, st| {
        st.ce_registries
            .borrow()
            .priv_ce_rid
            .as_ref()
            .map(|g| Local::new(scope, g))
    }) {
        return pk;
    }
    let k = istr(scope, PRIV_CE_RID_BYTES);
    let pk = v8::Private::for_api(scope, Some(k));
    let _ = with_fast_realm_mut(scope, |scope, st| {
        st.ce_registries.borrow_mut().priv_ce_rid = Some(v8::Global::new(scope, pk));
    });
    pk
}

/// Return the live `rid` stored on `reg` if it is already registered in this
/// realm's [`CeRegistryStore`]. Safely ignores stale snapshot-baked IDs.
#[inline]
pub(crate) fn ce_registry_id_existing(
    scope: &mut v8::PinScope<'_, '_>,
    reg: Local<'_, v8::Object>,
) -> Option<u32> {
    let pk = priv_ce_rid_key(scope);
    let val = reg.get_private(scope, pk)?;
    let rid = val.int32_value(scope).filter(|&v| v > 0)? as u32;
    let alive = with_fast_realm(scope, |st| {
        st.ce_registries.borrow().registries.contains_key(&rid)
    })
    .unwrap_or(false);
    alive.then_some(rid)
}

/// Return `reg`'s `rid`, allocating one via `DomCore::ce_registry_alloc()` and
/// registering a weak-finalized `CeRegistryData` entry on first use.
pub(crate) fn ensure_ce_registry_id(
    scope: &mut v8::PinScope<'_, '_>,
    reg: Local<'_, v8::Object>,
) -> u32 {
    if let Some(rid) = ce_registry_id_existing(scope, reg) {
        return rid;
    }
    let rid = with_fast_realm(scope, |st| st.dom_core.borrow().ce_registry_alloc()).unwrap_or(0);
    if rid == 0 {
        return 0;
    }
    let pk = priv_ce_rid_key(scope);
    let rv = v8::Integer::new_from_unsigned(scope, rid);
    let _ = reg.set_private(scope, pk, rv.into());
    // Cold-path compat hidden property for external readers (`iframe_win_native`,
    // `iframe_cleanup_extra`) outside Track 22B's file ownership.
    def_own_hidden(scope, reg, "_ceRid", rv.into());
    let owner_ctx_id = infer_reg_iframe_ctx_id(scope, reg);
    let _ = with_fast_realm_mut(scope, |scope, st| {
        let mut store = st.ce_registries.borrow_mut();
        let dead_rids = Rc::clone(&store.dead_rids);
        let weak = v8::Weak::with_guaranteed_finalizer(
            scope,
            reg,
            Box::new(move || {
                diting_runtime::op_reg::guard_v8_boundary((), || {
                    if let Ok(mut q) = dead_rids.try_borrow_mut() {
                        q.push(rid);
                    }
                });
            }),
        );
        store
            .registries
            .insert(rid, CeRegistryData::new(rid, Some(weak), owner_ctx_id));
    });
    rid
}

fn infer_reg_iframe_ctx_id(scope: &mut v8::PinScope<'_, '_>, reg: Local<'_, v8::Object>) -> u32 {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return 0;
    }
    // 1. If `reg._ownerDoc` belongs to an iframe, resolve its `_iframeWin`'s `ctx_id`.
    if let Some(od) = prop_obj(scope, reg, "_ownerDoc")
        && let Some(win) = prop_obj(scope, od, "_iframeWin")
        && let Some(cid) = crate::webidl::iframe::iframe_context::ctx_id_of_win(scope, win)
    {
        return cid;
    }
    // 2. If created inside a child iframe `v8::Context`, attribute it to that context
    //    unless it is the top-level main `window.customElements`.
    let cur_ctx = scope.get_current_context();
    if let Some(cid) = crate::webidl::iframe::iframe_context::ctx_id_for_context(scope, cur_ctx) {
        let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        let is_main =
            prop_obj(scope, top_g, "customElements").is_some_and(|mc| mc.strict_equals(reg.into()));
        if !is_main {
            return cid;
        }
    }
    0
}

pub(crate) fn resolve_owner_iframe_ctx_id(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    reg: Local<'_, v8::Object>,
    cls_fn: Local<'_, v8::Function>,
) -> u32 {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return 0;
    }
    let cid = infer_reg_iframe_ctx_id(scope, reg);
    if cid != 0 {
        return cid;
    }
    let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let is_main = prop_obj(scope, top_g, "customElements")
        .or_else(|| prop_obj(scope, global, "customElements"))
        .is_some_and(|mc| mc.strict_equals(reg.into()));
    if is_main {
        return 0;
    }
    if let Some(cls_ctx) = cls_fn.get_creation_context(scope)
        && let Some(cid) = crate::webidl::iframe::iframe_context::ctx_id_for_context(scope, cls_ctx)
    {
        return cid;
    }
    0
}

#[inline]
pub(crate) fn ce_store_has_any_defs(scope: &v8::PinScope<'_, '_>) -> bool {
    with_fast_realm(scope, |st| st.ce_registries.borrow().has_any_defs()).unwrap_or(false)
}

#[inline]
pub(crate) fn ce_store_has_any_extends(scope: &v8::PinScope<'_, '_>) -> bool {
    with_fast_realm(scope, |st| st.ce_registries.borrow().has_any_extends()).unwrap_or(false)
}

#[inline]
pub(crate) fn ce_registry_has_defs(
    scope: &mut v8::PinScope<'_, '_>,
    reg: Local<'_, v8::Object>,
) -> bool {
    if !ce_store_has_any_defs(scope) {
        return false;
    }
    let Some(rid) = ce_registry_id_existing(scope, reg) else {
        return false;
    };
    with_fast_realm(scope, |st| {
        st.ce_registries
            .borrow()
            .registries
            .get(&rid)
            .is_some_and(|r| !r.by_name.is_empty())
    })
    .unwrap_or(false)
}

#[inline]
pub(crate) fn ce_registry_has_extends(
    scope: &mut v8::PinScope<'_, '_>,
    reg: Local<'_, v8::Object>,
) -> bool {
    if !ce_store_has_any_extends(scope) {
        return false;
    }
    let Some(rid) = ce_registry_id_existing(scope, reg) else {
        return false;
    };
    with_fast_realm(scope, |st| {
        st.ce_registries
            .borrow()
            .registries
            .get(&rid)
            .is_some_and(|r| r.has_extends)
    })
    .unwrap_or(false)
}

#[inline]
pub(crate) fn ce_is_defining(scope: &v8::PinScope<'_, '_>, rid: u32) -> bool {
    with_fast_realm(scope, |st| {
        st.ce_registries
            .borrow()
            .registries
            .get(&rid)
            .is_some_and(|r| r.defining)
    })
    .unwrap_or(false)
}

#[inline]
pub(crate) fn ce_set_defining(scope: &v8::PinScope<'_, '_>, rid: u32, defining: bool) {
    let _ = with_fast_realm(scope, |st| {
        if let Some(r) = st.ce_registries.borrow_mut().registries.get_mut(&rid) {
            r.defining = defining;
        }
    });
}

#[inline]
pub(crate) fn ce_has_name(scope: &v8::PinScope<'_, '_>, rid: u32, name: &str) -> bool {
    with_fast_realm(scope, |st| {
        st.ce_registries
            .borrow()
            .registries
            .get(&rid)
            .is_some_and(|r| r.by_name.contains_key(name))
    })
    .unwrap_or(false)
}

pub(crate) fn ce_has_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    rid: u32,
    cls_v: Local<'_, v8::Value>,
) -> bool {
    with_fast_realm_mut(scope, |scope, st| {
        st.ce_registries
            .borrow()
            .registries
            .get(&rid)
            .is_some_and(|r| r.find_by_ctor_val(scope, cls_v).is_some())
    })
    .unwrap_or(false)
}

#[inline]
pub(crate) fn ce_get_ctor_local<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rid: u32,
    name: &str,
) -> Option<Local<'s, v8::Function>> {
    with_fast_realm_mut(scope, |scope, st| {
        let store = st.ce_registries.borrow();
        let def = store.registries.get(&rid)?.by_name.get(name)?;
        Some(Local::new(scope, &def.ctor))
    })
    .flatten()
}

pub(crate) fn ce_get_name_by_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    rid: u32,
    cls_v: Local<'_, v8::Value>,
) -> Option<Box<str>> {
    with_fast_realm_mut(scope, |scope, st| {
        let store = st.ce_registries.borrow();
        let reg = store.registries.get(&rid)?;
        reg.find_by_ctor_val(scope, cls_v).map(|d| d.name.clone())
    })
    .flatten()
}

#[allow(dead_code)]
pub(crate) fn ce_get_ctor_and_extends(
    scope: &mut v8::PinScope<'_, '_>,
    rid: u32,
    cls_v: Local<'_, v8::Value>,
) -> Option<(Box<str>, Option<Box<str>>)> {
    with_fast_realm_mut(scope, |scope, st| {
        let store = st.ce_registries.borrow();
        let reg = store.registries.get(&rid)?;
        reg.find_by_ctor_val(scope, cls_v)
            .map(|d| (d.name.clone(), d.extends.clone()))
    })
    .flatten()
}

#[inline]
pub(crate) fn ce_get_def_by_name(
    scope: &v8::PinScope<'_, '_>,
    rid: u32,
    name: &str,
) -> Option<Rc<CeDef>> {
    with_fast_realm(scope, |st| {
        st.ce_registries
            .borrow()
            .registries
            .get(&rid)?
            .by_name
            .get(name)
            .cloned()
    })
    .flatten()
}

pub(crate) fn ce_get_def_by_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    rid: u32,
    cls_v: Local<'_, v8::Value>,
) -> Option<Rc<CeDef>> {
    with_fast_realm_mut(scope, |scope, st| {
        let store = st.ce_registries.borrow();
        let reg = store.registries.get(&rid)?;
        reg.find_by_ctor_val(scope, cls_v).cloned()
    })
    .flatten()
}

/// Capture all HTML §4.13.4 step 14 properties (`prototype`, lifecycle
/// callbacks, `observedAttributes`, `disabledFeatures`, `formAssociated`)
/// ONCE at `customElements.define()` time in exact spec order.
pub(crate) fn capture_ce_def(
    scope: &mut v8::PinScope<'_, '_>,
    cls_fn: Local<'_, v8::Function>,
    name: &str,
    extends: Option<Box<str>>,
) -> Option<(CeDef, Vec<String>)> {
    let cls_obj: Local<v8::Object> = cls_fn.into();
    // Step 14.1–14.2: prototype (must be Object)
    let pk = istr(scope, b"prototype");
    let proto_v = cls_obj.get(scope, pk.into())?;
    let Some(proto) = as_obj(proto_v) else {
        throw_type_error(
            scope,
            "Failed to execute 'define' on 'CustomElementRegistry': The \"prototype\" property of the provided constructor is not an object.",
        );
        return None;
    };

    // Step 14.3–14.4: lifecycle callbacks in exact HTML §4.13.4 order.
    let read_cb = |sc: &mut v8::PinScope<'_, '_>,
                   cb_bytes: &[u8],
                   cb_name: &str|
     -> Option<Option<v8::Global<v8::Function>>> {
        let k = istr(sc, cb_bytes);
        let v = proto.get(sc, k.into())?;
        if v.is_undefined() {
            return Some(None);
        }
        let Some(f) = as_fn(v) else {
            throw_type_error(
                sc,
                &format!(
                    "Failed to execute 'define' on 'CustomElementRegistry': The \"{cb_name}\" property of the provided constructor's prototype is not a function."
                ),
            );
            return None;
        };
        Some(Some(v8::Global::new(sc, f)))
    };

    let connected_cb = read_cb(scope, b"connectedCallback", "connectedCallback")?;
    let disconnected_cb = read_cb(scope, b"disconnectedCallback", "disconnectedCallback")?;
    let connected_move_cb = read_cb(scope, b"connectedMoveCallback", "connectedMoveCallback")?;
    let adopted_cb = read_cb(scope, b"adoptedCallback", "adoptedCallback")?;
    let attr_changed_cb = read_cb(
        scope,
        b"attributeChangedCallback",
        "attributeChangedCallback",
    )?;

    // Step 14.5: observedAttributes (read ONLY when attributeChangedCallback != undefined)
    let mut observed_attrs: FxSet<Box<str>> = FxSet::default();
    let mut obs_vec: Vec<String> = Vec::new();
    if attr_changed_cb.is_some() {
        let oak = istr(scope, b"observedAttributes");
        let oa = cls_obj.get(scope, oak.into())?;
        if !oa.is_undefined() {
            let items = crate::webidl::fetch::blob_form::collect_iterable(scope, oa)?;
            obs_vec.reserve(items.len());
            observed_attrs.reserve(items.len());
            for item in items {
                let s = item.to_string(scope)?;
                let rs = s.to_rust_string_lossy(scope);
                observed_attrs.insert(rs.clone().into_boxed_str());
                obs_vec.push(rs);
            }
        }
    }

    // Step 14.6: disabledFeatures
    let mut disabled_features: u8 = 0;
    let dfk = istr(scope, b"disabledFeatures");
    let df = cls_obj.get(scope, dfk.into())?;
    if !df.is_undefined() {
        let items = crate::webidl::fetch::blob_form::collect_iterable(scope, df)?;
        for item in items {
            let s = item.to_string(scope)?.to_rust_string_lossy(scope);
            match s.as_str() {
                "internals" => disabled_features |= CE_DISABLED_INTERNALS,
                "shadow" => disabled_features |= CE_DISABLED_SHADOW,
                _ => {}
            }
        }
    }

    // Step 14.7: formAssociated
    let fak = istr(scope, b"formAssociated");
    let fa = cls_obj.get(scope, fak.into())?;
    let form_associated = fa.boolean_value(scope);

    let def = CeDef {
        def_id: 0,
        name: name.to_string().into_boxed_str(),
        ctor: v8::Global::new(scope, cls_fn),
        proto: v8::Global::new(scope, proto),
        connected_cb,
        disconnected_cb,
        connected_move_cb,
        adopted_cb,
        attr_changed_cb,
        observed_attrs,
        extends,
        form_associated,
        disabled_features,
    };
    Some((def, obs_vec))
}

pub(crate) fn ce_insert_def(
    scope: &mut v8::PinScope<'_, '_>,
    rid: u32,
    mut def: CeDef,
    owner_iframe_ctx_id: u32,
) -> Option<Rc<CeDef>> {
    with_fast_realm_mut(scope, |scope, st| {
        let mut store = st.ce_registries.borrow_mut();
        let reg = store.registries.get_mut(&rid)?;
        if owner_iframe_ctx_id != 0 && reg.owner_iframe_ctx_id == 0 {
            reg.owner_iframe_ctx_id = owner_iframe_ctx_id;
        }
        let def_id = reg.by_def_id.len() as u32;
        def.def_id = def_id;
        let name_box = def.name.clone();
        let ctor_clone = v8::Global::new(scope, Local::new(scope, &def.ctor));
        let has_ext = def.extends.is_some();
        let rc = Rc::new(def);
        reg.by_def_id.push(Rc::clone(&rc));
        reg.by_name.insert(name_box.clone(), Rc::clone(&rc));
        reg.by_ctor.push((ctor_clone, name_box));
        if has_ext {
            reg.has_extends = true;
            store.has_any_extends = true;
        }
        store.has_any_defs = true;
        Some(rc)
    })
    .flatten()
}

fn get_or_init_compat_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    reg: Local<'_, v8::Object>,
    key: &str,
    key_b: &[u8],
) -> Local<'s, v8::Map> {
    let k = istr(scope, key_b);
    if let Some(m) = reg.get(scope, k.into()).and_then(as_map) {
        return m;
    }
    let m = v8::Map::new(scope);
    def_own_hidden(scope, reg, key, m.into());
    m
}

/// Populate cold-path hidden JS compat maps (`_registry`, `_byCtor`, and
/// `_extendsByCtor` when `extends` is present) ONLY during `define()` so
/// unowned external readers (`htmlelem_core`, `iframe_win_native`,
/// `domcore_elem_ext`, `domcore_move_before`, `iframe_cleanup_extra`) keep
/// working with zero hot-path overhead in `custom_elements*`.
pub(crate) fn sync_compat_js_maps_on_define(
    scope: &mut v8::PinScope<'_, '_>,
    reg: Local<'_, v8::Object>,
    name_v: Local<'_, v8::Value>,
    cls_v: Local<'_, v8::Value>,
    extends: Option<&str>,
) {
    let m_reg = get_or_init_compat_map(scope, reg, "_registry", b"_registry");
    let _ = m_reg.set(scope, name_v, cls_v);
    let m_ctor = get_or_init_compat_map(scope, reg, "_byCtor", b"_byCtor");
    let _ = m_ctor.set(scope, cls_v, name_v);
    if let Some(ext) = extends {
        let m_ext = get_or_init_compat_map(scope, reg, "_extendsByCtor", b"_extendsByCtor");
        let ext_s = v8_str(scope, ext);
        let _ = m_ext.set(scope, cls_v, ext_s.into());
    }
}

pub(crate) fn ce_push_when_defined(
    scope: &mut v8::PinScope<'_, '_>,
    rid: u32,
    name: &str,
    resolve_fn: Local<'_, v8::Function>,
) {
    let _ = with_fast_realm_mut(scope, |scope, st| {
        let mut store = st.ce_registries.borrow_mut();
        if let Some(reg) = store.registries.get_mut(&rid) {
            let g = v8::Global::new(scope, resolve_fn);
            reg.when_defined
                .entry(name.to_string().into_boxed_str())
                .or_default()
                .push(g);
        }
    });
}

pub(crate) fn ce_take_when_defined<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rid: u32,
    name: &str,
) -> Vec<Local<'s, v8::Function>> {
    with_fast_realm_mut(scope, |scope, st| {
        let mut store = st.ce_registries.borrow_mut();
        let Some(reg) = store.registries.get_mut(&rid) else {
            return Vec::new();
        };
        let Some(list) = reg.when_defined.remove(name) else {
            return Vec::new();
        };
        list.into_iter().map(|g| Local::new(scope, &g)).collect()
    })
    .unwrap_or_default()
}

#[inline]
pub(crate) fn ce_bind_node_def(scope: &v8::PinScope<'_, '_>, nid: i32, rid: u32, def_id: u32) {
    if nid < 0 || rid == 0 {
        return;
    }
    let _ = with_fast_realm(scope, |st| {
        st.ce_registries
            .borrow_mut()
            .node_defs
            .insert(nid, (rid, def_id));
    });
}

#[inline]
pub(crate) fn ce_unbind_node_def(scope: &v8::PinScope<'_, '_>, nid: i32) {
    if nid < 0 {
        return;
    }
    let _ = with_fast_realm(scope, |st| {
        st.ce_registries.borrow_mut().node_defs.remove(&nid);
    });
}

/// Bind `node_defs[nid]` for an upgraded element constructed outside
/// `upgrade_element_with_def` (e.g. `new MyEl()` via `htmlelem_core` or
/// `iframe_win_native`).
pub(crate) fn ce_bind_node_def_auto(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    rid: u32,
    el_opt: Option<Local<'_, v8::Object>>,
) {
    if nid < 0 || rid == 0 {
        return;
    }
    let found = with_fast_realm(scope, |st| {
        let mut store = st.ce_registries.borrow_mut();
        let def_id = {
            let reg = store.registries.get(&rid)?;
            let dom_g = st.dom_tree.borrow();
            let dom = dom_g.as_ref()?;
            dom.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                if let diting_dom::NodeData::Element { name, attrs, .. } = &n.data {
                    if let Some(d) = reg.by_name.get(name.local.as_str()) {
                        return Some(d.def_id);
                    }
                    if reg.has_extends
                        && let Some(is_val) = attrs.iter().find(|a| a.name.local.as_str() == "is")
                        && let Some(d) = reg.by_name.get(is_val.value.as_str())
                    {
                        return Some(d.def_id);
                    }
                }
                None
            })
            .flatten()?
        };
        store.node_defs.insert(nid, (rid, def_id));
        Some(())
    })
    .flatten();
    if found.is_some() {
        return;
    }
    // Fallback for customized built-ins constructed via `new MyDiv()` before `is` attr exists:
    if let Some(el) = el_opt {
        let proto_opt = el.get_prototype(scope);
        if let Some(proto_v) = proto_opt {
            let _ = with_fast_realm_mut(scope, |scope, st| {
                let mut store = st.ce_registries.borrow_mut();
                let def_id_opt = store
                    .registries
                    .get(&rid)
                    .and_then(|reg| reg.find_by_proto(scope, proto_v))
                    .map(|d| d.def_id);
                if let Some(def_id) = def_id_opt {
                    store.node_defs.insert(nid, (rid, def_id));
                }
            });
        }
    }
}

pub(crate) fn ce_mark_reg_bound_strong(
    scope: &mut v8::PinScope<'_, '_>,
    rid: u32,
    reg_obj: Local<'_, v8::Object>,
) {
    let _ = with_fast_realm_mut(scope, |scope, st| {
        let mut store = st.ce_registries.borrow_mut();
        if let Some(reg) = store.registries.get_mut(&rid)
            && reg.strong_bound_reg.is_none()
        {
            reg.strong_bound_reg = Some(v8::Global::new(scope, reg_obj));
        }
    });
}

#[inline]
pub(crate) fn ce_get_reg_local<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rid: u32,
) -> Option<Local<'s, v8::Object>> {
    with_fast_realm_mut(scope, |scope, st| {
        let store = st.ce_registries.borrow();
        let reg = store.registries.get(&rid)?;
        if let Some(g) = &reg.strong_bound_reg {
            return Some(Local::new(scope, g));
        }
        reg.weak_reg.as_ref().and_then(|w| w.to_local(scope))
    })
    .flatten()
}

fn resolve_node_def_in_realm(
    st: &crate::realm_state::WebidlRealmState,
    nid: i32,
) -> Option<(u32, u32)> {
    let store_ref = st.ce_registries.borrow();
    if let Some(&pair) = store_ref.node_defs.get(&nid) {
        return Some(pair);
    }
    drop(store_ref);
    let (up, _, rid) = st.dom_core.borrow().ce_query(nid);
    if !up || rid == 0 {
        return None;
    }
    let mut store = st.ce_registries.borrow_mut();
    let def_id = {
        let reg = store.registries.get(&rid)?;
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        dom.with_node(diting_dom::NodeId::new(nid as u32), |n| {
            if let diting_dom::NodeData::Element { name, attrs, .. } = &n.data {
                if let Some(d) = reg.by_name.get(name.local.as_str()) {
                    return Some(d.def_id);
                }
                if reg.has_extends
                    && let Some(is_val) = attrs.iter().find(|a| a.name.local.as_str() == "is")
                    && let Some(d) = reg.by_name.get(is_val.value.as_str())
                {
                    return Some(d.def_id);
                }
            }
            None
        })
        .flatten()?
    };
    store.node_defs.insert(nid, (rid, def_id));
    Some((rid, def_id))
}

/// Zero-alloc lookup of an HTML element's un-upgraded `CeDef` in registry `rid`
/// directly from `DomTree`'s `&str` local name (zero V8 String / heap String).
#[inline]
pub(crate) fn ce_lookup_upgrade_def_for_nid(
    scope: &v8::PinScope<'_, '_>,
    rid: u32,
    nid: i32,
    known_fresh: bool,
) -> Option<Rc<CeDef>> {
    if nid < 0 || rid == 0 {
        return None;
    }
    with_fast_realm(scope, |st| {
        if !known_fresh && st.dom_core.borrow().ce_query(nid).0 {
            return None;
        }
        let store = st.ce_registries.borrow();
        let reg = store.registries.get(&rid)?;
        if reg.by_name.is_empty() {
            return None;
        }
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        dom.with_node(diting_dom::NodeId::new(nid as u32), |n| {
            if let diting_dom::NodeData::Element { name, .. } = &n.data
                && name.ns == diting_dom::diting_html5ever::ns!(html)
            {
                reg.by_name.get(name.local.as_str()).cloned()
            } else {
                None
            }
        })
        .flatten()
    })
    .flatten()
}

/// Single-borrow `fire_disconnected_nid` outcome.
pub(crate) enum CeDisconnectStep<'s> {
    NotConnected,
    DisconnectedNoCb,
    DisconnectedCall(Local<'s, v8::Function>),
    DisconnectedUnknownDef,
}

/// Atomically clear `connected` on `nid` in `DomCore` and look up its define-time
/// captured `disconnectedCallback` in one realm borrow.
#[inline]
pub(crate) fn ce_mark_disconnected_and_lookup_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
) -> CeDisconnectStep<'s> {
    if nid < 0 {
        return CeDisconnectStep::NotConnected;
    }
    with_fast_realm_mut(scope, |scope, st| {
        let core = st.dom_core.borrow();
        let (up, conn, _) = core.ce_query(nid);
        if !conn {
            return CeDisconnectStep::NotConnected;
        }
        {
            let dom_g = st.dom_tree.borrow();
            let Some(dom) = dom_g.as_ref() else {
                return CeDisconnectStep::NotConnected;
            };
            core.ce_mark(dom, nid, up, false, None);
        }
        drop(core);
        let Some((rid, def_id)) = resolve_node_def_in_realm(st, nid) else {
            return CeDisconnectStep::DisconnectedUnknownDef;
        };
        let store = st.ce_registries.borrow();
        let Some(def) = store.registries.get(&rid).and_then(|r| r.def_by_id(def_id)) else {
            return CeDisconnectStep::DisconnectedUnknownDef;
        };
        match &def.disconnected_cb {
            Some(cb_g) => CeDisconnectStep::DisconnectedCall(Local::new(scope, cb_g)),
            None => CeDisconnectStep::DisconnectedNoCb,
        }
    })
    .unwrap_or(CeDisconnectStep::NotConnected)
}

/// Lookup `CeDef` constructor by V8 `name_v` with stack-buffered ASCII fast path.
#[inline]
pub(crate) fn ce_get_ctor_by_v8_name<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rid: u32,
    name_v: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Function>> {
    if let Ok(ns) = Local::<v8::String>::try_from(name_v) {
        let mut buf = [0u8; 64];
        if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, ns, &mut buf) {
            return ce_get_ctor_local(scope, rid, ascii);
        }
    }
    let name_s = name_v.to_string(scope)?.to_rust_string_lossy(scope);
    ce_get_ctor_local(scope, rid, &name_s)
}

fn lookup_node_lifecycle_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
    el_opt: Option<Local<'_, v8::Object>>,
    pick: fn(&CeDef) -> &Option<v8::Global<v8::Function>>,
) -> CeCallbackLookup<'s> {
    if nid < 0 {
        return CeCallbackLookup::UnknownDef;
    }
    let first = with_fast_realm_mut(scope, |scope, st| {
        let (rid, def_id) = resolve_node_def_in_realm(st, nid)?;
        let store = st.ce_registries.borrow();
        let def = store.registries.get(&rid)?.def_by_id(def_id)?;
        Some(pick(def).as_ref().map(|g| Local::new(scope, g)))
    })
    .flatten();
    if let Some(cb_opt) = first {
        return CeCallbackLookup::Defined(cb_opt);
    }
    // Fallback for customized built-ins without `is` attr: match prototype in `rid`.
    if let Some(el) = el_opt
        && let Some(proto_v) = el.get_prototype(scope)
        && let Some(cb_opt) = with_fast_realm_mut(scope, |scope, st| {
            let (up, _, rid) = st.dom_core.borrow().ce_query(nid);
            if !up || rid == 0 {
                return None;
            }
            let mut store = st.ce_registries.borrow_mut();
            let (def_id, cb_local) = {
                let reg = store.registries.get(&rid)?;
                let def = reg.find_by_proto(scope, proto_v)?;
                (def.def_id, pick(def).as_ref().map(|g| Local::new(scope, g)))
            };
            store.node_defs.insert(nid, (rid, def_id));
            Some(cb_local)
        })
        .flatten()
    {
        return CeCallbackLookup::Defined(cb_opt);
    }
    CeCallbackLookup::UnknownDef
}

#[inline]
pub(crate) fn ce_node_disabled_features(scope: &v8::PinScope<'_, '_>, nid: i32) -> u8 {
    if nid < 0 || !ce_store_has_any_defs(scope) {
        return 0;
    }
    with_fast_realm(scope, |st| {
        let store = st.ce_registries.borrow();
        let &(rid, def_id) = store.node_defs.get(&nid)?;
        store
            .registries
            .get(&rid)
            .and_then(|r| r.def_by_id(def_id))
            .map(|d| d.disabled_features)
    })
    .flatten()
    .unwrap_or(0)
}

#[inline]
pub(crate) fn ce_lookup_connected_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
    el_opt: Option<Local<'_, v8::Object>>,
) -> CeCallbackLookup<'s> {
    lookup_node_lifecycle_cb(scope, nid, el_opt, |d| &d.connected_cb)
}

#[inline]
pub(crate) fn ce_lookup_disconnected_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
    el_opt: Option<Local<'_, v8::Object>>,
) -> CeCallbackLookup<'s> {
    lookup_node_lifecycle_cb(scope, nid, el_opt, |d| &d.disconnected_cb)
}

#[inline]
pub(crate) fn ce_lookup_attr_changed_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
    local_attr: &str,
    el_opt: Option<Local<'_, v8::Object>>,
    known_upgraded: bool,
) -> CeAttrCallbackLookup<'s> {
    if nid < 0 {
        return CeAttrCallbackLookup::UnknownDef;
    }
    let first = with_fast_realm_mut(scope, |scope, st| {
        if !known_upgraded && !st.dom_core.borrow().ce_query(nid).0 {
            return CeAttrCallbackLookup::Skip;
        }
        let Some((rid, def_id)) = resolve_node_def_in_realm(st, nid) else {
            return CeAttrCallbackLookup::UnknownDef;
        };
        let store = st.ce_registries.borrow();
        let Some(def) = store.registries.get(&rid).and_then(|r| r.def_by_id(def_id)) else {
            return CeAttrCallbackLookup::UnknownDef;
        };
        if !def.observed_attrs.contains(local_attr) {
            return CeAttrCallbackLookup::Skip;
        }
        match &def.attr_changed_cb {
            Some(cb_g) => CeAttrCallbackLookup::Call(Local::new(scope, cb_g)),
            None => CeAttrCallbackLookup::Skip,
        }
    });
    match first {
        Some(CeAttrCallbackLookup::UnknownDef) => {}
        Some(other) => return other,
        None => return CeAttrCallbackLookup::UnknownDef,
    }
    if let Some(el) = el_opt
        && let Some(proto_v) = el.get_prototype(scope)
        && let Some(res) = with_fast_realm_mut(scope, |scope, st| {
            let (up, _, rid) = st.dom_core.borrow().ce_query(nid);
            if (!known_upgraded && !up) || rid == 0 {
                return CeAttrCallbackLookup::UnknownDef;
            }
            let mut store = st.ce_registries.borrow_mut();
            let found = {
                let Some(reg) = store.registries.get(&rid) else {
                    return CeAttrCallbackLookup::UnknownDef;
                };
                let Some(def) = reg.find_by_proto(scope, proto_v) else {
                    return CeAttrCallbackLookup::UnknownDef;
                };
                let cb_opt = if def.observed_attrs.contains(local_attr) {
                    def.attr_changed_cb.as_ref().map(|g| Local::new(scope, g))
                } else {
                    None
                };
                Some((def.def_id, cb_opt))
            };
            if let Some((def_id, cb_opt)) = found {
                store.node_defs.insert(nid, (rid, def_id));
                match cb_opt {
                    Some(cb) => CeAttrCallbackLookup::Call(cb),
                    None => CeAttrCallbackLookup::Skip,
                }
            } else {
                CeAttrCallbackLookup::UnknownDef
            }
        })
    {
        return res;
    }
    CeAttrCallbackLookup::UnknownDef
}

/// Associate an iframe window's existing `CustomElementRegistry` (if any) with
/// its newly created child `v8::Context` ID (`ctx_id`).
pub(crate) fn stamp_iframe_ce_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
    ctx_id: u32,
) {
    if ctx_id == 0 {
        return;
    }
    let Some(cer) = prop_obj(scope, win, "customElements") else {
        return;
    };
    let Some(rid) = ce_registry_id_existing(scope, cer) else {
        return;
    };
    let _ = with_fast_realm(scope, |st| {
        if let Some(reg) = st.ce_registries.borrow_mut().registries.get_mut(&rid) {
            reg.owner_iframe_ctx_id = ctx_id;
        }
    });
}

fn clear_compat_js_maps_on_reg(scope: &mut v8::PinScope<'_, '_>, reg: Local<'_, v8::Object>) {
    for key_b in [b"_registry" as &[u8], b"_byCtor", b"_extendsByCtor"] {
        let k = istr(scope, key_b);
        if let Some(m) = reg.get(scope, k.into()).and_then(as_map) {
            m.clear();
        }
    }
}

/// Synchronously purge an iframe window's own `CustomElementRegistry` on
/// iframe disposal (even if no child `v8::Context` was ever created).
pub(crate) fn purge_iframe_ce_for_win(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) {
    let Some(cer) = prop_obj(scope, win, "customElements") else {
        return;
    };
    let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    if prop_obj(scope, top_g, "customElements").is_some_and(|mc| mc.strict_equals(cer.into())) {
        return;
    }
    clear_compat_js_maps_on_reg(scope, cer);
    let Some(rid) = ce_registry_id_existing(scope, cer) else {
        return;
    };
    let _ = with_fast_realm(scope, |st| {
        let core = st.dom_core.borrow();
        st.ce_registries
            .borrow_mut()
            .remove_rids_inner(&[rid], Some(&core));
    });
}

/// Synchronously purge ALL `CeRegistryData` entries (both `window.customElements`
/// and any scoped `new CustomElementRegistry()` created inside the iframe) whose
/// `owner_iframe_ctx_id == ctx_id` so disposed child `v8::Context`s are never
/// retained by `CeDef` `v8::Global` handles.
pub(crate) fn purge_iframe_ce_by_ctx_id(scope: &mut v8::PinScope<'_, '_>, ctx_id: u32) {
    if ctx_id == 0 {
        return;
    }
    let regs_to_clear: Vec<Local<v8::Object>> = with_fast_realm_mut(scope, |scope, st| {
        let store = st.ce_registries.borrow();
        store
            .registries
            .values()
            .filter(|r| r.owner_iframe_ctx_id == ctx_id)
            .filter_map(|r| {
                r.strong_bound_reg
                    .as_ref()
                    .map(|g| Local::new(scope, g))
                    .or_else(|| r.weak_reg.as_ref().and_then(|w| w.to_local(scope)))
            })
            .collect()
    })
    .unwrap_or_default();
    for reg_obj in regs_to_clear {
        clear_compat_js_maps_on_reg(scope, reg_obj);
    }
    let _ = with_fast_realm(scope, |st| {
        let mut store = st.ce_registries.borrow_mut();
        let dead: Vec<u32> = store
            .registries
            .values()
            .filter(|r| r.owner_iframe_ctx_id == ctx_id)
            .map(|r| r.rid)
            .collect();
        if !dead.is_empty() {
            let core = st.dom_core.borrow();
            store.remove_rids_inner(&dead, Some(&core));
        }
    });
}
