//! On-demand `::first-letter` and `::first-line` pseudo-element style cascade
//! for `getComputedStyle(el, '::first-letter' | '::first-line')`.
//!
//! Computes the pseudo-element's cascaded `ComputedStyle` (including custom
//! properties and `var()` substitution inheriting from the originating element)
//! without generating extra layout boxes.

#[cfg(feature = "screenshot")]
use diting_css::{cascade_element, ComputedStyle, ParsedRule};
#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};

#[cfg(feature = "screenshot")]
use super::JsState;

#[cfg(feature = "screenshot")]
fn strip_first_pseudo(sel: &str, pseudo_kind: u8) -> Option<&str> {
    let t = sel.trim();
    let suffixes: &[&str] = match pseudo_kind {
        4 => &["::first-letter", ":first-letter"],
        5 => &["::first-line", ":first-line"],
        _ => return None,
    };
    for &suf in suffixes {
        if t.len() >= suf.len() && t[t.len() - suf.len()..].eq_ignore_ascii_case(suf) {
            let base = t[..t.len() - suf.len()].trim();
            return Some(if base.is_empty() { "*" } else { base });
        }
    }
    None
}

/// Cascade `::first-letter` (`pseudo_kind == 4`) or `::first-line`
/// (`pseudo_kind == 5`) on-demand from cached document stylesheet rules,
/// inheriting from `host_style` (including its resolved custom properties).
#[cfg(feature = "screenshot")]
pub(super) fn resolve_first_pseudo_style(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    host_style: &ComputedStyle,
    pseudo_kind: u8,
    viewport: (f32, f32),
) -> ComputedStyle {
    let guard = gs.sheet_parse_cache.borrow();
    let Some((_, parsed)) = guard.as_ref() else {
        return cascade_element(
            "span",
            dom,
            nid,
            &[],
            Some(host_style),
            None,
            diting_css::DEFAULT_ROOT_FONT_SIZE,
            viewport,
        );
    };
    let rules: &[ParsedRule] = &parsed.0;
    let mut matched: Vec<(&ParsedRule, u32)> = Vec::new();
    for rule in rules {
        let mut best_spec: Option<u32> = None;
        for part in diting_css::split_top_level_commas(&rule.selector) {
            let Some(base_sel) = strip_first_pseudo(&part, pseudo_kind) else {
                continue;
            };
            if dom.matches_selector(nid, base_sel).unwrap_or(false) {
                let spec = dom
                    .compile_rule_selector(base_sel)
                    .map(|c| c.specificity())
                    .unwrap_or(0)
                    .saturating_add(1);
                best_spec = Some(best_spec.map_or(spec, |prev| prev.max(spec)));
            }
        }
        if let Some(spec) = best_spec {
            matched.push((rule, spec));
        }
    }
    let root_fs = gs
        .style_cache
        .borrow()
        .as_ref()
        .and_then(|(_, m)| {
            super::dom_style::root_html_node(dom, dom.document(), m)
                .and_then(|r| m.get(&r))
                .and_then(|s| s.font_size)
        })
        .unwrap_or(diting_css::DEFAULT_ROOT_FONT_SIZE);
    cascade_element(
        "span",
        dom,
        nid,
        &matched,
        Some(host_style),
        None,
        root_fs,
        viewport,
    )
}
