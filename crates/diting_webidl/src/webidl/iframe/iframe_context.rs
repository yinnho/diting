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
}

impl IframeContextRegistry {
    pub(crate) fn clear_with_scope(&mut self, scope: &mut v8::PinScope<'_, '_, ()>) {
        let drained: Vec<v8::Global<v8::Context>> = self.contexts.drain().map(|(_, c)| c).collect();
        for ctx_g in drained {
            let local_ctx = Local::new(scope, &ctx_g);
            local_ctx.clear_all_slots();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.contexts.clear();
    }

    fn dispose_id(&mut self, scope: &mut v8::PinScope<'_, '_>, id: u32) {
        if let Some(ctx_g) = self.contexts.remove(&id) {
            let local_ctx = Local::new(scope, &ctx_g);
            local_ctx.clear_all_slots();
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn len(&self) -> usize {
        self.contexts.len()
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
    let tok = main_ctx.get_security_token(scope);
    let mq = main_ctx
        .get_microtask_queue()
        .map(|q| (q as *const v8::MicrotaskQueue).cast_mut());
    // Deserialize the bare ECMAScript-only snapshot context when running on a
    // snapshot-backed isolate (so zero main-window WebIDL own properties shadow
    // `_IframeWindow`), falling back to a fresh bare context on non-snapshot
    // isolates (`Vm::new`).
    let child_ctx = v8::Context::from_snapshot(
        scope,
        diting_runtime::vm::BARE_CONTEXT_SNAPSHOT_INDEX,
        v8::ContextOptions {
            microtask_queue: mq,
            ..Default::default()
        },
    )
    .unwrap_or_else(|| {
        let global_tmpl = v8::ObjectTemplate::new(scope);
        v8::Context::new(
            scope,
            v8::ContextOptions {
                global_template: Some(global_tmpl),
                microtask_queue: mq,
                ..Default::default()
            },
        )
    });
    diting_runtime::vm::inherit_realm_slots(main_ctx, child_ctx);
    child_ctx.set_security_token(tok);
    // Route `eval` / `new Function` inside the iframe through our CSP /
    // Trusted Types gate (`trusted_types::evaluate_codegen_from_strings`).
    child_ctx.set_allow_generation_from_strings(false);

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
                .build(cscope);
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

        // Define `window`, `self`, `frames` directly on the child global proxy
        // so `this === window && window === self && window === globalThis &&
        // frames === window` holds natively inside the child context.
        for alias in ["window", "self", "frames"] {
            let k = v8_str(cscope, alias);
            let _ = child_proxy.define_own_property(
                cscope,
                k.into(),
                child_proxy.into(),
                PropertyAttribute::NONE,
            );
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
) -> Option<Local<'s, v8::Value>> {
    if code_str.trim().is_empty() {
        return None;
    }
    let child_ctx = ensure_child_context_for_win(scope, parent_global, win)?;
    let cscope = &mut v8::ContextScope::new(scope, child_ctx);
    let src = v8::String::new(cscope, code_str)?;
    let script = v8::Script::compile(cscope, src, None)?;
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

/// Count of live child iframe `v8::Context` instances in the current realm.
pub(crate) fn live_context_count(scope: &v8::PinScope<'_, '_>) -> usize {
    iframe_ctx_reg(scope)
        .map(|reg| reg.borrow().contexts.len())
        .unwrap_or(0)
}
