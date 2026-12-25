//! Declaration appliers: flex, grid, box alignment, and multi-column properties.
//!
//! Extracted from `apply_layout.rs`; `apply_one` dispatches here via `apply_flex_grid`.

use crate::computed::ComputedStyle;
use crate::geom::{FontCtx, Length};
use crate::grid_areas::parse_grid_line;
use crate::len_parse::{
    GridAreasTemplate, css_len, grid_areas_css, parse_grid_area, parse_grid_areas_template,
    parse_grid_auto_flow, parse_grid_template_areas, parse_grid_tracks, parse_num_f32,
    specified_auto_tracks, specified_track_list, split_sides,
};
use crate::style_kw::{
    AlignContentMode, AlignMode, ColCount, ColWidth, ColumnSpan, FlexDirection, FlexWrapMode,
    GridTrack, JustifyMode, parse_column_count_token, parse_column_width_token,
    parse_columns_shorthand,
};

struct ParsedGridShorthand {
    rows: Option<Vec<GridTrack>>,
    cols: Option<Vec<GridTrack>>,
    rows_css: Option<String>,
    cols_css: Option<String>,
    /// `None` is the initial `row`. `dense` is the row-axis dense form.
    flow: Option<String>,
    auto_rows: Option<String>,
    auto_cols: Option<String>,
}

// Cold grid-track slot is `Option<Box<Vec<_>>>` (8 B inline vs 24 B `Vec`)
// to keep `ComputedStyle` compact on non-grid elements.
#[allow(clippy::box_collection)]
fn set_grid_tracks(
    v: &str,
    tracks: &mut Option<Box<Vec<GridTrack>>>,
    specified: &mut Option<String>,
    fonts: &FontCtx,
) -> bool {
    if v.eq_ignore_ascii_case("none") {
        *tracks = None;
        *specified = None;
        return true;
    }
    match (parse_grid_tracks(v, fonts), specified_track_list(v, fonts)) {
        (Some(parsed), Some(css)) => {
            *tracks = Some(Box::new(parsed));
            *specified = Some(css);
            true
        }
        _ => false,
    }
}

fn set_auto_tracks(v: &str, slot: &mut Option<String>, fonts: &FontCtx) -> bool {
    match specified_auto_tracks(v, fonts) {
        Some(css) => {
            *slot = Some(css);
            true
        }
        None => false,
    }
}

fn split_one_slash(v: &str) -> Option<(&str, &str)> {
    let mut depth = 0i32;
    let mut at = None;
    for (i, c) in v.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            '/' if depth == 0 => {
                if at.is_some() {
                    return None;
                }
                at = Some(i);
            }
            _ => {}
        }
    }
    let i = at?;
    Some((v[..i].trim(), v[i + 1..].trim()))
}

fn paren_tokens(v: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = None;
    for (i, c) in v.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            ch if ch.is_whitespace() && depth == 0 => {
                if let Some(s) = start.take() {
                    out.push(&v[s..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(s) = start {
        out.push(&v[s..]);
    }
    out
}

fn side_has_auto_flow(side: &str) -> bool {
    paren_tokens(side)
        .iter()
        .any(|t| t.eq_ignore_ascii_case("auto-flow"))
}

/// `(dense, optional auto-track spelling)`.
fn parse_auto_flow_side(side: &str, fonts: &FontCtx) -> Option<(bool, Option<String>)> {
    let mut dense = false;
    let mut saw = false;
    let mut rest = String::new();
    for tok in paren_tokens(side) {
        if tok.eq_ignore_ascii_case("auto-flow") {
            if saw {
                return None;
            }
            saw = true;
        } else if tok.eq_ignore_ascii_case("dense") {
            if dense {
                return None;
            }
            dense = true;
        } else {
            if !rest.is_empty() {
                rest.push(' ');
            }
            rest.push_str(tok);
        }
    }
    if !saw {
        return None;
    }
    if rest.is_empty() {
        return Some((dense, None));
    }
    // Auto tracks are `<track-size>+`. A line name makes the shorthand invalid.
    if rest.contains('[') {
        return None;
    }
    parse_grid_tracks(&rest, fonts)?;
    Some((dense, Some(specified_track_list(&rest, fonts)?)))
}

fn parse_track_side(
    side: &str,
    fonts: &FontCtx,
) -> Option<(Option<Vec<GridTrack>>, Option<String>)> {
    let t = side.trim();
    if t.is_empty() {
        return None;
    }
    if t.eq_ignore_ascii_case("none") {
        return Some((None, None));
    }
    let parsed = parse_grid_tracks(t, fonts)?;
    Some((Some(parsed), Some(specified_track_list(t, fonts)?)))
}

fn parse_grid_shorthand(v: &str, fonts: &FontCtx) -> Option<ParsedGridShorthand> {
    let v = v.trim();
    if v.contains('\'') || v.contains('"') {
        return None;
    }
    if !v.contains('/') {
        if v.eq_ignore_ascii_case("none") {
            return Some(ParsedGridShorthand {
                rows: None,
                cols: None,
                rows_css: None,
                cols_css: None,
                flow: None,
                auto_rows: None,
                auto_cols: None,
            });
        }
        return None;
    }
    let (left, right) = split_one_slash(v)?;
    let left_flow = side_has_auto_flow(left);
    let right_flow = side_has_auto_flow(right);
    if left_flow && right_flow {
        return None;
    }
    if left_flow {
        let (dense, auto_rows) = parse_auto_flow_side(left, fonts)?;
        let (cols, cols_css) = parse_track_side(right, fonts)?;
        return Some(ParsedGridShorthand {
            rows: None,
            cols,
            rows_css: None,
            cols_css,
            flow: dense.then(|| "dense".to_string()),
            auto_rows,
            auto_cols: None,
        });
    }
    if right_flow {
        let (rows, rows_css) = parse_track_side(left, fonts)?;
        let (dense, auto_cols) = parse_auto_flow_side(right, fonts)?;
        return Some(ParsedGridShorthand {
            rows,
            cols: None,
            rows_css,
            cols_css: None,
            flow: Some(if dense { "column dense" } else { "column" }.to_string()),
            auto_rows: None,
            auto_cols,
        });
    }
    let (rows, rows_css) = parse_track_side(left, fonts)?;
    let (cols, cols_css) = parse_track_side(right, fonts)?;
    Some(ParsedGridShorthand {
        rows,
        cols,
        rows_css,
        cols_css,
        flow: None,
        auto_rows: None,
        auto_cols: None,
    })
}

fn assign_grid_areas(style: &mut ComputedStyle, t: GridAreasTemplate, reset_auto: bool) {
    style.grid_template_rows = Some(Box::new(t.rows));
    style.grid_template_columns = t.cols.map(Box::new);
    style.grid_template_areas = Some(Box::new(t.areas));
    style.grid_rows_specified = Some(t.rows_css);
    style.grid_cols_specified = t.cols_css;
    style.grid_areas_specified = Some(t.areas_css);
    if reset_auto {
        style.grid_auto_flow_specified = None;
        style.grid_auto_rows_specified = None;
        style.grid_auto_cols_specified = None;
    }
}

/// One value copies to both axes. Two values are align then justify.
fn place_pair(v: &str) -> Option<(String, String)> {
    let toks = split_sides(v);
    let low: Vec<String> = toks.iter().map(|t| t.to_ascii_lowercase()).collect();
    match low.as_slice() {
        [one] => Some((one.clone(), one.clone())),
        [a, j] => Some((a.clone(), j.clone())),
        _ => None,
    }
}

enum AxisKw<T> {
    Initial,
    Set(T),
}

fn justify_kw(t: &str) -> Option<AxisKw<JustifyMode>> {
    Some(match t {
        "normal" | "auto" => AxisKw::Initial,
        "flex-start" => AxisKw::Set(JustifyMode::FlexStart),
        "start" => AxisKw::Set(JustifyMode::Start),
        "flex-end" => AxisKw::Set(JustifyMode::FlexEnd),
        "end" => AxisKw::Set(JustifyMode::End),
        "center" => AxisKw::Set(JustifyMode::Center),
        "space-between" => AxisKw::Set(JustifyMode::SpaceBetween),
        "space-around" => AxisKw::Set(JustifyMode::SpaceAround),
        "space-evenly" => AxisKw::Set(JustifyMode::SpaceEvenly),
        _ => return None,
    })
}

fn align_content_kw(t: &str) -> Option<AxisKw<AlignContentMode>> {
    Some(match t {
        "normal" | "auto" => AxisKw::Initial,
        "flex-start" => AxisKw::Set(AlignContentMode::FlexStart),
        "start" => AxisKw::Set(AlignContentMode::Start),
        "flex-end" => AxisKw::Set(AlignContentMode::FlexEnd),
        "end" => AxisKw::Set(AlignContentMode::End),
        "center" => AxisKw::Set(AlignContentMode::Center),
        "stretch" => AxisKw::Set(AlignContentMode::Stretch),
        "space-between" => AxisKw::Set(AlignContentMode::SpaceBetween),
        "space-around" => AxisKw::Set(AlignContentMode::SpaceAround),
        "space-evenly" => AxisKw::Set(AlignContentMode::SpaceEvenly),
        _ => return None,
    })
}

fn align_kw(t: &str) -> Option<AxisKw<AlignMode>> {
    Some(match t {
        "normal" => AxisKw::Initial,
        "stretch" => AxisKw::Set(AlignMode::Stretch),
        "flex-start" => AxisKw::Set(AlignMode::FlexStart),
        "start" => AxisKw::Set(AlignMode::Start),
        "center" => AxisKw::Set(AlignMode::Center),
        "flex-end" => AxisKw::Set(AlignMode::FlexEnd),
        "end" => AxisKw::Set(AlignMode::End),
        _ => return None,
    })
}

fn align_self_kw(t: &str) -> Option<AxisKw<AlignMode>> {
    Some(match t {
        "auto" | "normal" => AxisKw::Initial,
        "stretch" => AxisKw::Set(AlignMode::Stretch),
        "flex-start" => AxisKw::Set(AlignMode::FlexStart),
        "start" => AxisKw::Set(AlignMode::Start),
        "center" => AxisKw::Set(AlignMode::Center),
        "flex-end" => AxisKw::Set(AlignMode::FlexEnd),
        "end" => AxisKw::Set(AlignMode::End),
        _ => return None,
    })
}

/// `justify-items` / `justify-self`, including the legacy keyword forms.
fn justify_item_kw(t: &str) -> Option<AxisKw<JustifyMode>> {
    Some(match t {
        "auto" | "normal" | "legacy" => AxisKw::Initial,
        "flex-start" => AxisKw::Set(JustifyMode::FlexStart),
        "start" | "self-start" => AxisKw::Set(JustifyMode::Start),
        "left" | "legacy left" => AxisKw::Set(JustifyMode::FlexStart),
        "stretch" => AxisKw::Set(JustifyMode::Stretch),
        "center" | "legacy center" => AxisKw::Set(JustifyMode::Center),
        "flex-end" => AxisKw::Set(JustifyMode::FlexEnd),
        "end" | "self-end" => AxisKw::Set(JustifyMode::End),
        "right" | "legacy right" => AxisKw::Set(JustifyMode::FlexEnd),
        _ => return None,
    })
}

fn axis_slot<T>(kw: AxisKw<T>) -> Option<T> {
    match kw {
        AxisKw::Initial => None,
        AxisKw::Set(v) => Some(v),
    }
}

/// One parenthesis-aware token. A second token rejects the longhand.
fn one_col_token(v: &str) -> Option<String> {
    let toks = split_sides(v);
    if toks.len() == 1 {
        Some(toks[0].to_ascii_lowercase())
    } else {
        None
    }
}

/// `apply_one` family: flex and grid alignment and tracks.
/// `None` = not this family's property; the caller tries the next one.
pub(crate) fn apply_flex_grid(
    style: &mut ComputedStyle,
    name: &str,
    _value: &str,
    v: &str,
    fonts: &FontCtx,
) -> Option<bool> {
    let len = |val: &str| css_len(val, fonts);
    Some(match name {
        "flex-direction" => {
            style.flex_direction = match v {
                "row" => Some(FlexDirection::Row),
                "row-reverse" => Some(FlexDirection::RowReverse),
                "column" => Some(FlexDirection::Column),
                "column-reverse" => Some(FlexDirection::ColumnReverse),
                _ => return Some(false),
            };
            true
        }
        "flex-wrap" => {
            style.flex_wrap = match v {
                "nowrap" => Some(FlexWrapMode::NoWrap),
                "wrap" => Some(FlexWrapMode::Wrap),
                _ => return Some(false),
            };
            true
        }
        "justify-content" => match justify_kw(v) {
            Some(mode) => {
                style.justify_content = axis_slot(mode);
                true
            }
            None => false,
        },
        "align-items" => match align_kw(v) {
            Some(mode) => {
                style.align_items = axis_slot(mode);
                true
            }
            None => false,
        },
        // Cross-axis line/track distribution (blitz#1059). `normal`/`auto`
        // = the initial value, kept unset like the computed-value face
        // answers "normal"; `safe `/`unsafe ` prefixes drop like
        // align-self's.
        "align-content" => {
            let v = v
                .trim()
                .strip_prefix("safe ")
                .or_else(|| v.trim().strip_prefix("unsafe "))
                .unwrap_or(v.trim());
            style.align_content = match align_content_kw(v) {
                Some(mode) => axis_slot(mode),
                None => return Some(false),
            };
            true
        }
        // Item-side self-alignment (#188-2, blitz#977). `auto`/`normal`
        // defer to the container (stored as None); `safe `/`unsafe `
        // prefixes drop (alignment subjects only, they don't move the
        // static position for our purposes). `baseline` on a sole
        // out-of-flow item pins to its start edge — FlexStart is the
        // measurable approximation.
        "align-self" => {
            let v = v
                .strip_prefix("safe ")
                .or_else(|| v.strip_prefix("unsafe "))
                .unwrap_or(v);
            style.align_self = match v {
                "auto" | "normal" => None,
                "stretch" => Some(AlignMode::Stretch),
                "flex-start" | "self-start" | "baseline" | "first baseline" => {
                    Some(AlignMode::FlexStart)
                }
                "start" => Some(AlignMode::Start),
                "center" => Some(AlignMode::Center),
                "flex-end" | "self-end" | "last baseline" => Some(AlignMode::FlexEnd),
                "end" => Some(AlignMode::End),
                _ => return Some(false),
            };
            true
        }
        "justify-self" => {
            let v = v
                .strip_prefix("safe ")
                .or_else(|| v.strip_prefix("unsafe "))
                .unwrap_or(v);
            style.justify_self = match justify_item_kw(v) {
                Some(mode) => axis_slot(mode),
                None => return Some(false),
            };
            true
        }
        "justify-items" => {
            let v = v
                .strip_prefix("safe ")
                .or_else(|| v.strip_prefix("unsafe "))
                .unwrap_or(v);
            style.justify_items = match justify_item_kw(v) {
                Some(mode) => axis_slot(mode),
                None => return Some(false),
            };
            true
        }
        "place-content" => match place_pair(v) {
            Some((a, j)) => match (align_content_kw(&a), justify_kw(&j)) {
                (Some(ac), Some(jc)) => {
                    style.align_content = axis_slot(ac);
                    style.justify_content = axis_slot(jc);
                    true
                }
                _ => false,
            },
            None => false,
        },
        "place-items" => match place_pair(v) {
            Some((a, j)) => match (align_kw(&a), justify_item_kw(&j)) {
                (Some(ai), Some(ji)) => {
                    style.align_items = axis_slot(ai);
                    style.justify_items = axis_slot(ji);
                    true
                }
                _ => false,
            },
            None => false,
        },
        "place-self" => match place_pair(v) {
            Some((a, j)) => match (align_self_kw(&a), justify_item_kw(&j)) {
                (Some(aself), Some(jself)) => {
                    style.align_self = axis_slot(aself);
                    style.justify_self = axis_slot(jself);
                    true
                }
                _ => false,
            },
            None => false,
        },
        "flex-grow" => {
            style.flex_grow = parse_num_f32(v);
            style.flex_grow.is_some()
        }
        "flex-shrink" => {
            style.flex_shrink = parse_num_f32(v);
            style.flex_shrink.is_some()
        }
        // `flex` shorthand (css-flexbox-1 §7.1.1):
        // `none | [ <'flex-grow'> <'flex-shrink'>? || <'flex-basis'> ]`.
        // The gotcha: omitted components take the SHORTHAND's initial values
        // (1 / 1 / 0%), not the longhands' (0 / 1 / auto) — `flex: 1` is
        // `1 1 0%`, so equal-grow cards align even with unequal content,
        // and `flex: 0 0 100vw` (the deck/carousel idiom, #61) sizes empty
        // items. Tokens classify positionally: numbers fill grow then
        // shrink, a length/percent/`auto` fills basis, either order (`||`
        // admits `flex: 100px 0`). Like every shorthand it sets all three
        // sub-longhands, so it resets earlier longhand writes.
        "flex" => {
            if v.eq_ignore_ascii_case("none") {
                style.flex_grow = Some(0.0);
                style.flex_shrink = Some(0.0);
                style.flex_basis = None; // auto
                true
            } else if v.eq_ignore_ascii_case("auto") {
                style.flex_grow = Some(1.0);
                style.flex_shrink = Some(1.0);
                style.flex_basis = None; // auto
                true
            } else {
                let mut grow: Option<f32> = None;
                let mut shrink: Option<f32> = None;
                // Some(None) = explicit `auto`; bare None = omitted → 0%.
                let mut basis: Option<Option<Length>> = None;
                for tok in split_sides(v) {
                    let t = tok.trim();
                    if t.eq_ignore_ascii_case("auto") {
                        if basis.is_some() {
                            return Some(false);
                        }
                        basis = Some(None);
                    } else if let Some(n) = parse_num_f32(t) {
                        if grow.is_none() {
                            grow = Some(n);
                        } else if shrink.is_none() {
                            shrink = Some(n);
                        } else if n == 0.0 && basis.is_none() {
                            // Unitless `0` is a valid `<length>` for `flex-basis`
                            // (e.g. `flex: 1 1 0`, minified by Angular/cssnano/esbuild).
                            basis = Some(Some(Length::Px(0.0)));
                        } else {
                            return Some(false);
                        }
                    } else if let Some(l) = len(t) {
                        if basis.is_some() {
                            return Some(false);
                        }
                        basis = Some(Some(l));
                    } else {
                        return Some(false);
                    }
                }
                match grow {
                    Some(g) => {
                        style.flex_grow = Some(g);
                        style.flex_shrink = Some(shrink.unwrap_or(1.0));
                        // Explicit `auto` (Some(None)) must survive — only an
                        // omitted basis becomes the shorthand's 0% initial.
                        style.flex_basis = match basis {
                            Some(b) => b,
                            None => Some(Length::Percent(0.0)),
                        };
                        true
                    }
                    // No number anywhere (`flex: auto`-less forms like
                    // `flex: 10px`) are invalid — drop the declaration.
                    None => false,
                }
            }
        }
        "flex-basis" => {
            // <length-percentage> | auto (the initial value, stays None).
            style.flex_basis = len(v);
            style.flex_basis.is_some()
        }
        "gap" => {
            let vals: Vec<Option<Length>> = split_sides(v).into_iter().map(&len).collect();
            match vals.as_slice() {
                [Some(one)] => {
                    style.column_gap = Some(*one);
                    style.row_gap = Some(*one);
                    true
                }
                // CSS gap is <row-gap> <column-gap>, not column then row.
                [Some(row), Some(col)] => {
                    style.row_gap = Some(*row);
                    style.column_gap = Some(*col);
                    true
                }
                // One invalid component invalidates the whole declaration
                // (CSS syntax) — no partial application. `auto` is not in
                // gap's grammar: len() rejects it, same outcome.
                _ => false,
            }
        }
        "column-gap" => {
            style.column_gap = len(v);
            style.column_gap.is_some()
        }
        "row-gap" => {
            style.row_gap = len(v);
            style.row_gap.is_some()
        }
        "grid-template-columns" => set_grid_tracks(
            v,
            &mut style.grid_template_columns,
            &mut style.grid_cols_specified,
            fonts,
        ),
        "grid-template-rows" => set_grid_tracks(
            v,
            &mut style.grid_template_rows,
            &mut style.grid_rows_specified,
            fonts,
        ),
        "grid-auto-rows" => set_auto_tracks(v, &mut style.grid_auto_rows_specified, fonts),
        "grid-auto-columns" => set_auto_tracks(v, &mut style.grid_auto_cols_specified, fonts),
        "grid-template-areas" => {
            if v.eq_ignore_ascii_case("none") {
                style.grid_template_areas = None;
                style.grid_areas_specified = None;
                true
            } else {
                match parse_grid_template_areas(v) {
                    Some(areas) => {
                        style.grid_areas_specified = Some(grid_areas_css(&areas));
                        style.grid_template_areas = Some(Box::new(areas));
                        true
                    }
                    None => false,
                }
            }
        }
        // `grid` shorthand. The areas form (`'a a' / 1fr 1fr`) sets rows,
        // columns and areas, and resets the auto-* longhands. A grid
        // container's used px still comes from layout.
        "grid" => {
            if v.contains('\'') || v.contains('"') {
                match parse_grid_areas_template(v, fonts) {
                    Some(t) => {
                        assign_grid_areas(style, t, true);
                        true
                    }
                    None => false,
                }
            } else {
                match parse_grid_shorthand(v, fonts) {
                    Some(g) => {
                        style.grid_template_rows = g.rows.map(Box::new);
                        style.grid_template_columns = g.cols.map(Box::new);
                        style.grid_template_areas = None;
                        style.grid_rows_specified = g.rows_css;
                        style.grid_cols_specified = g.cols_css;
                        style.grid_areas_specified = None;
                        style.grid_auto_flow_specified = g.flow;
                        style.grid_auto_rows_specified = g.auto_rows;
                        style.grid_auto_cols_specified = g.auto_cols;
                        true
                    }
                    None => false,
                }
            }
        }
        // Shorthand `none`, `rows / columns`, or the areas form. All three
        // set rows, columns and areas together. Unlike `grid`, this does
        // not reset grid-auto-flow / grid-auto-rows / columns. A value with
        // no slash and no area strings is invalid, so the previous template
        // stays.
        "grid-template" => {
            if v.eq_ignore_ascii_case("none") {
                style.grid_template_rows = None;
                style.grid_template_columns = None;
                style.grid_template_areas = None;
                style.grid_rows_specified = None;
                style.grid_cols_specified = None;
                style.grid_areas_specified = None;
                true
            } else if v.contains('\'') || v.contains('"') {
                match parse_grid_areas_template(v, fonts) {
                    Some(t) => {
                        assign_grid_areas(style, t, false);
                        true
                    }
                    None => false,
                }
            } else if let Some((rows, cols)) = split_one_slash(v) {
                // Parse both sides before writing. One invalid side drops
                // the whole declaration.
                match (parse_track_side(rows, fonts), parse_track_side(cols, fonts)) {
                    (Some((rows, rows_css)), Some((cols, cols_css))) => {
                        style.grid_template_rows = rows.map(Box::new);
                        style.grid_template_columns = cols.map(Box::new);
                        style.grid_rows_specified = rows_css;
                        style.grid_cols_specified = cols_css;
                        style.grid_template_areas = None;
                        style.grid_areas_specified = None;
                        true
                    }
                    _ => false,
                }
            } else {
                false
            }
        }
        "grid-auto-flow" => match parse_grid_auto_flow(v) {
            Some(flow) => {
                style.grid_auto_flow_specified = flow;
                true
            }
            None => false,
        },
        "grid-row-start" => match parse_grid_line(v.trim()) {
            Some(l) => {
                style.grid_row_start = (l != "auto").then_some(l);
                true
            }
            None => false,
        },
        "grid-row-end" => match parse_grid_line(v.trim()) {
            Some(l) => {
                style.grid_row_end = (l != "auto").then_some(l);
                true
            }
            None => false,
        },
        "grid-column-start" => match parse_grid_line(v.trim()) {
            Some(l) => {
                style.grid_column_start = (l != "auto").then_some(l);
                true
            }
            None => false,
        },
        "grid-column-end" => match parse_grid_line(v.trim()) {
            Some(l) => {
                style.grid_column_end = (l != "auto").then_some(l);
                true
            }
            None => false,
        },
        "grid-row" | "grid-column" => {
            let parts: Vec<&str> = v.split('/').map(str::trim).collect();
            if parts.is_empty() || parts.len() > 2 || parts.iter().any(|p| p.is_empty()) {
                false
            } else if let Some(s) = parse_grid_line(parts[0]) {
                let end_opt = if parts.len() == 2 {
                    parse_grid_line(parts[1]).map(|e| (e != "auto").then_some(e))
                } else {
                    let is_bare_ident =
                        s != "auto" && !s.contains(' ') && s.parse::<i32>().is_err();
                    Some(if is_bare_ident { Some(s.clone()) } else { None })
                };
                if let Some(e) = end_opt {
                    let s_opt = (s != "auto").then_some(s);
                    if name == "grid-row" {
                        style.grid_row_start = s_opt;
                        style.grid_row_end = e;
                    } else {
                        style.grid_column_start = s_opt;
                        style.grid_column_end = e;
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            }
        }
        // `<name>` fills all four lines. Up to four grid lines are
        // `row-start / column-start / row-end / column-end`.
        "grid-area" => match parse_grid_area(v) {
            Some(g) => {
                style.grid_area = g.area_name.map(String::into_boxed_str);
                style.grid_row_start = g.row_start;
                style.grid_row_end = g.row_end;
                style.grid_column_start = g.column_start;
                style.grid_column_end = g.column_end;
                true
            }
            None => false,
        },
        "column-width" => {
            match one_col_token(v).and_then(|t| parse_column_width_token(&t, fonts)) {
                Some(ColWidth::Auto) => {
                    style.column_width = None;
                    true
                }
                Some(ColWidth::Px(px)) => {
                    style.column_width = Some(Length::Px(px));
                    true
                }
                None => false,
            }
        }
        "column-count" => match one_col_token(v).and_then(|t| parse_column_count_token(&t)) {
            Some(ColCount::Auto) => {
                style.column_count = None;
                true
            }
            Some(ColCount::N(n)) => {
                style.column_count = Some(n);
                true
            }
            None => false,
        },
        "column-span" => match v.to_ascii_lowercase().as_str() {
            "none" => {
                style.column_span = Some(ColumnSpan::None);
                true
            }
            "all" => {
                style.column_span = Some(ColumnSpan::All);
                true
            }
            _ => false,
        },
        "animation-timeline" => {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Some(false);
            }
            let low = trimmed.to_ascii_lowercase();
            let ok = low == "auto"
                || low == "none"
                || trimmed.starts_with("--")
                || low.starts_with("scroll(")
                || low.starts_with("view(");
            if !ok {
                return Some(false);
            }
            style.animation_timeline = Some(
                trimmed
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .into_boxed_str(),
            );
            true
        }
        "animation-range-start" | "animation-range-end" => {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Some(false);
            }
            let norm = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
            let parts: Vec<&str> = norm.split_whitespace().collect();
            let is_range_name = |s: &str| {
                matches!(
                    s.to_ascii_lowercase().as_str(),
                    "cover" | "contain" | "entry" | "exit" | "entry-crossing" | "exit-crossing"
                )
            };
            let is_offset = |s: &str| css_len(s, fonts).is_some();
            let valid = match parts.as_slice() {
                [one] => one.eq_ignore_ascii_case("normal") || is_range_name(one) || is_offset(one),
                [first, second] => is_range_name(first) && is_offset(second),
                _ => false,
            };
            if !valid {
                return Some(false);
            }
            let spelled = if parts.len() == 1 && parts[0].eq_ignore_ascii_case("normal") {
                "normal".to_string()
            } else {
                parts
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        if i == 0 && is_range_name(p) {
                            p.to_ascii_lowercase()
                        } else {
                            (*p).to_string()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            if name == "animation-range-start" {
                style.animation_range_start = Some(spelled.into_boxed_str());
            } else {
                style.animation_range_end = Some(spelled.into_boxed_str());
            }
            true
        }
        "columns" => match parse_columns_shorthand(v, fonts) {
            Some((width, count)) => {
                style.column_width = match width {
                    ColWidth::Auto => None,
                    ColWidth::Px(px) => Some(Length::Px(px)),
                };
                style.column_count = match count {
                    ColCount::Auto => None,
                    ColCount::N(n) => Some(n),
                };
                true
            }
            None => false,
        },
        _ => return None,
    })
}
