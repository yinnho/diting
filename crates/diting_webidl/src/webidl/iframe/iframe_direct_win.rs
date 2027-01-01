//! Blink `LocalDOMWindow`-style 1-hop direct native bindings for same-origin,
//! non-sandboxed child iframes (`!is_xo_or_sb`).
//!
//! Eliminates the 3-hop `cb_child_method_forward -> cb_iframe_win_method ->
//! wrap_iframe_timer_cb (FunctionTemplate + v8::Array + 2x SetPrivate) ->
//! call_global("setTimeout")` chain on `CHILD_BOUND_HOT` while leaving
//! cross-origin / sandboxed iframes on `cb_child_method_forward` +
//! `call_xo_forwarded` 100% untouched.

use super::iframe_context::{is_global_xo_or_sb, unwrap_iframe_win};
use super::iframe_nav::frame_el_of_win;
use super::iframe_win::wrap_iframe_timer_cb;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, idx_fn, idx_i32, idx_obj, priv_call, prop_fn, prop_i32, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_global, v8_str};
use v8::{Local, PropertyAttribute};

webidl_cb!(pub(super) fn cb_iframe_win_event_get(scope, args, mut rv) {
    let target = unwrap_iframe_win(scope, args.this());
    let pk = crate::realm_state::cached_ev_priv(scope, 3, b"diting#current-event");
    if let Some(val) = target.get_private(scope, pk) {
        rv.set(val);
        return;
    }
    rv.set_undefined();
});

webidl_cb!(pub(super) fn cb_iframe_win_event_set(scope, args) {
    let this = args.this();
    let k: Local<v8::Name> = crate::webidl::core::v8_util::istr(scope, b"event").into();
    let _ = this.define_own_property(scope, k, args.get(0), PropertyAttribute::NONE);
});

/// Install `[Replaceable]` `window.event` getter/setter backed by
/// `diting#current-event` on `_IframeWindow.prototype` (same-origin) or
/// `child_proto` (cross-origin/sandboxed).
pub(super) fn install_iframe_win_event_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    dst: Local<'_, v8::Object>,
) {
    if let (Some(gf), Some(sf)) = (
        crate::webidl::finalize::finalize_window::make_native_fn(
            scope,
            cb_iframe_win_event_get,
            "get event",
            0,
            None,
        ),
        crate::webidl::finalize::finalize_window::make_native_fn(
            scope,
            cb_iframe_win_event_set,
            "set event",
            1,
            None,
        ),
    ) {
        crate::webidl::core::bootstrap::mark_native_direct(scope, gf.into(), None);
        crate::webidl::core::bootstrap::mark_native_direct(scope, sf.into(), None);
        let mut pd = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        pd.set_enumerable(true);
        pd.set_configurable(true);
        let k = crate::webidl::core::v8_util::istr(scope, b"event");
        let _ = dst.define_property(scope, k.into(), &pd);
    }
}

const OP_SET_TIMEOUT: i32 = 0;
const OP_CLEAR_TIMEOUT: i32 = 1;
const OP_SET_INTERVAL: i32 = 2;
const OP_CLEAR_INTERVAL: i32 = 3;
const OP_RAF: i32 = 4;
const OP_CAF: i32 = 5;
const OP_GET_COMPUTED_STYLE: i32 = 6;
const OP_ADD_EVENT_LISTENER: i32 = 7;
const OP_REMOVE_EVENT_LISTENER: i32 = 8;
const OP_DISPATCH_EVENT: i32 = 9;
const OP_POST_MESSAGE: i32 = 10;

/// Resolve the target `_IframeWindow` for a direct same-origin method call.
/// Returns `Some(target_win)` when targeting an iframe window, or `None` when
/// `.call(topWindow, ...)` targets the main window or a non-iframe receiver.
#[inline]
fn resolve_direct_target_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cur_global: Local<'_, v8::Object>,
    top_global: Local<'_, v8::Object>,
    bound_win: Local<'s, v8::Object>,
    raw_this: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if raw_this.strict_equals(cur_global.into()) || raw_this.strict_equals(bound_win.into()) {
        return Some(bound_win);
    }
    let uw = unwrap_iframe_win(scope, raw_this);
    if uw.strict_equals(top_global.into()) || frame_el_of_win(scope, uw).is_none() {
        None
    } else {
        Some(uw)
    }
}

#[inline]
fn with_top_ctx<R>(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R,
) -> R {
    if let Some(top_ctx) = top_global.get_creation_context(scope)
        && top_ctx != scope.get_current_context()
    {
        let cscope = &mut v8::ContextScope::new(scope, top_ctx);
        return f(cscope);
    }
    f(scope)
}

// Incumbent-preserving indirect `eval` wrapper for cross-realm
// `iframe.contentWindow.eval(...)` calls.
webidl_cb!(pub(super) fn cb_child_incumbent_eval(scope, args, mut rv) -> Option<()> {
    let d = as_arr(args.data())?;
    let orig_eval = idx_fn(scope, d, 0)?;
    let top_g = idx_obj(scope, d, 1)?;
    let win = idx_obj(scope, d, 2)?;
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

// `args.data()` = `[top_global, bound_win, op_smi, (opt) cached_fn]`
webidl_cb!(fn cb_so_iframe_win_direct(scope, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let top_global = idx_obj(scope, pack, 0)?;
    let bound_win = idx_obj(scope, pack, 1)?;
    let op = idx_i32(scope, pack, 2).unwrap_or(-1);
    let raw_this = args.this();

    // Defensive XO guard: if a cross-origin caller ever invoked a same-origin
    // method via tear-off, fall back to `cb_child_method_forward`-equivalent.
    let cur_global = scope.get_current_context().global(scope);
    if is_global_xo_or_sb(scope, cur_global)
        || (!raw_this.strict_equals(cur_global.into()) && is_global_xo_or_sb(scope, raw_this))
    {
        if let Some(orig_fn) = idx_fn(scope, pack, 3) {
            let argc = args.length().max(0) as usize;
            let mut fwd = Vec::with_capacity(argc);
            for i in 0..argc {
                let a = args.get(i as i32);
                if let Some(f) = as_fn(a) {
                    crate::realm_state::record_xo_child_script_id(scope, f.script_id());
                }
                fwd.push(a);
            }
            rv_opt(
                &mut rv,
                super::iframe_xo_wrap::call_xo_forwarded(scope, orig_fn, raw_this.into(), &fwd, false),
            );
        }
        return None;
    }

    match op {
        OP_SET_TIMEOUT | OP_SET_INTERVAL => {
            let is_iv = op == OP_SET_INTERVAL;
            let fn_name = if is_iv { "setInterval" } else { "setTimeout" };
            if !crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "Window",
                fn_name,
            ) {
                return None;
            }
            let target_win_opt =
                resolve_direct_target_win(scope, cur_global, top_global, bound_win, raw_this);
            let raw_cb = args.get(0);
            if let Some(cb_fn) = as_fn(raw_cb) {
                let delay = if args.get(1).is_undefined() {
                    0.0
                } else {
                    let d = args.get(1).int32_value(scope)?;
                    if d > 0 { f64::from(d) } else { 0.0 }
                };
                let init_url_v: Local<v8::Value> =
                    crate::webidl::perf::initiator_url::capture_task_schedule_initiator_url_v8(
                        scope, top_global,
                    )
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let extra_cnt = (args.length() - 2).max(0) as usize;
                if extra_cnt <= 8 {
                    let undef: Local<v8::Value> = v8::undefined(scope).into();
                    let mut stack = [undef; 8];
                    for (i, slot) in stack.iter_mut().take(extra_cnt).enumerate() {
                        *slot = args.get((i + 2) as i32);
                    }
                    with_top_ctx(scope, top_global, |cscope| {
                        if let Some(id_v) =
                            crate::webidl::perf::timer_belt::schedule_iframe_fn_timer_direct(
                                cscope,
                                top_global,
                                cb_fn,
                                delay,
                                is_iv,
                                &stack[..extra_cnt],
                                init_url_v,
                                target_win_opt,
                            )
                        {
                            rv.set(id_v.into());
                        }
                    });
                } else {
                    let mut extras = Vec::with_capacity(extra_cnt);
                    for i in 0..extra_cnt {
                        extras.push(args.get((i + 2) as i32));
                    }
                    with_top_ctx(scope, top_global, |cscope| {
                        if let Some(id_v) =
                            crate::webidl::perf::timer_belt::schedule_iframe_fn_timer_direct(
                                cscope,
                                top_global,
                                cb_fn,
                                delay,
                                is_iv,
                                &extras,
                                init_url_v,
                                target_win_opt,
                            )
                        {
                            rv.set(id_v.into());
                        }
                    });
                }
                return None;
            }
            // Non-function callback (string code eval / TrustedScript / coerced object)
            with_top_ctx(scope, top_global, |cscope| {
                let res = (|| -> Option<Local<'_, v8::Value>> {
                    let Some(tw) = target_win_opt else {
                        let argc = args.length().max(0) as usize;
                        let mut fargs = Vec::with_capacity(argc);
                        for i in 0..argc {
                            fargs.push(args.get(i as i32));
                        }
                        return call_global(cscope, top_global, fn_name, &fargs);
                    };
                    let sink_name = if is_iv {
                        "Window setInterval"
                    } else {
                        "Window setTimeout"
                    };
                    let Some(checked_cb) =
                        crate::webidl::security::csp_report::check_iframe_timer_csp(
                            cscope, top_global, tw, raw_cb, sink_name,
                        )
                    else {
                        return Some(v8::Integer::new(cscope, 0).into());
                    };
                    let wrapped = wrap_iframe_timer_cb(cscope, tw, checked_cb, true)?;
                    let argc = args.length().max(1) as usize;
                    let mut fargs = Vec::with_capacity(argc.max(2));
                    fargs.push(wrapped);
                    if argc >= 2 {
                        for i in 1..argc {
                            fargs.push(args.get(i as i32));
                        }
                    } else {
                        fargs.push(args.get(1));
                    }
                    call_global(cscope, top_global, fn_name, &fargs)
                })();
                rv_opt(&mut rv, res);
            });
        }
        OP_CLEAR_TIMEOUT | OP_CLEAR_INTERVAL => {
            if args.get(0).is_undefined() {
                return None;
            }
            let id_i32 = args.get(0).int32_value(scope)?;
            if id_i32 <= 0 {
                return None;
            }
            with_top_ctx(scope, top_global, |cscope| {
                crate::webidl::perf::timer_belt::clear_timer_by_id(cscope, top_global, id_i32);
            });
        }
        OP_RAF => {
            if !crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "Window",
                "requestAnimationFrame",
            ) {
                return None;
            }
            let target_win = resolve_direct_target_win(
                scope, cur_global, top_global, bound_win, raw_this,
            );
            let cb_arg = args.get(0);
            with_top_ctx(scope, top_global, |cscope| {
                let eff_cb = match target_win {
                    Some(tw) => match wrap_iframe_timer_cb(cscope, tw, cb_arg, false) {
                        Some(w) => w,
                        None => return,
                    },
                    None => cb_arg,
                };
                let res = priv_call(cscope, top_global, b"diting#g:raf", &[eff_cb]);
                rv_opt(&mut rv, res);
            });
        }
        OP_CAF => {
            if !crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "Window",
                "cancelAnimationFrame",
            ) {
                return None;
            }
            let a0 = args.get(0);
            with_top_ctx(scope, top_global, |cscope| {
                let res = priv_call(cscope, top_global, b"diting#g:caf", &[a0]);
                rv_opt(&mut rv, res);
            });
        }
        OP_GET_COMPUTED_STYLE => {
            let gcs = idx_fn(scope, pack, 3)
                .or_else(|| prop_fn(scope, top_global, "getComputedStyle"))?;
            let res = if args.length() >= 2 {
                gcs.call(scope, raw_this.into(), &[args.get(0), args.get(1)])
            } else if args.length() == 1 {
                gcs.call(scope, raw_this.into(), &[args.get(0)])
            } else {
                gcs.call(scope, raw_this.into(), &[])
            };
            rv_opt(&mut rv, res);
        }
        OP_ADD_EVENT_LISTENER | OP_REMOVE_EVENT_LISTENER => {
            let is_add = op == OP_ADD_EVENT_LISTENER;
            with_top_ctx(scope, top_global, |cscope| {
                crate::native::event_target::exec_slow_add_or_remove(cscope, &args, is_add);
            });
        }
        OP_DISPATCH_EVENT => {
            with_top_ctx(scope, top_global, |cscope| {
                crate::native::event_target::dispatch_from_args(cscope, &args, &mut rv);
            });
        }
        OP_POST_MESSAGE => {
            let orig_fn = idx_fn(scope, pack, 3)?;
            let argc = args.length().max(0) as usize;
            let res = if argc <= 4 {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let mut stack = [undef; 4];
                for (i, slot) in stack.iter_mut().take(argc).enumerate() {
                    *slot = args.get(i as i32);
                }
                orig_fn.call(scope, raw_this.into(), &stack[..argc])
            } else {
                let mut fwd = Vec::with_capacity(argc);
                for i in 0..argc {
                    fwd.push(args.get(i as i32));
                }
                orig_fn.call(scope, raw_this.into(), &fwd)
            };
            rv_opt(&mut rv, res);
        }
        _ => {}
    }
});

// Zero-`CallbackScope`, zero-TLS fast path for same-origin iframe
// `clearTimeout` / `clearInterval` when invoked with no argument, `undefined`,
// `null`, or a non-positive 32-bit integer (spec no-op; objects fall through to
// slow path for full XO check and `ToInt32` coercion).
crate::webidl::core::v8_util::webidl_fast_cb!(fn cb_so_iframe_win_clear_timer(
    fast(_iso, args) {
        if args.length() < 1 {
            return true;
        }
        let a0 = args.get(0);
        if a0.is_undefined() || a0.is_null() {
            return true;
        }
        if a0.is_int32() {
            // SAFETY: `a0.is_int32()` verified directly above.
            return unsafe { Local::<v8::Int32>::cast_unchecked(a0) }.value() <= 0;
        }
        false
    }
    slow(scope, args) {
        let Some(pack) = as_arr(args.data()) else {
            return;
        };
        let Some(top_global) = idx_obj(scope, pack, 0) else {
            return;
        };
        let raw_this = args.this();
        let cur_global = scope.get_current_context().global(scope);
        if is_global_xo_or_sb(scope, cur_global)
            || (!raw_this.strict_equals(cur_global.into()) && is_global_xo_or_sb(scope, raw_this))
        {
            if let Some(orig_fn) = idx_fn(scope, pack, 3) {
                let argc = args.length().max(0) as usize;
                let mut fwd = Vec::with_capacity(argc);
                for i in 0..argc {
                    let a = args.get(i as i32);
                    if let Some(f) = as_fn(a) {
                        crate::realm_state::record_xo_child_script_id(scope, f.script_id());
                    }
                    fwd.push(a);
                }
                let _ = super::iframe_xo_wrap::call_xo_forwarded(
                    scope,
                    orig_fn,
                    raw_this.into(),
                    &fwd,
                    false,
                );
            }
            return;
        }
        if args.get(0).is_undefined() {
            return;
        }
        let Some(id_i32) = args.get(0).int32_value(scope) else {
            return;
        };
        if id_i32 <= 0 {
            return;
        }
        with_top_ctx(scope, top_global, |cscope| {
            crate::webidl::perf::timer_belt::clear_timer_by_id(cscope, top_global, id_i32);
        });
    }
));

/// Install 1-hop direct same-origin `CHILD_BOUND_HOT` bindings on `child_proto`
/// inside `cscope` (`child_ctx`). ONLY called when `!is_xo_or_sb`.
pub(super) fn install_so_child_bound_hot(
    cscope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    child_proto: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    let gcs_fn = prop_fn(cscope, top_global, "getComputedStyle");
    let specs: [(&str, i32); 11] = [
        ("addEventListener", OP_ADD_EVENT_LISTENER),
        ("removeEventListener", OP_REMOVE_EVENT_LISTENER),
        ("dispatchEvent", OP_DISPATCH_EVENT),
        ("postMessage", OP_POST_MESSAGE),
        ("setTimeout", OP_SET_TIMEOUT),
        ("clearTimeout", OP_CLEAR_TIMEOUT),
        ("setInterval", OP_SET_INTERVAL),
        ("clearInterval", OP_CLEAR_INTERVAL),
        ("requestAnimationFrame", OP_RAF),
        ("cancelAnimationFrame", OP_CAF),
        ("getComputedStyle", OP_GET_COMPUTED_STYLE),
    ];
    for (mname, op) in specs {
        let Some(orig_fn) = prop_fn(cscope, win, mname) else {
            continue;
        };
        let len = prop_i32(cscope, orig_fn.into(), "length").unwrap_or(0);
        let name_v = v8_str(cscope, mname);
        let pack = v8::Array::new(cscope, 4);
        pack.set_index(cscope, 0, top_global.into());
        pack.set_index(cscope, 1, win.into());
        let op_v = v8::Integer::new(cscope, op);
        pack.set_index(cscope, 2, op_v.into());
        if op == OP_GET_COMPUTED_STYLE {
            if let Some(g) = gcs_fn {
                pack.set_index(cscope, 3, g.into());
            } else {
                pack.set_index(cscope, 3, orig_fn.into());
            }
        } else {
            pack.set_index(cscope, 3, orig_fn.into());
        }
        let cb = if matches!(op, OP_CLEAR_TIMEOUT | OP_CLEAR_INTERVAL) {
            cb_so_iframe_win_clear_timer
        } else {
            cb_so_iframe_win_direct
        };
        let tmpl = v8::FunctionTemplate::builder_raw(cb)
            .data(pack.into())
            .length(len)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(cscope);
        tmpl.remove_prototype();
        if let Some(f) = tmpl.get_function(cscope) {
            f.set_name(name_v);
            crate::webidl::core::bootstrap::mark_native_direct(cscope, f.into(), None);
            let _ = child_proto.define_own_property(
                cscope,
                name_v.into(),
                f.into(),
                PropertyAttribute::NONE,
            );
        }
    }
}

#[cfg(test)]
mod wave25b_tests {
    use std::rc::Rc;

    fn boot_full_dom_vm() -> diting_runtime::Vm {
        crate::init_runtime();
        let mut vm = diting_runtime::Vm::new();
        let dom = diting_dom::DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::native::event::install(scope, g);
            crate::native::event_target::install(scope, g);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        vm
    }

    fn drain_timers(vm: &mut diting_runtime::Vm, steps: usize) {
        let Some(att) = vm.realm_attachment() else {
            return;
        };
        vm.with_scope(|scope| {
            for _ in 0..steps {
                let _ = att.pump_native_turn(scope);
                diting_runtime::vm::perform_current_microtask_checkpoint(scope);
            }
        });
    }

    #[test]
    fn wave25b_so_iframe_1hop_timers_events_gcs_and_xo_isolation() {
        let mut vm = boot_full_dom_vm();
        let setup = vm
            .eval_string(
                r#"
                (() => {
                    const f = document.createElement('iframe');
                    document.body.appendChild(f);
                    const w = f.contentWindow;
                    const log = [];
                    w.__log = log;

                    // 1. Direct 1-hop setTimeout / clearTimeout / extra args (0, 2, 10)
                    const cancelled = w.eval(`
                        const cid = setTimeout(() => { __log.push('BAD_CANCEL'); }, 0);
                        clearTimeout(cid);
                        setTimeout(function() { __log.push('t0:' + (this === window)); }, 0);
                        setTimeout((a, b) => { __log.push('t2:' + a + ',' + b); }, 0, 'x', 42);
                        setTimeout((...xs) => { __log.push('t10:' + xs.length + ':' + xs[9]); }, 0, 1,2,3,4,5,6,7,8,9,10);
                        setTimeout('__log.push("str_eval")', 0);
                        let ivCount = 0;
                        const iv = setInterval((tag) => {
                            ivCount++;
                            __log.push('iv:' + tag + ':' + ivCount);
                            if (ivCount >= 2) clearInterval(iv);
                        }, 0, 'ok');
                        cid > 0 && iv > 0;
                    `);
                    if (!cancelled) throw new Error('timer ids not positive');

                    // 2. Thrown error inside 1-hop iframe timer routes to iframe window.onerror
                    w.eval(`
                        window.__errMsg = '';
                        window.onerror = (msg) => { window.__errMsg = String(msg); return true; };
                        setTimeout(() => { throw new Error('boom-25b'); }, 0);
                    `);

                    // 3. Detached iframe cancels pending 1-hop timer before fire
                    const fDet = document.createElement('iframe');
                    document.body.appendChild(fDet);
                    window.__detRan = false;
                    fDet.contentWindow.eval(`
                        setTimeout(() => { parent.__detRan = true; }, 0);
                    `);
                    fDet.remove();

                    // 4. 1-hop addEventListener / removeEventListener / dispatchEvent + getComputedStyle
                    const evOk = w.eval(`
                        let hits = 0;
                        const fn1 = (e) => { hits += e.detail; };
                        addEventListener('ping', fn1);
                        dispatchEvent(new CustomEvent('ping', { detail: 7 }));
                        removeEventListener('ping', fn1);
                        dispatchEvent(new CustomEvent('ping', { detail: 100 }));
                        const d = document.createElement('div');
                        d.style.color = 'rgb(1, 2, 3)';
                        document.body.appendChild(d);
                        const cs = getComputedStyle(d);
                        hits === 7 && cs && typeof cs.getPropertyValue === 'function';
                    `);
                    if (!evOk) throw new Error('1-hop events or gcs failed');

                    // 5. Cross-origin / sandboxed iframe keeps strict barrier (parent eval blocked + isolated proto chain)
                    const fSb = document.createElement('iframe');
                    fSb.setAttribute('sandbox', 'allow-scripts');
                    document.body.appendChild(fSb);
                    let xoBlocked = false;
                    try { fSb.contentWindow.eval('1'); } catch (_) { xoBlocked = true; }
                    if (!xoBlocked) throw new Error('sandboxed iframe parent eval was not blocked');
                    window.__fSb = fSb;

                    window.__f = f;
                    return 'SETUP_OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(setup, "SETUP_OK");

        // Verify inside the sandboxed child's own V8 context that prototype chain
        // stays isolated (never reaches parent Function) while setTimeout works.
        let sb_ok = vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let f_sb = crate::webidl::core::v8_util::prop_obj(scope, g, "__fSb").unwrap();
            let nid = crate::dom_wrapper::dom_node_nid(scope, f_sb).unwrap();
            crate::webidl::iframe::iframe_context::with_iframe_child_context(scope, nid, |cscope| {
                let code = v8::String::new(
                    cscope,
                    r#"(() => {
                        const p1 = Object.getPrototypeOf(window);
                        const p2 = Object.getPrototypeOf(p1);
                        const p3 = Object.getPrototypeOf(p2);
                        const tag = Object.prototype.toString.call(p1);
                        return tag === '[object Window]'
                            && typeof setTimeout === 'function'
                            && p3 === EventTarget.prototype
                            && Object.getPrototypeOf(p3) === Object.prototype;
                    })()"#,
                )
                .unwrap();
                let script = v8::Script::compile(cscope, code, None).unwrap();
                script.run(cscope).is_some_and(|v| v.boolean_value(cscope))
            })
            .unwrap_or(false)
        });
        assert!(sb_ok, "sandboxed iframe child context barrier failed");

        drain_timers(&mut vm, 12);

        let verify = vm
            .eval_string(
                r#"
                (() => {
                    const log = window.__f.contentWindow.__log;
                    const errMsg = window.__f.contentWindow.__errMsg;
                    if (log.includes('BAD_CANCEL')) throw new Error('clearTimeout failed');
                    if (!log.includes('t0:true')) throw new Error('t0 missing: ' + JSON.stringify(log));
                    if (!log.includes('t2:x,42')) throw new Error('t2 missing: ' + JSON.stringify(log));
                    if (!log.includes('t10:10:10')) throw new Error('t10 missing: ' + JSON.stringify(log));
                    if (!log.includes('str_eval')) throw new Error('str_eval missing: ' + JSON.stringify(log));
                    if (!log.includes('iv:ok:1') || !log.includes('iv:ok:2') || log.includes('iv:ok:3')) {
                        throw new Error('interval mismatch: ' + JSON.stringify(log));
                    }
                    if (!errMsg.includes('boom-25b')) throw new Error('onerror mismatch: ' + errMsg);
                    if (window.__detRan) throw new Error('detached iframe timer fired!');
                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(verify, "OK");
    }

    #[test]
    fn wave25b_iframe_doc_create_fast_event_ctors_and_window_event() {
        let mut vm = boot_full_dom_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    const f = document.createElement('iframe');
                    document.body.appendChild(f);
                    const w = f.contentWindow;
                    const ok = w.eval(`(() => {
                        // 1. Fast creation: template, form, select, unknown, custom element, createEvent
                        const tpl = document.createElement('template');
                        if (!(tpl instanceof HTMLTemplateElement)) throw new Error('template proto');
                        if (!(tpl.content instanceof DocumentFragment)) throw new Error('template content');
                        if (tpl.content.ownerDocument === document || tpl.content.nodeType !== 11) {
                            throw new Error('template content inert ownerDoc');
                        }

                        const frm = document.createElement('form');
                        if (!(frm instanceof HTMLFormElement)) throw new Error('form proto');
                        const inp = document.createElement('input');
                        inp.name = 'q';
                        frm.appendChild(inp);
                        if (frm.q !== inp) throw new Error('form named proxy');

                        const sel = document.createElement('select');
                        if (Object.getPrototypeOf(sel) !== HTMLSelectElement.prototype
                            || !(sel instanceof HTMLElement)
                            || sel.localName !== 'select') {
                            throw new Error('select proto');
                        }
                        const opt = document.createElement('option');
                        opt.value = 'v1';
                        sel.appendChild(opt);
                        if (sel[0] !== opt) throw new Error('select indexed proxy');

                        const unk = document.createElement('totallyunknown');
                        if (!(unk instanceof HTMLUnknownElement)) throw new Error('unknown proto');

                        const ceUndef = document.createElement('x-not-defined');
                        if (ceUndef instanceof HTMLUnknownElement || !(ceUndef instanceof HTMLElement)) {
                            throw new Error('undefined CE proto');
                        }
                        class MyBadge extends HTMLElement {}
                        customElements.define('x-badge-25b', MyBadge);
                        const ce1 = document.createElement('x-badge-25b');
                        const ce2 = new MyBadge();
                        if (!(ce1 instanceof MyBadge) || !(ce2 instanceof MyBadge)) {
                            throw new Error('defined CE proto');
                        }

                        for (const [arg, Ctor] of [
                            ['Event', Event],
                            ['CustomEvent', CustomEvent],
                            ['UIEvent', UIEvent],
                            ['MouseEvent', MouseEvent],
                            ['KeyboardEvent', KeyboardEvent],
                            ['FocusEvent', FocusEvent],
                        ]) {
                            const ev = document.createEvent(arg);
                            if (!(ev instanceof Ctor)) throw new Error('createEvent proto: ' + arg);
                            let threw = false;
                            try { document.body.dispatchEvent(ev); } catch (e) { threw = e.name === 'InvalidStateError'; }
                            if (!threw) throw new Error('createEvent uninit dispatch: ' + arg);
                            ev.initEvent('t_' + arg, true, true);
                            if (ev.type !== 't_' + arg || !ev.bubbles) throw new Error('initEvent: ' + arg);
                        }

                        // 2. Direct cb_iframe_fn_construct for UIEvent family + JS subclasses
                        const me = new MouseEvent('click', { bubbles: true, cancelable: true, clientX: 11, shiftKey: true });
                        if (!(me instanceof MouseEvent) || !me.bubbles || me.clientX !== 11 || !me.shiftKey) {
                            throw new Error('iframe MouseEvent ctor');
                        }
                        const ke = new KeyboardEvent('keydown', { key: 'Enter', keyCode: 13, ctrlKey: true });
                        if (!(ke instanceof KeyboardEvent) || ke.key !== 'Enter' || ke.keyCode !== 13 || !ke.ctrlKey) {
                            throw new Error('iframe KeyboardEvent ctor');
                        }
                        class SubCE extends CustomEvent {
                            constructor(t, d) { super(t, { detail: d, bubbles: true }); this.extra = 99; }
                        }
                        const sce = new SubCE('sub', 'hi');
                        if (!(sce instanceof SubCE) || !(sce instanceof CustomEvent) || sce.detail !== 'hi' || sce.extra !== 99) {
                            throw new Error('iframe CustomEvent subclass');
                        }
                        class SubMouse extends MouseEvent {
                            constructor(t) { super(t, { bubbles: true, clientY: 22 }); this.tag = 'sm'; }
                        }
                        const sme = new SubMouse('mousemove');
                        if (!(sme instanceof SubMouse) || !(sme instanceof MouseEvent) || sme.clientY !== 22 || sme.tag !== 'sm') {
                            throw new Error('iframe MouseEvent subclass');
                        }

                        // 3. ActiveWinEventGuard + _IframeWindow.prototype.event accessor + Shadow DOM
                        const host = document.createElement('div');
                        const sr = host.attachShadow({ mode: 'open' });
                        const inner = document.createElement('span');
                        sr.appendChild(inner);
                        document.body.appendChild(host);
                        let shadowSeen = 'unset';
                        let hostSeen = 'unset';
                        let nestedInner = 'unset';
                        let nestedAfter = 'unset';
                        inner.addEventListener('ping', () => { shadowSeen = typeof window.event; });
                        host.addEventListener('ping', () => {
                            hostSeen = window.event ? window.event.type : 'none';
                            const outerEv = window.event;
                            const nested = new Event('inner');
                            host.addEventListener('inner', () => {
                                nestedInner = window.event ? window.event.type : 'none';
                            }, { once: true });
                            host.dispatchEvent(nested);
                            nestedAfter = window.event === outerEv ? 'restored' : 'corrupted';
                        });
                        inner.dispatchEvent(new Event('ping', { bubbles: true, composed: true }));
                        if (shadowSeen !== 'undefined') throw new Error('shadow window.event: ' + shadowSeen);
                        if (hostSeen !== 'ping') throw new Error('host window.event: ' + hostSeen);
                        if (nestedInner !== 'inner' || nestedAfter !== 'restored') {
                            throw new Error('nested window.event: ' + nestedInner + '/' + nestedAfter);
                        }
                        if (window.event !== undefined) throw new Error('post-dispatch window.event not cleared');
                        if (Object.prototype.hasOwnProperty.call(window, 'event')) {
                            throw new Error('window.event leaked own property');
                        }
                        // [Replaceable] window.event = 123
                        window.event = 123;
                        if (window.event !== 123) throw new Error('replaceable window.event failed');
                        return 'OK';
                    })()`);
                    return ok;
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
    }
}
