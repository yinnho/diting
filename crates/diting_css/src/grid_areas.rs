//! CSS Grid named track lists, `repeat()`, `grid-template-areas`, `grid-auto-flow`,
//! and `grid-area` line parsing.
//!
//! Split partner of `len_parse.rs`.

use crate::geom::FontCtx;
use crate::len_parse::{
    css_num, fit_content_css, math_tree_css, next_track_token, paren_fn_inner,
    parse_grid_track_token, split_first_top_comma, strip_unit, track_calc_css, track_calc_size,
    track_fit_content, track_math_size, track_px, unitless_zero, CssF32,
};
use crate::style_kw::{GridTrack, TrackSize};

/// Whitespace-separated track list: `1fr 2fr 100px auto`, plus line names.
/// Unknown tokens abort the whole declaration (browsers drop it entirely).
pub(crate) fn parse_grid_tracks(v: &str, fonts: &FontCtx) -> Option<Vec<GridTrack>> {
    Some(parse_named_tracks(v, fonts)?.tracks)
}

/// Chrome's computed track list. `repeat()` stays. A bare zero becomes
/// `0px`, `minmax(0, 1fr)` becomes `minmax(0px, 1fr)`, and `11.5rem`
/// becomes `184px`. `0fr` and `0%` stay flex and percent. Line names stay
/// in source order; an empty `[]` is omitted.
pub(crate) fn specified_track_list(v: &str, fonts: &FontCtx) -> Option<String> {
    Some(parse_named_tracks(v, fonts)?.css)
}

/// Expanded line-name groups for a track list Chrome has already spelled.
/// Empty when every line is unnamed. Length is `tracks + 1` otherwise,
/// with empty groups kept so a name stays on its own line.
pub fn explicit_track_line_names(v: &str) -> Vec<Vec<String>> {
    match parse_named_tracks(v, &FontCtx::default()) {
        Some(n) if n.names.iter().any(|g| !g.is_empty()) => n.names,
        _ => Vec::new(),
    }
}

struct NamedTracks {
    tracks: Vec<GridTrack>,
    names: Vec<Vec<String>>,
    css: String,
    layout: Vec<LaidTrack>,
}

/// Layout pieces of a normalized track list. Used when the list contains
/// `repeat(auto-fill)` or `repeat(auto-fit)`, which cannot be expanded
/// until the grid container's size is known.
pub fn grid_layout_tracks(css: &str) -> Option<Vec<LaidTrack>> {
    Some(parse_named_tracks(css, &FontCtx::default())?.layout)
}

enum RepKind {
    Times(usize),
    Fill,
    Fit,
}

// `GridTrack` carries a fixed math-node array, so every piece is large.
#[allow(clippy::large_enum_variant)]
enum TrackPiece {
    Names(Vec<String>),
    Single(GridTrack, String),
    Repeat {
        kind: RepKind,
        inner_css: String,
        tracks: Vec<GridTrack>,
        names: Vec<Vec<String>>,
    },
}

/// One piece of a track list as layout sees it. Integer repeats are already
/// expanded to [`LaidTrack::One`]. `auto-fill` / `auto-fit` stay one piece.
// `GridTrack` carries a fixed math-node array, so every piece is large.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum LaidTrack {
    One(GridTrack),
    Auto {
        fill: bool,
        tracks: Vec<GridTrack>,
        names: Vec<Vec<String>>,
    },
}

const MAX_GRID_TRACKS: usize = 10_000;
const MAX_GRID_LINE_NAMES: usize = 65_536;
const MAX_GRID_AREA_ROWS: usize = 1_000;
const MAX_GRID_AREA_COLS: usize = 1_000;
const MAX_GRID_AREA_CELLS: usize = 100_000;

fn parse_named_tracks(v: &str, fonts: &FontCtx) -> Option<NamedTracks> {
    parse_named_tracks_inner(v, fonts, false)
}

fn parse_named_tracks_inner(v: &str, fonts: &FontCtx, in_repeat: bool) -> Option<NamedTracks> {
    let mut rest = v.trim();
    if rest.is_empty() {
        return None;
    }
    let mut pieces = Vec::new();
    while !rest.is_empty() {
        if rest.starts_with('[') {
            let (tok, tail) = next_track_token(rest)?;
            pieces.push(TrackPiece::Names(parse_line_names(tok)?));
            rest = tail.trim_start();
            continue;
        }
        let (tok, tail) = next_track_token(rest)?;
        if let Some(inner) = paren_fn_inner(tok, "repeat") {
            // CSS Grid §7.2.3.1: repeat() cannot be nested inside another repeat().
            if in_repeat {
                return None;
            }
            let (count, list) = split_first_top_comma(inner)?;
            let kind = if let Some(n) = repeat_count(count) {
                RepKind::Times(n)
            } else {
                match count.trim().to_ascii_lowercase().as_str() {
                    "auto-fill" => RepKind::Fill,
                    "auto-fit" => RepKind::Fit,
                    _ => return None,
                }
            };
            let inner = parse_named_tracks_inner(list, fonts, true)?;
            pieces.push(TrackPiece::Repeat {
                kind,
                inner_css: inner.css,
                tracks: inner.tracks,
                names: inner.names,
            });
        } else {
            pieces.push(TrackPiece::Single(
                parse_grid_track_token(tok, fonts)?,
                specified_track_token(tok, fonts)?,
            ));
        }
        rest = tail.trim_start();
    }
    expand_track_pieces(&pieces)
}

/// One `<line-names>?` before each track, and the names of a `repeat()`
/// collapse with the next line. Two bracket groups in a row are invalid.
fn expand_track_pieces(pieces: &[TrackPiece]) -> Option<NamedTracks> {
    let mut tracks = Vec::new();
    let mut names = vec![Vec::new()];
    let mut css = String::new();
    let mut layout = Vec::new();
    let mut saw_track = false;
    let mut prev_names = false;
    let mut total_line_names = 0usize;
    for piece in pieces {
        match piece {
            TrackPiece::Names(group) => {
                if prev_names {
                    return None;
                }
                total_line_names = total_line_names.saturating_add(group.len());
                if total_line_names > MAX_GRID_LINE_NAMES {
                    return None;
                }
                if let Some(slot) = names.last_mut() {
                    slot.extend(group.iter().cloned());
                }
                push_css(&mut css, &line_names_css(group));
                prev_names = true;
            }
            TrackPiece::Single(track, track_css) => {
                if tracks.len() >= MAX_GRID_TRACKS {
                    return None;
                }
                tracks.push(*track);
                layout.push(LaidTrack::One(*track));
                names.push(Vec::new());
                push_css(&mut css, track_css);
                saw_track = true;
                prev_names = false;
            }
            TrackPiece::Repeat {
                kind,
                inner_css,
                tracks: inner_tracks,
                names: inner_names,
            } => {
                let (label, times) = match kind {
                    RepKind::Times(n) => (n.to_string(), Some(*n)),
                    RepKind::Fill => ("auto-fill".to_string(), None),
                    RepKind::Fit => ("auto-fit".to_string(), None),
                };
                push_css(&mut css, &format!("repeat({label}, {inner_css})"));
                if let Some(count) = times {
                    let added = count.saturating_mul(inner_tracks.len());
                    if tracks.len().saturating_add(added) > MAX_GRID_TRACKS {
                        return None;
                    }
                    let names_per_rep: usize = inner_names.iter().map(Vec::len).sum();
                    total_line_names =
                        total_line_names.saturating_add(count.saturating_mul(names_per_rep));
                    if total_line_names > MAX_GRID_LINE_NAMES {
                        return None;
                    }
                    for _ in 0..count {
                        if let Some(first) = inner_names.first() {
                            if let Some(slot) = names.last_mut() {
                                slot.extend(first.iter().cloned());
                            }
                        }
                        for (i, track) in inner_tracks.iter().enumerate() {
                            tracks.push(*track);
                            layout.push(LaidTrack::One(*track));
                            let next = inner_names.get(i + 1).cloned().unwrap_or_default();
                            names.push(next);
                        }
                    }
                } else if inner_tracks.is_empty() {
                    return None;
                } else {
                    layout.push(LaidTrack::Auto {
                        fill: matches!(kind, RepKind::Fill),
                        tracks: inner_tracks.clone(),
                        names: inner_names.clone(),
                    });
                    if let Some(first) = inner_names.first() {
                        if let Some(slot) = names.last_mut() {
                            slot.extend(first.iter().cloned());
                        }
                    }
                    for (i, track) in inner_tracks.iter().enumerate() {
                        tracks.push(*track);
                        let next = inner_names.get(i + 1).cloned().unwrap_or_default();
                        names.push(next);
                    }
                }
                saw_track = true;
                prev_names = false;
            }
        }
    }
    if !saw_track {
        return None;
    }
    Some(NamedTracks {
        tracks,
        names,
        css,
        layout,
    })
}

fn push_css(out: &mut String, piece: &str) {
    if piece.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str(piece);
}

fn line_names_css(names: &[String]) -> String {
    if names.is_empty() {
        return String::new();
    }
    let mut s = String::from("[");
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(name);
    }
    s.push(']');
    s
}

/// `[a b]` → `a`, `b`. `[]` is an empty group. `span`, `auto`, and the
/// CSS-wide keywords are not line names, so the declaration drops.
fn parse_line_names(tok: &str) -> Option<Vec<String>> {
    let inner = tok.strip_prefix('[')?.strip_suffix(']')?;
    let mut names = Vec::new();
    let mut rest = inner.trim_start();
    while !rest.is_empty() {
        let (name, tail) = take_custom_ident(rest)?;
        if reserved_line_name(&name) {
            return None;
        }
        names.push(name);
        if tail.is_empty() {
            break;
        }
        if !tail.starts_with(|c: char| c.is_whitespace()) {
            return None;
        }
        rest = tail.trim_start();
    }
    Some(names)
}

fn reserved_line_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "span" | "auto" | "initial" | "inherit" | "unset" | "revert" | "revert-layer" | "default"
    )
}

fn take_custom_ident(s: &str) -> Option<(String, &str)> {
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut i = if bytes[0] == b'-' {
        out.push('-');
        if bytes.len() > 1 && bytes[1] == b'-' {
            out.push('-');
            2
        } else {
            let (ch, n) = take_ident_unit(s, 1, true)?;
            out.push(ch);
            n
        }
    } else {
        let (ch, n) = take_ident_unit(s, 0, true)?;
        out.push(ch);
        n
    };
    while let Some((ch, n)) = take_ident_unit(s, i, false) {
        out.push(ch);
        i = n;
    }
    if out == "-" {
        return None;
    }
    Some((out, &s[i..]))
}

fn take_ident_unit(s: &str, i: usize, start: bool) -> Option<(char, usize)> {
    if i >= s.len() {
        return None;
    }
    let c = s[i..].chars().next()?;
    if c == '\\' {
        return take_css_escape(s, i);
    }
    let ok = c.is_ascii_alphabetic()
        || c == '_'
        || (c as u32) >= 0x80
        || (!start && (c.is_ascii_digit() || c == '-'));
    if ok {
        Some((c, i + c.len_utf8()))
    } else {
        None
    }
}

/// CSS escape: hex (1–6 digits, one trailing whitespace eaten) or the
/// next character. A newline after `\` is not an escape.
fn take_css_escape(s: &str, i: usize) -> Option<(char, usize)> {
    let bytes = s.as_bytes();
    if i >= bytes.len() || bytes[i] != b'\\' {
        return None;
    }
    let mut j = i + 1;
    if j >= s.len() {
        return None;
    }
    let c = s[j..].chars().next()?;
    if c == '\n' || c == '\r' || c == '\u{000c}' {
        return None;
    }
    if !c.is_ascii_hexdigit() {
        return Some((c, j + c.len_utf8()));
    }
    let mut val: u32 = 0;
    let mut digits = 0u8;
    while j < s.len() && digits < 6 {
        let ch = s[j..].chars().next()?;
        if !ch.is_ascii_hexdigit() {
            break;
        }
        val = val * 16 + ch.to_digit(16)?;
        j += ch.len_utf8();
        digits += 1;
    }
    if j < s.len() {
        let ch = s[j..].chars().next()?;
        if ch == '\r' {
            j += 1;
            if j < s.len() && s.as_bytes()[j] == b'\n' {
                j += 1;
            }
        } else if matches!(ch, ' ' | '\t' | '\n' | '\u{000c}') {
            j += ch.len_utf8();
        }
    }
    let ch = if val == 0 || val > 0x10_FFFF || (0xD800..=0xDFFF).contains(&val) {
        '\u{FFFD}'
    } else {
        char::from_u32(val).unwrap_or('\u{FFFD}')
    };
    Some((ch, j))
}

/// `grid-auto-rows` / `grid-auto-columns`: one or more track sizes.
/// `repeat()` is not a track size, so Chrome drops it.
pub(crate) fn specified_auto_tracks(v: &str, fonts: &FontCtx) -> Option<String> {
    let mut rest = v.trim();
    if rest.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    while !rest.is_empty() {
        let (tok, tail) = next_track_token(rest)?;
        if paren_fn_inner(tok, "repeat").is_some() {
            return None;
        }
        parts.push(specified_track_token(tok, fonts)?);
        rest = tail.trim_start();
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

fn specified_track_token(tok: &str, fonts: &FontCtx) -> Option<String> {
    if let Some(GridTrack::FitContent { percent, px }) = track_fit_content(tok, fonts) {
        return Some(fit_content_css(percent, px));
    }
    if let Some(inner) = paren_fn_inner(tok, "minmax") {
        let (a, b) = split_first_top_comma(inner)?;
        let a = specified_size(a, fonts)?;
        let b = specified_size(b, fonts)?;
        return Some(format!("minmax({a}, {b})"));
    }
    specified_size(tok, fonts)
}

fn specified_size(tok: &str, fonts: &FontCtx) -> Option<String> {
    if tok.eq_ignore_ascii_case("auto") {
        return Some("auto".to_string());
    }
    if tok.eq_ignore_ascii_case("min-content") {
        return Some("min-content".to_string());
    }
    if tok.eq_ignore_ascii_case("max-content") {
        return Some("max-content".to_string());
    }
    if let Some(fr) = strip_unit(tok, "fr") {
        return Some(format!("{}fr", css_num(fr.css_f32()?)));
    }
    if let Some(sz) = track_calc_size(tok, fonts) {
        return Some(match sz {
            TrackSize::Percent(p) => format!("{}%", css_num(p)),
            TrackSize::Calc { percent, px } => track_calc_css(percent, px),
            TrackSize::Px(px) => format!("{}px", css_num(px)),
            _ => return None,
        });
    }
    if let Some(sz) = track_math_size(tok, fonts) {
        return Some(match sz {
            TrackSize::Math { root, nodes } => math_tree_css(&nodes, root as usize),
            TrackSize::Px(px) => format!("{}px", css_num(px)),
            _ => return None,
        });
    }
    if let Some(px) = track_px(tok, fonts) {
        return Some(format!("{}px", css_num(px)));
    }
    if let Some(p) = tok.strip_suffix('%') {
        return Some(format!("{}%", css_num(p.css_f32()?)));
    }
    if unitless_zero(tok) {
        return Some("0px".to_string());
    }
    None
}

/// `+2` is a count. Zero and counts above 1000 are invalid.
fn repeat_count(raw: &str) -> Option<usize> {
    let raw = raw.trim();
    let digits = match raw.strip_prefix('+') {
        Some(rest) if !rest.is_empty() && !rest.starts_with('+') => rest,
        Some(_) => return None,
        None => raw,
    };
    let count: usize = digits.parse().ok()?;
    if count == 0 || count > 1000 {
        None
    } else {
        Some(count)
    }
}

/// `'a b' 'c d'` → `[[a, b], [c, d]]`. Every string row must have the same
/// cell count (CSS §7.3) or the whole declaration is invalid → None.
/// Single and double quotes both work. A run of `.` is one null cell.
pub(crate) fn parse_grid_template_areas(v: &str) -> Option<Vec<Vec<String>>> {
    let mut rest = v.trim();
    if rest.is_empty() {
        return None;
    }
    let mut rows = Vec::new();
    let mut total_cells = 0usize;
    while !rest.is_empty() {
        if rows.len() >= MAX_GRID_AREA_ROWS || (!rest.starts_with('\'') && !rest.starts_with('"')) {
            return None;
        }
        let (content, after) = take_css_string(rest)?;
        let cells = area_cells(&content)?;
        total_cells = total_cells.saturating_add(cells.len());
        if total_cells > MAX_GRID_AREA_CELLS {
            return None;
        }
        rows.push(cells);
        rest = after.trim_start();
    }
    same_width(rows)
}

/// `grid` / `grid-template` areas form: `[s] 'a a' 20px [e] / [c] 1fr`.
pub(crate) struct GridAreasTemplate {
    pub rows: Vec<GridTrack>,
    pub rows_css: String,
    pub cols: Option<Vec<GridTrack>>,
    pub cols_css: Option<String>,
    pub areas: Vec<Vec<String>>,
    pub areas_css: String,
}

pub(crate) fn parse_grid_areas_template(v: &str, fonts: &FontCtx) -> Option<GridAreasTemplate> {
    let mut rest = v.trim();
    if rest.is_empty() {
        return None;
    }
    let mut areas = Vec::new();
    let mut rows = Vec::new();
    let mut row_css = Vec::new();
    let mut leads = Vec::new();
    let mut trails = Vec::new();
    let mut total_cells = 0usize;
    while !rest.is_empty() && !rest.starts_with('/') {
        if areas.len() >= MAX_GRID_AREA_ROWS {
            return None;
        }
        let (lead, after_lead) = take_optional_names(rest)?;
        if after_lead.starts_with('[') {
            return None;
        }
        if !after_lead.starts_with('\'') && !after_lead.starts_with('"') {
            return None;
        }
        let (content, after) = take_css_string(after_lead)?;
        let cells = area_cells(&content)?;
        total_cells = total_cells.saturating_add(cells.len());
        if total_cells > MAX_GRID_AREA_CELLS {
            return None;
        }
        areas.push(cells);
        rest = after.trim_start();
        let (track, css, after_size) = if rest.is_empty()
            || rest.starts_with('/')
            || rest.starts_with('\'')
            || rest.starts_with('"')
            || rest.starts_with('[')
        {
            (GridTrack::Auto, "auto".to_string(), rest)
        } else {
            let (tok, tail) = next_track_token(rest)?;
            (
                parse_grid_track_token(tok, fonts)?,
                specified_track_list(tok, fonts)?,
                tail.trim_start(),
            )
        };
        let (trail, after_trail) = take_optional_names(after_size)?;
        if after_trail.starts_with('[') {
            let (_, after_next) = take_optional_names(after_trail)?;
            if !after_next.starts_with('\'') && !after_next.starts_with('"') {
                return None;
            }
        }
        leads.push(lead);
        trails.push(trail);
        rows.push(track);
        row_css.push(css);
        rest = after_trail;
    }
    if rows.is_empty() {
        return None;
    }
    let mut name_lines = Vec::with_capacity(rows.len() + 1);
    name_lines.push(leads[0].clone());
    for i in 0..rows.len() - 1 {
        let mut line = trails[i].clone();
        line.extend(leads[i + 1].iter().cloned());
        name_lines.push(line);
    }
    name_lines.push(trails[rows.len() - 1].clone());
    let areas = same_width(areas)?;
    let (cols, cols_css) = if let Some(after) = rest.strip_prefix('/') {
        let cols = after.trim();
        if cols.is_empty() || cols.eq_ignore_ascii_case("none") {
            return None;
        }
        (
            Some(parse_grid_tracks(cols, fonts)?),
            Some(specified_track_list(cols, fonts)?),
        )
    } else if rest.is_empty() {
        (None, None)
    } else {
        return None;
    };
    Some(GridAreasTemplate {
        rows,
        rows_css: named_track_css(&name_lines, &row_css),
        cols,
        cols_css,
        areas_css: grid_areas_css(&areas),
        areas,
    })
}

fn take_optional_names(rest: &str) -> Option<(Vec<String>, &str)> {
    let rest = rest.trim_start();
    if !rest.starts_with('[') {
        return Some((Vec::new(), rest));
    }
    let (tok, tail) = next_track_token(rest)?;
    Some((parse_line_names(tok)?, tail.trim_start()))
}

fn named_track_css(names: &[Vec<String>], tracks: &[String]) -> String {
    let mut parts = Vec::new();
    for (i, track) in tracks.iter().enumerate() {
        let lead = line_names_css(names.get(i).map(Vec::as_slice).unwrap_or(&[]));
        if !lead.is_empty() {
            parts.push(lead);
        }
        parts.push(track.clone());
    }
    if let Some(tail) = names.get(tracks.len()) {
        let tail = line_names_css(tail);
        if !tail.is_empty() {
            parts.push(tail);
        }
    }
    parts.join(" ")
}

/// Chrome's computed `grid-template-areas`: double quotes, one space
/// between cells and between rows. `"a a" "b b"`.
pub(crate) fn grid_areas_css(areas: &[Vec<String>]) -> String {
    areas
        .iter()
        .map(|row| format!("\"{}\"", row.join(" ")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn same_width(rows: Vec<Vec<String>>) -> Option<Vec<Vec<String>>> {
    let width = rows.first()?.len();
    if width == 0
        || width > MAX_GRID_AREA_COLS
        || rows.len() > MAX_GRID_AREA_ROWS
        || rows.len().saturating_mul(width) > MAX_GRID_AREA_CELLS
        || rows.iter().any(|r| r.len() != width)
    {
        None
    } else {
        Some(rows)
    }
}

fn area_cells(content: &str) -> Option<Vec<String>> {
    let mut cells = Vec::new();
    for tok in content.split_whitespace() {
        if cells.len() >= MAX_GRID_AREA_COLS {
            return None;
        }
        if tok.chars().all(|c| c == '.') {
            cells.push(".".to_string());
        } else {
            cells.push(tok.to_string());
        }
    }
    if cells.is_empty() {
        None
    } else {
        Some(cells)
    }
}

/// One CSS string, quote included at `v`. The returned tail starts after
/// the closing quote. A raw newline ends the string and is invalid.
fn take_css_string(v: &str) -> Option<(String, &str)> {
    let mut chars = v.char_indices();
    let quote = chars.next()?.1;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            out.push(chars.next()?.1);
            continue;
        }
        if c == quote {
            return Some((out, &v[i + c.len_utf8()..]));
        }
        if c == '\n' || c == '\r' {
            return None;
        }
        out.push(c);
    }
    None
}

/// `grid-auto-flow`. `Some(None)` is the initial `row`. `None` is invalid.
pub(crate) fn parse_grid_auto_flow(v: &str) -> Option<Option<String>> {
    let mut dense = false;
    let mut column = false;
    let mut saw_axis = false;
    let mut saw = false;
    for tok in v.split_whitespace() {
        saw = true;
        match tok.to_ascii_lowercase().as_str() {
            "dense" if !dense => dense = true,
            "row" if !saw_axis => saw_axis = true,
            "column" if !saw_axis => {
                saw_axis = true;
                column = true;
            }
            _ => return None,
        }
    }
    if !saw {
        return None;
    }
    let css = if column && dense {
        Some("column dense".to_string())
    } else if column {
        Some("column".to_string())
    } else if dense {
        Some("dense".to_string())
    } else {
        None
    };
    Some(css)
}

/// One `grid-area` value. A lone custom-ident is an area name and fills
/// all four lines. Anything else is up to four grid lines.
pub(crate) struct GridAreaLines {
    pub row_start: Option<String>,
    pub column_start: Option<String>,
    pub row_end: Option<String>,
    pub column_end: Option<String>,
    pub area_name: Option<String>,
}

pub(crate) fn parse_grid_area(v: &str) -> Option<GridAreaLines> {
    let parts: Vec<&str> = v.split('/').map(str::trim).collect();
    if parts.is_empty() || parts.len() > 4 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    if parts.len() == 1 {
        if let Some(name) = area_ident(parts[0]) {
            return Some(GridAreaLines {
                row_start: Some(name.clone()),
                column_start: Some(name.clone()),
                row_end: Some(name.clone()),
                column_end: Some(name.clone()),
                area_name: Some(name),
            });
        }
    }
    let mut lines = [None, None, None, None];
    for (i, part) in parts.iter().enumerate() {
        lines[i] = Some(parse_grid_line(part)?);
    }
    Some(GridAreaLines {
        row_start: lines[0].clone(),
        column_start: lines[1].clone(),
        row_end: lines[2].clone(),
        column_end: lines[3].clone(),
        area_name: None,
    })
}

fn area_ident(tok: &str) -> Option<String> {
    if tok.split_whitespace().count() != 1 {
        return None;
    }
    let (name, rest) = take_custom_ident(tok)?;
    if !rest.is_empty() || reserved_line_name(&name) {
        return None;
    }
    if name.eq_ignore_ascii_case("auto") || name.eq_ignore_ascii_case("span") {
        return None;
    }
    Some(name)
}

pub(crate) fn parse_grid_line(part: &str) -> Option<String> {
    let toks: Vec<&str> = part.split_whitespace().collect();
    match toks.as_slice() {
        ["auto"] => Some("auto".to_string()),
        [n] if grid_line_number(n).is_some() => Some(grid_line_number(n)?.to_string()),
        ["span", n] => {
            let n = grid_line_number(n)?;
            if n <= 0 {
                return None;
            }
            Some(format!("span {n}"))
        }
        [name] => area_ident(name),
        _ => None,
    }
}

fn grid_line_number(tok: &str) -> Option<i32> {
    const MAX_GRID_LINE: i32 = 10_000;
    let digits = tok.strip_prefix('+').unwrap_or(tok);
    if digits.is_empty() || digits == "-" {
        return None;
    }
    let neg = digits.starts_with('-');
    let body = digits.strip_prefix('-').unwrap_or(digits);
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: i32 = body.parse().ok()?;
    if n == 0 {
        return None;
    }
    let clamped = n.min(MAX_GRID_LINE);
    Some(if neg { -clamped } else { clamped })
}
