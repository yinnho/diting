//! Phase D1h: StyleSheet/CSSStyleSheet (`cssom_sheets.js`).
//! Constructable `adoptedStyleSheets` lives in `adopted_sheets_d1h.rs`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub use super::adopted_sheets_d1h::install_adopted_sheets;
use super::adopted_sheets_d1h::{
    cb_adopted_proxy_trap, cb_adopted_resync, cb_adopted_set, cb_adopted_wrap_method,
    cb_elem_blur_hook, cb_elem_focus_hook, cb_shadow_stylesheets_get,
};
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm, read_patch_slot};

pub(crate) fn cssom_sheets_d1h_external_refs() -> [RawCb; 32] {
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
        cb_adopted_proxy_trap,
        cb_shadow_stylesheets_get,
        cb_css_supports_v2,
        cb_elem_focus_hook,
        cb_elem_blur_hook,
        cb_dispatch_event_state_hook,
        cb_link_disabled_set_hook,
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

pub(super) use super::v8_util::read_slot_obj;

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
pub(super) fn set_sheet_import_links(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
    parent_sheet: Local<'_, v8::Value>,
    href: Local<'_, v8::Value>,
    media: Local<'_, v8::Value>,
) {
    let Some(wm) = get_prop(scope, global, "__diting_ssWm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let st =
        match wm_get(scope, wm, sheet.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
            Some(s) => s,
            None => {
                let s = v8::Object::new(scope);
                wm_set(scope, wm, sheet.into(), s.into());
                s
            }
        };
    let null_v = v8::null(scope);
    let tp = v8_str(scope, "text/css");
    set_prop(scope, st, "parentStyleSheet", parent_sheet);
    set_prop(scope, st, "ownerNode", null_v.into());
    set_prop(scope, st, "href", href);
    set_prop(scope, st, "type", tp.into());
    set_prop(scope, st, "title", null_v.into());
    set_prop(scope, st, "media", media);
}

pub(super) fn clear_sheet_import_links(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
) {
    let null_v = v8::null(scope);
    if let Some(wm) =
        get_prop(scope, global, "__diting_ssWm").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(st) =
            wm_get(scope, wm, sheet.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            set_prop(scope, st, "parentStyleSheet", null_v.into());
        }
    }
    if let Some(cs) = call_global(scope, global, "__diting_liftSlot", &[sheet.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_prop(scope, cs, "ownerRule", null_v.into());
    }
}

pub(crate) fn detach_style_sheet_obj(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if let Some(sh) =
        get_prop(scope, el, "_sheetObj").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(wm) = get_prop(scope, global, "__diting_ssWm")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(st) =
                wm_get(scope, wm, sh.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let null_v = v8::null(scope);
                set_prop(scope, st, "ownerNode", null_v.into());
                set_prop(scope, st, "parentStyleSheet", null_v.into());
            }
        }
        clear_sheet_import_links(scope, global, sh);
    }
    let undef = v8::undefined(scope);
    set_prop(scope, el, "_sheetObj", undef.into());
    if let Some(nid) = get_prop(scope, el, "_nid").and_then(|v| v.int32_value(scope)) {
        v8::tc_scope!(let tc, scope);
        let cmd = v8_str(tc, "ext_sheet_put");
        let k = v8_str(tc, &format!("\u{0}style:{nid}"));
        let e = v8_str(tc, "");
        let _ = call_global(tc, global, "_domRaw", &[cmd.into(), k.into(), e.into()]);
    }
}

pub(super) fn detach_link_sheet_obj(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if let Some(sh) =
        get_prop(scope, el, "_sheetObj").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(wm) = get_prop(scope, global, "__diting_ssWm")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(st) =
                wm_get(scope, wm, sh.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let null_v = v8::null(scope);
                set_prop(scope, st, "ownerNode", null_v.into());
            }
        }
    }
    let undef = v8::undefined(scope);
    set_prop(scope, el, "_sheetObj", undef.into());
    if let Some(nid) = get_prop(scope, el, "_nid").and_then(|v| v.int32_value(scope)) {
        v8::tc_scope!(let tc, scope);
        let cmd = v8_str(tc, "ext_sheet_put");
        let k = v8_str(tc, &format!("\u{0}link:{nid}"));
        let e = v8_str(tc, "");
        let _ = call_global(tc, global, "_domRaw", &[cmd.into(), k.into(), e.into()]);
    }
}

fn make_real_media_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    text: &str,
) -> Local<'s, v8::Value> {
    let tv = v8_str(scope, text);
    if let Some(ml) = call_global(scope, global, "__diting_makeMediaList", &[tv.into()]) {
        if ml.is_object() {
            return ml;
        }
    }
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
    media.into()
}

unsafe extern "C" fn cb_ss_media_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    if let Some(st) = ss_state(scope, global, slot, this, true) {
        if let Some(v) = get_prop(scope, st, "media").filter(|v| v.is_object()) {
            ReturnValue::from_function_callback_info(info).set(v);
            return;
        }
        let init_text = get_prop(scope, st, "mediaInitText")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let ml = make_real_media_list(scope, global, &init_text);
        set_prop(scope, st, "media", ml);
        ReturnValue::from_function_callback_info(info).set(ml);
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}
unsafe extern "C" fn cb_ss_media_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    // CSSOM `[PutForwards=mediaText] readonly attribute MediaList media;`:
    // setting `sheet.media = str` forwards to `sheet.media.mediaText = str`.
    if let Some(st) = ss_state(scope, global, slot, this, true) {
        let ml = match get_prop(scope, st, "media")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            Some(existing) => existing,
            None => {
                let created = make_real_media_list(scope, global, "");
                set_prop(scope, st, "media", created);
                let Ok(obj) = Local::<v8::Object>::try_from(created) else {
                    return;
                };
                obj
            }
        };
        set_prop(scope, ml, "mediaText", args.get(0));
    }
}
unsafe extern "C" fn cb_ss_owner_node_get(info: *const FunctionCallbackInfo) {
    ss_get_field(info, "ownerNode", None, false);
}
unsafe extern "C" fn cb_ss_parent_get(info: *const FunctionCallbackInfo) {
    ss_get_field(info, "parentStyleSheet", None, false);
}
unsafe extern "C" fn cb_ss_title_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(st) = ss_state(scope, global, slot, args.this(), false) {
        if let Some(owner) = get_prop(scope, st, "ownerNode")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let tk = v8_str(scope, "title");
            if let Some(tv) =
                call_method(scope, owner, "getAttribute", &[tk.into()]).filter(|v| v.is_string())
            {
                let s = tv.to_rust_string_lossy(scope);
                if !s.is_empty() {
                    ReturnValue::from_function_callback_info(info).set(tv);
                    return;
                }
            }
            ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
            return;
        }
        if let Some(tv) = get_prop(scope, st, "title").filter(|v| v.is_string()) {
            let s = tv.to_rust_string_lossy(scope);
            if !s.is_empty() {
                ReturnValue::from_function_callback_info(info).set(tv);
                return;
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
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

pub(crate) unsafe extern "C" fn cb_css_stylesheet_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (slot, bound_doc) = if let Ok(pair) = Local::<v8::Array>::try_from(args.data()) {
        (
            pair.get_index(scope, 0)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1),
            pair.get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        )
    } else {
        (args.data().int32_value(scope).unwrap_or(-1), None)
    };
    let this = args.this();

    // Parse optional CSSStyleSheetInit dictionary: `{ baseURL, media, disabled }`.
    let mut opt_disabled = false;
    let mut opt_media_text = String::new();
    let mut opt_base_url: Option<String> = None;
    let opt_arg = args.get(0);
    if !opt_arg.is_undefined() && !opt_arg.is_null() {
        let Ok(opt_obj) = Local::<v8::Object>::try_from(opt_arg) else {
            throw_type_error(
                scope,
                "Failed to construct 'CSSStyleSheet': parameter 1 is not of type 'CSSStyleSheetInit'.",
            );
            return;
        };
        if let Some(dv) = get_prop(scope, opt_obj, "disabled").filter(|v| !v.is_undefined()) {
            opt_disabled = dv.boolean_value(scope);
        }
        if let Some(mv) = get_prop(scope, opt_obj, "media").filter(|v| !v.is_undefined()) {
            if mv.is_object() && !mv.is_null() {
                if let Ok(mo) = Local::<v8::Object>::try_from(mv) {
                    if let Some(mt) = get_prop(scope, mo, "mediaText").filter(|v| v.is_string()) {
                        opt_media_text = mt.to_rust_string_lossy(scope);
                    } else if let Some(ms) = mv.to_string(scope) {
                        opt_media_text = ms.to_rust_string_lossy(scope);
                    }
                }
            } else if let Some(ms) = mv.to_string(scope) {
                opt_media_text = ms.to_rust_string_lossy(scope);
            }
        }
        if let Some(bv) =
            get_prop(scope, opt_obj, "baseURL").filter(|v| !v.is_undefined() && !v.is_null())
        {
            if let Some(bs) = bv.to_string(scope) {
                opt_base_url = Some(bs.to_rust_string_lossy(scope));
            }
        }
    }

    let ctor_doc_opt = bound_doc.or_else(|| {
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    });
    let doc_base = ctor_doc_opt
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .or_else(|| {
            get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string() && v.boolean_value(scope))
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    let resolved_base_url = if let Some(ref bu) = opt_base_url {
        let Some(resolved) =
            super::iframe_scripts_d1l::script_resolve_url_safe(scope, global, &doc_base, bu)
        else {
            throw_dom_exception(
                scope,
                "Failed to construct 'CSSStyleSheet': Invalid baseURL.",
                "NotAllowedError",
            );
            return;
        };
        resolved
    } else {
        doc_base
    };

    let rules = v8::Array::new(scope, 0);
    set_prop(scope, this, "_rules", rules.into());
    let tr = v8::Boolean::new(scope, true);
    let ck = v8_str(scope, "_constructed");
    let _ = this.define_own_property(
        scope,
        ck.into(),
        tr.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    let bvk = v8_str(scope, "_baseURL");
    let bvv = v8_str(scope, &resolved_base_url);
    let _ = this.define_own_property(
        scope,
        bvk.into(),
        bvv.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    if let Some(doc_v) = ctor_doc_opt {
        let dk = v8_str(scope, "_ctorDoc");
        let _ = this.define_own_property(
            scope,
            dk.into(),
            doc_v.into(),
            v8::PropertyAttribute::DONT_ENUM,
        );
    }
    if let Some(cs) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_prop(scope, cs, "cssRules", rules.into());
        let null_v = v8::null(scope);
        set_prop(scope, cs, "ownerRule", null_v.into());
    }
    if let Some(st) = ss_state(scope, global, slot, this, true) {
        let dis_v = v8::Boolean::new(scope, opt_disabled);
        set_prop(scope, st, "disabled", dis_v.into());
        let mt_v = v8_str(scope, &opt_media_text);
        set_prop(scope, st, "mediaInitText", mt_v.into());
        if get_prop(scope, global, "__diting_makeMediaList").is_some_and(|v| v.is_function()) {
            let ml = make_real_media_list(scope, global, &opt_media_text);
            set_prop(scope, st, "media", ml);
        }
        if let Some(bu) = opt_base_url {
            let bv = v8_str(scope, &bu);
            set_prop(scope, st, "baseURL", bv.into());
        }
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
    let fl = v8::Boolean::new(scope, false);
    let ck = v8_str(scope, "_constructed");
    let _ = sheet.define_own_property(
        scope,
        ck.into(),
        fl.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    let parsed = parse_sheet_rules_impl(scope, global, css_text, sheet.into());
    let _ = call_global(scope, global, "__cssSetRules", &[sheet.into(), parsed]);

    let owner_media = Local::<v8::Object>::try_from(owner_node)
        .ok()
        .and_then(|el| {
            let mk = v8_str(scope, "media");
            call_method(scope, el, "getAttribute", &[mk.into()])
        })
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let media = make_real_media_list(scope, global, &owner_media);

    if let Some(st) = ss_state(scope, global, wm_slot, sheet, true) {
        let null_v = v8::null(scope);
        let tp = v8_str(scope, "text/css");
        set_prop(scope, st, "href", href);
        set_prop(scope, st, "ownerNode", owner_node);
        set_prop(scope, st, "type", tp.into());
        set_prop(scope, st, "parentStyleSheet", null_v.into());
        set_prop(scope, st, "title", null_v.into());
        set_prop(scope, st, "media", media);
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
        let connected = get_prop(scope, el, "isConnected")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        if !connected
            || get_prop(scope, el, "_ditingLinkPending").is_some_and(|v| v.boolean_value(scope))
        {
            ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
            return;
        }
        // HTML §4.2.4.11 (`link-disabled`): a `<link rel="stylesheet" disabled>`
        // produces no stylesheet (`link.sheet === null`) and is omitted from
        // `document.styleSheets`.
        let dk = v8_str(scope, "disabled");
        let has_dis_attr = call_method(scope, el, "hasAttribute", &[dk.into()])
            .is_some_and(|v| v.boolean_value(scope));
        if has_dis_attr {
            let undef = v8::undefined(scope);
            set_prop(scope, el, "_sheetObj", undef.into());
            ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
            return;
        }
        let explicitly_enabled = super::css_state_d2::is_link_explicitly_enabled(scope, global, el);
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
        let mut body_val = bodies
            .get(scope, abs_v.into())
            .filter(|v| !v.is_null_or_undefined());
        if body_val.is_none() {
            let null_v = v8::null(scope);
            set_prop(scope, state, "extMap", null_v.into());
            let refreshed = ext_sheet_bodies_impl(scope, global, state);
            body_val = refreshed
                .get(scope, abs_v.into())
                .filter(|v| !v.is_null_or_undefined());
        }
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
                let is_alt = rel.split_whitespace().any(|t| t == "alternate");
                let tk = v8_str(scope, "title");
                let has_title = call_method(scope, el, "getAttribute", &[tk.into()])
                    .filter(|v| v.is_string())
                    .is_some_and(|v| !v.to_rust_string_lossy(scope).is_empty());
                if is_alt && has_title && !explicitly_enabled {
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
    let global = scope.get_current_context().global(scope);
    let val = super::adopted_sheets_d1h::get_or_create_adopted_proxy(scope, global, args.this());
    ReturnValue::from_function_callback_info(info).set(val);
}

unsafe extern "C" fn cb_doc_adopted_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let _ = call_global(scope, global, "__adoptedSet", &[this.into(), args.get(0)]);
}

pub fn install_cssom_sheets(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    install_hidden_val(scope, global, "__diting_ssWm", wm.into());
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let wm_v: Local<v8::Value> = v8::Integer::new(scope, wm_slot).into();
    install_hidden_val(scope, global, "__diting_ssWmSlot", wm_v);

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
// 3. CSS.supports strict wrapper + Cluster 1 live DOM state & <link disabled>
// ============================================================================

unsafe extern "C" fn cb_css_supports_v2(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'supports' on 'CSS': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if args.length() >= 2 {
        let Some(p_js) = args.get(0).to_string(scope) else {
            return;
        };
        let Some(v_js) = args.get(1).to_string(scope) else {
            return;
        };
        let prop = p_js.to_rust_string_lossy(scope);
        if prop.is_empty() || prop != prop.trim() || prop == "--" {
            rv.set_bool(false);
            return;
        }
        if let Some(orig) = read_patch_slot(scope, global, slot)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(res) = orig.call(scope, args.this().into(), &[p_js.into(), v_js.into()]) {
                rv.set(res);
            }
        }
        return;
    }
    if let Some(orig) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(res) = orig.call(scope, args.this().into(), &[args.get(0)]) {
            rv.set(res);
        }
    }
}

pub(super) fn call_dom_state_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    op_name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let ops =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let res = {
        v8::tc_scope!(let tc, scope);
        let r = call_method(tc, ops, op_name, args);
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            r
        }
    };
    if matches!(
        op_name,
        "op_set_modal_dialog"
            | "op_set_focus_visible"
            | "op_set_active_node"
            | "op_set_user_interacted"
    ) {
        let cur = get_prop(scope, global, "_ditingMutationEpoch")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        let next = v8::Number::new(scope, cur + 1.0);
        set_prop(scope, global, "_ditingMutationEpoch", next.into());
    }
    res
}

unsafe extern "C" fn cb_dispatch_event_state_hook(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let Some(orig) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let mut dispatch_etype = String::new();
    let ev = args.get(0);
    if let Ok(ev_obj) = Local::<v8::Object>::try_from(ev) {
        if !ev.is_null() {
            let etype = get_prop(scope, ev_obj, "type")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            super::css_state_d2::on_dispatch_event_pre(scope, global, this, &etype);
            dispatch_etype = etype.clone();
            match etype.as_str() {
                "keydown" => {
                    let key = get_prop(scope, ev_obj, "key")
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let pure_mod = matches!(
                        key.as_str(),
                        "Shift"
                            | "Control"
                            | "Alt"
                            | "Meta"
                            | "AltGraph"
                            | "CapsLock"
                            | "NumLock"
                            | "ScrollLock"
                    );
                    if !pure_mod {
                        let neg1 = v8::Integer::new(scope, -1);
                        let tr = v8::Boolean::new(scope, true);
                        let fl = v8::Boolean::new(scope, false);
                        let one = v8::Integer::new(scope, 1);
                        let _ = call_dom_state_op(
                            scope,
                            global,
                            "op_set_focus_visible",
                            &[neg1.into(), tr.into(), fl.into(), one.into()],
                        );
                    }
                }
                "pointerdown" | "mousedown" => {
                    let neg1 = v8::Integer::new(scope, -1);
                    let tr = v8::Boolean::new(scope, true);
                    let fl = v8::Boolean::new(scope, false);
                    let zero = v8::Integer::new(scope, 0);
                    let _ = call_dom_state_op(
                        scope,
                        global,
                        "op_set_focus_visible",
                        &[neg1.into(), tr.into(), fl.into(), zero.into()],
                    );
                    if let Some(nid) =
                        get_prop(scope, this, "_nid").and_then(|v| v.int32_value(scope))
                    {
                        let nv = v8::Integer::new(scope, nid);
                        let _ =
                            call_dom_state_op(scope, global, "op_set_active_node", &[nv.into()]);
                    }
                }
                "pointerup" | "mouseup" | "pointercancel" => {
                    let neg1 = v8::Integer::new(scope, -1);
                    let _ = call_dom_state_op(scope, global, "op_set_active_node", &[neg1.into()]);
                }
                _ => {}
            }
        }
    }
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    if let Some(res) = orig.call(scope, this.into(), &argv) {
        if !dispatch_etype.is_empty() {
            let ok = res.boolean_value(scope);
            super::css_state_d2::on_dispatch_event_post(scope, global, this, &dispatch_etype, ok);
        }
        rv.set(res);
    }
}

unsafe extern "C" fn cb_link_disabled_set_hook(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let val = args.get(0).boolean_value(scope);
    let dk = v8_str(scope, "disabled");
    let had_dis_attr = call_method(scope, this, "hasAttribute", &[dk.into()])
        .is_some_and(|v| v.boolean_value(scope));
    if val {
        detach_link_sheet_obj(scope, global, this);
    }
    if let Some(orig) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let bv = v8::Boolean::new(scope, val);
        let _ = orig.call(scope, this.into(), &[bv.into()]);
    }
    if !val {
        if had_dis_attr {
            super::css_state_d2::mark_link_explicitly_enabled(scope, global, this);
            if get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
                super::css_state_d2::unclaim_link_nid(scope, global, this);
                let _ = call_global(
                    scope,
                    global,
                    "__prepareInsertedStylesheetLink",
                    &[this.into()],
                );
            }
        }
        if let Some(sh) =
            get_prop(scope, this, "_sheetObj").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let fl = v8::Boolean::new(scope, false);
            set_prop(scope, sh, "disabled", fl.into());
        }
    }
}

fn wrap_proto_method(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctor_name: &str,
    method_name: &str,
    arity: i32,
    cb: RawCb,
) {
    let Some(proto) = get_prop(scope, global, ctor_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig) =
        get_prop(scope, proto, method_name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let slot = alloc_patch_slot(scope, global, orig.into());
    let wrapped = super::v8_util::mk_i32_fn(scope, cb, method_name, arity, slot);
    let k = v8_str(scope, method_name);
    let mut d = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
    d.set_configurable(true);
    d.set_enumerable(true);
    let _ = proto.define_property(scope, k.into(), &d);
    let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
}

pub(super) fn install_css_and_state_hooks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(css_obj) =
        get_prop(scope, global, "CSS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(orig) = get_prop(scope, css_obj, "supports")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let slot = alloc_patch_slot(scope, global, orig.into());
            let wrapped = super::v8_util::mk_i32_fn(scope, cb_css_supports_v2, "supports", 1, slot);
            let k = v8_str(scope, "supports");
            let mut d = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
            d.set_configurable(true);
            d.set_enumerable(true);
            let _ = css_obj.define_property(scope, k.into(), &d);
            let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
        }
        let tag_sym: Local<v8::Name> = v8::Symbol::get_to_string_tag(scope).into();
        let tag_val = v8_str(scope, "CSS");
        let mut td = v8::PropertyDescriptor::new_from_value_writable(tag_val.into(), false);
        td.set_configurable(true);
        td.set_enumerable(false);
        let _ = css_obj.define_property(scope, tag_sym, &td);
    }

    if let Some(link_proto) = get_prop(scope, global, "HTMLLinkElement")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let dk = v8_str(scope, "disabled");
        if let Some(desc_obj) = get_prop(scope, global, "Object")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| {
                call_method(
                    scope,
                    o,
                    "getOwnPropertyDescriptor",
                    &[link_proto.into(), dk.into()],
                )
            })
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let orig_get =
                get_prop(scope, desc_obj, "get").unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(orig_set) = get_prop(scope, desc_obj, "set")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let slot = alloc_patch_slot(scope, global, orig_set.into());
                let wrapped_set = super::v8_util::mk_i32_fn(
                    scope,
                    cb_link_disabled_set_hook,
                    "set disabled",
                    1,
                    slot,
                );
                let mut d = v8::PropertyDescriptor::new_from_get_set(orig_get, wrapped_set.into());
                d.set_configurable(true);
                d.set_enumerable(true);
                let _ = link_proto.define_property(scope, dk.into(), &d);
                let _ = call_global(scope, global, "_markNative", &[wrapped_set.into()]);
            }
        }
    }

    if let Some(mut_set) = get_prop(scope, global, "_DOM_MUTATION_COMMANDS")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let cm = v8_str(scope, "ce_mark");
        let _ = mut_set.add(scope, cm.into());
    }

    wrap_proto_method(scope, global, "HTMLElement", "focus", 0, cb_elem_focus_hook);
    wrap_proto_method(scope, global, "HTMLElement", "blur", 0, cb_elem_blur_hook);
    wrap_proto_method(
        scope,
        global,
        "EventTarget",
        "dispatchEvent",
        1,
        cb_dispatch_event_state_hook,
    );
    // Keep `window.dispatchEvent === EventTarget.prototype.dispatchEvent`:
    // `dom_shims_d1d` copies `dispatchEvent` onto `global` and `apply_global_surface`
    // relocates it onto `Object.getPrototypeOf(global)` (and `_IframeWindow.prototype`)
    // before `install_adopted_sheets` runs.
    if let Some(etp) = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(etp_de) = get_prop(scope, etp, "dispatchEvent") {
            let dk = v8_str(scope, "dispatchEvent");
            let mut cur = Some(global);
            for _ in 0..8 {
                let Some(obj) = cur else { break };
                if obj.strict_equals(etp.into()) {
                    break;
                }
                if obj.has_own_property(scope, dk.into()) == Some(true) {
                    let _ = obj.define_own_property(
                        scope,
                        dk.into(),
                        etp_de,
                        v8::PropertyAttribute::NONE,
                    );
                }
                cur = obj
                    .get_prototype(scope)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            }
            for cname in ["Window", "_IframeWindow"] {
                if let Some(proto) = get_prop(scope, global, cname)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|c| get_prop(scope, c, "prototype"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if proto.has_own_property(scope, dk.into()) == Some(true) {
                        let _ = proto.define_own_property(
                            scope,
                            dk.into(),
                            etp_de,
                            v8::PropertyAttribute::NONE,
                        );
                    }
                }
            }
        }
    }
    super::css_state_d2::install_phase9a_state_hooks(scope, global);
}
