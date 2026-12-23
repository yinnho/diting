//! `DOMStorage.*` mutation event emission and cross-target namespace routing
//! (`localStorage` fans out to same-origin pages in the same browser context;
//! `sessionStorage` stays target-local).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::{security_origin, to_sessions, Hub, Out};

static PEER_STORAGE_QUEUES: OnceLock<Mutex<HashMap<String, mpsc::UnboundedSender<String>>>> =
    OnceLock::new();

/// Enqueue a `StorageEvent` dispatch script on `engine_session` so consecutive
/// cross-page `localStorage` mutations execute strictly in FIFO order instead of
/// racing across concurrent `tokio::spawn` tasks.
fn enqueue_peer_storage_eval(engine_session: String, js: String) {
    let map = PEER_STORAGE_QUEUES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tx) = guard.get(&engine_session) {
        if tx.send(js.clone()).is_ok() {
            return;
        }
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let _ = tx.send(js);
    guard.insert(engine_session.clone(), tx);
    drop(guard);
    tokio::spawn(async move {
        while let Some(script) = rx.recv().await {
            let res = crate::session::send_command(&engine_session, |reply| {
                crate::session::SessionCommand::Eval {
                    script,
                    timeout_ms: Some(1500),
                    reply,
                }
            })
            .await;
            if res.is_err() {
                break;
            }
        }
        let mut guard = PEER_STORAGE_QUEUES
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.get(&engine_session).is_some_and(|tx| tx.is_closed()) {
            guard.remove(&engine_session);
        }
    });
}

pub(super) fn handle_storage_mutation(
    hub: &Hub,
    local: u64,
    target: &str,
    params: &Value,
    out: &mut Out,
) {
    let Some((owner, context, page_url)) = hub
        .pages
        .get(target)
        .map(|p| (p.owner, p.context.clone(), p.url.clone()))
    else {
        return;
    };
    // Derive storage origin authoritatively from Rust's tracked page URL
    // rather than trusting JS-supplied `params["securityOrigin"]`.
    let origin = security_origin(&page_url);
    let is_local = params
        .get("isLocalStorage")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let key = params.get("key").and_then(Value::as_str);
    let old_val = params.get("oldValue").and_then(Value::as_str);
    let new_val = params.get("newValue").and_then(Value::as_str);

    let storage_id = json!({
        "securityOrigin": origin,
        "isLocalStorage": is_local,
    });

    let (method, payload) = match (key, old_val, new_val) {
        (None, _, _) => (
            "DOMStorage.domStorageItemsCleared",
            json!({ "storageId": storage_id }),
        ),
        (Some(k), None, Some(nv)) => (
            "DOMStorage.domStorageItemAdded",
            json!({
                "storageId": storage_id,
                "key": k,
                "newValue": nv,
            }),
        ),
        (Some(k), Some(ov), Some(nv)) => (
            "DOMStorage.domStorageItemUpdated",
            json!({
                "storageId": storage_id,
                "key": k,
                "oldValue": ov,
                "newValue": nv,
            }),
        ),
        (Some(k), Some(_), None) => (
            "DOMStorage.domStorageItemRemoved",
            json!({
                "storageId": storage_id,
                "key": k,
            }),
        ),
        _ => return,
    };

    if !is_local {
        to_sessions(
            hub,
            out,
            local,
            target,
            |slot| slot.dom_storage_on,
            method,
            || payload.clone(),
        );
        return;
    }

    let targets: Vec<String> = hub
        .pages
        .values()
        .filter(|p| {
            p.owner == owner
                && p.context == context
                && (p.target_id == target || (origin != "://" && security_origin(&p.url) == origin))
        })
        .map(|p| p.target_id.clone())
        .collect();

    for tid in targets {
        to_sessions(
            hub,
            out,
            local,
            &tid,
            |slot| slot.dom_storage_on,
            method,
            || payload.clone(),
        );
    }

    // HTML §11.2.1: dispatch DOM `storage` event to other same-origin pages in
    // the same BrowserContext when `localStorage` changes.
    if origin != "://" {
        let peer_engines: Vec<String> = hub
            .pages
            .values()
            .filter(|p| {
                p.target_id != target
                    && p.owner == owner
                    && p.context == context
                    && security_origin(&p.url) == origin
            })
            .map(|p| p.engine_session.clone())
            .collect();
        if !peer_engines.is_empty() && tokio::runtime::Handle::try_current().is_ok() {
            let k_lit = serde_json::to_string(&key).unwrap_or_else(|_| "null".into());
            let o_lit = serde_json::to_string(&old_val).unwrap_or_else(|_| "null".into());
            let n_lit = serde_json::to_string(&new_val).unwrap_or_else(|_| "null".into());
            let u_lit = serde_json::to_string(&page_url).unwrap_or_else(|_| "\"\"".into());
            let js = format!(
                "(function(){{try{{window.dispatchEvent(new StorageEvent('storage',{{key:{k_lit},oldValue:{o_lit},newValue:{n_lit},url:{u_lit},storageArea:window.localStorage}}));}}catch(_){{}}}})();"
            );
            for eng in peer_engines {
                enqueue_peer_storage_eval(eng, js.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::hub::ClientSlot;
    use crate::cdp::{Attached, Hub, PageSlot, SessionSlot};

    fn test_page(owner: u64, tid: &str, url: &str) -> PageSlot {
        let mut page = PageSlot::new(
            owner,
            tid.to_string(),
            format!("eng-{tid}"),
            "default".to_string(),
            url.to_string(),
            String::new(),
            1,
        );
        page.worlds.clear();
        page.binding_nonce.clear();
        page
    }

    #[test]
    fn round41_dom_storage_derives_authoritative_origin_and_blocks_spoofing() {
        let mut hub = Hub::default();
        let (tx, _rx) = tokio::sync::mpsc::channel(16);
        hub.clients.insert(
            1,
            ClientSlot {
                outbox: tx,
                auto_attach: false,
                auto_attach_tabs: false,
                auto_attach_shared_worker: false,
                auto_attach_shared_worker_wait: false,
                wait_debugger: false,
                discover: false,
                downloads: std::collections::HashMap::new(),
            },
        );
        hub.pages.insert(
            "attacker".into(),
            test_page(1, "attacker", "https://evil.example/a"),
        );
        hub.pages.insert(
            "victim".into(),
            test_page(1, "victim", "https://victim.example/v"),
        );

        let mut victim_slot =
            SessionSlot::new(1, Attached::Page("victim".into()), None, false, false);
        victim_slot.dom_storage_on = true;
        let victim_sid = victim_slot.id.clone();
        hub.sessions.insert(victim_sid.clone(), victim_slot);

        let mut attacker_slot =
            SessionSlot::new(1, Attached::Page("attacker".into()), None, false, false);
        attacker_slot.dom_storage_on = true;
        let attacker_sid = attacker_slot.id.clone();
        hub.sessions.insert(attacker_sid.clone(), attacker_slot);

        let mut out = Out::default();
        handle_storage_mutation(
            &hub,
            1,
            "attacker",
            &json!({
                "securityOrigin": "https://victim.example",
                "isLocalStorage": true,
                "key": "k",
                "oldValue": null,
                "newValue": "spoofed",
            }),
            &mut out,
        );

        assert_eq!(out.frames.len(), 1, "must not fan out to victim target");
        let ev: Value = serde_json::from_str(&out.frames[0]).unwrap();
        assert_eq!(ev["sessionId"], attacker_sid);
        assert_eq!(
            ev["params"]["storageId"]["securityOrigin"],
            "https://evil.example"
        );
    }
}
