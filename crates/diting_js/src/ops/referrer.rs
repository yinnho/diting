//! Referrer-Policy resolution + Referer header derivation.
//!
//! This module names the policy token table, the document state, and the
//! URL type a Referer header is derived from.

use diting_dom::DomTree;
use diting_runtime::state::OpState;
use url::Url;

use super::fetch_ops::REFERRER_POLICY_TOKENS;
use super::{JsState, SharedState};

/// Parse a comma-separated policy list (header value or meta content) per
/// Referrer Policy §"determine policy for token": tokens are
/// case-insensitive, invalid ones are skipped, the LAST valid token wins.
/// None = the whole value carries no policy.
pub fn last_valid_referrer_token(value: &str) -> Option<String> {
    let mut found = None;
    for tok in value.split(',') {
        let t = tok.trim().to_ascii_lowercase();
        if REFERRER_POLICY_TOKENS.contains(&t.as_str()) {
            found = Some(t);
        }
    }
    found
}

/// The document's own referrer policy (Referrer Policy §"Determine request's
/// Referrer Policy" base): a policy delivered via the Referrer-Policy
/// response header wins outright; otherwise the FIRST `<meta name=referrer>`
/// in tree order whose content yields a valid policy; "" = spec default.
pub fn resolve_referrer_policy_from(gs: &JsState, dom: &DomTree) -> String {
    let header = gs.document.referrer_policy();
    if !header.is_empty() {
        return header;
    }
    for nid in dom.query_selector_all("meta").unwrap_or_default() {
        let Some(n) = dom.get_node(nid) else { continue };
        let is_html_meta = n
            .as_element()
            .is_some_and(|e| e.ns.as_str() == "http://www.w3.org/1999/xhtml");
        if !is_html_meta {
            continue;
        }
        let is_referrer_meta = n
            .get_attribute("name")
            .map(|v| v.eq_ignore_ascii_case("referrer"))
            .unwrap_or(false);
        if !is_referrer_meta {
            continue;
        }
        let Some(content) = n.get_attribute("content").map(|v| v.to_string()) else {
            continue;
        };
        if let Some(p) = last_valid_referrer_token(&content) {
            return p;
        }
    }
    String::new()
}

/// Op-time wrapper: same resolution, from OpState's shared document state.
pub(crate) fn resolve_document_referrer_policy(state: &OpState) -> String {
    let shared = state.borrow::<SharedState>().clone();
    let gs = shared.borrow();
    match gs.dom.as_ref() {
        Some(dom) => resolve_referrer_policy_from(&gs, dom),
        None => gs.document.referrer_policy(),
    }
}

/// Referer header for scripted fetch() requests per the Fetch standard
/// (obscura#875). `referrer_init` is the resolved RequestInit referrer: ""
/// sends none, "about:client" uses the document URL, anything else parses as
/// a URL (non-HTTP(S) or unparseable → no referrer, per spec). `policy` is
/// the validated referrerPolicy token; "" means the default
/// strict-origin-when-cross-origin. Same/cross-origin and the https→http
/// downgrade are judged against each hop's target so redirects re-strip.
/// Origin-only results keep the trailing "/" that our navigation_referrer
/// established (Chrome serializes without it; servers parse the header as a
/// URL either way).
pub fn fetch_referer(policy: &str, referrer_init: &str, document: &Url, target: &Url) -> String {
    diting_net::HttpClient::compute_referer_for_policy(
        policy,
        referrer_init,
        Some(document),
        target,
    )
}
