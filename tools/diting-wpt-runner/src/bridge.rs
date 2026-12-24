//! CDP bridge protocol helpers connecting `testdriver-vendor.js` inside WPT pages
//! to real Diting CDP cookie commands (`Network.clearBrowserCookies`, `Network.getCookies`).

use serde_json::{Value, json};

pub const WPT_BRIDGE_BINDING_NAME: &str = "__ditingWptBridge";

pub fn extract_bridge_binding_payload(val: &Value) -> Option<(Option<String>, String)> {
    if val.get("method").and_then(Value::as_str) != Some("Runtime.bindingCalled") {
        return None;
    }
    if val.pointer("/params/name").and_then(Value::as_str) != Some(WPT_BRIDGE_BINDING_NAME) {
        return None;
    }
    let sid = val
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let payload = val
        .pointer("/params/payload")
        .and_then(Value::as_str)
        .map(str::to_string)?;
    Some((sid, payload))
}

pub fn extract_attached_popup_target_session(val: &Value) -> Option<(String, String)> {
    if val.get("method").and_then(Value::as_str) != Some("Target.attachedToTarget") {
        return None;
    }
    if val
        .pointer("/params/targetInfo/type")
        .and_then(Value::as_str)
        != Some("page")
    {
        return None;
    }
    let tid = val
        .pointer("/params/targetInfo/targetId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let sid = val
        .pointer("/params/sessionId")
        .and_then(Value::as_str)
        .map(str::to_string)?;
    Some((tid, sid))
}

#[allow(dead_code)]
pub fn extract_attached_popup_session(val: &Value) -> Option<String> {
    extract_attached_popup_target_session(val).map(|(_, sid)| sid)
}

pub fn cdp_cookie_to_webdriver(cookie: &Value) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert(
        "name".to_string(),
        json!(cookie.get("name").and_then(Value::as_str).unwrap_or("")),
    );
    obj.insert(
        "value".to_string(),
        json!(cookie.get("value").and_then(Value::as_str).unwrap_or("")),
    );
    obj.insert(
        "path".to_string(),
        json!(cookie.get("path").and_then(Value::as_str).unwrap_or("/")),
    );
    obj.insert(
        "domain".to_string(),
        json!(cookie.get("domain").and_then(Value::as_str).unwrap_or("")),
    );
    obj.insert(
        "secure".to_string(),
        json!(
            cookie
                .get("secure")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        ),
    );
    obj.insert(
        "httpOnly".to_string(),
        json!(
            cookie
                .get("httpOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        ),
    );
    obj.insert(
        "sameSite".to_string(),
        json!(
            cookie
                .get("sameSite")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Lax")
        ),
    );
    let is_session = cookie
        .get("session")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !is_session
        && let Some(exp) = cookie.get("expires").and_then(Value::as_f64)
        && exp.is_finite()
        && exp > 0.0
    {
        obj.insert("expiry".to_string(), json!(exp.floor() as u64));
    }
    Value::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_cdp_cookies_to_webdriver_shape() {
        let session_cookie = json!({
            "name": "test0",
            "value": "0",
            "domain": "localhost",
            "path": "/",
            "expires": -1.0,
            "httpOnly": false,
            "secure": false,
            "session": true,
            "sameSite": "Lax"
        });
        let wd = cdp_cookie_to_webdriver(&session_cookie);
        assert_eq!(wd["name"], "test0");
        assert_eq!(wd["value"], "0");
        assert_eq!(wd["sameSite"], "Lax");
        assert!(wd.get("expiry").is_none());

        let persistent_cookie = json!({
            "name": "sid",
            "value": "abc",
            "domain": ".localhost",
            "path": "/cookies",
            "expires": 1893456000.9,
            "httpOnly": true,
            "secure": true,
            "session": false,
            "sameSite": "Strict"
        });
        let wd2 = cdp_cookie_to_webdriver(&persistent_cookie);
        assert_eq!(wd2["httpOnly"], true);
        assert_eq!(wd2["secure"], true);
        assert_eq!(wd2["sameSite"], "Strict");
        assert_eq!(wd2["expiry"], 1893456000u64);
    }

    #[test]
    fn extracts_only_matching_bridge_binding_events() {
        let matched = json!({
            "method": "Runtime.bindingCalled",
            "params": {
                "name": "__ditingWptBridge",
                "payload": "{\"id\":1,\"cmd\":\"delete_all_cookies\"}"
            }
        });
        assert_eq!(
            extract_bridge_binding_payload(&matched),
            Some((
                None,
                "{\"id\":1,\"cmd\":\"delete_all_cookies\"}".to_string()
            ))
        );

        let other = json!({
            "method": "Runtime.bindingCalled",
            "params": { "name": "unrelated", "payload": "x" }
        });
        assert!(extract_bridge_binding_payload(&other).is_none());
    }
}
