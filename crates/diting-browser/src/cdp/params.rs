//! How the bridge reads a command's parameters: the way Chrome reads them
//! (Chrome 158, measured with raw-CDP probes). Chrome reads every declared
//! field before it looks at any value, and a field of the wrong kind — a
//! `null` too, which is not a field left out — is `-32602` "Invalid
//! parameters" whatever else is wrong with the call. An integer is a JSON
//! number that is whole and fits an `int32_t`: `100.0` and `1e2` pass,
//! `100.5` and `1e30` do not. A field Chrome does not declare is ignored.
//!
//! So a command reads all of its fields first — the ones it uses and the
//! ones it only declares ([`kinds`]) — and only then looks at values, and
//! refuses what the engine cannot apply after that.
//!
//! Every reader here is also the one door for a `params` that is not an
//! object: a `null` is as good as left out, anything else is "Invalid
//! parameters". A command that reads no parameter at all takes any. Chrome
//! is uneven about that last case (158, measured): `Page.reload`,
//! `Network.enable` and `Target.getTargetInfo` refuse `[]` — as they do here,
//! they read a field — and `Page.enable`, `DOM.enable` and `Target.getTargets`
//! refuse it too, where here they take it; `Page.disable`, `Runtime.enable`
//! and `CSS.enable` take it. Chrome also adds to every such error a `data`
//! note of its own deserializer, with a byte position in its CBOR copy of
//! the frame: that is not copied.
use serde_json::Value;

use super::Failure;

/// A value Chrome refuses to read, in the words of its check.
pub(super) fn invalid(message: &str) -> Failure {
    Failure::Invalid(message.to_string())
}

pub(super) fn invalid_params() -> Failure {
    invalid("Invalid parameters")
}

/// A field Chrome declares as a string. A `null` is a wrong kind, not a
/// field left out.
pub(super) fn string<'a>(params: &'a Value, field: &str) -> Result<&'a str, Failure> {
    optional(params, field, Value::as_str)?.ok_or_else(invalid_params)
}

pub(super) fn optional_string<'a>(
    params: &'a Value,
    field: &str,
) -> Result<Option<&'a str>, Failure> {
    optional(params, field, Value::as_str)
}

pub(super) fn boolean(params: &Value, field: &str) -> Result<bool, Failure> {
    optional(params, field, Value::as_bool)?.ok_or_else(invalid_params)
}

pub(super) fn optional_boolean(params: &Value, field: &str) -> Result<Option<bool>, Failure> {
    optional(params, field, Value::as_bool)
}

pub(super) fn integer(params: &Value, field: &str) -> Result<i64, Failure> {
    optional(params, field, int32)?.ok_or_else(invalid_params)
}

pub(super) fn optional_integer(params: &Value, field: &str) -> Result<Option<i64>, Failure> {
    optional(params, field, int32)
}

pub(super) fn number(params: &Value, field: &str) -> Result<f64, Failure> {
    optional(params, field, Value::as_f64)?.ok_or_else(invalid_params)
}

pub(super) fn optional_number(params: &Value, field: &str) -> Result<Option<f64>, Failure> {
    optional(params, field, Value::as_f64)
}

/// An array of strings, whole: one entry of another kind and the field is.
pub(super) fn texts<'a>(params: &'a Value, field: &str) -> Result<Option<Vec<&'a str>>, Failure> {
    optional(params, field, |value| {
        value.as_array()?.iter().map(|item| item.as_str()).collect()
    })
}

/// A field Chrome declares as an object, whole, for whoever reads inside
/// it: the bridge does not declare what is in it.
pub(super) fn object<'a>(params: &'a Value, field: &str) -> Result<Option<&'a Value>, Failure> {
    optional(params, field, as_object)
}

fn as_object(value: &Value) -> Option<&Value> {
    value.is_object().then_some(value)
}

/// The kind of a field a command declares and the bridge does not read.
#[derive(Clone, Copy)]
pub(super) enum Kind {
    Bool,
    Integer,
    Number,
    Text,
    /// An array of strings.
    Texts,
}

/// Read every field in `fields` for its kind — and nothing else: none of
/// them is used.
pub(super) fn kinds(params: &Value, fields: &[(&str, Kind)]) -> Result<(), Failure> {
    if params.is_null() {
        return Ok(());
    }
    if !params.is_object() {
        return Err(invalid_params());
    }
    for (field, kind) in fields {
        let Some(value) = params.get(field) else {
            continue;
        };
        let is = match kind {
            Kind::Bool => value.is_boolean(),
            Kind::Integer => int32(value).is_some(),
            Kind::Number => value.is_number(),
            Kind::Text => value.is_string(),
            Kind::Texts => value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string)),
        };
        if !is {
            return Err(invalid_params());
        }
    }
    Ok(())
}

/// The field under `name`, read through `of`: `None` when it was left out.
/// No reader takes a `null` for a field, so one is a wrong kind.
pub(super) fn optional<'a, T>(
    params: &'a Value,
    field: &str,
    of: fn(&'a Value) -> Option<T>,
) -> Result<Option<T>, Failure> {
    if params.is_null() {
        return Ok(None);
    }
    if !params.is_object() {
        return Err(invalid_params());
    }
    match params.get(field) {
        None => Ok(None),
        Some(value) => of(value).map(Some).ok_or_else(invalid_params),
    }
}

/// A JSON number that is whole and fits an `int32_t`.
pub(super) fn int32(value: &Value) -> Option<i64> {
    value
        .as_f64()
        .filter(|number| {
            number.fract() == 0.0 && (-2_147_483_648.0..=2_147_483_647.0).contains(number)
        })
        .map(|number| number as i64)
}

pub(super) const MAX_TARGET_FILTER_ENTRIES: usize = 64;

pub(super) fn valid_proxy_server(raw: &str) -> bool {
    valid_proxy_server_with_private(raw, diting::diting_net::env_allows_private_network())
}

pub(super) fn valid_proxy_server_with_private(raw: &str, allow_private: bool) -> bool {
    if raw.is_empty() || raw.len() > 1024 || raw.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return false;
    }
    let parsed = if raw.contains("://") {
        url::Url::parse(raw).ok().filter(|u| {
            matches!(u.scheme(), "http" | "https" | "socks5" | "socks5h") && u.host_str().is_some()
        })
    } else {
        url::Url::parse(&format!("http://{raw}")).ok().filter(|u| {
            u.host_str().is_some()
                && u.query().is_none()
                && u.fragment().is_none()
                && matches!(u.path(), "" | "/")
        })
    };
    let Some(u) = parsed else {
        return false;
    };
    let check_url = if let Some(rest) = raw
        .strip_prefix("socks5h://")
        .or_else(|| raw.strip_prefix("socks5://"))
    {
        match url::Url::parse(&format!("http://{rest}")) {
            Ok(h) => h,
            Err(_) => return false,
        }
    } else {
        u
    };
    if !allow_private && is_private_proxy_host(&check_url) {
        return false;
    }
    diting::diting_net::client::validate_url(&check_url, allow_private).is_ok()
}

fn is_private_proxy_host(u: &url::Url) -> bool {
    match u.host() {
        Some(url::Host::Ipv4(ip)) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || (ip.octets()[0] == 100 && (ip.octets()[1] & 0b1100_0000) == 64)
        }
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|v4| v4.is_loopback() || v4.is_private() || v4.is_link_local())
        }
        Some(url::Host::Domain(d)) => {
            let lower = d.trim_end_matches('.').to_ascii_lowercase();
            lower == "localhost"
                || lower.ends_with(".localhost")
                || lower == "metadata.google.internal"
        }
        None => true,
    }
}

pub(super) fn validate_target_filter(params: &Value) -> Result<(), Failure> {
    if params
        .get("filter")
        .and_then(Value::as_array)
        .is_some_and(|a| a.len() > MAX_TARGET_FILTER_ENTRIES)
    {
        return Err(invalid("Target filter exceeds maximum entries"));
    }
    Ok(())
}

pub(super) fn validate_target_url(url: &str) -> Result<(), Failure> {
    crate::server::validate_url_framing(url).map_err(|_| invalid("Invalid target URL"))
}

#[cfg(test)]
mod proxy_ssrf_tests {
    use super::*;

    #[test]
    fn valid_proxy_server_blocks_private_and_metadata_hosts_by_default() {
        for bad in [
            "http://127.0.0.1:8080",
            "http://169.254.169.254:80",
            "http://[::1]:8080",
            "socks5://10.0.0.1:1080",
            "http://localhost:3128",
            "http://127.0.0.1:8080\r\nX-Evil: 1",
            "ftp://proxy.example.com:8080",
        ] {
            assert!(
                !valid_proxy_server_with_private(bad, false),
                "proxy {bad:?} must be rejected when allow_private=false"
            );
        }
        assert!(valid_proxy_server_with_private(
            "http://proxy.example.com:8080",
            false
        ));
        assert!(valid_proxy_server_with_private(
            "socks5h://proxy.example.com:1080",
            false
        ));
        assert!(valid_proxy_server_with_private(
            "http://127.0.0.1:8080",
            true
        ));
    }
}
