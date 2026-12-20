//! # async_glue — 手写 async op 胶水（我们的 Vm 宿主侧）
//!
//! 真异步 ops（`op_fetch_url`、`op_sleep`、`op_ws_open`、`op_ws_next_message`、
//! `op_sse_open`、`op_sse_next`、`op_subtle_async` 以及 `security_ops::op_csp_fetch_url`）
//! 通过统一的 [`dispatch_async_op`] / [`dispatch_async_op_v8`] 入口解包 V8 回调参数并
//! 经 [`spawn_async_op`] / [`spawn_async_op_v8`] 灌进 `OpDriver`，避免在每个 op 重复
//! 编写裸 `FunctionCallbackInfo` / `CallbackScope` / `OpCtx` `unsafe` 胶水。

use std::future::Future;

use diting_runtime::op_glue::{
    throw_error_one_byte_info, to_f64_option, to_i32_option, to_string, to_v8_slice, FromV8Arg,
};
use diting_runtime::op_reg::{OpCtx, OpDecl, SlowFn, SlowFnImpl};
use diting_runtime::{spawn_async_op, spawn_async_op_v8, AsyncV8Value};

use super::ops::SharedState;

pub(crate) fn async_decl(
    name: &'static str,
    arg_count: u8,
    slow_fn: SlowFn,
    slow_function_impl: SlowFnImpl,
) -> OpDecl {
    let mut decl = OpDecl::new(name, arg_count, slow_fn, slow_function_impl);
    // install_onto wraps is_async decls in the JS stub — the JS caller sees
    // the stub (promise out), the raw wrapper here sees (promise_id, args...).
    decl.is_async = true;
    decl
}

/// Core V8 async-op trampoline: decodes `(isolate, promise_id, scope, args, opctx)`
/// in one audited place and invokes `spawn` on the built future.
fn dispatch_async_op_core<T, F, S>(
    info: *const v8::FunctionCallbackInfo,
    build: F,
    spawn: S,
) -> usize
where
    F: FnOnce(
        &mut v8::PinScope<'_, '_>,
        &v8::FunctionCallbackArguments<'_>,
        &OpCtx,
    ) -> Result<T, &'static str>,
    S: FnOnce(&v8::Isolate, i32, T) -> bool,
{
    // SAFETY: V8 invokes `SlowFn` with a valid, non-null `FunctionCallbackInfo`
    // for the duration of this synchronous callback.
    let info = unsafe { &*info };
    let parts: v8::FunctionCallbackInfoParts<'_> = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    // SAFETY: `parts.isolate` is the active isolate running this callback and
    // does not outlive the call.
    let isolate = unsafe { v8::Isolate::ref_from_raw_isolate_ptr(&parts.isolate) };
    let promise_id = to_i32_option(&args.get(0)).unwrap_or_default();
    // SAFETY: `args.data()` is the `v8::External` pointing to this op's boxed
    // `OpCtx` pinned in `OpSet` for the full lifetime of the isolate.
    let opctx = unsafe {
        &*(v8::Local::<v8::External>::cast_unchecked(args.data()).value() as *const OpCtx)
    };
    let built = {
        // SAFETY: `info` is the active V8 `FunctionCallbackInfo` on this isolate thread.
        v8::callback_scope!(unsafe scope, info);
        build(scope, &args, opctx)
    };
    match built {
        Ok(fut) => {
            let _ = spawn(isolate, promise_id, fut);
            0
        }
        Err(msg) => {
            throw_error_one_byte_info(info, msg);
            1
        }
    }
}

fn dispatch_async_op_string<Fut, F>(info: *const v8::FunctionCallbackInfo, build: F) -> usize
where
    Fut: Future<Output = Result<String, String>> + 'static,
    F: FnOnce(
        &mut v8::PinScope<'_, '_>,
        &v8::FunctionCallbackArguments<'_>,
        &OpCtx,
    ) -> Result<Fut, &'static str>,
{
    dispatch_async_op_core(info, build, spawn_async_op)
}

/// Shared V8 async-op trampoline for zero-JSON ops resolving an [`AsyncV8Value`].
pub(crate) fn dispatch_async_op_v8<V, Fut, F>(
    info: *const v8::FunctionCallbackInfo,
    build: F,
) -> usize
where
    V: AsyncV8Value + 'static,
    Fut: Future<Output = Result<V, String>> + 'static,
    F: FnOnce(
        &mut v8::PinScope<'_, '_>,
        &v8::FunctionCallbackArguments<'_>,
        &OpCtx,
    ) -> Result<Fut, &'static str>,
{
    dispatch_async_op_core(info, build, spawn_async_op_v8)
}

/// Declare the `extern "C"` entry point and [`OpDecl`] builder for an async op.
macro_rules! define_async_op {
    ($vis:vis $decl_fn:ident, $entry_fn:ident, $impl_fn:ident, $name:literal, $arity:literal) => {
        // SAFETY: `extern "C"` ABI required by V8 `FunctionCallback`; delegates
        // immediately through `guard_op_ffi` so Rust panics never unwind across FFI.
        unsafe extern "C" fn $entry_fn(info: *const v8::FunctionCallbackInfo) {
            diting_runtime::op_reg::guard_op_ffi(info, $name, $impl_fn);
        }

        $vis fn $decl_fn() -> OpDecl {
            crate::async_glue::async_decl($name, $arity, $entry_fn as _, $impl_fn)
        }
    };
}
pub(crate) use define_async_op;

// ── op_sleep ──────────────────────────────────────────────────────────

fn op_sleep_impl(info: *const v8::FunctionCallbackInfo) -> usize {
    dispatch_async_op_string(info, |_scope, args, _opctx| {
        let millis = match to_f64_option(&args.get(1)) {
            Some(v) if v.is_finite() && v > 0.0 => (v as u64).min(super::ops::MAX_SLEEP_MS),
            Some(_) => 0,
            None => return Err("expected f64"),
        };
        Ok(async move {
            super::ops::op_sleep_body(millis).await;
            Ok(String::new())
        })
    })
}
define_async_op!(pub op_sleep_decl, op_sleep_entry, op_sleep_impl, "op_sleep", 1);

// ── op_ws_open ────────────────────────────────────────────────────────

fn op_ws_open_impl(info: *const v8::FunctionCallbackInfo) -> usize {
    dispatch_async_op_string(info, |scope, args, opctx| {
        let url = to_string(scope, &args.get(1));
        let protocols_json = to_string(scope, &args.get(2));
        let skip_doc_csp = diting_runtime::vm::is_ws_iframe_csp_verified(scope);
        let gs_cell = opctx.state.borrow().borrow::<SharedState>().clone();
        Ok(async move {
            Ok(super::ws::op_ws_open_body(gs_cell, url, protocols_json, skip_doc_csp).await)
        })
    })
}
define_async_op!(pub op_ws_open_decl, op_ws_open_entry, op_ws_open_impl, "op_ws_open", 2);

// ── op_ws_next_message ────────────────────────────────────────────────

fn op_ws_next_message_impl(info: *const v8::FunctionCallbackInfo) -> usize {
    dispatch_async_op_string(info, |_scope, args, opctx| {
        let id = to_f64_option(&args.get(1)).ok_or("expected f64")? as u64;
        let gs_cell = opctx.state.borrow().borrow::<SharedState>().clone();
        Ok(async move { Ok(super::ws::op_ws_next_message_body(gs_cell, id).await) })
    })
}
define_async_op!(pub op_ws_next_message_decl, op_ws_next_message_entry, op_ws_next_message_impl, "op_ws_next_message", 1);

// ── op_sse_open ───────────────────────────────────────────────────────

fn op_sse_open_impl(info: *const v8::FunctionCallbackInfo) -> usize {
    dispatch_async_op_string(info, |scope, args, opctx| {
        let url = to_string(scope, &args.get(1));
        let last_event_id = to_string(scope, &args.get(2));
        let with_creds = args.get(3).boolean_value(scope);
        let gs_cell = opctx.state.borrow().borrow::<SharedState>().clone();
        Ok(async move {
            Ok(super::sse::op_sse_open_body(gs_cell, url, last_event_id, with_creds).await)
        })
    })
}
define_async_op!(pub op_sse_open_decl, op_sse_open_entry, op_sse_open_impl, "op_sse_open", 3);

// ── op_sse_next ───────────────────────────────────────────────────────

fn op_sse_next_impl(info: *const v8::FunctionCallbackInfo) -> usize {
    dispatch_async_op_string(info, |_scope, args, opctx| {
        let id = to_f64_option(&args.get(1)).ok_or("expected f64")? as u64;
        let gs_cell = opctx.state.borrow().borrow::<SharedState>().clone();
        Ok(async move { Ok(super::sse::op_sse_next_body(gs_cell, id).await) })
    })
}
define_async_op!(pub op_sse_next_decl, op_sse_next_entry, op_sse_next_impl, "op_sse_next", 1);

// ── op_fetch_url ──────────────────────────────────────────────────────

fn op_fetch_url_impl(info: *const v8::FunctionCallbackInfo) -> usize {
    dispatch_async_op_v8(info, |scope, args, opctx| {
        let url = to_string(scope, &args.get(1));
        let method = to_string(scope, &args.get(2));
        let headers = crate::ops::fetch_types::FetchHeadersArg::from_v8_arg(scope, args.get(3));
        let body = to_string(scope, &args.get(4));
        let origin = to_string(scope, &args.get(5));
        let mode = to_string(scope, &args.get(6));
        let credentials = to_string(scope, &args.get(7));
        let referrer = to_string(scope, &args.get(8));
        let state = opctx.state.clone();
        Ok(async move {
            super::ops::op_fetch_url_body(
                state,
                url,
                method,
                headers,
                body,
                origin,
                mode,
                credentials,
                referrer,
            )
            .await
            .map_err(|e| e.to_string())
        })
    })
}
define_async_op!(pub op_fetch_url_decl, op_fetch_url_entry, op_fetch_url_impl, "op_fetch_url", 8);

// ── op_subtle_async ───────────────────────────────────────────────────

fn subtle_async_run(
    kind: &str,
    hash: &str,
    a: u32,
    b: u32,
    bufs: &[Vec<u8>; 7],
) -> Result<Vec<u8>, String> {
    use super::ops::{pbkdf2_derive, rsa_generate_flat, rsa_oaep, rsa_pkcs1v15_sign, rsa_pss_sign};
    match kind {
        "rsa_generate" => rsa_generate_flat(a, b),
        "rsa_sign" => {
            let [n, e, d, p, q, data, _] = bufs;
            rsa_pkcs1v15_sign(hash, n, e, d, p, q, data).map_err(|e| e.to_string())
        }
        "rsa_pss_sign" => {
            let [n, e, d, p, q, data, _] = bufs;
            rsa_pss_sign(hash, n, e, d, p, q, data, a).map_err(|e| e.to_string())
        }
        "rsa_oaep" => {
            let [label, n, e, d, p, q, data] = bufs;
            rsa_oaep(a != 0, hash, label, n, e, d, p, q, data).map_err(|e| e.to_string())
        }
        "pbkdf2" => pbkdf2_derive(hash, &bufs[0], &bufs[1], a, b).map_err(|e| e.to_string()),
        _ => Err(format!("unknown subtle op {kind}")),
    }
}

fn op_subtle_async_impl(info: *const v8::FunctionCallbackInfo) -> usize {
    dispatch_async_op_string(info, |scope, args, _opctx| {
        let kind = to_string(scope, &args.get(1));
        let hash = to_string(scope, &args.get(2));
        let (Some(a), Some(b)) = (to_f64_option(&args.get(3)), to_f64_option(&args.get(4))) else {
            return Err("expected f64");
        };
        let (a, b) = (a as u32, b as u32);
        let bufs: [Vec<u8>; 7] = std::array::from_fn(|i| {
            to_v8_slice(args.get(5 + i as i32))
                .map(|s| s.as_ref().to_vec())
                .unwrap_or_default()
        });
        Ok(async move {
            use base64::Engine as _;
            use std::sync::atomic::{AtomicUsize, Ordering};
            use std::sync::{Arc, OnceLock};
            use tokio::sync::Semaphore;

            const MAX_SUBTLE_PENDING: usize = 64;
            static SUBTLE_SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
            static SUBTLE_PENDING: AtomicUsize = AtomicUsize::new(0);
            struct PendingGuard;
            impl Drop for PendingGuard {
                fn drop(&mut self) {
                    SUBTLE_PENDING.fetch_sub(1, Ordering::Release);
                }
            }
            let prev = SUBTLE_PENDING.fetch_add(1, Ordering::AcqRel);
            let _pending = PendingGuard;
            if prev >= MAX_SUBTLE_PENDING {
                return Err("too many concurrent WebCrypto operations".to_string());
            }
            let sem = Arc::clone(SUBTLE_SEM.get_or_init(|| {
                let cap = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(8)
                    .clamp(4, 16);
                Arc::new(Semaphore::new(cap))
            }));
            let _permit = sem
                .acquire_owned()
                .await
                .map_err(|_| "WebCrypto semaphore closed".to_string())?;
            let run = move || subtle_async_run(&kind, &hash, a, b, &bufs);
            let out = match tokio::runtime::Handle::try_current() {
                Ok(h) => h.spawn_blocking(run).await.map_err(|e| e.to_string())?,
                Err(_) => run(),
            }?;
            Ok(base64::engine::general_purpose::STANDARD.encode(out))
        })
    })
}
define_async_op!(pub op_subtle_async_decl, op_subtle_async_entry, op_subtle_async_impl, "op_subtle_async", 11);

pub fn all_decls() -> Vec<OpDecl> {
    vec![
        op_fetch_url_decl(),
        op_sleep_decl(),
        op_ws_open_decl(),
        op_ws_next_message_decl(),
        op_sse_open_decl(),
        op_sse_next_decl(),
        op_subtle_async_decl(),
    ]
}
