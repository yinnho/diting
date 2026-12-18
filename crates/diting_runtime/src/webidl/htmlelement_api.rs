//! Native Rust implementation of the `HTMLElement` / `Element` / `Document` /
//! `DocumentFragment` / `SVGElement` common-member layer (Phase C3c-4a,
//! replaces `platform/htmlelement.impl.js` + `platform/gen/htmlelement.gen.js`).
//!
//! All snapshot-time callbacks pass ONLY Smi indices into `.data(...)` (never
//! heap JS objects), keeping V8 152 snapshot serialization safe.

use super::convert::{dom_string, fail, throw_dom_exception};
use super::finalize::ObjHelpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set, RawCb,
};
pub use super::htmlelement_install::install_htmlelement_api;
use super::stylemap_api::{stylemap_computed_for, stylemap_for_element};
use super::value_families::{is_instance_of_global, require_args};
use v8::{Local, Name};

pub(crate) fn htmlelement_external_refs() -> [RawCb; 8] {
    [
        cb_on_get,
        cb_on_set,
        cb_const_get,
        cb_ht_get,
        cb_ht_set,
        cb_ht_call,
        cb_aria_swallow_get,
        cb_aria_swallow_set,
    ]
}

// ---- Shared prototype helpers (reused by domsmall_api, htmlmedia_api, htmlreflect_api)

pub(crate) fn has_own(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    name: &str,
) -> bool {
    let k = v8::String::new(scope, name).unwrap();
    obj.has_own_property(scope, k.into()) == Some(true)
}

pub(super) fn get_own_desc<'s>(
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

pub(super) fn reseat_proto(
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

pub(super) fn install_on_handler(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    name: &str,
    fallback: bool,
) {
    if has_own(scope, proto, name) {
        return;
    }
    let pair = v8::Array::new(scope, 2);
    let ns = v8::String::new(scope, name).unwrap();
    let fb = v8::Boolean::new(scope, fallback);
    pair.set_index(scope, 0, ns.into());
    pair.set_index(scope, 1, fb.into());
    let slot = alloc_patch_slot(scope, global, pair.into());
    let gname = format!("get {name}");
    let sname = format!("set {name}");
    let (Some(g), Some(s)) = (
        make_native_fn(scope, cb_on_get, &gname, 0, Some(slot)),
        make_native_fn(scope, cb_on_set, &sname, 1, Some(slot)),
    ) else {
        return;
    };
    let k: Local<Name> = ns.into();
    define_accessor(scope, h, proto, k, Some(g), Some(s), true, true);
}

// ---- on* handler callbacks

webidl_cb!(fn cb_on_get(scope, args, mut rv) {
    let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let Some(name_v) = pair.get_index(scope, 0) else {
        return;
    };
    let fallback = idx_bool(scope, pair, 1);
    let this = args.this();
    let sk = istr(scope, b"__onHandlers");
    if let Some(store) = this.get(scope, sk.into()).and_then(as_obj) {
        if let Ok(nk) = Local::<v8::Name>::try_from(name_v) {
            if store.has_own_property(scope, nk) == Some(true) {
                if let Some(val) = store.get(scope, name_v) {
                    rv.set(val);
                    return;
                }
            }
        }
    }
    if fallback {
        let ntk = istr(scope, b"nodeType");
        let is_el = this
            .get(scope, ntk.into())
            .and_then(|v| v.int32_value(scope))
            == Some(1);
        if is_el {
            let global = scope.get_current_context().global(scope);
            let rk = istr(scope, b"__diting_resolveInlineHandler");
            if let Some(rf) = global.get(scope, rk.into()).and_then(as_fn) {
                if let Some(res) = rf.call(scope, global.into(), &[this.into(), name_v]) {
                    rv.set(res);
                    return;
                }
            }
        }
    }
    rv.set(v8::null(scope).into());
});

webidl_cb!(fn cb_on_set(scope, args) {
    let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let Some(name_v) = pair.get_index(scope, 0) else {
        return;
    };
    let raw = args.get(0);
    let val: Local<v8::Value> = if raw.is_function() {
        crate::native::event_target::stamp_incumbent_on_handler(scope, raw);
        raw
    } else {
        v8::null(scope).into()
    };
    let this = args.this();
    let sk = istr(scope, b"__onHandlers");
    let store = match this.get(scope, sk.into()).and_then(as_obj) {
        Some(s) => s,
        None => {
            let s = v8::Object::new(scope);
            this.set(scope, sk.into(), s.into());
            s
        }
    };
    store.set(scope, name_v, val);
    let prop = name_v.to_rust_string_lossy(scope);
    if let Some(ev_name) = prop.strip_prefix("on") {
        crate::native::event_target::sync_on_handler_listener(scope, this, ev_name, val);
    }
});

// Constant getters: 0=null, 1=0, 2=1, 3=Element.assignedSlot, 4=Element.clientTop, 5=Element.clientLeft
webidl_cb!(pub(super) fn cb_const_get(scope, args, mut rv) {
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
        1 => v8::Integer::new(scope, 0).into(),
        2 => v8::Integer::new(scope, 1).into(),
        3 => {
            let global = scope.get_current_context().global(scope);
            if !is_instance_of_global(scope, global, args.this().into(), "Element") {
                super::convert::illegal_invocation(scope);
                return;
            }
            super::domcore_node_d2::nid_i32(scope, args.this())
                .and_then(|nid| {
                    let ops = super::domcore_node_d2::ops_obj(scope, global)?;
                    let cmd = super::blob_form_d1e::v8_str(scope, "assigned_slot_open");
                    let ns = super::blob_form_d1e::v8_str(scope, &nid.to_string());
                    let emp = super::blob_form_d1e::v8_str(scope, "");
                    let raw = super::blob_form_d1e::call_method(
                        scope,
                        ops,
                        "op_dom",
                        &[cmd.into(), ns.into(), emp.into()],
                    )?;
                    let slot_nid = raw.to_rust_string_lossy(scope).parse::<i32>().ok()?;
                    if slot_nid < 0 {
                        return None;
                    }
                    let sv = v8::Integer::new(scope, slot_nid);
                    let w = super::domcore_node_d2::wrap_node(scope, global, sv.into());
                    (!w.is_null_or_undefined() && w.boolean_value(scope)).then_some(w)
                })
                .unwrap_or_else(|| v8::null(scope).into())
        }
        4 | 5 => {
            let global = scope.get_current_context().global(scope);
            let this = args.this();
            if !is_instance_of_global(scope, global, this.into(), "Element") {
                super::convert::illegal_invocation(scope);
                return;
            }
            let n = if super::domcore_elem_box_d2::is_viewport_root(scope, this) {
                0.0
            } else {
                super::domcore_elem_box_d2::query_client_offset_geom(scope, global, this, false)
                    .map(|g| if tag == 4 { g[0] } else { g[1] })
                    .unwrap_or(0.0)
            };
            v8::Number::new(scope, n).into()
        }
        _ => v8::null(scope).into(),
    };
    rv.set(v);
});

webidl_cb!(pub(super) fn cb_aria_swallow_get(scope, mut rv) {
    rv.set(v8::null(scope).into());
});

pub(super) unsafe extern "C" fn cb_aria_swallow_set(_info: *const v8::FunctionCallbackInfo) {}

// ---- htctx layout:
//   [0] nonce_slots (WeakMap)
//   [1] part_cache (WeakMap)
//   [2] focus_group_cache (WeakMap)
//   [3] aria_actions (WeakMap)
//   [4] stylemap_sctx (Array)
//   [5] native_matches (Function | undefined)

use super::v8_util::{
    as_arr, as_fn, as_obj, ctx_obj, idx_arr, idx_bool, idx_fn, idx_i32, istr, webidl_cb,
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
    if let Some(oc) = global.get(scope, ok.into()).and_then(as_obj) {
        if let Some(ff) = oc.get(scope, fk.into()).and_then(as_fn) {
            if let Some(res) = ff.call(scope, oc.into(), &[val]) {
                return res;
            }
        }
    }
    val
}

use super::v8_util::rejected_promise;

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
webidl_cb!(pub(super) fn cb_ht_get(scope, args, mut rv) {
    let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let tag = idx_i32(scope, pair, 0).unwrap_or(-1);
    let Some(htctx) = idx_arr(scope, pair, 1) else {
        return;
    };
    let el = args.this();
match tag {
        0 => {
            let Some(a) = get_attr_opt(scope, el, "translate") else {
                return;
            };
            rv.set(v8::Boolean::new(scope, a.as_deref() != Some("no")).into());
        }
        1 => {
            let Some(a) = get_attr_opt(scope, el, "spellcheck") else {
                return;
            };
            let b = match a.as_deref() {
                Some("true") => true,
                Some("false") => false,
                _ => true,
            };
            rv.set(v8::Boolean::new(scope, b).into());
        }
        2 => {
            let Some(a) = get_attr_opt(scope, el, "autocorrect") else {
                return;
            };
            let b = match a {
                None => true,
                Some(s) => s.to_lowercase() != "off",
            };
            rv.set(v8::Boolean::new(scope, b).into());
        }
        3 => {
            let Some(aa_wm) = ctx_obj(scope, htctx, 3) else {
                return;
            };
            let Some(attr) = get_attr_opt(scope, el, "aria-actions") else {
                return;
            };
            if let Some(s) = wm_get(scope, aa_wm, el.into()).and_then(as_obj) {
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
                        None => rv.set(v8::null(scope).into()),
                    }
                    return;
                }
            }
            let Some(attr_str) = attr else {
                rv.set(v8::null(scope).into());
                return;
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
            if let Some(so) = scope_obj {
                if let Some(gebi) = so.get(scope, gebi_k.into()).and_then(as_fn) {
                    for id in attr_str.split([' ', '\t', '\n', '\x0c', '\r']) {
                        if id.is_empty() {
                            continue;
                        }
                        let idv = v8::String::new(scope, id).unwrap();
                        if let Some(hit) = gebi.call(scope, so.into(), &[idv.into()]) {
                            if !hit.is_null_or_undefined() {
                                hits.push(hit);
                            }
                        }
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
            let Some(cache) = ctx_obj(scope, htctx, 2) else {
                return;
            };
            if let Some(p) = wm_get(scope, cache, el.into()) {
                if !p.is_undefined() {
                    rv.set(p);
                    return;
                }
            }
            if let Some(p) = new_dom_token_list(scope, el, "focusgroup", true) {
                wm_set(scope, cache, el.into(), p);
                rv.set(p);
            }
        }
        5 => {
            let Some(wm) = ctx_obj(scope, htctx, 0) else {
                return;
            };
            let v = wm_get(scope, wm, el.into())
                .filter(|v| !v.is_undefined() && !v.is_null())
                .unwrap_or_else(|| v8::String::empty(scope).into());
            rv.set(v);
        }
        6 => {
            let Some(a) = get_attr_opt(scope, el, "contenteditable") else {
                return;
            };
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
            let Some(a) = get_attr_opt(scope, el, "contenteditable") else {
                return;
            };
            let b = match a {
                None => false,
                Some(s) => matches!(s.to_lowercase().as_str(), "" | "true" | "plaintext-only"),
            };
            rv.set(v8::Boolean::new(scope, b).into());
        }
        8 => {
            let ik = istr(scope, b"innerText");
            if let Some(v) = el.get(scope, ik.into()) {
                rv.set(v);
            }
        }
        9 => rv.set(v8::null(scope).into()),
        10 => {
            let Some(cache) = ctx_obj(scope, htctx, 1) else {
                return;
            };
            if let Some(p) = wm_get(scope, cache, el.into()) {
                if !p.is_undefined() {
                    rv.set(p);
                    return;
                }
            }
            if let Some(p) = new_dom_token_list(scope, el, "part", false) {
                wm_set(scope, cache, el.into(), p);
                rv.set(p);
            }
        }
        11 => {
            let Some(sctx) = idx_arr(scope, htctx, 4) else {
                return;
            };
            if let Some(m) = stylemap_for_element(scope, sctx, el) {
                rv.set(m);
            }
        }
        _ => {}
    }
});

// ht setter tags:
// 0=translate, 1=spellcheck, 2=autocorrect, 3=ariaActionsElements,
// 4=focusGroup, 5=nonce, 6=contentEditable, 8=outerText, 9=editContext,
// 10=part, 12=classList, 13=outerHTML
webidl_cb!(pub(super) fn cb_ht_set(scope, args) {
    let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let tag = idx_i32(scope, pair, 0).unwrap_or(-1);
    let Some(htctx) = idx_arr(scope, pair, 1) else {
        return;
    };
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
            let Some(aa_wm) = ctx_obj(scope, htctx, 3) else {
                return;
            };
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
                wm_set(scope, aa_wm, el.into(), s.into());
                remove_attr_s(scope, el, "aria-actions");
                return;
            }
            if v.is_string() {
                fail(
                    scope,
                    "The provided value cannot be converted to a sequence.",
                    Some(pre),
                );
                return;
            }
            let Some(obj) = as_obj(v) else {
                fail(
                    scope,
                    "The provided value cannot be converted to a sequence.",
                    Some(pre),
                );
                return;
            };
            let iter_sym = v8::Symbol::get_iterator(scope);
            let Some(iter_fn) = obj.get(scope, iter_sym.into()).and_then(as_fn) else {
                fail(
                    scope,
                    "The provided value cannot be converted to a sequence.",
                    Some(pre),
                );
                return;
            };
            let Some(iter) = iter_fn.call(scope, obj.into(), &[]).and_then(as_obj) else {
                return;
            };
            let next_k = istr(scope, b"next");
            let done_k = istr(scope, b"done");
            let val_k = istr(scope, b"value");
            let Some(next_fn) = iter.get(scope, next_k.into()).and_then(as_fn) else {
                return;
            };
            let global = scope.get_current_context().global(scope);
            let mut items = Vec::new();
            loop {
                let Some(step) = next_fn.call(scope, iter.into(), &[]).and_then(as_obj) else {
                    return;
                };
                if step
                    .get(scope, done_k.into())
                    .map(|d| d.boolean_value(scope))
                    .unwrap_or(true)
                {
                    break;
                }
                let Some(item) = step.get(scope, val_k.into()) else {
                    return;
                };
                if !is_instance_of_global(scope, global, item, "Element") {
                    fail(
                        scope,
                        "The provided value cannot be converted to a sequence.",
                        Some(pre),
                    );
                    return;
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
            wm_set(scope, aa_wm, el.into(), s.into());
        }
        4 => {
            let Some(s) = v.to_string(scope) else {
                return;
            };
            let rs = s.to_rust_string_lossy(scope);
            set_attr_s(scope, el, "focusgroup", &rs);
        }
        5 => {
            let Some(wm) = ctx_obj(scope, htctx, 0) else {
                return;
            };
            let Some(s) = dom_string(
                scope,
                v,
                "Failed to set the 'nonce' property on 'HTMLElement'",
            ) else {
                return;
            };
            let sv = v8::String::new(scope, &s).unwrap();
            wm_set(scope, wm, el.into(), sv.into());
        }
        6 => {
            let pre = "Failed to set the 'contentEditable' property on 'HTMLElement'";
            let Some(s) = dom_string(scope, v, pre) else {
                return;
            };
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
                return;
            };
            let raw_s = if v.is_undefined() {
                "undefined".to_string()
            } else if v.is_null() {
                String::new()
            } else {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                s.to_rust_string_lossy(scope)
            };
            let global = scope.get_current_context().global(scope);
            let odk = istr(scope, b"ownerDocument");
            let dk = istr(scope, b"document");
            let doc = el
                .get(scope, odk.into())
                .and_then(as_obj)
                .or_else(|| global.get(scope, dk.into()).and_then(as_obj));
            let Some(doc) = doc else {
                return;
            };
            let nsk = istr(scope, b"nextSibling");
            let psk = istr(scope, b"previousSibling");
            let next_sib = el.get(scope, nsk.into()).and_then(as_obj);
            let prev_sib = el.get(scope, psk.into()).and_then(as_obj);
            let Some(frag) =
                super::inner_text_d1i::build_rendered_text_fragment(scope, doc, &raw_s)
            else {
                return;
            };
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
            if let Some(nxt) = next_sib {
                if is_text(scope, nxt) {
                    let node_before = nxt
                        .get(scope, psk.into())
                        .and_then(as_obj)
                        .or_else(|| parent.get(scope, lck.into()).and_then(as_obj));
                    if let Some(nb) = node_before {
                        if !nb.strict_equals(nxt.into()) && is_text(scope, nb) {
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
                }
            }
            if let Some(prv) = prev_sib {
                if is_text(scope, prv) {
                    let node_after = prv.get(scope, nsk.into()).and_then(as_obj);
                    if let Some(na) = node_after {
                        if !na.strict_equals(prv.into()) && is_text(scope, na) {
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
            }
        }
        9 => {}
        10 => {
            let s = if v.is_null_or_undefined() {
                String::new()
            } else {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                s.to_rust_string_lossy(scope)
            };
            set_attr_s(scope, el, "part", &s);
        }
        12 => {
            let sv: Local<v8::Value> = if v.is_null_or_undefined() {
                v8::String::empty(scope).into()
            } else {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                s.into()
            };
            let ck = istr(scope, b"className");
            el.set(scope, ck.into(), sv);
        }
        13 => {
            let pk = istr(scope, b"parentNode");
            let Some(parent) = el.get(scope, pk.into()).and_then(as_obj) else {
                return;
            };
            let ntk = istr(scope, b"nodeType");
            let p_nt = parent
                .get(scope, ntk.into())
                .and_then(|n| n.int32_value(scope))
                .unwrap_or(0);
            if p_nt == 9 {
                super::convert::throw_dom_exception(
                    scope,
                    "Failed to set the 'outerHTML' property on 'Element': This element's parent is of type '#document', which is not an element node.",
                    "NoModificationAllowedError",
                );
                return;
            }
            let sv = if v.is_null() {
                v8::String::empty(scope)
            } else {
                let Some(s) = v.to_string(scope) else {
                    return;
                };
                s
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
                return;
            }
            let pos = istr(scope, b"beforebegin");
            if call_m(scope, el, "insertAdjacentHTML", &[pos.into(), sv.into()]).is_some() {
                let _ = call_m(scope, el, "remove", &[]);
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
webidl_cb!(pub(super) fn cb_ht_call(scope, args, mut rv) {
    let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let tag = idx_i32(scope, pair, 0).unwrap_or(-1);
    let Some(htctx) = idx_arr(scope, pair, 1) else {
        return;
    };
    let el = args.this();
match tag {
        0 => {
            if !require_args(
                scope,
                args.length(),
                2,
                "Failed to execute 'hasAttributeNS' on 'Element'",
            ) {
                return;
            }
            if let Some(res) = call_m(scope, el, "getAttributeNS", &[args.get(0), args.get(1)]) {
                rv.set(v8::Boolean::new(scope, !res.is_null()).into());
            }
        }
        1 => {
            let _ = call_m(scope, el, "scrollIntoView", &[]);
        }
        2 => {
            if !require_args(
                scope,
                args.length(),
                1,
                "Failed to execute 'webkitMatchesSelector' on 'Element'",
            ) {
                return;
            }
            let res = if let Some(nf) = idx_fn(scope, htctx, 5) {
                nf.call(scope, el.into(), &[args.get(0)])
            } else {
                call_m(scope, el, "matches", &[args.get(0)])
            };
            if let Some(r) = res {
                rv.set(r);
            }
        }
        3 => {
            let Some(sctx) = idx_arr(scope, htctx, 4) else {
                return;
            };
            if let Some(m) = stylemap_computed_for(scope, sctx, el) {
                rv.set(m);
            }
        }
        4..=6 => {
            let host = match tag {
                5 => "Document",
                6 => "DocumentFragment",
                _ => "Element",
            };
            let ctx = format!("Failed to execute 'moveBefore' on '{host}'");
            if !require_args(scope, args.length(), 2, &ctx) {
                return;
            }
            let node = args.get(0);
            let ntk = istr(scope, b"nodeType");
            let node_type = as_obj(node)
                .and_then(|o| o.get(scope, ntk.into()))
                .and_then(|t| t.int32_value(scope));
            let Some(nt) = node_type else {
                fail(scope, "parameter 1 is not of type 'Node'.", Some(&ctx));
                return;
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
                    return;
                }
                Some(Local::<v8::Object>::try_from(ref_arg).unwrap())
            };
            let invalid_msg = format!(
                "{ctx}: State-preserving atomic move cannot be performed on nodes participating in an invalid hierarchy."
            );
            // Node must be an Element or CharacterData (1, 3, 4, 7, 8).
            if !matches!(nt, 1 | 3 | 4 | 7 | 8) {
                throw_dom_exception(scope, &invalid_msg, "HierarchyRequestError");
                return;
            }
            let pk = istr(scope, b"parentNode");
            let has_parent = node_obj
                .get(scope, pk.into())
                .is_some_and(|p| p.is_object() && !p.is_null());
            if !has_parent {
                throw_dom_exception(scope, &invalid_msg, "HierarchyRequestError");
                return;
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
                return;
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
                    return;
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
                && !super::domcore_node_tree_d2::check_pre_insert_valid(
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
                return;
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
                    return;
                }
            }
            let _ = super::domcore_node_tree_d2::perform_atomic_move_before(
                scope, global, el, node_obj, ref_obj,
            );
        }
        7 => {
            let msg = istr(scope, b"Permissions check failed");
            let err = v8::Exception::type_error(scope, msg);
            if let Some(p) = rejected_promise(scope, err) {
                rv.set(p);
            }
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
                    if let Some(p) = rejected_promise(scope, err.into()) {
                        rv.set(p);
                    }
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
    let Some(ops) = super::domcore_node_d2::ops_obj(scope, global) else {
        return;
    };
    let this_nid = super::domcore_node_d2::nid_val(scope, el);
    let Some(ref_id) = this_nid.int32_value(scope) else {
        return;
    };
    let parent_nid_i32 = call_m(scope, ops, "op_parent_node", &[this_nid])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if parent_nid_i32 < 0 {
        return;
    }
    let tv = istr(scope, b"html");
    let xhtml_ns = istr(scope, b"http://www.w3.org/1999/xhtml");
    let Some(eid) = call_m(
        scope,
        ops,
        "op_create_element",
        &[tv.into(), xhtml_ns.into()],
    )
    .and_then(|v| v.int32_value(scope))
    .filter(|&id| id >= 0) else {
        return;
    };
    let holder_nid_v: Local<v8::Value> = v8::Integer::new(scope, eid).into();
    let sih = istr(scope, b"set_inner_html");
    if super::blob_form_d1e::call_global(
        scope,
        global,
        "_dom",
        &[sih.into(), holder_nid_v, html_js.into()],
    )
    .is_none()
    {
        return;
    }
    if let Some(child_ids_arr) =
        call_m(scope, ops, "op_child_nodes", &[holder_nid_v]).and_then(as_arr)
    {
        let p_nid_v: Local<v8::Value> = v8::Integer::new(scope, parent_nid_i32).into();
        for i in 0..child_ids_arr.length() {
            if let Some(cid) = child_ids_arr.get_index(scope, i) {
                if !super::domcore_elem_query_d2::insert_adj_node_native(
                    scope,
                    global,
                    p_nid_v,
                    Some(ref_id),
                    cid,
                ) {
                    return;
                }
            }
        }
    }
    let _ = call_m(scope, el, "remove", &[]);
}
