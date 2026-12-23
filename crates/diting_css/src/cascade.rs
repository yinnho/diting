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
use crate::parsed_decl::{
    contains_revert_ci, parse_declaration_block, CssWideKeyword, ParsedDeclBlock,
};
use crate::props;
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

/// One candidate: a compiled rule's pre-parsed declarations plus cascade rank.
#[derive(Clone, Copy)]
struct CascadeCandidate<'a> {
    block: &'a ParsedDeclBlock,
    specificity: u32,
    source_order: usize,
    layer_rank: u32,
    encap_rank: i8,
}

// Intentionally stack-inline for the 95%+ case (<=8 matched rules) to avoid
// a per-element heap allocation; boxing the inline array would defeat it.
#[allow(clippy::large_enum_variant)]
enum CandidateBuf<'a> {
    Empty,
    Inline([CascadeCandidate<'a>; 8], usize),
    Heap(Vec<CascadeCandidate<'a>>),
}

impl<'a> CandidateBuf<'a> {
    fn from_iter<I>(iter: I) -> Self
    where
        I: ExactSizeIterator<Item = CascadeCandidate<'a>>,
    {
        let len = iter.len();
        if len == 0 {
            return Self::Empty;
        }
        if len <= 8 {
            let mut it = iter;
            let first = it.next().expect("non-empty iterator");
            let mut arr = [first; 8];
            for (slot, item) in arr[1..len].iter_mut().zip(it) {
                *slot = item;
            }
            Self::Inline(arr, len)
        } else {
            Self::Heap(iter.collect())
        }
    }

    fn as_slice(&self) -> &[CascadeCandidate<'a>] {
        match self {
            Self::Empty => &[],
            Self::Inline(arr, len) => &arr[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }

    fn as_mut_slice(&mut self) -> &mut [CascadeCandidate<'a>] {
        match self {
            Self::Empty => &mut [],
            Self::Inline(arr, len) => &mut arr[..*len],
            Self::Heap(v) => v.as_mut_slice(),
        }
    }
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
    let candidates = CandidateBuf::from_iter(matched_rules.iter().enumerate().map(
        |(order, (rule, spec))| CascadeCandidate {
            block: rule.decl_block(),
            specificity: *spec & !SHADOW_ENCAPSULATED_SPEC_BIT,
            source_order: order,
            layer_rank: layers::baked_rank(rule.layer),
            encap_rank: if (*spec & SHADOW_ENCAPSULATED_SPEC_BIT) != 0 {
                -1
            } else {
                0
            },
        },
    ));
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
}

/// Zero-allocation-wrapper variant of [`cascade_element`] that indexes
/// directly into `rules` via `(rule_index, specificity)` pairs.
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
    let candidates =
        CandidateBuf::from_iter(matched_idx.iter().enumerate().map(|(order, &(ri, spec))| {
            let rule = &rules[ri];
            CascadeCandidate {
                block: rule.decl_block(),
                specificity: spec & !SHADOW_ENCAPSULATED_SPEC_BIT,
                source_order: order,
                layer_rank: layers::baked_rank(rule.layer),
                encap_rank: if (spec & SHADOW_ENCAPSULATED_SPEC_BIT) != 0 {
                    -1
                } else {
                    0
                },
            }
        }));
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
    mut candidate_buf: CandidateBuf<'_>,
    parent: Option<&ComputedStyle>,
    inline_css: Option<&str>,
    root_font_size: f32,
    viewport: (f32, f32),
) -> ComputedStyle {
    let is_dialog = tag.eq_ignore_ascii_case("dialog");
    let is_input = tag.eq_ignore_ascii_case("input");
    let is_audio = tag.eq_ignore_ascii_case("audio");
    let is_anchor = tag == "a";
    let is_td_th = matches!(tag, "td" | "th");
    let is_td_th_tr = is_td_th || tag == "tr";
    let is_iframe = tag.eq_ignore_ascii_case("iframe");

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
    let mut style = ComputedStyle {
        display: Some(init_disp),
        display_from_ua: true,
        font_weight: ua_font_weight(tag),
        text_align: ua_text_align(tag),
        list_style_type: ua_list_style(tag),
        ..Default::default()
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
    if let Some((px, line)) = ua_border(tag) {
        if !(is_iframe && hints.iframe_frameborder_zero) {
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
    if let Some(d) = ua_text_decoration(tag) {
        if !(tag == "a" && !linked_anchor) {
            style.text_decoration_line = Some(d);
        }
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
    if candidate_buf.as_slice().len() > 1 {
        candidate_buf
            .as_mut_slice()
            .sort_by_key(|c| (c.encap_rank, c.layer_rank, c.specificity, c.source_order));
    }
    let candidates: &[CascadeCandidate<'_>] = candidate_buf.as_slice();
    // Parse inline style ONCE for the whole cascade (shared by font-size,
    // custom-property, normal, !important, and revert passes).
    let inline_block: Option<ParsedDeclBlock> = inline_css
        .filter(|s| !s.is_empty())
        .map(parse_declaration_block);
    // !important inverts encapsulation context and layer order. Skip building
    // the inverted order when no matched rule carries any `!important` decl.
    let any_rule_important = candidates.iter().any(|c| c.block.has_any_important());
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
    let parent_fonts = FontCtx {
        own: parent_fs,
        root: root_font_size,
        viewport_w: viewport.0,
        viewport_h: viewport.1,
    };
    let mut fs_decl: Option<CssLength> = None;
    let mut fs_inherit = false;
    let has_revert_any = candidates.iter().any(|c| c.block.has_revert())
        || inline_block.as_ref().is_some_and(|b| b.has_revert());
    if !has_revert_any {
        for candidate in candidates {
            if candidate.block.has_font_size() {
                let (d, inherit) = last_font_size_decl(candidate.block, &parent_fonts);
                if d.is_some() || inherit {
                    fs_decl = d;
                    fs_inherit = inherit;
                }
            }
        }
        if let Some(ref inline) = inline_block {
            if inline.has_font_size() {
                let (d, inherit) = last_font_size_decl(inline, &parent_fonts);
                if d.is_some() || inherit {
                    fs_decl = d;
                    fs_inherit = inherit;
                }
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
    // SVG 2 UA stylesheet rule: `svg:not(:root) { overflow: hidden; }`.
    if tag == "svg" && parent.is_some() {
        style.overflow_x = Some(crate::style_kw::Overflow::Hidden);
        style.overflow_y = Some(crate::style_kw::Overflow::Hidden);
    }
    // SVG presentation attribute `clip-path` (lower priority than author CSS).
    if !is_html_ns {
        if let Some(cp) = tree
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
    // Custom property cascade pass first (CSS Properties & Values 1):
    // cascade raw token streams across normal + !important passes (preserving
    // empty-whitespace `--x: ;` values and layer-aware `revert`/`revert-layer`),
    // then resolve var() dependencies, syntax validation, and computed-value
    // normalization before normal properties read style.custom.
    let raw_custom = collect_cascaded_custom(candidates, &important_order, inline_block.as_ref());
    if !raw_custom.is_empty() {
        super::vars::resolve_custom_properties_layered(&mut style, &raw_custom, &fonts, parent);
    }

    // Resolve `writing-mode` and `direction` before author box declarations so
    // logical properties (`padding-inline`, `padding-block`, `margin-inline`,
    // `margin-block`) map onto the element's final physical axes even when
    // `writing-mode` is declared in a later/higher-specificity rule.
    if !has_revert_any {
        let scan_wm_dir = |st: &mut ComputedStyle, block: &ParsedDeclBlock, want_imp: bool| {
            for d in block.decls() {
                if d.important != want_imp {
                    continue;
                }
                if d.name == "writing-mode" || d.name == "direction" {
                    let resolved_v = if d.has_var {
                        super::vars::substitute_vars(&d.value, &st.custom, 0)
                    } else {
                        Some(d.value.clone())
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
            if c.block.has_normal_decl() {
                scan_wm_dir(&mut style, c.block, false);
            }
        }
        if let Some(ref inline) = inline_block {
            if inline.has_normal_decl() {
                scan_wm_dir(&mut style, inline, false);
            }
        }
        for c in &important_order {
            if c.block.has_important_decl() {
                scan_wm_dir(&mut style, c.block, true);
            }
        }
        if let Some(ref inline) = inline_block {
            if inline.has_important_decl() {
                scan_wm_dir(&mut style, inline, true);
            }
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
    let pre_dialog_color = (style.color, style.color_modern);
    let pre_dialog_bg = (style.background_color, style.background_color_modern);
    let needs_revert_pass = has_revert_any
        || (style.custom.may_contain_revert()
            && style.custom.values().any(|v| contains_revert_ci(v)));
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
                super::apply_decl::apply_parsed_decls_no_custom(
                    &mut style,
                    candidate.block,
                    &fonts,
                    Importance::Normal,
                    parent,
                );
            }
        }
        // Inline style (same font context: inline em resolves against the
        // element's own font-size too).
        if let Some(ref inline) = inline_block {
            if inline.has_normal_decl() {
                super::apply_decl::apply_parsed_decls_no_custom(
                    &mut style,
                    inline,
                    &fonts,
                    Importance::Normal,
                    parent,
                );
            }
        }
        for candidate in &important_order {
            if candidate.block.has_important_decl() {
                super::apply_decl::apply_parsed_decls_no_custom(
                    &mut style,
                    candidate.block,
                    &fonts,
                    Importance::Important,
                    parent,
                );
            }
        }
        if let Some(ref inline) = inline_block {
            if inline.has_important_decl() {
                super::apply_decl::apply_parsed_decls_no_custom(
                    &mut style,
                    inline,
                    &fonts,
                    Importance::Important,
                    parent,
                );
            }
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
fn parse_font_size_with_math(raw: &str, parent_fonts: &FontCtx) -> Option<CssLength> {
    if let Some(d) = parse_font_size_len(raw) {
        return Some(d);
    }
    let t = raw.trim();
    if let Some(crate::geom::Length::Px(px)) =
        crate::calc::eval_math_call_with(t, parent_fonts, Some(parent_fonts.own))
    {
        if px.is_finite() && px >= 0.0 {
            return Some(CssLength::Px(px));
        }
    }
    None
}

fn last_font_size_decl(
    block: &ParsedDeclBlock,
    parent_fonts: &FontCtx,
) -> (Option<CssLength>, bool) {
    let mut found = None;
    let mut inherit = false;
    for decl in block.decls() {
        if decl.name == "font-size" {
            if let Some(d) = parse_font_size_with_math(&decl.value, parent_fonts) {
                found = Some(d);
                inherit = false;
            } else if decl.css_wide == Some(CssWideKeyword::Inherit) {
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

fn layer_key_id(lk: LayerKey) -> u64 {
    ((lk.important as u64) << 48)
        | (((lk.encap as u8) as u64) << 40)
        | ((lk.inline as u64) << 32)
        | (lk.layer as u64)
}

fn collect_cascaded_custom(
    candidates: &[CascadeCandidate<'_>],
    important_order: &[&CascadeCandidate<'_>],
    inline_block: Option<&ParsedDeclBlock>,
) -> std::collections::HashMap<String, Vec<(u64, String)>> {
    if !candidates.iter().any(|c| c.block.has_custom_prop_decl())
        && !inline_block.is_some_and(|b| b.has_custom_prop_decl())
    {
        return std::collections::HashMap::new();
    }
    let mut seq: Vec<(LayerKey, String, String)> = Vec::new();
    let mut push_block = |lk: LayerKey, block: &ParsedDeclBlock, want_imp: bool| {
        if want_imp {
            if !block.has_custom_important() {
                return;
            }
        } else if !block.has_custom_normal() {
            return;
        }
        for decl in block.decls() {
            if decl.is_custom && decl.important == want_imp {
                seq.push((lk, decl.name.clone(), decl.value.clone()));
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
        push_block(lk, c.block, false);
    }
    if let Some(inline) = inline_block {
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
        push_block(lk, c.block, true);
    }
    if let Some(inline) = inline_block {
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

fn resolve_font_size_with_revert<'a>(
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

fn apply_author_decls_with_revert(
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
                match super::vars::substitute_vars(&decl.value, &custom_snapshot, 0) {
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
        super::apply_decl::apply_resolved_normal_decl(style, &name, &val, fonts, parent);
    }
}
