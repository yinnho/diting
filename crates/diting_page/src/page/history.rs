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
            .navigate_with_wait_post_ref(&url, crate::lifecycle::WaitUntil::Load, "GET", "", "")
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
        let cur_lit = serde_json::to_string(&self.url_string()).unwrap_or_else(|_| "\"\"".into());
        let Some(js) = self.js.as_mut() else {
            return false;
        };
        let Ok(url_lit) = serde_json::to_string(url) else {
            return false;
        };
        let script = format!(
            "(function(t, want, cur) {{\
                var h = typeof globalThis.__diting_history === 'function' ? globalThis.__diting_history() : null;\
                if (!h || !h.stack || h.stack.length <= t || h.index === t) return false;\
                var e = h.stack[t], c = h.stack[h.index];\
                if (!e || e.cross || !c || c.cross) return false;\
                var eu = e.url == null ? null : String(e.url);\
                var cu = c.url == null ? null : String(c.url);\
                if (eu !== null && eu !== want) return false;\
                if (cu !== null && cu !== cur) return false;\
                history.go(t - h.index);\
                return true;\
            }})({target}, {url_lit}, {cur_lit})"
        );
        let stepped = js
            .evaluate(&script)
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !stepped {
            return false;
        }
        self.history_index = target;
        if let Ok(parsed) = url::Url::parse(url) {
            self.url = Some(parsed);
        }
        true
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
    }

    /// Move the history cursor without re-navigating; used by
    /// Page.navigateToHistoryEntry which then drives the actual fetch.
    pub fn set_history_index(&mut self, idx: usize) {
        if idx < self.history.len() {
            self.history_index = idx;
        }
    }
}
