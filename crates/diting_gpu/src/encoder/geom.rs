//! Pure geometry, clip-stack, transform-matrix, tile-hashing, and GPU instance
//! builders used by [`super::render_band_gpu`].

use diting_layout::{PaintItem, Rect};

use crate::types::{
    FLAG_CLIP_ROUNDED, FLAG_HAS_XF, FLAG_SHADOW_INSET, QUAD_KIND_SHADOW, QuadInstance,
    TexturedUniform,
};

pub(super) type RoundedClip = ([f32; 4], [(f32, f32); 4]);

#[derive(Clone, Copy)]
pub(super) struct ClipEntry {
    pub rect: [f32; 4],
    pub rounded: Option<RoundedClip>,
}

#[inline]
pub(super) fn color_norm(c: [u8; 4]) -> [f32; 4] {
    [
        f32::from(c[0]) / 255.0,
        f32::from(c[1]) / 255.0,
        f32::from(c[2]) / 255.0,
        f32::from(c[3]) / 255.0,
    ]
}

#[inline]
fn clamp_radius(r: f32, half: f32) -> f32 {
    if r.is_finite() && half.is_finite() {
        r.clamp(0.0, half.max(0.0))
    } else {
        0.0
    }
}

#[inline]
pub(super) fn pack_radii(radii: [(f32, f32); 4], w: f32, h: f32) -> ([f32; 4], [f32; 4]) {
    let hw = w * 0.5;
    let hh = h * 0.5;
    (
        [
            clamp_radius(radii[0].0, hw),
            clamp_radius(radii[0].1, hh),
            clamp_radius(radii[1].0, hw),
            clamp_radius(radii[1].1, hh),
        ],
        [
            clamp_radius(radii[2].0, hw),
            clamp_radius(radii[2].1, hh),
            clamp_radius(radii[3].0, hw),
            clamp_radius(radii[3].1, hh),
        ],
    )
}

#[inline]
pub(super) fn mat_mul(m: [f64; 6], n: [f64; 6]) -> [f64; 6] {
    [
        m[0] * n[0] + m[2] * n[1],
        m[1] * n[0] + m[3] * n[1],
        m[0] * n[2] + m[2] * n[3],
        m[1] * n[2] + m[3] * n[3],
        m[0] * n[4] + m[2] * n[5] + m[4],
        m[1] * n[4] + m[3] * n[5] + m[5],
    ]
}

#[inline]
fn mat_apply(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

#[inline]
fn mat_inv(m: [f64; 6]) -> Option<[f64; 6]> {
    let det = m[0] * m[3] - m[1] * m[2];
    if !det.is_finite() || det.abs() < 1e-9 {
        return None;
    }
    let ia = m[3] / det;
    let ib = -m[1] / det;
    let ic = -m[2] / det;
    let id = m[0] / det;
    let inv = [
        ia,
        ib,
        ic,
        id,
        -(ia * m[4] + ic * m[5]),
        -(ib * m[4] + id * m[5]),
    ];
    inv.iter().all(|v| v.is_finite()).then_some(inv)
}

pub(super) fn mapped_screen_rect(m: [f64; 6], x: f64, y: f64, w: f64, h: f64) -> Option<[f32; 4]> {
    let pts = [
        mat_apply(m, x, y),
        mat_apply(m, x + w, y),
        mat_apply(m, x, y + h),
        mat_apply(m, x + w, y + h),
    ];
    if !pts.iter().all(|(px, py)| px.is_finite() && py.is_finite()) {
        return None;
    }
    let x0 = pts.iter().map(|p| p.0).fold(f64::MAX, f64::min).floor() as f32;
    let y0 = pts.iter().map(|p| p.1).fold(f64::MAX, f64::min).floor() as f32;
    let x1 = pts.iter().map(|p| p.0).fold(f64::MIN, f64::max).ceil() as f32;
    let y1 = pts.iter().map(|p| p.1).fold(f64::MIN, f64::max).ceil() as f32;
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

#[inline]
pub(super) fn intersect_rect(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let r = [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ];
    if r[2] <= r[0] || r[3] <= r[1] {
        [0.0, 0.0, 0.0, 0.0]
    } else {
        r
    }
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
pub(super) fn hash_u64(h: &mut u64, v: u64) {
    *h = mix64(*h ^ v.wrapping_mul(0x9e37_79b9_7f4a_7c15));
}

#[inline]
fn hash_bytes(h: &mut u64, b: &[u8]) {
    hash_u64(h, b.len() as u64);
    let (chunks, rem) = b.as_chunks::<8>();
    for c in chunks {
        hash_u64(h, u64::from_le_bytes(*c));
    }
    if !rem.is_empty() {
        let mut arr = [0u8; 8];
        arr[..rem.len()].copy_from_slice(rem);
        hash_u64(h, u64::from_le_bytes(arr));
    }
}

pub(super) fn hash_text_or_replaced_tile(
    item: &PaintItem,
    off_x: f32,
    off_y: f32,
    tw: u32,
    th: u32,
) -> u64 {
    let mut h = 0x7469_6c65_2121_0001u64;
    hash_u64(&mut h, u64::from(tw));
    hash_u64(&mut h, u64::from(th));
    hash_u64(&mut h, u64::from(off_x.to_bits()));
    hash_u64(&mut h, u64::from(off_y.to_bits()));
    match item {
        PaintItem::Text {
            text,
            font_size,
            bold,
            color,
            line_height,
            wrap_at,
            gradient,
            decorations,
            mono,
            word_spacing,
            truncate_at,
            ws,
            text_shadow,
            small_caps,
            han,
            last_line_align,
            ..
        } => {
            hash_u64(&mut h, 1);
            hash_bytes(&mut h, text.as_bytes());
            hash_u64(&mut h, u64::from(font_size.to_bits()));
            hash_u64(&mut h, u64::from(line_height.to_bits()));
            hash_u64(&mut h, u64::from(wrap_at.to_bits()));
            hash_u64(&mut h, u64::from(word_spacing.to_bits()));
            hash_u64(&mut h, u64::from(u32::from_le_bytes(*color)));
            hash_u64(
                &mut h,
                u64::from(*bold)
                    | (u64::from(*mono) << 1)
                    | (u64::from(*small_caps) << 2)
                    | (u64::from(decorations.underline) << 3)
                    | (u64::from(decorations.overline) << 4)
                    | (u64::from(decorations.line_through) << 5)
                    | ((*ws as u64) << 8)
                    | ((han.map_or(0, |s| s as u64 + 1)) << 16)
                    | ((last_line_align.map_or(0, |a| a as u64 + 1)) << 24),
            );
            if let Some(tr) = truncate_at {
                hash_u64(&mut h, u64::from(tr.to_bits()));
            }
            if let Some(g) = gradient {
                hash_u64(&mut h, u64::from(g.css_deg.to_bits()));
                hash_u64(&mut h, u64::from(g.area.width.to_bits()));
                hash_u64(&mut h, u64::from(g.area.height.to_bits()));
                for &(p, c) in &g.stops {
                    hash_u64(&mut h, u64::from(p.to_bits()));
                    hash_u64(&mut h, u64::from(u32::from_le_bytes(c)));
                }
            }
            if let Some(shs) = text_shadow {
                hash_u64(&mut h, shs.len() as u64);
                for sh in shs {
                    hash_u64(&mut h, u64::from(sh.dx.to_bits()));
                    hash_u64(&mut h, u64::from(sh.dy.to_bits()));
                    hash_u64(&mut h, u64::from(sh.blur.to_bits()));
                    hash_u64(
                        &mut h,
                        u64::from(u32::from_le_bytes([
                            sh.color.0, sh.color.1, sh.color.2, sh.color.3,
                        ])),
                    );
                }
            }
        }
        PaintItem::Replaced {
            rect,
            alt,
            fill_placeholder,
            alpha,
            widget,
            form,
            caret,
            form_rtl,
        } => {
            hash_u64(&mut h, 2);
            hash_u64(&mut h, u64::from(rect.width.to_bits()));
            hash_u64(&mut h, u64::from(rect.height.to_bits()));
            hash_u64(&mut h, u64::from(alpha.to_bits()));
            hash_u64(
                &mut h,
                u64::from(*fill_placeholder)
                    | (u64::from(*form_rtl) << 1)
                    | ((form.map_or(0, |f| f as u64 + 1)) << 4),
            );
            if let Some((txt, fs, bold, lh, col)) = alt {
                hash_bytes(&mut h, txt.as_bytes());
                hash_u64(&mut h, u64::from(fs.to_bits()));
                hash_u64(&mut h, u64::from(lh.to_bits()));
                hash_u64(&mut h, u64::from(*bold));
                hash_u64(&mut h, u64::from(u32::from_le_bytes(*col)));
            }
            if let Some(w) = widget {
                match w {
                    diting_layout::FormWidget::Checkbox { checked } => {
                        hash_u64(&mut h, 10 + u64::from(*checked));
                    }
                    diting_layout::FormWidget::Radio { checked } => {
                        hash_u64(&mut h, 20 + u64::from(*checked));
                    }
                    diting_layout::FormWidget::Range { fraction } => {
                        hash_u64(&mut h, 30);
                        hash_u64(&mut h, u64::from(fraction.to_bits()));
                    }
                }
            }
            if let Some((pos, col)) = caret {
                hash_u64(&mut h, *pos as u64 + 1);
                hash_u64(&mut h, u64::from(u32::from_le_bytes(*col)));
            }
        }
        _ => {}
    }
    h
}

#[allow(clippy::too_many_arguments)]
pub(super) fn estimate_text_tile_bounds(
    x: f32,
    y: f32,
    text: &str,
    font_size: f32,
    wrap_at: f32,
    line_height: f32,
    word_spacing: f32,
    text_shadow: Option<&[diting_css::TextShadow]>,
) -> [f32; 4] {
    let mut pad = 4.0f32;
    if let Some(shs) = text_shadow {
        for sh in shs {
            pad = pad.max(sh.dx.abs() + sh.dy.abs() + sh.blur * 2.5 + 4.0);
        }
    }
    let char_count = text.chars().count().max(1) as f32;
    let max_char_w = font_size * 1.45 + word_spacing.max(0.0);
    let raw_w = char_count * max_char_w + font_size * 2.0;
    let w = if wrap_at.is_finite() && wrap_at > 0.0 {
        wrap_at.max(font_size * 2.0) + font_size * 2.0
    } else {
        raw_w
    };
    let est_lines = if wrap_at.is_finite() && wrap_at > 0.0 {
        let explicit_breaks = text.bytes().filter(|&b| b == b'\n').count() as f32;
        ((raw_w / wrap_at.max(1.0)).ceil() + explicit_breaks + 1.0).max(1.0)
    } else {
        (text.bytes().filter(|&b| b == b'\n').count() as f32 + 1.0).max(1.0)
    };
    let x0 = (x - pad - font_size * 0.5).floor();
    let y0 = (y - line_height.max(font_size) - pad).floor();
    let x1 = (x + w + pad).ceil();
    let y1 = (y + est_lines * line_height.max(font_size) + font_size + pad).ceil();
    [x0, y0, x1, y1]
}

pub(super) fn current_clip_params(
    stack: &[ClipEntry],
    vp_w: f32,
    vp_h: f32,
) -> ([f32; 4], [f32; 4], [f32; 4], u32) {
    let Some(top) = stack.last() else {
        return ([0.0, 0.0, vp_w, vp_h], [0.0; 4], [0.0; 4], 0);
    };
    if let Some((rrect, radii)) = top.rounded {
        let (rt, rb) = pack_radii(radii, rrect[2] - rrect[0], rrect[3] - rrect[1]);
        return (rrect, rt, rb, FLAG_CLIP_ROUNDED);
    }
    (top.rect, [0.0; 4], [0.0; 4], 0)
}

pub(super) fn active_clip_bbox(stack: &[ClipEntry], vp_w: f32, vp_h: f32) -> [f32; 4] {
    stack.last().map_or([0.0, 0.0, vp_w, vp_h], |e| e.rect)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_box_quad(
    rect: &Rect,
    radii: [(f32, f32); 4],
    color: [f32; 4],
    extra0: [f32; 4],
    kind: u32,
    stop_offset: u32,
    stop_count: u32,
    extra_flags: u32,
    dx: f32,
    dy: f32,
    cur_xf: Option<[f64; 6]>,
    clip_stack: &[ClipEntry],
    vp_w: f32,
    vp_h: f32,
) -> Option<QuadInstance> {
    let clip_box = active_clip_bbox(clip_stack, vp_w, vp_h);
    let (clip_rect, clip_rt, clip_rb, clip_flag) = current_clip_params(clip_stack, vp_w, vp_h);
    let (rt, rb) = pack_radii(radii, rect.width, rect.height);

    let (screen_rect, local_rect, inv_xf_0, inv_xf_1, xf_flag) = if let Some(m) = cur_xf {
        let inv = mat_inv(m)?;
        let sb = mapped_screen_rect(
            m,
            f64::from(rect.x),
            f64::from(rect.y),
            f64::from(rect.width),
            f64::from(rect.height),
        )?;
        let clipped = intersect_rect(sb, clip_box);
        if clipped[2] <= clipped[0] || clipped[3] <= clipped[1] {
            return None;
        }
        (
            clipped,
            [rect.x, rect.y, rect.width, rect.height],
            [inv[0] as f32, inv[1] as f32, inv[2] as f32, inv[3] as f32],
            [inv[4] as f32, inv[5] as f32, 0.0, 0.0],
            FLAG_HAS_XF,
        )
    } else {
        let lx = (rect.x - dx).round();
        let ly = (rect.y - dy).round();
        let lw = rect.width.round();
        let lh = rect.height.round();
        if lw <= 0.0 || lh <= 0.0 {
            return None;
        }
        let clipped = intersect_rect([lx, ly, lx + lw, ly + lh], clip_box);
        if clipped[2] <= clipped[0] || clipped[3] <= clipped[1] {
            return None;
        }
        (
            clipped,
            [lx, ly, lw, lh],
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 0.0],
            0,
        )
    };

    Some(QuadInstance {
        screen_rect,
        local_rect,
        radii_top: rt,
        radii_bot: rb,
        color,
        clip_rect: if clip_flag != 0 { clip_rect } else { clip_box },
        clip_radii_top: clip_rt,
        clip_radii_bot: clip_rb,
        inv_xf_0,
        inv_xf_1,
        extra0,
        meta: [
            kind,
            stop_offset,
            stop_count,
            extra_flags | clip_flag | xf_flag,
        ],
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_shadow_quad(
    rect: &Rect,
    radii: [(f32, f32); 4],
    color: [f32; 4],
    extra0: [f32; 4],
    inset: bool,
    dx: f32,
    dy: f32,
    cur_xf: Option<[f64; 6]>,
    clip_stack: &[ClipEntry],
    vp_w: f32,
    vp_h: f32,
) -> Option<QuadInstance> {
    let [sdx, sdy, blur, spread] = extra0;
    let feather = blur.max(0.0);
    let ehw = rect.width * 0.5;
    let ehh = rect.height * 0.5;
    let (shw, shh) = if inset {
        ((ehw - spread).max(0.0), (ehh - spread).max(0.0))
    } else {
        (ehw + spread, ehh + spread)
    };
    if !inset && (shw <= 0.0 || shh <= 0.0) {
        return None;
    }

    let clip_box = active_clip_bbox(clip_stack, vp_w, vp_h);
    let (clip_rect, clip_rt, clip_rb, clip_flag) = current_clip_params(clip_stack, vp_w, vp_h);
    let (rt, rb) = pack_radii(radii, rect.width, rect.height);
    let inset_flag = if inset { FLAG_SHADOW_INSET } else { 0 };

    let (local_x, local_y) = if cur_xf.is_some() {
        (rect.x, rect.y)
    } else {
        (rect.x - dx, rect.y - dy)
    };
    let (ecx, ecy) = (local_x + ehw, local_y + ehh);
    let (scx, scy) = (ecx + sdx, ecy + sdy);
    let (bx0, by0, bx1, by1) = if inset {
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

    let (screen_rect, inv_xf_0, inv_xf_1, xf_flag) = if let Some(m) = cur_xf {
        let inv = mat_inv(m)?;
        let sb = mapped_screen_rect(
            m,
            f64::from(bx0),
            f64::from(by0),
            f64::from(bx1 - bx0),
            f64::from(by1 - by0),
        )?;
        let clipped = intersect_rect(sb, clip_box);
        if clipped[2] <= clipped[0] || clipped[3] <= clipped[1] {
            return None;
        }
        (
            clipped,
            [inv[0] as f32, inv[1] as f32, inv[2] as f32, inv[3] as f32],
            [inv[4] as f32, inv[5] as f32, 0.0, 0.0],
            FLAG_HAS_XF,
        )
    } else {
        let clipped = intersect_rect([bx0.floor(), by0.floor(), bx1.ceil(), by1.ceil()], clip_box);
        if clipped[2] <= clipped[0] || clipped[3] <= clipped[1] {
            return None;
        }
        (clipped, [1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 0.0], 0)
    };

    Some(QuadInstance {
        screen_rect,
        local_rect: [local_x, local_y, rect.width, rect.height],
        radii_top: rt,
        radii_bot: rb,
        color,
        clip_rect: if clip_flag != 0 { clip_rect } else { clip_box },
        clip_radii_top: clip_rt,
        clip_radii_bot: clip_rb,
        inv_xf_0,
        inv_xf_1,
        extra0,
        meta: [QUAD_KIND_SHADOW, 0, 0, inset_flag | clip_flag | xf_flag],
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_textured_uniform(
    rect: &Rect,
    alpha: f32,
    premul: bool,
    dx: f32,
    dy: f32,
    cur_xf: Option<[f64; 6]>,
    clip_stack: &[ClipEntry],
    extra_clip: Option<[f32; 4]>,
    vp_w: f32,
    vp_h: f32,
) -> Option<TexturedUniform> {
    let mut clip_box = active_clip_bbox(clip_stack, vp_w, vp_h);
    if let Some(ec) = extra_clip {
        clip_box = intersect_rect(clip_box, ec);
    }
    let (clip_rect, clip_rt, clip_rb, clip_flag) = current_clip_params(clip_stack, vp_w, vp_h);

    let (screen_rect, local_rect, inv_xf_0, inv_xf_1, xf_flag) = if let Some(m) = cur_xf {
        let inv = mat_inv(m)?;
        let sb = mapped_screen_rect(
            m,
            f64::from(rect.x),
            f64::from(rect.y),
            f64::from(rect.width),
            f64::from(rect.height),
        )?;
        let clipped = intersect_rect(sb, clip_box);
        if clipped[2] <= clipped[0] || clipped[3] <= clipped[1] {
            return None;
        }
        (
            clipped,
            [rect.x, rect.y, rect.width, rect.height],
            [inv[0] as f32, inv[1] as f32, inv[2] as f32, inv[3] as f32],
            [inv[4] as f32, inv[5] as f32, 0.0, 0.0],
            2u32,
        )
    } else {
        let lx = (rect.x - dx).round();
        let ly = (rect.y - dy).round();
        let lw = rect.width.round();
        let lh = rect.height.round();
        if lw <= 0.0 || lh <= 0.0 {
            return None;
        }
        let clipped = intersect_rect([lx, ly, lx + lw, ly + lh], clip_box);
        if clipped[2] <= clipped[0] || clipped[3] <= clipped[1] {
            return None;
        }
        (
            clipped,
            [lx, ly, lw, lh],
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 0.0],
            0u32,
        )
    };

    let tex_flags =
        (if clip_flag != 0 { 1u32 } else { 0u32 }) | xf_flag | (if premul { 4u32 } else { 0u32 });
    Some(TexturedUniform {
        viewport: [vp_w, vp_h, alpha, tex_flags as f32],
        screen_rect,
        local_rect,
        clip_rect: if clip_flag != 0 { clip_rect } else { clip_box },
        clip_radii_top: clip_rt,
        clip_radii_bot: clip_rb,
        inv_xf_0,
        inv_xf_1,
    })
}
