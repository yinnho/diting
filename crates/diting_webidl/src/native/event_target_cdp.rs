//! CDP `DOMDebugger.getEventListeners` introspection, Blink `EventListenerMap`
//! registration order tracking, `on*` IDL property synchronization, and
//! `DOMDebugger` EventListener breakpoint pre-invocation hook.
//!
//! Split out of `event_target.rs` so both modules remain well under the
//! 1500-line production file ceiling while preserving `external_refs()` slot
//! indices identically.

use v8::Local;

use super::event_target::listeners::{self, EventTypeRef};
use super::event_target::{current_iso_world, receiver, s};

#[inline]
fn fast_current_incumbent<'a>(scope: &mut v8::PinScope<'a, '_>) -> Local<'a, v8::Value> {
    let cont = scope.get_continuation_preserved_embedder_data();
    if !crate::dom_wrapper::has_child_iframes(scope) && cont.is_null_or_undefined() {
        return v8::undefined(scope).into();
    }
    let global = scope.get_current_context().global(scope);
    if cont.is_object() && !cont.is_null() && !cont.strict_equals(global.into()) {
        return cont;
    }
    let pk = crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#g:incumbentWindow");
    global
        .get_private(scope, pk)
        .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(global.into()))
        .unwrap_or_else(|| v8::undefined(scope).into())
}

#[inline]
fn map_legacy_webkit_on_name(ev_name: &str) -> &str {
    match ev_name {
        "webkitanimationend" => "webkitAnimationEnd",
        "webkitanimationiteration" => "webkitAnimationIteration",
        "webkitanimationstart" => "webkitAnimationStart",
        "webkittransitionend" => "webkitTransitionEnd",
        _ => ev_name,
    }
}

pub(crate) fn has_any_listeners<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Object>,
) -> bool {
    let Some(target) = receiver(scope, this.into()) else {
        return false;
    };
    listeners::get_store(scope, target).is_some_and(|st| st.total_live() > 0)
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
    let Some(st) = listeners::get_store(scope, target) else {
        return false;
    };
    let Some(bucket) = st.find_bucket(EventTypeRef::Utf8(event_type)) else {
        return false;
    };
    if bucket.live_count() == 0 {
        return false;
    }
    let mut found = false;
    bucket.for_each_entry(|e| {
        if found || e.is_removed() {
            return;
        }
        if let Some(cb) = e.cb(scope)
            && !is_internal_listener(scope, cb)
        {
            found = true;
        }
    });
    found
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
    let inc = if stored.is_function() {
        fast_current_incumbent(scope)
    } else {
        v8::undefined(scope).into()
    };
    let iso_world = if stored.is_function() {
        current_iso_world(scope)
    } else {
        0
    };
    listeners::sync_on_handler(scope, target, ev_name, stored, inc, iso_world);
}

/// Fused incumbent-stamping + Oilpan `F_ON_PROP` sync for `cb_on_set`:
/// computes `current_incumbent` ONCE (instead of twice), stamps `diting#incumbent`
/// on `stored` only when a non-undefined incumbent exists, and skips Oilpan work
/// completely when re-assigning the exact same function with default incumbent
/// and world 0.
pub(crate) fn sync_on_handler_and_stamp<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Object>,
    ev_name: &str,
    stored: Local<'a, v8::Value>,
    already_same_fn: bool,
) {
    let mapped = map_legacy_webkit_on_name(ev_name);
    let inc = fast_current_incumbent(scope);
    let has_inc = !inc.is_undefined();
    let iso_world = current_iso_world(scope);
    if already_same_fn && !has_inc && iso_world == 0 {
        return;
    }
    if has_inc && let Ok(ho) = Local::<v8::Object>::try_from(stored) {
        let pk = crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#incumbent");
        ho.set_private(scope, pk, inc);
        let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
            st.has_stamped_incumbent.set(true);
        });
    }
    let Some(target) = receiver(scope, this.into()) else {
        return;
    };
    listeners::sync_on_handler(scope, target, mapped, stored, inc, iso_world);
}

/// Fast Oilpan `F_ON_PROP` clear for `cb_on_set` when assigning `null` /
/// non-function: skips incumbent/iso-world lookups entirely and returns
/// immediately when `target` has no Oilpan listener store attached.
pub(crate) fn clear_on_handler_if_present<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    this: Local<'a, v8::Object>,
    ev_name: &str,
) {
    let Some(target) = receiver(scope, this.into()) else {
        return;
    };
    if listeners::get_store(scope, target).is_none() {
        return;
    }
    let mapped = map_legacy_webkit_on_name(ev_name);
    let nl: Local<v8::Value> = v8::null(scope).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    listeners::sync_on_handler(scope, target, mapped, nl, undef, 0);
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
    let Some(st) = listeners::get_store(scope, target) else {
        rv.set(out.into());
        return;
    };
    if st.total_live() == 0 {
        rv.set(out.into());
        return;
    }
    let ordered_buckets = st.ordered_live_buckets();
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
        for &bucket in &ordered_buckets {
            let mut ty_val_cache: Option<Local<v8::Value>> = None;
            bucket.for_each_entry(|ent| {
                if ent.is_removed() || ent.is_capture() != want_cap {
                    return;
                }
                if !pierce && ent.iso_world() != 0 {
                    return;
                }
                let Some(mut orig_cb) = ent.cb(scope) else {
                    return;
                };
                if is_internal_listener(scope, orig_cb) {
                    return;
                }
                if let Ok(cb_obj) = Local::<v8::Object>::try_from(orig_cb)
                    && cb_obj.has_own_property(scope, k_unw.into()) == Some(true)
                    && let Some(inner) = cb_obj.get(scope, k_unw.into())
                    && inner.is_object()
                {
                    orig_cb = inner;
                }
                if is_internal_listener(scope, orig_cb) {
                    return;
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
                let ty_val = *ty_val_cache
                    .get_or_insert_with(|| bucket.ty_v8_string(scope).into());
                let obj = v8::Object::new(scope);
                obj.set(scope, k_type.into(), ty_val);
                let v_cap = v8::Boolean::new(scope, want_cap);
                let v_pas = v8::Boolean::new(scope, ent.is_passive());
                let v_once = v8::Boolean::new(scope, ent.is_once());
                let v_sid = s(scope, &sid_str);
                let v_line = v8::Integer::new(scope, line_num);
                let v_col = v8::Integer::new(scope, col_num);
                let v_onp = v8::Boolean::new(scope, ent.is_on_prop());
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
            });
        }
    }
    rv.set(out.into());
});
