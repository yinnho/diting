//! Phase D1h: Plugin/MimeType/PluginArray/MimeTypeArray and PDF persona.
//!
//! Replaces `plugins.js`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{collect_iterable, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, define_method_on, new_wm, read_patch_slot};

pub(crate) fn plugins_d1h_external_refs() -> [RawCb; 26] {
    [
        cb_plugin_ctor,
        cb_plugin_name_get,
        cb_plugin_filename_get,
        cb_plugin_desc_get,
        cb_plugin_length_get,
        cb_plugin_item,
        cb_plugin_named_item,
        cb_mime_ctor,
        cb_mime_type_get,
        cb_mime_desc_get,
        cb_mime_suffixes_get,
        cb_mime_enabled_get,
        cb_plugin_arr_ctor,
        cb_plugin_arr_length_get,
        cb_plugin_arr_item,
        cb_plugin_arr_named_item,
        cb_plugin_arr_refresh,
        cb_mime_arr_ctor,
        cb_mime_arr_length_get,
        cb_mime_arr_item,
        cb_mime_arr_named_item,
        cb_build_pdf_persona,
        cb_plugins_inst_get,
        cb_plugins_inst_set,
        cb_mimes_inst_get,
        cb_mimes_inst_set,
    ]
}

fn read_slot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Object>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn define_hidden_live_accessor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    get_cb: RawCb,
    set_cb: RawCb,
    data: Local<'s, v8::Value>,
) {
    let k = v8_str(scope, name);
    if global.has_own_property(scope, k.into()).unwrap_or(false) {
        return;
    }
    let g = mk_fn(scope, get_cb, &format!("get {name}"), 0, data);
    let s = mk_fn(scope, set_cb, &format!("set {name}"), 1, data);
    let mut desc = v8::PropertyDescriptor::new_from_get_set(g.into(), s.into());
    desc.set_enumerable(false);
    desc.set_configurable(true);
    let _ = global.define_property(scope, k.into(), &desc);
    if let Some(hl) = get_prop(scope, global, "__diting_hide_list")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let idx = hl.length();
        hl.set_index(scope, idx, k.into());
    }
}

fn def_data_prop(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
    enumerable: bool,
) {
    let k = v8_str(scope, name);
    let mut d = v8::PropertyDescriptor::new_from_value_writable(val, true);
    d.set_enumerable(enumerable);
    d.set_configurable(true);
    let _ = obj.define_property(scope, k.into(), &d);
}

fn set_to_string_tag_data(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    tag: &str,
) {
    let sym = v8::Symbol::get_to_string_tag(scope);
    let tv = v8_str(scope, tag);
    let _ = proto.set(scope, sym.into(), tv.into());
}

// ============================================================================
// 1. plugins.js
// ============================================================================

unsafe extern "C" fn cb_plugin_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(wm) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let this = args.this();
    let st = v8::Object::new(scope);
    set_prop(scope, st, "name", args.get(0));
    set_prop(scope, st, "filename", args.get(1));
    set_prop(scope, st, "description", args.get(2));
    let mut n: u32 = 0;
    let mimes_arg = args.get(3);
    if !mimes_arg.is_null_or_undefined() && mimes_arg.boolean_value(scope) {
        if let Some(items) = collect_iterable(scope, mimes_arg) {
            for m in items {
                def_data_prop(scope, this, &n.to_string(), m, true);
                n += 1;
                if let Ok(mo) = Local::<v8::Object>::try_from(m) {
                    if let Some(tv) = get_prop(scope, mo, "type")
                        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                    {
                        let ts = tv.to_rust_string_lossy(scope);
                        def_data_prop(scope, this, &ts, m, false);
                    }
                }
            }
        }
    }
    let lv = v8::Integer::new_from_unsigned(scope, n);
    set_prop(scope, st, "length", lv.into());
    wm_set(scope, wm, this.into(), st.into());
}

fn read_wm_prop(info: *const FunctionCallbackInfo, prop: &str) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(val) = read_slot_obj(scope, global, slot)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|st| get_prop(scope, st, prop))
    {
        ReturnValue::from_function_callback_info(info).set(val);
    }
}

unsafe extern "C" fn cb_plugin_name_get(info: *const FunctionCallbackInfo) {
    read_wm_prop(info, "name");
}
unsafe extern "C" fn cb_plugin_filename_get(info: *const FunctionCallbackInfo) {
    read_wm_prop(info, "filename");
}
unsafe extern "C" fn cb_plugin_desc_get(info: *const FunctionCallbackInfo) {
    read_wm_prop(info, "description");
}
unsafe extern "C" fn cb_plugin_length_get(info: *const FunctionCallbackInfo) {
    read_wm_prop(info, "length");
}

unsafe extern "C" fn cb_plugin_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(idx) = args.get(0).uint32_value(scope) else {
        return;
    };
    let out = args
        .this()
        .get_index(scope, idx)
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(out);
}

unsafe extern "C" fn cb_plugin_named_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let needle = args.get(0);
    let len = get_prop(scope, this, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..len {
        if let Some(item) = this
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(tv) = get_prop(scope, item, "type") {
                if tv.strict_equals(needle) {
                    ReturnValue::from_function_callback_info(info).set(item.into());
                    return;
                }
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

unsafe extern "C" fn cb_mime_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(wm) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let st = v8::Object::new(scope);
    set_prop(scope, st, "type", args.get(0));
    set_prop(scope, st, "description", args.get(1));
    set_prop(scope, st, "suffixes", args.get(2));
    set_prop(scope, st, "enabledPlugin", args.get(3));
    wm_set(scope, wm, args.this().into(), st.into());
}

unsafe extern "C" fn cb_mime_type_get(info: *const FunctionCallbackInfo) {
    read_wm_prop(info, "type");
}
unsafe extern "C" fn cb_mime_desc_get(info: *const FunctionCallbackInfo) {
    read_wm_prop(info, "description");
}
unsafe extern "C" fn cb_mime_suffixes_get(info: *const FunctionCallbackInfo) {
    read_wm_prop(info, "suffixes");
}
unsafe extern "C" fn cb_mime_enabled_get(info: *const FunctionCallbackInfo) {
    read_wm_prop(info, "enabledPlugin");
}

fn init_named_array_ctor(info: *const FunctionCallbackInfo, key_prop: &str) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(wm) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let this = args.this();
    let n = args.length();
    let arr = v8::Array::new(scope, n);
    for i in 0..n {
        let item = args.get(i);
        arr.set_index(scope, i as u32, item);
        def_data_prop(scope, this, &i.to_string(), item, true);
    }
    for i in 0..n {
        let item = args.get(i);
        if let Ok(obj) = Local::<v8::Object>::try_from(item) {
            if let Some(kv) = get_prop(scope, obj, key_prop) {
                let ks = kv.to_rust_string_lossy(scope);
                let k_v8 = v8_str(scope, &ks);
                if !this.has_own_property(scope, k_v8.into()).unwrap_or(false) {
                    def_data_prop(scope, this, &ks, item, false);
                }
            }
        }
    }
    wm_set(scope, wm, this.into(), arr.into());
}

unsafe extern "C" fn cb_plugin_arr_ctor(info: *const FunctionCallbackInfo) {
    init_named_array_ctor(info, "name");
}
unsafe extern "C" fn cb_mime_arr_ctor(info: *const FunctionCallbackInfo) {
    init_named_array_ctor(info, "type");
}

fn arr_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let len = read_slot_obj(scope, global, slot)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .map(|a| a.length())
        .unwrap_or(0);
    ReturnValue::from_function_callback_info(info)
        .set(v8::Integer::new_from_unsigned(scope, len).into());
}

unsafe extern "C" fn cb_plugin_arr_length_get(info: *const FunctionCallbackInfo) {
    arr_length_get(info);
}
unsafe extern "C" fn cb_mime_arr_length_get(info: *const FunctionCallbackInfo) {
    arr_length_get(info);
}

unsafe extern "C" fn cb_plugin_arr_item(info: *const FunctionCallbackInfo) {
    cb_plugin_item(info);
}
unsafe extern "C" fn cb_mime_arr_item(info: *const FunctionCallbackInfo) {
    cb_plugin_item(info);
}

fn arr_named_item(info: *const FunctionCallbackInfo, key_prop: &str) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let needle = args.get(0);
    if let Some(arr) = read_slot_obj(scope, global, slot)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..arr.length() {
            if let Some(item) = arr
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(kv) = get_prop(scope, item, key_prop) {
                    if kv.strict_equals(needle) {
                        ReturnValue::from_function_callback_info(info).set(item.into());
                        return;
                    }
                }
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

unsafe extern "C" fn cb_plugin_arr_named_item(info: *const FunctionCallbackInfo) {
    arr_named_item(info, "name");
}
unsafe extern "C" fn cb_mime_arr_named_item(info: *const FunctionCallbackInfo) {
    arr_named_item(info, "type");
}
unsafe extern "C" fn cb_plugin_arr_refresh(_info: *const FunctionCallbackInfo) {}

unsafe extern "C" fn cb_build_pdf_persona(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    if let Some(p) = get_prop(scope, state, "plugins") {
        if !p.is_null_or_undefined() && p.boolean_value(scope) {
            return;
        }
    }
    let Some(mt_ctor) =
        get_prop(scope, global, "MimeType").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(mta_ctor) = get_prop(scope, global, "MimeTypeArray")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(pl_ctor) =
        get_prop(scope, global, "Plugin").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(pla_ctor) = get_prop(scope, global, "PluginArray")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let desc = v8_str(scope, "Portable Document Format");
    let suf = v8_str(scope, "pdf");
    let null_v = v8::null(scope);
    let t1 = v8_str(scope, "application/pdf");
    let t2 = v8_str(scope, "text/pdf");
    let Some(mt_app) =
        mt_ctor.new_instance(scope, &[t1.into(), desc.into(), suf.into(), null_v.into()])
    else {
        return;
    };
    let Some(mt_text) =
        mt_ctor.new_instance(scope, &[t2.into(), desc.into(), suf.into(), null_v.into()])
    else {
        return;
    };
    let Some(mimes_inst) = mta_ctor.new_instance(scope, &[mt_app.into(), mt_text.into()]) else {
        return;
    };
    let members = v8::Array::new(scope, 2);
    members.set_index(scope, 0, mt_app.into());
    members.set_index(scope, 1, mt_text.into());
    let fname = v8_str(scope, "internal-pdf-viewer");
    let mut plugins_vec: Vec<Local<v8::Value>> = Vec::with_capacity(5);
    for pname in [
        "PDF Viewer",
        "Chrome PDF Viewer",
        "Chromium PDF Viewer",
        "Microsoft Edge PDF Viewer",
        "WebKit built-in PDF",
    ] {
        let pn = v8_str(scope, pname);
        if let Some(p) = pl_ctor.new_instance(
            scope,
            &[pn.into(), fname.into(), desc.into(), members.into()],
        ) {
            plugins_vec.push(p.into());
        }
    }
    let Some(plugins_inst) = pla_ctor.new_instance(scope, &plugins_vec) else {
        return;
    };
    if let (Some(mime_wm), Some(p0)) = (
        get_prop(scope, state, "mimeWm").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        plugins_inst.get_index(scope, 0),
    ) {
        for mt in [mt_app, mt_text] {
            if let Some(st) = wm_get(scope, mime_wm, mt.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                set_prop(scope, st, "enabledPlugin", p0);
            }
        }
    }
    set_prop(scope, state, "mimes", mimes_inst.into());
    set_prop(scope, state, "plugins", plugins_inst.into());
}

unsafe extern "C" fn cb_plugins_inst_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let out = read_slot_obj(scope, global, slot)
        .and_then(|st| get_prop(scope, st, "plugins"))
        .unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(out);
}
unsafe extern "C" fn cb_plugins_inst_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(st) = read_slot_obj(scope, global, slot) {
        set_prop(scope, st, "plugins", args.get(0));
    }
}
unsafe extern "C" fn cb_mimes_inst_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let out = read_slot_obj(scope, global, slot)
        .and_then(|st| get_prop(scope, st, "mimes"))
        .unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(out);
}
unsafe extern "C" fn cb_mimes_inst_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(st) = read_slot_obj(scope, global, slot) {
        set_prop(scope, st, "mimes", args.get(0));
    }
}

pub fn install_plugins(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(plugin_wm) = new_wm(scope, global) else {
        return;
    };
    let Some(mime_wm) = new_wm(scope, global) else {
        return;
    };
    let Some(plugin_arr_wm) = new_wm(scope, global) else {
        return;
    };
    let Some(mime_arr_wm) = new_wm(scope, global) else {
        return;
    };

    let p_idx = alloc_patch_slot(scope, global, plugin_wm.into());
    let m_idx = alloc_patch_slot(scope, global, mime_wm.into());
    let pa_idx = alloc_patch_slot(scope, global, plugin_arr_wm.into());
    let ma_idx = alloc_patch_slot(scope, global, mime_arr_wm.into());
    let p_v: Local<v8::Value> = v8::Integer::new(scope, p_idx).into();
    let m_v: Local<v8::Value> = v8::Integer::new(scope, m_idx).into();
    let pa_v: Local<v8::Value> = v8::Integer::new(scope, pa_idx).into();
    let ma_v: Local<v8::Value> = v8::Integer::new(scope, ma_idx).into();

    // Plugin
    let plugin_ctor = mk_ctor(scope, cb_plugin_ctor, "Plugin", 4, p_v);
    if let Some(pr) = get_prop(scope, plugin_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_acc_data(scope, pr, "name", cb_plugin_name_get, None, Some(p_v));
        def_acc_data(
            scope,
            pr,
            "filename",
            cb_plugin_filename_get,
            None,
            Some(p_v),
        );
        def_acc_data(
            scope,
            pr,
            "description",
            cb_plugin_desc_get,
            None,
            Some(p_v),
        );
        def_acc_data(scope, pr, "length", cb_plugin_length_get, None, Some(p_v));
        define_method_on(scope, pr, "item", cb_plugin_item, 1, None);
        define_method_on(scope, pr, "namedItem", cb_plugin_named_item, 1, None);
        set_to_string_tag_data(scope, pr, "Plugin");
    }
    set_prop(scope, global, "Plugin", plugin_ctor.into());

    // MimeType
    let mime_ctor = mk_ctor(scope, cb_mime_ctor, "MimeType", 4, m_v);
    if let Some(pr) = get_prop(scope, mime_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_acc_data(scope, pr, "type", cb_mime_type_get, None, Some(m_v));
        def_acc_data(scope, pr, "description", cb_mime_desc_get, None, Some(m_v));
        def_acc_data(scope, pr, "suffixes", cb_mime_suffixes_get, None, Some(m_v));
        def_acc_data(
            scope,
            pr,
            "enabledPlugin",
            cb_mime_enabled_get,
            None,
            Some(m_v),
        );
        set_to_string_tag_data(scope, pr, "MimeType");
    }
    set_prop(scope, global, "MimeType", mime_ctor.into());

    // PluginArray
    let pa_ctor = mk_ctor(scope, cb_plugin_arr_ctor, "PluginArray", 0, pa_v);
    if let Some(pr) = get_prop(scope, pa_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_acc_data(
            scope,
            pr,
            "length",
            cb_plugin_arr_length_get,
            None,
            Some(pa_v),
        );
        define_method_on(scope, pr, "item", cb_plugin_arr_item, 1, None);
        define_method_on(
            scope,
            pr,
            "namedItem",
            cb_plugin_arr_named_item,
            1,
            Some(pa_v),
        );
        define_method_on(scope, pr, "refresh", cb_plugin_arr_refresh, 0, None);
        set_to_string_tag_data(scope, pr, "PluginArray");
    }
    set_prop(scope, global, "PluginArray", pa_ctor.into());

    // MimeTypeArray
    let ma_ctor = mk_ctor(scope, cb_mime_arr_ctor, "MimeTypeArray", 0, ma_v);
    if let Some(pr) = get_prop(scope, ma_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_acc_data(
            scope,
            pr,
            "length",
            cb_mime_arr_length_get,
            None,
            Some(ma_v),
        );
        define_method_on(scope, pr, "item", cb_mime_arr_item, 1, None);
        define_method_on(
            scope,
            pr,
            "namedItem",
            cb_mime_arr_named_item,
            1,
            Some(ma_v),
        );
        set_to_string_tag_data(scope, pr, "MimeTypeArray");
    }
    set_prop(scope, global, "MimeTypeArray", ma_ctor.into());

    let state = v8::Object::new(scope);
    let null_v = v8::null(scope);
    set_prop(scope, state, "plugins", null_v.into());
    set_prop(scope, state, "mimes", null_v.into());
    set_prop(scope, state, "mimeWm", mime_wm.into());
    let state_idx = alloc_patch_slot(scope, global, state.into());
    let state_v: Local<v8::Value> = v8::Integer::new(scope, state_idx).into();

    let f_build = mk_fn(
        scope,
        cb_build_pdf_persona,
        "__ditingBuildPdfPersona",
        0,
        state_v,
    );
    install_hidden_val(scope, global, "__ditingBuildPdfPersona", f_build.into());
    define_hidden_live_accessor(
        scope,
        global,
        "_pluginsInst",
        cb_plugins_inst_get,
        cb_plugins_inst_set,
        state_v,
    );
    define_hidden_live_accessor(
        scope,
        global,
        "_mimeTypesInst",
        cb_mimes_inst_get,
        cb_mimes_inst_set,
        state_v,
    );
}
