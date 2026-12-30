//! Persistent per-session GPU framebuffer textures (`GpuSurfacePool`) for
//! zero-copy VRAM compositing, dirty-rect sub-region updates, and GPU-side
//! `ScrollShift` blits.

use std::sync::atomic::{AtomicU64, Ordering};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::target::TARGET_FORMAT;

const MAX_SURFACES: usize = 8;
const MAX_SURFACE_VRAM_BYTES: usize = 64 * 1024 * 1024;

static NEXT_SURFACE_ID: AtomicU64 = AtomicU64::new(1);

/// Opaque handle to a persistent GPU-resident viewport surface owned by a
/// compositor / diff session. Call [`crate::destroy_gpu_surface`] on drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GpuSurfaceId(u64);

impl GpuSurfaceId {
    pub fn alloc() -> Self {
        Self(NEXT_SURFACE_ID.fetch_add(1, Ordering::Relaxed))
    }

    pub fn raw(self) -> u64 {
        self.0
    }
}

pub(crate) struct GpuSurfaceEntry {
    pub texture: wgpu::Texture,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub initialized: bool,
    pub last_used: u64,
}

pub(crate) struct GpuSurfacePool {
    entries: FxHashMap<GpuSurfaceId, GpuSurfaceEntry>,
    pinned: FxHashSet<GpuSurfaceId>,
    total_bytes: usize,
    tick: u64,
}

impl GpuSurfacePool {
    pub(crate) fn new() -> Self {
        Self {
            entries: FxHashMap::default(),
            pinned: FxHashSet::default(),
            total_bytes: 0,
            tick: 0,
        }
    }

    pub(crate) fn pin(&mut self, id: GpuSurfaceId) {
        self.pinned.insert(id);
    }

    pub(crate) fn unpin(&mut self, id: GpuSurfaceId) {
        self.pinned.remove(&id);
    }

    #[cfg(test)]
    pub(crate) fn is_pinned(&self, id: GpuSurfaceId) -> bool {
        self.pinned.contains(&id)
    }

    fn evict_entry(&mut self, id: GpuSurfaceId) {
        if let Some(removed) = self.entries.remove(&id) {
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        }
    }

    pub(crate) fn remove(&mut self, id: GpuSurfaceId) {
        self.evict_entry(id);
        self.pinned.remove(&id);
    }

    pub(crate) fn get(&self, id: GpuSurfaceId) -> Option<&GpuSurfaceEntry> {
        self.entries.get(&id)
    }

    pub(crate) fn mark_initialized(&mut self, id: GpuSurfaceId) {
        self.tick = self.tick.wrapping_add(1);
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.initialized = true;
            entry.last_used = self.tick;
        }
    }

    pub(crate) fn ensure(
        &mut self,
        device: &wgpu::Device,
        id: GpuSurfaceId,
        width: u32,
        height: u32,
    ) -> Option<&GpuSurfaceEntry> {
        let max_dim = device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return None;
        }
        let bytes = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if bytes > MAX_SURFACE_VRAM_BYTES {
            return None;
        }
        let needs_alloc = match self.entries.get(&id) {
            Some(e) => e.width != width || e.height != height,
            None => true,
        };
        if needs_alloc {
            // Preserve `id`'s pin across resize reallocations.
            self.evict_entry(id);
            while self.entries.len() >= MAX_SURFACES
                || self.total_bytes.saturating_add(bytes) > MAX_SURFACE_VRAM_BYTES
            {
                let Some((&oldest_id, _)) = self
                    .entries
                    .iter()
                    .filter(|(eid, _)| !self.pinned.contains(eid))
                    .min_by_key(|(_, e)| e.last_used)
                else {
                    break;
                };
                self.evict_entry(oldest_id);
            }
            if self.entries.len() >= MAX_SURFACES
                || self.total_bytes.saturating_add(bytes) > MAX_SURFACE_VRAM_BYTES
            {
                return None;
            }
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("diting_gpu.persistent_surface"),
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
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            self.tick = self.tick.wrapping_add(1);
            self.total_bytes = self.total_bytes.saturating_add(bytes);
            self.entries.insert(
                id,
                GpuSurfaceEntry {
                    texture,
                    width,
                    height,
                    bytes,
                    initialized: false,
                    last_used: self.tick,
                },
            );
        } else {
            self.tick = self.tick.wrapping_add(1);
            if let Some(e) = self.entries.get_mut(&id) {
                e.last_used = self.tick;
            }
        }
        self.entries.get(&id)
    }
}
