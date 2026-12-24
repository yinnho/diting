use std::{
    fmt::{self, Write as _},
    mem::MaybeUninit,
};

use bytes::{Bytes, BytesMut};
use http::{
    header::{self, Entry, HeaderMap, HeaderName, HeaderValue},
    Method, StatusCode, Version,
};
use smallvec::{smallvec, smallvec_inline, SmallVec};

use super::{Encode, Encoder, Http1Transaction, ParseContext, ParsedMessage};
use crate::{
    body::DecodedLength,
    error::Parse,
    ext::{OnPreserveHeader, RawExtraRequestHeaders, RawExtraResponseHeaders, ReasonPhrase},
    proto::{headers, BodyLength, MessageHead, RequestHead, RequestLine},
    Error, Result,
};

/// totally scientific
const AVERAGE_HEADER_SIZE: usize = 30;
pub(crate) const DEFAULT_MAX_HEADERS: usize = 1024;

macro_rules! header_name {
    ($bytes:expr) => {{
        {
            match HeaderName::from_bytes($bytes) {
                Ok(name) => name,
                Err(e) => maybe_panic!(e),
            }
        }
    }};
}

macro_rules! header_value {
    ($bytes:expr) => {{
        {
            #[allow(unsafe_code)]
            unsafe {
                HeaderValue::from_maybe_shared_unchecked($bytes)
            }
        }
    }};
}

macro_rules! maybe_panic {
    ($($arg:tt)*) => ({
        let _err = ($($arg)*);
        if cfg!(debug_assertions) {
            panic!("{:?}", _err);
        } else {
            error!("Internal core error, please report {:?}", _err);
            return Err(Parse::Internal)
        }
    })
}

pub(super) fn parse_headers<T>(
    bytes: &mut BytesMut,
    prev_len: Option<usize>,
    ctx: ParseContext<'_>,
) -> Result<Option<ParsedMessage<T::Incoming>>, Parse>
where
    T: Http1Transaction,
{
    // If the buffer is empty, don't bother entering the span, it's just noise.
    if bytes.is_empty() {
        return Ok(None);
    }

    trace_span!("parse_headers");

    if let Some(prev_len) = prev_len {
        if !is_complete_fast(bytes, prev_len) {
            return Ok(None);
        }
    }

    T::parse(bytes, ctx)
}

/// A fast scan for the end of a message.
/// Used when there was a partial read, to skip full parsing on a
/// a slow connection.
fn is_complete_fast(bytes: &[u8], prev_len: usize) -> bool {
    let start = prev_len.saturating_sub(3);
    let bytes = &bytes[start..];

    for (i, b) in bytes.iter().copied().enumerate() {
        if b == b'\r' {
            if bytes[i + 1..].chunks(3).next() == Some(&b"\n\r\n"[..]) {
                return true;
            }
        } else if b == b'\n'
            && (bytes.get(i + 1) == Some(&b'\n') || bytes.get(i + 1..i + 3) == Some(&b"\r\n"[..]))
        {
            return true;
        }
    }

    false
}

pub(crate) enum Client {}

impl Http1Transaction for Client {
    type Incoming = StatusCode;

    type Outgoing = RequestLine;

    fn parse(
        buf: &mut BytesMut,
        ctx: ParseContext<'_>,
    ) -> Result<Option<ParsedMessage<Self::Incoming>>, Parse> {
        Client::parse_inner(buf, ctx, false)
    }

    fn parse_eof(
        buf: &mut BytesMut,
        ctx: ParseContext<'_>,
    ) -> Result<Option<ParsedMessage<Self::Incoming>>, Parse> {
        Client::parse_inner(buf, ctx, true)
    }

    fn encode(msg: Encode<'_, Self::Outgoing>, dst: &mut Vec<u8>) -> Result<Encoder> {
        trace!(
            "Client::encode method={:?}, body={:?}",
            msg.head.subject.0,
            msg.body
        );

        *msg.req_method = Some(msg.head.subject.0.clone());

        let body = Client::set_length(msg.head, msg.body);

        let init_cap = 30 + msg.head.headers.len() * AVERAGE_HEADER_SIZE;
        dst.reserve(init_cap);

        extend(dst, msg.head.subject.0.as_str().as_bytes());
        extend(dst, b" ");
        //TODO: add API to http::Uri to encode without std::fmt
        let _ = write!(FastWrite(dst), "{} ", msg.head.subject.1);

        match msg.head.version {
            Version::HTTP_10 => extend(dst, b"HTTP/1.0"),
            Version::HTTP_11 => extend(dst, b"HTTP/1.1"),
            Version::HTTP_2 => {
                debug!("request with HTTP2 version coerced to HTTP/1.1");
                extend(dst, b"HTTP/1.1");
            }
            other => panic!("unexpected request version: {other:?}"),
        }
        extend(dst, b"\r\n");

        if let Some(header_sort) = &msg.head.extensions.get::<OnPreserveHeader>() {
            header_sort.call_visit(&mut msg.head.headers, &mut |name, value| {
                extend(dst, name.as_ref());

                // Wanted for curl test cases that send `X-Custom-Header:\r\n`
                if value.is_empty() {
                    extend(dst, b":\r\n");
                } else {
                    extend(dst, b": ");
                    extend(dst, value.as_bytes());
                    extend(dst, b"\r\n");
                }
            });
        } else {
            write_headers(&msg.head.headers, dst);
        }

        if let Some(extra) = msg.head.extensions.get::<RawExtraRequestHeaders>() {
            for (name, value) in &extra.0 {
                extend(dst, name);
                if value.is_empty() {
                    extend(dst, b":\r\n");
                } else {
                    extend(dst, b": ");
                    extend(dst, value);
                    extend(dst, b"\r\n");
                }
            }
        }

        extend(dst, b"\r\n");
        msg.head.headers.clear(); //TODO: remove when switching to drain()

        Ok(body)
    }

    fn on_error(_err: &Error) -> Option<MessageHead<Self::Outgoing>> {
        // we can't tell the server about any errors it creates
        None
    }
}

impl Client {
    fn parse_inner(
        buf: &mut BytesMut,
        ctx: ParseContext<'_>,
        allow_eof: bool,
    ) -> Result<Option<ParsedMessage<StatusCode>>, Parse> {
        debug_assert!(!buf.is_empty(), "parse called with empty buf");

        // Loop to skip information status code headers (100 Continue, etc).
        loop {
            let mut headers_indices: SmallVec<[MaybeUninit<HeaderIndices>; DEFAULT_MAX_HEADERS]> =
                match ctx.h1_max_headers {
                    Some(cap) => smallvec![MaybeUninit::uninit(); cap],
                    None => smallvec_inline![MaybeUninit::uninit(); DEFAULT_MAX_HEADERS],
                };

            let mut used_lenient = false;
            let (len, status, reason, version, headers_len) = {
                let mut headers: SmallVec<
                    [MaybeUninit<httparse::Header<'_>>; DEFAULT_MAX_HEADERS],
                > = match ctx.h1_max_headers {
                    Some(cap) => smallvec![MaybeUninit::uninit(); cap],
                    None => smallvec_inline![MaybeUninit::uninit(); DEFAULT_MAX_HEADERS],
                };

                trace!(bytes = buf.len(), "Response.parse");

                let mut res = httparse::Response::new(&mut []);
                let bytes = buf.as_ref();
                match ctx.h1_parser_config.parse_response_with_uninit_headers(
                    &mut res,
                    bytes,
                    &mut headers,
                ) {
                    Ok(httparse::Status::Complete(len)) => {
                        trace!("Response.parse Complete({})", len);
                        // When `ignore_invalid_headers_in_responses(true)` is active,
                        // `httparse` silently drops header lines carrying Fetch-valid
                        // non-NUL CTL bytes (`0x01..=0x1F` excl. `\t`/`\r`/`\n`, `0x7F`)
                        // and still returns `Complete(len)`. Re-parse the header block
                        // leniently ONLY when such a byte is actually present so normal
                        // responses take the zero-overhead fast path.
                        let has_fetch_ctl = bytes[..len].iter().any(|&b| {
                            (b > 0x00 && b < 0x20 && !matches!(b, b'\t' | b'\r' | b'\n'))
                                || b == 0x7F
                        });
                        if has_fetch_ctl {
                            if let LenientParse::Complete(parsed) =
                                parse_response_lenient(&bytes[..len], &mut headers_indices, allow_eof)
                            {
                                used_lenient = true;
                                parsed
                            } else {
                                let status = StatusCode::from_u16(res.code.unwrap())?;
                                let reason = {
                                    let reason = res.reason.unwrap();
                                    if Some(reason) != status.canonical_reason() {
                                        Some(Bytes::copy_from_slice(reason.as_bytes()))
                                    } else {
                                        None
                                    }
                                };
                                let version = if res.version.expect("httparse completed") == 1 {
                                    Version::HTTP_11
                                } else {
                                    Version::HTTP_10
                                };
                                record_header_indices(bytes, res.headers, &mut headers_indices)?;
                                let headers_len = res.headers.len();
                                (len, status, reason, version, headers_len)
                            }
                        } else {
                            let status = StatusCode::from_u16(res.code.unwrap())?;

                            let reason = {
                                let reason = res.reason.unwrap();
                                // Only save the reason phrase if it isn't the canonical reason
                                if Some(reason) != status.canonical_reason() {
                                    Some(Bytes::copy_from_slice(reason.as_bytes()))
                                } else {
                                    None
                                }
                            };

                            let version = if res.version.expect("httparse completed") == 1 {
                                Version::HTTP_11
                            } else {
                                Version::HTTP_10
                            };
                            record_header_indices(bytes, res.headers, &mut headers_indices)?;
                            let headers_len = res.headers.len();
                            (len, status, reason, version, headers_len)
                        }
                    }
                    Ok(httparse::Status::Partial) => {
                        if allow_eof {
                            match parse_response_lenient(bytes, &mut headers_indices, true) {
                                LenientParse::Complete(parsed) => {
                                    used_lenient = true;
                                    parsed
                                }
                                LenientParse::Partial | LenientParse::Invalid => return Ok(None),
                            }
                        } else {
                            return Ok(None);
                        }
                    }
                    Err(httparse::Error::Version) if ctx.h09_responses => {
                        trace!("Response.parse accepted HTTP/0.9 response");

                        (0, StatusCode::OK, None, Version::HTTP_09, 0)
                    }
                    Err(
                        e @ (httparse::Error::HeaderValue
                        | httparse::Error::HeaderName
                        | httparse::Error::NewLine),
                    ) => match parse_response_lenient(bytes, &mut headers_indices, allow_eof) {
                        LenientParse::Complete(parsed) => {
                            used_lenient = true;
                            parsed
                        }
                        LenientParse::Partial => return Ok(None),
                        LenientParse::Invalid => return Err(e.into()),
                    },
                    Err(e) => return Err(e.into()),
                }
            };

            let mut slice = buf.split_to(len);

            for header in &mut headers_indices[..headers_len] {
                // SAFETY: array is valid up to `headers_len`
                #[allow(unsafe_code)]
                let header = unsafe { header.assume_init_mut() };
                Client::obs_fold_line(&mut slice, header);
            }

            let slice = slice.freeze();

            let mut headers = ctx.cached_headers.take().unwrap_or_default();

            let mut keep_alive = version == Version::HTTP_11;

            let mut raw_extra_headers: Vec<(usize, Bytes, Bytes)> = Vec::new();
            headers.reserve(headers_len);
            for header in &headers_indices[..headers_len] {
                // SAFETY: array is valid up to `headers_len`
                #[allow(unsafe_code)]
                let header = unsafe { header.assume_init_ref() };
                let name = header_name!(&slice[header.name.0..header.name.1]);
                let raw_val = slice.slice(header.value.0..header.value.1);
                let value = if used_lenient {
                    match HeaderValue::from_maybe_shared(raw_val.clone()) {
                        Ok(v) => v,
                        Err(_) => {
                            // Never allow raw CTL bytes in framing/hop-by-hop headers.
                            if matches!(
                                name,
                                header::CONTENT_LENGTH
                                    | header::TRANSFER_ENCODING
                                    | header::CONNECTION
                                    | header::UPGRADE
                                    | header::TE
                                    | header::HOST
                            ) {
                                return Err(Parse::from(httparse::Error::HeaderValue));
                            }
                            let prior_count = headers.get_all(&name).iter().count();
                            raw_extra_headers.push((
                                prior_count,
                                Bytes::copy_from_slice(name.as_str().as_bytes()),
                                raw_val,
                            ));
                            continue;
                        }
                    }
                } else {
                    header_value!(raw_val)
                };

                if let header::CONNECTION = name {
                    // keep_alive was previously set to default for Version
                    if keep_alive {
                        // HTTP/1.1
                        keep_alive = !headers::connection_close(&value);
                    } else {
                        // HTTP/1.0
                        keep_alive = headers::connection_keep_alive(&value);
                    }
                }

                headers.append(name, value);
            }
            if used_lenient {
                // Never return a connection that emitted malformed HTTP/1.1 headers
                // to the keep-alive pool.
                keep_alive = false;
            }

            let mut extensions = http::Extensions::default();

            if !raw_extra_headers.is_empty() {
                extensions.insert(RawExtraResponseHeaders(raw_extra_headers));
            }

            if let Some(reason) = reason {
                // Safety: httparse ensures that only valid reason phrase bytes are present in this
                // field.
                let reason = ReasonPhrase::from_bytes_unchecked(reason);
                extensions.insert(reason);
            }

            let head = MessageHead {
                version,
                subject: status,
                headers,
                extensions,
            };

            if allow_eof {
                if head.subject.is_informational() {
                    return Ok(None);
                }
                return Ok(Some(ParsedMessage {
                    head,
                    decode: DecodedLength::ZERO,
                    expect_continue: false,
                    keep_alive: false,
                    wants_upgrade: false,
                }));
            }

            if let Some((decode, is_upgrade)) = Client::decoder(&head, ctx.req_method)? {
                return Ok(Some(ParsedMessage {
                    head,
                    decode,
                    expect_continue: false,
                    // a client upgrade means the connection can't be used
                    // again, as it is definitely upgrading.
                    keep_alive: keep_alive && !is_upgrade,
                    wants_upgrade: is_upgrade,
                }));
            }

            if head.subject.is_informational() {
                if let Some(callback) = ctx.on_informational {
                    callback.call(head.into_response(()));
                }
            }

            // Parsing a 1xx response could have consumed the buffer, check if
            // it is empty now...
            if buf.is_empty() {
                return Ok(None);
            }
        }
    }

    /// Returns Some(length, wants_upgrade) if successful.
    ///
    /// Returns None if this message head should be skipped (like a 100 status).
    fn decoder(
        inc: &MessageHead<StatusCode>,
        method: &mut Option<Method>,
    ) -> Result<Option<(DecodedLength, bool)>, Parse> {
        // According to https://tools.ietf.org/html/rfc7230#section-3.3.3
        // 1. HEAD responses, and Status 1xx, 204, and 304 cannot have a body.
        // 2. Status 2xx to a CONNECT cannot have a body.
        // 3. Transfer-Encoding: chunked has a chunked body.
        // 4. If multiple differing Content-Length headers or invalid, close connection.
        // 5. Content-Length header has a sized body.
        // 6. (irrelevant to Response)
        // 7. Read till EOF.

        match inc.subject.as_u16() {
            101 => {
                return Ok(Some((DecodedLength::ZERO, true)));
            }
            100 | 102..=199 => {
                trace!("ignoring informational response: {}", inc.subject.as_u16());
                return Ok(None);
            }
            204 | 304 => return Ok(Some((DecodedLength::ZERO, false))),
            _ => (),
        }
        match *method {
            Some(Method::HEAD) => {
                return Ok(Some((DecodedLength::ZERO, false)));
            }
            Some(Method::CONNECT) => {
                if let 200..=299 = inc.subject.as_u16() {
                    return Ok(Some((DecodedLength::ZERO, true)));
                }
            }
            Some(_) => {}
            None => {
                trace!("Client::decoder is missing the Method");
            }
        }

        if inc.headers.contains_key(header::TRANSFER_ENCODING) {
            // https://tools.ietf.org/html/rfc7230#section-3.3.3
            // If Transfer-Encoding header is present, and 'chunked' is
            // not the final encoding, and this is a Request, then it is
            // malformed. A server should respond with 400 Bad Request.
            return if inc.version == Version::HTTP_10 {
                debug!("HTTP/1.0 cannot have Transfer-Encoding header");
                Err(Parse::transfer_encoding_unexpected())
            } else if headers::transfer_encoding_is_chunked(&inc.headers) {
                Ok(Some((DecodedLength::CHUNKED, false)))
            } else {
                trace!("not chunked, read till eof");
                Ok(Some((DecodedLength::CLOSE_DELIMITED, false)))
            };
        }

        if let Some(len) = headers::content_length_parse_all(&inc.headers) {
            return Ok(Some((DecodedLength::checked_new(len)?, false)));
        }

        if inc.headers.contains_key(header::CONTENT_LENGTH) {
            debug!("illegal Content-Length header");
            return Err(Parse::content_length_invalid());
        }

        trace!("neither Transfer-Encoding nor Content-Length");
        Ok(Some((DecodedLength::CLOSE_DELIMITED, false)))
    }

    fn set_length(head: &mut RequestHead, body: Option<BodyLength>) -> Encoder {
        let body = if let Some(body) = body {
            body
        } else {
            head.headers.remove(header::TRANSFER_ENCODING);
            return Encoder::length(0);
        };

        // HTTP/1.0 doesn't know about chunked
        let can_chunked = head.version == Version::HTTP_11;
        let headers = &mut head.headers;

        // If the user already set specific headers, we should respect them, regardless
        // of what the Body knows about itself. They set them for a reason.

        // Because of the borrow checker, we can't check the for an existing
        // Content-Length header while holding an `Entry` for the Transfer-Encoding
        // header, so unfortunately, we must do the check here, first.

        let existing_con_len = headers::content_length_parse_all(headers);
        let mut should_remove_con_len = false;

        if !can_chunked {
            // Chunked isn't legal, so if it is set, we need to remove it.
            if headers.remove(header::TRANSFER_ENCODING).is_some() {
                trace!("removing illegal transfer-encoding header");
            }

            return if let Some(len) = existing_con_len {
                Encoder::length(len)
            } else if let BodyLength::Known(len) = body {
                set_content_length(headers, len)
            } else {
                // HTTP/1.0 client requests without a content-length
                // cannot have any body at all.
                Encoder::length(0)
            };
        }

        // If the user set a transfer-encoding, respect that. Let's just
        // make sure `chunked` is the final encoding.
        let encoder = match headers.entry(header::TRANSFER_ENCODING) {
            Entry::Occupied(te) => {
                should_remove_con_len = true;
                if headers::is_chunked(te.iter()) {
                    Some(Encoder::chunked())
                } else {
                    warn!("user provided transfer-encoding does not end in 'chunked'");

                    // There's a Transfer-Encoding, but it doesn't end in 'chunked'!
                    // An example that could trigger this:
                    //
                    //     Transfer-Encoding: gzip
                    //
                    // This can be bad, depending on if this is a request or a
                    // response.
                    //
                    // - A request is illegal if there is a `Transfer-Encoding` but it doesn't end
                    //   in `chunked`.
                    // - A response that has `Transfer-Encoding` but doesn't end in `chunked` isn't
                    //   illegal, it just forces this to be close-delimited.
                    //
                    // We can try to repair this, by adding `chunked` ourselves.

                    headers::add_chunked(te);
                    Some(Encoder::chunked())
                }
            }
            Entry::Vacant(te) => {
                if let Some(len) = existing_con_len {
                    Some(Encoder::length(len))
                } else if let BodyLength::Unknown = body {
                    // GET, HEAD, and CONNECT almost never have bodies.
                    //
                    // So instead of sending a "chunked" body with a 0-chunk,
                    // assume no body here. If you *must* send a body,
                    // set the headers explicitly.
                    match head.subject.0 {
                        Method::GET | Method::HEAD | Method::CONNECT => Some(Encoder::length(0)),
                        _ => {
                            te.insert(HeaderValue::from_static("chunked"));
                            Some(Encoder::chunked())
                        }
                    }
                } else {
                    None
                }
            }
        };

        let encoder = encoder.map(|enc| {
            if enc.is_chunked() {
                // Parse Trailer header values into HeaderNames.
                // Each Trailer header value may contain comma-separated names.
                // HeaderName normalizes to lowercase, enabling case-insensitive matching.
                let allowed_trailer_fields: Vec<HeaderName> = headers
                    .get_all(header::TRAILER)
                    .iter()
                    .filter_map(|hv| hv.to_str().ok())
                    .flat_map(|s| s.split(','))
                    .filter_map(|s| HeaderName::from_bytes(s.trim().as_bytes()).ok())
                    .collect();

                if !allowed_trailer_fields.is_empty() {
                    return enc.into_chunked_with_trailing_fields(allowed_trailer_fields);
                }
            }

            enc
        });

        // This is because we need a second mutable borrow to remove
        // content-length header.
        if let Some(encoder) = encoder {
            if should_remove_con_len && existing_con_len.is_some() {
                headers.remove(header::CONTENT_LENGTH);
            }
            return encoder;
        }

        // User didn't set transfer-encoding, AND we know body length,
        // so we can just set the Content-Length automatically.

        let len = if let BodyLength::Known(len) = body {
            len
        } else {
            unreachable!("BodyLength::Unknown would set chunked");
        };

        set_content_length(headers, len)
    }

    fn obs_fold_line(all: &mut [u8], idx: &mut HeaderIndices) {
        // If the value has obs-folded text, then in-place shift the bytes out
        // of here.
        //
        // https://httpwg.org/specs/rfc9112.html#line.folding
        //
        // > A user agent that receives an obs-fold MUST replace each received
        // > obs-fold with one or more SP octets prior to interpreting the
        // > field value.
        //
        // This means strings like "\r\n\t foo" must replace the "\r\n\t " with
        // a single space.

        let buf = &mut all[idx.value.0..idx.value.1];

        // look for a newline or bare CR, otherwise bail out
        let first_nl = match buf.iter().position(|b| *b == b'\n') {
            Some(i) => i,
            None => {
                for b in buf.iter_mut() {
                    if *b == b'\r' {
                        *b = b' ';
                    }
                }
                return;
            }
        };

        // not on standard slices because whatever, sigh
        fn trim_start(mut s: &[u8]) -> &[u8] {
            while let [first, rest @ ..] = s {
                if first.is_ascii_whitespace() {
                    s = rest;
                } else {
                    break;
                }
            }
            s
        }

        fn trim_end(mut s: &[u8]) -> &[u8] {
            while let [rest @ .., last] = s {
                if last.is_ascii_whitespace() {
                    s = rest;
                } else {
                    break;
                }
            }
            s
        }

        fn trim(s: &[u8]) -> &[u8] {
            trim_start(trim_end(s))
        }

        // TODO(perf): we could do the moves in-place, but this is so uncommon
        // that it shouldn't matter.
        let mut unfolded = trim_end(&buf[..first_nl]).to_vec();
        for line in buf[first_nl + 1..].split(|b| *b == b'\n') {
            unfolded.push(b' ');
            unfolded.extend_from_slice(trim(line));
        }
        for b in &mut unfolded {
            if *b == b'\r' {
                *b = b' ';
            }
        }
        buf[..unfolded.len()].copy_from_slice(&unfolded);
        idx.value.1 = idx.value.0 + unfolded.len();
    }
}

fn set_content_length(headers: &mut HeaderMap, len: u64) -> Encoder {
    // At this point, there should not be a valid Content-Length
    // header. However, since we'll be indexing in anyways, we can
    // warn the user if there was an existing illegal header.
    //
    // Or at least, we can in theory. It's actually a little bit slower,
    // so perhaps only do that while the user is developing/testing.

    if cfg!(debug_assertions) {
        match headers.entry(header::CONTENT_LENGTH) {
            Entry::Occupied(mut cl) => {
                // Internal sanity check, we should have already determined
                // that the header was illegal before calling this function.
                debug_assert!(headers::content_length_parse_all_values(cl.iter()).is_none());
                // Uh oh, the user set `Content-Length` headers, but set bad ones.
                // This would be an illegal message anyways, so let's try to repair
                // with our known good length.
                error!("user provided content-length header was invalid");

                cl.insert(HeaderValue::from(len));
                Encoder::length(len)
            }
            Entry::Vacant(cl) => {
                cl.insert(HeaderValue::from(len));
                Encoder::length(len)
            }
        }
    } else {
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        Encoder::length(len)
    }
}

#[derive(Clone, Copy)]
struct HeaderIndices {
    name: (usize, usize),
    value: (usize, usize),
}

enum LenientParse {
    Complete((usize, StatusCode, Option<Bytes>, Version, usize)),
    Partial,
    Invalid,
}

fn parse_response_lenient(
    bytes: &[u8],
    indices: &mut [MaybeUninit<HeaderIndices>],
    allow_eof: bool,
) -> LenientParse {
    // Locate header block terminator (`\r\n\r\n` or `\n\n`).
    let mut header_end = None;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1..i + 4) == Some(&b"\n\r\n"[..]) {
            header_end = Some(i + 4);
            break;
        }
        if bytes[i] == b'\n' && bytes.get(i + 1..i + 3) == Some(&b"\r\n"[..]) {
            header_end = Some(i + 3);
            break;
        }
        if bytes[i] == b'\n' && bytes.get(i + 1) == Some(&b'\n') {
            header_end = Some(i + 2);
            break;
        }
        i += 1;
    }
    let total_len = match header_end {
        Some(n) => n,
        None if allow_eof && bytes.len() < 65_536 => bytes.len(),
        None => {
            return if bytes.len() < 65_536 {
                LenientParse::Partial
            } else {
                LenientParse::Invalid
            };
        }
    };
    let Some(first_lf) = bytes[..total_len].iter().position(|&b| b == b'\n') else {
        return LenientParse::Invalid;
    };
    let status_line_end = if first_lf > 0 && bytes[first_lf - 1] == b'\r' {
        first_lf - 1
    } else {
        first_lf
    };
    let status_line = &bytes[..status_line_end];
    let version = if status_line.starts_with(b"HTTP/1.1 ") {
        Version::HTTP_11
    } else if status_line.starts_with(b"HTTP/1.0 ") {
        Version::HTTP_10
    } else {
        return LenientParse::Invalid;
    };
    let rest = &status_line[9..];
    if rest.len() < 3 || !rest[..3].iter().all(|b| b.is_ascii_digit()) {
        return LenientParse::Invalid;
    }
    let Ok(code_s) = std::str::from_utf8(&rest[..3]) else {
        return LenientParse::Invalid;
    };
    let Ok(code_u16) = code_s.parse::<u16>() else {
        return LenientParse::Invalid;
    };
    let Ok(status) = StatusCode::from_u16(code_u16) else {
        return LenientParse::Invalid;
    };
    let reason_bytes = if rest.len() > 3 && rest[3] == b' ' {
        &rest[4..]
    } else if rest.len() == 3 {
        &b""[..]
    } else {
        return LenientParse::Invalid;
    };
    if !reason_bytes
        .iter()
        .all(|&b| b == b'\t' || (b >= 0x20 && b != 0x7F))
    {
        return LenientParse::Invalid;
    }
    let reason = if status
        .canonical_reason()
        .is_some_and(|canon| canon.as_bytes() == reason_bytes)
    {
        None
    } else {
        Some(Bytes::copy_from_slice(reason_bytes))
    };

    let mut pos = first_lf + 1;
    let mut count = 0usize;
    let mut last_line_was_header = false;
    while pos < total_len {
        let (line_end, next_pos) = match bytes[pos..total_len].iter().position(|&b| b == b'\n') {
            Some(rel_lf) => {
                let le = if rel_lf > 0 && bytes[pos + rel_lf - 1] == b'\r' {
                    pos + rel_lf - 1
                } else {
                    pos + rel_lf
                };
                (le, pos + rel_lf + 1)
            }
            None if allow_eof => {
                let le = if total_len > pos && bytes[total_len - 1] == b'\r' {
                    total_len - 1
                } else {
                    total_len
                };
                (le, total_len)
            }
            None => return LenientParse::Invalid,
        };
        if line_end == pos {
            break;
        }
        // RFC 9112 §5.2 obs-fold continuation line (`SP` / `HTAB` prefix) extends
        // the immediately preceding valid header value; `Client::obs_fold_line`
        // unfolds it in-place. Never extend across a skipped/malformed line.
        let colon_opt = bytes[pos..line_end].iter().position(|&b| b == b':');
        let is_valid_hdr_start = colon_opt
            .is_some_and(|c| c > 0 && HeaderName::from_bytes(&bytes[pos..pos + c]).is_ok());
        if matches!(bytes[pos], b' ' | b'\t') {
            if count == 0 || !last_line_was_header {
                return LenientParse::Invalid;
            }
            if bytes[pos..line_end]
                .iter()
                .any(|&b| matches!(b, 0x00 | b'\r' | b'\n'))
            {
                return LenientParse::Invalid;
            }
            // SAFETY: `count - 1` was written on an earlier iteration.
            #[allow(unsafe_code)]
            let prev = unsafe { indices[count - 1].assume_init_mut() };
            prev.value.1 = line_end;
            pos = next_pos;
            continue;
        }
        if !is_valid_hdr_start {
            // Reject malformed framing headers rather than silently dropping them
            // (which could cause response-boundary desynchronization).
            if let Some(colon) = colon_opt {
                let raw_name = &bytes[pos..pos + colon];
                let trimmed = raw_name.trim_ascii();
                if trimmed.eq_ignore_ascii_case(b"content-length")
                    || trimmed.eq_ignore_ascii_case(b"transfer-encoding")
                    || trimmed.eq_ignore_ascii_case(b"connection")
                {
                    return LenientParse::Invalid;
                }
            }
            last_line_was_header = false;
            pos = next_pos;
            continue;
        }
        let Some(colon) = colon_opt else {
            return LenientParse::Invalid;
        };
        let name_start = pos;
        let name_end = pos + colon;
        if HeaderName::from_bytes(&bytes[name_start..name_end]).is_err() {
            return LenientParse::Invalid;
        }
        let mut val_start = name_end + 1;
        let mut val_end = line_end;
        while val_start < val_end && matches!(bytes[val_start], b' ' | b'\t') {
            val_start += 1;
        }
        while val_end > val_start && matches!(bytes[val_end - 1], b' ' | b'\t') {
            val_end -= 1;
        }
        if bytes[val_start..val_end]
            .iter()
            .any(|&b| matches!(b, 0x00 | b'\r' | b'\n'))
        {
            return LenientParse::Invalid;
        }
        if count >= indices.len() {
            return LenientParse::Invalid;
        }
        indices[count].write(HeaderIndices {
            name: (name_start, name_end),
            value: (val_start, val_end),
        });
        count += 1;
        last_line_was_header = true;
        pos = next_pos;
    }
    LenientParse::Complete((total_len, status, reason, version, count))
}

fn record_header_indices(
    bytes: &[u8],
    headers: &[httparse::Header<'_>],
    indices: &mut [MaybeUninit<HeaderIndices>],
) -> Result<(), Parse> {
    let bytes_ptr = bytes.as_ptr() as usize;

    for (header, indices) in headers.iter().zip(indices.iter_mut()) {
        if header.name.len() >= (1 << 16) {
            debug!("header name larger than 64kb: {:?}", header.name);
            return Err(Parse::TooLarge);
        }
        let name_start = header.name.as_ptr() as usize - bytes_ptr;
        let name_end = name_start + header.name.len();
        let value_start = header.value.as_ptr() as usize - bytes_ptr;
        let value_end = value_start + header.value.len();

        indices.write(HeaderIndices {
            name: (name_start, name_end),
            value: (value_start, value_end),
        });
    }

    Ok(())
}

pub(crate) fn write_headers(headers: &HeaderMap, dst: &mut Vec<u8>) {
    for (name, value) in headers {
        extend(dst, name.as_ref());
        extend(dst, b": ");
        extend(dst, value.as_bytes());
        extend(dst, b"\r\n");
    }
}

struct FastWrite<'a>(&'a mut Vec<u8>);

impl fmt::Write for FastWrite<'_> {
    #[inline]
    fn write_str(&mut self, s: &str) -> fmt::Result {
        extend(self.0, s.as_bytes());
        Ok(())
    }

    #[inline]
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> fmt::Result {
        fmt::write(self, args)
    }
}

#[inline]
fn extend(dst: &mut Vec<u8>, data: &[u8]) {
    dst.extend_from_slice(data);
}

#[cfg(test)]
mod lenient_security_tests {
    use super::*;
    use bytes::BytesMut;

    fn parse_client_resp(
        raw: &[u8],
    ) -> std::result::Result<Option<ParsedMessage<http::StatusCode>>, Parse> {
        let mut buf = BytesMut::from(raw);
        let cfg = httparse::ParserConfig::default();
        let mut cached = None;
        let mut method = Some(http::Method::GET);
        let mut on_info = None;
        let ctx = ParseContext {
            cached_headers: &mut cached,
            req_method: &mut method,
            h1_parser_config: &cfg,
            h1_max_headers: None,
            h09_responses: false,
            on_informational: &mut on_info,
        };
        Client::parse(&mut buf, ctx)
    }

    #[test]
    fn lenient_rejects_obs_fold_across_skipped_malformed_line() {
        let raw = b"HTTP/1.1 200 OK\nX-Foo: a\nBAD\x00LINE\n smuggled\n\n";
        assert!(
            parse_client_resp(raw).is_err(),
            "obs-fold across skipped malformed line must be rejected"
        );
    }

    #[test]
    fn lenient_rejects_ctl_bytes_in_header_value_and_reason() {
        let nul_val = b"HTTP/1.1 200 OK\nX-Foo: a\x00b\n\n";
        assert!(parse_client_resp(nul_val).is_err());

        let framing_ctl = b"HTTP/1.1 200 OK\nContent-Length: 5\x01\n\n";
        assert!(parse_client_resp(framing_ctl).is_err());

        let ctl_val = b"HTTP/1.1 200 OK\nX-Foo: a\x01b\n\n";
        let msg = parse_client_resp(ctl_val)
            .expect("non-framing Fetch CTL header parses leniently")
            .expect("complete");
        assert!(!msg.keep_alive);
        let extra = msg
            .head
            .extensions
            .get::<RawExtraResponseHeaders>()
            .expect("raw extra header extension");
        assert_eq!(extra.0.len(), 1);
        assert_eq!(extra.0[0].0, 0);
        assert_eq!(extra.0[0].1.as_ref(), b"x-foo");
        assert_eq!(extra.0[0].2.as_ref(), b"a\x01b");

        let ctl_reason = b"HTTP/1.1 200 O\x07K\nX-Foo: a\n\n";
        assert!(parse_client_resp(ctl_reason).is_err());
    }

    #[test]
    fn lenient_preserves_ctl_headers_and_wire_order_under_ignore_invalid() {
        let raw = b"HTTP/1.1 200 OK\r\nHeya: \r\nHeya: \x0b\x0c\r\nHeya: 1\r\nX-Request-Val1: x\x01x\r\n\r\n";
        let mut buf = BytesMut::from(&raw[..]);
        let mut cfg = httparse::ParserConfig::default();
        cfg.ignore_invalid_headers_in_responses(true);
        let mut cached = None;
        let mut method = Some(http::Method::GET);
        let mut on_info = None;
        let ctx = ParseContext {
            cached_headers: &mut cached,
            req_method: &mut method,
            h1_parser_config: &cfg,
            h1_max_headers: None,
            h09_responses: false,
            on_informational: &mut on_info,
        };
        let msg = Client::parse(&mut buf, ctx)
            .expect("parses with CTL recovery")
            .expect("complete");
        let extra = msg
            .head
            .extensions
            .get::<RawExtraResponseHeaders>()
            .expect("raw extra headers");
        assert_eq!(extra.0.len(), 2);
        assert_eq!(extra.0[0], (1, Bytes::from_static(b"heya"), Bytes::from_static(b"\x0b\x0c")));
        assert_eq!(
            extra.0[1],
            (0, Bytes::from_static(b"x-request-val1"), Bytes::from_static(b"x\x01x"))
        );
    }

    #[test]
    fn lenient_eof_parses_asis_headers_without_blank_line() {
        let mut buf = BytesMut::from(&b"HTTP/1.1 200 OK\nContent-Length: 0\nX-Test: a\nX-Test: b"[..]);
        let cfg = httparse::ParserConfig::default();
        let mut cached = None;
        let mut method = Some(http::Method::GET);
        let mut on_info = None;
        let ctx = ParseContext {
            cached_headers: &mut cached,
            req_method: &mut method,
            h1_parser_config: &cfg,
            h1_max_headers: None,
            h09_responses: false,
            on_informational: &mut on_info,
        };
        let msg = Client::parse_eof(&mut buf, ctx)
            .expect("eof parse succeeds")
            .expect("complete message");
        assert!(!msg.keep_alive);
        assert_eq!(msg.decode, DecodedLength::ZERO);
        let vals: Vec<_> = msg
            .head
            .headers
            .get_all("x-test")
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect();
        assert_eq!(vals, vec!["a", "b"]);
    }

    #[test]
    fn lenient_rejects_malformed_framing_headers() {
        let bad_cl = b"HTTP/1.1 200 OK\nContent-Length : 5\nX-Foo: a\n\n";
        assert!(parse_client_resp(bad_cl).is_err());

        let bad_te = b"HTTP/1.1 200 OK\nTransfer-Encoding : chunked\nX-Foo: a\n\n";
        assert!(parse_client_resp(bad_te).is_err());
    }

    #[test]
    fn lenient_forces_keep_alive_false_even_with_connection_keep_alive() {
        // Colonless line forces httparse::Error::HeaderName -> lenient fallback.
        let raw = b"HTTP/1.1 200 OK\r\nConnection: keep-alive\r\nGARBAGE\r\nX-Ok: 1\r\n\r\n";
        let msg = parse_client_resp(raw)
            .expect("response parses leniently")
            .expect("complete message");
        assert!(
            !msg.keep_alive,
            "leniently parsed HTTP/1.1 response must disable keep_alive"
        );
        assert_eq!(msg.head.headers.get("x-ok").unwrap(), "1");
    }
}
