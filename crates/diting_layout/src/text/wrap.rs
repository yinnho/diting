//! Tokenization and greedy line wrapping for the text layer — pure
//! functions over `FontBook` advances, split out of `text.rs` (batch 202)
//! to keep that file under the layering audit's god-file ratchet. No
//! raster state, no metrics cache: everything here is callable from both
//! the paint path and the PDF path.

use std::cell::RefCell;
use std::sync::Arc;

use rustc_hash::FxHashMap;

use super::FontBook;

#[path = "wrap_fast.rs"]
mod wrap_fast;

pub(crate) use wrap_fast::{ShapedRun, clear_wrap_metrics_cache, measure_text_leaf_shaped};

type RunTokensBucketKey = (u64, u32, u32, u16);
type RunTokensCache = FxHashMap<RunTokensBucketKey, FxHashMap<Box<str>, Arc<ShapedRun>>>;

const RUN_TOKENS_BUCKETS_MAX: usize = 128;
const RUN_TOKENS_BUCKET_MAX: usize = 2048;
const RUN_TOKENS_TEXT_LEN_MAX: usize = 16_384;

thread_local! {
    /// Bounded thread-local shaped-token cache shared across consecutive layout
    /// solves on the same thread (keyed by `(book_fp, font_size, word_spacing,
    /// flags)` -> `text -> Arc<[Token]>`). Bypassed while custom `@font-face`
    /// web fonts are active so font-load transitions never read stale widths.
    static RUN_TOKENS_CACHE: RefCell<RunTokensCache> = RefCell::new(FxHashMap::default());
}

pub(crate) fn clear_run_tokens_cache() {
    clear_wrap_metrics_cache();
    RUN_TOKENS_CACHE.with(|c| {
        let mut m = c.borrow_mut();
        m.clear();
        m.shrink_to_fit();
    });
}

/// Trim `RUN_TOKENS_CACHE` on cross-suite iframe teardown when entries grow
/// past a modest budget so multi-suite runs stay flat in RSS while single-suite
/// loops keep warm shaping hits.
pub(crate) fn trim_run_tokens_cache() {
    const TRIM_BUCKETS: usize = 24;
    const TRIM_ENTRIES: usize = 2_048;
    const TRIM_TOKENS: usize = 131_072;
    RUN_TOKENS_CACHE.with(|c| {
        let should_clear = {
            let m = c.borrow();
            m.len() > TRIM_BUCKETS
                || m.values().map(FxHashMap::len).sum::<usize>() > TRIM_ENTRIES
                || m.values()
                    .flat_map(FxHashMap::values)
                    .map(|v| v.tokens.len())
                    .sum::<usize>()
                    > TRIM_TOKENS
        };
        if should_clear {
            let mut m = c.borrow_mut();
            m.clear();
            m.shrink_to_fit();
        }
    });
}

#[inline]
fn run_tokens_flags(
    bold: bool,
    mono: bool,
    ws: diting_css::WhiteSpace,
    small_caps: bool,
    han: Option<super::HanSlot>,
) -> u16 {
    let ws_bits: u16 = match ws {
        diting_css::WhiteSpace::Normal => 0,
        diting_css::WhiteSpace::Nowrap => 1,
        diting_css::WhiteSpace::Pre => 2,
        diting_css::WhiteSpace::PreWrap => 3,
        diting_css::WhiteSpace::PreLine => 4,
        diting_css::WhiteSpace::BreakSpaces => 5,
    };
    let han_bits: u16 = match han {
        None => 0,
        Some(super::HanSlot::Simplified) => 1,
        Some(super::HanSlot::Traditional) => 2,
        Some(super::HanSlot::Japanese) => 3,
        Some(super::HanSlot::Korean) => 4,
    };
    (bold as u16)
        | ((mono as u16) << 1)
        | ((small_caps as u16) << 2)
        | (ws_bits << 3)
        | (han_bits << 6)
}

#[allow(clippy::too_many_arguments)]
fn build_run_tokens(
    text: &str,
    font_size: f32,
    bold: bool,
    fonts: &FontBook,
    mono: bool,
    word_spacing: f32,
    ws: diting_css::WhiteSpace,
    small_caps: bool,
    han: Option<super::HanSlot>,
) -> Arc<[Token]> {
    // #275: a <br> folded into a clamped run rides as U+2028 markers. Split
    // before tokenize_ws so Normal doesn't collapse U+2028 to a space.
    if !text.contains('\u{2028}') {
        tokens_of(
            text,
            font_size,
            bold,
            fonts,
            mono,
            word_spacing,
            ws,
            small_caps,
            han,
        )
        .into()
    } else {
        let mut out: Vec<Token> = Vec::new();
        for (i, piece) in text.split('\u{2028}').enumerate() {
            if i > 0 {
                out.push(Token {
                    text: "\u{2028}".to_string(),
                    width: 0.0,
                    is_space: false,
                    is_break: true,
                    scale: 1.0,
                    is_ellipsis: false,
                    is_shy: false,
                    hyphen_width: 0.0,
                });
            }
            out.extend(tokens_of(
                piece,
                font_size,
                bold,
                fonts,
                mono,
                word_spacing,
                ws,
                small_caps,
                han,
            ));
        }
        out.into()
    }
}

/// Cross-solve thread-local cached pre-indexed [`ShapedRun`] for a `TextLeaf::Run`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn cached_shaped_run(
    text: &str,
    font_size: f32,
    bold: bool,
    fonts: &FontBook,
    mono: bool,
    word_spacing: f32,
    ws: diting_css::WhiteSpace,
    small_caps: bool,
    han: Option<super::HanSlot>,
) -> Arc<ShapedRun> {
    if text.len() > RUN_TOKENS_TEXT_LEN_MAX || crate::web_fonts::has_bound_web_fonts() {
        let toks = build_run_tokens(
            text,
            font_size,
            bold,
            fonts,
            mono,
            word_spacing,
            ws,
            small_caps,
            han,
        );
        return Arc::new(ShapedRun::from_tokens(toks, ws));
    }
    let key: RunTokensBucketKey = (
        fonts.fingerprint(),
        font_size.to_bits(),
        word_spacing.to_bits(),
        run_tokens_flags(bold, mono, ws, small_caps, han),
    );
    if let Some(hit) = RUN_TOKENS_CACHE.with(|c| {
        c.borrow()
            .get(&key)
            .and_then(|bucket| bucket.get(text))
            .cloned()
    }) {
        return hit;
    }
    let toks = build_run_tokens(
        text,
        font_size,
        bold,
        fonts,
        mono,
        word_spacing,
        ws,
        small_caps,
        han,
    );
    let built = Arc::new(ShapedRun::from_tokens(toks, ws));
    RUN_TOKENS_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        if cache.len() >= RUN_TOKENS_BUCKETS_MAX && !cache.contains_key(&key) {
            cache.clear();
        }
        let bucket = cache.entry(key).or_default();
        if bucket.len() >= RUN_TOKENS_BUCKET_MAX {
            bucket.clear();
        }
        bucket.insert(text.into(), Arc::clone(&built));
    });
    built
}

/// Cross-solve thread-local cached shaped tokens for a `TextLeaf::Run`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn cached_run_tokens(
    text: &str,
    font_size: f32,
    bold: bool,
    fonts: &FontBook,
    mono: bool,
    word_spacing: f32,
    ws: diting_css::WhiteSpace,
    small_caps: bool,
    han: Option<super::HanSlot>,
) -> Arc<[Token]> {
    cached_shaped_run(
        text,
        font_size,
        bold,
        fonts,
        mono,
        word_spacing,
        ws,
        small_caps,
        han,
    )
    .tokens_arc()
    .clone()
}

/// One wrap token — a word, a single space, or a per-glyph CJK char — with
/// its real shaped advance. The measure path reads `width`/`is_space`; the
/// paint path (batch 4a) additionally reads `text` to rebuild each line.
#[derive(Clone, Debug)]
pub struct Token {
    pub text: String,
    pub width: f32,
    pub is_space: bool,
    /// A preserved newline (white-space pre family): greedy_wrap ends the
    /// current line on it; it never joins a WrapLine itself.
    pub is_break: bool,
    /// Glyph-size ratio for `font-variant-caps: small-caps` synthesis
    /// (1.0 = normal). Small-caps segments carry 0.7 (Blink's ratio) and
    /// already-uppercased text; the paint path multiplies the font size.
    pub scale: f32,
    /// The U+2026 clamp/overflow marker appended by truncation: painted as
    /// ink, but skipped by decoration strokes (Chrome leaves the ellipsis
    /// undecorated) and by any text built FROM the run.
    pub is_ellipsis: bool,
    /// Soft hyphen (U+00AD): invisible (`width == 0.0`) mid-line, renders as
    /// a hyphen (`hyphen_width`) when ending a wrapped line.
    pub is_shy: bool,
    pub hyphen_width: f32,
}

/// The small-caps synthesis ratio (Blink's kSmallCapsFontSizeMultiplier).
pub(crate) const SMALL_CAPS_RATIO: f32 = 0.7;

/// Split `text` into case-runs for small-caps synthesis: (run, lowercase?)
/// pairs. Lowercase runs synthesize as uppercase glyphs at 0.7× size;
/// capitals and caseless chars (digits, punctuation, CJK, emoji) keep the
/// full size.
pub(crate) fn caps_case_runs(text: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut seg = String::new();
    let mut seg_lower = false;
    for c in text.chars() {
        let lower = c.is_lowercase();
        if seg.is_empty() {
            seg_lower = lower;
            seg.push(c);
        } else if lower == seg_lower {
            seg.push(c);
        } else {
            out.push((std::mem::take(&mut seg), seg_lower));
            seg_lower = lower;
            seg.push(c);
        }
    }
    if !seg.is_empty() {
        out.push((seg, seg_lower));
    }
    out
}

/// Append one case-run of a small-caps token: lowercase runs are uppercased
/// and shaped at the reduced size; other runs keep the full size. `ß`
/// expands to "SS" per Unicode case mapping.
#[allow(clippy::too_many_arguments)]
fn push_caps_segment(
    seg: &str,
    lower: bool,
    fonts: &FontBook,
    font_size: f32,
    bold: bool,
    mono: bool,
    han: Option<super::HanSlot>,
    out: &mut Vec<Token>,
) {
    if seg.is_empty() {
        return;
    }
    if lower {
        let up: String = seg.chars().flat_map(char::to_uppercase).collect();
        let width = fonts.advance_width(&up, font_size * SMALL_CAPS_RATIO, bold, mono, han);
        out.push(Token {
            is_space: false,
            is_break: false,
            is_ellipsis: false,
            is_shy: false,
            hyphen_width: 0.0,
            width,
            text: up,
            scale: SMALL_CAPS_RATIO,
        });
    } else {
        let width = fonts.advance_width(seg, font_size, bold, mono, han);
        out.push(Token {
            is_space: false,
            is_break: false,
            is_ellipsis: false,
            is_shy: false,
            hyphen_width: 0.0,
            width,
            text: seg.to_string(),
            scale: 1.0,
        });
    }
}

/// Tokenize a run's text under its computed `white-space` mode and shape
/// every token (shared by `measure_text_leaf` and `rasterize_wrapped`).
/// `word_spacing` (px) adds to each rendered space token's advance
/// (CSS Text §7.1) so measure, paint and the shared wrap breaker all see
/// the same widened widths. With `small_caps`, lowercase runs inside a
/// token become separate uppercase tokens at the reduced scale (case-run
/// segmentation: "Hello" → "H"@1.0 + "ELLO"@0.7). `han` is the run's
/// Han slot from its lang (#139) — it rides every shaped advance. Public
/// for the product crate's dual-engine cross-check, which shapes fixture
/// runs through the engine's own path so both sides measure identical
/// tokens.
#[allow(clippy::too_many_arguments)] // glyph plumbing — see run_tokens
pub fn tokens_of(
    text: &str,
    font_size: f32,
    bold: bool,
    fonts: &FontBook,
    mono: bool,
    word_spacing: f32,
    ws: diting_css::WhiteSpace,
    small_caps: bool,
    han: Option<super::HanSlot>,
) -> Vec<Token> {
    // Fast path for normal/nowrap runs without small-caps: streams directly
    // from `text` without building an intermediate `Vec<String>` in
    // `tokenize_ws` and caches space/hyphen advances across the whole run.
    if matches!(
        ws,
        diting_css::WhiteSpace::Normal | diting_css::WhiteSpace::Nowrap
    ) && !small_caps
    {
        if text.is_ascii() {
            let is_ws = |b: u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
            let bytes = text.as_bytes();
            let mut start = 0;
            while start < bytes.len() && is_ws(bytes[start]) {
                start += 1;
            }
            let mut end = bytes.len();
            while end > start && is_ws(bytes[end - 1]) {
                end -= 1;
            }
            if start == end {
                return Vec::new();
            }
            let mut out = Vec::with_capacity(((end - start) / 4).clamp(1, 2048));
            let mut space_w: Option<f32> = None;
            let mut i = start;
            while i < end {
                let word_start = i;
                while i < end && !is_ws(bytes[i]) {
                    i += 1;
                }
                if i > word_start {
                    let w = &text[word_start..i];
                    out.push(Token {
                        is_space: false,
                        is_break: false,
                        is_ellipsis: false,
                        is_shy: false,
                        hyphen_width: 0.0,
                        width: fonts.advance_width(w, font_size, bold, mono, han),
                        text: w.to_string(),
                        scale: 1.0,
                    });
                }
                if i < end {
                    while i < end && is_ws(bytes[i]) {
                        i += 1;
                    }
                    let sw = *space_w.get_or_insert_with(|| {
                        fonts.advance_width(" ", font_size, bold, mono, han) + word_spacing
                    });
                    out.push(Token {
                        is_space: true,
                        is_break: false,
                        is_ellipsis: false,
                        is_shy: false,
                        hyphen_width: 0.0,
                        width: sw,
                        text: " ".to_string(),
                        scale: 1.0,
                    });
                }
            }
            return out;
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity((trimmed.len() / 4).clamp(1, 2048));
        let mut space_w: Option<f32> = None;
        let mut hyphen_w: Option<f32> = None;
        let mut word_start: Option<usize> = None;
        let mut prev_space = false;
        for (byte_i, ch) in trimmed.char_indices() {
            if ch.is_whitespace() {
                if let Some(ws_start) = word_start.take() {
                    let w = &trimmed[ws_start..byte_i];
                    out.push(Token {
                        is_space: false,
                        is_break: false,
                        is_ellipsis: false,
                        is_shy: false,
                        hyphen_width: 0.0,
                        width: fonts.advance_width(w, font_size, bold, mono, han),
                        text: w.to_string(),
                        scale: 1.0,
                    });
                }
                if !prev_space {
                    let sw = *space_w.get_or_insert_with(|| {
                        fonts.advance_width(" ", font_size, bold, mono, han) + word_spacing
                    });
                    out.push(Token {
                        is_space: true,
                        is_break: false,
                        is_ellipsis: false,
                        is_shy: false,
                        hyphen_width: 0.0,
                        width: sw,
                        text: " ".to_string(),
                        scale: 1.0,
                    });
                    prev_space = true;
                }
            } else if ch == '\u{00AD}' {
                if let Some(ws_start) = word_start.take() {
                    let w = &trimmed[ws_start..byte_i];
                    out.push(Token {
                        is_space: false,
                        is_break: false,
                        is_ellipsis: false,
                        is_shy: false,
                        hyphen_width: 0.0,
                        width: fonts.advance_width(w, font_size, bold, mono, han),
                        text: w.to_string(),
                        scale: 1.0,
                    });
                }
                let hw = *hyphen_w
                    .get_or_insert_with(|| fonts.advance_width("-", font_size, bold, mono, han));
                out.push(Token {
                    is_space: false,
                    is_break: false,
                    is_ellipsis: false,
                    is_shy: true,
                    hyphen_width: hw,
                    width: 0.0,
                    text: "\u{00AD}".to_string(),
                    scale: 1.0,
                });
                prev_space = false;
            } else if crate::text_run::is_cjk(ch) {
                if let Some(ws_start) = word_start.take() {
                    let w = &trimmed[ws_start..byte_i];
                    out.push(Token {
                        is_space: false,
                        is_break: false,
                        is_ellipsis: false,
                        is_shy: false,
                        hyphen_width: 0.0,
                        width: fonts.advance_width(w, font_size, bold, mono, han),
                        text: w.to_string(),
                        scale: 1.0,
                    });
                }
                let seg = &trimmed[byte_i..byte_i + ch.len_utf8()];
                out.push(Token {
                    is_space: false,
                    is_break: false,
                    is_ellipsis: false,
                    is_shy: false,
                    hyphen_width: 0.0,
                    width: fonts.advance_width(seg, font_size, bold, mono, han),
                    text: seg.to_string(),
                    scale: 1.0,
                });
                prev_space = false;
            } else {
                if word_start.is_none() {
                    word_start = Some(byte_i);
                }
                prev_space = false;
            }
        }
        if let Some(ws_start) = word_start {
            let w = &trimmed[ws_start..];
            out.push(Token {
                is_space: false,
                is_break: false,
                is_ellipsis: false,
                is_shy: false,
                hyphen_width: 0.0,
                width: fonts.advance_width(w, font_size, bold, mono, han),
                text: w.to_string(),
                scale: 1.0,
            });
        }
        return out;
    }
    let raw = crate::text_run::tokenize_ws(text, ws);
    let mut out = Vec::with_capacity(raw.len());
    for t in raw {
        let is_break = t == "\n";
        let is_shy = t == "\u{00AD}";
        let is_space = !is_break && !is_shy && t.trim().is_empty();
        if is_break || is_space || is_shy || !small_caps {
            let hyphen_width = if is_shy {
                fonts.advance_width("-", font_size, bold, mono, han)
            } else {
                0.0
            };
            out.push(Token {
                is_space,
                is_break,
                is_ellipsis: false,
                is_shy,
                hyphen_width,
                width: if is_break || is_shy {
                    0.0
                } else {
                    fonts.advance_width(&t, font_size, bold, mono, han)
                        + if is_space { word_spacing } else { 0.0 }
                },
                text: t,
                scale: 1.0,
            });
        } else {
            for (seg, lower) in caps_case_runs(&t) {
                push_caps_segment(&seg, lower, fonts, font_size, bold, mono, han, &mut out);
            }
        }
    }
    out
}

/// One greedy-wrapped line: which tokens committed to it and the total
/// advance. A space only commits together with the word that follows it;
/// pending spaces at a break point (or at the run's end) are dropped.
/// One wrapped line out of [`greedy_wrap`]: the token slice (indices into
/// the input) and its measured width. Public with `greedy_wrap` — the
/// product crate's cross-check asserts line counts/widths against it.
pub struct WrapLine {
    pub token_idx: Vec<usize>,
    pub width: f32,
    /// True when this line broke at a trailing soft-hyphen (`is_shy`) token,
    /// which renders as a visible hyphen contributing `hyphen_width`.
    pub trailing_hyphen: bool,
}

/// Per-line x offset for `text-align-last` (#214, blitz#998): only the
/// LAST line moves, anchored to the widest line's advance (the run tile
/// hugs that width, so for a full-width first line this is the container's
/// content edge exactly; for <br>-broken short lines it is the longest
/// line's right edge — same anchor class as the whole-run center/right
/// flex promotion). `auto`/`start`/left resolve to None upstream, so only
/// Center/Right arrive here. Shared by the raster tile, the decorations
/// painter and the PDF vector layer so all three move the same ink.
pub fn last_line_offset(
    lines: &[WrapLine],
    idx: usize,
    align: Option<diting_css::TextAlign>,
) -> f32 {
    let Some(a) = align else { return 0.0 };
    if lines.is_empty() || idx != lines.len() - 1 {
        return 0.0;
    }
    let max_line = lines.iter().map(|l| l.width).fold(0.0, f32::max);
    let slack = (max_line - lines[idx].width).max(0.0);
    match a {
        diting_css::TextAlign::Right => slack,
        diting_css::TextAlign::Center => slack / 2.0,
        _ => 0.0,
    }
}

/// Zero-allocation measurement twin of [`greedy_wrap`] for `measure_text_leaf`:
/// returns `(line_count, max_line_width)` after applying `line_clamp`,
/// bit-identical to `greedy_wrap` without allocating `Vec<WrapLine>` or per-line
/// `token_idx` buffers. Falls back to `greedy_wrap` only when a run contains
/// soft-hyphen (`is_shy`) tokens.
pub(crate) fn greedy_wrap_metrics(
    tokens: &[Token],
    wrap_at: Option<f32>,
    ws: diting_css::WhiteSpace,
    line_clamp: Option<u32>,
) -> (usize, f32) {
    let clamp = line_clamp.map(|n| n as usize);
    if ws.preserves_newlines() {
        let mut line_count = 1usize;
        let mut cur_w = 0.0f32;
        let mut max_w = 0.0f32;
        let mut break_opened_last = false;
        let within_clamp = |cnt: usize| clamp.is_none_or(|c| cnt <= c);
        for t in tokens {
            if t.is_break {
                if within_clamp(line_count) {
                    max_w = max_w.max(cur_w);
                }
                line_count += 1;
                cur_w = 0.0;
                break_opened_last = true;
                continue;
            }
            break_opened_last = false;
            if let Some(avail) = wrap_at
                && cur_w > 0.0
                && cur_w + t.width > avail
                && (ws == diting_css::WhiteSpace::BreakSpaces || !t.is_space)
            {
                if within_clamp(line_count) {
                    max_w = max_w.max(cur_w);
                }
                line_count += 1;
                cur_w = t.width;
                continue;
            }
            cur_w += t.width;
        }
        if break_opened_last {
            line_count -= 1;
        } else if within_clamp(line_count) {
            max_w = max_w.max(cur_w);
        }
        if let Some(c) = clamp {
            line_count = line_count.min(c);
        }
        return (line_count, max_w);
    }

    if tokens.iter().any(|t| t.is_shy) {
        let mut lines = greedy_wrap(tokens, wrap_at, ws);
        if let Some(n) = clamp.filter(|&n| lines.len() > n) {
            lines.truncate(n);
        }
        let max_w = lines.iter().map(|l| l.width).fold(0.0, f32::max);
        return (lines.len(), max_w);
    }

    let mut line_count = 1usize;
    let mut cur_w = 0.0f32;
    let mut max_w = 0.0f32;
    let mut pending_space = 0.0f32;
    let mut break_opened_last = false;
    let within_clamp = |cnt: usize| clamp.is_none_or(|c| cnt <= c);
    for t in tokens {
        if t.is_break {
            pending_space = 0.0;
            if within_clamp(line_count) {
                max_w = max_w.max(cur_w);
            }
            line_count += 1;
            cur_w = 0.0;
            break_opened_last = true;
            continue;
        }
        if t.is_space {
            pending_space += t.width;
            continue;
        }
        if let Some(avail) = wrap_at
            && cur_w > 0.0
            && cur_w + pending_space + t.width > avail
        {
            if within_clamp(line_count) {
                max_w = max_w.max(cur_w);
            }
            line_count += 1;
            cur_w = t.width;
            pending_space = 0.0;
            break_opened_last = false;
            continue;
        }
        cur_w += pending_space + t.width;
        pending_space = 0.0;
        break_opened_last = false;
    }
    if break_opened_last {
        line_count -= 1;
    } else if within_clamp(line_count) {
        max_w = max_w.max(cur_w);
    }
    if let Some(c) = clamp {
        line_count = line_count.min(c);
    }
    (line_count, max_w)
}

/// The greedy line breaker — the single wrap truth shared by the measure
/// path (`measure_text_leaf`) and the paint path (`rasterize_wrapped`),
/// locked by the batch-3a probes: break before a token that would overflow
/// `wrap_at`, drop the whitespace before every break. Public for the
/// product crate's dual-engine cross-check (same reason as `tokens_of`).
pub fn greedy_wrap(
    tokens: &[Token],
    wrap_at: Option<f32>,
    ws: diting_css::WhiteSpace,
) -> Vec<WrapLine> {
    greedy_wrap_by(tokens, ws, |_| wrap_at)
}

/// [`greedy_wrap`] where the room on line `n` comes from `width_of(n)`: lines
/// beside a float are shorter than those below it. The `pre` family keeps one
/// width (line 0's).
pub fn greedy_wrap_by(
    tokens: &[Token],
    ws: diting_css::WhiteSpace,
    mut width_of: impl FnMut(usize) -> Option<f32>,
) -> Vec<WrapLine> {
    if ws.preserves_newlines() {
        return greedy_wrap_preserved(tokens, width_of(0), ws);
    }
    let mut lines = vec![WrapLine {
        token_idx: Vec::new(),
        width: 0.0,
        trailing_hyphen: false,
    }];
    let mut pending_space = 0.0f32;
    let mut pending_idx: Vec<usize> = Vec::new();
    // #275: a <br> folded into a clamped run arrives as an is_break token
    // even under Normal white-space. It ends the line like the pre
    // family's preserved newline (collapsible spaces before a forced break
    // drop with the line), and a TRAILING break opens a line that never
    // got content — Chrome's trailing-<br> rule keeps it only when
    // something follows the break (`ab<br>` is one line, `<br><br>ab` is
    // three). `break_opened_last` clears only when a token COMMITS to a
    // line, so collapsible spaces after the break can't resurrect it.
    let mut break_opened_last = false;
    let mut idx = 0usize;
    while idx < tokens.len() {
        let i = idx;
        let t = &tokens[i];
        idx += 1;
        if t.is_break {
            pending_space = 0.0;
            pending_idx.clear();
            lines.push(WrapLine {
                token_idx: Vec::new(),
                width: 0.0,
                trailing_hyphen: false,
            });
            break_opened_last = true;
            continue;
        }
        if t.is_space {
            pending_space += t.width;
            pending_idx.push(i);
            continue;
        }
        let avail = width_of(lines.len() - 1);
        let cur = lines.last_mut().expect("always one line");
        if let Some(avail) = avail
            && cur.width > 0.0
            && cur.width + pending_space + t.width > avail
        {
            // Soft-hyphen (U+00AD) line break: if there is no intervening
            // whitespace between the current line and this overflowing
            // token, try breaking at the latest `is_shy` in the current
            // line whose rendered hyphen fits within `avail` (CSS Text 3).
            if pending_idx.is_empty() && cur.token_idx.iter().any(|&ti| tokens[ti].is_shy) {
                let mut prefix_w = 0.0f32;
                let mut best_pos: Option<(usize, f32)> = None;
                for (pos, &ti) in cur.token_idx.iter().enumerate() {
                    prefix_w += tokens[ti].width;
                    if tokens[ti].is_shy && prefix_w + tokens[ti].hyphen_width <= avail {
                        best_pos = Some((pos, prefix_w + tokens[ti].hyphen_width));
                    }
                }
                if let Some((shy_pos, new_w)) = best_pos {
                    let moved: Vec<usize> = cur.token_idx.drain((shy_pos + 1)..).collect();
                    cur.width = new_w;
                    cur.trailing_hyphen = true;
                    let mut next_toks = Vec::with_capacity(moved.len() + 1);
                    let mut next_w = 0.0f32;
                    for mi in moved {
                        next_w += tokens[mi].width;
                        next_toks.push(mi);
                    }
                    next_w += t.width;
                    next_toks.push(i);
                    lines.push(WrapLine {
                        token_idx: next_toks,
                        width: next_w,
                        trailing_hyphen: false,
                    });
                    break_opened_last = false;
                    continue;
                }
            }
            lines.push(WrapLine {
                token_idx: vec![i],
                width: t.width,
                trailing_hyphen: false,
            });
            pending_space = 0.0;
            pending_idx.clear();
            break_opened_last = false;
            continue;
        }
        cur.width += pending_space + t.width;
        cur.token_idx.append(&mut pending_idx);
        cur.token_idx.push(i);
        pending_space = 0.0;
        break_opened_last = false;
    }
    if break_opened_last {
        lines.pop();
    }
    lines
}

/// The wrap breaker for the `pre` family (white-space batch): newlines end
/// lines unconditionally (each break token opens the next line, so blank
/// source lines stay blank), preserved spaces belong to their line.
///
/// - `pre` never gets here with a `wrap_at` (no soft wrap opportunities);
/// - `pre-wrap` lets spaces HANG: a space that overflows stays on the line,
///   only a word breaks to the next line;
/// - `break-spaces` never hangs: any token that overflows — space included —
///   starts the next line, so every preserved space can end a line.
fn greedy_wrap_preserved(
    tokens: &[Token],
    wrap_at: Option<f32>,
    ws: diting_css::WhiteSpace,
) -> Vec<WrapLine> {
    let mut lines = vec![WrapLine {
        token_idx: Vec::new(),
        width: 0.0,
        trailing_hyphen: false,
    }];
    let mut break_opened_last = false;
    for (i, t) in tokens.iter().enumerate() {
        if t.is_break {
            lines.push(WrapLine {
                token_idx: Vec::new(),
                width: 0.0,
                trailing_hyphen: false,
            });
            break_opened_last = true;
            continue;
        }
        break_opened_last = false;
        let cur = lines.last_mut().expect("always one line");
        if let Some(avail) = wrap_at
            && cur.width > 0.0
            && cur.width + t.width > avail
        {
            if ws == diting_css::WhiteSpace::BreakSpaces {
                lines.push(WrapLine {
                    token_idx: vec![i],
                    width: t.width,
                    trailing_hyphen: false,
                });
                continue;
            }
            // pre-wrap: the overflowing space hangs; a word breaks.
            if !t.is_space {
                lines.push(WrapLine {
                    token_idx: vec![i],
                    width: t.width,
                    trailing_hyphen: false,
                });
                continue;
            }
        }
        cur.width += t.width;
        cur.token_idx.push(i);
    }
    // A trailing newline ends the last line — it doesn't open an empty one
    // (Chrome drops the final newline of a block). At most one: "a\n\n"
    // still keeps its middle blank line.
    if break_opened_last {
        lines.pop();
    }
    lines
}

/// `text-overflow: ellipsis` truncation (nowrap+ellipsis batch): drop whole
/// trailing tokens until the kept run plus the U+2026 marker fits `limit`,
/// then return `(kept, marker)` — the marker is tokenized with the run's own
/// font params so the same fallback chain shapes it. Returns `None` when the
/// run already fits (Chrome only renders an ellipsis for content that
/// actually overflows). Decoration strokes take `kept` only — Chrome leaves
/// the ellipsis itself undecorated.
#[allow(clippy::too_many_arguments)]
pub(crate) fn truncate_tokens(
    tokens: &[Token],
    limit: f32,
    font_size: f32,
    bold: bool,
    fonts: &FontBook,
    mono: bool,
    word_spacing: f32,
    ws: diting_css::WhiteSpace,
    han: Option<super::HanSlot>,
) -> Option<(Vec<Token>, Vec<Token>)> {
    let total: f32 = tokens.iter().map(|t| t.width).sum();
    if total <= limit {
        return None;
    }
    let mut marker = tokens_of(
        "\u{2026}",
        font_size,
        bold,
        fonts,
        mono,
        word_spacing,
        ws,
        false,
        han,
    );
    if let Some(first) = marker.first_mut() {
        first.is_ellipsis = true;
    }
    let marker_w = marker.first().map(|t| t.width).unwrap_or(0.0);
    let mut kept: Vec<Token> = Vec::with_capacity(tokens.len());
    let mut w = 0.0f32;
    for t in tokens {
        if w + t.width + marker_w > limit {
            // Chrome cuts at glyph boundaries: an unbreakable word that
            // doesn't fit whole still fills the remaining space char by
            // char. Per-char widths skip intra-run kerning (v1 posture).
            // Small-caps tokens are already uppercased — shape their chars
            // at the token's own scale, no re-segmentation.
            if !t.is_space {
                let mut acc = String::new();
                let mut acc_w = w;
                for ch in t.text.chars() {
                    let cw = tokens_of(
                        &ch.to_string(),
                        font_size * t.scale,
                        bold,
                        fonts,
                        mono,
                        0.0,
                        ws,
                        false,
                        han,
                    )
                    .first()
                    .map(|t| t.width)
                    .unwrap_or(0.0);
                    if acc_w + cw + marker_w > limit {
                        break;
                    }
                    acc_w += cw;
                    acc.push(ch);
                }
                if !acc.is_empty() {
                    kept.push(Token {
                        text: acc,
                        width: acc_w - w,
                        is_space: false,
                        is_break: false,
                        is_ellipsis: false,
                        is_shy: false,
                        hyphen_width: 0.0,
                        scale: t.scale,
                    });
                }
            }
            break;
        }
        w += t.width;
        kept.push(Token {
            text: t.text.clone(),
            width: t.width,
            is_space: t.is_space,
            is_break: t.is_break,
            is_ellipsis: false,
            is_shy: t.is_shy,
            hyphen_width: t.hyphen_width,
            scale: t.scale,
        });
    }
    // Whitespace left at the cut carries no ink and would only sit between
    // the kept glyphs and the marker.
    while kept.last().is_some_and(|t| t.is_space) {
        kept.pop();
    }
    Some((kept, marker))
}

/// `line-clamp` (#271): bake a clamp into the token stream itself. Wrap the
/// run at `wrap_at`; if that yields at most `n` lines no clamp applies —
/// exactly N lines is NOT clamped, they all render (takumi #1965's
/// exactly-fits edge) — and `None` comes back. Otherwise the result is the
/// first `n` lines' tokens with the Nth line cut so it plus a flagged "…"
/// marker fits the wrap width, and the joined visible text. The run's paint
/// item carries both, so every downstream re-wrap (raster, decorations,
/// PDF, band estimates) reproduces the same N lines for free: greedy wrap
/// of a token prefix breaks at the same places because each kept line was
/// already full. Layout does not pass through here — `measure_text_leaf`
/// clamps its line COUNT directly (count-only, never content height).
///
/// Unlike [`truncate_tokens`], the marker budget applies even when the Nth
/// line has slack: clamping shows the ellipsis whenever lines followed,
/// while text-overflow only marks a line that itself overflows.
#[allow(clippy::too_many_arguments)]
pub(crate) fn line_clamp_bake(
    tokens: &[Token],
    n: u32,
    wrap_at: f32,
    ws: diting_css::WhiteSpace,
    font_size: f32,
    bold: bool,
    fonts: &FontBook,
    mono: bool,
    word_spacing: f32,
    han: Option<super::HanSlot>,
) -> Option<(Vec<Token>, String)> {
    let limit = wrap_at.max(0.0);
    let lines = greedy_wrap(tokens, Some(limit), ws);
    let n = n as usize;
    if lines.len() <= n || n == 0 {
        return None;
    }
    let mut out: Vec<Token> = Vec::new();
    // Hard breaks don't join WrapLines — copy the kept span VERBATIM from
    // the source (interior break tokens and their blank lines included) so
    // the downstream re-wrap reproduces the same line count instead of
    // fusing the kept lines into one. The pre family gets here via
    // white-space; #275's folded <br> markers arrive as is_break tokens
    // under Normal white-space and need the same treatment.
    if ws.preserves_newlines() || tokens.iter().any(|t| t.is_break) {
        let start = lines[0].token_idx.first().copied().unwrap_or(0);
        let end = lines[n - 1].token_idx.last().copied().unwrap_or(start);
        out.extend(tokens[start..=end].iter().cloned());
    } else {
        for line in &lines[..n] {
            for &i in &line.token_idx {
                out.push(tokens[i].clone());
            }
        }
    }
    // The last kept line, re-cut against the wrap width with the marker's
    // advance always in the budget (same char-boundary fill posture as
    // truncate_tokens — per-char widths skip intra-run kerning).
    let last: Vec<Token> = lines[n - 1]
        .token_idx
        .iter()
        .map(|&i| tokens[i].clone())
        .collect();
    let mut marker = tokens_of(
        "\u{2026}",
        font_size,
        bold,
        fonts,
        mono,
        word_spacing,
        ws,
        false,
        han,
    );
    if let Some(first) = marker.first_mut() {
        first.is_ellipsis = true;
    }
    let marker_w = marker.first().map(|t| t.width).unwrap_or(0.0);
    let mut kept: Vec<Token> = Vec::with_capacity(last.len());
    let mut w = 0.0f32;
    for t in &last {
        if w + t.width + marker_w > limit {
            if !t.is_space {
                let mut acc = String::new();
                let mut acc_w = 0.0f32;
                for ch in t.text.chars() {
                    let cw = tokens_of(
                        &ch.to_string(),
                        font_size * t.scale,
                        bold,
                        fonts,
                        mono,
                        0.0,
                        ws,
                        false,
                        han,
                    )
                    .first()
                    .map(|t| t.width)
                    .unwrap_or(0.0);
                    if w + acc_w + cw + marker_w > limit {
                        break;
                    }
                    acc_w += cw;
                    acc.push(ch);
                }
                if !acc.is_empty() {
                    kept.push(Token {
                        text: acc,
                        width: acc_w,
                        is_space: false,
                        is_break: false,
                        is_ellipsis: false,
                        is_shy: false,
                        hyphen_width: 0.0,
                        scale: t.scale,
                    });
                }
            }
            break;
        }
        w += t.width;
        kept.push(t.clone());
    }
    // Whitespace left at the cut carries no ink and would only sit between
    // the kept glyphs and the marker.
    while kept.last().is_some_and(|t| t.is_space) {
        kept.pop();
    }
    let drop = lines[n - 1].token_idx.len();
    out.truncate(out.len() - drop);
    out.extend(kept);
    out.extend(marker);
    let text: String = out.iter().map(|t| t.text.as_str()).collect();
    Some((out, text))
}

#[cfg(test)]
mod wrap_metrics_tests {
    use super::*;
    use diting_css::WhiteSpace;

    #[test]
    fn greedy_wrap_metrics_matches_greedy_wrap_across_whitespace_and_clamp() {
        let fonts = crate::diting_fonts::font_book();
        let samples = [
            "Hello world this is a wrapping paragraph with multiple words",
            "  leading   and   trailing   spaces  ",
            "line1\n\nline3\n",
            "super\u{00AD}cali\u{00AD}fragilistic longword",
            "alpha\u{2028}beta\u{2028}",
            "oneword",
            "   ",
        ];
        let modes = [
            WhiteSpace::Normal,
            WhiteSpace::Nowrap,
            WhiteSpace::Pre,
            WhiteSpace::PreWrap,
            WhiteSpace::PreLine,
            WhiteSpace::BreakSpaces,
        ];
        let widths = [None, Some(40.0), Some(90.0), Some(180.0), Some(600.0)];
        let clamps = [None, Some(1), Some(2), Some(5)];

        for sample in samples {
            for ws in modes {
                let toks = crate::text_run::run_tokens(
                    sample,
                    16.0,
                    false,
                    &fonts,
                    false,
                    0.0,
                    ws,
                    &std::cell::RefCell::new(None),
                    false,
                    None,
                );
                for wrap_at in widths {
                    for clamp in clamps {
                        let mut expected_lines = greedy_wrap(&toks, wrap_at, ws);
                        if let Some(n) = clamp.filter(|&n| expected_lines.len() > n as usize) {
                            expected_lines.truncate(n as usize);
                        }
                        let expected_max = expected_lines
                            .iter()
                            .map(|l| l.width)
                            .fold(0.0f32, f32::max);
                        let (got_count, got_max) = greedy_wrap_metrics(&toks, wrap_at, ws, clamp);
                        assert_eq!(
                            got_count,
                            expected_lines.len(),
                            "line_count mismatch for sample={sample:?} ws={ws:?} wrap_at={wrap_at:?} clamp={clamp:?}"
                        );
                        assert!(
                            (got_max - expected_max).abs() < 1e-4,
                            "max_width mismatch ({got_max} vs {expected_max}) for sample={sample:?} ws={ws:?} wrap_at={wrap_at:?} clamp={clamp:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn cached_run_tokens_shares_arc_isolates_keys_and_matches_ascii_fast_path() {
        clear_run_tokens_cache();
        let fonts = crate::diting_fonts::font_book();
        let samples = [
            "  hello   world\tfoo\r\nbar\x0bbaz\x0cqux  ",
            "singleword",
            "   \t\n  ",
            "a b c d e",
        ];
        for s in samples {
            for ws in [WhiteSpace::Normal, WhiteSpace::Nowrap] {
                let fast = tokens_of(s, 16.0, false, &fonts, false, 1.5, ws, false, None);
                let raw = crate::text_run::tokenize_ws(s, ws);
                assert_eq!(fast.len(), raw.len(), "token count mismatch for {s:?}");
                for (tok, expected) in fast.iter().zip(raw.iter()) {
                    assert_eq!(&tok.text, expected, "token text mismatch for {s:?}");
                    let expected_space = expected.trim().is_empty();
                    assert_eq!(tok.is_space, expected_space);
                }
            }
        }

        let a = cached_run_tokens(
            "News headline card",
            16.0,
            false,
            &fonts,
            false,
            0.0,
            WhiteSpace::Normal,
            false,
            None,
        );
        let b = cached_run_tokens(
            "News headline card",
            16.0,
            false,
            &fonts,
            false,
            0.0,
            WhiteSpace::Normal,
            false,
            None,
        );
        assert!(
            Arc::ptr_eq(&a, &b),
            "identical call must hit RUN_TOKENS_CACHE"
        );

        // Changing font_size, bold, or word_spacing must isolate cache buckets.
        let bigger = cached_run_tokens(
            "News headline card",
            24.0,
            false,
            &fonts,
            false,
            0.0,
            WhiteSpace::Normal,
            false,
            None,
        );
        assert!(!Arc::ptr_eq(&a, &bigger));
        assert!(bigger[0].width > a[0].width);

        let spaced = cached_run_tokens(
            "News headline card",
            16.0,
            false,
            &fonts,
            false,
            10.0,
            WhiteSpace::Normal,
            false,
            None,
        );
        assert!(!Arc::ptr_eq(&a, &spaced));
        assert!((spaced[1].width - a[1].width - 10.0).abs() < 1e-4);

        clear_run_tokens_cache();
        let after_clear = cached_run_tokens(
            "News headline card",
            16.0,
            false,
            &fonts,
            false,
            0.0,
            WhiteSpace::Normal,
            false,
            None,
        );
        assert!(!Arc::ptr_eq(&a, &after_clear));
    }
}
