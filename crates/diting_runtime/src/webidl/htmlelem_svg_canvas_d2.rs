//! Phase D2a: Native `SVGElement` inheritance skeleton, `__diting_domNative`,
//! initial SVG element prototypes (`getBBox`/`getTotalLength`/`getPointAtLength`/
//! `SVGAElement.relList`/`SVGStyleElement`/`viewBox`), and `HTMLCanvasElement`
//! prototype methods & `width`/`height` buffer-resizing reflectors.
//!
//! Replaces lines 792–1015, 1148–1151 of `htmlelem.js`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::finalize_window::{alloc_patch_slot, read_patch_slot, RawCb};
use super::htmlelem_core_d2::{
    build_elem_sub_ctor, cb_elem_sheet_get, def_own_hidden, mint_and_bind, new_target_name,
    reflect_construct_val,
};
use super::svg_values_d1q::{
    el_get_attr, el_has_attr, el_rm_attr, el_set_attr, set_num, svg_dacc, svg_dmth, svg_proto,
    svg_throw_dom, svg_throw_type,
};

pub(crate) fn htmlelem_svg_canvas_external_refs() -> [RawCb; 31] {
    [
        cb_svg_element_ctor,
        cb_svg_pass_ctor,
        cb_svg_point_init_ctor,
        cb_svg_gfx_bbox,
        cb_svg_gfx_null,
        cb_svg_geom_total_len,
        cb_svg_geom_pt_at_len,
        cb_svg_str_refl_get,
        cb_svg_str_refl_set,
        cb_svg_a_rellist_get,
        cb_svg_style_dis_get,
        cb_svg_style_dis_set,
        cb_svg_viewbox_get,
        cb_canvas_get_ctx,
        cb_canvas_to_data_url,
        cb_canvas_to_blob,
        cb_canvas_dim_get,
        cb_canvas_dim_set,
        cb_svg_tc_zero,
        cb_svg_unused_a,
        cb_svg_unused_b,
        cb_dialog_open_get,
        cb_dialog_open_set,
        cb_dialog_ret_get,
        cb_dialog_ret_set,
        cb_dialog_closedby_get,
        cb_dialog_closedby_set,
        cb_dialog_show,
        cb_dialog_show_modal,
        cb_dialog_close_mth,
        cb_dialog_timer_fire,
    ]
}

unsafe extern "C" fn cb_svg_unused_a(_: *const FunctionCallbackInfo) {}
unsafe extern "C" fn cb_svg_unused_b(_: *const FunctionCallbackInfo) {}

unsafe extern "C" fn cb_svg_element_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'SVGElement': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mint = get_prop(scope, global, "__diting_ctorMint");
    if args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number()
    {
        let this = args.this();
        def_own_hidden(scope, this, "_nid", args.get(1));
        return;
    }
    let nm = new_target_name(scope, args.new_target(), "SVGElement");
    svg_throw_type(
        scope,
        &format!("Failed to construct '{nm}': Illegal constructor"),
    );
}

unsafe extern "C" fn cb_svg_pass_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mint = get_prop(scope, global, "__diting_ctorMint");
    if args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number()
    {
        let this = args.this();
        def_own_hidden(scope, this, "_nid", args.get(1));
        return;
    }
    let Some(base_ctor) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    if let Some(inst) = reflect_construct_val(scope, global, base_ctor, &argv, args.new_target()) {
        rv.set(inst);
    }
}

fn mint_svg_sub<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    base_ctor: Local<'_, v8::Function>,
) -> Option<(Local<'s, v8::Function>, Local<'s, v8::Object>)> {
    let slot = alloc_patch_slot(scope, global, base_ctor.into());
    let (c, p) = build_elem_sub_ctor(scope, global, name, base_ctor, cb_svg_pass_ctor, Some(slot))?;
    set_prop(scope, global, name, c.into());
    Some((c, p))
}

unsafe extern "C" fn cb_svg_point_init_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let x = if args.get(0).is_undefined() {
        0.0
    } else {
        args.get(0)
            .number_value(scope)
            .filter(|v| !v.is_nan() && *v != 0.0)
            .unwrap_or(0.0)
    };
    let y = if args.get(1).is_undefined() {
        0.0
    } else {
        args.get(1)
            .number_value(scope)
            .filter(|v| !v.is_nan() && *v != 0.0)
            .unwrap_or(0.0)
    };
    let ps = v8::Object::new(scope);
    set_num(scope, ps, "x", x);
    set_num(scope, ps, "y", y);
    set_prop(scope, args.this(), "_ps", ps.into());
}

unsafe extern "C" fn cb_svg_gfx_bbox(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let o = v8::Object::new(scope);
    for k in ["x", "y", "width", "height"] {
        set_num(scope, o, k, 0.0);
    }
    rv.set(o.into());
}

unsafe extern "C" fn cb_svg_gfx_null(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    ReturnValue::<v8::Value>::from_function_callback_info(info).set_null();
}

unsafe extern "C" fn cb_svg_tc_zero(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Integer::new(scope, 0).into());
}

unsafe extern "C" fn cb_svg_geom_total_len(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let nid = get_prop(scope, args.this(), "_nid")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    if let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let nv = v8::Integer::new(scope, nid);
        if let Some(res) = call_method(scope, ops, "op_svg_path_len", &[nv.into()]) {
            rv.set(res);
        }
    }
}

unsafe extern "C" fn cb_svg_geom_pt_at_len(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    const PRE: &str = "Failed to execute 'getPointAtLength' on 'SVGGeometryElement'";
    if args.length() < 1 {
        svg_throw_type(
            scope,
            &format!("{PRE}: 1 argument required, but only 0 present."),
        );
        return;
    }
    let Some(len_f32) = super::convert::float(scope, args.get(0), PRE) else {
        return;
    };
    let len = f64::from(len_f32);
    let nid = get_prop(scope, args.this(), "_nid")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let mut px = 0.0;
    let mut py = 0.0;
    if let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let nv = v8::Integer::new(scope, nid);
        let lv = v8::Number::new(scope, len);
        if let Some(r_str) = call_method(scope, ops, "op_svg_path_point", &[nv.into(), lv.into()])
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
        {
            if let Some((xs, ys)) = r_str.split_once('\0') {
                px = xs.parse::<f64>().unwrap_or(0.0);
                py = ys.parse::<f64>().unwrap_or(0.0);
            }
        }
    }
    let st = v8::Object::new(scope);
    set_num(scope, st, "x", px);
    set_num(scope, st, "y", py);
    if let Some(pt) = call_global(scope, global, "__diting_svgPoint", &[st.into()]) {
        rv.set(pt);
    }
}

unsafe extern "C" fn cb_svg_str_refl_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let attr = read_patch_slot(scope, args.data())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let val = el_get_attr(scope, args.this(), &attr).unwrap_or_default();
    rv.set(v8_str(scope, &val).into());
}

unsafe extern "C" fn cb_svg_str_refl_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ak) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let _ = call_method(scope, args.this(), "setAttribute", &[ak, args.get(0)]);
}

pub(super) unsafe extern "C" fn cb_svg_a_rellist_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if let Some(rl) = get_prop(scope, this, "_relList")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        rv.set(rl);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(dtl) = get_prop(scope, global, "DOMTokenList")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let rk = v8_str(scope, "rel");
        if let Some(inst) = dtl.new_instance(scope, &[this.into(), rk.into()]) {
            def_own_hidden(scope, this, "_relList", inst.into());
            rv.set(inst.into());
        }
    }
}

unsafe extern "C" fn cb_svg_style_dis_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set_bool(el_has_attr(scope, args.this(), "disabled"));
}

unsafe extern "C" fn cb_svg_style_dis_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if args.get(0).boolean_value(scope) {
        el_set_attr(scope, args.this(), "disabled", "");
    } else {
        el_rm_attr(scope, args.this(), "disabled");
    }
}

unsafe extern "C" fn cb_svg_viewbox_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let raw = el_get_attr(scope, args.this(), "viewBox").unwrap_or_default();
    let parts_v: Vec<&str> = raw
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .collect();
    let mut v = [0.0; 4];
    if parts_v.len() == 4 {
        let mut parsed = [0.0; 4];
        let mut ok = true;
        for (i, p) in parts_v.iter().enumerate() {
            match p.parse::<f64>() {
                Ok(n) if !n.is_nan() => parsed[i] = n,
                _ => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            v = parsed;
        }
    }
    let rect = v8::Object::new(scope);
    set_num(scope, rect, "x", v[0]);
    set_num(scope, rect, "y", v[1]);
    set_num(scope, rect, "width", v[2]);
    set_num(scope, rect, "height", v[3]);
    let out = v8::Object::new(scope);
    set_prop(scope, out, "baseVal", rect.into());
    set_prop(scope, out, "animVal", rect.into());
    rv.set(out.into());
}

// ---------- HTMLCanvasElement methods & width/height ------------------------

unsafe extern "C" fn cb_canvas_get_ctx(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(f) = get_prop(scope, global, "__diting_canvasGetContext")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    if let Some(res) = f.call(scope, args.this().into(), &argv) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_canvas_to_data_url(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(f) = get_prop(scope, global, "__diting_canvasToDataURL")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let Some(res) = f.call(scope, args.this().into(), &[args.get(0), args.get(1)]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_canvas_to_blob(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(f) = get_prop(scope, global, "__diting_canvasToBlob")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let Some(res) = f.call(
        scope,
        args.this().into(),
        &[args.get(0), args.get(1), args.get(2)],
    ) {
        rv.set(res);
    }
}

fn parse_js_int10(s: &str) -> Option<i64> {
    let t = s.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let (sign, rest) = if let Some(p) = t.strip_prefix('-') {
        (-1i64, p)
    } else if let Some(p) = t.strip_prefix('+') {
        (1i64, p)
    } else {
        (1i64, t)
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<i64>().ok().map(|v| v * sign)
}

unsafe extern "C" fn cb_canvas_dim_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let is_w = args.data().int32_value(scope).unwrap_or(0) == 0;
    let dim = if is_w { "width" } else { "height" };
    let fallback = if is_w { 300 } else { 150 };
    let val = el_get_attr(scope, args.this(), dim)
        .and_then(|s| parse_js_int10(&s))
        .filter(|&v| (0..=i32::MAX as i64).contains(&v))
        .map(|v| v as i32)
        .unwrap_or(fallback);
    rv.set(v8::Integer::new(scope, val).into());
}

unsafe extern "C" fn cb_canvas_dim_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let is_w = args.data().int32_value(scope).unwrap_or(0) == 0;
    let dim = if is_w { "width" } else { "height" };
    let Some(raw) = args.get(0).number_value(scope) else {
        return;
    };
    let fallback = if is_w { 300 } else { 150 };
    let u = super::reflect::to_uint32(raw);
    let vi = if u > i32::MAX as u32 {
        fallback
    } else {
        u as i32
    };
    let this = args.this();
    el_set_attr(scope, this, dim, &vi.to_string());
    if let Some(ctx) =
        get_prop(scope, this, "_ctx").and_then(|x| Local::<v8::Object>::try_from(x).ok())
    {
        if get_prop(scope, ctx, "_resize").is_some_and(|x| x.is_function()) {
            let clamped = vi.min(32767);
            let w_v = if is_w {
                v8::Integer::new(scope, clamped).into()
            } else {
                let cur_w = get_prop(scope, this, "width")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(300)
                    .min(32767);
                v8::Integer::new(scope, cur_w).into()
            };
            let h_v = if !is_w {
                v8::Integer::new(scope, clamped).into()
            } else {
                let cur_h = get_prop(scope, this, "height")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(150)
                    .min(32767);
                v8::Integer::new(scope, cur_h).into()
            };
            let _ = call_method(scope, ctx, "_resize", &[w_v, h_v]);
        }
    }
}

// ---------- Installer -------------------------------------------------------

pub(crate) fn install_svg_and_canvas(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some((elem_ctor, _)) = svg_proto(scope, global, "Element") else {
        return;
    };
    let Some((svg_el_ctor, _)) = build_elem_sub_ctor(
        scope,
        global,
        "SVGElement",
        elem_ctor,
        cb_svg_element_ctor,
        None,
    ) else {
        return;
    };
    set_prop(scope, global, "SVGElement", svg_el_ctor.into());

    // __diting_domNative
    {
        let dn = v8::Object::new(scope);
        for k in ["HTMLElement", "HTMLFormElement", "SVGElement"] {
            if let Some(c) = get_prop(scope, global, k) {
                set_prop(scope, dn, k, c);
            }
        }
        super::dom_shims_d1c::install_hidden_val(scope, global, "__diting_domNative", dn.into());
    }

    // SVGGraphicsElement
    let Some((gfx_ctor, gfx_p)) = mint_svg_sub(scope, global, "SVGGraphicsElement", svg_el_ctor)
    else {
        return;
    };
    svg_dmth(scope, gfx_p, "getBBox", 0, cb_svg_gfx_bbox, None);
    svg_dmth(scope, gfx_p, "getScreenCTM", 0, cb_svg_gfx_null, None);
    svg_dmth(scope, gfx_p, "getCTM", 0, cb_svg_gfx_null, None);

    // SVGPoint initial class shell (later finalized by install_svg_root)
    if let Some((pt_c, _)) = super::value_families::build_iface(
        scope,
        global,
        "SVGPoint",
        0,
        cb_svg_point_init_ctor,
        None,
    ) {
        set_prop(scope, global, "SVGPoint", pt_c.into());
    }

    let Some((geom_ctor, geom_p)) = mint_svg_sub(scope, global, "SVGGeometryElement", gfx_ctor)
    else {
        return;
    };
    svg_dmth(
        scope,
        geom_p,
        "getTotalLength",
        0,
        cb_svg_geom_total_len,
        None,
    );
    svg_dmth(
        scope,
        geom_p,
        "getPointAtLength",
        1,
        cb_svg_geom_pt_at_len,
        None,
    );

    let Some((svg_svg_ctor, _)) = mint_svg_sub(scope, global, "SVGSVGElement", gfx_ctor) else {
        return;
    };
    let Some((tc_ctor, tc_p)) = mint_svg_sub(scope, global, "SVGTextContentElement", gfx_ctor)
    else {
        return;
    };
    svg_dmth(scope, tc_p, "getExtentOfChar", 0, cb_svg_gfx_bbox, None);
    svg_dmth(scope, tc_p, "getSubStringLength", 0, cb_svg_tc_zero, None);
    svg_dmth(
        scope,
        tc_p,
        "getComputedTextLength",
        0,
        cb_svg_tc_zero,
        None,
    );

    let Some((tp_ctor, _)) = mint_svg_sub(scope, global, "SVGTextPositioningElement", tc_ctor)
    else {
        return;
    };
    let Some((anim_ctor, _)) = mint_svg_sub(scope, global, "SVGAnimationElement", svg_el_ctor)
    else {
        return;
    };
    let Some((feds_ctor, _)) = mint_svg_sub(scope, global, "SVGFEDropShadowElement", svg_el_ctor)
    else {
        return;
    };

    let svg_tag_map = get_prop(scope, global, "__diting_svgTagMap")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok());

    let defs: &[(&str, Local<v8::Function>, &[&str])] = &[
        ("SVGGElement", gfx_ctor, &["g"]),
        ("SVGDefsElement", gfx_ctor, &["defs"]),
        ("SVGSwitchElement", gfx_ctor, &["switch"]),
        ("SVGImageElement", gfx_ctor, &["image"]),
        ("SVGUseElement", gfx_ctor, &["use"]),
        ("SVGAElement", gfx_ctor, &["a"]),
        ("SVGForeignObjectElement", gfx_ctor, &["foreignObject"]),
        ("SVGClipPathElement", svg_el_ctor, &["clipPath"]),
        ("SVGPathElement", geom_ctor, &["path"]),
        ("SVGRectElement", geom_ctor, &["rect"]),
        ("SVGCircleElement", geom_ctor, &["circle"]),
        ("SVGEllipseElement", geom_ctor, &["ellipse"]),
        ("SVGLineElement", geom_ctor, &["line"]),
        ("SVGPolylineElement", geom_ctor, &["polyline"]),
        ("SVGPolygonElement", geom_ctor, &["polygon"]),
        ("SVGTextElement", tp_ctor, &["text"]),
        ("SVGTSpanElement", tp_ctor, &["tspan"]),
        (
            "SVGAnimateElement",
            anim_ctor,
            &["animate", "set", "animateMotion", "animateTransform"],
        ),
        ("SVGTitleElement", svg_el_ctor, &["title"]),
        ("SVGDescElement", svg_el_ctor, &["desc"]),
        ("SVGStyleElement", svg_el_ctor, &["style"]),
        ("SVGSymbolElement", gfx_ctor, &["symbol"]),
        ("SVGMarkerElement", svg_el_ctor, &["marker"]),
        ("SVGPatternElement", svg_el_ctor, &["pattern"]),
        ("SVGStopElement", svg_el_ctor, &["stop"]),
    ];
    for &(name, base, tags) in defs {
        if let Some((c, _)) = mint_svg_sub(scope, global, name, base) {
            if let Some(m) = svg_tag_map {
                for &t in tags {
                    let tk = v8_str(scope, t);
                    let _ = m.set(scope, tk.into(), c.into());
                }
            }
        }
    }
    if let Some(m) = svg_tag_map {
        let ftk = v8_str(scope, "feDropShadow");
        let _ = m.set(scope, ftk.into(), feds_ctor.into());
    }

    if let Some((grad_ctor, _)) = mint_svg_sub(scope, global, "SVGGradientElement", svg_el_ctor) {
        if let Some((lin, _)) = mint_svg_sub(scope, global, "SVGLinearGradientElement", grad_ctor) {
            if let Some(m) = svg_tag_map {
                let tk = v8_str(scope, "linearGradient");
                let _ = m.set(scope, tk.into(), lin.into());
            }
        }
        if let Some((rad, _)) = mint_svg_sub(scope, global, "SVGRadialGradientElement", grad_ctor) {
            if let Some(m) = svg_tag_map {
                let tk = v8_str(scope, "radialGradient");
                let _ = m.set(scope, tk.into(), rad.into());
            }
        }
    }
    if let Some(m) = svg_tag_map {
        let tk = v8_str(scope, "svg");
        let _ = m.set(scope, tk.into(), svg_svg_ctor.into());
    }

    let href_slot = {
        let s = v8_str(scope, "href");
        alloc_patch_slot(scope, global, s.into())
    };
    let type_slot = {
        let s = v8_str(scope, "type");
        alloc_patch_slot(scope, global, s.into())
    };
    let rel_slot = {
        let s = v8_str(scope, "rel");
        alloc_patch_slot(scope, global, s.into())
    };

    if let Some((_, p)) = svg_proto(scope, global, "SVGAElement") {
        svg_dacc(
            scope,
            p,
            "href",
            cb_svg_str_refl_get,
            Some(cb_svg_str_refl_set),
            Some(href_slot),
        );
        svg_dacc(
            scope,
            p,
            "type",
            cb_svg_str_refl_get,
            Some(cb_svg_str_refl_set),
            Some(type_slot),
        );
        svg_dacc(
            scope,
            p,
            "rel",
            cb_svg_str_refl_get,
            Some(cb_svg_str_refl_set),
            Some(rel_slot),
        );
        svg_dacc(scope, p, "relList", cb_svg_a_rellist_get, None, None);
    }
    for cn in [
        "SVGUseElement",
        "SVGImageElement",
        "SVGPatternElement",
        "SVGGradientElement",
    ] {
        if let Some((_, p)) = svg_proto(scope, global, cn) {
            svg_dacc(
                scope,
                p,
                "href",
                cb_svg_str_refl_get,
                Some(cb_svg_str_refl_set),
                Some(href_slot),
            );
        }
    }
    if let Some((_, p)) = svg_proto(scope, global, "SVGStyleElement") {
        svg_dacc(
            scope,
            p,
            "disabled",
            cb_svg_style_dis_get,
            Some(cb_svg_style_dis_set),
            None,
        );
        svg_dacc(
            scope,
            p,
            "type",
            cb_svg_str_refl_get,
            Some(cb_svg_str_refl_set),
            Some(type_slot),
        );
        svg_dacc(scope, p, "sheet", cb_elem_sheet_get, None, None);
    }
    for cn in ["SVGSVGElement", "SVGMarkerElement", "SVGPatternElement"] {
        if let Some((_, p)) = svg_proto(scope, global, cn) {
            svg_dacc(scope, p, "viewBox", cb_svg_viewbox_get, None, None);
        }
    }

    // HTMLCanvasElement methods & width/height
    if let Some((_, cp)) = svg_proto(scope, global, "HTMLCanvasElement") {
        svg_dmth(scope, cp, "getContext", 1, cb_canvas_get_ctx, None);
        svg_dmth(scope, cp, "toDataURL", 2, cb_canvas_to_data_url, None);
        svg_dmth(scope, cp, "toBlob", 3, cb_canvas_to_blob, None);
        let i0 = v8::Integer::new(scope, 0);
        let i1 = v8::Integer::new(scope, 1);
        svg_dacc(
            scope,
            cp,
            "width",
            cb_canvas_dim_get,
            Some(cb_canvas_dim_set),
            Some(i0.into()),
        );
        svg_dacc(
            scope,
            cp,
            "height",
            cb_canvas_dim_get,
            Some(cb_canvas_dim_set),
            Some(i1.into()),
        );
    }
}

// ---------- HTMLDialogElement -----------------------------------------------

fn mark_event_trusted<'s>(scope: &mut v8::PinScope<'s, '_>, ev: Local<'s, v8::Object>) {
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        let tr = v8::Boolean::new(scope, true);
        st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
    }
}

fn make_toggle_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ev_type: &str,
    old_st: &str,
    new_st: &str,
    cancelable: bool,
) -> Option<Local<'s, v8::Object>> {
    let te = get_prop(scope, global, "ToggleEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let init = v8::Object::new(scope);
    set_str(scope, init, "oldState", old_st);
    set_str(scope, init, "newState", new_st);
    if cancelable {
        set_bool(scope, init, "cancelable", true);
    }
    let tv = v8_str(scope, ev_type);
    let ev = te.new_instance(scope, &[tv.into(), init.into()])?;
    mark_event_trusted(scope, ev);
    Some(ev)
}

fn schedule_dialog_timer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    mode: i32,
    gen_id: u32,
) {
    let payload = v8::Array::new(scope, 3);
    payload.set_index(scope, 0, el.into());
    let mv = v8::Integer::new(scope, mode);
    payload.set_index(scope, 1, mv.into());
    let gv = v8::Integer::new_from_unsigned(scope, gen_id);
    payload.set_index(scope, 2, gv.into());
    if let Some(cb) = v8::Function::builder_raw(cb_dialog_timer_fire)
        .data(payload.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

/// HTML §4.11.4 "queue a dialog toggle event task" with coalescing.
fn queue_dialog_toggle_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    old_state: &str,
    new_state: &str,
) {
    let (kept_old, next_gen) = if let Some(prev) = get_prop(scope, el, "_dialogTogglePending")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let o = prev
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| old_state.to_string());
        let g = prev
            .get_index(scope, 2)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .wrapping_add(1);
        (o, g)
    } else {
        (old_state.to_string(), 1)
    };
    let pending = v8::Array::new(scope, 3);
    let ov = v8_str(scope, &kept_old);
    let nv = v8_str(scope, new_state);
    let gv = v8::Integer::new_from_unsigned(scope, next_gen);
    pending.set_index(scope, 0, ov.into());
    pending.set_index(scope, 1, nv.into());
    pending.set_index(scope, 2, gv.into());
    def_own_hidden(scope, el, "_dialogTogglePending", pending.into());
    schedule_dialog_timer(scope, global, el, 2, next_gen);
}

fn dialog_is_active_doc(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    if !get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return false;
    }
    let Some(doc) =
        get_prop(scope, el, "ownerDocument").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    get_prop(scope, doc, "defaultView").is_some_and(|v| v.is_object())
}

fn elem_is_unrendered_or_inert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if el_has_attr(scope, el, "hidden") || el_has_attr(scope, el, "inert") {
        return true;
    }
    let ln = get_prop(scope, el, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ln == "dialog" && !el_has_attr(scope, el, "open") {
        return true;
    }
    if let Some(st) =
        get_prop(scope, el, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_prop(scope, st, "display")
            .map(|v| v.to_rust_string_lossy(scope))
            .is_some_and(|d| d.trim().eq_ignore_ascii_case("none"))
        {
            return true;
        }
    }
    if let Some(gcs) = get_prop(scope, global, "getComputedStyle")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(cs) = gcs
            .call(scope, global.into(), &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let dk = v8_str(scope, "display");
            if call_method(scope, cs, "getPropertyValue", &[dk.into()])
                .map(|v| v.to_rust_string_lossy(scope))
                .is_some_and(|d| d.trim().eq_ignore_ascii_case("none"))
            {
                return true;
            }
        }
    }
    false
}

fn elem_focusability(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> (bool, bool) {
    // Returns (is_focusable, is_sequentially_focusable).
    if el_has_attr(scope, el, "disabled") {
        return (false, false);
    }
    let ln = get_prop(scope, el, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ln == "input"
        && el_get_attr(scope, el, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden"))
    {
        return (false, false);
    }
    if let Some(ti_raw) = el_get_attr(scope, el, "tabindex") {
        let trimmed = ti_raw.trim_matches(['\t', '\n', '\x0c', '\r', ' ']);
        if let Ok(n) = trimmed.parse::<i32>() {
            return (true, n >= 0);
        }
    }
    let native_focusable = match ln.as_str() {
        "button" | "input" | "select" | "textarea" | "iframe" => true,
        "a" | "area" => el_has_attr(scope, el, "href"),
        "summary" => true,
        _ => el_get_attr(scope, el, "contenteditable")
            .is_some_and(|v| !v.eq_ignore_ascii_case("false")),
    };
    (native_focusable, native_focusable)
}

fn find_dialog_focus_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    want_autofocus: bool,
) -> Option<Local<'s, v8::Object>> {
    let mut stack: Vec<Local<'s, v8::Object>> = Vec::new();
    // Push children of root in reverse so pop() visits in tree order.
    if let Some(kids) =
        get_prop(scope, root, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in (0..len).rev() {
            if let Some(c) = kids
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                stack.push(c);
            }
        }
    }
    while let Some(el) = stack.pop() {
        if elem_is_unrendered_or_inert(scope, global, el) {
            continue;
        }
        let (focusable, seq_focusable) = elem_focusability(scope, el);
        if want_autofocus {
            if focusable && el_has_attr(scope, el, "autofocus") {
                return Some(el);
            }
        } else if seq_focusable {
            return Some(el);
        }
        if let Some(kids) =
            get_prop(scope, el, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, kids, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in (0..len).rev() {
                if let Some(c) = kids
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    stack.push(c);
                }
            }
        }
    }
    None
}

fn focus_dialog_element_directly(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if get_prop(scope, global, "__diting_focused").is_some_and(|v| v.strict_equals(el.into())) {
        return;
    }
    let prev = get_prop(scope, global, "__diting_focused").filter(|v| v.boolean_value(scope));
    if let Some(p) = prev {
        let _ = call_global(scope, global, "_fireBlurFamily", &[p, el.into()]);
    }
    set_prop(scope, global, "__diting_focused", el.into());
    set_prop(scope, global, "__diting_click_target", el.into());
}

fn dialog_save_prev_focus(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dialog: Local<'_, v8::Object>,
) {
    let prev = get_prop(scope, global, "__diting_focused")
        .filter(|v| v.is_object())
        .or_else(|| {
            get_prop(scope, dialog, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "activeElement"))
                .filter(|v| v.is_object())
        })
        .unwrap_or_else(|| v8::null(scope).into());
    def_own_hidden(scope, dialog, "_dialogPreviouslyFocused", prev);
}

fn dialog_focus_steps(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dialog: Local<'_, v8::Object>,
) {
    if !get_prop(scope, dialog, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    if elem_is_unrendered_or_inert(scope, global, dialog) {
        return;
    }
    let target = if el_has_attr(scope, dialog, "autofocus") {
        dialog
    } else if let Some(af) = find_dialog_focus_target(scope, global, dialog, true) {
        af
    } else if let Some(sf) = find_dialog_focus_target(scope, global, dialog, false) {
        sf
    } else {
        dialog
    };
    if target.strict_equals(dialog.into()) {
        if el_has_attr(scope, dialog, "tabindex") {
            let _ = call_method(scope, dialog, "focus", &[]);
        } else {
            focus_dialog_element_directly(scope, global, dialog);
        }
    } else {
        let _ = call_method(scope, target, "focus", &[]);
    }
}

fn dialog_restore_focus(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dialog: Local<'_, v8::Object>,
) {
    let prev = get_prop(scope, dialog, "_dialogPreviouslyFocused")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let nl = v8::null(scope);
    def_own_hidden(scope, dialog, "_dialogPreviouslyFocused", nl.into());
    if let Some(p) = prev {
        let ln = get_prop(scope, p, "localName")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let connected = get_prop(scope, p, "isConnected").is_some_and(|v| v.boolean_value(scope));
        if connected
            && ln != "body"
            && ln != "html"
            && !elem_is_unrendered_or_inert(scope, global, p)
        {
            let _ = call_method(scope, p, "focus", &[]);
            return;
        }
    }
    if let Some(cur) = get_prop(scope, global, "__diting_focused")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let inside = cur.strict_equals(dialog.into())
            || call_method(scope, dialog, "contains", &[cur.into()])
                .is_some_and(|v| v.boolean_value(scope));
        if inside {
            let _ = call_global(scope, global, "_fireBlurFamily", &[cur.into(), nl.into()]);
            set_prop(scope, global, "__diting_focused", nl.into());
        }
    }
}

unsafe extern "C" fn cb_dialog_timer_fire(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(el) = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let mode = arr
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    match mode {
        1 => {
            if let Some(ev_ctor) =
                get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let init = v8::Object::new(tc);
                set_bool(tc, init, "bubbles", false);
                set_bool(tc, init, "cancelable", false);
                let tv = v8_str(tc, "close");
                if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into(), init.into()]) {
                    mark_event_trusted(tc, ev);
                    let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
                }
            }
        }
        _ => {
            let expected_gen = arr
                .get_index(tc, 2)
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            let Some(pending) = get_prop(tc, el, "_dialogTogglePending")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let cur_gen = pending
                .get_index(tc, 2)
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            if expected_gen != 0 && cur_gen != expected_gen {
                return;
            }
            let old_s = pending
                .get_index(tc, 0)
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_else(|| "closed".to_string());
            let new_s = pending
                .get_index(tc, 1)
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_else(|| "open".to_string());
            // Clear pending BEFORE dispatch so re-entrant listeners start a fresh transition.
            let nl = v8::null(tc);
            def_own_hidden(tc, el, "_dialogTogglePending", nl.into());
            if let Some(ev) = make_toggle_event(tc, global, "toggle", &old_s, &new_s, false) {
                let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

fn dialog_close_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    result: Local<'_, v8::Value>,
    fire_close: bool,
) {
    let coerced_ret = if result.is_undefined() {
        None
    } else {
        let Some(rs) = result.to_string(scope) else {
            return;
        };
        Some(rs)
    };
    if !el_has_attr(scope, el, "open") {
        return;
    }
    if let Some(bev) = make_toggle_event(scope, global, "beforetoggle", "open", "closed", false) {
        let _ = call_method(scope, el, "dispatchEvent", &[bev.into()]);
    }
    if !el_has_attr(scope, el, "open") {
        return;
    }
    el_rm_attr(scope, el, "open");
    let bf = v8::Boolean::new(scope, false);
    def_own_hidden(scope, el, "_dialogModal", bf.into());
    if let Some(rs) = coerced_ret {
        set_prop(scope, el, "_returnValue", rs.into());
    }
    dialog_restore_focus(scope, global, el);
    queue_dialog_toggle_event(scope, global, el, "open", "closed");
    if fire_close {
        schedule_dialog_timer(scope, global, el, 1, 0);
    }
}

unsafe extern "C" fn cb_dialog_open_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set_bool(el_has_attr(scope, args.this(), "open"));
}

unsafe extern "C" fn cb_dialog_open_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if args.get(0).boolean_value(scope) {
        if !el_has_attr(scope, this, "open") {
            el_set_attr(scope, this, "open", "");
        }
    } else if el_has_attr(scope, this, "open") {
        el_rm_attr(scope, this, "open");
        set_bool(scope, this, "_dialogModal", false);
    }
}

unsafe extern "C" fn cb_dialog_ret_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let v = get_prop(scope, args.this(), "_returnValue")
        .filter(|x| !x.is_null_or_undefined())
        .unwrap_or_else(|| v8_str(scope, "").into());
    rv.set(v);
}

unsafe extern "C" fn cb_dialog_ret_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(s_js) = args.get(0).to_string(scope) else {
        return;
    };
    def_own_hidden(scope, args.this(), "_returnValue", s_js.into());
}

unsafe extern "C" fn cb_dialog_closedby_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let v = el_get_attr(scope, args.this(), "closedby")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let out = if matches!(v.as_str(), "any" | "closerequest" | "none") {
        v.as_str()
    } else {
        "auto"
    };
    rv.set(v8_str(scope, out).into());
}

unsafe extern "C" fn cb_dialog_closedby_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(s_js) = args.get(0).to_string(scope) else {
        return;
    };
    let s = s_js.to_rust_string_lossy(scope);
    el_set_attr(scope, args.this(), "closedby", &s);
}

unsafe extern "C" fn cb_dialog_show(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if el_has_attr(scope, this, "open") {
        if get_prop(scope, this, "_dialogModal").is_some_and(|v| v.boolean_value(scope)) {
            svg_throw_dom(
                scope,
                "The dialog is already open as a modal dialog.",
                "InvalidStateError",
            );
        }
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(bev) = make_toggle_event(scope, global, "beforetoggle", "closed", "open", true) {
        let ok = call_method(scope, this, "dispatchEvent", &[bev.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
        if !ok {
            return;
        }
    }
    if el_has_attr(scope, this, "open") {
        return;
    }
    dialog_save_prev_focus(scope, global, this);
    el_set_attr(scope, this, "open", "");
    let bf = v8::Boolean::new(scope, false);
    def_own_hidden(scope, this, "_dialogModal", bf.into());
    dialog_focus_steps(scope, global, this);
    queue_dialog_toggle_event(scope, global, this, "closed", "open");
}

unsafe extern "C" fn cb_dialog_show_modal(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if el_has_attr(scope, this, "open") {
        svg_throw_dom(scope, "The dialog is already open.", "InvalidStateError");
        return;
    }
    if !dialog_is_active_doc(scope, this) {
        svg_throw_dom(
            scope,
            "The dialog is not connected to an active document.",
            "InvalidStateError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(bev) = make_toggle_event(scope, global, "beforetoggle", "closed", "open", true) {
        let ok = call_method(scope, this, "dispatchEvent", &[bev.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
        if !ok {
            return;
        }
    }
    if el_has_attr(scope, this, "open") || !dialog_is_active_doc(scope, this) {
        return;
    }
    dialog_save_prev_focus(scope, global, this);
    el_set_attr(scope, this, "open", "");
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_dialogModal", bt.into());
    dialog_focus_steps(scope, global, this);
    queue_dialog_toggle_event(scope, global, this, "closed", "open");
}

unsafe extern "C" fn cb_dialog_close_mth(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if mode == 0 {
        dialog_close_impl(scope, global, this, args.get(0), true);
        return;
    }
    if !el_has_attr(scope, this, "open")
        || !get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, this, "_dialogCancelFiring").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_dialogCancelFiring", bt.into());
    let mut canceled = false;
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(ev_ctor) =
            get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let init = v8::Object::new(tc);
            set_bool(tc, init, "bubbles", false);
            set_bool(tc, init, "cancelable", true);
            let tv = v8_str(tc, "cancel");
            if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into(), init.into()]) {
                mark_event_trusted(tc, ev);
                let _ = call_method(tc, this, "dispatchEvent", &[ev.into()]);
                if !tc.has_caught() {
                    canceled =
                        get_prop(tc, ev, "defaultPrevented").is_some_and(|v| v.boolean_value(tc));
                }
            }
        }
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            ex
        } else {
            None
        }
    };
    set_bool(scope, this, "_dialogCancelFiring", false);
    if let Some(ex) = caught {
        scope.throw_exception(ex);
        return;
    }
    if !canceled
        && el_has_attr(scope, this, "open")
        && get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
    {
        dialog_close_impl(scope, global, this, args.get(0), true);
    }
}

pub(crate) fn install_html_dialog(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some((_, dg_proto)) =
        mint_and_bind(scope, global, "HTMLDialogElement", &["dialog"], None, None)
    {
        svg_dacc(
            scope,
            dg_proto,
            "open",
            cb_dialog_open_get,
            Some(cb_dialog_open_set),
            None,
        );
        svg_dacc(
            scope,
            dg_proto,
            "returnValue",
            cb_dialog_ret_get,
            Some(cb_dialog_ret_set),
            None,
        );
        svg_dacc(
            scope,
            dg_proto,
            "closedBy",
            cb_dialog_closedby_get,
            Some(cb_dialog_closedby_set),
            None,
        );
        svg_dmth(scope, dg_proto, "show", 0, cb_dialog_show, None);
        svg_dmth(scope, dg_proto, "showModal", 0, cb_dialog_show_modal, None);
        let m0 = v8::Integer::new(scope, 0);
        let m1 = v8::Integer::new(scope, 1);
        svg_dmth(
            scope,
            dg_proto,
            "close",
            1,
            cb_dialog_close_mth,
            Some(m0.into()),
        );
        svg_dmth(
            scope,
            dg_proto,
            "requestClose",
            1,
            cb_dialog_close_mth,
            Some(m1.into()),
        );
    }
}
