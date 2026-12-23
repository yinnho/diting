//! Streaming HTTP(S) download layer — self-developed, zero new dependencies.
//!
//! Reuses diting_net's HttpClient primitives (cookie jar, proxy, SSRF guard)
//! but streams the body chunk-by-chunk to disk instead of buffering it in
//! memory, computing SHA-256 incrementally along the way. Supports Range-based
//! resume (206 append / 200 restart), Content-Disposition filename discovery,
//! and a chunk-level stall timeout so a dead connection cannot hang forever.

use anyhow::{anyhow, Context, Result};
use diting::diting_net::wire::header::CONTENT_DISPOSITION;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use url::Url;

use crate::config::proxy_from_env;
use diting::diting_net::client::validate_url;
use diting::diting_net::{CookieJar, HttpClient};

/// Per-chunk stall budget: if no bytes arrive for this long, give up instead
/// of hanging forever (dead NAT mapping, half-closed proxy socket).
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REDIRECTS: usize = 20;
const MAX_FILENAME_LEN: usize = 180;
/// Hard ceiling on total bytes written to disk per call. A runaway URL must
/// never be able to fill the disk; genuinely large files fit well under this.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const DEFAULT_FILENAME: &str = "download";

#[derive(Debug, Clone, serde::Deserialize)]
pub struct DownloadRequest {
    pub url: String,
    /// Explicit output filename. When omitted: Content-Disposition → URL tail
    /// → "download".
    #[serde(default)]
    pub filename: Option<String>,
    /// Resume an interrupted download when a local partial file exists
    /// (Range: bytes=N- → 206 append, or 200 → restart).
    #[serde(default)]
    pub resume: bool,
    /// Route through DITING_PROXY (auto-enabled for known blocked domains).
    #[serde(default)]
    pub use_proxy: bool,
    /// Set-Cookie-style entries ("name=value") scoped to the target host.
    #[serde(default)]
    pub cookies: Vec<String>,
    /// Relative subdirectory under the download root to place the file in
    /// (created as needed), so batch consumers can land assets straight into
    /// per-topic dirs instead of renaming across filesystems (#232).
    /// Path-cleaned: absolute paths, `..` segments and NUL are rejected.
    #[serde(default)]
    pub dir: Option<String>,
}

#[derive(Debug, serde::Serialize)]
pub struct DownloadResponse {
    /// Final URL after redirects.
    pub url: String,
    /// Absolute path of the completed file on disk.
    pub path: String,
    pub filename: String,
    /// Total bytes written to the file by THIS call (append counts only the
    /// appended portion; 0 when the file was already complete).
    pub size_bytes: u64,
    pub content_type: Option<String>,
    /// SHA-256 over the complete file content on disk.
    pub sha256: String,
    /// True when an existing partial file was continued via Range/206.
    pub resumed: bool,
}

/// Stream-download `req.url` to the download directory.
///
/// Runs entirely on Tokio (no V8 state involved), safe to await directly from
/// the axum runtime.
pub async fn do_download(req: DownloadRequest) -> Result<DownloadResponse> {
    if req.cookies.len() > 512 {
        return Err(anyhow!(
            "too many cookies ({} > max 512)",
            req.cookies.len()
        ));
    }
    crate::rate::check_domain(&req.url).map_err(anyhow::Error::msg)?;
    let start_url =
        Url::parse(req.url.trim()).with_context(|| format!("invalid url: {}", req.url))?;
    ensure_http_scheme(&start_url)?;
    // Same SSRF policy as /fetch: loopback/RFC1918/link-local rejected unless
    // DITING_ALLOW_PRIVATE_NETWORK is opted in. Never a request param.
    validate_url(&start_url, false)?;

    // Only pin the client when the caller explicitly sets `use_proxy`;
    // otherwise let `HttpClient::request_client` consult the unified top-level
    // router (`decide_route`) on every redirect hop.
    let proxy = if req.use_proxy {
        proxy_from_env()
    } else {
        None
    };
    let jar = Arc::new(CookieJar::new());
    for raw in &req.cookies {
        jar.set_cookie(raw.trim(), &start_url);
    }
    let mut client = HttpClient::with_full_options(jar.clone(), proxy.as_deref(), false);
    client.emulate_chrome = true;

    // Follow redirects through the unified `HttpClient` streaming transport so
    // every hop passes the same SSRF guard, cookie jar, and proxy router, and
    // we learn final response headers (including Content-Disposition) before
    // touching disk.
    let stream = client
        .fetch_stream_with_redirects(&start_url, None, MAX_REDIRECTS, true, true)
        .await?;
    let current = stream.url;
    let robots_hops: Vec<String> = stream.redirected_from.iter().map(Url::to_string).collect();
    let resp = stream.response;
    // Robots is decided per fetched URL (#175) — a redirect from an allowed
    // host onto a disallowed one must not land bytes on disk. Runs before
    // the body streams; no-op unless the operator opted in.
    crate::robots::assert_allowed_walk(current.as_str(), &robots_hops)
        .await
        .map_err(anyhow::Error::msg)?;

    let status = resp.status();
    if !(status == diting::diting_net::wire::StatusCode::OK
        || status == diting::diting_net::wire::StatusCode::PARTIAL_CONTENT)
    {
        return Err(anyhow!("http {}: download failed", status.as_u16()));
    }

    let headers = resp.headers().clone();
    let content_type = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap_or(s).trim().to_string());

    // Filename resolution: explicit param → Content-Disposition → URL tail →
    // default. The .part suffix marks in-flight data; renamed on success.
    let filename = match req
        .filename
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(explicit) => sanitize_filename(explicit),
        None => headers
            .get(CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_disposition)
            .map(|s| sanitize_filename(&s))
            .unwrap_or_else(|| {
                filename_from_url(&current)
                    .map(|s| sanitize_filename(&s))
                    .unwrap_or_else(|| DEFAULT_FILENAME.to_string())
            }),
    };
    let sub_opt = req
        .dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let fname_for_fs = filename.clone();
    let (final_path, part_path, existing_len) =
        tokio::task::spawn_blocking(move || -> Result<_> {
            let root = download_dir()?;
            let dir = match sub_opt.as_deref() {
                Some(sub) => create_contained_subdir(&root, &resolve_download_subdir(sub)?)?,
                None => root,
            };
            let final_path = dir.join(&fname_for_fs);
            let part_path = if req.resume {
                dir.join(format!("{}.part", fname_for_fs))
            } else {
                dir.join(format!(
                    "{}.{}.part",
                    fname_for_fs,
                    uuid::Uuid::new_v4().simple()
                ))
            };
            reject_symlink_path(&part_path)?;
            reject_symlink_path(&final_path)?;
            let existing_len = if req.resume {
                std::fs::symlink_metadata(&part_path)
                    .ok()
                    .filter(|m| m.is_file() && m.len() > 0 && m.len() < MAX_FILE_BYTES)
                    .map(|m| m.len())
            } else {
                None
            };
            Ok((final_path, part_path, existing_len))
        })
        .await
        .map_err(|e| anyhow!("download dir preparation task failed: {e}"))??;
    if req.resume {
        if let Some(len) = existing_len {
            let mut range_headers = std::collections::HashMap::new();
            range_headers.insert("Range".to_string(), format!("bytes={}-", len));
            let rr = client
                .fetch_stream_with_redirects(&current, Some(&range_headers), 0, true, true)
                .await?
                .response;
            let rs = rr.status();
            if rs == diting::diting_net::wire::StatusCode::PARTIAL_CONTENT {
                drop(resp);
                return stream_to_file(
                    rr,
                    &part_path,
                    len,
                    content_type,
                    current.to_string(),
                    &final_path,
                    &filename,
                    true,
                )
                .await;
            }
            if rs == diting::diting_net::wire::StatusCode::RANGE_NOT_SATISFIABLE {
                return Err(anyhow!(
                    "resume rejected: http 416 (partial file of {}B unusable)",
                    len
                ));
            }
            // 200 or any error status falls through to the plain body in `resp`.
        }
    }

    stream_to_file(
        resp,
        &part_path,
        0,
        content_type,
        current.to_string(),
        &final_path,
        &filename,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn stream_to_file(
    resp: diting::diting_net::wire::Response,
    part_path: &Path,
    start_offset: u64,
    content_type: Option<String>,
    final_url: String,
    final_path: &Path,
    filename: &str,
    resumed_flag: bool,
) -> Result<DownloadResponse> {
    // Append mode only when continuing a ranged transfer; a plain 200 always
    // rewrites from zero (server ignored our Range).
    let appending = start_offset > 0;
    let mut open_opts = tokio::fs::OpenOptions::new();
    #[cfg(unix)]
    open_opts.custom_flags(libc::O_NOFOLLOW);
    let mut file = if appending {
        open_opts
            .append(true)
            .open(part_path)
            .await
            .with_context(|| format!("open partial {}", part_path.display()))?
    } else {
        open_opts
            .create(true)
            .truncate(true)
            .write(true)
            .open(part_path)
            .await
            .with_context(|| format!("create {}", part_path.display()))?
    };
    let opened_meta = file
        .metadata()
        .await
        .with_context(|| format!("stat {}", part_path.display()))?;
    if !opened_meta.is_file() {
        return Err(anyhow!(
            "refusing non-regular download target {}",
            part_path.display()
        ));
    }

    let hasher = Arc::new(Mutex::new(Sha256::new()));
    if appending {
        // Stream-hash the already-on-disk prefix in 64 KiB chunks so a large
        // resumable .part file (up to 4 GB) is never loaded whole into RAM.
        use tokio::io::AsyncReadExt as _;
        let mut read_opts = tokio::fs::OpenOptions::new();
        read_opts.read(true);
        #[cfg(unix)]
        read_opts.custom_flags(libc::O_NOFOLLOW);
        let mut reader = read_opts
            .open(part_path)
            .await
            .with_context(|| format!("hashing existing partial {}", part_path.display()))?;
        if !reader
            .metadata()
            .await
            .with_context(|| format!("stat existing partial {}", part_path.display()))?
            .is_file()
        {
            return Err(anyhow!(
                "refusing non-regular download target {}",
                part_path.display()
            ));
        }
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = reader
                .read(&mut buf)
                .await
                .with_context(|| format!("reading existing partial {}", part_path.display()))?;
            if n == 0 {
                break;
            }
            hasher
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .update(&buf[..n]);
        }
    }

    struct AbortOnDrop(tokio::task::AbortHandle);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    let writer_handle: JoinHandle<Result<u64>> = {
        let hasher = hasher.clone();
        tokio::spawn(async move {
            let mut total: u64 = 0;
            let mut resp = resp;
            loop {
                let next = match timeout(IDLE_TIMEOUT, resp.chunk()).await {
                    Ok(item) => item,
                    Err(_) => {
                        return Err(anyhow!(
                            "download stalled: no data for {}s",
                            IDLE_TIMEOUT.as_secs()
                        ));
                    }
                };
                let Some(chunk) = next.map_err(|e| anyhow!("body read failed: {e}"))? else {
                    break;
                };
                let next_total = total.saturating_add(chunk.len() as u64);
                if start_offset.saturating_add(next_total) > MAX_FILE_BYTES {
                    return Err(anyhow!("exceeds {}B hard limit", MAX_FILE_BYTES));
                }
                file.write_all(&chunk)
                    .await
                    .map_err(|e| anyhow!("disk write failed: {e}"))?;
                hasher
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .update(&chunk);
                total = next_total;
            }
            file.flush()
                .await
                .map_err(|e| anyhow!("flush failed: {e}"))?;
            Ok(total)
        })
    };
    // Keep AbortOnDrop alive across `.await` so client disconnect immediately
    // aborts the spawned streaming task instead of leaking it in the background.
    let _writer_guard = AbortOnDrop(writer_handle.abort_handle());

    let written = writer_handle
        .await
        .map_err(|e| anyhow!("writer crashed: {e}"))??;

    // Atomically commit `part_path` to a unique non-existing destination without
    // TOCTOU overwrite or symlink following (`hard_link` returns EEXIST on any
    // existing regular file or symlink).
    let final_path_owned = finalize_part_atomically(part_path, final_path).await?;
    let final_filename = final_path_owned
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(filename)
        .to_string();

    let digest = hasher
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .finalize();
    let sha256 = digest
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect::<String>();

    Ok(DownloadResponse {
        url: final_url,
        path: final_path_owned.display().to_string(),
        filename: final_filename,
        size_bytes: written,
        content_type,
        sha256,
        resumed: resumed_flag,
    })
}

fn verify_contained_dir(root: &Path, dir: &Path) -> Result<()> {
    let canon_root = std::fs::canonicalize(root)
        .with_context(|| format!("canonicalize download root {}", root.display()))?;
    let canon_dir = std::fs::canonicalize(dir)
        .with_context(|| format!("canonicalize download subdir {}", dir.display()))?;
    if !canon_dir.starts_with(&canon_root) {
        return Err(anyhow!(
            "download subdir escapes download root via symlink: {}",
            dir.display()
        ));
    }
    Ok(())
}

fn reject_symlink_path(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => Err(anyhow!(
            "refusing symlink or non-regular path in download directory: {}",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(anyhow!("stat {}: {e}", path.display())),
    }
}

fn ensure_http_scheme(url: &Url) -> Result<()> {
    match url.scheme() {
        "http" | "https" => Ok(()),
        other => Err(anyhow!("unsupported scheme '{}': only http/https", other)),
    }
}

/// Walk `rel_sub` component-by-component under `root`, rejecting any existing
/// symlink or non-directory component BEFORE descending or creating children.
/// Unlike `create_dir_all(&root.join(rel_sub))`, this can never follow a
/// pre-existing symlink inside `root` to create directories outside `root`.
fn create_contained_subdir(root: &Path, rel_sub: &Path) -> Result<PathBuf> {
    let mut cur = root.to_path_buf();
    for comp in rel_sub.components() {
        let std::path::Component::Normal(seg) = comp else {
            return Err(anyhow!(
                "refusing non-normal path component in download subdir {}",
                rel_sub.display()
            ));
        };
        cur.push(seg);
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(anyhow!(
                        "refusing symlink or non-directory component in download path: {}",
                        cur.display()
                    ));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Err(create_err) = std::fs::create_dir(&cur) {
                    if create_err.kind() == std::io::ErrorKind::AlreadyExists {
                        let meta = std::fs::symlink_metadata(&cur)
                            .with_context(|| format!("stat {}", cur.display()))?;
                        if meta.file_type().is_symlink() || !meta.is_dir() {
                            return Err(anyhow!(
                                "refusing symlink or non-directory component in download path: {}",
                                cur.display()
                            ));
                        }
                    } else {
                        return Err(create_err)
                            .with_context(|| format!("create download subdir {}", cur.display()));
                    }
                }
            }
            Err(e) => return Err(anyhow!("stat {}: {e}", cur.display())),
        }
        verify_contained_dir(root, &cur)?;
    }
    Ok(cur)
}

fn download_dir() -> Result<PathBuf> {
    let dir = diting::env_knobs::download_dir_override()
        .unwrap_or_else(|| std::env::temp_dir().join("diting-downloads"));
    if !dir.exists() {
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("create download dir {}", dir.display()))?;
    }
    // DownloadResponse::path promises an ABSOLUTE path — an HTTP consumer's
    // cwd is a different universe, so a relative DITING_DOWNLOAD_DIR is
    // unreadable on the caller's side. Lexical absolutization, not canonicalize:
    // symlinked temp dirs (macOS /var → /private/var) must not rewrite the
    // operator's configured path.
    std::path::absolute(&dir).with_context(|| format!("absolutize download dir {}", dir.display()))
}

/// Caller-requested subdir under the download root (#232): must be relative
/// and free of `..` segments, Windows drive prefixes (`C:`), and hidden
/// segments, so a download can never escape the root on any platform.
fn resolve_download_subdir(sub: &str) -> Result<PathBuf> {
    if sub.contains('\0') {
        return Err(anyhow!("dir contains NUL byte"));
    }
    if sub.starts_with('/') || sub.starts_with('\\') || sub.contains(':') {
        return Err(anyhow!(
            "dir must be relative without drive prefix, got '{sub}'"
        ));
    }
    let mut cleaned = PathBuf::new();
    for seg in sub.split(['/', '\\']) {
        if seg.is_empty() {
            continue;
        }
        if seg.starts_with('.') {
            return Err(anyhow!(
                "dir must not contain hidden or '..' segments: '{sub}'"
            ));
        }
        cleaned.push(seg);
    }
    if cleaned.as_os_str().is_empty()
        || !cleaned
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return Err(anyhow!(
            "dir must be a non-empty relative path, got '{sub}'"
        ));
    }
    Ok(cleaned)
}

async fn finalize_part_atomically(part_path: &Path, desired: &Path) -> Result<PathBuf> {
    let parent = desired.parent().unwrap_or_else(|| Path::new("."));
    let stem = desired
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ext = desired.extension().and_then(|s| s.to_str());
    for n in 0u32..=10_000 {
        let candidate = if n == 0 {
            desired.to_path_buf()
        } else {
            let candidate_name = match ext {
                Some(e) => format!("{stem} ({n}).{e}"),
                None => format!("{stem} ({n})"),
            };
            parent.join(candidate_name)
        };
        match tokio::fs::hard_link(part_path, &candidate).await {
            Ok(()) => {
                let _ = tokio::fs::remove_file(part_path).await;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                // Fallback for filesystems without hard links: atomic O_CREAT|O_EXCL|O_NOFOLLOW.
                let mut opts = tokio::fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                opts.custom_flags(libc::O_NOFOLLOW);
                match opts.open(&candidate).await {
                    Ok(mut dst) => {
                        let mut src_opts = tokio::fs::OpenOptions::new();
                        src_opts.read(true);
                        #[cfg(unix)]
                        src_opts.custom_flags(libc::O_NOFOLLOW);
                        let mut src = src_opts.open(part_path).await.with_context(|| {
                            format!("open part {} for fallback copy", part_path.display())
                        })?;
                        tokio::io::copy(&mut src, &mut dst)
                            .await
                            .with_context(|| format!("finalize {}", candidate.display()))?;
                        dst.flush().await?;
                        let _ = tokio::fs::remove_file(part_path).await;
                        return Ok(candidate);
                    }
                    Err(e2) if e2.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e2) => {
                        return Err(anyhow!("finalize {}: {e2}", candidate.display()));
                    }
                }
            }
        }
    }
    Err(anyhow!(
        "could not allocate unique download filename for {}",
        desired.display()
    ))
}

/// Final path component of the URL (query/fragment stripped by Url), decoded.
fn filename_from_url(url: &Url) -> Option<String> {
    let last = url.path().rsplit('/').next()?;
    if last.is_empty() {
        return None;
    }
    let trimmed = diting::percent_decode_utf8(last).trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Strip directories, traversal, control characters; cap length keeping the
/// extension. Always yields a usable single-component name.
fn sanitize_filename(name: &str) -> String {
    let component: String = name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .map(|c| if c.is_control() { '_' } else { c })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .to_string();
    let component = if component.is_empty() {
        DEFAULT_FILENAME.to_string()
    } else {
        component
    };
    if component.len() > MAX_FILENAME_LEN || component.chars().count() > MAX_FILENAME_LEN {
        let ext: String = Path::new(&component)
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .filter(|e| e.len() <= 32 && e.len() + 1 < MAX_FILENAME_LEN)
            .unwrap_or_default();
        let stem_budget = MAX_FILENAME_LEN.saturating_sub(ext.len());
        let mut stem = String::with_capacity(stem_budget);
        for c in component.chars() {
            if stem.len() + c.len_utf8() > stem_budget {
                break;
            }
            stem.push(c);
        }
        let stem = stem.trim_end_matches('.');
        if stem.is_empty() {
            format!("{DEFAULT_FILENAME}{ext}")
        } else {
            format!("{stem}{ext}")
        }
    } else {
        component
    }
}

/// Split a Content-Disposition header on unquoted semicolons so `;` inside
/// quoted filenames stays intact and parameter names match whole tokens
/// (preventing `xfilename=` from hijacking `filename=`).
fn split_cd_params(header: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut start = 0usize;
    for (i, b) in header.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' if in_quotes => escaped = true,
            b'"' => in_quotes = !in_quotes,
            b';' if !in_quotes => {
                parts.push(header[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(header[start..].trim());
    parts
}

/// Extract filename from Content-Disposition, preferring RFC 5987
/// `filename*=UTF-8''...` over plain `filename="..."`.
fn parse_content_disposition(header: &str) -> Option<String> {
    let mut star_val: Option<String> = None;
    let mut plain_val: Option<String> = None;
    for part in split_cd_params(header).into_iter().skip(1) {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key.eq_ignore_ascii_case("filename*") && star_val.is_none() {
            let rest = val.trim_matches('"');
            // charset'lang'percent-encoded-value
            if let Some((_charset, remainder)) = rest.split_once('\'') {
                if let Some((_lang, encoded)) = remainder.split_once('\'') {
                    let cleaned = diting::percent_decode_utf8(encoded).trim().to_string();
                    if !cleaned.is_empty() {
                        star_val = Some(cleaned);
                    }
                }
            }
        } else if key.eq_ignore_ascii_case("filename") && plain_val.is_none() {
            let unquoted = val
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(val);
            let cleaned = diting::percent_decode_utf8(unquoted).trim().to_string();
            if !cleaned.is_empty() {
                plain_val = Some(cleaned);
            }
        }
    }
    star_val.or(plain_val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_rejects_traversal_and_separators() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("..\\..\\win\\system32"), "system32");
        assert_eq!(sanitize_filename(".."), "download");
        assert_eq!(sanitize_filename("."), "download");
        assert_eq!(sanitize_filename(""), "download");
        assert_eq!(sanitize_filename("  "), "download");
        assert_eq!(sanitize_filename("a\x00b\x1f.txt"), "a_b_.txt");
    }

    #[test]
    fn sanitize_caps_length_keeping_extension() {
        let long = format!("{}.tar.gz", "x".repeat(300));
        let out = sanitize_filename(&long);
        assert!(out.len() <= MAX_FILENAME_LEN);
        assert!(out.ends_with(".gz"));
        // Multibyte CJK filename must be capped by UTF-8 byte length (not
        // just char count) so `.part` stays under POSIX NAME_MAX=255.
        let cjk = format!("{}.pdf", "文".repeat(120));
        let out_cjk = sanitize_filename(&cjk);
        assert!(out_cjk.len() <= MAX_FILENAME_LEN, "len={}", out_cjk.len());
        assert!(out_cjk.ends_with(".pdf"));
        // Overlong extension must not bypass MAX_FILENAME_LEN or turn into a dotfile.
        let huge_ext = format!("a.{}", "x".repeat(300));
        let out_ext = sanitize_filename(&huge_ext);
        assert!(out_ext.len() <= MAX_FILENAME_LEN, "len={}", out_ext.len());
        assert!(!out_ext.starts_with('.'));
    }

    #[test]
    fn filename_from_url_takes_last_segment_decoded() {
        let u = Url::parse("https://x.test/a/b/%E7%9B%AE%E5%BD%95.zip?q=1").unwrap();
        assert_eq!(filename_from_url(&u).unwrap(), "目录.zip");
        let u = Url::parse("https://x.test/").unwrap();
        assert!(filename_from_url(&u).is_none());
    }

    #[test]
    fn download_subdir_accepts_nested_relative() {
        assert_eq!(
            resolve_download_subdir("research/2026-10/media").unwrap(),
            PathBuf::from("research/2026-10/media")
        );
    }

    #[test]
    fn download_subdir_rejects_escape_attempts() {
        assert!(resolve_download_subdir("../x").is_err());
        assert!(resolve_download_subdir("a/../../x").is_err());
        assert!(resolve_download_subdir("..\\x").is_err()); // windows separator too
        assert!(resolve_download_subdir("/abs").is_err());
        assert!(resolve_download_subdir("\\\\srv\\share").is_err());
        assert!(resolve_download_subdir("a\0b").is_err());
        assert!(resolve_download_subdir("C:\\Windows\\System32").is_err());
        assert!(resolve_download_subdir("C:relative").is_err());
    }

    /// Without `DITING_DOWNLOAD_DIR`, downloads default to a dedicated temp
    /// subdirectory (never arbitrary process cwd `.`), and relative env
    /// overrides are lexically absolutized so `DownloadResponse::path` is
    /// always absolute.
    #[test]
    fn download_dir_is_absolute_with_and_without_env() {
        let _g = DOWNLOAD_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::remove_var("DITING_DOWNLOAD_DIR");
        let d = download_dir().unwrap();
        assert!(d.is_absolute());
        assert_eq!(
            d,
            std::path::absolute(std::env::temp_dir().join("diting-downloads")).unwrap()
        );

        std::env::set_var("DITING_DOWNLOAD_DIR", "dl-rel-fixture");
        let d = download_dir().unwrap();
        assert!(d.is_absolute());
        assert!(d.ends_with("dl-rel-fixture"));
        std::fs::remove_dir_all(&d).ok(); // created on demand above
    }

    #[test]
    fn content_disposition_variants_parse() {
        assert_eq!(
            parse_content_disposition("attachment; filename=\"report 2026.pdf\"").as_deref(),
            Some("report 2026.pdf")
        );
        assert_eq!(
            parse_content_disposition("attachment; filename=%E6%8A%A5%E5%91%8A.pdf").as_deref(),
            Some("报告.pdf")
        );
        // RFC 5987 wins over plain filename — including when filename*= comes first.
        assert_eq!(
            parse_content_disposition(
                "attachment; filename=\"fallback.bin\"; filename*=UTF-8''%E7%9B%AE%E5%BD%95.zip"
            )
            .as_deref(),
            Some("目录.zip")
        );
        assert_eq!(
            parse_content_disposition(
                "attachment; filename*=UTF-8''%E6%96%87%E6%A1%A3.pdf; filename=\"fallback.pdf\""
            )
            .as_deref(),
            Some("文档.pdf")
        );
        assert_eq!(parse_content_disposition("inline"), None);
        // Unknown parameter ending in `filename=` must not hijack the real `filename=` token.
        assert_eq!(
            parse_content_disposition("attachment; xfilename=\"evil.exe\"; filename=\"a;b.pdf\"")
                .as_deref(),
            Some("a;b.pdf")
        );
    }

    #[test]
    fn percent_decode_plain_passthrough() {
        assert_eq!(diting::percent_decode_utf8("abc.zip"), "abc.zip");
        assert_eq!(diting::percent_decode_utf8("a%2zb"), "a%2zb"); // invalid hex untouched
        assert_eq!(diting::percent_decode_utf8("a%2Fb"), "a/b"); // valid hex decoded
    }

    // ---- live streaming tests against a local fixture server ----
    // These bind 127.0.0.1, which the SSRF guard rejects unless the
    // private-network escape hatch is set. Serialize the env mutation with
    // diting_net's own lock.

    async fn spawn_fixture(body: Vec<u8>, headers: Vec<(String, String)>) -> (Url, JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                let headers = headers.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                    // Header names may arrive in any case.
                    let wants_range = raw.to_ascii_lowercase().contains("range:");
                    if wants_range {
                        let offset: u64 = raw
                            .to_ascii_lowercase()
                            .lines()
                            .find_map(|l| l.strip_prefix("range: bytes="))
                            .and_then(|v| v.trim_end_matches('-').trim().parse().ok())
                            .unwrap_or(0);
                        let mut head = String::from("HTTP/1.1 206 Partial Content\r\n");
                        for (k, v) in &headers {
                            head.push_str(&format!("{k}: {v}\r\n"));
                        }
                        head.push_str(&format!(
                            "Content-Range: bytes {}-{}/{}\r\n",
                            offset,
                            body.len().saturating_sub(1),
                            body.len()
                        ));
                        head.push_str(&format!(
                            "Content-Length: {}\r\n",
                            body.len() - offset as usize
                        ));
                        head.push_str("\r\n");
                        sock.write_all(head.as_bytes()).await.ok();
                        sock.write_all(&body[offset as usize..]).await.ok();
                    } else {
                        let mut head = String::from("HTTP/1.1 200 OK\r\n");
                        for (k, v) in &headers {
                            head.push_str(&format!("{k}: {v}\r\n"));
                        }
                        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
                        head.push_str("\r\n");
                        sock.write_all(head.as_bytes()).await.ok();
                        sock.write_all(&body).await.ok();
                    }
                });
            }
        });
        (
            Url::parse(&format!("http://{addr}/fixture.bin")).unwrap(),
            handle,
        )
    }

    #[allow(clippy::await_holding_lock)] // the env lock must span the wrapped future — that IS the serialization
    async fn with_private_net<F, T>(f: F) -> T
    where
        F: std::future::Future<Output = T>,
    {
        // Poison-immune (see net_env_guard): a bare-build tripwire failure
        // elsewhere must not cascade PoisonError into every download test.
        diting::diting_net::client::set_allow_private_network(true);
        f.await
    }

    /// Same hygiene for the download-dir knob: set under a lock, removed on
    /// drop, so a panicked or interleaved test can't leak its tmp dir into
    /// the next do_download.
    #[allow(dead_code)] // the guard field is never read; holding it is the effect
    struct DownloadDirGuard(std::sync::MutexGuard<'static, ()>);
    impl Drop for DownloadDirGuard {
        fn drop(&mut self) {
            std::env::remove_var("DITING_DOWNLOAD_DIR");
        }
    }
    static DOWNLOAD_DIR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn download_dir_guard(dir: &str) -> DownloadDirGuard {
        let guard = DOWNLOAD_DIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var("DITING_DOWNLOAD_DIR", dir);
        DownloadDirGuard(guard)
    }

    /// Fresh, empty dir per call. Keyed by pid alone it was neither: nothing
    /// ever cleaned up, nextest runs one process per test, and once macOS
    /// recycled a pid the resume test inherited a finished fixture.bin from
    /// some earlier run (678 of these piled up in $TMPDIR).
    fn tempfile_dir(name: &str) -> String {
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "diting-dl-test-{}-{}-{}-{}",
            name,
            std::process::id(),
            nanos,
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.to_string_lossy().into_owned()
    }

    #[tokio::test]
    async fn streams_body_with_correct_sha256() {
        with_private_net(async {
            let payload: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
            let expected = {
                let mut h = Sha256::new();
                h.update(&payload);
                h.finalize()
                    .iter()
                    .map(|b| format!("{:02x}", b))
                    .collect::<String>()
            };
            let (url, _srv) = spawn_fixture(payload, vec![]).await;
            let tmp = tempfile_dir("sha");
            let _dd = download_dir_guard(&tmp);

            let resp = do_download(DownloadRequest {
                url: url.to_string(),
                filename: None,
                resume: false,
                use_proxy: false,
                cookies: vec![],
                dir: None,
            })
            .await
            .unwrap();

            assert_eq!(resp.sha256, expected);
            assert_eq!(resp.size_bytes, 100_000);
            assert_eq!(resp.filename, "fixture.bin");
            assert!(Path::new(&resp.path).exists());
            assert!(!resp.path.ends_with(".part"));
        })
        .await;
    }

    #[tokio::test]
    async fn resumes_partial_via_range() {
        with_private_net(async {
            let payload: Vec<u8> = (0..50_000u32).map(|i| (i % 249) as u8).collect();
            let (url, _srv) = spawn_fixture(payload.clone(), vec![]).await;
            let tmp = tempfile_dir("resume");
            let _dd = download_dir_guard(&tmp);
            let part = PathBuf::from(&tmp).join("fixture.bin.part");
            std::fs::write(&part, &payload[..10_000]).unwrap();

            let resp = do_download(DownloadRequest {
                url: url.to_string(),
                filename: None,
                resume: true,
                use_proxy: false,
                cookies: vec![],
                dir: None,
            })
            .await
            .unwrap();

            assert!(resp.resumed);
            assert_eq!(resp.size_bytes, 40_000); // only the appended portion
            let on_disk = std::fs::read(PathBuf::from(&tmp).join("fixture.bin")).unwrap();
            assert_eq!(on_disk, payload);
        })
        .await;
    }

    /// A finished file of the same name must not set the Range offset: the
    /// bytes get appended to `.part`, so the offset has to be `.part`'s
    /// length. Reading the finished file's length asked for `bytes=50000-`,
    /// got an empty 206 and "resumed" 0 bytes onto a 10k partial.
    #[tokio::test]
    async fn resume_offset_comes_from_part_not_stale_final() {
        with_private_net(async {
            let payload: Vec<u8> = (0..50_000u32).map(|i| (i % 247) as u8).collect();
            let (url, _srv) = spawn_fixture(payload.clone(), vec![]).await;
            let tmp = tempfile_dir("resume-stale");
            let _dd = download_dir_guard(&tmp);
            std::fs::write(PathBuf::from(&tmp).join("fixture.bin"), &payload).unwrap();
            std::fs::write(
                PathBuf::from(&tmp).join("fixture.bin.part"),
                &payload[..10_000],
            )
            .unwrap();

            let resp = do_download(DownloadRequest {
                url: url.to_string(),
                filename: None,
                resume: true,
                use_proxy: false,
                cookies: vec![],
                dir: None,
            })
            .await
            .unwrap();

            assert!(resp.resumed);
            assert_eq!(resp.size_bytes, 40_000);
            let on_disk = std::fs::read(PathBuf::from(&tmp).join("fixture.bin")).unwrap();
            assert_eq!(on_disk, payload);
        })
        .await;
    }

    #[tokio::test]
    async fn honors_content_disposition_filename() {
        with_private_net(async {
            let payload: Vec<u8> = b"hello world".to_vec();
            let (url, _srv) = spawn_fixture(
                payload,
                vec![(
                    "Content-Disposition".into(),
                    "attachment; filename=\"report-2026.pdf\"".into(),
                )],
            )
            .await;
            let tmp = tempfile_dir("cd");
            let _dd = download_dir_guard(&tmp);

            let resp = do_download(DownloadRequest {
                url: url.to_string(),
                filename: None,
                resume: false,
                use_proxy: false,
                cookies: vec![],
                dir: None,
            })
            .await
            .unwrap();

            assert_eq!(resp.filename, "report-2026.pdf");
            assert!(Path::new(&resp.path).ends_with("report-2026.pdf"));
        })
        .await;
    }

    #[tokio::test]
    async fn rejects_non_http_scheme() {
        let err = do_download(DownloadRequest {
            url: "file:///etc/passwd".into(),
            filename: None,
            resume: false,
            use_proxy: false,
            cookies: vec![],
            dir: None,
        })
        .await
        .unwrap_err();
        assert!(err.to_string().contains("unsupported scheme"));
    }

    /// #232: `dir` lands the file in a created-on-demand subdirectory under
    /// the download root — no caller-side rename, no cross-fs move.
    #[tokio::test]
    async fn download_lands_in_requested_subdir() {
        with_private_net(async {
            let (url, _srv) = spawn_fixture(b"asset bytes".to_vec(), vec![]).await;
            let tmp = tempfile_dir("subdir");
            let _dd = download_dir_guard(&tmp);

            let resp = do_download(DownloadRequest {
                url: url.to_string(),
                filename: None,
                resume: false,
                use_proxy: false,
                cookies: vec![],
                dir: Some("research/2026-10/media".into()),
            })
            .await
            .unwrap();

            let expected = PathBuf::from(&tmp).join("research/2026-10/media/fixture.bin");
            assert_eq!(Path::new(&resp.path), expected);
            assert!(expected.exists());
            // Traversal shape rejected outright, root never escapes.
            let err = do_download(DownloadRequest {
                url: url.to_string(),
                filename: None,
                resume: false,
                use_proxy: false,
                cookies: vec![],
                dir: Some("../escape".into()),
            })
            .await
            .unwrap_err();
            assert!(err.to_string().contains("must not contain"));
        })
        .await;
    }

    #[cfg(unix)]
    #[test]
    fn round57_download_rejects_symlink_subdir_escape_and_symlink_targets() {
        let root = PathBuf::from(tempfile_dir("symlink_root"));
        let outside = PathBuf::from(tempfile_dir("symlink_outside"));
        let escape_sub = root.join("escape");
        std::os::unix::fs::symlink(&outside, &escape_sub).unwrap();
        assert!(
            verify_contained_dir(&root, &escape_sub).is_err(),
            "symlink subdir escaping root must be rejected"
        );
        assert!(
            create_contained_subdir(&root, Path::new("escape/nested/created")).is_err(),
            "segment-by-segment subdir creation must reject pre-existing symlink before mkdir"
        );
        assert!(
            !outside.join("nested").exists(),
            "must never create directories outside download root through a symlink"
        );

        let outside_file = outside.join("victim.txt");
        std::fs::write(&outside_file, b"keep").unwrap();
        let symlink_part = root.join("foo.part");
        std::os::unix::fs::symlink(&outside_file, &symlink_part).unwrap();
        assert!(
            reject_symlink_path(&symlink_part).is_err(),
            "symlink .part file must be rejected"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}
