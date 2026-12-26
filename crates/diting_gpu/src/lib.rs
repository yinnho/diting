//! Hardware GPU 2D rasterization backend for Diting (`wgpu`: Metal / Vulkan /
//! GLES 3.1 / Direct3D 12).
//!
//! Opt-in via `--features gpu`. Initializes lazily on first paint; if no
//! hardware GPU adapter is available (or `DITING_GPU=0`), [`execute_band_gpu`]
//! returns `false` and callers fall back seamlessly to the multi-core CPU
//! software rasterizer (`diting_layout::paint::execute_band_parallel`).

mod context;
mod encoder;
mod shaders;
mod target;
mod tex_cache;
mod types;

#[cfg(test)]
mod tests;

use diting_layout::paint::Canvas;
use diting_layout::{FontBook, PaintItem};

pub use context::GpuInfo;

/// Minimum pixel area worth dispatching to the GPU (smaller tiny dirty rects
/// like a 23×34 score badge finish in ~20 µs on CPU without GPU readback cost).
const MIN_GPU_DISPATCH_PIXELS: usize = 16_384;

/// Probe and return the active GPU backend status (used by `diting doctor`).
pub fn gpu_info() -> GpuInfo {
    context::current_gpu_info()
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

/// Release cached GPU textures and offscreen render targets (reclaims VRAM on
/// idle memory relief).
pub fn clear_gpu_caches() {
    context::clear_caches();
}
