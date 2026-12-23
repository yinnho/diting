// 导航与宿主回调：navigate/history 跳转 + binding_called 上抛 — split out of the god file (ratchet, #75).
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use diting_ops::diting_op;
use diting_runtime::state::OpState;

use super::state::StoredSwRegistration;
use super::SharedState;

#[diting_op]
pub(super) fn op_navigate(
    state: &OpState,
    #[string] url: &str,
    #[string] method: &str,
    #[string] body: &str,
) {
    let gs = state.borrow::<SharedState>().clone();
    let mut gs = gs.borrow_mut();
    // Only queue the navigation — do NOT move the realm URL here. The URL is
    // written on commit (init_js → set_url from the page's committed URL).
    // Moving it early let synchronous JS between the assignment and the
    // actual navigation read and write another origin's cookies through
    // document.cookie, whose ops derive the domain from this URL
    // (SOP bypass, obscura #940).
    gs.pending_navigation = Some((url.to_string(), method.to_string(), body.to_string()));
}

/// Queue a session-history jump (history.back/forward/go across a document
/// boundary — obscura#1105). `target` is an absolute index into the page's
/// real session history; the pump (`Page::process_pending_navigation`) moves
/// the cursor and refetches the entry's document.
#[diting_op]
pub(super) fn op_history_jump_to(state: &OpState, target: i32) {
    let gs = state.borrow::<SharedState>().clone();
    let mut gs = gs.borrow_mut();
    gs.pending_history_jump = Some(target);
}

#[diting_op]
pub(super) fn op_bypass_service_worker(state: &OpState) -> bool {
    state
        .borrow::<SharedState>()
        .borrow()
        .bypass_service_worker
        .get()
}

const MAX_SW_REGS: usize = 64;
const MAX_SW_SCRIPT_BYTES: usize = 4 * 1024 * 1024;
const MAX_SW_TOTAL_BYTES: usize = 16 * 1024 * 1024;
const MAX_SW_PARTITIONS: usize = 256;

static SHARED_SW_REGS: LazyLock<Mutex<HashMap<String, Vec<StoredSwRegistration>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn sw_scope_matches_url(scope_url: &str, target_url: &str) -> bool {
    let (Ok(su), Ok(tu)) = (url::Url::parse(scope_url), url::Url::parse(target_url)) else {
        return false;
    };
    su.origin().is_tuple() && su.origin() == tu.origin() && target_url.starts_with(scope_url)
}

/// True iff both `doc_url` and `candidate_url` are HTTP(S) URLs with the exact
/// same tuple origin. Prevents cross-origin ServiceWorker registration
/// poisoning, source disclosure across navigations, and cross-origin removal.
pub(crate) fn sw_origin_matches_doc(doc_url: &str, candidate_url: &str) -> bool {
    let (Ok(du), Ok(cu)) = (url::Url::parse(doc_url), url::Url::parse(candidate_url)) else {
        return false;
    };
    if !matches!(du.scheme(), "http" | "https") || !matches!(cu.scheme(), "http" | "https") {
        return false;
    }
    let d_orig = du.origin();
    d_orig.is_tuple() && d_orig == cu.origin()
}

#[diting_op]
pub(super) fn op_sw_state_flags(state: &OpState) -> i32 {
    let gs = state.borrow::<SharedState>();
    let gs = gs.borrow();
    let doc_url = gs.document.url();
    let bypass = gs.bypass_service_worker.get() as i32;
    let has_regs = (gs
        .sw_registrations
        .borrow()
        .iter()
        .any(|r| sw_origin_matches_doc(&doc_url, &r.scope_url)) as i32)
        << 1;
    bypass | has_regs
}

pub(super) struct SwRegList(Vec<(String, String, String)>);

impl diting_runtime::op_glue::ToV8Object for SwRegList {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, diting_runtime::op_glue::EncodeError> {
        let out = v8::Array::new(scope, self.0.len() as i32);
        for (i, (sc, su, cd)) in self.0.into_iter().enumerate() {
            let tup = v8::Array::new(scope, 3);
            let s0 = v8::String::new(scope, &sc).unwrap_or_else(|| v8::String::empty(scope));
            let s1 = v8::String::new(scope, &su).unwrap_or_else(|| v8::String::empty(scope));
            let s2 = v8::String::new(scope, &cd).unwrap_or_else(|| v8::String::empty(scope));
            tup.set_index(scope, 0, s0.into());
            tup.set_index(scope, 1, s1.into());
            tup.set_index(scope, 2, s2.into());
            out.set_index(scope, i as u32, tup.into());
        }
        Ok(out.into())
    }
}

#[diting_op]
#[object]
pub(super) fn op_sw_list_regs(state: &OpState) -> SwRegList {
    let gs = state.borrow::<SharedState>();
    let gs = gs.borrow();
    let doc_url = gs.document.url();
    let regs = gs.sw_registrations.borrow();
    let tuples: Vec<(String, String, String)> = regs
        .iter()
        .filter(|r| sw_origin_matches_doc(&doc_url, &r.scope_url))
        .map(|r| {
            (
                r.scope_url.clone(),
                r.script_url.clone(),
                r.script_code.clone(),
            )
        })
        .collect();
    SwRegList(tuples)
}

#[diting_op]
pub(super) fn op_sw_store_reg(
    state: &OpState,
    #[string] scope_url: &str,
    #[string] script_url: &str,
    #[string] script_code: &str,
) {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let doc_url = gs.document.url();
    if !sw_origin_matches_doc(&doc_url, scope_url)
        || !sw_origin_matches_doc(&doc_url, script_url)
        || script_code.len() > MAX_SW_SCRIPT_BYTES
    {
        return;
    }
    let mut regs = gs.sw_registrations.borrow_mut();
    let existing_len = regs
        .iter()
        .find(|r| r.scope_url == scope_url)
        .map_or(0, |r| r.script_code.len());
    let total_bytes: usize = regs.iter().map(|r| r.script_code.len()).sum();
    if total_bytes.saturating_sub(existing_len) + script_code.len() > MAX_SW_TOTAL_BYTES {
        return;
    }
    if let Some(existing) = regs.iter_mut().find(|r| r.scope_url == scope_url) {
        existing.script_url = script_url.to_string();
        existing.script_code = script_code.to_string();
    } else if regs.len() < MAX_SW_REGS {
        regs.push(super::state::StoredSwRegistration {
            scope_url: scope_url.to_string(),
            script_url: script_url.to_string(),
            script_code: script_code.to_string(),
        });
    }
    if let Some(part) = gs.storage_partition.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(mut map) = SHARED_SW_REGS.lock() {
            if map.contains_key(part) || map.len() < MAX_SW_PARTITIONS {
                let list = map.entry(part.to_string()).or_default();
                let ex_len = list
                    .iter()
                    .find(|r| r.scope_url == scope_url)
                    .map_or(0, |r| r.script_code.len());
                let tot: usize = list.iter().map(|r| r.script_code.len()).sum();
                if tot.saturating_sub(ex_len) + script_code.len() <= MAX_SW_TOTAL_BYTES {
                    if let Some(ex) = list.iter_mut().find(|r| r.scope_url == scope_url) {
                        ex.script_url = script_url.to_string();
                        ex.script_code = script_code.to_string();
                    } else if list.len() < MAX_SW_REGS {
                        list.push(StoredSwRegistration {
                            scope_url: scope_url.to_string(),
                            script_url: script_url.to_string(),
                            script_code: script_code.to_string(),
                        });
                    }
                }
            }
        }
    }
}

#[diting_op]
pub(super) fn op_sw_remove_reg(state: &OpState, #[string] scope_url: &str) -> bool {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let doc_url = gs.document.url();
    if !sw_origin_matches_doc(&doc_url, scope_url) {
        return false;
    }
    let mut regs = gs.sw_registrations.borrow_mut();
    let before = regs.len();
    regs.retain(|r| r.scope_url != scope_url);
    let mut removed = regs.len() < before;
    if let Some(part) = gs.storage_partition.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(mut map) = SHARED_SW_REGS.lock() {
            if let Some(list) = map.get_mut(part) {
                let b2 = list.len();
                list.retain(|r| r.scope_url != scope_url);
                removed |= list.len() < b2;
            }
        }
    }
    removed
}

#[diting_op]
#[object]
pub(super) fn op_sw_lookup_for_url(state: &OpState, #[string] target_url: &str) -> SwRegList {
    let gs = state.borrow::<SharedState>();
    let gs = gs.borrow();
    let mut best: Option<StoredSwRegistration> = None;
    for r in gs.sw_registrations.borrow().iter() {
        if sw_scope_matches_url(&r.scope_url, target_url)
            && best
                .as_ref()
                .is_none_or(|b| r.scope_url.len() > b.scope_url.len())
        {
            best = Some(r.clone());
        }
    }
    if let Some(part) = gs.storage_partition.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(map) = SHARED_SW_REGS.lock() {
            if let Some(list) = map.get(part) {
                for r in list {
                    if sw_scope_matches_url(&r.scope_url, target_url)
                        && best
                            .as_ref()
                            .is_none_or(|b| r.scope_url.len() > b.scope_url.len())
                    {
                        best = Some(r.clone());
                    }
                }
            }
        }
    }
    let tuples = best
        .into_iter()
        .map(|r| (r.scope_url, r.script_url, r.script_code))
        .collect();
    SwRegList(tuples)
}
