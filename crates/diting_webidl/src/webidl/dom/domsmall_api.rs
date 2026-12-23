//! Native Rust implementation of the small-member DOM/Event/DataTransfer/RTC
//! sweep (Phase C3c-4a, replaces `platform/domsmall.impl.js`).
//!
//! Covers:
//! - `CharacterData.prototype.{previousElementSibling, nextElementSibling}`
//! - `Text.prototype.assignedSlot`, `ProcessingInstruction.prototype.sheet`
//! - `DocumentFragment.prototype.childElementCount`
//! - `SubmitEvent`, `PopStateEvent`, `ClipboardEvent`
//! - `MessageEvent.prototype.{userActivation, initMessageEvent}`
//! - `DataTransfer.prototype.{clearData, getData, setData, types}`
//! - `RTCSessionDescription`

use crate::webidl::core::convert::{dom_string, fail, illegal_invocation as illegal, usv_string};
use crate::webidl::core::v8_helpers::{rv_opt, set_istr};
use crate::webidl::core::v8_util::{prop_bool, prop_obj};
use crate::webidl::core::value_families::{
    build_iface, build_sub_iface, define_method_on, is_instance_of_global, reflect_construct,
    require_args, require_new, seal_iface,
};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot,
};
use crate::webidl::html::htmlelement_api::{get_own_desc, reseat_proto};
use v8::{Local, Name};

const PRIV_SMALL_EV: &[u8] = b"diting#small_ev";
const PRIV_DT_TYPES_CACHE: &[u8] = b"diting#dt_types_cache";
const PRIV_RTC_SDP: &[u8] = b"diting#rtc_sdp";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_dom_mixin_get, cb_small_event_ctor, cb_small_event_get, cb_msg_user_activation,
    cb_msg_init, cb_dt_clear_data, cb_dt_get_data, cb_dt_set_data, cb_dt_types_get, cb_sdp_ctor,
    cb_sdp_acc, cb_sdp_to_json,
);

const SDP_TYPES: &[&str] = &["offer", "answer", "pranswer", "rollback"];

fn is_obj(v: Local<v8::Value>) -> bool {
    v.is_object()
}

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, evx_get, get_proto, idx_obj, istr, priv_get, priv_get_obj,
    priv_get_val_obj, priv_set, priv_set_val, webidl_cb,
};

// ---- DOM mixin getters:
// 0=CD.previousElementSibling, 1=CD.nextElementSibling,
// 2=Text.assignedSlot, 3=PI.sheet, 4=DocumentFragment.childElementCount
webidl_cb!(fn cb_dom_mixin_get(scope, args, mut rv) {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
match tag {
        0 | 1 => {
            if !is_instance_of_global(scope, global, this.into(), "CharacterData") {
                illegal(scope);
                return;
            }
            let step_k = v8::String::new(
                scope,
                if tag == 1 {
                    "nextSibling"
                } else {
                    "previousSibling"
                },
            )
            .unwrap();
            let ntk = istr(scope, b"nodeType");
            let mut cur = this.get(scope, step_k.into());
            while let Some(v) = cur {
                let Some(o) = as_obj(v) else {
                    break;
                };
                if o.get(scope, ntk.into()).and_then(|t| t.int32_value(scope)) == Some(1) {
                    rv.set(o.into());
                    return;
                }
                cur = o.get(scope, step_k.into());
            }
            rv.set_null();
        }
        2 => {
            if !is_instance_of_global(scope, global, this.into(), "Text") {
                illegal(scope);
                return;
            }
            let out = super::domcore_node::nid_i32(scope, this)
                .and_then(|nid| {
                    let slot_nid =
                        crate::dom_direct::with_dom_tree_ref(scope, |d| d.assigned_slot_open(nid))?;
                    if slot_nid < 0 {
                        return None;
                    }
                    let w = super::dom_wrap_sel::wrap_nid_fast(scope, global, slot_nid);
                    (!w.is_null_or_undefined() && w.boolean_value(scope)).then_some(w)
                })
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(out);
        }
        3 => {
            if !is_instance_of_global(scope, global, this.into(), "ProcessingInstruction") {
                illegal(scope);
                return;
            }
            let target = get_prop(scope, this, "target")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if target != "xml-stylesheet" || !prop_bool(scope, this, "isConnected") {
                rv.set_null();
                return;
            }
            let data = get_prop(scope, this, "data")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let Some(attrs) = parse_xml_stylesheet_pseudo_attrs(&data) else {
                rv.set_null();
                return;
            };
            let Some((_, href)) = attrs.iter().find(|(k, _)| k == "href") else {
                rv.set_null();
                return;
            };
            if let Some((_, ty)) = attrs.iter().find(|(k, _)| k == "type") {
                if !ty.is_empty() && !ty.eq_ignore_ascii_case("text/css") {
                    rv.set_null();
                    return;
                }
            }
            if let Some(existing) = prop_obj(scope, this, "_sheetObj") {
                rv.set(existing.into());
                return;
            }
            let css_text = if let Some(rest) = href.strip_prefix("data:") {
                if let Some((meta, body)) = rest.split_once(',') {
                    let meta_low = meta.to_ascii_lowercase();
                    if meta_low.starts_with("text/css") {
                        body.to_string()
                    } else {
                        rv.set_null();
                        return;
                    }
                } else {
                    rv.set_null();
                    return;
                }
            } else {
                String::new()
            };
            let href_v = v8_str(scope, href);
            let css_v = v8_str(scope, &css_text);
            if let Some(sh) = call_global(
                scope,
                global,
                "_sheetFromCssText",
                &[this.into(), href_v.into(), css_v.into()],
            ) {
                set_prop(scope, this, "_sheetObj", sh);
                rv.set(sh);
                return;
            }
            rv.set_null();
        }
        4 => {
            if !is_instance_of_global(scope, global, this.into(), "DocumentFragment") {
                illegal(scope);
                return;
            }
            let fck = istr(scope, b"firstChild");
            let nsk = istr(scope, b"nextSibling");
            let ntk = istr(scope, b"nodeType");
            let mut n = 0u32;
            let mut cur = this.get(scope, fck.into());
            while let Some(v) = cur {
                let Some(o) = as_obj(v) else {
                    break;
                };
                if o.get(scope, ntk.into()).and_then(|t| t.int32_value(scope)) == Some(1) {
                    n += 1;
                }
                cur = o.get(scope, nsk.into());
            }
            rv.set_uint32(n);
        }
        _ => {}
    }
});

// ---- SubmitEvent (0), PopStateEvent (1), ClipboardEvent (2)
webidl_cb!(fn cb_small_event_ctor(scope, args, mut rv) -> Option<()> {
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    let (name, dict) = match kind {
        0 => ("SubmitEvent", "SubmitEventInit"),
        1 => ("PopStateEvent", "PopStateEventInit"),
        2 => ("ClipboardEvent", "ClipboardEventInit"),
        _ => return None,
    };
    let pre = format!("Failed to construct '{name}'");
    if !require_new(scope, &args, &pre) {
        return None;
    }
    if !require_args(scope, args.length(), 1, &pre) {
        return None;
    }
    let type_s = dom_string(scope, args.get(0), &pre)?;
    let init = args.get(1);
    if !init.is_null_or_undefined() && !is_obj(init) {
        fail(
            scope,
            &format!("The provided value is not of type '{dict}'."),
            Some(&pre),
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let type_v: Local<v8::Value> = v8::String::new(scope, &type_s).unwrap().into();
    let ev = if init.is_null_or_undefined() {
        let e = reflect_construct(scope, global, "Event", &[type_v], args.new_target())?;
        e
    } else {
        let e = reflect_construct(scope, global, "Event", &[type_v, init], args.new_target())?;
        e
    };
    let o = as_obj(init);
    let slot = v8::Object::new(scope);
    match kind {
        0 => {
            let sk = istr(scope, b"submitter");
            let raw = o
                .and_then(|d| d.get(scope, sk.into()))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let val: Local<v8::Value> = if raw.is_null_or_undefined() {
                v8::null(scope).into()
            } else {
                let nsk = istr(scope, b"namespaceURI");
                let ok = is_instance_of_global(scope, global, raw, "HTMLElement")
                    && as_obj(raw)
                        .and_then(|el| el.get(scope, nsk.into()))
                        .map(|ns| ns.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml")
                        .unwrap_or(false);
                if !ok {
                    let sub =
                        format!("{pre}: Failed to read the 'submitter' property from '{dict}'");
                    fail(
                        scope,
                        "Failed to convert value to 'HTMLElement'.",
                        Some(&sub),
                    );
                    return None;
                }
                raw
            };
            slot.set(scope, sk.into(), val);
        }
        1 => {
            // Alphabetical dictionary order: hasUAVisualTransition before state
            let hk = istr(scope, b"hasUAVisualTransition");
            let raw_h = o
                .and_then(|d| d.get(scope, hk.into()))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let hv: Local<v8::Value> =
                v8::Boolean::new(scope, !raw_h.is_undefined() && raw_h.boolean_value(scope)).into();
            slot.set(scope, hk.into(), hv);

            let sk = istr(scope, b"state");
            let raw_s = o
                .and_then(|d| d.get(scope, sk.into()))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let sv: Local<v8::Value> = if raw_s.is_undefined() {
                v8::null(scope).into()
            } else {
                raw_s
            };
            slot.set(scope, sk.into(), sv);
        }
        2 => {
            let ck = istr(scope, b"clipboardData");
            let raw = o
                .and_then(|d| d.get(scope, ck.into()))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let val: Local<v8::Value> = if raw.is_null_or_undefined() {
                v8::null(scope).into()
            } else {
                if !is_instance_of_global(scope, global, raw, "DataTransfer") {
                    let sub =
                        format!("{pre}: Failed to read the 'clipboardData' property from '{dict}'");
                    fail(
                        scope,
                        "Failed to convert value to 'DataTransfer'.",
                        Some(&sub),
                    );
                    return None;
                }
                raw
            };
            slot.set(scope, ck.into(), val);
        }
        _ => {}
    }
    priv_set_val(scope, ev, PRIV_SMALL_EV, slot.into());
    rv.set(ev);
});

webidl_cb!(fn cb_small_event_get(scope, args, mut rv) {
    let Some(slot) = priv_get_obj(scope, args.this(), PRIV_SMALL_EV) else {
        illegal(scope);
        return;
    };
    rv_opt(&mut rv, slot.get(scope, args.data()));
});

// ---- MessageEvent: userActivation & initMessageEvent
fn evx_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let got = evx_get(scope, this);
    if got.is_none() {
        illegal(scope);
    }
    got
}

webidl_cb!(fn cb_msg_user_activation(scope, args, mut rv) {
    if evx_slot(scope, args.this().into()).is_none() {
        return;
    }
    rv.set_null();
});

webidl_cb!(fn cb_msg_init(scope, args) -> Option<()> {
    let pre = "Failed to execute 'initMessageEvent' on 'MessageEvent'";
    let this = args.this();
    let s = evx_slot(scope, this.into())?;
    if !require_args(scope, args.length(), 1, pre) {
        return None;
    }
    let type_s = dom_string(scope, args.get(0), pre)?;
    let epk = istr(scope, b"eventPhase");
    if this
        .get(scope, epk.into())
        .and_then(|v| v.int32_value(scope))
        != Some(0)
    {
        return None;
    }
    let iek = istr(scope, b"initEvent");
    if let Some(ief) = this.get(scope, iek.into()).and_then(as_fn) {
        let tv = v8::String::new(scope, &type_s).unwrap();
        let b1 = v8::Boolean::new(scope, args.get(1).boolean_value(scope));
        let b2 = v8::Boolean::new(scope, args.get(2).boolean_value(scope));
        ief
            .call(scope, this.into(), &[tv.into(), b1.into(), b2.into()])?;
    }
    let a3 = args.get(3);
    let dk = istr(scope, b"data");
    let dv: Local<v8::Value> = if a3.is_undefined() {
        v8::null(scope).into()
    } else {
        a3
    };
    s.set(scope, dk.into(), dv);

    let a4 = args.get(4);
    let origin = if a4.is_undefined() {
        String::new()
    } else {

        usv_string(scope, a4, pre)?
    };
    let ok = istr(scope, b"origin");
    let ov = v8::String::new(scope, &origin).unwrap();
    s.set(scope, ok.into(), ov.into());

    let a5 = args.get(5);
    let lid = if a5.is_undefined() {
        String::new()
    } else {

        dom_string(scope, a5, pre)?
    };
    let lk = istr(scope, b"lastEventId");
    let lv = v8::String::new(scope, &lid).unwrap();
    s.set(scope, lk.into(), lv.into());

    let a6 = args.get(6);
    let sk = istr(scope, b"source");
    let sv: Local<v8::Value> = if a6.is_undefined() {
        v8::null(scope).into()
    } else {
        a6
    };
    s.set(scope, sk.into(), sv);

    let a7 = args.get(7);
    let ports: Local<v8::Value> = if a7.is_null_or_undefined() {
        v8::Array::new(scope, 0).into()
    } else {
        let global = scope.get_current_context().global(scope);
        let ak = istr(scope, b"Array");
        let fk = istr(scope, b"from");
        let ac = global.get(scope, ak.into()).and_then(as_obj)?;
        let ff = ac.get(scope, fk.into()).and_then(as_fn)?;
        let p = ff.call(scope, ac.into(), &[a7])?;
        p
    };
    set_istr(scope, s, b"ports", ports);
});

// ---- DataTransfer: clearData, getData, setData, types
fn dt_format(f: &str) -> String {
    let l = f.to_lowercase();
    match l.as_str() {
        "text" => "text/plain".to_string(),
        "url" => "text/uri-list".to_string(),
        _ => l,
    }
}

fn get_dt_items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let k = istr(scope, b"_dtItems");
    let v = this.get(scope, k.into())?;
    let Some(arr) = as_arr(v) else {
        illegal(scope);
        return None;
    };
    Some(arr)
}

webidl_cb!(fn cb_dt_clear_data(scope, args) -> Option<()> {
    let items = get_dt_items(scope, args.this())?;
    if crate::webidl::html::datatransfer_fs::dt_mode(scope, args.this()) != "readwrite" {
        return None;
    }
    let filter = if args.length() == 0 {
        None
    } else {
        let s = dom_string(
            scope,
            args.get(0),
            "Failed to execute 'clearData' on 'DataTransfer'",
        )?;
        Some(dt_format(&s))
    };
    let kk = istr(scope, b"kind");
    let tk = istr(scope, b"type");
    let len = items.length();
    let mut keep = Vec::new();
    for i in 0..len {
        let Some(it) = items.get_index(scope, i) else {
            continue;
        };
        let is_keep = if let Some(o) = as_obj(it) {
            let kind = o
                .get(scope, kk.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let ty = o
                .get(scope, tk.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            kind == "file" || filter.as_deref().is_some_and(|f| ty != f)
        } else {
            false
        };
        if is_keep {
            keep.push(it);
        }
    }
    let lk = istr(scope, b"length");
    let zv: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    items.set(scope, lk.into(), zv);
    for (i, it) in keep.into_iter().enumerate() {
        items.set_index(scope, i as u32, it);
    }
});

crate::webidl::core::v8_util::webidl_cb!(fn cb_dt_get_data(scope, args, mut rv) {
    let pre = "Failed to execute 'getData' on 'DataTransfer'";
    let Some(items) = get_dt_items(scope, args.this()) else {
        return;
    };
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(raw) = dom_string(scope, args.get(0), pre) else {
        return;
    };
    let mode = crate::webidl::html::datatransfer_fs::dt_mode(scope, args.this());
    if mode == "disabled" || mode == "protected" {
        rv.set(v8::String::empty(scope).into());
        return;
    }
    let fmt = dt_format(&raw);
    let kk = istr(scope, b"kind");
    let tk = istr(scope, b"type");
    let dk = istr(scope, b"data");
    let mut found = None;
    for i in 0..items.length() {
        if let Some(o) = idx_obj(scope, items, i) {
            let kind = o
                .get(scope, kk.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let ty = o
                .get(scope, tk.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if kind == "string" && ty == fmt {
                found = o.get(scope, dk.into());
                break;
            }
        }
    }
    let Some(data_v) = found else {
        rv.set(v8::String::empty(scope).into());
        return;
    };
    if raw.to_lowercase() == "url" {
        let text = data_v.to_rust_string_lossy(scope);
        for line in text.split('\n').map(|l| l.trim_end_matches('\r')) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let out = match url::Url::parse(line) {
                Ok(u) => u.to_string(),
                Err(_) => String::new(),
            };
            rv.set(crate::webidl::fetch::blob_form::v8_str(scope, &out).into());
            return;
        }
        rv.set(v8::String::empty(scope).into());
        return;
    }
    rv.set(data_v);
});

webidl_cb!(fn cb_dt_set_data(scope, args) -> Option<()> {
    let pre = "Failed to execute 'setData' on 'DataTransfer'";
    let items = get_dt_items(scope, args.this())?;
    if !require_args(scope, args.length(), 2, pre) {
        return None;
    }
    let fmt_raw = dom_string(scope, args.get(0), pre)?;
    let data_s = dom_string(scope, args.get(1), pre)?;
    if crate::webidl::html::datatransfer_fs::dt_mode(scope, args.this()) != "readwrite" {
        return None;
    }
    let fmt = dt_format(&fmt_raw);
    let kk = istr(scope, b"kind");
    let tk = istr(scope, b"type");
    let dk = istr(scope, b"data");
    let mut keep = Vec::new();
    for i in 0..items.length() {
        let Some(it) = items.get_index(scope, i) else {
            continue;
        };
        let is_same = as_obj(it)
            .map(|o| {
                let kind = o
                    .get(scope, kk.into())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let ty = o
                    .get(scope, tk.into())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                kind == "string" && ty == fmt
            })
            .unwrap_or(false);
        if !is_same {
            keep.push(it);
        }
    }
    let entry = v8::Object::new(scope);
    let sv = istr(scope, b"string");
    let fv = v8::String::new(scope, &fmt).unwrap();
    let dv = v8::String::new(scope, &data_s).unwrap();
    entry.set(scope, kk.into(), sv.into());
    entry.set(scope, tk.into(), fv.into());
    entry.set(scope, dk.into(), dv.into());
    keep.push(entry.into());

    let lk = istr(scope, b"length");
    let zv: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    items.set(scope, lk.into(), zv);
    for (i, it) in keep.into_iter().enumerate() {
        items.set_index(scope, i as u32, it);
    }
});

webidl_cb!(fn cb_dt_types_get(scope, args, mut rv) -> Option<()> {
    let legacy_get = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    let this = args.this();
    let fresh_v = legacy_get.call(scope, this.into(), &[])?;
    let Some(fresh) = as_arr(fresh_v) else {
        rv.set(fresh_v);
        return None;
    };
    if let Some(prev) = priv_get(scope, this, PRIV_DT_TYPES_CACHE).and_then(as_arr) {
        if prev.length() == fresh.length() {
            let mut same = true;
            for i in 0..fresh.length() {
                let a = prev.get_index(scope, i);
                let b = fresh.get_index(scope, i);
                if !matches!((a, b), (Some(x), Some(y)) if x.strict_equals(y)) {
                    same = false;
                    break;
                }
            }
            if same {
                rv.set(prev.into());
                return None;
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let ok = istr(scope, b"Object");
    let fk = istr(scope, b"freeze");
    let frozen = global
        .get(scope, ok.into())
        .and_then(as_obj)
        .and_then(|oc| {
            oc.get(scope, fk.into())
                .and_then(as_fn)
                .and_then(|ff| ff.call(scope, oc.into(), &[fresh.into()]))
        })
        .unwrap_or_else(|| fresh.into());
    priv_set(scope, this, PRIV_DT_TYPES_CACHE, frozen);
    rv.set(frozen);
});

// ---- RTCSessionDescription
webidl_cb!(fn cb_sdp_ctor(scope, args, mut rv) -> Option<()> {
    let pre = "Failed to construct 'RTCSessionDescription'";
    if !require_new(scope, &args, pre) {
        return None;
    }
    let raw_init = args.get(0);
    let init = if raw_init.is_null() {
        v8::undefined(scope).into()
    } else {
        raw_init
    };
    if !init.is_undefined() && !is_obj(init) {
        fail(
            scope,
            "The provided value is not of type 'RTCSessionDescriptionInit'.",
            Some(pre),
        );
        return None;
    }
    let o = as_obj(init);
    let sk = istr(scope, b"sdp");
    let sdp = match o.and_then(|d| d.get(scope, sk.into())) {
        Some(v) if !v.is_undefined() => {
            let sub = format!(
                "{pre}: Failed to read the 'sdp' property from 'RTCSessionDescriptionInit'"
            );

            dom_string(scope, v, &sub)?
        }
        _ => String::new(),
    };
    let tk = istr(scope, b"type");
    let ty: Option<String> = match o.and_then(|d| d.get(scope, tk.into())) {
        Some(v) if !v.is_undefined() => {
            let sub = format!(
                "{pre}: Failed to read the 'type' property from 'RTCSessionDescriptionInit'"
            );
            let t = dom_string(scope, v, &sub)?;
            if !SDP_TYPES.contains(&t.as_str()) {
                fail(
                    scope,
                    &format!(
                        "The provided value '{t}' is not a valid enum value of type RTCSdpType."
                    ),
                    Some(&sub),
                );
                return None;
            }
            Some(t)
        }
        _ => None,
    };
    let global = scope.get_current_context().global(scope);
    let self_v = reflect_construct(scope, global, "Object", &[], args.new_target())?;
    let slot = v8::Object::new(scope);
    let tv: Local<v8::Value> = match ty {
        Some(t) => v8::String::new(scope, &t).unwrap().into(),
        None => v8::null(scope).into(),
    };
    let sv = v8::String::new(scope, &sdp).unwrap();
    slot.set(scope, tk.into(), tv);
    slot.set(scope, sk.into(), sv.into());
    priv_set_val(scope, self_v, PRIV_RTC_SDP, slot.into());
    rv.set(self_v);
});

// op: 0=get type, 1=set type, 2=get sdp, 3=set sdp
webidl_cb!(fn cb_sdp_acc(scope, args, mut rv) {
    let op = args.data().int32_value(scope).unwrap_or(-1);
    fn get_slot<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        this_v: Local<v8::Value>,
    ) -> Option<Local<'s, v8::Object>> {
        let s = priv_get_val_obj(sc, this_v, PRIV_RTC_SDP);
        if s.is_none() {
            illegal(sc);
        }
        s
    }
    let this_v: Local<v8::Value> = args.this().into();
    match op {
        0 => {
            if let Some(s) = get_slot(scope, this_v) {
                let k = istr(scope, b"type");
                rv_opt(&mut rv, s.get(scope, k.into()));
            }
        }
        1 => {
            let Some(t) = dom_string(
                scope,
                args.get(0),
                "Failed to set the 'type' property on 'RTCSessionDescription'",
            ) else {
                return;
            };
            let Some(s) = get_slot(scope, this_v) else {
                return;
            };
            if SDP_TYPES.contains(&t.as_str()) {
                let k = istr(scope, b"type");
                let tv = v8::String::new(scope, &t).unwrap();
                s.set(scope, k.into(), tv.into());
            }
        }
        2 => {
            if let Some(s) = get_slot(scope, this_v) {
                let k = istr(scope, b"sdp");
                rv_opt(&mut rv, s.get(scope, k.into()));
            }
        }
        3 => {
            let Some(s) = get_slot(scope, this_v) else {
                return;
            };
            let Some(v) = dom_string(
                scope,
                args.get(0),
                "Failed to set the 'sdp' property on 'RTCSessionDescription'",
            ) else {
                return;
            };
            let k = istr(scope, b"sdp");
            let sv = v8::String::new(scope, &v).unwrap();
            s.set(scope, k.into(), sv.into());
        }
        _ => {}
    }
});

webidl_cb!(fn cb_sdp_to_json(scope, args, mut rv) {
    let Some(s) = priv_get_obj(scope, args.this(), PRIV_RTC_SDP) else {
        illegal(scope);
        return;
    };
    let out = v8::Object::new(scope);
    for k in ["type", "sdp"] {
        let ks = v8::String::new(scope, k).unwrap();
        if let Some(v) = s.get(scope, ks.into()) {
            out.set(scope, ks.into(), v);
        }
    }
    rv.set(out.into());
});

/// Install the small-member DOM/Event/DataTransfer/RTC sweep (must run AFTER
/// `install_htmlelement_api` so `DocumentFragment.prototype.moveBefore` exists).
pub fn install_domsmall_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };

    // ---- CharacterData / Text / ProcessingInstruction / DocumentFragment
    if let Some(cd) = get_proto(scope, global, "CharacterData") {
        for (name, tag) in [("previousElementSibling", 0), ("nextElementSibling", 1)] {
            let d: Local<v8::Value> = v8::Integer::new(scope, tag).into();
            let g = make_native_fn(scope, cb_dom_mixin_get, &format!("get {name}"), 0, Some(d));
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, &h, cd, k, g, None, true, true);
        }
        reseat_proto(
            scope,
            &h,
            cd,
            &[
                "data",
                "length",
                "previousElementSibling",
                "nextElementSibling",
                "after",
                "appendData",
                "before",
                "deleteData",
                "insertData",
                "remove",
                "replaceData",
                "replaceWith",
                "substringData",
                "constructor",
            ],
        );
    }
    if let Some(tp) = get_proto(scope, global, "Text") {
        let d: Local<v8::Value> = v8::Integer::new(scope, 2).into();
        let g = make_native_fn(scope, cb_dom_mixin_get, "get assignedSlot", 0, Some(d));
        let k: Local<Name> = istr(scope, b"assignedSlot").into();
        define_accessor(scope, &h, tp, k, g, None, true, true);
        reseat_proto(
            scope,
            &h,
            tp,
            &["wholeText", "assignedSlot", "splitText", "constructor"],
        );
    }
    if let Some(pp) = get_proto(scope, global, "ProcessingInstruction") {
        let d: Local<v8::Value> = v8::Integer::new(scope, 3).into();
        let g = make_native_fn(scope, cb_dom_mixin_get, "get sheet", 0, Some(d));
        let k: Local<Name> = istr(scope, b"sheet").into();
        define_accessor(scope, &h, pp, k, g, None, true, true);
        reseat_proto(scope, &h, pp, &["target", "sheet", "constructor"]);
    }
    if let Some(fp) = get_proto(scope, global, "DocumentFragment") {
        let d: Local<v8::Value> = v8::Integer::new(scope, 4).into();
        let g = make_native_fn(scope, cb_dom_mixin_get, "get childElementCount", 0, Some(d));
        let k: Local<Name> = istr(scope, b"childElementCount").into();
        define_accessor(scope, &h, fp, k, g, None, true, true);
        reseat_proto(
            scope,
            &h,
            fp,
            &[
                "children",
                "firstElementChild",
                "lastElementChild",
                "childElementCount",
                "append",
                "getElementById",
                "moveBefore",
                "prepend",
                "querySelector",
                "querySelectorAll",
                "replaceChildren",
                "constructor",
            ],
        );
    }

    // ---- SubmitEvent, PopStateEvent, ClipboardEvent
    let defs: &[(&str, i32, &[&str])] = &[
        ("SubmitEvent", 0, &["submitter"]),
        ("PopStateEvent", 1, &["state", "hasUAVisualTransition"]),
        ("ClipboardEvent", 2, &["clipboardData"]),
    ];
    for &(name, kind, getters) in defs {
        let kv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
        if let Some((ctor, proto)) = build_sub_iface(
            scope,
            global,
            name,
            1,
            "Event",
            cb_small_event_ctor,
            Some(kv),
        ) {
            for &gn in getters {
                let gns = v8::String::new(scope, gn).unwrap();
                let g = make_native_fn(
                    scope,
                    cb_small_event_get,
                    &format!("get {gn}"),
                    0,
                    Some(gns.into()),
                );
                let k: Local<Name> = gns.into();
                define_accessor(scope, &h, proto, k, g, None, true, true);
            }
            seal_iface(scope, ctor, proto);
        }
    }

    // ---- MessageEvent
    if let Some(me) = get_proto(scope, global, "MessageEvent") {
        let g = make_native_fn(scope, cb_msg_user_activation, "get userActivation", 0, None);
        let k: Local<Name> = istr(scope, b"userActivation").into();
        define_accessor(scope, &h, me, k, g, None, true, true);
        define_method_on(scope, me, "initMessageEvent", 1, cb_msg_init, None);
        reseat_proto(
            scope,
            &h,
            me,
            &[
                "data",
                "origin",
                "lastEventId",
                "source",
                "ports",
                "userActivation",
                "initMessageEvent",
                "constructor",
            ],
        );
    }

    // ---- DataTransfer
    if let Some(dt) = get_proto(scope, global, "DataTransfer") {
        define_method_on(scope, dt, "clearData", 0, cb_dt_clear_data, None);
        define_method_on(scope, dt, "getData", 1, cb_dt_get_data, None);
        define_method_on(scope, dt, "setData", 2, cb_dt_set_data, None);
        let gk = istr(scope, b"get");
        if let Some(d) = get_own_desc(scope, &h, dt, "types") {
            if let Some(legacy_g) = d.get(scope, gk.into()).and_then(as_fn) {
                let tslot = alloc_patch_slot(scope, global, legacy_g.into());
                let g = make_native_fn(scope, cb_dt_types_get, "get types", 0, Some(tslot));
                let k: Local<Name> = istr(scope, b"types").into();
                define_accessor(scope, &h, dt, k, g, None, true, true);
            }
        }
        reseat_proto(
            scope,
            &h,
            dt,
            &[
                "dropEffect",
                "effectAllowed",
                "items",
                "types",
                "files",
                "clearData",
                "getData",
                "setData",
                "setDragImage",
                "constructor",
            ],
        );
    }

    // ---- RTCSessionDescription
    if let Some((ctor, proto)) =
        build_iface(scope, global, "RTCSessionDescription", 0, cb_sdp_ctor, None)
    {
        for (name, gop, sop) in [("type", 0, 1), ("sdp", 2, 3)] {
            let gop_v: Local<v8::Value> = v8::Integer::new(scope, gop).into();
            let sop_v: Local<v8::Value> = v8::Integer::new(scope, sop).into();
            let g = make_native_fn(scope, cb_sdp_acc, &format!("get {name}"), 0, Some(gop_v));
            let s = make_native_fn(scope, cb_sdp_acc, &format!("set {name}"), 1, Some(sop_v));
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, &h, proto, k, g, s, true, true);
        }
        define_method_on(scope, proto, "toJSON", 0, cb_sdp_to_json, None);
        seal_iface(scope, ctor, proto);
    }
}

/// Single-pass XML predefined entity unescape so `&amp;lt;` decodes to `&lt;`
/// instead of double-unescaping to `<`.
fn decode_xml_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp..];
        if let Some(tail) = after.strip_prefix("&amp;") {
            out.push('&');
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("&lt;") {
            out.push('<');
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("&gt;") {
            out.push('>');
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("&quot;") {
            out.push('"');
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("&apos;") {
            out.push('\'');
            rest = tail;
        } else {
            out.push('&');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    out
}

/// W3C `xml-stylesheet` §4 strict `PseudoAtts` parser:
/// `S? (Name S? '=' S? ('"' [^"<&]* '"' | "'" [^'<&]* "'") S?)*`
/// (with single-pass XML entity decoding inside values). Any trailing junk or
/// malformed token returns `None` so the PI has `sheet === null`.
pub fn parse_xml_stylesheet_pseudo_attrs(raw: &str) -> Option<Vec<(String, String)>> {
    let b = raw.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    let skip_ws = |idx: &mut usize| {
        while *idx < b.len() && matches!(b[*idx], b' ' | b'\t' | b'\r' | b'\n') {
            *idx += 1;
        }
    };
    let is_name_start = |c: u8| c.is_ascii_alphabetic() || c == b'_' || c == b':';
    let is_name_char = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':');
    skip_ws(&mut i);
    while i < b.len() {
        if !is_name_start(b[i]) {
            return None;
        }
        let n_start = i;
        i += 1;
        while i < b.len() && is_name_char(b[i]) {
            i += 1;
        }
        let name = raw[n_start..i].to_string();
        skip_ws(&mut i);
        if i >= b.len() || b[i] != b'=' {
            return None;
        }
        i += 1;
        skip_ws(&mut i);
        if i >= b.len() || (b[i] != b'"' && b[i] != b'\'') {
            return None;
        }
        let q = b[i];
        i += 1;
        let v_start = i;
        while i < b.len() && b[i] != q {
            if b[i] == b'<' {
                return None;
            }
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        let val = decode_xml_entities(&raw[v_start..i]);
        i += 1;
        out.push((name, val));
        let ws_start = i;
        skip_ws(&mut i);
        if i < b.len() && i == ws_start {
            return None;
        }
    }
    Some(out)
}
