//! Fetch byte codecs, WHATWG data: URL parser, AbortSignal race, and timing helpers.
//!
//! Replaces: `fetch_helpers.js`

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{self, Local};

use super::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_bool, idx_fn, idx_i32, idx_obj, idx_str_lossy, idx_u32,
    prop_arr, prop_bool, prop_fn, prop_obj, prop_str, prop_u32, set_prop_bool, webidl_cb,
};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_base64_to_u8, cb_body_to_u8, cb_bytes_to_binary_string, cb_bytes_to_base64,
    cb_array_buffer_from_bytes, cb_install_wasm_streaming,
    cb_wasm_instantiate_streaming, cb_wasm_then_source, cb_wasm_then_ab, cb_data_url_bytes,
    cb_race_abort_signal, cb_race_helper, cb_record_fetch_timing,
);

// =========================================================================
// Pure-Rust Base64 & WHATWG data: URL helpers
// =========================================================================

pub(crate) use crate::webidl::core::b64::{
    decode_lossy as decode_base64_clean, encode_std as encode_base64,
};

pub(crate) fn vec_to_u8_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: &[u8],
) -> Local<'s, v8::Uint8Array> {
    crate::webidl::core::v8_util::uint8_array_from_slice(scope, data)
}

pub(crate) fn read_bytes_from_val(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> Vec<u8> {
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(val) {
        let mut buf = vec![0u8; view.byte_length()];
        if !buf.is_empty() {
            view.copy_contents(&mut buf);
        }
        return buf;
    }
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
        let store = ab.get_backing_store();
        return store.iter().map(|c| c.get()).collect();
    }
    if let Some(obj) = as_obj(val) {
        let len = prop_u32(scope, obj, "length")
            .unwrap_or(0)
            .min(64 * 1024 * 1024);
        let mut buf = Vec::with_capacity((len as usize).min(65_536));
        for i in 0..len {
            if (i & 1023) == 1023 && scope.is_execution_terminating() {
                break;
            }
            let b = idx_u32(scope, obj, i).unwrap_or(0) as u8;
            buf.push(b);
        }
        return buf;
    }
    Vec::new()
}

pub(crate) use crate::webidl::core::v8_util::read_slot_arr as read_arr;

// =========================================================================
// fetch_helpers.js callbacks
// =========================================================================

webidl_cb!(fn cb_base64_to_u8(scope, args, mut rv) {
    let b64 = args.get(0);
    let raw = if b64.boolean_value(scope) {
        b64.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let bytes = decode_base64_clean(&raw);
    rv.set(vec_to_u8_array(scope, &bytes).into());
});

webidl_cb!(fn cb_body_to_u8(scope, args, mut rv) -> Option<()> {
    let body = args.get(0);
    if body.is_null_or_undefined() {
        rv.set(vec_to_u8_array(scope, &[]).into());
        return None;
    }
    if body.is_uint8_array() {
        rv.set(body);
        return None;
    }
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(body) {
        let len = ab.byte_length();
        let u8a = v8::Uint8Array::new(scope, ab, 0, len)?;
        rv.set(u8a.into());
        return None;
    }
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(body) {
        let len = view.byte_length();
        if let Some(ab) = view.buffer(scope) {
            let off = view.byte_offset();
            let u8a = v8::Uint8Array::new(scope, ab, off, len)?;
            rv.set(u8a.into());
            return None;
        }
        let mut tmp = vec![0u8; len];
        let copied = view.copy_contents(&mut tmp);
        tmp.truncate(copied);
        rv.set(vec_to_u8_array(scope, &tmp).into());
        return None;
    }
    if let Some(obj) = as_obj(body)
        && let Some(b) = get_prop(scope, obj, "_bytes")
            && b.is_uint8_array() {
                rv.set(b);
                return None;
            }
    let s = body.to_rust_string_lossy(scope);
    rv.set(vec_to_u8_array(scope, s.as_bytes()).into());
});

webidl_cb!(fn cb_bytes_to_binary_string(scope, args, mut rv) {
    let bytes = read_bytes_from_val(scope, args.get(0));
    let s = v8::String::new_from_one_byte(scope, &bytes, v8::NewStringType::Normal)
        .unwrap_or_else(|| v8_str(scope, ""));
    rv.set(s.into());
});

webidl_cb!(fn cb_bytes_to_base64(scope, args, mut rv) {
    let bytes = read_bytes_from_val(scope, args.get(0));
    let b64 = encode_base64(&bytes);
    rv.set(v8_str(scope, &b64).into());
});

webidl_cb!(fn cb_array_buffer_from_bytes(scope, args, mut rv) {
    let bytes = read_bytes_from_val(scope, args.get(0));
    let ab = v8::ArrayBuffer::new(scope, bytes.len());
    if !bytes.is_empty() {
        let store = ab.get_backing_store();
        for (i, &b) in bytes.iter().enumerate() {
            store[i].set(b);
        }
    }
    rv.set(ab.into());
});

webidl_cb!(fn cb_wasm_then_ab(scope, global, args, mut rv) {
    let imports = args.data();
    if let Some(wa) = prop_obj(scope, global, "WebAssembly") {
        rv_opt(&mut rv, call_method(scope, wa, "instantiate", &[args.get(0), imports]));
    }
});

webidl_cb!(fn cb_wasm_then_source(scope, global, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let slot = idx_i32(scope, ctx, 0).unwrap_or(-1);
    let imports = ctx
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let resp = args.get(0);
    if let Some(ro) = as_obj(resp)
        && get_prop(scope, ro, "arrayBuffer").is_some_and(|v| v.is_function())
            && let Some(ab_p) = call_method(scope, ro, "arrayBuffer", &[])
                && let Some(pctor) = prop_obj(scope, global, "Promise")
                    && let Some(p) = call_method(scope, pctor, "resolve", &[ab_p]).and_then(as_obj)
                    {
                        let cb = mk_fn(scope, cb_wasm_then_ab, "", 1, imports);
                        if let Some(res) = call_method(scope, p, "then", &[cb.into()]) {
                            rv.set(res);
                            return None;
                        }
                    }
    let wa = prop_obj(scope, global, "WebAssembly")?;
    if let Some(native) = read_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 0))
        .and_then(as_fn)
        && let Some(res) = native.call(scope, wa.into(), &[resp, imports]) {
            rv.set(res);
            return None;
        }
    rv_opt(&mut rv, call_method(scope, wa, "instantiate", &[resp, imports]));
});

webidl_cb!(fn cb_wasm_instantiate_streaming(scope, args, mut rv) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let source = args.get(0);
    let imports = args.get(1);
    let pctor = prop_obj(scope, global, "Promise")?;
    if let Some(p) = call_method(scope, pctor, "resolve", &[source]).and_then(as_obj) {
        let ctx = v8::Array::new(scope, 2);
        let sv = v8::Integer::new(scope, slot);
        ctx.set_index(scope, 0, sv.into());
        ctx.set_index(scope, 1, imports);
        let cb = mk_fn(scope, cb_wasm_then_source, "", 1, ctx.into());
        rv_opt(&mut rv, call_method(scope, p, "then", &[cb.into()]));
    }
});

fn do_install_wasm_streaming_fallback(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) {
    let Some(wa) = prop_obj(scope, global, "WebAssembly") else {
        return;
    };
    if let Some(cur) = prop_obj(scope, wa, "instantiateStreaming") {
        if prop_bool(scope, cur, "__ditingFallback") {
            return;
        }
        if let Some(arr) = read_arr(scope, global, slot) {
            arr.set_index(scope, 0, cur.into());
        }
    }
    let data: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let fb = mk_fn(
        scope,
        cb_wasm_instantiate_streaming,
        "instantiateStreaming",
        2,
        data,
    );
    set_prop_bool(scope, fb.into(), "__ditingFallback", true);
    set_prop(scope, wa, "instantiateStreaming", fb.into());
}

webidl_cb!(fn cb_install_wasm_streaming(scope, args) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    do_install_wasm_streaming_fallback(scope, global, slot);
});

/// Decode a WHATWG `data:` URL into `(mime, bytes)`, returning `None` on
/// malformed syntax or an invalid base64 payload.
pub(crate) fn decode_data_url(url: &str) -> Option<(String, Vec<u8>)> {
    diting_dom::data_url::decode_data_url(url)
}

webidl_cb!(fn cb_data_url_bytes(scope, args, mut rv) {
    let url = args.get(0).to_rust_string_lossy(scope);
    let decoded = match diting_dom::data_url::decode_data_url_bounded(&url, None) {
        Ok(d) => d,
        Err(diting_dom::data_url::DataUrlError::InvalidBase64) => {
            throw_type_error(scope, "Invalid data: URL base64 payload");
            return;
        }
        Err(_) => {
            throw_type_error(scope, "Invalid data: URL");
            return;
        }
    };
    let out = v8::Object::new(scope);
    let b_arr = vec_to_u8_array(scope, &decoded.bytes);
    let mv = v8_str(scope, &decoded.meta.mime);
    set_prop(scope, out, "bytes", b_arr.into());
    set_prop(scope, out, "mime", mv.into());
    rv.set(out.into());
});

// race helper kinds:
// 0: Promise executor (captures resolve/reject into ctx[1]/ctx[2])
// 1: onAbort handler -> ctx = [1, settledArr, signal, onAbortHolder, reject, opCall]
// 2: opCall.then ok -> ctx = [2, settledArr, signal, onAbortHolder, resolve]
// 3: opCall.then err -> ctx = [3, settledArr, signal, onAbortHolder, reject]
// 4: noop
webidl_cb!(fn cb_race_helper(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let kind = idx_i32(scope, ctx, 0).unwrap_or(-1);
    match kind {
        0 => {
            ctx.set_index(scope, 1, args.get(0));
            ctx.set_index(scope, 2, args.get(1));
        }
        1..=3 => {
            let settled = idx_arr(scope, ctx, 1)?;
            if idx_bool(scope, settled, 0) {
                return None;
            }
            let tv = v8::Boolean::new(scope, true);
            settled.set_index(scope, 0, tv.into());
            if let (Some(sig), Some(on_ab)) = (
                idx_obj(scope, ctx, 2),
                idx_arr(scope, ctx, 3).and_then(|a| a.get_index(scope, 0)),
            ) {
                let ab_s = v8_str(scope, "abort");
                let _ = call_method(scope, sig, "removeEventListener", &[ab_s.into(), on_ab]);
            }
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if kind == 1 {
                let reason = idx_obj(scope, ctx, 2)
                    .and_then(|s| get_prop(scope, s, "reason"))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                if let Some(rej) = idx_fn(scope, ctx, 4) {
                    let _ = rej.call(scope, undef, &[reason]);
                }
                if let Some(op_call) = idx_obj(scope, ctx, 5) {
                    let nc = v8::Array::new(scope, 1);
                    let k4 = v8::Integer::new(scope, 4);
                    nc.set_index(scope, 0, k4.into());
                    let noop = mk_fn(scope, cb_race_helper, "", 0, nc.into());
                    let _ = call_method(scope, op_call, "then", &[noop.into(), noop.into()]);
                }
            } else if let Some(cb) = idx_fn(scope, ctx, 4) {
                let _ = cb.call(scope, undef, &[args.get(0)]);
            }
        }
        _ => {}
    }
});

webidl_cb!(fn cb_race_abort_signal(scope, global, args, mut rv) -> Option<()> {
    let signal = as_obj(args.get(0))?;
    let op_call = as_obj(args.get(1))?;
    let pctor = prop_fn(scope, global, "Promise")?;
    let cap = v8::Array::new(scope, 3);
    let k0 = v8::Integer::new(scope, 0);
    cap.set_index(scope, 0, k0.into());
    let exec = mk_fn(scope, cb_race_helper, "", 2, cap.into());
    let prom = pctor.new_instance(scope, &[exec.into()])?;
    let (Some(res_fn), Some(rej_fn)) = (cap.get_index(scope, 1), cap.get_index(scope, 2)) else {
        rv.set(prom.into());
        return None;
    };
    let settled = v8::Array::new(scope, 1);
    let fv = v8::Boolean::new(scope, false);
    settled.set_index(scope, 0, fv.into());
    let on_ab_holder = v8::Array::new(scope, 1);

    let ab_ctx = v8::Array::new(scope, 6);
    let k1 = v8::Integer::new(scope, 1);
    ab_ctx.set_index(scope, 0, k1.into());
    ab_ctx.set_index(scope, 1, settled.into());
    ab_ctx.set_index(scope, 2, signal.into());
    ab_ctx.set_index(scope, 3, on_ab_holder.into());
    ab_ctx.set_index(scope, 4, rej_fn);
    ab_ctx.set_index(scope, 5, op_call.into());
    let on_ab = mk_fn(scope, cb_race_helper, "", 0, ab_ctx.into());
    on_ab_holder.set_index(scope, 0, on_ab.into());

    if prop_bool(scope, signal, "aborted") {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = on_ab.call(scope, undef, &[]);
        rv.set(prom.into());
        return None;
    }
    let ab_s = v8_str(scope, "abort");
    let _ = call_method(
        scope,
        signal,
        "addEventListener",
        &[ab_s.into(), on_ab.into()],
    );

    let ok_ctx = v8::Array::new(scope, 5);
    let k2 = v8::Integer::new(scope, 2);
    ok_ctx.set_index(scope, 0, k2.into());
    ok_ctx.set_index(scope, 1, settled.into());
    ok_ctx.set_index(scope, 2, signal.into());
    ok_ctx.set_index(scope, 3, on_ab_holder.into());
    ok_ctx.set_index(scope, 4, res_fn);
    let ok_cb = mk_fn(scope, cb_race_helper, "", 1, ok_ctx.into());

    let err_ctx = v8::Array::new(scope, 5);
    let k3 = v8::Integer::new(scope, 3);
    err_ctx.set_index(scope, 0, k3.into());
    err_ctx.set_index(scope, 1, settled.into());
    err_ctx.set_index(scope, 2, signal.into());
    err_ctx.set_index(scope, 3, on_ab_holder.into());
    err_ctx.set_index(scope, 4, rej_fn);
    let err_cb = mk_fn(scope, cb_race_helper, "", 1, err_ctx.into());

    let _ = call_method(scope, op_call, "then", &[ok_cb.into(), err_cb.into()]);
    rv.set(prom.into());
});

#[inline]
fn decoded_base64_len_fast(raw: &str) -> usize {
    let mut valid = 0usize;
    let mut pad = 0usize;
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'-' || b == b'_' {
            valid += 1;
        } else if b == b'=' {
            pad += 1;
        }
    }
    let total = valid + pad;
    if total == 0 {
        return 0;
    }
    let groups = valid / 4;
    let rem = valid & 3;
    let tail = match rem {
        2 => 1,
        3 => 2,
        _ => 0,
    };
    groups * 3 + tail
}

webidl_cb!(fn cb_record_fetch_timing(scope, global, args) -> Option<()> {
    let init_v = args.get(2);
    if let Ok(init_s) = Local::<v8::String>::try_from(init_v)
        && init_s.length() == 8
    {
        let mut buf = [0u8; 8];
        if crate::dom_wrapper::v8_str_ascii_fast(scope, init_s, &mut buf) == Some("__skip__") {
            return None;
        }
    }
    // Delegate immediately to `recordFetchTimingEx` BEFORE touching `performance`,
    // `url`, or `init_s`, avoiding 5 redundant V8 property lookups and 2 String allocs.
    if let Some(ex_fn) =
        crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:recordFetchTimingEx")
    {
        let _ = ex_fn.call(
            scope,
            global.into(),
            &[
                args.get(0),
                args.get(1),
                init_v,
                args.get(3),
                args.get(4),
            ],
        );
        return None;
    }
    let pk_perf = crate::webidl::core::v8_util::istr(scope, b"performance");
    let perf = global.get(scope, pk_perf.into()).and_then(as_obj)?;
    let pk_rec = crate::webidl::core::v8_util::istr(scope, b"_recordResource");
    let rec_fn = perf.get(scope, pk_rec.into()).and_then(as_fn)?;
    let t0 = args.get(0).number_value(scope).unwrap_or(0.0);
    let url_v = args.get(1);
    let nv: Local<v8::Value> = if url_v.is_string() {
        url_v
    } else if url_v.boolean_value(scope) {
        url_v
            .to_string(scope)
            .map(Into::into)
            .unwrap_or_else(|| v8::String::empty(scope).into())
    } else {
        v8::String::empty(scope).into()
    };
    let iv: Local<v8::Value> = if init_v.is_string() {
        if Local::<v8::String>::try_from(init_v).is_ok_and(|s| s.length() > 0) {
            init_v
        } else {
            crate::webidl::core::v8_util::istr(scope, b"fetch").into()
        }
    } else if init_v.boolean_value(scope) {
        let s = init_v.to_rust_string_lossy(scope);
        if s == "__skip__" {
            return None;
        }
        v8_str(scope, &s).into()
    } else {
        crate::webidl::core::v8_util::istr(scope, b"fetch").into()
    };
    let parsed = as_obj(args.get(3));
    let opts = as_obj(args.get(4));
    let pk_now = crate::webidl::core::v8_util::istr(scope, b"now");
    let now = perf
        .get(scope, pk_now.into())
        .and_then(as_fn)
        .and_then(|nf| nf.call(scope, perf.into(), &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(t0);
    let dur = (now - t0).max(0.0);
    let pk_status = crate::webidl::core::v8_util::istr(scope, b"status");
    let status = parsed
        .and_then(|p| p.get(scope, pk_status.into()))
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);

    let o = v8::Object::new(scope);
    let k_name = crate::webidl::core::v8_util::istr(scope, b"name");
    let k_st = crate::webidl::core::v8_util::istr(scope, b"startTime");
    let k_dur = crate::webidl::core::v8_util::istr(scope, b"duration");
    let k_init = crate::webidl::core::v8_util::istr(scope, b"initiatorType");
    let k_rs = crate::webidl::core::v8_util::istr(scope, b"responseStatus");
    let stv = v8::Number::new(scope, t0);
    let duv = v8::Number::new(scope, dur);
    let rsv = v8::Number::new(scope, status);
    let _ = o.set(scope, k_name.into(), nv);
    let _ = o.set(scope, k_st.into(), stv.into());
    let _ = o.set(scope, k_dur.into(), duv.into());
    let _ = o.set(scope, k_init.into(), iv);
    let _ = o.set(scope, k_rs.into(), rsv.into());

    let k_hdrs = crate::webidl::core::v8_util::istr(scope, b"headers");
    let headers = parsed
        .and_then(|p| p.get(scope, k_hdrs.into()))
        .and_then(as_obj);
    if let Some(h) = headers {
        let k_ct_lo = crate::webidl::core::v8_util::istr(scope, b"content-type");
        let k_ct_hi = crate::webidl::core::v8_util::istr(scope, b"Content-Type");
        if let Some(ct) = h
            .get(scope, k_ct_lo.into())
            .filter(|v| v.boolean_value(scope))
            .or_else(|| {
                h.get(scope, k_ct_hi.into())
                    .filter(|v| v.boolean_value(scope))
            })
        {
            let cts = ct.to_rust_string_lossy(scope);
            let first = cts.split(';').next().unwrap_or("").trim();
            let k_ct = crate::webidl::core::v8_util::istr(scope, b"contentType");
            let fv = v8_str(scope, first);
            let _ = o.set(scope, k_ct.into(), fv.into());
        }
    }

    let mut body_size = 0usize;
    if let Some(p) = parsed {
        let k_dbs = crate::webidl::core::v8_util::istr(scope, b"decodedBodySize");
        let k_b64 = crate::webidl::core::v8_util::istr(scope, b"bodyBase64");
        let k_body = crate::webidl::core::v8_util::istr(scope, b"body");
        if let Some(ds) = p
            .get(scope, k_dbs.into())
            .filter(|v| v.is_number())
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n >= 0.0)
        {
            body_size = ds as usize;
        } else if let Some(b64) = p.get(scope, k_b64.into()).filter(|v| v.boolean_value(scope)) {
            let s = b64.to_rust_string_lossy(scope);
            if !s.is_empty() {
                body_size = decoded_base64_len_fast(&s);
            }
        } else if let Some(b) = p.get(scope, k_body.into()).filter(|v| v.is_string())
            && let Ok(bs) = Local::<v8::String>::try_from(b)
        {
            body_size = bs.utf8_length(scope);
        }
    }
    let mut xfer = 0usize;
    if body_size > 0 {
        let mut hb = 0usize;
        if let Some(h) = headers
            && let Some(names) =
                h.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            for i in 0..names.length() {
                if let Some(k) = names.get_index(scope, i) {
                    let k_len = Local::<v8::String>::try_from(k)
                        .map(|s| s.length())
                        .unwrap_or_else(|_| k.to_rust_string_lossy(scope).encode_utf16().count());
                    let v_len = h
                        .get(scope, k)
                        .map(|v| {
                            Local::<v8::String>::try_from(v)
                                .map(|s| s.length())
                                .unwrap_or_else(|_| {
                                    v.to_rust_string_lossy(scope).encode_utf16().count()
                                })
                        })
                        .unwrap_or(0);
                    hb += k_len + v_len + 4;
                }
            }
        }
        xfer = body_size + hb;
    }
    let bsv = v8::Number::new(scope, body_size as f64);
    let xv = v8::Number::new(scope, xfer as f64);
    let k_ebs = crate::webidl::core::v8_util::istr(scope, b"encodedBodySize");
    let k_dbs = crate::webidl::core::v8_util::istr(scope, b"decodedBodySize");
    let k_xs = crate::webidl::core::v8_util::istr(scope, b"transferSize");
    let _ = o.set(scope, k_ebs.into(), bsv.into());
    let _ = o.set(scope, k_dbs.into(), bsv.into());
    let _ = o.set(scope, k_xs.into(), xv.into());

    if let Some(op) = opts
        && let Some(names) = op.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    {
        for i in 0..names.length() {
            if let Some(k) = names.get_index(scope, i)
                && let Some(v) = op.get(scope, k)
            {
                o.set(scope, k, v);
            }
        }
    }
    let _ = rec_fn.call(scope, perf.into(), &[o.into()]);
});

pub(crate) fn http_reason_phrase(status: i32) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        418 => "I'm a teapot",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

pub(crate) fn resolve_fetch_status_text<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parsed: Local<'_, v8::Object>,
    is_null_filtered: bool,
    status: i32,
) -> Local<'s, v8::Value> {
    if is_null_filtered || status == 0 {
        return v8_str(scope, "").into();
    }
    if let Some(s) = prop_str(scope, parsed, "status_text") {
        return v8_str(scope, &s).into();
    }
    v8_str(scope, http_reason_phrase(status)).into()
}

pub fn install_fetch_helpers(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let nv = v8::null(scope);

    let wasm_box = v8::Array::new(scope, 1);
    wasm_box.set_index(scope, 0, nv.into());
    let wslot = alloc_patch_slot(scope, global, wasm_box.into());
    let wdata: Local<v8::Value> = v8::Integer::new(scope, wslot).into();

    let f_b64d = make_native_fn(scope, cb_base64_to_u8, "_base64ToUint8Array", 1, None).unwrap();
    let f_body = make_native_fn(scope, cb_body_to_u8, "_bodyToUint8Array", 1, None).unwrap();
    let f_b2bs = make_native_fn(
        scope,
        cb_bytes_to_binary_string,
        "_bytesToBinaryString",
        1,
        None,
    )
    .unwrap();
    let f_b2b64 = make_native_fn(scope, cb_bytes_to_base64, "_bytesToBase64", 1, None).unwrap();
    let f_ab = make_native_fn(
        scope,
        cb_array_buffer_from_bytes,
        "_arrayBufferFromBytes",
        1,
        None,
    )
    .unwrap();
    let f_wasm = mk_fn(
        scope,
        cb_install_wasm_streaming,
        "_installWasmStreamingFallback",
        0,
        wdata,
    );
    let f_data = make_native_fn(scope, cb_data_url_bytes, "_dataUrlBytes", 1, None).unwrap();
    let f_race = make_native_fn(scope, cb_race_abort_signal, "_raceAbortSignal", 2, None).unwrap();
    let f_rec = make_native_fn(
        scope,
        cb_record_fetch_timing,
        "__recordFetchTiming",
        5,
        None,
    )
    .unwrap();

    install_hidden_val(scope, global, "__recordFetchTiming", f_rec.into());
    install_hidden_val(scope, global, "_arrayBufferFromBytes", f_ab.into());
    install_hidden_val(scope, global, "_base64ToUint8Array", f_b64d.into());
    install_hidden_val(scope, global, "_bodyToUint8Array", f_body.into());
    install_hidden_val(scope, global, "_bytesToBase64", f_b2b64.into());
    install_hidden_val(scope, global, "_bytesToBinaryString", f_b2bs.into());
    install_hidden_val(scope, global, "_dataUrlBytes", f_data.into());
    install_hidden_val(
        scope,
        global,
        "_installWasmStreamingFallback",
        f_wasm.into(),
    );
    install_hidden_val(scope, global, "_raceAbortSignal", f_race.into());

    do_install_wasm_streaming_fallback(scope, global, wslot);
}

// =========================================================================
// Shared FormData multipart serializer & Fetch/CORS response-header filter
// =========================================================================

pub(crate) enum MultipartPartVal {
    Text(Vec<u8>),
    Blob {
        escaped_filename: Vec<u8>,
        content_type: String,
        bytes: Vec<u8>,
    },
}

pub(crate) struct MultipartPart {
    pub(crate) escaped_name: Vec<u8>,
    pub(crate) value: MultipartPartVal,
}

pub(crate) fn normalize_multipart_newlines(s: &str) -> String {
    if !s.bytes().any(|b| matches!(b, b'\r' | b'\n')) {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                out.push_str("\r\n");
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
            }
            '\n' => out.push_str("\r\n"),
            _ => out.push(c),
        }
    }
    out
}

pub(crate) fn escape_multipart_name(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        match b {
            b'\n' => out.extend_from_slice(b"%0A"),
            b'\r' => out.extend_from_slice(b"%0D"),
            b'"' => out.extend_from_slice(b"%22"),
            _ => out.push(b),
        }
    }
    out
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack.len() >= needle.len()
        && haystack.windows(needle.len()).any(|w| w == needle)
}

fn multipart_boundary_collides(parts: &[MultipartPart], boundary: &str) -> bool {
    let needle = boundary.as_bytes();
    parts.iter().any(|p| {
        contains_subslice(&p.escaped_name, needle)
            || match &p.value {
                MultipartPartVal::Text(v) => contains_subslice(v, needle),
                MultipartPartVal::Blob {
                    escaped_filename,
                    content_type,
                    bytes,
                } => {
                    contains_subslice(escaped_filename, needle)
                        || content_type.contains(boundary)
                        || contains_subslice(bytes, needle)
                }
            }
    })
}

pub(crate) fn serialize_multipart_parts(
    parts: &[MultipartPart],
    base_boundary: &str,
) -> (Vec<u8>, String) {
    let mut salt = 0u64;
    let boundary = loop {
        let cand = if salt == 0 {
            base_boundary.to_string()
        } else {
            format!("{base_boundary}_{salt:x}")
        };
        if !multipart_boundary_collides(parts, &cand) {
            break cand;
        }
        salt = salt.wrapping_add(1);
    };
    if parts.is_empty() {
        return (Vec::new(), boundary);
    }
    let mut raw: Vec<u8> = Vec::new();
    for p in parts {
        raw.extend_from_slice(b"--");
        raw.extend_from_slice(boundary.as_bytes());
        raw.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
        raw.extend_from_slice(&p.escaped_name);
        raw.push(b'"');
        match &p.value {
            MultipartPartVal::Text(val_bytes) => {
                raw.extend_from_slice(b"\r\n\r\n");
                raw.extend_from_slice(val_bytes);
                raw.extend_from_slice(b"\r\n");
            }
            MultipartPartVal::Blob {
                escaped_filename,
                content_type,
                bytes,
            } => {
                raw.extend_from_slice(b"; filename=\"");
                raw.extend_from_slice(escaped_filename);
                raw.extend_from_slice(b"\"\r\nContent-Type: ");
                raw.extend_from_slice(content_type.as_bytes());
                raw.extend_from_slice(b"\r\n\r\n");
                raw.extend_from_slice(bytes);
                raw.extend_from_slice(b"\r\n");
            }
        }
    }
    raw.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (raw, boundary)
}

/// Iterate a JS `FormData` object's `.entries()` and serialize it into
/// `multipart/form-data` bytes + collision-free boundary, shared by `fetch()`
/// and `XMLHttpRequest.send()`.
pub(crate) fn serialize_formdata_multipart(
    scope: &mut v8::PinScope<'_, '_>,
    fd_val: Local<'_, v8::Value>,
    base_boundary: &str,
) -> (Vec<u8>, String) {
    let mut parts: Vec<MultipartPart> = Vec::new();
    if let Some(fd_obj) = as_obj(fd_val)
        && let Some(it) = call_method(scope, fd_obj, "entries", &[]).and_then(as_obj)
    {
        const MAX_MP_PARTS: usize = 65_536;
        const MAX_MP_BYTES: usize = 128 * 1024 * 1024;
        let mut mp_bytes = 0usize;
        while let Some(step) = call_method(scope, it, "next", &[]).and_then(as_obj) {
            if parts.len() >= MAX_MP_PARTS
                || mp_bytes > MAX_MP_BYTES
                || ((parts.len() & 0x3ff) == 0 && scope.is_execution_terminating())
            {
                break;
            }
            if prop_bool(scope, step, "done") {
                break;
            }
            let Some(pair) = prop_arr(scope, step, "value") else {
                continue;
            };
            let raw_k = idx_str_lossy(scope, pair, 0).unwrap_or_default();
            let norm_k = normalize_multipart_newlines(&raw_k);
            let escaped_name = escape_multipart_name(norm_k.as_bytes());
            let v = pair
                .get_index(scope, 1)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let blob_pair = as_obj(v).and_then(|vo| {
                let bb = get_prop(scope, vo, "_bytes")
                    .filter(|b| b.is_uint8_array())
                    .map(|b| read_bytes_from_val(scope, b))?;
                Some((vo, bb))
            });
            if let Some((vo, bb)) = blob_pair {
                // Per HTML multipart serialization, filenames are escaped
                // without normalizing bare \n or \r to \r\n first.
                let fname = get_prop(scope, vo, "name")
                    .filter(|x| !x.is_null_or_undefined())
                    .map(|x| x.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| "blob".to_string());
                let escaped_filename = escape_multipart_name(fname.as_bytes());
                let ftype = get_prop(scope, vo, "type")
                    .filter(|x| x.boolean_value(scope))
                    .map(|x| x.to_rust_string_lossy(scope))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "application/octet-stream".to_string());
                mp_bytes = mp_bytes.saturating_add(bb.len());
                parts.push(MultipartPart {
                    escaped_name,
                    value: MultipartPartVal::Blob {
                        escaped_filename,
                        content_type: ftype,
                        bytes: bb,
                    },
                });
            } else {
                let vs = v.to_rust_string_lossy(scope);
                let norm_v = normalize_multipart_newlines(&vs);
                let tb = norm_v.into_bytes();
                mp_bytes = mp_bytes.saturating_add(tb.len());
                parts.push(MultipartPart {
                    escaped_name,
                    value: MultipartPartVal::Text(tb),
                });
            }
        }
    }
    serialize_multipart_parts(&parts, base_boundary)
}

const CORS_SAFELISTED_RESPONSE_HEADERS: &[&str] = &[
    "cache-control",
    "content-language",
    "content-length",
    "content-type",
    "expires",
    "last-modified",
    "pragma",
];

/// Filter wire response headers per Fetch §4.1.2 (`basic`) / §4.1.3 (`cors`):
/// always strips `Set-Cookie` / `Set-Cookie2`, and for `cors` responses keeps
/// only CORS-safelisted response headers plus headers named by
/// `Access-Control-Expose-Headers` (honoring `*` wildcard only when
/// `!credentials_include`).
pub(crate) fn filter_fetch_response_headers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw_hdrs: Local<'_, v8::Object>,
    cors_tainted: bool,
    credentials_include: bool,
) -> Local<'s, v8::Object> {
    let out = v8::Object::new(scope);
    let Some(keys) = raw_hdrs.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    else {
        return out;
    };
    let mut entries: Vec<(String, String, Local<'s, v8::Value>)> = Vec::new();
    let mut exposed_extra: Vec<String> = Vec::new();
    let mut wildcard = false;
    for i in 0..keys.length() {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        let Some(val) = raw_hdrs.get(scope, k) else {
            continue;
        };
        let key_str = k.to_rust_string_lossy(scope);
        let lower = key_str.to_ascii_lowercase();
        if cors_tainted && lower == "access-control-expose-headers" {
            let expose_val = val.to_rust_string_lossy(scope);
            let mut valid = true;
            let mut parsed: Vec<String> = Vec::new();
            let mut saw_wildcard = false;
            for tok in expose_val.split(',') {
                let raw = tok.trim_matches([' ', '\t']);
                if raw.is_empty() {
                    continue;
                }
                let is_tchar = |b: u8| {
                    b.is_ascii_alphanumeric()
                        || matches!(
                            b,
                            b'!' | b'#'
                                | b'$'
                                | b'%'
                                | b'&'
                                | b'\''
                                | b'*'
                                | b'+'
                                | b'-'
                                | b'.'
                                | b'^'
                                | b'_'
                                | b'`'
                                | b'|'
                                | b'~'
                        )
                };
                if !raw.bytes().all(is_tchar) {
                    valid = false;
                    break;
                }
                let name = raw.to_ascii_lowercase();
                if name == "*" && !credentials_include {
                    saw_wildcard = true;
                } else if !parsed.contains(&name) {
                    parsed.push(name);
                }
            }
            if valid {
                if saw_wildcard {
                    wildcard = true;
                }
                for name in parsed {
                    if !exposed_extra.contains(&name) {
                        exposed_extra.push(name);
                    }
                }
            } else {
                exposed_extra.clear();
                wildcard = false;
            }
        }
        entries.push((key_str, lower, val));
    }
    for (orig_key, lower, val) in entries {
        if matches!(lower.as_str(), "set-cookie" | "set-cookie2") {
            continue;
        }
        if cors_tainted
            && !wildcard
            && !CORS_SAFELISTED_RESPONSE_HEADERS.contains(&lower.as_str())
            && !exposed_extra.contains(&lower)
        {
            continue;
        }
        set_prop(scope, out, &orig_key, val);
    }
    out
}

fn is_http_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn is_http_quoted_string_token_byte(b: u8) -> bool {
    b == b'\t' || (0x20..=0x7E).contains(&b) || b >= 0x80
}

fn trim_http_ws(s: &str) -> &str {
    s.trim_matches(|c: char| matches!(c, '\t' | '\n' | '\r' | ' '))
}

/// Parse and serialize a single MIME type per WHATWG MIME Sniffing §4.4–4.5.
/// Lowercases `type`, `subtype`, and parameter names, preserves parameter value
/// casing (e.g. `charset=UTF-8`, `boundary=----...`), and omits spaces after `;`.
fn parse_and_serialize_single_mime(input: &str) -> Option<(String, String)> {
    let s = trim_http_ws(input);
    let slash = s.find('/')?;
    let ty = &s[..slash];
    if ty.is_empty() || !ty.bytes().all(is_http_token_byte) {
        return None;
    }
    let rest = &s[slash + 1..];
    let (raw_sub, mut tail) = match rest.find(';') {
        Some(semi) => (&rest[..semi], &rest[semi + 1..]),
        None => (rest, ""),
    };
    let sub = raw_sub.trim_end_matches(['\t', '\n', '\r', ' ']);
    if sub.is_empty() || !sub.bytes().all(is_http_token_byte) {
        return None;
    }
    let essence = format!("{}/{}", ty.to_ascii_lowercase(), sub.to_ascii_lowercase());
    let mut out = essence.clone();
    let mut seen_params: Vec<String> = Vec::new();
    while !tail.is_empty() {
        tail = tail.trim_start_matches(['\t', '\n', '\r', ' ']);
        let mut name_end = 0usize;
        let bytes = tail.as_bytes();
        while name_end < bytes.len() && bytes[name_end] != b';' && bytes[name_end] != b'=' {
            name_end += 1;
        }
        let pname = tail[..name_end].to_ascii_lowercase();
        tail = &tail[name_end..];
        if let Some(after_semi) = tail.strip_prefix(';') {
            tail = after_semi;
            continue;
        }
        let Some(after_eq) = tail.strip_prefix('=') else {
            break;
        };
        tail = after_eq;
        if tail.is_empty() {
            break;
        }
        let pval = if let Some(qrest) = tail.strip_prefix('"') {
            let mut v = String::new();
            let mut chars = qrest.char_indices();
            let mut closed_at = None;
            while let Some((idx, ch)) = chars.next() {
                if ch == '\\' {
                    if let Some((_, next_ch)) = chars.next() {
                        v.push(next_ch);
                    } else {
                        v.push('\\');
                    }
                } else if ch == '"' {
                    closed_at = Some(idx + 1);
                    break;
                } else {
                    v.push(ch);
                }
            }
            let after_quote = match closed_at {
                Some(pos) => &qrest[pos..],
                None => "",
            };
            tail = match after_quote.find(';') {
                Some(semi) => &after_quote[semi + 1..],
                None => "",
            };
            v
        } else {
            let (raw_v, next_tail) = match tail.find(';') {
                Some(semi) => (&tail[..semi], &tail[semi + 1..]),
                None => (tail, ""),
            };
            tail = next_tail;
            let trimmed = raw_v.trim_end_matches(['\t', '\n', '\r', ' ']);
            if trimmed.is_empty() {
                continue;
            }
            trimmed.to_string()
        };
        if !pname.is_empty()
            && pname.bytes().all(is_http_token_byte)
            && pval.bytes().all(is_http_quoted_string_token_byte)
            && !seen_params.contains(&pname)
        {
            seen_params.push(pname.clone());
            out.push(';');
            out.push_str(&pname);
            out.push('=');
            if pval.is_empty() || !pval.bytes().all(is_http_token_byte) {
                out.push('"');
                for ch in pval.chars() {
                    if ch == '"' || ch == '\\' {
                        out.push('\\');
                    }
                    out.push(ch);
                }
                out.push('"');
            } else {
                out.push_str(&pval);
            }
        }
    }
    Some((essence, out))
}

/// WHATWG Fetch §2.2.2 ("extract a MIME type") + MIME Sniffing §4.5 serialization
/// for `Body.prototype.blob()` (`package data` for `"blob"`).
pub(crate) fn extract_and_serialize_mime_type(raw_ct: &str) -> String {
    if raw_ct.trim().is_empty() {
        return String::new();
    }
    let mut parts: Vec<&str> = Vec::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut start = 0usize;
    for (i, ch) in raw_ct.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ',' {
            parts.push(&raw_ct[start..i]);
            start = i + 1;
        }
    }
    parts.push(&raw_ct[start..]);

    let mut chosen: Option<(String, String)> = None;
    for item in parts {
        let Some((essence, serialized)) = parse_and_serialize_single_mime(item) else {
            continue;
        };
        if essence == "*/*" {
            continue;
        }
        let same_essence = chosen.as_ref().is_some_and(|(e, _)| *e == essence);
        if !same_essence {
            chosen = Some((essence, serialized));
        }
    }
    chosen.map(|(_, s)| s).unwrap_or_default()
}
