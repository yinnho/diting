//! Pure-Rust CSS animation/transition candidate selector extraction backed by
//! `JsState::sheet_parse_cache` and `ParsedRule::has_animation_decl` /
//! `has_transition_decl`, eliminating lazy JS `CSSStyleSheet.cssRules`
//! materialization and `probe_el.matches(...)` loops on cold page loads.

#[cfg(feature = "screenshot")]
use std::collections::{HashMap, HashSet};
#[cfg(feature = "screenshot")]
use std::hash::{Hash, Hasher};

#[cfg(feature = "screenshot")]
use diting_css::ParsedRule;
#[cfg(feature = "screenshot")]
use diting_dom::DomTree;
#[cfg(feature = "screenshot")]
use url::Url;

#[cfg(feature = "screenshot")]
use super::layout_run::{self, sheet_cache};
#[cfg(feature = "screenshot")]
use super::JsState;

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

/// Split a selector list on top-level commas (outside `(...)`, `[...]`, and quotes).
#[cfg(feature = "screenshot")]
fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut depth_paren = 0u32;
    let mut depth_brack = 0u32;
    let mut quote: u8 = 0;
    let mut escaped = false;
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if b == b'\\' {
            escaped = true;
            continue;
        }
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = b,
            b'(' => depth_paren = depth_paren.saturating_add(1),
            b')' => depth_paren = depth_paren.saturating_sub(1),
            b'[' => depth_brack = depth_brack.saturating_add(1),
            b']' => depth_brack = depth_brack.saturating_sub(1),
            b',' if depth_paren == 0 && depth_brack == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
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
        for one in split_top_level_commas(&r.selector) {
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
    let env_sig = format!(
        "{:?}|{:?}|{:?}",
        gs.viewport, gs.media_type, gs.media_overrides
    );
    let parsed = {
        let ext = gs.ext_sheets.borrow();
        let ext_map: &HashMap<String, String> = &ext;
        let mut pieces: Vec<sheet_cache::CssPiece<'_>> = Vec::new();
        let mut css_bytes = 0usize;
        let els = sheet_cache::collect_style_and_link_elements(dom);
        let mut doc_base: Option<Option<Url>> = None;
        if !els.is_empty() {
            let mut preferred_title: Option<String> = None;
            for el in els {
                let meta = dom.with_node(el, |n| {
                    let tag = n.as_element()?.local.to_ascii_lowercase();
                    if &*tag == "link" && n.get_attribute("disabled").is_some() {
                        return None;
                    }
                    Some((
                        tag,
                        n.get_attribute("rel").map(|v| v.to_ascii_lowercase()),
                        n.get_attribute("href").map(|v| v.to_string()),
                        n.get_attribute("media")
                            .map(str::trim)
                            .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("all"))
                            .map(|m| m.to_string()),
                        n.get_attribute("nonce").map(|v| v.to_string()),
                        n.get_attribute("title")
                            .filter(|t| !t.is_empty())
                            .map(|t| t.to_string()),
                    ))
                });
                let Some((tag, rel, href, media, nonce, title)) = meta.flatten() else {
                    continue;
                };
                match &*tag {
                    "style" => {
                        let edited = ext_map
                            .get(&format!("\u{0}style:{}", el.raw()))
                            .and_then(|v| v.strip_prefix('\u{2}'));
                        if let Some(ref t) = title {
                            if preferred_title.is_none() {
                                preferred_title = Some(t.clone());
                            } else if preferred_title.as_deref() != Some(t.as_str())
                                && edited.is_none()
                            {
                                continue;
                            }
                        }
                        match edited {
                            Some(ed) => {
                                sheet_cache::push_sheet(
                                    &mut pieces,
                                    &mut css_bytes,
                                    std::borrow::Cow::Borrowed(ed),
                                    media,
                                );
                            }
                            None => {
                                let raw_css = dom.text_content(el);
                                let csp_ok = {
                                    let csp = gs.csp.borrow();
                                    csp.is_empty()
                                        || csp.allows_inline_style(&raw_css, nonce.as_deref())
                                };
                                if csp_ok {
                                    sheet_cache::push_sheet(
                                        &mut pieces,
                                        &mut css_bytes,
                                        std::borrow::Cow::Owned(raw_css),
                                        media,
                                    );
                                }
                            }
                        }
                    }
                    "link" => {
                        let has_sheet = rel
                            .as_deref()
                            .is_some_and(|r| r.split_ascii_whitespace().any(|t| t == "stylesheet"));
                        if !has_sheet {
                            continue;
                        }
                        let is_alt = rel
                            .as_deref()
                            .is_some_and(|r| r.split_ascii_whitespace().any(|t| t == "alternate"));
                        let explicitly_enabled = ext_map
                            .get(&format!("\u{0}link_en:{}", el.raw()))
                            .is_some_and(|v| v == "1");
                        if !is_alt && !explicitly_enabled {
                            if let Some(ref t) = title {
                                if preferred_title.is_none() {
                                    preferred_title = Some(t.clone());
                                } else if preferred_title.as_deref() != Some(t.as_str()) {
                                    continue;
                                }
                            }
                        } else if is_alt && !explicitly_enabled {
                            continue;
                        }
                        if let Some(edited) = ext_map
                            .get(&format!("\u{0}link:{}", el.raw()))
                            .and_then(|v| v.strip_prefix('\u{2}'))
                        {
                            sheet_cache::push_sheet(
                                &mut pieces,
                                &mut css_bytes,
                                std::borrow::Cow::Borrowed(edited),
                                media,
                            );
                            continue;
                        }
                        let Some(href) = href.filter(|h| !h.is_empty()) else {
                            continue;
                        };
                        let base = doc_base
                            .get_or_insert_with(|| {
                                let doc_url = gs.document.url();
                                layout_run::sheet_base_url(dom, &doc_url)
                            })
                            .as_ref();
                        let abs = base.and_then(|b| b.join(&href).ok()).map(|u| u.to_string());
                        let Some(abs) = abs else { continue };
                        if let Some(body) = ext_map.get(&abs) {
                            sheet_cache::push_sheet(
                                &mut pieces,
                                &mut css_bytes,
                                std::borrow::Cow::Borrowed(body.as_str()),
                                media,
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(adopted) = ext_map.get("\u{0}adopted") {
            css_bytes += adopted.len();
            pieces.push(sheet_cache::CssPiece::Raw(adopted.as_str()));
        }
        if pieces.is_empty() {
            return Some((String::new(), String::new()));
        }
        let reg_props_snap = gs.registered_props.borrow().clone();
        let css_content_hash = sheet_cache::hash_css_pieces(&pieces, css_bytes);
        let light_css_key = {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            css_content_hash.hash(&mut hasher);
            css_bytes.hash(&mut hasher);
            reg_props_snap.hash(&mut hasher);
            env_sig.hash(&mut hasher);
            hasher.finish()
        };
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
                    &pieces,
                    css_bytes,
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
