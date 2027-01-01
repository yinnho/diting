//! Hardware GPU 2D rasterization backend for Diting (`wgpu`: Metal / Vulkan /
//! GLES 3.1 / Direct3D 12).
//!
//! Opt-in via `--features gpu`. Initializes lazily on first paint; if no
//! hardware GPU adapter is available (or `DITING_GPU=0`), [`execute_band_gpu`]
//! returns `false` and callers fall back seamlessly to the multi-core CPU
//! software rasterizer (`diting_layout::paint::execute_band_parallel`).

mod canvas2d;
mod context;
pub mod dmabuf;
mod encoder;
mod shaders;
mod surface;
mod target;
mod tex_cache;
mod types;
mod vk_dmabuf;
mod vk_dmabuf_export;
mod webgl;

#[cfg(test)]
mod tests;

#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::fd::OwnedFd;

use diting_layout::paint::Canvas;
use diting_layout::{FontBook, PaintItem};

pub use canvas2d::Canvas2dCmd;
pub use context::GpuInfo;
pub use encoder::batch::DirtyRegionJob;
pub use surface::GpuSurfaceId;
pub use vk_dmabuf::VulkanDmaBufCaps;
pub use vk_dmabuf_export::VkDmaBufId;
pub use webgl::{
    BoundAttribsMap, WebGlActiveInfo, WebGlAttribState, WebGlCacheStats, WebGlCmd, WebGlDrawState,
    WebGlLinkResult, WebGlUniformValue, WebGlUnpackParams,
};

/// Minimum pixel area worth dispatching to the GPU (smaller tiny dirty rects
/// like a 23×34 score badge finish in ~20 µs on CPU without GPU readback cost).
const MIN_GPU_DISPATCH_PIXELS: usize = 16_384;

/// Probe and return the active GPU backend status (used by `diting doctor`).
pub fn gpu_info() -> GpuInfo {
    context::current_gpu_info()
}

/// Start initializing the GPU adapter and WGSL pipelines asynchronously on a
/// background thread so subsequent paints and V8 Canvas2D calls never stall on
/// cold shader compilation. Safe and idempotent to call repeatedly.
pub fn warmup_gpu_async() {
    context::warmup_gpu_async();
}

/// Non-blocking check for V8 hot paths (`canvas.getContext('2d')`, etc.) that
/// must never block inside a strict script execution watchdog on cold GPU
/// shader compilation.
///
/// - Returns `false` immediately when `DITING_GPU=0` or when GPU probing has
///   already completed without finding a usable adapter.
/// - Returns `true` immediately if the GPU is already initialized and usable.
/// - If uninitialized, kicks off [`warmup_gpu_async`] and returns `true` so
///   the caller can queue lightweight draw ops without blocking V8.
pub fn gpu_enabled_nonblocking() -> bool {
    context::gpu_enabled_nonblocking()
}

/// Returns `true` once one-time GPU device/pipeline initialization has finished
/// (whether an adapter was found or not). Never blocks.
pub fn gpu_is_initialized() -> bool {
    context::gpu_is_initialized()
}

/// Replay `items` onto `out` using the hardware GPU backend when available and
/// profitable. Returns `true` if `out.data` was rendered on GPU, or `false` if
/// the caller should fall back to CPU (`execute_band_parallel`).
pub fn execute_band_gpu(
    items: &[PaintItem],
    fonts: &FontBook,
    out: &mut Canvas,
    dx: f32,
    dy: f32,
) -> bool {
    let area = out.width.saturating_mul(out.height);
    if area < MIN_GPU_DISPATCH_PIXELS {
        return false;
    }
    let mode = context::GpuMode::from_env();
    if mode == context::GpuMode::Disabled {
        return false;
    }
    if mode != context::GpuMode::Force
        && !encoder::is_gpu_worthwhile(items, out.width, out.height, dx, dy)
    {
        return false;
    }
    execute_band_gpu_force(items, fonts, out, dx, dy)
}

/// Force GPU execution regardless of pixel-area threshold (used by parity tests
/// and explicit GPU benchmarks). Still returns `false` if no hardware adapter
/// is present or an unsupported primitive (e.g. `BlendBegin`) appears.
pub fn execute_band_gpu_force(
    items: &[PaintItem],
    fonts: &FontBook,
    out: &mut Canvas,
    dx: f32,
    dy: f32,
) -> bool {
    context::with_renderer(|r| encoder::render_band_gpu(r, items, fonts, out, dx, dy))
        .unwrap_or(false)
}

/// Rasterize one or more dirty regions in a SINGLE GPU command submission and
/// single staging readback wait, cropping each expanded `raster` region to its
/// tight `dirty` rect directly on GPU hardware (zero CPU `crop_rgba`).
///
/// Returns `None` if GPU is unavailable, disabled, not worthwhile for these
/// regions under `DITING_GPU=auto`, or an unsupported primitive appears.
pub fn execute_band_gpu_batch(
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
    let mode = context::GpuMode::from_env();
    if mode == context::GpuMode::Disabled {
        return None;
    }
    if mode != context::GpuMode::Force {
        let worthwhile = jobs.iter().any(|j| {
            let rw = j.raster[2].saturating_sub(j.raster[0]) as usize;
            let rh = j.raster[3].saturating_sub(j.raster[1]) as usize;
            encoder::is_gpu_worthwhile(
                items,
                rw,
                rh,
                dx + j.raster[0] as f32,
                dy + j.raster[1] as f32,
            )
        });
        if !worthwhile {
            return None;
        }
    }
    context::with_renderer(|r| {
        encoder::batch::render_dirty_batch_gpu(r, items, fonts, canvas_bg, dx, dy, jobs)
    })
    .flatten()
}

/// Render a full viewport frame into a persistent VRAM [`GpuSurfaceId`].
/// When `readback` is `false`, returns `Some(Vec::new())` with zero GPU→CPU copy.
#[allow(clippy::too_many_arguments)]
pub fn surface_render_full(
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
    context::with_renderer(|r| {
        encoder::batch::render_surface_full(
            r, surface_id, width, height, items, fonts, canvas_bg, dx, dy, readback,
        )
    })
    .flatten()
}

/// Apply dirty rects onto a persistent VRAM [`GpuSurfaceId`] in one submission.
#[allow(clippy::too_many_arguments)]
pub fn surface_apply_dirty_rects(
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
    context::with_renderer(|r| {
        encoder::batch::render_surface_dirty_batch(
            r, surface_id, width, height, items, fonts, canvas_bg, dx, dy, jobs, readback,
        )
    })
    .flatten()
}

/// Shift surviving pixels of a persistent VRAM [`GpuSurfaceId`] on GPU and
/// paint newly exposed edge `strips` in one submission.
#[allow(clippy::too_many_arguments)]
pub fn surface_scroll_shift(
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
    context::with_renderer(|r| {
        encoder::batch::render_surface_scroll_shift(
            r, surface_id, width, height, shift_x, shift_y, items, fonts, canvas_bg, dx, dy,
            strips, readback,
        )
    })
    .flatten()
}

/// Read back the entire persistent VRAM surface into CPU RGBA8.
pub fn surface_readback_full(surface_id: GpuSurfaceId) -> Option<(u32, u32, Vec<u8>)> {
    context::with_renderer_if_initialized(|r| encoder::batch::readback_surface_full(r, surface_id))
        .flatten()
}

/// Execute a batch of Canvas 2D draw operations directly on a persistent VRAM
/// texture identified by `canvas_id`.
pub fn canvas2d_execute(canvas_id: u64, width: u32, height: u32, cmds: &[Canvas2dCmd]) -> bool {
    context::with_renderer(|r| canvas2d::execute_canvas2d_gpu(r, canvas_id, width, height, cmds))
        .unwrap_or(false)
}

/// Read back a GPU-resident Canvas 2D texture into CPU RGBA8 pixels on demand
/// (for `getImageData`, `toDataURL`, `toBlob`, or CPU fallback).
pub fn canvas2d_readback(canvas_id: u64) -> Option<(u32, u32, Vec<u8>)> {
    context::with_renderer_if_initialized(|r| canvas2d::readback_canvas2d_gpu(r, canvas_id))
        .flatten()
}

/// Destroy a GPU-resident Canvas 2D texture (called on canvas resize/reset).
pub fn canvas2d_destroy(canvas_id: u64) {
    let _ = context::with_renderer_if_initialized(|r| r.canvases.remove(canvas_id));
}

/// Compile and link a WebGL1/WebGL2 GLSL shader program on the hardware GPU
/// (with shader-module cache keyed by source + attribute-binding hashes).
pub fn webgl_link_program(
    ctx_id: u64,
    prog_id: u32,
    vs_src: &str,
    fs_src: &str,
    bound_attribs: &BoundAttribsMap,
) -> Option<WebGlLinkResult> {
    context::with_renderer(|r| {
        r.webgl
            .link_program(&r.device, ctx_id, prog_id, vs_src, fs_src, bound_attribs)
    })
}

/// Execute a batch of WebGL2 3D GPU commands directly into persistent VRAM
/// textures (zero CPU readback).
pub fn webgl_execute(
    ctx_id: u64,
    width: u32,
    height: u32,
    has_alpha: bool,
    cmds: &[WebGlCmd],
) -> bool {
    context::with_renderer(|r| {
        webgl::executor::execute_webgl_gpu(r, ctx_id, width, height, has_alpha, cmds)
    })
    .unwrap_or(false)
}

/// Read back a GPU-resident WebGL canvas default framebuffer into top-down
/// CPU RGBA8 pixels on demand (`toDataURL`, `toBlob`, `drawImage`, CPU fallback).
pub fn webgl_readback(ctx_id: u64) -> Option<(u32, u32, Vec<u8>)> {
    context::with_renderer_if_initialized(|r| webgl::executor::readback_webgl_gpu(r, ctx_id))
        .flatten()
}

/// Read back either the WebGL default framebuffer (`fbo_id == 0`) or an
/// offscreen FBO's color attachment into CPU RGBA8 pixels on demand.
pub fn webgl_read_pixels(ctx_id: u64, fbo_id: u32) -> Option<(u32, u32, Vec<u8>)> {
    context::with_renderer_if_initialized(|r| {
        webgl::executor::read_pixels_webgl_gpu(r, ctx_id, fbo_id)
    })
    .flatten()
}

/// Release GPU resources belonging to a destroyed/resized WebGL context.
pub fn webgl_destroy(ctx_id: u64) {
    let _ = context::with_renderer_if_initialized(|r| r.webgl.remove(ctx_id));
}

/// Return WebGL shader & render pipeline cache hit/miss counters.
pub fn webgl_cache_stats() -> WebGlCacheStats {
    context::with_renderer_if_initialized(|r| r.webgl.caches.stats).unwrap_or_default()
}

/// Pin a persistent VRAM surface so it is never evicted by the LRU pool budget
/// (used for active Vulkan DMA-BUF swapchain surfaces).
pub fn pin_gpu_surface(surface_id: GpuSurfaceId) {
    let _ = context::with_renderer_if_initialized(|r| r.surfaces.pin(surface_id));
}

/// Remove the LRU eviction pin from a persistent VRAM surface.
pub fn unpin_gpu_surface(surface_id: GpuSurfaceId) {
    let _ = context::with_renderer_if_initialized(|r| r.surfaces.unpin(surface_id));
}

/// Release a persistent VRAM surface owned by a closed compositor session.
pub fn destroy_gpu_surface(surface_id: GpuSurfaceId) {
    let _ = context::with_renderer_if_initialized(|r| r.surfaces.remove(surface_id));
}

/// Allocate a zero-copy Vulkan linear DMA-BUF swapchain (1 or 2 slots) and
/// return its exported kernel `dmabuf` file descriptors for UDS `SCM_RIGHTS`.
#[cfg(unix)]
pub fn vk_dmabuf_create(
    width: u32,
    height: u32,
    double_buffer: bool,
) -> io::Result<(VkDmaBufId, dmabuf::DmaBufInfo, Vec<OwnedFd>)> {
    context::with_renderer(|r| vk_dmabuf_export::create_swapchain(r, width, height, double_buffer))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "hardware GPU renderer unavailable",
            )
        })?
}

/// Present a persistent VRAM [`GpuSurfaceId`] straight into the exported
/// Vulkan DMA-BUF `slot_idx` on GPU (zero CPU readback, hardware RGBA→XRGB
/// swizzle + detile).
pub fn vk_dmabuf_present(vk_id: VkDmaBufId, surface_id: GpuSurfaceId, slot_idx: usize) -> bool {
    context::with_renderer_if_initialized(|r| {
        vk_dmabuf_export::present_surface(r, vk_id, surface_id, slot_idx)
    })
    .unwrap_or(false)
}

/// CPU-fallback safety net: upload RGBA8 pixel rects into `surface_id` and
/// present into the exported Vulkan DMA-BUF `slot_idx`.
pub fn vk_dmabuf_upload_subrects_and_present(
    vk_id: VkDmaBufId,
    surface_id: GpuSurfaceId,
    slot_idx: usize,
    rects: &[(u32, u32, u32, u32, &[u8])],
) -> bool {
    context::with_renderer_if_initialized(|r| {
        vk_dmabuf_export::upload_subrects_and_present(r, vk_id, surface_id, slot_idx, rects)
    })
    .unwrap_or(false)
}

/// CPU-fallback safety net for scroll shifts on a zero-copy Vulkan DMA-BUF
/// session: shift surviving VRAM pixels on GPU, upload newly exposed RGBA8
/// strips, and present into `slot_idx`.
pub fn vk_dmabuf_scroll_shift_upload_and_present(
    vk_id: VkDmaBufId,
    surface_id: GpuSurfaceId,
    slot_idx: usize,
    shift_x: i32,
    shift_y: i32,
    strips: &[(u32, u32, u32, u32, &[u8])],
) -> bool {
    context::with_renderer_if_initialized(|r| {
        vk_dmabuf_export::scroll_shift_upload_and_present(
            r, vk_id, surface_id, slot_idx, shift_x, shift_y, strips,
        )
    })
    .unwrap_or(false)
}

/// Destroy an exported Vulkan DMA-BUF swapchain (frees its linear `VkImage`s
/// and dedicated `VkDeviceMemory`) and unpins its bound VRAM surface.
pub fn vk_dmabuf_destroy(vk_id: VkDmaBufId) {
    let _ = context::with_renderer_if_initialized(|r| {
        if let Some(sid) = r.vk_dmabufs.remove(vk_id)
            && !r.vk_dmabufs.is_surface_bound(sid)
        {
            r.surfaces.unpin(sid);
        }
    });
}

/// Release cached GPU textures, persistent surfaces, and offscreen render targets.
pub fn clear_gpu_caches() {
    context::clear_caches();
}
