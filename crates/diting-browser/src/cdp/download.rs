//! CDP download behavior (`Browser.setDownloadBehavior` /
//! `Page.setDownloadBehavior`) and download lifecycle events
//! (`Browser.downloadWillBegin` / `Browser.downloadProgress` +
//! `Page.downloadWillBegin` / `Page.downloadProgress`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use diting::diting_browser::page::PageDownload;
use serde_json::{json, Value};
use tokio::sync::oneshot;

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

/// An in-flight download that can be canceled by `Browser.cancelDownload`.
pub(super) struct ActiveDownload {
    cancel_tx: Option<oneshot::Sender<()>>,
    target: String,
    cfg_client: u64,
    cfg_level: Option<String>,
    events_enabled: bool,
    total_bytes: u64,
    file_path: Option<PathBuf>,
}

/// `Browser.cancelDownload`: cancel an active download and emit
/// `downloadProgress` with `state: "canceled"`.
pub(super) async fn cancel_download(
    hub: SharedHub,
    client: u64,
    id: &Value,
    session: Option<&str>,
    params: &Value,
) -> Result<Out, Failure> {
    let guid = string(params, "guid")?.to_string();
    let mut out = Out::default();
    let removed = {
        let mut guard = hub.lock().await;
        let active = guard.active_downloads.remove(&guid);
        if let Some(mut active) = active {
            if let Some(tx) = active.cancel_tx.take() {
                let _ = tx.send(());
            }
            if let Some(path) = &active.file_path {
                let _ = std::fs::remove_file(path);
            }
            let progress_params = json!({
                "guid": guid,
                "totalBytes": active.total_bytes,
                "receivedBytes": 0,
                "state": "canceled",
            });
            if active.events_enabled {
                deliver(
                    &guard,
                    &mut out,
                    client,
                    (active.cfg_client, active.cfg_level.clone()),
                    "Browser.downloadProgress",
                    progress_params.clone(),
                );
            }
            to_sessions(
                &guard,
                &mut out,
                client,
                &active.target,
                |slot| slot.page_on,
                "Page.downloadProgress",
                || progress_params.clone(),
            );
            true
        } else {
            false
        }
    };
    let _ = removed;
    out.frames.push(ok(id, session, json!({})));
    Ok(out)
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

/// Handle a [`PageDownload`] captured by the session actor: announce
/// `downloadWillBegin` + `inProgress`, register an [`ActiveDownload`] so
/// `Browser.cancelDownload` can cancel it, and finish writing + emitting
/// `completed` after a short window unless canceled.
pub(super) fn on_download(
    hub: &mut Hub,
    hub_arc: SharedHub,
    target: &str,
    dl: PageDownload,
    out: &mut Out,
) {
    let Some(page) = hub.pages.get(target) else {
        return;
    };
    let (cfg_client, cfg) = hub
        .clients
        .get(&page.owner)
        .and_then(|c| c.download.as_ref())
        .map(|cfg| (page.owner, cfg.clone()))
        .or_else(|| {
            hub.sessions.values().find_map(|s| {
                matches!(&s.attached, super::Attached::Page(tid) if tid == target)
                    .then(|| {
                        hub.clients
                            .get(&s.client)
                            .and_then(|c| c.download.as_ref())
                            .map(|cfg| (s.client, cfg.clone()))
                    })
                    .flatten()
            })
        })
        .unzip();
    let cfg_client = cfg_client.unwrap_or(page.owner);
    let guid = uuid::Uuid::new_v4().to_string();
    let total_bytes = dl.bytes.len() as u64;
    let events_enabled = cfg.as_ref().is_some_and(|c| c.events_enabled);
    let cfg_level = cfg
        .as_ref()
        .and_then(|c| hub.level(c.session_id.as_deref()));

    let denied = cfg.as_ref().is_some_and(|c| c.behavior == "deny");
    let dest_path = cfg.as_ref().and_then(|c| {
        if !matches!(c.behavior.as_str(), "allow" | "allowAndName") {
            return None;
        }
        let dir = c.download_path.as_ref()?;
        let filename = if c.behavior == "allowAndName" {
            guid.as_str()
        } else {
            Path::new(&dl.suggested_filename)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("download")
        };
        Some(Path::new(dir).join(filename))
    });

    let begin_params = json!({
        "frameId": target,
        "guid": guid,
        "url": dl.url,
        "suggestedFilename": dl.suggested_filename,
    });

    if events_enabled {
        deliver(
            hub,
            out,
            0,
            (cfg_client, cfg_level.clone()),
            "Browser.downloadWillBegin",
            begin_params.clone(),
        );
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

    if denied {
        let progress_params = json!({
            "guid": guid,
            "totalBytes": total_bytes,
            "receivedBytes": 0,
            "state": "canceled",
        });
        if events_enabled {
            deliver(
                hub,
                out,
                0,
                (cfg_client, cfg_level),
                "Browser.downloadProgress",
                progress_params.clone(),
            );
        }
        to_sessions(
            hub,
            out,
            0,
            target,
            |slot| slot.page_on,
            "Page.downloadProgress",
            || progress_params.clone(),
        );
    } else {
        let in_progress = json!({
            "guid": guid,
            "totalBytes": total_bytes,
            "receivedBytes": 0,
            "state": "inProgress",
        });
        if events_enabled {
            deliver(
                hub,
                out,
                0,
                (cfg_client, cfg_level.clone()),
                "Browser.downloadProgress",
                in_progress.clone(),
            );
        }
        to_sessions(
            hub,
            out,
            0,
            target,
            |slot| slot.page_on,
            "Page.downloadProgress",
            || in_progress.clone(),
        );

        let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
        hub.active_downloads.insert(
            guid.clone(),
            ActiveDownload {
                cancel_tx: Some(cancel_tx),
                target: target.to_string(),
                cfg_client,
                cfg_level: cfg_level.clone(),
                events_enabled,
                total_bytes,
                file_path: dest_path.clone(),
            },
        );
        let target_owned = target.to_string();
        let bytes = dl.bytes;
        let window_ms = if total_bytes >= 1024 * 1024 { 250 } else { 25 };
        tokio::spawn(async move {
            let canceled = tokio::select! {
                _ = cancel_rx => true,
                _ = tokio::time::sleep(Duration::from_millis(window_ms)) => false,
            };
            if canceled {
                return;
            }
            let write_ok = match &dest_path {
                Some(path) => {
                    let parent_ok = path
                        .parent()
                        .map(|p| std::fs::create_dir_all(p).is_ok())
                        .unwrap_or(true);
                    parent_ok && std::fs::write(path, &bytes).is_ok()
                }
                None => true,
            };
            let state = if write_ok { "completed" } else { "canceled" };
            let progress_params = json!({
                "guid": guid,
                "totalBytes": total_bytes,
                "receivedBytes": if state == "completed" { total_bytes } else { 0 },
                "state": state,
            });
            let mut finish_out = Out::default();
            {
                let mut guard = hub_arc.lock().await;
                if guard.active_downloads.remove(&guid).is_none() {
                    // Canceled concurrently right as the timer elapsed.
                    if let Some(path) = &dest_path {
                        let _ = std::fs::remove_file(path);
                    }
                    return;
                }
                if events_enabled {
                    deliver(
                        &guard,
                        &mut finish_out,
                        0,
                        (cfg_client, cfg_level),
                        "Browser.downloadProgress",
                        progress_params.clone(),
                    );
                }
                to_sessions(
                    &guard,
                    &mut finish_out,
                    0,
                    &target_owned,
                    |slot| slot.page_on,
                    "Page.downloadProgress",
                    || progress_params.clone(),
                );
            }
            for (outbox, frame) in finish_out.spill {
                let _ = outbox.send(frame);
            }
        });
    }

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
