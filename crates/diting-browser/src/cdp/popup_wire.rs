//! Helpers for cross-session `worker_wire` popup/opener `postMessage` delivery.

use serde_json::Value;

pub(super) fn extract_wire_token(params: &Value) -> u64 {
    params
        .get("wireToken")
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
        .unwrap_or(0)
}

pub(super) fn build_deliver_popup_msg_js(
    payload: &str,
    sender_origin: &str,
    target_origin: &str,
    from_opener: bool,
    popup_id: &str,
    wire_token: u64,
) -> String {
    let p_lit = serde_json::to_string(payload).unwrap_or_else(|_| "\"null\"".into());
    let o_lit = serde_json::to_string(sender_origin).unwrap_or_else(|_| "\"\"".into());
    let t_lit = serde_json::to_string(target_origin).unwrap_or_else(|_| "\"*\"".into());
    let id_lit = serde_json::to_string(popup_id).unwrap_or_else(|_| "\"\"".into());
    let flag = if from_opener { "true" } else { "false" };
    format!(
        "if (typeof globalThis.__diting_deliverPopupMsg === 'function') globalThis.__diting_deliverPopupMsg({p_lit}, {o_lit}, {t_lit}, {flag}, {id_lit}, {wire_token});"
    )
}
