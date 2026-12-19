//! Pure-Rust ISO-BMFF (fMP4) demuxer walker and Chrome 145 media codec
//! classifier for `media_source_d1n.rs` (Phase D1n-1).

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Mp4TrackInfo {
    pub(crate) timescale: u32,
    pub(crate) default_dur: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Mp4Segment {
    pub(crate) start: f64,
    pub(crate) end: f64,
}

pub(crate) struct Mp4ScanResult {
    pub(crate) init_tracks: HashMap<u32, Mp4TrackInfo>,
    pub(crate) segments: Vec<Mp4Segment>,
}

pub(crate) struct ParsedMediaType {
    pub(crate) mime: String,
    pub(crate) codecs: Option<Vec<String>>,
    pub(crate) bad: bool,
}

fn codec_family(raw: &str) -> &'static str {
    let c = raw.trim().to_ascii_lowercase();
    let b = c.as_bytes();
    // /^avc[13]\.[0-9a-f]{6}$/
    if b.len() == 11
        && &b[..3] == b"avc"
        && (b[3] == b'1' || b[3] == b'3')
        && b[4] == b'.'
        && b[5..].iter().all(|x| x.is_ascii_hexdigit())
    {
        return "avc";
    }
    if c == "mp4a.40.2" || c == "mp4a.40.5" {
        return "aac";
    }
    if c == "mp4a.69" || c == "mp4a.6b" {
        return "mp3a";
    }
    if c.starts_with("hev1.") || c.starts_with("hvc1.") {
        return "hevc";
    }
    if c.starts_with("av01.") {
        return "av1";
    }
    if c.starts_with("vp09.") {
        return "vp09";
    }
    match c.as_str() {
        "vp9" => "vp9",
        "vp8" | "vp8.0" => "vp8",
        "vorbis" => "vorbis",
        "opus" => "opus",
        "flac" => "flac",
        "mp3" => "mp3",
        _ => "",
    }
}

const CPT_ALL: &[&str] = &[
    "avc", "aac", "mp3a", "hevc", "av1", "vp09", "opus", "flac", "mp3",
];

fn cpt_mime_codecs(mime: &str) -> Option<&'static [&'static str]> {
    Some(match mime {
        "video/mp4" => CPT_ALL,
        "video/webm" => &["av1", "vp8", "vp9", "vp09", "vorbis", "opus"],
        "video/ogg" => &["vp8", "vorbis", "opus", "flac"],
        "video/x-matroska" => &[
            "avc", "aac", "mp3a", "hevc", "av1", "vp8", "vp09", "vorbis", "opus", "flac", "mp3",
        ],
        "video/3gpp" | "video/x-m4v" => &["avc", "aac"],
        "audio/mp4" => &["aac", "mp3a", "opus", "flac", "mp3"],
        "audio/mpeg" => &["mp3a", "mp3"],
        "audio/webm" => &["vorbis", "opus"],
        "audio/ogg" => &["vorbis", "opus", "flac"],
        "audio/x-m4a" => &["aac"],
        "audio/mpegurl" | "audio/x-mpegurl" => &["avc", "aac", "mp3a", "mp3"],
        "audio/wav" | "audio/x-wav" => &[],
        _ => return None,
    })
}

pub(crate) fn parse_media_type(input: &str) -> ParsedMediaType {
    let mut parts = input.split(';');
    let mime = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let mut codecs = None;
    for part in parts {
        let trimmed = part.trim_start();
        if let Some((lhs, rhs)) = trimmed.split_once('=') {
            let key = lhs.trim_end();
            if key.eq_ignore_ascii_case("codecs") {
                if key != "codecs" {
                    return ParsedMediaType {
                        mime,
                        codecs: None,
                        bad: true,
                    };
                }
                let val_trim = rhs.trim();
                let inner = if val_trim.len() >= 2
                    && val_trim.starts_with('"')
                    && val_trim.ends_with('"')
                {
                    &val_trim[1..val_trim.len() - 1]
                } else {
                    val_trim
                };
                let list: Vec<String> = inner
                    .split(',')
                    .map(|x| x.trim().to_string())
                    .filter(|x| !x.is_empty())
                    .collect();
                codecs = Some(list);
                break;
            }
        }
    }
    ParsedMediaType {
        mime,
        codecs,
        bad: false,
    }
}

pub(crate) fn cpt_answer(input: &str) -> &'static str {
    let parsed = parse_media_type(input);
    if parsed.bad {
        return "";
    }
    let known = cpt_mime_codecs(&parsed.mime);
    let has_codecs = parsed.codecs.as_ref().is_some_and(|c| !c.is_empty());
    if !has_codecs {
        if matches!(
            parsed.mime.as_str(),
            "audio/mpeg" | "audio/mp3" | "audio/flac" | "audio/aac"
        ) {
            return "probably";
        }
        return if known.is_some() { "maybe" } else { "" };
    }
    if parsed.mime == "audio/mp3" {
        return "";
    }
    let Some(ok) = known else {
        return "";
    };
    let list = parsed.codecs.as_ref().unwrap();
    let all_ok = list.iter().all(|c| {
        let fam = codec_family(c);
        !fam.is_empty() && ok.contains(&fam)
    });
    if all_ok {
        "probably"
    } else {
        ""
    }
}

pub(crate) fn mse_is_type_supported(input: &str) -> bool {
    let parsed = parse_media_type(input);
    let has_codecs = parsed.codecs.as_ref().is_some_and(|c| !c.is_empty());
    if parsed.mime == "audio/mpeg" {
        return !has_codecs || cpt_answer(input) == "probably";
    }
    if !matches!(
        parsed.mime.as_str(),
        "audio/mp4" | "audio/webm" | "video/mp4" | "video/webm"
    ) {
        return false;
    }
    if !has_codecs {
        return false;
    }
    cpt_answer(input) == "probably"
}

#[inline]
fn read_u32_be(u8s: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([u8s[off], u8s[off + 1], u8s[off + 2], u8s[off + 3]])
}

#[inline]
fn read_i32_be(u8s: &[u8], off: usize) -> i32 {
    i32::from_be_bytes([u8s[off], u8s[off + 1], u8s[off + 2], u8s[off + 3]])
}

fn mp4_box_iter(u8s: &[u8], start: usize, end: usize, mut f: impl FnMut([u8; 4], usize, usize)) {
    let mut p = start;
    while p + 8 <= end {
        let mut size = read_u32_be(u8s, p) as u64;
        let ty = [u8s[p + 4], u8s[p + 5], u8s[p + 6], u8s[p + 7]];
        let mut body = p + 8;
        if size == 1 {
            if p + 16 > end {
                break;
            }
            size = u64::from_be_bytes([
                u8s[p + 8],
                u8s[p + 9],
                u8s[p + 10],
                u8s[p + 11],
                u8s[p + 12],
                u8s[p + 13],
                u8s[p + 14],
                u8s[p + 15],
            ]);
            body = p + 16;
        } else if size == 0 {
            size = (end - p) as u64;
        }
        let Ok(sz) = usize::try_from(size) else {
            break;
        };
        if sz < 8 || p.saturating_add(sz) > end {
            break;
        }
        f(ty, body, p + sz);
        p += sz;
    }
}

pub(crate) fn mp4_scan(u8s: &[u8], known_tracks: &HashMap<u32, Mp4TrackInfo>) -> Mp4ScanResult {
    let mut init_tracks = known_tracks.clone();
    let mut segments = Vec::new();
    let mut pending_trex: HashMap<u32, u32> = HashMap::new();

    mp4_box_iter(u8s, 0, u8s.len(), |ty, body, box_end| {
        if &ty == b"moov" {
            mp4_box_iter(u8s, body, box_end, |t2, b2, e2| {
                if &t2 == b"trak" {
                    let mut id = 0u32;
                    let mut timescale = 0u32;
                    let mut vw = 0u32;
                    let mut vh = 0u32;
                    mp4_box_iter(u8s, b2, e2, |t3, b3, e3| {
                        if &t3 == b"tkhd" && b3 + 16 <= e3 {
                            let v = u8s[b3] != 0;
                            let id_off = b3 + if v { 20 } else { 12 };
                            if id_off + 4 <= e3 {
                                id = read_u32_be(u8s, id_off);
                            }
                            let dim = if v { 88 } else { 76 };
                            if b3 + dim + 8 <= e3 {
                                let mut w = read_u32_be(u8s, b3 + dim) >> 16;
                                let mut h = read_u32_be(u8s, b3 + dim + 4) >> 16;
                                let matrix = if v { 52 } else { 40 };
                                if w != 0 && h != 0 && b3 + matrix + 36 <= e3 {
                                    let u1 = read_i32_be(u8s, b3 + matrix + 4).unsigned_abs();
                                    let u3 = read_i32_be(u8s, b3 + matrix + 12).unsigned_abs();
                                    if u1 == 0x10000 || u3 == 0x10000 {
                                        std::mem::swap(&mut w, &mut h);
                                    }
                                }
                                vw = w;
                                vh = h;
                            }
                        } else if &t3 == b"mdia" {
                            mp4_box_iter(u8s, b3, e3, |t4, b4, e4| {
                                if &t4 == b"mdhd" && b4 < e4 {
                                    let v = u8s[b4] != 0;
                                    let need = if v { 24 } else { 16 };
                                    if b4 + need <= e4 {
                                        let ts_off = b4 + if v { 20 } else { 12 };
                                        timescale = read_u32_be(u8s, ts_off);
                                    }
                                }
                            });
                        }
                    });
                    if id != 0 && timescale != 0 {
                        let prev = init_tracks.get(&id).copied().unwrap_or_default();
                        let default_dur = pending_trex
                            .get(&id)
                            .copied()
                            .filter(|&d| d != 0)
                            .unwrap_or(prev.default_dur);
                        init_tracks.insert(
                            id,
                            Mp4TrackInfo {
                                timescale,
                                default_dur,
                                width: if vw != 0 { vw } else { prev.width },
                                height: if vh != 0 { vh } else { prev.height },
                            },
                        );
                    }
                } else if &t2 == b"mvex" {
                    mp4_box_iter(u8s, b2, e2, |t3, b3, e3| {
                        if &t3 == b"trex" && b3 + 16 <= e3 {
                            let tid = read_u32_be(u8s, b3 + 4);
                            let dur = read_u32_be(u8s, b3 + 12);
                            if let Some(tr) = init_tracks.get_mut(&tid) {
                                tr.default_dur = dur;
                            } else {
                                pending_trex.insert(tid, dur);
                            }
                        }
                    });
                }
            });
        } else if &ty == b"moof" {
            mp4_box_iter(u8s, body, box_end, |t2, b2, e2| {
                if &t2 != b"traf" {
                    return;
                }
                let mut track_id = 0u32;
                let mut tfdt: Option<u64> = None;
                let mut tfhd_dur = 0u32;
                let mut trun_opt: Option<(u32, bool, u64)> = None;
                mp4_box_iter(u8s, b2, e2, |t3, b3, e3| {
                    if &t3 == b"tfhd" && b3 + 8 <= e3 {
                        let mut q = b3 + 4;
                        let flags = ((u8s[b3 + 1] as u32) << 16)
                            | ((u8s[b3 + 2] as u32) << 8)
                            | (u8s[b3 + 3] as u32);
                        if flags & 0x01 != 0 {
                            q += 8;
                        }
                        if flags & 0x02 != 0 {
                            q += 4;
                        }
                        if q + 4 <= e3 {
                            track_id = read_u32_be(u8s, q);
                        }
                        if (flags & 0x08 != 0) && q + 8 <= e3 {
                            tfhd_dur = read_u32_be(u8s, q + 4);
                        }
                    } else if &t3 == b"tfdt" && b3 + 8 <= e3 {
                        let v = u8s[b3] != 0;
                        let n = if v { 8 } else { 4 };
                        if b3 + 4 + n <= e3 {
                            let mut val = 0u64;
                            for k in 0..n {
                                val = (val << 8) | (u8s[b3 + 4 + k] as u64);
                            }
                            tfdt = Some(val);
                        }
                    } else if &t3 == b"trun" && b3 + 8 <= e3 {
                        let v = u8s[b3] != 0;
                        let flags = ((u8s[b3 + 1] as u32) << 16)
                            | ((u8s[b3 + 2] as u32) << 8)
                            | (u8s[b3 + 3] as u32);
                        let count = read_u32_be(u8s, b3 + 4);
                        let mut q = b3 + 8;
                        if flags & 0x01 != 0 {
                            q += 4;
                        }
                        if flags & 0x04 != 0 {
                            q += 4;
                        }
                        let mut total = 0u64;
                        let per_sample = (flags & 0x100) != 0;
                        for _ in 0..count {
                            if q + 4 > e3 {
                                break;
                            }
                            if per_sample {
                                total += read_u32_be(u8s, q) as u64;
                                q += 4;
                            }
                            if flags & 0x200 != 0 {
                                q += 4;
                            }
                            if flags & 0x400 != 0 {
                                q += 4;
                            }
                            if flags & 0x800 != 0 {
                                q += if v { 8 } else { 4 };
                            }
                        }
                        trun_opt = Some((count, per_sample, total));
                    }
                });
                let Some(track) = (if track_id != 0 {
                    init_tracks.get(&track_id).copied()
                } else {
                    None
                }) else {
                    return;
                };
                let Some(base_time) = tfdt else {
                    return;
                };
                if track.timescale == 0 {
                    return;
                }
                let def = if tfhd_dur != 0 {
                    tfhd_dur
                } else {
                    track.default_dur
                };
                let dur_units: u64 = match trun_opt {
                    Some((_, true, total)) => total,
                    Some((count, false, _)) if def != 0 => (def as u64) * (count as u64),
                    _ => 0,
                };
                if dur_units > 0 {
                    let ts = track.timescale as f64;
                    segments.push(Mp4Segment {
                        start: (base_time as f64) / ts,
                        end: ((base_time + dur_units) as f64) / ts,
                    });
                }
            });
        }
    });

    Mp4ScanResult {
        init_tracks,
        segments,
    }
}
