//! Fetch `Body` extraction, consumption, ReadableStream pumping, multipart
//! FormData codec, and AbortSignal forwarding (Phase C3c-3).

use super::convert::{dom_string, fail};
use super::finalize_window::RawCb;
use super::value_families::{call_method, is_instance_of_global};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(crate) fn fetchbody_external_refs() -> Vec<RawCb> {
    vec![
        cb_body_stream_pull,
        cb_body_textstream_start,
        cb_body_drain_step,
        cb_body_consume_finish,
        cb_follow_signal_abort,
        cb_body_proxy_pull,
        cb_body_proxy_cancel,
        cb_body_proxy_step,
    ]
}

// ---------------------------------------------------------------------------
// Low-level Uint8Array / UTF-8 helpers
// ---------------------------------------------------------------------------

pub(super) fn u8_from_slice<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: &[u8],
) -> Local<'s, v8::Uint8Array> {
    super::v8_util::uint8_array_from_slice(scope, bytes)
}

pub(super) fn read_u8_vec(
    _scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
) -> Option<Vec<u8>> {
    super::v8_util::bytes_from_buffer_source(v)
}

pub(super) fn to_bytes_u8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'_, v8::Value>,
) -> Local<'s, v8::Uint8Array> {
    if let Some(buf) = read_u8_vec(scope, v) {
        return u8_from_slice(scope, &buf);
    }
    u8_from_slice(scope, &[])
}

pub(super) fn encode_utf8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    s: &str,
) -> Local<'s, v8::Uint8Array> {
    u8_from_slice(scope, s.as_bytes())
}

pub(super) fn decode_utf8(bytes: &[u8]) -> String {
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
    let base_boundary = super::fetch_stream_d1l::make_boundary(scope, global);
    let (out, boundary) =
        super::fetch_helpers_d1j::serialize_formdata_multipart(scope, fd.into(), &base_boundary);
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
    let fdk = v8::String::new(scope, "FormData").unwrap();
    let fd_ctor = Local::<v8::Function>::try_from(global.get(scope, fdk.into())?).ok()?;
    let fd = fd_ctor.new_instance(scope, &[])?;

    let essence = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if essence == "application/x-www-form-urlencoded" {
        let upk = v8::String::new(scope, "URLSearchParams").unwrap();
        let up_ctor = Local::<v8::Function>::try_from(global.get(scope, upk.into())?).ok()?;
        // WHATWG urlencoded parser decodes UTF-8 without stripping BOM.
        let dec = String::from_utf8_lossy(bytes);
        let dec_js: Local<v8::Value> = v8::String::new(scope, &dec).unwrap().into();
        let usp = up_ctor.new_instance(scope, &[dec_js])?;
        let iter = Local::<v8::Object>::try_from(call_method(scope, usp, "entries", &[])?).ok()?;
        let dk = v8::String::new(scope, "done").unwrap();
        let vk = v8::String::new(scope, "value").unwrap();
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
            let step =
                Local::<v8::Object>::try_from(call_method(scope, iter, "next", &[])?).ok()?;
            if step
                .get(scope, dk.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                break;
            }
            if let Some(pair) = step
                .get(scope, vk.into())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if let (Some(k), Some(v)) = (pair.get_index(scope, 0), pair.get_index(scope, 1)) {
                    call_method(scope, fd, "append", &[k, v]);
                }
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

    let fk = v8::String::new(scope, "File").unwrap();
    let file_ctor = global
        .get(scope, fk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());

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
                .unwrap_or_default();
            if let Some(fctor) = file_ctor {
                let chunks = v8::Array::new(scope, 1);
                let u8a = u8_from_slice(scope, content);
                chunks.set_index(scope, 0, u8a.into());
                let fn_s = if fname.is_empty() { "blob" } else { &fname };
                let fn_js: Local<v8::Value> = v8::String::new(scope, fn_s).unwrap().into();
                let opts = v8::Object::new(scope);
                let tk = v8::String::new(scope, "type").unwrap();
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

pub(super) fn make_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    body: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Object> {
    let rec = v8::Object::new(scope);
    let bk = v8::String::new(scope, "body").unwrap();
    let uk = v8::String::new(scope, "used").unwrap();
    let bv: Local<v8::Value> = body
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    rec.set(scope, bk.into(), bv);
    rec.set(scope, uk.into(), fv);
    rec
}

pub(super) fn make_bytes_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: Local<'_, v8::Uint8Array>,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    let bk = v8::String::new(scope, "bytes").unwrap();
    o.set(scope, bk.into(), bytes.into());
    o
}

/// Extract BodyInit -> `(Option<body_obj>, Option<implied_content_type>)`.
pub(super) fn extract_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'_, v8::Value>,
    pre: &str,
) -> Option<(Option<Local<'s, v8::Object>>, Option<String>)> {
    if v.is_null_or_undefined() {
        return Some((None, None));
    }
    let global = scope.get_current_context().global(scope);
    if is_instance_of_global(scope, global, v, "ReadableStream") {
        let Ok(vo) = Local::<v8::Object>::try_from(v) else {
            return None;
        };
        let lk = v8::String::new(scope, "locked").unwrap();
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
        if super::streams_d1k::is_rs_disturbed(scope, vo) {
            fail(
                scope,
                "Cannot construct a body from a disturbed ReadableStream",
                Some(pre),
            );
            return None;
        }
        let body = v8::Object::new(scope);
        let sk = v8::String::new(scope, "stream").unwrap();
        body.set(scope, sk.into(), v);
        return Some((Some(body), None));
    }
    if is_instance_of_global(scope, global, v, "Blob") {
        let Ok(vo) = Local::<v8::Object>::try_from(v) else {
            return None;
        };
        let bk = v8::String::new(scope, "_bytes").unwrap();
        let tk = v8::String::new(scope, "type").unwrap();
        let bytes = vo
            .get(scope, bk.into())
            .and_then(|b| read_u8_vec(scope, b))
            .unwrap_or_default();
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
        let Ok(fd) = Local::<v8::Object>::try_from(v) else {
            return None;
        };
        let (u8a, ct) = form_encode(scope, fd)?;
        return Some((Some(make_bytes_body(scope, u8a)), Some(ct)));
    }
    if is_instance_of_global(scope, global, v, "URLSearchParams") {
        let Ok(usp) = Local::<v8::Object>::try_from(v) else {
            return None;
        };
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

pub(super) fn is_disturbed(scope: &mut v8::PinScope<'_, '_>, rec: Local<v8::Object>) -> bool {
    let uk = v8::String::new(scope, "used").unwrap();
    if rec.get(scope, uk.into()).is_some_and(|v| v.is_true()) {
        return true;
    }
    let bk = v8::String::new(scope, "body").unwrap();
    let Some(body) = rec
        .get(scope, bk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let sk = v8::String::new(scope, "stream").unwrap();
    let Some(st) = body
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    super::streams_d1k::is_rs_disturbed(scope, st)
}

pub(super) fn is_locked(scope: &mut v8::PinScope<'_, '_>, rec: Local<v8::Object>) -> bool {
    let bk = v8::String::new(scope, "body").unwrap();
    let Some(body) = rec
        .get(scope, bk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let sk = v8::String::new(scope, "stream").unwrap();
    let Some(st) = body
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let lk = v8::String::new(scope, "locked").unwrap();
    st.get(scope, lk.into())
        .map(|v| v.is_true())
        .unwrap_or(false)
}

pub(super) fn own_stream<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let bk = v8::String::new(scope, "body").unwrap();
    let Some(body) = rec
        .get(scope, bk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return Some(v8::null(scope).into());
    };
    let sk = v8::String::new(scope, "stream").unwrap();
    if let Some(st) = body.get(scope, sk.into()).filter(|v| !v.is_undefined()) {
        return Some(st);
    }
    let bytes_k = v8::String::new(scope, "bytes").unwrap();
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
    let tk = v8::String::new(scope, "type").unwrap();
    let tv: Local<v8::Value> = v8::String::new(scope, "bytes").unwrap().into();
    src.set(scope, tk.into(), tv);
    let pk = v8::String::new(scope, "pull").unwrap();
    src.set(scope, pk.into(), pull_fn.into());

    let global = scope.get_current_context().global(scope);
    let rsk = v8::String::new(scope, "ReadableStream").unwrap();
    let rs_ctor = Local::<v8::Function>::try_from(global.get(scope, rsk.into())?).ok()?;
    let stream = rs_ctor.new_instance(scope, &[src.into()])?;
    let clk = v8::String::new(scope, "consumedLocked").unwrap();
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
    let bk: Local<v8::Name> = v8::String::new(scope, "b").unwrap().into();
    v8::Object::with_prototype_and_properties(scope, v8::null(scope).into(), &[bk], &[bytes]).into()
}

fn drain_body_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
    wrap_null_proto: bool,
) -> Option<Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);
    let bk = v8::String::new(scope, "body").unwrap();
    let Some(body) = rec
        .get(scope, bk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        let empty = u8_from_slice(scope, &[]);
        let packed = pack_drain_bytes(scope, empty.into(), wrap_null_proto);
        resolver.resolve(scope, packed);
        return Some(promise);
    };
    let bytes_k = v8::String::new(scope, "bytes").unwrap();
    if let Some(bytes) = body
        .get(scope, bytes_k.into())
        .filter(|v| !v.is_undefined())
    {
        let packed = pack_drain_bytes(scope, bytes, wrap_null_proto);
        resolver.resolve(scope, packed);
        return Some(promise);
    }
    let sk = v8::String::new(scope, "stream").unwrap();
    let Some(stream) = body
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        let empty = u8_from_slice(scope, &[]);
        let packed = pack_drain_bytes(scope, empty.into(), wrap_null_proto);
        resolver.resolve(scope, packed);
        return Some(promise);
    };
    let tc = std::pin::pin!(v8::TryCatch::new(scope));
    let mut tc = tc.init();
    let reader_v = call_method(&mut tc, stream, "getReader", &[]);
    if tc.has_caught() {
        if let Some(exc) = tc.exception() {
            resolver.reject(&tc, exc);
        }
        return Some(promise);
    }
    let Some(reader) = reader_v.and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        let empty = u8_from_slice(&mut tc, &[]);
        let packed = pack_drain_bytes(&mut tc, empty.into(), wrap_null_proto);
        resolver.resolve(&tc, packed);
        return Some(promise);
    };

    let global = tc.get_current_context().global(&tc);
    let rs_r = super::streams_d1k::rs_rec_priv(&mut tc, stream);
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
        if let Some(read_p) =
            super::streams_reader_d1k::rs_read_internal_null_proto(&mut tc, global, r)
        {
            let _ = read_p.then2(&tc, step_fn, rej_fn);
        }
    } else if let Some(read_p) = call_method(&mut tc, reader, "read", &[]) {
        if let Ok(pr) = Local::<v8::Promise>::try_from(read_p) {
            let _ = pr.then2(&tc, step_fn, rej_fn);
        } else if let Ok(po) = Local::<v8::Object>::try_from(read_p) {
            call_method(&mut tc, po, "then", &[step_fn.into(), rej_fn.into()]);
        }
    }
    Some(promise)
}

pub(super) fn drain_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Promise>> {
    drain_body_inner(scope, rec, false)
}

pub(super) fn consume_body<'s>(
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
    let bk = v8::String::new(scope, "body").unwrap();
    if rec
        .get(scope, bk.into())
        .map(|v| !v.is_null())
        .unwrap_or(false)
    {
        let uk = v8::String::new(scope, "used").unwrap();
        let clk = v8::String::new(scope, "consumedLocked").unwrap();
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        rec.set(scope, uk.into(), tv);
        rec.set(scope, clk.into(), tv);
    }
    drain_body_inner(scope, rec, true)
}

/// Tag: 0=arrayBuffer, 1=blob, 2=formData, 3=json, 4=text, 5=bytes.
pub(super) fn attach_consume_finish<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    p: Local<'_, v8::Promise>,
    tag: i32,
    ct: &str,
) -> Option<Local<'s, v8::Value>> {
    let data = v8::Array::new(scope, 2);
    data.set_index(scope, 0, v8::Integer::new(scope, tag).into());
    data.set_index(scope, 1, v8::String::new(scope, ct).unwrap().into());
    let fin = v8::Function::builder_raw(cb_body_consume_finish)
        .length(1)
        .data(data.into())
        .build(scope)?;
    p.then(scope, fin).map(Into::into)
}

pub(super) fn clone_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
    cls: &str,
) -> Result<Option<Local<'s, v8::Object>>, ()> {
    let pre = format!("Failed to execute 'clone' on '{cls}'");
    if is_disturbed(scope, rec) || is_locked(scope, rec) {
        fail(scope, &format!("{cls} body is already used"), Some(&pre));
        return Err(());
    }
    let bk = v8::String::new(scope, "body").unwrap();
    let Some(body) = rec
        .get(scope, bk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return Ok(None);
    };
    let sk = v8::String::new(scope, "stream").unwrap();
    let bytes_k = v8::String::new(scope, "bytes").unwrap();
    let has_stream = body
        .get(scope, sk.into())
        .map(|v| !v.is_undefined())
        .unwrap_or(false);
    if has_stream {
        let Some(st) = body
            .get(scope, sk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return Err(());
        };
        let global = scope.get_current_context().global(scope);
        let Some(teed) =
            super::streams_d1k::rs_tee_clone_branch2(scope, global, st).or_else(|| {
                call_method(scope, st, "tee", &[])
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            })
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
    Ok(Some(make_bytes_body(scope, u8a)))
}

pub(super) fn make_text_stream<'s>(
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
    let bk = v8::String::new(scope, "body").unwrap();
    let mut raw: Vec<u8> = Vec::new();
    if let Some(body) = rec
        .get(scope, bk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let uk = v8::String::new(scope, "used").unwrap();
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        rec.set(scope, uk.into(), tv);
        let sk_s = v8::String::new(scope, "stream").unwrap();
        if let Some(st) = body
            .get(scope, sk_s.into())
            .filter(|v| !v.is_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let global = scope.get_current_context().global(scope);
            let tdsk = v8::String::new(scope, "TextDecoderStream").unwrap();
            let tds_ctor = Local::<v8::Function>::try_from(global.get(scope, tdsk.into())?).ok()?;
            let tds = tds_ctor.new_instance(scope, &[])?;
            return call_method(scope, st, "pipeThrough", &[tds.into()]);
        }
        let bytes_k = v8::String::new(scope, "bytes").unwrap();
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
    let sk = v8::String::new(scope, "start").unwrap();
    src.set(scope, sk.into(), start_fn.into());
    let global = scope.get_current_context().global(scope);
    let rsk = v8::String::new(scope, "ReadableStream").unwrap();
    let rs_ctor = Local::<v8::Function>::try_from(global.get(scope, rsk.into())?).ok()?;
    rs_ctor.new_instance(scope, &[src.into()]).map(Into::into)
}

pub(super) fn follow_signal<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    given: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let ack = v8::String::new(scope, "AbortController").unwrap();
    let ac_ctor = Local::<v8::Function>::try_from(global.get(scope, ack.into())?).ok()?;
    let ac = ac_ctor.new_instance(scope, &[])?;
    let abk = v8::String::new(scope, "aborted").unwrap();
    let rk = v8::String::new(scope, "reason").unwrap();
    if given
        .get(scope, abk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        let reason = given
            .get(scope, rk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        call_method(scope, ac, "abort", &[reason]);
    } else {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, ac.into());
        pair.set_index(scope, 1, given.into());
        if let Some(cb) = v8::Function::builder_raw(cb_follow_signal_abort)
            .length(0)
            .data(pair.into())
            .build(scope)
        {
            let ev_k: Local<v8::Value> = v8::String::new(scope, "abort").unwrap().into();
            let opts = v8::Object::new(scope);
            let ok = v8::String::new(scope, "once").unwrap();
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
    let sk = v8::String::new(scope, "signal").unwrap();
    ac.get(scope, sk.into())
}

// ---------------------------------------------------------------------------
// Runtime Callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_body_stream_pull(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(state) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Ok(ctrl) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    if let Some(rec) = state
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let uk = v8::String::new(scope, "used").unwrap();
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        rec.set(scope, uk.into(), tv);
    }
    let sent = state
        .get_index(scope, 2)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !sent {
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        state.set_index(scope, 2, tv);
        if let Some(raw) = state
            .get_index(scope, 1)
            .and_then(|v| read_u8_vec(scope, v))
        {
            if !raw.is_empty() {
                let copy = u8_from_slice(scope, &raw);
                call_method(scope, ctrl, "enqueue", &[copy.into()]);
            }
        }
    }
    call_method(scope, ctrl, "close", &[]);
    let brk = v8::String::new(scope, "byobRequest").unwrap();
    if let Some(br) = ctrl
        .get(scope, brk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        call_method(scope, br, "respond", &[zero]);
    }
}

unsafe extern "C" fn cb_body_textstream_start(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctrl) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let text = args.data();
    if let Ok(s) = Local::<v8::String>::try_from(text) {
        if s.length() > 0 {
            call_method(scope, ctrl, "enqueue", &[text]);
        }
    }
    call_method(scope, ctrl, "close", &[]);
}

unsafe extern "C" fn cb_body_drain_reject(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(state) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if let Some(resolver) = state
        .get_index(scope, 2)
        .and_then(super::crypto_keys_d1p::as_resolver)
    {
        resolver.reject(scope, args.get(0));
    }
}

unsafe extern "C" fn cb_body_drain_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(state) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(resolver) = state
        .get_index(scope, 2)
        .and_then(super::crypto_keys_d1p::as_resolver)
    else {
        return;
    };
    let wrap_null_proto = state
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope));
    let Ok(r) = Local::<v8::Object>::try_from(args.get(0)) else {
        let msg = v8::String::new(
            scope,
            "Failed to read body stream: chunk is not a Uint8Array.",
        )
        .unwrap();
        let err = v8::Exception::type_error(scope, msg);
        resolver.reject(scope, err);
        return;
    };
    let dk = v8::String::new(scope, "done").unwrap();
    let vk = v8::String::new(scope, "value").unwrap();
    let Some(chunks) = state
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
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
        if let Some(reader) = state
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, reader, "cancel", &[err]);
        }
        resolver.reject(scope, err);
        return;
    }
    let len = chunks.length();
    chunks.set_index(scope, len, val);
    let Some(rej_fn) = state
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(step_fn) = v8::Function::builder_raw(cb_body_drain_step)
        .length(1)
        .data(state.into())
        .build(scope)
    else {
        return;
    };
    if let Some(rs_r) = state
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let global = scope.get_current_context().global(scope);
        if let Some(read_p) =
            super::streams_reader_d1k::rs_read_internal_null_proto(scope, global, rs_r)
        {
            let _ = read_p.then2(scope, step_fn, rej_fn);
        }
        return;
    }
    let Some(reader) = state
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(read_p) = call_method(scope, reader, "read", &[]) {
        if let Ok(pr) = Local::<v8::Promise>::try_from(read_p) {
            let _ = pr.then2(scope, step_fn, rej_fn);
        } else if let Ok(po) = Local::<v8::Object>::try_from(read_p) {
            call_method(scope, po, "then", &[step_fn.into(), rej_fn.into()]);
        }
    }
}

unsafe extern "C" fn cb_body_consume_finish(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let tag = data
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let ct = data
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let raw_arg = args.get(0);
    let bytes_val = if raw_arg.is_uint8_array() {
        raw_arg
    } else if let Ok(bo) = Local::<v8::Object>::try_from(raw_arg) {
        let bk = v8::String::new(scope, "b").unwrap();
        bo.get(scope, bk.into()).unwrap_or(raw_arg)
    } else {
        raw_arg
    };
    let bytes = read_u8_vec(scope, bytes_val).unwrap_or_default();
    match tag {
        0 => {
            // arrayBuffer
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
            // blob
            let global = scope.get_current_context().global(scope);
            let bk = v8::String::new(scope, "Blob").unwrap();
            if let Some(bctor) = global
                .get(scope, bk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let parts_a = v8::Array::new(scope, 1);
                let u8a = u8_from_slice(scope, &bytes);
                parts_a.set_index(scope, 0, u8a.into());
                let opts = v8::Object::new(scope);
                let tk = v8::String::new(scope, "type").unwrap();
                let tv: Local<v8::Value> = v8::String::new(scope, &ct).unwrap().into();
                opts.set(scope, tk.into(), tv);
                if let Some(blob) = bctor.new_instance(scope, &[parts_a.into(), opts.into()]) {
                    rv.set(blob.into());
                }
            }
        }
        2 => {
            // formData
            if let Some(fd) = form_from_bytes(scope, &bytes, &ct) {
                rv.set(fd);
            }
        }
        3 => {
            // json
            let dec = decode_utf8(&bytes);
            let js_s = v8::String::new(scope, &dec).unwrap();
            if let Some(parsed) = v8::json::parse(scope, js_s) {
                rv.set(parsed);
            }
        }
        4 => {
            // text
            let dec = decode_utf8(&bytes);
            rv.set(v8::String::new(scope, &dec).unwrap().into());
        }
        5 => {
            // bytes
            let u8a = u8_from_slice(scope, &bytes);
            rv.set(u8a.into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_follow_signal_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(ac), Some(given)) = (
        pair.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        pair.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let rk = v8::String::new(scope, "reason").unwrap();
    let reason = given
        .get(scope, rk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    call_method(scope, ac, "abort", &[reason]);
}

/// Wrap `src_stream` in a fresh `ReadableStream` that immediately locks `src_stream`
/// via `getReader()`. When `clone_abv` is true (for `Response.clone()` branch 2),
/// any `ArrayBufferView` chunk is cloned with `structuredClone` so branch 1 and
/// branch 2 never alias the same backing `ArrayBuffer`.
pub(super) fn proxy_readable_stream<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    src_stream: Local<'_, v8::Object>,
    clone_abv: bool,
) -> Option<Local<'s, v8::Object>> {
    let reader = call_method(scope, src_stream, "getReader", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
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
    let pk = v8::String::new(scope, "pull").unwrap();
    let ck = v8::String::new(scope, "cancel").unwrap();
    src.set(scope, pk.into(), pull_fn.into());
    src.set(scope, ck.into(), cancel_fn.into());
    let rsk = v8::String::new(scope, "ReadableStream").unwrap();
    let rs_ctor = Local::<v8::Function>::try_from(global.get(scope, rsk.into())?).ok()?;
    rs_ctor.new_instance(scope, &[src.into()])
}

unsafe extern "C" fn cb_body_proxy_pull(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(state) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(reader) = state
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let clone_abv = state
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope));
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
        if let Some(p) = read_p.then(scope, step_fn) {
            rv.set(p.into());
        }
    }
}

unsafe extern "C" fn cb_body_proxy_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(step_data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(ctrl) = step_data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let clone_abv = step_data
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope));
    let Ok(res) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let dk = v8::String::new(scope, "done").unwrap();
    if res
        .get(scope, dk.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        let _ = call_method(scope, ctrl, "close", &[]);
        return;
    }
    let vk = v8::String::new(scope, "value").unwrap();
    let mut val = res
        .get(scope, vk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    if clone_abv && val.is_array_buffer_view() {
        let global = scope.get_current_context().global(scope);
        let sck = v8::String::new(scope, "structuredClone").unwrap();
        if let Some(sc_fn) = global
            .get(scope, sck.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            v8::tc_scope!(let tc, scope);
            if let Some(cloned) = sc_fn.call(tc, global.into(), &[val]) {
                if !tc.has_caught() {
                    val = cloned;
                } else {
                    tc.reset();
                }
            }
        }
    }
    let _ = call_method(scope, ctrl, "enqueue", &[val]);
}

unsafe extern "C" fn cb_body_proxy_cancel(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(state) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if let Some(reader) = state
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p) = call_method(scope, reader, "cancel", &[args.get(0)]) {
            rv.set(p);
        }
    }
}

/// Post-construction fixup for `new Request(input, init)`:
/// 1. Reject `RequestInit.window` unless `null` or `undefined`.
/// 2. When `new Request(req)` consumed `req`'s body (`!was_used && now_used`),
///    give the new `Request` its own fresh stream/body object while keeping
///    `req`'s body locked and disturbed.
pub(super) fn req_ctor_post_fixup(
    scope: &mut v8::PinScope<'_, '_>,
    init_v: Local<'_, v8::Value>,
    from_rec: Option<Local<'_, v8::Object>>,
    was_used: bool,
) {
    let uk = v8::String::new(scope, "used").unwrap();
    if !init_v.is_null_or_undefined() && (init_v.is_object() || init_v.is_function()) {
        if let Ok(io) = Local::<v8::Object>::try_from(init_v) {
            let wk = v8::String::new(scope, "window").unwrap();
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
    let bk = v8::String::new(scope, "body").unwrap();
    let Some(fb) = fr
        .get(scope, bk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let sk = v8::String::new(scope, "stream").unwrap();
    let global = scope.get_current_context().global(scope);
    if let Some(old_st) = fb
        .get(scope, sk.into())
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
        let clk = v8::String::new(scope, "consumedLocked").unwrap();
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        fr.set(scope, clk.into(), tv);
    }
}
