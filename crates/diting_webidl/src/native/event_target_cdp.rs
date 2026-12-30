//! CDP `DOMDebugger.getEventListeners` introspection, Blink `EventListenerMap`
//! registration order tracking, `on*` IDL property synchronization, and
//! `DOMDebugger` EventListener breakpoint pre-invocation hook.
//!
//! Split out of `event_target.rs` so both modules remain well under the
//! 1500-line production file ceiling while preserving `external_refs()` slot
//! indices identically.

use v8::Local;

use super::event_target::{
    E_CAPTURE, E_CB, E_ON_PROP, E_ONCE, E_PASSIVE, E_REMOVED, E_WORLD, current_incumbent,
    current_iso_world, flag, list, private, receiver, s, store,
};

pub(super) fn order_map<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    create: bool,
) -> Option<Local<'a, v8::Map>> {
    let key = private(scope, "diting#et-order");
    if let Some(m) = target
        .get_private(scope, key)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        return Some(m);
    }
    if !create {
        return None;
    }
    let m = v8::Map::new(scope);
    target.set_private(scope, key, m.into());
    Some(m)
}

pub(crate) fn has_any_listeners<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Object>,
) -> bool {
    let Some(target) = receiver(scope, this.into()) else {
        return false;
    };
    order_map(scope, target, false).is_some_and(|m| m.size() > 0)
}

/// True when `this` currently has at least one non-removed, non-internal
/// native `EventTarget` listener registered for `event_type` (e.g. `"click"`).
pub(crate) fn has_event_listener(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    event_type: &str,
) -> bool {
    let this = Local::new(scope, this);
    let Some(target) = receiver(scope, this.into()) else {
        return false;
    };
    let Some(st) = store(scope, target, false) else {
        return false;
    };
    let ty = s(scope, event_type);
    let Some(l) = list(scope, st, ty, false) else {
        return false;
    };
    for i in 0..l.length() {
        let Some(e) = l
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        if flag(scope, e, E_REMOVED) {
            continue;
        }
        if let Some(cb) = e.get_index(scope, E_CB)
            && !is_internal_listener(scope, cb)
        {
            return true;
        }
    }
    false
}

pub(crate) fn sync_on_handler_listener<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Object>,
    ev_name: &str,
    stored: Local<'a, v8::Value>,
) {
    let Some(target) = receiver(scope, this.into()) else {
        return;
    };
    let ty = s(scope, ev_name);
    if stored.is_function() {
        let Some(st) = store(scope, target, true) else {
            return;
        };
        let Some(l) = list(scope, st, ty, true) else {
            return;
        };
        let iso_world = current_iso_world(scope);
        let world = v8::Integer::new(scope, iso_world);
        for i in 0..l.length() {
            if let Some(e) = l
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                && flag(scope, e, E_ON_PROP)
                && !flag(scope, e, E_REMOVED)
            {
                e.set_index(scope, E_CB, stored);
                e.set_index(scope, E_WORLD, world.into());
                return;
            }
        }
        if let Some(om) = order_map(scope, target, true)
            && !om.has(scope, ty.into()).unwrap_or(false)
        {
            let tv = v8::Boolean::new(scope, true);
            let _ = om.set(scope, ty.into(), tv.into());
        }
        let f = v8::Boolean::new(scope, false);
        let t = v8::Boolean::new(scope, true);
        let inc = current_incumbent(scope);
        let entry = v8::Array::new_with_elements(
            scope,
            &[
                stored,
                f.into(),
                f.into(),
                f.into(),
                f.into(),
                inc,
                world.into(),
                t.into(),
            ],
        );
        let n = l.length();
        l.set_index(scope, n, entry.into());
    } else {
        let Some(st) = store(scope, target, false) else {
            return;
        };
        let Some(l) = list(scope, st, ty, false) else {
            return;
        };
        let keep = v8::Array::new(scope, 0);
        let mut n = 0;
        let mut removed_any = false;
        for i in 0..l.length() {
            let Some(x) = l.get_index(scope, i) else {
                continue;
            };
            if let Ok(e) = Local::<v8::Array>::try_from(x)
                && flag(scope, e, E_ON_PROP)
            {
                let t = v8::Boolean::new(scope, true);
                e.set_index(scope, E_REMOVED, t.into());
                removed_any = true;
                continue;
            }
            keep.set_index(scope, n, x);
            n += 1;
        }
        if removed_any {
            if n == 0 {
                let _ = st.delete(scope, ty.into());
                if let Some(om) = order_map(scope, target, false) {
                    let _ = om.delete(scope, ty.into());
                }
            } else {
                st.set(scope, ty.into(), keep.into());
            }
        }
    }
}

fn is_internal_listener<'a>(scope: &mut v8::PinScope<'a, '_>, cb: Local<'a, v8::Value>) -> bool {
    let Ok(obj) = Local::<v8::Object>::try_from(cb) else {
        return false;
    };
    let k = s(scope, "__diting_internal_listener");
    obj.has_own_property(scope, k.into()) == Some(true)
        && obj.get(scope, k.into()).is_some_and(|v| v.is_true())
}

pub(super) fn maybe_pause_event_listener<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    target: Local<'a, v8::Object>,
    ty: Local<'a, v8::String>,
    cb: Local<'a, v8::Value>,
) {
    if crate::realm_state::with_active_realm_ref(scope, |st| !st.has_before_event_listener.get())
        .unwrap_or(false)
    {
        return;
    }
    if is_internal_listener(scope, cb) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(hook) =
        crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:beforeEventListener")
            .filter(|v| v.is_function())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let u = v8::undefined(scope);
    let _ = hook.call(scope, u.into(), &[target.into(), ty.into()]);
}

crate::webidl::core::v8_util::webidl_cb!(pub(super) fn get_listeners(scope, args, mut rv) {
    let out = v8::Array::new(scope, 0);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(out.into());
        return;
    };
    let pierce = args.get(1).boolean_value(scope);
    let Some(st) = store(scope, target, false) else {
        rv.set(out.into());
        return;
    };
    let mut ordered_types: Vec<Local<v8::Value>> = Vec::new();
    if let Some(om) = order_map(scope, target, false) {
        let flat = om.as_array(scope);
        let mut k = 0u32;
        while k < flat.length() {
            if let Some(tv) = flat.get_index(scope, k) {
                ordered_types.push(tv);
            }
            k += 2;
        }
    } else if let Some(names) = st.get_own_property_names(scope, Default::default()) {
        for i in 0..names.length() {
            if let Some(tv) = names.get_index(scope, i) {
                ordered_types.push(tv);
            }
        }
    }
    let mut idx = 0u32;
    let k_type = s(scope, "type");
    let k_cap = s(scope, "useCapture");
    let k_pas = s(scope, "passive");
    let k_once = s(scope, "once");
    let k_sid = s(scope, "scriptId");
    let k_line = s(scope, "lineNumber");
    let k_col = s(scope, "columnNumber");
    let k_hdl = s(scope, "handler");
    let k_orig = s(scope, "originalHandler");
    let k_onp = s(scope, "onProp");
    let k_he = s(scope, "handleEvent");
    let k_unw = s(scope, "__diting_orig_listener");
    for want_cap in [true, false] {
        for &ty_val in &ordered_types {
            let Some(arr) = st
                .get(scope, ty_val)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                continue;
            };
            for j in 0..arr.length() {
                let Some(ent) = arr
                    .get_index(scope, j)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                else {
                    continue;
                };
                if flag(scope, ent, E_REMOVED) || flag(scope, ent, E_CAPTURE) != want_cap {
                    continue;
                }
                let world_id = ent
                    .get_index(scope, E_WORLD)
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if !pierce && world_id != 0 {
                    continue;
                }
                let Some(mut orig_cb) = ent.get_index(scope, E_CB) else {
                    continue;
                };
                if is_internal_listener(scope, orig_cb) {
                    continue;
                }
                if let Ok(cb_obj) = Local::<v8::Object>::try_from(orig_cb)
                    && cb_obj.has_own_property(scope, k_unw.into()) == Some(true)
                        && let Some(inner) = cb_obj.get(scope, k_unw.into())
                            && inner.is_object() {
                                orig_cb = inner;
                            }
                if is_internal_listener(scope, orig_cb) {
                    continue;
                }
                let (eff_val, eff_fn): (Local<v8::Value>, Option<Local<v8::Function>>) =
                    if let Ok(f) = Local::<v8::Function>::try_from(orig_cb) {
                        (orig_cb, Some(f))
                    } else if let Ok(o) = Local::<v8::Object>::try_from(orig_cb) {
                        v8::tc_scope!(let tc, scope);
                        let hf = o
                            .get(tc, k_he.into())
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                        }
                        match hf {
                            Some(f) => (f.into(), Some(f)),
                            None => (orig_cb, None),
                        }
                    } else {
                        (orig_cb, None)
                    };
                let sid_num = eff_fn.map(|f| f.script_id()).unwrap_or(0);
                let sid_str = if sid_num > 0 {
                    sid_num.to_string()
                } else {
                    "0".to_string()
                };
                let line_num = eff_fn.and_then(|f| f.get_script_line_number()).unwrap_or(0) as i32;
                let col_num = eff_fn
                    .and_then(|f| f.get_script_column_number())
                    .unwrap_or(0) as i32;
                let obj = v8::Object::new(scope);
                obj.set(scope, k_type.into(), ty_val);
                let is_pas = flag(scope, ent, E_PASSIVE);
                let is_once = flag(scope, ent, E_ONCE);
                let is_onp = flag(scope, ent, E_ON_PROP);
                let v_cap = v8::Boolean::new(scope, want_cap);
                let v_pas = v8::Boolean::new(scope, is_pas);
                let v_once = v8::Boolean::new(scope, is_once);
                let v_sid = s(scope, &sid_str);
                let v_line = v8::Integer::new(scope, line_num);
                let v_col = v8::Integer::new(scope, col_num);
                let v_onp = v8::Boolean::new(scope, is_onp);
                obj.set(scope, k_cap.into(), v_cap.into());
                obj.set(scope, k_pas.into(), v_pas.into());
                obj.set(scope, k_once.into(), v_once.into());
                obj.set(scope, k_sid.into(), v_sid.into());
                obj.set(scope, k_line.into(), v_line.into());
                obj.set(scope, k_col.into(), v_col.into());
                obj.set(scope, k_hdl.into(), eff_val);
                obj.set(scope, k_orig.into(), orig_cb);
                obj.set(scope, k_onp.into(), v_onp.into());
                out.set_index(scope, idx, obj.into());
                idx += 1;
            }
        }
    }
    rv.set(out.into());
});
