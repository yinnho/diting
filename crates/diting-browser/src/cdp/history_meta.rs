//! CDP navigation history metadata (`userTypedURL`, `transitionType`) and
//! `Page.resetNavigationHistory` entry identity preservation.

use serde_json::{json, Value};
use std::collections::HashSet;

use super::params::integer;
use super::{page_of, page_of_mut, session_msg, Failure, Out, SharedHub};
use crate::session::{send_command, PageOp, SessionCommand};

#[derive(Clone, Debug)]
pub(super) struct RetainedEntry {
    pub id: i64,
    pub url: String,
    pub user_typed_url: String,
    pub title: String,
    pub transition_type: String,
}

#[derive(Default, Clone, Debug)]
pub(super) struct HistoryMeta {
    /// URLs committed via `Page.navigate` (`transitionType: "typed"`).
    pub typed_urls: HashSet<String>,
    /// Retained single entry after `Page.resetNavigationHistory` until a new
    /// navigation or history entry appends after it.
    pub reset_retained: Option<RetainedEntry>,
    /// Engine history snapshot `(entries, index)` observed immediately after
    /// reset (or before `sync_virtual_url` could resurrect a stale JS stack).
    pub reset_active: bool,
}

impl HistoryMeta {
    pub(super) fn record_typed_navigate(&mut self, url: &str) {
        if self.typed_urls.len() >= 4096 && !self.typed_urls.contains(url) {
            self.typed_urls.clear();
        }
        self.typed_urls.insert(url.to_string());
        self.reset_active = false;
    }

    pub(super) fn clear_reset_active(&mut self) {
        self.reset_active = false;
    }
}

fn origin_of(url: &str) -> Option<String> {
    super::url_origin(url).filter(|o| !o.is_empty() && o != "null")
}

fn build_entries(
    base: i64,
    raw_entries: &[String],
    raw_index: usize,
    meta: &HistoryMeta,
) -> (usize, Vec<Value>) {
    if meta.reset_active {
        if let Some(ref ret) = meta.reset_retained {
            let cur_matches = raw_entries.get(raw_index).is_some_and(|u| u == &ret.url)
                || raw_entries.len() == 1 && raw_entries[0] == ret.url;
            if cur_matches {
                let entry = json!({
                    "id": ret.id,
                    "url": ret.url,
                    "userTypedURL": ret.user_typed_url,
                    "title": ret.title,
                    "transitionType": ret.transition_type,
                });
                return (0, vec![entry]);
            }
        }
    }

    let mut last_doc_typed: Option<String> = None;
    let mut last_doc_origin: Option<String> = None;
    let mut out = Vec::with_capacity(raw_entries.len());

    for (position, url) in raw_entries.iter().enumerate() {
        if position == 0 {
            if let Some(ref ret) = meta.reset_retained {
                if ret.url == *url {
                    last_doc_typed = Some(ret.user_typed_url.clone());
                    last_doc_origin = origin_of(&ret.url);
                    out.push(json!({
                        "id": ret.id,
                        "url": ret.url,
                        "userTypedURL": ret.user_typed_url,
                        "title": ret.title,
                        "transitionType": ret.transition_type,
                    }));
                    continue;
                }
            }
            let transition = "auto_toplevel";
            last_doc_typed = Some(url.clone());
            last_doc_origin = origin_of(url);
            out.push(json!({
                "id": base + position as i64,
                "url": url,
                "userTypedURL": url,
                "title": "",
                "transitionType": transition,
            }));
            continue;
        }

        let is_typed = meta.typed_urls.contains(url);
        let cur_origin = origin_of(url);
        let same_origin_as_doc = cur_origin.is_some() && cur_origin == last_doc_origin && !is_typed;

        let (user_typed_url, transition_type) = if is_typed {
            last_doc_typed = Some(url.clone());
            last_doc_origin = cur_origin;
            (url.as_str(), "typed")
        } else if same_origin_as_doc {
            let inherited = last_doc_typed.as_deref().unwrap_or(url.as_str());
            (inherited, "link")
        } else {
            last_doc_typed = Some(url.clone());
            last_doc_origin = cur_origin;
            (url.as_str(), "link")
        };

        out.push(json!({
            "id": base + position as i64,
            "url": url,
            "userTypedURL": user_typed_url,
            "title": "",
            "transitionType": transition_type,
        }));
    }

    let clamped = if out.is_empty() {
        0
    } else {
        raw_index.min(out.len() - 1)
    };
    (clamped, out)
}

pub(super) async fn get_navigation_history(
    hub: SharedHub,
    session: &str,
) -> Result<Value, Failure> {
    let raw = super::target::navigation_history(hub.clone(), session).await?;
    let (base, meta) = {
        let guard = hub.lock().await;
        let page = page_of(&guard, session)?;
        (page.history_id_base, page.history_meta.clone())
    };
    let raw_index = raw.get("currentIndex").and_then(Value::as_u64).unwrap_or(0) as usize;
    let raw_entries: Vec<String> = raw
        .get("entries")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|e| e.get("url").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let (current_index, entries) = build_entries(base, &raw_entries, raw_index, &meta);
    Ok(json!({ "currentIndex": current_index, "entries": entries }))
}

pub(super) async fn reset_navigation_history(hub: SharedHub, session: &str) -> Result<(), Failure> {
    let before = get_navigation_history(hub.clone(), session).await?;
    let cur_idx = before
        .get("currentIndex")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let retained = before
        .get("entries")
        .and_then(Value::as_array)
        .and_then(|arr| arr.get(cur_idx))
        .and_then(|e| {
            Some(RetainedEntry {
                id: e.get("id")?.as_i64()?,
                url: e.get("url")?.as_str()?.to_string(),
                user_typed_url: e.get("userTypedURL")?.as_str()?.to_string(),
                title: e
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                transition_type: e
                    .get("transitionType")
                    .and_then(Value::as_str)
                    .unwrap_or("link")
                    .to_string(),
            })
        });

    let engine = {
        let guard = hub.lock().await;
        page_of(&guard, session)?.engine_session.clone()
    };

    if let Some(ref ret) = retained {
        if let Ok(url_lit) = serde_json::to_string(&ret.url) {
            let sync_js = format!("globalThis.__virtualUrl = {url_lit};");
            let _ = send_command(&engine, |reply| SessionCommand::Eval {
                script: sync_js,
                timeout_ms: Some(1500),
                reply,
            })
            .await;
        }
    }

    send_command(&engine, |reply| SessionCommand::Page {
        op: PageOp::ResetNavigationHistory,
        reply,
    })
    .await
    .map_err(|err| Failure::from(session_msg(err)))?;

    let mut guard = hub.lock().await;
    if let Ok(page) = page_of_mut(&mut guard, session) {
        page.history_meta.reset_retained = retained;
        page.history_meta.reset_active = true;
    }
    Ok(())
}

pub(super) async fn navigate_to_entry(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let entry_id = integer(params, "entryId")?;
    let mapped_params = {
        let mut guard = hub.lock().await;
        let page = page_of_mut(&mut guard, session)?;
        let base = page.history_id_base;
        if let Some(ref ret) = page.history_meta.reset_retained {
            if ret.id == entry_id {
                page.history_meta.clear_reset_active();
                let mut p = params.clone();
                if let Some(o) = p.as_object_mut() {
                    o.insert("entryId".into(), json!(base));
                }
                p
            } else {
                page.history_meta.clear_reset_active();
                params.clone()
            }
        } else {
            page.history_meta.clear_reset_active();
            params.clone()
        }
    };
    super::target::navigate_to_entry(hub, id, session, &mapped_params).await
}
