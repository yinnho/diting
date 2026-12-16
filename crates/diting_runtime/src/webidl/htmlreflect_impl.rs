//! Element-specific non-uniform HTML behavior legs (Phase C3c-4b, companion to
//! `htmlreflect_api.rs`; replaces `platform/htmlreflect.impl.js`).

use super::convert::{dom_string, fail, throw_dom_exception, unsigned_long};
use super::finalize_window::{read_patch_slot, wm_get, wm_set, RawCb};
use super::reflect::{parse_int_attr, to_int32};
use super::value_families::{is_instance_of_global, require_args};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(super) fn htmlreflect_impl_external_refs() -> [RawCb; 3] {
    [cb_hr_get, cb_hr_set, cb_hr_call]
}

use super::v8_util::get_proto;

use super::v8_util::object_create;

pub(super) fn call_m<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<v8::Object>,
    name: &str,
    argv: &[Local<v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let k = v8::String::new(scope, name).unwrap();
    let f = Local::<v8::Function>::try_from(obj.get(scope, k.into())?).ok()?;
    f.call(scope, obj.into(), argv)
}

fn get_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str) -> Option<String> {
    let ak = v8::String::new(scope, attr).unwrap();
    let v = if super::blob_form_d1e::get_prop(scope, el, "_nid").is_some_and(|n| n.is_number()) {
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_d2::get_element_attr_native(scope, global, el, ak.into())?
    } else {
        call_m(scope, el, "getAttribute", &[ak.into()])?
    };
    if v.is_null_or_undefined() {
        None
    } else {
        Some(v.to_rust_string_lossy(scope))
    }
}

fn has_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str) -> bool {
    let ak = v8::String::new(scope, attr).unwrap();
    if super::blob_form_d1e::get_prop(scope, el, "_nid").is_some_and(|n| n.is_number()) {
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_d2::has_element_attr_native(scope, global, el, ak.into())
    } else {
        call_m(scope, el, "hasAttribute", &[ak.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
    }
}

fn set_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str, val: &str) {
    let ak = v8::String::new(scope, attr).unwrap();
    let vv = v8::String::new(scope, val).unwrap();
    if super::blob_form_d1e::get_prop(scope, el, "_nid").is_some_and(|n| n.is_number()) {
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_d2::set_element_attr_native(scope, global, el, ak.into(), vv.into());
    } else {
        let _ = call_m(scope, el, "setAttribute", &[ak.into(), vv.into()]);
    }
}

fn remove_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str) {
    let ak = v8::String::new(scope, attr).unwrap();
    if super::blob_form_d1e::get_prop(scope, el, "_nid").is_some_and(|n| n.is_number()) {
        let global = scope.get_current_context().global(scope);
        super::domcore_elem_d2::remove_element_attr_native(scope, global, el, ak.into());
    } else {
        let _ = call_m(scope, el, "removeAttribute", &[ak.into()]);
    }
}

pub(super) use super::v8_util::ctx_obj;

fn ctx_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hrctx: Local<v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Function>> {
    hrctx
        .get_index(scope, idx)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
}

/// Chrome 157 leading-float parser.
fn parse_float_attr(v: Option<&str>) -> Option<f64> {
    let s = v?.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    let digits_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let had_int = i > digits_start;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let fstart = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if !had_int && i == fstart {
            return None;
        }
    } else if !had_int {
        return None;
    }
    let mant_end = i;
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let es = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        i = if j > es { j } else { mant_end };
    }
    let n: f64 = s[..i].parse().ok()?;
    n.is_finite().then_some(n)
}

fn f_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, a: &str, dflt: f64) -> f64 {
    let raw = get_attr(scope, el, a);
    parse_float_attr(raw.as_deref()).unwrap_or(dflt)
}

fn to_double(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prop: &str,
    iface: &str,
) -> Option<f64> {
    let pre = format!("Failed to set the '{prop}' property on '{iface}'");
    if v.is_symbol() {
        fail(
            scope,
            "Cannot convert a Symbol value to a number",
            Some(&pre),
        );
        return None;
    }
    let n = v.number_value(scope)?;
    if !n.is_finite() {
        fail(
            scope,
            "The provided double value is non-finite.",
            Some(&pre),
        );
        return None;
    }
    Some(n)
}

fn by_id<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<v8::Object>,
    id: &str,
) -> Local<'s, v8::Value> {
    if let Some(r) =
        call_m(scope, el, "getRootNode", &[]).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let idv = v8::String::new(scope, id).unwrap();
        if let Some(hit) = call_m(scope, r, "getElementById", &[idv.into()]) {
            return hit;
        }
        let idk = v8::String::new(scope, "id").unwrap();
        let mut stack = vec![r];
        for _ in 0..4096 {
            let Some(cur) = stack.pop() else { break };
            if call_m(scope, cur, "getAttribute", &[idk.into()])
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == id)
            {
                return cur.into();
            }
            if let Some(kids) = super::blob_form_d1e::get_prop(scope, cur, "children")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = super::blob_form_d1e::get_prop(scope, kids, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in (0..len).rev() {
                    if let Some(k) = kids
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        stack.push(k);
                    }
                }
            }
        }
    }
    v8::null(scope).into()
}

fn parser_created(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    let global = scope.get_current_context().global(scope);
    let ik = v8::String::new(scope, "__parserScriptIdx").unwrap();
    let Some(idx) = global
        .get(scope, ik.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let nk = v8::String::new(scope, "_nid").unwrap();
    let Some(nid) = el.get(scope, nk.into()) else {
        return false;
    };
    if nid.is_null_or_undefined() {
        return false;
    }
    let nk_ne = v8::String::new(scope, "__parserNonExecScripts").unwrap();
    if let Some(ne) = global
        .get(scope, nk_ne.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if call_m(scope, ne, "has", &[nid]).is_some_and(|v| v.boolean_value(scope)) {
            return false;
        }
    }
    call_m(scope, idx, "has", &[nid])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

fn ref_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hrctx: Local<v8::Array>,
    el: Local<v8::Object>,
    key: &str,
    attr: &str,
) -> Local<'s, v8::Value> {
    if let Some(wm) = ctx_obj(scope, hrctx, 1) {
        if let Some(map) =
            wm_get(scope, wm, el.into()).and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let kk = v8::String::new(scope, key).unwrap();
            if map.has(scope, kk.into()) == Some(true) {
                if let Some(v) = map.get(scope, kk.into()) {
                    return v;
                }
            }
        }
    }
    match get_attr(scope, el, attr) {
        Some(id) => by_id(scope, el, &id),
        None => v8::null(scope).into(),
    }
}

#[allow(clippy::too_many_arguments)]
fn ref_set(
    scope: &mut v8::PinScope<'_, '_>,
    hrctx: Local<v8::Array>,
    el: Local<v8::Object>,
    key: &str,
    attr: &str,
    v: Local<v8::Value>,
    prop: &str,
    iface: &str,
) {
    let global = scope.get_current_context().global(scope);
    if !v.is_null_or_undefined() && !is_instance_of_global(scope, global, v, "Element") {
        let pre = format!("Failed to set the '{prop}' property on '{iface}'");
        fail(scope, "Failed to convert value to 'Element'.", Some(&pre));
        return;
    }
    let Some(wm) = ctx_obj(scope, hrctx, 1) else {
        return;
    };
    let map = match wm_get(scope, wm, el.into()).and_then(|x| Local::<v8::Map>::try_from(x).ok()) {
        Some(m) => m,
        None => {
            let m = v8::Map::new(scope);
            wm_set(scope, wm, el.into(), m.into());
            m
        }
    };
    let kk = v8::String::new(scope, key).unwrap();
    if v.is_null_or_undefined() {
        let _ = map.delete(scope, kk.into());
        remove_attr(scope, el, attr);
    } else {
        let _ = map.set(scope, kk.into(), v);
        set_attr(scope, el, attr, "");
    }
}

fn out_st<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    hrctx: Local<v8::Array>,
    el: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let wm = ctx_obj(scope, hrctx, 2)?;
    if let Some(s) =
        wm_get(scope, wm, el.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(s);
    }
    let s = v8::Object::new(scope);
    let ok = v8::String::new(scope, "override").unwrap();
    let dk = v8::String::new(scope, "dflt").unwrap();
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let ev: Local<v8::Value> = v8::String::empty(scope).into();
    s.set(scope, ok.into(), fv);
    s.set(scope, dk.into(), ev);
    wm_set(scope, wm, el.into(), s.into());
    Some(s)
}

fn img_dim(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str) -> f64 {
    let ty = get_attr(scope, el, "type")
        .unwrap_or_default()
        .to_lowercase();
    if ty != "image" {
        return 0.0;
    }
    let raw = get_attr(scope, el, attr).unwrap_or_default();
    match parse_int_attr(&raw) {
        Some(n) if (0.0..=4294967295.0).contains(&n) => n,
        _ => 0.0,
    }
}

fn set_ulong_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<v8::Object>,
    attr: &str,
    v: Local<v8::Value>,
    prop: &str,
    iface: &str,
) {
    let pre = format!("Failed to set the '{prop}' property on '{iface}'");
    let Some(u) = unsigned_long(scope, v, &pre) else {
        return;
    };
    let u = u as u32;
    let out = if u > 2147483647 { 0 } else { u };
    set_attr(scope, el, attr, &out.to_string());
}

fn meter_min(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> f64 {
    f_attr(scope, el, "min", 0.0)
}
fn meter_max(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> f64 {
    f_attr(scope, el, "max", 1.0).max(meter_min(scope, el))
}
fn meter_low(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> f64 {
    let mn = meter_min(scope, el);
    let mx = meter_max(scope, el);
    f_attr(scope, el, "low", mn).clamp(mn, mx)
}
fn prog_max(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> f64 {
    let n = f_attr(scope, el, "max", 1.0);
    if n > 0.0 {
        n
    } else {
        1.0
    }
}
fn prog_val(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> f64 {
    let n = f_attr(scope, el, "value", 0.0);
    if n < 0.0 {
        0.0
    } else {
        n.min(prog_max(scope, el))
    }
}

pub(super) fn impl_get_tag(key: &str) -> i32 {
    match key {
        "Script.async" => 0,
        "Title.text" | "Script.text" | "Script.textContent" | "Script.innerText"
        | "Output.value" => 1,
        "TextArea.defaultValue" => 31,
        "Style.disabled" => 2,
        "Base.href" => 3,
        "Legend.form" => 4,
        "Template.shadowRootReferenceTarget" => 5,
        "Input.list" => 6,
        "Input.webkitEntries" => 7,
        "Input.width" => 8,
        "Input.height" => 9,
        "Input.popoverTargetElement" | "Button.popoverTargetElement" => 10,
        "Button.commandForElement" => 11,
        "Select.length" => 12,
        "Select.type" => 13,
        "Option.index" => 14,
        "TextArea.textLength" => 15,
        "Output.defaultValue" => 16,
        "Marquee.loop" => 17,
        "Meter.min" => 18,
        "Meter.max" => 19,
        "Meter.value" => 20,
        "Meter.low" => 21,
        "Meter.high" => 22,
        "Meter.optimum" => 23,
        "Progress.max" => 24,
        "Progress.value" => 25,
        "Progress.position" => 26,
        "FieldSet.elements" => 27,
        "Map.areas" => 28,
        "Track.readyState" => 29,
        "Track.track" => 30,
        _ => -1,
    }
}

pub(super) fn impl_set_tag(key: &str) -> i32 {
    match key {
        "Script.async" => 0,
        "Title.text" => 1,
        "Script.text" => 2,
        "Script.textContent" => 3,
        "Script.innerText" => 4,
        "Style.disabled" => 5,
        "Base.href" => 6,
        "Template.shadowRootReferenceTarget" => 7,
        "Input.width" => 8,
        "Input.height" => 9,
        "Input.popoverTargetElement" => 10,
        "Button.popoverTargetElement" => 11,
        "Button.commandForElement" => 12,
        "Select.length" => 13,
        "TextArea.defaultValue" => 14,
        "Output.value" => 15,
        "Output.defaultValue" => 16,
        "Marquee.loop" => 17,
        "Meter.min" => 18,
        "Meter.max" => 19,
        "Meter.value" => 20,
        "Meter.low" => 21,
        "Meter.high" => 22,
        "Meter.optimum" => 23,
        "Progress.max" => 24,
        "Progress.value" => 25,
        _ => -1,
    }
}

pub(super) fn impl_call_tag(key: &str) -> i32 {
    match key {
        "Embed.getSVGDocument" | "IFrame.getSVGDocument" | "Object.getSVGDocument" => 0,
        "Anchor.toString" | "Area.toString" => 1,
        "Form.submit" | "Form.requestSubmit" | "Marquee.start" | "Marquee.stop" | "Slot.assign" => {
            2
        }
        "Input.showPicker" => 3,
        "Select.showPicker" => 4,
        "Select.item" => 5,
        "Select.namedItem" => 6,
        _ => -1,
    }
}

pub(super) unsafe extern "C" fn cb_hr_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(hrctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let el = args.this();
    let mut rv = ReturnValue::from_function_callback_info(info);
    match tag {
        0 => {
            if has_attr(scope, el, "async") {
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            }
            let global = scope.get_current_context().global(scope);
            let ok = v8::String::new(scope, "_OPS").unwrap();
            let nk = v8::String::new(scope, "_nid").unwrap();
            let nid = el
                .get(scope, nk.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            let cleared = global
                .get(scope, ok.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ops| call_m(scope, ops, "op_script_async_cleared_q", &[nid]))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            let res = !cleared && !parser_created(scope, el);
            rv.set(v8::Boolean::new(scope, res).into());
        }
        1 => {
            if let Some(gf) = ctx_fn(scope, hrctx, 4) {
                if let Some(v) = gf.call(scope, el.into(), &[]) {
                    rv.set(v);
                }
            }
        }
        31 => {
            // TextArea.defaultValue: child text content (direct TEXT_NODE children only).
            let cnk = v8::String::new(scope, "childNodes").unwrap();
            let lk = v8::String::new(scope, "length").unwrap();
            let ntk = v8::String::new(scope, "nodeType").unwrap();
            let dk = v8::String::new(scope, "data").unwrap();
            let mut out = String::new();
            if let Some(cn) = el
                .get(scope, cnk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = cn
                    .get(scope, lk.into())
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(child) = cn
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if matches!(
                            child
                                .get(scope, ntk.into())
                                .and_then(|v| v.int32_value(scope)),
                            Some(3 | 4)
                        ) {
                            if let Some(dv) = child.get(scope, dk.into()) {
                                if !dv.is_null_or_undefined() {
                                    out.push_str(&dv.to_rust_string_lossy(scope));
                                }
                            }
                        }
                    }
                }
            }
            rv.set(v8::String::new(scope, &out).unwrap().into());
        }
        2 => {
            let sk = v8::String::new(scope, "sheet").unwrap();
            let dk = v8::String::new(scope, "disabled").unwrap();
            let dis = el
                .get(scope, sk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|s| s.get(scope, dk.into()))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, dis).into());
        }
        3 => {
            let global = scope.get_current_context().global(scope);
            let dk = v8::String::new(scope, "document").unwrap();
            let uk = v8::String::new(scope, "URL").unwrap();
            let doc_url = global
                .get(scope, dk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| d.get(scope, uk.into()))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let out = match get_attr(scope, el, "href") {
                None => doc_url,
                Some(raw) => url::Url::parse(&doc_url)
                    .and_then(|b| b.join(&raw))
                    .or_else(|_| url::Url::parse(&raw))
                    .map(|u| u.to_string())
                    .unwrap_or(raw),
            };
            rv.set(v8::String::new(scope, &out).unwrap().into());
        }
        4 => {
            let pk = v8::String::new(scope, "parentNode").unwrap();
            let lk = v8::String::new(scope, "localName").unwrap();
            let fk = v8::String::new(scope, "form").unwrap();
            let res = el
                .get(scope, pk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .filter(|p| {
                    p.get(scope, lk.into())
                        .map(|n| n.to_rust_string_lossy(scope) == "fieldset")
                        .unwrap_or(false)
                })
                .and_then(|p| p.get(scope, fk.into()))
                .filter(|v| !v.is_null_or_undefined())
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(res);
        }
        5 => match get_attr(scope, el, "shadowrootreferencetarget") {
            None => rv.set(v8::null(scope).into()),
            Some(s) => rv.set(v8::String::new(scope, &s).unwrap().into()),
        },
        6 => {
            let Some(id) = get_attr(scope, el, "list") else {
                rv.set(v8::null(scope).into());
                return;
            };
            let hit = by_id(scope, el, &id);
            let lk = v8::String::new(scope, "localName").unwrap();
            let is_dl = Local::<v8::Object>::try_from(hit)
                .ok()
                .and_then(|o| o.get(scope, lk.into()))
                .map(|v| v.to_rust_string_lossy(scope) == "datalist")
                .unwrap_or(false);
            rv.set(if is_dl { hit } else { v8::null(scope).into() });
        }
        7 => rv.set(v8::Array::new(scope, 0).into()),
        8 => {
            let n = img_dim(scope, el, "width");
            rv.set(v8::Number::new(scope, n).into());
        }
        9 => {
            let n = img_dim(scope, el, "height");
            rv.set(v8::Number::new(scope, n).into());
        }
        10 => rv.set(ref_get(scope, hrctx, el, "popover", "popovertarget")),
        11 => rv.set(ref_get(scope, hrctx, el, "command", "commandfor")),
        12 => {
            let ok = v8::String::new(scope, "options").unwrap();
            let lk = v8::String::new(scope, "length").unwrap();
            let len = el
                .get(scope, ok.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| o.get(scope, lk.into()))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            rv.set(len);
        }
        13 => {
            let s = if has_attr(scope, el, "multiple") {
                "select-multiple"
            } else {
                "select-one"
            };
            rv.set(v8::String::new(scope, s).unwrap().into());
        }
        14 => {
            let pk = v8::String::new(scope, "parentNode").unwrap();
            let lk = v8::String::new(scope, "localName").unwrap();
            let is_sel = |sc: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>| {
                o.get(sc, lk.into())
                    .map(|v| v.to_rust_string_lossy(sc) == "select")
                    .unwrap_or(false)
            };
            let sel = el
                .get(scope, pk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|p| {
                    if is_sel(scope, p) {
                        Some(p)
                    } else {
                        p.get(scope, pk.into())
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .filter(|gp| is_sel(scope, *gp))
                    }
                });
            let mut idx = 0i32;
            if let Some(sel) = sel {
                let ok = v8::String::new(scope, "options").unwrap();
                let lenk = v8::String::new(scope, "length").unwrap();
                if let Some(opts) = sel
                    .get(scope, ok.into())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let len = opts
                        .get(scope, lenk.into())
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    idx = -1;
                    for i in 0..len {
                        if let Some(it) = opts.get_index(scope, i) {
                            if it.strict_equals(el.into()) {
                                idx = i as i32;
                                break;
                            }
                        }
                    }
                }
            }
            rv.set(v8::Integer::new(scope, idx).into());
        }
        15 => {
            let vk = v8::String::new(scope, "value").unwrap();
            let len = el
                .get(scope, vk.into())
                .and_then(|v| v.to_string(scope))
                .map(|s| s.length() as u32)
                .unwrap_or(0);
            rv.set(v8::Integer::new_from_unsigned(scope, len).into());
        }
        16 => {
            let Some(s) = out_st(scope, hrctx, el) else {
                return;
            };
            let ok = v8::String::new(scope, "override").unwrap();
            if s.get(scope, ok.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                let dk = v8::String::new(scope, "dflt").unwrap();
                if let Some(v) = s.get(scope, dk.into()) {
                    rv.set(v);
                }
            } else if let Some(gf) = ctx_fn(scope, hrctx, 4) {
                if let Some(v) = gf.call(scope, el.into(), &[]) {
                    rv.set(v);
                }
            }
        }
        17 => {
            let raw = get_attr(scope, el, "loop").unwrap_or_default();
            let out = match parse_int_attr(&raw) {
                Some(n) if (n >= 1.0 || n == -1.0) && n <= 2147483647.0 => n,
                _ => -1.0,
            };
            rv.set(v8::Number::new(scope, out).into());
        }
        18 => {
            let n = meter_min(scope, el);
            rv.set(v8::Number::new(scope, n).into());
        }
        19 => {
            let n = meter_max(scope, el);
            rv.set(v8::Number::new(scope, n).into());
        }
        20 => {
            let mn = meter_min(scope, el);
            let mx = meter_max(scope, el);
            let v = f_attr(scope, el, "value", 0.0).clamp(mn, mx);
            rv.set(v8::Number::new(scope, v).into());
        }
        21 => {
            let n = meter_low(scope, el);
            rv.set(v8::Number::new(scope, n).into());
        }
        22 => {
            let lo = meter_low(scope, el);
            let mx = meter_max(scope, el);
            let v = f_attr(scope, el, "high", mx).clamp(lo, mx);
            rv.set(v8::Number::new(scope, v).into());
        }
        23 => {
            let mn = meter_min(scope, el);
            let mx = meter_max(scope, el);
            let v = f_attr(scope, el, "optimum", (mn + mx) / 2.0).clamp(mn, mx);
            rv.set(v8::Number::new(scope, v).into());
        }
        24 => {
            let n = prog_max(scope, el);
            rv.set(v8::Number::new(scope, n).into());
        }
        25 => {
            let n = prog_val(scope, el);
            rv.set(v8::Number::new(scope, n).into());
        }
        26 => {
            let pos = if has_attr(scope, el, "value")
                && parse_float_attr(get_attr(scope, el, "value").as_deref()).is_some()
            {
                prog_val(scope, el) / prog_max(scope, el)
            } else {
                -1.0
            };
            rv.set(v8::Number::new(scope, pos).into());
        }
        27 | 28 => {
            let sel = if tag == 27 {
                "button, fieldset, input, object, output, select, textarea"
            } else {
                "area"
            };
            let sv = v8::String::new(scope, sel).unwrap();
            let Some(nl) = call_m(scope, el, "querySelectorAll", &[sv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let lk = v8::String::new(scope, "length").unwrap();
            let lnk = v8::String::new(scope, "localName").unwrap();
            let len = nl
                .get(scope, lk.into())
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let mut items = Vec::new();
            for i in 0..len {
                let Some(it) = nl.get_index(scope, i) else {
                    continue;
                };
                if tag == 27 {
                    if let Ok(o) = Local::<v8::Object>::try_from(it) {
                        let is_img_in = o
                            .get(scope, lnk.into())
                            .map(|v| v.to_rust_string_lossy(scope) == "input")
                            .unwrap_or(false)
                            && get_attr(scope, o, "type")
                                .map(|t| t.eq_ignore_ascii_case("image"))
                                .unwrap_or(false);
                        if is_img_in {
                            continue;
                        }
                    }
                }
                items.push(it);
            }
            let out = v8::Array::new(scope, items.len() as i32);
            for (i, it) in items.into_iter().enumerate() {
                out.set_index(scope, i as u32, it);
            }
            let global = scope.get_current_context().global(scope);
            let mk = v8::String::new(scope, "__diting_mkCollection").unwrap();
            if let Some(f) = global
                .get(scope, mk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(col) = f.call(scope, global.into(), &[out.into()]) {
                    rv.set(col);
                }
            }
        }
        29 => rv.set(v8::Integer::new(scope, 0).into()),
        30 => {
            let Some(wm) = ctx_obj(scope, hrctx, 3) else {
                return;
            };
            if let Some(t) = wm_get(scope, wm, el.into()) {
                if !t.is_undefined() {
                    rv.set(t);
                    return;
                }
            }
            let global = scope.get_current_context().global(scope);
            if let Some(tp) = get_proto(scope, global, "TextTrack") {
                if let Some(t) = object_create(scope, tp) {
                    wm_set(scope, wm, el.into(), t.into());
                    rv.set(t.into());
                }
            }
        }
        _ => {}
    }
}

pub(super) unsafe extern "C" fn cb_hr_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(hrctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let el = args.this();
    let v = args.get(0);
    match tag {
        0 => {
            let global = scope.get_current_context().global(scope);
            let ok = v8::String::new(scope, "_OPS").unwrap();
            let nk = v8::String::new(scope, "_nid").unwrap();
            let nid = el
                .get(scope, nk.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(ops) = global
                .get(scope, ok.into())
                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
            {
                let _ = call_m(scope, ops, "op_script_async_clear", &[nid]);
            }
            if v.boolean_value(scope) {
                set_attr(scope, el, "async", "");
            } else {
                remove_attr(scope, el, "async");
            }
        }
        1 | 2 | 14 => {
            let (prop, iface) = match tag {
                1 => ("text", "HTMLTitleElement"),
                2 => ("text", "HTMLScriptElement"),
                _ => ("defaultValue", "HTMLTextAreaElement"),
            };
            let pre = format!("Failed to set the '{prop}' property on '{iface}'");
            let Some(s) = dom_string(scope, v, &pre) else {
                return;
            };
            if let Some(sf) = ctx_fn(scope, hrctx, 5) {
                let sv = v8::String::new(scope, &s).unwrap();
                let _ = sf.call(scope, el.into(), &[sv.into()]);
            }
        }
        3 => {
            let sv: Local<v8::Value> = if v.is_null() {
                v8::String::empty(scope).into()
            } else {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                s.into()
            };
            if let Some(sf) = ctx_fn(scope, hrctx, 5) {
                let _ = sf.call(scope, el.into(), &[sv]);
            }
        }
        4 => {
            let sv: Local<v8::Value> = if v.is_undefined() {
                v8::String::new(scope, "undefined").unwrap().into()
            } else if v.is_null() {
                v8::String::empty(scope).into()
            } else {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                s.into()
            };
            if let Some(sf) = ctx_fn(scope, hrctx, 5) {
                let _ = sf.call(scope, el.into(), &[sv]);
            }
        }
        5 => {
            let sk = v8::String::new(scope, "sheet").unwrap();
            let dk = v8::String::new(scope, "disabled").unwrap();
            if let Some(sh) = el
                .get(scope, sk.into())
                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
            {
                let bv: Local<v8::Value> = v8::Boolean::new(scope, v.boolean_value(scope)).into();
                sh.set(scope, dk.into(), bv);
            }
        }
        6 => {
            let Some(s) = dom_string(
                scope,
                v,
                "Failed to set the 'href' property on 'HTMLBaseElement'",
            ) else {
                return;
            };
            set_attr(scope, el, "href", &s);
        }
        7 => {
            if v.is_null_or_undefined() {
                remove_attr(scope, el, "shadowrootreferencetarget");
                return;
            }
            let Some(s) = dom_string(
                scope,
                v,
                "Failed to set the 'shadowRootReferenceTarget' property on 'HTMLTemplateElement'",
            ) else {
                return;
            };
            set_attr(scope, el, "shadowrootreferencetarget", &s);
        }
        8 => set_ulong_attr(scope, el, "width", v, "width", "HTMLInputElement"),
        9 => set_ulong_attr(scope, el, "height", v, "height", "HTMLInputElement"),
        10 => ref_set(
            scope,
            hrctx,
            el,
            "popover",
            "popovertarget",
            v,
            "popoverTargetElement",
            "HTMLInputElement",
        ),
        11 => ref_set(
            scope,
            hrctx,
            el,
            "popover",
            "popovertarget",
            v,
            "popoverTargetElement",
            "HTMLButtonElement",
        ),
        12 => ref_set(
            scope,
            hrctx,
            el,
            "command",
            "commandfor",
            v,
            "commandForElement",
            "HTMLButtonElement",
        ),
        13 => {
            let Some(n) = unsigned_long(
                scope,
                v,
                "Failed to set the 'length' property on 'HTMLSelectElement'",
            ) else {
                return;
            };
            let n = n as u32;
            if n > 100000 {
                return;
            }
            let ok = v8::String::new(scope, "options").unwrap();
            let lk = v8::String::new(scope, "length").unwrap();
            let pk = v8::String::new(scope, "parentNode").unwrap();
            let Some(opts) = el
                .get(scope, ok.into())
                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
            else {
                return;
            };
            let mut cur = opts
                .get(scope, lk.into())
                .and_then(|x| x.uint32_value(scope))
                .unwrap_or(0);
            let global = scope.get_current_context().global(scope);
            let dk = v8::String::new(scope, "document").unwrap();
            let doc = global
                .get(scope, dk.into())
                .and_then(|x| Local::<v8::Object>::try_from(x).ok());
            while cur < n {
                if let Some(d) = doc {
                    let opt_s = v8::String::new(scope, "option").unwrap();
                    if let Some(opt) = call_m(scope, d, "createElement", &[opt_s.into()]) {
                        let _ = call_m(scope, el, "appendChild", &[opt]);
                    }
                }
                cur += 1;
            }
            while cur > n {
                if let Some(opts2) = el
                    .get(scope, ok.into())
                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                {
                    if let Some(o) = opts2
                        .get_index(scope, cur - 1)
                        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                    {
                        if let Some(p) = o
                            .get(scope, pk.into())
                            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                        {
                            let _ = call_m(scope, p, "removeChild", &[o.into()]);
                        }
                    }
                }
                cur -= 1;
            }
        }
        15 => {
            let Some(s) = out_st(scope, hrctx, el) else {
                return;
            };
            let Some(val) = dom_string(
                scope,
                v,
                "Failed to set the 'value' property on 'HTMLOutputElement'",
            ) else {
                return;
            };
            let ok = v8::String::new(scope, "override").unwrap();
            let dk = v8::String::new(scope, "dflt").unwrap();
            if !s
                .get(scope, ok.into())
                .map(|x| x.boolean_value(scope))
                .unwrap_or(false)
            {
                if let Some(gf) = ctx_fn(scope, hrctx, 4) {
                    if let Some(cur) = gf.call(scope, el.into(), &[]) {
                        s.set(scope, dk.into(), cur);
                    }
                }
                let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
                s.set(scope, ok.into(), tv);
            }
            if let Some(sf) = ctx_fn(scope, hrctx, 5) {
                let sv = v8::String::new(scope, &val).unwrap();
                let _ = sf.call(scope, el.into(), &[sv.into()]);
            }
        }
        16 => {
            let Some(s) = out_st(scope, hrctx, el) else {
                return;
            };
            let Some(val) = dom_string(
                scope,
                v,
                "Failed to set the 'defaultValue' property on 'HTMLOutputElement'",
            ) else {
                return;
            };
            let ok = v8::String::new(scope, "override").unwrap();
            let dk = v8::String::new(scope, "dflt").unwrap();
            let rk = v8::String::new(scope, "_resetOutput").unwrap();
            let is_reset = el
                .get(scope, rk.into())
                .is_some_and(|x| x.boolean_value(scope));
            if is_reset {
                let _ = el.delete(scope, rk.into());
                let fl = v8::Boolean::new(scope, false);
                s.set(scope, ok.into(), fl.into());
            }
            let sv = v8::String::new(scope, &val).unwrap();
            s.set(scope, dk.into(), sv.into());
            if is_reset
                || !s
                    .get(scope, ok.into())
                    .map(|x| x.boolean_value(scope))
                    .unwrap_or(false)
            {
                if let Some(sf) = ctx_fn(scope, hrctx, 5) {
                    let _ = sf.call(scope, el.into(), &[sv.into()]);
                }
            }
        }
        17 => {
            let pre = "Failed to set the 'loop' property on 'HTMLMarqueeElement'";
            if v.is_symbol() {
                fail(
                    scope,
                    "Cannot convert a Symbol value to a number",
                    Some(pre),
                );
                return;
            }
            let Some(n) = v.number_value(scope) else {
                return;
            };
            let i = to_int32(n);
            if i == 0 || i < -1 {
                throw_dom_exception(
                    scope,
                    &format!("{pre}: The provided value ({i}) is neither positive nor -1."),
                    "IndexSizeError",
                );
                return;
            }
            set_attr(scope, el, "loop", &i.to_string());
        }
        18..=23 => {
            let attr = match tag {
                18 => "min",
                19 => "max",
                20 => "value",
                21 => "low",
                22 => "high",
                _ => "optimum",
            };
            let Some(n) = to_double(scope, v, attr, "HTMLMeterElement") else {
                return;
            };
            let ns = v8::Number::new(scope, n)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| n.to_string());
            set_attr(scope, el, attr, &ns);
        }
        24 => {
            let Some(n) = to_double(scope, v, "max", "HTMLProgressElement") else {
                return;
            };
            if n > 0.0 {
                let ns = v8::Number::new(scope, n)
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| n.to_string());
                set_attr(scope, el, "max", &ns);
            }
        }
        25 => {
            let Some(n) = to_double(scope, v, "value", "HTMLProgressElement") else {
                return;
            };
            let clamped = if n < 0.0 { 0.0 } else { n };
            let ns = v8::Number::new(scope, clamped)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| clamped.to_string());
            set_attr(scope, el, "value", &ns);
        }
        _ => {}
    }
}

pub(super) unsafe extern "C" fn cb_hr_call(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let el = args.this();
    let mut rv = ReturnValue::from_function_callback_info(info);
    match tag {
        0 => rv.set(v8::null(scope).into()),
        1 => {
            let hk = v8::String::new(scope, "href").unwrap();
            if let Some(v) = el.get(scope, hk.into()) {
                rv.set(v);
            }
        }
        2 => {}
        3 => run_show_picker(scope, el, false),
        4 => run_show_picker(scope, el, true),
        5 => {
            let ctx = "Failed to execute 'item' on 'HTMLSelectElement'";
            if !require_args(scope, args.length(), 1, ctx) {
                return;
            }
            let Some(idx) = unsigned_long(scope, args.get(0), ctx) else {
                return;
            };
            let idx = idx as u32;
            let ok = v8::String::new(scope, "options").unwrap();
            let out = el
                .get(scope, ok.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| o.get_index(scope, idx))
                .filter(|v| !v.is_undefined())
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(out);
        }
        6 => {
            let ctx = "Failed to execute 'namedItem' on 'HTMLSelectElement'";
            if !require_args(scope, args.length(), 1, ctx) {
                return;
            }
            let Some(name) = dom_string(scope, args.get(0), ctx) else {
                return;
            };
            if name.is_empty() {
                rv.set(v8::null(scope).into());
                return;
            }
            let ok = v8::String::new(scope, "options").unwrap();
            let lk = v8::String::new(scope, "length").unwrap();
            let idk = v8::String::new(scope, "id").unwrap();
            if let Some(opts) = el
                .get(scope, ok.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = opts
                    .get(scope, lk.into())
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(o) = opts
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let id_match = o
                            .get(scope, idk.into())
                            .map(|v| v.to_rust_string_lossy(scope) == name)
                            .unwrap_or(false);
                        let name_match =
                            get_attr(scope, o, "name").as_deref() == Some(name.as_str());
                        if id_match || name_match {
                            rv.set(o.into());
                            return;
                        }
                    }
                }
            }
            rv.set(v8::null(scope).into());
        }
        _ => {}
    }
}

fn run_show_picker(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, is_select: bool) {
    use super::blob_form_d1e::{get_prop, set_prop, v8_str};
    let global = scope.get_current_context().global(scope);
    let iface = if is_select {
        "HTMLSelectElement"
    } else {
        "HTMLInputElement"
    };

    // 1. Mutable check (disabled, or readonly for applicable input types).
    let dis_sel = v8_str(scope, ":disabled");
    let is_disabled = get_attr(scope, el, "disabled").is_some()
        || call_m(scope, el, "matches", &[dis_sel.into()]).is_some_and(|v| v.boolean_value(scope));
    if is_disabled {
        throw_dom_exception(
            scope,
            &format!("Failed to execute 'showPicker' on '{iface}': showPicker() cannot be used on immutable controls."),
            "InvalidStateError",
        );
        return;
    }

    let itype = if is_select {
        String::new()
    } else {
        get_prop(scope, el, "type")
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_else(|| "text".to_string())
    };
    if !is_select {
        let no_readonly = matches!(
            itype.as_str(),
            "button"
                | "checkbox"
                | "color"
                | "file"
                | "hidden"
                | "image"
                | "radio"
                | "range"
                | "reset"
                | "submit"
        );
        if !no_readonly && get_attr(scope, el, "readonly").is_some() {
            throw_dom_exception(
                scope,
                "Failed to execute 'showPicker' on 'HTMLInputElement': HTMLInputElement::showPicker() cannot be used on immutable controls.",
                "InvalidStateError",
            );
            return;
        }
    }

    // 2. Cross-origin iframe check (file and color inputs are exempt per HTML §4.10.5.3).
    let dv = get_prop(scope, el, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "defaultView"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let exempt_xorig = !is_select && (itype == "file" || itype == "color");
    if !exempt_xorig {
        let is_xorig = if let Some(w) = dv {
            if !w.strict_equals(global.into()) {
                let wo = super::iframe_nav_d1n::window_origin(scope, global, Some(w), "null");
                let to = super::iframe_nav_d1n::window_origin(scope, global, None, "null");
                wo == "null" || to == "null" || wo != to
            } else if let Some(top_w) =
                get_prop(scope, global, "top").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if !top_w.strict_equals(global.into()) {
                    let wo =
                        super::iframe_nav_d1n::window_origin(scope, global, Some(global), "null");
                    let to =
                        super::iframe_nav_d1n::window_origin(scope, global, Some(top_w), "null");
                    wo == "null" || to == "null" || wo != to
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        };
        if is_xorig {
            throw_dom_exception(
                scope,
                &format!("Failed to execute 'showPicker' on '{iface}': showPicker() called from cross-origin iframe."),
                "SecurityError",
            );
            return;
        }
    }

    // 3. Transient user activation check.
    let ua_obj = dv
        .and_then(|w| get_prop(scope, w, "navigator"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|n| get_prop(scope, n, "userActivation"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "navigator")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|n| get_prop(scope, n, "userActivation"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
        .or_else(|| {
            get_prop(scope, global, "__diting_userActivation")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let is_active = ua_obj
        .and_then(|u| get_prop(scope, u, "isActive"))
        .is_some_and(|v| v.boolean_value(scope));
    if !is_active {
        let msg = if is_select {
            "Failed to execute 'showPicker' on 'HTMLSelectElement': showPicker() requires user activation."
        } else {
            "Failed to execute 'showPicker' on 'HTMLInputElement': HTMLInputElement::showPicker() requires user activation."
        };
        throw_dom_exception(scope, msg, "NotAllowedError");
        return;
    }

    // 4. Being rendered check for <select> (HTML §4.10.7).
    if is_select {
        let connected = get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope));
        if !connected || !is_element_being_rendered(scope, global, el) {
            throw_dom_exception(
                scope,
                "Failed to execute 'showPicker' on 'HTMLSelectElement': showPicker() cannot be called on a select element that is not being rendered.",
                "NotSupportedError",
            );
            return;
        }
    }

    // 5. Consume transient user activation without focusing the element.
    if let Some(ua) = ua_obj {
        let f = v8::Boolean::new(scope, false);
        set_prop(scope, ua, "_isActive", f.into());
    }
}

fn is_element_being_rendered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
) -> bool {
    use super::blob_form_d1e::{get_prop, v8_str};
    let gcs = get_prop(scope, global, "getComputedStyle")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let disp_k = v8_str(scope, "display");
    let cv_k = v8_str(scope, "content-visibility");
    let mut cur = Some(el);
    let mut depth = 0u32;
    while let Some(node) = cur {
        let mut disp = String::new();
        let mut cv = String::new();
        if let Some(f) = gcs {
            if let Some(cs) = f
                .call(scope, global.into(), &[node.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(v) = call_m(scope, cs, "getPropertyValue", &[disp_k.into()]) {
                    disp = v.to_rust_string_lossy(scope).trim().to_ascii_lowercase();
                }
                if depth > 0 {
                    if let Some(v) = call_m(scope, cs, "getPropertyValue", &[cv_k.into()]) {
                        cv = v.to_rust_string_lossy(scope).trim().to_ascii_lowercase();
                    }
                }
            }
        }
        if disp.is_empty() {
            if let Some(st) =
                get_prop(scope, node, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(v) = get_prop(scope, st, "display") {
                    disp = v.to_rust_string_lossy(scope).trim().to_ascii_lowercase();
                }
            }
        }
        if disp == "none" {
            return false;
        }
        if depth > 0 {
            let inline_cv = get_prop(scope, node, "style")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|st| {
                    call_m(scope, st, "getPropertyValue", &[cv_k.into()])
                        .or_else(|| get_prop(scope, st, "contentVisibility"))
                })
                .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            if let Some(icv) = inline_cv {
                cv = icv;
            }
            if cv == "hidden" {
                return false;
            }
        }
        depth += 1;
        if depth > 512 {
            break;
        }
        cur = get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                get_prop(scope, node, "parentNode")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|p| get_prop(scope, p, "host"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
    }
    true
}
