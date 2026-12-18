//! Native DOM wrapper table (`DomWrapperTable`), V8 internal-field accessors,
//! and zero-JS-constructor private allocators.
//!
//! Layout on every native DOM wrapper (`internal_field_count() >= 2`):
//! - `InternalField(0)`: `nid` (`i32`, generational `NodeId` raw value).
//! - `InternalField(1)`: `DOM_BRAND_MAGIC | DOM_BRAND_NODE | <subtype flags>`.
//!
//! Generational safety: `NodeId` is `[7 bits generation][24 bits slot]`. The
//! dense table indexes by `slot_idx = (nid as usize) & 0x00FF_FFFF` (capped at
//! `DENSE_SLOT_CAP`) and verifies `stored_nid == nid` on every read/update so a
//! recycled arena slot can never alias a stale wrapper.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute,
    PropertyDescriptor, ReturnValue,
};

use crate::dom_host::{with_dom_host, DomHost};
use crate::webidl::dispatch::unwrap_platform_proxy;

type RawCb = unsafe extern "C" fn(*const FunctionCallbackInfo);

/// High-byte magic tag in `InternalField(1)` that fits in a signed 31-bit V8
/// Smi (`<= 0x3FFF_FFFF`) and is disjoint from WebIDL `dispatch.rs` brand IDs,
/// `URLPattern`, and geometry objects.
pub const DOM_BRAND_MAGIC: i32 = 0x2A00_0000;
pub const DOM_BRAND_MAGIC_MASK: i32 = 0x3F00_0000;

pub const DOM_BRAND_NODE: i32 = 1 << 0;
pub const DOM_BRAND_ELEMENT: i32 = 1 << 1;
pub const DOM_BRAND_HTML: i32 = 1 << 2;
pub const DOM_BRAND_SVG: i32 = 1 << 3;
pub const DOM_BRAND_MATHML: i32 = 1 << 4;
pub const DOM_BRAND_TEXT: i32 = 1 << 5;
pub const DOM_BRAND_COMMENT: i32 = 1 << 6;
pub const DOM_BRAND_DOCUMENT: i32 = 1 << 7;
pub const DOM_BRAND_FRAGMENT: i32 = 1 << 8;
pub const DOM_BRAND_SHADOW_ROOT: i32 = 1 << 9;
pub const DOM_BRAND_DOCTYPE: i32 = 1 << 10;
pub const DOM_BRAND_PI: i32 = 1 << 11;
pub const DOM_BRAND_CDATA: i32 = 1 << 12;
pub const DOM_BRAND_ATTR: i32 = 1 << 13;

/// Dense vector cap (`1 << 20` = 1,048,576 slots). Nodes beyond this slot index
/// or with negative nids fall back to `overflow: HashMap<i32, WrapperSlot>`.
const DENSE_SLOT_CAP: usize = 1 << 20;
const SLOT_INDEX_MASK: usize = 0x00FF_FFFF;

pub(crate) fn dom_wrapper_external_refs() -> [RawCb; 4] {
    [
        cb_dom_alloc,
        cb_plain_alloc,
        cb_node_nid_get,
        cb_node_nid_set,
    ]
}

#[inline]
fn istr<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

#[inline]
fn dom_alloc_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::domAlloc");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn plain_alloc_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::plainAlloc");
    v8::Private::for_api(scope, Some(k))
}

// ============================================================================
// Internal-field read/write helpers
// ============================================================================

/// Stamp `InternalField(0) = nid` and `InternalField(1) = magic | brand_flags`
/// onto a native DOM wrapper object (must have `internal_field_count() >= 2`).
#[inline]
pub fn write_dom_fields(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    nid: i32,
    brand_flags: i32,
) {
    let nid_v = v8::Integer::new(scope, nid);
    let brand_v = v8::Integer::new(scope, DOM_BRAND_MAGIC | DOM_BRAND_NODE | brand_flags);
    obj.set_internal_field(0, nid_v.into());
    obj.set_internal_field(1, brand_v.into());
}

/// True iff `obj` (already unwrapped from any platform Proxy) carries our
/// native DOM wrapper internal fields.
#[inline]
pub fn is_dom_wrapper_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    if obj.internal_field_count() < 2 {
        return false;
    }
    let Some(raw) = obj.get_internal_field(scope, 1) else {
        return false;
    };
    let Ok(val): Result<Local<v8::Value>, _> = raw.try_into() else {
        return false;
    };
    if !val.is_int32() {
        return false;
    }
    val.int32_value(scope)
        .is_some_and(|b| (b & DOM_BRAND_MAGIC_MASK) == DOM_BRAND_MAGIC)
}

/// Read `InternalField(1)` brand flags from an unwrapped DOM wrapper.
#[inline]
pub fn dom_node_brand_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    if obj.internal_field_count() < 2 {
        return None;
    }
    let raw = obj.get_internal_field(scope, 1)?;
    let val: Local<v8::Value> = raw.try_into().ok()?;
    if !val.is_int32() {
        return None;
    }
    let b = val.int32_value(scope)?;
    ((b & DOM_BRAND_MAGIC_MASK) == DOM_BRAND_MAGIC).then_some(b & !DOM_BRAND_MAGIC_MASK)
}

/// Read `InternalField(0)` (`nid`) from an unwrapped native DOM wrapper.
#[inline]
pub fn dom_node_nid_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    if !is_dom_wrapper_unwrapped(scope, obj) {
        return None;
    }
    let raw = obj.get_internal_field(scope, 0)?;
    let val: Local<v8::Value> = raw.try_into().ok()?;
    if !val.is_int32() {
        return None;
    }
    val.int32_value(scope)
}

/// Fast path to read a DOM node's `nid` (`i32`):
/// 1. Direct non-proxy native wrapper -> ~2ns, zero JS property lookup.
/// 2. Platform proxy (`<form>` / `<select>`) -> unwrap target without traps.
/// 3. Legacy/mock plain JS objects -> fall back to `obj._nid`.
#[inline]
pub fn dom_node_nid(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> Option<i32> {
    if !obj.is_proxy() {
        if is_dom_wrapper_unwrapped(scope, obj) {
            return dom_node_nid_unwrapped(scope, obj);
        }
    } else if let Some(target) = unwrap_platform_proxy(scope, obj) {
        if is_dom_wrapper_unwrapped(scope, target) {
            return dom_node_nid_unwrapped(scope, target);
        }
    }
    let k = istr(scope, b"_nid");
    let v = obj.get(scope, k.into())?;
    v.is_number().then(|| v.int32_value(scope)).flatten()
}

/// Fast path returning `Local<v8::Value>` for callers that pass `nid` to V8
/// helpers (`undefined` when absent).
#[inline]
pub fn dom_node_nid_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    if !obj.is_proxy() {
        if is_dom_wrapper_unwrapped(scope, obj) {
            return dom_node_nid_unwrapped(scope, obj)
                .map(|n| v8::Integer::new(scope, n).into())
                .unwrap_or_else(|| v8::undefined(scope).into());
        }
    } else if let Some(target) = unwrap_platform_proxy(scope, obj) {
        if is_dom_wrapper_unwrapped(scope, target) {
            return dom_node_nid_unwrapped(scope, target)
                .map(|n| v8::Integer::new(scope, n).into())
                .unwrap_or_else(|| v8::undefined(scope).into());
        }
    }
    let k = istr(scope, b"_nid");
    obj.get(scope, k.into())
        .unwrap_or_else(|| v8::undefined(scope).into())
}

// ============================================================================
// Private native allocators & Node.prototype._nid compatibility accessor
// ============================================================================

/// Internal allocator callback backing every native DOM wrapper prototype.
/// Never exposed on `globalThis`; allocates an object with 2 internal fields
/// and stamps `(nid, DOM_BRAND_MAGIC | DOM_BRAND_NODE | brand_flags)`.
pub(crate) unsafe extern "C" fn cb_dom_alloc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    this.set_internal_field(0, args.get(0).into());
    this.set_internal_field(1, args.get(1).into());
}

/// Internal allocator callback for non-DOM illegal constructors (`NodeList`,
/// `ImageBitmap`, `Selection`) that need 0 internal fields and an O(1) cached
/// `initial_map` without passing a mint token to their public constructor.
pub(crate) unsafe extern "C" fn cb_plain_alloc(_info: *const FunctionCallbackInfo) {}

/// `Node.prototype._nid` getter (non-enumerable, hidden from `Object.getOwnPropertyNames`
/// via WebIDL prototype filtering). Exposes `InternalField(0)` to CDP / internal
/// JS callers with ZERO own `_nid` property on DOM instances.
unsafe extern "C" fn cb_node_nid_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let target = if !this.is_proxy() {
        Some(this)
    } else {
        unwrap_platform_proxy(scope, this)
    };
    if let Some(obj) = target {
        if let Some(nid) = dom_node_nid_unwrapped(scope, obj) {
            rv.set(v8::Integer::new(scope, nid).into());
            return;
        }
    }
    rv.set_undefined();
}

/// `Node.prototype._nid` setter: updates `InternalField(0)` on native DOM
/// wrappers, or defines a non-enumerable own `_nid` on plain fallback objects.
unsafe extern "C" fn cb_node_nid_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let val = args.get(0);
    let target = if !this.is_proxy() {
        Some(this)
    } else {
        unwrap_platform_proxy(scope, this)
    };
    if let Some(obj) = target {
        if is_dom_wrapper_unwrapped(scope, obj) {
            if val.is_number() {
                if let Some(nid) = val.int32_value(scope) {
                    obj.set_internal_field(0, v8::Integer::new(scope, nid).into());
                }
            }
            return;
        }
    }
    let k: Local<Name> = istr(scope, b"_nid").into();
    v8::tc_scope!(let tc, scope);
    let _ = this.define_own_property(tc, k, val, PropertyAttribute::DONT_ENUM);
}

/// Install the non-enumerable `_nid` getter/setter on `Node.prototype`.
pub fn install_node_nid_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    node_proto: Local<'_, v8::Object>,
) {
    let g = v8::Function::builder_raw(cb_node_nid_get)
        .length(0)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    let s = v8::Function::builder_raw(cb_node_nid_set)
        .length(1)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    let (Some(g), Some(s)) = (g, s) else {
        return;
    };
    let gn = istr(scope, b"get _nid");
    let sn = istr(scope, b"set _nid");
    g.set_name(gn);
    s.set_name(sn);
    let mut desc = PropertyDescriptor::new_from_get_set(g.into(), s.into());
    desc.set_enumerable(false);
    desc.set_configurable(true);
    let k: Local<Name> = istr(scope, b"_nid").into();
    let _ = node_proto.define_property(scope, k, &desc);
}

/// Build and attach a private 2-internal-field DOM allocator `Function` onto
/// `proto` (stored under `v8::Private::for_api("diting::domAlloc")`).
pub fn attach_dom_allocator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let tmpl = v8::FunctionTemplate::builder_raw(cb_dom_alloc).build(scope);
    tmpl.instance_template(scope).set_internal_field_count(2);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    let key = dom_alloc_priv_key(scope);
    let _ = proto.set_private(scope, key, alloc_fn.into());
    Some(alloc_fn)
}

/// Retrieve (or lazily build) the private 2-internal-field allocator attached
/// to `proto`.
#[inline]
pub(crate) fn get_or_attach_dom_allocator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let key = dom_alloc_priv_key(scope);
    if let Some(existing) = proto
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        return Some(existing);
    }
    attach_dom_allocator(scope, proto)
}

/// Mint a native DOM node wrapper whose `[[Prototype]]` is `proto`, with
/// `InternalField(0) = nid` and `InternalField(1) = magic | DOM_BRAND_NODE | brand_flags`.
/// Executes ZERO JS constructors and defines ZERO own properties!
#[inline]
pub fn alloc_dom_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    nid: i32,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let alloc_fn = get_or_attach_dom_allocator(scope, proto)?;
    let nid_v: Local<v8::Value> = v8::Integer::new(scope, nid).into();
    let brand_v: Local<v8::Value> =
        v8::Integer::new(scope, DOM_BRAND_MAGIC | DOM_BRAND_NODE | brand_flags).into();
    alloc_fn.new_instance(scope, &[nid_v, brand_v])
}

/// Mint a native DOM wrapper (e.g. `Attr`) whose `[[Prototype]]` is `proto`,
/// with `InternalField(0) = undefined` (no `DomTree` nid) and
/// `InternalField(1) = magic | DOM_BRAND_NODE | brand_flags`.
#[inline]
pub fn alloc_dom_node_no_nid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let alloc_fn = get_or_attach_dom_allocator(scope, proto)?;
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let brand_v: Local<v8::Value> =
        v8::Integer::new(scope, DOM_BRAND_MAGIC | DOM_BRAND_NODE | brand_flags).into();
    alloc_fn.new_instance(scope, &[undef, brand_v])
}

/// Mint a native DOM node wrapper given a DOM interface constructor `ctor`
/// (resolving its `.prototype` once to its private native allocator — NEVER
/// invoking `ctor`!).
#[inline]
pub(crate) fn alloc_dom_node_from_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctor: Local<'_, v8::Object>,
    nid: i32,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let pk = istr(scope, b"prototype");
    let proto = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    alloc_dom_node(scope, proto, nid, brand_flags)
}

/// Build and attach a private 0-internal-field allocator `Function` onto
/// `proto` (used by non-DOM illegal constructors like `NodeList`, `Selection`,
/// and `ImageBitmap`).
pub(crate) fn attach_plain_allocator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let tmpl = v8::FunctionTemplate::builder_raw(cb_plain_alloc).build(scope);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    let key = plain_alloc_priv_key(scope);
    let _ = proto.set_private(scope, key, alloc_fn.into());
    Some(alloc_fn)
}

/// Save an interface prototype under a private API key on `global` (immune to
/// user-land global deletion/monkey-patching).
pub(crate) fn store_priv_proto(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    priv_name: &'static [u8],
    proto: Local<'_, v8::Object>,
) {
    let k =
        v8::String::new_from_one_byte(scope, priv_name, v8::NewStringType::Internalized).unwrap();
    let pk = v8::Private::for_api(scope, Some(k));
    let _ = global.set_private(scope, pk, proto.into());
}

/// Read an interface prototype saved via [`store_priv_proto`].
pub(crate) fn get_priv_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    priv_name: &'static [u8],
) -> Option<Local<'s, v8::Object>> {
    let k =
        v8::String::new_from_one_byte(scope, priv_name, v8::NewStringType::Internalized).unwrap();
    let pk = v8::Private::for_api(scope, Some(k));
    global
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

/// Allocate an authentic instance inheriting from `proto` without invoking any
/// public constructor.
#[inline]
pub(crate) fn alloc_plain_instance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let key = plain_alloc_priv_key(scope);
    let alloc_fn = proto
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| attach_plain_allocator(scope, proto))?;
    alloc_fn.new_instance(scope, &[])
}

// ============================================================================
// DomWrapperTable (per-RealmSlots strong/weak wrapper identity & GC table)
// ============================================================================

enum WrapperSlot {
    Strong(v8::Global<v8::Object>),
    Weak(v8::Weak<v8::Object>),
}

/// Per-realm DOM wrapper identity & GC lifecycle table.
///
/// Replaces the legacy JS wrapper cache `Map`, JS `WeakRef`, JS
/// `FinalizationRegistry`, and JS-side birth/promote/demote hooks.
pub(crate) struct DomWrapperTable {
    dense: Vec<Option<(i32, WrapperSlot)>>,
    overflow: HashMap<i32, WrapperSlot>,
    pending_gc: Rc<RefCell<Vec<i32>>>,
}

impl Default for DomWrapperTable {
    fn default() -> Self {
        Self::new()
    }
}

impl DomWrapperTable {
    pub(crate) fn new() -> Self {
        Self {
            dense: Vec::new(),
            overflow: HashMap::new(),
            pending_gc: Rc::new(RefCell::new(Vec::new())),
        }
    }

    #[inline]
    fn dense_index(nid: i32) -> Option<usize> {
        if nid < 0 {
            return None;
        }
        let idx = (nid as usize) & SLOT_INDEX_MASK;
        (idx < DENSE_SLOT_CAP).then_some(idx)
    }

    #[inline]
    fn make_weak(
        pending_gc: &Rc<RefCell<Vec<i32>>>,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        obj: Local<'_, v8::Object>,
    ) -> WrapperSlot {
        let q = Rc::clone(pending_gc);
        let weak = v8::Weak::with_guaranteed_finalizer(
            scope,
            obj,
            Box::new(move || {
                if let Ok(mut pending) = q.try_borrow_mut() {
                    pending.push(nid);
                }
            }),
        );
        WrapperSlot::Weak(weak)
    }

    /// Look up the live JS wrapper for `nid`, returning `None` if absent,
    /// generation-mismatched, or already collected by V8 GC.
    pub(crate) fn get<'s>(
        &mut self,
        scope: &mut v8::PinScope<'s, '_>,
        nid: i32,
    ) -> Option<Local<'s, v8::Object>> {
        if let Some(idx) = Self::dense_index(nid) {
            let slot_opt = self.dense.get_mut(idx)?;
            let (stored_nid, slot) = slot_opt.as_ref()?;
            if *stored_nid != nid {
                return None;
            }
            match slot {
                WrapperSlot::Strong(g) => return Some(Local::new(scope, g)),
                WrapperSlot::Weak(w) => {
                    if let Some(local) = w.to_local(scope) {
                        return Some(local);
                    }
                    // Dead weak handle: clear slot and enqueue `nid` in case
                    // dropping the `Weak` cancels an un-dispatched second-pass
                    // finalizer.
                    *slot_opt = None;
                    if let Ok(mut q) = self.pending_gc.try_borrow_mut() {
                        q.push(nid);
                    }
                    return None;
                }
            }
        }
        let dead = match self.overflow.get(&nid)? {
            WrapperSlot::Strong(g) => return Some(Local::new(scope, g)),
            WrapperSlot::Weak(w) => {
                if let Some(local) = w.to_local(scope) {
                    return Some(local);
                }
                true
            }
        };
        if dead {
            self.overflow.remove(&nid);
            if let Ok(mut q) = self.pending_gc.try_borrow_mut() {
                q.push(nid);
            }
        }
        None
    }

    /// True if `nid` currently maps to a live Strong or non-empty Weak wrapper.
    /// Zero V8 HandleScope allocations.
    #[inline]
    pub(crate) fn is_live(&mut self, nid: i32) -> bool {
        if let Some(idx) = Self::dense_index(nid) {
            let Some(slot_opt) = self.dense.get_mut(idx) else {
                return false;
            };
            let Some((stored_nid, slot)) = slot_opt.as_ref() else {
                return false;
            };
            if *stored_nid != nid {
                return false;
            }
            match slot {
                WrapperSlot::Strong(_) => return true,
                WrapperSlot::Weak(w) => {
                    if !w.is_empty() {
                        return true;
                    }
                    *slot_opt = None;
                    return false;
                }
            }
        }
        match self.overflow.get(&nid) {
            Some(WrapperSlot::Strong(_)) => true,
            Some(WrapperSlot::Weak(w)) => {
                if !w.is_empty() {
                    true
                } else {
                    self.overflow.remove(&nid);
                    false
                }
            }
            None => false,
        }
    }

    /// True iff `nid` is currently stored as a live `Weak` wrapper.
    #[inline]
    pub(crate) fn is_weak(&self, nid: i32) -> bool {
        if let Some(idx) = Self::dense_index(nid) {
            return matches!(
                self.dense.get(idx),
                Some(Some((stored_nid, WrapperSlot::Weak(w)))) if *stored_nid == nid && !w.is_empty()
            );
        }
        matches!(self.overflow.get(&nid), Some(WrapperSlot::Weak(w)) if !w.is_empty())
    }

    /// Insert or replace `nid` as a Strong `v8::Global` handle (0 finalizer
    /// overhead; cancels any previous `Weak` finalizer on the same slot).
    pub(crate) fn insert_strong(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        obj: Local<'_, v8::Object>,
    ) {
        let g = v8::Global::new(scope, obj);
        self.store_slot(nid, WrapperSlot::Strong(g));
    }

    /// Insert or replace `nid` as a Weak handle with a guaranteed finalizer
    /// pushing `nid` to `pending_gc`.
    pub(crate) fn insert_weak(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nid: i32,
        obj: Local<'_, v8::Object>,
    ) {
        let slot = Self::make_weak(&self.pending_gc, scope, nid, obj);
        self.store_slot(nid, slot);
    }

    #[inline]
    fn store_slot(&mut self, nid: i32, slot: WrapperSlot) {
        if let Some(idx) = Self::dense_index(nid) {
            if idx >= self.dense.len() {
                self.dense.resize_with(idx + 1, || None);
            }
            self.dense[idx] = Some((nid, slot));
        } else {
            self.overflow.insert(nid, slot);
        }
    }

    /// Promote every listed `nid` from `Weak` -> `Strong`. Dropping the `Weak`
    /// handle automatically cancels its V8 finalizer.
    pub(crate) fn promote_nids(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        nids: &[i32],
        hint: Option<(i32, Local<'_, v8::Object>)>,
    ) {
        for &nid in nids {
            if let Some(idx) = Self::dense_index(nid) {
                let Some(slot_opt) = self.dense.get_mut(idx) else {
                    continue;
                };
                let needs_promote = matches!(
                    slot_opt.as_ref(),
                    Some((stored_nid, WrapperSlot::Weak(_))) if *stored_nid == nid
                );
                if !needs_promote {
                    continue;
                }
                let local_opt = match hint {
                    Some((hnid, hobj)) if hnid == nid => Some(hobj),
                    _ => match slot_opt.as_ref() {
                        Some((_, WrapperSlot::Weak(w))) => w.to_local(scope),
                        _ => None,
                    },
                };
                match local_opt {
                    Some(local) => {
                        let g = v8::Global::new(scope, local);
                        *slot_opt = Some((nid, WrapperSlot::Strong(g)));
                    }
                    None => {
                        *slot_opt = None;
                    }
                }
            } else if matches!(self.overflow.get(&nid), Some(WrapperSlot::Weak(_))) {
                let local_opt = match hint {
                    Some((hnid, hobj)) if hnid == nid => Some(hobj),
                    _ => match self.overflow.get(&nid) {
                        Some(WrapperSlot::Weak(w)) => w.to_local(scope),
                        _ => None,
                    },
                };
                match local_opt {
                    Some(local) => {
                        let g = v8::Global::new(scope, local);
                        self.overflow.insert(nid, WrapperSlot::Strong(g));
                    }
                    None => {
                        self.overflow.remove(&nid);
                    }
                }
            }
        }
    }

    /// Demote every listed `nid` from `Strong` -> `Weak` with a guaranteed
    /// finalizer so GC can collect detached subtrees and reclaim Rust `DomTree`
    /// slots.
    pub(crate) fn demote_nids(&mut self, scope: &mut v8::PinScope<'_, '_>, nids: &[i32]) {
        for &nid in nids {
            if let Some(idx) = Self::dense_index(nid) {
                let Some(slot_opt) = self.dense.get_mut(idx) else {
                    continue;
                };
                let local_opt = match slot_opt.as_ref() {
                    Some((stored_nid, WrapperSlot::Strong(g))) if *stored_nid == nid => {
                        Some(Local::new(scope, g))
                    }
                    _ => None,
                };
                if let Some(local) = local_opt {
                    let weak = Self::make_weak(&self.pending_gc, scope, nid, local);
                    *slot_opt = Some((nid, weak));
                }
            } else {
                let local_opt = match self.overflow.get(&nid) {
                    Some(WrapperSlot::Strong(g)) => Some(Local::new(scope, g)),
                    _ => None,
                };
                if let Some(local) = local_opt {
                    let weak = Self::make_weak(&self.pending_gc, scope, nid, local);
                    self.overflow.insert(nid, weak);
                }
            }
        }
    }

    /// Pure Rust DFS checking whether ANY node in `root`'s subtree still has a
    /// live JS wrapper (ZERO V8 calls).
    pub(crate) fn has_live_in_subtree(&mut self, host: &dyn DomHost, root: i32) -> bool {
        let mut stack = vec![root];
        let mut seen = HashSet::new();
        while let Some(n) = stack.pop() {
            if !seen.insert(n) || seen.len() > 200_000 {
                continue;
            }
            if self.is_live(n) {
                return true;
            }
            let mut c = host.first_child(n);
            while c >= 0 {
                if c == n {
                    break;
                }
                stack.push(c);
                c = host.next_sibling(c);
            }
        }
        false
    }

    #[inline]
    pub(crate) fn has_pending_gc(&self) -> bool {
        self.pending_gc.try_borrow().is_ok_and(|q| !q.is_empty())
    }

    #[inline]
    pub(crate) fn take_pending_gc(&self) -> Vec<i32> {
        self.pending_gc
            .try_borrow_mut()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    /// Drop EVERY `v8::Global` and `v8::Weak` handle and clear `pending_gc`.
    /// Dropping `v8::Weak` cancels all armed finalizers immediately, making
    /// `SharedIsolate` context teardown 100% UAF-free.
    pub(crate) fn clear(&mut self) {
        self.dense.clear();
        self.overflow.clear();
        if let Ok(mut q) = self.pending_gc.try_borrow_mut() {
            q.clear();
        }
    }
}

// ============================================================================
// Realm-scoped fast helpers (TLS mirror + Context slot fallback)
// ============================================================================

#[inline]
fn resolve_wrappers(scope: &v8::PinScope<'_, '_>) -> Option<Rc<RefCell<DomWrapperTable>>> {
    crate::vm::active_dom_wrappers_fast(scope)
        .or_else(|| crate::vm::realm_slots_from_scope(scope).map(|s| s.dom_wrappers.clone()))
}

/// Look up a live DOM wrapper for `nid` in the active realm's `DomWrapperTable`.
#[inline]
pub(crate) fn wrapper_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    let table = resolve_wrappers(scope)?;
    let res = table.borrow_mut().get(scope, nid);
    res
}

/// Register a newly minted wrapper in `DomWrapperTable`.
///
/// Newly created / connected nodes start as `Strong` (zero Weak/finalizer
/// overhead on `createElement` + `appendChild`, and preserves expandos on
/// detached subtrees before initial insertion). If a node is wrapped while
/// belonging to an already-demoted (`Weak`) detached ancestor, it starts as
/// `Weak` so accessing `removedDiv.firstChild` cannot pin the detached subtree.
pub(crate) fn wrapper_birth(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
) {
    let Some(table) = resolve_wrappers(scope) else {
        return;
    };
    let should_drain = table.borrow().has_pending_gc();
    if should_drain {
        drain_pending_gc(scope);
    }
    let ancestor_is_weak = with_dom_host(scope, |host| {
        if host.is_connected(nid) {
            return false;
        }
        let tbl = table.borrow();
        let mut cur = host.parent_node(nid);
        let mut hops = 0usize;
        while cur >= 0 && hops < 256 {
            if tbl.is_weak(cur) {
                return true;
            }
            cur = host.parent_node(cur);
            hops += 1;
        }
        false
    })
    .unwrap_or(false);
    if ancestor_is_weak {
        table.borrow_mut().insert_weak(scope, nid, obj);
    } else {
        table.borrow_mut().insert_strong(scope, nid, obj);
    }
}

/// Register `nid -> obj` unconditionally as `Strong` (for freshly created
/// detached nodes like `createElement` / `new Text` / `createDocumentFragment`).
#[inline]
pub(crate) fn wrapper_insert_strong(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    obj: Local<'_, v8::Object>,
) {
    let Some(table) = resolve_wrappers(scope) else {
        return;
    };
    let should_drain = table.borrow().has_pending_gc();
    if should_drain {
        drain_pending_gc(scope);
    }
    table.borrow_mut().insert_strong(scope, nid, obj);
}

#[inline]
pub(crate) fn wrapper_promote_nids(
    scope: &mut v8::PinScope<'_, '_>,
    nids: &[i32],
    hint: Option<(i32, Local<'_, v8::Object>)>,
) {
    if nids.is_empty() {
        return;
    }
    if let Some(table) = resolve_wrappers(scope) {
        table.borrow_mut().promote_nids(scope, nids, hint);
    }
}

#[inline]
pub(crate) fn wrapper_demote_nids(scope: &mut v8::PinScope<'_, '_>, nids: &[i32]) {
    if nids.is_empty() {
        return;
    }
    if let Some(table) = resolve_wrappers(scope) {
        table.borrow_mut().demote_nids(scope, nids);
    }
}

/// Drain any `nid`s whose `v8::Weak` guaranteed finalizer fired, walking to
/// each detached component's root and calling `DomHost::free_subtree(root)`
/// whenever no live wrapper remains anywhere in that subtree.
///
/// Zero V8 allocations and zero JS calls. Safe on `SharedIsolate` because it
/// resolves the CURRENT context's own `RealmSlots` directly.
pub(crate) fn drain_pending_gc(scope: &v8::PinScope<'_, '_>) {
    let Some(slots) = scope
        .get_current_context()
        .get_slot::<crate::vm::RealmSlots>()
        .or_else(|| crate::vm::active_realm_slots(scope))
    else {
        return;
    };
    drain_pending_gc_for_realm(&slots);
}

/// Drain pending GC using a realm bundle directly (called from `Vm` after
/// turns / GC notifications, outside of a `PinScope`).
pub(crate) fn drain_pending_gc_for_realm(slots: &crate::vm::RealmSlots) {
    if !slots.dom_wrappers.borrow().has_pending_gc() {
        return;
    }
    let pending = slots.dom_wrappers.borrow().take_pending_gc();
    if pending.is_empty() {
        return;
    }
    let Some(host) = slots.dom_host.borrow().clone() else {
        return;
    };
    let mut checked_roots: HashSet<i32> = HashSet::new();
    for nid in pending {
        if nid < 0 {
            continue;
        }
        if slots.dom_wrappers.borrow_mut().is_live(nid) {
            continue;
        }
        let mut root = nid;
        for _ in 0..100_000 {
            let p = host.parent_node(root);
            if p < 0 {
                break;
            }
            root = p;
        }
        if !checked_roots.insert(root) {
            continue;
        }
        if host.is_connected(root) {
            continue;
        }
        let any_live = slots
            .dom_wrappers
            .borrow_mut()
            .has_live_in_subtree(host.as_ref(), root);
        if !any_live {
            let _ = host.free_subtree(root);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom_host::{DomAttrWrite, DomHost, DomIoStyleProps, DomScanPayload, DomWrapMeta};
    use crate::vm::{SharedIsolate, Vm};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    struct MiniDomHost {
        parents: HashMap<i32, i32>,
        first_children: HashMap<i32, i32>,
        next_siblings: HashMap<i32, i32>,
        connected: HashSet<i32>,
        freed_roots: Rc<RefCell<Vec<i32>>>,
    }

    impl DomHost for MiniDomHost {
        fn node_type(&self, _: i32) -> i32 {
            1
        }
        fn parent_node(&self, nid: i32) -> i32 {
            self.parents.get(&nid).copied().unwrap_or(-1)
        }
        fn first_child(&self, nid: i32) -> i32 {
            self.first_children.get(&nid).copied().unwrap_or(-1)
        }
        fn last_child(&self, _: i32) -> i32 {
            -1
        }
        fn next_sibling(&self, nid: i32) -> i32 {
            self.next_siblings.get(&nid).copied().unwrap_or(-1)
        }
        fn prev_sibling(&self, _: i32) -> i32 {
            -1
        }
        fn is_connected(&self, nid: i32) -> bool {
            self.connected.contains(&nid)
        }
        fn child_count(&self, _: i32) -> i32 {
            0
        }
        fn scroll_x(&self, _: i32, _: bool) -> f64 {
            0.0
        }
        fn scroll_y(&self, _: i32, _: bool) -> f64 {
            0.0
        }
        fn raw_tag_name(&self, _: i32) -> String {
            "div".into()
        }
        fn node_name(&self, _: i32) -> String {
            "DIV".into()
        }
        fn namespace_uri(&self, _: i32) -> Option<String> {
            None
        }
        fn tag_name_for_doc(&self, _: i32, _: bool) -> String {
            "DIV".into()
        }
        fn wrap_meta(&self, _: i32) -> DomWrapMeta {
            DomWrapMeta::default()
        }
        fn get_attribute(&self, _: i32, _: &str) -> Option<String> {
            None
        }
        fn attributes_info(&self, _: i32) -> Vec<crate::dom_host::DomAttrRow> {
            Vec::new()
        }
        fn attribute_count(&self, _: i32) -> usize {
            0
        }
        fn attribute_at(&self, _: i32, _: usize) -> Option<crate::dom_host::DomAttrRow> {
            None
        }
        fn attribute_by_qname(&self, _: i32, _: &str) -> Option<crate::dom_host::DomAttrRow> {
            None
        }
        fn text_content(&self, _: i32) -> String {
            String::new()
        }
        fn get_element_by_id(&self, _: &str) -> i32 {
            -1
        }
        fn document_url(&self) -> String {
            String::new()
        }
        fn document_is_quirks(&self) -> bool {
            false
        }
        fn create_element(&self, _: &str, _: &str) -> i32 {
            -1
        }
        fn create_text_node(&self, _: &str) -> i32 {
            -1
        }
        fn create_comment_node(&self, _: &str) -> i32 {
            -1
        }
        fn create_document_fragment(&self) -> i32 {
            -1
        }
        fn set_attribute(&self, _: i32, _: &str, _: &str, _: &str) -> DomAttrWrite {
            DomAttrWrite::default()
        }
        fn remove_attribute(&self, _: i32, _: &str, _: bool, _: &str) -> DomAttrWrite {
            DomAttrWrite::default()
        }
        fn set_text_content(&self, _: i32, _: &str) -> bool {
            false
        }
        fn set_element_text_fast(&self, _: i32, _: &str) -> bool {
            false
        }
        fn dom_raw(&self, _: &str, _: &str, _: &str) -> String {
            String::new()
        }
        fn free_subtree(&self, root: i32) -> bool {
            self.freed_roots.borrow_mut().push(root);
            true
        }
        fn scan_append(&self, _: i32, _: i32, _: bool) -> DomScanPayload {
            DomScanPayload::default()
        }
        fn scan_insert_before(&self, _: i32, _: i32, _: bool) -> DomScanPayload {
            DomScanPayload::default()
        }
        fn scan_remove(&self, _: i32, _: i32, _: bool) -> Option<DomScanPayload> {
            None
        }
        fn scan_subtree(&self, _: i32) -> DomScanPayload {
            DomScanPayload::default()
        }
        fn matches_selector(&self, _: i32, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn query_selector(&self, _: i32, _: &str) -> Result<i32, String> {
            Ok(-1)
        }
        fn query_selector_all(&self, _: i32, _: &str) -> Result<Vec<i32>, String> {
            Ok(Vec::new())
        }
        fn closest_selector(&self, _: i32, _: &str) -> Result<i32, String> {
            Ok(-1)
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_json(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn layout_rect(&self, _: i32) -> Option<[f64; 4]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            None
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            None
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn observer_geom_stamp(&self) -> String {
            String::new()
        }
        fn stylesheet_epoch(&self) -> u64 {
            0
        }
        fn has_inline_style(&self) -> bool {
            false
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
    }

    #[test]
    fn dom_wrapper_table_generational_safety_and_overflow() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let mut tbl = DomWrapperTable::new();
            let nid_gen1 = (1 << 24) | 7;
            let nid_gen2 = (2 << 24) | 7;
            let o1 = v8::Object::new(scope);
            let o2 = v8::Object::new(scope);
            tbl.insert_strong(scope, nid_gen1, o1);

            assert!(tbl
                .get(scope, nid_gen1)
                .is_some_and(|v| v.strict_equals(o1.into())));
            assert!(
                tbl.get(scope, nid_gen2).is_none(),
                "different 7-bit generation on same 24-bit slot must never alias"
            );
            assert!(tbl.is_live(nid_gen1));
            assert!(!tbl.is_live(nid_gen2));

            tbl.insert_strong(scope, nid_gen2, o2);
            assert!(tbl
                .get(scope, nid_gen2)
                .is_some_and(|v| v.strict_equals(o2.into())));
            assert!(tbl.get(scope, nid_gen1).is_none());

            // Overflow HashMap path: negative nid and slot >= DENSE_SLOT_CAP.
            let neg_nid = -5;
            let big_nid = (DENSE_SLOT_CAP as i32) + 42;
            let o_neg = v8::Object::new(scope);
            let o_big = v8::Object::new(scope);
            tbl.insert_strong(scope, neg_nid, o_neg);
            tbl.insert_strong(scope, big_nid, o_big);
            assert!(tbl
                .get(scope, neg_nid)
                .is_some_and(|v| v.strict_equals(o_neg.into())));
            assert!(tbl
                .get(scope, big_nid)
                .is_some_and(|v| v.strict_equals(o_big.into())));

            tbl.demote_nids(scope, &[neg_nid, big_nid]);
            assert!(tbl.is_weak(neg_nid));
            assert!(tbl.is_weak(big_nid));
            tbl.promote_nids(scope, &[neg_nid, big_nid], None);
            assert!(!tbl.is_weak(neg_nid));
            assert!(!tbl.is_weak(big_nid));
            assert!(tbl
                .get(scope, big_nid)
                .is_some_and(|v| v.strict_equals(o_big.into())));
            tbl.clear();
        });
    }

    #[test]
    fn dom_wrapper_table_promote_demote_and_weak_finalizer_gc() {
        let mut vm = Vm::new();
        let freed = Rc::new(RefCell::new(Vec::<i32>::new()));
        let mut parents = HashMap::new();
        let mut first_children = HashMap::new();
        parents.insert(11, 10);
        first_children.insert(10, 11);
        let host = Rc::new(MiniDomHost {
            parents,
            first_children,
            next_siblings: HashMap::new(),
            connected: HashSet::new(),
            freed_roots: freed.clone(),
        });
        vm.set_dom_host(host);

        // Insert strong wrappers for parent (10) and child (11), demote both,
        // then promote parent (10) back to Strong so child GC cannot free root 10.
        vm.with_scope(|scope| {
            let p = v8::Object::new(scope);
            let c = v8::Object::new(scope);
            wrapper_insert_strong(scope, 10, p);
            wrapper_insert_strong(scope, 11, c);
            wrapper_demote_nids(scope, &[10, 11]);
            wrapper_promote_nids(scope, &[10], None);
        });

        vm.shrink_heap();
        assert!(
            freed.borrow().is_empty(),
            "root 10 is still strongly rooted so collecting child 11 must not free subtree"
        );

        // Now demote root 10 too; dropping all JS references and forcing GC
        // must fire v8::Weak's finalizer and invoke DomHost::free_subtree(10).
        vm.with_scope(|scope| {
            wrapper_demote_nids(scope, &[10]);
        });
        for _ in 0..3 {
            vm.shrink_heap();
            if !freed.borrow().is_empty() {
                break;
            }
        }
        assert_eq!(*freed.borrow(), vec![10]);
    }

    #[test]
    fn shared_isolate_teardown_cancels_weak_finalizers_without_uaf() {
        let shared = SharedIsolate::new();
        let mut vm_a = Vm::new_in_shared_isolate(shared.clone());
        let mut vm_b = Vm::new_in_shared_isolate(shared.clone());

        let freed_a = Rc::new(RefCell::new(Vec::<i32>::new()));
        let host_a = Rc::new(MiniDomHost {
            parents: HashMap::new(),
            first_children: HashMap::new(),
            next_siblings: HashMap::new(),
            connected: HashSet::new(),
            freed_roots: freed_a.clone(),
        });
        vm_a.set_dom_host(host_a);

        vm_a.with_scope(|scope| {
            for nid in 1..=32 {
                let o = v8::Object::new(scope);
                wrapper_insert_strong(scope, nid, o);
                wrapper_demote_nids(scope, &[nid]);
            }
        });

        // Drop context A BEFORE GC runs on the shared isolate; RealmSlots drop
        // must clear DomWrapperTable and cancel all pending v8::Weak finalizers.
        drop(vm_a);

        vm_b.shrink_heap();
        assert_eq!(
            vm_b.eval_string("1 + 2").unwrap(),
            "3",
            "sibling context on SharedIsolate stays healthy after teardown + GC"
        );
        assert!(
            freed_a.borrow().is_empty(),
            "cancelled weak finalizers from dropped context must not run"
        );
    }
}
