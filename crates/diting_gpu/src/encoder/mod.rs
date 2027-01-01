//! Translates a [`PaintItem`] display list into batched GPU draws (instanced
//! 2D SDF quads, cached textured quads, and separable full/half-res backdrop
//! blur) and reads rendered band(s) back into CPU memory or persistent VRAM
//! surfaces.

pub(crate) mod batch;
mod geom;
mod heuristic;

use std::ops::Range;

use diting_layout::paint::{Canvas, execute_band};
use diting_layout::{FontBook, PaintItem, Rect};

use crate::context::{GpuRenderer, UNIFORM_ALIGN};
use crate::tex_cache::TexKey;
use crate::types::{
    BlurUniform, DownsampleUniform, GpuGradientStop, QUAD_KIND_BORDER, QUAD_KIND_GRADIENT,
    QUAD_KIND_SOLID, QuadInstance, TexturedUniform, ViewportUniform,
};

use geom::{
    ClipEntry, active_clip_bbox, build_box_quad, build_shadow_quad, build_textured_uniform,
    color_norm, current_clip_params, estimate_text_tile_bounds, hash_text_or_replaced_tile,
    hash_u64, intersect_rect, mapped_screen_rect, mat_mul, pack_radii,
};
pub(crate) use heuristic::is_gpu_worthwhile;

const MAX_SHADOW_BLUR: f32 = 256.0;
/// Blur radii `>= 8px` have negligible energy near the half-res Nyquist limit,
/// so 2× hardware-bilinear downsampling cuts blur texture fetches by ~8× with
/// imperceptible (`<= 2/255`) difference while keeping card corners full-res.
const HALF_RES_BLUR_MIN_SIGMA: f32 = 8.0;

pub(super) enum DrawOp {
    Quads(Range<u32>),
    Textured {
        bind_group: wgpu::BindGroup,
        u_idx: usize,
    },
    GpuCanvas {
        bind_group: wgpu::BindGroup,
        u_idx: usize,
    },
    BackdropBlur {
        src_x: u32,
        src_y: u32,
        copy_w: u32,
        copy_h: u32,
        blur_w: u32,
        blur_h: u32,
        half_res: bool,
        ds_u_idx: Option<usize>,
        h_u_idx: usize,
        v_u_idx: usize,
    },
}

/// Shared per-submission GPU upload arena so multiple dirty rects can be
/// encoded into ONE `wgpu::CommandEncoder` with disjoint buffer index ranges
/// and zero overwrite hazards.
#[derive(Default)]
pub(super) struct BatchArena {
    pub quads: Vec<QuadInstance>,
    pub stops: Vec<GpuGradientStop>,
    pub tex_uniforms: Vec<TexturedUniform>,
    pub blur_uniforms: Vec<BlurUniform>,
    pub downsample_uniforms: Vec<DownsampleUniform>,
    pub max_blur_w: u32,
    pub max_blur_h: u32,
}

pub(super) struct CompiledBand {
    pub w: u32,
    pub h: u32,
    pub bg: [f64; 4],
    pub ops: Vec<DrawOp>,
}

// Internal GPU band compiler taking flat coordinate/size scalars directly on the hot path.
#[allow(clippy::too_many_arguments)]
pub(super) fn compile_band_into(
    renderer: &mut GpuRenderer,
    arena: &mut BatchArena,
    items: &[PaintItem],
    fonts: &FontBook,
    bg_u8: [u8; 4],
    w: u32,
    h: u32,
    dx: f32,
    dy: f32,
) -> Option<CompiledBand> {
    let max_dim = renderer.device.limits().max_texture_dimension_2d;
    if w == 0 || h == 0 || w > max_dim || h > max_dim {
        return None;
    }
    if items
        .iter()
        .any(|it| matches!(it, PaintItem::BlendBegin { .. } | PaintItem::BlendEnd))
    {
        return None;
    }

    let (vp_w, vp_h) = (w as f32, h as f32);
    let bg = [
        f64::from(bg_u8[0]) / 255.0,
        f64::from(bg_u8[1]) / 255.0,
        f64::from(bg_u8[2]) / 255.0,
        f64::from(bg_u8[3]) / 255.0,
    ];

    let mut clip_stack: Vec<ClipEntry> = Vec::new();
    let mut xf_stack: Vec<[f64; 6]> = Vec::new();
    let mut ops: Vec<DrawOp> = Vec::new();

    let push_quad = |quads: &mut Vec<QuadInstance>, ops: &mut Vec<DrawOp>, inst: QuadInstance| {
        let idx = quads.len() as u32;
        quads.push(inst);
        if let Some(DrawOp::Quads(range)) = ops.last_mut()
            && range.end == idx
        {
            range.end = idx + 1;
            return;
        }
        ops.push(DrawOp::Quads(idx..idx + 1));
    };

    for item in items {
        let cur_xf = xf_stack.last().copied();
        match item {
            PaintItem::SetXf { xf } => {
                let m = [
                    f64::from(xf[0]),
                    f64::from(xf[1]),
                    f64::from(xf[2]),
                    f64::from(xf[3]),
                    f64::from(xf[4]) - f64::from(dx),
                    f64::from(xf[5]) - f64::from(dy),
                ];
                let composed = match xf_stack.last().copied() {
                    Some(prev) => mat_mul(prev, m),
                    None => m,
                };
                xf_stack.push(composed);
            }
            PaintItem::SetXfCanvas => {
                xf_stack.push([1.0, 0.0, 0.0, 1.0, -f64::from(dx), -f64::from(dy)]);
            }
            PaintItem::ClearXf => {
                xf_stack.pop();
            }
            PaintItem::Clip { rect } => {
                if cur_xf.is_some() {
                    return None;
                }
                let prev_box = active_clip_bbox(&clip_stack, vp_w, vp_h);
                let prev_round = clip_stack.last().and_then(|e| e.rounded);
                let next_box = intersect_rect(
                    prev_box,
                    [
                        (rect.x - dx).round(),
                        (rect.y - dy).round(),
                        (rect.x + rect.width - dx).round(),
                        (rect.y + rect.height - dy).round(),
                    ],
                );
                clip_stack.push(ClipEntry {
                    rect: next_box,
                    rounded: prev_round,
                });
            }
            PaintItem::ClipRounded { rect, radii } => {
                if cur_xf.is_some() {
                    return None;
                }
                let prev_box = active_clip_bbox(&clip_stack, vp_w, vp_h);
                let prev_round = clip_stack.last().and_then(|e| e.rounded);
                let has_live_radius = radii.iter().any(|r| r.0 > 0.0 && r.1 > 0.0);
                if has_live_radius && prev_round.is_some() {
                    return None;
                }
                let next_box = intersect_rect(
                    prev_box,
                    [
                        (rect.x - dx).round(),
                        (rect.y - dy).round(),
                        (rect.x + rect.width - dx).round(),
                        (rect.y + rect.height - dy).round(),
                    ],
                );
                clip_stack.push(ClipEntry {
                    rect: next_box,
                    rounded: if has_live_radius {
                        Some((next_box, *radii))
                    } else {
                        prev_round
                    },
                });
            }
            PaintItem::PopClip => {
                clip_stack.pop();
            }
            PaintItem::BlendBegin { .. } | PaintItem::BlendEnd => return None,
            PaintItem::Bg {
                rect,
                color,
                radius,
            } => {
                if color[3] == 0 || rect.width <= 0.0 || rect.height <= 0.0 {
                    continue;
                }
                let radii = [(*radius, *radius); 4];
                if let Some(inst) = build_box_quad(
                    rect,
                    radii,
                    color_norm(*color),
                    [0.0; 4],
                    QUAD_KIND_SOLID,
                    0,
                    0,
                    0,
                    dx,
                    dy,
                    cur_xf,
                    &clip_stack,
                    vp_w,
                    vp_h,
                ) {
                    push_quad(&mut arena.quads, &mut ops, inst);
                }
            }
            PaintItem::BgCorner { rect, color, radii } => {
                if color[3] == 0 || rect.width <= 0.0 || rect.height <= 0.0 {
                    continue;
                }
                if let Some(inst) = build_box_quad(
                    rect,
                    *radii,
                    color_norm(*color),
                    [0.0; 4],
                    QUAD_KIND_SOLID,
                    0,
                    0,
                    0,
                    dx,
                    dy,
                    cur_xf,
                    &clip_stack,
                    vp_w,
                    vp_h,
                ) {
                    push_quad(&mut arena.quads, &mut ops, inst);
                }
            }
            PaintItem::BgGradient {
                rect,
                stops: item_stops,
                css_deg,
                radii,
            } => {
                if rect.width <= 0.0 || rect.height <= 0.0 || item_stops.len() < 2 {
                    continue;
                }
                let rad = css_deg.to_radians();
                let (dux, duy) = (rad.sin(), -rad.cos());
                let glen = (rect.width * dux.abs() + rect.height * duy.abs()).max(1.0);
                let stop_off = arena.stops.len() as u32;
                let stop_cnt = item_stops.len() as u32;
                for &(pos, col) in item_stops {
                    arena.stops.push(GpuGradientStop {
                        color: color_norm(col),
                        pos,
                        _pad: [0.0; 3],
                    });
                }
                if let Some(inst) = build_box_quad(
                    rect,
                    *radii,
                    [0.0; 4],
                    [dux, duy, glen, 0.0],
                    QUAD_KIND_GRADIENT,
                    stop_off,
                    stop_cnt,
                    0,
                    dx,
                    dy,
                    cur_xf,
                    &clip_stack,
                    vp_w,
                    vp_h,
                ) {
                    push_quad(&mut arena.quads, &mut ops, inst);
                }
            }
            PaintItem::Border {
                rect,
                widths,
                color,
                radii,
            } => {
                if color[3] == 0
                    || rect.width <= 0.0
                    || rect.height <= 0.0
                    || widths.iter().all(|&w| w <= 0.0)
                {
                    continue;
                }
                if let Some(inst) = build_box_quad(
                    rect,
                    *radii,
                    color_norm(*color),
                    *widths,
                    QUAD_KIND_BORDER,
                    0,
                    0,
                    0,
                    dx,
                    dy,
                    cur_xf,
                    &clip_stack,
                    vp_w,
                    vp_h,
                ) {
                    push_quad(&mut arena.quads, &mut ops, inst);
                }
            }
            PaintItem::BoxShadow {
                rect,
                color,
                radii,
                dx: sdx,
                dy: sdy,
                blur,
                spread,
                inset,
            } => {
                if color[3] == 0
                    || rect.width <= 0.0
                    || rect.height <= 0.0
                    || ![
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        *sdx,
                        *sdy,
                        *blur,
                        *spread,
                    ]
                    .iter()
                    .all(|v| v.is_finite())
                {
                    continue;
                }
                if let Some(inst) = build_shadow_quad(
                    rect,
                    *radii,
                    color_norm(*color),
                    [*sdx, *sdy, *blur, *spread],
                    *inset,
                    dx,
                    dy,
                    cur_xf,
                    &clip_stack,
                    vp_w,
                    vp_h,
                ) {
                    push_quad(&mut arena.quads, &mut ops, inst);
                }
            }
            PaintItem::BackdropFilter { rect, radii, blur } => {
                if !blur.is_finite()
                    || *blur <= 0.0
                    || !rect.x.is_finite()
                    || !rect.y.is_finite()
                    || !rect.width.is_finite()
                    || !rect.height.is_finite()
                    || rect.width <= 0.0
                    || rect.height <= 0.0
                {
                    continue;
                }
                if cur_xf.is_some() {
                    return None;
                }
                let sigma = blur.min(MAX_SHADOW_BLUR);
                let pad = (sigma * 3.0).ceil();
                let bx = rect.x - dx;
                let by = rect.y - dy;
                let clip_box = active_clip_bbox(&clip_stack, vp_w, vp_h);
                let dst = intersect_rect(
                    clip_box,
                    [
                        bx.floor(),
                        by.floor(),
                        (bx + rect.width).ceil(),
                        (by + rect.height).ceil(),
                    ],
                );
                if dst[2] <= dst[0] || dst[3] <= dst[1] {
                    continue;
                }
                let sx0 = (bx.floor() - pad).clamp(0.0, vp_w) as u32;
                let sy0 = (by.floor() - pad).clamp(0.0, vp_h) as u32;
                let sx1 = ((bx + rect.width).ceil() + pad).clamp(0.0, vp_w) as u32;
                let sy1 = ((by + rect.height).ceil() + pad).clamp(0.0, vp_h) as u32;
                let copy_w = sx1.saturating_sub(sx0);
                let copy_h = sy1.saturating_sub(sy0);
                if copy_w == 0 || copy_h == 0 {
                    continue;
                }

                let half_res = sigma >= HALF_RES_BLUR_MIN_SIGMA && copy_w >= 16 && copy_h >= 16;
                let (blur_w, blur_h, eff_sigma, sample_scale, ds_u_idx) = if half_res {
                    let hw = copy_w.div_ceil(2);
                    let hh = copy_h.div_ceil(2);
                    let idx = arena.downsample_uniforms.len();
                    arena.downsample_uniforms.push(DownsampleUniform {
                        viewport: [hw as f32, hh as f32, vp_w, vp_h],
                        dst_and_src: [hw as f32, hh as f32, sx0 as f32, sy0 as f32],
                        src_size: [copy_w as f32, copy_h as f32, 0.0, 0.0],
                    });
                    (hw, hh, sigma * 0.5, 0.5f32, Some(idx))
                } else {
                    (copy_w, copy_h, sigma, 1.0f32, None)
                };
                arena.max_blur_w = arena.max_blur_w.max(blur_w);
                arena.max_blur_h = arena.max_blur_h.max(blur_h);

                let tap_radius = (eff_sigma * 2.5).ceil().clamp(1.0, 48.0);
                let (rt, rb) = pack_radii(*radii, rect.width, rect.height);
                let (clip_rect, clip_rt, clip_rb, _) = current_clip_params(&clip_stack, vp_w, vp_h);

                let h_u_idx = arena.blur_uniforms.len();
                arena.blur_uniforms.push(BlurUniform {
                    viewport: [blur_w as f32, blur_h as f32, blur_w as f32, blur_h as f32],
                    dst_rect: [0.0, 0.0, blur_w as f32, blur_h as f32],
                    box_rect: [bx, by, rect.width, rect.height],
                    radii_top: rt,
                    radii_bot: rb,
                    clip_rect,
                    clip_radii_top: clip_rt,
                    clip_radii_bot: clip_rb,
                    params: [1.0, 0.0, eff_sigma, 0.0],
                    params2: [0.0, tap_radius, 0.0, 0.0],
                    src_bounds: [blur_w as f32, blur_h as f32, 1.0, 0.0],
                });
                let v_u_idx = arena.blur_uniforms.len();
                arena.blur_uniforms.push(BlurUniform {
                    viewport: [vp_w, vp_h, blur_w as f32, blur_h as f32],
                    dst_rect: dst,
                    box_rect: [bx, by, rect.width, rect.height],
                    radii_top: rt,
                    radii_bot: rb,
                    clip_rect: intersect_rect(clip_box, clip_rect),
                    clip_radii_top: clip_rt,
                    clip_radii_bot: clip_rb,
                    params: [0.0, 1.0, eff_sigma, sx0 as f32],
                    params2: [sy0 as f32, tap_radius, 1.0, 0.0],
                    src_bounds: [blur_w as f32, blur_h as f32, sample_scale, 0.0],
                });
                ops.push(DrawOp::BackdropBlur {
                    src_x: sx0,
                    src_y: sy0,
                    copy_w,
                    copy_h,
                    blur_w,
                    blur_h,
                    half_res,
                    ds_u_idx,
                    h_u_idx,
                    v_u_idx,
                });
            }
            PaintItem::Image {
                rect,
                paint_rect,
                image,
                alpha,
            } => {
                if !alpha.is_finite()
                    || *alpha <= 0.0
                    || !image.has_pixels()
                    || rect.width <= 0.0
                    || rect.height <= 0.0
                    || paint_rect.width <= 0.0
                    || paint_rect.height <= 0.0
                {
                    continue;
                }
                let extra_clip = if let Some(m) = cur_xf {
                    // Under axis-aligned transforms (translate/scale), map the
                    // replaced element box `rect` into screen space so
                    // `object-fit: cover` / `object-position` still clip
                    // strictly to the element box on GPU. For rotated/skewed
                    // transforms where `paint_rect` exceeds `rect`, bail to
                    // CPU so the rotated clip rect stays exact.
                    if m[1].abs() < 1e-6 && m[2].abs() < 1e-6 {
                        mapped_screen_rect(
                            m,
                            f64::from(rect.x),
                            f64::from(rect.y),
                            f64::from(rect.width),
                            f64::from(rect.height),
                        )
                    } else {
                        let overflows = paint_rect.x < rect.x - 0.5
                            || paint_rect.y < rect.y - 0.5
                            || paint_rect.x + paint_rect.width > rect.x + rect.width + 0.5
                            || paint_rect.y + paint_rect.height > rect.y + rect.height + 0.5;
                        if overflows {
                            return None;
                        }
                        None
                    }
                } else {
                    Some([
                        (rect.x - dx).round(),
                        (rect.y - dy).round(),
                        (rect.x + rect.width - dx).round(),
                        (rect.y + rect.height - dy).round(),
                    ])
                };
                if let Some(gpu_cid) = image.gpu_canvas_id() {
                    // Zero-copy VRAM canvas binding (2D Canvas or WebGL2 3D):
                    // clone the initialized BindGroup now so subsequent
                    // evictions never break draws.
                    let bind_group = renderer
                        .canvases
                        .get_bind_group(gpu_cid)
                        .or_else(|| renderer.webgl.get_bind_group(gpu_cid))?;
                    if let Some(u) = build_textured_uniform(
                        paint_rect,
                        alpha.clamp(0.0, 1.0),
                        false,
                        dx,
                        dy,
                        cur_xf,
                        &clip_stack,
                        extra_clip,
                        vp_w,
                        vp_h,
                    ) {
                        let u_idx = arena.tex_uniforms.len();
                        arena.tex_uniforms.push(u);
                        ops.push(DrawOp::GpuCanvas { bind_group, u_idx });
                    }
                    continue;
                }
                let bind_group = renderer.tex_cache.ensure_decoded_image(
                    &renderer.device,
                    &renderer.queue,
                    &renderer.tex_sample_bgl,
                    &renderer.nearest_sampler,
                    image,
                )?;
                if let Some(u) = build_textured_uniform(
                    paint_rect,
                    alpha.clamp(0.0, 1.0),
                    false,
                    dx,
                    dy,
                    cur_xf,
                    &clip_stack,
                    extra_clip,
                    vp_w,
                    vp_h,
                ) {
                    let u_idx = arena.tex_uniforms.len();
                    arena.tex_uniforms.push(u);
                    ops.push(DrawOp::Textured { bind_group, u_idx });
                }
            }
            PaintItem::Svg {
                rect,
                render,
                alpha,
            } => {
                if !alpha.is_finite()
                    || *alpha <= 0.0
                    || rect.width <= 0.0
                    || rect.height <= 0.0
                    || render.ops.is_empty()
                {
                    continue;
                }
                let tw = (rect.width.ceil() as u32).clamp(1, 2048);
                let th = (rect.height.ceil() as u32).clamp(1, 2048);
                let mut tile_hash = 0x5356_475f_5449_4c45u64;
                hash_u64(&mut tile_hash, render.content_hash);
                hash_u64(&mut tile_hash, u64::from(tw));
                hash_u64(&mut tile_hash, u64::from(th));
                hash_u64(&mut tile_hash, u64::from(rect.width.to_bits()));
                hash_u64(&mut tile_hash, u64::from(rect.height.to_bits()));
                hash_u64(&mut tile_hash, u64::from(render.user_scale.to_bits()));
                let key = TexKey::Tile {
                    hash: tile_hash,
                    width: tw,
                    height: th,
                };
                let bind_group = if let Some(bg) = renderer.tex_cache.get_bind_group(key) {
                    bg
                } else {
                    let mut tile = Canvas::new_transparent(tw as usize, th as usize);
                    let local_r = Rect {
                        x: 0.0,
                        y: 0.0,
                        width: rect.width,
                        height: rect.height,
                    };
                    diting_layout::svg::paint_svg(
                        render, &local_r, fonts, &mut tile, 0.0, 0.0, 1.0,
                    );
                    renderer.tex_cache.ensure_tile(
                        &renderer.device,
                        &renderer.queue,
                        &renderer.tex_sample_bgl,
                        &renderer.nearest_sampler,
                        tile_hash,
                        tw,
                        th,
                        &tile.data,
                    )?
                };
                let draw_rect = Rect {
                    x: rect.x,
                    y: rect.y,
                    width: tw as f32,
                    height: th as f32,
                };
                if let Some(u) = build_textured_uniform(
                    &draw_rect,
                    alpha.clamp(0.0, 1.0),
                    true,
                    dx,
                    dy,
                    cur_xf,
                    &clip_stack,
                    None,
                    vp_w,
                    vp_h,
                ) {
                    let u_idx = arena.tex_uniforms.len();
                    arena.tex_uniforms.push(u);
                    ops.push(DrawOp::Textured { bind_group, u_idx });
                }
            }
            PaintItem::Text {
                text,
                font_size,
                line_height,
                x,
                y,
                wrap_at,
                word_spacing,
                text_shadow,
                ..
            } => {
                let raw_b = estimate_text_tile_bounds(
                    *x,
                    *y,
                    text,
                    *font_size,
                    *wrap_at,
                    *line_height,
                    *word_spacing,
                    text_shadow.as_deref(),
                );
                let b = if cur_xf.is_none() {
                    let vis = [dx, dy, dx + vp_w, dy + vp_h];
                    let clipped = intersect_rect(raw_b, vis);
                    if clipped[2] <= clipped[0] || clipped[3] <= clipped[1] {
                        continue;
                    }
                    clipped
                } else {
                    raw_b
                };
                let tw = (b[2] - b[0]).ceil() as u32;
                let th = (b[3] - b[1]).ceil() as u32;
                if tw == 0 || th == 0 {
                    continue;
                }
                if tw > 2048 || th > 2048 {
                    return None;
                }
                let tile_hash = hash_text_or_replaced_tile(item, *x - b[0], *y - b[1], tw, th);
                let key = TexKey::Tile {
                    hash: tile_hash,
                    width: tw,
                    height: th,
                };
                let bind_group = if let Some(bg) = renderer.tex_cache.get_bind_group(key) {
                    bg
                } else {
                    let mut tile = Canvas::new_transparent(tw as usize, th as usize);
                    execute_band(std::slice::from_ref(item), fonts, &mut tile, b[0], b[1]);
                    renderer.tex_cache.ensure_tile(
                        &renderer.device,
                        &renderer.queue,
                        &renderer.tex_sample_bgl,
                        &renderer.nearest_sampler,
                        tile_hash,
                        tw,
                        th,
                        &tile.data,
                    )?
                };
                let draw_rect = Rect {
                    x: b[0],
                    y: b[1],
                    width: tw as f32,
                    height: th as f32,
                };
                if let Some(u) = build_textured_uniform(
                    &draw_rect,
                    1.0,
                    true,
                    dx,
                    dy,
                    cur_xf,
                    &clip_stack,
                    None,
                    vp_w,
                    vp_h,
                ) {
                    let u_idx = arena.tex_uniforms.len();
                    arena.tex_uniforms.push(u);
                    ops.push(DrawOp::Textured { bind_group, u_idx });
                }
            }
            PaintItem::Replaced { rect, .. } => {
                let pad = 8.0f32;
                let raw_b = [
                    (rect.x - pad).floor(),
                    (rect.y - pad).floor(),
                    (rect.x + rect.width + pad).ceil(),
                    (rect.y + rect.height + pad).ceil(),
                ];
                let b = if cur_xf.is_none() {
                    let vis = [dx, dy, dx + vp_w, dy + vp_h];
                    let clipped = intersect_rect(raw_b, vis);
                    if clipped[2] <= clipped[0] || clipped[3] <= clipped[1] {
                        continue;
                    }
                    clipped
                } else {
                    raw_b
                };
                let tw = (b[2] - b[0]).ceil() as u32;
                let th = (b[3] - b[1]).ceil() as u32;
                if tw == 0 || th == 0 {
                    continue;
                }
                if tw > 2048 || th > 2048 {
                    return None;
                }
                let tile_hash =
                    hash_text_or_replaced_tile(item, rect.x - b[0], rect.y - b[1], tw, th);
                let key = TexKey::Tile {
                    hash: tile_hash,
                    width: tw,
                    height: th,
                };
                let bind_group = if let Some(bg) = renderer.tex_cache.get_bind_group(key) {
                    bg
                } else {
                    let mut tile = Canvas::new_transparent(tw as usize, th as usize);
                    execute_band(std::slice::from_ref(item), fonts, &mut tile, b[0], b[1]);
                    renderer.tex_cache.ensure_tile(
                        &renderer.device,
                        &renderer.queue,
                        &renderer.tex_sample_bgl,
                        &renderer.nearest_sampler,
                        tile_hash,
                        tw,
                        th,
                        &tile.data,
                    )?
                };
                let draw_rect = Rect {
                    x: b[0],
                    y: b[1],
                    width: tw as f32,
                    height: th as f32,
                };
                if let Some(u) = build_textured_uniform(
                    &draw_rect,
                    1.0,
                    true,
                    dx,
                    dy,
                    cur_xf,
                    &clip_stack,
                    None,
                    vp_w,
                    vp_h,
                ) {
                    let u_idx = arena.tex_uniforms.len();
                    arena.tex_uniforms.push(u);
                    ops.push(DrawOp::Textured { bind_group, u_idx });
                }
            }
        }
    }

    Some(CompiledBand { w, h, bg, ops })
}

pub(super) fn upload_arena(
    renderer: &mut GpuRenderer,
    arena: &mut BatchArena,
    max_w: u32,
    max_h: u32,
) -> bool {
    if renderer
        .targets
        .ensure_color(
            &renderer.device,
            &renderer.tex_sample_bgl,
            &renderer.linear_sampler,
            max_w,
            max_h,
        )
        .is_none()
    {
        return false;
    }
    let (target_cap_w, target_cap_h) = renderer.targets.color_dims();

    let blur_tex_dims = if arena.max_blur_w > 0 && arena.max_blur_h > 0 {
        let Some((bw, bh)) = renderer.targets.ensure_blur_pair(
            &renderer.device,
            &renderer.tex_sample_bgl,
            &renderer.linear_sampler,
            arena.max_blur_w,
            arena.max_blur_h,
        ) else {
            return false;
        };
        Some((bw, bh))
    } else {
        None
    };

    let vp_u = ViewportUniform {
        width: target_cap_w as f32,
        height: target_cap_h as f32,
        _pad0: 0.0,
        _pad1: 0.0,
    };
    renderer
        .queue
        .write_buffer(&renderer.vp_buf, 0, bytemuck::bytes_of(&vp_u));

    if !renderer.ensure_quad_capacity(arena.quads.len(), arena.stops.len()) {
        return false;
    }
    if !arena.quads.is_empty() {
        renderer
            .queue
            .write_buffer(&renderer.quad_buf, 0, bytemuck::cast_slice(&arena.quads));
    }
    if !arena.stops.is_empty() {
        renderer
            .queue
            .write_buffer(&renderer.stop_buf, 0, bytemuck::cast_slice(&arena.stops));
    }

    if !arena.tex_uniforms.is_empty() {
        if !renderer.ensure_tex_u_capacity(arena.tex_uniforms.len()) {
            return false;
        }
        let byte_len = arena.tex_uniforms.len() * UNIFORM_ALIGN;
        renderer.scratch_u8.clear();
        renderer.scratch_u8.resize(byte_len, 0);
        for (i, u) in arena.tex_uniforms.iter_mut().enumerate() {
            u.viewport[0] = target_cap_w as f32;
            u.viewport[1] = target_cap_h as f32;
            let bytes = bytemuck::bytes_of(u);
            renderer.scratch_u8[i * UNIFORM_ALIGN..i * UNIFORM_ALIGN + bytes.len()]
                .copy_from_slice(bytes);
        }
        renderer
            .queue
            .write_buffer(&renderer.tex_u_buf, 0, &renderer.scratch_u8);
    }

    if !arena.downsample_uniforms.is_empty() {
        let Some((bw, bh)) = blur_tex_dims else {
            return false;
        };
        if !renderer.ensure_downsample_u_capacity(arena.downsample_uniforms.len()) {
            return false;
        }
        let byte_len = arena.downsample_uniforms.len() * UNIFORM_ALIGN;
        renderer.scratch_u8.clear();
        renderer.scratch_u8.resize(byte_len, 0);
        for (i, u) in arena.downsample_uniforms.iter_mut().enumerate() {
            u.viewport = [
                bw as f32,
                bh as f32,
                target_cap_w as f32,
                target_cap_h as f32,
            ];
            let bytes = bytemuck::bytes_of(u);
            renderer.scratch_u8[i * UNIFORM_ALIGN..i * UNIFORM_ALIGN + bytes.len()]
                .copy_from_slice(bytes);
        }
        renderer
            .queue
            .write_buffer(&renderer.downsample_u_buf, 0, &renderer.scratch_u8);
    }

    if !arena.blur_uniforms.is_empty() {
        let Some((bw, bh)) = blur_tex_dims else {
            return false;
        };
        if !renderer.ensure_blur_u_capacity(arena.blur_uniforms.len()) {
            return false;
        }
        let byte_len = arena.blur_uniforms.len() * UNIFORM_ALIGN;
        renderer.scratch_u8.clear();
        renderer.scratch_u8.resize(byte_len, 0);
        for (i, u) in arena.blur_uniforms.iter_mut().enumerate() {
            if (u.params2[2] + 0.5) as u32 == 0 {
                u.viewport = [bw as f32, bh as f32, bw as f32, bh as f32];
            } else {
                u.viewport = [
                    target_cap_w as f32,
                    target_cap_h as f32,
                    bw as f32,
                    bh as f32,
                ];
            }
            let bytes = bytemuck::bytes_of(u);
            renderer.scratch_u8[i * UNIFORM_ALIGN..i * UNIFORM_ALIGN + bytes.len()]
                .copy_from_slice(bytes);
        }
        renderer
            .queue
            .write_buffer(&renderer.blur_u_buf, 0, &renderer.scratch_u8);
    }

    true
}

pub(super) fn encode_compiled_band(
    renderer: &mut GpuRenderer,
    encoder: &mut wgpu::CommandEncoder,
    band: &CompiledBand,
) -> bool {
    let (w, h) = (band.w, band.h);
    let mut first_pass = true;
    let mut op_idx = 0usize;
    while op_idx < band.ops.len() || first_pass {
        let Some((_, color_view)) = renderer.targets.color_tex_and_view() else {
            return false;
        };
        let load = if first_pass {
            wgpu::LoadOp::Clear(wgpu::Color {
                r: band.bg[0],
                g: band.bg[1],
                b: band.bg[2],
                a: band.bg[3],
            })
        } else {
            wgpu::LoadOp::Load
        };
        first_pass = false;

        let mut blur_hit = None;
        {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("diting_gpu.main_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rpass.set_scissor_rect(0, 0, w, h);

            while op_idx < band.ops.len() {
                match &band.ops[op_idx] {
                    DrawOp::Quads(range) => {
                        rpass.set_pipeline(&renderer.quad_pipeline);
                        rpass.set_bind_group(0, &renderer.quad_bg, &[]);
                        rpass.draw(0..6, range.clone());
                        op_idx += 1;
                    }
                    DrawOp::Textured { bind_group, u_idx }
                    | DrawOp::GpuCanvas { bind_group, u_idx } => {
                        let dyn_off = (*u_idx * UNIFORM_ALIGN) as u32;
                        rpass.set_pipeline(&renderer.textured_pipeline);
                        rpass.set_bind_group(0, &renderer.tex_u_bg, &[dyn_off]);
                        rpass.set_bind_group(1, bind_group, &[]);
                        rpass.draw(0..6, 0..1);
                        op_idx += 1;
                    }
                    DrawOp::BackdropBlur {
                        src_x,
                        src_y,
                        copy_w,
                        copy_h,
                        blur_w,
                        blur_h,
                        half_res,
                        ds_u_idx,
                        h_u_idx,
                        v_u_idx,
                    } => {
                        blur_hit = Some((
                            *src_x, *src_y, *copy_w, *copy_h, *blur_w, *blur_h, *half_res,
                            *ds_u_idx, *h_u_idx, *v_u_idx,
                        ));
                        op_idx += 1;
                        break;
                    }
                }
            }
        }

        if let Some((
            src_x,
            src_y,
            copy_w,
            copy_h,
            blur_w,
            blur_h,
            half_res,
            ds_u_idx,
            h_u_idx,
            v_u_idx,
        )) = blur_hit
        {
            let Some((
                color_tex,
                color_view,
                color_linear_bg,
                blur_src_tex,
                blur_src_view,
                blur_src_bg,
                blur_tmp_view,
                blur_tmp_bg,
            )) = renderer.targets.blur_and_color()
            else {
                return false;
            };

            if half_res && let Some(ds_idx) = ds_u_idx {
                let mut dspass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("diting_gpu.blur_downsample"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: blur_src_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                dspass.set_scissor_rect(0, 0, blur_w, blur_h);
                dspass.set_pipeline(&renderer.downsample_pipeline);
                dspass.set_bind_group(
                    0,
                    &renderer.downsample_u_bg,
                    &[(ds_idx * UNIFORM_ALIGN) as u32],
                );
                dspass.set_bind_group(1, color_linear_bg, &[]);
                dspass.draw(0..6, 0..1);
            } else {
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: color_tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d {
                            x: src_x,
                            y: src_y,
                            z: 0,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyTextureInfo {
                        texture: blur_src_tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::Extent3d {
                        width: copy_w,
                        height: copy_h,
                        depth_or_array_layers: 1,
                    },
                );
            }

            {
                let mut hpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("diting_gpu.blur_h"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: blur_tmp_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                hpass.set_scissor_rect(0, 0, blur_w, blur_h);
                hpass.set_pipeline(&renderer.blur_h_pipeline);
                hpass.set_bind_group(0, &renderer.blur_u_bg, &[(h_u_idx * UNIFORM_ALIGN) as u32]);
                hpass.set_bind_group(1, blur_src_bg, &[]);
                hpass.draw(0..6, 0..1);
            }

            {
                let mut vpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("diting_gpu.blur_v"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: color_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                vpass.set_scissor_rect(0, 0, w, h);
                vpass.set_pipeline(&renderer.blur_v_pipeline);
                vpass.set_bind_group(0, &renderer.blur_u_bg, &[(v_u_idx * UNIFORM_ALIGN) as u32]);
                vpass.set_bind_group(1, blur_tmp_bg, &[]);
                vpass.draw(0..6, 0..1);
            }
        }
    }
    true
}

/// Render `items` onto `out` on the GPU. Returns `true` when rendered cleanly,
/// or `false` to fall back seamlessly to the CPU rasterizer.
pub(crate) fn render_band_gpu(
    renderer: &mut GpuRenderer,
    items: &[PaintItem],
    fonts: &FontBook,
    out: &mut Canvas,
    dx: f32,
    dy: f32,
) -> bool {
    let (w, h) = (out.width as u32, out.height as u32);
    let Some(min_bytes) = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))
    else {
        return false;
    };
    if w == 0 || h == 0 || out.data.len() < min_bytes {
        return false;
    }
    renderer.tex_cache.begin_frame();
    let bg_u8 = [out.data[0], out.data[1], out.data[2], out.data[3]];
    let mut arena = BatchArena::default();
    let Some(band) = compile_band_into(renderer, &mut arena, items, fonts, bg_u8, w, h, dx, dy)
    else {
        return false;
    };
    if !upload_arena(renderer, &mut arena, w, h) {
        return false;
    }
    let mut encoder = renderer
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("diting_gpu.band_encoder"),
        });
    if !encode_compiled_band(renderer, &mut encoder, &band) {
        return false;
    }
    let Some(padded_bpr) =
        renderer
            .targets
            .encode_copy_to_readback(&renderer.device, &mut encoder, w, h)
    else {
        return false;
    };
    renderer.queue.submit(Some(encoder.finish()));
    renderer
        .targets
        .finish_readback(&renderer.device, w, h, padded_bpr, &mut out.data)
}
