// 导航与宿主回调：navigate/history 跳转 + binding_called 上抛 — split out of the god file (ratchet, #75).
use diting_ops::diting_op;
use diting_runtime::state::OpState;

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

// Records a binding call from page JS. The CDP layer drains this queue
// after every dispatch and emits one `Runtime.bindingCalled` event per
// entry, that's how puppeteer's `page.exposeFunction` callbacks fire.
#[diting_op]
pub(super) fn op_binding_called(state: &OpState, #[string] name: &str, #[string] payload: &str) {
    let gs = state.borrow::<SharedState>().clone();
    let mut gs = gs.borrow_mut();
    gs.pending_binding_calls
        .push((name.to_string(), payload.to_string()));
    // The CDP layer drains this after every dispatch, but a page can loop
    // calling an exposed binding many times inside one long evaluate — same
    // unbounded-queue shape as js_network_events (obscura #705 class).
    const MAX_PENDING_BINDING_CALLS: usize = 4096;
    if gs.pending_binding_calls.len() > MAX_PENDING_BINDING_CALLS {
        let overflow = gs.pending_binding_calls.len() - MAX_PENDING_BINDING_CALLS;
        gs.pending_binding_calls.drain(0..overflow);
    }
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

#[diting_op]
#[string]
pub(super) fn op_sw_list_regs(state: &OpState) -> String {
    let gs = state.borrow::<SharedState>();
    let gs = gs.borrow();
    let doc_url = gs.document.url();
    let regs = gs.sw_registrations.borrow();
    let tuples: Vec<(&str, &str, &str)> = regs
        .iter()
        .filter(|r| sw_origin_matches_doc(&doc_url, &r.scope_url))
        .map(|r| {
            (
                r.scope_url.as_str(),
                r.script_url.as_str(),
                r.script_code.as_str(),
            )
        })
        .collect();
    serde_json::to_string(&tuples).unwrap_or_else(|_| "[]".to_string())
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
    regs.len() < before
}
