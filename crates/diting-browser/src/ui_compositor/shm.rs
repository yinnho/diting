//! Frame sinks for the generic UI compositor face.
//!
//! Provides a clean [`FrameSink`] trait decoupling the session render loop from
//! pixel transport:
//! - [`ShmSurface`] (`#[cfg(unix)]`): writes dirty XRGB8888 pixel rows directly
//!   to a POSIX shared-memory file via safe `FileExt::write_all_at` (zero
//!   `mmap`, zero `unsafe` — R3).
//! - [`ChannelFrameSink`] (all platforms): maintains an in-memory RGBA8888
//!   shadow buffer and streams tightly-packed dirty [`FramePatch`] updates over
//!   a Tokio channel for HTTP/WebSocket interactive preview.

#[cfg(unix)]
use std::fs::{File, OpenOptions};
use std::io;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;
use tokio::sync::mpsc;

/// Environment variable overriding the directory where compositor SHM files live.
#[cfg(unix)]
pub const SHM_DIR_ENV: &str = "DITING_UI_SHM_DIR";

#[cfg(unix)]
static NEXT_SHM_SEQ: AtomicU64 = AtomicU64::new(1);

/// Tight bounding rectangle (in surface pixels) modified by a frame update.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DirtyRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl DirtyRect {
    /// Axis-aligned union of two non-empty dirty rectangles.
    pub fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self
            .x
            .saturating_add(self.w)
            .max(other.x.saturating_add(other.w));
        let y1 = self
            .y
            .saturating_add(self.h)
            .max(other.y.saturating_add(other.h));
        Self {
            x: x0,
            y: y0,
            w: x1.saturating_sub(x0),
            h: y1.saturating_sub(y0),
        }
    }
}

/// Outcome of publishing one frame to a [`FrameSink`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameWrite {
    pub dirty: DirtyRect,
    /// Active buffer slot (`Some(0)` or `Some(1)`) when double-buffered;
    /// `None` for single-buffered surfaces so wire frames omit `"slot"`.
    pub slot: Option<u8>,
}

/// Abstract pixel sink consumed by the UI compositor session loop.
///
/// Today backed by [`ShmSurface`] (XRGB8888 over POSIX SHM); structured so a
/// future DMA-BUF / GPU surface can implement the same contract.
pub trait FrameSink {
    fn path(&self) -> &Path;
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    fn stride(&self) -> u32;
    fn double_buffered(&self) -> bool;

    /// Diff a full-surface RGBA8888 frame against the last published pixels
    /// and write only changed rows. Returns `Ok(None)` when zero pixels changed.
    fn write_full_rgba(&mut self, rgba: &[u8]) -> io::Result<Option<FrameWrite>>;

    /// Unconditionally publish a full-surface RGBA8888 frame (used on initial
    /// `open` and `reload` so the host always observes a fresh `frame_ready`).
    fn write_full_rgba_force(&mut self, rgba: &[u8]) -> io::Result<FrameWrite>;

    /// Patch a sub-rectangle `(x, y, w, h)` from a tightly-packed RGBA8888
    /// slice of length `w * h * 4`. Returns `Ok(None)` if no pixels changed.
    fn write_subrect_rgba(
        &mut self,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> io::Result<Option<FrameWrite>>;

    /// Shift the shadow framebuffer by `(shift_x, shift_y)` pixels and paint
    /// newly exposed RGBA8888 strips `(x, y, w, h, rgba)`.
    fn apply_scroll_shift_and_strips(
        &mut self,
        shift_x: i32,
        shift_y: i32,
        strips: &[(u32, u32, u32, u32, &[u8])],
    ) -> io::Result<Option<FrameWrite>>;
}

/// Tightly-packed RGBA8888 pixel patch paired with its surface dirty rectangle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FramePatch {
    pub dirty: DirtyRect,
    pub rgba: Vec<u8>,
}

/// Cross-platform in-memory RGBA8888 [`FrameSink`] that streams tightly-packed
/// dirty [`FramePatch`] updates over a Tokio channel (used by HTTP/WS `/ui`).
pub struct ChannelFrameSink {
    width: u32,
    height: u32,
    stride: u32,
    shadow_rgba: Vec<u8>,
    patch_tx: mpsc::UnboundedSender<FramePatch>,
}

impl ChannelFrameSink {
    pub fn new(
        width: u32,
        height: u32,
        patch_tx: mpsc::UnboundedSender<FramePatch>,
    ) -> io::Result<Self> {
        let width = width.clamp(1, 8192);
        let height = height.clamp(1, 8192);
        let stride = width.checked_mul(4).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "surface stride overflow")
        })?;
        let total_bytes = (stride as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "surface size overflow"))?;
        Ok(Self {
            width,
            height,
            stride,
            shadow_rgba: vec![0u8; total_bytes],
            patch_tx,
        })
    }

    fn extract_rect_rgba(&self, rect: DirtyRect) -> Vec<u8> {
        if rect.x == 0 && rect.y == 0 && rect.w == self.width && rect.h == self.height {
            return self.shadow_rgba.clone();
        }
        let x0 = rect.x.min(self.width) as usize;
        let y0 = rect.y.min(self.height) as usize;
        let x1 = rect.x.saturating_add(rect.w).min(self.width) as usize;
        let y1 = rect.y.saturating_add(rect.h).min(self.height) as usize;
        if x0 >= x1 || y0 >= y1 {
            return Vec::new();
        }
        let row_bytes = (x1 - x0) * 4;
        let stride = self.stride as usize;
        let mut out = Vec::with_capacity(row_bytes * (y1 - y0));
        for y in y0..y1 {
            let start = y * stride + x0 * 4;
            out.extend_from_slice(&self.shadow_rgba[start..start + row_bytes]);
        }
        out
    }

    fn send_patch(&self, dirty: DirtyRect) -> io::Result<FrameWrite> {
        let rgba = self.extract_rect_rgba(dirty);
        self.patch_tx
            .send(FramePatch { dirty, rgba })
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "frame patch channel closed"))?;
        Ok(FrameWrite { dirty, slot: None })
    }

    fn diff_and_update_full(&mut self, rgba: &[u8]) -> io::Result<Option<DirtyRect>> {
        let expected = (self.stride as usize) * (self.height as usize);
        if rgba.len() < expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "RGBA buffer too small: got {} bytes, expected at least {}",
                    rgba.len(),
                    expected
                ),
            ));
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let stride = self.stride as usize;
        let mut min_x = w;
        let mut min_y = h;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut any_dirty = false;

        for y in 0..h {
            let row_off = y * stride;
            let src_row = &rgba[row_off..row_off + stride];
            let dst_row = &mut self.shadow_rgba[row_off..row_off + stride];
            if src_row == dst_row {
                continue;
            }
            for (x, (src_px, dst_px)) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                .enumerate()
            {
                if dst_px != src_px {
                    *dst_px = *src_px;
                    any_dirty = true;
                    if x < min_x {
                        min_x = x;
                    }
                    if x + 1 > max_x {
                        max_x = x + 1;
                    }
                    if y < min_y {
                        min_y = y;
                    }
                    if y + 1 > max_y {
                        max_y = y + 1;
                    }
                }
            }
        }

        if !any_dirty {
            return Ok(None);
        }
        Ok(Some(DirtyRect {
            x: min_x as u32,
            y: min_y as u32,
            w: (max_x - min_x) as u32,
            h: (max_y - min_y) as u32,
        }))
    }

    fn patch_subrect_into_shadow(
        &mut self,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> io::Result<Option<DirtyRect>> {
        let expected = (w as usize) * (h as usize) * 4;
        if rgba.len() < expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "subrect RGBA buffer too small: got {} bytes, expected at least {}",
                    rgba.len(),
                    expected
                ),
            ));
        }
        let x0 = x.min(self.width);
        let y0 = y.min(self.height);
        let x1 = x.saturating_add(w).min(self.width);
        let y1 = y.saturating_add(h).min(self.height);
        if x0 >= x1 || y0 >= y1 {
            return Ok(None);
        }

        let stride = self.stride as usize;
        let sub_stride = (w as usize) * 4;
        let mut min_x = self.width as usize;
        let mut min_y = self.height as usize;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut any_dirty = false;

        for sy in y0..y1 {
            let src_y = (sy - y) as usize;
            let src_row_off = src_y * sub_stride;
            let dst_row_off = (sy as usize) * stride;
            for sx in x0..x1 {
                let src_off = src_row_off + ((sx - x) as usize) * 4;
                let dst_off = dst_row_off + (sx as usize) * 4;
                let src_px = &rgba[src_off..src_off + 4];
                let dst_px = &mut self.shadow_rgba[dst_off..dst_off + 4];
                if dst_px != src_px {
                    dst_px.copy_from_slice(src_px);
                    any_dirty = true;
                    let sx_u = sx as usize;
                    let sy_u = sy as usize;
                    if sx_u < min_x {
                        min_x = sx_u;
                    }
                    if sx_u + 1 > max_x {
                        max_x = sx_u + 1;
                    }
                    if sy_u < min_y {
                        min_y = sy_u;
                    }
                    if sy_u + 1 > max_y {
                        max_y = sy_u + 1;
                    }
                }
            }
        }

        if !any_dirty {
            return Ok(None);
        }
        Ok(Some(DirtyRect {
            x: min_x as u32,
            y: min_y as u32,
            w: (max_x - min_x) as u32,
            h: (max_y - min_y) as u32,
        }))
    }
}

impl FrameSink for ChannelFrameSink {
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
        false
    }

    fn write_full_rgba(&mut self, rgba: &[u8]) -> io::Result<Option<FrameWrite>> {
        let Some(dirty) = self.diff_and_update_full(rgba)? else {
            return Ok(None);
        };
        self.send_patch(dirty).map(Some)
    }

    fn write_full_rgba_force(&mut self, rgba: &[u8]) -> io::Result<FrameWrite> {
        let _ = self.diff_and_update_full(rgba)?;
        let full = DirtyRect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        };
        self.send_patch(full)
    }

    fn write_subrect_rgba(
        &mut self,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> io::Result<Option<FrameWrite>> {
        let Some(dirty) = self.patch_subrect_into_shadow(x, y, w, h, rgba)? else {
            return Ok(None);
        };
        self.send_patch(dirty).map(Some)
    }

    fn apply_scroll_shift_and_strips(
        &mut self,
        shift_x: i32,
        shift_y: i32,
        strips: &[(u32, u32, u32, u32, &[u8])],
    ) -> io::Result<Option<FrameWrite>> {
        let w = self.width as usize;
        let h = self.height as usize;
        let stride = self.stride as usize;
        let shifted = shift_x != 0 || shift_y != 0;

        if shifted {
            let abs_x = shift_x.unsigned_abs() as usize;
            let abs_y = shift_y.unsigned_abs() as usize;
            if abs_x < w && abs_y < h {
                if shift_y > 0 {
                    for dst_y in (abs_y..h).rev() {
                        let src_y = dst_y - abs_y;
                        shift_rgba_row_into(&mut self.shadow_rgba, stride, src_y, dst_y, shift_x);
                    }
                } else {
                    for dst_y in 0..(h - abs_y) {
                        let src_y = dst_y + abs_y;
                        shift_rgba_row_into(&mut self.shadow_rgba, stride, src_y, dst_y, shift_x);
                    }
                }
            }
        }

        let mut dirty: Option<DirtyRect> = if shifted {
            Some(DirtyRect {
                x: 0,
                y: 0,
                w: self.width,
                h: self.height,
            })
        } else {
            None
        };

        for &(sx, sy, sw, sh, rgba) in strips {
            if let Some(sub) = self.patch_subrect_into_shadow(sx, sy, sw, sh, rgba)? {
                dirty = Some(match dirty {
                    Some(prev) => prev.union(sub),
                    None => sub,
                });
            }
        }

        let Some(rect) = dirty else {
            return Ok(None);
        };
        self.send_patch(rect).map(Some)
    }
}

fn shift_rgba_row_into(buf: &mut [u8], stride: usize, src_y: usize, dst_y: usize, shift_x: i32) {
    let abs_bytes = (shift_x.unsigned_abs() as usize).saturating_mul(4);
    if abs_bytes >= stride {
        return;
    }
    let copy_len = stride - abs_bytes;
    let src_row = src_y * stride;
    let dst_row = dst_y * stride;
    if shift_x >= 0 {
        buf.copy_within(src_row..src_row + copy_len, dst_row + abs_bytes);
    } else {
        buf.copy_within(src_row + abs_bytes..src_row + stride, dst_row);
    }
}

/// Safe POSIX shared-memory XRGB8888 surface backed by `FileExt::write_all_at`.
///
/// Pixel layout is little-endian XRGB8888: `[B, G, R, 0x00]`, so reading four
/// bytes with `u32::from_le_bytes` yields `0x00RRGGBB`.
#[cfg(unix)]
pub struct ShmSurface {
    path: PathBuf,
    file: File,
    width: u32,
    height: u32,
    stride: u32,
    double_buffer: bool,
    /// Latest presented pixels in `0x00RRGGBB` format (`width * height`).
    shadow: Vec<u32>,
    /// Reusable single-row byte scratch buffer (`stride` bytes) avoiding
    /// per-frame heap allocations during `write_all_at`.
    row_buf: Vec<u8>,
    /// Next slot index to publish (`0` or `1`) when `double_buffer == true`.
    next_slot: usize,
    /// Tracks whether each slot has received at least one full copy of `shadow`.
    slot_initialized: [bool; 2],
    /// Dirty rectangle of the immediately preceding published frame so a
    /// double-buffered write brings the alternate slot fully up to date.
    prev_dirty: Option<DirtyRect>,
}

#[cfg(unix)]
impl ShmSurface {
    /// Allocate a new `0o600` XRGB8888 SHM surface file sized for `width × height`
    /// (or `2 × width × height` when `double_buffer == true`).
    pub fn create(session: &str, width: u32, height: u32, double_buffer: bool) -> io::Result<Self> {
        let width = width.clamp(1, 8192);
        let height = height.clamp(1, 8192);
        let stride = width.checked_mul(4).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "surface stride overflow")
        })?;
        let slot_bytes = (stride as u64)
            .checked_mul(height as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "surface size overflow"))?;
        let total_bytes = if double_buffer {
            slot_bytes.checked_mul(2).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "surface size overflow")
            })?
        } else {
            slot_bytes
        };

        let dir = resolve_shm_dir();
        if !dir.exists() {
            std::fs::create_dir_all(&dir)?;
        }

        let sanitized = sanitize_session_name(session);
        let pid = std::process::id();
        let seq = NEXT_SHM_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("diting-{sanitized}-{pid}-{seq}.raw"));

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        if let Err(err) = file.set_len(total_bytes) {
            let _ = std::fs::remove_file(&path);
            return Err(err);
        }

        let px_count = (width as usize) * (height as usize);
        Ok(Self {
            path,
            file,
            width,
            height,
            stride,
            double_buffer,
            shadow: vec![0u32; px_count],
            row_buf: vec![0u8; stride as usize],
            next_slot: 0,
            slot_initialized: [false, false],
            prev_dirty: None,
        })
    }

    #[inline]
    fn rgba_to_xrgb(r: u8, g: u8, b: u8) -> u32 {
        ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
    }

    fn slot_byte_offset(&self, slot: usize) -> u64 {
        (slot as u64) * (self.stride as u64) * (self.height as u64)
    }

    /// Write `rect` from `self.shadow` into `slot` via safe `FileExt::write_all_at`.
    fn write_shadow_rect_to_slot(&mut self, slot: usize, rect: DirtyRect) -> io::Result<()> {
        let x0 = rect.x.min(self.width);
        let y0 = rect.y.min(self.height);
        let x1 = rect.x.saturating_add(rect.w).min(self.width);
        let y1 = rect.y.saturating_add(rect.h).min(self.height);
        if x0 >= x1 || y0 >= y1 {
            return Ok(());
        }

        let base_off = self.slot_byte_offset(slot);
        let row_pixels = (x1 - x0) as usize;
        let row_bytes = row_pixels * 4;
        let w = self.width as usize;
        let stride = self.stride as u64;

        for y in y0..y1 {
            let src_start = (y as usize) * w + (x0 as usize);
            let src_slice = &self.shadow[src_start..src_start + row_pixels];
            let dst = &mut self.row_buf[..row_bytes];
            for (i, &px) in src_slice.iter().enumerate() {
                let le = px.to_le_bytes();
                let off = i * 4;
                dst[off] = le[0];
                dst[off + 1] = le[1];
                dst[off + 2] = le[2];
                dst[off + 3] = 0x00;
            }
            let file_off = base_off + (y as u64) * stride + (x0 as u64) * 4;
            self.file.write_all_at(dst, file_off)?;
        }
        self.file.flush()?;
        Ok(())
    }

    /// Publish `cur_dirty` from `self.shadow` into the active slot, bringing the
    /// alternate slot fully up to date when double-buffered.
    fn publish_dirty(&mut self, cur_dirty: DirtyRect) -> io::Result<FrameWrite> {
        if !self.double_buffer {
            self.write_shadow_rect_to_slot(0, cur_dirty)?;
            self.slot_initialized[0] = true;
            self.prev_dirty = Some(cur_dirty);
            return Ok(FrameWrite {
                dirty: cur_dirty,
                slot: None,
            });
        }

        let slot = self.next_slot;
        let write_rect = if !self.slot_initialized[slot] {
            DirtyRect {
                x: 0,
                y: 0,
                w: self.width,
                h: self.height,
            }
        } else if let Some(prev) = self.prev_dirty {
            prev.union(cur_dirty)
        } else {
            cur_dirty
        };

        self.write_shadow_rect_to_slot(slot, write_rect)?;
        self.slot_initialized[slot] = true;
        self.prev_dirty = Some(cur_dirty);
        self.next_slot ^= 1;

        Ok(FrameWrite {
            dirty: cur_dirty,
            slot: Some(slot as u8),
        })
    }

    fn diff_and_update_full(&mut self, rgba: &[u8]) -> io::Result<Option<DirtyRect>> {
        let expected = (self.width as usize) * (self.height as usize) * 4;
        if rgba.len() < expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "RGBA buffer too small: got {} bytes, expected at least {}",
                    rgba.len(),
                    expected
                ),
            ));
        }

        let w = self.width as usize;
        let h = self.height as usize;
        let mut min_x = w;
        let mut min_y = h;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut any_dirty = false;

        for y in 0..h {
            let row_px_off = y * w;
            let row_byte_off = row_px_off * 4;
            let src_row = &rgba[row_byte_off..row_byte_off + w * 4];
            let dst_row = &mut self.shadow[row_px_off..row_px_off + w];
            for (x, chunk) in src_row.as_chunks::<4>().0.iter().enumerate() {
                let px = Self::rgba_to_xrgb(chunk[0], chunk[1], chunk[2]);
                if dst_row[x] != px {
                    dst_row[x] = px;
                    any_dirty = true;
                    if x < min_x {
                        min_x = x;
                    }
                    if x + 1 > max_x {
                        max_x = x + 1;
                    }
                    if y < min_y {
                        min_y = y;
                    }
                    if y + 1 > max_y {
                        max_y = y + 1;
                    }
                }
            }
        }

        if !any_dirty {
            return Ok(None);
        }
        Ok(Some(DirtyRect {
            x: min_x as u32,
            y: min_y as u32,
            w: (max_x - min_x) as u32,
            h: (max_y - min_y) as u32,
        }))
    }

    fn patch_subrect_into_shadow(
        &mut self,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> io::Result<Option<DirtyRect>> {
        let expected = (w as usize) * (h as usize) * 4;
        if rgba.len() < expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "subrect RGBA buffer too small: got {} bytes, expected at least {}",
                    rgba.len(),
                    expected
                ),
            ));
        }
        let x0 = x.min(self.width);
        let y0 = y.min(self.height);
        let x1 = x.saturating_add(w).min(self.width);
        let y1 = y.saturating_add(h).min(self.height);
        if x0 >= x1 || y0 >= y1 {
            return Ok(None);
        }

        let surf_w = self.width as usize;
        let sub_w = w as usize;
        let mut min_x = surf_w;
        let mut min_y = self.height as usize;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut any_dirty = false;

        for sy in y0..y1 {
            let src_y = (sy - y) as usize;
            let src_off = src_y * sub_w * 4;
            let dst_row_off = (sy as usize) * surf_w;
            for sx in x0..x1 {
                let src_x = (sx - x) as usize;
                let off = src_off + src_x * 4;
                let px = Self::rgba_to_xrgb(rgba[off], rgba[off + 1], rgba[off + 2]);
                let dst_idx = dst_row_off + (sx as usize);
                if self.shadow[dst_idx] != px {
                    self.shadow[dst_idx] = px;
                    any_dirty = true;
                    let sx_u = sx as usize;
                    let sy_u = sy as usize;
                    if sx_u < min_x {
                        min_x = sx_u;
                    }
                    if sx_u + 1 > max_x {
                        max_x = sx_u + 1;
                    }
                    if sy_u < min_y {
                        min_y = sy_u;
                    }
                    if sy_u + 1 > max_y {
                        max_y = sy_u + 1;
                    }
                }
            }
        }

        if !any_dirty {
            return Ok(None);
        }
        Ok(Some(DirtyRect {
            x: min_x as u32,
            y: min_y as u32,
            w: (max_x - min_x) as u32,
            h: (max_y - min_y) as u32,
        }))
    }
}

#[cfg(unix)]
impl FrameSink for ShmSurface {
    fn path(&self) -> &Path {
        &self.path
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

    fn write_full_rgba(&mut self, rgba: &[u8]) -> io::Result<Option<FrameWrite>> {
        let Some(dirty) = self.diff_and_update_full(rgba)? else {
            return Ok(None);
        };
        self.publish_dirty(dirty).map(Some)
    }

    fn write_full_rgba_force(&mut self, rgba: &[u8]) -> io::Result<FrameWrite> {
        let _ = self.diff_and_update_full(rgba)?;
        let full = DirtyRect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        };
        self.publish_dirty(full)
    }

    fn write_subrect_rgba(
        &mut self,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> io::Result<Option<FrameWrite>> {
        let Some(dirty) = self.patch_subrect_into_shadow(x, y, w, h, rgba)? else {
            return Ok(None);
        };
        self.publish_dirty(dirty).map(Some)
    }

    fn apply_scroll_shift_and_strips(
        &mut self,
        shift_x: i32,
        shift_y: i32,
        strips: &[(u32, u32, u32, u32, &[u8])],
    ) -> io::Result<Option<FrameWrite>> {
        let w = self.width as usize;
        let h = self.height as usize;
        let shifted = shift_x != 0 || shift_y != 0;

        if shifted {
            let abs_x = shift_x.unsigned_abs() as usize;
            let abs_y = shift_y.unsigned_abs() as usize;
            if abs_x < w && abs_y < h {
                // Vertical + horizontal shift in-place in safe Rust without aliasing.
                if shift_y > 0 {
                    // Content moves down: iterate rows bottom-to-top.
                    for dst_y in (abs_y..h).rev() {
                        let src_y = dst_y - abs_y;
                        shift_row_into(&mut self.shadow, w, src_y, dst_y, shift_x);
                    }
                } else {
                    // Content moves up or stays vertically fixed: iterate top-to-bottom.
                    for dst_y in 0..(h - abs_y) {
                        let src_y = dst_y + abs_y;
                        shift_row_into(&mut self.shadow, w, src_y, dst_y, shift_x);
                    }
                }
            }
        }

        let mut dirty: Option<DirtyRect> = if shifted {
            Some(DirtyRect {
                x: 0,
                y: 0,
                w: self.width,
                h: self.height,
            })
        } else {
            None
        };

        for &(sx, sy, sw, sh, rgba) in strips {
            if let Some(sub) = self.patch_subrect_into_shadow(sx, sy, sw, sh, rgba)? {
                dirty = Some(match dirty {
                    Some(prev) => prev.union(sub),
                    None => sub,
                });
            }
        }

        let Some(rect) = dirty else {
            return Ok(None);
        };
        self.publish_dirty(rect).map(Some)
    }
}

#[cfg(unix)]
fn shift_row_into(buf: &mut [u32], width: usize, src_y: usize, dst_y: usize, shift_x: i32) {
    let abs_x = shift_x.unsigned_abs() as usize;
    if abs_x >= width {
        return;
    }
    let copy_len = width - abs_x;
    let src_row = src_y * width;
    let dst_row = dst_y * width;
    if shift_x >= 0 {
        // Content moves right: copy [0..copy_len] -> [abs_x..width].
        buf.copy_within(src_row..src_row + copy_len, dst_row + abs_x);
    } else {
        // Content moves left: copy [abs_x..width] -> [0..copy_len].
        buf.copy_within(src_row + abs_x..src_row + width, dst_row);
    }
}

#[cfg(unix)]
impl Drop for ShmSurface {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Resolve the backing directory for SHM surface files:
/// `DITING_UI_SHM_DIR` > `/dev/shm` (if a directory) > `std::env::temp_dir()`.
#[cfg(unix)]
pub fn resolve_shm_dir() -> PathBuf {
    if let Ok(val) = std::env::var(SHM_DIR_ENV) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let dev_shm = Path::new("/dev/shm");
    if dev_shm.is_dir() {
        return dev_shm.to_path_buf();
    }
    std::env::temp_dir()
}

/// Sanitize a session identifier into a safe filename token (`[A-Za-z0-9_-]`).
pub fn sanitize_session_name(session: &str) -> String {
    let mut out = String::with_capacity(session.len().min(48));
    for ch in session.chars().take(48) {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "surface".to_string()
    } else {
        out
    }
}
