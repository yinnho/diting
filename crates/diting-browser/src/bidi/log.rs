//! W3C WebDriver BiDi `log` module (event projection for `log.entryAdded`).

use serde_json::{Value, json};

/// Map a console method/level name to W3C WebDriver BiDi `(level, method)`.
fn map_console_level_and_method(raw: &str) -> (&'static str, &'static str) {
    match raw {
        "assert" => ("error", "assert"),
        "error" => ("error", "error"),
        "warn" | "warning" => ("warn", "warn"),
        "debug" => ("debug", "debug"),
        "trace" => ("debug", "trace"),
        "info" => ("info", "info"),
        "log" => ("info", "log"),
        "dir" => ("info", "dir"),
        "dirxml" => ("info", "dirxml"),
        "table" => ("info", "table"),
        "count" => ("info", "count"),
        "countReset" => ("info", "countReset"),
        "time" => ("info", "time"),
        "timeLog" => ("info", "timeLog"),
        "timeEnd" => ("info", "timeEnd"),
        "group" => ("info", "group"),
        "groupCollapsed" => ("info", "groupCollapsed"),
        "groupEnd" => ("info", "groupEnd"),
        "clear" => ("info", "clear"),
        "profile" => ("info", "profile"),
        "profileEnd" => ("info", "profileEnd"),
        "timeStamp" => ("info", "timeStamp"),
        _ => ("info", "log"),
    }
}

/// Convert a JSON value (from a structured console payload, if ever supplied)
/// into a W3C BiDi `script.RemoteValue`.
fn json_value_to_remote_value(val: &Value) -> Value {
    match val {
        Value::Null => json!({ "type": "null" }),
        Value::Bool(b) => json!({ "type": "boolean", "value": b }),
        Value::Number(n) => json!({ "type": "number", "value": n }),
        Value::String(s) => json!({ "type": "string", "value": s }),
        Value::Array(items) => json!({
            "type": "array",
            "value": items.iter().map(json_value_to_remote_value).collect::<Vec<_>>(),
        }),
        Value::Object(map) => json!({
            "type": "object",
            "value": map
                .iter()
                .map(|(k, v)| json!([k, json_value_to_remote_value(v)]))
                .collect::<Vec<_>>(),
        }),
    }
}

/// Build the `args` array for a `ConsoleLogEntry` while preserving exact `text`.
fn build_console_args(method: &str, text: &str) -> Vec<Value> {
    if text.is_empty() && matches!(method, "clear" | "groupEnd") {
        return Vec::new();
    }
    // Support an optional structured internal JSON console envelope
    // `{"__diting_console_args":[...]}` if emitted by future helpers, while
    // keeping ordinary text (including user-logged JSON strings) untouched.
    if text.starts_with("{\"__diting_console_args\":")
        && let Ok(parsed) = serde_json::from_str::<Value>(text)
        && let Some(arr) = parsed
            .get("__diting_console_args")
            .and_then(Value::as_array)
    {
        return arr.iter().map(json_value_to_remote_value).collect();
    }
    vec![json!({ "type": "string", "value": text })]
}

/// Map an engine console entry `(level, text, url)` into a W3C WebDriver BiDi
/// `log.ConsoleLogEntry` payload for `log.entryAdded`.
///
/// Returns `None` for non-console internal levels (such as `"dialog"`) and
/// internal NUL-prefixed engine/CDP/BiDi sentinel frames.
pub(crate) fn console_event_to_log_entry(
    level: &str,
    text: &str,
    _url: &str,
    context_id: &str,
    realm_id: &str,
    timestamp_ms: u64,
) -> Option<Value> {
    if level == "dialog" || text.starts_with('\0') {
        return None;
    }
    let (bidi_level, method) = map_console_level_and_method(level);
    let args = build_console_args(method, text);
    Some(json!({
        "type": "console",
        "level": bidi_level,
        "source": {
            "realm": realm_id,
            "context": context_id,
        },
        "text": text,
        "timestamp": timestamp_ms,
        "method": method,
        "args": args,
    }))
}

/// Build a W3C WebDriver BiDi `log.JavascriptLogEntry` payload (`type: "javascript"`,
/// `level: "error"`) for uncaught JavaScript exceptions.
pub(crate) fn javascript_exception_to_log_entry(
    text: &str,
    context_id: &str,
    realm_id: &str,
    timestamp_ms: u64,
) -> Value {
    json!({
        "type": "javascript",
        "level": "error",
        "source": {
            "realm": realm_id,
            "context": context_id,
        },
        "text": text,
        "timestamp": timestamp_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_dialog_and_nul_sentinels() {
        assert!(console_event_to_log_entry("dialog", "alert", "", "c1", "r1", 10).is_none());
        assert!(
            console_event_to_log_entry("debug", "\0__diting_bidi_ch__:{}", "", "c1", "r1", 10)
                .is_none()
        );
        assert!(
            console_event_to_log_entry("debug", "\0__diting_cdp_ev__:{}", "", "c1", "r1", 10)
                .is_none()
        );
    }

    #[test]
    fn maps_standard_console_methods_and_levels() {
        let cases = [
            ("assert", "error", "assert"),
            ("error", "error", "error"),
            ("warn", "warn", "warn"),
            ("warning", "warn", "warn"),
            ("debug", "debug", "debug"),
            ("trace", "debug", "trace"),
            ("info", "info", "info"),
            ("log", "info", "log"),
            ("dir", "info", "dir"),
            ("dirxml", "info", "dirxml"),
            ("table", "info", "table"),
            ("count", "info", "count"),
            ("timeEnd", "info", "timeEnd"),
            ("group", "info", "group"),
            ("groupCollapsed", "info", "groupCollapsed"),
            ("groupEnd", "info", "groupEnd"),
            ("clear", "info", "clear"),
            ("unknown_method", "info", "log"),
        ];
        for (raw, want_level, want_method) in cases {
            let ev = console_event_to_log_entry(raw, "msg", "https://ex/", "ctx-1", "rlm-1", 42)
                .expect("expected log entry");
            assert_eq!(ev["type"], "console");
            assert_eq!(ev["level"], want_level, "raw={raw}");
            assert_eq!(ev["method"], want_method, "raw={raw}");
            assert_eq!(ev["text"], "msg");
            assert_eq!(ev["timestamp"], 42);
            assert_eq!(
                ev["source"],
                json!({ "realm": "rlm-1", "context": "ctx-1" })
            );
            assert_eq!(ev["args"], json!([{ "type": "string", "value": "msg" }]));
        }
    }

    #[test]
    fn builds_javascript_exception_entry() {
        let ev =
            javascript_exception_to_log_entry("ReferenceError: x is not defined", "c1", "r1", 99);
        assert_eq!(
            ev,
            json!({
                "type": "javascript",
                "level": "error",
                "source": { "realm": "r1", "context": "c1" },
                "text": "ReferenceError: x is not defined",
                "timestamp": 99,
            })
        );
    }
}
