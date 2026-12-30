//! Bounded 64 MiB VRAM LRU texture cache for decoded images, animating
//! `<canvas>` bitmaps, SVG tiles, and text/form-widget tiles.
//!
//! Includes a small dimension-matched texture free-list so animating canvases
//! (whose `DecodedImage::content_id` increments every frame at constant
//! dimensions) reuse existing VRAM textures via `queue.write_texture` with
//! zero GPU texture reallocation.

use std::collections::VecDeque;

use diting_layout::DecodedImage;
use rustc_hash::FxHashMap;

use crate::target::TARGET_FORMAT;

const MAX_CACHE_ENTRIES: usize = 256;
const MAX_CACHE_VRAM_BYTES: usize = 64 * 1024 * 1024;
const MAX_FREE_POOL: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TexKey {
    Image {
        content_id: u64,
        width: u32,
        height: u32,
    },
    Tile {
        hash: u64,
        width: u32,
        height: u32,
    },
}

pub(crate) struct CachedTex {
    pub texture: wgpu::Texture,
    pub bind_group: wgpu::BindGroup,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    last_used: u64,
    last_used_epoch: u64,
}

pub(crate) struct GpuTextureCache {
    entries: FxHashMap<TexKey, CachedTex>,
    order: VecDeque<TexKey>,
    free_pool: Vec<CachedTex>,
    /// Total VRAM bytes held across both live `entries` AND `free_pool`.
    total_bytes: usize,
    tick: u64,
    /// Monotonic frame/submission epoch; textures used in the current uncommitted
    /// epoch are never recycled through `free_pool` so `queue.write_texture`
    /// cannot overwrite a tile already bound by an earlier draw in the same frame.
    epoch: u64,
}

impl GpuTextureCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: FxHashMap::default(),
            order: VecDeque::new(),
            free_pool: Vec::new(),
            total_bytes: 0,
            tick: 0,
            epoch: 1,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.free_pool.clear();
        self.total_bytes = 0;
    }

    /// Advance the frame/submission epoch so previously submitted textures
    /// become eligible for dimension-matched `free_pool` reuse on eviction.
    pub(crate) fn begin_frame(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
    }

    #[cfg(test)]
    pub(crate) fn total_vram_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(test)]
    pub(crate) fn tracked_vram_bytes(&self) -> usize {
        self.entries.values().map(|e| e.bytes).sum::<usize>()
            + self.free_pool.iter().map(|e| e.bytes).sum::<usize>()
    }

    pub(crate) fn get_bind_group(&mut self, key: TexKey) -> Option<wgpu::BindGroup> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let epoch = self.epoch;
        let entry = self.entries.get_mut(&key)?;
        entry.last_used = tick;
        entry.last_used_epoch = epoch;
        Some(entry.bind_group.clone())
    }

    pub(crate) fn ensure_decoded_image(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        tex_bgl: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        img: &DecodedImage,
    ) -> Option<wgpu::BindGroup> {
        let key = TexKey::Image {
            content_id: img.content_id(),
            width: img.width,
            height: img.height,
        };
        if let Some(bg) = self.get_bind_group(key) {
            return Some(bg);
        }
        self.upload(
            device, queue, tex_bgl, sampler, key, img.width, img.height, &img.rgba,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ensure_tile(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        tex_bgl: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        hash: u64,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Option<wgpu::BindGroup> {
        let key = TexKey::Tile {
            hash,
            width,
            height,
        };
        if let Some(bg) = self.get_bind_group(key) {
            return Some(bg);
        }
        self.upload(device, queue, tex_bgl, sampler, key, width, height, rgba)
    }

    #[allow(clippy::too_many_arguments)]
    fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        tex_bgl: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
        key: TexKey,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Option<wgpu::BindGroup> {
        let max_dim = device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return None;
        }
        let bytes = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if rgba.len() < bytes || bytes > MAX_CACHE_VRAM_BYTES {
            return None;
        }

        // First evict by entry count; when reusing an exact-size `free_pool`
        // slot, VRAM bytes stay unchanged so live entries are preserved.
        let mut reused_from_pool = self
            .free_pool
            .iter()
            .position(|t| t.width == width && t.height == height)
            .map(|idx| self.free_pool.swap_remove(idx));

        if reused_from_pool.is_some() {
            while self.entries.len() >= MAX_CACHE_ENTRIES {
                let allow_pool = self.total_bytes <= MAX_CACHE_VRAM_BYTES;
                if !self.evict_one(allow_pool) {
                    break;
                }
            }
        } else {
            // Evict free-pool textures before live entries when reclaiming VRAM
            // so total VRAM (entries + free_pool) never exceeds 64 MiB.
            while self.entries.len() >= MAX_CACHE_ENTRIES
                || self.total_bytes.saturating_add(bytes) > MAX_CACHE_VRAM_BYTES
            {
                if self.total_bytes.saturating_add(bytes) > MAX_CACHE_VRAM_BYTES
                    && let Some(dropped) = self.free_pool.pop()
                {
                    self.total_bytes = self.total_bytes.saturating_sub(dropped.bytes);
                    continue;
                }
                let allow_pool = self.total_bytes.saturating_add(bytes) <= MAX_CACHE_VRAM_BYTES;
                if !self.evict_one(allow_pool) {
                    break;
                }
            }
            // Check again if eviction parked a matching-size texture in `free_pool`.
            if let Some(idx) = self
                .free_pool
                .iter()
                .position(|t| t.width == width && t.height == height)
            {
                reused_from_pool = Some(self.free_pool.swap_remove(idx));
            }
        }

        let mut slot = if let Some(slot) = reused_from_pool {
            // Bytes for `slot` are already counted in `self.total_bytes`.
            slot
        } else {
            if self.entries.len() >= MAX_CACHE_ENTRIES
                || self.total_bytes.saturating_add(bytes) > MAX_CACHE_VRAM_BYTES
            {
                return None;
            }
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("diting_gpu.cached_tex"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: TARGET_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("diting_gpu.cached_tex_bg"),
                layout: tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ],
            });
            self.total_bytes = self.total_bytes.saturating_add(bytes);
            CachedTex {
                texture,
                bind_group,
                width,
                height,
                bytes,
                last_used: 0,
                last_used_epoch: self.epoch,
            }
        };

        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &slot.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rgba[..bytes],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        self.tick = self.tick.wrapping_add(1);
        slot.last_used = self.tick;
        slot.last_used_epoch = self.epoch;
        let bg = slot.bind_group.clone();
        self.entries.insert(key, slot);
        self.order.push_back(key);
        Some(bg)
    }

    fn evict_one(&mut self, allow_free_pool: bool) -> bool {
        // Pick the truly least-recently-used key among a small FIFO prefix.
        let sample = self.order.len().min(16);
        if sample == 0 {
            return false;
        }
        let mut best_pos = 0usize;
        let mut best_tick = u64::MAX;
        for (pos, key) in self.order.iter().take(sample).enumerate() {
            let tick = self.entries.get(key).map_or(0, |e| e.last_used);
            if tick < best_tick {
                best_tick = tick;
                best_pos = pos;
            }
        }
        let Some(evict_key) = self.order.remove(best_pos) else {
            return false;
        };
        if let Some(removed) = self.entries.remove(&evict_key) {
            // Only park previously-submitted textures in `free_pool` (and keep
            // their bytes counted in `self.total_bytes`). Textures referenced in
            // the current uncommitted epoch are dropped from the cache while
            // cloned `BindGroup` handles keep their backing GPU texture intact
            // until the command buffer finishes.
            if allow_free_pool
                && removed.last_used_epoch != self.epoch
                && self.free_pool.len() < MAX_FREE_POOL
                && removed.bytes <= 8 * 1024 * 1024
            {
                self.free_pool.push(removed);
            } else {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        true
    }
}
