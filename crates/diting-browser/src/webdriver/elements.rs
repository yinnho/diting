//! W3C WebDriver Classic element locator, inspection, and input endpoints
//! split out of `webdriver.rs`.

use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde_json::Value;

use crate::session::{SessionCommand, send_command};

use super::{
    MAX_WD_SEND_KEYS_BYTES, MAX_WD_SEND_KEYS_CHARS, WD_INTERACTION_TIMEOUT_MS, WD_REGISTRY_JS,
    WdHub, active_engine, active_engine_and_timeouts, eval_val_priv_with_timeout, wd_err, wd_ok,
};

async fn find_impl(
    hub: &WdHub,
    sid: &str,
    root_eid: Option<&str>,
    body: &Value,
    all: bool,
) -> Response {
    let (engine, timeouts) = match active_engine_and_timeouts(hub, sid).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    let implicit_ms = timeouts.2.min(60_000);
    let using = body
        .get("using")
        .and_then(Value::as_str)
        .unwrap_or("css selector");
    if !matches!(
        using,
        "css selector" | "tag name" | "xpath" | "link text" | "partial link text"
    ) {
        return wd_err(
            StatusCode::BAD_REQUEST,
            "invalid argument",
            &format!("unsupported locator strategy: {using}"),
        );
    }
    let Some(value) = body.get("value").and_then(Value::as_str) else {
        return wd_err(
            StatusCode::BAD_REQUEST,
            "invalid argument",
            "missing locator value",
        );
    };
    let using_lit = serde_json::to_string(using).unwrap_or_else(|_| "\"css selector\"".into());
    let val_lit = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
    let root_js = match root_eid {
        Some(eid) => {
            let eid_lit = serde_json::to_string(eid).unwrap_or_else(|_| "\"\"".into());
            format!("var __root = __wdGet({eid_lit}); if (!__root) return {{ __err: 'stale' }};")
        }
        None => "var __root = document;".to_string(),
    };
    let js = format!(
        "(function(){{\
            {WD_REGISTRY_JS}\
            {root_js}\
            var __using = {using_lit}, __val = {val_lit}, __list = [];\
            if (__using === 'css selector') {{\
                __list = Array.prototype.slice.call(__root.querySelectorAll(__val));\
            }} else if (__using === 'tag name') {{\
                __list = Array.prototype.slice.call(__root.getElementsByTagName(__val));\
            }} else if (__using === 'xpath') {{\
                var __res = document.evaluate(__val, __root, null, 7, null);\
                for (var i = 0; i < __res.snapshotLength; i++) {{\
                    var n = __res.snapshotItem(i);\
                    if (n && n.nodeType === 1) __list.push(n);\
                }}\
            }} else if (__using === 'link text' || __using === 'partial link text') {{\
                var __as = __root.querySelectorAll('a');\
                for (var i = 0; i < __as.length; i++) {{\
                    var t = (__as[i].textContent || '').trim();\
                    if (__using === 'link text' ? t === __val : t.indexOf(__val) >= 0) __list.push(__as[i]);\
                }}\
            }}\
            if ({all}) return __list.map(__wdReg);\
            if (!__list.length) return {{ __err: 'no_such_element' }};\
            return __wdReg(__list[0]);\
        }})()",
        all = if all { "true" } else { "false" }
    );
    let deadline = tokio::time::Instant::now() + Duration::from_millis(implicit_ms);
    loop {
        match eval_val_priv_with_timeout(&engine, js.clone(), Some(WD_INTERACTION_TIMEOUT_MS)).await
        {
            Ok(v) => {
                if let Some(err) = v.get("__err").and_then(Value::as_str) {
                    if err == "stale" {
                        return wd_err(
                            StatusCode::NOT_FOUND,
                            "stale element reference",
                            "stale element",
                        );
                    }
                    if tokio::time::Instant::now() < deadline {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                    return wd_err(
                        StatusCode::NOT_FOUND,
                        "no such element",
                        &format!("no element matches {value}"),
                    );
                }
                if all
                    && v.as_array().is_some_and(Vec::is_empty)
                    && tokio::time::Instant::now() < deadline
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                return wd_ok(v);
            }
            Err(r) => return r,
        }
    }
}

pub(super) async fn find_element(
    State(hub): State<WdHub>,
    Path(sid): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    find_impl(&hub, &sid, None, &body, false).await
}

pub(super) async fn find_elements(
    State(hub): State<WdHub>,
    Path(sid): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    find_impl(&hub, &sid, None, &body, true).await
}

pub(super) async fn find_element_from(
    State(hub): State<WdHub>,
    Path((sid, eid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    find_impl(&hub, &sid, Some(&eid), &body, false).await
}

pub(super) async fn find_elements_from(
    State(hub): State<WdHub>,
    Path((sid, eid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    find_impl(&hub, &sid, Some(&eid), &body, true).await
}

async fn eval_on_el(hub: &WdHub, sid: &str, eid: &str, body_js: &str) -> Response {
    let engine = match active_engine(hub, sid).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    let eid_lit = serde_json::to_string(eid).unwrap_or_else(|_| "\"\"".into());
    let js = format!(
        "(function(){{ {WD_REGISTRY_JS} var el = __wdGet({eid_lit}); if (!el) return {{ __wd_stale: true }}; {body_js} }})()"
    );
    match eval_val_priv_with_timeout(&engine, js, Some(WD_INTERACTION_TIMEOUT_MS)).await {
        Ok(v) => {
            if v.get("__wd_stale").and_then(Value::as_bool) == Some(true) {
                return wd_err(
                    StatusCode::NOT_FOUND,
                    "stale element reference",
                    "stale element",
                );
            }
            wd_ok(v)
        }
        Err(r) => r,
    }
}

async fn dispatch_wd_input(
    hub: &WdHub,
    sid: &str,
    op: diting::diting_js::NativeInputOp,
) -> Response {
    let engine = match active_engine(hub, sid).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    match send_command(&engine, |reply| SessionCommand::DispatchInput {
        op: Box::new(op),
        timeout_ms: Some(WD_INTERACTION_TIMEOUT_MS),
        reply,
    })
    .await
    {
        Ok((v, _, _)) => {
            if v.get("__wd_stale").and_then(Value::as_bool) == Some(true) {
                return wd_err(
                    StatusCode::NOT_FOUND,
                    "stale element reference",
                    "stale element",
                );
            }
            wd_ok(v)
        }
        Err(e) => wd_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "javascript error",
            &format!("{e:?}"),
        ),
    }
}

pub(super) async fn element_click(
    State(hub): State<WdHub>,
    Path((sid, eid)): Path<(String, String)>,
) -> Response {
    dispatch_wd_input(
        &hub,
        &sid,
        diting::diting_js::NativeInputOp::WdClick { eid },
    )
    .await
}

pub(super) async fn element_clear(
    State(hub): State<WdHub>,
    Path((sid, eid)): Path<(String, String)>,
) -> Response {
    dispatch_wd_input(
        &hub,
        &sid,
        diting::diting_js::NativeInputOp::WdClear { eid },
    )
    .await
}

pub(super) async fn element_value(
    State(hub): State<WdHub>,
    Path((sid, eid)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Response {
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            body.get("value")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect::<String>())
        })
        .unwrap_or_default();
    if text.len() > MAX_WD_SEND_KEYS_BYTES || text.chars().count() > MAX_WD_SEND_KEYS_CHARS {
        return wd_err(
            StatusCode::BAD_REQUEST,
            "invalid argument",
            "sendKeys payload exceeds maximum allowed length",
        );
    }
    dispatch_wd_input(
        &hub,
        &sid,
        diting::diting_js::NativeInputOp::WdSendKeys { eid, text },
    )
    .await
}

pub(super) async fn element_text(
    State(hub): State<WdHub>,
    Path((sid, eid)): Path<(String, String)>,
) -> Response {
    eval_on_el(
        &hub,
        &sid,
        &eid,
        "return (el.innerText != null ? el.innerText : (el.textContent || '')).trim();",
    )
    .await
}

pub(super) async fn element_name(
    State(hub): State<WdHub>,
    Path((sid, eid)): Path<(String, String)>,
) -> Response {
    eval_on_el(&hub, &sid, &eid, "return (el.tagName || '').toLowerCase();").await
}

pub(super) async fn element_attribute(
    State(hub): State<WdHub>,
    Path((sid, eid, name)): Path<(String, String, String)>,
) -> Response {
    let name_lit = serde_json::to_string(&name).unwrap_or_else(|_| "\"\"".into());
    let script = format!(
        "var __n = {name_lit};\
        if (__n === 'value' && 'value' in el) return String(el.value);\
        if ((__n === 'checked' || __n === 'selected' || __n === 'disabled' || __n === 'multiple') && __n in el) return el[__n] ? 'true' : null;\
        return el.hasAttribute(__n) ? el.getAttribute(__n) : null;"
    );
    eval_on_el(&hub, &sid, &eid, &script).await
}

pub(super) async fn element_property(
    State(hub): State<WdHub>,
    Path((sid, eid, name)): Path<(String, String, String)>,
) -> Response {
    let name_lit = serde_json::to_string(&name).unwrap_or_else(|_| "\"\"".into());
    let script = format!("return __wdWrap(el[{name_lit}]);");
    eval_on_el(&hub, &sid, &eid, &script).await
}

pub(super) async fn element_selected(
    State(hub): State<WdHub>,
    Path((sid, eid)): Path<(String, String)>,
) -> Response {
    eval_on_el(
        &hub,
        &sid,
        &eid,
        "return Boolean(el.checked || el.selected);",
    )
    .await
}

pub(super) async fn element_enabled(
    State(hub): State<WdHub>,
    Path((sid, eid)): Path<(String, String)>,
) -> Response {
    eval_on_el(&hub, &sid, &eid, "return !el.disabled;").await
}

pub(super) async fn element_displayed(
    State(hub): State<WdHub>,
    Path((sid, eid)): Path<(String, String)>,
) -> Response {
    eval_on_el(
        &hub,
        &sid,
        &eid,
        "var s = window.getComputedStyle(el);\
        if (!s || s.display === 'none' || s.visibility === 'hidden' || s.opacity === '0') return false;\
        if (el.hidden) return false;\
        return true;",
    )
    .await
}

pub(super) async fn element_rect(
    State(hub): State<WdHub>,
    Path((sid, eid)): Path<(String, String)>,
) -> Response {
    eval_on_el(
        &hub,
        &sid,
        &eid,
        "var r = el.getBoundingClientRect();\
        return { x: r.left, y: r.top, width: r.width, height: r.height };",
    )
    .await
}
