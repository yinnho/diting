//! Native DOM wrapper table (`DomWrapperTable`), V8 internal-field accessors,
//! and zero-JS-constructor private allocators.
//!
//! Layout on every native DOM wrapper (`internal_field_count() >= 2`):
//! - `InternalField(0)`: `nid` (`i32`, generational `NodeId` raw value).
//! - `InternalField(1)`: `DOM_BRAND_MAGIC | DOM_BRAND_NODE | <subtype flags>`.
//!
//! Generational safety: `NodeId` is `[7 bits generation][24 bits slot]`. The
//! dense table indexes by `slot_idx = (nid as usize) & 0x00FF_FFFF` (capped at
//! `DENSE_SLOT_CAP`) and verifies `stored_nid == nid` on every read/update so a
//! recycled arena slot can never alias a stale wrapper.

mod creation_realm;
mod html_tag_phf;
mod table;
mod table_gc;
pub(crate) use creation_realm::*;
pub(crate) use html_tag_phf::*;
pub(crate) use table::iframe_fast::*;
pub use table::mark_win_self_override;
pub(crate) use table::*;
pub(crate) use table_gc::*;

use v8::{FunctionCallbackInfo, Local};

use crate::webidl::core::dispatch::unwrap_platform_proxy;

type RawCb = unsafe extern "C" fn(*const FunctionCallbackInfo);

/// Zero-GC, zero-`PinScope` ASCII reader for 1-byte V8 strings (including
/// `ConsString`s such as `'card item-' + i`): copies directly via
/// `write_one_byte_v2` without flattening on the V8 heap. Returns `None` for
/// two-byte, non-ASCII, or `> buf.len()` strings so callers fall back cleanly.
#[inline]
pub(crate) fn v8_str_ascii_fast<'b>(
    isolate: &v8::Isolate,
    s: Local<'_, v8::String>,
    buf: &'b mut [u8],
) -> Option<&'b str> {
    if !s.is_onebyte() {
        return None;
    }
    let len = s.length();
    if len > buf.len() {
        return None;
    }
    if len == 0 {
        return Some("");
    }
    s.write_one_byte_v2(isolate, 0, &mut buf[..len], v8::WriteFlags::empty());
    let slice = &buf[..len];
    if slice.is_ascii() {
        std::str::from_utf8(slice).ok()
    } else {
        None
    }
}

/// Re-entrancy-safe pooled `String` for large V8 strings (e.g. `innerHTML`),
/// eliminating repeated heap allocations across 20 KB+ template writes via
/// `v8::String::write_utf8_into` (single-pass `ValueView`, zero `utf8_length` FFI).
pub(crate) struct PooledV8Str(String);

static ANY_DETACHED_XML_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

struct DetachedXmlSet(std::collections::HashSet<u64>);

impl Drop for DetachedXmlSet {
    fn drop(&mut self) {
        let n = self.0.len();
        if n > 0 {
            ANY_DETACHED_XML_COUNT.fetch_sub(n, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

thread_local! {
    static V8_STR_UTF8_POOL: std::cell::RefCell<String> =
        const { std::cell::RefCell::new(String::new()) };
    static DETACHED_XML_TREES: std::cell::RefCell<DetachedXmlSet> =
        std::cell::RefCell::new(DetachedXmlSet(std::collections::HashSet::new()));
}

impl PooledV8Str {
    #[inline]
    pub(crate) fn read(scope: &mut v8::PinScope<'_, '_>, s: Local<'_, v8::String>) -> Self {
        let mut buf = V8_STR_UTF8_POOL
            .try_with(|c| {
                c.try_borrow_mut()
                    .map(|mut v| std::mem::take(&mut *v))
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        s.write_utf8_into(scope, &mut buf);
        Self(buf)
    }
}

impl std::ops::Deref for PooledV8Str {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        &self.0
    }
}

impl Drop for PooledV8Str {
    fn drop(&mut self) {
        if self.0.capacity() <= 262_144 {
            let mut s = std::mem::take(&mut self.0);
            s.clear();
            let _ = V8_STR_UTF8_POOL.try_with(|c| {
                if let Ok(mut slot) = c.try_borrow_mut() {
                    *slot = s;
                }
            });
        }
    }
}

#[inline(always)]
pub(crate) fn any_detached_xml_on_thread() -> bool {
    ANY_DETACHED_XML_COUNT.load(std::sync::atomic::Ordering::Relaxed) != 0
}

#[inline]
pub(crate) fn tree_has_detached_xml(tree_id: u64) -> bool {
    DETACHED_XML_TREES.with(|s| s.borrow().0.contains(&tree_id))
}

pub(crate) fn mark_tree_detached_xml(tree_id: u64) {
    let inserted = DETACHED_XML_TREES.with(|s| s.borrow_mut().0.insert(tree_id));
    if inserted {
        ANY_DETACHED_XML_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

pub(crate) fn clear_tree_detached_xml(tree_id: u64) {
    let removed = DETACHED_XML_TREES.with(|s| s.borrow_mut().0.remove(&tree_id));
    if removed {
        ANY_DETACHED_XML_COUNT.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Tie a `CanvasRenderingContext2D` native backing entry (`C2D_NATIVE[c2d_id]`)
/// to `ctx`'s V8 GC lifetime via the realm's `DomWrapperTable::c2d_weaks` (so
/// `SharedIsolate` teardown safely cancels all weak handles before isolate drop).
pub(crate) fn register_c2d_weak(
    scope: &mut v8::PinScope<'_, '_>,
    c2d_id: u64,
    ctx: Local<'_, v8::Object>,
) {
    if c2d_id == 0 {
        return;
    }
    let _ = table::with_wrappers_ref_mut(scope, |scope, tbl| {
        let mut t = tbl.borrow_mut();
        if t.c2d_weaks.contains_key(&c2d_id) {
            return;
        }
        let pg = std::rc::Rc::clone(&t.pending_gc);
        let weak = v8::Weak::with_guaranteed_finalizer(
            scope,
            ctx,
            Box::new(move || {
                diting_runtime::op_reg::guard_v8_boundary((), || {
                    crate::webidl::canvas::canvas2d_raster::enqueue_dead_c2d_id(c2d_id);
                    pg.flag.set(true);
                    pg.auto_drain_ready.set(true);
                });
            }),
        );
        t.c2d_weaks.insert(c2d_id, weak);
    });
}

/// Drain any GC-collected `c2d_id`s from `C2D_NATIVE` and this realm's `c2d_weaks`.
pub(crate) fn drain_dead_c2d_native_for_scope(scope: &v8::PinScope<'_, '_>) {
    let dead = crate::webidl::canvas::canvas2d_raster::take_dead_c2d_ids();
    if dead.is_empty() {
        return;
    }
    crate::webidl::canvas::canvas2d_raster::remove_c2d_native_batch(&dead);
    let _ = table::with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        for id in dead {
            t.c2d_weaks.remove(&id);
        }
    });
}

pub(crate) struct InClickGuard {
    fp: std::rc::Rc<table::IsolateFastPtrs>,
    nid: i32,
}

impl Drop for InClickGuard {
    fn drop(&mut self) {
        if let Ok(mut nids) = self.fp.in_click_nids.try_borrow_mut()
            && let Some(pos) = nids.iter().rposition(|&v| v == self.nid)
        {
            nids.swap_remove(pos);
        }
    }
}

pub(crate) fn try_push_in_click(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
) -> Option<InClickGuard> {
    let fp = table::with_wrappers_ref(scope, |tbl| std::rc::Rc::clone(&tbl.borrow().fast_ptrs))?;
    let mut nids = fp.in_click_nids.borrow_mut();
    if nids.contains(&nid) {
        return None;
    }
    nids.push(nid);
    drop(nids);
    Some(InClickGuard { fp, nid })
}

#[inline]
pub(crate) fn has_surrogate_attrs_by_addr(addr: usize) -> bool {
    crate::realm_state::with_active_realm_addr(addr, |st| {
        st.dom_wrappers.borrow().has_surrogate_attrs
    })
    .unwrap_or(true)
}

/// Reset sticky custom-element bind latch once no custom elements remain after iframe teardown.
pub(crate) fn reset_ce_binds_ever(scope: &v8::PinScope<'_, '_>) {
    let _ = table::with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        t.ce_binds_ever = false;
        t.fast_ptrs.clear_flag(table::FP_CE_BINDS);
    });
}

/// Reset sticky capture-listener latch when no capture listeners remain after iframe teardown.
#[allow(dead_code)] // Wired by iframe teardown (Track 4D / integration).
pub(crate) fn reset_capture_listeners_flag(scope: &v8::PinScope<'_, '_>) {
    let _ = table::with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        t.has_capture_listeners = false;
        t.fast_ptrs.clear_flag(table::FP_HAS_CAPTURE);
    });
}

/// Reset sticky surrogate-attribute latch when no surrogate attributes remain after iframe teardown.
#[allow(dead_code)] // Wired by iframe teardown (Track 4D / integration).
pub(crate) fn reset_surrogate_attrs_flag(scope: &v8::PinScope<'_, '_>) {
    let _ = table::with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        t.has_surrogate_attrs = false;
        t.fast_ptrs.clear_flag(table::FP_HAS_SURROGATE);
    });
}

/// Downgrade sticky foreign-document / XML latches on iframe teardown once no
/// live non-HTML/XML or detached non-iframe documents remain in the realm.
#[allow(dead_code)] // Wired by iframe teardown (Track 4D / integration).
pub(crate) fn reset_foreign_doc_flags_on_iframe_teardown(
    scope: &v8::PinScope<'_, '_>,
    has_live_non_html_docs: bool,
    has_live_detached_non_iframe_docs: bool,
) {
    if !has_live_non_html_docs
        && let Some(tree_id) = table::with_fast_dom_tree(scope, |h| h.0.tree_id())
    {
        clear_tree_detached_xml(tree_id);
    }
    let _ = table::with_wrappers_ref(scope, |tbl| {
        let mut t = tbl.borrow_mut();
        if !has_live_non_html_docs {
            t.has_non_html_doc = false;
        }
        if !has_live_non_html_docs && !has_live_detached_non_iframe_docs {
            let next = i8::from(!t.iframe_roots.is_empty());
            if t.foreign_doc_state > next {
                t.foreign_doc_state = next;
                t.fast_ptrs.foreign_doc_state.set(next);
            }
        }
    });
}

pub(crate) const HTML_HAS_IMG: u16 = 1 << 0;
pub(crate) const HTML_HAS_IFRAME: u16 = 1 << 1;
pub(crate) const HTML_HAS_LINK: u16 = 1 << 2;
pub(crate) const HTML_HAS_STYLE: u16 = 1 << 3;
pub(crate) const HTML_HAS_SCRIPT: u16 = 1 << 4;
pub(crate) const HTML_HAS_DETAILS: u16 = 1 << 5;
pub(crate) const HTML_HAS_INPUT: u16 = 1 << 6;
pub(crate) const HTML_HAS_SELECT_OPT: u16 = 1 << 7;
pub(crate) const HTML_HAS_TEMPLATE: u16 = 1 << 8;
pub(crate) const HTML_HAS_ANY_TAG: u16 = 1 << 9;
pub(crate) const HTML_HAS_CUSTOM_ELEM: u16 = 1 << 10;
pub(crate) const HTML_HAS_RADIO_INPUT: u16 = 1 << 11;
pub(crate) const HTML_HAS_STYLE_ATTR: u16 = 1 << 12;

/// True iff `haystack` contains ASCII-case-insensitive `needle` (all lowercase ASCII).
#[inline]
pub(crate) fn bytes_contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    let nlen = needle.len();
    if nlen == 0 || haystack.len() < nlen {
        return false;
    }
    let first = needle[0] | 0x20;
    let last = haystack.len() - nlen;
    let mut i = 0usize;
    while i <= last {
        if (haystack[i] | 0x20) == first && haystack[i..i + nlen].eq_ignore_ascii_case(needle) {
            return true;
        }
        i += 1;
    }
    false
}

/// Conservative check for a customized built-in `is="..."` attribute in HTML bytes.
#[inline]
pub(crate) fn bytes_may_have_is_attr(bytes: &[u8]) -> bool {
    let len = bytes.len();
    let mut i = 1usize;
    while i + 2 < len {
        if (bytes[i] | 0x20) == b'i'
            && (bytes[i + 1] | 0x20) == b's'
            && matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C' | b'/')
        {
            let mut j = i + 2;
            while j < len && matches!(bytes[j], b' ' | b'\t' | b'\n' | b'\r' | b'\x0C') {
                j += 1;
            }
            if j < len && bytes[j] == b'=' {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Fast SIMD/SWAR byte search starting at `start` (16 bytes/iter via aarch64
/// NEON, 8 bytes/iter via portable `u64` SWAR elsewhere).
#[inline]
fn find_byte_fast(bytes: &[u8], start: usize, needle: u8) -> Option<usize> {
    let len = bytes.len();
    let mut i = start;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vceqq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vmaxvq_u8, vreinterpret_u64_u8,
            vreinterpretq_u16_u8, vshrn_n_u16,
        };
        // SAFETY: NEON is mandatory on aarch64; `i + 16 <= len` bounds every load.
        unsafe {
            let vneedle = vdupq_n_u8(needle);
            let ptr = bytes.as_ptr();
            while i + 16 <= len {
                let chunk = vld1q_u8(ptr.add(i));
                let cmp = vceqq_u8(chunk, vneedle);
                if vmaxvq_u8(cmp) != 0 {
                    let narrow = vshrn_n_u16::<4>(vreinterpretq_u16_u8(cmp));
                    let mask = vget_lane_u64::<0>(vreinterpret_u64_u8(narrow));
                    return Some(i + (mask.trailing_zeros() >> 2) as usize);
                }
                i += 16;
            }
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        const LO: u64 = 0x0101_0101_0101_0101;
        const HI: u64 = 0x8080_8080_8080_8080;
        let splat = u64::from(needle) * LO;
        while i + 8 <= len {
            let word = u64::from_le_bytes([
                bytes[i],
                bytes[i + 1],
                bytes[i + 2],
                bytes[i + 3],
                bytes[i + 4],
                bytes[i + 5],
                bytes[i + 6],
                bytes[i + 7],
            ]);
            let x = word ^ splat;
            let m = x.wrapping_sub(LO) & !x & HI;
            if m != 0 {
                return Some(i + (m.trailing_zeros() >> 3) as usize);
            }
            i += 8;
        }
    }
    while i < len {
        if bytes[i] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Fast SIMD/SWAR ASCII case-insensitive detector for `"style"` (non-tag-name
/// occurrences, i.e. not preceded by `'<'`, conservatively catching inline
/// `style="..."` attributes without per-byte branching over text/attributes).
#[inline]
fn has_ascii_ci_style_attr(bytes: &[u8]) -> bool {
    let len = bytes.len();
    if len < 5 {
        return false;
    }
    let mut i = 0usize;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vandq_u8, vceqq_u8, vdupq_n_u8, vget_lane_u64, vld1q_u8, vmaxvq_u8, vorrq_u8,
            vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16,
        };
        // SAFETY: NEON is mandatory on aarch64; `i + 20 <= len` guarantees
        // `i`, `i+1`, `i+2` 16-byte loads and `i + k + 4 < len` all stay in bounds.
        unsafe {
            let v20 = vdupq_n_u8(0x20);
            let vs = vdupq_n_u8(b's');
            let vt = vdupq_n_u8(b't');
            let vy = vdupq_n_u8(b'y');
            let ptr = bytes.as_ptr();
            while i + 20 <= len {
                let v0 = vorrq_u8(vld1q_u8(ptr.add(i)), v20);
                let v1 = vorrq_u8(vld1q_u8(ptr.add(i + 1)), v20);
                let m01 = vandq_u8(vceqq_u8(v0, vs), vceqq_u8(v1, vt));
                if vmaxvq_u8(m01) != 0 {
                    let v2 = vorrq_u8(vld1q_u8(ptr.add(i + 2)), v20);
                    let m012 = vandq_u8(m01, vceqq_u8(v2, vy));
                    if vmaxvq_u8(m012) != 0 {
                        let narrow = vshrn_n_u16::<4>(vreinterpretq_u16_u8(m012));
                        let mut mask = vget_lane_u64::<0>(vreinterpret_u64_u8(narrow));
                        while mask != 0 {
                            let lane = (mask.trailing_zeros() >> 2) as usize;
                            let pos = i + lane;
                            if (pos == 0 || bytes[pos - 1] != b'<')
                                && (bytes[pos + 3] | 0x20) == b'l'
                                && (bytes[pos + 4] | 0x20) == b'e'
                            {
                                return true;
                            }
                            mask &= !(0xFu64 << (lane * 4));
                        }
                    }
                }
                i += 16;
            }
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        const LO: u64 = 0x0101_0101_0101_0101;
        const HI: u64 = 0x8080_8080_8080_8080;
        const S_MASK: u64 = 0x7373_7373_7373_7373;
        const T_MASK: u64 = 0x7474_7474_7474_7474;
        const C20: u64 = 0x2020_2020_2020_2020;
        let load_le = |off: usize| -> u64 {
            u64::from_le_bytes([
                bytes[off],
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
                bytes[off + 4],
                bytes[off + 5],
                bytes[off + 6],
                bytes[off + 7],
            ])
        };
        while i + 12 <= len {
            let w0 = (load_le(i) | C20) ^ S_MASK;
            let ms = w0.wrapping_sub(LO) & !w0 & HI;
            if ms != 0 {
                let w1 = (load_le(i + 1) | C20) ^ T_MASK;
                let mt = w1.wrapping_sub(LO) & !w1 & HI;
                let mut m = ms & mt;
                while m != 0 {
                    let lane = (m.trailing_zeros() >> 3) as usize;
                    let pos = i + lane;
                    if (pos == 0 || bytes[pos - 1] != b'<')
                        && (bytes[pos + 2] | 0x20) == b'y'
                        && (bytes[pos + 3] | 0x20) == b'l'
                        && (bytes[pos + 4] | 0x20) == b'e'
                    {
                        return true;
                    }
                    m &= m - 1;
                }
            }
            i += 8;
        }
    }
    let last = len - 5;
    while i <= last {
        if (bytes[i] | 0x20) == b's'
            && (i == 0 || bytes[i - 1] != b'<')
            && (bytes[i + 1] | 0x20) == b't'
            && (bytes[i + 2] | 0x20) == b'y'
            && (bytes[i + 3] | 0x20) == b'l'
            && (bytes[i + 4] | 0x20) == b'e'
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Single-pass zero-allocation ASCII-CI tag scanner over raw `innerHTML` bytes
/// so plain markup (`<div>`, `<span>`, `<a>`, `<li>`, `<p>`, ...) skips all
/// specialized post-parse JS global hooks and `querySelectorAll` sweeps.
pub(crate) fn scan_inner_html_flags(bytes: &[u8]) -> u16 {
    let mut flags = 0u16;
    let len = bytes.len();
    let mut i = 0usize;
    while let Some(lt) = find_byte_fast(bytes, i, b'<') {
        i = lt + 1;
        if i >= len {
            break;
        }
        let b = bytes[i];
        if !b.is_ascii_alphabetic() {
            continue;
        }
        flags |= HTML_HAS_ANY_TAG;
        let start = i;
        let mut has_hyphen = false;
        i += 1;
        while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-') {
            if bytes[i] == b'-' {
                has_hyphen = true;
            }
            i += 1;
        }
        if has_hyphen {
            flags |= HTML_HAS_CUSTOM_ELEM;
        }
        let tag = &bytes[start..i];
        match tag.len() {
            0..=2 => {}
            3 if tag.eq_ignore_ascii_case(b"img") => flags |= HTML_HAS_IMG,
            4 if tag.eq_ignore_ascii_case(b"link") => flags |= HTML_HAS_LINK,
            5 => {
                if tag.eq_ignore_ascii_case(b"style") {
                    flags |= HTML_HAS_STYLE;
                } else if tag.eq_ignore_ascii_case(b"input") {
                    flags |= HTML_HAS_INPUT;
                    if (flags & HTML_HAS_RADIO_INPUT) == 0 {
                        let attr_start = i;
                        let mut quote = 0u8;
                        while i < len {
                            let c = bytes[i];
                            if quote != 0 {
                                if c == quote {
                                    quote = 0;
                                }
                            } else if c == b'"' || c == b'\'' {
                                quote = c;
                            } else if c == b'>' {
                                break;
                            }
                            i += 1;
                        }
                        if bytes_contains_ascii_ci(&bytes[attr_start..i], b"radio") {
                            flags |= HTML_HAS_RADIO_INPUT;
                        }
                    }
                } else if tag.eq_ignore_ascii_case(b"frame") {
                    flags |= HTML_HAS_IFRAME;
                }
            }
            6 => {
                if tag.eq_ignore_ascii_case(b"iframe") {
                    flags |= HTML_HAS_IFRAME;
                } else if tag.eq_ignore_ascii_case(b"script") {
                    flags |= HTML_HAS_SCRIPT;
                } else if tag.eq_ignore_ascii_case(b"select") || tag.eq_ignore_ascii_case(b"option")
                {
                    flags |= HTML_HAS_SELECT_OPT;
                }
            }
            7 if tag.eq_ignore_ascii_case(b"details") => flags |= HTML_HAS_DETAILS,
            8 if tag.eq_ignore_ascii_case(b"template") => flags |= HTML_HAS_TEMPLATE,
            15 if tag.eq_ignore_ascii_case(b"selectedcontent") => flags |= HTML_HAS_SELECT_OPT,
            _ => {}
        }
    }
    if (flags & HTML_HAS_STYLE_ATTR) == 0 && has_ascii_ci_style_attr(bytes) {
        flags |= HTML_HAS_STYLE_ATTR;
    }
    flags
}

/// High-byte magic tag in `InternalField(1)` that fits in a signed 31-bit V8
/// Smi (`<= 0x3FFF_FFFF`) and is disjoint from WebIDL `dispatch.rs` brand IDs,
/// `URLPattern`, and geometry objects.
pub const DOM_BRAND_MAGIC: i32 = 0x2A00_0000;
pub const DOM_BRAND_MAGIC_MASK: i32 = 0x3F00_0000;

/// Unique internal-field count reserved exclusively for native 48-bit packed
/// DOM wrappers created by private Rust `ObjectTemplate`s / `cb_dom_alloc`.
/// No other object in the runtime uses count 3 (`2` = WebIDL/legacy DOM ctors,
/// `4` = `DOMException`, `5` = `DOMQuad`/`DOMRect`/`DOMPoint`/`QuotaExceededError`,
/// `7` = native live `NodeList`, `18` = `DOMMatrix`).
pub(crate) const DOM_PACKED_FIELD_COUNT: usize = 3;
/// Exclusive internal-field count reserved for native live `NodeList` wrappers
/// (`live_collections.rs`), which store an aligned-pointer packed integer in
/// slot 1 using `DOM_PTR_TAG`. Must stay disjoint from `DOM_PACKED_FIELD_COUNT`
/// and every other native/WebIDL interface's `internal_fields`.
pub(crate) const NL_PACKED_FIELD_COUNT: usize = 7;
/// Exclusive internal-field count reserved for native live `HTMLCollection`
/// wrappers (`live_collections_native.rs`), storing packed metadata in slot 1
/// and aligned-pointer cache stamps in slots 5..=7 using `DOM_PTR_TAG`.
pub(crate) const HC_PACKED_FIELD_COUNT: usize = 8;
/// External-pointer tag (`0 <= tag <= V8_EMBEDDER_DATA_TAG_COUNT - 1`) for
/// `set_aligned_pointer_in_internal_field` / `get_aligned_pointer_from_internal_field`.
pub(crate) const DOM_PTR_TAG: u16 = 0;
/// 3-bit non-zero magic in bits `45..=47` of the 48-bit aligned pointer payload
/// (bits `48..=63` are strictly zero to satisfy V8's `kExternalPointerPayloadMask`).
const DOM_PACKED_MAGIC: usize = 0b101;
const DOM_PACKED_HAS_NID_BIT: usize = 1 << 44;

pub const DOM_BRAND_NODE: i32 = 1 << 0;
pub const DOM_BRAND_ELEMENT: i32 = 1 << 1;
pub const DOM_BRAND_HTML: i32 = 1 << 2;
pub const DOM_BRAND_SVG: i32 = 1 << 3;
pub const DOM_BRAND_MATHML: i32 = 1 << 4;
pub const DOM_BRAND_TEXT: i32 = 1 << 5;
pub const DOM_BRAND_COMMENT: i32 = 1 << 6;
pub const DOM_BRAND_DOCUMENT: i32 = 1 << 7;
pub const DOM_BRAND_FRAGMENT: i32 = 1 << 8;
pub const DOM_BRAND_SHADOW_ROOT: i32 = 1 << 9;
pub const DOM_BRAND_DOCTYPE: i32 = 1 << 10;
pub const DOM_BRAND_PI: i32 = 1 << 11;
pub const DOM_BRAND_CDATA: i32 = 1 << 12;
pub const DOM_BRAND_ATTR: i32 = 1 << 13;

/// Bits `14..=21` of `InternalField(1)` pack a `KNOWN_HTML_TAG_ID` (`1..=111`,
/// `0` = unknown/non-HTML/prefixed) for zero-`LayoutStyleHost` `tagName`, `nodeName`,
/// `localName`, and special-tag (`<script>`/`<style>`/`<input>`) checks.
pub const DOM_TAG_ID_SHIFT: i32 = 14;
pub const DOM_TAG_ID_MASK: i32 = 0xFF << DOM_TAG_ID_SHIFT;

pub(crate) const HTML_TAG_INPUT: u8 = 9;
pub(crate) const HTML_TAG_FORM: u8 = 11;
pub(crate) const HTML_TAG_SELECT: u8 = 12;
pub(crate) const HTML_TAG_TEXTAREA: u8 = 15;
pub(crate) const HTML_TAG_SCRIPT: u8 = 17;
pub(crate) const HTML_TAG_STYLE: u8 = 18;
pub(crate) const HTML_TAG_LINK: u8 = 19;
pub(crate) const HTML_TAG_HEAD: u8 = 21;
pub(crate) const HTML_TAG_TEMPLATE: u8 = 26;
pub(crate) const HTML_TAG_IFRAME: u8 = 28;

macro_rules! define_known_html_tags {
    ($(($id:expr, $lo:literal, $up:literal)),* $(,)?) => {
        pub(super) const KNOWN_HTML_TAGS: &[(&str, &str)] = &[$(($lo, $up)),*];

        /// Map an exact lowercase ASCII HTML element local name (no prefix) to its
        /// 1-based `KNOWN_HTML_TAG_ID` (`0` if unknown / uppercase / prefixed).
        #[inline(always)]
        pub(crate) fn known_html_tag_id(lower: &str) -> u8 {
            html_tag_phf::lookup(lower)
        }
    };
}

define_known_html_tags!(
    (1, "div", "DIV"),
    (2, "span", "SPAN"),
    (3, "p", "P"),
    (4, "a", "A"),
    (5, "li", "LI"),
    (6, "ul", "UL"),
    (7, "ol", "OL"),
    (8, "img", "IMG"),
    (9, "input", "INPUT"),
    (10, "button", "BUTTON"),
    (11, "form", "FORM"),
    (12, "select", "SELECT"),
    (13, "option", "OPTION"),
    (14, "optgroup", "OPTGROUP"),
    (15, "textarea", "TEXTAREA"),
    (16, "label", "LABEL"),
    (17, "script", "SCRIPT"),
    (18, "style", "STYLE"),
    (19, "link", "LINK"),
    (20, "meta", "META"),
    (21, "head", "HEAD"),
    (22, "body", "BODY"),
    (23, "html", "HTML"),
    (24, "title", "TITLE"),
    (25, "base", "BASE"),
    (26, "template", "TEMPLATE"),
    (27, "slot", "SLOT"),
    (28, "iframe", "IFRAME"),
    (29, "frame", "FRAME"),
    (30, "dialog", "DIALOG"),
    (31, "details", "DETAILS"),
    (32, "video", "VIDEO"),
    (33, "audio", "AUDIO"),
    (34, "source", "SOURCE"),
    (35, "track", "TRACK"),
    (36, "canvas", "CANVAS"),
    (37, "area", "AREA"),
    (38, "table", "TABLE"),
    (39, "tr", "TR"),
    (40, "td", "TD"),
    (41, "th", "TH"),
    (42, "tbody", "TBODY"),
    (43, "thead", "THEAD"),
    (44, "tfoot", "TFOOT"),
    (45, "caption", "CAPTION"),
    (46, "col", "COL"),
    (47, "colgroup", "COLGROUP"),
    (48, "section", "SECTION"),
    (49, "header", "HEADER"),
    (50, "footer", "FOOTER"),
    (51, "nav", "NAV"),
    (52, "main", "MAIN"),
    (53, "article", "ARTICLE"),
    (54, "aside", "ASIDE"),
    (55, "h1", "H1"),
    (56, "h2", "H2"),
    (57, "h3", "H3"),
    (58, "h4", "H4"),
    (59, "h5", "H5"),
    (60, "h6", "H6"),
    (61, "br", "BR"),
    (62, "hr", "HR"),
    (63, "strong", "STRONG"),
    (64, "em", "EM"),
    (65, "b", "B"),
    (66, "i", "I"),
    (67, "u", "U"),
    (68, "s", "S"),
    (69, "small", "SMALL"),
    (70, "sub", "SUB"),
    (71, "sup", "SUP"),
    (72, "pre", "PRE"),
    (73, "code", "CODE"),
    (74, "blockquote", "BLOCKQUOTE"),
    (75, "figure", "FIGURE"),
    (76, "figcaption", "FIGCAPTION"),
    (77, "dl", "DL"),
    (78, "dt", "DT"),
    (79, "dd", "DD"),
    (80, "fieldset", "FIELDSET"),
    (81, "legend", "LEGEND"),
    (82, "output", "OUTPUT"),
    (83, "object", "OBJECT"),
    (84, "embed", "EMBED"),
    (85, "picture", "PICTURE"),
    (86, "summary", "SUMMARY"),
    (87, "time", "TIME"),
    (88, "mark", "MARK"),
    (89, "progress", "PROGRESS"),
    (90, "meter", "METER"),
    (91, "datalist", "DATALIST"),
    (92, "map", "MAP"),
    (93, "noscript", "NOSCRIPT"),
    (94, "ins", "INS"),
    (95, "del", "DEL"),
    (96, "abbr", "ABBR"),
    (97, "cite", "CITE"),
    (98, "dfn", "DFN"),
    (99, "kbd", "KBD"),
    (100, "q", "Q"),
    (101, "samp", "SAMP"),
    (102, "var", "VAR"),
    (103, "wbr", "WBR"),
    (104, "bdi", "BDI"),
    (105, "bdo", "BDO"),
    (106, "data", "DATA"),
    (107, "address", "ADDRESS"),
    (108, "hgroup", "HGROUP"),
    (109, "search", "SEARCH"),
    (110, "menu", "MENU"),
    (111, "frameset", "FRAMESET"),
);

#[inline(always)]
pub fn html_tag_pair(tag_id: u8) -> Option<(&'static str, &'static str)> {
    (tag_id > 0)
        .then(|| KNOWN_HTML_TAGS.get((tag_id - 1) as usize).copied())
        .flatten()
}

#[inline(always)]
pub(crate) fn dom_brand_with_tag(brand: i32, tag_id: u8) -> i32 {
    (brand & !DOM_TAG_ID_MASK) | ((i32::from(tag_id)) << DOM_TAG_ID_SHIFT)
}

#[inline(always)]
pub(crate) fn dom_brand_tag_id(brand: i32) -> u8 {
    ((brand >> DOM_TAG_ID_SHIFT) & 0xFF) as u8
}

/// Derive DOM `Node.nodeType` directly from `InternalField(1)` brand flags
/// without touching `LayoutStyleHost` or `DomTree`. Returns `0` for untyped nodes.
#[inline(always)]
pub(crate) fn dom_brand_to_node_type(brand: i32) -> i32 {
    if (brand & DOM_BRAND_ELEMENT) != 0 {
        1
    } else if (brand & DOM_BRAND_CDATA) != 0 {
        4
    } else if (brand & DOM_BRAND_TEXT) != 0 {
        3
    } else if (brand & DOM_BRAND_COMMENT) != 0 {
        8
    } else if (brand & DOM_BRAND_DOCUMENT) != 0 {
        9
    } else if (brand & DOM_BRAND_DOCTYPE) != 0 {
        10
    } else if (brand & (DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT)) != 0 {
        11
    } else if (brand & DOM_BRAND_PI) != 0 {
        7
    } else if (brand & DOM_BRAND_ATTR) != 0 {
        2
    } else {
        0
    }
}

pub(crate) fn dom_wrapper_external_refs() -> [RawCb; 2] {
    [cb_dom_alloc, cb_plain_alloc]
}

#[inline]
pub(super) fn istr<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

#[inline]
fn dom_alloc_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::domAlloc");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn dom_alloc3_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::domAlloc3");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn plain_alloc_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting::plainAlloc");
    v8::Private::for_api(scope, Some(k))
}

// ============================================================================
// 48-bit aligned pointer packing & internal-field read/write helpers
// ============================================================================

const KIND_TO_BRAND: [i32; 16] = [
    DOM_BRAND_NODE,
    DOM_BRAND_NODE | DOM_BRAND_ELEMENT | DOM_BRAND_HTML,
    DOM_BRAND_NODE | DOM_BRAND_ELEMENT | DOM_BRAND_SVG,
    DOM_BRAND_NODE | DOM_BRAND_ELEMENT | DOM_BRAND_MATHML,
    DOM_BRAND_NODE | DOM_BRAND_ELEMENT,
    DOM_BRAND_NODE | DOM_BRAND_TEXT,
    DOM_BRAND_NODE | DOM_BRAND_TEXT | DOM_BRAND_CDATA,
    DOM_BRAND_NODE | DOM_BRAND_COMMENT,
    DOM_BRAND_NODE | DOM_BRAND_DOCUMENT,
    DOM_BRAND_NODE | DOM_BRAND_FRAGMENT,
    DOM_BRAND_NODE | DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT,
    DOM_BRAND_NODE | DOM_BRAND_DOCTYPE,
    DOM_BRAND_NODE | DOM_BRAND_PI,
    DOM_BRAND_NODE | DOM_BRAND_ATTR,
    DOM_BRAND_NODE,
    DOM_BRAND_NODE,
];

#[inline(always)]
fn dom_brand_to_kind(brand_flags: i32) -> usize {
    if (brand_flags & DOM_BRAND_ELEMENT) != 0 {
        if (brand_flags & DOM_BRAND_HTML) != 0 {
            1
        } else if (brand_flags & DOM_BRAND_SVG) != 0 {
            2
        } else if (brand_flags & DOM_BRAND_MATHML) != 0 {
            3
        } else {
            4
        }
    } else if (brand_flags & DOM_BRAND_CDATA) != 0 {
        6
    } else if (brand_flags & DOM_BRAND_TEXT) != 0 {
        5
    } else if (brand_flags & DOM_BRAND_COMMENT) != 0 {
        7
    } else if (brand_flags & DOM_BRAND_DOCUMENT) != 0 {
        8
    } else if (brand_flags & DOM_BRAND_SHADOW_ROOT) != 0 {
        10
    } else if (brand_flags & DOM_BRAND_FRAGMENT) != 0 {
        9
    } else if (brand_flags & DOM_BRAND_DOCTYPE) != 0 {
        11
    } else if (brand_flags & DOM_BRAND_PI) != 0 {
        12
    } else if (brand_flags & DOM_BRAND_ATTR) != 0 {
        13
    } else {
        0
    }
}

/// Pack `(nid_opt, brand_flags)` into a 48-bit 2-byte-aligned payload:
/// - bit `0`: `0` (aligned pointer tag)
/// - bits `1..=31`: `nid` (`u32`, bit 31 = 0)
/// - bits `32..=39`: `KNOWN_HTML_TAG_ID` (`u8`)
/// - bits `40..=43`: `kind` (`0..=13`, index into `KIND_TO_BRAND`)
/// - bit `44`: `has_nid` (`1` when `nid_opt` is `Some`)
/// - bits `45..=47`: `DOM_PACKED_MAGIC` (`0b101`), bits `48..=63` = `0`
#[inline(always)]
pub(crate) fn pack_dom_aligned(nid_opt: Option<i32>, brand_flags: i32) -> usize {
    let kind = dom_brand_to_kind(brand_flags);
    let tag_id = usize::from(dom_brand_tag_id(brand_flags));
    let (has_nid, nid_bits) = match nid_opt {
        Some(n) if n >= 0 => (DOM_PACKED_HAS_NID_BIT, ((n as u32) as usize) << 1),
        _ => (0, 0),
    };
    (DOM_PACKED_MAGIC << 45) | has_nid | (kind << 40) | (tag_id << 32) | nid_bits
}

#[inline(always)]
pub(crate) fn unpack_dom_aligned(packed: usize) -> Option<(Option<i32>, i32)> {
    if (packed >> 45) != DOM_PACKED_MAGIC {
        return None;
    }
    let kind = (packed >> 40) & 0x0F;
    let tag_id = ((packed >> 32) & 0xFF) as i32;
    let brand = KIND_TO_BRAND[kind] | (tag_id << DOM_TAG_ID_SHIFT);
    let nid = if (packed & DOM_PACKED_HAS_NID_BIT) != 0 {
        Some(((packed as u32) >> 1) as i32)
    } else {
        None
    };
    Some((nid, brand))
}

#[inline(always)]
pub(crate) fn stamp_dom_packed(obj: Local<'_, v8::Object>, nid_opt: Option<i32>, brand_flags: i32) {
    let packed = pack_dom_aligned(nid_opt, brand_flags);
    obj.set_aligned_pointer_in_internal_field(0, packed as *const std::ffi::c_void, DOM_PTR_TAG);
}

/// Read the packed aligned-pointer payload from `InternalField(0)` of a
/// 3-field DOM wrapper. Caller must check `internal_field_count() == DOM_PACKED_FIELD_COUNT`.
#[inline(always)]
fn read_dom_packed_field(obj: Local<'_, v8::Object>) -> usize {
    debug_assert_eq!(obj.internal_field_count(), DOM_PACKED_FIELD_COUNT);
    // SAFETY: Caller verified `internal_field_count() == DOM_PACKED_FIELD_COUNT`;
    // every 3-field DOM wrapper stores a `DOM_PTR_TAG`-tagged aligned pointer in
    // slot 0 via `stamp_dom_packed`, and `unpack_dom_aligned` checks `DOM_PACKED_MAGIC`.
    unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) as usize }
}

/// Zero-`PinScope` 2-FFI fast path reading `(nid, brand)` from a packed 3-field
/// native DOM wrapper. Returns `None` for non-packed objects, proxies (`count == 0`),
/// legacy 2-field wrappers, or `Attr` (`has_nid == 0`).
#[inline(always)]
pub(crate) fn dom_node_nid_and_brand_fast(obj: Local<'_, v8::Object>) -> Option<(i32, i32)> {
    if obj.internal_field_count() != DOM_PACKED_FIELD_COUNT {
        return None;
    }
    let packed = read_dom_packed_field(obj);
    let (nid_opt, brand) = unpack_dom_aligned(packed)?;
    Some((nid_opt?, brand))
}

/// Zero-`PinScope` 2-FFI fast path reading `brand` from a packed 3-field DOM wrapper.
#[inline(always)]
pub(crate) fn dom_node_brand_fast(obj: Local<'_, v8::Object>) -> Option<i32> {
    if obj.internal_field_count() != DOM_PACKED_FIELD_COUNT {
        return None;
    }
    let packed = read_dom_packed_field(obj);
    unpack_dom_aligned(packed).map(|(_, brand)| brand)
}

/// Stamp `nid` and `brand_flags` onto a native DOM wrapper object (either a
/// packed 3-field wrapper or a legacy 2-field constructor wrapper).
#[inline]
pub fn write_dom_fields(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    nid: i32,
    brand_flags: i32,
) {
    if (brand_flags & DOM_BRAND_DOCUMENT) != 0 {
        mark_non_html_doc_present(scope);
    }
    write_dom_fields_unchecked(scope, obj, nid, brand_flags);
}

/// Stamp `nid` and `brand_flags` without latching `has_non_html_doc` (for HTML
/// `text/html` inert `<template>` documents).
#[inline]
pub(crate) fn write_dom_fields_unchecked(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    nid: i32,
    brand_flags: i32,
) {
    if obj.internal_field_count() == DOM_PACKED_FIELD_COUNT {
        stamp_dom_packed(obj, (nid >= 0).then_some(nid), brand_flags);
        return;
    }
    obj.set_internal_field(0, v8::Integer::new(scope, nid).into());
    obj.set_internal_field(
        1,
        v8::Integer::new(scope, DOM_BRAND_MAGIC | DOM_BRAND_NODE | brand_flags).into(),
    );
}

#[inline]
fn dom_node_brand_legacy2(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    let raw = obj.get_internal_field(scope, 1)?;
    let val: Local<v8::Value> = raw.try_into().ok()?;
    if !val.is_int32() {
        return None;
    }
    let b = val.int32_value(scope)?;
    ((b & DOM_BRAND_MAGIC_MASK) == DOM_BRAND_MAGIC).then_some(b & !DOM_BRAND_MAGIC_MASK)
}

#[inline]
fn dom_node_nid_and_brand_legacy2(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<(i32, i32)> {
    let brand = dom_node_brand_legacy2(scope, obj)?;
    let raw = obj.get_internal_field(scope, 0)?;
    let val: Local<v8::Value> = raw.try_into().ok()?;
    if !val.is_int32() {
        return None;
    }
    Some((val.int32_value(scope)?, brand))
}

/// True iff `obj` (already unwrapped from any platform Proxy) carries our
/// native DOM wrapper internal fields.
#[inline]
pub fn is_dom_wrapper_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed = read_dom_packed_field(obj);
        return (packed >> 45) == DOM_PACKED_MAGIC;
    }
    count == 2 && dom_node_brand_legacy2(scope, obj).is_some()
}

/// Read brand flags from an unwrapped native DOM wrapper (2 FFI on hot path).
#[inline]
pub fn dom_node_brand_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed = read_dom_packed_field(obj);
        return unpack_dom_aligned(packed).map(|(_, brand)| brand);
    }
    if count == 2 {
        return dom_node_brand_legacy2(scope, obj);
    }
    None
}

/// Read `(nid, brand)` from an unwrapped native DOM wrapper (2 FFI on hot path).
#[inline]
pub(crate) fn dom_node_nid_and_brand_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<(i32, i32)> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed = read_dom_packed_field(obj);
        let (nid_opt, brand) = unpack_dom_aligned(packed)?;
        return Some((nid_opt?, brand));
    }
    if count == 2 {
        return dom_node_nid_and_brand_legacy2(scope, obj);
    }
    None
}

/// Read brand flags from any native DOM wrapper (handling platform proxies like
/// `<form>` / `<select>`). Skips `is_proxy()` on non-zero internal-field objects
/// because V8 `Proxy` always reports `internal_field_count() == 0`.
#[inline]
pub(crate) fn dom_node_brand(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed = read_dom_packed_field(obj);
        return unpack_dom_aligned(packed).map(|(_, brand)| brand);
    }
    if count == 2 {
        return dom_node_brand_legacy2(scope, obj);
    }
    if count == 0 && obj.is_proxy() {
        return unwrap_platform_proxy(scope, obj).and_then(|t| dom_node_brand_unwrapped(scope, t));
    }
    None
}

/// Read `(nid, brand)` from any native DOM wrapper (handling platform proxies).
#[inline]
pub(crate) fn dom_node_nid_and_brand(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<(i32, i32)> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed = read_dom_packed_field(obj);
        let (nid_opt, brand) = unpack_dom_aligned(packed)?;
        return Some((nid_opt?, brand));
    }
    if count == 2 {
        return dom_node_nid_and_brand_legacy2(scope, obj);
    }
    if count == 0 && obj.is_proxy() {
        return unwrap_platform_proxy(scope, obj)
            .and_then(|t| dom_node_nid_and_brand_unwrapped(scope, t));
    }
    None
}

/// Read `nid` from an unwrapped native DOM wrapper.
#[inline]
pub fn dom_node_nid_unwrapped(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<i32> {
    dom_node_nid_and_brand_unwrapped(scope, obj).map(|(nid, _)| nid)
}

/// Fast path to read a DOM node's `nid` (`i32`):
/// 1. Direct packed 3-field native wrapper -> 2 FFI, zero JS property lookup.
/// 2. Legacy 2-field wrapper or platform proxy (`<form>` / `<select>`).
/// 3. Non-DOM objects -> `None` (no JS `_nid` property fallback).
#[inline]
pub fn dom_node_nid(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> Option<i32> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed = read_dom_packed_field(obj);
        if let Some((nid_opt, _)) = unpack_dom_aligned(packed) {
            return nid_opt;
        }
    } else if count == 2 {
        if let Some((nid, _)) = dom_node_nid_and_brand_legacy2(scope, obj) {
            return Some(nid);
        }
        if dom_node_brand_legacy2(scope, obj).is_some() {
            return None;
        }
    } else if count == 0
        && obj.is_proxy()
        && let Some(target) = unwrap_platform_proxy(scope, obj)
    {
        if let Some((nid, _)) = dom_node_nid_and_brand_unwrapped(scope, target) {
            return Some(nid);
        }
        if is_dom_wrapper_unwrapped(scope, target) {
            return None;
        }
    }
    None
}

/// Fast path returning `Local<v8::Value>` for callers that pass `nid` to V8
/// helpers (`undefined` when absent).
#[inline]
pub fn dom_node_nid_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    let count = obj.internal_field_count();
    if count == DOM_PACKED_FIELD_COUNT {
        let packed = read_dom_packed_field(obj);
        if let Some((nid_opt, _)) = unpack_dom_aligned(packed) {
            return match nid_opt {
                Some(nid) => v8::Integer::new(scope, nid).into(),
                None => v8::undefined(scope).into(),
            };
        }
    } else if count == 2 {
        if dom_node_brand_legacy2(scope, obj).is_some() {
            if let Some(raw) = obj.get_internal_field(scope, 0)
                && let Ok(val) = Local::<v8::Value>::try_from(raw)
                && val.is_int32()
            {
                return val;
            }
            return v8::undefined(scope).into();
        }
    } else if count == 0
        && obj.is_proxy()
        && let Some(target) = unwrap_platform_proxy(scope, obj)
    {
        if let Some((nid, _)) = dom_node_nid_and_brand_unwrapped(scope, target) {
            return v8::Integer::new(scope, nid).into();
        }
        if is_dom_wrapper_unwrapped(scope, target) {
            return v8::undefined(scope).into();
        }
    }
    v8::undefined(scope).into()
}

/// Fast `Option<Local<v8::Value>>` variant of [`dom_node_nid_val`]: returns
/// `Some(Integer(nid))` when `obj` carries a numeric DOM node ID in its
/// V8 `InternalField(0)`, or `None` when absent.
#[inline]
pub fn dom_node_nid_opt<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    dom_node_nid(scope, obj).map(|nid| v8::Integer::new(scope, nid).into())
}

// ============================================================================
// Private native allocators
// ============================================================================

crate::webidl::core::v8_util::webidl_cb!(
    /// Internal allocator callback backing every native DOM wrapper prototype.
    /// Never exposed on `globalThis`; allocates a 3-field packed wrapper and stamps
    /// the 48-bit aligned pointer `(nid, brand)` into `InternalField(0)`.
    pub(crate) fn cb_dom_alloc(scope, args) {
    let this = args.this();
    if this.internal_field_count() == DOM_PACKED_FIELD_COUNT {
        if args.length() == 0 {
            return;
        }
        let a0 = args.get(0);
        let a1 = args.get(1);
        let nid_opt = a0.is_int32().then(|| a0.int32_value(scope)).flatten();
        let brand = a1.int32_value(scope).unwrap_or(0);
        stamp_dom_packed(this, nid_opt, brand);
        return;
    }
    let a0 = args.get(0);
    let a1 = args.get(1);
    this.set_internal_field(0, a0.into());
    this.set_internal_field(1, a1.into());
});

crate::webidl::core::v8_util::webidl_cb!(
    /// Internal allocator callback for non-DOM illegal constructors (`NodeList`,
    /// `ImageBitmap`, `Selection`) that need 0 internal fields and an O(1) cached
    /// `initial_map` without passing a mint token to their public constructor.
    pub(crate) fn cb_plain_alloc() {}
);

/// Build a C++ `ObjectTemplate` (+ paired constructor `Function` keeping its
/// `prototype` alive) whose `.new_instance(scope)` allocates a 3-field packed
/// DOM wrapper inheriting `proto` directly in C++ with ZERO `cb_dom_alloc` call.
pub(crate) fn build_dom_obj_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::ObjectTemplate>, Local<'s, v8::Function>)> {
    let tmpl = v8::FunctionTemplate::builder_raw(cb_dom_alloc).build(scope);
    let inst = tmpl.instance_template(scope);
    inst.set_internal_field_count(DOM_PACKED_FIELD_COUNT);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    Some((inst, alloc_fn))
}

/// Allocate a packed 3-field native DOM wrapper directly from a cached C++
/// `ObjectTemplate` with ZERO JS construct call and stamp `(nid, brand_flags)`.
#[inline]
pub(crate) fn alloc_dom_node_from_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tmpl: Local<'_, v8::ObjectTemplate>,
    nid: i32,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let obj = tmpl.new_instance(scope)?;
    stamp_dom_packed(obj, (nid >= 0).then_some(nid), brand_flags);
    Some(obj)
}

/// Build and attach a private 2-internal-field DOM allocator `Function` onto
/// `proto` (stored under `v8::Private::for_api("diting::domAlloc")`).
/// Hot runtime wrappers allocate via [`build_dom_obj_template`] (3-field packed
/// aligned-pointer layout); this 2-field allocator preserves the snapshot API
/// contract for [`alloc_dom_node`].
pub fn attach_dom_allocator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let tmpl = v8::FunctionTemplate::builder_raw(cb_dom_alloc).build(scope);
    tmpl.instance_template(scope).set_internal_field_count(2);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    let key = dom_alloc_priv_key(scope);
    let _ = proto.set_private(scope, key, alloc_fn.into());
    Some(alloc_fn)
}

/// Retrieve (or lazily build) the private 2-internal-field allocator attached
/// to `proto`.
#[inline]
pub(crate) fn get_or_attach_dom_allocator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let key = dom_alloc_priv_key(scope);
    if let Some(existing) = proto
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        return Some(existing);
    }
    attach_dom_allocator(scope, proto)
}

/// Mint a native DOM node wrapper whose `[[Prototype]]` is `proto`, with
/// `InternalField(0) = nid` and `InternalField(1) = magic | DOM_BRAND_NODE | brand_flags`.
/// Executes ZERO JS constructors and defines ZERO own properties!
#[inline]
pub fn alloc_dom_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    nid: i32,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let alloc_fn = get_or_attach_dom_allocator(scope, proto)?;
    let nid_v: Local<v8::Value> = v8::Integer::new(scope, nid).into();
    let brand_v: Local<v8::Value> =
        v8::Integer::new(scope, DOM_BRAND_MAGIC | DOM_BRAND_NODE | brand_flags).into();
    alloc_fn.new_instance(scope, &[nid_v, brand_v])
}

/// Mint a native DOM wrapper (e.g. `Attr`) whose `[[Prototype]]` is `proto`,
/// with `InternalField(0) = undefined` (no `DomTree` nid) and
/// `InternalField(1) = magic | DOM_BRAND_NODE | brand_flags`.
#[inline]
pub fn alloc_dom_node_no_nid<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let alloc_fn = get_or_attach_dom_allocator(scope, proto)?;
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let brand_v: Local<v8::Value> =
        v8::Integer::new(scope, DOM_BRAND_MAGIC | DOM_BRAND_NODE | brand_flags).into();
    alloc_fn.new_instance(scope, &[undef, brand_v])
}

/// Build a 3-internal-field packed DOM allocator `Function` whose `.prototype`
/// is `proto`. Calling `alloc_fn.new_instance(scope, &[])` mints a packed
/// 3-field wrapper inheriting `proto` directly with ZERO `set_prototype`.
pub(crate) fn build_dom_packed_alloc_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let tmpl = v8::FunctionTemplate::builder_raw(cb_dom_alloc).build(scope);
    tmpl.instance_template(scope)
        .set_internal_field_count(DOM_PACKED_FIELD_COUNT);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    Some(alloc_fn)
}

#[inline]
fn get_or_attach_dom_packed_allocator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let key = dom_alloc3_priv_key(scope);
    if let Some(existing) = proto
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        return Some(existing);
    }
    let alloc_fn = build_dom_packed_alloc_fn(scope, proto)?;
    let _ = proto.set_private(scope, key, alloc_fn.into());
    Some(alloc_fn)
}

/// Mint a packed 3-field native DOM node wrapper inheriting `proto` directly
/// (used for SVG, MathML, Custom Elements, ShadowRoot, DocumentType, etc. so
/// `dom_node_nid_and_brand_fast` hits on 100% of runtime DOM nodes).
#[inline]
pub(crate) fn alloc_dom_node_packed<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    nid: i32,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let alloc_fn = get_or_attach_dom_packed_allocator(scope, proto)?;
    let obj = alloc_fn.new_instance(scope, &[])?;
    stamp_dom_packed(obj, (nid >= 0).then_some(nid), brand_flags);
    Some(obj)
}

/// Mint a native DOM node wrapper given a DOM interface constructor `ctor`
/// (resolving its `.prototype` once to its private packed 3-field native
/// allocator — NEVER invoking `ctor`!).
#[inline]
pub(crate) fn alloc_dom_node_from_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctor: Local<'_, v8::Object>,
    nid: i32,
    brand_flags: i32,
) -> Option<Local<'s, v8::Object>> {
    let pk = istr(scope, b"prototype");
    let proto = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    alloc_dom_node_packed(scope, proto, nid, brand_flags)
}

/// Build and attach a private 0-internal-field allocator `Function` onto
/// `proto` (used by non-DOM illegal constructors like `NodeList`, `Selection`,
/// and `ImageBitmap`).
pub(crate) fn attach_plain_allocator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    let tmpl = v8::FunctionTemplate::builder_raw(cb_plain_alloc).build(scope);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), proto.into());
    let key = plain_alloc_priv_key(scope);
    let _ = proto.set_private(scope, key, alloc_fn.into());
    Some(alloc_fn)
}

/// Save an interface prototype under a private API key on `global` (immune to
/// user-land global deletion/monkey-patching).
pub(crate) fn store_priv_proto(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    priv_name: &'static [u8],
    proto: Local<'_, v8::Object>,
) {
    let k =
        v8::String::new_from_one_byte(scope, priv_name, v8::NewStringType::Internalized).unwrap();
    let pk = v8::Private::for_api(scope, Some(k));
    let _ = global.set_private(scope, pk, proto.into());
}

/// Read an interface prototype saved via [`store_priv_proto`].
pub(crate) fn get_priv_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    priv_name: &'static [u8],
) -> Option<Local<'s, v8::Object>> {
    let k =
        v8::String::new_from_one_byte(scope, priv_name, v8::NewStringType::Internalized).unwrap();
    let pk = v8::Private::for_api(scope, Some(k));
    global
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

/// Allocate an authentic instance inheriting from `proto` without invoking any
/// public constructor.
#[inline]
pub(crate) fn alloc_plain_instance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let key = plain_alloc_priv_key(scope);
    let alloc_fn = proto
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| attach_plain_allocator(scope, proto))?;
    alloc_fn.new_instance(scope, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_dom::{DomTree, NodeData, NodeId};
    use diting_runtime::vm::{SharedIsolate, Vm};

    #[test]
    fn known_html_tag_id_perfect_hash_matches_all_tags() {
        for (idx, &(lo, up)) in KNOWN_HTML_TAGS.iter().enumerate() {
            assert_eq!(known_html_tag_id(lo), (idx + 1) as u8, "tag={lo}");
            assert_eq!(known_html_tag_id(up), 0, "uppercase tag={up}");
        }
        for unknown in [
            "",
            "x",
            "divx",
            "svg",
            "path",
            "custom-el",
            "blockquote1",
            "div ",
        ] {
            assert_eq!(known_html_tag_id(unknown), 0, "unknown={unknown}");
        }
    }

    #[test]
    fn dom_wrapper_table_generational_safety_and_overflow() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let mut tbl = DomWrapperTable::new();
            let nid_gen1 = (1 << 24) | 7;
            let nid_gen2 = (2 << 24) | 7;
            let o1 = v8::Object::new(scope);
            let o2 = v8::Object::new(scope);
            tbl.insert_strong(scope, nid_gen1, o1);

            assert!(
                tbl.get(scope, nid_gen1)
                    .is_some_and(|v| v.strict_equals(o1.into()))
            );
            assert!(
                tbl.get(scope, nid_gen2).is_none(),
                "different 7-bit generation on same 24-bit slot must never alias"
            );
            assert!(tbl.is_live(nid_gen1));
            assert!(!tbl.is_live(nid_gen2));

            tbl.insert_strong(scope, nid_gen2, o2);
            assert!(
                tbl.get(scope, nid_gen2)
                    .is_some_and(|v| v.strict_equals(o2.into()))
            );
            assert!(tbl.get(scope, nid_gen1).is_none());

            // Overflow HashMap path: negative nid and slot >= DENSE_SLOT_CAP.
            let neg_nid = -5;
            let big_nid = (DENSE_SLOT_CAP as i32) + 42;
            let o_neg = v8::Object::new(scope);
            let o_big = v8::Object::new(scope);
            tbl.insert_strong(scope, neg_nid, o_neg);
            tbl.insert_strong(scope, big_nid, o_big);
            assert!(
                tbl.get(scope, neg_nid)
                    .is_some_and(|v| v.strict_equals(o_neg.into()))
            );
            assert!(
                tbl.get(scope, big_nid)
                    .is_some_and(|v| v.strict_equals(o_big.into()))
            );

            tbl.demote_nids(scope, &[neg_nid, big_nid]);
            assert!(tbl.is_weak(neg_nid));
            assert!(tbl.is_weak(big_nid));
            tbl.promote_nids(scope, &[neg_nid, big_nid], None);
            assert!(!tbl.is_weak(neg_nid));
            assert!(!tbl.is_weak(big_nid));
            assert!(
                tbl.get(scope, big_nid)
                    .is_some_and(|v| v.strict_equals(o_big.into()))
            );
            tbl.clear();
        });
    }

    #[test]
    fn dom_wrapper_table_promote_demote_and_weak_finalizer_gc() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let p_id = dom.new_node(NodeData::DocumentFragment);
        let c_id = dom.new_node(NodeData::Text {
            contents: "child".into(),
        });
        dom.append_child(p_id, c_id);
        let p_nid = p_id.raw() as i32;
        let c_nid = c_id.raw() as i32;
        crate::set_dom_tree(&mut vm, Some(dom.clone()));

        // Insert strong wrappers for parent and child, demote both, then
        // promote parent back to Strong so child GC cannot free root subtree.
        vm.with_scope(|scope| {
            let p = v8::Object::new(scope);
            let c = v8::Object::new(scope);
            wrapper_insert_strong(scope, p_nid, p);
            wrapper_insert_strong(scope, c_nid, c);
            wrapper_demote_nids(scope, &[p_nid, c_nid]);
            wrapper_promote_nids(scope, &[p_nid], None);
        });

        vm.shrink_heap();
        assert!(
            dom.get_node(p_id).is_some(),
            "parent is still strongly rooted so collecting child must not free subtree"
        );

        // Now demote parent too; dropping all JS references and forcing GC
        // must fire v8::Weak's finalizer and free the detached subtree in DomTree.
        vm.with_scope(|scope| {
            wrapper_demote_nids(scope, &[p_nid]);
        });
        for _ in 0..3 {
            vm.shrink_heap();
            if dom.get_node(p_id).is_none() {
                break;
            }
        }
        assert!(dom.get_node(p_id).is_none());
        assert!(dom.get_node(c_id).is_none());
    }

    #[test]
    fn shared_isolate_teardown_cancels_weak_finalizers_without_uaf() {
        let shared = SharedIsolate::new();
        let mut vm_a = Vm::new_in_shared_isolate(shared.clone());
        let mut vm_b = Vm::new_in_shared_isolate(shared.clone());

        let dom_a = DomTree::new();
        let mut nids: Vec<NodeId> = Vec::new();
        for _ in 0..32 {
            nids.push(dom_a.new_node(NodeData::DocumentFragment));
        }
        crate::set_dom_tree(&mut vm_a, Some(dom_a.clone()));

        vm_a.with_scope(|scope| {
            for &id in &nids {
                let nid = id.raw() as i32;
                let o = v8::Object::new(scope);
                wrapper_insert_strong(scope, nid, o);
                wrapper_demote_nids(scope, &[nid]);
            }
        });

        // Drop context A BEFORE GC runs on the shared isolate; RealmSlots drop
        // must clear DomWrapperTable and cancel all pending v8::Weak finalizers.
        drop(vm_a);

        vm_b.shrink_heap();
        assert_eq!(
            vm_b.eval_string("1 + 2").unwrap(),
            "3",
            "sibling context on SharedIsolate stays healthy after teardown + GC"
        );
        assert!(
            nids.iter().all(|&id| dom_a.get_node(id).is_some()),
            "cancelled weak finalizers from dropped context must not free nodes"
        );
    }

    #[test]
    fn packed_48bit_aligned_pointer_and_template_gc_safety() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let proto = v8::Object::new(scope);
            let (tmpl, alloc_fn) = build_dom_obj_template(scope, proto).unwrap();
            let g_tmpl = v8::Global::new(scope, tmpl);
            let _g_fn = v8::Global::new(scope, alloc_fn);
            let g_proto = v8::Global::new(scope, proto);

            let kinds = [
                (0, Some(1)),
                (
                    dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, 1),
                    Some((7 << 24) | 42),
                ),
                (DOM_BRAND_ELEMENT | DOM_BRAND_SVG, Some(100)),
                (DOM_BRAND_ELEMENT | DOM_BRAND_MATHML, Some(101)),
                (DOM_BRAND_ELEMENT, Some(102)),
                (DOM_BRAND_TEXT, Some(103)),
                (DOM_BRAND_TEXT | DOM_BRAND_CDATA, Some(104)),
                (DOM_BRAND_COMMENT, Some(105)),
                (DOM_BRAND_DOCUMENT, Some(0)),
                (DOM_BRAND_FRAGMENT, Some(106)),
                (DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT, Some(107)),
                (DOM_BRAND_DOCTYPE, Some(108)),
                (DOM_BRAND_PI, Some(109)),
                (DOM_BRAND_ATTR, None),
            ];
            for (brand, nid_opt) in kinds {
                let packed = pack_dom_aligned(nid_opt, brand);
                assert_eq!(packed & 1, 0, "aligned pointer must have LSB=0");
                assert_eq!(packed >> 48, 0, "payload must fit in 48 bits");
                let (got_nid, got_brand) = unpack_dom_aligned(packed).unwrap();
                assert_eq!(got_nid, nid_opt);
                assert_eq!(got_brand, DOM_BRAND_NODE | brand);
            }

            let l_tmpl = Local::new(scope, &g_tmpl);
            let el = alloc_dom_node_from_template(
                scope,
                l_tmpl,
                (5 << 24) | 99,
                dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, 1),
            )
            .unwrap();
            assert_eq!(el.internal_field_count(), DOM_PACKED_FIELD_COUNT);
            assert!(
                el.get_prototype(scope)
                    .is_some_and(|p| p.strict_equals(Local::new(scope, &g_proto).into()))
            );
            assert_eq!(
                dom_node_nid_and_brand_fast(el),
                Some((
                    (5 << 24) | 99,
                    DOM_BRAND_NODE | DOM_BRAND_ELEMENT | DOM_BRAND_HTML | (1 << DOM_TAG_ID_SHIFT)
                ))
            );
            assert!(is_dom_wrapper_unwrapped(scope, el));

            // Non-DOM objects and proxies must safely return None / false without UB.
            let plain = v8::Object::new(scope);
            assert!(!is_dom_wrapper_unwrapped(scope, plain));
            assert_eq!(dom_node_nid_and_brand(scope, plain), None);
            let proxy: Local<v8::Object> = v8::Proxy::new(scope, plain, v8::Object::new(scope))
                .unwrap()
                .into();
            assert_eq!(proxy.internal_field_count(), 0);
            assert_eq!(dom_node_nid_and_brand(scope, proxy), None);
        });
    }

    #[test]
    fn isolate_identity_tls_cache_hits_inside_js_callback() {
        let mut vm = Vm::new();
        vm.set_op_state(std::rc::Rc::new(std::cell::RefCell::new(
            diting_runtime::state::OpState::new(),
        )));
        let _realm = crate::attach_realm_state(&mut vm);
        vm.with_scope(|scope| {
            let probe = v8::Function::new(
                scope,
                |scope: &mut v8::PinScope<'_, '_>,
                 _args: v8::FunctionCallbackArguments<'_>,
                 mut rv: v8::ReturnValue<'_>| {
                    let op_hit = diting_runtime::vm::active_op_state_fast(scope).is_some();
                    let realm_hit =
                        crate::realm_state::with_active_realm_ref(scope, |_| true).unwrap_or(false);
                    rv.set_bool(op_hit && realm_hit);
                },
            )
            .unwrap();
            let global = scope.get_current_context().global(scope);
            let k = v8::String::new(scope, "__probeTls").unwrap();
            global.set(scope, k.into(), probe.into());
        });
        assert_eq!(
            vm.eval_string("__probeTls()").unwrap(),
            "true",
            "isolate_identity must match inside V8 CallbackScope so TLS fast paths hit"
        );
    }

    #[test]
    fn creation_realm_override_only_attr_inheritance_and_disposal() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let mut reg = creation_realm::CreationRealmRegistry::new();
            let w1 = v8::Object::new(scope);
            let m1 = v8::Map::new(scope);
            let w2 = v8::Object::new(scope);
            let m2 = v8::Map::new(scope);
            let r1 = reg.register_realm(scope, w1, m1);
            let r2 = reg.register_realm(scope, w2, m2);

            let nid = 42;
            reg.set_node_realm(nid, r1);
            // Same-realm attribute inherits node realm with zero override storage.
            reg.record_attr_realm(nid, "", "class", r1);
            assert_eq!(reg.attr_realm(nid, "", "class"), r1);
            assert_eq!(reg.attr_realm(nid, "", "data-id"), r1);

            // Cross-realm write from main realm (0) overrides inheritance to 0.
            reg.record_attr_realm(nid, "", "title", 0);
            assert_eq!(reg.attr_realm(nid, "", "title"), 0);
            assert_eq!(reg.attr_realm(nid, "", "class"), r1);

            // Cross-realm write from realm 2 stores override and refcounts realm 2.
            reg.record_attr_realm(nid, "", "lang", r2);
            assert_eq!(reg.attr_realm(nid, "", "lang"), r2);

            reg.mark_disposed(r1);
            reg.mark_disposed(r2);
            assert!(reg.lookup(scope, r1).is_some());
            assert!(reg.lookup(scope, r2).is_some());

            // Purging the freed node drops both disposed realms once refcounts hit 0.
            reg.purge_freed_nids(&[nid]);
            assert!(reg.lookup(scope, r1).is_none());
            assert!(reg.lookup(scope, r2).is_none());
            assert!(!reg.is_active());
        });
    }

    #[test]
    fn doc_root_nids_tracked_and_purged_on_gc() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let root_id = dom.new_node(NodeData::DocumentFragment);
        let root_nid = root_id.raw() as i32;
        crate::set_dom_tree(&mut vm, Some(dom.clone()));

        vm.with_scope(|scope| {
            let obj = v8::Object::new(scope);
            wrapper_insert_weak(scope, root_nid, obj);
            set_doc_root_nid_flag(scope, root_nid, true);
            assert!(is_doc_root_nid(scope, root_nid));
        });

        for _ in 0..3 {
            vm.shrink_heap();
            if dom.get_node(root_id).is_none() {
                break;
            }
        }
        assert!(dom.get_node(root_id).is_none());
        vm.with_scope(|scope| {
            assert!(!is_doc_root_nid(scope, root_nid));
        });
    }

    #[test]
    fn creation_realm_dense_generational_batch_and_template_disposal() {
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let mut reg = creation_realm::CreationRealmRegistry::new();
            let w1 = v8::Object::new(scope);
            let m1 = v8::Map::new(scope);
            let r1 = reg.register_realm(scope, w1, m1);

            let nid_g1 = (1 << 24) | 9;
            let nid_g2 = (2 << 24) | 9;
            reg.set_node_realm_batch(&[100, nid_g1, 101], r1, Some(100));
            assert_eq!(reg.node_realm(100), 0);
            assert_eq!(reg.node_realm(nid_g1), r1);
            assert_eq!(reg.node_realm(nid_g2), 0);
            assert_eq!(reg.node_realm(101), r1);

            // Cache a per-realm template and verify instances inherit `child_proto`.
            let child_proto = v8::Object::new(scope);
            let (tmpl, alloc_fn) = build_dom_obj_template(scope, child_proto).unwrap();
            reg.store_html_tag_template(scope, r1, 5, tmpl, alloc_fn);
            let hit = reg.cached_html_tag_template(scope, r1, 5).unwrap();
            let inst = alloc_dom_node_from_template(
                scope,
                hit,
                nid_g1,
                dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, 5),
            )
            .unwrap();
            assert!(
                inst.get_prototype(scope)
                    .is_some_and(|p| p.strict_equals(child_proto.into()))
            );
            assert_eq!(
                dom_node_nid_and_brand_fast(inst).map(|(n, _)| n),
                Some(nid_g1)
            );

            // Disposing the realm clears cached templates immediately while
            // retaining `proto_map` until remaining nodes are purged.
            reg.mark_disposed(r1);
            assert!(reg.cached_html_tag_template(scope, r1, 5).is_none());
            assert!(reg.lookup(scope, r1).is_some());

            reg.purge_freed_nids(&[nid_g1, 101]);
            assert!(reg.lookup(scope, r1).is_none());
            assert!(!reg.is_active());
        });
    }

    #[test]
    fn scan_inner_html_flags_style_attr_and_packed_svg_alloc() {
        assert_eq!(
            scan_inner_html_flags(b"<li data-id=\"1\"><div class=\"view\"><input class=\"toggle\" type=\"checkbox\"><label>Buy</label><button class=\"destroy\"></button></div></li>")
                & (HTML_HAS_STYLE_ATTR | HTML_HAS_RADIO_INPUT | HTML_HAS_STYLE),
            0
        );
        assert_ne!(
            scan_inner_html_flags(b"<div style=\"animation: a 1s\"></div>") & HTML_HAS_STYLE_ATTR,
            0
        );
        assert_ne!(
            scan_inner_html_flags(b"<input type=\"RADIO\" STYLE=\"opacity:0\">")
                & (HTML_HAS_STYLE_ATTR | HTML_HAS_RADIO_INPUT),
            0
        );
        // Exercise SIMD/SWAR alignment offsets across 0..24 bytes for `<` and `style`.
        for pad in 0..24 {
            let mut buf = vec![b'x'; pad];
            buf.extend_from_slice(b"<div class=\"a\" style=\"color:red\">hello</div>");
            let fl = scan_inner_html_flags(&buf);
            assert_ne!(fl & HTML_HAS_ANY_TAG, 0, "pad={pad}");
            assert_ne!(fl & HTML_HAS_STYLE_ATTR, 0, "pad={pad}");

            let mut clean = vec![b' '; pad];
            clean.extend_from_slice(
                b"<li data-id=\"da727230-2bc8-4f73-b0df-bfe6697a0700\"><div class=\"view\"><input class=\"toggle\" type=\"checkbox\"><label>Buy</label><button class=\"destroy\"></button></div></li>",
            );
            let cfl = scan_inner_html_flags(&clean);
            assert_ne!(cfl & (HTML_HAS_ANY_TAG | HTML_HAS_INPUT), 0, "pad={pad}");
            assert_eq!(
                cfl & (HTML_HAS_STYLE_ATTR | HTML_HAS_RADIO_INPUT | HTML_HAS_STYLE),
                0,
                "pad={pad}"
            );
        }
        assert!(bytes_contains_ascii_ci(b"fooBar123", b"bar1"));
        assert!(!bytes_contains_ascii_ci(b"foo", b"foobar"));
        assert!(bytes_contains_ascii_ci(b"a-B-c", b"-b-"));

        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let svg_proto = v8::Object::new(scope);
            let el = alloc_dom_node_packed(scope, svg_proto, 77, DOM_BRAND_ELEMENT | DOM_BRAND_SVG)
                .unwrap();
            assert_eq!(el.internal_field_count(), DOM_PACKED_FIELD_COUNT);
            assert!(
                el.get_prototype(scope)
                    .is_some_and(|p| p.strict_equals(svg_proto.into()))
            );
            assert_eq!(
                dom_node_nid_and_brand_fast(el),
                Some((77, DOM_BRAND_NODE | DOM_BRAND_ELEMENT | DOM_BRAND_SVG))
            );
        });
    }

    #[test]
    fn gc_sentinel_lazy_arm_and_multi_cycle_reclamation() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let p_id = dom.new_node(NodeData::DocumentFragment);
        let c1_id = dom.new_node(NodeData::Text {
            contents: "c1".into(),
        });
        let c2_id = dom.new_node(NodeData::Text {
            contents: "c2".into(),
        });
        dom.append_child(p_id, c1_id);
        dom.append_child(p_id, c2_id);
        let (p_nid, c1_nid, c2_nid) = (p_id.raw() as i32, c1_id.raw() as i32, c2_id.raw() as i32);
        crate::set_dom_tree(&mut vm, Some(dom.clone()));

        // Demote all 3 wrappers via unarmed `Weak` + shared GC sentinel, while
        // JS still retains a strong root to `c2` across GC cycle #1.
        let pinned_c2 = vm.with_scope(|scope| {
            let p = v8::Object::new(scope);
            let c1 = v8::Object::new(scope);
            let c2 = v8::Object::new(scope);
            wrapper_insert_strong(scope, p_nid, p);
            wrapper_insert_strong(scope, c1_nid, c1);
            wrapper_insert_strong(scope, c2_nid, c2);
            wrapper_demote_nids(scope, &[p_nid, c1_nid, c2_nid]);
            v8::Global::new(scope, c2)
        });

        // GC cycle #1: sentinel + `p` + `c1` die; `drain_pending_gc_for_state`
        // sees `c2` alive and lazily upgrades `c2` to `WeakArmed`.
        for _ in 0..2 {
            vm.shrink_heap();
        }
        assert!(
            dom.get_node(p_id).is_some() && dom.get_node(c2_id).is_some(),
            "surviving child wrapper `c2` must keep detached subtree alive"
        );

        // Drop JS root to `c2`; GC cycle #2 fires `c2`'s lazily-armed finalizer
        // and reclaims the entire subtree.
        drop(pinned_c2);
        for _ in 0..3 {
            vm.shrink_heap();
            if dom.get_node(p_id).is_none() {
                break;
            }
        }
        assert!(dom.get_node(p_id).is_none());
        assert!(dom.get_node(c1_id).is_none());
        assert!(dom.get_node(c2_id).is_none());
    }

    #[test]
    fn creation_realm_reap_disposed_realms_indexed_incremental() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let n1 = dom.new_node(NodeData::DocumentFragment);
        let n2 = dom.new_node(NodeData::DocumentFragment);
        let n3 = dom.new_node(NodeData::DocumentFragment);
        let n4 = dom.new_node(NodeData::DocumentFragment);
        vm.with_scope(|scope| {
            let mut reg = creation_realm::CreationRealmRegistry::new();
            let w1 = v8::Object::new(scope);
            let m1 = v8::Map::new(scope);
            let w2 = v8::Object::new(scope);
            let m2 = v8::Map::new(scope);
            let r1 = reg.register_realm(scope, w1, m1);
            let r2 = reg.register_realm(scope, w2, m2);

            reg.set_node_realm(n1.raw() as i32, r1);
            reg.set_node_realm(n2.raw() as i32, r1);
            reg.set_node_realm(n3.raw() as i32, r1);
            reg.set_node_realm(n4.raw() as i32, r2);
            assert!(!reg.has_disposed_realms());

            reg.mark_disposed(r1);
            assert!(reg.has_disposed_realms());

            // Free only `n1`: reap #1 populates `disposed_nids` with `[n2, n3]`.
            dom.remove(n1);
            {
                let view = dom.read_view();
                reg.reap_stale_disposed_realms(&view);
            }
            assert!(reg.lookup(scope, r1).is_some());
            assert_eq!(reg.node_realm(n1.raw() as i32), 0);
            assert_eq!(reg.node_realm(n2.raw() as i32), r1);
            assert_eq!(reg.node_realm(n4.raw() as i32), r2);

            // Free `n2` and `n3`: reap #2 hits the O(surviving) indexed path and drops `r1`.
            dom.remove(n2);
            dom.remove(n3);
            {
                let view = dom.read_view();
                reg.reap_stale_disposed_realms(&view);
            }
            assert!(reg.lookup(scope, r1).is_none());
            assert!(!reg.has_disposed_realms());
            assert!(reg.lookup(scope, r2).is_some());
        });
    }

    #[test]
    fn sticky_latch_reset_helpers_and_cached_html_tag_str_with_foreign_doc_2() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let tree_id = dom.tree_id();
        crate::realm_state::set_dom_tree(&mut vm, Some(dom));

        vm.with_scope(|scope| {
            sync_isolate_fast_ptrs(scope);
            set_cached_main_doc_is_html(scope, true);
            set_cached_ce_binds_ever(scope);
            mark_capture_listeners_present(scope);
            mark_surrogate_attrs_present(scope);
            let _ = table::with_wrappers_ref(scope, |tbl| {
                tbl.borrow_mut().has_non_html_doc = true;
            });
            set_cached_foreign_doc_state(scope, 2);
            mark_tree_detached_xml(tree_id);

            let div_tid = known_html_tag_id("div");
            assert!(tree_has_detached_xml(tree_id));
            assert!(
                cached_html_tag_str_if_main(scope, div_tid).is_none(),
                "has_non_html_doc must disable HTML uppercase fast path"
            );

            // Reset sticky latches and verify fast_ptrs bits clear.
            reset_ce_binds_ever(scope);
            reset_capture_listeners_flag(scope);
            reset_surrogate_attrs_flag(scope);
            reset_foreign_doc_flags_on_iframe_teardown(scope, false, false);

            assert!(!tree_has_detached_xml(tree_id));
            let fp = fast_ptrs_from_iso(scope).unwrap();
            assert_eq!(
                fp.flags.get() & (FP_CE_BINDS | FP_HAS_CAPTURE | FP_HAS_SURROGATE),
                0
            );
            assert_eq!(fp.foreign_doc_state.get(), 0);

            // Even with `foreign_doc_state == 2`, HTML-only realms
            // (`!has_non_html_doc && !tree_has_detached_xml`) still hit `cached_html_tag_str_if_main`.
            set_cached_foreign_doc_state(scope, 2);
            let tag = cached_html_tag_str_if_main(scope, div_tid)
                .expect("HTML tag fast path succeeds with foreign_doc_state=2 when no XML doc");
            assert_eq!(tag.to_rust_string_lossy(scope), "DIV");

            // With an active iframe root, downgrade stops at 1 (not 0).
            let _ = table::with_wrappers_ref(scope, |tbl| {
                tbl.borrow_mut().iframe_roots.insert(999);
            });
            reset_foreign_doc_flags_on_iframe_teardown(scope, false, false);
            assert_eq!(
                fast_ptrs_from_iso(scope).unwrap().foreign_doc_state.get(),
                1
            );
            let _ = table::with_wrappers_ref(scope, |tbl| {
                tbl.borrow_mut().iframe_roots.remove(&999);
            });
            reset_foreign_doc_flags_on_iframe_teardown(scope, false, false);
            assert_eq!(
                fast_ptrs_from_iso(scope).unwrap().foreign_doc_state.get(),
                0
            );
        });
    }

    #[test]
    fn creation_realm_reap_cursor_sweeps_over_budget_incrementally() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let nodes: Vec<_> = (0..150)
            .map(|_| dom.new_node(NodeData::DocumentFragment))
            .collect();
        vm.with_scope(|scope| {
            let mut reg = creation_realm::CreationRealmRegistry::new();
            let w1 = v8::Object::new(scope);
            let m1 = v8::Map::new(scope);
            let r1 = reg.register_realm(scope, w1, m1);
            for &n in &nodes {
                reg.set_node_realm(n.raw() as i32, r1);
            }
            reg.mark_disposed(r1);

            // Reap #1 builds `disposed_nids`; Reap #2 probes at most 64 live nodes and stops.
            for _ in 0..2 {
                let view = dom.read_view();
                reg.reap_stale_disposed_realms(&view);
            }
            assert!(reg.lookup(scope, r1).is_some());
            assert!(reg.has_disposed_realms());

            // Free all 150 nodes and sweep until disposed realm is fully reclaimed.
            for &n in &nodes {
                dom.remove(n);
            }
            for _ in 0..4 {
                let view = dom.read_view();
                reg.reap_stale_disposed_realms(&view);
                if !reg.has_disposed_realms() {
                    break;
                }
            }
            assert!(!reg.has_disposed_realms());
            assert!(reg.lookup(scope, r1).is_none());
            for &n in &nodes {
                assert_eq!(reg.node_realm(n.raw() as i32), 0);
            }
        });
    }

    #[test]
    fn creation_realm_ctx_ptr_isolation_and_single_ctx_flag_soundness() {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        crate::realm_state::set_dom_tree(&mut vm, Some(dom));
        vm.with_scope(|scope| {
            sync_isolate_fast_ptrs(scope);
            // Single-context flag starts true after sync_isolate_fast_ptrs and
            // flips immediately to false once child iframes or membranes appear.
            assert_eq!(
                table::with_wrappers_ref(scope, |tbl| tbl.borrow().single_v8_ctx_fast()),
                Some(true)
            );
            mark_child_iframes_present(scope);
            assert_eq!(
                table::with_wrappers_ref(scope, |tbl| tbl.borrow().single_v8_ctx_fast()),
                Some(false)
            );

            let mut reg = creation_realm::CreationRealmRegistry::new();
            let w1 = v8::Object::new(scope);
            let m1 = v8::Map::new(scope);
            let r1 = reg.register_realm(scope, w1, m1);

            let proto1 = v8::Object::new(scope);
            let (tmpl1, fn1) = build_dom_obj_template(scope, proto1).unwrap();
            reg.store_html_tag_template_with_top(scope, r1, 5, tmpl1, fn1, true);

            // Both single-ctx fast path and multi-ctx `ctx_ptr` path hit in ctx1.
            let hit1_fast = reg.cached_html_tag_template_fast(scope, r1, 5, true);
            let hit1_exact = reg.cached_html_tag_template_fast(scope, r1, 5, false);
            assert!(hit1_fast.is_some());
            assert!(hit1_exact.is_some());

            // Enter a brand-new child `v8::Context`: multi-ctx lookup MUST miss
            // ctx1's template and store/use ctx2's own template cleanly.
            let ctx2 = v8::Context::new(scope, Default::default());
            let proto2_g = {
                let cscope = &mut v8::ContextScope::new(scope, ctx2);
                assert!(
                    reg.cached_html_tag_template_fast(cscope, r1, 5, false)
                        .is_none(),
                    "ctx1 template must never leak into ctx2"
                );
                let proto2 = v8::Object::new(cscope);
                let (tmpl2, fn2) = build_dom_obj_template(cscope, proto2).unwrap();
                reg.store_html_tag_template_with_top(cscope, r1, 5, tmpl2, fn2, false);
                let (_, ptr2) = reg
                    .cached_html_tag_entry(cscope, r1, 5, false)
                    .expect("ctx2 template cached");
                let el2 = unsafe {
                    alloc_dom_node_from_template_ptr(
                        cscope,
                        ptr2,
                        123,
                        dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, 5),
                    )
                    .unwrap()
                };
                assert!(
                    el2.get_prototype(cscope)
                        .is_some_and(|p| p.strict_equals(proto2.into()))
                );
                assert_eq!(dom_node_nid_and_brand_fast(el2).map(|(n, _)| n), Some(123));
                v8::Global::new(cscope, proto2)
            };

            // Back in ctx1: exact lookup still resolves ctx1's own template (`proto1`).
            let (_, ptr1) = reg
                .cached_html_tag_entry(scope, r1, 5, false)
                .expect("ctx1 template still cached");
            let el1 = unsafe {
                alloc_dom_node_from_template_ptr(
                    scope,
                    ptr1,
                    124,
                    dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, 5),
                )
                .unwrap()
            };
            assert!(
                el1.get_prototype(scope)
                    .is_some_and(|p| p.strict_equals(proto1.into()))
            );
            assert!(
                !el1.get_prototype(scope)
                    .is_some_and(|p| p.strict_equals(Local::new(scope, &proto2_g).into()))
            );
        });
    }
}
