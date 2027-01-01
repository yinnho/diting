//! Native `HTMLElement`, `_htmlInterface` (`__diting_htmlInterface`),
//! core `HTML*Element` subclass minting, legacy reflected attributes, `HTMLAnchorElement`
//! URL decomposition, `HTMLTemplateElement.content`, `HTMLSlotElement`, and `HTMLDialogElement`.
//!
//! Replaces lines 1–241, 593–790 of `htmlelem.js`.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{priv_get, priv_get_arr, priv_set, webidl_cb};
use v8::{Local, Name, PropertyDescriptor};

use super::htmlelem_sub::{
    cb_slot_assigned_elements, cb_slot_assigned_nodes, cb_template_content_get,
    cb_text_content_get, cb_text_content_set,
};
pub(crate) use super::htmlelem_sub::{install_htmlelem_core, mint_and_bind};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, make_native_fn, mark_native, read_patch_slot,
};
use crate::webidl::storage::idb_keys::inherit_iface;
use crate::webidl::svg::svg_values::{
    el_get_attr, el_get_attr_ns, el_has_attr, el_rm_attr, el_set_attr, svg_dacc, svg_throw_type,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_htmlelement_ctor, cb_html_sub_ctor, cb_html_has_instance, cb_html_interface_fn,
    cb_html_attr_get, cb_html_attr_set, cb_resolved_href_get, cb_resolved_src_get,
    cb_simple_attr_set, cb_anchor_part_get, cb_anchor_part_set, cb_img_src_set,
    cb_media_src_set, cb_script_src_set, cb_elem_sheet_get, cb_template_content_get,
    cb_slot_assigned_nodes, cb_slot_assigned_elements, cb_text_content_get, cb_text_content_set,
);

pub(crate) const XHTML_NS: &str = "http://www.w3.org/1999/xhtml";

pub(crate) fn push_hide_list(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) {
    let hide = priv_get_arr(scope, global, b"diting#g:hide_list").unwrap_or_else(|| {
        let a = v8::Array::new(scope, 0);
        priv_set(scope, global, b"diting#g:hide_list", a.into());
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
    if let Some(pk) = crate::webidl::core::v8_util::internal_priv_key(key) {
        crate::webidl::core::v8_util::priv_set(scope, obj, pk, val);
        return;
    }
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
    let mut b = v8::FunctionTemplate::builder_raw(cb).length(0);
    if let Some(d) = data {
        b = b.data(d);
    }
    let tmpl = b.build(scope);
    tmpl.instance_template(scope).set_internal_field_count(2);
    let nm = v8_str(scope, name);
    tmpl.set_class_name(nm);
    let ctor = tmpl.get_function(scope)?;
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
    crate::dom_wrapper::attach_dom_allocator(scope, proto);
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

webidl_cb!(pub(crate) fn cb_htmlelement_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'HTMLElement': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    if !crate::webidl::dom::custom_elements_core::ce_upgrade_target_definitely_null()
        && let Some(upg) = get_prop(scope, global, "__ceUpgradeTarget")
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        rv.set(upg);
        return;
    }
    let nt = args.new_target();
    let realm_win = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or_else(|| {
            Local::<v8::Object>::try_from(nt).ok().and_then(|nto| {
                crate::webidl::iframe::iframe_context::object_iframe_win(scope, global, nto)
            })
        });
    let ce_opt = realm_win
        .and_then(|w| get_prop(scope, w, "customElements"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "customElements")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    if let Some(ce) = ce_opt
        && let Some(rid) =
            crate::webidl::dom::custom_elements::ce_registry_store::ce_registry_id_existing(
                scope, ce,
            )
        && let Some(def) =
            crate::webidl::dom::custom_elements::ce_registry_store::ce_get_def_by_ctor(
                scope, rid, nt,
            )
    {
        let tag_lc = def.name.to_ascii_lowercase();
        let tv = v8_str(scope, &tag_lc);
        if let Some(nid_i) =
            crate::dom_direct::with_dom_tree(scope, |h| h.create_element(&tag_lc, XHTML_NS))
        {
            let fresh_v = crate::webidl::dom::dom_wrap_sel::wrap_new_html_elem_direct(
                scope, global, nid_i, &tag_lc, tv,
            );
            if let Ok(fresh_o) = Local::<v8::Object>::try_from(fresh_v) {
                if let Some(owner_doc) =
                    get_prop(scope, ce, "_ownerDoc").filter(|v| v.is_object() && !v.is_null())
                {
                    crate::webidl::core::v8_util::owner_doc_set(
                        scope,
                        global,
                        fresh_o.into(),
                        owner_doc,
                    );
                }
                let nt_p = Local::new(scope, &def.proto);
                let _ = fresh_o.set_prototype(scope, nt_p.into());
                if def.form_associated
                    && let Ok(nto) = Local::<v8::Object>::try_from(nt)
                {
                    crate::webidl::window::face::face_mark_if_needed(scope, global, fresh_o, nto);
                }
                crate::webidl::dom::custom_elements_core::ce_set_upgraded_with_rid(
                    scope,
                    nid_i,
                    Some(rid),
                );
                crate::webidl::dom::custom_elements::ce_registry_store::ce_bind_node_def(
                    scope, nid_i, rid, def.def_id,
                );
                rv.set(fresh_o.into());
                return;
            }
        }
    }
    let nm = new_target_name(scope, nt, "HTMLElement");
    svg_throw_type(
        scope,
        &format!("Failed to construct '{nm}': Illegal constructor"),
    );
});

webidl_cb!(pub(crate) fn cb_html_sub_ctor(scope, args, mut rv) {
    let name = if args.data().is_string() {
        args.data().to_rust_string_lossy(scope)
    } else {
        "HTMLElement".to_string()
    };
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            &format!("Failed to construct '{name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."),
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    if !crate::webidl::dom::custom_elements_core::ce_upgrade_target_definitely_null()
        && let Some(upg) = get_prop(scope, global, "__ceUpgradeTarget")
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        rv.set(upg);
        return;
    }
    let nt = args.new_target();
    let realm_win = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or_else(|| {
            Local::<v8::Object>::try_from(nt).ok().and_then(|nto| {
                crate::webidl::iframe::iframe_context::object_iframe_win(scope, global, nto)
            })
        });
    let ce_opt = realm_win
        .and_then(|w| get_prop(scope, w, "customElements"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "customElements")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    if let Some(ce) = ce_opt
        && let Some(rid) =
            crate::webidl::dom::custom_elements::ce_registry_store::ce_registry_id_existing(
                scope, ce,
            )
        && let Some(def) =
            crate::webidl::dom::custom_elements::ce_registry_store::ce_get_def_by_ctor(
                scope, rid, nt,
            )
        && let Some(ext) = def.extends.as_deref()
    {
        let tag_lc = ext.to_ascii_lowercase();
        let tv = v8_str(scope, &tag_lc);
        if let Some(nid_i) =
            crate::dom_direct::with_dom_tree(scope, |h| h.create_element(&tag_lc, XHTML_NS))
        {
            let fresh_v = crate::webidl::dom::dom_wrap_sel::wrap_new_html_elem_direct(
                scope, global, nid_i, &tag_lc, tv,
            );
            if let Ok(fresh_o) = Local::<v8::Object>::try_from(fresh_v) {
                if let Some(owner_doc) =
                    get_prop(scope, ce, "_ownerDoc").filter(|v| v.is_object() && !v.is_null())
                {
                    crate::webidl::core::v8_util::owner_doc_set(
                        scope,
                        global,
                        fresh_o.into(),
                        owner_doc,
                    );
                }
                let is_v = v8_str(scope, &def.name);
                def_own_hidden(scope, fresh_o, "_ceIs", is_v.into());
                let nt_p = Local::new(scope, &def.proto);
                let _ = fresh_o.set_prototype(scope, nt_p.into());
                if def.form_associated
                    && let Ok(nto) = Local::<v8::Object>::try_from(nt)
                {
                    crate::webidl::window::face::face_mark_if_needed(scope, global, fresh_o, nto);
                }
                crate::webidl::dom::custom_elements_core::ce_set_upgraded_with_rid(
                    scope,
                    nid_i,
                    Some(rid),
                );
                crate::webidl::dom::custom_elements::ce_registry_store::ce_bind_node_def(
                    scope, nid_i, rid, def.def_id,
                );
                rv.set(fresh_o.into());
                return;
            }
        }
    }
    svg_throw_type(
        scope,
        &format!("Failed to construct '{name}': Illegal constructor"),
    );
});

#[inline]
fn try_html_has_instance_zero_tls(
    iso: &v8::Isolate,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let obj_v = args.get(0);
    let Ok(obj) = Local::<v8::Object>::try_from(obj_v) else {
        rv.set_bool(false);
        return true;
    };
    let Ok(data_s) = Local::<v8::String>::try_from(args.data()) else {
        rv.set_bool(false);
        return true;
    };
    // fast-path: non-packed / proxy / child-realm-iframe matches fall back to `cb_html_has_instance` slow path.
    let Some((_nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(obj) else {
        return false;
    };
    if (brand
        & (crate::dom_wrapper::DOM_BRAND_TEXT
            | crate::dom_wrapper::DOM_BRAND_COMMENT
            | crate::dom_wrapper::DOM_BRAND_DOCUMENT
            | crate::dom_wrapper::DOM_BRAND_FRAGMENT
            | crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT
            | crate::dom_wrapper::DOM_BRAND_DOCTYPE
            | crate::dom_wrapper::DOM_BRAND_SVG))
        != 0
    {
        rv.set_bool(false);
        return true;
    }
    if (brand & crate::dom_wrapper::DOM_BRAND_HTML) == 0 {
        return false;
    }
    let tag_id = crate::dom_wrapper::dom_brand_tag_id(brand);
    if tag_id == 0 {
        return false;
    }
    let Some((tag_lc, _)) = crate::dom_wrapper::html_tag_pair(tag_id) else {
        return false;
    };
    let mut tags_buf = [0u8; 64];
    let Some(tags_raw) = crate::dom_wrapper::v8_str_ascii_fast(iso, data_s, &mut tags_buf) else {
        return false;
    };
    let matched = !tags_raw.is_empty() && tags_raw.split('\x1f').any(|t| t == tag_lc);
    if !matched {
        rv.set_bool(false);
        return true;
    }
    // Tag matched an HTML-namespace packed element (`DOM_BRAND_HTML` guarantees `XHTML_NS`).
    // When no foreign/iframe documents exist in the realm, neither `this` nor `obj` can be
    // from a child iframe realm, so return `true` with zero prototype walk.
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(iso)
        && fp.foreign_doc_state.get() == 0
    {
        rv.set_bool(true);
        return true;
    }
    false
}

crate::webidl::core::v8_util::webidl_fast_cb!(fn cb_html_has_instance(
    fast(iso, args, mut rv) {
        try_html_has_instance_zero_tls(iso, &args, &mut rv)
    }
    slow(scope, args, mut rv) {
        let obj_v = args.get(0);
        let Ok(obj) = Local::<v8::Object>::try_from(obj_v) else {
            rv.set_bool(false);
            return;
        };
        let Ok(data_s) = Local::<v8::String>::try_from(args.data()) else {
            rv.set_bool(false);
            return;
        };
        let mut tags_buf = [0u8; 64];
        let tags_owned;
        let tags_raw: &str = match crate::dom_wrapper::v8_str_ascii_fast(scope, data_s, &mut tags_buf)
        {
            Some(s) => s,
            None => {
                tags_owned = data_s.to_rust_string_lossy(scope);
                &tags_owned
            }
        };
        // fast-path: packed HTML elements bypass `localName` and `namespaceURI` property reads;
        // non-packed / proxy / unknown-tag elements fall back to `get_prop` below.
        let (brand_html, tag_owned, tag_lc): (bool, String, &str) =
            if let Some((_, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(obj)
                && (brand & crate::dom_wrapper::DOM_BRAND_HTML) != 0
                && let Some((lc, _)) =
                    crate::dom_wrapper::html_tag_pair(crate::dom_wrapper::dom_brand_tag_id(brand))
            {
                (true, String::new(), lc)
            } else {
                let s = get_prop(scope, obj, "localName")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| {
                        get_prop(scope, obj, "tagName")
                            .filter(|v| !v.is_null_or_undefined())
                            .and_then(|v| v.to_string(scope))
                            .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
                            .unwrap_or_default()
                    });
                (false, s, "")
            };
        let eff_tag = if brand_html { tag_lc } else { tag_owned.as_str() };
        let matched = !tags_raw.is_empty() && tags_raw.split('\x1f').any(|t| t == eff_tag);
        if !matched {
            rv.set_bool(false);
            return;
        }
        let pk = crate::webidl::core::v8_util::istr(scope, b"prototype");
        if let Some(this_proto) = args.this().get(scope, pk.into()).filter(|v| v.is_object()) {
            let first_proto = obj.get_prototype(scope);
            if first_proto.is_some_and(|pv| pv.strict_equals(this_proto)) {
                if brand_html {
                    rv.set_bool(true);
                    return;
                }
            } else {
                let this_is_child =
                    crate::webidl::iframe::iframe_proto::host_proto_of(scope, this_proto).is_some()
                        || get_prop(scope, args.this(), "_isChildRealmCtor")
                            .is_some_and(|v| v.boolean_value(scope));
                let mut found_this_proto = false;
                let mut obj_is_child = false;
                let mut cur = first_proto;
                let ck = crate::webidl::core::v8_util::istr(scope, b"constructor");
                let child_k = crate::webidl::core::v8_util::istr(scope, b"_isChildRealmCtor");
                for _ in 0..24 {
                    let Some(pv) = cur else { break };
                    if pv.is_null_or_undefined() {
                        break;
                    }
                    if pv.strict_equals(this_proto) {
                        found_this_proto = true;
                        break;
                    }
                    if crate::webidl::iframe::iframe_proto::host_proto_of(scope, pv).is_some() {
                        obj_is_child = true;
                    } else if let Ok(po) = Local::<v8::Object>::try_from(pv)
                        && po
                            .get(scope, ck.into())
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|c| c.get(scope, child_k.into()))
                            .is_some_and(|v| v.boolean_value(scope))
                    {
                        obj_is_child = true;
                    }
                    cur = Local::<v8::Object>::try_from(pv)
                        .ok()
                        .and_then(|o| o.get_prototype(scope));
                }
                if !found_this_proto && (this_is_child || obj_is_child) {
                    rv.set_bool(false);
                    return;
                }
            }
        }
        if brand_html {
            rv.set_bool(true);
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
));

// Attr specs encoded in `v8::String` `"mode\x1fcn[\x1fextra...]"`:
// 0 = plain string, 1 = nullEmpty, 2 = boolean,
// 3 = keywords (`"3\x1fcn\x1fkw1\x1fkw2..."`), 4 = ulong (`"4\x1fcn\x1fumin\x1fumax\x1fudef"`)
fn parse_html_nonneg_uint(s: &str) -> Option<f64> {
    // HTML §2.3.4.2: parse as signed integer first; "-0" yields 0 (>= 0), while negative values fail.
    let t = s.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let (neg, rest) = if let Some(r) = t.strip_prefix('-') {
        (true, r)
    } else {
        (false, t.strip_prefix('+').unwrap_or(t))
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let val = digits.parse::<f64>().ok()?;
    if neg && val != 0.0 {
        return None;
    }
    Some(val)
}

#[inline]
fn ascii_lower_stack<'a>(s: &'a str, buf: &'a mut [u8; 48]) -> Option<&'a str> {
    if !s.bytes().any(|b| b.is_ascii_uppercase()) {
        return Some(s);
    }
    if s.len() > buf.len() {
        return None;
    }
    for (d, &b) in buf[..s.len()].iter_mut().zip(s.as_bytes()) {
        *d = b.to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..s.len()]).ok()
}

#[inline]
fn fast_dom_attr_get_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    cn: &str,
) -> Option<Option<Local<'s, v8::String>>> {
    let (nid, brand) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)?;
    if nid < 0
        || (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0
        || crate::dom_wrapper::has_surrogate_attrs(scope)
    {
        return None;
    }
    let mut lc_buf = [0u8; 48];
    let lookup = if (brand & crate::dom_wrapper::DOM_BRAND_HTML) != 0 {
        ascii_lower_stack(cn, &mut lc_buf)?
    } else {
        cn
    };
    let mut stack_buf = [0u8; 64];
    let mut stack_len: Option<usize> = None;
    let mut heap_opt: Option<String> = None;
    let found = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        h.0.with_node(diting_dom::NodeId::new(nid as u32), |n| {
            let val = n.get_attribute(lookup)?;
            if val.len() <= stack_buf.len() {
                stack_buf[..val.len()].copy_from_slice(val.as_bytes());
                stack_len = Some(val.len());
            } else {
                heap_opt = Some(val.to_string());
            }
            Some(())
        })
        .flatten()
        .is_some()
    })?;
    if !found {
        return Some(None);
    }
    if let Some(len) = stack_len {
        let s = std::str::from_utf8(&stack_buf[..len]).unwrap_or("");
        return Some(Some(v8_str(scope, s)));
    }
    Some(heap_opt.map(|s| v8_str(scope, &s)))
}

#[inline]
fn fast_dom_attr_has(
    scope: &v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    cn: &str,
) -> Option<bool> {
    let (nid, brand) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)?;
    if nid < 0 || (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
        return None;
    }
    let mut lc_buf = [0u8; 48];
    let lookup = if (brand & crate::dom_wrapper::DOM_BRAND_HTML) != 0 {
        ascii_lower_stack(cn, &mut lc_buf)?
    } else {
        cn
    };
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        h.0.with_node(diting_dom::NodeId::new(nid as u32), |n| {
            n.get_attribute(lookup).is_some()
        })
        .unwrap_or(false)
    })
}

webidl_cb!(fn cb_html_attr_get(scope, args, mut rv) {
    let mut raw_buf = [0u8; 128];
    let raw_owned: String;
    let raw: &str = match Local::<v8::String>::try_from(args.data())
        .ok()
        .and_then(|s| crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut raw_buf))
    {
        Some(a) => a,
        None => {
            raw_owned = args.data().to_rust_string_lossy(scope);
            &raw_owned
        }
    };
    let mut parts = raw.split('\x1f');
    let mode: i32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let cn = parts.next().unwrap_or_default();
    let this = args.this();
    match mode {
        2 => {
            let has = fast_dom_attr_has(scope, this, cn)
                .unwrap_or_else(|| el_has_attr(scope, this, cn));
            rv.set_bool(has);
        }
        3 => {
            // fast-path: non-proxy packed element reads attribute directly from DomTree;
            // proxy/non-packed/long/non-ASCII values fall back to `el_get_attr`.
            let val_opt = if let Some((nid, brand)) =
                crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
                && nid >= 0
                && (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
                && !crate::dom_wrapper::has_surrogate_attrs(scope)
            {
                let mut lc_buf = [0u8; 48];
                let lookup_opt = if (brand & crate::dom_wrapper::DOM_BRAND_HTML) != 0 {
                    ascii_lower_stack(cn, &mut lc_buf)
                } else {
                    Some(cn)
                };
                let mut kw_buf = [0u8; 32];
                let mut kw_len: Option<usize> = None;
                let mut hit_kw: Option<&str> = None;
                let ok = lookup_opt.and_then(|lookup| {
                    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                        h.0.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                            let v = n.get_attribute(lookup)?;
                            if v.len() <= kw_buf.len() && v.is_ascii() {
                                for (d, &b) in kw_buf[..v.len()].iter_mut().zip(v.as_bytes()) {
                                    *d = b.to_ascii_lowercase();
                                }
                                kw_len = Some(v.len());
                            }
                            Some(())
                        })
                        .flatten()
                        .is_some()
                    })
                });
                if ok == Some(false) {
                    rv.set(crate::webidl::core::v8_util::istr(scope, b"").into());
                    return;
                }
                if let Some(len) = kw_len {
                    let lv = std::str::from_utf8(&kw_buf[..len]).unwrap_or("");
                    for kw in parts {
                        if kw == lv {
                            hit_kw = Some(kw);
                            break;
                        }
                    }
                    rv.set(
                        hit_kw
                            .map(|k| v8_str(scope, k))
                            .unwrap_or_else(|| crate::webidl::core::v8_util::istr(scope, b""))
                            .into(),
                    );
                    return;
                }
                el_get_attr(scope, this, cn)
            } else {
                el_get_attr(scope, this, cn)
            };
            let Some(v) = val_opt else {
                rv.set(crate::webidl::core::v8_util::istr(scope, b"").into());
                return;
            };
            let lv = v.to_ascii_lowercase();
            if parts.any(|kw| kw == lv) {
                rv.set(v8_str(scope, &lv).into());
                return;
            }
            rv.set(crate::webidl::core::v8_util::istr(scope, b"").into());
        }
        4 => {
            let umin = parts.next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            let umax = parts.next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            let udef = parts.next().and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
            let out = el_get_attr(scope, this, cn)
                .and_then(|v| parse_html_nonneg_uint(&v))
                .map(|p| p.clamp(umin, umax))
                .unwrap_or(udef);
            rv.set_double(out);
        }
        _ => {
            if let Some(fast_v) = fast_dom_attr_get_value(scope, this, cn) {
                rv.set(
                    fast_v
                        .unwrap_or_else(|| crate::webidl::core::v8_util::istr(scope, b""))
                        .into(),
                );
                return;
            }
            let v = el_get_attr(scope, this, cn).unwrap_or_default();
            rv.set(v8_str(scope, &v).into());
        }
    }
});

webidl_cb!(fn cb_html_attr_set(scope, args) -> Option<()> {
    let mut raw_buf = [0u8; 128];
    let raw_owned: String;
    let raw: &str = match Local::<v8::String>::try_from(args.data())
        .ok()
        .and_then(|s| crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut raw_buf))
    {
        Some(a) => a,
        None => {
            raw_owned = args.data().to_rust_string_lossy(scope);
            &raw_owned
        }
    };
    let mut parts = raw.split('\x1f');
    let mode: i32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let cn = parts.next().unwrap_or_default();
    let this = args.this();
    let v = args.get(0);
    match mode {
        2 => {
            if v.boolean_value(scope) {
                el_set_attr(scope, this, cn, "");
            } else {
                el_rm_attr(scope, this, cn);
            }
        }
        4 => {
            let x = v.uint32_value(scope)?;
            let udef = parts
                .nth(2)
                .and_then(|s| s.parse::<f64>().ok())
                .map(|f| f as u32)
                .unwrap_or(1);
            let chosen = if x <= 2_147_483_647 { x } else { udef };
            el_set_attr(scope, this, cn, &chosen.to_string());
        }
        1 if v.is_null() => {
            el_set_attr(scope, this, cn, "");
        }
        _ => {
            let s_js = v.to_string(scope)?;
            let s = s_js.to_rust_string_lossy(scope);
            el_set_attr(scope, this, cn, &s);
        }
    }
});

fn install_attr_entry(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    entry: Local<'_, v8::Value>,
) {
    let (an, spec_str) = if entry.is_string() {
        let s = entry.to_rust_string_lossy(scope);
        let packed = format!("0\x1f{s}");
        (s, packed)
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
        if let Some(ul) =
            get_prop(scope, o, "ulong").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let umin = ul
                .get_index(scope, 0)
                .and_then(|x| x.number_value(scope))
                .unwrap_or(0.0);
            let umax = ul
                .get_index(scope, 1)
                .and_then(|x| x.number_value(scope))
                .unwrap_or(0.0);
            let udef = ul
                .get_index(scope, 2)
                .and_then(|x| x.number_value(scope))
                .unwrap_or(0.0);
            (an, format!("4\x1f{cn}\x1f{umin}\x1f{umax}\x1f{udef}"))
        } else if let Some(kws) =
            get_prop(scope, o, "keywords").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let mut packed = format!("3\x1f{cn}");
            for i in 0..kws.length() {
                if let Some(kw) = kws.get_index(scope, i).and_then(|x| x.to_string(scope)) {
                    packed.push('\x1f');
                    packed.push_str(&kw.to_rust_string_lossy(scope));
                }
            }
            (an, packed)
        } else if get_prop(scope, o, "boolean").is_some_and(|v| v.boolean_value(scope)) {
            (an, format!("2\x1f{cn}"))
        } else {
            let ne = get_prop(scope, o, "nullEmpty").is_some_and(|v| v.boolean_value(scope));
            (an, format!("{}\x1f{cn}", if ne { 1 } else { 0 }))
        }
    } else {
        return;
    };
    let data_v: Local<v8::Value> = v8_str(scope, &spec_str).into();
    svg_dacc(
        scope,
        proto,
        &an,
        cb_html_attr_get,
        Some(cb_html_attr_set),
        Some(data_v),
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
    let ns: Local<v8::Value> = v8_str(scope, name).into();
    let (ctor, proto) =
        build_elem_sub_ctor(scope, global, name, base_ctor, cb_html_sub_ctor, Some(ns))?;

    let tags_str = tags.join("\x1f");
    let tags_v: Local<v8::Value> = v8_str(scope, &tags_str).into();
    if let Some(hi_fn) = make_native_fn(
        scope,
        cb_html_has_instance,
        "[Symbol.hasInstance]",
        1,
        Some(tags_v),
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

    if let Some(tag_map) = priv_get(scope, global, b"diting#g:htmlTagMap")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        for &t in tags {
            let tk = v8_str(scope, t);
            let _ = tag_map.set(scope, tk.into(), ctor.into());
        }
    }
    Some((ctor, proto))
}

webidl_cb!(pub(crate) fn cb_html_interface_fn(scope, global, args, mut rv) {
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
});

// ---------- URL / src / sheet / template / slot / dialog callbacks ----------

fn elem_base_url<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(od) =
        get_prop(scope, this, "ownerDocument").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let main_doc = get_prop(scope, global, "document");
        if main_doc.is_none_or(|d| !d.strict_equals(od.into()))
            && crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.0.may_have_base())
                .unwrap_or(true)
        {
            let bsel = v8_str(scope, "base[href]");
            if get_prop(scope, od, "querySelector").is_some_and(|v| v.is_function())
                && let Some(base_el) = call_method(scope, od, "querySelector", &[bsel.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                && let Some(raw_href) = el_get_attr(scope, base_el, "href")
            {
                let fallback = call_global(scope, global, "_anchorBase", &[])
                    .unwrap_or_else(|| v8_str(scope, "").into());
                let raw_v = v8_str(scope, &raw_href);
                if let Some(res) =
                    call_global(scope, global, "_urlResolveOp", &[raw_v.into(), fallback])
                        .filter(|v| !v.is_null_or_undefined())
                {
                    return res;
                }
                return v8_str(scope, &raw_href).into();
            }
        }
        if get_prop(scope, od, "_iframeEl").is_some_and(|v| !v.is_undefined())
            && let Some(bu) = get_prop(scope, od, "baseURI").filter(|v| v.is_string())
        {
            return bu;
        }
    }
    call_global(scope, global, "_anchorBase", &[]).unwrap_or_else(|| v8_str(scope, "").into())
}

webidl_cb!(pub(crate) fn cb_resolved_href_get(scope, args, mut rv) {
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
            && let Some(hv) = get_prop(scope, uo, "href") {
                rv.set(hv);
                return;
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
});

webidl_cb!(pub(crate) fn cb_resolved_src_get(scope, args, mut rv) {
    let this = args.this();
    let Some(raw) = el_get_attr_ns(scope, this, "", "src") else {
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
});

webidl_cb!(pub(crate) fn cb_simple_attr_set(scope, args) -> Option<()> {
    let ak = read_patch_slot(scope, args.data())?;
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    crate::webidl::dom::domcore_elem::set_element_attr_native(scope, global, this, ak, args.get(0));
});

pub(crate) const ANCHOR_PARTS: [&str; 10] = [
    "protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash",
    "origin",
];

webidl_cb!(pub(crate) fn cb_anchor_part_get(scope, args, mut rv) {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let key = ANCHOR_PARTS[idx];
    let global = scope.get_current_context().global(scope);
    if let Some(uo) = call_global(scope, global, "_elemHrefURL", &[args.this().into()])
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        && let Some(pv) = get_prop(scope, uo, key) {
            rv.set(pv);
            return;
        }
    rv.set(v8_str(scope, if idx == 0 { ":" } else { "" }).into());
});

webidl_cb!(pub(crate) fn cb_anchor_part_set(scope, args) {
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let pk = v8_str(scope, ANCHOR_PARTS[idx]);
    let global = scope.get_current_context().global(scope);
    let _ = call_global(
        scope,
        global,
        "_setElemHrefPart",
        &[args.this().into(), pk.into(), args.get(0)],
    );
});

#[inline]
pub(crate) fn img_src_set_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
) {
    let sk = crate::webidl::core::v8_util::istr(scope, b"src");
    // `set_element_attr_native` triggers `trigger_img_load` (attaching
    // `PRIV_IMG_STATE` and starting the load for non-lazy `<img>` elements),
    // matching `el.setAttribute('src', ...)` without firing a duplicate load.
    crate::webidl::dom::domcore_elem::set_element_attr_native(scope, global, this, sk.into(), v);
}

webidl_cb!(pub(crate) fn cb_img_src_set(scope, global, args) {
    img_src_set_direct(scope, global, args.this(), args.get(0));
});

webidl_cb!(pub(crate) fn cb_media_src_set(scope, args) {
    let this = args.this();
    let v = args.get(0);
    let sk = v8_str(scope, "src");
    let global = scope.get_current_context().global(scope);
    crate::webidl::dom::domcore_elem::set_element_attr_native(scope, global, this, sk.into(), v);
    if v.is_string() {
        let s = v.to_rust_string_lossy(scope);
        if s.starts_with("blob:")
            && let Some(ms) = get_prop(scope, global, "__mediaSources")
                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                .and_then(|m| get_prop(scope, m, &s))
                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
            {
                let _ = call_method(scope, ms, "_attachToElement", &[this.into()]);
            }
    }
});

webidl_cb!(pub(crate) fn cb_script_src_set(scope, args) {
    let this = args.this();
    let v = args.get(0);
    let sk = v8_str(scope, "src");
    let global = scope.get_current_context().global(scope);
    crate::webidl::dom::domcore_elem::set_element_attr_native(scope, global, this, sk.into(), v);
});

webidl_cb!(pub(crate) fn cb_elem_sheet_get(scope, global, args, mut rv) {
    if crate::webidl::core::v8_util::priv_get(scope, args.this(), b"diting#streamStyleOpen")
        .is_some_and(|v| v.boolean_value(scope))
    {
        rv.set_null();
        return;
    }
    rv_opt(&mut rv, call_global(scope, global, "_elementSheet", &[args.this().into()]));
});

#[cfg(test)]
mod tests {
    fn boot_html_vm() -> diting_runtime::Vm {
        crate::init_runtime();
        let mut vm = diting_runtime::Vm::new();
        let dom = diting_dom::DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, std::rc::Rc::new(crate::DomCore::new()));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::native::event::install(scope, g);
            crate::native::event_target::install(scope, g);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        vm
    }

    #[test]
    fn wave25d_cb_html_has_instance_brand_fast_path_and_on_get() {
        let mut vm = boot_html_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    const div = document.createElement('div');
                    const input = document.createElement('input');
                    const span = document.createElement('span');
                    const txt = document.createTextNode('hi');
                    const cmt = document.createComment('c');
                    const frag = document.createDocumentFragment();
                    const svgA = document.createElementNS('http://www.w3.org/2000/svg', 'a');

                    // 1. Main-realm positive & negative HTML brand fast paths (foreign_doc_state == 0)
                    if (!(div instanceof HTMLDivElement)) throw new Error('div+');
                    if (!(input instanceof HTMLInputElement)) throw new Error('input+');
                    if (!(span instanceof HTMLSpanElement)) throw new Error('span+');
                    if (div instanceof HTMLInputElement) throw new Error('div-input');
                    if (span instanceof HTMLButtonElement) throw new Error('span-btn');
                    if (input instanceof HTMLDivElement) throw new Error('input-div');

                    // 2. Non-HTML DOM nodes & primitives fast-reject
                    if (txt instanceof HTMLDivElement) throw new Error('txt');
                    if (cmt instanceof HTMLInputElement) throw new Error('cmt');
                    if (frag instanceof HTMLDivElement) throw new Error('frag');
                    if (document instanceof HTMLDivElement) throw new Error('doc');
                    if (svgA instanceof HTMLAnchorElement) throw new Error('svgA');
                    if (null instanceof HTMLDivElement) throw new Error('null');
                    if (42 instanceof HTMLInputElement) throw new Error('num');
                    if ({} instanceof HTMLDivElement) throw new Error('plain');

                    // 3. Proxy & plain mock objects fall back cleanly
                    const proxInput = new Proxy(input, {
                        get(t, k) {
                            const v = t[k];
                            return typeof v === 'function' ? v.bind(t) : v;
                        },
                    });
                    if (!(proxInput instanceof HTMLInputElement)) throw new Error('proxy-input');
                    const mockHtml = { localName: 'input', namespaceURI: 'http://www.w3.org/1999/xhtml' };
                    const mockSvg = { localName: 'input', namespaceURI: 'http://www.w3.org/2000/svg' };
                    if (!(mockHtml instanceof HTMLInputElement)) throw new Error('mock-html');
                    if (mockSvg instanceof HTMLInputElement) throw new Error('mock-svg');

                    // 4. `cb_on_get` zero-TLS fast path + inline attr + set/clear coherence
                    if (div.onclick !== null) throw new Error('on-null-1');
                    const fn1 = () => 1;
                    div.onclick = fn1;
                    if (div.onclick !== fn1) throw new Error('on-fn');
                    div.onclick = null;
                    if (div.onclick !== null) throw new Error('on-cleared');
                    div.setAttribute('onclick', 'return 42;');
                    if (typeof div.onclick !== 'function') throw new Error('on-inline');
                    div.onclick = null;
                    if (div.onclick !== null) throw new Error('on-inline-override-null');

                    // 5. Cross-realm iframe elements (foreign_doc_state == 1)
                    const ifr = document.createElement('iframe');
                    document.body.appendChild(ifr);
                    const idoc = ifr.contentDocument;
                    const iwin = ifr.contentWindow;
                    const iInput = idoc.createElement('input');
                    const iDiv = idoc.createElement('div');
                    const iSvgA = idoc.createElementNS('http://www.w3.org/2000/svg', 'a');
                    if (!(iInput instanceof iwin.HTMLInputElement)) throw new Error('ifr-input-same');
                    if (iInput instanceof HTMLInputElement) throw new Error('ifr-input-top');
                    if (input instanceof iwin.HTMLInputElement) throw new Error('top-input-ifr');
                    if (iDiv instanceof HTMLInputElement) throw new Error('ifr-div-top-input');
                    if (iDiv instanceof iwin.HTMLInputElement) throw new Error('ifr-div-ifr-input');
                    if (iSvgA instanceof iwin.HTMLAnchorElement) throw new Error('ifr-svgA');

                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
    }
}
