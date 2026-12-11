//! Classic scrollbar paint: the track, arrow buttons, thumb and corner of a
//! scroll container, as plain [`PaintItem::Bg`] fills in page space.
//!
//! Geometry comes from the layout verdict ([`UsedScrollbar`]) plus the live
//! scroll offset, so a band painter regenerates these per paint instead of
//! baking a thumb position into the cached item list.

use diting_css::{Color, UsedScrollbar};

use crate::paint_items::PaintItem;
use crate::Rect;

/// Chromium's default (non-`scrollbar-color`) classic look.
const DEFAULT_TRACK: [u8; 4] = [252, 252, 252, 255];
const DEFAULT_THUMB: [u8; 4] = [139, 139, 139, 255];
const DEFAULT_ARROW: [u8; 4] = [139, 139, 139, 255];

/// Everything needed to paint one scroll container's bars.
#[derive(Debug, Clone)]
pub struct ScrollbarGeom {
    /// The container's border box in page space.
    pub rect: Rect,
    /// Border widths (top, right, bottom, left).
    pub border: [f32; 4],
    pub used: UsedScrollbar,
    /// `scrollWidth` / `scrollHeight`.
    pub scroll: [f32; 2],
    /// Live scroll offset (`scrollLeft`, `scrollTop`); rtl `scrollLeft` is
    /// non-positive.
    pub offset: [f32; 2],
    /// `scrollbar-color`: (thumb, track).
    pub colors: Option<(Color, Color)>,
    pub rtl: bool,
}

fn rgba(c: Color) -> [u8; 4] {
    [c.0, c.1, c.2, c.3]
}

fn fill(out: &mut Vec<PaintItem>, x: f32, y: f32, w: f32, h: f32, color: [u8; 4]) {
    if w > 0.0 && h > 0.0 {
        out.push(PaintItem::Bg {
            rect: Rect {
                x,
                y,
                width: w,
                height: h,
            },
            color,
            radius: 0.0,
        });
    }
}

/// Thumb length and offset along a track of `track` px for a viewport of
/// `client` over `content`, scrolled by `off` (0..=content-client).
fn thumb(track: f32, client: f32, content: f32, off: f32, min_len: f32) -> (f32, f32) {
    if track <= 0.0 {
        return (0.0, 0.0);
    }
    let range = (content - client).max(0.0);
    let len = if content > 0.0 {
        (track * client / content).round()
    } else {
        track
    };
    let len = len.max(min_len).min(track);
    let pos = if range > 0.0 {
        ((track - len) * (off / range).clamp(0.0, 1.0)).round()
    } else {
        0.0
    };
    (len, pos)
}

/// A 4-row triangle glyph centred in a `t`×`t` button at (`bx`,`by`),
/// pointing `dir` (0 up, 1 down, 2 left, 3 right).
fn arrow(out: &mut Vec<PaintItem>, bx: f32, by: f32, t: f32, dir: u8, color: [u8; 4]) {
    let c = (t / 2.0).floor();
    for k in 0..4 {
        let half = k as f32;
        let span = 1.0 + 2.0 * half;
        // Position of row `k` measured from the near edge for an up/left
        // arrow, mirrored across the button for down/right.
        let near = c - 2.0 + half;
        let far = t - 1.0 - near;
        let (x, y, w, h) = match dir {
            0 => (bx + c - half, by + near, span, 1.0),
            1 => (bx + c - half, by + far, span, 1.0),
            2 => (bx + near, by + c - half, 1.0, span),
            _ => (bx + far, by + c - half, 1.0, span),
        };
        fill(out, x, y, w, h, color);
    }
}

/// The paint items for one container's bars (empty when none are present).
pub fn scrollbar_items(g: &ScrollbarGeom) -> Vec<PaintItem> {
    let mut out = Vec::new();
    let u = g.used;
    if !(u.vertical || u.horizontal) || u.thickness <= 0.0 {
        return out;
    }
    let t = u.thickness;
    let [bt, br, bb, bl] = g.border;
    let (thumb_c, track_c, arrow_c) = match g.colors {
        Some((th, tr)) => (rgba(th), rgba(tr), rgba(th)),
        None => (DEFAULT_THUMB, DEFAULT_TRACK, DEFAULT_ARROW),
    };
    let x0 = g.rect.x + bl + u.left;
    let y0 = g.rect.y + bt + u.top;
    let cw = (g.rect.width - bl - br - u.left - u.right).max(0.0);
    let ch = (g.rect.height - bt - bb - u.top - u.bottom).max(0.0);
    // Vertical bar: the left reservation under rtl, else the right one.
    let vx = if g.rtl {
        g.rect.x + bl
    } else {
        g.rect.x + g.rect.width - br - u.right
    };
    let hy = g.rect.y + g.rect.height - bb - u.bottom;
    if u.vertical {
        fill(&mut out, vx, y0, t, ch, track_c);
        let buttons = ch >= 2.0 * t;
        let (ty, tl) = if buttons {
            arrow(&mut out, vx, y0, t, 0, arrow_c);
            arrow(&mut out, vx, y0 + ch - t, t, 1, arrow_c);
            (y0 + t, ch - 2.0 * t)
        } else {
            (y0, ch)
        };
        let (len, pos) = thumb(tl, ch, g.scroll[1], g.offset[1], t);
        fill(&mut out, vx, ty + pos, t, len, thumb_c);
    }
    if u.horizontal {
        fill(&mut out, x0, hy, cw, t, track_c);
        let buttons = cw >= 2.0 * t;
        let (tx, tl) = if buttons {
            arrow(&mut out, x0, hy, t, 2, arrow_c);
            arrow(&mut out, x0 + cw - t, hy, t, 3, arrow_c);
            (x0 + t, cw - 2.0 * t)
        } else {
            (x0, cw)
        };
        let off = if g.rtl {
            (g.scroll[0] - cw + g.offset[0]).max(0.0)
        } else {
            g.offset[0]
        };
        let (len, pos) = thumb(tl, cw, g.scroll[0], off, t);
        fill(&mut out, tx + pos, hy, len, t, thumb_c);
    }
    if u.vertical && u.horizontal {
        fill(&mut out, vx, hy, t, t, track_c);
    }
    out
}
