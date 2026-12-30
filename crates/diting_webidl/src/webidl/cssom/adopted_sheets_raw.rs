//! Caches and pure-Rust raw-CSS analyzer for `adoptedStyleSheets`.
//!
//! Private submodule of `adopted_sheets.rs` holding the per-sheet analysis cache,
//! merged shadow-root cache, emitted host-token cache, and the zero-`CSSStyleDeclaration`
//! `replaceSync` raw-CSS fast path.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use v8::{self, Local};

use super::AdoptedCtx;
use super::adopted_token_for_host_rules;
use super::dedup_rev_join;
use crate::webidl::core::v8_util::{priv_get, priv_set};
use crate::webidl::cssom::css_rules_parse::{contains_bare_host, replace_bare_host, scan_css};

pub(super) const PRIV_ADOPTED_SHEET_CACHE: &[u8] = b"diting:adopted_sheet_cache";
pub(super) const PRIV_RAW_REPLACE_CSS: &[u8] = b"diting:adopted_raw_css";

static NEXT_SHEET_ANALYSIS_ID: AtomicU64 = AtomicU64::new(1);
pub(super) type AnalyzedRef = (u64, Rc<AnalyzedSheet>);

pub(super) struct AnalyzedSheet {
    pub(super) epoch: i32,
    pub(super) token: String,
    pub(super) doc_lines: Vec<String>,
    pub(super) shadow_host_lines: Vec<String>,
    pub(super) shadow_scoped_lines: Vec<String>,
    pub(super) shadow_scoped_text: String,
}

pub(super) enum SmallAnalyzed {
    Inline([Option<AnalyzedRef>; 4], usize),
    Heap(Vec<Option<AnalyzedRef>>),
}

impl SmallAnalyzed {
    #[inline]
    pub(super) fn as_slice(&self) -> &[Option<AnalyzedRef>] {
        match self {
            Self::Inline(a, n) => &a[..*n],
            Self::Heap(v) => v.as_slice(),
        }
    }
}

pub(super) type EmittedStamp = (usize, i32, i32, i32, usize, usize);

#[derive(Default)]
pub(super) struct EmittedFastCache {
    pub(super) stamp: EmittedStamp,
    emitted_tokens: Vec<String>,
    active_ids: Vec<u64>,
}

impl EmittedFastCache {
    pub(super) fn invalidate() {
        EMITTED_FAST_CACHE.with(|c| c.borrow_mut().stamp.0 = 0);
    }

    pub(super) fn sync(stp: EmittedStamp) {
        EMITTED_FAST_CACHE.with(|c| {
            let mut fc = c.borrow_mut();
            if fc.stamp != stp {
                *fc = Self {
                    stamp: stp,
                    ..Default::default()
                };
            }
        });
    }

    pub(super) fn tok(tok: &str, add_sz: Option<Option<usize>>) -> bool {
        EMITTED_FAST_CACHE.with(|c| match add_sz {
            None => c.borrow().emitted_tokens.iter().any(|t| t == tok),
            Some(sz) => {
                let mut fc = c.borrow_mut();
                fc.emitted_tokens.push(tok.to_string());
                if let Some(s) = sz {
                    fc.stamp.4 = s;
                }
                true
            }
        })
    }

    pub(super) fn active(id: u64, add_sz: Option<usize>) -> bool {
        EMITTED_FAST_CACHE.with(|c| match add_sz {
            None => c.borrow().active_ids.contains(&id),
            Some(sz) => {
                let mut fc = c.borrow_mut();
                fc.active_ids.push(id);
                fc.stamp.5 = sz;
                true
            }
        })
    }
}

#[derive(Default)]
pub(super) struct MergedShadowEntry {
    pub(super) host_attr: String,
    pub(super) scoped_text: String,
    pub(super) has_any_host_rules: bool,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum MergedKey {
    Small(u8, [u64; 4]),
    Large(Vec<u64>),
}

struct RawCssTemplate {
    expected_rules: u32,
    doc_lines: Vec<String>,
    host_parts: Vec<String>,
    host_key: String,
    shadow_scoped_lines: Vec<String>,
    shadow_scoped_text: String,
}

thread_local! {
    static ANALYZED_SHEET_CACHE: RefCell<HashMap<u64, Rc<AnalyzedSheet>>> =
        RefCell::new(HashMap::new());
    static MERGED_SHADOW_CACHE: RefCell<HashMap<MergedKey, Rc<MergedShadowEntry>>> =
        RefCell::new(HashMap::new());
    static RAW_CSS_CACHE: RefCell<HashMap<(String, String), Rc<RawCssTemplate>>> =
        RefCell::new(HashMap::new());
    static EMITTED_FAST_CACHE: RefCell<EmittedFastCache> =
        RefCell::new(EmittedFastCache::default());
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

fn build_raw_css_template(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_css: &str,
    rules_len: u32,
    base_url_opt: Option<&str>,
) -> Option<RawCssTemplate> {
    let items = scan_css(raw_css);
    if items.len() != rules_len as usize {
        return None;
    }
    let (mut doc_lines, mut host_parts, mut shadow_scoped_lines) = (
        Vec::with_capacity(items.len()),
        Vec::new(),
        Vec::with_capacity(items.len()),
    );
    for it in &items {
        if !it.block || it.head.is_empty() || it.body.contains("/*") {
            return None;
        }
        let mut t = if it.head.starts_with('@') {
            if !is_clean_at_cond(&it.head) || contains_ascii_ci(&it.body, b":host") {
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
            if it.head.contains('|')
                || it.body.contains('{')
                || it.body.contains('}')
                || (contains_ascii_ci(&it.head, b":host") && !it.head.contains(":host"))
            {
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
        if contains_bare_host(&t) {
            host_parts.push(t.clone());
        } else {
            shadow_scoped_lines.push(t.clone());
        }
        doc_lines.push(t);
    }
    let host_key = host_parts.join("\n");
    let shadow_scoped_text = dedup_rev_join(shadow_scoped_lines.iter().rev().map(String::as_str));
    Some(RawCssTemplate {
        expected_rules: rules_len,
        doc_lines,
        host_parts,
        host_key,
        shadow_scoped_lines,
        shadow_scoped_text,
    })
}

pub(super) fn adopted_cache_get_rust(
    scope: &mut v8::PinScope<'_, '_>,
    epoch: i32,
    host_seq: i32,
    sheet: Local<'_, v8::Object>,
) -> Option<AnalyzedRef> {
    let id = priv_get(scope, sheet, PRIV_ADOPTED_SHEET_CACHE)?.number_value(scope)? as u64;
    let entry = ANALYZED_SHEET_CACHE.with(|c| c.borrow().get(&id).cloned())?;
    if entry.epoch != epoch || (!entry.token.is_empty() && host_seq == 0) {
        return None;
    }
    Some((id, entry))
}

pub(super) fn adopted_cache_set_rust(
    scope: &mut v8::PinScope<'_, '_>,
    sheet: Local<'_, v8::Object>,
    analysis: AnalyzedSheet,
) -> AnalyzedRef {
    let id = NEXT_SHEET_ANALYSIS_ID.fetch_add(1, Ordering::Relaxed);
    let rc = Rc::new(analysis);
    ANALYZED_SHEET_CACHE.with(|c| {
        let mut map = c.borrow_mut();
        if map.len() >= 1024 {
            map.clear();
        }
        map.insert(id, Rc::clone(&rc));
    });
    let id_v: Local<v8::Value> = v8::Number::new(scope, id as f64).into();
    priv_set(scope, sheet, PRIV_ADOPTED_SHEET_CACHE, id_v);
    (id, rc)
}

pub(super) fn try_analyze_raw_css<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: &AdoptedCtx<'s>,
    sheet: Local<'_, v8::Object>,
    rules_len: u32,
    base_url_opt: Option<&str>,
    epoch: i32,
) -> Option<AnalyzedRef> {
    let raw_v = priv_get(scope, sheet, PRIV_RAW_REPLACE_CSS).filter(|v| v.is_string())?;
    let cache_key = (
        raw_v.to_rust_string_lossy(scope),
        base_url_opt.unwrap_or("").to_string(),
    );
    let tmpl = if let Some(hit) = RAW_CSS_CACHE.with(|c| c.borrow().get(&cache_key).cloned()) {
        hit
    } else {
        let rc = Rc::new(build_raw_css_template(
            scope,
            ctx.global,
            &cache_key.0,
            rules_len,
            base_url_opt,
        )?);
        RAW_CSS_CACHE.with(|c| {
            let mut m = c.borrow_mut();
            if m.len() >= 128 {
                m.clear();
            }
            m.insert(cache_key, Rc::clone(&rc));
        });
        rc
    };
    if tmpl.expected_rules != rules_len {
        return None;
    }
    let (token, shadow_host_lines) = if tmpl.host_key.is_empty() {
        (String::new(), Vec::new())
    } else {
        let tok = adopted_token_for_host_rules(scope, ctx, &tmpl.host_key);
        let lines = if tok.is_empty() {
            Vec::new()
        } else {
            let scope_sel = format!("[data-diting-css-host~=\"{tok}\"]");
            tmpl.host_parts
                .iter()
                .map(|t| replace_bare_host(t, &scope_sel))
                .collect()
        };
        (tok, lines)
    };
    Some(adopted_cache_set_rust(
        scope,
        sheet,
        AnalyzedSheet {
            epoch,
            token,
            doc_lines: tmpl.doc_lines.clone(),
            shadow_host_lines,
            shadow_scoped_lines: tmpl.shadow_scoped_lines.clone(),
            shadow_scoped_text: tmpl.shadow_scoped_text.clone(),
        },
    ))
}

pub(super) fn adopted_merged_shadow(analyzed: &[Option<AnalyzedRef>]) -> Rc<MergedShadowEntry> {
    let count = analyzed.iter().flatten().count();
    if count == 0 {
        return Rc::new(MergedShadowEntry::default());
    }
    let key = if count <= 4 {
        let mut small = [0u64; 4];
        for (i, (id, _)) in analyzed.iter().flatten().enumerate() {
            small[i] = *id;
        }
        MergedKey::Small(count as u8, small)
    } else {
        MergedKey::Large(analyzed.iter().flatten().map(|(id, _)| *id).collect())
    };
    if let Some(hit) = MERGED_SHADOW_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }
    let (mut tokens, mut seen_tok, mut non_empty, mut single_scoped) =
        (Vec::new(), HashSet::new(), 0usize, "");
    for (_, info) in analyzed.iter().flatten() {
        if !info.token.is_empty() && seen_tok.insert(info.token.as_str()) {
            tokens.push(info.token.as_str());
        }
        if !info.shadow_scoped_text.is_empty() {
            non_empty += 1;
            single_scoped = info.shadow_scoped_text.as_str();
        }
    }
    let scoped_text = match non_empty {
        0 => String::new(),
        1 => single_scoped.to_string(),
        _ => dedup_rev_join(
            analyzed
                .iter()
                .rev()
                .flatten()
                .flat_map(|(_, i)| i.shadow_scoped_lines.iter().rev().map(String::as_str)),
        ),
    };
    let rc = Rc::new(MergedShadowEntry {
        has_any_host_rules: !tokens.is_empty(),
        host_attr: tokens.join(" "),
        scoped_text,
    });
    MERGED_SHADOW_CACHE.with(|c| {
        let mut m = c.borrow_mut();
        if m.len() >= 128 {
            m.clear();
        }
        m.insert(key, Rc::clone(&rc));
    });
    rc
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_runtime::vm::Vm;

    #[test]
    fn raw_css_template_handles_lit_sheets_and_bails_on_special_rules() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let lit_media = "button{margin:0;padding:0}@media screen and (-webkit-min-device-pixel-ratio:0){.toggle-all,li .toggle{background:0 0}li .toggle{height:40px}}@media (max-width:430px){.footer{height:50px}}";
            let t1 = build_raw_css_template(scope, global, lit_media, 3, None)
                .expect("Lit @media sheet hits fast path");
            assert_eq!(t1.doc_lines.len(), 3);
            assert!(t1.host_key.is_empty());
            assert_eq!(t1.shadow_scoped_lines.len(), 3);

            let lit_host = r#":host{display:block}:host([data-priority="0"]) > li{--p:red}.a{background-image:url(data:image/svg+xml;utf8,%3Csvg/%3E)}"#;
            let t2 = build_raw_css_template(scope, global, lit_host, 3, None)
                .expect("Lit :host + data url sheet hits fast path");
            assert_eq!(t2.doc_lines.len(), 3);
            assert_eq!(t2.host_parts.len(), 1);
            assert_eq!(t2.shadow_scoped_lines.len(), 2);
            assert!(t2.shadow_scoped_text.contains(r#":host([data-priority="0"])"#));

            // Rule count mismatch (e.g. invalid rule dropped by replaceSync) -> bail out.
            assert!(build_raw_css_template(scope, global, lit_host, 2, None).is_none());
            // @keyframes / @import / CSS nesting / body comment / uppercase :HOST -> bail out.
            assert!(
                build_raw_css_template(scope, global, "@keyframes a { from { opacity: 0 } }", 1, None)
                    .is_none()
            );
            assert!(
                build_raw_css_template(scope, global, "@import url(a.css); .a { color: red }", 1, None)
                    .is_none()
            );
            assert!(
                build_raw_css_template(scope, global, ".a { .b { color: red } }", 1, None)
                    .is_none()
            );
            assert!(
                build_raw_css_template(scope, global, ".a { /* c */ color: red }", 1, None)
                    .is_none()
            );
            assert!(
                build_raw_css_template(scope, global, ":HOST { display: block }", 1, None)
                    .is_none()
            );
        });
    }

    #[test]
    fn try_analyze_raw_css_caches_across_sheets_and_invalidates_on_resync() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let state = v8::Object::new(scope);
            let tok_map = v8::Map::new(scope);
            crate::webidl::fetch::blob_form::set_prop(
                scope,
                state,
                "hostGroupTokens",
                tok_map.into(),
            );
            crate::webidl::core::v8_util::set_prop_i32(scope, state, "hostSeq", 0);
            let ctx = AdoptedCtx::new(scope, global, state);

            let lit_css = r#":host{display:block}li{position:relative;font-size:24px}.toggle+label{background-image:url(data:image/svg+xml;utf8,%3Csvg/%3E)}:host(:last-child) .editing{margin-bottom:-1px}"#;
            let raw_js: Local<v8::Value> =
                crate::webidl::fetch::blob_form::v8_str(scope, lit_css).into();

            // Sheet 1 (cold RAW_CSS_CACHE): builds RawCssTemplate and assigns host token s1.
            let sh1 = v8::Object::new(scope);
            priv_set(scope, sh1, PRIV_RAW_REPLACE_CSS, raw_js);
            let (id1, a1) = try_analyze_raw_css(scope, &ctx, sh1, 4, None, 1)
                .expect("sheet 1 hits raw CSS path");
            assert_eq!(a1.token, "s1");
            assert_eq!(a1.shadow_host_lines.len(), 1);
            assert!(a1.shadow_host_lines[0].contains("[data-diting-css-host~=\"s1\"]"));
            assert_eq!(a1.shadow_scoped_lines.len(), 3);
            assert!(a1.shadow_scoped_text.contains(":host(:last-child)"));

            // Sheet 2 (warm RAW_CSS_CACHE hit, simulating next Speedometer iteration): reuses same token & lines.
            let sh2 = v8::Object::new(scope);
            priv_set(scope, sh2, PRIV_RAW_REPLACE_CSS, raw_js);
            let (id2, a2) = try_analyze_raw_css(scope, &ctx, sh2, 4, None, 1)
                .expect("sheet 2 hits warm RAW_CSS_CACHE");
            assert_ne!(id1, id2);
            assert_eq!(a2.token, a1.token);
            assert_eq!(a2.shadow_host_lines, a1.shadow_host_lines);
            assert_eq!(a2.shadow_scoped_text, a1.shadow_scoped_text);

            // Clearing PRIV_RAW_REPLACE_CSS (as insertRule / deleteRule / _cssomChanged does) disables raw fast path.
            crate::webidl::core::v8_util::priv_delete(scope, sh1, PRIV_RAW_REPLACE_CSS);
            assert!(try_analyze_raw_css(scope, &ctx, sh1, 4, None, 1).is_none());
        });
    }
}
