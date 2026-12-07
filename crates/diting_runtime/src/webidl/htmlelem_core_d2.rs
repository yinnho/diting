//! Phase D2a: Native `HTMLElement`, `_htmlInterface` (`__diting_htmlInterface`),
//! core `HTML*Element` subclass minting, legacy reflected attributes, `HTMLAnchorElement`
//! URL decomposition, `HTMLTemplateElement.content`, `HTMLSlotElement`, and `HTMLDialogElement`.
//!
//! Replaces lines 1–241, 593–790 of `htmlelem.js`.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, mark_native, read_patch_slot, RawCb,
};
use super::idb_keys_d1p::inherit_iface;
use super::svg_values_d1q::{
    el_get_attr, el_has_attr, el_rm_attr, el_set_attr, svg_dacc, svg_dmth, svg_proto,
    svg_throw_type,
};

pub(crate) fn htmlelem_core_external_refs() -> [RawCb; 20] {
    [
        cb_htmlelement_ctor,
        cb_html_sub_ctor,
        cb_html_has_instance,
        cb_html_interface_fn,
        cb_html_attr_get,
        cb_html_attr_set,
        cb_resolved_href_get,
        cb_resolved_src_get,
        cb_simple_attr_set,
        cb_anchor_part_get,
        cb_anchor_part_set,
        cb_img_src_set,
        cb_media_src_set,
        cb_script_src_set,
        cb_elem_sheet_get,
        cb_template_content_get,
        cb_slot_assigned_nodes,
        cb_slot_assigned_elements,
        cb_text_content_get,
        cb_text_content_set,
    ]
}

pub(crate) const XHTML_NS: &str = "http://www.w3.org/1999/xhtml";

pub(crate) fn push_hide_list(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) {
    let hide = get_prop(scope, global, "__diting_hide_list")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            install_hidden_val(scope, global, "__diting_hide_list", a.into());
            a
        });
    let len = hide.length();
    let ns = v8_str(scope, name);
    hide.set_index(scope, len, ns.into());
}

pub(crate) fn def_own_hidden(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
    val: Local<'_, v8::Value>,
) {
    let mut d = PropertyDescriptor::new_from_value_writable(val, true);
    d.set_enumerable(false);
    d.set_configurable(true);
    let k: Local<Name> = v8_str(scope, key).into();
    let _ = obj.define_property(scope, k, &d);
}

pub(crate) fn reflect_construct_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Value>,
    args_slice: &[Local<'_, v8::Value>],
    new_target: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let refl =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let arr = v8::Array::new(scope, args_slice.len() as i32);
    for (i, &a) in args_slice.iter().enumerate() {
        arr.set_index(scope, i as u32, a);
    }
    let nt = if new_target.is_undefined() {
        target
    } else {
        new_target
    };
    call_method(scope, refl, "construct", &[target, arr.into(), nt])
}

pub(crate) fn build_elem_sub_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    parent_ctor: Local<'_, v8::Function>,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) -> Option<(Local<'s, v8::Function>, Local<'s, v8::Object>)> {
    let mut b = v8::Function::builder_raw(cb).length(0);
    if let Some(d) = data {
        b = b.data(d);
    }
    let ctor = b.build(scope)?;
    let nm = v8_str(scope, name);
    ctor.set_name(nm);
    mark_native(scope, global, ctor);
    let ctor_obj: Local<v8::Object> = ctor.into();
    let proto = get_prop(scope, ctor_obj, "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| v8::Object::new(scope));
    let mut pdesc = PropertyDescriptor::new_from_value_writable(proto.into(), false);
    pdesc.set_enumerable(false);
    pdesc.set_configurable(false);
    let pk: Local<Name> = v8_str(scope, "prototype").into();
    let _ = ctor_obj.define_property(scope, pk, &pdesc);

    let mut cdesc = PropertyDescriptor::new_from_value_writable(ctor.into(), true);
    cdesc.set_enumerable(false);
    cdesc.set_configurable(true);
    let ck: Local<Name> = v8_str(scope, "constructor").into();
    let _ = proto.define_property(scope, ck, &cdesc);

    inherit_iface(scope, ctor.into(), proto, Some(parent_ctor.into()));
    Some((ctor, proto))
}

pub(crate) fn new_target_name(
    scope: &mut v8::PinScope<'_, '_>,
    nt: Local<'_, v8::Value>,
    fallback: &str,
) -> String {
    Local::<v8::Object>::try_from(nt)
        .ok()
        .and_then(|o| get_prop(scope, o, "name"))
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

// ---------- HTMLElement & _htmlInterface ------------------------------------

unsafe extern "C" fn cb_htmlelement_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'HTMLElement': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mint = get_prop(scope, global, "__diting_ctorMint");
    if args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number()
    {
        if let Some(el_ctor) = get_prop(scope, global, "Element") {
            if let Some(inst) = reflect_construct_val(
                scope,
                global,
                el_ctor,
                &[args.get(0), args.get(1)],
                args.new_target(),
            ) {
                rv.set(inst);
            }
        }
        return;
    }
    if let Some(upg) = get_prop(scope, global, "__ceUpgradeTarget")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        rv.set(upg);
        return;
    }
    let nt = args.new_target();
    if let Some(ce) = get_prop(scope, global, "customElements")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(by_ctor) =
            get_prop(scope, ce, "_byCtor").and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            if let Some(tag_v) = by_ctor
                .get(scope, nt)
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            {
                let tag_lc = tag_v
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
                    .unwrap_or_default();
                if let Some(ops) = get_prop(scope, global, "_OPS")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let tv = v8_str(scope, &tag_lc);
                    let nsv = v8_str(scope, XHTML_NS);
                    if let Some(nid_v) =
                        call_method(scope, ops, "op_create_element", &[tv.into(), nsv.into()])
                    {
                        if let Some(fresh_o) = call_global(scope, global, "_wrapEl", &[nid_v])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            if let Some(nt_p) = Local::<v8::Object>::try_from(nt)
                                .ok()
                                .and_then(|nto| get_prop(scope, nto, "prototype"))
                                .filter(|v| v.is_object())
                            {
                                let _ = fresh_o.set_prototype(scope, nt_p);
                            }
                            let _ = call_global(
                                scope,
                                global,
                                "_ceSetUpgraded",
                                &[fresh_o.into(), ce.into()],
                            );
                            rv.set(fresh_o.into());
                            return;
                        }
                    }
                }
            }
        }
    }
    let nm = new_target_name(scope, nt, "HTMLElement");
    svg_throw_type(
        scope,
        &format!("Failed to construct '{nm}': Illegal constructor"),
    );
}

unsafe extern "C" fn cb_html_sub_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let name = cfg
        .get_index(scope, 0)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "HTMLElement".to_string());
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            &format!("Failed to construct '{name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."),
        );
        return;
    }
    let mint = get_prop(scope, global, "__diting_ctorMint");
    let is_minted = args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number();
    if !is_minted {
        svg_throw_type(
            scope,
            &format!("Failed to construct '{name}': Illegal constructor"),
        );
        return;
    }
    if let Some(base_ctor) = cfg.get_index(scope, 1) {
        if let Some(inst) = reflect_construct_val(
            scope,
            global,
            base_ctor,
            &[args.get(0), args.get(1)],
            args.new_target(),
        ) {
            rv.set(inst);
        }
    }
}

unsafe extern "C" fn cb_html_has_instance(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let obj_v = args.get(0);
    let Ok(obj) = Local::<v8::Object>::try_from(obj_v) else {
        rv.set_bool(false);
        return;
    };
    let Some(tags_arr) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        rv.set_bool(false);
        return;
    };
    let tag_lc = get_prop(scope, obj, "tagName")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    let mut matched = false;
    for i in 0..tags_arr.length() {
        if let Some(tv) = tags_arr
            .get_index(scope, i)
            .and_then(|v| v.to_string(scope))
        {
            if tv.to_rust_string_lossy(scope) == tag_lc {
                matched = true;
                break;
            }
        }
    }
    if !matched {
        rv.set_bool(false);
        return;
    }
    let ns_ok = match get_prop(scope, obj, "namespaceURI") {
        None => true,
        Some(v) if v.is_undefined() => true,
        Some(v) if v.is_string() => v
            .to_string(scope)
            .is_some_and(|s| s.to_rust_string_lossy(scope) == XHTML_NS),
        _ => false,
    };
    rv.set_bool(ns_ok);
}

// Attr modes stored in patch slot `[mode, cn, extra...]`:
// 0 = plain string (null -> "null"), 1 = nullEmpty (null -> ""), 2 = boolean,
// 3 = keywords ([3, cn, kw_arr]), 4 = ulong ([4, cn, umin, umax, udef])
fn parse_html_nonneg_uint(s: &str) -> Option<f64> {
    let t = s.trim_start();
    let rest = t.strip_prefix('+').unwrap_or(t);
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<f64>().ok()
}

unsafe extern "C" fn cb_html_attr_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(spec) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let mode = spec
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let cn = spec
        .get_index(scope, 1)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let this = args.this();
    match mode {
        2 => rv.set_bool(el_has_attr(scope, this, &cn)),
        3 => {
            let Some(v) = el_get_attr(scope, this, &cn) else {
                rv.set(v8_str(scope, "").into());
                return;
            };
            let lv = v.to_ascii_lowercase();
            if let Some(kws) = spec
                .get_index(scope, 2)
                .and_then(|x| Local::<v8::Array>::try_from(x).ok())
            {
                for i in 0..kws.length() {
                    if kws
                        .get_index(scope, i)
                        .and_then(|x| x.to_string(scope))
                        .is_some_and(|s| s.to_rust_string_lossy(scope) == lv)
                    {
                        rv.set(v8_str(scope, &lv).into());
                        return;
                    }
                }
            }
            rv.set(v8_str(scope, "").into());
        }
        4 => {
            let umin = spec
                .get_index(scope, 2)
                .and_then(|x| x.number_value(scope))
                .unwrap_or(0.0);
            let umax = spec
                .get_index(scope, 3)
                .and_then(|x| x.number_value(scope))
                .unwrap_or(0.0);
            let udef = spec
                .get_index(scope, 4)
                .and_then(|x| x.number_value(scope))
                .unwrap_or(0.0);
            let out = el_get_attr(scope, this, &cn)
                .and_then(|v| parse_html_nonneg_uint(&v))
                .map(|p| p.clamp(umin, umax))
                .unwrap_or(udef);
            rv.set(v8::Number::new(scope, out).into());
        }
        _ => {
            let v = el_get_attr(scope, this, &cn).unwrap_or_default();
            rv.set(v8_str(scope, &v).into());
        }
    }
}

unsafe extern "C" fn cb_html_attr_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(spec) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let mode = spec
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let cn = spec
        .get_index(scope, 1)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let this = args.this();
    let v = args.get(0);
    match mode {
        2 => {
            if v.boolean_value(scope) {
                el_set_attr(scope, this, &cn, "");
            } else {
                el_rm_attr(scope, this, &cn);
            }
        }
        4 => {
            let Some(x) = v.uint32_value(scope) else {
                return;
            };
            let udef = spec
                .get_index(scope, 4)
                .and_then(|u| u.uint32_value(scope))
                .unwrap_or(1);
            let chosen = if x <= 2_147_483_647 { x } else { udef };
            el_set_attr(scope, this, &cn, &chosen.to_string());
        }
        1 if v.is_null() => {
            el_set_attr(scope, this, &cn, "");
        }
        _ => {
            let Some(s_js) = v.to_string(scope) else {
                return;
            };
            let s = s_js.to_rust_string_lossy(scope);
            el_set_attr(scope, this, &cn, &s);
        }
    }
}

fn install_attr_entry(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    entry: Local<'_, v8::Value>,
) {
    let (an, spec_arr) = if entry.is_string() {
        let s = entry.to_rust_string_lossy(scope);
        let arr = v8::Array::new(scope, 2);
        let m0 = v8::Integer::new(scope, 0);
        let cs = v8_str(scope, &s);
        arr.set_index(scope, 0, m0.into());
        arr.set_index(scope, 1, cs.into());
        (s, arr)
    } else if let Ok(o) = Local::<v8::Object>::try_from(entry) {
        let Some(an_s) = get_prop(scope, o, "name").and_then(|v| v.to_string(scope)) else {
            return;
        };
        let an = an_s.to_rust_string_lossy(scope);
        let cn = get_prop(scope, o, "attr")
            .filter(|v| v.is_string() && v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| an.clone());
        let cn_v = v8_str(scope, &cn);
        if let Some(ul) =
            get_prop(scope, o, "ulong").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let arr = v8::Array::new(scope, 5);
            let m4 = v8::Integer::new(scope, 4);
            arr.set_index(scope, 0, m4.into());
            arr.set_index(scope, 1, cn_v.into());
            for k in 0..3 {
                if let Some(uv) = ul.get_index(scope, k) {
                    arr.set_index(scope, 2 + k, uv);
                }
            }
            (an, arr)
        } else if let Some(kws) =
            get_prop(scope, o, "keywords").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let arr = v8::Array::new(scope, 3);
            let m3 = v8::Integer::new(scope, 3);
            arr.set_index(scope, 0, m3.into());
            arr.set_index(scope, 1, cn_v.into());
            arr.set_index(scope, 2, kws.into());
            (an, arr)
        } else if get_prop(scope, o, "boolean").is_some_and(|v| v.boolean_value(scope)) {
            let arr = v8::Array::new(scope, 2);
            let m2 = v8::Integer::new(scope, 2);
            arr.set_index(scope, 0, m2.into());
            arr.set_index(scope, 1, cn_v.into());
            (an, arr)
        } else {
            let ne = get_prop(scope, o, "nullEmpty").is_some_and(|v| v.boolean_value(scope));
            let arr = v8::Array::new(scope, 2);
            let mv = v8::Integer::new(scope, if ne { 1 } else { 0 });
            arr.set_index(scope, 0, mv.into());
            arr.set_index(scope, 1, cn_v.into());
            (an, arr)
        }
    } else {
        return;
    };
    let slot = alloc_patch_slot(scope, global, spec_arr.into());
    svg_dacc(
        scope,
        proto,
        &an,
        cb_html_attr_get,
        Some(cb_html_attr_set),
        Some(slot),
    );
}

pub(crate) fn html_interface_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    tags: &[&str],
    attrs_val: Option<Local<'_, v8::Array>>,
    base_opt: Option<Local<'_, v8::Function>>,
) -> Option<(Local<'s, v8::Function>, Local<'s, v8::Object>)> {
    let base_ctor = base_opt.or_else(|| {
        get_prop(scope, global, "HTMLElement").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    })?;
    let cfg = v8::Array::new(scope, 2);
    let ns = v8_str(scope, name);
    cfg.set_index(scope, 0, ns.into());
    cfg.set_index(scope, 1, base_ctor.into());
    let ctor_slot = alloc_patch_slot(scope, global, cfg.into());
    let (ctor, proto) = build_elem_sub_ctor(
        scope,
        global,
        name,
        base_ctor,
        cb_html_sub_ctor,
        Some(ctor_slot),
    )?;

    let tags_arr = v8::Array::new(scope, tags.len() as i32);
    for (i, &t) in tags.iter().enumerate() {
        let ts = v8_str(scope, t);
        tags_arr.set_index(scope, i as u32, ts.into());
    }
    let tags_slot = alloc_patch_slot(scope, global, tags_arr.into());
    if let Some(hi_fn) = make_native_fn(
        scope,
        cb_html_has_instance,
        "[Symbol.hasInstance]",
        1,
        Some(tags_slot),
    ) {
        let sym = v8::Symbol::get_has_instance(scope);
        let mut hd = PropertyDescriptor::new_from_value_writable(hi_fn.into(), false);
        hd.set_enumerable(false);
        hd.set_configurable(true);
        let ctor_obj: Local<v8::Object> = ctor.into();
        let _ = ctor_obj.define_property(scope, sym.into(), &hd);
    }

    if let Some(attrs) = attrs_val {
        for i in 0..attrs.length() {
            if let Some(ent) = attrs.get_index(scope, i) {
                install_attr_entry(scope, global, proto, ent);
            }
        }
    }

    if let Some(tag_map) =
        get_prop(scope, global, "_tagInterfaces").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        for &t in tags {
            let tk = v8_str(scope, t);
            let _ = tag_map.set(scope, tk.into(), ctor.into());
        }
    }
    Some((ctor, proto))
}

unsafe extern "C" fn cb_html_interface_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let name = args
        .get(0)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let mut tags_vec = Vec::new();
    if let Ok(ta) = Local::<v8::Array>::try_from(args.get(1)) {
        for i in 0..ta.length() {
            if let Some(ts) = ta.get_index(scope, i).and_then(|v| v.to_string(scope)) {
                tags_vec.push(ts.to_rust_string_lossy(scope));
            }
        }
    }
    let tag_refs: Vec<&str> = tags_vec.iter().map(String::as_str).collect();
    let attrs = Local::<v8::Array>::try_from(args.get(2)).ok();
    let base = Local::<v8::Function>::try_from(args.get(3)).ok();
    if let Some((ctor, _)) = html_interface_impl(scope, global, &name, &tag_refs, attrs, base) {
        rv.set(ctor.into());
    }
}

// ---------- URL / src / sheet / template / slot / dialog callbacks ----------

fn elem_base_url<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(od) =
        get_prop(scope, this, "ownerDocument").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_prop(scope, od, "_iframeEl").is_some_and(|v| !v.is_undefined()) {
            if let Some(bu) = get_prop(scope, od, "baseURI").filter(|v| v.is_string()) {
                return bu;
            }
        }
    }
    call_global(scope, global, "_anchorBase", &[]).unwrap_or_else(|| v8_str(scope, "").into())
}

pub(crate) unsafe extern "C" fn cb_resolved_href_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(raw) = el_get_attr(scope, this, "href") else {
        rv.set(v8_str(scope, "").into());
        return;
    };
    let global = scope.get_current_context().global(scope);
    let utf8 = call_global(scope, global, "_docIsUtf8", &[])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if !utf8 {
        if let Some(uo) = call_global(scope, global, "_elemHrefURL", &[this.into()])
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(hv) = get_prop(scope, uo, "href") {
                rv.set(hv);
                return;
            }
        }
        rv.set(v8_str(scope, &raw).into());
        return;
    }
    let base = elem_base_url(scope, global, this);
    let raw_v = v8_str(scope, &raw);
    if let Some(res) = call_global(scope, global, "_urlResolveOp", &[raw_v.into(), base])
        .filter(|v| !v.is_null_or_undefined())
    {
        rv.set(res);
    } else {
        rv.set(raw_v.into());
    }
}

pub(crate) unsafe extern "C" fn cb_resolved_src_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(raw) = el_get_attr(scope, this, "src") else {
        rv.set(v8_str(scope, "").into());
        return;
    };
    let global = scope.get_current_context().global(scope);
    let base = elem_base_url(scope, global, this);
    let raw_v = v8_str(scope, &raw);
    if let Some(res) = call_global(scope, global, "_urlResolveOp", &[raw_v.into(), base])
        .filter(|v| !v.is_null_or_undefined())
    {
        rv.set(res);
    } else {
        rv.set(raw_v.into());
    }
}

unsafe extern "C" fn cb_simple_attr_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ak) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_d2::set_element_attr_native(scope, global, this, ak, args.get(0));
}

const ANCHOR_PARTS: [&str; 10] = [
    "protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash",
    "origin",
];

unsafe extern "C" fn cb_anchor_part_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let key = ANCHOR_PARTS[idx];
    let global = scope.get_current_context().global(scope);
    if let Some(uo) = call_global(scope, global, "_elemHrefURL", &[args.this().into()])
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(pv) = get_prop(scope, uo, key) {
            rv.set(pv);
            return;
        }
    }
    rv.set(v8_str(scope, if idx == 0 { ":" } else { "" }).into());
}

unsafe extern "C" fn cb_anchor_part_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let pk = v8_str(scope, ANCHOR_PARTS[idx]);
    let global = scope.get_current_context().global(scope);
    let _ = call_global(
        scope,
        global,
        "_setElemHrefPart",
        &[args.this().into(), pk.into(), args.get(0)],
    );
}

unsafe extern "C" fn cb_img_src_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let v = args.get(0);
    let sk = v8_str(scope, "src");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_d2::set_element_attr_native(scope, global, this, sk.into(), v);
    if v.boolean_value(scope) {
        if let Some(wm) = get_prop(scope, global, "__diting_imgState")
            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
        {
            let has = call_method(scope, wm, "has", &[this.into()])
                .map(|x| x.boolean_value(scope))
                .unwrap_or(false);
            if !has {
                let _ = call_global(scope, global, "__diting_attachImgState", &[this.into()]);
            }
        }
    }
}

unsafe extern "C" fn cb_media_src_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let v = args.get(0);
    let sk = v8_str(scope, "src");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_d2::set_element_attr_native(scope, global, this, sk.into(), v);
    if v.is_string() {
        let s = v.to_rust_string_lossy(scope);
        if s.starts_with("blob:") {
            if let Some(ms) = get_prop(scope, global, "__mediaSources")
                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                .and_then(|m| get_prop(scope, m, &s))
                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
            {
                let _ = call_method(scope, ms, "_attachToElement", &[this.into()]);
            }
        }
    }
}

unsafe extern "C" fn cb_script_src_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let v = args.get(0);
    let sk = v8_str(scope, "src");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_d2::set_element_attr_native(scope, global, this, sk.into(), v);
    if v.boolean_value(scope)
        && get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
    {
        v8::tc_scope!(let tc, scope);
        let _ = call_global(tc, global, "__prepareInsertedScript", &[this.into()]);
    }
}

pub(crate) unsafe extern "C" fn cb_elem_sheet_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(sh) = call_global(scope, global, "_elementSheet", &[args.this().into()]) {
        rv.set(sh);
    }
}

unsafe extern "C" fn cb_template_content_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let cmd = v8_str(scope, "template_contents");
    let nid_in = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
    let nid_opt = call_global(scope, global, "_dom", &[cmd.into(), nid_in])
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan() && *n >= 0.0);
    if let Some(nid_f) = nid_opt {
        let nid_v = v8::Number::new(scope, nid_f);
        if let Some(cache) =
            get_prop(scope, global, "_cache").and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let hit = cache
                .get(scope, nid_v.into())
                .filter(|v| !v.is_undefined())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let content = match hit {
                Some(c) => c,
                None => {
                    let Some(df_ctor) = get_prop(scope, global, "DocumentFragment")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    else {
                        return;
                    };
                    let mint = get_prop(scope, global, "__diting_ctorMint")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let Some(c) = df_ctor.new_instance(scope, &[mint, nid_v.into()]) else {
                        return;
                    };
                    let _ = cache.set(scope, nid_v.into(), c.into());
                    c
                }
            };
            set_str(scope, content, "_fragmentContext", "template");
            rv.set(content.into());
            return;
        }
    }
    if let Some(tc) = get_prop(scope, this, "_templateContent")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        rv.set(tc);
        return;
    }
    if let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(frag) = call_method(scope, doc, "createDocumentFragment", &[]) {
            def_own_hidden(scope, this, "_templateContent", frag);
            rv.set(frag);
        }
    }
}

fn slot_walk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
    flatten: bool,
    seen: Local<'_, v8::Set>,
    out: &mut Vec<Local<'s, v8::Object>>,
) {
    if seen.has(scope, el.into()).unwrap_or(false) {
        return;
    }
    let _ = seen.add(scope, el.into());
    let cmd = v8_str(scope, "assigned_nodes");
    let nid = get_prop(scope, el, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
    let raw = call_global(scope, global, "_domParse", &[cmd.into(), nid]);
    let mut kid_nids: Vec<Local<v8::Value>> = Vec::new();
    match raw {
        None => {}
        Some(v) if v.is_null_or_undefined() => {}
        Some(v) => {
            if let Ok(arr) = Local::<v8::Array>::try_from(v) {
                if arr.length() > 0 {
                    for i in 0..arr.length() {
                        if let Some(kv) = arr.get_index(scope, i) {
                            kid_nids.push(kv);
                        }
                    }
                } else if flatten {
                    if let Some(cn) = get_prop(scope, el, "childNodes")
                        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                    {
                        let len = get_prop(scope, cn, "length")
                            .and_then(|x| x.uint32_value(scope))
                            .unwrap_or(0);
                        for i in 0..len {
                            if let Some(co) = cn
                                .get_index(scope, i)
                                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                            {
                                if let Some(kn) = get_prop(scope, co, "_nid") {
                                    kid_nids.push(kn);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    for kn in kid_nids {
        let Some(w) = call_global(scope, global, "_wrap", &[kn])
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let is_slot = flatten
            && get_prop(scope, w, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
            && get_prop(scope, w, "localName")
                .and_then(|v| v.to_string(scope))
                .is_some_and(|s| s.to_rust_string_lossy(scope) == "slot");
        if is_slot {
            slot_walk(scope, global, w, flatten, seen, out);
        } else {
            out.push(w);
        }
    }
}

unsafe extern "C" fn cb_slot_assigned_nodes(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let flatten = Local::<v8::Object>::try_from(args.get(0))
        .ok()
        .and_then(|o| get_prop(scope, o, "flatten"))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let global = scope.get_current_context().global(scope);
    let seen = v8::Set::new(scope);
    let mut out = Vec::new();
    slot_walk(scope, global, args.this(), flatten, seen, &mut out);
    let arr = v8::Array::new(scope, out.len() as i32);
    for (i, n) in out.into_iter().enumerate() {
        arr.set_index(scope, i as u32, n.into());
    }
    rv.set(arr.into());
}

unsafe extern "C" fn cb_slot_assigned_elements(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.data().int32_value(scope) == Some(1) {
        // HTMLSlotElement.prototype.assign(...nodes)
        let global = scope.get_current_context().global(scope);
        let this = args.this();
        let is_slot = get_prop(scope, this, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "slot");
        if !is_slot {
            svg_throw_type(scope, "Illegal invocation");
            return;
        }
        let mut nids = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            let arg = args.get(i);
            let valid_nid = Local::<v8::Object>::try_from(arg).ok().and_then(|o| {
                let nt = get_prop(scope, o, "nodeType").and_then(|v| v.int32_value(scope))?;
                if nt == 1 || nt == 3 {
                    get_prop(scope, o, "_nid").and_then(|v| v.uint32_value(scope))
                } else {
                    None
                }
            });
            let Some(nid) = valid_nid else {
                svg_throw_type(
                    scope,
                    "Failed to execute 'assign' on 'HTMLSlotElement': parameter is not of type '(Element or Text)'.",
                );
                return;
            };
            nids.push(nid.to_string());
        }
        let Some(slot_nid) = get_prop(scope, this, "_nid") else {
            return;
        };
        let cmd = v8_str(scope, "assign_manual_slot");
        let csv = v8_str(scope, &nids.join(","));
        if let Some(changed) = call_global(
            scope,
            global,
            "_domParse",
            &[cmd.into(), slot_nid, csv.into()],
        ) {
            super::domcore_sub_d2::enqueue_slotchange_nids(scope, global, changed);
        }
        return;
    }
    let Some(nodes) = call_method(scope, args.this(), "assignedNodes", &[args.get(0)])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let mut els = Vec::new();
    for i in 0..nodes.length() {
        if let Some(no) = nodes
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if get_prop(scope, no, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1) {
                els.push(no);
            }
        }
    }
    let arr = v8::Array::new(scope, els.len() as i32);
    for (i, e) in els.into_iter().enumerate() {
        arr.set_index(scope, i as u32, e.into());
    }
    rv.set(arr.into());
}

unsafe extern "C" fn cb_text_content_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(v) = get_prop(scope, args.this(), "textContent") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_text_content_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    set_prop(scope, args.this(), "textContent", args.get(0));
}

// ---------- Core HTML elements installer ------------------------------------

pub(crate) fn mint_and_bind<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    tags: &[&str],
    attrs: Option<Local<'_, v8::Array>>,
    base: Option<Local<'_, v8::Function>>,
) -> Option<(Local<'s, v8::Function>, Local<'s, v8::Object>)> {
    let (ctor, proto) = html_interface_impl(scope, global, name, tags, attrs, base)?;
    set_prop(scope, global, name, ctor.into());
    Some((ctor, proto))
}

pub(crate) fn install_htmlelem_core(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some((elem_ctor, _)) = svg_proto(scope, global, "Element") else {
        return;
    };
    let Some((html_ctor, _)) = build_elem_sub_ctor(
        scope,
        global,
        "HTMLElement",
        elem_ctor,
        cb_htmlelement_ctor,
        None,
    ) else {
        return;
    };
    set_prop(scope, global, "HTMLElement", html_ctor.into());

    if let Some(hi_fn) = make_native_fn(scope, cb_html_interface_fn, "_htmlInterface", 4, None) {
        install_hidden_val(scope, global, "__diting_htmlInterface", hi_fn.into());
        push_hide_list(scope, global, "__diting_htmlInterface");
    }

    let align_arr = v8::Array::new(scope, 1);
    let align_s = v8_str(scope, "align");
    align_arr.set_index(scope, 0, align_s.into());
    let _ = mint_and_bind(
        scope,
        global,
        "HTMLDivElement",
        &["div"],
        Some(align_arr),
        None,
    );
    let _ = mint_and_bind(scope, global, "HTMLSpanElement", &["span"], None, None);
    let _ = mint_and_bind(
        scope,
        global,
        "HTMLParagraphElement",
        &["p"],
        Some(align_arr),
        None,
    );

    let href_slot = {
        let hs = v8_str(scope, "href");
        alloc_patch_slot(scope, global, hs.into())
    };
    if let Some((_, a_proto)) =
        mint_and_bind(scope, global, "HTMLAnchorElement", &["a"], None, None)
    {
        svg_dacc(
            scope,
            a_proto,
            "href",
            cb_resolved_href_get,
            Some(cb_simple_attr_set),
            Some(href_slot),
        );
        for (i, part) in ANCHOR_PARTS.iter().enumerate() {
            let iv = v8::Integer::new(scope, i as i32);
            let setter = if *part == "origin" {
                None
            } else {
                Some(cb_anchor_part_set as RawCb)
            };
            svg_dacc(
                scope,
                a_proto,
                part,
                cb_anchor_part_get,
                setter,
                Some(iv.into()),
            );
        }
    }

    let name_arr = v8::Array::new(scope, 1);
    let name_s = v8_str(scope, "name");
    name_arr.set_index(scope, 0, name_s.into());
    if let Some((_, img_proto)) = mint_and_bind(
        scope,
        global,
        "HTMLImageElement",
        &["img"],
        Some(name_arr),
        None,
    ) {
        svg_dacc(
            scope,
            img_proto,
            "src",
            cb_resolved_src_get,
            Some(cb_img_src_set),
            None,
        );
    }

    // HTMLUnknownElement (extends HTMLElement, no tag hasInstance)
    {
        let unk_cfg = v8::Array::new(scope, 2);
        let un = v8_str(scope, "HTMLUnknownElement");
        unk_cfg.set_index(scope, 0, un.into());
        unk_cfg.set_index(scope, 1, html_ctor.into());
        let uslot = alloc_patch_slot(scope, global, unk_cfg.into());
        if let Some((uc, _)) = build_elem_sub_ctor(
            scope,
            global,
            "HTMLUnknownElement",
            html_ctor,
            cb_html_sub_ctor,
            Some(uslot),
        ) {
            set_prop(scope, global, "HTMLUnknownElement", uc.into());
        }
    }

    // HTMLFormElement + _formNamedProxy + _loadIframeSrc + HTMLIFrameElement
    super::htmlelem_form_iframe_d2::install_form_and_iframe(scope, global);

    let _ = mint_and_bind(scope, global, "HTMLCanvasElement", &["canvas"], None, None);

    // HTMLMediaElement (abstract: no tag Symbol.hasInstance)
    let media_ctor = {
        let m_cfg = v8::Array::new(scope, 2);
        let mn = v8_str(scope, "HTMLMediaElement");
        m_cfg.set_index(scope, 0, mn.into());
        m_cfg.set_index(scope, 1, html_ctor.into());
        let mslot = alloc_patch_slot(scope, global, m_cfg.into());
        build_elem_sub_ctor(
            scope,
            global,
            "HTMLMediaElement",
            html_ctor,
            cb_html_sub_ctor,
            Some(mslot),
        )
        .map(|(mc, mp)| {
            set_prop(scope, global, "HTMLMediaElement", mc.into());
            svg_dacc(
                scope,
                mp,
                "src",
                cb_resolved_src_get,
                Some(cb_media_src_set),
                None,
            );
            mc
        })
    };
    let _ = mint_and_bind(
        scope,
        global,
        "HTMLVideoElement",
        &["video"],
        None,
        media_ctor,
    );
    let _ = mint_and_bind(
        scope,
        global,
        "HTMLAudioElement",
        &["audio"],
        None,
        media_ctor,
    );

    if let Some((_, sc_proto)) =
        mint_and_bind(scope, global, "HTMLScriptElement", &["script"], None, None)
    {
        svg_dacc(
            scope,
            sc_proto,
            "src",
            cb_resolved_src_get,
            Some(cb_script_src_set),
            None,
        );
    }
    if let Some((_, st_proto)) =
        mint_and_bind(scope, global, "HTMLStyleElement", &["style"], None, None)
    {
        svg_dacc(scope, st_proto, "sheet", cb_elem_sheet_get, None, None);
    }
    if let Some((_, lk_proto)) =
        mint_and_bind(scope, global, "HTMLLinkElement", &["link"], None, None)
    {
        svg_dacc(
            scope,
            lk_proto,
            "href",
            cb_resolved_href_get,
            Some(cb_simple_attr_set),
            Some(href_slot),
        );
        svg_dacc(scope, lk_proto, "sheet", cb_elem_sheet_get, None, None);
    }

    let _ = mint_and_bind(scope, global, "HTMLMetaElement", &["meta"], None, None);
    let _ = mint_and_bind(scope, global, "HTMLHeadElement", &["head"], None, None);

    {
        let body_attrs = v8::Array::new(scope, 6);
        let bg = v8_str(scope, "background");
        body_attrs.set_index(scope, 0, bg.into());
        for (i, n) in ["text", "link", "vLink", "aLink", "bgColor"]
            .iter()
            .enumerate()
        {
            let o = v8::Object::new(scope);
            set_str(scope, o, "name", n);
            set_bool(scope, o, "nullEmpty", true);
            body_attrs.set_index(scope, (i + 1) as u32, o.into());
        }
        let _ = mint_and_bind(
            scope,
            global,
            "HTMLBodyElement",
            &["body"],
            Some(body_attrs),
            None,
        );
    }

    for (iname, t) in [
        ("HTMLHtmlElement", "html"),
        ("HTMLBRElement", "br"),
        ("HTMLHRElement", "hr"),
        ("HTMLUListElement", "ul"),
        ("HTMLOListElement", "ol"),
        ("HTMLLIElement", "li"),
        ("HTMLPreElement", "pre"),
    ] {
        let _ = mint_and_bind(scope, global, iname, &[t], None, None);
    }
    let _ = mint_and_bind(
        scope,
        global,
        "HTMLHeadingElement",
        &["h1", "h2", "h3", "h4", "h5", "h6"],
        Some(align_arr),
        None,
    );

    if let Some((_, tp_proto)) = mint_and_bind(
        scope,
        global,
        "HTMLTemplateElement",
        &["template"],
        None,
        None,
    ) {
        svg_dacc(
            scope,
            tp_proto,
            "content",
            cb_template_content_get,
            None,
            None,
        );
    }

    if let Some((_, sl_proto)) =
        mint_and_bind(scope, global, "HTMLSlotElement", &["slot"], None, None)
    {
        svg_dmth(
            scope,
            sl_proto,
            "assignedNodes",
            1,
            cb_slot_assigned_nodes,
            None,
        );
        svg_dmth(
            scope,
            sl_proto,
            "assignedElements",
            0,
            cb_slot_assigned_elements,
            None,
        );
        let assign_tag = v8::Integer::new(scope, 1);
        svg_dmth(
            scope,
            sl_proto,
            "assign",
            0,
            cb_slot_assigned_elements,
            Some(assign_tag.into()),
        );
    }

    for iname in ["HTMLScriptElement", "HTMLAnchorElement"] {
        if let Some((_, p)) = svg_proto(scope, global, iname) {
            svg_dacc(
                scope,
                p,
                "text",
                cb_text_content_get,
                Some(cb_text_content_set),
                None,
            );
        }
    }

    let _ = mint_and_bind(
        scope,
        global,
        "HTMLDetailsElement",
        &["details"],
        None,
        None,
    );
    super::htmlelem_svg_canvas_d2::install_html_dialog(scope, global);
}
