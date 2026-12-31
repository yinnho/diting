//! Pre-indexed shaped text runs ([`ShapedRun`]) and L1-cached packed greedy
//! line-wrap metrics for [`super`] (`wrap.rs`).
//!
//! Eliminates the 3× full-token-slice scans in `measure_text_leaf` /
//! `greedy_wrap_metrics` (4.2% self-time in `Editor-TipTap`, #1 Rust self-time
//! symbol) while remaining 100% IEEE-754 bit-identical to `greedy_wrap`:
//! - O(1) `MinContent` (`max_token_w`), `MaxContent` (`unwrapped_max_w`), and
//!   single-line fit (`avail >= max_probe_w`).
//! - 256-slot ABA-free thread-local direct-mapped wrap-metrics cache keyed by
//!   `(run_id, avail_bits, clamp_u32)` so repeated Taffy probes (flex, block,
//!   repair, scrollbar passes, and unchanged `<p>` runs across frames) hit in O(1).
//! - Packed 4-byte-per-word `Box<[f32]>` advance array (`uniform_words`) for
//!   normal/nowrap prose runs: 20× less memory bandwidth than walking 40-byte
//!   `Token` structs interleaved with space tokens.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use super::{Token, greedy_wrap, greedy_wrap_metrics};

/// Compact 4-byte-per-entry packed advance storage for `ShapedRun`, avoiding
/// 40-byte `Token` struct walks across both normal and preserved (`pre-wrap`,
/// `break-spaces`, `pre-line`, `pre`) white-space modes.
enum PackedWrap {
    None,
    /// `[word, uniform_space, word, ...]` for non-preserved prose runs.
    UniformWords {
        space_w: f32,
        words: Box<[f32]>,
    },
    /// `BreakSpaces` with no hard breaks (`\n`) and finite non-negative widths.
    PreservedBreakSpacesNoBreaks(Box<[f32]>),
    /// `BreakSpaces` with hard breaks encoded as `f32::NEG_INFINITY`.
    PreservedBreakSpaces(Box<[f32]>),
    /// `PreWrap` / `PreLine` with no hard breaks and finite non-negative widths:
    /// sign bit `0` = word, sign bit `1` = hanging space (`-width`).
    PreservedPreWrapNoBreaks(Box<[f32]>),
    /// `PreWrap` / `PreLine` with hard breaks encoded as `f32::NEG_INFINITY`,
    /// sign bit `0` = word, finite sign bit `1` = hanging space (`-width`).
    PreservedPreWrap(Box<[f32]>),
}

static NEXT_SHAPED_RUN_ID: AtomicU64 = AtomicU64::new(1);

const WRAP_CACHE_SIZE: usize = 256;
const WRAP_CACHE_MASK: usize = WRAP_CACHE_SIZE - 1;

#[derive(Clone, Copy, Default)]
struct WrapCacheSlot {
    run_id: u64,
    avail_bits: u32,
    clamp_key: u32,
    lines: u32,
    max_w: f32,
}

thread_local! {
    static WRAP_METRICS_CACHE: RefCell<Box<[WrapCacheSlot; WRAP_CACHE_SIZE]>> =
        RefCell::new(Box::new([WrapCacheSlot::default(); WRAP_CACHE_SIZE]));
}

pub(crate) fn clear_wrap_metrics_cache() {
    WRAP_METRICS_CACHE.with(|c| {
        for slot in c.borrow_mut().iter_mut() {
            slot.run_id = 0;
        }
    });
}

#[inline(always)]
fn wrap_cache_index(run_id: u64, avail_bits: u32, clamp_key: u32) -> usize {
    let mut h = run_id.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h ^= (avail_bits as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
    h ^= (clamp_key as u64).rotate_left(17);
    ((h ^ (h >> 32)) as usize) & WRAP_CACHE_MASK
}

/// Shaped token slice plus precomputed O(1) wrap summary metadata and optional
/// packed word-advance array for 20× denser prose wrapping.
pub(crate) struct ShapedRun {
    run_id: u64,
    ws: diting_css::WhiteSpace,
    pub(crate) tokens: Arc<[Token]>,
    pub(crate) has_shy: bool,
    pub(crate) max_token_w: f32,
    pub(crate) unwrapped_lines: usize,
    pub(crate) unwrapped_max_w: f32,
    /// Exact maximum left-hand probe sum (`cur_w + pending_space + t.width` or
    /// `cur_w + t.width`) encountered during the unwrapped pass. Whenever
    /// `avail >= max_probe_w`, zero wrap breaks can occur (ULP-exact).
    pub(crate) max_probe_w: f32,
    /// Compact 4-byte-per-entry packed wrap layout (covers `Normal`/`Nowrap`
    /// uniform prose AND `PreWrap`/`BreakSpaces`/`PreLine` preserved runs).
    packed: PackedWrap,
    /// Lazily cached `paint::est_em(text)` bits (`u32::MAX` = uncomputed) so
    /// repeated `collect_geometry_shared_inner` passes fold text ink in O(1).
    est_em_bits: AtomicU32,
}

impl ShapedRun {
    pub(crate) fn from_tokens(tokens: Arc<[Token]>, ws: diting_css::WhiteSpace) -> Self {
        let run_id = NEXT_SHAPED_RUN_ID.fetch_add(1, Ordering::Relaxed);
        let mut has_shy = false;
        let mut max_token_w = 0.0f32;
        if tokens.is_empty() {
            return Self {
                run_id,
                ws,
                tokens,
                has_shy: false,
                max_token_w: 0.0,
                unwrapped_lines: 1,
                unwrapped_max_w: 0.0,
                max_probe_w: 0.0,
                packed: PackedWrap::None,
                est_em_bits: AtomicU32::new(u32::MAX),
            };
        }

        if ws.preserves_newlines() {
            let mut line_count = 1usize;
            let mut cur_w = 0.0f32;
            let mut max_w = 0.0f32;
            let mut max_probe_w = 0.0f32;
            let mut break_opened_last = false;
            let mut has_break = false;
            let mut can_pack = !ws.no_soft_wrap() && tokens.len() >= 8;
            for t in tokens.iter() {
                if t.width > max_token_w {
                    max_token_w = t.width;
                }
                if t.is_shy {
                    has_shy = true;
                }
                if t.is_break {
                    has_break = true;
                    if cur_w > max_w {
                        max_w = cur_w;
                    }
                    line_count += 1;
                    cur_w = 0.0;
                    break_opened_last = true;
                    continue;
                }
                if can_pack && ((t.width.to_bits() >> 31) != 0 || !t.width.is_finite()) {
                    can_pack = false;
                }
                break_opened_last = false;
                if cur_w > 0.0 && (ws == diting_css::WhiteSpace::BreakSpaces || !t.is_space) {
                    let probe = cur_w + t.width;
                    if probe > max_probe_w {
                        max_probe_w = probe;
                    }
                }
                cur_w += t.width;
            }
            if break_opened_last {
                line_count -= 1;
            } else if cur_w > max_w {
                max_w = cur_w;
            }
            let packed = if can_pack {
                let is_break_spaces = ws == diting_css::WhiteSpace::BreakSpaces;
                let mut arr = Vec::with_capacity(tokens.len());
                if is_break_spaces {
                    for t in tokens.iter() {
                        arr.push(if t.is_break {
                            f32::NEG_INFINITY
                        } else {
                            t.width
                        });
                    }
                    if has_break {
                        PackedWrap::PreservedBreakSpaces(arr.into_boxed_slice())
                    } else {
                        PackedWrap::PreservedBreakSpacesNoBreaks(arr.into_boxed_slice())
                    }
                } else {
                    for t in tokens.iter() {
                        arr.push(if t.is_break {
                            f32::NEG_INFINITY
                        } else if t.is_space {
                            f32::from_bits(t.width.to_bits() | 0x8000_0000)
                        } else {
                            t.width
                        });
                    }
                    if has_break {
                        PackedWrap::PreservedPreWrap(arr.into_boxed_slice())
                    } else {
                        PackedWrap::PreservedPreWrapNoBreaks(arr.into_boxed_slice())
                    }
                }
            } else {
                PackedWrap::None
            };
            return Self {
                run_id,
                ws,
                tokens,
                has_shy,
                max_token_w,
                unwrapped_lines: line_count,
                unwrapped_max_w: max_w,
                max_probe_w,
                packed,
                est_em_bits: AtomicU32::new(u32::MAX),
            };
        }

        // Non-preserved whitespace (`Normal`, `Nowrap`, `PreLine` — note `PreLine`
        // preserves newlines so it took the branch above).
        let mut line_count = 1usize;
        let mut cur_w = 0.0f32;
        let mut max_w = 0.0f32;
        let mut max_probe_w = 0.0f32;
        let mut pending_space = 0.0f32;
        let mut break_opened_last = false;

        // Track whether tokens conform to `[word, uniform_space, word, ...]`
        // (with optional trailing space) so we can pack a dense `Box<[f32]>`.
        let mut can_pack = tokens.len() >= 16;
        let mut expect_word = true;
        let mut uniform_space_w: Option<f32> = None;
        let mut word_count = 0usize;

        for t in tokens.iter() {
            if t.width > max_token_w {
                max_token_w = t.width;
            }
            if t.is_shy {
                has_shy = true;
                can_pack = false;
            }
            if t.is_break {
                can_pack = false;
                pending_space = 0.0;
                if cur_w > max_w {
                    max_w = cur_w;
                }
                line_count += 1;
                cur_w = 0.0;
                break_opened_last = true;
                continue;
            }
            if t.is_space {
                if can_pack {
                    if expect_word {
                        can_pack = false;
                    } else {
                        match uniform_space_w {
                            None => uniform_space_w = Some(t.width),
                            Some(sw) if sw.to_bits() == t.width.to_bits() => {}
                            Some(_) => can_pack = false,
                        }
                        expect_word = true;
                    }
                }
                pending_space += t.width;
                continue;
            }
            if can_pack {
                if !expect_word {
                    can_pack = false;
                } else {
                    word_count += 1;
                    expect_word = false;
                }
            }
            if cur_w > 0.0 {
                let probe = cur_w + pending_space + t.width;
                if probe > max_probe_w {
                    max_probe_w = probe;
                }
            }
            cur_w += pending_space + t.width;
            pending_space = 0.0;
            break_opened_last = false;
        }
        if break_opened_last {
            line_count -= 1;
        } else if cur_w > max_w {
            max_w = cur_w;
        }

        let packed = if can_pack && word_count >= 8 && !has_shy {
            let sw = uniform_space_w.unwrap_or(0.0);
            let mut words = Vec::with_capacity(word_count);
            let mut all_pos = true;
            for t in tokens.iter() {
                if !t.is_space {
                    if t.width <= 0.0 {
                        all_pos = false;
                    }
                    words.push(t.width);
                }
            }
            if all_pos {
                PackedWrap::UniformWords {
                    space_w: sw,
                    words: words.into_boxed_slice(),
                }
            } else {
                PackedWrap::None
            }
        } else {
            PackedWrap::None
        };

        Self {
            run_id,
            ws,
            tokens,
            has_shy,
            max_token_w,
            unwrapped_lines: line_count,
            unwrapped_max_w: max_w,
            max_probe_w,
            packed,
            est_em_bits: AtomicU32::new(u32::MAX),
        }
    }

    #[inline]
    pub(crate) fn as_tokens(&self) -> &[Token] {
        &self.tokens
    }

    #[inline]
    pub(crate) fn tokens_arc(&self) -> &Arc<[Token]> {
        &self.tokens
    }

    /// Lazily cached `paint::est_em(text)` so repeated geometry-collect ink
    /// folds avoid re-scanning paragraph bytes.
    #[inline]
    pub(crate) fn est_em(&self, text: &str) -> f32 {
        let bits = self.est_em_bits.load(Ordering::Relaxed);
        if bits != u32::MAX {
            return f32::from_bits(bits);
        }
        let em = crate::paint::est_em(text);
        self.est_em_bits.store(em.to_bits(), Ordering::Relaxed);
        em
    }
}

/// Bit-exact fast twin of [`greedy_wrap_metrics`] operating on a pre-indexed
/// [`ShapedRun`], with O(1) unwrapped / single-line / L1-cache hits and a
/// packed 4-byte-per-word loop for prose misses.
#[inline]
pub(crate) fn greedy_wrap_metrics_shaped(
    shaped: &ShapedRun,
    wrap_at: Option<f32>,
    ws: diting_css::WhiteSpace,
    line_clamp: Option<u32>,
) -> (usize, f32) {
    if shaped.ws != ws {
        return greedy_wrap_metrics(&shaped.tokens, wrap_at, ws, line_clamp);
    }
    let clamp = line_clamp.map(|n| n as usize);
    let can_use_unwrapped = match wrap_at {
        None => true,
        Some(avail) => !shaped.has_shy && avail >= shaped.max_probe_w,
    };
    if can_use_unwrapped && (clamp.is_none() || clamp.is_some_and(|c| shaped.unwrapped_lines <= c))
    {
        return (shaped.unwrapped_lines, shaped.unwrapped_max_w);
    }

    let Some(avail) = wrap_at else {
        return greedy_wrap_metrics(&shaped.tokens, None, ws, line_clamp);
    };

    // Check L1 direct-mapped cache for longer multi-word runs (`tokens.len() >= 24`);
    // shorter runs finish faster in the packed 4-byte loop than touching TLS.
    let use_cache = shaped.tokens.len() >= 24;
    let avail_bits = avail.to_bits();
    let clamp_key = line_clamp.unwrap_or(u32::MAX);
    let cache_idx = if use_cache {
        let idx = wrap_cache_index(shaped.run_id, avail_bits, clamp_key);
        let hit = WRAP_METRICS_CACHE.with(|c| {
            let slot = c.borrow()[idx];
            (slot.run_id == shaped.run_id
                && slot.avail_bits == avail_bits
                && slot.clamp_key == clamp_key)
                .then_some((slot.lines as usize, slot.max_w))
        });
        if let Some(res) = hit {
            return res;
        }
        idx
    } else {
        0
    };

    let res = match &shaped.packed {
        PackedWrap::UniformWords { space_w, words } => {
            wrap_uniform_words(words, *space_w, avail, clamp)
        }
        PackedWrap::PreservedBreakSpacesNoBreaks(widths) => {
            wrap_preserved_bs_nobreaks(widths, avail, clamp)
        }
        PackedWrap::PreservedBreakSpaces(widths) => wrap_preserved_bs(widths, avail, clamp),
        PackedWrap::PreservedPreWrapNoBreaks(widths) => {
            wrap_preserved_pw_nobreaks(widths, avail, clamp)
        }
        PackedWrap::PreservedPreWrap(widths) => wrap_preserved_pw(widths, avail, clamp),
        PackedWrap::None if !ws.preserves_newlines() && !shaped.has_shy => {
            wrap_tokens_no_shy(&shaped.tokens, avail, clamp)
        }
        PackedWrap::None if shaped.has_shy && !ws.preserves_newlines() => {
            let mut lines = greedy_wrap(&shaped.tokens, Some(avail), ws);
            if let Some(n) = clamp.filter(|&n| lines.len() > n) {
                lines.truncate(n);
            }
            let max_w = lines.iter().map(|l| l.width).fold(0.0, f32::max);
            (lines.len(), max_w)
        }
        PackedWrap::None => greedy_wrap_metrics(&shaped.tokens, Some(avail), ws, line_clamp),
    };

    if use_cache && res.0 <= u32::MAX as usize {
        WRAP_METRICS_CACHE.with(|c| {
            c.borrow_mut()[cache_idx] = WrapCacheSlot {
                run_id: shaped.run_id,
                avail_bits,
                clamp_key,
                lines: res.0 as u32,
                max_w: res.1,
            };
        });
    }
    res
}

/// Packed 4-byte-per-word greedy line breaker preserving exact IEEE-754
/// operation order with [`greedy_wrap_metrics`]:
/// - overflow check: `cur_w > 0.0 && (cur_w + space_w) + w > avail`
/// - accumulation:   `cur_w += space_w + w`
#[inline]
fn wrap_uniform_words(
    words: &[f32],
    space_w: f32,
    avail: f32,
    clamp: Option<usize>,
) -> (usize, f32) {
    let mut line_count = 1usize;
    let mut cur_w = words[0];
    let mut max_w = 0.0f32;
    if let Some(c) = clamp {
        for &w in &words[1..] {
            if cur_w > 0.0 && cur_w + space_w + w > avail {
                if line_count <= c && cur_w > max_w {
                    max_w = cur_w;
                }
                line_count += 1;
                cur_w = w;
            } else {
                cur_w += space_w + w;
            }
        }
        if line_count <= c && cur_w > max_w {
            max_w = cur_w;
        }
        (line_count.min(c), max_w)
    } else {
        for &w in &words[1..] {
            if cur_w + space_w + w > avail {
                max_w = max_w.max(cur_w);
                line_count += 1;
                cur_w = w;
            } else {
                cur_w += space_w + w;
            }
        }
        max_w = max_w.max(cur_w);
        (line_count, max_w)
    }
}

/// Packed 4-byte-per-token `BreakSpaces` loop without hard breaks.
#[inline]
fn wrap_preserved_bs_nobreaks(widths: &[f32], avail: f32, clamp: Option<usize>) -> (usize, f32) {
    let mut line_count = 1usize;
    let mut cur_w = widths[0];
    let mut max_w = 0.0f32;
    if let Some(c) = clamp {
        for &w in &widths[1..] {
            if cur_w > 0.0 && cur_w + w > avail {
                if line_count <= c && cur_w > max_w {
                    max_w = cur_w;
                }
                line_count += 1;
                cur_w = w;
            } else {
                cur_w += w;
            }
        }
        if line_count <= c && cur_w > max_w {
            max_w = cur_w;
        }
        (line_count.min(c), max_w)
    } else {
        for &w in &widths[1..] {
            if cur_w > 0.0 && cur_w + w > avail {
                max_w = max_w.max(cur_w);
                line_count += 1;
                cur_w = w;
            } else {
                cur_w += w;
            }
        }
        max_w = max_w.max(cur_w);
        (line_count, max_w)
    }
}

/// Packed 4-byte-per-token `BreakSpaces` loop with hard breaks (`f32::NEG_INFINITY`).
#[inline]
fn wrap_preserved_bs(widths: &[f32], avail: f32, clamp: Option<usize>) -> (usize, f32) {
    let mut line_count = 1usize;
    let mut cur_w = 0.0f32;
    let mut max_w = 0.0f32;
    let mut break_opened_last = false;
    let within_clamp = |cnt: usize| clamp.is_none_or(|c| cnt <= c);
    for &w in widths {
        if !w.is_finite() {
            if within_clamp(line_count) {
                max_w = max_w.max(cur_w);
            }
            line_count += 1;
            cur_w = 0.0;
            break_opened_last = true;
            continue;
        }
        break_opened_last = false;
        if cur_w > 0.0 && cur_w + w > avail {
            if within_clamp(line_count) {
                max_w = max_w.max(cur_w);
            }
            line_count += 1;
            cur_w = w;
        } else {
            cur_w += w;
        }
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

/// Packed 4-byte-per-token `PreWrap`/`PreLine` loop without hard breaks
/// (sign bit 1 = hanging space, sign bit 0 = word).
#[inline]
fn wrap_preserved_pw_nobreaks(widths: &[f32], avail: f32, clamp: Option<usize>) -> (usize, f32) {
    let mut line_count = 1usize;
    let mut cur_w = f32::from_bits(widths[0].to_bits() & 0x7fff_ffff);
    let mut max_w = 0.0f32;
    if let Some(c) = clamp {
        for &v in &widths[1..] {
            let w = f32::from_bits(v.to_bits() & 0x7fff_ffff);
            if cur_w > 0.0 && !v.is_sign_negative() && cur_w + w > avail {
                if line_count <= c && cur_w > max_w {
                    max_w = cur_w;
                }
                line_count += 1;
                cur_w = w;
            } else {
                cur_w += w;
            }
        }
        if line_count <= c && cur_w > max_w {
            max_w = cur_w;
        }
        (line_count.min(c), max_w)
    } else {
        for &v in &widths[1..] {
            let w = f32::from_bits(v.to_bits() & 0x7fff_ffff);
            if cur_w > 0.0 && !v.is_sign_negative() && cur_w + w > avail {
                max_w = max_w.max(cur_w);
                line_count += 1;
                cur_w = w;
            } else {
                cur_w += w;
            }
        }
        max_w = max_w.max(cur_w);
        (line_count, max_w)
    }
}

/// Packed 4-byte-per-token `PreWrap`/`PreLine` loop with hard breaks
/// (`f32::NEG_INFINITY` = break, finite sign bit 1 = hanging space).
#[inline]
fn wrap_preserved_pw(widths: &[f32], avail: f32, clamp: Option<usize>) -> (usize, f32) {
    let mut line_count = 1usize;
    let mut cur_w = 0.0f32;
    let mut max_w = 0.0f32;
    let mut break_opened_last = false;
    let within_clamp = |cnt: usize| clamp.is_none_or(|c| cnt <= c);
    for &v in widths {
        if !v.is_finite() {
            if within_clamp(line_count) {
                max_w = max_w.max(cur_w);
            }
            line_count += 1;
            cur_w = 0.0;
            break_opened_last = true;
            continue;
        }
        break_opened_last = false;
        let w = f32::from_bits(v.to_bits() & 0x7fff_ffff);
        if cur_w > 0.0 && !v.is_sign_negative() && cur_w + w > avail {
            if within_clamp(line_count) {
                max_w = max_w.max(cur_w);
            }
            line_count += 1;
            cur_w = w;
        } else {
            cur_w += w;
        }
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

/// Non-shy non-preserved fallback skipping the redundant `tokens.iter().any(|t| t.is_shy)` scan.
#[inline]
fn wrap_tokens_no_shy(tokens: &[Token], avail: f32, clamp: Option<usize>) -> (usize, f32) {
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
        if cur_w > 0.0 && cur_w + pending_space + t.width > avail {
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

/// Fast pre-indexed twin of `text_run::measure_text_leaf` using [`ShapedRun`]
/// (O(1) MinContent/MaxContent/single-line/L1-cached probes + packed 4 B/word
/// prose wrapping).
pub(crate) fn measure_text_leaf_shaped(
    shaped: &ShapedRun,
    line_height: f32,
    pad: f32,
    inputs: &diting_taffy::tree::LayoutInput,
    ws: diting_css::WhiteSpace,
    line_clamp: Option<u32>,
) -> diting_taffy::tree::LayoutOutput {
    let known = inputs.known_dimensions;
    let lh = line_height;
    if shaped.as_tokens().is_empty() {
        return diting_taffy::tree::LayoutOutput::HIDDEN;
    }
    let min_content = matches!(
        inputs.available_space.width,
        diting_taffy::AvailableSpace::MinContent
    );
    let (line_count, max_line) = if min_content && !ws.no_soft_wrap() {
        let lc = match line_clamp {
            Some(c) => shaped.unwrapped_lines.min(c as usize),
            None => shaped.unwrapped_lines,
        };
        (lc, shaped.max_token_w)
    } else {
        let wrap_at = if ws.no_soft_wrap() {
            None
        } else {
            match inputs.available_space.width {
                diting_taffy::AvailableSpace::Definite(w) => Some(w),
                _ => None,
            }
        };
        greedy_wrap_metrics_shaped(shaped, wrap_at, ws, line_clamp)
    };
    let size = diting_taffy::geometry::Size {
        width: known.width.unwrap_or(max_line.ceil()),
        height: known.height.unwrap_or(line_count as f32 * lh + pad),
    };
    diting_taffy::tree::LayoutOutput::from_sizes(
        size,
        diting_taffy::tree::ScrollableOverflow::new(
            diting_taffy::geometry::Rect {
                left: 0.0,
                top: 0.0,
                right: size.width,
                bottom: size.height,
            },
            diting_taffy::geometry::Point { x: false, y: false },
        ),
    )
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use diting_css::WhiteSpace;

    use super::*;
    use crate::diting_fonts::font_book;
    use crate::text::tokens_of;

    #[test]
    fn shaped_wrap_metrics_bit_exact_with_greedy_wrap_metrics() {
        let fonts = font_book();
        let samples = [
            "",
            "hello",
            "   leading and trailing spaces   ",
            "Longtemps, je me suis couché de bonne heure. Parfois, à peine ma bougie éteinte, mes yeux se fermaient si vite que je n’avais pas le temps de me dire : « Je m’endors. »",
            "soft\u{00AD}hyphenated super\u{00AD}cali\u{00AD}fragilistic words here",
            "line1\nline2\n\nline4 with many words that wrap nicely across narrow boxes",
            "crlf\r\nline2\rline3\twith\ttabs   and   many   words   to   trigger   packed   wrapping",
            "日本語とEnglishが混在するテキストの折り返し検証です。",
            "a  b   c    d",
            "one two three four five six seven eight nine ten eleven twelve thirteen fourteen",
        ];
        let modes = [
            WhiteSpace::Normal,
            WhiteSpace::Nowrap,
            WhiteSpace::Pre,
            WhiteSpace::PreWrap,
            WhiteSpace::PreLine,
            WhiteSpace::BreakSpaces,
        ];
        let widths = [
            None,
            Some(0.0),
            Some(40.0),
            Some(120.0),
            Some(300.0),
            Some(2000.0),
        ];
        let clamps = [None, Some(1), Some(2), Some(5)];

        for sample in samples {
            for ws in modes {
                let toks: Arc<[Token]> =
                    tokens_of(sample, 16.0, false, &fonts, false, 0.0, ws, false, None).into();
                // Verify streaming `tokens_of` matches `tokenize_ws` + `advance_width` bit-for-bit.
                let raw = crate::text_run::tokenize_ws(sample, ws);
                assert_eq!(
                    toks.len(),
                    raw.len(),
                    "token count mismatch ws={ws:?} sample={sample:?}"
                );
                for (tok, r) in toks.iter().zip(&raw) {
                    assert_eq!(tok.text, *r, "token text mismatch ws={ws:?}");
                    let exp_break = r == "\n";
                    let exp_shy = r == "\u{00AD}";
                    let exp_space = !exp_break && !exp_shy && r.trim().is_empty();
                    assert_eq!(
                        (tok.is_break, tok.is_shy, tok.is_space),
                        (exp_break, exp_shy, exp_space)
                    );
                    let exp_w = if exp_break || exp_shy {
                        0.0
                    } else {
                        fonts.advance_width(r, 16.0, false, false, None)
                    };
                    assert_eq!(
                        tok.width.to_bits(),
                        exp_w.to_bits(),
                        "width mismatch tok={r:?}"
                    );
                }
                let shaped = ShapedRun::from_tokens(Arc::clone(&toks), ws);
                assert_eq!(
                    shaped.est_em(sample).to_bits(),
                    crate::paint::est_em(sample).to_bits()
                );
                let oracle_max_tok = toks.iter().map(|t| t.width).fold(0.0, f32::max);
                assert_eq!(shaped.max_token_w.to_bits(), oracle_max_tok.to_bits());
                for wrap_at in widths {
                    for clamp in clamps {
                        let got = greedy_wrap_metrics_shaped(&shaped, wrap_at, ws, clamp);
                        let exp = greedy_wrap_metrics(&toks, wrap_at, ws, clamp);
                        assert_eq!(
                            (got.0, got.1.to_bits()),
                            (exp.0, exp.1.to_bits()),
                            "mismatch for ws={ws:?} wrap_at={wrap_at:?} clamp={clamp:?} sample={sample:?}"
                        );
                    }
                }
            }
        }
        // Verify preserved-whitespace packed variants actually activate for long TipTap-like runs.
        let long_pw: Arc<[Token]> = tokens_of(
            "one two three four five six seven eight nine ten eleven twelve",
            16.0,
            false,
            &fonts,
            false,
            0.0,
            WhiteSpace::BreakSpaces,
            false,
            None,
        )
        .into();
        assert!(matches!(
            ShapedRun::from_tokens(long_pw, WhiteSpace::BreakSpaces).packed,
            PackedWrap::PreservedBreakSpacesNoBreaks(_)
        ));
        let long_prewrap: Arc<[Token]> = tokens_of(
            "one two three four five six\nseven eight nine ten eleven twelve",
            16.0,
            false,
            &fonts,
            false,
            0.0,
            WhiteSpace::PreWrap,
            false,
            None,
        )
        .into();
        assert!(matches!(
            ShapedRun::from_tokens(long_prewrap, WhiteSpace::PreWrap).packed,
            PackedWrap::PreservedPreWrap(_)
        ));
    }

    #[test]
    #[ignore = "Wave 17D Target 3B microbench: ShapedRun packed wrap + cache vs greedy_wrap_metrics"]
    fn bench_wave17d_greedy_wrap_metrics_vs_shaped() {
        let fonts = font_book();
        let para = "Longtemps, je me suis couché de bonne heure. Parfois, à peine ma bougie éteinte, mes yeux se fermaient si vite que je n’avais pas le temps de me dire : « Je m’endors. » Et, une demi-heure après, la pensée qu’il était temps de chercher le sommeil m’éveillait ; je voulais poser le volume que je croyais avoir encore dans les mains et souffler ma lumière ; je n’avais pas cessé en dormant de faire des réflexions sur ce que je venais de lire, mais ces réflexions avaient pris un tour un peu particulier ; il me semblait que j’étais moi-même ce dont parlait l’ouvrage : une église, un quatuor, la rivalité de François Ier et de Charles Quint. ";
        let big = para.repeat(60); // ~38 KB paragraph
        let toks: Arc<[Token]> = tokens_of(
            &big,
            16.0,
            false,
            &fonts,
            false,
            0.0,
            WhiteSpace::Normal,
            false,
            None,
        )
        .into();
        let shaped = ShapedRun::from_tokens(Arc::clone(&toks), WhiteSpace::Normal);
        assert!(matches!(shaped.packed, PackedWrap::UniformWords { .. }));

        let iters = 200usize;
        // 1. Cold-miss packed uniform_words (varying width each iter to defeat cache)
        let t0 = Instant::now();
        let mut sink = 0usize;
        for i in 0..iters {
            let w = 480.0 + (i as f32) * 0.5;
            sink ^= greedy_wrap_metrics_shaped(&shaped, Some(w), WhiteSpace::Normal, None).0;
        }
        let packed_us = t0.elapsed().as_micros() as f64 / iters as f64;

        // 2. Warm repeated-width L1 cache hit (typical Taffy re-probe)
        let t1 = Instant::now();
        for _ in 0..iters {
            sink ^= greedy_wrap_metrics_shaped(&shaped, Some(600.0), WhiteSpace::Normal, None).0;
        }
        let cached_us = t1.elapsed().as_micros() as f64 / iters as f64;

        // 3. Baseline greedy_wrap_metrics
        let t2 = Instant::now();
        for i in 0..iters {
            let w = 480.0 + (i as f32) * 0.5;
            sink ^= greedy_wrap_metrics(&toks, Some(w), WhiteSpace::Normal, None).0;
        }
        let base_us = t2.elapsed().as_micros() as f64 / iters as f64;

        eprintln!(
            "[bench_wave17d_wrap] tokens={} baseline={:.1}us packed_miss={:.1}us ({:.2}x) warm_hit={:.2}us ({:.0}x) sink={}",
            toks.len(),
            base_us,
            packed_us,
            base_us / packed_us.max(0.01),
            cached_us,
            base_us / cached_us.max(0.001),
            sink
        );
    }
}
