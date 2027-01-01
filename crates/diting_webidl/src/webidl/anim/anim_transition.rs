//! Native CSS transition lifecycle watcher (`animation_lifecycle.js` part 2).
//!
//! Tracks `opacity`/`color`/`background-color`/`transform` computed-style diffs across
//! mutation batches, notifies Rust via `_dom("add_css_transition", ...)`, and dispatches
//! `transitionrun`/`transitionstart`/`transitionend`/`transitioncancel`.

use super::anim_lifecycle::{
    PRIV_TRANS_LAST, ST_ANIM_CHECK_QUEUED, ST_ANIM_CSS_HAS_SHEET, ST_ANIM_CSS_POSSIBLE,
    ST_ANIM_CSS_PROBE_EPOCH, ST_ANIM_CSS_SHEET_EPOCH, ST_ANIM_CSS_TRANSITION, ST_ANIM_CSSOM_GEN,
    ST_ANIM_SEL, ST_ANIM_SEL_ADOPTED_SIG, ST_ANIM_SEL_CSSOM_GEN, ST_ANIM_SEL_EPOCH,
    ST_ANIM_SEL_SHEET_EPOCH, ST_ANIM_SEL_SIG, ST_MICROTASK_DRAIN_FN, ST_TRANS_PENDING,
    ST_TRANS_SEL, ST_TRANS_TRACKED, anim_node_in_subtree, date_now, mutation_epoch,
    node_in_document, read_state, st_bool, st_f64, st_i32, st_map, st_set, st_set_bool, st_set_f64,
    st_set_i32,
};
use crate::layout_host::{IframeVpLookup, with_layout_host, with_layout_host_ref};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_f64, idx_map, idx_obj, idx_str_lossy, istr, priv_get_obj,
    priv_set, prop_arr, prop_bool, prop_fn, prop_i32, prop_map, prop_obj, prop_str_lossy, prop_u32,
    set_prop_f64, set_prop_str, webidl_cb,
};
use crate::webidl::cssom::font_presence::is_iframe_doc_fast;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::Local;

const TRANS_WATCHED: [&str; 10] = [
    "opacity",
    "color",
    "background-color",
    "transform",
    "left",
    "top",
    "right",
    "bottom",
    "width",
    "height",
];

const TRANS_DEFAULTS: [&[u8]; 10] = [
    b"1",
    b"rgb(0, 0, 0)",
    b"rgba(0, 0, 0, 0)",
    b"none",
    b"auto",
    b"auto",
    b"auto",
    b"auto",
    b"auto",
    b"auto",
];

pub(crate) use super::anim_trans_snap::{
    clear_trans_inserted_for_el, ensure_before_change_snapshot_for_mutation,
    is_transition_watched_prop, mark_trans_snap_bit_for_el, may_need_mutation_trans_snap_iso,
    may_need_mutation_trans_snap_realm, may_need_mutation_trans_snap_scope,
};

thread_local! {
    static IN_TRANS_STYLE_PROBE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[inline]
pub(super) fn is_in_trans_style_probe() -> bool {
    IN_TRANS_STYLE_PROBE.with(|c| c.get())
}

struct TransProbeGuard;
impl Drop for TransProbeGuard {
    fn drop(&mut self) {
        IN_TRANS_STYLE_PROBE.with(|c| c.set(false));
    }
}

#[inline]
fn trans_str_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: &str,
    default_bytes: &'static [u8],
) -> Local<'s, v8::Value> {
    if val.is_empty() {
        return istr(scope, default_bytes).into();
    }
    match val {
        "auto" => istr(scope, b"auto").into(),
        "none" => istr(scope, b"none").into(),
        "1" => istr(scope, b"1").into(),
        "0" => istr(scope, b"0").into(),
        "0px" => istr(scope, b"0px").into(),
        "rgb(0, 0, 0)" => istr(scope, b"rgb(0, 0, 0)").into(),
        "rgba(0, 0, 0, 0)" => istr(scope, b"rgba(0, 0, 0, 0)").into(),
        "rgb(255, 255, 255)" => istr(scope, b"rgb(255, 255, 255)").into(),
        _ => v8_str(scope, val).into(),
    }
}

#[inline]
fn build_trans_snap_array<'s, S: AsRef<str>>(
    scope: &mut v8::PinScope<'s, '_>,
    vals: &[S; 10],
) -> Local<'s, v8::Array> {
    let elems: [Local<'s, v8::Value>; 10] =
        std::array::from_fn(|i| trans_str_val(scope, vals[i].as_ref(), TRANS_DEFAULTS[i]));
    v8::Array::new_with_elements(scope, &elems)
}

enum TransElTarget {
    Fast {
        nid: i32,
        ivp: Option<(f32, f32, bool)>,
    },
    Fallback,
}

fn resolve_trans_el_target(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<TransElTarget> {
    let nid_and_brand = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, el));
    let Some((nid, brand)) = nid_and_brand else {
        return (prop_i32(scope, el, "nodeType") == Some(1)
            && node_in_document(scope, global, el.into()))
        .then_some(TransElTarget::Fallback);
    };
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
        return None;
    }
    if nid < 0 {
        return node_in_document(scope, global, el.into()).then_some(TransElTarget::Fallback);
    }
    match with_layout_host_ref(scope, |h| h.cached_iframe_viewport(nid)).flatten() {
        Some(IframeVpLookup::MainDoc) => Some(TransElTarget::Fast { nid, ivp: None }),
        Some(IframeVpLookup::CachedIframe {
            w, h, no_scroll, ..
        }) => Some(TransElTarget::Fast {
            nid,
            ivp: Some((w, h, no_scroll)),
        }),
        Some(IframeVpLookup::UncachedSubtree { root_nid }) => {
            if crate::dom_wrapper::fast_ptrs_from_iso(scope)
                .is_some_and(|fp| fp.foreign_doc_state.get() == 0)
            {
                return None;
            }
            if !node_in_document(scope, global, el.into()) {
                return None;
            }
            if !is_iframe_doc_fast(scope, global, el) {
                return Some(TransElTarget::Fallback);
            }
            let Some(ivp) =
                call_global(scope, global, "_ditingIframeViewport", &[el.into()]).and_then(as_obj)
            else {
                return Some(TransElTarget::Fallback);
            };
            let iw = get_prop(scope, ivp, "w")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(300.0) as f32;
            let ih = get_prop(scope, ivp, "h")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(150.0) as f32;
            let no_scroll = prop_bool(scope, ivp, "noScroll");
            let host_is_main_connected = get_prop(scope, el, "ownerDocument")
                .and_then(as_obj)
                .and_then(|d| get_prop(scope, d, "_iframeEl"))
                .and_then(as_obj)
                .and_then(|fe| crate::dom_wrapper::dom_node_nid(scope, fe))
                .and_then(|fnid| crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(fnid)))
                == Some(true);
            if host_is_main_connected {
                let _ = with_layout_host_ref(scope, |h| {
                    h.store_iframe_viewport(root_nid, iw, ih, no_scroll);
                });
            }
            Some(TransElTarget::Fast {
                nid,
                ivp: Some((iw, ih, no_scroll)),
            })
        }
        None => node_in_document(scope, global, el.into()).then_some(TransElTarget::Fallback),
    }
}

/// Establish before-change snapshot for `el` when inline `transition` is
/// authored before a property mutation (so `el.style.transition = ...;
/// el.style.transform = ...;` starts a transition without requiring a prior
/// `getComputedStyle(el)` flush).
pub(crate) fn ensure_before_change_snapshot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    require_duration: bool,
) {
    if IN_TRANS_STYLE_PROBE.with(|c| c.get()) {
        return;
    }
    clear_trans_inserted_for_el(scope, el);
    if priv_get_obj(scope, el, PRIV_TRANS_LAST).is_some() {
        mark_trans_snap_bit_for_el(scope, el, true);
        return;
    }
    let Some(TransElTarget::Fast { nid, ivp }) = resolve_trans_el_target(scope, global, el) else {
        return;
    };
    let Some(vals) = with_layout_host_ref(scope, |h| {
        h.computed_style_transition_snap(nid, ivp, true, require_duration)
            .and_then(|s| s.values)
    })
    .flatten() else {
        return;
    };
    let snap_arr = build_trans_snap_array(scope, &vals);
    priv_set(scope, el, PRIV_TRANS_LAST, snap_arr.into());
    mark_trans_snap_bit_for_el(scope, el, true);
}

/// Called from `getComputedStyle(el)` to establish before-change style on a
/// forced style flush (so `getComputedStyle(el).opacity; el.style.transition = ...;
/// el.style.opacity = 0; getComputedStyle(el).opacity;` starts transitions).
pub(crate) fn on_computed_style_flush(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cs: Local<'_, v8::Object>,
) {
    if IN_TRANS_STYLE_PROBE.with(|c| c.get()) {
        return;
    }
    clear_trans_inserted_for_el(scope, el);
    if !has_any_anim_or_transition_source(scope, global) {
        return;
    }
    let Some(target) = resolve_trans_el_target(scope, global, el) else {
        return;
    };
    IN_TRANS_STYLE_PROBE.with(|c| c.set(true));
    let _guard = TransProbeGuard;
    let need_snap = priv_get_obj(scope, el, PRIV_TRANS_LAST).is_none();
    if let TransElTarget::Fast { nid, ivp } = target
        && let Some(snap) = with_layout_host_ref(scope, |h| {
            h.computed_style_transition_snap(nid, ivp, need_snap, false)
        })
        .flatten()
    {
        if need_snap {
            if let Some(vals) = snap.values {
                let snap_arr = build_trans_snap_array(scope, &vals);
                priv_set(scope, el, PRIV_TRANS_LAST, snap_arr.into());
                mark_trans_snap_bit_for_el(scope, el, true);
            }
            return;
        }
        if snap.has_positive_duration {
            let _ = call_global(scope, global, "_scheduleTransitionCheck", &[el.into()]);
        }
        return;
    }
    // Fallback for iframe / detached / hostless realms: read through `cs`
    // while suppressing custom-property transition flush/seeding so internal
    // probes never trigger `sync_live_custom_anim_overrides`.
    let was_flush = super::anim_interp::is_in_flush(scope, global);
    super::anim_interp::set_in_flush(scope, global, true);
    if need_snap {
        let vals: [String; 10] = std::array::from_fn(|i| {
            let pv = v8_str(scope, TRANS_WATCHED[i]);
            call_method(scope, cs, "getPropertyValue", &[pv.into()])
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        });
        let snap_arr = build_trans_snap_array(scope, &vals);
        priv_set(scope, el, PRIV_TRANS_LAST, snap_arr.into());
        mark_trans_snap_bit_for_el(scope, el, true);
        super::anim_interp::set_in_flush(scope, global, was_flush);
        return;
    }
    let dk = v8_str(scope, "transition-duration");
    let dur = call_method(scope, cs, "getPropertyValue", &[dk.into()])
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    super::anim_interp::set_in_flush(scope, global, was_flush);
    if !dur.is_empty() && dur != "0s" && dur.split(',').any(|d| css_seconds(d) > 0.0) {
        let _ = call_global(scope, global, "_scheduleTransitionCheck", &[el.into()]);
    }
}

crate::webidl::core::v8_util::ext_refs!(=>
    cb_cancel_transitions, cb_schedule_transition, cb_trans_start_timer, cb_trans_end_timer,
);

fn dispatch_transition_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
    prop: &str,
    elapsed: f64,
) {
    v8::tc_scope!(let tc, scope);
    let Some(ctor) = prop_fn(tc, global, "TransitionEvent") else {
        return;
    };
    let init = v8::Object::new(tc);
    let t = v8::Boolean::new(tc, true);
    set_prop(tc, init, "bubbles", t.into());
    set_prop(tc, init, "composed", t.into());
    set_prop_str(tc, init, "propertyName", prop);
    set_prop_f64(tc, init, "elapsedTime", elapsed);
    set_prop_str(tc, init, "pseudoElement", "");
    let tv = v8_str(tc, ev_type);
    if let Some(ev) = ctor.new_instance(tc, &[tv.into(), init.into()]) {
        if let Some(st) = crate::native::event::state_of(tc, ev) {
            st.set_index(tc, crate::native::event::S_TRUSTED, t.into());
        }
        let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
    }
}

fn trans_elapsed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    t: Local<'_, v8::Object>,
) -> f64 {
    let Some(sw) = get_prop(scope, t, "startWall").filter(|v| !v.is_null_or_undefined()) else {
        return 0.0;
    };
    let start_wall = sw.number_value(scope).unwrap_or(0.0);
    ((date_now(scope, global) - start_wall) / 1000.0).max(0.0)
}

fn clear_trans_timers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    t: Local<'_, v8::Object>,
) {
    for k in ["run", "start", "end"] {
        if let Some(tid) = get_prop(scope, t, k).filter(|v| !v.is_null_or_undefined()) {
            let _ = call_global(scope, global, "clearTimeout", &[tid]);
        }
    }
    if let Some(ao) = get_prop(scope, t, "animObj").and_then(as_obj) {
        super::anim_trans_flush::remove_native_css_transition(scope, ao);
        let nv: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, t, "animObj", nv);
    }
}

fn fire_trans_start(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    tr: Local<'_, v8::Object>,
    t: Local<'_, v8::Object>,
    prop: &str,
) {
    let Some(timers) = prop_map(scope, tr, "timers") else {
        return;
    };
    let Some(tracked) = st_map(scope, state, ST_TRANS_TRACKED) else {
        return;
    };
    let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, el) else {
        return;
    };
    if !tracked
        .get(scope, nid)
        .is_some_and(|v| v.strict_equals(tr.into()))
    {
        return;
    }
    let pk = v8_str(scope, prop);
    if !timers
        .get(scope, pk.into())
        .is_some_and(|v| v.strict_equals(t.into()))
    {
        return;
    }
    let now = date_now(scope, global);
    set_prop_f64(scope, t, "startWall", now);
    dispatch_transition_event(scope, global, el, "transitionstart", prop, 0.0);
}

webidl_cb!(fn cb_trans_start_timer(scope, args) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let global = scope.get_current_context().global(scope);
    let (Some(state), Some(el), Some(tr), Some(t)) = (
        idx_arr(scope, cfg, 0),
        idx_obj(scope, cfg, 1),
        idx_obj(scope, cfg, 2),
        idx_obj(scope, cfg, 4),
    ) else {
        return None;
    };
    let prop = idx_str_lossy(scope, cfg, 5).unwrap_or_default();
    fire_trans_start(scope, global, state, el, tr, t, &prop);
});

webidl_cb!(fn cb_trans_end_timer(scope, args) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let global = scope.get_current_context().global(scope);
    let (Some(state), Some(el), Some(tr), Some(timers), Some(t)) = (
        idx_arr(scope, cfg, 0),
        idx_obj(scope, cfg, 1),
        idx_obj(scope, cfg, 2),
        idx_map(scope, cfg, 3),
        idx_obj(scope, cfg, 4),
    ) else {
        return None;
    };
    let prop = idx_str_lossy(scope, cfg, 5).unwrap_or_default();
    let duration = idx_f64(scope, cfg, 6).unwrap_or(0.0);
    let tracked = st_map(scope, state, ST_TRANS_TRACKED)?;
    let nid = crate::dom_wrapper::dom_node_nid_opt(scope, el)?;
    if !tracked
        .get(scope, nid)
        .is_some_and(|v| v.strict_equals(tr.into()))
    {
        return None;
    }
    let pk = v8_str(scope, &prop);
    if !timers
        .get(scope, pk.into())
        .is_some_and(|v| v.strict_equals(t.into()))
    {
        return None;
    }
    let _ = timers.delete(scope, pk.into());
    if timers.size() == 0 {
        let _ = tracked.delete(scope, nid);
    }
    let (_, trans_n) = super::anim_lifecycle::sync_active_css_anim_count(scope, state);
    if trans_n == 0 {
        crate::document::set_has_css_transitions(scope, false);
    }
    if let Some(ao) = get_prop(scope, t, "animObj").and_then(as_obj) {
        super::anim_trans_flush::remove_native_css_transition(scope, ao);
        let nv: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, t, "animObj", nv);
    }
    if !node_in_document(scope, global, el.into()) {
        return None;
    }
    dispatch_transition_event(scope, global, el, "transitionend", &prop, duration);
    crate::webidl::dom::domcore_elem_scroll::cross_frame::clamp_tracked_scrollers_on_frame(
        scope, global,
    );
});

fn arm_transition_events(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    prop: &str,
    duration: f64,
    delay: f64,
) {
    let Some(tracked) = st_map(scope, state, ST_TRANS_TRACKED) else {
        return;
    };
    let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, el) else {
        return;
    };
    let (tr, timers) = if let Some(existing) = tracked.get(scope, nid).and_then(as_obj) {
        let tm = prop_map(scope, existing, "timers").unwrap_or_else(|| v8::Map::new(scope));
        (existing, tm)
    } else {
        let obj = v8::Object::new(scope);
        let tm = v8::Map::new(scope);
        set_prop(scope, obj, "el", el.into());
        set_prop(scope, obj, "timers", tm.into());
        let _ = tracked.set(scope, nid, obj.into());
        (obj, tm)
    };
    let pk = v8_str(scope, prop);
    if let Some(old) = timers.get(scope, pk.into()).and_then(as_obj) {
        clear_trans_timers(scope, global, old);
        let elapsed = trans_elapsed(scope, global, old);
        dispatch_transition_event(scope, global, el, "transitioncancel", prop, elapsed);
    }
    let t = v8::Object::new(scope);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, t, "run", null_v);
    set_prop(scope, t, "start", null_v);
    set_prop(scope, t, "end", null_v);
    set_prop(scope, t, "startWall", null_v);
    if let Some(ao) = super::anim_trans_flush::register_native_css_transition(
        scope, global, el, prop, duration, delay,
    ) {
        set_prop(scope, t, "animObj", ao.into());
    }
    let _ = timers.set(scope, pk.into(), t.into());
    let _ = super::anim_lifecycle::sync_active_css_anim_count(scope, state);
    dispatch_transition_event(scope, global, el, "transitionrun", prop, 0.0);
    if delay > 0.0 {
        let cfg = v8::Array::new(scope, 6);
        cfg.set_index(scope, 0, state.into());
        cfg.set_index(scope, 1, el.into());
        cfg.set_index(scope, 2, tr.into());
        cfg.set_index(scope, 3, timers.into());
        cfg.set_index(scope, 4, t.into());
        cfg.set_index(scope, 5, pk.into());
        if let Some(cb) = make_native_fn(scope, cb_trans_start_timer, "", 0, Some(cfg.into())) {
            let dv = v8::Number::new(scope, delay * 1000.0);
            if let Some(tid) = call_global(scope, global, "setTimeout", &[cb.into(), dv.into()]) {
                set_prop(scope, t, "start", tid);
            }
        }
    } else {
        fire_trans_start(scope, global, state, el, tr, t, prop);
    }
    let ecfg = v8::Array::new(scope, 7);
    ecfg.set_index(scope, 0, state.into());
    ecfg.set_index(scope, 1, el.into());
    ecfg.set_index(scope, 2, tr.into());
    ecfg.set_index(scope, 3, timers.into());
    ecfg.set_index(scope, 4, t.into());
    ecfg.set_index(scope, 5, pk.into());
    let durv = v8::Number::new(scope, duration);
    ecfg.set_index(scope, 6, durv.into());
    if let Some(cb) = make_native_fn(scope, cb_trans_end_timer, "", 0, Some(ecfg.into())) {
        let tot = v8::Number::new(scope, (delay + duration) * 1000.0);
        if let Some(tid) = call_global(scope, global, "setTimeout", &[cb.into(), tot.into()]) {
            set_prop(scope, t, "end", tid);
        }
    }
}

pub(crate) fn transition_check_one(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
) {
    if prop_i32(scope, el, "nodeType") != Some(1) {
        return;
    }
    let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, el) else {
        return;
    };
    if !node_in_document(scope, global, el.into()) {
        return;
    }
    let Some(ttracked) = st_map(scope, state, ST_TRANS_TRACKED) else {
        return;
    };
    let prev_opt = priv_get_obj(scope, el, PRIV_TRANS_LAST);
    let has_last = prev_opt.is_some();
    let has_tracked = ttracked.has(scope, nid).unwrap_or(false);
    if !has_last && !has_tracked && anim_cannot_animate(scope, global, state, el, true) {
        return;
    }
    // When an element already has an active transition, temporarily suspend
    // live transition sampling while reading the CSS Transitions §3
    // after-change style so an in-flight transition cannot mask a new author
    // property write on the same element.
    if has_tracked {
        super::anim_lifecycle::set_live_css_time_and_bump(scope, global, None);
    }
    let snap = {
        IN_TRANS_STYLE_PROBE.with(|c| c.set(true));
        let _guard = TransProbeGuard;
        v8::tc_scope!(let tc, scope);
        call_global(tc, global, "getComputedStyle", &[el.into()]).and_then(as_obj)
    };
    let Some(snap) = snap else {
        if has_tracked {
            super::anim_lifecycle::sync_live_css_animations_on_frame(scope, global);
        }
        return;
    };
    let read_prop = |s: &mut v8::PinScope<'_, '_>, prop: &str| -> String {
        let pv = v8_str(s, prop);
        call_method(s, snap, "getPropertyValue", &[pv.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(s))
            .unwrap_or_default()
    };
    if read_prop(scope, "display").trim() == "none" {
        if has_tracked {
            cancel_transitions_in_subtree(scope, global, state, el, None, true);
            super::anim_lifecycle::sync_live_css_animations_on_frame(scope, global);
        }
        let u: Local<v8::Value> = v8::undefined(scope).into();
        priv_set(scope, el, PRIV_TRANS_LAST, u);
        mark_trans_snap_bit_for_el(scope, el, false);
        return;
    }
    let mut now_vals: [String; 10] = Default::default();
    for (idx, &p) in TRANS_WATCHED.iter().enumerate() {
        now_vals[idx] = read_prop(scope, p);
    }
    let now_arr = build_trans_snap_array(scope, &now_vals);
    let restore_live = has_tracked;
    if let Some(prev) = prev_opt {
        let prev_arr = as_arr(prev);
        let dur_raw = read_prop(scope, "transition-duration");
        let durations: Vec<f64> = dur_raw.split(',').map(css_seconds).collect();
        let dur_max = durations.iter().copied().fold(0.0_f64, f64::max);
        if dur_max > 0.0 {
            let prop_raw = read_prop(scope, "transition-property");
            let prop_src = if prop_raw.is_empty() {
                "all"
            } else {
                &prop_raw
            };
            let props: Vec<String> = split_top_commas(prop_src)
                .into_iter()
                .map(|s| s.to_string())
                .collect();
            let del_raw = read_prop(scope, "transition-delay");
            let delays: Vec<f64> = split_top_commas(&del_raw)
                .into_iter()
                .map(css_seconds)
                .collect();
            let ease_raw = read_prop(scope, "transition-timing-function");
            let ease_src = if ease_raw.is_empty() {
                "ease"
            } else {
                &ease_raw
            };
            let easings: Vec<String> = split_top_commas(ease_src)
                .into_iter()
                .map(|s| s.to_string())
                .collect();
            let nid_i = nid.int32_value(scope).unwrap_or(-1);
            for (idx, &p) in TRANS_WATCHED.iter().enumerate() {
                let prev_v = if let Some(arr) = prev_arr {
                    idx_str_lossy(scope, arr, idx as u32).unwrap_or_default()
                } else {
                    prop_str_lossy(scope, prev, p).unwrap_or_default()
                };
                if now_vals[idx] == prev_v {
                    continue;
                }
                let k = props.iter().position(|x| x == p).or_else(|| {
                    // Only include the 6 box-length properties (`idx >= 4`) when
                    // explicitly listed in `transition-property`, so `transition: all`
                    // does not start spurious layout-box transitions.
                    if idx < 4 {
                        props.iter().position(|x| x == "all")
                    } else {
                        None
                    }
                });
                let Some(k) = k else {
                    continue;
                };
                let duration = durations
                    .get(k % durations.len().max(1))
                    .copied()
                    .unwrap_or(0.0);
                let delay = delays.get(k % delays.len().max(1)).copied().unwrap_or(0.0);
                if duration <= 0.0 && delay <= 0.0 {
                    continue;
                }
                let easing = easings
                    .get(k % easings.len().max(1))
                    .filter(|s| !s.is_empty())
                    .map(|s| s.as_str())
                    .unwrap_or("ease");
                let _ = crate::layout_host::with_layout_host_ref(scope, |h| {
                    h.add_css_transition(
                        nid_i,
                        p,
                        &prev_v,
                        &now_vals[idx],
                        duration * 1000.0,
                        delay * 1000.0,
                        easing,
                    );
                });
                arm_transition_events(scope, global, state, el, p, duration, delay);
                super::anim_lifecycle::sync_live_css_animations_on_frame(scope, global);
                crate::webidl::core::runtime_shims::ensure_raf_scheduled(scope, global);
            }
        }
    }
    priv_set(scope, el, PRIV_TRANS_LAST, now_arr.into());
    mark_trans_snap_bit_for_el(scope, el, true);
    if restore_live {
        super::anim_lifecycle::sync_live_css_animations_on_frame(scope, global);
    }
}

pub(crate) fn cancel_transitions_in_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    root: Local<'_, v8::Object>,
    scan_set: Option<Local<'_, v8::Object>>,
    is_elem_known: bool,
) {
    let Some(tracked) = st_map(scope, state, ST_TRANS_TRACKED) else {
        return;
    };
    if tracked.size() == 0 {
        return;
    }
    if !is_elem_known
        && !crate::webidl::dom::domcore_node::is_element_proto_fast(scope, global, root)
        && prop_i32(scope, root, "nodeType") != Some(1)
    {
        return;
    }
    let flat = tracked.as_array(scope);
    let len = flat.length();
    let mut i = 0u32;
    while i + 1 < len {
        let nid = flat.get_index(scope, i);
        let tr_v = flat.get_index(scope, i + 1);
        i += 2;
        let (Some(nid), Some(tr)) = (nid, tr_v.and_then(as_obj)) else {
            continue;
        };
        let Some(el) = prop_obj(scope, tr, "el") else {
            continue;
        };
        let hit = if let Some(ss) = scan_set {
            call_method(scope, ss, "has", &[nid])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
        } else {
            anim_node_in_subtree(scope, el.into(), root.into())
        };
        if !hit {
            continue;
        }
        if let Some(timers) = prop_map(scope, tr, "timers") {
            let tflat = timers.as_array(scope);
            let tlen = tflat.length();
            let mut j = 0u32;
            while j + 1 < tlen {
                let prop = idx_str_lossy(scope, tflat, j).unwrap_or_default();
                let tv = idx_obj(scope, tflat, j + 1);
                j += 2;
                if let Some(t) = tv {
                    clear_trans_timers(scope, global, t);
                    let elapsed = trans_elapsed(scope, global, t);
                    dispatch_transition_event(
                        scope,
                        global,
                        el,
                        "transitioncancel",
                        &prop,
                        elapsed,
                    );
                }
            }
        }
        let _ = tracked.delete(scope, nid);
    }
    let (_, trans_n) = super::anim_lifecycle::sync_active_css_anim_count(scope, state);
    if trans_n == 0 {
        crate::document::set_has_css_transitions(scope, false);
    }
}

webidl_cb!(pub(crate) fn cb_cancel_transitions(scope, args) -> Option<()> {
    let root = as_obj(args.get(0))?;
    let scan_set = as_obj(args.get(1));
    let global = scope.get_current_context().global(scope);
    let state = read_state(scope, global, args.data())?;
    cancel_transitions_in_subtree(scope, global, state, root, scan_set, false);
});

webidl_cb!(pub(crate) fn cb_schedule_transition(scope, args) -> Option<()> {
    let el = as_obj(args.get(0))?;
    if prop_i32(scope, el, "nodeType") != Some(1) {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let state = read_state(scope, global, args.data())?;
    if let Some(tp) = st_set(scope, state, ST_TRANS_PENDING) {
        let _ = tp.add(scope, el.into());
    }
    if !st_bool(scope, state, ST_ANIM_CHECK_QUEUED) {
        st_set_bool(scope, state, ST_ANIM_CHECK_QUEUED, true);
        if let (Some(p_ctor), Some(mfn)) = (
            prop_obj(scope, global, "Promise"),
            state.get_index(scope, ST_MICROTASK_DRAIN_FN),
        ) && let Some(p) = call_method(scope, p_ctor, "resolve", &[]).and_then(as_obj)
        {
            let _ = call_method(scope, p, "then", &[mfn]);
        }
    }
});

fn split_top_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ',' if depth == 0 => {
                out.push(s[start..i].trim());
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(s[start..].trim());
    out
}

pub(crate) use crate::webidl::core::v8_util::parse_js_float_prefix as js_parse_float;

pub(crate) fn css_seconds(raw: &str) -> f64 {
    let s = raw.trim();
    let n = js_parse_float(s);
    if n.is_nan() {
        return 0.0;
    }
    if s.ends_with("ms") { n / 1000.0 } else { n }
}

pub(crate) fn contains_ascii_ci(hay: &str, needle: &str) -> bool {
    let hb = hay.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return true;
    }
    if hb.len() < nb.len() {
        return false;
    }
    hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb))
}

fn has_pseudo_element_selector(t: &str) -> bool {
    if t.contains("::") {
        return true;
    }
    let bytes = t.as_bytes();
    let pseudos: [&[u8]; 7] = [
        b"before",
        b"after",
        b"first-line",
        b"first-letter",
        b"marker",
        b"placeholder",
        b"selection",
    ];
    for i in 0..bytes.len() {
        if bytes[i] != b':' {
            continue;
        }
        let rest = &bytes[i + 1..];
        for p in pseudos {
            if rest.len() >= p.len() && rest[..p.len()].eq_ignore_ascii_case(p) {
                let next_is_word = rest
                    .get(p.len())
                    .is_some_and(|&c| c.is_ascii_alphanumeric() || c == b'_');
                if !next_is_word {
                    return true;
                }
            }
        }
    }
    false
}

/// Fast lookup for `doc.adoptedStyleSheets`:
/// - Zero-TLS, zero-`LookupIterator` fast skip for real main/iframe documents when
///   neither `WebidlRealmState::has_adopted_sheets` nor `DomTree::has_doc_adopted_sheets`
///   records any adopted sheets for `doc`.
/// - Reads `doc._adoptedStyleSheets` directly when present (zero getter/Proxy overhead).
/// - When absent and `adoptedStyleSheets` is not an own property on `doc`, no sheets have
///   ever been adopted on this `Document`, so returns `None` without allocating `_adoptedProxy`.
/// - Falls back to own `doc.adoptedStyleSheets` (e.g., standalone mock documents).
fn adopted_sheets_obj_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let realm_has_adopted =
        crate::dom_wrapper::with_fast_realm(scope, |st| st.has_adopted_sheets.get());
    if realm_has_adopted == Some(false) {
        let doc_root_opt = if crate::dom_wrapper::cached_main_doc_fast(scope)
            .is_some_and(|md| doc.strict_equals(md.into()))
        {
            crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.0.document())
        } else {
            crate::dom_wrapper::iframe_fast_doc_root_nid(scope, doc)
                .filter(|&n| n >= 0)
                .map(|n| diting_dom::NodeId::new(n as u32))
        };
        if let Some(doc_root) = doc_root_opt
            && crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                !h.0.has_doc_adopted_sheets(doc_root)
            }) == Some(true)
        {
            return None;
        }
    }
    if let Some(arr) = prop_arr(scope, doc, "_adoptedStyleSheets") {
        return Some(arr.into());
    }
    let ak = v8_str(scope, "adoptedStyleSheets");
    if doc.has_own_property(scope, ak.into()).unwrap_or(false) {
        return doc.get(scope, ak.into()).and_then(as_obj);
    }
    None
}

fn adopted_sheets_len_fast(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) -> u32 {
    let Some(adopted) = adopted_sheets_obj_fast(scope, doc) else {
        return 0;
    };
    if let Some(arr) = as_arr(adopted) {
        return arr.length();
    }
    prop_u32(scope, adopted, "length").unwrap_or(0)
}

/// Fast O(1) gate for connected `className` / `setAttribute` animation and
/// transition scheduling: returns `false` (skipping both `call_global` hops)
/// when the document has zero `<style>`/`<link>` stylesheets, zero inline
/// `style` attributes, zero shadow roots, zero external/adopted stylesheets,
/// and zero active CSS transitions.
#[inline]
pub(crate) fn has_any_anim_or_transition_source(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    if crate::document::has_css_anim_or_transition(scope) {
        return true;
    }
    if crate::realm_state::with_active_realm_ref(scope, |st| {
        !st.has_adopted_sheets.get()
            && st
                .dom_tree
                .borrow()
                .as_ref()
                .is_none_or(|d| !d.has_doc_adopted_sheets(d.document()))
    })
    .unwrap_or(false)
    {
        return false;
    }
    let doc = crate::dom_wrapper::cached_main_doc_fast(scope)
        .or_else(|| prop_obj(scope, global, "document"));
    match doc {
        Some(d) => adopted_sheets_len_fast(scope, d) > 0,
        None => true,
    }
}

/// Fast O(adoptedStyleSheets.length) signature for `document.adoptedStyleSheets`.
/// Returns `0` in O(1) with zero allocations when empty (99% of pages); returns a
/// non-zero 53-bit exact-f64 hash encoding length, sheet identities, rule counts,
/// and disabled flags when non-empty.
pub(crate) fn adopted_sig_fast(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
) -> u64 {
    let Some(adopted) = adopted_sheets_obj_fast(scope, doc) else {
        return 0;
    };
    let alen = if let Some(arr) = as_arr(adopted) {
        arr.length()
    } else {
        prop_u32(scope, adopted, "length").unwrap_or(0)
    };
    if alen == 0 {
        return 0;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(alen);
    for i in 0..alen.min(4_096) {
        if let Some(sh) = idx_obj(scope, adopted, i) {
            let id_hash = u64::from(sh.get_identity_hash().get() as u32);
            let rlen = prop_arr(scope, sh, "_rules").map_or(0, |a| u64::from(a.length()));
            let dis = u64::from(prop_bool(scope, sh, "disabled"));
            h = (h ^ id_hash).wrapping_mul(0x0100_0000_01b3);
            h = (h ^ ((rlen << 1) | dis)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    ((h ^ (h >> 53)) & 0x001f_ffff_ffff_ffff).max(1)
}

fn read_cached_selector(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<'_, v8::Array>,
    pick_idx: u32,
) -> Option<String> {
    let v = state.get_index(scope, pick_idx)?;
    if v.is_null_or_undefined() {
        return None;
    }
    if let Ok(s) = Local::<v8::String>::try_from(v)
        && s.length() == 0
    {
        return Some(String::new());
    }
    Some(v.to_rust_string_lossy(scope))
}

pub(crate) fn animation_css_gate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
) -> bool {
    let epoch = mutation_epoch(scope, global);
    if let Some((sheet_ep, has_inline)) =
        crate::document::stylesheet_epoch(scope)
            .zip(crate::dom_direct::with_dom_tree_ref(scope, |d| {
                d.has_inline_style()
            }))
    {
        let possible = if has_inline {
            true
        } else {
            v8::tc_scope!(let tc, scope);
            if let Some(doc) = prop_obj(tc, global, "document") {
                if adopted_sheets_len_fast(tc, doc) > 0 {
                    true
                } else {
                    let sheet_ep_f = sheet_ep as f64;
                    if st_f64(tc, state, ST_ANIM_CSS_SHEET_EPOCH) == sheet_ep_f {
                        st_bool(tc, state, ST_ANIM_CSS_HAS_SHEET)
                    } else {
                        let q = v8_str(tc, "style, link[rel~=\"stylesheet\"]");
                        let has_sheet = match call_method(tc, doc, "querySelector", &[q.into()]) {
                            Some(v) if !tc.has_caught() => v.boolean_value(tc),
                            _ => true,
                        };
                        if !tc.has_caught() {
                            st_set_f64(tc, state, ST_ANIM_CSS_SHEET_EPOCH, sheet_ep_f);
                            st_set_bool(tc, state, ST_ANIM_CSS_HAS_SHEET, has_sheet);
                        }
                        has_sheet
                    }
                }
            } else {
                true
            }
        };
        let was = st_bool(scope, state, ST_ANIM_CSS_POSSIBLE);
        if was != possible {
            st_set_bool(scope, state, ST_ANIM_CSS_POSSIBLE, possible);
            st_set_i32(
                scope,
                state,
                ST_ANIM_CSS_TRANSITION,
                if possible { 1 } else { -1 },
            );
        } else if st_f64(scope, state, ST_ANIM_CSS_PROBE_EPOCH) != epoch {
            st_set_i32(scope, state, ST_ANIM_CSS_TRANSITION, 0);
        }
        st_set_f64(scope, state, ST_ANIM_CSS_PROBE_EPOCH, epoch);
        return possible;
    }

    // Fallback when LayoutStyleHost is absent (standalone runtime tests / snapshot bake).
    if st_f64(scope, state, ST_ANIM_CSS_PROBE_EPOCH) == epoch {
        return st_bool(scope, state, ST_ANIM_CSS_POSSIBLE);
    }
    let was = st_bool(scope, state, ST_ANIM_CSS_POSSIBLE);
    st_set_f64(scope, state, ST_ANIM_CSS_PROBE_EPOCH, epoch);
    let possible = {
        v8::tc_scope!(let tc, scope);
        if let Some(doc) = prop_obj(tc, global, "document") {
            let has_adopted = adopted_sheets_len_fast(tc, doc) > 0;
            if has_adopted {
                true
            } else {
                let q = v8_str(tc, "style, link[rel~=\"stylesheet\"], [style]");
                match call_method(tc, doc, "querySelector", &[q.into()]) {
                    Some(v) => v.boolean_value(tc),
                    None => true,
                }
            }
        } else {
            true
        }
    };
    st_set_bool(scope, state, ST_ANIM_CSS_POSSIBLE, possible);
    let tr = if !was && possible {
        1
    } else if was && !possible {
        -1
    } else {
        0
    };
    st_set_i32(scope, state, ST_ANIM_CSS_TRANSITION, tr);
    possible
}

fn collect_rule_selectors(
    scope: &mut v8::PinScope<'_, '_>,
    probe_el: Local<'_, v8::Object>,
    rules: Local<'_, v8::Object>,
    sels: &mut Vec<String>,
    tsels: &mut Vec<String>,
) {
    collect_rule_selectors_depth(scope, probe_el, rules, sels, tsels, 0);
}

fn collect_rule_selectors_depth(
    scope: &mut v8::PinScope<'_, '_>,
    probe_el: Local<'_, v8::Object>,
    rules: Local<'_, v8::Object>,
    sels: &mut Vec<String>,
    tsels: &mut Vec<String>,
    depth: usize,
) {
    if depth >= 64 || scope.is_execution_terminating() {
        return;
    }
    let len = prop_u32(scope, rules, "length").unwrap_or(0).min(65_536);
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        let Some(r) = idx_obj(scope, rules, i) else {
            continue;
        };
        let rtype = prop_i32(scope, r, "type").unwrap_or(0);
        if rtype == 1 {
            let text = prop_obj(scope, r, "style")
                .and_then(|st| get_prop(scope, st, "cssText"))
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let anim = contains_ascii_ci(&text, "animation");
            let tr = contains_ascii_ci(&text, "transition");
            if anim || tr {
                let stext = get_prop(scope, r, "selectorText")
                    .filter(|v| !v.is_null_or_undefined())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                for one in stext.split(',') {
                    let t = one.trim();
                    if t.is_empty() || has_pseudo_element_selector(t) {
                        continue;
                    }
                    // Validate selector syntax in O(1) on a detached probe element
                    // instead of scanning the full DOM with `doc.querySelector(t)`.
                    let ok = {
                        v8::tc_scope!(let tc, scope);
                        let q = v8_str(tc, t);
                        let _ = call_method(tc, probe_el, "matches", &[q.into()]);
                        !tc.has_caught()
                    };
                    if !ok {
                        continue;
                    }
                    if anim {
                        sels.push(t.to_string());
                    }
                    if tr {
                        tsels.push(t.to_string());
                    }
                }
            }
        } else if let Some(sub) = prop_obj(scope, r, "cssRules") {
            collect_rule_selectors_depth(scope, probe_el, sub, sels, tsels, depth + 1);
        }
    }
}

pub(crate) fn doc_has_inline_style(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    if let Some(has) = crate::dom_direct::with_dom_tree(scope, |h| h.has_inline_style()) {
        return has;
    }
    v8::tc_scope!(let tc, scope);
    let Some(doc) = prop_obj(tc, global, "document") else {
        return true;
    };
    let q = v8_str(tc, "[style]");
    match call_method(tc, doc, "querySelector", &[q.into()]) {
        Some(v) => v.boolean_value(tc),
        None => true,
    }
}

fn rebuild_anim_candidate_selectors(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    trans: bool,
) -> Option<String> {
    let mut sels: Vec<String> = Vec::new();
    let mut tsels: Vec<String> = Vec::new();
    let sheets_ok = {
        v8::tc_scope!(let tc, scope);
        let div_tag = v8_str(tc, "div");
        let probe_el = call_method(tc, doc, "createElement", &[div_tag.into()]).and_then(as_obj);
        if let (Some(probe_el), Some(sheets)) = (probe_el, prop_obj(tc, doc, "styleSheets")) {
            let slen = prop_u32(tc, sheets, "length").unwrap_or(0);
            let mut ok = true;
            for i in 0..slen {
                let Some(sh) = idx_obj(tc, sheets, i) else {
                    continue;
                };
                let rules_opt = {
                    v8::tc_scope!(let tc2, tc);
                    let r = get_prop(tc2, sh, "cssRules");
                    if tc2.has_caught() { None } else { Some(r) }
                };
                let Some(r_inner) = rules_opt else {
                    ok = false;
                    break;
                };
                if let Some(rules) = r_inner.and_then(as_obj) {
                    collect_rule_selectors(tc, probe_el, rules, &mut sels, &mut tsels);
                }
            }
            if ok && let Some(adopted) = adopted_sheets_obj_fast(tc, doc) {
                let alen = prop_u32(tc, adopted, "length").unwrap_or(0);
                for i in 0..alen {
                    let Some(sh) = idx_obj(tc, adopted, i) else {
                        continue;
                    };
                    if let Some(rules) = prop_obj(tc, sh, "cssRules") {
                        collect_rule_selectors(tc, probe_el, rules, &mut sels, &mut tsels);
                    }
                }
            }
            ok && !tc.has_caught()
        } else {
            false
        }
    };
    if !sheets_ok {
        let null_v: Local<v8::Value> = v8::null(scope).into();
        state.set_index(scope, ST_ANIM_SEL, null_v);
        state.set_index(scope, ST_TRANS_SEL, null_v);
        return None;
    }
    let anim_joined = sels.join(", ");
    let trans_joined = tsels.join(", ");
    let av = v8_str(scope, &anim_joined);
    let tv = v8_str(scope, &trans_joined);
    state.set_index(scope, ST_ANIM_SEL, av.into());
    state.set_index(scope, ST_TRANS_SEL, tv.into());
    Some(if trans { trans_joined } else { anim_joined })
}

pub(crate) fn anim_candidate_selector(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    trans: bool,
) -> Option<String> {
    let pick_idx = if trans { ST_TRANS_SEL } else { ST_ANIM_SEL };
    let cssom_gen = st_i32(scope, state, ST_ANIM_CSSOM_GEN);

    // Fast path when LayoutStyleHost is installed: validate cache in O(1) against
    // (stylesheet_epoch, cssom_gen, adopted_sig_fast) with ZERO querySelectorAll,
    // ZERO <style>.textContent copy, and ZERO cssRules traversal on normal DOM edits.
    if let Some(sheet_ep) = crate::document::stylesheet_epoch(scope) {
        let Some(doc) = crate::dom_wrapper::cached_main_doc_fast(scope)
            .or_else(|| prop_obj(scope, global, "document"))
        else {
            let null_v: Local<v8::Value> = v8::null(scope).into();
            let neg1 = v8::Number::new(scope, -1.0);
            state.set_index(scope, ST_ANIM_SEL_SHEET_EPOCH, neg1.into());
            state.set_index(scope, ST_ANIM_SEL_SIG, null_v);
            state.set_index(scope, ST_ANIM_SEL, null_v);
            state.set_index(scope, ST_TRANS_SEL, null_v);
            return None;
        };
        let sheet_ep_f = sheet_ep as f64;
        let adopted_sig = adopted_sig_fast(scope, doc) as f64;
        if st_f64(scope, state, ST_ANIM_SEL_SHEET_EPOCH) == sheet_ep_f
            && st_i32(scope, state, ST_ANIM_SEL_CSSOM_GEN) == cssom_gen
            && st_f64(scope, state, ST_ANIM_SEL_ADOPTED_SIG) == adopted_sig
        {
            return read_cached_selector(scope, state, pick_idx);
        }
        st_set_f64(scope, state, ST_ANIM_SEL_SHEET_EPOCH, sheet_ep_f);
        st_set_i32(scope, state, ST_ANIM_SEL_CSSOM_GEN, cssom_gen);
        st_set_f64(scope, state, ST_ANIM_SEL_ADOPTED_SIG, adopted_sig);
        // `collect_light_sheets` already incorporates CSSOM edits (`\0style:`/`\0link:`)
        // and `document.adoptedStyleSheets` (`\0adopted`), so keep the pure-Rust
        // `LayoutStyleHost::anim_candidate_selectors()` path active even after CSSOM
        // or adopted-sheet mutations instead of materializing V8 `CSSStyleSheet.cssRules`.
        if let Some(Some((anim_joined, trans_joined))) =
            with_layout_host(scope, |h| h.anim_candidate_selectors())
        {
            let av = v8_str(scope, &anim_joined);
            let tv = v8_str(scope, &trans_joined);
            state.set_index(scope, ST_ANIM_SEL, av.into());
            state.set_index(scope, ST_TRANS_SEL, tv.into());
            return Some(if trans { trans_joined } else { anim_joined });
        }
        return rebuild_anim_candidate_selectors(scope, doc, state, trans);
    }

    // Fallback when LayoutStyleHost is absent (standalone runtime tests / snapshot bake).
    let epoch = mutation_epoch(scope, global);
    if st_f64(scope, state, ST_ANIM_SEL_EPOCH) == epoch
        && st_i32(scope, state, ST_ANIM_SEL_CSSOM_GEN) == cssom_gen
    {
        return read_cached_selector(scope, state, pick_idx);
    }
    st_set_f64(scope, state, ST_ANIM_SEL_EPOCH, epoch);
    st_set_i32(scope, state, ST_ANIM_SEL_CSSOM_GEN, cssom_gen);
    let mut sig = cssom_gen.to_string();
    let Some(doc) = prop_obj(scope, global, "document") else {
        let null_v: Local<v8::Value> = v8::null(scope).into();
        state.set_index(scope, ST_ANIM_SEL_SIG, null_v);
        state.set_index(scope, ST_ANIM_SEL, null_v);
        state.set_index(scope, ST_TRANS_SEL, null_v);
        return None;
    };
    let sig_ok = {
        v8::tc_scope!(let tc, scope);
        let q = v8_str(tc, "style, link[rel~=\"stylesheet\"]");
        if let Some(list) = call_method(tc, doc, "querySelectorAll", &[q.into()]).and_then(as_obj) {
            let len = prop_u32(tc, list, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(n) = idx_obj(tc, list, i) {
                    let tag = prop_str_lossy(tc, n, "tagName").unwrap_or_default();
                    sig.push('|');
                    if tag == "STYLE" {
                        let tc_len = get_prop(tc, n, "textContent")
                            .filter(|v| !v.is_null_or_undefined())
                            .map(|v| v.to_rust_string_lossy(tc).encode_utf16().count())
                            .unwrap_or(0);
                        sig.push('s');
                        sig.push_str(&tc_len.to_string());
                    } else {
                        let hk = v8_str(tc, "href");
                        let hv = call_method(tc, n, "getAttribute", &[hk.into()])
                            .map(|v| v.to_rust_string_lossy(tc))
                            .unwrap_or_else(|| "null".to_string());
                        sig.push('l');
                        sig.push_str(&hv);
                    }
                }
            }
            if let Some(adopted) = adopted_sheets_obj_fast(tc, doc) {
                let alen = prop_u32(tc, adopted, "length").unwrap_or(0);
                if alen > 0 {
                    sig.push_str("|a");
                    sig.push_str(&alen.to_string());
                    for i in 0..alen {
                        if let Some(sh) = idx_obj(tc, adopted, i) {
                            let rlen = prop_arr(tc, sh, "_rules").map(|a| a.length()).unwrap_or(0);
                            sig.push(':');
                            sig.push_str(&rlen.to_string());
                        }
                    }
                }
            }
            !tc.has_caught()
        } else {
            false
        }
    };
    if !sig_ok {
        let null_v: Local<v8::Value> = v8::null(scope).into();
        state.set_index(scope, ST_ANIM_SEL_SIG, null_v);
        state.set_index(scope, ST_ANIM_SEL, null_v);
        state.set_index(scope, ST_TRANS_SEL, null_v);
        return None;
    }
    let prev_sig = state
        .get_index(scope, ST_ANIM_SEL_SIG)
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope));
    if prev_sig.as_deref() == Some(sig.as_str()) {
        return read_cached_selector(scope, state, pick_idx);
    }
    let sig_v = v8_str(scope, &sig);
    state.set_index(scope, ST_ANIM_SEL_SIG, sig_v.into());
    rebuild_anim_candidate_selectors(scope, doc, state, trans)
}

pub(crate) fn anim_cannot_animate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    trans: bool,
) -> bool {
    let Some(sel) = anim_candidate_selector(scope, global, state, trans) else {
        return false;
    };
    if crate::dom_direct::with_dom_tree(scope, |h| h.has_inline_style()).unwrap_or(true) {
        let sk = v8_str(scope, "style");
        if let Some(inline) = call_method(scope, el, "getAttribute", &[sk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            && !inline.is_empty()
            && contains_ascii_ci(&inline, if trans { "transition" } else { "animation" })
        {
            return false;
        }
    }
    if sel.is_empty() {
        return true;
    }
    v8::tc_scope!(let tc, scope);
    let sv = v8_str(tc, &sel);
    match call_method(tc, el, "matches", &[sv.into()]) {
        Some(v) if !tc.has_caught() => !v.boolean_value(tc),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boot_anim_vm() -> diting_runtime::Vm {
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
        crate::set_dom_core(&mut vm, std::rc::Rc::new(crate::DomCore::new()));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::native::event::install(scope, g);
            crate::native::event_target::install(scope, g);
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
        vm
    }

    #[test]
    fn wave25d_adopted_stylesheets_fast_skip_and_invalidation() {
        let mut vm = boot_anim_vm();
        // 1. Fresh document: fast-skip returns 0 with zero adoptedStyleSheets property access
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let doc = prop_obj(scope, g, "document").unwrap();
            assert_eq!(
                crate::dom_wrapper::with_fast_realm(scope, |st| st.has_adopted_sheets.get()),
                Some(false)
            );
            assert_eq!(adopted_sig_fast(scope, doc), 0);
            assert!(!has_any_anim_or_transition_source(scope, g));
        });

        // 2. Adopt a CSSStyleSheet -> fast-skip invalidates, sig becomes non-zero
        vm.eval_string(
            "globalThis.__sh = new CSSStyleSheet(); globalThis.__sh.replaceSync('.x { color: red; }'); document.adoptedStyleSheets = [globalThis.__sh]; 'ok'",
        )
        .unwrap();
        let sig1 = vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let doc = prop_obj(scope, g, "document").unwrap();
            assert!(has_any_anim_or_transition_source(scope, g));
            let s = adopted_sig_fast(scope, doc);
            assert_ne!(s, 0, "adopted_sig_fast must be non-zero after adoption");
            s
        });

        // 3. Mutate rules on adopted sheet -> signature changes
        vm.eval_string("globalThis.__sh.insertRule('.y { opacity: 0; }'); 'ok'")
            .unwrap();
        let sig2 = vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let doc = prop_obj(scope, g, "document").unwrap();
            let s = adopted_sig_fast(scope, doc);
            assert_ne!(s, 0);
            assert_ne!(s, sig1, "rule insertion must change adopted_sig_fast");
            s
        });

        // 4. Clear via `document.adoptedStyleSheets = []` -> returns to 0
        vm.eval_string("document.adoptedStyleSheets = []; 'ok'")
            .unwrap();
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let doc = prop_obj(scope, g, "document").unwrap();
            assert_eq!(adopted_sig_fast(scope, doc), 0);
            assert!(!has_any_anim_or_transition_source(scope, g));
        });

        // 5. Re-adopt via in-place `.push(sheet)` after clear -> DomTree `has_doc_adopted_sheets` catches it!
        vm.eval_string("document.adoptedStyleSheets.push(globalThis.__sh); 'ok'")
            .unwrap();
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let doc = prop_obj(scope, g, "document").unwrap();
            assert_eq!(
                adopted_sig_fast(scope, doc),
                sig2,
                "in-place .push() after clear must bypass fast-skip and restore non-zero sig"
            );
            assert!(has_any_anim_or_transition_source(scope, g));
        });

        // 6. Clear again, verify standalone mock `{ adoptedStyleSheets: [sh] }` still hashes non-zero
        vm.eval_string(
            "document.adoptedStyleSheets = []; globalThis.__mockDoc = { adoptedStyleSheets: [globalThis.__sh] }; 'ok'",
        )
        .unwrap();
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let doc = prop_obj(scope, g, "document").unwrap();
            let mock = prop_obj(scope, g, "__mockDoc").unwrap();
            assert_eq!(adopted_sig_fast(scope, doc), 0);
            assert_ne!(
                adopted_sig_fast(scope, mock),
                0,
                "standalone mock doc must still be inspected"
            );
        });
    }
}
