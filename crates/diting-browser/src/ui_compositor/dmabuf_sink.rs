//! Safe `FrameSink` wrappers around Linux/Android DMA-BUF buffers exported by
//! `diting::diting_gpu` (zero `unsafe` in faces — R3):
//! - [`VulkanDmaBufFrameSink`]: true zero-copy Vulkan linear DMA-BUF export
//!   (`VK_KHR_external_memory_fd` + `VK_EXT_external_memory_dma_buf`), presenting
//!   directly from persistent VRAM (`GpuSurfaceId`) with zero CPU readback.
//! - [`DmaBufFrameSink`]: fallback DRM PRIME dumb-buffer DMA-BUF surface for
//!   systems without Vulkan linear DMA-BUF export.

use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;

use diting::diting_gpu::dmabuf::{DmaBufInfo, DmaBufSurface};
use diting::diting_gpu::{
    GpuSurfaceId, VkDmaBufId, destroy_gpu_surface, vk_dmabuf_create, vk_dmabuf_destroy,
    vk_dmabuf_present, vk_dmabuf_scroll_shift_upload_and_present,
    vk_dmabuf_upload_subrects_and_present,
};

use super::shm::{DirtyRect, FrameSink, FrameWrite};

#[inline]
fn rgba_row_to_xrgb(rgba: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        out.push(px[2]); // B
        out.push(px[1]); // G
        out.push(px[0]); // R
        out.push(0xFF); // X
    }
}

/// Zero-copy Linux DRM PRIME DMA-BUF frame sink (1 or 2 `XRGB8888` slots).
///
/// Writes dirty pixel rows directly into the kernel PRIME buffer mapping while
/// the host DRM/KMS compositor scans out the exported `dmabuf` fd(s) via
/// `DRM_IOCTL_PRIME_FD_TO_HANDLE` + `drmModeAddFB2`.
pub struct DmaBufFrameSink {
    surface: DmaBufSurface,
    width: u32,
    height: u32,
    stride: u32,
    double_buffer: bool,
    active_slot: usize,
    shadow_rgba: Vec<u8>,
    row_scratch: Vec<u8>,
}

impl DmaBufFrameSink {
    pub fn create(
        width: u32,
        height: u32,
        double_buffer: bool,
    ) -> io::Result<(Self, DmaBufInfo, Vec<OwnedFd>)> {
        let surface = DmaBufSurface::create(width, height, double_buffer)?;
        let info = surface.info().clone();
        let fds = surface.export_fds()?;
        let total_rgba = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "surface size overflow"))?;
        let sink = Self {
            surface,
            width: info.width,
            height: info.height,
            stride: info.stride,
            double_buffer: info.slots >= 2,
            active_slot: 0,
            shadow_rgba: vec![0u8; total_rgba],
            row_scratch: Vec::with_capacity((width as usize) * 4),
        };
        Ok((sink, info, fds))
    }

    fn next_slot(&mut self) -> (usize, Option<u8>) {
        if self.double_buffer {
            let s = self.active_slot;
            self.active_slot = 1 - self.active_slot;
            (s, Some(s as u8))
        } else {
            (0, None)
        }
    }

    fn flush_shadow_rect(&mut self, slot: usize, x: u32, y: u32, w: u32, h: u32) {
        let row_stride = (self.width as usize) * 4;
        let x_off = (x as usize) * 4;
        let span = (w as usize) * 4;
        for dy in 0..h {
            let sy = (y + dy) as usize;
            let start = sy * row_stride + x_off;
            rgba_row_to_xrgb(
                &self.shadow_rgba[start..start + span],
                &mut self.row_scratch,
            );
            self.surface
                .write_xrgb_row(slot, y + dy, x, &self.row_scratch);
        }
    }
}

impl FrameSink for DmaBufFrameSink {
    fn path(&self) -> &Path {
        Path::new("")
    }

    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn stride(&self) -> u32 {
        self.stride
    }

    fn double_buffered(&self) -> bool {
        self.double_buffer
    }

    fn next_slot_index(&self) -> Option<u8> {
        self.double_buffer.then_some(self.active_slot as u8)
    }

    fn write_full_rgba(&mut self, rgba: &[u8]) -> io::Result<Option<FrameWrite>> {
        if rgba.len() != self.shadow_rgba.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "RGBA length mismatch",
            ));
        }
        if self.shadow_rgba == rgba {
            return Ok(None);
        }
        self.write_full_rgba_force(rgba).map(Some)
    }

    fn write_full_rgba_force(&mut self, rgba: &[u8]) -> io::Result<FrameWrite> {
        if rgba.len() != self.shadow_rgba.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "RGBA length mismatch",
            ));
        }
        self.shadow_rgba.copy_from_slice(rgba);
        let (slot, slot_out) = self.next_slot();
        self.flush_shadow_rect(slot, 0, 0, self.width, self.height);
        let dirty = DirtyRect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        };
        Ok(FrameWrite {
            dirty,
            dirty_rects: vec![dirty],
            slot: slot_out,
        })
    }

    fn write_subrect_rgba(
        &mut self,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> io::Result<Option<FrameWrite>> {
        self.write_subrects_rgba(&[(x, y, w, h, rgba)])
    }

    fn write_subrects_rgba(
        &mut self,
        rects: &[(u32, u32, u32, u32, &[u8])],
    ) -> io::Result<Option<FrameWrite>> {
        let mut changed_rects = Vec::new();
        let row_stride = (self.width as usize) * 4;
        for &(x, y, w, h, rgba) in rects {
            if w == 0
                || h == 0
                || x.saturating_add(w) > self.width
                || y.saturating_add(h) > self.height
            {
                continue;
            }
            let span = (w as usize) * 4;
            if rgba.len() < span * (h as usize) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "subrect RGBA buffer too short",
                ));
            }
            let mut changed = false;
            for dy in 0..h as usize {
                let dst_start = ((y as usize) + dy) * row_stride + (x as usize) * 4;
                let src_start = dy * span;
                let dst = &mut self.shadow_rgba[dst_start..dst_start + span];
                let src = &rgba[src_start..src_start + span];
                if dst != src {
                    dst.copy_from_slice(src);
                    changed = true;
                }
            }
            if changed {
                changed_rects.push(DirtyRect { x, y, w, h });
            }
        }
        if changed_rects.is_empty() {
            return Ok(None);
        }
        let (slot, slot_out) = self.next_slot();
        if self.double_buffer {
            // Double-buffered slots alternate; sync full updated shadow into the
            // newly active back slot so scanout observes the complete scene.
            self.flush_shadow_rect(slot, 0, 0, self.width, self.height);
        } else {
            for r in &changed_rects {
                self.flush_shadow_rect(slot, r.x, r.y, r.w, r.h);
            }
        }
        let mut dirty = changed_rects[0];
        for r in &changed_rects[1..] {
            dirty = dirty.union(*r);
        }
        Ok(Some(FrameWrite {
            dirty,
            dirty_rects: changed_rects,
            slot: slot_out,
        }))
    }

    fn apply_scroll_shift_and_strips(
        &mut self,
        shift_x: i32,
        shift_y: i32,
        strips: &[(u32, u32, u32, u32, &[u8])],
    ) -> io::Result<Option<FrameWrite>> {
        let w = self.width as usize;
        let h = self.height as usize;
        let row_bytes = w * 4;
        if shift_y.unsigned_abs() < self.height && shift_x.unsigned_abs() < self.width {
            let mut shifted = vec![0u8; self.shadow_rgba.len()];
            for dst_y in 0..h {
                let src_y = dst_y as i64 - i64::from(shift_y);
                if src_y < 0 || src_y >= h as i64 {
                    continue;
                }
                let sy = src_y as usize;
                let abs_x = shift_x.unsigned_abs() as usize;
                let copy_bytes = (w - abs_x) * 4;
                let (sx_b, dx_b) = if shift_x >= 0 {
                    (0, abs_x * 4)
                } else {
                    (abs_x * 4, 0)
                };
                shifted[dst_y * row_bytes + dx_b..dst_y * row_bytes + dx_b + copy_bytes]
                    .copy_from_slice(
                        &self.shadow_rgba
                            [sy * row_bytes + sx_b..sy * row_bytes + sx_b + copy_bytes],
                    );
            }
            self.shadow_rgba = shifted;
        }
        for &(x, y, sw, sh, rgba) in strips {
            if sw == 0
                || sh == 0
                || x.saturating_add(sw) > self.width
                || y.saturating_add(sh) > self.height
            {
                continue;
            }
            let span = (sw as usize) * 4;
            if rgba.len() < span * (sh as usize) {
                continue;
            }
            for dy in 0..sh as usize {
                let dst_start = ((y as usize) + dy) * row_bytes + (x as usize) * 4;
                let src_start = dy * span;
                self.shadow_rgba[dst_start..dst_start + span]
                    .copy_from_slice(&rgba[src_start..src_start + span]);
            }
        }
        let (slot, slot_out) = self.next_slot();
        self.flush_shadow_rect(slot, 0, 0, self.width, self.height);
        let dirty = DirtyRect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        };
        Ok(Some(FrameWrite {
            dirty,
            dirty_rects: vec![dirty],
            slot: slot_out,
        }))
    }
}

/// True zero-copy Vulkan → DMA-BUF frame sink (1 or 2 linear `XR24`/`AB24` slots).
///
/// Paired with a persistent VRAM [`GpuSurfaceId`] attached to `BandDiffState`:
/// frames render straight into VRAM with `readback = false`, then blit on GPU
/// into the active exported linear DMA-BUF slot (`vk_dmabuf_present`) so the
/// host DRM/KMS compositor scans out with zero CPU pixel copies.
pub struct VulkanDmaBufFrameSink {
    vk_id: VkDmaBufId,
    surface_id: GpuSurfaceId,
    width: u32,
    height: u32,
    stride: u32,
    double_buffer: bool,
    active_slot: usize,
}

impl VulkanDmaBufFrameSink {
    pub fn create(
        width: u32,
        height: u32,
        double_buffer: bool,
    ) -> io::Result<(Self, GpuSurfaceId, DmaBufInfo, Vec<OwnedFd>)> {
        let (vk_id, info, fds) = vk_dmabuf_create(width, height, double_buffer)?;
        let surface_id = GpuSurfaceId::alloc();
        let sink = Self {
            vk_id,
            surface_id,
            width: info.width,
            height: info.height,
            stride: info.stride,
            double_buffer: info.slots >= 2,
            active_slot: 0,
        };
        Ok((sink, surface_id, info, fds))
    }

    fn peek_slot(&self) -> (usize, Option<u8>) {
        if self.double_buffer {
            (self.active_slot, Some(self.active_slot as u8))
        } else {
            (0, None)
        }
    }

    fn next_slot(&mut self) -> (usize, Option<u8>) {
        if self.double_buffer {
            let s = self.active_slot;
            self.active_slot = 1 - self.active_slot;
            (s, Some(s as u8))
        } else {
            (0, None)
        }
    }

    fn full_dirty(&self) -> DirtyRect {
        DirtyRect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        }
    }
}

impl Drop for VulkanDmaBufFrameSink {
    fn drop(&mut self) {
        vk_dmabuf_destroy(self.vk_id);
        destroy_gpu_surface(self.surface_id);
    }
}

impl FrameSink for VulkanDmaBufFrameSink {
    fn path(&self) -> &Path {
        Path::new("")
    }

    fn width(&self) -> u32 {
        self.width
    }

    fn height(&self) -> u32 {
        self.height
    }

    fn stride(&self) -> u32 {
        self.stride
    }

    fn double_buffered(&self) -> bool {
        self.double_buffer
    }

    fn next_slot_index(&self) -> Option<u8> {
        self.double_buffer.then_some(self.active_slot as u8)
    }

    fn present_gpu_resident(&mut self, dirty_rects: &[[u32; 4]]) -> io::Result<Option<FrameWrite>> {
        let rects: Vec<DirtyRect> = dirty_rects
            .iter()
            .filter_map(|&[x0, y0, x1, y1]| {
                let cx0 = x0.min(self.width);
                let cy0 = y0.min(self.height);
                let cx1 = x1.min(self.width);
                let cy1 = y1.min(self.height);
                (cx1 > cx0 && cy1 > cy0).then_some(DirtyRect {
                    x: cx0,
                    y: cy0,
                    w: cx1 - cx0,
                    h: cy1 - cy0,
                })
            })
            .collect();
        if rects.is_empty() {
            return Ok(None);
        }
        let (slot, _) = self.peek_slot();
        if !vk_dmabuf_present(self.vk_id, self.surface_id, slot) {
            return Err(io::Error::other("Vulkan DMA-BUF GPU present failed"));
        }
        let (_, slot_out) = self.next_slot();
        let mut dirty = rects[0];
        for r in &rects[1..] {
            dirty = dirty.union(*r);
        }
        Ok(Some(FrameWrite {
            dirty,
            dirty_rects: rects,
            slot: slot_out,
        }))
    }

    fn write_full_rgba(&mut self, rgba: &[u8]) -> io::Result<Option<FrameWrite>> {
        self.write_full_rgba_force(rgba).map(Some)
    }

    fn write_full_rgba_force(&mut self, rgba: &[u8]) -> io::Result<FrameWrite> {
        let expected = (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4);
        if rgba.len() != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "RGBA length mismatch",
            ));
        }
        let (slot, _) = self.peek_slot();
        if !vk_dmabuf_upload_subrects_and_present(
            self.vk_id,
            self.surface_id,
            slot,
            &[(0, 0, self.width, self.height, rgba)],
        ) {
            return Err(io::Error::other(
                "Vulkan DMA-BUF CPU-fallback upload failed",
            ));
        }
        let (_, slot_out) = self.next_slot();
        let dirty = self.full_dirty();
        Ok(FrameWrite {
            dirty,
            dirty_rects: vec![dirty],
            slot: slot_out,
        })
    }

    fn write_subrect_rgba(
        &mut self,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> io::Result<Option<FrameWrite>> {
        self.write_subrects_rgba(&[(x, y, w, h, rgba)])
    }

    fn write_subrects_rgba(
        &mut self,
        rects: &[(u32, u32, u32, u32, &[u8])],
    ) -> io::Result<Option<FrameWrite>> {
        let mut out_rects = Vec::new();
        for &(x, y, w, h, _) in rects {
            if w > 0
                && h > 0
                && x.saturating_add(w) <= self.width
                && y.saturating_add(h) <= self.height
            {
                out_rects.push(DirtyRect { x, y, w, h });
            }
        }
        if out_rects.is_empty() {
            return Ok(None);
        }
        let (slot, _) = self.peek_slot();
        if !vk_dmabuf_upload_subrects_and_present(self.vk_id, self.surface_id, slot, rects) {
            return Err(io::Error::other("Vulkan DMA-BUF subrect upload failed"));
        }
        let (_, slot_out) = self.next_slot();
        let mut dirty = out_rects[0];
        for r in &out_rects[1..] {
            dirty = dirty.union(*r);
        }
        Ok(Some(FrameWrite {
            dirty,
            dirty_rects: out_rects,
            slot: slot_out,
        }))
    }

    fn apply_scroll_shift_and_strips(
        &mut self,
        shift_x: i32,
        shift_y: i32,
        strips: &[(u32, u32, u32, u32, &[u8])],
    ) -> io::Result<Option<FrameWrite>> {
        let (slot, _) = self.peek_slot();
        if !vk_dmabuf_scroll_shift_upload_and_present(
            self.vk_id,
            self.surface_id,
            slot,
            shift_x,
            shift_y,
            strips,
        ) {
            return Err(io::Error::other("Vulkan DMA-BUF scroll upload failed"));
        }
        let (_, slot_out) = self.next_slot();
        let dirty = self.full_dirty();
        Ok(Some(FrameWrite {
            dirty,
            dirty_rects: vec![dirty],
            slot: slot_out,
        }))
    }
}
