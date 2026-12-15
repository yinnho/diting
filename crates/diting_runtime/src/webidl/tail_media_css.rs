//! Native Rust implementation of `tail_members.js` Part 2 (Phase D1b):
//! File/ImageData/Media/Performance/Geolocation, CSS/SVG/PutForwards,
//! static methods (`HTMLScriptElement.supports`, `BluetoothUUID`, `IdentityProvider`,
//! `MediaSource`, `RestrictionTarget`), and transports + `AudioPlaybackStats`.

use super::convert::illegal_invocation as illegal;
use super::finalize::obj_helpers;
use super::finalize_window::{make_native_fn, RawCb};
use super::htmlelement_api::get_own_desc;
use super::tail_dom_canvas::{
    alloc_pair_slot, alloc_patch_slot, bag_sub, check_obj, def_method_if_missing,
    def_ro_if_missing, def_rw_if_missing, define_accessor, install_ro_const, proto_of,
    read_patch_slot, require_args, seat_proto_order,
};
use super::value_families::is_instance_of_global;
use regex::Regex;
use std::sync::OnceLock;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

pub(crate) fn tail_media_css_external_refs() -> [RawCb; 24] {
    [
        cb_file_last_modified_date,
        cb_imagedata_data_get,
        cb_imagedata_colorspace_get,
        cb_slot_lazy_get,
        cb_vpq_creation_time,
        cb_ms_get_track_by_id,
        cb_ppt_paint_time,
        cb_ppt_to_json,
        cb_brand_ro_const,
        cb_brand_paint_time,
        cb_icp_to_json,
        cb_psn_get_licp,
        cb_perf_to_json,
        cb_geo_to_json,
        cb_css_fpvr_get,
        cb_css_kf_length,
        cb_css_scope_get,
        cb_css_style_rule_map,
        cb_css_decl_parent_rule,
        cb_css_decl_float_get,
        cb_css_decl_float_set,
        cb_svg_path_length,
        cb_svg_point_in_false,
        cb_putforward_set,
    ]
}

// ---------------------------------------------------------------------------
// 1. File / ImageData / Media / Performance / Geolocation
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_file_last_modified_date(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let lk = v8::String::new(scope, "lastModified").unwrap();
    let lm = this
        .get(scope, lk.into())
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::NAN);
    if let Some(d) = v8::Date::new(scope, lm) {
        ReturnValue::from_function_callback_info(info).set(d.into());
    }
}

unsafe extern "C" fn cb_imagedata_data_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(scope, global, this.into(), "ImageData") {
        illegal(scope);
        return;
    }
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(slot) =
        super::blob_form_d1e::call_global(scope, global, "__diting_liftSlot", &[this.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(v) =
            super::blob_form_d1e::get_prop(scope, slot, "data").filter(|v| !v.is_undefined())
        {
            rv.set(v);
            return;
        }
    }
    let Some(helpers) = obj_helpers(scope, global) else {
        return;
    };
    if let Some(desc) = get_own_desc(scope, &helpers, this, "data") {
        let vk = v8::String::new(scope, "value").unwrap();
        if let Some(v) = desc.get(scope, vk.into()) {
            rv.set(v);
            return;
        }
    }
    rv.set(v8::undefined(scope).into());
}

unsafe extern "C" fn cb_imagedata_colorspace_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(scope, global, this.into(), "ImageData") {
        illegal(scope);
        return;
    }
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(slot) =
        super::blob_form_d1e::call_global(scope, global, "__diting_liftSlot", &[this.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(v) =
            super::blob_form_d1e::get_prop(scope, slot, "colorSpace").filter(|v| v.is_string())
        {
            rv.set(v);
            return;
        }
    }
    let srgb = v8::String::new(scope, "srgb").unwrap();
    rv.set(srgb.into());
}

// Lazy per-instance slot getter. Data = (wm_slot << 4) | kind:
// 0: MediaMetadata.chapterInfo -> []
// 1: WebTransport.incomingUnidirectionalStreams -> new ReadableStream()
// 2: WebTransport.incomingBidirectionalStreams -> new ReadableStream()
// 3: GPUAdapter.features -> new Set()
// 4: GPUAdapter.limits -> {}
// 5: GPUAdapter.info -> { vendor:'', architecture:'', device:'', description:'' }
// 6: WritableStreamDefaultController.signal -> new AbortController().signal
// 7: ViewTransition.types -> new Set()
pub(super) unsafe extern "C" fn cb_slot_lazy_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 4;
    let kind = packed & 0xf;
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(vbag) = bag_sub(scope, wm, this.into(), "v") else {
        return;
    };
    let key = match kind {
        0 => "ch",
        1 => "iu",
        2 => "ib",
        3 => "f",
        4 => "l",
        5 => "i",
        6 => "sig",
        7 => "ty",
        _ => return,
    };
    let kk = v8::String::new(scope, key).unwrap();
    if let Some(v) = vbag.get(scope, kk.into()) {
        if v.boolean_value(scope) {
            ReturnValue::from_function_callback_info(info).set(v);
            return;
        }
    }
    let created: Option<Local<v8::Value>> = match kind {
        0 => Some(v8::Array::new(scope, 0).into()),
        1 | 2 => {
            let rk = v8::String::new(scope, "ReadableStream").unwrap();
            global
                .get(scope, rk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[]))
                .map(Into::into)
        }
        3 | 7 => Some(v8::Set::new(scope).into()),
        4 => Some(v8::Object::new(scope).into()),
        5 => {
            let o = v8::Object::new(scope);
            let empty = v8::String::empty(scope);
            for field in ["vendor", "architecture", "device", "description"] {
                let fk = v8::String::new(scope, field).unwrap();
                o.set(scope, fk.into(), empty.into());
            }
            Some(o.into())
        }
        6 => {
            let pk = v8::String::new(scope, "diting:ws_ctrl_signal").unwrap();
            let priv_k = v8::Private::for_api(scope, Some(pk));
            if let Some(sig) = this
                .get_private(scope, priv_k)
                .filter(|v| !v.is_null_or_undefined())
            {
                Some(sig)
            } else {
                let ak = v8::String::new(scope, "AbortController").unwrap();
                let sk = v8::String::new(scope, "signal").unwrap();
                global
                    .get(scope, ak.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|c| c.new_instance(scope, &[]))
                    .and_then(|ac| ac.get(scope, sk.into()))
            }
        }
        _ => None,
    };
    if let Some(val) = created {
        vbag.set(scope, kk.into(), val);
        ReturnValue::from_function_callback_info(info).set(val);
    }
}

unsafe extern "C" fn cb_vpq_creation_time(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(vbag) = bag_sub(scope, wm, this.into(), "v") else {
        return;
    };
    let tk = v8::String::new(scope, "t").unwrap();
    if let Some(v) = vbag.get(scope, tk.into()) {
        if !v.is_undefined() {
            ReturnValue::from_function_callback_info(info).set(v);
            return;
        }
    }
    let pk = v8::String::new(scope, "performance").unwrap();
    let nk = v8::String::new(scope, "now").unwrap();
    let now = global
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| {
            let f = Local::<v8::Function>::try_from(p.get(scope, nk.into())?).ok()?;
            f.call(scope, p.into(), &[])
        })
        .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
    vbag.set(scope, tk.into(), now);
    ReturnValue::from_function_callback_info(info).set(now);
}

unsafe extern "C" fn cb_ms_get_track_by_id(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    if !require_args(scope, &args, 1, "getTrackById", "MediaStream") {
        return;
    }
    let Some(ws) = args.get(0).to_string(scope) else {
        return;
    };
    let want = ws.to_rust_string_lossy(scope);
    let gk = v8::String::new(scope, "getTracks").unwrap();
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(gf) = this
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(arr) = gf
            .call(scope, this.into(), &[])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let ik = v8::String::new(scope, "id").unwrap();
            for i in 0..arr.length() {
                if let Some(t) = arr
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(idv) = t.get(scope, ik.into()) {
                        if idv.is_string() && idv.to_rust_string_lossy(scope) == want {
                            rv.set(t.into());
                            return;
                        }
                    }
                }
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_ppt_paint_time(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let sk = v8::String::new(scope, "startTime").unwrap();
    if let Some(v) = this.get(scope, sk.into()) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

unsafe extern "C" fn cb_ppt_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let out = v8::Object::new(scope);
    for field in [
        "name",
        "entryType",
        "startTime",
        "duration",
        "paintTime",
        "presentationTime",
    ] {
        let fk = v8::String::new(scope, field).unwrap();
        let v = this
            .get(scope, fk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        out.set(scope, fk.into(), v);
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

// Brand-checked constant getter: data = pair_slot([ctor_name, const_val])
unsafe extern "C" fn cb_brand_ro_const(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(pair) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let cn = pair
        .get_index(scope, 0)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !is_instance_of_global(scope, global, args.this().into(), &cn) {
        illegal(scope);
        return;
    }
    if let Some(val) = pair.get_index(scope, 1) {
        ReturnValue::from_function_callback_info(info).set(val);
    }
}

unsafe extern "C" fn cb_brand_paint_time(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let cn = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "InteractionContentfulPaint"
    } else {
        "PerformanceSoftNavigation"
    };
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), cn) {
        illegal(scope);
        return;
    }
    let num = {
        v8::tc_scope!(let tc, scope);
        let sk = v8::String::new(tc, "startTime").unwrap();
        let res = this
            .get(tc, sk.into())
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
    ReturnValue::from_function_callback_info(info).set(v8::Number::new(scope, num).into());
}

unsafe extern "C" fn cb_icp_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "InteractionContentfulPaint") {
        illegal(scope);
        return;
    }
    let base_opt = {
        v8::tc_scope!(let tc, scope);
        let res = proto_of(tc, global, "PerformanceEntry")
            .and_then(|p| {
                let tk = v8::String::new(tc, "toJSON").unwrap();
                Local::<v8::Function>::try_from(p.get(tc, tk.into())?).ok()
            })
            .and_then(|f| f.call(tc, this.into(), &[]))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            res
        }
    };
    let base = base_opt.unwrap_or_else(|| {
        let obj = v8::Object::new(scope);
        let nk = v8::String::new(scope, "navigationId").unwrap();
        let one = v8::Integer::new(scope, 1);
        obj.set(scope, nk.into(), one.into());
        obj
    });
    for field in [
        "largestContentfulPaint",
        "interactionId",
        "paintTime",
        "presentationTime",
    ] {
        let fk = v8::String::new(scope, field).unwrap();
        let v = this
            .get(scope, fk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        base.set(scope, fk.into(), v);
    }
    ReturnValue::from_function_callback_info(info).set(base.into());
}

unsafe extern "C" fn cb_psn_get_licp(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(
        scope,
        global,
        args.this().into(),
        "PerformanceSoftNavigation",
    ) {
        illegal(scope);
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

fn plain_to_json<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Option<Local<'s, v8::Value>>,
) -> Local<'s, v8::Object> {
    let Some(v) = val else {
        return v8::Object::new(scope);
    };
    let Ok(o) = Local::<v8::Object>::try_from(v) else {
        return v8::Object::new(scope);
    };
    let tk = v8::String::new(scope, "toJSON").unwrap();
    if let Some(tf) = o
        .get(scope, tk.into())
        .and_then(|x| Local::<v8::Function>::try_from(x).ok())
    {
        if let Some(j) = tf
            .call(scope, o.into(), &[])
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        {
            return j;
        }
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

pub(super) unsafe extern "C" fn cb_perf_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(scope, global, this.into(), "Performance") {
        illegal(scope);
        return;
    }
    let out = v8::Object::new(scope);
    let tok = v8::String::new(scope, "timeOrigin").unwrap();
    let tk = v8::String::new(scope, "timing").unwrap();
    let nk = v8::String::new(scope, "navigation").unwrap();
    let ek = v8::String::new(scope, "eventCounts").unwrap();
    let time_origin = this
        .get(scope, tok.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let timing_v = this.get(scope, tk.into());
    let nav_v = this.get(scope, nk.into());
    let timing_j = plain_to_json(scope, timing_v);
    let nav_j = plain_to_json(scope, nav_v);
    let ec = v8::Object::new(scope);
    out.set(scope, tok.into(), time_origin);
    out.set(scope, tk.into(), timing_j.into());
    out.set(scope, nk.into(), nav_j.into());
    out.set(scope, ek.into(), ec.into());
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_geo_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    if kind == 2 && !is_instance_of_global(scope, global, this.into(), "PerformanceTiming") {
        illegal(scope);
        return;
    }
    if kind == 3 && !is_instance_of_global(scope, global, this.into(), "PerformanceNavigation") {
        illegal(scope);
        return;
    }
    let out = v8::Object::new(scope);
    if kind == 1 {
        let ck = v8::String::new(scope, "coords").unwrap();
        let tsk = v8::String::new(scope, "timestamp").unwrap();
        let coords_v = this
            .get(scope, ck.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        let coords_j = Local::<v8::Object>::try_from(coords_v)
            .ok()
            .and_then(|co| {
                let tj = v8::String::new(scope, "toJSON").unwrap();
                let f = Local::<v8::Function>::try_from(co.get(scope, tj.into())?).ok()?;
                f.call(scope, co.into(), &[])
            })
            .unwrap_or(coords_v);
        let ts = this
            .get(scope, tsk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        out.set(scope, ck.into(), coords_j);
        out.set(scope, tsk.into(), ts);
    } else {
        let keys: &[&str] = match kind {
            2 => &[
                "navigationStart",
                "unloadEventStart",
                "unloadEventEnd",
                "redirectStart",
                "redirectEnd",
                "fetchStart",
                "domainLookupStart",
                "domainLookupEnd",
                "connectStart",
                "connectEnd",
                "secureConnectionStart",
                "requestStart",
                "responseStart",
                "responseEnd",
                "domLoading",
                "domInteractive",
                "domContentLoadedEventStart",
                "domContentLoadedEventEnd",
                "domComplete",
                "loadEventStart",
                "loadEventEnd",
            ],
            3 => &["type", "redirectCount"],
            _ => &[
                "accuracy",
                "latitude",
                "longitude",
                "altitude",
                "altitudeAccuracy",
                "heading",
                "speed",
            ],
        };
        for &k in keys {
            let ks = v8::String::new(scope, k).unwrap();
            let v = this
                .get(scope, ks.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            out.set(scope, ks.into(), v);
        }
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

// ---------------------------------------------------------------------------
// 2. CSS / SVG / PutForwards
// ---------------------------------------------------------------------------

fn read_css_text(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>) -> String {
    v8::tc_scope!(let tc, scope);
    let k = v8::String::new(tc, "cssText").unwrap();
    let Some(v) = this.get(tc, k.into()) else {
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

unsafe extern "C" fn cb_css_fpvr_get(info: *const FunctionCallbackInfo) {
    static RE_FF: OnceLock<Regex> = OnceLock::new();
    static RE_BP: OnceLock<Regex> = OnceLock::new();
    static RE_OC: OnceLock<Regex> = OnceLock::new();
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let re = match kind {
        0 => RE_FF.get_or_init(|| Regex::new(r"(?i)font-family\s*:\s*([^;}]+)").unwrap()),
        1 => RE_BP.get_or_init(|| Regex::new(r"(?i)base-palette\s*:\s*([^;}]+)").unwrap()),
        _ => RE_OC.get_or_init(|| Regex::new(r"(?i)override-colors\s*:\s*([^;}]+)").unwrap()),
    };
    let text = read_css_text(scope, this);
    let val = re
        .captures(&text)
        .and_then(|c| c.get(1))
        .map(|m| {
            let t = m.as_str().trim();
            t.trim_matches(|ch| ch == '"' || ch == '\'')
        })
        .unwrap_or("");
    let s = v8::String::new(scope, val).unwrap();
    ReturnValue::from_function_callback_info(info).set(s.into());
}

unsafe extern "C" fn cb_css_kf_length(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let rk = v8::String::new(scope, "cssRules").unwrap();
    let lk = v8::String::new(scope, "length").unwrap();
    let len = this
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|r| r.get(scope, lk.into()))
        .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
    ReturnValue::from_function_callback_info(info).set(len);
}

unsafe extern "C" fn cb_css_scope_get(info: *const FunctionCallbackInfo) {
    static RE_START: OnceLock<Regex> = OnceLock::new();
    static RE_END: OnceLock<Regex> = OnceLock::new();
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let is_end = args.data().int32_value(scope).unwrap_or(0) != 0;
    let re = if is_end {
        RE_END
            .get_or_init(|| Regex::new(r"(?i)@scope\s*(?:\([^)]*\))?\s*to\s*\(([^)]*)\)").unwrap())
    } else {
        RE_START.get_or_init(|| Regex::new(r"(?i)@scope\s*\(([^)]*)\)").unwrap())
    };
    let text = read_css_text(scope, this);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(m) = re.captures(&text).and_then(|c| c.get(1)) {
        let s = v8::String::new(scope, m.as_str().trim()).unwrap();
        rv.set(s.into());
    } else {
        rv.set(v8::null(scope).into());
    }
}

unsafe extern "C" fn cb_css_style_rule_map(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(vbag) = bag_sub(scope, wm, this.into(), "v") else {
        return;
    };
    let smk = v8::String::new(scope, "sm").unwrap();
    if let Some(v) = vbag.get(scope, smk.into()) {
        if v.boolean_value(scope) {
            ReturnValue::from_function_callback_info(info).set(v);
            return;
        }
    }
    let dk = v8::String::new(scope, "document").unwrap();
    let cek = v8::String::new(scope, "createElement").unwrap();
    let Some(doc) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(cef) = doc
        .get(scope, cek.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let div = v8::String::new(scope, "div").unwrap();
    let Some(el) = cef
        .call(scope, doc.into(), &[div.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    {
        v8::tc_scope!(let tc, scope);
        let sk = v8::String::new(tc, "style").unwrap();
        let ck = v8::String::new(tc, "cssText").unwrap();
        if let (Some(src_st), Some(dst_st)) = (
            this.get(tc, sk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            el.get(tc, sk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            if let Some(ct) = src_st.get(tc, ck.into()) {
                dst_st.set(tc, ck.into(), ct);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    let amk = v8::String::new(scope, "attributeStyleMap").unwrap();
    if let Some(sm) = el.get(scope, amk.into()) {
        vbag.set(scope, smk.into(), sm);
        ReturnValue::from_function_callback_info(info).set(sm);
    }
}

unsafe extern "C" fn cb_css_decl_parent_rule(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let k = v8::String::new(scope, "_parentRule").unwrap();
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(v) = this.get(scope, k.into()) {
        if v.boolean_value(scope) {
            rv.set(v);
            return;
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_css_decl_float_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let gk = v8::String::new(scope, "getPropertyValue").unwrap();
    let fk = v8::String::new(scope, "float").unwrap();
    if let Some(gf) = this
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(v) = gf.call(scope, this.into(), &[fk.into()]) {
            ReturnValue::from_function_callback_info(info).set(v);
        }
    }
}

unsafe extern "C" fn cb_css_decl_float_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let Some(sv) = args.get(0).to_string(scope) else {
        return;
    };
    let sk = v8::String::new(scope, "setProperty").unwrap();
    let fk = v8::String::new(scope, "float").unwrap();
    if let Some(sf) = this
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = sf.call(scope, this.into(), &[fk.into(), sv.into()]);
    }
}

unsafe extern "C" fn cb_svg_path_length(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(vbag) = bag_sub(scope, wm, this.into(), "v") else {
        return;
    };
    let pk = v8::String::new(scope, "pl").unwrap();
    if let Some(v) = vbag.get(scope, pk.into()) {
        if v.boolean_value(scope) {
            ReturnValue::from_function_callback_info(info).set(v);
            return;
        }
    }
    let fk = v8::String::new(scope, "__diting_svgAnimNumber").unwrap();
    if let Some(f) = global
        .get(scope, fk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let nm = v8::String::new(scope, "pathLength").unwrap();
        let z = v8::Integer::new(scope, 0);
        if let Some(pl) = f.call(scope, global.into(), &[this.into(), nm.into(), z.into()]) {
            vbag.set(scope, pk.into(), pl);
            ReturnValue::from_function_callback_info(info).set(pl);
        }
    }
}

unsafe extern "C" fn cb_svg_point_in_false(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !check_obj(scope, args.this().into()) {
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, false).into());
}

// PutForwards setters:
// 0: this.media.mediaText = String(v)
// 1: this.style.cssText = String(v)
// 2: String(v) (CSSPageRule.selectorText)
// 3: this.relList.value = String(v)
unsafe extern "C" fn cb_putforward_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let Some(sv) = args.get(0).to_string(scope) else {
        return;
    };
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    let (prop, sub) = match kind {
        0 => ("media", "mediaText"),
        1 => ("style", "cssText"),
        2 => return,
        3 => ("relList", "value"),
        _ => return,
    };
    let pk = v8::String::new(scope, prop).unwrap();
    if let Some(target) = this
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let sk = v8::String::new(scope, sub).unwrap();
        target.set(scope, sk.into(), sv.into());
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

fn def_brand_ro_const(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    cn: &str,
    name: &str,
    val: Local<v8::Value>,
) {
    let Some(p) = proto_of(scope, global, cn) else {
        return;
    };
    let cns = v8::String::new(scope, cn).unwrap();
    let slot = alloc_pair_slot(scope, global, cns.into(), val);
    let data = v8::Integer::new(scope, slot);
    def_ro_if_missing(scope, p, name, cb_brand_ro_const, Some(data.into()));
}

pub(super) fn install_tail_media_css(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
) {
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let wm_smi = v8::Integer::new(scope, wm_slot);

    // 1. File / ImageData / Media / Performance / Geolocation
    if let Some(p) = proto_of(scope, global, "File") {
        def_ro_if_missing(
            scope,
            p,
            "lastModifiedDate",
            cb_file_last_modified_date,
            None,
        );
        let empty = v8::String::empty(scope);
        install_ro_const(scope, global, p, "webkitRelativePath", empty.into());
    }
    if let Some(p) = proto_of(scope, global, "ImageData") {
        let fmt = v8::String::new(scope, "rgba-unorm8").unwrap();
        def_ro_if_missing(scope, p, "colorSpace", cb_imagedata_colorspace_get, None);
        install_ro_const(scope, global, p, "pixelFormat", fmt.into());
        def_ro_if_missing(scope, p, "data", cb_imagedata_data_get, None);
    }
    if let Some(p) = proto_of(scope, global, "MediaMetadata") {
        let d = v8::Integer::new(scope, wm_slot << 4);
        def_ro_if_missing(scope, p, "chapterInfo", cb_slot_lazy_get, Some(d.into()));
    }
    if let Some(p) = proto_of(scope, global, "VideoPlaybackQuality") {
        def_ro_if_missing(
            scope,
            p,
            "creationTime",
            cb_vpq_creation_time,
            Some(wm_smi.into()),
        );
        let z = v8::Integer::new(scope, 0);
        for k in [
            "totalVideoFrames",
            "droppedVideoFrames",
            "corruptedVideoFrames",
        ] {
            install_ro_const(scope, global, p, k, z.into());
        }
    }
    if let Some(p) = proto_of(scope, global, "MediaStream") {
        def_method_if_missing(scope, p, "getTrackById", 1, cb_ms_get_track_by_id, None);
    }
    if let Some(p) = proto_of(scope, global, "PerformancePaintTiming") {
        def_ro_if_missing(scope, p, "paintTime", cb_ppt_paint_time, None);
        let nv = v8::null(scope);
        install_ro_const(scope, global, p, "presentationTime", nv.into());
        def_method_if_missing(scope, p, "toJSON", 0, cb_ppt_to_json, None);
    }
    for (idx, cn) in ["InteractionContentfulPaint", "PerformanceSoftNavigation"]
        .iter()
        .enumerate()
    {
        let z = v8::Integer::new(scope, 0);
        let nv = v8::null(scope);
        def_brand_ro_const(scope, global, cn, "interactionId", z.into());
        if let Some(p) = proto_of(scope, global, cn) {
            let d = v8::Integer::new(scope, idx as i32);
            def_ro_if_missing(scope, p, "paintTime", cb_brand_paint_time, Some(d.into()));
        }
        def_brand_ro_const(scope, global, cn, "presentationTime", nv.into());
    }
    let z0 = v8::Integer::new(scope, 0);
    def_brand_ro_const(
        scope,
        global,
        "InteractionContentfulPaint",
        "largestContentfulPaint",
        z0.into(),
    );
    let empty0 = v8::String::empty(scope);
    def_brand_ro_const(
        scope,
        global,
        "PerformanceSoftNavigation",
        "navigationType",
        empty0.into(),
    );
    if let Some(p) = proto_of(scope, global, "InteractionContentfulPaint") {
        def_method_if_missing(scope, p, "toJSON", 0, cb_icp_to_json, None);
        seat_proto_order(
            scope,
            p,
            &[
                "largestContentfulPaint",
                "interactionId",
                "paintTime",
                "presentationTime",
                "toJSON",
                "constructor",
            ],
        );
    }
    if let Some(p) = proto_of(scope, global, "PerformanceSoftNavigation") {
        def_method_if_missing(
            scope,
            p,
            "getLargestInteractionContentfulPaint",
            0,
            cb_psn_get_licp,
            None,
        );
        seat_proto_order(
            scope,
            p,
            &[
                "navigationType",
                "interactionId",
                "paintTime",
                "presentationTime",
                "getLargestInteractionContentfulPaint",
                "constructor",
            ],
        );
    }
    if let Some(p) = proto_of(scope, global, "Performance") {
        let z = v8::Integer::new(scope, 0);
        install_ro_const(scope, global, p, "interactionCount", z.into());
        def_method_if_missing(scope, p, "toJSON", 0, cb_perf_to_json, None);
    }
    for (flag, cn) in [
        (0, "GeolocationCoordinates"),
        (1, "GeolocationPosition"),
        (2, "PerformanceTiming"),
        (3, "PerformanceNavigation"),
    ] {
        if let Some(p) = proto_of(scope, global, cn) {
            let d = v8::Integer::new(scope, flag);
            def_method_if_missing(scope, p, "toJSON", 0, cb_geo_to_json, Some(d.into()));
        }
    }

    // 2. CSS
    if let Some(p) = proto_of(scope, global, "CSSFontPaletteValuesRule") {
        for (i, name) in ["fontFamily", "basePalette", "overrideColors"]
            .iter()
            .enumerate()
        {
            let d = v8::Integer::new(scope, i as i32);
            def_ro_if_missing(scope, p, name, cb_css_fpvr_get, Some(d.into()));
        }
    }
    if let Some(p) = proto_of(scope, global, "CSSImportRule") {
        let nv = v8::null(scope);
        install_ro_const(scope, global, p, "supportsText", nv.into());
    }
    if let Some(p) = proto_of(scope, global, "CSSKeyframesRule") {
        def_ro_if_missing(scope, p, "length", cb_css_kf_length, None);
    }
    if let Some(p) = proto_of(scope, global, "CSSScopeRule") {
        let d0 = v8::Integer::new(scope, 0);
        let d1 = v8::Integer::new(scope, 1);
        def_ro_if_missing(scope, p, "start", cb_css_scope_get, Some(d0.into()));
        def_ro_if_missing(scope, p, "end", cb_css_scope_get, Some(d1.into()));
    }
    if let Some(p) = proto_of(scope, global, "CSSStyleRule") {
        def_ro_if_missing(
            scope,
            p,
            "styleMap",
            cb_css_style_rule_map,
            Some(wm_smi.into()),
        );
    }
    if let Some(p) = proto_of(scope, global, "CSSStyleDeclaration") {
        def_ro_if_missing(scope, p, "parentRule", cb_css_decl_parent_rule, None);
        def_rw_if_missing(
            scope,
            p,
            "cssFloat",
            cb_css_decl_float_get,
            cb_css_decl_float_set,
            None,
        );
    }

    // 3. SVG
    if let Some(p) = proto_of(scope, global, "SVGGeometryElement") {
        def_ro_if_missing(
            scope,
            p,
            "pathLength",
            cb_svg_path_length,
            Some(wm_smi.into()),
        );
        def_method_if_missing(scope, p, "isPointInFill", 0, cb_svg_point_in_false, None);
        def_method_if_missing(scope, p, "isPointInStroke", 0, cb_svg_point_in_false, None);
    }

    // 4. PutForwards setters
    if let Some(helpers) = obj_helpers(scope, global) {
        let gk = v8::String::new(scope, "get").unwrap();
        let sk = v8::String::new(scope, "set").unwrap();
        let pf_specs: &[(&str, &str, i32)] = &[
            ("CSSImportRule", "media", 0),
            ("CSSMediaRule", "media", 0),
            ("CSSKeyframeRule", "style", 1),
            ("CSSPageRule", "style", 1),
            ("CSSStyleRule", "style", 1),
            ("CSSPageRule", "selectorText", 2),
            ("SVGAElement", "relList", 3),
        ];
        for &(cn, name, kind) in pf_specs {
            let Some(p) = proto_of(scope, global, cn) else {
                continue;
            };
            let nk: Local<Name> = v8::String::new(scope, name).unwrap().into();
            let Some(desc) = get_own_desc(scope, &helpers, p, name) else {
                continue;
            };
            let existing_get = desc
                .get(scope, gk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
            let has_set = desc
                .get(scope, sk.into())
                .map(|v| v.is_function())
                .unwrap_or(false);
            if let (Some(gf), false) = (existing_get, has_set) {
                let d = v8::Integer::new(scope, kind);
                if let Some(sf) = make_native_fn(
                    scope,
                    cb_putforward_set,
                    &format!("set {name}"),
                    1,
                    Some(d.into()),
                ) {
                    define_accessor(scope, p, nk, Some(gf), Some(sf));
                }
            }
        }
    }
}
