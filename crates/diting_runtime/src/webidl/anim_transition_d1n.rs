//! Phase D1n-3a: Native CSS transition lifecycle watcher (`animation_lifecycle.js` part 2).
//!
//! Tracks `opacity`/`color`/`background-color`/`transform` computed-style diffs across
//! mutation batches, notifies Rust via `_dom("add_css_transition", ...)`, and dispatches
//! `transitionrun`/`transitionstart`/`transitionend`/`transitioncancel`.

use super::anim_lifecycle_d1n::{
    anim_node_in_subtree, date_now, mutation_epoch, node_in_document, read_state, st_bool, st_f64,
    st_i32, st_map, st_obj, st_set, st_set_bool, st_set_f64, st_set_i32, ST_ANIM_CSSOM_GEN,
    ST_ANIM_CSS_HAS_SHEET, ST_ANIM_CSS_POSSIBLE, ST_ANIM_CSS_PROBE_EPOCH, ST_ANIM_CSS_SHEET_EPOCH,
    ST_ANIM_CSS_TRANSITION, ST_ANIM_SEL, ST_ANIM_SEL_ADOPTED_SIG, ST_ANIM_SEL_CSSOM_GEN,
    ST_ANIM_SEL_EPOCH, ST_ANIM_SEL_SHEET_EPOCH, ST_ANIM_SEL_SIG, ST_TRANS_LAST, ST_TRANS_PENDING,
    ST_TRANS_SEL, ST_TRANS_TRACKED,
};
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use crate::dom_host::with_dom_host;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local};

const TRANS_WATCHED: [&str; 4] = ["opacity", "color", "background-color", "transform"];

pub(crate) fn anim_transition_external_refs() -> [RawCb; 4] {
    [
        cb_cancel_transitions,
        cb_schedule_transition,
        cb_trans_start_timer,
        cb_trans_end_timer,
    ]
}

fn dispatch_transition_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
    prop: &str,
    elapsed: f64,
) {
    v8::tc_scope!(let tc, scope);
    let Some(ctor) = get_prop(tc, global, "TransitionEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(tc);
    let t = v8::Boolean::new(tc, true);
    set_prop(tc, init, "bubbles", t.into());
    set_prop(tc, init, "composed", t.into());
    let pv = v8_str(tc, prop);
    set_prop(tc, init, "propertyName", pv.into());
    let ev_num = v8::Number::new(tc, elapsed);
    set_prop(tc, init, "elapsedTime", ev_num.into());
    let empty = v8_str(tc, "");
    set_prop(tc, init, "pseudoElement", empty.into());
    let tv = v8_str(tc, ev_type);
    if let Some(ev) = ctor.new_instance(tc, &[tv.into(), init.into()]) {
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
    let Some(timers) =
        get_prop(scope, tr, "timers").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let Some(tracked) = st_map(scope, state, ST_TRANS_TRACKED) else {
        return;
    };
    let Some(nid) = get_prop(scope, el, "_nid") else {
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
    let nv = v8::Number::new(scope, now);
    set_prop(scope, t, "startWall", nv.into());
    dispatch_transition_event(scope, global, el, "transitionstart", prop, 0.0);
}

unsafe extern "C" fn cb_trans_start_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let (Some(state), Some(el), Some(tr), Some(t)) = (
        cfg.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        cfg.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        cfg.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        cfg.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let prop = cfg
        .get_index(scope, 5)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    fire_trans_start(scope, global, state, el, tr, t, &prop);
}

unsafe extern "C" fn cb_trans_end_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let (Some(state), Some(el), Some(tr), Some(timers), Some(t)) = (
        cfg.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        cfg.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        cfg.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        cfg.get_index(scope, 3)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        cfg.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let prop = cfg
        .get_index(scope, 5)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let duration = cfg
        .get_index(scope, 6)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let Some(tracked) = st_map(scope, state, ST_TRANS_TRACKED) else {
        return;
    };
    let Some(nid) = get_prop(scope, el, "_nid") else {
        return;
    };
    if !tracked
        .get(scope, nid)
        .is_some_and(|v| v.strict_equals(tr.into()))
    {
        return;
    }
    let pk = v8_str(scope, &prop);
    if !timers
        .get(scope, pk.into())
        .is_some_and(|v| v.strict_equals(t.into()))
    {
        return;
    }
    let _ = timers.delete(scope, pk.into());
    if timers.size() == 0 {
        let _ = tracked.delete(scope, nid);
    }
    if !node_in_document(scope, global, el.into()) {
        return;
    }
    dispatch_transition_event(scope, global, el, "transitionend", &prop, duration);
}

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
    let Some(nid) = get_prop(scope, el, "_nid") else {
        return;
    };
    let (tr, timers) = if let Some(existing) = tracked
        .get(scope, nid)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let tm = get_prop(scope, existing, "timers")
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
            .unwrap_or_else(|| v8::Map::new(scope));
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
    if let Some(old) = timers
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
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
    let _ = timers.set(scope, pk.into(), t.into());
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

pub(super) fn transition_check_one(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
) {
    if get_prop(scope, el, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1) {
        return;
    }
    let Some(nid) = get_prop(scope, el, "_nid").filter(|v| !v.is_null_or_undefined()) else {
        return;
    };
    if !node_in_document(scope, global, el.into()) {
        return;
    }
    let Some(tlast) = st_obj(scope, state, ST_TRANS_LAST) else {
        return;
    };
    let Some(ttracked) = st_map(scope, state, ST_TRANS_TRACKED) else {
        return;
    };
    let has_last =
        call_method(scope, tlast, "has", &[el.into()]).is_some_and(|v| v.boolean_value(scope));
    let has_tracked = ttracked.has(scope, nid).unwrap_or(false);
    if !has_last && !has_tracked && anim_cannot_animate(scope, global, state, el, true) {
        return;
    }
    let snap = {
        v8::tc_scope!(let tc, scope);
        call_global(tc, global, "getComputedStyle", &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let Some(snap) = snap else {
        return;
    };
    let read_prop = |s: &mut v8::PinScope<'_, '_>, prop: &str| -> String {
        let pv = v8_str(s, prop);
        call_method(s, snap, "getPropertyValue", &[pv.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(s))
            .unwrap_or_default()
    };
    let now_obj = v8::Object::new(scope);
    let mut now_vals: [String; 4] = Default::default();
    for (idx, &p) in TRANS_WATCHED.iter().enumerate() {
        let v = read_prop(scope, p);
        let sv = v8_str(scope, &v);
        set_prop(scope, now_obj, p, sv.into());
        now_vals[idx] = v;
    }
    if let Some(prev) =
        wm_get(scope, tlast, el.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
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
            let nid_str = nid.to_rust_string_lossy(scope);
            for (idx, &p) in TRANS_WATCHED.iter().enumerate() {
                let prev_v = get_prop(scope, prev, p)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if now_vals[idx] == prev_v {
                    continue;
                }
                let k = props
                    .iter()
                    .position(|x| x == p)
                    .or_else(|| props.iter().position(|x| x == "all"));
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
                let payload = v8::Object::new(scope);
                let pv = v8_str(scope, p);
                set_prop(scope, payload, "prop", pv.into());
                let fv = v8_str(scope, &prev_v);
                set_prop(scope, payload, "from", fv.into());
                let tv = v8_str(scope, &now_vals[idx]);
                set_prop(scope, payload, "to", tv.into());
                let dmv = v8::Number::new(scope, duration * 1000.0);
                set_prop(scope, payload, "duration", dmv.into());
                let lmv = v8::Number::new(scope, delay * 1000.0);
                set_prop(scope, payload, "delay", lmv.into());
                let ev = v8_str(scope, easing);
                set_prop(scope, payload, "easing", ev.into());
                let ok = {
                    v8::tc_scope!(let tc, scope);
                    if let Some(json) = v8::json::stringify(tc, payload.into()) {
                        let cmd = v8_str(tc, "add_css_transition");
                        let nsv = v8_str(tc, &nid_str);
                        let _ =
                            call_global(tc, global, "_dom", &[cmd.into(), nsv.into(), json.into()]);
                        !tc.has_caught()
                    } else {
                        false
                    }
                };
                if !ok {
                    continue;
                }
                arm_transition_events(scope, global, state, el, p, duration, delay);
            }
        }
    }
    wm_set(scope, tlast, el.into(), now_obj.into());
}

pub(super) fn cancel_transitions_in_subtree(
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
        && !super::domcore_node_d2::is_element_proto_fast(scope, global, root)
        && get_prop(scope, root, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1)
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
        let (Some(nid), Some(tr)) = (
            nid,
            tr_v.and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) else {
            continue;
        };
        let Some(el) =
            get_prop(scope, tr, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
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
        if let Some(timers) =
            get_prop(scope, tr, "timers").and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let tflat = timers.as_array(scope);
            let tlen = tflat.length();
            let mut j = 0u32;
            while j + 1 < tlen {
                let prop = tflat
                    .get_index(scope, j)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let tv = tflat
                    .get_index(scope, j + 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
}

pub(super) unsafe extern "C" fn cb_cancel_transitions(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(root) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let scan_set = Local::<v8::Object>::try_from(args.get(1)).ok();
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    cancel_transitions_in_subtree(scope, global, state, root, scan_set, false);
}

pub(super) unsafe extern "C" fn cb_schedule_transition(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    if get_prop(scope, el, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    if let Some(tp) = st_set(scope, state, ST_TRANS_PENDING) {
        let _ = tp.add(scope, el.into());
    }
}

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

pub(super) use super::v8_util::parse_js_float_prefix as js_parse_float;

pub(super) fn css_seconds(raw: &str) -> f64 {
    let s = raw.trim();
    let n = js_parse_float(s);
    if n.is_nan() {
        return 0.0;
    }
    if s.ends_with("ms") {
        n / 1000.0
    } else {
        n
    }
}

pub(super) fn contains_ascii_ci(hay: &str, needle: &str) -> bool {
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
/// - Reads `doc._adoptedStyleSheets` directly when present (zero getter/Proxy overhead).
/// - When absent and `adoptedStyleSheets` is not an own property on `doc`, no sheets have
///   ever been adopted on this `Document`, so returns `None` without allocating `_adoptedProxy`.
/// - Falls back to own `doc.adoptedStyleSheets` (e.g., standalone mock documents).
fn adopted_sheets_obj_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(arr) = get_prop(scope, doc, "_adoptedStyleSheets")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        return Some(arr.into());
    }
    let ak = v8_str(scope, "adoptedStyleSheets");
    if doc.has_own_property(scope, ak.into()).unwrap_or(false) {
        return doc
            .get(scope, ak.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    None
}

fn adopted_sheets_len_fast(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) -> u32 {
    let Some(adopted) = adopted_sheets_obj_fast(scope, doc) else {
        return 0;
    };
    if let Ok(arr) = Local::<v8::Array>::try_from(adopted) {
        return arr.length();
    }
    get_prop(scope, adopted, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
}

/// Fast O(adoptedStyleSheets.length) signature for `document.adoptedStyleSheets`.
/// Returns `0` in O(1) with zero allocations when empty (99% of pages); returns a
/// non-zero 53-bit exact-f64 hash encoding length, sheet identities, rule counts,
/// and disabled flags when non-empty.
fn adopted_sig_fast(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) -> u64 {
    let Some(adopted) = adopted_sheets_obj_fast(scope, doc) else {
        return 0;
    };
    let alen = if let Ok(arr) = Local::<v8::Array>::try_from(adopted) {
        arr.length()
    } else {
        get_prop(scope, adopted, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
    };
    if alen == 0 {
        return 0;
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(alen);
    for i in 0..alen.min(4_096) {
        if let Some(sh) = adopted
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let id_hash = u64::from(sh.get_identity_hash().get() as u32);
            let rlen = get_prop(scope, sh, "_rules")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .map_or(0, |a| u64::from(a.length()));
            let dis =
                u64::from(get_prop(scope, sh, "disabled").is_some_and(|v| v.boolean_value(scope)));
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
    if let Ok(s) = Local::<v8::String>::try_from(v) {
        if s.length() == 0 {
            return Some(String::new());
        }
    }
    Some(v.to_rust_string_lossy(scope))
}

pub(super) fn animation_css_gate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
) -> bool {
    let epoch = mutation_epoch(scope, global);
    if let Some((sheet_ep, has_inline)) =
        with_dom_host(scope, |h| (h.stylesheet_epoch(), h.has_inline_style()))
    {
        let possible = if has_inline {
            true
        } else {
            v8::tc_scope!(let tc, scope);
            if let Some(doc) =
                get_prop(tc, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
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

    // Fallback when DomHost is absent (standalone runtime tests / snapshot bake).
    if st_f64(scope, state, ST_ANIM_CSS_PROBE_EPOCH) == epoch {
        return st_bool(scope, state, ST_ANIM_CSS_POSSIBLE);
    }
    let was = st_bool(scope, state, ST_ANIM_CSS_POSSIBLE);
    st_set_f64(scope, state, ST_ANIM_CSS_PROBE_EPOCH, epoch);
    let possible = {
        v8::tc_scope!(let tc, scope);
        if let Some(doc) =
            get_prop(tc, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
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
    let len = get_prop(scope, rules, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(65_536);
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        let Some(r) = rules
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let rtype = get_prop(scope, r, "type")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if rtype == 1 {
            let text = get_prop(scope, r, "style")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
        } else if let Some(sub) =
            get_prop(scope, r, "cssRules").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            collect_rule_selectors_depth(scope, probe_el, sub, sels, tsels, depth + 1);
        }
    }
}

pub(super) fn doc_has_inline_style(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    if let Some(has) = with_dom_host(scope, |h| h.has_inline_style()) {
        return has;
    }
    v8::tc_scope!(let tc, scope);
    let Some(doc) =
        get_prop(tc, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
        let probe_el = call_method(tc, doc, "createElement", &[div_tag.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let (Some(probe_el), Some(sheets)) = (
            probe_el,
            get_prop(tc, doc, "styleSheets").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            let slen = get_prop(tc, sheets, "length")
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            let mut ok = true;
            for i in 0..slen {
                let Some(sh) = sheets
                    .get_index(tc, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    continue;
                };
                let rules_opt = {
                    v8::tc_scope!(let tc2, tc);
                    let r = get_prop(tc2, sh, "cssRules");
                    if tc2.has_caught() {
                        None
                    } else {
                        Some(r)
                    }
                };
                let Some(r_inner) = rules_opt else {
                    ok = false;
                    break;
                };
                if let Some(rules) = r_inner.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
                    collect_rule_selectors(tc, probe_el, rules, &mut sels, &mut tsels);
                }
            }
            if ok {
                if let Some(adopted) = adopted_sheets_obj_fast(tc, doc) {
                    let alen = get_prop(tc, adopted, "length")
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    for i in 0..alen {
                        let Some(sh) = adopted
                            .get_index(tc, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        else {
                            continue;
                        };
                        if let Some(rules) = get_prop(tc, sh, "cssRules")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            collect_rule_selectors(tc, probe_el, rules, &mut sels, &mut tsels);
                        }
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

pub(super) fn anim_candidate_selector(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    trans: bool,
) -> Option<String> {
    let pick_idx = if trans { ST_TRANS_SEL } else { ST_ANIM_SEL };
    let gen = st_i32(scope, state, ST_ANIM_CSSOM_GEN);

    // Fast path when DomHost is installed: validate cache in O(1) against
    // (stylesheet_epoch, cssom_gen, adopted_sig_fast) with ZERO querySelectorAll,
    // ZERO <style>.textContent copy, and ZERO cssRules traversal on normal DOM edits.
    if let Some(sheet_ep) = with_dom_host(scope, |h| h.stylesheet_epoch()) {
        let Some(doc) =
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
            && st_i32(scope, state, ST_ANIM_SEL_CSSOM_GEN) == gen
            && st_f64(scope, state, ST_ANIM_SEL_ADOPTED_SIG) == adopted_sig
        {
            return read_cached_selector(scope, state, pick_idx);
        }
        st_set_f64(scope, state, ST_ANIM_SEL_SHEET_EPOCH, sheet_ep_f);
        st_set_i32(scope, state, ST_ANIM_SEL_CSSOM_GEN, gen);
        st_set_f64(scope, state, ST_ANIM_SEL_ADOPTED_SIG, adopted_sig);
        if gen == 0 && adopted_sig == 0.0 {
            if let Some(Some((anim_joined, trans_joined))) =
                with_dom_host(scope, |h| h.anim_candidate_selectors())
            {
                let av = v8_str(scope, &anim_joined);
                let tv = v8_str(scope, &trans_joined);
                state.set_index(scope, ST_ANIM_SEL, av.into());
                state.set_index(scope, ST_TRANS_SEL, tv.into());
                return Some(if trans { trans_joined } else { anim_joined });
            }
        }
        return rebuild_anim_candidate_selectors(scope, doc, state, trans);
    }

    // Fallback when DomHost is absent (standalone runtime tests / snapshot bake).
    let epoch = mutation_epoch(scope, global);
    if st_f64(scope, state, ST_ANIM_SEL_EPOCH) == epoch
        && st_i32(scope, state, ST_ANIM_SEL_CSSOM_GEN) == gen
    {
        return read_cached_selector(scope, state, pick_idx);
    }
    st_set_f64(scope, state, ST_ANIM_SEL_EPOCH, epoch);
    st_set_i32(scope, state, ST_ANIM_SEL_CSSOM_GEN, gen);
    let mut sig = gen.to_string();
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        let null_v: Local<v8::Value> = v8::null(scope).into();
        state.set_index(scope, ST_ANIM_SEL_SIG, null_v);
        state.set_index(scope, ST_ANIM_SEL, null_v);
        state.set_index(scope, ST_TRANS_SEL, null_v);
        return None;
    };
    let sig_ok = {
        v8::tc_scope!(let tc, scope);
        let q = v8_str(tc, "style, link[rel~=\"stylesheet\"]");
        if let Some(list) = call_method(tc, doc, "querySelectorAll", &[q.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(tc, list, "length")
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(n) = list
                    .get_index(tc, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let tag = get_prop(tc, n, "tagName")
                        .map(|v| v.to_rust_string_lossy(tc))
                        .unwrap_or_default();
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
                let alen = get_prop(tc, adopted, "length")
                    .and_then(|v| v.uint32_value(tc))
                    .unwrap_or(0);
                if alen > 0 {
                    sig.push_str("|a");
                    sig.push_str(&alen.to_string());
                    for i in 0..alen {
                        if let Some(sh) = adopted
                            .get_index(tc, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let rlen = get_prop(tc, sh, "_rules")
                                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                                .map(|a| a.length())
                                .unwrap_or(0);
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

pub(super) fn anim_cannot_animate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    trans: bool,
) -> bool {
    let Some(sel) = anim_candidate_selector(scope, global, state, trans) else {
        return false;
    };
    if with_dom_host(scope, |h| h.has_inline_style()).unwrap_or(true) {
        let sk = v8_str(scope, "style");
        if let Some(inline) = call_method(scope, el, "getAttribute", &[sk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
        {
            if !inline.is_empty()
                && contains_ascii_ci(&inline, if trans { "transition" } else { "animation" })
            {
                return false;
            }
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
