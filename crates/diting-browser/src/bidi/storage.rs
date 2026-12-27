//! W3C WebDriver BiDi `storage` module:
//! - `storage.getCookies`
//! - `storage.setCookie`
//! - `storage.deleteCookies`

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use diting::diting_net::CookieJar;
use diting::diting_net::cookies::{CookieInfo, domain_matches_host};
use serde_json::{Value, json};
use url::Url;

use crate::server::validation::has_control_chars;
use crate::server::{CookieValidationError, validate_cookie_fields};

use super::envelope::BidiError;
use super::hub::{BidiHub, resolve_context, resolve_user_context_jar};

/// Maximum JS safe integer (`2^53 - 1`), upper bound for W3C BiDi `js-uint`.
const MAX_SAFE_JS_UINT: u64 = 9_007_199_254_740_991;
const MAX_COOKIE_VALUE_BYTES: usize = 64 * 1024;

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

    fn matches(&self, c: &CookieInfo) -> bool {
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
            let got = if c.path.is_empty() {
                "/"
            } else {
                c.path.as_str()
            };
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
            && bidi_same_site(&c.same_site) != ss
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
    val.as_u64()
        .filter(|&n| n <= MAX_SAFE_JS_UINT)
        .ok_or_else(|| inv(format!("'{field}' must be a non-negative safe integer")))
}

fn parse_bidi_same_site_filter(val: &Value) -> Result<&'static str, BidiError> {
    match val
        .as_str()
        .ok_or_else(|| inv("'sameSite' must be a string"))?
    {
        "strict" => Ok("strict"),
        "lax" | "default" => Ok("lax"),
        "none" => Ok("none"),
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
            let ctx = resolve_context(hub, sid, &cid).await?;
            let (uc_id, jar, _engine) =
                resolve_user_context_jar(hub, sid, None, Some(&cid)).await?;
            let parsed_http = Url::parse(&ctx.url)
                .ok()
                .filter(|u| matches!(u.scheme(), "http" | "https"));
            if let Some(u) = parsed_http
                && let Some(host) = u.host_str()
            {
                let origin = diting::whatwg_url_origin_str(&ctx.url)
                    .unwrap_or_else(|| u.origin().ascii_serialization());
                Ok(ResolvedPartition {
                    jar,
                    partition_key: json!({ "userContext": uc_id, "sourceOrigin": origin }),
                    origin_host: Some(host.to_string()),
                })
            } else {
                Ok(ResolvedPartition {
                    jar,
                    partition_key: json!({ "userContext": uc_id }),
                    origin_host: None,
                })
            }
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

fn bidi_same_site(raw: &str) -> &'static str {
    if raw.eq_ignore_ascii_case("strict") {
        "strict"
    } else if raw.eq_ignore_ascii_case("none") {
        "none"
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

fn cookie_to_bidi_json(c: &CookieInfo) -> Value {
    let path = if c.path.is_empty() {
        "/"
    } else {
        c.path.as_str()
    };
    let mut obj = json!({
        "name": c.name,
        "value": { "type": "string", "value": c.value },
        "domain": c.domain,
        "path": path,
        "size": c.name.len() + c.value.len(),
        "httpOnly": c.http_only,
        "secure": c.secure,
        "sameSite": bidi_same_site(&c.same_site),
    });
    if let Some(exp) = cookie_expiry_secs(c) {
        obj["expiry"] = json!(exp);
    }
    obj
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

    let mut cookies: Vec<CookieInfo> = part
        .jar
        .get_all_cookies()
        .into_iter()
        .filter(|c| {
            part.origin_host
                .as_deref()
                .is_none_or(|h| cookie_matches_origin_host(c, h))
                && filter.matches(c)
        })
        .collect();
    cookies.sort_by(|a, b| {
        a.domain
            .cmp(&b.domain)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.name.cmp(&b.name))
    });
    let out: Vec<Value> = cookies.iter().map(cookie_to_bidi_json).collect();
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
    let same_site = match obj.get("sameSite").filter(|v| !v.is_null()) {
        None => "",
        Some(v) => match v
            .as_str()
            .ok_or_else(|| inv("cookie 'sameSite' must be a string"))?
        {
            "strict" => "Strict",
            "lax" => "Lax",
            "none" => "None",
            "default" => "",
            other => return Err(inv(format!("invalid cookie sameSite: {other}"))),
        },
    };
    let expiry = match obj.get("expiry").filter(|v| !v.is_null()) {
        None => None,
        Some(v) => Some(parse_js_uint(v, "expiry")?),
    };

    let part = resolve_partition(hub, sid, parse_partition(params)?).await?;

    if !path.starts_with('/') {
        return Err(BidiError::unable_to_set_cookie(
            "cookie path must start with '/'",
        ));
    }
    let host_only = !raw_domain.trim().starts_with('.');
    let domain = match validate_cookie_fields(
        name, &value, raw_domain, path, secure, host_only, same_site, None,
    ) {
        Ok(d) => d,
        Err(CookieValidationError::InvalidArgument(msg))
        | Err(CookieValidationError::InvalidDomain(msg)) => {
            return Err(BidiError::unable_to_set_cookie(msg));
        }
    };

    if let Some(exp) = expiry
        && exp <= now_secs()
    {
        part.jar.delete_cookies_filtered(name, &domain, Some(path));
        return Ok(json!({ "partitionKey": part.partition_key }));
    }

    let info = CookieInfo {
        name: name.to_string(),
        value,
        domain,
        path: path.to_string(),
        secure,
        http_only,
        same_site: same_site.to_string(),
        expires: expiry.map(|e| e as i64),
        expires_f64: expiry.map(|e| e as f64),
        host_only: Some(host_only),
    };
    if part.jar.set_cookies_from_cdp_checked(vec![info]) == 0 {
        return Err(BidiError::unable_to_set_cookie(
            "cookie rejected by cookie store",
        ));
    }
    Ok(json!({ "partitionKey": part.partition_key }))
}

pub(crate) async fn handle_delete_cookies(
    hub: &BidiHub,
    sid: &str,
    params: &Value,
) -> Result<Value, BidiError> {
    let filter = parse_cookie_filter(params)?;
    let part = resolve_partition(hub, sid, parse_partition(params)?).await?;

    if part.origin_host.is_none() && filter.is_empty() {
        part.jar.clear();
    } else {
        for c in part.jar.get_all_cookies() {
            let host_ok = part
                .origin_host
                .as_deref()
                .is_none_or(|h| cookie_matches_origin_host(&c, h));
            if host_ok && filter.matches(&c) {
                part.jar
                    .delete_cookies_filtered(&c.name, &c.domain, Some(&c.path));
            }
        }
    }
    Ok(json!({ "partitionKey": part.partition_key }))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex as StdMutex;
    use tokio::sync::{Mutex, Notify, watch};

    use super::*;
    use crate::bidi::hub::{BidiContextSlot, BidiHubState, BidiSession, DEFAULT_USER_CONTEXT};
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
                id: sid.to_string(),
                is_standalone: true,
                default_user_context: DEFAULT_USER_CONTEXT.to_string(),
                user_contexts,
                contexts,
                context_order: vec!["c1".to_string(), "c2".to_string()],
                clients: HashMap::new(),
                intercepts: HashMap::new(),
                bidi_init_scripts: HashMap::new(),
                accept_insecure_certs: false,
                unhandled_prompt_behavior: json!("dismiss"),
                cache_behavior_global: "default".to_string(),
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

        // Context partition c1 filters by example.com origin and includes sourceOrigin.
        let got_c1 = handle_get_cookies(
            &hub,
            "s1",
            &json!({"partition": {"type": "context", "context": "c1"}}),
        )
        .await
        .unwrap();
        assert_eq!(
            got_c1["partitionKey"],
            json!({"userContext": "default", "sourceOrigin": "https://example.com"})
        );
        let cks = got_c1["cookies"].as_array().unwrap();
        assert_eq!(cks.len(), 2);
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
    }
}
