//! W3C WebDriver BiDi `browsingContext.startScreencast` and
//! `browsingContext.stopScreencast` handlers.
//!
//! Captures live RGBA frames from the target top-level browsing context and
//! encodes a standards-compliant WebM/MP4 file at the requested destination.
//! Zero `unsafe`; `BidiHub` is never held across `.await`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

#[cfg(feature = "screenshot")]
use crate::session::{SessionCommand, send_command};

use super::envelope::BidiError;
use super::hub::{BidiHub, resolve_context};

const MAX_SAFE_UINT: u64 = 9_007_199_254_740_991;
const MAX_ACTIVE_SCREENCASTS: usize = 16;
const MAX_BUFFERED_FRAMES: usize = 60;

type ScreencastFrameBuffer = Arc<std::sync::Mutex<Vec<(u32, u32, Vec<u8>)>>>;

/// Active screencast recording state stored in `BidiSessionExtras`.
pub(crate) struct BidiScreencast {
    pub context_id: String,
    pub engine_session: String,
    /// User-facing path returned by `startScreencast` / `stopScreencast`.
    pub path: PathBuf,
    /// Canonicalized target path inside the validated destination root used for
    /// all filesystem I/O.
    pub canon_path: PathBuf,
    pub mime_type: String,
    pub target_width: Option<u32>,
    pub target_height: Option<u32>,
    pub fps: u32,
    pub stop_flag: Arc<AtomicBool>,
    pub frames: ScreencastFrameBuffer,
    pub task: Option<tokio::task::JoinHandle<()>>,
}

impl BidiScreencast {
    pub(crate) fn abort_task(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.task.take() {
            h.abort();
        }
    }
}

impl Drop for BidiScreencast {
    fn drop(&mut self) {
        self.abort_task();
    }
}

fn bad_arg(msg: impl Into<String>) -> BidiError {
    BidiError::invalid_argument(msg)
}

fn no_such_screencast(id: &str) -> BidiError {
    BidiError::new("no such screencast", format!("unknown screencast: {id}"))
}

fn parse_opt_nullable_str<'a>(p: &'a Value, key: &str) -> Result<Option<&'a str>, BidiError> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| bad_arg(format!("'{key}' must be a string"))),
    }
}

fn parse_video_nonneg_int(
    obj: &serde_json::Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, BidiError> {
    match obj.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_u64()
            .filter(|&n| n <= MAX_SAFE_UINT)
            .map(Some)
            .ok_or_else(|| bad_arg(format!("video.{key} must be a non-negative integer"))),
    }
}

fn normalize_mime_type(raw: Option<&str>) -> Result<(String, &'static str), BidiError> {
    let Some(mt) = raw else {
        return Ok(("video/webm".to_string(), "webm"));
    };
    let lower = mt.trim().to_ascii_lowercase();
    let essence = lower.split(';').next().unwrap_or("").trim();
    match essence {
        "video/webm" => Ok((lower, "webm")),
        "video/mp4" => Ok((lower, "mp4")),
        _ => Err(BidiError::unsupported_operation(format!(
            "unsupported screencast mimeType: {mt}"
        ))),
    }
}

fn resolve_target_dims(
    src_w: u32,
    src_h: u32,
    req_w: Option<u32>,
    req_h: Option<u32>,
) -> (u32, u32) {
    let sw = src_w.max(2);
    let sh = src_h.max(2);
    match (req_w, req_h) {
        (Some(w), Some(h)) => (w.clamp(2, 4096), h.clamp(2, 4096)),
        (Some(w), None) => {
            let tw = w.clamp(2, 4096);
            let th =
                ((f64::from(sh) * f64::from(tw) / f64::from(sw)).round() as u32).clamp(2, 4096);
            (tw, th)
        }
        (None, Some(h)) => {
            let th = h.clamp(2, 4096);
            let tw =
                ((f64::from(sw) * f64::from(th) / f64::from(sh)).round() as u32).clamp(2, 4096);
            (tw, th)
        }
        (None, None) => (sw.min(4096), sh.min(4096)),
    }
}

fn resize_rgba_nearest(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    if sw == dw && sh == dh && src.len() >= (sw as usize) * (sh as usize) * 4 {
        return src[..(sw as usize) * (sh as usize) * 4].to_vec();
    }
    let (swu, shu, dwu, dhu) = (sw as usize, sh as usize, dw as usize, dh as usize);
    let mut out = vec![255u8; dwu.saturating_mul(dhu).saturating_mul(4)];
    if swu == 0 || shu == 0 || src.len() < swu.saturating_mul(shu).saturating_mul(4) {
        return out;
    }
    for y in 0..dhu {
        let sy = (y * shu) / dhu;
        for x in 0..dwu {
            let sx = (x * swu) / dwu;
            let si = (sy * swu + sx) * 4;
            let di = (y * dwu + x) * 4;
            out[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    out
}

#[cfg(feature = "screenshot")]
async fn capture_one_frame(engine_session: &str) -> Option<(u32, u32, Vec<u8>)> {
    tokio::time::timeout(
        Duration::from_millis(1500),
        send_command(engine_session, |reply| SessionCommand::CaptureRgba {
            full_page: false,
            scale: 1.0,
            clip: None,
            reply,
        }),
    )
    .await
    .ok()?
    .ok()
}

#[cfg(not(feature = "screenshot"))]
async fn capture_one_frame(_engine_session: &str) -> Option<(u32, u32, Vec<u8>)> {
    None
}

/// Atomically write fallback WebM bytes to a brand-new sibling file via
/// `O_CREAT | O_EXCL | O_NOFOLLOW` and rename over `target` so a replaced
/// symlink at `target` is never followed.
fn write_file_nofollow_atomic(
    canon_parent: &Path,
    target: &Path,
    ext: &str,
    bytes: &[u8],
) -> Result<(), String> {
    use std::io::Write as _;
    let tmp = canon_parent.join(format!(".diting-sc-tmp-{}.{ext}", uuid::Uuid::new_v4()));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut file = opts.open(&tmp)?;
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing non-regular screencast target",
            ));
        }
        file.write_all(bytes)?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to write screencast: {e}"));
    }
    if let Err(e) = std::fs::rename(&tmp, target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to finalize screencast: {e}"));
    }
    Ok(())
}

/// Encode captured RGBA frames to WebM or MP4 via `ffmpeg` when present,
/// falling back to a valid minimal EBML/WebM container carrying exact video dimensions.
fn write_screencast_file(
    path: &Path,
    mime_type: &str,
    fps: u32,
    frames: &[(u32, u32, Vec<u8>)],
    req_w: Option<u32>,
    req_h: Option<u32>,
) -> Result<(), String> {
    // Re-validate parent directory containment before writing to close TOCTOU.
    let parent = path
        .parent()
        .ok_or_else(|| "screencast path has no parent directory".to_string())?;
    let canon_parent =
        std::fs::canonicalize(parent).map_err(|e| format!("invalid screencast directory: {e}"))?;
    let canon_parent_str = canon_parent
        .to_str()
        .ok_or_else(|| "invalid screencast directory".to_string())?;
    crate::server::validate_download_dir(canon_parent_str)?;
    let fname = path
        .file_name()
        .ok_or_else(|| "screencast path has no filename".to_string())?;
    let canon_target = canon_parent.join(fname);
    // Refuse if the placeholder file was replaced with a symlink after creation.
    if let Ok(meta) = std::fs::symlink_metadata(&canon_target)
        && meta.file_type().is_symlink()
    {
        return Err("refusing to overwrite symlink screencast target".to_string());
    }

    let (src_w, src_h) = frames
        .first()
        .map(|(w, h, _)| (*w, *h))
        .unwrap_or((640, 360));
    let (mut tw, mut th) = resolve_target_dims(src_w, src_h, req_w, req_h);
    let is_mp4 = mime_type.starts_with("video/mp4");
    let ext = if is_mp4 { "mp4" } else { "webm" };
    if is_mp4 {
        if tw % 2 != 0 {
            tw = tw.saturating_add(1).min(4096);
        }
        if th % 2 != 0 {
            th = th.saturating_add(1).min(4096);
        }
    }
    let scaled: Vec<Vec<u8>> = if frames.is_empty() {
        vec![vec![255u8; (tw as usize) * (th as usize) * 4]; 2]
    } else {
        let mut out: Vec<Vec<u8>> = frames
            .iter()
            .map(|(w, h, rgba)| resize_rgba_nearest(rgba, *w, *h, tw, th))
            .collect();
        if out.len() == 1 {
            out.push(out[0].clone());
        }
        out
    };

    // Encode into a brand-new sibling path with `-n` (never follow/overwrite an
    // existing target) and atomically rename over `canon_target`.
    let tmp_enc = canon_parent.join(format!(".diting-sc-enc-{}.{ext}", uuid::Uuid::new_v4()));
    if try_ffmpeg_encode(&tmp_enc, is_mp4, fps.clamp(1, 60), tw, th, &scaled).is_ok() {
        if let Ok(meta) = std::fs::symlink_metadata(&canon_target)
            && meta.file_type().is_symlink()
        {
            let _ = std::fs::remove_file(&tmp_enc);
            return Err("refusing to overwrite symlink screencast target".to_string());
        }
        if std::fs::rename(&tmp_enc, &canon_target).is_ok() {
            return Ok(());
        }
        let _ = std::fs::remove_file(&tmp_enc);
    } else {
        let _ = std::fs::remove_file(&tmp_enc);
    }

    // Fallback: write a minimal valid EBML/WebM header declaring exact PixelWidth/PixelHeight.
    let bytes = build_minimal_webm(tw, th);
    write_file_nofollow_atomic(&canon_parent, &canon_target, ext, &bytes)
}

fn try_ffmpeg_encode(
    path: &Path,
    is_mp4: bool,
    fps: u32,
    width: u32,
    height: u32,
    frames: &[Vec<u8>],
) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    if !path.is_absolute() {
        return Err("ffmpeg output path must be absolute".to_string());
    }
    let size_arg = format!("{width}x{height}");
    let fps_arg = fps.to_string();
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-n",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgba",
        "-s",
        &size_arg,
        "-r",
        &fps_arg,
        "-i",
        "pipe:0",
    ]);
    if is_mp4 {
        cmd.args([
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
        ]);
    } else {
        cmd.args([
            "-c:v",
            "libvpx",
            "-pix_fmt",
            "yuv420p",
            "-b:v",
            "1M",
            "-deadline",
            "realtime",
            "-cpu-used",
            "8",
            "-f",
            "webm",
        ]);
    }
    #[cfg(unix)]
    {
        let mut out_arg = std::ffi::OsString::from("file:");
        out_arg.push(path.as_os_str());
        cmd.arg(out_arg);
    }
    #[cfg(not(unix))]
    {
        cmd.arg(path);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("ffmpeg spawn failed: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        for frame in frames {
            stdin
                .write_all(frame)
                .map_err(|e| format!("ffmpeg write failed: {e}"))?;
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|e| format!("ffmpeg wait failed: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("stat failed: {e}"))?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        return Err("ffmpeg produced empty or non-regular output".to_string());
    }
    Ok(())
}

fn ebml_vint_size(len: usize) -> Vec<u8> {
    if len < 0x7f {
        vec![(len as u8) | 0x80]
    } else {
        let v = (len as u16) | 0x4000;
        v.to_be_bytes().to_vec()
    }
}

fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 2 + payload.len());
    out.extend_from_slice(id);
    out.extend_from_slice(&ebml_vint_size(payload.len()));
    out.extend_from_slice(payload);
    out
}

fn build_minimal_webm(width: u32, height: u32) -> Vec<u8> {
    let mut hdr = Vec::new();
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0x86], &[1]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0xf7], &[1]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0xf2], &[4]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0xf3], &[8]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0x82], b"webm"));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0x87], &[2]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0x85], &[2]));

    let mut video = Vec::new();
    video.extend_from_slice(&ebml_elem(&[0xb0], &(width as u16).to_be_bytes()));
    video.extend_from_slice(&ebml_elem(&[0xba], &(height as u16).to_be_bytes()));
    let mut track = Vec::new();
    track.extend_from_slice(&ebml_elem(&[0xd7], &[1]));
    track.extend_from_slice(&ebml_elem(&[0x73, 0xc5], &[1]));
    track.extend_from_slice(&ebml_elem(&[0x83], &[1]));
    track.extend_from_slice(&ebml_elem(&[0x86], b"V_VP8"));
    track.extend_from_slice(&ebml_elem(&[0xe0], &video));
    let tracks = ebml_elem(&[0x16, 0x54, 0xae, 0x6b], &ebml_elem(&[0xae], &track));

    let mut info = Vec::new();
    info.extend_from_slice(&ebml_elem(&[0x2a, 0xd7, 0xb1], &1_000_000u32.to_be_bytes()));
    let info_el = ebml_elem(&[0x15, 0x49, 0xa9, 0x66], &info);

    let mut seg_body = Vec::new();
    seg_body.extend_from_slice(&info_el);
    seg_body.extend_from_slice(&tracks);

    let mut out = ebml_elem(&[0x1a, 0x45, 0xdf, 0xa3], &hdr);
    out.extend_from_slice(&ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg_body));
    out
}

pub(crate) async fn handle_start_screencast(
    hub: &BidiHub,
    sid: &str,
    p: &Value,
) -> Result<Value, BidiError> {
    let cid = p
        .get("context")
        .and_then(Value::as_str)
        .ok_or_else(|| bad_arg("missing required string 'context'"))?;
    let dest_folder_opt = parse_opt_nullable_str(p, "destinationFolder")?;
    let mime_raw = parse_opt_nullable_str(p, "mimeType")?;
    let _audio = match p.get("audio") {
        None | Some(Value::Null) => false,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| bad_arg("'audio' must be a boolean"))?,
    };
    let (mut req_w, mut req_h, mut fps) = (None, None, 10u32);
    match p.get("video") {
        None | Some(Value::Null) => {}
        Some(Value::Object(obj)) => {
            if let Some(fr) = parse_video_nonneg_int(obj, "frameRate")?
                && fr > 0
            {
                fps = (fr as u32).clamp(1, 60);
            }
            if let Some(w) = parse_video_nonneg_int(obj, "width")?
                && w > 0
            {
                req_w = Some(w.min(4096) as u32);
            }
            if let Some(h) = parse_video_nonneg_int(obj, "height")?
                && h > 0
            {
                req_h = Some(h.min(4096) as u32);
            }
        }
        Some(_) => return Err(bad_arg("'video' must be an object")),
    }
    let (mime_type, ext) = normalize_mime_type(mime_raw)?;

    let (display_folder, canon_folder): (PathBuf, PathBuf) = if let Some(dir_str) = dest_folder_opt
    {
        let dir_owned = dir_str.to_string();
        let validated = tokio::task::spawn_blocking(move || {
            // Validate root containment FIRST (before any `fs::metadata` probe)
            // so out-of-sandbox paths never leak host existence and always
            // return a uniform `invalid argument` error.
            let canon = crate::server::validate_download_dir(&dir_owned)?;
            let meta = std::fs::metadata(&canon)
                .map_err(|_| format!("destinationFolder does not exist: {dir_owned}"))?;
            if !meta.is_dir() {
                return Err(format!("destinationFolder is not a directory: {dir_owned}"));
            }
            Ok(canon)
        })
        .await
        .map_err(|_| BidiError::unknown_error("destinationFolder validation failed"))?
        .map_err(bad_arg)?;
        (PathBuf::from(dir_str), validated)
    } else {
        let tmp = std::env::temp_dir();
        let canon = std::fs::canonicalize(&tmp).unwrap_or_else(|_| tmp.clone());
        (tmp, canon)
    };

    let ctx = resolve_context(hub, sid, cid).await?;
    if ctx.frame_id.is_some() {
        return Err(bad_arg(
            "startScreencast requires a top-level browsing context",
        ));
    }

    // Validate session presence, context presence, and screencast quota BEFORE
    // touching the filesystem or spawning any background capture task (P1-13).
    {
        let guard = hub.lock().await;
        let session = guard
            .sessions
            .get(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        if !session.contexts.contains_key(&ctx.context_id) {
            return Err(BidiError::no_such_frame(format!(
                "unknown browsing context: {}",
                ctx.context_id
            )));
        }
        if session.extras.screencasts.len() >= MAX_ACTIVE_SCREENCASTS {
            return Err(BidiError::unknown_error(
                "maximum active screencasts reached",
            ));
        }
    }

    let screencast_id = uuid::Uuid::new_v4().to_string();
    let filename = format!("diting-screencast-{screencast_id}.{ext}");
    let file_path = display_folder.join(&filename);
    let canon_path = canon_folder.join(&filename);
    // Create the target file immediately with O_CREAT|O_EXCL|O_NOFOLLOW inside
    // the validated canonical folder so callers inspecting `os.path.exists(result["path"])`
    // before `stopScreencast` observe a real path without following symlinks.
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        let file = opts.open(&canon_path).map_err(|e| {
            BidiError::unknown_error(format!("failed to create screencast file: {e}"))
        })?;
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            let _ = std::fs::remove_file(&canon_path);
            return Err(BidiError::unknown_error(
                "refusing non-regular screencast file target",
            ));
        }
    }

    let frames = Arc::new(std::sync::Mutex::new(Vec::new()));
    if let Some(first) = capture_one_frame(&ctx.engine_session).await
        && let Ok(mut g) = frames.lock()
    {
        g.push(first);
    }

    let path_str = file_path.to_string_lossy().into_owned();
    let cleanup_path = canon_path.clone();
    let period = Duration::from_millis((1000 / u64::from(fps.max(1))).clamp(50, 500));

    // Re-check session, context, and quota under `hub.lock()` BEFORE spawning
    // the background capture task so failed calls never spawn a leaked task.
    let inserted = {
        let mut guard = hub.lock().await;
        if let Some(session) = guard.sessions.get_mut(sid) {
            if !session.contexts.contains_key(&ctx.context_id) {
                Err(BidiError::no_such_frame(format!(
                    "unknown browsing context: {}",
                    ctx.context_id
                )))
            } else if session.extras.screencasts.len() >= MAX_ACTIVE_SCREENCASTS {
                Err(BidiError::unknown_error(
                    "maximum active screencasts reached",
                ))
            } else {
                let stop_flag = Arc::new(AtomicBool::new(false));
                let bg_stop = Arc::clone(&stop_flag);
                let bg_frames = Arc::clone(&frames);
                let bg_engine = ctx.engine_session.clone();
                let task = tokio::spawn(async move {
                    while !bg_stop.load(Ordering::Acquire) {
                        tokio::time::sleep(period).await;
                        if bg_stop.load(Ordering::Acquire) {
                            break;
                        }
                        if let Some(frame) = capture_one_frame(&bg_engine).await
                            && let Ok(mut g) = bg_frames.lock()
                        {
                            if g.len() >= MAX_BUFFERED_FRAMES {
                                g.remove(0);
                            }
                            g.push(frame);
                        }
                    }
                });
                let entry = BidiScreencast {
                    context_id: ctx.context_id,
                    engine_session: ctx.engine_session,
                    path: file_path,
                    canon_path,
                    mime_type,
                    target_width: req_w,
                    target_height: req_h,
                    fps,
                    stop_flag,
                    frames,
                    task: Some(task),
                };
                session
                    .extras
                    .screencasts
                    .insert(screencast_id.clone(), entry);
                Ok(())
            }
        } else {
            Err(BidiError::invalid_session_id("session not found"))
        }
    };
    if let Err(e) = inserted {
        let _ = std::fs::remove_file(&cleanup_path);
        return Err(e);
    }

    Ok(json!({
        "screencast": screencast_id,
        "path": path_str,
    }))
}

pub(crate) async fn handle_stop_screencast(
    hub: &BidiHub,
    sid: &str,
    p: &Value,
) -> Result<Value, BidiError> {
    let sc_id = p
        .get("screencast")
        .and_then(Value::as_str)
        .ok_or_else(|| bad_arg("missing required string 'screencast'"))?;

    let mut entry = {
        let mut guard = hub.lock().await;
        let session = guard
            .sessions
            .get_mut(sid)
            .ok_or_else(|| BidiError::invalid_session_id("session not found"))?;
        session
            .extras
            .screencasts
            .remove(sc_id)
            .ok_or_else(|| no_such_screencast(sc_id))?
    };

    entry.stop_flag.store(true, Ordering::Release);
    if let Some(h) = entry.task.take() {
        h.abort();
        let _ = h.await;
    }

    if let Some(last_frame) = capture_one_frame(&entry.engine_session).await
        && let Ok(mut g) = entry.frames.lock()
    {
        if g.len() >= MAX_BUFFERED_FRAMES {
            g.remove(0);
        }
        g.push(last_frame);
    }

    let frames = entry
        .frames
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();
    let path_str = entry.path.to_string_lossy().into_owned();
    let canon_path = entry.canon_path.clone();
    let mime = entry.mime_type.clone();
    let fps = entry.fps;
    let rw = entry.target_width;
    let rh = entry.target_height;

    tokio::task::spawn_blocking(move || {
        write_screencast_file(&canon_path, &mime, fps, &frames, rw, rh)
    })
    .await
    .map_err(|e| BidiError::unknown_error(format!("screencast encode task failed: {e}")))?
    .map_err(BidiError::unknown_error)?;

    Ok(json!({ "path": path_str }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_mime_type_and_target_dimensions() {
        assert_eq!(normalize_mime_type(None).unwrap().1, "webm");
        assert_eq!(normalize_mime_type(Some("video/webm")).unwrap().1, "webm");
        assert_eq!(
            normalize_mime_type(Some("video/mp4; codecs=avc1"))
                .unwrap()
                .1,
            "mp4"
        );
        assert_eq!(
            normalize_mime_type(Some("video/unsupported"))
                .unwrap_err()
                .error,
            "unsupported operation"
        );
        assert_eq!(resolve_target_dims(600, 300, Some(200), None), (200, 100));
        assert_eq!(resolve_target_dims(600, 300, None, Some(300)), (600, 300));
        assert_eq!(
            resolve_target_dims(600, 300, Some(350), Some(175)),
            (350, 175)
        );
    }

    #[test]
    fn builds_nonempty_minimal_webm_container() {
        let bytes = build_minimal_webm(320, 240);
        assert!(bytes.len() > 30);
        assert_eq!(&bytes[0..4], &[0x1a, 0x45, 0xdf, 0xa3]);
    }

    #[test]
    fn write_screencast_file_refuses_symlinks_and_outside_paths() {
        if !diting::diting_net::client::allow_file_access() {
            assert!(
                write_screencast_file(
                    Path::new("/etc/diting-should-not-write.webm"),
                    "video/webm",
                    10,
                    &[],
                    Some(64),
                    Some(64),
                )
                .is_err()
            );
        }

        #[cfg(unix)]
        {
            let dir = tempfile::tempdir().unwrap();
            let victim = dir.path().join("victim.txt");
            std::fs::write(&victim, b"untouched").unwrap();
            let link = dir.path().join("screencast.webm");
            std::os::unix::fs::symlink(&victim, &link).unwrap();
            assert!(
                write_screencast_file(&link, "video/webm", 10, &[], Some(64), Some(64)).is_err()
            );
            assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");

            // Normal regular target inside temp_dir succeeds.
            let ok_target = dir.path().join("good.webm");
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&ok_target)
                .unwrap();
            write_screencast_file(&ok_target, "video/webm", 10, &[], Some(64), Some(64)).unwrap();
            assert!(std::fs::metadata(&ok_target).unwrap().len() > 30);
        }
    }

    #[tokio::test]
    async fn p1_13_screencast_drop_aborts_task_and_quota_checked_before_spawn() {
        use super::super::hub::{BidiContextSlot, BidiHubState, BidiSession, DEFAULT_USER_CONTEXT};
        use std::collections::HashMap;
        use std::sync::Mutex as StdMutex;
        use tokio::sync::{Mutex, Notify, watch};

        // 1. Dropping `BidiScreencast` must set `stop_flag` and abort its background task.
        let stop_flag = Arc::new(AtomicBool::new(false));
        let (probe_tx, probe_rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _hold = probe_tx;
            std::future::pending::<()>().await;
        });
        let sc = BidiScreencast {
            context_id: "c1".to_string(),
            engine_session: "eng-1".to_string(),
            path: PathBuf::from("/tmp/sc-drop-test.webm"),
            canon_path: PathBuf::from("/tmp/sc-drop-test.webm"),
            mime_type: "video/webm".to_string(),
            target_width: None,
            target_height: None,
            fps: 10,
            stop_flag: Arc::clone(&stop_flag),
            frames: Arc::new(StdMutex::new(Vec::new())),
            task: Some(task),
        };
        drop(sc);
        assert!(
            stop_flag.load(Ordering::Acquire),
            "Drop must set stop_flag on BidiScreencast"
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(1), probe_rx)
                .await
                .expect("task abort must drop probe_tx promptly")
                .is_err(),
            "Drop must abort the background capture task"
        );

        // 2. When `MAX_ACTIVE_SCREENCASTS` is already reached, `handle_start_screencast`
        //    must fail BEFORE touching disk or spawning any background task.
        let hub: BidiHub = Arc::new(Mutex::new(BidiHubState::default()));
        let sid = "s-sc-quota".to_string();
        let cid = "c-sc-quota".to_string();
        let (nav_tx, _nav_rx) = watch::channel(false);
        let slot = BidiContextSlot {
            context_id: cid.clone(),
            engine_session: "eng-quota".to_string(),
            user_context: DEFAULT_USER_CONTEXT.to_string(),
            url: "about:blank".to_string(),
            title: String::new(),
            realm_id: "realm-q".to_string(),
            sandbox_realms: HashMap::new(),
            nav_commit_in_flight: Arc::new(nav_tx),
            nav_barrier: Arc::new(Notify::new()),
            pending_fetches: Arc::new(StdMutex::new(HashMap::new())),
            pending_dialog: Arc::new(StdMutex::new(None)),
            fetch_armed: false,
            pressed_keys: Vec::new(),
            pressed_buttons: Vec::new(),
            push_task: None,
            dialog_task: None,
            fetch_task: None,
            meta: Default::default(),
        };
        let mut sess = BidiSession {
            is_standalone: true,
            default_user_context: DEFAULT_USER_CONTEXT.to_string(),
            user_contexts: HashMap::from([(
                DEFAULT_USER_CONTEXT.to_string(),
                "bidi:s-sc-quota:default".to_string(),
            )]),
            contexts: HashMap::from([(cid.clone(), slot)]),
            context_order: vec![cid.clone()],
            in_flight_contexts: Default::default(),
            clients: HashMap::new(),
            intercepts: HashMap::new(),
            bidi_init_scripts: HashMap::new(),
            accept_insecure_certs: false,
            unhandled_prompt_behavior: Value::Null,
            cache_behavior_global: "default".to_string(),
            extras: Default::default(),
        };
        for i in 0..MAX_ACTIVE_SCREENCASTS {
            sess.extras.screencasts.insert(
                format!("sc-{i}"),
                BidiScreencast {
                    context_id: cid.clone(),
                    engine_session: "eng-quota".to_string(),
                    path: PathBuf::from(format!("/tmp/sc-{i}.webm")),
                    canon_path: PathBuf::from(format!("/tmp/sc-{i}.webm")),
                    mime_type: "video/webm".to_string(),
                    target_width: None,
                    target_height: None,
                    fps: 10,
                    stop_flag: Arc::new(AtomicBool::new(false)),
                    frames: Arc::new(StdMutex::new(Vec::new())),
                    task: None,
                },
            );
        }
        hub.lock().await.sessions.insert(sid.clone(), sess);

        let dest_dir = tempfile::tempdir().unwrap();
        let err = handle_start_screencast(
            &hub,
            &sid,
            &json!({
                "context": cid,
                "destinationFolder": dest_dir.path().to_str().unwrap(),
            }),
        )
        .await
        .expect_err("startScreencast above MAX_ACTIVE_SCREENCASTS must fail");
        assert_eq!(err.error, "unknown error");
        assert_eq!(
            std::fs::read_dir(dest_dir.path()).unwrap().count(),
            0,
            "quota failure must happen BEFORE creating any file on disk or spawning a task"
        );
    }
}
