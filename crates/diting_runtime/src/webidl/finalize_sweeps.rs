//! Native Rust snapshot & interface sweep passes (Phase B3b-2),
//! replacing `snapshot_sweeps.js` and `interface_sweep.js`.
//!
//! All callbacks follow the V8 152 snapshot invariant: `CallHandlerInfo::data`
//! carries only Smi indices (into `globalThis.__diting_patch_slots`) or primitives.

use super::finalize::{get_own_desc, get_proto, is_configurable, obj_helpers, own_prop_names};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set, RawCb,
};
use std::collections::HashSet;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn sweep_external_refs() -> [RawCb; 9] {
    [
        cb_detached_et_wrap,
        cb_win_slot_get,
        cb_win_slot_set,
        cb_win_doc_get,
        cb_install_all,
        cb_doc_all_get,
        cb_all_length_get,
        cb_all_item,
        cb_all_named_item,
    ]
}

fn call_global_fn1(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    fn_name: &str,
    arg: Local<'_, v8::Value>,
) {
    let k = v8::String::new(scope, fn_name).unwrap();
    if let Some(f) = global
        .get(scope, k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        v8::tc_scope!(let tc, scope);
        let _ = f.call(tc, global.into(), &[arg]);
    }
}

fn is_ascii_ident_cap(s: &str) -> bool {
    let mut b = s.bytes();
    let Some(first) = b.next() else {
        return false;
    };
    first.is_ascii_uppercase() && b.all(|c| c.is_ascii_alphanumeric())
}

fn is_html_or_svg_element(s: &str) -> bool {
    let rest = if let Some(r) = s.strip_prefix("HTML") {
        r
    } else if let Some(r) = s.strip_prefix("SVG") {
        r
    } else {
        return false;
    };
    let Some(mid) = rest.strip_suffix("Element") else {
        return false;
    };
    mid.bytes().all(|c| c.is_ascii_alphabetic())
}

unsafe extern "C" fn cb_detached_et_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let this_v: Local<v8::Value> = args.this().into();
    let recv: Local<v8::Value> = if this_v.is_null_or_undefined() {
        global.into()
    } else {
        this_v
    };
    let argc = args.length();
    let mut argv: Vec<Local<v8::Value>> = Vec::with_capacity(argc as usize);
    for i in 0..argc {
        argv.push(args.get(i));
    }
    if let Some(res) = orig.call(scope, recv, &argv) {
        rv.set(res);
    }
}

fn run_name_sweep(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let k_val = v8::String::new(scope, "value").unwrap();
    let k_name = v8::String::new(scope, "name").unwrap();
    let k_len = v8::String::new(scope, "length").unwrap();
    let k_writ = v8::String::new(scope, "writable").unwrap();
    let k_enum = v8::String::new(scope, "enumerable").unwrap();
    let k_conf = v8::String::new(scope, "configurable").unwrap();
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();

    let sweep = |scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>| {
        let names = own_prop_names(scope, &h, obj);
        for k in names {
            if k == "constructor" || k.starts_with('_') || k.contains("diting") {
                continue;
            }
            let kn: Local<Name> = v8::String::new(scope, &k).unwrap().into();
            if let Some(d) = get_own_desc(scope, &h, obj, kn) {
                if let Some(fv) = d
                    .get(scope, k_val.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let cur = fv
                        .get(scope, k_name.into())
                        .and_then(|v| Local::<v8::String>::try_from(v).ok())
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    if cur.is_empty() {
                        let nd = v8::Object::new(scope);
                        nd.set(
                            scope,
                            k_val.into(),
                            v8::String::new(scope, &k).unwrap().into(),
                        );
                        nd.set(scope, k_conf.into(), v_true);
                        v8::tc_scope!(let tc, scope);
                        let _ =
                            h.def
                                .call(tc, h.object.into(), &[fv.into(), k_name.into(), nd.into()]);
                    }
                }
            }
        }
    };

    sweep(scope, global);
    if let Some((_, wp)) = get_proto(scope, global, "Window") {
        sweep(scope, wp);
    }

    // Track already-wrapped EventTarget methods via a hidden WeakSet so re-running
    // at interface_sweep does not double-wrap.
    let fixed_k = v8::String::new(scope, "__diting_et_fixed").unwrap();
    let fixed_ws = match global
        .get(scope, fixed_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(ws) => Some(ws),
        None => {
            let wsk = v8::String::new(scope, "WeakSet").unwrap();
            let ws = global
                .get(scope, wsk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|ctor| ctor.new_instance(scope, &[]));
            if let Some(ws) = ws {
                let _ = global.define_own_property(
                    scope,
                    fixed_k.into(),
                    ws.into(),
                    PropertyAttribute::DONT_ENUM,
                );
            }
            ws
        }
    };
    let ws_has_fn = fixed_ws.and_then(|ws| {
        let hk = v8::String::new(scope, "has").unwrap();
        ws.get(scope, hk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    });
    let ws_add_fn = fixed_ws.and_then(|ws| {
        let ak = v8::String::new(scope, "add").unwrap();
        ws.get(scope, ak.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    });

    let mut wrapped_cache: Vec<(Local<v8::Function>, Local<v8::Function>)> = Vec::new();
    for cname in ["Document", "Element", "Window", "EventTarget"] {
        let Some((_, proto)) = get_proto(scope, global, cname) else {
            continue;
        };
        for m in ["addEventListener", "removeEventListener", "dispatchEvent"] {
            let mk: Local<Name> = v8::String::new(scope, m).unwrap().into();
            let Some(d) = get_own_desc(scope, &h, proto, mk) else {
                continue;
            };
            let Some(orig) = d
                .get(scope, k_val.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                continue;
            };
            if let (Some(ws), Some(has_f)) = (fixed_ws, ws_has_fn) {
                let already = has_f
                    .call(scope, ws.into(), &[orig.into()])
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
                if already {
                    continue;
                }
            }
            let w = if let Some((_, cached)) = wrapped_cache
                .iter()
                .find(|(k, _)| k.strict_equals(orig.into()))
            {
                *cached
            } else {
                let orig_len = orig
                    .get(scope, k_len.into())
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                let slot_idx = alloc_patch_slot(scope, global, orig.into());
                let Some(w) =
                    make_native_fn(scope, cb_detached_et_wrap, m, orig_len, Some(slot_idx))
                else {
                    continue;
                };
                if let (Some(ws), Some(add_f)) = (fixed_ws, ws_add_fn) {
                    let _ = add_f.call(scope, ws.into(), &[w.into()]);
                }
                wrapped_cache.push((orig, w));
                w
            };
            let wr = d
                .get(scope, k_writ.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(true);
            let en = d
                .get(scope, k_enum.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(true);
            let co = is_configurable(scope, d);
            let nd = v8::Object::new(scope);
            nd.set(scope, k_val.into(), w.into());
            nd.set(scope, k_writ.into(), if wr { v_true } else { v_false });
            nd.set(scope, k_enum.into(), if en { v_true } else { v_false });
            nd.set(scope, k_conf.into(), if co { v_true } else { v_false });
            v8::tc_scope!(let tc, scope);
            let _ = h
                .def
                .call(tc, h.object.into(), &[proto.into(), mk.into(), nd.into()]);
        }
    }
}

fn build_frame_snapshots(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    const SKIP: &[&str] = &[
        "document",
        "location",
        "history",
        "window",
        "self",
        "top",
        "parent",
        "frames",
        "frameElement",
        "length",
        "name",
        "closed",
        "event",
        "origin",
        "addEventListener",
        "removeEventListener",
        "dispatchEvent",
    ];
    let skip: HashSet<&str> = SKIP.iter().copied().collect();
    let k_val = v8::String::new(scope, "value").unwrap();
    let names = own_prop_names(scope, &h, global);

    let fg = v8::Array::new(scope, 0);
    let mut fg_i = 0u32;
    let fon = v8::Array::new(scope, 0);
    let mut fon_i = 0u32;

    for k in &names {
        let k_str = v8::String::new(scope, k).unwrap();
        if k != "constructor"
            && !k.starts_with('_')
            && !k.contains("diting")
            && !k.contains("Diting")
        {
            fon.set_index(scope, fon_i, k_str.into());
            fon_i += 1;
        }
        if skip.contains(k.as_str()) || k.starts_with('_') || k.contains("diting") {
            continue;
        }
        let kn: Local<Name> = k_str.into();
        if let Some(d) = get_own_desc(scope, &h, global, kn) {
            if d.has_own_property(scope, k_val.into()).unwrap_or(false) {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, k_str.into());
                pair.set_index(scope, 1, d.into());
                fg.set_index(scope, fg_i, pair.into());
                fg_i += 1;
            }
        }
    }
    let fg_k = v8::String::new(scope, "__diting_frame_globals").unwrap();
    let fon_k = v8::String::new(scope, "__diting_frame_own_names").unwrap();
    let _ = global.define_own_property(scope, fg_k.into(), fg.into(), PropertyAttribute::DONT_ENUM);
    let _ = global.define_own_property(
        scope,
        fon_k.into(),
        fon.into(),
        PropertyAttribute::DONT_ENUM,
    );
}

/// Replaces `snapshot_sweeps.js`: initial name sweep + detached-EventTarget wrap +
/// iframe frame-copy globals snapshot.
pub fn apply_snapshot_sweeps(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    run_name_sweep(scope, global);
    build_frame_snapshots(scope, global);
}

unsafe extern "C" fn cb_win_slot_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this_v: Local<v8::Value> = args.this().into();
    if !this_v.is_null_or_undefined() && !this_v.strict_equals(global.into()) {
        let win_ok = v8::String::new(scope, "Window")
            .and_then(|wk| global.get(scope, wk.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|wctor| args.this().instance_of(scope, wctor))
            .unwrap_or(false);
        if !win_ok {
            let msg = v8::String::new(scope, "Illegal invocation").unwrap();
            let err = v8::Exception::type_error(scope, msg);
            scope.throw_exception(err);
            return;
        }
    }
    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(key) = data.get_index(scope, 1) else {
        return;
    };
    let Some(hide) = data.get_index(scope, 2) else {
        return;
    };
    if let Some(val) = slot.get(scope, key) {
        if val.strict_equals(hide) {
            rv.set_undefined();
        } else {
            rv.set(val);
        }
    }
}

unsafe extern "C" fn cb_win_slot_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(key) = data.get_index(scope, 1) else {
        return;
    };
    let coerce = data
        .get_index(scope, 2)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let val = if coerce {
        match args.get(0).to_string(scope) {
            Some(s) => s.into(),
            None => return,
        }
    } else {
        args.get(0)
    };
    let _ = slot.set(scope, key, val);
}

unsafe extern "C" fn cb_win_doc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(hide) = data.get_index(scope, 1) else {
        return;
    };
    let dk =
        v8::String::new_from_one_byte(scope, b"document", v8::NewStringType::Internalized).unwrap();
    if let Some(v) = slot.get(scope, dk.into()) {
        if v.strict_equals(hide) {
            rv.set_undefined();
            return;
        }
        if !v.is_undefined() {
            rv.set(v);
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(cached) = super::dom_wrap_sel_d1h::cached_main_document(scope, global) {
        rv.set(cached);
        return;
    }
    if let Some(orig) = data
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(res) = orig.call(scope, global.into(), &[]) {
            rv.set(res);
        }
    }
}

fn all_doc_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Value>,
    data: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(arr) =
        read_patch_slot(scope, data).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if let Some(wm) = arr
            .get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(doc) =
                wm_get(scope, wm, this).and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                return Some(doc);
            }
        }
    }
    let dk = v8::String::new(scope, "document").unwrap();
    Local::<v8::Object>::try_from(global.get(scope, dk.into())?).ok()
}

fn get_all_elements<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let gk = v8::String::new(scope, "getElementsByTagName").unwrap();
    let gfn = Local::<v8::Function>::try_from(doc.get(scope, gk.into())?).ok()?;
    let star = v8::String::new(scope, "*").unwrap();
    let res = gfn.call(scope, doc.into(), &[star.into()])?;
    Local::<v8::Object>::try_from(res).ok()
}

fn all_named_lookup<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
    name_str: Local<'_, v8::String>,
) -> Option<Local<'s, v8::Value>> {
    let id_k = v8::String::new(scope, "getElementById").unwrap();
    if let Some(id_fn) = doc
        .get(scope, id_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(v) = id_fn.call(scope, doc.into(), &[name_str.into()]) {
            if !v.is_null_or_undefined() {
                return Some(v);
            }
        }
    }
    let nm_k = v8::String::new(scope, "getElementsByName").unwrap();
    if let Some(nm_fn) = doc
        .get(scope, nm_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(list) = nm_fn
            .call(scope, doc.into(), &[name_str.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(v) = list.get_index(scope, 0) {
                if !v.is_undefined() {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn parse_array_index_prop_name(s: &str) -> Option<u32> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    s.parse::<u32>().ok().filter(|&n| n < u32::MAX)
}

unsafe extern "C" fn cb_doc_all_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let dk = v8::String::new(scope, "document").unwrap();
    if global
        .get(scope, dk.into())
        .is_some_and(|d| d.strict_equals(this.into()))
    {
        if let Some(u_obj) = st.get_index(scope, 0) {
            rv.set(u_obj);
        }
        return;
    }
    if let Some(doc_all_wm) = st
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(cached) = wm_get(scope, doc_all_wm, this.into()).filter(|v| !v.is_undefined()) {
            rv.set(cached);
            return;
        }
        if let Some(factory) = st
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(new_all) = factory
                .call(scope, global.into(), &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(proto) = st.get_index(scope, 4) {
                    let _ = new_all.set_prototype(scope, proto);
                }
                wm_set(scope, doc_all_wm, this.into(), new_all.into());
                if let Some(all_doc_wm) = st
                    .get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    wm_set(scope, all_doc_wm, new_all.into(), this.into());
                }
                rv.set(new_all.into());
                return;
            }
        }
    }
    if let Some(u_obj) = st.get_index(scope, 0) {
        rv.set(u_obj);
    }
}

unsafe extern "C" fn cb_all_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(doc) = all_doc_of(scope, global, args.this().into(), args.data()) {
        if let Some(list) = get_all_elements(scope, doc) {
            let lk = v8::String::new(scope, "length").unwrap();
            if let Some(val) = list.get(scope, lk.into()) {
                rv.set(val);
                return;
            }
        }
    }
    rv.set(v8::Integer::new(scope, 0).into());
}

unsafe extern "C" fn cb_all_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 || args.get(0).is_undefined() {
        rv.set_null();
        return;
    }
    let Some(name_s) = args.get(0).to_string(scope) else {
        return;
    };
    let s = name_s.to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    if let Some(doc) = all_doc_of(scope, global, args.this().into(), args.data()) {
        if let Some(idx) = parse_array_index_prop_name(&s) {
            if let Some(list) = get_all_elements(scope, doc) {
                if let Some(val) = list.get_index(scope, idx) {
                    if !val.is_undefined() {
                        rv.set(val);
                        return;
                    }
                }
            }
            rv.set_null();
            return;
        }
        if let Some(hit) = all_named_lookup(scope, doc, name_s) {
            rv.set(hit);
            return;
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_all_named_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        super::convert::fail(
            scope,
            "1 argument required, but only 0 present.",
            Some("Failed to execute 'namedItem' on 'HTMLAllCollection'"),
        );
        return;
    }
    let Some(n_str) = args.get(0).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(doc) = all_doc_of(scope, global, args.this().into(), args.data()) {
        if let Some(hit) = all_named_lookup(scope, doc, n_str) {
            rv.set(hit);
            return;
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_install_all(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some((_, p)) = get_proto(scope, global, "HTMLAllCollection") else {
        return;
    };
    let (u_obj, factory_val): (Local<v8::Object>, Local<v8::Value>) =
        if args.length() >= 2 && args.get(0).is_object() {
            let Ok(u) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            (u, args.get(1))
        } else {
            let Some(mk_fn) = read_patch_slot(scope, args.data())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(u) = mk_fn
                .call(scope, global.into(), &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            (u, mk_fn.into())
        };
    let st = v8::Array::new(scope, 5);
    st.set_index(scope, 0, u_obj.into());
    st.set_index(scope, 1, factory_val);
    let wk = v8::String::new(scope, "WeakMap").unwrap();
    if let Some(wm_ctor) = global
        .get(scope, wk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let (Some(all_doc_wm), Some(doc_all_wm)) = (
            wm_ctor.new_instance(scope, &[]),
            wm_ctor.new_instance(scope, &[]),
        ) {
            st.set_index(scope, 2, all_doc_wm.into());
            st.set_index(scope, 3, doc_all_wm.into());
        }
    }
    st.set_index(scope, 4, p.into());
    let slot_idx = alloc_patch_slot(scope, global, st.into());

    if let Some(lg) = make_native_fn(scope, cb_all_length_get, "get length", 0, Some(slot_idx)) {
        let lk: Local<Name> = v8::String::new(scope, "length").unwrap().into();
        define_accessor(scope, &h, p, lk, Some(lg), None, true, true);
    }
    if let Some(item_fn) = make_native_fn(scope, cb_all_item, "item", 0, Some(slot_idx)) {
        let ik: Local<Name> = v8::String::new(scope, "item").unwrap().into();
        let _ = p.define_own_property(scope, ik, item_fn.into(), PropertyAttribute::NONE);
    }
    if let Some(ni_fn) = make_native_fn(scope, cb_all_named_item, "namedItem", 1, Some(slot_idx)) {
        let nk: Local<Name> = v8::String::new(scope, "namedItem").unwrap().into();
        let _ = p.define_own_property(scope, nk, ni_fn.into(), PropertyAttribute::NONE);
    }

    // constructor last.
    let ck: Local<Name> = v8::String::new(scope, "constructor").unwrap().into();
    if let Some(cd) = get_own_desc(scope, &h, p, ck) {
        if is_configurable(scope, cd) {
            v8::tc_scope!(let tc, scope);
            let _ = p.delete(tc, ck.into());
            let _ = h
                .def
                .call(tc, h.object.into(), &[p.into(), ck.into(), cd.into()]);
        }
    }

    let _ = u_obj.set_prototype(scope, p.into());
    if let Some((_, doc_p)) = get_proto(scope, global, "Document") {
        if let Some(ag) = make_native_fn(scope, cb_doc_all_get, "get all", 0, Some(slot_idx)) {
            let ak: Local<Name> = v8::String::new(scope, "all").unwrap().into();
            define_accessor(scope, &h, doc_p, ak, Some(ag), None, true, true);
            let nm = own_prop_names(scope, &h, doc_p);
            if let Some(si) = nm.iter().position(|n| n == "scrollingElement") {
                for n in &nm[si..] {
                    if n == "all" {
                        continue;
                    }
                    let tk: Local<Name> = v8::String::new(scope, n).unwrap().into();
                    if let Some(td) = get_own_desc(scope, &h, doc_p, tk) {
                        if is_configurable(scope, td) {
                            v8::tc_scope!(let tc, scope);
                            let _ = doc_p.delete(tc, tk.into());
                            let _ = h.def.call(
                                tc,
                                h.object.into(),
                                &[doc_p.into(), tk.into(), td.into()],
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Replaces `interface_sweep.js`: XHRUpload chain fixup, native marking, non-enumerable
/// interface globals, enumerable prototype members, `Symbol.toStringTag` brands, second
/// name/frame sweep, fp-diff-1015 window descriptor parity (`__ditingWinSlot`), hide_list
/// refresh, and native `__diting_install_all`.
pub fn apply_interface_sweep(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let k_val = v8::String::new(scope, "value").unwrap();
    let k_get = v8::String::new(scope, "get").unwrap();
    let k_enum = v8::String::new(scope, "enumerable").unwrap();
    let k_conf = v8::String::new(scope, "configurable").unwrap();
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();

    // 1. XMLHttpRequestUpload -> XMLHttpRequestEventTarget chain fixup.
    if let (Some((_, up)), Some((_, xp))) = (
        get_proto(scope, global, "XMLHttpRequestUpload"),
        get_proto(scope, global, "XMLHttpRequestEventTarget"),
    ) {
        v8::tc_scope!(let tc, scope);
        let _ = up.set_prototype(tc, xp.into());
    }

    // 2. Mark all capitalized builtins & their prototypes native.
    let seen_protos = v8::Set::new(scope);
    let gnames = own_prop_names(scope, &h, global);
    for n in &gnames {
        if !n.as_bytes().first().is_some_and(|b| b.is_ascii_uppercase()) {
            continue;
        }
        if let Some((ctor_obj, proto)) = get_proto(scope, global, n) {
            call_global_fn1(scope, global, "__diting_markNative", ctor_obj.into());
            if !seen_protos.has(scope, proto.into()).unwrap_or(false) {
                let _ = seen_protos.add(scope, proto.into());
                call_global_fn1(scope, global, "_markNativeProto", proto.into());
            }
        }
    }

    // 3. Make capitalized globals non-enumerable.
    for n in &gnames {
        if !n.as_bytes().first().is_some_and(|b| b.is_ascii_uppercase()) {
            continue;
        }
        let kn: Local<Name> = v8::String::new(scope, n).unwrap().into();
        if let Some(d) = get_own_desc(scope, &h, global, kn) {
            let is_enum = d
                .get(scope, k_enum.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if is_configurable(scope, d) && is_enum {
                d.set(scope, k_enum.into(), v_false);
                v8::tc_scope!(let tc, scope);
                let _ = h
                    .def
                    .call(tc, h.object.into(), &[global.into(), kn.into(), d.into()]);
            }
        }
    }

    // 4. Make DOM/platform interface prototype members enumerable (#27).
    const ENUM_PROTOS: &[&str] = &[
        "EventTarget",
        "Node",
        "Element",
        "HTMLElement",
        "HTMLFormElement",
        "Document",
        "DocumentFragment",
        "ShadowRoot",
        "Text",
        "Comment",
        "Attr",
        "CDATASection",
        "MutationObserver",
        "IntersectionObserver",
        "ResizeObserver",
        "PerformanceObserver",
        "FileReader",
        "XMLHttpRequest",
        "XMLHttpRequestEventTarget",
        "Image",
        "NodeList",
        "HTMLCollection",
        "DOMTokenList",
        "CSSStyleDeclaration",
        "Range",
        "Selection",
        "Option",
        "FormData",
        "Headers",
        "URL",
        "WebSocket",
        "EventSource",
        "BroadcastChannel",
        "ReadableStream",
        "WritableStream",
        "FileList",
        "AudioBuffer",
        "BaseAudioContext",
        "AudioContext",
        "OfflineAudioContext",
        "NetworkInformation",
        "NavigatorUAData",
    ];
    let done_enum = v8::Set::new(scope);
    let mut target_names: Vec<&str> = ENUM_PROTOS.to_vec();
    for n in &gnames {
        if is_html_or_svg_element(n) {
            target_names.push(n.as_str());
        }
    }
    for cname in target_names {
        let Some((_, proto)) = get_proto(scope, global, cname) else {
            continue;
        };
        if done_enum.has(scope, proto.into()).unwrap_or(false) {
            continue;
        }
        let _ = done_enum.add(scope, proto.into());
        for k in own_prop_names(scope, &h, proto) {
            if k == "constructor" || k.starts_with('_') {
                continue;
            }
            let kn: Local<Name> = v8::String::new(scope, &k).unwrap().into();
            if let Some(d) = get_own_desc(scope, &h, proto, kn) {
                let is_enum = d
                    .get(scope, k_enum.into())
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
                if !is_enum && is_configurable(scope, d) {
                    let nd = v8::Object::new(scope);
                    nd.set(scope, k_enum.into(), v_true);
                    v8::tc_scope!(let tc, scope);
                    let _ = h
                        .def
                        .call(tc, h.object.into(), &[proto.into(), kn.into(), nd.into()]);
                }
            }
        }
    }

    // 5. WebIDL Symbol.toStringTag brands (#203).
    const TAG_SKIP: &[&str] = &[
        "Object", "Function", "Array", "String", "Number", "Boolean", "Symbol", "BigInt", "Math",
        "JSON", "Image", "Option", "Audio",
    ];
    let tag_sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
    for n in &gnames {
        if !is_ascii_ident_cap(n) || TAG_SKIP.contains(&n.as_str()) {
            continue;
        }
        let Some((_, proto)) = get_proto(scope, global, n) else {
            continue;
        };
        if get_own_desc(scope, &h, proto, tag_sym).is_some() {
            continue;
        }
        let val: Local<v8::Value> = v8::String::new(scope, n).unwrap().into();
        let _ = proto.define_own_property(
            scope,
            tag_sym,
            val,
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
    }
    for (gkey, tag) in [
        ("console", "Console"),
        ("location", "Location"),
        ("history", "History"),
        ("performance", "Performance"),
        ("crypto", "Crypto"),
        ("localStorage", "Storage"),
        ("sessionStorage", "Storage"),
    ] {
        let gk = v8::String::new(scope, gkey).unwrap();
        if let Some(obj) = global
            .get(scope, gk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let has_tag = obj
                .get(scope, tag_sym.into())
                .map(|v| !v.is_undefined())
                .unwrap_or(false);
            if !has_tag {
                let val: Local<v8::Value> = v8::String::new(scope, tag).unwrap().into();
                let _ = obj.define_own_property(
                    scope,
                    tag_sym,
                    val,
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }

    // 6. Re-run name sweep & frame-copy snapshot after all mid-tier scripts loaded.
    run_name_sweep(scope, global);
    build_frame_snapshots(scope, global);

    // 7. fp-diff-1015 window accessor descriptor parity (__ditingWinSlot / __ditingWinSlotHide).
    let slot = v8::Object::new(scope);
    let hide = v8::Object::new(scope);
    let hide_k = v8::String::new(scope, "__ditingWinSlotHide").unwrap();
    let _ = global.set(scope, hide_k.into(), hide.into());

    let mut convert_win = |names: &[&str], replaceable: bool| {
        for &n in names {
            let k_str = v8::String::new(scope, n).unwrap();
            let kn: Local<Name> = k_str.into();
            let Some(d) = get_own_desc(scope, &h, global, kn) else {
                continue;
            };
            let has_get = d
                .get(scope, k_get.into())
                .map(|v| v.is_function())
                .unwrap_or(false);
            if has_get {
                continue;
            }
            let cur_val = d
                .get(scope, k_val.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            let _ = slot.set(scope, k_str.into(), cur_val);

            let gdata = v8::Array::new(scope, 3);
            gdata.set_index(scope, 0, slot.into());
            gdata.set_index(scope, 1, k_str.into());
            gdata.set_index(scope, 2, hide.into());
            let gslot = alloc_patch_slot(scope, global, gdata.into());
            let gname = format!("get {n}");
            let gf = make_native_fn(scope, cb_win_slot_get, &gname, 0, Some(gslot));

            let sf = if replaceable {
                let coerce = matches!(n, "name" | "status");
                let sdata = v8::Array::new(scope, 3);
                sdata.set_index(scope, 0, slot.into());
                sdata.set_index(scope, 1, k_str.into());
                sdata.set_index(scope, 2, v8::Boolean::new(scope, coerce).into());
                let sslot = alloc_patch_slot(scope, global, sdata.into());
                let sname = format!("set {n}");
                make_native_fn(scope, cb_win_slot_set, &sname, 1, Some(sslot))
            } else {
                None
            };
            define_accessor(scope, &h, global, kn, gf, sf, true, true);
        }
    };

    const GET_ONLY: &[&str] = &[
        "crossOriginIsolated",
        "caches",
        "crypto",
        "customElements",
        "frameElement",
        "history",
        "indexedDB",
        "localStorage",
        "navigator",
        "sessionStorage",
        "speechSynthesis",
    ];
    const GET_SET: &[&str] = &[
        "devicePixelRatio",
        "frames",
        "length",
        "name",
        "onerror",
        "opener",
        "parent",
        "performance",
        "screen",
        "screenLeft",
        "screenTop",
        "screenX",
        "screenY",
        "self",
        "status",
        "visualViewport",
    ];
    const GET_ONLY_FROZEN: &[&str] = &["top", "window"];
    convert_win(GET_ONLY, false);
    convert_win(GET_SET, true);
    convert_win(GET_ONLY_FROZEN, false);

    // document accessor wrap.
    let doc_k_str = v8::String::new(scope, "document").unwrap();
    let doc_kn: Local<Name> = doc_k_str.into();
    if let Some(ddoc) = get_own_desc(scope, &h, global, doc_kn) {
        if let Some(orig_doc_get) = ddoc
            .get(scope, k_get.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let v_undef: Local<v8::Value> = v8::undefined(scope).into();
            let _ = slot.set(scope, doc_k_str.into(), v_undef);
            let ddata = v8::Array::new(scope, 3);
            ddata.set_index(scope, 0, slot.into());
            ddata.set_index(scope, 1, hide.into());
            ddata.set_index(scope, 2, orig_doc_get.into());
            let dslot = alloc_patch_slot(scope, global, ddata.into());
            if let Some(dg) = make_native_fn(scope, cb_win_doc_get, "get document", 0, Some(dslot))
            {
                let en = ddoc
                    .get(scope, k_enum.into())
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
                define_accessor(scope, &h, global, doc_kn, Some(dg), None, en, true);
            }
        }
    }

    // webkitRTCPeerConnection non-enumerable.
    let wrtc_kn: Local<Name> = v8::String::new(scope, "webkitRTCPeerConnection")
        .unwrap()
        .into();
    if let Some(wd) = get_own_desc(scope, &h, global, wrtc_kn) {
        if wd
            .get(scope, k_enum.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            let nd = v8::Object::new(scope);
            nd.set(scope, k_enum.into(), v_false);
            v8::tc_scope!(let tc, scope);
            let _ = h.def.call(
                tc,
                h.object.into(),
                &[global.into(), wrtc_kn.into(), nd.into()],
            );
        }
    }
    let slot_k = v8::String::new(scope, "__ditingWinSlot").unwrap();
    let _ = global.set(scope, slot_k.into(), slot.into());

    // 8. Refresh __diting_hide_list with all `_` / diting / Diting globals.
    let hl_k = v8::String::new(scope, "__diting_hide_list").unwrap();
    let hl_arr = match global
        .get(scope, hl_k.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            let _ = global.set(scope, hl_k.into(), a.into());
            a
        }
    };
    let mut seen_hl: HashSet<String> = HashSet::new();
    let mut hl_len = hl_arr.length();
    for i in 0..hl_len {
        if let Some(s) = hl_arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
        {
            seen_hl.insert(s.to_rust_string_lossy(scope));
        }
    }
    for k in own_prop_names(scope, &h, global) {
        if !(k.starts_with('_') || k.contains("diting") || k.contains("Diting")) {
            continue;
        }
        if seen_hl.insert(k.clone()) {
            let ks = v8::String::new(scope, &k).unwrap();
            hl_arr.set_index(scope, hl_len, ks.into());
            hl_len += 1;
        }
    }

    // 9. Expose native __diting_install_all with a snapshot-baked undetectable
    // factory so JsRuntime::new never toggles --allow-natives-syntax at runtime.
    let mk_slot = {
        v8::tc_scope!(let tc, scope);
        let src = v8::String::new(tc, "(function(){return %GetUndetectable();})").unwrap();
        v8::Script::compile(tc, src, None)
            .and_then(|s| s.run(tc))
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .map(|mk_fn| alloc_patch_slot(tc, global, mk_fn.into()))
    };
    if let Some(ia) = make_native_fn(scope, cb_install_all, "__diting_install_all", 0, mk_slot) {
        let ik = v8::String::new(scope, "__diting_install_all").unwrap();
        let _ =
            global.define_own_property(scope, ik.into(), ia.into(), PropertyAttribute::DONT_ENUM);
    }

    let _ = (k_conf, v_true);
}
