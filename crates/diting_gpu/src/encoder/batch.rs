//! Single-submission multi-dirty-rect GPU batching and persistent GPU surface
//! compositing (dirty-rect patching + GPU-side `ScrollShift` blits).

use diting_layout::{FontBook, PaintItem};

use crate::context::GpuRenderer;
use crate::surface::GpuSurfaceId;
use crate::target::aligned_bytes_per_row;

use super::{BatchArena, CompiledBand, compile_band_into, encode_compiled_band, upload_arena};

/// One dirty viewport region to rasterize on the GPU.
///
/// `raster` is the conservative rasterization rectangle `[x0, y0, x1, y1]`
/// (which may include a 3σ `backdrop-filter` sample halo), while `dirty` is the
/// tight `[x0, y0, x1, y1]` sub-rectangle (`dirty ⊆ raster`) to crop and copy
/// out on GPU hardware with zero extra CPU cropping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyRegionJob {
    pub dirty: [u32; 4],
    pub raster: [u32; 4],
}

/// Rasterize multiple dirty regions in ONE GPU command submission and ONE
/// staging-buffer readback wait, cropping each region to its tight `dirty` box
/// directly in `copy_texture_to_buffer`.
pub(crate) fn render_dirty_batch_gpu(
    renderer: &mut GpuRenderer,
    items: &[PaintItem],
    fonts: &FontBook,
    canvas_bg: [u8; 4],
    dx: f32,
    dy: f32,
    jobs: &[DirtyRegionJob],
) -> Option<Vec<Vec<u8>>> {
    if jobs.is_empty() {
        return Some(Vec::new());
    }
    renderer.tex_cache.begin_frame();

    let mut arena = BatchArena::default();
    let mut compiled: Vec<(CompiledBand, DirtyRegionJob)> = Vec::with_capacity(jobs.len());
    let mut max_w = 0u32;
    let mut max_h = 0u32;
    let mut total_readback = 0u64;
    let mut slices: Vec<(u64, u32, u32, u32)> = Vec::with_capacity(jobs.len());

    for &job in jobs {
        let rw = job.raster[2].saturating_sub(job.raster[0]);
        let rh = job.raster[3].saturating_sub(job.raster[1]);
        let dw = job.dirty[2].saturating_sub(job.dirty[0]);
        let dh = job.dirty[3].saturating_sub(job.dirty[1]);
        if rw == 0
            || rh == 0
            || dw == 0
            || dh == 0
            || job.dirty[0] < job.raster[0]
            || job.dirty[1] < job.raster[1]
            || job.dirty[2] > job.raster[2]
            || job.dirty[3] > job.raster[3]
        {
            return None;
        }
        let band = compile_band_into(
            renderer,
            &mut arena,
            items,
            fonts,
            canvas_bg,
            rw,
            rh,
            dx + job.raster[0] as f32,
            dy + job.raster[1] as f32,
        )?;
        max_w = max_w.max(rw);
        max_h = max_h.max(rh);

        let bpr = aligned_bytes_per_row(dw);
        let bytes = u64::from(bpr).checked_mul(u64::from(dh))?;
        let offset = total_readback;
        total_readback = total_readback.checked_add(bytes)?;
        // Align each subsequent slice start to 256 bytes (WebGPU buffer copy alignment).
        total_readback = total_readback.div_ceil(256).checked_mul(256)?;
        slices.push((offset, dw, dh, bpr));
        compiled.push((band, job));
    }

    if !upload_arena(renderer, &mut arena, max_w, max_h) {
        return None;
    }
    renderer
        .targets
        .ensure_readback_bytes(&renderer.device, total_readback)?;

    let mut encoder = renderer
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("diting_gpu.batch_encoder"),
        });

    for ((band, job), &(offset, dw, dh, bpr)) in compiled.iter().zip(slices.iter()) {
        if !encode_compiled_band(renderer, &mut encoder, band) {
            return None;
        }
        let (color_tex, _) = renderer.targets.color_tex_and_view()?;
        let crop_x = job.dirty[0] - job.raster[0];
        let crop_y = job.dirty[1] - job.raster[1];
        if !renderer.targets.encode_copy_region_to_readback(
            &mut encoder,
            color_tex,
            crop_x,
            crop_y,
            dw,
            dh,
            offset,
            bpr,
        ) {
            return None;
        }
    }

    renderer.queue.submit(Some(encoder.finish()));
    renderer
        .targets
        .finish_batch_readback(&renderer.device, total_readback, &slices)
}

/// Render a full viewport frame into a persistent VRAM [`GpuSurfaceId`] and
/// optionally read it back to CPU RGBA8 (`readback = true` for SHM, `false` for
/// zero-copy VRAM-only compositing).
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_surface_full(
    renderer: &mut GpuRenderer,
    surface_id: GpuSurfaceId,
    width: u32,
    height: u32,
    items: &[PaintItem],
    fonts: &FontBook,
    canvas_bg: [u8; 4],
    dx: f32,
    dy: f32,
    readback: bool,
) -> Option<Vec<u8>> {
    renderer.tex_cache.begin_frame();
    let mut arena = BatchArena::default();
    let band = compile_band_into(
        renderer, &mut arena, items, fonts, canvas_bg, width, height, dx, dy,
    )?;
    if !upload_arena(renderer, &mut arena, width, height) {
        return None;
    }
    renderer
        .surfaces
        .ensure(&renderer.device, surface_id, width, height)?;

    let padded_bpr = aligned_bytes_per_row(width);
    let readback_bytes = u64::from(padded_bpr).checked_mul(u64::from(height))?;
    if readback {
        renderer
            .targets
            .ensure_readback_bytes(&renderer.device, readback_bytes)?;
    }

    let mut encoder = renderer
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("diting_gpu.surface_full"),
        });
    if !encode_compiled_band(renderer, &mut encoder, &band) {
        return None;
    }

    let (color_tex, _) = renderer.targets.color_tex_and_view()?;
    let surf = renderer.surfaces.get(surface_id)?;
    encoder.copy_texture_to_texture(
        wgpu::TexelCopyTextureInfo {
            texture: color_tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyTextureInfo {
            texture: &surf.texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    if readback
        && !renderer.targets.encode_copy_region_to_readback(
            &mut encoder,
            color_tex,
            0,
            0,
            width,
            height,
            0,
            padded_bpr,
        )
    {
        return None;
    }

    renderer.queue.submit(Some(encoder.finish()));
    renderer.surfaces.mark_initialized(surface_id);

    if readback {
        let out_len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        let mut out = vec![0u8; out_len];
        if !renderer
            .targets
            .finish_readback(&renderer.device, width, height, padded_bpr, &mut out)
        {
            return None;
        }
        Some(out)
    } else {
        Some(Vec::new())
    }
}

/// Apply one or more dirty regions onto a persistent VRAM [`GpuSurfaceId`] in
/// ONE submission, optionally returning the tight cropped RGBA8 patch buffers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_surface_dirty_batch(
    renderer: &mut GpuRenderer,
    surface_id: GpuSurfaceId,
    width: u32,
    height: u32,
    items: &[PaintItem],
    fonts: &FontBook,
    canvas_bg: [u8; 4],
    dx: f32,
    dy: f32,
    jobs: &[DirtyRegionJob],
    readback: bool,
) -> Option<Vec<Vec<u8>>> {
    let surf_ready = renderer
        .surfaces
        .get(surface_id)
        .is_some_and(|s| s.initialized && s.width == width && s.height == height);
    if !surf_ready || jobs.is_empty() {
        return None;
    }
    renderer.tex_cache.begin_frame();

    let mut arena = BatchArena::default();
    let mut compiled: Vec<(CompiledBand, DirtyRegionJob)> = Vec::with_capacity(jobs.len());
    let mut max_w = 0u32;
    let mut max_h = 0u32;
    let mut total_readback = 0u64;
    let mut slices: Vec<(u64, u32, u32, u32)> = Vec::with_capacity(jobs.len());

    for &job in jobs {
        let rw = job.raster[2].saturating_sub(job.raster[0]);
        let rh = job.raster[3].saturating_sub(job.raster[1]);
        let dw = job.dirty[2].saturating_sub(job.dirty[0]);
        let dh = job.dirty[3].saturating_sub(job.dirty[1]);
        if rw == 0
            || rh == 0
            || dw == 0
            || dh == 0
            || job.dirty[0] < job.raster[0]
            || job.dirty[1] < job.raster[1]
            || job.dirty[2] > job.raster[2]
            || job.dirty[3] > job.raster[3]
            || job.dirty[2] > width
            || job.dirty[3] > height
        {
            return None;
        }
        let band = compile_band_into(
            renderer,
            &mut arena,
            items,
            fonts,
            canvas_bg,
            rw,
            rh,
            dx + job.raster[0] as f32,
            dy + job.raster[1] as f32,
        )?;
        max_w = max_w.max(rw);
        max_h = max_h.max(rh);

        let bpr = aligned_bytes_per_row(dw);
        let bytes = u64::from(bpr).checked_mul(u64::from(dh))?;
        let offset = total_readback;
        total_readback = total_readback.checked_add(bytes)?;
        total_readback = total_readback.div_ceil(256).checked_mul(256)?;
        slices.push((offset, dw, dh, bpr));
        compiled.push((band, job));
    }

    if !upload_arena(renderer, &mut arena, max_w, max_h) {
        return None;
    }
    if readback {
        renderer
            .targets
            .ensure_readback_bytes(&renderer.device, total_readback)?;
    }

    let mut encoder = renderer
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("diting_gpu.surface_dirty_batch"),
        });

    for ((band, job), &(offset, dw, dh, bpr)) in compiled.iter().zip(slices.iter()) {
        if !encode_compiled_band(renderer, &mut encoder, band) {
            return None;
        }
        let (color_tex, _) = renderer.targets.color_tex_and_view()?;
        let surf = renderer.surfaces.get(surface_id)?;
        let crop_x = job.dirty[0] - job.raster[0];
        let crop_y = job.dirty[1] - job.raster[1];
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: crop_x,
                    y: crop_y,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &surf.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: job.dirty[0],
                    y: job.dirty[1],
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: dw,
                height: dh,
                depth_or_array_layers: 1,
            },
        );
        if readback
            && !renderer.targets.encode_copy_region_to_readback(
                &mut encoder,
                color_tex,
                crop_x,
                crop_y,
                dw,
                dh,
                offset,
                bpr,
            )
        {
            return None;
        }
    }

    renderer.queue.submit(Some(encoder.finish()));
    renderer.surfaces.mark_initialized(surface_id);

    if readback {
        renderer
            .targets
            .finish_batch_readback(&renderer.device, total_readback, &slices)
    } else {
        Some(Vec::new())
    }
}

/// Shift surviving pixels of a persistent VRAM [`GpuSurfaceId`] by
/// `(shift_x, shift_y)` using GPU `copy_texture_to_texture` (via scratch
/// `color_tex` for overlap safety), then paint newly exposed `strips` directly
/// onto the surface in ONE submission.
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_surface_scroll_shift(
    renderer: &mut GpuRenderer,
    surface_id: GpuSurfaceId,
    width: u32,
    height: u32,
    shift_x: i32,
    shift_y: i32,
    items: &[PaintItem],
    fonts: &FontBook,
    canvas_bg: [u8; 4],
    dx: f32,
    dy: f32,
    strips: &[[u32; 4]],
    readback: bool,
) -> Option<Vec<Vec<u8>>> {
    let surf_ready = renderer
        .surfaces
        .get(surface_id)
        .is_some_and(|s| s.initialized && s.width == width && s.height == height);
    if !surf_ready {
        return None;
    }
    renderer.tex_cache.begin_frame();

    let (fw, fh) = (i64::from(width), i64::from(height));
    let (sx, sy) = (i64::from(shift_x), i64::from(shift_y));
    let dst_x0 = sx.max(0).min(fw) as u32;
    let dst_y0 = sy.max(0).min(fh) as u32;
    let dst_x1 = (fw + sx).clamp(0, fw) as u32;
    let dst_y1 = (fh + sy).clamp(0, fh) as u32;
    let keep_w = dst_x1.saturating_sub(dst_x0);
    let keep_h = dst_y1.saturating_sub(dst_y0);
    let src_x0 = (-sx).max(0).min(fw) as u32;
    let src_y0 = (-sy).max(0).min(fh) as u32;

    let mut arena = BatchArena::default();
    let mut compiled: Vec<(CompiledBand, [u32; 4])> = Vec::with_capacity(strips.len());
    let mut max_w = keep_w.max(1);
    let mut max_h = keep_h.max(1);
    let mut total_readback = 0u64;
    let mut slices: Vec<(u64, u32, u32, u32)> = Vec::with_capacity(strips.len());

    for &sr in strips {
        let sw = sr[2].saturating_sub(sr[0]);
        let sh = sr[3].saturating_sub(sr[1]);
        if sw == 0 || sh == 0 || sr[2] > width || sr[3] > height {
            return None;
        }
        let band = compile_band_into(
            renderer,
            &mut arena,
            items,
            fonts,
            canvas_bg,
            sw,
            sh,
            dx + sr[0] as f32,
            dy + sr[1] as f32,
        )?;
        max_w = max_w.max(sw);
        max_h = max_h.max(sh);

        let bpr = aligned_bytes_per_row(sw);
        let bytes = u64::from(bpr).checked_mul(u64::from(sh))?;
        let offset = total_readback;
        total_readback = total_readback.checked_add(bytes)?;
        total_readback = total_readback.div_ceil(256).checked_mul(256)?;
        slices.push((offset, sw, sh, bpr));
        compiled.push((band, sr));
    }

    if !upload_arena(renderer, &mut arena, max_w, max_h) {
        return None;
    }
    if readback && total_readback > 0 {
        renderer
            .targets
            .ensure_readback_bytes(&renderer.device, total_readback)?;
    }

    let mut encoder = renderer
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("diting_gpu.surface_scroll_shift"),
        });

    // 1. Shift surviving viewport interior via scratch `color_tex` (overlap-safe).
    if keep_w > 0 && keep_h > 0 {
        let (color_tex, _) = renderer.targets.color_tex_and_view()?;
        let surf = renderer.surfaces.get(surface_id)?;
        let extent = wgpu::Extent3d {
            width: keep_w,
            height: keep_h,
            depth_or_array_layers: 1,
        };
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &surf.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: src_x0,
                    y: src_y0,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            extent,
        );
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &surf.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: dst_x0,
                    y: dst_y0,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            extent,
        );
    }

    // 2. Render exposed edge strips into `color_tex`, blit into `surf.texture`,
    //    and optionally pack into the staging readback buffer.
    for ((band, sr), &(offset, sw, sh, bpr)) in compiled.iter().zip(slices.iter()) {
        if !encode_compiled_band(renderer, &mut encoder, band) {
            return None;
        }
        let (color_tex, _) = renderer.targets.color_tex_and_view()?;
        let surf = renderer.surfaces.get(surface_id)?;
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &surf.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: sr[0],
                    y: sr[1],
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: sw,
                height: sh,
                depth_or_array_layers: 1,
            },
        );
        if readback
            && !renderer.targets.encode_copy_region_to_readback(
                &mut encoder,
                color_tex,
                0,
                0,
                sw,
                sh,
                offset,
                bpr,
            )
        {
            return None;
        }
    }

    renderer.queue.submit(Some(encoder.finish()));
    renderer.surfaces.mark_initialized(surface_id);

    if readback && total_readback > 0 {
        renderer
            .targets
            .finish_batch_readback(&renderer.device, total_readback, &slices)
    } else {
        Some(Vec::new())
    }
}

/// Read back the entire persistent VRAM surface into a tightly-packed RGBA8 Vec.
pub(crate) fn readback_surface_full(
    renderer: &mut GpuRenderer,
    surface_id: GpuSurfaceId,
) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height) = {
        let s = renderer.surfaces.get(surface_id)?;
        if !s.initialized {
            return None;
        }
        (s.width, s.height)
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
            label: Some("diting_gpu.surface_readback"),
        });
    let surf = renderer.surfaces.get(surface_id)?;
    if !renderer.targets.encode_copy_region_to_readback(
        &mut encoder,
        &surf.texture,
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
