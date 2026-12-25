//! Synchronous `CSSTransition` generation, before-change snapshot tracking, and
//! ancestor-scoped flushing for registered/custom CSS properties.

use crate::webidl::core::v8_util::{
    priv_get_obj, priv_get_val_obj, priv_key, priv_set, set_prop_bool, set_prop_f64,
};
use v8::Local;

use super::anim_effect::{document_timeline, new_effect, pnow, PRIV_ANIM_SLOT};
use super::anim_interp::{
    cb_clear_trans_turn, get_actx, get_or_init_set, is_in_flush, kebab_to_camel,
    list_registered_props, lookup_reg_meta, queue_transition_event, read_el_font_ctx,
    sample_waapi_prop, set_in_flush, PRIV_TRANS_ACTIVE, PRIV_TRANS_BEFORE, TRANS_WATCHED,
};
use super::anim_math::{parse_keyframes, Timing};
use super::anim_state::{
    anim_changed, do_cancel, get_str_opt, make_animation, play_state_of, set_null, set_opt_f,
    set_str, tl_now,
};
use super::anim_val::{can_smooth_lerp, parse_color_rgba, parse_for_syntax, split_top_commas};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;

fn css_seconds(raw: &str) -> f64 {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(ms) = s.strip_suffix("ms") {
        return ms.trim().parse::<f64>().unwrap_or(0.0) / 1000.0;
    }
    if let Some(sec) = s.strip_suffix('s') {
        return sec.trim().parse::<f64>().unwrap_or(0.0);
    }
    0.0
}

pub(super) fn el_nid(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> Option<i32> {
    crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0)
}

fn el_is_connected(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
) -> bool {
    if let Some(nid) = nid_opt {
        if crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(nid)).unwrap_or(false) {
            return true;
        }
    }
    get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope))
}

fn read_style_prop(
    scope: &mut v8::PinScope<'_, '_>,
    rend_opt: Option<Local<'_, v8::Object>>,
    nid_opt: Option<i32>,
    key: &str,
) -> String {
    if let Some(rend) = rend_opt {
        return read_rendered_str(scope, rend, key);
    }
    if let Some(nid) = nid_opt {
        let arg2 = format!("{key}|style_only");
        if let Some(val) =
            crate::layout_host::with_layout_host(scope, |h| h.computed_style_prop(nid, &arg2))
        {
            return val;
        }
    }
    String::new()
}

fn read_rendered_str(
    scope: &mut v8::PinScope<'_, '_>,
    rend: Local<'_, v8::Object>,
    key: &str,
) -> String {
    let ks = v8_str(scope, key);
    if !rend.has_own_property(scope, ks.into()).unwrap_or(false) {
        return String::new();
    }
    rend.get(scope, ks.into())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn cancel_active_transition(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<'_, v8::Array>,
    active_obj: Local<'_, v8::Object>,
    prop: &str,
) {
    let pk = v8_str(scope, prop);
    if let Some(old_slot) = active_obj
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        do_cancel(scope, actx, old_slot);
    }
    let _ = active_obj.delete(scope, pk.into());
}

/// Register a lightweight `CSSTransition` in the Web Animations live list so
/// `Element.prototype.getAnimations()` / `document.getAnimations()` observe
/// transitions tracked by `anim_transition.rs` (e.g. `transform`, `left`, `opacity`).
pub(crate) fn register_native_css_transition<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    prop: &str,
    duration_s: f64,
    delay_s: f64,
) -> Option<Local<'s, v8::Object>> {
    let actx = super::anim_api::get_actx(scope)?;
    let ke_ctor = actx.get_index(scope, 7)?;
    let trans_ctor = get_prop(scope, global, "CSSTransition")
        .filter(|v| v.is_function())
        .or_else(|| actx.get_index(scope, 8))?;
    let dt = document_timeline(scope, actx)?;
    let kfs = v8::Array::new(scope, 0);
    let timing = Timing {
        delay: delay_s * 1000.0,
        direction: "normal".to_string(),
        duration_auto: false,
        duration: (duration_s * 1000.0).max(0.0),
        easing: "linear".to_string(),
        end_delay: 0.0,
        fill: "none".to_string(),
        iteration_start: 0.0,
        iterations: 1.0,
    };
    let eff = new_effect(
        scope,
        actx,
        ke_ctor,
        el.into(),
        kfs,
        &timing,
        "replace",
        None,
    )?;
    let anim = make_animation(scope, actx, trans_ctor, eff, dt)?;
    let a = priv_get_val_obj(scope, anim, PRIV_ANIM_SLOT)?;
    set_prop_bool(scope, a, "isCssTransition", true);
    set_str(scope, a, "transitionProperty", prop);
    let now = tl_now(scope, actx, a).unwrap_or_else(|| pnow(scope));
    set_opt_f(scope, a, "startTime", Some(now));
    set_null(scope, a, "hold");
    anim_changed(scope, actx, a);
    Local::<v8::Object>::try_from(anim).ok()
}

pub(crate) fn remove_native_css_transition(
    scope: &mut v8::PinScope<'_, '_>,
    anim_obj: Local<'_, v8::Object>,
) {
    let Some(actx) = super::anim_api::get_actx(scope) else {
        return;
    };
    let Some(a) = priv_get_val_obj(scope, anim_obj.into(), PRIV_ANIM_SLOT) else {
        return;
    };
    set_null(scope, a, "startTime");
    set_null(scope, a, "hold");
    anim_changed(scope, actx, a);
}

#[allow(clippy::too_many_arguments)]
fn create_css_transition<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    actx: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    prop: &str,
    from_v: &str,
    to_v: &str,
    duration_s: f64,
    delay_s: f64,
    easing: &str,
    syntax: Option<&str>,
) -> Option<Local<'s, v8::Object>> {
    let ke_ctor = actx.get_index(scope, 7)?;
    let trans_ctor = get_prop(scope, global, "CSSTransition")
        .filter(|v| v.is_function())
        .or_else(|| actx.get_index(scope, 8))?;
    let dt = document_timeline(scope, actx)?;

    let kf0 = v8::Object::new(scope);
    let kf1 = v8::Object::new(scope);
    let key_name = kebab_to_camel(prop);
    let from_js: Local<v8::Value> = v8_str(scope, from_v).into();
    let to_js: Local<v8::Value> = v8_str(scope, to_v).into();
    set_prop(scope, kf0, &key_name, from_js);
    set_prop(scope, kf1, &key_name, to_js);
    let kf_arr = v8::Array::new(scope, 2);
    kf_arr.set_index(scope, 0, kf0.into());
    kf_arr.set_index(scope, 1, kf1.into());
    let kfs = parse_keyframes(scope, kf_arr.into(), "CSSTransition", 1)?;

    let timing = Timing {
        delay: delay_s * 1000.0,
        direction: "normal".to_string(),
        duration_auto: false,
        duration: (duration_s * 1000.0).max(0.0),
        easing: easing.to_string(),
        end_delay: 0.0,
        fill: "none".to_string(),
        iteration_start: 0.0,
        iterations: 1.0,
    };
    let eff = new_effect(
        scope,
        actx,
        ke_ctor,
        el.into(),
        kfs,
        &timing,
        "replace",
        None,
    )?;
    let anim = make_animation(scope, actx, trans_ctor, eff, dt)?;
    let a = priv_get_val_obj(scope, anim, PRIV_ANIM_SLOT)?;

    set_prop_bool(scope, a, "isCssTransition", true);
    set_str(scope, a, "transitionProperty", prop);
    set_str(scope, a, "transitionTarget", to_v);
    if let Some(syn) = syntax {
        set_str(scope, a, "transitionSyntax", syn);
    }
    let now = tl_now(scope, actx, a).unwrap_or_else(|| pnow(scope));
    set_opt_f(scope, a, "startTime", Some(now));
    set_null(scope, a, "hold");
    let wall = pnow(scope);
    set_opt_f(scope, a, "createdWall", Some(wall));
    set_prop_bool(scope, a, "createdInTurn", true);
    if let Some(cb) = make_native_fn(scope, cb_clear_trans_turn, "", 0, Some(a.into())) {
        let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
    }
    anim_changed(scope, actx, a);

    // Queue transitionrun / transitionstart / transitionend events.
    queue_transition_event(scope, global, el, "transitionrun", prop, 0.0, None);
    let active_elapsed = if delay_s < 0.0 {
        (-delay_s).min(duration_s).max(0.0)
    } else {
        0.0
    };
    if delay_s <= 0.0 {
        queue_transition_event(
            scope,
            global,
            el,
            "transitionstart",
            prop,
            active_elapsed,
            None,
        );
    } else {
        queue_transition_event(
            scope,
            global,
            el,
            "transitionstart",
            prop,
            0.0,
            Some(delay_s * 1000.0),
        );
    }
    let end_ms = ((duration_s + delay_s) * 1000.0).max(0.0);
    queue_transition_event(
        scope,
        global,
        el,
        "transitionend",
        prop,
        duration_s,
        Some(end_ms),
    );
    Some(a)
}

fn flush_transitions_for_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    snap_hint: Option<Local<'_, v8::Object>>,
) {
    if is_in_flush(scope, global) {
        return;
    }
    let nid_opt = el_nid(scope, el);
    if !el_is_connected(scope, el, nid_opt) {
        return;
    }
    let Some(actx) = get_actx(scope, global) else {
        return;
    };
    let Some(before_rec) = priv_get_obj(scope, el, PRIV_TRANS_BEFORE) else {
        return;
    };
    let now_ep = crate::webidl::core::bootstrap::current_mutation_epoch(scope, global);
    let last_ep = get_prop(scope, before_rec, "_epoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    if last_ep == now_ep {
        return;
    }
    set_in_flush(scope, global, true);
    set_prop_f64(scope, before_rec, "_epoch", now_ep);

    let rend_opt = snap_hint
        .and_then(|s| get_prop(scope, s, "rendered"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let has_host =
        nid_opt.is_some() && crate::layout_host::with_layout_host(scope, |_| true).unwrap_or(false);
    if rend_opt.is_none() && !has_host {
        set_in_flush(scope, global, false);
        return;
    }

    let vals_obj = match get_prop(scope, before_rec, "vals")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(o) => o,
        None => {
            set_in_flush(scope, global, false);
            return;
        }
    };

    // Fast path: check transition timing BEFORE reading remaining properties
    // or enumerating registered `@property` rules. On Tailwind v4 / CSS-in-JS
    // pages with 40+ `@property` rules and default `transition-property: all;
    // transition-duration: 0s`, almost every element has zero positive timing
    // and can exit in O(1) without 40+ per-property FFI calls.
    let dur_raw = read_style_prop(scope, rend_opt, nid_opt, "transition-duration");
    let del_raw = read_style_prop(scope, rend_opt, nid_opt, "transition-delay");
    let dur_zero = dur_raw.is_empty() || dur_raw == "0s";
    let del_zero = del_raw.is_empty() || del_raw == "0s";
    let (durs, dels, has_positive_timing) = if dur_zero && del_zero {
        (Vec::new(), Vec::new(), false)
    } else {
        let durs: Vec<f64> = if dur_raw.is_empty() {
            vec![0.0]
        } else {
            split_top_commas(&dur_raw)
                .into_iter()
                .map(css_seconds)
                .collect()
        };
        let dels: Vec<f64> = if del_raw.is_empty() {
            vec![0.0]
        } else {
            split_top_commas(&del_raw)
                .into_iter()
                .map(css_seconds)
                .collect()
        };
        let d_max = durs
            .iter()
            .copied()
            .map(|d| d.max(0.0))
            .fold(0.0_f64, f64::max);
        let del_max = dels.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let pos = d_max + del_max > 0.0;
        (durs, dels, pos)
    };

    if !has_positive_timing {
        if let Some(active_obj) = priv_get_obj(scope, el, PRIV_TRANS_ACTIVE) {
            if let Some(akeys) =
                active_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            {
                for i in 0..akeys.length() {
                    let Some(kv) = akeys.get_index(scope, i) else {
                        continue;
                    };
                    let p = kv.to_rust_string_lossy(scope);
                    cancel_active_transition(scope, actx, active_obj, &p);
                }
            }
        }
        // Keep explicitly tracked `--*` before-change snapshots fresh without
        // enumerating every registered `@property` at its initial value.
        if let Some(vkeys) =
            vals_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            for i in 0..vkeys.length() {
                if let Some(kv) = vkeys.get_index(scope, i) {
                    let s = kv.to_rust_string_lossy(scope);
                    if s.starts_with("--") {
                        let cur_v = read_style_prop(scope, rend_opt, nid_opt, &s);
                        let cv_js = v8_str(scope, &cur_v);
                        let _ = vals_obj.set(scope, kv, cv_js.into());
                    }
                }
            }
        }
        if let Some(nid) = nid_opt {
            if get_prop(scope, before_rec, "baseRegSnap").is_some_and(|v| v.is_object()) {
                if let Some(overrides) = crate::layout_host::with_layout_host(scope, |h| {
                    h.dom_custom_props_all_for(nid, "|reg_only")
                }) {
                    for (p, v) in overrides {
                        let pk = v8_str(scope, &p);
                        let vv = v8_str(scope, &v);
                        let _ = vals_obj.set(scope, pk.into(), vv.into());
                    }
                }
            }
        }
        set_in_flush(scope, global, false);
        return;
    }

    let prop_raw = read_style_prop(scope, rend_opt, nid_opt, "transition-property");
    if rend_opt.is_none() && prop_raw.is_empty() {
        set_in_flush(scope, global, false);
        return;
    }

    let ease_raw = read_style_prop(scope, rend_opt, nid_opt, "transition-timing-function");
    let beh_raw = read_style_prop(scope, rend_opt, nid_opt, "transition-behavior");

    let tprops: Vec<String> = if prop_raw.is_empty() {
        vec!["all".to_string()]
    } else {
        split_top_commas(&prop_raw)
            .into_iter()
            .map(|s| s.to_string())
            .collect()
    };
    let eases: Vec<String> = if ease_raw.is_empty() {
        vec!["ease".to_string()]
    } else {
        split_top_commas(&ease_raw)
            .into_iter()
            .map(|s| s.to_string())
            .collect()
    };
    let behs: Vec<String> = if beh_raw.is_empty() {
        vec!["normal".to_string()]
    } else {
        split_top_commas(&beh_raw)
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .collect()
    };

    let spec_for = |prop: &str| -> Option<(f64, f64, String, bool)> {
        if tprops.iter().any(|p| p.eq_ignore_ascii_case("none")) && tprops.len() == 1 {
            return None;
        }
        let idx = tprops
            .iter()
            .rposition(|p| p == prop || p.eq_ignore_ascii_case("all"))?;
        let dur = durs[idx % durs.len().max(1)];
        let del = dels[idx % dels.len().max(1)];
        if dur.max(0.0) + del <= 0.0 {
            return None;
        }
        let eas = eases[idx % eases.len().max(1)].clone();
        let allow_disc = behs[idx % behs.len().max(1)] == "allow-discrete";
        Some((dur, del, eas, allow_disc))
    };

    // Cancel any existing active transitions that are no longer matched by
    // transition-property, have combined duration <= 0, or whose @property was removed/retyped.
    let mut active_obj_opt = priv_get_obj(scope, el, PRIV_TRANS_ACTIVE);
    if let Some(active_obj) = active_obj_opt {
        if let Some(akeys) =
            active_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            for i in 0..akeys.length() {
                let Some(kv) = akeys.get_index(scope, i) else {
                    continue;
                };
                let p = kv.to_rust_string_lossy(scope);
                let Some(slot) = active_obj
                    .get(scope, kv)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let ps = play_state_of(scope, actx, slot);
                if ps == "idle" || ps == "finished" {
                    let _ = active_obj.delete(scope, kv);
                    continue;
                }
                let drop_it = if spec_for(&p).is_none() {
                    true
                } else if p.starts_with("--") {
                    let old_syn = get_str_opt(scope, slot, "transitionSyntax");
                    let cur_meta = lookup_reg_meta(scope, global, &p);
                    match (old_syn, cur_meta) {
                        (Some(os), Some(cm)) => os != cm.syntax,
                        (Some(_), None) => true,
                        _ => false,
                    }
                } else {
                    false
                };
                if drop_it {
                    cancel_active_transition(scope, actx, active_obj, &p);
                }
            }
        }
    }

    // Collect custom-property (`--*`) candidates for synchronous `CSSTransition`
    // generation. Standard `TRANS_WATCHED` properties remain owned by
    // `anim_transition.rs` so native transition registration & cancel timing stay intact.
    let mut candidates: Vec<String> = Vec::new();
    let has_all = tprops.iter().any(|p| p.eq_ignore_ascii_case("all"));
    if has_all {
        for p in list_registered_props(scope, global) {
            if p.starts_with("--") && !candidates.contains(&p) {
                candidates.push(p);
            }
        }
        if let Some(vkeys) =
            vals_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            for i in 0..vkeys.length() {
                if let Some(kv) = vkeys.get_index(scope, i) {
                    let s = kv.to_rust_string_lossy(scope);
                    if s.starts_with("--") && !candidates.contains(&s) {
                        candidates.push(s);
                    }
                }
            }
        }
    } else {
        for p in &tprops {
            if p.starts_with("--") && !candidates.contains(p) {
                candidates.push(p.clone());
            }
        }
    }

    if !candidates.is_empty() {
        let base_reg_snap = get_prop(scope, before_rec, "baseRegSnap")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let cc = parse_color_rgba(&read_style_prop(scope, rend_opt, nid_opt, "color"), None);
        for prop in candidates {
            let pk = v8_str(scope, &prop);
            let after_v = read_style_prop(scope, rend_opt, nid_opt, &prop);
            let had_in_vals = vals_obj.has_own_property(scope, pk.into()).unwrap_or(false);
            let base_entry = if !had_in_vals {
                base_reg_snap.and_then(|snap| {
                    snap.has_own_property(scope, pk.into())
                        .unwrap_or(false)
                        .then(|| {
                            snap.get(scope, pk.into())
                                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        })
                        .flatten()
                })
            } else {
                None
            };
            let (before_v, base_syn_opt) = if had_in_vals {
                let bv = vals_obj
                    .get(scope, pk.into())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let bsyn = base_reg_snap.and_then(|snap| {
                    snap.has_own_property(scope, pk.into())
                        .unwrap_or(false)
                        .then(|| {
                            snap.get(scope, pk.into())
                                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                                .and_then(|arr| arr.get_index(scope, 1))
                                .map(|v| v.to_rust_string_lossy(scope))
                        })
                        .flatten()
                });
                (bv, bsyn)
            } else if let Some(entry) = base_entry {
                let bv = entry
                    .get_index(scope, 0)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let bsyn = entry
                    .get_index(scope, 1)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                (bv, Some(bsyn))
            } else {
                // Seed untracked property so future mutations see it.
                let av_js = v8_str(scope, &after_v);
                let _ = vals_obj.set(scope, pk.into(), av_js.into());
                if prop.starts_with("--") {
                    let syns_obj = match get_prop(scope, before_rec, "syns")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        Some(o) => o,
                        None => {
                            let o = v8::Object::new(scope);
                            set_prop(scope, before_rec, "syns", o.into());
                            o
                        }
                    };
                    let cur_syn_s = lookup_reg_meta(scope, global, &prop)
                        .map(|r| r.syntax)
                        .unwrap_or_default();
                    let cur_syn_js = v8_str(scope, &cur_syn_s);
                    let _ = syns_obj.set(scope, pk.into(), cur_syn_js.into());
                }
                continue;
            };

            let Some((dur, del, eas, allow_disc)) = spec_for(&prop) else {
                let av_js = v8_str(scope, &after_v);
                let _ = vals_obj.set(scope, pk.into(), av_js.into());
                continue;
            };

            // If an active transition exists and targets the SAME after_v, keep it running.
            if let Some(active_obj) = active_obj_opt {
                if let Some(existing_slot) = active_obj
                    .get(scope, pk.into())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if get_str_opt(scope, existing_slot, "transitionTarget").as_deref()
                        == Some(after_v.as_str())
                    {
                        continue;
                    }
                }
            }

            let reg = lookup_reg_meta(scope, global, &prop);
            let syn_ref = reg.as_ref().map(|r| r.syntax.as_str());
            let cur_syn_s = syn_ref.unwrap_or("");
            let syns_obj = match get_prop(scope, before_rec, "syns")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                Some(o) => o,
                None => {
                    let o = v8::Object::new(scope);
                    set_prop(scope, before_rec, "syns", o.into());
                    o
                }
            };
            let had_syn_own = syns_obj.has_own_property(scope, pk.into()).unwrap_or(false);
            let (had_syn, prev_syn_s) = if had_syn_own {
                (
                    true,
                    syns_obj
                        .get(scope, pk.into())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default(),
                )
            } else if let Some(bs) = base_syn_opt {
                (true, bs)
            } else {
                (false, String::new())
            };
            let cur_syn_js = v8_str(scope, cur_syn_s);
            let _ = syns_obj.set(scope, pk.into(), cur_syn_js.into());
            // CSS Properties & Values 1: registering or re-registering a custom
            // property must not trigger a CSS transition.
            if prop.starts_with("--") && had_syn && prev_syn_s != cur_syn_s {
                let av_js = v8_str(scope, &after_v);
                let _ = vals_obj.set(scope, pk.into(), av_js.into());
                continue;
            }
            if before_v == after_v {
                continue;
            }

            // Determine if transition should start (smoothly interpolable or allow-discrete).
            let is_custom = prop.starts_with("--");
            let can_start = if is_custom {
                match syn_ref {
                    None | Some("*") => allow_disc && !before_v.is_empty() && !after_v.is_empty(),
                    Some(syn) => {
                        let fonts = read_el_font_ctx(scope, global, el);
                        let pa = parse_for_syntax(syn, &before_v, cc, &fonts);
                        let pb = parse_for_syntax(syn, &after_v, cc, &fonts);
                        match (pa, pb) {
                            (Some(va), Some(vb)) => {
                                if can_smooth_lerp(&va, &vb) {
                                    true
                                } else {
                                    allow_disc
                                }
                            }
                            _ => false,
                        }
                    }
                }
            } else {
                TRANS_WATCHED.contains(&prop.as_str()) || allow_disc
            };

            // Cancel any previous active transition for this property before starting a new one.
            if let Some(active_obj) = active_obj_opt {
                if active_obj
                    .has_own_property(scope, pk.into())
                    .unwrap_or(false)
                {
                    cancel_active_transition(scope, actx, active_obj, &prop);
                }
            }

            if can_start {
                if let Some(new_slot) = create_css_transition(
                    scope, global, actx, el, &prop, &before_v, &after_v, dur, del, &eas, syn_ref,
                ) {
                    let active_obj = match active_obj_opt {
                        Some(o) => o,
                        None => {
                            let o = v8::Object::new(scope);
                            priv_set(scope, el, PRIV_TRANS_ACTIVE, o.into());
                            active_obj_opt = Some(o);
                            o
                        }
                    };
                    let _ = active_obj.set(scope, pk.into(), new_slot.into());
                }
            }
            // Update stored before-change snapshot to current animated or final value.
            let cur_now = sample_waapi_prop(scope, global, el, None, &prop, &after_v)
                .unwrap_or_else(|| after_v.clone());
            let cv_js = v8_str(scope, &cur_now);
            let _ = vals_obj.set(scope, pk.into(), cv_js.into());
        }
    }
    set_in_flush(scope, global, false);
}

pub(super) fn flush_ancestors_transitions(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if is_in_flush(scope, global) {
        return;
    }
    let Some(seeded) = get_or_init_set(scope, global, "diting:trans_seeded_els") else {
        return;
    };
    if seeded.size() == 0 {
        return;
    }
    let mut cur = Some(el);
    for _ in 0..32 {
        let Some(node) = cur else { break };
        if priv_get_obj(scope, node, PRIV_TRANS_BEFORE).is_some() {
            flush_transitions_for_el(scope, global, node, None);
        }
        cur = get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
}

pub(crate) fn flush_pending_transitions(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_opt: Option<Local<'_, v8::Object>>,
) {
    if is_in_flush(scope, global) {
        return;
    }
    if let Some(el) = target_opt {
        flush_transitions_for_el(scope, global, el, None);
        return;
    }
    let now_ep = crate::webidl::core::bootstrap::current_mutation_epoch(scope, global);
    let fl_k = priv_key(scope, "diting:trans_flushed_epoch");
    let last_fl = global
        .get_private(scope, fl_k)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    if last_fl == now_ep {
        return;
    }
    let nv = v8::Number::new(scope, now_ep);
    let _ = global.set_private(scope, fl_k, nv.into());
    let Some(seeded) = get_or_init_set(scope, global, "diting:trans_seeded_els") else {
        return;
    };
    let arr = seeded.as_array(scope);
    for i in 0..arr.length() {
        let Some(el) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let nid_opt = el_nid(scope, el);
        if !el_is_connected(scope, el, nid_opt) {
            let _ = seeded.delete(scope, el.into());
            continue;
        }
        flush_transitions_for_el(scope, global, el, None);
    }
}

pub(crate) fn seed_before_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    prop: &str,
    val: &str,
) {
    if !prop.starts_with("--") || is_in_flush(scope, global) {
        return;
    }
    let nid_opt = el_nid(scope, el);
    if !el_is_connected(scope, el, nid_opt) {
        return;
    }
    let now_ep = crate::webidl::core::bootstrap::current_mutation_epoch(scope, global);
    let rec = match priv_get_obj(scope, el, PRIV_TRANS_BEFORE) {
        Some(r) => r,
        None => {
            let r = v8::Object::new(scope);
            let vals = v8::Object::new(scope);
            set_prop(scope, r, "vals", vals.into());
            set_prop_f64(scope, r, "_epoch", now_ep);
            priv_set(scope, el, PRIV_TRANS_BEFORE, r.into());
            if let Some(seeded) = get_or_init_set(scope, global, "diting:trans_seeded_els") {
                let _ = seeded.add(scope, el.into());
                let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
                    st.has_waapi_or_reg_props.set(true);
                });
            }
            r
        }
    };
    if let Some(vals) =
        get_prop(scope, rec, "vals").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let pk = v8_str(scope, prop);
        let vv = v8_str(scope, val);
        let _ = vals.set(scope, pk.into(), vv.into());
    }
    if prop.starts_with("--") {
        let syns = match get_prop(scope, rec, "syns")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            Some(o) => o,
            None => {
                let o = v8::Object::new(scope);
                set_prop(scope, rec, "syns", o.into());
                o
            }
        };
        let pk = v8_str(scope, prop);
        if !syns.has_own_property(scope, pk.into()).unwrap_or(false) {
            let syn_s = lookup_reg_meta(scope, global, prop)
                .map(|r| r.syntax)
                .unwrap_or_default();
            let sv = v8_str(scope, &syn_s);
            let _ = syns.set(scope, pk.into(), sv.into());
        }
    }
}

/// Entry point called from `computed_style_d1q::lookup_prop`.
/// Flushes pending CSS transitions for `el`, samples live WAAPI / CSSTransition
/// animations on top of `underlying`, and updates `el`'s before-change snapshot.
pub(crate) fn flush_and_sample(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el_val: Local<'_, v8::Value>,
    pseudo: Option<&str>,
    prop: &str,
    underlying: &str,
    snapshot: Local<'_, v8::Object>,
) -> Option<String> {
    if !prop.starts_with("--")
        && crate::realm_state::with_active_realm_ref(scope, |st| !st.has_waapi_or_reg_props.get())
            .unwrap_or(false)
    {
        return None;
    }
    let el = Local::<v8::Object>::try_from(el_val).ok()?;
    if pseudo.is_none() {
        flush_transitions_for_el(scope, global, el, Some(snapshot));
    }
    let sampled = sample_waapi_prop(scope, global, el, pseudo, prop, underlying);
    if pseudo.is_none() {
        let final_v = sampled.as_deref().unwrap_or(underlying);
        seed_before_prop(scope, global, el, prop, final_v);
    }
    sampled
}
