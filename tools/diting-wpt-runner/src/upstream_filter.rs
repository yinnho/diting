//! Non-testharness WPT file classifier (reftests, crashtests, print/ref files)
//! and HTML tag/attribute scanning helpers for upstream WPT discovery.

use serde::Serialize;

/// Reason an upstream HTML/XHTML/SVG file was excluded from testharness discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonTestharnessReason {
    /// Contains `<link rel="match">` or `<link rel="mismatch">` without loading `testharness.js`.
    Reftest,
    /// `*-crash.*` or under `crashtests/` without loading `testharness.js`.
    Crashtest,
    /// Print reftest (`*-print.*`) or reference file (`*-ref.*`, `*-notref.*`, `ref/`, `reference/`, `references/`).
    PrintOrReference,
    /// Manual (`*-manual.*`) or visual (`*-visual.*`) test file.
    ManualOrVisual,
    /// HTML/XHTML/SVG file that does not load `testharness.js`.
    MissingTestharness,
}

/// Transparent accounting of upstream WPT files skipped during discovery.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct UpstreamDiscoveryStats {
    pub excluded_non_testharness: usize,
    pub excluded_reftest: usize,
    pub excluded_crashtest: usize,
    pub excluded_print_or_ref: usize,
    pub excluded_manual_or_visual: usize,
    pub excluded_missing_testharness: usize,
}

impl UpstreamDiscoveryStats {
    pub fn record(&mut self, reason: NonTestharnessReason) {
        self.excluded_non_testharness += 1;
        match reason {
            NonTestharnessReason::Reftest => self.excluded_reftest += 1,
            NonTestharnessReason::Crashtest => self.excluded_crashtest += 1,
            NonTestharnessReason::PrintOrReference => self.excluded_print_or_ref += 1,
            NonTestharnessReason::ManualOrVisual => self.excluded_manual_or_visual += 1,
            NonTestharnessReason::MissingTestharness => self.excluded_missing_testharness += 1,
        }
    }
}

pub fn is_html_like_path(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    lower.ends_with(".html")
        || lower.ends_with(".htm")
        || lower.ends_with(".xhtml")
        || lower.ends_with(".svg")
}

pub fn is_manual_or_visual_path(rel_path: &str) -> bool {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let lower = file_name.to_ascii_lowercase();
    lower.contains("-manual.") || lower.contains("-visual.")
}

pub fn is_print_or_ref_path(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/");
    let mut parts = normalized.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_some()
            && (part.eq_ignore_ascii_case("ref")
                || part.eq_ignore_ascii_case("reference")
                || part.eq_ignore_ascii_case("references"))
        {
            return true;
        }
    }
    let file_name = normalized.rsplit('/').next().unwrap_or(&normalized);
    let lower = file_name.to_ascii_lowercase();
    lower.contains("-ref.") || lower.contains("-notref.") || lower.contains("-print.")
}

pub fn is_crashtest_path(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/");
    let mut parts = normalized.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_some() && part.eq_ignore_ascii_case("crashtests") {
            return true;
        }
    }
    let file_name = normalized.rsplit('/').next().unwrap_or(&normalized);
    file_name.to_ascii_lowercase().contains("-crash.")
}

/// Returns `true` if `source` explicitly loads `testharness.js` via a `<script>`
/// (or namespaced `<html:script>` / `<svg:script>`) element's `src`, `href`, or
/// `xlink:href` attribute, ignoring HTML comments.
pub fn has_testharness_script(source: &str) -> bool {
    let mut found = false;
    scan_html_start_tags(source, |tag_name, attrs| {
        if found {
            return;
        }
        let local = tag_name.rsplit(':').next().unwrap_or(tag_name);
        if !local.eq_ignore_ascii_case("script") {
            return;
        }
        for attr in ["src", "href", "xlink:href"] {
            if let Some(val) = extract_html_attr(attrs, attr)
                && val.to_ascii_lowercase().contains("testharness.js")
            {
                found = true;
                return;
            }
        }
    });
    found
}

/// Returns `true` if `source` contains a `<link>` (or namespaced `<html:link>`)
/// element whose `rel` attribute includes `match` or `mismatch`, ignoring HTML
/// comments and `<script>` / `<style>` bodies.
pub fn has_reftest_link(source: &str) -> bool {
    let mut found = false;
    scan_html_start_tags(source, |tag_name, attrs| {
        if found {
            return;
        }
        let local = tag_name.rsplit(':').next().unwrap_or(tag_name);
        if !local.eq_ignore_ascii_case("link") {
            return;
        }
        if let Some(rel) = extract_html_attr(attrs, "rel")
            && rel.split_ascii_whitespace().any(|tok| {
                tok.eq_ignore_ascii_case("match") || tok.eq_ignore_ascii_case("mismatch")
            })
        {
            found = true;
        }
    });
    found
}

/// Classify an upstream HTML/XHTML/SVG file. Returns `None` when the file is an
/// automated testharness test, or `Some(reason)` when it should be excluded.
pub fn classify_non_testharness_html(rel_path: &str, source: &str) -> Option<NonTestharnessReason> {
    if is_manual_or_visual_path(rel_path) {
        return Some(NonTestharnessReason::ManualOrVisual);
    }
    if is_print_or_ref_path(rel_path) {
        return Some(NonTestharnessReason::PrintOrReference);
    }
    let loads_th = has_testharness_script(source);
    if has_reftest_link(source) && !loads_th {
        return Some(NonTestharnessReason::Reftest);
    }
    if is_crashtest_path(rel_path) && !loads_th {
        return Some(NonTestharnessReason::Crashtest);
    }
    if !loads_th {
        return Some(NonTestharnessReason::MissingTestharness);
    }
    None
}

/// Extract the value of attribute `attr_name` (case-insensitive) from raw tag
/// attribute text (between the tag name and closing `>`).
pub(crate) fn extract_html_attr(tag_attrs: &str, attr_name: &str) -> Option<String> {
    let bytes = tag_attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == name_start {
            break;
        }
        let name = &tag_attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let vstart = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                val = tag_attrs[vstart..i].to_string();
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let raw_val = &tag_attrs[vstart..i];
                val = if i == bytes.len() {
                    raw_val.strip_suffix('/').unwrap_or(raw_val).to_string()
                } else {
                    raw_val.to_string()
                };
            }
        }
        if name.eq_ignore_ascii_case(attr_name) {
            return Some(val);
        }
    }
    None
}

/// Lightweight HTML/XML start-tag scanner that skips `<!-- ... -->` comments,
/// `<![CDATA[ ... ]]>`, quoted attribute values containing `>`, and raw-text
/// bodies of `<script>` / `<style>` elements.
fn scan_html_start_tags<F: FnMut(&str, &str)>(source: &str, mut on_tag: F) {
    let bytes = source.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(rel_lt) = source[i..].find('<') else {
            break;
        };
        i += rel_lt;
        if source[i..].starts_with("<!--") {
            if let Some(end) = source[i + 4..].find("-->") {
                i = i + 4 + end + 3;
            } else {
                break;
            }
            continue;
        }
        if source[i..].starts_with("<![CDATA[") {
            if let Some(end) = source[i + 9..].find("]]>") {
                i = i + 9 + end + 3;
            } else {
                break;
            }
            continue;
        }
        let name_start = i + 1;
        if name_start >= bytes.len() {
            break;
        }
        let first = bytes[name_start];
        if !(first.is_ascii_alphabetic()) {
            i = name_start;
            continue;
        }
        let mut cursor = name_start;
        while cursor < bytes.len()
            && (bytes[cursor].is_ascii_alphanumeric()
                || matches!(bytes[cursor], b':' | b'-' | b'_'))
        {
            cursor += 1;
        }
        let tag_name = &source[name_start..cursor];
        let attrs_start = cursor;
        let mut quote: Option<u8> = None;
        while cursor < bytes.len() {
            let b = bytes[cursor];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                break;
            }
            cursor += 1;
        }
        if cursor >= bytes.len() {
            break;
        }
        let attrs_end = cursor;
        let raw_attrs = &source[attrs_start..attrs_end];
        let self_closing = raw_attrs.trim_end().ends_with('/');
        on_tag(tag_name, raw_attrs);
        i = attrs_end + 1;

        let local = tag_name.rsplit(':').next().unwrap_or(tag_name);
        if !self_closing
            && (local.eq_ignore_ascii_case("script") || local.eq_ignore_ascii_case("style"))
        {
            let close_pat = format!("</{}", tag_name.to_ascii_lowercase());
            let tail_lower = source[i..].to_ascii_lowercase();
            if let Some(close_rel) = tail_lower.find(&close_pat) {
                let after_name = i + close_rel + close_pat.len();
                if let Some(gt_rel) = source[after_name..].find('>') {
                    i = after_name + gt_rel + 1;
                } else {
                    break;
                }
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_reftest_link_variants() {
        assert!(has_reftest_link(
            r#"<!doctype html><link rel="match" href="a-ref.html"><div>ok</div>"#
        ));
        assert!(has_reftest_link(
            r#"<!doctype html><link rel='mismatch' href="a-notref.html">"#
        ));
        assert!(has_reftest_link(
            r#"<!doctype html><link rel=match href="a-ref.html">"#
        ));
        assert!(has_reftest_link(
            r#"<!doctype html><LINK REL = "MATCH" href="a-ref.html">"#
        ));
        assert!(has_reftest_link(
            r#"<svg xmlns:h="http://www.w3.org/1999/xhtml"><h:link rel="mismatch" href="r.svg"/></svg>"#
        ));
        // Inside HTML comments or <script> strings must NOT trigger false positives
        assert!(!has_reftest_link(
            r#"<!-- <link rel="match" href="x.html"> --><p>hi</p>"#
        ));
        assert!(!has_reftest_link(
            r#"<script>const s = '<link rel="match" href="x.html">';</script>"#
        ));
        assert!(!has_reftest_link(
            r#"<link rel="help" href="https://example.com"><link rel="stylesheet" href="a.css">"#
        ));
    }

    #[test]
    fn detects_testharness_script_tags_and_ignores_prose() {
        assert!(has_testharness_script(
            r#"<script src="/resources/testharness.js"></script>"#
        ));
        assert!(has_testharness_script(
            r#"<script src='../resources/testharness.js'></script>"#
        ));
        assert!(has_testharness_script(
            r#"<script src=/resources/testharness.js></script>"#
        ));
        assert!(has_testharness_script(
            r#"<script src=/resources/testharness.js/>"#
        ));
        assert!(has_testharness_script(
            r#"<svg><script href="/resources/testharness.js"/></svg>"#
        ));
        assert!(has_testharness_script(
            r#"<svg xmlns:h="http://www.w3.org/1999/xhtml"><h:script src="/resources/testharness.js"/></svg>"#
        ));
        assert!(has_testharness_script(
            r#"<svg xmlns:xlink="http://www.w3.org/1999/xlink"><script xlink:href="/resources/testharness.js"/></svg>"#
        ));
        // Prose / escaped markup / comments must NOT count as loading testharness.js
        assert!(!has_testharness_script(
            r#"<p>Uses testharness.js: &lt;script src='/resources/testharness.js'&gt;&lt;/script&gt;</p>"#
        ));
        assert!(!has_testharness_script(
            r#"<!-- <script src="/resources/testharness.js"></script> --><p>reftest</p>"#
        ));
    }

    #[test]
    fn classifies_reftests_crashtests_refs_and_testharness_accurately() {
        // Pure reftest -> excluded as Reftest
        assert_eq!(
            classify_non_testharness_html(
                "css/cssom/foo.html",
                r#"<!doctype html><link rel="match" href="foo-ref.html"><p>x</p>"#
            ),
            Some(NonTestharnessReason::Reftest)
        );
        // Reftest link inside a file that explicitly loads testharness.js -> kept
        assert_eq!(
            classify_non_testharness_html(
                "dom/link-rel-match-test.html",
                r#"<!doctype html><link rel="match" href="x"><script src="/resources/testharness.js"></script>"#
            ),
            None
        );
        // Crashtest without testharness.js -> excluded as Crashtest
        assert_eq!(
            classify_non_testharness_html("dom/foo-crash.html", "<!doctype html><div></div>"),
            Some(NonTestharnessReason::Crashtest)
        );
        assert_eq!(
            classify_non_testharness_html(
                "html/dom/crashtests/bar.html",
                "<!doctype html><div></div>"
            ),
            Some(NonTestharnessReason::Crashtest)
        );
        // Crashtest that explicitly loads testharness.js -> kept
        assert_eq!(
            classify_non_testharness_html(
                "dom/svg-insert-crash.html",
                r#"<!doctype html><script src="/resources/testharness.js"></script><script>test(()=>{});</script>"#
            ),
            None
        );
        // Print reftests and reference files -> excluded as PrintOrReference
        assert_eq!(
            classify_non_testharness_html("css/foo-print.html", "<p>print</p>"),
            Some(NonTestharnessReason::PrintOrReference)
        );
        assert_eq!(
            classify_non_testharness_html("css/foo-ref.html", "<p>ref</p>"),
            Some(NonTestharnessReason::PrintOrReference)
        );
        assert_eq!(
            classify_non_testharness_html("css/foo-notref.html", "<p>notref</p>"),
            Some(NonTestharnessReason::PrintOrReference)
        );
        assert_eq!(
            classify_non_testharness_html("css/reference/bar.html", "<p>ref</p>"),
            Some(NonTestharnessReason::PrintOrReference)
        );
        // Manual / visual tests -> excluded as ManualOrVisual
        assert_eq!(
            classify_non_testharness_html(
                "dom/foo-manual.html",
                r#"<script src="/resources/testharness.js"></script>"#
            ),
            Some(NonTestharnessReason::ManualOrVisual)
        );
        // Prose HTML (e.g. README.html) -> excluded as MissingTestharness
        assert_eq!(
            classify_non_testharness_html(
                "content-security-policy/README.html",
                "<p>The suite uses testharness.js</p>"
            ),
            Some(NonTestharnessReason::MissingTestharness)
        );
        // Valid testharness test -> None (included)
        assert_eq!(
            classify_non_testharness_html(
                "dom/nodes/Node-cloneNode.html",
                r#"<!doctype html><script src="/resources/testharness.js"></script><script>test(()=>{});</script>"#
            ),
            None
        );
    }

    #[test]
    fn stats_accounting_sums_all_reasons() {
        let mut stats = UpstreamDiscoveryStats::default();
        stats.record(NonTestharnessReason::Reftest);
        stats.record(NonTestharnessReason::Reftest);
        stats.record(NonTestharnessReason::Crashtest);
        stats.record(NonTestharnessReason::PrintOrReference);
        stats.record(NonTestharnessReason::ManualOrVisual);
        stats.record(NonTestharnessReason::MissingTestharness);
        assert_eq!(stats.excluded_non_testharness, 6);
        assert_eq!(stats.excluded_reftest, 2);
        assert_eq!(stats.excluded_crashtest, 1);
        assert_eq!(stats.excluded_print_or_ref, 1);
        assert_eq!(stats.excluded_manual_or_visual, 1);
        assert_eq!(stats.excluded_missing_testharness, 1);
    }
}
