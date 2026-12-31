//! Typed V8 argument decoders and zero-JSON reply encoders for `op_fetch_url`,
//! `op_fetch_url_sync`, `op_fetch_take`, and streaming fetch chunks.

use std::collections::HashMap;

use diting_runtime::AsyncV8Value;
use diting_runtime::op_glue::{EncodeError, FromV8Arg, ToV8Object};

const MAX_SW_HEADERS_JSON_BYTES: usize = 256 * 1024;
const MAX_SW_HEADERS: usize = 256;
const MAX_SW_HEADER_VAL_BYTES: usize = 16 * 1024;

/// Decoded headers / internal metadata argument passed to `op_fetch_url` and
/// `op_fetch_url_sync`. Accepts either a plain JS object (native zero-JSON path)
/// or a JSON string (decoded via V8's built-in `v8::json::parse` for legacy
/// callers / JS tests).
#[derive(Clone, Debug, Default)]
pub(crate) struct FetchHeadersArg {
    pub headers: HashMap<String, String>,
    pub sw_status: Option<u16>,
    pub sw_headers: HashMap<String, String>,
    pub sw_hop: Option<(String, u16, String, String)>,
}

impl FetchHeadersArg {
    pub(crate) fn header_ci(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn parse_sw_hop_obj(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
) -> Option<(String, u16, String, String)> {
    let get_s = |scope: &mut v8::PinScope<'_, '_>, key: &[u8]| -> Option<String> {
        let k = v8::String::new_from_utf8(scope, key, v8::NewStringType::Internalized)?;
        let v = obj.get(scope, k.into())?;
        v.is_string().then(|| v.to_rust_string_lossy(scope))
    };
    let u = get_s(scope, b"url")?;
    let sk = v8::String::new_from_utf8(scope, b"status", v8::NewStringType::Internalized)?;
    let s = obj.get(scope, sk.into())?.uint32_value(scope)? as u16;
    let loc = get_s(scope, b"location")?;
    let m = get_s(scope, b"method")?;
    Some((u, s, loc, m))
}

fn decode_headers_obj(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
) -> FetchHeadersArg {
    let mut out = FetchHeadersArg::default();
    let Some(keys) = obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) else {
        return out;
    };
    let len = keys.length();
    for i in 0..len {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        let Some(v) = obj.get(scope, k) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        if ks.eq_ignore_ascii_case("__diting_sw_status") {
            if let Some(n) = v.number_value(scope)
                && n.is_finite()
                && (0.0..=65535.0).contains(&n)
            {
                out.sw_status = Some(n as u16);
            }
            continue;
        }
        if ks.eq_ignore_ascii_case("__diting_sw_headers") {
            if let Ok(ho) = v8::Local::<v8::Object>::try_from(v)
                && let Some(hkeys) =
                    ho.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            {
                let hlen = (hkeys.length() as usize).min(MAX_SW_HEADERS);
                for j in 0..hlen {
                    let Some(hk) = hkeys.get_index(scope, j as u32) else {
                        continue;
                    };
                    let Some(hv) = ho.get(scope, hk) else {
                        continue;
                    };
                    if !hv.is_string() {
                        continue;
                    }
                    let hks = hk.to_rust_string_lossy(scope);
                    let hvs = hv.to_rust_string_lossy(scope);
                    if hks.len() <= 256 && hvs.len() <= MAX_SW_HEADER_VAL_BYTES {
                        out.sw_headers.insert(hks.to_ascii_lowercase(), hvs);
                    }
                }
            }
            continue;
        }
        if ks.eq_ignore_ascii_case("__diting_sw_hop") {
            if let Ok(hop_obj) = v8::Local::<v8::Object>::try_from(v) {
                out.sw_hop = parse_sw_hop_obj(scope, hop_obj);
            } else if let Ok(hop_s) = v8::Local::<v8::String>::try_from(v) {
                v8::tc_scope!(let tc, scope);
                if let Some(parsed) = v8::json::parse(tc, hop_s)
                    && let Ok(hop_obj) = v8::Local::<v8::Object>::try_from(parsed)
                {
                    out.sw_hop = parse_sw_hop_obj(tc, hop_obj);
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            continue;
        }
        if v.is_string() {
            out.headers.insert(ks, v.to_rust_string_lossy(scope));
        }
    }
    out
}

impl FromV8Arg for FetchHeadersArg {
    fn from_v8_arg(scope: &mut v8::PinScope<'_, '_>, val: v8::Local<'_, v8::Value>) -> Self {
        if let Ok(obj) = v8::Local::<v8::Object>::try_from(val) {
            return decode_headers_obj(scope, obj);
        }
        if let Ok(s) = v8::Local::<v8::String>::try_from(val) {
            let byte_len = s.utf8_length(scope);
            if byte_len > 4 * 1024 * 1024 {
                return Self::default();
            }
            v8::tc_scope!(let tc, scope);
            if let Some(parsed) = v8::json::parse(tc, s)
                && let Ok(obj) = v8::Local::<v8::Object>::try_from(parsed)
            {
                let mut arg = decode_headers_obj(tc, obj);
                if byte_len > MAX_SW_HEADERS_JSON_BYTES {
                    arg.sw_status = None;
                    arg.sw_headers.clear();
                }
                return arg;
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
        Self::default()
    }
}

/// Strongly-typed response envelope returned directly to V8 as a JS object
/// from `op_fetch_url`, `op_fetch_url_sync`, and `op_fetch_take`.
#[derive(Clone, Debug, Default)]
pub(crate) struct FetchOpResponse {
    pub status: u16,
    pub status_text: Option<String>,
    pub url: String,
    pub final_url: Option<String>,
    pub redirected: Option<bool>,
    pub redirect_chain: Option<Vec<String>>,
    pub headers: HashMap<String, String>,
    pub response_type: Option<String>,
    pub cors_tainted: Option<bool>,
    pub cors_exposed: Option<bool>,
    pub next_hop_protocol: Option<String>,
    pub from_cache: Option<bool>,
    pub revalidated_304: bool,
    pub encoded_body_size: Option<usize>,
    pub decoded_body_size: Option<usize>,
    pub content_encoding: Option<String>,
    pub redirect_count: Option<usize>,
    pub redirect_start_ms: Option<f64>,
    pub redirect_end_ms: Option<f64>,
    pub response_start_ms: Option<f64>,
    pub first_interim_response_start_ms: Option<f64>,
    pub final_response_headers_start_ms: Option<f64>,
    pub tao_passed: Option<bool>,
    pub is_opaque_no_cors: Option<bool>,
    pub server_timing: Option<String>,
    pub body_decode_error: Option<String>,
    pub body_is_exact_utf8: bool,
    pub body: Option<String>,
    pub body_base64: Option<String>,
    pub blocked: bool,
    pub error: Option<String>,
    pub cors_blocked: bool,
    pub cors_error: Option<String>,
    pub stream_id: Option<u64>,
}

impl FetchOpResponse {
    pub(crate) fn blocked(url: impl Into<String>, error: Option<String>) -> Self {
        Self {
            status: 0,
            body: Some(String::new()),
            url: url.into(),
            blocked: true,
            error,
            ..Self::default()
        }
    }

    pub(crate) fn blocked_with_chain(
        url: impl Into<String>,
        error: String,
        redirect_chain: Vec<String>,
    ) -> Self {
        let redirected = !redirect_chain.is_empty();
        Self {
            status: 0,
            body: Some(String::new()),
            url: url.into(),
            redirected: Some(redirected),
            blocked: true,
            error: Some(error),
            redirect_chain: Some(redirect_chain),
            ..Self::default()
        }
    }

    pub(crate) fn cors_blocked(
        url: impl Into<String>,
        cors_error: String,
        redirect_chain: Option<Vec<String>>,
    ) -> Self {
        Self {
            status: 0,
            body: Some(String::new()),
            url: url.into(),
            cors_blocked: true,
            cors_error: Some(cors_error),
            redirect_chain,
            ..Self::default()
        }
    }

    pub(crate) fn fulfilled(
        status: u16,
        body_b64: String,
        url: impl Into<String>,
        headers: HashMap<String, String>,
        redirect_mode: &str,
    ) -> Self {
        let url_s = url.into();
        if redirect_mode == "manual" && diting_net::is_redirect_status(status) {
            return Self {
                status: 0,
                body: Some(String::new()),
                body_base64: Some(String::new()),
                url: url_s.clone(),
                final_url: Some(url_s),
                redirected: Some(false),
                response_type: Some("opaqueredirect".to_string()),
                ..Self::default()
            };
        }
        Self {
            status,
            body_base64: Some(body_b64),
            url: url_s,
            headers,
            ..Self::default()
        }
    }

    /// Approximate heap footprint in bytes for `FetchSettlements` bounding.
    pub(crate) fn approx_bytes(&self) -> usize {
        let mut total = self.url.len();
        if let Some(s) = &self.body {
            total = total.saturating_add(s.len());
        }
        if let Some(s) = &self.body_base64 {
            total = total.saturating_add(s.len());
        }
        if let Some(s) = &self.final_url {
            total = total.saturating_add(s.len());
        }
        if let Some(s) = &self.error {
            total = total.saturating_add(s.len());
        }
        if let Some(s) = &self.cors_error {
            total = total.saturating_add(s.len());
        }
        for (k, v) in &self.headers {
            total = total.saturating_add(k.len()).saturating_add(v.len());
        }
        total.max(64)
    }
}

#[inline]
fn set_ikey_val(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &[u8],
    val: v8::Local<'_, v8::Value>,
) {
    if let Some(k) = v8::String::new_from_one_byte(scope, key, v8::NewStringType::Internalized) {
        let _ = obj.set(scope, k.into(), val);
    }
}

#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(debug_assertions), inline(always))]
fn find_first_non_ascii(bytes: &[u8]) -> Option<usize> {
    use std::arch::aarch64::{vdupq_n_u8, vget_lane_u64, vld1q_u8, vmaxvq_u8, vreinterpret_u64_u8};
    let len = bytes.len();
    let mut i = 0usize;
    unsafe {
        let ptr = bytes.as_ptr();
        while i + 16 <= len {
            let v = vld1q_u8(ptr.add(i));
            if vmaxvq_u8(v) >= 0x80 {
                // Locate the exact first non-ASCII byte inside this 16-byte lane.
                let hi = std::arch::aarch64::vcgeq_u8(v, vdupq_n_u8(0x80));
                let lo64 =
                    vget_lane_u64(vreinterpret_u64_u8(std::arch::aarch64::vget_low_u8(hi)), 0);
                if lo64 != 0 {
                    return Some(i + (lo64.trailing_zeros() as usize >> 3));
                }
                let hi64 =
                    vget_lane_u64(vreinterpret_u64_u8(std::arch::aarch64::vget_high_u8(hi)), 0);
                return Some(i + 8 + (hi64.trailing_zeros() as usize >> 3));
            }
            i += 16;
        }
    }
    while i < len {
        if bytes[i] >= 0x80 {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(not(target_arch = "aarch64"))]
#[cfg_attr(not(debug_assertions), inline(always))]
fn find_first_non_ascii(bytes: &[u8]) -> Option<usize> {
    const HI_MASK: u64 = 0x8080_8080_8080_8080;
    let len = bytes.len();
    let mut i = 0usize;
    while i + 8 <= len {
        let w = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
        let hi = w & HI_MASK;
        if hi != 0 {
            return Some(i + (hi.trailing_zeros() as usize >> 3));
        }
        i += 8;
    }
    while i < len {
        if bytes[i] >= 0x80 {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(debug_assertions), inline(always))]
fn all_bytes_lt_0xc4(bytes: &[u8]) -> bool {
    use std::arch::aarch64::{vld1q_u8, vmaxvq_u8};
    let len = bytes.len();
    let mut i = 0usize;
    unsafe {
        let ptr = bytes.as_ptr();
        while i + 16 <= len {
            if vmaxvq_u8(vld1q_u8(ptr.add(i))) >= 0xC4 {
                return false;
            }
            i += 16;
        }
    }
    while i < len {
        if bytes[i] >= 0xC4 {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(not(target_arch = "aarch64"))]
#[cfg_attr(not(debug_assertions), inline(always))]
fn all_bytes_lt_0xc4(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b < 0xC4)
}

/// Widen a known-ASCII byte slice into UTF-16 code units using NEON (`vmovl_u8`)
/// on aarch64 or a tight scalar loop on other architectures.
#[cfg(target_arch = "aarch64")]
#[cfg_attr(not(debug_assertions), inline(always))]
fn widen_ascii_into(src: &[u8], out: &mut Vec<u16>) {
    use std::arch::aarch64::{vget_high_u8, vget_low_u8, vld1q_u8, vmovl_u8, vst1q_u16};
    let n = src.len();
    let base = out.len();
    out.reserve(n);
    let mut i = 0usize;
    unsafe {
        let sp = src.as_ptr();
        let dp = out.as_mut_ptr().add(base);
        while i + 16 <= n {
            let v = vld1q_u8(sp.add(i));
            vst1q_u16(dp.add(i), vmovl_u8(vget_low_u8(v)));
            vst1q_u16(dp.add(i + 8), vmovl_u8(vget_high_u8(v)));
            i += 16;
        }
        while i < n {
            *dp.add(i) = u16::from(*sp.add(i));
            i += 1;
        }
        out.set_len(base + n);
    }
}

#[cfg(not(target_arch = "aarch64"))]
#[cfg_attr(not(debug_assertions), inline(always))]
fn widen_ascii_into(src: &[u8], out: &mut Vec<u16>) {
    out.extend(src.iter().map(|&b| u16::from(b)));
}

/// Single-pass UTF-8 -> UTF-16 transcoder for validated Rust `&str` inputs:
/// widens 16-byte ASCII runs via NEON (`vmovl_u8`) and decodes rare multi-byte
/// sequences inline without UTF-8 validation or V8's 2-pass `simdutf` scan.
#[cfg_attr(not(debug_assertions), inline(always))]
fn transcode_utf8_to_utf16(val: &str, ascii_prefix: usize, out: &mut Vec<u16>) {
    out.clear();
    let bytes = val.as_bytes();
    out.reserve(bytes.len());
    if ascii_prefix > 0 {
        widen_ascii_into(&bytes[..ascii_prefix], out);
    }
    let mut i = ascii_prefix;
    let len = bytes.len();
    while i < len {
        let b0 = bytes[i];
        if b0 < 0x80 {
            // Fast-forward entire ASCII run before next multi-byte character.
            let rem = &bytes[i..];
            let run = find_first_non_ascii(rem).unwrap_or(rem.len());
            widen_ascii_into(&rem[..run], out);
            i += run;
            continue;
        }
        if b0 < 0xE0 {
            let cp = ((u32::from(b0 & 0x1F)) << 6) | u32::from(bytes[i + 1] & 0x3F);
            out.push(cp as u16);
            i += 2;
        } else if b0 < 0xF0 {
            let cp = ((u32::from(b0 & 0x0F)) << 12)
                | ((u32::from(bytes[i + 1] & 0x3F)) << 6)
                | u32::from(bytes[i + 2] & 0x3F);
            out.push(cp as u16);
            i += 3;
        } else {
            let cp = ((u32::from(b0 & 0x07)) << 18)
                | ((u32::from(bytes[i + 1] & 0x3F)) << 12)
                | ((u32::from(bytes[i + 2] & 0x3F)) << 6)
                | u32::from(bytes[i + 3] & 0x3F);
            let adj = cp - 0x1_0000;
            out.push((0xD800 + (adj >> 10)) as u16);
            out.push((0xDC00 + (adj & 0x3FF)) as u16);
            i += 4;
        }
    }
}

thread_local! {
    static FETCH_UTF16_SCRATCH: std::cell::RefCell<Vec<u16>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg_attr(not(debug_assertions), inline(always))]
fn v8_str_fast<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    val: &str,
) -> Option<v8::Local<'a, v8::String>> {
    if val.is_empty() {
        return Some(v8::String::empty(scope));
    }
    let bytes = val.as_bytes();
    let Some(first_non_ascii) = find_first_non_ascii(bytes) else {
        return v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Normal);
    };
    // Valid UTF-8 is pure Latin-1 (U+0000..=U+00FF) iff every byte from
    // `first_non_ascii` onward is < 0xC4 (2-byte Latin-1 lead bytes are 0xC2/0xC3).
    if all_bytes_lt_0xc4(&bytes[first_non_ascii..]) {
        if bytes.len() <= 4096 {
            let mut stack = [0u8; 4096];
            stack[..first_non_ascii].copy_from_slice(&bytes[..first_non_ascii]);
            let mut out = first_non_ascii;
            let mut i = first_non_ascii;
            while i < bytes.len() {
                let b = bytes[i];
                if b < 0x80 {
                    stack[out] = b;
                    out += 1;
                    i += 1;
                } else {
                    stack[out] = ((b & 0x03) << 6) | (bytes[i + 1] & 0x3F);
                    out += 1;
                    i += 2;
                }
            }
            return v8::String::new_from_one_byte(scope, &stack[..out], v8::NewStringType::Normal);
        }
        let mut latin1 = Vec::with_capacity(bytes.len());
        latin1.extend_from_slice(&bytes[..first_non_ascii]);
        let mut i = first_non_ascii;
        while i < bytes.len() {
            let b = bytes[i];
            if b < 0x80 {
                latin1.push(b);
                i += 1;
            } else {
                latin1.push(((b & 0x03) << 6) | (bytes[i + 1] & 0x3F));
                i += 2;
            }
        }
        return v8::String::new_from_one_byte(scope, &latin1, v8::NewStringType::Normal);
    }
    // Non-Latin-1 valid UTF-8 (e.g. NewsSite-Nuxt bundles/JSON containing curly
    // quotes `’`/`“` or em-dashes `—`): single-pass NEON/SWAR UTF-16 transcode
    // into `new_from_two_byte`, bypassing V8's 2-pass `simdutf` UTF-8 validator.
    FETCH_UTF16_SCRATCH.with(|cell| {
        if let Ok(mut buf) = cell.try_borrow_mut() {
            transcode_utf8_to_utf16(val, first_non_ascii, &mut buf);
            let res = v8::String::new_from_two_byte(scope, &buf, v8::NewStringType::Normal);
            if buf.capacity() > 262_144 {
                buf.clear();
                buf.shrink_to(65_536);
            }
            res
        } else {
            let mut tmp = Vec::with_capacity(bytes.len());
            transcode_utf8_to_utf16(val, first_non_ascii, &mut tmp);
            v8::String::new_from_two_byte(scope, &tmp, v8::NewStringType::Normal)
        }
    })
}

#[inline]
fn v8_str_array_fast<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    items: &[String],
) -> v8::Local<'a, v8::Array> {
    let arr = v8::Array::new(scope, items.len() as i32);
    for (i, s) in items.iter().enumerate() {
        if let Some(vs) = v8_str_fast(scope, s) {
            let _ = arr.set_index(scope, i as u32, vs.into());
        }
    }
    arr
}

#[inline]
fn v8_headers_obj_fast<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    map: &HashMap<String, String>,
) -> v8::Local<'a, v8::Object> {
    let obj = v8::Object::new(scope);
    for (k, v) in map {
        let key = if k.is_ascii() {
            v8::String::new_from_one_byte(scope, k.as_bytes(), v8::NewStringType::Internalized)
        } else {
            v8::String::new(scope, k)
        };
        if let (Some(k), Some(v)) = (key, v8_str_fast(scope, v)) {
            let _ = obj.set(scope, k.into(), v.into());
        }
    }
    obj
}

#[inline]
fn set_ikey_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &[u8],
    val: &str,
) {
    if let Some(v) = v8_str_fast(scope, val) {
        set_ikey_val(scope, obj, key, v.into());
    }
}

#[inline]
fn set_ikey_ascii(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &[u8],
    val: &str,
) {
    let v = if val.is_empty() {
        Some(v8::String::empty(scope))
    } else {
        v8::String::new_from_one_byte(scope, val.as_bytes(), v8::NewStringType::Normal)
    };
    if let Some(v) = v {
        set_ikey_val(scope, obj, key, v.into());
    }
}

#[inline]
fn set_ikey_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &[u8],
    val: bool,
) {
    let v = v8::Boolean::new(scope, val);
    set_ikey_val(scope, obj, key, v.into());
}

#[inline]
fn set_ikey_u32(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &[u8],
    val: u32,
) {
    let v = v8::Integer::new_from_unsigned(scope, val);
    set_ikey_val(scope, obj, key, v.into());
}

#[inline]
fn set_ikey_f64(
    scope: &mut v8::PinScope<'_, '_>,
    obj: v8::Local<'_, v8::Object>,
    key: &[u8],
    val: f64,
) {
    let v = v8::Number::new(scope, val);
    set_ikey_val(scope, obj, key, v.into());
}

impl FetchOpResponse {
    pub(crate) fn encode_v8<'a, 'i>(
        &self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> v8::Local<'a, v8::Value> {
        let obj = v8::Object::new(scope);
        set_ikey_u32(scope, obj, b"status", u32::from(self.status));
        if let Some(s) = &self.status_text {
            set_ikey_str(scope, obj, b"status_text", s);
        }
        set_ikey_str(scope, obj, b"url", &self.url);
        if let Some(s) = &self.final_url {
            set_ikey_str(scope, obj, b"final_url", s);
        }
        if let Some(b) = self.redirected {
            set_ikey_bool(scope, obj, b"redirected", b);
        }
        if let Some(chain) = &self.redirect_chain {
            let arr = v8_str_array_fast(scope, chain);
            set_ikey_val(scope, obj, b"redirect_chain", arr.into());
        }
        let hdrs = v8_headers_obj_fast(scope, &self.headers);
        set_ikey_val(scope, obj, b"headers", hdrs.into());
        if let Some(s) = &self.response_type {
            set_ikey_ascii(scope, obj, b"responseType", s);
        }
        if let Some(b) = self.cors_tainted {
            set_ikey_bool(scope, obj, b"corsTainted", b);
        }
        if let Some(b) = self.cors_exposed {
            set_ikey_bool(scope, obj, b"corsExposed", b);
        }
        if let Some(s) = &self.next_hop_protocol {
            set_ikey_ascii(scope, obj, b"nextHopProtocol", s);
        }
        if let Some(b) = self.from_cache {
            set_ikey_bool(scope, obj, b"fromCache", b);
        }
        if self.revalidated_304 {
            set_ikey_bool(scope, obj, b"revalidated304", true);
        }
        if let Some(n) = self.encoded_body_size {
            set_ikey_f64(scope, obj, b"encodedBodySize", n as f64);
        }
        if let Some(n) = self.decoded_body_size {
            set_ikey_f64(scope, obj, b"decodedBodySize", n as f64);
        }
        if let Some(s) = &self.content_encoding {
            set_ikey_ascii(scope, obj, b"contentEncoding", s);
        }
        if let Some(n) = self.redirect_count {
            set_ikey_u32(scope, obj, b"redirectCount", n as u32);
        }
        if let Some(n) = self.redirect_start_ms {
            set_ikey_f64(scope, obj, b"redirectStartMs", n);
        }
        if let Some(n) = self.redirect_end_ms {
            set_ikey_f64(scope, obj, b"redirectEndMs", n);
        }
        if let Some(n) = self.response_start_ms {
            set_ikey_f64(scope, obj, b"responseStartMs", n);
        }
        if let Some(n) = self.first_interim_response_start_ms {
            set_ikey_f64(scope, obj, b"firstInterimResponseStartMs", n);
        }
        if let Some(n) = self.final_response_headers_start_ms {
            set_ikey_f64(scope, obj, b"finalResponseHeadersStartMs", n);
        }
        if let Some(b) = self.tao_passed {
            set_ikey_bool(scope, obj, b"taoPassed", b);
        }
        if let Some(b) = self.is_opaque_no_cors {
            set_ikey_bool(scope, obj, b"isOpaqueNoCors", b);
        }
        if let Some(s) = &self.server_timing {
            set_ikey_str(scope, obj, b"serverTiming", s);
        }
        if let Some(s) = &self.body_decode_error {
            set_ikey_str(scope, obj, b"bodyDecodeError", s);
        }
        if self.body_is_exact_utf8 {
            set_ikey_bool(scope, obj, b"bodyIsExactUtf8", true);
        }
        if let Some(s) = &self.body {
            set_ikey_str(scope, obj, b"body", s);
        }
        if let Some(s) = &self.body_base64 {
            set_ikey_ascii(scope, obj, b"bodyBase64", s);
        }
        if self.blocked {
            set_ikey_bool(scope, obj, b"blocked", true);
        }
        if let Some(s) = &self.error {
            set_ikey_str(scope, obj, b"error", s);
        }
        if self.cors_blocked {
            set_ikey_bool(scope, obj, b"corsBlocked", true);
        }
        if let Some(s) = &self.cors_error {
            set_ikey_str(scope, obj, b"corsError", s);
        }
        if let Some(sid) = self.stream_id {
            set_ikey_f64(scope, obj, b"streamId", sid as f64);
        }
        obj.into()
    }
}

impl ToV8Object for FetchOpResponse {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        Ok(self.encode_v8(scope))
    }
}

/// Chunk / control reply for `__DITING_STREAM_READ`, `__DITING_STREAM_ABORT`,
/// and `__DITING_STREAM_WAIT_DONE`.
#[derive(Clone, Debug, Default)]
pub(crate) struct FetchStreamReply {
    pub done: Option<bool>,
    pub aborted: bool,
    pub error: Option<String>,
    /// Raw chunk bytes materialized directly as a zero-copy `v8::Uint8Array`.
    pub chunk: Option<Vec<u8>>,
    /// Total decoded body bytes observed over the wire when stream finishes.
    pub total_bytes: Option<usize>,
}

impl FetchStreamReply {
    pub(crate) fn encode_v8<'a, 'i>(
        &self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> v8::Local<'a, v8::Value> {
        let obj = v8::Object::new(scope);
        if let Some(done) = self.done {
            set_ikey_bool(scope, obj, b"done", done);
        }
        if self.aborted {
            set_ikey_bool(scope, obj, b"aborted", true);
        }
        if let Some(err) = &self.error {
            set_ikey_str(scope, obj, b"error", err);
        }
        if let Some(bytes) = &self.chunk {
            let len = bytes.len();
            let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes.clone()).make_shared();
            let ab = v8::ArrayBuffer::with_backing_store(scope, &store);
            if let Some(u8a) = v8::Uint8Array::new(scope, ab, 0, len) {
                set_ikey_val(scope, obj, b"chunk", u8a.into());
            }
        }
        if let Some(total) = self.total_bytes {
            set_ikey_f64(scope, obj, b"totalBytes", total as f64);
        }
        obj.into()
    }
}

impl ToV8Object for FetchStreamReply {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        Ok(self.encode_v8(scope))
    }
}

/// Unified async resolution payload for `op_fetch_url_body`.
pub(crate) enum FetchOpPayload {
    Response(Box<FetchOpResponse>),
    Stream(FetchStreamReply),
    Empty,
}

impl FetchOpPayload {
    pub(crate) fn response(resp: FetchOpResponse) -> Self {
        Self::Response(Box::new(resp))
    }
}

impl AsyncV8Value for FetchOpPayload {
    fn to_v8<'a, 'i>(&self, scope: &mut v8::PinScope<'a, 'i>) -> v8::Local<'a, v8::Value> {
        match self {
            Self::Response(resp) => resp.encode_v8(scope),
            Self::Stream(rep) => rep.encode_v8(scope),
            Self::Empty => v8::Object::new(scope).into(),
        }
    }
}

/// Mirrored settlement entry held by `FetchSettlements` (#226 watchdog recovery).
#[derive(Clone, Debug)]
pub(crate) enum FetchSettlement {
    Ok(Box<FetchOpResponse>),
    Err(String),
}

impl FetchSettlement {
    pub(crate) fn ok(resp: FetchOpResponse) -> Self {
        Self::Ok(Box::new(resp))
    }

    pub(crate) fn approx_bytes(&self) -> usize {
        match self {
            Self::Ok(resp) => resp.approx_bytes(),
            Self::Err(msg) => msg.len().saturating_add(1),
        }
    }
}

impl ToV8Object for FetchSettlement {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        match self {
            Self::Ok(resp) => resp.to_v8_object(scope),
            Self::Err(msg) => {
                let mut s = String::with_capacity(msg.len() + 1);
                s.push('\0');
                s.push_str(&msg);
                Ok(v8_str_fast(scope, &s)
                    .unwrap_or_else(|| v8::String::empty(scope))
                    .into())
            }
        }
    }
}

/// Send-clonable inputs both fetch drivers (the deferred async op and the
/// sync-XHR op) hand to `fetch_url_walk`. Nothing here borrows OpState —
/// the sync driver runs the walk on a worker thread, where the Rc/RefCell
/// state cannot follow. Failure network events recorded mid-walk are
/// collected here and replayed by the driver.
pub(crate) struct FetchWalkDeps {
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) custom_headers: HashMap<String, String>,
    pub(crate) body_bytes: Vec<u8>,
    pub(crate) page_origin: String,
    pub(crate) mode: String,
    pub(crate) redirect_mode: String,
    pub(crate) credentials: super::FetchCredentials,
    pub(crate) cookie_jar: Option<std::sync::Arc<diting_net::cookies::CookieJar>>,
    pub(crate) in_flight: Option<std::sync::Arc<std::sync::atomic::AtomicU32>>,
    pub(crate) in_flight_list:
        Option<std::sync::Arc<std::sync::Mutex<Vec<diting_net::InFlightScripted>>>>,
    pub(crate) http_client: Option<std::sync::Arc<diting_net::HttpClient>>,
    pub(crate) proxy_url: Option<String>,
    pub(crate) document_url: String,
    pub(crate) referrer_policy: String,
    pub(crate) referrer_init: String,
    pub(crate) callbacks: Option<std::sync::Arc<diting_net::CallbackRegistry>>,
    pub(crate) failures: Vec<super::fetch_ops::fetch_ops_preload::FetchFailure>,
    /// Unix seconds at op entry (#229) — request dispatch, before the first
    /// hop goes out.
    pub(crate) started_unix: f64,
    pub(crate) allow_stream: bool,
    pub(crate) force_stream: bool,
    pub(crate) has_explicit_signal: bool,
    pub(crate) cache_mode: String,
    pub(crate) live_stream: Option<super::state::LiveFetchStream>,
    pub(crate) intercept_tx: Option<tokio::sync::mpsc::Sender<super::state::InterceptedRequest>>,
    pub(crate) intercept_row_id: Option<String>,
    pub(crate) intercept_resource_type: String,
    pub(crate) sw_initial_hop: Option<(String, u16, String, String)>,
    pub(crate) base_custom_headers: HashMap<String, String>,
    pub(crate) hop_headers_replaced: bool,
    pub(crate) cache_disabled: bool,
    pub(crate) preflight_cache: std::sync::Arc<std::sync::Mutex<super::cors::CorsPreflightCache>>,
    pub(crate) http_cache: std::sync::Arc<diting_net::HttpCache>,
    pub(crate) basic_auth_store:
        std::sync::Arc<std::sync::Mutex<super::fetch_auth::BasicAuthStore>>,
    pub(crate) explicit_basic_auth: Option<(String, String)>,
    pub(crate) force_preflight: bool,
    pub(crate) is_stream_upload: bool,
    pub(crate) require_b64: bool,
    pub(crate) csp_policy: Option<crate::security::CspPolicyList>,
    pub(crate) csp_kind: Option<String>,
    pub(crate) csp_nonce: Option<String>,
    pub(crate) csp_blocked_url: Option<String>,
    pub(crate) skip_doc_csp: bool,
    pub(crate) upgrade_insecure_requests: bool,
    pub(crate) site_chain: Vec<String>,
    pub(crate) initiator_url: Option<String>,
}

impl FetchWalkDeps {
    pub(crate) fn push_failure(
        &mut self,
        method: &str,
        reason: String,
        kind: diting_net::NetFailure,
        final_url: &str,
        redirects: &[diting_net::RedirectHop],
    ) {
        self.failures
            .push(super::fetch_ops::fetch_ops_preload::FetchFailure {
                url: self.url.clone(),
                method: method.to_string(),
                reason,
                kind,
                final_url: final_url.to_string(),
                redirects: redirects.to_vec(),
                started: self.started_unix,
            });
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn blocked_outcome(
        &mut self,
        method: &str,
        error: String,
        kind: diting_net::NetFailure,
        fail_url: &str,
        json_url: &str,
        redirect_hops: &[diting_net::RedirectHop],
        redirect_chain: &[String],
        cors: bool,
    ) -> super::fetch_ops::fetch_ops_preload::FetchWalkOutcome {
        self.push_failure(method, error.clone(), kind, fail_url, redirect_hops);
        let resp = if cors {
            FetchOpResponse::cors_blocked(json_url, error, Some(redirect_chain.to_vec()))
        } else {
            FetchOpResponse::blocked_with_chain(json_url, error, redirect_chain.to_vec())
        };
        super::fetch_ops::fetch_ops_preload::FetchWalkOutcome {
            resp,
            network: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave20c_v8_str_fast_ascii_latin1_and_utf8_parity() {
        let mut rt = crate::runtime::JsRuntime::new();
        rt.runtime.with_scope(|scope| {
            let ascii = "https://example.test/api/v1/articles?page=2";
            let s_ascii = v8_str_fast(scope, ascii).unwrap();
            assert!(s_ascii.is_onebyte());
            assert_eq!(s_ascii.to_rust_string_lossy(scope), ascii);

            let latin1_small = "Caf\u{00E9} \u{00A9} 2026\u{00A0}na\u{00EF}ve \u{00FF}";
            let s_l1 = v8_str_fast(scope, latin1_small).unwrap();
            assert!(s_l1.is_onebyte());
            assert_eq!(s_l1.to_rust_string_lossy(scope), latin1_small);

            let latin1_big = latin1_small.repeat(300);
            assert!(latin1_big.len() > 4096);
            let s_l1_big = v8_str_fast(scope, &latin1_big).unwrap();
            assert!(s_l1_big.is_onebyte());
            assert_eq!(s_l1_big.to_rust_string_lossy(scope), latin1_big);

            let utf8_non_l1 = "Breaking \u{2014} don\u{2019}t miss \u{4E2D}\u{6587} \u{1F680}";
            let s_u8 = v8_str_fast(scope, utf8_non_l1).unwrap();
            assert!(!s_u8.is_onebyte());
            assert_eq!(s_u8.to_rust_string_lossy(scope), utf8_non_l1);

            // Large mostly-ASCII payload with rare BMP punctuation + emoji (NewsSite-Nuxt shape).
            let mut mixed_big = "a".repeat(32_768);
            mixed_big.push_str("\u{2019}quote\u{2014}");
            mixed_big.push_str(&"b".repeat(16_384));
            mixed_big.push_str("\u{1F680}\u{00E9}\u{0100}");
            mixed_big.push_str(&"c".repeat(4_099));
            let s_mb = v8_str_fast(scope, &mixed_big).unwrap();
            assert!(!s_mb.is_onebyte());
            assert_eq!(s_mb.to_rust_string_lossy(scope), mixed_big);

            // Verify every non-ASCII offset 0..=33 for SIMD/SWAR lane-boundary accuracy.
            for off in 0..=33 {
                let s = format!("{}\u{2019}tail", "x".repeat(off));
                assert_eq!(find_first_non_ascii(s.as_bytes()), Some(off));
                let vs = v8_str_fast(scope, &s).unwrap();
                assert_eq!(vs.to_rust_string_lossy(scope), s);
            }

            let mut hdrs = HashMap::new();
            hdrs.insert(
                "content-type".to_string(),
                "application/json; charset=utf-8".to_string(),
            );
            hdrs.insert("x-custom".to_string(), "Caf\u{00E9}".to_string());
            let resp = FetchOpResponse {
                status: 200,
                status_text: Some("OK".to_string()),
                url: ascii.to_string(),
                headers: hdrs,
                body: Some(latin1_small.to_string()),
                redirect_chain: Some(vec![ascii.to_string()]),
                ..FetchOpResponse::default()
            };
            let encoded = resp.encode_v8(scope);
            let obj = v8::Local::<v8::Object>::try_from(encoded).unwrap();
            let kb = v8::String::new(scope, "body").unwrap();
            let bv = obj.get(scope, kb.into()).unwrap();
            let bs = v8::Local::<v8::String>::try_from(bv).unwrap();
            assert!(bs.is_onebyte());
            assert_eq!(bs.to_rust_string_lossy(scope), latin1_small);
            let kh = v8::String::new(scope, "headers").unwrap();
            let ho = v8::Local::<v8::Object>::try_from(obj.get(scope, kh.into()).unwrap()).unwrap();
            let kx = v8::String::new(scope, "x-custom").unwrap();
            assert_eq!(
                ho.get(scope, kx.into())
                    .unwrap()
                    .to_rust_string_lossy(scope),
                "Caf\u{00E9}"
            );
        });
    }
}
