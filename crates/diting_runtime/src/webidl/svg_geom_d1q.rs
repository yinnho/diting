//! Phase D1q: Native SVG geometric value interfaces (`SVGPoint`, `SVGMatrix`,
//! `SVGTransform`, `SVGPreserveAspectRatio`).

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::finalize_window::{make_native_fn, RawCb};
use super::svg_lists_d1q::pl_item_flush;
use super::svg_values_d1q::{
    el_get_attr, el_set_attr, fmt_num, get_num, install_hidden_fn, new_with_proto, set_num,
    svg_bag_ensure, svg_bag_get, svg_dacc, svg_dmth, svg_proto, svg_throw_dom, svg_throw_type,
};

pub(crate) fn svg_geom_external_refs() -> [RawCb; 36] {
    [
        cb_svg_rect_get,
        cb_svg_rect_set,
        cb_mk_svg_rect,
        cb_mk_svg_rect_attach,
        cb_svg_pt_x_get,
        cb_svg_pt_x_set,
        cb_svg_pt_y_get,
        cb_svg_pt_y_set,
        cb_svg_pt_matrix_transform,
        cb_mk_svg_point,
        cb_svg_point_illegal_ctor,
        cb_svg_mat_comp_get,
        cb_svg_mat_comp_set,
        cb_svg_mat_multiply,
        cb_svg_mat_translate,
        cb_svg_mat_scale,
        cb_svg_mat_scale_non_uniform,
        cb_svg_mat_rotate,
        cb_svg_mat_rotate_from_vector,
        cb_svg_mat_flip_x,
        cb_svg_mat_flip_y,
        cb_svg_mat_skew_x,
        cb_svg_mat_skew_y,
        cb_svg_mat_inverse,
        cb_mk_svg_matrix,
        cb_svg_xf_type_get,
        cb_svg_xf_matrix_get,
        cb_svg_xf_angle_get,
        cb_svg_xf_set_matrix,
        cb_svg_xf_set_translate,
        cb_svg_xf_set_scale,
        cb_svg_xf_set_rotate,
        cb_svg_xf_set_skew_x,
        cb_svg_xf_set_skew_y,
        cb_mk_svg_transform,
        cb_svg_par_dispatch,
    ]
}

// ---------- SVGPoint --------------------------------------------------------

pub(crate) fn mk_svg_point<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    store: Option<Local<'_, v8::Object>>,
    ro: bool,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGPoint");
    let bag = svg_bag_ensure(scope, global, o.into());
    let ps = store.unwrap_or_else(|| {
        let d = v8::Object::new(scope);
        set_num(scope, d, "x", 0.0);
        set_num(scope, d, "y", 0.0);
        d
    });
    set_prop(scope, bag, "ps", ps.into());
    if ro {
        set_bool(scope, bag, "ro", true);
    }
    o
}

pub(crate) fn svg_point_store<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    pt: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(bag) = svg_bag_get(scope, global, pt) {
        if let Some(ps) =
            get_prop(scope, bag, "ps").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(ps);
        }
    }
    Local::<v8::Object>::try_from(pt)
        .ok()
        .and_then(|o| get_prop(scope, o, "_ps"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn pt_set_coord(info: *const FunctionCallbackInfo, key: &str) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this_v: Local<v8::Value> = args.this().into();
    let ro = svg_bag_get(scope, global, this_v)
        .and_then(|b| get_prop(scope, b, "ro"))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if ro {
        svg_throw_dom(
            scope,
            &format!("Failed to set the '{key}' property on 'SVGPoint': This object is read-only."),
            "NoModificationAllowedError",
        );
        return;
    }
    let Some(ps) = svg_point_store(scope, global, this_v) else {
        return;
    };
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    set_num(scope, ps, key, nv);
    pl_item_flush(scope, global, ps);
}

unsafe extern "C" fn cb_svg_pt_x_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let x = svg_point_store(scope, global, args.this().into())
        .and_then(|ps| get_num(scope, ps, "x"))
        .unwrap_or(0.0);
    rv.set(v8::Number::new(scope, x).into());
}

unsafe extern "C" fn cb_svg_pt_x_set(info: *const FunctionCallbackInfo) {
    pt_set_coord(info, "x");
}

unsafe extern "C" fn cb_svg_pt_y_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let y = svg_point_store(scope, global, args.this().into())
        .and_then(|ps| get_num(scope, ps, "y"))
        .unwrap_or(0.0);
    rv.set(v8::Number::new(scope, y).into());
}

unsafe extern "C" fn cb_svg_pt_y_set(info: *const FunctionCallbackInfo) {
    pt_set_coord(info, "y");
}

unsafe extern "C" fn cb_svg_pt_matrix_transform(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (x, y) = svg_point_store(scope, global, args.this().into())
        .map(|ps| {
            (
                get_num(scope, ps, "x").unwrap_or(0.0),
                get_num(scope, ps, "y").unwrap_or(0.0),
            )
        })
        .unwrap_or((0.0, 0.0));
    let arg0 = args.get(0);
    let m_obj = if arg0.is_null_or_undefined() {
        None
    } else if let Ok(o) = Local::<v8::Object>::try_from(arg0) {
        Some(o)
    } else {
        svg_throw_type(
            scope,
            "Failed to execute 'matrixTransform' on 'SVGPoint': parameter 1 is not of type 'DOMMatrix2DInit'.",
        );
        return;
    };
    let read_comp = |sc: &mut v8::PinScope<'_, '_>, k: &str, default: f64| -> Option<f64> {
        let Some(mo) = m_obj else {
            return Some(default);
        };
        let key = v8_str(sc, k);
        let pv = mo.get(sc, key.into())?;
        if pv.is_undefined() {
            return Some(default);
        }
        let v = pv.number_value(sc)?;
        Some(if v == 0.0 { 0.0 } else { v })
    };
    let Some(ma) = read_comp(scope, "a", 1.0) else {
        return;
    };
    let Some(mb) = read_comp(scope, "b", 0.0) else {
        return;
    };
    let Some(mc) = read_comp(scope, "c", 0.0) else {
        return;
    };
    let Some(md) = read_comp(scope, "d", 1.0) else {
        return;
    };
    let Some(me) = read_comp(scope, "e", 0.0) else {
        return;
    };
    let Some(mf) = read_comp(scope, "f", 0.0) else {
        return;
    };
    let nx = ma * x + mc * y + me;
    let ny = mb * x + md * y + mf;
    let st = v8::Object::new(scope);
    set_num(scope, st, "x", nx);
    set_num(scope, st, "y", ny);
    rv.set(mk_svg_point(scope, global, Some(st), false).into());
}

unsafe extern "C" fn cb_mk_svg_point(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let st = Local::<v8::Object>::try_from(args.get(0)).ok();
    let ro = args.get(1).boolean_value(scope);
    rv.set(mk_svg_point(scope, global, st, ro).into());
}

unsafe extern "C" fn cb_svg_point_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    svg_throw_type(scope, "Failed to construct 'SVGPoint': Illegal constructor");
}

// ---------- SVGMatrix -------------------------------------------------------

const MAT_KEYS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];
const IDENT_M: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

pub(crate) fn mk_svg_matrix<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    m: [f64; 6],
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGMatrix");
    let bag = svg_bag_ensure(scope, global, o.into());
    for (i, k) in MAT_KEYS.iter().enumerate() {
        set_num(scope, bag, k, m[i]);
    }
    o
}

pub(crate) fn read_svg_matrix(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> [f64; 6] {
    if let Some(bag) = svg_bag_get(scope, global, val) {
        if get_prop(scope, bag, "a").is_some_and(|v| !v.is_undefined()) {
            let mut out = IDENT_M;
            for (i, k) in MAT_KEYS.iter().enumerate() {
                out[i] = get_num(scope, bag, k).unwrap_or(IDENT_M[i]);
            }
            return out;
        }
    }
    IDENT_M
}

fn mat_mul(x: [f64; 6], y: [f64; 6]) -> [f64; 6] {
    [
        x[0] * y[0] + x[2] * y[1],
        x[1] * y[0] + x[3] * y[1],
        x[0] * y[2] + x[2] * y[3],
        x[1] * y[2] + x[3] * y[3],
        x[0] * y[4] + x[2] * y[5] + x[4],
        x[1] * y[4] + x[3] * y[5] + x[5],
    ]
}

fn num_or_zero(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> Option<f64> {
    let n = v.number_value(scope)?;
    Some(if n.is_nan() || n == 0.0 { 0.0 } else { n })
}

unsafe extern "C" fn cb_svg_mat_comp_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(v8::Number::new(scope, m[idx]).into());
}

unsafe extern "C" fn cb_svg_mat_comp_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let cur = read_svg_matrix(scope, global, args.this().into());
    let bag = svg_bag_ensure(scope, global, args.this().into());
    for (i, k) in MAT_KEYS.iter().enumerate() {
        set_num(scope, bag, k, if i == idx { nv } else { cur[i] });
    }
}

unsafe extern "C" fn cb_svg_mat_multiply(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let m1 = read_svg_matrix(scope, global, args.this().into());
    let m2 = read_svg_matrix(scope, global, args.get(0));
    rv.set(mk_svg_matrix(scope, global, mat_mul(m1, m2)).into());
}

unsafe extern "C" fn cb_svg_mat_translate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(x) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let Some(y) = num_or_zero(scope, args.get(1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [1.0, 0.0, 0.0, 1.0, x, y])).into());
}

unsafe extern "C" fn cb_svg_mat_scale(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(f) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [f, 0.0, 0.0, f, 0.0, 0.0])).into());
}

unsafe extern "C" fn cb_svg_mat_scale_non_uniform(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(sx) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let Some(sy) = num_or_zero(scope, args.get(1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [sx, 0.0, 0.0, sy, 0.0, 0.0])).into());
}

unsafe extern "C" fn cb_svg_mat_rotate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(a) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let r = a * std::f64::consts::PI / 180.0;
    let (s, c) = r.sin_cos();
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [c, s, -s, c, 0.0, 0.0])).into());
}

unsafe extern "C" fn cb_svg_mat_rotate_from_vector(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(x) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let Some(y) = num_or_zero(scope, args.get(1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let m0 = read_svg_matrix(scope, global, args.this().into());
    if x == 0.0 && y == 0.0 {
        rv.set(mk_svg_matrix(scope, global, m0).into());
        return;
    }
    let l = x.hypot(y);
    let r = (y / l).atan2(x / l);
    let (s, c) = r.sin_cos();
    rv.set(mk_svg_matrix(scope, global, mat_mul(m0, [c, s, -s, c, 0.0, 0.0])).into());
}

unsafe extern "C" fn cb_svg_mat_flip_x(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [-1.0, 0.0, 0.0, 1.0, 0.0, 0.0])).into());
}

unsafe extern "C" fn cb_svg_mat_flip_y(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [1.0, 0.0, 0.0, -1.0, 0.0, 0.0])).into());
}

unsafe extern "C" fn cb_svg_mat_skew_x(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(a) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let t = (a * std::f64::consts::PI / 180.0).tan();
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [1.0, 0.0, t, 1.0, 0.0, 0.0])).into());
}

unsafe extern "C" fn cb_svg_mat_skew_y(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(a) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let t = (a * std::f64::consts::PI / 180.0).tan();
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    rv.set(mk_svg_matrix(scope, global, mat_mul(m, [1.0, t, 0.0, 1.0, 0.0, 0.0])).into());
}

unsafe extern "C" fn cb_svg_mat_inverse(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let m = read_svg_matrix(scope, global, args.this().into());
    let det = m[0] * m[3] - m[1] * m[2];
    if det == 0.0 {
        svg_throw_dom(
            scope,
            "Failed to execute 'inverse' on 'SVGMatrix': The matrix is not invertible.",
            "InvalidStateError",
        );
        return;
    }
    let inv = [
        m[3] / det,
        -m[1] / det,
        -m[2] / det,
        m[0] / det,
        (m[2] * m[5] - m[3] * m[4]) / det,
        (m[1] * m[4] - m[0] * m[5]) / det,
    ];
    rv.set(mk_svg_matrix(scope, global, inv).into());
}

unsafe extern "C" fn cb_mk_svg_matrix(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    rv.set(mk_svg_matrix(scope, global, IDENT_M).into());
}

// ---------- SVGTransform ----------------------------------------------------

pub(crate) fn mk_svg_transform<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    new_with_proto(scope, global, "SVGTransform")
}

pub(crate) fn xf_set_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
    m6: [f64; 6],
    tt: i32,
    ta: f64,
) {
    let bag = svg_bag_ensure(scope, global, this_val);
    let mo = mk_svg_matrix(scope, global, m6);
    set_prop(scope, bag, "tm", mo.into());
    set_num(scope, bag, "tt", f64::from(tt));
    set_num(
        scope,
        bag,
        "ta",
        if ta.is_nan() || ta == 0.0 { 0.0 } else { ta },
    );
}

pub(crate) fn xf_read_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xf: Local<'_, v8::Value>,
) -> (i32, [f64; 6], f64) {
    let Some(bag) = svg_bag_get(scope, global, xf) else {
        return (1, IDENT_M, 0.0);
    };
    let tt = get_num(scope, bag, "tt").map(|n| n as i32).unwrap_or(1);
    let ta = get_num(scope, bag, "ta").unwrap_or(0.0);
    let m6 = get_prop(scope, bag, "tm")
        .filter(|v| !v.is_null_or_undefined())
        .map(|tm| read_svg_matrix(scope, global, tm))
        .unwrap_or(IDENT_M);
    (tt, m6, ta)
}

unsafe extern "C" fn cb_svg_xf_type_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let tt = svg_bag_get(scope, global, args.this().into())
        .and_then(|b| get_num(scope, b, "tt"))
        .map(|n| n as i32)
        .unwrap_or(1);
    rv.set(v8::Integer::new(scope, tt).into());
}

unsafe extern "C" fn cb_svg_xf_matrix_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    if let Some(tm) = get_prop(scope, bag, "tm").filter(|v| !v.is_null_or_undefined()) {
        rv.set(tm);
        return;
    }
    let tm = mk_svg_matrix(scope, global, IDENT_M);
    set_prop(scope, bag, "tm", tm.into());
    rv.set(tm.into());
}

unsafe extern "C" fn cb_svg_xf_angle_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let ta = svg_bag_get(scope, global, args.this().into())
        .and_then(|b| get_num(scope, b, "ta"))
        .unwrap_or(0.0);
    rv.set(v8::Number::new(scope, ta).into());
}

pub(crate) fn xf_apply_matrix_val(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xf: Local<'_, v8::Value>,
    m_arg: Local<'_, v8::Value>,
) {
    let s = read_svg_matrix(scope, global, m_arg);
    let mut clean = [0.0; 6];
    for i in 0..6 {
        clean[i] = if s[i].is_nan() || s[i] == 0.0 {
            0.0
        } else {
            s[i]
        };
    }
    xf_set_state(scope, global, xf, clean, 1, 0.0);
}

unsafe extern "C" fn cb_svg_xf_set_matrix(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    xf_apply_matrix_val(scope, global, args.this().into(), args.get(0));
}

unsafe extern "C" fn cb_svg_xf_set_translate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(x) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let Some(y) = num_or_zero(scope, args.get(1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    xf_set_state(
        scope,
        global,
        args.this().into(),
        [1.0, 0.0, 0.0, 1.0, x, y],
        2,
        0.0,
    );
}

unsafe extern "C" fn cb_svg_xf_set_scale(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sx) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let Some(sy) = num_or_zero(scope, args.get(1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    xf_set_state(
        scope,
        global,
        args.this().into(),
        [sx, 0.0, 0.0, sy, 0.0, 0.0],
        3,
        0.0,
    );
}

unsafe extern "C" fn cb_svg_xf_set_rotate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(a) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let Some(cx) = num_or_zero(scope, args.get(1)) else {
        return;
    };
    let Some(cy) = num_or_zero(scope, args.get(2)) else {
        return;
    };
    let r = a * std::f64::consts::PI / 180.0;
    let (s, c) = r.sin_cos();
    let global = scope.get_current_context().global(scope);
    let m6 = [c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy];
    xf_set_state(scope, global, args.this().into(), m6, 4, a);
}

unsafe extern "C" fn cb_svg_xf_set_skew_x(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(a) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let t = (a * std::f64::consts::PI / 180.0).tan();
    let global = scope.get_current_context().global(scope);
    xf_set_state(
        scope,
        global,
        args.this().into(),
        [1.0, 0.0, t, 1.0, 0.0, 0.0],
        5,
        a,
    );
}

unsafe extern "C" fn cb_svg_xf_set_skew_y(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(a) = num_or_zero(scope, args.get(0)) else {
        return;
    };
    let t = (a * std::f64::consts::PI / 180.0).tan();
    let global = scope.get_current_context().global(scope);
    xf_set_state(
        scope,
        global,
        args.this().into(),
        [1.0, t, 0.0, 1.0, 0.0, 0.0],
        6,
        a,
    );
}

unsafe extern "C" fn cb_mk_svg_transform(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    rv.set(mk_svg_transform(scope, global).into());
}

// ---------- SVGPreserveAspectRatio ------------------------------------------

fn aln_from_kw(s: &str) -> i32 {
    match s {
        "none" => 1,
        "xminymin" => 2,
        "xmidymin" => 3,
        "xmaxymin" => 4,
        "xminymid" => 5,
        "xmidymid" => 6,
        "xmaxymid" => 7,
        "xminymax" => 8,
        "xmidymax" => 9,
        "xmaxymax" => 10,
        _ => 6,
    }
}

fn aln_to_kw(a: i32) -> &'static str {
    match a {
        1 => "none",
        2 => "xMinYMin",
        3 => "xMidYMin",
        4 => "xMaxYMin",
        5 => "xMinYMid",
        6 => "xMidYMid",
        7 => "xMaxYMid",
        8 => "xMinYMax",
        9 => "xMidYMax",
        10 => "xMaxYMax",
        _ => "xMidYMid",
    }
}

pub(crate) fn mk_svg_par<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    ro: bool,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGPreserveAspectRatio");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    set_bool(scope, bag, "ro", ro);
    o
}

fn par_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
) -> (i32, i32) {
    let Some(bag) = svg_bag_get(scope, global, this_val) else {
        return (6, 1);
    };
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let raw = el_get_attr(scope, el, "preserveAspectRatio")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let mut it = raw.split_whitespace();
        let t0 = it.next().unwrap_or("");
        let t1 = it.next().unwrap_or("");
        return (aln_from_kw(t0), if t1 == "slice" { 2 } else { 1 });
    }
    (
        get_num(scope, bag, "align").map(|n| n as i32).unwrap_or(6),
        get_num(scope, bag, "mos").map(|n| n as i32).unwrap_or(1),
    )
}

fn par_write(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
    a: i32,
    m: i32,
) {
    let bag = svg_bag_ensure(scope, global, this_val);
    let ro = get_prop(scope, bag, "ro")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if ro {
        svg_throw_dom(
            scope,
            "Failed to set the value: the object is read-only.",
            "NoModificationAllowedError",
        );
        return;
    }
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let ser = format!("{} {}", aln_to_kw(a), if m == 2 { "slice" } else { "meet" });
        el_set_attr(scope, el, "preserveAspectRatio", &ser);
    } else {
        set_num(scope, bag, "align", f64::from(a));
        set_num(scope, bag, "mos", f64::from(m));
    }
}

// Mode encoded in `data`: 0=get align, 1=set align, 2=get mos, 3=set mos, 4=__diting_svgPAR
unsafe extern "C" fn cb_svg_par_dispatch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    match mode {
        0 => {
            let (a, _) = par_raw(scope, global, args.this().into());
            rv.set(v8::Integer::new(scope, a).into());
        }
        1 => {
            let Some(nv) = args.get(0).number_value(scope) else {
                return;
            };
            let (_, m) = par_raw(scope, global, args.this().into());
            par_write(scope, global, args.this().into(), nv as i32, m);
        }
        2 => {
            let (_, m) = par_raw(scope, global, args.this().into());
            rv.set(v8::Integer::new(scope, m).into());
        }
        3 => {
            let Some(nv) = args.get(0).number_value(scope) else {
                return;
            };
            let (a, _) = par_raw(scope, global, args.this().into());
            par_write(scope, global, args.this().into(), a, nv as i32);
        }
        _ => {
            let el = Local::<v8::Object>::try_from(args.get(0)).ok();
            let ro = args.get(1).boolean_value(scope);
            rv.set(mk_svg_par(scope, global, el, ro).into());
        }
    }
}

const RECT_KEYS: [&str; 4] = ["x", "y", "width", "height"];

pub(crate) fn mk_svg_rect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    store: Option<Local<'_, v8::Object>>,
    el: Option<Local<'_, v8::Object>>,
    attr: Option<&str>,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGRect");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    if let Some(a) = attr {
        set_str(scope, bag, "attr", a);
    } else {
        let r = store.unwrap_or_else(|| {
            let d = v8::Object::new(scope);
            for k in RECT_KEYS {
                set_num(scope, d, k, 0.0);
            }
            d
        });
        set_prop(scope, bag, "r", r.into());
    }
    o
}

fn rect_parse_attr(s: &str) -> [f64; 4] {
    let t = s.trim();
    if t.is_empty() {
        return [0.0; 4];
    }
    let mut out = [0.0; 4];
    for (i, tok) in t
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|p| !p.is_empty())
        .take(4)
        .enumerate()
    {
        if let Ok(v) = tok.parse::<f64>() {
            if !v.is_nan() {
                out[i] = v;
            }
        }
    }
    out
}

fn svg_rect_bag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let bag = svg_bag_get(scope, global, this)?;
    let has_el = get_prop(scope, bag, "el").is_some_and(|x| !x.is_null_or_undefined());
    let has_r = get_prop(scope, bag, "r").is_some_and(|x| !x.is_null_or_undefined());
    (has_el || has_r).then_some(bag)
}

unsafe extern "C" fn cb_svg_rect_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let global = scope.get_current_context().global(scope);
    let Some(bag) = svg_rect_bag(scope, global, args.this().into()) else {
        let msg = v8::String::new(scope, "Illegal invocation").unwrap();
        let exc = v8::Exception::type_error(scope, msg);
        scope.throw_exception(exc);
        return;
    };
    let val = if let Some(el) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let attr = get_prop(scope, bag, "attr")
            .and_then(|x| x.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let s = el_get_attr(scope, el, &attr).unwrap_or_default();
        rect_parse_attr(&s)[idx]
    } else if let Some(ro) = get_prop(scope, bag, "r")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        get_num(scope, ro, RECT_KEYS[idx]).unwrap_or(0.0)
    } else {
        0.0
    };
    rv.set(v8::Number::new(scope, val).into());
}

unsafe extern "C" fn cb_svg_rect_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let global = scope.get_current_context().global(scope);
    let Some(bag) = svg_rect_bag(scope, global, args.this().into()) else {
        let msg = v8::String::new(scope, "Illegal invocation").unwrap();
        let exc = v8::Exception::type_error(scope, msg);
        scope.throw_exception(exc);
        return;
    };
    let Some(num) = args.get(0).to_number(scope) else {
        return;
    };
    let raw = num.value();
    let f32_val = raw as f32;
    if !raw.is_finite() || !f32_val.is_finite() {
        let msg = v8::String::new(
            scope,
            &format!(
                "Failed to set the '{}' property on 'SVGRect': The provided float value is non-finite.",
                RECT_KEYS[idx]
            ),
        )
        .unwrap();
        let exc = v8::Exception::type_error(scope, msg);
        scope.throw_exception(exc);
        return;
    }
    let nv = f64::from(f32_val);
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|x| !x.is_null_or_undefined())
        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        let attr = get_prop(scope, bag, "attr")
            .and_then(|x| x.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let mut cur = rect_parse_attr(&el_get_attr(scope, el, &attr).unwrap_or_default());
        cur[idx] = nv;
        let ser = format!(
            "{} {} {} {}",
            fmt_num(scope, cur[0]),
            fmt_num(scope, cur[1]),
            fmt_num(scope, cur[2]),
            fmt_num(scope, cur[3])
        );
        el_set_attr(scope, el, &attr, &ser);
    } else {
        let ro = get_prop(scope, bag, "r")
            .filter(|x| !x.is_null_or_undefined())
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
            .unwrap_or_else(|| {
                let d = v8::Object::new(scope);
                for k in RECT_KEYS {
                    set_num(scope, d, k, 0.0);
                }
                set_prop(scope, bag, "r", d.into());
                d
            });
        set_num(scope, ro, RECT_KEYS[idx], nv);
    }
}

unsafe extern "C" fn cb_mk_svg_rect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let st = Local::<v8::Object>::try_from(args.get(0)).ok();
    rv.set(mk_svg_rect(scope, global, st, None, None).into());
}

unsafe extern "C" fn cb_mk_svg_rect_attach(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let el = Local::<v8::Object>::try_from(args.get(0)).ok();
    let attr = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    rv.set(mk_svg_rect(scope, global, None, el, Some(&attr)).into());
}

pub(crate) fn install_svg_geom(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some((_, p)) = svg_proto(scope, global, "SVGRect") {
        for (i, k) in RECT_KEYS.iter().enumerate() {
            let idx = v8::Integer::new(scope, i as i32);
            svg_dacc(
                scope,
                p,
                k,
                cb_svg_rect_get,
                Some(cb_svg_rect_set),
                Some(idx.into()),
            );
        }
        install_hidden_fn(scope, global, "__diting_svgRect", cb_mk_svg_rect, None);
        install_hidden_fn(
            scope,
            global,
            "__diting_svgRectAttach",
            cb_mk_svg_rect_attach,
            None,
        );
    }
    if let Some((_, p)) = svg_proto(scope, global, "SVGPoint") {
        svg_dacc(scope, p, "x", cb_svg_pt_x_get, Some(cb_svg_pt_x_set), None);
        svg_dacc(scope, p, "y", cb_svg_pt_y_get, Some(cb_svg_pt_y_set), None);
        svg_dmth(
            scope,
            p,
            "matrixTransform",
            1,
            cb_svg_pt_matrix_transform,
            None,
        );
        install_hidden_fn(scope, global, "__diting_svgPoint", cb_mk_svg_point, None);
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGMatrix") {
        for (i, k) in MAT_KEYS.iter().enumerate() {
            let idx = v8::Integer::new(scope, i as i32);
            svg_dacc(
                scope,
                p,
                k,
                cb_svg_mat_comp_get,
                Some(cb_svg_mat_comp_set),
                Some(idx.into()),
            );
        }
        install_hidden_fn(scope, global, "__diting_svgMatrix", cb_mk_svg_matrix, None);
        svg_dmth(scope, p, "multiply", 1, cb_svg_mat_multiply, None);
        svg_dmth(scope, p, "translate", 2, cb_svg_mat_translate, None);
        svg_dmth(scope, p, "scale", 1, cb_svg_mat_scale, None);
        svg_dmth(
            scope,
            p,
            "scaleNonUniform",
            2,
            cb_svg_mat_scale_non_uniform,
            None,
        );
        svg_dmth(scope, p, "rotate", 1, cb_svg_mat_rotate, None);
        svg_dmth(
            scope,
            p,
            "rotateFromVector",
            2,
            cb_svg_mat_rotate_from_vector,
            None,
        );
        svg_dmth(scope, p, "flipX", 0, cb_svg_mat_flip_x, None);
        svg_dmth(scope, p, "flipY", 0, cb_svg_mat_flip_y, None);
        svg_dmth(scope, p, "skewX", 1, cb_svg_mat_skew_x, None);
        svg_dmth(scope, p, "skewY", 1, cb_svg_mat_skew_y, None);
        svg_dmth(scope, p, "inverse", 0, cb_svg_mat_inverse, None);
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGTransform") {
        svg_dacc(scope, p, "type", cb_svg_xf_type_get, None, None);
        svg_dacc(scope, p, "matrix", cb_svg_xf_matrix_get, None, None);
        svg_dacc(scope, p, "angle", cb_svg_xf_angle_get, None, None);
        svg_dmth(scope, p, "setMatrix", 1, cb_svg_xf_set_matrix, None);
        svg_dmth(scope, p, "setTranslate", 2, cb_svg_xf_set_translate, None);
        svg_dmth(scope, p, "setScale", 2, cb_svg_xf_set_scale, None);
        svg_dmth(scope, p, "setRotate", 3, cb_svg_xf_set_rotate, None);
        svg_dmth(scope, p, "setSkewX", 1, cb_svg_xf_set_skew_x, None);
        svg_dmth(scope, p, "setSkewY", 1, cb_svg_xf_set_skew_y, None);
        install_hidden_fn(
            scope,
            global,
            "__diting_svgTransform",
            cb_mk_svg_transform,
            None,
        );
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGPreserveAspectRatio") {
        let m0 = v8::Integer::new(scope, 0);
        let m1 = v8::Integer::new(scope, 1);
        let m2 = v8::Integer::new(scope, 2);
        let m3 = v8::Integer::new(scope, 3);
        let m4 = v8::Integer::new(scope, 4);
        svg_dacc(
            scope,
            p,
            "align",
            cb_svg_par_dispatch,
            None,
            Some(m0.into()),
        );
        // Re-define align and meetOrSlice with getter+setter sharing distinct mode ints:
        if let (Some(ga), Some(sa)) = (
            make_native_fn(scope, cb_svg_par_dispatch, "get align", 0, Some(m0.into())),
            make_native_fn(scope, cb_svg_par_dispatch, "set align", 1, Some(m1.into())),
        ) {
            let mut d = PropertyDescriptor::new_from_get_set(ga.into(), sa.into());
            d.set_enumerable(true);
            d.set_configurable(true);
            let k: Local<Name> = v8_str(scope, "align").into();
            let _ = p.define_property(scope, k, &d);
        }
        if let (Some(gm), Some(sm)) = (
            make_native_fn(
                scope,
                cb_svg_par_dispatch,
                "get meetOrSlice",
                0,
                Some(m2.into()),
            ),
            make_native_fn(
                scope,
                cb_svg_par_dispatch,
                "set meetOrSlice",
                1,
                Some(m3.into()),
            ),
        ) {
            let mut d = PropertyDescriptor::new_from_get_set(gm.into(), sm.into());
            d.set_enumerable(true);
            d.set_configurable(true);
            let k: Local<Name> = v8_str(scope, "meetOrSlice").into();
            let _ = p.define_property(scope, k, &d);
        }
        install_hidden_fn(
            scope,
            global,
            "__diting_svgPAR",
            cb_svg_par_dispatch,
            Some(m4.into()),
        );
    }
}

pub(crate) fn install_svg_point_illegal_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some((orig_ctor, proto)) = svg_proto(scope, global, "SVGPoint") else {
        return;
    };
    let orig_obj: Local<v8::Object> = orig_ctor.into();
    let Some(w_fn) = v8::Function::builder_raw(cb_svg_point_illegal_ctor)
        .length(0)
        .build(scope)
    else {
        return;
    };
    let s_name = v8_str(scope, "SVGPoint");
    w_fn.set_name(s_name);
    super::finalize_window::mark_native(scope, global, w_fn);
    let w_obj: Local<v8::Object> = w_fn.into();

    let mut pdesc = PropertyDescriptor::new_from_value_writable(proto.into(), false);
    pdesc.set_enumerable(false);
    pdesc.set_configurable(false);
    let pk: Local<Name> = v8_str(scope, "prototype").into();
    let _ = w_obj.define_property(scope, pk, &pdesc);

    if let Some(p_of_orig) = orig_obj.get_prototype(scope) {
        let _ = w_obj.set_prototype(scope, p_of_orig);
    }
    let mut cdesc = PropertyDescriptor::new_from_value_writable(w_fn.into(), true);
    cdesc.set_enumerable(false);
    cdesc.set_configurable(true);
    let ck: Local<Name> = v8_str(scope, "constructor").into();
    let _ = proto.define_property(scope, ck, &cdesc);

    let gk: Local<Name> = v8_str(scope, "SVGPoint").into();
    let mut gdesc = PropertyDescriptor::new_from_value_writable(w_fn.into(), true);
    gdesc.set_enumerable(false);
    gdesc.set_configurable(true);
    let _ = global.define_property(scope, gk, &gdesc);
}
