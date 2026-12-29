//! W3C WebDriver BiDi download lifecycle (`browsingContext.downloadWillBegin`,
//! `browsingContext.downloadEnd`) and `browser.setDownloadBehavior` enforcement.
//!
//! Zero `unsafe` (R3 face boundary). `BidiHub` is NEVER held across `.await`.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use diting::diting_browser::page::PageDownload;
use serde_json::{Value, json};

use super::hub::{BidiHub, emit_event_locked, now_millis};

const MAX_DOWNLOAD_FILENAME_BYTES: usize = 180;

/// Return `true` if `headers` contains a `Content-Disposition: attachment...` header.
pub(crate) fn is_attachment_disposition(headers: &HashMap<String, String>) -> bool {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-disposition"))
        .is_some_and(|(_, v)| {
            v.trim_start()
                .to_ascii_lowercase()
                .starts_with("attachment")
        })
}

/// Extract a suggested filename from a `Content-Disposition` response header.
pub(crate) fn extract_disposition_filename(headers: &HashMap<String, String>) -> Option<String> {
    let header = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-disposition"))
        .map(|(_, v)| v.as_str())?;
    for part in header.split(';').skip(1) {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("filename=") {
            let offset = trimmed.len() - rest.len();
            let raw = trimmed[offset..]
                .trim()
                .trim_matches('"')
                .trim_matches('\'');
            if !raw.is_empty() {
                return Some(raw.to_string());
            }
        }
    }
    None
}

/// Sanitize a server- or attribute-suggested filename into a single safe
/// filename component (stripping path separators, control chars, leading/trailing
/// dots, and capping UTF-8 byte length).
pub(crate) fn sanitize_download_filename(raw: &str) -> String {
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
    if component.len() <= MAX_DOWNLOAD_FILENAME_BYTES {
        return component;
    }
    let mut end = 0usize;
    for (idx, ch) in component.char_indices() {
        let next = idx + ch.len_utf8();
        if next > MAX_DOWNLOAD_FILENAME_BYTES {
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

/// Atomically write downloaded bytes into `dir/<sanitized>` using
/// `O_CREAT | O_EXCL | O_NOFOLLOW` (deduplicating with ` (1)`, ` (2)`, ... on
/// collision), enforcing download-directory sandbox containment both before
/// and after `create_dir_all` against symlink-swap TOCTOU. Preserves `dir`'s
/// user-supplied prefix so callers checking `filepath.startswith(destinationFolder)`
/// match even on macOS where `/var` -> `/private/var`.
pub(crate) fn write_download_file(
    dir: &Path,
    suggested_filename: &str,
    bytes: &[u8],
) -> std::io::Result<PathBuf> {
    if dir.to_string_lossy().contains('\0')
        || dir.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid download destination folder",
        ));
    }
    let dir_str = dir.to_str().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid download destination folder",
        )
    })?;
    crate::server::validate_download_dir(dir_str)
        .map_err(|msg| std::io::Error::new(std::io::ErrorKind::PermissionDenied, msg))?;
    std::fs::create_dir_all(dir)?;
    // Re-canonicalize AFTER `create_dir_all` to close symlink-swap TOCTOU.
    let canon_dir = std::fs::canonicalize(dir)?;
    let canon_str = canon_dir.to_str().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "invalid canonical download destination folder",
        )
    })?;
    crate::server::validate_download_dir(canon_str)
        .map_err(|msg| std::io::Error::new(std::io::ErrorKind::PermissionDenied, msg))?;
    let fname = sanitize_download_filename(suggested_filename);
    let stem = Path::new(&fname)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ext = Path::new(&fname).extension().and_then(|s| s.to_str());
    for n in 0..=1_000u32 {
        let chosen_name = if n == 0 {
            fname.clone()
        } else {
            match ext {
                Some(e) => format!("{stem} ({n}).{e}"),
                None => format!("{stem} ({n})"),
            }
        };
        let canon_candidate = canon_dir.join(&chosen_name);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        match opts.open(&canon_candidate) {
            Ok(mut file) => {
                if !file.metadata()?.is_file() {
                    let _ = std::fs::remove_file(&canon_candidate);
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "refusing non-regular download target",
                    ));
                }
                file.write_all(bytes)?;
                return Ok(dir.join(&chosen_name));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "download target already exists",
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EffectiveDownloadPolicy {
    Allowed(PathBuf),
    Denied,
}

/// Resolve the effective BiDi download policy for `user_context` (per-user-context
/// override takes precedence over global override; default is allowed into a
/// session-neutral temp directory).
pub(crate) fn resolve_download_policy(
    by_uc: Option<&Value>,
    global: Option<&Value>,
) -> EffectiveDownloadPolicy {
    let effective = by_uc.or(global);
    if let Some(obj) = effective.and_then(Value::as_object) {
        match obj.get("type").and_then(Value::as_str) {
            Some("denied") => return EffectiveDownloadPolicy::Denied,
            Some("allowed") => {
                if let Some(folder) = obj.get("destinationFolder").and_then(Value::as_str) {
                    return EffectiveDownloadPolicy::Allowed(PathBuf::from(folder));
                }
            }
            _ => {}
        }
    }
    EffectiveDownloadPolicy::Allowed(std::env::temp_dir().join("diting-bidi-downloads"))
}

/// Process a `PageDownload` delivered by the engine push loop, emitting
/// `browsingContext.downloadWillBegin` followed by `browsingContext.downloadEnd`
/// (`"complete"` with `filepath`, or `"canceled"` when denied or write fails).
pub(crate) async fn handle_page_download(
    hub: &BidiHub,
    sid: &str,
    context_id: &str,
    dl: PageDownload,
    nav_id: Option<String>,
    ts: u64,
) -> bool {
    let dl_id = uuid::Uuid::new_v4().to_string();

    let (effective_ctx, uc, policy, nav_val, download_done) = {
        let mut guard = hub.lock().await;
        let Some(session) = guard.sessions.get_mut(sid) else {
            return false;
        };
        let (effective_ctx, uc, resolved_nav, download_done) = {
            let Some(slot) = session.contexts.get_mut(context_id) else {
                return false;
            };
            let pending_nav = slot.meta.pending_download_nav.clone();
            let resolved_nav = nav_id.or(pending_nav);
            let done_notify = std::sync::Arc::clone(&slot.meta.download_done);
            let uc = slot.user_context.clone();
            let is_blank = slot.url == "about:blank";
            let opener = slot.meta.original_opener.clone();
            // If a newly opened popup tab (`about:blank`) immediately received a
            // download response (e.g. `<a target="_blank">` with Content-Disposition:
            // attachment), attribute the download events to its opener per Chrome/WPT.
            let eff = if is_blank
                && let Some(op) = opener
                && session.contexts.contains_key(&op)
            {
                op
            } else {
                context_id.to_string()
            };
            (eff, uc, resolved_nav, done_notify)
        };
        let nav_val = resolved_nav.map_or(Value::Null, Value::String);
        let policy = resolve_download_policy(
            session.extras.download_behavior_by_uc.get(&uc),
            session.extras.download_behavior_global.as_ref(),
        );
        emit_event_locked(
            session,
            Some(&effective_ctx),
            Some(&uc),
            "browsingContext.downloadWillBegin",
            json!({
                "context": effective_ctx,
                "download": dl_id,
                "navigation": nav_val,
                "suggestedFilename": dl.suggested_filename,
                "timestamp": ts,
                "url": dl.url,
                "userContext": uc,
            }),
        );
        if policy == EffectiveDownloadPolicy::Denied {
            if let Some(slot) = session.contexts.get_mut(context_id) {
                slot.meta.pending_download_nav = None;
            }
            emit_event_locked(
                session,
                Some(&effective_ctx),
                Some(&uc),
                "browsingContext.downloadEnd",
                json!({
                    "context": effective_ctx,
                    "download": dl_id,
                    "navigation": nav_val,
                    "status": "canceled",
                    "timestamp": now_millis(),
                    "url": dl.url,
                    "userContext": uc,
                }),
            );
            download_done.notify_waiters();
            return true;
        }
        (effective_ctx, uc, policy, nav_val, download_done)
    };

    let EffectiveDownloadPolicy::Allowed(dest_dir) = policy else {
        download_done.notify_waiters();
        return true;
    };
    let fname = dl.suggested_filename.clone();
    let bytes = dl.bytes;
    let written =
        tokio::task::spawn_blocking(move || write_download_file(&dest_dir, &fname, &bytes))
            .await
            .ok()
            .and_then(Result::ok);

    let mut guard = hub.lock().await;
    let Some(session) = guard.sessions.get_mut(sid) else {
        download_done.notify_waiters();
        return false;
    };
    if let Some(slot) = session.contexts.get_mut(context_id) {
        slot.meta.pending_download_nav = None;
    }
    if !session.contexts.contains_key(&effective_ctx) && !session.contexts.contains_key(context_id)
    {
        download_done.notify_waiters();
        return false;
    }
    let end_payload = match written {
        Some(path) => json!({
            "context": effective_ctx,
            "download": dl_id,
            "filepath": path.to_string_lossy(),
            "navigation": nav_val,
            "status": "complete",
            "timestamp": now_millis(),
            "url": dl.url,
            "userContext": uc,
        }),
        None => json!({
            "context": effective_ctx,
            "download": dl_id,
            "navigation": nav_val,
            "status": "canceled",
            "timestamp": now_millis(),
            "url": dl.url,
            "userContext": uc,
        }),
    };
    emit_event_locked(
        session,
        Some(&effective_ctx),
        Some(&uc),
        "browsingContext.downloadEnd",
        end_payload,
    );
    download_done.notify_waiters();
    true
}

/// Emit `browsingContext.downloadWillBegin` and `browsingContext.downloadEnd` for
/// a `Content-Disposition: attachment` navigation triggered inside a child iframe.
pub(crate) async fn handle_child_frame_download(
    hub: &BidiHub,
    sid: &str,
    frame_id: &str,
    uc: &str,
    dl: PageDownload,
    nav_id: Option<String>,
    ts: u64,
) {
    let dl_id = uuid::Uuid::new_v4().to_string();
    let nav_val = nav_id.map_or(Value::Null, Value::String);
    let policy = {
        let guard = hub.lock().await;
        let Some(session) = guard.sessions.get(sid) else {
            return;
        };
        let policy = resolve_download_policy(
            session.extras.download_behavior_by_uc.get(uc),
            session.extras.download_behavior_global.as_ref(),
        );
        emit_event_locked(
            session,
            Some(frame_id),
            Some(uc),
            "browsingContext.downloadWillBegin",
            json!({
                "context": frame_id,
                "download": dl_id,
                "navigation": nav_val,
                "suggestedFilename": dl.suggested_filename,
                "timestamp": ts,
                "url": dl.url,
                "userContext": uc,
            }),
        );
        if policy == EffectiveDownloadPolicy::Denied {
            emit_event_locked(
                session,
                Some(frame_id),
                Some(uc),
                "browsingContext.downloadEnd",
                json!({
                    "context": frame_id,
                    "download": dl_id,
                    "navigation": nav_val,
                    "status": "canceled",
                    "timestamp": now_millis(),
                    "url": dl.url,
                    "userContext": uc,
                }),
            );
            return;
        }
        policy
    };
    let EffectiveDownloadPolicy::Allowed(dest_dir) = policy else {
        return;
    };
    let fname = dl.suggested_filename.clone();
    let bytes = dl.bytes;
    let written =
        tokio::task::spawn_blocking(move || write_download_file(&dest_dir, &fname, &bytes))
            .await
            .ok()
            .and_then(Result::ok);
    let guard = hub.lock().await;
    let Some(session) = guard.sessions.get(sid) else {
        return;
    };
    let end_payload = match written {
        Some(path) => json!({
            "context": frame_id,
            "download": dl_id,
            "filepath": path.to_string_lossy(),
            "navigation": nav_val,
            "status": "complete",
            "timestamp": now_millis(),
            "url": dl.url,
            "userContext": uc,
        }),
        None => json!({
            "context": frame_id,
            "download": dl_id,
            "navigation": nav_val,
            "status": "canceled",
            "timestamp": now_millis(),
            "url": dl.url,
            "userContext": uc,
        }),
    };
    emit_event_locked(
        session,
        Some(frame_id),
        Some(uc),
        "browsingContext.downloadEnd",
        end_payload,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_download_filename_strips_traversal_and_control_chars() {
        assert_eq!(sanitize_download_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_download_filename("a\\b\\foo.txt"), "foo.txt");
        assert_eq!(sanitize_download_filename("..."), "download");
        assert_eq!(sanitize_download_filename("a\x00b.txt"), "a_b.txt");
        assert_eq!(sanitize_download_filename("report.pdf"), "report.pdf");
    }

    #[test]
    fn resolve_download_policy_user_context_overrides_global() {
        let allowed = json!({"type": "allowed", "destinationFolder": "/tmp/a"});
        let denied = json!({"type": "denied"});
        assert_eq!(
            resolve_download_policy(Some(&denied), Some(&allowed)),
            EffectiveDownloadPolicy::Denied
        );
        assert_eq!(
            resolve_download_policy(Some(&allowed), Some(&denied)),
            EffectiveDownloadPolicy::Allowed(PathBuf::from("/tmp/a"))
        );
        assert_eq!(
            resolve_download_policy(None, Some(&denied)),
            EffectiveDownloadPolicy::Denied
        );
        assert!(matches!(
            resolve_download_policy(None, None),
            EffectiveDownloadPolicy::Allowed(_)
        ));
    }

    #[test]
    fn write_download_file_writes_and_deduplicates_without_overwriting() {
        let dir = std::env::temp_dir().join(format!(
            "diting-bidi-dl-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let p1 = write_download_file(&dir, "hello.txt", b"first").unwrap();
        let p2 = write_download_file(&dir, "hello.txt", b"second").unwrap();
        assert_ne!(p1, p2);
        assert!(p1.starts_with(&dir));
        assert!(p2.starts_with(&dir));
        assert_eq!(std::fs::read(&p1).unwrap(), b"first");
        assert_eq!(std::fs::read(&p2).unwrap(), b"second");
        assert!(write_download_file(Path::new("/tmp/../etc"), "x.txt", b"x").is_err());
        assert!(write_download_file(Path::new("~/.ssh"), "x.txt", b"x").is_err());
        if !diting::diting_net::client::allow_file_access() {
            assert!(write_download_file(Path::new("/etc"), "x.txt", b"x").is_err());
            #[cfg(unix)]
            {
                let esc_link = dir.join("esc-etc");
                std::os::unix::fs::symlink("/etc", &esc_link).unwrap();
                assert!(write_download_file(&esc_link, "x.txt", b"x").is_err());
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attachment_disposition_detection_is_case_insensitive() {
        let mut h = HashMap::new();
        h.insert(
            "Content-Disposition".to_string(),
            "  Attachment; filename=\"a.txt\"".to_string(),
        );
        assert!(is_attachment_disposition(&h));
        assert_eq!(extract_disposition_filename(&h).as_deref(), Some("a.txt"));
        h.insert(
            "Content-Disposition".to_string(),
            "attachment; filename=bare_name.bin".to_string(),
        );
        assert_eq!(
            extract_disposition_filename(&h).as_deref(),
            Some("bare_name.bin")
        );
        h.insert("Content-Disposition".to_string(), "inline".to_string());
        assert!(!is_attachment_disposition(&h));
        assert_eq!(extract_disposition_filename(&h), None);
    }
}
