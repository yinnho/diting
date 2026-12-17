//! Pure-Rust, zero-dependency media container header metadata probing.
//!
//! Extracts intrinsic video dimensions (`width`, `height`), `duration_secs`,
//! and track presence (`has_video`, `has_audio`) from container headers alone —
//! without a demuxer/decoder crate — for:
//! - **ISO BMFF / MP4 / QuickTime MOV** (`moov` at front or end of file:
//!   `mvhd` v0/v1, `mvex/mehd`, `trak` -> `tkhd` v0/v1 + 90°/270° rotation
//!   matrix, `mdia/hdlr` track kind, `mdia/mdhd` fallback duration, and
//!   `mdia/minf/stbl/stsd` visual sample entry fallback dimensions).
//! - **WebM / Matroska (EBML)** (`EBML` -> `Segment` -> `Info`
//!   `TimestampScale`/`Duration`, `Tracks` -> `TrackEntry` -> `TrackType` +
//!   `Video` `PixelWidth`/`PixelHeight`/`DisplayWidth`/`DisplayHeight`).
//!
//! Truncated, corrupted, or unsupported byte slices always return `None` and
//! never panic or loop unboundedly.

/// Maximum top-level / container elements scanned to prevent adversarial O(N) stalls.
const MAX_SCAN_ELEMENTS: usize = 4096;

/// Container header metadata surfaced to `HTMLMediaElement` / `HTMLVideoElement`
/// and `op_video_info`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaHeaderMeta {
    pub width: u32,
    pub height: u32,
    /// `None` = container marks the duration unknown/infinite (all-ones or
    /// unset); `HTMLMediaElement.duration` then reports `Infinity`.
    pub duration_secs: Option<f64>,
    pub has_video: bool,
    pub has_audio: bool,
}

/// Probe supported media container headers (ISO BMFF MP4/MOV or WebM/Matroska
/// EBML). Returns `None` for unrecognized, empty, or malformed input.
pub fn probe_media_header(b: &[u8]) -> Option<MediaHeaderMeta> {
    if b.len() < 8 {
        return None;
    }
    if b[..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        return probe_ebml(b);
    }
    probe_iso_bmff(b)
}

// ============================================================================
// ISO BMFF / MP4 / QuickTime MOV
// ============================================================================

#[inline]
fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

#[inline]
fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

#[inline]
fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

/// One `[size u32 BE][type 4]` box. `size == 0` (runs to EOF) and
/// `size == 1` (64-bit largesize at +8) are normalized; `payload`/`end`
/// bound the box's children, strictly within `b`.
struct BoxRange {
    ty: [u8; 4],
    payload: usize,
    end: usize,
}

fn next_box(b: &[u8], i: usize) -> Option<BoxRange> {
    if i.checked_add(8).is_none_or(|e| e > b.len()) {
        return None;
    }
    let mut size = be32(&b[i..]) as usize;
    let ty = [b[i + 4], b[i + 5], b[i + 6], b[i + 7]];
    let mut header = 8usize;
    if size == 1 {
        if i.checked_add(16).is_none_or(|e| e > b.len()) {
            return None;
        }
        let big = be64(&b[i + 8..]);
        size = usize::try_from(big).ok()?;
        header = 16;
    } else if size == 0 {
        size = b.len() - i; // box runs to end of data
    }
    if size < header || i.checked_add(size).is_none_or(|e| e > b.len()) {
        return None;
    }
    Some(BoxRange {
        ty,
        payload: i + header,
        end: i + size,
    })
}

fn probe_iso_bmff(b: &[u8]) -> Option<MediaHeaderMeta> {
    let mut i = 0usize;
    let mut steps = 0usize;
    while steps < MAX_SCAN_ELEMENTS {
        let Some(bx) = next_box(b, i) else {
            break;
        };
        steps += 1;
        if bx.ty == *b"moov" {
            return moov_meta(&b[bx.payload..bx.end]);
        }
        if bx.end <= i {
            break;
        }
        i = bx.end;
    }
    None
}

struct MvhdInfo {
    timescale: u32,
    duration_secs: Option<f64>,
    explicit_infinite: bool,
}

/// mvhd timescale + duration in seconds. v0: timescale u32@12, duration u32@16;
/// v1 pushes both past the 8-byte times (+8). All-ones explicitly marks an
/// unknown/live duration (`Infinity`); zero leaves duration unset so `mehd` or
/// `mdhd` may still supply it (or stay `None` -> `Infinity` if none exist).
fn parse_mvhd(p: &[u8]) -> Option<MvhdInfo> {
    let version = *p.first()?;
    if version > 1 {
        return None;
    }
    let (ts_off, dur_off, wide) = if version == 1 {
        (20usize, 24usize, true)
    } else {
        (12usize, 16usize, false)
    };
    let need = if wide { dur_off + 8 } else { dur_off + 4 };
    if p.len() < need {
        return None;
    }
    let timescale = be32(&p[ts_off..]);
    if timescale == 0 {
        return None;
    }
    let (duration_secs, explicit_infinite) = if wide {
        let d = be64(&p[dur_off..]);
        if d == u64::MAX {
            (None, true)
        } else if d == 0 {
            (None, false)
        } else {
            (Some(d as f64 / timescale as f64), false)
        }
    } else {
        let d = be32(&p[dur_off..]);
        if d == u32::MAX {
            (None, true)
        } else if d == 0 {
            (None, false)
        } else {
            (Some(d as f64 / timescale as f64), false)
        }
    };
    Some(MvhdInfo {
        timescale,
        duration_secs,
        explicit_infinite,
    })
}

/// `mvex/mehd` fragment duration in movie timescale units (ISO 14496-12 §8.8.2).
fn parse_mehd_ticks(p: &[u8]) -> Option<u64> {
    let version = *p.first()?;
    if version == 1 {
        if p.len() < 12 {
            return None;
        }
        let d = be64(&p[4..]);
        (d > 0 && d != u64::MAX).then_some(d)
    } else if version == 0 {
        if p.len() < 8 {
            return None;
        }
        let d = be32(&p[4..]);
        (d > 0 && d != u32::MAX).then_some(d as u64)
    } else {
        None
    }
}

/// `tkhd` display size (16.16 fixed-point) and 90°/270° rotation flag.
fn parse_tkhd(p: &[u8]) -> (Option<(u32, u32)>, bool) {
    let Some(&version) = p.first() else {
        return (None, false);
    };
    if version > 1 {
        return (None, false);
    }
    let (dim_off, matrix_off) = if version == 1 {
        (88usize, 52usize)
    } else {
        (76usize, 40usize)
    };
    let rotated_90 = if p.len() >= matrix_off + 36 {
        let mat = |k: usize| {
            i32::from_be_bytes([
                p[matrix_off + k * 4],
                p[matrix_off + k * 4 + 1],
                p[matrix_off + k * 4 + 2],
                p[matrix_off + k * 4 + 3],
            ])
        };
        let (m0, m1, m3, m4) = (mat(0), mat(1), mat(3), mat(4));
        m1.unsigned_abs() == 0x0001_0000
            || m3.unsigned_abs() == 0x0001_0000
            || (m0 == 0 && m4 == 0 && m1 != 0 && m3 != 0)
    } else {
        false
    };
    if p.len() < dim_off + 8 {
        return (None, rotated_90);
    }
    let w = be32(&p[dim_off..]) >> 16;
    let h = be32(&p[dim_off + 4..]) >> 16;
    let dims = if w > 0 && h > 0 { Some((w, h)) } else { None };
    (dims, rotated_90)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrackKind {
    Unknown,
    Video,
    Audio,
    Other,
}

fn parse_hdlr(p: &[u8]) -> TrackKind {
    if p.len() < 12 {
        return TrackKind::Unknown;
    }
    match &p[8..12] {
        b"vide" => TrackKind::Video,
        b"soun" => TrackKind::Audio,
        _ => TrackKind::Other,
    }
}

fn parse_mdhd_duration_secs(p: &[u8]) -> Option<f64> {
    let version = *p.first()?;
    if version > 1 {
        return None;
    }
    let (ts_off, dur_off, wide) = if version == 1 {
        (20usize, 24usize, true)
    } else {
        (12usize, 16usize, false)
    };
    let need = if wide { dur_off + 8 } else { dur_off + 4 };
    if p.len() < need {
        return None;
    }
    let timescale = be32(&p[ts_off..]);
    if timescale == 0 {
        return None;
    }
    let raw = if wide {
        let d = be64(&p[dur_off..]);
        if d == 0 || d == u64::MAX {
            return None;
        }
        d as f64
    } else {
        let d = be32(&p[dur_off..]);
        if d == 0 || d == u32::MAX {
            return None;
        }
        d as f64
    };
    Some(raw / timescale as f64)
}

fn is_visual_sample_entry(ty: &[u8; 4]) -> bool {
    matches!(
        ty,
        b"avc1"
            | b"avc3"
            | b"hev1"
            | b"hvc1"
            | b"mp4v"
            | b"vp08"
            | b"vp09"
            | b"av01"
            | b"encv"
            | b"dvh1"
            | b"dvhe"
            | b"jpeg"
            | b"mjpa"
            | b"mjpb"
            | b"apch"
            | b"apcn"
            | b"apcs"
            | b"apco"
            | b"ap4h"
            | b"ap4x"
            | b"svq3"
            | b"rle "
            | b"raw "
    )
}

/// Extract coded width/height from `stsd` VisualSampleEntry (`avc1`/`hev1`/
/// `hvc1`/`mp4v`/`vp09`/`av01`/...) as fallback when `tkhd` dims are 0×0.
fn parse_stsd_video_dims(p: &[u8]) -> Option<(u32, u32)> {
    if p.len() < 8 {
        return None;
    }
    let entry_count = be32(&p[4..]).min(32);
    let entries = &p[8..];
    let mut off = 0usize;
    for _ in 0..entry_count {
        let Some(entry) = next_box(entries, off) else {
            break;
        };
        let ep = &entries[entry.payload..entry.end];
        if is_visual_sample_entry(&entry.ty) && ep.len() >= 28 {
            let w = be16(&ep[24..26]) as u32;
            let h = be16(&ep[26..28]) as u32;
            if w > 0 && h > 0 {
                return Some((w, h));
            }
        }
        if entry.end <= off {
            break;
        }
        off = entry.end;
    }
    None
}

fn parse_stbl_stsd_dims(stbl: &[u8]) -> Option<(u32, u32)> {
    let mut i = 0usize;
    let mut steps = 0usize;
    while steps < MAX_SCAN_ELEMENTS {
        let Some(bx) = next_box(stbl, i) else {
            break;
        };
        steps += 1;
        if bx.ty == *b"stsd" {
            return parse_stsd_video_dims(&stbl[bx.payload..bx.end]);
        }
        if bx.end <= i {
            break;
        }
        i = bx.end;
    }
    None
}

fn parse_minf_stsd_dims(minf: &[u8]) -> Option<(u32, u32)> {
    let mut i = 0usize;
    let mut steps = 0usize;
    while steps < MAX_SCAN_ELEMENTS {
        let Some(bx) = next_box(minf, i) else {
            break;
        };
        steps += 1;
        if bx.ty == *b"stbl" {
            return parse_stbl_stsd_dims(&minf[bx.payload..bx.end]);
        }
        if bx.end <= i {
            break;
        }
        i = bx.end;
    }
    None
}

struct MdiaInfo {
    kind: TrackKind,
    duration_secs: Option<f64>,
    stsd_dims: Option<(u32, u32)>,
}

fn parse_mdia(mdia: &[u8]) -> MdiaInfo {
    let mut info = MdiaInfo {
        kind: TrackKind::Unknown,
        duration_secs: None,
        stsd_dims: None,
    };
    let mut i = 0usize;
    let mut steps = 0usize;
    while steps < MAX_SCAN_ELEMENTS {
        let Some(bx) = next_box(mdia, i) else {
            break;
        };
        steps += 1;
        let p = &mdia[bx.payload..bx.end];
        match &bx.ty {
            b"hdlr" if info.kind == TrackKind::Unknown => {
                info.kind = parse_hdlr(p);
            }
            b"mdhd" if info.duration_secs.is_none() => {
                info.duration_secs = parse_mdhd_duration_secs(p);
            }
            b"minf" if info.stsd_dims.is_none() => {
                info.stsd_dims = parse_minf_stsd_dims(p);
            }
            _ => {}
        }
        if bx.end <= i {
            break;
        }
        i = bx.end;
    }
    info
}

/// Inside `moov`: `mvhd` duration (falling back to `mvex/mehd` or max `mdhd`
/// when `mvhd` is missing or 0) + first video `trak`'s `tkhd` (or `stsd`)
/// display size (with 90°/270° rotation applied).
fn moov_meta(moov: &[u8]) -> Option<MediaHeaderMeta> {
    let mut mvhd: Option<MvhdInfo> = None;
    let mut mehd_ticks: Option<u64> = None;
    let mut max_mdhd_secs: Option<f64> = None;
    let mut size: Option<(u32, u32)> = None;
    let mut has_video = false;
    let mut has_audio = false;

    let mut i = 0usize;
    let mut steps = 0usize;
    while steps < MAX_SCAN_ELEMENTS {
        let Some(bx) = next_box(moov, i) else {
            break;
        };
        steps += 1;
        let p = &moov[bx.payload..bx.end];
        if bx.ty == *b"mvhd" {
            if mvhd.is_none() {
                mvhd = parse_mvhd(p);
            }
        } else if bx.ty == *b"mvex" {
            let mut j = 0usize;
            let mut inner_steps = 0usize;
            while inner_steps < MAX_SCAN_ELEMENTS {
                let Some(inner) = next_box(p, j) else {
                    break;
                };
                inner_steps += 1;
                if inner.ty == *b"mehd" && mehd_ticks.is_none() {
                    mehd_ticks = parse_mehd_ticks(&p[inner.payload..inner.end]);
                }
                if inner.end <= j {
                    break;
                }
                j = inner.end;
            }
        } else if bx.ty == *b"trak" {
            let mut tkhd_dims: Option<(u32, u32)> = None;
            let mut rotated_90 = false;
            let mut mdia = MdiaInfo {
                kind: TrackKind::Unknown,
                duration_secs: None,
                stsd_dims: None,
            };
            let mut j = 0usize;
            let mut inner_steps = 0usize;
            while inner_steps < MAX_SCAN_ELEMENTS {
                let Some(inner) = next_box(p, j) else {
                    break;
                };
                inner_steps += 1;
                let ip = &p[inner.payload..inner.end];
                if inner.ty == *b"tkhd" {
                    let (dims, rot) = parse_tkhd(ip);
                    if tkhd_dims.is_none() {
                        tkhd_dims = dims;
                    }
                    rotated_90 |= rot;
                } else if inner.ty == *b"mdia" {
                    mdia = parse_mdia(ip);
                }
                if inner.end <= j {
                    break;
                }
                j = inner.end;
            }

            match mdia.kind {
                TrackKind::Video => {
                    has_video = true;
                    if size.is_none() {
                        if let Some((w, h)) = tkhd_dims.or(mdia.stsd_dims) {
                            size = Some(if rotated_90 { (h, w) } else { (w, h) });
                        }
                    }
                }
                TrackKind::Audio => {
                    has_audio = true;
                }
                TrackKind::Unknown => {
                    if let Some((w, h)) = tkhd_dims.or(mdia.stsd_dims) {
                        has_video = true;
                        if size.is_none() {
                            size = Some(if rotated_90 { (h, w) } else { (w, h) });
                        }
                    }
                }
                TrackKind::Other => {}
            }

            if !matches!(mdia.kind, TrackKind::Other) {
                if let Some(d) = mdia.duration_secs {
                    max_mdhd_secs = Some(max_mdhd_secs.map_or(d, |cur| cur.max(d)));
                }
            }
        }
        if bx.end <= i {
            break;
        }
        i = bx.end;
    }

    let explicit_infinite = mvhd.as_ref().is_some_and(|m| m.explicit_infinite);
    let mehd_secs = match (mehd_ticks, mvhd.as_ref().map(|m| m.timescale)) {
        (Some(ticks), Some(ts)) if ts > 0 => Some(ticks as f64 / ts as f64),
        _ => None,
    };
    let duration_secs = if explicit_infinite {
        None
    } else {
        mvhd.as_ref()
            .and_then(|m| m.duration_secs)
            .or(mehd_secs)
            .or(max_mdhd_secs)
    };

    if duration_secs.is_none() && size.is_none() {
        return None;
    }
    let (width, height) = size.unwrap_or((0, 0));
    Some(MediaHeaderMeta {
        width,
        height,
        duration_secs,
        has_video: has_video || (width > 0 && height > 0),
        has_audio,
    })
}

// ============================================================================
// WebM / Matroska (EBML)
// ============================================================================

const EBML_ID_HEADER: u32 = 0x1A45_DFA3;
const EBML_ID_SEGMENT: u32 = 0x1853_8067;
const EBML_ID_INFO: u32 = 0x1549_A966;
const EBML_ID_TIMESTAMP_SCALE: u32 = 0x002A_D7B1;
const EBML_ID_DURATION: u32 = 0x4489;
const EBML_ID_TRACKS: u32 = 0x1654_AE6B;
const EBML_ID_TRACK_ENTRY: u32 = 0xAE;
const EBML_ID_TRACK_TYPE: u32 = 0x83;
const EBML_ID_VIDEO: u32 = 0xE0;
const EBML_ID_PIXEL_WIDTH: u32 = 0xB0;
const EBML_ID_PIXEL_HEIGHT: u32 = 0xBA;
const EBML_ID_DISPLAY_WIDTH: u32 = 0x54B0;
const EBML_ID_DISPLAY_HEIGHT: u32 = 0x54BA;
const EBML_ID_DISPLAY_UNIT: u32 = 0x54B2;

/// Read a 1–4 byte EBML element ID (preserving the VINT marker bit).
fn read_ebml_id(b: &[u8], pos: usize) -> Option<(u32, usize)> {
    let first = *b.get(pos)?;
    if first == 0 {
        return None;
    }
    let width = first.leading_zeros() as usize + 1;
    if width > 4 || pos.checked_add(width).is_none_or(|e| e > b.len()) {
        return None;
    }
    let mut id = 0u32;
    for &byte in &b[pos..pos + width] {
        id = (id << 8) | (byte as u32);
    }
    Some((id, pos + width))
}

/// Read a 1–8 byte EBML data size. Returns `Ok(None)` for unknown-size
/// sentinel values (all VINT data bits = 1).
fn read_ebml_size(b: &[u8], pos: usize) -> Option<(Option<u64>, usize)> {
    let first = *b.get(pos)?;
    if first == 0 {
        return None;
    }
    let width = first.leading_zeros() as usize + 1;
    if width > 8 || pos.checked_add(width).is_none_or(|e| e > b.len()) {
        return None;
    }
    let mask = (1u8 << (8 - width)) - 1;
    let mut val = (first & mask) as u64;
    for &byte in &b[pos + 1..pos + width] {
        val = (val << 8) | (byte as u64);
    }
    let all_ones = (1u64 << (7 * width)) - 1;
    let size = if val == all_ones { None } else { Some(val) };
    Some((size, pos + width))
}

fn read_ebml_uint(p: &[u8]) -> Option<u64> {
    if p.len() > 8 {
        return None;
    }
    let mut v = 0u64;
    for &byte in p {
        v = (v << 8) | (byte as u64);
    }
    Some(v)
}

fn read_ebml_float(p: &[u8]) -> Option<f64> {
    match p.len() {
        0 => Some(0.0),
        4 => Some(f32::from_be_bytes([p[0], p[1], p[2], p[3]]) as f64),
        8 => Some(f64::from_be_bytes([
            p[0], p[1], p[2], p[3], p[4], p[5], p[6], p[7],
        ])),
        _ => None,
    }
}

struct EbmlElem {
    id: u32,
    payload: usize,
    end: usize,
    unknown_size: bool,
}

fn next_ebml_elem(b: &[u8], pos: usize, limit: usize, clamp_to_limit: bool) -> Option<EbmlElem> {
    if pos >= limit || limit > b.len() {
        return None;
    }
    let (id, after_id) = read_ebml_id(&b[..limit], pos)?;
    let (size_opt, payload) = read_ebml_size(&b[..limit], after_id)?;
    match size_opt {
        None => Some(EbmlElem {
            id,
            payload,
            end: limit,
            unknown_size: true,
        }),
        Some(sz) => {
            let sz_usize = usize::try_from(sz).ok();
            let end = match sz_usize.and_then(|s| payload.checked_add(s)) {
                Some(e) if e <= limit => e,
                _ if clamp_to_limit => limit,
                _ => return None,
            };
            Some(EbmlElem {
                id,
                payload,
                end,
                unknown_size: false,
            })
        }
    }
}

fn parse_ebml_info(info: &[u8]) -> Option<f64> {
    let mut timestamp_scale = 1_000_000u64; // Matroska default: 1ms in ns
    let mut raw_duration: Option<f64> = None;
    let mut pos = 0usize;
    let mut steps = 0usize;
    while pos < info.len() && steps < MAX_SCAN_ELEMENTS {
        let Some(el) = next_ebml_elem(info, pos, info.len(), false) else {
            break;
        };
        steps += 1;
        if el.unknown_size {
            break;
        }
        let p = &info[el.payload..el.end];
        match el.id {
            EBML_ID_TIMESTAMP_SCALE => {
                if let Some(ts) = read_ebml_uint(p).filter(|&v| v > 0) {
                    timestamp_scale = ts;
                }
            }
            EBML_ID_DURATION => {
                if let Some(d) = read_ebml_float(p).filter(|d| d.is_finite() && *d > 0.0) {
                    raw_duration = Some(d);
                }
            }
            _ => {}
        }
        if el.end <= pos {
            break;
        }
        pos = el.end;
    }
    let secs = raw_duration? * (timestamp_scale as f64) / 1_000_000_000.0;
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

fn parse_ebml_video(video: &[u8]) -> Option<(u32, u32)> {
    let mut pixel_w = 0u32;
    let mut pixel_h = 0u32;
    let mut disp_w = 0u32;
    let mut disp_h = 0u32;
    let mut disp_unit = 0u64;
    let mut pos = 0usize;
    let mut steps = 0usize;
    while pos < video.len() && steps < MAX_SCAN_ELEMENTS {
        let Some(el) = next_ebml_elem(video, pos, video.len(), false) else {
            break;
        };
        steps += 1;
        if el.unknown_size {
            break;
        }
        let p = &video[el.payload..el.end];
        match el.id {
            EBML_ID_PIXEL_WIDTH => {
                pixel_w = read_ebml_uint(p)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
            }
            EBML_ID_PIXEL_HEIGHT => {
                pixel_h = read_ebml_uint(p)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
            }
            EBML_ID_DISPLAY_WIDTH => {
                disp_w = read_ebml_uint(p)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
            }
            EBML_ID_DISPLAY_HEIGHT => {
                disp_h = read_ebml_uint(p)
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0);
            }
            EBML_ID_DISPLAY_UNIT => {
                disp_unit = read_ebml_uint(p).unwrap_or(0);
            }
            _ => {}
        }
        if el.end <= pos {
            break;
        }
        pos = el.end;
    }
    if disp_unit == 0 && disp_w > 0 && disp_h > 0 {
        Some((disp_w, disp_h))
    } else if pixel_w > 0 && pixel_h > 0 {
        Some((pixel_w, pixel_h))
    } else {
        None
    }
}

fn parse_ebml_tracks(tracks: &[u8]) -> (Option<(u32, u32)>, bool, bool) {
    let mut size: Option<(u32, u32)> = None;
    let mut has_video = false;
    let mut has_audio = false;
    let mut pos = 0usize;
    let mut steps = 0usize;
    while pos < tracks.len() && steps < MAX_SCAN_ELEMENTS {
        let Some(el) = next_ebml_elem(tracks, pos, tracks.len(), false) else {
            break;
        };
        steps += 1;
        if el.unknown_size {
            break;
        }
        if el.id == EBML_ID_TRACK_ENTRY {
            let te = &tracks[el.payload..el.end];
            let mut track_type = 0u64;
            let mut dims: Option<(u32, u32)> = None;
            let mut tp = 0usize;
            let mut tsteps = 0usize;
            while tp < te.len() && tsteps < MAX_SCAN_ELEMENTS {
                let Some(child) = next_ebml_elem(te, tp, te.len(), false) else {
                    break;
                };
                tsteps += 1;
                if child.unknown_size {
                    break;
                }
                let cp = &te[child.payload..child.end];
                match child.id {
                    EBML_ID_TRACK_TYPE => {
                        track_type = read_ebml_uint(cp).unwrap_or(0);
                    }
                    EBML_ID_VIDEO if dims.is_none() => {
                        dims = parse_ebml_video(cp);
                    }
                    _ => {}
                }
                if child.end <= tp {
                    break;
                }
                tp = child.end;
            }
            match track_type {
                1 => {
                    has_video = true;
                    if size.is_none() {
                        size = dims;
                    }
                }
                2 => {
                    has_audio = true;
                }
                0 if dims.is_some() => {
                    has_video = true;
                    if size.is_none() {
                        size = dims;
                    }
                }
                _ => {}
            }
        }
        if el.end <= pos {
            break;
        }
        pos = el.end;
    }
    (size, has_video, has_audio)
}

fn probe_ebml(b: &[u8]) -> Option<MediaHeaderMeta> {
    let header = next_ebml_elem(b, 0, b.len(), false)?;
    if header.id != EBML_ID_HEADER || header.unknown_size {
        return None;
    }
    let mut pos = header.end;
    let mut steps = 0usize;
    while pos < b.len() && steps < MAX_SCAN_ELEMENTS {
        // Segment commonly has unknown size or spans a prefix-buffered file.
        let Some(top) = next_ebml_elem(b, pos, b.len(), true) else {
            break;
        };
        steps += 1;
        if top.id == EBML_ID_SEGMENT {
            let seg = &b[top.payload..top.end];
            let mut duration_secs: Option<f64> = None;
            let mut size: Option<(u32, u32)> = None;
            let mut has_video = false;
            let mut has_audio = false;
            let mut saw_info = false;
            let mut saw_tracks = false;
            let mut sp = 0usize;
            let mut ssteps = 0usize;
            while sp < seg.len() && ssteps < MAX_SCAN_ELEMENTS {
                let Some(el) = next_ebml_elem(seg, sp, seg.len(), false) else {
                    break;
                };
                ssteps += 1;
                if el.unknown_size {
                    break;
                }
                let p = &seg[el.payload..el.end];
                match el.id {
                    EBML_ID_INFO => {
                        saw_info = true;
                        if duration_secs.is_none() {
                            duration_secs = parse_ebml_info(p);
                        }
                    }
                    EBML_ID_TRACKS => {
                        saw_tracks = true;
                        let (ts, hv, ha) = parse_ebml_tracks(p);
                        if size.is_none() {
                            size = ts;
                        }
                        has_video |= hv;
                        has_audio |= ha;
                    }
                    _ => {}
                }
                if saw_info && saw_tracks {
                    break;
                }
                if el.end <= sp {
                    break;
                }
                sp = el.end;
            }
            if duration_secs.is_none() && size.is_none() {
                return None;
            }
            let (width, height) = size.unwrap_or((0, 0));
            return Some(MediaHeaderMeta {
                width,
                height,
                duration_secs,
                has_video: has_video || (width > 0 && height > 0),
                has_audio,
            });
        }
        if top.unknown_size || top.end <= pos {
            break;
        }
        pos = top.end;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vbox(ty: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(8 + payload.len());
        v.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        v.extend_from_slice(ty);
        v.extend_from_slice(payload);
        v
    }

    fn ebml_vint_size(len: usize) -> Vec<u8> {
        if len < 0x7F {
            vec![0x80 | (len as u8)]
        } else if len < 0x3FFF {
            vec![0x40 | ((len >> 8) as u8), (len & 0xFF) as u8]
        } else {
            vec![
                0x10,
                ((len >> 24) & 0xFF) as u8,
                ((len >> 16) & 0xFF) as u8,
                ((len >> 8) & 0xFF) as u8,
                (len & 0xFF) as u8,
            ]
        }
    }

    fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut v = Vec::with_capacity(id.len() + 5 + payload.len());
        v.extend_from_slice(id);
        v.extend_from_slice(&ebml_vint_size(payload.len()));
        v.extend_from_slice(payload);
        v
    }

    fn ebml_uint_bytes(val: u64) -> Vec<u8> {
        let b = val.to_be_bytes();
        let start = b.iter().position(|&x| x != 0).unwrap_or(7);
        b[start..].to_vec()
    }

    fn build_stsd_entry(fourcc: &[u8; 4], w: u16, h: u16) -> Vec<u8> {
        let mut ep = vec![0u8; 78];
        ep[6..8].copy_from_slice(&1u16.to_be_bytes());
        ep[24..26].copy_from_slice(&w.to_be_bytes());
        ep[26..28].copy_from_slice(&h.to_be_bytes());
        let entry = vbox(fourcc, &ep);
        let mut stsd = vec![0u8; 8];
        stsd[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsd.extend_from_slice(&entry);
        vbox(b"stsd", &stsd)
    }

    fn build_hdlr(kind: &[u8; 4]) -> Vec<u8> {
        let mut p = vec![0u8; 24];
        p[8..12].copy_from_slice(kind);
        vbox(b"hdlr", &p)
    }

    fn build_mdhd_v0(timescale: u32, duration: u32) -> Vec<u8> {
        let mut p = vec![0u8; 24];
        p[12..16].copy_from_slice(&timescale.to_be_bytes());
        p[16..20].copy_from_slice(&duration.to_be_bytes());
        vbox(b"mdhd", &p)
    }

    #[test]
    fn mp4_stsd_fallback_and_hdlr_filtering_and_mdhd_duration() {
        // Track 1: subtitle track with non-zero tkhd dims (must be skipped!)
        let mut sub_tkhd = vec![0u8; 84];
        sub_tkhd[76..80].copy_from_slice(&(400u32 << 16).to_be_bytes());
        sub_tkhd[80..84].copy_from_slice(&(100u32 << 16).to_be_bytes());
        let sub_trak = vbox(
            b"trak",
            &[
                vbox(b"tkhd", &sub_tkhd),
                vbox(b"mdia", &build_hdlr(b"sbtl")),
            ]
            .concat(),
        );

        // Track 2: video track with 0x0 tkhd (rotated 90°) + avc1 stsd 1920x1080 + mdhd 12.5s
        let mut vid_tkhd = vec![0u8; 84];
        vid_tkhd[44..48].copy_from_slice(&0x0001_0000u32.to_be_bytes()); // m[1] = +1.0
        vid_tkhd[52..56].copy_from_slice(&((-0x0001_0000i32) as u32).to_be_bytes()); // m[3] = -1.0
        let minf = vbox(
            b"minf",
            &vbox(b"stbl", &build_stsd_entry(b"avc1", 1920, 1080)),
        );
        let vid_mdia = vbox(
            b"mdia",
            &[build_hdlr(b"vide"), build_mdhd_v0(1000, 12500), minf].concat(),
        );
        let vid_trak = vbox(b"trak", &[vbox(b"tkhd", &vid_tkhd), vid_mdia].concat());

        // Track 3: audio track (soun)
        let aud_trak = vbox(
            b"trak",
            &[
                vbox(b"tkhd", &[0u8; 84]),
                vbox(
                    b"mdia",
                    &[build_hdlr(b"soun"), build_mdhd_v0(48000, 480000)].concat(),
                ),
            ]
            .concat(),
        );

        // mvhd has duration=0 -> falls back to max mdhd (12.5s vs 10.0s -> 12.5s)
        let mut mvhd = vec![0u8; 20];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        let moov = vbox(
            b"moov",
            &[vbox(b"mvhd", &mvhd), sub_trak, vid_trak, aud_trak].concat(),
        );
        let mp4 = [vbox(b"ftyp", b"isom"), vbox(b"mdat", &[0u8; 32]), moov].concat();

        let meta = probe_media_header(&mp4).expect("must parse stsd/hdlr/mdhd mp4");
        assert_eq!((meta.width, meta.height), (1080, 1920));
        assert_eq!(meta.duration_secs, Some(12.5));
        assert!(meta.has_video);
        assert!(meta.has_audio);
    }

    #[test]
    fn mp4_mehd_and_64bit_largesize_mdat() {
        let mut mvhd = vec![0u8; 20];
        mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes()); // duration = 0
        let mut mehd = vec![0u8; 8];
        mehd[4..8].copy_from_slice(&4500u32.to_be_bytes());
        let mvex = vbox(b"mvex", &vbox(b"mehd", &mehd));
        let minf = vbox(
            b"minf",
            &vbox(b"stbl", &build_stsd_entry(b"av01", 640, 360)),
        );
        let vid_trak = vbox(
            b"trak",
            &[
                vbox(b"tkhd", &[0u8; 84]),
                vbox(b"mdia", &[build_hdlr(b"vide"), minf].concat()),
            ]
            .concat(),
        );
        let moov = vbox(b"moov", &[vbox(b"mvhd", &mvhd), mvex, vid_trak].concat());

        // 64-bit largesize mdat box preceding moov
        let mut mdat64 = Vec::new();
        mdat64.extend_from_slice(&1u32.to_be_bytes());
        mdat64.extend_from_slice(b"mdat");
        mdat64.extend_from_slice(&24u64.to_be_bytes()); // 16 header + 8 payload
        mdat64.extend_from_slice(&[0u8; 8]);

        let mp4 = [vbox(b"ftyp", b"isom"), mdat64, moov].concat();
        let meta = probe_media_header(&mp4).expect("must parse largesize + mehd + av01");
        assert_eq!((meta.width, meta.height), (640, 360));
        assert_eq!(meta.duration_secs, Some(4.5));
        assert!(meta.has_video);
        assert!(!meta.has_audio);
    }

    #[test]
    fn webm_ebml_parses_video_audio_and_duration() {
        let ebml_hdr = ebml_elem(
            &[0x1A, 0x45, 0xDF, 0xA3],
            &ebml_elem(&[0x42, 0x82], b"webm"),
        );
        // Info: TimestampScale = 500_000 ns (0.5ms), Duration = 20_000.0 ticks => 10.0s
        let info = ebml_elem(
            &[0x15, 0x49, 0xA9, 0x66],
            &[
                ebml_elem(&[0x2A, 0xD7, 0xB1], &ebml_uint_bytes(500_000)),
                ebml_elem(&[0x44, 0x89], &20_000.0f64.to_be_bytes()),
            ]
            .concat(),
        );
        // Tracks: video track (Pixel 1920x1080) + audio track
        let video_elem = ebml_elem(
            &[0xE0],
            &[
                ebml_elem(&[0xB0], &ebml_uint_bytes(1920)),
                ebml_elem(&[0xBA], &ebml_uint_bytes(1080)),
            ]
            .concat(),
        );
        let vid_entry = ebml_elem(&[0xAE], &[ebml_elem(&[0x83], &[1]), video_elem].concat());
        let aud_entry = ebml_elem(&[0xAE], &ebml_elem(&[0x83], &[2]));
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &[vid_entry, aud_entry].concat());

        // Unknown-size Segment (0x01 0xFF ... 8-byte sentinel)
        let mut seg = vec![
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ];
        seg.extend_from_slice(&info);
        seg.extend_from_slice(&tracks);
        let webm = [ebml_hdr.clone(), seg].concat();

        let meta = probe_media_header(&webm).expect("valid WebM must parse");
        assert_eq!((meta.width, meta.height), (1920, 1080));
        assert_eq!(meta.duration_secs, Some(10.0));
        assert!(meta.has_video);
        assert!(meta.has_audio);

        // DisplayWidth/DisplayHeight override when DisplayUnit == 0 (pixels)
        let video_disp = ebml_elem(
            &[0xE0],
            &[
                ebml_elem(&[0xB0], &ebml_uint_bytes(720)),
                ebml_elem(&[0xBA], &ebml_uint_bytes(480)),
                ebml_elem(&[0x54, 0xB0], &ebml_uint_bytes(854)),
                ebml_elem(&[0x54, 0xBA], &ebml_uint_bytes(480)),
            ]
            .concat(),
        );
        let tracks_disp = ebml_elem(
            &[0x16, 0x54, 0xAE, 0x6B],
            &ebml_elem(&[0xAE], &[ebml_elem(&[0x83], &[1]), video_disp].concat()),
        );
        // 32-bit float Duration (default TimestampScale 1ms -> 4.25s)
        let info_f32 = ebml_elem(
            &[0x15, 0x49, 0xA9, 0x66],
            &ebml_elem(&[0x44, 0x89], &4250.0f32.to_be_bytes()),
        );
        let webm2 = [
            ebml_hdr,
            ebml_elem(&[0x18, 0x53, 0x80, 0x67], &[info_f32, tracks_disp].concat()),
        ]
        .concat();
        let meta2 = probe_media_header(&webm2).expect("WebM with DisplayWidth must parse");
        assert_eq!((meta2.width, meta2.height), (854, 480));
        assert_eq!(meta2.duration_secs, Some(4.25));
        assert!(meta2.has_video);
        assert!(!meta2.has_audio);
    }

    #[test]
    fn corrupt_and_truncated_inputs_never_panic() {
        let cases: &[&[u8]] = &[
            &[],
            &[0; 16],
            b"ftypisom",
            // Overflowing 64-bit largesize
            &[
                0, 0, 0, 1, b'm', b'o', b'o', b'v', 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
            ],
            // Box size smaller than header
            &[0, 0, 0, 4, b'm', b'o', b'o', b'v'],
            // Truncated EBML header
            &[0x1A, 0x45, 0xDF, 0xA3, 0x90, 0x42, 0x82],
            // EBML with zero VINT byte
            &[0x1A, 0x45, 0xDF, 0xA3, 0x80, 0x00, 0x00, 0x00],
            // EBML with unknown-size header (invalid)
            &[0x1A, 0x45, 0xDF, 0xA3, 0xFF, 0x18, 0x53, 0x80, 0x67],
        ];
        for c in cases {
            assert_eq!(probe_media_header(c), None);
        }
    }

    #[test]
    fn mp4_stsd_codec_variants_and_270_rotation_and_explicit_infinite() {
        for fourcc in [b"avc1", b"hev1", b"hvc1", b"mp4v", b"vp09", b"av01"] {
            let mut tkhd = vec![0u8; 84];
            // 270° rotation: m[1] = -1.0, m[3] = +1.0
            tkhd[44..48].copy_from_slice(&((-0x0001_0000i32) as u32).to_be_bytes());
            tkhd[52..56].copy_from_slice(&0x0001_0000u32.to_be_bytes());
            let minf = vbox(
                b"minf",
                &vbox(b"stbl", &build_stsd_entry(fourcc, 1280, 720)),
            );
            let mdia = vbox(b"mdia", &[build_hdlr(b"vide"), minf].concat());
            let mut mvhd = vec![0u8; 20];
            mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
            mvhd[16..20].copy_from_slice(&5000u32.to_be_bytes());
            let moov = vbox(
                b"moov",
                &[
                    vbox(b"mvhd", &mvhd),
                    vbox(b"trak", &[vbox(b"tkhd", &tkhd), mdia].concat()),
                ]
                .concat(),
            );
            let meta = probe_media_header(&[vbox(b"ftyp", b"isom"), moov].concat())
                .expect("codec variant must parse");
            assert_eq!((meta.width, meta.height), (720, 1280));
            assert_eq!(meta.duration_secs, Some(5.0));
            assert!(meta.has_video);
        }

        // Explicit mvhd all-ones (u32::MAX) must NOT be overridden by mdhd
        let mut mvhd_inf = vec![0u8; 20];
        mvhd_inf[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mvhd_inf[16..20].copy_from_slice(&u32::MAX.to_be_bytes());
        let mdia = vbox(
            b"mdia",
            &[
                build_hdlr(b"vide"),
                build_mdhd_v0(1000, 9999),
                vbox(
                    b"minf",
                    &vbox(b"stbl", &build_stsd_entry(b"avc1", 320, 240)),
                ),
            ]
            .concat(),
        );
        let moov = vbox(
            b"moov",
            &[
                vbox(b"mvhd", &mvhd_inf),
                vbox(b"trak", &[vbox(b"tkhd", &[0u8; 84]), mdia].concat()),
            ]
            .concat(),
        );
        let meta = probe_media_header(&moov).expect("explicit infinite moov must parse");
        assert_eq!((meta.width, meta.height), (320, 240));
        assert_eq!(meta.duration_secs, None);
    }

    #[test]
    fn webm_audio_only_and_prefix_truncated_segment() {
        let ebml_hdr = ebml_elem(
            &[0x1A, 0x45, 0xDF, 0xA3],
            &ebml_elem(&[0x42, 0x82], b"webm"),
        );
        let info = ebml_elem(
            &[0x15, 0x49, 0xA9, 0x66],
            &ebml_elem(&[0x44, 0x89], &15_500.0f64.to_be_bytes()),
        );
        let aud_entry = ebml_elem(&[0xAE], &ebml_elem(&[0x83], &[2]));
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &aud_entry);
        // Segment declares larger size (10000 bytes) than present in slice (prefix-buffered)
        let mut seg = vec![0x18, 0x53, 0x80, 0x67];
        seg.extend_from_slice(&ebml_vint_size(10_000));
        seg.extend_from_slice(&info);
        seg.extend_from_slice(&tracks);
        let webm = [ebml_hdr, seg].concat();
        let meta = probe_media_header(&webm).expect("prefix-buffered audio WebM must parse");
        assert_eq!((meta.width, meta.height), (0, 0));
        assert_eq!(meta.duration_secs, Some(15.5));
        assert!(!meta.has_video);
        assert!(meta.has_audio);
    }
}
