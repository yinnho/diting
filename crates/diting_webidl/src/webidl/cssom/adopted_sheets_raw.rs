//! Pure-Rust raw-CSS extractor and bounded cache for constructed
//! `CSSStyleSheet` (`adoptedStyleSheets`).
//!
//! Private submodule of `adopted_sheets.rs` providing the zero-`CSSStyleDeclaration`
//! `replaceSync` raw-CSS fast path without any synthetic `:host` rewriting or
//! `data-diting-css-host` token machinery.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use v8::{self, Local};

use crate::webidl::core::v8_util::priv_get;
use crate::webidl::cssom::css_rules_parse::scan_css;

pub(super) const PRIV_RAW_REPLACE_CSS: &[u8] = b"diting:adopted_raw_css";

struct RawCssEntry {
    expected_rules: u32,
    resolved_css: Arc<str>,
}

thread_local! {
    static RAW_CSS_CACHE: RefCell<HashMap<(String, String), Arc<RawCssEntry>>> =
        RefCell::new(HashMap::new());
}

#[inline]
fn contains_ascii_ci(hay: &str, needle_lower: &[u8]) -> bool {
    let h = hay.as_bytes();
    let n = needle_lower.len();
    h.len() >= n && h.windows(n).any(|w| w.eq_ignore_ascii_case(needle_lower))
}

fn is_clean_at_cond(head: &str) -> bool {
    let rest = head.as_bytes().get(1..).unwrap_or_default();
    let end = rest
        .iter()
        .position(|b| !b.is_ascii_alphabetic() && *b != b'-')
        .unwrap_or(rest.len());
    let kw = &rest[..end];
    kw.eq_ignore_ascii_case(b"media") || kw.eq_ignore_ascii_case(b"supports")
}

fn build_raw_css_entry(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_css: &str,
    rules_len: u32,
    base_url_opt: Option<&str>,
) -> Option<RawCssEntry> {
    let items = scan_css(raw_css);
    if items.len() != rules_len as usize {
        return None;
    }
    let mut lines = Vec::with_capacity(items.len());
    for it in &items {
        if !it.block || it.head.is_empty() || it.body.contains("/*") {
            return None;
        }
        let mut t = if it.head.starts_with('@') {
            if !is_clean_at_cond(&it.head) {
                return None;
            }
            for sub in &scan_css(&it.body) {
                if !sub.block
                    || sub.head.is_empty()
                    || sub.head.starts_with('@')
                    || sub.head.contains('|')
                    || sub.body.contains('{')
                    || sub.body.contains('}')
                {
                    return None;
                }
            }
            format!("{} {{\n{}\n}}", it.head, it.body.trim())
        } else {
            if it.head.contains('|') || it.body.contains('{') || it.body.contains('}') {
                return None;
            }
            format!("{} {{ {} }}", it.head, it.body.trim())
        };
        if let Some(bu) = base_url_opt
            && contains_ascii_ci(&t, b"url(")
        {
            t = crate::webidl::iframe::iframe_scripts::resolve_relative_urls_in_css(
                scope, global, &t, bu,
            );
        }
        lines.push(t);
    }
    Some(RawCssEntry {
        expected_rules: rules_len,
        resolved_css: Arc::from(lines.join("\n")),
    })
}

/// Fast path for `replaceSync(rawCss)` constructed stylesheets: validates the
/// raw CSS once per `(raw_css, base_url)` pair and returns a shared `Arc<str>`
/// with zero `CSSStyleDeclaration` materialization.
pub(super) fn try_extract_raw_css(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
    rules_len: u32,
    base_url_opt: Option<&str>,
) -> Option<Arc<str>> {
    let raw_v = priv_get(scope, sheet, PRIV_RAW_REPLACE_CSS).filter(|v| v.is_string())?;
    let cache_key = (
        raw_v.to_rust_string_lossy(scope),
        base_url_opt.unwrap_or("").to_string(),
    );
    let entry = if let Some(hit) = RAW_CSS_CACHE.with(|c| c.borrow().get(&cache_key).cloned()) {
        hit
    } else {
        let built = Arc::new(build_raw_css_entry(
            scope,
            global,
            &cache_key.0,
            rules_len,
            base_url_opt,
        )?);
        RAW_CSS_CACHE.with(|c| {
            let mut m = c.borrow_mut();
            if m.len() >= 128 {
                m.clear();
            }
            m.insert(cache_key, Arc::clone(&built));
        });
        built
    };
    (entry.expected_rules == rules_len).then(|| Arc::clone(&entry.resolved_css))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webidl::core::v8_util::{priv_delete, priv_set};
    use diting_runtime::vm::Vm;

    #[test]
    fn raw_css_entry_handles_lit_sheets_and_bails_on_special_rules() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let lit_media = "button{margin:0;padding:0}@media screen and (-webkit-min-device-pixel-ratio:0){.toggle-all,li .toggle{background:0 0}li .toggle{height:40px}}@media (max-width:430px){.footer{height:50px}}";
            let t1 = build_raw_css_entry(scope, global, lit_media, 3, None)
                .expect("Lit @media sheet hits fast path");
            assert_eq!(t1.expected_rules, 3);
            assert!(t1.resolved_css.contains("button { margin:0;padding:0 }"));

            let lit_host = r#":host{display:block}:host([data-priority="0"]) > li{--p:red}.a{background-image:url(data:image/svg+xml;utf8,%3Csvg/%3E)}"#;
            let t2 = build_raw_css_entry(scope, global, lit_host, 3, None)
                .expect("Lit :host + data url sheet hits fast path");
            assert!(t2.resolved_css.contains(":host { display:block }"));
            assert!(t2.resolved_css.contains(r#":host([data-priority="0"]) > li"#));
            assert!(!t2.resolved_css.contains("data-diting-css-host"));

            // Rule count mismatch -> bail out.
            assert!(build_raw_css_entry(scope, global, lit_host, 2, None).is_none());
            // @keyframes / @import / CSS nesting / body comment -> bail out.
            assert!(
                build_raw_css_entry(scope, global, "@keyframes a { from { opacity: 0 } }", 1, None)
                    .is_none()
            );
            assert!(
                build_raw_css_entry(scope, global, "@import url(a.css); .a { color: red }", 1, None)
                    .is_none()
            );
            assert!(
                build_raw_css_entry(scope, global, ".a { .b { color: red } }", 1, None).is_none()
            );
            assert!(
                build_raw_css_entry(scope, global, ".a { /* c */ color: red }", 1, None).is_none()
            );
        });
    }

    #[test]
    fn try_extract_raw_css_shares_arc_across_sheets_and_invalidates_on_delete() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let lit_css = r#":host{display:block}li{position:relative;font-size:24px}:host(:last-child) .editing{margin-bottom:-1px}"#;
            let raw_js: Local<v8::Value> =
                crate::webidl::fetch::blob_form::v8_str(scope, lit_css).into();

            let sh1 = v8::Object::new(scope);
            priv_set(scope, sh1, PRIV_RAW_REPLACE_CSS, raw_js);
            let a1 = try_extract_raw_css(scope, global, sh1, 3, None).expect("sheet 1 fast path");
            assert!(a1.contains(":host { display:block }"));

            let sh2 = v8::Object::new(scope);
            priv_set(scope, sh2, PRIV_RAW_REPLACE_CSS, raw_js);
            let a2 = try_extract_raw_css(scope, global, sh2, 3, None).expect("sheet 2 warm cache");
            assert!(Arc::ptr_eq(&a1, &a2), "identical raw CSS shares one Arc<str>");

            priv_delete(scope, sh1, PRIV_RAW_REPLACE_CSS);
            assert!(try_extract_raw_css(scope, global, sh1, 3, None).is_none());
        });
    }
}
