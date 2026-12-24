//! On-demand pseudo-element style cascade (`::first-letter`, `::first-line`,
//! `::highlight(...)`, `::picker(select)`, `::checkmark`, `::picker-icon`,
//! `::backdrop`, `::file-selector-button`, `::marker`, `::placeholder`, etc.,
//! plus fallback for nonexistent/`display: none` `::before` and `::after`).
//!
//! Computes the pseudo-element's cascaded `ComputedStyle` (including custom
//! properties and `var()` substitution inheriting from the originating element)
//! without generating extra layout boxes.

#[cfg(feature = "screenshot")]
use diting_css::{cascade_element, ComputedStyle, Display, ParsedRule};
#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};

#[cfg(feature = "screenshot")]
use super::JsState;

#[cfg(feature = "screenshot")]
fn strip_named_pseudo<'a>(sel: &'a str, pseudo_raw: &str) -> Option<&'a str> {
    let t = sel.trim();
    let p_trim = pseudo_raw.trim();
    if p_trim.is_empty() {
        return None;
    }
    let p_low = p_trim.to_ascii_lowercase();
    // Functional pseudos whose argument is a case-sensitive custom-ident
    // (`::highlight(<ident>)`, `::view-transition-{group,image-pair,old,new}(<ident>)`).
    for fn_prefix in [
        "::highlight",
        "::view-transition-group",
        "::view-transition-image-pair",
        "::view-transition-old",
        "::view-transition-new",
    ] {
        if p_low.starts_with(fn_prefix)
            && p_trim.as_bytes().get(fn_prefix.len()) == Some(&b'(')
            && p_trim.ends_with(')')
        {
            let want_id = p_trim[fn_prefix.len() + 1..p_trim.len() - 1].trim();
            let lp = t.rfind('(')?;
            if !t.ends_with(')') || lp < fn_prefix.len() {
                return None;
            }
            let fn_start = lp - fn_prefix.len();
            if !t[fn_start..lp].eq_ignore_ascii_case(fn_prefix) {
                return None;
            }
            let got_id = t[lp + 1..t.len() - 1].trim();
            if got_id != want_id {
                return None;
            }
            let base = t[..fn_start].trim();
            return Some(if base.is_empty() { "*" } else { base });
        }
    }
    // Single-colon legacy syntax allowed for ::before, ::after, ::first-letter, ::first-line.
    let single_colon = match p_low.as_str() {
        "::before" | ":before" => Some(":before"),
        "::after" | ":after" => Some(":after"),
        "::first-letter" | ":first-letter" => Some(":first-letter"),
        "::first-line" | ":first-line" => Some(":first-line"),
        _ => None,
    };
    let double_colon = if p_low.starts_with("::") {
        p_low.as_str()
    } else {
        match p_low.strip_prefix(':')? {
            "before" => "::before",
            "after" => "::after",
            "first-letter" => "::first-letter",
            "first-line" => "::first-line",
            _ => return None,
        }
    };
    for suf in [Some(double_colon), single_colon].into_iter().flatten() {
        if t.len() >= suf.len()
            && t.as_bytes()[t.len() - suf.len()..].eq_ignore_ascii_case(suf.as_bytes())
        {
            // Avoid matching `:before` inside `::before` as a single colon leaving trailing `:`.
            let before_suf = &t[..t.len() - suf.len()];
            if !suf.starts_with("::") && before_suf.ends_with(':') {
                continue;
            }
            let base = before_suf.trim();
            return Some(if base.is_empty() { "*" } else { base });
        }
    }
    None
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::strip_named_pseudo;

    #[test]
    fn strip_first_pseudo_handles_multibyte_utf8_selectors_without_panicking() {
        assert_eq!(strip_named_pseudo(".a中中中中中", "::first-letter"), None);
        assert_eq!(strip_named_pseudo(".a中中中中中", "::first-line"), None);
        assert_eq!(
            strip_named_pseudo(".标题::first-letter", "::first-letter"),
            Some(".标题")
        );
        assert_eq!(
            strip_named_pseudo(" .段落:FIRST-LINE ", "::first-line"),
            Some(".段落")
        );
        assert_eq!(
            strip_named_pseudo("::first-letter", "::first-letter"),
            Some("*")
        );
        assert_eq!(
            strip_named_pseudo("#x::highlight(name)", "::highlight(name)"),
            Some("#x")
        );
        assert_eq!(
            strip_named_pseudo("#x::highlight(NAME)", "::highlight(name)"),
            None
        );
        assert_eq!(
            strip_named_pseudo("#s::picker(select)", "::picker(select)"),
            Some("#s")
        );
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn blockify_if_flex_or_grid_host(
    host_style: &ComputedStyle,
    pseudo_style: &mut ComputedStyle,
) {
    let host_blockifies = matches!(host_style.display, Some(Display::Flex | Display::Grid))
        || host_style.display_inline_flex
        || host_style.display_inline_grid;
    if !host_blockifies
        || pseudo_style.display == Some(Display::None)
        || pseudo_style.display_contents
    {
        return;
    }
    if matches!(
        pseudo_style.display,
        None | Some(Display::Inline | Display::InlineBlock)
    ) && !pseudo_style.display_inline_flex
        && !pseudo_style.display_inline_grid
        && !pseudo_style.display_inline_table
    {
        pseudo_style.display = Some(Display::Block);
    }
}

/// Cascade any named pseudo-element on-demand from cached document stylesheet
/// rules, inheriting from `host_style` (including its resolved custom properties).
#[cfg(feature = "screenshot")]
pub(super) fn resolve_first_pseudo_style(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    host_style: &ComputedStyle,
    pseudo_raw: &str,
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
            let Some(base_sel) = strip_named_pseudo(&part, pseudo_raw) else {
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
