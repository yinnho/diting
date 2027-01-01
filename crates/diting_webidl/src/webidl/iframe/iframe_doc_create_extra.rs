//! Extra fast-path creation helpers split out of [`super`] (`iframe_doc_fast`)
//! for `<form>`, `<select>`, `HTMLUnknownElement`, and `document.createEvent`
//! inside `_IframeDocument`.

use v8::Local;

use crate::dom_wrapper::{
    DOM_BRAND_ELEMENT, DOM_BRAND_HTML, HTML_TAG_FORM, HTML_TAG_SELECT, dom_brand_with_tag,
    iframe_fast_doc_win, stamp_dom_packed, v8_str_ascii_fast, with_fast_dom_tree,
    wrapper_insert_weak_with_realm,
};
use crate::webidl::core::v8_util::{as_obj, istr, priv_get, prop_obj};
use crate::webidl::dom::uievent_defs::{CLS_FOCUS, CLS_KEY, CLS_MOUSE, CLS_UI, UiEventCppObj};
use crate::webidl::fetch::blob_form::get_prop;
use crate::webidl::iframe::{iframe_context, iframe_proto};

use super::{build_and_cache_doc_alloc, finish_new_iframe_node, get_cached_doc_alloc};

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";

pub(super) const SLOT_HTML_UNKNOWN: u32 = 37;
pub(super) const SLOT_HTML_FORM: u32 = 38;
pub(super) const SLOT_HTML_SELECT: u32 = 39;
pub(super) const IFRAME_DOC_ALLOC_SLOTS: i32 = 40;

#[inline]
pub(super) fn is_valid_ascii_html_tag(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[inline]
fn resolve_named_host_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_g: Local<'_, v8::Object>,
    ctor_name: &str,
) -> Option<Local<'s, v8::Object>> {
    let ctor = priv_get(scope, top_g, b"diting#g:domNative")
        .and_then(as_obj)
        .and_then(|dn| get_prop(scope, dn, ctor_name))
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, top_g, ctor_name))?;
    get_prop(scope, ctor, "prototype").and_then(as_obj)
}

/// Fast-path `document.createElement("form" | "select")` in an iframe: avoids
/// `iframe_doc_create_slow`'s `Document.prototype.createElement` JS call and
/// `reproto_host_obj_to_realm` prototype mutation by allocating directly with
/// the child-realm prototype and wrapping in `_formNamedProxy`/`_selectIndexedProxy`.
pub(super) fn try_create_form_or_select_in_iframe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    rid: u32,
    tag_id: u8,
) -> Option<Local<'s, v8::Object>> {
    let (slot, ctor_name, proxy_key): (u32, &str, &[u8]) = match tag_id {
        HTML_TAG_FORM => (SLOT_HTML_FORM, "HTMLFormElement", b"_formNamedProxy"),
        HTML_TAG_SELECT => (
            SLOT_HTML_SELECT,
            "HTMLSelectElement",
            b"_selectIndexedProxy",
        ),
        _ => return None,
    };
    let global = scope.get_current_context().global(scope);
    let top_g = iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
    let alloc_fn = get_cached_doc_alloc(scope, this, slot).or_else(|| {
        let hp = resolve_named_host_proto(scope, top_g, ctor_name)?;
        build_and_cache_doc_alloc(scope, top_g, this, slot, hp)
    })?;
    let handler_k = istr(scope, proxy_key);
    let handler = top_g.get(scope, handler_k.into()).and_then(as_obj)?;
    let nid = with_fast_dom_tree(scope, |h| h.create_known_html_element(tag_id))?;
    if nid < 0 {
        return None;
    }
    let raw_el = alloc_fn.new_instance(scope, &[])?;
    let brand = dom_brand_with_tag(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, tag_id);
    stamp_dom_packed(raw_el, Some(nid), brand);
    let proxied = crate::webidl::core::dispatch::new_platform_proxy(scope, raw_el, handler)
        .and_then(as_obj)?;
    wrapper_insert_weak_with_realm(scope, nid, proxied, rid);
    let pk = crate::webidl::core::v8_util::priv_key_bytes(
        scope,
        crate::webidl::core::v8_util::PRIV_OWNER_DOC,
    );
    let _ = raw_el.set_private(scope, pk, this.into());
    Some(proxied)
}

/// Fast-path `document.createElement(unknownTag)` in an HTML iframe when `lower`
/// is a valid ASCII tag name NOT registered in `diting#g:htmlTagMap` (guaranteed
/// `HTMLUnknownElement`).
pub(super) fn try_create_unknown_html_in_iframe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    rid: u32,
    lower: &str,
    lower_v8: Option<Local<'_, v8::String>>,
) -> Option<Local<'s, v8::Object>> {
    if !is_valid_ascii_html_tag(lower) {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let top_g = iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
    let html_map = priv_get(scope, top_g, b"diting#g:htmlTagMap")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
    let k = lower_v8.unwrap_or_else(|| istr(scope, lower.as_bytes()));
    if html_map
        .get(scope, k.into())
        .is_some_and(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        return None;
    }
    let alloc_fn = get_cached_doc_alloc(scope, this, SLOT_HTML_UNKNOWN).or_else(|| {
        let hp = resolve_named_host_proto(scope, top_g, "HTMLUnknownElement")?;
        build_and_cache_doc_alloc(scope, top_g, this, SLOT_HTML_UNKNOWN, hp)
    })?;
    let nid = with_fast_dom_tree(scope, |h| h.create_element(lower, HTML_NS))?;
    if nid < 0 {
        return None;
    }
    let el = alloc_fn.new_instance(scope, &[])?;
    stamp_dom_packed(el, Some(nid), DOM_BRAND_ELEMENT | DOM_BRAND_HTML);
    finish_new_iframe_node(scope, this, nid, rid, el);
    Some(el)
}

/// Fast-path `_IframeDocument.prototype.createEvent(type)` for the hot DOM
/// event families (`Event`, `CustomEvent`, `UIEvent`, `MouseEvent`,
/// `KeyboardEvent`, `FocusEvent`): constructs directly with the iframe's
/// child-realm prototype via `new_event_wrapper` + Oilpan state (zero
/// `top.document.createEvent` bounce, zero `SetPrototype`).
pub(super) fn try_create_event_in_iframe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'_>,
) -> Option<Local<'s, v8::Object>> {
    if args.length() < 1 {
        return None;
    }
    let Ok(ts) = Local::<v8::String>::try_from(args.get(0)) else {
        return None;
    };
    let mut raw_buf = [0u8; 32];
    let raw = v8_str_ascii_fast(scope, ts, &mut raw_buf)?;
    let mut low_buf = [0u8; 32];
    for (d, &b) in low_buf[..raw.len()].iter_mut().zip(raw.as_bytes()) {
        *d = b.to_ascii_lowercase();
    }
    let low = std::str::from_utf8(&low_buf[..raw.len()]).ok()?;
    let (ctor_name, ui_cls_opt): (&str, Option<usize>) = match low {
        "event" | "events" | "htmlevents" | "svgevents" => ("Event", None),
        "customevent" => ("CustomEvent", None),
        "uievent" | "uievents" => ("UIEvent", Some(CLS_UI)),
        "mouseevent" | "mouseevents" => ("MouseEvent", Some(CLS_MOUSE)),
        "keyboardevent" => ("KeyboardEvent", Some(CLS_KEY)),
        "focusevent" => ("FocusEvent", Some(CLS_FOCUS)),
        _ => return None,
    };
    let global = scope.get_current_context().global(scope);
    let top_g = iframe_context::top_global_for_child_global(scope, global).unwrap_or(global);
    let win = iframe_fast_doc_win(scope, this).or_else(|| prop_obj(scope, this, "_win"))?;
    let host_proto = prop_obj(scope, top_g, ctor_name)
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let child_proto = iframe_proto::win_child_proto(scope, top_g, win, host_proto);
    let ev = crate::native::event::new_event_wrapper(scope, child_proto.into())?;
    let emp = v8::String::empty(scope);
    let ev_st =
        crate::native::event::init_event_on_obj(scope, ev, emp, false, false, false, None, false)?;
    ev_st.set_flag(crate::native::event::F_UNINITIALIZED, true);
    if let Some(cls_id) = ui_cls_opt {
        let ui_ptr =
            diting_runtime::vm::cppgc_bridge::alloc(scope, UiEventCppObj::new_default(cls_id))?;
        ev_st.as_ref().set_ui(scope, &ui_ptr);
    }
    Some(ev)
}
