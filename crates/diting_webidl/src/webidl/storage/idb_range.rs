//! Native `IDBKeyRange`, `IDBRecord`, structured-clone/event helpers,
//! `localStorage` schema persistence, and cross-connection open/park/drain.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_map, as_obj, as_str, idx_arr, idx_bool, idx_f64, idx_obj, priv_get_obj,
    prop_arr, prop_bool, prop_f64, prop_fn, prop_i32, prop_map, prop_obj, prop_str_lossy,
    set_prop_f64, set_prop_i32, webidl_cb,
};
use v8::{Local, PropertyAttribute};

use super::idb_keys::{
    cb_idb_illegal_ctor, def_pub_method, idb_argc, idb_brand, idb_clone_key, idb_cmp, idb_get_obj,
    idb_has, idb_set, idb_st, idb_valid_key_checked, mint_proto_obj, throw_idb_ex, IDB_KEYERR,
    MAP_REGISTRY, WM_KR, WM_RC,
};
use crate::webidl::core::value_families::{build_iface, seal_iface};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{alloc_patch_slot, make_native_fn, RawCb};
use crate::webidl::media::audio_nodes::def_acc_on;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_kr_lower, cb_kr_upper, cb_kr_lower_open, cb_kr_upper_open, cb_kr_includes, cb_kr_only,
    cb_kr_lower_bound, cb_kr_upper_bound, cb_kr_bound, cb_rc_get, cb_idb_drain_mt,
);

// ============================================================================
// IDBKeyRange & IDBRecord
// ============================================================================

#[allow(clippy::too_many_arguments)] // IDBKeyRange internal record captures lower/upper bounds + open/present flags
pub(crate) fn idb_new_range<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    lo: Local<'_, v8::Value>,
    hi: Local<'_, v8::Value>,
    lo_open: bool,
    hi_open: bool,
    has_lo: bool,
    has_hi: bool,
) -> Option<Local<'s, v8::Object>> {
    let r = mint_proto_obj(scope, global, "IDBKeyRange")?;
    let s = v8::Object::new(scope);
    set_prop(scope, s, "lo", lo);
    set_prop(scope, s, "hi", hi);
    let lo_b = v8::Boolean::new(scope, lo_open);
    let hi_b = v8::Boolean::new(scope, hi_open);
    let hlo_b = v8::Boolean::new(scope, has_lo);
    let hhi_b = v8::Boolean::new(scope, has_hi);
    set_prop(scope, s, "loOpen", lo_b.into());
    set_prop(scope, s, "hiOpen", hi_b.into());
    set_prop(scope, s, "hasLo", hlo_b.into());
    set_prop(scope, s, "hasHi", hhi_b.into());
    idb_set(scope, WM_KR, r, s.into());
    Some(r)
}

pub(crate) fn idb_in_range(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    r_opt: Option<Local<'_, v8::Object>>,
    k: Local<'_, v8::Value>,
) -> bool {
    let Some(r) = r_opt else {
        return true;
    };
    let Some(s) = idb_get_obj(scope, WM_KR, r.into()) else {
        return true;
    };
    if prop_bool(scope, s, "hasLo") {
        let lo = get_prop(scope, s, "lo").unwrap_or_else(|| v8::undefined(scope).into());
        let c = idb_cmp(scope, k, lo);
        let lo_open = prop_bool(scope, s, "loOpen");
        if c < 0 || (c == 0 && lo_open) {
            return false;
        }
    }
    if prop_bool(scope, s, "hasHi") {
        let hi = get_prop(scope, s, "hi").unwrap_or_else(|| v8::undefined(scope).into());
        let c = idb_cmp(scope, k, hi);
        let hi_open = prop_bool(scope, s, "hiOpen");
        if c > 0 || (c == 0 && hi_open) {
            return false;
        }
    }
    true
}

pub(crate) fn idb_to_range<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    q: Local<'s, v8::Value>,
    meth: &str,
    iface: &str,
    strict: bool,
) -> Result<Option<Local<'s, v8::Object>>, ()> {
    if q.is_null_or_undefined() {
        if strict {
            throw_idb_ex(scope, global, "DataError", meth, iface, IDB_KEYERR);
            return Err(());
        }
        return Ok(None);
    }
    if let Some(qo) = as_obj(q) {
        if idb_has(scope, WM_KR, qo.into()) {
            return Ok(Some(qo));
        }
    }
    let mut seen = Vec::new();
    match idb_valid_key_checked(scope, q, &mut seen) {
        Ok(true) => {}
        Ok(false) => {
            throw_idb_ex(scope, global, "DataError", meth, iface, IDB_KEYERR);
            return Err(());
        }
        Err(()) => return Err(()),
    }
    let k = idb_clone_key(scope, q);
    Ok(idb_new_range(scope, global, k, k, false, false, true, true))
}

webidl_cb!(fn cb_kr_lower(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_KR, args.this().into())?;
    if prop_bool(scope, s, "hasLo") {
        if let Some(lo) = get_prop(scope, s, "lo") {
            rv.set(idb_clone_key(scope, lo));
            return None;
        }
    }
    rv.set_undefined();
});

webidl_cb!(fn cb_kr_upper(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_KR, args.this().into())?;
    if prop_bool(scope, s, "hasHi") {
        if let Some(hi) = get_prop(scope, s, "hi") {
            rv.set(idb_clone_key(scope, hi));
            return None;
        }
    }
    rv.set_undefined();
});

webidl_cb!(fn cb_kr_lower_open(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_KR, args.this().into())?;
    rv.set_bool(prop_bool(scope, s, "loOpen"));
});

webidl_cb!(fn cb_kr_upper_open(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_KR, args.this().into())?;
    rv.set_bool(prop_bool(scope, s, "hiOpen"));
});

webidl_cb!(fn cb_kr_includes(scope, args, mut rv) {
    if !idb_argc(scope, args.length(), 1, "includes", "IDBKeyRange") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if idb_brand(scope, global, WM_KR, args.this().into()).is_none() {
        return;
    }
    let key = args.get(0);
    let mut seen = Vec::new();
    match idb_valid_key_checked(scope, key, &mut seen) {
        Ok(true) => {}
        Ok(false) => {
            throw_idb_ex(
                scope,
                global,
                "DataError",
                "includes",
                "IDBKeyRange",
                IDB_KEYERR,
            );
            return;
        }
        Err(()) => return,
    }
    rv.set_bool(idb_in_range(scope, global, Some(args.this()), key));
});

fn idb_rk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    k: Local<'s, v8::Value>,
    meth: &str,
) -> Option<Local<'s, v8::Value>> {
    let mut seen = Vec::new();
    match idb_valid_key_checked(scope, k, &mut seen) {
        Ok(true) => Some(idb_clone_key(scope, k)),
        Ok(false) => {
            throw_idb_ex(scope, global, "DataError", meth, "IDBKeyRange", IDB_KEYERR);
            None
        }
        Err(()) => None,
    }
}

webidl_cb!(fn cb_kr_only(scope, args, mut rv) -> Option<()> {
    if !idb_argc(scope, args.length(), 1, "only", "IDBKeyRange") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let k = idb_rk(scope, global, args.get(0), "only")?;
    rv_opt(&mut rv, idb_new_range(scope, global, k, k, false, false, true, true));
});

webidl_cb!(fn cb_kr_lower_bound(scope, args, mut rv) -> Option<()> {
    if !idb_argc(scope, args.length(), 1, "lowerBound", "IDBKeyRange") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let lo = idb_rk(scope, global, args.get(0), "lowerBound")?;
    let open = args.get(1).boolean_value(scope);
    let undef = v8::undefined(scope);
    rv_opt(&mut rv, idb_new_range(scope, global, lo, undef.into(), open, true, true, false));
});

webidl_cb!(fn cb_kr_upper_bound(scope, args, mut rv) -> Option<()> {
    if !idb_argc(scope, args.length(), 1, "upperBound", "IDBKeyRange") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let hi = idb_rk(scope, global, args.get(0), "upperBound")?;
    let open = args.get(1).boolean_value(scope);
    let undef = v8::undefined(scope);
    rv_opt(&mut rv, idb_new_range(scope, global, undef.into(), hi, true, open, false, true));
});

webidl_cb!(fn cb_kr_bound(scope, args, mut rv) -> Option<()> {
    if !idb_argc(scope, args.length(), 2, "bound", "IDBKeyRange") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let lo = idb_rk(scope, global, args.get(0), "bound")?;
    let hi = idb_rk(scope, global, args.get(1), "bound")?;
    let c = idb_cmp(scope, lo, hi);
    if c > 0 {
        throw_idb_ex(
            scope,
            global,
            "DataError",
            "bound",
            "IDBKeyRange",
            "The lower key is greater than the upper key.",
        );
        return None;
    }
    let lo_open = args.get(2).boolean_value(scope);
    let hi_open = args.get(3).boolean_value(scope);
    if c == 0 && (lo_open || hi_open) {
        throw_idb_ex(
            scope,
            global,
            "DataError",
            "bound",
            "IDBKeyRange",
            "The lower key and upper key are equal and one of the bounds is open.",
        );
        return None;
    }
    rv_opt(&mut rv, idb_new_range(scope, global, lo, hi, lo_open, hi_open, true, true));
});

pub(crate) fn idb_mk_record<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
    pk: Local<'_, v8::Value>,
    value: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let r = mint_proto_obj(scope, global, "IDBRecord")?;
    let s = v8::Object::new(scope);
    set_prop(scope, s, "key", key);
    set_prop(scope, s, "pk", pk);
    set_prop(scope, s, "value", value);
    idb_set(scope, WM_RC, r, s.into());
    Some(r)
}

webidl_cb!(fn cb_rc_get(scope, global, args, mut rv) -> Option<()> {
    let s = idb_brand(scope, global, WM_RC, args.this().into())?;
    let field = match args.data().int32_value(scope).unwrap_or(0) {
        0 => "key",
        1 => "pk",
        _ => "value",
    };
    rv_opt(&mut rv, get_prop(scope, s, field));
});

// ============================================================================
// Structured clone wrapper & EventTarget minting
// ============================================================================

fn find_uncloneable<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'s, v8::Value>,
    seen: &mut Vec<Local<'s, v8::Object>>,
) -> Option<Local<'s, v8::Value>> {
    if v.is_function() || v.is_symbol() {
        return Some(v);
    }
    if v.is_null_or_undefined() || !v.is_object() || seen.len() > 64 {
        return None;
    }
    let obj = as_obj(v)?;
    if seen.iter().any(|s| s.strict_equals(obj.into())) {
        return None;
    }
    seen.push(obj);
    let oc = prop_obj(scope, global, "Object")?;
    let keys = call_method(scope, oc, "keys", &[obj.into()]).and_then(as_arr)?;
    for i in 0..keys.length() {
        if let Some(k) = keys.get_index(scope, i) {
            if let Some(sub) = obj.get(scope, k) {
                if let Some(found) = find_uncloneable(scope, global, sub, seen) {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn contains_shared_array_buffer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
    seen: &mut Vec<Local<'s, v8::Object>>,
) -> bool {
    if val.is_shared_array_buffer() {
        return true;
    }
    if let Ok(vw) = Local::<v8::ArrayBufferView>::try_from(val) {
        if get_prop(scope, vw.into(), "buffer").is_some_and(|b| b.is_shared_array_buffer()) {
            return true;
        }
        return false;
    }
    let Some(obj) = as_obj(val) else {
        return false;
    };
    if seen.len() >= 64 || seen.iter().any(|s| s.strict_equals(obj.into())) {
        return false;
    }
    seen.push(obj);
    if let Some(m) = as_map(val) {
        let arr = m.as_array(scope);
        for i in 0..arr.length().min(1024) {
            if let Some(el) = arr.get_index(scope, i) {
                if contains_shared_array_buffer(scope, el, seen) {
                    return true;
                }
            }
        }
        return false;
    }
    if let Ok(set) = Local::<v8::Set>::try_from(val) {
        let arr = set.as_array(scope);
        for i in 0..arr.length().min(1024) {
            if let Some(el) = arr.get_index(scope, i) {
                if contains_shared_array_buffer(scope, el, seen) {
                    return true;
                }
            }
        }
        return false;
    }
    if let Some(keys) = obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
        for i in 0..keys.length().min(512) {
            if let Some(k) = keys.get_index(scope, i) {
                if let Some(sub) = obj.get(scope, k) {
                    if contains_shared_array_buffer(scope, sub, seen) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub(crate) fn idb_clone<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
    meth: &str,
    iface: &str,
) -> Option<Local<'s, v8::Value>> {
    let (cloned, caught): (Option<Local<'s, v8::Value>>, Option<Local<'s, v8::Value>>) = {
        v8::tc_scope!(let tc, scope);
        let r = call_global(tc, global, "structuredClone", &[val]);
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            (None, ex)
        } else {
            (r, None)
        }
    };
    if let Some(c) = cloned {
        // HTML StructuredSerializeForStorage: SharedArrayBuffer (and SAB-backed views)
        // can never be serialized for storage, even when crossOriginIsolated is true.
        // Inspect the clone (not `val`) so user getters on `val` execute only once.
        let mut sab_seen = Vec::new();
        if contains_shared_array_buffer(scope, c, &mut sab_seen) {
            throw_idb_ex(
                scope,
                global,
                "DataCloneError",
                meth,
                iface,
                "SharedArrayBuffer object could not be cloned for storage.",
            );
            return None;
        }
        return Some(c);
    }
    if let Some(ex) = caught {
        let is_data_clone = as_obj(ex)
            .and_then(|o| get_prop(scope, o, "name"))
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "DataCloneError");
        if !is_data_clone {
            scope.throw_exception(ex);
            return None;
        }
    }
    let mut seen = Vec::new();
    let bad = find_uncloneable(scope, global, val, &mut seen);
    let what = match bad {
        Some(b) if b.is_function() => prop_obj(scope, global, "Function")
            .and_then(|f| get_prop(scope, f, "prototype"))
            .and_then(as_obj)
            .and_then(|p| get_prop(scope, p, "toString"))
            .and_then(as_fn)
            .and_then(|ts| ts.call(scope, b, &[]))
            .map(|x| x.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "#<Function>".to_string()),
        Some(b) => b
            .to_detail_string(scope)
            .map(|x| x.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "#<Object>".to_string()),
        None => "#<Object>".to_string(),
    };
    throw_idb_ex(
        scope,
        global,
        "DataCloneError",
        meth,
        iface,
        &format!("{what} could not be cloned."),
    );
    None
}

pub(crate) fn mint_idb_et<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cls_name: &str,
) -> Option<Local<'s, v8::Object>> {
    let refl = prop_obj(scope, global, "Reflect")?;
    let et = get_prop(scope, global, "EventTarget")?;
    let cls = get_prop(scope, global, cls_name)?;
    let empty = v8::Array::new(scope, 0);
    call_method(scope, refl, "construct", &[et, empty.into(), cls]).and_then(as_obj)
}

pub(crate) fn idb_fire(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

pub(crate) fn idb_schedule_deactivate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    t: Local<'_, v8::Object>,
) {
    let pk = crate::webidl::core::v8_util::priv_key(scope, "diting#g:idbDeact");
    let arr = match global
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            let _ = global.set_private(scope, pk, a.into());
            a
        }
    };
    arr.set_index(scope, arr.length(), t.into());
}

pub(crate) fn idb_fire_in_tx(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
    tx_opt: Option<Local<'_, v8::Object>>,
    t_opt: Option<Local<'_, v8::Object>>,
) -> bool {
    if let Some(t) = t_opt {
        let depth = prop_i32(scope, t, "dispatchDepth").unwrap_or(0);
        set_prop_i32(scope, t, "dispatchDepth", depth + 1);
        if !prop_bool(scope, t, "done")
            && !prop_bool(scope, t, "aborted")
            && !prop_bool(scope, t, "committing")
        {
            crate::webidl::core::v8_util::set_prop_bool(scope, t, "active", true);
        }
    }
    let tap = priv_get_obj(scope, global, b"diting#g:etErrTap");
    if let Some(tp) = tap {
        let act = prop_i32(scope, tp, "active").unwrap_or(0);
        let av = v8::Integer::new(scope, act + 1);
        let nv = v8::null(scope);
        set_prop(scope, tp, "active", av.into());
        set_prop(scope, tp, "err", nv.into());
    }
    idb_fire(scope, target, ev);
    if let Some(t) = t_opt {
        let depth = (prop_i32(scope, t, "dispatchDepth").unwrap_or(1) - 1).max(0);
        set_prop_i32(scope, t, "dispatchDepth", depth);
        if depth == 0 {
            idb_schedule_deactivate(scope, global, t);
        }
    }
    let mut listener_threw = false;
    if let Some(tp) = tap {
        let act = prop_i32(scope, tp, "active").unwrap_or(1);
        set_prop_i32(scope, tp, "active", (act - 1).max(0));
        if get_prop(scope, tp, "err").is_some_and(|v| !v.is_null_or_undefined()) {
            let nv = v8::null(scope);
            set_prop(scope, tp, "err", nv.into());
            listener_threw = true;
            if let (Some(tx), Some(t)) = (tx_opt, t_opt) {
                let still_open = !prop_bool(scope, t, "aborted")
                    && !prop_bool(scope, t, "done")
                    && !prop_bool(scope, t, "committing");
                if still_open {
                    let abort_err = super::idb_keys::idb_err(
                        scope,
                        global,
                        "AbortError",
                        "The transaction was aborted due to an uncaught exception in an event listener.",
                    );
                    super::idb_tx::idb_abort(scope, global, tx, Some(abort_err));
                }
            }
        }
    }
    listener_threw
}

pub(crate) fn idb_new_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ty: &str,
    bubbles: bool,
    cancelable: bool,
) -> Option<Local<'s, v8::Object>> {
    let ctor = prop_fn(scope, global, "Event")?;
    let tv = v8_str(scope, ty);
    if !bubbles && !cancelable {
        return ctor.new_instance(scope, &[tv.into()]);
    }
    let init = v8::Object::new(scope);
    let bb = v8::Boolean::new(scope, bubbles);
    let cb = v8::Boolean::new(scope, cancelable);
    set_prop(scope, init, "bubbles", bb.into());
    set_prop(scope, init, "cancelable", cb.into());
    ctor.new_instance(scope, &[tv.into(), init.into()])
}

pub(crate) fn idb_err_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    idb_new_event(scope, global, "error", true, true)
}

pub(crate) fn enqueue_mt(scope: &mut v8::PinScope<'_, '_>, cb: RawCb, data: Local<'_, v8::Value>) {
    if let Some(f) = v8::Function::builder_raw(cb)
        .data(data)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        diting_runtime::vm::enqueue_current_microtask(scope, f);
    }
}

/// Queue an IndexedDB task on the event loop macrotask queue (unclamped
/// native `_mtQueue`, falling back to `setTimeout(cb, 0)` / microtask) per
/// W3C IndexedDB §2.7 so chained cursor/request steps do not hit HTML's 4ms
/// timer nesting clamp while still running as true macrotasks.
pub(crate) fn enqueue_task(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: RawCb,
    data: Local<'_, v8::Value>,
) {
    let Some(f) = v8::Function::builder_raw(cb)
        .data(data)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    else {
        return;
    };
    if let Some((slot_v, st, _sc)) =
        crate::webidl::perf::timer_belt::lookup_timer_belt(scope, global)
    {
        crate::webidl::perf::timer_wheel::run_as_macrotask(scope, global, slot_v, st, f.into());
        return;
    }
    let scheduled = prop_fn(scope, global, "setTimeout")
        .and_then(|st| {
            let zero = v8::Integer::new(scope, 0);
            st.call(scope, global.into(), &[f.into(), zero.into()])
        })
        .is_some();
    if !scheduled {
        diting_runtime::vm::enqueue_current_microtask(scope, f);
    }
}

// ============================================================================
// Schema records & cross-connection protocol
// ============================================================================

pub(crate) fn has_array_cycle<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    seen: &mut Vec<Local<'s, v8::Array>>,
) -> bool {
    let Some(arr) = as_arr(v) else {
        return false;
    };
    if seen.iter().any(|s| s.strict_equals(arr.into())) || seen.len() >= 64 {
        return true;
    }
    seen.push(arr);
    for i in 0..arr.length().min(1024) {
        if let Some(el) = arr.get_index(scope, i) {
            if has_array_cycle(scope, el, seen) {
                seen.pop();
                return true;
            }
        }
    }
    seen.pop();
    false
}

pub(crate) fn idb_new_store_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nv: Local<'_, v8::String>,
    key_path: Local<'_, v8::Value>,
    auto_inc: bool,
) -> Local<'s, v8::Object> {
    let sr = v8::Object::new(scope);
    let kp_v: Local<v8::Value> = if key_path.is_undefined() {
        v8::null(scope).into()
    } else {
        key_path
    };
    let ai_v = v8::Boolean::new(scope, auto_inc);
    let z = v8::Number::new(scope, 0.0);
    let data = v8::Map::new(scope);
    let ixs = v8::Map::new(scope);
    let exec_ixs = v8::Map::new(scope);
    set_prop(scope, sr, "name", nv.into());
    set_prop(scope, sr, "keyPath", kp_v);
    set_prop(scope, sr, "autoIncrement", ai_v.into());
    set_prop(scope, sr, "seq", z.into());
    set_prop(scope, sr, "data", data.into());
    set_prop(scope, sr, "indexes", ixs.into());
    set_prop(scope, sr, "execIndexes", exec_ixs.into());
    sr
}

pub(crate) fn idb_meta_read_all<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    storage_key: Option<&str>,
) -> Option<Local<'s, v8::Object>> {
    let origin = match storage_key {
        Some(k) if !k.is_empty() => k.to_string(),
        _ => super::storage_api::storage_origin(scope, global)?,
    };
    let ops = prop_obj(scope, global, "_OPS")?;
    let orig_v = v8_str(scope, &origin);
    let raw = call_method(scope, ops, "op_idb_read", &[orig_v.into()])?;
    as_obj(raw).or_else(|| {
        Local::<v8::String>::try_from(raw)
            .ok()
            .and_then(|s| v8::json::parse(scope, s))
            .and_then(as_obj)
    })
}

pub(crate) fn idb_meta_write(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    storage_key: Option<&str>,
    op: &str,
    name: &str,
    value: Option<Local<'_, v8::Value>>,
) {
    let origin = match storage_key {
        Some(k) if !k.is_empty() => k.to_string(),
        _ => match super::storage_api::storage_origin(scope, global) {
            Some(o) => o,
            None => return,
        },
    };
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    let payload = v8::Object::new(scope);
    let op_v = v8_str(scope, op);
    let nm_v = v8_str(scope, name);
    set_prop(scope, payload, "__diting_op", op_v.into());
    set_prop(scope, payload, "key", nm_v.into());
    if let Some(val) = value {
        set_prop(scope, payload, "value", val);
    }
    let orig_v = v8_str(scope, &origin);
    let _ = call_method(scope, ops, "op_idb_write", &[orig_v.into(), payload.into()]);
}

pub(crate) fn idb_persist_meta(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let Some(stores_map) = prop_map(tc, rec, "stores") else {
        return;
    };
    let s_arr = stores_map.as_array(tc);
    let stores_out = v8::Array::new(tc, (s_arr.length() / 2) as i32);
    let mut out_i = 0u32;
    let mut i = 0u32;
    while i + 1 < s_arr.length() {
        if let Some(st) = idx_obj(tc, s_arr, i + 1) {
            let nm = get_prop(tc, st, "name").unwrap_or_else(|| v8_str(tc, "").into());
            let kp = get_prop(tc, st, "keyPath").unwrap_or_else(|| v8::null(tc).into());
            let ai = if prop_bool(tc, st, "autoIncrement") {
                1
            } else {
                0
            };
            let ix_out = v8::Array::new(tc, 0);
            if let Some(ix_map) = prop_map(tc, st, "indexes") {
                let ia = ix_map.as_array(tc);
                let mut j = 0u32;
                let mut k_idx = 0u32;
                while j + 1 < ia.length() {
                    if let Some(ix) = idx_obj(tc, ia, j + 1) {
                        let row = v8::Array::new(tc, 4);
                        let iname =
                            get_prop(tc, ix, "name").unwrap_or_else(|| v8_str(tc, "").into());
                        let ikp =
                            get_prop(tc, ix, "keyPath").unwrap_or_else(|| v8_str(tc, "").into());
                        let uq = if prop_bool(tc, ix, "unique") { 1 } else { 0 };
                        let me = if prop_bool(tc, ix, "multiEntry") {
                            1
                        } else {
                            0
                        };
                        row.set_index(tc, 0, iname);
                        row.set_index(tc, 1, ikp);
                        let uqv = v8::Integer::new(tc, uq);
                        row.set_index(tc, 2, uqv.into());
                        let mev = v8::Integer::new(tc, me);
                        row.set_index(tc, 3, mev.into());
                        ix_out.set_index(tc, k_idx, row.into());
                        k_idx += 1;
                    }
                    j += 2;
                }
            }
            let seq = get_prop(tc, st, "seq").unwrap_or_else(|| v8::Number::new(tc, 0.0).into());
            let rows_out = v8::Array::new(tc, 0);
            if let Some(data_map) = prop_map(tc, st, "data") {
                let da = data_map.as_array(tc);
                let mut rj = 0u32;
                let mut r_idx = 0u32;
                while rj + 1 < da.length() {
                    if let (Some(enc_k), Some(row_obj)) =
                        (da.get_index(tc, rj), idx_obj(tc, da, rj + 1))
                    {
                        let rk = get_prop(tc, row_obj, "key")
                            .unwrap_or_else(|| v8::undefined(tc).into());
                        let rv = get_prop(tc, row_obj, "value")
                            .unwrap_or_else(|| v8::undefined(tc).into());
                        let sk = super::idb_persist::idb_serialize_value(tc, global, rk);
                        let sv = super::idb_persist::idb_serialize_value(tc, global, rv);
                        let rrow = v8::Array::new(tc, 3);
                        rrow.set_index(tc, 0, enc_k);
                        rrow.set_index(tc, 1, sk);
                        rrow.set_index(tc, 2, sv);
                        rows_out.set_index(tc, r_idx, rrow.into());
                        r_idx += 1;
                    }
                    rj += 2;
                }
            }
            let srow = v8::Array::new(tc, 6);
            srow.set_index(tc, 0, nm);
            srow.set_index(tc, 1, kp);
            let aiv = v8::Integer::new(tc, ai);
            srow.set_index(tc, 2, aiv.into());
            srow.set_index(tc, 3, ix_out.into());
            srow.set_index(tc, 4, seq);
            srow.set_index(tc, 5, rows_out.into());
            stores_out.set_index(tc, out_i, srow.into());
            out_i += 1;
        }
        i += 2;
    }
    let meta = v8::Object::new(tc);
    let ver = get_prop(tc, rec, "version").unwrap_or_else(|| v8::Integer::new(tc, 0).into());
    set_prop(tc, meta, "v", ver);
    set_prop(tc, meta, "s", stores_out.into());
    if let Some(json_s) = v8::json::stringify(tc, meta.into()) {
        let rname = prop_str_lossy(tc, rec, "name").unwrap_or_default();
        let sk = prop_str_lossy(tc, rec, "storageKey");
        idb_meta_write(
            tc,
            global,
            sk.as_deref(),
            "set",
            &rname,
            Some(json_s.into()),
        );
    }
    if tc.has_caught() {
        tc.reset();
    }
}

pub(crate) fn idb_registry_key(storage_key: &str, name: &str) -> String {
    if storage_key.is_empty() {
        name.to_string()
    } else {
        format!("{storage_key}\0{name}")
    }
}

pub(crate) fn idb_record<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    storage_key: &str,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let reg_map = idb_st(scope, global)?
        .get_index(scope, MAP_REGISTRY)
        .and_then(as_map)?;
    let reg_k_s = idb_registry_key(storage_key, name);
    let reg_k = v8_str(scope, &reg_k_s);
    if let Some(existing) = reg_map
        .get(scope, reg_k.into())
        .filter(|v| !v.is_undefined())
        .and_then(as_obj)
    {
        return Some(existing);
    }
    let nk = v8_str(scope, name);
    let rec = v8::Object::new(scope);
    let z = v8::Integer::new(scope, 0);
    let stores = v8::Map::new(scope);
    let sk_v = v8_str(scope, storage_key);
    set_prop(scope, rec, "name", nk.into());
    set_prop(scope, rec, "storageKey", sk_v.into());
    set_prop(scope, rec, "version", z.into());
    set_prop(scope, rec, "stores", stores.into());

    {
        v8::tc_scope!(let tc, scope);
        let sk_opt = (!storage_key.is_empty()).then_some(storage_key);
        if let Some(entries) = idb_meta_read_all(tc, global, sk_opt) {
            let db_k = v8_str(tc, name);
            if let Some(raw_s) = entries
                .has_own_property(tc, db_k.into())
                .unwrap_or(false)
                .then(|| entries.get(tc, db_k.into()))
                .flatten()
                .and_then(as_str)
            {
                if let Some(meta) = v8::json::parse(tc, raw_s).and_then(as_obj) {
                    let ver = prop_f64(tc, meta, "v")
                        .filter(|n| n.is_finite() && *n >= 0.0)
                        .map(|n| n.trunc())
                        .unwrap_or(0.0);
                    set_prop_f64(tc, rec, "version", ver);
                    if let Some(sa) = prop_arr(tc, meta, "s") {
                        for i in 0..sa.length() {
                            let Some(s) = idx_arr(tc, sa, i) else {
                                continue;
                            };
                            let snm_v = s
                                .get_index(tc, 0)
                                .and_then(|v| v.to_string(tc))
                                .unwrap_or_else(|| v8_str(tc, ""));
                            let skp = s
                                .get_index(tc, 1)
                                .filter(|v| !v.is_null_or_undefined())
                                .unwrap_or_else(|| v8::null(tc).into());
                            let sai = idx_bool(tc, s, 2);
                            let sr = idb_new_store_rec(tc, snm_v, skp, sai);
                            if let (Some(ixs), Some(ixa)) =
                                (prop_map(tc, sr, "indexes"), idx_arr(tc, s, 3))
                            {
                                let exec_ixs = prop_map(tc, sr, "execIndexes");
                                for j in 0..ixa.length() {
                                    if let Some(ix) = idx_arr(tc, ixa, j) {
                                        let iname = ix
                                            .get_index(tc, 0)
                                            .unwrap_or_else(|| v8_str(tc, "").into());
                                        let ikp = ix
                                            .get_index(tc, 1)
                                            .unwrap_or_else(|| v8_str(tc, "").into());
                                        let uq = idx_bool(tc, ix, 2);
                                        let me = idx_bool(tc, ix, 3);
                                        let irec = v8::Object::new(tc);
                                        let uqb = v8::Boolean::new(tc, uq);
                                        let meb = v8::Boolean::new(tc, me);
                                        set_prop(tc, irec, "name", iname);
                                        set_prop(tc, irec, "keyPath", ikp);
                                        set_prop(tc, irec, "unique", uqb.into());
                                        set_prop(tc, irec, "multiEntry", meb.into());
                                        let _ = ixs.set(tc, iname, irec.into());
                                        if let Some(ex) = exec_ixs {
                                            let _ = ex.set(tc, iname, irec.into());
                                        }
                                    }
                                }
                            }
                            if let Some(seq_n) =
                                idx_f64(tc, s, 4).filter(|n| n.is_finite() && *n >= 0.0)
                            {
                                set_prop_f64(tc, sr, "seq", seq_n.floor());
                            }
                            if let (Some(data_map), Some(ra)) =
                                (prop_map(tc, sr, "data"), idx_arr(tc, s, 5))
                            {
                                for rj in 0..ra.length() {
                                    let Some(rrow) = idx_arr(tc, ra, rj) else {
                                        continue;
                                    };
                                    let (Some(enc_v), Some(sk), Some(sv)) = (
                                        rrow.get_index(tc, 0),
                                        rrow.get_index(tc, 1),
                                        rrow.get_index(tc, 2),
                                    ) else {
                                        continue;
                                    };
                                    let k =
                                        super::idb_persist::idb_deserialize_value(tc, global, sk);
                                    let v =
                                        super::idb_persist::idb_deserialize_value(tc, global, sv);
                                    let row = v8::Object::new(tc);
                                    set_prop(tc, row, "key", k);
                                    set_prop(tc, row, "value", v);
                                    let enc_k: Local<v8::Value> = if enc_v.is_string() {
                                        enc_v
                                    } else {
                                        let enc_s = super::idb_keys::idb_enc(tc, k);
                                        v8_str(tc, &enc_s).into()
                                    };
                                    let _ = data_map.set(tc, enc_k, row.into());
                                }
                            }
                            let _ = stores.set(tc, snm_v.into(), sr.into());
                        }
                    }
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }

    let _ = reg_map.set(scope, reg_k.into(), rec.into());
    Some(rec)
}

pub(crate) fn idb_live_conns<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let Some(conns) = prop_arr(scope, rec, "conns") else {
        return out;
    };
    for i in 0..conns.length() {
        if let Some(c) = idx_obj(scope, conns, i) {
            if !prop_bool(scope, c, "closed") {
                out.push(c);
            }
        }
    }
    out
}

webidl_cb!(fn cb_idb_drain_mt(scope, args) {
    if let Some(run_fn) = as_fn(args.data()) {
        let undef = v8::undefined(scope);
        let _ = run_fn.call(scope, undef.into(), &[]);
    }
});

pub(crate) fn idb_drain(scope: &mut v8::PinScope<'_, '_>, rec: Local<'_, v8::Object>) {
    if prop_bool(scope, rec, "upgrading") || !idb_live_conns(scope, rec).is_empty() {
        return;
    }
    idb_drain_next(scope, rec);
}

pub(crate) fn idb_drain_next(scope: &mut v8::PinScope<'_, '_>, rec: Local<'_, v8::Object>) {
    if prop_bool(scope, rec, "upgrading") {
        return;
    }
    let Some(parked) = prop_arr(scope, rec, "parked") else {
        return;
    };
    if parked.length() == 0 {
        return;
    }
    if let Some(run) = call_method(scope, parked.into(), "shift", &[]).filter(|v| v.is_function()) {
        let global = scope.get_current_context().global(scope);
        enqueue_task(scope, global, cb_idb_drain_mt, run);
    }
}

pub(crate) fn idb_park_front(
    scope: &mut v8::PinScope<'_, '_>,
    rec: Local<'_, v8::Object>,
    run: Local<'_, v8::Function>,
) {
    let parked = match prop_arr(scope, rec, "parked") {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            set_prop(scope, rec, "parked", a.into());
            a
        }
    };
    let _ = call_method(scope, parked.into(), "unshift", &[run.into()]);
}

pub(crate) fn idb_park(
    scope: &mut v8::PinScope<'_, '_>,
    rec: Local<'_, v8::Object>,
    run: Local<'_, v8::Function>,
) {
    let parked = match prop_arr(scope, rec, "parked") {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            set_prop(scope, rec, "parked", a.into());
            a
        }
    };
    parked.set_index(scope, parked.length(), run.into());
    if !prop_bool(scope, rec, "upgrading") && idb_live_conns(scope, rec).is_empty() {
        idb_drain(scope, rec);
    }
}

pub(crate) fn install_idb_ranges(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    // IDBRecord
    let rn = v8_str(scope, "IDBRecord");
    let rn_slot = alloc_patch_slot(scope, global, rn.into());
    let _ = rn_slot;
    if let Some((ctor, p)) = build_iface(scope, global, "IDBRecord", 0, cb_idb_illegal_ctor, None) {
        // Store class name directly via a newly built ctor with data? Note: `build_iface` builds
        // ctor with `data: None`, so `cb_idb_illegal_ctor` reads `new.target.name` if `data` is undefined!
        for (idx, prop) in [(0, "key"), (1, "primaryKey"), (2, "value")] {
            let iv = v8::Integer::new(scope, idx);
            let gname = format!("get {prop}");
            if let Some(gf) = make_native_fn(scope, cb_rc_get, &gname, 0, Some(iv.into())) {
                def_acc_on(scope, global, p, prop, gf, None);
            }
        }
        let sym = v8::Symbol::get_to_string_tag(scope);
        let tv = v8_str(scope, "IDBRecord");
        let _ = p.define_own_property(
            scope,
            sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        seal_iface(scope, ctor, p);
    }

    // IDBKeyRange
    if let Some((ctor, p)) = build_iface(scope, global, "IDBKeyRange", 0, cb_idb_illegal_ctor, None)
    {
        for (prop, cb) in [
            ("lower", cb_kr_lower as RawCb),
            ("upper", cb_kr_upper as RawCb),
            ("lowerOpen", cb_kr_lower_open as RawCb),
            ("upperOpen", cb_kr_upper_open as RawCb),
        ] {
            let gname = format!("get {prop}");
            if let Some(gf) = make_native_fn(scope, cb, &gname, 0, None) {
                def_acc_on(scope, global, p, prop, gf, None);
            }
        }
        def_pub_method(scope, p, "includes", 1, cb_kr_includes, None);
        for (sname, slen, scb) in [
            ("only", 1, cb_kr_only as RawCb),
            ("lowerBound", 1, cb_kr_lower_bound as RawCb),
            ("upperBound", 1, cb_kr_upper_bound as RawCb),
            ("bound", 2, cb_kr_bound as RawCb),
        ] {
            def_pub_method(scope, ctor, sname, slen, scb, None);
        }
        let sym = v8::Symbol::get_to_string_tag(scope);
        let tv = v8_str(scope, "IDBKeyRange");
        let _ = p.define_own_property(
            scope,
            sym.into(),
            tv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        seal_iface(scope, ctor, p);
    }
}
