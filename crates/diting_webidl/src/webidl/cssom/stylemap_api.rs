//! Native Rust implementation of CSS Typed OM `StylePropertyMapReadOnly` and
//! `StylePropertyMap` (Phase C3c-4a, replaces `platform/stylemap.impl.js`).
//!
//! All snapshot-time callbacks pass ONLY Smi indices into `.data(...)` (never
//! heap JS objects), keeping V8 152 snapshot serialization safe.

use crate::webidl::core::convert::{fail, illegal_invocation as illegal, throw_type_error};
use crate::webidl::core::v8_helpers::{def_fn_ne, rv_opt};
use crate::webidl::core::value_families::{
    build_iface, build_sub_iface, define_method_on, seal_iface,
};
use crate::webidl::finalize::finalize_core::{obj_helpers, ObjHelpers};
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn};
use v8::{Local, Name, PropertyAttribute};

use super::stylemap_reify::{
    array_to_iterator, is_style_value_instance, is_unparsed_value_instance, reify_prop_values,
};
use crate::webidl::core::v8_util::set_prop_str as set_str;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_css_val_to_string, cb_ro_size, cb_ro_get, cb_ro_get_all, cb_ro_has, cb_ro_entries,
    cb_ro_for_each, cb_ro_keys, cb_ro_values, cb_mp_mutate,
);

// sctx layout (stored in globalThis.__diting_patch_slots):
//   [0] css_val_proto (Object with constructor.name='CSSStyleValue' + toString)
//   [1] ro_proto (StylePropertyMapReadOnly.prototype)
//   [2] mp_proto (StylePropertyMap.prototype)
//
// Per-object private slots (v8::Private, zero JS WeakMap):
//   "diting#css_val" -> string on CSSStyleValue
//   "diting#sm_data" -> { el, map, computed } on StylePropertyMap*
//   "diting#sm_attr" -> cached StylePropertyMap on Element
//   "diting#sm_comp" -> cached StylePropertyMapReadOnly on Element

use crate::webidl::core::v8_util::{
    as_fn, as_map, as_obj, ctx_obj, idx_str_lossy, istr, priv_get, priv_get_val_obj, priv_set,
    webidl_cb,
};

use crate::webidl::core::v8_util::object_create;

fn reify_to_v8_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    prop: &str,
    v: Local<'_, v8::Value>,
    is_computed: bool,
) -> Local<'s, v8::Array> {
    let vals = reify_prop_values(scope, global, prop, v, is_computed);
    let arr = v8::Array::new(scope, vals.len() as i32);
    for (idx, item) in vals.into_iter().enumerate() {
        arr.set_index(scope, idx as u32, item);
    }
    arr
}

fn fill_computed_map(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, map: Local<v8::Map>) {
    let global = scope.get_current_context().global(scope);
    let gcs_k = istr(scope, b"getComputedStyle");
    let Some(gcs_fn) = global.get(scope, gcs_k.into()).and_then(as_fn) else {
        return;
    };
    let Some(cs) = gcs_fn
        .call(scope, global.into(), &[el.into()])
        .and_then(as_obj)
    else {
        return;
    };
    let lk = istr(scope, b"length");
    let gpv_k = istr(scope, b"getPropertyValue");
    let len = cs
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let gpv_fn = cs.get(scope, gpv_k.into()).and_then(as_fn);
    map.clear();
    for i in 0..len {
        let Some(prop) = cs.get_index(scope, i) else {
            continue;
        };
        let val = gpv_fn
            .and_then(|f| f.call(scope, cs.into(), &[prop]))
            .unwrap_or_else(|| v8::String::empty(scope).into());
        let _ = map.set(scope, prop, val);
    }
}

fn get_computed_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<v8::Object>,
    prop: Local<v8::String>,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let gcs_k = istr(scope, b"getComputedStyle");
    let gcs_fn = as_fn(global.get(scope, gcs_k.into())?)?;
    let cs = as_obj(gcs_fn.call(scope, global.into(), &[el.into()])?)?;
    let gpv_k = istr(scope, b"getPropertyValue");
    let gpv_fn = as_fn(cs.get(scope, gpv_k.into())?)?;
    let val = gpv_fn.call(scope, cs.into(), &[prop.into()])?;
    if val.to_rust_string_lossy(scope).is_empty() {
        None
    } else {
        Some(val)
    }
}

fn get_inst_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'s, v8::Value>,
) -> Option<(Option<Local<'s, v8::Object>>, Local<'s, v8::Map>, bool)> {
    let d = priv_get_val_obj(scope, this, b"diting#sm_data");
    let Some(d) = d else {
        illegal(scope);
        return None;
    };
    let ek = istr(scope, b"el");
    let mk = istr(scope, b"map");
    let ck = istr(scope, b"computed");
    let el = d.get(scope, ek.into()).and_then(as_obj);
    let map = d.get(scope, mk.into()).and_then(as_map)?;
    let is_computed = d
        .get(scope, ck.into())
        .is_some_and(|v| v.boolean_value(scope));
    Some((el, map, is_computed))
}

fn norm_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _map: Local<v8::Map>,
    k: Local<v8::Value>,
) -> Option<Local<'s, v8::String>> {
    let s = k.to_string(scope)?;
    let raw = s.to_rust_string_lossy(scope);
    if raw.starts_with("--") {
        return Some(s);
    }
    let lower = raw.to_ascii_lowercase();
    v8::String::new(scope, &lower)
}

fn read_style_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> String {
    let gk = istr(scope, b"getAttribute");
    el.get(scope, gk.into())
        .and_then(as_fn)
        .and_then(|f| {
            let ak = istr(scope, b"style");
            f.call(scope, el.into(), &[ak.into()])
        })
        .and_then(|v| {
            if v.is_null_or_undefined() {
                None
            } else {
                Some(v.to_rust_string_lossy(scope))
            }
        })
        .unwrap_or_default()
}

fn sync_attr_map(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    el: Option<Local<v8::Object>>,
    map: Local<v8::Map>,
) {
    let Some(el) = el else {
        return;
    };
    let cur = read_style_attr(scope, el);
    let last = priv_get(scope, this, b"diting#sm_last_attr")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    if last.as_deref() == Some(cur.as_str()) {
        return;
    }
    map.clear();
    for part in super::css_rules_parse::split_css_decls(&cur) {
        let Some(idx) = part.find(':') else {
            continue;
        };
        let k = part[..idx].trim();
        let v = part[idx + 1..].trim();
        if !k.is_empty() {
            let key_str = if k.starts_with("--") {
                k.to_string()
            } else {
                k.to_ascii_lowercase()
            };
            if let (Some(ks), Some(vs)) =
                (v8::String::new(scope, &key_str), v8::String::new(scope, v))
            {
                let _ = map.set(scope, ks.into(), vs.into());
            }
        }
    }
    if let Some(sv) = v8::String::new(scope, &cur) {
        priv_set(scope, this, b"diting#sm_last_attr", sv.into());
    }
}

fn write_attr(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    el: Option<Local<v8::Object>>,
    map: Local<v8::Map>,
) {
    let Some(el) = el else {
        return;
    };
    let arr = map.as_array(scope);
    let len = arr.length();
    let mut parts = Vec::with_capacity((len / 2) as usize);
    let mut i = 0;
    while i + 1 < len {
        let k = idx_str_lossy(scope, arr, i).unwrap_or_default();
        let v = idx_str_lossy(scope, arr, i + 1).unwrap_or_default();
        parts.push(format!("{k}: {v};"));
        i += 2;
    }
    let joined = parts.join(" ");
    if let Some(a1) = v8::String::new(scope, &joined) {
        priv_set(scope, this, b"diting#sm_last_attr", a1.into());
        let sk = istr(scope, b"setAttribute");
        if let Some(f) = el.get(scope, sk.into()).and_then(as_fn) {
            let a0 = istr(scope, b"style");
            let _ = f.call(scope, el.into(), &[a0.into(), a1.into()]);
        }
    }
}

fn parse_decls<'s>(scope: &mut v8::PinScope<'s, '_>, text: &str) -> Local<'s, v8::Map> {
    let map = v8::Map::new(scope);
    for part in super::css_rules_parse::split_css_decls(text) {
        let Some(idx) = part.find(':') else {
            continue;
        };
        let k = part[..idx].trim();
        let v = part[idx + 1..].trim();
        if !k.is_empty() {
            let key_str = if k.starts_with("--") {
                k.to_string()
            } else {
                k.to_ascii_lowercase()
            };
            if let (Some(ks), Some(vs)) =
                (v8::String::new(scope, &key_str), v8::String::new(scope, v))
            {
                let _ = map.set(scope, ks.into(), vs.into());
            }
        }
    }
    map
}

pub(crate) fn stylemap_for_element<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sctx: Local<v8::Array>,
    el: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(m) = priv_get(scope, el, b"diting#sm_attr") {
        return Some(m);
    }
    let style_text = read_style_attr(scope, el);
    let map = parse_decls(scope, &style_text);
    let mp_proto = ctx_obj(scope, sctx, 2)?;
    let m = object_create(scope, mp_proto)?;
    let slot = v8::Object::new(scope);
    let ek = istr(scope, b"el");
    let mk = istr(scope, b"map");
    slot.set(scope, ek.into(), el.into());
    slot.set(scope, mk.into(), map.into());
    priv_set(scope, m, b"diting#sm_data", slot.into());
    if let Some(sv) = v8::String::new(scope, &style_text) {
        priv_set(scope, m, b"diting#sm_last_attr", sv.into());
    }
    priv_set(scope, el, b"diting#sm_attr", m.into());
    Some(m.into())
}

pub(crate) fn stylemap_computed_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sctx: Local<v8::Array>,
    el: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(m) = priv_get(scope, el, b"diting#sm_comp") {
        return Some(m);
    }
    // Leave `map` empty on creation; `get`/`getAll`/`has` query single
    // computed properties directly without enumerating all ~300 CSS properties.
    let map = v8::Map::new(scope);
    let ro_proto = ctx_obj(scope, sctx, 1)?;
    let m = object_create(scope, ro_proto)?;
    let slot = v8::Object::new(scope);
    let ek = istr(scope, b"el");
    let mk = istr(scope, b"map");
    let ck = istr(scope, b"computed");
    let tv = v8::Boolean::new(scope, true);
    slot.set(scope, ek.into(), el.into());
    slot.set(scope, mk.into(), map.into());
    slot.set(scope, ck.into(), tv.into());
    priv_set(scope, m, b"diting#sm_data", slot.into());
    priv_set(scope, el, b"diting#sm_comp", m.into());
    Some(m.into())
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_css_val_to_string(scope, args, mut rv) {
    let v = priv_get(scope, args.this(), b"diting#css_val")
        .unwrap_or_else(|| v8::undefined(scope).into());
    rv_opt(&mut rv, v.to_string(scope));
});

webidl_cb!(fn cb_ro_size(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let (el, map, is_computed) = get_inst_data(scope, this.into())?;
    if is_computed {
        if let Some(el_obj) = el {
            fill_computed_map(scope, el_obj, map);
        }
    } else {
        sync_attr_map(scope, this, el, map);
    }
    rv.set(v8::Integer::new_from_unsigned(scope, map.size() as u32).into());
});

const PRIV_SCTX: &[u8] = b"diting#s:sctx";

webidl_cb!(fn cb_ro_get(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let (el, map, is_computed) = get_inst_data(scope, this.into())?;
    if !is_computed {
        sync_attr_map(scope, this, el, map);
    }
    let k = norm_key(scope, map, args.get(0))?;
    let k_str = k.to_rust_string_lossy(scope);
    let val = if is_computed {
        el.and_then(|el_obj| get_computed_prop(scope, el_obj, k))
    } else {
        map.get(scope, k.into()).filter(|v| !v.is_undefined())
    };
    let out = match val {
        Some(v) => reify_prop_values(scope, global, &k_str, v, is_computed)
            .into_iter()
            .next()
            .unwrap_or_else(|| v8::null(scope).into()),
        None => v8::null(scope).into(),
    };
    rv.set(out);
});

webidl_cb!(fn cb_ro_get_all(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let (el, map, is_computed) = get_inst_data(scope, this.into())?;
    if !is_computed {
        sync_attr_map(scope, this, el, map);
    }
    let k = norm_key(scope, map, args.get(0))?;
    let k_str = k.to_rust_string_lossy(scope);
    let val = if is_computed {
        el.and_then(|el_obj| get_computed_prop(scope, el_obj, k))
    } else {
        map.get(scope, k.into()).filter(|v| !v.is_undefined())
    };
    let out: Local<v8::Value> = match val {
        Some(v) => reify_to_v8_array(scope, global, &k_str, v, is_computed).into(),
        None => v8::Array::new(scope, 0).into(),
    };
    rv.set(out);
});

webidl_cb!(fn cb_ro_has(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let (el, map, is_computed) = get_inst_data(scope, this.into())?;
    if !is_computed {
        sync_attr_map(scope, this, el, map);
    }
    let k = norm_key(scope, map, args.get(0))?;
    let hit = if is_computed {
        el.and_then(|el_obj| get_computed_prop(scope, el_obj, k))
            .is_some()
    } else {
        map.has(scope, k.into()) == Some(true)
    };
    rv.set_bool(hit);
});

webidl_cb!(fn cb_ro_entries(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let (el, map, is_computed) = get_inst_data(scope, this.into())?;
    if is_computed {
        if let Some(el_obj) = el {
            fill_computed_map(scope, el_obj, map);
        }
    } else {
        sync_attr_map(scope, this, el, map);
    }
    let flat = map.as_array(scope);
    let pairs = flat.length() / 2;
    let out = v8::Array::new(scope, pairs as i32);
    for i in 0..pairs {
        let Some(k) = flat.get_index(scope, i * 2) else {
            continue;
        };
        let Some(v) = flat.get_index(scope, i * 2 + 1) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, k);
        let vals_arr = reify_to_v8_array(scope, global, &ks, v, is_computed);
        pair.set_index(scope, 1, vals_arr.into());
        out.set_index(scope, i, pair.into());
    }
    rv.set(array_to_iterator(scope, out));
});

webidl_cb!(fn cb_ro_for_each(scope, global, args) -> Option<()> {
    let this = args.this();
    let (el, map, is_computed) = get_inst_data(scope, this.into())?;
    if is_computed {
        if let Some(el_obj) = el {
            fill_computed_map(scope, el_obj, map);
        }
    } else {
        sync_attr_map(scope, this, el, map);
    }
    let Some(cb) = as_fn(args.get(0)) else {
        fail(scope, "callback is not a function", None);
        return None;
    };
    let this_arg = args.get(1);
    let flat = map.as_array(scope);
    let pairs = flat.length() / 2;
    for i in 0..pairs {
        let Some(k) = flat.get_index(scope, i * 2) else {
            continue;
        };
        let Some(v) = flat.get_index(scope, i * 2 + 1) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        let vals_arr = reify_to_v8_array(scope, global, &ks, v, is_computed);
        cb.call(scope, this_arg, &[vals_arr.into(), k, this.into()])?;
    }
});

webidl_cb!(fn cb_ro_keys(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let (el, map, is_computed) = get_inst_data(scope, this.into())?;
    if is_computed {
        if let Some(el_obj) = el {
            fill_computed_map(scope, el_obj, map);
        }
    } else {
        sync_attr_map(scope, this, el, map);
    }
    let flat = map.as_array(scope);
    let pairs = flat.length() / 2;
    let out = v8::Array::new(scope, pairs as i32);
    for i in 0..pairs {
        if let Some(k) = flat.get_index(scope, i * 2) {
            out.set_index(scope, i, k);
        }
    }
    rv.set(array_to_iterator(scope, out));
});

webidl_cb!(fn cb_ro_values(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let (el, map, is_computed) = get_inst_data(scope, this.into())?;
    if is_computed {
        if let Some(el_obj) = el {
            fill_computed_map(scope, el_obj, map);
        }
    } else {
        sync_attr_map(scope, this, el, map);
    }
    let flat = map.as_array(scope);
    let pairs = flat.length() / 2;
    let out = v8::Array::new(scope, pairs as i32);
    for i in 0..pairs {
        let Some(k) = flat.get_index(scope, i * 2) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        if let Some(v) = flat.get_index(scope, i * 2 + 1) {
            let vals_arr = reify_to_v8_array(scope, global, &ks, v, is_computed);
            out.set_index(scope, i, vals_arr.into());
        }
    }
    rv.set(array_to_iterator(scope, out));
});

// op: 0=append, 1=clear, 2=delete, 3=set
webidl_cb!(fn cb_mp_mutate(scope, global, args, mut rv) -> Option<()> {
    let op = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let (el, map, _is_computed) = get_inst_data(scope, this.into())?;
    sync_attr_map(scope, this, el, map);
    match op {
        0 | 3 => {
            let k = norm_key(scope, map, args.get(0))?;
            let k_str = k.to_rust_string_lossy(scope);
            if k_str.starts_with("--") {
                if op == 0 {
                    throw_type_error(
                        scope,
                        "Failed to execute 'append' on 'StylePropertyMap': Custom properties do not support append().",
                    );
                    return None;
                }
                if args.length() < 2 {
                    throw_type_error(
                        scope,
                        "Failed to execute 'set' on 'StylePropertyMap': 2 arguments required.",
                    );
                    return None;
                }
                if args.length() > 2 {
                    throw_type_error(
                        scope,
                        "Failed to execute 'set' on 'StylePropertyMap': Custom properties do not accept multiple values.",
                    );
                    return None;
                }
                let val_arg = args.get(1);
                if is_style_value_instance(scope, global, val_arg)
                    && !is_unparsed_value_instance(scope, global, val_arg)
                {
                    throw_type_error(
                        scope,
                        "Failed to execute 'set' on 'StylePropertyMap': Only CSSUnparsedValue or string may be set on a custom property.",
                    );
                    return None;
                }
            }
            let v = args.get(1).to_string(scope)?;
            let _ = map.set(scope, k.into(), v.into());
            write_attr(scope, this, el, map);
        }
        1 => {
            map.clear();
            write_attr(scope, this, el, map);
        }
        2 => {
            let k = norm_key(scope, map, args.get(0))?;
            let hit = map.delete(scope, k.into()) == Some(true);
            write_attr(scope, this, el, map);
            rv.set_bool(hit);
        }
        _ => {}
    }
});

/// Install `StylePropertyMapReadOnly` and `StylePropertyMap` and return the
/// shared `sctx` slot array for `htmlelement_api`.
pub(crate) fn install_stylemap_api<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let h: ObjHelpers = obj_helpers(scope, global)?;
    let sctx = v8::Array::new(scope, 3);
    priv_set(scope, global, PRIV_SCTX, sctx.into());

    // Private CSSStyleValue face (constructor.name === 'CSSStyleValue')
    let css_val_ctor = v8::Object::new(scope);
    set_str(scope, css_val_ctor, "name", "CSSStyleValue");
    let css_val_proto = v8::Object::new(scope);
    let ck = istr(scope, b"constructor");
    let _ = css_val_proto.define_own_property(
        scope,
        ck.into(),
        css_val_ctor.into(),
        PropertyAttribute::DONT_ENUM,
    );
    def_fn_ne(scope, css_val_proto, "toString", 0, cb_css_val_to_string);

    let _cb_d_0: v8::Local<v8::Value> =
        crate::webidl::core::v8_util::istr(scope, b"StylePropertyMapReadOnly").into();
    let (ro_ctor, ro_proto) = build_iface(
        scope,
        global,
        "StylePropertyMapReadOnly",
        0,
        crate::webidl::core::v8_util::cb_illegal_ctor_named,
        Some(_cb_d_0),
    )?;
    let _cb_d_1: v8::Local<v8::Value> =
        crate::webidl::core::v8_util::istr(scope, b"StylePropertyMap").into();
    let (mp_ctor, mp_proto) = build_sub_iface(
        scope,
        global,
        "StylePropertyMap",
        0,
        "StylePropertyMapReadOnly",
        crate::webidl::core::v8_util::cb_illegal_ctor_named,
        Some(_cb_d_1),
    )?;

    sctx.set_index(scope, 0, css_val_proto.into());
    sctx.set_index(scope, 1, ro_proto.into());
    sctx.set_index(scope, 2, mp_proto.into());

    // StylePropertyMapReadOnly.prototype: size, get, getAll, has, entries, forEach, keys, values
    if let Some(g) = make_native_fn(scope, cb_ro_size, "get size", 0, None) {
        let k: Local<Name> = istr(scope, b"size").into();
        define_accessor(scope, &h, ro_proto, k, Some(g), None, true, true);
    }
    define_method_on(scope, ro_proto, "get", 1, cb_ro_get, None);
    define_method_on(scope, ro_proto, "getAll", 1, cb_ro_get_all, None);
    define_method_on(scope, ro_proto, "has", 1, cb_ro_has, None);
    define_method_on(scope, ro_proto, "entries", 0, cb_ro_entries, None);
    define_method_on(scope, ro_proto, "forEach", 1, cb_ro_for_each, None);
    define_method_on(scope, ro_proto, "keys", 0, cb_ro_keys, None);
    define_method_on(scope, ro_proto, "values", 0, cb_ro_values, None);
    let ent_k = istr(scope, b"entries");
    if let Some(ent_fn) = ro_proto.get(scope, ent_k.into()) {
        let iter_sym = v8::Symbol::get_iterator(scope);
        let _ = ro_proto.define_own_property(
            scope,
            iter_sym.into(),
            ent_fn,
            PropertyAttribute::DONT_ENUM,
        );
    }
    seal_iface(scope, ro_ctor, ro_proto);

    // StylePropertyMap.prototype: append, clear, delete, set
    for (op, name, len) in [
        (0, "append", 2),
        (1, "clear", 0),
        (2, "delete", 1),
        (3, "set", 2),
    ] {
        let op_v: Local<v8::Value> = v8::Integer::new(scope, op).into();
        define_method_on(scope, mp_proto, name, len, cb_mp_mutate, Some(op_v));
    }
    seal_iface(scope, mp_ctor, mp_proto);

    Some(sctx)
}
