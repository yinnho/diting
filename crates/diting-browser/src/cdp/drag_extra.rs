//! CDP `Input.dispatchDragEvent` implementation: drag session lifecycle,
//! `DataTransfer` protected/readonly/disabled modes, operation mask negotiation,
//! file/directory payload materialization, and native drop default actions.

use std::path::Path;
use std::time::UNIX_EPOCH;

use diting::diting_js::{NativeDragKind, NativeInputOp};
use serde_json::{json, Value};

use super::params::{number, string};
use super::{page_of_mut, Failure, Out, SharedHub};

const MAX_DRAG_FS_DEPTH: usize = 32;
const MAX_DRAG_FS_FILES: usize = 1_024;
const MAX_DRAG_FS_BYTES: usize = 32 * 1024 * 1024;

struct DragFsBudget {
    visited_dirs: std::collections::HashSet<std::path::PathBuf>,
    files: usize,
    bytes: usize,
}

#[cfg(test)]
fn read_fs_entry(path: &Path) -> Option<Value> {
    let mut budget = DragFsBudget {
        visited_dirs: std::collections::HashSet::new(),
        files: 0,
        bytes: 0,
    };
    read_fs_entry_rec(path, 0, &mut budget)
}

/// Validate that a CDP host-filesystem read path (`DOM.setFileInputFiles`,
/// `Input.dispatchDragEvent`) is inside `std::env::temp_dir()` (or optional
/// `DITING_UPLOAD_DIR`) unless `--allow-file-access` / `DITING_ALLOW_FILE_ACCESS`
/// is enabled, and verify it is not a FIFO/device before opening.
pub(super) fn check_host_file_read_allowed(
    path: &Path,
    allow_dir: bool,
) -> Result<std::path::PathBuf, String> {
    let raw_s = path.to_string_lossy();
    if raw_s.contains('\0') {
        return Err("path contains NUL byte".to_string());
    }
    let allow_all = diting::diting_net::client::allow_file_access();
    let allowed_roots: Vec<std::path::PathBuf> = if allow_all {
        Vec::new()
    } else {
        let mut roots = Vec::new();
        let raw_tmp = std::env::temp_dir();
        if let Ok(c) = std::fs::canonicalize(&raw_tmp) {
            roots.push(c);
        }
        roots.push(raw_tmp);
        if let Ok(dir) = std::env::var("DITING_UPLOAD_DIR") {
            if !dir.is_empty() {
                let p = std::path::PathBuf::from(&dir);
                if let Ok(c) = std::fs::canonicalize(&p) {
                    roots.push(c);
                }
                roots.push(p);
            }
        }
        roots
    };
    if !allow_all {
        // Lexically pre-check confinement BEFORE touching `std::fs::metadata`
        // so callers cannot probe arbitrary host path existence outside allowed
        // roots via differing error messages.
        let mut norm = std::path::PathBuf::new();
        for comp in path.components() {
            match comp {
                std::path::Component::ParentDir => {
                    norm.pop();
                }
                std::path::Component::CurDir => {}
                other => norm.push(other.as_os_str()),
            }
        }
        let lex_ok = allowed_roots.iter().any(|r| norm.starts_with(r));
        if !lex_ok {
            return Err(format!(
                "Refusing host file outside temp dir (set DITING_ALLOW_FILE_ACCESS=1 or DITING_UPLOAD_DIR): {raw_s}"
            ));
        }
    }
    let canon =
        std::fs::canonicalize(path).map_err(|e| format!("Failed to resolve {raw_s}: {e}"))?;
    if !allow_all {
        let canon_ok = allowed_roots.iter().any(|r| canon.starts_with(r));
        if !canon_ok {
            return Err(format!(
                "Refusing host file outside temp dir (set DITING_ALLOW_FILE_ACCESS=1 or DITING_UPLOAD_DIR): {raw_s}"
            ));
        }
    }
    let meta = std::fs::metadata(&canon).map_err(|e| format!("Failed to stat {raw_s}: {e}"))?;
    if !meta.is_file() && !(allow_dir && meta.is_dir()) {
        return Err(format!("Path is not a regular file: {raw_s}"));
    }
    Ok(canon)
}

fn read_fs_entry_rec(path: &Path, depth: usize, budget: &mut DragFsBudget) -> Option<Value> {
    use base64::Engine as _;
    if depth >= MAX_DRAG_FS_DEPTH {
        return None;
    }
    let canon_entry = check_host_file_read_allowed(path, true).ok()?;
    let meta = std::fs::metadata(&canon_entry).ok()?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    if meta.is_dir() {
        if !budget.visited_dirs.insert(canon_entry.clone()) {
            return None;
        }
        let mut entries: Vec<_> = std::fs::read_dir(&canon_entry)
            .ok()?
            .filter_map(|e| e.ok())
            .collect();
        entries.sort_by_key(|e| e.file_name());
        let mut children = Vec::new();
        for entry in entries {
            if budget.files >= MAX_DRAG_FS_FILES || budget.bytes >= MAX_DRAG_FS_BYTES {
                break;
            }
            if let Some(child_v) = read_fs_entry_rec(&entry.path(), depth + 1, budget) {
                children.push(child_v);
            }
        }
        budget.visited_dirs.remove(&canon_entry);
        Some(json!({
            "isDirectory": true,
            "name": name,
            "children": children,
        }))
    } else if meta.is_file() {
        use std::io::Read as _;
        if budget.files >= MAX_DRAG_FS_FILES {
            return None;
        }
        let file_len = usize::try_from(meta.len()).ok()?;
        let remaining = MAX_DRAG_FS_BYTES.checked_sub(budget.bytes)?;
        if file_len > remaining {
            return None;
        }
        let file = std::fs::File::open(&canon_entry).ok()?;
        let fd_meta = file.metadata().ok()?;
        if !fd_meta.is_file() {
            return None;
        }
        let fd_len = usize::try_from(fd_meta.len()).ok()?;
        if fd_len > remaining {
            return None;
        }
        let mut bytes = Vec::with_capacity(fd_len.min(65_536));
        file.take(remaining.saturating_add(1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > remaining {
            return None;
        }
        budget.files += 1;
        budget.bytes = budget.bytes.saturating_add(bytes.len());
        let last_modified = fd_meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as f64);
        let mut obj = json!({
            "isDirectory": false,
            "name": name,
            "mimeType": diting::mime::from_path(&canon_entry),
            "b64": base64::engine::general_purpose::STANDARD.encode(&bytes),
        });
        if let Some(lm) = last_modified {
            obj["lastModified"] = json!(lm);
        }
        Some(obj)
    } else {
        None
    }
}

const MAX_DRAG_ITEMS: usize = 256;
const MAX_DRAG_FILES: usize = 256;
const MAX_DRAG_DIRS: usize = 64;

fn build_payload_json(data: &Value) -> Value {
    let mut items_out = Vec::new();
    if let Some(items) = data.get("items").and_then(Value::as_array) {
        for it in items.iter().take(MAX_DRAG_ITEMS) {
            let mime = it
                .get("mimeType")
                .or_else(|| it.get("mime_type"))
                .and_then(Value::as_str);
            if let Some(mt) = mime {
                let d = it.get("data").and_then(Value::as_str).unwrap_or("");
                items_out.push(json!({ "mimeType": mt, "data": d }));
            }
        }
    }

    let mut files_out = Vec::new();
    let mut fs_budget = DragFsBudget {
        visited_dirs: std::collections::HashSet::new(),
        files: 0,
        bytes: 0,
    };
    if let Some(files) = data.get("files").and_then(Value::as_array) {
        for f in files.iter().take(MAX_DRAG_FILES) {
            if let Some(path_str) = f.as_str() {
                if let Some(entry) = read_fs_entry_rec(Path::new(path_str), 0, &mut fs_budget) {
                    files_out.push(entry);
                }
            } else if f.is_object() {
                let name = f.get("name").and_then(Value::as_str).unwrap_or("");
                let mime = f
                    .get("mimeType")
                    .or_else(|| f.get("mime_type"))
                    .or_else(|| f.get("type"))
                    .and_then(Value::as_str)
                    .unwrap_or("application/octet-stream");
                let text = f
                    .get("text")
                    .or_else(|| f.get("data"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let lm = f
                    .get("lastModified")
                    .or_else(|| f.get("last_modified"))
                    .and_then(Value::as_f64);
                let mut obj = json!({
                    "isDirectory": false,
                    "name": name,
                    "mimeType": mime,
                    "text": text,
                });
                if let Some(v) = lm {
                    obj["lastModified"] = json!(v);
                }
                files_out.push(obj);
            }
        }
    }

    let dirs_out: Vec<Value> = data
        .get("directories")
        .and_then(Value::as_array)
        .map(|a| a.iter().take(MAX_DRAG_DIRS).cloned().collect())
        .unwrap_or_default();

    let mask = data
        .get("dragOperationsMask")
        .or_else(|| data.get("drag_operations_mask"))
        .and_then(Value::as_u64)
        .unwrap_or(1);

    json!({
        "items": items_out,
        "files": files_out,
        "directories": dirs_out,
        "dragOperationsMask": mask,
    })
}

pub(super) async fn handle_drag(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let kind_str = string(params, "type")?;
    let drag_kind = match kind_str {
        "dragEnter" | "dragenter" => NativeDragKind::DragEnter,
        "dragOver" | "dragover" => NativeDragKind::DragOver,
        "drop" => NativeDragKind::Drop,
        "dragCancel" | "dragcancel" => NativeDragKind::DragCancel,
        other => {
            return Err(Failure::Invalid(format!(
                "Invalid drag event type: {other}"
            )))
        }
    };
    let x = number(params, "x").unwrap_or(0.0);
    let y = number(params, "y").unwrap_or(0.0);
    let modifiers = params.get("modifiers").and_then(Value::as_i64).unwrap_or(0);
    let empty_obj = json!({});
    let data = match params.get("data") {
        Some(v) if v.is_object() => v,
        None if drag_kind == NativeDragKind::DragCancel => &empty_obj,
        _ => return Err(Failure::Invalid("data must be an object".to_string())),
    };
    let (engine, ignore) = {
        let mut guard = hub.lock().await;
        let page = page_of_mut(&mut guard, session)?;
        (page.engine_session.clone(), page.ignore_input_events)
    };
    let mut out = Out::default();
    if !ignore {
        let data_owned = data.clone();
        let payload = tokio::task::spawn_blocking(move || build_payload_json(&data_owned))
            .await
            .map_err(|e| Failure::from(format!("drag payload worker failed: {e}")))?;
        super::runtime::dispatch_input_and_flush(
            &hub,
            session,
            &engine,
            NativeInputOp::Drag {
                kind: drag_kind,
                x,
                y,
                modifiers,
                payload,
            },
            &mut out,
        )
        .await?;
    }
    out.frames.push(super::ok(id, Some(session), json!({})));
    Ok(out)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn read_fs_entry_rejects_non_regular_device_files() {
        // /dev/zero has meta.len() == 0 and is_dir() == false; reading it
        // without checking meta.is_file() + Read::take hangs until OOM.
        assert!(read_fs_entry(Path::new("/dev/zero")).is_none());
    }

    #[test]
    fn round58_drag_payload_caps_items_files_dirs_and_shares_fs_budget() {
        let items: Vec<Value> = (0..300)
            .map(|i| json!({ "mimeType": "text/plain", "data": format!("d{i}") }))
            .collect();
        let dirs: Vec<Value> = (0..100)
            .map(|i| json!({ "name": format!("dir{i}") }))
            .collect();
        let payload = build_payload_json(&json!({ "items": items, "directories": dirs }));
        assert_eq!(payload["items"].as_array().unwrap().len(), MAX_DRAG_ITEMS);
        assert_eq!(
            payload["directories"].as_array().unwrap().len(),
            MAX_DRAG_DIRS
        );

        // Shared fs budget across multiple file entries: 20 copies of a 2 MiB file
        // must stop at the shared 32 MiB budget (<= 16 files), never 32 MiB * 20.
        let tmp =
            std::env::temp_dir().join(format!("diting_drag_budget_r58_{}.bin", std::process::id()));
        let chunk = vec![b'A'; 2 * 1024 * 1024];
        std::fs::write(&tmp, &chunk).expect("write temp drag file");
        let paths: Vec<Value> = (0..20)
            .map(|_| Value::String(tmp.to_string_lossy().into_owned()))
            .collect();
        let fp = build_payload_json(&json!({ "files": paths }));
        let _ = std::fs::remove_file(&tmp);
        let got = fp["files"].as_array().unwrap().len();
        assert!(
            got <= 16 && got > 0,
            "shared 32 MiB budget should allow at most 16x 2MiB files, got {got}"
        );
    }
}
