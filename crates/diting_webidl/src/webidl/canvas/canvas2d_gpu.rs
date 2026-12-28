//! Host-registered GPU Canvas 2D command queue for `CanvasRenderingContext2D`.
//!
//! `diting_webidl` carries zero `wgpu` dependencies (keeping `diting_js/build.rs`
//! fast and clean across all release targets). Instead, `diting_js` registers a
//! [`CanvasGpuHost`] at startup when compiled with `--features gpu`.
//!
//! Canvases of at least 32,768 pixels (`>= 256×128`, e.g. `300×500` or
//! `1032×1832` game surfaces) record unclipped `source-over` draw ops
//! (`clearRect`, `fillRect`, `strokeRect`, full-circle `arc`/`ellipse` + `fill`,
//! and small `fillText` glyph tiles) directly into a lightweight Rust command
//! queue and execute them on VRAM during frame flush — eliminating multi-MB CPU
//! fills and CPU↔VRAM pixel bounces. Any unsupported op (`getImageData`,
//! `toDataURL`, `toBlob`, `drawImage`, `putImageData`, `clip`, complex paths,
//! non-`source-over`) transparently flushes + reads back into the V8
//! `ArrayBuffer` so Web Canvas2D semantics stay 100% exact.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use v8::Local;

use super::canvas2d_raster::{
    NativeC2dState, c2d_id_of_st, mark_c2d_dirty, with_c2d_native, with_c2d_native_mut,
};
use crate::webidl::core::v8_util::{prop_f64, prop_i32, prop_str_lossy, set_prop_f64};
use crate::webidl::fetch::blob_form::get_prop;

/// Minimum canvas pixel count to activate GPU-resident mode (keeps tiny
/// fingerprint/icon canvases on zero-overhead CPU).
const MIN_GPU_CANVAS_PIXELS: usize = 32_768;

/// Cap pending commands before flushing eagerly to keep memory bounded on
/// long JS draw loops.
const MAX_PENDING_OPS: usize = 4_096;

/// One Canvas 2D operation forwarded to the registered GPU host.
#[derive(Clone, Debug)]
pub enum Canvas2dGpuOp {
    ClearAll,
    ClearRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
    FillRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: [u8; 4],
        xf: Option<[f32; 6]>,
    },
    FillRounded {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rx: f32,
        ry: f32,
        color: [u8; 4],
        xf: Option<[f32; 6]>,
    },
    StrokeRect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        line_width: f32,
        color: [u8; 4],
        xf: Option<[f32; 6]>,
    },
    BlitRgba {
        x: f32,
        y: f32,
        w: u32,
        h: u32,
        alpha: f32,
        premul: bool,
        rgba: Vec<u8>,
    },
}

pub type CanvasGpuReadbackFn = fn(canvas_id: u64) -> Option<(u32, u32, Vec<u8>)>;

/// Process-static GPU Canvas 2D backend registered by `diting_js` when compiled
/// with `--features gpu`.
#[derive(Clone, Copy)]
pub struct CanvasGpuHost {
    pub is_available: fn() -> bool,
    pub is_ready: fn() -> bool,
    pub execute: fn(canvas_id: u64, width: u32, height: u32, ops: &[Canvas2dGpuOp]) -> bool,
    pub readback: CanvasGpuReadbackFn,
    pub destroy: fn(canvas_id: u64),
}

static CANVAS_GPU_HOST: OnceLock<CanvasGpuHost> = OnceLock::new();
static NEXT_GPU_CANVAS_ID: AtomicU64 = AtomicU64::new(1);

pub fn register_canvas_gpu_host(host: CanvasGpuHost) {
    let _ = CANVAS_GPU_HOST.set(host);
}

#[inline]
fn gpu_host() -> Option<&'static CanvasGpuHost> {
    let host = CANVAS_GPU_HOST.get()?;
    (host.is_available)().then_some(host)
}

#[derive(Clone, Copy, Debug)]
enum FastPathShape {
    Empty,
    Ellipse { cx: f64, cy: f64, rx: f64, ry: f64 },
    Rect { x: f64, y: f64, w: f64, h: f64 },
}

struct PendingGpuCanvas {
    width: u32,
    height: u32,
    /// Owning `<canvas>` element's DOM `NodeId` (lazily bound on first draw so
    /// iframe teardown can destroy Metal/Vulkan textures immediately).
    canvas_nid: Option<u32>,
    canvas_nid_checked: bool,
    /// True when the GPU VRAM texture (plus `ops`) holds the authoritative pixels.
    gpu_active: bool,
    /// True once at least one draw has been executed or queued on GPU.
    gpu_has_content: bool,
    /// True once at least one batch has actually been executed in VRAM (so `ops`
    /// alone is no longer the full drawing history from creation/clear).
    gpu_executed_once: bool,
    ops: Vec<Canvas2dGpuOp>,
    fast_shape: Option<FastPathShape>,
    /// True when `fast_shape` has not yet been replayed into `st.p2d` (avoids
    /// allocating JS `Path2D` + 64-vertex arrays on `beginPath(); arc(); fill()` loops).
    p2d_deferred: bool,
}

thread_local! {
    static GPU_CANVASES: RefCell<HashMap<u64, PendingGpuCanvas>> = RefCell::new(HashMap::new());
    static GPU_CANVAS_NONEMPTY: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn gpu_id_of(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) -> Option<u64> {
    if !GPU_CANVAS_NONEMPTY.get() {
        return None;
    }
    let raw = prop_f64(scope, st, "gpuId")?;
    (raw.is_finite() && raw >= 1.0).then_some(raw as u64)
}

#[inline]
fn is_source_over(scope: &mut v8::PinScope<'_, '_>, ctx: Local<'_, v8::Object>) -> bool {
    match prop_str_lossy(scope, ctx, "globalCompositeOperation") {
        None => true,
        Some(s) => s.is_empty() || s == "source-over",
    }
}

#[inline]
fn has_clip(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) -> bool {
    c2d_id_of_st(scope, st)
        .and_then(|id| with_c2d_native(id, |ns| ns.clip.is_active()))
        .unwrap_or(false)
}

#[inline]
fn eff_color(rgba: [u8; 4], ga: f64) -> [u8; 4] {
    let a = ((f64::from(rgba[3]) * ga.clamp(0.0, 1.0)).round() as i32).clamp(0, 255) as u8;
    [rgba[0], rgba[1], rgba[2], a]
}

#[inline]
fn mat_to_opt_f32(m: [f64; 6]) -> Option<[f32; 6]> {
    if (m[0] - 1.0).abs() < 1e-9
        && m[1].abs() < 1e-9
        && m[2].abs() < 1e-9
        && (m[3] - 1.0).abs() < 1e-9
        && m[4].abs() < 1e-9
        && m[5].abs() < 1e-9
    {
        None
    } else {
        Some([
            m[0] as f32,
            m[1] as f32,
            m[2] as f32,
            m[3] as f32,
            m[4] as f32,
            m[5] as f32,
        ])
    }
}

/// Initialize (or re-initialize on resize) GPU tracking state for a Canvas2D `st`.
pub(crate) fn init_gpu_canvas(
    scope: &mut v8::PinScope<'_, '_>,
    prev_st: Option<Local<'_, v8::Object>>,
    st: Local<'_, v8::Object>,
    c2d_id: u64,
    w: i32,
    h: i32,
) {
    if let Some(old) = prev_st
        && let Some(old_id) = gpu_id_of(scope, old)
    {
        let empty = GPU_CANVASES.with(|map| {
            let mut guard = map.borrow_mut();
            guard.remove(&old_id);
            guard.is_empty()
        });
        if empty {
            GPU_CANVAS_NONEMPTY.set(false);
        }
        if let Some(host) = CANVAS_GPU_HOST.get() {
            (host.destroy)(old_id);
        }
    }
    if w <= 0 || h <= 0 || (w as usize).saturating_mul(h as usize) < MIN_GPU_CANVAS_PIXELS {
        return;
    }
    let Some(_) = gpu_host() else {
        return;
    };
    let id = NEXT_GPU_CANVAS_ID.fetch_add(1, Ordering::Relaxed);
    set_prop_f64(scope, st, "gpuId", id as f64);
    let _ = with_c2d_native_mut(c2d_id, |ns| {
        ns.gpu_id = Some(id);
        ns.gpu_active = true;
        ns.p2d_deferred = false;
    });
    let evicted_ids: Vec<u64> = GPU_CANVASES.with(|map| {
        let mut m = map.borrow_mut();
        // Bound per-thread map in case detached canvases accumulate before GC,
        // and destroy evicted VRAM textures outside the borrow.
        let evicted = if m.len() >= 128 {
            m.drain().map(|(old_id, _)| old_id).collect()
        } else {
            Vec::new()
        };
        m.insert(
            id,
            PendingGpuCanvas {
                width: w as u32,
                height: h as u32,
                canvas_nid: None,
                canvas_nid_checked: false,
                gpu_active: true,
                gpu_has_content: false,
                gpu_executed_once: false,
                ops: vec![Canvas2dGpuOp::ClearAll],
                fast_shape: None,
                p2d_deferred: false,
            },
        );
        evicted
    });
    GPU_CANVAS_NONEMPTY.set(true);
    if !evicted_ids.is_empty()
        && let Some(host) = CANVAS_GPU_HOST.get()
    {
        for old_id in evicted_ids {
            (host.destroy)(old_id);
        }
    }
}

#[inline]
fn maybe_bind_canvas_nid(scope: &mut v8::PinScope<'_, '_>, ctx: Local<'_, v8::Object>, id: u64) {
    let need =
        GPU_CANVASES.with(|map| map.borrow().get(&id).is_some_and(|e| !e.canvas_nid_checked));
    if !need {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let nid = crate::webidl::media::webrtc_media::lift_slot(scope, global, ctx)
        .and_then(|ls| get_prop(scope, ls, "canvas"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| crate::dom_wrapper::dom_node_nid(scope, c))
        .and_then(|n| u32::try_from(n).ok());
    GPU_CANVASES.with(|map| {
        if let Some(entry) = map.borrow_mut().get_mut(&id) {
            entry.canvas_nid = nid;
            entry.canvas_nid_checked = true;
        }
    });
}

/// Immediately destroy GPU VRAM textures belonging to canvases in an unloaded
/// iframe (`subtree_nids` or `disposed_rid`).
pub(crate) fn purge_gpu_canvases_for_iframe(
    scope: &v8::PinScope<'_, '_>,
    nids: &std::collections::HashSet<u32>,
    disposed_rid: u32,
) {
    if !GPU_CANVAS_NONEMPTY.get() || (nids.is_empty() && disposed_rid == 0) {
        return;
    }
    let candidates: Vec<(u64, u32)> = GPU_CANVASES.with(|map| {
        map.borrow()
            .iter()
            .filter_map(|(&gid, e)| e.canvas_nid.map(|cnid| (gid, cnid)))
            .collect()
    });
    if candidates.is_empty() {
        return;
    }
    let dead_ids: Vec<u64> = candidates
        .into_iter()
        .filter_map(|(gid, cnid)| {
            let hit = nids.contains(&cnid)
                || (disposed_rid != 0
                    && crate::dom_wrapper::node_creation_realm(scope, cnid as i32) == disposed_rid);
            hit.then_some(gid)
        })
        .collect();
    if dead_ids.is_empty() {
        return;
    }
    let empty = GPU_CANVASES.with(|map| {
        let mut m = map.borrow_mut();
        for &gid in &dead_ids {
            m.remove(&gid);
        }
        m.is_empty()
    });
    if empty {
        GPU_CANVAS_NONEMPTY.set(false);
    }
    if let Some(host) = CANVAS_GPU_HOST.get() {
        for gid in dead_ids {
            (host.destroy)(gid);
        }
    }
}

/// Reset GPU canvas state on `ctx.reset()` (clears to transparent on GPU).
pub(crate) fn reset_gpu_canvas(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) {
    let Some(id) = gpu_id_of(scope, st) else {
        return;
    };
    let active = GPU_CANVASES.with(|map| {
        if let Some(entry) = map.borrow_mut().get_mut(&id) {
            entry.gpu_active = gpu_host().is_some();
            entry.gpu_has_content = false;
            entry.gpu_executed_once = false;
            entry.ops.clear();
            if entry.gpu_active {
                entry.ops.push(Canvas2dGpuOp::ClearAll);
            }
            entry.fast_shape = None;
            entry.p2d_deferred = false;
            entry.gpu_active
        } else {
            false
        }
    });
    if let Some(cid) = c2d_id_of_st(scope, st) {
        let _ = with_c2d_native_mut(cid, |ns| {
            ns.gpu_active = active;
            ns.p2d_deferred = false;
        });
    }
}

/// Pure-Rust materialization of a lazily deferred GPU `fast_shape` directly into `ns.path`.
/// Never touches `C2D_NATIVE` or V8 — safe to call inside `with_c2d_native_mut`.
#[inline]
pub(crate) fn materialize_deferred_p2d_native(ns: &mut NativeC2dState) {
    if !ns.p2d_deferred {
        return;
    }
    ns.p2d_deferred = false;
    let Some(id) = ns.gpu_id else {
        return;
    };
    let deferred = GPU_CANVASES.with(|map| {
        let mut guard = map.borrow_mut();
        let entry = guard.get_mut(&id)?;
        if !entry.p2d_deferred {
            return None;
        }
        entry.p2d_deferred = false;
        entry.fast_shape.take()
    });
    if let Some(shape) = deferred {
        ns.fast_circle = None;
        ns.path.clear();
        match shape {
            FastPathShape::Empty => {}
            FastPathShape::Ellipse { cx, cy, rx, ry } => {
                ns.path
                    .ellipse(cx, cy, rx, ry, 0.0, 0.0, std::f64::consts::TAU, false);
            }
            FastPathShape::Rect { x, y, w, h } => {
                ns.path.rect(x, y, w, h);
            }
        }
    }
}

/// Clear cached GPU `fast_shape` when a direct native path op mutates `ns.path`.
#[inline]
pub(crate) fn clear_gpu_fast_shape(gpu_id: u64) {
    GPU_CANVASES.with(|map| {
        if let Some(entry) = map.borrow_mut().get_mut(&gpu_id) {
            entry.fast_shape = None;
            entry.p2d_deferred = false;
        }
    });
}

/// Replay a lazily deferred `fast_shape` into `NativeC2dState.path`
/// before any non-fast-path path op, `stroke`, `clip`, or hit-test reads it.
pub(crate) fn materialize_deferred_p2d(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    let Some(id) = gpu_id_of(scope, st) else {
        return;
    };
    let deferred = GPU_CANVASES.with(|map| {
        let mut guard = map.borrow_mut();
        let entry = guard.get_mut(&id)?;
        if !entry.p2d_deferred {
            return None;
        }
        entry.p2d_deferred = false;
        entry.fast_shape.take()
    });
    let Some(shape) = deferred else {
        return;
    };
    let Some(c2d_id) = c2d_id_of_st(scope, st) else {
        return;
    };
    let _ = with_c2d_native_mut(c2d_id, |ns| {
        ns.p2d_deferred = false;
        ns.fast_circle = None;
        ns.path.clear();
        match shape {
            FastPathShape::Empty => {}
            FastPathShape::Ellipse { cx, cy, rx, ry } => {
                ns.path
                    .ellipse(cx, cy, rx, ry, 0.0, 0.0, std::f64::consts::TAU, false);
            }
            FastPathShape::Rect { x, y, w, h } => {
                ns.path.rect(x, y, w, h);
            }
        }
    });
}

/// Try capturing a simple path op (`beginPath`, full-circle `arc`/`ellipse`,
/// `rect`, `closePath`) directly in Rust without allocating a JS `Path2D`.
/// Returns `true` when deferred cleanly (caller skips JS `Path2D` forwarding).
pub(crate) fn try_defer_path_op(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    op: i32,
    args: &v8::FunctionCallbackArguments<'_>,
) -> bool {
    let Some(id) = gpu_id_of(scope, st) else {
        return false;
    };
    let is_active = GPU_CANVASES.with(|map| map.borrow().get(&id).is_some_and(|e| e.gpu_active));
    if !is_active {
        return false;
    }

    if op == 0 {
        // beginPath(): defer JS Path2D creation until actually needed.
        GPU_CANVASES.with(|map| {
            if let Some(entry) = map.borrow_mut().get_mut(&id) {
                entry.fast_shape = Some(FastPathShape::Empty);
                entry.p2d_deferred = true;
            }
        });
        if let Some(cid) = c2d_id_of_st(scope, st) {
            let _ = with_c2d_native_mut(cid, |ns| {
                ns.fast_circle = None;
                ns.p2d_deferred = true;
            });
        }
        return true;
    }

    if op == 3 {
        // closePath(): keep deferred circle/rect intact.
        let kept = GPU_CANVASES.with(|map| {
            map.borrow()
                .get(&id)
                .is_some_and(|e| e.p2d_deferred && e.fast_shape.is_some())
        });
        if kept {
            return true;
        }
    }

    let parsed = match op {
        6 => {
            if let (Some(cx), Some(cy), Some(r), Some(sa), Some(ea)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
                args.get(3).number_value(scope),
                args.get(4).number_value(scope),
            ) && [cx, cy, r, sa, ea].iter().all(|v| v.is_finite())
                && r > 0.0
                && (ea - sa).abs() >= std::f64::consts::TAU - 1e-4
            {
                Some(FastPathShape::Ellipse {
                    cx,
                    cy,
                    rx: r,
                    ry: r,
                })
            } else {
                None
            }
        }
        8 => {
            if let (Some(cx), Some(cy), Some(rx), Some(ry), Some(rot), Some(sa), Some(ea)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
                args.get(3).number_value(scope),
                args.get(4).number_value(scope),
                args.get(5).number_value(scope),
                args.get(6).number_value(scope),
            ) && [cx, cy, rx, ry, rot, sa, ea].iter().all(|v| v.is_finite())
                && rx > 0.0
                && ry > 0.0
                && rot.abs() < 1e-6
                && (ea - sa).abs() >= std::f64::consts::TAU - 1e-4
            {
                Some(FastPathShape::Ellipse { cx, cy, rx, ry })
            } else {
                None
            }
        }
        9 => {
            if let (Some(x), Some(y), Some(w), Some(h)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
                args.get(3).number_value(scope),
            ) && [x, y, w, h].iter().all(|v| v.is_finite())
                && w > 0.0
                && h > 0.0
            {
                Some(FastPathShape::Rect { x, y, w, h })
            } else {
                None
            }
        }
        _ => None,
    };

    if let Some(shape) = parsed {
        let captured = GPU_CANVASES.with(|map| {
            let mut guard = map.borrow_mut();
            let Some(entry) = guard.get_mut(&id) else {
                return false;
            };
            if entry.p2d_deferred && matches!(entry.fast_shape, Some(FastPathShape::Empty)) {
                entry.fast_shape = Some(shape);
                return true;
            }
            false
        });
        if captured {
            return true;
        }
    }

    // Complex / multi-subpath path: materialize deferred Path2D and fall through.
    materialize_deferred_p2d(scope, global, st);
    GPU_CANVASES.with(|map| {
        if let Some(entry) = map.borrow_mut().get_mut(&id) {
            entry.fast_shape = None;
        }
    });
    false
}

fn push_op_and_maybe_flush(id: u64, op: Canvas2dGpuOp, re_activate_full_overwrite: bool) -> bool {
    let Some(host) = gpu_host() else {
        return false;
    };
    let can_eager_flush = (host.is_ready)();
    let mut eager_flush: Option<(u32, u32, Vec<Canvas2dGpuOp>)> = None;
    let accepted = GPU_CANVASES.with(|map| {
        let mut guard = map.borrow_mut();
        let Some(entry) = guard.get_mut(&id) else {
            return false;
        };
        if !entry.gpu_active {
            if !re_activate_full_overwrite {
                return false;
            }
            entry.gpu_active = true;
            entry.gpu_executed_once = false;
            entry.fast_shape = None;
            entry.p2d_deferred = false;
            entry.ops.clear();
        } else if re_activate_full_overwrite {
            entry.gpu_executed_once = false;
            entry.ops.clear();
        }
        entry.ops.push(op);
        entry.gpu_has_content = true;
        // Only flush mid-script once GPU device/shader warmup has finished so
        // cold shader compilation never stalls inside a strict V8 watchdog.
        if can_eager_flush && entry.ops.len() >= MAX_PENDING_OPS {
            let drained = std::mem::take(&mut entry.ops);
            eager_flush = Some((entry.width, entry.height, drained));
        }
        true
    });
    if let Some((w, h, ops)) = eager_flush {
        if (host.execute)(id, w, h, &ops) {
            GPU_CANVASES.with(|map| {
                if let Some(entry) = map.borrow_mut().get_mut(&id) {
                    entry.gpu_executed_once = true;
                }
            });
        } else {
            // Put ops back so `flush_gpu_canvas` / `ensure_cpu_synced` can
            // replay them cleanly on CPU if no hardware GPU turned out usable.
            GPU_CANVASES.with(|map| {
                if let Some(entry) = map.borrow_mut().get_mut(&id) {
                    let mut restored = ops;
                    restored.append(&mut entry.ops);
                    entry.ops = restored;
                }
            });
        }
    }
    accepted
}

/// Try queuing `fillRect` directly onto the GPU canvas. Returns `true` if
/// handled on GPU (caller skips CPU rasterization).
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_gpu_fill_rect(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
    m: [f64; 6],
    rgba: [u8; 4],
    ga: f64,
) -> bool {
    let Some(id) = gpu_id_of(scope, st) else {
        return false;
    };
    maybe_bind_canvas_nid(scope, ctx, id);
    if has_clip(scope, st) || !is_source_over(scope, ctx) {
        return false;
    }
    let color = eff_color(rgba, ga);
    if color[3] == 0 {
        return true;
    }
    let w = prop_i32(scope, st, "w").unwrap_or(0) as f64;
    let h = prop_i32(scope, st, "h").unwrap_or(0) as f64;
    let (fx, fy, fw, fh, xf) = if m[1] == 0.0 && m[2] == 0.0 {
        let x0 = m[0] * x + m[4];
        let x1 = m[0] * (x + rw) + m[4];
        let y0 = m[3] * y + m[5];
        let y1 = m[3] * (y + rh) + m[5];
        (
            x0.min(x1) as f32,
            y0.min(y1) as f32,
            (x1 - x0).abs() as f32,
            (y1 - y0).abs() as f32,
            None,
        )
    } else {
        let (rx, rw) = if rw < 0.0 { (x + rw, -rw) } else { (x, rw) };
        let (ry, rh) = if rh < 0.0 { (y + rh, -rh) } else { (y, rh) };
        (
            rx as f32,
            ry as f32,
            rw as f32,
            rh as f32,
            mat_to_opt_f32(m),
        )
    };
    let full_opaque = xf.is_none()
        && color[3] == 255
        && fx <= 0.0
        && fy <= 0.0
        && f64::from(fx + fw) >= w
        && f64::from(fy + fh) >= h;
    if push_op_and_maybe_flush(
        id,
        Canvas2dGpuOp::FillRect {
            x: fx,
            y: fy,
            w: fw,
            h: fh,
            color,
            xf,
        },
        full_opaque,
    ) {
        if full_opaque && let Some(cid) = c2d_id_of_st(scope, st) {
            let _ = with_c2d_native_mut(cid, |ns| ns.gpu_active = true);
        }
        mark_c2d_dirty(scope, st);
        true
    } else {
        false
    }
}

/// Try queuing `clearRect` directly onto the GPU canvas.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_gpu_clear_rect(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
    m: [f64; 6],
) -> bool {
    let Some(id) = gpu_id_of(scope, st) else {
        return false;
    };
    if has_clip(scope, st) || m[1] != 0.0 || m[2] != 0.0 {
        return false;
    }
    let w = prop_i32(scope, st, "w").unwrap_or(0) as f64;
    let h = prop_i32(scope, st, "h").unwrap_or(0) as f64;
    let x0 = m[0] * x + m[4];
    let x1 = m[0] * (x + rw) + m[4];
    let y0 = m[3] * y + m[5];
    let y1 = m[3] * (y + rh) + m[5];
    let fx = x0.min(x1) as f32;
    let fy = y0.min(y1) as f32;
    let fw = (x1 - x0).abs() as f32;
    let fh = (y1 - y0).abs() as f32;
    let full_clear = fx <= 0.0 && fy <= 0.0 && f64::from(fx + fw) >= w && f64::from(fy + fh) >= h;
    let op = if full_clear {
        Canvas2dGpuOp::ClearAll
    } else {
        Canvas2dGpuOp::ClearRect {
            x: fx,
            y: fy,
            w: fw,
            h: fh,
        }
    };
    if push_op_and_maybe_flush(id, op, full_clear) {
        if full_clear && let Some(cid) = c2d_id_of_st(scope, st) {
            let _ = with_c2d_native_mut(cid, |ns| ns.gpu_active = true);
        }
        mark_c2d_dirty(scope, st);
        true
    } else {
        false
    }
}

/// Try queuing `strokeRect` directly onto the GPU canvas.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_gpu_stroke_rect(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    x: f64,
    y: f64,
    rw: f64,
    rh: f64,
    lw: f64,
    m: [f64; 6],
    rgba: [u8; 4],
    ga: f64,
) -> bool {
    let Some(id) = gpu_id_of(scope, st) else {
        return false;
    };
    maybe_bind_canvas_nid(scope, ctx, id);
    if has_clip(scope, st) || !is_source_over(scope, ctx) || m[1] != 0.0 || m[2] != 0.0 {
        return false;
    }
    let color = eff_color(rgba, ga);
    if color[3] == 0 {
        return true;
    }
    let x0 = m[0] * x + m[4];
    let x1 = m[0] * (x + rw) + m[4];
    let y0 = m[3] * y + m[5];
    let y1 = m[3] * (y + rh) + m[5];
    let scale = ((m[0].abs() + m[3].abs()) * 0.5).max(1e-3);
    if push_op_and_maybe_flush(
        id,
        Canvas2dGpuOp::StrokeRect {
            x: x0.min(x1) as f32,
            y: y0.min(y1) as f32,
            w: (x1 - x0).abs() as f32,
            h: (y1 - y0).abs() as f32,
            line_width: (lw * scale) as f32,
            color,
            xf: None,
        },
        false,
    ) {
        mark_c2d_dirty(scope, st);
        true
    } else {
        false
    }
}

/// Try queuing `ctx.fill()` onto GPU when the active path is a single full
/// circle/ellipse (`arc`/`ellipse`) or rectangle (`rect`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_gpu_fill_fast_path(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    m: [f64; 6],
    rgba: [u8; 4],
    ga: f64,
) -> bool {
    let Some(id) = gpu_id_of(scope, st) else {
        return false;
    };
    maybe_bind_canvas_nid(scope, ctx, id);
    if has_clip(scope, st) || !is_source_over(scope, ctx) {
        return false;
    }
    let shape = GPU_CANVASES.with(|map| {
        map.borrow()
            .get(&id)
            .filter(|e| e.gpu_active)
            .and_then(|e| e.fast_shape)
    });
    let Some(shape) = shape else {
        return false;
    };
    let color = eff_color(rgba, ga);
    if color[3] == 0 {
        return true;
    }
    let op = match shape {
        FastPathShape::Empty => return true,
        FastPathShape::Ellipse { cx, cy, rx, ry } => {
            if m[1] == 0.0 && m[2] == 0.0 {
                let srx = (rx * m[0].abs()) as f32;
                let sry = (ry * m[3].abs()) as f32;
                let scx = (m[0] * cx + m[4]) as f32;
                let scy = (m[3] * cy + m[5]) as f32;
                Canvas2dGpuOp::FillRounded {
                    x: scx - srx,
                    y: scy - sry,
                    w: srx * 2.0,
                    h: sry * 2.0,
                    rx: srx,
                    ry: sry,
                    color,
                    xf: None,
                }
            } else {
                Canvas2dGpuOp::FillRounded {
                    x: (cx - rx) as f32,
                    y: (cy - ry) as f32,
                    w: (rx * 2.0) as f32,
                    h: (ry * 2.0) as f32,
                    rx: rx as f32,
                    ry: ry as f32,
                    color,
                    xf: mat_to_opt_f32(m),
                }
            }
        }
        FastPathShape::Rect { x, y, w, h } => {
            if m[1] == 0.0 && m[2] == 0.0 {
                let x0 = m[0] * x + m[4];
                let x1 = m[0] * (x + w) + m[4];
                let y0 = m[3] * y + m[5];
                let y1 = m[3] * (y + h) + m[5];
                Canvas2dGpuOp::FillRect {
                    x: x0.min(x1) as f32,
                    y: y0.min(y1) as f32,
                    w: (x1 - x0).abs() as f32,
                    h: (y1 - y0).abs() as f32,
                    color,
                    xf: None,
                }
            } else {
                Canvas2dGpuOp::FillRect {
                    x: x as f32,
                    y: y as f32,
                    w: w as f32,
                    h: h as f32,
                    color,
                    xf: mat_to_opt_f32(m),
                }
            }
        }
    };
    if push_op_and_maybe_flush(id, op, false) {
        mark_c2d_dirty(scope, st);
        true
    } else {
        false
    }
}

/// Try queuing a pre-rasterized RGBA glyph tile (`fillText`) onto the GPU canvas.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_gpu_blit_rgba(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    x0: i64,
    y0: i64,
    tw: i32,
    th: i32,
    alpha: f64,
    td: &[std::cell::Cell<u8>],
) -> bool {
    let Some(id) = gpu_id_of(scope, st) else {
        return false;
    };
    maybe_bind_canvas_nid(scope, ctx, id);
    if has_clip(scope, st) || !is_source_over(scope, ctx) || tw <= 0 || th <= 0 {
        return false;
    }
    let is_active = GPU_CANVASES.with(|map| map.borrow().get(&id).is_some_and(|e| e.gpu_active));
    if !is_active {
        return false;
    }
    let expected = (tw as usize).saturating_mul(th as usize).saturating_mul(4);
    if td.len() < expected {
        return false;
    }
    let rgba: Vec<u8> = td[..expected].iter().map(std::cell::Cell::get).collect();
    if push_op_and_maybe_flush(
        id,
        Canvas2dGpuOp::BlitRgba {
            x: x0 as f32,
            y: y0 as f32,
            w: tw as u32,
            h: th as u32,
            alpha: alpha.clamp(0.0, 1.0) as f32,
            premul: false,
            rgba,
        },
        false,
    ) {
        mark_c2d_dirty(scope, st);
        true
    } else {
        false
    }
}

/// Pure-byte variant of `try_gpu_blit_rgba` for cached glyph tiles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_gpu_blit_rgba_u8(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    x0: i64,
    y0: i64,
    tw: i32,
    th: i32,
    alpha: f64,
    td: &[u8],
) -> bool {
    let Some(id) = gpu_id_of(scope, st) else {
        return false;
    };
    maybe_bind_canvas_nid(scope, ctx, id);
    if has_clip(scope, st) || !is_source_over(scope, ctx) || tw <= 0 || th <= 0 {
        return false;
    }
    let is_active = GPU_CANVASES.with(|map| map.borrow().get(&id).is_some_and(|e| e.gpu_active));
    if !is_active {
        return false;
    }
    let expected = (tw as usize).saturating_mul(th as usize).saturating_mul(4);
    if td.len() < expected {
        return false;
    }
    if push_op_and_maybe_flush(
        id,
        Canvas2dGpuOp::BlitRgba {
            x: x0 as f32,
            y: y0 as f32,
            w: tw as u32,
            h: th as u32,
            alpha: alpha.clamp(0.0, 1.0) as f32,
            premul: false,
            rgba: td[..expected].to_vec(),
        },
        false,
    ) {
        mark_c2d_dirty(scope, st);
        true
    } else {
        false
    }
}

/// Ensure CPU `st.ab` contains the exact latest pixels before any CPU-only read
/// or write (`getImageData`, `toDataURL`, `toBlob`, `drawImage`, `putImageData`,
/// `clip`, complex `fill`/`stroke`, or `_buf` access).
pub(crate) fn ensure_cpu_synced(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) {
    let Some(id) = gpu_id_of(scope, st) else {
        return;
    };
    let pending = GPU_CANVASES.with(|map| {
        let mut guard = map.borrow_mut();
        let entry = guard.get_mut(&id)?;
        if !entry.gpu_active {
            return None;
        }
        entry.gpu_active = false;
        entry.fast_shape = None;
        entry.p2d_deferred = false;
        let ops = std::mem::take(&mut entry.ops);
        Some((
            entry.width,
            entry.height,
            entry.gpu_has_content,
            entry.gpu_executed_once,
            ops,
        ))
    });
    if let Some(cid) = c2d_id_of_st(scope, st) {
        let _ = with_c2d_native_mut(cid, |ns| ns.gpu_active = false);
    }
    let Some((w, h, has_content, executed_once, ops)) = pending else {
        return;
    };
    if !executed_once {
        // Nothing has been executed in VRAM yet: all drawing history since
        // creation/reset/full-clear sits in `ops`. Replay directly on CPU
        // without cold-initializing wgpu/Metal or stalling on GPU->CPU readback.
        // When `!has_content`, `st.ab` is already zeroed from creation/`reset()`.
        if has_content && !ops.is_empty() {
            replay_ops_to_cpu(scope, st, w, h, &ops);
        }
        return;
    }
    let Some(host) = CANVAS_GPU_HOST.get() else {
        return;
    };
    let gpu_ok = if ops.is_empty() {
        true
    } else {
        (host.execute)(id, w, h, &ops)
    };
    if !gpu_ok || !has_content {
        return;
    }
    let Some((rw, rh, pixels)) = (host.readback)(id) else {
        return;
    };
    if rw != w || rh != h {
        return;
    }
    if let Some(ab) =
        get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
    {
        let store = ab.get_backing_store();
        let n = pixels.len().min(store.len());
        for (dst, &src) in store[..n].iter().zip(pixels[..n].iter()) {
            dst.set(src);
        }
    }
}

/// Flush pending GPU Canvas2D draw ops into VRAM for frame composition.
/// Returns `Some((w, h, gpu_canvas_id))` when the canvas is GPU-resident and
/// ready to bind zero-copy during page paint (no CPU pixel transfer needed!).
pub(crate) fn flush_gpu_canvas(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
) -> Option<(i32, i32, u64)> {
    let id = gpu_id_of(scope, st)?;
    let job = GPU_CANVASES.with(|map| {
        let mut guard = map.borrow_mut();
        let entry = guard.get_mut(&id)?;
        if !entry.gpu_active {
            return None;
        }
        let ops = std::mem::take(&mut entry.ops);
        Some((entry.width, entry.height, entry.gpu_executed_once, ops))
    })?;
    let (w, h, executed_once, ops) = job;
    let executed = gpu_host().is_some_and(|host| (host.execute)(id, w, h, &ops));
    if !executed {
        // Fallback when hardware GPU turns out unavailable after optimistic
        // non-blocking queueing: replay full command history into CPU `st.ab`
        // so the caller's CPU upload path produces pixel-exact output.
        if !executed_once && !ops.is_empty() {
            replay_ops_to_cpu(scope, st, w, h, &ops);
        }
        GPU_CANVASES.with(|map| {
            if let Some(entry) = map.borrow_mut().get_mut(&id) {
                entry.gpu_active = false;
            }
        });
        if let Some(cid) = c2d_id_of_st(scope, st) {
            let _ = with_c2d_native_mut(cid, |ns| ns.gpu_active = false);
        }
        return None;
    }
    GPU_CANVASES.with(|map| {
        if let Some(entry) = map.borrow_mut().get_mut(&id) {
            entry.gpu_executed_once = true;
        }
    });
    Some((w as i32, h as i32, id))
}

#[inline]
fn blend_px(store: &[std::cell::Cell<u8>], idx: usize, sr: u8, sg: u8, sb: u8, sa: u8) {
    if sa == 0 || idx + 3 >= store.len() {
        return;
    }
    if sa == 255 {
        store[idx].set(sr);
        store[idx + 1].set(sg);
        store[idx + 2].set(sb);
        store[idx + 3].set(255);
        return;
    }
    let af = f32::from(sa) / 255.0;
    let da = f32::from(store[idx + 3].get()) / 255.0;
    let oa = af + da * (1.0 - af);
    if oa <= 1e-6 {
        return;
    }
    let inv = 1.0 - af;
    let r = (f32::from(sr) * af + f32::from(store[idx].get()) * da * inv) / oa;
    let g = (f32::from(sg) * af + f32::from(store[idx + 1].get()) * da * inv) / oa;
    let b = (f32::from(sb) * af + f32::from(store[idx + 2].get()) * da * inv) / oa;
    store[idx].set(r.round().clamp(0.0, 255.0) as u8);
    store[idx + 1].set(g.round().clamp(0.0, 255.0) as u8);
    store[idx + 2].set(b.round().clamp(0.0, 255.0) as u8);
    store[idx + 3].set((oa * 255.0).round().clamp(0.0, 255.0) as u8);
}

// CPU fallback rasterizer mirroring the flat fields of `Canvas2dGpuOp::FillRect`.
#[allow(clippy::too_many_arguments)]
fn cpu_fill_rect_op(
    store: &[std::cell::Cell<u8>],
    cw: i32,
    ch: i32,
    x: f32,
    y: f32,
    rw: f32,
    rh: f32,
    color: [u8; 4],
    xf: Option<[f32; 6]>,
) {
    if rw <= 0.0 || rh <= 0.0 || color[3] == 0 {
        return;
    }
    if let Some([a, b, c, d, e, f]) = xf {
        let det = a * d - b * c;
        if det.abs() < 1e-9 {
            return;
        }
        let inv_det = 1.0 / det;
        let corners = [
            (a * x + c * y + e, b * x + d * y + f),
            (a * (x + rw) + c * y + e, b * (x + rw) + d * y + f),
            (a * x + c * (y + rh) + e, b * x + d * (y + rh) + f),
            (
                a * (x + rw) + c * (y + rh) + e,
                b * (x + rw) + d * (y + rh) + f,
            ),
        ];
        let x0 = corners
            .iter()
            .map(|p| p.0)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .clamp(0.0, cw as f32) as i32;
        let y0 = corners
            .iter()
            .map(|p| p.1)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .clamp(0.0, ch as f32) as i32;
        let x1 = corners
            .iter()
            .map(|p| p.0)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .clamp(0.0, cw as f32) as i32;
        let y1 = corners
            .iter()
            .map(|p| p.1)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .clamp(0.0, ch as f32) as i32;
        for py in y0..y1 {
            let fy = py as f32 + 0.5 - f;
            for px in x0..x1 {
                let fx = px as f32 + 0.5 - e;
                let lx = (d * fx - c * fy) * inv_det;
                let ly = (-b * fx + a * fy) * inv_det;
                if lx >= x && lx <= x + rw && ly >= y && ly <= y + rh {
                    let idx = ((py * cw + px) as usize) * 4;
                    blend_px(store, idx, color[0], color[1], color[2], color[3]);
                }
            }
        }
        return;
    }
    let x0 = x.floor().clamp(0.0, cw as f32) as i32;
    let y0 = y.floor().clamp(0.0, ch as f32) as i32;
    let x1 = (x + rw).ceil().clamp(0.0, cw as f32) as i32;
    let y1 = (y + rh).ceil().clamp(0.0, ch as f32) as i32;
    for py in y0..y1 {
        let row = (py * cw) as usize;
        for px in x0..x1 {
            let idx = (row + px as usize) * 4;
            blend_px(store, idx, color[0], color[1], color[2], color[3]);
        }
    }
}

/// Replay queued `Canvas2dGpuOp`s directly onto CPU `st.ab` when hardware GPU
/// initialization turns out unavailable after optimistic non-blocking queueing.
fn replay_ops_to_cpu(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    w: u32,
    h: u32,
    ops: &[Canvas2dGpuOp],
) {
    let Some(ab) =
        get_prop(scope, st, "ab").and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
    else {
        return;
    };
    let store = ab.get_backing_store();
    let total = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if store.len() < total {
        return;
    }
    let cw = w as i32;
    let ch = h as i32;
    for op in ops {
        match op {
            Canvas2dGpuOp::ClearAll => {
                for cell in &store[..total] {
                    cell.set(0);
                }
            }
            Canvas2dGpuOp::ClearRect { x, y, w: rw, h: rh } => {
                let x0 = x.floor().clamp(0.0, cw as f32) as i32;
                let y0 = y.floor().clamp(0.0, ch as f32) as i32;
                let x1 = (x + rw).ceil().clamp(0.0, cw as f32) as i32;
                let y1 = (y + rh).ceil().clamp(0.0, ch as f32) as i32;
                for py in y0..y1 {
                    let row = (py * cw) as usize;
                    for px in x0..x1 {
                        let idx = (row + px as usize) * 4;
                        for c in 0..4 {
                            store[idx + c].set(0);
                        }
                    }
                }
            }
            Canvas2dGpuOp::FillRect {
                x,
                y,
                w: rw,
                h: rh,
                color,
                xf,
            } => cpu_fill_rect_op(&store, cw, ch, *x, *y, *rw, *rh, *color, *xf),
            Canvas2dGpuOp::FillRounded {
                x,
                y,
                w: rw,
                h: rh,
                rx,
                ry,
                color,
                xf,
            } => {
                if *rw <= 0.0 || *rh <= 0.0 || color[3] == 0 {
                    continue;
                }
                let cx = *x + *rw * 0.5;
                let cy = *y + *rh * 0.5;
                let erx = rx.min(*rw * 0.5).max(1e-4);
                let ery = ry.min(*rh * 0.5).max(1e-4);
                let inner_hx = (*rw * 0.5 - erx).max(0.0);
                let inner_hy = (*rh * 0.5 - ery).max(0.0);
                let (a, b, c, d, e, f) = xf.map_or((1.0, 0.0, 0.0, 1.0, 0.0, 0.0), |m| {
                    (m[0], m[1], m[2], m[3], m[4], m[5])
                });
                let det = a * d - b * c;
                if det.abs() < 1e-9 {
                    continue;
                }
                let inv_det = 1.0 / det;
                let corners = [
                    (a * *x + c * *y + e, b * *x + d * *y + f),
                    (a * (*x + *rw) + c * *y + e, b * (*x + *rw) + d * *y + f),
                    (a * *x + c * (*y + *rh) + e, b * *x + d * (*y + *rh) + f),
                    (
                        a * (*x + *rw) + c * (*y + *rh) + e,
                        b * (*x + *rw) + d * (*y + *rh) + f,
                    ),
                ];
                let x0 = corners
                    .iter()
                    .map(|p| p.0)
                    .fold(f32::INFINITY, f32::min)
                    .floor()
                    .clamp(0.0, cw as f32) as i32;
                let y0 = corners
                    .iter()
                    .map(|p| p.1)
                    .fold(f32::INFINITY, f32::min)
                    .floor()
                    .clamp(0.0, ch as f32) as i32;
                let x1 = corners
                    .iter()
                    .map(|p| p.0)
                    .fold(f32::NEG_INFINITY, f32::max)
                    .ceil()
                    .clamp(0.0, cw as f32) as i32;
                let y1 = corners
                    .iter()
                    .map(|p| p.1)
                    .fold(f32::NEG_INFINITY, f32::max)
                    .ceil()
                    .clamp(0.0, ch as f32) as i32;
                for py in y0..y1 {
                    let fy = py as f32 + 0.5 - f;
                    for px in x0..x1 {
                        let fx = px as f32 + 0.5 - e;
                        let lx = (d * fx - c * fy) * inv_det;
                        let ly = (-b * fx + a * fy) * inv_det;
                        let qx = ((lx - cx).abs() - inner_hx).max(0.0) / erx;
                        let qy = ((ly - cy).abs() - inner_hy).max(0.0) / ery;
                        if qx * qx + qy * qy <= 1.0 {
                            let idx = ((py * cw + px) as usize) * 4;
                            blend_px(&store, idx, color[0], color[1], color[2], color[3]);
                        }
                    }
                }
            }
            Canvas2dGpuOp::StrokeRect {
                x,
                y,
                w: rw,
                h: rh,
                line_width,
                color,
                xf,
            } => {
                let lw = (*line_width).max(0.0);
                if lw <= 0.0 || color[3] == 0 {
                    continue;
                }
                let half = lw * 0.5;
                // Top and bottom full-width bars, plus left and right vertical bars.
                cpu_fill_rect_op(
                    &store,
                    cw,
                    ch,
                    *x - half,
                    *y - half,
                    *rw + lw,
                    lw,
                    *color,
                    *xf,
                );
                cpu_fill_rect_op(
                    &store,
                    cw,
                    ch,
                    *x - half,
                    *y + *rh - half,
                    *rw + lw,
                    lw,
                    *color,
                    *xf,
                );
                let inner_h = (*rh - lw).max(0.0);
                if inner_h > 0.0 {
                    cpu_fill_rect_op(
                        &store,
                        cw,
                        ch,
                        *x - half,
                        *y + half,
                        lw,
                        inner_h,
                        *color,
                        *xf,
                    );
                    cpu_fill_rect_op(
                        &store,
                        cw,
                        ch,
                        *x + *rw - half,
                        *y + half,
                        lw,
                        inner_h,
                        *color,
                        *xf,
                    );
                }
            }
            Canvas2dGpuOp::BlitRgba {
                x,
                y,
                w: tw,
                h: th,
                alpha,
                premul,
                rgba,
            } => {
                let bx = x.round() as i32;
                let by = y.round() as i32;
                let tw_i = *tw as i32;
                let th_i = *th as i32;
                for sy in 0..th_i {
                    let dy = by + sy;
                    if dy < 0 || dy >= ch {
                        continue;
                    }
                    for sx in 0..tw_i {
                        let dx = bx + sx;
                        if dx < 0 || dx >= cw {
                            continue;
                        }
                        let si = ((sy * tw_i + sx) as usize) * 4;
                        if si + 3 >= rgba.len() {
                            continue;
                        }
                        let sa_raw = rgba[si + 3];
                        if sa_raw == 0 {
                            continue;
                        }
                        let sa = (f32::from(sa_raw) * alpha.clamp(0.0, 1.0))
                            .round()
                            .clamp(0.0, 255.0) as u8;
                        let (sr, sg, sb) = if *premul && sa_raw < 255 {
                            let inv = 255.0 / f32::from(sa_raw);
                            (
                                (f32::from(rgba[si]) * inv).round().clamp(0.0, 255.0) as u8,
                                (f32::from(rgba[si + 1]) * inv).round().clamp(0.0, 255.0) as u8,
                                (f32::from(rgba[si + 2]) * inv).round().clamp(0.0, 255.0) as u8,
                            )
                        } else {
                            (rgba[si], rgba[si + 1], rgba[si + 2])
                        };
                        let di = ((dy * cw + dx) as usize) * 4;
                        blend_px(&store, di, sr, sg, sb, sa);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn dummy_pending(canvas_nid: Option<u32>) -> PendingGpuCanvas {
        PendingGpuCanvas {
            width: 300,
            height: 200,
            canvas_nid,
            canvas_nid_checked: canvas_nid.is_some(),
            gpu_active: true,
            gpu_has_content: false,
            gpu_executed_once: false,
            ops: Vec::new(),
            fast_shape: None,
            p2d_deferred: false,
        }
    }

    #[test]
    fn purge_gpu_canvases_removes_matching_nids_and_preserves_live_ones() {
        GPU_CANVASES.with(|map| {
            let mut m = map.borrow_mut();
            m.clear();
            m.insert(9001, dummy_pending(Some(42)));
            m.insert(9002, dummy_pending(Some(99)));
            m.insert(9003, dummy_pending(None));
        });
        GPU_CANVAS_NONEMPTY.set(true);

        let mut vm = diting_runtime::vm::Vm::new();
        let dead: HashSet<u32> = [42].into_iter().collect();
        vm.with_scope(|scope| {
            purge_gpu_canvases_for_iframe(scope, &dead, 0);
        });

        GPU_CANVASES.with(|map| {
            let m = map.borrow();
            assert!(
                !m.contains_key(&9001),
                "unloaded iframe canvas must be purged"
            );
            assert!(m.contains_key(&9002), "surviving canvas must stay");
            assert!(m.contains_key(&9003), "unbound canvas must stay");
        });
        GPU_CANVASES.with(|map| map.borrow_mut().clear());
        GPU_CANVAS_NONEMPTY.set(false);
    }
}
