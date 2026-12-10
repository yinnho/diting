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

impl Page {
    /// Adopt a URL the page routed to itself, without fetching anything.
    ///
    /// Returns whether the URL changed.
    pub fn sync_virtual_url(&mut self) -> bool {
        let prev_doc_url = self.url_string();
        let Some(js) = self.js.as_mut() else {
            return false;
        };
        let Ok(snap) = js.evaluate(
            "(function(){var v=globalThis.__virtualUrl||'';if(!v)return null;\
             var h=typeof globalThis.__diting_history==='function'?globalThis.__diting_history():null;\
             if(!h||!Array.isArray(h.stack))return{v:v,s:null,i:0};\
             var s=[];for(var k=0;k<h.stack.length;k++){var e=h.stack[k];\
             s.push((!e||e.cross||e.url==null)?null:String(e.url));}\
             return{v:v,s:s,i:typeof h.index==='number'?h.index:0};})()",
        ) else {
            return false;
        };
        let Some(virtual_url) = snap
            .get("v")
            .and_then(|v| v.as_str())
            .filter(|url| !url.is_empty())
        else {
            return false;
        };
        let Ok(parsed) = Url::parse(virtual_url) else {
            return false;
        };
        if let Some(arr) = snap.get("s").and_then(|s| s.as_array()) {
            if self.history_reset_js_len == Some(arr.len()) && self.url.as_ref() == Some(&parsed) {
                return false;
            }
            self.history_reset_js_len = None;
            let entries: Vec<Option<String>> =
                arr.iter().map(|v| v.as_str().map(str::to_string)).collect();
            let idx = snap.get("i").and_then(|i| i.as_u64()).unwrap_or(0) as usize;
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
