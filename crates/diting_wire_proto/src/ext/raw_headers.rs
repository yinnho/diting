use bytes::Bytes;

/// Extra HTTP/1.1 request headers carrying Fetch-valid bytes (e.g. non-NUL/CR/LF
/// CTL bytes `0x01..=0x1F`, `0x7F`) that `http::HeaderValue` rejects.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawExtraRequestHeaders(pub Vec<(Bytes, Bytes)>);

/// Extra HTTP/1.1 response headers carrying Fetch-valid non-framing bytes
/// (e.g. `0x01..=0x1F`, `0x7F`, excluding `0x00`/`\r`/`\n`) parsed leniently
/// when `http::HeaderValue` rejects them.
///
/// Each entry stores `(prior_valid_count, lowercase_name, raw_value)` where
/// `prior_valid_count` is the number of valid `HeaderMap` entries already
/// appended for `lowercase_name` before this header line on the wire, so
/// Fetch header combining preserves exact wire order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawExtraResponseHeaders(pub Vec<(usize, Bytes, Bytes)>);
