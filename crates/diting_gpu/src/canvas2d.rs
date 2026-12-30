//! GPU-resident HTML5 Canvas 2D backing store (`GpuCanvasPool`) and batched
//! draw command execution directly into VRAM textures.
//!
//! Eliminates full-canvas CPU fills and multi-megabyte CPU↔VRAM pixel copies
//! on animating `<canvas>` games (`fillRect`, `clearRect`, `strokeRect`, filled
//! circles/ellipses via `arc`/`ellipse`, and small `fillText` glyph tiles).
//! Page compositing binds the VRAM texture directly in `TEXTURED_WGSL` with
//! zero upload, while `getImageData`/`toDataURL`/CPU-fallback read back on
//! demand.

use std::ops::Range;

use rustc_hash::FxHashMap;

use crate::context::{GpuRenderer, UNIFORM_ALIGN};
use crate::target::{TARGET_FORMAT, aligned_bytes_per_row};
use crate::types::{
    FLAG_ALLOW_ZERO_ALPHA, FLAG_HAS_XF, QUAD_KIND_BORDER, QUAD_KIND_SOLID, QuadInstance,
    TexturedUniform, ViewportUniform,
};

const MAX_GPU_CANVASES: usize = 32;
const MAX_GPU_CANVAS_VRAM_BYTES: usize = 64 * 1024 * 1024;

/// One batched Canvas 2D operation executed directly on a VRAM render target.
#[derive(Clone, Debug)]
pub enum Canvas2dCmd {
    /// Clear the entire canvas to transparent black (`LoadOp::Clear`).
    ClearAll,
    /// Clear an axis-aligned pixel rectangle `[x0..x1, y0..y1]` to transparent
    /// black (uses `BlendState::REPLACE` or full clear when covering the canvas).
    ClearRect { x: f32, y: f32, w: f32, h: f32 },
    /// Solid (optionally affine-transformed) rectangle fill.
    FillRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: [u8; 4],
        xf: Option<[f32; 6]>,
    },
    /// Solid circle / ellipse / rounded-rect fill rendered via exact 2D SDF quad.
    FillRounded {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rx: f32,
        ry: f32,
        color: [u8; 4],
        xf: Option<[f32; 6]>,
    },
    /// Axis-aligned or affine stroked rectangle ring.
    StrokeRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        line_width: f32,
        color: [u8; 4],
        xf: Option<[f32; 6]>,
    },
    /// Composite a small pre-rasterized RGBA8 tile (e.g. `fillText` glyph run)
    /// onto the GPU canvas texture.
    BlitRgba {
        x: f32,
        y: f32,
        w: u32,
        h: u32,
        alpha: f32,
        premul: bool,
        rgba: Vec<u8>,
    },
}

pub(crate) struct GpuCanvasEntry {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub bind_group: wgpu::BindGroup,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub initialized: bool,
    pub last_used: u64,
}

pub(crate) struct GpuCanvasPool {
    entries: FxHashMap<u64, GpuCanvasEntry>,
    total_bytes: usize,
    tick: u64,
}

impl GpuCanvasPool {
    pub(crate) fn new() -> Self {
        Self {
            entries: FxHashMap::default(),
            total_bytes: 0,
            tick: 0,
        }
    }

    pub(crate) fn remove(&mut self, id: u64) {
        if let Some(removed) = self.entries.remove(&id) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        }
    }

    pub(crate) fn get_bind_group(&mut self, id: u64) -> Option<wgpu::BindGroup> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let e = self.entries.get_mut(&id)?;
        if !e.initialized {
            return None;
        }
        e.last_used = tick;
        Some(e.bind_group.clone())
    }

    pub(crate) fn get(&self, id: u64) -> Option<&GpuCanvasEntry> {
        self.entries.get(&id)
    }

    pub(crate) fn get_initialized(&self, id: u64) -> Option<&GpuCanvasEntry> {
        self.entries.get(&id).filter(|e| e.initialized)
    }

    pub(crate) fn mark_initialized(&mut self, id: u64) {
        self.tick = self.tick.wrapping_add(1);
        if let Some(e) = self.entries.get_mut(&id) {
            e.initialized = true;
            e.last_used = self.tick;
        }
    }

    /// Ensure VRAM backing exists for `id`. Returns `(freshly_alloc, needs_init)`.
    pub(crate) fn ensure(
        &mut self,
        device: &wgpu::Device,
        tex_sample_bgl: &wgpu::BindGroupLayout,
        nearest_sampler: &wgpu::Sampler,
        id: u64,
        width: u32,
        height: u32,
    ) -> Option<(bool, bool)> {
        let max_dim = device.limits().max_texture_dimension_2d;
        if id == 0 || width == 0 || height == 0 || width > max_dim || height > max_dim {
            return None;
        }
        let bytes = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if bytes > MAX_GPU_CANVAS_VRAM_BYTES {
            return None;
        }
        let needs_alloc = match self.entries.get(&id) {
            Some(e) => e.width != width || e.height != height,
            None => true,
        };
        if needs_alloc {
            self.remove(id);
            while self.entries.len() >= MAX_GPU_CANVASES
                || self.total_bytes.saturating_add(bytes) > MAX_GPU_CANVAS_VRAM_BYTES
            {
                let Some((&oldest_id, _)) = self.entries.iter().min_by_key(|(_, e)| e.last_used)
                else {
                    break;
                };
                self.remove(oldest_id);
            }
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("diting_gpu.canvas2d"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: TARGET_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("diting_gpu.canvas2d_bg"),
                layout: tex_sample_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(nearest_sampler),
                    },
                ],
            });
            self.tick = self.tick.wrapping_add(1);
            self.total_bytes = self.total_bytes.saturating_add(bytes);
            self.entries.insert(
                id,
                GpuCanvasEntry {
                    texture,
                    view,
                    bind_group,
                    width,
                    height,
                    bytes,
                    initialized: false,
                    last_used: self.tick,
                },
            );
            return Some((true, true));
        }
        self.tick = self.tick.wrapping_add(1);
        let entry = self.entries.get_mut(&id)?;
        entry.last_used = self.tick;
        Some((false, !entry.initialized))
    }
}

enum C2dDrawStep {
    Quads(Range<u32>),
    ClearQuad(u32),
    Tile {
        bind_group: wgpu::BindGroup,
        u_idx: usize,
    },
}

#[inline]
fn color_norm(c: [u8; 4]) -> [f32; 4] {
    [
        f32::from(c[0]) / 255.0,
        f32::from(c[1]) / 255.0,
        f32::from(c[2]) / 255.0,
        f32::from(c[3]) / 255.0,
    ]
}

fn mat_inv_32(m: [f32; 6]) -> Option<([f32; 4], [f32; 4])> {
    let det = f64::from(m[0]) * f64::from(m[3]) - f64::from(m[1]) * f64::from(m[2]);
    if !det.is_finite() || det.abs() < 1e-9 {
        return None;
    }
    let ia = f64::from(m[3]) / det;
    let ib = -f64::from(m[1]) / det;
    let ic = -f64::from(m[2]) / det;
    let id = f64::from(m[0]) / det;
    let ie = -(ia * f64::from(m[4]) + ic * f64::from(m[5]));
    let if_ = -(ib * f64::from(m[4]) + id * f64::from(m[5]));
    Some((
        [ia as f32, ib as f32, ic as f32, id as f32],
        [ie as f32, if_ as f32, 0.0, 0.0],
    ))
}

fn mapped_bbox(m: [f32; 6], x: f32, y: f32, w: f32, h: f32) -> [f32; 4] {
    let pts = [
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]),
        (
            m[0] * (x + w) + m[2] * y + m[4],
            m[1] * (x + w) + m[3] * y + m[5],
        ),
        (
            m[0] * x + m[2] * (y + h) + m[4],
            m[1] * x + m[3] * (y + h) + m[5],
        ),
        (
            m[0] * (x + w) + m[2] * (y + h) + m[4],
            m[1] * (x + w) + m[3] * (y + h) + m[5],
        ),
    ];
    let x0 = pts.iter().map(|p| p.0).fold(f32::MAX, f32::min).floor();
    let y0 = pts.iter().map(|p| p.1).fold(f32::MAX, f32::min).floor();
    let x1 = pts.iter().map(|p| p.0).fold(f32::MIN, f32::max).ceil();
    let y1 = pts.iter().map(|p| p.1).fold(f32::MIN, f32::max).ceil();
    [x0, y0, x1, y1]
}

fn clamp_box(r: [f32; 4], cw: f32, ch: f32) -> Option<[f32; 4]> {
    let out = [r[0].max(0.0), r[1].max(0.0), r[2].min(cw), r[3].min(ch)];
    (out[2] > out[0] && out[3] > out[1]).then_some(out)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn make_quad(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rx: f32,
    ry: f32,
    color: [f32; 4],
    extra0: [f32; 4],
    kind: u32,
    xf: Option<[f32; 6]>,
    cw: f32,
    ch: f32,
) -> Option<QuadInstance> {
    if ![x, y, w, h, rx, ry, cw, ch].iter().all(|v| v.is_finite())
        || w <= 0.0
        || h <= 0.0
        || cw <= 0.0
        || ch <= 0.0
    {
        return None;
    }
    let rx = rx.max(0.0);
    let ry = ry.max(0.0);
    let (screen_rect, local_rect, inv_xf_0, inv_xf_1, flags) = if let Some(m) = xf {
        if !m.iter().all(|v| v.is_finite()) {
            return None;
        }
        let (inv0, inv1) = mat_inv_32(m)?;
        if !inv0.iter().all(|v| v.is_finite()) || !inv1.iter().all(|v| v.is_finite()) {
            return None;
        }
        let bbox = mapped_bbox(m, x, y, w, h);
        if !bbox.iter().all(|v| v.is_finite()) {
            return None;
        }
        let sb = clamp_box(bbox, cw, ch)?;
        (sb, [x, y, w, h], inv0, inv1, FLAG_HAS_XF)
    } else {
        let lx = x.round();
        let ly = y.round();
        let lw = w.round();
        let lh = h.round();
        if !lx.is_finite()
            || !ly.is_finite()
            || !lw.is_finite()
            || !lh.is_finite()
            || lw <= 0.0
            || lh <= 0.0
        {
            return None;
        }
        let x1 = lx + lw;
        let y1 = ly + lh;
        if !x1.is_finite() || !y1.is_finite() {
            return None;
        }
        let sb = clamp_box([lx, ly, x1, y1], cw, ch)?;
        (sb, [lx, ly, lw, lh], [1.0, 0.0, 0.0, 1.0], [0.0; 4], 0)
    };
    let max_rx = (local_rect[2] * 0.5).max(0.0);
    let max_ry = (local_rect[3] * 0.5).max(0.0);
    if !max_rx.is_finite() || !max_ry.is_finite() {
        return None;
    }
    let rx = rx.clamp(0.0, max_rx);
    let ry = ry.clamp(0.0, max_ry);
    Some(QuadInstance {
        screen_rect,
        local_rect,
        radii_top: [rx, ry, rx, ry],
        radii_bot: [rx, ry, rx, ry],
        color,
        clip_rect: [0.0, 0.0, cw, ch],
        clip_radii_top: [0.0; 4],
        clip_radii_bot: [0.0; 4],
        inv_xf_0,
        inv_xf_1,
        extra0,
        meta: [kind, 0, 0, flags],
    })
}

fn hash_rgba_tile(w: u32, h: u32, rgba: &[u8]) -> u64 {
    let mut h64 = 0xc2d0_711e_55aa_0001u64 ^ (u64::from(w) << 32) ^ u64::from(h);
    let (chunks, rem) = rgba.as_chunks::<8>();
    for c in chunks {
        h64 = h64.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ u64::from_le_bytes(*c);
        h64 ^= h64 >> 27;
    }
    if !rem.is_empty() {
        let mut arr = [0u8; 8];
        arr[..rem.len()].copy_from_slice(rem);
        h64 = h64.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ u64::from_le_bytes(arr);
    }
    h64
}

/// Execute a batch of Canvas 2D draw commands onto VRAM canvas `id` (`width × height`).
pub(crate) fn execute_canvas2d_gpu(
    renderer: &mut GpuRenderer,
    id: u64,
    width: u32,
    height: u32,
    cmds: &[Canvas2dCmd],
) -> bool {
    let Some((freshly_alloc, needs_init)) = renderer.canvases.ensure(
        &renderer.device,
        &renderer.tex_sample_bgl,
        &renderer.nearest_sampler,
        id,
        width,
        height,
    ) else {
        return false;
    };
    if cmds.is_empty() && !needs_init {
        return true;
    }

    renderer.tex_cache.begin_frame();
    let ok = execute_canvas2d_gpu_inner(renderer, id, width, height, cmds, needs_init);
    if ok {
        renderer.canvases.mark_initialized(id);
    } else if freshly_alloc {
        // Never leave a freshly allocated uninitialized canvas entry behind
        // for a later `LoadOp::Load` pass to composite garbage VRAM.
        renderer.canvases.remove(id);
    }
    ok
}

fn execute_canvas2d_gpu_inner(
    renderer: &mut GpuRenderer,
    id: u64,
    width: u32,
    height: u32,
    cmds: &[Canvas2dCmd],
    needs_init: bool,
) -> bool {
    let (cw, ch) = (width as f32, height as f32);
    // Find the last full-canvas clear so earlier overwritten commands are dropped.
    let mut start_idx = 0usize;
    let mut clear_color: Option<wgpu::Color> = needs_init.then_some(wgpu::Color::TRANSPARENT);
    for (i, cmd) in cmds.iter().enumerate() {
        match cmd {
            Canvas2dCmd::ClearAll => {
                start_idx = i + 1;
                clear_color = Some(wgpu::Color::TRANSPARENT);
            }
            Canvas2dCmd::ClearRect { x, y, w, h }
                if [x, y, w, h].iter().all(|v| v.is_finite())
                    && *x <= 0.0
                    && *y <= 0.0
                    && *x + *w >= cw
                    && *y + *h >= ch =>
            {
                start_idx = i + 1;
                clear_color = Some(wgpu::Color::TRANSPARENT);
            }
            Canvas2dCmd::FillRect {
                x,
                y,
                w,
                h,
                color,
                xf: None,
            } if color[3] == 255
                && [x, y, w, h].iter().all(|v| v.is_finite())
                && *x <= 0.0
                && *y <= 0.0
                && *x + *w >= cw
                && *y + *h >= ch =>
            {
                start_idx = i + 1;
                clear_color = Some(wgpu::Color {
                    r: f64::from(color[0]) / 255.0,
                    g: f64::from(color[1]) / 255.0,
                    b: f64::from(color[2]) / 255.0,
                    a: 1.0,
                });
            }
            _ => {}
        }
    }

    let mut quads: Vec<QuadInstance> = Vec::new();
    let mut tex_uniforms: Vec<TexturedUniform> = Vec::new();
    let mut steps: Vec<C2dDrawStep> = Vec::new();

    let push_quad =
        |quads: &mut Vec<QuadInstance>, steps: &mut Vec<C2dDrawStep>, q: QuadInstance| {
            let idx = quads.len() as u32;
            quads.push(q);
            if let Some(C2dDrawStep::Quads(range)) = steps.last_mut()
                && range.end == idx
            {
                range.end = idx + 1;
                return;
            }
            steps.push(C2dDrawStep::Quads(idx..idx + 1));
        };

    for cmd in &cmds[start_idx..] {
        match cmd {
            Canvas2dCmd::ClearAll => {}
            Canvas2dCmd::ClearRect { x, y, w, h } => {
                if let Some(mut q) = make_quad(
                    *x,
                    *y,
                    *w,
                    *h,
                    0.0,
                    0.0,
                    [0.0, 0.0, 0.0, 0.0],
                    [0.0; 4],
                    QUAD_KIND_SOLID,
                    None,
                    cw,
                    ch,
                ) {
                    q.meta[3] |= FLAG_ALLOW_ZERO_ALPHA;
                    let idx = quads.len() as u32;
                    quads.push(q);
                    steps.push(C2dDrawStep::ClearQuad(idx));
                }
            }
            Canvas2dCmd::FillRect {
                x,
                y,
                w,
                h,
                color,
                xf,
            } => {
                if color[3] == 0 {
                    continue;
                }
                if let Some(q) = make_quad(
                    *x,
                    *y,
                    *w,
                    *h,
                    0.0,
                    0.0,
                    color_norm(*color),
                    [0.0; 4],
                    QUAD_KIND_SOLID,
                    *xf,
                    cw,
                    ch,
                ) {
                    push_quad(&mut quads, &mut steps, q);
                }
            }
            Canvas2dCmd::FillRounded {
                x,
                y,
                w,
                h,
                rx,
                ry,
                color,
                xf,
            } => {
                if color[3] == 0 {
                    continue;
                }
                if let Some(q) = make_quad(
                    *x,
                    *y,
                    *w,
                    *h,
                    *rx,
                    *ry,
                    color_norm(*color),
                    [0.0; 4],
                    QUAD_KIND_SOLID,
                    *xf,
                    cw,
                    ch,
                ) {
                    push_quad(&mut quads, &mut steps, q);
                }
            }
            Canvas2dCmd::StrokeRect {
                x,
                y,
                w,
                h,
                line_width,
                color,
                xf,
            } => {
                if color[3] == 0 || !line_width.is_finite() || *line_width <= 0.0 {
                    continue;
                }
                let rad = (line_width.max(1.0) * 0.5).round().max(1.0);
                let bw = rad * 2.0;
                if let Some(q) = make_quad(
                    *x - rad,
                    *y - rad,
                    *w + bw,
                    *h + bw,
                    0.0,
                    0.0,
                    color_norm(*color),
                    [bw, bw, bw, bw],
                    QUAD_KIND_BORDER,
                    *xf,
                    cw,
                    ch,
                ) {
                    push_quad(&mut quads, &mut steps, q);
                }
            }
            Canvas2dCmd::BlitRgba {
                x,
                y,
                w,
                h,
                alpha,
                premul,
                rgba,
            } => {
                if *w == 0
                    || *h == 0
                    || !x.is_finite()
                    || !y.is_finite()
                    || !alpha.is_finite()
                    || *alpha <= 0.0
                {
                    continue;
                }
                let Some(need_bytes) = (*w as usize)
                    .checked_mul(*h as usize)
                    .and_then(|px| px.checked_mul(4))
                else {
                    return false;
                };
                if rgba.len() < need_bytes {
                    continue;
                }
                let tile_hash = hash_rgba_tile(*w, *h, &rgba[..need_bytes]);
                let Some(bind_group) = renderer.tex_cache.ensure_tile(
                    &renderer.device,
                    &renderer.queue,
                    &renderer.tex_sample_bgl,
                    &renderer.nearest_sampler,
                    tile_hash,
                    *w,
                    *h,
                    &rgba[..need_bytes],
                ) else {
                    return false;
                };
                let lx = x.round();
                let ly = y.round();
                let lw = *w as f32;
                let lh = *h as f32;
                let Some(sb) = clamp_box([lx, ly, lx + lw, ly + lh], cw, ch) else {
                    continue;
                };
                let flags = if *premul { 4.0f32 } else { 0.0f32 };
                let u_idx = tex_uniforms.len();
                tex_uniforms.push(TexturedUniform {
                    viewport: [cw, ch, alpha.clamp(0.0, 1.0), flags],
                    screen_rect: sb,
                    local_rect: [lx, ly, lw, lh],
                    clip_rect: [0.0, 0.0, cw, ch],
                    clip_radii_top: [0.0; 4],
                    clip_radii_bot: [0.0; 4],
                    inv_xf_0: [1.0, 0.0, 0.0, 1.0],
                    inv_xf_1: [0.0; 4],
                });
                steps.push(C2dDrawStep::Tile { bind_group, u_idx });
            }
        }
    }

    let vp_u = ViewportUniform {
        width: cw,
        height: ch,
        _pad0: 0.0,
        _pad1: 0.0,
    };
    renderer
        .queue
        .write_buffer(&renderer.vp_buf, 0, bytemuck::bytes_of(&vp_u));

    if !quads.is_empty() {
        if !renderer.ensure_quad_capacity(quads.len(), 1) {
            return false;
        }
        renderer
            .queue
            .write_buffer(&renderer.quad_buf, 0, bytemuck::cast_slice(&quads));
    }
    if !tex_uniforms.is_empty() {
        if !renderer.ensure_tex_u_capacity(tex_uniforms.len()) {
            return false;
        }
        let byte_len = tex_uniforms.len() * UNIFORM_ALIGN;
        renderer.scratch_u8.clear();
        renderer.scratch_u8.resize(byte_len, 0);
        for (i, u) in tex_uniforms.iter().enumerate() {
            let bytes = bytemuck::bytes_of(u);
            renderer.scratch_u8[i * UNIFORM_ALIGN..i * UNIFORM_ALIGN + bytes.len()]
                .copy_from_slice(bytes);
        }
        renderer
            .queue
            .write_buffer(&renderer.tex_u_buf, 0, &renderer.scratch_u8);
    }

    let mut encoder = renderer
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("diting_gpu.canvas2d_encoder"),
        });

    let Some(entry) = renderer.canvases.get(id) else {
        return false;
    };
    let load = match clear_color {
        Some(c) => wgpu::LoadOp::Clear(c),
        None => wgpu::LoadOp::Load,
    };
    {
        let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("diting_gpu.canvas2d_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &entry.view,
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
        rpass.set_scissor_rect(0, 0, width, height);
        for step in &steps {
            match step {
                C2dDrawStep::Quads(range) => {
                    rpass.set_pipeline(&renderer.quad_pipeline);
                    rpass.set_bind_group(0, &renderer.quad_bg, &[]);
                    rpass.draw(0..6, range.clone());
                }
                C2dDrawStep::ClearQuad(idx) => {
                    let q = &quads[*idx as usize];
                    let x0 = q.screen_rect[0].max(0.0) as u32;
                    let y0 = q.screen_rect[1].max(0.0) as u32;
                    let x1 = q.screen_rect[2].min(cw) as u32;
                    let y1 = q.screen_rect[3].min(ch) as u32;
                    if x1 > x0 && y1 > y0 {
                        rpass.set_pipeline(&renderer.quad_replace_pipeline);
                        rpass.set_bind_group(0, &renderer.quad_bg, &[]);
                        rpass.draw(0..6, *idx..(*idx + 1));
                    }
                }
                C2dDrawStep::Tile { bind_group, u_idx } => {
                    let dyn_off = (*u_idx * UNIFORM_ALIGN) as u32;
                    rpass.set_pipeline(&renderer.textured_pipeline);
                    rpass.set_bind_group(0, &renderer.tex_u_bg, &[dyn_off]);
                    rpass.set_bind_group(1, bind_group, &[]);
                    rpass.draw(0..6, 0..1);
                }
            }
        }
    }

    renderer.queue.submit(Some(encoder.finish()));
    true
}

/// Read back the VRAM Canvas 2D texture `id` into a tightly-packed RGBA8 Vec
/// (used on demand for `getImageData`, `toDataURL`, `toBlob`, or CPU fallback).
pub(crate) fn readback_canvas2d_gpu(
    renderer: &mut GpuRenderer,
    id: u64,
) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height) = {
        let e = renderer.canvases.get_initialized(id)?;
        (e.width, e.height)
    };
    let out_len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    let padded_bpr = aligned_bytes_per_row(width);
    let total = u64::from(padded_bpr).checked_mul(u64::from(height))?;
    renderer
        .targets
        .ensure_readback_bytes(&renderer.device, total)?;
    let mut encoder = renderer
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("diting_gpu.canvas2d_readback"),
        });
    let entry = renderer.canvases.get_initialized(id)?;
    if !renderer.targets.encode_copy_region_to_readback(
        &mut encoder,
        &entry.texture,
        0,
        0,
        width,
        height,
        0,
        padded_bpr,
    ) {
        return None;
    }
    renderer.queue.submit(Some(encoder.finish()));
    let mut out = vec![0u8; out_len];
    if !renderer
        .targets
        .finish_readback(&renderer.device, width, height, padded_bpr, &mut out)
    {
        return None;
    }
    Some((width, height, out))
}
