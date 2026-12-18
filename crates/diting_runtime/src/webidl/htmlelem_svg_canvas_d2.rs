//! Phase D2a: Native `SVGElement` inheritance skeleton, `__diting_domNative`,
//! initial SVG element prototypes (`getBBox`/`getTotalLength`/`getPointAtLength`/
//! `SVGAElement.relList`/`SVGStyleElement`/`viewBox`), and `HTMLCanvasElement`
//! prototype methods & `width`/`height` buffer-resizing reflectors.
//!
//! Replaces lines 792–1015, 1148–1151 of `htmlelem.js`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{alloc_patch_slot, read_patch_slot, RawCb};
use super::htmlelem_core_d2::{
    build_elem_sub_ctor, cb_elem_sheet_get, def_own_hidden, new_target_name, reflect_construct_val,
};
use super::svg_values_d1q::{
    el_get_attr, el_has_attr, el_rm_attr, el_set_attr, set_num, svg_dacc, svg_dmth, svg_proto,
    svg_throw_type,
};

pub(crate) use super::html_dialog_d2::install_html_dialog;

pub(crate) fn htmlelem_svg_canvas_external_refs() -> Vec<RawCb> {
    let mut refs: Vec<RawCb> = vec![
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
    ];
    refs.extend(super::html_dialog_d2::html_dialog_external_refs());
    refs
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
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "HTMLCanvasElement",
        "getContext",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(f) = get_prop(scope, global, "__diting_canvasGetContext")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let Some(res) = super::finalize_ladders::call_forwarded(scope, f, args.this().into(), &args)
    {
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
        super::finalize_ladders::mark_proto_self_arity(
            scope,
            cp,
            "HTMLCanvasElement",
            "getContext",
            1,
            false,
        );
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
