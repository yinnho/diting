//! GPU resource pools for WebGL2 contexts: buffers (with vertex/index widening
//! cache), textures (with format conversion, flip-Y, premultiply & mipmaps),
//! renderbuffers, framebuffers, programs (with std140 UBO staging), and default
//! canvas color+depth targets.

use std::sync::Arc;

use rustc_hash::FxHashMap;

use super::cache::{CompiledShaderEntry, SamplerKey, gl_address_mode, gl_compare_func};
use super::glsl_reflect::{AttribScalarKind, UniformTarget};
use super::types::{WebGlUniformValue, WebGlUnpackParams};
use crate::target::TARGET_FORMAT;

pub(crate) const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth24PlusStencil8;

// ---------------------------------------------------------------------------
// GPU Buffer + Automatic Vertex/Index Widening Cache
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WidenedVertKey {
    pub version: u64,
    pub size: u8,
    pub gl_type: u32,
    pub normalized: bool,
    pub stride: u32,
    pub offset: u32,
    pub target_kind: u8, // 0 = f32, 1 = i32, 2 = u32
}

pub(crate) struct GpuBuffer {
    pub cpu_data: Vec<u8>,
    pub version: u64,
    pub gpu_buf: Option<wgpu::Buffer>,
    pub gpu_cap: u64,
    pub gpu_synced_ver: u64,
    pub widened_verts: FxHashMap<WidenedVertKey, (Arc<wgpu::Buffer>, u64)>,
    pub widened_u16_idx: Option<(u64, Arc<wgpu::Buffer>)>,
}

impl GpuBuffer {
    pub(crate) fn new() -> Self {
        Self {
            cpu_data: Vec::new(),
            version: 0,
            gpu_buf: None,
            gpu_cap: 0,
            gpu_synced_ver: u64::MAX,
            widened_verts: FxHashMap::default(),
            widened_u16_idx: None,
        }
    }

    pub(crate) fn set_data(&mut self, data: Vec<u8>) {
        self.cpu_data = data;
        self.version = self.version.wrapping_add(1);
        self.widened_verts.clear();
        self.widened_u16_idx = None;
    }

    pub(crate) fn sub_data(&mut self, offset: usize, data: &[u8]) {
        if offset >= self.cpu_data.len() {
            return;
        }
        let end = offset.saturating_add(data.len()).min(self.cpu_data.len());
        let copy_len = end - offset;
        self.cpu_data[offset..end].copy_from_slice(&data[..copy_len]);
        self.version = self.version.wrapping_add(1);
        self.widened_verts.clear();
        self.widened_u16_idx = None;
    }

    pub(crate) fn ensure_gpu(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Option<&wgpu::Buffer> {
        let raw_len = self.cpu_data.len();
        let padded_len = raw_len.max(4).div_ceil(4) * 4;
        let need = padded_len as u64;
        if self.gpu_buf.is_none() || need > self.gpu_cap {
            let cap = need.next_power_of_two().max(64);
            self.gpu_buf = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("diting_webgl.buf"),
                size: cap,
                usage: wgpu::BufferUsages::VERTEX
                    | wgpu::BufferUsages::INDEX
                    | wgpu::BufferUsages::UNIFORM
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            self.gpu_cap = cap;
            self.gpu_synced_ver = u64::MAX;
        }
        if self.gpu_synced_ver != self.version
            && let Some(ref buf) = self.gpu_buf
        {
            if raw_len == 0 {
                queue.write_buffer(buf, 0, &[0u8; 4]);
            } else if raw_len == padded_len {
                queue.write_buffer(buf, 0, &self.cpu_data);
            } else {
                let mut tmp = vec![0u8; padded_len];
                tmp[..raw_len].copy_from_slice(&self.cpu_data);
                queue.write_buffer(buf, 0, &tmp);
            }
            self.gpu_synced_ver = self.version;
        }
        self.gpu_buf.as_ref()
    }

    /// Widen unnormalized integer attributes (such as Three.js `SkinnedMesh`
    /// `Uint16BufferAttribute` `skinIndex` bound to `vec4<f32>`), 3-byte
    /// attributes, or non-4-byte-aligned strides into a cached tightly-packed
    /// `Float32x*`/`Sint32x*`/`Uint32x*` GPU buffer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_widened_vertex(
        &mut self,
        device: &wgpu::Device,
        size: u8,
        gl_type: u32,
        normalized: bool,
        stride: u32,
        offset: u32,
        target: AttribScalarKind,
    ) -> Option<(Arc<wgpu::Buffer>, u64, wgpu::VertexFormat)> {
        let target_kind = match target {
            AttribScalarKind::Float => 0u8,
            AttribScalarKind::Sint => 1u8,
            AttribScalarKind::Uint => 2u8,
        };
        let key = WidenedVertKey {
            version: self.version,
            size,
            gl_type,
            normalized,
            stride,
            offset,
            target_kind,
        };
        let comps = size.clamp(1, 4);
        let out_fmt = match (target, comps) {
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
        let out_stride = u64::from(comps) * 4;
        if let Some((buf, st)) = self.widened_verts.get(&key) {
            return Some((Arc::clone(buf), *st, out_fmt));
        }

        let es = gl_type_byte_size(gl_type);
        let src_stride = if stride > 0 {
            stride as usize
        } else {
            (comps as usize) * es
        };
        let off0 = offset as usize;
        if src_stride == 0 || off0 >= self.cpu_data.len() {
            return None;
        }
        let avail = self.cpu_data.len() - off0;
        let vert_count = if avail < (comps as usize) * es {
            0
        } else {
            1 + (avail - (comps as usize) * es) / src_stride
        };
        if vert_count == 0 {
            return None;
        }

        let mut out_bytes = Vec::with_capacity(vert_count * (comps as usize) * 4);
        for v in 0..vert_count {
            let base = off0 + v * src_stride;
            for c in 0..(comps as usize) {
                let p = base + c * es;
                if p + es > self.cpu_data.len() {
                    out_bytes.extend_from_slice(&0u32.to_le_bytes());
                    continue;
                }
                match target {
                    AttribScalarKind::Float => {
                        let fv = read_gl_scalar_f32(&self.cpu_data[p..p + es], gl_type, normalized);
                        out_bytes.extend_from_slice(&fv.to_le_bytes());
                    }
                    AttribScalarKind::Sint => {
                        let iv = read_gl_scalar_i32(&self.cpu_data[p..p + es], gl_type);
                        out_bytes.extend_from_slice(&iv.to_le_bytes());
                    }
                    AttribScalarKind::Uint => {
                        let uv = read_gl_scalar_u32(&self.cpu_data[p..p + es], gl_type);
                        out_bytes.extend_from_slice(&uv.to_le_bytes());
                    }
                }
            }
        }

        let buf = Arc::new(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("diting_webgl.widened_vbuf"),
            size: (out_bytes.len().max(4)) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        }));
        if let Ok(mut view) = buf.slice(..out_bytes.len() as u64).get_mapped_range_mut() {
            view.copy_from_slice(&out_bytes);
        }
        buf.unmap();
        if self.widened_verts.len() >= 16 {
            self.widened_verts.clear();
        }
        self.widened_verts
            .insert(key, (Arc::clone(&buf), out_stride));
        Some((buf, out_stride, out_fmt))
    }

    pub(crate) fn ensure_widened_u16_indices(
        &mut self,
        device: &wgpu::Device,
    ) -> Option<Arc<wgpu::Buffer>> {
        if let Some((ver, ref buf)) = self.widened_u16_idx
            && ver == self.version
        {
            return Some(Arc::clone(buf));
        }
        if self.cpu_data.is_empty() {
            return None;
        }
        let mut out = Vec::with_capacity(self.cpu_data.len() * 2);
        for &b in &self.cpu_data {
            out.extend_from_slice(&u16::from(b).to_le_bytes());
        }
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let buf = Arc::new(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("diting_webgl.u8_to_u16_idx"),
            size: out.len() as u64,
            usage: wgpu::BufferUsages::INDEX,
            mapped_at_creation: true,
        }));
        if let Ok(mut view) = buf.slice(..out.len() as u64).get_mapped_range_mut() {
            view.copy_from_slice(&out);
        }
        buf.unmap();
        self.widened_u16_idx = Some((self.version, Arc::clone(&buf)));
        Some(buf)
    }
}

pub(crate) fn gl_type_byte_size(gl_type: u32) -> usize {
    match gl_type {
        0x1400 | 0x1401 => 1,          // BYTE, UNSIGNED_BYTE
        0x1402 | 0x1403 | 0x140B => 2, // SHORT, UNSIGNED_SHORT, HALF_FLOAT
        _ => 4,                        // INT, UNSIGNED_INT, FLOAT
    }
}

fn read_gl_scalar_f32(b: &[u8], gl_type: u32, normalized: bool) -> f32 {
    match gl_type {
        0x1406 if b.len() >= 4 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        0x1401 => {
            let v = f32::from(b[0]);
            if normalized { v / 255.0 } else { v }
        }
        0x1400 => {
            let v = f32::from(b[0] as i8);
            if normalized { (v / 127.0).max(-1.0) } else { v }
        }
        0x1403 if b.len() >= 2 => {
            let v = f32::from(u16::from_le_bytes([b[0], b[1]]));
            if normalized { v / 65535.0 } else { v }
        }
        0x1402 if b.len() >= 2 => {
            let v = f32::from(i16::from_le_bytes([b[0], b[1]]));
            if normalized {
                (v / 32767.0).max(-1.0)
            } else {
                v
            }
        }
        0x1405 if b.len() >= 4 => {
            let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32;
            if normalized { v / 4_294_967_295.0 } else { v }
        }
        0x1404 if b.len() >= 4 => {
            let v = i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32;
            if normalized {
                (v / 2_147_483_647.0).max(-1.0)
            } else {
                v
            }
        }
        _ => 0.0,
    }
}

fn read_gl_scalar_i32(b: &[u8], gl_type: u32) -> i32 {
    match gl_type {
        0x1400 => i32::from(b[0] as i8),
        0x1401 => i32::from(b[0]),
        0x1402 if b.len() >= 2 => i32::from(i16::from_le_bytes([b[0], b[1]])),
        0x1403 if b.len() >= 2 => i32::from(u16::from_le_bytes([b[0], b[1]])),
        0x1404 if b.len() >= 4 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        0x1405 if b.len() >= 4 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i32,
        _ => 0,
    }
}

fn read_gl_scalar_u32(b: &[u8], gl_type: u32) -> u32 {
    match gl_type {
        0x1400 => (b[0] as i8) as u32,
        0x1401 => u32::from(b[0]),
        0x1402 if b.len() >= 2 => i16::from_le_bytes([b[0], b[1]]) as u32,
        0x1403 if b.len() >= 2 => u32::from(u16::from_le_bytes([b[0], b[1]])),
        0x1404 if b.len() >= 4 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as u32,
        0x1405 if b.len() >= 4 => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        _ => 0,
    }
}

/// Try mapping a WebGL vertex attribute directly to a native `wgpu::VertexFormat`
/// without CPU conversion. Returns `None` when widening is required.
pub(crate) fn direct_vertex_format(
    size: u8,
    gl_type: u32,
    normalized: bool,
    stride: u32,
    offset: u32,
    target: AttribScalarKind,
) -> Option<wgpu::VertexFormat> {
    let es = gl_type_byte_size(gl_type) as u32;
    let eff_stride = if stride > 0 {
        stride
    } else {
        u32::from(size) * es
    };
    if !eff_stride.is_multiple_of(4) || !offset.is_multiple_of(4) {
        return None;
    }
    match (target, gl_type, size, normalized) {
        (AttribScalarKind::Float, 0x1406, 1, _) => Some(wgpu::VertexFormat::Float32),
        (AttribScalarKind::Float, 0x1406, 2, _) => Some(wgpu::VertexFormat::Float32x2),
        (AttribScalarKind::Float, 0x1406, 3, _) => Some(wgpu::VertexFormat::Float32x3),
        (AttribScalarKind::Float, 0x1406, 4, _) => Some(wgpu::VertexFormat::Float32x4),
        (AttribScalarKind::Float, 0x1401, 2, true) => Some(wgpu::VertexFormat::Unorm8x2),
        (AttribScalarKind::Float, 0x1401, 4, true) => Some(wgpu::VertexFormat::Unorm8x4),
        (AttribScalarKind::Float, 0x1400, 2, true) => Some(wgpu::VertexFormat::Snorm8x2),
        (AttribScalarKind::Float, 0x1400, 4, true) => Some(wgpu::VertexFormat::Snorm8x4),
        (AttribScalarKind::Float, 0x1403, 2, true) => Some(wgpu::VertexFormat::Unorm16x2),
        (AttribScalarKind::Float, 0x1403, 4, true) => Some(wgpu::VertexFormat::Unorm16x4),
        (AttribScalarKind::Float, 0x1402, 2, true) => Some(wgpu::VertexFormat::Snorm16x2),
        (AttribScalarKind::Float, 0x1402, 4, true) => Some(wgpu::VertexFormat::Snorm16x4),
        (AttribScalarKind::Uint, 0x1405, 1, _) => Some(wgpu::VertexFormat::Uint32),
        (AttribScalarKind::Uint, 0x1405, 2, _) => Some(wgpu::VertexFormat::Uint32x2),
        (AttribScalarKind::Uint, 0x1405, 3, _) => Some(wgpu::VertexFormat::Uint32x3),
        (AttribScalarKind::Uint, 0x1405, 4, _) => Some(wgpu::VertexFormat::Uint32x4),
        (AttribScalarKind::Uint, 0x1403, 2, _) => Some(wgpu::VertexFormat::Uint16x2),
        (AttribScalarKind::Uint, 0x1403, 4, _) => Some(wgpu::VertexFormat::Uint16x4),
        (AttribScalarKind::Uint, 0x1401, 2, _) => Some(wgpu::VertexFormat::Uint8x2),
        (AttribScalarKind::Uint, 0x1401, 4, _) => Some(wgpu::VertexFormat::Uint8x4),
        (AttribScalarKind::Sint, 0x1404, 1, _) => Some(wgpu::VertexFormat::Sint32),
        (AttribScalarKind::Sint, 0x1404, 2, _) => Some(wgpu::VertexFormat::Sint32x2),
        (AttribScalarKind::Sint, 0x1404, 3, _) => Some(wgpu::VertexFormat::Sint32x3),
        (AttribScalarKind::Sint, 0x1404, 4, _) => Some(wgpu::VertexFormat::Sint32x4),
        (AttribScalarKind::Sint, 0x1402, 2, _) => Some(wgpu::VertexFormat::Sint16x2),
        (AttribScalarKind::Sint, 0x1402, 4, _) => Some(wgpu::VertexFormat::Sint16x4),
        (AttribScalarKind::Sint, 0x1400, 2, _) => Some(wgpu::VertexFormat::Sint8x2),
        (AttribScalarKind::Sint, 0x1400, 4, _) => Some(wgpu::VertexFormat::Sint8x4),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// GPU Texture + Format Conversion + Mipmaps
// ---------------------------------------------------------------------------

pub(crate) struct GpuTexture {
    pub width: u32,
    pub height: u32,
    pub mip_levels: u32,
    pub format: wgpu::TextureFormat,
    pub texture: Option<wgpu::Texture>,
    pub view: Option<wgpu::TextureView>,
    pub min_filter: i32,
    pub mag_filter: i32,
    pub wrap_s: i32,
    pub wrap_t: i32,
    pub compare_mode: i32,
    pub compare_func: u32,
    /// Base mip RGBA8 copy kept for `generateMipmap` on 8-bit textures.
    pub cpu_mip0: Option<Vec<u8>>,
}

impl GpuTexture {
    pub(crate) fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            mip_levels: 1,
            format: wgpu::TextureFormat::Rgba8Unorm,
            texture: None,
            view: None,
            min_filter: 0x2702, // NEAREST_MIPMAP_LINEAR
            mag_filter: 0x2601, // LINEAR
            wrap_s: 0x2901,     // REPEAT
            wrap_t: 0x2901,     // REPEAT
            compare_mode: 0,    // NONE
            compare_func: 0x0203,
            cpu_mip0: None,
        }
    }

    pub(crate) fn sampler_key(&self, is_shadow: bool, allow_linear: bool) -> SamplerKey {
        let can_filter = allow_linear && self.format != wgpu::TextureFormat::Rgba32Float;
        let (min_f, mip_f) = if !can_filter {
            (wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Nearest)
        } else {
            match self.min_filter {
                0x2600 => (wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Nearest),
                0x2601 => (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Nearest),
                0x2700 => (wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Nearest),
                0x2701 => (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Nearest),
                0x2702 => (wgpu::FilterMode::Nearest, wgpu::MipmapFilterMode::Linear),
                0x2703 => (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Linear),
                _ => (wgpu::FilterMode::Linear, wgpu::MipmapFilterMode::Nearest),
            }
        };
        let mag_f = if can_filter && self.mag_filter == 0x2601 {
            wgpu::FilterMode::Linear
        } else {
            wgpu::FilterMode::Nearest
        };
        SamplerKey {
            min_filter: min_f,
            mag_filter: mag_f,
            mipmap_filter: if self.mip_levels > 1 {
                mip_f
            } else {
                wgpu::MipmapFilterMode::Nearest
            },
            address_u: gl_address_mode(self.wrap_s),
            address_v: gl_address_mode(self.wrap_t),
            compare: if is_shadow || self.compare_mode == 0x884E {
                Some(gl_compare_func(self.compare_func))
            } else {
                None
            },
        }
    }

    pub(crate) fn allocate(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
        mip_levels: u32,
        format: wgpu::TextureFormat,
    ) -> bool {
        let max_dim = device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return false;
        }
        let max_mips = (width.max(height).ilog2() + 1).max(1);
        let mips = mip_levels.clamp(1, max_mips);
        if self.texture.is_some()
            && self.width == width
            && self.height == height
            && self.mip_levels == mips
            && self.format == format
        {
            return true;
        }
        let is_depth = matches!(
            format,
            wgpu::TextureFormat::Depth24Plus
                | wgpu::TextureFormat::Depth32Float
                | wgpu::TextureFormat::Depth24PlusStencil8
        );
        let mut usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        if !is_depth {
            usage |= wgpu::TextureUsages::COPY_SRC;
        }
        if format != wgpu::TextureFormat::Rgba32Float && format != wgpu::TextureFormat::R32Float {
            usage |= wgpu::TextureUsages::RENDER_ATTACHMENT;
        }
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("diting_webgl.tex2d"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.width = width;
        self.height = height;
        self.mip_levels = mips;
        self.format = format;
        self.texture = Some(tex);
        self.view = Some(view);
        self.cpu_mip0 = None;
        true
    }

    // Mirrors WebGL `texSubImage2D` parameter list directly.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn upload_rect(
        &mut self,
        queue: &wgpu::Queue,
        level: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        format: u32,
        gl_type: u32,
        unpack: WebGlUnpackParams,
        pixels: &[u8],
    ) {
        let Some(ref tex) = self.texture else {
            return;
        };
        if level >= self.mip_levels || w == 0 || h == 0 {
            return;
        }
        let mip_w = (self.width >> level).max(1);
        let mip_h = (self.height >> level).max(1);
        if x + w > mip_w || y + h > mip_h {
            return;
        }
        let Some((converted, bpp)) =
            convert_tex_pixels(self.format, w, h, format, gl_type, unpack, pixels)
        else {
            return;
        };
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: level,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            &converted,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * bpp),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        if level == 0
            && x == 0
            && y == 0
            && w == self.width
            && h == self.height
            && matches!(
                self.format,
                wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb
            )
        {
            self.cpu_mip0 = Some(converted);
        }
    }

    pub(crate) fn generate_mipmaps(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        if self.width <= 1 && self.height <= 1 {
            return;
        }
        if !matches!(
            self.format,
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb
        ) {
            return;
        }
        let Some(base) = self.cpu_mip0.clone() else {
            return;
        };
        let target_mips = (self.width.max(self.height).ilog2() + 1).max(1);
        let fmt = self.format;
        let w0 = self.width;
        let h0 = self.height;
        if self.mip_levels < target_mips {
            if !self.allocate(device, w0, h0, target_mips, fmt) {
                return;
            }
            self.cpu_mip0 = Some(base.clone());
            if let Some(ref tex) = self.texture {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &base,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(w0 * 4),
                        rows_per_image: Some(h0),
                    },
                    wgpu::Extent3d {
                        width: w0,
                        height: h0,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        let Some(ref tex) = self.texture else {
            return;
        };
        let mut prev = base;
        let mut pw = w0;
        let mut ph = h0;
        for level in 1..self.mip_levels {
            let nw = (pw / 2).max(1);
            let nh = (ph / 2).max(1);
            let mut next = vec![0u8; (nw * nh * 4) as usize];
            for y in 0..nh {
                let sy0 = (y * 2).min(ph - 1);
                let sy1 = (sy0 + 1).min(ph - 1);
                for x in 0..nw {
                    let sx0 = (x * 2).min(pw - 1);
                    let sx1 = (sx0 + 1).min(pw - 1);
                    let i00 = ((sy0 * pw + sx0) * 4) as usize;
                    let i10 = ((sy0 * pw + sx1) * 4) as usize;
                    let i01 = ((sy1 * pw + sx0) * 4) as usize;
                    let i11 = ((sy1 * pw + sx1) * 4) as usize;
                    let dst = ((y * nw + x) * 4) as usize;
                    for c in 0..4 {
                        let sum = u32::from(prev[i00 + c])
                            + u32::from(prev[i10 + c])
                            + u32::from(prev[i01 + c])
                            + u32::from(prev[i11 + c]);
                        next[dst + c] = ((sum + 2) / 4) as u8;
                    }
                }
            }
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: level,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &next,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(nw * 4),
                    rows_per_image: Some(nh),
                },
                wgpu::Extent3d {
                    width: nw,
                    height: nh,
                    depth_or_array_layers: 1,
                },
            );
            prev = next;
            pw = nw;
            ph = nh;
        }
    }
}

pub(crate) fn map_gl_texture_format(internal_format: u32, gl_type: u32) -> wgpu::TextureFormat {
    match internal_format {
        0x8C43 | 0x8C41 | 0x8C40 => wgpu::TextureFormat::Rgba8UnormSrgb, // SRGB8_ALPHA8, SRGB8, SRGB
        0x8814 => wgpu::TextureFormat::Rgba32Float,                      // RGBA32F
        0x8815 => wgpu::TextureFormat::Rgba32Float, // RGB32F -> widen to RGBA32F
        0x881A | 0x881B => wgpu::TextureFormat::Rgba16Float, // RGBA16F, RGB16F
        0x822E => wgpu::TextureFormat::R32Float,    // R32F
        0x8229 => wgpu::TextureFormat::R8Unorm,     // R8
        0x822B => wgpu::TextureFormat::Rg8Unorm,    // RG8
        0x1902 | 0x81A5 | 0x81A6 => wgpu::TextureFormat::Depth24Plus, // DEPTH_COMPONENT*
        0x8CAC => wgpu::TextureFormat::Depth32Float, // DEPTH_COMPONENT32F
        0x84F9 | 0x88F0 | 0x8CAD => wgpu::TextureFormat::Depth24PlusStencil8, // DEPTH_STENCIL*
        0x1908 | 0x1907 if gl_type == 0x1406 => wgpu::TextureFormat::Rgba32Float,
        0x1908 | 0x1907 if gl_type == 0x140B => wgpu::TextureFormat::Rgba16Float,
        _ => wgpu::TextureFormat::Rgba8Unorm,
    }
}

fn gl_format_channels(format: u32) -> usize {
    match format {
        0x1903 | 0x1906 | 0x1909 | 0x1902 => 1, // RED, ALPHA, LUMINANCE, DEPTH_COMPONENT
        0x8227 | 0x190A => 2,                   // RG, LUMINANCE_ALPHA
        0x1907 => 3,                            // RGB
        _ => 4,                                 // RGBA
    }
}

fn convert_tex_pixels(
    dst_fmt: wgpu::TextureFormat,
    w: u32,
    h: u32,
    src_format: u32,
    gl_type: u32,
    unpack: WebGlUnpackParams,
    src: &[u8],
) -> Option<(Vec<u8>, u32)> {
    let ch = gl_format_channels(src_format);
    let bpc = match gl_type {
        0x1404..=0x1406 => 4usize,
        0x140B | 0x1402 | 0x1403 => 2usize,
        _ => 1usize,
    };
    let align = unpack.alignment.clamp(1, 8) as usize;
    let row_pixels = if unpack.row_length > 0 {
        unpack.row_length as usize
    } else {
        w as usize
    };
    let src_row_bytes = (row_pixels * ch * bpc).div_ceil(align) * align;

    let row_offset = |dst_y: u32| -> usize {
        let sy = if unpack.flip_y { h - 1 - dst_y } else { dst_y } as usize;
        (unpack.skip_rows as usize + sy) * src_row_bytes + (unpack.skip_pixels as usize) * ch * bpc
    };

    match dst_fmt {
        wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb => {
            let mut out = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                let srow = row_offset(y);
                let drow = (y * w * 4) as usize;
                for x in 0..w as usize {
                    let sp = srow + x * ch * bpc;
                    let dp = drow + x * 4;
                    let (mut r, mut g, mut b, a) = if bpc == 1 && sp + ch <= src.len() {
                        match src_format {
                            0x1908 => (src[sp], src[sp + 1], src[sp + 2], src[sp + 3]),
                            0x1907 => (src[sp], src[sp + 1], src[sp + 2], 255),
                            0x1903 => (src[sp], 0, 0, 255),
                            0x1906 => (0, 0, 0, src[sp]),
                            0x1909 => (src[sp], src[sp], src[sp], 255),
                            0x190A => (src[sp], src[sp], src[sp], src[sp + 1]),
                            0x8227 => (src[sp], src[sp + 1], 0, 255),
                            _ => (src[sp], src[sp], src[sp], 255),
                        }
                    } else if bpc == 4 && gl_type == 0x1406 && sp + ch * 4 <= src.len() {
                        let f = |c: usize| -> u8 {
                            let p = sp + c * 4;
                            let v =
                                f32::from_le_bytes([src[p], src[p + 1], src[p + 2], src[p + 3]]);
                            (v.clamp(0.0, 1.0) * 255.0).round() as u8
                        };
                        match ch {
                            4 => (f(0), f(1), f(2), f(3)),
                            3 => (f(0), f(1), f(2), 255),
                            2 => (f(0), f(1), 0, 255),
                            _ => (f(0), 0, 0, 255),
                        }
                    } else {
                        (0, 0, 0, 255)
                    };
                    if unpack.premultiply_alpha && a < 255 {
                        let af = u16::from(a);
                        r = ((u16::from(r) * af + 127) / 255) as u8;
                        g = ((u16::from(g) * af + 127) / 255) as u8;
                        b = ((u16::from(b) * af + 127) / 255) as u8;
                    }
                    out[dp] = r;
                    out[dp + 1] = g;
                    out[dp + 2] = b;
                    out[dp + 3] = a;
                }
            }
            Some((out, 4))
        }
        wgpu::TextureFormat::Rgba32Float => {
            let mut out = vec![0u8; (w * h * 16) as usize];
            for y in 0..h {
                let srow = row_offset(y);
                let drow = (y * w * 16) as usize;
                for x in 0..w as usize {
                    let sp = srow + x * ch * bpc;
                    let dp = drow + x * 16;
                    let mut vals = [0.0f32, 0.0, 0.0, 1.0];
                    if bpc == 4 && sp + ch * 4 <= src.len() {
                        for (c, slot) in vals.iter_mut().take(ch.min(4)).enumerate() {
                            let p = sp + c * 4;
                            *slot =
                                f32::from_le_bytes([src[p], src[p + 1], src[p + 2], src[p + 3]]);
                        }
                    } else if bpc == 1 && sp + ch <= src.len() {
                        for (c, slot) in vals.iter_mut().take(ch.min(4)).enumerate() {
                            *slot = f32::from(src[sp + c]) / 255.0;
                        }
                    }
                    for (c, v) in vals.iter().enumerate() {
                        out[dp + c * 4..dp + c * 4 + 4].copy_from_slice(&v.to_le_bytes());
                    }
                }
            }
            Some((out, 16))
        }
        wgpu::TextureFormat::Rgba16Float => {
            let mut out = vec![0u8; (w * h * 8) as usize];
            for y in 0..h {
                let srow = row_offset(y);
                let drow = (y * w * 8) as usize;
                for x in 0..w as usize {
                    let sp = srow + x * ch * bpc;
                    let dp = drow + x * 8;
                    if bpc == 2 && ch == 4 && sp + 8 <= src.len() {
                        out[dp..dp + 8].copy_from_slice(&src[sp..sp + 8]);
                    } else if bpc == 4 && sp + ch * 4 <= src.len() {
                        let mut vals = [0.0f32, 0.0, 0.0, 1.0];
                        for (c, slot) in vals.iter_mut().take(ch.min(4)).enumerate() {
                            let p = sp + c * 4;
                            *slot =
                                f32::from_le_bytes([src[p], src[p + 1], src[p + 2], src[p + 3]]);
                        }
                        for (c, v) in vals.iter().enumerate() {
                            let hbits = f32_to_f16_bits(*v);
                            out[dp + c * 2..dp + c * 2 + 2].copy_from_slice(&hbits.to_le_bytes());
                        }
                    }
                }
            }
            Some((out, 8))
        }
        wgpu::TextureFormat::R8Unorm => {
            let mut out = vec![0u8; (w * h) as usize];
            for y in 0..h {
                let srow = row_offset(y);
                let drow = (y * w) as usize;
                for x in 0..w as usize {
                    let sp = srow + x * ch * bpc;
                    if sp < src.len() {
                        out[drow + x] = src[sp];
                    }
                }
            }
            Some((out, 1))
        }
        wgpu::TextureFormat::Rg8Unorm => {
            let mut out = vec![0u8; (w * h * 2) as usize];
            for y in 0..h {
                let srow = row_offset(y);
                let drow = (y * w * 2) as usize;
                for x in 0..w as usize {
                    let sp = srow + x * ch * bpc;
                    if sp + 2 <= src.len() {
                        out[drow + x * 2] = src[sp];
                        out[drow + x * 2 + 1] = src[sp + 1];
                    }
                }
            }
            Some((out, 2))
        }
        wgpu::TextureFormat::R32Float => {
            let mut out = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                let srow = row_offset(y);
                let drow = (y * w * 4) as usize;
                for x in 0..w as usize {
                    let sp = srow + x * ch * bpc;
                    if bpc == 4 && sp + 4 <= src.len() {
                        out[drow + x * 4..drow + x * 4 + 4].copy_from_slice(&src[sp..sp + 4]);
                    }
                }
            }
            Some((out, 4))
        }
        _ => None,
    }
}

fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let mant = bits & 0x007F_FFFF;
    if exp <= 0 {
        sign
    } else if exp >= 31 {
        sign | 0x7C00
    } else {
        sign | ((exp as u16) << 10) | ((mant >> 13) as u16)
    }
}

// ---------------------------------------------------------------------------
// Renderbuffer, Framebuffer, Program, Context
// ---------------------------------------------------------------------------

pub(crate) struct GpuRenderbuffer {
    pub width: u32,
    pub height: u32,
    pub format: wgpu::TextureFormat,
    pub _texture: wgpu::Texture,
    pub view: wgpu::TextureView,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum FboAttachment {
    Texture { tex_id: u32, _level: u32 },
    Renderbuffer { rb_id: u32 },
}

#[derive(Default)]
pub(crate) struct GpuFramebuffer {
    pub color0: Option<FboAttachment>,
    pub depth: Option<FboAttachment>,
}

pub(crate) struct GpuProgram {
    pub shader: Arc<CompiledShaderEntry>,
    pub vs_ubo_bytes: Vec<u8>,
    pub fs_ubo_bytes: Vec<u8>,
    pub sampler_units: Vec<u32>,
}

impl GpuProgram {
    pub(crate) fn new(shader: Arc<CompiledShaderEntry>) -> Self {
        let vs_sz = (shader.reflection.vs_ubo_size as usize).max(16);
        let fs_sz = (shader.reflection.fs_ubo_size as usize).max(16);
        let n_samp = shader.reflection.samplers.len();
        Self {
            shader,
            vs_ubo_bytes: vec![0u8; vs_sz],
            fs_ubo_bytes: vec![0u8; fs_sz],
            sampler_units: vec![0u32; n_samp],
        }
    }

    pub(crate) fn set_sys_params(&mut self, y_flip: f32, fb_height: f32) {
        let params = [y_flip, fb_height, 0.0f32, 0.0f32];
        let bytes = bytemuck::cast_slice(&params);
        if self.vs_ubo_bytes.len() >= 16 {
            self.vs_ubo_bytes[0..16].copy_from_slice(bytes);
        }
        if self.fs_ubo_bytes.len() >= 16 {
            self.fs_ubo_bytes[0..16].copy_from_slice(bytes);
        }
    }

    pub(crate) fn apply_uniform(&mut self, uniform_id: u32, val: &WebGlUniformValue) {
        let Some(target) = self
            .shader
            .reflection
            .uniform_slots
            .get(uniform_id as usize)
        else {
            return;
        };
        match target.clone() {
            UniformTarget::Sampler {
                sampler_indices, ..
            } => match val {
                WebGlUniformValue::Ints { data, .. } => {
                    for (slot, &unit) in sampler_indices.iter().zip(data.iter()) {
                        if *slot < self.sampler_units.len() {
                            self.sampler_units[*slot] = unit.max(0) as u32;
                        }
                    }
                }
                WebGlUniformValue::Uints { data, .. } => {
                    for (slot, &unit) in sampler_indices.iter().zip(data.iter()) {
                        if *slot < self.sampler_units.len() {
                            self.sampler_units[*slot] = unit;
                        }
                    }
                }
                WebGlUniformValue::Floats { data, .. } => {
                    for (slot, &unit) in sampler_indices.iter().zip(data.iter()) {
                        if *slot < self.sampler_units.len() {
                            self.sampler_units[*slot] = unit.max(0.0) as u32;
                        }
                    }
                }
                _ => {}
            },
            UniformTarget::Ubo {
                vs_offset,
                fs_offset,
                array_len,
                array_stride,
                matrix_stride,
                is_bool,
                ..
            } => {
                let write_stage = |buf: &mut [u8], base_off: u32| {
                    let base = base_off as usize;
                    let elem_stride = if array_stride > 0 {
                        array_stride as usize
                    } else {
                        16
                    };
                    match val {
                        WebGlUniformValue::Floats { comps, data } => {
                            let c = (*comps as usize).clamp(1, 4);
                            let count = (data.len() / c).min(array_len.max(1) as usize);
                            for i in 0..count {
                                let dst = base + i * elem_stride;
                                for k in 0..c {
                                    let p = dst + k * 4;
                                    if p + 4 <= buf.len() {
                                        let bytes = if is_bool {
                                            u32::from(data[i * c + k] != 0.0).to_le_bytes()
                                        } else {
                                            data[i * c + k].to_le_bytes()
                                        };
                                        buf[p..p + 4].copy_from_slice(&bytes);
                                    }
                                }
                            }
                        }
                        WebGlUniformValue::Ints { comps, data } => {
                            let c = (*comps as usize).clamp(1, 4);
                            let count = (data.len() / c).min(array_len.max(1) as usize);
                            for i in 0..count {
                                let dst = base + i * elem_stride;
                                for k in 0..c {
                                    let p = dst + k * 4;
                                    if p + 4 <= buf.len() {
                                        let bytes = if is_bool {
                                            u32::from(data[i * c + k] != 0).to_le_bytes()
                                        } else {
                                            data[i * c + k].to_le_bytes()
                                        };
                                        buf[p..p + 4].copy_from_slice(&bytes);
                                    }
                                }
                            }
                        }
                        WebGlUniformValue::Uints { comps, data } => {
                            let c = (*comps as usize).clamp(1, 4);
                            let count = (data.len() / c).min(array_len.max(1) as usize);
                            for i in 0..count {
                                let dst = base + i * elem_stride;
                                for k in 0..c {
                                    let p = dst + k * 4;
                                    if p + 4 <= buf.len() {
                                        let bytes = if is_bool {
                                            u32::from(data[i * c + k] != 0).to_le_bytes()
                                        } else {
                                            data[i * c + k].to_le_bytes()
                                        };
                                        buf[p..p + 4].copy_from_slice(&bytes);
                                    }
                                }
                            }
                        }
                        WebGlUniformValue::Matrix {
                            dim,
                            transpose,
                            data,
                        } => {
                            let d = (*dim as usize).clamp(2, 4);
                            let mat_elems = d * d;
                            let col_stride = (matrix_stride as usize).max(16);
                            let mat_stride = if array_stride > 0 {
                                array_stride as usize
                            } else {
                                d * col_stride
                            };
                            let count = (data.len() / mat_elems).min(array_len.max(1) as usize);
                            for m in 0..count {
                                let mbase = base + m * mat_stride;
                                let src = &data[m * mat_elems..(m + 1) * mat_elems];
                                for col in 0..d {
                                    let cbase = mbase + col * col_stride;
                                    for row in 0..d {
                                        let v = if *transpose {
                                            src[row * d + col]
                                        } else {
                                            src[col * d + row]
                                        };
                                        let p = cbase + row * 4;
                                        if p + 4 <= buf.len() {
                                            buf[p..p + 4].copy_from_slice(&v.to_le_bytes());
                                        }
                                    }
                                }
                            }
                        }
                    }
                };
                if let Some(off) = vs_offset {
                    write_stage(&mut self.vs_ubo_bytes, off);
                }
                if let Some(off) = fs_offset {
                    write_stage(&mut self.fs_ubo_bytes, off);
                }
            }
        }
    }
}

pub(crate) struct WebGlContextGpu {
    pub width: u32,
    pub height: u32,
    pub has_alpha: bool,
    pub initialized: bool,
    pub color_tex: Option<wgpu::Texture>,
    pub color_view: Option<wgpu::TextureView>,
    pub color_bg: Option<wgpu::BindGroup>,
    pub depth_tex: Option<wgpu::Texture>,
    pub depth_view: Option<wgpu::TextureView>,
    pub buffers: FxHashMap<u32, GpuBuffer>,
    pub textures: FxHashMap<u32, GpuTexture>,
    pub renderbuffers: FxHashMap<u32, GpuRenderbuffer>,
    pub framebuffers: FxHashMap<u32, GpuFramebuffer>,
    pub programs: FxHashMap<u32, GpuProgram>,
    pub const_attr_bufs: FxHashMap<[u32; 4], Arc<wgpu::Buffer>>,
}

impl WebGlContextGpu {
    pub(crate) fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            has_alpha: true,
            initialized: false,
            color_tex: None,
            color_view: None,
            color_bg: None,
            depth_tex: None,
            depth_view: None,
            buffers: FxHashMap::default(),
            textures: FxHashMap::default(),
            renderbuffers: FxHashMap::default(),
            framebuffers: FxHashMap::default(),
            programs: FxHashMap::default(),
            const_attr_bufs: FxHashMap::default(),
        }
    }

    pub(crate) fn ensure_default_fb(
        &mut self,
        device: &wgpu::Device,
        tex_sample_bgl: &wgpu::BindGroupLayout,
        nearest_sampler: &wgpu::Sampler,
        width: u32,
        height: u32,
        has_alpha: bool,
    ) -> bool {
        let max_dim = device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return false;
        }
        self.has_alpha = has_alpha;
        if self.color_tex.is_some() && self.width == width && self.height == height {
            return true;
        }
        let color_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("diting_webgl.default_color"),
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
        let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let color_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("diting_webgl.default_color_bg"),
            layout: tex_sample_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&color_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(nearest_sampler),
                },
            ],
        });
        let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("diting_webgl.default_depth"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

        self.width = width;
        self.height = height;
        self.color_tex = Some(color_tex);
        self.color_view = Some(color_view);
        self.color_bg = Some(color_bg);
        self.depth_tex = Some(depth_tex);
        self.depth_view = Some(depth_view);
        self.initialized = false;
        true
    }

    pub(crate) fn get_or_create_const_attr(
        &mut self,
        device: &wgpu::Device,
        val: [f32; 4],
    ) -> Arc<wgpu::Buffer> {
        let key = [
            val[0].to_bits(),
            val[1].to_bits(),
            val[2].to_bits(),
            val[3].to_bits(),
        ];
        if let Some(b) = self.const_attr_bufs.get(&key) {
            return Arc::clone(b);
        }
        let buf = Arc::new(device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("diting_webgl.const_attr"),
            size: 16,
            usage: wgpu::BufferUsages::VERTEX,
            mapped_at_creation: true,
        }));
        if let Ok(mut view) = buf.slice(..16).get_mapped_range_mut() {
            view.copy_from_slice(bytemuck::cast_slice(&val));
        }
        buf.unmap();
        if self.const_attr_bufs.len() >= 64 {
            self.const_attr_bufs.clear();
        }
        self.const_attr_bufs.insert(key, Arc::clone(&buf));
        buf
    }
}
