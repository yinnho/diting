//! Fetch `Body` extraction, consumption, ReadableStream pumping, multipart
//! FormData codec, and AbortSignal forwarding (Phase C3c-3).

use crate::webidl::core::convert::{dom_string, fail};
use crate::webidl::core::v8_helpers::{rv_opt, set_istr};
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_bool, idx_fn, idx_i32, idx_obj, idx_str_lossy, istr,
    webidl_cb,
};
use crate::webidl::core::value_families::{call_method, is_instance_of_global};
use v8::Local;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_body_stream_pull, cb_body_textstream_start, cb_body_drain_step, cb_body_consume_finish,
    cb_follow_signal_abort, cb_body_proxy_pull, cb_body_proxy_cancel, cb_body_proxy_step,
);

// ---------------------------------------------------------------------------
// Low-level Uint8Array / UTF-8 helpers
// ---------------------------------------------------------------------------

pub(crate) fn u8_from_slice<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: &[u8],
) -> Local<'s, v8::Uint8Array> {
    crate::webidl::core::v8_util::uint8_array_from_slice(scope, bytes)
}

pub(crate) fn read_u8_vec(
    _scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
) -> Option<Vec<u8>> {
    crate::webidl::core::v8_util::bytes_from_buffer_source(v)
}

pub(crate) fn to_bytes_u8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'_, v8::Value>,
) -> Local<'s, v8::Uint8Array> {
    if let Some(buf) = read_u8_vec(scope, v) {
        return u8_from_slice(scope, &buf);
    }
    u8_from_slice(scope, &[])
}

pub(crate) fn encode_utf8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    s: &str,
) -> Local<'s, v8::Uint8Array> {
    u8_from_slice(scope, s.as_bytes())
}

pub(crate) fn decode_utf8(bytes: &[u8]) -> String {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(stripped).into_owned()
}

// ---------------------------------------------------------------------------
// Multipart FormData encode / decode
// ---------------------------------------------------------------------------

fn form_encode<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    fd: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Uint8Array>, String)> {
    let global = scope.get_current_context().global(scope);
    let base_boundary = super::fetch_stream::make_boundary(scope, global);
    let (out, boundary) =
        super::fetch_helpers::serialize_formdata_multipart(scope, fd.into(), &base_boundary);
    Some((
        u8_from_slice(scope, &out),
        format!("multipart/form-data; boundary={boundary}"),
    ))
}

fn unquote_param(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn extract_quoted_param(header: &str, key: &str) -> Option<String> {
    let lo = header.to_ascii_lowercase();
    let needle = format!("{key}=\"");
    let pos = lo.find(&needle)?;
    let start = pos + needle.len();
    let bytes = header.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            return Some(unquote_param(&header[start..i]));
        }
        i += 1;
    }
    None
}

fn extract_mime_param(ct: &str, want_key: &str) -> Option<String> {
    let mut parts = ct.split(';');
    let _essence = parts.next()?;
    for raw_param in parts {
        let p = raw_param.trim();
        let Some((k, v)) = p.split_once('=') else {
            continue;
        };
        if !k.trim().eq_ignore_ascii_case(want_key) {
            continue;
        }
        let v = v.trim();
        if let Some(qrest) = v.strip_prefix('"') {
            let mut out = String::new();
            let mut chars = qrest.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                } else if c == '"' {
                    break;
                } else {
                    out.push(c);
                }
            }
            return Some(out);
        }
        return Some(v.to_string());
    }
    None
}

fn form_from_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: &[u8],
    ct: &str,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let fdk = istr(scope, b"FormData");
    let fd_ctor = as_fn(global.get(scope, fdk.into())?)?;
    let fd = fd_ctor.new_instance(scope, &[])?;

    let essence = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if essence == "application/x-www-form-urlencoded" {
        let upk = istr(scope, b"URLSearchParams");
        let up_ctor = as_fn(global.get(scope, upk.into())?)?;
        // WHATWG urlencoded parser decodes UTF-8 without stripping BOM.
        let dec = String::from_utf8_lossy(bytes);
        let dec_js: Local<v8::Value> = v8::String::new(scope, &dec).unwrap().into();
        let usp = up_ctor.new_instance(scope, &[dec_js])?;
        let iter = as_obj(call_method(scope, usp, "entries", &[])?)?;
        let dk = istr(scope, b"done");
        let vk = istr(scope, b"value");
        const MAX_USP_FD_ENTRIES: usize = 65_536;
        let mut count = 0usize;
        loop {
            if (count & 0x3ff) == 0 && scope.is_execution_terminating() {
                return None;
            }
            if count >= MAX_USP_FD_ENTRIES {
                break;
            }
            count += 1;
            let step = as_obj(call_method(scope, iter, "next", &[])?)?;
            if step
                .get(scope, dk.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                break;
            }
            if let Some(pair) = step.get(scope, vk.into()).and_then(as_arr)
                && let (Some(k), Some(v)) = (pair.get_index(scope, 0), pair.get_index(scope, 1))
            {
                call_method(scope, fd, "append", &[k, v]);
            }
        }
        return Some(fd.into());
    }

    if essence != "multipart/form-data" {
        fail(scope, "Failed to fetch", None);
        return None;
    }
    let Some(boundary) = extract_mime_param(ct, "boundary").filter(|b| !b.is_empty()) else {
        fail(scope, "Failed to fetch", None);
        return None;
    };

    let delim = format!("--{boundary}");
    let delim_b = delim.as_bytes();
    let Some(first_pos) = bytes.windows(delim_b.len()).position(|w| w == delim_b) else {
        fail(scope, "Failed to parse multipart/form-data", None);
        return None;
    };
    let mut cur = &bytes[first_pos + delim_b.len()..];

    let fk = istr(scope, b"File");
    let file_ctor = global.get(scope, fk.into()).and_then(as_fn);

    loop {
        if let Some(after_close) = cur.strip_prefix(b"--") {
            let tail = after_close.trim_ascii_start();
            if tail.is_empty()
                || after_close.starts_with(b"\r\n")
                || after_close.starts_with(b" ")
                || after_close.starts_with(b"\t")
            {
                break;
            }
            fail(scope, "Failed to parse multipart/form-data", None);
            return None;
        }
        // RFC 2046 / 7578 transport padding: only SP / HTAB allowed before CRLF.
        let pad_len = cur.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
        cur = &cur[pad_len..];
        let Some(after_crlf) = cur.strip_prefix(b"\r\n") else {
            fail(scope, "Failed to parse multipart/form-data", None);
            return None;
        };
        cur = after_crlf;
        let Some(sep) = cur.windows(4).position(|w| w == b"\r\n\r\n") else {
            fail(scope, "Failed to parse multipart/form-data", None);
            return None;
        };
        if sep == 0 {
            fail(scope, "Failed to parse multipart/form-data", None);
            return None;
        }
        let head = decode_utf8(&cur[..sep]);
        let body_start = &cur[sep + 4..];
        let next_delim_pat = format!("\r\n--{boundary}");
        let next_delim_b = next_delim_pat.as_bytes();
        let Some(end_pos) = body_start
            .windows(next_delim_b.len())
            .position(|w| w == next_delim_b)
        else {
            fail(scope, "Failed to parse multipart/form-data", None);
            return None;
        };
        let content = &body_start[..end_pos];
        cur = &body_start[end_pos + next_delim_b.len()..];
        let cd_line = head
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("content-disposition:"));
        let Some(cd) = cd_line else {
            fail(scope, "Failed to parse multipart/form-data", None);
            return None;
        };
        let cd_val = cd.split_once(':').map(|(_, v)| v).unwrap_or("");
        let cd_type = cd_val
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if cd_type != "form-data" {
            fail(scope, "Failed to parse multipart/form-data", None);
            return None;
        }
        let Some(name) =
            extract_quoted_param(cd, "name").or_else(|| extract_mime_param(cd_val, "name"))
        else {
            fail(scope, "Failed to parse multipart/form-data", None);
            return None;
        };
        let name_js: Local<v8::Value> = v8::String::new(scope, &name).unwrap().into();
        if let Some(fname) =
            extract_quoted_param(cd, "filename").or_else(|| extract_mime_param(cd_val, "filename"))
        {
            let ftype = head
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("content-type:"))
                .and_then(|l| l.split_once(':'))
                .map(|(_, v)| v.trim().to_string())
                .unwrap_or_else(|| "text/plain".to_string());
            if let Some(fctor) = file_ctor {
                let chunks = v8::Array::new(scope, 1);
                let u8a = u8_from_slice(scope, content);
                chunks.set_index(scope, 0, u8a.into());
                let fn_s = if fname.is_empty() { "blob" } else { &fname };
                let fn_js: Local<v8::Value> = v8::String::new(scope, fn_s).unwrap().into();
                let opts = v8::Object::new(scope);
                let tk = istr(scope, b"type");
                let tv: Local<v8::Value> = v8::String::new(scope, &ftype).unwrap().into();
                opts.set(scope, tk.into(), tv);
                if let Some(fobj) = fctor.new_instance(scope, &[chunks.into(), fn_js, opts.into()])
                {
                    call_method(scope, fd, "append", &[name_js, fobj.into()]);
                }
            }
        } else {
            // Fetch §2.2.5 multipart/form-data: UTF-8 decode without BOM.
            let val_s = String::from_utf8_lossy(content);
            let val_js: Local<v8::Value> = v8::String::new(scope, &val_s).unwrap().into();
            call_method(scope, fd, "append", &[name_js, val_js]);
        }
    }
    Some(fd.into())
}

// ---------------------------------------------------------------------------
// Body extraction, stream, drain, consume, clone
// ---------------------------------------------------------------------------

pub(crate) fn make_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    body: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Object> {
    let rec = v8::Object::new(scope);
    let bk = istr(scope, b"body");
    let uk = istr(scope, b"used");
    let bv: Local<v8::Value> = body
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    rec.set(scope, bk.into(), bv);
    rec.set(scope, uk.into(), fv);
    rec
}

pub(crate) fn make_bytes_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: Local<'_, v8::Uint8Array>,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    set_istr(scope, o, b"bytes", bytes.into());
    o
}

/// Extract BodyInit -> `(Option<body_obj>, Option<implied_content_type>)`.
pub(crate) fn extract_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'_, v8::Value>,
    pre: &str,
) -> Option<(Option<Local<'s, v8::Object>>, Option<String>)> {
    if v.is_null_or_undefined() {
        return Some((None, None));
    }
    let global = scope.get_current_context().global(scope);
    if is_instance_of_global(scope, global, v, "ReadableStream") {
        let vo = as_obj(v)?;
        let lk = istr(scope, b"locked");
        if vo
            .get(scope, lk.into())
            .map(|x| x.boolean_value(scope))
            .unwrap_or(false)
        {
            fail(
                scope,
                "Cannot construct a body from a locked ReadableStream",
                Some(pre),
            );
            return None;
        }
        if crate::webidl::streams::streams_core::is_rs_disturbed(scope, vo) {
            fail(
                scope,
                "Cannot construct a body from a disturbed ReadableStream",
                Some(pre),
            );
            return None;
        }
        let body = v8::Object::new(scope);
        set_istr(scope, body, b"stream", v);
        return Some((Some(body), None));
    }
    if is_instance_of_global(scope, global, v, "Blob") {
        let vo = as_obj(v)?;
        let bytes = super::blob_form::blob_bytes_copy(scope, vo);
        let tk = istr(scope, b"type");
        let ct = vo
            .get(scope, tk.into())
            .filter(|t| t.is_string())
            .map(|t| t.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty());
        let u8a = u8_from_slice(scope, &bytes);
        return Some((Some(make_bytes_body(scope, u8a)), ct));
    }
    if v.is_array_buffer() || v.is_array_buffer_view() {
        let detached = if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(v) {
            ab.was_detached()
        } else if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(v) {
            view.buffer(scope).is_some_and(|ab| ab.was_detached())
        } else {
            false
        };
        if detached {
            fail(
                scope,
                "Cannot construct a body from a detached ArrayBuffer",
                Some(pre),
            );
            return None;
        }
        let u8a = to_bytes_u8(scope, v);
        return Some((Some(make_bytes_body(scope, u8a)), None));
    }
    if is_instance_of_global(scope, global, v, "FormData") {
        let fd = as_obj(v)?;
        let (u8a, ct) = form_encode(scope, fd)?;
        let is_empty = u8a.byte_length() == 0;
        let body = make_bytes_body(scope, u8a);
        if is_empty {
            let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
            set_istr(scope, body, b"emptyFormData", tv);
        }
        return Some((Some(body), Some(ct)));
    }
    if is_instance_of_global(scope, global, v, "URLSearchParams") {
        let usp = as_obj(v)?;
        let s = call_method(scope, usp, "toString", &[])?.to_rust_string_lossy(scope);
        let u8a = encode_utf8(scope, &s);
        return Some((
            Some(make_bytes_body(scope, u8a)),
            Some("application/x-www-form-urlencoded;charset=UTF-8".to_string()),
        ));
    }
    let s = dom_string(scope, v, pre)?;
    let u8a = encode_utf8(scope, &s);
    Some((
        Some(make_bytes_body(scope, u8a)),
        Some("text/plain;charset=UTF-8".to_string()),
    ))
}

pub(crate) fn is_disturbed(scope: &mut v8::PinScope<'_, '_>, rec: Local<v8::Object>) -> bool {
    let uk = istr(scope, b"used");
    if rec.get(scope, uk.into()).is_some_and(|v| v.is_true()) {
        return true;
    }
    let bk = istr(scope, b"body");
    let Some(body) = rec.get(scope, bk.into()).and_then(as_obj) else {
        return false;
    };
    let sk = istr(scope, b"stream");
    let Some(st) = body.get(scope, sk.into()).and_then(as_obj) else {
        return false;
    };
    crate::webidl::streams::streams_core::is_rs_disturbed(scope, st)
}

pub(crate) fn is_locked(scope: &mut v8::PinScope<'_, '_>, rec: Local<v8::Object>) -> bool {
    let bk = istr(scope, b"body");
    let Some(body) = rec.get(scope, bk.into()).and_then(as_obj) else {
        return false;
    };
    let sk = istr(scope, b"stream");
    let Some(st) = body.get(scope, sk.into()).and_then(as_obj) else {
        return false;
    };
    let lk = istr(scope, b"locked");
    st.get(scope, lk.into())
        .map(|v| v.is_true())
        .unwrap_or(false)
}

pub(crate) fn own_stream<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let bk = istr(scope, b"body");
    let Some(body) = rec.get(scope, bk.into()).and_then(as_obj) else {
        return Some(v8::null(scope).into());
    };
    let sk = istr(scope, b"stream");
    if let Some(st) = body.get(scope, sk.into()).filter(|v| !v.is_undefined()) {
        return Some(st);
    }
    let bytes_k = istr(scope, b"bytes");
    let bytes = body
        .get(scope, bytes_k.into())
        .unwrap_or_else(|| u8_from_slice(scope, &[]).into());
    let _ = body.delete(scope, bytes_k.into());
    let state = v8::Array::new(scope, 3);
    state.set_index(scope, 0, rec.into());
    state.set_index(scope, 1, bytes);
    state.set_index(scope, 2, v8::Boolean::new(scope, false).into());

    // Runtime-only callback (never snapshotted).
    let pull_fn = v8::Function::builder_raw(cb_body_stream_pull)
        .length(1)
        .data(state.into())
        .build(scope)?;
    let src = v8::Object::new(scope);
    let tk = istr(scope, b"type");
    let tv: Local<v8::Value> = istr(scope, b"bytes").into();
    src.set(scope, tk.into(), tv);
    let sig_k = istr(scope, b"__diting_abortSignal");
    if let Some(sig_o) = rec.get(scope, sig_k.into()).and_then(as_obj) {
        let start_fn = v8::Function::builder(
            |sc: &mut v8::PinScope<'_, '_>,
             args: v8::FunctionCallbackArguments<'_>,
             _rv: v8::ReturnValue<'_>| {
                let Some(sig) = as_obj(args.data()) else {
                    return;
                };
                let Some(ctrl) = as_obj(args.get(0)) else {
                    return;
                };
                let ab_k = istr(sc, b"aborted");
                let re_k = istr(sc, b"reason");
                if sig
                    .get(sc, ab_k.into())
                    .is_some_and(|v| v.boolean_value(sc))
                {
                    let reason = sig
                        .get(sc, re_k.into())
                        .unwrap_or_else(|| v8::undefined(sc).into());
                    v8::tc_scope!(let tc, sc);
                    let _ = call_method(tc, ctrl, "error", &[reason]);
                    return;
                }
                let pair = v8::Array::new(sc, 2);
                pair.set_index(sc, 0, ctrl.into());
                pair.set_index(sc, 1, sig.into());
                if let Some(on_ab) = v8::Function::builder(
                    |sc2: &mut v8::PinScope<'_, '_>,
                     args2: v8::FunctionCallbackArguments<'_>,
                     _rv2: v8::ReturnValue<'_>| {
                        let Ok(p) = Local::<v8::Array>::try_from(args2.data()) else {
                            return;
                        };
                        let Some(c) = p.get_index(sc2, 0).and_then(as_obj) else {
                            return;
                        };
                        let Some(s) = p.get_index(sc2, 1).and_then(as_obj) else {
                            return;
                        };
                        let rk = istr(sc2, b"reason");
                        let reason = s
                            .get(sc2, rk.into())
                            .unwrap_or_else(|| v8::undefined(sc2).into());
                        v8::tc_scope!(let tc2, sc2);
                        let _ = call_method(tc2, c, "error", &[reason]);
                    },
                )
                .data(pair.into())
                .build(sc)
                {
                    let ev = istr(sc, b"abort");
                    let opts = v8::Object::new(sc);
                    let ok = istr(sc, b"once");
                    let tr: Local<v8::Value> = v8::Boolean::new(sc, true).into();
                    opts.set(sc, ok.into(), tr);
                    let _ = call_method(
                        sc,
                        sig,
                        "addEventListener",
                        &[ev.into(), on_ab.into(), opts.into()],
                    );
                }
            },
        )
        .data(sig_o.into())
        .build(scope);
        if let Some(sf) = start_fn {
            set_istr(scope, src, b"start", sf.into());
        }
    }
    set_istr(scope, src, b"pull", pull_fn.into());

    let global = scope.get_current_context().global(scope);
    let rsk = istr(scope, b"ReadableStream");
    let rs_ctor = as_fn(global.get(scope, rsk.into())?)?;
    let stream = rs_ctor.new_instance(scope, &[src.into()])?;
    let clk = istr(scope, b"consumedLocked");
    if rec.get(scope, clk.into()).is_some_and(|v| v.is_true()) {
        // Body was already consumed or transferred: expose a locked/disturbed stream.
        let _ = call_method(scope, stream, "getReader", &[]);
    }
    body.set(scope, sk.into(), stream.into());
    Some(stream.into())
}

fn pack_drain_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: Local<'s, v8::Value>,
    wrap_null_proto: bool,
) -> Local<'s, v8::Value> {
    if !wrap_null_proto {
        return bytes;
    }
    let bk: Local<v8::Name> = istr(scope, b"b").into();
    v8::Object::with_prototype_and_properties(scope, v8::null(scope).into(), &[bk], &[bytes]).into()
}

fn drain_body_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
    wrap_null_proto: bool,
) -> Option<Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);
    let bk = istr(scope, b"body");
    let Some(body) = rec.get(scope, bk.into()).and_then(as_obj) else {
        let empty = u8_from_slice(scope, &[]);
        let packed = pack_drain_bytes(scope, empty.into(), wrap_null_proto);
        resolver.resolve(scope, packed);
        return Some(promise);
    };
    let bytes_k = istr(scope, b"bytes");
    if let Some(bytes) = body
        .get(scope, bytes_k.into())
        .filter(|v| !v.is_undefined())
    {
        let packed = pack_drain_bytes(scope, bytes, wrap_null_proto);
        resolver.resolve(scope, packed);
        return Some(promise);
    }
    let sk = istr(scope, b"stream");
    let Some(stream) = body.get(scope, sk.into()).and_then(as_obj) else {
        let empty = u8_from_slice(scope, &[]);
        let packed = pack_drain_bytes(scope, empty.into(), wrap_null_proto);
        resolver.resolve(scope, packed);
        return Some(promise);
    };
    let tc = std::pin::pin!(v8::TryCatch::new(scope));
    let mut tc = tc.init();
    let reader_v = call_method(&mut tc, stream, "getReader", &[]);
    if tc.has_caught() {
        let exc = tc.exception();
        diting_runtime::tc_reset_safe!(tc);
        if let Some(exc) = exc {
            resolver.reject(&tc, exc);
        }
        return Some(promise);
    }
    let Some(reader) = reader_v.and_then(as_obj) else {
        let empty = u8_from_slice(&mut tc, &[]);
        let packed = pack_drain_bytes(&mut tc, empty.into(), wrap_null_proto);
        resolver.resolve(&tc, packed);
        return Some(promise);
    };

    let global = tc.get_current_context().global(&tc);
    let rs_r = crate::webidl::streams::streams_core::rs_rec_priv(&mut tc, stream);
    let state = v8::Array::new(&tc, 6);
    state.set_index(&tc, 0, reader.into());
    state.set_index(&tc, 1, v8::Array::new(&tc, 0).into());
    state.set_index(&tc, 2, resolver.into());
    state.set_index(&tc, 3, v8::Boolean::new(&tc, wrap_null_proto).into());
    let rs_v: Local<v8::Value> = rs_r
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(&tc).into());
    state.set_index(&tc, 4, rs_v);

    let Some(step_fn) = v8::Function::builder_raw(cb_body_drain_step)
        .length(1)
        .data(state.into())
        .build(&tc)
    else {
        return Some(promise);
    };
    let Some(rej_fn) = v8::Function::builder_raw(cb_body_drain_reject)
        .length(1)
        .data(state.into())
        .build(&tc)
    else {
        return Some(promise);
    };
    state.set_index(&tc, 5, rej_fn.into());

    if let Some(r) = rs_r {
        let read_p =
            crate::webidl::streams::streams_reader::rs_read_internal_null_proto(&mut tc, global, r);
        if tc.has_caught() {
            let exc = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            if let Some(exc) = exc {
                resolver.reject(&tc, exc);
            }
            return Some(promise);
        }
        if let Some(read_p) = read_p {
            let _ = read_p.then2(&tc, step_fn, rej_fn);
        } else {
            let empty = u8_from_slice(&mut tc, &[]);
            let packed = pack_drain_bytes(&mut tc, empty.into(), wrap_null_proto);
            resolver.resolve(&tc, packed);
        }
    } else {
        let read_p = call_method(&mut tc, reader, "read", &[]);
        if tc.has_caught() {
            let exc = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            if let Some(exc) = exc {
                resolver.reject(&tc, exc);
            }
            return Some(promise);
        }
        if let Some(read_p) = read_p {
            if let Ok(pr) = Local::<v8::Promise>::try_from(read_p) {
                let _ = pr.then2(&tc, step_fn, rej_fn);
            } else if let Some(po) = as_obj(read_p) {
                let _ = call_method(&mut tc, po, "then", &[step_fn.into(), rej_fn.into()]);
                if tc.has_caught() {
                    let exc = tc.exception();
                    diting_runtime::tc_reset_safe!(tc);
                    if let Some(exc) = exc {
                        resolver.reject(&tc, exc);
                    }
                }
            } else {
                let empty = u8_from_slice(&mut tc, &[]);
                let packed = pack_drain_bytes(&mut tc, empty.into(), wrap_null_proto);
                resolver.resolve(&tc, packed);
            }
        } else {
            let empty = u8_from_slice(&mut tc, &[]);
            let packed = pack_drain_bytes(&mut tc, empty.into(), wrap_null_proto);
            resolver.resolve(&tc, packed);
        }
    }
    Some(promise)
}

pub(crate) fn drain_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Promise>> {
    drain_body_inner(scope, rec, false)
}

pub(crate) fn consume_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
    name: &str,
    cls: &str,
) -> Option<Local<'s, v8::Promise>> {
    let pre = format!("Failed to execute '{name}' on '{cls}'");
    if is_disturbed(scope, rec) {
        fail(scope, "body stream already read", Some(&pre));
        return None;
    }
    if is_locked(scope, rec) {
        fail(scope, "body stream is locked", Some(&pre));
        return None;
    }
    let bk = istr(scope, b"body");
    if rec
        .get(scope, bk.into())
        .map(|v| !v.is_null())
        .unwrap_or(false)
    {
        let uk = istr(scope, b"used");
        let clk = istr(scope, b"consumedLocked");
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        rec.set(scope, uk.into(), tv);
        rec.set(scope, clk.into(), tv);
    }
    drain_body_inner(scope, rec, true)
}

/// Tag: 0=arrayBuffer, 1=blob, 2=formData, 3=json, 4=text, 5=bytes.
pub(crate) fn attach_consume_finish<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    p: Local<'_, v8::Promise>,
    tag: i32,
    ct: &str,
    realm_win: Option<Local<'_, v8::Object>>,
    empty_fd: bool,
) -> Option<Local<'s, v8::Value>> {
    let data = v8::Array::new(scope, 4);
    data.set_index(scope, 0, v8::Integer::new(scope, tag).into());
    data.set_index(scope, 1, v8::String::new(scope, ct).unwrap().into());
    if let Some(rw) = realm_win {
        data.set_index(scope, 2, rw.into());
    }
    if empty_fd {
        data.set_index(scope, 3, v8::Boolean::new(scope, true).into());
    }
    let fin = v8::Function::builder_raw(cb_body_consume_finish)
        .length(1)
        .data(data.into())
        .build(scope)?;
    p.then(scope, fin).map(Into::into)
}

pub(crate) fn clone_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
    cls: &str,
) -> Result<Option<Local<'s, v8::Object>>, ()> {
    let pre = format!("Failed to execute 'clone' on '{cls}'");
    if is_disturbed(scope, rec) || is_locked(scope, rec) {
        fail(scope, &format!("{cls} body is already used"), Some(&pre));
        return Err(());
    }
    let bk = istr(scope, b"body");
    let Some(body) = rec.get(scope, bk.into()).and_then(as_obj) else {
        return Ok(None);
    };
    let sk = istr(scope, b"stream");
    let bytes_k = istr(scope, b"bytes");
    let has_stream = body
        .get(scope, sk.into())
        .map(|v| !v.is_undefined())
        .unwrap_or(false);
    if has_stream {
        let Some(st) = body.get(scope, sk.into()).and_then(as_obj) else {
            return Err(());
        };
        let global = scope.get_current_context().global(scope);
        let Some(teed) =
            crate::webidl::streams::streams_core::rs_tee_clone_branch2(scope, global, st)
                .or_else(|| call_method(scope, st, "tee", &[]).and_then(as_arr))
        else {
            return Err(());
        };
        let (Some(a), Some(b)) = (teed.get_index(scope, 0), teed.get_index(scope, 1)) else {
            return Err(());
        };
        let _ = body.delete(scope, bytes_k.into());
        body.set(scope, sk.into(), a);
        let out = v8::Object::new(scope);
        out.set(scope, sk.into(), b);
        return Ok(Some(out));
    }
    let bytes = body
        .get(scope, bytes_k.into())
        .and_then(|v| read_u8_vec(scope, v))
        .unwrap_or_default();
    let u8a = u8_from_slice(scope, &bytes);
    let cloned = make_bytes_body(scope, u8a);
    let efd_k = istr(scope, b"emptyFormData");
    if body.get(scope, efd_k.into()).is_some_and(|v| v.is_true()) {
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        set_istr(scope, cloned, b"emptyFormData", tv);
    }
    Ok(Some(cloned))
}

pub(crate) fn make_text_stream<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
    cls: &str,
) -> Option<Local<'s, v8::Value>> {
    let pre = format!("Failed to execute 'textStream' on '{cls}'");
    if is_disturbed(scope, rec) {
        fail(scope, "body stream already read", Some(&pre));
        return None;
    }
    if is_locked(scope, rec) {
        fail(scope, "body stream is locked", Some(&pre));
        return None;
    }
    let bk = istr(scope, b"body");
    let mut raw: Vec<u8> = Vec::new();
    if let Some(body) = rec.get(scope, bk.into()).and_then(as_obj) {
        let uk = istr(scope, b"used");
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        rec.set(scope, uk.into(), tv);
        let sk_s = istr(scope, b"stream");
        if let Some(st) = body
            .get(scope, sk_s.into())
            .filter(|v| !v.is_undefined())
            .and_then(as_obj)
        {
            let global = scope.get_current_context().global(scope);
            let tdsk = istr(scope, b"TextDecoderStream");
            let tds_ctor = as_fn(global.get(scope, tdsk.into())?)?;
            let tds = tds_ctor.new_instance(scope, &[])?;
            return call_method(scope, st, "pipeThrough", &[tds.into()]);
        }
        let bytes_k = istr(scope, b"bytes");
        if let Some(bv) = body
            .get(scope, bytes_k.into())
            .filter(|v| !v.is_undefined())
        {
            raw = read_u8_vec(scope, bv).unwrap_or_default();
        }
    }
    let text = decode_utf8(&raw);
    let text_js: Local<v8::Value> = v8::String::new(scope, &text).unwrap().into();
    let start_fn = v8::Function::builder_raw(cb_body_textstream_start)
        .length(1)
        .data(text_js)
        .build(scope)?;
    let src = v8::Object::new(scope);
    set_istr(scope, src, b"start", start_fn.into());
    let global = scope.get_current_context().global(scope);
    let rsk = istr(scope, b"ReadableStream");
    let rs_ctor = as_fn(global.get(scope, rsk.into())?)?;
    rs_ctor.new_instance(scope, &[src.into()]).map(Into::into)
}

pub(crate) fn follow_signal<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    given: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let ack = istr(scope, b"AbortController");
    let ac_ctor = as_fn(global.get(scope, ack.into())?)?;
    let ac = ac_ctor.new_instance(scope, &[])?;
    let abk = istr(scope, b"aborted");
    let rk = istr(scope, b"reason");
    let sk = istr(scope, b"signal");
    let dep_sig_v = ac.get(scope, sk.into())?;
    if given
        .get(scope, abk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        let reason = given
            .get(scope, rk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        call_method(scope, ac, "abort", &[reason]);
    } else if let Some(dep_sig) = as_obj(dep_sig_v) {
        // DOM §3.1: register as a dependent signal on native AbortSignal so `dep_sig`
        // aborts AFTER all event listeners on `given` have fired (even listeners added later).
        let sa_k = istr(scope, b"_signalAbort");
        let is_native_sig = given
            .get(scope, sa_k.into())
            .is_some_and(|v| v.is_function());
        if is_native_sig {
            let dk = istr(scope, b"_depSignals");
            let deps = match given.get(scope, dk.into()).and_then(as_arr) {
                Some(a) => a,
                None => {
                    let a = v8::Array::new(scope, 0);
                    let _ = given.define_own_property(
                        scope,
                        dk.into(),
                        a.into(),
                        v8::PropertyAttribute::DONT_ENUM,
                    );
                    a
                }
            };
            let len = deps.length();
            deps.set_index(scope, len, dep_sig.into());
        } else {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, ac.into());
            pair.set_index(scope, 1, given.into());
            if let Some(cb) = v8::Function::builder_raw(cb_follow_signal_abort)
                .length(0)
                .data(pair.into())
                .build(scope)
            {
                let ev_k: Local<v8::Value> = istr(scope, b"abort").into();
                let opts = v8::Object::new(scope);
                let ok = istr(scope, b"once");
                let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
                opts.set(scope, ok.into(), tv);
                call_method(
                    scope,
                    given,
                    "addEventListener",
                    &[ev_k, cb.into(), opts.into()],
                );
            }
        }
    }
    Some(dep_sig_v)
}

// ---------------------------------------------------------------------------
// Runtime Callbacks
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_body_stream_pull(scope, args) -> Option<()> {
    let state = as_arr(args.data())?;
    let ctrl = as_obj(args.get(0))?;
    if let Some(rec) = idx_obj(scope, state, 0) {
        let uk = istr(scope, b"used");
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        rec.set(scope, uk.into(), tv);
    }
    let sent = idx_bool(scope, state, 2);
    if !sent {
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        state.set_index(scope, 2, tv);
        if let Some(raw) = state
            .get_index(scope, 1)
            .and_then(|v| read_u8_vec(scope, v))
            && !raw.is_empty() {
                let copy = u8_from_slice(scope, &raw);
                call_method(scope, ctrl, "enqueue", &[copy.into()]);
            }
    }
    call_method(scope, ctrl, "close", &[]);
    let brk = istr(scope, b"byobRequest");
    if let Some(br) = ctrl.get(scope, brk.into()).and_then(as_obj) {
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        call_method(scope, br, "respond", &[zero]);
    }
});

webidl_cb!(fn cb_body_textstream_start(scope, args) -> Option<()> {
    let ctrl = as_obj(args.get(0))?;
    let text = args.data();
    if let Ok(s) = Local::<v8::String>::try_from(text)
        && s.length() > 0 {
            call_method(scope, ctrl, "enqueue", &[text]);
        }
    call_method(scope, ctrl, "close", &[]);
});

webidl_cb!(fn cb_body_drain_reject(scope, args) -> Option<()> {
    let state = as_arr(args.data())?;
    if let Some(resolver) = crate::webidl::core::v8_util::own_index(scope, state, 2)
        .and_then(crate::webidl::crypto::crypto_keys::as_resolver)
    {
        resolver.reject(scope, args.get(0));
    }
});

webidl_cb!(fn cb_body_drain_step(scope, args) {
    let Some(state) = as_arr(args.data()) else {
        return;
    };
    let Some(resolver) = crate::webidl::core::v8_util::own_index(scope, state, 2)
        .and_then(crate::webidl::crypto::crypto_keys::as_resolver)
    else {
        return;
    };
    let wrap_null_proto = idx_bool(scope, state, 3);
    let Some(r) = as_obj(args.get(0)) else {
        let msg = v8::String::new(
            scope,
            "Failed to read body stream: chunk is not a Uint8Array.",
        )
        .unwrap();
        let err = v8::Exception::type_error(scope, msg);
        resolver.reject(scope, err);
        return;
    };
    let dk = istr(scope, b"done");
    let vk = istr(scope, b"value");
    let Some(chunks) = idx_arr(scope, state, 1) else {
        return;
    };
    if r.get(scope, dk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        let mut all: Vec<u8> = Vec::new();
        for i in 0..chunks.length() {
            if let Some(c) = chunks
                .get_index(scope, i)
                .and_then(|v| read_u8_vec(scope, v))
            {
                all.extend_from_slice(&c);
            }
        }
        let out = u8_from_slice(scope, &all);
        let packed = pack_drain_bytes(scope, out.into(), wrap_null_proto);
        resolver.resolve(scope, packed);
        return;
    }
    let val = r
        .get(scope, vk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    if !val.is_uint8_array() {
        let msg = v8::String::new(
            scope,
            "Failed to read body stream: chunk is not a Uint8Array.",
        )
        .unwrap();
        let err = v8::Exception::type_error(scope, msg);
        if let Some(reader) = idx_obj(scope, state, 0) {
            let _ = call_method(scope, reader, "cancel", &[err]);
        }
        resolver.reject(scope, err);
        return;
    }
    let len = chunks.length();
    chunks.set_index(scope, len, val);
    let Some(rej_fn) = idx_fn(scope, state, 5) else {
        return;
    };
    let Some(step_fn) = v8::Function::builder_raw(cb_body_drain_step)
        .length(1)
        .data(state.into())
        .build(scope)
    else {
        return;
    };
    if let Some(rs_r) = idx_arr(scope, state, 4) {
        let global = scope.get_current_context().global(scope);
        if let Some(read_p) =
            crate::webidl::streams::streams_reader::rs_read_internal_null_proto(scope, global, rs_r)
        {
            let _ = read_p.then2(scope, step_fn, rej_fn);
        }
        return;
    }
    let Some(reader) = idx_obj(scope, state, 0) else {
        return;
    };
    if let Some(read_p) = call_method(scope, reader, "read", &[]) {
        if let Ok(pr) = Local::<v8::Promise>::try_from(read_p) {
            let _ = pr.then2(scope, step_fn, rej_fn);
        } else if let Some(po) = as_obj(read_p) {
            call_method(scope, po, "then", &[step_fn.into(), rej_fn.into()]);
        }
    }
});

webidl_cb!(fn cb_body_consume_finish(scope, args, mut rv) -> Option<()> {
    let data = as_arr(args.data())?;
    let tag = idx_i32(scope, data, 0).unwrap_or(0);
    let ct = idx_str_lossy(scope, data, 1).unwrap_or_default();
    let realm_win = idx_obj(scope, data, 2);
    let empty_fd = idx_bool(scope, data, 3);
    let raw_arg = args.get(0);
    let bytes_val = if raw_arg.is_uint8_array() {
        raw_arg
    } else if let Some(bo) = as_obj(raw_arg) {
        let bk = istr(scope, b"b");
        bo.get(scope, bk.into()).unwrap_or(raw_arg)
    } else {
        raw_arg
    };
    let bytes = read_u8_vec(scope, bytes_val).unwrap_or_default();
    match tag {
        0 => {
            // arrayBuffer — allocate in the receiver's realm when it came from an iframe.
            if let Some(rw) = realm_win {
                let global = scope.get_current_context().global(scope);
                if let Some(ctx) = crate::webidl::iframe::iframe_context::ensure_child_context_for_win(
                    scope, global, rw,
                ) {
                    let ab_g = {
                        v8::scope!(let hs, scope);
                        let cscope = &mut v8::ContextScope::new(hs, ctx);
                        let ab = v8::ArrayBuffer::new(cscope, bytes.len());
                        if !bytes.is_empty() {
                            let store = ab.get_backing_store();
                            for (i, &b) in bytes.iter().enumerate() {
                                store[i].set(b);
                            }
                        }
                        v8::Global::new(cscope, ab)
                    };
                    let ab_l = Local::new(scope, &ab_g);
                    rv.set(ab_l.into());
                    return None;
                }
            }
            let ab = v8::ArrayBuffer::new(scope, bytes.len());
            if !bytes.is_empty() {
                let store = ab.get_backing_store();
                for (i, &b) in bytes.iter().enumerate() {
                    store[i].set(b);
                }
            }
            rv.set(ab.into());
        }
        1 => {
            // blob (Fetch §5.2 package data: serialize extracted MIME type verbatim)
            let global = scope.get_current_context().global(scope);
            let bk = istr(scope, b"Blob");
            let bctor_opt = realm_win
                .and_then(|rw| rw.get(scope, bk.into()).and_then(as_fn))
                .or_else(|| global.get(scope, bk.into()).and_then(as_fn));
            if let Some(bctor) = bctor_opt {
                let parts_a = v8::Array::new(scope, 1);
                let u8a = u8_from_slice(scope, &bytes);
                parts_a.set_index(scope, 0, u8a.into());
                let opts = v8::Object::new(scope);
                let tk = istr(scope, b"type");
                let ser_ct = super::fetch_helpers::extract_and_serialize_mime_type(&ct);
                let tv: Local<v8::Value> = v8::String::new(scope, &ser_ct).unwrap().into();
                opts.set(scope, tk.into(), tv);
                let exact_v: Local<v8::Value> = v8::Boolean::new(scope, true).into();
                crate::webidl::core::v8_util::priv_set(
                    scope,
                    opts,
                    b"diting#blobExactMime",
                    exact_v,
                );
                rv_opt(&mut rv, bctor.new_instance(scope, &[parts_a.into(), opts.into()]));
            }
        }
        2 => {
            // formData
            if bytes.is_empty() && empty_fd {
                let essence = ct
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if essence == "multipart/form-data"
                    && extract_mime_param(&ct, "boundary").is_some_and(|b| !b.is_empty())
                {
                    let global = scope.get_current_context().global(scope);
                    let fdk = istr(scope, b"FormData");
                    if let Some(fd_ctor) = global.get(scope, fdk.into()).and_then(as_fn) {
                        rv_opt(&mut rv, fd_ctor.new_instance(scope, &[]));
                        return None;
                    }
                }
            }
            rv_opt(&mut rv, form_from_bytes(scope, &bytes, &ct));
        }
        3 => {
            // json
            let dec = decode_utf8(&bytes);
            let js_s = v8::String::new(scope, &dec).unwrap();
            rv_opt(&mut rv, v8::json::parse(scope, js_s));
        }
        4 => {
            // text
            let dec = decode_utf8(&bytes);
            rv.set(v8::String::new(scope, &dec).unwrap().into());
        }
        5 => {
            // bytes — allocate Uint8Array in the receiver's realm when it came from an iframe.
            if let Some(rw) = realm_win {
                let global = scope.get_current_context().global(scope);
                if let Some(ctx) = crate::webidl::iframe::iframe_context::ensure_child_context_for_win(
                    scope, global, rw,
                ) {
                    let u8_g = {
                        v8::scope!(let hs, scope);
                        let cscope = &mut v8::ContextScope::new(hs, ctx);
                        let u8a = u8_from_slice(cscope, &bytes);
                        v8::Global::new(cscope, u8a)
                    };
                    let u8_l = Local::new(scope, &u8_g);
                    rv.set(u8_l.into());
                    return None;
                }
            }
            let u8a = u8_from_slice(scope, &bytes);
            rv.set(u8a.into());
        }
        _ => {}
    }
});

webidl_cb!(fn cb_follow_signal_abort(scope, args) -> Option<()> {
    let pair = as_arr(args.data())?;
    let (Some(ac), Some(given)) = (idx_obj(scope, pair, 0), idx_obj(scope, pair, 1)) else {
        return None;
    };
    let rk = istr(scope, b"reason");
    let reason = given
        .get(scope, rk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    call_method(scope, ac, "abort", &[reason]);
});

/// Wrap `src_stream` in a fresh `ReadableStream` that immediately locks `src_stream`
/// via `getReader()`. When `clone_abv` is true (for `Response.clone()` branch 2),
/// any `ArrayBufferView` chunk is cloned with `structuredClone` so branch 1 and
/// branch 2 never alias the same backing `ArrayBuffer`.
pub(crate) fn proxy_readable_stream<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    src_stream: Local<'_, v8::Object>,
    clone_abv: bool,
) -> Option<Local<'s, v8::Object>> {
    let reader = call_method(scope, src_stream, "getReader", &[]).and_then(as_obj)?;
    let state = v8::Array::new(scope, 2);
    state.set_index(scope, 0, reader.into());
    state.set_index(scope, 1, v8::Boolean::new(scope, clone_abv).into());
    let pull_fn = v8::Function::builder_raw(cb_body_proxy_pull)
        .length(1)
        .data(state.into())
        .build(scope)?;
    let cancel_fn = v8::Function::builder_raw(cb_body_proxy_cancel)
        .length(1)
        .data(state.into())
        .build(scope)?;
    let src = v8::Object::new(scope);
    let pk = istr(scope, b"pull");
    let ck = istr(scope, b"cancel");
    src.set(scope, pk.into(), pull_fn.into());
    src.set(scope, ck.into(), cancel_fn.into());
    let rsk = istr(scope, b"ReadableStream");
    let rs_ctor = as_fn(global.get(scope, rsk.into())?)?;
    rs_ctor.new_instance(scope, &[src.into()])
}

webidl_cb!(fn cb_body_proxy_pull(scope, args, mut rv) {
    let Some(state) = as_arr(args.data()) else {
        return;
    };
    let Some(reader) = idx_obj(scope, state, 0) else {
        return;
    };
    let clone_abv = idx_bool(scope, state, 1);
    let ctrl = args.get(0);
    let Some(read_p) = call_method(scope, reader, "read", &[])
        .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
    else {
        return;
    };
    let step_data = v8::Array::new(scope, 2);
    step_data.set_index(scope, 0, ctrl);
    step_data.set_index(scope, 1, v8::Boolean::new(scope, clone_abv).into());
    if let Some(step_fn) = v8::Function::builder_raw(cb_body_proxy_step)
        .length(1)
        .data(step_data.into())
        .build(scope)
    {
        rv_opt(&mut rv, read_p.then(scope, step_fn));
    }
});

webidl_cb!(fn cb_body_proxy_step(scope, args) -> Option<()> {
    let step_data = as_arr(args.data())?;
    let ctrl = idx_obj(scope, step_data, 0)?;
    let clone_abv = idx_bool(scope, step_data, 1);
    let res = as_obj(args.get(0))?;
    let dk = istr(scope, b"done");
    if res
        .get(scope, dk.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        let _ = call_method(scope, ctrl, "close", &[]);
        return None;
    }
    let vk = istr(scope, b"value");
    let mut val = res
        .get(scope, vk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    if clone_abv && val.is_array_buffer_view() {
        let global = scope.get_current_context().global(scope);
        let sck = istr(scope, b"structuredClone");
        if let Some(sc_fn) = global.get(scope, sck.into()).and_then(as_fn) {
            v8::tc_scope!(let tc, scope);
            if let Some(cloned) = sc_fn.call(tc, global.into(), &[val]) {
                if !tc.has_caught() {
                    val = cloned;
                } else {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    }
    let _ = call_method(scope, ctrl, "enqueue", &[val]);
});

webidl_cb!(fn cb_body_proxy_cancel(scope, args, mut rv) -> Option<()> {
    let state = as_arr(args.data())?;
    if let Some(reader) = idx_obj(scope, state, 0) {
        rv_opt(&mut rv, call_method(scope, reader, "cancel", &[args.get(0)]));
    }
});

/// Post-construction fixup for `new Request(input, init)`:
/// 1. Reject `RequestInit.window` unless `null` or `undefined`.
/// 2. When `new Request(req)` consumed `req`'s body (`!was_used && now_used`),
///    give the new `Request` its own fresh stream/body object while keeping
///    `req`'s body locked and disturbed.
pub(crate) fn req_ctor_post_fixup(
    scope: &mut v8::PinScope<'_, '_>,
    init_v: Local<'_, v8::Value>,
    from_rec: Option<Local<'_, v8::Object>>,
    was_used: bool,
) {
    let uk = istr(scope, b"used");
    if !init_v.is_null_or_undefined()
        && (init_v.is_object() || init_v.is_function())
        && let Some(io) = as_obj(init_v)
    {
        let wk = istr(scope, b"window");
        let Some(wv) = io.get(scope, wk.into()) else {
            if let Some(fr) = from_rec.filter(|_| !was_used) {
                let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
                fr.set(scope, uk.into(), fv);
            }
            return;
        };
        if !wv.is_null_or_undefined() {
            if let Some(fr) = from_rec.filter(|_| !was_used) {
                let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
                fr.set(scope, uk.into(), fv);
            }
            fail(
                scope,
                "'window' option can only be set to null.",
                Some("Failed to construct 'Request'"),
            );
            return;
        }
    }
    let Some(fr) = from_rec.filter(|_| !was_used) else {
        return;
    };
    let now_used = fr
        .get(scope, uk.into())
        .is_some_and(|v| v.boolean_value(scope));
    if !now_used {
        return;
    }
    let bk = istr(scope, b"body");
    let Some(fb) = fr.get(scope, bk.into()).and_then(as_obj) else {
        return;
    };
    let sk = istr(scope, b"stream");
    let global = scope.get_current_context().global(scope);
    if let Some(old_st) = fb
        .get(scope, sk.into())
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
    {
        if let Some(new_st) = proxy_readable_stream(scope, global, old_st, false) {
            fb.set(scope, sk.into(), new_st.into());
            let old_wrap = v8::Object::new(scope);
            old_wrap.set(scope, sk.into(), old_st.into());
            fr.set(scope, bk.into(), old_wrap.into());
        }
    } else {
        let empty = u8_from_slice(scope, &[]);
        let old_body = make_bytes_body(scope, empty);
        fr.set(scope, bk.into(), old_body.into());
        let clk = istr(scope, b"consumedLocked");
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        fr.set(scope, clk.into(), tv);
    }
}
