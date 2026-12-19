//! CDP console-log payload formatting kept outside `ops/` so op handlers stay
//! strictly zero-JSON across the Rust↔V8 boundary.

pub(crate) fn format_dialog_console_payload(
    kind: &str,
    message: &str,
    accept: bool,
    value: Option<&str>,
) -> String {
    let mut payload = serde_json::json!({ "dialog": kind, "message": message });
    if kind == "confirm" || kind == "prompt" {
        payload["answer"] = serde_json::Value::Bool(accept);
        if kind == "prompt" {
            payload["value"] = value.into();
        }
    }
    payload.to_string()
}
