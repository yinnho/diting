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
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::mpsc;

/// Default safety timeout before reclaiming an un-released double-buffered
/// slot when a synced host stops sending `frame_released` acknowledgements.
pub(crate) const SLOT_RELEASE_SAFETY_TIMEOUT: Duration = Duration::from_millis(150);

/// Per-slot host scanout synchronization tracker for double-buffered sinks
/// (`ShmSurface`, `DmaBufFrameSink`, `VulkanDmaBufFrameSink`).
///
/// Starts in backwards-compatible legacy mode (`sync_enabled == false`) so
/// hosts that never send `frame_released` are never delayed. Auto-activates on
/// the first `frame_released` command from the host so in-flight slots are not
/// overwritten while DRM/KMS is scanning them out (bounded by a safety timeout
/// so a stalled host cannot deadlock rendering).
#[derive(Clone, Debug)]
pub(crate) struct SlotSyncState {
    in_flight: [bool; 2],
    in_flight_since: [Option<Instant>; 2],
    sync_enabled: bool,
    safety_timeout: Duration,
}

impl SlotSyncState {
    pub(crate) fn new(safety_timeout: Duration) -> Self {
        Self {
            in_flight: [false; 2],
            in_flight_since: [None; 2],
            sync_enabled: false,
            safety_timeout,
        }
    }

    pub(crate) fn mark_published(&mut self, slot: u8, now: Instant) {
        let idx = usize::from(slot);
        if idx < 2 {
            self.in_flight[idx] = true;
            self.in_flight_since[idx] = Some(now);
        }
    }

    /// Record a host `frame_released` acknowledgement for `slot`.
    /// Auto-activates tear-free synchronization on the first valid call.
    pub(crate) fn mark_released(&mut self, slot: u8) -> bool {
        let idx = usize::from(slot);
        if idx >= 2 {
            return false;
        }
        self.sync_enabled = true;
        self.in_flight[idx] = false;
        self.in_flight_since[idx] = None;
        true
    }

    /// Returns `Some(unblock_at)` when `slot` is currently blocked because the
    /// synced host has not released it yet and the safety timeout has not
    /// elapsed.
    pub(crate) fn blocked_until(&self, slot: u8, now: Instant) -> Option<Instant> {
        if !self.sync_enabled {
            return None;
        }
        let idx = usize::from(slot);
        if idx >= 2 || !self.in_flight[idx] {
            return None;
        }
        let since = self.in_flight_since[idx]?;
        let deadline = since + self.safety_timeout;
        (now < deadline).then_some(deadline)
    }

    #[cfg(test)]
    pub(crate) fn sync_enabled(&self) -> bool {
        self.sync_enabled
    }

    #[cfg(test)]
    pub(crate) fn is_in_flight(&self, slot: u8) -> bool {
        let idx = usize::from(slot);
        idx < 2 && self.in_flight[idx]
    }
}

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
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameWrite {
    pub dirty: DirtyRect,
    /// Disjoint dirty rectangles written for this frame (1 entry for a single
    /// rect / full frame; up to 8 entries for multi-rect incremental frames).
    pub dirty_rects: Vec<DirtyRect>,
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

    /// Next buffer slot index (`Some(0)` or `Some(1)`) that will be written on
    /// the next publish when double-buffered, or `None` when single-buffered.
    fn next_slot_index(&self) -> Option<u8> {
        None
    }

    /// Diff a full-surface RGBA8888 frame against the last published pixels
    /// and write only changed rows. Returns `Ok(None)` when zero pixels changed.
    fn write_full_rgba(&mut self, rgba: &[u8]) -> io::Result<Option<FrameWrite>>;

    /// Unconditionally publish a full-surface RGBA8888 frame (used on initial
    /// `open` and `reload` so the host always observes a fresh `frame_ready`).
    fn write_full_rgba_force(&mut self, rgba: &[u8]) -> io::Result<FrameWrite>;

    /// Unconditionally publish a full-surface RGBA8888 frame, allowing bounded
    /// channel sinks to coalesce under backpressure (`Ok(None)`) instead of
    /// failing the session.
    fn write_full_rgba_force_coalescing(&mut self, rgba: &[u8]) -> io::Result<Option<FrameWrite>> {
        self.write_full_rgba_force(rgba).map(Some)
    }

    /// True when the sink dropped a previous patch due to bounded-channel
    /// backpressure and needs to emit a coalesced full frame once space opens.
    fn has_pending_backpressure_frame(&self) -> bool {
        false
    }

    /// Attempt to flush a previously coalesced backpressure frame from the
    /// sink's shadow buffer without re-rasterizing.
    fn flush_pending_backpressure_frame(&mut self) -> io::Result<Option<FrameWrite>> {
        Ok(None)
    }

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

    /// Patch multiple disjoint sub-rectangles `(x, y, w, h, rgba)` in one
    /// frame publish without unioning distant regions into a single huge write.
    fn write_subrects_rgba(
        &mut self,
        rects: &[(u32, u32, u32, u32, &[u8])],
    ) -> io::Result<Option<FrameWrite>>;

    /// Shift the shadow framebuffer by `(shift_x, shift_y)` pixels and paint
    /// newly exposed RGBA8888 strips `(x, y, w, h, rgba)`.
    fn apply_scroll_shift_and_strips(
        &mut self,
        shift_x: i32,
        shift_y: i32,
        strips: &[(u32, u32, u32, u32, &[u8])],
    ) -> io::Result<Option<FrameWrite>>;

    /// Present pixels already rasterized into the session's persistent VRAM
    /// `GpuSurfaceId` straight into the exported DMA-BUF slot (zero CPU copy).
    fn present_gpu_resident(
        &mut self,
        _dirty_rects: &[[u32; 4]],
    ) -> io::Result<Option<FrameWrite>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "frame sink does not support zero-copy GPU presentation",
        ))
    }
}

/// Tightly-packed RGBA8888 pixel patch paired with its surface dirty rectangle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FramePatch {
    pub dirty: DirtyRect,
    pub rgba: Vec<u8>,
}

/// Cross-platform in-memory RGBA8888 [`FrameSink`] that streams tightly-packed
/// dirty [`FramePatch`] updates over a bounded Tokio channel (used by HTTP/WS
/// `/ui`), coalescing into a full-frame catchup when a slow reader fills the
/// channel.
pub struct ChannelFrameSink {
    width: u32,
    height: u32,
    stride: u32,
    shadow_rgba: Vec<u8>,
    patch_tx: mpsc::Sender<FramePatch>,
    needs_full_frame: bool,
}

impl ChannelFrameSink {
    pub fn new(width: u32, height: u32, patch_tx: mpsc::Sender<FramePatch>) -> io::Result<Self> {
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
            needs_full_frame: false,
        })
    }

    fn full_dirty(&self) -> DirtyRect {
        DirtyRect {
            x: 0,
            y: 0,
            w: self.width,
            h: self.height,
        }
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

    fn send_patch_opt(&mut self, dirty: DirtyRect) -> io::Result<Option<FrameWrite>> {
        self.send_patch_with_rects_opt(dirty, vec![dirty])
    }

    fn send_patch_with_rects_opt(
        &mut self,
        dirty: DirtyRect,
        dirty_rects: Vec<DirtyRect>,
    ) -> io::Result<Option<FrameWrite>> {
        let (effective_dirty, effective_rects) = if self.needs_full_frame {
            let full = self.full_dirty();
            (full, vec![full])
        } else {
            (dirty, dirty_rects)
        };
        match self.patch_tx.try_reserve() {
            Ok(permit) => {
                let rgba = self.extract_rect_rgba(effective_dirty);
                permit.send(FramePatch {
                    dirty: effective_dirty,
                    rgba,
                });
                self.needs_full_frame = false;
                Ok(Some(FrameWrite {
                    dirty: effective_dirty,
                    dirty_rects: effective_rects,
                    slot: None,
                }))
            }
            Err(mpsc::error::TrySendError::Full(())) => {
                self.needs_full_frame = true;
                Ok(None)
            }
            Err(mpsc::error::TrySendError::Closed(())) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "frame patch channel closed",
            )),
        }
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
            return self.flush_pending_backpressure_frame();
        };
        self.send_patch_opt(dirty)
    }

    fn write_full_rgba_force(&mut self, rgba: &[u8]) -> io::Result<FrameWrite> {
        let _ = self.diff_and_update_full(rgba)?;
        let full = self.full_dirty();
        self.send_patch_opt(full)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "frame patch channel full; full-frame catchup deferred",
            )
        })
    }

    fn write_full_rgba_force_coalescing(&mut self, rgba: &[u8]) -> io::Result<Option<FrameWrite>> {
        let _ = self.diff_and_update_full(rgba)?;
        let full = self.full_dirty();
        self.send_patch_opt(full)
    }

    fn has_pending_backpressure_frame(&self) -> bool {
        self.needs_full_frame
    }

    fn flush_pending_backpressure_frame(&mut self) -> io::Result<Option<FrameWrite>> {
        if !self.needs_full_frame {
            return Ok(None);
        }
        let full = self.full_dirty();
        self.send_patch_opt(full)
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
            return self.flush_pending_backpressure_frame();
        };
        self.send_patch_opt(dirty)
    }

    fn write_subrects_rgba(
        &mut self,
        rects: &[(u32, u32, u32, u32, &[u8])],
    ) -> io::Result<Option<FrameWrite>> {
        let mut changed: Vec<DirtyRect> = Vec::with_capacity(rects.len());
        let mut union: Option<DirtyRect> = None;
        for &(x, y, w, h, rgba) in rects {
            if let Some(sub) = self.patch_subrect_into_shadow(x, y, w, h, rgba)? {
                union = Some(match union {
                    Some(prev) => prev.union(sub),
                    None => sub,
                });
                changed.push(sub);
            }
        }
        let Some(dirty) = union else {
            return self.flush_pending_backpressure_frame();
        };
        self.send_patch_with_rects_opt(dirty, changed)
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
            return self.flush_pending_backpressure_frame();
        };
        self.send_patch_opt(rect)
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
    /// Reusable multi-row byte scratch buffer (up to `SHM_WRITE_CHUNK_ROWS`
    /// rows × `stride` bytes) so tall dirty regions issue chunked `write_all_at`
    /// syscalls instead of one syscall per scanline.
    chunk_buf: Vec<u8>,
    /// Next slot index to publish (`0` or `1`) when `double_buffer == true`.
    next_slot: usize,
    /// Tracks whether each slot has received at least one full copy of `shadow`.
    slot_initialized: [bool; 2],
    /// Dirty rectangles of the immediately preceding published frame so a
    /// double-buffered write brings the alternate slot fully up to date
    /// without unioning distant regions.
    prev_dirty_rects: Vec<DirtyRect>,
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
        let chunk_rows = (height as usize).clamp(1, SHM_WRITE_CHUNK_ROWS);
        let chunk_bytes = chunk_rows.saturating_mul(stride as usize);
        Ok(Self {
            path,
            file,
            width,
            height,
            stride,
            double_buffer,
            shadow: vec![0u32; px_count],
            chunk_buf: vec![0u8; chunk_bytes],
            next_slot: 0,
            slot_initialized: [false, false],
            prev_dirty_rects: Vec::new(),
        })
    }

    #[inline]
    fn rgba_to_xrgb(r: u8, g: u8, b: u8) -> u32 {
        ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
    }

    fn slot_byte_offset(&self, slot: usize) -> u64 {
        (slot as u64) * (self.stride as u64) * (self.height as u64)
    }

    /// Write `rect` from `self.shadow` into `slot` via safe `FileExt::write_all_at`
    /// without flushing so multi-rect publishes batch a single flush.
    ///
    /// Full-width or tall rectangles batch up to `SHM_WRITE_CHUNK_ROWS`
    /// contiguous scanlines per `pwrite` syscall (replacing ~1,800 syscalls on
    /// a tall canvas update with ~29), while small narrow rects write only
    /// their exact column span.
    fn write_shadow_rect_to_slot_unflushed(
        &mut self,
        slot: usize,
        rect: DirtyRect,
    ) -> io::Result<()> {
        let x0 = rect.x.min(self.width);
        let y0 = rect.y.min(self.height);
        let x1 = rect.x.saturating_add(rect.w).min(self.width);
        let y1 = rect.y.saturating_add(rect.h).min(self.height);
        if x0 >= x1 || y0 >= y1 {
            return Ok(());
        }

        let base_off = self.slot_byte_offset(slot);
        let rect_w = x1 - x0;
        let rect_h = y1 - y0;
        let w = self.width as usize;
        let stride = self.stride as usize;
        let stride_u64 = self.stride as u64;

        let use_full_row_chunks = (x0 == 0 && x1 == self.width)
            || rect_h >= 48
            || (rect_h >= 16 && rect_w.saturating_mul(4) >= self.width);

        if use_full_row_chunks {
            let max_chunk_rows = (self.chunk_buf.len() / stride).max(1);
            let mut y = y0 as usize;
            let y_end = y1 as usize;
            while y < y_end {
                let rows = (y_end - y).min(max_chunk_rows);
                let src = &self.shadow[y * w..(y + rows) * w];
                let out_bytes = rows * stride;
                let dst = &mut self.chunk_buf[..out_bytes];
                for (dst_px, &px) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.iter()) {
                    *dst_px = (px & 0x00FF_FFFF).to_le_bytes();
                }
                let file_off = base_off + (y as u64) * stride_u64;
                self.file.write_all_at(dst, file_off)?;
                y += rows;
            }
            return Ok(());
        }

        let row_pixels = rect_w as usize;
        let row_bytes = row_pixels * 4;
        for y in y0..y1 {
            let src_start = (y as usize) * w + (x0 as usize);
            let src_slice = &self.shadow[src_start..src_start + row_pixels];
            let dst = &mut self.chunk_buf[..row_bytes];
            for (dst_px, &px) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src_slice.iter()) {
                *dst_px = (px & 0x00FF_FFFF).to_le_bytes();
            }
            let file_off = base_off + (y as u64) * stride_u64 + (x0 as u64) * 4;
            self.file.write_all_at(dst, file_off)?;
        }
        Ok(())
    }

    /// Publish one dirty rect from `self.shadow` into the active slot.
    fn publish_dirty(&mut self, cur_dirty: DirtyRect) -> io::Result<FrameWrite> {
        self.publish_dirty_rects(&[cur_dirty])
    }

    /// Publish one or more dirty rects from `self.shadow` into the active slot,
    /// bringing the alternate slot up to date when double-buffered without
    /// unioning distant rects into one full-span copy.
    fn publish_dirty_rects(&mut self, cur_rects: &[DirtyRect]) -> io::Result<FrameWrite> {
        let union_dirty = cur_rects
            .iter()
            .copied()
            .reduce(DirtyRect::union)
            .unwrap_or(DirtyRect {
                x: 0,
                y: 0,
                w: 0,
                h: 0,
            });
        let dirty_rects = cur_rects.to_vec();
        if !self.double_buffer {
            for &r in cur_rects {
                self.write_shadow_rect_to_slot_unflushed(0, r)?;
            }
            self.file.flush()?;
            self.slot_initialized[0] = true;
            self.prev_dirty_rects = dirty_rects.clone();
            return Ok(FrameWrite {
                dirty: union_dirty,
                dirty_rects,
                slot: None,
            });
        }

        let slot = self.next_slot;
        if !self.slot_initialized[slot] {
            self.write_shadow_rect_to_slot_unflushed(
                slot,
                DirtyRect {
                    x: 0,
                    y: 0,
                    w: self.width,
                    h: self.height,
                },
            )?;
        } else {
            let mut to_write: Vec<DirtyRect> =
                Vec::with_capacity(self.prev_dirty_rects.len() + cur_rects.len());
            for &r in self.prev_dirty_rects.iter().chain(cur_rects.iter()) {
                if r.w == 0 || r.h == 0 {
                    continue;
                }
                if let Some(existing) = to_write.iter_mut().find(|e| dirty_rects_overlap(**e, r)) {
                    *existing = existing.union(r);
                } else {
                    to_write.push(r);
                }
            }
            for r in to_write {
                self.write_shadow_rect_to_slot_unflushed(slot, r)?;
            }
        }
        self.file.flush()?;
        self.slot_initialized[slot] = true;
        self.prev_dirty_rects = dirty_rects.clone();
        self.next_slot ^= 1;

        Ok(FrameWrite {
            dirty: union_dirty,
            dirty_rects,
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
            let mut row_first: Option<usize> = None;
            let mut row_last = 0usize;
            for (x, (chunk, dst_px)) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.iter_mut())
                .enumerate()
            {
                let px = Self::rgba_to_xrgb(chunk[0], chunk[1], chunk[2]);
                if *dst_px != px {
                    *dst_px = px;
                    if row_first.is_none() {
                        row_first = Some(x);
                    }
                    row_last = x + 1;
                }
            }
            if let Some(fx) = row_first {
                if !any_dirty {
                    any_dirty = true;
                    min_y = y;
                }
                max_y = y + 1;
                if fx < min_x {
                    min_x = fx;
                }
                if row_last > max_x {
                    max_x = row_last;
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

        let x0_u = x0 as usize;
        let row_px = (x1 - x0) as usize;
        let src_x0 = (x0 - x) as usize;
        for sy in y0..y1 {
            let src_y = (sy - y) as usize;
            let src_byte_start = (src_y * sub_w + src_x0) * 4;
            let src_row = &rgba[src_byte_start..src_byte_start + row_px * 4];
            let dst_start = (sy as usize) * surf_w + x0_u;
            let dst_row = &mut self.shadow[dst_start..dst_start + row_px];
            let mut row_first: Option<usize> = None;
            let mut row_last = 0usize;
            for (dx, (chunk, dst_px)) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(dst_row.iter_mut())
                .enumerate()
            {
                let px = Self::rgba_to_xrgb(chunk[0], chunk[1], chunk[2]);
                if *dst_px != px {
                    *dst_px = px;
                    if row_first.is_none() {
                        row_first = Some(dx);
                    }
                    row_last = dx + 1;
                }
            }
            if let Some(fx) = row_first {
                let sy_u = sy as usize;
                if !any_dirty {
                    any_dirty = true;
                    min_y = sy_u;
                }
                max_y = sy_u + 1;
                let gx0 = x0_u + fx;
                let gx1 = x0_u + row_last;
                if gx0 < min_x {
                    min_x = gx0;
                }
                if gx1 > max_x {
                    max_x = gx1;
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

    fn next_slot_index(&self) -> Option<u8> {
        self.double_buffer.then_some(self.next_slot as u8)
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

    fn write_subrects_rgba(
        &mut self,
        rects: &[(u32, u32, u32, u32, &[u8])],
    ) -> io::Result<Option<FrameWrite>> {
        let mut changed: Vec<DirtyRect> = Vec::with_capacity(rects.len());
        for &(x, y, w, h, rgba) in rects {
            if let Some(sub) = self.patch_subrect_into_shadow(x, y, w, h, rgba)? {
                changed.push(sub);
            }
        }
        if changed.is_empty() {
            return Ok(None);
        }
        self.publish_dirty_rects(&changed).map(Some)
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

/// Maximum scanlines packed into one contiguous `FileExt::write_all_at`
/// syscall in `ShmSurface`. 64 rows at 1080p = 276 KiB.
#[cfg(unix)]
const SHM_WRITE_CHUNK_ROWS: usize = 64;

#[cfg(unix)]
fn dirty_rects_overlap(a: DirtyRect, b: DirtyRect) -> bool {
    let ax1 = a.x.saturating_add(a.w);
    let ay1 = a.y.saturating_add(a.h);
    let bx1 = b.x.saturating_add(b.w);
    let by1 = b.y.saturating_add(b.h);
    a.x < bx1 && b.x < ax1 && a.y < by1 && b.y < ay1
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
/// `DITING_UI_SHM_DIR` > writable `/dev/shm` > writable `/tmp` (on Linux/Android,
/// avoiding Android's `/data/local/tmp` flash storage) > `std::env::temp_dir()`.
#[cfg(unix)]
pub fn resolve_shm_dir() -> PathBuf {
    let env_override = std::env::var(SHM_DIR_ENV).ok();
    let prefer_tmp = cfg!(any(target_os = "linux", target_os = "android"));
    resolve_shm_dir_from(
        env_override.as_deref(),
        Path::new("/dev/shm"),
        prefer_tmp.then_some(Path::new("/tmp")),
        std::env::temp_dir(),
    )
}

#[cfg(unix)]
fn is_writable_dir(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(
        ".diting-shm-probe-{}-{}",
        std::process::id(),
        NEXT_SHM_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(unix)]
fn resolve_shm_dir_from(
    env_override: Option<&str>,
    dev_shm: &Path,
    tmp_dir: Option<&Path>,
    fallback: PathBuf,
) -> PathBuf {
    if let Some(val) = env_override {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if is_writable_dir(dev_shm) {
        return dev_shm.to_path_buf();
    }
    if let Some(tmp) = tmp_dir
        && is_writable_dir(tmp)
    {
        return tmp.to_path_buf();
    }
    fallback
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

#[cfg(all(test, unix))]
mod shm_dir_tests {
    use super::*;

    #[test]
    fn resolve_shm_dir_prefers_env_then_dev_shm_then_tmp_then_fallback() {
        let root = std::env::temp_dir().join(format!("diting-shm-dir-test-{}", std::process::id()));
        let dev_shm = root.join("dev_shm");
        let tmp_dir = root.join("tmp");
        let fallback = root.join("fallback");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&dev_shm).unwrap();
        std::fs::create_dir_all(&tmp_dir).unwrap();
        std::fs::create_dir_all(&fallback).unwrap();

        // 1. Explicit env override wins.
        assert_eq!(
            resolve_shm_dir_from(
                Some(" /custom/shm "),
                &dev_shm,
                Some(&tmp_dir),
                fallback.clone()
            ),
            PathBuf::from("/custom/shm")
        );
        // 2. Writable /dev/shm wins over /tmp and fallback.
        assert_eq!(
            resolve_shm_dir_from(None, &dev_shm, Some(&tmp_dir), fallback.clone()),
            dev_shm
        );
        // 3. When /dev/shm is absent, writable /tmp wins over fallback (e.g. Android /data/local/tmp).
        let missing = root.join("missing");
        assert_eq!(
            resolve_shm_dir_from(None, &missing, Some(&tmp_dir), fallback.clone()),
            tmp_dir
        );
        // 4. When both /dev/shm and /tmp are absent (or disabled), fallback is used.
        assert_eq!(
            resolve_shm_dir_from(None, &missing, None, fallback.clone()),
            fallback
        );
        assert_eq!(
            resolve_shm_dir_from(None, &missing, Some(&missing), fallback.clone()),
            fallback
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
