//! Per-element cascade: UA defaults, author rules, inline style.
//!
//! `cascade_element` stays re-exported from the crate root. This module
//! names the declaration applier, the UA defaults, and the length resolver.

use crate::apply_decl::{scheme_dark_of, Importance};
use crate::computed::ComputedStyle;
use crate::geom::{
    resolve_len, Color, CssLength, FontCtx, Length, LineHeightSpec, DEFAULT_ROOT_FONT_SIZE,
};
use crate::layers;
use crate::len_parse::{font_size_px, parse_font_size_len, CssF32};
use crate::props;
use crate::split_declarations;
use crate::style_kw::{Display, PositionMode, VerticalAlign, WhiteSpace};
use crate::text_align::TextDirection;
use crate::ua::{
    ua_border, ua_display, ua_font_family, ua_font_size, ua_font_weight, ua_list_style, ua_margin,
    ua_padding, ua_text_align, ua_text_decoration, ua_white_space,
};
use crate::ParsedRule;

// ---------------------------------------------------------------------------
// Cascade
// ---------------------------------------------------------------------------

/// High bit on a matched specificity word marking an inner shadow encapsulation
/// context (`:host` / `::slotted()` rules styling elements outside their shadow
/// root). Per CSS Cascade L4 §6.1, outer-context normal rules beat inner
/// `:host`/`::slotted` normal rules, while inner `!important` beats outer
/// `!important`.
pub const SHADOW_ENCAPSULATED_SPEC_BIT: u32 = 1 << 31;

/// One candidate: a compiled rule plus how strongly it applies.
struct CascadeCandidate<'a> {
    declarations: &'a str,
    specificity: u32,
    source_order: usize,
    layer_rank: u32,
    encap_rank: i8,
}

/// Compute the style for one element: UA defaults ← author rules (specificity,
/// then source order) ← inline style. Inherited properties (color, font-*,
/// text-align) fall back to the parent's computed values.
///
/// Read-only entry point: callers pass the tree, the element, its matched
/// rules (already filtered by the caller's selector matching), and the parent
/// style. This keeps the module decoupled from any particular matching
/// strategy while still locking ordering semantics.
/// `dir="auto"` directionality (#188-3, HTML §3.2.6): the first character
/// with a strong bidi class decides — an R/AL script (Hebrew, Arabic)
/// means rtl, an L script (Latin/Greek/Cyrillic) means ltr. The candidate
/// text is the control's value for input/textarea (live mirror first, then
/// the parsed default), else the element's text content. Weak characters
/// (digits, punctuation, whitespace) never decide; no strong character at
/// all falls back to ltr.
fn first_strong_direction(
    tree: &diting_dom::tree::DomTree,
    node_id: diting_dom::tree::NodeId,
    tag: &str,
) -> Option<TextDirection> {
    let candidate = if matches!(tag, "input" | "textarea") {
        tree.with_node(node_id, |n| {
            if tag == "input" {
                let ty = n.get_attribute("type").unwrap_or("text");
                if matches!(
                    ty.to_ascii_lowercase().as_str(),
                    "date"
                        | "month"
                        | "week"
                        | "time"
                        | "datetime-local"
                        | "number"
                        | "range"
                        | "color"
                        | "checkbox"
                        | "radio"
                        | "file"
                        | "image"
                ) {
                    return None;
                }
            }
            n.live_value()
                .map(|v| v.to_string())
                .or_else(|| n.get_attribute("value").map(|v| v.to_string()))
        })
        .flatten()
        .unwrap_or_default()
    } else {
        tree.text_content(node_id)
    };
    candidate.chars().find_map(strong_dir_of_char)
}

/// The bidi-class coarse half first-strong resolution needs: strong L vs
/// strong R/AL by script block. Everything else (digits, punctuation,
/// CJK — script-dependent under full UAX #9, but never decisive under the
/// HTML rule) reads neutral here.
fn strong_dir_of_char(c: char) -> Option<TextDirection> {
    match c {
        // L: Latin (+extended), Greek, Cyrillic.
        'A'..='Z'
        | 'a'..='z'
        | '\u{00C0}'..='\u{024F}'
        | '\u{0370}'..='\u{03FF}'
        | '\u{0400}'..='\u{04FF}' => Some(TextDirection::Ltr),
        // R/AL: Hebrew, Arabic (+supplement/presentation forms), Syriac.
        '\u{0590}'..='\u{05FF}'
        | '\u{0600}'..='\u{06FF}'
        | '\u{0700}'..='\u{077F}'
        | '\u{FB1D}'..='\u{FB4F}'
        | '\u{FB50}'..='\u{FDFF}'
        | '\u{FE70}'..='\u{FEFF}' => Some(TextDirection::Rtl),
        _ => None,
    }
}

/// Each rule's cascade layer rank as `cascade_element` will read it. The
/// rank table is per-thread parse state, so a memo of cascade output keys
/// on these alongside the rules themselves.
pub fn rule_layer_ranks(rules: &[ParsedRule]) -> Vec<u32> {
    rules.iter().map(|r| layers::baked_rank(r.layer)).collect()
}

#[allow(clippy::too_many_arguments)]
pub fn cascade_element(
    tag: &str,
    tree: &diting_dom::tree::DomTree,
    node_id: diting_dom::tree::NodeId,
    matched_rules: &[(&ParsedRule, u32)],
    parent: Option<&ComputedStyle>,
    inline_css: Option<&str>,
    root_font_size: f32,
    viewport: (f32, f32),
) -> ComputedStyle {
    let is_html_ns = tree
        .with_node(node_id, |n| {
            n.as_element()
                .is_none_or(|e| &*e.ns == "http://www.w3.org/1999/xhtml")
        })
        .unwrap_or(true);
    let init_disp = if tag == "noscript" && !is_html_ns {
        Display::Inline
    } else {
        ua_display(tag)
    };
    let mut style = ComputedStyle {
        display: Some(init_disp),
        display_from_ua: true,
        font_weight: ua_font_weight(tag),
        text_align: ua_text_align(tag),
        list_style_type: ua_list_style(tag),
        ..Default::default()
    };
    // HTML UA & presentational hints:
    // - `dialog:not([open]), [popover]:not(:popover-open):not(dialog[open]) { display: none }`
    // - `[hidden]:not([hidden="until-found" i]) { display: none }`
    // - `[hidden="until-found" i] { content-visibility: hidden }`
    // Seeded before author rules so author `display` / `content-visibility` can override.
    let is_dialog = tag.eq_ignore_ascii_case("dialog");
    let is_input = tag.eq_ignore_ascii_case("input");
    let is_audio = tag.eq_ignore_ascii_case("audio");
    let (
        has_open_attr,
        has_popover_attr,
        hidden_presentational,
        hidden_until_found,
        is_input_hidden,
        has_controls_attr,
    ) = tree
        .with_node(node_id, |n| {
            let hidden = n.get_attribute("hidden");
            let until_found = hidden.is_some_and(|v| v.trim().eq_ignore_ascii_case("until-found"));
            let input_hidden = is_input
                && n.get_attribute("type")
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("hidden"));
            (
                n.get_attribute("open").is_some(),
                n.get_attribute("popover").is_some(),
                hidden.is_some() && !until_found,
                until_found,
                input_hidden,
                is_audio && n.get_attribute("controls").is_some(),
            )
        })
        .unwrap_or((false, false, false, false, false, false));
    let closed_dialog = is_dialog && !has_open_attr;
    let closed_popover =
        has_popover_attr && !(is_dialog && has_open_attr) && !tree.is_popover_open(node_id);
    if closed_dialog || closed_popover || hidden_presentational {
        style.display = Some(Display::None);
    }
    if hidden_until_found {
        style.content_visibility = Some(crate::style_kw::ContentVisibility::Hidden);
    }
    if let Some((px, line)) = ua_border(tag) {
        style.border_width.top = Some(Length::Px(px));
        style.border_width.right = Some(Length::Px(px));
        style.border_width.bottom = Some(Length::Px(px));
        style.border_width.left = Some(Length::Px(px));
        style.border_style = Some(line);
        // The UA button border is the gray `buttonborder`, not currentColor
        // (which would paint black); the same value the FormRun shell uses,
        // so a <button> and an <input type=button> read as one control.
        if tag == "button" {
            style.border_color = Some(Color(118, 118, 118, 255));
        }
    }

    // Inherited defaults from parent BEFORE author rules (author overrides).
    if let Some(parent) = parent {
        style.parent_blockifies = if parent.display_contents {
            parent.parent_blockifies
        } else {
            matches!(parent.display, Some(Display::Flex | Display::Grid))
        };
        style.color = parent.color;
        style.color_modern = parent.color_modern;
        // The ancestor-resolved used scheme (#18): a root `color-scheme:dark`
        // flips descendants' light-dark() branches.
        style.scheme_dark_hint = scheme_dark_of(parent);
        style.font_size = parent.font_size;
        // font-family inherits like the spec: the closest ancestor that
        // names a stack wins. `or` is enough because a child without its
        // own declaration carries None here.
        style.font_family = parent.font_family.clone();
        style.font_weight = style.font_weight.or(parent.font_weight);
        style.font_style = style.font_style.or(parent.font_style);
        style.font_stretch = style.font_stretch.or(parent.font_stretch);
        // `.or` (not overwrite): the element's own UA declaration beats an
        // inherited value — a th stays centered inside a text-align:right
        // ancestor, matching every browser UA sheet.
        style.text_align = style.text_align.or(parent.text_align);
        // direction inherits the same way (#188-3): an ancestor's rtl
        // flows down until an element declares its own.
        style.direction = style.direction.or(parent.direction);
        // scrollbar-color inherits (css-scrollbars-1).
        style.scrollbar_color = style.scrollbar_color.or(parent.scrollbar_color);
        // text-align-last inherits (css-text-3); no UA sheet declares it,
        // so a plain `.or` is the whole rule (#214).
        style.text_align_last = style.text_align_last.or(parent.text_align_last);
        // list-style-type inherits, with the element's own UA declaration
        // beating the inherited value — a nested <ol> stays decimal inside
        // a disc <ul>.
        style.list_style_type = style.list_style_type.or(parent.list_style_type);
        // Number keeps its multiplier for descendants (spec computed value);
        // Px inherits as absolute px — both copy straight through.
        style.line_height = parent.line_height;
        // Same inherited posture as text_align above: the element's own UA
        // declaration beats an inherited value, author rules below re-declare.
        style.word_spacing = style.word_spacing.or(parent.word_spacing);
        // white-space and text-transform inherit; the element's own declaration wins.
        style.white_space = style.white_space.or(parent.white_space);
        style.text_transform = style.text_transform.or(parent.text_transform);
        // font-variant-caps inherits (small-caps synthesis flows down).
        style.font_variant_caps = style.font_variant_caps.or(parent.font_variant_caps);
        style.font_variant_alternates = style
            .font_variant_alternates
            .or_else(|| parent.font_variant_alternates.clone());
        style.font_variant_emoji = style.font_variant_emoji.or(parent.font_variant_emoji);
        style.font_variant_position = style.font_variant_position.or(parent.font_variant_position);
        style.overflow_wrap = style.overflow_wrap.or(parent.overflow_wrap);
        style.white_space_collapse = style.white_space_collapse.or(parent.white_space_collapse);
        style.writing_mode = style.writing_mode.or(parent.writing_mode);
        // `quotes` inherits so a pseudo's open-quote picks up an ancestor's
        // declared pairs.
        style.quotes = style.quotes.or(parent.quotes.clone());
        // text-shadow inherits the whole layer list (blitz#271 family) —
        // like color, author rules below re-declare per element.
        style.text_shadow = parent.text_shadow.clone();
        // zoom inherits computed (Chrome semantics, #120): a wrapper's
        // zoom covers every descendant until one declares its own.
        style.zoom = parent.zoom;
        // Custom properties inherit computed (already-substituted-where-
        // possible) values; author rules below may re-declare per element.
        style.custom = props::inherit_custom(&parent.custom);
        // lang inherits computed (the nearest ancestor's attribute, #139);
        // the element's own attribute read below overrides.
        style.lang = parent.lang.clone();
        style.visibility = parent.visibility;
        style.pointer_events_none = parent.pointer_events_none;
    }
    // #139 (Han unification): the element's own lang/xml:lang attribute
    // wins over the inherited one; neither present keeps the parent's
    // language. Attribute-driven, never declared by author rules.
    if let Some(own) = tree
        .with_node(node_id, |n| {
            n.get_attribute("lang")
                .or_else(|| n.get_attribute("xml:lang"))
                .map(std::sync::Arc::<str>::from)
        })
        .flatten()
    {
        style.lang = Some(own);
    }
    // UA per-tag family/colors AFTER inherited defaults (an element's own
    // UA declaration beats an inherited value — same posture as text_align
    // above) and BEFORE author rules (author declarations override). mark is
    // yellow-on-black in every browser UA sheet; code/kbd/samp/tt are
    // monospace (obscura#936 table).
    if tag == "mark" {
        style.background_color = Some(Color(255, 255, 0, 255));
        style.color = Some(Color(0, 0, 0, 255));
    }
    if let Some(family) = ua_font_family(tag) {
        style.font_family = Some(family.to_string());
    }
    // UA line-height for form controls: `normal`, not inherited (Chromium
    // html.css; blitz#940 family). The form paint centers a control's run
    // as (h − lh)/2 inside its ~22px box, so an inherited body
    // { line-height: 3 } would push the label out of the field. Author
    // declarations below re-declare like every other slot here.
    if matches!(tag, "input" | "button" | "select" | "textarea") {
        style.line_height = Some(LineHeightSpec::Normal);
    }
    // UA decorations ride the same slot. The link rule is `a:-webkit-any-link`
    // upstream — an <a> without href is a named anchor and stays plain.
    let linked_anchor = tag == "a"
        && tree
            .with_node(node_id, |n| n.get_attribute("href").is_some())
            .unwrap_or(false);
    if let Some(d) = ua_text_decoration(tag) {
        if !(tag == "a" && !linked_anchor) {
            style.text_decoration_line = Some(d);
        }
    }
    // UA link color (Chromium html.css `a:-webkit-any-link { color:
    // -webkit-link }` = rgb(0,0,238)). Same href gate as the underline;
    // author declarations below override. :visited purple stays untracked —
    // we keep no per-link visit history, and upstream limits :visited
    // styling to this same property anyway.
    if linked_anchor {
        style.color = Some(Color(0, 0, 238, 255));
    }
    // UA `:focus-visible { outline: auto; }`: author rules below override.
    if let Some(st) = crate::ua::ua_focus_visible_outline(tree.is_focus_visible(node_id)) {
        style.outline_style = Some(st);
    }
    // HTML §15.3.5 bidi rendering: `input[type="tel" i]:dir(ltr) { direction: ltr; }`.
    if tag == "input" {
        let is_tel = tree
            .with_node(node_id, |n| {
                n.get_attribute("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("tel"))
            })
            .unwrap_or(false);
        if is_tel && !diting_dom::selector::resolved_dir_rtl(tree, node_id) {
            style.direction = Some(crate::TextDirection::Ltr);
        }
    }
    // UA baseline shifts (Chromium html.css: `sub { vertical-align: sub }`,
    // `sup { vertical-align: super }`); font-size: smaller already rides the
    // ua_font_size table. Author declarations below override.
    match tag {
        "sub" => style.vertical_align = Some(VerticalAlign::Sub),
        "sup" => style.vertical_align = Some(VerticalAlign::Super),
        _ => {}
    }
    // UA white-space (the preformatted group). Runs after inheritance, so a
    // plain `<pre>` inherits normal, then the UA default fills None — author
    // declarations still win.
    if let Some(ws) = ua_white_space(tag) {
        style.white_space = style.white_space.or(Some(ws));
    }

    // Author rules: sort by (encap_rank, layer_rank, specificity, source order)
    // ascending, apply in order so later/higher-specificity wins per property.
    let mut candidates: Vec<CascadeCandidate> = matched_rules
        .iter()
        .enumerate()
        .map(|(order, (rule, spec))| CascadeCandidate {
            declarations: &rule.declarations,
            specificity: *spec & !SHADOW_ENCAPSULATED_SPEC_BIT,
            source_order: order,
            layer_rank: layers::baked_rank(rule.layer),
            encap_rank: if (*spec & SHADOW_ENCAPSULATED_SPEC_BIT) != 0 {
                -1
            } else {
                0
            },
        })
        .collect();
    candidates.sort_by_key(|c| (c.encap_rank, c.layer_rank, c.specificity, c.source_order));
    // !important inverts encapsulation context and layer order.
    let mut important_order: Vec<&CascadeCandidate> = candidates.iter().collect();
    important_order.sort_by_key(|c| {
        (
            std::cmp::Reverse(c.encap_rank),
            std::cmp::Reverse(c.layer_rank),
            c.specificity,
            c.source_order,
        )
    });

    // Font-size pre-pass: CSS computes font-size before every other
    // property (regardless of declaration order within a block), because
    // em lengths elsewhere resolve against it. Walk the same winning order
    // (sorted candidates, then inline) and keep the last parseable
    // declaration, then fold em/% against the PARENT size and rem against
    // the root size. The UA heading size (h1 2em …) is the lowest-priority
    // candidate — author declarations win over it.
    let parent_fs = parent
        .and_then(|p| p.font_size)
        .unwrap_or(DEFAULT_ROOT_FONT_SIZE);
    let mut fs_decl: Option<CssLength> = None;
    let mut fs_inherit = false;
    let has_revert_any = candidates
        .iter()
        .any(|c| contains_revert_ci(c.declarations))
        || inline_css.is_some_and(contains_revert_ci);
    if !has_revert_any {
        for candidate in &candidates {
            let (d, inherit) = last_font_size_decl(candidate.declarations);
            if d.is_some() || inherit {
                fs_decl = d;
                fs_inherit = inherit;
            }
        }
        if let Some(inline) = inline_css {
            let (d, inherit) = last_font_size_decl(inline);
            if d.is_some() || inherit {
                fs_decl = d;
                fs_inherit = inherit;
            }
        }
    } else {
        let (d, inherit) = resolve_font_size_with_revert(&candidates, &important_order, inline_css);
        fs_decl = d;
        fs_inherit = inherit;
    }
    // An author's explicit `font-size: inherit` beats the UA default
    // (blitz#940: controls carry one); it rides a flag because the keyword
    // is not a CssLength the scan can return.
    let own_fs = if fs_inherit {
        parent_fs
    } else {
        fs_decl
            .or_else(|| ua_font_size(tag))
            .map(|d| font_size_px(d, parent_fs, root_font_size, viewport))
            .unwrap_or(parent_fs)
    };
    let own_fs = crate::apply_visual::sanitize_font_size(own_fs, parent_fs);
    style.font_size = Some(own_fs);
    let fonts = FontCtx {
        own: own_fs,
        root: root_font_size,
        viewport_w: viewport.0,
        viewport_h: viewport.1,
    };

    // UA box defaults AFTER the fs pre-pass (em margins resolve against the
    // element's OWN font-size — h1's .67em × its 2em size) and BEFORE author
    // rules, so authored margin/padding overrides per side.
    if let Some(m) = ua_margin(tag) {
        let [t, r, b, l] = m.map(|side| resolve_len(side, &fonts));
        style.margin.top = style.margin.top.or(Some(t));
        style.margin.right = style.margin.right.or(Some(r));
        style.margin.bottom = style.margin.bottom.or(Some(b));
        style.margin.left = style.margin.left.or(Some(l));
    }
    if let Some(p) = ua_padding(tag) {
        let [t, r, b, l] = p.map(|side| resolve_len(side, &fonts));
        style.padding.top = style.padding.top.or(Some(t));
        style.padding.right = style.padding.right.or(Some(r));
        style.padding.bottom = style.padding.bottom.or(Some(b));
        style.padding.left = style.padding.left.or(Some(l));
    }
    // HTML UA rule: `dialog { position: absolute; }` and
    // `dialog:modal { position: fixed; inset: 0; max-width:
    // calc(100% - 6px - 2em); max-height: calc(100% - 6px - 2em); margin: auto;
    // overflow: auto; visibility: visible; }`.
    if tag == "dialog" {
        if tree.is_modal_dialog(node_id) {
            style.position = Some(PositionMode::Fixed);
            style.top = Some(Length::Px(0.0));
            style.right = Some(Length::Px(0.0));
            style.bottom = Some(Length::Px(0.0));
            style.left = Some(Length::Px(0.0));
            let inset_px = -(6.0 + 2.0 * fonts.own);
            style.max_width = Some(Length::Calc {
                percent: 100.0,
                px: inset_px,
            });
            style.max_height = Some(Length::Calc {
                percent: 100.0,
                px: inset_px,
            });
            style.margin.top = Some(Length::Auto);
            style.margin.right = Some(Length::Auto);
            style.margin.bottom = Some(Length::Auto);
            style.margin.left = Some(Length::Auto);
            style.overflow_x = Some(crate::style_kw::Overflow::Auto);
            style.overflow_y = Some(crate::style_kw::Overflow::Auto);
            style.visibility = Some(crate::style_kw::Visibility::Visible);
        } else {
            style.position = Some(PositionMode::Absolute);
        }
    }

    // Presentational attribute hint (blitz#507): the `height` attribute on
    // td/th/tr is a px height per the HTML spec (bare number). It slots
    // below every author declaration — the author candidates below apply
    // after this and win unconditionally — but fills the slot an author
    // rule never touched. HTML-email bar charts are bare
    // `<td height="55">` columns; without this they collapse to 0.
    if matches!(tag, "td" | "th" | "tr") {
        let attr_h = tree
            .with_node(node_id, |n| {
                n.get_attribute("height").and_then(|v| v.trim().css_f32())
            })
            .flatten();
        if let Some(h) = attr_h {
            style.height = Some(Length::Px(h));
        }
    }
    // The `width` attribute, td/th arm of the same hint family: a px width
    // (bare number) slotted below every author declaration. Fixed table
    // layout and the auto column maxima both read it off the computed
    // style, so a bare `<td width="80">` pins its column with no CSS.
    if matches!(tag, "td" | "th") {
        let attr_w = tree
            .with_node(node_id, |n| {
                n.get_attribute("width").and_then(|v| v.trim().css_f32())
            })
            .flatten();
        if let Some(w) = attr_w {
            style.width = Some(Length::Px(w));
        }
    }
    // valign attribute (blitz#508), same hint slot: fills vertical_align
    // below every author declaration, so `td { vertical-align: top }`
    // outranks valign="middle" like in a real browser. middle (and unknown
    // values) stay None — the alignment site's UA default is middle anyway.
    if matches!(tag, "td" | "th") {
        let attr_va = tree
            .with_node(node_id, |n| {
                n.get_attribute("valign")
                    .map(|v| v.trim().to_ascii_lowercase())
            })
            .flatten()
            .and_then(|v| match v.as_str() {
                "top" => Some(VerticalAlign::Top),
                "bottom" => Some(VerticalAlign::Bottom),
                _ => None,
            });
        if attr_va.is_some() {
            style.vertical_align = attr_va;
        }
    }
    // nowrap attribute (blitz#931), same hint slot: td[nowrap]/th[nowrap]
    // reads as white-space: nowrap — presence-based, matching the UA rule
    // `td[nowrap] { white-space: nowrap }`. Author CSS outranks it like
    // every hint here: the declarations below apply after and win.
    if matches!(tag, "td" | "th") {
        let attr_nw = tree
            .with_node(node_id, |n| n.get_attribute("nowrap").is_some())
            .unwrap_or(false);
        if attr_nw {
            style.white_space = Some(WhiteSpace::Nowrap);
        }
    }
    // dir attribute (#188-3, blitz#981), global-attribute arm of the hint
    // family: the content attribute maps to the direction property (HTML
    // "the dir attribute"), slotting below every author declaration like
    // the hints above — `dir="rtl"` loses to an author `direction: ltr`.
    // `auto` resolves by the HTML first-strong rule: the control's value
    // for input/textarea, else the element's text content.
    if let Some(dir) = tree
        .with_node(node_id, |n| {
            n.get_attribute("dir")
                .map(|v| v.trim().to_ascii_lowercase())
        })
        .flatten()
    {
        let resolved = match dir.as_str() {
            "ltr" => Some(TextDirection::Ltr),
            "rtl" => Some(TextDirection::Rtl),
            "auto" => {
                Some(first_strong_direction(tree, node_id, tag).unwrap_or(TextDirection::Ltr))
            }
            _ => None,
        };
        if resolved.is_some() {
            style.direction = resolved;
        }
    } else if tag == "bdi" && is_html_ns {
        style.direction =
            Some(first_strong_direction(tree, node_id, tag).unwrap_or(TextDirection::Ltr));
    }
    // Custom property cascade pass first (CSS Properties & Values 1):
    // cascade raw token streams across normal + !important passes (preserving
    // empty-whitespace `--x: ;` values and layer-aware `revert`/`revert-layer`),
    // then resolve var() dependencies, syntax validation, and computed-value
    // normalization before normal properties read style.custom.
    let raw_custom = collect_cascaded_custom(&candidates, &important_order, inline_css);
    if !raw_custom.is_empty() {
        super::vars::resolve_custom_properties_layered(&mut style, &raw_custom, &fonts, parent);
    }

    // Author declarations in two passes (CSS 2.1 §6.4.1). Normal pass:
    // stylesheet rules in (specificity, source order) sequence — inline
    // style last, the top of normal. Important pass on top of everything:
    // author !important beats every author-normal declaration INCLUDING
    // inline style, and inline !important beats stylesheet !important
    // (Chrome order). When any declaration uses `revert` or `revert-layer`
    // (directly or via `var()`), resolve layer/origin rollbacks against the
    // UA baseline before applying surviving declarations.
    let pre_dialog_color = (style.color, style.color_modern);
    let pre_dialog_bg = (style.background_color, style.background_color_modern);
    let needs_revert_pass = has_revert_any
        || (style.custom.may_contain_revert()
            && style.custom.values().any(|v| contains_revert_ci(v)));
    if needs_revert_pass {
        apply_author_decls_with_revert(
            &mut style,
            &candidates,
            &important_order,
            inline_css,
            &fonts,
            parent,
        );
    } else {
        for candidate in &candidates {
            super::apply_decl::apply_declarations_importance_no_custom(
                &mut style,
                candidate.declarations,
                &fonts,
                Importance::Normal,
                parent,
            );
        }
        // Inline style (same font context: inline em resolves against the
        // element's own font-size too).
        if let Some(inline) = inline_css {
            super::apply_decl::apply_declarations_importance_no_custom(
                &mut style,
                inline,
                &fonts,
                Importance::Normal,
                parent,
            );
        }
        for candidate in &important_order {
            super::apply_decl::apply_declarations_importance_no_custom(
                &mut style,
                candidate.declarations,
                &fonts,
                Importance::Important,
                parent,
            );
        }
        if let Some(inline) = inline_css {
            super::apply_decl::apply_declarations_importance_no_custom(
                &mut style,
                inline,
                &fonts,
                Importance::Important,
                parent,
            );
        }
    }
    // CSS Position 4 §2.1 (Top Layer): `position: static` and `position: relative`
    // compute to `absolute` on top-layer elements (e.g. `dialog:modal`).
    // HTML UA `dialog { background-color: Canvas; color: CanvasText; }`: react
    // to dark `color-scheme` when author rules haven't overridden them.
    if tag == "dialog" {
        if tree.is_modal_dialog(node_id)
            && matches!(
                style.position,
                None | Some(PositionMode::Static) | Some(PositionMode::Relative)
            )
        {
            style.position = Some(PositionMode::Absolute);
        }
        let (ua_fg, ua_bg) = if scheme_dark_of(&style) {
            (Color(255, 255, 255, 255), Color(18, 18, 18, 255))
        } else {
            (Color(0, 0, 0, 255), Color(255, 255, 255, 255))
        };
        if style.color == pre_dialog_color.0 && style.color_modern == pre_dialog_color.1 {
            style.color = Some(ua_fg);
        }
        if style.background_color == pre_dialog_bg.0
            && style.background_color_modern == pre_dialog_bg.1
        {
            style.background_color = Some(ua_bg);
        }
    }
    // HTML UA `!important`: `input[type="hidden" i]` and `audio:not([controls])`
    // always compute `display: none` regardless of author `display` rules.
    if is_input_hidden || (is_audio && !has_controls_attr) {
        style.display = Some(Display::None);
        style.display_from_ua = false;
        style.display_contents = false;
        style.display_inline_flex = false;
        style.display_inline_grid = false;
        style.display_inline_table = false;
        style.display_inline_list_item = false;
    }

    if style.animation.is_some() && !raw_custom.is_empty() {
        let with_var: Vec<(String, String)> = raw_custom
            .into_iter()
            .filter_map(|(k, mut stack)| {
                let (_, v) = stack.pop()?;
                v.as_bytes()
                    .windows(4)
                    .any(|w| w.eq_ignore_ascii_case(b"var("))
                    .then_some((k, v))
            })
            .collect();
        if !with_var.is_empty() {
            style.raw_custom_with_var = Some(Box::new(with_var));
        }
    }
    style
}

/// The winning font-size declaration in one declaration block (last
/// parseable wins, matching apply order). Caller folds candidate+inline in
/// order to find the overall winner.
/// Last font-size declaration wins. Returns `(length, inherit)` — the
/// keyword `inherit` is not a CssLength, so it rides its own flag: an
/// author's explicit inherit must beat the UA default the blitz#940 rows
/// install for form controls.
fn last_font_size_decl(declarations: &str) -> (Option<CssLength>, bool) {
    let mut found = None;
    let mut inherit = false;
    for (name, value) in split_declarations(declarations) {
        if name == "font-size" {
            let (v, _) = strip_important_decl(&value);
            if let Some(d) = parse_font_size_len(&v) {
                found = Some(d);
                inherit = false;
            } else if v.trim().eq_ignore_ascii_case("inherit") {
                found = None;
                inherit = true;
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

fn contains_revert_ci(s: &str) -> bool {
    s.as_bytes()
        .windows(6)
        .any(|w| w.eq_ignore_ascii_case(b"revert"))
}

fn strip_important_decl(value: &str) -> (String, bool) {
    let v = value.trim_end();
    if v.len() >= 10 && v[v.len() - 10..].eq_ignore_ascii_case("!important") {
        // Also strip whitespace before `!` if formatted as `! important`? Handle standard `!important`.
        (v[..v.len() - 10].trim_end().to_string(), true)
    } else {
        // Handle `! important` with whitespace between `!` and `important`.
        if let Some(bang) = v.rfind('!') {
            if v[bang + 1..].trim().eq_ignore_ascii_case("important") {
                return (v[..bang].trim_end().to_string(), true);
            }
        }
        (value.to_string(), false)
    }
}

/// Split raw declarations preserving exact whitespace on custom property values
/// (so `--x: ;` preserves `" "` while empty `--x:;` is rejected).
fn split_raw_custom_decls(css: &str) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    let bytes = css.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start = 0usize;
    let mut i = 0usize;
    let mut push_chunk = |chunk: &str| {
        // Find top-level colon outside comments/quotes.
        let mut q: Option<u8> = None;
        let mut d = 0i32;
        let cb = chunk.as_bytes();
        let mut j = 0usize;
        let mut colon = None;
        while j < cb.len() {
            let b = cb[j];
            if let Some(qc) = q {
                if b == b'\\' && j + 1 < cb.len() {
                    j += 2;
                    continue;
                }
                if b == qc {
                    q = None;
                }
                j += 1;
                continue;
            }
            if b == b'/' && j + 1 < cb.len() && cb[j + 1] == b'*' {
                j += 2;
                while j + 1 < cb.len() && !(cb[j] == b'*' && cb[j + 1] == b'/') {
                    j += 1;
                }
                j = (j + 2).min(cb.len());
                continue;
            }
            match b {
                b'"' | b'\'' => q = Some(b),
                b'(' | b'[' | b'{' => d += 1,
                b')' | b']' | b'}' => d = (d - 1).max(0),
                b':' if d == 0 => {
                    colon = Some(j);
                    break;
                }
                _ => {}
            }
            j += 1;
        }
        let Some(ci) = colon else {
            return;
        };
        let raw_name = super::vars::strip_css_comments(&chunk[..ci]);
        let name = raw_name.trim();
        if !super::vars::is_valid_custom_prop_name(name) {
            return;
        }
        let raw_val = &chunk[ci + 1..];
        let (stripped_val, important) = strip_important_decl(raw_val);
        // CSS Variables 1 (w3c/csswg-drafts#9847): empty `--x:;` and
        // whitespace-only `--x: ;` both produce a valid `" "` custom value.
        let val = if stripped_val.trim().is_empty() {
            " ".to_string()
        } else {
            stripped_val.trim().to_string()
        };
        out.push((name.to_string(), val, important));
    };

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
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
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            b';' if depth == 0 => {
                push_chunk(&css[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < css.len() {
        push_chunk(&css[start..]);
    }
    out
}

fn layer_key_id(lk: LayerKey) -> u64 {
    ((lk.important as u64) << 48)
        | (((lk.encap as u8) as u64) << 40)
        | ((lk.inline as u64) << 32)
        | (lk.layer as u64)
}

fn collect_cascaded_custom(
    candidates: &[CascadeCandidate<'_>],
    important_order: &[&CascadeCandidate<'_>],
    inline_css: Option<&str>,
) -> std::collections::HashMap<String, Vec<(u64, String)>> {
    let mut seq: Vec<(LayerKey, String, String)> = Vec::new();
    let mut push_block = |lk: LayerKey, declarations: &str, want_imp: bool| {
        if !declarations.contains("--") {
            return;
        }
        for (name, val, imp) in split_raw_custom_decls(declarations) {
            if imp == want_imp {
                seq.push((lk, name, val));
            }
        }
    };
    for c in candidates {
        let lk = LayerKey {
            important: false,
            encap: c.encap_rank,
            layer: c.layer_rank,
            inline: false,
        };
        push_block(lk, c.declarations, false);
    }
    if let Some(inline) = inline_css {
        let lk = LayerKey {
            important: false,
            encap: 0,
            layer: u32::MAX,
            inline: true,
        };
        push_block(lk, inline, false);
    }
    for c in important_order {
        let lk = LayerKey {
            important: true,
            encap: c.encap_rank,
            layer: c.layer_rank,
            inline: false,
        };
        push_block(lk, c.declarations, true);
    }
    if let Some(inline) = inline_css {
        let lk = LayerKey {
            important: true,
            encap: 0,
            layer: u32::MAX,
            inline: true,
        };
        push_block(lk, inline, true);
    }

    let mut killed = vec![false; seq.len()];
    for i in 0..seq.len() {
        let kw = seq[i].2.trim();
        if kw.eq_ignore_ascii_case("revert") {
            let name = seq[i].1.as_str();
            for j in 0..i {
                if seq[j].1 == name {
                    killed[j] = true;
                }
            }
            // Keep seq[i] as `"unset"` so custom prop reverts to inherited/initial.
        } else if kw.eq_ignore_ascii_case("revert-layer") {
            let lk = seq[i].0;
            let name = seq[i].1.as_str();
            let mut found_earlier = false;
            for j in 0..i {
                if seq[j].1 == name {
                    if seq[j].0 == lk {
                        killed[j] = true;
                    } else if !killed[j] {
                        found_earlier = true;
                    }
                }
            }
            if found_earlier {
                killed[i] = true;
            }
        }
    }
    let mut out: std::collections::HashMap<String, Vec<(u64, String)>> =
        std::collections::HashMap::new();
    for (i, (lk, name, val)) in seq.into_iter().enumerate() {
        if !killed[i] {
            let lid = layer_key_id(lk);
            let stack = out.entry(name).or_default();
            if let Some(last) = stack.last_mut() {
                if last.0 == lid {
                    last.1 = val;
                    continue;
                }
            }
            stack.push((lid, val));
        }
    }
    out
}

fn resolve_font_size_with_revert(
    candidates: &[CascadeCandidate<'_>],
    important_order: &[&CascadeCandidate<'_>],
    inline_css: Option<&str>,
) -> (Option<CssLength>, bool) {
    let mut entries: Vec<(LayerKey, String)> = Vec::new();
    let mut push = |lk: LayerKey, decls: &str, want_imp: bool| {
        for (name, val) in split_declarations(decls) {
            if name != "font-size" && name != "all" {
                continue;
            }
            let (v, imp) = strip_important_decl(&val);
            if imp == want_imp {
                entries.push((lk, v));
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
            c.declarations,
            false,
        );
    }
    if let Some(inline) = inline_css {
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
            c.declarations,
            true,
        );
    }
    if let Some(inline) = inline_css {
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
        if let Some(d) = parse_font_size_len(vt) {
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

fn apply_author_decls_with_revert(
    style: &mut ComputedStyle,
    candidates: &[CascadeCandidate<'_>],
    important_order: &[&CascadeCandidate<'_>],
    inline_css: Option<&str>,
    fonts: &FontCtx,
    parent: Option<&ComputedStyle>,
) {
    let mut seq: Vec<(LayerKey, String, String)> = Vec::new();
    let custom_snapshot = style.custom.clone();
    let mut push_block = |lk: LayerKey, decls: &str, want_imp: bool| {
        for (name, raw_val) in split_declarations(decls) {
            if name.starts_with("--") {
                continue;
            }
            let (v, imp) = strip_important_decl(&raw_val);
            if imp != want_imp {
                continue;
            }
            let resolved = if v.to_ascii_lowercase().contains("var(") {
                match super::vars::substitute_vars(&v, &custom_snapshot, 0) {
                    Some(sub) => sub,
                    None => "unset".to_string(),
                }
            } else {
                v
            };
            push_expanded_decl(&mut seq, lk, name, resolved);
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
            c.declarations,
            false,
        );
    }
    if let Some(inline) = inline_css {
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
            c.declarations,
            true,
        );
    }
    if let Some(inline) = inline_css {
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

    let mut replay = String::new();
    for (i, (_, name, val)) in seq.into_iter().enumerate() {
        if killed[i] {
            continue;
        }
        replay.push_str(&name);
        replay.push(':');
        replay.push_str(&val);
        replay.push(';');
    }
    if !replay.is_empty() {
        super::apply_decl::apply_declarations_importance_no_custom(
            style,
            &replay,
            fonts,
            Importance::Any,
            parent,
        );
    }
}
