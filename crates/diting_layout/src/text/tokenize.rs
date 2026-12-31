//! Zero-copy slice-based text tokenizers (`tokenize`, `tokenize_ws`) and
//! streaming `Token` builders shared by `text_run` and `text::wrap`.
//!
//! Split out of `text_run.rs` / `text/wrap.rs` so both stay well under the
//! layering audit's god-file cap while keeping all whitespace regimes
//! (`Normal`, `Nowrap`, `PreLine`, `Pre`, `PreWrap`, `BreakSpaces`) on
//! allocation-minimal slice fast paths with inline CRLF normalization.

use crate::text::FontBook;
use crate::text::wrap::Token;
use crate::text_run::is_cjk;

/// Append collapsed-whitespace tokens from `text` directly into `tokens`
/// using zero-copy slice scanning (ASCII byte loop fast path + UTF-8
/// `char_indices` slice path, avoiding char-by-char `String` growth).
pub(crate) fn tokenize_into(text: &str, tokens: &mut Vec<String>) {
    if text.is_empty() {
        return;
    }
    if text.is_ascii() {
        let bytes = text.as_bytes();
        let mut i = 0usize;
        let mut last_space = tokens.last().is_some_and(|t| t.trim().is_empty());
        while i < bytes.len() {
            let word_start = i;
            while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0c) {
                i += 1;
            }
            if i > word_start {
                tokens.push(text[word_start..i].to_string());
                last_space = false;
            }
            if i < bytes.len() {
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0c) {
                    i += 1;
                }
                if !last_space {
                    tokens.push(" ".to_string());
                    last_space = true;
                }
            }
        }
        return;
    }
    let mut word_start: Option<usize> = None;
    let mut last_space = tokens.last().is_some_and(|t| t.trim().is_empty());
    for (byte_i, ch) in text.char_indices() {
        if ch.is_whitespace() {
            if let Some(ws_start) = word_start.take() {
                tokens.push(text[ws_start..byte_i].to_string());
                last_space = false;
            }
            if !last_space {
                tokens.push(" ".to_string());
                last_space = true;
            }
        } else if ch == '\u{00AD}' || is_cjk(ch) {
            if let Some(ws_start) = word_start.take() {
                tokens.push(text[ws_start..byte_i].to_string());
            }
            tokens.push(text[byte_i..byte_i + ch.len_utf8()].to_string());
            last_space = false;
        } else if word_start.is_none() {
            word_start = Some(byte_i);
        }
    }
    if let Some(ws_start) = word_start {
        tokens.push(text[ws_start..].to_string());
    }
}

/// Preserved-whitespace (`Pre` / `PreWrap` / `BreakSpaces`) string tokenizer
/// with inline `\r\n` / `\r` normalization (zero whole-string `replace` copy).
pub(crate) fn tokenize_preserved_ws(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut tokens = Vec::with_capacity((text.len() / 4).clamp(1, 2048));
    if text.is_ascii() {
        let bytes = text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let word_start = i;
            while i < bytes.len() && !matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0c) {
                i += 1;
            }
            if i > word_start {
                tokens.push(text[word_start..i].to_string());
            }
            if i < bytes.len() {
                match bytes[i] {
                    b' ' => {
                        tokens.push(" ".to_string());
                        i += 1;
                    }
                    b'\n' => {
                        tokens.push("\n".to_string());
                        i += 1;
                    }
                    b'\r' => {
                        tokens.push("\n".to_string());
                        i += if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                            2
                        } else {
                            1
                        };
                    }
                    b'\t' => {
                        tokens.push("        ".to_string());
                        i += 1;
                    }
                    _ => {
                        tokens.push(text[i..i + 1].to_string());
                        i += 1;
                    }
                }
            }
        }
        return tokens;
    }
    let mut word_start: Option<usize> = None;
    let mut skip_lf = false;
    for (byte_i, ch) in text.char_indices() {
        if ch == '\n' && skip_lf {
            skip_lf = false;
            continue;
        }
        skip_lf = false;
        match ch {
            '\n' | '\r' => {
                if let Some(ws_start) = word_start.take() {
                    tokens.push(text[ws_start..byte_i].to_string());
                }
                tokens.push("\n".to_string());
                skip_lf = ch == '\r';
            }
            '\t' => {
                if let Some(ws_start) = word_start.take() {
                    tokens.push(text[ws_start..byte_i].to_string());
                }
                tokens.push("        ".to_string());
            }
            _ if ch.is_whitespace() || ch == '\u{00AD}' || is_cjk(ch) => {
                if let Some(ws_start) = word_start.take() {
                    tokens.push(text[ws_start..byte_i].to_string());
                }
                tokens.push(text[byte_i..byte_i + ch.len_utf8()].to_string());
            }
            _ if word_start.is_none() => word_start = Some(byte_i),
            _ => {}
        }
    }
    if let Some(ws_start) = word_start {
        tokens.push(text[ws_start..].to_string());
    }
    tokens
}

#[inline]
fn word_tok(w: &str, width: f32) -> Token {
    Token {
        is_space: false,
        is_break: false,
        is_ellipsis: false,
        is_shy: false,
        hyphen_width: 0.0,
        width,
        text: w.to_string(),
        scale: 1.0,
    }
}

#[inline]
fn space_tok(s: &str, width: f32) -> Token {
    Token {
        is_space: true,
        is_break: false,
        is_ellipsis: false,
        is_shy: false,
        hyphen_width: 0.0,
        width,
        text: s.to_string(),
        scale: 1.0,
    }
}

#[inline]
fn break_tok() -> Token {
    Token {
        is_space: false,
        is_break: true,
        is_ellipsis: false,
        is_shy: false,
        hyphen_width: 0.0,
        width: 0.0,
        text: "\n".to_string(),
        scale: 1.0,
    }
}

#[inline]
fn shy_tok(hyphen_width: f32) -> Token {
    Token {
        is_space: false,
        is_break: false,
        is_ellipsis: false,
        is_shy: true,
        hyphen_width,
        width: 0.0,
        text: "\u{00AD}".to_string(),
        scale: 1.0,
    }
}

#[inline]
fn stream_collapsed_tokens(
    text: &str,
    word_spacing: f32,
    measure: &impl Fn(&str) -> f32,
    space_w: &mut Option<f32>,
    hyphen_w: &mut Option<f32>,
    out: &mut Vec<Token>,
) {
    if text.is_ascii() {
        let is_ws = |b: u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0c);
        let bytes = text.as_bytes();
        let mut start = 0;
        while start < bytes.len() && is_ws(bytes[start]) {
            start += 1;
        }
        let mut end = bytes.len();
        while end > start && is_ws(bytes[end - 1]) {
            end -= 1;
        }
        let mut i = start;
        while i < end {
            let word_start = i;
            while i < end && !is_ws(bytes[i]) {
                i += 1;
            }
            if i > word_start {
                let w = &text[word_start..i];
                out.push(word_tok(w, measure(w)));
            }
            if i < end {
                while i < end && is_ws(bytes[i]) {
                    i += 1;
                }
                let sw = *space_w.get_or_insert_with(|| measure(" ") + word_spacing);
                out.push(space_tok(" ", sw));
            }
        }
        return;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut word_start: Option<usize> = None;
    let mut prev_space = false;
    for (byte_i, ch) in trimmed.char_indices() {
        if ch.is_whitespace() {
            if let Some(ws_start) = word_start.take() {
                let w = &trimmed[ws_start..byte_i];
                out.push(word_tok(w, measure(w)));
            }
            if !prev_space {
                let sw = *space_w.get_or_insert_with(|| measure(" ") + word_spacing);
                out.push(space_tok(" ", sw));
                prev_space = true;
            }
        } else if ch == '\u{00AD}' {
            if let Some(ws_start) = word_start.take() {
                let w = &trimmed[ws_start..byte_i];
                out.push(word_tok(w, measure(w)));
            }
            let hw = *hyphen_w.get_or_insert_with(|| measure("-"));
            out.push(shy_tok(hw));
            prev_space = false;
        } else if is_cjk(ch) {
            if let Some(ws_start) = word_start.take() {
                let w = &trimmed[ws_start..byte_i];
                out.push(word_tok(w, measure(w)));
            }
            let seg = &trimmed[byte_i..byte_i + ch.len_utf8()];
            out.push(word_tok(seg, measure(seg)));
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
        out.push(word_tok(w, measure(w)));
    }
}

/// Streaming zero-intermediate-`Vec<String>` `Token` builder for all non-small-caps
/// white-space modes (`Normal`, `Nowrap`, `PreLine`, `Pre`, `PreWrap`,
/// `BreakSpaces`), hoisting `AsciiFastTable` and caching space/tab/hyphen widths.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_tokens_fast(
    text: &str,
    font_size: f32,
    bold: bool,
    fonts: &FontBook,
    mono: bool,
    word_spacing: f32,
    ws: diting_css::WhiteSpace,
    han: Option<crate::text::HanSlot>,
) -> Vec<Token> {
    if text.is_empty() {
        return Vec::new();
    }
    let fast_tbl = if font_size > 0.0 && !crate::web_fonts::has_bound_web_fonts() {
        fonts.ascii_fast_table(bold, mono)
    } else {
        None
    };
    let measure = |s: &str| -> f32 {
        if font_size <= 0.0 || s.is_empty() {
            return 0.0;
        }
        if let Some(tbl) = fast_tbl
            && let Some(w) = tbl.advance_width(s.as_bytes(), font_size)
        {
            return w;
        }
        fonts.advance_width(s, font_size, bold, mono, han)
    };
    let mut out = Vec::with_capacity((text.len() / 4).clamp(1, 2048));
    let mut space_w: Option<f32> = None;
    let mut hyphen_w: Option<f32> = None;
    use diting_css::WhiteSpace as Ws;
    match ws {
        Ws::Normal | Ws::Nowrap => {
            stream_collapsed_tokens(
                text,
                word_spacing,
                &measure,
                &mut space_w,
                &mut hyphen_w,
                &mut out,
            );
        }
        Ws::PreLine => {
            for (i, seg) in text.split('\n').enumerate() {
                if i > 0 {
                    out.push(break_tok());
                }
                let seg = seg.strip_suffix('\r').unwrap_or(seg);
                stream_collapsed_tokens(
                    seg,
                    word_spacing,
                    &measure,
                    &mut space_w,
                    &mut hyphen_w,
                    &mut out,
                );
            }
        }
        Ws::Pre | Ws::PreWrap | Ws::BreakSpaces => {
            let mut tab_w: Option<f32> = None;
            if text.is_ascii() {
                let bytes = text.as_bytes();
                let mut i = 0usize;
                while i < bytes.len() {
                    let word_start = i;
                    while i < bytes.len()
                        && !matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
                    {
                        i += 1;
                    }
                    if i > word_start {
                        let w = &text[word_start..i];
                        out.push(word_tok(w, measure(w)));
                    }
                    if i < bytes.len() {
                        match bytes[i] {
                            b' ' => {
                                let sw =
                                    *space_w.get_or_insert_with(|| measure(" ") + word_spacing);
                                out.push(space_tok(" ", sw));
                                i += 1;
                            }
                            b'\n' => {
                                out.push(break_tok());
                                i += 1;
                            }
                            b'\r' => {
                                out.push(break_tok());
                                i += if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                                    2
                                } else {
                                    1
                                };
                            }
                            b'\t' => {
                                let tw = *tab_w
                                    .get_or_insert_with(|| measure("        ") + word_spacing);
                                out.push(space_tok("        ", tw));
                                i += 1;
                            }
                            _ => {
                                let seg = &text[i..i + 1];
                                out.push(space_tok(seg, measure(seg) + word_spacing));
                                i += 1;
                            }
                        }
                    }
                }
                return out;
            }
            let mut word_start: Option<usize> = None;
            let mut skip_lf = false;
            for (byte_i, ch) in text.char_indices() {
                if ch == '\n' && skip_lf {
                    skip_lf = false;
                    continue;
                }
                skip_lf = false;
                match ch {
                    '\n' | '\r' => {
                        if let Some(ws_start) = word_start.take() {
                            let w = &text[ws_start..byte_i];
                            out.push(word_tok(w, measure(w)));
                        }
                        out.push(break_tok());
                        skip_lf = ch == '\r';
                    }
                    ' ' => {
                        if let Some(ws_start) = word_start.take() {
                            let w = &text[ws_start..byte_i];
                            out.push(word_tok(w, measure(w)));
                        }
                        let sw = *space_w.get_or_insert_with(|| measure(" ") + word_spacing);
                        out.push(space_tok(" ", sw));
                    }
                    '\t' => {
                        if let Some(ws_start) = word_start.take() {
                            let w = &text[ws_start..byte_i];
                            out.push(word_tok(w, measure(w)));
                        }
                        let tw = *tab_w.get_or_insert_with(|| measure("        ") + word_spacing);
                        out.push(space_tok("        ", tw));
                    }
                    _ if ch.is_whitespace() => {
                        if let Some(ws_start) = word_start.take() {
                            let w = &text[ws_start..byte_i];
                            out.push(word_tok(w, measure(w)));
                        }
                        let seg = &text[byte_i..byte_i + ch.len_utf8()];
                        out.push(space_tok(seg, measure(seg) + word_spacing));
                    }
                    '\u{00AD}' => {
                        if let Some(ws_start) = word_start.take() {
                            let w = &text[ws_start..byte_i];
                            out.push(word_tok(w, measure(w)));
                        }
                        let hw = *hyphen_w.get_or_insert_with(|| measure("-"));
                        out.push(shy_tok(hw));
                    }
                    _ if is_cjk(ch) => {
                        if let Some(ws_start) = word_start.take() {
                            let w = &text[ws_start..byte_i];
                            out.push(word_tok(w, measure(w)));
                        }
                        let seg = &text[byte_i..byte_i + ch.len_utf8()];
                        out.push(word_tok(seg, measure(seg)));
                    }
                    _ if word_start.is_none() => word_start = Some(byte_i),
                    _ => {}
                }
            }
            if let Some(ws_start) = word_start {
                let w = &text[ws_start..];
                out.push(word_tok(w, measure(w)));
            }
        }
    }
    out
}
