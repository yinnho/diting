//! Pure-Rust CSS animation/transition candidate selector extraction backed by
//! `JsState::sheet_parse_cache` and `ParsedRule::has_animation_decl` /
//! `has_transition_decl`, eliminating lazy JS `CSSStyleSheet.cssRules`
//! materialization and `probe_el.matches(...)` loops on cold page loads.

#[cfg(feature = "screenshot")]
use std::collections::HashSet;

#[cfg(feature = "screenshot")]
use diting_css::ParsedRule;
#[cfg(feature = "screenshot")]
use diting_dom::DomTree;

#[cfg(feature = "screenshot")]
use super::JsState;
#[cfg(feature = "screenshot")]
use super::layout_run::sheet_cache;

#[cfg(feature = "screenshot")]
fn has_pseudo_element_selector(t: &str) -> bool {
    if t.contains("::") {
        return true;
    }
    let bytes = t.as_bytes();
    let pseudos: [&[u8]; 7] = [
        b"before",
        b"after",
        b"first-line",
        b"first-letter",
        b"marker",
        b"placeholder",
        b"selection",
    ];
    for i in 0..bytes.len() {
        if bytes[i] != b':' {
            continue;
        }
        let rest = &bytes[i + 1..];
        for p in pseudos {
            if rest.len() >= p.len() && rest[..p.len()].eq_ignore_ascii_case(p) {
                let next_is_word = rest
                    .get(p.len())
                    .is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_');
                if !next_is_word {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(feature = "screenshot")]
fn collect_from_rules(
    rules: &[ParsedRule],
    anim_seen: &mut HashSet<String>,
    trans_seen: &mut HashSet<String>,
    anim_out: &mut Vec<String>,
    trans_out: &mut Vec<String>,
) {
    for r in rules {
        let anim = r.has_animation_decl();
        let trans = r.has_transition_decl();
        if !anim && !trans {
            continue;
        }
        for one in diting_dom::split_top_level_commas_raw(&r.selector) {
            let t = one.trim();
            if t.is_empty() || has_pseudo_element_selector(t) {
                continue;
            }
            if diting_dom::selector::parse_selector(t).is_err() {
                continue;
            }
            if anim && anim_seen.insert(t.to_string()) {
                anim_out.push(t.to_string());
            }
            if trans && trans_seen.insert(t.to_string()) {
                trans_out.push(t.to_string());
            }
        }
    }
}

/// Extract `(anim_selector_list, transition_selector_list)` for the document's
/// light-tree stylesheets directly from `JsState::sheet_parse_cache` (populating
/// the cache on miss so the next style/layout pass reuses it with zero duplicate
/// CSS parsing).
#[cfg(feature = "screenshot")]
pub(super) fn extract_anim_candidate_selectors(
    gs: &JsState,
    dom: &DomTree,
) -> Option<(String, String)> {
    let env_sig = sheet_cache::env_signature(gs);
    let parsed = {
        let ext = gs.ext_sheets.borrow();
        let collected = sheet_cache::collect_light_sheets(gs, dom, &ext);
        if collected.pieces.is_empty() {
            return Some((String::new(), String::new()));
        }
        let reg_props_snap = gs.registered_props.borrow().clone();
        let css_content_hash = sheet_cache::hash_css_pieces(&collected.pieces, collected.css_bytes);
        let light_css_key = sheet_cache::light_css_cache_key(
            css_content_hash,
            collected.css_bytes,
            &reg_props_snap,
            &env_sig,
        );
        let cached = gs
            .sheet_parse_cache
            .borrow()
            .as_ref()
            .filter(|(k, _)| *k == light_css_key)
            .map(|(_, p)| p.clone());
        match cached {
            Some(p) => p,
            None => {
                let p = sheet_cache::parse_css_pieces(
                    &collected.pieces,
                    collected.css_bytes,
                    gs.viewport,
                    gs.media_type,
                    &gs.media_overrides,
                    &env_sig,
                    &reg_props_snap,
                );
                *gs.sheet_parse_cache.borrow_mut() = Some((light_css_key, p.clone()));
                p
            }
        }
    };

    let mut anim_seen = HashSet::new();
    let mut trans_seen = HashSet::new();
    let mut anim_out = Vec::new();
    let mut trans_out = Vec::new();
    collect_from_rules(
        &parsed.0,
        &mut anim_seen,
        &mut trans_seen,
        &mut anim_out,
        &mut trans_out,
    );
    for cr in &parsed.2 {
        collect_from_rules(
            &cr.rules,
            &mut anim_seen,
            &mut trans_seen,
            &mut anim_out,
            &mut trans_out,
        );
    }
    Some((anim_out.join(", "), trans_out.join(", ")))
}
