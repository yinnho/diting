//! Text lines beside floats (#300).
//!
//! A paragraph next to a float keeps its box full-width; only the line boxes
//! that touch the float are shorter and start further in. taffy's float
//! engine knows where the floats are, and hands a text leaf the block
//! formatting context it sits in; this asks it for the free slot of each
//! line, wraps into those slots, and remembers each line's (x, width) so the
//! painter and the range geometry draw the same lines.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use diting_taffy::tree::{LayoutInput, LayoutOutput, NodeId};
use diting_taffy::{BlockContext, Clear};

use super::text::{self, Token};
use diting_css::{TextAlign, WhiteSpace};

/// One laid-out line's slot, relative to the leaf's top-left. `y` is the
/// line's stack position — `i * line_height` for a plain stack, further
/// down when an element box's atomic walk dropped a line below the float.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub x: f32,
    pub y: f32,
    pub width: f32,
}

/// Per-solve map of text leaves whose lines sit beside floats. Stored on
/// `SolvedGeometry` and armed via [`arm_slots`] during `layout_collect` so
/// interleaved solves on the same thread never clobber another session's
/// float line slots.
pub(crate) type FloatLineMap = Rc<HashMap<NodeId, Vec<Slot>>>;

thread_local! {
    static SLOTS: RefCell<HashMap<NodeId, Vec<Slot>>> = RefCell::new(HashMap::new());
    static ACTIVE: RefCell<Option<FloatLineMap>> = const { RefCell::new(None) };
}

pub(crate) fn reset() {
    SLOTS.with(|s| s.borrow_mut().clear());
}

/// The solve finished: hand its recorded float-line slots to `SolvedGeometry`
/// and clear the build-time thread-local.
pub(crate) fn take_slots() -> FloatLineMap {
    Rc::new(SLOTS.with(|s| std::mem::take(&mut *s.borrow_mut())))
}

/// RAII guard that arms a [`FloatLineMap`] for one `layout_collect` walk and
/// restores the previous TLS state on drop.
pub(crate) struct FloatLinesGuard {
    prev: Option<FloatLineMap>,
}

pub(crate) fn arm_slots(map: &FloatLineMap) -> FloatLinesGuard {
    let prev = ACTIVE.with(|a| a.borrow_mut().replace(Rc::clone(map)));
    FloatLinesGuard { prev }
}

impl Drop for FloatLinesGuard {
    fn drop(&mut self) {
        ACTIVE.with(|a| *a.borrow_mut() = self.prev.take());
    }
}

/// The per-line slots recorded for a leaf by the armed layout pass; `None`
/// when no float touched it (uniform lines).
pub(super) fn slots_of(id: NodeId) -> Option<Vec<Slot>> {
    ACTIVE.with(|a| a.borrow().as_ref().and_then(|m| m.get(&id).cloned()))
}

/// Measure a text leaf whose lines may sit beside floats. `None` when the
/// leaf is not in a context that has floats near it (the caller measures as
/// before).
#[allow(clippy::too_many_arguments)]
pub(super) fn measure(
    id: NodeId,
    tokens: &[Token],
    line_height: f32,
    pad: f32,
    inputs: &LayoutInput,
    ws: WhiteSpace,
    align: TextAlign,
    line_clamp: Option<u32>,
    atomic: bool,
    ctx: &BlockContext<'_>,
) -> Option<LayoutOutput> {
    if tokens.is_empty() {
        return None;
    }
    let full = match (inputs.known_dimensions.width, inputs.available_space.width) {
        (Some(w), _) => w,
        (None, diting_taffy::AvailableSpace::Definite(w)) => w,
        _ => return None,
    };
    if !ctx.has_active_floats(0.0) {
        return None;
    }
    let mut slots: Vec<Slot> = Vec::new();
    // nowrap/pre lines cannot break into the band (#313): they break at
    // their hard rules only (nowrap: one line, pre: per newline) and each
    // line starts at its float slot, overflowing to the right — Chrome
    // keeps a nowrap line on the float's line instead of dropping below,
    // and a pre line below the float returns to the edge. An inline
    // ELEMENT box is the exception: too wide for its band it drops below
    // the float (Chrome moves the unbreakable box), and the hard lines
    // after it stay below — bare text overflows in place.
    let mut lines = if ws.no_soft_wrap() || ws.preserves_newlines() {
        let lines = text::greedy_wrap_by(tokens, ws, |_| None);
        if atomic {
            let mut y = 0.0f32;
            for l in &lines {
                let mut s = ctx.find_content_slot(y, 0.0, Clear::None, None);
                let mut guard = 0;
                while l.width > s.width.min(full).max(0.0) + 0.001
                    && s.segment_id.is_some()
                    && guard < 64
                {
                    s = ctx.find_content_slot(y, 0.0, Clear::None, s.segment_id);
                    y = y.max(s.y);
                    guard += 1;
                }
                // The walk's fallback slot answers with the QUERY y, not
                // the float bottoms — a line that fit in no band sits
                // below the floats, and only clear reports that y.
                if guard > 0 && s.segment_id.is_none() {
                    y = y.max(ctx.find_content_slot(y, 0.0, Clear::Both, None).y);
                }
                slots.push(Slot {
                    x: s.x.max(0.0),
                    y,
                    width: s.width.min(full).max(0.0),
                });
                y += line_height;
            }
        } else {
            for i in 0..lines.len() {
                let y = i as f32 * line_height;
                let s = ctx.find_content_slot(y, 0.0, Clear::None, None);
                slots.push(Slot {
                    x: s.x.max(0.0),
                    y,
                    width: s.width.min(full).max(0.0),
                });
            }
        }
        lines
    } else {
        let lines = text::greedy_wrap_by(tokens, ws, |i| {
            while slots.len() <= i {
                let y = slots.len() as f32 * line_height;
                let s = ctx.find_content_slot(y, 0.0, Clear::None, None);
                slots.push(Slot {
                    x: s.x.max(0.0),
                    y,
                    width: s.width.min(full).max(0.0),
                });
            }
            Some(slots[i].width)
        });
        // §9.5 line-box drop: a band too narrow for a line's FIRST word
        // moves that line below the floats (Chrome's narrow-band caption
        // drop — the fitting words above stay beside the float, and the
        // lines after stack under the moved one). Only the first word
        // counts: a multi-word line whose first word fits keeps the
        // band-start overflow posture (#313/#314 pinned).
        let mut y = 0.0f32;
        for (i, l) in lines.iter().enumerate() {
            while slots.len() <= i {
                let y = slots.len() as f32 * line_height;
                let s = ctx.find_content_slot(y, 0.0, Clear::None, None);
                slots.push(Slot {
                    x: s.x.max(0.0),
                    y,
                    width: s.width.min(full).max(0.0),
                });
            }
            let y0 = (i as f32 * line_height).max(y);
            let mut s = ctx.find_content_slot(y0, 0.0, Clear::None, None);
            if let Some(t) = l
                .token_idx
                .iter()
                .copied()
                .find(|&t| !tokens[t].is_space && !tokens[t].is_break)
            {
                let mut guard = 0;
                while tokens[t].width > s.width.min(full).max(0.0) + 0.001
                    && s.segment_id.is_some()
                    && guard < 64
                {
                    s = ctx.find_content_slot(y0, 0.0, Clear::None, s.segment_id);
                    y = y.max(s.y);
                    guard += 1;
                }
                if guard > 0 && s.segment_id.is_none() {
                    y = y.max(ctx.find_content_slot(y0, 0.0, Clear::Both, None).y);
                }
            }
            slots[i] = Slot {
                x: s.x.max(0.0),
                y: y0.max(y),
                width: s.width.min(full).max(0.0),
            };
            y = slots[i].y + line_height;
        }
        lines
    };
    if let Some(n) = line_clamp.filter(|n| lines.len() > *n as usize) {
        lines.truncate(n as usize);
    }
    slots.truncate(lines.len());
    while slots.len() < lines.len() {
        slots.push(Slot {
            x: 0.0,
            y: slots.len() as f32 * line_height,
            width: full,
        });
    }
    // Where the stack ends vertically: a line a drop moved below the
    // floats makes it taller than lines × line-height.
    let bottom = slots.last().map_or(0.0, |s| s.y + line_height);
    // Band-relative line alignment (#313): a centered/right host on the
    // wrap path has no flex promote to lean on, so each line shifts inside
    // its own slot. The shift is baked into the recorded slot x — split
    // and the painter replay it without knowing the align.
    let shift = |s: &mut Slot, l: f32| match align {
        TextAlign::Center => s.x += (s.width - l).max(0.0) / 2.0,
        TextAlign::Right => s.x += (s.width - l).max(0.0),
        _ => {}
    };
    for (s, l) in slots.iter_mut().zip(lines.iter()) {
        shift(s, l.width);
    }
    let widest = lines.iter().map(|l| l.width).fold(0.0, f32::max);
    let size = diting_taffy::geometry::Size {
        width: inputs.known_dimensions.width.unwrap_or(widest.ceil()),
        height: inputs.known_dimensions.height.unwrap_or(bottom + pad),
    };
    if inputs.run_mode == diting_taffy::RunMode::PerformLayout {
        SLOTS.with(|s| s.borrow_mut().insert(id, slots));
    }
    Some(LayoutOutput::from_sizes(
        size,
        // normal scroll origins: the leaf overflows only toward the inline end/block end
        diting_taffy::tree::ScrollableOverflow::new(
            diting_taffy::geometry::Rect {
                left: 0.0,
                top: 0.0,
                right: size.width,
                bottom: size.height,
            },
            diting_taffy::geometry::Point { x: false, y: false },
        ),
    ))
}

/// One painted line of a run that sits beside a float.
pub(super) struct Line {
    /// The run's raw text for this line (the painter re-tokenizes it).
    pub text: String,
    pub tokens: std::sync::Arc<[Token]>,
    pub slot: Slot,
    /// Char range of the line in the run's text, for the range geometry.
    pub from: u32,
    pub to: u32,
}

/// Cut a run into the lines `measure` laid out, using the slots it recorded.
pub(super) fn split(
    text: &str,
    toks: &[Token],
    ws: WhiteSpace,
    line_height: f32,
    slots: &[Slot],
) -> Vec<Line> {
    // A slot width is not a wrap opportunity for nowrap/pre — they replay
    // their hard breaks and overflow the band (measure records one slot per
    // hard line for exactly this).
    let soft = !ws.no_soft_wrap() && !ws.preserves_newlines();
    let lines = text::greedy_wrap_by(toks, ws, |i| {
        soft.then(|| slots.get(i).map(|s| s.width)).flatten()
    });
    let chars: Vec<char> = text.chars().collect();
    let ranges = super::text_geom::token_chars(&chars, toks, ws);
    lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| {
            let (first, last) = (*l.token_idx.first()?, *l.token_idx.last()?);
            let (from, to) = (ranges[first].0, ranges[last].1);
            Some(Line {
                text: chars[from as usize..to as usize].iter().collect(),
                tokens: l
                    .token_idx
                    .iter()
                    .map(|&t| toks[t].clone())
                    .collect::<Vec<_>>()
                    .into(),
                slot: slots.get(i).copied().unwrap_or(Slot {
                    x: 0.0,
                    y: i as f32 * line_height,
                    width: l.width,
                }),
                from,
                to,
            })
        })
        .collect()
}

/// Measure one layout leaf: text runs through the shared breaker (beside a
/// float, into the float's free slots), everything else by its style.
pub(crate) fn measure_node(
    fonts: &super::FontBook,
    inputs: diting_taffy::tree::LayoutInput,
    id: diting_taffy::tree::NodeId,
    ctx: Option<&mut super::text_run::TextLeaf>,
    style: &diting_taffy::Style,
    block: Option<&mut diting_taffy::BlockContext<'_>>,
) -> diting_taffy::tree::LayoutOutput {
    match ctx {
        Some(super::text_run::TextLeaf::Run {
            text,
            font_size,
            bold,
            line_height,
            baseline_shift,
            mono,
            word_spacing,
            ws,
            align,
            tokens,
            small_caps,
            han,
            line_clamp,
            atomic,
            ..
        }) => {
            let pad = if *baseline_shift == 0.0 {
                0.0
            } else {
                let descent = if *baseline_shift > 0.0 {
                    super::text_run::leaf_descent(fonts, *font_size, *bold)
                } else {
                    0.0
                };
                super::text_run::shift_pad(*baseline_shift, descent)
            };
            if tokens.borrow().is_none() {
                let built = text::cached_shaped_run(
                    text,
                    *font_size,
                    *bold,
                    fonts,
                    *mono,
                    *word_spacing,
                    *ws,
                    *small_caps,
                    *han,
                );
                *tokens.borrow_mut() = Some(built);
            }
            let guard = tokens.borrow();
            let shaped = guard.as_deref().expect("populated above");
            if let Some(b) = block.as_deref()
                && let Some(out) = measure(
                    id,
                    shaped.as_tokens(),
                    *line_height,
                    pad,
                    &inputs,
                    *ws,
                    *align,
                    *line_clamp,
                    *atomic,
                    b,
                )
            {
                return out;
            }
            text::measure_text_leaf_shaped(shaped, *line_height, pad, &inputs, *ws, *line_clamp)
        }
        // Word leaves keep their style-driven sizing.
        _ => diting_taffy::compute_leaf_layout(
            inputs,
            style,
            crate::style_map::resolve_track_expr,
            |_, _| diting_taffy::geometry::Size::ZERO,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PaintItem;
    use crate::diting_fonts::font_book;
    use crate::layout_collect::layout_collect;
    use crate::layout_solve::layout_solve;
    use diting_dom::tree_sink::parse_html;

    #[test]
    fn arm_slots_restores_previous_tls_state_on_drop() {
        let id_a = NodeId::from(101u64);
        let id_b = NodeId::from(202u64);
        let slot_a = Slot {
            x: 120.0,
            y: 0.0,
            width: 280.0,
        };
        let slot_b = Slot {
            x: 40.0,
            y: 0.0,
            width: 360.0,
        };

        let mut map_a = HashMap::new();
        map_a.insert(id_a, vec![slot_a]);
        let map_a: FloatLineMap = Rc::new(map_a);

        let mut map_b = HashMap::new();
        map_b.insert(id_b, vec![slot_b]);
        let map_b: FloatLineMap = Rc::new(map_b);

        assert!(slots_of(id_a).is_none());
        assert!(slots_of(id_b).is_none());

        {
            let _guard_a = arm_slots(&map_a);
            assert_eq!(slots_of(id_a), Some(vec![slot_a]));
            assert!(slots_of(id_b).is_none());
            {
                let _guard_b = arm_slots(&map_b);
                assert!(slots_of(id_a).is_none());
                assert_eq!(slots_of(id_b), Some(vec![slot_b]));
            }
            // Inner guard drop restores outer armed map.
            assert_eq!(slots_of(id_a), Some(vec![slot_a]));
            assert!(slots_of(id_b).is_none());
        }
        // Outer guard drop restores TLS ACTIVE back to None.
        assert!(slots_of(id_a).is_none());
        assert!(slots_of(id_b).is_none());

        // take_slots drains build-time SLOTS cleanly.
        reset();
        SLOTS.with(|s| s.borrow_mut().insert(id_a, vec![slot_a]));
        let taken = take_slots();
        assert_eq!(taken.get(&id_a), Some(&vec![slot_a]));
        assert!(take_slots().is_empty());
    }

    #[test]
    fn interleaved_layout_solves_keep_independent_float_lines() {
        let html_a = concat!(
            r#"<html><body style="margin:0"><div style="width:400px">"#,
            r#"<div style="float:left;width:120px;height:80px"></div>"#,
            r#"<p style="margin:0">alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu</p>"#,
            r#"</div></body></html>"#,
        );
        let html_b = concat!(
            r#"<html><body style="margin:0"><div style="width:400px">"#,
            r#"<div style="float:left;width:40px;height:80px"></div>"#,
            r#"<p style="margin:0">one two three four five six seven eight nine ten eleven twelve</p>"#,
            r#"</div></body></html>"#,
        );

        let tree_a = parse_html(html_a);
        let tree_b = parse_html(html_b);
        let styles_a = crate::compute_styles(&tree_a, &[], (400.0, 300.0));
        let styles_b = crate::compute_styles(&tree_b, &[], (400.0, 300.0));
        let fonts = font_book();

        // Interleave solves on the same thread before collecting either session.
        let solved_a = layout_solve(&tree_a, &styles_a, &fonts, 400.0, 300.0, None, None);
        let solved_b = layout_solve(&tree_b, &styles_b, &fonts, 400.0, 300.0, None, None);
        assert!(
            !solved_a.float_lines.is_empty(),
            "session A must record float line slots"
        );
        assert!(
            !solved_b.float_lines.is_empty(),
            "session B must record float line slots"
        );

        let first_text_x = |items: &[PaintItem]| -> f32 {
            items
                .iter()
                .find_map(|it| match it {
                    PaintItem::Text { x, .. } => Some(*x),
                    _ => None,
                })
                .expect("at least one painted text item")
        };

        // Session A collects AFTER Session B's solve — must still paint at x ≈ 120.
        let (_, items_a1, _, _, _, _) =
            layout_collect(&tree_a, &styles_a, &fonts, &solved_a, 400.0);
        let xa1 = first_text_x(&items_a1);
        assert!(
            (xa1 - 120.0).abs() < 1.0,
            "session A text must sit beside its 120px float even after session B solved; got x={xa1}"
        );

        // Session B paints at x ≈ 40.
        let (_, items_b, _, _, _, _) = layout_collect(&tree_b, &styles_b, &fonts, &solved_b, 400.0);
        let xb = first_text_x(&items_b);
        assert!(
            (xb - 40.0).abs() < 1.0,
            "session B text must sit beside its 40px float; got x={xb}"
        );

        // Re-collecting Session A after Session B collected still sees Session A's float slots.
        let (_, items_a2, _, _, _, _) =
            layout_collect(&tree_a, &styles_a, &fonts, &solved_a, 400.0);
        let xa2 = first_text_x(&items_a2);
        assert!(
            (xa2 - 120.0).abs() < 1.0,
            "re-collecting session A must preserve its 120px float slots; got x={xa2}"
        );

        // TLS ACTIVE is disarmed after layout_collect returns.
        assert!(ACTIVE.with(|a| a.borrow().is_none()));
    }
}
