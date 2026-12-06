//! Phase D1h: StyleSheet/CSSStyleSheet and Constructable adoptedStyleSheets.
//!
//! Replaces `cssom_sheets.js` and `adopted_sheets.js`.

use std::collections::HashSet;
use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{
    call_global, call_method, collect_iterable, get_prop, set_prop, v8_str,
};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm, read_patch_slot};

pub(crate) fn cssom_sheets_d1h_external_refs() -> [RawCb; 25] {
    [
        cb_stylesheet_ctor,
        cb_ss_href_get,
        cb_ss_media_get,
        cb_ss_media_set,
        cb_ss_owner_node_get,
        cb_ss_parent_get,
        cb_ss_title_get,
        cb_ss_type_get,
        cb_ss_disabled_get,
        cb_ss_disabled_set,
        cb_css_stylesheet_ctor,
        cb_ext_sheet_bodies,
        cb_ext_sheets_map_get,
        cb_ext_sheets_map_set,
        cb_parse_sheet_rules,
        cb_sheet_from_css_text,
        cb_element_sheet,
        cb_sheet_list,
        cb_media_item,
        cb_media_noop,
        cb_doc_adopted_get,
        cb_doc_adopted_set,
        cb_adopted_resync,
        cb_adopted_set,
        cb_adopted_wrap_method,
    ]
}

unsafe extern "C" fn cb_ext_sheets_map_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let out = read_slot_obj(scope, global, slot)
        .and_then(|st| get_prop(scope, st, "extMap"))
        .unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(out);
}

unsafe extern "C" fn cb_ext_sheets_map_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(st) = read_slot_obj(scope, global, slot) {
        set_prop(scope, st, "extMap", args.get(0));
    }
}

fn read_slot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Object>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

// ============================================================================
// 2. cssom_sheets.js
// ============================================================================

fn ss_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    this: Local<'_, v8::Object>,
    create: bool,
) -> Option<Local<'s, v8::Object>> {
    let wm = read_slot_obj(scope, global, slot)?;
    if let Some(st) =
        wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(st);
    }
    if !create {
        return None;
    }
    let st = v8::Object::new(scope);
    wm_set(scope, wm, this.into(), st.into());
    Some(st)
}

unsafe extern "C" fn cb_stylesheet_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let nt_name = Local::<v8::Object>::try_from(args.new_target())
        .ok()
        .and_then(|o| get_prop(scope, o, "name"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "StyleSheet".to_string());
    throw_type_error(
        scope,
        &format!("Failed to construct '{nt_name}': Illegal constructor"),
    );
}

fn ss_get_field(
    info: *const FunctionCallbackInfo,
    field: &str,
    default_str: Option<&str>,
    as_bool: bool,
) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let val = ss_state(scope, global, slot, args.this(), false)
        .and_then(|st| get_prop(scope, st, field))
        .filter(|v| !v.is_undefined());
    let out: Local<v8::Value> = if as_bool {
        v8::Boolean::new(scope, val.map(|v| v.boolean_value(scope)).unwrap_or(false)).into()
    } else if let Some(v) = val {
        v
    } else if let Some(ds) = default_str {
        v8_str(scope, ds).into()
    } else {
        v8::null(scope).into()
    };
    ReturnValue::from_function_callback_info(info).set(out);
}

unsafe extern "C" fn cb_ss_href_get(info: *const FunctionCallbackInfo) {
    ss_get_field(info, "href", None, false);
}
unsafe extern "C" fn cb_ss_media_get(info: *const FunctionCallbackInfo) {
    ss_get_field(info, "media", None, false);
}
unsafe extern "C" fn cb_ss_media_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(st) = ss_state(scope, global, slot, args.this(), true) {
        set_prop(scope, st, "media", args.get(0));
    }
}
unsafe extern "C" fn cb_ss_owner_node_get(info: *const FunctionCallbackInfo) {
    ss_get_field(info, "ownerNode", None, false);
}
unsafe extern "C" fn cb_ss_parent_get(info: *const FunctionCallbackInfo) {
    ss_get_field(info, "parentStyleSheet", None, false);
}
unsafe extern "C" fn cb_ss_title_get(info: *const FunctionCallbackInfo) {
    ss_get_field(info, "title", None, false);
}
unsafe extern "C" fn cb_ss_type_get(info: *const FunctionCallbackInfo) {
    ss_get_field(info, "type", Some("text/css"), false);
}
unsafe extern "C" fn cb_ss_disabled_get(info: *const FunctionCallbackInfo) {
    ss_get_field(info, "disabled", None, true);
}
unsafe extern "C" fn cb_ss_disabled_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let next = args.get(0).boolean_value(scope);
    if let Some(st) = ss_state(scope, global, slot, this, true) {
        let prev = get_prop(scope, st, "disabled")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        let b = v8::Boolean::new(scope, next);
        set_prop(scope, st, "disabled", b.into());
        if prev != next {
            let _ = call_method(scope, this, "_cssomChanged", &[]);
        }
    }
}

unsafe extern "C" fn cb_css_stylesheet_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let rules = v8::Array::new(scope, 0);
    set_prop(scope, this, "_rules", rules.into());
    if let Some(cs) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_prop(scope, cs, "cssRules", rules.into());
        let null_v = v8::null(scope);
        set_prop(scope, cs, "ownerRule", null_v.into());
    }
    if let Some(st) = ss_state(scope, global, slot, this, true) {
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, st, "disabled", fl.into());
    }
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
}

fn ext_sheet_bodies_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(cached) =
        get_prop(scope, state, "extMap").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return cached;
    }
    let map_obj = {
        v8::tc_scope!(let tc, scope);
        let c = v8_str(tc, "ext_sheets");
        let e = v8_str(tc, "");
        let raw = call_global(tc, global, "_domRaw", &[c.into(), e.into(), e.into()]);
        if tc.has_caught() {
            tc.reset();
            v8::Object::new(tc)
        } else {
            let parsed = raw
                .and_then(|v| Local::<v8::String>::try_from(v).ok())
                .and_then(|s| v8::json::parse(tc, s))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if tc.has_caught() {
                tc.reset();
                v8::Object::new(tc)
            } else {
                parsed.unwrap_or_else(|| v8::Object::new(tc))
            }
        }
    };
    set_prop(scope, state, "extMap", map_obj.into());
    map_obj
}

unsafe extern "C" fn cb_ext_sheet_bodies(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(state) = read_slot_obj(scope, global, slot) {
        let m = ext_sheet_bodies_impl(scope, global, state);
        ReturnValue::from_function_callback_info(info).set(m.into());
    }
}

fn parse_sheet_rules_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    css_text: Local<'s, v8::Value>,
    sheet: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    v8::tc_scope!(let tc, scope);
    let res = call_global(tc, global, "__cssParseRules", &[css_text, sheet]);
    if tc.has_caught() {
        tc.reset();
        v8::Array::new(tc, 0).into()
    } else {
        res.unwrap_or_else(|| v8::Array::new(tc, 0).into())
    }
}

unsafe extern "C" fn cb_parse_sheet_rules(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let out = parse_sheet_rules_impl(scope, global, args.get(0), args.get(1));
    ReturnValue::from_function_callback_info(info).set(out);
}

unsafe extern "C" fn cb_media_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

unsafe extern "C" fn cb_media_noop(_info: *const FunctionCallbackInfo) {}

fn sheet_from_css_text_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    wm_slot: i32,
    owner_node: Local<'s, v8::Value>,
    href: Local<'s, v8::Value>,
    css_text: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let ctor = get_prop(scope, global, "CSSStyleSheet")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let sheet = ctor.new_instance(scope, &[])?;
    let parsed = parse_sheet_rules_impl(scope, global, css_text, sheet.into());
    let _ = call_global(scope, global, "__cssSetRules", &[sheet.into(), parsed]);

    let media = v8::Object::new(scope);
    let zero = v8::Integer::new(scope, 0);
    let empty = v8_str(scope, "");
    let undef = v8::undefined(scope);
    let f_item = mk_fn(scope, cb_media_item, "item", 0, undef.into());
    let f_app = mk_fn(scope, cb_media_noop, "appendMedium", 0, undef.into());
    let f_del = mk_fn(scope, cb_media_noop, "deleteMedium", 0, undef.into());
    set_prop(scope, media, "length", zero.into());
    set_prop(scope, media, "item", f_item.into());
    set_prop(scope, media, "mediaText", empty.into());
    set_prop(scope, media, "appendMedium", f_app.into());
    set_prop(scope, media, "deleteMedium", f_del.into());

    if let Some(st) = ss_state(scope, global, wm_slot, sheet, true) {
        let null_v = v8::null(scope);
        let tp = v8_str(scope, "text/css");
        set_prop(scope, st, "href", href);
        set_prop(scope, st, "ownerNode", owner_node);
        set_prop(scope, st, "type", tp.into());
        set_prop(scope, st, "parentStyleSheet", null_v.into());
        set_prop(scope, st, "title", empty.into());
        set_prop(scope, st, "media", media.into());
    }
    Some(sheet)
}

unsafe extern "C" fn cb_sheet_from_css_text(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(sheet) = sheet_from_css_text_impl(
        scope,
        global,
        wm_slot,
        args.get(0),
        args.get(1),
        args.get(2),
    ) {
        ReturnValue::from_function_callback_info(info).set(sheet.into());
    }
}

unsafe extern "C" fn cb_element_sheet(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    let wm_slot = get_prop(scope, state, "wmSlot")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    };
    let nt = get_prop(scope, el, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt != 1 {
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    }
    let tag = get_prop(scope, el, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_lowercase())
        .unwrap_or_default();

    if tag == "style" {
        let connected = get_prop(scope, el, "isConnected")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        if !connected {
            ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
            return;
        }
        let tk = v8_str(scope, "type");
        let ty = call_method(scope, el, "getAttribute", &[tk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope).trim().to_lowercase())
            .unwrap_or_default();
        if !ty.is_empty() && ty != "text/css" {
            ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
            return;
        }
        let css = get_prop(scope, el, "textContent")
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let key = format!("\0style\0{css}");
        let mut preserve_disabled = false;
        if let Some(existing) =
            get_prop(scope, el, "_sheetObj").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let is_edited =
                get_prop(scope, existing, "_cssomEdited").is_some_and(|v| v.boolean_value(scope));
            if is_edited {
                let active = get_prop(scope, el, "_nid")
                    .filter(|v| !v.is_null_or_undefined())
                    .is_some_and(|nid_v| {
                        let nid_s = nid_v.to_rust_string_lossy(scope);
                        v8::tc_scope!(let tc, scope);
                        let c = v8_str(tc, "has_ext_sheet");
                        let k = v8_str(tc, &format!("\0style:{nid_s}"));
                        let e = v8_str(tc, "");
                        call_global(tc, global, "_domRaw", &[c.into(), k.into(), e.into()])
                            .is_some_and(|v| v.to_rust_string_lossy(tc) == "true")
                    });
                if active {
                    ReturnValue::from_function_callback_info(info).set(existing.into());
                    return;
                }
            } else {
                let ex_key = ss_state(scope, global, wm_slot, existing, false)
                    .and_then(|st| get_prop(scope, st, "key"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope));
                if ex_key.as_deref() == Some(key.as_str()) {
                    ReturnValue::from_function_callback_info(info).set(existing.into());
                    return;
                }
            }
            preserve_disabled =
                get_prop(scope, existing, "disabled").is_some_and(|v| v.boolean_value(scope));
        }
        let null_v = v8::null(scope);
        let css_v = v8_str(scope, &css);
        if let Some(sheet) = sheet_from_css_text_impl(
            scope,
            global,
            wm_slot,
            el.into(),
            null_v.into(),
            css_v.into(),
        ) {
            if let Some(st) = ss_state(scope, global, wm_slot, sheet, true) {
                let kv = v8_str(scope, &key);
                set_prop(scope, st, "key", kv.into());
                if preserve_disabled {
                    let tr = v8::Boolean::new(scope, true);
                    set_prop(scope, st, "disabled", tr.into());
                }
            }
            set_prop(scope, el, "_sheetObj", sheet.into());
            ReturnValue::from_function_callback_info(info).set(sheet.into());
            return;
        }
        ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
        return;
    }

    if tag == "link" {
        let rk = v8_str(scope, "rel");
        let rel = call_method(scope, el, "getAttribute", &[rk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope).to_lowercase())
            .unwrap_or_default();
        if !rel.split_whitespace().any(|t| t == "stylesheet") {
            ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
            return;
        }
        let hk = v8_str(scope, "href");
        let raw_href = call_method(scope, el, "getAttribute", &[hk.into()])
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope));
        let Some(raw_v) = raw_href else {
            ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
            return;
        };
        let abs_opt: Option<String> = {
            v8::tc_scope!(let tc, scope);
            let base = get_prop(tc, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(tc, d, "baseURI"))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(tc))
                .or_else(|| {
                    get_prop(tc, global, "location")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|l| get_prop(tc, l, "href"))
                })
                .unwrap_or_else(|| v8_str(tc, "about:blank").into());
            let url_ctor =
                get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok());
            let res = url_ctor
                .and_then(|c| c.new_instance(tc, &[raw_v, base]))
                .and_then(|u| get_prop(tc, u, "href"))
                .map(|v| v.to_rust_string_lossy(tc));
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                res
            }
        };
        let Some(abs) = abs_opt else {
            ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
            return;
        };
        let bodies = ext_sheet_bodies_impl(scope, global, state);
        let abs_v = v8_str(scope, &abs);
        let body_val = bodies
            .get(scope, abs_v.into())
            .filter(|v| !v.is_null_or_undefined());
        let Some(bv) = body_val else {
            ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
            return;
        };
        let blen = bv.to_string(scope).map(|s| s.length()).unwrap_or(0);
        let key = format!("\0link\0{abs}\0{blen}");
        if let Some(existing) =
            get_prop(scope, el, "_sheetObj").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let is_edited =
                get_prop(scope, existing, "_cssomEdited").is_some_and(|v| v.boolean_value(scope));
            if is_edited {
                let active = get_prop(scope, el, "_nid")
                    .filter(|v| !v.is_null_or_undefined())
                    .is_some_and(|nid_v| {
                        let nid_s = nid_v.to_rust_string_lossy(scope);
                        v8::tc_scope!(let tc, scope);
                        let c = v8_str(tc, "has_ext_sheet");
                        let k = v8_str(tc, &format!("\0link:{nid_s}"));
                        let e = v8_str(tc, "");
                        call_global(tc, global, "_domRaw", &[c.into(), k.into(), e.into()])
                            .is_some_and(|v| v.to_rust_string_lossy(tc) == "true")
                    });
                if active {
                    ReturnValue::from_function_callback_info(info).set(existing.into());
                    return;
                }
            }
            let ex_key = ss_state(scope, global, wm_slot, existing, false)
                .and_then(|st| get_prop(scope, st, "key"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope));
            if ex_key.as_deref() == Some(key.as_str()) {
                ReturnValue::from_function_callback_info(info).set(existing.into());
                return;
            }
        }
        if let Some(sheet) =
            sheet_from_css_text_impl(scope, global, wm_slot, el.into(), abs_v.into(), bv)
        {
            if let Some(st) = ss_state(scope, global, wm_slot, sheet, true) {
                let kv = v8_str(scope, &key);
                set_prop(scope, st, "key", kv.into());
                let dk = v8_str(scope, "disabled");
                let has_dis = call_method(scope, el, "hasAttribute", &[dk.into()])
                    .is_some_and(|v| v.boolean_value(scope));
                if has_dis {
                    let tr = v8::Boolean::new(scope, true);
                    set_prop(scope, st, "disabled", tr.into());
                }
            }
            set_prop(scope, el, "_sheetObj", sheet.into());
            ReturnValue::from_function_callback_info(info).set(sheet.into());
            return;
        }
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

unsafe extern "C" fn cb_sheet_list(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(res) = call_global(scope, global, "__diting_mkSheetList", &[args.get(0)]) {
        ReturnValue::from_function_callback_info(info).set(res);
    }
}

unsafe extern "C" fn cb_doc_adopted_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let val = get_prop(scope, args.this(), "_adoptedStyleSheets")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    ReturnValue::from_function_callback_info(info).set(val);
}

unsafe extern "C" fn cb_doc_adopted_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if let Some(res) = call_global(scope, global, "__adoptedSet", &[this.into(), args.get(0)]) {
        set_prop(scope, this, "_adoptedStyleSheets", res);
    }
}

pub fn install_cssom_sheets(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let wm_v: Local<v8::Value> = v8::Integer::new(scope, wm_slot).into();

    let ss_ctor = mk_ctor(scope, cb_stylesheet_ctor, "StyleSheet", 0, wm_v);
    let ss_proto = get_prop(scope, ss_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(p) = ss_proto {
        def_acc_data(scope, p, "href", cb_ss_href_get, None, Some(wm_v));
        def_acc_data(
            scope,
            p,
            "media",
            cb_ss_media_get,
            Some(cb_ss_media_set),
            Some(wm_v),
        );
        def_acc_data(
            scope,
            p,
            "ownerNode",
            cb_ss_owner_node_get,
            None,
            Some(wm_v),
        );
        def_acc_data(
            scope,
            p,
            "parentStyleSheet",
            cb_ss_parent_get,
            None,
            Some(wm_v),
        );
        def_acc_data(scope, p, "title", cb_ss_title_get, None, Some(wm_v));
        def_acc_data(scope, p, "type", cb_ss_type_get, None, Some(wm_v));
        def_acc_data(
            scope,
            p,
            "disabled",
            cb_ss_disabled_get,
            Some(cb_ss_disabled_set),
            Some(wm_v),
        );
    }
    set_prop(scope, global, "StyleSheet", ss_ctor.into());

    let css_ctor = mk_ctor(scope, cb_css_stylesheet_ctor, "CSSStyleSheet", 0, wm_v);
    if let (Some(cp), Some(sp)) = (
        get_prop(scope, css_ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ss_proto,
    ) {
        let _ = cp.set_prototype(scope, sp.into());
    }
    set_prop(scope, global, "CSSStyleSheet", css_ctor.into());

    let state = v8::Object::new(scope);
    let null_v = v8::null(scope);
    set_prop(scope, state, "extMap", null_v.into());
    set_prop(scope, state, "wmSlot", wm_v);
    let state_slot = alloc_patch_slot(scope, global, state.into());
    let state_v: Local<v8::Value> = v8::Integer::new(scope, state_slot).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let f_ext = mk_fn(scope, cb_ext_sheet_bodies, "_extSheetBodies", 0, state_v);
    let f_parse = mk_fn(scope, cb_parse_sheet_rules, "_parseSheetRules", 2, undef);
    let f_from = mk_fn(scope, cb_sheet_from_css_text, "_sheetFromCssText", 3, wm_v);
    let f_elem = mk_fn(scope, cb_element_sheet, "_elementSheet", 1, state_v);
    let f_list = mk_fn(scope, cb_sheet_list, "_sheetList", 1, undef);

    install_hidden_val(scope, global, "_extSheetBodies", f_ext.into());
    install_hidden_val(scope, global, "_parseSheetRules", f_parse.into());
    install_hidden_val(scope, global, "_sheetFromCssText", f_from.into());
    install_hidden_val(scope, global, "_elementSheet", f_elem.into());
    install_hidden_val(scope, global, "_sheetList", f_list.into());

    // Live hidden accessor `_extSheetsMap` for `insertion_prep.js` dynamic link caching.
    let em_k = v8_str(scope, "_extSheetsMap");
    if !global.has_own_property(scope, em_k.into()).unwrap_or(false) {
        let g = mk_fn(
            scope,
            cb_ext_sheets_map_get,
            "get _extSheetsMap",
            0,
            state_v,
        );
        let s = mk_fn(
            scope,
            cb_ext_sheets_map_set,
            "set _extSheetsMap",
            1,
            state_v,
        );
        let mut d = v8::PropertyDescriptor::new_from_get_set(g.into(), s.into());
        d.set_enumerable(false);
        d.set_configurable(true);
        let _ = global.define_property(scope, em_k.into(), &d);
        if let Some(hl) = get_prop(scope, global, "__diting_hide_list")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let idx = hl.length();
            hl.set_index(scope, idx, em_k.into());
        }
    }

    if let Some(doc_proto) = get_prop(scope, global, "Document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_acc_data(
            scope,
            doc_proto,
            "adoptedStyleSheets",
            cb_doc_adopted_get,
            Some(cb_doc_adopted_set),
            None,
        );
    }
}

// ============================================================================
// 3. adopted_sheets.js
// ============================================================================

/// Match JS regex `/:host(?![\w(-])/g` without regex engine overhead.
fn contains_bare_host(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i + 5 <= bytes.len() {
        if &bytes[i..i + 5] == b":host" {
            let next = bytes.get(i + 5).copied();
            let blocked = matches!(
                next,
                Some(b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'(' | b'-')
            );
            if !blocked {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn replace_bare_host(s: &str, replacement: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + 32);
    let mut i = 0;
    while i < bytes.len() {
        if i + 5 <= bytes.len() && &bytes[i..i + 5] == b":host" {
            let next = bytes.get(i + 5).copied();
            let blocked = matches!(
                next,
                Some(b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'(' | b'-')
            );
            if !blocked {
                out.push_str(replacement);
                i += 5;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn adopted_token_for_host_rules(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<'_, v8::Object>,
    host_key: &str,
) -> String {
    let Some(map) =
        get_prop(scope, state, "hostGroupTokens").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return String::new();
    };
    let hk = v8_str(scope, host_key);
    if let Some(existing) = map
        .get(scope, hk.into())
        .filter(|v| v.is_string() && !v.to_rust_string_lossy(scope).is_empty())
    {
        return existing.to_rust_string_lossy(scope);
    }
    let next_seq = get_prop(scope, state, "hostSeq")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        + 1;
    let sv = v8::Integer::new(scope, next_seq);
    set_prop(scope, state, "hostSeq", sv.into());
    let tok = format!("s{next_seq}");
    let tv = v8_str(scope, &tok);
    let _ = map.set(scope, hk.into(), tv.into());
    tok
}

fn adopted_analyze_sheet<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'_, v8::Object>,
    sheet: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    let cache =
        get_prop(scope, state, "sheetCache").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(c) = cache {
        if let Some(hit) =
            wm_get(scope, c, sheet.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return hit;
        }
    }
    let mut rule_texts: Vec<String> = Vec::new();
    let mut host_parts: Vec<String> = Vec::new();
    if let Some(rules) =
        get_prop(scope, sheet, "_rules").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..rules.length() {
            let Some(r) = rules
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let t = get_prop(scope, r, "cssText")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if t.is_empty() {
                continue;
            }
            if contains_bare_host(&t) {
                host_parts.push(t.clone());
            }
            rule_texts.push(t);
        }
    }
    let token = if !host_parts.is_empty() {
        adopted_token_for_host_rules(scope, state, &host_parts.join("\n"))
    } else {
        String::new()
    };
    let scope_sel = if !token.is_empty() {
        format!("[data-diting-css-host~=\"{token}\"]")
    } else {
        String::new()
    };
    let doc_lines = v8::Array::new(scope, rule_texts.len() as i32);
    let mut host_only_lines: Vec<String> = Vec::new();
    let mut shadow_scoped_lines: Vec<String> = Vec::new();
    for (i, t) in rule_texts.iter().enumerate() {
        let dl = v8_str(scope, t);
        doc_lines.set_index(scope, i as u32, dl.into());
        if contains_bare_host(t) {
            if !scope_sel.is_empty() {
                host_only_lines.push(replace_bare_host(t, &scope_sel));
            }
        } else {
            shadow_scoped_lines.push(t.clone());
        }
    }
    let shadow_host_arr = v8::Array::new(scope, host_only_lines.len() as i32);
    for (i, s) in host_only_lines.iter().enumerate() {
        let sv = v8_str(scope, s);
        shadow_host_arr.set_index(scope, i as u32, sv.into());
    }
    let shadow_scoped_arr = v8::Array::new(scope, shadow_scoped_lines.len() as i32);
    for (i, s) in shadow_scoped_lines.iter().enumerate() {
        let sv = v8_str(scope, s);
        shadow_scoped_arr.set_index(scope, i as u32, sv.into());
    }
    let info = v8::Object::new(scope);
    let tv = v8_str(scope, &token);
    set_prop(scope, info, "token", tv.into());
    set_prop(scope, info, "docLines", doc_lines.into());
    set_prop(scope, info, "shadowHostLines", shadow_host_arr.into());
    set_prop(scope, info, "shadowScopedLines", shadow_scoped_arr.into());
    if let Some(c) = cache {
        wm_set(scope, c, sheet.into(), info.into());
    }
    info
}

fn adopted_set_host_attr(
    scope: &mut v8::PinScope<'_, '_>,
    host: Local<'_, v8::Object>,
    tokens: &[String],
) {
    let next = tokens.join(" ");
    let cur = get_prop(scope, host, "_ditingCssHost")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if cur == next {
        return;
    }
    {
        v8::tc_scope!(let tc, scope);
        let nv = v8_str(tc, &next);
        set_prop(tc, host, "_ditingCssHost", nv.into());
        if tc.has_caught() {
            tc.reset();
        }
    }
    {
        v8::tc_scope!(let tc, scope);
        let ak = v8_str(tc, "data-diting-css-host");
        if !next.is_empty() {
            let nv = v8_str(tc, &next);
            let _ = call_method(tc, host, "setAttribute", &[ak.into(), nv.into()]);
        } else {
            let _ = call_method(tc, host, "removeAttribute", &[ak.into()]);
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
}

fn adopted_is_shadow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let host =
        get_prop(scope, owner, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let nt = get_prop(scope, host, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 1 {
        Some(host)
    } else {
        None
    }
}

fn adopted_update_owner_host_attr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    sheets: &[Local<'s, v8::Value>],
) {
    let Some(host) = adopted_is_shadow(scope, owner) else {
        return;
    };
    let mut tokens: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for s in sheets {
        let Ok(sheet) = Local::<v8::Object>::try_from(*s) else {
            continue;
        };
        if get_prop(scope, sheet, "disabled")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            continue;
        }
        let info = adopted_analyze_sheet(scope, state, sheet);
        let tok = get_prop(scope, info, "token")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !tok.is_empty() && seen.insert(tok.clone()) {
            tokens.push(tok);
        }
    }
    adopted_set_host_attr(scope, host, &tokens);
}

fn adopted_put_shadow_host_scoped(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    last_shadow_map: Local<'_, v8::Map>,
    hnid: u32,
    lines: Vec<String>,
) {
    let mut s_seen: HashSet<String> = HashSet::new();
    let mut s_dedup: Vec<String> = Vec::new();
    for line in lines.into_iter().rev() {
        if s_seen.insert(line.clone()) {
            s_dedup.push(line);
        }
    }
    s_dedup.reverse();
    let s_text = if s_dedup.is_empty() {
        String::new()
    } else {
        format!("{}\n", s_dedup.join("\n"))
    };
    let hk = v8::Integer::new_from_unsigned(scope, hnid);
    let prev = last_shadow_map
        .get(scope, hk.into())
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if s_text != prev {
        if s_text.is_empty() {
            let _ = last_shadow_map.delete(scope, hk.into());
        } else {
            let tv = v8_str(scope, &s_text);
            let _ = last_shadow_map.set(scope, hk.into(), tv.into());
        }
        v8::tc_scope!(let tc, scope);
        let c = v8_str(tc, "ext_sheet_put");
        let k = v8_str(tc, &format!("\0adopted_shadow:{hnid}"));
        let tv_tc = v8_str(tc, &s_text);
        let _ = call_global(tc, global, "_domRaw", &[c.into(), k.into(), tv_tc.into()]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

fn adopted_sync(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
) {
    let Some(owners_set) =
        get_prop(scope, state, "owners").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let owners_arr = owners_set.as_array(scope);
    let next_doc = v8::Set::new(scope);
    let next_shadow = v8::Set::new(scope);
    let mut emitted: Vec<String> = Vec::new();
    let mut shadow_by_host: Vec<(u32, Vec<String>)> = Vec::new();

    for oi in 0..owners_arr.length() {
        let Some(owner) = owners_arr
            .get_index(scope, oi)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let shadow_host = adopted_is_shadow(scope, owner);
        let is_shadow = shadow_host.is_some();
        let host_nid = shadow_host
            .and_then(|h| get_prop(scope, h, "_nid"))
            .and_then(|v| v.uint32_value(scope));
        let mut sheets: Vec<Local<v8::Value>> = Vec::new();
        if let Some(arr) = get_prop(scope, owner, "_adoptedStyleSheets")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for i in 0..arr.length() {
                if let Some(sv) = arr.get_index(scope, i) {
                    sheets.push(sv);
                }
            }
        }
        if is_shadow {
            adopted_update_owner_host_attr(scope, state, owner, &sheets);
        }
        let active_set = if is_shadow { next_shadow } else { next_doc };
        let mut scoped_lines_for_owner: Vec<String> = Vec::new();
        for sv in &sheets {
            let Ok(sheet) = Local::<v8::Object>::try_from(*sv) else {
                continue;
            };
            if get_prop(scope, sheet, "disabled")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                continue;
            }
            let _ = active_set.add(scope, sheet.into());
            let info = adopted_analyze_sheet(scope, state, sheet);
            let doc_or_host_field = if is_shadow {
                "shadowHostLines"
            } else {
                "docLines"
            };
            if let Some(lines) = get_prop(scope, info, doc_or_host_field)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for li in 0..lines.length() {
                    if let Some(lv) = lines.get_index(scope, li) {
                        emitted.push(lv.to_rust_string_lossy(scope));
                    }
                }
            }
            if is_shadow {
                if let Some(lines) = get_prop(scope, info, "shadowScopedLines")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for li in 0..lines.length() {
                        if let Some(lv) = lines.get_index(scope, li) {
                            scoped_lines_for_owner.push(lv.to_rust_string_lossy(scope));
                        }
                    }
                }
            }
        }
        if let Some(hnid) = host_nid {
            shadow_by_host.push((hnid, scoped_lines_for_owner));
        }
    }
    set_prop(scope, state, "activeDocSheets", next_doc.into());
    set_prop(scope, state, "activeShadowSheets", next_shadow.into());

    if let Some(last_shadow_map) =
        get_prop(scope, state, "lastShadowByHost").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let mut active_hosts: HashSet<u32> = HashSet::with_capacity(shadow_by_host.len());
        for (hnid, lines) in shadow_by_host {
            active_hosts.insert(hnid);
            adopted_put_shadow_host_scoped(scope, global, last_shadow_map, hnid, lines);
        }
        let entries = last_shadow_map.as_array(scope);
        let mut stale_hosts: Vec<u32> = Vec::new();
        let mut idx = 0u32;
        while idx + 1 < entries.length() {
            if let Some(hnid) = entries
                .get_index(scope, idx)
                .and_then(|k| k.uint32_value(scope))
            {
                if !active_hosts.contains(&hnid) {
                    stale_hosts.push(hnid);
                }
            }
            idx += 2;
        }
        for hnid in stale_hosts {
            adopted_put_shadow_host_scoped(scope, global, last_shadow_map, hnid, Vec::new());
        }
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut dedup: Vec<String> = Vec::new();
    for line in emitted.into_iter().rev() {
        if seen.insert(line.clone()) {
            dedup.push(line);
        }
    }
    dedup.reverse();
    let text = if dedup.is_empty() {
        String::new()
    } else {
        format!("{}\n", dedup.join("\n"))
    };
    let last_text = get_prop(scope, state, "lastText")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if text == last_text {
        return;
    }
    let tv = v8_str(scope, &text);
    set_prop(scope, state, "lastText", tv.into());
    v8::tc_scope!(let tc, scope);
    let c = v8_str(tc, "ext_sheet_put");
    let k = v8_str(tc, "\0adopted");
    let _ = call_global(tc, global, "_domRaw", &[c.into(), k.into(), tv.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_adopted_resync(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    if args.length() >= 1 {
        if let Ok(sh) = Local::<v8::Object>::try_from(args.get(0)) {
            if let Some(cache) = get_prop(scope, state, "sheetCache")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, cache, "delete", &[sh.into()]);
            }
        }
    } else if let Some(fresh) = new_wm(scope, global) {
        set_prop(scope, state, "sheetCache", fresh.into());
    }
    let has_owners = get_prop(scope, state, "owners")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .map(|s| s.size() > 0)
        .unwrap_or(false);
    if has_owners {
        adopted_sync(scope, global, state);
    }
}

unsafe extern "C" fn cb_adopted_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Ok(owner) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let sheets_arg = args.get(1);
    let items: Vec<Local<v8::Value>> = if sheets_arg.is_null_or_undefined() {
        Vec::new()
    } else {
        let Some(v) = collect_iterable(scope, sheets_arg) else {
            return;
        };
        v
    };
    let css_ctor = get_prop(scope, global, "CSSStyleSheet")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for item in &items {
        let ok = css_ctor
            .and_then(|c| item.instance_of(scope, c))
            .unwrap_or(false);
        if !ok {
            let cname = get_prop(scope, owner, "constructor")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "name"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "undefined".to_string());
            throw_type_error(
                scope,
                &format!(
                    "Failed to set the 'adoptedStyleSheets' property on '{cname}': Failed to convert value to 'CSSStyleSheet'."
                ),
            );
            return;
        }
    }

    let prev_len = get_prop(scope, owner, "_adoptedStyleSheets")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .map(|a| a.length())
        .unwrap_or(0);
    let list = v8::Array::new(scope, items.len() as i32);
    for (i, item) in items.iter().enumerate() {
        list.set_index(scope, i as u32, *item);
    }
    let host_opt = adopted_is_shadow(scope, owner);
    let is_shadow = host_opt.is_some();

    if let Some(owners_set) =
        get_prop(scope, state, "owners").and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        if !items.is_empty() {
            let _ = owners_set.add(scope, owner.into());
        } else {
            let _ = owners_set.delete(scope, owner.into());
            if let Some(h) = host_opt {
                adopted_set_host_attr(scope, h, &[]);
            }
        }
    }
    set_prop(scope, owner, "_adoptedStyleSheets", list.into());

    if prev_len == 0 && !items.is_empty() {
        let active_key = if is_shadow {
            "activeShadowSheets"
        } else {
            "activeDocSheets"
        };
        if let Some(active_set) =
            get_prop(scope, state, active_key).and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
            let mut all_known = true;
            for item in &items {
                if let Ok(sh) = Local::<v8::Object>::try_from(*item) {
                    let dis = get_prop(scope, sh, "disabled")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    if !dis && !active_set.has(scope, sh.into()).unwrap_or(false) {
                        all_known = false;
                        break;
                    }
                }
            }
            if all_known {
                if let Some(host) = host_opt {
                    adopted_update_owner_host_attr(scope, state, owner, &items);
                    if let (Some(hnid), Some(last_shadow_map)) = (
                        get_prop(scope, host, "_nid").and_then(|v| v.uint32_value(scope)),
                        get_prop(scope, state, "lastShadowByHost")
                            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
                    ) {
                        let mut scoped_lines = Vec::new();
                        for item in &items {
                            let Ok(sh) = Local::<v8::Object>::try_from(*item) else {
                                continue;
                            };
                            if get_prop(scope, sh, "disabled")
                                .map(|v| v.boolean_value(scope))
                                .unwrap_or(false)
                            {
                                continue;
                            }
                            let sheet_info = adopted_analyze_sheet(scope, state, sh);
                            if let Some(lines) = get_prop(scope, sheet_info, "shadowScopedLines")
                                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                            {
                                for li in 0..lines.length() {
                                    if let Some(lv) = lines.get_index(scope, li) {
                                        scoped_lines.push(lv.to_rust_string_lossy(scope));
                                    }
                                }
                            }
                        }
                        adopted_put_shadow_host_scoped(
                            scope,
                            global,
                            last_shadow_map,
                            hnid,
                            scoped_lines,
                        );
                    }
                }
                ReturnValue::from_function_callback_info(info).set(list.into());
                return;
            }
        }
    }
    adopted_sync(scope, global, state);
    ReturnValue::from_function_callback_info(info).set(list.into());
}

unsafe extern "C" fn cb_adopted_wrap_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(entry) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Some(orig) =
        get_prop(scope, entry, "orig").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(state) =
        get_prop(scope, entry, "state").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let mut call_args: Vec<Local<v8::Value>> = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        call_args.push(args.get(i));
    }
    let this = args.this();
    let Some(res) = orig.call(scope, this.into(), &call_args) else {
        return;
    };
    if let Some(cache) =
        get_prop(scope, state, "sheetCache").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, cache, "delete", &[this.into()]);
    }
    let has_owners = get_prop(scope, state, "owners")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .map(|s| s.size() > 0)
        .unwrap_or(false);
    if has_owners {
        adopted_sync(scope, global, state);
    }
    ReturnValue::from_function_callback_info(info).set(res);
}

pub fn install_adopted_sheets(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(sheet_cache) = new_wm(scope, global) else {
        return;
    };
    let state = v8::Object::new(scope);
    let owners = v8::Set::new(scope);
    let host_tokens = v8::Map::new(scope);
    let active_doc = v8::Set::new(scope);
    let active_shadow = v8::Set::new(scope);
    let last_shadow_by_host = v8::Map::new(scope);
    let zero = v8::Integer::new(scope, 0);
    let empty = v8_str(scope, "");
    set_prop(scope, state, "owners", owners.into());
    set_prop(scope, state, "hostSeq", zero.into());
    set_prop(scope, state, "hostGroupTokens", host_tokens.into());
    set_prop(scope, state, "sheetCache", sheet_cache.into());
    set_prop(scope, state, "activeDocSheets", active_doc.into());
    set_prop(scope, state, "activeShadowSheets", active_shadow.into());
    set_prop(scope, state, "lastShadowByHost", last_shadow_by_host.into());
    set_prop(scope, state, "lastText", empty.into());

    let state_slot = alloc_patch_slot(scope, global, state.into());
    let state_v: Local<v8::Value> = v8::Integer::new(scope, state_slot).into();

    let f_resync = mk_fn(scope, cb_adopted_resync, "__adoptedResync", 0, state_v);
    let f_set = mk_fn(scope, cb_adopted_set, "__adoptedSet", 2, state_v);
    set_prop(scope, global, "__adoptedResync", f_resync.into());
    set_prop(scope, global, "__adoptedSet", f_set.into());

    if let Some(cs_proto) = get_prop(scope, global, "CSSStyleSheet")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for name in [
            "insertRule",
            "deleteRule",
            "replace",
            "replaceSync",
            "addRule",
            "removeRule",
        ] {
            let Some(orig) = get_prop(scope, cs_proto, name)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                continue;
            };
            let entry = v8::Object::new(scope);
            set_prop(scope, entry, "orig", orig.into());
            set_prop(scope, entry, "state", state.into());
            let eslot = alloc_patch_slot(scope, global, entry.into());
            let ev: Local<v8::Value> = v8::Integer::new(scope, eslot).into();
            let wrapped = mk_fn(scope, cb_adopted_wrap_method, name, 0, ev);
            let k = v8_str(scope, name);
            let mut d = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
            d.set_configurable(true);
            let _ = cs_proto.define_property(scope, k.into(), &d);
            let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
        }
    }
}
