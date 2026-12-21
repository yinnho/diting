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
    as_fn, as_obj, priv_get, priv_get_fn, priv_get_obj, priv_set, prop_bool, prop_fn, prop_i32,
    prop_obj, prop_u32, webidl_cb,
};
use crate::webidl::fetch::blob_form::v8_str;

const PRIV_IFRAME_CTX_ID: &[u8] = b"diting#iframeCtxId";
const PRIV_IFRAME_CHILD_WIN: &[u8] = b"diting#iframeChildWin";
const PRIV_IFRAME_CHILD_TOP_GLOBAL: &[u8] = b"diting#iframeChildTopGlobal";
const PRIV_CHILD_ASYNC_FN_CTOR: &[u8] = b"diting#childAsyncFnCtor";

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
];

#[derive(Default)]
pub(crate) struct IframeContextRegistry {
    next_id: u32,
    contexts: HashMap<u32, v8::Global<v8::Context>>,
    iso_contexts: HashMap<i64, v8::Global<v8::Context>>,
    /// Maps CDP isolated `world_id` -> owning child iframe `ctx_id` so detaching
    /// or navigating a child iframe evicts its isolated-world contexts too.
    iso_owners: HashMap<i64, u32>,
}

impl IframeContextRegistry {
    pub(crate) fn clear_with_scope(&mut self, scope: &mut v8::PinScope<'_, '_, ()>) {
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
        self.contexts.clear();
        self.iso_contexts.clear();
        self.iso_owners.clear();
    }

    fn dispose_id(&mut self, scope: &mut v8::PinScope<'_, '_>, id: u32) {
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

fn ensure_iframe_ctx_reg(scope: &mut v8::PinScope<'_, '_>) -> IframeContextSlot {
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

fn iframe_ctx_reg(scope: &v8::PinScope<'_, '_>) -> Option<IframeContextSlot> {
    if let Some(realm) = crate::realm_state::realm_from_scope(scope) {
        return realm.iframe_contexts.borrow().clone();
    }
    scope.get_slot::<IframeContextSlot>().cloned()
}

fn priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, name: &[u8]) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_utf8(scope, name, v8::NewStringType::Internalized)
        .unwrap_or_else(|| v8::String::empty(scope));
    v8::Private::for_api(scope, Some(k))
}

fn ctx_id_of_win(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>) -> Option<u32> {
    priv_get(scope, win, PRIV_IFRAME_CTX_ID)
        .and_then(|v| v.uint32_value(scope))
        .filter(|&id| id > 0)
}

webidl_cb!(fn cb_child_method_forward(scope, args, mut rv) -> Option<()> {
    let orig = as_fn(args.data())?;
    let argc = args.length().max(0) as usize;
    let mut fwd = Vec::with_capacity(argc);
    for i in 0..argc {
        fwd.push(args.get(i as i32));
    }
    rv_opt(&mut rv, orig.call(scope, args.this().into(), &fwd));
});

/// Look up the `_IframeWindow` backing object for a child `v8::Context` global
/// (`JSGlobalProxy` or inner `JSGlobalObject`).
pub(crate) fn win_for_child_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_obj(scope, obj, PRIV_IFRAME_CHILD_WIN)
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

        // Capture child context's unwrapped native AsyncFunction constructor
        // before `wrap_function_ctor_family_in_context` wraps Function /
        // AsyncFunction for Trusted Types & CSP reporting.
        {
            v8::tc_scope!(let tc, cscope);
            let expr = v8_str(tc, "(async function(){}).constructor");
            if let Some(af) = v8::Script::compile(tc, expr, None)
                .and_then(|s| s.run(tc))
                .and_then(as_fn)
            {
                priv_set(tc, child_proxy, PRIV_CHILD_ASYNC_FN_CTOR, af.into());
            }
            if tc.has_caught() {
                tc.reset();
            }
        }

        // Wrap child's Function / AsyncFunction / GeneratorFunction /
        // AsyncGeneratorFunction constructors for Trusted Types & CSP samples.
        crate::webidl::security::trusted_types_sinks::wrap_function_ctor_family_in_context(
            cscope,
            child_proxy,
            false,
        );

        // Build `child_proto` between `inner_global` and `win` so bare global
        // calls to Window / EventTarget methods inherit `child_ctx` as their
        // creation context and coerce `this = undefined` to `child_proxy`.
        let child_proto = v8::Object::new(cscope);
        let _ = child_proto.set_prototype(cscope, win.into());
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

        // Link the child context's global object prototype directly to
        // `child_proto -> win` so all DOM/WebIDL properties on `win` and
        // `_IframeWindow.prototype -> Window.prototype -> EventTarget.prototype`
        // are inherited seamlessly while fresh V8 intrinsics (`Object`,
        // `Array`, `Function`, `Promise`, `Error`, `eval`, ...) and author
        // globals remain own properties of the child context.
        let _ = child_proxy.set_prototype(cscope, child_proto.into());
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
        // `navigator`, `screen`, `console`, `crypto`, and `performance` objects
        // directly on `child_proxy` so `navigator.constructor.constructor(...)`
        // stays strictly inside `child_ctx` and cannot reach parent `Function`.
        let is_xo_or_sb = super::iframe_nav::frame_el_of_win(cscope, win)
            .is_some_and(|fe| !super::iframe_nav::is_same_origin_with_host(cscope, top_global, fe));
        if is_xo_or_sb {
            install_isolated_child_globals(cscope, top_global, child_proxy);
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

/// Install fresh child-realm `navigator`, `screen`, `console`, `crypto`, and
/// `performance` objects on a cross-origin/sandboxed iframe's `child_proxy`.
/// Every object and function created here belongs to `cscope`, severing any
/// `*.constructor.constructor` prototype-chain path back to the parent realm.
fn install_isolated_child_globals(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
) {
    let copy_prim = |sc: &mut v8::PinScope<'_, '_>,
                     src: Local<'_, v8::Object>,
                     dst: Local<'_, v8::Object>,
                     key: &str| {
        if let Some(v) = crate::webidl::fetch::blob_form::get_prop(sc, src, key) {
            if v.is_string() || v.is_number() || v.is_boolean() || v.is_null() {
                let k = v8_str(sc, key);
                let _ = dst.set(sc, k.into(), v);
            }
        }
    };

    // Child-realm `navigator`
    let nav = v8::Object::new(cscope);
    if let Some(top_nav) = prop_obj(cscope, top_global, "navigator") {
        for k in [
            "userAgent",
            "appName",
            "appVersion",
            "appCodeName",
            "platform",
            "vendor",
            "product",
            "language",
            "cookieEnabled",
            "onLine",
            "hardwareConcurrency",
            "maxTouchPoints",
            "webdriver",
        ] {
            copy_prim(cscope, top_nav, nav, k);
        }
        let langs = v8::Array::new(cscope, 0);
        if let Some(src_langs) = prop_obj(cscope, top_nav, "languages") {
            let n = prop_u32(cscope, src_langs, "length").unwrap_or(0).min(16);
            for i in 0..n {
                if let Some(v) = src_langs.get_index(cscope, i).filter(|v| v.is_string()) {
                    let _ = langs.set_index(cscope, i, v);
                }
            }
        }
        let lk = v8_str(cscope, "languages");
        let _ = nav.set(cscope, lk.into(), langs.into());
    }
    let nk = v8_str(cscope, "navigator");
    let _ = child_proxy.define_own_property(cscope, nk.into(), nav.into(), PropertyAttribute::NONE);

    // Child-realm `screen`
    let scr = v8::Object::new(cscope);
    if let Some(top_scr) = prop_obj(cscope, top_global, "screen") {
        for k in [
            "width",
            "height",
            "availWidth",
            "availHeight",
            "availLeft",
            "availTop",
            "colorDepth",
            "pixelDepth",
        ] {
            copy_prim(cscope, top_scr, scr, k);
        }
    }
    let sk = v8_str(cscope, "screen");
    let _ = child_proxy.define_own_property(cscope, sk.into(), scr.into(), PropertyAttribute::NONE);

    // Child-realm `console`
    let con = v8::Object::new(cscope);
    let noop_cb = |scope: &mut v8::PinScope<'_, '_>,
                   args: v8::FunctionCallbackArguments<'_>,
                   rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |_, _, mut rv| {
            rv.set_undefined();
        });
    };
    for m in [
        "log", "warn", "error", "debug", "info", "trace", "dir", "clear",
    ] {
        if let Some(f) = v8::Function::new(cscope, noop_cb) {
            let mk = v8_str(cscope, m);
            let _ = con.set(cscope, mk.into(), f.into());
        }
    }
    let ck = v8_str(cscope, "console");
    let _ = child_proxy.define_own_property(cscope, ck.into(), con.into(), PropertyAttribute::NONE);

    // Child-realm `performance`
    let perf = v8::Object::new(cscope);
    let now_cb = |scope: &mut v8::PinScope<'_, '_>,
                  args: v8::FunctionCallbackArguments<'_>,
                  rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, _, mut rv| {
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64() * 1000.0)
                .unwrap_or(0.0);
            rv.set(v8::Number::new(sc, ms % 1_000_000.0).into());
        });
    };
    if let Some(f) = v8::Function::new(cscope, now_cb) {
        let k = v8_str(cscope, "now");
        let _ = perf.set(cscope, k.into(), f.into());
    }
    let pk = v8_str(cscope, "performance");
    let _ =
        child_proxy.define_own_property(cscope, pk.into(), perf.into(), PropertyAttribute::NONE);

    // Child-realm `crypto`
    let cry = v8::Object::new(cscope);
    let grv_cb = |scope: &mut v8::PinScope<'_, '_>,
                  args: v8::FunctionCallbackArguments<'_>,
                  rv: v8::ReturnValue<'_, v8::Value>| {
        diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |sc, args, mut rv| {
            let v = args.get(0);
            if let Ok(ta) = Local::<v8::ArrayBufferView>::try_from(v) {
                let len = ta.byte_length().min(65536);
                let mut buf = vec![0u8; len];
                let mut seed = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0x9e37_79b9_7f4a_7c15);
                for b in &mut buf {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    *b = (seed & 0xff) as u8;
                }
                let off = ta.byte_offset();
                if let Some(ab) = ta.buffer(sc) {
                    let store = ab.get_backing_store();
                    for (i, byte) in buf.iter().enumerate() {
                        if let Some(cell) = store.get(off + i) {
                            cell.set(*byte);
                        }
                    }
                }
                rv.set(v);
            } else {
                rv.set_undefined();
            }
        });
    };
    if let Some(f) = v8::Function::new(cscope, grv_cb) {
        let k = v8_str(cscope, "getRandomValues");
        let _ = cry.set(cscope, k.into(), f.into());
    }
    let crk = v8_str(cscope, "crypto");
    let _ =
        child_proxy.define_own_property(cscope, crk.into(), cry.into(), PropertyAttribute::NONE);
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
        .unwrap_or_default();
    let child_ctx = ensure_child_context_for_win(scope, parent_global, win)?;
    let cscope = &mut v8::ContextScope::new(scope, child_ctx);
    let src = v8::String::new(cscope, code_str)?;
    let script = if !origin_str.is_empty() {
        let name = v8_str(cscope, &origin_str);
        let origin = v8::ScriptOrigin::new(
            cscope,
            name.into(),
            0,
            0,
            false,
            -1,
            None,
            false,
            false,
            false,
            None,
        );
        v8::Script::compile(cscope, src, Some(&origin))?
    } else {
        v8::Script::compile(cscope, src, None)?
    };
    script.run(cscope)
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
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, top_global, win.into());
    let res = {
        let cscope = &mut v8::ContextScope::new(scope, child_ctx);
        let child_proxy = child_ctx.global(cscope);
        prop_fn(cscope, child_proxy, "eval")
            .and_then(|ef| ef.call(cscope, child_proxy.into(), &[code]))
    };
    super::iframe_nav::restore_incumbent_window(scope, top_global, saved_inc);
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
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, top_global, win.into());
    let res = {
        let cscope = &mut v8::ContextScope::new(scope, child_ctx);
        let child_proxy = child_ctx.global(cscope);
        prop_fn(cscope, child_proxy, "Function")
            .and_then(|fc| fc.new_instance(cscope, fn_args))
            .map(Local::<v8::Value>::from)
    };
    super::iframe_nav::restore_incumbent_window(scope, top_global, saved_inc);
    res
}

/// Compile and invoke an ES module async wrapper natively inside the iframe's
/// child `v8::Context`, with direct access to all iframe globals and intrinsics
/// (replacing the 4,096-key parameter scraping loop).
#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_and_call_module_in_child<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    body: &str,
    import_meta: Local<'_, v8::Value>,
    iframe_import_fn: Local<'_, v8::Value>,
    exports_obj: Local<'_, v8::Value>,
) -> Result<Option<Local<'s, v8::Value>>, Local<'s, v8::Value>> {
    let Some(child_ctx) = ensure_child_context_for_win(scope, parent_global, win) else {
        return Ok(None);
    };
    let cscope = &mut v8::ContextScope::new(scope, child_ctx);
    let child_proxy = child_ctx.global(cscope);
    let Some(async_ctor) = priv_get_fn(cscope, child_proxy, PRIV_CHILD_ASYNC_FN_CTOR) else {
        return Ok(None);
    };
    let params: [Local<v8::Value>; 4] = [
        v8_str(cscope, "__import_meta").into(),
        v8_str(cscope, "__worker_import").into(),
        v8_str(cscope, "__exports").into(),
        v8_str(cscope, body).into(),
    ];
    let compiled = {
        v8::tc_scope!(let tc, cscope);
        let fn_obj = diting_runtime::vm::with_internal_codegen_allowed(tc, |s| {
            async_ctor.new_instance(s, &params)
        });
        if tc.has_caught() {
            if tc.has_terminated() {
                return Err(v8::undefined(tc).into());
            }
            let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            tc.reset();
            Err(ex)
        } else {
            Ok(fn_obj.and_then(|o| as_fn(Local::<v8::Value>::from(o))))
        }
    };
    let async_fn = match compiled {
        Ok(Some(f)) => f,
        Ok(None) => return Ok(None),
        Err(ex) => return Err(ex),
    };
    let undef: Local<v8::Value> = v8::undefined(cscope).into();
    let call_args = [import_meta, iframe_import_fn, exports_obj];
    v8::tc_scope!(let tc, cscope);
    let res = async_fn.call(tc, undef, &call_args);
    if tc.has_caught() {
        if tc.has_terminated() {
            return Err(undef);
        }
        let ex = tc.exception().unwrap_or(undef);
        tc.reset();
        Err(ex)
    } else {
        Ok(res)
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
            scope.enqueue_microtask(cb);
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
            tc.reset();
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
            tc.reset();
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
    let saved_inc = super::iframe_nav::swap_incumbent_window(scope, global, win.into());
    let out = {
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
) -> Result<Option<Local<'s, v8::Value>>, Local<'s, v8::Value>> {
    let outcome: Result<Option<v8::Global<v8::Value>>, v8::Global<v8::Value>> =
        diting_runtime::vm::without_cdp_bridge_privileged(|| {
            v8::scope!(let hs, scope);
            let cscope = &mut v8::ContextScope::new(hs, target_ctx);
            let undef: Local<v8::Value> = v8::undefined(cscope).into();
            v8::tc_scope!(let tc, cscope);
            let src_s = v8_str(tc, code);
            let compiled = v8::Script::compile(tc, src_s, None);
            if tc.has_caught() {
                if tc.has_terminated() {
                    return Err(v8::Global::new(tc, undef));
                }
                let ex = tc.exception().unwrap_or(undef);
                tc.reset();
                Err(v8::Global::new(tc, ex))
            } else if let Some(script) = compiled {
                let res = script.run(tc);
                if tc.has_caught() {
                    if tc.has_terminated() {
                        return Err(v8::Global::new(tc, undef));
                    }
                    let ex = tc.exception().unwrap_or(undef);
                    tc.reset();
                    Err(v8::Global::new(tc, ex))
                } else {
                    Ok(res.map(|v| v8::Global::new(tc, v)))
                }
            } else {
                Err(v8::Global::new(tc, undef))
            }
        });
    match outcome {
        Ok(opt_g) => Ok(opt_g.map(|g| Local::new(scope, g))),
        Err(ex_g) => Err(Local::new(scope, ex_g)),
    }
}

fn call_decl_in_target_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    main_global: Local<'_, v8::Object>,
    target_ctx: Local<'_, v8::Context>,
    decl: &str,
    this_arg: Local<'_, v8::Value>,
    args_val: Local<'_, v8::Value>,
) -> Result<Option<Local<'s, v8::Value>>, Local<'s, v8::Value>> {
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

    let outcome: Result<Option<v8::Global<v8::Value>>, v8::Global<v8::Value>> =
        diting_runtime::vm::without_cdp_bridge_privileged(|| {
            v8::scope!(let hs, scope);
            let cscope = &mut v8::ContextScope::new(hs, target_ctx);
            let undef: Local<v8::Value> = v8::undefined(cscope).into();
            let wrapped = format!("({decl}\n)");
            v8::tc_scope!(let tc, cscope);
            let src_s = v8_str(tc, &wrapped);
            let compiled = v8::Script::compile(tc, src_s, None);
            if tc.has_caught() {
                if tc.has_terminated() {
                    return Err(v8::Global::new(tc, undef));
                }
                let ex = tc.exception().unwrap_or(undef);
                tc.reset();
                Err(v8::Global::new(tc, ex))
            } else if let Some(script) = compiled {
                let fn_val = script.run(tc);
                if tc.has_caught() {
                    if tc.has_terminated() {
                        return Err(v8::Global::new(tc, undef));
                    }
                    let ex = tc.exception().unwrap_or(undef);
                    tc.reset();
                    Err(v8::Global::new(tc, ex))
                } else if let Some(func) = fn_val.and_then(as_fn) {
                    let recv: Local<v8::Value> = match this_g.as_ref() {
                        Some(g) => Local::new(tc, g),
                        None => target_ctx.global(tc).into(),
                    };
                    let call_args: Vec<Local<v8::Value>> =
                        fwd_globals.iter().map(|g| Local::new(tc, g)).collect();
                    let res = func.call(tc, recv, &call_args);
                    if tc.has_caught() {
                        if tc.has_terminated() {
                            return Err(v8::Global::new(tc, undef));
                        }
                        let ex = tc.exception().unwrap_or(undef);
                        tc.reset();
                        Err(v8::Global::new(tc, ex))
                    } else {
                        Ok(res.map(|v| v8::Global::new(tc, v)))
                    }
                } else {
                    let msg = v8_str(tc, "Given expression does not evaluate to a function");
                    let err = v8::Exception::type_error(tc, msg);
                    Err(v8::Global::new(tc, err))
                }
            } else {
                Err(v8::Global::new(tc, undef))
            }
        });
    match outcome {
        Ok(opt_g) => Ok(opt_g.map(|g| Local::new(scope, g))),
        Err(ex_g) => Err(Local::new(scope, ex_g)),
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
        Err(ex) => {
            scope.throw_exception(ex);
        }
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
        Err(ex) => {
            scope.throw_exception(ex);
        }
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
        Err(ex) => {
            scope.throw_exception(ex);
        }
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
        Err(ex) => {
            scope.throw_exception(ex);
        }
    }
});
