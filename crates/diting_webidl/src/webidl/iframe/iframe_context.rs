//! Real per-`<iframe>` child `v8::Context` lifecycle, execution, and registry.
//!
//! Each live `_IframeWindow` receives its own bare V8 `Context` inside the
//! page's `v8::Isolate` (sharing the parent `MicrotaskQueue`, `security_token`,
//! and `RealmSlots` via `diting_runtime::vm::inherit_realm_slots`) with:
//! - Genuine per-realm ECMAScript intrinsics (`Object`, `Array`, `Function`,
//!   `Promise`, `Error`, `RegExp`, `Date`, `Map`, `Set`, `TypedArray`s, `eval`,
//!   etc. — distinct from the parent realm);
//! - Native V8 global scope and cross-script global lexical environment
//!   (`let`/`const`/`class`/`var`/`function` without `with(__scope)` or regex
//!   hoisting);
//! - Prototype linkage `child_proxy -> inner_global -> child_proto -> win` so
//!   all DOM/WebIDL properties (`document`, `location`, `history`, `parent`,
//!   `top`, `frameElement`, `fetch`, `postMessage`, `setTimeout`, ...) resolve
//!   through the prototype chain while child intrinsics and author globals live
//!   directly on the child global object;
//! - Deterministic `clear_all_slots()` disposal on navigation replacement,
//!   iframe detachment, and parent realm teardown (preventing `ContextAnnex`
//!   reference cycles).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use v8::{self, Local, PropertyAttribute};

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, priv_get, priv_get_obj, priv_set, prop_bool, prop_fn, prop_i32, prop_obj,
    prop_u32, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};

// HTML §7.3.3 named access on iframe child `Window`: resolves `<el id="...">`
// inside the iframe's own document when not shadowed by own/prototype
// properties on `child_proxy` / `child_proto`.
webidl_cb!(fn cb_child_named_get(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    let receiver = as_obj(args.get(2)).unwrap_or(target);
    if let Some(v) = target.get_with_receiver(scope, prop, receiver) {
        if !v.is_undefined() {
            rv.set(v);
            return None;
        }
    }
    if prop.is_string() {
        if let Some(win) = as_obj(args.data()) {
            let name_s = prop.to_rust_string_lossy(scope);
            if !name_s.is_empty() && !name_s.starts_with('_') {
                if let Some(doc) = prop_obj(scope, win, "document") {
                    v8::tc_scope!(let tc, scope);
                    if let Some(el) = call_method(tc, doc, "getElementById", &[prop])
                        .filter(|v| !v.is_null_or_undefined())
                    {
                        rv.set(el);
                        return None;
                    }
                    crate::webidl::core::v8_util::tc_reset_safe!(tc);
                }
            }
        }
    }
    rv.set_undefined();
});

webidl_cb!(fn cb_child_named_has(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    if target.has(scope, prop).unwrap_or(false) {
        rv.set_bool(true);
        return None;
    }
    if prop.is_string() {
        if let Some(win) = as_obj(args.data()) {
            let name_s = prop.to_rust_string_lossy(scope);
            if !name_s.is_empty() && !name_s.starts_with('_') {
                if let Some(doc) = prop_obj(scope, win, "document") {
                    v8::tc_scope!(let tc, scope);
                    let found = call_method(tc, doc, "getElementById", &[prop])
                        .is_some_and(|v| !v.is_null_or_undefined());
                    if tc.has_caught() {
                        crate::webidl::core::v8_util::tc_reset_safe!(tc);
                    } else if found {
                        rv.set_bool(true);
                        return None;
                    }
                }
            }
        }
    }
    rv.set_bool(false);
});

const PRIV_IFRAME_CTX_ID: &[u8] = b"diting#iframeCtxId";
const PRIV_IFRAME_CHILD_WIN: &[u8] = b"diting#iframeChildWin";
const PRIV_IFRAME_CHILD_TOP_GLOBAL: &[u8] = b"diting#iframeChildTopGlobal";
const PRIV_CDP_ISO_WORLD: &[u8] = b"diting#cdpIsoWorld";
const PRIV_IFRAME_IS_XO_OR_SB: &[u8] = b"diting#iframeIsXoOrSb";
const PRIV_PROXY_REALM_MAP: &[u8] = b"diting#g:proxyRealmMap";
pub(crate) const PRIV_ORIG_CHILD_EVAL: &[u8] = b"diting#origChildEval";
pub(crate) const PRIV_INCUMBENT_CHILD_EVAL: &[u8] = b"diting#incumbentChildEval";

webidl_cb!(fn cb_child_incumbent_eval(scope, args, mut rv) -> Option<()> {
    let d = crate::webidl::core::v8_util::as_arr(args.data())?;
    let orig_eval = crate::webidl::core::v8_util::idx_fn(scope, d, 0)?;
    let top_g = crate::webidl::core::v8_util::idx_obj(scope, d, 1)?;
    let win = crate::webidl::core::v8_util::idx_obj(scope, d, 2)?;
    let saved = super::iframe_nav::swap_incumbent_window(scope, top_g, win.into());
    let argc = args.length().max(0) as usize;
    let mut fwd = Vec::with_capacity(argc);
    for i in 0..argc {
        fwd.push(args.get(i as i32));
    }
    let (res, ex, term) = {
        v8::tc_scope!(let tc, scope);
        let r = orig_eval.call(tc, args.this().into(), &fwd);
        let t = tc.has_terminated() || tc.is_execution_terminating();
        let e = if !t && tc.has_caught() {
            let x = tc.exception();
            tc.reset();
            x
        } else {
            None
        };
        (r, e, t)
    };
    if !term {
        super::iframe_nav::restore_incumbent_window(scope, top_g, saved);
        if let Some(e) = ex {
            scope.throw_exception(e);
            return None;
        }
        if let Some(v) = res {
            rv.set(v);
        }
    }
});

/// True when `_IframeWindow` `win` belongs to a cross-origin or opaque-sandboxed
/// iframe that must remain isolated from the parent realm.
pub(crate) fn is_win_xo_or_sb(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> bool {
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    priv_get(scope, win, PRIV_IFRAME_IS_XO_OR_SB).is_some_and(|v| v.boolean_value(scope))
}

/// True when `global` is the global object of a cross-origin or opaque-sandboxed
/// child iframe `v8::Context`.
pub(crate) fn is_global_xo_or_sb(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    priv_get(scope, global, PRIV_IFRAME_IS_XO_OR_SB).is_some_and(|v| v.boolean_value(scope))
}

/// Window and EventTarget methods installed as thin child-context-bound
/// forwarders on `child_proto` (between `inner_global` and `win`) so bare
/// global calls — in sloppy scripts, `"use strict"` scripts, and ES modules —
/// coerce `this = undefined` to `child_proxy` rather than `top_global`.
#[rustfmt::skip]
const CHILD_BOUND_METHODS: &[&str] = &[
    "addEventListener", "removeEventListener", "dispatchEvent", "when",
    "postMessage", "setTimeout", "clearTimeout", "setInterval", "clearInterval",
    "requestAnimationFrame", "cancelAnimationFrame", "getComputedStyle", "matchMedia",
    "getSelection", "fetch", "close", "focus", "blur", "scrollTo", "scroll", "scrollBy",
    "reportError", "queueMicrotask", "structuredClone", "atob", "btoa",
    "createImageBitmap", "requestIdleCallback", "cancelIdleCallback", "open", "stop", "print",
];

#[derive(Default)]
pub(crate) struct IframeContextRegistry {
    next_id: u32,
    contexts: HashMap<u32, v8::Global<v8::Context>>,
    pub(super) modules: HashMap<u32, super::iframe_module::IframeModuleRealm>,
    iso_contexts: HashMap<i64, v8::Global<v8::Context>>,
    /// Maps CDP isolated `world_id` -> owning child iframe `ctx_id` so detaching
    /// or navigating a child iframe evicts its isolated-world contexts too.
    iso_owners: HashMap<i64, u32>,
}

impl IframeContextRegistry {
    pub(crate) fn clear_with_scope(&mut self, scope: &mut v8::PinScope<'_, '_, ()>) {
        self.modules.clear();
        let drained: Vec<v8::Global<v8::Context>> = self.contexts.drain().map(|(_, c)| c).collect();
        for ctx_g in drained {
            let local_ctx = Local::new(scope, &ctx_g);
            local_ctx.clear_all_slots();
        }
        let iso_drained: Vec<v8::Global<v8::Context>> =
            self.iso_contexts.drain().map(|(_, c)| c).collect();
        self.iso_owners.clear();
        for ctx_g in iso_drained {
            let local_ctx = Local::new(scope, &ctx_g);
            local_ctx.clear_all_slots();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.modules.clear();
        self.contexts.clear();
        self.iso_contexts.clear();
        self.iso_owners.clear();
    }

    fn dispose_id(&mut self, scope: &mut v8::PinScope<'_, '_>, id: u32) {
        self.modules.remove(&id);
        if let Some(ctx_g) = self.contexts.remove(&id) {
            let local_ctx = Local::new(scope, &ctx_g);
            local_ctx.clear_all_slots();
        }
        let dead_worlds: Vec<i64> = self
            .iso_owners
            .iter()
            .filter_map(|(&wid, &owner)| (owner == id).then_some(wid))
            .collect();
        for wid in dead_worlds {
            self.iso_owners.remove(&wid);
            if let Some(iso_g) = self.iso_contexts.remove(&wid) {
                let local_ctx = Local::new(scope, &iso_g);
                if local_ctx != scope.get_current_context() {
                    local_ctx.clear_all_slots();
                }
            }
        }
    }
}

pub(crate) type IframeContextSlot = Rc<RefCell<IframeContextRegistry>>;

pub(super) fn ensure_iframe_ctx_reg(scope: &mut v8::PinScope<'_, '_>) -> IframeContextSlot {
    if let Some(realm) = crate::realm_state::ensure_realm_from_scope(scope) {
        let mut slot = realm.iframe_contexts.borrow_mut();
        return slot
            .get_or_insert_with(|| Rc::new(RefCell::new(IframeContextRegistry::default())))
            .clone();
    }
    if let Some(slot) = scope.get_slot::<IframeContextSlot>() {
        return slot.clone();
    }
    let reg = Rc::new(RefCell::new(IframeContextRegistry::default()));
    scope.set_slot::<IframeContextSlot>(reg.clone());
    reg
}

pub(super) fn iframe_ctx_reg(scope: &v8::PinScope<'_, '_>) -> Option<IframeContextSlot> {
    if let Some(realm) = crate::realm_state::realm_from_scope(scope) {
        return realm.iframe_contexts.borrow().clone();
    }
    scope.get_slot::<IframeContextSlot>().cloned()
}

pub(super) fn ctx_id_for_context(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Context>,
) -> Option<u32> {
    let reg = iframe_ctx_reg(scope)?;
    let borrow = reg.borrow();
    for (&id, c_g) in &borrow.contexts {
        if Local::new(scope, c_g) == ctx {
            return Some(id);
        }
    }
    None
}

fn priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, name: &[u8]) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_utf8(scope, name, v8::NewStringType::Internalized)
        .unwrap_or_else(|| v8::String::empty(scope));
    v8::Private::for_api(scope, Some(k))
}

pub(super) fn ctx_id_of_win(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) -> Option<u32> {
    priv_get(scope, win, PRIV_IFRAME_CTX_ID)
        .and_then(|v| v.uint32_value(scope))
        .filter(|&id| id > 0)
}

webidl_cb!(fn cb_child_method_forward(scope, args, mut rv) -> Option<()> {
    let orig = as_fn(args.data())?;
    let cur_global = scope.get_current_context().global(scope);
    let from_xo = is_global_xo_or_sb(scope, cur_global) || is_global_xo_or_sb(scope, args.this());
    let argc = args.length().max(0) as usize;
    let mut fwd = Vec::with_capacity(argc);
    for i in 0..argc {
        let a = args.get(i as i32);
        if from_xo {
            if let Some(f) = as_fn(a) {
                crate::realm_state::record_xo_child_script_id(scope, f.script_id());
            }
        }
        fwd.push(a);
    }
    rv_opt(&mut rv, orig.call(scope, args.this().into(), &fwd));
});

fn ensure_proxy_realm_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(wm) = priv_get_obj(scope, top_global, PRIV_PROXY_REALM_MAP) {
        return Some(wm);
    }
    let wm_ctor = prop_fn(scope, top_global, "WeakMap")?;
    let wm = wm_ctor.new_instance(scope, &[])?;
    priv_set(scope, top_global, PRIV_PROXY_REALM_MAP, wm.into());
    Some(wm)
}

webidl_cb!(fn cb_child_proxy_revocable(scope, args, mut rv) -> Option<()> {
    let data = Local::<v8::Array>::try_from(args.data()).ok()?;
    let orig = data.get_index(scope, 0).and_then(as_fn)?;
    let top_global = data.get_index(scope, 1).and_then(as_obj)?;
    let win = data.get_index(scope, 2).and_then(as_obj)?;
    let argc = args.length().max(0) as usize;
    let mut fwd = Vec::with_capacity(argc);
    for i in 0..argc {
        fwd.push(args.get(i as i32));
    }
    let res = orig.call(scope, args.this().into(), &fwd)?;
    if let Some(res_obj) = as_obj(res) {
        if let Some(proxy_v) = crate::webidl::fetch::blob_form::get_prop(scope, res_obj, "proxy") {
            if proxy_v.is_object() {
                if let Some(wm) = ensure_proxy_realm_map(scope, top_global) {
                    let _ = crate::webidl::core::value_families::call_method(
                        scope,
                        wm,
                        "set",
                        &[proxy_v, win.into()],
                    );
                }
            }
        }
    }
    rv.set(res);
});

/// Look up the `_IframeWindow` associated with an arbitrary JS object's realm
/// (including revoked `Proxy` instances created via `iframe.Proxy.revocable`).
pub(crate) fn object_iframe_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if obj.is_proxy() {
        if let Some(wm) = priv_get_obj(scope, top_global, PRIV_PROXY_REALM_MAP) {
            if let Some(w) =
                crate::webidl::core::value_families::call_method(scope, wm, "get", &[obj.into()])
                    .and_then(as_obj)
            {
                return Some(w);
            }
        }
    }
    let ctx = obj.get_creation_context(scope)?;
    if ctx == scope.get_current_context() {
        return None;
    }
    let cg = ctx.global(scope);
    win_for_child_global(scope, cg)
}

/// Return the `v8::Context` for `obj`'s realm, including revoked `Proxy`
/// objects created inside an iframe child context.
pub(crate) fn object_realm_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Context>> {
    if obj.is_proxy() {
        if let Some(wm) = priv_get_obj(scope, top_global, PRIV_PROXY_REALM_MAP) {
            if let Some(w) =
                crate::webidl::core::value_families::call_method(scope, wm, "get", &[obj.into()])
                    .and_then(as_obj)
            {
                return existing_child_context_for_win(scope, w);
            }
        }
    }
    obj.get_creation_context(scope)
}

/// Look up the `_IframeWindow` backing object for a child `v8::Context` global
/// (`JSGlobalProxy` or inner `JSGlobalObject`).
pub(crate) fn win_for_child_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_obj(scope, obj, PRIV_IFRAME_CHILD_WIN)
}

/// True when `obj` is the global proxy of a CDP isolated world `v8::Context`.
pub(crate) fn is_isolated_world_global(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    priv_get(scope, obj, PRIV_CDP_ISO_WORLD).is_some_and(|v| v.boolean_value(scope))
}

/// Look up the top-level main `Vm` global object associated with a child
/// `v8::Context` global.
pub(crate) fn top_global_for_child_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_obj(scope, obj, PRIV_IFRAME_CHILD_TOP_GLOBAL)
}

/// If `obj` is an iframe child `v8::Context` global or `_iframeWinProxy`,
/// return its backing `_IframeWindow`; otherwise return `obj` unchanged.
pub(crate) fn unwrap_iframe_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(w) = win_for_child_global(scope, obj) {
        return w;
    }
    if let Some(el) = super::iframe_proxy::unwrap_window_proxy_el(scope, obj, obj) {
        if let Some(w) = prop_obj(scope, el, "_iframeWin") {
            return w;
        }
    }
    obj
}

/// Return the existing child `v8::Context` for `_IframeWindow` `win` without
/// creating one.
pub(crate) fn existing_child_context_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Context>> {
    let id = ctx_id_of_win(scope, win)?;
    let reg = iframe_ctx_reg(scope)?;
    let borrow = reg.borrow();
    let ctx_g = borrow.contexts.get(&id)?;
    Some(Local::new(scope, ctx_g))
}

/// Return the existing child `v8::Context`'s global proxy (`JSGlobalProxy`)
/// for `_IframeWindow` `win` without creating one.
pub(crate) fn existing_child_global_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ctx = existing_child_context_for_win(scope, win)?;
    Some(ctx.global(scope))
}

/// Get or lazily create the real child `v8::Context` for `_IframeWindow` `win`.
///
/// Returns `None` if `win` is already closed (`win.closed === true`).
pub(crate) fn ensure_child_context_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Context>> {
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    if let Some(existing) = existing_child_context_for_win(scope, win) {
        return Some(existing);
    }
    if prop_bool(scope, win, "closed") {
        return None;
    }

    let top_global = top_global_for_child_global(scope, parent_global)
        .unwrap_or_else(|| Local::new(scope, parent_global));
    let reg = ensure_iframe_ctx_reg(scope);
    let ctx_id = {
        let mut borrow = reg.borrow_mut();
        borrow.next_id = borrow.next_id.wrapping_add(1).max(1);
        borrow.next_id
    };

    let main_ctx = scope.get_current_context();
    // Deserialize the bare ECMAScript-only snapshot context (zero main-window
    // WebIDL own properties, CSP/TT codegen gate enabled).
    let child_ctx = crate::webidl::core::v8_util::new_bare_child_context(scope, main_ctx);

    let child_ctx_g = v8::Global::new(scope, child_ctx);
    {
        v8::scope!(let hs, scope);
        let child_ctx_l = Local::new(hs, &child_ctx_g);
        let cscope = &mut v8::ContextScope::new(hs, child_ctx_l);
        let child_proxy = child_ctx_l.global(cscope);

        // Wrap child's Function / AsyncFunction / GeneratorFunction /
        // AsyncGeneratorFunction constructors for Trusted Types & CSP samples.
        crate::webidl::security::trusted_types_sinks::wrap_function_ctor_family_in_context(
            cscope,
            child_proxy,
            false,
        );

        let is_xo_or_sb = super::iframe_nav::frame_el_of_win(cscope, win)
            .is_some_and(|fe| !super::iframe_nav::is_same_origin_with_host(cscope, top_global, fe));
        let xo_flag = v8::Boolean::new(cscope, is_xo_or_sb);
        priv_set(cscope, win, PRIV_IFRAME_IS_XO_OR_SB, xo_flag.into());
        priv_set(cscope, child_proxy, PRIV_IFRAME_IS_XO_OR_SB, xo_flag.into());

        // Build `child_proto` between `inner_global` and the backing window so
        // bare global calls to Window / EventTarget methods inherit `child_ctx`
        // as their creation context and coerce `this = undefined` to `child_proxy`.
        //
        // For cross-origin or opaque-sandboxed iframes (`is_xo_or_sb`), NEVER
        // attach parent-realm `win` directly onto `child_proto`'s prototype
        // chain (which would let `Object.getPrototypeOf(Object.getPrototypeOf(window))`
        // reach `_IframeWindow.prototype -> Window.prototype -> EventTarget.prototype
        // -> parent Object.prototype` and escape to parent `Function`). Instead,
        // terminate the prototype chain in a child-realm proxy bridge backed by
        // child `Object.prototype`.
        let child_proto = v8::Object::new(cscope);
        let child_et_proto = if is_xo_or_sb {
            let et = v8::Object::new(cscope);
            for &mname in &[
                "addEventListener",
                "removeEventListener",
                "dispatchEvent",
                "when",
            ] {
                if let Some(orig_fn) = prop_fn(cscope, win, mname) {
                    let len = prop_i32(cscope, orig_fn.into(), "length").unwrap_or(0);
                    let name_v = v8_str(cscope, mname);
                    let tmpl = v8::FunctionTemplate::builder_raw(cb_child_method_forward)
                        .data(orig_fn.into())
                        .length(len)
                        .constructor_behavior(v8::ConstructorBehavior::Throw)
                        .build(cscope);
                    tmpl.remove_prototype();
                    if let Some(f) = tmpl.get_function(cscope) {
                        f.set_name(name_v);
                        let _ = et.define_own_property(
                            cscope,
                            name_v.into(),
                            f.into(),
                            PropertyAttribute::NONE,
                        );
                    }
                }
            }
            Some(et)
        } else {
            let _ = child_proto.set_prototype(cscope, win.into());
            None
        };
        for &mname in CHILD_BOUND_METHODS {
            let Some(orig_fn) = prop_fn(cscope, win, mname) else {
                continue;
            };
            let len = prop_i32(cscope, orig_fn.into(), "length").unwrap_or(0);
            let name_v = v8_str(cscope, mname);
            let tmpl = v8::FunctionTemplate::builder_raw(cb_child_method_forward)
                .data(orig_fn.into())
                .length(len)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(cscope);
            tmpl.remove_prototype();
            if let Some(f) = tmpl.get_function(cscope) {
                f.set_name(name_v);
                let _ = child_proto.define_own_property(
                    cscope,
                    name_v.into(),
                    f.into(),
                    PropertyAttribute::NONE,
                );
            }
        }
        if let Some(et_proto) = child_et_proto {
            let tag_sym = v8::Symbol::get_to_string_tag(cscope);
            let win_tag = v8_str(cscope, "Window");
            let _ = child_proto.define_own_property(
                cscope,
                tag_sym.into(),
                win_tag.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
            );
            if let Some(bridge) =
                super::iframe_xo_isolation::build_xo_child_proto_bridge(cscope, win, et_proto)
            {
                let _ = child_proto.set_prototype(cscope, bridge.into());
            } else {
                let _ = child_proto.set_prototype(cscope, et_proto.into());
            }
        }

        // Link the child context's global object prototype through a thin
        // WindowProperties Proxy over `child_proto` so fresh V8 intrinsics and
        // author globals remain own properties of the child context while
        // HTML §7.3.3 named ID access (`target`, `window.target`) resolves
        // elements inside the iframe's own document.
        let named_handler = v8::Object::new(cscope);
        let f_ng = v8::FunctionTemplate::builder_raw(cb_child_named_get)
            .data(win.into())
            .build(cscope)
            .get_function(cscope);
        let f_nh = v8::FunctionTemplate::builder_raw(cb_child_named_has)
            .data(win.into())
            .build(cscope)
            .get_function(cscope);
        if let (Some(ng), Some(nh)) = (f_ng, f_nh) {
            set_prop(cscope, named_handler, "get", ng.into());
            set_prop(cscope, named_handler, "has", nh.into());
            if let Some(named_proxy) = v8::Proxy::new(cscope, child_proto, named_handler) {
                let _ = child_proxy.set_prototype(cscope, named_proxy.into());
            } else {
                let _ = child_proxy.set_prototype(cscope, child_proto.into());
            }
        } else {
            let _ = child_proxy.set_prototype(cscope, child_proto.into());
        }
        priv_set(cscope, child_proxy, PRIV_IFRAME_CHILD_WIN, win.into());
        priv_set(
            cscope,
            child_proxy,
            PRIV_IFRAME_CHILD_TOP_GLOBAL,
            top_global.into(),
        );

        // Define `window` as [LegacyUnforgeable] (non-writable, non-configurable)
        // and `self`/`frames` as replaceable aliases directly on the child global
        // proxy so `this === window && window === self && window === globalThis &&
        // frames === window` holds natively inside the child context.
        let win_k = v8_str(cscope, "window");
        let _ = child_proxy.define_own_property(
            cscope,
            win_k.into(),
            child_proxy.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
        );
        for alias in ["self", "frames"] {
            let k = v8_str(cscope, alias);
            let _ = child_proxy.define_own_property(
                cscope,
                k.into(),
                child_proxy.into(),
                PropertyAttribute::NONE,
            );
        }
        // Mirror `name` and `[PutForwards=href]` `location` accessors directly onto
        // `child_proxy` backed by `win`'s private slots so reads/writes from inside
        // the child context and via `iframe.contentWindow` stay 100% synchronized
        // and `location = url` triggers navigation instead of shadowing.
        super::iframe_win::install_window_name_accessor(cscope, top_global, child_proxy, win);
        super::iframe_win::install_window_location_accessor(cscope, top_global, child_proxy, win);

        // For cross-origin or opaque-sandboxed iframes, install fresh child-realm
        // `navigator`, `screen`, `console`, `crypto`, `performance`, `location`,
        // and `history` wrappers directly on `child_proxy` so `*.constructor.constructor`
        // stays strictly inside `child_ctx` and cannot reach parent `Function`.
        if is_xo_or_sb {
            let is_sb_opaque = super::iframe_nav::frame_el_of_win(cscope, win).is_some_and(|fe| {
                super::iframe_nav::is_sandboxed_opaque(cscope, fe)
                    || get_prop(cscope, win, "origin")
                        .is_some_and(|v| v.to_rust_string_lossy(cscope) == "null")
            });
            super::iframe_xo_isolation::install_isolated_child_globals(
                cscope,
                top_global,
                child_proxy,
                win,
                is_sb_opaque,
            );
        }
        // Install child-realm `PerformanceObserver` so `supportedEntryTypes`
        // returns a frozen Array from this iframe's realm.
        crate::webidl::perf::perf_observer::install_child_perf_observer(
            cscope,
            top_global,
            child_proxy,
        );
        // Install child-realm Streams & QueuingStrategy constructors directly
        // inside `child_ctx` so their `Function.prototype`, `Promise`, `Object`,
        // and `TypeError` intrinsics belong to this iframe's realm.
        crate::webidl::streams::streams_core::install_streams_on(cscope, top_global, child_proxy);
        // Snapshot pristine event constructors + `dispatchEvent` + value setters
        // for the child iframe realm so native keyboard/mouse/input synthesis
        // constructs events in the iframe's own realm and ignores author poisoning.
        crate::webidl::core::v8_util::snapshot_input_natives(cscope, child_proxy);
        if let Some(nat) =
            crate::webidl::core::v8_util::priv_get(cscope, child_proxy, b"diting#g:inputNatives")
        {
            crate::webidl::core::v8_util::priv_set(cscope, win, b"diting#g:inputNatives", nat);
        }
        // Preserve direct `eval()` on `child_proxy`, while providing an
        // incumbent-preserving indirect `eval` wrapper for cross-realm
        // `iframe.contentWindow.eval(...)` calls through `cb_xo_win_trap`.
        if let Some(orig_eval) = prop_fn(cscope, child_proxy, "eval") {
            priv_set(cscope, child_proxy, PRIV_ORIG_CHILD_EVAL, orig_eval.into());
            let ed = v8::Array::new(cscope, 3);
            ed.set_index(cscope, 0, orig_eval.into());
            ed.set_index(cscope, 1, top_global.into());
            ed.set_index(cscope, 2, win.into());
            if let Some(ef) = crate::webidl::finalize::finalize_window::make_native_fn(
                cscope,
                cb_child_incumbent_eval,
                "eval",
                1,
                Some(ed.into()),
            ) {
                priv_set(cscope, child_proxy, PRIV_INCUMBENT_CHILD_EVAL, ef.into());
            }
        }
        // Track `Proxy.revocable` instances created in this child realm so even
        // after `revoke()`, WebIDL callbacks (`EventListener`, `NodeFilter`)
        // still throw `TypeError` in this child realm.
        if let Some(proxy_ctor) = prop_obj(cscope, child_proxy, "Proxy") {
            if let Some(orig_rev) = prop_fn(cscope, proxy_ctor, "revocable") {
                let d = v8::Array::new(cscope, 3);
                d.set_index(cscope, 0, orig_rev.into());
                d.set_index(cscope, 1, top_global.into());
                d.set_index(cscope, 2, win.into());
                if let Some(wf) = crate::webidl::finalize::finalize_window::make_native_fn(
                    cscope,
                    cb_child_proxy_revocable,
                    "revocable",
                    2,
                    Some(d.into()),
                ) {
                    let rk = v8_str(cscope, "revocable");
                    let _ = proxy_ctor.define_own_property(
                        cscope,
                        rk.into(),
                        wf.into(),
                        PropertyAttribute::DONT_ENUM,
                    );
                }
            }
        }
    }

    {
        let mut borrow = reg.borrow_mut();
        borrow.contexts.insert(ctx_id, child_ctx_g);
    }
    let id_v: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, ctx_id).into();
    priv_set(scope, win, PRIV_IFRAME_CTX_ID, id_v);
    existing_child_context_for_win(scope, win)
}

/// Get or lazily create the child `v8::Context` global proxy (`JSGlobalProxy`)
/// for `_IframeWindow` `win`.
pub(crate) fn child_global_for_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ctx = ensure_child_context_for_win(scope, parent_global, win)?;
    Some(ctx.global(scope))
}

/// Compile and execute a classic `<script>` natively inside the iframe's child
/// `v8::Context` (no `with(__scope)`, no `new Function`, no regex hoisting).
pub(crate) fn exec_script_in_child<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    code_str: &str,
    script_url: Option<&str>,
) -> Option<Local<'s, v8::Value>> {
    exec_script_in_child_with_options(scope, parent_global, win, code_str, script_url, None)
}

pub(crate) fn exec_script_in_child_with_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    code_str: &str,
    script_url: Option<&str>,
    host_opts: Option<&diting_runtime::modules::ScriptHostOptions>,
) -> Option<Local<'s, v8::Value>> {
    if code_str.trim().is_empty() {
        return None;
    }
    let origin_str = script_url
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            crate::webidl::fetch::blob_form::get_prop(scope, win, "_url")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            host_opts
                .filter(|o| !o.opaque_base && !o.base_url.is_empty())
                .map(|o| o.base_url.clone())
        })
        .unwrap_or_default();
    let eff_opts =
        host_opts
            .cloned()
            .unwrap_or_else(|| diting_runtime::modules::ScriptHostOptions {
                base_url: origin_str.clone(),
                credentials: "same-origin".to_string(),
                ..Default::default()
            });
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    let top_global = top_global_for_child_global(scope, parent_global)
        .unwrap_or_else(|| Local::new(scope, parent_global));
    let child_ctx = ensure_child_context_for_win(scope, top_global, win)?;
    let is_xo = is_win_xo_or_sb(scope, win);
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, top_global, win.into());
    let (res, caught_exc, terminated) = {
        let _xo_guard = crate::realm_state::enter_xo_child_guard(scope, is_xo);
        let cscope = &mut v8::ContextScope::new(scope, child_ctx);
        v8::tc_scope!(let tc, cscope);
        let r = (|| {
            let src = v8::String::new(tc, code_str)?;
            let name = v8_str(tc, &origin_str);
            let opts_v8 = eff_opts.to_v8(tc);
            let origin = v8::ScriptOrigin::new(
                tc,
                name.into(),
                0,
                0,
                !eff_opts.opaque_base,
                -1,
                None,
                false,
                false,
                false,
                Some(opts_v8),
            );
            let script = v8::Script::compile(tc, src, Some(&origin))?;
            let sid = script.script_id();
            crate::document::register_script_id_options(tc, sid, eff_opts.clone());
            if is_xo {
                crate::realm_state::record_xo_child_script_id(tc, sid);
            }
            script.run(tc)
        })();
        let term = tc.has_terminated() || tc.is_execution_terminating();
        let ex = if !term && tc.has_caught() {
            let e = tc.exception();
            tc.reset();
            e
        } else {
            None
        };
        (r, ex, term)
    };
    if !terminated {
        super::iframe_nav::restore_incumbent_window(scope, top_global, saved_inc);
        if let Some(ex) = caught_exc {
            scope.throw_exception(ex);
        }
    }
    res
}

/// Evaluate `code` via the iframe child `v8::Context`'s native `eval` (handles
/// strings, non-strings, `TrustedScript`, and CSP/Trusted Types natively).
pub(crate) fn eval_in_child<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    code: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    let top_global = top_global_for_child_global(scope, parent_global)
        .unwrap_or_else(|| Local::new(scope, parent_global));
    let child_ctx = ensure_child_context_for_win(scope, top_global, win)?;
    let is_xo = is_win_xo_or_sb(scope, win);
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, top_global, win.into());
    let (res, caught_exc, terminated) = {
        let _xo_guard = crate::realm_state::enter_xo_child_guard(scope, is_xo);
        let cscope = &mut v8::ContextScope::new(scope, child_ctx);
        v8::tc_scope!(let tc, cscope);
        let child_proxy = child_ctx.global(tc);
        let r = prop_fn(tc, child_proxy, "eval")
            .and_then(|ef| ef.call(tc, child_proxy.into(), &[code]));
        let term = tc.has_terminated() || tc.is_execution_terminating();
        let ex = if !term && tc.has_caught() {
            let e = tc.exception();
            tc.reset();
            e
        } else {
            None
        };
        (r, ex, term)
    };
    if !terminated {
        super::iframe_nav::restore_incumbent_window(scope, top_global, saved_inc);
        if let Some(ex) = caught_exc {
            scope.throw_exception(ex);
        }
    }
    res
}

/// Construct a function via the iframe child `v8::Context`'s `Function`
/// constructor (preserving child realm intrinsics, Trusted Types, and CSP).
pub(crate) fn construct_function_in_child<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    fn_args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    let top_global = top_global_for_child_global(scope, parent_global)
        .unwrap_or_else(|| Local::new(scope, parent_global));
    let child_ctx = ensure_child_context_for_win(scope, top_global, win)?;
    let is_xo = is_win_xo_or_sb(scope, win);
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, top_global, win.into());
    let (res, caught_exc, terminated) = {
        let _xo_guard = crate::realm_state::enter_xo_child_guard(scope, is_xo);
        let cscope = &mut v8::ContextScope::new(scope, child_ctx);
        v8::tc_scope!(let tc, cscope);
        let child_proxy = child_ctx.global(tc);
        let r = prop_fn(tc, child_proxy, "Function")
            .and_then(|fc| fc.new_instance(tc, fn_args))
            .map(Local::<v8::Value>::from);
        let term = tc.has_terminated() || tc.is_execution_terminating();
        let ex = if !term && tc.has_caught() {
            let e = tc.exception();
            tc.reset();
            e
        } else {
            None
        };
        (r, ex, term)
    };
    if !terminated {
        super::iframe_nav::restore_incumbent_window(scope, top_global, saved_inc);
        if let Some(ex) = caught_exc {
            scope.throw_exception(ex);
        }
    }
    res
}

/// Copy user-defined own properties from `win`'s child `v8::Context` global
/// onto `win` before disposing the child context on iframe detachment so
/// parent references to the detached `WindowProxy` can still read expando
/// properties without keeping the disposed `v8::Context` alive.
pub(crate) fn snapshot_user_props_before_dispose(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) {
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    let Some(child_ctx) = existing_child_context_for_win(scope, win) else {
        return;
    };
    let child_g = child_ctx.global(scope);
    let Some(names) = child_g.get_own_property_names(scope, Default::default()) else {
        return;
    };
    let n = names.length().min(256);
    for i in 0..n {
        let Some(k) = names.get_index(scope, i) else {
            continue;
        };
        let Ok(ks) = Local::<v8::String>::try_from(k) else {
            continue;
        };
        let name = ks.to_rust_string_lossy(scope);
        if name.starts_with('_')
            || matches!(
                name.as_str(),
                "window"
                    | "self"
                    | "globalThis"
                    | "document"
                    | "location"
                    | "top"
                    | "parent"
                    | "frames"
                    | "frameElement"
                    | "opener"
                    | "closed"
                    | "length"
                    | "name"
                    | "navigator"
                    | "history"
                    | "performance"
                    | "screen"
                    | "console"
                    | "addEventListener"
                    | "removeEventListener"
                    | "dispatchEvent"
                    | "when"
                    | "Object"
                    | "Array"
                    | "Function"
                    | "String"
                    | "Number"
                    | "Boolean"
                    | "Symbol"
                    | "BigInt"
                    | "Math"
                    | "Date"
                    | "RegExp"
                    | "Error"
                    | "TypeError"
                    | "RangeError"
                    | "SyntaxError"
                    | "ReferenceError"
                    | "URIError"
                    | "EvalError"
                    | "Promise"
                    | "Proxy"
                    | "Reflect"
                    | "Map"
                    | "Set"
                    | "WeakMap"
                    | "WeakSet"
                    | "JSON"
                    | "Intl"
                    | "ArrayBuffer"
                    | "SharedArrayBuffer"
                    | "DataView"
                    | "Uint8Array"
                    | "Int8Array"
                    | "Uint16Array"
                    | "Int16Array"
                    | "Uint32Array"
                    | "Int32Array"
                    | "Float32Array"
                    | "Float64Array"
                    | "Uint8ClampedArray"
                    | "BigInt64Array"
                    | "BigUint64Array"
                    | "eval"
                    | "isFinite"
                    | "isNaN"
                    | "parseFloat"
                    | "parseInt"
                    | "decodeURI"
                    | "decodeURIComponent"
                    | "encodeURI"
                    | "encodeURIComponent"
                    | "escape"
                    | "unescape"
                    | "undefined"
                    | "NaN"
                    | "Infinity"
                    | "global"
            )
        {
            continue;
        }
        if win.has_own_property(scope, ks.into()) == Some(true) {
            continue;
        }
        v8::tc_scope!(let tc, scope);
        if let Some(val) = child_g.get(tc, ks.into()) {
            if !tc.has_caught() {
                let _ = win.set(tc, ks.into(), val);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
}

/// Deterministically clear all V8 slots and dispose the child `v8::Context`
/// owned by `_IframeWindow` `win` and any nested child iframes (called on
/// navigation replacement and iframe detachment).
pub(crate) fn dispose_for_win(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>) {
    dispose_for_win_depth(scope, win, 0);
}

fn dispose_for_win_depth(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>, depth: u8) {
    if depth >= 16 {
        return;
    }
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    // Recursively dispose any nested child frames hosted inside `win` (their
    // `<iframe>` elements live in `win`'s orphan `_IframeDocument` subtree).
    let child_len = prop_u32(scope, win, "length").unwrap_or(0).min(256);
    for i in 0..child_len {
        if let Some(child_face) = win.get_index(scope, i).and_then(as_obj) {
            let child_win = unwrap_iframe_win(scope, child_face);
            if !child_win.strict_equals(win.into()) {
                dispose_for_win_depth(scope, child_win, depth + 1);
            }
        }
    }
    let Some(id) = ctx_id_of_win(scope, win) else {
        return;
    };
    let pk = priv_key(scope, PRIV_IFRAME_CTX_ID);
    let _ = win.delete_private(scope, pk);
    if let Some(reg) = iframe_ctx_reg(scope) {
        reg.borrow_mut().dispose_id(scope, id);
    }
}

webidl_cb!(fn cb_deferred_dispose_win(scope, args) -> Option<()> {
    let win = as_obj(args.data())?;
    dispose_for_win(scope, win);
});

/// Dispose the child `v8::Context` for `win`, deferring to a microtask if
/// `win`'s own child context is currently entered on the V8 stack (e.g.
/// `window.close()` called from inside the iframe itself).
pub(crate) fn dispose_for_win_safe(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>) {
    let win = unwrap_iframe_win(scope, Local::new(scope, win));
    let cur_ctx = scope.get_current_context();
    let is_active = existing_child_context_for_win(scope, win)
        .is_some_and(|c| c.global(scope).strict_equals(cur_ctx.global(scope).into()));
    if is_active {
        if let Some(cb) = crate::webidl::finalize::finalize_window::make_native_fn(
            scope,
            cb_deferred_dispose_win,
            "",
            0,
            Some(win.into()),
        ) {
            diting_runtime::vm::enqueue_current_microtask(scope, cb);
            return;
        }
    }
    dispose_for_win(scope, win);
}

/// Resolve an attached iframe element `nid` to its real child `v8::Context`,
/// enter that context with the incumbent window set to the iframe's backing
/// window, run `f`, and immediately restore the incumbent window before return.
///
/// Returns `None` if `nid` is missing, detached, not an iframe, or its content
/// window/document cannot be materialized.
pub(crate) fn with_iframe_child_context<R>(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R,
) -> Option<R> {
    let global = scope.get_current_context().global(scope);
    let el = {
        v8::tc_scope!(let tc, scope);
        let el = as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
            tc, global, nid,
        ))?;
        if !prop_bool(tc, el, "isConnected") || tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            return None;
        }
        el
    };
    let win = {
        v8::tc_scope!(let tc, scope);
        let has_doc = crate::webidl::fetch::blob_form::get_prop(tc, el, "_iframeDoc")
            .filter(|v| v.boolean_value(tc))
            .or_else(|| {
                crate::webidl::fetch::blob_form::get_prop(tc, el, "contentDocument")
                    .filter(|v| v.boolean_value(tc))
            })
            .is_some();
        let raw_win = crate::webidl::fetch::blob_form::get_prop(tc, el, "_iframeWin")
            .and_then(as_obj)
            .or_else(|| {
                let _ = crate::webidl::fetch::blob_form::get_prop(tc, el, "contentWindow");
                crate::webidl::fetch::blob_form::get_prop(tc, el, "_iframeWin").and_then(as_obj)
            });
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            return None;
        }
        if !has_doc {
            return None;
        }
        raw_win?
    };
    if !super::iframe_proxy::is_iframe_win_live(scope, win) {
        return None;
    }
    let child_ctx = ensure_child_context_for_win(scope, global, win)?;
    let is_xo = is_win_xo_or_sb(scope, win);
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, global, win.into());
    let out = {
        let _xo_guard = crate::realm_state::enter_xo_child_guard(scope, is_xo);
        let cscope = &mut v8::ContextScope::new(scope, child_ctx);
        f(cscope)
    };
    super::iframe_nav::restore_incumbent_window(scope, global, saved_inc);
    Some(out)
}

/// Count of live child iframe `v8::Context` instances in the current realm.
pub(crate) fn live_context_count(scope: &v8::PinScope<'_, '_>) -> usize {
    iframe_ctx_reg(scope)
        .map(|reg| reg.borrow().contexts.len())
        .unwrap_or(0)
}

/// Get or lazily create a real `BARE_CONTEXT_SNAPSHOT_INDEX` child `v8::Context`
/// for CDP isolated world `world_id`.
///
/// The isolated world receives its own genuine ECMAScript intrinsics (`Object`,
/// `Array`, `Function`, `Promise`, `Error`, ...) and native V8 global lexical
/// environment (`var`/`let`/`const`/`function`/`class` without `with(__iso)`),
/// while inheriting allowed DOM/WebIDL builtins and `Runtime.addBinding` hooks
/// through `proto_proxy` and sharing `host_doc` as `document`.
fn ensure_isolated_world_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    world_id: i64,
    host_doc: Option<Local<'_, v8::Value>>,
    proto_proxy: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Context>> {
    const MAX_ISO_CONTEXTS: usize = 512;
    let reg = ensure_iframe_ctx_reg(scope);
    if let Some(existing) = reg.borrow().iso_contexts.get(&world_id).cloned() {
        return Some(Local::new(scope, &existing));
    }
    if reg.borrow().iso_contexts.len() >= MAX_ISO_CONTEXTS {
        return None;
    }
    let main_ctx = scope.get_current_context();
    let iso_ctx = crate::webidl::core::v8_util::new_bare_child_context(scope, main_ctx);
    // Chrome CDP isolated worlds (e.g. Playwright utility world) are exempt
    // from host-page `script-src` eval restrictions.
    iso_ctx.set_allow_generation_from_strings(true);
    let iso_ctx_g = v8::Global::new(scope, iso_ctx);
    {
        v8::scope!(let hs, scope);
        let iso_ctx_l = Local::new(hs, &iso_ctx_g);
        let cscope = &mut v8::ContextScope::new(hs, iso_ctx_l);
        let iso_proxy = iso_ctx_l.global(cscope);
        let _ = iso_proxy.set_prototype(cscope, proto_proxy.into());
        let iso_flag = v8::Boolean::new(cscope, true);
        priv_set(cscope, iso_proxy, PRIV_CDP_ISO_WORLD, iso_flag.into());
        for alias in ["window", "self"] {
            let k = v8_str(cscope, alias);
            let _ = iso_proxy.define_own_property(
                cscope,
                k.into(),
                iso_proxy.into(),
                PropertyAttribute::NONE,
            );
        }
        if let Some(doc_v) = host_doc.filter(|v| !v.is_null_or_undefined()) {
            let dk = v8_str(cscope, "document");
            let _ =
                iso_proxy.define_own_property(cscope, dk.into(), doc_v, PropertyAttribute::NONE);
        }
    }
    let owner_iframe_id = host_doc
        .and_then(as_obj)
        .and_then(|d| prop_obj(scope, d, "_iframeEl"))
        .and_then(|el| prop_obj(scope, el, "_iframeWin"))
        .and_then(|w| ctx_id_of_win(scope, w));
    {
        let mut borrow = reg.borrow_mut();
        borrow.iso_contexts.insert(world_id, iso_ctx_g);
        if let Some(oid) = owner_iframe_id {
            borrow.iso_owners.insert(world_id, oid);
        }
    }
    let borrow = reg.borrow();
    borrow
        .iso_contexts
        .get(&world_id)
        .map(|g| Local::new(scope, g))
}

fn run_script_in_target_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target_ctx: Local<'_, v8::Context>,
    code: &str,
) -> Result<Option<Local<'s, v8::Value>>, Option<Local<'s, v8::Value>>> {
    let outcome: Result<Option<v8::Global<v8::Value>>, Option<v8::Global<v8::Value>>> =
        diting_runtime::vm::without_cdp_bridge_privileged(|| {
            v8::scope!(let hs, scope);
            let cscope = &mut v8::ContextScope::new(hs, target_ctx);
            let undef: Local<v8::Value> = v8::undefined(cscope).into();
            v8::tc_scope!(let tc, cscope);
            let src_s = v8_str(tc, code);
            let compiled = v8::Script::compile(tc, src_s, None);
            if tc.has_caught() {
                if tc.has_terminated() || tc.is_execution_terminating() {
                    return Err(None);
                }
                let ex = tc.exception().unwrap_or(undef);
                tc.reset();
                Err(Some(v8::Global::new(tc, ex)))
            } else if let Some(script) = compiled {
                let res = script.run(tc);
                if tc.has_caught() {
                    if tc.has_terminated() || tc.is_execution_terminating() {
                        return Err(None);
                    }
                    let ex = tc.exception().unwrap_or(undef);
                    tc.reset();
                    Err(Some(v8::Global::new(tc, ex)))
                } else {
                    Ok(res.map(|v| v8::Global::new(tc, v)))
                }
            } else if tc.has_terminated() || tc.is_execution_terminating() {
                Err(None)
            } else {
                Err(Some(v8::Global::new(tc, undef)))
            }
        });
    match outcome {
        Ok(opt_g) => Ok(opt_g.map(|g| Local::new(scope, g))),
        Err(ex_opt) => Err(ex_opt.map(|g| Local::new(scope, g))),
    }
}

fn call_decl_in_target_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    main_global: Local<'_, v8::Object>,
    target_ctx: Local<'_, v8::Context>,
    decl: &str,
    this_arg: Local<'_, v8::Value>,
    args_val: Local<'_, v8::Value>,
) -> Result<Option<Local<'s, v8::Value>>, Option<Local<'s, v8::Value>>> {
    let mut fwd_globals: Vec<v8::Global<v8::Value>> = Vec::new();
    if let Some(arr_obj) = as_obj(args_val) {
        let len = prop_u32(scope, arr_obj, "length").unwrap_or(0).min(1024);
        fwd_globals.reserve(len as usize);
        for i in 0..len {
            let v = arr_obj
                .get_index(scope, i)
                .unwrap_or_else(|| v8::undefined(scope).into());
            fwd_globals.push(v8::Global::new(scope, v));
        }
    }
    let use_ctx_global =
        this_arg.is_null_or_undefined() || this_arg.strict_equals(main_global.into());
    let this_g = (!use_ctx_global).then(|| v8::Global::new(scope, this_arg));

    let outcome: Result<Option<v8::Global<v8::Value>>, Option<v8::Global<v8::Value>>> =
        diting_runtime::vm::without_cdp_bridge_privileged(|| {
            v8::scope!(let hs, scope);
            let cscope = &mut v8::ContextScope::new(hs, target_ctx);
            let undef: Local<v8::Value> = v8::undefined(cscope).into();
            let wrapped = format!("({decl}\n)");
            v8::tc_scope!(let tc, cscope);
            let src_s = v8_str(tc, &wrapped);
            let compiled = v8::Script::compile(tc, src_s, None);
            if tc.has_caught() {
                if tc.has_terminated() || tc.is_execution_terminating() {
                    return Err(None);
                }
                let ex = tc.exception().unwrap_or(undef);
                tc.reset();
                Err(Some(v8::Global::new(tc, ex)))
            } else if let Some(script) = compiled {
                let fn_val = script.run(tc);
                if tc.has_caught() {
                    if tc.has_terminated() || tc.is_execution_terminating() {
                        return Err(None);
                    }
                    let ex = tc.exception().unwrap_or(undef);
                    tc.reset();
                    Err(Some(v8::Global::new(tc, ex)))
                } else if let Some(func) = fn_val.and_then(as_fn) {
                    let recv: Local<v8::Value> = match this_g.as_ref() {
                        Some(g) => Local::new(tc, g),
                        None => target_ctx.global(tc).into(),
                    };
                    let call_args: Vec<Local<v8::Value>> =
                        fwd_globals.iter().map(|g| Local::new(tc, g)).collect();
                    let res = func.call(tc, recv, &call_args);
                    if tc.has_caught() {
                        if tc.has_terminated() || tc.is_execution_terminating() {
                            return Err(None);
                        }
                        let ex = tc.exception().unwrap_or(undef);
                        tc.reset();
                        Err(Some(v8::Global::new(tc, ex)))
                    } else {
                        Ok(res.map(|v| v8::Global::new(tc, v)))
                    }
                } else {
                    let msg = v8_str(tc, "Given expression does not evaluate to a function");
                    let err = v8::Exception::type_error(tc, msg);
                    Err(Some(v8::Global::new(tc, err)))
                }
            } else if tc.has_terminated() || tc.is_execution_terminating() {
                Err(None)
            } else {
                Err(Some(v8::Global::new(tc, undef)))
            }
        });
    match outcome {
        Ok(opt_g) => Ok(opt_g.map(|g| Local::new(scope, g))),
        Err(ex_opt) => Err(ex_opt.map(|g| Local::new(scope, g))),
    }
}

// `__diting_cdp.evalInFrame(win, script)`: evaluate `script` in the iframe's
// real child `v8::Context`.
webidl_cb!(pub(crate) fn cb_cdp_eval_in_frame(scope, global, args, mut rv) {
    let Some(win) = as_obj(args.get(0)) else {
        let msg = v8_str(scope, "Execution context was destroyed");
        scope.throw_exception(v8::Exception::error(scope, msg));
        return;
    };
    let Some(ctx) = ensure_child_context_for_win(scope, global, win) else {
        let msg = v8_str(scope, "Execution context was destroyed");
        scope.throw_exception(v8::Exception::error(scope, msg));
        return;
    };
    let code = args.get(1).to_rust_string_lossy(scope);
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, global, win.into());
    let res = run_script_in_target_context(scope, ctx, &code);
    super::iframe_nav::restore_incumbent_window(scope, global, saved_inc);
    match res {
        Ok(val) => rv_opt(&mut rv, val),
        Err(Some(ex)) => {
            scope.throw_exception(ex);
        }
        Err(None) => {}
    }
});

// `__diting_cdp.callInFrame(win, decl, thisArg, argsArray)`: compile and call
// `decl` in the iframe's real child `v8::Context`.
webidl_cb!(pub(crate) fn cb_cdp_call_in_frame(scope, global, args, mut rv) {
    let Some(win) = as_obj(args.get(0)) else {
        let msg = v8_str(scope, "Execution context was destroyed");
        scope.throw_exception(v8::Exception::error(scope, msg));
        return;
    };
    let Some(ctx) = ensure_child_context_for_win(scope, global, win) else {
        let msg = v8_str(scope, "Execution context was destroyed");
        scope.throw_exception(v8::Exception::error(scope, msg));
        return;
    };
    let decl = args.get(1).to_rust_string_lossy(scope);
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, global, win.into());
    let res = call_decl_in_target_context(scope, global, ctx, &decl, args.get(2), args.get(3));
    super::iframe_nav::restore_incumbent_window(scope, global, saved_inc);
    match res {
        Ok(val) => rv_opt(&mut rv, val),
        Err(Some(ex)) => {
            scope.throw_exception(ex);
        }
        Err(None) => {}
    }
});

// `__diting_cdp.evalIsolatedWorld(worldId, hostDoc, protoProxy, script)`:
// evaluate `script` in a real `BARE_CONTEXT_SNAPSHOT_INDEX` isolated world.
webidl_cb!(pub(crate) fn cb_cdp_eval_isolated_world(scope, args, mut rv) {
    let world_id = args.get(0).integer_value(scope).unwrap_or(0);
    let host_doc = Some(args.get(1));
    let Some(proto_proxy) = as_obj(args.get(2)) else {
        let msg = v8_str(scope, "Execution context was destroyed");
        scope.throw_exception(v8::Exception::error(scope, msg));
        return;
    };
    let Some(ctx) = ensure_isolated_world_context(scope, world_id, host_doc, proto_proxy) else {
        let msg = v8_str(scope, "Execution context was destroyed");
        scope.throw_exception(v8::Exception::error(scope, msg));
        return;
    };
    let code = args.get(3).to_rust_string_lossy(scope);
    match run_script_in_target_context(scope, ctx, &code) {
        Ok(val) => rv_opt(&mut rv, val),
        Err(Some(ex)) => {
            scope.throw_exception(ex);
        }
        Err(None) => {}
    }
});

// `__diting_cdp.callIsolatedWorld(worldId, hostDoc, protoProxy, decl, thisArg, argsArray)`:
// compile and invoke `decl` in a real `BARE_CONTEXT_SNAPSHOT_INDEX` isolated world.
webidl_cb!(pub(crate) fn cb_cdp_call_isolated_world(scope, global, args, mut rv) {
    let world_id = args.get(0).integer_value(scope).unwrap_or(0);
    let host_doc = Some(args.get(1));
    let Some(proto_proxy) = as_obj(args.get(2)) else {
        let msg = v8_str(scope, "Execution context was destroyed");
        scope.throw_exception(v8::Exception::error(scope, msg));
        return;
    };
    let Some(ctx) = ensure_isolated_world_context(scope, world_id, host_doc, proto_proxy) else {
        let msg = v8_str(scope, "Execution context was destroyed");
        scope.throw_exception(v8::Exception::error(scope, msg));
        return;
    };
    let decl = args.get(3).to_rust_string_lossy(scope);
    match call_decl_in_target_context(scope, global, ctx, &decl, args.get(4), args.get(5)) {
        Ok(val) => rv_opt(&mut rv, val),
        Err(Some(ex)) => {
            scope.throw_exception(ex);
        }
        Err(None) => {}
    }
});
