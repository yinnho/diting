//! data: URL PNG decoding (render claim batch 5b).
//!
//! The first real pixels behind an `<img>`: a self-contained, no-network
//! data source whose bytes any snapshot of the engine can share.
//!
//! `decode_data_url_png` accepts `data:image/png[;base64],<payload>` only:
//! base64 is the one encoding real pages use for inline images, and the
//! unencoded (percent-encoded) form adds a decoder for zero real coverage.
//! Non-PNG media and network URLs return `None` — the img keeps its batch-5a
//! placeholder.
//!
//! Batch 6c adds [`ImageCache`]: decoded images keyed by their `src`, so a
//! layout re-run (or N imgs sharing one data: URL) decodes once, plus an
//! injected byte table for `http(s)` sources — the caller (the screenshot
//! prefetch path, over diting_net) fetches the bodies; the cache only ever
//! sees bytes. Batch 6d adds [`decode_jpeg`] and magic-byte dispatch in
//! [`decode_bytes`] (JPEG is the dominant photo format on real pages).
//! Issue #112 adds [`ImageCache::prefetch`]: the page's
//! unique srcs decode across scoped worker threads before the serial
//! layout walk, which then only clones cached `Arc`s.
//!
//! Since #42 ④ the codecs are driven directly (no `image` crate): PNG
//! through the vendored `diting_png`, JPEG through zune-jpeg, WebP through
//! image-webp, GIF through `gif`. Each decode leg reproduces the
//! normalization `image` 0.25.10 applied when it wrapped the same codecs
//! (colorspace selection, first-frame GIF composition, RGB→RGBA
//! promotion), so decoded pixels are unchanged from the intake baseline.

pub use diting_imgcodec::{
    MAX_DECODED_PIXELS, decode_data_url_dimensions, decode_image_dimensions, encode_jpeg_rgb,
    encode_png_rgba, encode_png_rgba_fastest,
};
use diting_imgcodec::{MAX_JPEG_SIDE, dims_within_budget};

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};

#[cfg(test)]
use base64::Engine as _;

static NEXT_IMAGE_CONTENT_ID: AtomicU64 = AtomicU64::new(1);

/// One decoded raster image: RGBA8, row-major, `width × height`.
#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Straight-alpha RGBA8, `width * height * 4` bytes (empty for
    /// `dimensions_only` placeholders and GPU-resident `<canvas>` images).
    pub rgba: Arc<Vec<u8>>,
    /// Monotonic ABA-safe content identity (`>= 1` for live pixel or GPU-backed
    /// images, `0` for `dimensions_only` placeholders). Preserved across `Clone`.
    content_id: u64,
    /// Non-zero handle when the authoritative pixels live in a GPU-resident
    /// `diting_gpu` Canvas 2D VRAM texture (zero CPU pixel copy on animation
    /// frames). `0` for normal CPU-backed images.
    gpu_canvas_id: u64,
}

impl DecodedImage {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        let content_id = NEXT_IMAGE_CONTENT_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            width,
            height,
            rgba: Arc::new(rgba),
            content_id,
            gpu_canvas_id: 0,
        }
    }

    /// Lightweight GPU-resident `<canvas>` image descriptor carrying zero CPU
    /// pixel bytes; `diting_gpu` samples the VRAM texture directly by ID.
    pub fn new_gpu_canvas(width: u32, height: u32, gpu_canvas_id: u64) -> Self {
        static EMPTY_GPU_RGBA: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
        let content_id = NEXT_IMAGE_CONTENT_ID.fetch_add(1, Ordering::Relaxed);
        Self {
            width,
            height,
            rgba: Arc::clone(EMPTY_GPU_RGBA.get_or_init(|| Arc::new(Vec::new()))),
            content_id,
            gpu_canvas_id,
        }
    }

    /// Lightweight dimensions-only placeholder for `GeometryOnly` layout solves
    /// (zero RGBA8 buffer allocation — shares a single empty `Arc<Vec<u8>>`).
    pub fn dimensions_only(width: u32, height: u32) -> Self {
        static EMPTY_RGBA: OnceLock<Arc<Vec<u8>>> = OnceLock::new();
        Self {
            width,
            height,
            rgba: Arc::clone(EMPTY_RGBA.get_or_init(|| Arc::new(Vec::new()))),
            content_id: 0,
            gpu_canvas_id: 0,
        }
    }

    /// ABA-safe monotonic content identity (`>= 1` for decoded or GPU-backed
    /// images, `0` for `dimensions_only` placeholders). Preserved on `Clone`.
    #[inline]
    pub fn content_id(&self) -> u64 {
        self.content_id
    }

    /// Returns `Some(id)` when the image's authoritative pixels live in a
    /// GPU-resident Canvas 2D VRAM texture.
    #[inline]
    pub fn gpu_canvas_id(&self) -> Option<u64> {
        (self.gpu_canvas_id != 0).then_some(self.gpu_canvas_id)
    }

    /// True when this image holds decoded RGBA8 pixel data or a live GPU-backed
    /// canvas texture (false for header-only `GeometryOnly` entries).
    #[inline]
    pub fn has_pixels(&self) -> bool {
        !self.rgba.is_empty() || self.gpu_canvas_id != 0
    }

    /// Bump a GPU-resident `<canvas>` descriptor in place with zero heap
    /// allocation when dimensions and `gpu_canvas_id` match.
    pub fn try_bump_gpu_canvas(&mut self, width: u32, height: u32, gpu_canvas_id: u64) -> bool {
        if self.width != width
            || self.height != height
            || self.gpu_canvas_id != gpu_canvas_id
            || gpu_canvas_id == 0
        {
            return false;
        }
        self.content_id = NEXT_IMAGE_CONTENT_ID.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Overwrite pixel bytes in place when `self.rgba` is uniquely owned and the
    /// dimensions match, allocating a fresh monotonic `content_id`. Returns `true`
    /// when updated in place (zero heap allocation / zero musl `mmap`), `false` if
    /// shared or differently sized.
    pub fn try_update_in_place(&mut self, width: u32, height: u32, rgba: &[u8]) -> bool {
        if self.gpu_canvas_id != 0
            || self.width != width
            || self.height != height
            || rgba.len() != self.rgba.len()
        {
            return false;
        }
        let Some(dst) = Arc::get_mut(&mut self.rgba) else {
            return false;
        };
        dst.copy_from_slice(rgba);
        self.content_id = NEXT_IMAGE_CONTENT_ID.fetch_add(1, Ordering::Relaxed);
        true
    }
}

/// Cap on header-only `(width, height)` entries retained across layouts.
const MAX_PERSISTENT_DIMS_ENTRIES: usize = 2048;
/// Cap on decoded RGBA8 image entries retained across layouts.
const MAX_PERSISTENT_RGBA_ENTRIES: usize = 512;
/// Total decoded RGBA8 pixel byte cap across layouts (32 MiB).
const MAX_PERSISTENT_RGBA_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone)]
enum SourceStamp {
    DataUrl,
    Network(Weak<Vec<u8>>),
}

impl SourceStamp {
    #[inline]
    fn matches(&self, net_arc: Option<&Arc<Vec<u8>>>) -> bool {
        match (self, net_arc) {
            (Self::DataUrl, None) => true,
            (Self::Network(weak), Some(arc)) => {
                weak.strong_count() > 0 && std::ptr::eq(weak.as_ptr(), Arc::as_ptr(arc))
            }
            _ => false,
        }
    }
}

struct CachedDimsEntry {
    stamp: SourceStamp,
    dims: Option<(u32, u32)>,
}

struct CachedRgbaEntry {
    stamp: SourceStamp,
    image: Arc<DecodedImage>,
    bytes: usize,
}

/// Persistent image decode cache owned by a realm (`JsState`) across repeated
/// layout solves on the same page.
///
/// Separates cheap header-only dimension reads (`dims`, used by `GeometryOnly`
/// layouts with zero RGBA8 allocation) from full RGBA8 pixel decodes (`rgba`,
/// bounded to 32 MiB with FIFO eviction, used by paint/screenshot passes).
/// Network entries stamp the exact `Arc<Vec<u8>>` allocation via `Weak` so
/// replaced or newly fetched bytes invalidate automatically.
#[derive(Default)]
pub struct PersistentImageCache {
    dims: RefCell<HashMap<String, CachedDimsEntry>>,
    dims_order: RefCell<VecDeque<String>>,
    rgba: RefCell<HashMap<String, CachedRgbaEntry>>,
    rgba_order: RefCell<VecDeque<String>>,
    rgba_bytes: Cell<usize>,
    #[cfg(test)]
    dims_decode_count: Cell<u64>,
    #[cfg(test)]
    rgba_decode_count: Cell<u64>,
}

impl PersistentImageCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop cached RGBA8 pixel buffers while preserving lightweight `(width, height)`
    /// dimension entries (called by Tier 1 `release_layout_run_quiet` so geometry-only
    /// layout timers stay warm without retaining up to 32 MiB of decoded pixels).
    pub fn clear_rgba(&self) {
        {
            let mut r = self.rgba.borrow_mut();
            r.clear();
            r.shrink_to_fit();
        }
        {
            let mut o = self.rgba_order.borrow_mut();
            o.clear();
            o.shrink_to_fit();
        }
        self.rgba_bytes.set(0);
    }

    /// Clear all cached dimensions and RGBA8 pixel buffers (called on
    /// navigation reset / Tier 2 `release_layout_quiet`).
    pub fn clear(&self) {
        {
            let mut d = self.dims.borrow_mut();
            d.clear();
            d.shrink_to_fit();
        }
        {
            let mut o = self.dims_order.borrow_mut();
            o.clear();
            o.shrink_to_fit();
        }
        self.clear_rgba();
    }

    pub fn is_empty(&self) -> bool {
        self.dims.borrow().is_empty() && self.rgba.borrow().is_empty()
    }

    pub fn has_rgba(&self) -> bool {
        !self.rgba.borrow().is_empty()
    }

    pub fn rgba_cached_bytes(&self) -> usize {
        self.rgba_bytes.get()
    }

    #[cfg(test)]
    pub(crate) fn dims_decode_count(&self) -> u64 {
        self.dims_decode_count.get()
    }

    #[cfg(test)]
    pub(crate) fn rgba_decode_count(&self) -> u64 {
        self.rgba_decode_count.get()
    }

    fn lookup_source<'b>(
        src: &str,
        network_bytes: Option<&'b HashMap<String, Arc<Vec<u8>>>>,
    ) -> Option<Option<&'b Arc<Vec<u8>>>> {
        if src.starts_with("data:") {
            Some(None)
        } else if src.starts_with("http://")
            || src.starts_with("https://")
            || src.starts_with("file://")
        {
            let arc = network_bytes?.get(src)?;
            Some(Some(arc))
        } else {
            None
        }
    }

    fn insert_dims(&self, src: &str, stamp: SourceStamp, dims: Option<(u32, u32)>) {
        let mut map = self.dims.borrow_mut();
        let mut order = self.dims_order.borrow_mut();
        if let Some(existing) = map.get_mut(src) {
            existing.stamp = stamp;
            existing.dims = dims;
            return;
        }
        while map.len() >= MAX_PERSISTENT_DIMS_ENTRIES {
            let Some(oldest) = order.pop_front() else {
                break;
            };
            map.remove(&oldest);
        }
        order.push_back(src.to_string());
        map.insert(src.to_string(), CachedDimsEntry { stamp, dims });
    }

    fn insert_rgba(&self, src: &str, stamp: SourceStamp, image: Arc<DecodedImage>) {
        let img_bytes = image.rgba.len();
        if img_bytes > MAX_PERSISTENT_RGBA_BYTES {
            return;
        }
        let mut map = self.rgba.borrow_mut();
        let mut order = self.rgba_order.borrow_mut();
        if let Some(prev) = map.remove(src) {
            self.rgba_bytes
                .set(self.rgba_bytes.get().saturating_sub(prev.bytes));
            if let Some(pos) = order.iter().position(|k| k == src) {
                order.remove(pos);
            }
        }
        while map.len() >= MAX_PERSISTENT_RGBA_ENTRIES
            || self.rgba_bytes.get().saturating_add(img_bytes) > MAX_PERSISTENT_RGBA_BYTES
        {
            let Some(oldest) = order.pop_front() else {
                break;
            };
            if let Some(removed) = map.remove(&oldest) {
                self.rgba_bytes
                    .set(self.rgba_bytes.get().saturating_sub(removed.bytes));
            }
        }
        self.rgba_bytes
            .set(self.rgba_bytes.get().saturating_add(img_bytes));
        order.push_back(src.to_string());
        map.insert(
            src.to_string(),
            CachedRgbaEntry {
                stamp,
                image,
                bytes: img_bytes,
            },
        );
    }

    /// Resolve `(width, height)` for `src` without allocating or decoding RGBA8
    /// pixel buffers. Reuses cached RGBA8 or dimension entries on repeat layouts.
    pub fn resolve_dimensions(
        &self,
        src: &str,
        network_bytes: Option<&HashMap<String, Arc<Vec<u8>>>>,
    ) -> Option<(u32, u32)> {
        let net_arc = Self::lookup_source(src, network_bytes)?;
        // Check intrinsic `dims` BEFORE `rgba` so downscaled raster buffers
        // (e.g. >8MP SVG capped to 32 MiB) never shadow intrinsic dimensions.
        if let Some(hit) = self
            .dims
            .borrow()
            .get(src)
            .filter(|e| e.stamp.matches(net_arc))
            .map(|e| e.dims)
        {
            return hit;
        }
        if let Some(hit) = self
            .rgba
            .borrow()
            .get(src)
            .filter(|e| e.stamp.matches(net_arc))
            .map(|e| (e.image.width, e.image.height))
        {
            return Some(hit);
        }
        #[cfg(test)]
        self.dims_decode_count
            .set(self.dims_decode_count.get().saturating_add(1));
        let dims = match net_arc {
            None => decode_data_url_dimensions(src),
            Some(bytes) => decode_image_dimensions(bytes),
        };
        let stamp = match net_arc {
            None => SourceStamp::DataUrl,
            Some(arc) => SourceStamp::Network(Arc::downgrade(arc)),
        };
        self.insert_dims(src, stamp, dims);
        dims
    }

    /// Resolve full RGBA8 pixels for `src`, reusing any cached entry whose
    /// source bytes match.
    pub fn resolve_rgba(
        &self,
        src: &str,
        network_bytes: Option<&HashMap<String, Arc<Vec<u8>>>>,
    ) -> Option<Arc<DecodedImage>> {
        let net_arc = Self::lookup_source(src, network_bytes)?;
        if let Some(hit) = self
            .rgba
            .borrow()
            .get(src)
            .filter(|e| e.stamp.matches(net_arc))
            .map(|e| Arc::clone(&e.image))
        {
            return Some(hit);
        }
        #[cfg(test)]
        self.rgba_decode_count
            .set(self.rgba_decode_count.get().saturating_add(1));
        let decoded = match net_arc {
            None => decode_data_url(src),
            Some(bytes) => decode_bytes(bytes),
        }?;
        let arc = Arc::new(decoded);
        let stamp = match net_arc {
            None => SourceStamp::DataUrl,
            Some(a) => SourceStamp::Network(Arc::downgrade(a)),
        };
        let has_intrinsic_dims = self
            .dims
            .borrow()
            .get(src)
            .is_some_and(|e| e.stamp.matches(net_arc) && e.dims.is_some());
        if !has_intrinsic_dims {
            let intrinsic = match net_arc {
                None => decode_data_url_dimensions(src),
                Some(bytes) => decode_image_dimensions(bytes),
            }
            .unwrap_or((arc.width, arc.height));
            self.insert_dims(src, stamp.clone(), Some(intrinsic));
        }
        self.insert_rgba(src, stamp, Arc::clone(&arc));
        Some(arc)
    }

    /// Parallel-decode all unique `srcs` not yet present in the RGBA8 cache.
    pub fn prefetch_rgba(
        &self,
        srcs: &[String],
        network_bytes: Option<&HashMap<String, Arc<Vec<u8>>>>,
    ) {
        let mut seen = HashSet::new();
        let todo: Vec<&String> = {
            let rgba_map = self.rgba.borrow();
            srcs.iter()
                .filter(|s| {
                    if !seen.insert(s.as_str()) {
                        return false;
                    }
                    let Some(net_arc) = Self::lookup_source(s, network_bytes) else {
                        return false;
                    };
                    !rgba_map
                        .get(s.as_str())
                        .is_some_and(|e| e.stamp.matches(net_arc))
                })
                .collect()
        };
        if todo.is_empty() {
            return;
        }
        #[cfg(test)]
        self.rgba_decode_count.set(
            self.rgba_decode_count
                .get()
                .saturating_add(todo.len() as u64),
        );
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8)
            .min(todo.len());
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..threads)
                .map(|t| {
                    let chunk: Vec<String> = todo
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| i % threads == t)
                        .map(|(_, s)| (*s).clone())
                        .collect();
                    scope.spawn(move || {
                        chunk
                            .into_iter()
                            .filter_map(|src| {
                                decode_src_uncached(&src, network_bytes).map(|d| (src, d))
                            })
                            .collect::<Vec<(String, DecodedImage)>>()
                    })
                })
                .collect();
            for handle in handles {
                if let Ok(rows) = handle.join() {
                    for (src, decoded) in rows {
                        let net_arc = match Self::lookup_source(&src, network_bytes) {
                            Some(n) => n,
                            None => continue,
                        };
                        let stamp = match net_arc {
                            Some(a) => SourceStamp::Network(Arc::downgrade(a)),
                            None => SourceStamp::DataUrl,
                        };
                        let arc = Arc::new(decoded);
                        let has_intrinsic_dims = self
                            .dims
                            .borrow()
                            .get(&src)
                            .is_some_and(|e| e.stamp.matches(net_arc) && e.dims.is_some());
                        if !has_intrinsic_dims {
                            let intrinsic = match net_arc {
                                None => decode_data_url_dimensions(&src),
                                Some(bytes) => decode_image_dimensions(bytes),
                            }
                            .unwrap_or((arc.width, arc.height));
                            self.insert_dims(&src, stamp.clone(), Some(intrinsic));
                        }
                        self.insert_rgba(&src, stamp, arc);
                    }
                }
            }
        });
    }
}

/// Decoded-image store shared across layouts (batch 6c). `resolve(src)`
/// handles the two source forms the pipeline knows:
///
/// - `data:image/png;base64,…` — decoded on first sight, then cached.
/// - `http(s)://…` — looked up in the injected byte table (populated by
///   the caller's fetch pass) and decoded + cached. A miss stays a
///   miss (the img keeps its 5a placeholder); nothing here touches the
///   network.
pub struct ImageCache<'a> {
    network_bytes: Option<&'a HashMap<String, std::sync::Arc<Vec<u8>>>>,
    cache: RefCell<HashMap<String, Arc<DecodedImage>>>,
    dims_cache: RefCell<HashMap<String, Option<(u32, u32)>>>,
}

impl Default for ImageCache<'_> {
    fn default() -> Self {
        Self {
            network_bytes: None,
            cache: RefCell::new(HashMap::new()),
            dims_cache: RefCell::new(HashMap::new()),
        }
    }
}

impl<'a> ImageCache<'a> {
    /// A cache that also resolves http(s)/file sources against `bytes`
    /// (absolute URL → response body).
    pub fn with_network(bytes: &'a HashMap<String, std::sync::Arc<Vec<u8>>>) -> Self {
        Self {
            network_bytes: Some(bytes),
            cache: RefCell::new(HashMap::new()),
            dims_cache: RefCell::new(HashMap::new()),
        }
    }

    /// Header-only `(width, height)` lookup without RGBA8 pixel decode.
    pub fn resolve_dimensions(&self, src: &str) -> Option<(u32, u32)> {
        if let Some(hit) = self.cache.borrow().get(src) {
            return Some((hit.width, hit.height));
        }
        if let Some(hit) = self.dims_cache.borrow().get(src).copied() {
            return hit;
        }
        let dims = decode_src_dimensions(src, self.network_bytes);
        self.dims_cache.borrow_mut().insert(src.to_string(), dims);
        dims
    }

    /// Decode (or recall from cache) the image behind an `<img src>`.
    pub fn resolve(&self, src: &str) -> Option<Arc<DecodedImage>> {
        if let Some(hit) = self.cache.borrow().get(src) {
            return Some(Arc::clone(hit));
        }
        let decoded = self.decode_uncached(src)?;
        self.cache
            .borrow_mut()
            .insert(src.to_string(), Arc::clone(&decoded));
        Some(decoded)
    }

    fn decode_uncached(&self, src: &str) -> Option<Arc<DecodedImage>> {
        decode_src_uncached(src, self.network_bytes).map(Arc::new)
    }

    /// Pre-decode a page's image srcs across the cores (issue #112). The
    /// layout pre-pass used to resolve img srcs inline — one decode at a
    /// time on the layout thread, invisible to the layout trace (which
    /// times styles/taffy, not this pass) — and an image-heavy page spent
    /// its whole screenshot wall clock there (~10.5s on the tmall publish
    /// page). Srcs already cached are skipped; each remaining unique src
    /// decodes exactly once on a scoped worker thread (round-robin chunks,
    /// capped at 8 threads so concurrent session layouts don't oversubscribe
    /// the box), and the serial `resolve` walk that follows only clones
    /// Arcs. A src that fails to decode simply stays uncached — the caller
    /// keeps the placeholder path, same as a serial miss.
    pub fn prefetch(&self, srcs: &[String]) {
        let todo: Vec<&String> = {
            let cached = self.cache.borrow();
            srcs.iter().filter(|s| !cached.contains_key(*s)).collect()
        };
        if todo.is_empty() {
            return;
        }
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8)
            .min(todo.len());
        let bytes = self.network_bytes;
        // Round-robin chunks, not contiguous slices: decode cost varies
        // wildly by image size, and interleaving keeps the tail from idling
        // while one thread grinds a 2000×2000 master.
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..threads)
                .map(|t| {
                    let chunk: Vec<String> = todo
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| i % threads == t)
                        .map(|(_, s)| (*s).clone())
                        .collect();
                    scope.spawn(move || {
                        chunk
                            .into_iter()
                            .filter_map(|src| decode_src_uncached(&src, bytes).map(|d| (src, d)))
                            .collect::<Vec<(String, DecodedImage)>>()
                    })
                })
                .collect();
            for handle in handles {
                // A decode panic in a worker costs that chunk's images (the
                // serial resolve fallback re-attempts them); the rest of the
                // page's decode results still land.
                if let Ok(rows) = handle.join() {
                    let mut cached = self.cache.borrow_mut();
                    for (src, decoded) in rows {
                        cached.insert(src, Arc::new(decoded));
                    }
                }
            }
        });
    }
}

fn decode_src_dimensions(
    src: &str,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
) -> Option<(u32, u32)> {
    if src.starts_with("data:") {
        return decode_data_url_dimensions(src);
    }
    if (src.starts_with("http://") || src.starts_with("https://") || src.starts_with("file://"))
        && let Some(table) = network_bytes
    {
        let bytes = table.get(src)?;
        return decode_image_dimensions(bytes);
    }
    None
}

/// The pure half of the cache's decode path — `(src, byte table) → decoded
/// image`, no shared state — so [`ImageCache::prefetch`]'s scoped worker
/// threads can run it in parallel (the `RefCell` cache itself never crosses
/// a thread boundary).
fn decode_src_uncached(
    src: &str,
    network_bytes: Option<&HashMap<String, std::sync::Arc<Vec<u8>>>>,
) -> Option<DecodedImage> {
    if src.starts_with("data:") {
        return decode_data_url(src);
    }
    if src.starts_with("http://") || src.starts_with("https://") || src.starts_with("file://") {
        // file:// bytes only reach the table when the net-layer gate
        // admitted them (the collector refuses otherwise), so decoding
        // them here grants nothing the gate didn't already grant.
        if let Some(table) = network_bytes {
            let bytes = table.get(src)?;
            return decode_bytes(bytes);
        }
    }
    None
}

/// Decode any supported `data:image/*` URL (PNG, JPEG, WebP, GIF, or SVG —
/// base64 or percent-encoded) into a [`DecodedImage`].
pub fn decode_data_url(src: &str) -> Option<DecodedImage> {
    const MAX_DATA_URL_IMAGE_BYTES: usize = 16 * 1024 * 1024;
    let decoded =
        diting_dom::data_url::decode_data_url_bounded(src, Some(MAX_DATA_URL_IMAGE_BYTES)).ok()?;
    let mime = decoded.meta.mime.split(';').next().unwrap_or("").trim();
    if !mime.is_empty() && !mime.to_ascii_lowercase().starts_with("image/") {
        return None;
    }
    if mime.eq_ignore_ascii_case("image/svg+xml") {
        return decode_svg_bytes(&decoded.bytes);
    }
    decode_bytes(&decoded.bytes)
}

/// Decode a `data:image/png;base64,…` URL into a [`DecodedImage`].
/// Returns `None` for anything else (other media types, plain data URLs,
/// malformed base64/PNG) — callers fall back to the placeholder path.
pub fn decode_data_url_png(src: &str) -> Option<DecodedImage> {
    let decoded = diting_dom::data_url::decode_data_url_bounded(src, None).ok()?;
    if !decoded.meta.is_base64 || !decoded.meta.mime.starts_with("image/png") {
        return None;
    }
    decode_png(&decoded.bytes)
}

/// Decode fetched image bytes by magic-number sniffing (batch 6d) —
/// content-type headers are untrusted/absent in practice. PNG, JPEG, WebP,
/// GIF, and SVG each land in their leaf codec ([`diting_png`], zune-jpeg,
/// image-webp, `gif`, or the built-in SVG compiler/painter), normalized to
/// RGBA8.
pub fn decode_bytes(bytes: &[u8]) -> Option<DecodedImage> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        decode_png(bytes)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        decode_jpeg(bytes)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        decode_webp(bytes)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        decode_gif(bytes)
    } else {
        decode_svg_bytes(bytes)
    }
}

/// Rasterize an SVG document (from `<img src="…svg">` or `data:image/svg+xml`)
/// into straight-alpha RGBA8 pixels using the engine's built-in SVG compiler
/// and painter. Returns `None` for non-SVG inputs (e.g., HTML error pages).
pub fn decode_svg_bytes(bytes: &[u8]) -> Option<DecodedImage> {
    const MAX_SVG_BYTES: usize = 4 * 1024 * 1024;
    const MAX_SVG_RASTER_SIDE: u32 = 4096;
    // 8 MP × 4 B/px = 32 MiB == MAX_PERSISTENT_RGBA_BYTES so decoded SVGs
    // stay cacheable instead of re-rasterizing on every frame.
    const MAX_SVG_RASTER_PIXELS: u64 = 8 * 1024 * 1024;

    if bytes.is_empty() || bytes.len() > MAX_SVG_BYTES {
        return None;
    }
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let first_non_ws = stripped
        .iter()
        .copied()
        .find(|b| !b.is_ascii_whitespace())?;
    if first_non_ws != b'<' {
        return None;
    }
    // `decode_image_dimensions` validates the root opening `<svg>` tag (rejecting
    // HTML documents, XML non-SVG files, and invalid dimensions).
    let (w, h) = decode_image_dimensions(stripped)?;
    let (mut rw, mut rh) = (w as f64, h as f64);
    if rw > f64::from(MAX_SVG_RASTER_SIDE) || rh > f64::from(MAX_SVG_RASTER_SIDE) {
        let scale = f64::from(MAX_SVG_RASTER_SIDE) / rw.max(rh);
        rw *= scale;
        rh *= scale;
    }
    if rw * rh > MAX_SVG_RASTER_PIXELS as f64 {
        let scale = (MAX_SVG_RASTER_PIXELS as f64 / (rw * rh)).sqrt();
        rw *= scale;
        rh *= scale;
    }
    let rw = (rw.round() as usize).max(1);
    let rh = (rh.round() as usize).max(1);
    if !crate::paint::canvas_fits_budget(rw, rh) {
        return None;
    }
    let svg_text = std::str::from_utf8(stripped).ok()?;
    let tree = diting_dom::tree_sink::parse_html(svg_text);
    let svg_id = find_first_svg(&tree, tree.document())?;
    let mut css = String::new();
    collect_svg_style_text(&tree, svg_id, &mut css);
    // Isolate all CSS thread-locals (`@property`, `@layer`, animation custom
    // overrides, document base URL) so main-thread `<img src="…svg">` decoding
    // neither wipes nor inherits the host page's cascade state.
    let styles = diting_css::props::with_session_props(None, &[], || {
        diting_css::with_isolated_layers(|| {
            crate::with_anim_custom_overrides(None, || {
                diting_css::with_doc_base_url(None, || {
                    let rules = if css.is_empty() {
                        Vec::new()
                    } else {
                        diting_css::parse_stylesheet_for(
                            &css,
                            (w as f32, h as f32),
                            diting_css::CssMediaType::Screen,
                        )
                    };
                    crate::compute_styles(&tree, &rules, (w as f32, h as f32))
                })
            })
        })
    });
    let fonts = crate::diting_fonts::font_book();
    let user_scale = ((rw as f32 / w.max(1) as f32).min(rh as f32 / h.max(1) as f32)).min(1.0);
    let render = crate::svg::compile_svg_with_fonts(
        &tree,
        &styles,
        &fonts,
        svg_id,
        user_scale,
        (w as f32, h as f32),
        (w as f32, h as f32),
    );
    let mut canvas = crate::paint::Canvas::new_transparent(rw, rh);
    crate::svg::paint_svg(
        &render,
        &crate::Rect {
            x: 0.0,
            y: 0.0,
            width: rw as f32,
            height: rh as f32,
        },
        &fonts,
        &mut canvas,
        0.0,
        0.0,
        1.0,
    );
    Some(DecodedImage::new(rw as u32, rh as u32, canvas.data))
}

const MAX_SVG_DOM_DEPTH: usize = 256;
const MAX_SVG_DOM_NODES: usize = 50_000;
const MAX_SVG_STYLE_BYTES: usize = 1_048_576;

fn find_first_svg(
    tree: &diting_dom::tree::DomTree,
    root: diting_dom::tree::NodeId,
) -> Option<diting_dom::tree::NodeId> {
    let mut stack: Vec<(diting_dom::tree::NodeId, usize)> = vec![(root, 0)];
    let mut visited = 0usize;
    while let Some((id, depth)) = stack.pop() {
        if visited >= MAX_SVG_DOM_NODES {
            break;
        }
        visited += 1;
        let is_svg = tree
            .with_node(id, |n| {
                n.as_element()
                    .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("svg"))
            })
            .unwrap_or(false);
        if is_svg {
            return Some(id);
        }
        if depth >= MAX_SVG_DOM_DEPTH {
            continue;
        }
        let mut child = tree.with_node(id, |n| n.last_child).flatten();
        while let Some(c) = child {
            stack.push((c, depth + 1));
            child = tree.with_node(c, |n| n.prev_sibling).flatten();
        }
    }
    None
}

fn collect_svg_style_text(
    tree: &diting_dom::tree::DomTree,
    root: diting_dom::tree::NodeId,
    out: &mut String,
) {
    let mut stack: Vec<(diting_dom::tree::NodeId, usize)> = vec![(root, 0)];
    let mut visited = 0usize;
    while let Some((id, depth)) = stack.pop() {
        if visited >= MAX_SVG_DOM_NODES || out.len() >= MAX_SVG_STYLE_BYTES {
            break;
        }
        visited += 1;
        let is_style = tree
            .with_node(id, |n| {
                n.as_element()
                    .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("style"))
            })
            .unwrap_or(false);
        if is_style {
            let txt = tree.text_content(id);
            if out.len().saturating_add(txt.len()) <= MAX_SVG_STYLE_BYTES {
                out.push_str(&txt);
                out.push('\n');
            }
            continue;
        }
        if depth >= MAX_SVG_DOM_DEPTH {
            continue;
        }
        let mut child = tree.with_node(id, |n| n.last_child).flatten();
        while let Some(c) = child {
            stack.push((c, depth + 1));
            child = tree.with_node(c, |n| n.prev_sibling).flatten();
        }
    }
}

/// Decode JPEG bytes to RGBA8 through zune-jpeg, mirroring image 0.25.10's
/// wrapper (#42 ④): non-strict, dimension-capped (16384/side, 64 MP), output colorspace = the
/// input's when it is one of RGB/RGBA/Luma/LumaA (else RGB), then promoted
/// to RGBA.
pub fn decode_jpeg(bytes: &[u8]) -> Option<DecodedImage> {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;

    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(MAX_JPEG_SIDE)
        .set_max_height(MAX_JPEG_SIDE);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().ok()?;
    let (width, height) = decoder.dimensions()?;
    if !dims_within_budget(width as u64, height as u64) {
        return None;
    }
    let orig = decoder.input_colorspace()?;
    let output = match orig {
        ColorSpace::RGB | ColorSpace::RGBA | ColorSpace::Luma | ColorSpace::LumaA => orig,
        _ => ColorSpace::RGB,
    };
    decoder.set_options(decoder.options().jpeg_set_out_colorspace(output));
    let buf = decoder.decode().ok()?;
    let rgba = match output {
        ColorSpace::Luma => {
            let mut out = Vec::with_capacity(buf.len() * 4);
            out.extend(buf.iter().flat_map(|&g| [g, g, g, 255]));
            out
        }
        ColorSpace::LumaA => {
            let mut out = Vec::with_capacity(buf.len() * 2);
            out.extend(
                buf.as_chunks::<2>()
                    .0
                    .iter()
                    .flat_map(|&[g, a]| [g, g, g, a]),
            );
            out
        }
        ColorSpace::RGBA => buf,
        _ => {
            let mut out = Vec::with_capacity(buf.len() / 3 * 4);
            out.extend(
                buf.as_chunks::<3>()
                    .0
                    .iter()
                    .flat_map(|&[r, g, b]| [r, g, b, 255]),
            );
            out
        }
    };
    Some(DecodedImage::new(width as u32, height as u32, rgba))
}

/// Decode WebP bytes (lossy and lossless) through image-webp (batch 7b):
/// `read_image` hands back RGB8 or RGBA8 depending on `has_alpha`; promote
/// the former, so both legs land as RGBA8.
pub fn decode_webp(bytes: &[u8]) -> Option<DecodedImage> {
    let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).ok()?;
    let (w, h) = decoder.dimensions();
    if !dims_within_budget(u64::from(w), u64::from(h)) {
        return None;
    }
    let has_alpha = decoder.has_alpha();
    let mut buf = vec![0u8; decoder.output_buffer_size()?];
    decoder.read_image(&mut buf).ok()?;
    let rgba = if has_alpha {
        buf
    } else {
        let mut out = Vec::with_capacity(buf.len() / 3 * 4);
        out.extend(
            buf.as_chunks::<3>()
                .0
                .iter()
                .flat_map(|&[r, g, b]| [r, g, b, 255]),
        );
        out
    };
    Some(DecodedImage::new(w, h, rgba))
}

/// Decode a GIF's FIRST frame (batch 7e): static rendering has no
/// animation timeline. The frame is composed at its `(left, top)` offset
/// onto a fully transparent logical-screen canvas — the same first-frame
/// semantics image 0.25.10 applied (background color deliberately
/// ignored).
pub fn decode_gif(bytes: &[u8]) -> Option<DecodedImage> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    let mut reader = options.read_info(bytes).ok()?;
    let (w, h) = (u32::from(reader.width()), u32::from(reader.height()));
    if !dims_within_budget(u64::from(w), u64::from(h)) {
        return None;
    }
    let mut canvas = vec![0u8; w as usize * h as usize * 4];
    let frame = reader.read_next_frame().ok()??;
    let (fw, fh) = (frame.width as usize, frame.height as usize);
    let (left, top) = (frame.left as usize, frame.top as usize);
    // Rows that hang off the canvas (broken files) clamp rather than panic.
    let copy = fw.min((w as usize).saturating_sub(left));
    let copy_bytes = copy.saturating_mul(4);
    if copy_bytes > 0 {
        for row in 0..fh {
            let dst_y = top.saturating_add(row);
            if dst_y >= h as usize {
                break;
            }
            let Some(src_off) = row.checked_mul(fw).and_then(|n| n.checked_mul(4)) else {
                break;
            };
            let Some(dst_off) = dst_y
                .checked_mul(w as usize)
                .and_then(|n| n.checked_add(left))
                .and_then(|n| n.checked_mul(4))
            else {
                break;
            };
            if src_off.saturating_add(copy_bytes) > frame.buffer.len()
                || dst_off.saturating_add(copy_bytes) > canvas.len()
            {
                break;
            }
            canvas[dst_off..dst_off + copy_bytes]
                .copy_from_slice(&frame.buffer[src_off..src_off + copy_bytes]);
        }
    }
    Some(DecodedImage::new(w, h, canvas))
}

/// Decode PNG bytes to RGBA8 (palette and sub-byte formats expanded, gray
/// promoted, missing alpha filled opaque) — the same normalization upstream
/// applies before handing `RasterImageData` to the painter.
pub fn decode_png(bytes: &[u8]) -> Option<DecodedImage> {
    let mut decoder = diting_png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(
        diting_png::Transformations::EXPAND | diting_png::Transformations::STRIP_16,
    );
    let mut reader = decoder.read_info().ok()?;
    {
        let info = reader.info();
        if !dims_within_budget(u64::from(info.width), u64::from(info.height)) {
            return None;
        }
    }
    let out_len = reader.output_buffer_size()?;
    let mut buf = vec![0u8; out_len];
    let info = reader.next_frame(&mut buf).ok()?;
    buf.truncate(info.buffer_size());
    let (w, h) = (info.width, info.height);
    if !dims_within_budget(u64::from(w), u64::from(h)) {
        return None;
    }
    let rgba = match info.color_type {
        diting_png::ColorType::Rgba => buf,
        diting_png::ColorType::Rgb => {
            let mut out = Vec::with_capacity(buf.len() / 3 * 4);
            for &[r, g, b] in buf.as_chunks::<3>().0 {
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        diting_png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(buf.len() * 4);
            for &g in &buf {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        diting_png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(buf.len() / 2 * 4);
            for &[g, a] in buf.as_chunks::<2>().0 {
                out.extend_from_slice(&[g, g, g, a]);
            }
            out
        }
        diting_png::ColorType::Indexed => return None, // EXPAND promised to remove this
    };
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4))?;
    if rgba.len() != expected {
        return None;
    }
    Some(DecodedImage::new(w, h, rgba))
}

/// One parsed `srcset` candidate: the URL plus its descriptor.
#[derive(Debug, PartialEq)]
pub struct SrcsetCandidate {
    pub url: String,
    /// Pixel-density descriptor (`2x`); `None` when the candidate uses a
    /// width descriptor or no descriptor at all.
    pub density: Option<f32>,
    /// Intrinsic-width descriptor (`640w`), in CSS px.
    pub width: Option<f32>,
}

/// Parse a `srcset` attribute into its candidates (HTML §4.8.4.3.9,
/// simplified): comma-separated entries of `url [descriptor]`, where the URL
/// ends at the first whitespace (URLs with spaces must be percent-encoded —
/// same rule browsers apply) and the descriptor is either `Nx` (float) or
/// `W` (integer). Entries that parse to nothing (trailing comma, empty
/// descriptors) are skipped rather than poisoning their neighbors.
pub fn parse_srcset(srcset: &str) -> Vec<SrcsetCandidate> {
    let mut out = Vec::new();
    // A comma inside a URL is legal (data: payloads), so split only on
    // commas that terminate an entry: one followed by whitespace/end. The
    // common real-world form is ", " between entries.
    for part in split_srcset_entries(srcset) {
        let mut tokens = part.split_whitespace();
        let Some(url) = tokens.next() else { continue };
        let mut density = None;
        let mut width = None;
        if let Some(desc) = tokens.next() {
            if tokens.next().is_some() {
                continue; // multiple descriptors → entry invalid per HTML §4.8.4.3.9
            }
            if let Some(n) = desc.strip_suffix('w') {
                let Some(w) = n.parse::<f32>().ok().filter(|w| w.is_finite() && *w > 0.0) else {
                    continue;
                };
                width = Some(w);
            } else if let Some(n) = desc.strip_suffix('x') {
                let Some(d) = n.parse::<f32>().ok().filter(|d| d.is_finite() && *d > 0.0) else {
                    continue;
                };
                density = Some(d);
            } else {
                continue; // unknown descriptor unit → entry invalid per spec
            }
        }
        // A bare-URL candidate means 1x (density stays None downstream).
        out.push(SrcsetCandidate {
            url: url.to_string(),
            density,
            width,
        });
    }
    out
}

fn split_srcset_entries(srcset: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = srcset.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == ',' {
            let rest_empty_or_ws = chars[i + 1..].first().is_none_or(|n| n.is_whitespace());
            if rest_empty_or_ws || cur.contains(char::is_whitespace) {
                entries.push(std::mem::take(&mut cur));
                i += 1;
                continue;
            }
        }
        cur.push(c);
        i += 1;
    }
    if !cur.trim().is_empty() {
        entries.push(cur);
    }
    entries
}

/// Pick the winning srcset candidate for a viewport (HTML selection rules,
/// product-simplified): prefer the smallest density ≥ 1x (we render at dpr 1);
/// otherwise, among width-descriptor candidates, the largest that fits the
/// viewport; when none fit, the smallest available. No candidates → None.
pub fn select_srcset_candidate(
    candidates: &[SrcsetCandidate],
    viewport_width: f32,
) -> Option<&SrcsetCandidate> {
    if candidates.is_empty() {
        return None;
    }
    // Density-based selection (no width descriptors anywhere).
    if candidates.iter().all(|c| c.width.is_none()) {
        return candidates
            .iter()
            .filter(|c| c.density.unwrap_or(1.0) >= 1.0)
            .min_by(|a, b| {
                a.density
                    .unwrap_or(1.0)
                    .total_cmp(&b.density.unwrap_or(1.0))
            })
            .or_else(|| {
                candidates.iter().min_by(|a, b| {
                    a.density
                        .unwrap_or(1.0)
                        .total_cmp(&b.density.unwrap_or(1.0))
                })
            });
    }
    // Width-based selection.
    let fitting: Vec<_> = candidates
        .iter()
        .filter(|c| c.width.map(|w| w <= viewport_width).unwrap_or(false))
        .collect();
    match fitting.iter().max_by_key(|c| c.width.unwrap_or(0.0) as u32) {
        Some(c) => Some(c),
        // Nothing fits: the smallest candidate keeps the box bounded.
        None => candidates
            .iter()
            .min_by_key(|c| c.width.unwrap_or(f32::MAX) as u32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gif_bytes(w: u16, h: u16) -> Vec<u8> {
        let mut b = b"GIF89a".to_vec();
        b.extend_from_slice(&w.to_le_bytes());
        b.extend_from_slice(&h.to_le_bytes());
        b.extend_from_slice(&[0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
        b.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
        b.extend_from_slice(&[0x02, 0x02, 0x44, 0x01, 0x00, 0x3B]);
        b
    }

    #[test]
    fn oversized_image_headers_are_rejected_before_alloc() {
        assert!(dims_within_budget(8192, 8192));
        assert!(!dims_within_budget(8193, 8192));
        assert!(!dims_within_budget(u64::MAX, 2));
        let small = decode_bytes(&gif_bytes(1, 1)).expect("1x1 gif decodes");
        assert_eq!((small.width, small.height), (1, 1));
        assert!(decode_bytes(&gif_bytes(65535, 65535)).is_none());
    }

    /// Round-trip: encode a two-quadrant RGBA PNG, wrap it in a data URL,
    /// decode it back — bytes and dimensions identical.
    #[test]
    fn data_url_png_round_trip() {
        let (w, h) = (4u32, 2u32);
        let mut rgba = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let left = x < w / 2;
                rgba.extend_from_slice(if left ^ (y < h / 2) {
                    &[200, 40, 40, 255]
                } else {
                    &[40, 40, 200, 255]
                });
            }
        }

        let mut png_bytes = Vec::new();
        {
            let mut enc = diting_png::Encoder::new(&mut png_bytes, w, h);
            enc.set_color(diting_png::ColorType::Rgba);
            enc.set_depth(diting_png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&rgba).unwrap();
        }

        let url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&png_bytes)
        );
        let img = decode_data_url_png(&url).expect("decodes");
        assert_eq!((img.width, img.height), (w, h));
        assert_eq!(img.rgba.as_slice(), rgba.as_slice());
    }

    /// Non-PNG media, missing base64, and garbage payloads all decline
    /// (None → the caller keeps the placeholder path).
    #[test]
    fn data_url_rejects_non_png_and_garbage() {
        assert!(decode_data_url_png("https://example.com/x.png").is_none());
        assert!(decode_data_url_png("data:image/jpeg;base64,AAAA").is_none());
        assert!(decode_data_url_png("data:image/png,raw-not-supported").is_none());
        assert!(decode_data_url_png("data:image/png;base64,!!!not-b64!!!").is_none());
    }

    fn two_by_one_png() -> (Vec<u8>, DecodedImage) {
        let rgba = vec![200u8, 40, 40, 255, 40, 40, 200, 255];
        let mut png_bytes = Vec::new();
        {
            let mut enc = diting_png::Encoder::new(&mut png_bytes, 2, 1);
            enc.set_color(diting_png::ColorType::Rgba);
            enc.set_depth(diting_png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&rgba).unwrap();
        }
        (png_bytes, DecodedImage::new(2, 1, rgba))
    }

    /// The cache decodes each distinct src once: repeated resolves hand
    /// back the SAME Arc, and two imgs sharing one data: URL share it too.
    #[test]
    fn cache_dedupes_decodes() {
        let (png_bytes, img) = two_by_one_png();
        let url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&png_bytes)
        );
        let cache = ImageCache::default();
        let a = cache.resolve(&url).expect("data URL decodes");
        let b = cache.resolve(&url).expect("cached");
        assert!(Arc::ptr_eq(&a, &b), "second resolve is the cached Arc");
        assert_eq!((a.width, a.height), (img.width, img.height));
    }

    /// http(s) sources decode from the injected byte table — the fetch is
    /// the caller's job. Unknown URLs stay None (placeholder path); a
    /// non-PNG body also declines.
    #[test]
    fn network_sources_resolve_from_injected_bytes() {
        let (png_bytes, _img) = two_by_one_png();
        let mut bytes: HashMap<String, std::sync::Arc<Vec<u8>>> = HashMap::new();
        bytes.insert(
            "https://example.com/a.png".to_string(),
            std::sync::Arc::new(png_bytes.clone()),
        );
        bytes.insert(
            "https://example.com/bad.png".to_string(),
            std::sync::Arc::new(b"not a png".to_vec()),
        );

        let cache = ImageCache::with_network(&bytes);
        let hit = cache
            .resolve("https://example.com/a.png")
            .expect("fetched PNG decodes");
        assert_eq!((hit.width, hit.height), (2, 1));
        assert!(
            cache.resolve("https://example.com/bad.png").is_none(),
            "non-PNG body declines"
        );
        assert!(
            cache.resolve("https://example.com/missing.png").is_none(),
            "URL not in the table stays a placeholder"
        );
        // No network table at all: http(s) never resolves.
        assert!(
            ImageCache::default()
                .resolve("https://example.com/a.png")
                .is_none()
        );
    }

    /// #112: prefetch decodes a page's unique srcs across scoped worker
    /// threads and fills the cache, so the layout walk's resolve() only
    /// clones Arcs. 64 distinct data: PNGs (pixel-tagged by index) mixed
    /// with entries that can't decode — a missing URL and a garbage body —
    /// must decode every hit to its own pixels without the misses poisoning
    /// their chunk neighbors, and a src resolved BEFORE the prefetch keeps
    /// its Arc (prefetch skips, never replaces, cached entries).
    #[test]
    fn prefetch_decodes_unique_srcs_in_parallel() {
        let n = 64; // enough to exercise the multi-thread round-robin chunks
        let mut urls = Vec::with_capacity(n);
        for i in 0..n {
            let rgba = vec![i as u8, 40, 200, 255, 40, 40, 200, 255];
            let mut png_bytes = Vec::new();
            {
                let mut enc = diting_png::Encoder::new(&mut png_bytes, 2, 1);
                enc.set_color(diting_png::ColorType::Rgba);
                enc.set_depth(diting_png::BitDepth::Eight);
                let mut writer = enc.write_header().unwrap();
                writer.write_image_data(&rgba).unwrap();
            }
            urls.push(format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(&png_bytes)
            ));
        }

        let mut bytes: HashMap<String, std::sync::Arc<Vec<u8>>> = HashMap::new();
        bytes.insert(
            "https://example.com/bad.png".to_string(),
            std::sync::Arc::new(b"not a png".to_vec()),
        );
        let all: Vec<String> = urls
            .iter()
            .cloned()
            .chain([
                "https://example.com/missing.png".to_string(),
                "https://example.com/bad.png".to_string(),
            ])
            .collect();

        let cache = ImageCache::with_network(&bytes);
        // Resolve one up front: prefetch must skip it, not re-decode/replace.
        let early = cache.resolve(&urls[0]).expect("data URL decodes");
        cache.prefetch(&all);
        let again = cache.resolve(&urls[0]).expect("still resolves");
        assert!(Arc::ptr_eq(&early, &again), "prefetch keeps cached Arcs");

        for (i, url) in urls.iter().enumerate() {
            let img = cache
                .resolve(url)
                .unwrap_or_else(|| panic!("src {i} prefetched"));
            assert_eq!(&img.rgba[0..4], &[i as u8, 40, 200, 255], "pixel tag {i}");
        }
        assert!(
            cache.resolve("https://example.com/missing.png").is_none(),
            "URL not in the table stays a placeholder"
        );
        assert!(
            cache.resolve("https://example.com/bad.png").is_none(),
            "garbage body declines without poisoning chunk neighbors"
        );
        // Empty input is a no-op, not a panic.
        cache.prefetch(&[]);
    }

    /// JPEG bodies: encode a solid image with the house encoder
    /// (`encode_jpeg_rgb`, the port of image 0.25.10's baseline encoder),
    /// decode it via `decode_bytes` (magic sniff) and via the data: URL
    /// path.
    #[test]
    fn jpeg_decodes_and_sniffs_by_magic() {
        let mut jpeg_bytes = Vec::new();
        encode_jpeg_rgb(&mut jpeg_bytes, &[204u8; 4 * 2 * 3], 4, 2, 75).expect("encodes");
        assert!(jpeg_bytes.starts_with(&[0xFF, 0xD8, 0xFF]), "JPEG magic");

        let decoded = decode_bytes(&jpeg_bytes).expect("sniffs and decodes JPEG");
        assert_eq!((decoded.width, decoded.height), (4, 2));

        // Garbage with no known magic declines.
        assert!(decode_bytes(b"GIF89a-nope").is_none());

        // The data: URL path stays PNG-gated (image/jpeg data URLs decline
        // — inline images on real pages are PNG/base64; network JPEG comes
        // through the byte table instead).
        let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg_bytes);
        assert!(decode_data_url_png(&format!("data:image/jpeg;base64,{b64}")).is_none());
    }

    #[test]
    fn sixteen_bit_png_strips_to_rgba8() {
        // 2x1 16-bit RGBA PNG (2 bytes per channel = 16 raw bytes): must strip
        // to 8-bit RGBA (8 bytes) instead of returning a 2x-oversized buffer.
        let mut png_bytes = Vec::new();
        {
            let mut enc = diting_png::Encoder::new(&mut png_bytes, 2, 1);
            enc.set_color(diting_png::ColorType::Rgba);
            enc.set_depth(diting_png::BitDepth::Sixteen);
            let mut writer = enc.write_header().unwrap();
            let raw16: Vec<u8> = vec![
                0xFF, 0x00, 0x80, 0x00, 0x40, 0x00, 0xFF, 0xFF, // pixel 0
                0x10, 0x00, 0x20, 0x00, 0x30, 0x00, 0xFF, 0xFF, // pixel 1
            ];
            writer.write_image_data(&raw16).unwrap();
        }
        let img = decode_png(&png_bytes).expect("16-bit PNG decodes");
        assert_eq!((img.width, img.height), (2, 1));
        assert_eq!(img.rgba.len(), 2 * 4);
        assert_eq!(&img.rgba[0..4], &[0xFF, 0x80, 0x40, 0xFF]);
        assert_eq!(&img.rgba[4..8], &[0x10, 0x20, 0x30, 0xFF]);
    }

    /// Progressive JPEG (SOF2): zune-jpeg decodes it like baseline. Real
    /// pages ship plenty of these; a decode failure would render the
    /// placeholder instead of the image.
    #[test]
    fn progressive_jpeg_decodes() {
        let bytes = include_bytes!("fixtures/progressive.jpg");
        assert!(bytes.starts_with(&[0xFF, 0xD8, 0xFF]), "JPEG magic");
        let decoded = decode_bytes(bytes).expect("progressive JPEG decodes");
        assert_eq!((decoded.width, decoded.height), (60, 40));
    }

    /// WebP bodies decode through the RIFF/WEBP magic branch (batch 7b).
    /// The fixture is a Pillow-encoded lossless VP8L with an alpha channel
    /// (regenerated 2026-11-07: image 0.25.10's lossless WebP encoder left
    /// with the crate, and image-webp is decode-only), so the decoded RGBA
    /// must round-trip the source pixels bit-for-bit.
    #[test]
    fn webp_decodes_and_sniffs_by_magic() {
        let mut rgba = Vec::new();
        for y in 0..4u32 {
            for x in 0..6u32 {
                let red = (x < 3) ^ (y < 2);
                let a = if (x, y) == (0, 0) { 128 } else { 255 };
                let px: [u8; 4] = if red {
                    [200, 40, 40, a]
                } else {
                    [40, 40, 200, a]
                };
                rgba.extend_from_slice(&px);
            }
        }
        let webp_bytes = include_bytes!("fixtures/lossless.webp");
        assert_eq!(&webp_bytes[0..4], b"RIFF", "RIFF magic");
        assert_eq!(&webp_bytes[8..12], b"WEBP", "WEBP magic");

        let decoded = decode_bytes(webp_bytes).expect("sniffs and decodes WebP");
        assert_eq!((decoded.width, decoded.height), (6, 4));
        assert_eq!(
            decoded.rgba.as_slice(),
            rgba.as_slice(),
            "lossless round-trip"
        );

        // Truncated RIFF header declines rather than panicking.
        assert!(decode_bytes(b"RIFF\x00\x00\x00\x00WEB").is_none());
    }

    /// GIF bodies decode to their FIRST frame (batch 7e). A real 2×1 GIF
    /// (palette: index 0 = red, index 1 = blue; generated once with
    /// Pillow's encoder) decodes through the magic branch to exactly those
    /// pixels; a truncated header declines.
    #[test]
    fn gif_decodes_first_frame() {
        #[rustfmt::skip]
        let b: [u8; 44] = [
            71, 73, 70, 56, 55, 97, 2, 0, 1, 0, 129, 0,
            0, 200, 40, 40, 40, 40, 200, 0, 0, 0, 0, 0,
            0, 44, 0, 0, 0, 0, 2, 0, 1, 0, 0, 8,
            5, 0, 1, 4, 8, 8, 0, 59,
        ];

        let decoded = decode_bytes(&b).expect("decodes real GIF");
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(&decoded.rgba[0..4], &[200, 40, 40, 255], "pixel 0 = red");
        assert_eq!(&decoded.rgba[4..8], &[40, 40, 200, 255], "pixel 1 = blue");

        // Truncated header declines rather than panicking.
        assert!(decode_bytes(b"GIF89a-truncated").is_none());
    }

    /// #112 phase-split probe (ignored by default — run with
    /// `--ignored --nocapture` to read the split). An image-heavy page's
    /// screenshot wall clock decomposed into pure decode / compute_styles /
    /// full layout (which includes the decode via this cache) / paint, on
    /// 30 distinct 800×800 JPEGs — the tmall publish-page shape (the
    /// layout trace showed styles 0.5s while the wall clock was 11.5s, so
    /// the missing ~10s lives somewhere this test names). Asserts only
    /// correctness (every image resolved, painted); the timings are prints.
    #[test]
    #[ignore = "perf probe: prints a phase split, asserts only correctness"]
    fn image_heavy_page_phase_split() {
        use std::time::Instant;

        const N: usize = 30;
        let mut jpgs: Vec<Vec<u8>> = Vec::with_capacity(N);
        for i in 0..N {
            // Gradient + per-image offset: distinct bytes per URL (the cache
            // would dedupe identical srcs) and compressible like a photo.
            let mut rgb = Vec::with_capacity(800 * 800 * 3);
            for y in 0..800u32 {
                for x in 0..800u32 {
                    rgb.extend_from_slice(&[
                        ((x / 3) as u8).wrapping_add(i as u8 * 8),
                        ((y / 3) as u8).wrapping_add(i as u8 * 5),
                        (((x + y) / 4) as u8).wrapping_add(i as u8 * 3),
                    ]);
                }
            }
            let mut buf = Vec::new();
            encode_jpeg_rgb(&mut buf, &rgb, 800, 800, 75).expect("encodes jpeg");
            jpgs.push(buf);
        }

        // Phase 1: pure decode of the same bodies, serial loop — the cost
        // the layout pass pays inline today.
        let t = Instant::now();
        for b in &jpgs {
            assert!(decode_bytes(b).is_some(), "fixture must decode");
        }
        let t_decode = t.elapsed();

        // The page: a grid of N imgs at tmall SKU scale, absolute URLs
        // resolved against the injected byte table (the session
        // screenshot's prefetch route).
        let html = {
            let mut s = String::from("<html><body><div>");
            for i in 0..N {
                s.push_str(&format!(
                    "<img src=\"http://grid.test/img{i}.jpg\" width=\"200\" height=\"200\">"
                ));
            }
            s.push_str("</div></body></html>");
            s
        };
        let tree = diting_dom::tree_sink::parse_html(&html);
        let rules =
            diting_css::parse_stylesheet_for("", (1280.0, 900.0), diting_css::CssMediaType::Screen);
        let t = Instant::now();
        let styles = crate::compute_styles(&tree, &rules, (1280.0, 900.0));
        let t_styles = t.elapsed();

        let table: HashMap<String, std::sync::Arc<Vec<u8>>> = jpgs
            .iter()
            .enumerate()
            .map(|(i, b)| {
                (
                    format!("http://grid.test/img{i}.jpg"),
                    std::sync::Arc::new(b.clone()),
                )
            })
            .collect();
        let fonts = crate::diting_fonts::font_book();
        let t = Instant::now();
        let (rects, items) = crate::layout_dom_with_paint_and_images(
            &tree,
            &styles,
            &fonts,
            1280.0,
            900.0,
            Some(&table),
            Some("http://grid.test/"),
        );
        let t_layout = t.elapsed();
        let n_img_items = items
            .iter()
            .filter(|it| matches!(it, crate::PaintItem::Image { .. }))
            .count();
        assert_eq!(n_img_items, N, "every img must carry decoded pixels");

        let t = Instant::now();
        let mut canvas = crate::paint::Canvas::new_filled(1280, 900, [255, 255, 255, 255]);
        crate::paint::execute(&items, &fonts, &mut canvas);
        let t_paint = t.elapsed();

        println!(
            "#112 phase split (N={N} x 800x800 JPEG, dev build): \
             decode={t_decode:?} styles={t_styles:?} layout_full={t_layout:?} \
             paint={t_paint:?} rects={} items={}",
            rects.len(),
            items.len()
        );
    }

    #[test]
    fn zero_dim_images_rejected_and_srcset_invalid_descriptors_dropped() {
        assert!(!dims_within_budget(0, 10));
        assert!(!dims_within_budget(10, 0));
        assert!(decode_bytes(&gif_bytes(0, 1)).is_none());
        assert!(decode_bytes(&gif_bytes(1, 0)).is_none());

        let parsed = parse_srcset("bad1.png -5w, bad2.png NaNx, bad3.png 1x 2x, good.png 2x");
        assert_eq!(
            parsed.len(),
            1,
            "invalid descriptors must be dropped: {parsed:?}"
        );
        assert_eq!(parsed[0].url, "good.png");
        assert_eq!(parsed[0].density, Some(2.0));

        // Implicit 1x (density: None) must compare as 1.0, not less than 0.5x.
        let cands = parse_srcset("half.png 0.5x, bare.png, hi.png 2x");
        let picked = select_srcset_candidate(&cands, 800.0).expect("picks 1x");
        assert_eq!(picked.url, "bare.png");
    }

    #[test]
    fn header_only_dimension_decode_supports_png_jpeg_gif_webp_bmp_and_svg() {
        // 1. PNG + data:image/png;base64 prefix-only decode.
        let (png_bytes, _) = two_by_one_png();
        assert_eq!(decode_image_dimensions(&png_bytes), Some((2, 1)));
        let data_url = format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&png_bytes)
        );
        assert_eq!(decode_data_url_dimensions(&data_url), Some((2, 1)));

        // 2. Baseline + progressive JPEG.
        let mut jpeg_bytes = Vec::new();
        encode_jpeg_rgb(&mut jpeg_bytes, &[128u8; 7 * 5 * 3], 7, 5, 75).expect("encodes jpeg");
        assert_eq!(decode_image_dimensions(&jpeg_bytes), Some((7, 5)));
        let prog = include_bytes!("fixtures/progressive.jpg");
        assert_eq!(decode_image_dimensions(prog), Some((60, 40)));

        // 3. GIF (valid + truncated rejection).
        assert_eq!(decode_image_dimensions(&gif_bytes(13, 9)), Some((13, 9)));
        assert_eq!(decode_image_dimensions(b"GIF89a-truncated"), None);
        assert_eq!(decode_image_dimensions(&gif_bytes(65535, 65535)), None);

        // 4. WebP (VP8L fixture + synthetic VP8X + synthetic VP8 lossy).
        let webp_vp8l = include_bytes!("fixtures/lossless.webp");
        assert_eq!(decode_image_dimensions(webp_vp8l), Some((6, 4)));
        let mut vp8x = Vec::new();
        vp8x.extend_from_slice(b"RIFF\x20\x00\x00\x00WEBPVP8X\x0A\x00\x00\x00");
        vp8x.extend_from_slice(&[0u8; 4]); // flags
        vp8x.extend_from_slice(&[319u32.to_le_bytes()[0], 319u32.to_le_bytes()[1], 0]); // w=320
        vp8x.extend_from_slice(&[199u32.to_le_bytes()[0], 199u32.to_le_bytes()[1], 0]); // h=200
        assert_eq!(decode_image_dimensions(&vp8x), Some((320, 200)));
        let mut vp8 = vec![0u8; 30];
        vp8[0..4].copy_from_slice(b"RIFF");
        vp8[8..12].copy_from_slice(b"WEBP");
        vp8[12..16].copy_from_slice(b"VP8 ");
        vp8[20] = 0x00; // keyframe
        vp8[23..26].copy_from_slice(&[0x9D, 0x01, 0x2A]);
        vp8[26..28].copy_from_slice(&123u16.to_le_bytes());
        vp8[28..30].copy_from_slice(&45u16.to_le_bytes());
        assert_eq!(decode_image_dimensions(&vp8), Some((123, 45)));

        // 5. BMP (BITMAPINFOHEADER bottom-up + negative top-down height + BITMAPCOREHEADER).
        let mut bmp = vec![0u8; 54];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&640i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-480i32).to_le_bytes());
        assert_eq!(decode_image_dimensions(&bmp), Some((640, 480)));
        let mut bmp_core = vec![0u8; 26];
        bmp_core[0..2].copy_from_slice(b"BM");
        bmp_core[14..18].copy_from_slice(&12u32.to_le_bytes());
        bmp_core[18..20].copy_from_slice(&32u16.to_le_bytes());
        bmp_core[20..22].copy_from_slice(&16u16.to_le_bytes());
        assert_eq!(decode_image_dimensions(&bmp_core), Some((32, 16)));

        // 6. SVG (explicit attrs, viewBox-only, width+viewBox aspect transfer, XML prolog).
        assert_eq!(
            decode_image_dimensions(b"<svg width=\"120px\" height=\"80px\"></svg>"),
            Some((120, 80))
        );
        assert_eq!(
            decode_image_dimensions(
                b"<?xml version=\"1.0\"?><!-- comment --><svg viewBox=\"0 0 200 100\"></svg>"
            ),
            Some((200, 100))
        );
        assert_eq!(
            decode_image_dimensions(b"<svg width=\"50\" viewBox=\"0 0 200 100\"/>"),
            Some((50, 25))
        );
    }

    #[test]
    fn persistent_image_cache_reuses_dims_and_rgba_and_invalidates_on_replaced_bytes() {
        let (png_bytes, _) = two_by_one_png();
        let mut table: HashMap<String, Arc<Vec<u8>>> = HashMap::new();
        let url = "https://example.test/photo.png".to_string();
        table.insert(url.clone(), Arc::new(png_bytes));

        let cache = PersistentImageCache::new();
        // GeometryOnly reads dimensions once without allocating RGBA8 pixels.
        assert_eq!(cache.resolve_dimensions(&url, Some(&table)), Some((2, 1)));
        assert_eq!(cache.resolve_dimensions(&url, Some(&table)), Some((2, 1)));
        assert_eq!(cache.dims_decode_count(), 1);
        assert_eq!(cache.rgba_decode_count(), 0);
        assert_eq!(cache.rgba_cached_bytes(), 0);

        // Full paint decodes RGBA8 once and caches across repeat solves.
        let img1 = cache
            .resolve_rgba(&url, Some(&table))
            .expect("rgba decodes");
        let img2 = cache.resolve_rgba(&url, Some(&table)).expect("rgba cached");
        assert!(Arc::ptr_eq(&img1, &img2));
        assert_eq!(cache.rgba_decode_count(), 1);
        assert_eq!(cache.rgba_cached_bytes(), 8);

        // Replacing the bytes behind the same URL invalidates the cached Arc.
        let mut png4x3 = Vec::new();
        {
            let mut enc = diting_png::Encoder::new(&mut png4x3, 4, 3);
            enc.set_color(diting_png::ColorType::Rgba);
            enc.set_depth(diting_png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&[9u8; 4 * 3 * 4]).unwrap();
        }
        table.insert(url.clone(), Arc::new(png4x3));
        assert_eq!(cache.resolve_dimensions(&url, Some(&table)), Some((4, 3)));
        let img3 = cache.resolve_rgba(&url, Some(&table)).expect("new rgba");
        assert_eq!((img3.width, img3.height), (4, 3));
        assert!(!Arc::ptr_eq(&img1, &img3));

        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.rgba_cached_bytes(), 0);
    }

    #[test]
    fn persistent_image_cache_clear_rgba_preserves_dims_for_geometry_layouts() {
        let (png_bytes, _) = two_by_one_png();
        let mut table: HashMap<String, Arc<Vec<u8>>> = HashMap::new();
        let url = "https://example.test/banner.png".to_string();
        table.insert(url.clone(), Arc::new(png_bytes));

        let cache = PersistentImageCache::new();
        let img = cache
            .resolve_rgba(&url, Some(&table))
            .expect("rgba decodes");
        assert_eq!((img.width, img.height), (2, 1));
        assert!(cache.has_rgba());
        assert_eq!(cache.rgba_cached_bytes(), 8);
        assert_eq!(cache.dims_decode_count(), 0);

        // Tier 1 drops raw RGBA8 buffers while keeping lightweight dims warm.
        cache.clear_rgba();
        assert!(!cache.has_rgba());
        assert_eq!(cache.rgba_cached_bytes(), 0);
        assert!(
            !cache.is_empty(),
            "dims entry must remain for Tier 2 tracking and GeometryOnly reuse"
        );
        assert_eq!(cache.resolve_dimensions(&url, Some(&table)), Some((2, 1)));
        assert_eq!(
            cache.dims_decode_count(),
            0,
            "GeometryOnly after clear_rgba must hit cached dims without header re-decode"
        );
        assert_eq!(cache.rgba_cached_bytes(), 0);

        // Subsequent paint cleanly re-decodes from the still-cached compressed bytes.
        let img2 = cache
            .resolve_rgba(&url, Some(&table))
            .expect("rgba re-decodes cleanly");
        assert_eq!((img2.width, img2.height), (2, 1));
        assert!(cache.has_rgba());
        assert_eq!(cache.rgba_decode_count(), 2);

        // Tier 2 clears both dims and RGBA8 buffers.
        cache.clear();
        assert!(!cache.has_rgba());
        assert!(cache.is_empty());
    }

    #[test]
    fn decode_svg_bytes_and_data_urls_rasterize_pixels() {
        let svg = r#"<svg width="250" height="38" viewBox="0 0 250 38" xmlns="http://www.w3.org/2000/svg"><style>.r { fill: #e11d48; }</style><rect class="r" x="0" y="0" width="250" height="38"/></svg>"#;
        let b64 = base64::engine::general_purpose::STANDARD.encode(svg.as_bytes());
        let data_b64 = format!("data:image/svg+xml;base64,{b64}");

        assert_eq!(decode_data_url_dimensions(&data_b64), Some((250, 38)));
        let img = decode_data_url(&data_b64).expect("base64 svg data URL decodes");
        assert_eq!((img.width, img.height), (250, 38));
        assert!(img.has_pixels());
        // Center pixel must carry the styled #e11d48 fill (225, 29, 72, 255).
        let idx = (19 * 250 + 125) * 4;
        assert_eq!(&img.rgba[idx..idx + 4], &[0xe1, 0x1d, 0x48, 0xff]);

        // Percent-encoded UTF-8 SVG data URL.
        let data_utf8 = "data:image/svg+xml;utf8,%3Csvg%20width%3D%2220%22%20height%3D%2210%22%20viewBox%3D%220%200%2020%2010%22%3E%3Crect%20width%3D%2220%22%20height%3D%2210%22%20fill%3D%22%2310b981%22/%3E%3C/svg%3E";
        assert_eq!(decode_data_url_dimensions(data_utf8), Some((20, 10)));
        let img_utf8 = decode_data_url(data_utf8).expect("percent-encoded svg decodes");
        assert_eq!((img_utf8.width, img_utf8.height), (20, 10));
        let mid = (5 * 20 + 10) * 4;
        assert_eq!(&img_utf8.rgba[mid..mid + 4], &[0x10, 0xb9, 0x81, 0xff]);

        // Network-fetched SVG bytes decode through `decode_bytes`.
        let net_svg = decode_bytes(svg.as_bytes()).expect("raw svg bytes decode");
        assert_eq!((net_svg.width, net_svg.height), (250, 38));
        assert_eq!(&net_svg.rgba[idx..idx + 4], &[0xe1, 0x1d, 0x48, 0xff]);

        // HTML error pages containing an inline <svg> must NOT decode as SVG images.
        let html_404 =
            b"<!DOCTYPE html><html><body><svg width=\"16\" height=\"16\"></svg></body></html>";
        assert!(decode_bytes(html_404).is_none());

        // Non-PNG raster data URLs (e.g. data:image/jpeg;base64,...) decode via `decode_data_url`.
        let mut jpeg_bytes = Vec::new();
        encode_jpeg_rgb(&mut jpeg_bytes, &[40u8, 120, 200, 40, 120, 200], 2, 1, 90)
            .expect("jpeg encodes");
        let data_jpg = format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&jpeg_bytes)
        );
        assert_eq!(decode_data_url_dimensions(&data_jpg), Some((2, 1)));
        let jpg_img = decode_data_url(&data_jpg).expect("jpeg data URL decodes");
        assert_eq!((jpg_img.width, jpg_img.height), (2, 1));
        assert!(jpg_img.has_pixels());
    }

    #[test]
    fn wave_s_p1_16_svg_decode_rejects_non_image_data_url_and_caps_raster_under_32mib() {
        // Non-image MIME data URL carrying an `<svg>` payload must be rejected.
        let bad = "data:text/html;utf8,%3Csvg%20width%3D%2220%22%20height%3D%2210%22%3E%3C/svg%3E";
        assert!(
            decode_data_url(bad).is_none(),
            "decode_data_url must reject non-image MIME types"
        );

        // Large 4000x4000 SVG (16MP = 64 MiB naive) must scale down to <= 32 MiB
        // (MAX_PERSISTENT_RGBA_BYTES) and preserve host CSS @property TLS.
        let huge_svg = br#"<svg width="4000" height="4000"><style>@property --inner { syntax: "<color>"; inherits: false; initial-value: red; }</style><rect width="4000" height="4000" fill="blue"/></svg>"#;
        let host_props = vec![(
            "--host-token".to_string(),
            "<color>".to_string(),
            false,
            Some("rgb(1, 2, 3)".to_string()),
        )];
        diting_css::props::with_session_props(None, &host_props, || {
            let img = decode_svg_bytes(huge_svg).expect("huge svg rasterizes bounded");
            assert!(
                img.rgba.len() <= MAX_PERSISTENT_RGBA_BYTES,
                "rasterized SVG ({} bytes) must fit inside MAX_PERSISTENT_RGBA_BYTES",
                img.rgba.len()
            );
            let host_val = diting_css::props::initial_with_fonts(
                "--host-token",
                &diting_css::FontCtx::default(),
            );
            assert!(
                host_val.is_some(),
                "decode_svg_bytes must not wipe host @property thread-local registry"
            );
        });
    }

    #[test]
    fn decoded_image_content_id_is_monotonic_and_preserved_on_clone() {
        let dims = DecodedImage::dimensions_only(16, 16);
        assert_eq!(dims.content_id(), 0);
        assert!(!dims.has_pixels());

        let img1 = DecodedImage::new(1, 1, vec![255, 0, 0, 255]);
        let img1_clone = img1.clone();
        let img2 = DecodedImage::new(1, 1, vec![255, 0, 0, 255]);
        assert!(img1.content_id() >= 1);
        assert_eq!(img1.content_id(), img1_clone.content_id());
        assert!(img2.content_id() > img1.content_id());
    }

    #[test]
    fn decoded_image_try_update_in_place_reuses_unique_buffer_and_rejects_shared_or_resized() {
        let mut img = DecodedImage::new(2, 2, vec![10u8; 16]);
        let ptr_before = img.rgba.as_ptr();
        let id_before = img.content_id();

        let next_pixels = vec![42u8; 16];
        assert!(img.try_update_in_place(2, 2, &next_pixels));
        assert_eq!(
            img.rgba.as_ptr(),
            ptr_before,
            "unique owner must overwrite backing Vec in place without reallocating"
        );
        assert_eq!(&*img.rgba, &next_pixels);
        let id_after = img.content_id();
        assert!(id_after > id_before, "content_id must bump monotonically");

        // Mismatched dimensions or byte length return false and leave pixels/id untouched.
        assert!(!img.try_update_in_place(4, 1, &[99u8; 16]));
        assert!(!img.try_update_in_place(2, 2, &[99u8; 12]));
        assert_eq!(img.content_id(), id_after);
        assert_eq!(&*img.rgba, &next_pixels);

        // Shared Arc clone must fail in-place update without mutating bytes or content_id.
        let shared = img.clone();
        assert!(!img.try_update_in_place(2, 2, &[77u8; 16]));
        assert_eq!(img.content_id(), id_after);
        assert_eq!(&*img.rgba, &next_pixels);
        assert_eq!(&*shared.rgba, &next_pixels);

        // Once the clone drops, uniqueness is restored and in-place update works again.
        drop(shared);
        let final_pixels = vec![88u8; 16];
        assert!(img.try_update_in_place(2, 2, &final_pixels));
        assert_eq!(img.rgba.as_ptr(), ptr_before);
        assert_eq!(&*img.rgba, &final_pixels);
        assert!(img.content_id() > id_after);
    }
}
