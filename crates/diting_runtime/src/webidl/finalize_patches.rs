//! Native Rust instance slot / hiding / singleton-demotion passes (Phase B3b Batch 1),
//! replacing 4 legacy JS files (+ 3 legacy generator scripts):
//! - `internal_names.js`, `hide_priv.js`, `lift_own.js`, `demote_own.js`

use super::finalize::{get_own_desc, get_proto, is_configurable, obj_helpers, own_prop_names};
use super::finalize_window::{
    alloc_patch_slot, cb_const_getter, define_accessor, make_native_fn, new_weak_map,
    read_patch_slot, wm_get, wm_set, RawCb,
};
use super::v8_util::{as_arr, as_fn, as_obj, idx_obj, istr, webidl_cb};
use v8::{Local, Name, PropertyAttribute};

#[derive(Clone, Copy)]
pub struct PropListSpec {
    pub iface: &'static str,
    pub props: &'static [&'static str],
}

pub(crate) fn slot_external_refs() -> [RawCb; 7] {
    [
        cb_hide_priv_set,
        cb_lift_rw_get,
        cb_lift_rw_set,
        cb_lift_ro_get,
        cb_demote_own,
        cb_demote_get,
        cb_demote_set,
    ]
}

/// Replaces `internal_names.js`: builds `globalThis.__diting_internal_names` as a native `Set`.
pub fn install_internal_names(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    names: &[&str],
) {
    let set = v8::Set::new(scope);
    for &n in names {
        let s = v8::String::new(scope, n).unwrap();
        let _ = set.add(scope, s.into());
    }
    let k = istr(scope, b"__diting_internal_names");
    let _ = global.define_own_property(scope, k.into(), set.into(), PropertyAttribute::DONT_ENUM);
}

/// Replaces `hide_priv.js`: installs hidden-slot prototype accessors for engine `_x` fields.
pub fn apply_hide_priv(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    specs: &[PropListSpec],
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let v_undef: Local<v8::Value> = v8::undefined(scope).into();
    for spec in specs {
        let Some((_, proto)) = get_proto(scope, global, spec.iface) else {
            continue;
        };
        for &n in spec.props {
            let k_str = v8::String::new(scope, n).unwrap();
            let k: Local<Name> = k_str.into();
            if proto.has_own_property(scope, k).unwrap_or(true) {
                continue;
            }
            let gname = format!("get {n}");
            let sname = format!("set {n}");
            let get = make_native_fn(scope, cb_const_getter, &gname, 0, Some(v_undef));
            let set = make_native_fn(scope, cb_hide_priv_set, &sname, 1, Some(k_str.into()));
            if get.is_some() && set.is_some() {
                define_accessor(scope, &h, proto, k, get, set, false, true);
            }
        }
    }
}

webidl_cb!(fn cb_hide_priv_set(scope, args) {
    let Ok(name) = Local::<Name>::try_from(args.data()) else {
        return;
    };
    let this = args.this();
    let val = args.get(0);
    v8::tc_scope!(let tc, scope);
    let _ = this.define_own_property(tc, name, val, PropertyAttribute::DONT_ENUM);
});

/// Replaces `lift_own.js`: installs prototype accessors over WeakMap slots for RW and RO props.
pub fn apply_lift_own(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    rw_specs: &[PropListSpec],
    ro_specs: &[PropListSpec],
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    for spec in rw_specs {
        let Some((_, proto)) = get_proto(scope, global, spec.iface) else {
            continue;
        };
        let Some(wm) = new_weak_map(scope, global) else {
            continue;
        };
        for &name in spec.props {
            let k_str = v8::String::new(scope, name).unwrap();
            let k: Local<Name> = k_str.into();
            if proto.has_own_property(scope, k).unwrap_or(true) {
                continue;
            }
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, wm.into());
            pair.set_index(scope, 1, k_str.into());
            let slot_idx = alloc_patch_slot(scope, global, pair.into());
            let gname = format!("get {name}");
            let sname = format!("set {name}");
            let get = make_native_fn(scope, cb_lift_rw_get, &gname, 0, Some(slot_idx));
            let set = make_native_fn(scope, cb_lift_rw_set, &sname, 1, Some(slot_idx));
            if get.is_some() && set.is_some() {
                define_accessor(scope, &h, proto, k, get, set, true, true);
            }
        }
    }
    for spec in ro_specs {
        let Some((_, proto)) = get_proto(scope, global, spec.iface) else {
            continue;
        };
        for &name in spec.props {
            let k_str = v8::String::new(scope, name).unwrap();
            let k: Local<Name> = k_str.into();
            if proto.has_own_property(scope, k).unwrap_or(true) {
                continue;
            }
            let gname = format!("get {name}");
            let get = make_native_fn(scope, cb_lift_ro_get, &gname, 0, Some(k_str.into()));
            if get.is_some() {
                define_accessor(scope, &h, proto, k, get, None, true, true);
            }
        }
    }
}

webidl_cb!(fn cb_lift_rw_get(scope, args, mut rv) {
    let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let Some(wm) = idx_obj(scope, pair, 0) else {
        return;
    };
    let Some(key) = pair.get_index(scope, 1) else {
        return;
    };
    let Some(slot) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        rv.set_undefined();
        return;
    };
    if let Some(val) = slot.get(scope, key) {
        rv.set(val);
    } else {
        rv.set_undefined();
    }
});

webidl_cb!(fn cb_lift_rw_set(scope, args) {
    let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let Some(wm) = idx_obj(scope, pair, 0) else {
        return;
    };
    let Some(key) = pair.get_index(scope, 1) else {
        return;
    };
    let this = args.this();
    let slot = match wm_get(scope, wm, this.into()).and_then(as_obj) {
        Some(s) => s,
        None => {
            let null_v: Local<v8::Value> = v8::null(scope).into();
            let s = v8::Object::with_prototype_and_properties(scope, null_v, &[], &[]);
            wm_set(scope, wm, this.into(), s.into());
            s
        }
    };
    let _ = slot.set(scope, key, args.get(0));
});

webidl_cb!(fn cb_lift_ro_get(scope, args, mut rv) {
    let key = args.data();
    let global = scope.get_current_context().global(scope);
    let lk = istr(scope, b"__diting_liftSlots");
    let Some(wm) = global.get(scope, lk.into()).and_then(as_obj) else {
        rv.set_undefined();
        return;
    };
    let Some(slot) = wm_get(scope, wm, args.this().into()).and_then(as_obj) else {
        let msg = istr(scope, b"Illegal invocation");
        let err = v8::Exception::type_error(scope, msg);
        scope.throw_exception(err);
        return;
    };
    if let Some(val) = slot.get(scope, key) {
        rv.set(val);
    } else {
        rv.set_undefined();
    }
});

fn call_lift_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let lk = istr(scope, b"__diting_liftSlot");
    let lfn = as_fn(global.get(scope, lk.into())?)?;
    let v = lfn.call(scope, global.into(), &[target])?;
    as_obj(v)
}

webidl_cb!(fn cb_demote_get(scope, global, args, mut rv) {
    let lk = istr(scope, b"__diting_liftSlots");
    let slot = global
        .get(scope, lk.into())
        .and_then(as_obj)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(as_obj);
    let Some(slot) = slot else {
        let msg = istr(scope, b"Illegal invocation");
        let err = v8::Exception::type_error(scope, msg);
        scope.throw_exception(err);
        return;
    };
    if let Some(val) = slot.get(scope, args.data()) {
        rv.set(val);
    } else {
        rv.set_undefined();
    }
});

webidl_cb!(fn cb_demote_set(scope, global, args) {
    if let Some(slot) = call_lift_slot(scope, global, args.this().into()) {
        let _ = slot.set(scope, args.data(), args.get(0));
    }
});

fn is_demote_ro(cn: &str, name: &str) -> bool {
    match cn {
        "PerformanceTiming" | "PerformanceNavigation" => true,
        "SpeechSynthesis" => matches!(name, "pending" | "speaking" | "paused"),
        "Crypto" => name == "subtle",
        "ServiceWorkerContainer" => name == "controller",
        _ => false,
    }
}

fn resolve_path<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    path: &[&str],
) -> Option<Local<'s, v8::Object>> {
    let (&first, rest) = path.split_first()?;
    let k0 = v8::String::new(scope, first).unwrap();
    let mut cur: Local<'s, v8::Value> = {
        v8::tc_scope!(let tc, scope);
        global.get(tc, k0.into())?
    };
    if cur.is_null_or_undefined() {
        return None;
    }
    for &seg in rest {
        let obj = as_obj(cur)?;
        let k = v8::String::new(scope, seg).unwrap();
        v8::tc_scope!(let tc, scope);
        cur = obj.get(tc, k.into())?;
        if cur.is_null_or_undefined() {
            return None;
        }
    }
    as_obj(cur)
}

/// Replaces `demote_own.js`: moves singleton own properties onto their interface prototype.
pub fn apply_demote_own(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    const TARGETS: &[(&[&str], &str)] = &[
        (&["history"], "History"),
        (&["crypto"], "Crypto"),
        (&["crypto", "subtle"], "SubtleCrypto"),
        (&["navigator", "geolocation"], "Geolocation"),
        (&["navigator", "serviceWorker"], "ServiceWorkerContainer"),
        (&["indexedDB"], "IDBFactory"),
        (&["navigator", "clipboard"], "Clipboard"),
        (&["navigator", "permissions"], "Permissions"),
        (&["navigator", "storage"], "StorageManager"),
        (&["navigator", "mediaSession"], "MediaSession"),
        (&["navigator", "mediaDevices"], "MediaDevices"),
        (&["speechSynthesis"], "SpeechSynthesis"),
        (&["caches"], "CacheStorage"),
        (&["document", "implementation"], "DOMImplementation"),
        (&["performance", "timing"], "PerformanceTiming"),
        (&["performance", "navigation"], "PerformanceNavigation"),
    ];
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let k_val = istr(scope, b"value");
    let k_enum = istr(scope, b"enumerable");
    let k_writ = istr(scope, b"writable");
    let k_conf = istr(scope, b"configurable");
    let v_true: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let v_false: Local<v8::Value> = v8::Boolean::new(scope, false).into();

    for &(path, cn) in TARGETS {
        let Some(obj) = resolve_path(scope, global, path) else {
            continue;
        };
        let Some((_, proto)) = get_proto(scope, global, cn) else {
            continue;
        };
        let cur_proto = obj.get_prototype(scope);
        if !cur_proto
            .map(|p| p.strict_equals(proto.into()))
            .unwrap_or(false)
        {
            v8::tc_scope!(let tc, scope);
            if obj.set_prototype(tc, proto.into()) != Some(true) {
                continue;
            }
        }
        let names = own_prop_names(scope, &h, obj);
        for name in names {
            if name.starts_with('_') {
                let k: Local<Name> = v8::String::new(scope, &name).unwrap().into();
                if let Some(pd) = get_own_desc(scope, &h, obj, k) {
                    let is_enum = pd
                        .get(scope, k_enum.into())
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    let has_val = pd.has_own_property(scope, k_val.into()).unwrap_or(false);
                    if is_configurable(scope, pd) && is_enum && has_val {
                        let nd = v8::Object::new(scope);
                        if let Some(v) = pd.get(scope, k_val.into()) {
                            nd.set(scope, k_val.into(), v);
                        }
                        let w = pd
                            .get(scope, k_writ.into())
                            .map(|v| v.boolean_value(scope))
                            .unwrap_or(true);
                        nd.set(scope, k_writ.into(), if w { v_true } else { v_false });
                        nd.set(scope, k_enum.into(), v_false);
                        nd.set(scope, k_conf.into(), v_true);
                        v8::tc_scope!(let tc, scope);
                        let _ = h
                            .def
                            .call(tc, h.object.into(), &[obj.into(), k.into(), nd.into()]);
                    }
                }
                continue;
            }
            if matches!(
                name.as_str(),
                "addEventListener" | "removeEventListener" | "dispatchEvent"
            ) {
                continue;
            }
            let k_str = v8::String::new(scope, &name).unwrap();
            let k: Local<Name> = k_str.into();
            let Some(d) = get_own_desc(scope, &h, obj, k) else {
                continue;
            };
            if !is_configurable(scope, d) {
                continue;
            }
            let has_val = d.has_own_property(scope, k_val.into()).unwrap_or(false);
            let val = if has_val {
                d.get(scope, k_val.into())
            } else {
                None
            };
            if has_val && !val.map(|v| v.is_function()).unwrap_or(false) {
                if let Some(slot_obj) = call_lift_slot(scope, global, obj.into()) {
                    if let Some(v) = val {
                        let _ = slot_obj.set(scope, k_str.into(), v);
                    }
                }
                let gname = format!("get {name}");
                let get = make_native_fn(scope, cb_demote_get, &gname, 0, Some(k_str.into()));
                let set = if is_demote_ro(cn, &name) {
                    None
                } else {
                    let sname = format!("set {name}");
                    make_native_fn(scope, cb_demote_set, &sname, 1, Some(k_str.into()))
                };
                if get.is_some() {
                    define_accessor(scope, &h, proto, k, get, set, true, true);
                }
            } else {
                v8::tc_scope!(let tc, scope);
                let _ = h
                    .def
                    .call(tc, h.object.into(), &[proto.into(), k.into(), d.into()]);
            }
            v8::tc_scope!(let tc, scope);
            let _ = obj.delete(tc, k.into());
        }
        if let Some(syms_v) = h.gops.call(scope, h.object.into(), &[obj.into()]) {
            if let Some(arr) = as_arr(syms_v) {
                for i in 0..arr.length() {
                    if let Some(sv) = arr.get_index(scope, i) {
                        if let Ok(sym) = Local::<Name>::try_from(sv) {
                            if let Some(d) = get_own_desc(scope, &h, obj, sym) {
                                if is_configurable(scope, d)
                                    && proto.has_own_property(scope, sym).unwrap_or(false)
                                {
                                    v8::tc_scope!(let tc, scope);
                                    let _ = obj.delete(tc, sym.into());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

webidl_cb!(fn cb_demote_own(scope, global, _) {
    apply_demote_own(scope, global);
});

/// Expose `globalThis.__diting_demote_own` backed by native [`cb_demote_own`].
pub fn install_demote_own_fn(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_demote_own, "__diting_demote_own", 0, None) {
        let k = istr(scope, b"__diting_demote_own");
        let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }
}
