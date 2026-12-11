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

use super::convert::{dom_string, fail, illegal_invocation as illegal, usv_string};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::htmlelement_api::{get_own_desc, reseat_proto};
use super::value_families::{
    build_iface, build_sub_iface, define_method_on, is_instance_of_global, reflect_construct,
    require_args, require_new, seal_iface,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

pub(crate) fn domsmall_external_refs() -> [RawCb; 12] {
    [
        cb_dom_mixin_get,
        cb_small_event_ctor,
        cb_small_event_get,
        cb_msg_user_activation,
        cb_msg_init,
        cb_dt_clear_data,
        cb_dt_get_data,
        cb_dt_set_data,
        cb_dt_types_get,
        cb_sdp_ctor,
        cb_sdp_acc,
        cb_sdp_to_json,
    ]
}

const SDP_TYPES: &[&str] = &["offer", "answer", "pranswer", "rollback"];

fn is_obj(v: Local<v8::Value>) -> bool {
    v.is_object()
}

fn new_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, "WeakMap").unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    ctor.new_instance(scope, &[])
}

fn get_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, name).unwrap();
    let ctor = Local::<v8::Object>::try_from(global.get(scope, k.into())?).ok()?;
    let pk = v8::String::new(scope, "prototype").unwrap();
    Local::<v8::Object>::try_from(ctor.get(scope, pk.into())?).ok()
}

// ---- DOM mixin getters:
// 0=CD.previousElementSibling, 1=CD.nextElementSibling,
// 2=Text.assignedSlot, 3=PI.sheet, 4=DocumentFragment.childElementCount
unsafe extern "C" fn cb_dom_mixin_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let mut rv = ReturnValue::from_function_callback_info(info);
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
            let ntk = v8::String::new(scope, "nodeType").unwrap();
            let mut cur = this.get(scope, step_k.into());
            while let Some(v) = cur {
                let Ok(o) = Local::<v8::Object>::try_from(v) else {
                    break;
                };
                if o.get(scope, ntk.into()).and_then(|t| t.int32_value(scope)) == Some(1) {
                    rv.set(o.into());
                    return;
                }
                cur = o.get(scope, step_k.into());
            }
            rv.set(v8::null(scope).into());
        }
        2 => {
            if !is_instance_of_global(scope, global, this.into(), "Text") {
                illegal(scope);
                return;
            }
            let out = super::domcore_node_d2::nid_i32(scope, this)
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
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(out);
        }
        3 => {
            if !is_instance_of_global(scope, global, this.into(), "ProcessingInstruction") {
                illegal(scope);
                return;
            }
            rv.set(v8::null(scope).into());
        }
        4 => {
            if !is_instance_of_global(scope, global, this.into(), "DocumentFragment") {
                illegal(scope);
                return;
            }
            let fck = v8::String::new(scope, "firstChild").unwrap();
            let nsk = v8::String::new(scope, "nextSibling").unwrap();
            let ntk = v8::String::new(scope, "nodeType").unwrap();
            let mut n = 0u32;
            let mut cur = this.get(scope, fck.into());
            while let Some(v) = cur {
                let Ok(o) = Local::<v8::Object>::try_from(v) else {
                    break;
                };
                if o.get(scope, ntk.into()).and_then(|t| t.int32_value(scope)) == Some(1) {
                    n += 1;
                }
                cur = o.get(scope, nsk.into());
            }
            rv.set(v8::Integer::new_from_unsigned(scope, n).into());
        }
        _ => {}
    }
}

// ---- SubmitEvent (0), PopStateEvent (1), ClipboardEvent (2)
unsafe extern "C" fn cb_small_event_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let kind = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(ev_wm) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let (name, dict) = match kind {
        0 => ("SubmitEvent", "SubmitEventInit"),
        1 => ("PopStateEvent", "PopStateEventInit"),
        2 => ("ClipboardEvent", "ClipboardEventInit"),
        _ => return,
    };
    let pre = format!("Failed to construct '{name}'");
    if !require_new(scope, &args, &pre) {
        return;
    }
    if !require_args(scope, args.length(), 1, &pre) {
        return;
    }
    let Some(type_s) = dom_string(scope, args.get(0), &pre) else {
        return;
    };
    let init = args.get(1);
    if !init.is_null_or_undefined() && !is_obj(init) {
        fail(
            scope,
            &format!("The provided value is not of type '{dict}'."),
            Some(&pre),
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let type_v: Local<v8::Value> = v8::String::new(scope, &type_s).unwrap().into();
    let ev = if init.is_null_or_undefined() {
        let Some(e) = reflect_construct(scope, global, "Event", &[type_v], args.new_target())
        else {
            return;
        };
        e
    } else {
        let Some(e) = reflect_construct(scope, global, "Event", &[type_v, init], args.new_target())
        else {
            return;
        };
        e
    };
    let o = Local::<v8::Object>::try_from(init).ok();
    let slot = v8::Object::new(scope);
    match kind {
        0 => {
            let sk = v8::String::new(scope, "submitter").unwrap();
            let raw = o
                .and_then(|d| d.get(scope, sk.into()))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let val: Local<v8::Value> = if raw.is_null_or_undefined() {
                v8::null(scope).into()
            } else {
                let nsk = v8::String::new(scope, "namespaceURI").unwrap();
                let ok = is_instance_of_global(scope, global, raw, "HTMLElement")
                    && Local::<v8::Object>::try_from(raw)
                        .ok()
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
                    return;
                }
                raw
            };
            slot.set(scope, sk.into(), val);
        }
        1 => {
            // Alphabetical dictionary order: hasUAVisualTransition before state
            let hk = v8::String::new(scope, "hasUAVisualTransition").unwrap();
            let raw_h = o
                .and_then(|d| d.get(scope, hk.into()))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let hv: Local<v8::Value> =
                v8::Boolean::new(scope, !raw_h.is_undefined() && raw_h.boolean_value(scope)).into();
            slot.set(scope, hk.into(), hv);

            let sk = v8::String::new(scope, "state").unwrap();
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
            let ck = v8::String::new(scope, "clipboardData").unwrap();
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
                    return;
                }
                raw
            };
            slot.set(scope, ck.into(), val);
        }
        _ => {}
    }
    wm_set(scope, ev_wm, ev, slot.into());
    ReturnValue::from_function_callback_info(info).set(ev);
}

unsafe extern "C" fn cb_small_event_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(prop) = pair.get_index(scope, 0) else {
        return;
    };
    let Some(ev_wm) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot) = wm_get(scope, ev_wm, args.this().into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    if let Some(v) = slot.get(scope, prop) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

// ---- MessageEvent: userActivation & initMessageEvent
fn evx_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let ek = v8::String::new(scope, "_evx").unwrap();
    let gk = v8::String::new(scope, "_evxGuard").unwrap();
    let evx = Local::<v8::Object>::try_from(global.get(scope, ek.into())?).ok()?;
    let guard = Local::<v8::Function>::try_from(global.get(scope, gk.into())?).ok()?;
    let raw = wm_get(scope, evx, this).unwrap_or_else(|| v8::undefined(scope).into());
    let checked = guard.call(scope, global.into(), &[raw])?;
    Local::<v8::Object>::try_from(checked).ok()
}

unsafe extern "C" fn cb_msg_user_activation(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if evx_slot(scope, args.this().into()).is_none() {
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

unsafe extern "C" fn cb_msg_init(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = "Failed to execute 'initMessageEvent' on 'MessageEvent'";
    let this = args.this();
    let Some(s) = evx_slot(scope, this.into()) else {
        return;
    };
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(type_s) = dom_string(scope, args.get(0), pre) else {
        return;
    };
    let epk = v8::String::new(scope, "eventPhase").unwrap();
    if this
        .get(scope, epk.into())
        .and_then(|v| v.int32_value(scope))
        != Some(0)
    {
        return;
    }
    let iek = v8::String::new(scope, "initEvent").unwrap();
    if let Some(ief) = this
        .get(scope, iek.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let tv = v8::String::new(scope, &type_s).unwrap();
        let b1 = v8::Boolean::new(scope, args.get(1).boolean_value(scope));
        let b2 = v8::Boolean::new(scope, args.get(2).boolean_value(scope));
        if ief
            .call(scope, this.into(), &[tv.into(), b1.into(), b2.into()])
            .is_none()
        {
            return;
        }
    }
    let a3 = args.get(3);
    let dk = v8::String::new(scope, "data").unwrap();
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
        let Some(o) = usv_string(scope, a4, pre) else {
            return;
        };
        o
    };
    let ok = v8::String::new(scope, "origin").unwrap();
    let ov = v8::String::new(scope, &origin).unwrap();
    s.set(scope, ok.into(), ov.into());

    let a5 = args.get(5);
    let lid = if a5.is_undefined() {
        String::new()
    } else {
        let Some(l) = dom_string(scope, a5, pre) else {
            return;
        };
        l
    };
    let lk = v8::String::new(scope, "lastEventId").unwrap();
    let lv = v8::String::new(scope, &lid).unwrap();
    s.set(scope, lk.into(), lv.into());

    let a6 = args.get(6);
    let sk = v8::String::new(scope, "source").unwrap();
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
        let ak = v8::String::new(scope, "Array").unwrap();
        let fk = v8::String::new(scope, "from").unwrap();
        let Some(ac) = global
            .get(scope, ak.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let Some(ff) = ac
            .get(scope, fk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            return;
        };
        let Some(p) = ff.call(scope, ac.into(), &[a7]) else {
            return;
        };
        p
    };
    let pk = v8::String::new(scope, "ports").unwrap();
    s.set(scope, pk.into(), ports);
}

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
    let k = v8::String::new(scope, "_dtItems").unwrap();
    let v = this.get(scope, k.into())?;
    let Ok(arr) = Local::<v8::Array>::try_from(v) else {
        illegal(scope);
        return None;
    };
    Some(arr)
}

unsafe extern "C" fn cb_dt_clear_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(items) = get_dt_items(scope, args.this()) else {
        return;
    };
    if super::datatransfer_fs::dt_mode(scope, args.this()) != "readwrite" {
        return;
    }
    let filter = if args.length() == 0 {
        None
    } else {
        let Some(s) = dom_string(
            scope,
            args.get(0),
            "Failed to execute 'clearData' on 'DataTransfer'",
        ) else {
            return;
        };
        Some(dt_format(&s))
    };
    let kk = v8::String::new(scope, "kind").unwrap();
    let tk = v8::String::new(scope, "type").unwrap();
    let len = items.length();
    let mut keep = Vec::new();
    for i in 0..len {
        let Some(it) = items.get_index(scope, i) else {
            continue;
        };
        let is_keep = if let Ok(o) = Local::<v8::Object>::try_from(it) {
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
    let lk = v8::String::new(scope, "length").unwrap();
    let zv: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    items.set(scope, lk.into(), zv);
    for (i, it) in keep.into_iter().enumerate() {
        items.set_index(scope, i as u32, it);
    }
}

unsafe extern "C" fn cb_dt_get_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
    let mode = super::datatransfer_fs::dt_mode(scope, args.this());
    if mode == "disabled" || mode == "protected" {
        let mut rv = ReturnValue::from_function_callback_info(info);
        rv.set(v8::String::empty(scope).into());
        return;
    }
    let fmt = dt_format(&raw);
    let kk = v8::String::new(scope, "kind").unwrap();
    let tk = v8::String::new(scope, "type").unwrap();
    let dk = v8::String::new(scope, "data").unwrap();
    let mut found = None;
    for i in 0..items.length() {
        if let Some(o) = items
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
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
    let mut rv = ReturnValue::from_function_callback_info(info);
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
            rv.set(v8::String::new(scope, &out).unwrap().into());
            return;
        }
        rv.set(v8::String::empty(scope).into());
        return;
    }
    rv.set(data_v);
}

unsafe extern "C" fn cb_dt_set_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = "Failed to execute 'setData' on 'DataTransfer'";
    let Some(items) = get_dt_items(scope, args.this()) else {
        return;
    };
    if !require_args(scope, args.length(), 2, pre) {
        return;
    }
    let Some(fmt_raw) = dom_string(scope, args.get(0), pre) else {
        return;
    };
    let Some(data_s) = dom_string(scope, args.get(1), pre) else {
        return;
    };
    if super::datatransfer_fs::dt_mode(scope, args.this()) != "readwrite" {
        return;
    }
    let fmt = dt_format(&fmt_raw);
    let kk = v8::String::new(scope, "kind").unwrap();
    let tk = v8::String::new(scope, "type").unwrap();
    let dk = v8::String::new(scope, "data").unwrap();
    let mut keep = Vec::new();
    for i in 0..items.length() {
        let Some(it) = items.get_index(scope, i) else {
            continue;
        };
        let is_same = Local::<v8::Object>::try_from(it)
            .ok()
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
    let sv = v8::String::new(scope, "string").unwrap();
    let fv = v8::String::new(scope, &fmt).unwrap();
    let dv = v8::String::new(scope, &data_s).unwrap();
    entry.set(scope, kk.into(), sv.into());
    entry.set(scope, tk.into(), fv.into());
    entry.set(scope, dk.into(), dv.into());
    keep.push(entry.into());

    let lk = v8::String::new(scope, "length").unwrap();
    let zv: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    items.set(scope, lk.into(), zv);
    for (i, it) in keep.into_iter().enumerate() {
        items.set_index(scope, i as u32, it);
    }
}

unsafe extern "C" fn cb_dt_types_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(legacy_get) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(cache) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let Some(fresh_v) = legacy_get.call(scope, this.into(), &[]) else {
        return;
    };
    let Ok(fresh) = Local::<v8::Array>::try_from(fresh_v) else {
        ReturnValue::from_function_callback_info(info).set(fresh_v);
        return;
    };
    if let Some(prev) =
        wm_get(scope, cache, this.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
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
                ReturnValue::from_function_callback_info(info).set(prev.into());
                return;
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "Object").unwrap();
    let fk = v8::String::new(scope, "freeze").unwrap();
    let frozen = global
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|oc| {
            oc.get(scope, fk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|ff| ff.call(scope, oc.into(), &[fresh.into()]))
        })
        .unwrap_or_else(|| fresh.into());
    wm_set(scope, cache, this.into(), frozen);
    ReturnValue::from_function_callback_info(info).set(frozen);
}

// ---- RTCSessionDescription
unsafe extern "C" fn cb_sdp_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = "Failed to construct 'RTCSessionDescription'";
    if !require_new(scope, &args, pre) {
        return;
    }
    let Some(sd_wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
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
        return;
    }
    let o = Local::<v8::Object>::try_from(init).ok();
    let sk = v8::String::new(scope, "sdp").unwrap();
    let sdp = match o.and_then(|d| d.get(scope, sk.into())) {
        Some(v) if !v.is_undefined() => {
            let sub = format!(
                "{pre}: Failed to read the 'sdp' property from 'RTCSessionDescriptionInit'"
            );
            let Some(s) = dom_string(scope, v, &sub) else {
                return;
            };
            s
        }
        _ => String::new(),
    };
    let tk = v8::String::new(scope, "type").unwrap();
    let ty: Option<String> = match o.and_then(|d| d.get(scope, tk.into())) {
        Some(v) if !v.is_undefined() => {
            let sub = format!(
                "{pre}: Failed to read the 'type' property from 'RTCSessionDescriptionInit'"
            );
            let Some(t) = dom_string(scope, v, &sub) else {
                return;
            };
            if !SDP_TYPES.contains(&t.as_str()) {
                fail(
                    scope,
                    &format!(
                        "The provided value '{t}' is not a valid enum value of type RTCSdpType."
                    ),
                    Some(&sub),
                );
                return;
            }
            Some(t)
        }
        _ => None,
    };
    let global = scope.get_current_context().global(scope);
    let Some(self_v) = reflect_construct(scope, global, "Object", &[], args.new_target()) else {
        return;
    };
    let slot = v8::Object::new(scope);
    let tv: Local<v8::Value> = match ty {
        Some(t) => v8::String::new(scope, &t).unwrap().into(),
        None => v8::null(scope).into(),
    };
    let sv = v8::String::new(scope, &sdp).unwrap();
    slot.set(scope, tk.into(), tv);
    slot.set(scope, sk.into(), sv.into());
    wm_set(scope, sd_wm, self_v, slot.into());
    ReturnValue::from_function_callback_info(info).set(self_v);
}

// op: 0=get type, 1=set type, 2=get sdp, 3=set sdp
unsafe extern "C" fn cb_sdp_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let op = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(sd_wm) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    fn get_slot<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        sd_wm: Local<v8::Object>,
        this_v: Local<v8::Value>,
    ) -> Option<Local<'s, v8::Object>> {
        if !this_v.is_object() {
            illegal(sc);
            return None;
        }
        let s = wm_get(sc, sd_wm, this_v).and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if s.is_none() {
            illegal(sc);
        }
        s
    }
    let this_v: Local<v8::Value> = args.this().into();
    let mut rv = ReturnValue::from_function_callback_info(info);
    match op {
        0 => {
            if let Some(s) = get_slot(scope, sd_wm, this_v) {
                let k = v8::String::new(scope, "type").unwrap();
                if let Some(v) = s.get(scope, k.into()) {
                    rv.set(v);
                }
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
            let Some(s) = get_slot(scope, sd_wm, this_v) else {
                return;
            };
            if SDP_TYPES.contains(&t.as_str()) {
                let k = v8::String::new(scope, "type").unwrap();
                let tv = v8::String::new(scope, &t).unwrap();
                s.set(scope, k.into(), tv.into());
            }
        }
        2 => {
            if let Some(s) = get_slot(scope, sd_wm, this_v) {
                let k = v8::String::new(scope, "sdp").unwrap();
                if let Some(v) = s.get(scope, k.into()) {
                    rv.set(v);
                }
            }
        }
        3 => {
            let Some(s) = get_slot(scope, sd_wm, this_v) else {
                return;
            };
            let Some(v) = dom_string(
                scope,
                args.get(0),
                "Failed to set the 'sdp' property on 'RTCSessionDescription'",
            ) else {
                return;
            };
            let k = v8::String::new(scope, "sdp").unwrap();
            let sv = v8::String::new(scope, &v).unwrap();
            s.set(scope, k.into(), sv.into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_sdp_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sd_wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(s) = wm_get(scope, sd_wm, args.this().into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
    ReturnValue::from_function_callback_info(info).set(out.into());
}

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
        let k: Local<Name> = v8::String::new(scope, "assignedSlot").unwrap().into();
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
        let k: Local<Name> = v8::String::new(scope, "sheet").unwrap().into();
        define_accessor(scope, &h, pp, k, g, None, true, true);
        reseat_proto(scope, &h, pp, &["target", "sheet", "constructor"]);
    }
    if let Some(fp) = get_proto(scope, global, "DocumentFragment") {
        let d: Local<v8::Value> = v8::Integer::new(scope, 4).into();
        let g = make_native_fn(scope, cb_dom_mixin_get, "get childElementCount", 0, Some(d));
        let k: Local<Name> = v8::String::new(scope, "childElementCount").unwrap().into();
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
    if let Some(ev_wm) = new_wm(scope, global) {
        let defs: &[(&str, i32, &[&str])] = &[
            ("SubmitEvent", 0, &["submitter"]),
            ("PopStateEvent", 1, &["state", "hasUAVisualTransition"]),
            ("ClipboardEvent", 2, &["clipboardData"]),
        ];
        for &(name, kind, getters) in defs {
            let p = v8::Array::new(scope, 2);
            let kv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
            p.set_index(scope, 0, kv);
            p.set_index(scope, 1, ev_wm.into());
            let cslot = alloc_patch_slot(scope, global, p.into());
            if let Some((ctor, proto)) = build_sub_iface(
                scope,
                global,
                name,
                1,
                "Event",
                cb_small_event_ctor,
                Some(cslot),
            ) {
                for &gn in getters {
                    let gp = v8::Array::new(scope, 2);
                    let gns = v8::String::new(scope, gn).unwrap();
                    gp.set_index(scope, 0, gns.into());
                    gp.set_index(scope, 1, ev_wm.into());
                    let gslot = alloc_patch_slot(scope, global, gp.into());
                    let g = make_native_fn(
                        scope,
                        cb_small_event_get,
                        &format!("get {gn}"),
                        0,
                        Some(gslot),
                    );
                    let k: Local<Name> = gns.into();
                    define_accessor(scope, &h, proto, k, g, None, true, true);
                }
                seal_iface(scope, ctor, proto);
            }
        }
    }

    // ---- MessageEvent
    if let Some(me) = get_proto(scope, global, "MessageEvent") {
        let g = make_native_fn(scope, cb_msg_user_activation, "get userActivation", 0, None);
        let k: Local<Name> = v8::String::new(scope, "userActivation").unwrap().into();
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
        let gk = v8::String::new(scope, "get").unwrap();
        if let (Some(d), Some(cache)) =
            (get_own_desc(scope, &h, dt, "types"), new_wm(scope, global))
        {
            if let Some(legacy_g) = d
                .get(scope, gk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, legacy_g.into());
                pair.set_index(scope, 1, cache.into());
                let tslot = alloc_patch_slot(scope, global, pair.into());
                let g = make_native_fn(scope, cb_dt_types_get, "get types", 0, Some(tslot));
                let k: Local<Name> = v8::String::new(scope, "types").unwrap().into();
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
    if let Some(sd_wm) = new_wm(scope, global) {
        let wslot = alloc_patch_slot(scope, global, sd_wm.into());
        if let Some((ctor, proto)) = build_iface(
            scope,
            global,
            "RTCSessionDescription",
            0,
            cb_sdp_ctor,
            Some(wslot),
        ) {
            for (name, gop, sop) in [("type", 0, 1), ("sdp", 2, 3)] {
                let gp = v8::Array::new(scope, 2);
                let gop_v: Local<v8::Value> = v8::Integer::new(scope, gop).into();
                gp.set_index(scope, 0, gop_v);
                gp.set_index(scope, 1, sd_wm.into());
                let gslot = alloc_patch_slot(scope, global, gp.into());

                let sp = v8::Array::new(scope, 2);
                let sop_v: Local<v8::Value> = v8::Integer::new(scope, sop).into();
                sp.set_index(scope, 0, sop_v);
                sp.set_index(scope, 1, sd_wm.into());
                let sslot = alloc_patch_slot(scope, global, sp.into());

                let g = make_native_fn(scope, cb_sdp_acc, &format!("get {name}"), 0, Some(gslot));
                let s = make_native_fn(scope, cb_sdp_acc, &format!("set {name}"), 1, Some(sslot));
                let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
                define_accessor(scope, &h, proto, k, g, s, true, true);
            }
            define_method_on(scope, proto, "toJSON", 0, cb_sdp_to_json, Some(wslot));
            seal_iface(scope, ctor, proto);
        }
    }
}
