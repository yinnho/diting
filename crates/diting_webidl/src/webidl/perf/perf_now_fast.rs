//! Dedicated V8 158 `Type::Float64` Fast API (`Performance.prototype.now`) and
//! packed 12-internal-field per-`Performance` clock storage.
//!
//! Layout (`PERF_PACKED_FIELD_COUNT = 12`, globally disjoint from counts
//! 1..=11 and 18):
//! - internal field 0: `v8::Integer` Smi state tag:
//!   - `0` = unsynced (snapshot-bake safe — zero aligned pointers or buffers in
//!     snapshot; lazily synced from `__diting_liftSlot` on first `now()`).
//!   - `1` = main-realm `window.performance` (backed directly by
//!     `WebidlRealmState::{perf_time_origin, perf_coi, perf_last_now}`).
//!   - `2` = iframe / worker `Performance` (backed by a 24-byte `v8::ArrayBuffer`
//!     in internal field 1 holding `PerfClockBuf { time_origin, last_now, coi }`,
//!     auto-reclaimed by V8 GC with zero `v8::Weak` teardown risk).
//! - internal field 1: `v8::ArrayBuffer` (24 bytes) when field 0 == `2`, else `undefined`.
//! - internal fields 2..=11: unused (keeps count `12` globally disjoint).
//!
//! Safety contract (V8 158 non-Void Fast API):
//! - `fast_perf_now` returns `Type::Float64` and NEVER invokes user JS on any path.
//! - Invalid receivers throw `TypeError: Illegal invocation` cleanly.

#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

use v8::{Local, Name, PropertyAttribute};

use super::perf_slot;
use crate::webidl::core::convert::throw_type_error as throw_type_err;
use crate::webidl::core::v8_util::{as_obj, istr, priv_get, prop_obj, webidl_cb};
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, push_fast_cfunc_refs,
};

pub(super) const PERF_PACKED_FIELD_COUNT: usize = 12;
pub(super) const PRIV_PERF_BRAND: &[u8] = b"diting#perf:brand";

const CLOCK_TAG_UNSYNCED: i32 = 0;
const CLOCK_TAG_MAIN: i32 = 1;
const CLOCK_TAG_BUFFER: i32 = 2;

#[repr(C)]
struct PerfClockBuf {
    time_origin: f64,
    last_now: f64,
    coi: u64,
}

const PERF_CLOCK_BUF_BYTES: usize = std::mem::size_of::<PerfClockBuf>();

#[cfg(test)]
pub(crate) static FAST_PERF_NOW_HITS: AtomicUsize = AtomicUsize::new(0);

/// Raw unquantized epoch time in milliseconds for relative elapsed deltas.
#[inline]
pub(crate) fn raw_epoch_ms_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.0
}

/// Coarsen a relative elapsed duration in ms to exact IEEE-754 dyadic steps:
/// 1/128 ms (7.8125us >= 5us) when cross-origin isolated, or 1/8 ms
/// (125us >= 100us) otherwise. Dyadic steps avoid ULP drift across subtraction.
#[inline]
pub(crate) fn coarsen_elapsed_ms(elapsed_ms: f64, coi: bool) -> f64 {
    let clamped = elapsed_ms.max(0.0);
    if coi {
        (clamped * 128.0).floor() / 128.0
    } else {
        (clamped * 8.0).floor() / 8.0
    }
}

/// Sub-ms wall clock quantized to exact dyadic 1/8 ms (125us >= 100us) steps.
/// Direct Rust call shared by Window, iframe, and Worker realms — zero `_OPS`.
#[inline]
pub(crate) fn clock_ms_now() -> f64 {
    (raw_epoch_ms_now() * 8.0).floor() / 8.0
}

/// Fast pure-Rust high-resolution timestamp for `new Event(...)` (`DOM §2.2`),
/// bypassing JS `performance.now()` property lookup and function call overhead
/// once the realm's `timeOrigin` has been seeded.
#[inline]
pub(crate) fn fast_event_timestamp_now(scope: &mut v8::PinScope<'_, '_>) -> Option<f64> {
    if crate::dom_wrapper::has_child_iframes(scope) {
        let cur_global = scope.get_current_context().global(scope);
        let mk = crate::webidl::core::v8_util::priv_key(scope, "diting#iso_membrane_primordials");
        if cur_global
            .get_private(scope, mk)
            .is_none_or(|v| v.is_undefined())
        {
            return None;
        }
    }
    crate::realm_state::with_active_realm_ref(scope, |st| {
        let to = st.perf_time_origin.get();
        if !to.is_finite() {
            return None;
        }
        let coi = st.perf_coi.get();
        let mut ms = coarsen_elapsed_ms(raw_epoch_ms_now() - to, coi);
        let last = st.perf_last_now.get();
        if ms < last {
            ms = last;
        } else {
            st.perf_last_now.set(ms);
        }
        Some(ms)
    })
    .flatten()
}

/// Build the `Performance` WebIDL constructor inheriting from `EventTarget`
/// with `PERF_PACKED_FIELD_COUNT` (12) internal fields on every instance.
pub(super) fn build_perf_sub_iface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let (parent_ctor, parent_proto) =
        crate::webidl::finalize::finalize_core::get_proto(scope, global, "EventTarget")?;
    let name_s = v8::String::new(scope, "Performance").unwrap();
    let mut b = v8::FunctionTemplate::builder_raw(cb).length(0);
    if let Some(d) = data {
        b = b.data(d);
    }
    let tmpl = b.build(scope);
    tmpl.set_class_name(name_s);
    tmpl.read_only_prototype();
    tmpl.instance_template(scope)
        .set_internal_field_count(PERF_PACKED_FIELD_COUNT);
    let ctor_fn = tmpl.get_function(scope)?;
    ctor_fn.set_name(name_s);
    let ctor_obj: Local<v8::Object> = ctor_fn.into();
    let pk = istr(scope, b"prototype");
    let proto = as_obj(ctor_obj.get(scope, pk.into())?)?;
    let ck = istr(scope, b"constructor");
    let _ = proto.delete(scope, ck.into());
    let tag_sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
    let _ = proto.define_own_property(
        scope,
        tag_sym,
        name_s.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    let _ = global.define_own_property(
        scope,
        name_s.into(),
        ctor_obj.into(),
        PropertyAttribute::DONT_ENUM,
    );
    let _ = ctor_obj.set_prototype(scope, parent_ctor.into());
    let _ = proto.set_prototype(scope, parent_proto.into());
    Some((ctor_obj, proto))
}

#[inline]
pub(super) fn is_packed_perf(obj: Local<'_, v8::Object>) -> bool {
    !obj.is_proxy() && obj.internal_field_count() == PERF_PACKED_FIELD_COUNT
}

#[inline]
fn read_clock_tag(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> i32 {
    obj.get_internal_field(scope, 0)
        .and_then(|d| Local::<v8::Value>::try_from(d).ok())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(CLOCK_TAG_UNSYNCED)
}

#[inline]
fn read_clock_buf_ptr(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<*mut PerfClockBuf> {
    let data = obj.get_internal_field(scope, 1)?;
    let val = Local::<v8::Value>::try_from(data).ok()?;
    let ab = Local::<v8::ArrayBuffer>::try_from(val).ok()?;
    if ab.byte_length() < PERF_CLOCK_BUF_BYTES {
        return None;
    }
    ab.data().map(|p| p.as_ptr().cast::<PerfClockBuf>())
}

#[inline]
fn tick_main_realm_clock(scope: &v8::PinScope<'_, '_>) -> Option<f64> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate.
            let rs = unsafe { &*rp };
            let to = rs.perf_time_origin.get();
            if !to.is_finite() {
                return None;
            }
            let ms = coarsen_elapsed_ms(raw_epoch_ms_now() - to, rs.perf_coi.get())
                .max(rs.perf_last_now.get());
            rs.perf_last_now.set(ms);
            return Some(ms);
        }
    }
    crate::realm_state::with_active_realm_ref(scope, |rs| {
        let to = rs.perf_time_origin.get();
        if !to.is_finite() {
            return None;
        }
        let ms = coarsen_elapsed_ms(raw_epoch_ms_now() - to, rs.perf_coi.get())
            .max(rs.perf_last_now.get());
        rs.perf_last_now.set(ms);
        Some(ms)
    })
    .flatten()
}

#[inline]
fn tick_buf_clock(ptr: *mut PerfClockBuf) -> f64 {
    // SAFETY: `ptr` points into a live, GC-pinned 24-byte `v8::ArrayBuffer`
    // stored in internal field 1 (unreachable from JS, single-threaded isolate).
    let raw = unsafe { std::ptr::read_unaligned(ptr) };
    let ms =
        coarsen_elapsed_ms(raw_epoch_ms_now() - raw.time_origin, raw.coi != 0).max(raw.last_now);
    let updated = PerfClockBuf {
        time_origin: raw.time_origin,
        last_now: ms,
        coi: raw.coi,
    };
    // SAFETY: same live 24-byte backing store.
    unsafe { std::ptr::write_unaligned(ptr, updated) };
    ms
}

/// Sync updated `timeOrigin` into a `Performance` object's packed clock slot
/// (if already initialized) and reset its monotonic `last_now` watermark.
pub(crate) fn sync_perf_clock_time_origin(
    scope: &mut v8::PinScope<'_, '_>,
    perf: Local<'_, v8::Object>,
    time_origin: f64,
) {
    if !is_packed_perf(perf) {
        return;
    }
    match read_clock_tag(scope, perf) {
        CLOCK_TAG_MAIN => {
            let _ = crate::realm_state::with_active_realm_ref(scope, |rs| {
                rs.perf_time_origin.set(time_origin);
                rs.perf_last_now.set(f64::NEG_INFINITY);
            });
        }
        CLOCK_TAG_BUFFER => {
            if let Some(ptr) = read_clock_buf_ptr(scope, perf) {
                // SAFETY: `ptr` points to our private 24-byte `ArrayBuffer`.
                let mut cur = unsafe { std::ptr::read_unaligned(ptr) };
                cur.time_origin = time_origin;
                cur.last_now = f64::NEG_INFINITY;
                unsafe { std::ptr::write_unaligned(ptr, cur) };
            }
        }
        _ => {}
    }
}

/// Sync updated cross-origin-isolation flag into a `Performance` object's
/// packed clock slot (if already initialized).
pub(super) fn sync_perf_clock_coi(
    scope: &mut v8::PinScope<'_, '_>,
    perf: Local<'_, v8::Object>,
    coi: bool,
) {
    if !is_packed_perf(perf) {
        return;
    }
    match read_clock_tag(scope, perf) {
        CLOCK_TAG_MAIN => {
            let _ = crate::realm_state::with_active_realm_ref(scope, |rs| {
                rs.perf_coi.set(coi);
            });
        }
        CLOCK_TAG_BUFFER => {
            if let Some(ptr) = read_clock_buf_ptr(scope, perf) {
                // SAFETY: `ptr` points to our private 24-byte `ArrayBuffer`.
                let mut cur = unsafe { std::ptr::read_unaligned(ptr) };
                cur.coi = u64::from(coi);
                unsafe { std::ptr::write_unaligned(ptr, cur) };
            }
        }
        _ => {}
    }
}

#[inline(never)]
fn init_and_tick_perf_clock(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> f64 {
    let cur_g = scope.get_current_context().global(scope);
    let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let brand_tag = priv_get(scope, this, PRIV_PERF_BRAND)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let is_main =
        brand_tag == 2 || prop_obj(scope, top_g, "performance").is_some_and(|p| p == this);
    let slot_obj = perf_slot(scope, top_g, this);
    let tk = istr(scope, b"_timeOrigin");
    let to = if is_main {
        crate::realm_state::with_active_realm_ref(scope, |rs| rs.perf_time_origin.get())
            .filter(|n| n.is_finite())
            .or_else(|| {
                slot_obj
                    .and_then(|s| s.get(scope, tk.into()))
                    .and_then(|v| v.number_value(scope))
            })
    } else {
        slot_obj
            .and_then(|s| s.get(scope, tk.into()))
            .and_then(|v| v.number_value(scope))
    }
    .filter(|n| n.is_finite())
    .unwrap_or(0.0);

    let ck = istr(scope, b"_coi");
    let coi = slot_obj
        .and_then(|s| s.get(scope, ck.into()))
        .filter(|v| v.is_boolean())
        .map(|v| v.boolean_value(scope))
        .unwrap_or_else(|| {
            if is_main {
                crate::realm_state::with_active_realm_ref(scope, |rs| rs.perf_coi.get())
                    .unwrap_or(false)
            } else {
                false
            }
        });

    let lk = istr(scope, b"_lastNow");
    let slot_last = slot_obj
        .and_then(|s| s.get(scope, lk.into()))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NEG_INFINITY);

    let mut ms = coarsen_elapsed_ms(raw_epoch_ms_now() - to, coi).max(slot_last);

    if is_main {
        let ok = crate::realm_state::with_active_realm_ref(scope, |rs| {
            rs.perf_time_origin.set(to);
            rs.perf_coi.set(coi);
            ms = ms.max(rs.perf_last_now.get());
            rs.perf_last_now.set(ms);
        })
        .is_some();
        if ok && is_packed_perf(this) {
            let tag_v: Local<v8::Value> = v8::Integer::new(scope, CLOCK_TAG_MAIN).into();
            this.set_internal_field(0, tag_v.into());
        }
        return ms;
    }

    if is_packed_perf(this) {
        let ab = if !cur_g.strict_equals(top_g.into())
            && let Some(top_ctx) = top_g.get_creation_context(scope)
        {
            let tscope = &mut v8::ContextScope::new(scope, top_ctx);
            v8::ArrayBuffer::new(tscope, PERF_CLOCK_BUF_BYTES)
        } else {
            v8::ArrayBuffer::new(scope, PERF_CLOCK_BUF_BYTES)
        };
        if let Some(p) = ab.data() {
            let buf = PerfClockBuf {
                time_origin: to,
                last_now: ms,
                coi: u64::from(coi),
            };
            // SAFETY: freshly allocated 24-byte `ArrayBuffer` backing store.
            unsafe { std::ptr::write_unaligned(p.as_ptr().cast::<PerfClockBuf>(), buf) };
            let tag_v: Local<v8::Value> = v8::Integer::new(scope, CLOCK_TAG_BUFFER).into();
            let ab_v: Local<v8::Value> = ab.into();
            this.set_internal_field(0, tag_v.into());
            this.set_internal_field(1, ab_v.into());
            return ms;
        }
    }
    if let Some(s) = slot_obj {
        let mv = v8::Number::new(scope, ms);
        let _ = s.set(scope, lk.into(), mv.into());
    }
    ms
}

/// Pure-native `Performance.prototype.now()` computation with zero `v8::Object::Get`,
/// zero `priv_get`, zero `read_patch_slot`, and zero user JS on every path.
/// Returns `None` after throwing `TypeError: Illegal invocation` on non-`Performance` receivers.
#[inline]
pub(crate) fn perf_now_for_obj(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Value>,
) -> Option<f64> {
    let Ok(raw_obj) = Local::<v8::Object>::try_from(recv) else {
        throw_type_err(scope, "Illegal invocation");
        return None;
    };
    let this = if is_packed_perf(raw_obj) {
        raw_obj
    } else if raw_obj.is_proxy() {
        let Some(unwrapped) = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, raw_obj)
        else {
            throw_type_err(scope, "Illegal invocation");
            return None;
        };
        if !is_packed_perf(unwrapped) {
            throw_type_err(scope, "Illegal invocation");
            return None;
        }
        unwrapped
    } else {
        throw_type_err(scope, "Illegal invocation");
        return None;
    };
    match read_clock_tag(scope, this) {
        CLOCK_TAG_BUFFER => {
            if let Some(ptr) = read_clock_buf_ptr(scope, this) {
                return Some(tick_buf_clock(ptr));
            }
            Some(init_and_tick_perf_clock(scope, this))
        }
        CLOCK_TAG_MAIN => {
            if let Some(ms) = tick_main_realm_clock(scope) {
                return Some(ms);
            }
            Some(init_and_tick_perf_clock(scope, this))
        }
        _ => Some(init_and_tick_perf_clock(scope, this)),
    }
}

// Dedicated slow/megamorphic callback for `Performance.prototype.now`.
webidl_cb!(pub(crate) fn cb_perf_now(scope, args, mut rv) {
    if let Some(ms) = perf_now_for_obj(scope, args.this().into()) {
        rv.set_double(ms);
    }
});

// SAFETY: V8 TurboFan invokes `Type::Float64` Fast API callbacks with a valid
// `Local<v8::Value>` receiver and non-null `FastApiCallbackOptions`. Never
// invokes user JS on any path.
unsafe extern "C" fn fast_perf_now(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> f64 {
    #[cfg(test)]
    FAST_PERF_NOW_HITS.fetch_add(1, Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary(0.0, || {
        // SAFETY: `options` is non-null for the duration of this Fast API call.
        let opts = unsafe { &*options };
        // SAFETY: `opts` originates from an active V8 Fast API callback.
        v8::callback_scope!(unsafe scope, opts);
        perf_now_for_obj(scope, recv).unwrap_or(0.0)
    })
}

static INFO_PERF_NOW: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Float64.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

pub(crate) static FAST_PERF_NOW: SyncCFunction =
    SyncCFunction::new(fast_perf_now as *const std::ffi::c_void, &INFO_PERF_NOW);

/// Register `FAST_PERF_NOW`'s 3 external-reference pointers for V8 snapshots.
pub(crate) fn push_perf_fast_api_refs(refs: &mut Vec<RawCb>) {
    push_fast_cfunc_refs(refs, &FAST_PERF_NOW);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn perf_now_fast_api_main_iframe_and_illegal_invocation() {
        crate::init_runtime();
        let mut vm = diting_runtime::Vm::new();
        let dom = diting_dom::DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });

        let hits_before = FAST_PERF_NOW_HITS.load(Ordering::Relaxed);
        let res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    // Stamp distinct timeOrigin on main window vs iframe.
                    const mainOrigin = performance.timeOrigin;
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    const ip = fr.contentWindow.performance;
                    if (ip === performance) throw new Error('expected distinct iframe performance');
                    if (typeof ip.timeOrigin !== 'number' || !(ip.timeOrigin > 0)) {
                        throw new Error('bad iframe timeOrigin: ' + ip.timeOrigin);
                    }

                    // Hot loop triggering TurboFan V8 158 Fast API on BOTH main and iframe performance.now()
                    function hotNow(p, n) {
                        let prev = -1;
                        let sum = 0;
                        for (let i = 0; i < n; i++) {
                            const t = p.now();
                            if (t < prev || !Number.isFinite(t)) {
                                throw new Error('non-monotonic now: ' + t + ' < ' + prev);
                            }
                            prev = t;
                            sum += t;
                        }
                        return prev;
                    }
                    const tMain = hotNow(performance, 15000);
                    const tFrame = hotNow(ip, 15000);
                    if (!(tMain >= 0) || !(tFrame >= 0)) throw new Error('negative now');

                    // Illegal invocations after TurboFan compilation must throw TypeError.
                    const nowFn = Performance.prototype.now;
                    const bads = [{}, null, undefined, 42, Object.create(Performance.prototype), new Proxy(performance, {})];
                    for (let i = 0; i < 1000; i++) {
                        let threw = false;
                        try { nowFn.call(bads[i % bads.length]); } catch (e) { threw = e instanceof TypeError; }
                        if (!threw) throw new Error('expected TypeError for bad receiver ' + i);
                    }
                    // performance.mark & measure still work seamlessly.
                    performance.mark('m1');
                    performance.mark('m2');
                    const m = performance.measure('ms', 'm1', 'm2');
                    if (m.name !== 'ms' || m.duration < 0) throw new Error('measure failed');
                    fr.remove();
                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
        let hits_after = FAST_PERF_NOW_HITS.load(Ordering::Relaxed);
        assert!(
            hits_after > hits_before,
            "expected TurboFan FAST_PERF_NOW hits > 0, got {}",
            hits_after - hits_before
        );
    }
}
