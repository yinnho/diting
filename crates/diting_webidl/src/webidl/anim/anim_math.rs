//! Web Animations easing, EffectTiming math, and Keyframe normalization (Phase C3c-3).

use crate::webidl::core::convert::{dom_string, fail};
use crate::webidl::core::v8_util::{as_arr, as_fn, as_obj, idx_obj, idx_str_lossy, istr};
use crate::webidl::core::value_families::call_method;
use v8::Local;

pub(crate) fn dbl(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<f64> {
    if v.is_symbol() {
        fail(
            scope,
            "Cannot convert a Symbol value to a number",
            Some(prefix),
        );
        return None;
    }
    let n = v.number_value(scope)?;
    if !n.is_finite() {
        fail(
            scope,
            "The provided double value is non-finite.",
            Some(prefix),
        );
        return None;
    }
    Some(n)
}

pub(crate) fn valid_easing(raw: &str) -> bool {
    let s = raw.trim();
    if matches!(
        s,
        "linear" | "ease" | "ease-in" | "ease-out" | "ease-in-out" | "step-start" | "step-end"
    ) {
        return true;
    }
    if let Some(inner) = s
        .strip_prefix("cubic-bezier(")
        .and_then(|r| r.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 4 {
            let nums: Option<Vec<f64>> =
                parts.iter().map(|p| p.trim().parse::<f64>().ok()).collect();
            if let Some(a) = nums {
                return a.iter().all(|x| x.is_finite())
                    && a[0] >= 0.0
                    && a[0] <= 1.0
                    && a[2] >= 0.0
                    && a[2] <= 1.0;
            }
        }
        return false;
    }
    if let Some(inner) = s.strip_prefix("steps(").and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if parts.len() == 1 || parts.len() == 2 {
            let n_str = parts[0].trim();
            let Some(n_val) = (!n_str.is_empty() && n_str.bytes().all(|b| b.is_ascii_digit()))
                .then(|| n_str.parse::<u32>().ok())
                .flatten()
            else {
                return false;
            };
            let pos = if parts.len() == 2 {
                parts[1].trim()
            } else {
                "end"
            };
            let pos_ok = matches!(
                pos,
                "start" | "end" | "jump-start" | "jump-end" | "jump-none" | "jump-both"
            );
            let min_steps = if pos == "jump-none" { 2 } else { 1 };
            return pos_ok && n_val >= min_steps;
        }
        return false;
    }
    if let Some(inner) = s.strip_prefix("linear(").and_then(|r| r.strip_suffix(')')) {
        return !inner.is_empty();
    }
    false
}

fn bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    if x >= 1.0 {
        return 1.0;
    }
    let cx = 3.0 * x1;
    let bx = 3.0 * (x2 - x1) - cx;
    let ax = 1.0 - cx - bx;
    let cy = 3.0 * y1;
    let by = 3.0 * (y2 - y1) - cy;
    let ay = 1.0 - cy - by;
    let sample_x = |t: f64| ((ax * t + bx) * t + cx) * t;
    let sample_dx = |t: f64| (3.0 * ax * t + 2.0 * bx) * t + cx;
    let mut t = x;
    let mut converged = false;
    for _ in 0..8 {
        let e = sample_x(t) - x;
        if e.abs() < 1e-7 {
            converged = (0.0..=1.0).contains(&t);
            break;
        }
        let d = sample_dx(t);
        if d.abs() < 1e-6 {
            break;
        }
        t -= e / d;
    }
    if !converged {
        let mut lo = 0.0;
        let mut hi = 1.0;
        t = x;
        for _ in 0..64 {
            let e = sample_x(t) - x;
            if e.abs() < 1e-7 || (hi - lo) < 1e-12 {
                break;
            }
            if e < 0.0 {
                lo = t;
            } else {
                hi = t;
            }
            t = 0.5 * (lo + hi);
        }
    }
    ((ay * t + by) * t + cy) * t
}

pub(crate) fn ease(raw: &str, x: f64) -> f64 {
    let s = raw.trim();
    if s == "linear" || s.starts_with("linear(") {
        return x;
    }
    match s {
        "ease" => return bezier(0.25, 0.1, 0.25, 1.0, x),
        "ease-in" => return bezier(0.42, 0.0, 1.0, 1.0, x),
        "ease-out" => return bezier(0.0, 0.0, 0.58, 1.0, x),
        "ease-in-out" => return bezier(0.42, 0.0, 0.58, 1.0, x),
        "step-start" => return if x <= 0.0 { 0.0 } else { 1.0 },
        "step-end" => return if x >= 1.0 { 1.0 } else { 0.0 },
        _ => {}
    }
    if let Some(inner) = s
        .strip_prefix("cubic-bezier(")
        .and_then(|r| r.strip_suffix(')'))
    {
        let a: Vec<f64> = inner
            .split(',')
            .filter_map(|p| p.trim().parse::<f64>().ok())
            .collect();
        if a.len() == 4 {
            return bezier(a[0], a[1], a[2], a[3], x);
        }
    }
    if let Some(inner) = s.strip_prefix("steps(").and_then(|r| r.strip_suffix(')')) {
        let parts: Vec<&str> = inner.split(',').collect();
        if let Ok(n) = parts[0].trim().parse::<f64>() {
            let pos = parts.get(1).map(|p| p.trim()).unwrap_or("end");
            let mut k = (x * n).floor();
            if matches!(pos, "start" | "jump-start" | "jump-both") {
                k += 1.0;
            }
            let steps = match pos {
                "jump-both" => n + 1.0,
                "jump-none" => n - 1.0,
                _ => n,
            };
            let v = if steps == 0.0 { 0.0 } else { k / steps };
            return v.clamp(0.0, 1.0);
        }
    }
    x
}

// ---------------------------------------------------------------------------
// EffectTiming
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct Timing {
    pub delay: f64,
    pub direction: String,
    pub duration_auto: bool,
    pub duration: f64,
    pub easing: String,
    pub end_delay: f64,
    pub fill: String,
    pub iteration_start: f64,
    pub iterations: f64,
}

impl Timing {
    pub(crate) fn default_timing() -> Self {
        Self {
            delay: 0.0,
            direction: "normal".to_string(),
            duration_auto: true,
            duration: 0.0,
            easing: "linear".to_string(),
            end_delay: 0.0,
            fill: "auto".to_string(),
            iteration_start: 0.0,
            iterations: 1.0,
        }
    }

    pub(crate) fn to_js<'s>(&self, scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Object> {
        let o = v8::Object::new(scope);
        let set_n = |sc: &mut v8::PinScope<'_, '_>, k: &str, v: f64| {
            let ks = v8::String::new(sc, k).unwrap();
            let nv: Local<v8::Value> = v8::Number::new(sc, v).into();
            o.set(sc, ks.into(), nv);
        };
        let set_s = |sc: &mut v8::PinScope<'_, '_>, k: &str, v: &str| {
            let ks = v8::String::new(sc, k).unwrap();
            let sv: Local<v8::Value> = v8::String::new(sc, v).unwrap().into();
            o.set(sc, ks.into(), sv);
        };
        set_n(scope, "delay", self.delay);
        set_s(scope, "direction", &self.direction);
        if self.duration_auto {
            set_s(scope, "duration", "auto");
        } else {
            set_n(scope, "duration", self.duration);
        }
        set_s(scope, "easing", &self.easing);
        set_n(scope, "endDelay", self.end_delay);
        set_s(scope, "fill", &self.fill);
        set_n(scope, "iterationStart", self.iteration_start);
        set_n(scope, "iterations", self.iterations);
        o
    }

    pub(crate) fn from_js(scope: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>) -> Self {
        let get_n = |sc: &mut v8::PinScope<'_, '_>, k: &str, def: f64| {
            let ks = v8::String::new(sc, k).unwrap();
            o.get(sc, ks.into())
                .and_then(|v| v.number_value(sc))
                .unwrap_or(def)
        };
        let get_s = |sc: &mut v8::PinScope<'_, '_>, k: &str, def: &str| {
            let ks = v8::String::new(sc, k).unwrap();
            o.get(sc, ks.into())
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(sc))
                .unwrap_or_else(|| def.to_string())
        };
        let dk = istr(scope, b"duration");
        let (duration_auto, duration) = match o.get(scope, dk.into()) {
            Some(v) if v.is_string() => (true, 0.0),
            Some(v) => (false, v.number_value(scope).unwrap_or(0.0)),
            None => (true, 0.0),
        };
        Self {
            delay: get_n(scope, "delay", 0.0),
            direction: get_s(scope, "direction", "normal"),
            duration_auto,
            duration,
            easing: get_s(scope, "easing", "linear"),
            end_delay: get_n(scope, "endDelay", 0.0),
            fill: get_s(scope, "fill", "auto"),
            iteration_start: get_n(scope, "iterationStart", 0.0),
            iterations: get_n(scope, "iterations", 1.0),
        }
    }
}

fn check_duration(
    scope: &mut v8::PinScope<'_, '_>,
    t: &mut Timing,
    v: Local<v8::Value>,
    pre: &str,
) -> bool {
    if v.is_string() {
        if v.to_rust_string_lossy(scope) == "auto" {
            t.duration_auto = true;
            t.duration = 0.0;
            return true;
        }
        fail(scope, "duration must be non-negative or auto", Some(pre));
        return false;
    }
    let n = v.number_value(scope).unwrap_or(f64::NAN);
    if n.is_nan() || n < 0.0 {
        fail(scope, "duration must be non-negative or auto", Some(pre));
        return false;
    }
    t.duration_auto = false;
    t.duration = n;
    true
}

pub(crate) fn parse_timing(
    scope: &mut v8::PinScope<'_, '_>,
    src: Local<v8::Value>,
    base: &Timing,
    pre: &str,
    dict_name: &str,
) -> Option<Timing> {
    let mut t = base.clone();
    if src.is_null_or_undefined() {
        return Some(t);
    }
    if src.is_number() || src.is_string() || src.is_boolean() {
        let n = src.number_value(scope).unwrap_or(f64::NAN);
        let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
        if !check_duration(scope, &mut t, nv, pre) {
            return None;
        }
        return Some(t);
    }
    let Some(o) = as_obj(src) else {
        return Some(t);
    };
    fn get<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        o: Local<'_, v8::Object>,
        k: &str,
    ) -> Option<Local<'s, v8::Value>> {
        let ks = v8::String::new(sc, k).unwrap();
        o.get(sc, ks.into())
    }
    let v = get(scope, o, "delay")?;
    if !v.is_undefined() {
        t.delay = dbl(
            scope,
            v,
            &format!("{pre}: Failed to read the 'delay' property from '{dict_name}'"),
        )?;
    }
    let v = get(scope, o, "direction")?;
    if !v.is_undefined() {
        let rd = format!("{pre}: Failed to read the 'direction' property from '{dict_name}'");
        let s = dom_string(scope, v, &rd)?;
        if !matches!(
            s.as_str(),
            "normal" | "reverse" | "alternate" | "alternate-reverse"
        ) {
            fail(
                scope,
                &format!(
                    "The provided value '{s}' is not a valid enum value of type PlaybackDirection."
                ),
                Some(&rd),
            );
            return None;
        }
        t.direction = s;
    }
    let v = get(scope, o, "duration")?;
    if !v.is_undefined() && !check_duration(scope, &mut t, v, pre) {
        return None;
    }
    let v = get(scope, o, "easing")?;
    if !v.is_undefined() {
        let rd = format!("{pre}: Failed to read the 'easing' property from '{dict_name}'");
        let s = dom_string(scope, v, &rd)?;
        if !valid_easing(&s) {
            fail(
                scope,
                &format!("'{s}' is not a valid value for easing"),
                Some(pre),
            );
            return None;
        }
        t.easing = s;
    }
    let v = get(scope, o, "endDelay")?;
    if !v.is_undefined() {
        let rd = format!("{pre}: Failed to read the 'endDelay' property from '{dict_name}'");
        t.end_delay = dbl(scope, v, &rd)?;
    }
    let v = get(scope, o, "fill")?;
    if !v.is_undefined() {
        let rd = format!("{pre}: Failed to read the 'fill' property from '{dict_name}'");
        let s = dom_string(scope, v, &rd)?;
        if !matches!(
            s.as_str(),
            "none" | "forwards" | "backwards" | "both" | "auto"
        ) {
            fail(
                scope,
                &format!("The provided value '{s}' is not a valid enum value of type FillMode."),
                Some(&rd),
            );
            return None;
        }
        t.fill = s;
    }
    let v = get(scope, o, "iterationStart")?;
    if !v.is_undefined() {
        let n = v.number_value(scope)?;
        if n.is_nan() || n < 0.0 {
            fail(scope, "iterationStart must be non-negative", Some(pre));
            return None;
        }
        t.iteration_start = n;
    }
    let v = get(scope, o, "iterations")?;
    if !v.is_undefined() {
        let n = v.number_value(scope)?;
        if n.is_nan() || n < 0.0 {
            fail(scope, "iterationCount must be non-negative", Some(pre));
            return None;
        }
        t.iterations = n;
    }
    Some(t)
}

/// Returns `(active_duration_ms, end_time_ms)` matching Chrome's seconds-scaled arithmetic.
pub(crate) fn ends_of(t: &Timing) -> (f64, f64) {
    let dur = if t.duration_auto { 0.0 } else { t.duration };
    let delay = t.delay / 1000.0;
    let dur_s = dur / 1000.0;
    let end = t.end_delay / 1000.0;
    let active_s = if dur_s == 0.0 || t.iterations == 0.0 {
        0.0
    } else {
        dur_s * t.iterations
    };
    (
        active_s * 1000.0,
        (delay + active_s + end).max(0.0) * 1000.0,
    )
}

pub(crate) fn compute_timing_progress(
    t: &Timing,
    local: Option<f64>,
    rate: f64,
) -> (Option<f64>, Option<f64>) {
    let Some(local) = local else {
        return (None, None);
    };
    let dur = if t.duration_auto { 0.0 } else { t.duration };
    let (e_active, e_end) = ends_of(t);
    let before = t.delay.min(e_end).max(0.0);
    let after = (t.delay + e_active).min(e_end).max(0.0);
    let backwards = rate < 0.0;
    let phase = if local < before || (backwards && local == before) {
        0 // before
    } else if local > after || (!backwards && local == after) {
        2 // after
    } else {
        1 // active
    };
    let fill = if t.fill == "auto" {
        "none"
    } else {
        t.fill.as_str()
    };
    let active = match phase {
        0 => (fill == "backwards" || fill == "both").then(|| (local - t.delay).max(0.0)),
        1 => Some(local - t.delay),
        _ => {
            (fill == "forwards" || fill == "both").then(|| (local - t.delay).min(e_active).max(0.0))
        }
    };
    let Some(active) = active else {
        return (None, None);
    };
    let overall = if dur == 0.0 {
        if phase == 0 {
            0.0
        } else {
            t.iterations
        }
    } else {
        active / dur
    };
    let ov = if overall.is_finite() {
        overall + t.iteration_start
    } else {
        overall
    };
    let mut simple = if ov.is_finite() {
        ov % 1.0
    } else {
        t.iteration_start % 1.0
    };
    if simple == 0.0 && (phase == 1 || phase == 2) && active == e_active && t.iterations != 0.0 {
        simple = 1.0;
    }
    let iter = if phase == 2 && t.iterations.is_infinite() {
        f64::INFINITY
    } else if simple == 1.0 {
        ov.floor() - 1.0
    } else {
        ov.floor()
    };
    let rev = t.direction == "reverse"
        || (t.direction == "alternate" && (iter % 2.0) == 1.0)
        || (t.direction == "alternate-reverse" && (iter % 2.0) == 0.0);
    let directed = if rev { 1.0 - simple } else { simple };
    let prog = ease(&t.easing, directed);
    (Some(iter), Some(prog))
}

pub(crate) fn compute_timing_js<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    t: &Timing,
    local: Option<f64>,
    rate: f64,
) -> Local<'s, v8::Object> {
    let dur = if t.duration_auto { 0.0 } else { t.duration };
    let (e_active, e_end) = ends_of(t);
    let (iter, prog) = compute_timing_progress(t, local, rate);
    let out = t.to_js(scope);
    let set_v = |sc: &mut v8::PinScope<'_, '_>, k: &str, v: Local<v8::Value>| {
        let ks = v8::String::new(sc, k).unwrap();
        out.set(sc, ks.into(), v);
    };
    let dur_v: Local<v8::Value> = v8::Number::new(scope, dur).into();
    set_v(scope, "duration", dur_v);
    let fill_s = if t.fill == "auto" {
        "none"
    } else {
        t.fill.as_str()
    };
    let fv: Local<v8::Value> = v8::String::new(scope, fill_s).unwrap().into();
    set_v(scope, "fill", fv);
    let av: Local<v8::Value> = v8::Number::new(scope, e_active).into();
    set_v(scope, "activeDuration", av);
    let iv: Local<v8::Value> = match iter {
        Some(n) => v8::Number::new(scope, n).into(),
        None => v8::null(scope).into(),
    };
    set_v(scope, "currentIteration", iv);
    let ev: Local<v8::Value> = v8::Number::new(scope, e_end).into();
    set_v(scope, "endTime", ev);
    let lv: Local<v8::Value> = match local {
        Some(n) => v8::Number::new(scope, n).into(),
        None => v8::null(scope).into(),
    };
    set_v(scope, "localTime", lv);
    let pv: Local<v8::Value> = match prog {
        Some(n) => v8::Number::new(scope, n).into(),
        None => v8::null(scope).into(),
    };
    set_v(scope, "progress", pv);
    out
}

// ---------------------------------------------------------------------------
// Keyframe parsing & interpolation
// ---------------------------------------------------------------------------

fn obj_check(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    pre: &str,
    param: usize,
) -> bool {
    if v.is_null() || (!v.is_object() && !v.is_function()) {
        fail(
            scope,
            &format!("parameter {param} is not of type 'object'."),
            Some(pre),
        );
        return false;
    }
    true
}

fn kf_composite_enum(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    pre: &str,
    dict: &str,
) -> Option<String> {
    let s = dom_string(scope, v, pre)?;
    if !matches!(s.as_str(), "replace" | "add" | "accumulate" | "auto") {
        fail(
            scope,
            &format!(
                "The provided value '{s}' is not a valid enum value of type CompositeOperationOrAuto."
            ),
            Some(&format!(
                "{pre}: Failed to read the 'composite' property from '{dict}'"
            )),
        );
        return None;
    }
    Some(s)
}

fn kf_easing(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, pre: &str) -> Option<String> {
    let s = dom_string(scope, v, pre)?;
    if !valid_easing(&s) {
        fail(
            scope,
            &format!("'{s}' is not a valid value for easing"),
            Some(pre),
        );
        return None;
    }
    Some(s)
}

#[derive(Clone)]
struct KfEntry {
    props: Vec<(String, String)>,
    offset: Option<f64>,
    easing: String,
    composite: String,
    computed: f64,
}

fn kf_entries_to_js<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    list: &[KfEntry],
) -> Local<'s, v8::Array> {
    let arr = v8::Array::new(scope, list.len() as i32);
    for (i, e) in list.iter().enumerate() {
        let o = v8::Object::new(scope);
        let props = v8::Object::new(scope);
        for (pk, pv) in &e.props {
            let ks = v8::String::new(scope, pk).unwrap();
            let vs: Local<v8::Value> = v8::String::new(scope, pv).unwrap().into();
            props.set(scope, ks.into(), vs);
        }
        let pk = istr(scope, b"props");
        let ok = istr(scope, b"offset");
        let ek = istr(scope, b"easing");
        let ck = istr(scope, b"composite");
        let cpk = istr(scope, b"computed");
        o.set(scope, pk.into(), props.into());
        let ov: Local<v8::Value> = match e.offset {
            Some(n) => v8::Number::new(scope, n).into(),
            None => v8::null(scope).into(),
        };
        o.set(scope, ok.into(), ov);
        let ev: Local<v8::Value> = v8::String::new(scope, &e.easing).unwrap().into();
        o.set(scope, ek.into(), ev);
        let cv: Local<v8::Value> = v8::String::new(scope, &e.composite).unwrap().into();
        o.set(scope, ck.into(), cv);
        let cpv: Local<v8::Value> = v8::Number::new(scope, e.computed).into();
        o.set(scope, cpk.into(), cpv);
        arr.set_index(scope, i as u32, o.into());
    }
    arr
}

fn own_enum_keys(scope: &mut v8::PinScope<'_, '_>, obj: Local<v8::Object>) -> Vec<String> {
    let args = v8::GetPropertyNamesArgs {
        mode: v8::KeyCollectionMode::OwnOnly,
        property_filter: v8::PropertyFilter::ONLY_ENUMERABLE | v8::PropertyFilter::SKIP_SYMBOLS,
        index_filter: v8::IndexFilter::IncludeIndices,
        key_conversion: v8::KeyConversionMode::ConvertToString,
    };
    let Some(arr) = obj.get_own_property_names(scope, args) else {
        return Vec::new();
    };
    (0..arr.length())
        .filter_map(|i| idx_str_lossy(scope, arr, i))
        .collect()
}

fn resolve_keyframe_urls(
    scope: &mut v8::PinScope<'_, '_>,
    prop: &str,
    raw: String,
    base_uri: &mut Option<String>,
) -> String {
    if prop.starts_with("--")
        || !raw
            .as_bytes()
            .windows(4)
            .any(|w| w.eq_ignore_ascii_case(b"url("))
    {
        return raw;
    }
    let base_str = base_uri.get_or_insert_with(|| {
        let global = scope.get_current_context().global(scope);
        let dk = istr(scope, b"document");
        let bk = istr(scope, b"baseURI");
        global
            .get(scope, dk.into())
            .and_then(as_obj)
            .and_then(|d| d.get(scope, bk.into()))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    });
    let Ok(base) = url::Url::parse(base_str) else {
        return raw;
    };
    let mut out = String::with_capacity(raw.len() + 32);
    let mut rest = raw.as_str();
    while let Some(pos) = rest.to_ascii_lowercase().find("url(") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 4..];
        let Some(close) = after.find(')') else {
            out.push_str(&rest[pos..]);
            return out;
        };
        let inner = after[..close].trim();
        let unquoted = if (inner.starts_with('"') && inner.ends_with('"') && inner.len() >= 2)
            || (inner.starts_with('\'') && inner.ends_with('\'') && inner.len() >= 2)
        {
            &inner[1..inner.len() - 1]
        } else {
            inner
        };
        let resolved = if unquoted.is_empty() || unquoted.starts_with('#') {
            unquoted.to_string()
        } else if let Ok(abs) = base.join(unquoted) {
            abs.to_string()
        } else {
            unquoted.to_string()
        };
        out.push_str("url(\"");
        out.push_str(&resolved.replace('"', "\\\""));
        out.push_str("\")");
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn parse_keyframes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'_, v8::Value>,
    pre: &str,
    param: usize,
) -> Option<Local<'s, v8::Array>> {
    let mut base_uri_cache: Option<String> = None;
    if v.is_null_or_undefined() {
        return Some(v8::Array::new(scope, 0));
    }
    if !obj_check(scope, v, pre, param) {
        return None;
    }
    let vo = as_obj(v)?;
    let sym_iter: Local<v8::Value> = v8::Symbol::get_iterator(scope).into();
    let iter_prop = vo.get(scope, sym_iter)?;

    if iter_prop.is_function() {
        let iter_fn = as_fn(iter_prop)?;
        let iter_o = as_obj(iter_fn.call(scope, vo.into(), &[])?)?;
        let dk = istr(scope, b"done");
        let vk = istr(scope, b"value");
        const MAX_KEYFRAMES: usize = 16_384;
        let mut out: Vec<KfEntry> = Vec::new();
        loop {
            if (out.len() & 0x3ff) == 0 && scope.is_execution_terminating() {
                return None;
            }
            if out.len() >= MAX_KEYFRAMES {
                crate::webidl::core::convert::throw_range_error(
                    scope,
                    &format!("{pre}: Keyframe sequence length exceeds maximum supported limit."),
                );
                return None;
            }
            let step = as_obj(call_method(scope, iter_o, "next", &[])?)?;
            if step
                .get(scope, dk.into())
                .map(|x| x.boolean_value(scope))
                .unwrap_or(false)
            {
                break;
            }
            let item = step.get(scope, vk.into())?;
            if !obj_check(scope, item, pre, param) {
                return None;
            }
            let io = as_obj(item)?;
            let mut e = KfEntry {
                props: Vec::new(),
                offset: None,
                easing: "linear".to_string(),
                composite: "auto".to_string(),
                computed: 0.0,
            };
            let ck = istr(scope, b"composite");
            let cv = io.get(scope, ck.into())?;
            if !cv.is_undefined() {
                e.composite = kf_composite_enum(scope, cv, pre, "BaseKeyframe")?;
            }
            let ek = istr(scope, b"easing");
            let ev = io.get(scope, ek.into())?;
            if !ev.is_undefined() {
                e.easing = kf_easing(scope, ev, pre)?;
            }
            let ok = istr(scope, b"offset");
            let ov = io.get(scope, ok.into())?;
            if !ov.is_null_or_undefined() {
                e.offset = Some(ov.number_value(scope)?);
            }
            for k in own_enum_keys(scope, io) {
                if matches!(k.as_str(), "offset" | "easing" | "composite") {
                    continue;
                }
                let ks = v8::String::new(scope, &k).unwrap();
                let rv = io.get(scope, ks.into())?;
                let vs = dom_string(scope, rv, pre)?;
                let vs = resolve_keyframe_urls(scope, &k, vs, &mut base_uri_cache);
                e.props.push((k, vs));
            }
            out.push(e);
        }
        for e in &out {
            if let Some(off) = e.offset {
                if !(0.0..=1.0).contains(&off) {
                    fail(
                        scope,
                        "Offsets must be null or in the range [0,1].",
                        Some(pre),
                    );
                    return None;
                }
            }
        }
        let mut last = f64::NEG_INFINITY;
        for e in &out {
            if let Some(off) = e.offset {
                if off < last {
                    fail(
                        scope,
                        "Offsets must be monotonically non-decreasing.",
                        Some(pre),
                    );
                    return None;
                }
                last = off;
            }
        }
        let n = out.len();
        if n > 0 {
            out[0].computed = out[0].offset.unwrap_or(0.0);
            for e in &mut out {
                if let Some(off) = e.offset {
                    e.computed = off;
                }
            }
            if out[n - 1].offset.is_none() {
                out[n - 1].computed = 1.0;
            }
            let mut i = 0;
            while i < n {
                if out[i].offset.is_none() && i != 0 && i != n - 1 {
                    let mut j = i;
                    while j < n && out[j].offset.is_none() && j != n - 1 {
                        j += 1;
                    }
                    let lo = out[i - 1].computed;
                    let hi = out[j].computed;
                    let span = (j - i + 1) as f64;
                    for (idx, item) in out.iter_mut().enumerate().take(j).skip(i) {
                        item.computed = lo + ((hi - lo) * ((idx - i + 1) as f64)) / span;
                    }
                    i = j;
                } else {
                    i += 1;
                }
            }
        }
        return Some(kf_entries_to_js(scope, &out));
    }

    // Property-indexed keyframes
    let ck = istr(scope, b"composite");
    let cv = vo.get(scope, ck.into())?;
    let composites: Vec<String> = if cv.is_undefined() {
        Vec::new()
    } else if let Some(arr) = as_arr(cv) {
        let mut res = Vec::with_capacity((arr.length() as usize).min(4_096));
        for i in 0..arr.length() {
            if (i & 1023) == 1023 && scope.is_execution_terminating() {
                return None;
            }
            let item = arr.get_index(scope, i)?;
            let c = if item.is_null_or_undefined() {
                "auto".to_string()
            } else {
                kf_composite_enum(scope, item, pre, "BasePropertyIndexedKeyframe")?
            };
            res.push(c);
        }
        res
    } else if cv.is_null() {
        vec!["auto".to_string()]
    } else {
        vec![kf_composite_enum(
            scope,
            cv,
            pre,
            "BasePropertyIndexedKeyframe",
        )?]
    };
    let ek = istr(scope, b"easing");
    let ev = vo.get(scope, ek.into())?;
    let easings: Vec<String> = if ev.is_undefined() {
        Vec::new()
    } else if let Some(arr) = as_arr(ev) {
        let mut res = Vec::with_capacity((arr.length() as usize).min(4_096));
        for i in 0..arr.length() {
            if (i & 1023) == 1023 && scope.is_execution_terminating() {
                return None;
            }
            let item = arr.get_index(scope, i)?;
            res.push(kf_easing(scope, item, pre)?);
        }
        res
    } else {
        vec![kf_easing(scope, ev, pre)?]
    };
    let ok = istr(scope, b"offset");
    let ov = vo.get(scope, ok.into())?;
    let offsets: Option<Vec<Option<f64>>> = if ov.is_null_or_undefined() {
        None
    } else if let Some(arr) = as_arr(ov) {
        let mut res = Vec::with_capacity((arr.length() as usize).min(4_096));
        for i in 0..arr.length() {
            if (i & 1023) == 1023 && scope.is_execution_terminating() {
                return None;
            }
            let x = arr.get_index(scope, i)?;
            if x.is_null_or_undefined() {
                res.push(None);
            } else {
                res.push(Some(x.number_value(scope)?));
            }
        }
        Some(res)
    } else {
        Some(vec![Some(ov.number_value(scope)?)])
    };
    if let Some(ref os) = offsets {
        let mut last = f64::NEG_INFINITY;
        for &off_opt in os {
            if let Some(off) = off_opt {
                if !(0.0..=1.0).contains(&off) {
                    fail(
                        scope,
                        "Offsets must be null or in the range [0,1].",
                        Some(pre),
                    );
                    return None;
                }
                if off < last {
                    fail(
                        scope,
                        "Offsets must be monotonically non-decreasing.",
                        Some(pre),
                    );
                    return None;
                }
                last = off;
            }
        }
    }

    let mut entries: Vec<(String, KfEntry)> = Vec::new();
    for k in own_enum_keys(scope, vo) {
        if matches!(k.as_str(), "offset" | "easing" | "composite") {
            continue;
        }
        let ks = v8::String::new(scope, &k).unwrap();
        let raw = vo.get(scope, ks.into())?;
        let vals: Vec<Local<v8::Value>> = if let Some(arr) = as_arr(raw) {
            (0..arr.length())
                .filter_map(|i| arr.get_index(scope, i))
                .collect()
        } else {
            vec![raw]
        };
        let nv = vals.len();
        for (i, val) in vals.into_iter().enumerate() {
            let off = offsets.as_ref().and_then(|os| os.get(i).copied().flatten());
            let comp = match off {
                Some(o) => o,
                None if nv == 1 => 1.0,
                None => (i as f64) / ((nv - 1) as f64),
            };
            let key = v8::Number::new(scope, comp)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| comp.to_string());
            let vs = dom_string(scope, val, pre)?;
            let vs = resolve_keyframe_urls(scope, &k, vs, &mut base_uri_cache);
            if let Some((_, existing)) = entries.iter_mut().find(|(ekey, _)| ekey == &key) {
                if let Some((_, pv)) = existing.props.iter_mut().find(|(pk, _)| pk == &k) {
                    *pv = vs;
                } else {
                    existing.props.push((k.clone(), vs));
                }
            } else {
                entries.push((
                    key,
                    KfEntry {
                        props: vec![(k.clone(), vs)],
                        offset: off,
                        easing: "linear".to_string(),
                        composite: "auto".to_string(),
                        computed: comp,
                    },
                ));
            }
        }
    }
    let mut out: Vec<KfEntry> = entries.into_iter().map(|(_, e)| e).collect();
    out.sort_by(|a, b| a.computed.total_cmp(&b.computed));
    let m = out.len();
    if easings.len() > m.max(1) {
        fail(scope, "Too many easings provided.", Some(pre));
        return None;
    }
    if !easings.is_empty() && m > 0 {
        for (i, kf) in out.iter_mut().enumerate() {
            if i + 1 < m {
                kf.easing = easings[i % easings.len()].clone();
            } else if m == 1 || i < easings.len() {
                kf.easing = easings[i].clone();
            } else {
                kf.easing = "linear".to_string();
            }
        }
    }
    if !composites.is_empty() {
        for (i, kf) in out.iter_mut().enumerate() {
            kf.composite = composites[i % composites.len()].clone();
        }
    }
    Some(kf_entries_to_js(scope, &out))
}

pub(crate) fn kf_out<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    list: Local<'_, v8::Array>,
) -> Local<'s, v8::Array> {
    let out = v8::Array::new(scope, list.length() as i32);
    let pk = istr(scope, b"props");
    let ok = istr(scope, b"offset");
    let cpk = istr(scope, b"computed");
    let cok = istr(scope, b"computedOffset");
    let ek = istr(scope, b"easing");
    let ck = istr(scope, b"composite");
    for i in 0..list.length() {
        let Some(item) = idx_obj(scope, list, i) else {
            continue;
        };
        let dst = v8::Object::new(scope);
        if let Some(props) = item.get(scope, pk.into()).and_then(as_obj) {
            for k in own_enum_keys(scope, props) {
                let ks = v8::String::new(scope, &k).unwrap();
                if let Some(v) = props.get(scope, ks.into()) {
                    dst.set(scope, ks.into(), v);
                }
            }
        }
        if let Some(v) = item.get(scope, ok.into()) {
            dst.set(scope, ok.into(), v);
        }
        if let Some(v) = item.get(scope, cpk.into()) {
            dst.set(scope, cok.into(), v);
        }
        if let Some(v) = item.get(scope, ek.into()) {
            dst.set(scope, ek.into(), v);
        }
        if let Some(v) = item.get(scope, ck.into()) {
            dst.set(scope, ck.into(), v);
        }
        out.set_index(scope, i, dst.into());
    }
    out
}

fn parse_num_unit(s: &str) -> Option<(f64, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    if i < bytes.len() && bytes[i] == b'-' {
        i += 1;
    }
    let start_digits = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i == start_digits || (i == start_digits + 1 && bytes[start_digits] == b'.') {
        return None;
    }
    let num = s[..i].parse::<f64>().ok()?;
    let unit = &s[i..];
    if unit.bytes().all(|b| b.is_ascii_alphabetic() || b == b'%') {
        Some((num, unit))
    } else {
        None
    }
}

pub(crate) fn interpolate_prop(
    scope: &mut v8::PinScope<'_, '_>,
    kfs: Local<v8::Array>,
    prop: &str,
    x: f64,
) -> Option<String> {
    let pk = istr(scope, b"props");
    let cpk = istr(scope, b"computed");
    let ek = istr(scope, b"easing");
    let prop_k = v8::String::new(scope, prop).unwrap();
    let mut ks: Vec<(f64, String, String)> = Vec::new();
    for i in 0..kfs.length() {
        let Some(item) = idx_obj(scope, kfs, i) else {
            continue;
        };
        let Some(props) = item.get(scope, pk.into()).and_then(as_obj) else {
            continue;
        };
        if props
            .has_own_property(scope, prop_k.into())
            .unwrap_or(false)
        {
            let val = props.get(scope, prop_k.into())?.to_rust_string_lossy(scope);
            let comp = item
                .get(scope, cpk.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let eas = item
                .get(scope, ek.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "linear".to_string());
            ks.push((comp, val, eas));
        }
    }
    if ks.is_empty() {
        return None;
    }
    if x <= ks[0].0 {
        return Some(ks[0].1.clone());
    }
    if x >= ks[ks.len() - 1].0 {
        return Some(ks[ks.len() - 1].1.clone());
    }
    for i in 0..ks.len() - 1 {
        let (ac, ref av, ref ae) = ks[i];
        let (bc, ref bv, _) = ks[i + 1];
        if x >= ac && x <= bc {
            let f = if bc == ac {
                1.0
            } else {
                ease(ae, (x - ac) / (bc - ac))
            };
            if let (Some((na, ua)), Some((nb, ub))) = (parse_num_unit(av), parse_num_unit(bv)) {
                if ua == ub {
                    let interp = na + (nb - na) * f;
                    let s = v8::Number::new(scope, interp)
                        .to_string(scope)
                        .map(|st| st.to_rust_string_lossy(scope))
                        .unwrap_or_else(|| interp.to_string());
                    return Some(format!("{s}{ua}"));
                }
            }
            return Some(if f < 0.5 { av.clone() } else { bv.clone() });
        }
    }
    Some(ks[ks.len() - 1].1.clone())
}
