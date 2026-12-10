//! Streaming `ReadableStream` body adapter for abortable live `fetch()` responses.

use super::blob_form_d1e::{call_method, get_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use v8::Local;

pub(super) fn verify_fetch_sri(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    payload: Local<'_, v8::Value>,
    is_b64: bool,
    integrity: &str,
) -> bool {
    if integrity.trim().is_empty() {
        return true;
    }
    get_prop(scope, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ops| {
            let bv = v8::Boolean::new(scope, is_b64);
            let iv = v8_str(scope, integrity);
            call_method(
                scope,
                ops,
                "op_sri_verify",
                &[payload, bv.into(), iv.into()],
            )
        })
        .is_none_or(|v| v.boolean_value(scope))
}

pub(super) fn make_streaming_fetch_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ops_arg: Option<Local<'_, v8::Value>>,
    stream_id: Local<'_, v8::Value>,
    signal: Option<Local<'_, v8::Value>>,
) -> Local<'s, v8::Value> {
    let factory = match get_prop(scope, global, "__diting_mkFetchStreamBody")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        Some(f) => f,
        None => {
            let Some(fc) = get_prop(scope, global, "Function")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return v8::null(scope).into();
            };
            let src = r#"
                const ops = opsArg || globalThis._OPS || (globalThis.Deno && globalThis.Deno.core && globalThis.Deno.core.ops);
                const sid = String(streamId);
                let ended = false;
                let ctrlRef = null;
                const abortReason = () => {
                    if (signal && signal.reason !== undefined) return signal.reason;
                    return new DOMException('The operation was aborted.', 'AbortError');
                };
                const fireAbortOp = () => {
                    if (ended) return;
                    ended = true;
                    if (ops && typeof ops.op_fetch_url === 'function') {
                        try {
                            const p = ops.op_fetch_url(sid, '__DITING_STREAM_ABORT', '{}', '', '', '', '', '');
                            if (p && typeof p.catch === 'function') p.catch(() => {});
                        } catch (_) {}
                    }
                };
                const onAbort = () => {
                    const err = abortReason();
                    fireAbortOp();
                    if (ctrlRef) {
                        try { ctrlRef.error(err); } catch (_) {}
                    }
                };
                return new ReadableStream({
                    start(ctrl) {
                        ctrlRef = ctrl;
                        if (signal && signal.aborted) {
                            onAbort();
                            return;
                        }
                        if (signal && typeof signal.addEventListener === 'function') {
                            signal.addEventListener('abort', onAbort, { once: true });
                        }
                    },
                    pull(ctrl) {
                        if (ended) return;
                        if (signal && signal.aborted) {
                            onAbort();
                            return;
                        }
                        if (!ops || typeof ops.op_fetch_url !== 'function') {
                            ended = true;
                            ctrl.close();
                            return;
                        }
                        return ops.op_fetch_url(sid, '__DITING_STREAM_READ', '{}', '', '', '', '', '').then((raw) => {
                            if (ended) return;
                            const msg = JSON.parse(raw);
                            if (msg.aborted) {
                                onAbort();
                                return;
                            }
                            if (msg.error) {
                                ended = true;
                                if (signal && typeof signal.removeEventListener === 'function') {
                                    signal.removeEventListener('abort', onAbort);
                                }
                                ctrl.error(new TypeError(msg.error));
                                return;
                            }
                            if (msg.done) {
                                ended = true;
                                if (signal && typeof signal.removeEventListener === 'function') {
                                    signal.removeEventListener('abort', onAbort);
                                }
                                ctrl.close();
                                return;
                            }
                            const chunk = msg.bodyBase64
                                ? globalThis._base64ToUint8Array(msg.bodyBase64)
                                : new Uint8Array(0);
                            ctrl.enqueue(chunk);
                        }, (e) => {
                            if (ended) return;
                            ended = true;
                            if (signal && typeof signal.removeEventListener === 'function') {
                                signal.removeEventListener('abort', onAbort);
                            }
                            ctrl.error(e);
                        });
                    },
                    cancel() {
                        if (signal && typeof signal.removeEventListener === 'function') {
                            signal.removeEventListener('abort', onAbort);
                        }
                        fireAbortOp();
                    },
                }, { highWaterMark: 0 });
            "#;
            let params: [Local<v8::Value>; 4] = [
                v8_str(scope, "opsArg").into(),
                v8_str(scope, "streamId").into(),
                v8_str(scope, "signal").into(),
                v8_str(scope, src).into(),
            ];
            let Some(f) = fc
                .new_instance(scope, &params)
                .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
            else {
                return v8::null(scope).into();
            };
            install_hidden_val(scope, global, "__diting_mkFetchStreamBody", f.into());
            f
        }
    };
    let ops_v = ops_arg.unwrap_or_else(|| v8::undefined(scope).into());
    let sig_v = signal.unwrap_or_else(|| v8::undefined(scope).into());
    factory
        .call(scope, global.into(), &[ops_v, stream_id, sig_v])
        .unwrap_or_else(|| v8::null(scope).into())
}
