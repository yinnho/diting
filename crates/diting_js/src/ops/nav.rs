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

struct SwPartitionCache {
    entries: HashMap<String, Vec<StoredSwRegistration>>,
    order: std::collections::VecDeque<String>,
}

impl SwPartitionCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            order: std::collections::VecDeque::new(),
        }
    }

    fn touch(&mut self, part: &str) {
        if let Some(pos) = self.order.iter().position(|k| k == part) {
            self.order.remove(pos);
        }
        self.order.push_back(part.to_string());
    }

    fn ensure_capacity_for(&mut self, part: &str) {
        if self.entries.contains_key(part) {
            self.touch(part);
            return;
        }
        while self.entries.len() >= MAX_SW_PARTITIONS {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
        self.order.push_back(part.to_string());
    }

    fn remove_partition(&mut self, part: &str) {
        self.entries.remove(part);
        if let Some(pos) = self.order.iter().position(|k| k == part) {
            self.order.remove(pos);
        }
    }
}

static SHARED_SW_REGS: LazyLock<Mutex<SwPartitionCache>> =
    LazyLock::new(|| Mutex::new(SwPartitionCache::new()));

/// Remove any cached ServiceWorker registrations for `partition` (e.g. on
/// account deletion or ephemeral session cleanup).
pub fn clear_sw_partition(partition: &str) {
    if partition.is_empty() {
        return;
    }
    let mut cache = SHARED_SW_REGS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.remove_partition(partition);
}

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

pub(super) struct SwRegList(Vec<(String, String, String, [String; 5])>);

impl diting_runtime::op_glue::ToV8Object for SwRegList {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, diting_runtime::op_glue::EncodeError> {
        let out = v8::Array::new(scope, self.0.len() as i32);
        for (i, (sc, su, cd, hdrs)) in self.0.into_iter().enumerate() {
            let tup = v8::Array::new(scope, 4);
            let s0 = v8::String::new(scope, &sc).unwrap_or_else(|| v8::String::empty(scope));
            let s1 = v8::String::new(scope, &su).unwrap_or_else(|| v8::String::empty(scope));
            let s2 = v8::String::new(scope, &cd).unwrap_or_else(|| v8::String::empty(scope));
            let h_arr = v8::Array::new(scope, 5);
            for (hi, hv) in hdrs.into_iter().enumerate() {
                let sv = v8::String::new(scope, &hv).unwrap_or_else(|| v8::String::empty(scope));
                h_arr.set_index(scope, hi as u32, sv.into());
            }
            tup.set_index(scope, 0, s0.into());
            tup.set_index(scope, 1, s1.into());
            tup.set_index(scope, 2, s2.into());
            tup.set_index(scope, 3, h_arr.into());
            out.set_index(scope, i as u32, tup.into());
        }
        Ok(out.into())
    }
}

fn stored_sw_to_tuple(r: &StoredSwRegistration) -> (String, String, String, [String; 5]) {
    (
        r.scope_url.clone(),
        r.script_url.clone(),
        r.script_code.clone(),
        [
            r.resp_csp.clone(),
            r.resp_csp_ro.clone(),
            r.resp_reporting_endpoints.clone(),
            r.resp_report_to.clone(),
            r.resp_referrer_policy.clone(),
        ],
    )
}

#[diting_op]
#[object]
pub(super) fn op_sw_list_regs(state: &OpState) -> SwRegList {
    let gs = state.borrow::<SharedState>();
    let gs = gs.borrow();
    let doc_url = gs.document.url();
    let regs = gs.sw_registrations.borrow();
    let tuples = regs
        .iter()
        .filter(|r| sw_origin_matches_doc(&doc_url, &r.scope_url))
        .map(stored_sw_to_tuple)
        .collect();
    SwRegList(tuples)
}

const MAX_SW_HEADER_BYTES: usize = 16 * 1024;

fn parse_sw_resp_headers_json(raw: &str) -> [String; 5] {
    if raw.is_empty() || raw.len() > MAX_SW_HEADER_BYTES * 6 {
        return Default::default();
    }
    let mut parsed: [String; 5] = serde_json::from_str(raw).unwrap_or_default();
    for s in &mut parsed {
        if s.len() > MAX_SW_HEADER_BYTES {
            let cut = s.floor_char_boundary(MAX_SW_HEADER_BYTES);
            s.truncate(cut);
        }
    }
    parsed
}

#[diting_op]
pub(super) fn op_sw_store_reg(
    state: &OpState,
    #[string] scope_url: &str,
    #[string] script_url: &str,
    #[string] script_code: &str,
    #[string] resp_headers_json: &str,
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
    let [resp_csp, resp_csp_ro, resp_reporting_endpoints, resp_report_to, resp_referrer_policy] =
        parse_sw_resp_headers_json(resp_headers_json);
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
        existing.resp_csp = resp_csp.clone();
        existing.resp_csp_ro = resp_csp_ro.clone();
        existing.resp_reporting_endpoints = resp_reporting_endpoints.clone();
        existing.resp_report_to = resp_report_to.clone();
        existing.resp_referrer_policy = resp_referrer_policy.clone();
    } else if regs.len() < MAX_SW_REGS {
        regs.push(super::state::StoredSwRegistration {
            scope_url: scope_url.to_string(),
            script_url: script_url.to_string(),
            script_code: script_code.to_string(),
            resp_csp: resp_csp.clone(),
            resp_csp_ro: resp_csp_ro.clone(),
            resp_reporting_endpoints: resp_reporting_endpoints.clone(),
            resp_report_to: resp_report_to.clone(),
            resp_referrer_policy: resp_referrer_policy.clone(),
        });
    }
    if let Some(part) = gs.storage_partition.as_deref().filter(|s| !s.is_empty()) {
        let mut cache = SHARED_SW_REGS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.ensure_capacity_for(part);
        let list = cache.entries.entry(part.to_string()).or_default();
        let ex_len = list
            .iter()
            .find(|r| r.scope_url == scope_url)
            .map_or(0, |r| r.script_code.len());
        let tot: usize = list.iter().map(|r| r.script_code.len()).sum();
        if tot.saturating_sub(ex_len) + script_code.len() <= MAX_SW_TOTAL_BYTES {
            if let Some(ex) = list.iter_mut().find(|r| r.scope_url == scope_url) {
                ex.script_url = script_url.to_string();
                ex.script_code = script_code.to_string();
                ex.resp_csp = resp_csp;
                ex.resp_csp_ro = resp_csp_ro;
                ex.resp_reporting_endpoints = resp_reporting_endpoints;
                ex.resp_report_to = resp_report_to;
                ex.resp_referrer_policy = resp_referrer_policy;
            } else if list.len() < MAX_SW_REGS {
                list.push(StoredSwRegistration {
                    scope_url: scope_url.to_string(),
                    script_url: script_url.to_string(),
                    script_code: script_code.to_string(),
                    resp_csp,
                    resp_csp_ro,
                    resp_reporting_endpoints,
                    resp_report_to,
                    resp_referrer_policy,
                });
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
        let mut cache = SHARED_SW_REGS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let empty_after = if let Some(list) = cache.entries.get_mut(part) {
            let b2 = list.len();
            list.retain(|r| r.scope_url != scope_url);
            removed |= list.len() < b2;
            list.is_empty()
        } else {
            false
        };
        if empty_after {
            cache.remove_partition(part);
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
            if let Some(list) = map.entries.get(part) {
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
    let tuples = best.iter().map(stored_sw_to_tuple).collect();
    SwRegList(tuples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_r_p1_14_sw_partition_cache_evicts_lru_and_removes_partition() {
        let mut cache = SwPartitionCache::new();
        for i in 0..(MAX_SW_PARTITIONS + 4) {
            let key = format!("part_{i}");
            cache.ensure_capacity_for(&key);
            cache.entries.insert(
                key,
                vec![StoredSwRegistration {
                    scope_url: "https://example.test/".to_string(),
                    script_url: "https://example.test/sw.js".to_string(),
                    script_code: "self.x = 1;".to_string(),
                    ..Default::default()
                }],
            );
        }
        assert_eq!(cache.entries.len(), MAX_SW_PARTITIONS);
        assert!(
            !cache.entries.contains_key("part_0"),
            "oldest partition must be LRU-evicted past MAX_SW_PARTITIONS"
        );
        let last = format!("part_{}", MAX_SW_PARTITIONS + 3);
        assert!(cache.entries.contains_key(&last));
        cache.remove_partition(&last);
        assert!(!cache.entries.contains_key(&last));
    }
}
