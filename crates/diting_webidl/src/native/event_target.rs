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

use v8::{FunctionCallbackInfo, FunctionTemplate, Local, PropertyAttribute};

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
        has_non_passive_listener as Cb,
    ]
    .into_iter()
    .map(|f| v8::ExternalReference { function: f })
    .collect()
}

// ---- small helpers -------------------------------------------------------

pub(crate) use super::event_target_cdp::has_any_listeners;
pub(super) use super::event_target_cdp::sync_on_handler_listener as sync_on_handler_inner;
use super::event_target_cdp::{get_listeners, order_map};
use super::event_target_dispatch::{dispatch, dispatch_direct};

pub(crate) fn sync_on_handler_listener<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Object>,
    ev_name: &str,
    stored: Local<'a, v8::Value>,
) {
    // HTML / CSS Animations & Transitions: the four legacy `onwebkit*` IDL
    // attributes map to their camelCase event types (`webkitAnimationEnd`,
    // etc.), NOT lowercase `webkitanimationend` (which stays dead per knife93).
    let mapped = match ev_name {
        "webkitanimationend" => "webkitAnimationEnd",
        "webkitanimationiteration" => "webkitAnimationIteration",
        "webkitanimationstart" => "webkitAnimationStart",
        "webkittransitionend" => "webkitTransitionEnd",
        _ => ev_name,
    };
    sync_on_handler_inner(scope, this, mapped, stored);
}

pub(super) fn s<'a>(scope: &mut v8::PinScope<'a, '_, ()>, text: &str) -> Local<'a, v8::String> {
    v8::String::new(scope, text).unwrap()
}

pub(super) fn private<'a>(scope: &mut v8::PinScope<'a, '_>, name: &str) -> Local<'a, v8::Private> {
    crate::webidl::core::v8_util::priv_key_bytes(scope, name.as_bytes())
}

pub(super) fn throw_type(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = s(scope, msg);
    let e = v8::Exception::type_error(scope, m);
    scope.throw_exception(e);
}

pub(super) fn throw_dom(scope: &mut v8::PinScope<'_, '_>, msg: &str, name: &str) {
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

pub(super) fn hooks<'a>(scope: &mut v8::PinScope<'a, '_>) -> Option<Local<'a, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let key = crate::realm_state::cached_ev_priv(scope, 2, b"diting#event-hooks");
    global
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn hook_fn<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    h: Local<'a, v8::Object>,
    name: &str,
) -> Option<Local<'a, v8::Function>> {
    let k = crate::webidl::core::v8_util::istr(scope, name.as_bytes());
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
    let orig = Local::<v8::Object>::try_from(this).ok()?;
    if !crate::dom_wrapper::has_membrane_objects(scope)
        && crate::dom_wrapper::dom_node_brand_fast(orig).is_some()
    {
        return Some(orig);
    }
    let global = scope.get_current_context().global(scope);
    if orig.is_proxy()
        && crate::webidl::iframe::iframe_proxy::is_same_origin_window_proxy(scope, global, orig)
    {
        return Some(orig);
    }
    let raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, orig)?;
    // Preserve host platform Proxies (such as HTMLFormElement's named-access proxy)
    // as the returned EventTarget receiver so `ev.target === form` holds, while
    // unwrapping ONLY the outer isolated-world membrane layer so
    // `MembraneProxy(NativeFormProxy)` resolves to `NativeFormProxy` (not bare target).
    let ret = if crate::webidl::core::dispatch::membrane_world_of(scope, orig).is_some() {
        crate::webidl::core::dispatch::unwrap_membrane_only(scope, orig).unwrap_or(raw)
    } else {
        orig
    };
    if let Some(win) = crate::webidl::iframe::iframe_context::win_for_child_global(scope, raw) {
        return Some(
            crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(scope, global, win),
        );
    }
    let key = crate::realm_state::cached_ev_priv(scope, 4, b"diting#et-proto");
    let et_proto = global.get_private(scope, key)?;
    let mut cur = raw.get_prototype(scope);
    while let Some(p) = cur {
        if crate::webidl::iframe::iframe_proto::proto_matches(scope, p, et_proto) {
            return Some(ret);
        }
        cur = Local::<v8::Object>::try_from(p)
            .ok()
            .and_then(|o| o.get_prototype(scope));
    }
    // The global object itself has window's prototype chain through a proxy;
    // accept it explicitly.
    if raw.strict_equals(global.into()) {
        return Some(ret);
    }
    None
}

// ---- listener store ------------------------------------------------------

pub(super) const E_CB: u32 = 0;
pub(super) const E_CAPTURE: u32 = 1;
pub(super) const E_PASSIVE: u32 = 2;
pub(super) const E_ONCE: u32 = 3;
pub(super) const E_REMOVED: u32 = 4;
pub(super) const E_INCUMBENT: u32 = 5;
pub(super) const E_WORLD: u32 = 6;
pub(super) const E_ON_PROP: u32 = 7;
pub(super) const E_FLAGS: u32 = 8;

pub(super) const F_CAPTURE: i32 = 1 << 0;
pub(super) const F_PASSIVE: i32 = 1 << 1;
pub(super) const F_ONCE: i32 = 1 << 2;
pub(super) const F_REMOVED: i32 = 1 << 3;
pub(super) const F_HAS_INC: i32 = 1 << 4;

pub(super) type SnapEntry<'a> = (Local<'a, v8::Array>, i32);

pub(super) enum ListenerSnap<'a> {
    Empty,
    Inline([SnapEntry<'a>; 4], usize),
    Heap(Vec<SnapEntry<'a>>),
}

impl<'a> ListenerSnap<'a> {
    #[inline]
    pub(super) fn as_slice(&self) -> &[SnapEntry<'a>] {
        match self {
            Self::Empty => &[],
            Self::Inline(arr, len) => &arr[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    pub(super) fn collect(
        scope: &mut v8::PinScope<'a, '_>,
        l: Local<'a, v8::Array>,
        n: u32,
        skip_fb: bool,
        cap: bool,
    ) -> Option<(Self, bool)> {
        let get_ent = |sc: &mut v8::PinScope<'a, '_>, i: u32| -> Option<SnapEntry<'a>> {
            let arr = l
                .get_index(sc, i)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
            let f = read_entry_flags(sc, arr);
            Some((arr, f))
        };
        if n == 1 {
            let Some(ent @ (arr, f)) = get_ent(scope, 0) else {
                return (!skip_fb).then_some((Self::Empty, false));
            };
            if skip_fb {
                let matches = if f >= 0 {
                    (f & F_REMOVED) == 0 && ((f & F_CAPTURE) != 0) == cap
                } else {
                    !flag(scope, arr, E_REMOVED) && flag(scope, arr, E_CAPTURE) == cap
                };
                if !matches {
                    return None;
                }
            }
            return Some((Self::Inline([ent, ent, ent, ent], 1), skip_fb));
        }
        if n <= 4 {
            let (mut count, mut arrs) = (0usize, None);
            for i in 0..n {
                if let Some(ent) = get_ent(scope, i) {
                    arrs.get_or_insert([ent, ent, ent, ent])[count] = ent;
                    count += 1;
                }
            }
            return Some((arrs.map_or(Self::Empty, |a| Self::Inline(a, count)), false));
        }
        let mut v = Vec::with_capacity(n as usize);
        for i in 0..n {
            if let Some(ent) = get_ent(scope, i) {
                v.push(ent);
            }
        }
        Some((Self::Heap(v), false))
    }
}

/// Read the packed `E_FLAGS` Smi when present (`>= 0`); returns `-1` for legacy
/// 8-slot entries (e.g., `E_ON_PROP` entries created by `sync_on_handler_listener`).
#[inline]
pub(super) fn read_entry_flags(
    scope: &mut v8::PinScope<'_, '_>,
    entry: Local<'_, v8::Array>,
) -> i32 {
    if entry.length() > E_FLAGS {
        entry
            .get_index(scope, E_FLAGS)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(-1)
    } else {
        -1
    }
}

/// Internalize short ASCII event-type strings so V8 dictionary lookups on `st`
/// and `om` avoid repeated `StringTable` probing.
#[inline]
pub(super) fn intern_ascii_ty<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    ty: Local<'a, v8::String>,
    ty_s: &str,
) -> Local<'a, v8::String> {
    if ty_s.is_ascii() && ty_s.len() <= 48 {
        v8::String::new_from_one_byte(scope, ty_s.as_bytes(), v8::NewStringType::Internalized)
            .unwrap_or(ty)
    } else {
        ty
    }
}

/// Pure-Rust check whether the main document's `<body>`/`<frameset>` has inline
/// HTML attribute `key`. Returns `None` if `document` is overridden or the fast
/// DOM tree is unavailable (caller should fall back to JS).
#[inline]
pub(crate) fn main_body_has_inline_attr(
    scope: &mut v8::PinScope<'_, '_>,
    key: &str,
) -> Option<bool> {
    let _doc = crate::dom_wrapper::cached_main_doc_fast(scope)?;
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let doc_node = rv.get(rv.document())?;
        let mut cur = doc_node.first_child;
        let mut doc_el = None;
        while let Some(cid) = cur {
            let n = rv.get(cid)?;
            if matches!(&n.data, diting_dom::NodeData::Element { .. }) {
                doc_el = Some(n);
                break;
            }
            cur = n.next_sibling;
        }
        let doc_el = doc_el?;
        if !matches!(
            &doc_el.data,
            diting_dom::NodeData::Element { name, .. }
                if name.ns.as_str() == "http://www.w3.org/1999/xhtml"
                    && name.local.as_str() == "html"
        ) {
            return Some(false);
        }
        let mut c = doc_el.first_child;
        while let Some(cid) = c {
            let n = rv.get(cid)?;
            if let diting_dom::NodeData::Element { name, .. } = &n.data
                && name.ns.as_str() == "http://www.w3.org/1999/xhtml"
                && matches!(name.local.as_str(), "body" | "frameset")
            {
                return Some(n.get_attribute(key).is_some());
            }
            c = n.next_sibling;
        }
        Some(false)
    })
    .flatten()
}

/// Zero-V8 fallback-handler elision for native hooks: all `__onHandlers` and
/// `__windowOnHandlers` setters sync into `st[ty]` via `sync_on_handler_listener`,
/// so only un-synced inline HTML attributes (and the 4 legacy `webkit*` names)
/// can ever need fallback lookup.
#[inline]
pub(super) fn skip_fallback_handler_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ty_str: &str,
    on_key: Option<&str>,
    kind: crate::webidl::dom::event_hooks::PathTargetKind<'_>,
    any_listener_ran: bool,
) -> bool {
    use crate::webidl::dom::event_hooks::{self, PathTargetKind};
    if matches!(
        ty_str,
        "webkitAnimationEnd"
            | "webkitAnimationIteration"
            | "webkitAnimationStart"
            | "webkitTransitionEnd"
    ) {
        return event_hooks::eh_definitely_no_handler_fast(
            scope,
            global,
            target,
            ty_str,
            on_key,
            kind,
            any_listener_ran,
        );
    }
    match kind {
        PathTargetKind::DomNode {
            nid,
            has_inline_attr,
        } => {
            let Some(key) = on_key else { return true };
            if !any_listener_ran {
                return !has_inline_attr;
            }
            crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                let rv = h.0.read_view();
                rv.get(diting_dom::NodeId::new(nid as u32))
                    .is_none_or(|n| n.get_attribute(key).is_none())
            })
            .unwrap_or(false)
        }
        PathTargetKind::MainDoc | PathTargetKind::IframeDoc => true,
        PathTargetKind::MainWin => {
            let Some(key) = on_key else { return true };
            if !event_hooks::is_body_window_event(ty_str) {
                return true;
            }
            main_body_has_inline_attr(scope, key).is_some_and(|has| !has)
        }
        PathTargetKind::IframeWin(_) | PathTargetKind::Generic => {
            event_hooks::eh_definitely_no_handler_fast(
                scope,
                global,
                target,
                ty_str,
                on_key,
                kind,
                any_listener_ran,
            )
        }
    }
}

pub(super) fn current_iso_world(scope: &mut v8::PinScope<'_, '_>) -> i32 {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope)
        && !fp.has_membrane()
    {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate.
            let st = unsafe { &*rp };
            let no_iso = st
                .iframe_contexts
                .borrow()
                .as_ref()
                .is_none_or(|r| r.borrow().iso_contexts.is_empty());
            if no_iso {
                return 0;
            }
        }
    }
    let cur_global = scope.get_current_context().global(scope);
    let global =
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, cur_global)
            .unwrap_or(cur_global);
    let k = crate::webidl::core::v8_util::istr(scope, b"__diting_current_iso_world");
    if global.has_own_property(scope, k.into()) != Some(true) {
        return 0;
    }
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
    crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:incumbentWindow")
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
        let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
            st.has_stamped_incumbent.set(true);
        });
    }
}

pub(super) fn handler_incumbent<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    handler: Local<'a, v8::Object>,
    target: Local<'a, v8::Object>,
) -> Option<Local<'a, v8::Value>> {
    let has_iframes = crate::dom_wrapper::has_child_iframes(scope);
    let has_stamped =
        crate::realm_state::with_active_realm_ref(scope, |st| st.has_stamped_incumbent.get())
            .unwrap_or(true);
    if !has_iframes && !has_stamped {
        return None;
    }
    if has_stamped {
        let key = private(scope, "diting#incumbent");
        if let Some(inc) = handler
            .get_private(scope, key)
            .filter(|v| v.is_object() && !v.is_null())
        {
            return Some(inc);
        }
    }
    if has_iframes && crate::dom_wrapper::dom_node_brand_fast(target).is_none() {
        let global = scope.get_current_context().global(scope);
        if !target.strict_equals(global.into()) {
            // Unwrap WindowProxy safely without invoking cross-origin traps
            // (a raw `target.has_own_property("frameElement")` on a cross-origin
            // `WindowProxy` throws a SecurityError DOMException).
            let real_target = if target.is_proxy() {
                let fe = crate::webidl::iframe::iframe_proxy::unwrap_window_proxy_el(
                    scope, global, target,
                )?;
                crate::webidl::core::v8_util::priv_get_obj(scope, fe, b"diting#iframeWin")
                    .or_else(|| crate::webidl::core::v8_util::prop_obj(scope, fe, "_iframeWin"))?
            } else {
                target
            };
            let fe_k = crate::webidl::core::v8_util::istr(scope, b"frameElement");
            let u_k = crate::webidl::core::v8_util::istr(scope, b"_url");
            if real_target.has_own_property(scope, fe_k.into()) == Some(true)
                && real_target.has_own_property(scope, u_k.into()) == Some(true)
            {
                return Some(real_target.into());
            }
        }
    }
    None
}

pub(super) fn store<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    create: bool,
) -> Option<Local<'a, v8::Object>> {
    let target = if !target.is_proxy() && crate::dom_wrapper::dom_node_brand_fast(target).is_some()
    {
        target
    } else {
        let target =
            crate::webidl::core::dispatch::unwrap_platform_proxy(scope, target).unwrap_or(target);
        if let Some(win) =
            crate::webidl::iframe::iframe_context::win_for_child_global(scope, target)
        {
            let top_global =
                crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, target)
                    .unwrap_or_else(|| scope.get_current_context().global(scope));
            crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(scope, top_global, win)
        } else {
            target
        }
    };
    let key = crate::realm_state::cached_ev_priv(scope, 1, b"diting#et-listeners");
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
        let get = |scope: &mut v8::PinScope<'a, '_>, n: &[u8]| {
            let k = crate::webidl::core::v8_util::istr(scope, n);
            d.get(scope, k.into())
        };
        o.capture = get(scope, b"capture")?.boolean_value(scope);
        if want_signal {
            o.once = get(scope, b"once")?.boolean_value(scope);
            let pv = get(scope, b"passive")?;
            if !pv.is_undefined() {
                o.passive = Some(pv.boolean_value(scope));
            }
            let sig = get(scope, b"signal")?;
            if !sig.is_undefined() {
                if Local::<v8::Object>::try_from(sig).is_err() {
                    throw_type(
                        scope,
                        &format!(
                            "{prefix}: Failed to read the 'signal' property from 'AddEventListenerOptions': Failed to convert value to 'AbortSignal'."
                        ),
                    );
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
            && !flag(scope, e, E_ON_PROP)
            && same_cb(scope, e, cb, o.capture)
        {
            return None;
        }
    }
    if let Some(om) = order_map(scope, target, true)
        && !om.has(scope, ty.into()).unwrap_or(false)
    {
        let tv = v8::Boolean::new(scope, true);
        let _ = om.set(scope, ty.into(), tv.into());
    }
    let b = |scope: &mut v8::PinScope<'a, '_>, x: bool| -> Local<'a, v8::Value> {
        v8::Boolean::new(scope, x).into()
    };
    let iso_world = current_iso_world(scope);
    let world: Local<'a, v8::Value> = v8::Integer::new(scope, iso_world).into();
    let pas_b = o.passive.unwrap_or(false);
    let (cap, pas, onc, rem, inc, on_p) = (
        b(scope, o.capture),
        b(scope, pas_b),
        b(scope, o.once),
        b(scope, false),
        current_incumbent(scope),
        b(scope, false),
    );
    let flags_i = i32::from(o.capture)
        | (i32::from(pas_b) << 1)
        | (i32::from(o.once) << 2)
        | (i32::from(!inc.is_undefined()) << 4);
    let flags_v: Local<'a, v8::Value> = v8::Integer::new(scope, flags_i).into();
    let entry =
        v8::Array::new_with_elements(scope, &[cb, cap, pas, onc, rem, inc, world, on_p, flags_v]);
    let n = l.length();
    l.set_index(scope, n, entry.into());
    Some(entry)
}

pub(super) fn remove_entry<'a>(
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
            let prev_f = read_entry_flags(scope, e);
            if prev_f >= 0 {
                let nf: Local<v8::Value> = v8::Integer::new(scope, prev_f | F_REMOVED).into();
                e.set_index(scope, E_FLAGS, nf);
            }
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
            // DOM nodes never read PRIV_ET_LIVE_TYPES, so skip native hook for them.
            let h = hooks(scope);
            if let Some(h) = h
                && !(crate::webidl::dom::event_hooks::is_native_event_hooks(scope, h)
                    && !target.is_proxy()
                    && crate::dom_wrapper::dom_node_brand_fast(target).is_some())
                && let Some(f) = hook_fn(scope, h, "unregistered")
            {
                let u = v8::undefined(scope);
                f.call(scope, u.into(), &[target.into(), ty.into()]);
            }
            return;
        }
    }
}

// ---- constructors / methods ---------------------------------------------

crate::webidl::core::v8_util::webidl_cb!(fn ctor(scope, args) {
    if !args.is_construct_call() {
        throw_type(scope, "Failed to construct 'EventTarget': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
    }
});

crate::webidl::core::v8_util::webidl_cb!(fn add(scope, args) {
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
    let mut ty_ascii_buf = [0u8; 48];
    let ty_ascii = crate::dom_wrapper::v8_str_ascii_fast(scope, ty, &mut ty_ascii_buf);
    let ty = if let Some(a) = ty_ascii {
        v8::String::new_from_one_byte(scope, a.as_bytes(), v8::NewStringType::Internalized)
            .unwrap_or(ty)
    } else {
        ty
    };
    if o.passive.is_none() {
        let maybe_passive = match ty_ascii {
            Some(a) => matches!(a, "touchstart" | "touchmove" | "wheel" | "mousewheel"),
            None => false,
        };
        if maybe_passive
            && let Some(a) = ty_ascii
            && crate::webidl::dom::event_hooks::is_default_passive_target(scope, target, a)
        {
            o.passive = Some(true);
        }
    }
    // already-aborted signal: do not register
    if let Some(sig) = o.signal
        && let Ok(so) = Local::<v8::Object>::try_from(sig)
    {
        let k = crate::webidl::core::v8_util::istr(scope, b"aborted");
        if so
            .get(scope, k.into())
            .map(|v| v.is_true())
            .unwrap_or(false)
        {
            return;
        }
    }
    if add_entry(scope, target, ty, cb, &o).is_none() {
        return;
    }
    if o.capture {
        crate::dom_wrapper::mark_capture_listeners_present(scope);
    }
    // Host observation of registrations (the animation check: a listener for
    // an animation* type is the practical signal a page cares about
    // markup-declared animations no mutation hook can see).
    // DOM nodes never read PRIV_ET_LIVE_TYPES, so skip native hook unless animation*.
    let h = hooks(scope);
    if let Some(h) = h {
        let skip_native_reg = crate::webidl::dom::event_hooks::is_native_event_hooks(scope, h)
            && !target.is_proxy()
            && crate::dom_wrapper::dom_node_brand_fast(target).is_some()
            && ty_ascii.is_some_and(|a| {
                !a.starts_with("animation")
                    && !matches!(
                        a,
                        "webkitAnimationStart" | "webkitAnimationIteration" | "webkitAnimationEnd"
                    )
            });
        if !skip_native_reg && let Some(f) = hook_fn(scope, h, "registered") {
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
        let ft = FunctionTemplate::builder_raw(abort_remove)
            .data(data.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope);
        ft.remove_prototype();
        let f = ft.get_function(scope);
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
});

crate::webidl::core::v8_util::webidl_cb!(fn abort_remove(scope, args) {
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
});

crate::webidl::core::v8_util::webidl_cb!(fn remove(scope, args) {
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
});

// ---- when(type) ----------------------------------------------------------

crate::webidl::core::v8_util::webidl_cb!(
    /// Promise executor: stash `resolve` into the holder array (callback data).
    fn when_exec(scope, args) {
    if let Ok(holder) = Local::<v8::Array>::try_from(args.data()) {
        holder.set_index(scope, 0, args.get(0));
    }
});

crate::webidl::core::v8_util::webidl_cb!(
    /// The one-shot listener: resolve the promise with the event.
    fn when_resolve(scope, args) {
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
});

crate::webidl::core::v8_util::webidl_cb!(fn when(scope, args, mut rv) {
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
    let exec_t = FunctionTemplate::builder_raw(when_exec)
        .data(holder.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    exec_t.remove_prototype();
    let Some(exec) = exec_t.get_function(scope) else {
        return;
    };
    let Some(promise) = pc.new_instance(scope, &[exec.into()]) else {
        return;
    };
    let ft = FunctionTemplate::builder_raw(when_resolve)
        .data(holder.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope);
    ft.remove_prototype();
    let Some(f) = ft.get_function(scope) else {
        return;
    };
    let o = Opts {
        capture: false,
        passive: Some(false),
        once: true,
        signal: None,
    };
    add_entry(scope, target, ty, f.into(), &o);
    rv.set(promise.into());
});

fn target_has_non_passive<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'s, v8::Object>,
    ty: Local<'s, v8::String>,
) -> bool {
    if let Some(st) = store(scope, target, false)
        && let Some(l) = list(scope, st, ty, false)
    {
        for i in 0..l.length() {
            if let Some(e) = l
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                && !flag(scope, e, E_REMOVED)
                && !flag(scope, e, E_PASSIVE)
            {
                return true;
            }
        }
    }
    false
}

crate::webidl::core::v8_util::webidl_cb!(
    /// `__diting_hasNonPassiveListener(target, type)`: returns `true` iff any
    /// EventTarget on `target`'s ancestor/document/window propagation path has an
    /// active non-passive listener (or inline `on<type>` attribute) for `type`.
    fn has_non_passive_listener(scope, args, mut rv) {
    let Ok(mut cur) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let Some(ty) = args.get(1).to_string(scope) else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let ty_s = ty.to_rust_string_lossy(scope);
    let on_attr = format!("on{ty_s}");
    let global = scope.get_current_context().global(scope);
    let h = hooks(scope);
    let pf = h.and_then(|ho| hook_fn(scope, ho, "parent"));
    let mut visited_win = false;
    for _ in 0..512 {
        if target_has_non_passive(scope, cur, ty) {
            rv.set(v8::Boolean::new(scope, true).into());
            return;
        }
        // Check un-synced inline HTML attribute `onwheel`/`ontouchstart`/etc.
        let nt_k = s(scope, "nodeType");
        if cur
            .get(scope, nt_k.into())
            .and_then(|v| v.int32_value(scope))
            == Some(1)
        {
            let ga_k = s(scope, "getAttribute");
            if let Some(ga) = cur
                .get(scope, ga_k.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let ak = s(scope, &on_attr);
                if ga
                    .call(scope, cur.into(), &[ak.into()])
                    .is_some_and(|v| v.is_string())
                {
                    rv.set(v8::Boolean::new(scope, true).into());
                    return;
                }
            }
        }
        if cur.strict_equals(global.into()) {
            visited_win = true;
            break;
        }
        let next = if let Some(pf_fn) = pf {
            let u = v8::undefined(scope);
            let dummy = v8::Object::new(scope);
            let ck = s(scope, "composed");
            let tv = v8::Boolean::new(scope, true);
            dummy.set(scope, ck.into(), tv.into());
            pf_fn
                .call(scope, u.into(), &[cur.into(), dummy.into(), args.get(0)])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        } else {
            let pk = s(scope, "parentNode");
            cur.get(scope, pk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        };
        match next {
            Some(n) if !n.strict_equals(cur.into()) => cur = n,
            _ => break,
        }
    }
    if !visited_win && target_has_non_passive(scope, global, ty) {
        // Only check global window if `cur` was in the main document tree.
        let doc_k = s(scope, "document");
        if let Some(doc_v) = global.get(scope, doc_k.into())
            && cur.strict_equals(doc_v) {
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            }
    }
    rv.set(v8::Boolean::new(scope, false).into());
});

// ---- hooks registration (one-shot, JS side) -----------------------------

crate::webidl::core::v8_util::webidl_cb!(fn hooks_set(scope, args) {
    let global = scope.get_current_context().global(scope);
    let key = private(scope, "diting#event-hooks");
    global.set_private(scope, key, args.get(0));
});

/// Dispatch `ev` on `target` directly in Rust when `target.dispatchEvent` is the
/// unpatched native `EventTarget.prototype.dispatchEvent` and no isolated-world
/// membrane is active; otherwise invoke the JS `dispatchEvent` method.
pub(crate) fn dispatch_maybe_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
) -> Option<bool> {
    let dk = crate::webidl::core::v8_util::istr(scope, b"dispatchEvent");
    let disp_val = target.get(scope, dk.into())?;
    if !crate::dom_wrapper::has_membrane_objects(scope)
        && let Some(native_fn) =
            crate::webidl::core::v8_util::priv_get(scope, global, b"diting#et-dispatch-fn")
        && disp_val.strict_equals(native_fn)
    {
        let target_l = Local::new(scope, target);
        let ev_l = Local::new(scope, ev);
        let Some(recv) = receiver(scope, target_l.into()) else {
            throw_type(scope, "Illegal invocation");
            return None;
        };
        return dispatch_direct(scope, recv, ev_l);
    }
    let f = Local::<v8::Function>::try_from(disp_val).ok()?;
    let res = f.call(scope, target.into(), &[ev.into()])?;
    Some(res.boolean_value(scope))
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
        let f = FunctionTemplate::builder_raw(cb)
            .length(len)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope);
        f.remove_prototype();
        let fname = s(scope, n);
        f.set_class_name(fname);
        proto.set_with_attr(fname.into(), f.into(), PropertyAttribute::NONE);
    }
    let ctor_fn = t.get_function(scope).expect("template instantiates");
    let pk = s(scope, "prototype");
    let proto_obj = ctor_fn.get(scope, pk.into()).expect("prototype");
    let key = private(scope, "diting#et-proto");
    global.set_private(scope, key, proto_obj);
    if let Ok(po) = Local::<v8::Object>::try_from(proto_obj) {
        let dk = s(scope, "dispatchEvent");
        if let Some(df) = po.get(scope, dk.into()) {
            let dkey = private(scope, "diting#et-dispatch-fn");
            global.set_private(scope, dkey, df);
        }
    }
    let k = s(scope, "EventTarget");
    global.define_own_property(
        scope,
        k.into(),
        ctor_fn.into(),
        PropertyAttribute::DONT_ENUM,
    );
    // one-shot hook registration function (event_hooks_d1j deletes it after use)
    let hs = v8::Function::new_raw(scope, hooks_set as Cb).unwrap();
    let hk = s(scope, "diting#g:event_hooks_set");
    let hpk = v8::Private::for_api(scope, Some(hk));
    global.set_private(scope, hpk, hs.into());
    // internal CDP DOMDebugger.getEventListeners introspection helper
    let gl = v8::Function::new_raw(scope, get_listeners as Cb).unwrap();
    let gk = s(scope, "diting#g:getEventListeners");
    let gpk = v8::Private::for_api(scope, Some(gk));
    global.set_private(scope, gpk, gl.into());
    // internal passive-listener check for wheel/touchstart/touchmove cancelable
    let hnp = v8::Function::new_raw(scope, has_non_passive_listener as Cb).unwrap();
    let hnpk = s(scope, "diting#g:hasNonPassiveListener");
    let hnp_pk = v8::Private::for_api(scope, Some(hnpk));
    global.set_private(scope, hnp_pk, hnp.into());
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
