//! CSS Cascade `revert` / `revert-layer` resolution, font-size pre-pass with
//! revert support, and post-animation `var()` declaration re-application.

use crate::ParsedRule;
use crate::cascade::{CascadeCandidate, SHADOW_ENCAPSULATED_SPEC_BIT};
use crate::computed::ComputedStyle;
use crate::geom::{CssLength, DEFAULT_ROOT_FONT_SIZE, FontCtx};
use crate::layers;
use crate::len_parse::parse_font_size_len;
use crate::parsed_decl::{CssWideKeyword, ParsedDeclBlock, parse_declaration_block};

pub(crate) fn parse_font_size_with_math(raw: &str, parent_fonts: &FontCtx) -> Option<CssLength> {
    if let Some(d) = parse_font_size_len(raw) {
        return Some(d);
    }
    let t = raw.trim();
    if let Some(crate::geom::Length::Px(px)) =
        crate::calc::eval_math_call_with(t, parent_fonts, Some(parent_fonts.own))
        && px.is_finite()
        && px >= 0.0
    {
        return Some(CssLength::Px(px));
    }
    None
}

/// Last font-size declaration wins. Returns `(length, inherit)` — the
/// keyword `inherit` is not a CssLength, so it rides its own flag: an
/// author's explicit inherit must beat the UA default the blitz#940 rows
/// install for form controls.
pub(crate) fn last_font_size_decl_imp(
    block: &ParsedDeclBlock,
    parent_fonts: &FontCtx,
    want_imp: bool,
) -> (Option<CssLength>, bool) {
    let mut found = None;
    let mut inherit = false;
    for decl in block.decls() {
        if decl.name == "font-size" && decl.important == want_imp {
            if let Some(d) = parse_font_size_with_math(&decl.value, parent_fonts) {
                found = Some(d);
                inherit = false;
            } else if matches!(
                decl.css_wide,
                Some(CssWideKeyword::Inherit | CssWideKeyword::Unset)
            ) {
                found = None;
                inherit = true;
            } else if decl.css_wide == Some(CssWideKeyword::Initial) {
                found = Some(CssLength::Px(DEFAULT_ROOT_FONT_SIZE));
                inherit = false;
            }
        }
    }
    (found, inherit)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LayerKey {
    important: bool,
    encap: i8,
    layer: u32,
    inline: bool,
}

pub(crate) fn resolve_font_size_with_revert<'a>(
    candidates: &[CascadeCandidate<'a>],
    important_order: &[&CascadeCandidate<'a>],
    inline_block: Option<&'a ParsedDeclBlock>,
    parent_fonts: &FontCtx,
) -> (Option<CssLength>, bool) {
    let mut entries: Vec<(LayerKey, &'a str)> = Vec::new();
    let mut push = |lk: LayerKey, block: &'a ParsedDeclBlock, want_imp: bool| {
        if !block.has_font_size_or_all() {
            return;
        }
        for decl in block.decls() {
            if decl.important != want_imp {
                continue;
            }
            if decl.name == "font-size" || decl.name == "all" {
                entries.push((lk, decl.value.as_str()));
            }
        }
    };
    for c in candidates {
        push(
            LayerKey {
                important: false,
                encap: c.encap_rank,
                layer: c.layer_rank,
                inline: false,
            },
            c.block,
            false,
        );
    }
    if let Some(inline) = inline_block {
        push(
            LayerKey {
                important: false,
                encap: 0,
                layer: u32::MAX,
                inline: true,
            },
            inline,
            false,
        );
    }
    for c in important_order {
        push(
            LayerKey {
                important: true,
                encap: c.encap_rank,
                layer: c.layer_rank,
                inline: false,
            },
            c.block,
            true,
        );
    }
    if let Some(inline) = inline_block {
        push(
            LayerKey {
                important: true,
                encap: 0,
                layer: u32::MAX,
                inline: true,
            },
            inline,
            true,
        );
    }
    let mut killed = vec![false; entries.len()];
    for i in 0..entries.len() {
        let kw = entries[i].1.trim();
        if kw.eq_ignore_ascii_case("revert") {
            killed[i] = true;
            for item in killed.iter_mut().take(i) {
                *item = true;
            }
        } else if kw.eq_ignore_ascii_case("revert-layer") {
            killed[i] = true;
            let lk = entries[i].0;
            for j in 0..i {
                if entries[j].0 == lk {
                    killed[j] = true;
                }
            }
        }
    }
    let mut found = None;
    let mut inherit = false;
    for (i, (_, v)) in entries.into_iter().enumerate() {
        if killed[i] {
            continue;
        }
        let vt = v.trim();
        if let Some(d) = parse_font_size_with_math(vt, parent_fonts) {
            found = Some(d);
            inherit = false;
        } else if vt.eq_ignore_ascii_case("inherit") || vt.eq_ignore_ascii_case("unset") {
            found = None;
            inherit = true;
        } else if vt.eq_ignore_ascii_case("initial") {
            found = Some(CssLength::Px(DEFAULT_ROOT_FONT_SIZE));
            inherit = false;
        }
    }
    (found, inherit)
}

/// Whether a revert targeting `target` cancels an earlier declaration `earlier`.
fn revert_cancels_prop(earlier: &str, target: &str) -> bool {
    if earlier == target || target == "all" {
        return true;
    }
    match target {
        "margin" => matches!(
            earlier,
            "margin-top" | "margin-right" | "margin-bottom" | "margin-left"
        ),
        "padding" => matches!(
            earlier,
            "padding-top" | "padding-right" | "padding-bottom" | "padding-left"
        ),
        "inset" => matches!(earlier, "top" | "right" | "bottom" | "left"),
        "overflow" => matches!(earlier, "overflow-x" | "overflow-y"),
        "gap" => matches!(earlier, "row-gap" | "column-gap"),
        "flex" => matches!(earlier, "flex-grow" | "flex-shrink" | "flex-basis"),
        "border" => earlier.starts_with("border-"),
        "background" => earlier.starts_with("background-"),
        "font" => earlier.starts_with("font-") || earlier == "line-height",
        "outline" => earlier.starts_with("outline-"),
        _ => false,
    }
}

/// Expand basic box/two-axis shorthands during the revert pass so a longhand
/// `revert` / `revert-layer` (e.g. `margin: 10px; margin-top: revert-layer`)
/// only cancels that single longhand side.
fn push_expanded_decl(
    out: &mut Vec<(LayerKey, String, String)>,
    lk: LayerKey,
    name: String,
    val: String,
) {
    let t = val.trim();
    if matches!(name.as_str(), "margin" | "padding" | "inset")
        && !matches!(
            t.to_ascii_lowercase().as_str(),
            "initial" | "inherit" | "unset" | "revert" | "revert-layer"
        )
    {
        let parts: Vec<&str> = t.split_whitespace().collect();
        if (1..=4).contains(&parts.len()) {
            let (s0, s1, s2, s3) = match parts.len() {
                1 => (parts[0], parts[0], parts[0], parts[0]),
                2 => (parts[0], parts[1], parts[0], parts[1]),
                3 => (parts[0], parts[1], parts[2], parts[1]),
                _ => (parts[0], parts[1], parts[2], parts[3]),
            };
            let keys = match name.as_str() {
                "margin" => ["margin-top", "margin-right", "margin-bottom", "margin-left"],
                "padding" => [
                    "padding-top",
                    "padding-right",
                    "padding-bottom",
                    "padding-left",
                ],
                _ => ["top", "right", "bottom", "left"],
            };
            for (k, v) in keys.into_iter().zip([s0, s1, s2, s3]) {
                out.push((lk, k.to_string(), v.to_string()));
            }
            return;
        }
    }
    if name == "overflow"
        && !matches!(
            t.to_ascii_lowercase().as_str(),
            "initial" | "inherit" | "unset" | "revert" | "revert-layer"
        )
    {
        let parts: Vec<&str> = t.split_whitespace().collect();
        if (1..=2).contains(&parts.len()) {
            let x = parts[0];
            let y = parts.get(1).copied().unwrap_or(x);
            out.push((lk, "overflow-x".to_string(), x.to_string()));
            out.push((lk, "overflow-y".to_string(), y.to_string()));
            return;
        }
    }
    if name == "gap"
        && !matches!(
            t.to_ascii_lowercase().as_str(),
            "initial" | "inherit" | "unset" | "revert" | "revert-layer"
        )
    {
        let parts: Vec<&str> = t.split_whitespace().collect();
        if (1..=2).contains(&parts.len()) {
            let r = parts[0];
            let c = parts.get(1).copied().unwrap_or(r);
            out.push((lk, "row-gap".to_string(), r.to_string()));
            out.push((lk, "column-gap".to_string(), c.to_string()));
            return;
        }
    }
    out.push((lk, name, val));
}

pub(crate) fn apply_author_decls_with_revert(
    style: &mut ComputedStyle,
    candidates: &[CascadeCandidate<'_>],
    important_order: &[&CascadeCandidate<'_>],
    inline_block: Option<&ParsedDeclBlock>,
    fonts: &FontCtx,
    parent: Option<&ComputedStyle>,
) {
    let mut seq: Vec<(LayerKey, String, String)> = Vec::new();
    let custom_snapshot = style.custom.clone();
    let mut push_block = |lk: LayerKey, block: &ParsedDeclBlock, want_imp: bool| {
        if want_imp {
            if !block.has_important_decl() {
                return;
            }
        } else if !block.has_normal_decl() {
            return;
        }
        for decl in block.decls() {
            if decl.is_custom || decl.important != want_imp {
                continue;
            }
            let resolved = if decl.has_var {
                match crate::vars::substitute_vars(&decl.value, &custom_snapshot, 0) {
                    Some(sub) => sub,
                    None => "unset".to_string(),
                }
            } else {
                decl.value.clone()
            };
            push_expanded_decl(&mut seq, lk, decl.name.clone(), resolved);
        }
    };
    for c in candidates {
        push_block(
            LayerKey {
                important: false,
                encap: c.encap_rank,
                layer: c.layer_rank,
                inline: false,
            },
            c.block,
            false,
        );
    }
    if let Some(inline) = inline_block {
        push_block(
            LayerKey {
                important: false,
                encap: 0,
                layer: u32::MAX,
                inline: true,
            },
            inline,
            false,
        );
    }
    for c in important_order {
        push_block(
            LayerKey {
                important: true,
                encap: c.encap_rank,
                layer: c.layer_rank,
                inline: false,
            },
            c.block,
            true,
        );
    }
    if let Some(inline) = inline_block {
        push_block(
            LayerKey {
                important: true,
                encap: 0,
                layer: u32::MAX,
                inline: true,
            },
            inline,
            true,
        );
    }

    let mut killed = vec![false; seq.len()];
    for i in 0..seq.len() {
        let kw = seq[i].2.trim();
        if kw.eq_ignore_ascii_case("revert") {
            killed[i] = true;
            let target = seq[i].1.as_str();
            for j in 0..i {
                if revert_cancels_prop(&seq[j].1, target) {
                    killed[j] = true;
                }
            }
        } else if kw.eq_ignore_ascii_case("revert-layer") {
            killed[i] = true;
            let lk = seq[i].0;
            let target = seq[i].1.as_str();
            for j in 0..i {
                if seq[j].0 == lk && revert_cancels_prop(&seq[j].1, target) {
                    killed[j] = true;
                }
            }
        }
    }

    for (i, (_, name, val)) in seq.into_iter().enumerate() {
        if killed[i] {
            continue;
        }
        crate::apply_decl::apply_resolved_normal_decl(style, &name, &val, fonts, parent);
    }
}

/// Re-substitute all `var()`-bearing author declarations onto `style` after an
/// animated or transitioned `--*` custom property updates `style.custom`.
/// Skips properties listed in `skip_props` (directly animated by `@keyframes`).
#[allow(clippy::too_many_arguments)] // Cascade pass takes borrowed style, parent, registry, and var maps directly
pub fn reapply_var_decls(
    style: &mut ComputedStyle,
    rules: &[ParsedRule],
    matched: &[(usize, u32)],
    inline_css: Option<&str>,
    fonts: &FontCtx,
    parent: Option<&ComputedStyle>,
    skip_props: &[&str],
) {
    let mut blocks: Vec<(u8, u32, u32, usize, &ParsedDeclBlock)> =
        Vec::with_capacity(matched.len());
    for &(idx, raw_spec) in matched {
        let Some(rule) = rules.get(idx) else {
            continue;
        };
        let block = rule.decl_block();
        if !block.decls().iter().any(|d| !d.is_custom && d.has_var) {
            continue;
        }
        let encap = u8::from((raw_spec & SHADOW_ENCAPSULATED_SPEC_BIT) != 0);
        let spec = raw_spec & !SHADOW_ENCAPSULATED_SPEC_BIT;
        let layer_rank = layers::baked_rank(rule.layer);
        blocks.push((encap, layer_rank, spec, idx, block));
    }
    let inline_block = inline_css
        .filter(|s| {
            s.as_bytes()
                .windows(4)
                .any(|w| w.eq_ignore_ascii_case(b"var("))
        })
        .map(parse_declaration_block);
    if blocks.is_empty() && inline_block.is_none() {
        return;
    }
    blocks.sort_unstable_by_key(|&(e, l, s, i, _)| (e, l, s, i));
    let custom_snap = style.custom.clone();
    let mut apply_var_only = |block: &ParsedDeclBlock, want_imp: bool| {
        for decl in block.decls() {
            if decl.is_custom || !decl.has_var || decl.important != want_imp {
                continue;
            }
            if skip_props.contains(&decl.name.as_str()) {
                continue;
            }
            match crate::vars::substitute_vars_cow(&decl.value, &custom_snap, 0) {
                Some(v) => {
                    if !crate::apply_decl::apply_resolved_normal_decl(
                        style, &decl.name, &v, fonts, parent,
                    ) {
                        crate::apply_decl::apply_css_wide_keyword(
                            style, &decl.name, "unset", parent,
                        );
                    }
                }
                None => {
                    crate::apply_decl::apply_css_wide_keyword(style, &decl.name, "unset", parent);
                }
            }
        }
    };
    for &(_, _, _, _, b) in &blocks {
        apply_var_only(b, false);
    }
    if let Some(ref ib) = inline_block {
        apply_var_only(ib, false);
    }
    for &(_, _, _, _, b) in &blocks {
        apply_var_only(b, true);
    }
    if let Some(ref ib) = inline_block {
        apply_var_only(ib, true);
    }
}
