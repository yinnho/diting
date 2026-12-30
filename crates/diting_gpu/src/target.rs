//! Persistent offscreen render target, ping-pong blur textures, and aligned
//! readback staging buffer — reused across frames to eliminate per-frame GPU
//! texture and staging-buffer allocations.

use std::sync::mpsc;

pub(crate) const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const MAX_TRANSIENT_COLOR_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TRANSIENT_BLUR_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TRANSIENT_READBACK_BYTES: u64 = 32 * 1024 * 1024;

/// Decide whether to reuse, grow, or shrink a pooled transient 2D render target
/// without allowing unbounded `max(w) × max(h)` pixel-area accumulation across
/// alternating wide/tall bands.
pub(crate) fn choose_pool_dims(
    cur_w: u32,
    cur_h: u32,
    req_w: u32,
    req_h: u32,
    max_dim: u32,
    cap_bytes: u64,
) -> Option<(u32, u32, bool)> {
    if req_w == 0 || req_h == 0 || req_w > max_dim || req_h > max_dim {
        return None;
    }
    let req_px = u64::from(req_w).checked_mul(u64::from(req_h))?;
    if cur_w > 0 && cur_h > 0 && req_w <= cur_w && req_h <= cur_h {
        let cur_px = u64::from(cur_w) * u64::from(cur_h);
        let cur_bytes = cur_px.saturating_mul(4);
        if cur_bytes > cap_bytes && cur_px > req_px.saturating_mul(4) {
            return Some((req_w, req_h, true));
        }
        return Some((cur_w, cur_h, false));
    }
    let grow_w = req_w.max(cur_w).min(max_dim);
    let grow_h = req_h.max(cur_h).min(max_dim);
    let grow_px = u64::from(grow_w) * u64::from(grow_h);
    let grow_bytes = grow_px.saturating_mul(4);
    if cur_w > 0 && cur_h > 0 && grow_px <= req_px.saturating_mul(4) && grow_bytes <= cap_bytes {
        Some((grow_w, grow_h, true))
    } else {
        Some((req_w, req_h, true))
    }
}

#[inline]
pub(crate) fn aligned_bytes_per_row(width: u32) -> u32 {
    let unpadded = width.saturating_mul(4);
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    unpadded.div_ceil(align) * align
}

pub(crate) struct RenderTargetPool {
    color_tex: Option<wgpu::Texture>,
    color_view: Option<wgpu::TextureView>,
    color_linear_bg: Option<wgpu::BindGroup>,
    cap_w: u32,
    cap_h: u32,

    blur_src_tex: Option<wgpu::Texture>,
    blur_src_view: Option<wgpu::TextureView>,
    blur_src_bg: Option<wgpu::BindGroup>,
    blur_tmp_tex: Option<wgpu::Texture>,
    blur_tmp_view: Option<wgpu::TextureView>,
    blur_tmp_bg: Option<wgpu::BindGroup>,
    blur_cap_w: u32,
    blur_cap_h: u32,

    readback_buf: Option<wgpu::Buffer>,
    readback_cap: u64,
}

impl RenderTargetPool {
    pub(crate) fn new() -> Self {
        Self {
            color_tex: None,
            color_view: None,
            color_linear_bg: None,
            cap_w: 0,
            cap_h: 0,
            blur_src_tex: None,
            blur_src_view: None,
            blur_src_bg: None,
            blur_tmp_tex: None,
            blur_tmp_view: None,
            blur_tmp_bg: None,
            blur_cap_w: 0,
            blur_cap_h: 0,
            readback_buf: None,
            readback_cap: 0,
        }
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::new();
    }

    /// Ensure the offscreen color texture is at least `(width, height)`.
    /// Returns `(&Texture, &TextureView)` or `None` if dims exceed device limits.
    pub(crate) fn ensure_color(
        &mut self,
        device: &wgpu::Device,
        tex_sample_bgl: &wgpu::BindGroupLayout,
        linear_sampler: &wgpu::Sampler,
        width: u32,
        height: u32,
    ) -> Option<(&wgpu::Texture, &wgpu::TextureView)> {
        let max_dim = device.limits().max_texture_dimension_2d;
        let (cur_w, cur_h) = if self.color_tex.is_some() {
            (self.cap_w, self.cap_h)
        } else {
            (0, 0)
        };
        let (alloc_w, alloc_h, realloc) = choose_pool_dims(
            cur_w,
            cur_h,
            width,
            height,
            max_dim,
            MAX_TRANSIENT_COLOR_BYTES,
        )?;
        if realloc {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("diting_gpu.color_target"),
                size: wgpu::Extent3d {
                    width: alloc_w,
                    height: alloc_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: TARGET_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("diting_gpu.color_linear_bg"),
                layout: tex_sample_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(linear_sampler),
                    },
                ],
            });
            self.color_tex = Some(tex);
            self.color_view = Some(view);
            self.color_linear_bg = Some(bg);
            self.cap_w = alloc_w;
            self.cap_h = alloc_h;
        }
        Some((self.color_tex.as_ref()?, self.color_view.as_ref()?))
    }

    /// Ensure the ping-pong backdrop-blur textures and cached bind groups are at
    /// least `(width, height)`. Returns `(blur_cap_w, blur_cap_h)`.
    pub(crate) fn ensure_blur_pair(
        &mut self,
        device: &wgpu::Device,
        tex_sample_bgl: &wgpu::BindGroupLayout,
        linear_sampler: &wgpu::Sampler,
        width: u32,
        height: u32,
    ) -> Option<(u32, u32)> {
        let max_dim = device.limits().max_texture_dimension_2d;
        let (cur_w, cur_h) = if self.blur_src_tex.is_some() {
            (self.blur_cap_w, self.blur_cap_h)
        } else {
            (0, 0)
        };
        let (alloc_w, alloc_h, realloc) = choose_pool_dims(
            cur_w,
            cur_h,
            width,
            height,
            max_dim,
            MAX_TRANSIENT_BLUR_BYTES,
        )?;
        if realloc {
            let mk = |label: &'static str, bg_label: &'static str| {
                let tex = device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: alloc_w,
                        height: alloc_h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: TARGET_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::COPY_DST
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                });
                let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(bg_label),
                    layout: tex_sample_bgl,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(linear_sampler),
                        },
                    ],
                });
                (tex, view, bg)
            };
            let (st, sv, sbg) = mk("diting_gpu.blur_src", "diting_gpu.blur_src_bg");
            let (tt, tv, tbg) = mk("diting_gpu.blur_tmp", "diting_gpu.blur_tmp_bg");
            self.blur_src_tex = Some(st);
            self.blur_src_view = Some(sv);
            self.blur_src_bg = Some(sbg);
            self.blur_tmp_tex = Some(tt);
            self.blur_tmp_view = Some(tv);
            self.blur_tmp_bg = Some(tbg);
            self.blur_cap_w = alloc_w;
            self.blur_cap_h = alloc_h;
        }
        Some((self.blur_cap_w, self.blur_cap_h))
    }

    pub(crate) fn color_tex_and_view(&self) -> Option<(&wgpu::Texture, &wgpu::TextureView)> {
        Some((self.color_tex.as_ref()?, self.color_view.as_ref()?))
    }

    #[allow(clippy::type_complexity)]
    pub(crate) fn blur_and_color(
        &self,
    ) -> Option<(
        &wgpu::Texture,
        &wgpu::TextureView,
        &wgpu::BindGroup,
        &wgpu::Texture,
        &wgpu::TextureView,
        &wgpu::BindGroup,
        &wgpu::TextureView,
        &wgpu::BindGroup,
    )> {
        Some((
            self.color_tex.as_ref()?,
            self.color_view.as_ref()?,
            self.color_linear_bg.as_ref()?,
            self.blur_src_tex.as_ref()?,
            self.blur_src_view.as_ref()?,
            self.blur_src_bg.as_ref()?,
            self.blur_tmp_view.as_ref()?,
            self.blur_tmp_bg.as_ref()?,
        ))
    }

    /// Ensure the staging readback buffer holds at least `total_bytes`,
    /// bounded by `device.limits().max_buffer_size`.
    pub(crate) fn ensure_readback_bytes(
        &mut self,
        device: &wgpu::Device,
        total_bytes: u64,
    ) -> Option<&wgpu::Buffer> {
        let max_buf = device.limits().max_buffer_size;
        if total_bytes == 0 || total_bytes > max_buf {
            return None;
        }
        let oversized = self.readback_cap > MAX_TRANSIENT_READBACK_BYTES
            && self.readback_cap > total_bytes.saturating_mul(4);
        if self.readback_buf.is_none() || total_bytes > self.readback_cap || oversized {
            let cap = if oversized {
                total_bytes
            } else {
                total_bytes.max(self.readback_cap)
            };
            self.readback_buf = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("diting_gpu.readback"),
                size: cap,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }));
            self.readback_cap = cap;
        }
        self.readback_buf.as_ref()
    }

    // Low-level texture-to-readback region copy helper mirroring wgpu copy descriptor fields.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode_copy_region_to_readback(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        src_tex: &wgpu::Texture,
        src_x: u32,
        src_y: u32,
        width: u32,
        height: u32,
        buf_offset: u64,
        padded_bpr: u32,
    ) -> bool {
        let Some(readback_buf) = self.readback_buf.as_ref() else {
            return false;
        };
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: src_tex,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: src_x,
                    y: src_y,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: buf_offset,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        true
    }

    /// Map `0..total_bytes` of the staging readback buffer once and unpack
    /// multiple `(buf_offset, width, height, padded_bpr)` slices in one wait.
    pub(crate) fn finish_batch_readback(
        &self,
        device: &wgpu::Device,
        total_bytes: u64,
        slices: &[(u64, u32, u32, u32)],
    ) -> Option<Vec<Vec<u8>>> {
        let buf = self.readback_buf.as_ref()?;
        let slice = buf.slice(0..total_bytes);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        if device.poll(wgpu::PollType::wait_indefinitely()).is_err() {
            buf.unmap();
            return None;
        }
        let Ok(Ok(())) = rx.recv() else {
            buf.unmap();
            return None;
        };
        let Ok(mapped) = slice.get_mapped_range() else {
            buf.unmap();
            return None;
        };
        let mut results = Vec::with_capacity(slices.len());
        for &(offset, width, height, padded_bpr) in slices {
            let base = offset as usize;
            let unpadded = (width as usize) * 4;
            let padded = padded_bpr as usize;
            let h = height as usize;
            let mut out = vec![0u8; unpadded * h];
            if unpadded == padded {
                out.copy_from_slice(&mapped[base..base + unpadded * h]);
            } else {
                for row in 0..h {
                    let s = base + row * padded;
                    let d = row * unpadded;
                    out[d..d + unpadded].copy_from_slice(&mapped[s..s + unpadded]);
                }
            }
            results.push(out);
        }
        drop(mapped);
        buf.unmap();
        Some(results)
    }

    pub(crate) fn color_dims(&self) -> (u32, u32) {
        (self.cap_w, self.cap_h)
    }

    pub(crate) fn encode_copy_to_readback(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        width: u32,
        height: u32,
    ) -> Option<u32> {
        let bpr = aligned_bytes_per_row(width);
        let needed = u64::from(bpr).checked_mul(u64::from(height))?;
        self.ensure_readback_bytes(device, needed)?;
        let color_tex = self.color_tex.as_ref()?;
        let readback_buf = self.readback_buf.as_ref()?;
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bpr),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        Some(bpr)
    }

    /// Map the staging buffer after submission and copy `(width, height)` RGBA8
    /// rows into `dst` (`width * height * 4` bytes).
    pub(crate) fn finish_readback(
        &self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
        padded_bpr: u32,
        dst: &mut [u8],
    ) -> bool {
        let Some(buf) = self.readback_buf.as_ref() else {
            return false;
        };
        let total = u64::from(padded_bpr) * u64::from(height);
        let slice = buf.slice(0..total);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        if device.poll(wgpu::PollType::wait_indefinitely()).is_err() {
            buf.unmap();
            return false;
        }
        let Ok(Ok(())) = rx.recv() else {
            buf.unmap();
            return false;
        };
        let Ok(mapped) = slice.get_mapped_range() else {
            buf.unmap();
            return false;
        };
        let unpadded = (width as usize) * 4;
        let padded = padded_bpr as usize;
        let h = height as usize;
        if dst.len() >= unpadded * h {
            if unpadded == padded {
                dst[..unpadded * h].copy_from_slice(&mapped[..unpadded * h]);
            } else {
                for row in 0..h {
                    let s = row * padded;
                    let d = row * unpadded;
                    dst[d..d + unpadded].copy_from_slice(&mapped[s..s + unpadded]);
                }
            }
        }
        drop(mapped);
        buf.unmap();
        true
    }
}
