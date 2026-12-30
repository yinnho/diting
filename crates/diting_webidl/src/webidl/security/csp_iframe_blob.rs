//! `blob:` URL creator Policy Container snapshots (CSP3 / HTML §7.5.1) and
//! O(1) iframe CSP policy-presence helpers.
//!
//! Split out of `csp_iframe.rs` to keep both modules comfortably below the
//! 1,500-line production ceiling.

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};

use crate::webidl::core::v8_util::{as_obj, prop_arr, prop_fn, prop_obj};
use v8::Local;

use super::super::fetch_hook::truthy_str;

/// Snapshot of a `blob:` URL creator's Policy Container (CSP3 / HTML §7.5.1).
#[derive(Clone, Debug, Default)]
pub struct BlobCspSnapshot {
    pub csp: String,
    pub csp_ro: String,
    pub meta_policies: Vec<String>,
    pub inherited_meta_policies: Vec<String>,
    pub required_csp: String,
    pub ep: String,
    pub rt: String,
    pub doc_url: String,
}

const MAX_BLOB_CSP_SNAPSHOTS: usize = 512;

static BLOB_CSP_REGISTRY: LazyLock<Mutex<VecDeque<(String, BlobCspSnapshot)>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));

fn normalize_blob_key(url: &str) -> &str {
    url.split('#').next().unwrap_or(url).trim()
}

pub(crate) fn record_blob_csp_snapshot(url: &str, snap: BlobCspSnapshot) {
    let key = normalize_blob_key(url);
    if key.is_empty() {
        return;
    }
    let Ok(mut guard) = BLOB_CSP_REGISTRY.lock() else {
        return;
    };
    guard.retain(|(k, _)| k != key);
    if guard.len() >= MAX_BLOB_CSP_SNAPSHOTS {
        guard.pop_front();
    }
    guard.push_back((key.to_string(), snap));
}

pub fn lookup_blob_csp_snapshot(url: &str) -> Option<BlobCspSnapshot> {
    let key = normalize_blob_key(url);
    if key.is_empty() {
        return None;
    }
    BLOB_CSP_REGISTRY
        .lock()
        .ok()?
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
}

pub(super) fn read_str_arr(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(arr) = prop_arr(scope, obj, key) {
        for i in 0..arr.length() {
            if let Some(s) = arr
                .get_index(scope, i)
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.to_string(scope))
            {
                let t = s.to_rust_string_lossy(scope);
                if !t.trim().is_empty() {
                    out.push(t);
                }
            }
        }
    }
    out
}

#[inline]
pub(super) fn mark_iframe_doc_csp_flag(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    has: bool,
) {
    crate::webidl::core::v8_util::priv_set_bool(scope, doc, b"diting#iframeHasCsp", has);
}

#[inline]
pub(crate) fn iframe_doc_has_csp_fast(
    scope: &mut v8::PinScope<'_, '_>,
    owner_doc: Local<'_, v8::Object>,
) -> Option<bool> {
    crate::webidl::core::v8_util::priv_get(scope, owner_doc, b"diting#iframeHasCsp")
        .filter(|v| v.is_boolean())
        .map(|v| v.boolean_value(scope))
}

pub(crate) fn has_iframe_csp_policies(
    scope: &mut v8::PinScope<'_, '_>,
    iframe_csp: Local<'_, v8::Object>,
) -> bool {
    !truthy_str(scope, iframe_csp, "csp").is_empty()
        || !truthy_str(scope, iframe_csp, "cspRo").is_empty()
        || prop_arr(scope, iframe_csp, "metaPolicies").is_some_and(|a| a.length() > 0)
        || prop_arr(scope, iframe_csp, "inheritedMetaPolicies").is_some_and(|a| a.length() > 0)
}

/// Capture the active creator's Policy Container when `URL.createObjectURL`
/// mints a `blob:` URL so subsequent navigations to that `blob:` URL inherit
/// the creator's CSP (not the target or embedder's CSP).
pub(crate) fn capture_blob_csp_for_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    blob_url: &str,
) {
    let entered_global = scope.get_entered_or_microtask_context().global(scope);
    let entered_win =
        crate::webidl::iframe::iframe_context::win_for_child_global(scope, entered_global);
    let creator_win = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or(entered_win)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
    if let Some(cw) = creator_win.filter(|w| !w.strict_equals(global.into())) {
        let ic = prop_obj(scope, cw, "__diting_iframeCsp").or_else(|| {
            prop_obj(scope, cw, "document").and_then(|d| prop_obj(scope, d, "__diting_iframeCsp"))
        });
        let snap = if let Some(ic) = ic {
            BlobCspSnapshot {
                csp: truthy_str(scope, ic, "csp"),
                csp_ro: truthy_str(scope, ic, "cspRo"),
                meta_policies: read_str_arr(scope, ic, "metaPolicies"),
                inherited_meta_policies: read_str_arr(scope, ic, "inheritedMetaPolicies"),
                required_csp: truthy_str(scope, ic, "requiredCsp"),
                ep: truthy_str(scope, ic, "ep"),
                rt: truthy_str(scope, ic, "rt"),
                doc_url: truthy_str(scope, ic, "docUrl"),
            }
        } else {
            BlobCspSnapshot {
                doc_url: truthy_str(scope, cw, "_url"),
                ..BlobCspSnapshot::default()
            }
        };
        record_blob_csp_snapshot(blob_url, snap);
        return;
    }
    let mut snap = BlobCspSnapshot::default();
    if let Some(ops) = prop_obj(scope, global, "_OPS")
        && let Some(to) = prop_fn(scope, ops, "op_csp_get_serialized")
            .and_then(|f| f.call(scope, ops.into(), &[]))
            .and_then(as_obj)
    {
        snap.csp = truthy_str(scope, to, "csp");
        snap.csp_ro = truthy_str(scope, to, "cspRo");
        snap.ep = truthy_str(scope, to, "ep");
        snap.rt = truthy_str(scope, to, "rt");
    }
    snap.doc_url = prop_obj(scope, global, "location")
        .map(|l| truthy_str(scope, l, "href"))
        .unwrap_or_default();
    record_blob_csp_snapshot(blob_url, snap);
}
