//! CDP `Input.dispatchDragEvent` implementation: drag session lifecycle,
//! `DataTransfer` protected/readonly/disabled modes, operation mask negotiation,
//! file/directory payload materialization, and native drop default actions.

use std::path::Path;
use std::time::UNIX_EPOCH;

use serde_json::{json, Value};

use super::input_extra::helpers::INPUT_HELPERS;
use super::params::{number, string};
use super::{ack, page_of_mut, Failure, Out, SharedHub};
use crate::session::{send_command, SessionCommand};

const CDP_DRAG_HELPERS: &str = r#"
(function() {
  if (globalThis.__diting_cdpDragV2) return;

  function maskToEffectAllowed(mask) {
    var m = Number(mask) >>> 0;
    var c = (m & 1) !== 0;
    var l = (m & 2) !== 0;
    var mv = (m & 16) !== 0;
    if (c && l && mv) return 'all';
    if (c && l) return 'copyLink';
    if (c && mv) return 'copyMove';
    if (l && mv) return 'linkMove';
    if (c) return 'copy';
    if (l) return 'link';
    if (mv) return 'move';
    return 'none';
  }

  function initialDropEffect(mask) {
    var ea = maskToEffectAllowed(mask);
    if (ea === 'none') return 'none';
    if (ea === 'link') return 'link';
    if (ea === 'move' || ea === 'copyMove' || ea === 'linkMove') return 'move';
    return 'copy';
  }

  function isOpAllowed(mask, op) {
    var m = Number(mask) >>> 0;
    if (op === 'copy') return (m & 1) !== 0;
    if (op === 'link') return (m & 2) !== 0;
    if (op === 'move') return (m & 16) !== 0;
    return false;
  }

  function decodeBase64ToUint8(b64) {
    if (!b64) return new Uint8Array(0);
    var bin = atob(b64);
    var out = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }

  function materializeFile(fspec) {
    var bytes = typeof fspec.b64 === 'string'
      ? decodeBase64ToUint8(fspec.b64)
      : String(fspec.text != null ? fspec.text : (fspec.data != null ? fspec.data : ''));
    var opts = { type: String(fspec.mimeType || fspec.type || '') };
    if (typeof fspec.lastModified === 'number' && isFinite(fspec.lastModified)) {
      opts.lastModified = fspec.lastModified;
    }
    return new File([bytes], String(fspec.name || ''), opts);
  }

  function convertDirSpec(dspec, parentPath, depth) {
    var d = depth || 0;
    var name = String((dspec && dspec.name) || '');
    var fullPath = parentPath ? (parentPath + '/' + name) : ('/' + name);
    var children = [];
    if (d >= 32 || !dspec || typeof dspec !== 'object') {
      return { isDirectory: true, name: name, fullPath: fullPath, children: children };
    }
    var files = dspec.files || [];
    for (var i = 0; i < files.length; i++) {
      var f = files[i];
      var fileObj = materializeFile(f);
      children.push({
        isDirectory: false,
        name: fileObj.name,
        fullPath: fullPath + '/' + fileObj.name,
        file: fileObj
      });
    }
    var dirs = dspec.directories || [];
    for (var j = 0; j < dirs.length; j++) {
      children.push(convertDirSpec(dirs[j], fullPath, d + 1));
    }
    var rawChildren = dspec.children || [];
    for (var k = 0; k < rawChildren.length; k++) {
      var ch = rawChildren[k];
      if (ch && ch.isDirectory) {
        children.push(convertDirSpec(ch, fullPath, d + 1));
      } else {
        var fObj = materializeFile(ch);
        children.push({
          isDirectory: false,
          name: fObj.name,
          fullPath: fullPath + '/' + fObj.name,
          file: fObj
        });
      }
    }
    return { isDirectory: true, name: name, fullPath: fullPath, children: children };
  }

  function normalizeMime(raw) {
    var l = String(raw || '').toLowerCase();
    if (l === 'text') return 'text/plain';
    if (l === 'url') return 'text/uri-list';
    return l;
  }

  function buildDataTransfer(payload, mode, dropEffect, effectAllowed) {
    var dt = new DataTransfer();
    dt._dtMode = 'readwrite';
    var items = (payload && payload.items) || [];
    for (var i = 0; i < items.length; i++) {
      var it = items[i];
      if (!it || !it.mimeType) continue;
      dt._dtItems.push({
        kind: 'string',
        type: normalizeMime(it.mimeType),
        data: String(it.data != null ? it.data : '')
      });
    }
    var files = (payload && payload.files) || [];
    for (var f = 0; f < files.length; f++) {
      var fspec = files[f];
      if (!fspec) continue;
      if (fspec.isDirectory) {
        dt._dtItems.push({
          kind: 'file',
          type: '',
          isDirectory: true,
          dirSpec: convertDirSpec(fspec, '')
        });
      } else {
        var fileObj = materializeFile(fspec);
        dt._dtItems.push({
          kind: 'file',
          type: fileObj.type || '',
          file: fileObj
        });
      }
    }
    var dirs = (payload && payload.directories) || [];
    for (var d = 0; d < dirs.length; d++) {
      if (!dirs[d]) continue;
      dt._dtItems.push({
        kind: 'file',
        type: '',
        isDirectory: true,
        dirSpec: convertDirSpec(dirs[d], '')
      });
    }
    dt._effectAllowed = effectAllowed;
    dt._dropEffect = dropEffect;
    dt._dtMode = mode;
    return dt;
  }

  function makeDragEvent(type, x, y, modifiers, dt, cancelable) {
    var m = Number(modifiers) | 0;
    var ev = new DragEvent(type, {
      bubbles: true,
      cancelable: cancelable,
      composed: true,
      clientX: x,
      clientY: y,
      altKey: (m & 1) !== 0,
      ctrlKey: (m & 2) !== 0,
      metaKey: (m & 4) !== 0,
      shiftKey: (m & 8) !== 0,
      dataTransfer: dt
    });
    return (globalThis.__diting_cdp && globalThis.__diting_cdp.markTrusted) ? globalThis.__diting_cdp.markTrusted(ev) : ev;
  }

  function getContentEditableHost(el) {
    var cur = el;
    var host = null;
    while (cur && cur.nodeType === 1) {
      if (cur.hasAttribute && cur.hasAttribute('contenteditable')) {
        var val = String(cur.getAttribute('contenteditable') || '').toLowerCase();
        if (val === 'false') return null;
        if (val === '' || val === 'true' || val === 'plaintext-only') {
          host = cur;
        }
      }
      cur = cur.parentNode;
    }
    return host;
  }

  function isTextControl(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.disabled || el.readOnly) return false;
    var tag = (el.tagName || '').toUpperCase();
    if (tag === 'TEXTAREA') return true;
    if (tag === 'INPUT') {
      var t = String(el.type || 'text').toLowerCase();
      return t === 'text' || t === 'search' || t === 'url' || t === 'tel' || t === 'email' || t === 'password';
    }
    return false;
  }

  function isFileInput(el) {
    if (!el || el.nodeType !== 1) return false;
    if (el.disabled) return false;
    return (el.tagName || '').toUpperCase() === 'INPUT' && String(el.type || '').toLowerCase() === 'file';
  }

  function payloadHasString(payload) {
    var items = (payload && payload.items) || [];
    for (var i = 0; i < items.length; i++) {
      var mt = normalizeMime(items[i] && items[i].mimeType);
      if (mt === 'text/plain' || mt === 'text/html') return true;
    }
    return false;
  }

  function payloadRealFileCount(payload) {
    var files = (payload && payload.files) || [];
    var n = 0;
    for (var i = 0; i < files.length; i++) {
      if (files[i] && !files[i].isDirectory) n++;
    }
    return n;
  }

  function disableSession(sess) {
    if (!sess) return;
    for (var i = 0; i < sess.views.length; i++) {
      try { sess.views[i]._dtMode = 'disabled'; } catch (_) {}
    }
    sess.active = false;
    sess.currentTarget = null;
    sess.views = [];
  }

  function runContentEditableDrop(host, plainText, htmlText) {
    var bi;
    try {
      bi = new InputEvent('beforeinput', {
        bubbles: true, cancelable: true, composed: true,
        inputType: 'insertFromDrop', data: htmlText ? null : plainText
      });
    } catch (_) {
      bi = new Event('beforeinput', { bubbles: true, cancelable: true, composed: true });
    }
    if (globalThis.__diting_cdp && globalThis.__diting_cdp.markTrusted) globalThis.__diting_cdp.markTrusted(bi);
    if (!host.dispatchEvent(bi)) return;

    var sel = typeof getSelection === 'function' ? getSelection() : null;
    var range = null;
    if (sel && sel.rangeCount > 0) {
      range = sel.getRangeAt(0);
    } else {
      range = document.createRange();
      range.selectNodeContents(host);
      range.collapse(false);
    }

    if (htmlText) {
      range.deleteContents();
      var holder = document.createElement('div');
      holder.innerHTML = htmlText;
      var nodes = [];
      while (holder.firstChild) nodes.push(holder.removeChild(holder.firstChild));
      var lastNode = null;
      if (nodes.length > 0) {
        var frag = document.createDocumentFragment();
        for (var i = 0; i < nodes.length; i++) frag.appendChild(nodes[i]);
        lastNode = nodes[nodes.length - 1];
        range.insertNode(frag);
      }
      if (sel && lastNode && lastNode.parentNode) {
        var parent = lastNode.parentNode;
        var idx = Array.prototype.indexOf.call(parent.childNodes, lastNode) + 1;
        var nr = document.createRange();
        nr.setStart(parent, idx);
        nr.collapse(true);
        sel.removeAllRanges();
        sel.addRange(nr);
      }
    } else {
      var sameText = range.startContainer === range.endContainer && range.startContainer.nodeType === 3;
      if (sameText) {
        var tn = range.startContainer;
        var so = range.startOffset;
        var eo = range.endOffset;
        var cur = tn.data || '';
        tn.data = cur.slice(0, so) + plainText + cur.slice(eo);
        var caret = so + plainText.length;
        if (sel) {
          var r1 = document.createRange();
          r1.setStart(tn, caret);
          r1.collapse(true);
          sel.removeAllRanges();
          sel.addRange(r1);
        }
      } else {
        range.deleteContents();
        var newText = document.createTextNode(plainText);
        range.insertNode(newText);
        if (sel) {
          var r2 = document.createRange();
          r2.setStart(newText, plainText.length);
          r2.collapse(true);
          sel.removeAllRanges();
          sel.addRange(r2);
        }
      }
    }

    var inp;
    try {
      inp = new InputEvent('input', {
        bubbles: true, cancelable: false, composed: true,
        inputType: 'insertFromDrop', data: htmlText ? null : plainText
      });
    } catch (_) {
      inp = new Event('input', { bubbles: true, cancelable: false, composed: true });
    }
    if (globalThis.__diting_cdp && globalThis.__diting_cdp.markTrusted) globalThis.__diting_cdp.markTrusted(inp);
    host.dispatchEvent(inp);
  }

  globalThis.__diting_cdpDragV2 = function(kind, x, y, modifiers, payload) {
    if (!globalThis.__diting_dragSession) {
      globalThis.__diting_dragSession = { active: false, currentTarget: null, views: [] };
    }
    var sess = globalThis.__diting_dragSession;
    function pushView(dt) {
      sess.views.push(dt);
      while (sess.views.length > 64) {
        var old = sess.views.shift();
        if (old) old._dtMode = 'disabled';
      }
    }
    var mask = (payload && typeof payload.dragOperationsMask === 'number') ? payload.dragOperationsMask : 1;
    var ea = maskToEffectAllowed(mask);
    var initDe = initialDropEffect(mask);

    if (kind === 'dragCancel') {
      if (sess.active) {
        var leaveTarget = sess.currentTarget;
        if (leaveTarget) {
          var leaveDt = buildDataTransfer(payload, 'protected', 'none', ea);
          pushView(leaveDt);
          leaveTarget.dispatchEvent(makeDragEvent('dragleave', x, y, modifiers, leaveDt, false));
        }
        disableSession(sess);
      }
      return;
    }

    var hit = (globalThis.__diting_cdp && globalThis.__diting_cdp.hitTarget) ? globalThis.__diting_cdp.hitTarget(x, y) : null;
    var target = (hit && hit.el) || document.body || document.documentElement;
    if (!target) return;
    var ex = hit ? hit.x : x;
    var ey = hit ? hit.y : y;

    if (kind === 'dragenter') {
      if (sess.active) disableSession(sess);
      sess.active = true;
      sess.currentTarget = target;
      sess.views = [];
      var enterDt = buildDataTransfer(payload, 'protected', initDe, ea);
      pushView(enterDt);
      target.dispatchEvent(makeDragEvent('dragenter', ex, ey, modifiers, enterDt, true));
      return;
    }

    if (kind === 'dragover') {
      if (!sess.active) return;
      sess.currentTarget = target;
      var overDt = buildDataTransfer(payload, 'protected', initDe, ea);
      pushView(overDt);
      target.dispatchEvent(makeDragEvent('dragover', ex, ey, modifiers, overDt, true));
      return;
    }

    if (kind === 'drop') {
      if (!sess.active) return;
      sess.currentTarget = target;

      // Always negotiate dragover before deciding whether drop is accepted.
      var negDt = buildDataTransfer(payload, 'protected', initDe, ea);
      pushView(negDt);
      var negEv = makeDragEvent('dragover', ex, ey, modifiers, negDt, true);
      target.dispatchEvent(negEv);

      var accepted = false;
      var finalDe = 'none';
      if (negEv.defaultPrevented) {
        if (isOpAllowed(mask, negDt.dropEffect)) {
          accepted = true;
          finalDe = negDt.dropEffect;
        }
      } else {
        if (isFileInput(target)) {
          var fc = payloadRealFileCount(payload);
          if (fc > 0 && (fc === 1 || !!target.multiple) && isOpAllowed(mask, 'copy')) {
            accepted = true;
            finalDe = 'copy';
          }
        } else if (isTextControl(target)) {
          if (payloadHasString(payload) && isOpAllowed(mask, 'copy')) {
            accepted = true;
            finalDe = 'copy';
          }
        } else {
          var ceHost = getContentEditableHost(target);
          if (ceHost && payloadHasString(payload) && isOpAllowed(mask, 'copy')) {
            accepted = true;
            finalDe = 'copy';
          }
        }
      }

      if (!accepted) {
        disableSession(sess);
        return;
      }

      var dropDt = buildDataTransfer(payload, 'readonly', finalDe, ea);
      sess.views.push(dropDt);
      var dropEv = makeDragEvent('drop', ex, ey, modifiers, dropDt, true);
      target.dispatchEvent(dropEv);

      if (!dropEv.defaultPrevented) {
        if (isFileInput(target)) {
          var droppedFiles = dropDt.files;
          if (droppedFiles && droppedFiles.length > 0 && (droppedFiles.length === 1 || !!target.multiple)) {
            target.files = droppedFiles;
            var ie = new Event('input', { bubbles: true, composed: true });
            var ce = new Event('change', { bubbles: true });
            if (globalThis.__diting_cdp && globalThis.__diting_cdp.markTrusted) {
              globalThis.__diting_cdp.markTrusted(ie);
              globalThis.__diting_cdp.markTrusted(ce);
            }
            target.dispatchEvent(ie);
            target.dispatchEvent(ce);
          }
        } else if (isTextControl(target)) {
          var txt = dropDt.getData('text/plain');
          var v = String(target.value || '');
          var ss = typeof target.selectionStart === 'number' ? target.selectionStart : v.length;
          var se = typeof target.selectionEnd === 'number' ? target.selectionEnd : ss;
          target.value = v.slice(0, ss) + txt + v.slice(se);
          var pos = ss + txt.length;
          if (typeof target.setSelectionRange === 'function') {
            try { target.setSelectionRange(pos, pos); } catch (_) {}
          }
          var tie = new Event('input', { bubbles: true, composed: true });
          if (globalThis.__diting_cdp && globalThis.__diting_cdp.markTrusted) globalThis.__diting_cdp.markTrusted(tie);
          target.dispatchEvent(tie);
        } else {
          var ceHost2 = getContentEditableHost(target);
          if (ceHost2) {
            var plain2 = dropDt.getData('text/plain');
            var html2 = dropDt.getData('text/html');
            runContentEditableDrop(ceHost2, plain2, html2);
          }
        }
      }

      disableSession(sess);
    }
  };
})();
"#;

fn infer_mime_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("txt") => "text/plain",
        Some("html" | "htm") => "text/html",
        Some("json") => "application/json",
        Some("js" | "mjs") => "text/javascript",
        Some("css") => "text/css",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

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
            "mimeType": infer_mime_type(&canon_entry),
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
    let kind = string(params, "type")?;
    let norm_kind = match kind {
        "dragEnter" | "dragenter" => "dragenter",
        "dragOver" | "dragover" => "dragover",
        "drop" => "drop",
        "dragCancel" | "dragcancel" => "dragCancel",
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
        None if norm_kind == "dragCancel" => &empty_obj,
        _ => return Err(Failure::Invalid("data must be an object".to_string())),
    };
    let (engine, ignore) = {
        let mut guard = hub.lock().await;
        let page = page_of_mut(&mut guard, session)?;
        (page.engine_session.clone(), page.ignore_input_events)
    };
    if !ignore {
        let data_owned = data.clone();
        let payload = tokio::task::spawn_blocking(move || build_payload_json(&data_owned))
            .await
            .map_err(|e| Failure::from(format!("drag payload worker failed: {e}")))?;
        let payload_lit = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
        let kind_lit = serde_json::to_string(norm_kind).unwrap_or_else(|_| "\"drop\"".into());
        let script = format!(
            "{INPUT_HELPERS}\n{CDP_DRAG_HELPERS}\nglobalThis.__diting_cdpDragV2({kind_lit}, {x}, {y}, {modifiers}, {payload_lit});"
        );
        let _ = send_command(&engine, |reply| SessionCommand::EvalRemote {
            script,
            await_promise: false,
            return_by_value: false,
            timeout_ms: None,
            reply,
        })
        .await;
    }
    Ok(ack(id, session))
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
