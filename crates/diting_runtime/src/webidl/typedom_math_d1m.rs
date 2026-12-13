//! Phase D1m-1: Native CSS Typed-OM arithmetic (`CSSNumericValue` add/sub/mul/
//! div/min/max/equals/to/toSum/type, `CSSNumericValue.parse`,
//! `CSSStyleValue.parse`, `CSSMath*` accessors, `CSSNumericArray`, and
//! `CSSStyleValue.prototype.toString`).
//!
//! Replaces: `typedom_math.js`

use std::collections::HashMap;
use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_fn};
use super::event_hooks_d1j::is_instance_of_ctor;
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_dom_canvas::new_wm;

pub(crate) fn typedom_math_d1m_external_refs() -> [RawCb; 8] {
    [
        cb_css_sv_to_string,
        cb_num_arr_len,
        cb_num_arr_iter,
        cb_num_arr_iter_next,
        cb_num_arr_foreach,
        cb_math_get,
        cb_cnv_method,
        cb_parse_static,
    ]
}

fn unit_family(u: &str) -> Option<&'static str> {
    match u {
        "px" | "in" | "cm" | "mm" | "q" | "pt" | "pc" => Some("length"),
        "deg" | "rad" | "grad" | "turn" => Some("angle"),
        "s" | "ms" => Some("time"),
        "hz" | "khz" => Some("frequency"),
        "dpi" | "dpcm" | "dppx" | "x" => Some("resolution"),
        "percent" => Some("percent"),
        "number" => Some("number"),
        "em" | "rem" | "ex" | "rex" | "cap" | "rcap" | "ch" | "rch" | "ic" | "ric" | "lh"
        | "rlh" | "vw" | "vh" | "vi" | "vb" | "vmin" | "vmax" | "svw" | "svh" | "lvw" | "lvh"
        | "dvw" | "dvh" | "cqw" | "cqh" | "cqi" | "cqb" | "cqmin" | "cqmax" => {
            Some("length-relative")
        }
        _ => None,
    }
}

fn conv_factor(u: &str) -> Option<f64> {
    Some(match u {
        "px" | "deg" | "ms" | "hz" | "dppx" | "x" => 1.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "q" => 96.0 / 101.6,
        "pt" => 96.0 / 72.0,
        "pc" => 96.0 / 6.0,
        "rad" => 180.0 / std::f64::consts::PI,
        "grad" => 0.9,
        "turn" => 360.0,
        "s" | "khz" => 1000.0,
        "dpi" => 1.0 / 96.0,
        "dpcm" => 2.54 / 96.0,
        _ => return None,
    })
}

fn pair_fix(from: &str, to: &str) -> Option<f64> {
    match (from, to) {
        ("px", "cm") => Some(2.5400000000000005 / 96.0),
        ("in", "mm") => Some(25.400000000000006),
        ("cm", "q") => Some(40.00000000000001),
        _ => None,
    }
}

fn throw_syntax_error(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = v8_str(scope, msg);
    let exc = v8::Exception::syntax_error(scope, m);
    scope.throw_exception(exc);
}

fn tom_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(w) =
        get_prop(scope, global, "__ditingTOM").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(w);
    }
    let wm = new_wm(scope, global)?;
    set_prop(scope, global, "__ditingTOM", wm.into());
    Some(wm)
}

fn st_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    x: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let wm = tom_wm(scope, global)?;
    wm_get(scope, wm, x).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn kids_vec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    x: Local<'_, v8::Value>,
) -> Vec<Local<'s, v8::Value>> {
    let mut out = Vec::new();
    let Some(st) = st_of(scope, global, x) else {
        return out;
    };
    let Some(k) = get_prop(scope, st, "kids").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return out;
    };
    for i in 0..k.length() {
        if let Some(v) = k.get_index(scope, i) {
            out.push(v);
        }
    }
    out
}

fn is_uv(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    x: Local<'_, v8::Value>,
) -> bool {
    get_prop(scope, global, "CSSUnitValue")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, x, c))
}

fn new_uv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    v: f64,
    u: &str,
) -> Option<Local<'s, v8::Value>> {
    let ctor = get_prop(scope, global, "CSSUnitValue")
        .and_then(|x| Local::<v8::Function>::try_from(x).ok())?;
    let vv = v8::Number::new(scope, v);
    let uv = v8_str(scope, u);
    ctor.new_instance(scope, &[vv.into(), uv.into()])
        .map(Into::into)
}

fn uv_parts(scope: &mut v8::PinScope<'_, '_>, x: Local<'_, v8::Value>) -> Option<(f64, String)> {
    let o = Local::<v8::Object>::try_from(x).ok()?;
    let u = get_prop(scope, o, "_u").filter(|v| !v.is_undefined())?;
    let v = get_prop(scope, o, "_v")?.number_value(scope)?;
    Some((v, u.to_rust_string_lossy(scope)))
}

fn mint_math<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctor_name: &str,
    kids: &[Local<'s, v8::Value>],
    div: bool,
    src: Option<&str>,
) -> Option<Local<'s, v8::Value>> {
    let oc =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let proto = get_prop(scope, global, ctor_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))?;
    let o = call_method(scope, oc, "create", &[proto])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let ka = v8::Array::new(scope, kids.len() as i32);
    for (i, &k) in kids.iter().enumerate() {
        ka.set_index(scope, i as u32, k);
    }
    let op_name = match ctor_name {
        "CSSMathSum" => "sum",
        "CSSMathProduct" => "product",
        "CSSMathMax" => "max",
        "CSSMathMin" => "min",
        "CSSMathClamp" => "clamp",
        "CSSMathInvert" => "invert",
        "CSSMathNegate" => "negate",
        _ => "",
    };
    let st = v8::Object::new(scope);
    let op_v = v8_str(scope, op_name);
    set_prop(scope, st, "kids", ka.into());
    set_prop(scope, st, "op", op_v.into());
    if div {
        let tv = v8::Boolean::new(scope, true);
        set_prop(scope, st, "div", tv.into());
    }
    if let Some(s) = src {
        let sv = v8_str(scope, s);
        set_prop(scope, st, "src", sv.into());
    }
    if let Some(wm) = tom_wm(scope, global) {
        wm_set(scope, wm, o.into(), st.into());
    }
    Some(o.into())
}

fn coerce_cnv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'s, v8::Value>,
    op: &str,
) -> Option<Local<'s, v8::Value>> {
    let is_cnv = get_prop(scope, global, "CSSNumericValue")
        .and_then(|c| Local::<v8::Object>::try_from(c).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, v, c));
    if is_cnv {
        return Some(v);
    }
    let n = v.number_value(scope)?;
    if !n.is_finite() {
        throw_type_error(
            scope,
            &format!("Failed to execute '{op}' on 'CSSNumericValue': The provided double value is non-finite."),
        );
        return None;
    }
    new_uv(scope, global, n, "number")
}

fn negate_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    x: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if is_uv(scope, global, x) {
        let (v, u) = uv_parts(scope, x)?;
        return new_uv(scope, global, -v, &u);
    }
    mint_math(scope, global, "CSSMathNegate", &[x], false, None)
}

const MAX_MATH_DEPTH: usize = 128;

fn ser_val(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    x: Local<'_, v8::Value>,
    depth: usize,
) -> Option<String> {
    if depth >= MAX_MATH_DEPTH || x.is_null_or_undefined() {
        return None;
    }
    if let Ok(o) = Local::<v8::Object>::try_from(x) {
        if let Some(u_v) = get_prop(scope, o, "_u").filter(|v| !v.is_undefined()) {
            let u = u_v.to_rust_string_lossy(scope);
            let v_str = get_prop(scope, o, "_v")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            return Some(if u == "number" {
                v_str
            } else if u == "percent" {
                format!("{v_str}%")
            } else {
                format!("{v_str}{u}")
            });
        }
    }
    let st = st_of(scope, global, x)?;
    if let Some(src) = get_prop(scope, st, "src").filter(|v| !v.is_undefined()) {
        return Some(src.to_rust_string_lossy(scope));
    }
    let op = get_prop(scope, st, "op")
        .filter(|v| v.boolean_value(scope))?
        .to_rust_string_lossy(scope);
    let kids = kids_vec(scope, global, x);
    let ser_join = |sc: &mut v8::PinScope<'_, '_>, sep: &str| {
        kids.iter()
            .map(|&k| ser_val(sc, global, k, depth + 1).unwrap_or_else(|| "undefined".to_string()))
            .collect::<Vec<_>>()
            .join(sep)
    };
    let div = get_prop(scope, st, "div").is_some_and(|v| v.boolean_value(scope));
    Some(match op.as_str() {
        "sum" => format!("calc({})", ser_join(scope, " + ")),
        "product" => format!("calc({})", ser_join(scope, if div { " / " } else { " * " })),
        "invert" => {
            let k0 = kids
                .first()
                .and_then(|&k| ser_val(scope, global, k, depth + 1))
                .unwrap_or_else(|| "undefined".to_string());
            format!("calc(1 / {k0})")
        }
        "negate" => {
            let k0 = kids
                .first()
                .and_then(|&k| ser_val(scope, global, k, depth + 1))
                .unwrap_or_else(|| "undefined".to_string());
            format!("calc(-{k0})")
        }
        "max" => format!("max({})", ser_join(scope, ", ")),
        "min" => format!("min({})", ser_join(scope, ", ")),
        "clamp" => format!("clamp({})", ser_join(scope, ", ")),
        _ => return None,
    })
}

unsafe extern "C" fn cb_css_sv_to_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if let Some(s) = ser_val(scope, global, this.into(), 0) {
        rv.set(v8_str(scope, &s).into());
        return;
    }
    if let Some(op_ts) = get_prop(scope, global, "Object")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|o| get_prop(scope, o, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| get_prop(scope, p, "toString"))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(r) = op_ts.call(scope, this.into(), &[]) {
            rv.set(r);
        }
    }
}

fn make_num_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kids: &[Local<'s, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let oc =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let proto = get_prop(scope, global, "CSSNumericArray")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))?;
    let o = call_method(scope, oc, "create", &[proto])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let tv = v8::Boolean::new(scope, true);
    let ka = v8::Array::new(scope, kids.len() as i32);
    for (i, &k) in kids.iter().enumerate() {
        ka.set_index(scope, i as u32, k);
        let desc = v8::Object::new(scope);
        set_prop(scope, desc, "value", k);
        set_prop(scope, desc, "writable", tv.into());
        set_prop(scope, desc, "enumerable", tv.into());
        set_prop(scope, desc, "configurable", tv.into());
        let ks = v8_str(scope, &i.to_string());
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[o.into(), ks.into(), desc.into()],
        );
    }
    let st = v8::Object::new(scope);
    set_prop(scope, st, "kids", ka.into());
    if let Some(wm) = tom_wm(scope, global) {
        wm_set(scope, wm, o.into(), st.into());
    }
    Some(o.into())
}

unsafe extern "C" fn cb_num_arr_len(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let n = kids_vec(scope, global, args.this().into()).len() as u32;
    rv.set(v8::Integer::new_from_unsigned(scope, n).into());
}

unsafe extern "C" fn cb_num_arr_iter_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if kind == 3 {
        rv.set(args.this().into());
        return;
    }
    let Some(arr) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let idx = ctx
        .get_index(scope, 2)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let res = v8::Object::new(scope);
    if idx >= arr.length() {
        let u = v8::undefined(scope);
        let tv = v8::Boolean::new(scope, true);
        set_prop(scope, res, "value", u.into());
        set_prop(scope, res, "done", tv.into());
    } else {
        let next_i = v8::Integer::new_from_unsigned(scope, idx + 1);
        ctx.set_index(scope, 2, next_i.into());
        let val = arr
            .get_index(scope, idx)
            .unwrap_or_else(|| v8::undefined(scope).into());
        let out_v: Local<v8::Value> = match kind {
            1 => v8::Integer::new_from_unsigned(scope, idx).into(),
            2 => {
                let p = v8::Array::new(scope, 2);
                let iv = v8::Integer::new_from_unsigned(scope, idx);
                p.set_index(scope, 0, iv.into());
                p.set_index(scope, 1, val);
                p.into()
            }
            _ => val,
        };
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, res, "value", out_v);
        set_prop(scope, res, "done", fl.into());
    }
    rv.set(res.into());
}

unsafe extern "C" fn cb_num_arr_iter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let kids = kids_vec(scope, global, args.this().into());
    let arr = v8::Array::new(scope, kids.len() as i32);
    for (i, k) in kids.into_iter().enumerate() {
        arr.set_index(scope, i as u32, k);
    }
    let ctx = v8::Array::new(scope, 3);
    let kv = v8::Integer::new(scope, kind);
    let z = v8::Integer::new(scope, 0);
    ctx.set_index(scope, 0, kv.into());
    ctx.set_index(scope, 1, arr.into());
    ctx.set_index(scope, 2, z.into());
    let next_f = mk_fn(scope, cb_num_arr_iter_next, "next", 0, ctx.into());
    let sctx = v8::Array::new(scope, 1);
    let k3 = v8::Integer::new(scope, 3);
    sctx.set_index(scope, 0, k3.into());
    let self_f = mk_fn(
        scope,
        cb_num_arr_iter_next,
        "[Symbol.iterator]",
        0,
        sctx.into(),
    );
    let it = v8::Object::new(scope);
    set_prop(scope, it, "next", next_f.into());
    let sym = v8::Symbol::get_iterator(scope);
    let _ = it.set(scope, sym.into(), self_f.into());
    rv.set(it.into());
}

unsafe extern "C" fn cb_num_arr_foreach(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) else {
        return;
    };
    let this_arg = args.get(1);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let kids = kids_vec(scope, global, this.into());
    for (i, k) in kids.into_iter().enumerate() {
        let iv = v8::Integer::new_from_unsigned(scope, i as u32);
        let _ = cb.call(scope, this_arg, &[k, iv.into(), this.into()]);
    }
}

unsafe extern "C" fn cb_math_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    match kind {
        // 0: values
        0 => {
            let kids = kids_vec(scope, global, this.into());
            if let Some(a) = make_num_array(scope, global, &kids) {
                rv.set(a);
            }
        }
        // 1: value / lower (kids[0])
        1 => {
            let kids = kids_vec(scope, global, this.into());
            if let Some(&v) = kids.first() {
                rv.set(v);
            }
        }
        // 2: clamp value (kids[1])
        2 => {
            let kids = kids_vec(scope, global, this.into());
            if let Some(&v) = kids.get(1) {
                rv.set(v);
            }
        }
        // 3: clamp upper (kids[2])
        3 => {
            let kids = kids_vec(scope, global, this.into());
            if let Some(&v) = kids.get(2) {
                rv.set(v);
            }
        }
        // 4: operator
        4 => {
            if let Some(st) = st_of(scope, global, this.into()) {
                if let Some(op) = get_prop(scope, st, "op") {
                    rv.set(op);
                }
            }
        }
        _ => {}
    }
}

fn plus_vals<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cur: Local<'s, v8::Value>,
    a: Local<'s, v8::Value>,
    op: &str,
) -> Option<Local<'s, v8::Value>> {
    let cur_uv = is_uv(scope, global, cur);
    let a_uv = is_uv(scope, global, a);
    if cur_uv && a_uv {
        let (cv, cu) = uv_parts(scope, cur)?;
        let (av, au) = uv_parts(scope, a)?;
        if cu == au {
            return new_uv(scope, global, cv + av, &cu);
        }
        if cu == "number" || au == "number" {
            throw_type_error(
                scope,
                &format!("Failed to execute '{op}' on 'CSSNumericValue': Incompatible types"),
            );
            return None;
        }
        return mint_math(scope, global, "CSSMathSum", &[cur, a], false, None);
    }
    let cur_sum = st_of(scope, global, cur)
        .and_then(|s| get_prop(scope, s, "op"))
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "sum");
    let a_sum = st_of(scope, global, a)
        .and_then(|s| get_prop(scope, s, "op"))
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "sum");
    if cur_sum && a_uv {
        let (_, au) = uv_parts(scope, a)?;
        if au == "number" {
            throw_type_error(
                scope,
                &format!("Failed to execute '{op}' on 'CSSNumericValue': Incompatible types"),
            );
            return None;
        }
        let mut kids = kids_vec(scope, global, cur);
        kids.push(a);
        return mint_math(scope, global, "CSSMathSum", &kids, false, None);
    }
    if cur_sum && a_sum {
        let mut kids = kids_vec(scope, global, cur);
        kids.extend(kids_vec(scope, global, a));
        return mint_math(scope, global, "CSSMathSum", &kids, false, None);
    }
    if cur_uv && a_sum {
        let (_, cu) = uv_parts(scope, cur)?;
        if cu == "number" {
            throw_type_error(
                scope,
                &format!("Failed to execute '{op}' on 'CSSNumericValue': Incompatible types"),
            );
            return None;
        }
        let mut kids = vec![cur];
        kids.extend(kids_vec(scope, global, a));
        return mint_math(scope, global, "CSSMathSum", &kids, false, None);
    }
    throw_type_error(
        scope,
        &format!("Failed to execute '{op}' on 'CSSNumericValue': Incompatible types"),
    );
    None
}

fn eq_vals(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    a: Local<'_, v8::Value>,
    b: Local<'_, v8::Value>,
    depth: usize,
) -> bool {
    if depth >= MAX_MATH_DEPTH {
        return false;
    }
    if is_uv(scope, global, a) && is_uv(scope, global, b) {
        if let (Some((av, au)), Some((bv, bu))) = (uv_parts(scope, a), uv_parts(scope, b)) {
            return au == bu && av == bv;
        }
        return false;
    }
    let a_op = st_of(scope, global, a)
        .and_then(|s| get_prop(scope, s, "op"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    let b_op = st_of(scope, global, b)
        .and_then(|s| get_prop(scope, s, "op"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    if let (Some(ao), Some(bo)) = (a_op, b_op) {
        if ao != bo {
            return false;
        }
        let ka = kids_vec(scope, global, a);
        let kb = kids_vec(scope, global, b);
        return ka.len() == kb.len()
            && ka
                .iter()
                .zip(kb.iter())
                .all(|(&x, &y)| eq_vals(scope, global, x, y, depth + 1));
    }
    false
}

fn cnv_to_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Value>,
    unit_raw: &str,
) -> Option<Local<'s, v8::Value>> {
    let u = unit_raw.to_ascii_lowercase();
    let Some(fam) = unit_family(&u) else {
        throw_syntax_error(
            scope,
            "Failed to execute 'to' on 'CSSNumericValue': Invalid unit for conversion",
        );
        return None;
    };
    if fam == "length-relative" || !is_uv(scope, global, this) {
        throw_type_error(
            scope,
            &format!("Failed to execute 'to' on 'CSSNumericValue': Cannot convert to {u}"),
        );
        return None;
    }
    let (tv, tu) = uv_parts(scope, this)?;
    let from = if tu == "%" { "percent" } else { tu.as_str() };
    if fam == "number" || fam == "percent" {
        if unit_family(from) == Some(fam) && from == u {
            return new_uv(scope, global, tv, &u);
        }
        throw_type_error(
            scope,
            &format!("Failed to execute 'to' on 'CSSNumericValue': Cannot convert to {u}"),
        );
        return None;
    }
    if unit_family(from) != Some(fam) {
        throw_type_error(
            scope,
            &format!("Failed to execute 'to' on 'CSSNumericValue': Cannot convert to {u}"),
        );
        return None;
    }
    let val = if let Some(pf) = pair_fix(from, &u) {
        tv * pf
    } else {
        tv * (conv_factor(from)? / conv_factor(&u)?)
    };
    new_uv(scope, global, val, &u)
}

fn collect_type_map(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    out: &mut HashMap<&'static str, i32>,
    depth: usize,
) {
    if depth >= MAX_MATH_DEPTH {
        return;
    }
    if is_uv(scope, global, val) {
        if let Some((_, tu)) = uv_parts(scope, val) {
            let from = if tu == "%" { "percent" } else { tu.as_str() };
            if let Some(fam) = unit_family(from) {
                if fam != "number" {
                    *out.entry(fam).or_insert(0) += 1;
                }
            }
        }
    } else {
        for k in kids_vec(scope, global, val) {
            collect_type_map(scope, global, k, out, depth + 1);
        }
    }
}

unsafe extern "C" fn cb_cnv_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this: Local<v8::Value> = args.this().into();
    match kind {
        // 0: add, 1: sub
        0 | 1 => {
            let op = if kind == 0 { "add" } else { "sub" };
            let mut cur = this;
            for i in 0..args.length() {
                let Some(mut a) = coerce_cnv(scope, global, args.get(i), op) else {
                    return;
                };
                if kind == 1 {
                    let Some(neg) = negate_val(scope, global, a) else {
                        return;
                    };
                    a = neg;
                }
                let Some(next) = plus_vals(scope, global, cur, a, op) else {
                    return;
                };
                cur = next;
            }
            rv.set(cur);
        }
        // 2: mul, 3: div
        2 | 3 => {
            let is_div = kind == 3;
            let op = if is_div { "div" } else { "mul" };
            let mut cur = this;
            for i in 0..args.length() {
                let Some(a) = coerce_cnv(scope, global, args.get(i), op) else {
                    return;
                };
                if is_uv(scope, global, cur) && is_uv(scope, global, a) {
                    if let (Some((cv, cu)), Some((av, au))) =
                        (uv_parts(scope, cur), uv_parts(scope, a))
                    {
                        if au == "number" {
                            let v = if is_div { cv / av } else { cv * av };
                            if let Some(n) = new_uv(scope, global, v, &cu) {
                                cur = n;
                                continue;
                            }
                        } else if cu == "number" {
                            let v = if is_div { cv / av } else { cv * av };
                            if let Some(n) = new_uv(scope, global, v, &au) {
                                cur = n;
                                continue;
                            }
                        }
                    }
                }
                let cur_st = st_of(scope, global, cur);
                let cur_prod = cur_st
                    .and_then(|s| get_prop(scope, s, "op"))
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == "product");
                let cur_div = cur_st
                    .and_then(|s| get_prop(scope, s, "div"))
                    .is_some_and(|v| v.boolean_value(scope));
                let next = if cur_prod && cur_div == is_div {
                    let mut kids = kids_vec(scope, global, cur);
                    kids.push(a);
                    mint_math(scope, global, "CSSMathProduct", &kids, is_div, None)
                } else {
                    mint_math(scope, global, "CSSMathProduct", &[cur, a], is_div, None)
                };
                if let Some(n) = next {
                    cur = n;
                }
            }
            rv.set(cur);
        }
        // 4: min, 5: max
        4 | 5 => {
            let is_max = kind == 5;
            let op = if is_max { "max" } else { "min" };
            let ctor_name = if is_max { "CSSMathMax" } else { "CSSMathMin" };
            let mut items = vec![this];
            for i in 0..args.length() {
                let Some(a) = coerce_cnv(scope, global, args.get(i), op) else {
                    return;
                };
                items.push(a);
            }
            let units: Vec<Option<String>> = items
                .iter()
                .map(|&x| {
                    if is_uv(scope, global, x) {
                        uv_parts(scope, x).map(|(_, u)| u)
                    } else {
                        None
                    }
                })
                .collect();
            if let Some(Some(ref u0)) = units.first() {
                if units.iter().all(|u| u.as_deref() == Some(u0.as_str())) {
                    let mut best = uv_parts(scope, items[0]).map(|(v, _)| v).unwrap_or(0.0);
                    for &it in &items[1..] {
                        let v = uv_parts(scope, it).map(|(v, _)| v).unwrap_or(0.0);
                        if v.is_nan() || best.is_nan() {
                            best = f64::NAN;
                        } else if (is_max && v > best) || (!is_max && v < best) {
                            best = v;
                        }
                    }
                    if let Some(n) = new_uv(scope, global, best, u0) {
                        rv.set(n);
                    }
                    return;
                }
            }
            if units.iter().any(|u| u.as_deref() == Some("number")) {
                throw_type_error(
                    scope,
                    &format!("Failed to execute '{op}' on 'CSSNumericValue': Incompatible types"),
                );
                return;
            }
            if let Some(m) = mint_math(scope, global, ctor_name, &items, false, None) {
                rv.set(m);
            }
        }
        // 6: equals
        6 => {
            if args.length() == 0 {
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            }
            let mut cur = this;
            for i in 0..args.length() {
                let Some(a) = coerce_cnv(scope, global, args.get(i), "equals") else {
                    return;
                };
                if !eq_vals(scope, global, cur, a, 0) {
                    rv.set(v8::Boolean::new(scope, false).into());
                    return;
                }
                cur = a;
            }
            rv.set(v8::Boolean::new(scope, true).into());
        }
        // 7: to(unit)
        7 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'to' on 'CSSNumericValue': 1 argument required, but only 0 present.",
                );
                return;
            }
            let u = args.get(0).to_rust_string_lossy(scope);
            if let Some(res) = cnv_to_impl(scope, global, this, &u) {
                rv.set(res);
            }
        }
        // 8: toSum(...units)
        8 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'toSum' on 'CSSNumericValue': 1 argument required, but only 0 present.",
                );
                return;
            }
            let mut units = Vec::with_capacity(args.length() as usize);
            for i in 0..args.length() {
                let u = args.get(i).to_rust_string_lossy(scope).to_ascii_lowercase();
                if unit_family(&u).is_none() {
                    throw_syntax_error(
                        scope,
                        "Failed to execute 'toSum' on 'CSSNumericValue': Invalid unit for conversion",
                    );
                    return;
                }
                units.push(u);
            }
            let Some(first) = cnv_to_impl(scope, global, this, &units[0]) else {
                return;
            };
            let mut kids = vec![first];
            for u in &units[1..] {
                if let Some(z) = new_uv(scope, global, 0.0, u) {
                    kids.push(z);
                }
            }
            if let Some(m) = mint_math(scope, global, "CSSMathSum", &kids, false, None) {
                rv.set(m);
            }
        }
        // 9: type()
        9 => {
            let mut map = HashMap::new();
            collect_type_map(scope, global, this, &mut map, 0);
            let o = v8::Object::new(scope);
            for (k, v) in map {
                let iv = v8::Integer::new(scope, v);
                set_prop(scope, o, k, iv.into());
            }
            rv.set(o.into());
        }
        _ => {}
    }
}

fn parse_term_rust(s: &str) -> Option<(f64, String)> {
    let t = s.trim();
    let b = t.as_bytes();
    let n = b.len();
    let mut i = 0;
    if i < n && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut digits = false;
    while i < n && b[i].is_ascii_digit() {
        digits = true;
        i += 1;
    }
    if i < n && b[i] == b'.' {
        i += 1;
        while i < n && b[i].is_ascii_digit() {
            digits = true;
            i += 1;
        }
    }
    if !digits {
        return None;
    }
    let save = i;
    if i < n && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < n && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let es = i;
        while i < n && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == es {
            i = save;
        }
    }
    let val = t[..i].parse::<f64>().ok()?;
    let unit_raw = &t[i..];
    if !unit_raw
        .bytes()
        .all(|c| c.is_ascii_alphabetic() || c == b'%')
    {
        return None;
    }
    let u = if unit_raw.is_empty() {
        "number".to_string()
    } else if unit_raw == "%" {
        "percent".to_string()
    } else {
        unit_raw.to_ascii_lowercase()
    };
    unit_family(&u)?;
    Some((val, u))
}

fn parse_calc_term_rust(tok: &str) -> Option<(f64, String)> {
    if let Some((lhs, rhs)) = tok.split_once('*') {
        if let (Some((lv, lu)), Some((rv, ru))) = (parse_term_rust(lhs), parse_term_rust(rhs)) {
            if lu == "number" {
                return Some((lv * rv, ru));
            }
        }
    }
    parse_term_rust(tok)
}

fn parse_calc_rust<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    src: &str,
    inner: &str,
) -> Option<Local<'s, v8::Value>> {
    let mut segs: Vec<String> = Vec::new();
    let mut cur = String::new();
    for tok in inner.split_whitespace() {
        if tok == "+" || tok == "-" {
            if !cur.is_empty() {
                segs.push(std::mem::take(&mut cur));
            }
            segs.push(tok.to_string());
        } else if tok == "*" {
            cur.push_str(" *");
        } else {
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(tok);
        }
    }
    if !cur.is_empty() {
        segs.push(cur);
    }
    if segs.is_empty() {
        return None;
    }
    let mut terms: Vec<(f64, String)> = Vec::new();
    let mut sign = 1.0;
    for s in &segs {
        if s == "+" {
            sign = 1.0;
            continue;
        }
        if s == "-" {
            sign = -1.0;
            continue;
        }
        let (v, u) = parse_calc_term_rust(s)?;
        terms.push((if sign < 0.0 { -v } else { v }, u));
        sign = 1.0;
    }
    if terms.is_empty() {
        return None;
    }
    let u0 = terms[0].1.clone();
    if terms.iter().all(|(_, u)| u == &u0) {
        let total: f64 = terms.iter().map(|(v, _)| *v).sum();
        let uv = new_uv(scope, global, total, &u0)?;
        return mint_math(scope, global, "CSSMathSum", &[uv], false, None);
    }
    let mut kids = Vec::with_capacity(terms.len());
    for (v, u) in terms {
        kids.push(new_uv(scope, global, v, &u)?);
    }
    mint_math(scope, global, "CSSMathSum", &kids, false, Some(src))
}

unsafe extern "C" fn cb_parse_static(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let is_style_value = args.data().int32_value(scope).unwrap_or(0) == 1;
    let global = scope.get_current_context().global(scope);
    if is_style_value {
        if args.length() < 2 {
            throw_type_error(
                scope,
                &format!(
                    "Failed to execute 'parse' on 'CSSStyleValue': 2 arguments required, but only {} present.",
                    args.length()
                ),
            );
            return;
        }
        let s = args.get(1).to_rust_string_lossy(scope);
        let st = s.trim();
        let low = st.to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "initial" | "inherit" | "unset" | "revert" | "revert-layer"
        ) {
            if let Some(kw_c) = get_prop(scope, global, "CSSKeywordValue")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let sv = v8_str(scope, st);
                if let Some(o) = kw_c.new_instance(scope, &[sv.into()]) {
                    rv.set(o.into());
                }
            }
            return;
        }
        if let Some((v, u)) = parse_term_rust(st) {
            if let Some(uv) = new_uv(scope, global, v, &u) {
                rv.set(uv);
            }
            return;
        }
        if let (Some(oc), Some(p)) = (
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            get_prop(scope, global, "CSSStyleValue")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype")),
        ) {
            if let Some(o) = call_method(scope, oc, "create", &[p])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let rec = v8::Object::new(scope);
                let sv = v8_str(scope, st);
                set_prop(scope, rec, "src", sv.into());
                if let Some(wm) = tom_wm(scope, global) {
                    wm_set(scope, wm, o.into(), rec.into());
                }
                rv.set(o.into());
            }
        }
        return;
    }

    // CSSNumericValue.parse(text)
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'parse' on 'CSSNumericValue': 1 argument required, but only 0 present.",
        );
        return;
    }
    let s = args.get(0).to_rust_string_lossy(scope);
    let st = s.trim();
    if st.is_empty() {
        throw_syntax_error(
            scope,
            "Failed to execute 'parse' on 'CSSNumericValue': Invalid math expression",
        );
        return;
    }
    if let Some((v, u)) = parse_term_rust(st) {
        if let Some(uv) = new_uv(scope, global, v, &u) {
            rv.set(uv);
            return;
        }
    }
    if st.len() >= 6
        && st.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("calc("))
        && st.ends_with(')')
    {
        let inner = st[5..st.len() - 1].trim();
        if let Some(v) = parse_calc_rust(scope, global, st, inner) {
            rv.set(v);
            return;
        }
    }
    if let Some(open) = st.find('(') {
        if st.ends_with(')') {
            let fn_name = st[..open].to_ascii_lowercase();
            let ctor_name = match fn_name.as_str() {
                "min" => Some("CSSMathMin"),
                "max" => Some("CSSMathMax"),
                "clamp" => Some("CSSMathClamp"),
                _ => None,
            };
            if let Some(cn) = ctor_name {
                let inner = &st[open + 1..st.len() - 1];
                let parsed: Option<Vec<(f64, String)>> =
                    inner.split(',').map(parse_term_rust).collect();
                if let Some(terms) = parsed {
                    if fn_name != "clamp" || terms.len() == 3 {
                        let mut kids = Vec::with_capacity(terms.len());
                        for (v, u) in terms {
                            if let Some(uv) = new_uv(scope, global, v, &u) {
                                kids.push(uv);
                            }
                        }
                        if let Some(m) = mint_math(scope, global, cn, &kids, false, Some(st)) {
                            rv.set(m);
                            return;
                        }
                    }
                }
            }
        }
    }
    throw_syntax_error(
        scope,
        "Failed to execute 'parse' on 'CSSNumericValue': Invalid math expression",
    );
}

pub fn install_typedom_math(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let (Some(cnv), Some(_uv), Some(csssv), Some(oc)) = (
        get_prop(scope, global, "CSSNumericValue")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "CSSUnitValue").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "CSSStyleValue")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let _ = tom_wm(scope, global);

    // CSSStyleValue.prototype.toString
    if let Some(svp) =
        get_prop(scope, csssv, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let ts = make_native_fn(scope, cb_css_sv_to_string, "toString", 0, None).unwrap();
        set_prop(scope, svp, "toString", ts.into());
    }

    // CSSNumericArray.prototype
    if let Some(np) = get_prop(scope, global, "CSSNumericArray")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_acc_data(scope, np, "length", cb_num_arr_len, None, None);
        let tv = v8::Boolean::new(scope, true);
        let mut values_fn = None;
        for (name, k) in [("values", 0), ("keys", 1), ("entries", 2)] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, k).into();
            let f = mk_fn(scope, cb_num_arr_iter, name, 0, dv);
            let desc = v8::Object::new(scope);
            set_prop(scope, desc, "value", f.into());
            set_prop(scope, desc, "writable", tv.into());
            set_prop(scope, desc, "enumerable", tv.into());
            set_prop(scope, desc, "configurable", tv.into());
            let ks = v8_str(scope, name);
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[np.into(), ks.into(), desc.into()],
            );
            if k == 0 {
                values_fn = Some(f);
            }
        }
        let fe = make_native_fn(scope, cb_num_arr_foreach, "forEach", 1, None).unwrap();
        let desc = v8::Object::new(scope);
        set_prop(scope, desc, "value", fe.into());
        set_prop(scope, desc, "writable", tv.into());
        set_prop(scope, desc, "enumerable", tv.into());
        set_prop(scope, desc, "configurable", tv.into());
        let kfe = v8_str(scope, "forEach");
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[np.into(), kfe.into(), desc.into()],
        );
        if let Some(vf) = values_fn {
            let sym = v8::Symbol::get_iterator(scope);
            let sdesc = v8::Object::new(scope);
            set_prop(scope, sdesc, "value", vf.into());
            set_prop(scope, sdesc, "writable", tv.into());
            set_prop(scope, sdesc, "configurable", tv.into());
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[np.into(), sym.into(), sdesc.into()],
            );
        }
    }

    // CSSMath* instance getters
    let d0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let d1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    let d2: Local<v8::Value> = v8::Integer::new(scope, 2).into();
    let d3: Local<v8::Value> = v8::Integer::new(scope, 3).into();
    let d4: Local<v8::Value> = v8::Integer::new(scope, 4).into();
    for cname in ["CSSMathSum", "CSSMathMax", "CSSMathMin", "CSSMathProduct"] {
        if let Some(p) = get_prop(scope, global, cname)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            def_acc_data(scope, p, "values", cb_math_get, None, Some(d0));
        }
    }
    for cname in ["CSSMathInvert", "CSSMathNegate"] {
        if let Some(p) = get_prop(scope, global, cname)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            def_acc_data(scope, p, "value", cb_math_get, None, Some(d1));
        }
    }
    if let Some(cp) = get_prop(scope, global, "CSSMathClamp")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_acc_data(scope, cp, "lower", cb_math_get, None, Some(d1));
        def_acc_data(scope, cp, "value", cb_math_get, None, Some(d2));
        def_acc_data(scope, cp, "upper", cb_math_get, None, Some(d3));
    }
    if let Some(mp) = get_prop(scope, global, "CSSMathValue")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_acc_data(scope, mp, "operator", cb_math_get, None, Some(d4));
    }

    // CSSNumericValue.prototype arithmetic & conversion methods
    if let Some(p) =
        get_prop(scope, cnv, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for (name, len, k) in [
            ("add", 0, 0),
            ("sub", 0, 1),
            ("mul", 0, 2),
            ("div", 0, 3),
            ("min", 0, 4),
            ("max", 0, 5),
            ("equals", 0, 6),
            ("to", 1, 7),
            ("toSum", 0, 8),
            ("type", 0, 9),
        ] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, k).into();
            let f = mk_fn(scope, cb_cnv_method, name, len, dv);
            set_prop(scope, p, name, f.into());
        }
    }

    // Static parse methods
    let p_cnv = mk_fn(scope, cb_parse_static, "parse", 1, d0);
    let p_sv = mk_fn(scope, cb_parse_static, "parse", 2, d1);
    set_prop(scope, cnv, "parse", p_cnv.into());
    set_prop(scope, csssv, "parse", p_sv.into());
}
