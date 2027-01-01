//! Native `v8::cppgc` (Oilpan) backing storage and V8 158 Fast API callbacks
//! for `Event` / `CustomEvent` (and unified base wrapper for `UIEvent` family).
//!
//! Replaces the 19-element V8 JS `Array` + `diting#ev-state` private slot with
//! a single [`EventCppObj`] attached via `v8::Object::wrap::<TAG_EVENT, _>`:
//! - All 12 DOM boolean flags pack into one `Cell<u32>` bitfield (`flags`).
//! - `eventPhase`, active shadow-path token, and `timeStamp` live in pure Rust
//!   `Cell<i32>` / `Cell<f64>` fields.
//! - JS object/string references (`type`, `target`, `currentTarget`, `detail`,
//!   `path`) live in [`TracedSlot`] (`v8::TracedReference`) traced natively by
//!   V8's unified JS+Oilpan GC (zero GC cycles!).
//! - `UIEvent` subclasses attach their [`UiEventCppObj`] via `MemberSlot`
//!   (zero extra `v8::Private` slot, zero 32-element V8 JS `Array`).

use std::cell::Cell;
use std::ffi::CStr;
use std::marker::PhantomData;
use std::ptr::NonNull;

use diting_runtime::vm::cppgc_bridge::{self, MemberSlot, TAG_EVENT, TracedSlot};
use v8::Local;

use crate::webidl::dom::uievent_defs::UiEventCppObj;
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, push_fast_cfunc_refs,
};

// ---- state slot constants (preserved for external callers) ---------------

pub(crate) const S_TYPE: u32 = 0;
pub(crate) const S_TARGET: u32 = 1;
pub(crate) const S_CURRENT: u32 = 2;
pub(crate) const S_PHASE: u32 = 3;
pub(crate) const S_BUBBLES: u32 = 4;
pub(crate) const S_CANCELABLE: u32 = 5;
pub(crate) const S_COMPOSED: u32 = 6;
pub(crate) const S_PREVENTED: u32 = 7;
pub(crate) const S_STOPPED: u32 = 8;
pub(crate) const S_IMMEDIATE: u32 = 9;
pub(crate) const S_PASSIVE: u32 = 10;
pub(crate) const S_STAMP: u32 = 11;
pub(crate) const S_TRUSTED: u32 = 12;
pub(crate) const S_DISPATCHED: u32 = 13;
pub(crate) const S_DETAIL: u32 = 14;
pub(crate) const S_PATH: u32 = 15;
pub(crate) const S_PATH_DONE: u32 = 16;
pub(crate) const S_UNINITIALIZED: u32 = 17;
pub(crate) const S_WAS_DISPATCHED: u32 = 18;

// ---- packed flag bits ----------------------------------------------------

pub(crate) const F_BUBBLES: u32 = 1 << 0;
pub(crate) const F_CANCELABLE: u32 = 1 << 1;
pub(crate) const F_COMPOSED: u32 = 1 << 2;
pub(crate) const F_PREVENTED: u32 = 1 << 3;
pub(crate) const F_STOPPED: u32 = 1 << 4;
pub(crate) const F_IMMEDIATE: u32 = 1 << 5;
pub(crate) const F_PASSIVE: u32 = 1 << 6;
pub(crate) const F_TRUSTED: u32 = 1 << 7;
pub(crate) const F_DISPATCHED: u32 = 1 << 8;
pub(crate) const F_PATH_DONE: u32 = 1 << 9;
pub(crate) const F_UNINITIALIZED: u32 = 1 << 10;
pub(crate) const F_WAS_DISPATCHED: u32 = 1 << 11;

const F_HAS_TARGET: u32 = 1 << 16;
const F_HAS_CURRENT: u32 = 1 << 17;
const F_HAS_DETAIL: u32 = 1 << 18;
const F_HAS_PATH_VAL: u32 = 1 << 19;
/// Set when an `Event` / `CustomEvent` / `UIEvent` instance is constructed via
/// native paths that never attach a legacy `diting#evx` bag, letting Shadow DOM
/// dispatch skip `priv_get("diting#evx")` on every event.
pub(crate) const F_NO_EVX: u32 = 1 << 20;

pub(crate) const PATH_TOKEN_NONE: i32 = i32::MIN;

#[inline]
pub(crate) const fn slot_flag_bit(slot: u32) -> Option<u32> {
    match slot {
        S_BUBBLES => Some(F_BUBBLES),
        S_CANCELABLE => Some(F_CANCELABLE),
        S_COMPOSED => Some(F_COMPOSED),
        S_PREVENTED => Some(F_PREVENTED),
        S_STOPPED => Some(F_STOPPED),
        S_IMMEDIATE => Some(F_IMMEDIATE),
        S_PASSIVE => Some(F_PASSIVE),
        S_TRUSTED => Some(F_TRUSTED),
        S_DISPATCHED => Some(F_DISPATCHED),
        S_PATH_DONE => Some(F_PATH_DONE),
        S_UNINITIALIZED => Some(F_UNINITIALIZED),
        S_WAS_DISPATCHED => Some(F_WAS_DISPATCHED),
        _ => None,
    }
}

// ---- CppHeap Event object ------------------------------------------------

pub(crate) struct EventCppObj {
    pub(crate) flags: Cell<u32>,
    pub(crate) phase: Cell<i32>,
    pub(crate) path_token: Cell<i32>,
    pub(crate) timestamp: Cell<f64>,
    pub(crate) ty: TracedSlot<v8::Value>,
    pub(crate) target: TracedSlot<v8::Value>,
    pub(crate) current_target: TracedSlot<v8::Value>,
    pub(crate) detail: TracedSlot<v8::Value>,
    pub(crate) path_val: TracedSlot<v8::Value>,
    pub(crate) ui: MemberSlot<UiEventCppObj>,
}

// SAFETY: Every `TracedSlot` and `MemberSlot` is visited in `trace`.
unsafe impl v8::cppgc::GarbageCollected for EventCppObj {
    fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
        visitor.trace(&self.ty);
        visitor.trace(&self.target);
        visitor.trace(&self.current_target);
        visitor.trace(&self.detail);
        visitor.trace(&self.path_val);
        visitor.trace(&self.ui);
    }

    fn get_name(&self) -> &'static CStr {
        c"DitingEvent"
    }
}

impl EventCppObj {
    #[inline]
    pub(crate) fn new_empty(flags: u32, timestamp: f64) -> Self {
        Self {
            flags: Cell::new(flags),
            phase: Cell::new(0),
            path_token: Cell::new(PATH_TOKEN_NONE),
            timestamp: Cell::new(timestamp),
            ty: TracedSlot::empty(),
            target: TracedSlot::empty(),
            current_target: TracedSlot::empty(),
            detail: TracedSlot::empty(),
            path_val: TracedSlot::empty(),
            ui: MemberSlot::empty(),
        }
    }

    #[inline]
    pub(crate) fn flag(&self, bit: u32) -> bool {
        (self.flags.get() & bit) != 0
    }

    #[inline]
    pub(crate) fn set_flag(&self, bit: u32, on: bool) {
        let cur = self.flags.get();
        self.flags.set(if on { cur | bit } else { cur & !bit });
    }

    #[inline]
    pub(crate) fn ty<'s>(&self, scope: &v8::PinScope<'s, '_>) -> Local<'s, v8::Value> {
        self.ty
            .get(scope)
            .unwrap_or_else(|| v8::String::empty(scope).into())
    }

    #[inline]
    pub(crate) fn set_ty(&self, scope: &v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) {
        self.ty.set(scope, Some(val));
    }

    #[inline]
    pub(crate) fn target<'s>(&self, scope: &v8::PinScope<'s, '_>) -> Local<'s, v8::Value> {
        if self.flag(F_HAS_TARGET)
            && let Some(v) = self.target.get(scope)
        {
            return v;
        }
        v8::null(scope).into()
    }

    #[inline]
    pub(crate) fn set_target(&self, scope: &v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) {
        if val.is_null() {
            if self.flag(F_HAS_TARGET) {
                self.target.clear(scope);
                self.set_flag(F_HAS_TARGET, false);
            }
        } else {
            self.target.set(scope, Some(val));
            self.set_flag(F_HAS_TARGET, true);
        }
    }

    #[inline]
    pub(crate) fn current_target<'s>(&self, scope: &v8::PinScope<'s, '_>) -> Local<'s, v8::Value> {
        if self.flag(F_HAS_CURRENT)
            && let Some(v) = self.current_target.get(scope)
        {
            return v;
        }
        v8::null(scope).into()
    }

    #[inline]
    pub(crate) fn set_current_target(
        &self,
        scope: &v8::PinScope<'_, '_>,
        val: Local<'_, v8::Value>,
    ) {
        if val.is_null() {
            if self.flag(F_HAS_CURRENT) {
                self.current_target.clear(scope);
                self.set_flag(F_HAS_CURRENT, false);
            }
        } else {
            self.current_target.set(scope, Some(val));
            self.set_flag(F_HAS_CURRENT, true);
        }
    }

    #[inline]
    pub(crate) fn detail<'s>(&self, scope: &v8::PinScope<'s, '_>) -> Local<'s, v8::Value> {
        if self.flag(F_HAS_DETAIL)
            && let Some(v) = self.detail.get(scope)
        {
            return v;
        }
        v8::null(scope).into()
    }

    #[inline]
    pub(crate) fn set_detail(&self, scope: &v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) {
        if val.is_null() {
            if self.flag(F_HAS_DETAIL) {
                self.detail.clear(scope);
                self.set_flag(F_HAS_DETAIL, false);
            }
        } else {
            self.detail.set(scope, Some(val));
            self.set_flag(F_HAS_DETAIL, true);
        }
    }

    #[inline]
    pub(crate) fn path_val<'s>(
        &self,
        scope: &v8::PinScope<'s, '_>,
    ) -> Option<Local<'s, v8::Value>> {
        if self.flag(F_HAS_PATH_VAL) {
            self.path_val.get(scope)
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn set_path_token(&self, scope: &v8::PinScope<'_, '_>, token: i32) {
        self.path_token.set(token);
        if self.flag(F_HAS_PATH_VAL) {
            self.path_val.clear(scope);
            self.set_flag(F_HAS_PATH_VAL, false);
        }
    }

    #[inline]
    pub(crate) fn clear_path(&self, scope: &v8::PinScope<'_, '_>) {
        self.path_token.set(PATH_TOKEN_NONE);
        if self.flag(F_HAS_PATH_VAL) {
            self.path_val.clear(scope);
            self.set_flag(F_HAS_PATH_VAL, false);
        }
    }

    #[inline]
    pub(crate) fn set_path_val(&self, scope: &v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) {
        self.path_token.set(PATH_TOKEN_NONE);
        if val.is_null() {
            if self.flag(F_HAS_PATH_VAL) {
                self.path_val.clear(scope);
                self.set_flag(F_HAS_PATH_VAL, false);
            }
        } else {
            self.path_val.set(scope, Some(val));
            self.set_flag(F_HAS_PATH_VAL, true);
        }
    }

    #[inline]
    pub(crate) fn set_ui(&self, isolate: &v8::Isolate, ui: &v8::cppgc::UnsafePtr<UiEventCppObj>) {
        self.ui.set(isolate, ui);
    }

    /// Read the attached [`UiEventCppObj`] as a stack-pinned `UnsafePtr`.
    #[inline]
    pub(crate) fn ui_ptr(&self) -> Option<v8::cppgc::UnsafePtr<UiEventCppObj>> {
        // SAFETY: `self.ui` is traced in `EventCppObj::trace`; caller keeps
        // the returned `UnsafePtr` on the stack while the Event wrapper is rooted.
        unsafe { self.ui.get_ptr() }
    }
}

// ---- Stack-pinned handle returned by `state_of` --------------------------

/// Lightweight stack-pinned `Copy` handle to an [`EventCppObj`] on Oilpan's
/// `CppHeap`. Exposes `.get_index(scope, slot)` and `.set_index(scope, slot, v)`
/// matching the prior `Local<v8::Array>` surface for all external WebIDL
/// callers while allowing zero-allocation native Rust flag/field reads inside
/// hot `Event` / `EventTarget` / `UIEvent` paths.
pub(crate) struct EventStateHandle<'a> {
    ptr: NonNull<EventCppObj>,
    _scope: PhantomData<&'a ()>,
}

impl Clone for EventStateHandle<'_> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl Copy for EventStateHandle<'_> {}

impl<'a> EventStateHandle<'a> {
    #[inline]
    pub(crate) fn from_ptr(ptr: v8::cppgc::UnsafePtr<EventCppObj>) -> Self {
        // SAFETY: Oilpan `cppgc` objects are non-moving; `EventStateHandle<'a>`
        // is stack-pinned while the owning `v8::Object` is rooted in `'a`.
        let raw = NonNull::from(unsafe { ptr.as_ref() });
        Self {
            ptr: raw,
            _scope: PhantomData,
        }
    }

    #[inline]
    pub(crate) fn as_ref(&self) -> &EventCppObj {
        // SAFETY: `self` is stack-pinned while the owning JS Event wrapper is
        // rooted in the active HandleScope.
        unsafe { self.ptr.as_ref() }
    }

    #[inline]
    pub(crate) fn flag(self, bit: u32) -> bool {
        self.as_ref().flag(bit)
    }

    #[inline]
    pub(crate) fn set_flag(self, bit: u32, on: bool) {
        self.as_ref().set_flag(bit, on);
    }

    #[inline]
    pub(crate) fn phase(self) -> i32 {
        self.as_ref().phase.get()
    }

    #[inline]
    pub(crate) fn timestamp(self) -> f64 {
        self.as_ref().timestamp.get()
    }

    #[inline]
    pub(crate) fn set_timestamp(self, ts: f64) {
        self.as_ref().timestamp.set(ts);
    }

    #[inline]
    pub(crate) fn ui_ptr(self) -> Option<v8::cppgc::UnsafePtr<UiEventCppObj>> {
        self.as_ref().ui_ptr()
    }

    #[inline]
    pub(crate) fn get_index<'s>(
        self,
        scope: &v8::PinScope<'s, '_>,
        index: u32,
    ) -> Option<Local<'s, v8::Value>> {
        let ev = self.as_ref();
        match index {
            S_TYPE => Some(ev.ty(scope)),
            S_TARGET => Some(ev.target(scope)),
            S_CURRENT => Some(ev.current_target(scope)),
            S_PHASE => Some(v8::Integer::new(scope, ev.phase.get()).into()),
            S_STAMP => Some(v8::Number::new(scope, ev.timestamp.get()).into()),
            S_DETAIL => Some(ev.detail(scope)),
            S_PATH => {
                let tok = ev.path_token.get();
                if tok != PATH_TOKEN_NONE {
                    Some(v8::Integer::new(scope, tok).into())
                } else if let Some(v) = ev.path_val(scope) {
                    Some(v)
                } else {
                    Some(v8::null(scope).into())
                }
            }
            _ => slot_flag_bit(index).map(|bit| v8::Boolean::new(scope, ev.flag(bit)).into()),
        }
    }

    #[inline]
    pub(crate) fn set_index(
        self,
        scope: &v8::PinScope<'_, '_>,
        index: u32,
        val: Local<'_, v8::Value>,
    ) -> Option<bool> {
        let ev = self.as_ref();
        match index {
            S_TYPE => ev.set_ty(scope, val),
            S_TARGET => ev.set_target(scope, val),
            S_CURRENT => ev.set_current_target(scope, val),
            S_PHASE => ev.phase.set(val.int32_value(scope).unwrap_or(0)),
            S_STAMP => ev.timestamp.set(val.number_value(scope).unwrap_or(0.0)),
            S_DETAIL => ev.set_detail(scope, val),
            S_PATH => {
                if val.is_int32() {
                    ev.set_path_token(scope, val.int32_value(scope).unwrap_or(PATH_TOKEN_NONE));
                } else if val.is_null() {
                    ev.clear_path(scope);
                } else {
                    ev.set_path_val(scope, val);
                }
            }
            _ => {
                let bit = slot_flag_bit(index)?;
                ev.set_flag(bit, val.boolean_value(scope));
            }
        }
        Some(true)
    }
}

// ---- Unwrap / wrap / cached templates & keys -----------------------------

#[inline]
pub(crate) fn state_of_val<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    recv: Local<'a, v8::Value>,
) -> Option<EventStateHandle<'a>> {
    let obj = Local::<v8::Object>::try_from(recv).ok()?;
    state_of(scope, obj)
}

/// An object's native `Event` state handle, or `None` when the object is not
/// branded as a native `Event`.
#[inline]
pub(crate) fn state_of<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<EventStateHandle<'a>> {
    // Fast path: direct O(1) Oilpan CppHeapPointer unwrap (zero Private lookup).
    // SAFETY: `TAG_EVENT` is exclusively bound to `EventCppObj`.
    if let Some(ptr) = unsafe { cppgc_bridge::unwrap::<TAG_EVENT, EventCppObj>(scope, obj) } {
        return Some(EventStateHandle::from_ptr(ptr));
    }
    if (obj.is_proxy() || crate::dom_wrapper::has_membrane_objects(scope))
        && let Some(raw) = crate::webidl::core::dispatch::unwrap_membrane_only(scope, obj)
        && !raw.strict_equals(obj.into())
        && let Some(ptr) = unsafe { cppgc_bridge::unwrap::<TAG_EVENT, EventCppObj>(scope, raw) }
    {
        return Some(EventStateHandle::from_ptr(ptr));
    }
    None
}

/// Allocate and wrap a fresh [`EventCppObj`] on API wrapper `this`.
#[inline]
pub(crate) fn wrap_new_event<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'_, v8::Object>,
    flags: u32,
    timestamp: f64,
) -> Option<EventStateHandle<'a>> {
    let ev_obj = EventCppObj::new_empty(flags, timestamp);
    let ptr = cppgc_bridge::alloc_and_wrap::<TAG_EVENT, EventCppObj>(scope, this, ev_obj)?;
    Some(EventStateHandle::from_ptr(ptr))
}

const EV_PROTO_TMPL_CACHE_CAP: usize = 32;

struct EvProtoTmplEntry {
    proto_ptr: *const v8::Object,
    ctx_ptr: *const v8::Context,
    _proto: v8::Global<v8::Object>,
    _ctx: v8::Global<v8::Context>,
    _tmpl: v8::Global<v8::ObjectTemplate>,
    _alloc_fn: v8::Global<v8::Function>,
    tmpl_ptr: *const v8::ObjectTemplate,
}

/// Per-realm MRU cache of `ObjectTemplate(1)` templates pre-bound to event
/// prototypes (`Event.prototype`, `CustomEvent.prototype`, `MouseEvent.prototype`,
/// etc.), eliminating `v8::Object::SetPrototype -> MigrateToMap` on every new
/// event wrapper allocation. Cleared on `DomWrapperTable::clear()` and iframe
/// unload (`remove_iframe_root`).
#[derive(Default)]
pub(crate) struct EvProtoTmplCache {
    entries: Vec<EvProtoTmplEntry>,
}

impl EvProtoTmplCache {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    #[inline]
    fn lookup_ptr(
        &mut self,
        proto: Local<'_, v8::Object>,
        ctx: Local<'_, v8::Context>,
    ) -> Option<*const v8::ObjectTemplate> {
        let proto_ref: &v8::Object = &proto;
        let ctx_ref: &v8::Context = &ctx;
        for i in 0..self.entries.len() {
            let e = &self.entries[i];
            // SAFETY: `proto_ptr` and `ctx_ptr` come from live `v8::Global`s
            // owned by `self.entries` in the same isolate.
            if unsafe { &*e.proto_ptr } == proto_ref && unsafe { &*e.ctx_ptr } == ctx_ref {
                let ptr = e.tmpl_ptr;
                if i != 0 {
                    self.entries.swap(0, i);
                }
                return Some(ptr);
            }
        }
        None
    }

    fn insert(
        &mut self,
        scope: &mut v8::PinScope<'_, '_>,
        proto: Local<'_, v8::Object>,
        ctx: Local<'_, v8::Context>,
        tmpl: Local<'_, v8::ObjectTemplate>,
        alloc_fn: Local<'_, v8::Function>,
    ) -> *const v8::ObjectTemplate {
        if self.entries.len() >= EV_PROTO_TMPL_CACHE_CAP {
            self.entries.pop();
        }
        let g_proto = v8::Global::new(scope, proto);
        let g_ctx = v8::Global::new(scope, ctx);
        let g_tmpl = v8::Global::new(scope, tmpl);
        // SAFETY: `GlobalHandles` slot addresses stay fixed until dropped in `clear()` / eviction.
        let proto_ptr = unsafe { g_proto.open(scope) } as *const v8::Object;
        let ctx_ptr = unsafe { g_ctx.open(scope) } as *const v8::Context;
        let tmpl_ptr = unsafe { g_tmpl.open(scope) } as *const v8::ObjectTemplate;
        self.entries.insert(
            0,
            EvProtoTmplEntry {
                proto_ptr,
                ctx_ptr,
                _proto: g_proto,
                _ctx: g_ctx,
                _tmpl: g_tmpl,
                _alloc_fn: v8::Global::new(scope, alloc_fn),
                tmpl_ptr,
            },
        );
        tmpl_ptr
    }
}

unsafe extern "C" fn cb_ev_proto_alloc(_info: *const v8::FunctionCallbackInfo) {}

/// Allocate a fresh JS API wrapper object (`is_api_wrapper() == true`) with
/// prototype `proto`, using a cached per-prototype `ObjectTemplate(1)` to avoid
/// V8 `Object::SetPrototype -> MigrateToMap` on every new event.
#[inline]
pub(crate) fn new_event_wrapper<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    proto: Local<'_, v8::Value>,
) -> Option<Local<'a, v8::Object>> {
    if let Ok(proto_obj) = Local::<v8::Object>::try_from(proto)
        && !proto_obj.is_proxy()
        && let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope)
    {
        let w_ptr = fp.wrappers.get();
        if !w_ptr.is_null() {
            let cur_ctx = scope.get_current_context();
            // SAFETY: `fp.alive` guarantees `DomWrapperTable` is live on this isolate.
            let tbl = unsafe { &*w_ptr };
            let hit_ptr = tbl.try_borrow().ok().and_then(|t| {
                t.ev_proto_tmpls
                    .try_borrow_mut()
                    .ok()?
                    .lookup_ptr(proto_obj, cur_ctx)
            });
            if let Some(tp) = hit_ptr {
                // SAFETY: `tp` points to a live `v8::Global<ObjectTemplate>` in `ev_proto_tmpls`
                // built with `cb_ev_proto_alloc` (no JS callbacks, cannot re-enter).
                return unsafe { &*tp }.new_instance(scope);
            }
            let ft = v8::FunctionTemplate::builder_raw(cb_ev_proto_alloc).build(scope);
            let inst = ft.instance_template(scope);
            inst.set_internal_field_count(1);
            if let Some(alloc_fn) = ft.get_function(scope) {
                let pk = crate::webidl::core::v8_util::istr(scope, b"prototype");
                if alloc_fn.set(scope, pk.into(), proto_obj.into()) == Some(true) {
                    if let Ok(t) = tbl.try_borrow()
                        && let Ok(mut cache) = t.ev_proto_tmpls.try_borrow_mut()
                    {
                        let _ = cache.insert(scope, proto_obj, cur_ctx, inst, alloc_fn);
                    }
                    return inst.new_instance(scope);
                }
            }
        }
    }
    let cached = if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live.
            let st = unsafe { &*rp };
            let g = st.ev_api_tmpl.borrow();
            g.as_ref().map(|t| Local::new(scope, t))
        } else {
            None
        }
    } else {
        crate::realm_state::with_active_realm_ref(scope, |st| {
            let g = st.ev_api_tmpl.borrow();
            g.as_ref().map(|t| Local::new(scope, t))
        })
        .flatten()
    };
    let tmpl = match cached {
        Some(t) => t,
        None => {
            let ot = v8::ObjectTemplate::new(scope);
            ot.set_internal_field_count(1);
            let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
                *st.ev_api_tmpl.borrow_mut() = Some(v8::Global::new(scope, ot));
            });
            ot
        }
    };
    let obj = tmpl.new_instance(scope)?;
    let _ = obj.set_prototype(scope, proto);
    Some(obj)
}

/// Cached internalized keys `[bubbles, cancelable, composed, detail, isTrusted]`
/// avoiding repeated V8 string-table hashing on every `new Event` / `new CustomEvent`.
#[inline]
pub(crate) fn cached_ev_init_keys<'a>(
    scope: &mut v8::PinScope<'a, '_>,
) -> [Local<'a, v8::String>; 5] {
    let cached = if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live.
            let st = unsafe { &*rp };
            let g = st.ev_init_keys.borrow();
            g.as_ref().map(|arr| {
                [
                    Local::new(scope, &arr[0]),
                    Local::new(scope, &arr[1]),
                    Local::new(scope, &arr[2]),
                    Local::new(scope, &arr[3]),
                    Local::new(scope, &arr[4]),
                ]
            })
        } else {
            None
        }
    } else {
        crate::realm_state::with_active_realm_ref(scope, |st| {
            let g = st.ev_init_keys.borrow();
            g.as_ref().map(|arr| {
                [
                    Local::new(scope, &arr[0]),
                    Local::new(scope, &arr[1]),
                    Local::new(scope, &arr[2]),
                    Local::new(scope, &arr[3]),
                    Local::new(scope, &arr[4]),
                ]
            })
        })
        .flatten()
    };
    if let Some(keys) = cached {
        return keys;
    }
    let keys = [
        crate::webidl::core::v8_util::istr(scope, b"bubbles"),
        crate::webidl::core::v8_util::istr(scope, b"cancelable"),
        crate::webidl::core::v8_util::istr(scope, b"composed"),
        crate::webidl::core::v8_util::istr(scope, b"detail"),
        crate::webidl::core::v8_util::istr(scope, b"isTrusted"),
    ];
    let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
        *st.ev_init_keys.borrow_mut() = Some([
            v8::Global::new(scope, keys[0]),
            v8::Global::new(scope, keys[1]),
            v8::Global::new(scope, keys[2]),
            v8::Global::new(scope, keys[3]),
            v8::Global::new(scope, keys[4]),
        ]);
    });
    keys
}

/// Context-embedder slot storing a 4-element `v8::Array` per `v8::Context`:
/// `[ev_ctor, ev_proto, custom_ev_ctor, ctx_is_trusted_getter]`.
/// Eliminates `priv_get("diting#ev-ctor")`, `priv_get("diting#ev-proto")`, and
/// `g.get_private("diting#ev-ctx-itget")` on hot event construction paths;
/// traced directly by V8 GC (zero `v8::Weak`, zero GC cycle, automatic
/// reclamation when child iframe contexts die).
const CTX_EMBEDDER_SLOT_EV_CACHE: i32 = 1;

struct EvCtxCacheMarker;

#[inline]
fn ctx_for_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Context>> {
    let cur = scope.get_current_context();
    if cur.global(scope).strict_equals(global.into()) {
        return Some(cur);
    }
    let ctx = global.get_creation_context(scope)?;
    ctx.global(scope)
        .strict_equals(global.into())
        .then_some(ctx)
}

#[inline]
fn get_ev_ctx_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Context>,
) -> Option<Local<'s, v8::Array>> {
    ctx.get_slot::<EvCtxCacheMarker>()?;
    ctx.get_embedder_data(scope, CTX_EMBEDDER_SLOT_EV_CACHE)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn ensure_ev_ctx_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Context>,
) -> Option<Local<'s, v8::Array>> {
    if let Some(arr) = get_ev_ctx_arr(scope, ctx) {
        return Some(arr);
    }
    crate::dom_wrapper::fast_ptrs_from_iso(scope)?;
    if ctx == scope.get_current_context() {
        let arr = v8::Array::new(scope, 4);
        ctx.set_embedder_data(CTX_EMBEDDER_SLOT_EV_CACHE, arr.into());
        ctx.set_slot(std::rc::Rc::new(EvCtxCacheMarker));
        return Some(arr);
    }
    {
        let cs = &mut v8::ContextScope::new(scope, ctx);
        let arr = v8::Array::new(cs, 4);
        ctx.set_embedder_data(CTX_EMBEDDER_SLOT_EV_CACHE, arr.into());
    }
    ctx.set_slot(std::rc::Rc::new(EvCtxCacheMarker));
    ctx.get_embedder_data(scope, CTX_EMBEDDER_SLOT_EV_CACHE)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

#[inline]
pub(super) fn cached_ev_ctor_and_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Value>)> {
    let ctx_opt = ctx_for_global(scope, global);
    if let Some(ctx) = ctx_opt
        && let Some(arr) = get_ev_ctx_arr(scope, ctx)
        && let Some(c) = arr.get_index(scope, 0).filter(|v| !v.is_undefined())
        && let Some(p) = arr.get_index(scope, 1).filter(|v| !v.is_undefined())
    {
        return Some((c, p));
    }
    let ctor = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#ev-ctor")?;
    let proto = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#ev-proto")?;
    if let Some(ctx) = ctx_opt
        && let Some(arr) = ensure_ev_ctx_arr(scope, ctx)
    {
        arr.set_index(scope, 0, ctor);
        arr.set_index(scope, 1, proto);
    }
    Some((ctor, proto))
}

#[inline]
pub(super) fn is_direct_event_or_custom_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    ii: usize,
    new_target: Local<'_, v8::Value>,
) -> bool {
    let cur = scope.get_current_context();
    let global = cur.global(scope);
    if ii == 0 {
        return cached_ev_ctor_and_proto(scope, global)
            .is_some_and(|(c, _)| new_target.strict_equals(c));
    }
    if ii == 1 {
        if let Some(arr) = get_ev_ctx_arr(scope, cur)
            && let Some(c) = arr.get_index(scope, 2).filter(|v| !v.is_undefined())
        {
            return new_target.strict_equals(c);
        }
        let ck = crate::webidl::core::v8_util::istr(scope, b"CustomEvent");
        if let Some(c) = global.get(scope, ck.into()).filter(|v| v.is_function()) {
            if let Some(arr) = ensure_ev_ctx_arr(scope, cur) {
                arr.set_index(scope, 2, c);
            }
            return new_target.strict_equals(c);
        }
    }
    false
}

#[inline]
pub(super) fn cached_ctx_is_trusted_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Context>,
) -> Option<Local<'s, v8::Function>> {
    let arr = get_ev_ctx_arr(scope, ctx)?;
    arr.get_index(scope, 3)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
}

#[inline]
pub(super) fn cache_ctx_is_trusted_getter(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Context>,
    gf: Local<'_, v8::Function>,
) {
    if let Some(arr) = ensure_ev_ctx_arr(scope, ctx) {
        arr.set_index(scope, 3, gf.into());
    }
}

// ---- V8 158 Fast API callbacks (Event.prototype) -------------------------

#[inline]
fn throw_illegal(scope: &mut v8::PinScope<'_, '_>) {
    let m = v8::String::new_from_one_byte(
        scope,
        b"Illegal invocation",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let e = v8::Exception::type_error(scope, m);
    scope.throw_exception(e);
}

#[inline]
fn fast_ev_bool_flag(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
    bit: u32,
    invert: bool,
) -> bool {
    diting_runtime::op_reg::guard_v8_boundary(false, || {
        // SAFETY: `options` is valid for the duration of this V8 Fast API call.
        let opts = unsafe { &*options };
        // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
        v8::callback_scope!(unsafe scope, opts);
        let Some(st) = state_of_val(scope, recv) else {
            throw_illegal(scope);
            return false;
        };
        let v = st.flag(bit);
        if invert { !v } else { v }
    })
}

#[inline]
fn fast_ev_void(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
    f: impl for<'s> FnOnce(&mut v8::PinScope<'s, '_>, EventStateHandle<'s>),
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let Some(st) = state_of_val(scope, recv) else {
            throw_illegal(scope);
            return;
        };
        f(scope, st);
    });
}

unsafe extern "C" fn fast_ev_prevent_default(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_ev_void(recv, options, |_scope, st| {
        let f = st.as_ref().flags.get();
        if (f & F_CANCELABLE) != 0 && (f & F_PASSIVE) == 0 {
            st.as_ref().flags.set(f | F_PREVENTED);
        }
    });
}

unsafe extern "C" fn fast_ev_stop_propagation(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_ev_void(recv, options, |_scope, st| {
        st.set_flag(F_STOPPED, true);
    });
}

unsafe extern "C" fn fast_ev_stop_immediate_propagation(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_ev_void(recv, options, |_scope, st| {
        let f = st.as_ref().flags.get();
        st.as_ref().flags.set(f | F_STOPPED | F_IMMEDIATE);
    });
}

unsafe extern "C" fn fast_ev_cancel_bubble_set(
    recv: Local<v8::Value>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_ev_void(recv, options, |scope, st| {
        if val.boolean_value(scope) {
            st.set_flag(F_STOPPED, true);
        }
    });
}

unsafe extern "C" fn fast_ev_return_value_set(
    recv: Local<v8::Value>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_ev_void(recv, options, |scope, st| {
        let f = st.as_ref().flags.get();
        if !val.boolean_value(scope) && (f & F_CANCELABLE) != 0 && (f & F_PASSIVE) == 0 {
            st.as_ref().flags.set(f | F_PREVENTED);
        }
    });
}

unsafe extern "C" fn fast_ev_event_phase_get(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> i32 {
    diting_runtime::op_reg::guard_v8_boundary(0, || {
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let Some(st) = state_of_val(scope, recv) else {
            throw_illegal(scope);
            return 0;
        };
        st.phase()
    })
}

unsafe extern "C" fn fast_ev_time_stamp_get(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> f64 {
    diting_runtime::op_reg::guard_v8_boundary(0.0, || {
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let Some(st) = state_of_val(scope, recv) else {
            throw_illegal(scope);
            return 0.0;
        };
        st.timestamp()
    })
}

const fn ev_cfunc_info(
    ret: v8::fast_api::Type,
    args: &'static [v8::fast_api::CTypeInfo],
) -> SyncCFunctionInfo {
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        ret.as_info(),
        args,
        v8::fast_api::Int64Representation::Number,
    ))
}

const ARGS_0: &[v8::fast_api::CTypeInfo] = &[
    v8::fast_api::Type::V8Value.as_info(),
    v8::fast_api::Type::CallbackOptions.as_info(),
];
const ARGS_1VAL: &[v8::fast_api::CTypeInfo] = &[
    v8::fast_api::Type::V8Value.as_info(),
    v8::fast_api::Type::V8Value.as_info(),
    v8::fast_api::Type::CallbackOptions.as_info(),
];

static INFO_EV_VOID_0: SyncCFunctionInfo = ev_cfunc_info(v8::fast_api::Type::Void, ARGS_0);
static INFO_EV_VOID_1VAL: SyncCFunctionInfo = ev_cfunc_info(v8::fast_api::Type::Void, ARGS_1VAL);
static INFO_EV_BOOL_0: SyncCFunctionInfo = ev_cfunc_info(v8::fast_api::Type::Bool, ARGS_0);
static INFO_EV_I32_0: SyncCFunctionInfo = ev_cfunc_info(v8::fast_api::Type::Int32, ARGS_0);
static INFO_EV_F64_0: SyncCFunctionInfo = ev_cfunc_info(v8::fast_api::Type::Float64, ARGS_0);

macro_rules! def_fast_ev_bool {
    ($($fn_name:ident => $stat_name:ident ($bit:expr, $inv:expr)),* $(,)?) => {
        $(
            unsafe extern "C" fn $fn_name(
                recv: Local<v8::Value>,
                options: *mut v8::fast_api::FastApiCallbackOptions,
            ) -> bool {
                fast_ev_bool_flag(recv, options, $bit, $inv)
            }
            pub(crate) static $stat_name: SyncCFunction =
                SyncCFunction::new($fn_name as *const std::ffi::c_void, &INFO_EV_BOOL_0);
        )*
    };
}

def_fast_ev_bool!(
    fast_ev_bubbles_get => FAST_EV_BUBBLES_GET (F_BUBBLES, false),
    fast_ev_cancelable_get => FAST_EV_CANCELABLE_GET (F_CANCELABLE, false),
    fast_ev_composed_get => FAST_EV_COMPOSED_GET (F_COMPOSED, false),
    fast_ev_default_prevented_get => FAST_EV_DEFAULT_PREVENTED_GET (F_PREVENTED, false),
    fast_ev_return_value_get => FAST_EV_RETURN_VALUE_GET (F_PREVENTED, true),
    fast_ev_cancel_bubble_get => FAST_EV_CANCEL_BUBBLE_GET (F_STOPPED, false),
    fast_ev_is_trusted_get => FAST_EV_IS_TRUSTED_GET (F_TRUSTED, false),
);

static FAST_EV_PREVENT_DEFAULT: SyncCFunction = SyncCFunction::new(
    fast_ev_prevent_default as *const std::ffi::c_void,
    &INFO_EV_VOID_0,
);
static FAST_EV_STOP_PROPAGATION: SyncCFunction = SyncCFunction::new(
    fast_ev_stop_propagation as *const std::ffi::c_void,
    &INFO_EV_VOID_0,
);
static FAST_EV_STOP_IMMEDIATE_PROPAGATION: SyncCFunction = SyncCFunction::new(
    fast_ev_stop_immediate_propagation as *const std::ffi::c_void,
    &INFO_EV_VOID_0,
);
static FAST_EV_CANCEL_BUBBLE_SET: SyncCFunction = SyncCFunction::new(
    fast_ev_cancel_bubble_set as *const std::ffi::c_void,
    &INFO_EV_VOID_1VAL,
);
static FAST_EV_RETURN_VALUE_SET: SyncCFunction = SyncCFunction::new(
    fast_ev_return_value_set as *const std::ffi::c_void,
    &INFO_EV_VOID_1VAL,
);
static FAST_EV_EVENT_PHASE_GET: SyncCFunction = SyncCFunction::new(
    fast_ev_event_phase_get as *const std::ffi::c_void,
    &INFO_EV_I32_0,
);
static FAST_EV_TIME_STAMP_GET: SyncCFunction = SyncCFunction::new(
    fast_ev_time_stamp_get as *const std::ffi::c_void,
    &INFO_EV_F64_0,
);

pub(crate) fn push_event_fast_api_refs(refs: &mut Vec<RawCb>) {
    for cf in [
        &FAST_EV_PREVENT_DEFAULT,
        &FAST_EV_STOP_PROPAGATION,
        &FAST_EV_STOP_IMMEDIATE_PROPAGATION,
        &FAST_EV_CANCEL_BUBBLE_SET,
        &FAST_EV_RETURN_VALUE_SET,
        &FAST_EV_BUBBLES_GET,
        &FAST_EV_CANCELABLE_GET,
        &FAST_EV_COMPOSED_GET,
        &FAST_EV_DEFAULT_PREVENTED_GET,
        &FAST_EV_RETURN_VALUE_GET,
        &FAST_EV_CANCEL_BUBBLE_GET,
        &FAST_EV_IS_TRUSTED_GET,
        &FAST_EV_EVENT_PHASE_GET,
        &FAST_EV_TIME_STAMP_GET,
    ] {
        push_fast_cfunc_refs(refs, cf);
    }
    crate::native::event_target::push_event_target_fast_api_refs(refs);
    crate::webidl::dom::uievent_api::push_uievent_fast_api_refs(refs);
}

#[inline]
pub(crate) fn fast_event_getter_cfunc(ii: usize, name: &str) -> Option<&'static SyncCFunction> {
    if ii != 0 {
        return None;
    }
    match name {
        "bubbles" => Some(&FAST_EV_BUBBLES_GET),
        "cancelable" => Some(&FAST_EV_CANCELABLE_GET),
        "composed" => Some(&FAST_EV_COMPOSED_GET),
        "defaultPrevented" => Some(&FAST_EV_DEFAULT_PREVENTED_GET),
        "eventPhase" => Some(&FAST_EV_EVENT_PHASE_GET),
        "timeStamp" => Some(&FAST_EV_TIME_STAMP_GET),
        "returnValue" => Some(&FAST_EV_RETURN_VALUE_GET),
        "cancelBubble" => Some(&FAST_EV_CANCEL_BUBBLE_GET),
        _ => None,
    }
}

#[inline]
pub(crate) fn fast_event_setter_cfunc(ii: usize, name: &str) -> Option<&'static SyncCFunction> {
    if ii != 0 {
        return None;
    }
    match name {
        "cancelBubble" => Some(&FAST_EV_CANCEL_BUBBLE_SET),
        "returnValue" => Some(&FAST_EV_RETURN_VALUE_SET),
        _ => None,
    }
}

#[inline]
pub(crate) fn fast_event_method_cfunc(ii: usize, name: &str) -> Option<&'static SyncCFunction> {
    if ii != 0 {
        return None;
    }
    match name {
        "preventDefault" => Some(&FAST_EV_PREVENT_DEFAULT),
        "stopPropagation" => Some(&FAST_EV_STOP_PROPAGATION),
        "stopImmediatePropagation" => Some(&FAST_EV_STOP_IMMEDIATE_PROPAGATION),
        _ => None,
    }
}
