//! Sandboxed local read-only media loader, bounded RGBA8 LRU cache, and
//! path-jail helpers for UI compositor surfaces.
//!
//! Decouples image decoding for `baize-media://`, `diting-media://`, jailed
//! `file://`, and `data:image/*` URLs completely from synchronous V8 execution
//! turns:
//! - Every local media path is canonicalized and verified via component-wise
//!   `starts_with` against the session's canonical `media_roots` / `app_root`,
//!   rejecting `..` traversal, symlink escapes, non-regular files, and files
//!   larger than [`MAX_MEDIA_FILE_BYTES`] (32 MiB).
//! - Optional `?w=&h=&fit=cover|contain|scale-down` query parameters crop and
//!   resize on the background decode worker before inserting into the bounded
//!   thread-safe LRU cache (default 48 MiB RGBA8).
//! - Zero `unsafe` (R3).

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use diting::diting_dom::{DomTree, NodeId};
use diting::diting_js::ops::JsState;
use diting::diting_layout::{DecodedImage, resolve_img_source};
use sha2::{Digest as _, Sha256};
use tokio::sync::{Semaphore, mpsc};

/// Hard cap on a single local media file read from `media_roots` (32 MiB).
pub(crate) const MAX_MEDIA_FILE_BYTES: u64 = 32 * 1024 * 1024;

/// Default decoded RGBA8 memory budget for a session's media LRU cache (48 MiB).
pub(crate) const DEFAULT_MEDIA_LRU_BYTES: usize = 48 * 1024 * 1024;

/// Maximum per-session aggregate RGBA8 bytes retained in `JsState::canvas_images`
/// across predecoded images (48 MiB).
pub(crate) const MAX_SESSION_CANVAS_IMAGE_BYTES: usize = 48 * 1024 * 1024;

/// Maximum number of predecoded `<img>` entries retained in `JsState::canvas_images`.
pub(crate) const MAX_SESSION_CANVAS_IMAGE_ENTRIES: usize = 256;

/// Maximum decoded pixel count accepted for a single `data:` or unscaled image
/// (16 MP = 64 MiB ceiling, further clamped by the session's byte budget).
pub(crate) const MAX_DATA_URL_DECODE_PIXELS: u64 = 16 * 1024 * 1024;

/// Maximum target resize side accepted from `?w=` / `?h=` query parameters.
const MAX_RESIZE_DIM: u32 = 4096;

/// Maximum total pixels produced by a single resize/crop operation (16 MP = 64 MiB).
const MAX_RESIZE_PIXELS: u64 = 16 * 1024 * 1024;

/// Maximum concurrent background image decode worker tasks per surface.
const MAX_BG_DECODE_WORKERS: usize = 4;

/// Maximum DOM tree depth inspected while collecting `<img>` elements.
const MAX_DOM_WALK_DEPTH: usize = 256;

/// Fit mode parsed from `?fit=cover|contain|scale-down` on local media URLs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MediaFit {
    Cover,
    Contain,
    ScaleDown,
}

/// Parsed local media request extracted from `baize-media://`,
/// `diting-media://`, or `file://`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalMediaSpec {
    pub path: PathBuf,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fit: MediaFit,
}

/// Cache key for [`MediaLruCache`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MediaCacheKey {
    Local {
        canonical_path: PathBuf,
        mtime_nanos: u128,
        width: Option<u32>,
        height: Option<u32>,
        fit: MediaFit,
    },
    DataUrl {
        sha256: [u8; 32],
    },
}

struct LruEntry {
    image: DecodedImage,
    bytes: usize,
    tick: u64,
}

/// Thread-safe bounded RGBA8 LRU cache (wrapped in `Arc<Mutex<_>>` by
/// [`MediaLoader`]).
pub(crate) struct MediaLruCache {
    entries: HashMap<MediaCacheKey, LruEntry>,
    order: VecDeque<(MediaCacheKey, u64)>,
    total_bytes: usize,
    max_bytes: usize,
    clock: u64,
    #[cfg(test)]
    hits: u64,
    #[cfg(test)]
    misses: u64,
}

impl MediaLruCache {
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            total_bytes: 0,
            max_bytes,
            clock: 0,
            #[cfg(test)]
            hits: 0,
            #[cfg(test)]
            misses: 0,
        }
    }

    pub(crate) fn get(&mut self, key: &MediaCacheKey) -> Option<DecodedImage> {
        let image = if let Some(entry) = self.entries.get_mut(key) {
            self.clock = self.clock.wrapping_add(1);
            entry.tick = self.clock;
            Some((entry.image.clone(), self.clock))
        } else {
            None
        };
        if let Some((img, tick)) = image {
            self.order.push_back((key.clone(), tick));
            #[cfg(test)]
            {
                self.hits = self.hits.saturating_add(1);
            }
            self.compact_order_if_needed();
            Some(img)
        } else {
            #[cfg(test)]
            {
                self.misses = self.misses.saturating_add(1);
            }
            None
        }
    }

    pub(crate) fn insert(&mut self, key: MediaCacheKey, image: DecodedImage) {
        let bytes = image.rgba.len();
        if bytes == 0 || bytes > self.max_bytes {
            return;
        }
        if let Some(prev) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(prev.bytes);
        }
        while self.total_bytes.saturating_add(bytes) > self.max_bytes {
            let Some((old_key, old_tick)) = self.order.pop_front() else {
                self.entries.clear();
                self.total_bytes = 0;
                break;
            };
            let is_live = self
                .entries
                .get(&old_key)
                .is_some_and(|entry| entry.tick == old_tick);
            if is_live && let Some(removed) = self.entries.remove(&old_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
        self.clock = self.clock.wrapping_add(1);
        let tick = self.clock;
        self.order.push_back((key.clone(), tick));
        self.entries.insert(key, LruEntry { image, bytes, tick });
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.compact_order_if_needed();
    }

    fn compact_order_if_needed(&mut self) {
        let limit = self.entries.len().saturating_mul(4).saturating_add(64);
        if self.order.len() <= limit {
            return;
        }
        let entries = &self.entries;
        self.order
            .retain(|(k, tick)| entries.get(k).is_some_and(|entry| entry.tick == *tick));
    }

    #[cfg(test)]
    pub(crate) fn hits(&self) -> u64 {
        self.hits
    }

    #[cfg(test)]
    pub(crate) fn misses(&self) -> u64 {
        self.misses
    }

    #[cfg(test)]
    pub(crate) fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Snapshot of cache and watchdog metrics recorded for test verification.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SessionMediaTestStats {
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cached_entries: usize,
    pub cached_bytes: usize,
    pub canvas_images_bytes: usize,
    pub canvas_images_entries: usize,
    pub watchdog_fired_total: u64,
}

#[cfg(test)]
static TEST_SESSION_MEDIA_STATS: std::sync::LazyLock<
    Mutex<HashMap<String, SessionMediaTestStats>>,
> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
pub(crate) fn record_test_session_stats(session: &str, stats: SessionMediaTestStats) {
    if let Ok(mut map) = TEST_SESSION_MEDIA_STATS.lock() {
        map.insert(session.to_string(), stats);
    }
}

#[cfg(test)]
pub(crate) fn read_test_session_stats(session: &str) -> Option<SessionMediaTestStats> {
    TEST_SESSION_MEDIA_STATS
        .lock()
        .ok()
        .and_then(|map| map.get(session).copied())
}

/// Completion emitted by a background decode task back to the surface loop.
pub(crate) struct DecodedMediaItem {
    key: MediaCacheKey,
    image: Option<DecodedImage>,
}

enum DecodeJob {
    LocalFile {
        canonical_path: PathBuf,
        width: Option<u32>,
        height: Option<u32>,
        fit: MediaFit,
    },
    DataUrl(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BoundNodeState {
    Pending(String),
    Applied(String),
    Evicted(String),
}

/// Per-session coordinator for asynchronous background decoding of local
/// `media_roots` images and `data:image/*` URLs backed by [`MediaLruCache`].
pub(crate) struct MediaLoader {
    allowed_roots: Arc<Vec<PathBuf>>,
    cache: Arc<Mutex<MediaLruCache>>,
    canvas_image_budget_bytes: usize,
    max_single_image_bytes: usize,
    canvas_image_order: VecDeque<NodeId>,
    worker_sem: Arc<Semaphore>,
    ready_tx: mpsc::UnboundedSender<DecodedMediaItem>,
    ready_rx: mpsc::UnboundedReceiver<DecodedMediaItem>,
    bound_nodes: HashMap<u32, BoundNodeState>,
    inflight: HashMap<MediaCacheKey, Vec<(u32, String)>>,
    failed_srcs: HashMap<u32, String>,
}

impl MediaLoader {
    pub(crate) fn new(
        allowed_roots: Vec<PathBuf>,
        max_cache_bytes: usize,
        max_canvas_bytes: usize,
    ) -> Self {
        let cache_cap = max_cache_bytes.min(DEFAULT_MEDIA_LRU_BYTES);
        let canvas_cap = max_canvas_bytes.min(MAX_SESSION_CANVAS_IMAGE_BYTES);
        let single_cap = cache_cap.min(canvas_cap);
        let (ready_tx, ready_rx) = mpsc::unbounded_channel();
        Self {
            allowed_roots: Arc::new(allowed_roots),
            cache: Arc::new(Mutex::new(MediaLruCache::new(cache_cap))),
            canvas_image_budget_bytes: canvas_cap,
            max_single_image_bytes: single_cap,
            canvas_image_order: VecDeque::new(),
            worker_sem: Arc::new(Semaphore::new(MAX_BG_DECODE_WORKERS)),
            ready_tx,
            ready_rx,
            bound_nodes: HashMap::new(),
            inflight: HashMap::new(),
            failed_srcs: HashMap::new(),
        }
    }

    pub(crate) fn has_inflight(&self) -> bool {
        !self.inflight.is_empty()
    }

    /// Clear DOM node bindings on page reload while preserving the warm LRU
    /// decoded-bitmap cache across navigations within the same surface.
    pub(crate) fn reset_dom_bindings(&mut self) {
        self.bound_nodes.clear();
        self.inflight.clear();
        self.failed_srcs.clear();
        self.canvas_image_order.clear();
        while self.ready_rx.try_recv().is_ok() {}
    }

    /// Inspect live DOM `<img>` sources (outside the V8 watchdog), serve LRU
    /// cache hits immediately, and dispatch cache misses onto bounded
    /// background decode workers. Returns `true` if any page bitmap changed
    /// synchronously (cache hit or stale-node prune).
    pub(crate) fn sync_dom_images(&mut self, page: &crate::page::Page, viewport_w: f32) -> bool {
        let Some(dom_imgs) = page
            .inner
            .with_js_state(|st| collect_dom_image_sources(st, viewport_w))
        else {
            return false;
        };
        let current_map: HashMap<u32, String> = dom_imgs.into_iter().collect();

        let mut to_prune = Vec::new();
        self.bound_nodes.retain(|&nid, state| {
            let bound_src = match state {
                BoundNodeState::Pending(s)
                | BoundNodeState::Applied(s)
                | BoundNodeState::Evicted(s) => s,
            };
            let matches = current_map.get(&nid).is_some_and(|cur| cur == bound_src);
            if !matches {
                if matches!(state, BoundNodeState::Applied(_)) {
                    to_prune.push(nid);
                }
                false
            } else {
                true
            }
        });
        self.failed_srcs
            .retain(|nid, prev_src| current_map.get(nid).is_some_and(|cur| cur == prev_src));

        let pruned = if to_prune.is_empty() {
            false
        } else {
            self.canvas_image_order
                .retain(|id| !to_prune.contains(&id.0));
            prune_predecoded_images(page, &to_prune)
        };

        let mut immediate_injects: Vec<(u32, DecodedImage)> = Vec::new();
        for (nid, src) in current_map {
            if !is_managed_media_url(&src) {
                continue;
            }
            if self.bound_nodes.contains_key(&nid) {
                continue;
            }
            if self.failed_srcs.get(&nid).is_some_and(|f| f == &src) {
                continue;
            }

            let Some((key, job)) = self.prepare_decode_job(&src) else {
                self.failed_srcs.insert(nid, src);
                continue;
            };

            if let Some(waiters) = self.inflight.get_mut(&key) {
                self.bound_nodes
                    .insert(nid, BoundNodeState::Pending(src.clone()));
                waiters.push((nid, src));
                continue;
            }

            let cached = self.cache.lock().ok().and_then(|mut guard| guard.get(&key));
            if let Some(decoded) = cached {
                self.bound_nodes.insert(nid, BoundNodeState::Applied(src));
                immediate_injects.push((nid, decoded));
                continue;
            }

            self.bound_nodes
                .insert(nid, BoundNodeState::Pending(src.clone()));
            self.inflight.insert(key.clone(), vec![(nid, src)]);
            self.spawn_decode_task(key, job);
        }

        let injected = if immediate_injects.is_empty() {
            false
        } else {
            self.inject_and_track(page, immediate_injects)
        };
        pruned || injected
    }

    fn inject_and_track(
        &mut self,
        page: &crate::page::Page,
        entries: Vec<(u32, DecodedImage)>,
    ) -> bool {
        let (changed, evicted, refused) = inject_predecoded_images(
            page,
            entries,
            &mut self.canvas_image_order,
            self.canvas_image_budget_bytes,
            MAX_SESSION_CANVAS_IMAGE_ENTRIES,
        );
        for nid in evicted {
            if let Some(BoundNodeState::Applied(src)) = self.bound_nodes.remove(&nid.0) {
                self.bound_nodes.insert(nid.0, BoundNodeState::Evicted(src));
            }
        }
        for nid in refused {
            if let Some(BoundNodeState::Applied(src)) = self.bound_nodes.remove(&nid.0) {
                self.failed_srcs.insert(nid.0, src);
            }
        }
        changed
    }

    /// Await the next completed background decode and coalesce any additional
    /// already-finished items into a single batch so multiple thumbnails
    /// repaint together.
    pub(crate) async fn recv_ready(&mut self) -> Option<Vec<DecodedMediaItem>> {
        let first = self.ready_rx.recv().await?;
        let mut batch = vec![first];
        while let Ok(more) = self.ready_rx.try_recv() {
            batch.push(more);
        }
        Some(batch)
    }

    /// Inject completed background decodes into `page` (skipping any `<img>`
    /// node whose `src` changed or detached while decoding). Returns `true`
    /// when at least one `<img>` bitmap was updated and needs an incremental
    /// repaint.
    pub(crate) fn apply_ready_batch(
        &mut self,
        page: &crate::page::Page,
        viewport_w: f32,
        batch: Vec<DecodedMediaItem>,
    ) -> bool {
        let live_map: HashMap<u32, String> = page
            .inner
            .with_js_state(|st| collect_dom_image_sources(st, viewport_w))
            .unwrap_or_default()
            .into_iter()
            .collect();

        let mut to_inject: Vec<(u32, DecodedImage)> = Vec::new();
        for item in batch {
            let Some(waiters) = self.inflight.remove(&item.key) else {
                continue;
            };
            for (nid, expected_src) in waiters {
                let still_matching = live_map.get(&nid).is_some_and(|cur| cur == &expected_src);
                if !still_matching {
                    continue;
                }
                if let Some(ref img) = item.image {
                    self.bound_nodes
                        .insert(nid, BoundNodeState::Applied(expected_src));
                    to_inject.push((nid, img.clone()));
                } else {
                    self.bound_nodes.remove(&nid);
                    self.failed_srcs.insert(nid, expected_src);
                }
            }
        }
        if to_inject.is_empty() {
            false
        } else {
            self.inject_and_track(page, to_inject)
        }
    }

    #[cfg(test)]
    pub(crate) fn test_stats(
        &self,
        page: &crate::page::Page,
        watchdog_fired_total: u64,
    ) -> SessionMediaTestStats {
        let guard = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (canvas_images_bytes, canvas_images_entries) = page
            .inner
            .with_js_state(|st| {
                let map = st.canvas_images.borrow();
                (map_resident_bytes(&map), map.len())
            })
            .unwrap_or((0, 0));
        SessionMediaTestStats {
            cache_hits: guard.hits(),
            cache_misses: guard.misses(),
            cached_entries: guard.len(),
            cached_bytes: guard.total_bytes(),
            canvas_images_bytes,
            canvas_images_entries,
            watchdog_fired_total,
        }
    }

    fn prepare_decode_job(&self, src: &str) -> Option<(MediaCacheKey, DecodeJob)> {
        if has_scheme_prefix(src, "data:") {
            if let Some((w, h)) = diting::diting_layout::image::decode_data_url_dimensions(src) {
                let pixels = u64::from(w).saturating_mul(u64::from(h));
                let rgba_bytes = pixels.saturating_mul(4);
                if pixels == 0
                    || pixels > MAX_DATA_URL_DECODE_PIXELS
                    || rgba_bytes > self.max_single_image_bytes as u64
                {
                    tracing::warn!(
                        "ui_compositor: rejecting oversized data: image ({w}x{h} = {rgba_bytes} B > cap {} B)",
                        self.max_single_image_bytes
                    );
                    return None;
                }
            }
            let key = data_url_cache_key(src);
            return Some((key, DecodeJob::DataUrl(src.to_string())));
        }
        let spec = parse_local_media_url(src)?;
        match resolve_sandboxed_media_path(&spec, &self.allowed_roots) {
            Ok((canonical_path, mtime_nanos, _len)) => {
                let key = MediaCacheKey::Local {
                    canonical_path: canonical_path.clone(),
                    mtime_nanos,
                    width: spec.width,
                    height: spec.height,
                    fit: spec.fit,
                };
                let job = DecodeJob::LocalFile {
                    canonical_path,
                    width: spec.width,
                    height: spec.height,
                    fit: spec.fit,
                };
                Some((key, job))
            }
            Err(reason) => {
                tracing::warn!("ui_compositor: blocked media URL {src:?}: {reason}");
                None
            }
        }
    }

    fn spawn_decode_task(&self, key: MediaCacheKey, job: DecodeJob) {
        let sem = Arc::clone(&self.worker_sem);
        let cache = Arc::clone(&self.cache);
        let tx = self.ready_tx.clone();
        let max_image_bytes = self.max_single_image_bytes;
        tokio::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return;
            };
            let decoded =
                tokio::task::spawn_blocking(move || decode_job_blocking(job, max_image_bytes))
                    .await
                    .ok()
                    .flatten();
            if let Some(ref img) = decoded
                && let Ok(mut guard) = cache.lock()
            {
                guard.insert(key.clone(), img.clone());
            }
            let _ = tx.send(DecodedMediaItem {
                key,
                image: decoded,
            });
        });
    }
}

/// Compute the content-addressed SHA-256 cache key for a `data:` image URL.
pub(crate) fn data_url_cache_key(data_url: &str) -> MediaCacheKey {
    let digest = Sha256::digest(data_url.as_bytes());
    let mut sha256 = [0u8; 32];
    sha256.copy_from_slice(&digest);
    MediaCacheKey::DataUrl { sha256 }
}

/// Returns `true` when `url` is handled by [`MediaLoader`] (`baize-media://`,
/// `diting-media://`, `file://`, or `data:`).
pub(crate) fn is_managed_media_url(url: &str) -> bool {
    let trimmed = url.trim();
    has_scheme_prefix(trimmed, "baize-media://")
        || has_scheme_prefix(trimmed, "diting-media://")
        || has_scheme_prefix(trimmed, "file://")
        || has_scheme_prefix(trimmed, "data:")
}

fn has_scheme_prefix(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Canonicalize each existing directory listed in `open.media_roots` plus an
/// optional canonical `app_root`, deduplicated in order.
pub(crate) fn canonicalize_media_roots(
    media_roots: &[String],
    app_root: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for raw in media_roots {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        match std::fs::canonicalize(trimmed) {
            Ok(canon) if canon.is_dir() => {
                if !out.contains(&canon) {
                    out.push(canon);
                }
            }
            Ok(canon) => {
                tracing::warn!(
                    "ui_compositor: ignoring non-directory media_root '{}'",
                    canon.display()
                );
            }
            Err(err) => {
                tracing::debug!(
                    "ui_compositor: ignoring unavailable media_root '{trimmed}': {err}"
                );
            }
        }
    }
    if let Some(root) = app_root
        && root.is_dir()
    {
        let root_buf = root.to_path_buf();
        if !out.contains(&root_buf) {
            out.push(root_buf);
        }
    }
    out
}

/// Parse a `baize-media://`, `diting-media://`, or `file://` URL into a local
/// filesystem path plus optional `?w=&h=&fit=` transform hints.
///
/// Rejects arbitrary non-local hosts, NUL bytes, backslashes, relative paths,
/// and raw `..` traversal segments before canonicalization even runs.
pub(crate) fn parse_local_media_url(raw_url: &str) -> Option<LocalMediaSpec> {
    let trimmed = raw_url.trim();
    let rest = if has_scheme_prefix(trimmed, "baize-media://") {
        &trimmed["baize-media://".len()..]
    } else if has_scheme_prefix(trimmed, "diting-media://") {
        &trimmed["diting-media://".len()..]
    } else if has_scheme_prefix(trimmed, "file://") {
        &trimmed["file://".len()..]
    } else {
        return None;
    };

    // Inspect raw path before `url::Url` normalizes `/a/../b`, so explicit
    // `..` traversal attempts are always rejected outright.
    let raw_before_qf = rest.split(['?', '#']).next().unwrap_or("");
    let raw_path_part = if raw_before_qf
        .get(.."localhost/".len())
        .is_some_and(|p| p.eq_ignore_ascii_case("localhost/"))
    {
        &raw_before_qf["localhost".len()..]
    } else {
        raw_before_qf
    };
    let decoded_raw = diting::percent_decode_utf8(raw_path_part);
    if decoded_raw.is_empty()
        || !decoded_raw.starts_with('/')
        || decoded_raw.contains('\0')
        || decoded_raw.contains('\\')
        || decoded_raw.split('/').any(|seg| seg == "..")
    {
        return None;
    }

    let parsed = url::Url::parse(trimmed).ok()?;
    if let Some(host) = parsed.host_str()
        && !host.is_empty()
        && !host.eq_ignore_ascii_case("localhost")
    {
        return None;
    }

    let path_str = diting::percent_decode_utf8(parsed.path());
    if path_str.is_empty()
        || !path_str.starts_with('/')
        || path_str.contains('\0')
        || path_str.contains('\\')
        || path_str.split('/').any(|seg| seg == "..")
    {
        return None;
    }
    let path = PathBuf::from(&path_str);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }

    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut fit = MediaFit::ScaleDown;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "w" => {
                width = v
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| n > 0)
                    .map(|n| n.min(MAX_RESIZE_DIM));
            }
            "h" => {
                height = v
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|&n| n > 0)
                    .map(|n| n.min(MAX_RESIZE_DIM));
            }
            "fit" => {
                let low = v.trim().to_ascii_lowercase();
                fit = match low.as_str() {
                    "cover" => MediaFit::Cover,
                    "contain" => MediaFit::Contain,
                    "scale-down" | "scale_down" => MediaFit::ScaleDown,
                    _ => fit,
                };
            }
            _ => {}
        }
    }

    Some(LocalMediaSpec {
        path,
        width,
        height,
        fit,
    })
}

/// Canonicalize `spec.path` and enforce strict read-only containment inside
/// `allowed_roots`, regular-file type, and the 32 MiB size ceiling.
pub(crate) fn resolve_sandboxed_media_path(
    spec: &LocalMediaSpec,
    allowed_roots: &[PathBuf],
) -> Result<(PathBuf, u128, u64), String> {
    if allowed_roots.is_empty() {
        return Err("no media_roots or app_root configured".to_string());
    }
    if spec
        .path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(format!(
            "path traversal component rejected: {}",
            spec.path.display()
        ));
    }
    let canonical = std::fs::canonicalize(&spec.path).map_err(|e| {
        format!(
            "failed to canonicalize media path '{}': {e}",
            spec.path.display()
        )
    })?;
    if !allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(format!(
            "media path '{}' escapes allowed media_roots",
            canonical.display()
        ));
    }
    let meta = std::fs::metadata(&canonical)
        .map_err(|e| format!("failed to stat media file '{}': {e}", canonical.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!(
            "media path '{}' is not a regular file",
            canonical.display()
        ));
    }
    let len = meta.len();
    if len == 0 {
        return Err(format!("media file '{}' is empty", canonical.display()));
    }
    if len > MAX_MEDIA_FILE_BYTES {
        return Err(format!(
            "media file '{}' ({len} bytes) exceeds {} byte limit",
            canonical.display(),
            MAX_MEDIA_FILE_BYTES
        ));
    }
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Ok((canonical, mtime_nanos, len))
}

/// Decode a `data:` image URL while enforcing both header-level pixel limits
/// (before allocating RGBA memory) and post-decode RGBA byte limits.
pub(crate) fn decode_data_url_within_budget(url: &str, max_bytes: usize) -> Option<DecodedImage> {
    let cap_bytes = max_bytes.min(MAX_SESSION_CANVAS_IMAGE_BYTES);
    if cap_bytes == 0 {
        return None;
    }
    if let Some((w, h)) = diting::diting_layout::image::decode_data_url_dimensions(url) {
        let pixels = u64::from(w).saturating_mul(u64::from(h));
        let rgba_bytes = pixels.saturating_mul(4);
        if pixels == 0 || pixels > MAX_DATA_URL_DECODE_PIXELS || rgba_bytes > cap_bytes as u64 {
            tracing::warn!(
                "ui_compositor: rejecting oversized data: image ({w}x{h} = {rgba_bytes} B > cap {cap_bytes} B)"
            );
            return None;
        }
    }
    let img = diting::diting_layout::image::decode_data_url(url)?;
    let pixels = u64::from(img.width).saturating_mul(u64::from(img.height));
    if pixels == 0
        || pixels > MAX_DATA_URL_DECODE_PIXELS
        || img.rgba.is_empty()
        || img.rgba.len() > cap_bytes
    {
        tracing::warn!(
            "ui_compositor: rejecting oversized decoded data: image ({}x{}, {} B > cap {cap_bytes} B)",
            img.width,
            img.height,
            img.rgba.len()
        );
        return None;
    }
    Some(img)
}

fn decode_job_blocking(job: DecodeJob, max_image_bytes: usize) -> Option<DecodedImage> {
    let cap_bytes = max_image_bytes.min(MAX_SESSION_CANVAS_IMAGE_BYTES);
    if cap_bytes == 0 {
        return None;
    }
    match job {
        DecodeJob::LocalFile {
            canonical_path,
            width,
            height,
            fit,
        } => {
            let file = std::fs::File::open(&canonical_path).ok()?;
            let meta = file.metadata().ok()?;
            if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_MEDIA_FILE_BYTES {
                return None;
            }
            let mut bytes = Vec::with_capacity((meta.len() as usize).min(1024 * 1024));
            let mut bounded = file.take(MAX_MEDIA_FILE_BYTES.saturating_add(1));
            bounded.read_to_end(&mut bytes).ok()?;
            if bytes.is_empty() || (bytes.len() as u64) > MAX_MEDIA_FILE_BYTES {
                return None;
            }
            if let Some((w, h)) = diting::diting_layout::image::decode_image_dimensions(&bytes) {
                let pixels = u64::from(w).saturating_mul(u64::from(h));
                let limit_px = if width.is_some() || height.is_some() {
                    MAX_RESIZE_PIXELS
                } else {
                    MAX_DATA_URL_DECODE_PIXELS.min((cap_bytes / 4) as u64)
                };
                if pixels == 0 || pixels > limit_px {
                    tracing::warn!(
                        "ui_compositor: rejecting oversized local image '{}' ({w}x{h})",
                        canonical_path.display()
                    );
                    return None;
                }
            }
            let decoded = diting::diting_layout::image::decode_bytes(&bytes)?;
            let out = resize_and_crop_rgba(decoded, width, height, fit);
            if out.rgba.is_empty() || out.rgba.len() > cap_bytes {
                return None;
            }
            Some(out)
        }
        DecodeJob::DataUrl(url) => decode_data_url_within_budget(&url, cap_bytes),
    }
}

/// Pure-Rust RGBA8 crop + area-box downscale / bilinear upscale for local
/// media thumbnails (`?w=&h=&fit=cover|contain|scale-down`).
pub(crate) fn resize_and_crop_rgba(
    src: DecodedImage,
    target_w: Option<u32>,
    target_h: Option<u32>,
    fit: MediaFit,
) -> DecodedImage {
    if target_w.is_none() && target_h.is_none() {
        return src;
    }
    let sw = src.width;
    let sh = src.height;
    if sw == 0 || sh == 0 {
        return src;
    }
    let expected = (sw as usize)
        .checked_mul(sh as usize)
        .and_then(|px| px.checked_mul(4))
        .unwrap_or(0);
    if src.rgba.len() != expected {
        return src;
    }

    let (crop_x, crop_y, crop_w, crop_h, out_w, out_h) = match fit {
        MediaFit::Cover => {
            let (tw, th) = match (target_w, target_h) {
                (Some(w), Some(h)) => (w.clamp(1, MAX_RESIZE_DIM), h.clamp(1, MAX_RESIZE_DIM)),
                (Some(w), None) => {
                    let s = w.clamp(1, MAX_RESIZE_DIM);
                    (s, s)
                }
                (None, Some(h)) => {
                    let s = h.clamp(1, MAX_RESIZE_DIM);
                    (s, s)
                }
                (None, None) => return src,
            };
            let lhs = u64::from(sw).saturating_mul(u64::from(th));
            let rhs = u64::from(sh).saturating_mul(u64::from(tw));
            if lhs > rhs {
                let cw =
                    ((f64::from(sh) * f64::from(tw) / f64::from(th)).round() as u32).clamp(1, sw);
                let cx = (sw - cw) / 2;
                (cx, 0, cw, sh, tw, th)
            } else {
                let ch =
                    ((f64::from(sw) * f64::from(th) / f64::from(tw)).round() as u32).clamp(1, sh);
                let cy = (sh - ch) / 2;
                (0, cy, sw, ch, tw, th)
            }
        }
        MediaFit::Contain | MediaFit::ScaleDown => {
            let mut scale = match (target_w, target_h) {
                (Some(tw), Some(th)) => {
                    (f64::from(tw) / f64::from(sw)).min(f64::from(th) / f64::from(sh))
                }
                (Some(tw), None) => f64::from(tw) / f64::from(sw),
                (None, Some(th)) => f64::from(th) / f64::from(sh),
                (None, None) => return src,
            };
            if fit == MediaFit::ScaleDown {
                scale = scale.min(1.0);
            }
            let ow = ((f64::from(sw) * scale).round() as u32).clamp(1, MAX_RESIZE_DIM);
            let oh = ((f64::from(sh) * scale).round() as u32).clamp(1, MAX_RESIZE_DIM);
            (0, 0, sw, sh, ow, oh)
        }
    };

    if crop_x == 0 && crop_y == 0 && crop_w == sw && crop_h == sh && out_w == sw && out_h == sh {
        return src;
    }
    if u64::from(out_w).saturating_mul(u64::from(out_h)) > MAX_RESIZE_PIXELS {
        return src;
    }

    let out_rgba = if crop_w > out_w || crop_h > out_h {
        box_filter_crop_resize(&src.rgba, sw, crop_x, crop_y, crop_w, crop_h, out_w, out_h)
    } else {
        bilinear_crop_resize(&src.rgba, sw, crop_x, crop_y, crop_w, crop_h, out_w, out_h)
    };
    DecodedImage::new(out_w, out_h, out_rgba)
}

#[allow(clippy::too_many_arguments)]
fn box_filter_crop_resize(
    src: &[u8],
    src_w: u32,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
    let sw = src_w as usize;
    let cx = crop_x as usize;
    let cy = crop_y as usize;
    let cw = crop_w as usize;
    let ch = crop_h as usize;
    let ow = out_w as usize;
    let oh = out_h as usize;
    let sx_scale = cw as f64 / ow as f64;
    let sy_scale = ch as f64 / oh as f64;
    let mut out = vec![0u8; ow * oh * 4];

    for oy in 0..oh {
        let fy0 = cy as f64 + oy as f64 * sy_scale;
        let fy1 = cy as f64 + (oy + 1) as f64 * sy_scale;
        let iy0 = (fy0.floor() as usize).clamp(cy, cy + ch - 1);
        let iy1 = (fy1.ceil() as usize).clamp(iy0 + 1, cy + ch);
        for ox in 0..ow {
            let fx0 = cx as f64 + ox as f64 * sx_scale;
            let fx1 = cx as f64 + (ox + 1) as f64 * sx_scale;
            let ix0 = (fx0.floor() as usize).clamp(cx, cx + cw - 1);
            let ix1 = (fx1.ceil() as usize).clamp(ix0 + 1, cx + cw);

            let mut acc = [0.0f64; 4];
            let mut wsum = 0.0f64;
            for sy in iy0..iy1 {
                let wy = ((sy + 1) as f64).min(fy1) - (sy as f64).max(fy0);
                let wy = wy.max(0.0);
                if wy == 0.0 {
                    continue;
                }
                let row_off = sy * sw;
                for sx in ix0..ix1 {
                    let wx = ((sx + 1) as f64).min(fx1) - (sx as f64).max(fx0);
                    let w = wx.max(0.0) * wy;
                    if w == 0.0 {
                        continue;
                    }
                    let si = (row_off + sx) * 4;
                    acc[0] += f64::from(src[si]) * w;
                    acc[1] += f64::from(src[si + 1]) * w;
                    acc[2] += f64::from(src[si + 2]) * w;
                    acc[3] += f64::from(src[si + 3]) * w;
                    wsum += w;
                }
            }
            let di = (oy * ow + ox) * 4;
            if wsum > 0.0 {
                let inv = 1.0 / wsum;
                out[di] = (acc[0] * inv).round().clamp(0.0, 255.0) as u8;
                out[di + 1] = (acc[1] * inv).round().clamp(0.0, 255.0) as u8;
                out[di + 2] = (acc[2] * inv).round().clamp(0.0, 255.0) as u8;
                out[di + 3] = (acc[3] * inv).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn bilinear_crop_resize(
    src: &[u8],
    src_w: u32,
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
    let sw = src_w as usize;
    let cx = crop_x as usize;
    let cy = crop_y as usize;
    let max_x = cx + crop_w as usize - 1;
    let max_y = cy + crop_h as usize - 1;
    let ow = out_w as usize;
    let oh = out_h as usize;
    let sx_scale = crop_w as f64 / ow as f64;
    let sy_scale = crop_h as f64 / oh as f64;
    let mut out = vec![0u8; ow * oh * 4];

    for oy in 0..oh {
        let sy_f = (cy as f64 + (oy as f64 + 0.5) * sy_scale - 0.5).clamp(cy as f64, max_y as f64);
        let y0 = sy_f.floor() as usize;
        let y1 = (y0 + 1).min(max_y);
        let ty = sy_f - y0 as f64;
        for ox in 0..ow {
            let sx_f =
                (cx as f64 + (ox as f64 + 0.5) * sx_scale - 0.5).clamp(cx as f64, max_x as f64);
            let x0 = sx_f.floor() as usize;
            let x1 = (x0 + 1).min(max_x);
            let tx = sx_f - x0 as f64;

            let i00 = (y0 * sw + x0) * 4;
            let i10 = (y0 * sw + x1) * 4;
            let i01 = (y1 * sw + x0) * 4;
            let i11 = (y1 * sw + x1) * 4;

            let w00 = (1.0 - tx) * (1.0 - ty);
            let w10 = tx * (1.0 - ty);
            let w01 = (1.0 - tx) * ty;
            let w11 = tx * ty;
            let di = (oy * ow + ox) * 4;
            for c in 0..4 {
                let v = f64::from(src[i00 + c]) * w00
                    + f64::from(src[i10 + c]) * w10
                    + f64::from(src[i01 + c]) * w01
                    + f64::from(src[i11 + c]) * w11;
                out[di + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn collect_dom_image_sources(st: &JsState, viewport_w: f32) -> Vec<(u32, String)> {
    let Some(dom) = st.dom.as_ref() else {
        return Vec::new();
    };
    let doc_url = st.document.url();
    let mut out = Vec::new();
    walk_img_sources(dom, dom.document(), viewport_w, doc_url.as_str(), &mut out);
    out
}

fn walk_img_sources(
    dom: &DomTree,
    root: NodeId,
    viewport_w: f32,
    doc_url: &str,
    out: &mut Vec<(u32, String)>,
) {
    let mut stack: Vec<(NodeId, usize)> = vec![(root, 0)];
    while let Some((nid, depth)) = stack.pop() {
        if depth >= MAX_DOM_WALK_DEPTH {
            continue;
        }
        let info = dom.with_node(nid, |n| {
            let is_img = n.as_element().is_some_and(|e| {
                e.local.as_str() == "img"
                    || (e.local.as_str() == "input"
                        && n.get_attribute("type")
                            .is_some_and(|t| t.trim().eq_ignore_ascii_case("image")))
            });
            (is_img, n.first_child)
        });
        let Some((is_img, first_child)) = info else {
            continue;
        };
        if is_img
            && let Some(src) = resolve_img_source(dom, nid, viewport_w, Some(doc_url))
            && !src.is_empty()
        {
            out.push((nid.0, src));
        }
        if let Some(sr) = dom.shadow_root(nid) {
            stack.push((sr, depth + 1));
        }
        let mut child = first_child;
        let mut children = Vec::new();
        while let Some(cid) = child {
            children.push(cid);
            child = dom.with_node(cid, |n| n.next_sibling).flatten();
        }
        for cid in children.into_iter().rev() {
            stack.push((cid, depth + 1));
        }
    }
}

/// Compute unique resident RGBA8 bytes currently stored in a `canvas_images`
/// map (deduplicating shared `Arc<Vec<u8>>` pixel buffers).
pub(crate) fn map_resident_bytes(map: &HashMap<NodeId, DecodedImage>) -> usize {
    let mut seen: HashSet<*const Vec<u8>> = HashSet::with_capacity(map.len());
    let mut total = 0usize;
    for img in map.values() {
        let len = img.rgba.len();
        if len == 0 {
            continue;
        }
        if seen.insert(Arc::as_ptr(&img.rgba)) {
            total = total.saturating_add(len);
        }
    }
    total
}

/// Unique resident RGBA8 pixel bytes currently held in `JsState::canvas_images`
/// for `page` (used by `SurfaceSession::check_oom()`).
pub(crate) fn canvas_images_resident_bytes(page: &crate::page::Page) -> usize {
    page.inner
        .with_js_state(|st| map_resident_bytes(&st.canvas_images.borrow()))
        .unwrap_or(0)
}

fn projected_bytes_with(
    map: &HashMap<NodeId, DecodedImage>,
    replacing: NodeId,
    incoming: &DecodedImage,
) -> usize {
    let mut seen: HashSet<*const Vec<u8>> = HashSet::with_capacity(map.len() + 1);
    let mut total = 0usize;
    for (&k, v) in map {
        if k == replacing {
            continue;
        }
        let len = v.rgba.len();
        if len > 0 && seen.insert(Arc::as_ptr(&v.rgba)) {
            total = total.saturating_add(len);
        }
    }
    let inc_len = incoming.rgba.len();
    if inc_len > 0 && seen.insert(Arc::as_ptr(&incoming.rgba)) {
        total = total.saturating_add(inc_len);
    }
    total
}

/// Insert predecoded images into `map` while strictly enforcing `max_bytes` and
/// `max_entries`, evicting oldest `MediaLoader`-managed entries in FIFO/LRU
/// `order` first and refusing entries that still cannot fit.
pub(crate) fn insert_canvas_images_bounded(
    map: &mut HashMap<NodeId, DecodedImage>,
    order: &mut VecDeque<NodeId>,
    entries: Vec<(NodeId, DecodedImage)>,
    max_bytes: usize,
    max_entries: usize,
) -> (bool, Vec<NodeId>, Vec<NodeId>) {
    order.retain(|id| map.contains_key(id));
    let mut changed = false;
    let mut evicted = Vec::new();
    let mut refused = Vec::new();

    for (nid, img) in entries {
        if img.rgba.len() > max_bytes || max_entries == 0 {
            refused.push(nid);
            continue;
        }
        if map
            .get(&nid)
            .is_some_and(|prev| prev.content_id() == img.content_id())
        {
            if let Some(pos) = order.iter().position(|&id| id == nid) {
                order.remove(pos);
            }
            order.push_back(nid);
            continue;
        }
        if let Some(pos) = order.iter().position(|&id| id == nid) {
            order.remove(pos);
        }

        loop {
            let proj_entries = if map.contains_key(&nid) {
                map.len()
            } else {
                map.len().saturating_add(1)
            };
            let proj_bytes = projected_bytes_with(map, nid, &img);
            if proj_entries <= max_entries && proj_bytes <= max_bytes {
                break;
            }
            let Some(old_nid) = order.pop_front() else {
                break;
            };
            if old_nid != nid && map.remove(&old_nid).is_some() {
                evicted.push(old_nid);
                changed = true;
            }
        }

        let proj_entries = if map.contains_key(&nid) {
            map.len()
        } else {
            map.len().saturating_add(1)
        };
        let proj_bytes = projected_bytes_with(map, nid, &img);
        if proj_entries <= max_entries && proj_bytes <= max_bytes {
            map.insert(nid, img);
            order.push_back(nid);
            changed = true;
        } else {
            refused.push(nid);
        }
    }
    (changed, evicted, refused)
}

fn inject_predecoded_images(
    page: &crate::page::Page,
    entries: Vec<(u32, DecodedImage)>,
    order: &mut VecDeque<NodeId>,
    max_bytes: usize,
    max_entries: usize,
) -> (bool, Vec<NodeId>, Vec<NodeId>) {
    page.inner
        .with_js_state(|st| {
            let live_entries: Vec<(NodeId, DecodedImage)> = entries
                .into_iter()
                .filter_map(|(raw_nid, img)| {
                    let nid = NodeId::new(raw_nid);
                    let live = st
                        .dom
                        .as_ref()
                        .is_none_or(|dom| dom.with_node(nid, |_| ()).is_some());
                    live.then_some((nid, img))
                })
                .collect();
            let (changed, evicted, refused) = {
                let mut map = st.canvas_images.borrow_mut();
                insert_canvas_images_bounded(&mut map, order, live_entries, max_bytes, max_entries)
            };
            if changed {
                st.release_layout_run_quiet();
                st.layout_rev.set(st.layout_rev.get().wrapping_add(1));
            }
            (changed, evicted, refused)
        })
        .unwrap_or((false, Vec::new(), Vec::new()))
}

fn prune_predecoded_images(page: &crate::page::Page, nids: &[u32]) -> bool {
    page.inner
        .with_js_state(|st| {
            let mut removed = false;
            {
                let mut map = st.canvas_images.borrow_mut();
                for &raw_nid in nids {
                    if map.remove(&NodeId::new(raw_nid)).is_some() {
                        removed = true;
                    }
                }
            }
            if removed {
                st.release_layout_run_quiet();
                st.layout_rev.set(st.layout_rev.get().wrapping_add(1));
            }
            removed
        })
        .unwrap_or(false)
}

/// Resolve an `open.entry` value and optional `app_root` into `(url_string,
/// optional_canonical_app_root)`, enforcing strict path-jail containment when
/// `sandbox == true` or when an explicit `app_root` is provided.
pub(crate) fn resolve_entry_and_root(
    entry: &str,
    app_root: Option<&str>,
    sandbox: bool,
) -> Result<(String, Option<PathBuf>), (&'static str, String)> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return Err(("load_error", "open.entry must not be empty".to_string()));
    }

    if trimmed.starts_with("data:") {
        let parsed = url::Url::parse(trimmed)
            .map_err(|e| ("load_error", format!("invalid data: URL: {e}")))?;
        let canon_root = if let Some(root_str) = app_root.map(str::trim).filter(|s| !s.is_empty()) {
            let canon = std::fs::canonicalize(root_str)
                .map_err(|e| ("load_error", format!("invalid app_root '{root_str}': {e}")))?;
            if !canon.is_dir() {
                return Err((
                    "load_error",
                    format!("app_root is not a directory: {}", canon.display()),
                ));
            }
            Some(canon)
        } else {
            None
        };
        return Ok((parsed.to_string(), canon_root));
    }

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        if sandbox {
            return Err((
                "sandbox",
                format!("network entry URL blocked in sandbox mode: {trimmed}"),
            ));
        }
        let parsed = url::Url::parse(trimmed)
            .map_err(|e| ("load_error", format!("invalid entry URL: {e}")))?;
        return Ok((parsed.to_string(), None));
    }

    let entry_path = if trimmed.starts_with("file://") {
        let parsed = url::Url::parse(trimmed)
            .map_err(|e| ("load_error", format!("invalid file:// entry URL: {e}")))?;
        parsed.to_file_path().map_err(|_| {
            (
                "load_error",
                format!("unresolvable file:// entry: {trimmed}"),
            )
        })?
    } else {
        PathBuf::from(trimmed)
    };

    let raw_root = match app_root.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => PathBuf::from(r),
        None => entry_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .ok_or_else(|| {
                (
                    "load_error",
                    format!(
                        "entry path has no parent directory: {}",
                        entry_path.display()
                    ),
                )
            })?,
    };

    let canon_root = std::fs::canonicalize(&raw_root).map_err(|e| {
        (
            "load_error",
            format!("app_root '{}' cannot be resolved: {e}", raw_root.display()),
        )
    })?;
    if !canon_root.is_dir() {
        return Err((
            "load_error",
            format!("app_root is not a directory: {}", canon_root.display()),
        ));
    }

    let canon_entry = match std::fs::canonicalize(&entry_path) {
        Ok(p) => p,
        Err(err) => {
            if lexical_escapes_root(&entry_path, &canon_root) {
                return Err((
                    "sandbox",
                    format!(
                        "entry '{}' escapes app_root '{}'",
                        entry_path.display(),
                        canon_root.display()
                    ),
                ));
            }
            return Err((
                "load_error",
                format!("entry '{}' cannot be opened: {err}", entry_path.display()),
            ));
        }
    };

    if (sandbox || app_root.is_some()) && !canon_entry.starts_with(&canon_root) {
        return Err((
            "sandbox",
            format!(
                "entry '{}' escapes app_root '{}'",
                canon_entry.display(),
                canon_root.display()
            ),
        ));
    }

    if !canon_entry.is_file() {
        return Err((
            "load_error",
            format!("entry is not a regular file: {}", canon_entry.display()),
        ));
    }

    let url = url::Url::from_file_path(&canon_entry).map_err(|_| {
        (
            "load_error",
            format!(
                "failed to build file:// URL for '{}'",
                canon_entry.display()
            ),
        )
    })?;
    Ok((url.to_string(), Some(canon_root)))
}

fn lexical_escapes_root(entry: &Path, canon_root: &Path) -> bool {
    let mut stack: Vec<std::ffi::OsString> = Vec::new();
    let has_parent_dir = entry
        .components()
        .any(|c| matches!(c, Component::ParentDir));
    if !has_parent_dir {
        return false;
    }
    let abs = if entry.is_absolute() {
        entry.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(entry)
    } else {
        return true;
    };
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => stack.push(p.as_os_str().to_os_string()),
            Component::RootDir => stack.push(std::ffi::OsString::from("/")),
            Component::CurDir => {}
            Component::ParentDir => {
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            Component::Normal(seg) => stack.push(seg.to_os_string()),
        }
    }
    let mut normalized = PathBuf::new();
    for seg in stack {
        normalized.push(seg);
    }
    !normalized.starts_with(canon_root)
}
