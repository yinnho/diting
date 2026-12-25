//! W3C WebDriver cookie endpoints split out of `webdriver.rs`.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::{Value, json};

use crate::session::{SessionCommand, send_command};

use super::{WdHub, active_engine, eval_val, wd_err, wd_ok};

pub(super) async fn get_cookies(State(hub): State<WdHub>, Path(sid): Path<String>) -> Response {
    let engine = match active_engine(&hub, &sid).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    let cur_href = eval_val(&engine, "location.href".into())
        .await
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"));
    let op = match cur_href {
        Some(u) => crate::session::CdpCookieOp::Get {
            urls: Some(vec![u]),
            all: false,
        },
        None => crate::session::CdpCookieOp::Get {
            urls: None,
            all: true,
        },
    };
    let res = send_command(&engine, |reply| SessionCommand::CdpCookies { op, reply }).await;
    match res {
        Ok(v) => wd_ok(v.get("cookies").cloned().unwrap_or_else(|| json!([]))),
        Err(e) => wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unknown error",
            &format!("{e:?}"),
        ),
    }
}

pub(super) async fn add_cookie(
    State(hub): State<WdHub>,
    Path(sid): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let engine = match active_engine(&hub, &sid).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    let Some(c) = body.get("cookie") else {
        return wd_err(
            StatusCode::BAD_REQUEST,
            "invalid argument",
            "missing cookie",
        );
    };
    let Some(name) = c
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return wd_err(
            StatusCode::BAD_REQUEST,
            "invalid argument",
            "cookie name must be a non-empty string",
        );
    };
    let value = c.get("value").and_then(Value::as_str).unwrap_or("");
    let path = c.get("path").and_then(Value::as_str).unwrap_or("/");
    let cur_href = eval_val(&engine, "location.href".into())
        .await
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    let cur_http_url = url::Url::parse(&cur_href)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"));
    let explicit_domain = c
        .get("domain")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw_domain = explicit_domain
        .map(str::to_string)
        .or_else(|| {
            cur_http_url
                .as_ref()
                .and_then(|u| u.host_str().map(str::to_string))
        })
        .unwrap_or_default();
    let secure = c.get("secure").and_then(Value::as_bool).unwrap_or(false);
    let same_site = c
        .get("sameSite")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let host_only = explicit_domain.is_none();
    let active_host = cur_http_url.as_ref().and_then(|u| u.host_str());
    let domain = match crate::server::validate_cookie_fields(
        name,
        value,
        &raw_domain,
        path,
        secure,
        host_only,
        &same_site,
        active_host,
    ) {
        Ok(d) => d,
        Err(crate::server::CookieValidationError::InvalidArgument(msg)) => {
            return wd_err(StatusCode::BAD_REQUEST, "invalid argument", msg);
        }
        Err(crate::server::CookieValidationError::InvalidDomain(msg)) => {
            return wd_err(StatusCode::BAD_REQUEST, "invalid cookie domain", msg);
        }
    };
    let expires = c.get("expiry").and_then(Value::as_i64);
    let info = diting::diting_net::cookies::CookieInfo {
        name: name.to_string(),
        value: value.to_string(),
        domain,
        path: path.to_string(),
        secure,
        http_only: c.get("httpOnly").and_then(Value::as_bool).unwrap_or(false),
        same_site,
        expires,
        expires_f64: expires.map(|e| e as f64),
        host_only: Some(host_only),
    };
    let res = send_command(&engine, |reply| SessionCommand::CdpCookies {
        op: crate::session::CdpCookieOp::SetOne(info),
        reply,
    })
    .await;
    match res {
        Ok(_) => wd_ok(Value::Null),
        Err(e) => wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unable to set cookie",
            &format!("{e:?}"),
        ),
    }
}

pub(super) async fn delete_cookie(
    State(hub): State<WdHub>,
    Path((sid, name)): Path<(String, String)>,
) -> Response {
    let engine = match active_engine(&hub, &sid).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    let cur_href = eval_val(&engine, "location.href".into())
        .await
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"));
    let Some(cur_href) = cur_href else {
        return wd_err(
            StatusCode::BAD_REQUEST,
            "invalid cookie domain",
            "cannot delete named cookie without an active HTTP(S) document",
        );
    };
    let res = send_command(&engine, |reply| SessionCommand::CdpCookies {
        op: crate::session::CdpCookieOp::Delete {
            name,
            url: Some(cur_href),
            domain: None,
            path: None,
        },
        reply,
    })
    .await;
    match res {
        Ok(_) => wd_ok(Value::Null),
        Err(e) => wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unknown error",
            &format!("{e:?}"),
        ),
    }
}

pub(super) async fn delete_all_cookies(
    State(hub): State<WdHub>,
    Path(sid): Path<String>,
) -> Response {
    let engine = match active_engine(&hub, &sid).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    let res = send_command(&engine, |reply| SessionCommand::CdpCookies {
        op: crate::session::CdpCookieOp::Clear,
        reply,
    })
    .await;
    match res {
        Ok(_) => wd_ok(Value::Null),
        Err(e) => wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "unknown error",
            &format!("{e:?}"),
        ),
    }
}
