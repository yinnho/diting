//! CDP isolated world (`Page.createIsolatedWorld`) V8 context lifecycle and execution.
//!
//! Extracted from `iframe_context.rs` to keep both modules concise. Each CDP
//! isolated world runs inside its own `BARE_CONTEXT_SNAPSHOT_INDEX` `v8::Context`
//! with genuine ECMAScript intrinsics (`Object`, `Array`, `Function`, `Promise`,
//! `Error`, ...) and native global lexical bindings, while inheriting allowed
//! DOM/WebIDL globals through `proto_proxy` whose target inherits from this
//! isolated world's own `Object.prototype` (never main-world `Object.prototype`).

use v8::{self, Local, PropertyAttribute};

use super::iframe_context::{
    PRIV_IFRAME_CHILD_TOP_GLOBAL, ctx_id_of_win, ensure_iframe_ctx_reg, iframe_ctx_reg,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, priv_get, priv_set, prop_obj, prop_u32, webidl_cb,
};
use crate::webidl::fetch::blob_form::v8_str;

const PRIV_CDP_ISO_WORLD: &[u8] = b"diting#cdpIsoWorld";

macro_rules! take_tc_err {
    ($tc:expr, $undef:expr) => {{
        if $tc.has_terminated() || $tc.is_execution_terminating() {
            None
        } else {
            let ex = $tc.exception().unwrap_or($undef);
            $tc.reset();
            Some(v8::Global::new($tc, ex))
        }
    }};
}

fn compile_and_run_in_ctx<'s>(
    cscope: &mut v8::PinScope<'s, '_>,
    code: &str,
    undef: Local<'s, v8::Value>,
) -> Result<Option<Local<'s, v8::Value>>, Option<v8::Global<v8::Value>>> {
    v8::tc_scope!(let tc, cscope);
    let src_s = v8_str(tc, code);
    let compiled = v8::Script::compile(tc, src_s, None);
    if tc.has_caught() {
        Err(take_tc_err!(tc, undef))
    } else if let Some(script) = compiled {
        let res = script.run(tc);
        if tc.has_caught() {
            Err(take_tc_err!(tc, undef))
        } else {
            Ok(res)
        }
    } else if tc.has_terminated() || tc.is_execution_terminating() {
        Err(None)
    } else {
        Err(Some(v8::Global::new(tc, undef)))
    }
}

fn run_script_in_target_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target_ctx: Local<'_, v8::Context>,
    code: &str,
) -> Result<Option<Local<'s, v8::Value>>, Option<Local<'s, v8::Value>>> {
    let outcome = diting_runtime::vm::without_cdp_bridge_privileged(|| {
        v8::scope!(let hs, scope);
        let cscope = &mut v8::ContextScope::new(hs, target_ctx);
        let undef: Local<v8::Value> = v8::undefined(cscope).into();
        compile_and_run_in_ctx(cscope, code, undef).map(|r| r.map(|v| v8::Global::new(cscope, v)))
    });
    outcome
        .map(|opt_g| opt_g.map(|g| Local::new(scope, g)))
        .map_err(|ex_opt| ex_opt.map(|g| Local::new(scope, g)))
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
    let outcome = diting_runtime::vm::without_cdp_bridge_privileged(|| {
        v8::scope!(let hs, scope);
        let cscope = &mut v8::ContextScope::new(hs, target_ctx);
        let undef: Local<v8::Value> = v8::undefined(cscope).into();
        let wrapped = format!("({decl}\n)");
        let fn_val = compile_and_run_in_ctx(cscope, &wrapped, undef)?;
        let Some(func) = fn_val.and_then(as_fn) else {
            let msg = v8_str(cscope, "Given expression does not evaluate to a function");
            let err = v8::Exception::type_error(cscope, msg);
            return Err(Some(v8::Global::new(cscope, err)));
        };
        let recv: Local<v8::Value> = this_g.as_ref().map_or_else(
            || target_ctx.global(cscope).into(),
            |g| Local::new(cscope, g),
        );
        let call_args: Vec<Local<v8::Value>> =
            fwd_globals.iter().map(|g| Local::new(cscope, g)).collect();
        v8::tc_scope!(let tc, cscope);
        let res = func.call(tc, recv, &call_args);
        if tc.has_caught() {
            Err(take_tc_err!(tc, undef))
        } else {
            Ok(res.map(|v| v8::Global::new(tc, v)))
        }
    });
    outcome
        .map(|opt_g| opt_g.map(|g| Local::new(scope, g)))
        .map_err(|ex_opt| ex_opt.map(|g| Local::new(scope, g)))
}

/// True when `obj` is the global proxy of a CDP isolated world `v8::Context`.
pub(crate) fn is_isolated_world_global(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    priv_get(scope, obj, PRIV_CDP_ISO_WORLD).is_some_and(|v| v.boolean_value(scope))
}

/// Get or lazily create a real `BARE_CONTEXT_SNAPSHOT_INDEX` child `v8::Context`
/// for CDP isolated world `world_id`.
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
    let main_global = main_ctx.global(scope);
    let iso_ctx = crate::webidl::core::v8_util::new_bare_child_context(scope, main_ctx);
    // Chrome CDP isolated worlds (e.g. Playwright utility world) are exempt
    // from host-page `script-src` eval restrictions.
    iso_ctx.set_allow_generation_from_strings(true);
    let iso_ctx_g = v8::Global::new(scope, iso_ctx);
    let is_child_frame = host_doc.is_some_and(|v| !v.is_null_or_undefined());
    {
        v8::scope!(let hs, scope);
        let iso_ctx_l = Local::new(hs, &iso_ctx_g);
        let cscope = &mut v8::ContextScope::new(hs, iso_ctx_l);
        let iso_proxy = iso_ctx_l.global(cscope);
        // Link `proto_proxy`'s backing target to this isolated world's own
        // `Object.prototype` so `window instanceof Object`, `String(window)`,
        // `window.toString()`, and `window.hasOwnProperty` work without ever
        // exposing main-world `Object.prototype` mutations.
        if let Some(obj_ctor) = prop_obj(cscope, iso_proxy, "Object")
            && let Some(iso_obj_proto) = prop_obj(cscope, obj_ctor, "prototype")
            && let Ok(proxy) = Local::<v8::Proxy>::try_from(proto_proxy)
            && let Some(target_obj) = as_obj(proxy.get_target(cscope))
        {
            let _ = target_obj.set_prototype(cscope, iso_obj_proto.into());
        }
        let _ = iso_proxy.set_prototype(cscope, proto_proxy.into());
        let iso_flag = v8::Boolean::new(cscope, true);
        priv_set(cscope, iso_proxy, PRIV_CDP_ISO_WORLD, iso_flag.into());
        // Link top global so `v8_util::ops_obj` resolves `_OPS` even when
        // entered directly with `current_context == iso_ctx`.
        crate::dom_wrapper::mark_child_iframes_present(cscope);
        priv_set(
            cscope,
            iso_proxy,
            PRIV_IFRAME_CHILD_TOP_GLOBAL,
            main_global.into(),
        );
        // `[Symbol.toStringTag] = "Window"` so `String(window)` and
        // `Object.prototype.toString.call(window)` both return `"[object Window]"`.
        let tag_sym = v8::Symbol::get_to_string_tag(cscope);
        let tag_val = v8_str(cscope, "Window");
        let _ = iso_proxy.define_own_property(
            cscope,
            tag_sym.into(),
            tag_val.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        // Define `window`, `self`, `frames` -> `iso_proxy` so they never leak
        // main-world `globalThis`. On the main frame, `top` and `parent` also
        // alias `iso_proxy` (in child iframes they resolve to parent/top frame).
        let aliases: &[&str] = if is_child_frame {
            &["window", "self", "frames"]
        } else {
            &["window", "self", "frames", "top", "parent"]
        };
        for alias in aliases {
            let k = v8_str(cscope, alias);
            let _ = iso_proxy.define_own_property(
                cscope,
                k.into(),
                iso_proxy.into(),
                PropertyAttribute::NONE,
            );
        }
        // Match Chrome: `window.customElements` is `null` in CDP isolated worlds.
        let ce_k = v8_str(cscope, "customElements");
        let nl: Local<v8::Value> = v8::null(cscope).into();
        let _ = iso_proxy.define_own_property(
            cscope,
            ce_k.into(),
            nl,
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        if let Some(doc_v) = host_doc.filter(|v| !v.is_null_or_undefined()) {
            let dk = v8_str(cscope, "document");
            let _ =
                iso_proxy.define_own_property(cscope, dk.into(), doc_v, PropertyAttribute::NONE);
        }
        crate::webidl::core::world_membrane::set_world_iso_win(
            cscope,
            main_global,
            world_id,
            iso_proxy,
        );
    }
    let owner_iframe_id = host_doc
        .and_then(as_obj)
        .map(|d| crate::webidl::core::dispatch::unwrap_platform_proxy(scope, d).unwrap_or(d))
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

/// Dispose a single CDP isolated world `v8::Context` by `world_id` so session
/// detach / frame detach never exhausts `MAX_ISO_CONTEXTS = 512`.
pub(crate) fn dispose_isolated_world_context(
    scope: &mut v8::PinScope<'_, '_>,
    world_id: i64,
) -> bool {
    let Some(reg) = iframe_ctx_reg(scope) else {
        return false;
    };
    let removed = {
        let mut borrow = reg.borrow_mut();
        borrow.iso_owners.remove(&world_id);
        borrow.iso_contexts.remove(&world_id)
    };
    if let Some(iso_g) = removed {
        let cur_global = scope.get_current_context().global(scope);
        let main_global = super::iframe_context::top_global_for_child_global(scope, cur_global)
            .unwrap_or(cur_global);
        crate::webidl::core::world_membrane::delete_world(scope, main_global, world_id);
        let local_ctx = Local::new(scope, &iso_g);
        if local_ctx != scope.get_current_context() {
            local_ctx.clear_all_slots();
        }
        return true;
    }
    false
}

// `__diting_cdp.disposeIsolatedWorld(worldId)`: release V8 context & slots for
// a destroyed CDP isolated world.
webidl_cb!(pub(crate) fn cb_cdp_dispose_isolated_world(scope, args, mut rv) {
    let world_id = args.get(0).integer_value(scope).unwrap_or(0);
    let ok = dispose_isolated_world_context(scope, world_id);
    rv.set_bool(ok);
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

webidl_cb!(pub(crate) fn cb_cdp_eval_in_frame(scope, global, args, mut rv) {
    let Some(ctx) = as_obj(args.get(0))
        .and_then(|w| super::iframe_context::ensure_child_context_for_win(scope, global, w))
    else {
        let msg = v8_str(scope, "Execution context was destroyed");
        scope.throw_exception(v8::Exception::error(scope, msg));
        return;
    };
    let win = as_obj(args.get(0)).unwrap();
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

webidl_cb!(pub(crate) fn cb_cdp_call_in_frame(scope, global, args, mut rv) {
    let Some(ctx) = as_obj(args.get(0))
        .and_then(|w| super::iframe_context::ensure_child_context_for_win(scope, global, w))
    else {
        let msg = v8_str(scope, "Execution context was destroyed");
        scope.throw_exception(v8::Exception::error(scope, msg));
        return;
    };
    let win = as_obj(args.get(0)).unwrap();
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
