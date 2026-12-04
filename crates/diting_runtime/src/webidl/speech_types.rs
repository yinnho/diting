//! Native WebIDL Speech supporting types & `ClipboardChangeEvent` (Phase C3b).

use super::convert::{
    dom_string, fail, float, illegal_invocation, sequence, unsigned_long, usv_string,
};
use super::finalize_window::{read_patch_slot, wm_get, wm_set};
use super::value_families::{
    call_method, parse_optional_dict, reflect_construct, require_args, require_new,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

fn abs_url_fallback(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    raw: &str,
) -> String {
    let dk = v8::String::new(scope, "document").unwrap();
    let base: Option<Local<v8::Value>> = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|doc| {
            let bk = v8::String::new(scope, "baseURI").unwrap();
            let uk = v8::String::new(scope, "URL").unwrap();
            if let Some(bv) = doc.get(scope, bk.into()) {
                if bv.boolean_value(scope) {
                    return Some(bv);
                }
            }
            doc.get(scope, uk.into())
        });
    let uk = v8::String::new(scope, "URL").unwrap();
    let Some(url_ctor) = global
        .get(scope, uk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return raw.to_string();
    };
    let rv: Local<v8::Value> = v8::String::new(scope, raw).unwrap().into();
    v8::tc_scope!(let tc, scope);
    let inst = if let Some(b) = base {
        url_ctor.new_instance(tc, &[rv, b])
    } else {
        url_ctor.new_instance(tc, &[rv])
    };
    let Some(u) = inst else {
        return raw.to_string();
    };
    let hk = v8::String::new(tc, "href").unwrap();
    u.get(tc, hk.into())
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_else(|| raw.to_string())
}

pub(super) fn rejected_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    err: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let r = v8::PromiseResolver::new(scope)?;
    let _ = r.reject(scope, err);
    Some(r.get_promise(scope).into())
}

pub(super) fn resolved_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let r = v8::PromiseResolver::new(scope)?;
    let _ = r.resolve(scope, val);
    Some(r.get_promise(scope).into())
}

// ---------------------------------------------------------------------------
// SpeechGrammar & SpeechGrammarList
// ---------------------------------------------------------------------------

pub(super) unsafe extern "C" fn cb_sg_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    const PRE: &str = "Failed to construct 'SpeechGrammar'";
    if !require_new(scope, &args, PRE) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(obj) = reflect_construct(scope, global, "Object", &[], args.new_target()) else {
        return;
    };
    let st = v8::Array::new(scope, 2);
    st.set_index(scope, 0, v8::String::empty(scope).into());
    st.set_index(scope, 1, v8::Number::new(scope, 1.0).into());
    wm_set(scope, wm, obj, st.into());
    rv.set(obj);
}

pub(super) unsafe extern "C" fn cb_sg_src_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if let Some(v) = st.get_index(scope, 0) {
        rv.set(v);
    }
}

pub(super) unsafe extern "C" fn cb_sg_src_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(s) = usv_string(
        scope,
        args.get(0),
        "Failed to set the 'src' property on 'SpeechGrammar'",
    ) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let resolved = abs_url_fallback(scope, global, &s);
    st.set_index(scope, 0, v8::String::new(scope, &resolved).unwrap().into());
}

pub(super) unsafe extern "C" fn cb_sg_weight_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if let Some(v) = st.get_index(scope, 1) {
        rv.set(v);
    }
}

pub(super) unsafe extern "C" fn cb_sg_weight_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(w) = float(
        scope,
        args.get(0),
        "Failed to set the 'weight' property on 'SpeechGrammar'",
    ) else {
        return;
    };
    st.set_index(scope, 1, v8::Number::new(scope, f64::from(w)).into());
}

pub(super) unsafe extern "C" fn cb_sgl_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    const PRE: &str = "Failed to construct 'SpeechGrammarList'";
    if !require_new(scope, &args, PRE) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(obj) = reflect_construct(scope, global, "Object", &[], args.new_target()) else {
        return;
    };
    let empty: Local<v8::Value> = v8::Array::new(scope, 0).into();
    wm_set(scope, wm, obj, empty);
    rv.set(obj);
}

pub(super) unsafe extern "C" fn cb_sgl_len_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(items) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    rv.set(v8::Integer::new_from_unsigned(scope, items.length()).into());
}

fn push_grammar_item(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    list_obj: Local<v8::Object>,
    items: Local<v8::Array>,
    grammar_wm: Local<v8::Object>,
    src: &str,
    weight: f32,
) {
    let gk = v8::String::new(scope, "SpeechGrammar").unwrap();
    let Some(g_ctor) = global
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(g) = g_ctor.new_instance(scope, &[]) else {
        return;
    };
    if let Some(st) =
        wm_get(scope, grammar_wm, g.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        st.set_index(scope, 0, v8::String::new(scope, src).unwrap().into());
        st.set_index(scope, 1, v8::Number::new(scope, f64::from(weight)).into());
    }
    let idx = items.length();
    let idx_k = v8::String::new(scope, &idx.to_string()).unwrap();
    let _ =
        list_obj.define_own_property(scope, idx_k.into(), g.into(), PropertyAttribute::READ_ONLY);
    items.set_index(scope, idx, g.into());
}

pub(super) unsafe extern "C" fn cb_sgl_add_str(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(list_wm), Some(grammar_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(items) =
        wm_get(scope, list_wm, this.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'addFromString' on 'SpeechGrammarList'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(s) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let w = if args.length() < 2 || args.get(1).is_undefined() {
        1.0_f32
    } else {
        let Some(f) = float(scope, args.get(1), PRE) else {
            return;
        };
        f
    };
    let global = scope.get_current_context().global(scope);
    let ek = v8::String::new(scope, "encodeURIComponent").unwrap();
    let encoded = global
        .get(scope, ek.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| {
            let sv: Local<v8::Value> = v8::String::new(scope, &s).unwrap().into();
            f.call(scope, global.into(), &[sv])
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or(s);
    push_grammar_item(
        scope,
        global,
        this,
        items,
        grammar_wm,
        &format!("data:application/xml,{encoded}"),
        w,
    );
}

pub(super) unsafe extern "C" fn cb_sgl_add_uri(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(list_wm), Some(grammar_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(items) =
        wm_get(scope, list_wm, this.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'addFromUri' on 'SpeechGrammarList'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(s) = usv_string(scope, args.get(0), PRE) else {
        return;
    };
    let w = if args.length() < 2 || args.get(1).is_undefined() {
        1.0_f32
    } else {
        let Some(f) = float(scope, args.get(1), PRE) else {
            return;
        };
        f
    };
    let global = scope.get_current_context().global(scope);
    let resolved = abs_url_fallback(scope, global, &s);
    push_grammar_item(scope, global, this, items, grammar_wm, &resolved, w);
}

pub(super) unsafe extern "C" fn cb_sgl_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(items) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'item' on 'SpeechGrammarList'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(i_f) = unsigned_long(scope, args.get(0), PRE) else {
        return;
    };
    let i = i_f as u32;
    if i < items.length() {
        if let Some(el) = items.get_index(scope, i) {
            rv.set(el);
            return;
        }
    }
    rv.set(v8::null(scope).into());
}

// ---------------------------------------------------------------------------
// SpeechRecognitionErrorEvent & SpeechRecognitionEvent
// ---------------------------------------------------------------------------

pub(super) unsafe extern "C" fn cb_sree_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    const PRE: &str = "Failed to construct 'SpeechRecognitionErrorEvent'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(t) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let Some(opt) = parse_optional_dict(scope, args.get(1), "SpeechRecognitionErrorEventInit", PRE)
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let tv: Local<v8::Value> = v8::String::new(scope, &t).unwrap().into();
    let ev = if let Some(io) = opt {
        reflect_construct(scope, global, "Event", &[tv, io.into()], args.new_target())
    } else {
        reflect_construct(scope, global, "Event", &[tv], args.new_target())
    };
    let Some(ev) = ev else { return };

    let mut err_s = String::new();
    let mut msg_s = String::new();
    if let Some(o) = opt {
        let ek = v8::String::new(scope, "error").unwrap();
        let Some(ve) = o.get(scope, ek.into()) else {
            return;
        };
        if !ve.is_undefined() {
            let p = format!(
                "{PRE}: Failed to read the 'error' property from 'SpeechRecognitionErrorEventInit'"
            );
            let Some(s) = dom_string(scope, ve, &p) else {
                return;
            };
            err_s = s;
        }
        let mk = v8::String::new(scope, "message").unwrap();
        let Some(vm) = o.get(scope, mk.into()) else {
            return;
        };
        if !vm.is_undefined() {
            let p = format!(
                "{PRE}: Failed to read the 'message' property from 'SpeechRecognitionErrorEventInit'"
            );
            let Some(s) = dom_string(scope, vm, &p) else {
                return;
            };
            msg_s = s;
        }
    }
    let vals = v8::Array::new(scope, 2);
    vals.set_index(scope, 0, v8::String::new(scope, &err_s).unwrap().into());
    vals.set_index(scope, 1, v8::String::new(scope, &msg_s).unwrap().into());
    wm_set(scope, wm, ev, vals.into());
    rv.set(ev);
}

pub(super) unsafe extern "C" fn cb_sree_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(vals) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if let Some(v) = vals.get_index(scope, idx) {
        rv.set(v);
    }
}

pub(super) unsafe extern "C" fn cb_sre_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    const PRE: &str = "Failed to construct 'SpeechRecognitionEvent'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(t) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let Some(opt) = parse_optional_dict(scope, args.get(1), "SpeechRecognitionEventInit", PRE)
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let tv: Local<v8::Value> = v8::String::new(scope, &t).unwrap().into();
    let ev = if let Some(io) = opt {
        reflect_construct(scope, global, "Event", &[tv, io.into()], args.new_target())
    } else {
        reflect_construct(scope, global, "Event", &[tv], args.new_target())
    };
    let Some(ev) = ev else { return };

    let mut result_index = 0.0_f64;
    if let Some(o) = opt {
        let ik = v8::String::new(scope, "resultIndex").unwrap();
        let Some(vi) = o.get(scope, ik.into()) else {
            return;
        };
        if !vi.is_undefined() {
            let p = format!(
                "{PRE}: Failed to read the 'resultIndex' property from 'SpeechRecognitionEventInit'"
            );
            let Some(n) = unsigned_long(scope, vi, &p) else {
                return;
            };
            result_index = n;
        }
        let rk = v8::String::new(scope, "results").unwrap();
        let Some(vr) = o.get(scope, rk.into()) else {
            return;
        };
        if !vr.is_null_or_undefined() {
            let p = format!(
                "{PRE}: Failed to read the 'results' property from 'SpeechRecognitionEventInit'"
            );
            fail(
                scope,
                "Failed to convert value to 'SpeechRecognitionResultList'.",
                Some(&p),
            );
            return;
        }
    }
    let vals = v8::Array::new(scope, 2);
    vals.set_index(scope, 0, v8::Number::new(scope, result_index).into());
    vals.set_index(scope, 1, v8::null(scope).into());
    wm_set(scope, wm, ev, vals.into());
    rv.set(ev);
}

pub(super) unsafe extern "C" fn cb_sre_get(info: *const FunctionCallbackInfo) {
    cb_sree_get(info);
}

// ---------------------------------------------------------------------------
// ClipboardChangeEvent
// ---------------------------------------------------------------------------

pub(super) unsafe extern "C" fn cb_cce_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    const PRE: &str = "Failed to construct 'ClipboardChangeEvent'";
    if !require_new(scope, &args, PRE) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(opt) = parse_optional_dict(scope, args.get(0), "ClipboardChangeEventInit", PRE) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let mut types: Vec<String> = Vec::new();
    let mut change_id: Local<v8::Value> = v8::BigInt::new_from_i64(scope, 0).into();

    if let Some(o) = opt {
        let tk = v8::String::new(scope, "types").unwrap();
        let Some(vt) = o.get(scope, tk.into()) else {
            return;
        };
        if !vt.is_undefined() {
            let tp = format!(
                "{PRE}: Failed to read the 'types' property from 'ClipboardChangeEventInit'"
            );
            let Some(items) = sequence(scope, vt, &tp) else {
                return;
            };
            for item in items {
                let Some(s) = dom_string(scope, item, &tp) else {
                    return;
                };
                types.push(s);
            }
        }
        let ck = v8::String::new(scope, "changeId").unwrap();
        let Some(vc) = o.get(scope, ck.into()) else {
            return;
        };
        if !vc.is_undefined() {
            let cp = format!(
                "{PRE}: Failed to read the 'changeId' property from 'ClipboardChangeEventInit'"
            );
            if vc.is_number() {
                let s = vc
                    .to_string(scope)
                    .map(|x| x.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                fail(scope, &format!("Cannot convert {s} to a BigInt"), Some(&cp));
                return;
            }
            let bk = v8::String::new(scope, "BigInt").unwrap();
            let Some(bi_fn) = global
                .get(scope, bk.into())
                .and_then(|x| Local::<v8::Function>::try_from(x).ok())
            else {
                return;
            };
            let converted = {
                v8::tc_scope!(let tc, scope);
                match bi_fn.call(tc, global.into(), &[vc]) {
                    Some(b) => Ok(b),
                    None => Err(tc.exception()),
                }
            };
            match converted {
                Ok(b) => change_id = b,
                Err(Some(exc)) => {
                    let is_std = exc.is_native_error();
                    if is_std {
                        let vs = vc
                            .to_string(scope)
                            .map(|x| x.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        fail(
                            scope,
                            &format!("Cannot convert {vs} to a BigInt"),
                            Some(&cp),
                        );
                    } else {
                        scope.throw_exception(exc);
                    }
                    return;
                }
                Err(None) => return,
            }
        }
    }

    let ev_name: Local<v8::Value> = v8::String::new(scope, "clipboardchange").unwrap().into();
    let init_obj: Local<v8::Value> = opt
        .map(Into::into)
        .unwrap_or_else(|| v8::Object::new(scope).into());
    let Some(ev) = reflect_construct(
        scope,
        global,
        "Event",
        &[ev_name, init_obj],
        args.new_target(),
    ) else {
        return;
    };
    let types_arr = v8::Array::new(scope, types.len() as i32);
    for (i, s) in types.iter().enumerate() {
        types_arr.set_index(scope, i as u32, v8::String::new(scope, s).unwrap().into());
    }
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, types_arr.into());
    pair.set_index(scope, 1, change_id);
    wm_set(scope, wm, ev, pair.into());
    rv.set(ev);
}

pub(super) unsafe extern "C" fn cb_cce_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(pair) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if idx == 0 {
        let Some(src) = pair
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            return;
        };
        let copy = v8::Array::new(scope, src.length() as i32);
        for i in 0..src.length() {
            if let Some(el) = src.get_index(scope, i) {
                copy.set_index(scope, i, el);
            }
        }
        let global = scope.get_current_context().global(scope);
        let ok = v8::String::new(scope, "Object").unwrap();
        let frozen = global
            .get(scope, ok.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| call_method(scope, o, "freeze", &[copy.into()]))
            .unwrap_or_else(|| copy.into());
        rv.set(frozen);
    } else if let Some(id) = pair.get_index(scope, 1) {
        rv.set(id);
    }
}
