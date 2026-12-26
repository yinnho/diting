//! The RGBA paint target and the primitives that write into it.
//!
//! `execute` still drives these methods. This module names the geometry
//! and the blur helper it calls.

use super::band::box_blur_alpha;
use super::geom::{
    border_ring_contains, clamp_radii, gradient_stop_color, mapped_bounds, mat_apply, mat_inv,
    mat_mul, rounded_contains, sd_rounded_box, shadow_corner_radius,
};
use super::scanline::{BoxShadowParams, fill_row_span, rounded_ellipse_row_span};
use super::tile_cache;
use crate::Rect;
use crate::text::TextRaster;

/// A straight-alpha RGBA8 image, row-major — our paint target.
#[derive(Debug)]
pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
    /// Logical vertical row window `[row_offset..row_end)` backed by `data`.
    /// Normal canvases always have `row_offset == 0 && row_end == height`;
    /// horizontal stripe workers in `parallel.rs` back only their own stripe
    /// while preserving full logical `height` so clip stacks and rounding match
    /// serial execution bit-for-bit.
    pub(super) row_offset: usize,
    pub(super) row_end: usize,
    /// Active clip stack — exclusive right/bottom, in canvas px. A plain
    /// rect clips by bounds; a rounded entry (batch 7d) additionally cuts
    /// its corner zones with per-corner elliptical radii, so overflow
    /// content inside a `border-radius` + non-visible overflow box follows
    /// the curve like upstream's padding_box_path BezPath clip. An empty
    /// intersection is the degenerate (0,0,0,0): it clips everything.
    pub(super) clip: Vec<ClipShape>,
    /// Open transform-bracket stack (affine batch): entries are TOTAL
    /// local→canvas maps in the same CSS matrix order PaintItem::SetXf
    /// carries, composed at push time — an inner bracket multiplies onto
    /// the current top, an empty stack is the identity. Diagonal transforms
    /// never open a bracket (their geometry pre-bakes at collect time), so
    /// untouched pages keep the exact pre-batch path.
    pub(super) xf_stack: Vec<[f64; 6]>,
}

/// One clip stack entry: an axis-aligned rect, optionally with per-corner
/// radii (CSS order TL TR BR BL) resolved to px.
#[derive(Clone, Copy, Debug)]
pub(super) enum ClipShape {
    Rect(i64, i64, i64, i64),
    Rounded {
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
        radii: [(f32, f32); 4],
    },
    /// A clip whose LOCAL rect maps through an open transform bracket
    /// (affine batch): `inv` is the inverse of the canvas-space total map,
    /// `(x, y, w, h)` + `radii` the local rounded rect, and `(bx0..by1)`
    /// the canvas-space bounds (mapped bbox ∩ prior clips) that
    /// [`Canvas::allowed`] intersects on. A pixel passes when its inverse
    /// image falls inside the local rounded rect — so a rotated
    /// overflow:hidden window cuts child ink along the rotation.
    Affine {
        inv: [f64; 6],
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        radii: [(f32, f32); 4],
        bx0: i64,
        by0: i64,
        bx1: i64,
        by1: i64,
    },
}

impl ClipShape {
    fn bounds(&self) -> (i64, i64, i64, i64) {
        match *self {
            ClipShape::Rect(x0, y0, x1, y1) | ClipShape::Rounded { x0, y0, x1, y1, .. } => {
                (x0, y0, x1, y1)
            }
            ClipShape::Affine {
                bx0, by0, bx1, by1, ..
            } => (bx0, by0, bx1, by1),
        }
    }

    /// Whether pixel center `(cx, cy)` passes this clip shape.
    pub(super) fn accepts(&self, cx: f64, cy: f64) -> bool {
        match *self {
            ClipShape::Rect(x0, y0, x1, y1) => {
                cx >= x0 as f64 && cx < x1 as f64 && cy >= y0 as f64 && cy < y1 as f64
            }
            ClipShape::Affine {
                inv,
                x,
                y,
                w,
                h,
                radii,
                ..
            } => {
                let (lx, ly) = mat_apply(inv, cx, cy);
                rounded_contains(x, y, w, h, radii, lx, ly)
            }
            ClipShape::Rounded {
                x0,
                y0,
                x1,
                y1,
                radii,
            } => {
                if !(cx >= x0 as f64 && cx < x1 as f64 && cy >= y0 as f64 && cy < y1 as f64) {
                    return false;
                }
                let clamp = |r: (f32, f32), w: i64, h: i64| clamp_radii(r, w as f32, h as f32);
                let rw = x1.saturating_sub(x0);
                let rh = y1.saturating_sub(y0);
                let (rx0, ry0) = clamp(radii[0], rw, rh);
                let (rx1, ry1) = clamp(radii[1], rw, rh);
                let (rx2, ry2) = clamp(radii[2], rw, rh);
                let (rx3, ry3) = clamp(radii[3], rw, rh);
                let centers = [
                    (x0 as f64 + rx0 as f64, y0 as f64 + ry0 as f64),
                    (x1 as f64 - rx1 as f64, y0 as f64 + ry1 as f64),
                    (x1 as f64 - rx2 as f64, y1 as f64 - ry2 as f64),
                    (x0 as f64 + rx3 as f64, y1 as f64 - ry3 as f64),
                ];
                let zone = if cx < centers[0].0 && cy < centers[0].1 {
                    Some(0usize)
                } else if cx > centers[1].0 && cy < centers[1].1 {
                    Some(1)
                } else if cx > centers[2].0 && cy > centers[2].1 {
                    Some(2)
                } else if cx < centers[3].0 && cy > centers[3].1 {
                    Some(3)
                } else {
                    None
                };
                match zone {
                    None => true,
                    Some(i) => {
                        let rxs = [rx0, rx1, rx2, rx3];
                        let rys = [ry0, ry1, ry2, ry3];
                        if rxs[i] <= 0.0 || rys[i] <= 0.0 {
                            true
                        } else {
                            let dx = (cx - centers[i].0) / f64::from(rxs[i]);
                            let dy = (cy - centers[i].1) / f64::from(rys[i]);
                            dx * dx + dy * dy <= 1.0
                        }
                    }
                }
            }
        }
    }

    /// Exact horizontal pixel span `[lx, rx)` accepted on row `ty`,
    /// intersected with `[x0, x1)`. Returns `None` for `ClipShape::Affine`
    /// (which falls back to per-pixel `accepts`).
    pub(super) fn row_span(&self, ty: i64, x0: i64, x1: i64) -> Option<(i64, i64)> {
        match *self {
            ClipShape::Rect(cx0, cy0, cx1, cy1) => {
                if ty < cy0 || ty >= cy1 {
                    Some((0, 0))
                } else {
                    let lx = x0.max(cx0);
                    let rx = x1.min(cx1);
                    Some(if lx < rx { (lx, rx) } else { (0, 0) })
                }
            }
            ClipShape::Rounded {
                x0: cx0,
                y0: cy0,
                x1: cx1,
                y1: cy1,
                radii,
            } => rounded_ellipse_row_span(cx0, cy0, cx1, cy1, radii, ty, x0, x1),
            ClipShape::Affine { .. } => None,
        }
    }
}

/// Largest canvas surface allocated, in pixels (1 GiB of RGBA8). A request
/// past it (or whose area overflows) yields an empty 0×0 canvas — every
/// primitive then clips to nothing — instead of aborting on allocation.
pub const MAX_CANVAS_PX: usize = 1 << 28;

/// `true` when a `w × h` surface fits [`MAX_CANVAS_PX`].
pub fn canvas_fits_budget(width: usize, height: usize) -> bool {
    width
        .checked_mul(height)
        .is_some_and(|px| px <= MAX_CANVAS_PX)
}

impl Canvas {
    /// Clamp requested dimensions to the allocation budget (0×0 when over).
    fn budgeted(width: usize, height: usize) -> (usize, usize) {
        if canvas_fits_budget(width, height) {
            (width, height)
        } else {
            (0, 0)
        }
    }

    /// A canvas pre-filled with an opaque color (the page background stand-in
    /// — this slice models no html/body propagation yet).
    pub fn new_filled(width: usize, height: usize, color: [u8; 4]) -> Self {
        Self::new_filled_reusing(Vec::new(), width, height, color)
    }

    /// Build a filled canvas reusing an existing `Vec<u8>` buffer when
    /// possible, avoiding musl `mmap`/`munmap` churn across animation frames.
    pub fn new_filled_reusing(
        mut buf: Vec<u8>,
        width: usize,
        height: usize,
        color: [u8; 4],
    ) -> Self {
        let (width, height) = Self::budgeted(width, height);
        let len = width * height * 4;
        if color[0] == color[1] && color[1] == color[2] && color[2] == color[3] {
            if buf.len() == len {
                buf.fill(color[0]);
            } else {
                buf.clear();
                buf.resize(len, color[0]);
            }
        } else {
            if buf.len() != len {
                buf.resize(len, 0);
            }
            for px in buf.as_chunks_mut::<4>().0 {
                *px = color;
            }
        }
        Self {
            width,
            height,
            data: buf,
            row_offset: 0,
            row_end: height,
            clip: Vec::new(),
            xf_stack: Vec::new(),
        }
    }

    /// A fully transparent canvas — the LOCAL scratch surface an affine
    /// bracket rasterizes a subtree tile into before blitting it through
    /// the transform (text/svg/replaced ink keeps its own rasterizer, which
    /// only knows how to write axis-aligned integer pixels).
    pub fn new_transparent(width: usize, height: usize) -> Self {
        let (width, height) = Self::budgeted(width, height);
        Self {
            width,
            height,
            data: vec![0u8; width * height * 4],
            row_offset: 0,
            row_end: height,
            clip: Vec::new(),
            xf_stack: Vec::new(),
        }
    }

    /// Construct a horizontal stripe view backed by `data` for logical rows
    /// `[row_offset..row_end)` of a `width × height` canvas.
    pub(super) fn new_stripe(
        width: usize,
        height: usize,
        row_offset: usize,
        row_end: usize,
        data: Vec<u8>,
        clip: Vec<ClipShape>,
        xf_stack: Vec<[f64; 6]>,
    ) -> Self {
        Self {
            width,
            height,
            data,
            row_offset,
            row_end,
            clip,
            xf_stack,
        }
    }

    /// Logical vertical row range `[y0, y1)` backed by `self.data`.
    #[inline]
    pub(crate) fn visible_y_range(&self) -> (i64, i64) {
        (self.row_offset as i64, self.row_end as i64)
    }

    /// Byte offset into `self.data` for logical row `gy` (`row_offset <= gy < row_end`).
    #[inline]
    pub(super) fn row_byte_offset(&self, gy: i64) -> usize {
        (gy as usize - self.row_offset) * self.width * 4
    }

    /// Rows [y0, y1) × cols [x0, x1) the next primitive may touch: the
    /// canvas bounds intersected with the BOUNDS of every active clip
    /// (rounded clips additionally cut pixels per-shape at draw time via
    /// [`Canvas::clip_accepts`]).
    pub(super) fn allowed(&self) -> (i64, i64, i64, i64) {
        let mut r = (0, 0, self.width as i64, self.height as i64);
        for c in &self.clip {
            let b = c.bounds();
            r = (r.0.max(b.0), r.1.max(b.1), r.2.min(b.2), r.3.min(b.3));
        }
        if r.2 < r.0 || r.3 < r.1 {
            (0, 0, 0, 0)
        } else {
            r
        }
    }

    /// Pixel-write bounds: [`Self::allowed`] intersected with this canvas's
    /// backed row window `[row_offset..row_end)`.
    #[inline]
    pub(super) fn pixel_allowed(&self) -> (i64, i64, i64, i64) {
        let (x0, y0, x1, y1) = self.allowed();
        let py0 = y0.max(self.row_offset as i64);
        let py1 = y1.min(self.row_end as i64);
        if x1 <= x0 || py1 <= py0 {
            (0, 0, 0, 0)
        } else {
            (x0, py0, x1, py1)
        }
    }

    /// Whether pixel center `(cx, cy)` passes every active clip.
    pub(super) fn clip_accepts(&self, cx: f64, cy: f64) -> bool {
        self.clip.iter().all(|c| c.accepts(cx, cy))
    }

    /// Exact horizontal span `[lx, rx)` accepted by all active clips on row
    /// `ty`, intersected with `[x0, x1)`. Returns `None` if an `Affine` clip
    /// is active.
    pub(super) fn row_clip_span(&self, ty: i64, x0: i64, x1: i64) -> Option<(i64, i64)> {
        let mut lx = x0;
        let mut rx = x1;
        for c in &self.clip {
            let (clx, crx) = c.row_span(ty, lx, rx)?;
            lx = clx;
            rx = crx;
            if lx >= rx {
                return Some((0, 0));
            }
        }
        Some((lx, rx))
    }

    /// Pop the innermost clip.
    pub(crate) fn pop_clip(&mut self) {
        self.clip.pop();
    }

    /// Push a clip rect (intersected with the current one).
    pub(crate) fn push_clip(&mut self, x0: i64, y0: i64, x1: i64, y1: i64) {
        let (cx0, cy0, cx1, cy1) = self.allowed();
        let r = (cx0.max(x0), cy0.max(y0), cx1.min(x1), cy1.min(y1));
        self.clip.push(if r.2 < r.0 || r.3 < r.1 {
            ClipShape::Rect(0, 0, 0, 0)
        } else {
            ClipShape::Rect(r.0, r.1, r.2, r.3)
        });
    }

    /// Push a rounded clip: bounds intersect like a rect; the per-corner
    /// radii cut the corner zones at draw time (batch 7d).
    pub(super) fn push_rounded_clip(
        &mut self,
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
        radii: [(f32, f32); 4],
    ) {
        let (cx0, cy0, cx1, cy1) = self.allowed();
        let r = (cx0.max(x0), cy0.max(y0), cx1.min(x1), cy1.min(y1));
        self.clip.push(if r.2 < r.0 || r.3 < r.1 {
            ClipShape::Rect(0, 0, 0, 0)
        } else {
            ClipShape::Rounded {
                x0: r.0,
                y0: r.1,
                x1: r.2,
                y1: r.3,
                radii,
            }
        });
    }

    // --- affine bracket (rotate/skew/matrix paint) ---

    /// The current total local→canvas map, or None while no bracket is
    /// open (the identity — callers route to the axis-aligned primitives).
    pub(crate) fn xf(&self) -> Option<[f64; 6]> {
        self.xf_stack.last().copied()
    }

    /// Open a transform bracket: the incoming map composes ONTO the current
    /// top (an empty stack is the identity), so nested brackets multiply —
    /// exactly the collect walk's child_xf chain.
    pub(crate) fn push_xf(&mut self, m: [f64; 6]) {
        let top = match self.xf() {
            Some(t) => mat_mul(t, m),
            None => m,
        };
        self.xf_stack.push(top);
    }

    /// Close the innermost transform bracket.
    pub(crate) fn pop_xf(&mut self) {
        self.xf_stack.pop();
    }

    /// Canvas-space bbox of a LOCAL rect through the current bracket
    /// (identity when none is open) — the affine items' band prefilter.
    pub(super) fn mapped_xf_bounds(&self, x: f64, y: f64, w: f64, h: f64) -> (i64, i64, i64, i64) {
        match self.xf() {
            Some(m) => mapped_bounds(m, x, y, w, h),
            None => (
                x.floor() as i64,
                y.floor() as i64,
                (x + w).ceil() as i64,
                (y + h).ceil() as i64,
            ),
        }
    }

    /// Push a clip whose LOCAL rect maps through the current bracket: the
    /// stack entry stores the inverse map plus the local rounded rect, and
    /// its bounds are the mapped bbox intersected with the prior clips. A
    /// singular map (degenerate scale) clips everything.
    pub(super) fn push_clip_affine(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        radii: [(f32, f32); 4],
    ) {
        let Some(m) = self.xf() else { return };
        let (bx0, by0, bx1, by1) = mapped_bounds(m, x, y, w, h);
        let (cx0, cy0, cx1, cy1) = self.allowed();
        let r = (bx0.max(cx0), by0.max(cy0), bx1.min(cx1), by1.min(cy1));
        match (r.2 > r.0 && r.3 > r.1, mat_inv(m)) {
            (true, Some(inv)) => self.clip.push(ClipShape::Affine {
                inv,
                x,
                y,
                w,
                h,
                radii,
                bx0: r.0,
                by0: r.1,
                bx1: r.2,
                by1: r.3,
            }),
            _ => self.clip.push(ClipShape::Rect(0, 0, 0, 0)),
        }
    }

    fn fill_affine_pixels(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        mut sample: impl FnMut(f64, f64) -> Option<[u8; 4]>,
    ) {
        let Some(m) = self.xf() else { return };
        let Some(inv) = mat_inv(m) else { return };
        let (bx0, by0, bx1, by1) = mapped_bounds(m, x, y, w, h);
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        for gy in by0.max(ay0).max(0)..by1.min(ay1).min(self.height as i64) {
            let base = self.row_byte_offset(gy);
            for gx in bx0.max(ax0).max(0)..bx1.min(ax1).min(self.width as i64) {
                let (cx, cy) = (gx as f64 + 0.5, gy as f64 + 0.5);
                let (lx, ly) = mat_apply(inv, cx, cy);
                let Some(color) = sample(lx, ly) else {
                    continue;
                };
                if !self.clip_accepts(cx, cy) {
                    continue;
                }
                let i = base + gx as usize * 4;
                over(&mut self.data[i..i + 4], color);
            }
        }
    }

    /// Source-over fill of a rounded LOCAL rect through the current
    /// bracket: each canvas pixel in the mapped bbox inverse-maps into
    /// local space and takes the same zone/ellipse corner test the
    /// axis-aligned fills use — hard edges, the batch-6b/7c posture
    /// (no antialiased arcs). Integer multiples of 90° are pixel-exact.
    pub(super) fn fill_shape_affine(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        radii: [(f32, f32); 4],
        color: [u8; 4],
    ) {
        self.fill_affine_pixels(x, y, w, h, |lx, ly| {
            rounded_contains(x, y, w, h, radii, lx, ly).then_some(color)
        });
    }

    /// Gradient fill through the current bracket: stop positions project in
    /// LOCAL space (the gradient rides the element's box through the
    /// rotation), colors sample per inverse-mapped pixel center, and the
    /// shape clips by the same local rounded test a solid fill uses.
    #[allow(clippy::too_many_arguments)] // paint plumbing — see run_tokens
    pub(super) fn fill_gradient_affine(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        stops: &[(f32, [u8; 4])],
        css_deg: f32,
        radii: [(f32, f32); 4],
    ) {
        if w <= 0.0 || h <= 0.0 || stops.len() < 2 {
            return;
        }
        let rad = css_deg.to_radians() as f64;
        let (dux, duy) = (rad.sin(), -rad.cos());
        let len = (w * dux.abs() + h * duy.abs()).max(1.0);
        let (ccx, ccy) = (x + w / 2.0, y + h / 2.0);
        self.fill_affine_pixels(x, y, w, h, |lx, ly| {
            if !rounded_contains(x, y, w, h, radii, lx, ly) {
                return None;
            }
            let t = (((lx - ccx) * dux + (ly - ccy) * duy) / len + 0.5).clamp(0.0, 1.0) as f32;
            Some(gradient_stop_color(stops, t))
        });
    }

    /// Border through the current bracket: pixels inside the outer local
    /// rounded box and NOT inside the widths-inset inner rounded box — the
    /// rotated twin of the axis-aligned ring paint (affine residuals batch;
    /// radii ride the bracket like every other rounded shape).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn border_affine(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        widths: [f32; 4],
        radii: [(f32, f32); 4],
        color: [u8; 4],
    ) {
        self.fill_affine_pixels(x, y, w, h, |lx, ly| {
            border_ring_contains(x, y, w, h, widths, radii, lx, ly).then_some(color)
        });
    }

    /// Axis-aligned rounded border ring: the same outer-minus-inner test
    /// [`border_affine`](Self::border_affine) inverse-maps for, evaluated
    /// directly on canvas pixel centers. Only reached with nonzero radii —
    /// square borders keep the four-band fast path (bit-for-bit the
    /// historical paint).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_border_ring(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        widths: [f32; 4],
        radii: [(f32, f32); 4],
        color: [u8; 4],
    ) {
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        for gy in y.max(ay0).max(0)..y.saturating_add(h).min(ay1).min(self.height as i64) {
            let base = self.row_byte_offset(gy);
            for gx in x.max(ax0).max(0)..x.saturating_add(w).min(ax1).min(self.width as i64) {
                let (cx, cy) = (gx as f64 + 0.5, gy as f64 + 0.5);
                if !border_ring_contains(
                    x as f64, y as f64, w as f64, h as f64, widths, radii, cx, cy,
                ) {
                    continue;
                }
                if !self.clip_accepts(cx, cy) {
                    continue;
                }
                let i = base + gx as usize * 4;
                over(&mut self.data[i..i + 4], color);
            }
        }
    }

    /// Open a canvas-coordinate bracket ([`PaintItem::SetXfCanvas`]): the
    /// map REPLACES the current top instead of composing onto it, so items
    /// until the matching ClearXf paint in canvas space (the band shift in
    /// a viewport-band paint, the identity in full-page execute), cancelling
    /// any enclosing transform bracket.
    pub(crate) fn push_xf_canvas(&mut self, m: [f64; 6]) {
        self.xf_stack.push(m);
    }

    /// Nearest-neighbor image blit through the current bracket: the
    /// element's LOCAL paint rect maps through the map; each canvas pixel
    /// in the mapped bbox inverse-maps to a local point, which scales into
    /// source texel space exactly like the axis-aligned `blit_image`
    /// (destination-pixel-center sampling).
    pub(super) fn blit_image_affine(
        &mut self,
        image: &crate::image::DecodedImage,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        alpha: f32,
    ) {
        if !x.is_finite()
            || !y.is_finite()
            || !w.is_finite()
            || !h.is_finite()
            || w <= 0.0
            || h <= 0.0
            || image.width == 0
            || image.height == 0
        {
            return;
        }
        let Some(m) = self.xf() else { return };
        let Some(inv) = mat_inv(m) else { return };
        let src = &image.rgba;
        let (sw, sh) = (image.width as f64, image.height as f64);
        let (bx0, by0, bx1, by1) = mapped_bounds(m, x, y, w, h);
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        for gy in by0.max(ay0).max(0)..by1.min(ay1).min(self.height as i64) {
            let base = self.row_byte_offset(gy);
            for gx in bx0.max(ax0).max(0)..bx1.min(ax1).min(self.width as i64) {
                let (cx, cy) = (gx as f64 + 0.5, gy as f64 + 0.5);
                let (lx, ly) = mat_apply(inv, cx, cy);
                if !(lx >= x && lx < x + w && ly >= y && ly < y + h) {
                    continue;
                }
                if !self.clip_accepts(cx, cy) {
                    continue;
                }
                let sx = (((lx - x) * sw / w) as i64).clamp(0, image.width as i64 - 1);
                let sy = (((ly - y) * sh / h) as i64).clamp(0, image.height as i64 - 1);
                let i = ((sy as usize * image.width as usize) + sx as usize) * 4;
                let a = if alpha >= 1.0 {
                    src[i + 3]
                } else {
                    (src[i + 3] as f32 * alpha).round() as u8
                };
                let src_px = [src[i], src[i + 1], src[i + 2], a];
                let d = base + gx as usize * 4;
                over(&mut self.data[d..d + 4], src_px);
            }
        }
    }

    /// Blit a straight-alpha RGBA tile rasterized in LOCAL coordinates
    /// through the current bracket: tile pixel (0, 0) lands at local point
    /// `(ox, oy)`. Nearest sampling; transparent pixels skip — the affine
    /// twin of `blit_text`.
    pub(super) fn blit_rgba_affine(&mut self, src: &[u8], sw: usize, sh: usize, ox: f64, oy: f64) {
        let Some(need) = sw.checked_mul(sh).and_then(|n| n.checked_mul(4)) else {
            return;
        };
        if sw == 0 || sh == 0 || src.len() < need || !ox.is_finite() || !oy.is_finite() {
            return;
        }
        let Some(m) = self.xf() else { return };
        let Some(inv) = mat_inv(m) else { return };
        let (bx0, by0, bx1, by1) = mapped_bounds(m, ox, oy, sw as f64, sh as f64);
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        for gy in by0.max(ay0).max(0)..by1.min(ay1).min(self.height as i64) {
            let base = self.row_byte_offset(gy);
            for gx in bx0.max(ax0).max(0)..bx1.min(ax1).min(self.width as i64) {
                let (cx, cy) = (gx as f64 + 0.5, gy as f64 + 0.5);
                let (lx, ly) = mat_apply(inv, cx, cy);
                let (tx, ty) = ((lx - ox) as i64, (ly - oy) as i64);
                if tx < 0 || ty < 0 || tx >= sw as i64 || ty >= sh as i64 {
                    continue;
                }
                if !self.clip_accepts(cx, cy) {
                    continue;
                }
                let i = (ty as usize * sw + tx as usize) * 4;
                let a = src[i + 3];
                if a == 0 {
                    continue;
                }
                let src_px = [src[i], src[i + 1], src[i + 2], a];
                let d = base + gx as usize * 4;
                over(&mut self.data[d..d + 4], src_px);
            }
        }
    }

    #[inline]
    pub(super) fn has_non_rect_clip(&self) -> bool {
        self.clip.iter().any(|c| !matches!(c, ClipShape::Rect(..)))
    }

    #[inline]
    pub(crate) fn has_affine_clip(&self) -> bool {
        self.clip
            .iter()
            .any(|c| matches!(c, ClipShape::Affine { .. }))
    }

    /// Source-over fill of an axis-aligned integer rect, clipped to the
    /// canvas and the clip stack. Opaque colors overwrite, matching how
    /// vello_cpu paints a solid blitz background over whatever is beneath.
    pub fn fill_rect(&mut self, x: i64, y: i64, w: i64, h: i64, color: [u8; 4]) {
        if w <= 0 || h <= 0 || color[3] == 0 {
            return;
        }
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        let y0 = y.max(0).max(ay0);
        let y1 = y.saturating_add(h).min(self.height as i64).min(ay1);
        let x0 = x.max(0).max(ax0);
        let x1 = x.saturating_add(w).min(self.width as i64).min(ax1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        if !self.has_non_rect_clip() {
            let ux0 = x0 as usize;
            let ux1 = x1 as usize;
            for gy in y0..y1 {
                let base = self.row_byte_offset(gy);
                fill_row_span(&mut self.data[base + ux0 * 4..base + ux1 * 4], color);
            }
            return;
        }
        if !self.has_affine_clip() {
            for gy in y0..y1 {
                if let Some((lx, rx)) = self.row_clip_span(gy, x0, x1) {
                    if lx < rx {
                        let base = self.row_byte_offset(gy);
                        fill_row_span(
                            &mut self.data[base + lx as usize * 4..base + rx as usize * 4],
                            color,
                        );
                    }
                } else {
                    let base = self.row_byte_offset(gy);
                    for gx in x0..x1 {
                        if self.clip_accepts(gx as f64 + 0.5, gy as f64 + 0.5) {
                            let i = base + gx as usize * 4;
                            over(&mut self.data[i..i + 4], color);
                        }
                    }
                }
            }
            return;
        }
        for gy in y0..y1 {
            let base = self.row_byte_offset(gy);
            for gx in x0..x1 {
                if !self.clip_accepts(gx as f64 + 0.5, gy as f64 + 0.5) {
                    continue;
                }
                let i = base + gx as usize * 4;
                over(&mut self.data[i..i + 4], color);
            }
        }
    }

    /// Nearest-neighbor blit of an RGBA image scaled into the rect
    /// `(x, y, w, h)` (object-fit: fill), source-over per pixel, clipped to
    /// the canvas and the clip stack. 1:1 sizes are exact texel copies;
    /// scaled output is nearest-neighbor (vello samples bilinearly upstream,
    /// so scaled-image cross-checks compare bbox + sampled interior, not
    /// per-pixel). `alpha` (animation batch A) scales the source alpha —
    /// raster pixels can't fold a group opacity any other way.
    pub fn blit_image(
        &mut self,
        image: &crate::image::DecodedImage,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        alpha: f32,
    ) {
        if w <= 0
            || h <= 0
            || image.width == 0
            || image.height == 0
            || alpha.is_nan()
            || alpha <= 0.0
        {
            return;
        }
        let sw_usize = image.width as usize;
        let sh_usize = image.height as usize;
        let Some(need) = sw_usize
            .checked_mul(sh_usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return;
        };
        let src = &image.rgba;
        if src.len() < need {
            return;
        }
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        let y0 = y.max(0).max(ay0);
        let y1 = y.saturating_add(h).min(self.height as i64).min(ay1);
        let x0 = x.max(0).max(ax0);
        let x1 = x.saturating_add(w).min(self.width as i64).min(ax1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let alpha_lut: Option<[u8; 256]> =
            (alpha < 1.0).then(|| std::array::from_fn(|a| (a as f32 * alpha).round() as u8));

        if !self.has_affine_clip() {
            self.blit_image_span_path(image, x, y, w, h, x0, y0, x1, y1, &alpha_lut);
            return;
        }

        // Affine clip active: check clip per pixel, still using horizontal LUT.
        let (sw, sh) = (image.width as i64, image.height as i64);
        let ux0 = x0 as usize;
        let ux1 = x1 as usize;
        let mut sx_lut = Vec::with_capacity(ux1 - ux0);
        let sw_f = sw as f64;
        let w_f = w as f64;
        for tx in x0..x1 {
            let gx = tx - x;
            let sx = (((gx as f64 + 0.5) * sw_f / w_f) as i64).clamp(0, sw - 1) as usize;
            sx_lut.push(sx);
        }
        let sh_f = sh as f64;
        let h_f = h as f64;
        let src_stride = sw_usize * 4;
        let clip = &self.clip;
        let row_offset = self.row_offset;
        let stride = self.width * 4;
        for ty in y0..y1 {
            let gy = ty - y;
            let sy = (((gy as f64 + 0.5) * sh_f / h_f) as i64).clamp(0, sh - 1);
            let src_base = sy as usize * src_stride;
            let src_pixels = src[src_base..src_base + src_stride].as_chunks::<4>().0;
            let cy = ty as f64 + 0.5;
            let base = (ty as usize - row_offset) * stride;
            let dst_row = &mut self.data[base + ux0 * 4..base + ux1 * 4];
            for (idx, (dst, &sx)) in dst_row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(&sx_lut)
                .enumerate()
            {
                let cx = (x0 + idx as i64) as f64 + 0.5;
                if !clip.iter().all(|c| c.accepts(cx, cy)) {
                    continue;
                }
                let s = src_pixels[sx];
                let a = match &alpha_lut {
                    None => s[3],
                    Some(lut) => lut[s[3] as usize],
                };
                if a == 255 {
                    *dst = [s[0], s[1], s[2], 255];
                } else if a != 0 {
                    over(dst, [s[0], s[1], s[2], a]);
                }
            }
        }
    }

    /// Source-over fill of a rectangle with per-corner elliptical radii
    /// (batch 7c), clipped to the canvas and the clip stack.
    pub fn fill_corner_rect(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radii: [(f32, f32); 4],
        color: [u8; 4],
    ) {
        self.fill_corner_rect_fast(x, y, w, h, radii, color);
    }

    /// Source-over fill of a `linear-gradient(...)` box (gradient batch).
    #[allow(clippy::too_many_arguments)] // paint plumbing — see run_tokens
    pub fn fill_gradient(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        stops: &[(f32, [u8; 4])],
        css_deg: f32,
        radii: [(f32, f32); 4],
    ) {
        self.fill_gradient_fast(x, y, w, h, stops, css_deg, radii);
    }

    /// Source-over fill of a rounded rectangle (batch 6b), clipped to the
    /// canvas and the clip stack.
    pub fn fill_rounded_rect(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radius: f32,
        color: [u8; 4],
    ) {
        self.fill_rounded_rect_fast(x, y, w, h, radius, color);
    }

    /// backdrop-filter: blur() (blitz#901 family). Snapshot the canvas
    /// region under the box (padded by the blur's support so the kernel
    /// has input OUTSIDE the box), separable box-blur it in premultiplied
    /// RGBA, and write the result back ONLY inside the rounded border
    /// shape — the blur may sample outside the box, the output may not.
    pub(crate) fn blur_backdrop(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radii: [(f32, f32); 4],
        blur: f32,
    ) {
        if !x.is_finite()
            || !y.is_finite()
            || !w.is_finite()
            || !h.is_finite()
            || !blur.is_finite()
            || w <= 0.0
            || h <= 0.0
            || blur <= 0.0
            || self.width == 0
            || self.height == 0
        {
            return;
        }
        let blur = blur.min(super::band::MAX_SHADOW_BLUR);
        // 3-pass Kovesi / W3C feGaussianBlur iterated box-blur radii matching
        // Gaussian standard deviation σ = blur.
        let w_ideal = (4.0 * blur * blur + 1.0).sqrt();
        let mut wl = w_ideal.floor() as usize;
        if wl.is_multiple_of(2) {
            wl = wl.saturating_sub(1);
        }
        wl = wl.max(1);
        let wu = wl + 2;
        let m_ideal = (12.0 * blur * blur - 3.0 * (wl * wl) as f32 - 12.0 * wl as f32 - 9.0)
            / (-4.0 * wl as f32 - 4.0);
        let m = (m_ideal.round() as i32).clamp(0, 3) as usize;
        let rl = (wl - 1) / 2;
        let ru = (wu - 1) / 2;
        let mut pass_radii = [
            if 0 < m { rl } else { ru },
            if 1 < m { rl } else { ru },
            if 2 < m { rl } else { ru },
        ];
        if pass_radii.iter().all(|&r| r == 0) && blur >= 0.5 {
            pass_radii[0] = 1;
        }
        let pad = (blur * 3.0).ceil() as i64;
        let x0 = (x.floor() as i64).saturating_sub(pad).max(0);
        let y0 = (y.floor() as i64).saturating_sub(pad).max(0);
        let x1 = ((x + w).ceil() as i64)
            .saturating_add(pad)
            .min(self.width as i64);
        let y1 = ((y + h).ceil() as i64)
            .saturating_add(pad)
            .min(self.height as i64);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let rw = (x1 - x0) as usize;
        let rh = (y1 - y0) as usize;
        if rw
            .checked_mul(rh)
            .is_none_or(|px| px > super::band::MAX_SHADOW_SCRATCH_PX)
        {
            return;
        }
        // Deinterleave the snapshot, then premultiply RGB by A so bright
        // pixels can't bleed across transparent ones.
        let mut planes: [Vec<u8>; 4] = [
            vec![0u8; rw * rh],
            vec![0u8; rw * rh],
            vec![0u8; rw * rh],
            vec![0u8; rw * rh],
        ];
        for (row, plane_rows) in planes.iter_mut().enumerate() {
            for gy in 0..rh {
                let src = ((y0 + gy as i64) as usize * self.width + x0 as usize) * 4;
                let dst = gy * rw;
                for gx in 0..rw {
                    plane_rows[dst + gx] = self.data[src + gx * 4 + row];
                }
            }
        }
        let alphas = planes[3].clone();
        let all_opaque = alphas.iter().all(|&a| a == 255);
        if !all_opaque {
            for plane in planes.iter_mut().take(3) {
                for (v, a) in plane.iter_mut().zip(&alphas) {
                    *v = ((*v as u32 * *a as u32 + 127) / 255) as u8;
                }
            }
        }
        // 3-pass separable H+V box blur per channel approximating Gaussian σ = blur.
        let channel_count = if all_opaque { 3 } else { 4 };
        for plane in planes.iter_mut().take(channel_count) {
            for &r in &pass_radii {
                if r == 0 {
                    continue;
                }
                *plane = box_blur_alpha(plane, rw, rh, r, true);
                *plane = box_blur_alpha(plane, rw, rh, r, false);
            }
        }
        // Composite: backdrop pixels inside the rounded shape are REPLACED
        // with their blur (blending blurred-over-sharp would double-count);
        // outside the shape the original stays crisp.
        let (bx, by) = (x as f64 + w as f64 / 2.0, y as f64 + h as f64 / 2.0);
        let (hw, hh) = (w as f64 / 2.0, h as f64 / 2.0);
        let rx0 = (x.floor() as i64).max(x0).max(0);
        let ry0 = (y.floor() as i64).max(y0).max(0);
        let ry1 = ((y + h).ceil() as i64).min(y1);
        let rx1 = ((x + w).ceil() as i64).min(x1);
        for gy in ry0..ry1 {
            for gx in rx0..rx1 {
                let (cx, cy) = (gx as f64 + 0.5, gy as f64 + 0.5);
                if !self.clip_accepts(cx, cy) {
                    continue;
                }
                let (px, py) = (cx - bx, cy - by);
                let r = shadow_corner_radius(radii, px, py).min(hw).min(hh);
                if sd_rounded_box(px, py, hw - r, hh - r, r) > 0.0 {
                    continue;
                }
                let (col, row) = ((gx - x0) as usize, (gy - y0) as usize);
                let av = planes[3][row * rw + col] as u32;
                let i = (gy as usize * self.width + gx as usize) * 4;
                for (c, plane) in planes.iter().take(3).enumerate() {
                    let q = (plane[row * rw + col] as u32) * 255 + av / 2;
                    self.data[i + c] = q.checked_div(av).map_or(0, |v| v.min(255) as u8);
                }
                self.data[i + 3] = av as u8;
            }
        }
    }

    /// Outer box-shadow (blitz#349 family, v1): per-pixel SDF around the
    /// offset/spread-inflated shadow box, the element's own border box
    /// knocked out (a transparent background must not show the shadow
    /// inside it — Chrome semantics). The feather is a linear falloff over
    /// [0, blur]: the same visible extent as Chrome's gaussian σ=blur/2,
    /// cheaper per pixel, no blur taps.
    ///
    /// The inset twin (`inset: true`, v2): the shadow box is the element
    /// box offset by (dx, dy) and SHRUNK by a positive spread; ink fills
    /// from its edge outward, fading to nothing `blur` px INTO the box
    /// (`alpha = 1 + d/blur` for the signed distance d), everything is
    /// hard-clipped to the element box, and a fully collapsed shadow box
    /// (spread ≥ half-dim) legally shadows the whole element.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_box_shadow(
        &mut self,
        rect: &Rect,
        color: [u8; 4],
        radii: [(f32, f32); 4],
        dx: f32,
        dy: f32,
        blur: f32,
        spread: f32,
        inset: bool,
    ) {
        let Some(p) = BoxShadowParams::new(rect, color, radii, dx, dy, blur, spread, inset) else {
            return;
        };
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        let x0 = (p.bx0.floor() as i64).max(ax0).max(0);
        let y0 = (p.by0.floor() as i64).max(ay0).max(0);
        let x1 = (p.bx1.ceil() as i64).min(ax1).min(self.width as i64);
        let y1 = (p.by1.ceil() as i64).min(ay1).min(self.height as i64);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let ix = rect.x.round();
        let iy = rect.y.round();
        if blur > 0.0
            && !self.has_non_rect_clip()
            && (rect.x - ix).abs() < 1e-4
            && (rect.y - iy).abs() < 1e-4
            && let Some(tile) = tile_cache::get_or_render_box_shadow(
                rect.width,
                rect.height,
                color,
                radii,
                dx,
                dy,
                blur,
                spread,
                inset,
            )
        {
            self.blit_image(
                &tile.image,
                ix as i64 + tile.off_x,
                iy as i64 + tile.off_y,
                tile.image.width as i64,
                tile.image.height as i64,
                1.0,
            );
            return;
        }
        self.fill_box_shadow_direct(&p, x0, y0, x1, y1);
    }

    /// The affine twin: the shadow box lives in LOCAL space (the offset
    /// rides the element's transform), the loop bounds are the
    /// feather-inflated local box mapped through the bracket, and every
    /// canvas pixel inverse-maps into local space for the same SDF test.
    /// Inset mirrors the canvas twin: shadow box shrunk by spread, ink
    /// hard-clipped to the local element box, feather falling inward.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fill_shadow_affine(
        &mut self,
        rect: &Rect,
        color: [u8; 4],
        radii: [(f32, f32); 4],
        dx: f32,
        dy: f32,
        blur: f32,
        spread: f32,
        inset: bool,
    ) {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || !dx.is_finite()
            || !dy.is_finite()
            || !blur.is_finite()
            || !spread.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
            || color[3] == 0
        {
            return;
        }
        let Some(m) = self.xf() else { return };
        let Some(inv) = mat_inv(m) else { return };
        let ehw = rect.width as f64 / 2.0;
        let ehh = rect.height as f64 / 2.0;
        let (ecx, ecy) = (rect.x as f64 + ehw, rect.y as f64 + ehh);
        let (scx, scy) = (ecx + dx as f64, ecy + dy as f64);
        let feather = blur.max(0.0) as f64;
        let (shw, shh) = if inset {
            (
                (ehw - spread as f64).max(0.0),
                (ehh - spread as f64).max(0.0),
            )
        } else {
            (ehw + spread as f64, ehh + spread as f64)
        };
        if !inset && (shw <= 0.0 || shh <= 0.0) {
            return;
        }
        let (lx0, ly0, lx1, ly1) = if inset {
            (ecx - ehw, ecy - ehh, ecx + ehw, ecy + ehh)
        } else {
            let pad = feather + 1.0;
            (
                scx - shw - pad,
                scy - shh - pad,
                scx + shw + pad,
                scy + shh + pad,
            )
        };
        let (bx0, by0, bx1, by1) = mapped_bounds(m, lx0, ly0, lx1 - lx0, ly1 - ly0);
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        for gy in by0.max(ay0).max(0)..by1.min(ay1).min(self.height as i64) {
            let base = self.row_byte_offset(gy);
            for gx in bx0.max(ax0).max(0)..bx1.min(ax1).min(self.width as i64) {
                let (cx, cy) = (gx as f64 + 0.5, gy as f64 + 0.5);
                let (lx, ly) = mat_apply(inv, cx, cy);
                let (qx, qy) = (lx - ecx, ly - ecy);
                let er = shadow_corner_radius(radii, qx, qy).min(ehw.min(ehh));
                let outside = sd_rounded_box(qx, qy, ehw - er, ehh - er, er) >= 0.0;
                if outside == inset {
                    continue;
                }
                let (px, py) = (lx - scx, ly - scy);
                let sr = (shadow_corner_radius(radii, px, py)
                    + if inset { -spread as f64 } else { spread as f64 })
                .clamp(0.0, shw.min(shh).max(0.0));
                let d = sd_rounded_box(px, py, shw - sr, shh - sr, sr);
                let a = if feather > 0.0 {
                    if inset {
                        (1.0 + d / feather).clamp(0.0, 1.0)
                    } else {
                        (1.0 - d / feather).clamp(0.0, 1.0)
                    }
                } else if inset == (d >= 0.0) {
                    1.0
                } else {
                    0.0
                };
                if a <= 0.0 || !self.clip_accepts(cx, cy) {
                    continue;
                }
                let mut src = color;
                src[3] = ((color[3] as f64 * a).round() as i64).clamp(0, 255) as u8;
                if src[3] == 0 {
                    continue;
                }
                let i = base + gx as usize * 4;
                over(&mut self.data[i..i + 4], src);
            }
        }
    }

    /// Source-over composite of a text tile's straight-alpha pixels at
    /// integer offset `(x, y)`, clipped to the canvas and the clip stack.
    pub fn blit_text(&mut self, r: &TextRaster, x: i64, y: i64) {
        let Some(need) = r.width.checked_mul(r.height).and_then(|n| n.checked_mul(4)) else {
            return;
        };
        if r.width == 0 || r.height == 0 || r.data.len() < need {
            return;
        }
        let (ax0, ay0, ax1, ay1) = self.pixel_allowed();
        let y0 = y.max(0).max(ay0);
        let y1 = y
            .saturating_add(r.height as i64)
            .min(self.height as i64)
            .min(ay1);
        let x0 = x.max(0).max(ax0);
        let x1 = x
            .saturating_add(r.width as i64)
            .min(self.width as i64)
            .min(ax1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for ty in y0..y1 {
            let gy = (ty - y) as usize;
            let srow = gy * r.width;
            let base = self.row_byte_offset(ty);
            for tx in x0..x1 {
                if !self.clip_accepts(tx as f64 + 0.5, ty as f64 + 0.5) {
                    continue;
                }
                let gx = (tx - x) as usize;
                let si = (srow + gx) * 4;
                let a = r.data[si + 3];
                if a == 0 {
                    continue;
                }
                let src = [r.data[si], r.data[si + 1], r.data[si + 2], a];
                let i = base + tx as usize * 4;
                over(&mut self.data[i..i + 4], src);
            }
        }
    }
}

/// Straight-alpha source-over onto one destination pixel.
pub(super) fn over(dst: &mut [u8], src: [u8; 4]) {
    let a = src[3] as u32;
    if a == 255 {
        dst[..4].copy_from_slice(&src);
        return;
    }
    for c in 0..3 {
        dst[c] = ((src[c] as u32 * a + dst[c] as u32 * (255 - a)) / 255) as u8;
    }
    dst[3] = 255.min(dst[3] as u32 + a * (255 - dst[3] as u32) / 255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_blur_18px_spreads_sharp_edge_across_gaussian_support() {
        let mut out = Canvas::new_filled(200, 80, [255, 0, 0, 255]);
        out.fill_rect(100, 0, 100, 80, [0, 0, 255, 255]);
        out.blur_backdrop(10.0, 10.0, 180.0, 60.0, [(0.0, 0.0); 4], 18.0);
        let px = |x: usize, y: usize| {
            let i = (y * 200 + x) * 4;
            (
                out.data[i],
                out.data[i + 1],
                out.data[i + 2],
                out.data[i + 3],
            )
        };
        // With 3-pass Kovesi Gaussian blur (σ = 18px), a sharp red/blue edge
        // at x=100 must spread >= 14px into each side (old 1-pass r=9 stopped
        // dead at ±9px).
        let (r_right, _, b_right, _) = px(114, 40);
        assert!(
            r_right > 15 && b_right < 240,
            "blur(18px) red must spread >=14px right of seam: got rgb=({r_right},0,{b_right})"
        );
        let (r_left, _, b_left, _) = px(85, 40);
        assert!(
            b_left > 15 && r_left < 240,
            "blur(18px) blue must spread >=14px left of seam: got rgb=({r_left},0,{b_left})"
        );
        // Count pixels across the middle scanline where both channels mix (>10).
        let mixed = (10..190)
            .filter(|&x| {
                let (r, _, b, _) = px(x, 40);
                r > 10 && b > 10
            })
            .count();
        assert!(
            mixed >= 28,
            "blur(18px) transition band must span >=28px total (>=14px/side), got {mixed}px"
        );
    }

    /// Reference implementation of the original nearest-neighbor `blit_image`.
    fn blit_image_ref(
        canvas: &mut Canvas,
        image: &crate::image::DecodedImage,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        alpha: f32,
    ) {
        if w <= 0 || h <= 0 || image.width == 0 || image.height == 0 {
            return;
        }
        let (ax0, ay0, ax1, ay1) = canvas.allowed();
        let y0 = y.max(0).max(ay0);
        let y1 = y.saturating_add(h).min(canvas.height as i64).min(ay1);
        let x0 = x.max(0).max(ax0);
        let x1 = x.saturating_add(w).min(canvas.width as i64).min(ax1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let src = &image.rgba;
        let (sw, sh) = (image.width as i64, image.height as i64);
        for ty in y0..y1 {
            let gy = ty - y;
            let sy = (((gy as f64 + 0.5) * sh as f64 / h as f64) as i64).clamp(0, sh - 1);
            for tx in x0..x1 {
                if !canvas.clip_accepts(tx as f64 + 0.5, ty as f64 + 0.5) {
                    continue;
                }
                let gx = tx - x;
                let sx = (((gx as f64 + 0.5) * sw as f64 / w as f64) as i64).clamp(0, sw - 1);
                let i = ((sy * sw + sx) * 4) as usize;
                let a = if alpha >= 1.0 {
                    src[i + 3]
                } else {
                    (src[i + 3] as f32 * alpha).round() as u8
                };
                let src_px = [src[i], src[i + 1], src[i + 2], a];
                let d = (ty as usize * canvas.width + tx as usize) * 4;
                over(&mut canvas.data[d..d + 4], src_px);
            }
        }
    }

    fn pattern_canvas(w: usize, h: usize) -> Canvas {
        let mut c = Canvas::new_transparent(w, h);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                c.data[i] = (x * 7 + y * 3) as u8;
                c.data[i + 1] = (x * 5 + y * 11) as u8;
                c.data[i + 2] = (x * 13 + y * 2) as u8;
                c.data[i + 3] = if (x + y) % 5 == 0 { 180 } else { 255 };
            }
        }
        c
    }

    #[test]
    fn blit_image_matches_reference_byte_for_byte() {
        // (a) Opaque upscaled 300x500 -> 1032x1832 (exercises sx_lut + opaque row copy_within).
        let mut opaque_rgba = vec![0u8; 300 * 500 * 4];
        for sy in 0..500usize {
            for sx in 0..300usize {
                let i = (sy * 300 + sx) * 4;
                opaque_rgba[i] = (sx.wrapping_mul(17) ^ sy) as u8;
                opaque_rgba[i + 1] = (sy.wrapping_mul(29) ^ sx) as u8;
                opaque_rgba[i + 2] = (sx + sy) as u8;
                opaque_rgba[i + 3] = 255;
            }
        }
        let opaque_img = crate::image::DecodedImage::new(300, 500, opaque_rgba);
        let mut got_a = Canvas::new_filled(1032, 1832, [12, 34, 56, 255]);
        let mut want_a = Canvas::new_filled(1032, 1832, [12, 34, 56, 255]);
        got_a.blit_image(&opaque_img, 0, 0, 1032, 1832, 1.0);
        blit_image_ref(&mut want_a, &opaque_img, 0, 0, 1032, 1832, 1.0);
        assert_eq!(
            got_a.data, want_a.data,
            "(a) opaque upscaled 300x500 -> 1032x1832"
        );

        // (b) Semi-transparent alpha < 1.0 and mixed-alpha pixels (0, 1..254, 255)
        //     over a varying background (ensures non-opaque rows never copy_within).
        let mut mixed_rgba = vec![0u8; 37 * 29 * 4];
        for sy in 0..29usize {
            for sx in 0..37usize {
                let i = (sy * 37 + sx) * 4;
                mixed_rgba[i] = (sx * 19) as u8;
                mixed_rgba[i + 1] = (sy * 23) as u8;
                mixed_rgba[i + 2] = ((sx + sy) * 7) as u8;
                mixed_rgba[i + 3] = match sy % 4 {
                    0 => 255, // all-opaque row
                    1 => match sx % 3 {
                        0 => 0,
                        1 => 128,
                        _ => 255,
                    },
                    2 => 0,
                    _ => ((sx * 11 + sy * 17) % 256) as u8,
                };
            }
        }
        let mixed_img = crate::image::DecodedImage::new(37, 29, mixed_rgba);
        for alpha in [1.0f32, 0.55, 0.9999, 0.0] {
            let mut got_b = pattern_canvas(120, 110);
            let mut want_b = pattern_canvas(120, 110);
            got_b.push_clip(5, 7, 115, 103);
            want_b.push_clip(5, 7, 115, 103);
            got_b.blit_image(&mixed_img, -4, -3, 128, 116, alpha);
            blit_image_ref(&mut want_b, &mixed_img, -4, -3, 128, 116, alpha);
            assert_eq!(
                got_b.data, want_b.data,
                "(b) mixed-alpha scaled blit alpha={alpha}"
            );
        }

        // (c) Rounded-rect clip active (both alpha=1.0 and alpha<1.0).
        for alpha in [1.0f32, 0.65] {
            let mut got_c = pattern_canvas(100, 90);
            let mut want_c = pattern_canvas(100, 90);
            let radii = [(18.0, 18.0), (12.0, 20.0), (24.0, 14.0), (10.0, 10.0)];
            got_c.push_rounded_clip(8, 6, 92, 84, radii);
            want_c.push_rounded_clip(8, 6, 92, 84, radii);
            got_c.blit_image(&mixed_img, 2, 2, 96, 86, alpha);
            blit_image_ref(&mut want_c, &mixed_img, 2, 2, 96, 86, alpha);
            assert_eq!(
                got_c.data, want_c.data,
                "(c) rounded-rect clipped blit alpha={alpha}"
            );
        }

        // (d) 1:1 unscaled blit (opaque, mixed-alpha, semi-transparent, offscreen offset).
        for (img, alpha, ox, oy) in [
            (&mixed_img, 1.0f32, 10i64, 12i64),
            (&mixed_img, 0.4f32, -5, -4),
        ] {
            let mut got_d = pattern_canvas(60, 50);
            let mut want_d = pattern_canvas(60, 50);
            got_d.blit_image(img, ox, oy, img.width as i64, img.height as i64, alpha);
            blit_image_ref(
                &mut want_d,
                img,
                ox,
                oy,
                img.width as i64,
                img.height as i64,
                alpha,
            );
            assert_eq!(
                got_d.data, want_d.data,
                "(d) 1:1 blit alpha={alpha} offset=({ox},{oy})"
            );
        }
        // Pure opaque 1:1 blit (exercises whole-row copy_from_slice fast path).
        let small_opaque = crate::image::DecodedImage::new(
            20,
            15,
            (0..20 * 15)
                .flat_map(|i| [(i * 3) as u8, (i * 5) as u8, (i * 7) as u8, 255])
                .collect(),
        );
        let mut got_d2 = pattern_canvas(30, 25);
        let mut want_d2 = pattern_canvas(30, 25);
        got_d2.blit_image(&small_opaque, -3, 4, 20, 15, 1.0);
        blit_image_ref(&mut want_d2, &small_opaque, -3, 4, 20, 15, 1.0);
        assert_eq!(got_d2.data, want_d2.data, "(d) 1:1 pure-opaque blit");
    }

    #[test]
    fn new_filled_reusing_avoids_reallocation_for_same_size_and_fills_correctly() {
        let c1 = Canvas::new_filled_reusing(Vec::new(), 32, 24, [255, 255, 255, 255]);
        assert_eq!(c1.data.len(), 32 * 24 * 4);
        assert!(c1.data.iter().all(|&b| b == 255));
        let ptr = c1.data.as_ptr();

        // Reuse same allocation with non-uniform color.
        let c2 = Canvas::new_filled_reusing(c1.data, 32, 24, [10, 20, 30, 255]);
        assert_eq!(c2.data.as_ptr(), ptr, "same-size reuse must not reallocate");
        assert!(
            c2.data
                .as_chunks::<4>()
                .0
                .iter()
                .all(|&px| px == [10, 20, 30, 255])
        );

        // Reuse same allocation with uniform zero color.
        let c3 = Canvas::new_filled_reusing(c2.data, 32, 24, [0, 0, 0, 0]);
        assert_eq!(c3.data.as_ptr(), ptr, "same-size reuse must not reallocate");
        assert!(c3.data.iter().all(|&b| b == 0));

        // Reuse smaller dimension without shrinking capacity/reallocating.
        let c4 = Canvas::new_filled_reusing(c3.data, 16, 12, [7, 8, 9, 255]);
        assert_eq!(c4.data.as_ptr(), ptr);
        assert_eq!(c4.data.len(), 16 * 12 * 4);
        assert!(
            c4.data
                .as_chunks::<4>()
                .0
                .iter()
                .all(|&px| px == [7, 8, 9, 255])
        );
    }
}
