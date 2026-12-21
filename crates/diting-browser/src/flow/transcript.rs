//! The #44 transcript pair: local-tool plumbing, deliberately NOT a general
//! exec. The argv is fixed — ffmpeg and the OCR/ASR helper with numeric
//! args only, clamped — so a flow can aim the capability at a file, never
//! at a shell. The evolving half of the pipeline (frame merge, majority
//! vote, SRT assembly, OCR/ASR fusion) lives in flow eval steps, editable
//! without an engine rebuild.

use super::{str_arg, substitute};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt as _;

const MAX_TRANSCRIPT_SECS: u64 = 7_200;
const MAX_TRANSCRIPT_FRAMES: usize = 20_000;
const MAX_ASR_WAV_BYTES: u64 = 256 * 1024 * 1024;
const MAX_TOOL_STDOUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_TOOL_STDERR_BYTES: usize = 4 * 1024 * 1024;
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(300);
const HELPER_TIMEOUT: Duration = Duration::from_secs(300);

/// Private `0700` per-invocation temp directory (atomic `DirBuilder::create`,
/// no predictable `/tmp` clobber or world-readable extracted media).
struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn create(prefix: &str, op: &str) -> Result<Self, String> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for attempt in 0..32u32 {
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = base.join(format!(
                "{prefix}-{pid}-{:x}-{seq}-{attempt}",
                crate::now_nanos()
            ));
            let mut db = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                db.mode(0o700);
            }
            match db.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{op}: tempdir: {e}")),
            }
        }
        Err(format!("{op}: could not allocate unique private tempdir"))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Apply a minimal safe environment allowlist so host secrets (`DITING_TOKEN`,
/// `DITING_PROXY`, cloud credentials) are never inherited by ffmpeg or helper binaries.
fn apply_safe_tool_env(cmd: &mut tokio::process::Command) {
    cmd.env_clear();
    for key in [
        "PATH",
        "HOME",
        "TMPDIR",
        "TEMP",
        "TMP",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "DYLD_FALLBACK_LIBRARY_PATH",
        "XDG_CACHE_HOME",
    ] {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
}

struct BoundedOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Run an external tool with `kill_on_drop(true)`, sanitized env, bounded
/// stdout/stderr pipe readers, and a strict wall-clock timeout.
async fn run_bounded_command(
    cmd: &mut tokio::process::Command,
    timeout: Duration,
    max_stdout: usize,
    max_stderr: usize,
    op: &str,
    label: &str,
) -> Result<BoundedOutput, String> {
    apply_safe_tool_env(cmd);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{op}: {label} spawn: {e}"))?;
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let read_pair = async {
        let out_fut = async {
            let mut buf = Vec::new();
            if let Some(ref mut r) = stdout {
                let _ = r
                    .take((max_stdout as u64).saturating_add(1))
                    .read_to_end(&mut buf)
                    .await;
            }
            buf
        };
        let err_fut = async {
            let mut buf = Vec::new();
            if let Some(ref mut r) = stderr {
                let _ = r
                    .take((max_stderr as u64).saturating_add(1))
                    .read_to_end(&mut buf)
                    .await;
            }
            buf
        };
        let (out_buf, err_buf) = tokio::join!(out_fut, err_fut);
        let status = child
            .wait()
            .await
            .map_err(|e| format!("{op}: {label} wait: {e}"))?;
        Ok::<BoundedOutput, String>(BoundedOutput {
            status,
            stdout: out_buf,
            stderr: err_buf,
        })
    };
    match tokio::time::timeout(timeout, read_pair).await {
        Ok(res) => {
            let out = res?;
            if out.stdout.len() > max_stdout {
                return Err(format!(
                    "{op}: {label} stdout exceeded {max_stdout}-byte cap"
                ));
            }
            if out.stderr.len() > max_stderr {
                return Err(format!(
                    "{op}: {label} stderr exceeded {max_stderr}-byte cap"
                ));
            }
            Ok(out)
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(format!(
                "{op}: {label} timed out after {}s",
                timeout.as_secs()
            ))
        }
    }
}

/// Reject ffmpeg flag injection (`-f ...`) and ANY protocol prefix (`foo:...`,
/// `http://`, `concat:`, `unix:`, `tee:`, `async:`, `cache:`, etc.) before the
/// first path separator (except a Windows drive letter `C:\` / `C:/`).
fn validate_local_media_input(input: &str, op: &str) -> Result<(), String> {
    if input.is_empty() || input.contains('\0') {
        return Err(format!("{op}: invalid input path"));
    }
    if input.starts_with('-') {
        return Err(format!("{op}: input path must not start with '-'"));
    }
    if input.contains("://") {
        return Err(format!(
            "{op}: input must be a local file path, not a protocol URI"
        ));
    }
    // Reject any FFmpeg protocol specifier (`proto:...`) appearing before the
    // first path separator, allowing only a single-letter Windows drive prefix.
    let first_seg = input.split(['/', '\\']).next().unwrap_or("");
    if let Some(colon) = first_seg.find(':') {
        let is_win_drive =
            colon == 1 && first_seg.as_bytes()[0].is_ascii_alphabetic() && first_seg.len() == 2;
        if !is_win_drive {
            return Err(format!(
                "{op}: input must be a local file path, not a protocol URI"
            ));
        }
    }
    Ok(())
}

/// Canonicalize `input`, verify it is an existing regular file (never a FIFO,
/// device like `/dev/zero`, or directory), and enforce either explicit
/// `DITING_MEDIA_DIR` root confinement or `DITING_ALLOW_FILE_ACCESS=1`.
fn resolve_local_media_file(input: &str, op: &str) -> Result<PathBuf, String> {
    let media_dir = std::env::var("DITING_MEDIA_DIR")
        .ok()
        .filter(|s| !s.is_empty());
    let allow_all = diting::diting_net::client::allow_file_access();
    if media_dir.is_none() && !allow_all {
        return Err(format!(
            "{op}: local media file access requires DITING_MEDIA_DIR or DITING_ALLOW_FILE_ACCESS=1"
        ));
    }
    let root_canon = match media_dir {
        Some(ref root) => Some(
            std::fs::canonicalize(root)
                .map_err(|e| format!("{op}: invalid DITING_MEDIA_DIR {root:?}: {e}"))?,
        ),
        None => None,
    };
    let canonical = std::fs::canonicalize(Path::new(input))
        .map_err(|e| format!("{op}: cannot resolve local media file {input:?}: {e}"))?;
    if let Some(ref root) = root_canon {
        if !canonical.starts_with(root) {
            return Err(format!(
                "{op}: input path escapes DITING_MEDIA_DIR confinement"
            ));
        }
    }
    let meta = std::fs::symlink_metadata(&canonical)
        .map_err(|e| format!("{op}: cannot stat local media file {input:?}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{op}: input must be a regular file"));
    }
    Ok(canonical)
}

fn validate_asr_lang(lang: &str) -> Result<(), String> {
    if lang.is_empty()
        || lang.len() > 16
        || lang.starts_with('-')
        || !lang
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!("transcript_audio: invalid lang {lang:?}"));
    }
    Ok(())
}

/// `transcript_frames` — the OCR leg: ffmpeg samples the video at a fixed
/// fps, then `DITING_OCR_BIN` reads every frame. Output: one JSON line per
/// frame (`{file, texts: [{t, y}]}`, y = top-origin normalized). Absent
/// tools are a clean error receipt — the no-capability posture, not a
/// crash; the frames dir is a tempdir, removed before returning.
pub(super) async fn exec_transcript_frames_step(
    a: &Value,
    vars: &Map<String, Value>,
) -> Result<Value, String> {
    let a = substitute(a, vars).map_err(|e| format!("transcript_frames: {e}"))?;
    let input = str_arg(&a, "input", "transcript_frames")?;
    validate_local_media_input(&input, "transcript_frames")?;
    let fps = a
        .get("fps")
        .and_then(|v| v.as_f64())
        .filter(|v| v.is_finite())
        .unwrap_or(2.0)
        .clamp(0.5, 10.0);
    let scale = a
        .get("scale")
        .and_then(|v| v.as_u64())
        .unwrap_or(640)
        .clamp(320, 1920);
    let ocr_bin = std::env::var("DITING_OCR_BIN").unwrap_or_default();
    if ocr_bin.is_empty() {
        return Err(
            "transcript_frames: DITING_OCR_BIN not set — point it at the OCR helper \
             (see the drama-transcript flow's docs)"
                .into(),
        );
    }
    let media_path = resolve_local_media_file(&input, "transcript_frames")?;
    let dir_guard = TempDirGuard::create("diting-transcript", "transcript_frames")?;
    let dir = dir_guard.path().to_path_buf();

    // PTS is the timeline truth (#44's hard constraint), so sampling is
    // select-on-container-time (`t`, not frame-count — VFR-safe), and the
    // chosen frames' own timestamps ride along via showinfo's stderr —
    // parsed in output order, which -fps_mode vfr keeps 1:1 with the
    // %04d filenames. Without vfr the image2 muxer duplicates selected
    // frames up to the source frame rate (measured: 179 selected, 2684
    // written) and the numbering lies.
    let step = 1.0 / fps;
    let dir_pattern = dir.join("frame_%04d.jpg");
    let mut ff_cmd = tokio::process::Command::new("ffmpeg");
    ff_cmd
        .arg("-hide_banner")
        .arg("-nostats")
        .arg("-loglevel")
        .arg("info")
        .arg("-protocol_whitelist")
        .arg("file")
        .arg("-y")
        .arg("-i")
        .arg(&media_path)
        .arg("-t")
        .arg(MAX_TRANSCRIPT_SECS.to_string())
        .arg("-vf")
        .arg(format!(
            "select='isnan(prev_selected_t)+gte(t,prev_selected_t+{step})',scale={scale}:-1,showinfo"
        ))
        .arg("-fps_mode")
        .arg("vfr")
        .arg("-frames:v")
        .arg(MAX_TRANSCRIPT_FRAMES.to_string())
        .arg(&dir_pattern);
    let ff = run_bounded_command(
        &mut ff_cmd,
        FFMPEG_TIMEOUT,
        MAX_TOOL_STDERR_BYTES,
        MAX_TOOL_STDERR_BYTES,
        "transcript_frames",
        "ffmpeg",
    )
    .await?;
    if !ff.status.success() {
        return Err(format!(
            "transcript_frames: ffmpeg failed: {}",
            String::from_utf8_lossy(&ff.stderr).trim()
        ));
    }
    // showinfo's per-frame line: "n: 1 pts: 7680 pts_time:0.5 ..." —
    // one pts_time per selected frame, same order as the jpgs.
    let pts_s: Vec<f64> = String::from_utf8_lossy(&ff.stderr)
        .lines()
        .filter_map(|l| l.split_once("pts_time:"))
        .filter_map(|(_, rest)| {
            rest.split(|c: char| c.is_whitespace())
                .next()
                .and_then(|v| v.parse::<f64>().ok())
        })
        .collect();
    let dir_for_scan = dir.clone();
    let frames: Vec<std::path::PathBuf> = tokio::task::spawn_blocking(move || {
        let mut frames: Vec<std::path::PathBuf> = match std::fs::read_dir(&dir_for_scan) {
            Ok(rd) => rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jpg"))
                .collect(),
            Err(_) => Vec::new(),
        };
        // Numeric frame order, not lexicographic: %04d padding runs out at
        // 10k frames (~83min at fps=2), past which frame_10000 sorts before
        // frame_9999 bytewise and the OCR lines arrive out of order — the
        // merge walks cues assuming frame order.
        frames.sort_by_key(|p| {
            p.file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| s.rsplit('_').next())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0)
        });
        frames
    })
    .await
    .unwrap_or_default();
    if frames.is_empty() {
        let dir_rm = dir.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&dir_rm)).await;
        return Err(format!(
            "transcript_frames: no frames extracted from {input:?}"
        ));
    }
    if pts_s.len() != frames.len() {
        let dir_rm = dir.clone();
        let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&dir_rm)).await;
        return Err(format!(
            "transcript_frames: frame/timestamp mismatch — {} frames, {} showinfo timestamps \
             (ffmpeg build prints showinfo differently?)",
            frames.len(),
            pts_s.len()
        ));
    }

    // One helper process per ~500 frames: argv length stays far under the
    // OS limit even for a 2-hour episode at high fps, without a streaming
    // protocol between two fixed tools.
    let mut lines: Vec<Value> = Vec::with_capacity(frames.len());
    for chunk in frames.chunks(500) {
        let mut ocr_cmd = tokio::process::Command::new(&ocr_bin);
        ocr_cmd.args(chunk);
        let out = run_bounded_command(
            &mut ocr_cmd,
            HELPER_TIMEOUT,
            MAX_TOOL_STDOUT_BYTES,
            MAX_TOOL_STDERR_BYTES,
            "transcript_frames",
            "OCR helper",
        )
        .await?;
        if !out.status.success() {
            return Err(format!(
                "transcript_frames: OCR helper failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        for l in String::from_utf8_lossy(&out.stdout).lines() {
            if let Ok(v) = serde_json::from_str::<Value>(l) {
                lines.push(v);
            }
        }
    }
    let n = frames.len();
    let dir_rm = dir.clone();
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&dir_rm)).await;
    Ok(json!({
        "ok": true,
        "input": input,
        "fps": fps,
        "frames": n,
        // Container PTS per frame, seconds, 1-based frame i → pts[i-1].
        // The cue timeline is built on these, never on frame-count math.
        "pts": pts_s,
        "lines": lines,
    }))
}

/// `transcript_audio` — the ASR leg: ffmpeg splits the track to 16k mono
/// wav, then whisper.cpp (`DITING_ASR_BIN`, default whisper-cli, with
/// `DITING_ASR_MODEL`) transcribes it. Output: whisper's stdout segments
/// parsed to `[{start_s, end_s, text}]` — coarser than OCR but it hears
/// what the censor asterisked out of the burned-in subtitles.
pub(super) async fn exec_transcript_audio_step(
    a: &Value,
    vars: &Map<String, Value>,
) -> Result<Value, String> {
    let a = substitute(a, vars).map_err(|e| format!("transcript_audio: {e}"))?;
    let input = str_arg(&a, "input", "transcript_audio")?;
    validate_local_media_input(&input, "transcript_audio")?;
    let lang = a
        .get("lang")
        .and_then(|v| v.as_str())
        .unwrap_or("zh")
        .to_string();
    validate_asr_lang(&lang)?;
    let threads = a
        .get("threads")
        .and_then(|v| v.as_u64())
        .unwrap_or(8)
        .clamp(1, 16);
    let model = std::env::var("DITING_ASR_MODEL").unwrap_or_default();
    if model.is_empty() {
        return Err(
            "transcript_audio: DITING_ASR_MODEL not set — point it at a ggml whisper model \
             (e.g. ~/.cache/whisper/ggml-base.bin)"
                .into(),
        );
    }
    let asr_bin = std::env::var("DITING_ASR_BIN").unwrap_or_else(|_| "whisper-cli".to_string());
    let media_path = resolve_local_media_file(&input, "transcript_audio")?;
    let dir_guard = TempDirGuard::create("diting-asr", "transcript_audio")?;
    let wav = dir_guard.path().join("audio.wav");
    let mut ff_cmd = tokio::process::Command::new("ffmpeg");
    ff_cmd
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-protocol_whitelist")
        .arg("file")
        .arg("-y")
        .arg("-i")
        .arg(&media_path)
        .arg("-t")
        .arg(MAX_TRANSCRIPT_SECS.to_string())
        .arg("-ar")
        .arg("16000")
        .arg("-ac")
        .arg("1")
        .arg("-fs")
        .arg(MAX_ASR_WAV_BYTES.to_string())
        .arg(&wav);
    let ff = run_bounded_command(
        &mut ff_cmd,
        FFMPEG_TIMEOUT,
        MAX_TOOL_STDERR_BYTES,
        MAX_TOOL_STDERR_BYTES,
        "transcript_audio",
        "ffmpeg",
    )
    .await?;
    if !ff.status.success() {
        return Err(format!(
            "transcript_audio: ffmpeg failed: {}",
            String::from_utf8_lossy(&ff.stderr).trim()
        ));
    }
    let mut asr_cmd = tokio::process::Command::new(&asr_bin);
    asr_cmd
        .arg("-m")
        .arg(&model)
        .arg("-l")
        .arg(&lang)
        .arg("-t")
        .arg(threads.to_string())
        .arg("--no-prints")
        .arg("-np")
        .arg(&wav);
    let out = run_bounded_command(
        &mut asr_cmd,
        HELPER_TIMEOUT,
        MAX_TOOL_STDOUT_BYTES,
        MAX_TOOL_STDERR_BYTES,
        "transcript_audio",
        "ASR",
    )
    .await?;
    if !out.status.success() {
        return Err(format!(
            "transcript_audio: ASR failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let segs = parse_whisper_segments(&String::from_utf8_lossy(&out.stdout));
    Ok(json!({
        "ok": true,
        "input": input,
        "lang": lang,
        "segments": segs,
    }))
}

/// whisper.cpp's stdout segment shape is
/// `[00:00:02.440 --> 00:00:04.560]  text` — stable across the brew
/// family and the `--no-prints` / `-np` flags used above. Hand-parsed so
/// the op carries no new dependency; banner and bracketless lines fall
/// through, and a timestamp pair with no text after it is dropped (whisper
/// prints those around music beds).
pub(super) fn parse_whisper_segments(stdout: &str) -> Vec<Value> {
    let parse = |s: &str| -> Option<f64> {
        let trimmed = s.trim();
        if trimmed.starts_with('-') {
            return None;
        }
        let p: Vec<&str> = trimmed.split(':').collect();
        let nums: Option<Vec<f64>> = p
            .iter()
            .map(|part| {
                let n = part.trim().parse::<f64>().ok()?;
                (n.is_finite() && n >= 0.0 && !part.trim().starts_with('-')).then_some(n)
            })
            .collect();
        let nums = nums?;
        let val = match nums.as_slice() {
            [h, m, sec] => h * 3600.0 + m * 60.0 + sec,
            [m, sec] => m * 60.0 + sec,
            _ => return None,
        };
        val.is_finite().then_some(val)
    };
    let mut segs = Vec::new();
    for l in stdout.lines() {
        let l = l.trim();
        let Some(open) = l.find('[') else { continue };
        let Some(close) = l[open..].find(']') else {
            continue;
        };
        let inner = &l[open + 1..open + close];
        let Some(arrow) = inner.find("-->") else {
            continue;
        };
        let (Some(st), Some(en)) = (parse(&inner[..arrow]), parse(&inner[arrow + 3..])) else {
            continue;
        };
        let text = l[open + close + 1..].trim();
        if !text.is_empty() {
            segs.push(json!({ "start_s": st, "end_s": en, "text": text }));
        }
    }
    segs
}
