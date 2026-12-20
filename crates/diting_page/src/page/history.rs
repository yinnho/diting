//! Session history: the cursor moves and entry appends a navigation or a
//! `history.back()` jump drives. Split from navigate.rs when it crossed the
//! god-file cap; behavior unchanged.

use super::{Page, PageError};

/// What a session-history jump turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryJump {
    /// Target was the current entry or out of range: nothing moved.
    None,
    /// The entry belonged to the live document: cursor + URL moved,
    /// `popstate` fired, no reload.
    SameDocument,
    /// A real navigation to the entry's document.
    FullNavigation,
}

impl Page {
    /// Jump the session-history cursor to `target` and navigate to the
    /// entry there — what `Page.navigateToHistoryEntry` asks for. The same
    /// move the page's own `history.back()` makes: the cursor moves first
    /// (the landing document's JS history seeds from it), and a failed
    /// navigation restores it.
    pub async fn jump_history_to(&mut self, target: usize) -> Result<bool, PageError> {
        self.jump_history_to_detailed(target)
            .await
            .map(|jump| jump != HistoryJump::None)
    }

    /// [`Self::jump_history_to`], telling apart a step inside the live
    /// document (an entry `history.pushState` made — Chrome moves the
    /// cursor, swaps `location` and fires `popstate`, no reload) from a
    /// real cross-document navigation.
    pub async fn jump_history_to_detailed(
        &mut self,
        target: usize,
    ) -> Result<HistoryJump, PageError> {
        if target == self.history_index || target >= self.history.len() {
            return Ok(HistoryJump::None);
        }
        let url = self.history[target].clone();
        if self.try_same_document_step(target, &url) {
            return Ok(HistoryJump::SameDocument);
        }
        let prev_index = self.history_index;
        self.history_index = target;
        let result = self
            .navigate_with_wait_post_ref(
                &url,
                crate::lifecycle::WaitUntil::Load,
                "GET_TRAVERSE",
                "",
                "",
            )
            .await;
        if result.is_err() {
            self.history_index = prev_index;
        }
        result.map(|_| HistoryJump::FullNavigation)
    }

    /// Step the live document's own JS history stack when entry `target`
    /// belongs to it (not a seeded cross-document entry) and both stacks
    /// still agree on what sits there — any disagreement (a deduped
    /// same-URL push, a replaceState the engine appended) falls back to the
    /// full navigation, which is never wrong, only slower.
    fn try_same_document_step(&mut self, target: usize, url: &str) -> bool {
        let cur_url = self.url_string();
        let blank_offset = usize::from(
            self.history.first().map(String::as_str) == Some("about:blank")
                && cur_url != "about:blank",
        );
        if target < blank_offset {
            return false;
        }
        let js_target = target - blank_offset;
        let Some(js) = self.js.as_mut() else {
            return false;
        };
        let stepped = js.step_same_doc_history(js_target, url, &cur_url);
        if !stepped {
            return false;
        }
        self.history_index = target;
        if let Ok(parsed) = url::Url::parse(url) {
            self.url = Some(parsed);
        }
        true
    }

    /// Hard upper bound on per-page session history entries so 24/7
    /// long-lived sessions never accumulate unbounded URL histories.
    pub(super) const MAX_HISTORY_ENTRIES: usize = 512;

    pub(super) fn clamp_history_cap(&mut self) {
        if self.history.len() > Self::MAX_HISTORY_ENTRIES {
            let excess = self.history.len() - Self::MAX_HISTORY_ENTRIES;
            self.history.drain(..excess);
            self.history_index = self.history_index.saturating_sub(excess);
        }
    }

    /// Append the current URL to the history stack, truncating any forward
    /// entries past the cursor (matches real Chrome: navigating after a
    /// goBack clobbers the forward history).
    pub fn push_history(&mut self, url: String) {
        if url.is_empty() {
            return;
        }
        // Don't dupe consecutive entries (Page.reload would otherwise pile up).
        if self.history.get(self.history_index) == Some(&url) {
            return;
        }
        if !self.history.is_empty() && self.history_index < self.history.len() - 1 {
            self.history.truncate(self.history_index + 1);
        }
        self.history.push(url);
        self.history_index = self.history.len() - 1;
        self.clamp_history_cap();
    }

    /// Replace the active session-history entry in place (`history.replaceState`,
    /// `location.replace`, `<meta http-equiv="refresh">`, or a load-time redirect
    /// before the outgoing document finished loading per WHATWG HTML §7.4.2).
    pub fn replace_history(&mut self, url: String) {
        if url.is_empty() {
            return;
        }
        if self.history.is_empty() {
            self.history.push(url);
            self.history_index = 0;
        } else {
            let idx = self.history_index.min(self.history.len() - 1);
            self.history_index = idx;
            self.history[idx] = url;
        }
    }

    /// Update the active cursor slot on a back/forward traversal without
    /// truncating forward entries.
    pub(super) fn traverse_history(&mut self, url: String) {
        if url.is_empty() {
            return;
        }
        if self.history.is_empty() {
            self.history.push(url);
            self.history_index = 0;
        } else if let Some(slot) = self.history.get_mut(self.history_index) {
            *slot = url;
        }
    }

    pub(super) fn commit_navigation_history(&mut self, method: &str) {
        let url = self.url_string();
        match method {
            "GET_REPLACE" | "GET_RELOAD" => self.replace_history(url),
            "GET_TRAVERSE" => self.traverse_history(url),
            _ => self.push_history(url),
        }
    }

    /// Reconcile `self.history` and `self.history_index` with the live realm's
    /// `__diting_history()` stack (`None` entries represent cross-document
    /// seeded slots whose URLs live in `self.history`).
    pub(crate) fn sync_history_from_js_entries(
        &mut self,
        entries: Vec<Option<String>>,
        idx: usize,
        fallback_current_url: &str,
    ) {
        if entries.is_empty() {
            return;
        }
        let keep_initial_blank = self.history.first().map(String::as_str) == Some("about:blank")
            && fallback_current_url != "about:blank"
            && entries.first().and_then(|e| e.as_deref()) != Some("about:blank");
        let blank_offset = usize::from(keep_initial_blank);
        let mut rebuilt = Vec::with_capacity(entries.len() + blank_offset);
        if keep_initial_blank {
            rebuilt.push("about:blank".to_string());
        }
        for (i, item) in entries.into_iter().enumerate() {
            match item {
                Some(u) if !u.is_empty() => rebuilt.push(u),
                _ => {
                    let preserved = self
                        .history
                        .get(i + blank_offset)
                        .cloned()
                        .unwrap_or_else(|| fallback_current_url.to_string());
                    if !preserved.is_empty() {
                        rebuilt.push(preserved);
                    }
                }
            }
        }
        if !rebuilt.is_empty() {
            self.history_index = (idx + blank_offset).min(rebuilt.len() - 1);
            self.history = rebuilt;
            self.clamp_history_cap();
        }
    }

    /// Move the history cursor without re-navigating; used by
    /// Page.navigateToHistoryEntry which then drives the actual fetch.
    pub fn set_history_index(&mut self, idx: usize) {
        if idx < self.history.len() {
            self.history_index = idx;
        }
    }
}

#[cfg(test)]
mod cap_tests {
    use super::*;
    use crate::context::BrowserContext;

    #[test]
    fn history_is_capped_and_preserves_cursor_alignment() {
        let ctx = std::sync::Arc::new(BrowserContext::with_options(
            "cap-test".to_string(),
            None,
            false,
        ));
        let mut p = Page::new("cap-page".to_string(), ctx);
        for i in 0..(Page::MAX_HISTORY_ENTRIES + 40) {
            p.push_history(format!("https://example.com/p/{i}"));
        }
        assert_eq!(p.history.len(), Page::MAX_HISTORY_ENTRIES);
        assert_eq!(p.history_index, Page::MAX_HISTORY_ENTRIES - 1);
        assert_eq!(
            p.history[p.history_index],
            format!("https://example.com/p/{}", Page::MAX_HISTORY_ENTRIES + 39)
        );
    }
}
