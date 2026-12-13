//! Phase D1q: `v8::Proxy`-backed `CSSStyleDeclaration` surface and
//! `Window.getComputedStyle` entry point.
//!
//! Split out of `computed_style_d1q.rs` so the computed-property lookup table
//! and the Proxy/WebIDL interface each stay concise and well below the
//! 1,500-line god-file cap.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::computed_style_d1q::{
    cb_cs_lookup_fn, get_snapshot_obj, lookup_prop, normalize_pseudo_elt, refresh_rendered_for_ctx,
};
use super::computed_style_norm_d1q::{
    cb_cs_get_prop_prio, cb_cs_item, cb_cs_px_set, cb_cs_readonly_throw, parse_canonical_uint,
};
use super::computed_style_tables_d1q::COMPUTED_PROPS_KEBAB;
use super::crypto_keys_d1p::{set_bool, set_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, new_weak_map, RawCb};

pub(super) fn collect_custom_props(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) -> Vec<String> {
    refresh_rendered_for_ctx(scope, global, ctx);
    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut push = |name: String| {
        if name.starts_with("--") && seen.insert(name.clone()) {
            out.push(name);
        }
    };
    if let Some(rend) = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|s| get_prop(scope, s, "rendered"))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(names) = rend.get_own_property_names(scope, Default::default()) {
            for i in 0..names.length() {
                if let Some(k) = names.get_index(scope, i) {
                    push(k.to_rust_string_lossy(scope));
                }
            }
        }
    }
    let pseudo_is_none = ctx.get_index(scope, 2).is_none_or(|v| !v.is_string());
    if pseudo_is_none {
        if let Some(target) = ctx
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            const MAX_STYLE_CUSTOM_SCAN: u32 = 16_384;
            v8::tc_scope!(let tc, scope);
            let len = get_prop(tc, target, "length")
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0)
                .min(MAX_STYLE_CUSTOM_SCAN);
            for i in 0..len {
                if tc.has_caught() || !tc.can_continue() {
                    break;
                }
                let iv = v8::Integer::new_from_unsigned(tc, i);
                if let Some(pv) = call_method(tc, target, "item", &[iv.into()])
                    .or_else(|| target.get_index(tc, i))
                {
                    if pv.is_string() {
                        push(pv.to_rust_string_lossy(tc));
                    }
                }
            }
            if tc.has_caught() && tc.can_continue() {
                tc.reset();
            }
        }
    }
    out
}

pub(super) unsafe extern "C" fn cb_cs_get_prop_val(info: *const FunctionCallbackInfo) {
    cb_cs_lookup_fn(info);
}

fn css_names_has(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prop: Local<'_, v8::Value>,
) -> bool {
    get_prop(scope, global, "__diting_cssNames")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|cn| get_prop(scope, cn, "set"))
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .and_then(|s| s.has(scope, prop))
        .unwrap_or(false)
}

pub(super) unsafe extern "C" fn cb_cs_px_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);

    if prop.is_symbol() {
        if prop.strict_equals(v8::Symbol::get_to_primitive(scope).into()) {
            rv.set_undefined();
            return;
        }
        if prop.strict_equals(v8::Symbol::get_to_string_tag(scope).into()) {
            rv.set(v8_str(scope, "CSSStyleDeclaration").into());
            return;
        }
        if target.has(scope, prop).unwrap_or(false) {
            if let Some(v) = target.get(scope, prop) {
                rv.set(v);
            }
        }
        return;
    }

    let s = prop.to_rust_string_lossy(scope);
    match s.as_str() {
        "constructor" => {
            if let Some(c) = get_prop(scope, global, "CSSStyleDeclaration") {
                rv.set(c);
            }
            return;
        }
        "getPropertyValue" => {
            if let Some(f) = v8::Function::builder_raw(cb_cs_get_prop_val)
                .data(ctx.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                rv.set(f.into());
            }
            return;
        }
        "getPropertyPriority" => {
            if let Some(f) = v8::Function::builder_raw(cb_cs_get_prop_prio)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                rv.set(f.into());
            }
            return;
        }
        "item" => {
            if let Some(f) = v8::Function::builder_raw(cb_cs_item)
                .data(ctx.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                rv.set(f.into());
            }
            return;
        }
        "setProperty" | "removeProperty" => {
            if let Some(f) = v8::Function::builder_raw(cb_cs_readonly_throw)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                rv.set(f.into());
            }
            return;
        }
        "length" => {
            let extra = collect_custom_props(scope, global, ctx).len();
            return rv.set(
                v8::Integer::new_from_unsigned(scope, (COMPUTED_PROPS_KEBAB.len() + extra) as u32)
                    .into(),
            );
        }
        "cssText" => return rv.set(v8_str(scope, "").into()),
        "parentRule" => return rv.set_null(),
        _ => {}
    }

    if !s.is_empty() && !s.contains('.') {
        if let Ok(n) = s.trim().parse::<f64>() {
            if n.is_finite() && n.fract() == 0.0 && n >= 0.0 {
                let idx = n as usize;
                if let Some(&kv) = COMPUTED_PROPS_KEBAB.get(idx) {
                    rv.set(v8_str(scope, kv).into());
                    return;
                }
                let custom = collect_custom_props(scope, global, ctx);
                if let Some(cv) = custom.get(idx - COMPUTED_PROPS_KEBAB.len()) {
                    rv.set(v8_str(scope, cv).into());
                    return;
                }
            }
        }
    }

    let val = lookup_prop(scope, global, ctx, &s);
    if !val.is_empty() {
        rv.set(v8_str(scope, &val).into());
        return;
    }
    if target.has(scope, prop).unwrap_or(false) {
        if let Some(v) = target.get(scope, prop) {
            rv.set(v);
        }
        return;
    }
    rv.set(v8_str(scope, &val).into());
}

pub(super) unsafe extern "C" fn cb_cs_px_own_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let custom_n = Local::<v8::Array>::try_from(args.data())
        .ok()
        .map(|ctx| collect_custom_props(scope, global, ctx).len() as u32)
        .unwrap_or(0);
    let list_opt = get_prop(scope, global, "__diting_cssNames")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|cn| get_prop(scope, cn, "list"))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let extra_n = list_opt.map(|a| a.length()).unwrap_or(0);
    let base_n = COMPUTED_PROPS_KEBAB.len() as u32 + custom_n;
    let out = v8::Array::new(scope, (base_n + extra_n) as i32);
    for i in 0..base_n {
        let sv = v8_str(scope, &i.to_string());
        out.set_index(scope, i, sv.into());
    }
    if let Some(la) = list_opt {
        for j in 0..extra_n {
            if let Some(el) = la.get_index(scope, j) {
                out.set_index(scope, base_n + j, el);
            }
        }
    }
    rv.set(out.into());
}

pub(super) unsafe extern "C" fn cb_cs_px_gopd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            let prop_name: Option<String> = COMPUTED_PROPS_KEBAB
                .get(idx)
                .map(|&s| s.to_string())
                .or_else(|| {
                    collect_custom_props(scope, global, ctx)
                        .get(idx - COMPUTED_PROPS_KEBAB.len())
                        .cloned()
                });
            if let Some(kv) = prop_name {
                let d = v8::Object::new(scope);
                set_str(scope, d, "value", &kv);
                set_bool(scope, d, "writable", false);
                set_bool(scope, d, "enumerable", true);
                set_bool(scope, d, "configurable", true);
                rv.set(d.into());
            } else {
                rv.set_undefined();
            }
            return;
        }
        if css_names_has(scope, global, prop) {
            let val = lookup_prop(scope, global, ctx, &s);
            let d = v8::Object::new(scope);
            set_str(scope, d, "value", &val);
            set_bool(scope, d, "writable", true);
            set_bool(scope, d, "enumerable", !s.starts_with("epub"));
            set_bool(scope, d, "configurable", true);
            rv.set(d.into());
            return;
        }
    }
    if let Ok(nm) = Local::<Name>::try_from(prop) {
        if let Some(desc) = target.get_own_property_descriptor(scope, nm) {
            rv.set(desc);
        }
    }
}

pub(super) unsafe extern "C" fn cb_cs_px_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            let total = COMPUTED_PROPS_KEBAB.len()
                + Local::<v8::Array>::try_from(args.data())
                    .ok()
                    .map(|ctx| collect_custom_props(scope, global, ctx).len())
                    .unwrap_or(0);
            rv.set_bool(idx < total);
            return;
        }
        if css_names_has(scope, global, prop) {
            rv.set_bool(true);
            return;
        }
    }
    rv.set_bool(target.has(scope, prop).unwrap_or(false));
}

pub(super) unsafe extern "C" fn cb_get_computed_style(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(pseudo_opt) = normalize_pseudo_elt(scope, args.get(1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let mut el = args.get(0);
    if !el.boolean_value(scope) {
        el = get_prop(scope, global, "document")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|d| get_prop(scope, d, "body"))
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::Object::new(scope).into());
    }
    let style = Local::<v8::Object>::try_from(el)
        .ok()
        .and_then(|eo| {
            get_prop(scope, eo, "style")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, eo, "_style").filter(|v| v.boolean_value(scope)))
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            call_global(scope, global, "_newCssDecl", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
        .unwrap_or_else(|| v8::Object::new(scope));

    let snapshot = get_snapshot_obj(scope, global, el, pseudo_opt.as_deref());
    let ctx = v8::Array::new(scope, 5);
    ctx.set_index(scope, 0, el);
    ctx.set_index(scope, 1, style.into());
    let pv: Local<v8::Value> = match &pseudo_opt {
        Some(ps) => v8_str(scope, ps).into(),
        None => v8::null(scope).into(),
    };
    ctx.set_index(scope, 2, pv);
    ctx.set_index(scope, 3, snapshot.into());
    if let Some(lfn) = v8::Function::builder_raw(cb_cs_lookup_fn)
        .data(ctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        ctx.set_index(scope, 4, lfn.into());
    }

    let handler = v8::Object::new(scope);
    for (tname, tcb) in [
        ("get", cb_cs_px_get as RawCb),
        ("set", cb_cs_px_set as RawCb),
        ("ownKeys", cb_cs_px_own_keys as RawCb),
        ("getOwnPropertyDescriptor", cb_cs_px_gopd as RawCb),
        ("has", cb_cs_px_has as RawCb),
    ] {
        if let Some(tf) = v8::Function::builder_raw(tcb)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            set_prop(scope, handler, tname, tf.into());
        }
    }
    if let Some(px) = super::dispatch::new_platform_proxy(scope, style, handler) {
        rv.set(px.into());
    }
}

pub fn install_computed_style(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let st = v8::Array::new(scope, 2);
    if let Some(wm0) = new_weak_map(scope, global) {
        st.set_index(scope, 0, wm0.into());
    }
    if let Some(wm1) = new_weak_map(scope, global) {
        st.set_index(scope, 1, wm1.into());
    }
    install_hidden_val(scope, global, "__diting_cs_st", st.into());

    if let Some(fn_v) = make_native_fn(scope, cb_get_computed_style, "getComputedStyle", 1, None) {
        set_prop(scope, global, "getComputedStyle", fn_v.into());
    }
}
