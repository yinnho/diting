//! WebGL2 GPU command stream executor, dynamic-offset UBO arena, render-pass
//! coalescing, split-encoder hazard barrier, and on-demand VRAM readback.

use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::cache::{
    BlendKey, CompiledShaderEntry, PipelineKey, VertexAttrKey, VertexBufLayoutKey, gl_blend_factor,
    gl_blend_op, gl_compare_func, gl_topology,
};
use super::glsl_reflect::{AttribScalarKind, SamplerDim};
use super::resources::{
    DEPTH_FORMAT, FboAttachment, GpuBuffer, GpuRenderbuffer, GpuTexture, WebGlContextGpu,
    direct_vertex_format, gl_type_byte_size, map_gl_texture_format,
};
use super::types::{WebGlCmd, WebGlDrawState};
use super::{UBO_BINDING_SIZE, WebGlPool};
use crate::context::{GpuRenderer, UNIFORM_ALIGN};
use crate::target::{TARGET_FORMAT, aligned_bytes_per_row};

enum BoundVertexBuf {
    CtxBuf { buf_id: u32, offset: u64 },
    Owned { buf: Arc<wgpu::Buffer>, offset: u64 },
}

enum DrawKind {
    Arrays {
        first: u32,
        count: u32,
        instance_count: u32,
    },
    Elements {
        ebo_id: u32,
        owned_idx_buf: Option<Arc<wgpu::Buffer>>,
        index_format: wgpu::IndexFormat,
        offset: u64,
        count: u32,
        instance_count: u32,
    },
}

struct RecordedDraw {
    pipeline: Arc<wgpu::RenderPipeline>,
    vs_ubo_off: u32,
    fs_ubo_off: u32,
    tex_bg: Option<wgpu::BindGroup>,
    vbufs: Vec<BoundVertexBuf>,
    viewport: [f32; 4],
    scissor: [u32; 4],
    blend_color: [f64; 4],
    kind: DrawKind,
}

struct RecordedPass {
    fbo_id: u32,
    color_clear: Option<wgpu::Color>,
    depth_clear: Option<f32>,
    draws: Vec<RecordedDraw>,
}

#[derive(Default)]
struct PendingBatch {
    passes: Vec<RecordedPass>,
    ubo_bytes: Vec<u8>,
    used_bufs: FxHashSet<u32>,
    used_texs: FxHashSet<u32>,
    used_rbs: FxHashSet<u32>,
    used_fbos: FxHashSet<u32>,
}

impl PendingBatch {
    fn is_empty(&self) -> bool {
        self.passes.is_empty()
    }

    fn alloc_ubo_slice(&mut self, data: &[u8]) -> u32 {
        let off = self.ubo_bytes.len();
        debug_assert!(off.is_multiple_of(UNIFORM_ALIGN));
        let aligned = data.len().max(16).div_ceil(UNIFORM_ALIGN) * UNIFORM_ALIGN;
        self.ubo_bytes.resize(off + aligned, 0);
        let copy_len = data.len().min(UBO_BINDING_SIZE as usize);
        self.ubo_bytes[off..off + copy_len].copy_from_slice(&data[..copy_len]);
        off as u32
    }

    fn clear(&mut self) {
        self.passes.clear();
        self.ubo_bytes.clear();
        self.used_bufs.clear();
        self.used_texs.clear();
        self.used_rbs.clear();
        self.used_fbos.clear();
    }
}

struct ResolvedTarget {
    fb_w: u32,
    fb_h: u32,
    is_default: bool,
    color_format: Option<wgpu::TextureFormat>,
    depth_format: Option<wgpu::TextureFormat>,
    color_tex_id: Option<u32>,
    depth_tex_id: Option<u32>,
    depth_rb_id: Option<u32>,
}

fn resolve_target(ctx: &WebGlContextGpu, fbo_id: u32) -> Option<ResolvedTarget> {
    if fbo_id == 0 {
        ctx.color_view.as_ref()?;
        return Some(ResolvedTarget {
            fb_w: ctx.width,
            fb_h: ctx.height,
            is_default: true,
            color_format: Some(TARGET_FORMAT),
            depth_format: Some(DEPTH_FORMAT),
            color_tex_id: None,
            depth_tex_id: None,
            depth_rb_id: None,
        });
    }
    let fbo = ctx.framebuffers.get(&fbo_id)?;
    let mut fb_w = 0u32;
    let mut fb_h = 0u32;
    let mut color_format = None;
    let mut color_tex_id = None;
    if let Some(att) = fbo.color0 {
        match att {
            FboAttachment::Texture { tex_id, .. } => {
                if let Some(t) = ctx.textures.get(&tex_id)
                    && t.view.is_some()
                {
                    fb_w = t.width;
                    fb_h = t.height;
                    color_format = Some(t.format);
                    color_tex_id = Some(tex_id);
                }
            }
            FboAttachment::Renderbuffer { rb_id } => {
                if let Some(rb) = ctx.renderbuffers.get(&rb_id) {
                    fb_w = rb.width;
                    fb_h = rb.height;
                    color_format = Some(rb.format);
                }
            }
        }
    }
    let mut depth_format = None;
    let mut depth_tex_id = None;
    let mut depth_rb_id = None;
    if let Some(att) = fbo.depth {
        match att {
            FboAttachment::Texture { tex_id, .. } => {
                if let Some(t) = ctx.textures.get(&tex_id)
                    && t.view.is_some()
                {
                    if fb_w == 0 {
                        fb_w = t.width;
                        fb_h = t.height;
                    }
                    depth_format = Some(t.format);
                    depth_tex_id = Some(tex_id);
                }
            }
            FboAttachment::Renderbuffer { rb_id } => {
                if let Some(rb) = ctx.renderbuffers.get(&rb_id) {
                    if fb_w == 0 {
                        fb_w = rb.width;
                        fb_h = rb.height;
                    }
                    depth_format = Some(rb.format);
                    depth_rb_id = Some(rb_id);
                }
            }
        }
    }
    if fb_w == 0 || fb_h == 0 || (color_format.is_none() && depth_format.is_none()) {
        return None;
    }
    Some(ResolvedTarget {
        fb_w,
        fb_h,
        is_default: false,
        color_format,
        depth_format,
        color_tex_id,
        depth_tex_id,
        depth_rb_id,
    })
}

fn flush_pending_batch(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pool: &mut WebGlPool,
    ctx_id: u64,
    batch: &mut PendingBatch,
) {
    if batch.is_empty() {
        return;
    }
    if !batch.ubo_bytes.is_empty() {
        let need = batch.ubo_bytes.len() as u64 + UBO_BINDING_SIZE;
        pool.ensure_ubo_arena(device, need);
        queue.write_buffer(&pool.ubo_buf, 0, &batch.ubo_bytes);
    }

    let Some(ctx) = pool.contexts.get_mut(&ctx_id) else {
        batch.clear();
        return;
    };

    // Ensure all referenced vertex & index buffers are uploaded to GPU before encoding.
    let buf_ids: Vec<u32> = batch.used_bufs.iter().copied().collect();
    for bid in buf_ids {
        if let Some(b) = ctx.buffers.get_mut(&bid) {
            let _ = b.ensure_gpu(device, queue);
        }
    }

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("diting_webgl.encoder"),
    });

    for pass in &batch.passes {
        let color_view: Option<&wgpu::TextureView> = if pass.fbo_id == 0 {
            ctx.color_view.as_ref()
        } else {
            ctx.framebuffers
                .get(&pass.fbo_id)
                .and_then(|f| f.color0)
                .and_then(|att| match att {
                    FboAttachment::Texture { tex_id, .. } => {
                        ctx.textures.get(&tex_id).and_then(|t| t.view.as_ref())
                    }
                    FboAttachment::Renderbuffer { rb_id } => {
                        ctx.renderbuffers.get(&rb_id).map(|rb| &rb.view)
                    }
                })
        };
        let depth_view: Option<&wgpu::TextureView> = if pass.fbo_id == 0 {
            ctx.depth_view.as_ref()
        } else {
            ctx.framebuffers
                .get(&pass.fbo_id)
                .and_then(|f| f.depth)
                .and_then(|att| match att {
                    FboAttachment::Texture { tex_id, .. } => {
                        ctx.textures.get(&tex_id).and_then(|t| t.view.as_ref())
                    }
                    FboAttachment::Renderbuffer { rb_id } => {
                        ctx.renderbuffers.get(&rb_id).map(|rb| &rb.view)
                    }
                })
        };
        if color_view.is_none() && depth_view.is_none() {
            continue;
        }

        let color_att = color_view.map(|view| wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: match pass.color_clear {
                    Some(c) => wgpu::LoadOp::Clear(c),
                    None => wgpu::LoadOp::Load,
                },
                store: wgpu::StoreOp::Store,
            },
        });
        let color_atts = color_att.as_ref().map(|a| [Some(a.clone())]);

        let has_stencil = if pass.fbo_id == 0 {
            true
        } else {
            ctx.framebuffers
                .get(&pass.fbo_id)
                .and_then(|f| f.depth)
                .is_some_and(|att| match att {
                    FboAttachment::Texture { tex_id, .. } => ctx
                        .textures
                        .get(&tex_id)
                        .is_some_and(|t| t.format == wgpu::TextureFormat::Depth24PlusStencil8),
                    FboAttachment::Renderbuffer { rb_id } => ctx
                        .renderbuffers
                        .get(&rb_id)
                        .is_some_and(|rb| rb.format == wgpu::TextureFormat::Depth24PlusStencil8),
                })
        };

        let depth_att = depth_view.map(|view| wgpu::RenderPassDepthStencilAttachment {
            view,
            depth_ops: Some(wgpu::Operations {
                load: match pass.depth_clear {
                    Some(d) => wgpu::LoadOp::Clear(d),
                    None => wgpu::LoadOp::Load,
                },
                store: wgpu::StoreOp::Store,
            }),
            stencil_ops: has_stencil.then_some(wgpu::Operations {
                load: wgpu::LoadOp::Load,
                store: wgpu::StoreOp::Store,
            }),
        });

        let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("diting_webgl.pass"),
            color_attachments: match &color_atts {
                Some(arr) => arr,
                None => &[],
            },
            depth_stencil_attachment: depth_att,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });

        for draw in &pass.draws {
            rpass.set_viewport(
                draw.viewport[0],
                draw.viewport[1],
                draw.viewport[2],
                draw.viewport[3],
                0.0,
                1.0,
            );
            rpass.set_scissor_rect(
                draw.scissor[0],
                draw.scissor[1],
                draw.scissor[2],
                draw.scissor[3],
            );
            rpass.set_blend_constant(wgpu::Color {
                r: draw.blend_color[0],
                g: draw.blend_color[1],
                b: draw.blend_color[2],
                a: draw.blend_color[3],
            });
            rpass.set_pipeline(&draw.pipeline);
            rpass.set_bind_group(0, &pool.ubo_bg, &[draw.vs_ubo_off, draw.fs_ubo_off]);
            if let Some(ref tbg) = draw.tex_bg {
                rpass.set_bind_group(1, tbg, &[]);
            }
            let mut vbuf_ok = true;
            for (slot, vb) in draw.vbufs.iter().enumerate() {
                match vb {
                    BoundVertexBuf::CtxBuf { buf_id, offset } => {
                        if let Some(gpu_b) =
                            ctx.buffers.get(buf_id).and_then(|b| b.gpu_buf.as_ref())
                        {
                            let off = (*offset).min(gpu_b.size().saturating_sub(4));
                            rpass.set_vertex_buffer(slot as u32, gpu_b.slice(off..));
                        } else {
                            vbuf_ok = false;
                            break;
                        }
                    }
                    BoundVertexBuf::Owned { buf, offset } => {
                        let off = (*offset).min(buf.size().saturating_sub(4));
                        rpass.set_vertex_buffer(slot as u32, buf.slice(off..));
                    }
                }
            }
            if !vbuf_ok {
                continue;
            }
            match &draw.kind {
                DrawKind::Arrays {
                    first,
                    count,
                    instance_count,
                } => {
                    rpass.draw(*first..first.saturating_add(*count), 0..*instance_count);
                }
                DrawKind::Elements {
                    ebo_id,
                    owned_idx_buf,
                    index_format,
                    offset,
                    count,
                    instance_count,
                } => {
                    if let Some(ob) = owned_idx_buf {
                        let off = (*offset).min(ob.size());
                        rpass.set_index_buffer(ob.slice(off..), *index_format);
                        rpass.draw_indexed(0..*count, 0, 0..*instance_count);
                    } else if let Some(gpu_b) =
                        ctx.buffers.get(ebo_id).and_then(|b| b.gpu_buf.as_ref())
                        && *offset < gpu_b.size()
                    {
                        rpass.set_index_buffer(gpu_b.slice(*offset..), *index_format);
                        rpass.draw_indexed(0..*count, 0, 0..*instance_count);
                    }
                }
            }
        }
    }

    queue.submit(Some(encoder.finish()));
    if batch.passes.iter().any(|p| p.fbo_id == 0) {
        ctx.initialized = true;
    }
    batch.clear();
}

/// Execute a batch of WebGL2 commands on context `ctx_id` (`width × height`).
pub(crate) fn execute_webgl_gpu(
    renderer: &mut GpuRenderer,
    ctx_id: u64,
    width: u32,
    height: u32,
    has_alpha: bool,
    cmds: &[WebGlCmd],
) -> bool {
    let device = &renderer.device;
    let queue = &renderer.queue;
    let pool = &mut renderer.webgl;

    let ctx = pool
        .contexts
        .entry(ctx_id)
        .or_insert_with(WebGlContextGpu::new);
    if !ctx.ensure_default_fb(
        device,
        &renderer.tex_sample_bgl,
        &renderer.nearest_sampler,
        width,
        height,
        has_alpha,
    ) {
        return false;
    }

    let mut batch = PendingBatch::default();

    for cmd in cmds {
        match cmd {
            WebGlCmd::BufferData { buf_id, data, .. } => {
                if batch.used_bufs.contains(buf_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                    ctx.buffers
                        .entry(*buf_id)
                        .or_insert_with(GpuBuffer::new)
                        .set_data(data.clone());
                }
            }
            WebGlCmd::BufferSubData {
                buf_id,
                offset,
                data,
            } => {
                if batch.used_bufs.contains(buf_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id)
                    && let Some(buf) = ctx.buffers.get_mut(buf_id)
                {
                    buf.sub_data(*offset as usize, data);
                }
            }
            WebGlCmd::DeleteBuffer { buf_id } => {
                if batch.used_bufs.contains(buf_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                    ctx.buffers.remove(buf_id);
                }
            }
            WebGlCmd::TexImage2D {
                tex_id,
                level,
                internal_format,
                width: tw,
                height: th,
                format,
                gl_type,
                unpack,
                pixels,
                ..
            } => {
                if batch.used_texs.contains(tex_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                    let tex = ctx.textures.entry(*tex_id).or_insert_with(GpuTexture::new);
                    let wfmt = map_gl_texture_format(*internal_format, *gl_type);
                    if *level == 0 {
                        let _ = tex.allocate(device, *tw, *th, 1, wfmt);
                    }
                    if let Some(px) = pixels.as_deref() {
                        tex.upload_rect(
                            queue, *level, 0, 0, *tw, *th, *format, *gl_type, *unpack, px,
                        );
                    }
                }
            }
            WebGlCmd::TexSubImage2D {
                tex_id,
                level,
                x,
                y,
                width: tw,
                height: th,
                format,
                gl_type,
                unpack,
                pixels,
                ..
            } => {
                if batch.used_texs.contains(tex_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id)
                    && let Some(tex) = ctx.textures.get_mut(tex_id)
                {
                    tex.upload_rect(
                        queue, *level, *x, *y, *tw, *th, *format, *gl_type, *unpack, pixels,
                    );
                }
            }
            WebGlCmd::TexStorage2D {
                tex_id,
                levels,
                internal_format,
                width: tw,
                height: th,
                ..
            } => {
                if batch.used_texs.contains(tex_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                    let tex = ctx.textures.entry(*tex_id).or_insert_with(GpuTexture::new);
                    let wfmt = map_gl_texture_format(*internal_format, 0x1401);
                    let _ = tex.allocate(device, *tw, *th, (*levels).max(1), wfmt);
                }
            }
            WebGlCmd::TexParameter {
                tex_id,
                pname,
                param,
            } => {
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                    let tex = ctx.textures.entry(*tex_id).or_insert_with(GpuTexture::new);
                    match *pname {
                        0x2801 => tex.min_filter = *param,
                        0x2800 => tex.mag_filter = *param,
                        0x2802 => tex.wrap_s = *param,
                        0x2803 => tex.wrap_t = *param,
                        0x884C => tex.compare_mode = *param,
                        0x884D => tex.compare_func = *param as u32,
                        _ => {}
                    }
                }
            }
            WebGlCmd::GenerateMipmap { tex_id } => {
                if batch.used_texs.contains(tex_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id)
                    && let Some(tex) = ctx.textures.get_mut(tex_id)
                {
                    tex.generate_mipmaps(device, queue);
                }
            }
            WebGlCmd::DeleteTexture { tex_id } => {
                if batch.used_texs.contains(tex_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                    ctx.textures.remove(tex_id);
                }
            }
            WebGlCmd::RenderbufferStorage {
                rb_id,
                internal_format,
                width: rw,
                height: rh,
            } => {
                if batch.used_rbs.contains(rb_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                let max_dim = device.limits().max_texture_dimension_2d;
                if *rw > 0 && *rh > 0 && *rw <= max_dim && *rh <= max_dim {
                    let format = match *internal_format {
                        0x81A5 | 0x81A6 => wgpu::TextureFormat::Depth24Plus,
                        0x8CAC => wgpu::TextureFormat::Depth32Float,
                        0x88F0 | 0x84F9 | 0x8CAD => wgpu::TextureFormat::Depth24PlusStencil8,
                        0x8C43 => wgpu::TextureFormat::Rgba8UnormSrgb,
                        0x881A => wgpu::TextureFormat::Rgba16Float,
                        _ => wgpu::TextureFormat::Rgba8Unorm,
                    };
                    let tex = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("diting_webgl.rb"),
                        size: wgpu::Extent3d {
                            width: *rw,
                            height: *rh,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[],
                        texture_binding_view_dimension: None,
                    });
                    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                    if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                        ctx.renderbuffers.insert(
                            *rb_id,
                            GpuRenderbuffer {
                                width: *rw,
                                height: *rh,
                                format,
                                _texture: tex,
                                view,
                            },
                        );
                    }
                }
            }
            WebGlCmd::DeleteRenderbuffer { rb_id } => {
                if batch.used_rbs.contains(rb_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                    ctx.renderbuffers.remove(rb_id);
                }
            }
            WebGlCmd::FramebufferTexture2D {
                fbo_id,
                attachment,
                tex_id,
                level,
            } => {
                if batch.used_fbos.contains(fbo_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                    let fbo = ctx.framebuffers.entry(*fbo_id).or_default();
                    let att = (*tex_id != 0).then_some(FboAttachment::Texture {
                        tex_id: *tex_id,
                        _level: *level,
                    });
                    match *attachment {
                        0x8CE0 => fbo.color0 = att,
                        0x8D00 | 0x821A => fbo.depth = att,
                        _ => {}
                    }
                }
            }
            WebGlCmd::FramebufferRenderbuffer {
                fbo_id,
                attachment,
                rb_id,
            } => {
                if batch.used_fbos.contains(fbo_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                    let fbo = ctx.framebuffers.entry(*fbo_id).or_default();
                    let att =
                        (*rb_id != 0).then_some(FboAttachment::Renderbuffer { rb_id: *rb_id });
                    match *attachment {
                        0x8CE0 => fbo.color0 = att,
                        0x8D00 | 0x821A => fbo.depth = att,
                        _ => {}
                    }
                }
            }
            WebGlCmd::DeleteFramebuffer { fbo_id } => {
                if batch.used_fbos.contains(fbo_id) {
                    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
                }
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                    ctx.framebuffers.remove(fbo_id);
                }
            }
            WebGlCmd::SetUniform {
                prog_id,
                uniform_id,
                value,
            } => {
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id)
                    && let Some(prog) = ctx.programs.get_mut(prog_id)
                {
                    prog.apply_uniform(*uniform_id, value);
                }
            }
            WebGlCmd::DeleteProgram { prog_id } => {
                if let Some(ctx) = pool.contexts.get_mut(&ctx_id) {
                    ctx.programs.remove(prog_id);
                }
            }
            WebGlCmd::Clear {
                fbo_id,
                mask,
                color,
                depth,
                color_mask,
                depth_mask,
                ..
            } => {
                let Some(ctx) = pool.contexts.get(&ctx_id) else {
                    continue;
                };
                let Some(target) = resolve_target(ctx, *fbo_id) else {
                    continue;
                };
                let want_color = (*mask & 0x4000) != 0
                    && target.color_format.is_some()
                    && color_mask.iter().any(|&b| b);
                let want_depth =
                    (*mask & 0x0100) != 0 && target.depth_format.is_some() && *depth_mask;
                if !want_color && !want_depth {
                    continue;
                }
                let clear_col = want_color.then_some(wgpu::Color {
                    r: f64::from(color[0].clamp(0.0, 1.0)),
                    g: f64::from(color[1].clamp(0.0, 1.0)),
                    b: f64::from(color[2].clamp(0.0, 1.0)),
                    a: if target.is_default && !ctx.has_alpha {
                        1.0
                    } else {
                        f64::from(color[3].clamp(0.0, 1.0))
                    },
                });
                let clear_dep = want_depth.then_some(depth.clamp(0.0, 1.0));
                if let Some(tid) = target.color_tex_id {
                    batch.used_texs.insert(tid);
                }
                if let Some(tid) = target.depth_tex_id {
                    batch.used_texs.insert(tid);
                }
                if let Some(rid) = target.depth_rb_id {
                    batch.used_rbs.insert(rid);
                }
                batch.used_fbos.insert(*fbo_id);

                // Merge consecutive color+depth clears on an empty pass for the same FBO.
                if let Some(last) = batch.passes.last_mut()
                    && last.fbo_id == *fbo_id
                    && last.draws.is_empty()
                {
                    if clear_col.is_some() {
                        last.color_clear = clear_col;
                    }
                    if clear_dep.is_some() {
                        last.depth_clear = clear_dep;
                    }
                } else {
                    batch.passes.push(RecordedPass {
                        fbo_id: *fbo_id,
                        color_clear: clear_col,
                        depth_clear: clear_dep,
                        draws: Vec::new(),
                    });
                }
            }
            WebGlCmd::DrawArrays {
                state,
                mode,
                first,
                count,
                instance_count,
            } => {
                if *count == 0 || *instance_count == 0 {
                    continue;
                }
                record_draw(
                    device,
                    pool,
                    ctx_id,
                    &mut batch,
                    state,
                    *mode,
                    None,
                    DrawRequest::Arrays {
                        first: *first,
                        count: *count,
                        instance_count: *instance_count,
                    },
                );
            }
            WebGlCmd::DrawElements {
                state,
                mode,
                count,
                index_type,
                offset,
                instance_count,
            } => {
                if *count == 0 || *instance_count == 0 || state.ebo_id == 0 {
                    continue;
                }
                record_draw(
                    device,
                    pool,
                    ctx_id,
                    &mut batch,
                    state,
                    *mode,
                    Some(*index_type),
                    DrawRequest::Elements {
                        count: *count,
                        index_type: *index_type,
                        offset: *offset,
                        instance_count: *instance_count,
                    },
                );
            }
        }
    }

    // Ensure freshly allocated default FB is at least cleared once if no draw/clear ran yet.
    if batch.is_empty()
        && let Some(ctx) = pool.contexts.get(&ctx_id)
        && !ctx.initialized
    {
        batch.passes.push(RecordedPass {
            fbo_id: 0,
            color_clear: Some(if ctx.has_alpha {
                wgpu::Color::TRANSPARENT
            } else {
                wgpu::Color::BLACK
            }),
            depth_clear: Some(1.0),
            draws: Vec::new(),
        });
    }

    flush_pending_batch(device, queue, pool, ctx_id, &mut batch);
    true
}

enum DrawRequest {
    Arrays {
        first: u32,
        count: u32,
        instance_count: u32,
    },
    Elements {
        count: u32,
        index_type: u32,
        offset: u32,
        instance_count: u32,
    },
}

#[allow(clippy::too_many_arguments)]
fn record_draw(
    device: &wgpu::Device,
    pool: &mut WebGlPool,
    ctx_id: u64,
    batch: &mut PendingBatch,
    state: &WebGlDrawState,
    mode: u32,
    index_type: Option<u32>,
    req: DrawRequest,
) {
    // WebGL FRONT_AND_BACK culling discards all polygons.
    if state.cull_enabled && state.cull_face == 0x0408 {
        return;
    }
    let Some(topology) = gl_topology(mode) else {
        return;
    };

    let (target, shader, vs_ubo_off, fs_ubo_off, sampler_units, has_alpha, ctx_initialized) = {
        let Some(ctx) = pool.contexts.get_mut(&ctx_id) else {
            return;
        };
        let Some(target) = resolve_target(ctx, state.fbo_id) else {
            return;
        };
        let Some(prog) = ctx.programs.get_mut(&state.prog_id) else {
            return;
        };
        let y_flip = if target.is_default { 1.0f32 } else { -1.0f32 };
        prog.set_sys_params(y_flip, target.fb_h as f32);
        let vs_off = batch.alloc_ubo_slice(&prog.vs_ubo_bytes);
        let fs_off = batch.alloc_ubo_slice(&prog.fs_ubo_bytes);
        (
            target,
            Arc::clone(&prog.shader),
            vs_off,
            fs_off,
            prog.sampler_units.clone(),
            ctx.has_alpha,
            ctx.initialized,
        )
    };

    // Build vertex buffer layouts (grouping shared-buffer attributes such as `instanceMatrix`).
    let (vertex_layouts, vbufs) =
        build_vertex_bindings(device, pool, ctx_id, batch, &shader, state);

    // Prepare index buffer for DrawElements
    let (draw_kind, strip_index_format) = match req {
        DrawRequest::Arrays {
            first,
            count,
            instance_count,
        } => (
            DrawKind::Arrays {
                first,
                count,
                instance_count,
            },
            None,
        ),
        DrawRequest::Elements {
            count,
            index_type: it,
            offset,
            instance_count,
        } => {
            let (idx_fmt, owned_idx, eff_off) = if it == 0x1401 {
                // UNSIGNED_BYTE -> widen to Uint16
                let Some(ctx) = pool.contexts.get_mut(&ctx_id) else {
                    return;
                };
                let Some(buf) = ctx.buffers.get_mut(&state.ebo_id) else {
                    return;
                };
                let Some(wbuf) = buf.ensure_widened_u16_indices(device) else {
                    return;
                };
                (wgpu::IndexFormat::Uint16, Some(wbuf), u64::from(offset) * 2)
            } else if it == 0x1405 {
                batch.used_bufs.insert(state.ebo_id);
                (wgpu::IndexFormat::Uint32, None, u64::from(offset))
            } else {
                batch.used_bufs.insert(state.ebo_id);
                (wgpu::IndexFormat::Uint16, None, u64::from(offset))
            };
            let strip_fmt = matches!(
                topology,
                wgpu::PrimitiveTopology::LineStrip | wgpu::PrimitiveTopology::TriangleStrip
            )
            .then_some(idx_fmt);
            (
                DrawKind::Elements {
                    ebo_id: state.ebo_id,
                    owned_idx_buf: owned_idx,
                    index_format: idx_fmt,
                    offset: eff_off,
                    count,
                    instance_count,
                },
                strip_fmt,
            )
        }
    };
    let _ = index_type;

    // Build Set 1 texture/sampler BindGroup if shader uses textures.
    let tex_bg =
        build_texture_bind_group(device, pool, ctx_id, batch, &shader, &sampler_units, state);

    // Front face flips when rendering into an offscreen FBO (`_yFlip = -1.0`).
    let mut front_face = if state.front_face == 0x0900 {
        wgpu::FrontFace::Cw
    } else {
        wgpu::FrontFace::Ccw
    };
    if !target.is_default {
        front_face = match front_face {
            wgpu::FrontFace::Ccw => wgpu::FrontFace::Cw,
            wgpu::FrontFace::Cw => wgpu::FrontFace::Ccw,
        };
    }

    let cull_mode = if state.cull_enabled {
        match state.cull_face {
            0x0404 => Some(wgpu::Face::Front),
            0x0405 => Some(wgpu::Face::Back),
            _ => None,
        }
    } else {
        None
    };

    let blend = state.blend_enabled.then(|| BlendKey {
        color_src: gl_blend_factor(state.blend_src_rgb),
        color_dst: gl_blend_factor(state.blend_dst_rgb),
        color_op: gl_blend_op(state.blend_eq_rgb),
        alpha_src: gl_blend_factor(state.blend_src_alpha),
        alpha_dst: gl_blend_factor(state.blend_dst_alpha),
        alpha_op: gl_blend_op(state.blend_eq_alpha),
    });

    let mut write_mask = wgpu::ColorWrites::empty();
    if state.color_mask[0] {
        write_mask |= wgpu::ColorWrites::RED;
    }
    if state.color_mask[1] {
        write_mask |= wgpu::ColorWrites::GREEN;
    }
    if state.color_mask[2] {
        write_mask |= wgpu::ColorWrites::BLUE;
    }
    // Preserve opaque alpha=1.0 on default FB when WebGL context has `alpha: false`.
    if state.color_mask[3] && !(target.is_default && !has_alpha) {
        write_mask |= wgpu::ColorWrites::ALPHA;
    }

    let pipe_key = PipelineKey {
        shader_uid: shader.shader_uid,
        color_format: target.color_format,
        depth_format: target.depth_format,
        topology,
        strip_index_format,
        front_face,
        cull_mode,
        depth_test: state.depth_test,
        depth_write: state.depth_mask,
        depth_compare: gl_compare_func(state.depth_func),
        bias_constant: if state.polygon_offset_fill {
            state.polygon_offset_units.round() as i32
        } else {
            0
        },
        bias_slope_bits: if state.polygon_offset_fill {
            state.polygon_offset_factor.to_bits()
        } else {
            0.0f32.to_bits()
        },
        blend,
        color_write_mask: write_mask,
        vertex_layouts,
    };

    let Some(pipeline) = pool
        .caches
        .get_or_create_pipeline(device, &shader, pipe_key)
    else {
        return;
    };

    // Convert viewport & scissor to wgpu coordinates (flipping Y on default FB).
    let (fb_w, fb_h) = (target.fb_w, target.fb_h);
    let vx = state.viewport[0].clamp(0, fb_w as i32) as f32;
    let vw = (state.viewport[2].max(1) as f32)
        .min(fb_w as f32 - vx)
        .max(1.0);
    let vh_raw = state.viewport[3].max(1) as f32;
    let vy = if target.is_default {
        (fb_h as i32 - (state.viewport[1] + state.viewport[3])).clamp(0, fb_h as i32 - 1) as f32
    } else {
        state.viewport[1].clamp(0, fb_h as i32 - 1) as f32
    };
    let vh = vh_raw.min(fb_h as f32 - vy).max(1.0);

    let scissor = if state.scissor_enabled {
        let sx = state.scissor[0].clamp(0, fb_w as i32) as u32;
        let sw = (state.scissor[2].max(0) as u32).min(fb_w.saturating_sub(sx));
        let sy = if target.is_default {
            (fb_h as i32 - (state.scissor[1] + state.scissor[3])).clamp(0, fb_h as i32) as u32
        } else {
            state.scissor[1].clamp(0, fb_h as i32) as u32
        };
        let sh = (state.scissor[3].max(0) as u32).min(fb_h.saturating_sub(sy));
        if sw == 0 || sh == 0 {
            return;
        }
        [sx, sy, sw, sh]
    } else {
        [0, 0, fb_w, fb_h]
    };

    if let Some(tid) = target.color_tex_id {
        batch.used_texs.insert(tid);
    }
    if let Some(tid) = target.depth_tex_id {
        batch.used_texs.insert(tid);
    }
    if let Some(rid) = target.depth_rb_id {
        batch.used_rbs.insert(rid);
    }
    batch.used_fbos.insert(state.fbo_id);

    let recorded = RecordedDraw {
        pipeline,
        vs_ubo_off,
        fs_ubo_off,
        tex_bg,
        vbufs,
        viewport: [vx, vy, vw, vh],
        scissor,
        blend_color: [
            f64::from(state.blend_color[0]),
            f64::from(state.blend_color[1]),
            f64::from(state.blend_color[2]),
            f64::from(state.blend_color[3]),
        ],
        kind: draw_kind,
    };

    // Coalesce into open pass on same FBO!
    if let Some(last) = batch.passes.last_mut()
        && last.fbo_id == state.fbo_id
    {
        last.draws.push(recorded);
    } else {
        let need_init_clear =
            state.fbo_id == 0 && !ctx_initialized && !batch.passes.iter().any(|p| p.fbo_id == 0);
        batch.passes.push(RecordedPass {
            fbo_id: state.fbo_id,
            color_clear: need_init_clear.then_some(if has_alpha {
                wgpu::Color::TRANSPARENT
            } else {
                wgpu::Color::BLACK
            }),
            depth_clear: need_init_clear.then_some(1.0),
            draws: vec![recorded],
        });
    }
}

fn build_vertex_bindings(
    device: &wgpu::Device,
    pool: &mut WebGlPool,
    ctx_id: u64,
    batch: &mut PendingBatch,
    shader: &CompiledShaderEntry,
    state: &WebGlDrawState,
) -> (Vec<VertexBufLayoutKey>, Vec<BoundVertexBuf>) {
    let mut layouts: Vec<VertexBufLayoutKey> = Vec::new();
    let mut vbufs: Vec<BoundVertexBuf> = Vec::new();
    // Map `(buf_id, stride, step_mode, base_offset)` -> index into `layouts`
    // so multi-slot interleaved/instanced buffers (like Three.js `instanceMatrix`)
    // share ONE vertex buffer binding!
    let mut group_map: FxHashMap<(u32, u64, wgpu::VertexStepMode), (usize, u64)> =
        FxHashMap::default();

    let Some(ctx) = pool.contexts.get_mut(&ctx_id) else {
        return (layouts, vbufs);
    };

    for slot in &shader.reflection.attrib_slots {
        let loc = slot.location;
        let a = state.attribs.get(loc as usize).copied().unwrap_or_default();
        let step_mode = if a.divisor > 0 {
            wgpu::VertexStepMode::Instance
        } else {
            wgpu::VertexStepMode::Vertex
        };

        let mut bound_ok = false;
        if a.enabled && a.buf_id != 0 {
            if let Some(vfmt) = direct_vertex_format(
                a.size,
                a.gl_type,
                a.normalized,
                a.stride,
                a.offset,
                slot.scalar,
            ) && ctx.buffers.contains_key(&a.buf_id)
            {
                let es = gl_type_byte_size(a.gl_type) as u64;
                let eff_stride = if a.stride > 0 {
                    u64::from(a.stride)
                } else {
                    u64::from(a.size) * es
                };
                let off = u64::from(a.offset);
                let gkey = (a.buf_id, eff_stride, step_mode);
                if let Some(&(li, base_off)) = group_map.get(&gkey)
                    && off >= base_off
                    && (off - base_off) + vfmt.size() <= eff_stride
                {
                    layouts[li].attrs.push(VertexAttrKey {
                        location: loc,
                        offset: off - base_off,
                        format: vfmt,
                    });
                } else {
                    let li = layouts.len();
                    layouts.push(VertexBufLayoutKey {
                        array_stride: eff_stride,
                        step_mode,
                        attrs: vec![VertexAttrKey {
                            location: loc,
                            offset: 0,
                            format: vfmt,
                        }],
                    });
                    vbufs.push(BoundVertexBuf::CtxBuf {
                        buf_id: a.buf_id,
                        offset: off,
                    });
                    group_map.insert(gkey, (li, off));
                }
                batch.used_bufs.insert(a.buf_id);
                bound_ok = true;
            } else if let Some(buf) = ctx.buffers.get_mut(&a.buf_id)
                && let Some((wbuf, wstride, wfmt)) = buf.ensure_widened_vertex(
                    device,
                    a.size,
                    a.gl_type,
                    a.normalized,
                    a.stride,
                    a.offset,
                    slot.scalar,
                )
            {
                layouts.push(VertexBufLayoutKey {
                    array_stride: wstride,
                    step_mode,
                    attrs: vec![VertexAttrKey {
                        location: loc,
                        offset: 0,
                        format: wfmt,
                    }],
                });
                vbufs.push(BoundVertexBuf::Owned {
                    buf: wbuf,
                    offset: 0,
                });
                bound_ok = true;
            }
        }

        if !bound_ok {
            // Disabled or missing vertex attribute: supply constant 16B attribute buffer.
            let cbuf = ctx.get_or_create_const_attr(device, a.fallback_val);
            let fmt = match (slot.scalar, slot.components) {
                (AttribScalarKind::Float, 1) => wgpu::VertexFormat::Float32,
                (AttribScalarKind::Float, 2) => wgpu::VertexFormat::Float32x2,
                (AttribScalarKind::Float, 3) => wgpu::VertexFormat::Float32x3,
                (AttribScalarKind::Float, _) => wgpu::VertexFormat::Float32x4,
                (AttribScalarKind::Sint, 1) => wgpu::VertexFormat::Sint32,
                (AttribScalarKind::Sint, 2) => wgpu::VertexFormat::Sint32x2,
                (AttribScalarKind::Sint, 3) => wgpu::VertexFormat::Sint32x3,
                (AttribScalarKind::Sint, _) => wgpu::VertexFormat::Sint32x4,
                (AttribScalarKind::Uint, 1) => wgpu::VertexFormat::Uint32,
                (AttribScalarKind::Uint, 2) => wgpu::VertexFormat::Uint32x2,
                (AttribScalarKind::Uint, 3) => wgpu::VertexFormat::Uint32x3,
                (AttribScalarKind::Uint, _) => wgpu::VertexFormat::Uint32x4,
            };
            layouts.push(VertexBufLayoutKey {
                array_stride: 0,
                step_mode: wgpu::VertexStepMode::Instance,
                attrs: vec![VertexAttrKey {
                    location: loc,
                    offset: 0,
                    format: fmt,
                }],
            });
            vbufs.push(BoundVertexBuf::Owned {
                buf: cbuf,
                offset: 0,
            });
        }
    }

    (layouts, vbufs)
}

fn build_texture_bind_group(
    device: &wgpu::Device,
    pool: &mut WebGlPool,
    ctx_id: u64,
    batch: &mut PendingBatch,
    shader: &CompiledShaderEntry,
    sampler_units: &[u32],
    state: &WebGlDrawState,
) -> Option<wgpu::BindGroup> {
    let tbgl = shader.tex_bgl.as_ref()?;
    let mut resolved_samplers: Vec<Option<Arc<wgpu::Sampler>>> =
        Vec::with_capacity(shader.reflection.samplers.len());
    let mut resolved_tex_ids: Vec<Option<u32>> =
        Vec::with_capacity(shader.reflection.samplers.len());

    // First pass: resolve sampler objects (needs mutable `pool.caches`)
    for (idx, spec) in shader.reflection.samplers.iter().enumerate() {
        let unit = sampler_units.get(idx).copied().unwrap_or(0).min(15) as usize;
        let tex_id = match spec.dim {
            SamplerDim::Cube => state.tex_units_cube[unit],
            _ => state.tex_units_2d[unit],
        };
        let (use_tex_id, skey_opt) = {
            let ctx = pool.contexts.get(&ctx_id);
            let tex_opt = ctx
                .and_then(|c| c.textures.get(&tex_id))
                .filter(|t| t.view.is_some());
            // Ensure texture format is compatible with bind group layout expectation
            let compatible = tex_opt.is_some_and(|t| {
                if spec.shadow {
                    matches!(
                        t.format,
                        wgpu::TextureFormat::Depth24Plus
                            | wgpu::TextureFormat::Depth32Float
                            | wgpu::TextureFormat::Depth24PlusStencil8
                    )
                } else if spec.samp_binding.is_some() {
                    // Filterable float texture binding: exclude non-filterable Rgba32Float/R32Float/Depth
                    matches!(
                        t.format,
                        wgpu::TextureFormat::Rgba8Unorm
                            | wgpu::TextureFormat::Rgba8UnormSrgb
                            | wgpu::TextureFormat::Rgba16Float
                            | wgpu::TextureFormat::R8Unorm
                            | wgpu::TextureFormat::Rg8Unorm
                    )
                } else {
                    // Non-filterable (`texelFetch`): accepts Rgba32Float, Rgba16Float, Rgba8Unorm, etc.
                    !matches!(
                        t.format,
                        wgpu::TextureFormat::Depth24Plus
                            | wgpu::TextureFormat::Depth32Float
                            | wgpu::TextureFormat::Depth24PlusStencil8
                    )
                }
            });
            if compatible && let Some(t) = tex_opt {
                (
                    Some(tex_id),
                    spec.samp_binding.map(|_| t.sampler_key(spec.shadow, true)),
                )
            } else {
                let default_key = super::cache::SamplerKey {
                    min_filter: wgpu::FilterMode::Nearest,
                    mag_filter: wgpu::FilterMode::Nearest,
                    mipmap_filter: wgpu::MipmapFilterMode::Nearest,
                    address_u: wgpu::AddressMode::ClampToEdge,
                    address_v: wgpu::AddressMode::ClampToEdge,
                    compare: spec.shadow.then_some(wgpu::CompareFunction::LessEqual),
                };
                (None, spec.samp_binding.map(|_| default_key))
            }
        };
        if let Some(tid) = use_tex_id {
            batch.used_texs.insert(tid);
        }
        resolved_tex_ids.push(use_tex_id);
        resolved_samplers.push(skey_opt.map(|k| pool.caches.get_or_create_sampler(device, k)));
    }

    // Second pass: borrow views immutably and create BindGroup
    let ctx = pool.contexts.get(&ctx_id)?;
    let mut entries = Vec::with_capacity(shader.reflection.samplers.len() * 2);
    for (idx, spec) in shader.reflection.samplers.iter().enumerate() {
        let view: &wgpu::TextureView = if let Some(tid) = resolved_tex_ids[idx] {
            ctx.textures
                .get(&tid)
                .and_then(|t| t.view.as_ref())
                .unwrap_or(&pool.dummy_2d_view)
        } else if spec.shadow {
            &pool.dummy_depth_view
        } else if spec.dim == SamplerDim::Cube {
            &pool.dummy_cube_view
        } else {
            &pool.dummy_2d_view
        };
        entries.push(wgpu::BindGroupEntry {
            binding: spec.tex_binding,
            resource: wgpu::BindingResource::TextureView(view),
        });
        if let (Some(sb), Some(samp)) = (spec.samp_binding, &resolved_samplers[idx]) {
            entries.push(wgpu::BindGroupEntry {
                binding: sb,
                resource: wgpu::BindingResource::Sampler(samp),
            });
        }
    }

    Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("diting_webgl.tex_bg"),
        layout: tbgl,
        entries: &entries,
    }))
}

/// On-demand GPU→CPU readback of the WebGL canvas default framebuffer (top-down RGBA8).
pub(crate) fn readback_webgl_gpu(
    renderer: &mut GpuRenderer,
    ctx_id: u64,
) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h, rgba) = read_pixels_webgl_gpu(renderer, ctx_id, 0)?;
    Some((w, h, rgba))
}

/// On-demand GPU→CPU readback of either the default framebuffer (`fbo_id == 0`)
/// or an offscreen FBO's `COLOR_ATTACHMENT0` texture.
pub(crate) fn read_pixels_webgl_gpu(
    renderer: &mut GpuRenderer,
    ctx_id: u64,
    fbo_id: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height) = {
        let ctx = renderer.webgl.contexts.get(&ctx_id)?;
        if fbo_id == 0 {
            if !ctx.initialized || ctx.color_tex.is_none() {
                return None;
            }
            (ctx.width, ctx.height)
        } else {
            let fbo = ctx.framebuffers.get(&fbo_id)?;
            let FboAttachment::Texture { tex_id, .. } = fbo.color0? else {
                return None;
            };
            let t = ctx.textures.get(&tex_id)?;
            if t.texture.is_none()
                || !matches!(
                    t.format,
                    wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb
                )
            {
                return None;
            }
            (t.width, t.height)
        }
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
            label: Some("diting_webgl.readback"),
        });

    let copied = {
        let ctx = renderer.webgl.contexts.get(&ctx_id)?;
        let src_tex = if fbo_id == 0 {
            ctx.color_tex.as_ref()?
        } else {
            let fbo = ctx.framebuffers.get(&fbo_id)?;
            let FboAttachment::Texture { tex_id, .. } = fbo.color0? else {
                return None;
            };
            ctx.textures.get(&tex_id)?.texture.as_ref()?
        };
        renderer.targets.encode_copy_region_to_readback(
            &mut encoder,
            src_tex,
            0,
            0,
            width,
            height,
            0,
            padded_bpr,
        )
    };
    if !copied {
        return None;
    }

    renderer.queue.submit(Some(encoder.finish()));
    let mut out = vec![0u8; out_len];
    renderer
        .targets
        .finish_readback(&renderer.device, width, height, padded_bpr, &mut out)
        .then_some((width, height, out))
}
