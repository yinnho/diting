//! Per-element cascade: UA defaults, author rules, inline style.
//!
//! `cascade_element` stays re-exported from the crate root. This module
//! names the declaration applier, the UA defaults, and the length resolver.

use crate::ParsedRule;
use crate::apply_decl::{Importance, scheme_dark_of};
pub use crate::cascade_revert::reapply_var_decls;
use crate::cascade_revert::{
    apply_author_decls_with_revert, last_font_size_decl_imp, parse_font_size_with_math,
    resolve_font_size_with_revert,
};
use crate::computed::ComputedStyle;
use crate::geom::{
    Color, CssLength, DEFAULT_ROOT_FONT_SIZE, FontCtx, Length, LineHeightSpec, resolve_len,
};
use crate::layers;
use crate::len_parse::{CssF32, font_size_px};
use crate::parsed_decl::{
    CssWideKeyword, ParsedDeclBlock, contains_revert_ci, parse_declaration_block,
};
use crate::props;
use crate::style_kw::{Display, PositionMode, VerticalAlign, WhiteSpace};
use crate::text_align::TextDirection;
use crate::ua::{
    ua_border, ua_display, ua_font_family, ua_font_size, ua_font_weight, ua_list_style, ua_margin,
    ua_padding, ua_text_align, ua_text_decoration, ua_white_space,
};

// ---------------------------------------------------------------------------
// Cascade
// ---------------------------------------------------------------------------

/// High bit on a matched specificity word marking an inner shadow encapsulation
/// context (`:host` / `::slotted()` rules styling elements outside their shadow
/// root). Per CSS Cascade L4 §6.1, outer-context normal rules beat inner
/// `:host`/`::slotted` normal rules, while inner `!important` beats outer
/// `!important`.
pub const SHADOW_ENCAPSULATED_SPEC_BIT: u32 = 1 << 31;

/// One candidate: a compiled rule's pre-parsed declarations plus cascade rank.
#[derive(Clone, Copy)]
pub(crate) struct CascadeCandidate<'a> {
    pub(crate) block: &'a ParsedDeclBlock,
    pub(crate) base_url: Option<&'a str>,
    pub(crate) specificity: u32,
    pub(crate) source_order: usize,
    pub(crate) layer_rank: u32,
    pub(crate) encap_rank: i8,
}

/// Run `f` with a stack-allocated candidate slice when `iter.len() <= 8`,
/// avoiding copying a 392-byte `CandidateBuf` by value across the cascade call
/// boundary and avoiding unnecessary array initialization for 0..=4 rules.
#[inline]
fn with_candidates_slice<'a, I, R>(
    mut iter: I,
    f: impl FnOnce(&mut [CascadeCandidate<'a>]) -> R,
) -> R
where
    I: ExactSizeIterator<Item = CascadeCandidate<'a>>,
{
    match iter.len() {
        0 => f(&mut []),
        1 => {
            let mut arr = [iter.next().expect("len == 1")];
            f(&mut arr)
        }
        len @ 2..=4 => {
            let first = iter.next().expect("len >= 2");
            let mut arr = [first; 4];
            for (slot, item) in arr[1..len].iter_mut().zip(iter) {
                *slot = item;
            }
            f(&mut arr[..len])
        }
        len @ 5..=8 => {
            let first = iter.next().expect("len >= 5");
            let mut arr = [first; 8];
            for (slot, item) in arr[1..len].iter_mut().zip(iter) {
                *slot = item;
            }
            f(&mut arr[..len])
        }
        _ => {
            let mut v: Vec<CascadeCandidate<'a>> = iter.collect();
            f(v.as_mut_slice())
        }
    }
}

/// Only `background`, `background-image`, and `mask-image` read
/// `unit_cycles::effective_base_url()`. Skipping `with_rule_base_url` on all
/// other blocks avoids per-rule `Arc<str>` allocation + TLS swaps.
#[inline]
fn block_needs_rule_base_url(block: &ParsedDeclBlock) -> bool {
    block.decls().iter().any(|d| {
        matches!(
            d.name.as_str(),
            "background" | "background-image" | "mask-image"
        )
    })
}

#[inline]
fn font_family_primary_is_ahem(ff: &str) -> bool {
    let trimmed = ff.trim_start();
    let first = trimmed.as_bytes().first().copied();
    if !matches!(first, Some(b'a' | b'A' | b'"' | b'\'')) {
        return false;
    }
    trimmed.split(',').next().is_some_and(|tok| {
        tok.trim()
            .trim_matches('"')
            .trim_matches('\'')
            .eq_ignore_ascii_case("ahem")
    })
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
    with_candidates_slice(
        matched_rules
            .iter()
            .enumerate()
            .map(|(order, (rule, spec))| CascadeCandidate {
                block: rule.decl_block(),
                base_url: rule.base_url.as_deref(),
                specificity: *spec & !SHADOW_ENCAPSULATED_SPEC_BIT,
                source_order: order,
                layer_rank: layers::baked_rank(rule.layer),
                encap_rank: if (*spec & SHADOW_ENCAPSULATED_SPEC_BIT) != 0 {
                    -1
                } else {
                    0
                },
            }),
        |candidates| {
            cascade_element_with_candidates(
                tag,
                tree,
                node_id,
                candidates,
                parent,
                inline_css,
                root_font_size,
                viewport,
            )
        },
    )
}

/// Zero-allocation-wrapper variant of [`cascade_element`] that indexes
/// directly into `rules` via `(rule_index, specificity)` pairs.
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn cascade_element_indexed(
    tag: &str,
    tree: &diting_dom::tree::DomTree,
    node_id: diting_dom::tree::NodeId,
    rules: &[ParsedRule],
    matched_idx: &[(usize, u32)],
    parent: Option<&ComputedStyle>,
    inline_css: Option<&str>,
    root_font_size: f32,
    viewport: (f32, f32),
) -> ComputedStyle {
    with_candidates_slice(
        matched_idx.iter().enumerate().map(|(order, &(ri, spec))| {
            let rule = &rules[ri];
            CascadeCandidate {
                block: rule.decl_block(),
                base_url: rule.base_url.as_deref(),
                specificity: spec & !SHADOW_ENCAPSULATED_SPEC_BIT,
                source_order: order,
                layer_rank: layers::baked_rank(rule.layer),
                encap_rank: if (spec & SHADOW_ENCAPSULATED_SPEC_BIT) != 0 {
                    -1
                } else {
                    0
                },
            }
        }),
        |candidates| {
            cascade_element_with_candidates(
                tag,
                tree,
                node_id,
                candidates,
                parent,
                inline_css,
                root_font_size,
                viewport,
            )
        },
    )
}

#[derive(Default)]
struct NodeCascadeHints {
    is_html_ns: bool,
    has_open_attr: bool,
    has_popover_attr: bool,
    hidden_presentational: bool,
    hidden_until_found: bool,
    is_input_hidden: bool,
    is_input_tel: bool,
    has_controls_attr: bool,
    linked_anchor: bool,
    lang: Option<std::sync::Arc<str>>,
    dir: Option<TextDirection>,
    dir_auto: bool,
    has_dir_attr: bool,
    td_height: Option<f32>,
    td_width: Option<f32>,
    td_valign: Option<VerticalAlign>,
    td_nowrap: bool,
    iframe_frameborder_zero: bool,
}

#[allow(clippy::too_many_arguments)]
fn cascade_element_with_candidates(
    tag: &str,
    tree: &diting_dom::tree::DomTree,
    node_id: diting_dom::tree::NodeId,
    candidates: &mut [CascadeCandidate<'_>],
    parent: Option<&ComputedStyle>,
    inline_css: Option<&str>,
    root_font_size: f32,
    viewport: (f32, f32),
) -> ComputedStyle {
    let tlen = tag.len();
    let is_dialog = tlen == 6 && tag.eq_ignore_ascii_case("dialog");
    let is_input = tlen == 5 && tag.eq_ignore_ascii_case("input");
    let is_audio = tlen == 5 && tag.eq_ignore_ascii_case("audio");
    let is_anchor = tag == "a";
    let is_td_th = tlen == 2 && matches!(tag, "td" | "th");
    let is_td_th_tr = is_td_th || tag == "tr";
    let is_iframe = tlen == 6 && tag.eq_ignore_ascii_case("iframe");

    // Single RefCell borrow + single attribute slice scan for all UA / HTML
    // presentational hints on this element (replaces 5–9 separate borrows).
    let hints = tree
        .with_node(node_id, |n| {
            let mut h = NodeCascadeHints {
                is_html_ns: n
                    .as_element()
                    .is_none_or(|e| &*e.ns == "http://www.w3.org/1999/xhtml"),
                ..Default::default()
            };
            if let Some(attrs) = n.attrs() {
                let mut xml_lang: Option<&str> = None;
                let mut html_lang: Option<&str> = None;
                for attr in attrs {
                    let local = attr.name.local.as_str();
                    let val = attr.value.as_str();
                    match local {
                        "hidden" => {
                            if val.trim().eq_ignore_ascii_case("until-found") {
                                h.hidden_until_found = true;
                            } else {
                                h.hidden_presentational = true;
                            }
                        }
                        "open" => h.has_open_attr = true,
                        "popover" => h.has_popover_attr = true,
                        "type" if is_input => {
                            let t = val.trim();
                            if t.eq_ignore_ascii_case("hidden") {
                                h.is_input_hidden = true;
                            } else if t.eq_ignore_ascii_case("tel") {
                                h.is_input_tel = true;
                            }
                        }
                        "controls" if is_audio => h.has_controls_attr = true,
                        "href" if is_anchor => h.linked_anchor = true,
                        "lang" => {
                            if attr.name.prefix.as_deref() == Some("xml") {
                                if xml_lang.is_none() {
                                    xml_lang = Some(val);
                                }
                            } else if html_lang.is_none() {
                                html_lang = Some(val);
                            }
                        }
                        "xml:lang" => {
                            if xml_lang.is_none() {
                                xml_lang = Some(val);
                            }
                        }
                        "dir" => {
                            h.has_dir_attr = true;
                            let d = val.trim();
                            if d.eq_ignore_ascii_case("ltr") {
                                h.dir = Some(TextDirection::Ltr);
                                h.dir_auto = false;
                            } else if d.eq_ignore_ascii_case("rtl") {
                                h.dir = Some(TextDirection::Rtl);
                                h.dir_auto = false;
                            } else if d.eq_ignore_ascii_case("auto") {
                                h.dir = None;
                                h.dir_auto = true;
                            }
                        }
                        "height" if is_td_th_tr && h.td_height.is_none() => {
                            h.td_height = val.trim().css_f32();
                        }
                        "width" if is_td_th && h.td_width.is_none() => {
                            h.td_width = val.trim().css_f32();
                        }
                        "valign" if is_td_th && h.td_valign.is_none() => {
                            let v = val.trim();
                            if v.eq_ignore_ascii_case("top") {
                                h.td_valign = Some(VerticalAlign::Top);
                            } else if v.eq_ignore_ascii_case("bottom") {
                                h.td_valign = Some(VerticalAlign::Bottom);
                            }
                        }
                        "nowrap" if is_td_th => h.td_nowrap = true,
                        "frameborder" if is_iframe => {
                            let fb = val.trim();
                            if fb == "0" || fb.eq_ignore_ascii_case("no") {
                                h.iframe_frameborder_zero = true;
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(l) = html_lang.or(xml_lang) {
                    h.lang = Some(std::sync::Arc::<str>::from(l));
                }
            }
            h
        })
        .unwrap_or(NodeCascadeHints {
            is_html_ns: true,
            ..Default::default()
        });

    let is_html_ns = hints.is_html_ns;
    let init_disp = if tag == "noscript" && !is_html_ns {
        Display::Inline
    } else {
        ua_display(tag)
    };
    // Initialize `ComputedStyle` in place to avoid a 1.7 KiB struct-update copy.
    #[allow(clippy::field_reassign_with_default)]
    let mut style = {
        let mut s = ComputedStyle::default();
        s.display = Some(init_disp);
        s.display_from_ua = true;
        s.font_weight = ua_font_weight(tag);
        s.text_align = ua_text_align(tag);
        s.list_style_type = ua_list_style(tag);
        s
    };
    let closed_dialog = is_dialog && !hints.has_open_attr;
    let closed_popover = hints.has_popover_attr
        && !(is_dialog && hints.has_open_attr)
        && !tree.is_popover_open(node_id);
    if closed_dialog || closed_popover || hints.hidden_presentational {
        style.display = Some(Display::None);
    }
    if hints.hidden_until_found {
        style.content_visibility = Some(crate::style_kw::ContentVisibility::Hidden);
    }
    let is_input_hidden = hints.is_input_hidden;
    let has_controls_attr = hints.has_controls_attr;
    if let Some((px, line)) = ua_border(tag)
        && !(is_iframe && hints.iframe_frameborder_zero)
    {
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
        // font-family inherits like the spec: O(1) Arc refcount bump.
        style.font_family = parent.font_family.clone();
        style.font_weight = style.font_weight.or(parent.font_weight);
        style.font_style = style.font_style.or(parent.font_style);
        style.font_stretch = style.font_stretch.or(parent.font_stretch);
        style.text_align = style.text_align.or(parent.text_align);
        style.direction = style.direction.or(parent.direction);
        style.scrollbar_color = style.scrollbar_color.or(parent.scrollbar_color);
        style.accent_color = style.accent_color.or(parent.accent_color);
        style.text_align_last = style.text_align_last.or(parent.text_align_last);
        style.list_style_type = style.list_style_type.or(parent.list_style_type);
        style.list_style_position_inside = style
            .list_style_position_inside
            .or(parent.list_style_position_inside);
        style.line_height = parent.line_height;
        style.word_spacing = style.word_spacing.or(parent.word_spacing);
        style.white_space = style.white_space.or(parent.white_space);
        style.text_transform = style.text_transform.or(parent.text_transform);
        style.font_variant_caps = style.font_variant_caps.or(parent.font_variant_caps);
        style.font_variant_alternates = style
            .font_variant_alternates
            .or_else(|| parent.font_variant_alternates.clone());
        style.font_variant_emoji = style.font_variant_emoji.or(parent.font_variant_emoji);
        style.font_variant_position = style.font_variant_position.or(parent.font_variant_position);
        style.overflow_wrap = style.overflow_wrap.or(parent.overflow_wrap);
        style.white_space_collapse = style.white_space_collapse.or(parent.white_space_collapse);
        style.writing_mode = style.writing_mode.or(parent.writing_mode);
        style.quotes = style.quotes.or(parent.quotes.clone());
        style.text_shadow = parent.text_shadow.clone();
        style.zoom = parent.zoom;
        style.custom = props::inherit_custom(&parent.custom);
        style.lang = parent.lang.clone();
        style.visibility = parent.visibility;
        style.pointer_events_none = parent.pointer_events_none;
        style.pointer_events_bounding_box = parent.pointer_events_bounding_box;
        style.border_spacing = parent.border_spacing;
        style.caption_side_bottom = parent.caption_side_bottom;
    }
    if let Some(own) = hints.lang {
        style.lang = Some(own);
    }
    if tag == "mark" {
        style.background_color = Some(Color(255, 255, 0, 255));
        style.color = Some(Color(0, 0, 0, 255));
    }
    if let Some(family) = ua_font_family(tag) {
        style.font_family = Some(std::sync::Arc::from(family));
    }
    if matches!(tag, "input" | "button" | "select" | "textarea") {
        style.line_height = Some(LineHeightSpec::Normal);
    }
    let linked_anchor = hints.linked_anchor;
    if let Some(d) = ua_text_decoration(tag)
        && !(tag == "a" && !linked_anchor)
    {
        style.text_decoration_line = Some(d);
    }
    if linked_anchor {
        style.color = Some(Color(0, 0, 238, 255));
    }
    if let Some(st) = crate::ua::ua_focus_visible_outline(tree.is_focus_visible(node_id)) {
        style.outline_style = Some(st);
    }
    if tag == "input"
        && hints.is_input_tel
        && !diting_dom::selector::resolved_dir_rtl(tree, node_id)
    {
        style.direction = Some(crate::TextDirection::Ltr);
    }
    match tag {
        "sub" => style.vertical_align = Some(VerticalAlign::Sub),
        "sup" => style.vertical_align = Some(VerticalAlign::Super),
        "table" => style.box_sizing = Some(crate::BoxSizing::BorderBox),
        _ => {}
    }
    if let Some(ws) = ua_white_space(tag) {
        style.white_space = style.white_space.or(Some(ws));
    }

    // Author rules: sort by (encap_rank, layer_rank, specificity, source order)
    // ascending, apply in order so later/higher-specificity wins per property.
    if candidates.len() > 1 {
        candidates.sort_by_key(|c| (c.encap_rank, c.layer_rank, c.specificity, c.source_order));
    }
    let candidates: &[CascadeCandidate<'_>] = candidates;
    // Parse inline style ONCE for the whole cascade (shared by font-size,
    // custom-property, normal, !important, and revert passes).
    let inline_block: Option<ParsedDeclBlock> = inline_css
        .filter(|s| !s.is_empty())
        .map(parse_declaration_block);
    let has_author = !candidates.is_empty() || inline_block.is_some();
    // !important inverts encapsulation context and layer order. Skip building
    // the inverted order when no matched rule carries any `!important` decl.
    let any_rule_important = has_author && candidates.iter().any(|c| c.block.has_any_important());
    let important_order: Vec<&CascadeCandidate> = if any_rule_important {
        let mut v: Vec<&CascadeCandidate> = candidates
            .iter()
            .filter(|c| c.block.has_any_important())
            .collect();
        v.sort_by_key(|c| {
            (
                std::cmp::Reverse(c.encap_rank),
                std::cmp::Reverse(c.layer_rank),
                c.specificity,
                c.source_order,
            )
        });
        v
    } else {
        Vec::new()
    };

    let any_fs = has_author
        && (candidates.iter().any(|c| c.block.has_font_size())
            || inline_block.as_ref().is_some_and(|b| b.has_font_size()));
    let any_lh = has_author
        && (candidates.iter().any(|c| c.block.has_line_height())
            || inline_block.as_ref().is_some_and(|b| b.has_line_height()));
    let any_custom = has_author
        && (candidates.iter().any(|c| c.block.has_custom_prop_decl())
            || inline_block
                .as_ref()
                .is_some_and(|b| b.has_custom_prop_decl()));
    let doc_base = if any_custom && !props::is_registry_empty_fast() {
        crate::unit_cycles::current_doc_base_url()
    } else {
        None
    };
    let raw_custom = if any_custom {
        crate::unit_cycles::collect_cascaded_custom(
            candidates,
            &important_order,
            inline_block.as_ref(),
            doc_base.as_deref(),
        )
    } else {
        rustc_hash::FxHashMap::default()
    };
    let fs_win = if any_fs {
        crate::unit_cycles::winning_prop_decl(
            candidates,
            &important_order,
            inline_block.as_ref(),
            "font-size",
        )
    } else {
        None
    };
    let lh_win = if any_lh {
        crate::unit_cycles::winning_prop_decl(
            candidates,
            &important_order,
            inline_block.as_ref(),
            "line-height",
        )
    } else {
        None
    };
    let unit_cycles = if !raw_custom.is_empty()
        && !props::is_registry_empty_fast()
        && (fs_win.is_some_and(|d| d.has_var) || lh_win.is_some_and(|d| d.has_var))
    {
        crate::unit_cycles::detect_unit_cycles(
            parent.is_none(),
            fs_win,
            lh_win,
            &raw_custom,
            &style.custom,
        )
    } else {
        crate::unit_cycles::UnitCycleResult::default()
    };

    // Font-size pre-pass: CSS computes font-size before every other
    // property (regardless of declaration order within a block), because
    // em lengths elsewhere resolve against it.
    let parent_fs = parent
        .and_then(|p| p.font_size)
        .unwrap_or(DEFAULT_ROOT_FONT_SIZE);
    let parent_fonts = FontCtx {
        own: parent_fs,
        root: root_font_size,
        viewport_w: viewport.0,
        viewport_h: viewport.1,
    };
    let mut fs_decl: Option<CssLength> = None;
    let mut fs_inherit = false;
    let has_revert_any = has_author
        && (candidates.iter().any(|c| c.block.has_revert())
            || inline_block.as_ref().is_some_and(|b| b.has_revert()));
    if !has_author {
        // No matched rules or inline style: UA font-size only.
    } else if unit_cycles.font_size_cyclic {
        // CSS Properties & Values 1 §4.3: font-size in a unit cycle is IACVT -> unset (inherit).
        fs_decl = None;
        fs_inherit = true;
    } else if fs_win.is_some_and(|d| d.has_var) {
        let mut pre_custom = style.custom.clone();
        if !raw_custom.is_empty() {
            let pre_ctx = crate::props_compute::PropComputeCtx {
                fonts: &parent_fonts,
                line_height_px: None,
                root_line_height_px: None,
                color: parent.and_then(|p| p.color).unwrap_or(Color(0, 0, 0, 255)),
                dark_scheme: scheme_dark_of(&style),
                base_url: doc_base.as_deref(),
            };
            super::vars::resolve_custom_properties_layered(
                &mut pre_custom,
                &raw_custom,
                &pre_ctx,
                &unit_cycles.cyclic_custom_props,
                parent,
            );
        }
        let d = fs_win.unwrap();
        match super::vars::substitute_vars_cow(&d.value, &pre_custom, 0) {
            Some(sub) => {
                let st = sub.trim();
                if let Some(kw) = CssWideKeyword::from_trimmed(st) {
                    match kw {
                        CssWideKeyword::Initial => {
                            fs_decl = Some(CssLength::Px(DEFAULT_ROOT_FONT_SIZE));
                        }
                        _ => fs_inherit = true,
                    }
                } else if let Some(len) = parse_font_size_with_math(st, &parent_fonts) {
                    fs_decl = Some(len);
                } else {
                    // IACVT -> unset (inherit).
                    fs_inherit = true;
                }
            }
            None => {
                fs_inherit = true;
            }
        }
    } else if !has_revert_any {
        for candidate in candidates {
            if candidate.block.has_font_size() {
                let (d, inherit) = last_font_size_decl_imp(candidate.block, &parent_fonts, false);
                if d.is_some() || inherit {
                    fs_decl = d;
                    fs_inherit = inherit;
                }
            }
        }
        if let Some(ref inline) = inline_block
            && inline.has_font_size()
        {
            let (d, inherit) = last_font_size_decl_imp(inline, &parent_fonts, false);
            if d.is_some() || inherit {
                fs_decl = d;
                fs_inherit = inherit;
            }
        }
        for candidate in &important_order {
            if candidate.block.has_font_size() {
                let (d, inherit) = last_font_size_decl_imp(candidate.block, &parent_fonts, true);
                if d.is_some() || inherit {
                    fs_decl = d;
                    fs_inherit = inherit;
                }
            }
        }
        if let Some(ref inline) = inline_block
            && inline.has_font_size()
        {
            let (d, inherit) = last_font_size_decl_imp(inline, &parent_fonts, true);
            if d.is_some() || inherit {
                fs_decl = d;
                fs_inherit = inherit;
            }
        }
    } else {
        let (d, inherit) = resolve_font_size_with_revert(
            candidates,
            &important_order,
            inline_block.as_ref(),
            &parent_fonts,
        );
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
    // HTML UA rule: `dialog { position: absolute; width: fit-content;
    // height: fit-content; padding: 1em; }` and `dialog:modal { position: fixed;
    // inset: 0; max-width: calc(100% - 6px - 2em); max-height:
    // calc(100% - 6px - 2em); margin: auto; overflow: auto; visibility: visible; }`.
    if tag == "dialog" {
        style.width = Some(Length::FitContent);
        style.height = Some(Length::FitContent);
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
            let pad = Length::Px(fonts.own);
            style.padding.top = style.padding.top.or(Some(pad));
            style.padding.right = style.padding.right.or(Some(pad));
            style.padding.bottom = style.padding.bottom.or(Some(pad));
            style.padding.left = style.padding.left.or(Some(pad));
            style.margin.top = Some(Length::Auto);
            style.margin.right = Some(Length::Auto);
            style.margin.bottom = Some(Length::Auto);
            style.margin.left = Some(Length::Auto);
            style.overflow_x = Some(crate::style_kw::Overflow::Auto);
            style.overflow_y = Some(crate::style_kw::Overflow::Auto);
            style.visibility = Some(crate::style_kw::Visibility::Visible);
            style.visibility_declared = true;
        } else {
            style.position = Some(PositionMode::Absolute);
        }
    }
    // SVG 2 UA stylesheet rule: `svg:not(:root) { overflow: hidden; }`.
    if tag == "svg" && parent.is_some() {
        style.overflow_x = Some(crate::style_kw::Overflow::Hidden);
        style.overflow_y = Some(crate::style_kw::Overflow::Hidden);
    }
    // SVG presentation attribute `clip-path` (lower priority than author CSS).
    if !is_html_ns
        && let Some(cp) = tree
            .with_node(node_id, |n| {
                n.get_attribute("clip-path").map(str::to_string)
            })
            .flatten()
    {
        let trimmed = cp.trim();
        if !trimmed.is_empty() {
            style.clip_path = Some(trimmed.to_string());
        }
    }

    // Presentational attribute hints (td/th/tr height/width/valign/nowrap + dir)
    // collected in the single upfront `tree.with_node` scan above.
    if let Some(h) = hints.td_height {
        style.height = Some(Length::Px(h));
    }
    if let Some(w) = hints.td_width {
        style.width = Some(Length::Px(w));
    }
    if hints.td_valign.is_some() {
        style.vertical_align = hints.td_valign;
    }
    if hints.td_nowrap {
        style.white_space = Some(WhiteSpace::Nowrap);
    }
    if let Some(d) = hints.dir {
        style.direction = Some(d);
    } else if hints.dir_auto || (!hints.has_dir_attr && tag == "bdi" && is_html_ns) {
        style.direction =
            Some(first_strong_direction(tree, node_id, tag).unwrap_or(TextDirection::Ltr));
    }
    // Custom property resolution pass (CSS Properties & Values 1):
    // uses the element's resolved font-size, pre-computed line-height (`lh`),
    // pre-computed color (`currentcolor`), color-scheme (`light-dark()`), and
    // per-sheet declaring base URL (`<url>`/`<image>`), with unit-cycle members
    // invalidated cleanly.
    if !raw_custom.is_empty() {
        let any_color = candidates.iter().any(|c| c.block.has_color())
            || inline_block.as_ref().is_some_and(|b| b.has_color());
        let color_win = if any_color {
            crate::unit_cycles::winning_prop_decl(
                candidates,
                &important_order,
                inline_block.as_ref(),
                "color",
            )
        } else {
            None
        };
        let dark_scheme = scheme_dark_of(&style);
        let el_color = crate::unit_cycles::precompute_color(color_win, parent, dark_scheme);
        let lh_px = crate::unit_cycles::precompute_line_height_px(
            lh_win,
            unit_cycles.line_height_cyclic,
            parent,
            &fonts,
            None,
        );
        let prop_ctx = crate::props_compute::PropComputeCtx {
            fonts: &fonts,
            line_height_px: lh_px,
            root_line_height_px: None,
            color: el_color,
            dark_scheme,
            base_url: doc_base.as_deref(),
        };
        super::vars::resolve_custom_properties_layered(
            &mut style.custom,
            &raw_custom,
            &prop_ctx,
            &unit_cycles.cyclic_custom_props,
            parent,
        );
    }

    // Resolve `writing-mode` and `direction` before author box declarations so
    // logical properties (`padding-inline`, `padding-block`, `margin-inline`,
    // `margin-block`) map onto the element's final physical axes even when
    // `writing-mode` is declared in a later/higher-specificity rule.
    let pre_dialog_color = (style.color, style.color_modern);
    let pre_dialog_bg = (style.background_color, style.background_color_modern);
    if has_author {
        let any_wm_dir = !has_revert_any
            && (candidates.iter().any(|c| c.block.has_wm_or_dir())
                || inline_block.as_ref().is_some_and(|b| b.has_wm_or_dir()));
        if any_wm_dir {
            let scan_wm_dir = |st: &mut ComputedStyle, block: &ParsedDeclBlock, want_imp: bool| {
                for d in block.decls() {
                    if d.important != want_imp {
                        continue;
                    }
                    if d.name == "writing-mode" || d.name == "direction" {
                        let custom_snap = d.has_var.then(|| st.custom.clone());
                        let resolved_v: Option<std::borrow::Cow<'_, str>> =
                            if let Some(ref snap) = custom_snap {
                                super::vars::substitute_vars_cow(&d.value, snap, 0)
                            } else {
                                Some(std::borrow::Cow::Borrowed(d.value.as_str()))
                            };
                        if let Some(rv) = resolved_v {
                            super::apply_decl::apply_resolved_normal_decl(
                                st, &d.name, &rv, &fonts, parent,
                            );
                        }
                    }
                }
            };
            for c in candidates {
                if c.block.has_wm_or_dir() && c.block.has_normal_decl() {
                    scan_wm_dir(&mut style, c.block, false);
                }
            }
            if let Some(ref inline) = inline_block
                && inline.has_wm_or_dir()
                && inline.has_normal_decl()
            {
                scan_wm_dir(&mut style, inline, false);
            }
            for c in &important_order {
                if c.block.has_wm_or_dir() && c.block.has_important_decl() {
                    scan_wm_dir(&mut style, c.block, true);
                }
            }
            if let Some(ref inline) = inline_block
                && inline.has_wm_or_dir()
                && inline.has_important_decl()
            {
                scan_wm_dir(&mut style, inline, true);
            }
        }

        // Author declarations in two passes (CSS 2.1 §6.4.1). Normal pass:
        // stylesheet rules in (specificity, source order) sequence — inline
        // style last, the top of normal. Important pass on top of everything:
        // author !important beats every author-normal declaration INCLUDING
        // inline style, and inline !important beats stylesheet !important
        // (Chrome order). When any declaration uses `revert` or `revert-layer`
        // (directly or via `var()`), resolve layer/origin rollbacks against the
        // UA baseline before applying surviving declarations.
        let needs_revert_pass = has_revert_any
            || (style.custom.may_contain_revert()
                && style.custom.values().any(|v| contains_revert_ci(v)));
        // Pre-detect Ahem primary `font-family` (whose '0' advance is 1.0em per
        // CSS/WPT spec) so `ch` units in the same rule resolve against 1.0em
        // regardless of declaration order. Uses borrowed `Cow<&str>` so the 99%
        // case (no `font-family`/`font` rule on this element) allocates nothing.
        let mut pre_ff: Option<std::borrow::Cow<'_, str>> = parent
            .and_then(|p| p.font_family.as_deref())
            .map(std::borrow::Cow::Borrowed);
        let any_ff = !needs_revert_pass
            && (candidates.iter().any(|c| c.block.has_font_family_or_font())
                || inline_block
                    .as_ref()
                    .is_some_and(|b| b.has_font_family_or_font()));
        if any_ff {
            fn scan_ff<'b>(
                ff: &mut Option<std::borrow::Cow<'b, str>>,
                block: &'b ParsedDeclBlock,
                want_imp: bool,
                fonts: &FontCtx,
            ) {
                for d in block.decls() {
                    if d.important != want_imp {
                        continue;
                    }
                    if d.name == "font-family" {
                        *ff = Some(std::borrow::Cow::Borrowed(d.value.as_str()));
                    } else if d.name == "font"
                        && let Some(sh) =
                            crate::font_shorthand::parse_font_shorthand(&d.value, fonts)
                    {
                        *ff = Some(std::borrow::Cow::Owned(sh.family));
                    }
                }
            }
            for c in candidates {
                if c.block.has_font_family_or_font() && c.block.has_normal_decl() {
                    scan_ff(&mut pre_ff, c.block, false, &fonts);
                }
            }
            if let Some(ref inline) = inline_block
                && inline.has_font_family_or_font()
                && inline.has_normal_decl()
            {
                scan_ff(&mut pre_ff, inline, false, &fonts);
            }
            for c in &important_order {
                if c.block.has_font_family_or_font() && c.block.has_important_decl() {
                    scan_ff(&mut pre_ff, c.block, true, &fonts);
                }
            }
            if let Some(ref inline) = inline_block
                && inline.has_font_family_or_font()
                && inline.has_important_decl()
            {
                scan_ff(&mut pre_ff, inline, true, &fonts);
            }
        }
        let ch_ratio = if pre_ff.as_deref().is_some_and(font_family_primary_is_ahem) {
            1.0
        } else {
            0.5
        };
        let mut run_author_passes = || {
            if needs_revert_pass {
                apply_author_decls_with_revert(
                    &mut style,
                    candidates,
                    &important_order,
                    inline_block.as_ref(),
                    &fonts,
                    parent,
                );
            } else {
                for candidate in candidates {
                    if candidate.block.has_normal_decl() {
                        if candidate.base_url.is_some()
                            && block_needs_rule_base_url(candidate.block)
                        {
                            crate::unit_cycles::with_rule_base_url(candidate.base_url, || {
                                super::apply_decl::apply_parsed_decls_no_custom(
                                    &mut style,
                                    candidate.block,
                                    &fonts,
                                    Importance::Normal,
                                    parent,
                                );
                            });
                        } else {
                            super::apply_decl::apply_parsed_decls_no_custom(
                                &mut style,
                                candidate.block,
                                &fonts,
                                Importance::Normal,
                                parent,
                            );
                        }
                    }
                }
                // Inline style (same font context: inline em resolves against the
                // element's own font-size too). `RULE_BASE_URL` is always `None`
                // outside candidate blocks so `effective_base_url()` uses `DOC_BASE_URL`.
                if let Some(ref inline) = inline_block
                    && inline.has_normal_decl()
                {
                    super::apply_decl::apply_parsed_decls_no_custom(
                        &mut style,
                        inline,
                        &fonts,
                        Importance::Normal,
                        parent,
                    );
                }
                for candidate in &important_order {
                    if candidate.block.has_important_decl() {
                        if candidate.base_url.is_some()
                            && block_needs_rule_base_url(candidate.block)
                        {
                            crate::unit_cycles::with_rule_base_url(candidate.base_url, || {
                                super::apply_decl::apply_parsed_decls_no_custom(
                                    &mut style,
                                    candidate.block,
                                    &fonts,
                                    Importance::Important,
                                    parent,
                                );
                            });
                        } else {
                            super::apply_decl::apply_parsed_decls_no_custom(
                                &mut style,
                                candidate.block,
                                &fonts,
                                Importance::Important,
                                parent,
                            );
                        }
                    }
                }
                if let Some(ref inline) = inline_block
                    && inline.has_important_decl()
                {
                    super::apply_decl::apply_parsed_decls_no_custom(
                        &mut style,
                        inline,
                        &fonts,
                        Importance::Important,
                        parent,
                    );
                }
            }
        };
        if ch_ratio != 0.5 {
            crate::geom::with_ch_ratio(ch_ratio, run_author_passes);
        } else {
            run_author_passes();
        }
        if unit_cycles.font_size_cyclic {
            style.font_size = Some(parent_fs);
        } else if fs_win.is_some() && !needs_revert_pass {
            // Keep the parent-resolved pre-pass `font-size` whenever no `font` or
            // `all` shorthand participated in the author pass, so an earlier
            // `font-size: 11px` never clobbers a later winning `10em`/`2lh`/`calc()`.
            let has_fs_shorthand = candidates.iter().any(|c| c.block.has_font_or_all())
                || inline_block.as_ref().is_some_and(|b| b.has_font_or_all());
            if !has_fs_shorthand {
                style.font_size = Some(own_fs);
            }
        }
        if unit_cycles.line_height_cyclic {
            style.line_height = parent.and_then(|p| p.line_height);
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
            .filter_map(|(k, stack)| {
                if stack.is_empty() {
                    return None;
                }
                let (_, v, _) = stack.last();
                v.as_bytes()
                    .windows(4)
                    .any(|w| w.eq_ignore_ascii_case(b"var("))
                    .then(|| (k.to_string(), v.to_string()))
            })
            .collect();
        if !with_var.is_empty() {
            style.raw_custom_with_var = Some(Box::new(with_var));
        }
    }
    style
}

// Revert/font-size pre-pass and `reapply_var_decls` live in `cascade_revert.rs`.
