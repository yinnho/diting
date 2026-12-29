//! Plugin/MimeType/PluginArray/MimeTypeArray and PDF persona.
//!
//! Replaces `plugins.js`.

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{self, Local};

use crate::webidl::core::v8_util::{
    as_arr, as_obj, define_hidden_live_accessor, idx_obj, pack_data, priv_get, priv_get_obj,
    priv_set, prop_obj, prop_u32, read_slot_obj, unpack_op, unpack_slot, webidl_cb,
};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{collect_iterable, get_prop, set_prop, v8_str};
use crate::webidl::window::tail_dom_canvas::{alloc_patch_slot, define_method_on};

const PRIV_PLUGIN: &[u8] = b"diting#plugin";
const PRIV_MIME: &[u8] = b"diting#mime";
const PRIV_PLUGIN_ARR: &[u8] = b"diting#plugin_arr";
const PRIV_MIME_ARR: &[u8] = b"diting#mime_arr";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_plugin_ctor, cb_wm_prop_get, cb_plugin_item, cb_plugin_named_item, cb_mime_ctor,
    cb_named_arr_ctor, cb_arr_length_get, cb_arr_named_item, cb_build_pdf_persona,
    cb_state_prop_get, cb_state_prop_set,
);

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

webidl_cb!(fn cb_plugin_ctor(scope, args) {
    let this = args.this();
    let st = v8::Object::new(scope);
    set_prop(scope, st, "name", args.get(0));
    set_prop(scope, st, "filename", args.get(1));
    set_prop(scope, st, "description", args.get(2));
    let mut n: u32 = 0;
    let mimes_arg = args.get(3);
    if !mimes_arg.is_null_or_undefined() && mimes_arg.boolean_value(scope)
        && let Some(items) = collect_iterable(scope, mimes_arg) {
            for m in items {
                def_data_prop(scope, this, &n.to_string(), m, true);
                n += 1;
                if let Some(mo) = as_obj(m)
                    && let Some(tv) = get_prop(scope, mo, "type")
                        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                    {
                        let ts = tv.to_rust_string_lossy(scope);
                        def_data_prop(scope, this, &ts, m, false);
                    }
            }
        }
    let lv = v8::Integer::new_from_unsigned(scope, n);
    set_prop(scope, st, "length", lv.into());
    priv_set(scope, this, PRIV_PLUGIN, st.into());
});

const PRIV_PROPS: &[(&[u8], &str)] = &[
    (PRIV_PLUGIN, "name"),
    (PRIV_PLUGIN, "filename"),
    (PRIV_PLUGIN, "description"),
    (PRIV_PLUGIN, "length"),
    (PRIV_MIME, "type"),
    (PRIV_MIME, "description"),
    (PRIV_MIME, "suffixes"),
    (PRIV_MIME, "enabledPlugin"),
];

webidl_cb!(fn cb_wm_prop_get(scope, args, mut rv) {
    let idx = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let Some(&(priv_k, prop)) = PRIV_PROPS.get(idx) else {
        return;
    };
    rv_opt(&mut rv, priv_get_obj(scope, args.this(), priv_k).and_then(|st| get_prop(scope, st, prop)));
});

webidl_cb!(fn cb_plugin_item(scope, args, mut rv) -> Option<()> {
    let idx = args.get(0).uint32_value(scope)?;
    let out = args
        .this()
        .get_index(scope, idx)
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(out);
});

webidl_cb!(fn cb_plugin_named_item(scope, args, mut rv) {
    let this = args.this();
    let needle = args.get(0);
    let len = prop_u32(scope, this, "length").unwrap_or(0);
    for i in 0..len {
        if let Some(item) = idx_obj(scope, this, i)
            && let Some(tv) = get_prop(scope, item, "type")
                && tv.strict_equals(needle) {
                    rv.set(item.into());
                    return;
                }
    }
    rv.set_null();
});

webidl_cb!(fn cb_mime_ctor(scope, args) {
    let st = v8::Object::new(scope);
    set_prop(scope, st, "type", args.get(0));
    set_prop(scope, st, "description", args.get(1));
    set_prop(scope, st, "suffixes", args.get(2));
    set_prop(scope, st, "enabledPlugin", args.get(3));
    priv_set(scope, args.this(), PRIV_MIME, st.into());
});

webidl_cb!(fn cb_named_arr_ctor(scope, args) {
    let is_mime = args.data().int32_value(scope).unwrap_or(0) != 0;
    let (priv_k, key_prop) = if is_mime {
        (PRIV_MIME_ARR, "type")
    } else {
        (PRIV_PLUGIN_ARR, "name")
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
        if let Some(obj) = as_obj(item)
            && let Some(kv) = get_prop(scope, obj, key_prop) {
                let ks = kv.to_rust_string_lossy(scope);
                let k_v8 = v8_str(scope, &ks);
                if !this.has_own_property(scope, k_v8.into()).unwrap_or(false) {
                    def_data_prop(scope, this, &ks, item, false);
                }
            }
    }
    priv_set(scope, this, priv_k, arr.into());
});

webidl_cb!(fn cb_arr_length_get(scope, args, mut rv) {
    let priv_k = if args.data().int32_value(scope).unwrap_or(0) != 0 {
        PRIV_MIME_ARR
    } else {
        PRIV_PLUGIN_ARR
    };
    let len = priv_get(scope, args.this(), priv_k)
        .and_then(as_arr)
        .map(|a| a.length())
        .unwrap_or(0);
    rv.set_uint32(len);
});

webidl_cb!(fn cb_arr_named_item(scope, args, mut rv) {
    let is_mime = args.data().int32_value(scope).unwrap_or(0) != 0;
    let (priv_k, key_prop) = if is_mime {
        (PRIV_MIME_ARR, "type")
    } else {
        (PRIV_PLUGIN_ARR, "name")
    };
    let needle = args.get(0);
    if let Some(arr) = priv_get(scope, args.this(), priv_k).and_then(as_arr) {
        for i in 0..arr.length() {
            if let Some(item) = idx_obj(scope, arr, i)
                && let Some(kv) = get_prop(scope, item, key_prop)
                    && kv.strict_equals(needle) {
                        rv.set(item.into());
                        return;
                    }
        }
    }
    rv.set_null();
});

fn populate_pdf_persona(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<'_, v8::Object>,
    pl_ctor: Local<'_, v8::Function>,
    mt_ctor: Local<'_, v8::Function>,
    pla_ctor: Local<'_, v8::Function>,
    mta_ctor: Local<'_, v8::Function>,
) -> Option<()> {
    let desc = v8_str(scope, "Portable Document Format");
    let suf = v8_str(scope, "pdf");
    let null_v = v8::null(scope);
    let t1 = v8_str(scope, "application/pdf");
    let t2 = v8_str(scope, "text/pdf");
    let mt_app =
        mt_ctor.new_instance(scope, &[t1.into(), desc.into(), suf.into(), null_v.into()])?;
    let mt_text =
        mt_ctor.new_instance(scope, &[t2.into(), desc.into(), suf.into(), null_v.into()])?;
    let mimes_inst = mta_ctor.new_instance(scope, &[mt_app.into(), mt_text.into()])?;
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
    let plugins_inst = pla_ctor.new_instance(scope, &plugins_vec)?;
    if let Some(p0) = plugins_inst.get_index(scope, 0) {
        for mt in [mt_app, mt_text] {
            if let Some(st) = priv_get_obj(scope, mt, PRIV_MIME) {
                set_prop(scope, st, "enabledPlugin", p0);
            }
        }
    }
    let empty_mimes = mta_ctor.new_instance(scope, &[])?;
    let empty_plugins = pla_ctor.new_instance(scope, &[])?;
    set_prop(scope, state, "desktop_mimes", mimes_inst.into());
    set_prop(scope, state, "desktop_plugins", plugins_inst.into());
    set_prop(scope, state, "mobile_mimes", empty_mimes.into());
    set_prop(scope, state, "mobile_plugins", empty_plugins.into());
    set_prop(scope, state, "mimes", mimes_inst.into());
    set_prop(scope, state, "plugins", plugins_inst.into());
    Some(())
}

webidl_cb!(fn cb_build_pdf_persona(scope, global, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let state = read_slot_obj(scope, global, slot)?;
    let ua_mobile = crate::webidl::perf::dom_ua::ua_is_mobile(
        &crate::webidl::perf::dom_ua::current_ua_string(scope),
    );
    let (pk, mk) = if ua_mobile {
        ("mobile_plugins", "mobile_mimes")
    } else {
        ("desktop_plugins", "desktop_mimes")
    };
    if let (Some(p), Some(m)) = (get_prop(scope, state, pk), get_prop(scope, state, mk)) {
        set_prop(scope, state, "plugins", p);
        set_prop(scope, state, "mimes", m);
    }
});

webidl_cb!(fn cb_state_prop_get(scope, global, args, mut rv) {
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let prop = if unpack_op(packed) == 0 { "plugins" } else { "mimes" };
    let out = read_slot_obj(scope, global, unpack_slot(packed))
        .and_then(|st| get_prop(scope, st, prop))
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(out);
});
webidl_cb!(fn cb_state_prop_set(scope, global, args) {
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let prop = if unpack_op(packed) == 0 { "plugins" } else { "mimes" };
    if let Some(st) = read_slot_obj(scope, global, unpack_slot(packed)) {
        set_prop(scope, st, prop, args.get(0));
    }
});

pub fn install_plugins(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    // Plugin
    let plugin_ctor = mk_ctor(scope, cb_plugin_ctor, "Plugin", 4, undef);
    if let Some(pr) = prop_obj(scope, plugin_ctor.into(), "prototype") {
        for (prop, idx) in [
            ("name", 0),
            ("filename", 1),
            ("description", 2),
            ("length", 3),
        ] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, idx).into();
            def_acc_data(scope, pr, prop, cb_wm_prop_get, None, Some(dv));
        }
        define_method_on(scope, pr, "item", cb_plugin_item, 1, None);
        define_method_on(scope, pr, "namedItem", cb_plugin_named_item, 1, None);
        set_to_string_tag_data(scope, pr, "Plugin");
    }
    set_prop(scope, global, "Plugin", plugin_ctor.into());

    // MimeType
    let mime_ctor = mk_ctor(scope, cb_mime_ctor, "MimeType", 4, undef);
    if let Some(pr) = prop_obj(scope, mime_ctor.into(), "prototype") {
        for (prop, idx) in [
            ("type", 4),
            ("description", 5),
            ("suffixes", 6),
            ("enabledPlugin", 7),
        ] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, idx).into();
            def_acc_data(scope, pr, prop, cb_wm_prop_get, None, Some(dv));
        }
        set_to_string_tag_data(scope, pr, "MimeType");
    }
    set_prop(scope, global, "MimeType", mime_ctor.into());

    // PluginArray & MimeTypeArray
    let mut pla_ctor_opt: Option<Local<v8::Function>> = None;
    let mut mta_ctor_opt: Option<Local<v8::Function>> = None;
    for (name, op, add_refresh) in [("PluginArray", 0, true), ("MimeTypeArray", 1, false)] {
        let op_v: Local<v8::Value> = v8::Integer::new(scope, op).into();
        let ctor = mk_ctor(scope, cb_named_arr_ctor, name, 0, op_v);
        if let Some(pr) = prop_obj(scope, ctor.into(), "prototype") {
            def_acc_data(scope, pr, "length", cb_arr_length_get, None, Some(op_v));
            define_method_on(scope, pr, "item", cb_plugin_item, 1, None);
            define_method_on(scope, pr, "namedItem", cb_arr_named_item, 1, Some(op_v));
            if add_refresh {
                define_method_on(
                    scope,
                    pr,
                    "refresh",
                    crate::webidl::core::v8_util::cb_noop,
                    0,
                    None,
                );
            }
            set_to_string_tag_data(scope, pr, name);
        }
        set_prop(scope, global, name, ctor.into());
        if op == 0 {
            pla_ctor_opt = Some(ctor);
        } else {
            mta_ctor_opt = Some(ctor);
        }
    }

    let state = v8::Object::new(scope);
    let null_v = v8::null(scope);
    set_prop(scope, state, "plugins", null_v.into());
    set_prop(scope, state, "mimes", null_v.into());
    if let (Some(pla_ctor), Some(mta_ctor)) = (pla_ctor_opt, mta_ctor_opt) {
        let _ = populate_pdf_persona(scope, state, plugin_ctor, mime_ctor, pla_ctor, mta_ctor);
    }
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
    let p_state_v: Local<v8::Value> = v8::Integer::new(scope, pack_data(state_idx, 0)).into();
    let m_state_v: Local<v8::Value> = v8::Integer::new(scope, pack_data(state_idx, 1)).into();
    define_hidden_live_accessor(
        scope,
        global,
        "_pluginsInst",
        cb_state_prop_get,
        cb_state_prop_set,
        p_state_v,
    );
    define_hidden_live_accessor(
        scope,
        global,
        "_mimeTypesInst",
        cb_state_prop_get,
        cb_state_prop_set,
        m_state_v,
    );
}
