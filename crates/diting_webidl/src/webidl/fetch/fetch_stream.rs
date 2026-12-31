//! Streaming `ReadableStream` body adapter for abortable live `fetch()` responses.

use super::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_bool, idx_fn, idx_obj, prop_bool, prop_fn, prop_obj, prop_str,
    set_prop_bool, set_prop_i32, webidl_cb,
};
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use base64::Engine as _;
use v8::Local;

pub(crate) fn verify_fetch_sri(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    payload: Local<'_, v8::Value>,
    is_b64: bool,
    integrity: &str,
) -> bool {
    if integrity.trim().is_empty() {
        return true;
    }
    prop_obj(scope, global, "_OPS")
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

// Per-stream state array slots (passed directly as callback data; GC'd with the stream):
// [0] ops, [1] sid (String), [2] signal, [3] rtMeta, [4] ended (bool),
// [5] rtRecorded (bool), [6] totalBytes (f64), [7] ctrlRef, [8] onAbort (Function).
const FS_OPS: u32 = 0;
const FS_SID: u32 = 1;
const FS_SIGNAL: u32 = 2;
const FS_RT_META: u32 = 3;
const FS_ENDED: u32 = 4;
const FS_RT_RECORDED: u32 = 5;
const FS_TOTAL_BYTES: u32 = 6;
const FS_CTRL: u32 = 7;
const FS_ON_ABORT: u32 = 8;

fn fs_record_rt_once(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) {
    if idx_bool(scope, st, FS_RT_RECORDED) {
        return;
    }
    let Some(rt_meta) = idx_obj(scope, st, FS_RT_META) else {
        return;
    };
    let tr = v8::Boolean::new(scope, true);
    let _ = st.set_index(scope, FS_RT_RECORDED, tr.into());
    v8::tc_scope!(let tc, scope);
    let total = st
        .get_index(tc, FS_TOTAL_BYTES)
        .and_then(|v| v.number_value(tc))
        .unwrap_or(0.0);
    let p_val = get_prop(tc, rt_meta, "parsed").unwrap_or_else(|| v8::undefined(tc).into());
    if let Some(p_obj) = as_obj(p_val) {
        let tot_v = v8::Number::new(tc, total);
        set_prop(tc, p_obj, "decodedBodySize", tot_v.into());
        let has_enc = get_prop(tc, p_obj, "encodedBodySize").is_some_and(|v| v.boolean_value(tc));
        if !has_enc {
            set_prop(tc, p_obj, "encodedBodySize", tot_v.into());
        }
    }
    if let Some(rec_fn) = prop_fn(tc, global, "__recordFetchTiming") {
        let undef: Local<v8::Value> = v8::undefined(tc).into();
        let t0 = get_prop(tc, rt_meta, "t0").unwrap_or(undef);
        let url = get_prop(tc, rt_meta, "url").unwrap_or(undef);
        let init = get_prop(tc, rt_meta, "init").unwrap_or(undef);
        if let Some(iw) = prop_obj(tc, rt_meta, "incWin") {
            let opts = v8::Object::new(tc);
            let (tp, po, ph) = crate::webidl::perf::perf_rt::owner_rt_context(tc, global, iw);
            crate::webidl::perf::perf_rt::apply_owner_rt_opts(tc, opts, tp, &po, &ph);
            let _ = rec_fn.call(tc, global.into(), &[t0, url, init, p_val, opts.into()]);
        } else {
            let _ = rec_fn.call(tc, global.into(), &[t0, url, init, p_val]);
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    let nl: Local<v8::Value> = v8::null(tc).into();
    let _ = st.set_index(tc, FS_RT_META, nl);
}

fn fs_clear_ended_retainers(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>) {
    let nl: Local<v8::Value> = v8::null(scope).into();
    for idx in [FS_SIGNAL, FS_RT_META, FS_CTRL, FS_ON_ABORT] {
        let _ = st.set_index(scope, idx, nl);
    }
}

fn fs_abort_reason<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) -> Local<'s, v8::Value> {
    if let Some(sig) = idx_obj(scope, st, FS_SIGNAL)
        && let Some(reason) = get_prop(scope, sig, "reason").filter(|v| !v.is_undefined())
    {
        return reason;
    }
    let msg = v8_str(scope, "The operation was aborted.");
    if let Some(de_ctor) = prop_fn(scope, global, "DOMException") {
        let name = v8_str(scope, "AbortError");
        if let Some(obj) = de_ctor.new_instance(scope, &[msg.into(), name.into()]) {
            return obj.into();
        }
    }
    v8::Exception::error(scope, msg)
}

fn fs_remove_abort_listener(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>) {
    let Some(sig) = idx_obj(scope, st, FS_SIGNAL) else {
        return;
    };
    let Some(on_abort) = idx_fn(scope, st, FS_ON_ABORT) else {
        return;
    };
    if prop_fn(scope, sig, "removeEventListener").is_some() {
        let ev = v8_str(scope, "abort");
        let _ = call_method(
            scope,
            sig,
            "removeEventListener",
            &[ev.into(), on_abort.into()],
        );
    }
}

webidl_cb!(
    fn cb_fs_noop() {}
);

fn fs_fire_abort_op(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) {
    if idx_bool(scope, st, FS_ENDED) {
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    let _ = st.set_index(scope, FS_ENDED, tr.into());
    fs_record_rt_once(scope, global, st);
    let Some(ops) = idx_obj(scope, st, FS_OPS) else {
        fs_clear_ended_retainers(scope, st);
        return;
    };
    let Some(fetch_op) = prop_fn(scope, ops, "op_fetch_url") else {
        fs_clear_ended_retainers(scope, st);
        return;
    };
    let sid = st
        .get_index(scope, FS_SID)
        .unwrap_or_else(|| v8_str(scope, "").into());
    v8::tc_scope!(let tc, scope);
    let m = v8_str(tc, "__DITING_STREAM_ABORT");
    let h = v8_str(tc, "{}");
    let e = v8_str(tc, "");
    let args: [Local<v8::Value>; 8] = [
        sid,
        m.into(),
        h.into(),
        e.into(),
        e.into(),
        e.into(),
        e.into(),
        e.into(),
    ];
    if let Some(p_obj) = fetch_op.call(tc, ops.into(), &args).and_then(as_obj)
        && prop_fn(tc, p_obj, "catch").is_some()
    {
        let undef: Local<v8::Value> = v8::undefined(tc).into();
        let noop = mk_fn(tc, cb_fs_noop, "", 0, undef);
        let _ = call_method(tc, p_obj, "catch", &[noop.into()]);
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    fs_clear_ended_retainers(tc, st);
}

fn fs_on_abort(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) {
    let err = fs_abort_reason(scope, global, st);
    let ctrl_opt = idx_obj(scope, st, FS_CTRL);
    fs_fire_abort_op(scope, global, st);
    if let Some(ctrl) = ctrl_opt {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, ctrl, "error", &[err]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

webidl_cb!(fn cb_fs_on_abort(scope, global, args) {
    if let Some(st) = as_arr(args.data()) {
        fs_on_abort(scope, global, st);
    }
});

webidl_cb!(fn cb_fs_start(scope, global, args) -> Option<()> {
    let st = as_arr(args.data())?;
    let ctrl = args.get(0);
    let _ = st.set_index(scope, FS_CTRL, ctrl);
    if let Some(sig) = idx_obj(scope, st, FS_SIGNAL) {
        if prop_bool(scope, sig, "aborted") {
            fs_on_abort(scope, global, st);
            return None;
        }
        if prop_fn(scope, sig, "addEventListener").is_some()
            && let Some(on_abort) = idx_fn(scope, st, FS_ON_ABORT) {
                let ev = v8_str(scope, "abort");
                let opts = v8::Object::new(scope);
                set_prop_bool(scope, opts, "once", true);
                let _ = call_method(
                    scope,
                    sig,
                    "addEventListener",
                    &[ev.into(), on_abort.into(), opts.into()],
                );
            }
    }
});

fn decode_b64_to_u8_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    b64: &str,
) -> Option<Local<'s, v8::Uint8Array>> {
    let clean: Vec<u8> = b64
        .bytes()
        .filter(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .collect();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&clean)
        .ok()?;
    let len = decoded.len();
    let store = v8::ArrayBuffer::new_backing_store_from_vec(decoded).make_shared();
    let ab = v8::ArrayBuffer::with_backing_store(scope, &store);
    v8::Uint8Array::new(scope, ab, 0, len)
}

webidl_cb!(fn cb_fs_pull_ok(scope, global, args) -> Option<()> {
    let pair = as_arr(args.data())?;
    let st = pair.get_index(scope, 0).and_then(as_arr)?;
    let ctrl = idx_obj(scope, pair, 1)?;
    if idx_bool(scope, st, FS_ENDED) {
        return None;
    }
    let msg = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0))?;
    if prop_bool(scope, msg, "aborted") {
        fs_on_abort(scope, global, st);
        return None;
    }
    if let Some(err_v) = get_prop(scope, msg, "error").filter(|v| v.boolean_value(scope)) {
        let tr = v8::Boolean::new(scope, true);
        let _ = st.set_index(scope, FS_ENDED, tr.into());
        fs_remove_abort_listener(scope, st);
        fs_record_rt_once(scope, global, st);
        fs_clear_ended_retainers(scope, st);
        let err_s = err_v
            .to_string(scope)
            .unwrap_or_else(|| v8_str(scope, "Fetch stream error"));
        let te = v8::Exception::type_error(scope, err_s);
        let _ = call_method(scope, ctrl, "error", &[te]);
        return None;
    }
    let direct_chunk = get_prop(scope, msg, "chunk").filter(|v| v.is_uint8_array());
    let chunk_opt = direct_chunk.or_else(|| {
        get_prop(scope, msg, "bodyBase64")
            .filter(|v| v.boolean_value(scope))
            .and_then(|b64_v| {
                let b64_s = b64_v.to_rust_string_lossy(scope);
                decode_b64_to_u8_array(scope, &b64_s)
                    .map(Local::<v8::Value>::from)
                    .or_else(|| {
                        prop_fn(scope, global, "_base64ToUint8Array")
                            .and_then(|f| f.call(scope, global.into(), &[b64_v]))
                    })
            })
    });
    if let Some(chunk) = chunk_opt {
        let blen = as_obj(chunk)
            .and_then(|o| get_prop(scope, o, "byteLength"))
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let prev = st
            .get_index(scope, FS_TOTAL_BYTES)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let next = v8::Number::new(scope, prev + blen);
        let _ = st.set_index(scope, FS_TOTAL_BYTES, next.into());
        let _ = call_method(scope, ctrl, "enqueue", &[chunk]);
    }
    if prop_bool(scope, msg, "done") {
        let tr = v8::Boolean::new(scope, true);
        let _ = st.set_index(scope, FS_ENDED, tr.into());
        fs_remove_abort_listener(scope, st);
        fs_record_rt_once(scope, global, st);
        fs_clear_ended_retainers(scope, st);
        let _ = call_method(scope, ctrl, "close", &[]);
        if let Some(byob) = get_prop(scope, ctrl, "byobRequest").and_then(as_obj) {
            v8::tc_scope!(let tc, scope);
            let z = v8::Integer::new(tc, 0);
            let _ = call_method(tc, byob, "respond", &[z.into()]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }
});

webidl_cb!(fn cb_fs_pull_err(scope, global, args) -> Option<()> {
    let pair = as_arr(args.data())?;
    let st = pair.get_index(scope, 0).and_then(as_arr)?;
    let ctrl = idx_obj(scope, pair, 1)?;
    if idx_bool(scope, st, FS_ENDED) {
        return None;
    }
    let tr = v8::Boolean::new(scope, true);
    let _ = st.set_index(scope, FS_ENDED, tr.into());
    fs_remove_abort_listener(scope, st);
    fs_record_rt_once(scope, global, st);
    fs_clear_ended_retainers(scope, st);
    let err = args.get(0);
    let _ = call_method(scope, ctrl, "error", &[err]);
});

webidl_cb!(fn cb_fs_pull(scope, global, args, mut rv) -> Option<()> {
    let st = as_arr(args.data())?;
    if idx_bool(scope, st, FS_ENDED) {
        return None;
    }
    if let Some(sig) = idx_obj(scope, st, FS_SIGNAL)
        && prop_bool(scope, sig, "aborted") {
            fs_on_abort(scope, global, st);
            return None;
        }
    let ctrl = args.get(0);
    let Some(ops) = idx_obj(scope, st, FS_OPS) else {
        let tr = v8::Boolean::new(scope, true);
        let _ = st.set_index(scope, FS_ENDED, tr.into());
        fs_record_rt_once(scope, global, st);
        fs_clear_ended_retainers(scope, st);
        if let Some(co) = as_obj(ctrl) {
            let _ = call_method(scope, co, "close", &[]);
        }
        return None;
    };
    let Some(fetch_op) = prop_fn(scope, ops, "op_fetch_url") else {
        let tr = v8::Boolean::new(scope, true);
        let _ = st.set_index(scope, FS_ENDED, tr.into());
        fs_record_rt_once(scope, global, st);
        fs_clear_ended_retainers(scope, st);
        if let Some(co) = as_obj(ctrl) {
            let _ = call_method(scope, co, "close", &[]);
        }
        return None;
    };
    let sid = st
        .get_index(scope, FS_SID)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let m = v8_str(scope, "__DITING_STREAM_READ");
    let h = v8_str(scope, "{}");
    let e = v8_str(scope, "");
    let call_args: [Local<v8::Value>; 8] = [
        sid,
        m.into(),
        h.into(),
        e.into(),
        e.into(),
        e.into(),
        e.into(),
        e.into(),
    ];
    let prom = fetch_op.call(scope, ops.into(), &call_args)?;
    if let Some(po) = as_obj(prom) {
        let pair = v8::Array::new(scope, 2);
        let _ = pair.set_index(scope, 0, st.into());
        let _ = pair.set_index(scope, 1, ctrl);
        let on_ok = mk_fn(scope, cb_fs_pull_ok, "", 1, pair.into());
        let on_err = mk_fn(scope, cb_fs_pull_err, "", 1, pair.into());
        if let Some(chained) = call_method(scope, po, "then", &[on_ok.into(), on_err.into()]) {
            rv.set(chained);
            return None;
        }
    }
    rv.set(prom);
});

webidl_cb!(fn cb_fs_wait_done_ok(scope, global, args) -> Option<()> {
    let st = as_arr(args.data())?;
    if idx_bool(scope, st, FS_RT_RECORDED) {
        return None;
    }
    let msg = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0))?;
    if prop_bool(scope, msg, "aborted") {
        return None;
    }
    if prop_bool(scope, msg, "done") {
        if let Some(tot) = get_prop(scope, msg, "totalBytes")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n >= 0.0)
        {
            let prev = st
                .get_index(scope, FS_TOTAL_BYTES)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            if tot > prev {
                let nv = v8::Number::new(scope, tot);
                let _ = st.set_index(scope, FS_TOTAL_BYTES, nv.into());
            }
        }
        fs_record_rt_once(scope, global, st);
    }
});

webidl_cb!(fn cb_fs_cancel(scope, global, args) {
    if let Some(st) = as_arr(args.data()) {
        fs_remove_abort_listener(scope, st);
        fs_fire_abort_op(scope, global, st);
    }
});

pub(crate) fn make_streaming_fetch_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ops_arg: Option<Local<'_, v8::Value>>,
    stream_id: Local<'_, v8::Value>,
    signal: Option<Local<'_, v8::Value>>,
    rt_meta: Option<Local<'_, v8::Value>>,
) -> Local<'s, v8::Value> {
    let Some(rs_ctor) = prop_fn(scope, global, "ReadableStream") else {
        return v8::null(scope).into();
    };
    let st = v8::Array::new(scope, 9);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let ops_v: Local<v8::Value> = ops_arg
        .filter(|v| v.boolean_value(scope))
        .or_else(|| prop_obj(scope, global, "_OPS").map(Local::<v8::Value>::from))
        .unwrap_or(null_v);
    let sid_v: Local<v8::Value> = stream_id
        .to_string(scope)
        .map(Local::<v8::Value>::from)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let sig_v = signal.unwrap_or(null_v);
    let rt_v = rt_meta.unwrap_or(null_v);
    let fl = v8::Boolean::new(scope, false);
    let z = v8::Number::new(scope, 0.0);
    let on_abort = mk_fn(scope, cb_fs_on_abort, "", 0, st.into());
    let _ = st.set_index(scope, FS_OPS, ops_v);
    let _ = st.set_index(scope, FS_SID, sid_v);
    let _ = st.set_index(scope, FS_SIGNAL, sig_v);
    let _ = st.set_index(scope, FS_RT_META, rt_v);
    let _ = st.set_index(scope, FS_ENDED, fl.into());
    let _ = st.set_index(scope, FS_RT_RECORDED, fl.into());
    let _ = st.set_index(scope, FS_TOTAL_BYTES, z.into());
    let _ = st.set_index(scope, FS_CTRL, null_v);
    let _ = st.set_index(scope, FS_ON_ABORT, on_abort.into());

    let source = v8::Object::new(scope);
    let bytes_s = v8_str(scope, "bytes");
    let start_f = mk_fn(scope, cb_fs_start, "start", 1, st.into());
    let pull_f = mk_fn(scope, cb_fs_pull, "pull", 1, st.into());
    let cancel_f = mk_fn(scope, cb_fs_cancel, "cancel", 0, st.into());
    set_prop(scope, source, "type", bytes_s.into());
    set_prop(scope, source, "start", start_f.into());
    set_prop(scope, source, "pull", pull_f.into());
    set_prop(scope, source, "cancel", cancel_f.into());

    let strategy = v8::Object::new(scope);
    set_prop_i32(scope, strategy, "highWaterMark", 1);

    if let Some(stream_obj) = rs_ctor.new_instance(scope, &[source.into(), strategy.into()]) {
        crate::webidl::core::v8_util::priv_set(
            scope,
            stream_obj,
            b"diting#fetchStreamSt",
            st.into(),
        );
        // W3C Resource Timing §4.5 / Fetch §4.6: record the resource entry once
        // the underlying wire response completes even if JS never reads `response.body`.
        if idx_obj(scope, st, FS_RT_META).is_some()
            && let Some(ops) = idx_obj(scope, st, FS_OPS)
            && let Some(fetch_op) = prop_fn(scope, ops, "op_fetch_url")
        {
            v8::tc_scope!(let tc, scope);
            let m = v8_str(tc, "__DITING_STREAM_WAIT_DONE");
            let h = v8_str(tc, "{}");
            let e = v8_str(tc, "");
            let call_args: [Local<v8::Value>; 8] = [
                sid_v,
                m.into(),
                h.into(),
                e.into(),
                e.into(),
                e.into(),
                e.into(),
                e.into(),
            ];
            if let Some(po) = fetch_op.call(tc, ops.into(), &call_args).and_then(as_obj) {
                let on_ok = mk_fn(tc, cb_fs_wait_done_ok, "", 1, st.into());
                let undef: Local<v8::Value> = v8::undefined(tc).into();
                let noop = mk_fn(tc, cb_fs_noop, "", 0, undef);
                let _ = call_method(tc, po, "then", &[on_ok.into(), noop.into()]);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
        return stream_obj.into();
    }
    null_v
}

/// Bind `caller_sig` onto a `Response` (e.g. returned from a Service Worker
/// `FetchEvent`) so both body consumption methods (`text`/`json`/etc.) and
/// `response.body` streaming reads reject with `caller_sig.reason` on abort.
pub(crate) fn rebind_response_abort_signal(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    resp_obj: Local<'_, v8::Object>,
    caller_sig: Local<'_, v8::Object>,
) {
    {
        let k = v8_str(scope, "__diting_abortSignal");
        let _ = resp_obj.define_own_property(
            scope,
            k.into(),
            caller_sig.into(),
            v8::PropertyAttribute::DONT_ENUM,
        );
    }
    let Some(slot) = super::fetchapi_api::read_res_slot_opt(scope, resp_obj.into()) else {
        return;
    };
    let Some(rec) = prop_obj(scope, slot, "rec") else {
        return;
    };
    set_prop(scope, rec, "__diting_abortSignal", caller_sig.into());
    let Some(stream_obj) = prop_obj(scope, rec, "body").and_then(|b| prop_obj(scope, b, "stream"))
    else {
        return;
    };
    if let Some(st) =
        crate::webidl::core::v8_util::priv_get(scope, stream_obj, b"diting#fetchStreamSt")
            .and_then(as_arr)
    {
        fs_remove_abort_listener(scope, st);
        let _ = st.set_index(scope, FS_SIGNAL, caller_sig.into());
        if prop_bool(scope, caller_sig, "aborted") {
            fs_on_abort(scope, global, st);
        } else if let Some(on_abort) = idx_fn(scope, st, FS_ON_ABORT) {
            let ev = v8_str(scope, "abort");
            let opts = v8::Object::new(scope);
            set_prop_bool(scope, opts, "once", true);
            let _ = call_method(
                scope,
                caller_sig,
                "addEventListener",
                &[ev.into(), on_abort.into(), opts.into()],
            );
        }
    }
}

/// Validate `RequestInit.priority` enum and `GET`/`HEAD` body prohibition for `fetch()`.
/// Returns `Some(TypeError)` when invalid.
pub(crate) fn validate_fetch_priority_and_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    init: Local<'_, v8::Object>,
    req_obj: Option<Local<'_, v8::Object>>,
    method: &str,
) -> Option<Local<'s, v8::Value>> {
    if method
        .as_bytes()
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"__diting_"))
    {
        let m = v8_str(
            scope,
            &format!("Failed to execute 'fetch': '{method}' is not a valid HTTP method."),
        );
        return Some(v8::Exception::type_error(scope, m));
    }
    if let Some(pv) = get_prop(scope, init, "priority").filter(|v| !v.is_undefined()) {
        let ps = pv.to_rust_string_lossy(scope);
        if !matches!(ps.as_str(), "high" | "low" | "auto") {
            let m = v8_str(
                scope,
                &format!(
                    "Failed to execute 'fetch': Failed to read the 'priority' property from 'RequestInit': The provided value '{ps}' is not a valid enum value of type FetchPriority."
                ),
            );
            return Some(v8::Exception::type_error(scope, m));
        }
    }
    if matches!(method, "GET" | "HEAD") {
        let has_init_body =
            get_prop(scope, init, "body").is_some_and(|v| !v.is_null_or_undefined());
        let has_req_body = !has_init_body
            && req_obj.is_some_and(|r| {
                get_prop(scope, r, "body").is_some_and(|v| !v.is_null_or_undefined())
            });
        if has_init_body || has_req_body {
            let m = v8_str(
                scope,
                "Failed to execute 'fetch': Request with GET/HEAD method cannot have body.",
            );
            return Some(v8::Exception::type_error(scope, m));
        }
    }
    None
}

/// Build a Fetch §5.5 validated `Request` from `(input, init)` before checking
/// `signal.aborted`, and copy internal `PRIV_FETCH_*` symbols onto a clean
/// metadata object so `fetch()` inherits `Request`'s URL/mode/method/header
/// guard validation without leaking unguarded `init.headers` or re-reading `init.body`.
pub(crate) fn build_validated_fetch_req<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    input: Local<'s, v8::Value>,
    orig_init: Option<Local<'s, v8::Object>>,
) -> Result<(Local<'s, v8::Object>, Local<'s, v8::Object>), Local<'s, v8::Value>> {
    let Some(req_ctor) = prop_fn(scope, global, "Request") else {
        let m = v8_str(scope, "Request constructor unavailable");
        return Err(v8::Exception::type_error(scope, m));
    };
    let validated = {
        v8::tc_scope!(let tc, scope);
        let res = match orig_init {
            Some(io) => req_ctor.new_instance(tc, &[input, io.into()]),
            None => req_ctor.new_instance(tc, &[input]),
        };
        if tc.has_caught() {
            let ex = tc.exception().unwrap_or_else(|| {
                let m = v8_str(tc, "Failed to construct 'Request'");
                v8::Exception::type_error(tc, m)
            });
            diting_runtime::tc_reset_safe!(tc);
            if let Some(eo) = as_obj(ex)
                && let Some(msg) = prop_str(tc, eo, "message")
                && let Some(stripped) =
                    msg.strip_prefix("Failed to construct 'Request': Failed to parse URL")
            {
                let m = v8_str(tc, &format!("Failed to parse URL{stripped}"));
                return Err(v8::Exception::type_error(tc, m));
            }
            return Err(ex);
        }
        match res {
            Some(r) => r,
            None => {
                let m = v8_str(tc, "Failed to construct 'Request'");
                return Err(v8::Exception::type_error(tc, m));
            }
        }
    };
    let meta = v8::Object::new(scope);
    let has_explicit_signal = orig_init
        .and_then(|io| get_prop(scope, io, "signal"))
        .is_some_and(|v| !v.is_null_or_undefined())
        || prop_obj(scope, global, "Request").is_some_and(|c| {
            c.is_function() && crate::webidl::dom::event_hooks::is_instance_of_ctor(scope, input, c)
        });
    if has_explicit_signal {
        crate::webidl::core::v8_util::set_priv_bool(
            scope,
            meta,
            crate::webidl::core::v8_util::PRIV_FETCH_EXPLICIT_SIGNAL,
            true,
        );
    }
    if let Some(io) = orig_init {
        if let Some(rs_ctor) = prop_obj(scope, global, "ReadableStream").filter(|c| c.is_function())
            && let Some(bv) = get_prop(scope, io, "body")
            && crate::webidl::dom::event_hooks::is_instance_of_ctor(scope, bv, rs_ctor)
        {
            crate::webidl::core::v8_util::set_priv_bool(
                scope,
                meta,
                "diting:fetch_stream_upload",
                true,
            );
            crate::webidl::core::v8_util::set_priv_val(
                scope,
                meta,
                "diting:fetch_upload_stream",
                bv,
            );
        }
        for sym in [
            crate::webidl::core::v8_util::PRIV_FETCH_SW_HOP,
            crate::webidl::core::v8_util::PRIV_FETCH_RESOURCE_TYPE,
            crate::webidl::core::v8_util::PRIV_FETCH_DESTINATION,
            crate::webidl::core::v8_util::PRIV_FETCH_WORKER_WID,
            crate::webidl::core::v8_util::PRIV_SW_REDIR_COUNT,
            "diting:sw_origin",
        ] {
            if let Some(v) = crate::webidl::core::v8_util::get_priv_val(scope, io, sym) {
                crate::webidl::core::v8_util::set_priv_val(scope, meta, sym, v);
            }
        }
        for sym in [
            crate::webidl::core::v8_util::PRIV_FETCH_SKIP_DOC_CSP,
            crate::webidl::core::v8_util::PRIV_FETCH_WORKER_OPAQUE,
            crate::webidl::core::v8_util::PRIV_FETCH_FORCE_PREFLIGHT,
            "diting:skip_rt",
        ] {
            if crate::webidl::core::v8_util::get_priv_bool(scope, io, sym) {
                crate::webidl::core::v8_util::set_priv_bool(scope, meta, sym, true);
            }
        }
        if prop_bool(scope, io, "__diting_sw_only") {
            set_prop_bool(scope, meta, "__diting_sw_only", true);
        }
    }
    Ok((validated, meta))
}

pub(crate) fn make_boundary(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    let rand_hex = prop_obj(scope, global, "Math")
        .and_then(|m| call_method(scope, m, "random", &[]))
        .and_then(as_obj)
        .and_then(|n| {
            let r16 = v8::Integer::new(scope, 16);
            call_method(scope, n, "toString", &[r16.into()])
        })
        .map(|v| {
            let s = v.to_rust_string_lossy(scope);
            s.get(2..).unwrap_or(&s).to_string()
        })
        .unwrap_or_else(|| "a1b2c3".to_string());
    let now_hex = prop_obj(scope, global, "Date")
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .map(|n| format!("{:x}", n as u64))
        .unwrap_or_else(|| "0".to_string());
    format!("----ditingFormBoundary{rand_hex}{now_hex}")
}

pub(crate) fn fetch_input_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    input: Local<'_, v8::Value>,
) -> Option<String> {
    use crate::webidl::dom::event_hooks::is_instance_of_ctor;
    let mut url = if input.is_string() {
        input.to_rust_string_lossy(scope)
    } else {
        let is_req = prop_obj(scope, global, "Request")
            .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, input, c));
        if is_req {
            as_obj(input)
                .and_then(|o| get_prop(scope, o, "url"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        } else {
            let is_url = prop_obj(scope, global, "URL")
                .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, input, c));
            if is_url {
                as_obj(input)
                    .and_then(|o| get_prop(scope, o, "href"))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            } else {
                input.to_string(scope)?.to_rust_string_lossy(scope)
            }
        }
    };
    let low = url.trim_start();
    let is_local_scheme = low
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:") || p.eq_ignore_ascii_case("blob:"));
    if !is_local_scheme {
        let inc = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
            .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
        let base_s = crate::webidl::iframe::iframe_nav::window_base_url(scope, global, inc);
        v8::tc_scope!(let tc, scope);
        if let Some(uct) = prop_fn(tc, global, "URL") {
            let uv = v8_str(tc, &url);
            let bv = v8_str(tc, &base_s);
            if let Some(u) = uct.new_instance(tc, &[uv.into(), bv.into()])
                && let Some(h) = get_prop(tc, u, "href")
            {
                url = h.to_rust_string_lossy(tc);
            }
        }
    }
    Some(url)
}

pub(crate) fn has_header_ci(
    scope: &mut v8::PinScope<'_, '_>,
    hdr_obj: Local<'_, v8::Object>,
    want_lower: &str,
) -> bool {
    let Some(keys) = hdr_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    else {
        return false;
    };
    for i in 0..keys.length() {
        if let Some(k) = keys.get_index(scope, i)
            && k.to_rust_string_lossy(scope)
                .eq_ignore_ascii_case(want_lower)
        {
            return true;
        }
    }
    false
}
