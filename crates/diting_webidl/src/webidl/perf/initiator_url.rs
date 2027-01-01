//! Resource Timing `initiatorUrl` attribution engine:
//! - Task initiator propagation (`TASK_INITIATOR_STACK` + RAII `TaskInitiatorGuard`)
//!   for `setTimeout`, `setInterval`, and `scheduler.postTask`.
//! - Synchronous JS initiation capture (`record_pending_initiator` / `take_pending_initiator`)
//!   bridging microtask-deferred fetches (`<img>`, `<iframe>`, `<link>`, `<script>`, `Worker`).
//! - Spec-faithful external stylesheet URL matcher (`find_css_initiator_href`)
//!   scanning cached external sheets (`ext_sheets`) and nested `document.styleSheets`.

use crate::webidl::core::v8_util::{
    as_arr, as_map, idx_obj, priv_get, priv_set, prop_obj, prop_str, prop_u32,
};
use crate::webidl::fetch::blob_form::v8_str;
use crate::webidl::worker::worker_core::call_method;
use std::cell::RefCell;
use v8::Local;

const PRIV_PENDING_INITIATOR_URLS: &[u8] = b"diting#g:pendingInitiatorUrls";
const MAX_PENDING_URLS: usize = 512;

thread_local! {
    static TASK_INITIATOR_STACK: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn is_http_url(s: &str) -> bool {
    s.len() > 7
        && (s
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
            || s.get(..8)
                .is_some_and(|p| p.eq_ignore_ascii_case("https://")))
}

/// Strip synthetic `#inline-<nid>` / `#inline-module-<n>` disambiguation suffixes
/// appended to inline script names in V8 stack frames so `initiatorUrl` matches
/// the owning document URL.
pub(crate) fn strip_synthetic_inline_fragment(url: &str) -> &str {
    for marker in ["#inline-module-", "#inline-"] {
        if let Some(pos) = url.rfind(marker) {
            let tail = &url[pos + marker.len()..];
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
                return &url[..pos];
            }
        }
    }
    url
}

/// RAII guard propagating the scheduling script's `initiatorUrl` across async
/// task callbacks (`setTimeout`, `setInterval`, `scheduler.postTask`).
pub(crate) struct TaskInitiatorGuard {
    pushed: bool,
}

impl TaskInitiatorGuard {
    pub(crate) fn enter(url: &str) -> Self {
        if is_http_url(url) {
            TASK_INITIATOR_STACK.with(|st| st.borrow_mut().push(url.to_string()));
            Self { pushed: true }
        } else {
            Self { pushed: false }
        }
    }

    pub(crate) fn enter_v8(scope: &v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> Self {
        let Ok(s) = Local::<v8::String>::try_from(val) else {
            return Self { pushed: false };
        };
        if s.length() <= 7 {
            return Self { pushed: false };
        }
        let mut buf = [0u8; 256];
        if let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut buf) {
            return Self::enter(a);
        }
        let owned = s.to_rust_string_lossy(scope);
        Self::enter(&owned)
    }
}

impl Drop for TaskInitiatorGuard {
    fn drop(&mut self) {
        if self.pushed {
            TASK_INITIATOR_STACK.with(|st| {
                st.borrow_mut().pop();
            });
        }
    }
}

pub(crate) fn active_task_initiator_url() -> Option<String> {
    TASK_INITIATOR_STACK.with(|st| st.borrow().last().cloned())
}

#[inline]
fn is_window_realm_fast(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate.
            let st = unsafe { &*rp };
            let cached = st.is_window_realm.get();
            if cached >= 0 {
                return cached != 0;
            }
            let is_win = super::perf_entries::is_window_global(scope, global);
            st.is_window_realm.set(i8::from(is_win));
            return is_win;
        }
    }
    super::perf_entries::is_window_global(scope, global)
}

/// Capture an active JS or task initiator URL in a Window global without falling
/// back to `document.URL`.
///
/// Returns `None` when called from a worker realm or from host/microtask code
/// with no active JS stack frame or task initiator (so async CSS subresources
/// never shadow stylesheet `initiatorUrl` attribution).
pub(crate) fn capture_live_js_initiator_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<String> {
    if !is_window_realm_fast(scope, global) {
        return None;
    }
    if let Some(task_url) = active_task_initiator_url() {
        return Some(task_url);
    }
    if let Some(st) = v8::StackTrace::current_stack_trace(scope, 32) {
        let count = st.get_frame_count();
        for idx in (0..count).rev() {
            if let Some(frame) = st.get_frame(scope, idx)
                && let Some(sn) = frame.get_script_name(scope)
            {
                let s = sn.to_rust_string_lossy(scope);
                let clean = strip_synthetic_inline_fragment(&s);
                if is_http_url(clean) {
                    return Some(clean.to_string());
                }
            }
        }
    }
    if let Some(doc) = prop_obj(scope, global, "document")
        && let Some(cs) = prop_obj(scope, doc, "currentScript")
        && let Some(src) = prop_str(scope, cs, "src").filter(|s| is_http_url(s))
    {
        return Some(src);
    }
    None
}

/// Zero-allocation fast capture of the scheduling script's `initiatorUrl` for
/// `setTimeout` / `setInterval`: uses `v8::StackTrace::current_script_name_or_source_url`
/// (zero `StackTrace` / `StackFrameInfo` allocation and zero line/column symbolization)
/// and reuses V8's interned script-name `v8::String` directly on external scripts.
pub(crate) fn capture_task_schedule_initiator_url_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    if !is_window_realm_fast(scope, global) {
        return None;
    }
    let from_stack: Option<Local<'s, v8::Value>> = TASK_INITIATOR_STACK
        .with(|st| st.borrow().last().map(|u| v8_str(scope, u.as_str()).into()));
    if from_stack.is_some() {
        return from_stack;
    }
    let mut known_has_js_frame = false;
    let mut top_is_non_http_named = false;
    if let Some(sn) = v8::StackTrace::current_script_name_or_source_url(scope) {
        known_has_js_frame = true;
        let mut buf = [0u8; 256];
        let owned;
        let raw: &str = match crate::dom_wrapper::v8_str_ascii_fast(scope, sn, &mut buf) {
            Some(a) => a,
            None => {
                owned = sn.to_rust_string_lossy(scope);
                &owned
            }
        };
        let clean = strip_synthetic_inline_fragment(raw);
        if is_http_url(clean) {
            if clean.len() == raw.len() {
                return Some(sn.into());
            }
            return Some(v8_str(scope, clean).into());
        }
        if !raw.is_empty() && !raw.starts_with('<') {
            top_is_non_http_named = true;
        }
    }
    // Cold fallback: when the top frame is anonymous (`eval()` / `new Function()`),
    // scan caller frames for an HTTP(S) script URL before falling back to `document.URL`.
    if !top_is_non_http_named && let Some(st) = v8::StackTrace::current_stack_trace(scope, 32) {
        let count = st.get_frame_count();
        if count > 0 {
            known_has_js_frame = true;
            for idx in (0..count).rev() {
                if let Some(frame) = st.get_frame(scope, idx)
                    && let Some(sn) = frame.get_script_name(scope)
                {
                    let s = sn.to_rust_string_lossy(scope);
                    let clean = strip_synthetic_inline_fragment(&s);
                    if is_http_url(clean) {
                        return Some(v8_str(scope, clean).into());
                    }
                }
            }
        }
    }
    let has_cur_script = crate::document::current_script_nid(scope) > 0;
    let doc_url = crate::document::document_url(scope);
    if has_cur_script
        && let Some(doc) = prop_obj(scope, global, "document")
        && let Some(cs) = prop_obj(scope, doc, "currentScript")
        && let Some(src) = prop_str(scope, cs, "src").filter(|s| is_http_url(s))
    {
        return Some(v8_str(scope, &src).into());
    }
    if let Some(ref du) = doc_url {
        if is_http_url(du) {
            let has_js = known_has_js_frame
                || v8::StackTrace::current_stack_trace(scope, 1)
                    .is_some_and(|st| st.get_frame_count() > 0);
            return has_js.then(|| v8_str(scope, du).into());
        }
        if !du.is_empty() && du != "about:blank" {
            return None;
        }
    }
    let has_js = known_has_js_frame
        || v8::StackTrace::current_stack_trace(scope, 1).is_some_and(|st| st.get_frame_count() > 0);
    if !has_js {
        return None;
    }
    let doc = prop_obj(scope, global, "document");
    if !has_cur_script
        && let Some(d) = doc
        && let Some(cs) = prop_obj(scope, d, "currentScript")
        && let Some(src) = prop_str(scope, cs, "src").filter(|s| is_http_url(s))
    {
        return Some(v8_str(scope, &src).into());
    }
    doc.and_then(|d| prop_str(scope, d, "URL"))
        .filter(|s| is_http_url(s))
        .or_else(|| {
            prop_obj(scope, global, "location")
                .and_then(|l| prop_str(scope, l, "href"))
                .filter(|s| is_http_url(s))
        })
        .map(|u| v8_str(scope, &u).into())
}

/// Capture the initiating URL when scheduling a JS task (`setTimeout`,
/// `setInterval`, `scheduler.postTask`).
///
/// Falls back to `document.URL` / `location.href` when a JS frame is active on
/// V8's stack without an HTTP(S) script filename (e.g., anonymous `eval()` or
/// `new Function()`), while still returning `None` for internal host timers.
pub(crate) fn capture_task_schedule_initiator_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<String> {
    let v = capture_task_schedule_initiator_url_v8(scope, global)?;
    Local::<v8::String>::try_from(v)
        .ok()
        .map(|s| s.to_rust_string_lossy(scope))
}

fn ensure_pending_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Map> {
    if let Some(m) = priv_get(scope, global, PRIV_PENDING_INITIATOR_URLS).and_then(as_map) {
        return m;
    }
    let m = v8::Map::new(scope);
    priv_set(scope, global, PRIV_PENDING_INITIATOR_URLS, m.into());
    m
}

/// Record the active JS/task initiator URL for an HTTP(S) resource fetch that
/// will settle and emit its Resource Timing entry asynchronously.
pub(crate) fn record_pending_initiator(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    res_url: &str,
) {
    if !is_http_url(res_url) {
        return;
    }
    let Some(init_url) = capture_live_js_initiator_url(scope, global) else {
        return;
    };
    let map = ensure_pending_map(scope, global);
    if map.size() >= MAX_PENDING_URLS {
        map.clear();
    }
    let key = v8_str(scope, res_url);
    let val = v8_str(scope, &init_url);
    if let Some(arr) = map.get(scope, key.into()).and_then(as_arr) {
        let len = arr.length();
        if len < 32 {
            arr.set_index(scope, len, val.into());
        }
    } else {
        let arr = v8::Array::new(scope, 1);
        arr.set_index(scope, 0, val.into());
        let _ = map.set(scope, key.into(), arr.into());
    }
}

/// Resolve a possibly-relative URL against `document.baseURI` / `location.href`
/// and record its active JS/task initiator URL if it resolves to HTTP(S).
pub(crate) fn record_pending_relative_initiator(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_url: &str,
) {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return;
    }
    let base = prop_obj(scope, global, "document")
        .and_then(|d| prop_str(scope, d, "baseURI"))
        .filter(|s| is_http_url(s))
        .or_else(|| {
            prop_obj(scope, global, "location")
                .and_then(|l| prop_str(scope, l, "href"))
                .filter(|s| is_http_url(s))
        })
        .unwrap_or_default();
    let resolved = url::Url::parse(trimmed)
        .ok()
        .or_else(|| {
            url::Url::parse(&base)
                .ok()
                .and_then(|b| b.join(trimmed).ok())
        })
        .map(|u| u.to_string())
        .unwrap_or_default();
    if !resolved.is_empty() {
        record_pending_initiator(scope, global, &resolved);
    }
}

/// Record the initiating script URL for `new Worker(scriptURL, ...)`.
pub(crate) fn record_worker_ctor_initiator(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_url: Local<'_, v8::String>,
) {
    let raw = raw_url.to_rust_string_lossy(scope);
    record_pending_relative_initiator(scope, global, &raw);
}

/// Pop the oldest pending initiator URL queued for `res_url` (FIFO).
pub(crate) fn take_pending_initiator(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    res_url: &str,
) -> Option<String> {
    if res_url.is_empty() {
        return None;
    }
    let map = priv_get(scope, global, PRIV_PENDING_INITIATOR_URLS).and_then(as_map)?;
    let key = v8_str(scope, res_url);
    let arr = map.get(scope, key.into()).and_then(as_arr)?;
    if arr.length() == 0 {
        let _ = map.delete(scope, key.into());
        return None;
    }
    let first = call_method(scope, arr.into(), "shift", &[])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| is_http_url(s));
    if arr.length() == 0 {
        let _ = map.delete(scope, key.into());
    }
    first
}

// ============================================================================
// CSS stylesheet initiator matching (`@import`, `@font-face`, `url(...)`)
// ============================================================================

fn strip_css_comments(css: &str) -> String {
    if !css.contains("/*") {
        return css.to_string();
    }
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0usize;
    let mut in_quote: u8 = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch = css[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                if i < bytes.len() {
                    let ch2 = css[i..].chars().next().unwrap();
                    out.push(ch2);
                    i += ch2.len_utf8();
                }
                continue;
            }
            if b == in_quote {
                in_quote = 0;
            }
            let ch = css[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = b;
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        let ch = css[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn css_text_references_url(css: &str, sheet_url: &str, target_url: &str) -> bool {
    let Ok(base) = url::Url::parse(sheet_url) else {
        return false;
    };
    let clean = strip_css_comments(css);
    let lower = clean.to_ascii_lowercase();

    // 1. Scan `@import "..."` / `@import '...'` / `@import url(...)`.
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("@import") {
        let idx = pos + rel + 7;
        let rest = clean[idx..].trim_start();
        let target_rest = if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case("url(") {
            rest[4..].trim_start()
        } else {
            rest
        };
        let raw = if let Some(first) = target_rest.bytes().next() {
            if first == b'"' || first == b'\'' {
                let end = target_rest[1..].find(first as char).unwrap_or(0);
                &target_rest[1..1 + end]
            } else {
                let end = target_rest
                    .find(|c: char| c == ')' || c == ';' || c.is_ascii_whitespace())
                    .unwrap_or(target_rest.len());
                &target_rest[..end]
            }
        } else {
            ""
        };
        if !raw.is_empty()
            && let Ok(resolved) = base.join(raw)
            && resolved.as_str() == target_url
        {
            return true;
        }
        pos = idx;
    }

    // 2. Scan all `url(...)` tokens (`@font-face`, `background-image`, `list-style-image`, etc.).
    let mut upos = 0usize;
    while let Some(rel) = lower[upos..].find("url(") {
        let start = upos + rel + 4;
        let rest = clean[start..].trim_start();
        let raw = if let Some(first) = rest.bytes().next() {
            if first == b'"' || first == b'\'' {
                let end = rest[1..].find(first as char).unwrap_or(0);
                &rest[1..1 + end]
            } else {
                let end = rest.find(')').unwrap_or(rest.len());
                rest[..end].trim()
            }
        } else {
            ""
        };
        if !raw.is_empty()
            && let Ok(resolved) = base.join(raw)
            && resolved.as_str() == target_url
        {
            return true;
        }
        upos = start;
    }
    false
}

fn match_sheet_obj_recursive(
    scope: &mut v8::PinScope<'_, '_>,
    sheet: Local<'_, v8::Object>,
    res_url: &str,
    depth: u8,
) -> Option<String> {
    if depth > 6 {
        return None;
    }
    let href = prop_str(scope, sheet, "href").filter(|s| is_http_url(s));
    v8::tc_scope!(let tc, scope);
    let mut direct_match = false;
    if let Some(rules) = prop_obj(tc, sheet, "cssRules") {
        let rlen = prop_u32(tc, rules, "length").unwrap_or(0).min(256);
        for j in 0..rlen {
            let Some(rule) = idx_obj(tc, rules, j) else {
                continue;
            };
            // Prefer deeper nested `@import` sheets first when both reference a URL.
            if let Some(child_sheet) = prop_obj(tc, rule, "styleSheet")
                && let Some(found) = match_sheet_obj_recursive(tc, child_sheet, res_url, depth + 1)
            {
                return Some(found);
            }
            if let Some(ref sh) = href
                && sh != res_url
                && !direct_match
            {
                if let Some(rhref) = prop_str(tc, rule, "href")
                    && let Ok(base) = url::Url::parse(sh)
                    && let Ok(resolved) = base.join(&rhref)
                    && resolved.as_str() == res_url
                {
                    direct_match = true;
                } else if let Some(txt) = prop_str(tc, rule, "cssText")
                    && css_text_references_url(&txt, sh, res_url)
                {
                    direct_match = true;
                }
            }
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    if direct_match { href } else { None }
}

/// For CSS-initiated resources (`@import`, `@font-face`, `background-image`,
/// `list-style-image`), find the owning external stylesheet URL if any loaded
/// external stylesheet references `res_url`.
pub(crate) fn find_css_initiator_href(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    res_url: &str,
) -> Option<String> {
    if !is_http_url(res_url) {
        return None;
    }
    // 1. Walk `document.styleSheets` (prefers deeper nested `@import` sheets and
    //    covers dynamically mutated CSSOM rules via `insertRule`).
    if let Some(doc) = prop_obj(scope, global, "document")
        && let Some(sheets) = prop_obj(scope, doc, "styleSheets")
    {
        let len = prop_u32(scope, sheets, "length").unwrap_or(0).min(64);
        for i in 0..len {
            if let Some(sheet) = idx_obj(scope, sheets, i)
                && let Some(found) = match_sheet_obj_recursive(scope, sheet, res_url, 0)
            {
                return Some(found);
            }
        }
    }
    // 2. Scan raw external stylesheet cache (`ext_sheets`) populated for both
    //    static and dynamically inserted `<link rel="stylesheet">` / `@import`.
    if let Some(entries) = crate::document::ext_sheets(scope) {
        for (sheet_url, css_text) in &entries {
            if sheet_url == res_url || !is_http_url(sheet_url) {
                continue;
            }
            if css_text_references_url(css_text, sheet_url, res_url) {
                return Some(sheet_url.clone());
            }
        }
    }
    None
}
