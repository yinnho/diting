//! StyleSheet/CSSStyleSheet (`cssom_sheets.js`).
//! Constructable `adoptedStyleSheets` lives in `adopted_sheets_d1h.rs`.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{priv_call, priv_get_arr, priv_get_fn, priv_set};
use v8::{self, Local};

pub use super::adopted_sheets::install_adopted_sheets;
use super::adopted_sheets::{
    cb_adopted_proxy_trap, cb_adopted_resync, cb_adopted_set, cb_adopted_wrap_method,
    cb_elem_blur_hook, cb_elem_focus_hook, cb_shadow_stylesheets_get,
};
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::window::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_stylesheet_ctor, cb_ss_field_get, cb_ss_media_get, cb_ss_media_set, cb_ss_title_get,
    cb_ss_disabled_set, cb_css_stylesheet_ctor, cb_ext_sheet_bodies, cb_ext_sheets_map_get,
    cb_ext_sheets_map_set, cb_parse_sheet_rules, cb_sheet_from_css_text, cb_element_sheet,
    cb_sheet_list, cb_doc_adopted_get, cb_doc_adopted_set, cb_adopted_resync, cb_adopted_set,
    cb_adopted_wrap_method, cb_adopted_proxy_trap, cb_shadow_stylesheets_get,
    cb_css_supports_v2, cb_elem_focus_hook, cb_elem_blur_hook, cb_dispatch_event_state_hook,
    cb_link_disabled_set_hook,
);

webidl_cb!(fn cb_ext_sheets_map_get(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let out = read_slot_obj(scope, global, slot)
        .and_then(|st| get_prop(scope, st, "extMap"))
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(out);
});

webidl_cb!(fn cb_ext_sheets_map_set(scope, global, args) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(st) = read_slot_obj(scope, global, slot) {
        set_prop(scope, st, "extMap", args.get(0));
    }
});

pub(crate) use crate::webidl::core::v8_util::read_slot_obj;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_str, idx_i32, idx_obj, prop_bool, prop_fn, prop_i32, prop_obj,
    prop_str, set_prop_bool, set_prop_str, webidl_cb, wrap_proto_method,
};

// ============================================================================
// 2. cssom_sheets.js
// ============================================================================

const PRIV_SS_STATE: &str = "diting:ss_state";

fn ss_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    _slot: i32,
    this: Local<'_, v8::Object>,
    create: bool,
) -> Option<Local<'s, v8::Object>> {
    let pk = sheet_priv(scope, PRIV_SS_STATE);
    if let Some(st) = this.get_private(scope, pk).and_then(as_obj) {
        return Some(st);
    }
    if !create {
        return None;
    }
    let st = v8::Object::new(scope);
    let _ = this.set_private(scope, pk, st.into());
    Some(st)
}

webidl_cb!(fn cb_stylesheet_ctor(scope, args) {
    let nt_name = as_obj(args.new_target())
        .and_then(|o| get_prop(scope, o, "name"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "StyleSheet".to_string());
    throw_type_error(
        scope,
        &format!("Failed to construct '{nt_name}': Illegal constructor"),
    );
});

const SS_FIELDS: &[(&str, Option<&str>, bool)] = &[
    ("href", None, false),
    ("ownerNode", None, false),
    ("parentStyleSheet", None, false),
    ("type", Some("text/css"), false),
    ("disabled", None, true),
];

webidl_cb!(fn cb_ss_field_get(scope, global, args, mut rv) {
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let Some(&(field, default_str, as_bool)) = SS_FIELDS.get(op as usize) else {
        return;
    };
    let val = ss_state(scope, global, 0, args.this(), false)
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
    rv.set(out);
});
pub(crate) fn set_sheet_import_links(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
    parent_sheet: Local<'_, v8::Value>,
    href: Local<'_, v8::Value>,
    media: Local<'_, v8::Value>,
) {
    let Some(st) = ss_state(scope, global, 0, sheet, true) else {
        return;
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

pub(crate) fn clear_sheet_import_links(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
) {
    let null_v = v8::null(scope);
    if let Some(st) = ss_state(scope, global, 0, sheet, false) {
        set_prop(scope, st, "parentStyleSheet", null_v.into());
    }
    if let Some(cs) = Some(crate::webidl::core::runtime_shims::ensure_lift_slot(
        scope, sheet,
    )) {
        set_prop(scope, cs, "ownerRule", null_v.into());
    }
}

pub(crate) fn detach_style_sheet_obj(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if let Some(sh) = prop_obj(scope, el, "_sheetObj") {
        if let Some(st) = ss_state(scope, global, 0, sh, false) {
            let null_v = v8::null(scope);
            set_prop(scope, st, "ownerNode", null_v.into());
            set_prop(scope, st, "parentStyleSheet", null_v.into());
        }
        clear_sheet_import_links(scope, global, sh);
    }
    let undef = v8::undefined(scope);
    set_prop(scope, el, "_sheetObj", undef.into());
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        let k = format!("\u{0}style:{nid}");
        crate::document::ext_sheet_put(scope, &k, "");
    }
}

pub(crate) fn detach_link_sheet_obj(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if let Some(sh) = prop_obj(scope, el, "_sheetObj") {
        if let Some(st) = ss_state(scope, global, 0, sh, false) {
            let null_v = v8::null(scope);
            set_prop(scope, st, "ownerNode", null_v.into());
        }
    }
    let undef = v8::undefined(scope);
    set_prop(scope, el, "_sheetObj", undef.into());
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        let k = format!("\u{0}link:{nid}");
        crate::document::ext_sheet_put(scope, &k, "");
    }
}

fn make_real_media_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    text: &str,
) -> Local<'s, v8::Value> {
    let tv = v8_str(scope, text);
    if let Some(ml) = priv_call(scope, global, b"diting#g:makeMediaList", &[tv.into()]) {
        if ml.is_object() {
            return ml;
        }
    }
    let media = v8::Object::new(scope);
    let zero = v8::Integer::new(scope, 0);
    let empty = v8_str(scope, "");
    let undef = v8::undefined(scope);
    let f_item = mk_fn(
        scope,
        crate::webidl::core::v8_util::cb_ret_null,
        "item",
        0,
        undef.into(),
    );
    let f_app = mk_fn(
        scope,
        crate::webidl::core::v8_util::cb_noop,
        "appendMedium",
        0,
        undef.into(),
    );
    let f_del = mk_fn(
        scope,
        crate::webidl::core::v8_util::cb_noop,
        "deleteMedium",
        0,
        undef.into(),
    );
    set_prop(scope, media, "length", zero.into());
    set_prop(scope, media, "item", f_item.into());
    set_prop(scope, media, "mediaText", empty.into());
    set_prop(scope, media, "appendMedium", f_app.into());
    set_prop(scope, media, "deleteMedium", f_del.into());
    media.into()
}

webidl_cb!(fn cb_ss_media_get(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    if let Some(st) = ss_state(scope, global, slot, this, true) {
        if let Some(v) = get_prop(scope, st, "media").filter(|v| v.is_object()) {
            rv.set(v);
            return;
        }
        let init_text = prop_str(scope, st, "mediaInitText").unwrap_or_default();
        let ml = make_real_media_list(scope, global, &init_text);
        set_prop(scope, st, "media", ml);
        rv.set(ml);
        return;
    }
    rv.set_null();
});
webidl_cb!(fn cb_ss_media_set(scope, global, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    // CSSOM `[PutForwards=mediaText] readonly attribute MediaList media;`:
    // setting `sheet.media = str` forwards to `sheet.media.mediaText = str`.
    if let Some(st) = ss_state(scope, global, slot, this, true) {
        let ml = match prop_obj(scope, st, "media") {
            Some(existing) => existing,
            None => {
                let created = make_real_media_list(scope, global, "");
                set_prop(scope, st, "media", created);
                let obj = as_obj(created)?;
                obj
            }
        };
        set_prop(scope, ml, "mediaText", args.get(0));
    }
});
webidl_cb!(fn cb_ss_title_get(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(st) = ss_state(scope, global, slot, args.this(), false) {
        if let Some(owner) = get_prop(scope, st, "ownerNode")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(as_obj)
        {
            let tk = v8_str(scope, "title");
            if let Some(tv) =
                call_method(scope, owner, "getAttribute", &[tk.into()]).filter(|v| v.is_string())
            {
                let s = tv.to_rust_string_lossy(scope);
                if !s.is_empty() {
                    rv.set(tv);
                    return;
                }
            }
            rv.set_null();
            return;
        }
        if let Some(tv) = get_prop(scope, st, "title").filter(|v| v.is_string()) {
            let s = tv.to_rust_string_lossy(scope);
            if !s.is_empty() {
                rv.set(tv);
                return;
            }
        }
    }
    rv.set_null();
});
webidl_cb!(fn cb_ss_disabled_set(scope, global, args) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let next = args.get(0).boolean_value(scope);
    if let Some(st) = ss_state(scope, global, slot, this, true) {
        let prev = prop_bool(scope, st, "disabled");
        set_prop_bool(scope, st, "disabled", next);
        if prev != next {
            let _ = call_method(scope, this, "_cssomChanged", &[]);
        }
    }
});

webidl_cb!(pub(crate) fn cb_css_stylesheet_ctor(scope, global, args) {
    let (slot, bound_doc) = if let Some(pair) = as_arr(args.data()) {
        (
            idx_i32(scope, pair, 0).unwrap_or(-1),
            idx_obj(scope, pair, 1),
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
        let Some(opt_obj) = as_obj(opt_arg) else {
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
                if let Some(mo) = as_obj(mv) {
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

    let ctor_doc_opt = bound_doc.or_else(|| prop_obj(scope, global, "document"));
    let doc_base = ctor_doc_opt
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .or_else(|| {
            prop_obj(scope, global, "location")
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string() && v.boolean_value(scope))
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    let resolved_base_url = if let Some(ref bu) = opt_base_url {
        let Some(resolved) =
            crate::webidl::iframe::iframe_scripts::script_resolve_url_safe(scope, global, &doc_base, bu)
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
    if let Some(cs) =
        Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this))
    {
        set_prop(scope, cs, "cssRules", rules.into());
        let null_v = v8::null(scope);
        set_prop(scope, cs, "ownerRule", null_v.into());
    }
    if let Some(st) = ss_state(scope, global, slot, this, true) {
        set_prop_bool(scope, st, "disabled", opt_disabled);
        set_prop_str(scope, st, "mediaInitText", &opt_media_text);
        if priv_get_fn(scope, global, b"diting#g:makeMediaList").is_some() {
            let ml = make_real_media_list(scope, global, &opt_media_text);
            set_prop(scope, st, "media", ml);
        }
        if let Some(bu) = opt_base_url {
            set_prop_str(scope, st, "baseURL", &bu);
        }
    }
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
});

fn ext_sheet_bodies_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    state: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(cached) = prop_obj(scope, state, "extMap") {
        return cached;
    }
    let map_obj = v8::Object::new(scope);
    if let Some(entries) = crate::document::ext_sheets(scope) {
        for (k, v) in entries {
            let ks = v8_str(scope, &k);
            let vs = v8_str(scope, &v);
            let _ = map_obj.set(scope, ks.into(), vs.into());
        }
    }
    set_prop(scope, state, "extMap", map_obj.into());
    map_obj
}

webidl_cb!(fn cb_ext_sheet_bodies(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(state) = read_slot_obj(scope, global, slot) {
        let m = ext_sheet_bodies_impl(scope, global, state);
        rv.set(m.into());
    }
});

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

webidl_cb!(fn cb_parse_sheet_rules(scope, global, args, mut rv) {
    let out = parse_sheet_rules_impl(scope, global, args.get(0), args.get(1));
    rv.set(out);
});

fn sheet_from_css_text_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    wm_slot: i32,
    owner_node: Local<'s, v8::Value>,
    href: Local<'s, v8::Value>,
    css_text: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let ctor = prop_fn(scope, global, "CSSStyleSheet")?;
    let sheet = ctor.new_instance(scope, &[])?;
    let fl = v8::Boolean::new(scope, false);
    let ck = v8_str(scope, "_constructed");
    let _ = sheet.define_own_property(
        scope,
        ck.into(),
        fl.into(),
        v8::PropertyAttribute::DONT_ENUM,
    );
    if let Some(owner_doc) = as_obj(owner_node).and_then(|el| {
        get_prop(scope, el, "ownerDocument")
            .or_else(|| get_prop(scope, el, "_ownerDoc"))
            .filter(|v| v.is_object() && !v.is_null())
    }) {
        let dk = v8_str(scope, "_ownerDoc");
        let _ = sheet.define_own_property(
            scope,
            dk.into(),
            owner_doc,
            v8::PropertyAttribute::DONT_ENUM,
        );
    }
    let parsed = parse_sheet_rules_impl(scope, global, css_text, sheet.into());
    let _ = call_global(scope, global, "__cssSetRules", &[sheet.into(), parsed]);

    let owner_media = as_obj(owner_node)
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

webidl_cb!(fn cb_sheet_from_css_text(scope, global, args, mut rv) {
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(sheet) = sheet_from_css_text_impl(
        scope,
        global,
        wm_slot,
        args.get(0),
        args.get(1),
        args.get(2),
    ) {
        rv.set(sheet.into());
    }
});

webidl_cb!(fn cb_element_sheet(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(state) = read_slot_obj(scope, global, slot) else {
        rv.set_null();
        return;
    };
    let wm_slot = prop_i32(scope, state, "wmSlot").unwrap_or(-1);
    let Some(el) = as_obj(args.get(0)) else {
        rv.set_null();
        return;
    };
    let nt = prop_i32(scope, el, "nodeType").unwrap_or(0);
    if nt != 1 {
        rv.set_null();
        return;
    }
    let tag = get_prop(scope, el, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_lowercase())
        .unwrap_or_default();

    if tag == "style" {
        let connected = prop_bool(scope, el, "isConnected");
        if !connected {
            rv.set_null();
            return;
        }
        let tk = v8_str(scope, "type");
        let ty = call_method(scope, el, "getAttribute", &[tk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope).trim().to_lowercase())
            .unwrap_or_default();
        if !ty.is_empty() && ty != "text/css" {
            rv.set_null();
            return;
        }
        let css = get_prop(scope, el, "textContent")
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let key = format!("\0style\0{css}");
        let mut preserve_disabled = false;
        if let Some(existing) = prop_obj(scope, el, "_sheetObj") {
            let is_edited = prop_bool(scope, existing, "_cssomEdited");
            if is_edited {
                let active = crate::dom_wrapper::dom_node_nid_opt(scope, el)
                    .is_some_and(|nid_v| {
                        let nid_s = nid_v.to_rust_string_lossy(scope);
                        let k = format!("\0style:{nid_s}");
                        crate::document::has_ext_sheet(scope, &k)
                    });
                if active {
                    rv.set(existing.into());
                    return;
                }
            } else {
                let ex_key = ss_state(scope, global, wm_slot, existing, false)
                    .and_then(|st| get_prop(scope, st, "key"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope));
                if ex_key.as_deref() == Some(key.as_str()) {
                    rv.set(existing.into());
                    return;
                }
            }
            preserve_disabled = prop_bool(scope, existing, "disabled");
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
                set_prop_str(scope, st, "key", &key);
                if preserve_disabled {
                    set_prop_bool(scope, st, "disabled", true);
                }
            }
            set_prop(scope, el, "_sheetObj", sheet.into());
            rv.set(sheet.into());
            return;
        }
        rv.set_null();
        return;
    }

    if tag == "link" {
        let connected = prop_bool(scope, el, "isConnected");
        if !connected || prop_bool(scope, el, "_ditingLinkPending") {
            rv.set_null();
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
            rv.set_null();
            return;
        }
        let explicitly_enabled = super::css_state::is_link_explicitly_enabled(scope, global, el);
        let rk = v8_str(scope, "rel");
        let rel = call_method(scope, el, "getAttribute", &[rk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope).to_lowercase())
            .unwrap_or_default();
        if !rel.split_whitespace().any(|t| t == "stylesheet") {
            rv.set_null();
            return;
        }
        let hk = v8_str(scope, "href");
        let raw_href = call_method(scope, el, "getAttribute", &[hk.into()])
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope));
        let Some(raw_v) = raw_href else {
            rv.set_null();
            return;
        };
        let abs_opt: Option<String> = {
            v8::tc_scope!(let tc, scope);
            let owner_doc = crate::webidl::core::v8_util::owner_doc_get(tc, el.into())
                .and_then(as_obj)
                .or_else(|| prop_obj(tc, el, "ownerDocument"));
            let base = owner_doc
                .and_then(|od| {
                    if prop_obj(tc, od, "_iframeEl").is_some() {
                        let u = crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(
                            tc, global, od,
                        );
                        (!u.is_empty()).then(|| v8_str(tc, &u).into())
                    } else {
                        get_prop(tc, od, "baseURI")
                            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(tc))
                    }
                })
                .or_else(|| {
                    prop_obj(tc, global, "document")
                        .and_then(|d| get_prop(tc, d, "baseURI"))
                        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(tc))
                })
                .or_else(|| prop_obj(tc, global, "location").and_then(|l| get_prop(tc, l, "href")))
                .unwrap_or_else(|| v8_str(tc, "about:blank").into());
            let url_ctor = prop_fn(tc, global, "URL");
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
            rv.set_null();
            return;
        };
        let bodies = ext_sheet_bodies_impl(scope, global, state);
        let abs_v = v8_str(scope, &abs);
        let rej_k = v8_str(scope, &format!("\u{0}rejected_sheet:{abs}"));
        let dirty_k = v8_str(scope, &format!("\u{0}dirty_sheet:{abs}"));
        let mut body_val = bodies
            .get(scope, abs_v.into())
            .filter(|v| !v.is_null_or_undefined());
        let mut is_rejected = bodies
            .get(scope, rej_k.into())
            .is_some_and(|v| v.is_string() && v.boolean_value(scope));
        let mut is_dirty = bodies
            .get(scope, dirty_k.into())
            .is_some_and(|v| v.is_string() && v.boolean_value(scope));
        if body_val.is_none() && !is_rejected {
            let null_v = v8::null(scope);
            set_prop(scope, state, "extMap", null_v.into());
            let refreshed = ext_sheet_bodies_impl(scope, global, state);
            body_val = refreshed
                .get(scope, abs_v.into())
                .filter(|v| !v.is_null_or_undefined());
            is_rejected = refreshed
                .get(scope, rej_k.into())
                .is_some_and(|v| v.is_string() && v.boolean_value(scope));
            is_dirty = refreshed
                .get(scope, dirty_k.into())
                .is_some_and(|v| v.is_string() && v.boolean_value(scope));
        }
        let origin_dirty = is_rejected || is_dirty;
        let bv = match body_val {
            Some(v) => v,
            None if is_rejected => v8_str(scope, "").into(),
            None => {
                rv.set_null();
                return;
            }
        };
        let blen = bv.to_string(scope).map(|s| s.length()).unwrap_or(0);
        let key = format!("\0link\0{abs}\0{blen}\0{}", u8::from(origin_dirty));
        if let Some(existing) = prop_obj(scope, el, "_sheetObj") {
            let is_edited = prop_bool(scope, existing, "_cssomEdited");
            if is_edited {
                let active = crate::dom_wrapper::dom_node_nid_opt(scope, el)
                    .is_some_and(|nid_v| {
                        let nid_s = nid_v.to_rust_string_lossy(scope);
                        let k = format!("\0link:{nid_s}");
                        crate::document::has_ext_sheet(scope, &k)
                    });
                if active {
                    rv.set(existing.into());
                    return;
                }
            }
            let ex_key = ss_state(scope, global, wm_slot, existing, false)
                .and_then(|st| get_prop(scope, st, "key"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope));
            if ex_key.as_deref() == Some(key.as_str()) {
                rv.set(existing.into());
                return;
            }
        }
        if let Some(sheet) =
            sheet_from_css_text_impl(scope, global, wm_slot, el.into(), abs_v.into(), bv)
        {
            if let Some(st) = ss_state(scope, global, wm_slot, sheet, true) {
                set_prop_str(scope, st, "key", &key);
                let is_alt = rel.split_whitespace().any(|t| t == "alternate");
                let tk = v8_str(scope, "title");
                let has_title = call_method(scope, el, "getAttribute", &[tk.into()])
                    .filter(|v| v.is_string())
                    .is_some_and(|v| !v.to_rust_string_lossy(scope).is_empty());
                if is_alt && has_title && !explicitly_enabled {
                    set_prop_bool(scope, st, "disabled", true);
                }
            }
            if origin_dirty {
                let tr = v8::Boolean::new(scope, true);
                install_hidden_val(scope, sheet, "_originDirty", tr.into());
            }
            set_prop(scope, el, "_sheetObj", sheet.into());
            rv.set(sheet.into());
            return;
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_sheet_list(scope, global, args, mut rv) {
    rv_opt(&mut rv, priv_call(scope, global, b"diting#g:mkSheetList", &[args.get(0)]));
});

webidl_cb!(fn cb_doc_adopted_get(scope, global, args, mut rv) {
    let val = super::adopted_sheets::get_or_create_adopted_proxy(scope, global, args.this());
    rv.set(val);
});

webidl_cb!(fn cb_doc_adopted_set(scope, global, args) {
    let this = args.this();
    let _ = call_global(scope, global, "__adoptedSet", &[this.into(), args.get(0)]);
});

pub fn install_cssom_sheets(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let wm_v: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    priv_set(scope, global, b"diting#g:ssWmSlot", wm_v);

    let ss_ctor = mk_ctor(scope, cb_stylesheet_ctor, "StyleSheet", 0, wm_v);
    let ss_proto = prop_obj(scope, ss_ctor.into(), "prototype");
    if let Some(p) = ss_proto {
        let op0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        let op1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        let op2: Local<v8::Value> = v8::Integer::new(scope, 2).into();
        let op3: Local<v8::Value> = v8::Integer::new(scope, 3).into();
        let op4: Local<v8::Value> = v8::Integer::new(scope, 4).into();
        def_acc_data(scope, p, "href", cb_ss_field_get, None, Some(op0));
        def_acc_data(
            scope,
            p,
            "media",
            cb_ss_media_get,
            Some(cb_ss_media_set),
            Some(wm_v),
        );
        def_acc_data(scope, p, "ownerNode", cb_ss_field_get, None, Some(op1));
        def_acc_data(
            scope,
            p,
            "parentStyleSheet",
            cb_ss_field_get,
            None,
            Some(op2),
        );
        def_acc_data(scope, p, "title", cb_ss_title_get, None, Some(wm_v));
        def_acc_data(scope, p, "type", cb_ss_field_get, None, Some(op3));
        def_acc_data(
            scope,
            p,
            "disabled",
            cb_ss_field_get,
            Some(cb_ss_disabled_set),
            Some(op4),
        );
    }
    set_prop(scope, global, "StyleSheet", ss_ctor.into());

    let css_ctor = mk_ctor(scope, cb_css_stylesheet_ctor, "CSSStyleSheet", 0, wm_v);
    let _ = css_ctor.set_prototype(scope, ss_ctor.into());
    if let (Some(cp), Some(sp)) = (prop_obj(scope, css_ctor.into(), "prototype"), ss_proto) {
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
        if let Some(hl) = priv_get_arr(scope, global, b"diting#g:hide_list") {
            let idx = hl.length();
            hl.set_index(scope, idx, em_k.into());
        }
    }

    if let Some(doc_proto) = prop_obj(scope, global, "Document")
        .and_then(|d| get_prop(scope, d, "prototype"))
        .and_then(as_obj)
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

webidl_cb!(fn cb_css_supports_v2(scope, args, mut rv) -> Option<()> {
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'supports' on 'CSS': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if args.length() >= 2 {
        let p_js = args.get(0).to_string(scope)?;
        let v_js = args.get(1).to_string(scope)?;
        let prop = p_js.to_rust_string_lossy(scope);
        if prop.is_empty() || prop != prop.trim() || prop == "--" {
            rv.set_bool(false);
            return None;
        }
        if let Some(orig) = read_patch_slot(scope, global, slot).and_then(as_fn) {
            rv_opt(&mut rv, orig.call(scope, args.this().into(), &[p_js.into(), v_js.into()]));
        }
        return None;
    }
    if let Some(orig) = read_patch_slot(scope, global, slot).and_then(as_fn) {
        rv_opt(&mut rv, orig.call(scope, args.this().into(), &[args.get(0)]));
    }
});

pub(crate) fn call_dom_state_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    op_name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let ops = prop_obj(scope, global, "_OPS")?;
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
    if matches!(op_name, "op_set_modal_dialog") {
        crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
    }
    res
}

webidl_cb!(fn cb_dispatch_event_state_hook(scope, global, args, mut rv) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let orig = read_patch_slot(scope, global, slot).and_then(as_fn)?;
    let mut is_reset = false;
    let mut trusted_select_click_nid: Option<i32> = None;
    let ev = args.get(0);
    if let Some(ev_obj) = as_obj(ev) {
        if let Some(tv) = get_prop(scope, ev_obj, "type").and_then(as_str) {
            let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 64];
            let etype = tv.to_rust_cow_lossy(scope, &mut buf);
            match etype.as_ref() {
                "input" | "change" | "blur" | "focusout" | "submit" => {
                    super::css_state::on_dispatch_event_pre(scope, global, this, &etype);
                    if etype == "blur" {
                        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                            d.set_open_picker(-1)
                        });
                    }
                }
                "reset" => {
                    is_reset = true;
                }
                "keydown" => {
                    let key = prop_str(scope, ev_obj, "key").unwrap_or_default();
                    if key == "Escape" {
                        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                            d.set_open_picker(-1)
                        });
                    }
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
                        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                            d.set_focus_visible(-1, true, false, 1)
                        });
                    }
                }
                "pointerover" | "mouseover" | "pointermove" | "mousemove" => {
                    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, this) {
                        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                            d.set_hovered_node(nid)
                        });
                    }
                }
                "pointerout" | "mouseout" => {
                    let rel = get_prop(scope, ev_obj, "relatedTarget")
                        .filter(|v| v.is_object() && !v.is_null())
                        .and_then(as_obj)
                        .and_then(|o| crate::dom_wrapper::dom_node_nid(scope, o));
                    let next_nid = rel.unwrap_or(-1);
                    crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                        d.set_hovered_node(next_nid)
                    });
                }
                "pointerdown" | "mousedown" => {
                    crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                        d.set_focus_visible(-1, true, false, 0)
                    });
                    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, this) {
                        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                            d.set_active_node(nid)
                        });
                        crate::webidl::dom::dom_shims_core::sync_active_label_control(scope, this);
                    }
                }
                "pointerup" | "mouseup" | "pointercancel" => {
                    crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                        d.set_active_node(-1)
                    });
                }
                "click"
                    if prop_bool(scope, ev_obj, "isTrusted")
                        && prop_str(scope, this, "localName").as_deref() == Some("select") =>
                {
                    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, this) {
                        let mk = v8_str(scope, "multiple");
                        let is_mult = call_method(scope, this, "hasAttribute", &[mk.into()])
                            .is_some_and(|v| v.boolean_value(scope));
                        let sk = v8_str(scope, "size");
                        let size_gt1 = call_method(scope, this, "getAttribute", &[sk.into()])
                            .filter(|v| v.is_string())
                            .and_then(|v| v.to_rust_string_lossy(scope).trim().parse::<i32>().ok())
                            .is_some_and(|n| n > 1);
                        if !is_mult && !size_gt1 {
                            trusted_select_click_nid = Some(nid);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let res = if args.length() == 1 {
        orig.call(scope, this.into(), &[ev])
    } else if args.length() == 0 {
        orig.call(scope, this.into(), &[])
    } else {
        let mut argv = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            argv.push(args.get(i));
        }
        orig.call(scope, this.into(), &argv)
    };
    if let Some(res) = res {
        if is_reset {
            let ok = res.boolean_value(scope);
            super::css_state::on_dispatch_event_post(scope, global, this, "reset", ok);
        } else if let Some(nid) = trusted_select_click_nid {
            if res.boolean_value(scope) {
                let was_open = crate::dom_direct::with_dom_tree_ref(scope, |d| {
                    d.is_picker_open(nid)
                })
                .unwrap_or(false);
                let next = if was_open { -1 } else { nid };
                crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
                    d.set_open_picker(next)
                });
            }
        }
        rv.set(res);
    }
});

webidl_cb!(fn cb_link_disabled_set_hook(scope, global, args) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let val = args.get(0).boolean_value(scope);
    let dk = v8_str(scope, "disabled");
    let had_dis_attr = call_method(scope, this, "hasAttribute", &[dk.into()])
        .is_some_and(|v| v.boolean_value(scope));
    if val {
        detach_link_sheet_obj(scope, global, this);
    }
    if let Some(orig) = read_patch_slot(scope, global, slot).and_then(as_fn) {
        let bv = v8::Boolean::new(scope, val);
        let _ = orig.call(scope, this.into(), &[bv.into()]);
    }
    if !val {
        if had_dis_attr {
            super::css_state::mark_link_explicitly_enabled(scope, global, this);
            if prop_bool(scope, this, "isConnected") {
                super::css_state::unclaim_link_nid(scope, global, this);
                let _ = call_global(
                    scope,
                    global,
                    "__prepareInsertedStylesheetLink",
                    &[this.into()],
                );
            }
        }
        if let Some(sh) = prop_obj(scope, this, "_sheetObj") {
            set_prop_bool(scope, sh, "disabled", false);
        }
    }
});

pub(crate) fn install_css_and_state_hooks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(css_obj) = prop_obj(scope, global, "CSS") {
        if let Some(orig) = prop_fn(scope, css_obj, "supports") {
            let slot = alloc_patch_slot(scope, global, orig.into());
            let wrapped = crate::webidl::core::v8_util::mk_i32_fn(
                scope,
                cb_css_supports_v2,
                "supports",
                1,
                slot,
            );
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

    if let Some(link_proto) = prop_obj(scope, global, "HTMLLinkElement")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        let dk = v8_str(scope, "disabled");
        if let Some(desc_obj) = prop_obj(scope, global, "Object")
            .and_then(|o| {
                call_method(
                    scope,
                    o,
                    "getOwnPropertyDescriptor",
                    &[link_proto.into(), dk.into()],
                )
            })
            .and_then(as_obj)
        {
            let orig_get =
                get_prop(scope, desc_obj, "get").unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(orig_set) = prop_fn(scope, desc_obj, "set") {
                let slot = alloc_patch_slot(scope, global, orig_set.into());
                let wrapped_set = crate::webidl::core::v8_util::mk_i32_fn(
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
    if let Some(etp) = prop_obj(scope, global, "EventTarget")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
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
                cur = obj.get_prototype(scope).and_then(as_obj);
            }
            for cname in ["Window", "_IframeWindow"] {
                if let Some(proto) = prop_obj(scope, global, cname)
                    .and_then(|c| get_prop(scope, c, "prototype"))
                    .and_then(as_obj)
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
    super::css_state::install_phase9a_state_hooks(scope, global);
}

const PRIV_CASCADE_ID: &str = "diting:sheet_cascade_id";
const MAX_CASCADE_CACHE_ENTRIES: usize = 512;
const MAX_CASCADE_CACHE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CASCADE_SHEET_BYTES: usize = 2 * 1024 * 1024;

struct CascadeCacheState {
    next_id: u64,
    total_bytes: usize,
    entries: std::collections::HashMap<u64, String>,
}

impl CascadeCacheState {
    fn clear(&mut self) {
        self.entries.clear();
        self.total_bytes = 0;
    }

    fn remove(&mut self, id: u64) {
        if let Some(old) = self.entries.remove(&id) {
            self.total_bytes = self.total_bytes.saturating_sub(old.len());
        }
    }
}

std::thread_local! {
    static CASCADE_CACHE: std::cell::RefCell<CascadeCacheState> =
        std::cell::RefCell::new(CascadeCacheState {
            next_id: 1,
            total_bytes: 0,
            entries: std::collections::HashMap::new(),
        });
}

/// Clear the thread-local CSSOM sheet cascade cache on realm teardown / navigation
/// so large stylesheets do not linger across navigations on long-lived worker threads.
pub fn clear_cascade_cache() {
    CASCADE_CACHE.with(|c| {
        c.borrow_mut().clear();
    });
}

pub(crate) fn sheet_priv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

fn sheet_cascade_id(scope: &mut v8::PinScope<'_, '_>, sheet: Local<'_, v8::Object>) -> Option<u64> {
    let pk = sheet_priv(scope, PRIV_CASCADE_ID);
    sheet
        .get_private(scope, pk)
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
        .filter(|n| *n >= 1.0)
        .map(|n| n as u64)
}

pub(crate) fn cache_invalidate_sheet(
    scope: &mut v8::PinScope<'_, '_>,
    sheet: Local<'_, v8::Object>,
) {
    if let Some(id) = sheet_cascade_id(scope, sheet) {
        CASCADE_CACHE.with(|c| {
            c.borrow_mut().remove(id);
        });
    }
}

pub(crate) fn cache_store_sheet(
    scope: &mut v8::PinScope<'_, '_>,
    sheet: Local<'_, v8::Object>,
    payload: String,
) {
    let existing = sheet_cascade_id(scope, sheet);
    if payload.len() > MAX_CASCADE_SHEET_BYTES {
        if let Some(id) = existing {
            CASCADE_CACHE.with(|c| c.borrow_mut().remove(id));
        }
        return;
    }
    let id = CASCADE_CACHE.with(|c| {
        let mut guard = c.borrow_mut();
        if let Some(eid) = existing {
            guard.remove(eid);
        }
        if guard.entries.len() >= MAX_CASCADE_CACHE_ENTRIES
            || guard.total_bytes.saturating_add(payload.len()) > MAX_CASCADE_CACHE_BYTES
        {
            guard.clear();
        }
        let id = existing.unwrap_or_else(|| {
            let n = guard.next_id;
            guard.next_id = n.wrapping_add(1).max(1);
            n
        });
        guard.total_bytes = guard.total_bytes.saturating_add(payload.len());
        guard.entries.insert(id, payload);
        id
    });
    if existing.is_none() {
        let pk = sheet_priv(scope, PRIV_CASCADE_ID);
        let v = v8::Number::new(scope, id as f64);
        let _ = sheet.set_private(scope, pk, v.into());
    }
}

pub(crate) fn cache_append_sheet_rule(
    scope: &mut v8::PinScope<'_, '_>,
    sheet: Local<'_, v8::Object>,
    rule_css: &str,
) -> Option<String> {
    let id = sheet_cascade_id(scope, sheet)?;
    CASCADE_CACHE.with(|c| {
        let mut guard = c.borrow_mut();
        let add_len = rule_css.len().saturating_add(1);
        let current_len = guard.entries.get(&id)?.len();
        if current_len.saturating_add(add_len) > MAX_CASCADE_SHEET_BYTES
            || guard.total_bytes.saturating_add(add_len) > MAX_CASCADE_CACHE_BYTES
        {
            guard.remove(id);
            return None;
        }
        let buf = guard.entries.get_mut(&id)?;
        let before = buf.len();
        if buf.len() > 1 {
            buf.push('\n');
        }
        buf.push_str(rule_css);
        let delta = buf.len().saturating_sub(before);
        let out = buf.clone();
        guard.total_bytes = guard.total_bytes.saturating_add(delta);
        Some(out)
    })
}

pub(crate) fn sheet_owner_ext_key(
    scope: &mut v8::PinScope<'_, '_>,
    sheet: Local<'_, v8::Object>,
) -> Option<String> {
    let el = prop_obj(scope, sheet, "ownerNode")?;
    if prop_i32(scope, el, "nodeType").unwrap_or(0) != 1 {
        return None;
    }
    let tag = get_prop(scope, el, "tagName")
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if tag != "style" && tag != "link" {
        return None;
    }
    let nid_s = crate::dom_wrapper::dom_node_nid_opt(scope, el)?.to_rust_string_lossy(scope);
    Some(if tag == "style" {
        format!("\u{0000}style:{nid_s}")
    } else {
        format!("\u{0000}link:{nid_s}")
    })
}

pub(crate) fn sync_sheet_cascade_notify_flags(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
    check_adopted: bool,
    bump_anim: bool,
) {
    if check_adopted && get_prop(scope, global, "__adoptedResync").is_some_and(|v| v.is_function())
    {
        let _ = call_global(scope, global, "__adoptedResync", &[sheet.into()]);
    }
    if bump_anim {
        let _ = priv_call(scope, global, b"diting#g:cssomBump", &[]);
    }
}

pub(crate) fn sync_sheet_cascade_notify(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sheet: Local<'_, v8::Object>,
) {
    sync_sheet_cascade_notify_flags(scope, global, sheet, true, true);
}
