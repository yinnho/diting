//! EventTarget as a native interface + the ONE dispatch algorithm
//! (DOM Standard sec 2.9 "dispatch"). Replaces the five-plus hand-rolled JS
//! dispatchers over time; this module is the algorithm, the host-specific
//! parts reach it through a hooks object (see [`Hooks`]).
//!
//! Listener storage: a V8 *private slot* on the target holding
//! `{ type -> [entry, ...] }`, entry = `[callback, capture, passive, once, removed]`.
//! Private slots work on ANY object (plain, global, legacy-JS-built nodes),
//! survive snapshots and are invisible to page reflection - proven by the
//! 2026-10-29 spike (SURFACE.md).
//!
//! Hooks (a JS object registered once at bake time through the one-shot
//! global `__diting_event_hooks_set`, kept in a private slot on the global):
//!   enter()/exit()        bracket around a target's listener loop (the
//!                          `_mtWindow` timer-deferral window)
//!   report(err)           report an uncaught listener exception
//!   parent(target, ev)    next target on the event path, or null
//!   handler(target, ev)   the `onfoo` IDL-attribute handler, if any (the
//!                          core fires it BEFORE the listener loop; a `false`
//!                          return cancels a cancelable event — legacy inline
//!                          `onclick="...return false"` semantics)
//!   origin(target, ev)    once per dispatch, right after the target is
//!                          stamped (mouse offsetX/Y resolution for Nodes)
//!   activationPre(target, type)  before the phases; its return value is an
//!                          opaque token passed back to activationPost
//!                          (the click pre-flip; undefined = no activation)
//!   activationPost(target, ev, token)  dispatch epilogue; a boolean return
//!                          overrides dispatchEvent's result (commit/cancel
//!                          flip, post-click activation)
//!   registered(target, type)  after a listener lands (animation check)
//!   unregistered(target, type)  after a listener leaves — every removal
//!                          path (explicit removeEventListener, once-drain,
//!                          abort-signal cleanup) funnels through the same
//!                          spot, so a JS-side liveness mirror stays exact
//!                          (M4 刀56: MessagePort orphan-drop, MQL pruning)
//!
//! Events are the native [`super::event`] interface; their state (and the
//! brand itself) is the `diting#ev-state` private slot installed by its
//! constructor. Access goes through `EventView` below - the one surface
//! shared with the accessors in `event.rs`.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, FunctionTemplate, Local, PropertyAttribute,
    ReturnValue,
};

type Cb = unsafe extern "C" fn(*const FunctionCallbackInfo);

pub(crate) fn external_refs() -> Vec<v8::ExternalReference> {
    [
        ctor as Cb,
        add as Cb,
        remove as Cb,
        dispatch as Cb,
        when as Cb,
        when_resolve as Cb,
        when_exec as Cb,
        hooks_set as Cb,
        abort_remove as Cb,
        get_listeners as Cb,
    ]
    .into_iter()
    .map(|f| v8::ExternalReference { function: f })
    .collect()
}

// ---- small helpers -------------------------------------------------------

pub(crate) use super::event_target_cdp::has_any_listeners;
pub(super) use super::event_target_cdp::sync_on_handler_listener as sync_on_handler_inner;
use super::event_target_cdp::{get_listeners, maybe_pause_event_listener, order_map};

pub(crate) fn sync_on_handler_listener<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Object>,
    ev_name: &str,
    stored: Local<'a, v8::Value>,
) {
    // Chrome 157 (knife93): the four legacy `onwebkit*` attributes are stored
    // on the object but never fire as event handler listeners.
    if matches!(
        ev_name,
        "webkitanimationend"
            | "webkitanimationiteration"
            | "webkitanimationstart"
            | "webkittransitionend"
    ) {
        return;
    }
    sync_on_handler_inner(scope, this, ev_name, stored);
}

pub(super) fn s<'a>(scope: &mut v8::PinScope<'a, '_, ()>, text: &str) -> Local<'a, v8::String> {
    v8::String::new(scope, text).unwrap()
}

pub(super) fn private<'a>(
    scope: &mut v8::PinScope<'a, '_, ()>,
    name: &str,
) -> Local<'a, v8::Private> {
    let n = s(scope, name);
    v8::Private::for_api(scope, Some(n))
}

fn throw_type(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = s(scope, msg);
    let e = v8::Exception::type_error(scope, m);
    scope.throw_exception(e);
}

fn throw_dom(scope: &mut v8::PinScope<'_, '_>, msg: &str, name: &str) {
    // The native DOMException constructor captured at install time (a page
    // overwriting the global cannot redirect it).
    let global = scope.get_current_context().global(scope);
    let key = private(scope, "diting#dom-exception");
    let ctor = global
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    if let Some(c) = ctor {
        let (m, n) = (s(scope, msg), s(scope, name));
        if let Some(e) = c.new_instance(scope, &[m.into(), n.into()]) {
            scope.throw_exception(e.into());
            return;
        }
    }
    throw_type(scope, msg);
}

fn hooks<'a>(scope: &mut v8::PinScope<'a, '_>) -> Option<Local<'a, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let key = private(scope, "diting#event-hooks");
    global
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn hook_fn<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    h: Local<'a, v8::Object>,
    name: &str,
) -> Option<Local<'a, v8::Function>> {
    let k = s(scope, name);
    h.get(scope, k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
}

/// `this` for the EventTarget methods: undefined/null -> the global (a bare
/// `addEventListener(...)` in a classic script); an object must have
/// EventTarget.prototype in its chain (so `{}` is an illegal invocation).
pub(super) fn receiver<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Value>,
) -> Option<Local<'a, v8::Object>> {
    if this.is_undefined() || this.is_null() {
        return Some(scope.get_current_context().global(scope));
    }
    let obj = Local::<v8::Object>::try_from(this).ok()?;
    let global = scope.get_current_context().global(scope);
    let key = private(scope, "diting#et-proto");
    let et_proto = global.get_private(scope, key)?;
    let mut cur = obj.get_prototype(scope);
    while let Some(p) = cur {
        if p.strict_equals(et_proto) {
            return Some(obj);
        }
        cur = Local::<v8::Object>::try_from(p)
            .ok()
            .and_then(|o| o.get_prototype(scope));
    }
    // The global object itself has window's prototype chain through a proxy;
    // accept it explicitly.
    if obj.strict_equals(global.into()) {
        return Some(obj);
    }
    // JSProxies (form elements ride the named-access proxy): the C++
    // get_prototype answers null for them — the [[Prototype]] lives on the
    // target behind the trap. Pierce with the JS-level Object.getPrototypeOf,
    // captured at install so a page overwrite cannot redirect the check.
    let okey = private(scope, "diting#object");
    let object = global
        .get_private(scope, okey)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let gk = s(scope, "getPrototypeOf");
    let gop = object
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let u = v8::undefined(scope);
    let mut cur = gop.call(scope, u.into(), &[this]);
    for _ in 0..64 {
        let p = cur?;
        if p.is_null() || p.is_undefined() {
            break;
        }
        if p.strict_equals(et_proto) {
            return Some(obj);
        }
        let po = Local::<v8::Object>::try_from(p).ok()?;
        cur = gop.call(scope, u.into(), &[po.into()]);
    }
    None
}

// ---- listener store ------------------------------------------------------

pub(super) const E_CB: u32 = 0;
pub(super) const E_CAPTURE: u32 = 1;
pub(super) const E_PASSIVE: u32 = 2;
pub(super) const E_ONCE: u32 = 3;
pub(super) const E_REMOVED: u32 = 4;
const E_INCUMBENT: u32 = 5;
pub(super) const E_WORLD: u32 = 6;
pub(super) const E_ON_PROP: u32 = 7;

pub(super) fn current_iso_world(scope: &mut v8::PinScope<'_, '_>) -> i32 {
    let global = scope.get_current_context().global(scope);
    let k = s(scope, "__diting_current_iso_world");
    global
        .get(scope, k.into())
        .filter(|v| v.is_number())
        .and_then(|v| v.int32_value(scope))
        .filter(|&w| w > 0)
        .unwrap_or(0)
}

pub(super) fn current_incumbent<'a>(scope: &mut v8::PinScope<'a, '_>) -> Local<'a, v8::Value> {
    let global = scope.get_current_context().global(scope);
    let cont = scope.get_continuation_preserved_embedder_data();
    if cont.is_object() && !cont.is_null() && !cont.strict_equals(global.into()) {
        return cont;
    }
    let ik = s(scope, "__diting_incumbentWindow");
    global
        .get(scope, ik.into())
        .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(global.into()))
        .unwrap_or_else(|| v8::undefined(scope).into())
}

pub(crate) fn stamp_incumbent_on_handler(
    scope: &mut v8::PinScope<'_, '_>,
    handler: Local<'_, v8::Value>,
) {
    let Ok(ho) = Local::<v8::Object>::try_from(handler) else {
        return;
    };
    let inc = current_incumbent(scope);
    if !inc.is_undefined() {
        let key = private(scope, "diting#incumbent");
        ho.set_private(scope, key, inc);
    }
}

fn handler_incumbent<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    handler: Local<'a, v8::Object>,
    target: Local<'a, v8::Object>,
) -> Option<Local<'a, v8::Value>> {
    let key = private(scope, "diting#incumbent");
    if let Some(inc) = handler
        .get_private(scope, key)
        .filter(|v| v.is_object() && !v.is_null())
    {
        return Some(inc);
    }
    let global = scope.get_current_context().global(scope);
    if !target.strict_equals(global.into()) {
        let fe_k = s(scope, "frameElement");
        let u_k = s(scope, "_url");
        if target.has_own_property(scope, fe_k.into()) == Some(true)
            && target.has_own_property(scope, u_k.into()) == Some(true)
        {
            return Some(target.into());
        }
    }
    None
}

pub(super) fn store<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    create: bool,
) -> Option<Local<'a, v8::Object>> {
    let key = private(scope, "diting#et-listeners");
    if let Some(o) = target
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(o);
    }
    if !create {
        return None;
    }
    let o = v8::Object::with_prototype_and_properties(scope, v8::null(scope).into(), &[], &[]);
    target.set_private(scope, key, o.into());
    Some(o)
}

pub(super) fn list<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    st: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    create: bool,
) -> Option<Local<'a, v8::Array>> {
    if let Some(a) = st
        .get(scope, ty.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        return Some(a);
    }
    if !create {
        return None;
    }
    let a = v8::Array::new(scope, 0);
    st.set(scope, ty.into(), a.into());
    Some(a)
}

pub(super) fn flag<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    entry: Local<'a, v8::Array>,
    i: u32,
) -> bool {
    entry
        .get_index(scope, i)
        .map(|v| v.is_true())
        .unwrap_or(false)
}

/// Parsed addEventListener / removeEventListener options.
struct Opts<'a> {
    capture: bool,
    passive: Option<bool>,
    once: bool,
    signal: Option<Local<'a, v8::Value>>,
}

/// Web IDL: `(AddEventListenerOptions or boolean) options`. Dictionary members
/// are read in lexicographic order (capture, once, passive, signal), once each.
fn parse_options<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    v: Local<'a, v8::Value>,
    prefix: &str,
    want_signal: bool,
) -> Option<Opts<'a>> {
    let mut o = Opts {
        capture: false,
        passive: None,
        once: false,
        signal: None,
    };
    if v.is_undefined() || v.is_null() {
        return Some(o);
    }
    if let Ok(d) = Local::<v8::Object>::try_from(v) {
        let get = |scope: &mut v8::PinScope<'a, '_>, n: &str| {
            let k = s(scope, n);
            d.get(scope, k.into())
        };
        o.capture = get(scope, "capture")?.boolean_value(scope);
        if want_signal {
            o.once = get(scope, "once")?.boolean_value(scope);
            let pv = get(scope, "passive")?;
            if !pv.is_undefined() {
                o.passive = Some(pv.boolean_value(scope));
            }
            let sig = get(scope, "signal")?;
            if !sig.is_undefined() {
                if Local::<v8::Object>::try_from(sig).is_err() {
                    throw_type(scope, &format!("{prefix}: Failed to read the 'signal' property from 'AddEventListenerOptions': Failed to convert value to 'AbortSignal'."));
                    return None;
                }
                o.signal = Some(sig);
            }
        }
    } else {
        o.capture = v.boolean_value(scope);
    }
    Some(o)
}

fn same_cb<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    e: Local<'a, v8::Array>,
    cb: Local<'a, v8::Value>,
    capture: bool,
) -> bool {
    let c = e.get_index(scope, E_CB);
    flag(scope, e, E_CAPTURE) == capture && c.map(|c| c.strict_equals(cb)).unwrap_or(false)
}

fn add_entry<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    cb: Local<'a, v8::Value>,
    o: &Opts<'a>,
) -> Option<Local<'a, v8::Array>> {
    let st = store(scope, target, true)?;
    let l = list(scope, st, ty, true)?;
    for i in 0..l.length() {
        if let Some(e) = l
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if !flag(scope, e, E_ON_PROP) && same_cb(scope, e, cb, o.capture) {
                return None;
            }
        }
    }
    if let Some(om) = order_map(scope, target, true) {
        if !om.has(scope, ty.into()).unwrap_or(false) {
            let tv = v8::Boolean::new(scope, true);
            let _ = om.set(scope, ty.into(), tv.into());
        }
    }
    let b = |scope: &mut v8::PinScope<'a, '_>, x: bool| -> Local<'a, v8::Value> {
        v8::Boolean::new(scope, x).into()
    };
    let iso_world = current_iso_world(scope);
    let world: Local<'a, v8::Value> = v8::Integer::new(scope, iso_world).into();
    let (cap, pas, onc, rem, inc, on_p) = (
        b(scope, o.capture),
        b(scope, o.passive.unwrap_or(false)),
        b(scope, o.once),
        b(scope, false),
        current_incumbent(scope),
        b(scope, false),
    );
    let entry = v8::Array::new_with_elements(scope, &[cb, cap, pas, onc, rem, inc, world, on_p]);
    let n = l.length();
    l.set_index(scope, n, entry.into());
    Some(entry)
}

fn remove_entry<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    cb: Local<'a, v8::Value>,
    capture: bool,
) {
    let Some(st) = store(scope, target, false) else {
        return;
    };
    let Some(l) = list(scope, st, ty, false) else {
        return;
    };
    for i in 0..l.length() {
        let Some(e) = l
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        if !flag(scope, e, E_ON_PROP) && same_cb(scope, e, cb, capture) {
            let t = v8::Boolean::new(scope, true);
            e.set_index(scope, E_REMOVED, t.into());
            // rebuild without the removed entry (in-flight dispatch iterates a snapshot)
            let keep = v8::Array::new(scope, 0);
            let mut n = 0;
            for j in 0..l.length() {
                if j == i {
                    continue;
                }
                if let Some(x) = l.get_index(scope, j) {
                    keep.set_index(scope, n, x);
                    n += 1;
                }
            }
            if n == 0 {
                let _ = st.delete(scope, ty.into());
                if let Some(om) = order_map(scope, target, false) {
                    let _ = om.delete(scope, ty.into());
                }
            } else {
                st.set(scope, ty.into(), keep.into());
            }
            // Host mirror of `registered` (M4 刀56): every removal path funnels
            // through here — explicit removeEventListener, once-drain during a
            // dispatch, abort-signal cleanup — so JS-side listener liveness
            // bookkeeping (MessagePort orphan-drop, MediaQueryList registry
            // pruning) stays exact without the registry itself being visible.
            let h = hooks(scope);
            if let Some(h) = h {
                if let Some(f) = hook_fn(scope, h, "unregistered") {
                    let u = v8::undefined(scope);
                    f.call(scope, u.into(), &[target.into(), ty.into()]);
                }
            }
            return;
        }
    }
}

// ---- constructors / methods ---------------------------------------------

unsafe extern "C" fn ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type(scope, "Failed to construct 'EventTarget': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
    }
}

unsafe extern "C" fn add(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let prefix = "Failed to execute 'addEventListener' on 'EventTarget'";
    let Some(target) = receiver(scope, args.this().into()) else {
        throw_type(scope, "Illegal invocation");
        return;
    };
    if args.length() < 2 {
        throw_type(
            scope,
            &format!(
                "{prefix}: 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    if args.get(0).is_symbol() {
        throw_type(
            scope,
            &format!("{prefix}: Cannot convert a Symbol value to a string"),
        );
        return;
    }
    let Some(ty) = args.get(0).to_string(scope) else {
        return;
    };
    let cb = args.get(1);
    if !(cb.is_object() || cb.is_null() || cb.is_undefined()) {
        throw_type(
            scope,
            &format!("{prefix}: parameter 2 is not of type 'Object'."),
        );
        return;
    }
    let Some(mut o) = parse_options(scope, args.get(2), prefix, true) else {
        return;
    };
    if cb.is_null() || cb.is_undefined() {
        return;
    } // EventListener? - inert registration
    if o.passive.is_none() {
        let ty_s = ty.to_rust_string_lossy(scope);
        if crate::webidl::event_hooks_d1j::is_default_passive_target(scope, target, &ty_s) {
            o.passive = Some(true);
        }
    }
    // already-aborted signal: do not register
    if let Some(sig) = o.signal {
        if let Ok(so) = Local::<v8::Object>::try_from(sig) {
            let k = s(scope, "aborted");
            if so
                .get(scope, k.into())
                .map(|v| v.is_true())
                .unwrap_or(false)
            {
                return;
            }
        }
    }
    if add_entry(scope, target, ty, cb, &o).is_none() {
        return;
    }
    // Host observation of registrations (the animation check: a listener for
    // an animation* type is the practical signal a page cares about
    // markup-declared animations no mutation hook can see).
    let h = hooks(scope);
    if let Some(h) = h {
        if let Some(f) = hook_fn(scope, h, "registered") {
            let u = v8::undefined(scope);
            f.call(scope, u.into(), &[target.into(), ty.into()]);
        }
    }
    if let Some(sig) = o.signal {
        // remove on abort: a per-listener native function, registered through
        // the signal's own addEventListener (once).
        let data = v8::Array::new_with_elements(
            scope,
            &[
                target.into(),
                ty.into(),
                cb,
                v8::Boolean::new(scope, o.capture).into(),
            ],
        );
        let f = FunctionTemplate::builder_raw(abort_remove)
            .data(data.into())
            .build(scope)
            .get_function(scope);
        if let (Ok(so), Some(f)) = (Local::<v8::Object>::try_from(sig), f) {
            let k = s(scope, "addEventListener");
            if let Some(add_fn) = so
                .get(scope, k.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let opts = v8::Object::new(scope);
                let ok = s(scope, "once");
                let t = v8::Boolean::new(scope, true);
                opts.set(scope, ok.into(), t.into());
                let ab = s(scope, "abort");
                add_fn.call(scope, so.into(), &[ab.into(), f.into(), opts.into()]);
            }
        }
    }
}

unsafe extern "C" fn abort_remove(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(d) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(t), Some(ty), Some(cb), Some(cap)) = (
        d.get_index(scope, 0),
        d.get_index(scope, 1),
        d.get_index(scope, 2),
        d.get_index(scope, 3),
    ) else {
        return;
    };
    if let (Ok(t), Ok(ty)) = (
        Local::<v8::Object>::try_from(t),
        Local::<v8::String>::try_from(ty),
    ) {
        remove_entry(scope, t, ty, cb, cap.is_true());
    }
}

unsafe extern "C" fn remove(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let prefix = "Failed to execute 'removeEventListener' on 'EventTarget'";
    let Some(target) = receiver(scope, args.this().into()) else {
        throw_type(scope, "Illegal invocation");
        return;
    };
    if args.length() < 2 {
        throw_type(
            scope,
            &format!(
                "{prefix}: 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    if args.get(0).is_symbol() {
        throw_type(
            scope,
            &format!("{prefix}: Cannot convert a Symbol value to a string"),
        );
        return;
    }
    let Some(ty) = args.get(0).to_string(scope) else {
        return;
    };
    let cb = args.get(1);
    if !(cb.is_object() || cb.is_null() || cb.is_undefined()) {
        throw_type(
            scope,
            &format!("{prefix}: parameter 2 is not of type 'Object'."),
        );
        return;
    }
    let Some(o) = parse_options(scope, args.get(2), prefix, false) else {
        return;
    };
    if cb.is_null() || cb.is_undefined() {
        return;
    }
    remove_entry(scope, target, ty, cb, o.capture);
}

// ---- Event access (the only place dispatch touches event state) ---------

use super::event::{
    state_of, S_BUBBLES, S_CANCELABLE, S_CURRENT, S_DISPATCHED, S_IMMEDIATE, S_PASSIVE, S_PATH,
    S_PATH_DONE, S_PHASE, S_PREVENTED, S_STOPPED, S_TARGET, S_TRUSTED, S_TYPE, S_UNINITIALIZED,
    S_WAS_DISPATCHED,
};

/// A branded event, viewed as its state array. Invariants are event.rs':
/// slot presence is the brand, indices are the `S_*` constants.
struct EventView<'a> {
    obj: Local<'a, v8::Object>,
    st: Local<'a, v8::Array>,
}

impl<'a> EventView<'a> {
    fn new(scope: &mut v8::PinScope<'a, '_>, obj: Local<'a, v8::Object>) -> Option<Self> {
        state_of(scope, obj).map(|st| EventView { obj, st })
    }
    fn get(&self, scope: &mut v8::PinScope<'a, '_>, i: u32) -> Local<'a, v8::Value> {
        self.st
            .get_index(scope, i)
            .unwrap_or_else(|| v8::undefined(scope).into())
    }
    fn set(&self, scope: &mut v8::PinScope<'a, '_>, i: u32, v: Local<'a, v8::Value>) {
        self.st.set_index(scope, i, v);
    }
    fn truthy(&self, scope: &mut v8::PinScope<'a, '_>, i: u32) -> bool {
        self.get(scope, i).is_true()
    }
    fn set_bool(&self, scope: &mut v8::PinScope<'a, '_>, i: u32, v: bool) {
        self.set(scope, i, v8::Boolean::new(scope, v).into());
    }
    fn set_phase(
        &self,
        scope: &mut v8::PinScope<'a, '_>,
        phase: i32,
        current: Local<'a, v8::Value>,
    ) {
        let p = v8::Integer::new(scope, phase);
        self.set(scope, S_PHASE, p.into());
        self.set(scope, S_CURRENT, current);
    }
}

fn stamp_caught_err_loc<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    err: Local<'a, v8::Value>,
    msg_opt: Option<Local<'a, v8::Message>>,
) {
    let (Ok(err_obj), Some(m)) = (Local::<v8::Object>::try_from(err), msg_opt) else {
        return;
    };
    let fk = private(scope, "diting#err_file");
    if err_obj
        .get_private(scope, fk)
        .is_some_and(|v| v.is_string() && v.boolean_value(scope))
    {
        return;
    }
    if let Some(res) = m
        .get_script_resource_name(scope)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "<anonymous>" && s != "undefined")
    {
        let fv = s(scope, &res);
        let _ = err_obj.set_private(scope, fk, fv.into());
    }
    let line = (m.get_line_number(scope).unwrap_or(1) as i32).max(1);
    let col = (m.get_start_column() as i32 + 1).max(1);
    let lk = private(scope, "diting#err_line");
    let ck = private(scope, "diting#err_col");
    let lv = v8::Integer::new(scope, line);
    let cv = v8::Integer::new(scope, col);
    let _ = err_obj.set_private(scope, lk, lv.into());
    let _ = err_obj.set_private(scope, ck, cv.into());
}

fn report<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    h: Option<Local<'a, v8::Object>>,
    err: Local<'a, v8::Value>,
) {
    if let Some(h) = h {
        if let Some(f) = hook_fn(scope, h, "report") {
            let u = v8::undefined(scope);
            f.call(scope, u.into(), &[err]);
        }
    }
}

/// Run the listeners of `target` registered for the event's type that match
/// `phase`. `capture_pass`: Some(true) = only capture listeners, Some(false)
/// = only non-capture, None never happens.
fn invoke<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    h: Option<Local<'a, v8::Object>>,
    ev: &EventView<'a>,
    target: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    phase: i32,
    capture_pass: bool,
) {
    // Listener bookkeeping is optional here: DOM §2.9's inner invoke stamps
    // phase/currentTarget and fires the event handler IDL attribute
    // (`target.onfoo`) even when ZERO listeners are registered — a target no
    // addEventListener ever touched still runs its on* leg (`<body onload>`
    // pages register no window 'load' listeners at all).
    let l = store(scope, target, false).and_then(|st| list(scope, st, ty, false));
    // Spec: iterate a clone; listeners added during the walk do not run,
    // removed ones (flag) are skipped.
    let snapshot: Vec<Local<'a, v8::Array>> = match l {
        Some(l) => {
            let n = l.length();
            (0..n)
                .filter_map(|i| {
                    l.get_index(scope, i)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                })
                .collect()
        }
        None => Vec::new(),
    };
    ev.set_phase(scope, phase, target.into());
    // `window.onerror` keeps the legacy hook path: 5-argument spreading
    // `(message, source, line, col, error)` and its no-re-entry guard live in
    // the hook. Other targets (e.g. Worker.onerror) use registration-order
    // synced IDL listeners.
    let legacy_on_handler = ty.to_rust_string_lossy(scope) == "error"
        && target.strict_equals(scope.get_current_context().global(scope).into());
    let has_synced_on_prop = !legacy_on_handler
        && snapshot
            .iter()
            .any(|e| flag(scope, *e, E_ON_PROP) && !flag(scope, *e, E_REMOVED));
    // Fallback for event handler IDL attributes (`target.onfoo` or inline
    // HTML attributes) that were not registered via `sync_on_handler_listener`.
    if !capture_pass && !has_synced_on_prop && !ev.truthy(scope, S_IMMEDIATE) {
        if let Some((h_obj, hf)) =
            h.and_then(|h_obj| hook_fn(scope, h_obj, "handler").map(|hf| (h_obj, hf)))
        {
            let evv: Local<v8::Value> = ev.obj.into();
            if let Some(handler) = hf
                .call(scope, h_obj.into(), &[target.into(), evv])
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let inc_override = handler_incumbent(scope, handler.into(), target);
                let global = scope.get_current_context().global(scope);
                let ik = s(scope, "__diting_incumbentWindow");
                let prev_inc = inc_override.map(|inc| {
                    let prev_prop = global
                        .get(scope, ik.into())
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let prev_cont = scope.get_continuation_preserved_embedder_data();
                    global.set(scope, ik.into(), inc);
                    scope.set_continuation_preserved_embedder_data(inc);
                    (prev_prop, prev_cont)
                });
                {
                    v8::tc_scope!(let tc, scope);
                    maybe_pause_event_listener(tc, target, ty, handler.into());
                    let ret = handler.call(tc, target.into(), &[evv]);
                    // Legacy event-handler semantics: `return false` from an
                    // on*/inline handler cancels a cancelable event (the inline
                    // `onclick="...; return false"` contract).
                    if let Some(r) = ret {
                        if r.is_boolean()
                            && !r.is_true()
                            && ev.truthy(tc, S_CANCELABLE)
                            && !ev.truthy(tc, S_PASSIVE)
                        {
                            ev.set_bool(tc, S_PREVENTED, true);
                        }
                    }
                    if tc.has_caught() && !tc.has_terminated() {
                        if let Some(exc) = tc.exception() {
                            let msg = tc.message();
                            stamp_caught_err_loc(tc, exc, msg);
                            report(tc, h, exc);
                        }
                        tc.reset();
                    }
                }
                if let Some((prev_prop, prev_cont)) = prev_inc {
                    global.set(scope, ik.into(), prev_prop);
                    scope.set_continuation_preserved_embedder_data(prev_cont);
                }
            }
        }
    }
    if let Some(h) = h {
        if let Some(f) = hook_fn(scope, h, "enter") {
            let u = v8::undefined(scope);
            f.call(scope, u.into(), &[]);
        }
    }
    for e in snapshot {
        if flag(scope, e, E_REMOVED) || flag(scope, e, E_CAPTURE) != capture_pass {
            continue;
        }
        let is_on_prop = flag(scope, e, E_ON_PROP);
        if is_on_prop && legacy_on_handler {
            continue;
        }
        if !is_on_prop && flag(scope, e, E_ONCE) {
            remove_entry_by(scope, target, ty, e);
        }
        let passive = flag(scope, e, E_PASSIVE);
        if passive {
            ev.set_bool(scope, S_PASSIVE, true);
        }
        let Some(cb) = e.get_index(scope, E_CB) else {
            continue;
        };
        let inc_override = e
            .get_index(scope, E_INCUMBENT)
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| {
                Local::<v8::Object>::try_from(cb)
                    .ok()
                    .and_then(|co| handler_incumbent(scope, co, target))
            });
        let global = scope.get_current_context().global(scope);
        let ik = s(scope, "__diting_incumbentWindow");
        let prev_inc = inc_override.map(|inc| {
            let prev_prop = global
                .get(scope, ik.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            let prev_cont = scope.get_continuation_preserved_embedder_data();
            global.set(scope, ik.into(), inc);
            scope.set_continuation_preserved_embedder_data(inc);
            (prev_prop, prev_cont)
        });
        {
            v8::tc_scope!(let tc, scope);
            let recv: Local<v8::Value> = target.into();
            // listeners receive the EVENT OBJECT itself — the state array is
            // engine-internal storage and must never leak into page hands.
            let evv: Local<v8::Value> = ev.obj.into();
            if let Ok(f) = Local::<v8::Function>::try_from(cb) {
                maybe_pause_event_listener(tc, target, ty, cb);
                let ret = f.call(tc, recv, &[evv]);
                if is_on_prop {
                    if let Some(r) = ret {
                        if r.is_boolean()
                            && !r.is_true()
                            && ev.truthy(tc, S_CANCELABLE)
                            && !ev.truthy(tc, S_PASSIVE)
                        {
                            ev.set_bool(tc, S_PREVENTED, true);
                        }
                    }
                }
            } else if let Ok(o) = Local::<v8::Object>::try_from(cb) {
                let k = s(tc, "handleEvent");
                match o
                    .get(tc, k.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    Some(hf) => {
                        maybe_pause_event_listener(tc, target, ty, cb);
                        hf.call(tc, o.into(), &[evv]);
                    }
                    None => {
                        if !tc.has_caught() {
                            let m = s(tc, "Failed to execute 'handleEvent' on 'EventListener': The provided callback is not callable.");
                            let ex = v8::Exception::type_error(tc, m);
                            tc.throw_exception(ex);
                        }
                    }
                }
            }
            if tc.has_caught() && !tc.has_terminated() {
                if let Some(exc) = tc.exception() {
                    let msg = tc.message();
                    stamp_caught_err_loc(tc, exc, msg);
                    report(tc, h, exc);
                }
                tc.reset();
            }
        }
        if let Some((prev_prop, prev_cont)) = prev_inc {
            global.set(scope, ik.into(), prev_prop);
            scope.set_continuation_preserved_embedder_data(prev_cont);
        }
        if passive {
            ev.set_bool(scope, S_PASSIVE, false);
        }
        if ev.truthy(scope, S_IMMEDIATE) {
            break;
        }
    }
    if let Some(h) = h {
        if let Some(f) = hook_fn(scope, h, "exit") {
            let u = v8::undefined(scope);
            f.call(scope, u.into(), &[]);
        }
    }
}

fn remove_entry_by<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    entry: Local<'a, v8::Array>,
) {
    if let (Some(cb), cap) = (entry.get_index(scope, E_CB), flag(scope, entry, E_CAPTURE)) {
        remove_entry(scope, target, ty, cb, cap);
    }
}

unsafe extern "C" fn dispatch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let prefix = "Failed to execute 'dispatchEvent' on 'EventTarget'";
    let Some(target) = receiver(scope, args.this().into()) else {
        throw_type(scope, "Illegal invocation");
        return;
    };
    if args.length() < 1 {
        throw_type(
            scope,
            &format!("{prefix}: 1 argument required, but only 0 present."),
        );
        return;
    }
    let h = hooks(scope);
    let evv = args.get(0);
    let Ok(evo) = Local::<v8::Object>::try_from(evv) else {
        throw_type(
            scope,
            &format!("{prefix}: parameter 1 is not of type 'Event'."),
        );
        return;
    };
    // The brand check is native: the event state private slot. A page
    // cannot forge it (no for_api symbols from script), so `{}` and other
    // look-alikes are rejected exactly like Chrome.
    let Some(ev) = EventView::new(scope, evo) else {
        throw_type(
            scope,
            &format!("{prefix}: parameter 1 is not of type 'Event'."),
        );
        return;
    };
    if ev.truthy(scope, S_DISPATCHED) {
        throw_dom(
            scope,
            &format!("{prefix}: The event is already being dispatched."),
            "InvalidStateError",
        );
        return;
    }
    if ev.truthy(scope, S_UNINITIALIZED) {
        throw_dom(
            scope,
            &format!("{prefix}: The event provided is uninitialized."),
            "InvalidStateError",
        );
        return;
    }
    if ev.truthy(scope, S_WAS_DISPATCHED) {
        ev.set_bool(scope, S_TRUSTED, false);
    }
    ev.set_bool(scope, S_WAS_DISPATCHED, true);
    ev.set_bool(scope, S_DISPATCHED, true);

    let ty = match ev.get(scope, S_TYPE).to_string(scope) {
        Some(t) => t,
        None => return,
    };
    ev.set(scope, S_TARGET, target.into());
    // (刀93) Chrome: a synthetic `unload` dispatch fires NOTHING. Unload
    // listeners live in Chrome's separate unload registry — window, document,
    // a div, a bare EventTarget, all zero on dispatchEvent (k93-fire3) — and
    // the onunload handler attribute is equally dead (k93-fire2 ul.hdl=0);
    // only the real page-unload pipeline reads that registry. The dispatch
    // itself still runs: target stamp, epilogue resets, true return.
    let dead_unload = {
        let u: Local<v8::Value> = s(scope, "unload").into();
        let t: Local<v8::Value> = ty.into();
        t.strict_equals(u)
    };
    let mut flip: Option<Local<v8::Value>> = None;
    let mut clear_targets = false;
    let mut final_rel_override: Option<Local<v8::Object>> = None;
    if !dead_unload {
        // #335: window.event via private slot `diting#current-event` so
        // `[Replaceable]` author overrides (`window.event = ...`) are never
        // clobbered, workers never gain `self.event`, and shadow-tree listeners
        // observe `undefined`.
        let global = scope.get_current_context().global(scope);
        let wkey = s(scope, "Window");
        let has_win_event = global.has_own_property(scope, wkey.into()) == Some(true);
        let cur_ev_key = private(scope, "diting#current-event");
        let prev_event: v8::Local<v8::Value> = if has_win_event {
            let p = global
                .get_private(scope, cur_ev_key)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let _ = global.set_private(scope, cur_ev_key, evo.into());
            p
        } else {
            v8::undefined(scope).into()
        };
        let orig_target_in_shadow =
            crate::webidl::event_hooks_d1j::is_in_shadow_tree(scope, target);
        // Origin observation: fires once per dispatch, right after the target is
        // stamped (mouse offsetX/Y resolution for Nodes).
        if let Some(h) = h {
            if let Some(f) = hook_fn(scope, h, "origin") {
                let u = v8::undefined(scope);
                f.call(scope, u.into(), &[target.into(), evo.into()]);
            }
        }

        // event path: target first, then ancestors through the parent hook
        let mut path: Vec<Local<v8::Object>> = vec![target];
        if let Some(pf) = h.and_then(|h| hook_fn(scope, h, "parent")) {
            let mut cur = target;
            for _ in 0..4096 {
                let u = v8::undefined(scope);
                let next = pf.call(scope, u.into(), &[cur.into(), evo.into(), target.into()]);
                match next.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
                    Some(n) => {
                        path.push(n);
                        cur = n;
                    }
                    None => break,
                }
            }
        }
        let has_shadow = orig_target_in_shadow
            || crate::webidl::event_hooks_d1j::path_has_shadow_root(scope, &path);
        if !orig_target_in_shadow {
            final_rel_override =
                crate::webidl::event_hooks_d1j::pre_dispatch_retarget_related(scope, evo, target);
        }
        // Snapshot per-entry shadow membership before any listener moves nodes.
        let path_in_shadow: Vec<bool> = if has_shadow {
            path.iter()
                .map(|&n| crate::webidl::event_hooks_d1j::is_in_shadow_tree(scope, n))
                .collect()
        } else {
            Vec::new()
        };
        if has_shadow {
            if let Some(&last_item) = path.last() {
                let last_rt =
                    crate::webidl::event_hooks_d1j::retarget_for_current(scope, target, last_item);
                clear_targets = crate::webidl::event_hooks_d1j::is_in_shadow_tree(scope, last_rt);
            }
        }
        // the path is the event's composedPath() for the duration of the dispatch
        let path_arr: Local<v8::Value> = {
            let elems: Vec<Local<v8::Value>> = path.iter().map(|o| (*o).into()).collect();
            v8::Array::new_with_elements(scope, &elems).into()
        };
        ev.set(scope, S_PATH, path_arr);
        ev.set_bool(scope, S_PATH_DONE, false);
        // Activation pre-pass (the click pre-flip): an opaque token handed back
        // to activationPost in the epilogue. undefined = no activation arm.
        flip = h
            .and_then(|h| hook_fn(scope, h, "activationPre"))
            .and_then(|f| {
                let u = v8::undefined(scope);
                f.call(scope, u.into(), &[target.into(), ty.into()])
            })
            .filter(|v| !v.is_undefined() && !v.is_null());

        if !has_shadow {
            // capture phase: root first
            for i in (1..path.len()).rev() {
                if ev.truthy(scope, S_STOPPED) {
                    break;
                }
                invoke(scope, h, &ev, path[i], ty, 1, true);
            }
            // target: capture listeners, then bubble listeners
            if !ev.truthy(scope, S_STOPPED) {
                invoke(scope, h, &ev, path[0], ty, 2, true);
            }
            if !ev.truthy(scope, S_STOPPED) {
                invoke(scope, h, &ev, path[0], ty, 2, false);
            }
            // bubble phase
            if ev.truthy(scope, S_BUBBLES) {
                for &cur in &path[1..] {
                    if ev.truthy(scope, S_STOPPED) {
                        break;
                    }
                    invoke(scope, h, &ev, cur, ty, 3, false);
                }
            }
        } else {
            let bubbles = ev.truthy(scope, S_BUBBLES);
            let undef_ev: Local<v8::Value> = v8::undefined(scope).into();
            // capture phase: root down to path[1], with per-target retargeting
            for i in (1..path.len()).rev() {
                if ev.truthy(scope, S_STOPPED) {
                    break;
                }
                let cur = path[i];
                if crate::webidl::event_hooks_d1j::should_suppress_related_target_at(
                    scope, evo, target, cur,
                ) {
                    continue;
                }
                let rt = crate::webidl::event_hooks_d1j::retarget_for_current(scope, target, cur);
                let vis = crate::webidl::event_hooks_d1j::visible_composed_path_for_current(
                    scope, &path, cur,
                );
                ev.set(scope, S_TARGET, rt.into());
                ev.set(scope, S_PATH, vis.into());
                if has_win_event {
                    let hide = path_in_shadow[i]
                        || crate::webidl::event_hooks_d1j::is_in_shadow_tree(scope, rt);
                    let _ = global.set_private(
                        scope,
                        cur_ev_key,
                        if hide { undef_ev } else { evo.into() },
                    );
                }
                let at_host_target = rt.strict_equals(cur.into());
                let phase = if at_host_target { 2 } else { 1 };
                invoke(scope, h, &ev, cur, ty, phase, true);
                if at_host_target && !bubbles && !ev.truthy(scope, S_STOPPED) {
                    invoke(scope, h, &ev, cur, ty, 2, false);
                }
            }
            // target: path[0]
            if !ev.truthy(scope, S_STOPPED)
                && !crate::webidl::event_hooks_d1j::should_suppress_related_target_at(
                    scope, evo, target, path[0],
                )
            {
                let vis = crate::webidl::event_hooks_d1j::visible_composed_path_for_current(
                    scope, &path, path[0],
                );
                ev.set(scope, S_TARGET, target.into());
                ev.set(scope, S_PATH, vis.into());
                if has_win_event {
                    let _ = global.set_private(
                        scope,
                        cur_ev_key,
                        if path_in_shadow[0] {
                            undef_ev
                        } else {
                            evo.into()
                        },
                    );
                }
                invoke(scope, h, &ev, path[0], ty, 2, true);
                if !ev.truthy(scope, S_STOPPED) {
                    invoke(scope, h, &ev, path[0], ty, 2, false);
                }
            }
            // bubble phase
            if bubbles {
                for i in 1..path.len() {
                    if ev.truthy(scope, S_STOPPED) {
                        break;
                    }
                    let cur = path[i];
                    if crate::webidl::event_hooks_d1j::should_suppress_related_target_at(
                        scope, evo, target, cur,
                    ) {
                        continue;
                    }
                    let rt =
                        crate::webidl::event_hooks_d1j::retarget_for_current(scope, target, cur);
                    let vis = crate::webidl::event_hooks_d1j::visible_composed_path_for_current(
                        scope, &path, cur,
                    );
                    ev.set(scope, S_TARGET, rt.into());
                    ev.set(scope, S_PATH, vis.into());
                    if has_win_event {
                        let hide = path_in_shadow[i]
                            || crate::webidl::event_hooks_d1j::is_in_shadow_tree(scope, rt);
                        let _ = global.set_private(
                            scope,
                            cur_ev_key,
                            if hide { undef_ev } else { evo.into() },
                        );
                    }
                    let phase = if rt.strict_equals(cur.into()) { 2 } else { 3 };
                    invoke(scope, h, &ev, cur, ty, phase, false);
                }
            }
            if let Some(&root_item) = path.last() {
                let final_rt =
                    crate::webidl::event_hooks_d1j::retarget_for_current(scope, target, root_item);
                ev.set(scope, S_TARGET, final_rt.into());
            }
        }
        // #335: pop the window.event stack — the last listener has run, so
        // nothing page-visible observes the event from here (async callbacks
        // queue with it already restored).
        if has_win_event {
            let _ = global.set_private(scope, cur_ev_key, prev_event);
        }
    } // !dead_unload
      // dispatch epilogue: the spec clears the path; composedPath() returns
      // [] from here on (pathDone), not a recomputed walk.
    let nul = v8::null(scope);
    ev.set_phase(scope, 0, nul.into());
    ev.set_bool(scope, S_STOPPED, false);
    ev.set_bool(scope, S_IMMEDIATE, false);
    let empty_path: Local<v8::Value> = v8::Array::new(scope, 0).into();
    ev.set(scope, S_PATH, empty_path);
    ev.set_bool(scope, S_PATH_DONE, true);
    ev.set_bool(scope, S_DISPATCHED, false);
    if clear_targets {
        ev.set(scope, S_TARGET, nul.into());
        crate::webidl::event_hooks_d1j::set_event_related_target(scope, evo, nul.into());
    } else if let Some(rel_ov) = final_rel_override {
        crate::webidl::event_hooks_d1j::set_event_related_target(scope, evo, rel_ov.into());
    }
    let canceled = ev.truthy(scope, S_PREVENTED);
    // Activation epilogue: commit/cancel the flip and run post-click
    // activation. A boolean return overrides dispatchEvent's result (the
    // legacy checked-change arm returns early with !defaultPrevented).
    let mut ret = !canceled;
    if let Some(h) = h {
        if let Some(f) = hook_fn(scope, h, "activationPost") {
            let u = v8::undefined(scope);
            let tok = flip.unwrap_or_else(|| u.into());
            if let Some(r) = f.call(scope, u.into(), &[target.into(), evo.into(), tok]) {
                if r.is_boolean() {
                    ret = r.is_true();
                }
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, ret).into());
}

// ---- when(type) ----------------------------------------------------------

/// Promise executor: stash `resolve` into the holder array (callback data).
unsafe extern "C" fn when_exec(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(holder) = Local::<v8::Array>::try_from(args.data()) {
        holder.set_index(scope, 0, args.get(0));
    }
}

/// The one-shot listener: resolve the promise with the event.
unsafe extern "C" fn when_resolve(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(holder) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if let Some(res) = holder
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let u = v8::undefined(scope);
        res.call(scope, u.into(), &[args.get(0)]);
    }
}

unsafe extern "C" fn when(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let prefix = "Failed to execute 'when' on 'EventTarget'";
    let Some(target) = receiver(scope, args.this().into()) else {
        throw_type(scope, "Illegal invocation");
        return;
    };
    if args.length() < 1 {
        throw_type(
            scope,
            &format!("{prefix}: 1 argument required, but only 0 present."),
        );
        return;
    }
    if args.get(0).is_symbol() {
        throw_type(
            scope,
            &format!("{prefix}: Cannot convert a Symbol value to a string"),
        );
        return;
    }
    let Some(ty) = args.get(0).to_string(scope) else {
        return;
    };
    // The intrinsic Promise captured at install (immune to page overwrites).
    let global = scope.get_current_context().global(scope);
    let pkey = private(scope, "diting#promise");
    let Some(pc) = global
        .get_private(scope, pkey)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let holder = v8::Array::new(scope, 1);
    let Some(exec) = FunctionTemplate::builder_raw(when_exec)
        .data(holder.into())
        .build(scope)
        .get_function(scope)
    else {
        return;
    };
    let Some(promise) = pc.new_instance(scope, &[exec.into()]) else {
        return;
    };
    let Some(f) = FunctionTemplate::builder_raw(when_resolve)
        .data(holder.into())
        .build(scope)
        .get_function(scope)
    else {
        return;
    };
    let o = Opts {
        capture: false,
        passive: Some(false),
        once: true,
        signal: None,
    };
    add_entry(scope, target, ty, f.into(), &o);
    ReturnValue::from_function_callback_info(info).set(promise.into());
}

// ---- hooks registration (one-shot, JS side) -----------------------------

unsafe extern "C" fn hooks_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let key = private(scope, "diting#event-hooks");
    global.set_private(scope, key, args.get(0));
}

// ---- install -------------------------------------------------------------

pub(crate) fn install(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let t = FunctionTemplate::builder_raw(ctor).length(0).build(scope);
    let name = s(scope, "EventTarget");
    t.set_class_name(name);
    t.read_only_prototype();
    let proto = t.prototype_template(scope);
    let tag = v8::Symbol::get_to_string_tag(scope);
    proto.set_with_attr(
        tag.into(),
        name.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    // Chrome's order: addEventListener, dispatchEvent, removeEventListener, when
    for (n, cb, len) in [
        ("addEventListener", add as Cb, 2),
        ("dispatchEvent", dispatch as Cb, 1),
        ("removeEventListener", remove as Cb, 2),
        ("when", when as Cb, 1),
    ] {
        let f = FunctionTemplate::builder_raw(cb).length(len).build(scope);
        let fname = s(scope, n);
        f.set_class_name(fname);
        proto.set_with_attr(fname.into(), f.into(), PropertyAttribute::NONE);
    }
    let ctor_fn = t.get_function(scope).expect("template instantiates");
    let pk = s(scope, "prototype");
    let proto_obj = ctor_fn.get(scope, pk.into()).expect("prototype");
    let key = private(scope, "diting#et-proto");
    global.set_private(scope, key, proto_obj);
    let k = s(scope, "EventTarget");
    global.define_own_property(
        scope,
        k.into(),
        ctor_fn.into(),
        PropertyAttribute::DONT_ENUM,
    );
    // one-shot hook registration function (JS deletes it after use)
    let hs = v8::Function::new_raw(scope, hooks_set as Cb).unwrap();
    let hk = s(scope, "__diting_event_hooks_set");
    global.set(scope, hk.into(), hs.into());
    // internal CDP DOMDebugger.getEventListeners introspection helper
    let gl = v8::Function::new_raw(scope, get_listeners as Cb).unwrap();
    let gk = s(scope, "__diting_getEventListeners");
    global.define_own_property(scope, gk.into(), gl.into(), PropertyAttribute::DONT_ENUM);
}

/// Called by `install` after the other interfaces exist: remember the native
/// DOMException and intrinsic Promise constructors (InvalidStateError, when()).
pub(crate) fn capture_dom_exception(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    for (name, slot) in [
        ("DOMException", "diting#dom-exception"),
        ("Promise", "diting#promise"),
        ("Object", "diting#object"),
    ] {
        let k = s(scope, name);
        if let Some(c) = global.get(scope, k.into()) {
            let key = private(scope, slot);
            global.set_private(scope, key, c);
        }
    }
}
