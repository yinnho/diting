//! Native Rust implementation of `tail_members.js` Part 2 (Phase D1b):
//! File/ImageData/Media/Performance/Geolocation, CSS/SVG/PutForwards,
//! and the shared lazy per-instance vbag slot getter `cb_slot_lazy_get`.

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize::obj_helpers;
use super::finalize_window::{make_native_fn, RawCb};
use super::htmlelement_api::get_own_desc;
use super::tail_dom_canvas::{
    alloc_patch_slot, as_obj, bag_sub, cb_enter, check_brand, check_obj, def_m_i32,
    def_method_const, def_method_if_missing, def_ro_i32, def_rw_if_missing, define_accessor,
    get_fn, get_obj, install_ro_const, new_global, obj_create_proto, proto_of, require_args,
    seat_proto_str,
};
use super::tail_transports::{def_brand_method_const, def_brand_ro_const};
use super::v8_util::{lift_slot, priv_key, read_slot_obj};
use regex::Regex;
use std::sync::OnceLock;
use v8::{FunctionCallbackInfo, Local, Name};

pub(crate) fn tail_media_css_external_refs() -> [RawCb; 6] {
    [
        cb_slot_lazy_get,
        cb_media_prop_get,
        cb_ms_get_track_by_id,
        cb_to_json,
        cb_css_rule_get,
        cb_putforward_set,
    ]
}

// ---------------------------------------------------------------------------
// Shared lazy per-instance vbag getter (reused by tail_dom_canvas & tail_transports)
// ---------------------------------------------------------------------------

// Data = (wm_slot << 4) | kind:
//  0=MediaMetadata.chapterInfo, 1/2=WebTransport.incoming{Uni,Bi}directionalStreams,
//  3/4/5=GPUAdapter.{features,limits,info}, 6=WritableStreamDefaultController.signal,
//  7=ViewTransition.types, 8=BaseAudioContext.audioWorklet, 9=HTMLIFrameElement.featurePolicy,
// 10=VideoPlaybackQuality.creationTime, 11=CSSStyleRule.styleMap, 12=SVGGeometryElement.pathLength
const LAZY_KEYS: [&str; 13] = [
    "ch", "iu", "ib", "f", "l", "i", "sig", "ty", "worklet", "fp", "t", "sm", "pl",
];

pub(super) fn def_slot_lazy(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    name: &str,
    wm_slot: i32,
    kind: i32,
) {
    def_ro_i32(scope, proto, name, cb_slot_lazy_get, (wm_slot << 4) | kind);
}

unsafe extern "C" fn cb_slot_lazy_get(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let kind = (packed & 0xf) as usize;
    let Some(&key) = LAZY_KEYS.get(kind) else {
        return;
    };
    let Some(vbag) = read_slot_obj(scope, global, packed >> 4)
        .and_then(|wm| bag_sub(scope, wm, this.into(), "v"))
    else {
        return;
    };
    if let Some(v) = get_prop(scope, vbag, key) {
        if if kind == 10 {
            !v.is_undefined()
        } else {
            v.boolean_value(scope)
        } {
            rv.set(v);
            return;
        }
    }
    let created: Option<Local<v8::Value>> = match kind {
        0 => Some(v8::Array::new(scope, 0).into()),
        1 | 2 => new_global(scope, global, "ReadableStream", &[]).map(Into::into),
        3 | 7 => Some(v8::Set::new(scope).into()),
        4 => Some(v8::Object::new(scope).into()),
        5 => {
            let o = v8::Object::new(scope);
            let empty = v8::String::empty(scope);
            for f in ["vendor", "architecture", "device", "description"] {
                set_prop(scope, o, f, empty.into());
            }
            Some(o.into())
        }
        6 => {
            let pk = priv_key(scope, "diting:ws_ctrl_signal");
            this.get_private(scope, pk)
                .filter(|v| !v.is_null_or_undefined())
                .or_else(|| {
                    let ac = new_global(scope, global, "AbortController", &[])?;
                    get_prop(scope, ac, "signal")
                })
        }
        8 => Some(
            proto_of(scope, global, "AudioWorklet")
                .and_then(|p| obj_create_proto(scope, p))
                .unwrap_or_else(|| v8::Object::new(scope))
                .into(),
        ),
        9 => Some(if let Some(p) = proto_of(scope, global, "FeaturePolicy") {
            obj_create_proto(scope, p)
                .unwrap_or_else(|| v8::Object::new(scope))
                .into()
        } else {
            get_obj(scope, global, "document")
                .and_then(|d| get_prop(scope, d, "featurePolicy"))
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8::Object::new(scope).into())
        }),
        10 => Some(
            get_obj(scope, global, "performance")
                .and_then(|p| call_method(scope, p, "now", &[]))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        ),
        11 => {
            let div = v8_str(scope, "div");
            get_obj(scope, global, "document")
                .and_then(|d| call_method(scope, d, "createElement", &[div.into()]))
                .and_then(as_obj)
                .and_then(|el| {
                    {
                        v8::tc_scope!(let tc, scope);
                        if let (Some(src), Some(dst)) =
                            (get_obj(tc, this, "style"), get_obj(tc, el, "style"))
                        {
                            if let Some(ct) = get_prop(tc, src, "cssText") {
                                set_prop(tc, dst, "cssText", ct);
                            }
                        }
                        if tc.has_caught() {
                            tc.reset();
                        }
                    }
                    get_prop(scope, el, "attributeStyleMap")
                })
        }
        12 => {
            let (nm, z) = (v8_str(scope, "pathLength"), v8::Integer::new(scope, 0));
            call_global(
                scope,
                global,
                "__diting_svgAnimNumber",
                &[this.into(), nm.into(), z.into()],
            )
        }
        _ => None,
    };
    if let Some(val) = created {
        set_prop(scope, vbag, key, val);
        rv.set(val);
    }
}

// ---------------------------------------------------------------------------
// 1. File / ImageData / Media / Performance / Geolocation
// ---------------------------------------------------------------------------

// Data: 0=ICP.paintTime, 1=PSN.paintTime, 2=PPT.paintTime,
//       3=File.lastModifiedDate, 4=ImageData.data, 5=ImageData.colorSpace
unsafe extern "C" fn cb_media_prop_get(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    match kind {
        0 | 1 => {
            let cn = if kind == 0 {
                "InteractionContentfulPaint"
            } else {
                "PerformanceSoftNavigation"
            };
            if !check_brand(scope, global, this.into(), cn) {
                return;
            }
            let num = {
                v8::tc_scope!(let tc, scope);
                let res = get_prop(tc, this, "startTime")
                    .filter(|v| v.is_number())
                    .and_then(|v| v.number_value(tc))
                    .filter(|n| n.is_finite())
                    .unwrap_or(0.0);
                if tc.has_caught() {
                    tc.reset();
                    0.0
                } else {
                    res
                }
            };
            rv.set(v8::Number::new(scope, num).into());
        }
        2 => {
            if check_obj(scope, this.into()) {
                if let Some(v) = get_prop(scope, this, "startTime") {
                    rv.set(v);
                }
            }
        }
        3 => {
            if check_obj(scope, this.into()) {
                let lm = get_prop(scope, this, "lastModified")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(f64::NAN);
                if let Some(d) = v8::Date::new(scope, lm) {
                    rv.set(d.into());
                }
            }
        }
        4 | 5 => {
            if !check_brand(scope, global, this.into(), "ImageData") {
                return;
            }
            let is_cs = kind == 5;
            if let Some(slot) = lift_slot(scope, global, this) {
                let hit = if is_cs {
                    get_prop(scope, slot, "colorSpace").filter(|v| v.is_string())
                } else {
                    get_prop(scope, slot, "data").filter(|v| !v.is_undefined())
                };
                if let Some(v) = hit {
                    rv.set(v);
                    return;
                }
            }
            let fallback: Local<v8::Value> = if is_cs {
                v8_str(scope, "srgb").into()
            } else {
                obj_helpers(scope, global)
                    .and_then(|h| get_own_desc(scope, &h, this, "data"))
                    .and_then(|d| get_prop(scope, d, "value"))
                    .unwrap_or_else(|| v8::undefined(scope).into())
            };
            rv.set(fallback);
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_ms_get_track_by_id(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv);
    let this = args.this();
    if !check_obj(scope, this.into())
        || !require_args(scope, &args, 1, "getTrackById", "MediaStream")
    {
        return;
    }
    let Some(ws) = args.get(0).to_string(scope) else {
        return;
    };
    let want = ws.to_rust_string_lossy(scope);
    if let Some(arr) = call_method(scope, this, "getTracks", &[])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..arr.length() {
            if let Some(t) = arr.get_index(scope, i).and_then(as_obj) {
                if get_prop(scope, t, "id")
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == want)
                {
                    rv.set(t.into());
                    return;
                }
            }
        }
    }
    rv.set(v8::null(scope).into());
}

fn plain_to_json<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Option<Local<'s, v8::Value>>,
) -> Local<'s, v8::Object> {
    let Some(o) = val.and_then(as_obj) else {
        return v8::Object::new(scope);
    };
    if let Some(j) = call_method(scope, o, "toJSON", &[]).and_then(as_obj) {
        return j;
    }
    let out = v8::Object::new(scope);
    if let Some(keys) = o.get_property_names(scope, v8::GetPropertyNamesArgs::default()) {
        for i in 0..keys.length().min(65_536) {
            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                break;
            }
            let Some(k) = keys.get_index(scope, i) else {
                continue;
            };
            v8::tc_scope!(let tc, scope);
            let Some(prop_v) = o.get(tc, k) else {
                if !tc.can_continue() {
                    break;
                }
                tc.reset();
                continue;
            };
            if !prop_v.is_function() {
                out.set(tc, k, prop_v);
            }
        }
    }
    out
}

fn copy_fields(
    scope: &mut v8::PinScope<'_, '_>,
    src: Local<v8::Object>,
    dst: Local<v8::Object>,
    keys: &str,
) {
    for k in keys.split_whitespace() {
        let v = get_prop(scope, src, k).unwrap_or_else(|| v8::undefined(scope).into());
        set_prop(scope, dst, k, v);
    }
}

const TO_JSON_FIELDS: [&str; 4] = [
    "accuracy latitude longitude altitude altitudeAccuracy heading speed",
    "navigationStart unloadEventStart unloadEventEnd redirectStart redirectEnd fetchStart domainLookupStart domainLookupEnd connectStart connectEnd secureConnectionStart requestStart responseStart responseEnd domLoading domInteractive domContentLoadedEventStart domContentLoadedEventEnd domComplete loadEventStart loadEventEnd",
    "type redirectCount",
    "name entryType startTime duration paintTime presentationTime",
];

// 0=GeolocationCoordinates, 1=GeolocationPosition, 2=PerformanceTiming,
// 3=PerformanceNavigation, 4=Performance, 5=PerformancePaintTiming,
// 6=InteractionContentfulPaint
unsafe extern "C" fn cb_to_json(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let brand = match kind {
        2 => Some("PerformanceTiming"),
        3 => Some("PerformanceNavigation"),
        4 => Some("Performance"),
        6 => Some("InteractionContentfulPaint"),
        _ => None,
    };
    if let Some(cn) = brand {
        if !check_brand(scope, global, this.into(), cn) {
            return;
        }
    }
    match kind {
        1 => {
            let out = v8::Object::new(scope);
            let coords_v =
                get_prop(scope, this, "coords").unwrap_or_else(|| v8::undefined(scope).into());
            let coords_j = as_obj(coords_v)
                .and_then(|co| call_method(scope, co, "toJSON", &[]))
                .unwrap_or(coords_v);
            let ts =
                get_prop(scope, this, "timestamp").unwrap_or_else(|| v8::undefined(scope).into());
            set_prop(scope, out, "coords", coords_j);
            set_prop(scope, out, "timestamp", ts);
            rv.set(out.into());
        }
        4 => {
            let out = v8::Object::new(scope);
            let to =
                get_prop(scope, this, "timeOrigin").unwrap_or_else(|| v8::undefined(scope).into());
            let t_raw = get_prop(scope, this, "timing");
            let timing_j = plain_to_json(scope, t_raw);
            let n_raw = get_prop(scope, this, "navigation");
            let nav_j = plain_to_json(scope, n_raw);
            let ec = v8::Object::new(scope);
            set_prop(scope, out, "timeOrigin", to);
            set_prop(scope, out, "timing", timing_j.into());
            set_prop(scope, out, "navigation", nav_j.into());
            set_prop(scope, out, "eventCounts", ec.into());
            rv.set(out.into());
        }
        6 => {
            let base_opt = {
                v8::tc_scope!(let tc, scope);
                let res = proto_of(tc, global, "PerformanceEntry")
                    .and_then(|p| get_fn(tc, p, "toJSON"))
                    .and_then(|f| f.call(tc, this.into(), &[]))
                    .and_then(as_obj);
                if tc.has_caught() {
                    tc.reset();
                    None
                } else {
                    res
                }
            };
            let base = base_opt.unwrap_or_else(|| {
                let o = v8::Object::new(scope);
                let one = v8::Integer::new(scope, 1);
                set_prop(scope, o, "navigationId", one.into());
                o
            });
            copy_fields(
                scope,
                this,
                base,
                "largestContentfulPaint interactionId paintTime presentationTime",
            );
            rv.set(base.into());
        }
        _ => {
            let idx = match kind {
                2 => 1,
                3 => 2,
                5 => 3,
                _ => 0,
            };
            let out = v8::Object::new(scope);
            copy_fields(scope, this, out, TO_JSON_FIELDS[idx]);
            rv.set(out.into());
        }
    }
}

// ---------------------------------------------------------------------------
// 2. CSS / SVG / PutForwards
// ---------------------------------------------------------------------------

fn read_css_text(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>) -> String {
    v8::tc_scope!(let tc, scope);
    let Some(v) = get_prop(tc, this, "cssText") else {
        tc.reset();
        return String::new();
    };
    if !v.boolean_value(tc) {
        return String::new();
    }
    v.to_string(tc)
        .map(|s| s.to_rust_string_lossy(tc))
        .unwrap_or_default()
}

// 0..=2: CSSFontPaletteValuesRule.{fontFamily,basePalette,overrideColors}
// 3..=4: CSSScopeRule.{start,end}, 5: CSSKeyframesRule.length,
// 6: CSSStyleDeclaration.parentRule, 7: CSSStyleDeclaration.cssFloat getter
unsafe extern "C" fn cb_css_rule_get(info: *const FunctionCallbackInfo) {
    static RE_LIST: [OnceLock<Regex>; 5] = [const { OnceLock::new() }; 5];
    const PATS: [&str; 5] = [
        r"(?i)font-family\s*:\s*([^;}]+)",
        r"(?i)base-palette\s*:\s*([^;}]+)",
        r"(?i)override-colors\s*:\s*([^;}]+)",
        r"(?i)@scope\s*\(([^)]*)\)",
        r"(?i)@scope\s*(?:\([^)]*\))?\s*to\s*\(([^)]*)\)",
    ];
    cb_enter!(info => scope, args, rv);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(0);
    match kind {
        0..=4 => {
            let idx = kind as usize;
            let re = RE_LIST[idx].get_or_init(|| Regex::new(PATS[idx]).unwrap());
            let text = read_css_text(scope, this);
            let m = re.captures(&text).and_then(|c| c.get(1));
            if kind <= 2 {
                let val = m
                    .map(|m| m.as_str().trim().trim_matches(|ch| ch == '"' || ch == '\''))
                    .unwrap_or("");
                rv.set(v8_str(scope, val).into());
            } else if let Some(m) = m {
                rv.set(v8_str(scope, m.as_str().trim()).into());
            } else {
                rv.set(v8::null(scope).into());
            }
        }
        5 => {
            let len = get_obj(scope, this, "cssRules")
                .and_then(|r| get_prop(scope, r, "length"))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            rv.set(len);
        }
        6 => {
            let val = get_prop(scope, this, "_parentRule")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(val);
        }
        7 => {
            let fk = v8_str(scope, "float");
            if let Some(v) = call_method(scope, this, "getPropertyValue", &[fk.into()]) {
                rv.set(v);
            }
        }
        _ => {}
    }
}

// 0: media.mediaText, 1: style.cssText, 2: noop, 3: relList.value, 7: setProperty("float", sv)
unsafe extern "C" fn cb_putforward_set(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let Some(sv) = args.get(0).to_string(scope) else {
        return;
    };
    let (prop, sub) = match args.data().int32_value(scope).unwrap_or(-1) {
        0 => ("media", "mediaText"),
        1 => ("style", "cssText"),
        3 => ("relList", "value"),
        7 => {
            let fk = v8_str(scope, "float");
            let _ = call_method(scope, this, "setProperty", &[fk.into(), sv.into()]);
            return;
        }
        _ => return,
    };
    if let Some(target) = get_obj(scope, this, prop) {
        set_prop(scope, target, sub, sv.into());
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub(super) fn install_tail_media_css(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
) {
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let z: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let nv: Local<v8::Value> = v8::null(scope).into();
    let empty: Local<v8::Value> = v8::String::empty(scope).into();
    let fmt: Local<v8::Value> = v8_str(scope, "rgba-unorm8").into();
    let vals = [z, nv, empty];

    for &(cn, prop, kind) in &[
        ("File", "lastModifiedDate", 3),
        ("ImageData", "colorSpace", 5),
        ("InteractionContentfulPaint", "paintTime", 0),
        ("PerformanceSoftNavigation", "paintTime", 1),
        ("PerformancePaintTiming", "paintTime", 2),
    ] {
        if let Some(p) = proto_of(scope, global, cn) {
            def_ro_i32(scope, p, prop, cb_media_prop_get, kind);
        }
    }
    if let Some(p) = proto_of(scope, global, "ImageData") {
        install_ro_const(scope, global, p, "pixelFormat", fmt);
        def_ro_i32(scope, p, "data", cb_media_prop_get, 4);
    }
    for &(cn, prop, vi) in &[
        ("File", "webkitRelativePath", 2),
        ("VideoPlaybackQuality", "totalVideoFrames", 0),
        ("VideoPlaybackQuality", "droppedVideoFrames", 0),
        ("VideoPlaybackQuality", "corruptedVideoFrames", 0),
        ("PerformancePaintTiming", "presentationTime", 1),
        ("Performance", "interactionCount", 0),
        ("CSSImportRule", "supportsText", 1),
    ] {
        if let Some(p) = proto_of(scope, global, cn) {
            install_ro_const(scope, global, p, prop, vals[vi]);
        }
    }
    for &(cn, prop, kind) in &[
        ("MediaMetadata", "chapterInfo", 0),
        ("VideoPlaybackQuality", "creationTime", 10),
        ("CSSStyleRule", "styleMap", 11),
        ("SVGGeometryElement", "pathLength", 12),
    ] {
        if let Some(p) = proto_of(scope, global, cn) {
            def_slot_lazy(scope, p, prop, wm_slot, kind);
        }
    }
    if let Some(p) = proto_of(scope, global, "MediaStream") {
        def_method_if_missing(scope, p, "getTrackById", 1, cb_ms_get_track_by_id, None);
    }
    for &(cn, prop, vi) in &[
        ("InteractionContentfulPaint", "interactionId", 0),
        ("InteractionContentfulPaint", "presentationTime", 1),
        ("InteractionContentfulPaint", "largestContentfulPaint", 0),
        ("PerformanceSoftNavigation", "interactionId", 0),
        ("PerformanceSoftNavigation", "presentationTime", 1),
        ("PerformanceSoftNavigation", "navigationType", 2),
    ] {
        def_brand_ro_const(scope, global, cn, prop, vals[vi]);
    }
    def_brand_method_const(
        scope,
        global,
        "PerformanceSoftNavigation",
        "getLargestInteractionContentfulPaint",
        0,
        nv,
    );
    for (flag, cn) in [
        "GeolocationCoordinates",
        "GeolocationPosition",
        "PerformanceTiming",
        "PerformanceNavigation",
        "Performance",
        "PerformancePaintTiming",
        "InteractionContentfulPaint",
    ]
    .iter()
    .enumerate()
    {
        if let Some(p) = proto_of(scope, global, cn) {
            def_m_i32(scope, p, "toJSON", 0, cb_to_json, flag as i32);
        }
    }
    for &(cn, order) in &[
        (
            "InteractionContentfulPaint",
            "largestContentfulPaint interactionId paintTime presentationTime toJSON constructor",
        ),
        (
            "PerformanceSoftNavigation",
            "navigationType interactionId paintTime presentationTime getLargestInteractionContentfulPaint constructor",
        ),
    ] {
        if let Some(p) = proto_of(scope, global, cn) {
            seat_proto_str(scope, p, order);
        }
    }
    for &(cn, name, kind) in &[
        ("CSSFontPaletteValuesRule", "fontFamily", 0),
        ("CSSFontPaletteValuesRule", "basePalette", 1),
        ("CSSFontPaletteValuesRule", "overrideColors", 2),
        ("CSSScopeRule", "start", 3),
        ("CSSScopeRule", "end", 4),
        ("CSSKeyframesRule", "length", 5),
        ("CSSStyleDeclaration", "parentRule", 6),
    ] {
        if let Some(p) = proto_of(scope, global, cn) {
            def_ro_i32(scope, p, name, cb_css_rule_get, kind);
        }
    }
    if let Some(p) = proto_of(scope, global, "CSSStyleDeclaration") {
        let d7 = v8::Integer::new(scope, 7);
        def_rw_if_missing(
            scope,
            p,
            "cssFloat",
            cb_css_rule_get,
            cb_putforward_set,
            Some(d7.into()),
        );
    }
    if let Some(p) = proto_of(scope, global, "SVGGeometryElement") {
        let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
        def_method_const(scope, global, p, "isPointInFill", 0, fv);
        def_method_const(scope, global, p, "isPointInStroke", 0, fv);
    }

    if let Some(helpers) = obj_helpers(scope, global) {
        for &(cn, name, kind) in &[
            ("CSSImportRule", "media", 0),
            ("CSSMediaRule", "media", 0),
            ("CSSKeyframeRule", "style", 1),
            ("CSSPageRule", "style", 1),
            ("CSSStyleRule", "style", 1),
            ("CSSPageRule", "selectorText", 2),
            ("SVGAElement", "relList", 3),
        ] {
            let Some(p) = proto_of(scope, global, cn) else {
                continue;
            };
            let Some(desc) = get_own_desc(scope, &helpers, p, name) else {
                continue;
            };
            let has_set = get_prop(scope, desc, "set").is_some_and(|v| v.is_function());
            if let (Some(gf), false) = (get_fn(scope, desc, "get"), has_set) {
                let d = v8::Integer::new(scope, kind);
                if let Some(sf) = make_native_fn(
                    scope,
                    cb_putforward_set,
                    &format!("set {name}"),
                    1,
                    Some(d.into()),
                ) {
                    let nk: Local<Name> = v8_str(scope, name).into();
                    define_accessor(scope, p, nk, Some(gf), Some(sf));
                }
            }
        }
    }
}
