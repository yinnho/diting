//! CDP download behavior (`Browser.setDownloadBehavior` /
//! `Page.setDownloadBehavior`) and download lifecycle events
//! (`Browser.downloadWillBegin` / `Browser.downloadProgress` +
//! `Page.downloadWillBegin` / `Page.downloadProgress`).

use std::path::Path;

use diting::diting_browser::page::PageDownload;
use serde_json::{json, Value};

use super::params::{invalid, optional_boolean, optional_string, string};
use super::{deliver, ok, to_sessions, Failure, Hub, Out, SharedHub, CONTEXT_ID};

#[derive(Clone, Debug)]
pub(super) struct DownloadConfig {
    pub behavior: String,
    pub download_path: Option<String>,
    pub events_enabled: bool,
    /// Browser-level session that enabled download events (if any).
    pub session_id: Option<String>,
}

/// `Browser.setDownloadBehavior`: validate parameters, record the client's
/// download directory and event preference, and return `{}`.
pub(super) async fn set_download_behavior(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    params: &Value,
) -> Result<Out, Failure> {
    let behavior = string(params, "behavior")?;
    let path = optional_string(params, "downloadPath")?;
    let events_enabled = optional_boolean(params, "eventsEnabled")?.unwrap_or(false);
    let ctx = optional_string(params, "browserContextId")?;
    let mut hub = hub.lock().await;
    if let Some(context) = ctx {
        if context != CONTEXT_ID && !hub.contexts.contains(context) {
            return Err(invalid(&format!(
                "Failed to find browser context for id {context}"
            )));
        }
    }
    if matches!(behavior, "allow" | "allowAndName") && path.is_none() {
        return Err(invalid("downloadPath not provided"));
    }
    if let Some(slot) = hub.clients.get_mut(&client) {
        slot.download = Some(DownloadConfig {
            behavior: behavior.to_string(),
            download_path: path.map(str::to_string),
            events_enabled,
            session_id: session.map(str::to_string),
        });
    }
    Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
}

/// Handle a [`PageDownload`] captured by the session actor: write the file
/// according to the owner client's `DownloadConfig` and emit CDP download
/// events.
pub(super) fn on_download(hub: &Hub, target: &str, dl: PageDownload, out: &mut Out) {
    let Some(page) = hub.pages.get(target) else {
        return;
    };
    let (cfg_client, cfg) = hub
        .clients
        .get(&page.owner)
        .and_then(|c| c.download.as_ref())
        .map(|cfg| (page.owner, cfg))
        .or_else(|| {
            hub.sessions.values().find_map(|s| {
                matches!(&s.attached, super::Attached::Page(tid) if tid == target)
                    .then(|| {
                        hub.clients
                            .get(&s.client)
                            .and_then(|c| c.download.as_ref())
                            .map(|cfg| (s.client, cfg))
                    })
                    .flatten()
            })
        })
        .unzip();
    let cfg_client = cfg_client.unwrap_or(page.owner);
    let guid = uuid::Uuid::new_v4().to_string();
    let total_bytes = dl.bytes.len() as u64;
    let mut state = "completed";

    if let Some(cfg) = cfg {
        match cfg.behavior.as_str() {
            "deny" => {
                state = "canceled";
            }
            "allow" | "allowAndName" => {
                if let Some(dir) = &cfg.download_path {
                    let filename = if cfg.behavior == "allowAndName" {
                        guid.as_str()
                    } else {
                        Path::new(&dl.suggested_filename)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("download")
                    };
                    let dir_path = Path::new(dir);
                    if std::fs::create_dir_all(dir_path).is_err()
                        || std::fs::write(dir_path.join(filename), &dl.bytes).is_err()
                    {
                        state = "canceled";
                    }
                }
            }
            _ => {}
        }
    }

    let begin_params = json!({
        "frameId": target,
        "guid": guid,
        "url": dl.url,
        "suggestedFilename": dl.suggested_filename,
    });
    let progress_params = json!({
        "guid": guid,
        "totalBytes": total_bytes,
        "receivedBytes": if state == "completed" { total_bytes } else { 0 },
        "state": state,
    });

    if let Some(cfg) = cfg {
        if cfg.events_enabled {
            let level = hub.level(cfg.session_id.as_deref());
            deliver(
                hub,
                out,
                0,
                (cfg_client, level.clone()),
                "Browser.downloadWillBegin",
                begin_params.clone(),
            );
            deliver(
                hub,
                out,
                0,
                (cfg_client, level),
                "Browser.downloadProgress",
                progress_params.clone(),
            );
        }
    }

    to_sessions(
        hub,
        out,
        0,
        target,
        |slot| slot.page_on,
        "Page.downloadWillBegin",
        || begin_params.clone(),
    );
    to_sessions(
        hub,
        out,
        0,
        target,
        |slot| slot.page_on,
        "Page.downloadProgress",
        || progress_params.clone(),
    );
    // A navigation that converts into a download clears the scheduled
    // navigation on the frame (so Playwright's `locator.click()` stops
    // waiting on `Page.frameRequestedNavigation`).
    to_sessions(
        hub,
        out,
        0,
        target,
        |slot| slot.page_on,
        "Page.frameClearedScheduledNavigation",
        || json!({ "frameId": target }),
    );
    to_sessions(
        hub,
        out,
        0,
        target,
        |slot| slot.page_on,
        "Page.frameStoppedLoading",
        || json!({ "frameId": target }),
    );
}
