//! Element-specific non-uniform HTML behavior legs (Phase C3c-4b, companion to
//! `htmlreflect_api.rs`; replaces `platform/htmlreflect.impl.js`).

use super::reflect::{parse_int_attr, to_int32};
use crate::webidl::core::convert::{dom_string, fail, throw_dom_exception, unsigned_long};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{priv_call, priv_get_obj};
use crate::webidl::core::value_families::{is_instance_of_global, require_args};
use crate::webidl::fetch::blob_form::get_prop;
use v8::Local;

crate::webidl::core::v8_util::ext_refs!(pub(crate) EXTERNAL_REFS => cb_hr_get, cb_hr_set, cb_hr_call);

use crate::webidl::core::v8_util::{
    as_fn, as_map, as_obj, idx_obj, istr, prop_bool, prop_fn, prop_obj, set_prop_bool, webidl_cb,
};

pub(crate) const PRIV_HR_TOK: &[u8] = b"diting:hr_tok";
const PRIV_HR_REF: &[u8] = b"diting:hr_ref";
const PRIV_HR_OUT: &[u8] = b"diting:hr_out";
pub(crate) const PRIV_HR_TC_GET: &[u8] = b"diting:hr_tc_get";
pub(crate) const PRIV_HR_TC_SET: &[u8] = b"diting:hr_tc_set";

pub(crate) fn hr_priv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &'static [u8],
) -> Local<'s, v8::Private> {
    let k = istr(scope, name);
    v8::Private::for_api(scope, Some(k))
}

fn tc_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &'static [u8],
) -> Option<Local<'s, v8::Function>> {
    let global = scope.get_current_context().global(scope);
    let pk = hr_priv(scope, name);
    global.get_private(scope, pk).and_then(as_fn)
}

pub(crate) fn call_m<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<v8::Object>,
    name: &str,
    argv: &[Local<v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let k = v8::String::new(scope, name).unwrap();
    let f = as_fn(obj.get(scope, k.into())?)?;
    f.call(scope, obj.into(), argv)
}

fn get_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str) -> Option<String> {
    let ak = v8::String::new(scope, attr).unwrap();
    let v = if crate::dom_wrapper::dom_node_nid(scope, el).is_some() {
        let global = scope.get_current_context().global(scope);
        crate::webidl::dom::domcore_elem::get_element_attr_native(scope, global, el, ak.into())?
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
    if crate::dom_wrapper::dom_node_nid(scope, el).is_some() {
        let global = scope.get_current_context().global(scope);
        crate::webidl::dom::domcore_elem::has_element_attr_native(scope, global, el, ak.into())
    } else {
        call_m(scope, el, "hasAttribute", &[ak.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
    }
}

fn set_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str, val: &str) {
    let ak = v8::String::new(scope, attr).unwrap();
    let vv = v8::String::new(scope, val).unwrap();
    if crate::dom_wrapper::dom_node_nid(scope, el).is_some() {
        let global = scope.get_current_context().global(scope);
        crate::webidl::dom::domcore_elem::set_element_attr_native(
            scope,
            global,
            el,
            ak.into(),
            vv.into(),
        );
    } else {
        let _ = call_m(scope, el, "setAttribute", &[ak.into(), vv.into()]);
    }
}

fn remove_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str) {
    let ak = v8::String::new(scope, attr).unwrap();
    if crate::dom_wrapper::dom_node_nid(scope, el).is_some() {
        let global = scope.get_current_context().global(scope);
        crate::webidl::dom::domcore_elem::remove_element_attr_native(scope, global, el, ak.into());
    } else {
        let _ = call_m(scope, el, "removeAttribute", &[ak.into()]);
    }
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
    if let Some(r) = call_m(scope, el, "getRootNode", &[]).and_then(as_obj) {
        let idv = v8::String::new(scope, id).unwrap();
        if let Some(hit) = call_m(scope, r, "getElementById", &[idv.into()]) {
            return hit;
        }
        let idk = istr(scope, b"id");
        let mut stack = vec![r];
        for _ in 0..4096 {
            let Some(cur) = stack.pop() else { break };
            if call_m(scope, cur, "getAttribute", &[idk.into()])
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == id)
            {
                return cur.into();
            }
            if let Some(kids) =
                crate::webidl::fetch::blob_form::get_prop(scope, cur, "children").and_then(as_obj)
            {
                let len = crate::webidl::fetch::blob_form::get_prop(scope, kids, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in (0..len).rev() {
                    if let Some(k) = idx_obj(scope, kids, i) {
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
    let ik = istr(scope, b"__parserScriptIdx");
    let Some(idx) = global.get(scope, ik.into()).and_then(as_obj) else {
        return false;
    };
    let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, el) else {
        return false;
    };
    if nid.is_null_or_undefined() {
        return false;
    }
    let nk_ne = istr(scope, b"__parserNonExecScripts");
    if let Some(ne) = global.get(scope, nk_ne.into()).and_then(as_obj)
        && call_m(scope, ne, "has", &[nid]).is_some_and(|v| v.boolean_value(scope))
    {
        return false;
    }
    call_m(scope, idx, "has", &[nid])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

fn ref_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<v8::Object>,
    key: &str,
    attr: &str,
) -> Local<'s, v8::Value> {
    let el_raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
    let pk = hr_priv(scope, PRIV_HR_REF);
    if let Some(map) = el_raw.get_private(scope, pk).and_then(as_map) {
        let kk = v8::String::new(scope, key).unwrap();
        if map.has(scope, kk.into()) == Some(true)
            && let Some(v) = map.get(scope, kk.into())
        {
            return v;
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
    let el_raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
    let pk = hr_priv(scope, PRIV_HR_REF);
    let map = match el_raw.get_private(scope, pk).and_then(as_map) {
        Some(m) => m,
        None => {
            let m = v8::Map::new(scope);
            let _ = el_raw.set_private(scope, pk, m.into());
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
    el: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let el_raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
    let pk = hr_priv(scope, PRIV_HR_OUT);
    if let Some(s) = el_raw.get_private(scope, pk).and_then(as_obj) {
        return Some(s);
    }
    let s = v8::Object::new(scope);
    let ok = istr(scope, b"override");
    let dk = istr(scope, b"dflt");
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let ev: Local<v8::Value> = v8::String::empty(scope).into();
    s.set(scope, ok.into(), fv);
    s.set(scope, dk.into(), ev);
    let _ = el_raw.set_private(scope, pk, s.into());
    Some(s)
}

/// HTML §2.3.4.2 rules for parsing non-negative integers (parses as a signed
/// integer first, so `-0` and `-0.5` yield `Some(0.0)` while `-10` yields `None`).
fn parse_html_nonneg_int(raw: &str) -> Option<f64> {
    let s = raw.trim_start_matches(['\t', '\n', '\x0C', '\r', ' ']);
    let mut chars = s.bytes().peekable();
    let neg = match chars.peek().copied() {
        Some(b'+') => {
            chars.next();
            false
        }
        Some(b'-') => {
            chars.next();
            true
        }
        _ => false,
    };
    let mut digits = false;
    let mut acc: u64 = 0;
    while let Some(&b) = chars.peek() {
        if !b.is_ascii_digit() {
            break;
        }
        digits = true;
        chars.next();
        acc = acc.saturating_mul(10).saturating_add(u64::from(b - b'0'));
    }
    if !digits {
        return None;
    }
    if neg && acc > 0 {
        return None;
    }
    (acc <= 4_294_967_295).then_some(acc as f64)
}

fn img_dim(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str) -> f64 {
    let ty = get_attr(scope, el, "type")
        .unwrap_or_default()
        .to_lowercase();
    if ty != "image" {
        return 0.0;
    }
    let aw = get_attr(scope, el, "width").and_then(|s| parse_html_nonneg_int(&s));
    let ah = get_attr(scope, el, "height").and_then(|s| parse_html_nonneg_int(&s));
    let (nat_w, nat_h, nat_ratio) =
        crate::webidl::core::v8_util::priv_get(scope, el, super::htmlelem_img_win::PRIV_IMG_STATE)
            .and_then(as_obj)
            .map(|st| {
                let nw = get_prop(scope, st, "naturalWidth")
                    .and_then(|v| v.number_value(scope))
                    .filter(|v| v.is_finite() && *v > 0.0);
                let nh = get_prop(scope, st, "naturalHeight")
                    .and_then(|v| v.number_value(scope))
                    .filter(|v| v.is_finite() && *v > 0.0);
                let nr = get_prop(scope, st, "naturalRatio")
                    .and_then(|v| v.number_value(scope))
                    .filter(|v| v.is_finite() && *v > 0.0);
                (nw, nh, nr)
            })
            .unwrap_or((None, None, None));

    let global = scope.get_current_context().global(scope);
    let rendered = prop_bool(scope, el, "isConnected")
        && !crate::webidl::dom::intersection_geom::has_display_none_in_chain(scope, global, el);
    if !rendered {
        return if attr == "width" {
            aw.or(nat_w).unwrap_or(0.0)
        } else {
            ah.or(nat_h).unwrap_or(0.0)
        };
    }

    // Rendered Image Button: CSS content box size if explicitly styled, else
    // CSS replaced element sizing over HTML dimension attributes + natural dims/ratio.
    if let Some(st_obj) = prop_obj(scope, el, "style") {
        let css_raw = get_prop(scope, st_obj, attr)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !css_raw.trim().is_empty()
            && let Some(rect) = call_m(scope, el, "getBoundingClientRect", &[]).and_then(as_obj)
            && let Some(v) = get_prop(scope, rect, attr)
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite())
        {
            return v.round().max(0.0);
        }
    }
    let (rw, rh) = match (aw, ah) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (
            w,
            nat_ratio.map(|r| (w / r).round()).or(nat_h).unwrap_or(0.0),
        ),
        (None, Some(h)) => (
            nat_ratio.map(|r| (h * r).round()).or(nat_w).unwrap_or(0.0),
            h,
        ),
        (None, None) => (nat_w.unwrap_or(0.0), nat_h.unwrap_or(0.0)),
    };
    if attr == "width" { rw } else { rh }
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
    if n > 0.0 { n } else { 1.0 }
}
fn prog_val(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> f64 {
    let n = f_attr(scope, el, "value", 0.0);
    if n < 0.0 {
        0.0
    } else {
        n.min(prog_max(scope, el))
    }
}

pub(crate) fn impl_get_tag(key: &str) -> i32 {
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

pub(crate) fn impl_set_tag(key: &str) -> i32 {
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

pub(crate) fn impl_call_tag(key: &str) -> i32 {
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

webidl_cb!(pub(crate) fn cb_hr_get(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let el = args.this();
match tag {
        0 => {
            if has_attr(scope, el, "async") {
                rv.set_bool(true);
                return None;
            }
            let global = scope.get_current_context().global(scope);
            let nid = crate::dom_wrapper::dom_node_nid_val(scope, el);
            let cleared = crate::webidl::core::v8_util::ops_obj(scope, global)
                .and_then(|ops| call_m(scope, ops, "op_script_async_cleared_q", &[nid]))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            let res = !cleared && !parser_created(scope, el);
            rv.set_bool(res);
        }
        1 => {
            if let Some(gf) = tc_fn(scope, PRIV_HR_TC_GET) {
                rv_opt(&mut rv, gf.call(scope, el.into(), &[]));
            }
        }
        31 => {
            // TextArea.defaultValue: child text content (direct TEXT_NODE children only).
            let cnk = istr(scope, b"childNodes");
            let lk = istr(scope, b"length");
            let ntk = istr(scope, b"nodeType");
            let dk = istr(scope, b"data");
            let mut out = String::new();
            if let Some(cn) = el.get(scope, cnk.into()).and_then(as_obj) {
                let len = cn
                    .get(scope, lk.into())
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(child) = idx_obj(scope, cn, i)
                        && matches!(
                            child
                                .get(scope, ntk.into())
                                .and_then(|v| v.int32_value(scope)),
                            Some(3 | 4)
                        )
                            && let Some(dv) = child.get(scope, dk.into())
                                && !dv.is_null_or_undefined() {
                                    out.push_str(&dv.to_rust_string_lossy(scope));
                                }
                }
            }
            rv.set(v8::String::new(scope, &out).unwrap().into());
        }
        2 => {
            let sk = istr(scope, b"sheet");
            let dk = istr(scope, b"disabled");
            let dis = el
                .get(scope, sk.into())
                .and_then(as_obj)
                .and_then(|s| s.get(scope, dk.into()))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            rv.set_bool(dis);
        }
        3 => {
            let global = scope.get_current_context().global(scope);
            let od_k = istr(scope, b"ownerDocument");
            let dk = istr(scope, b"document");
            let uk = istr(scope, b"URL");
            let owner_doc = el
                .get(scope, od_k.into())
                .and_then(as_obj)
                .or_else(|| global.get(scope, dk.into()).and_then(as_obj));
            let mut doc_url = owner_doc
                .and_then(|d| d.get(scope, uk.into()))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if doc_url.is_empty() || doc_url == "about:blank" || doc_url == "about:srcdoc" {
                let fallback = owner_doc.and_then(|d| {
                    get_prop(scope, d, "_iframeEl")
                        .and_then(as_obj)
                        .and_then(|fe| get_prop(scope, fe, "ownerDocument"))
                        .and_then(as_obj)
                        .or_else(|| get_prop(scope, d, "_creatorDoc").and_then(as_obj))
                        .and_then(|pd| get_prop(scope, pd, "baseURI"))
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .filter(|u| !u.is_empty())
                });
                if let Some(fb) = fallback {
                    doc_url = fb;
                } else if doc_url.is_empty() {
                    doc_url = global
                        .get(scope, dk.into())
                        .and_then(as_obj)
                        .and_then(|d| d.get(scope, uk.into()))
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                }
            }
            let out = match get_attr(scope, el, "href") {
                None => doc_url,
                Some(raw) => {
                    let trimmed = raw.trim();
                    url::Url::parse(&doc_url)
                        .and_then(|b| b.join(trimmed))
                        .or_else(|_| url::Url::parse(trimmed))
                        .map(|u| u.to_string())
                        .unwrap_or(raw)
                }
            };
            rv.set(v8::String::new(scope, &out).unwrap().into());
        }
        4 => {
            let pk = istr(scope, b"parentNode");
            let lk = istr(scope, b"localName");
            let fk = istr(scope, b"form");
            let res = el
                .get(scope, pk.into())
                .and_then(as_obj)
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
            None => rv.set_null(),
            Some(s) => rv.set(v8::String::new(scope, &s).unwrap().into()),
        },
        6 => {
            let Some(id) = get_attr(scope, el, "list") else {
                rv.set_null();
                return None;
            };
            let hit = by_id(scope, el, &id);
            let lk = istr(scope, b"localName");
            let is_dl = as_obj(hit)
                .and_then(|o| o.get(scope, lk.into()))
                .map(|v| v.to_rust_string_lossy(scope) == "datalist")
                .unwrap_or(false);
            rv.set(if is_dl { hit } else { v8::null(scope).into() });
        }
        7 => rv.set(v8::Array::new(scope, 0).into()),
        8 => {
            let n = img_dim(scope, el, "width");
            rv.set_double(n);
        }
        9 => {
            let n = img_dim(scope, el, "height");
            rv.set_double(n);
        }
        10 => rv.set(ref_get(scope, el, "popover", "popovertarget")),
        11 => rv.set(ref_get(scope, el, "command", "commandfor")),
        12 => {
            let ok = istr(scope, b"options");
            let lk = istr(scope, b"length");
            let len = el
                .get(scope, ok.into())
                .and_then(as_obj)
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
            let pk = istr(scope, b"parentNode");
            let lk = istr(scope, b"localName");
            let is_sel = |sc: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>| {
                o.get(sc, lk.into())
                    .map(|v| v.to_rust_string_lossy(sc) == "select")
                    .unwrap_or(false)
            };
            let sel = el.get(scope, pk.into()).and_then(as_obj).and_then(|p| {
                if is_sel(scope, p) {
                    Some(p)
                } else {
                    p.get(scope, pk.into())
                        .and_then(as_obj)
                        .filter(|gp| is_sel(scope, *gp))
                }
            });
            let mut idx = 0i32;
            if let Some(sel) = sel {
                let ok = istr(scope, b"options");
                let lenk = istr(scope, b"length");
                if let Some(opts) = sel.get(scope, ok.into()).and_then(as_obj) {
                    let len = opts
                        .get(scope, lenk.into())
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    idx = -1;
                    for i in 0..len {
                        if let Some(it) = opts.get_index(scope, i)
                            && it.strict_equals(el.into()) {
                                idx = i as i32;
                                break;
                            }
                    }
                }
            }
            rv.set_int32(idx);
        }
        15 => {
            let vk = istr(scope, b"value");
            let len = el
                .get(scope, vk.into())
                .and_then(|v| v.to_string(scope))
                .map(|s| s.length() as u32)
                .unwrap_or(0);
            rv.set_uint32(len);
        }
        16 => {
            let s = out_st(scope, el)?;
            let ok = istr(scope, b"override");
            if s.get(scope, ok.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                let dk = istr(scope, b"dflt");
                rv_opt(&mut rv, s.get(scope, dk.into()));
            } else if let Some(gf) = tc_fn(scope, PRIV_HR_TC_GET) {
                rv_opt(&mut rv, gf.call(scope, el.into(), &[]));
            }
        }
        17 => {
            let raw = get_attr(scope, el, "loop").unwrap_or_default();
            let out = match parse_int_attr(&raw) {
                Some(n) if (n >= 1.0 || n == -1.0) && n <= 2147483647.0 => n,
                _ => -1.0,
            };
            rv.set_double(out);
        }
        18 => {
            let n = meter_min(scope, el);
            rv.set_double(n);
        }
        19 => {
            let n = meter_max(scope, el);
            rv.set_double(n);
        }
        20 => {
            let mn = meter_min(scope, el);
            let mx = meter_max(scope, el);
            let v = f_attr(scope, el, "value", 0.0).clamp(mn, mx);
            rv.set_double(v);
        }
        21 => {
            let n = meter_low(scope, el);
            rv.set_double(n);
        }
        22 => {
            let lo = meter_low(scope, el);
            let mx = meter_max(scope, el);
            let v = f_attr(scope, el, "high", mx).clamp(lo, mx);
            rv.set_double(v);
        }
        23 => {
            let mn = meter_min(scope, el);
            let mx = meter_max(scope, el);
            let v = f_attr(scope, el, "optimum", (mn + mx) / 2.0).clamp(mn, mx);
            rv.set_double(v);
        }
        24 => {
            let n = prog_max(scope, el);
            rv.set_double(n);
        }
        25 => {
            let n = prog_val(scope, el);
            rv.set_double(n);
        }
        26 => {
            let pos = if has_attr(scope, el, "value")
                && parse_float_attr(get_attr(scope, el, "value").as_deref()).is_some()
            {
                prog_val(scope, el) / prog_max(scope, el)
            } else {
                -1.0
            };
            rv.set_double(pos);
        }
        27 | 28 => {
            let slot_key: &[u8] = if tag == 27 {
                b"diting:fieldset_elements"
            } else {
                b"diting:map_areas"
            };
            if let Some(cached) = crate::webidl::core::v8_util::priv_get(scope, el, slot_key)
                && cached.is_object() {
                    rv.set(cached);
                    return None;
                }
            let sel = if tag == 27 {
                "button, fieldset, input:not([type=\"image\" i]), object, output, select, textarea"
            } else {
                "area"
            };
            let empty = v8::Array::new(scope, 0);
            let kind = v8::String::new(scope, "collection").unwrap();
            let sel_v = v8::String::new(scope, sel).unwrap();
            let global = scope.get_current_context().global(scope);
            if let Some(col) = priv_call(
                scope,
                global,
                b"diting#g:mkCollection",
                &[empty.into(), kind.into(), el.into(), sel_v.into()],
            ) {
                crate::webidl::core::v8_util::priv_set(scope, el, slot_key, col);
                rv.set(col);
            }
        }
        29 => {
            let rs = get_prop(scope, el, "_trackReadyState")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            rv.set_int32(rs);
        }
        30 => {
            let global = scope.get_current_context().global(scope);
            rv_opt(
                &mut rv,
                crate::webidl::media::media_load::ensure_track_element_track(scope, global, el),
            );
        }
        _ => {}
    }
});

webidl_cb!(pub(crate) fn cb_hr_set(scope, args) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let el = args.this();
    let v = args.get(0);
    match tag {
        0 => {
            let global = scope.get_current_context().global(scope);
            let nid = crate::dom_wrapper::dom_node_nid_val(scope, el);
            if let Some(ops) = crate::webidl::core::v8_util::ops_obj(scope, global) {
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
            let s = dom_string(scope, v, &pre)?;
            if let Some(sf) = tc_fn(scope, PRIV_HR_TC_SET) {
                let sv = v8::String::new(scope, &s).unwrap();
                let _ = sf.call(scope, el.into(), &[sv.into()]);
            }
        }
        3 => {
            let sv: Local<v8::Value> = if v.is_null() {
                v8::String::empty(scope).into()
            } else {
                let s = v.to_string(scope)?;
                s.into()
            };
            if let Some(sf) = tc_fn(scope, PRIV_HR_TC_SET) {
                let _ = sf.call(scope, el.into(), &[sv]);
            }
        }
        4 => {
            let sv: Local<v8::Value> = if v.is_undefined() {
                istr(scope, b"undefined").into()
            } else if v.is_null() {
                v8::String::empty(scope).into()
            } else {
                let s = v.to_string(scope)?;
                s.into()
            };
            if let Some(sf) = tc_fn(scope, PRIV_HR_TC_SET) {
                let _ = sf.call(scope, el.into(), &[sv]);
            }
        }
        5 => {
            let sk = istr(scope, b"sheet");
            let dk = istr(scope, b"disabled");
            if let Some(sh) = el.get(scope, sk.into()).and_then(as_obj) {
                let bv: Local<v8::Value> = v8::Boolean::new(scope, v.boolean_value(scope)).into();
                sh.set(scope, dk.into(), bv);
            }
        }
        6 => {
            let s = dom_string(
                scope,
                v,
                "Failed to set the 'href' property on 'HTMLBaseElement'",
            )?;
            set_attr(scope, el, "href", &s);
        }
        7 => {
            if v.is_null_or_undefined() {
                remove_attr(scope, el, "shadowrootreferencetarget");
                return None;
            }
            let s = dom_string(
                scope,
                v,
                "Failed to set the 'shadowRootReferenceTarget' property on 'HTMLTemplateElement'",
            )?;
            set_attr(scope, el, "shadowrootreferencetarget", &s);
        }
        8 => set_ulong_attr(scope, el, "width", v, "width", "HTMLInputElement"),
        9 => set_ulong_attr(scope, el, "height", v, "height", "HTMLInputElement"),
        10 => ref_set(
            scope,
            el,
            "popover",
            "popovertarget",
            v,
            "popoverTargetElement",
            "HTMLInputElement",
        ),
        11 => ref_set(
            scope,
            el,
            "popover",
            "popovertarget",
            v,
            "popoverTargetElement",
            "HTMLButtonElement",
        ),
        12 => ref_set(
            scope,
            el,
            "command",
            "commandfor",
            v,
            "commandForElement",
            "HTMLButtonElement",
        ),
        13 => {
            let n = unsigned_long(
                scope,
                v,
                "Failed to set the 'length' property on 'HTMLSelectElement'",
            )?;
            let n = n as u32;
            if n > 100000 {
                return None;
            }
            let ok = istr(scope, b"options");
            let lk = istr(scope, b"length");
            let pk = istr(scope, b"parentNode");
            let opts = el.get(scope, ok.into()).and_then(as_obj)?;
            let mut cur = opts
                .get(scope, lk.into())
                .and_then(|x| x.uint32_value(scope))
                .unwrap_or(0);
            let global = scope.get_current_context().global(scope);
            let dk = istr(scope, b"document");
            let doc = global.get(scope, dk.into()).and_then(as_obj);
            while cur < n {
                if let Some(d) = doc {
                    let opt_s = istr(scope, b"option");
                    if let Some(opt) = call_m(scope, d, "createElement", &[opt_s.into()]) {
                        let _ = call_m(scope, el, "appendChild", &[opt]);
                    }
                }
                cur += 1;
            }
            while cur > n {
                if let Some(opts2) = el.get(scope, ok.into()).and_then(as_obj)
                    && let Some(o) = idx_obj(scope, opts2, cur - 1)
                        && let Some(p) = o.get(scope, pk.into()).and_then(as_obj) {
                            let _ = call_m(scope, p, "removeChild", &[o.into()]);
                        }
                cur -= 1;
            }
        }
        15 => {
            let s = out_st(scope, el)?;
            let val = dom_string(
                scope,
                v,
                "Failed to set the 'value' property on 'HTMLOutputElement'",
            )?;
            let ok = istr(scope, b"override");
            let dk = istr(scope, b"dflt");
            if !s
                .get(scope, ok.into())
                .map(|x| x.boolean_value(scope))
                .unwrap_or(false)
            {
                if let Some(gf) = tc_fn(scope, PRIV_HR_TC_GET)
                    && let Some(cur) = gf.call(scope, el.into(), &[]) {
                        s.set(scope, dk.into(), cur);
                    }
                let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
                s.set(scope, ok.into(), tv);
            }
            if let Some(sf) = tc_fn(scope, PRIV_HR_TC_SET) {
                let sv = v8::String::new(scope, &val).unwrap();
                let _ = sf.call(scope, el.into(), &[sv.into()]);
            }
        }
        16 => {
            let s = out_st(scope, el)?;
            let val = dom_string(
                scope,
                v,
                "Failed to set the 'defaultValue' property on 'HTMLOutputElement'",
            )?;
            let ok = istr(scope, b"override");
            let dk = istr(scope, b"dflt");
            let rk = istr(scope, b"_resetOutput");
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
            if (is_reset
                || !s
                    .get(scope, ok.into())
                    .map(|x| x.boolean_value(scope))
                    .unwrap_or(false))
                && let Some(sf) = tc_fn(scope, PRIV_HR_TC_SET) {
                    let _ = sf.call(scope, el.into(), &[sv.into()]);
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
                return None;
            }
            let n = v.number_value(scope)?;
            let i = to_int32(n);
            if i == 0 || i < -1 {
                throw_dom_exception(
                    scope,
                    &format!("{pre}: The provided value ({i}) is neither positive nor -1."),
                    "IndexSizeError",
                );
                return None;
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
            let n = to_double(scope, v, attr, "HTMLMeterElement")?;
            let ns = v8::Number::new(scope, n)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| n.to_string());
            set_attr(scope, el, attr, &ns);
        }
        24 => {
            let n = to_double(scope, v, "max", "HTMLProgressElement")?;
            if n > 0.0 {
                let ns = v8::Number::new(scope, n)
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| n.to_string());
                set_attr(scope, el, "max", &ns);
            }
        }
        25 => {
            let n = to_double(scope, v, "value", "HTMLProgressElement")?;
            let clamped = if n < 0.0 { 0.0 } else { n };
            let ns = v8::Number::new(scope, clamped)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| clamped.to_string());
            set_attr(scope, el, "value", &ns);
        }
        _ => {}
    }
});

webidl_cb!(pub(crate) fn cb_hr_call(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let el = args.this();
match tag {
        0 => rv.set_null(),
        1 => {
            rv_opt(&mut rv, get_prop(scope, el, "href"));
        }
        2 => {}
        3 => run_show_picker(scope, el, false),
        4 => run_show_picker(scope, el, true),
        5 => {
            let ctx = "Failed to execute 'item' on 'HTMLSelectElement'";
            if !require_args(scope, args.length(), 1, ctx) {
                return None;
            }
            let idx = unsigned_long(scope, args.get(0), ctx)?;
            let idx = idx as u32;
            let ok = istr(scope, b"options");
            let out = el
                .get(scope, ok.into())
                .and_then(as_obj)
                .and_then(|o| o.get_index(scope, idx))
                .filter(|v| !v.is_undefined())
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(out);
        }
        6 => {
            let ctx = "Failed to execute 'namedItem' on 'HTMLSelectElement'";
            if !require_args(scope, args.length(), 1, ctx) {
                return None;
            }
            let name = dom_string(scope, args.get(0), ctx)?;
            if name.is_empty() {
                rv.set_null();
                return None;
            }
            let ok = istr(scope, b"options");
            let lk = istr(scope, b"length");
            let idk = istr(scope, b"id");
            if let Some(opts) = el.get(scope, ok.into()).and_then(as_obj) {
                let len = opts
                    .get(scope, lk.into())
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(o) = idx_obj(scope, opts, i) {
                        let id_match = o
                            .get(scope, idk.into())
                            .map(|v| v.to_rust_string_lossy(scope) == name)
                            .unwrap_or(false);
                        let name_match =
                            get_attr(scope, o, "name").as_deref() == Some(name.as_str());
                        if id_match || name_match {
                            rv.set(o.into());
                            return None;
                        }
                    }
                }
            }
            rv.set_null();
        }
        _ => {}
    }
});

fn throw_dom_ex_in_view(
    scope: &mut v8::PinScope<'_, '_>,
    dv: Option<Local<v8::Object>>,
    msg: &str,
    name: &str,
) {
    use crate::webidl::fetch::blob_form::v8_str;
    if let Some(w) = dv {
        let child_g = crate::webidl::iframe::iframe_context::win_for_child_global(scope, w)
            .and_then(|cw| crate::webidl::core::v8_util::prop_obj(scope, cw, "_ditingChildGlobal"))
            .or_else(|| crate::webidl::core::v8_util::prop_obj(scope, w, "_ditingChildGlobal"));
        let ctor = child_g
            .and_then(|g| prop_fn(scope, g, "DOMException"))
            .or_else(|| prop_fn(scope, w, "DOMException"));
        if let Some(c) = ctor {
            let mv = v8_str(scope, msg);
            let nv = v8_str(scope, name);
            if let Some(inst) = c.new_instance(scope, &[mv.into(), nv.into()]) {
                scope.throw_exception(inst.into());
                return;
            }
        }
    }
    throw_dom_exception(scope, msg, name);
}

fn run_show_picker(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, is_select: bool) {
    use crate::webidl::fetch::blob_form::{get_prop, v8_str};
    let global = scope.get_current_context().global(scope);
    let iface = if is_select {
        "HTMLSelectElement"
    } else {
        "HTMLInputElement"
    };
    let dv = prop_obj(scope, el, "ownerDocument")
        .and_then(|d| get_prop(scope, d, "defaultView"))
        .and_then(as_obj);

    // 1. Mutable check (disabled, or readonly for applicable input types).
    let dis_sel = v8_str(scope, ":disabled");
    let is_disabled = get_attr(scope, el, "disabled").is_some()
        || call_m(scope, el, "matches", &[dis_sel.into()]).is_some_and(|v| v.boolean_value(scope));
    if is_disabled {
        throw_dom_ex_in_view(
            scope,
            dv,
            &format!(
                "Failed to execute 'showPicker' on '{iface}': showPicker() cannot be used on immutable controls."
            ),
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
    if !is_select
        && itype == "file"
        && crate::webidl::dom::domcore_elem_ext::record_file_chooser_if_intercepted(
            scope, global, el,
        )
    {
        return;
    }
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
            throw_dom_ex_in_view(
                scope,
                dv,
                "Failed to execute 'showPicker' on 'HTMLInputElement': HTMLInputElement::showPicker() cannot be used on immutable controls.",
                "InvalidStateError",
            );
            return;
        }
    }

    // 2. Cross-origin iframe check (file and color inputs are exempt per HTML §4.10.5.3).
    let exempt_xorig = !is_select && (itype == "file" || itype == "color");
    if !exempt_xorig {
        let is_xorig = if let Some(w) = dv {
            let top_g =
                crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, w)
                    .or_else(|| {
                        crate::webidl::iframe::iframe_context::top_global_for_child_global(
                            scope, global,
                        )
                    })
                    .unwrap_or(global);
            let child_w =
                crate::webidl::iframe::iframe_context::win_for_child_global(scope, w).unwrap_or(w);
            if !child_w.strict_equals(top_g.into()) {
                let wo = crate::webidl::iframe::iframe_nav::window_origin(
                    scope,
                    top_g,
                    Some(child_w),
                    "null",
                );
                let to =
                    crate::webidl::iframe::iframe_nav::window_origin(scope, top_g, None, "null");
                wo == "null" || to == "null" || wo != to
            } else if let Some(top_w) = prop_obj(scope, global, "top") {
                if !top_w.strict_equals(global.into()) {
                    let wo = crate::webidl::iframe::iframe_nav::window_origin(
                        scope,
                        top_g,
                        Some(global),
                        "null",
                    );
                    let to = crate::webidl::iframe::iframe_nav::window_origin(
                        scope,
                        top_g,
                        Some(top_w),
                        "null",
                    );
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
            throw_dom_ex_in_view(
                scope,
                dv,
                &format!(
                    "Failed to execute 'showPicker' on '{iface}': showPicker() called from cross-origin iframe."
                ),
                "SecurityError",
            );
            return;
        }
    }

    // 3. Transient user activation check.
    let ua_obj = dv
        .and_then(|w| get_prop(scope, w, "navigator"))
        .and_then(as_obj)
        .and_then(|n| get_prop(scope, n, "userActivation"))
        .and_then(as_obj)
        .or_else(|| {
            prop_obj(scope, global, "navigator")
                .and_then(|n| get_prop(scope, n, "userActivation"))
                .and_then(as_obj)
        })
        .or_else(|| priv_get_obj(scope, global, b"diting#g:userActivation"));
    let is_active = ua_obj
        .and_then(|u| get_prop(scope, u, "isActive"))
        .is_some_and(|v| v.boolean_value(scope));
    if !is_active {
        let msg = if is_select {
            "Failed to execute 'showPicker' on 'HTMLSelectElement': showPicker() requires user activation."
        } else {
            "Failed to execute 'showPicker' on 'HTMLInputElement': HTMLInputElement::showPicker() requires user activation."
        };
        throw_dom_ex_in_view(scope, dv, msg, "NotAllowedError");
        return;
    }

    // 4. Being rendered check for <select> (HTML §4.10.7).
    if is_select {
        let connected = prop_bool(scope, el, "isConnected");
        if !connected || !is_element_being_rendered(scope, global, el) {
            throw_dom_ex_in_view(
                scope,
                dv,
                "Failed to execute 'showPicker' on 'HTMLSelectElement': showPicker() cannot be called on a select element that is not being rendered.",
                "NotSupportedError",
            );
            return;
        }
    }

    // 5. Consume transient user activation without focusing the element, and
    // mark picker open for `:open` pseudo-class matching.
    if let Some(ua) = ua_obj {
        set_prop_bool(scope, ua, "_isActive", false);
    }
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| d.set_open_picker(nid));
    }
}

fn is_element_being_rendered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
) -> bool {
    use crate::webidl::fetch::blob_form::{get_prop, v8_str};
    let gcs = prop_fn(scope, global, "getComputedStyle");
    let disp_k = v8_str(scope, "display");
    let cv_k = v8_str(scope, "content-visibility");
    let mut cur = Some(el);
    let mut depth = 0u32;
    while let Some(node) = cur {
        let mut disp = String::new();
        let mut cv = String::new();
        if let Some(f) = gcs
            && let Some(cs) = f
                .call(scope, global.into(), &[node.into()])
                .and_then(as_obj)
        {
            if let Some(v) = call_m(scope, cs, "getPropertyValue", &[disp_k.into()]) {
                disp = v.to_rust_string_lossy(scope).trim().to_ascii_lowercase();
            }
            if depth > 0
                && let Some(v) = call_m(scope, cs, "getPropertyValue", &[cv_k.into()])
            {
                cv = v.to_rust_string_lossy(scope).trim().to_ascii_lowercase();
            }
        }
        if disp.is_empty()
            && let Some(st) = prop_obj(scope, node, "style")
            && let Some(v) = get_prop(scope, st, "display")
        {
            disp = v.to_rust_string_lossy(scope).trim().to_ascii_lowercase();
        }
        if disp == "none" {
            return false;
        }
        if depth > 0 {
            let inline_cv = prop_obj(scope, node, "style")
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
        cur = prop_obj(scope, node, "parentElement").or_else(|| {
            prop_obj(scope, node, "parentNode")
                .and_then(|p| get_prop(scope, p, "host"))
                .and_then(as_obj)
        });
    }
    true
}
