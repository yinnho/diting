//! Native Rust implementation of the `HTMLElement` / `Element` / `Document` /
//! `DocumentFragment` / `SVGElement` common-member layer (Phase C3c-4a,
//! replaces `platform/htmlelement.impl.js` + `platform/gen/htmlelement.gen.js`).
//!
//! All snapshot-time callbacks pass ONLY Smi indices into `.data(...)` (never
//! heap JS objects), keeping V8 152 snapshot serialization safe.

pub use super::htmlelement_install::install_htmlelement_api;
use crate::webidl::core::convert::{dom_string, fail, throw_dom_exception};
use crate::webidl::core::v8_helpers::{rv_opt, set_istr};
use crate::webidl::core::v8_util::{priv_call, priv_get_arr};
use crate::webidl::core::value_families::{is_instance_of_global, require_args};
use crate::webidl::cssom::stylemap_api::{stylemap_computed_for, stylemap_for_element};
use crate::webidl::finalize::finalize_core::ObjHelpers;
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn};
use v8::{Local, Name};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_on_get, cb_on_set, cb_const_get, cb_ht_get, cb_ht_set, cb_ht_call,
    super::html_aria_reflect::cb_aria_elem_get,
    super::html_aria_reflect::cb_aria_elem_set,
);

// ---- Shared prototype helpers (reused by domsmall_api, htmlmedia_api, htmlreflect_api)

pub(crate) fn has_own(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    name: &str,
) -> bool {
    let k = v8::String::new(scope, name).unwrap();
    obj.has_own_property(scope, k.into()) == Some(true)
}

pub(crate) fn get_own_desc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    h: &ObjHelpers<'_>,
    obj: Local<v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, name).unwrap();
    let v = h
        .gopd
        .call(scope, h.object.into(), &[obj.into(), k.into()])?;
    as_obj(v)
}

pub(crate) fn reseat_proto(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    order: &[&str],
) {
    let cfg_k = istr(scope, b"configurable");
    for &name in order {
        let Some(d) = get_own_desc(scope, h, proto, name) else {
            continue;
        };
        let is_cfg = d
            .get(scope, cfg_k.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
        if is_cfg {
            let k = v8::String::new(scope, name).unwrap();
            let _ = proto.delete(scope, k.into());
            let _ = h
                .def
                .call(scope, h.object.into(), &[proto.into(), k.into(), d.into()]);
        }
    }
}

pub(crate) const PRIV_HTCTX: &[u8] = b"diting#s:htctx";

fn get_htctx<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Array>> {
    let global = scope.get_current_context().global(scope);
    priv_get_arr(scope, global, PRIV_HTCTX)
}

pub(crate) fn install_on_handler(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    name: &str,
    fallback: bool,
) {
    if has_own(scope, proto, name) {
        return;
    }
    let ns = v8::String::new(scope, name).unwrap();
    let data_v: Local<v8::Value> = if fallback {
        v8::String::new(scope, &format!("!{name}")).unwrap().into()
    } else {
        ns.into()
    };
    let gname = format!("get {name}");
    let sname = format!("set {name}");
    let (Some(g), Some(s)) = (
        make_native_fn(scope, cb_on_get, &gname, 0, Some(data_v)),
        make_native_fn(scope, cb_on_set, &sname, 1, Some(ns.into())),
    ) else {
        return;
    };
    let k: Local<Name> = ns.into();
    define_accessor(scope, h, proto, k, Some(g), Some(s), true, true);
}

// ---- on* handler callbacks

#[inline]
fn try_on_get_zero_tls(
    iso: &v8::Isolate,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let Ok(raw_s) = Local::<v8::String>::try_from(args.data()) else {
        return false;
    };
    let this = args.this();
    // fast-path: non-packed / proxy / non-element receivers fall back to `cb_on_get` slow path.
    let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        return false;
    }
    let Some(idx) = crate::dom_wrapper::DomWrapperTable::dense_index(nid) else {
        return false;
    };
    let mut raw_buf = [0u8; 64];
    let Some(raw_str) = crate::dom_wrapper::v8_str_ascii_fast(iso, raw_s, &mut raw_buf) else {
        return false;
    };
    let (fallback, prop) = match raw_str.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, raw_str),
    };
    if !prop.starts_with("on") {
        return false;
    }
    let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(iso) else {
        return false;
    };
    let w_ptr = fp.wrappers.get();
    let r_ptr = fp.realm_state.get();
    if w_ptr.is_null() || r_ptr.is_null() {
        return false;
    }
    // SAFETY: `fp.alive && fp.active` guarantees `DomWrapperTable` and `WebidlRealmState` are live.
    let tbl = unsafe { &*w_ptr };
    if tbl.borrow().has_listener_bit(idx) {
        return false;
    }
    if fallback {
        let st = unsafe { &*r_ptr };
        let dom_g = st.dom_tree.borrow();
        let Some(dom) = dom_g.as_ref() else {
            return false;
        };
        if dom
            .read_view()
            .get(diting_dom::NodeId::new(nid as u32))
            .is_some_and(|n| n.get_attribute(prop).is_some())
        {
            return false;
        }
    }
    rv.set_null();
    true
}

crate::webidl::core::v8_util::webidl_fast_cb!(fn cb_on_get(
    fast(iso, args, mut rv) {
        try_on_get_zero_tls(iso, &args, &mut rv)
    }
    slow(scope, args, mut rv) {
        let raw_d = args.data();
        let Ok(raw_s) = Local::<v8::String>::try_from(raw_d) else {
            return;
        };
        let mut raw_buf = [0u8; 64];
        let raw_owned;
        let raw_str: &str = match crate::dom_wrapper::v8_str_ascii_fast(scope, raw_s, &mut raw_buf) {
            Some(s) => s,
            None => {
                raw_owned = raw_s.to_rust_string_lossy(scope);
                &raw_owned
            }
        };
        let (fallback, name_v): (bool, Local<v8::Value>) = match raw_str.strip_prefix('!') {
            Some(rest) => (true, istr(scope, rest.as_bytes()).into()),
            None => (false, raw_d),
        };
        let this = args.this();
        let sk = istr(scope, b"__onHandlers");
        if let Some(store) = this.get(scope, sk.into()).and_then(as_obj)
            && let Ok(nk) = Local::<v8::Name>::try_from(name_v)
            && store.has_own_property(scope, nk) == Some(true)
            && let Some(val) = store.get(scope, name_v)
        {
            rv.set(val);
            return;
        }
        if fallback {
            let is_el =
                if let Some((_, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
                    // fast-path: non-packed / proxy receivers fall back to `nodeType` property read below.
                    (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
                } else {
                    let ntk = istr(scope, b"nodeType");
                    this.get(scope, ntk.into())
                        .and_then(|v| v.int32_value(scope))
                        == Some(1)
                };
            if is_el {
                let global = scope.get_current_context().global(scope);
                if let Some(res) = priv_call(
                    scope,
                    global,
                    b"diting#g:resolveInlineHandler",
                    &[this.into(), name_v],
                ) {
                    rv.set(res);
                    return;
                }
            }
        }
        rv.set_null();
    }
));

#[inline]
fn dom_elem_lacks_inline_on_attr(
    scope: &v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    prop: &str,
) -> bool {
    // fast-path: only skips `__onHandlers` creation for packed native DOM elements without inline attr;
    // proxies / non-DOM targets take the full `__onHandlers` store path in `cb_on_set`.
    let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        return false;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        h.0.read_view()
            .get(diting_dom::NodeId::new(nid as u32))
            .is_none_or(|n| n.get_attribute(prop).is_none())
    }) == Some(true)
}

webidl_cb!(fn cb_on_set(scope, args) {
    let name_v = args.data();
    let Ok(name_s) = Local::<v8::String>::try_from(name_v) else {
        return;
    };
    let raw = args.get(0);
    let is_fn = raw.is_function();
    let this = args.this();
    let sk = istr(scope, b"__onHandlers");
    let store_opt = this.get(scope, sk.into()).and_then(as_obj);

    let mut name_buf = [0u8; 64];
    let name_owned;
    let prop: &str = match crate::dom_wrapper::v8_str_ascii_fast(scope, name_s, &mut name_buf) {
        Some(s) => s,
        None => {
            name_owned = name_s.to_rust_string_lossy(scope);
            &name_owned
        }
    };

    if !is_fn {
        match store_opt {
            None => {
                if dom_elem_lacks_inline_on_attr(scope, this, prop) {
                    if let Some(ev_name) = prop.strip_prefix("on") {
                        crate::native::event_target_cdp::clear_on_handler_if_present(
                            scope, this, ev_name,
                        );
                    }
                    return;
                }
                let s = v8::Object::new(scope);
                this.set(scope, sk.into(), s.into());
                let nl: Local<v8::Value> = v8::null(scope).into();
                s.set(scope, name_v, nl);
                if let Some(ev_name) = prop.strip_prefix("on") {
                    crate::native::event_target_cdp::clear_on_handler_if_present(
                        scope, this, ev_name,
                    );
                }
                return;
            }
            Some(store) => {
                let prev = store.get(scope, name_v);
                if prev.is_some_and(|p| p.is_null()) {
                    return;
                }
                if prev.is_some_and(|p| p.is_undefined())
                    && dom_elem_lacks_inline_on_attr(scope, this, prop)
                {
                    if let Some(ev_name) = prop.strip_prefix("on") {
                        crate::native::event_target_cdp::clear_on_handler_if_present(
                            scope, this, ev_name,
                        );
                    }
                    return;
                }
                let nl: Local<v8::Value> = v8::null(scope).into();
                store.set(scope, name_v, nl);
                if let Some(ev_name) = prop.strip_prefix("on") {
                    crate::native::event_target_cdp::clear_on_handler_if_present(
                        scope, this, ev_name,
                    );
                }
                return;
            }
        }
    }

    let (store, already_same_fn) = match store_opt {
        Some(s) => {
            let same = s.get(scope, name_v).is_some_and(|p| p.strict_equals(raw));
            (s, same)
        }
        None => {
            let s = v8::Object::new(scope);
            this.set(scope, sk.into(), s.into());
            (s, false)
        }
    };
    if !already_same_fn {
        store.set(scope, name_v, raw);
    }
    if let Some(ev_name) = prop.strip_prefix("on") {
        crate::native::event_target_cdp::sync_on_handler_and_stamp(
            scope,
            this,
            ev_name,
            raw,
            already_same_fn,
        );
    } else {
        crate::native::event_target::stamp_incumbent_on_handler(scope, raw);
    }
});

// Constant getters: 0=null, 1=0, 2=1, 3=Element.assignedSlot, 4=Element.clientTop, 5=Element.clientLeft
webidl_cb!(pub(crate) fn cb_const_get(scope, args, mut rv) {
    let tag = args.data().int32_value(scope).unwrap_or(0);
    let v: Local<v8::Value> = match tag {
        0 => {
            let this = args.this();
            let pk_s = istr(scope, b"diting::elPfx");
            let pfx_pk = v8::Private::for_api(scope, Some(pk_s));
            if let Some(pv) = this
                .get_private(scope, pfx_pk)
                .filter(|v| !v.is_undefined())
            {
                pv
            } else {
                let k = istr(scope, b"_pfx");
                match this.get(scope, k.into()) {
                    Some(pv) if pv.is_null() => pv,
                    Some(pv) if pv.is_string() && pv.boolean_value(scope) => pv,
                    _ => {
                        if let Some(pfx) = crate::webidl::dom::domcore_node::nid_i32(scope, this)
                            .and_then(|nid| {
                                crate::dom_direct::with_dom_tree_ref(scope, |h| h.elem_prefix(nid))
                                    .flatten()
                            })
                        {
                            v8::String::new(scope, &pfx).unwrap().into()
                        } else {
                            let tk = istr(scope, b"tagName");
                            this.get(scope, tk.into())
                                .filter(|v| v.is_string())
                                .and_then(|v| {
                                    let s = v.to_rust_string_lossy(scope);
                                    s.split_once(':').map(|(p, _)| p.to_string())
                                })
                                .filter(|p| !p.is_empty())
                                .map(|p| v8::String::new(scope, &p).unwrap().into())
                                .unwrap_or_else(|| v8::null(scope).into())
                        }
                    }
                }
            }
        }
        1 => v8::Integer::new(scope, 0).into(),
        2 => v8::Integer::new(scope, 1).into(),
        3 => {
            let global = scope.get_current_context().global(scope);
            if !is_instance_of_global(scope, global, args.this().into(), "Element") {
                crate::webidl::core::convert::illegal_invocation(scope);
                return;
            }
            crate::webidl::dom::domcore_node::nid_i32(scope, args.this())
                .and_then(|nid| {
                    let slot_nid =
                        crate::dom_direct::with_dom_tree_ref(scope, |d| d.assigned_slot_open(nid))?;
                    if slot_nid < 0 {
                        return None;
                    }
                    let w = crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, slot_nid);
                    (!w.is_null_or_undefined() && w.boolean_value(scope)).then_some(w)
                })
                .unwrap_or_else(|| v8::null(scope).into())
        }
        4 | 5 => {
            let global = scope.get_current_context().global(scope);
            let this = args.this();
            if !is_instance_of_global(scope, global, this.into(), "Element") {
                crate::webidl::core::convert::illegal_invocation(scope);
                return;
            }
            let n = if crate::webidl::dom::domcore_elem_box::is_viewport_root(scope, this) {
                0.0
            } else {
                crate::webidl::dom::domcore_elem_box::query_client_offset_geom(scope, global, this, false)
                    .map(|g| if tag == 4 { g[0] } else { g[1] })
                    .unwrap_or(0.0)
            };
            v8::Number::new(scope, n).into()
        }
        _ => v8::null(scope).into(),
    };
    rv.set(v);
});

// ---- Private slots on Element/HTMLElement/SVGElement
const PRIV_HT_NONCE: &[u8] = b"diting#ht_nonce";
const PRIV_HT_PART: &[u8] = b"diting#ht_part";
const PRIV_HT_FOCUS_GROUP: &[u8] = b"diting#ht_focus_group";
const PRIV_HT_ARIA_ACTIONS: &[u8] = b"diting#ht_aria_actions";

// ---- htctx layout:
//   [0] stylemap_sctx (Array)
//   [1] native_matches (Function | undefined)

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_fn, istr, priv_get, priv_get_obj, priv_set, webidl_cb,
};

fn call_m<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<v8::Object>,
    name: &str,
    argv: &[Local<v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let k = v8::String::new(scope, name).unwrap();
    let f = as_fn(obj.get(scope, k.into())?)?;
    f.call(scope, obj.into(), argv)
}

fn get_attr_opt(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<v8::Object>,
    attr: &str,
) -> Option<Option<String>> {
    let ak = v8::String::new(scope, attr).unwrap();
    let v = call_m(scope, el, "getAttribute", &[ak.into()])?;
    if v.is_null_or_undefined() {
        Some(None)
    } else {
        Some(Some(v.to_rust_string_lossy(scope)))
    }
}

fn set_attr_s(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str, val: &str) {
    let ak = v8::String::new(scope, attr).unwrap();
    let vv = v8::String::new(scope, val).unwrap();
    let _ = call_m(scope, el, "setAttribute", &[ak.into(), vv.into()]);
}

fn remove_attr_s(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, attr: &str) {
    let ak = v8::String::new(scope, attr).unwrap();
    let _ = call_m(scope, el, "removeAttribute", &[ak.into()]);
}

fn freeze_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let global = scope.get_current_context().global(scope);
    let ok = istr(scope, b"Object");
    let fk = istr(scope, b"freeze");
    if let Some(oc) = global.get(scope, ok.into()).and_then(as_obj)
        && let Some(ff) = oc.get(scope, fk.into()).and_then(as_fn)
        && let Some(res) = ff.call(scope, oc.into(), &[val])
    {
        return res;
    }
    val
}

use crate::webidl::core::v8_util::rejected_promise;

fn new_dom_token_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<v8::Object>,
    attr: &str,
    empty_supported: bool,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let dk = istr(scope, b"DOMTokenList");
    let ctor = as_fn(global.get(scope, dk.into())?)?;
    let ak = v8::String::new(scope, attr).unwrap();
    let obj = if empty_supported {
        let arr = v8::Array::new(scope, 0);
        ctor.new_instance(scope, &[el.into(), ak.into(), arr.into()])?
    } else {
        ctor.new_instance(scope, &[el.into(), ak.into()])?
    };
    Some(obj.into())
}

// ht getter tags:
// 0=translate, 1=spellcheck, 2=autocorrect, 3=ariaActionsElements,
// 4=focusGroup, 5=nonce, 6=contentEditable, 7=isContentEditable,
// 8=outerText, 9=editContext, 10=part, 11=attributeStyleMap
webidl_cb!(pub(crate) fn cb_ht_get(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let htctx = get_htctx(scope)?;
    let el = args.this();
match tag {
        0 => {
            // HTML §3.2.6.2: walk up parentNode across HTML and non-HTML elements.
            // HTML elements inspect the `translate` attribute ASCII case-insensitively:
            // "" or "yes" => true, "no" => false, absent/invalid => inherit.
            // Non-HTML elements always inherit; root defaults to translate-enabled (true).
            let mut cur_opt = Some(el);
            let mut result = true;
            let pnk = istr(scope, b"parentNode");
            let ntk = istr(scope, b"nodeType");
            let nsk = istr(scope, b"namespaceURI");
            for _ in 0..1024 {
                let Some(cur) = cur_opt else {
                    break;
                };
                if cur.get(scope, ntk.into()).and_then(|v| v.int32_value(scope)) != Some(1) {
                    break;
                }
                let is_html = cur.get(scope, nsk.into()).is_none_or(|v| {
                    v.is_null_or_undefined()
                        || v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml"
                });
                if is_html
                    && let Some(a) = get_attr_opt(scope, cur, "translate")?
                {
                    if a.is_empty() || a.eq_ignore_ascii_case("yes") {
                        result = true;
                        break;
                    }
                    if a.eq_ignore_ascii_case("no") {
                        result = false;
                        break;
                    }
                }
                cur_opt = cur.get(scope, pnk.into()).and_then(as_obj);
            }
            rv.set_bool(result);
        }
        1 => {
            let a = get_attr_opt(scope, el, "spellcheck")?;
            let b = match a.as_deref() {
                Some("true") => true,
                Some("false") => false,
                _ => true,
            };
            rv.set_bool(b);
        }
        2 => {
            let a = get_attr_opt(scope, el, "autocorrect")?;
            let b = match a {
                None => true,
                Some(s) => s.to_lowercase() != "off",
            };
            rv.set_bool(b);
        }
        3 => {
            let attr = get_attr_opt(scope, el, "aria-actions")?;
            if let Some(s) = priv_get_obj(scope, el, PRIV_HT_ARIA_ACTIONS) {
                let mk = istr(scope, b"mode");
                let wk = istr(scope, b"written");
                let lk = istr(scope, b"list");
                let is_exp = s
                    .get(scope, mk.into())
                    .map(|v| v.to_rust_string_lossy(scope) == "explicit")
                    .unwrap_or(false);
                let written = s.get(scope, wk.into()).and_then(|v| {
                    if v.is_null_or_undefined() {
                        None
                    } else {
                        Some(v.to_rust_string_lossy(scope))
                    }
                });
                if is_exp && attr == written {
                    let list_v = s.get(scope, lk.into());
                    match list_v.and_then(as_arr) {
                        Some(arr) => {
                            let len = arr.length();
                            let copy = v8::Array::new(scope, len as i32);
                            for i in 0..len {
                                if let Some(it) = arr.get_index(scope, i) {
                                    copy.set_index(scope, i, it);
                                }
                            }
                            let fr = freeze_val(scope, copy.into());
                            rv.set(fr);
                        }
                        None => rv.set_null(),
                    }
                    return None;
                }
            }
            let Some(attr_str) = attr else {
                rv.set_null();
                return None;
            };
            let global = scope.get_current_context().global(scope);
            let dk = istr(scope, b"document");
            let doc = global.get(scope, dk.into()).and_then(as_obj);
            let root = call_m(scope, el, "getRootNode", &[])
                .and_then(as_obj)
                .or(doc);
            let gebi_k = istr(scope, b"getElementById");
            let scope_obj = root
                .filter(|r| {
                    r.get(scope, gebi_k.into())
                        .map(|v| v.is_function())
                        .unwrap_or(false)
                })
                .or(doc);
            let mut hits = Vec::new();
            if let Some(so) = scope_obj
                && let Some(gebi) = so.get(scope, gebi_k.into()).and_then(as_fn) {
                    for id in attr_str.split([' ', '\t', '\n', '\x0c', '\r']) {
                        if id.is_empty() {
                            continue;
                        }
                        let idv = v8::String::new(scope, id).unwrap();
                        if let Some(hit) = gebi.call(scope, so.into(), &[idv.into()])
                            && !hit.is_null_or_undefined() {
                                hits.push(hit);
                            }
                    }
                }
            let out = v8::Array::new(scope, hits.len() as i32);
            for (i, h) in hits.into_iter().enumerate() {
                out.set_index(scope, i as u32, h);
            }
            let fr = freeze_val(scope, out.into());
            rv.set(fr);
        }
        4 => {
            if let Some(p) = priv_get(scope, el, PRIV_HT_FOCUS_GROUP) {
                rv.set(p);
                return None;
            }
            if let Some(p) = new_dom_token_list(scope, el, "focusgroup", true) {
                priv_set(scope, el, PRIV_HT_FOCUS_GROUP, p);
                rv.set(p);
            }
        }
        5 => {
            let v = priv_get(scope, el, PRIV_HT_NONCE)
                .filter(|v| !v.is_null())
                .unwrap_or_else(|| v8::String::empty(scope).into());
            rv.set(v);
        }
        6 => {
            let a = get_attr_opt(scope, el, "contenteditable")?;
            let out = match a {
                None => "inherit",
                Some(s) => match s.to_lowercase().as_str() {
                    "" | "true" => "true",
                    "false" => "false",
                    "plaintext-only" => "plaintext-only",
                    _ => "inherit",
                },
            };
            rv.set(v8::String::new(scope, out).unwrap().into());
        }
        7 => {
            let a = get_attr_opt(scope, el, "contenteditable")?;
            let b = match a {
                None => false,
                Some(s) => matches!(s.to_lowercase().as_str(), "" | "true" | "plaintext-only"),
            };
            rv.set_bool(b);
        }
        8 => {
            let ik = istr(scope, b"innerText");
            rv_opt(&mut rv, el.get(scope, ik.into()));
        }
        9 => rv.set_null(),
        10 => {
            if let Some(p) = priv_get(scope, el, PRIV_HT_PART) {
                rv.set(p);
                return None;
            }
            if let Some(p) = new_dom_token_list(scope, el, "part", false) {
                priv_set(scope, el, PRIV_HT_PART, p);
                rv.set(p);
            }
        }
        11 => {
            let sctx = idx_arr(scope, htctx, 0)?;
            rv_opt(&mut rv, stylemap_for_element(scope, sctx, el));
        }
        _ => {}
    }
});

// ht setter tags:
// 0=translate, 1=spellcheck, 2=autocorrect, 3=ariaActionsElements,
// 4=focusGroup, 5=nonce, 6=contentEditable, 8=outerText, 9=editContext,
// 10=part, 12=classList, 13=outerHTML
webidl_cb!(pub(crate) fn cb_ht_set(scope, args) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let el = args.this();
    let v = args.get(0);
    match tag {
        0 => {
            let b = v.boolean_value(scope);
            set_attr_s(scope, el, "translate", if b { "yes" } else { "no" });
        }
        1 => {
            let b = v.boolean_value(scope);
            set_attr_s(scope, el, "spellcheck", if b { "true" } else { "false" });
        }
        2 => {
            let b = v.boolean_value(scope);
            set_attr_s(scope, el, "autocorrect", if b { "on" } else { "off" });
        }
        3 => {
            let pre = "Failed to set the 'ariaActionsElements' property on 'Element'";
            if v.is_null_or_undefined() {
                let s = v8::Object::new(scope);
                let mk = istr(scope, b"mode");
                let lk = istr(scope, b"list");
                let wk = istr(scope, b"written");
                let mv = istr(scope, b"explicit");
                let nv = v8::null(scope);
                s.set(scope, mk.into(), mv.into());
                s.set(scope, lk.into(), nv.into());
                s.set(scope, wk.into(), nv.into());
                priv_set(scope, el, PRIV_HT_ARIA_ACTIONS, s.into());
                remove_attr_s(scope, el, "aria-actions");
                return None;
            }
            if v.is_string() {
                fail(
                    scope,
                    "The provided value cannot be converted to a sequence.",
                    Some(pre),
                );
                return None;
            }
            let Some(obj) = as_obj(v) else {
                fail(
                    scope,
                    "The provided value cannot be converted to a sequence.",
                    Some(pre),
                );
                return None;
            };
            let iter_sym = v8::Symbol::get_iterator(scope);
            let Some(iter_fn) = obj.get(scope, iter_sym.into()).and_then(as_fn) else {
                fail(
                    scope,
                    "The provided value cannot be converted to a sequence.",
                    Some(pre),
                );
                return None;
            };
            let iter = iter_fn.call(scope, obj.into(), &[]).and_then(as_obj)?;
            let next_k = istr(scope, b"next");
            let done_k = istr(scope, b"done");
            let val_k = istr(scope, b"value");
            let next_fn = iter.get(scope, next_k.into()).and_then(as_fn)?;
            let global = scope.get_current_context().global(scope);
            let mut items = Vec::new();
            loop {
                let step = next_fn.call(scope, iter.into(), &[]).and_then(as_obj)?;
                if step
                    .get(scope, done_k.into())
                    .map(|d| d.boolean_value(scope))
                    .unwrap_or(true)
                {
                    break;
                }
                let item = step.get(scope, val_k.into())?;
                if !is_instance_of_global(scope, global, item, "Element") {
                    fail(
                        scope,
                        "The provided value cannot be converted to a sequence.",
                        Some(pre),
                    );
                    return None;
                }
                items.push(item);
            }
            let list = v8::Array::new(scope, items.len() as i32);
            for (i, it) in items.into_iter().enumerate() {
                list.set_index(scope, i as u32, it);
            }
            set_attr_s(scope, el, "aria-actions", "");
            let s = v8::Object::new(scope);
            let mk = istr(scope, b"mode");
            let lk = istr(scope, b"list");
            let wk = istr(scope, b"written");
            let mv = istr(scope, b"explicit");
            let wv = v8::String::empty(scope);
            s.set(scope, mk.into(), mv.into());
            s.set(scope, lk.into(), list.into());
            s.set(scope, wk.into(), wv.into());
            priv_set(scope, el, PRIV_HT_ARIA_ACTIONS, s.into());
        }
        4 => {
            let s = v.to_string(scope)?;
            let rs = s.to_rust_string_lossy(scope);
            set_attr_s(scope, el, "focusgroup", &rs);
        }
        5 => {
            let s = dom_string(
                scope,
                v,
                "Failed to set the 'nonce' property on 'HTMLElement'",
            )?;
            let sv = v8::String::new(scope, &s).unwrap();
            priv_set(scope, el, PRIV_HT_NONCE, sv.into());
        }
        6 => {
            let pre = "Failed to set the 'contentEditable' property on 'HTMLElement'";
            let s = dom_string(scope, v, pre)?;
            let low = s.to_lowercase();
            match low.as_str() {
                "true" | "false" | "plaintext-only" => set_attr_s(scope, el, "contenteditable", &low),
                "inherit" => remove_attr_s(scope, el, "contenteditable"),
                _ => throw_dom_exception(
                    scope,
                    &format!("{pre}: The value provided ('{s}') is not one of 'true', 'false', 'plaintext-only', or 'inherit'."),
                    "SyntaxError",
                ),
            }
        }
        8 => {
            let pk = istr(scope, b"parentNode");
            let parent = el.get(scope, pk.into()).and_then(as_obj);
            let Some(parent) = parent else {
                throw_dom_exception(
                    scope,
                    "Failed to set the 'outerText' property on 'HTMLElement': The element has no parent.",
                    "NoModificationAllowedError",
                );
                return None;
            };
            let raw_s = if v.is_undefined() {
                "undefined".to_string()
            } else if v.is_null() {
                String::new()
            } else {
                let s = v.to_string(scope)?;
                s.to_rust_string_lossy(scope)
            };
            let global = scope.get_current_context().global(scope);
            let odk = istr(scope, b"ownerDocument");
            let dk = istr(scope, b"document");
            let doc = el
                .get(scope, odk.into())
                .and_then(as_obj)
                .or_else(|| global.get(scope, dk.into()).and_then(as_obj));
            let doc = doc?;
            let nsk = istr(scope, b"nextSibling");
            let psk = istr(scope, b"previousSibling");
            let next_sib = el.get(scope, nsk.into()).and_then(as_obj);
            let prev_sib = el.get(scope, psk.into()).and_then(as_obj);
            let frag = crate::webidl::dom::inner_text::build_rendered_text_fragment(scope, doc, &raw_s)?;
            // HTML §8.1.4.2 outerText: if fragment has no children, append an empty Text node.
            let fck = istr(scope, b"firstChild");
            let has_child = frag
                .get(scope, fck.into())
                .is_some_and(|c| !c.is_null_or_undefined());
            if !has_child {
                let emp: Local<v8::Value> = v8::String::empty(scope).into();
                if let Some(tn) = call_m(scope, doc, "createTextNode", &[emp]) {
                    let _ = call_m(scope, frag, "appendChild", &[tn]);
                }
            }
            let _ = call_m(scope, parent, "replaceChild", &[frag.into(), el.into()]);
            // Merge adjacent Text nodes immediately before `next_sib` and after `prev_sib`.
            let ntk = istr(scope, b"nodeType");
            let datak = istr(scope, b"data");
            let lck = istr(scope, b"lastChild");
            let is_text = |sc: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>| {
                o.get(sc, ntk.into()).and_then(|x| x.int32_value(sc)) == Some(3)
            };
            if let Some(nxt) = next_sib
                && is_text(scope, nxt) {
                    let node_before = nxt
                        .get(scope, psk.into())
                        .and_then(as_obj)
                        .or_else(|| parent.get(scope, lck.into()).and_then(as_obj));
                    if let Some(nb) = node_before
                        && !nb.strict_equals(nxt.into()) && is_text(scope, nb) {
                            let d1 = nb
                                .get(scope, datak.into())
                                .map(|x| x.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                            let d2 = nxt
                                .get(scope, datak.into())
                                .map(|x| x.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                            let joined = v8::String::new(scope, &format!("{d1}{d2}")).unwrap();
                            let _ = nb.set(scope, datak.into(), joined.into());
                            let _ = call_m(scope, parent, "removeChild", &[nxt.into()]);
                        }
                }
            if let Some(prv) = prev_sib
                && is_text(scope, prv) {
                    let node_after = prv.get(scope, nsk.into()).and_then(as_obj);
                    if let Some(na) = node_after
                        && !na.strict_equals(prv.into()) && is_text(scope, na) {
                            let d1 = prv
                                .get(scope, datak.into())
                                .map(|x| x.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                            let d2 = na
                                .get(scope, datak.into())
                                .map(|x| x.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                            let joined = v8::String::new(scope, &format!("{d1}{d2}")).unwrap();
                            let _ = prv.set(scope, datak.into(), joined.into());
                            let _ = call_m(scope, parent, "removeChild", &[na.into()]);
                        }
                }
        }
        9 => {}
        10 => {
            let s = if v.is_null_or_undefined() {
                String::new()
            } else {
                let s = v.to_string(scope)?;
                s.to_rust_string_lossy(scope)
            };
            set_attr_s(scope, el, "part", &s);
        }
        12 => {
            let sv: Local<v8::Value> = if v.is_null_or_undefined() {
                v8::String::empty(scope).into()
            } else {
                let s = v.to_string(scope)?;
                s.into()
            };
            set_istr(scope, el, b"className", sv);
        }
        13 => {
            let pk = istr(scope, b"parentNode");
            let parent = el.get(scope, pk.into()).and_then(as_obj)?;
            let ntk = istr(scope, b"nodeType");
            let p_nt = parent
                .get(scope, ntk.into())
                .and_then(|n| n.int32_value(scope))
                .unwrap_or(0);
            if p_nt == 9 {
                crate::webidl::core::convert::throw_dom_exception(
                    scope,
                    "Failed to set the 'outerHTML' property on 'Element': This element's parent is of type '#document', which is not an element node.",
                    "NoModificationAllowedError",
                );
                return None;
            }
            let sv = if v.is_null() {
                v8::String::empty(scope)
            } else {

                v.to_string(scope)?
            };
            let is_html_parent = p_nt == 1 && {
                let tk = istr(scope, b"tagName");
                parent
                    .get(scope, tk.into())
                    .is_some_and(|t| t.to_rust_string_lossy(scope).eq_ignore_ascii_case("html"))
            };
            if is_html_parent {
                let global = scope.get_current_context().global(scope);
                replace_html_child_outer_html(scope, global, el, sv);
                return None;
            }
            // HTML §8.4 / DOM-Parsing: parse in `parent`'s context into a
            // `DocumentFragment` and `parent.replaceChild(frag, el)` so
            // MutationObserver receives a single atomic `childList` record.
            let global = scope.get_current_context().global(scope);
            let owner_doc = {
                let odk = istr(scope, b"ownerDocument");
                el.get(scope, odk.into())
                    .and_then(as_obj)
                    .or_else(|| {
                        let dk = istr(scope, b"document");
                        global.get(scope, dk.into()).and_then(as_obj)
                    })
            };
            let ctx_tag = if p_nt == 1 {
                let lnk = istr(scope, b"localName");
                parent
                    .get(scope, lnk.into())
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "div".to_string())
            } else {
                "div".to_string()
            };
            let mut replaced = false;
            if let Some(doc) = owner_doc {
                let ctx_v = v8::String::new(scope, &ctx_tag).unwrap();
                let frag_opt = call_m(scope, doc, "createElement", &[ctx_v.into()])
                    .and_then(as_obj)
                    .and_then(|tmp| {
                        let ihk = istr(scope, b"innerHTML");
                        tmp.set(scope, ihk.into(), sv.into())?;
                        let frag = call_m(scope, doc, "createDocumentFragment", &[])
                            .and_then(as_obj)?;
                        let fck = istr(scope, b"firstChild");
                        for _ in 0..100_000 {
                            let Some(fc) = tmp.get(scope, fck.into()).filter(|c| c.is_object())
                            else {
                                break;
                            };
                            call_m(scope, frag, "appendChild", &[fc])?;
                        }
                        Some(frag)
                    });
                if let Some(frag) = frag_opt {
                    let _ = call_m(scope, parent, "replaceChild", &[frag.into(), el.into()]);
                    replaced = true;
                }
            }
            if !replaced {
                let pos = istr(scope, b"beforebegin");
                if call_m(scope, el, "insertAdjacentHTML", &[pos.into(), sv.into()]).is_some() {
                    let _ = call_m(scope, el, "remove", &[]);
                }
            }
        }
        _ => {}
    }
});

// ht call tags:
// 0=hasAttributeNS(2), 1=scrollIntoViewIfNeeded(0), 2=webkitMatchesSelector(1),
// 3=computedStyleMap(0), 4=moveBefore(Element,2), 5=moveBefore(Document,2),
// 6=moveBefore(DocumentFragment,2), 7=requestFullscreen(0),
// 8=webkitRequestFullScreen(0), 9=webkitRequestFullscreen(0),
// 10=requestPointerLock(0), 11=ariaNotify(1)
webidl_cb!(pub(crate) fn cb_ht_call(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let htctx = get_htctx(scope)?;
    let el = args.this();
match tag {
        0 => {
            if !require_args(
                scope,
                args.length(),
                2,
                "Failed to execute 'hasAttributeNS' on 'Element'",
            ) {
                return None;
            }
            if let Some(res) = call_m(scope, el, "getAttributeNS", &[args.get(0), args.get(1)]) {
                rv.set(v8::Boolean::new(scope, !res.is_null()).into());
            }
        }
        1 => {
            // Element.prototype.scrollIntoViewIfNeeded(centerIfNeeded = true)
            let center_if_needed = args.length() == 0
                || args.get(0).is_undefined()
                || args.get(0).boolean_value(scope);
            let global = scope.get_current_context().global(scope);
            let is_conn = crate::webidl::fetch::blob_form::get_prop(scope, el, "isConnected")
                .is_some_and(|v| v.boolean_value(scope));
            if !is_conn {
                return None;
            }
            if let Some(r) = call_m(scope, el, "getBoundingClientRect", &[]).and_then(as_obj) {
                let num = |sc: &mut v8::PinScope<'_, '_>, o: Local<'_, v8::Object>, k: &str| {
                    crate::webidl::fetch::blob_form::get_prop(sc, o, k)
                        .and_then(|v| v.number_value(sc))
                        .filter(|v| v.is_finite())
                        .unwrap_or(0.0)
                };
                let (et, eb, el_l, er) = (
                    num(scope, r, "top"),
                    num(scope, r, "bottom"),
                    num(scope, r, "left"),
                    num(scope, r, "right"),
                );
                // Check nearest scroll container or viewport to see if already visible.
                let mut clip = (
                    0.0,
                    crate::webidl::dom::domcore_elem_box::win_dim(scope, global, false),
                    0.0,
                    crate::webidl::dom::domcore_elem_box::win_dim(scope, global, true),
                );
                let mut cur =
                    crate::webidl::fetch::blob_form::get_prop(scope, el, "parentElement")
                        .and_then(as_obj);
                for _ in 0..256 {
                    let Some(anc) = cur else { break };
                    if crate::webidl::dom::domcore_elem_box::is_native_scroll_container(
                        scope, global, anc,
                    ) {
                        if let Some(ar) =
                            call_m(scope, anc, "getBoundingClientRect", &[]).and_then(as_obj)
                        {
                            let ct = num(scope, ar, "top") + num(scope, anc, "clientTop");
                            let cl = num(scope, ar, "left") + num(scope, anc, "clientLeft");
                            let cw = num(scope, anc, "clientWidth");
                            let ch = num(scope, anc, "clientHeight");
                            clip = (ct, ct + ch, cl, cl + cw);
                        }
                        break;
                    }
                    cur = crate::webidl::fetch::blob_form::get_prop(scope, anc, "parentElement")
                        .and_then(as_obj);
                }
                let fully_in_view = et >= clip.0 && eb <= clip.1 && el_l >= clip.2 && er <= clip.3;
                if !fully_in_view {
                    let opts = v8::Object::new(scope);
                    let align = if center_if_needed { "center" } else { "nearest" };
                    let av = crate::webidl::fetch::blob_form::v8_str(scope, align);
                    crate::webidl::fetch::blob_form::set_prop(scope, opts, "block", av.into());
                    crate::webidl::fetch::blob_form::set_prop(scope, opts, "inline", av.into());
                    let _ = call_m(scope, el, "scrollIntoView", &[opts.into()]);
                }
            }
        }
        2 => {
            if args.length() < 1 {
                crate::webidl::dom::domcore_node::throw_type_in_node_realm(
                    scope,
                    el,
                    "Failed to execute 'webkitMatchesSelector' on 'Element': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let res = if let Some(nf) = idx_fn(scope, htctx, 1) {
                nf.call(scope, el.into(), &[args.get(0)])
            } else {
                call_m(scope, el, "matches", &[args.get(0)])
            };
            rv_opt(&mut rv, res);
        }
        3 => {
            let sctx = idx_arr(scope, htctx, 0)?;
            rv_opt(&mut rv, stylemap_computed_for(scope, sctx, el));
        }
        4..=6 => {
            let host = match tag {
                5 => "Document",
                6 => "DocumentFragment",
                _ => "Element",
            };
            let ctx = format!("Failed to execute 'moveBefore' on '{host}'");
            if !require_args(scope, args.length(), 2, &ctx) {
                return None;
            }
            let node = args.get(0);
            let ntk = istr(scope, b"nodeType");
            let node_type = as_obj(node)
                .and_then(|o| o.get(scope, ntk.into()))
                .and_then(|t| t.int32_value(scope));
            let Some(nt) = node_type else {
                fail(scope, "parameter 1 is not of type 'Node'.", Some(&ctx));
                return None;
            };
            let node_obj = Local::<v8::Object>::try_from(node).unwrap();
            let ref_arg = args.get(1);
            let ref_obj: Option<Local<v8::Object>> = if ref_arg.is_null_or_undefined() {
                None
            } else {
                let ref_nt = as_obj(ref_arg)
                    .and_then(|o| o.get(scope, ntk.into()))
                    .and_then(|t| t.int32_value(scope));
                if ref_nt.is_none() {
                    fail(scope, "parameter 2 is not of type 'Node'.", Some(&ctx));
                    return None;
                }
                Some(Local::<v8::Object>::try_from(ref_arg).unwrap())
            };
            let invalid_msg = format!(
                "{ctx}: State-preserving atomic move cannot be performed on nodes participating in an invalid hierarchy."
            );
            // Node must be an Element or CharacterData (1, 3, 4, 7, 8).
            if !matches!(nt, 1 | 3 | 4 | 7 | 8) {
                throw_dom_exception(scope, &invalid_msg, "HierarchyRequestError");
                return None;
            }
            let pk = istr(scope, b"parentNode");
            let has_parent = node_obj
                .get(scope, pk.into())
                .is_some_and(|p| p.is_object() && !p.is_null());
            if !has_parent {
                throw_dom_exception(scope, &invalid_msg, "HierarchyRequestError");
                return None;
            }
            // Same shadow-including root (`getRootNode({ composed: true })`).
            let opts = v8::Object::new(scope);
            let ck = istr(scope, b"composed");
            let tr = v8::Boolean::new(scope, true);
            opts.set(scope, ck.into(), tr.into());
            let node_root = call_m(scope, node_obj, "getRootNode", &[opts.into()]);
            let el_root = call_m(scope, el, "getRootNode", &[opts.into()]);
            let same_root = match (node_root, el_root) {
                (Some(nr), Some(er)) => nr.strict_equals(er),
                _ => false,
            };
            if !same_root {
                throw_dom_exception(scope, &invalid_msg, "HierarchyRequestError");
                return None;
            }
            // Reject host-including inclusive ancestor.
            let mut anc = Some(el);
            let hk = istr(scope, b"host");
            for _ in 0..4096 {
                let Some(cur) = anc else {
                    break;
                };
                if cur.strict_equals(node) {
                    throw_dom_exception(scope, &invalid_msg, "HierarchyRequestError");
                    return None;
                }
                let next = cur
                    .get(scope, pk.into())
                    .filter(|p| p.is_object() && !p.is_null())
                    .or_else(|| {
                        cur.get(scope, hk.into())
                            .filter(|h| h.is_object() && !h.is_null())
                    })
                    .and_then(as_obj);
                anc = next.filter(|n| !n.strict_equals(cur.into()));
            }
            let global = scope.get_current_context().global(scope);
            if tag == 5
                && !crate::webidl::dom::domcore_node_tree::check_pre_insert_valid(
                    scope,
                    global,
                    el,
                    node_obj,
                    ref_obj,
                    false,
                    false,
                    "moveBefore",
                )
            {
                return None;
            }
            if let Some(ro) = ref_obj {
                let ref_ok = ro
                    .get(scope, pk.into())
                    .map(|p| p.strict_equals(el.into()))
                    .unwrap_or(false);
                if !ref_ok {
                    throw_dom_exception(
                        scope,
                        &format!("{ctx}: The node before which the new node is to be inserted is not a child of this node."),
                        "NotFoundError",
                    );
                    return None;
                }
            }
            let _ = crate::webidl::dom::domcore_node_tree::perform_atomic_move_before(
                scope, global, el, node_obj, ref_obj,
            );
        }
        7 => {
            rv_opt(
                &mut rv,
                crate::webidl::dom::docmisc_api::request_fullscreen_for_el(scope, el),
            );
        }
        8 | 9 => {}
        10 => {
            let global = scope.get_current_context().global(scope);
            let dk = istr(scope, b"DOMException");
            if let Some(ctor) = global.get(scope, dk.into()).and_then(as_fn) {
                let m = v8::String::new(
                    scope,
                    "The root document of this element is not valid for pointer lock.",
                )
                .unwrap();
                let n = istr(scope, b"WrongDocumentError");
                if let Some(err) = ctor.new_instance(scope, &[m.into(), n.into()]) {
                    rv_opt(&mut rv, rejected_promise(scope, err.into()));
                }
            }
        }
        11 => {
            let _ = require_args(
                scope,
                args.length(),
                1,
                "Failed to execute 'ariaNotify' on 'Element'",
            );
        }
        _ => {}
    }
});

fn replace_html_child_outer_html(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    html_js: Local<'_, v8::String>,
) {
    let Some(ref_id) = crate::webidl::dom::domcore_node::nid_i32(scope, el) else {
        return;
    };
    let parent_nid_i32 =
        crate::dom_direct::with_dom_tree_ref(scope, |h| h.parent_node(ref_id)).unwrap_or(-1);
    if parent_nid_i32 < 0 {
        return;
    }
    let Some(eid) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        h.create_element("html", "http://www.w3.org/1999/xhtml")
    })
    .filter(|&id| id >= 0) else {
        return;
    };
    let html_s = html_js.to_rust_string_lossy(scope);
    let Some(hw) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
        c.set_inner_html(dom, h, eid, &html_s, false)
    }) else {
        return;
    };
    if !hw.detached.is_empty() {
        crate::dom_wrapper::wrapper_demote_nids(scope, &hw.detached);
        crate::dom_wrapper::queue_detached_roots_for_gc(scope, &hw.detached_roots);
    }
    if let Some(child_ids) = crate::dom_direct::with_dom_tree_ref(scope, |h| h.child_nids(eid)) {
        let p_nid_v: Local<v8::Value> = v8::Integer::new(scope, parent_nid_i32).into();
        for cid in child_ids {
            let cid_v: Local<v8::Value> = v8::Integer::new(scope, cid).into();
            if !crate::webidl::dom::domcore_elem_query::insert_adj_node_native(
                scope,
                global,
                p_nid_v,
                Some(ref_id),
                cid_v,
            ) {
                return;
            }
        }
    }
    let _ = call_m(scope, el, "remove", &[]);
}
