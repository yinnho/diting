//! Phase D1q (part 2): Native `SVGSVGElement` root prototype face (34 members,
//! 3 zoom constants, and enclosure/intersection hit-testing).
//!
//! Split out of `svg_animated_d1q.rs` to keep both modules well below the
//! 1,500-line module cap.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::svg_animated_d1q::{ctor_last, mk_svg_anim_length, mk_svg_anim_par};
use super::svg_values_d1q::{
    el_get_attr, get_num, mk_svg_angle, mk_svg_length, mk_svg_matrix, mk_svg_number, mk_svg_point,
    mk_svg_rect, mk_svg_transform, set_num, svg_bag_ensure, svg_bag_get, svg_dacc, svg_dconst,
    svg_dmth, svg_proto, xf_apply_matrix_val,
};

pub(super) unsafe extern "C" fn cb_svg_root_len_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let attr = args
        .data()
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let key = format!("sal_{attr}");
    if let Some(hit) = get_prop(scope, bag, &key).filter(|v| !v.is_null_or_undefined()) {
        rv.set(hit);
        return;
    }
    let al = mk_svg_anim_length(scope, global, Some(args.this()), &attr, None, false);
    set_prop(scope, bag, &key, al.into());
    rv.set(al.into());
}

pub(super) unsafe extern "C" fn cb_svg_root_scale_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let cs = svg_bag_get(scope, global, args.this().into())
        .and_then(|b| get_num(scope, b, "cs"))
        .unwrap_or(1.0);
    rv.set(v8::Number::new(scope, cs).into());
}

pub(super) unsafe extern "C" fn cb_svg_root_scale_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    let cs = if nv.is_nan() || nv == 0.0 { 0.0 } else { nv };
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    set_num(scope, bag, "cs", cs);
}

pub(super) unsafe extern "C" fn cb_svg_root_translate_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let pan = get_prop(scope, bag, "pan")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| {
            let p = v8::Object::new(scope);
            set_num(scope, p, "x", 0.0);
            set_num(scope, p, "y", 0.0);
            set_prop(scope, bag, "pan", p.into());
            p
        });
    rv.set(mk_svg_point(scope, global, Some(pan), false).into());
}

pub(super) unsafe extern "C" fn cb_svg_root_par_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    if let Some(hit) = get_prop(scope, bag, "spar").filter(|v| !v.is_null_or_undefined()) {
        rv.set(hit);
        return;
    }
    let spar = mk_svg_anim_par(scope, global, Some(args.this()));
    set_prop(scope, bag, "spar", spar.into());
    rv.set(spar.into());
}

pub(super) unsafe extern "C" fn cb_svg_root_zap_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let zap = svg_bag_get(scope, global, args.this().into())
        .and_then(|b| get_num(scope, b, "zap"))
        .map(|n| n as i32)
        .unwrap_or(2);
    rv.set(v8::Integer::new(scope, zap).into());
}

pub(super) unsafe extern "C" fn cb_svg_root_zap_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    let zap = if nv == 1.0 {
        1
    } else if nv == 2.0 {
        2
    } else {
        0
    };
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    set_num(scope, bag, "zap", f64::from(zap));
}

pub(super) unsafe extern "C" fn cb_svg_root_false(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    ReturnValue::<v8::Value>::from_function_callback_info(info).set_bool(false);
}

pub(super) unsafe extern "C" fn cb_svg_root_zero(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Integer::new(scope, 0).into());
}

pub(super) unsafe extern "C" fn cb_svg_root_one(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Integer::new(scope, 1).into());
}

pub(super) unsafe extern "C" fn cb_svg_root_noop(_: *const FunctionCallbackInfo) {}

fn is_real_svg_svg_element(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> bool {
    let nid_k = v8::String::new(scope, "_nid").unwrap();
    if !this.has_own_property(scope, nid_k.into()).unwrap_or(false) {
        return false;
    }
    let ln = get_prop(scope, this, "localName")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope));
    let ns = get_prop(scope, this, "namespaceURI")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope));
    ln.as_deref() == Some("svg") && ns.as_deref() == Some("http://www.w3.org/2000/svg")
}

pub(super) unsafe extern "C" fn cb_svg_root_factory(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !is_real_svg_svg_element(scope, args.this()) {
        let msg = v8::String::new(scope, "Illegal invocation").unwrap();
        let exc = v8::Exception::type_error(scope, msg);
        scope.throw_exception(exc);
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let obj = match kind {
        0 => mk_svg_angle(scope, global, None, None),
        1 => mk_svg_length(scope, global, None, "", false, None, false),
        2 => mk_svg_matrix(scope, global, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
        3 => mk_svg_number(scope, global),
        4 => mk_svg_point(scope, global, None, false),
        5 => mk_svg_rect(scope, global, None, None, None),
        _ => mk_svg_transform(scope, global),
    };
    rv.set(obj.into());
}

pub(super) unsafe extern "C" fn cb_svg_root_xf_from_matrix(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let t = mk_svg_transform(scope, global);
    xf_apply_matrix_val(scope, global, t.into(), args.get(0));
    rv.set(t.into());
}

const MAX_SVG_WALK_DEPTH: usize = 256;

fn walk_get_by_id<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
    id: &str,
) -> Option<Local<'s, v8::Object>> {
    walk_get_by_id_depth(scope, node, id, 0)
}

fn walk_get_by_id_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
    id: &str,
    depth: usize,
) -> Option<Local<'s, v8::Object>> {
    if depth >= MAX_SVG_WALK_DEPTH || scope.is_execution_terminating() {
        return None;
    }
    let children =
        get_prop(scope, node, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let len = get_prop(scope, children, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(100_000);
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        let Some(c_obj) = children
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if el_get_attr(scope, c_obj, "id").as_deref() == Some(id) {
            return Some(c_obj);
        }
        if let Some(found) = walk_get_by_id_depth(scope, c_obj, id, depth + 1) {
            return Some(found);
        }
    }
    None
}

pub(super) unsafe extern "C" fn cb_svg_root_get_by_id(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(id_js) = args.get(0).to_string(scope) else {
        return;
    };
    let id = id_js.to_rust_string_lossy(scope);
    match walk_get_by_id(scope, args.this(), &id) {
        Some(el) => rv.set(el.into()),
        None => rv.set_null(),
    }
}

// ---------- SVG hit-test geometry (`gbox` / `rbox` / `listBy`) --------------

fn parse_float_js_prefix(s: &str) -> Option<f64> {
    let t = s.trim_start();
    let b = t.as_bytes();
    if b.is_empty() {
        return None;
    }
    let mut i = 0;
    if b[i] == b'+' || b[i] == b'-' {
        i += 1;
    }
    let mut has_d = false;
    while i < b.len() && b[i].is_ascii_digit() {
        has_d = true;
        i += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            has_d = true;
            i += 1;
        }
    }
    if !has_d {
        return None;
    }
    let mut end = i;
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let es = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > es {
            end = j;
        }
    }
    t[..end].parse::<f64>().ok()
}

fn extract_path_nums(d: &str) -> Vec<f64> {
    let b = d.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        if b[i] == b'-' {
            i += 1;
        }
        let mut has_d = false;
        while i < b.len() && b[i].is_ascii_digit() {
            has_d = true;
            i += 1;
        }
        if i < b.len() && b[i] == b'.' && i + 1 < b.len() && b[i + 1].is_ascii_digit() {
            i += 1;
            while i < b.len() && b[i].is_ascii_digit() {
                has_d = true;
                i += 1;
            }
        }
        if !has_d {
            i = start + 1;
            continue;
        }
        let mut end = i;
        if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
            let mut j = i + 1;
            if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
                j += 1;
            }
            let es = j;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j > es {
                end = j;
            }
        }
        if let Ok(v) = d[start..end].parse::<f64>() {
            out.push(v);
        }
        i = end;
    }
    out
}

fn el_num_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, k: &str) -> f64 {
    el_get_attr(scope, el, k)
        .and_then(|s| parse_float_js_prefix(&s))
        .filter(|v| !v.is_nan())
        .unwrap_or(0.0)
}

fn gbox(scope: &mut v8::PinScope<'_, '_>, el_val: Local<'_, v8::Value>) -> Option<[f64; 4]> {
    let el = Local::<v8::Object>::try_from(el_val).ok()?;
    let ln = get_prop(scope, el, "localName")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))?;
    match ln.as_str() {
        "circle" => {
            let r = el_num_attr(scope, el, "r").max(0.0);
            Some([
                el_num_attr(scope, el, "cx") - r,
                el_num_attr(scope, el, "cy") - r,
                2.0 * r,
                2.0 * r,
            ])
        }
        "ellipse" => {
            let rx = el_num_attr(scope, el, "rx").max(0.0);
            let ry = el_num_attr(scope, el, "ry").max(0.0);
            Some([
                el_num_attr(scope, el, "cx") - rx,
                el_num_attr(scope, el, "cy") - ry,
                2.0 * rx,
                2.0 * ry,
            ])
        }
        "rect" | "image" => Some([
            el_num_attr(scope, el, "x"),
            el_num_attr(scope, el, "y"),
            el_num_attr(scope, el, "width"),
            el_num_attr(scope, el, "height"),
        ]),
        "line" => {
            let x1 = el_num_attr(scope, el, "x1");
            let y1 = el_num_attr(scope, el, "y1");
            let x2 = el_num_attr(scope, el, "x2");
            let y2 = el_num_attr(scope, el, "y2");
            Some([x1.min(x2), y1.min(y2), (x2 - x1).abs(), (y2 - y1).abs()])
        }
        "polyline" | "polygon" => {
            let pts: Vec<f64> = el_get_attr(scope, el, "points")
                .unwrap_or_default()
                .trim()
                .split(|c: char| c.is_whitespace() || c == ',')
                .filter(|t| !t.is_empty())
                .filter_map(|t| t.parse::<f64>().ok().filter(|v| !v.is_nan()))
                .collect();
            if pts.len() < 2 {
                return Some([0.0; 4]);
            }
            let (mut x0, mut x1, mut y0, mut y1) = (
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
            );
            for (i, &v) in pts.iter().enumerate() {
                if i % 2 == 0 {
                    x0 = x0.min(v);
                    x1 = x1.max(v);
                } else {
                    y0 = y0.min(v);
                    y1 = y1.max(v);
                }
            }
            Some([x0, y0, x1 - x0, y1 - y0])
        }
        "path" => {
            let nums = extract_path_nums(&el_get_attr(scope, el, "d").unwrap_or_default());
            if nums.len() < 2 {
                return Some([0.0; 4]);
            }
            let (mut x0, mut x1, mut y0, mut y1) = (
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
            );
            let mut i = 0;
            while i + 1 < nums.len() {
                x0 = x0.min(nums[i]);
                x1 = x1.max(nums[i]);
                y0 = y0.min(nums[i + 1]);
                y1 = y1.max(nums[i + 1]);
                i += 2;
            }
            Some([x0, y0, x1 - x0, y1 - y0])
        }
        "text" | "use" => Some([0.0; 4]),
        _ => None,
    }
}

fn rbox(scope: &mut v8::PinScope<'_, '_>, rect_val: Local<'_, v8::Value>) -> [f64; 4] {
    let Ok(ro) = Local::<v8::Object>::try_from(rect_val) else {
        return [0.0; 4];
    };
    let mut out = [0.0; 4];
    for (i, k) in ["x", "y", "width", "height"].iter().enumerate() {
        let v = get_prop(scope, ro, k)
            .and_then(|x| x.number_value(scope))
            .unwrap_or(0.0);
        out[i] = if v.is_nan() || v == 0.0 { 0.0 } else { v };
    }
    out
}

fn box_matches(b: [f64; 4], r: [f64; 4], enclosure: bool) -> bool {
    if enclosure {
        b[0] >= r[0] && b[1] >= r[1] && b[0] + b[2] <= r[0] + r[2] && b[1] + b[3] <= r[1] + r[3]
    } else {
        b[0] < r[0] + r[2] && b[0] + b[2] > r[0] && b[1] < r[1] + r[3] && b[1] + b[3] > r[1]
    }
}

pub(super) unsafe extern "C" fn cb_svg_root_check_geom(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let enclosure = args.data().int32_value(scope).unwrap_or(0) == 1;
    let Some(b) = gbox(scope, args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let r = rbox(scope, args.get(1));
    rv.set_bool(box_matches(b, r, enclosure));
}

fn walk_list_by<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
    r: [f64; 4],
    enclosure: bool,
    out: &mut Vec<Local<'s, v8::Object>>,
) {
    walk_list_by_depth(scope, node, r, enclosure, out, 0);
}

fn walk_list_by_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
    r: [f64; 4],
    enclosure: bool,
    out: &mut Vec<Local<'s, v8::Object>>,
    depth: usize,
) {
    if depth >= MAX_SVG_WALK_DEPTH || scope.is_execution_terminating() {
        return;
    }
    let Some(children) =
        get_prop(scope, node, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let len = get_prop(scope, children, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(100_000);
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        let Some(c_obj) = children
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if let Some(b) = gbox(scope, c_obj.into()) {
            if box_matches(b, r, enclosure) {
                out.push(c_obj);
            }
        }
        walk_list_by_depth(scope, c_obj, r, enclosure, out, depth + 1);
    }
}

pub(super) unsafe extern "C" fn cb_svg_root_list_geom(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let enclosure = args.data().int32_value(scope).unwrap_or(0) == 1;
    let r = rbox(scope, args.get(0));
    let root = Local::<v8::Object>::try_from(args.get(1))
        .ok()
        .filter(|ro| get_prop(scope, *ro, "children").is_some_and(|v| v.boolean_value(scope)))
        .unwrap_or_else(|| args.this());
    let mut matched = Vec::new();
    walk_list_by(scope, root, r, enclosure, &mut matched);
    let arr = v8::Array::new(scope, matched.len() as i32);
    for (i, el) in matched.into_iter().enumerate() {
        arr.set_index(scope, i as u32, el.into());
    }
    let global = scope.get_current_context().global(scope);
    if let Some(nl) = call_global(scope, global, "__diting_mkNodeList", &[arr.into()]) {
        rv.set(nl);
    }
}

pub(super) fn install_svg_root_proto(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some((ctor, sp)) = svg_proto(scope, global, "SVGSVGElement") {
        let ctor_obj: Local<v8::Object> = ctor.into();
        let vb_k: Local<Name> = v8_str(scope, "viewBox").into();
        let vb_desc = sp.get_own_property_descriptor(scope, vb_k);
        if vb_desc.is_some_and(|v| !v.is_undefined()) {
            let _ = sp.delete(scope, vb_k.into());
        }
        for k in ["x", "y", "width", "height"] {
            let ks = v8_str(scope, k);
            svg_dacc(scope, sp, k, cb_svg_root_len_get, None, Some(ks.into()));
        }
        svg_dacc(
            scope,
            sp,
            "currentScale",
            cb_svg_root_scale_get,
            Some(cb_svg_root_scale_set),
            None,
        );
        svg_dacc(
            scope,
            sp,
            "currentTranslate",
            cb_svg_root_translate_get,
            None,
            None,
        );
        if let Some(vbd) = vb_desc.filter(|v| !v.is_undefined()) {
            if let Some(obj_ctor) = get_prop(scope, global, "Object")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = super::blob_form_d1e::call_method(
                    scope,
                    obj_ctor,
                    "defineProperty",
                    &[sp.into(), vb_k.into(), vbd],
                );
            }
        }
        svg_dacc(
            scope,
            sp,
            "preserveAspectRatio",
            cb_svg_root_par_get,
            None,
            None,
        );
        svg_dacc(
            scope,
            sp,
            "zoomAndPan",
            cb_svg_root_zap_get,
            Some(cb_svg_root_zap_set),
            None,
        );
        for (cname, cval) in [
            ("SVG_ZOOMANDPAN_UNKNOWN", 0),
            ("SVG_ZOOMANDPAN_DISABLE", 1),
            ("SVG_ZOOMANDPAN_MAGNIFY", 2),
        ] {
            svg_dconst(scope, sp, cname, cval);
            svg_dconst(scope, ctor_obj, cname, cval);
        }

        let i0 = v8::Integer::new(scope, 0);
        let i1 = v8::Integer::new(scope, 1);
        svg_dmth(scope, sp, "animationsPaused", 0, cb_svg_root_false, None);
        svg_dmth(
            scope,
            sp,
            "checkEnclosure",
            2,
            cb_svg_root_check_geom,
            Some(i1.into()),
        );
        svg_dmth(
            scope,
            sp,
            "checkIntersection",
            2,
            cb_svg_root_check_geom,
            Some(i0.into()),
        );
        for (fname, fkind) in [
            ("createSVGAngle", 0),
            ("createSVGLength", 1),
            ("createSVGMatrix", 2),
            ("createSVGNumber", 3),
            ("createSVGPoint", 4),
            ("createSVGRect", 5),
            ("createSVGTransform", 6),
        ] {
            let fk = v8::Integer::new(scope, fkind);
            svg_dmth(scope, sp, fname, 0, cb_svg_root_factory, Some(fk.into()));
        }
        svg_dmth(
            scope,
            sp,
            "createSVGTransformFromMatrix",
            1,
            cb_svg_root_xf_from_matrix,
            None,
        );
        svg_dmth(scope, sp, "deselectAll", 0, cb_svg_root_noop, None);
        svg_dmth(scope, sp, "forceRedraw", 0, cb_svg_root_noop, None);
        svg_dmth(scope, sp, "getCurrentTime", 0, cb_svg_root_zero, None);
        svg_dmth(scope, sp, "getElementById", 1, cb_svg_root_get_by_id, None);
        svg_dmth(
            scope,
            sp,
            "getEnclosureList",
            2,
            cb_svg_root_list_geom,
            Some(i1.into()),
        );
        svg_dmth(
            scope,
            sp,
            "getIntersectionList",
            2,
            cb_svg_root_list_geom,
            Some(i0.into()),
        );
        svg_dmth(scope, sp, "pauseAnimations", 0, cb_svg_root_noop, None);
        svg_dmth(scope, sp, "setCurrentTime", 1, cb_svg_root_noop, None);
        svg_dmth(scope, sp, "suspendRedraw", 1, cb_svg_root_one, None);
        svg_dmth(scope, sp, "unpauseAnimations", 0, cb_svg_root_noop, None);
        svg_dmth(scope, sp, "unsuspendRedraw", 1, cb_svg_root_noop, None);
        svg_dmth(scope, sp, "unsuspendRedrawAll", 0, cb_svg_root_noop, None);
        ctor_last(scope, sp);
    }
}
