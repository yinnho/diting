//! GPU-aligned POD uniform and storage structures shared between Rust and WGSL.
//!
//! Every field is 16-byte aligned (`[f32; 4]` / `[u32; 4]`) so layout matches
//! WGSL `uniform` and `storage` address-space rules identically across Metal,
//! Vulkan, GLES 3.1, and Direct3D 12 with zero implicit padding hazards.

use bytemuck::{Pod, Zeroable};

pub(crate) const QUAD_KIND_SOLID: u32 = 0;
pub(crate) const QUAD_KIND_GRADIENT: u32 = 1;
pub(crate) const QUAD_KIND_BORDER: u32 = 2;
pub(crate) const QUAD_KIND_SHADOW: u32 = 3;

pub(crate) const FLAG_SHADOW_INSET: u32 = 1 << 0;
pub(crate) const FLAG_CLIP_ROUNDED: u32 = 1 << 1;
pub(crate) const FLAG_HAS_XF: u32 = 1 << 2;
pub(crate) const FLAG_ALLOW_ZERO_ALPHA: u32 = 1 << 3;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ViewportUniform {
    pub width: f32,
    pub height: f32,
    pub _pad0: f32,
    pub _pad1: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct GpuGradientStop {
    /// Straight-alpha RGBA normalized to `[0.0, 1.0]`.
    pub color: [f32; 4],
    /// Normalized stop offset `[0.0, 1.0]`.
    pub pos: f32,
    pub _pad: [f32; 3],
}

/// One batched 2D primitive drawn by `QUAD_WGSL` (192 bytes, 16-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct QuadInstance {
    /// Screen-space conservative quad bounds `[x0, y0, x1, y1]` in canvas px.
    pub screen_rect: [f32; 4],
    /// Local-space (or canvas-space when un-transformed) element box `[x, y, w, h]`.
    pub local_rect: [f32; 4],
    /// Clamped top corner radii `[rx_tl, ry_tl, rx_tr, ry_tr]`.
    pub radii_top: [f32; 4],
    /// Clamped bottom corner radii `[rx_br, ry_br, rx_bl, ry_bl]`.
    pub radii_bot: [f32; 4],
    /// Straight-alpha RGBA normalized `[0.0, 1.0]`.
    pub color: [f32; 4],
    /// Active canvas-space clip rectangle `[cx0, cy0, cx1, cy1]`.
    pub clip_rect: [f32; 4],
    /// Active rounded clip top radii `[rx_tl, ry_tl, rx_tr, ry_tr]`.
    pub clip_radii_top: [f32; 4],
    /// Active rounded clip bottom radii `[rx_br, ry_br, rx_bl, ry_bl]`.
    pub clip_radii_bot: [f32; 4],
    /// Inverse affine linear part `[ia, ib, ic, id]` (identity `[1, 0, 0, 1]`).
    pub inv_xf_0: [f32; 4],
    /// Inverse affine translation `[ie, if_, 0.0, 0.0]`.
    pub inv_xf_1: [f32; 4],
    /// Primitive-specific parameters:
    /// - Border: `[top, right, bottom, left]` widths
    /// - Gradient: `[dux, duy, len, 0.0]`
    /// - BoxShadow: `[dx, dy, blur, spread]`
    pub extra0: [f32; 4],
    /// `[kind, stop_offset, stop_count, flags]`.
    pub meta: [u32; 4],
}

/// Per-draw uniform payload for `TEXTURED_WGSL` (128 bytes, 16-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct TexturedUniform {
    /// `[vp_w, vp_h, alpha, flags_as_f32]`.
    pub viewport: [f32; 4],
    /// Screen-space quad bounds `[x0, y0, x1, y1]`.
    pub screen_rect: [f32; 4],
    /// Local-space destination rect `[x, y, w, h]`.
    pub local_rect: [f32; 4],
    /// Active canvas-space clip rect `[cx0, cy0, cx1, cy1]`.
    pub clip_rect: [f32; 4],
    pub clip_radii_top: [f32; 4],
    pub clip_radii_bot: [f32; 4],
    pub inv_xf_0: [f32; 4],
    pub inv_xf_1: [f32; 4],
}

/// Uniform payload for `BLUR_WGSL` horizontal and vertical+composite passes (176 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct BlurUniform {
    /// `[dst_w, dst_h, src_tex_w, src_tex_h]`.
    pub viewport: [f32; 4],
    /// Output quad bounds `[x0, y0, x1, y1]` in target coordinates.
    pub dst_rect: [f32; 4],
    /// Element border box `[bx, by, bw, bh]` in canvas coordinates (for vertical pass clip).
    pub box_rect: [f32; 4],
    pub radii_top: [f32; 4],
    pub radii_bot: [f32; 4],
    pub clip_rect: [f32; 4],
    pub clip_radii_top: [f32; 4],
    pub clip_radii_bot: [f32; 4],
    /// `[dir_x, dir_y, sigma, src_origin_x]`.
    pub params: [f32; 4],
    /// `[src_origin_y, tap_radius, flags_f32, 0.0]`.
    pub params2: [f32; 4],
    /// Active copied source bounds `[copy_w, copy_h, sample_scale, 0.0]` inside
    /// the pooled blur texture (`sample_scale = 1.0` full-res, `0.5` half-res)
    /// so linear sampling clamps cleanly to `[0.5, copy - 0.5]`.
    pub src_bounds: [f32; 4],
}

/// Uniform payload for `DOWNSAMPLE_WGSL` 2× premultiplied box downsample (48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct DownsampleUniform {
    /// `[dst_tex_w, dst_tex_h, src_tex_w, src_tex_h]`.
    pub viewport: [f32; 4],
    /// `[dst_w, dst_h, src_x, src_y]` (output covers `[0..dst_w, 0..dst_h]`).
    pub dst_and_src: [f32; 4],
    /// `[src_w, src_h, 0.0, 0.0]` (valid source region inside `color_tex`).
    pub src_size: [f32; 4],
}
