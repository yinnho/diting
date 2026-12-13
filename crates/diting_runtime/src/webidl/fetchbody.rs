//! Fetch `Body` extraction, consumption, ReadableStream pumping, multipart
//! FormData codec, and AbortSignal forwarding (Phase C3c-3).

use super::convert::{dom_string, fail};
use super::finalize_window::RawCb;
use super::value_families::{call_method, is_instance_of_global};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(crate) fn fetchbody_external_refs() -> [RawCb; 5] {
    [
        cb_body_stream_pull,
        cb_body_textstream_start,
        cb_body_drain_step,
        cb_body_consume_finish,
        cb_follow_signal_abort,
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
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let boundary = format!("----ditingFormBoundary{ts:x}");
    let mut out: Vec<u8> = Vec::new();
    let iter = Local::<v8::Object>::try_from(call_method(scope, fd, "entries", &[])?).ok()?;
    let dk = v8::String::new(scope, "done").unwrap();
    let vk = v8::String::new(scope, "value").unwrap();
    let bk = v8::String::new(scope, "_bytes").unwrap();
    let nk = v8::String::new(scope, "name").unwrap();
    let tk = v8::String::new(scope, "type").unwrap();
    const MAX_FD_ENTRIES: usize = 65_536;
    const MAX_FD_BYTES: usize = 128 * 1024 * 1024;
    let mut entry_count = 0usize;
    loop {
        if (entry_count & 0x3ff) == 0 && scope.is_execution_terminating() {
            return None;
        }
        if entry_count >= MAX_FD_ENTRIES || out.len() > MAX_FD_BYTES {
            super::convert::throw_range_error(
                scope,
                "FormData serialization exceeds maximum supported limit.",
            );
            return None;
        }
        entry_count += 1;
        let step = Local::<v8::Object>::try_from(call_method(scope, iter, "next", &[])?).ok()?;
        if step
            .get(scope, dk.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            break;
        }
        let Some(pair) = step
            .get(scope, vk.into())
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let k_s = pair
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
            .replace('"', "%22");
        let val = pair
            .get_index(scope, 1)
            .unwrap_or_else(|| v8::undefined(scope).into());
        let file_bytes = Local::<v8::Object>::try_from(val)
            .ok()
            .and_then(|o| o.get(scope, bk.into()))
            .filter(|v| v.is_uint8_array())
            .and_then(|v| read_u8_vec(scope, v));
        if let (Some(bytes), Ok(vo)) = (file_bytes, Local::<v8::Object>::try_from(val)) {
            let fname = vo
                .get(scope, nk.into())
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "blob".to_string())
                .replace('"', "%22");
            let ftype = vo
                .get(scope, tk.into())
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "application/octet-stream".to_string());
            out.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{k_s}\"; filename=\"{fname}\"\r\nContent-Type: {ftype}\r\n\r\n"
                )
                .as_bytes(),
            );
            out.extend_from_slice(&bytes);
            out.extend_from_slice(b"\r\n");
        } else {
            let vs = val.to_rust_string_lossy(scope);
            out.extend_from_slice(
                format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{k_s}\"\r\n\r\n{vs}\r\n")
                    .as_bytes(),
            );
        }
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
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

fn form_from_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    bytes: &[u8],
    ct: &str,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let fdk = v8::String::new(scope, "FormData").unwrap();
    let fd_ctor = Local::<v8::Function>::try_from(global.get(scope, fdk.into())?).ok()?;
    let fd = fd_ctor.new_instance(scope, &[])?;

    let trimmed = ct.trim_start();
    let lo = trimmed.to_ascii_lowercase();
    if lo.starts_with("application/x-www-form-urlencoded") {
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

    if !lo.starts_with("multipart/form-data") {
        fail(scope, "Failed to fetch", None);
        return None;
    }
    let Some(bpos) = lo.find("boundary=") else {
        fail(scope, "Failed to fetch", None);
        return None;
    };
    let rest = &trimmed[bpos + 9..];
    let boundary = if let Some(qrest) = rest.strip_prefix('"') {
        qrest.split('"').next().unwrap_or("").trim()
    } else {
        rest.split(';').next().unwrap_or("").trim()
    };
    if boundary.is_empty() {
        fail(scope, "Failed to fetch", None);
        return None;
    }

    let delim = format!("--{boundary}");
    let delim_b = delim.as_bytes();
    let mut parts: Vec<&[u8]> = Vec::new();
    let mut cur = bytes;
    while let Some(pos) = cur.windows(delim_b.len()).position(|w| w == delim_b) {
        parts.push(&cur[..pos]);
        cur = &cur[pos + delim_b.len()..];
    }
    parts.push(cur);

    let fk = v8::String::new(scope, "File").unwrap();
    let file_ctor = global
        .get(scope, fk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());

    for part_raw in parts.into_iter().skip(1) {
        if part_raw.starts_with(b"--") {
            break;
        }
        let part = part_raw.strip_prefix(b"\r\n").unwrap_or(part_raw);
        let Some(sep) = part.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = decode_utf8(&part[..sep]);
        let mut content = &part[sep + 4..];
        if let Some(stripped) = content.strip_suffix(b"\r\n") {
            content = stripped;
        }
        let cd_line = head
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("content-disposition:"));
        let Some(cd) = cd_line else {
            continue;
        };
        if !cd.to_ascii_lowercase().contains("form-data;") {
            continue;
        }
        let Some(name) = extract_quoted_param(cd, "name") else {
            continue;
        };
        let name_js: Local<v8::Value> = v8::String::new(scope, &name).unwrap().into();
        if let Some(fname) = extract_quoted_param(cd, "filename") {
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
            let val_s = decode_utf8(content);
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
    let pk = v8::String::new(scope, "pull").unwrap();
    src.set(scope, pk.into(), pull_fn.into());

    let global = scope.get_current_context().global(scope);
    let rsk = v8::String::new(scope, "ReadableStream").unwrap();
    let rs_ctor = Local::<v8::Function>::try_from(global.get(scope, rsk.into())?).ok()?;
    let stream = rs_ctor.new_instance(scope, &[src.into()])?;
    body.set(scope, sk.into(), stream.into());
    Some(stream.into())
}

pub(super) fn drain_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Promise>> {
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise = resolver.get_promise(scope);
    let bk = v8::String::new(scope, "body").unwrap();
    let Some(body) = rec
        .get(scope, bk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        let empty = u8_from_slice(scope, &[]);
        resolver.resolve(scope, empty.into());
        return Some(promise);
    };
    let bytes_k = v8::String::new(scope, "bytes").unwrap();
    if let Some(bytes) = body
        .get(scope, bytes_k.into())
        .filter(|v| !v.is_undefined())
    {
        resolver.resolve(scope, bytes);
        return Some(promise);
    }
    let sk = v8::String::new(scope, "stream").unwrap();
    let Some(stream) = body
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        let empty = u8_from_slice(scope, &[]);
        resolver.resolve(scope, empty.into());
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
        resolver.resolve(&tc, empty.into());
        return Some(promise);
    };

    // Pump reader.read() recursively via runtime callbacks.
    // Use Promise.withResolvers() so resolve/reject are plain JS functions storable in Array.
    let global = tc.get_current_context().global(&tc);
    let pk = v8::String::new(&tc, "Promise").unwrap();
    let Some(p_ctor) = global
        .get(&tc, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return Some(promise);
    };
    let Some(wr) = call_method(&mut tc, p_ctor, "withResolvers", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return Some(promise);
    };
    let prk = v8::String::new(&tc, "promise").unwrap();
    let rsk = v8::String::new(&tc, "resolve").unwrap();
    let rjk = v8::String::new(&tc, "reject").unwrap();
    let Some(out_p) = wr
        .get(&tc, prk.into())
        .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
    else {
        return Some(promise);
    };
    let res_fn = wr
        .get(&tc, rsk.into())
        .unwrap_or_else(|| v8::undefined(&tc).into());
    let rej_fn = wr
        .get(&tc, rjk.into())
        .unwrap_or_else(|| v8::undefined(&tc).into());

    let state = v8::Array::new(&tc, 4);
    state.set_index(&tc, 0, reader.into());
    state.set_index(&tc, 1, v8::Array::new(&tc, 0).into());
    state.set_index(&tc, 2, res_fn);
    state.set_index(&tc, 3, rej_fn);

    let Some(step_fn) = v8::Function::builder_raw(cb_body_drain_step)
        .length(1)
        .data(state.into())
        .build(&tc)
    else {
        return Some(out_p);
    };
    if let Some(read_p) = call_method(&mut tc, reader, "read", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        call_method(&mut tc, read_p, "then", &[step_fn.into(), rej_fn]);
    }
    Some(out_p)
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
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        rec.set(scope, uk.into(), tv);
    }
    drain_body(scope, rec)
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
        let Some(teed) =
            call_method(scope, st, "tee", &[]).and_then(|v| Local::<v8::Array>::try_from(v).ok())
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

unsafe extern "C" fn cb_body_drain_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(state) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Ok(r) = Local::<v8::Object>::try_from(args.get(0)) else {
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
        if let Some(res_fn) = state
            .get_index(scope, 2)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let u: Local<v8::Value> = v8::undefined(scope).into();
            res_fn.call(scope, u, &[out.into()]);
        }
        return;
    }
    let val = r
        .get(scope, vk.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let chunk: Local<v8::Value> = if val.is_uint8_array() {
        val
    } else if val.is_array_buffer() || val.is_array_buffer_view() {
        to_bytes_u8(scope, val).into()
    } else {
        let s = val.to_rust_string_lossy(scope);
        encode_utf8(scope, &s).into()
    };
    let len = chunks.length();
    chunks.set_index(scope, len, chunk);
    let Some(reader) = state
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let rej_fn = state
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(step_fn) = v8::Function::builder_raw(cb_body_drain_step)
        .length(1)
        .data(state.into())
        .build(scope)
    {
        if let Some(read_p) = call_method(scope, reader, "read", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            call_method(scope, read_p, "then", &[step_fn.into(), rej_fn]);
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
    let bytes = read_u8_vec(scope, args.get(0)).unwrap_or_default();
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
