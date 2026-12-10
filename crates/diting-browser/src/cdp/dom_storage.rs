//! `DOMStorage.*` mutation event emission and cross-target namespace routing
//! (`localStorage` fans out to same-origin pages in the same browser context;
//! `sessionStorage` stays target-local).

use serde_json::{json, Value};

use super::{security_origin, to_sessions, Hub, Out};

pub(super) fn handle_storage_mutation(
    hub: &Hub,
    local: u64,
    target: &str,
    params: &Value,
    out: &mut Out,
) {
    let origin = params
        .get("securityOrigin")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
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

    let Some((owner, context)) = hub.pages.get(target).map(|p| (p.owner, p.context.clone())) else {
        return;
    };

    let targets: Vec<String> = hub
        .pages
        .values()
        .filter(|p| {
            p.owner == owner
                && p.context == context
                && (p.target_id == target
                    || (!origin.is_empty() && security_origin(&p.url) == origin))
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
}
