//! W3C WebDriver BiDi `storage` module:
//! - `storage.getCookies`
//! - `storage.setCookie`
//! - `storage.deleteCookies`

use std::collections::HashSet;
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use diting::diting_net::CookieJar;
use diting::diting_net::cookies::{CookieInfo, domain_matches_host, http_date};
use serde_json::{Value, json};
use url::Url;

use crate::server::validation::{MAX_COOKIE_PATH_LEN, has_control_chars};

use super::envelope::BidiError;
use super::hub::{BidiHub, resolve_user_context_jar};

/// Maximum JS safe integer (`2^53 - 1`), upper bound for W3C BiDi `js-uint`.
const MAX_SAFE_JS_UINT: u64 = 9_007_199_254_740_991;
const MAX_COOKIE_VALUE_BYTES: usize = 64 * 1024;
const MAX_DEFAULT_SAME_SITE_ENTRIES: usize = 8192;

type DefaultSameSiteKey = (u64, String, String, String);

fn default_same_site_set() -> &'static StdMutex<HashSet<DefaultSameSiteKey>> {
    static SET: OnceLock<StdMutex<HashSet<DefaultSameSiteKey>>> = OnceLock::new();
    SET.get_or_init(|| StdMutex::new(HashSet::new()))
}

fn norm_cookie_path(path: &str) -> &str {
    if path.is_empty() { "/" } else { path }
}

pub(crate) fn mark_default_same_site_pub(
    jar_id: u64,
    domain: &str,
    name: &str,
    path: &str,
    is_default: bool,
) {
    mark_default_same_site(jar_id, domain, name, path, is_default);
}

fn mark_default_same_site(jar_id: u64, domain: &str, name: &str, path: &str, is_default: bool) {
    let key = (
        jar_id,
        domain.trim().trim_start_matches('.').to_ascii_lowercase(),
        name.to_string(),
        norm_cookie_path(path).to_string(),
    );
    if let Ok(mut set) = default_same_site_set().lock() {
        if is_default {
            if set.len() >= MAX_DEFAULT_SAME_SITE_ENTRIES {
                set.clear();
            }
            set.insert(key);
        } else {
            set.remove(&key);
        }
    }
}

fn clear_default_same_site_jar(jar_id: u64) {
    if let Ok(mut set) = default_same_site_set().lock() {
        set.retain(|k| k.0 != jar_id);
    }
}

fn is_default_same_site(jar_id: u64, c: &CookieInfo) -> bool {
    let key = (
        jar_id,
        c.domain.trim().trim_start_matches('.').to_ascii_lowercase(),
        c.name.clone(),
        norm_cookie_path(&c.path).to_string(),
    );
    default_same_site_set()
        .lock()
        .is_ok_and(|set| set.contains(&key))
}

fn inv(msg: impl Into<String>) -> BidiError {
    BidiError::invalid_argument(msg)
}

/// Decode a W3C BiDi `network.BytesValue` (`{ type: "string"|"base64", value }`).
pub(crate) fn parse_bytes_value(val: &Value, max_bytes: usize) -> Result<Vec<u8>, BidiError> {
    let obj = val
        .as_object()
        .ok_or_else(|| inv("BytesValue must be an object"))?;
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| inv("BytesValue requires string 'type'"))?;
    let raw = obj
        .get("value")
        .and_then(Value::as_str)
        .ok_or_else(|| inv("BytesValue requires string 'value'"))?;
    let bytes = match kind {
        "string" if raw.len() <= max_bytes => raw.as_bytes().to_vec(),
        "base64" if raw.len() <= (max_bytes / 3 + 2) * 4 => {
            base64::engine::general_purpose::STANDARD
                .decode(raw)
                .map_err(|_| inv("invalid base64 in BytesValue"))?
        }
        "string" | "base64" => return Err(inv("BytesValue exceeds size limit")),
        other => return Err(inv(format!("unsupported BytesValue type: {other}"))),
    };
    if bytes.len() > max_bytes {
        return Err(inv("BytesValue exceeds size limit"));
    }
    Ok(bytes)
}

/// Decode a W3C BiDi `network.BytesValue` as a UTF-8 string.
pub(crate) fn parse_bytes_value_string(val: &Value, max_bytes: usize) -> Result<String, BidiError> {
    String::from_utf8(parse_bytes_value(val, max_bytes)?)
        .map_err(|_| inv("BytesValue must decode to valid UTF-8"))
}

/// Dispatch any `storage.*` command for active session `sid`.
pub(crate) async fn dispatch(
    hub: &BidiHub,
    sid: &str,
    method: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    match method {
        "storage.getCookies" => handle_get_cookies(hub, sid, params).await,
        "storage.setCookie" => handle_set_cookie(hub, sid, params).await,
        "storage.deleteCookies" => handle_delete_cookies(hub, sid, params).await,
        _ => Err(BidiError::unknown_command(format!(
            "unknown storage command: {method}"
        ))),
    }
}

enum PartitionSpec {
    Default,
    Context(String),
    StorageKey {
        user_context: Option<String>,
        source_origin: Option<String>,
    },
}

struct ResolvedPartition {
    jar: Arc<CookieJar>,
    partition_key: Value,
    /// When `Some(host)`, filter cookies to those matching `host` (empty string
    /// denotes an opaque origin that matches no HTTP cookies).
    origin_host: Option<String>,
}

#[derive(Default)]
struct CookieFilter {
    name: Option<String>,
    value: Option<Vec<u8>>,
    domain: Option<String>,
    path: Option<String>,
    size: Option<u64>,
    http_only: Option<bool>,
    secure: Option<bool>,
    same_site: Option<&'static str>,
    expiry: Option<u64>,
}

impl CookieFilter {
    fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.value.is_none()
            && self.domain.is_none()
            && self.path.is_none()
            && self.size.is_none()
            && self.http_only.is_none()
            && self.secure.is_none()
            && self.same_site.is_none()
            && self.expiry.is_none()
    }

    fn matches(&self, jar_id: u64, c: &CookieInfo) -> bool {
        if let Some(ref name) = self.name
            && &c.name != name
        {
            return false;
        }
        if let Some(ref val) = self.value
            && c.value.as_bytes() != val.as_slice()
        {
            return false;
        }
        if let Some(ref dom) = self.domain
            && !c
                .domain
                .trim_start_matches('.')
                .eq_ignore_ascii_case(dom.trim().trim_start_matches('.'))
        {
            return false;
        }
        if let Some(ref path) = self.path {
            let got = norm_cookie_path(&c.path);
            if got != path.as_str() {
                return false;
            }
        }
        if let Some(size) = self.size
            && (c.name.len() + c.value.len()) as u64 != size
        {
            return false;
        }
        if let Some(ho) = self.http_only
            && c.http_only != ho
        {
            return false;
        }
        if let Some(sec) = self.secure
            && c.secure != sec
        {
            return false;
        }
        if let Some(ss) = self.same_site
            && bidi_same_site(jar_id, c) != ss
        {
            return false;
        }
        if let Some(exp) = self.expiry
            && cookie_expiry_secs(c) != Some(exp)
        {
            return false;
        }
        true
    }
}

fn parse_js_uint(val: &Value, field: &str) -> Result<u64, BidiError> {
    if let Some(n) = val.as_u64() {
        return (n <= MAX_SAFE_JS_UINT)
            .then_some(n)
            .ok_or_else(|| inv(format!("'{field}' must be a non-negative safe integer")));
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
        && f.fract() == 0.0
        && (0.0..=MAX_SAFE_JS_UINT as f64).contains(&f)
    {
        return Ok(f as u64);
    }
    Err(inv(format!(
        "'{field}' must be a non-negative safe integer"
    )))
}

fn parse_bidi_same_site_filter(val: &Value) -> Result<&'static str, BidiError> {
    match val
        .as_str()
        .ok_or_else(|| inv("'sameSite' must be a string"))?
    {
        "strict" => Ok("strict"),
        "lax" => Ok("lax"),
        "none" => Ok("none"),
        "default" => Ok("default"),
        other => Err(inv(format!("invalid sameSite value: {other}"))),
    }
}

fn parse_cookie_filter(params: &Value) -> Result<CookieFilter, BidiError> {
    let Some(val) = params.get("filter").filter(|v| !v.is_null()) else {
        return Ok(CookieFilter::default());
    };
    let obj = val
        .as_object()
        .ok_or_else(|| inv("'filter' must be an object"))?;
    let mut filter = CookieFilter::default();
    if let Some(v) = obj.get("name").filter(|v| !v.is_null()) {
        filter.name = Some(
            v.as_str()
                .ok_or_else(|| inv("filter 'name' must be a string"))?
                .to_string(),
        );
    }
    if let Some(v) = obj.get("value").filter(|v| !v.is_null()) {
        filter.value = Some(parse_bytes_value(v, MAX_COOKIE_VALUE_BYTES)?);
    }
    if let Some(v) = obj.get("domain").filter(|v| !v.is_null()) {
        filter.domain = Some(
            v.as_str()
                .ok_or_else(|| inv("filter 'domain' must be a string"))?
                .to_string(),
        );
    }
    if let Some(v) = obj.get("path").filter(|v| !v.is_null()) {
        filter.path = Some(
            v.as_str()
                .ok_or_else(|| inv("filter 'path' must be a string"))?
                .to_string(),
        );
    }
    if let Some(v) = obj.get("size").filter(|v| !v.is_null()) {
        filter.size = Some(parse_js_uint(v, "size")?);
    }
    if let Some(v) = obj.get("httpOnly").filter(|v| !v.is_null()) {
        filter.http_only = Some(
            v.as_bool()
                .ok_or_else(|| inv("filter 'httpOnly' must be a boolean"))?,
        );
    }
    if let Some(v) = obj.get("secure").filter(|v| !v.is_null()) {
        filter.secure = Some(
            v.as_bool()
                .ok_or_else(|| inv("filter 'secure' must be a boolean"))?,
        );
    }
    if let Some(v) = obj.get("sameSite").filter(|v| !v.is_null()) {
        filter.same_site = Some(parse_bidi_same_site_filter(v)?);
    }
    if let Some(v) = obj.get("expiry").filter(|v| !v.is_null()) {
        filter.expiry = Some(parse_js_uint(v, "expiry")?);
    }
    Ok(filter)
}

fn parse_partition(params: &Value) -> Result<PartitionSpec, BidiError> {
    let Some(val) = params.get("partition").filter(|v| !v.is_null()) else {
        return Ok(PartitionSpec::Default);
    };
    let obj = val
        .as_object()
        .ok_or_else(|| inv("'partition' must be an object"))?;
    match obj.get("type").and_then(Value::as_str) {
        Some("context") => {
            let cid = obj
                .get("context")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| inv("context partition requires non-empty string 'context'"))?;
            Ok(PartitionSpec::Context(cid.to_string()))
        }
        Some("storageKey") => {
            let user_context = match obj.get("userContext").filter(|v| !v.is_null()) {
                None => None,
                Some(v) => Some(
                    v.as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| inv("partition 'userContext' must be a non-empty string"))?
                        .to_string(),
                ),
            };
            let source_origin = match obj.get("sourceOrigin").filter(|v| !v.is_null()) {
                None => None,
                Some(v) => {
                    let s = v
                        .as_str()
                        .ok_or_else(|| inv("partition 'sourceOrigin' must be a string"))?;
                    if s.is_empty() || has_control_chars(s) || Url::parse(s).is_err() {
                        return Err(inv(format!("invalid partition sourceOrigin: {s}")));
                    }
                    Some(s.to_string())
                }
            };
            Ok(PartitionSpec::StorageKey {
                user_context,
                source_origin,
            })
        }
        Some(other) => Err(inv(format!("unsupported partition type: {other}"))),
        None => Err(inv("partition requires string 'type'")),
    }
}

async fn resolve_partition(
    hub: &BidiHub,
    sid: &str,
    spec: PartitionSpec,
) -> Result<ResolvedPartition, BidiError> {
    match spec {
        PartitionSpec::Default => {
            let (uc_id, jar, _engine) = resolve_user_context_jar(hub, sid, None, None).await?;
            Ok(ResolvedPartition {
                jar,
                partition_key: json!({ "userContext": uc_id }),
                origin_host: None,
            })
        }
        PartitionSpec::Context(cid) => {
            let (uc_id, jar, _engine) =
                resolve_user_context_jar(hub, sid, None, Some(&cid)).await?;
            Ok(ResolvedPartition {
                jar,
                partition_key: json!({ "userContext": uc_id }),
                origin_host: None,
            })
        }
        PartitionSpec::StorageKey {
            user_context,
            source_origin,
        } => {
            let (uc_id, jar, _engine) =
                resolve_user_context_jar(hub, sid, user_context.as_deref(), None).await?;
            if let Some(raw_origin) = source_origin {
                let parsed = Url::parse(&raw_origin)
                    .map_err(|_| inv(format!("invalid partition sourceOrigin: {raw_origin}")))?;
                let canonical = diting::whatwg_url_origin_str(&raw_origin).unwrap_or(raw_origin);
                let host = parsed.host_str().unwrap_or("").to_string();
                Ok(ResolvedPartition {
                    jar,
                    partition_key: json!({ "userContext": uc_id, "sourceOrigin": canonical }),
                    origin_host: Some(host),
                })
            } else {
                Ok(ResolvedPartition {
                    jar,
                    partition_key: json!({ "userContext": uc_id }),
                    origin_host: None,
                })
            }
        }
    }
}

fn cookie_matches_origin_host(c: &CookieInfo, origin_host: &str) -> bool {
    if origin_host.is_empty() {
        return false;
    }
    let cd = c.domain.trim_start_matches('.');
    if c.host_only == Some(true) {
        origin_host.eq_ignore_ascii_case(cd)
    } else {
        domain_matches_host(origin_host, &c.domain)
    }
}

fn bidi_same_site(jar_id: u64, c: &CookieInfo) -> &'static str {
    if c.same_site.eq_ignore_ascii_case("strict") {
        "strict"
    } else if c.same_site.eq_ignore_ascii_case("none") {
        "none"
    } else if c.same_site.is_empty()
        || c.same_site.eq_ignore_ascii_case("default")
        || is_default_same_site(jar_id, c)
    {
        "default"
    } else {
        "lax"
    }
}

fn cookie_expiry_secs(c: &CookieInfo) -> Option<u64> {
    if let Some(ts) = c.expires_f64.filter(|t| t.is_finite() && *t > 0.0) {
        return Some(ts.floor() as u64);
    }
    c.expires.filter(|&t| t > 0).map(|t| t as u64)
}

fn cookie_to_bidi_json(jar_id: u64, c: &CookieInfo) -> Value {
    let path = norm_cookie_path(&c.path);
    let domain = if c.host_only == Some(false) && !c.domain.starts_with('.') {
        format!(".{}", c.domain)
    } else {
        c.domain.clone()
    };
    let mut obj = json!({
        "name": c.name,
        "value": { "type": "string", "value": c.value },
        "domain": domain,
        "path": path,
        "size": c.name.len() + c.value.len(),
        "httpOnly": c.http_only,
        "secure": c.secure,
        "sameSite": bidi_same_site(jar_id, c),
    });
    if let Some(exp) = cookie_expiry_secs(c) {
        obj["expiry"] = json!(exp);
    }
    obj
}

fn validate_bidi_cookie_fields(
    name: &str,
    value: &str,
    raw_domain: &str,
    path: &str,
    secure: bool,
    host_only: bool,
    same_site: &str,
) -> Result<String, &'static str> {
    if name.is_empty() && value.is_empty() {
        return Err("cookie name and value cannot both be empty");
    }
    if has_control_chars(name)
        || has_control_chars(value)
        || has_control_chars(path)
        || has_control_chars(raw_domain)
        || name.contains(';')
        || name.contains('=')
        || value.contains(';')
        || path.contains(';')
        || raw_domain.contains(';')
        || path.len() > MAX_COOKIE_PATH_LEN
    {
        return Err("cookie contains invalid characters");
    }
    if name.is_empty() {
        let lower_val = value.trim_start().to_ascii_lowercase();
        if lower_val.starts_with("__host-") || lower_val.starts_with("__secure-") {
            return Err("nameless cookie value cannot start with __Host- or __Secure-");
        }
    }
    let domain = raw_domain
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if domain.is_empty() || diting::diting_net::site::is_known_public_suffix(&domain) {
        return Err("cookie domain is missing, malformed, or a public suffix");
    }
    if same_site.eq_ignore_ascii_case("none") && !secure {
        return Err("SameSite=None cookies require Secure");
    }
    if name
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("__Secure-"))
        && !secure
    {
        return Err("__Secure- cookies require Secure");
    }
    if name
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("__Host-"))
        && (!secure || !host_only || path != "/")
    {
        return Err("__Host- cookies require Secure, Path=/, and no Domain attribute");
    }
    Ok(domain)
}

fn set_cookie_via_seeded(jar: &CookieJar, info: &CookieInfo) -> Result<(), BidiError> {
    let url_host = if info.domain.contains(':') && !info.domain.starts_with('[') {
        format!("[{}]", info.domain)
    } else {
        info.domain.clone()
    };
    let synth_url = Url::parse(&format!("https://{url_host}/"))
        .map_err(|_| BidiError::unable_to_set_cookie("invalid cookie domain"))?;
    let mut line = format!("{}={}; Path={}", info.name, info.value, info.path);
    if info.host_only == Some(false) {
        line.push_str(&format!("; Domain={}", info.domain));
    }
    if info.secure {
        line.push_str("; Secure");
    }
    if info.http_only {
        line.push_str("; HttpOnly");
    }
    if !info.same_site.is_empty() {
        line.push_str(&format!("; SameSite={}", info.same_site));
    }
    if let Some(exp) = info.expires
        && let Some(date) = http_date(exp)
    {
        line.push_str(&format!("; Expires={date}"));
    }
    jar.set_cookie_seeded(&line, &synth_url);
    let stored = jar.get_all_cookies().into_iter().any(|c| {
        c.name == info.name
            && c.domain.eq_ignore_ascii_case(&info.domain)
            && norm_cookie_path(&c.path) == norm_cookie_path(&info.path)
    });
    if !stored {
        return Err(BidiError::unable_to_set_cookie(
            "cookie rejected by cookie store",
        ));
    }
    Ok(())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(crate) async fn handle_get_cookies(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let filter = parse_cookie_filter(params)?;
    let part = resolve_partition(hub, sid, parse_partition(params)?).await?;
    let jar_id = part.jar.isolation_id();

    let mut cookies: Vec<CookieInfo> = part
        .jar
        .get_all_cookies()
        .into_iter()
        .filter(|c| {
            part.origin_host
                .as_deref()
                .is_none_or(|h| cookie_matches_origin_host(c, h))
                && filter.matches(jar_id, c)
        })
        .collect();
    cookies.sort_by(|a, b| {
        a.domain
            .cmp(&b.domain)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.name.cmp(&b.name))
    });
    let out: Vec<Value> = cookies
        .iter()
        .map(|c| cookie_to_bidi_json(jar_id, c))
        .collect();
    Ok(json!({ "cookies": out, "partitionKey": part.partition_key }))
}

pub(crate) async fn handle_set_cookie(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let obj = params
        .get("cookie")
        .and_then(Value::as_object)
        .ok_or_else(|| inv("'cookie' must be an object"))?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| inv("cookie requires string 'name'"))?;
    let val_node = obj
        .get("value")
        .ok_or_else(|| inv("cookie requires 'value'"))?;
    let value = parse_bytes_value_string(val_node, MAX_COOKIE_VALUE_BYTES)?;
    let raw_domain = obj
        .get("domain")
        .and_then(Value::as_str)
        .ok_or_else(|| inv("cookie requires string 'domain'"))?;
    let path = match obj.get("path").filter(|v| !v.is_null()) {
        None => "/",
        Some(v) => v
            .as_str()
            .ok_or_else(|| inv("cookie 'path' must be a string"))?,
    };
    let http_only = match obj.get("httpOnly").filter(|v| !v.is_null()) {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| inv("cookie 'httpOnly' must be a boolean"))?,
    };
    let secure = match obj.get("secure").filter(|v| !v.is_null()) {
        None => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| inv("cookie 'secure' must be a boolean"))?,
    };
    let (same_site, is_default_ss) = match obj.get("sameSite").filter(|v| !v.is_null()) {
        None => ("", true),
        Some(v) => match v
            .as_str()
            .ok_or_else(|| inv("cookie 'sameSite' must be a string"))?
        {
            "strict" => ("Strict", false),
            "lax" => ("Lax", false),
            "none" => ("None", false),
            "default" => ("", true),
            other => return Err(inv(format!("invalid cookie sameSite: {other}"))),
        },
    };
    let expiry = match obj.get("expiry").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(parse_js_uint(v, "expiry")?),
    };

    let part = resolve_partition(hub, sid, parse_partition(params)?).await?;
    let jar_id = part.jar.isolation_id();

    if !path.starts_with('/') {
        return Err(BidiError::unable_to_set_cookie(
            "cookie path must start with '/'",
        ));
    }
    let host_only = !raw_domain.trim().starts_with('.');
    let domain =
        validate_bidi_cookie_fields(name, &value, raw_domain, path, secure, host_only, same_site)
            .map_err(BidiError::unable_to_set_cookie)?;

    if let Some(exp) = expiry
        && exp <= now_secs()
    {
        part.jar.delete_cookies_filtered(name, &domain, Some(path));
        mark_default_same_site(jar_id, &domain, name, path, false);
        return Ok(json!({ "partitionKey": part.partition_key }));
    }

    let info = CookieInfo {
        name: name.to_string(),
        value,
        domain: domain.clone(),
        path: path.to_string(),
        secure,
        http_only,
        same_site: same_site.to_string(),
        expires: expiry.map(|e| e as i64),
        expires_f64: expiry.map(|e| e as f64),
        host_only: Some(host_only),
    };
    if name.bytes().any(|b| b.is_ascii_whitespace()) {
        set_cookie_via_seeded(&part.jar, &info)?;
    } else if part.jar.set_cookies_from_cdp_checked(vec![info]) == 0 {
        return Err(BidiError::unable_to_set_cookie(
            "cookie rejected by cookie store",
        ));
    }
    mark_default_same_site(jar_id, &domain, name, path, is_default_ss);
    Ok(json!({ "partitionKey": part.partition_key }))
}

pub(crate) async fn handle_delete_cookies(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let filter = parse_cookie_filter(params)?;
    let part = resolve_partition(hub, sid, parse_partition(params)?).await?;
    let jar_id = part.jar.isolation_id();

    if part.origin_host.is_none() && filter.is_empty() {
        part.jar.clear();
        clear_default_same_site_jar(jar_id);
    } else {
        for c in part.jar.get_all_cookies() {
            let host_ok = part
                .origin_host
                .as_deref()
                .is_none_or(|h| cookie_matches_origin_host(&c, h));
            if host_ok && filter.matches(jar_id, &c) {
                part.jar
                    .delete_cookies_filtered(&c.name, &c.domain, Some(&c.path));
                mark_default_same_site(jar_id, &c.domain, &c.name, &c.path, false);
            }
        }
    }
    Ok(json!({ "partitionKey": part.partition_key }))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use tokio::sync::{Mutex, Notify, watch};

    use super::*;
    use crate::bidi::hub::{
        BidiChildFrame, BidiContextSlot, BidiHubState, BidiSession, DEFAULT_USER_CONTEXT,
    };
    use crate::context_registry::BrowserContextRegistry;

    async fn test_hub(sid: &str) -> BidiHub {
        let hub: BidiHub = Arc::new(Mutex::new(BidiHubState::default()));
        let mut guard = hub.lock().await;
        let rk_def = format!("test:{sid}:default");
        let rk_u2 = format!("test:{sid}:u2");
        guard
            .contexts_reg
            .insert(BrowserContextRegistry::new_isolated(
                rk_def.clone(),
                None,
                None,
                rk_def.clone(),
                vec![],
            ));
        guard
            .contexts_reg
            .insert(BrowserContextRegistry::new_isolated(
                rk_u2.clone(),
                None,
                None,
                rk_u2.clone(),
                vec![],
            ));
        let mk_slot = |cid: &str, uc: &str, url: &str| {
            let (nav_tx, _) = watch::channel(false);
            BidiContextSlot {
                context_id: cid.to_string(),
                engine_session: format!("eng-{cid}"),
                user_context: uc.to_string(),
                url: url.to_string(),
                title: String::new(),
                realm_id: format!("realm-{cid}"),
                sandbox_realms: HashMap::new(),
                nav_commit_in_flight: Arc::new(nav_tx),
                nav_barrier: Arc::new(Notify::new()),
                pending_fetches: Arc::new(StdMutex::new(HashMap::new())),
                pending_dialog: Arc::new(StdMutex::new(None)),
                fetch_armed: false,
                pressed_keys: Vec::new(),
                pressed_buttons: Vec::new(),
                push_task: None,
                dialog_task: None,
                fetch_task: None,
                meta: Default::default(),
            }
        };
        let mut contexts = HashMap::new();
        contexts.insert(
            "c1".to_string(),
            mk_slot("c1", DEFAULT_USER_CONTEXT, "https://example.com/app"),
        );
        contexts.insert("c2".to_string(), mk_slot("c2", "u2", "about:blank"));
        let mut user_contexts = HashMap::new();
        user_contexts.insert(DEFAULT_USER_CONTEXT.to_string(), rk_def);
        user_contexts.insert("u2".to_string(), rk_u2);
        guard.sessions.insert(
            sid.to_string(),
            BidiSession {
                is_standalone: true,
                default_user_context: DEFAULT_USER_CONTEXT.to_string(),
                user_contexts,
                contexts,
                context_order: vec!["c1".to_string(), "c2".to_string()],
                in_flight_contexts: Default::default(),
                clients: HashMap::new(),
                intercepts: HashMap::new(),
                bidi_init_scripts: HashMap::new(),
                accept_insecure_certs: false,
                unhandled_prompt_behavior: json!("dismiss"),
                cache_behavior_global: "default".to_string(),
                extras: Default::default(),
            },
        );
        drop(guard);
        hub
    }

    #[tokio::test]
    async fn storage_cookies_crud_filters_and_partitions() {
        let hub = test_hub("s1").await;
        let future_exp = now_secs() + 3600;

        // Set session cookie + persistent base64 cookie + sibling domain cookie.
        let r1 = handle_set_cookie(
            &hub,
            "s1",
            &json!({
                "cookie": {
                    "name": "a",
                    "value": {"type": "string", "value": "val1"},
                    "domain": "example.com",
                    "path": "/app",
                    "httpOnly": true,
                    "secure": true,
                    "sameSite": "strict"
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(r1["partitionKey"], json!({"userContext": "default"}));

        handle_set_cookie(
            &hub,
            "s1",
            &json!({
                "cookie": {
                    "name": "b",
                    "value": {"type": "base64", "value": "dGVzdA=="},
                    "domain": ".example.com",
                    "secure": true,
                    "sameSite": "none",
                    "expiry": future_exp
                }
            }),
        )
        .await
        .unwrap();

        handle_set_cookie(
            &hub,
            "s1",
            &json!({
                "cookie": {
                    "name": "other",
                    "value": {"type": "string", "value": "x"},
                    "domain": "other.test"
                }
            }),
        )
        .await
        .unwrap();

        // Isolated userContext u2 does not see default jar.
        handle_set_cookie(
            &hub,
            "s1",
            &json!({
                "cookie": {
                    "name": "u2ck",
                    "value": {"type": "string", "value": "iso"},
                    "domain": "example.com"
                },
                "partition": {"type": "storageKey", "userContext": "u2"}
            }),
        )
        .await
        .unwrap();

        // Context partition c1 spans c1's userContext cookie store (including
        // cookies on domains other than c1's active document host per W3C BiDi).
        let got_c1 = handle_get_cookies(
            &hub,
            "s1",
            &json!({"partition": {"type": "context", "context": "c1"}}),
        )
        .await
        .unwrap();
        assert_eq!(got_c1["partitionKey"], json!({"userContext": "default"}));
        let cks = got_c1["cookies"].as_array().unwrap();
        assert_eq!(cks.len(), 3);
        let ck_a = cks.iter().find(|c| c["name"] == "a").unwrap();
        assert_eq!(ck_a["value"], json!({"type": "string", "value": "val1"}));
        assert_eq!(ck_a["size"], 5);
        assert_eq!(ck_a["httpOnly"], true);
        assert_eq!(ck_a["secure"], true);
        assert_eq!(ck_a["sameSite"], "strict");
        assert!(ck_a.get("expiry").is_none());

        let ck_b = cks.iter().find(|c| c["name"] == "b").unwrap();
        assert_eq!(ck_b["value"], json!({"type": "string", "value": "test"}));
        assert_eq!(ck_b["sameSite"], "none");
        assert_eq!(ck_b["expiry"], future_exp);

        // storageKey with sub.example.com sees only domain cookie `b` (not host-only `a`).
        let got_sub = handle_get_cookies(
            &hub,
            "s1",
            &json!({"partition": {"type": "storageKey", "sourceOrigin": "https://sub.example.com"}}),
        )
        .await
        .unwrap();
        assert_eq!(got_sub["cookies"].as_array().unwrap().len(), 1);
        assert_eq!(got_sub["cookies"][0]["name"], "b");

        // Filter by base64 value + httpOnly + sameSite.
        let filtered = handle_get_cookies(
            &hub,
            "s1",
            &json!({"filter": {"value": {"type": "base64", "value": "dGVzdA=="}, "sameSite": "none", "expiry": future_exp}}),
        )
        .await
        .unwrap();
        assert_eq!(filtered["cookies"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["cookies"][0]["name"], "b");

        // Delete only cookie `a`.
        handle_delete_cookies(&hub, "s1", &json!({"filter": {"name": "a"}}))
            .await
            .unwrap();
        let after_del = handle_get_cookies(&hub, "s1", &json!({})).await.unwrap();
        let remaining: Vec<&str> = after_del["cookies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert_eq!(remaining, vec!["b", "other"]);

        // u2 still has its isolated cookie.
        let got_u2 = handle_get_cookies(
            &hub,
            "s1",
            &json!({"partition": {"type": "context", "context": "c2"}}),
        )
        .await
        .unwrap();
        assert_eq!(got_u2["partitionKey"], json!({"userContext": "u2"}));
        assert_eq!(got_u2["cookies"].as_array().unwrap().len(), 1);
        assert_eq!(got_u2["cookies"][0]["name"], "u2ck");
    }

    #[tokio::test]
    async fn storage_error_cases() {
        let hub = test_hub("s1").await;

        assert_eq!(
            handle_get_cookies(&hub, "s1", &json!({"partition": {"type": "bogus"}}))
                .await
                .unwrap_err()
                .error,
            "invalid argument"
        );
        assert_eq!(
            handle_get_cookies(
                &hub,
                "s1",
                &json!({"partition": {"type": "context", "context": "nope"}})
            )
            .await
            .unwrap_err()
            .error,
            "no such frame"
        );
        assert_eq!(
            handle_get_cookies(
                &hub,
                "s1",
                &json!({"partition": {"type": "storageKey", "userContext": "nope"}})
            )
            .await
            .unwrap_err()
            .error,
            "no such user context"
        );
        // PSL domain rejected.
        assert_eq!(
            handle_set_cookie(
                &hub,
                "s1",
                &json!({"cookie": {"name": "k", "value": {"type": "string", "value": "v"}, "domain": "com"}})
            )
            .await
            .unwrap_err()
            .error,
            "unable to set cookie"
        );
        // SameSite=None without Secure rejected.
        assert_eq!(
            handle_set_cookie(
                &hub,
                "s1",
                &json!({"cookie": {"name": "k", "value": {"type": "string", "value": "v"}, "domain": "example.com", "sameSite": "none", "secure": false}})
            )
            .await
            .unwrap_err()
            .error,
            "unable to set cookie"
        );
        // Fractional float expiry rejected.
        assert_eq!(
            handle_set_cookie(
                &hub,
                "s1",
                &json!({"cookie": {"name": "k", "value": {"type": "string", "value": "v"}, "domain": "example.com", "expiry": 0.5}})
            )
            .await
            .unwrap_err()
            .error,
            "invalid argument"
        );
    }

    #[tokio::test]
    async fn storage_bidi_wpt_edge_cases() {
        let hub = test_hub("s2").await;
        // Register a child iframe under c1.
        {
            let mut guard = hub.lock().await;
            let session = guard.sessions.get_mut("s2").unwrap();
            session.extras.child_frames.insert(
                "iframe-1".to_string(),
                BidiChildFrame {
                    frame_id: "iframe-1".to_string(),
                    parent_context_id: "c1".to_string(),
                    top_context_id: "c1".to_string(),
                    user_context: DEFAULT_USER_CONTEXT.to_string(),
                    url: "https://other.test/frame".to_string(),
                    realm_id: "realm-iframe-1".to_string(),
                    sandbox_realms: HashMap::new(),
                    pending_nav: None,
                },
            );
        }

        let future_f64 = (now_secs() + 3600) as f64;
        // Whole-number float expiry (e.g. Python time.mktime) + empty name.
        handle_set_cookie(
            &hub,
            "s2",
            &json!({
                "cookie": {
                    "name": "",
                    "value": {"type": "string", "value": "nameless"},
                    "domain": "example.com",
                    "secure": true,
                    "sameSite": "none",
                    "expiry": future_f64
                }
            }),
        )
        .await
        .unwrap();

        // Special symbols + interior spaces in name.
        let sym_name = r#"cookie name with special symbols !@#$%&*()_+-{}[]|\:"'<>,.?/`~"#;
        handle_set_cookie(
            &hub,
            "s2",
            &json!({
                "cookie": {
                    "name": sym_name,
                    "value": {"type": "string", "value": "val"},
                    "domain": "example.com",
                    "secure": true,
                    "sameSite": "none"
                }
            }),
        )
        .await
        .unwrap();

        // sameSite: "default" preserved distinctly from "lax".
        handle_set_cookie(
            &hub,
            "s2",
            &json!({
                "cookie": {
                    "name": "ss_def",
                    "value": {"type": "string", "value": "d"},
                    "domain": "example.com",
                    "secure": true,
                    "sameSite": "default"
                }
            }),
        )
        .await
        .unwrap();
        handle_set_cookie(
            &hub,
            "s2",
            &json!({
                "cookie": {
                    "name": "ss_lax",
                    "value": {"type": "string", "value": "l"},
                    "domain": "example.com",
                    "secure": true,
                    "sameSite": "lax"
                }
            }),
        )
        .await
        .unwrap();

        // Child iframe context partition resolves cleanly.
        let from_iframe = handle_get_cookies(
            &hub,
            "s2",
            &json!({"partition": {"type": "context", "context": "iframe-1"}}),
        )
        .await
        .unwrap();
        assert_eq!(
            from_iframe["partitionKey"],
            json!({"userContext": "default"})
        );
        let names: Vec<&str> = from_iframe["cookies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&""));
        assert!(names.contains(&sym_name));
        assert!(names.contains(&"ss_def"));
        assert!(names.contains(&"ss_lax"));

        let only_def = handle_get_cookies(&hub, "s2", &json!({"filter": {"sameSite": "default"}}))
            .await
            .unwrap();
        let def_list = only_def["cookies"].as_array().unwrap();
        assert_eq!(def_list.len(), 1);
        assert_eq!(def_list[0]["name"], "ss_def");
        assert_eq!(def_list[0]["sameSite"], "default");

        // Domain cookies (host_only == Some(false)) serialize with a leading dot
        // while host-only cookies keep their bare domain.
        let domain_ck = CookieInfo {
            name: "dom".to_string(),
            value: "1".to_string(),
            domain: "example.com".to_string(),
            path: "/".to_string(),
            expires: None,
            expires_f64: None,
            http_only: false,
            secure: false,
            same_site: "Lax".to_string(),
            host_only: Some(false),
        };
        let host_ck = CookieInfo {
            host_only: Some(true),
            ..domain_ck.clone()
        };
        assert_eq!(cookie_to_bidi_json(0, &domain_ck)["domain"], ".example.com");
        assert_eq!(cookie_to_bidi_json(0, &host_ck)["domain"], "example.com");
    }
}
