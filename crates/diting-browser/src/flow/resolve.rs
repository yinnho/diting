//! Workflow-directory resolution: `name`-addressed flows on disk and the
//! flow package's bundled recipes. Split from flow/mod.rs at v0.8.0
//! (god-file ratchet); the executor stays in mod.rs.

use serde_json::{Map, Value};
use std::path::PathBuf;

// ---------------------------------------------------------------------------

/// The agent's manual: compiled in, so it reaches every install no matter
/// how the binary got there.
const WORKFLOW_MANUAL: &str = include_str!("../../../../workflow/README.md");

/// Where on-disk `name`-addressed flows live: the app-data directory, so the
/// flows an agent distills survive restarts from any working directory and
/// binary upgrades — drop a directory in to deploy, no rebuild.
/// `DITING_WORKFLOW_DIR` overrides. The bare cwd-relative path is only the
/// fallback for a box with no resolvable home — plus the upgrade bridge:
/// flows distilled before the app-data move sit under `<cwd>/workflow/`, and
/// while the new home holds none and the legacy directory still does,
/// resolution stays there so an upgrade never makes the agent's flows
/// silently vanish (2026-11-05 audit finding 1).
pub fn workflow_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("DITING_WORKFLOW_DIR") {
        return PathBuf::from(dir);
    }
    let Some(data) = crate::config::app_data_dir() else {
        return PathBuf::from("workflow");
    };
    let home = data.join("workflow");
    if prefer_legacy_cwd_workflow(&home, std::path::Path::new("workflow")) {
        static LEGACY_WARNED: std::sync::Once = std::sync::Once::new();
        LEGACY_WARNED.call_once(|| {
            tracing::warn!(
                "workflow dir: legacy ./workflow still in use — move its flows to {} \
                 (or export DITING_WORKFLOW_DIR)",
                home.display()
            );
        });
        return PathBuf::from("workflow");
    }
    home
}

/// True when this call resolved onto the legacy cwd-relative directory
/// (see `workflow_dir`); /doctor turns this into a warning line.
pub fn legacy_cwd_workflow_active() -> bool {
    std::env::var_os("DITING_WORKFLOW_DIR").is_none()
        && crate::config::app_data_dir()
            .map(|d| {
                prefer_legacy_cwd_workflow(&d.join("workflow"), std::path::Path::new("workflow"))
            })
            .unwrap_or(false)
}

/// The bridge fires only while the app-data home is empty of flows and the
/// cwd-relative directory carries at least one — once the flows land in the
/// new home (or the box is fresh), resolution is app-data, no flip-flop.
pub(super) fn prefer_legacy_cwd_workflow(
    home: &std::path::Path,
    cwd_dir: &std::path::Path,
) -> bool {
    !dir_has_flow(home) && dir_has_flow(cwd_dir)
}

fn dir_has_flow(dir: &std::path::Path) -> bool {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten().any(|e| {
                is_workflow_name(&e.file_name().to_string_lossy())
                    && e.path().join("flow.json").is_file()
            })
        })
        .unwrap_or(false)
}

/// Boot-time: make sure the workflow directory exists and carries this
/// binary's manual. Ephemeral instances write nothing to disk.
pub fn provision_workflow_dir() -> std::io::Result<()> {
    if crate::config::ephemeral() {
        return Ok(());
    }
    provision_into(&workflow_dir())
}

/// Only `README.md` is the engine's — every flow in the directory is the
/// agent's and is never touched.
pub(super) fn provision_into(dir: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let manual = dir.join("README.md");
    if std::fs::read_to_string(&manual).ok().as_deref() != Some(WORKFLOW_MANUAL) {
        std::fs::write(&manual, WORKFLOW_MANUAL)?;
    }
    Ok(())
}

/// A workflow name is a single path segment of lowercase/digits/dashes —
/// anything else (dots, slashes, ..) is rejected before it ever reaches the
/// filesystem.
pub fn is_workflow_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Names of flows available to `name=`: every `workflow/<name>/flow.json`
/// under the workflow dir (discovery-by-error: an unknown name in runFlow
/// lists these).
pub fn available_workflows() -> Vec<String> {
    let names: Vec<String> = std::fs::read_dir(workflow_dir())
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join("flow.json").is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| is_workflow_name(n))
        .collect();
    let mut names = names;
    names.sort();
    names
}

const MAX_FLOW_JSON_BYTES: u64 = 4 * 1024 * 1024;
const MAX_RECIPE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_BUNDLED_RECIPES: usize = 64;

/// Read a bounded regular UTF-8 file contained within `root`, rejecting
/// symlinks that escape `root`, non-regular files (FIFOs/devices), and files
/// larger than `max_bytes`.
fn read_contained_bounded_utf8(
    root: &std::path::Path,
    path: &std::path::Path,
    max_bytes: u64,
) -> Result<String, String> {
    use std::io::Read as _;
    let canon_root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
    let canon_path = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    if !canon_path.starts_with(&canon_root) {
        return Err("path escapes workflow directory".into());
    }
    let f = std::fs::File::open(&canon_path).map_err(|e| e.to_string())?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > max_bytes {
        return Err(format!(
            "not a bounded regular file (max {max_bytes} bytes)"
        ));
    }
    let mut buf = Vec::new();
    f.take(max_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() as u64 > max_bytes {
        return Err(format!("file exceeds {max_bytes} bytes"));
    }
    String::from_utf8(buf).map_err(|e| e.to_string())
}

/// Resolve the flow document to run: inline, or by name from the workflow
/// directory.
pub fn resolve_flow_doc(flow: Option<Value>, name: Option<&str>) -> Result<Value, String> {
    if let Some(doc) = flow {
        if doc.get("steps").and_then(|s| s.as_array()).is_some() {
            return Ok(doc);
        }
        return Err("flow document has no steps array".into());
    }
    let Some(name) = name else {
        return Err(
            "pass either \"flow\" (inline document) or \"name\" (server-side workflow/<name>/flow.json)"
                .into(),
        );
    };
    if !is_workflow_name(name) {
        return Err(format!(
            "invalid workflow name {name:?} (lowercase/digits/dashes only)"
        ));
    }
    let wf_root = workflow_dir();
    let path = wf_root.join(name).join("flow.json");
    if let Ok(text) = read_contained_bounded_utf8(&wf_root, &path, MAX_FLOW_JSON_BYTES) {
        let mut doc: Value = serde_json::from_str(&text)
            .map_err(|e| format!("workflow {name:?} is not valid JSON: {e}"))?;
        // Flow-bundled recipes: `recipes/<name>.js` siblings join the run
        // (the preload step resolves them when the builtin registry has no
        // such name). Local disk is the user's own package — reading it is
        // the same trust level as reading flow.json itself.
        let bundled = load_bundled_recipes(&wf_root, &wf_root.join(name).join("recipes"));
        if !bundled.is_empty() {
            if let Some(obj) = doc.as_object_mut() {
                obj.insert("__bundled_recipes".into(), Value::Object(bundled));
            }
        }
        return Ok(doc);
    }
    Err(format!(
        "workflow {name:?} not found at {} (available: {})",
        path.display(),
        available_workflows().join(", ")
    ))
}

/// Read a flow package's `recipes/` directory into the bundled-recipe map
/// (`<file stem> → source`). Missing dir → empty map; non-.js entries are
/// ignored so a stray README doesn't become a recipe.
fn load_bundled_recipes(wf_root: &std::path::Path, dir: &std::path::Path) -> Map<String, Value> {
    let mut map = Map::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return map;
    };
    for entry in entries.flatten() {
        if map.len() >= MAX_BUNDLED_RECIPES {
            break;
        }
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("js") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_workflow_name(stem) {
            continue;
        }
        if let Ok(src) = read_contained_bounded_utf8(wf_root, &path, MAX_RECIPE_BYTES) {
            map.insert(stem.to_string(), Value::String(src));
        }
    }
    map
}
