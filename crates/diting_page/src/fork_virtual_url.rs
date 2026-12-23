//! Fork-only: adopt a URL the page routed to itself.
//!
//! A single page app answers a click by calling `history.pushState` and
//! rendering the next view in place. `bootstrap.js` tracks that in
//! `__virtualUrl` so `location.href` reads correctly, but nothing on the Rust
//! side ever looked at it, so the page had moved on while `page.url()` still
//! reported the old document. To a CDP client that is a click that did nothing.
//!
//! Ported from upstream fork commit `d7dca7a` (browser Phase 1 batch 1).
//! Kept out of `page.rs` so an upstream rewrite of that file does not touch
//! it; Rust allows an inherent impl in any module of the defining crate, so
//! the call site still reads `self.sync_virtual_url()`.

use url::Url;

use crate::page::Page;

fn same_virtual_origin(current: &Url, candidate: &Url) -> bool {
    // WHATWG HTML §7.4.2.1: history.pushState / replaceState can only rewrite
    // the URL within the active document's origin. Allowing cross-origin or
    // scheme-escalating (e.g. http -> file) values from untrusted JS globals
    // would let a hostile page spoof `Page.url` and session history.
    if matches!(current.scheme(), "http" | "https") {
        matches!(candidate.scheme(), "http" | "https") && current.origin() == candidate.origin()
    } else {
        current.scheme() == candidate.scheme() && current.origin() == candidate.origin()
    }
}

impl Page {
    /// Adopt a URL the page routed to itself, without fetching anything.
    ///
    /// Returns whether the URL changed.
    pub fn sync_virtual_url(&mut self) -> bool {
        self.sync_virtual_url_inner(None)
    }

    /// Adopt same-document `history.pushState`/`replaceState` entries recorded
    /// before a pending document navigation to `pending_url`, without letting
    /// `location.href = pending_url`'s optimistic `__virtualUrl` overwrite
    /// `self.url` before the outgoing referrer is computed.
    pub(crate) fn sync_virtual_url_for_pending(&mut self, pending_url: &str) -> bool {
        self.sync_virtual_url_inner(Some(pending_url))
    }

    fn sync_virtual_url_inner(&mut self, exclude_pending: Option<&str>) -> bool {
        let prev_doc_url = self.url_string();
        let Some(js) = self.js.as_mut() else {
            return false;
        };
        let Some(snap) = js.virtual_url_and_history() else {
            return false;
        };
        let mut effective_url = snap.url.clone();
        if let Some(pending) = exclude_pending {
            if effective_url == pending {
                // `location.href = pending` wrote `__virtualUrl` optimistically;
                // use the active JS history entry (e.g. a prior `pushState` URL)
                // or retain `prev_doc_url` so the referrer reflects the departing
                // document rather than the destination.
                let from_hist = snap
                    .history
                    .as_ref()
                    .and_then(|(arr, idx)| arr.get(*idx).and_then(|o| o.clone()))
                    .filter(|u| prev_doc_url == pending || u != pending);
                effective_url = from_hist.unwrap_or_else(|| prev_doc_url.clone());
            }
        }
        let Ok(parsed) = Url::parse(&effective_url) else {
            return false;
        };
        if let Some(current) = self.url.as_ref() {
            if !same_virtual_origin(current, &parsed) {
                return false;
            }
        }
        if let Some((arr, idx)) = snap.history {
            if self.history_reset_js_len == Some(arr.len()) && self.url.as_ref() == Some(&parsed) {
                return false;
            }
            self.history_reset_js_len = None;
            let current_url = self.url.clone();
            let entries: Vec<Option<String>> = arr
                .into_iter()
                .map(|s_opt| {
                    let s = s_opt?;
                    let u = Url::parse(&s).ok()?;
                    if let Some(cur) = current_url.as_ref() {
                        if !same_virtual_origin(cur, &u) {
                            return None;
                        }
                    }
                    Some(u.to_string())
                })
                .collect();
            self.sync_history_from_js_entries(entries, idx, &prev_doc_url);
        } else if self.url.as_ref() != Some(&parsed) {
            self.history_reset_js_len = None;
            self.push_history(parsed.to_string());
        }
        if self.url.as_ref() == Some(&parsed) {
            return false;
        }
        self.url = Some(parsed);
        true
    }
}
