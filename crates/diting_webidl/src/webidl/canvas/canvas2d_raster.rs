//! Canvas2D state backing store, 2D affine matrix algebra,
//! scanline fill/stroke rasterizer, and `Path2D` subpath extraction.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use v8::Local;

use super::canvas_api::PRIV_C2D_ATTR;
use super::canvas_font::PRIV_C2D_FONT;
pub(crate) use super::canvas2d_blit::{
    c2d_blit_rgba_tile, c2d_blit_rgba_u8_tile, c2d_draw_image_blit, c2d_put_image_data,
};
pub(crate) use super::canvas2d_circle::blend::{
    BlendStyle, BlendStyleRef, CachedBlendLut, resolve_cached_blend, resolve_cached_blend_entry,
};
use super::canvas2d_circle::blend::{ColorParseCache, ColorStr, fill_opaque_slice};
use super::canvas2d_circle::{FastCircle, NativeStyleSnap, is_full_circle_arc};
use super::canvas2d_clip::C2dClip;
use super::canvas2d_elem::parse_css_color;
pub(crate) use super::path2d::{
    C2dPathCmd, NativePath2D, SubPath, extract_p2d_subs as extract_subs,
};
use crate::webidl::core::v8_util::{
    istr, priv_get, priv_get_obj, priv_set, prop_f64, prop_obj, set_prop_f64,
};
use crate::webidl::fetch::blob_form::{set_prop, v8_str};

pub(crate) const MAX_C2D_BYTES: usize = 128 * 1024 * 1024;
/// Exclusive internal-field count for fast `CanvasRenderingContext2D` wrappers
/// (disjoint from DOM=3, DOMException=4, DOMRect/Quad=5, NodeList=7, HTMLCollection=8, Matrix=18).
/// Slot 0: packed `c2d_id` aligned pointer (`DOM_PTR_TAG`).
/// Slot 1: `st` (`v8::Object`), Slot 2: `ab` (`v8::ArrayBuffer`).
pub(crate) const C2D_PACKED_FIELD_COUNT: usize = 6;
const C2D_PACKED_MAGIC: usize = 0b110;
const PRIV_C2D_ST: &[u8] = b"diting#c2d_st";
const PRIV_C2D_ID: &[u8] = b"diting#c2d_id";

pub(crate) use crate::webidl::core::v8_helpers::js_round;

static NEXT_C2D_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
pub(crate) struct CachedC2dFont {
    pub(crate) raw_input: String,
    pub(crate) serial: String,
    pub(crate) px: f64,
    pub(crate) fam_class: &'static str,
    pub(crate) fams: Vec<(String, bool)>,
    pub(crate) weight: i32,
    pub(crate) weight_num: bool,
    pub(crate) italic: bool,
    pub(crate) bold: bool,
    pub(crate) small_caps: bool,
    pub(crate) raster_size: i32,
    pub(crate) raster_bold: bool,
    pub(crate) raster_mono: bool,
    pub(crate) sig: u64,
}

pub(crate) struct NativeC2dState {
    pub(crate) w: i32,
    pub(crate) h: i32,
    pub(crate) canvas_nid: i32,
    pub(crate) backing_store: Option<v8::SharedRef<v8::BackingStore>>,
    pub(crate) mat: [f64; 6],
    pub(crate) mat_stack: Vec<[f64; 6]>,
    pub(crate) clip: C2dClip,
    pub(crate) clip_stack: Vec<C2dClip>,
    pub(crate) attr_ver: u64,
    pub(crate) attr_ver_stack: Vec<u64>,
    pub(crate) cached_attr_snap_ver: u64,
    pub(crate) path: NativePath2D,
    pub(crate) fast_circle: Option<FastCircle>,
    pub(crate) gpu_id: Option<u64>,
    pub(crate) gpu_active: bool,
    pub(crate) p2d_deferred: bool,
    pub(crate) dirty_gen: u64,
    pub(crate) flushed_gen: u64,
    /// Conservative vertical dirty row band `[dirty_y0..dirty_y1)` inside the
    /// CPU backing store (`dirty_y0 >= dirty_y1` means every pixel is `[0,0,0,0]`).
    pub(crate) dirty_y0: i32,
    pub(crate) dirty_y1: i32,
    /// Set once JS accesses internal `_buf`, disabling in-place backing reuse.
    pub(crate) buf_exposed: bool,
    pub(crate) last_fill_str: ColorStr,
    pub(crate) last_fill_rgba: [u8; 4],
    pub(crate) fill_rgba: Option<[u8; 4]>,
    pub(crate) fill_is_obj: bool,
    pub(crate) last_stroke_str: ColorStr,
    pub(crate) last_stroke_rgba: [u8; 4],
    pub(crate) stroke_rgba: Option<[u8; 4]>,
    pub(crate) stroke_is_obj: bool,
    pub(crate) global_alpha: f64,
    pub(crate) line_width: f64,
    pub(crate) global_composite_op: &'static str,
    pub(crate) global_composite_default: bool,
    pub(crate) text_align: &'static str,
    pub(crate) text_baseline: &'static str,
    pub(crate) line_cap: &'static str,
    pub(crate) line_join: &'static str,
    pub(crate) has_line_dash: bool,
    pub(crate) has_line_dash_stack: Vec<bool>,
    pub(crate) style_stack: Vec<NativeStyleSnap>,
    pub(crate) cached_fill_lut: Option<Box<CachedBlendLut>>,
    pub(crate) cached_stroke_lut: Option<Box<CachedBlendLut>>,
    pub(crate) font: Option<std::rc::Rc<CachedC2dFont>>,
    pub(crate) font_stack: Vec<Option<std::rc::Rc<CachedC2dFont>>>,
    pub(crate) font_platform: Option<&'static str>,
    pub(crate) cold_attrs: Option<std::rc::Rc<super::canvas2d_cold_attrs::NativeColdAttrs>>,
    pub(crate) cold_attrs_stack:
        Vec<Option<std::rc::Rc<super::canvas2d_cold_attrs::NativeColdAttrs>>>,
}

impl NativeC2dState {
    fn new(
        w: i32,
        h: i32,
        canvas_nid: i32,
        backing_store: Option<v8::SharedRef<v8::BackingStore>>,
    ) -> Self {
        Self {
            w,
            h,
            canvas_nid,
            backing_store,
            mat: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            mat_stack: Vec::new(),
            clip: C2dClip::None,
            clip_stack: Vec::new(),
            attr_ver: 0,
            attr_ver_stack: Vec::new(),
            cached_attr_snap_ver: u64::MAX,
            path: NativePath2D::default(),
            fast_circle: None,
            gpu_id: None,
            gpu_active: false,
            p2d_deferred: false,
            dirty_gen: 1,
            flushed_gen: 0,
            dirty_y0: h,
            dirty_y1: 0,
            buf_exposed: false,
            last_fill_str: ColorStr::from_str("#000000"),
            last_fill_rgba: [0, 0, 0, 255],
            fill_rgba: Some([0, 0, 0, 255]),
            fill_is_obj: false,
            last_stroke_str: ColorStr::from_str("#000000"),
            last_stroke_rgba: [0, 0, 0, 255],
            stroke_rgba: Some([0, 0, 0, 255]),
            stroke_is_obj: false,
            global_alpha: 1.0,
            line_width: 1.0,
            global_composite_op: "source-over",
            global_composite_default: true,
            text_align: "start",
            text_baseline: "alphabetic",
            line_cap: "butt",
            line_join: "miter",
            has_line_dash: false,
            has_line_dash_stack: Vec::new(),
            style_stack: Vec::new(),
            cached_fill_lut: None,
            cached_stroke_lut: None,
            font: None,
            font_stack: Vec::new(),
            font_platform: None,
            cold_attrs: None,
            cold_attrs_stack: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(w: i32, h: i32) -> Self {
        Self::new(w, h, -1, None)
    }

    #[inline]
    pub(crate) fn bump_dirty(&mut self) {
        self.dirty_y0 = 0;
        self.dirty_y1 = self.h;
        let next = self.dirty_gen.wrapping_add(1);
        self.dirty_gen = if next == 0 { 1 } else { next };
    }

    #[inline]
    pub(crate) fn bump_dirty_rows(&mut self, y0: i32, y1: i32) {
        let c0 = y0.clamp(0, self.h);
        let c1 = y1.clamp(0, self.h);
        if c0 < c1 {
            if c0 < self.dirty_y0 {
                self.dirty_y0 = c0;
            }
            if c1 > self.dirty_y1 {
                self.dirty_y1 = c1;
            }
        }
        let next = self.dirty_gen.wrapping_add(1);
        self.dirty_gen = if next == 0 { 1 } else { next };
    }

    #[inline]
    pub(crate) fn materialize_fast_circle(&mut self) {
        if let Some(fc) = self.fast_circle.take() {
            self.path
                .ellipse(fc.cx, fc.cy, fc.r, fc.r, 0.0, fc.start, fc.end, fc.ccw);
            if fc.closed {
                self.path.close_path();
            }
        }
    }

    #[inline]
    pub(crate) fn exec_path_cmd(&mut self, cmd: C2dPathCmd) {
        match cmd {
            C2dPathCmd::Clear => {
                self.fast_circle = None;
                if !self.path.subs.is_empty() || self.path.cur_sub.is_some() {
                    self.path.clear();
                }
            }
            C2dPathCmd::ClosePath => {
                if let Some(fc) = &mut self.fast_circle {
                    fc.closed = true;
                } else {
                    self.path.close_path();
                }
            }
            C2dPathCmd::Arc(x, y, r, s, e, ccw)
                if self.path.subs.is_empty()
                    && self.fast_circle.is_none()
                    && !self.p2d_deferred
                    && is_full_circle_arc(r, s, e, ccw) =>
            {
                self.fast_circle = Some(FastCircle {
                    cx: x,
                    cy: y,
                    r,
                    start: s,
                    end: e,
                    ccw,
                    closed: false,
                });
            }
            other => {
                if self.fast_circle.is_some() {
                    self.materialize_fast_circle();
                }
                self.path.exec_cmd(other);
            }
        }
    }
}

#[derive(Default)]
struct C2dNativeTable {
    last_id: Cell<u64>,
    last_idx: Cell<usize>,
    entries: Vec<(u64, NativeC2dState)>,
    index: HashMap<u64, usize>,
    color_cache: ColorParseCache,
}

impl C2dNativeTable {
    #[inline]
    fn get(&self, id: u64) -> Option<&NativeC2dState> {
        if id == 0 {
            return None;
        }
        if self.last_id.get() == id {
            return self.entries.get(self.last_idx.get()).map(|(_, s)| s);
        }
        let &idx = self.index.get(&id)?;
        self.last_id.set(id);
        self.last_idx.set(idx);
        self.entries.get(idx).map(|(_, s)| s)
    }

    #[inline]
    fn get_mut(&mut self, id: u64) -> Option<&mut NativeC2dState> {
        if id == 0 {
            return None;
        }
        if self.last_id.get() == id {
            return self.entries.get_mut(self.last_idx.get()).map(|(_, s)| s);
        }
        let &idx = self.index.get(&id)?;
        self.last_id.set(id);
        self.last_idx.set(idx);
        self.entries.get_mut(idx).map(|(_, s)| s)
    }

    fn insert(&mut self, id: u64, state: NativeC2dState) {
        if let Some(&idx) = self.index.get(&id) {
            self.entries[idx].1 = state;
            self.last_id.set(id);
            self.last_idx.set(idx);
        } else {
            let idx = self.entries.len();
            self.entries.push((id, state));
            self.index.insert(id, idx);
            self.last_id.set(id);
            self.last_idx.set(idx);
        }
    }

    fn remove(&mut self, id: u64) -> Option<NativeC2dState> {
        let idx = self.index.remove(&id)?;
        let (_, removed) = self.entries.swap_remove(idx);
        if let Some(&(moved_id, _)) = self.entries.get(idx) {
            self.index.insert(moved_id, idx);
            if self.last_id.get() == moved_id {
                self.last_idx.set(idx);
            }
        }
        if self.last_id.get() == id {
            self.last_id.set(0);
            self.last_idx.set(0);
        }
        Some(removed)
    }
}

thread_local! {
    static C2D_NATIVE: RefCell<C2dNativeTable> = RefCell::new(C2dNativeTable::default());
    static DEAD_C2D_IDS: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static C2D_HAS_DEAD: Cell<bool> = const { Cell::new(false) };
    static C2D_FONT_LRU: RefCell<Vec<std::rc::Rc<CachedC2dFont>>> = const { RefCell::new(Vec::new()) };
}

#[inline]
fn font_uses_viewport_unit(s: &str) -> bool {
    s.as_bytes().windows(2).any(|w| {
        let (a, c) = (w[0].to_ascii_lowercase(), w[1].to_ascii_lowercase());
        (a == b'v' && matches!(c, b'w' | b'h' | b'm')) || (a == b'c' && c == b'q')
    })
}

pub(crate) fn c2d_font_lru_put(cf: &std::rc::Rc<CachedC2dFont>) {
    if cf.raw_input.is_empty() || font_uses_viewport_unit(&cf.raw_input) {
        return;
    }
    C2D_FONT_LRU.with(|c| {
        let mut v = c.borrow_mut();
        if let Some(pos) = v.iter().position(|f| f.raw_input == cf.raw_input) {
            v[pos] = std::rc::Rc::clone(cf);
            return;
        }
        if v.len() >= 32 {
            v.remove(0);
        }
        v.push(std::rc::Rc::clone(cf));
    });
}

#[inline]
pub(crate) fn try_fast_set_font_from_lru(id: u64, raw: &str) -> bool {
    if with_c2d_native(id, |ns| {
        ns.font.as_ref().is_some_and(|f| f.raw_input == raw)
    })
    .unwrap_or(false)
    {
        return true;
    }
    if raw.is_empty() || font_uses_viewport_unit(raw) {
        return false;
    }
    let cached = C2D_FONT_LRU.with(|c| c.borrow().iter().find(|f| f.raw_input == raw).cloned());
    let Some(rc) = cached else {
        return false;
    };
    with_c2d_native_mut(id, |ns| ns.font = Some(rc)).is_some()
}

/// Queue a GC-collected `c2d_id` for deferred removal from `C2D_NATIVE` (safe inside V8 GC callbacks).
#[inline]
pub(crate) fn enqueue_dead_c2d_id(id: u64) {
    if id != 0 {
        let _ = DEAD_C2D_IDS.try_with(|q| {
            if let Ok(mut v) = q.try_borrow_mut() {
                v.push(id);
                let _ = C2D_HAS_DEAD.try_with(|f| f.set(true));
            }
        });
    }
}

#[inline(always)]
pub(crate) fn has_dead_c2d_ids() -> bool {
    C2D_HAS_DEAD.try_with(Cell::get).unwrap_or(false)
}

#[inline]
pub(crate) fn take_dead_c2d_ids() -> Vec<u64> {
    if !has_dead_c2d_ids() {
        return Vec::new();
    }
    let _ = C2D_HAS_DEAD.try_with(|f| f.set(false));
    DEAD_C2D_IDS
        .try_with(|q| {
            q.try_borrow_mut()
                .map(|mut v| std::mem::take(&mut *v))
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

#[inline]
pub(crate) fn remove_c2d_native(id: u64) {
    if id != 0 {
        remove_c2d_native_batch(&[id]);
    }
}

pub(crate) fn remove_c2d_native_batch(ids: &[u64]) {
    if ids.is_empty() {
        return;
    }
    let _ = C2D_NATIVE.try_with(|map| {
        if let Ok(mut tbl) = map.try_borrow_mut() {
            for &id in ids {
                let _ = tbl.remove(id);
            }
        }
    });
}

/// Drop `NativeC2dState` (and its `BackingStore`) for any canvas whose owning `DomTree` node was freed.
pub(crate) fn purge_dead_c2d_native_in_dom(dom: &diting_dom::DomTree) -> Vec<u64> {
    let mut dead: Vec<u64> = Vec::new();
    let _ = C2D_NATIVE.try_with(|map| {
        let Ok(tbl) = map.try_borrow() else { return };
        if tbl.entries.is_empty() {
            return;
        }
        let view = dom.read_view();
        for &(id, ref st) in &tbl.entries {
            if st.canvas_nid >= 0
                && view
                    .get(diting_dom::NodeId::new(st.canvas_nid as u32))
                    .is_none()
            {
                dead.push(id);
            }
        }
    });
    remove_c2d_native_batch(&dead);
    dead
}

/// Synchronously drop `NativeC2dState` (and its multi-MB `BackingStore`) for canvases in `dead_nids`.
pub(crate) fn purge_c2d_native_for_nids(dead_nids: &[i32]) {
    if dead_nids.is_empty() {
        return;
    }
    let mut dead: Vec<u64> = Vec::new();
    let _ = C2D_NATIVE.try_with(|map| {
        let Ok(tbl) = map.try_borrow() else { return };
        let active: Vec<(i32, u64)> = tbl
            .entries
            .iter()
            .filter_map(|&(id, ref st)| (st.canvas_nid >= 0).then_some((st.canvas_nid, id)))
            .collect();
        if active.is_empty() {
            return;
        }
        if active.len() <= 16 {
            for &dn in dead_nids {
                if dn >= 0 {
                    dead.extend(
                        active
                            .iter()
                            .filter_map(|&(cn, id)| (cn == dn).then_some(id)),
                    );
                }
            }
        } else {
            let mut by_nid: HashMap<i32, Vec<u64>> = HashMap::with_capacity(active.len());
            for (cn, id) in active {
                by_nid.entry(cn).or_default().push(id);
            }
            for &dn in dead_nids {
                if let Some(ids) = by_nid.remove(&dn) {
                    dead.extend(ids);
                }
            }
        }
    });
    remove_c2d_native_batch(&dead);
}

#[inline(always)]
pub(crate) fn stamp_c2d_id_fast(obj: Local<'_, v8::Object>, id: u64) {
    if obj.internal_field_count() == C2D_PACKED_FIELD_COUNT && id < (1u64 << 44) {
        let packed = (C2D_PACKED_MAGIC << 45) | ((id as usize) << 1);
        obj.set_aligned_pointer_in_internal_field(
            0,
            packed as *const std::ffi::c_void,
            crate::dom_wrapper::DOM_PTR_TAG,
        );
    }
}

/// Zero-`PinScope` fast path reading `c2d_id` from a 6-field Canvas2D wrapper.
#[inline(always)]
pub(crate) fn c2d_id_fast(obj: Local<'_, v8::Object>) -> Option<u64> {
    if obj.internal_field_count() != C2D_PACKED_FIELD_COUNT {
        return None;
    }
    // SAFETY: `C2D_PACKED_FIELD_COUNT` (6) is exclusively used by Canvas2D
    // context wrappers stamped via `stamp_c2d_id_fast` with `DOM_PTR_TAG`.
    let packed = unsafe {
        obj.get_aligned_pointer_from_internal_field(0, crate::dom_wrapper::DOM_PTR_TAG) as usize
    };
    if (packed >> 45) != C2D_PACKED_MAGIC {
        return None;
    }
    let id = ((packed & ((1usize << 45) - 1)) >> 1) as u64;
    (id >= 1).then_some(id)
}

#[inline]
pub(crate) fn c2d_id_of(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Object>,
) -> Option<u64> {
    if let Some(id) = c2d_id_fast(ctx) {
        return Some(id);
    }
    let v = priv_get(scope, ctx, PRIV_C2D_ID)?;
    let n = v.number_value(scope)?;
    (n.is_finite() && n >= 1.0).then_some(n as u64)
}

#[inline]
pub(crate) fn c2d_id_of_st(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
) -> Option<u64> {
    let n = prop_f64(scope, st, "c2dId")?;
    (n.is_finite() && n >= 1.0).then_some(n as u64)
}

#[inline]
pub(crate) fn with_c2d_native<R>(id: u64, f: impl FnOnce(&NativeC2dState) -> R) -> Option<R> {
    C2D_NATIVE.with(|map| map.borrow().get(id).map(f))
}

#[inline]
pub(crate) fn with_c2d_native_mut<R>(
    id: u64,
    f: impl FnOnce(&mut NativeC2dState) -> R,
) -> Option<R> {
    C2D_NATIVE.with(|map| map.borrow_mut().get_mut(id).map(f))
}

#[inline]
pub(crate) fn reset_c2d_native(id: u64) {
    let _ = with_c2d_native_mut(id, |ns| {
        ns.mat = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        ns.mat_stack.clear();
        ns.clip = C2dClip::None;
        ns.clip_stack.clear();
        ns.attr_ver = 0;
        ns.attr_ver_stack.clear();
        ns.cached_attr_snap_ver = u64::MAX;
        ns.path.clear();
        ns.fast_circle = None;
        ns.p2d_deferred = false;
        ns.last_fill_str.set_str("#000000");
        ns.last_fill_rgba = [0, 0, 0, 255];
        ns.fill_rgba = Some([0, 0, 0, 255]);
        ns.fill_is_obj = false;
        ns.last_stroke_str.set_str("#000000");
        ns.last_stroke_rgba = [0, 0, 0, 255];
        ns.stroke_rgba = Some([0, 0, 0, 255]);
        ns.stroke_is_obj = false;
        ns.global_alpha = 1.0;
        ns.line_width = 1.0;
        ns.global_composite_op = "source-over";
        ns.global_composite_default = true;
        ns.text_align = "start";
        ns.text_baseline = "alphabetic";
        ns.line_cap = "butt";
        ns.line_join = "miter";
        ns.has_line_dash = false;
        ns.has_line_dash_stack.clear();
        ns.style_stack.clear();
        ns.font = None;
        ns.font_stack.clear();
        ns.cold_attrs = None;
        ns.cold_attrs_stack.clear();
    });
}

#[inline]
pub(crate) fn bump_c2d_attr_ver(scope: &mut v8::PinScope<'_, '_>, ctx: Local<'_, v8::Object>) {
    if let Some(id) = c2d_id_of(scope, ctx) {
        let _ = with_c2d_native_mut(id, |ns| {
            ns.attr_ver = ns.attr_ver.wrapping_add(1);
        });
    }
}

/// Single-TLS paint style setter: checks unchanged `last_*_str`, parses via the
/// table-embedded `ColorParseCache`, and returns `true` when the style changed.
#[inline]
pub(crate) fn set_c2d_paint_str_by_id(id: u64, is_fill: bool, raw: &str) -> bool {
    C2D_NATIVE.with(|map| {
        let mut tbl = map.borrow_mut();
        let idx = if tbl.last_id.get() == id {
            tbl.last_idx.get()
        } else if let Some(&i) = tbl.index.get(&id) {
            tbl.last_id.set(id);
            tbl.last_idx.set(i);
            i
        } else {
            return false;
        };
        let Some((_, ns)) = tbl.entries.get_mut(idx) else {
            return false;
        };
        if is_fill {
            if !ns.fill_is_obj && ns.fill_rgba.is_some() && ns.last_fill_str.as_str() == raw {
                return false;
            }
        } else if !ns.stroke_is_obj
            && ns.stroke_rgba.is_some()
            && ns.last_stroke_str.as_str() == raw
        {
            return false;
        }
        let rgba = tbl.color_cache.parse(raw);
        let ns = &mut tbl.entries[idx].1;
        if is_fill {
            ns.last_fill_str.set_str(raw);
            ns.last_fill_rgba = rgba;
            ns.fill_rgba = Some(rgba);
            ns.fill_is_obj = false;
        } else {
            ns.last_stroke_str.set_str(raw);
            ns.last_stroke_rgba = rgba;
            ns.stroke_rgba = Some(rgba);
            ns.stroke_is_obj = false;
        }
        true
    })
}

#[inline]
fn parse_color_cached_slot(id: u64, is_fill: bool, raw: &str) -> [u8; 4] {
    if raw.is_empty() {
        return [0, 0, 0, 255];
    }
    C2D_NATIVE.with(|map| {
        let mut tbl = map.borrow_mut();
        if let Some(&idx) = (tbl.last_id.get() == id)
            .then_some(tbl.last_idx.get())
            .as_ref()
            .or_else(|| tbl.index.get(&id))
            && idx < tbl.entries.len()
        {
            let ns = &tbl.entries[idx].1;
            if is_fill && ns.last_fill_str.as_str() == raw {
                return ns.last_fill_rgba;
            }
            if !is_fill && ns.last_stroke_str.as_str() == raw {
                return ns.last_stroke_rgba;
            }
            let rgba = tbl.color_cache.parse(raw);
            let ns = &mut tbl.entries[idx].1;
            if is_fill {
                ns.last_fill_str.set_str(raw);
                ns.last_fill_rgba = rgba;
            } else {
                ns.last_stroke_str.set_str(raw);
                ns.last_stroke_rgba = rgba;
            }
            return rgba;
        }
        parse_css_color(raw)
    })
}

#[inline]
pub(crate) fn parse_color_cached_fill(id: u64, raw: &str) -> [u8; 4] {
    parse_color_cached_slot(id, true, raw)
}

#[inline]
pub(crate) fn parse_color_cached_stroke(id: u64, raw: &str) -> [u8; 4] {
    parse_color_cached_slot(id, false, raw)
}

pub(crate) fn c2d_invalidate_font(scope: &mut v8::PinScope<'_, '_>, ctx: Local<'_, v8::Object>) {
    if let Some(id) = c2d_id_of(scope, ctx) {
        let _ = with_c2d_native_mut(id, |ns| ns.font = None);
    }
}

#[inline]
pub(crate) fn c2d_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if ctx.internal_field_count() == C2D_PACKED_FIELD_COUNT
        && let Some(raw) = ctx.get_internal_field(scope, 1)
        && let Ok(val) = Local::<v8::Value>::try_from(raw)
        && let Ok(obj) = Local::<v8::Object>::try_from(val)
    {
        return Some(obj);
    }
    priv_get_obj(scope, ctx, PRIV_C2D_ST)
}

#[inline]
pub(crate) fn c2d_ab_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::ArrayBuffer>> {
    if ctx.internal_field_count() == C2D_PACKED_FIELD_COUNT
        && let Some(raw) = ctx.get_internal_field(scope, 2)
        && let Ok(val) = Local::<v8::Value>::try_from(raw)
        && let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val)
    {
        return Some(ab);
    }
    let k = istr(scope, b"ab");
    st.get(scope, k.into())
        .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
}

pub(crate) fn init_c2d_state(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Object>,
    w: i32,
    h: i32,
    reset_comp: bool,
) {
    crate::dom_wrapper::drain_dead_c2d_native_for_scope(scope);
    let prev_st = c2d_state(scope, _global, ctx);
    let old_id = c2d_id_of(scope, ctx);
    let (old_had_gpu, old_canvas_nid, old_w, old_h, old_buf_exposed, old_dirty_y0, old_dirty_y1) =
        old_id
            .and_then(|id| {
                with_c2d_native(id, |ns| {
                    (
                        ns.gpu_id.is_some_and(|gid| gid != 0),
                        ns.canvas_nid,
                        ns.w,
                        ns.h,
                        ns.buf_exposed,
                        ns.dirty_y0,
                        ns.dirty_y1,
                    )
                })
            })
            .unwrap_or((false, -1, -1, -1, true, 0, 0));
    let canvas_nid = if old_canvas_nid >= 0 {
        old_canvas_nid
    } else {
        priv_get_obj(
            scope,
            ctx,
            crate::webidl::core::runtime_shims::PRIV_LIFT_SLOT,
        )
        .and_then(|ls| prop_obj(scope, ls, "canvas"))
        .and_then(|c| crate::dom_wrapper::dom_node_nid(scope, c))
        .unwrap_or(-1)
    };
    let w = w.clamp(0, 16384);
    let h = h.clamp(0, 16384);
    let byte_len = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if byte_len > MAX_C2D_BYTES {
        return;
    }
    let is_packed = ctx.internal_field_count() == C2D_PACKED_FIELD_COUNT;
    // Same-dimension resize fast path (e.g. Chart.js `canvas.width = w; canvas.height = h`
    // or `canvas.width = canvas.width` reset): reuse existing ArrayBuffer/BackingStore
    // without allocating a fresh multi-MB buffer and zero ONLY the dirty row band
    // (0 bytes `__bzero` when the canvas is already clean!).
    if is_packed
        && !old_had_gpu
        && !old_buf_exposed
        && old_w == w
        && old_h == h
        && let (Some(id), Some(st)) = (old_id, prev_st)
        && let Some(old_ab) = c2d_ab_of(scope, ctx, st)
        && old_ab.byte_length() == byte_len
        && !old_ab.was_detached()
    {
        let reused = with_c2d_native_mut(id, |ns| {
            let Some(store) = ns.backing_store.as_deref() else {
                return false;
            };
            if store.len() != byte_len {
                return false;
            }
            if old_dirty_y0 < old_dirty_y1 && w > 0 && h > 0 {
                let cy0 = old_dirty_y0.clamp(0, h);
                let cy1 = old_dirty_y1.clamp(0, h);
                if cy0 < cy1 {
                    let _ = c2d_clear_rect_unclipped(store, w, h, 0, cy0, w, cy1);
                }
            }
            ns.dirty_y0 = h;
            ns.dirty_y1 = 0;
            ns.dirty_gen = 1;
            ns.flushed_gen = 0;
            true
        })
        .unwrap_or(false);
        if reused {
            reset_c2d_native(id);
            let stack = v8::Array::new(scope, 0);
            set_prop(scope, st, "stack", stack.into());
            let tk = istr(scope, b"tainted");
            if st.has_own_property(scope, tk.into()) == Some(true) {
                let fv = v8::Boolean::new(scope, false);
                let _ = st.set(scope, tk.into(), fv.into());
            }
            let undef = v8::undefined(scope);
            ctx.set_internal_field(3, undef.into());
            ctx.set_internal_field(4, undef.into());
            ctx.set_internal_field(5, stack.into());
            let _ = reset_comp;
            return;
        }
    }
    let ab = v8::ArrayBuffer::new(scope, byte_len);
    let Some(buf) = v8::Uint8ClampedArray::new(scope, ab, 0, byte_len) else {
        return;
    };
    let st = v8::Object::new(scope);
    let wv = v8::Integer::new(scope, w);
    let hv = v8::Integer::new(scope, h);
    set_prop(scope, st, "w", wv.into());
    set_prop(scope, st, "h", hv.into());
    set_prop(scope, st, "ab", ab.into());
    set_prop(scope, st, "buf", buf.into());

    let backing = Some(ab.get_backing_store());
    let c2d_id = if let Some(id) = old_id {
        C2D_NATIVE.with(|map| {
            map.borrow_mut()
                .insert(id, NativeC2dState::new(w, h, canvas_nid, backing));
        });
        id
    } else {
        let id = NEXT_C2D_ID.fetch_add(1, Ordering::Relaxed);
        C2D_NATIVE.with(|map| {
            map.borrow_mut()
                .insert(id, NativeC2dState::new(w, h, canvas_nid, backing));
        });
        if !is_packed {
            let id_v = v8::Number::new(scope, id as f64);
            priv_set(scope, ctx, PRIV_C2D_ID, id_v.into());
        }
        id
    };
    crate::dom_wrapper::register_c2d_weak(scope, c2d_id, ctx);
    set_prop_f64(scope, st, "c2dId", c2d_id as f64);

    let stack = v8::Array::new(scope, 0);
    set_prop(scope, st, "stack", stack.into());
    // Skip `init_gpu_canvas` destruction path when no GPU backing was ever allocated (`gpu_id == 0`/`None`).
    let gpu_prev_st = if old_id.is_some() && !old_had_gpu {
        None
    } else {
        prev_st
    };
    super::canvas2d_gpu::init_gpu_canvas(scope, gpu_prev_st, st, c2d_id, w, h);

    if is_packed {
        let undef = v8::undefined(scope);
        stamp_c2d_id_fast(ctx, c2d_id);
        ctx.set_internal_field(1, st.into());
        ctx.set_internal_field(2, ab.into());
        ctx.set_internal_field(3, undef.into());
        ctx.set_internal_field(4, undef.into());
        ctx.set_internal_field(5, stack.into());
        // Packed 6-field Canvas2D contexts store `c2d_id` (slot 0), `st` (slot 1),
        // `ab` (slot 2), cached paint strings (slots 3/4), and `stack` (slot 5)
        // in internal fields, and `NativeC2dState::new` already initializes all 8
        // hot style/font defaults. Skipping `priv_set` on `ctx` keeps every
        // canvas wrapper's V8 Map 100% immutable and monomorphic (zero `MigrateToMap`).
        let _ = reset_comp;
        return;
    }
    priv_set(scope, ctx, PRIV_C2D_ST, st.into());
    if let Some(attr_st) = priv_get_obj(scope, ctx, PRIV_C2D_ATTR) {
        super::canvas_api::fill_state_defaults(scope, attr_st);
    }
    let undef = v8::undefined(scope);
    priv_set(scope, ctx, PRIV_C2D_FONT, undef.into());

    let blk = v8_str(scope, "#000000");
    let one = v8::Number::new(scope, 1.0);
    let fnt = v8_str(scope, "10px sans-serif");
    let start_s = v8_str(scope, "start");
    let alpha_s = v8_str(scope, "alphabetic");
    let comp = v8_str(scope, "source-over");
    let _ = reset_comp;
    set_prop(scope, ctx, "fillStyle", blk.into());
    set_prop(scope, ctx, "strokeStyle", blk.into());
    set_prop(scope, ctx, "lineWidth", one.into());
    set_prop(scope, ctx, "font", fnt.into());
    set_prop(scope, ctx, "textAlign", start_s.into());
    set_prop(scope, ctx, "textBaseline", alpha_s.into());
    set_prop(scope, ctx, "globalAlpha", one.into());
    set_prop(scope, ctx, "globalCompositeOperation", comp.into());
}

#[inline]
pub(crate) fn read_mat_native(id: u64) -> [f64; 6] {
    with_c2d_native(id, |ns| ns.mat).unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])
}

#[inline]
pub(crate) fn write_mat_native(id: u64, m: [f64; 6]) {
    let _ = with_c2d_native_mut(id, |ns| ns.mat = m);
}

#[inline]
pub(crate) fn mul_mat(m: [f64; 6], o: [f64; 6]) -> [f64; 6] {
    [
        m[0] * o[0] + m[2] * o[1],
        m[1] * o[0] + m[3] * o[1],
        m[0] * o[2] + m[2] * o[3],
        m[1] * o[2] + m[3] * o[3],
        m[0] * o[4] + m[2] * o[5] + m[4],
        m[1] * o[4] + m[3] * o[5] + m[5],
    ]
}

#[inline]
pub(crate) fn tp_pt(m: [f64; 6], x: f64, y: f64) -> [f64; 2] {
    [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
}

#[inline]
pub(crate) fn inv_pt(m: [f64; 6], x: f64, y: f64) -> [f64; 2] {
    let det = m[0] * m[3] - m[1] * m[2];
    if det == 0.0 || !det.is_finite() {
        return [x, y];
    }
    [
        (m[3] * (x - m[4]) - m[2] * (y - m[5])) / det,
        (m[0] * (y - m[5]) - m[1] * (x - m[4])) / det,
    ]
}

#[inline]
pub(crate) fn mark_c2d_dirty_native(id: u64) {
    let _ = with_c2d_native_mut(id, |ns| {
        ns.bump_dirty();
    });
}

#[inline]
pub(crate) fn mark_c2d_dirty(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) {
    if let Some(id) = c2d_id_of_st(scope, st) {
        mark_c2d_dirty_native(id);
    }
}

/// Fast bulk axis-aligned unclipped rectangle fill directly on the V8 backing
/// store (`&[Cell<u8>]`). Caller guarantees `0 <= x0 < x1 <= w` and `0 <= y0 < y1 <= h`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn c2d_fill_rect_unclipped(
    buf: &[Cell<u8>],
    w: i32,
    h: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    global_alpha: f64,
    rgba: [u8; 4],
) -> bool {
    if w <= 0 || h <= 0 || x0 >= x1 || y0 >= y1 || rgba[3] == 0 || global_alpha <= 0.0 {
        return false;
    }
    let stride = (w as usize).saturating_mul(4);
    let row_start_off = (x0 as usize).saturating_mul(4);
    let row_end_off = (x1 as usize).saturating_mul(4);
    let full_width = x0 == 0 && x1 == w;

    if global_alpha >= 1.0 && rgba[3] == 255 {
        if full_width {
            let start = (y0 as usize).saturating_mul(stride);
            let end = ((y1 as usize).saturating_mul(stride)).min(buf.len());
            if start >= end {
                return false;
            }
            fill_opaque_slice(&buf[start..end], rgba);
            return true;
        }
        let mut wrote = false;
        for py in (y0 as usize)..(y1 as usize) {
            let row_off = py.saturating_mul(stride);
            let start = row_off.saturating_add(row_start_off);
            let end = row_off.saturating_add(row_end_off).min(buf.len());
            if start >= end {
                break;
            }
            fill_opaque_slice(&buf[start..end], rgba);
            wrote = true;
        }
        return wrote;
    }

    if global_alpha >= 1.0
        && rgba[3] > 0
        && rgba[3] < 255
        && ((buf.as_ptr() as usize) & 3) == 0
        && buf.len() >= (h as usize).saturating_mul(stride)
    {
        return super::canvas2d_circle::blend::fill_rect_aligned_fast255(
            buf, w, x0, y0, x1, y1, rgba,
        );
    }

    let alpha = (f64::from(rgba[3]) / 255.0) * global_alpha;
    let inv = 1.0 - alpha;
    let sr = f64::from(rgba[0]) * alpha;
    let sg = f64::from(rgba[1]) * alpha;
    let sb = f64::from(rgba[2]) * alpha;
    let sa = f64::from(rgba[3]) * alpha;
    let npix = ((x1 - x0) as usize).saturating_mul((y1 - y0) as usize);

    if npix >= 64 {
        let mut lut_r = [0u8; 256];
        let mut lut_g = [0u8; 256];
        let mut lut_b = [0u8; 256];
        let mut lut_a = [0u8; 256];
        for d in 0..256usize {
            let df = (d as f64) * inv;
            lut_r[d] = js_round(sr + df) as u8;
            lut_g[d] = js_round(sg + df) as u8;
            lut_b[d] = js_round(sb + df) as u8;
            lut_a[d] = js_round(sa + df).min(255.0) as u8;
        }
        if full_width {
            let start = (y0 as usize).saturating_mul(stride);
            let end = ((y1 as usize).saturating_mul(stride)).min(buf.len());
            if start >= end {
                return false;
            }
            for px in buf[start..end].as_chunks::<4>().0 {
                px[0].set(lut_r[px[0].get() as usize]);
                px[1].set(lut_g[px[1].get() as usize]);
                px[2].set(lut_b[px[2].get() as usize]);
                px[3].set(lut_a[px[3].get() as usize]);
            }
            return true;
        }
        let mut wrote = false;
        for py in (y0 as usize)..(y1 as usize) {
            let row_off = py.saturating_mul(stride);
            let start = row_off.saturating_add(row_start_off);
            let end = row_off.saturating_add(row_end_off).min(buf.len());
            if start >= end {
                break;
            }
            for px in buf[start..end].as_chunks::<4>().0 {
                px[0].set(lut_r[px[0].get() as usize]);
                px[1].set(lut_g[px[1].get() as usize]);
                px[2].set(lut_b[px[2].get() as usize]);
                px[3].set(lut_a[px[3].get() as usize]);
            }
            wrote = true;
        }
        return wrote;
    }

    let mut wrote = false;
    for py in (y0 as usize)..(y1 as usize) {
        let row_off = py.saturating_mul(stride);
        let start = row_off.saturating_add(row_start_off);
        let end = row_off.saturating_add(row_end_off).min(buf.len());
        if start >= end {
            break;
        }
        for px in buf[start..end].as_chunks::<4>().0 {
            px[0].set(js_round(sr + f64::from(px[0].get()) * inv) as u8);
            px[1].set(js_round(sg + f64::from(px[1].get()) * inv) as u8);
            px[2].set(js_round(sb + f64::from(px[2].get()) * inv) as u8);
            px[3].set(js_round(sa + f64::from(px[3].get()) * inv).min(255.0) as u8);
        }
        wrote = true;
    }
    wrote
}

/// Fast bulk axis-aligned unclipped zero-fill for `clearRect`.
pub(crate) fn c2d_clear_rect_unclipped(
    buf: &[Cell<u8>],
    w: i32,
    h: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) -> bool {
    if w <= 0 || h <= 0 || x0 >= x1 || y0 >= y1 {
        return false;
    }
    let stride = (w as usize).saturating_mul(4);
    if x0 == 0 && x1 == w {
        let start = (y0 as usize).saturating_mul(stride);
        let end = ((y1 as usize).saturating_mul(stride)).min(buf.len());
        if start >= end {
            return false;
        }
        // SAFETY: `buf` is a `&[Cell<u8>]` on the single-threaded V8 isolate;
        // `Cell<u8>` has identical layout to `u8`.
        unsafe {
            std::ptr::write_bytes(buf[start..end].as_ptr() as *mut u8, 0, end - start);
        }
        return true;
    }
    let row_start_off = (x0 as usize).saturating_mul(4);
    let row_end_off = (x1 as usize).saturating_mul(4);
    let mut wrote = false;
    for py in (y0 as usize)..(y1 as usize) {
        let row_off = py.saturating_mul(stride);
        let start = row_off.saturating_add(row_start_off);
        let end = row_off.saturating_add(row_end_off).min(buf.len());
        if start >= end {
            break;
        }
        // SAFETY: same single-threaded `Cell<u8>` layout invariant as above.
        unsafe {
            std::ptr::write_bytes(buf[start..end].as_ptr() as *mut u8, 0, end - start);
        }
        wrote = true;
    }
    wrote
}

#[derive(Clone, Copy)]
struct ScanEdge {
    y_min: f64,
    y_max: f64,
    x1: f64,
    y1: f64,
    dx_per_y: f64,
    dir: i32,
}

#[derive(Default)]
struct ScanScratch {
    edges: Vec<ScanEdge>,
    active: Vec<ScanEdge>,
    evs: Vec<(f64, i32)>,
}

thread_local! {
    static SCAN_SCRATCH: Cell<ScanScratch> = const {
        Cell::new(ScanScratch {
            edges: Vec::new(),
            active: Vec::new(),
            evs: Vec::new(),
        })
    };
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn push_scan_edge(
    edges: &mut Vec<ScanEdge>,
    ylo: &mut f64,
    yhi: &mut f64,
    min_yc: f64,
    max_yc: f64,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
) {
    if y1 == y2 || !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
        return;
    }
    let (y_min, y_max, dir) = if y2 > y1 { (y1, y2, 1) } else { (y2, y1, -1) };
    if y_max <= min_yc || y_min > max_yc {
        return;
    }
    let dx_per_y = (x2 - x1) / (y2 - y1);
    if !dx_per_y.is_finite() {
        return;
    }
    edges.push(ScanEdge {
        y_min,
        y_max,
        x1,
        y1,
        dx_per_y,
        dir,
    });
    *ylo = (*ylo).min(y_min);
    *yhi = (*yhi).max(y_max);
}

#[allow(clippy::too_many_arguments)]
fn run_scan_edges(
    scratch: &mut ScanScratch,
    ylo: f64,
    yhi: f64,
    evenodd: bool,
    w: i32,
    h: i32,
    clip_y: Option<(i32, i32)>,
    mut f: impl FnMut(i32, i32, i32),
) {
    if scratch.edges.is_empty() || !ylo.is_finite() || !yhi.is_finite() {
        return;
    }
    let (cy0, cy1) = clip_y.unwrap_or((0, h));
    if cy0 >= cy1 {
        return;
    }
    let py0 = (ylo.floor() as i32).max(0).max(cy0);
    let py1 = (yhi.ceil() as i32).min(h - 1).min(cy1 - 1);
    if py0 > py1 {
        return;
    }
    let use_active = scratch.edges.len() > 16;
    if use_active {
        scratch.edges.sort_by(|a, b| a.y_min.total_cmp(&b.y_min));
    }
    scratch.active.clear();
    let mut next_edge = 0usize;
    for py in py0..=py1 {
        let yc = py as f64 + 0.5;
        scratch.evs.clear();
        if use_active {
            while next_edge < scratch.edges.len() && scratch.edges[next_edge].y_min <= yc {
                let e = scratch.edges[next_edge];
                next_edge += 1;
                if yc < e.y_max {
                    scratch.active.push(e);
                }
            }
            scratch.active.retain(|e| yc < e.y_max);
            for e in &scratch.active {
                scratch.evs.push((e.x1 + (yc - e.y1) * e.dx_per_y, e.dir));
            }
        } else {
            for e in &scratch.edges {
                if e.y_min <= yc && yc < e.y_max {
                    scratch.evs.push((e.x1 + (yc - e.y1) * e.dx_per_y, e.dir));
                }
            }
        }
        if scratch.evs.is_empty() {
            continue;
        }
        if scratch.evs.len() == 2 {
            if scratch.evs[0].0.total_cmp(&scratch.evs[1].0) == std::cmp::Ordering::Greater {
                scratch.evs.swap(0, 1);
            }
        } else if scratch.evs.len() > 2 {
            scratch.evs.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        let mut wind = 0i32;
        let mut span = 0.0;
        let mut open = false;
        for &(ex, dw) in &scratch.evs {
            wind += dw;
            let inside = if evenodd { wind % 2 != 0 } else { wind != 0 };
            if inside && !open {
                span = ex;
                open = true;
            } else if !inside && open {
                let px0 = ((span - 0.5).ceil() as i32).max(0);
                let px1 = ((ex - 0.5).ceil() as i32).min(w);
                if px0 < px1 {
                    f(py, px0, px1);
                }
                open = false;
            }
        }
    }
}

#[inline]
fn return_scan_scratch(scratch: ScanScratch) {
    if scratch.edges.capacity() <= 4096
        && scratch.active.capacity() <= 4096
        && scratch.evs.capacity() <= 4096
    {
        SCAN_SCRATCH.with(|c| c.set(scratch));
    }
}

pub(crate) fn each_span(
    polys: &[Vec<[f64; 2]>],
    evenodd: bool,
    w: i32,
    h: i32,
    f: impl FnMut(i32, i32, i32),
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let mut scratch = SCAN_SCRATCH.with(Cell::take);
    scratch.edges.clear();
    let mut ylo = f64::INFINITY;
    let mut yhi = f64::NEG_INFINITY;
    let max_yc = (h - 1) as f64 + 0.5;
    for pts in polys {
        if pts.len() < 2 {
            continue;
        }
        let mut p = pts[0];
        for &pt in &pts[1..] {
            push_scan_edge(
                &mut scratch.edges,
                &mut ylo,
                &mut yhi,
                0.5,
                max_yc,
                p[0],
                p[1],
                pt[0],
                pt[1],
            );
            p = pt;
        }
        push_scan_edge(
            &mut scratch.edges,
            &mut ylo,
            &mut yhi,
            0.5,
            max_yc,
            p[0],
            p[1],
            pts[0][0],
            pts[0][1],
        );
    }
    run_scan_edges(&mut scratch, ylo, yhi, evenodd, w, h, None, f);
    return_scan_scratch(scratch);
}

/// Zero-allocation scanline rasterizer transforming `SubPath` vertices on the fly
/// with optional vertical clip band `clip_y = Some((y0, y1))`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn each_span_subs(
    subs: &[SubPath],
    m: [f64; 6],
    evenodd: bool,
    w: i32,
    h: i32,
    clip_y: Option<(i32, i32)>,
    f: impl FnMut(i32, i32, i32),
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let (cy0, cy1) = match clip_y {
        Some((y0, y1)) if y0 < y1 => (y0.max(0), y1.min(h)),
        Some(_) => return,
        None => (0, h),
    };
    if cy0 >= cy1 {
        return;
    }
    let mut scratch = SCAN_SCRATCH.with(Cell::take);
    scratch.edges.clear();
    let mut ylo = f64::INFINITY;
    let mut yhi = f64::NEG_INFINITY;
    let min_yc = cy0 as f64 + 0.5;
    let max_yc = (cy1 - 1) as f64 + 0.5;
    for s in subs {
        if s.pts.len() < 2 {
            continue;
        }
        let first = tp_pt(m, s.pts[0][0], s.pts[0][1]);
        let mut p = first;
        for &raw in &s.pts[1..] {
            let pt = tp_pt(m, raw[0], raw[1]);
            push_scan_edge(
                &mut scratch.edges,
                &mut ylo,
                &mut yhi,
                min_yc,
                max_yc,
                p[0],
                p[1],
                pt[0],
                pt[1],
            );
            p = pt;
        }
        push_scan_edge(
            &mut scratch.edges,
            &mut ylo,
            &mut yhi,
            min_yc,
            max_yc,
            p[0],
            p[1],
            first[0],
            first[1],
        );
    }
    run_scan_edges(&mut scratch, ylo, yhi, evenodd, w, h, Some((cy0, cy1)), f);
    return_scan_scratch(scratch);
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn stamp_seg_ref(
    buf: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    p: [f64; 2],
    q: [f64; 2],
    rad: i32,
    style: BlendStyleRef<'_>,
) {
    if style.is_transparent() {
        return;
    }
    let Some((cx0, cy0, cx1, cy1)) = clip.rect_bounds(w, h) else {
        return;
    };
    let rad = rad.clamp(1, w.max(h).max(1));
    let stride = (w as usize).saturating_mul(4);
    let full_buf = stride > 0 && buf.len() >= (h as usize).saturating_mul(stride);
    super::canvas2d_circle::stamp_seg_prepared(
        buf,
        clip.mask_slice(),
        w,
        h,
        stride,
        full_buf,
        cx0,
        cy0,
        cx1,
        cy1,
        p,
        q,
        rad,
        style,
    );
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn stamp_seg(
    buf: &[Cell<u8>],
    clip: &C2dClip,
    w: i32,
    h: i32,
    p: [f64; 2],
    q: [f64; 2],
    rad: i32,
    style: &BlendStyle,
) {
    stamp_seg_ref(buf, clip, w, h, p, q, rad, style.as_ref());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[allow(clippy::too_many_arguments)]
    fn c2d_set_pixel(
        buf: &[Cell<u8>],
        clip: Option<&[u8]>,
        w: i32,
        h: i32,
        global_alpha: f64,
        x: i32,
        y: i32,
        rgba: [u8; 4],
    ) {
        if rgba[3] == 0 || global_alpha <= 0.0 || x < 0 || x >= w || y < 0 || y >= h {
            return;
        }
        let pix = (y as usize) * (w as usize) + (x as usize);
        if let Some(cm) = clip
            && (pix >= cm.len() || cm[pix] == 0)
        {
            return;
        }
        let idx = pix * 4;
        if idx + 3 >= buf.len() {
            return;
        }
        if rgba[3] == 255 && global_alpha >= 1.0 {
            buf[idx].set(rgba[0]);
            buf[idx + 1].set(rgba[1]);
            buf[idx + 2].set(rgba[2]);
            buf[idx + 3].set(255);
            return;
        }
        let alpha = if rgba[3] == 255 {
            global_alpha
        } else {
            (f64::from(rgba[3]) / 255.0) * global_alpha
        };
        let inv = 1.0 - alpha;
        buf[idx].set(js_round(f64::from(rgba[0]) * alpha + f64::from(buf[idx].get()) * inv) as u8);
        buf[idx + 1]
            .set(js_round(f64::from(rgba[1]) * alpha + f64::from(buf[idx + 1].get()) * inv) as u8);
        buf[idx + 2]
            .set(js_round(f64::from(rgba[2]) * alpha + f64::from(buf[idx + 2].get()) * inv) as u8);
        let a_out = js_round(f64::from(rgba[3]) * alpha + f64::from(buf[idx + 3].get()) * inv)
            .min(255.0) as u8;
        buf[idx + 3].set(a_out);
    }

    fn mk_buf(w: i32, h: i32, fill: [u8; 4]) -> Vec<Cell<u8>> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            for b in fill {
                out.push(Cell::new(b));
            }
        }
        out
    }

    fn snap(buf: &[Cell<u8>]) -> Vec<u8> {
        buf.iter().map(Cell::get).collect()
    }

    #[test]
    fn bulk_fill_and_clear_rect_match_pixel_reference() {
        let (w, h) = (24, 16);
        let init = [10u8, 40, 90, 200];

        // 1. Opaque full-width fill (non-uniform & uniform white)
        for rgba in [[12, 34, 56, 255], [255, 255, 255, 255]] {
            let fast = mk_buf(w, h, init);
            let ref_buf = mk_buf(w, h, init);
            assert!(c2d_fill_rect_unclipped(&fast, w, h, 0, 2, w, 12, 1.0, rgba));
            for py in 2..12 {
                for px in 0..w {
                    c2d_set_pixel(&ref_buf, None, w, h, 1.0, px, py, rgba);
                }
            }
            assert_eq!(snap(&fast), snap(&ref_buf));
        }

        // 2. Opaque sub-rect fill
        let fast = mk_buf(w, h, init);
        let ref_buf = mk_buf(w, h, init);
        let rgba = [200, 100, 50, 255];
        assert!(c2d_fill_rect_unclipped(
            &fast, w, h, 3, 4, 19, 13, 1.0, rgba
        ));
        for py in 4..13 {
            for px in 3..19 {
                c2d_set_pixel(&ref_buf, None, w, h, 1.0, px, py, rgba);
            }
        }
        assert_eq!(snap(&fast), snap(&ref_buf));

        // 3. Partial alpha (< 64 px direct path and >= 64 px LUT path) bit-exact vs c2d_set_pixel
        for (x0, y0, x1, y1, ga, rgba) in [
            (1, 1, 6, 5, 0.5, [240, 80, 30, 255]),     // 20 px (direct)
            (2, 2, 20, 14, 0.75, [15, 220, 130, 180]), // 216 px (LUT)
            (0, 0, w, h, 0.35, [250, 10, 200, 128]),   // full-width LUT
        ] {
            let mut fast = mk_buf(w, h, init);
            let ref_buf = mk_buf(w, h, init);
            // Vary initial pixel bytes across the buffer to exercise all LUT buckets
            for (i, c) in fast.iter_mut().enumerate() {
                let v = ((i * 37) % 256) as u8;
                c.set(v);
                ref_buf[i].set(v);
            }
            assert!(c2d_fill_rect_unclipped(
                &fast, w, h, x0, y0, x1, y1, ga, rgba
            ));
            for py in y0..y1 {
                for px in x0..x1 {
                    c2d_set_pixel(&ref_buf, None, w, h, ga, px, py, rgba);
                }
            }
            assert_eq!(snap(&fast), snap(&ref_buf));
        }

        // 4. Zero-alpha / zero-globalAlpha early no-op
        let fast = mk_buf(w, h, init);
        assert!(!c2d_fill_rect_unclipped(
            &fast,
            w,
            h,
            0,
            0,
            w,
            h,
            1.0,
            [100, 100, 100, 0]
        ));
        assert!(!c2d_fill_rect_unclipped(
            &fast,
            w,
            h,
            0,
            0,
            w,
            h,
            0.0,
            [100, 100, 100, 255]
        ));
        assert_eq!(snap(&fast), snap(&mk_buf(w, h, init)));

        // 5. clearRect (sub-rect & full-width) zeroes only target pixels
        let buf = mk_buf(w, h, [77, 88, 99, 255]);
        assert!(c2d_clear_rect_unclipped(&buf, w, h, 5, 3, 15, 10));
        for py in 0..h {
            for px in 0..w {
                let idx = ((py * w + px) * 4) as usize;
                let got = [
                    buf[idx].get(),
                    buf[idx + 1].get(),
                    buf[idx + 2].get(),
                    buf[idx + 3].get(),
                ];
                let expected = if (5..15).contains(&px) && (3..10).contains(&py) {
                    [0, 0, 0, 0]
                } else {
                    [77, 88, 99, 255]
                };
                assert_eq!(got, expected, "pixel ({px},{py})");
            }
        }
        assert!(c2d_clear_rect_unclipped(&buf, w, h, 0, 0, w, h));
        assert!(buf.iter().all(|c| c.get() == 0));
    }

    #[allow(clippy::too_many_arguments)]
    fn ref_set_pixel(
        buf: &[Cell<u8>],
        clip: Option<&[u8]>,
        w: i32,
        h: i32,
        global_alpha: f64,
        x: i32,
        y: i32,
        rgba: [u8; 4],
    ) {
        if x < 0 || x >= w || y < 0 || y >= h {
            return;
        }
        let pix = (y as usize) * (w as usize) + (x as usize);
        if let Some(cm) = clip
            && (pix >= cm.len() || cm[pix] == 0)
        {
            return;
        }
        let idx = pix * 4;
        if idx + 3 >= buf.len() {
            return;
        }
        let alpha = (f64::from(rgba[3]) / 255.0) * global_alpha;
        let inv = 1.0 - alpha;
        buf[idx].set(js_round(f64::from(rgba[0]) * alpha + f64::from(buf[idx].get()) * inv) as u8);
        buf[idx + 1]
            .set(js_round(f64::from(rgba[1]) * alpha + f64::from(buf[idx + 1].get()) * inv) as u8);
        buf[idx + 2]
            .set(js_round(f64::from(rgba[2]) * alpha + f64::from(buf[idx + 2].get()) * inv) as u8);
        let a_out = js_round(f64::from(rgba[3]) * alpha + f64::from(buf[idx + 3].get()) * inv)
            .min(255.0) as u8;
        buf[idx + 3].set(a_out);
    }

    #[allow(clippy::too_many_arguments)]
    fn ref_stamp_seg(
        buf: &[Cell<u8>],
        clip: Option<&[u8]>,
        w: i32,
        h: i32,
        g_alpha: f64,
        p: [f64; 2],
        q: [f64; 2],
        rad: i32,
        rgba: [u8; 4],
    ) {
        let rad = rad.clamp(1, w.max(h).max(1));
        let min_x = p[0].min(q[0]) - rad as f64;
        let max_x = p[0].max(q[0]) + rad as f64;
        let min_y = p[1].min(q[1]) - rad as f64;
        let max_y = p[1].max(q[1]) + rad as f64;
        let dx = q[0] - p[0];
        let dy = q[1] - p[1];
        let bx0 = (min_x.floor() as i32).max(0);
        let bx1 = (max_x.ceil() as i32).min(w - 1);
        let by0 = (min_y.floor() as i32).max(0);
        let by1 = (max_y.ceil() as i32).min(h - 1);
        let len2 = dx * dx + dy * dy;
        let reach = rad as f64 + 0.5;
        for py in by0..=by1 {
            let fy = py as f64;
            for px in bx0..=bx1 {
                let fx = px as f64;
                let t = if len2 > 0.0 {
                    (((fx - p[0]) * dx + (fy - p[1]) * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = p[0] + dx * t;
                let cy = p[1] + dy * t;
                if (fx - cx).abs() <= reach && (fy - cy).abs() <= reach {
                    ref_set_pixel(buf, clip, w, h, g_alpha, px, py, rgba);
                }
            }
        }
    }

    #[test]
    fn blend_style_matches_c2d_set_pixel_across_all_256_values() {
        let (w, h) = (256, 2);
        let mk_gradient = || {
            let mut v = Vec::with_capacity((w * h * 4) as usize);
            for y in 0..h {
                for x in 0..w {
                    let b = x as u8;
                    v.push(Cell::new(b));
                    v.push(Cell::new(b.wrapping_add(64)));
                    v.push(Cell::new(b.wrapping_add(128)));
                    v.push(Cell::new(if y == 0 { b } else { 255 - b }));
                }
            }
            v
        };
        let clip: Vec<u8> = (0..(w * h))
            .map(|i| if (i % 3) != 0 { 1 } else { 0 })
            .collect();

        for (rgba, ga) in [
            ([12, 34, 56, 255], 1.0),
            ([255, 255, 255, 255], 1.0),
            ([0, 0, 0, 255], 1.0),
            ([200, 100, 50, 0], 1.0),
            ([200, 100, 50, 255], 0.0),
            ([240, 80, 30, 255], 0.5),
            ([15, 220, 130, 180], 0.75),
            ([250, 10, 200, 128], 0.35),
            ([1, 254, 127, 1], 0.99),
            ([73, 149, 211, 254], 0.13),
        ] {
            let style = BlendStyle::new(rgba, ga);

            // 1. Unclipped fill_span_unclipped vs ref_set_pixel & c2d_set_pixel
            let fast_span = mk_gradient();
            let fast_px = mk_gradient();
            let ref_buf = mk_gradient();
            for py in 0..h {
                let wrote = style.fill_span_unclipped(&fast_span, w, h, py, 0, w);
                assert_eq!(wrote, !style.is_transparent());
                for px in 0..w {
                    c2d_set_pixel(&fast_px, None, w, h, ga, px, py, rgba);
                    ref_set_pixel(&ref_buf, None, w, h, ga, px, py, rgba);
                }
            }
            assert_eq!(
                snap(&fast_span),
                snap(&ref_buf),
                "span rgba={rgba:?} ga={ga}"
            );
            assert_eq!(
                snap(&fast_px),
                snap(&ref_buf),
                "set_pixel rgba={rgba:?} ga={ga}"
            );

            // 2. Clipped style.set_pixel_mask vs ref_set_pixel
            let fast_clip = mk_gradient();
            let ref_clip = mk_gradient();
            for py in 0..h {
                for px in 0..w {
                    style.set_pixel_mask(&fast_clip, &clip, w, h, px, py);
                    ref_set_pixel(&ref_clip, Some(&clip), w, h, ga, px, py, rgba);
                }
            }
            assert_eq!(
                snap(&fast_clip),
                snap(&ref_clip),
                "clipped rgba={rgba:?} ga={ga}"
            );
        }
    }

    #[test]
    fn each_span_and_fill_span_match_reference() {
        let (w, h) = (48, 48);
        let init = [20u8, 40, 60, 220];

        // Circle with 64 segments (exercises active-edge list > 16 edges) + triangle + offscreen poly
        let mut circle = Vec::with_capacity(64);
        for i in 0..64 {
            let ang = (i as f64) * std::f64::consts::TAU / 64.0;
            circle.push([24.0 + 18.0 * ang.cos(), 24.0 + 18.0 * ang.sin()]);
        }
        let inner_hole: Vec<[f64; 2]> = (0..32)
            .map(|i| {
                let ang = (i as f64) * std::f64::consts::TAU / 32.0;
                [24.0 + 7.0 * ang.cos(), 24.0 + 7.0 * ang.sin()]
            })
            .collect();
        let offscreen = vec![[0.0, -20.0], [30.0, -20.0], [30.0, -5.0], [0.0, -5.0]];
        let triangle = vec![[4.0, 5.0], [42.0, 12.0], [15.0, 41.0]];

        for (polys, evenodd, rgba, ga) in [
            (vec![triangle.clone()], false, [255, 60, 10, 255], 1.0),
            (
                vec![circle.clone(), inner_hole.clone(), offscreen.clone()],
                true,
                [40, 200, 120, 180],
                0.6,
            ),
            (vec![circle, offscreen], false, [10, 90, 240, 255], 0.8),
        ] {
            let style = BlendStyle::new(rgba, ga);
            let fast = mk_buf(w, h, init);
            let ref_buf = mk_buf(w, h, init);

            each_span(&polys, evenodd, w, h, |py, px0, px1| {
                style.fill_span_unclipped(&fast, w, h, py, px0, px1);
            });

            // Naive reference scanline rasterizer
            let mut edges = Vec::new();
            for pts in &polys {
                for i in 0..pts.len() {
                    let a = pts[i];
                    let b = pts[(i + 1) % pts.len()];
                    if a[1] != b[1] {
                        edges.push([a[0], a[1], b[0], b[1]]);
                    }
                }
            }
            for py in 0..h {
                let yc = py as f64 + 0.5;
                let mut evs = Vec::new();
                for e in &edges {
                    if (e[1] <= yc && yc < e[3]) || (e[3] <= yc && yc < e[1]) {
                        let t = (yc - e[1]) / (e[3] - e[1]);
                        evs.push((e[0] + t * (e[2] - e[0]), if e[3] > e[1] { 1 } else { -1 }));
                    }
                }
                evs.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut wind = 0i32;
                let mut span = 0.0;
                let mut open = false;
                for (ex, dw) in evs {
                    wind += dw;
                    let inside = if evenodd { wind % 2 != 0 } else { wind != 0 };
                    if inside && !open {
                        span = ex;
                        open = true;
                    } else if !inside && open {
                        let px0 = ((span - 0.5).ceil() as i32).max(0);
                        let px1 = ((ex - 0.5).ceil() as i32).min(w);
                        for px in px0..px1 {
                            ref_set_pixel(&ref_buf, None, w, h, ga, px, py, rgba);
                        }
                        open = false;
                    }
                }
            }
            assert_eq!(snap(&fast), snap(&ref_buf));
        }
    }

    #[test]
    fn stamp_seg_matches_reference() {
        let (w, h) = (40, 32);
        let init = [15u8, 30, 45, 255];
        let clip_mask: Vec<u8> = (0..(w * h))
            .map(|i| if ((i / w) + (i % w)) % 2 == 0 { 1 } else { 0 })
            .collect();
        let rect_mask: Vec<u8> = (0..(w * h))
            .map(|i| {
                let (x, y) = (i % w, i / w);
                u8::from((6..30).contains(&x) && (5..24).contains(&y))
            })
            .collect();
        let clip_modes = [
            (C2dClip::None, None, "none"),
            (
                C2dClip::Rect {
                    x0: 6,
                    y0: 5,
                    x1: 30,
                    y1: 24,
                },
                Some(rect_mask.as_slice()),
                "rect",
            ),
            (
                C2dClip::Mask(Arc::new(clip_mask.clone())),
                Some(clip_mask.as_slice()),
                "mask",
            ),
        ];

        let segs = [
            ([2.5, 4.0], [35.5, 4.0]),   // horizontal
            ([10.0, 2.0], [10.0, 28.0]), // vertical
            ([3.2, 5.7], [34.8, 26.3]),  // diagonal
            ([36.0, 27.0], [4.0, 3.0]),  // reverse diagonal
            ([-5.0, 12.0], [45.0, 18.0]),
        ];

        for rad in [1, 2, 5] {
            for (rgba, ga) in [([220, 40, 90, 255], 1.0), ([30, 180, 250, 160], 0.55)] {
                let style = BlendStyle::new(rgba, ga);
                for (c2d_clip, ref_cm, label) in &clip_modes {
                    for &(p, q) in &segs {
                        let fast = mk_buf(w, h, init);
                        let ref_buf = mk_buf(w, h, init);
                        stamp_seg(&fast, c2d_clip, w, h, p, q, rad, &style);
                        ref_stamp_seg(&ref_buf, *ref_cm, w, h, ga, p, q, rad, rgba);
                        assert_eq!(
                            snap(&fast),
                            snap(&ref_buf),
                            "rad={rad} rgba={rgba:?} ga={ga} clip={label} p={p:?} q={q:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn stamp_seg_closed_form_exhaustive_parity() {
        let (w, h) = (48, 36);
        let init = [12u8, 24, 36, 255];
        let rect_clip = C2dClip::Rect {
            x0: 5,
            y0: 4,
            x1: 41,
            y1: 31,
        };
        let rect_mask: Vec<u8> = (0..(w * h))
            .map(|i| {
                let (x, y) = (i % w, i / w);
                u8::from((5..41).contains(&x) && (4..31).contains(&y))
            })
            .collect();
        let check_mask: Vec<u8> = (0..(w * h))
            .map(|i| u8::from(((i / w) ^ (i % w)) % 3 != 0))
            .collect();
        let mask_clip = C2dClip::Mask(Arc::new(check_mask.clone()));

        // Deterministic PRNG covering steep, shallow, tiny, integer-aligned,
        // half-integer boundary, negative, and out-of-bounds segments.
        let mut seed: u64 = 0x51a7_9b3c_2026_1228;
        let mut next_f = || -> f64 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let u = ((seed >> 11) as f64) / ((1u64 << 53) as f64);
            u * 60.0 - 6.0
        };

        let mut segs: Vec<([f64; 2], [f64; 2])> = vec![
            ([10.0, 10.0], [10.0, 10.0]),      // zero-length
            ([10.5, 10.5], [10.502, 10.503]),  // tiny diagonal
            ([10.0, 10.0], [10.005, 30.0]),    // near-vertical
            ([2.0, 15.0], [45.0, 15.004]),     // near-horizontal
            ([10.5, 8.5], [30.5, 28.5]),       // exact 45 deg half-integer
            ([30.5, 8.5], [10.5, 28.5]),       // reverse 45 deg half-integer
            ([10.0, 8.0], [30.0, 18.0]),       // exact 2:1 integer
            ([10.0, 8.0], [11.0, 9.0]),        // 1px diagonal
            ([-20.0, -10.0], [70.0, 50.0]),    // spans across entire canvas
            ([4.5, 3.5], [41.5, 31.5]),        // right on rect clip corners
            ([12.0, 5.5], [36.0, 5.5000001]),  // sub-threshold tiny dy
            ([12.0, 5.5], [12.0000001, 25.5]), // sub-threshold tiny dx
        ];
        for _ in 0..80 {
            segs.push(([next_f(), next_f()], [next_f(), next_f()]));
        }

        let clips = [
            (&C2dClip::None, None, "none"),
            (&rect_clip, Some(rect_mask.as_slice()), "rect"),
            (&mask_clip, Some(check_mask.as_slice()), "mask"),
        ];
        for (rgba, ga) in [([200, 60, 110, 255], 1.0), ([40, 190, 220, 140], 0.6)] {
            let style = BlendStyle::new(rgba, ga);
            for rad in [1, 2, 4] {
                for &(c2d_clip, ref_cm, label) in &clips {
                    for &(p, q) in &segs {
                        let fast = mk_buf(w, h, init);
                        let ref_buf = mk_buf(w, h, init);
                        stamp_seg(&fast, c2d_clip, w, h, p, q, rad, &style);
                        ref_stamp_seg(&ref_buf, ref_cm, w, h, ga, p, q, rad, rgba);
                        assert_eq!(
                            snap(&fast),
                            snap(&ref_buf),
                            "mismatch rad={rad} ga={ga} clip={label} p={p:?} q={q:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn thin_translucent_stroke_blends_each_pixel_once() {
        let (w, h) = (32, 16);
        let init = [255u8, 255, 255, 255];
        let rgba = [0u8, 0, 0, 26]; // ~10% alpha (Chart.js gridline)
        let style = BlendStyle::new(rgba, 1.0);
        let expected_px = mk_buf(1, 1, init);
        ref_set_pixel(&expected_px, None, 1, 1, 1.0, 0, 0, rgba);
        let expected = snap(&expected_px);
        for (p, q) in [
            ([2.0, 8.0], [28.0, 8.0]),
            ([10.0, 2.0], [10.0, 14.0]),
            ([2.0, 2.0], [28.0, 14.0]),
        ] {
            let buf = mk_buf(w, h, init);
            stamp_seg(&buf, &C2dClip::None, w, h, p, q, 1, &style);
            let mut blended = 0usize;
            for chunk in snap(&buf).as_chunks::<4>().0 {
                if *chunk != init {
                    assert_eq!(
                        chunk.as_slice(),
                        expected.as_slice(),
                        "pixel overdrawn on {p:?}->{q:?}"
                    );
                    blended += 1;
                }
            }
            assert!(blended > 20, "stroke must cover pixels on {p:?}->{q:?}");
        }
    }

    #[test]
    fn draw_image_and_glyph_tile_match_reference() {
        let (w, h) = (36, 28);
        let (sw, sh) = (12, 10);
        let mut src_mixed = Vec::with_capacity((sw * sh * 4) as usize);
        let mut src_opaque = Vec::with_capacity((sw * sh * 4) as usize);
        for y in 0..sh {
            for x in 0..sw {
                let a = match (x + y) % 4 {
                    0 => 0u8,
                    1 => 255,
                    2 => 128,
                    _ => 210,
                };
                for b in [
                    ((x * 21) % 256) as u8,
                    ((y * 25) % 256) as u8,
                    (((x + y) * 17) % 256) as u8,
                    a,
                ] {
                    src_mixed.push(Cell::new(b));
                }
                for b in [
                    ((x * 19 + 10) % 256) as u8,
                    ((y * 23 + 5) % 256) as u8,
                    ((x * 7 + y * 13) % 256) as u8,
                    255u8,
                ] {
                    src_opaque.push(Cell::new(b));
                }
            }
        }
        let clip_mask: Vec<u8> = (0..(w * h))
            .map(|i| if i % 5 != 0 { 1 } else { 0 })
            .collect();
        let rect_mask: Vec<u8> = (0..(w * h))
            .map(|i| {
                let (x, y) = (i % w, i / w);
                u8::from((4..28).contains(&x) && (3..21).contains(&y))
            })
            .collect();
        let c2d_rect = C2dClip::Rect {
            x0: 4,
            y0: 3,
            x1: 28,
            y1: 21,
        };
        let c2d_mask = C2dClip::Mask(Arc::new(clip_mask.clone()));

        // Test drawImage: 1:1 unscaled, 2.5x upscale (row reuse!), downscale, cropped, rect-clipped, mask-clipped & partial alpha
        for (src, name) in [(&src_mixed, "mixed"), (&src_opaque, "opaque")] {
            for (sx, sy, rw, rh, dx, dy, dw, dh, ga, clip_kind) in [
                (0.0, 0.0, 12.0, 10.0, 4.0, 3.0, 12.0, 10.0, 1.0, 0),
                (0.0, 0.0, 12.0, 10.0, 2.0, 1.0, 30.0, 25.0, 1.0, 0),
                (2.0, 1.0, 8.0, 7.0, -3.0, -2.0, 20.0, 18.0, 0.65, 0),
                (0.0, 0.0, 12.0, 10.0, 2.0, 1.0, 30.0, 25.0, 1.0, 1),
                (0.0, 0.0, 12.0, 10.0, 5.0, 4.0, 24.0, 20.0, 1.0, 2),
                (0.0, 0.0, 12.0, 10.0, 1.0, 2.0, 6.0, 5.0, 0.8, 2),
            ] {
                let fast = mk_buf(w, h, [33, 66, 99, 200]);
                let ref_buf = mk_buf(w, h, [33, 66, 99, 200]);
                let (c2d_c, ref_cm) = match clip_kind {
                    1 => (&c2d_rect, Some(rect_mask.as_slice())),
                    2 => (&c2d_mask, Some(clip_mask.as_slice())),
                    _ => (&C2dClip::None, None),
                };
                c2d_draw_image_blit(
                    &fast, c2d_c, w, h, src, sw, sh, sx, sy, rw, rh, dx, dy, dw, dh, ga,
                );
                // Naive reference drawImage loop
                let fx = rw / dw;
                let fy = rh / dh;
                let x0 = js_round(dx) as i64;
                let y0 = js_round(dy) as i64;
                for py in 0..(dh.ceil() as i64) {
                    if (py as f64) >= dh {
                        break;
                    }
                    for px in 0..(dw.ceil() as i64) {
                        if (px as f64) >= dw {
                            break;
                        }
                        let src_x = (sx + (px as f64) * fx).floor() as i64;
                        let src_y = (sy + (py as f64) * fy).floor() as i64;
                        if src_x >= 0 && src_x < sw as i64 && src_y >= 0 && src_y < sh as i64 {
                            let si = ((src_y as usize) * (sw as usize) + (src_x as usize)) * 4;
                            ref_set_pixel(
                                &ref_buf,
                                ref_cm,
                                w,
                                h,
                                ga,
                                (x0 + px) as i32,
                                (y0 + py) as i32,
                                [
                                    src[si].get(),
                                    src[si + 1].get(),
                                    src[si + 2].get(),
                                    src[si + 3].get(),
                                ],
                            );
                        }
                    }
                }
                assert_eq!(
                    snap(&fast),
                    snap(&ref_buf),
                    "drawImage {name} clip_kind={clip_kind} ga={ga}"
                );
            }
        }

        // Test glyph tile blit (unclipped, rect-clipped & mask-clipped, both Cell and u8 tiles)
        let src_u8: Vec<u8> = src_mixed.iter().map(Cell::get).collect();
        for (x0, y0, ga, clip_kind) in [
            (4i64, 5i64, 1.0, 0),
            (-3, -2, 0.7, 0),
            (2, 1, 0.85, 1),
            (22, 15, 1.0, 1),
            (30, 22, 1.0, 2),
            (6, 4, 0.45, 2),
        ] {
            let fast = mk_buf(w, h, [50, 80, 110, 255]);
            let fast_u8 = mk_buf(w, h, [50, 80, 110, 255]);
            let ref_buf = mk_buf(w, h, [50, 80, 110, 255]);
            let (c2d_c, ref_cm) = match clip_kind {
                1 => (&c2d_rect, Some(rect_mask.as_slice())),
                2 => (&c2d_mask, Some(clip_mask.as_slice())),
                _ => (&C2dClip::None, None),
            };
            c2d_blit_rgba_tile(&fast, c2d_c, w, h, &src_mixed, sw, sh, x0, y0, ga);
            c2d_blit_rgba_u8_tile(&fast_u8, c2d_c, w, h, &src_u8, sw, sh, x0, y0, ga);
            for ty in 0..sh {
                for tx in 0..sw {
                    let si = ((ty * sw + tx) * 4) as usize;
                    if src_mixed[si + 3].get() != 0 {
                        ref_set_pixel(
                            &ref_buf,
                            ref_cm,
                            w,
                            h,
                            ga,
                            (x0 + tx as i64) as i32,
                            (y0 + ty as i64) as i32,
                            [
                                src_mixed[si].get(),
                                src_mixed[si + 1].get(),
                                src_mixed[si + 2].get(),
                                src_mixed[si + 3].get(),
                            ],
                        );
                    }
                }
            }
            assert_eq!(
                snap(&fast),
                snap(&ref_buf),
                "tile x0={x0} y0={y0} ga={ga} clip_kind={clip_kind}"
            );
            assert_eq!(
                snap(&fast_u8),
                snap(&ref_buf),
                "u8 tile x0={x0} y0={y0} ga={ga} clip_kind={clip_kind}"
            );
        }
    }

    #[test]
    fn c2d_native_remove_purge_and_gc_weak_reclaim() {
        use diting_dom::DomTree;
        use diting_runtime::vm::Vm;

        let mut vm = Vm::new();
        let dom = DomTree::new();
        let c1 = dom.new_plain_html_element(
            diting_dom::diting_html5ever::LocalName::from("canvas"),
            false,
        );
        let c2 = dom.new_plain_html_element(
            diting_dom::diting_html5ever::LocalName::from("canvas"),
            false,
        );
        let c3 = dom.new_plain_html_element(
            diting_dom::diting_html5ever::LocalName::from("canvas"),
            false,
        );
        let c4 = dom.new_plain_html_element(
            diting_dom::diting_html5ever::LocalName::from("canvas"),
            false,
        );
        let (n1, n2, n3, n4) = (
            c1.raw() as i32,
            c2.raw() as i32,
            c3.raw() as i32,
            c4.raw() as i32,
        );
        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));

        let (id1, id2, id3, id4) = vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            let mk = |nid: i32| -> u64 {
                let id = NEXT_C2D_ID.fetch_add(1, Ordering::Relaxed);
                let ab = v8::ArrayBuffer::new(scope, 64);
                let bs = ab.get_backing_store();
                C2D_NATIVE.with(|t| {
                    t.borrow_mut()
                        .insert(id, NativeC2dState::new(4, 4, nid, Some(bs)));
                });
                id
            };
            let id1 = mk(n1);
            let id2 = mk(n2);
            let id3 = mk(n3);
            let id4 = mk(n4);

            // Bind `id4` to a transient JS object via `register_c2d_weak`.
            let ctx = v8::Object::new(scope);
            crate::dom_wrapper::register_c2d_weak(scope, id4, ctx);
            (id1, id2, id3, id4)
        });

        let has_id = |id: u64| C2D_NATIVE.with(|t| t.borrow().get(id).is_some());
        assert!(has_id(id1) && has_id(id2) && has_id(id3) && has_id(id4));

        // 1. Direct removal drops `id1` and preserves remaining entries (swap_remove index sync).
        remove_c2d_native(id1);
        assert!(!has_id(id1) && has_id(id2) && has_id(id3) && has_id(id4));

        // 2. Explicit nid purge drops `id2` synchronously (iframe teardown path).
        purge_c2d_native_for_nids(&[n2]);
        assert!(!has_id(id2) && has_id(id3) && has_id(id4));

        // 3. DOM-liveness purge drops `id3` once `c3` is freed from `DomTree`.
        dom.remove(c3);
        assert_eq!(purge_dead_c2d_native_in_dom(&dom), vec![id3]);
        assert!(!has_id(id3) && has_id(id4));

        // 4. V8 GC fires the guaranteed weak finalizer for `ctx`, then drain drops `id4`.
        for _ in 0..3 {
            vm.shrink_heap();
            if !has_id(id4) || has_dead_c2d_ids() {
                break;
            }
        }
        vm.with_scope(|scope| {
            crate::dom_wrapper::drain_dead_c2d_native_for_scope(scope);
        });
        assert!(
            !has_id(id4),
            "GC weak finalizer must reclaim C2D_NATIVE entry"
        );
    }
}
