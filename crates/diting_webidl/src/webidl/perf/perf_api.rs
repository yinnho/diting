//! Native `Performance` interface and `globalThis.performance` singleton
//! (`performance.js` part 2).
//!
//! All internal fields (`marks`, `measures`, `navEntry`, `paintEntries`, `resources`,
//! `resourceCap`, `rtSecondary`, `rtFullPending`, `timeOrigin`, `timing`, `navigation`,
//! `memory`, `noise`, `evtCounts`) live inside `__diting_liftSlot(this)` so `performance`
//! carries zero own properties.

use super::perf_entries::{
    ST_PERF_INIT, ST_PERF_LAST, bump_dropped_count, install_perf_entries, mint_mark, mint_measure,
    mint_nav, mint_paint, mint_resource, mk_op, parse_mark_options, read_op_st, read_st,
};
use super::perf_observer::{parse_measure_args, po_emit, po_emit_for, sort_entries_by_start};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::prop_str;
use crate::webidl::core::value_families::{build_sub_iface, is_instance_of_global, seal_iface};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::media::audio_nodes::def_acc_on;
use v8::{Local, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_perf_ctor, cb_perf_acc, cb_perf_method, cb_perf_buf_full_timer, cb_ready_state_get,
    cb_ready_state_set, cb_popups_get, cb_popups_set, cb_popups_wrap_open,
);

use crate::webidl::core::convert::throw_type_error as throw_type_err;

pub(super) fn perf_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    Some(crate::webidl::core::runtime_shims::ensure_lift_slot(
        scope, this,
    ))
}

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
    // When child iframe realms exist, a child iframe's `Event` constructor runs
    // in its own `v8::Context` with a distinct `performance.timeOrigin` and
    // `_coi`. Only take the main-realm fast path when executing in the main
    // realm context.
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

const PRIV_PERF_BRAND: &[u8] = b"diting#perf:brand";
const PRIV_PERF_COI_SYNCED: &[u8] = b"diting#perf:coi_synced";

fn perf_now(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
    ps: Option<Local<'_, v8::Object>>,
    brand_tag: i32,
) -> f64 {
    use crate::webidl::core::v8_util::{istr, priv_get, priv_set};
    let to_k = istr(scope, b"timeOrigin");
    let has_own_to = this.has_own_property(scope, to_k.into()) == Some(true);
    let synced = brand_tag == 2
        && !has_own_to
        && priv_get(scope, this, PRIV_PERF_COI_SYNCED).is_some_and(|v| v.is_true());
    if synced
        && let Some(ms) = crate::realm_state::with_active_realm_ref(scope, |rs| {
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
    {
        return ms;
    }
    let slot_obj = ps.or_else(|| perf_slot(scope, global, this));
    let tk = istr(scope, b"_timeOrigin");
    let to = if has_own_to {
        this.get(scope, to_k.into())
            .and_then(|v| v.number_value(scope))
    } else if brand_tag == 2 {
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
            let gk = istr(scope, b"crossOriginIsolated");
            global
                .get(scope, gk.into())
                .is_some_and(|v| v.boolean_value(scope))
        });
    let mut ms = coarsen_elapsed_ms(raw_epoch_ms_now() - to, coi);
    if brand_tag == 2 && !has_own_to {
        let _ = crate::realm_state::with_active_realm_ref(scope, |rs| {
            rs.perf_time_origin.set(to);
            rs.perf_coi.set(coi);
            ms = ms.max(rs.perf_last_now.get());
            rs.perf_last_now.set(ms);
        });
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        priv_set(scope, this, PRIV_PERF_COI_SYNCED, tv);
        return ms;
    }
    let is_main =
        brand_tag == 2 || prop_obj(scope, global, "performance").is_some_and(|p| p == this);
    let lk = istr(scope, b"_lastNow");
    let mut last = slot_obj
        .and_then(|s| s.get(scope, lk.into()))
        .and_then(|v| v.number_value(scope))
        .unwrap_or_else(|| idx_f64(scope, st, ST_PERF_LAST).unwrap_or(f64::NEG_INFINITY));
    if is_main {
        let _ = crate::realm_state::with_active_realm_ref(scope, |rs| {
            last = last.max(rs.perf_last_now.get());
            ms = ms.max(last);
            rs.perf_last_now.set(ms);
        });
    } else {
        ms = ms.max(last);
    }
    let mv = v8::Number::new(scope, ms);
    if let Some(s) = slot_obj {
        let _ = s.set(scope, lk.into(), mv.into());
    } else {
        st.set_index(scope, ST_PERF_LAST, mv.into());
    }
    ms
}

use super::navigator_subs::fp_rand;

fn nav_timing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if get_prop(scope, global, "Window").is_none_or(|v| v.is_undefined()) {
        return None;
    }
    if let Some(cached) = prop_obj(scope, ps, "_navEntry") {
        return Some(cached);
    }
    let t = prop_obj(scope, this, "timing");
    let nav_start = t
        .and_then(|o| get_prop(scope, o, "navigationStart"))
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan());
    let time_origin = prop_f64(scope, this, "timeOrigin").filter(|&n| n != 0.0 && !n.is_nan());
    let nav0 = nav_start.or(time_origin)?;
    let read_rel = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> f64 {
        t.and_then(|o| get_prop(sc, o, k))
            .filter(|v| v.is_number())
            .and_then(|v| v.number_value(sc))
            .filter(|&v| v > 0.0)
            .map(|v| (v - nav0).max(0.0))
            .unwrap_or(0.0)
    };
    let load_end = t
        .and_then(|o| get_prop(scope, o, "loadEventEnd"))
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan())
        .or(nav_start)
        .unwrap_or(nav0);
    let extra = v8::Object::new(scope);
    let nav_meta = prop_obj(scope, ps, "_navMeta");
    set_prop_str(scope, extra, "initiatorType", "navigation");
    for (k, def, allow_empty) in [
        ("nextHopProtocol", "", true),
        ("type", "navigate", false),
        ("contentType", "text/html", false),
        ("deliveryType", "", true),
        ("contentEncoding", "", true),
    ] {
        let s = nav_meta
            .and_then(|m| prop_str(scope, m, k))
            .filter(|s| allow_empty || !s.is_empty())
            .unwrap_or_else(|| def.to_string());
        set_prop_str(scope, extra, k, &s);
    }
    let z = v8::Integer::new(scope, 0);
    #[rustfmt::skip]
    const NAV_NUM_KEYS: [&str; 9] = [
        "redirectCount", "unloadEventStart", "unloadEventEnd", "transferSize",
        "encodedBodySize", "decodedBodySize", "responseStatus",
        "finalResponseHeadersStart", "firstInterimResponseStart",
    ];
    for k in NAV_NUM_KEYS {
        let v = nav_meta
            .and_then(|m| get_prop(scope, m, k))
            .filter(|v| v.is_number())
            .unwrap_or_else(|| z.into());
        set_prop(scope, extra, k, v);
    }
    let resp_end_rel = read_rel(scope, "responseEnd");
    let fs_raw = read_rel(scope, "fetchStart");
    let fs = if fs_raw == 0.0 && resp_end_rel > 0.0 && nav_meta.is_none() {
        1.0
    } else {
        fs_raw
    };
    set_prop_f64(scope, extra, "fetchStart", fs);
    #[rustfmt::skip]
    const NAV_REL_KEYS: [&str; 16] = [
        "redirectStart", "redirectEnd", "domainLookupStart", "domainLookupEnd",
        "connectStart", "connectEnd", "secureConnectionStart", "requestStart",
        "responseStart", "responseEnd", "domInteractive", "domContentLoadedEventStart",
        "domContentLoadedEventEnd", "domComplete", "loadEventStart", "loadEventEnd",
    ];
    for k in NAV_REL_KEYS {
        let v = read_rel(scope, k);
        set_prop_f64(scope, extra, k, v);
    }
    if let Some(t_obj) = t {
        set_prop(scope, extra, "_liveTiming", t_obj.into());
        set_prop_f64(scope, extra, "_liveNav0", nav0);
    }
    let href = prop_str(scope, ps, "_navUrl")
        .filter(|s| !s.is_empty())
        .or_else(|| {
            prop_obj(scope, global, "location")
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();
    let e = mint_nav(scope, global, st, &href, (load_end - nav0).max(0.0), extra)?;
    set_prop(scope, ps, "_navEntry", e.into());
    Some(e)
}

pub(crate) fn elem_is_blocking_render(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let bk = v8_str(scope, "blocking");
    let explicit = call_method(scope, el, "getAttribute", &[bk.into()])
        .filter(|v| v.is_string())
        .is_some_and(|v| {
            v.to_rust_string_lossy(scope)
                .split_ascii_whitespace()
                .any(|t| t.eq_ignore_ascii_case("render"))
        });
    if explicit {
        return true;
    }
    if !prop_bool(scope, el, "_ditingParserInserted") {
        return false;
    }
    let tag = prop_str(scope, el, "tagName").unwrap_or_default();
    let is_link = tag.eq_ignore_ascii_case("LINK");
    if !(is_link || tag.eq_ignore_ascii_case("STYLE")) {
        return false;
    }
    // HTML §4.2.4 / §4.2.6: parser-inserted `<link rel="stylesheet">` in `<head>`
    // and parser-inserted `<style>` elements (including via `document.write()`)
    // are implicitly potentially render-blocking when their media matches.
    if is_link {
        let in_head = prop_obj(scope, el, "parentNode")
            .and_then(|p| prop_str(scope, p, "tagName"))
            .is_some_and(|t| t.eq_ignore_ascii_case("HEAD"));
        if !in_head {
            return false;
        }
    }
    let mk = v8_str(scope, "media");
    let media_ok = call_method(scope, el, "getAttribute", &[mk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
        .is_none_or(|m| m.is_empty() || m == "all" || m == "screen");
    if !media_ok {
        return false;
    }
    if tag.eq_ignore_ascii_case("LINK") {
        let rk = v8_str(scope, "rel");
        let rel = call_method(scope, el, "getAttribute", &[rk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        let has_ss = rel.split_ascii_whitespace().any(|t| t == "stylesheet");
        let has_alt = rel.split_ascii_whitespace().any(|t| t == "alternate");
        return has_ss && !has_alt;
    }
    true
}

/// HTML §4.12.1.1 / W3C Preload: true when a parser-discovered `<link rel="preload" as="script">`
/// URL is immediately consumed by a render-blocking parser `<script>` in the document.
pub(crate) fn script_preload_has_blocking_consumer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    abs_url: &str,
) -> bool {
    let Some(doc) = prop_obj(scope, global, "document") else {
        return false;
    };
    let sel = v8_str(scope, "script[src]");
    let Some(list) = call_method(scope, doc, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        return false;
    };
    let base = get_prop(scope, doc, "baseURI")
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let base_u = url::Url::parse(&base).ok();
    let len = crate::webidl::core::v8_util::prop_u32(scope, list, "length").unwrap_or(0);
    for i in 0..len.min(256) {
        let Some(sc) = list.get_index(scope, i).and_then(as_obj) else {
            continue;
        };
        let sk = v8_str(scope, "src");
        let Some(raw) = call_method(scope, sc, "getAttribute", &[sk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
        else {
            continue;
        };
        let resolved = url::Url::parse(raw.trim())
            .ok()
            .or_else(|| base_u.as_ref().and_then(|b| b.join(raw.trim()).ok()))
            .map(|u| u.to_string())
            .unwrap_or(raw);
        if resolved != abs_url {
            continue;
        }
        if elem_is_blocking_render(scope, sc) {
            return true;
        }
        let in_head = prop_obj(scope, sc, "parentNode")
            .and_then(|p| prop_str(scope, p, "tagName"))
            .is_some_and(|t| t.eq_ignore_ascii_case("HEAD"));
        if !in_head {
            continue;
        }
        let has_attr = |s: &mut v8::PinScope<'_, '_>, k: &str| {
            let ks = v8_str(s, k);
            call_method(s, sc, "hasAttribute", &[ks.into()]).is_some_and(|v| v.boolean_value(s))
        };
        let ty_k = v8_str(scope, "type");
        let is_module = call_method(scope, sc, "getAttribute", &[ty_k.into()])
            .filter(|v| v.is_string())
            .is_some_and(|v| {
                v.to_rust_string_lossy(scope)
                    .trim()
                    .eq_ignore_ascii_case("module")
            });
        if !has_attr(scope, "async") && !has_attr(scope, "defer") && !is_module {
            return true;
        }
    }
    false
}

pub(crate) fn bump_render_blockers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    delta: i32,
) {
    let cur = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:renderBlockers")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = (cur + delta).max(0);
    let nv = v8::Integer::new(scope, next);
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:renderBlockers", nv.into());
    if cur > 0 && next == 0 {
        let now_ms = prop_obj(scope, global, "performance")
            .and_then(|p| call_method(scope, p, "now", &[]))
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or(1.0);
        let umv = v8::Number::new(scope, now_ms);
        crate::webidl::core::v8_util::priv_set(
            scope,
            global,
            b"diting#g:renderUnblockMs",
            umv.into(),
        );
    }
}

fn paint_timings<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    if get_prop(scope, global, "Window").is_none_or(|v| v.is_undefined()) {
        return v8::Array::new(scope, 0);
    }
    if let Some(cached) = prop_arr(scope, ps, "_paintEntries") {
        return cached;
    }
    let blockers =
        crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:renderBlockers")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
    if blockers > 0 {
        return v8::Array::new(scope, 0);
    }
    let t = prop_obj(scope, this, "timing");
    let nav0 = t
        .and_then(|o| get_prop(scope, o, "navigationStart"))
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan());
    let dcl_end = t
        .and_then(|o| get_prop(scope, o, "domContentLoadedEventEnd"))
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan());
    if nav0.is_some() && dcl_end.is_none() {
        let still_loading = prop_obj(scope, global, "document")
            .and_then(|d| get_prop(scope, d, "readyState"))
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "loading");
        if still_loading {
            return v8::Array::new(scope, 0);
        }
    }
    let unblock_ms =
        crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:renderUnblockMs")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or(0.0);
    let now_ms = call_method(scope, this, "now", &[])
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    let (fp, fcp) = if unblock_ms > 0.0 || dcl_end.is_some() {
        let base = now_ms.max(unblock_ms).max(1.0);
        (base, base + 1.0)
    } else {
        let dcl = 300.0;
        let r1 = fp_rand(scope, global, 644);
        let r2 = fp_rand(scope, global, 645);
        let fp0 = (dcl * (0.55 + r1 * 0.25)).floor().max(1.0);
        let fcp0 = (dcl * (0.78 + r2 * 0.2)).floor().max(fp0 + 1.0);
        (fp0, fcp0)
    };
    let arr = v8::Array::new(scope, 2);
    if let Some(p1) = mint_paint(scope, global, st, "first-paint", fp) {
        arr.set_index(scope, 0, p1.into());
    }
    if let Some(p2) = mint_paint(scope, global, st, "first-contentful-paint", fcp) {
        arr.set_index(scope, 1, p2.into());
    }
    set_prop(scope, ps, "_paintEntries", arr.into());
    arr
}

fn rust_resources<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let Some(records) = crate::document::resource_timings(scope) else {
        return out;
    };
    if records.is_empty() {
        return out;
    }
    let to = prop_f64(scope, this, "timeOrigin")
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    for r in &records {
        let rec = super::perf_rt::build_rust_resource_rec(scope, r, to);
        if let Some(entry) = mint_resource(scope, global, st, rec) {
            out.push(entry);
        }
    }
    out
}

fn resources_all<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
) -> Vec<(f64, Local<'s, v8::Object>)> {
    if prop_obj(scope, global, "performance").is_some_and(|gp| this.strict_equals(gp.into())) {
        let _ = flush_pending_async_rt(scope);
    }
    let mut items: Vec<(f64, Local<'s, v8::Object>)> = Vec::new();
    if let Some(res) = prop_arr(scope, ps, "_resources") {
        for i in 0..res.length() {
            if let Some(e) = idx_obj(scope, res, i) {
                let t = prop_f64(scope, e, "startTime").unwrap_or(0.0);
                items.push((t, e));
            }
        }
    }
    if prop_obj(scope, global, "performance").is_some_and(|gp| this.strict_equals(gp.into())) {
        for e in rust_resources(scope, global, st, this) {
            let t = prop_f64(scope, e, "startTime").unwrap_or(0.0);
            items.push((t, e));
        }
    }
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    items
}

fn all_entries<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut items: Vec<(f64, Local<'s, v8::Object>)> = Vec::new();
    if let Some(n) = nav_timing(scope, global, st, this, ps) {
        let t = prop_f64(scope, n, "startTime").unwrap_or(0.0);
        items.push((t, n));
    }
    let paints = paint_timings(scope, global, st, this, ps);
    for i in 0..paints.length() {
        if let Some(e) = idx_obj(scope, paints, i) {
            let t = prop_f64(scope, e, "startTime").unwrap_or(0.0);
            items.push((t, e));
        }
    }
    items.extend(resources_all(scope, global, st, this, ps));
    for key in ["_marks", "_measures"] {
        if let Some(arr) = prop_arr(scope, ps, key) {
            for i in 0..arr.length() {
                if let Some(e) = idx_obj(scope, arr, i) {
                    let t = prop_f64(scope, e, "startTime").unwrap_or(0.0);
                    items.push((t, e));
                }
            }
        }
    }
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    items.into_iter().map(|(_, e)| e).collect()
}

webidl_cb!(fn cb_perf_buf_full_timer(scope, args) -> Option<()> {
    let this = as_obj(args.data())?;
    let global = scope.get_current_context().global(scope);
    let ps = perf_slot(scope, global, this)?;
    let sec = prop_arr(scope, ps, "_rtSecondary")?;
    while sec.length() > 0 {
        let cap = prop_u32(scope, ps, "_resourceCap").unwrap_or(250);
        let res_len = prop_arr(scope, ps, "_resources")
            .map(|a| a.length())
            .unwrap_or(0);
        if res_len >= cap {
            v8::tc_scope!(let tc, scope);
            if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
                let ev_name = v8_str(tc, "resourcetimingbufferfull");
                let init = v8::Object::new(tc);
                set_prop_bool(tc, init, "bubbles", false);
                if let Some(ev) = ev_ctor.new_instance(tc, &[ev_name.into(), init.into()]) {
                    let _ = call_method(tc, this, "dispatchEvent", &[ev.into()]);
                }
            }
        }
        let cap2 = prop_u32(scope, ps, "_resourceCap").unwrap_or(250);
        let Some(res) = prop_arr(scope, ps, "_resources") else {
            break;
        };
        let res_len2 = res.length();
        if res_len2 >= cap2 {
            break;
        }
        let room = cap2 - res_len2;
        let z = v8::Integer::new(scope, 0);
        let rv = v8::Integer::new(scope, room as i32);
        if let Some(moved) =
            call_method(scope, sec.into(), "splice", &[z.into(), rv.into()]).and_then(as_arr)
        {
            let mut rl = res.length();
            for i in 0..moved.length() {
                if let Some(e) = moved.get_index(scope, i) {
                    res.set_index(scope, rl, e);
                    rl += 1;
                }
            }
        } else {
            break;
        }
    }
    let rem = sec.length();
    let cap_end = prop_u32(scope, ps, "_resourceCap").unwrap_or(250);
    if rem > 0 && cap_end > 0 {
        let pk = priv_sym(scope, "diting:perf_slot");
        if let Some(st) = global
            .get_private(scope, pk)
            .and_then(|sl| read_st(scope, global, sl))
        {
            bump_dropped_count(scope, st, "resource", rem);
        }
    }
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, ps, "_rtSecondary", empty.into());
    set_prop_bool(scope, ps, "_rtFullPending", false);
});

webidl_cb!(fn cb_perf_ctor(scope, global, args) -> Option<()> {
    let st = read_st(scope, global, args.data())?;
    if !idx_bool(scope, st, ST_PERF_INIT) {
        throw_type_err(
            scope,
            "Failed to construct 'Performance': Illegal constructor",
        );
        return None;
    }
    let ps = perf_slot(scope, global, args.this())?;
    let b1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    crate::webidl::core::v8_util::priv_set(scope, args.this(), PRIV_PERF_BRAND, b1);
    let (nl, z, cap): (Local<v8::Value>, Local<v8::Value>, Local<v8::Value>) = (
        v8::null(scope).into(),
        v8::Integer::new(scope, 0).into(),
        v8::Integer::new(scope, 250).into(),
    );
    for k in ["_marks", "_measures", "_resources", "_rtSecondary"] {
        let a = v8::Array::new(scope, 0);
        set_prop(scope, ps, k, a.into());
    }
    set_prop(scope, ps, "_navEntry", nl);
    set_prop(scope, ps, "_paintEntries", nl);
    set_prop(scope, ps, "_resourceCap", cap);
    set_prop_bool(scope, ps, "_rtFullPending", false);
    set_prop(scope, ps, "_timeOrigin", z);
    let timing = v8::Object::new(scope);
    for k in ["navigationStart", "domContentLoadedEventEnd", "loadEventStart", "loadEventEnd"] {
        set_prop(scope, timing, k, z);
    }
    set_prop(scope, ps, "_timing", timing.into());
    let nav = v8::Object::new(scope);
    set_prop(scope, nav, "type", z);
    set_prop(scope, nav, "redirectCount", z);
    set_prop(scope, ps, "_navigation", nav.into());
    let mem = v8::Object::new(scope);
    for (k, v) in [("jsHeapSizeLimit", 2172649472.0), ("totalJSHeapSize", 19321856.0), ("usedJSHeapSize", 16781520.0)] {
        set_prop_f64(scope, mem, k, v);
    }
    set_prop(scope, ps, "_memory", mem.into());
});

webidl_cb!(fn cb_perf_acc(scope, global, args, mut rv) {
    let this = args.this();
    let branded = crate::webidl::core::v8_util::priv_get(scope, this, PRIV_PERF_BRAND)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        > 0;
    if !branded && !is_instance_of_global(scope, global, this.into(), "Performance") {
        throw_type_err(scope, "Illegal invocation");
        return;
    }
    let Some(ps) = perf_slot(scope, global, this) else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    if !branded && !get_prop(scope, ps, "_resources").is_some_and(|v| v.is_array()) {
        throw_type_err(scope, "Illegal invocation");
        return;
    }
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        5 => rv.set(get_prop(scope, ps, "_onRtBufFull").filter(|v| v.is_function()).unwrap_or_else(|| v8::null(scope).into())),
        6 => {
            let v = args.get(0);
            let st_v = if v.is_function() { v } else { v8::null(scope).into() };
            set_prop(scope, ps, "_onRtBufFull", st_v);
        }
        0 => rv_opt(&mut rv, get_prop(scope, ps, "_timeOrigin")),
        1 => rv_opt(&mut rv, get_prop(scope, ps, "_timing")),
        2 => rv_opt(&mut rv, get_prop(scope, ps, "_navigation")),
        3 => rv_opt(&mut rv, get_prop(scope, ps, "_memory")),
        4 => {
            if let Some(ec) = get_prop(scope, ps, "_evtCounts").filter(|v| v.boolean_value(scope)) {
                rv.set(ec);
                return;
            }
            if let (Some(ec_proto), Some(oc)) = (
                prop_obj(scope, global, "EventCounts")
                    .and_then(|c| get_prop(scope, c, "prototype")),
                prop_obj(scope, global, "Object"),
            )
                && let Some(ec) = call_method(scope, oc, "create", &[ec_proto]) {
                    set_prop(scope, ps, "_evtCounts", ec);
                    rv.set(ec);
                }
        }
        _ => {}
    }
});

webidl_cb!(fn cb_perf_method(scope, global, args, mut rv) -> Option<()> {
    let (st, op) = read_op_st(scope, global, args.data())?;
    let arity_mth = match op {
        4 => Some("getEntriesByName"),
        5 => Some("getEntriesByType"),
        8 => Some("setResourceTimingBufferSize"),
        _ => None,
    };
    if let Some(mth) = arity_mth
        && !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Performance", mth) {
            return None;
        }
    let this = args.this();
    let brand_tag = crate::webidl::core::v8_util::priv_get(scope, this, PRIV_PERF_BRAND)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if op == 0 && brand_tag == 2 {
        rv.set_double(perf_now(scope, global, st, this, None, 2));
        return Some(());
    }
    if brand_tag == 0 && !is_instance_of_global(scope, global, this.into(), "Performance") {
        throw_type_err(scope, "Illegal invocation");
        return None;
    }
    let ps = perf_slot(scope, global, this)?;
    match op {
        0 => {
            rv.set_double(perf_now(scope, global, st, this, Some(ps), brand_tag));
        }
        1 => {
            // mark(name, options)
            const PRE: &str = "Failed to execute 'mark' on 'Performance'";
            if args.length() == 0 {
                throw_type_err(
                    scope,
                    "Failed to execute 'mark' on 'Performance': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let name = crate::webidl::core::convert::dom_string(scope, args.get(0), PRE)?;
            let default_t = perf_now(scope, global, st, this, Some(ps), brand_tag);
            let (t, detail) = parse_mark_options(scope, global, &name, args.get(1), default_t, PRE)?;
            if let Some(e) = mint_mark(scope, global, st, &name, t, detail) {
                if let Some(marks) = prop_arr(scope, ps, "_marks") {
                    let len = marks.length();
                    marks.set_index(scope, len, e.into());
                    if marks.length() > 500 {
                        let _ = call_method(scope, marks.into(), "shift", &[]);
                    }
                }
                po_emit_for(scope, global, st, e, Some(this));
                rv.set(e.into());
            }
        }
        2 => {
            // measure(name, start, end)
            const PRE: &str = "Failed to execute 'measure' on 'Performance'";
            if args.length() == 0 {
                throw_type_err(
                    scope,
                    "Failed to execute 'measure' on 'Performance': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let name = crate::webidl::core::convert::dom_string(scope, args.get(0), PRE)?;
            let now_val = perf_now(scope, global, st, this, Some(ps), brand_tag);
            let (start_t, dur_t, detail_v) = parse_measure_args(
                scope,
                global,
                this,
                ps,
                args.get(1),
                args.get(2),
                now_val,
                PRE,
            )?;
            if let Some(e) = mint_measure(scope, global, st, &name, start_t, dur_t, detail_v) {
                if let Some(measures) = prop_arr(scope, ps, "_measures") {
                    let len = measures.length();
                    measures.set_index(scope, len, e.into());
                    if measures.length() > 500 {
                        let _ = call_method(scope, measures.into(), "shift", &[]);
                    }
                }
                po_emit_for(scope, global, st, e, Some(this));
                rv.set(e.into());
            }
        }
        3 => {
            // getEntries()
            let list = all_entries(scope, global, st, this, ps);
            let out = v8::Array::new(scope, list.len() as i32);
            for (i, e) in list.into_iter().enumerate() {
                out.set_index(scope, i as u32, e.into());
            }
            rv.set(out.into());
        }
        4 => {
            // getEntriesByName(name, type)
            const PRE: &str = "Failed to execute 'getEntriesByName' on 'Performance'";
            if args.length() == 0 {
                throw_type_err(
                    scope,
                    "Failed to execute 'getEntriesByName' on 'Performance': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let want_name = crate::webidl::core::convert::dom_string(scope, args.get(0), PRE)?;
            let want_type = if args.get(1).is_undefined() {
                None
            } else {
                let t = crate::webidl::core::convert::dom_string(scope, args.get(1), PRE)?;
                Some(t)
            };
            let list = all_entries(scope, global, st, this, ps);
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            for e in list {
                let en = prop_str_lossy(scope, e, "name").unwrap_or_default();
                let et = prop_str_lossy(scope, e, "entryType").unwrap_or_default();
                if en == want_name && want_type.as_deref().is_none_or(|t| t == et) {
                    out.set_index(scope, oi, e.into());
                    oi += 1;
                }
            }
            rv.set(out.into());
        }
        5 => {
            // getEntriesByType(type)
            const PRE: &str = "Failed to execute 'getEntriesByType' on 'Performance'";
            if args.length() == 0 {
                throw_type_err(
                    scope,
                    "Failed to execute 'getEntriesByType' on 'Performance': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let want = crate::webidl::core::convert::dom_string(scope, args.get(0), PRE)?;
            let out = v8::Array::new(scope, 0);
            match want.as_str() {
                "navigation" => {
                    if let Some(n) = nav_timing(scope, global, st, this, ps) {
                        out.set_index(scope, 0, n.into());
                    }
                }
                "paint" => {
                    let paints = paint_timings(scope, global, st, this, ps);
                    for i in 0..paints.length() {
                        if let Some(e) = paints.get_index(scope, i) {
                            out.set_index(scope, i, e);
                        }
                    }
                }
                "mark" => {
                    if let Some(arr) = prop_arr(scope, ps, "_marks") {
                        let sorted = sort_entries_by_start(scope, arr);
                        rv.set(sorted.into());
                        return None;
                    }
                }
                "measure" => {
                    if let Some(arr) = prop_arr(scope, ps, "_measures") {
                        let sorted = sort_entries_by_start(scope, arr);
                        rv.set(sorted.into());
                        return None;
                    }
                }
                "resource" => {
                    for (i, (_, e)) in resources_all(scope, global, st, this, ps)
                        .into_iter()
                        .enumerate()
                    {
                        out.set_index(scope, i as u32, e.into());
                    }
                }
                _ => {}
            }
            rv.set(out.into());
        }
        6 | 7 => {
            // clearMarks / clearMeasures
            let key = if op == 6 { "_marks" } else { "_measures" };
            let pre = if op == 6 {
                "Failed to execute 'clearMarks' on 'Performance'"
            } else {
                "Failed to execute 'clearMeasures' on 'Performance'"
            };
            if args.get(0).is_undefined() {
                let empty = v8::Array::new(scope, 0);
                set_prop(scope, ps, key, empty.into());
                return None;
            }
            let drop_name = crate::webidl::core::convert::dom_string(scope, args.get(0), pre)?;
            let next = v8::Array::new(scope, 0);
            let mut ni = 0u32;
            if let Some(arr) = prop_arr(scope, ps, key) {
                for i in 0..arr.length() {
                    if let Some(e) = idx_obj(scope, arr, i) {
                        let en = prop_str_lossy(scope, e, "name").unwrap_or_default();
                        if en != drop_name {
                            next.set_index(scope, ni, e.into());
                            ni += 1;
                        }
                    }
                }
            }
            set_prop(scope, ps, key, next.into());
        }
        8 => {
            // setResourceTimingBufferSize(maxSize)
            if let Some(n) = args
                .get(0)
                .number_value(scope)
                .filter(|n| n.is_finite() && *n >= 0.0)
            {
                set_prop_f64(scope, ps, "_resourceCap", n.floor());
            }
        }
        9 => {
            // clearResourceTimings()
            let empty = v8::Array::new(scope, 0);
            set_prop(scope, ps, "_resources", empty.into());
            if prop_obj(scope, global, "performance").is_some_and(|gp| this.strict_equals(gp.into()))
            {
                crate::document::clear_resource_timings(scope);
            }
        }
        10 => {
            // _recordResource(o)
            let o = as_obj(args.get(0))?;
            if !get_prop(scope, o, "name").is_some_and(|v| v.is_string()) {
                return None;
            }
            if get_prop(scope, o, "initiatorUrl").is_none_or(|v| v.is_undefined()) {
                let iu = super::perf_rt::capture_initiator_url(scope, global);
                set_prop_str(scope, o, "initiatorUrl", &iu);
            }
            let re = mint_resource(scope, global, st, o)?;
            super::perf_observer::po_emit_for(scope, global, st, re, Some(this));
            let cap = prop_u32(scope, ps, "_resourceCap").unwrap_or(250);
            let (Some(res), Some(sec)) = (
                prop_arr(scope, ps, "_resources"),
                prop_arr(scope, ps, "_rtSecondary"),
            ) else {
                return None;
            };
            if res.length() < cap && sec.length() == 0 {
                let rl = res.length();
                res.set_index(scope, rl, re.into());
                return None;
            }
            if cap == 0 {
                bump_dropped_count(scope, st, "resource", 1);
            }
            if sec.length() < cap.max(250) {
                let sl = sec.length();
                sec.set_index(scope, sl, re.into());
            }
            if !prop_bool(scope, ps, "_rtFullPending") {
                set_prop_bool(scope, ps, "_rtFullPending", true);
                if let Some(cb) =
                    make_native_fn(scope, cb_perf_buf_full_timer, "", 0, Some(this.into()))
                {
                    let z = v8::Integer::new(scope, 0);
                    let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
                }
            }
        }
        11 => {
            // _resetDerived()
            let null_v: Local<v8::Value> = v8::null(scope).into();
            set_prop(scope, ps, "_navEntry", null_v);
            set_prop(scope, ps, "_paintEntries", null_v);
        }
        _ => {}
    }
});

pub fn install_performance(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(slot) = install_perf_entries(scope, global) else {
        return;
    };
    let pk = priv_sym(scope, "diting:perf_slot");
    let _ = global.set_private(scope, pk, slot);
    let Some(st) = read_st(scope, global, slot) else {
        return;
    };

    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "Performance",
        0,
        "EventTarget",
        cb_perf_ctor,
        Some(slot),
    ) {
        for (name, op) in [
            ("timeOrigin", 0),
            ("timing", 1),
            ("navigation", 2),
            ("memory", 3),
            ("eventCounts", 4),
        ] {
            let ov = v8::Integer::new(scope, op);
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_perf_acc, &gn, 0, Some(ov.into())) {
                def_acc_on(scope, global, proto, name, gf, None);
            }
        }
        let g_ov = v8::Integer::new(scope, 5);
        let s_ov = v8::Integer::new(scope, 6);
        if let (Some(gf), Some(sf)) = (
            make_native_fn(
                scope,
                cb_perf_acc,
                "get onresourcetimingbufferfull",
                0,
                Some(g_ov.into()),
            ),
            make_native_fn(
                scope,
                cb_perf_acc,
                "set onresourcetimingbufferfull",
                1,
                Some(s_ov.into()),
            ),
        ) {
            def_acc_on(
                scope,
                global,
                proto,
                "onresourcetimingbufferfull",
                gf,
                Some(sf),
            );
        }
        for (name, len, op, attr) in [
            ("now", 0, 0, PropertyAttribute::NONE),
            ("mark", 1, 1, PropertyAttribute::NONE),
            ("measure", 1, 2, PropertyAttribute::NONE),
            ("getEntries", 0, 3, PropertyAttribute::NONE),
            ("getEntriesByName", 1, 4, PropertyAttribute::NONE),
            ("getEntriesByType", 1, 5, PropertyAttribute::NONE),
            ("clearMarks", 0, 6, PropertyAttribute::NONE),
            ("clearMeasures", 0, 7, PropertyAttribute::NONE),
            ("setResourceTimingBufferSize", 1, 8, PropertyAttribute::NONE),
            ("clearResourceTimings", 0, 9, PropertyAttribute::NONE),
            ("_recordResource", 1, 10, PropertyAttribute::DONT_ENUM),
            ("_resetDerived", 0, 11, PropertyAttribute::DONT_ENUM),
        ] {
            let os = mk_op(scope, global, slot, op);
            if let Some(f) = make_native_fn(scope, cb_perf_method, name, len, Some(os)) {
                let k = v8_str(scope, name);
                let _ = proto.define_own_property(scope, k.into(), f.into(), attr);
            }
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);

        if !prop_bool(scope, global, "performance") {
            let t = v8::Boolean::new(scope, true);
            st.set_index(scope, ST_PERF_INIT, t.into());
            let inst = as_fn(ctor).and_then(|f| f.new_instance(scope, &[]));
            let f = v8::Boolean::new(scope, false);
            st.set_index(scope, ST_PERF_INIT, f.into());
            if let Some(p) = inst {
                let b2: Local<v8::Value> = v8::Integer::new(scope, 2).into();
                crate::webidl::core::v8_util::priv_set(scope, p, PRIV_PERF_BRAND, b2);
                set_prop(scope, global, "performance", p.into());
            }
        }
    }
    // Hidden accessor on `globalThis.__documentReadyState__` so real page loads
    // (which transition loading -> interactive -> complete) update live
    // PerformanceNavigationTiming / performance.timing timestamps and run
    // parser-time `<details>` initialization without affecting standalone tests.
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_ready_state_get, "", 0, None),
        make_native_fn(scope, cb_ready_state_set, "", 1, None),
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let k: Local<v8::Name> = v8_str(scope, "__documentReadyState__").into();
        let _ = global.define_property(scope, k, &desc);
    }
    // Hidden accessor on `globalThis.__diting_cdp.popups` to augment CDP popup
    // handles with retained `Array`, `performance`, and lazy `onload` timing
    // without modifying `window.open` on non-CDP realms.
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_popups_get, "", 0, None),
        make_native_fn(scope, cb_popups_set, "", 1, None),
    ) {
        crate::webidl::core::v8_util::cdp_ns_set_accessor(scope, global, "popups", gf, sf);
    }
    super::perf_rt::install_perf_rt(scope, global);
}

fn priv_sym<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    crate::webidl::core::v8_util::priv_key_bytes(scope, name.as_bytes())
}

pub(crate) fn set_lifecycle_flag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    val: bool,
) {
    let sym = priv_sym(scope, name);
    let bv = v8::Boolean::new(scope, val);
    let _ = global.set_private(scope, sym, bv.into());
}

pub(crate) fn has_lifecycle_flag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    let sym = priv_sym(scope, name);
    global
        .get_private(scope, sym)
        .is_some_and(|v| v.boolean_value(scope))
}

pub(crate) fn create_iframe_performance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = priv_sym(scope, "diting:perf_slot");
    let slot = global.get_private(scope, pk)?;
    let st = read_st(scope, global, slot)?;
    let ctor = prop_fn(scope, global, "Performance")?;
    let tv = v8::Boolean::new(scope, true);
    st.set_index(scope, ST_PERF_INIT, tv.into());
    let inst = ctor.new_instance(scope, &[]);
    let fv = v8::Boolean::new(scope, false);
    st.set_index(scope, ST_PERF_INIT, fv.into());
    let perf = inst?;
    let clock_ms = Some(clock_ms_now())
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or_else(|| now_epoch_ms(scope, global));
    if let Some(ps) = perf_slot(scope, global, perf) {
        set_prop_f64(scope, ps, "_timeOrigin", clock_ms);
        set_prop_f64(scope, ps, "_noise", 0.0);
        super::perf_entries::init_iframe_timing_obj(scope, global, ps, clock_ms);
    }
    Some(perf)
}

pub(crate) fn set_perf_coi(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    perf: Local<'_, v8::Object>,
    coi: bool,
) {
    if prop_obj(scope, global, "performance").is_some_and(|p| p == perf) {
        let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
            st.perf_coi.set(coi);
        });
    }
    if let Some(ps) = perf_slot(scope, global, perf) {
        set_prop_bool(scope, ps, "_coi", coi);
    }
}

pub(crate) fn stamp_perf_lifecycle_timing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    perf: Local<'_, v8::Object>,
    phase: &str,
) {
    let Some(ps) = perf_slot(scope, global, perf) else {
        return;
    };
    let Some(timing) = prop_obj(scope, ps, "_timing") else {
        return;
    };
    let timing_store = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, timing);
    let nav0 = prop_f64(scope, timing_store, "navigationStart")
        .filter(|&n| n > 0.0 && n.is_finite())
        .or_else(|| prop_f64(scope, ps, "_timeOrigin").filter(|&n| n > 0.0 && n.is_finite()))
        .unwrap_or_else(|| now_epoch_ms(scope, global))
        .floor();
    let floor_ms = prop_f64(scope, timing_store, "responseEnd")
        .filter(|&n| n > 0.0 && n.is_finite())
        .unwrap_or(nav0)
        .max(nav0);
    let now = now_epoch_ms(scope, global).floor().max(floor_ms);
    match phase {
        "interactive" => {
            set_prop_f64(scope, timing_store, "domInteractive", now);
            set_prop_f64(scope, timing_store, "domContentLoadedEventStart", now);
        }
        "dcl-end" => {
            let dcl_start = prop_f64(scope, timing_store, "domContentLoadedEventStart")
                .filter(|&n| n > 0.0)
                .unwrap_or(now);
            set_prop_f64(
                scope,
                timing_store,
                "domContentLoadedEventEnd",
                now.max(dcl_start),
            );
        }
        "complete" => {
            let dcl_end = prop_f64(scope, timing_store, "domContentLoadedEventEnd")
                .filter(|&n| n > 0.0)
                .unwrap_or(now);
            let cur = now.max(dcl_end);
            set_prop_f64(scope, timing_store, "domComplete", cur);
            set_prop_f64(scope, timing_store, "loadEventStart", cur);
        }
        "load-end" => {
            let load_start = prop_f64(scope, timing_store, "loadEventStart")
                .filter(|&n| n > 0.0)
                .unwrap_or(now);
            set_prop_f64(scope, timing_store, "loadEventEnd", now.max(load_start));
        }
        _ => {}
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    set_prop(scope, ps, "_navEntry", undef);
}

pub(crate) fn take_lifecycle_flag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    let had = has_lifecycle_flag(scope, global, name);
    if had {
        set_lifecycle_flag(scope, global, name, false);
    }
    had
}

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, date_now as now_epoch_ms, idx_bool, idx_f64, idx_obj, prop_arr,
    prop_bool, prop_f64, prop_fn, prop_obj, prop_str_lossy, prop_u32, set_prop_bool, set_prop_f64,
    set_prop_str, webidl_cb,
};

pub(crate) fn stamp_page_lifecycle_timing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    phase: &str,
) {
    let Some(perf) = prop_obj(scope, global, "performance") else {
        return;
    };
    let Some(ps) = perf_slot(scope, global, perf) else {
        return;
    };
    let Some(timing) = prop_obj(scope, ps, "_timing") else {
        return;
    };
    let timing_store = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, timing);
    let nav0 = prop_f64(scope, timing_store, "navigationStart")
        .filter(|&n| n > 0.0 && n.is_finite())
        .or_else(|| prop_f64(scope, ps, "_timeOrigin").filter(|&n| n > 0.0 && n.is_finite()))
        .unwrap_or_else(|| now_epoch_ms(scope, global));
    let floor_ms = prop_f64(scope, timing_store, "responseEnd")
        .filter(|&n| n > 0.0 && n.is_finite())
        .unwrap_or(nav0)
        .max(nav0);
    let now = now_epoch_ms(scope, global).max(floor_ms);
    let z: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let nv: Local<v8::Value> = v8::Number::new(scope, now).into();
    match phase {
        "loading" => {
            let is_https = prop_obj(scope, global, "location")
                .and_then(|l| get_prop(scope, l, "protocol"))
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "https:");
            if !is_https {
                set_prop(scope, timing_store, "secureConnectionStart", z);
            }
            for k in [
                "domInteractive",
                "domContentLoadedEventStart",
                "domContentLoadedEventEnd",
                "domComplete",
                "loadEventStart",
                "loadEventEnd",
            ] {
                set_prop(scope, timing_store, k, z);
            }
        }
        "interactive" => {
            set_prop(scope, timing_store, "domInteractive", nv);
            set_prop(scope, timing_store, "domContentLoadedEventStart", nv);
            set_prop(scope, timing_store, "domContentLoadedEventEnd", z);
            set_prop(scope, timing_store, "domComplete", z);
            set_prop(scope, timing_store, "loadEventStart", z);
            set_prop(scope, timing_store, "loadEventEnd", z);
        }
        "dcl-end" => {
            let dcl_start =
                prop_f64(scope, timing_store, "domContentLoadedEventStart").unwrap_or(nav0 + 1.0);
            let end = now.max(dcl_start);
            let ev: Local<v8::Value> = v8::Number::new(scope, end).into();
            set_prop(scope, timing_store, "domContentLoadedEventEnd", ev);
            emit_paint_timings_once(scope, global, perf, ps);
        }
        "complete" => {
            let dcl_end = prop_f64(scope, timing_store, "domContentLoadedEventEnd")
                .filter(|&n| n > 0.0)
                .unwrap_or(now);
            let cur = now.max(dcl_end);
            let cv: Local<v8::Value> = v8::Number::new(scope, cur).into();
            set_prop(scope, timing_store, "domComplete", cv);
            set_prop(scope, timing_store, "loadEventStart", cv);
            set_prop(scope, timing_store, "loadEventEnd", z);
        }
        "load-end" => {
            let load_start = prop_f64(scope, timing_store, "loadEventStart")
                .filter(|&n| n > 0.0)
                .unwrap_or(now);
            let end = now.max(load_start);
            let ev: Local<v8::Value> = v8::Number::new(scope, end).into();
            set_prop(scope, timing_store, "loadEventEnd", ev);
            emit_paint_timings_once(scope, global, perf, ps);
            let pk = priv_sym(scope, "diting:perf_slot");
            if let Some(st) = global
                .get_private(scope, pk)
                .and_then(|sl| read_st(scope, global, sl))
                && let Some(nav_e) = nav_timing(scope, global, st, perf, ps)
            {
                po_emit(scope, global, st, nav_e);
            }
        }
        _ => {}
    }
}

fn emit_paint_timings_once(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    perf: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
) {
    if prop_bool(scope, ps, "_paintEmitted") {
        return;
    }
    let pk = priv_sym(scope, "diting:perf_slot");
    let Some(st) = global
        .get_private(scope, pk)
        .and_then(|sl| read_st(scope, global, sl))
    else {
        return;
    };
    let paints = paint_timings(scope, global, st, perf, ps);
    if paints.length() > 0 {
        set_prop_bool(scope, ps, "_paintEmitted", true);
        for i in 0..paints.length() {
            if let Some(pe) = idx_obj(scope, paints, i) {
                po_emit(scope, global, st, pe);
            }
        }
    }
}

webidl_cb!(fn cb_ready_state_get(scope, global, _, mut rv) {
    let sym = priv_sym(scope, "diting#readyState_val");
    if let Some(v) = global.get_private(scope, sym) {
        rv.set(v);
    } else {
        rv.set_undefined();
    }
});

webidl_cb!(fn cb_ready_state_set(scope, global, args) {
    let val = args.get(0);
    let sym = priv_sym(scope, "diting#readyState_val");
    let _ = global.set_private(scope, sym, val);
    if !val.is_string() {
        return;
    }
    let state_str = val.to_rust_string_lossy(scope);
    match state_str.as_str() {
        "loading" => {
            stamp_page_lifecycle_timing(scope, global, "loading");
        }
        "interactive" => {
            stamp_page_lifecycle_timing(scope, global, "interactive");
            set_lifecycle_flag(scope, global, "_pendingDclLifecycle", true);
            crate::webidl::dom::dom_shims_events::run_details_parser_init(scope, global);
            crate::webidl::html::html_dialog::run_dialog_and_autofocus_init(scope, global);
        }
        "complete" => {
            stamp_page_lifecycle_timing(scope, global, "complete");
            set_lifecycle_flag(scope, global, "_pendingPageLoadLifecycle", true);
        }
        _ => {}
    }
});

pub use super::perf_rt::flush_pending_async_rt;

webidl_cb!(fn cb_popups_get(scope, global, _, mut rv) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        rv.set_undefined();
        return;
    }
    let sym = priv_sym(scope, "diting#popups_val");
    if let Some(v) = global.get_private(scope, sym) {
        rv.set(v);
    } else {
        rv.set_undefined();
    }
});

webidl_cb!(fn cb_popups_set(scope, global, args) {
    if !diting_runtime::vm::is_cdp_bridge_privileged() {
        return;
    }
    let val = args.get(0);
    let sym = priv_sym(scope, "diting#popups_val");
    let _ = global.set_private(scope, sym, val);
    if val.is_object()
        && let Some(resolver) = v8::PromiseResolver::new(scope) {
            let _ = resolver.resolve(scope, v8::undefined(scope).into());
            if let Some(cb) = make_native_fn(scope, cb_popups_wrap_open, "", 0, None) {
                let _ = resolver.get_promise(scope).then(scope, cb);
            }
        }
});

webidl_cb!(fn cb_popups_wrap_open(scope) {
    super::perf_popup::wrap_window_open_for_popups(scope);
});
