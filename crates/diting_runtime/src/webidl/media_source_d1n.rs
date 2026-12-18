//! Native WebIDL `canPlayType`, `MediaSource`, `SourceBuffer`, and `TimeRanges` (Phase D1n-1).
//! Replaces `crates/diting_js/js/media_source.js` (backed by pure-Rust `mp4_scan_d1n.rs`).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::mp4_scan_d1n::{
    cpt_answer, mp4_scan, mse_is_type_supported, parse_media_type, Mp4TrackInfo,
};
use super::value_families::{
    build_sub_iface, call_method, object_create, reflect_construct, seal_iface,
};
use std::collections::HashMap;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn media_source_d1n_external_refs() -> [RawCb; 13] {
    [
        cb_can_play_type,
        cb_parse_media_type,
        cb_media_ranges,
        cb_time_ranges_bound,
        cb_sbl_ctor,
        cb_sbl_item,
        cb_sb_ctor,
        cb_sb_buffered,
        cb_sb_method,
        cb_sb_microtask,
        cb_ms_ctor,
        cb_ms_getter_setter,
        cb_ms_method,
    ]
}

fn new_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let ev_ctor = prop_fn(scope, global, "Event")?;
    let s = v8_str(scope, name);
    ev_ctor.new_instance(scope, &[s.into()])
}

fn dispatch_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    name: &str,
) {
    if let Some(ev) = new_event(scope, global, name) {
        let _ = call_method(scope, target, "dispatchEvent", &[ev.into()]);
    }
}

use super::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_bool, idx_f64, idx_i32, idx_obj, lift_slot, prop_arr,
    prop_bool, prop_f64, prop_fn, prop_i32, prop_obj, prop_str_lossy, prop_u32, set_prop_bool,
    set_prop_f64, set_prop_i32, set_prop_str, webidl_cb,
};

fn make_time_ranges<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    pairs: Local<'_, v8::Array>,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    let len = v8::Integer::new_from_unsigned(scope, pairs.length());
    set_prop(scope, o, "length", len.into());

    let mk_bound = |sc: &mut v8::PinScope<'_, '_>, is_end: bool, name: &str| {
        let cfg = v8::Array::new(sc, 2);
        cfg.set_index(sc, 0, pairs.into());
        let b = v8::Boolean::new(sc, is_end);
        cfg.set_index(sc, 1, b.into());
        if let Some(f) = make_native_fn(sc, cb_time_ranges_bound, name, 1, Some(cfg.into())) {
            set_prop(sc, o, name, f.into());
        }
    };
    mk_bound(scope, false, "start");
    mk_bound(scope, true, "end");

    if let Some(tr_ctor) = prop_obj(scope, global, "TimeRanges") {
        if let Some(tr_proto) = prop_obj(scope, tr_ctor, "prototype") {
            let _ = o.set_prototype(scope, tr_proto.into());
        }
    }
    o
}

webidl_cb!(fn cb_can_play_type(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "HTMLMediaElement",
        "canPlayType",
    ) {
        return;
    }
    let s = args.get(0).to_rust_string_lossy(scope);
    let ans = cpt_answer(&s);
    rv.set(v8_str(scope, ans).into());
});

webidl_cb!(fn cb_parse_media_type(scope, args, mut rv) {
    let s = args.get(0).to_rust_string_lossy(scope);
    let parsed = parse_media_type(&s);
    let out = v8::Object::new(scope);
    set_prop_str(scope, out, "mime", &parsed.mime);
    if let Some(codecs) = parsed.codecs {
        let arr = v8::Array::new(scope, codecs.len() as i32);
        for (i, c) in codecs.iter().enumerate() {
            let cs = v8_str(scope, c);
            arr.set_index(scope, i as u32, cs.into());
        }
        set_prop(scope, out, "codecs", arr.into());
    } else {
        let nl = v8::null(scope);
        set_prop(scope, out, "codecs", nl.into());
    }
    if parsed.bad {
        set_prop_bool(scope, out, "bad", true);
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_media_ranges(scope, global, args, mut rv) {
    let pairs =
        Local::<v8::Array>::try_from(args.get(0)).unwrap_or_else(|_| v8::Array::new(scope, 0));
    let o = make_time_ranges(scope, global, pairs);
    rv.set(o.into());
});

webidl_cb!(fn cb_time_ranges_bound(scope, args, mut rv) {
    let Some(cfg) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let Some(pairs) = idx_arr(scope, cfg, 0) else {
        return;
    };
    let is_end = idx_bool(scope, cfg, 1);
    let i = args.get(0).uint32_value(scope).unwrap_or(0);
    let len = pairs.length();
    if i >= len {
        let name = if is_end { "end" } else { "start" };
        let msg = format!(
            "Failed to execute '{name}' on 'TimeRanges': The index provided ({i}) is greater than or equal to the maximum bound ({len})."
        );
        throw_dom_exception(scope, &msg, "IndexSizeError");
        return;
    }
    if let Some(pair) = idx_obj(scope, pairs, i) {
        if let Some(v) = pair.get_index(scope, if is_end { 1 } else { 0 }) {
            rv.set(v);
        }
    }
});

webidl_cb!(fn cb_sbl_ctor(scope, global, args, mut rv) {
    if let Some(arr) = reflect_construct(scope, global, "Array", &[], args.new_target()) {
        rv.set(arr);
    }
});

webidl_cb!(fn cb_sbl_item(scope, args, mut rv) {
    let i = args.get(0).uint32_value(scope).unwrap_or(0);
    if let Some(v) = args.this().get_index(scope, i) {
        if v.boolean_value(scope) {
            rv.set(v);
            return;
        }
    }
    rv.set(v8::null(scope).into());
});

webidl_cb!(fn cb_sb_ctor(scope, global, args, mut rv) {
    let Some(self_v) = reflect_construct(scope, global, "EventTarget", &[], args.new_target())
    else {
        return;
    };
    let Some(this) = as_obj(self_v) else {
        return;
    };
    set_prop(scope, this, "_ms", args.get(0));
    set_prop(scope, this, "mimeType", args.get(1));
    set_prop_str(scope, this, "mode", "segments");
    if let Some(sl) = lift_slot(scope, global, this) {
        set_prop_bool(scope, sl, "updating", false);
    }
    let z = v8::Integer::new(scope, 0);
    let inf = v8::Number::new(scope, f64::INFINITY);
    set_prop(scope, this, "timestampOffset", z.into());
    set_prop(scope, this, "appendWindowStart", z.into());
    set_prop(scope, this, "appendWindowEnd", inf.into());
    let empty_arr = v8::Array::new(scope, 0);
    let tracks = v8::Object::new(scope);
    set_prop(scope, this, "_ranges", empty_arr.into());
    set_prop(scope, this, "_tracks", tracks.into());
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    rv.set(this.into());
});

webidl_cb!(fn cb_sb_buffered(scope, global, args, mut rv) {
    let this = args.this();
    let out = v8::Array::new(scope, 0);
    if let Some(ranges) = prop_arr(scope, this, "_ranges") {
        for i in 0..ranges.length() {
            if let Some(r) = idx_obj(scope, ranges, i) {
                let pair = v8::Array::new(scope, 2);
                if let Some(a) = r.get_index(scope, 0) {
                    pair.set_index(scope, 0, a);
                }
                if let Some(b) = r.get_index(scope, 1) {
                    pair.set_index(scope, 1, b);
                }
                out.set_index(scope, i, pair.into());
            }
        }
    }
    let tr = make_time_ranges(scope, global, out);
    rv.set(tr.into());
});

fn extract_bytes(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> Option<Vec<u8>> {
    if !val.is_object() {
        return None;
    }
    Some(super::fetch_helpers_d1j::read_bytes_from_val(scope, val))
}

fn read_tracks_map(
    scope: &mut v8::PinScope<'_, '_>,
    sb: Local<'_, v8::Object>,
) -> HashMap<u32, Mp4TrackInfo> {
    let mut map = HashMap::new();
    let Some(tobj) = prop_obj(scope, sb, "_tracks") else {
        return map;
    };
    let Some(keys) = tobj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) else {
        return map;
    };
    for i in 0..keys.length() {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        let Ok(id) = ks.parse::<u32>() else {
            continue;
        };
        if let Some(tv) = tobj.get(scope, k).and_then(as_obj) {
            let timescale = prop_u32(scope, tv, "timescale").unwrap_or(0);
            let default_dur = prop_u32(scope, tv, "defaultDur").unwrap_or(0);
            let width = prop_u32(scope, tv, "width").unwrap_or(0);
            let height = prop_u32(scope, tv, "height").unwrap_or(0);
            map.insert(
                id,
                Mp4TrackInfo {
                    timescale,
                    default_dur,
                    width,
                    height,
                },
            );
        }
    }
    map
}

fn write_tracks_map(
    scope: &mut v8::PinScope<'_, '_>,
    sb: Local<'_, v8::Object>,
    tracks: &HashMap<u32, Mp4TrackInfo>,
) {
    let Some(tobj) = prop_obj(scope, sb, "_tracks") else {
        return;
    };
    for (&id, info) in tracks {
        let rec = v8::Object::new(scope);
        let ts = v8::Integer::new_from_unsigned(scope, info.timescale);
        let dd = v8::Integer::new_from_unsigned(scope, info.default_dur);
        let w = v8::Integer::new_from_unsigned(scope, info.width);
        let h = v8::Integer::new_from_unsigned(scope, info.height);
        set_prop(scope, rec, "timescale", ts.into());
        set_prop(scope, rec, "defaultDur", dd.into());
        set_prop(scope, rec, "width", w.into());
        set_prop(scope, rec, "height", h.into());
        let id_s = id.to_string();
        set_prop(scope, tobj, &id_s, rec.into());
    }
}

fn read_ranges_vec(scope: &mut v8::PinScope<'_, '_>, sb: Local<'_, v8::Object>) -> Vec<(f64, f64)> {
    let mut out = Vec::new();
    let Some(arr) = prop_arr(scope, sb, "_ranges") else {
        return out;
    };
    for i in 0..arr.length() {
        if let Some(pair) = idx_obj(scope, arr, i) {
            let a = idx_f64(scope, pair, 0).unwrap_or(0.0);
            let b = idx_f64(scope, pair, 1).unwrap_or(0.0);
            out.push((a, b));
        }
    }
    out
}

fn write_ranges_vec(
    scope: &mut v8::PinScope<'_, '_>,
    sb: Local<'_, v8::Object>,
    ranges: &[(f64, f64)],
) {
    let arr = v8::Array::new(scope, ranges.len() as i32);
    for (i, &(a, b)) in ranges.iter().enumerate() {
        let pair = v8::Array::new(scope, 2);
        let av = v8::Number::new(scope, a);
        let bv = v8::Number::new(scope, b);
        pair.set_index(scope, 0, av.into());
        pair.set_index(scope, 1, bv.into());
        arr.set_index(scope, i as u32, pair.into());
    }
    set_prop(scope, sb, "_ranges", arr.into());
}

fn sb_apply_append(
    scope: &mut v8::PinScope<'_, '_>,
    sb: Local<'_, v8::Object>,
    bytes_val: Local<'_, v8::Value>,
) {
    let Some(bytes) = extract_bytes(scope, bytes_val) else {
        return;
    };
    if bytes.len() < 8 {
        return;
    }
    let known = read_tracks_map(scope, sb);
    let scan = mp4_scan(&bytes, &known);
    write_tracks_map(scope, sb, &scan.init_tracks);
    if let Some(ms) = prop_obj(scope, sb, "_ms") {
        let _ = call_method(scope, ms, "_publishVideoDims", &[]);
    }
    if scan.segments.is_empty() {
        return;
    }
    let mut ranges = read_ranges_vec(scope, sb);
    for seg in scan.segments {
        let mut start = seg.start;
        let mut end = seg.end;
        let mut kept = Vec::with_capacity(ranges.len() + 1);
        for (a, b) in ranges {
            if b < seg.start - 0.001 || a > seg.end + 0.001 {
                kept.push((a, b));
            } else {
                if a < start {
                    start = a;
                }
                if b > end {
                    end = b;
                }
            }
        }
        kept.push((start, end));
        kept.sort_by(|x, y| x.0.total_cmp(&y.0));
        ranges = kept;
    }
    write_ranges_vec(scope, sb, &ranges);
}

// Microtask callback for appendBuffer (kind=0), remove (kind=1), and _attachToElement timer (kind=2)
webidl_cb!(fn cb_sb_microtask(scope, global, args) {
    let Some(cfg) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let kind = idx_i32(scope, cfg, 0).unwrap_or(-1);
    match kind {
        0 => {
            // appendBuffer completion: [0, sb, bytes]
            let Some(sb) = idx_obj(scope, cfg, 1) else {
                return;
            };
            let bytes = cfg
                .get_index(scope, 2)
                .unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(sl) = lift_slot(scope, global, sb) {
                set_prop_bool(scope, sl, "updating", false);
            }
            let _ = call_method(scope, sb, "_applyAppend", &[bytes]);
            dispatch_ev(scope, global, sb, "update");
            dispatch_ev(scope, global, sb, "updateend");
            if let Some(ms) = prop_obj(scope, sb, "_ms") {
                let _ = call_method(scope, ms, "_afterAppend", &[]);
            }
        }
        1 => {
            // remove completion: [1, sb, s, e]
            let Some(sb) = idx_obj(scope, cfg, 1) else {
                return;
            };
            let s = idx_f64(scope, cfg, 2).unwrap_or(0.0);
            let e = idx_f64(scope, cfg, 3).unwrap_or(0.0);
            if let Some(sl) = lift_slot(scope, global, sb) {
                set_prop_bool(scope, sl, "updating", false);
            }
            let kept: Vec<(f64, f64)> = read_ranges_vec(scope, sb)
                .into_iter()
                .filter(|&(a, b)| b <= s + 0.001 || a >= e - 0.001)
                .collect();
            write_ranges_vec(scope, sb, &kept);
            dispatch_ev(scope, global, sb, "update");
            dispatch_ev(scope, global, sb, "updateend");
        }
        2 => {
            // _attachToElement timer: [2, ms, el]
            let Some(ms) = idx_obj(scope, cfg, 1) else {
                return;
            };
            let Some(el) = idx_obj(scope, cfg, 2) else {
                return;
            };
            dispatch_ev(scope, global, el, "loadstart");
            dispatch_ev(scope, global, ms, "sourceopen");
        }
        _ => {}
    }
});

// SourceBuffer methods: 0=appendBuffer, 1=_applyAppend, 2=remove, 3=changeType, 4=abort
webidl_cb!(fn cb_sb_method(scope, global, args) {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        0 => {
            // appendBuffer(data)
            let ms_open = prop_obj(scope, this, "_ms")
                .and_then(|ms| get_prop(scope, ms, "readyState"))
                .map(|v| v.to_rust_string_lossy(scope) == "open")
                .unwrap_or(false);
            let updating = prop_bool(scope, this, "updating");
            if !ms_open || updating {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'appendBuffer' on 'SourceBuffer': this SourceBuffer cannot be appended to right now.",
                    "InvalidStateError",
                );
                return;
            }
            let data = args.get(0);
            if data.is_null() || data.is_undefined() {
                throw_type_error(
                    scope,
                    "Failed to execute 'appendBuffer' on 'SourceBuffer': 1 argument required, but only 0 present.",
                );
                return;
            }
            let u8_ctor = prop_fn(scope, global, "Uint8Array");
            let bytes_val: Local<v8::Value> = if let Some(ctor) = u8_ctor {
                let buf_opt = as_obj(data)
                    .and_then(|d| get_prop(scope, d, "buffer"))
                    .filter(|v| v.boolean_value(scope));
                if let Some(buf) = buf_opt {
                    let dobj = Local::<v8::Object>::try_from(data).unwrap();
                    let off = get_prop(scope, dobj, "byteOffset")
                        .filter(|v| v.boolean_value(scope))
                        .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
                    let blen = get_prop(scope, dobj, "byteLength")
                        .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
                    ctor.new_instance(scope, &[buf, off, blen])
                        .map(Into::into)
                        .unwrap_or(data)
                } else {
                    ctor.new_instance(scope, &[data])
                        .map(Into::into)
                        .unwrap_or(data)
                }
            } else {
                data
            };
            if let Some(sl) = lift_slot(scope, global, this) {
                set_prop_bool(scope, sl, "updating", true);
            }
            let cfg = v8::Array::new(scope, 3);
            let k0 = v8::Integer::new(scope, 0);
            cfg.set_index(scope, 0, k0.into());
            cfg.set_index(scope, 1, this.into());
            cfg.set_index(scope, 2, bytes_val);
            if let Some(cb) = make_native_fn(scope, cb_sb_microtask, "", 0, Some(cfg.into())) {
                let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
            }
        }
        1 => {
            sb_apply_append(scope, this, args.get(0));
        }
        2 => {
            // remove(start, end)
            let ms_open = prop_obj(scope, this, "_ms")
                .and_then(|ms| get_prop(scope, ms, "readyState"))
                .map(|v| v.to_rust_string_lossy(scope) == "open")
                .unwrap_or(false);
            let updating = prop_bool(scope, this, "updating");
            if !ms_open || updating {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'remove' on 'SourceBuffer'.",
                    "InvalidStateError",
                );
                return;
            }
            if let Some(sl) = lift_slot(scope, global, this) {
                set_prop_bool(scope, sl, "updating", true);
            }
            let s = args
                .get(0)
                .number_value(scope)
                .filter(|x| !x.is_nan())
                .unwrap_or(0.0);
            let e = args
                .get(1)
                .number_value(scope)
                .filter(|x| !x.is_nan())
                .unwrap_or(0.0);
            let cfg = v8::Array::new(scope, 4);
            let k1 = v8::Integer::new(scope, 1);
            let sv = v8::Number::new(scope, s);
            let ev = v8::Number::new(scope, e);
            cfg.set_index(scope, 0, k1.into());
            cfg.set_index(scope, 1, this.into());
            cfg.set_index(scope, 2, sv.into());
            cfg.set_index(scope, 3, ev.into());
            if let Some(cb) = make_native_fn(scope, cb_sb_microtask, "", 0, Some(cfg.into())) {
                let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
            }
        }
        3 => {
            let m = args.get(0).to_rust_string_lossy(scope);
            set_prop_str(scope, this, "mimeType", &m);
        }
        4 if prop_bool(scope, this, "updating") => {
            if let Some(sl) = lift_slot(scope, global, this) {
                set_prop_bool(scope, sl, "updating", false);
            }
            dispatch_ev(scope, global, this, "abort");
            dispatch_ev(scope, global, this, "updateend");
        }
        _ => {}
    }
});

webidl_cb!(fn cb_ms_ctor(scope, global, args, mut rv) {
    let Some(self_v) = reflect_construct(scope, global, "EventTarget", &[], args.new_target())
    else {
        return;
    };
    let Some(this) = as_obj(self_v) else {
        return;
    };
    let und = v8::undefined(scope);
    let nl = v8::null(scope);
    if let Some(sl) = lift_slot(scope, global, this) {
        set_prop(scope, sl, "_explicitDuration", und.into());
        set_prop(scope, sl, "_mediaElement", nl.into());
        if let Some(sbl_ctor) = read_patch_slot(scope, args.data()).and_then(as_fn) {
            if let Some(sb1) = sbl_ctor.new_instance(scope, &[]) {
                set_prop(scope, sl, "sourceBuffers", sb1.into());
            }
            if let Some(sb2) = sbl_ctor.new_instance(scope, &[]) {
                set_prop(scope, sl, "activeSourceBuffers", sb2.into());
            }
        }
    }
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    rv.set(this.into());
});

// 0: get readyState, 1: get duration, 2: set duration
webidl_cb!(fn cb_ms_getter_setter(scope, global, args, mut rv) {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        0 => {
            let rs = lift_slot(scope, global, this)
                .and_then(|sl| get_prop(scope, sl, "_readyState"))
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "closed").into());
            rv.set(rs);
        }
        1 => {
            if let Some(exp) = lift_slot(scope, global, this)
                .and_then(|sl| get_prop(scope, sl, "_explicitDuration"))
            {
                if !exp.is_undefined() {
                    rv.set(exp);
                    return;
                }
            }
            let mut max_end = 0.0_f64;
            if let Some(sbs) = prop_obj(scope, this, "sourceBuffers") {
                let len = prop_u32(scope, sbs, "length").unwrap_or(0);
                for i in 0..len {
                    if let Some(sb) = idx_obj(scope, sbs, i) {
                        let ranges = read_ranges_vec(scope, sb);
                        if let Some(&(_, end)) = ranges.last() {
                            if end > max_end {
                                max_end = end;
                            }
                        }
                    }
                }
            }
            let out = if max_end > 0.0 { max_end } else { f64::NAN };
            rv.set(v8::Number::new(scope, out).into());
        }
        2 => {
            let d = args.get(0).number_value(scope).unwrap_or(f64::NAN);
            let rs = prop_str_lossy(scope, this, "readyState").unwrap_or_default();
            if rs != "open" {
                throw_dom_exception(
                    scope,
                    "Failed to set the 'duration' property on 'MediaSource': The MediaSource's readyState is not 'open'.",
                    "InvalidStateError",
                );
                return;
            }
            if let Some(sl) = lift_slot(scope, global, this) {
                set_prop_f64(scope, sl, "_explicitDuration", d);
            }
        }
        _ => {}
    }
});

fn union_buffered_vec(
    scope: &mut v8::PinScope<'_, '_>,
    ms: Local<'_, v8::Object>,
) -> Vec<(f64, f64)> {
    let mut all = Vec::new();
    if let Some(sbs) = prop_obj(scope, ms, "sourceBuffers") {
        let len = prop_u32(scope, sbs, "length").unwrap_or(0);
        for i in 0..len {
            if let Some(sb) = idx_obj(scope, sbs, i) {
                all.extend(read_ranges_vec(scope, sb));
            }
        }
    }
    if all.is_empty() {
        return all;
    }
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged = vec![all[0]];
    for &(a, b) in &all[1..] {
        let last = merged.last_mut().unwrap();
        if a <= last.1 + 0.001 {
            if b > last.1 {
                last.1 = b;
            }
        } else {
            merged.push((a, b));
        }
    }
    merged
}

// MediaSource methods:
// 0: static isTypeSupported, 1: addSourceBuffer, 2: removeSourceBuffer, 3: endOfStream,
// 4: setLiveSeekableRange/clearLiveSeekableRange (noop), 5: _attachToElement,
// 6: _unionBuffered, 7: _publishVideoDims, 8: _afterAppend
unsafe extern "C" fn cb_ms_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            if args.length() == 0 {
                throw_type_error(
                    scope,
                    "Failed to execute 'isTypeSupported' on 'MediaSource': 1 argument required, but only 0 present.",
                );
                return;
            }
            let s = args.get(0).to_rust_string_lossy(scope);
            rv.set(v8::Boolean::new(scope, mse_is_type_supported(&s)).into());
        }
        1 => {
            // addSourceBuffer(mime)
            if !super::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "MediaSource",
                "addSourceBuffer",
            ) {
                return;
            }
            let rs = prop_str_lossy(scope, this, "readyState").unwrap_or_default();
            if rs != "open" {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'addSourceBuffer' on 'MediaSource': The MediaSource object is not attached",
                    "InvalidStateError",
                );
                return;
            }
            let mime = args.get(0).to_rust_string_lossy(scope);
            let Some(sb_ctor) = prop_fn(scope, global, "SourceBuffer") else {
                return;
            };
            let ms_js = v8_str(scope, &mime);
            let Some(sb) = sb_ctor.new_instance(scope, &[this.into(), ms_js.into()]) else {
                return;
            };
            if let Some(sbs) = prop_obj(scope, this, "sourceBuffers") {
                let _ = call_method(scope, sbs, "push", &[sb.into()]);
            }
            rv.set(sb.into());
        }
        2 => {
            // removeSourceBuffer(sb)
            if !super::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "MediaSource",
                "removeSourceBuffer",
            ) {
                return;
            }
            let sb = args.get(0);
            let Some(sbs) = prop_obj(scope, this, "sourceBuffers") else {
                return;
            };
            let idx = call_method(scope, sbs, "indexOf", &[sb])
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            if idx == -1 {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'removeSourceBuffer' on 'MediaSource': The SourceBuffer provided is not contained in this MediaSource's sourceBuffers attribute.",
                    "NotFoundError",
                );
                return;
            }
            let iv = v8::Integer::new(scope, idx);
            let one = v8::Integer::new(scope, 1);
            let _ = call_method(scope, sbs, "splice", &[iv.into(), one.into()]);
        }
        3 => {
            // endOfStream()
            let rs = prop_str_lossy(scope, this, "readyState").unwrap_or_default();
            if rs == "closed" {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'endOfStream' on 'MediaSource': The MediaSource object is not attached",
                    "InvalidStateError",
                );
                return;
            }
            if rs == "open" {
                if let Some(sl) = lift_slot(scope, global, this) {
                    set_prop_str(scope, sl, "_readyState", "ended");
                }
                dispatch_ev(scope, global, this, "sourceended");
            }
        }
        4 => {}
        9 => {
            let _ = super::finalize_ladders::check_min_args(
                scope,
                args.length(),
                2,
                "MediaSource",
                "setLiveSeekableRange",
            );
        }
        5 => {
            // _attachToElement(el)
            let rs = prop_str_lossy(scope, this, "readyState").unwrap_or_default();
            if rs != "closed" {
                return;
            }
            let Some(el) = as_obj(args.get(0)) else {
                return;
            };
            if let Some(sl) = lift_slot(scope, global, this) {
                set_prop(scope, sl, "_mediaElement", el.into());
                set_prop_str(scope, sl, "_readyState", "open");
            }
            set_prop(scope, el, "_mediaSource", this.into());
            set_prop_i32(scope, el, "_mediaNetworkState", 2);
            let cfg = v8::Array::new(scope, 3);
            let k2 = v8::Integer::new(scope, 2);
            cfg.set_index(scope, 0, k2.into());
            cfg.set_index(scope, 1, this.into());
            cfg.set_index(scope, 2, el.into());
            if let Some(cb) = make_native_fn(scope, cb_sb_microtask, "", 0, Some(cfg.into())) {
                let z = v8::Integer::new(scope, 0);
                let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
            }
        }
        6 => {
            // _unionBuffered()
            let merged = union_buffered_vec(scope, this);
            let out = v8::Array::new(scope, merged.len() as i32);
            for (i, &(a, b)) in merged.iter().enumerate() {
                let pair = v8::Array::new(scope, 2);
                let av = v8::Number::new(scope, a);
                let bv = v8::Number::new(scope, b);
                pair.set_index(scope, 0, av.into());
                pair.set_index(scope, 1, bv.into());
                out.set_index(scope, i as u32, pair.into());
            }
            rv.set(out.into());
        }
        7 => {
            // _publishVideoDims()
            let Some(el) = lift_slot(scope, global, this)
                .and_then(|sl| get_prop(scope, sl, "_mediaElement"))
                .and_then(as_obj)
            else {
                return;
            };
            let existing_w = prop_i32(scope, el, "_videoW").unwrap_or(0);
            if existing_w > 0 {
                return;
            }
            let mut w = 0u32;
            let mut h = 0u32;
            if let Some(sbs) = prop_obj(scope, this, "sourceBuffers") {
                let len = prop_u32(scope, sbs, "length").unwrap_or(0);
                'outer: for i in 0..len {
                    if let Some(sb) = idx_obj(scope, sbs, i) {
                        let tracks = read_tracks_map(scope, sb);
                        for info in tracks.values() {
                            if info.width > 0 && info.height > 0 {
                                w = info.width;
                                h = info.height;
                                break 'outer;
                            }
                        }
                    }
                }
            }
            if w == 0 {
                return;
            }
            let kw = v8_str(scope, "_videoW");
            let kh = v8_str(scope, "_videoH");
            let wv = v8::Integer::new_from_unsigned(scope, w);
            let hv = v8::Integer::new_from_unsigned(scope, h);
            let _ = call_global(scope, global, "__def", &[el.into(), kw.into(), wv.into()]);
            let _ = call_global(scope, global, "__def", &[el.into(), kh.into(), hv.into()]);
            let tag = get_prop(scope, el, "tagName")
                .map(|v| v.to_rust_string_lossy(scope).to_ascii_uppercase())
                .unwrap_or_default();
            if tag == "VIDEO" {
                v8::tc_scope!(let tc, scope);
                dispatch_ev(tc, global, el, "resize");
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
        8 => {
            // _afterAppend()
            let Some(el) = lift_slot(scope, global, this)
                .and_then(|sl| get_prop(scope, sl, "_mediaElement"))
                .and_then(as_obj)
            else {
                return;
            };
            let merged = union_buffered_vec(scope, this);
            if merged.is_empty() {
                return;
            }
            let ct = prop_f64(scope, el, "currentTime")
                .filter(|x| !x.is_nan())
                .unwrap_or(0.0);
            let mut ahead_end: Option<f64> = None;
            for &(a, b) in &merged {
                if ct >= a - 0.001 && ct < b {
                    ahead_end = Some(b);
                    break;
                }
                if a > ct {
                    break;
                }
            }
            let mut ready = 1_i32;
            if let Some(ae) = ahead_end {
                ready = 2;
                if ae > ct + 0.05 {
                    ready = 3;
                }
                let ms_dur = prop_f64(scope, this, "duration").unwrap_or(f64::NAN);
                let enough = if ms_dur.is_finite() {
                    ms_dur.min(ct + 30.0)
                } else {
                    ct + 30.0
                };
                if ae >= enough - 0.001 {
                    ready = 4;
                }
            }
            let _ = call_method(scope, this, "_publishVideoDims", &[]);
            let prev = prop_i32(scope, el, "_mediaReadyState").unwrap_or(0);
            let rv_i = v8::Integer::new(scope, ready);
            let ns_i = v8::Integer::new(scope, if ready >= 4 { 1 } else { 2 });
            set_prop(scope, el, "_mediaReadyState", rv_i.into());
            set_prop(scope, el, "_mediaNetworkState", ns_i.into());
            dispatch_ev(scope, global, el, "progress");
            let dur = prop_f64(scope, el, "duration").unwrap_or(f64::NAN);
            let last_dur = prop_f64(scope, el, "_lastReportedDuration");
            if !dur.is_nan() && last_dur != Some(dur) {
                set_prop_f64(scope, el, "_lastReportedDuration", dur);
                dispatch_ev(scope, global, el, "durationchange");
            }
            if prev < 1 {
                dispatch_ev(scope, global, el, "loadedmetadata");
            }
            if prev < 2 && ready >= 2 {
                dispatch_ev(scope, global, el, "loadeddata");
            }
            if prev < 3 && ready >= 3 {
                dispatch_ev(scope, global, el, "canplay");
            }
            if prev < 4 && ready >= 4 {
                dispatch_ev(scope, global, el, "canplaythrough");
            }
        }
        _ => {}
    }
}

use super::v8_util::def_acc_prop;

fn call_acc_helper(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ctor: Local<v8::Object>,
    names: &[&str],
) {
    let arr = v8::Array::new(scope, names.len() as i32);
    for (i, &n) in names.iter().enumerate() {
        let s = v8_str(scope, n);
        arr.set_index(scope, i as u32, s.into());
    }
    let _ = call_global(scope, global, "__acc", &[ctor.into(), arr.into()]);
}

pub fn install_media_source(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    // 1. HTMLMediaElement.prototype.canPlayType (or Element.prototype fallback)
    let cpt_host = prop_obj(scope, global, "HTMLMediaElement")
        .or_else(|| prop_obj(scope, global, "Element"))
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj);
    if let Some(host_proto) = cpt_host {
        if let Some(cpt_fn) = make_native_fn(scope, cb_can_play_type, "canPlayType", 1, None) {
            let _ = call_global(scope, global, "_markNative", &[cpt_fn.into()]);
            set_prop(scope, host_proto, "canPlayType", cpt_fn.into());
            super::finalize_ladders::mark_self_arity(
                scope,
                cpt_fn,
                "HTMLMediaElement",
                "canPlayType",
                1,
                false,
            );
        }
    }

    // 2. _SourceBufferList (Array subclass, name = "SourceBufferList")
    let sbl_tmpl = v8::FunctionTemplate::builder_raw(cb_sbl_ctor).build(scope);
    let sbl_name = v8_str(scope, "SourceBufferList");
    sbl_tmpl.set_class_name(sbl_name);
    let Some(sbl_fn) = sbl_tmpl.get_function(scope) else {
        return;
    };
    sbl_fn.set_name(sbl_name);
    let sbl_obj: Local<v8::Object> = sbl_fn.into();
    if let Some(arr_ctor) = prop_obj(scope, global, "Array") {
        let _ = sbl_obj.set_prototype(scope, arr_ctor.into());
        if let Some(arr_proto) = prop_obj(scope, arr_ctor, "prototype") {
            if let Some(sbl_proto) = prop_obj(scope, sbl_obj, "prototype") {
                let _ = sbl_proto.set_prototype(scope, arr_proto.into());
                if let Some(item_fn) = make_native_fn(scope, cb_sbl_item, "item", 1, None) {
                    set_prop(scope, sbl_proto, "item", item_fn.into());
                }
            }
        }
    }
    let sbl_slot = alloc_patch_slot(scope, global, sbl_obj.into());

    // 3. SourceBuffer extends EventTarget
    if let Some((sb_ctor, sb_proto)) = build_sub_iface(
        scope,
        global,
        "SourceBuffer",
        2,
        "EventTarget",
        cb_sb_ctor,
        None,
    ) {
        if let Some(gf) = make_native_fn(scope, cb_sb_buffered, "get buffered", 0, None) {
            def_acc_prop(scope, global, sb_proto, "buffered", gf, None);
        }
        for (name, len, op) in [
            ("appendBuffer", 1, 0),
            ("_applyAppend", 1, 1),
            ("remove", 2, 2),
            ("changeType", 1, 3),
            ("abort", 0, 4),
        ] {
            let dv = v8::Integer::new(scope, op);
            if let Some(f) = make_native_fn(scope, cb_sb_method, name, len, Some(dv.into())) {
                let k = v8_str(scope, name);
                let _ = sb_proto.define_own_property(
                    scope,
                    k.into(),
                    f.into(),
                    PropertyAttribute::NONE,
                );
            }
        }
        seal_iface(scope, sb_ctor, sb_proto);
        call_acc_helper(
            scope,
            global,
            sb_ctor,
            &[
                "onupdatestart",
                "onupdate",
                "onupdateend",
                "onerror",
                "onabort",
            ],
        );
    }

    // 4. MediaSource extends EventTarget
    if let Some((ms_ctor, ms_proto)) = build_sub_iface(
        scope,
        global,
        "MediaSource",
        0,
        "EventTarget",
        cb_ms_ctor,
        Some(sbl_slot),
    ) {
        let d0 = v8::Integer::new(scope, 0);
        if let Some(gf) = make_native_fn(
            scope,
            cb_ms_getter_setter,
            "get readyState",
            0,
            Some(d0.into()),
        ) {
            def_acc_prop(scope, global, ms_proto, "readyState", gf, None);
        }
        let d1 = v8::Integer::new(scope, 1);
        let d2 = v8::Integer::new(scope, 2);
        if let (Some(gf), Some(sf)) = (
            make_native_fn(
                scope,
                cb_ms_getter_setter,
                "get duration",
                0,
                Some(d1.into()),
            ),
            make_native_fn(
                scope,
                cb_ms_getter_setter,
                "set duration",
                1,
                Some(d2.into()),
            ),
        ) {
            def_acc_prop(scope, global, ms_proto, "duration", gf, Some(sf));
        }

        // static isTypeSupported
        let d_its = v8::Integer::new(scope, 0);
        if let Some(its_fn) = make_native_fn(
            scope,
            cb_ms_method,
            "isTypeSupported",
            1,
            Some(d_its.into()),
        ) {
            let _ = call_global(scope, global, "_markNative", &[its_fn.into()]);
            set_prop(scope, ms_ctor, "isTypeSupported", its_fn.into());
        }

        for (name, len, op) in [
            ("addSourceBuffer", 1, 1),
            ("removeSourceBuffer", 1, 2),
            ("endOfStream", 0, 3),
            ("setLiveSeekableRange", 0, 9),
            ("clearLiveSeekableRange", 0, 4),
            ("_attachToElement", 1, 5),
            ("_unionBuffered", 0, 6),
            ("_publishVideoDims", 0, 7),
            ("_afterAppend", 0, 8),
        ] {
            let dv = v8::Integer::new(scope, op);
            if let Some(f) = make_native_fn(scope, cb_ms_method, name, len, Some(dv.into())) {
                let k = v8_str(scope, name);
                let _ = ms_proto.define_own_property(
                    scope,
                    k.into(),
                    f.into(),
                    PropertyAttribute::NONE,
                );
                if let Some(min_args) = match op {
                    1 | 2 => Some(1u8),
                    9 => Some(2u8),
                    _ => None,
                } {
                    super::finalize_ladders::mark_self_arity(
                        scope,
                        f,
                        "MediaSource",
                        name,
                        min_args,
                        false,
                    );
                }
            }
        }
        seal_iface(scope, ms_ctor, ms_proto);
        let _ = call_global(scope, global, "_markNative", &[ms_ctor.into()]);
        call_acc_helper(
            scope,
            global,
            ms_ctor,
            &["onsourceopen", "onsourceended", "onsourceclose"],
        );
    }

    // 5. Hidden exports: _EMPTY_RANGES, _mediaRanges, _parseMediaType
    let empty_arr = v8::Array::new(scope, 0);
    let empty_ranges = make_time_ranges(scope, global, empty_arr);
    install_hidden_val(scope, global, "_EMPTY_RANGES", empty_ranges.into());
    if let Some(mr_fn) = make_native_fn(scope, cb_media_ranges, "_mediaRanges", 1, None) {
        install_hidden_val(scope, global, "_mediaRanges", mr_fn.into());
    }
    if let Some(pmt_fn) = make_native_fn(scope, cb_parse_media_type, "_parseMediaType", 1, None) {
        install_hidden_val(scope, global, "_parseMediaType", pmt_fn.into());
    }
    let _ = object_create;
}
