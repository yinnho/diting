//! Native WebIDL Speech supporting types & `ClipboardChangeEvent` (Phase C3b).

use super::convert::{
    dom_string, fail, float, illegal_invocation, sequence, unsigned_long, usv_string,
};
use super::finalize_window::{read_patch_slot, wm_get, wm_set};
use super::value_families::{
    call_method, parse_optional_dict, reflect_construct, require_args, require_new,
};
use v8::{FunctionCallbackInfo, Local, PropertyAttribute};

fn abs_url_fallback(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    raw: &str,
) -> String {
    let dk = istr(scope, b"document");
    let base: Option<Local<v8::Value>> =
        global
            .get(scope, dk.into())
            .and_then(as_obj)
            .and_then(|doc| {
                let bk = istr(scope, b"baseURI");
                let uk = istr(scope, b"URL");
                if let Some(bv) = doc.get(scope, bk.into()) {
                    if bv.boolean_value(scope) {
                        return Some(bv);
                    }
                }
                doc.get(scope, uk.into())
            });
    let uk = istr(scope, b"URL");
    let Some(url_ctor) = global.get(scope, uk.into()).and_then(as_fn) else {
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
    let hk = istr(tc, b"href");
    u.get(tc, hk.into())
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_else(|| raw.to_string())
}

pub(super) use super::v8_util::rejected_promise;
use super::v8_util::{as_arr, as_fn, as_obj, idx_arr, idx_obj, idx_u32, istr, webidl_cb};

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

webidl_cb!(pub(super) fn cb_sg_ctor(scope, args, mut rv) {
    const PRE: &str = "Failed to construct 'SpeechGrammar'";
    if !require_new(scope, &args, PRE) {
        return;
    }
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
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
});

webidl_cb!(pub(super) fn cb_sg_src_get(scope, args, mut rv) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    if let Some(v) = st.get_index(scope, 0) {
        rv.set(v);
    }
});

webidl_cb!(pub(super) fn cb_sg_src_set(scope, args) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_arr) else {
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
});

webidl_cb!(pub(super) fn cb_sg_weight_get(scope, args, mut rv) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    if let Some(v) = st.get_index(scope, 1) {
        rv.set(v);
    }
});

webidl_cb!(pub(super) fn cb_sg_weight_set(scope, args) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = wm_get(scope, wm, args.this().into()).and_then(as_arr) else {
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
});

webidl_cb!(pub(super) fn cb_sgl_ctor(scope, args, mut rv) {
    const PRE: &str = "Failed to construct 'SpeechGrammarList'";
    if !require_new(scope, &args, PRE) {
        return;
    }
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(obj) = reflect_construct(scope, global, "Object", &[], args.new_target()) else {
        return;
    };
    let empty: Local<v8::Value> = v8::Array::new(scope, 0).into();
    wm_set(scope, wm, obj, empty);
    rv.set(obj);
});

webidl_cb!(pub(super) fn cb_sgl_len_get(scope, args, mut rv) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(items) = wm_get(scope, wm, args.this().into()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    rv.set(v8::Integer::new_from_unsigned(scope, items.length()).into());
});

fn push_grammar_item(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    list_obj: Local<v8::Object>,
    items: Local<v8::Array>,
    grammar_wm: Local<v8::Object>,
    src: &str,
    weight: f32,
) {
    let gk = istr(scope, b"SpeechGrammar");
    let Some(g_ctor) = global.get(scope, gk.into()).and_then(as_fn) else {
        return;
    };
    let Some(g) = g_ctor.new_instance(scope, &[]) else {
        return;
    };
    if let Some(st) = wm_get(scope, grammar_wm, g.into()).and_then(as_arr) {
        st.set_index(scope, 0, v8::String::new(scope, src).unwrap().into());
        st.set_index(scope, 1, v8::Number::new(scope, f64::from(weight)).into());
    }
    let idx = items.length();
    let idx_k = v8::String::new(scope, &idx.to_string()).unwrap();
    let _ =
        list_obj.define_own_property(scope, idx_k.into(), g.into(), PropertyAttribute::READ_ONLY);
    items.set_index(scope, idx, g.into());
}

webidl_cb!(pub(super) fn cb_sgl_add_str(scope, args) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let (Some(list_wm), Some(grammar_wm)) = (idx_obj(scope, data, 0), idx_obj(scope, data, 1))
    else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(items) = wm_get(scope, list_wm, this.into()).and_then(as_arr) else {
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
    let ek = istr(scope, b"encodeURIComponent");
    let encoded = global
        .get(scope, ek.into())
        .and_then(as_fn)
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
});

webidl_cb!(pub(super) fn cb_sgl_add_uri(scope, args) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let (Some(list_wm), Some(grammar_wm)) = (idx_obj(scope, data, 0), idx_obj(scope, data, 1))
    else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(items) = wm_get(scope, list_wm, this.into()).and_then(as_arr) else {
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
});

webidl_cb!(pub(super) fn cb_sgl_item(scope, args, mut rv) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(items) = wm_get(scope, wm, args.this().into()).and_then(as_arr) else {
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
});

// ---------------------------------------------------------------------------
// SpeechRecognitionErrorEvent & SpeechRecognitionEvent
// ---------------------------------------------------------------------------

webidl_cb!(pub(super) fn cb_sree_ctor(scope, args, mut rv) {
    const PRE: &str = "Failed to construct 'SpeechRecognitionErrorEvent'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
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
        let ek = istr(scope, b"error");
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
        let mk = istr(scope, b"message");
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
});

webidl_cb!(pub(super) fn cb_sree_get(scope, args, mut rv) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = idx_obj(scope, data, 0) else {
        illegal_invocation(scope);
        return;
    };
    let idx = idx_u32(scope, data, 1).unwrap_or(0);
    let Some(vals) = wm_get(scope, wm, args.this().into()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    if let Some(v) = vals.get_index(scope, idx) {
        rv.set(v);
    }
});

webidl_cb!(pub(super) fn cb_sre_ctor(scope, args, mut rv) {
    const PRE: &str = "Failed to construct 'SpeechRecognitionEvent'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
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
        let ik = istr(scope, b"resultIndex");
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
        let rk = istr(scope, b"results");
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
});

pub(super) unsafe extern "C" fn cb_sre_get(info: *const FunctionCallbackInfo) {
    cb_sree_get(info);
}

// ---------------------------------------------------------------------------
// ClipboardChangeEvent
// ---------------------------------------------------------------------------

webidl_cb!(pub(super) fn cb_cce_ctor(scope, args, mut rv) {
    const PRE: &str = "Failed to construct 'ClipboardChangeEvent'";
    if !require_new(scope, &args, PRE) {
        return;
    }
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        return;
    };
    let Some(opt) = parse_optional_dict(scope, args.get(0), "ClipboardChangeEventInit", PRE) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let mut types: Vec<String> = Vec::new();
    let mut change_id: Local<v8::Value> = v8::BigInt::new_from_i64(scope, 0).into();

    if let Some(o) = opt {
        let tk = istr(scope, b"types");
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
        let ck = istr(scope, b"changeId");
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
            let bk = istr(scope, b"BigInt");
            let Some(bi_fn) = global.get(scope, bk.into()).and_then(as_fn) else {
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

    let ev_name: Local<v8::Value> = istr(scope, b"clipboardchange").into();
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
});

webidl_cb!(pub(super) fn cb_cce_get(scope, args, mut rv) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = idx_obj(scope, data, 0) else {
        illegal_invocation(scope);
        return;
    };
    let idx = idx_u32(scope, data, 1).unwrap_or(0);
    let Some(pair) = wm_get(scope, wm, args.this().into()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    if idx == 0 {
        let Some(src) = idx_arr(scope, pair, 0) else {
            return;
        };
        let copy = v8::Array::new(scope, src.length() as i32);
        for i in 0..src.length() {
            if let Some(el) = src.get_index(scope, i) {
                copy.set_index(scope, i, el);
            }
        }
        let global = scope.get_current_context().global(scope);
        let ok = istr(scope, b"Object");
        let frozen = global
            .get(scope, ok.into())
            .and_then(as_obj)
            .and_then(|o| call_method(scope, o, "freeze", &[copy.into()]))
            .unwrap_or_else(|| copy.into());
        rv.set(frozen);
    } else if let Some(id) = pair.get_index(scope, 1) {
        rv.set(id);
    }
});
