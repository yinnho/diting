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
    /// True only once this download has actually written `file_path`, preventing
    /// `Browser.cancelDownload` from deleting a pre-existing unrelated host file.
    file_created: std::sync::Arc<std::sync::atomic::AtomicBool>,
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
    let remove_path = {
        let mut guard = hub.lock().await;
        let active = guard.active_downloads.remove(&guid);
        if let Some(mut active) = active {
            if let Some(tx) = active.cancel_tx.take() {
                let _ = tx.send(());
            }
            let path_to_remove = if active
                .file_created
                .load(std::sync::atomic::Ordering::Acquire)
            {
                active.file_path.clone()
            } else {
                None
            };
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
            path_to_remove
        } else {
            None
        }
    };
    if let Some(path) = remove_path {
        let _ = tokio::task::spawn_blocking(move || {
            let _ = std::fs::remove_file(path);
        })
        .await;
    }
    out.frames.push(ok(id, session, json!({})));
    Ok(out)
}

const MAX_ACTIVE_DOWNLOADS: usize = 256;
const MAX_CDP_DOWNLOAD_FILENAME_BYTES: usize = 180;

/// Sanitize a server-suggested download filename into a single safe filename
/// component (stripping Unix/Windows path separators, NUL/control characters,
/// leading/trailing dots, and capping UTF-8 byte length).
fn sanitize_cdp_filename(raw: &str) -> String {
    let component: String = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .map(|c| if c.is_control() { '_' } else { c })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .to_string();
    if component.is_empty() || component == "." || component == ".." {
        return "download".to_string();
    }
    if component.len() <= MAX_CDP_DOWNLOAD_FILENAME_BYTES {
        return component;
    }
    let mut end = 0usize;
    for (idx, ch) in component.char_indices() {
        let next = idx + ch.len_utf8();
        if next > MAX_CDP_DOWNLOAD_FILENAME_BYTES {
            break;
        }
        end = next;
    }
    let trimmed = component[..end].trim_end_matches('.');
    if trimmed.is_empty() {
        "download".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Write download bytes atomically (`O_CREAT | O_EXCL | O_NOFOLLOW`) without
/// following symlinks, re-verifying the canonicalized parent directory after
/// `create_dir_all` against symlink-swap TOCTOU. When `dedup` is true, appends
/// ` (1)`, ` (2)`, ... on `AlreadyExists`.
fn write_download_nofollow_unique(
    path: &Path,
    bytes: &[u8],
    dedup: bool,
) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "download path has no parent directory",
        )
    })?;
    std::fs::create_dir_all(parent)?;
    // Re-canonicalize AFTER `create_dir_all` to close symlink-swap TOCTOU.
    let canon_parent = std::fs::canonicalize(parent)?;
    validate_download_dir(&canon_parent.to_string_lossy())
        .map_err(|msg| std::io::Error::new(std::io::ErrorKind::PermissionDenied, msg))?;
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let stem = Path::new(fname)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ext = Path::new(fname).extension().and_then(|s| s.to_str());
    let max_tries: u32 = if dedup { 1_000 } else { 0 };
    for n in 0..=max_tries {
        let candidate = if n == 0 {
            canon_parent.join(fname)
        } else {
            let next_name = match ext {
                Some(e) => format!("{stem} ({n}).{e}"),
                None => format!("{stem} ({n})"),
            };
            canon_parent.join(next_name)
        };
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        match opts.open(&candidate) {
            Ok(mut file) => {
                if !file.metadata()?.is_file() {
                    let _ = std::fs::remove_file(&candidate);
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "refusing non-regular download target",
                    ));
                }
                file.write_all(bytes)?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && dedup => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "download target already exists",
    ))
}

#[cfg(test)]
fn write_download_nofollow(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_download_nofollow_unique(path, bytes, false).map(|_| ())
}

/// Validate that `downloadPath` is inside `std::env::temp_dir()` (or optional
/// `DITING_DOWNLOAD_DIR`) unless `--allow-file-access` / `DITING_ALLOW_FILE_ACCESS`
/// is enabled, and contains no parent-traversal (`..`) components.
pub(super) fn validate_download_dir(raw: &str) -> Result<PathBuf, String> {
    if raw.contains('\0') {
        return Err("downloadPath contains NUL byte".to_string());
    }
    let path = Path::new(raw);
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("downloadPath must not contain '..' components".to_string());
    }
    let resolved = if path.exists() {
        std::fs::canonicalize(path).map_err(|e| format!("invalid downloadPath: {e}"))?
    } else {
        let mut cur = path;
        let mut suffix = Vec::new();
        while !cur.exists() {
            let Some(name) = cur.file_name() else {
                return Err("downloadPath has no existing ancestor directory".to_string());
            };
            suffix.push(name.to_os_string());
            cur = cur
                .parent()
                .ok_or_else(|| "downloadPath has no existing ancestor directory".to_string())?;
        }
        let mut base =
            std::fs::canonicalize(cur).map_err(|e| format!("invalid downloadPath: {e}"))?;
        for seg in suffix.into_iter().rev() {
            base.push(seg);
        }
        base
    };
    if !diting::diting_net::client::allow_file_access() {
        let in_temp = std::fs::canonicalize(std::env::temp_dir())
            .ok()
            .is_some_and(|tmp| resolved.starts_with(&tmp));
        #[cfg(unix)]
        let in_unix_tmp = std::fs::canonicalize("/tmp")
            .ok()
            .is_some_and(|tmp| resolved.starts_with(&tmp));
        #[cfg(not(unix))]
        let in_unix_tmp = false;
        let in_dl_dir = diting::env_knobs::download_dir_override()
            .and_then(|d| std::fs::canonicalize(d).ok())
            .is_some_and(|dir| resolved.starts_with(&dir));
        if !in_temp && !in_unix_tmp && !in_dl_dir {
            return Err(
                "Refusing downloadPath outside temp dir (set DITING_ALLOW_FILE_ACCESS=1 or DITING_DOWNLOAD_DIR)"
                    .to_string(),
            );
        }
    }
    Ok(resolved)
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
    if !matches!(behavior, "deny" | "allow" | "allowAndName" | "default") {
        return Err(invalid(&format!("Unknown download behavior: {behavior}")));
    }
    let path = optional_string(params, "downloadPath")?;
    let validated_path = match path {
        Some(p) if !p.trim().is_empty() => {
            let p_owned = p.to_string();
            let res = tokio::task::spawn_blocking(move || validate_download_dir(&p_owned))
                .await
                .map_err(|e| Failure::from(format!("downloadPath validation task failed: {e}")))?;
            Some(res.map_err(|e| invalid(&e))?)
        }
        Some(p) if p.contains('\0') => {
            return Err(invalid("downloadPath contains NUL byte"));
        }
        _ => None,
    };
    let events_enabled = optional_boolean(params, "eventsEnabled")?.unwrap_or(false);
    let ctx = optional_string(params, "browserContextId")?;
    let mut hub = hub.lock().await;
    if let Some(context) = ctx {
        if context != CONTEXT_ID && !hub.contexts.contains_non_default(context) {
            return Err(invalid(&format!(
                "Failed to find browser context for id {context}"
            )));
        }
    }
    if matches!(behavior, "allow" | "allowAndName") && validated_path.is_none() {
        return Err(invalid("downloadPath not provided"));
    }
    let engines: Vec<String> = {
        if let Some(slot) = hub.clients.get_mut(&client) {
            let key = ctx.map(str::to_string);
            slot.downloads.insert(
                key,
                DownloadConfig {
                    behavior: behavior.to_string(),
                    download_path: validated_path.map(|p| p.to_string_lossy().into_owned()),
                    events_enabled,
                    session_id: session.map(str::to_string),
                },
            );
        }
        hub.pages
            .values()
            .filter(|p| p.owner == client && ctx.is_none_or(|c| p.context == c))
            .map(|p| p.engine_session.clone())
            .collect()
    };
    drop(hub);
    sync_download_denied(engines, behavior == "deny").await;
    Ok(Out::from_frames(vec![ok(id, session, json!({}))]))
}

/// `Page.setDownloadBehavior`: page-scoped download behavior setter (legacy
/// CDP alias for `Browser.setDownloadBehavior` on the target's browser context).
pub(super) async fn set_page_download_behavior(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let behavior = string(params, "behavior")?;
    if !matches!(behavior, "deny" | "allow" | "allowAndName" | "default") {
        return Err(invalid(&format!("Unknown download behavior: {behavior}")));
    }
    let path = optional_string(params, "downloadPath")?;
    let validated_path = match path {
        Some(p) if !p.trim().is_empty() => {
            let p_owned = p.to_string();
            let res = tokio::task::spawn_blocking(move || validate_download_dir(&p_owned))
                .await
                .map_err(|e| Failure::from(format!("downloadPath validation task failed: {e}")))?;
            Some(res.map_err(|e| invalid(&e))?)
        }
        Some(p) if p.contains('\0') => {
            return Err(invalid("downloadPath contains NUL byte"));
        }
        _ => None,
    };
    if matches!(behavior, "allow" | "allowAndName") && validated_path.is_none() {
        return Err(invalid("downloadPath not provided"));
    }
    let mut guard = hub.lock().await;
    let client = guard
        .sessions
        .get(session)
        .map(|s| s.client)
        .ok_or(Failure::UnknownSession)?;
    let page_ctx = super::page_of(&guard, session)?.context.clone();
    let engines: Vec<String> = {
        if let Some(slot) = guard.clients.get_mut(&client) {
            let key = Some(page_ctx.clone());
            let prev = slot.downloads.get(&key).cloned();
            slot.downloads.insert(
                key,
                DownloadConfig {
                    behavior: behavior.to_string(),
                    download_path: validated_path.map(|p| p.to_string_lossy().into_owned()),
                    events_enabled: prev.as_ref().is_some_and(|p| p.events_enabled),
                    session_id: prev.and_then(|p| p.session_id),
                },
            );
        }
        guard
            .pages
            .values()
            .filter(|p| {
                p.context == page_ctx
                    && (p.owner == client
                        || guard
                            .sessions
                            .get(session)
                            .is_some_and(|s| s.on(&p.target_id)))
            })
            .map(|p| p.engine_session.clone())
            .collect()
    };
    drop(guard);
    sync_download_denied(engines, behavior == "deny").await;
    Ok(Out::from_frames(vec![ok(id, Some(session), json!({}))]))
}

async fn sync_download_denied(engines: Vec<String>, denied: bool) {
    for engine in engines {
        let _ =
            crate::session::send_command(&engine, |reply| crate::session::SessionCommand::Page {
                op: crate::session::PageOp::DownloadDenied { denied },
                reply,
            })
            .await;
    }
}

/// Sync initial header-stage download deny flag onto a newly created target
/// when its owner/context already configured `behavior == "deny"` or active
/// download quota is full.
pub(super) async fn maybe_sync_page_download_policy(hub: &SharedHub, target_id: &str) {
    let target = {
        let guard = hub.lock().await;
        let Some(page) = guard.pages.get(target_id) else {
            return;
        };
        let denied = guard
            .clients
            .get(&page.owner)
            .and_then(|c| {
                c.downloads
                    .get(&Some(page.context.clone()))
                    .or_else(|| c.downloads.get(&None))
            })
            .is_some_and(|cfg| cfg.behavior == "deny")
            || guard.active_downloads.len() >= MAX_ACTIVE_DOWNLOADS;
        denied.then(|| page.engine_session.clone())
    };
    if let Some(engine) = target {
        sync_download_denied(vec![engine], true).await;
    }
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
    let page_ctx = page.context.as_str();
    let lookup_cfg = |c: &super::hub::ClientSlot| -> Option<DownloadConfig> {
        c.downloads
            .get(&Some(page_ctx.to_string()))
            .or_else(|| c.downloads.get(&None))
            .cloned()
    };
    let (cfg_client, cfg) = hub
        .clients
        .get(&page.owner)
        .and_then(lookup_cfg)
        .map(|cfg| (page.owner, cfg))
        .or_else(|| {
            hub.sessions.values().find_map(|s| {
                matches!(&s.attached, super::Attached::Page(tid) if tid == target)
                    .then(|| {
                        hub.clients
                            .get(&s.client)
                            .and_then(lookup_cfg)
                            .map(|cfg| (s.client, cfg))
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

    let denied = cfg.as_ref().is_some_and(|c| c.behavior == "deny")
        || hub.active_downloads.len() >= MAX_ACTIVE_DOWNLOADS;
    let dedup_filename = cfg.as_ref().is_some_and(|c| c.behavior == "allow");
    let dest_path = cfg.as_ref().and_then(|c| {
        if !matches!(c.behavior.as_str(), "allow" | "allowAndName") {
            return None;
        }
        let dir = c.download_path.as_ref()?;
        let filename = if c.behavior == "allowAndName" {
            guid.clone()
        } else {
            sanitize_cdp_filename(&dl.suggested_filename)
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
        let file_created = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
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
                file_created: file_created.clone(),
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
            let (write_ok, final_written_path) = match &dest_path {
                Some(path) => {
                    let path_c = path.clone();
                    let written = tokio::task::spawn_blocking(move || {
                        write_download_nofollow_unique(&path_c, &bytes, dedup_filename).ok()
                    })
                    .await
                    .ok()
                    .flatten();
                    if written.is_some() {
                        file_created.store(true, std::sync::atomic::Ordering::Release);
                    }
                    (written.is_some(), written)
                }
                None => (true, None),
            };
            let state = if write_ok { "completed" } else { "canceled" };
            let mut progress_params = json!({
                "guid": guid,
                "totalBytes": total_bytes,
                "receivedBytes": if state == "completed" { total_bytes } else { 0 },
                "state": state,
            });
            if state == "completed" {
                if let Some(path) = final_written_path.as_ref().or(dest_path.as_ref()) {
                    progress_params["filePath"] = json!(path.to_string_lossy());
                }
            }
            let mut finish_out = Out::default();
            let canceled_late = {
                let mut guard = hub_arc.lock().await;
                if guard.active_downloads.remove(&guid).is_none() {
                    true
                } else {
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
                    false
                }
            };
            if canceled_late {
                // Canceled concurrently right as the timer elapsed — remove
                // outside `hub` lock on a blocking thread.
                if let Some(path) = final_written_path.or(dest_path) {
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = std::fs::remove_file(path);
                    })
                    .await;
                }
                return;
            }
            super::hub::drain_spill(finish_out.spill);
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

#[cfg(test)]
mod round59_tests {
    use super::*;

    #[test]
    fn round59_cdp_download_sanitizes_filename_and_blocks_symlinks() {
        assert_eq!(sanitize_cdp_filename("..\\..\\evil.txt"), "evil.txt");
        assert_eq!(sanitize_cdp_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_cdp_filename(".."), "download");
        assert_eq!(sanitize_cdp_filename("a\x00b\nc.txt"), "a_b_c.txt");
        let long_cjk = format!("{}.bin", "文".repeat(100));
        let clean = sanitize_cdp_filename(&long_cjk);
        assert!(clean.len() <= MAX_CDP_DOWNLOAD_FILENAME_BYTES);

        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let victim = dir.path().join("victim.txt");
            std::fs::write(&victim, b"untouched").unwrap();
            let link = dir.path().join("dl.txt");
            std::os::unix::fs::symlink(&victim, &link).unwrap();
            assert!(write_download_nofollow(&link, b"pwned").is_err());
            assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
            // Normal file write succeeds.
            let ok_file = dir.path().join("good.txt");
            write_download_nofollow(&ok_file, b"hello").unwrap();
            assert_eq!(std::fs::read(&ok_file).unwrap(), b"hello");
        }
    }

    #[test]
    fn round63_validate_download_dir_rejects_traversal_and_outside_paths() {
        let tmp_sub = std::env::temp_dir().join("diting-round63-dl-test");
        assert!(validate_download_dir(tmp_sub.to_str().unwrap()).is_ok());

        let traversal = format!("{}/../etc", std::env::temp_dir().display());
        assert!(validate_download_dir(&traversal).is_err());
        assert!(validate_download_dir("/tmp/bad\0dir").is_err());
        assert!(validate_download_dir("relative/path").is_err());
        if !diting::diting_net::client::allow_file_access() {
            assert!(validate_download_dir("/etc").is_err());
        }
    }
}
