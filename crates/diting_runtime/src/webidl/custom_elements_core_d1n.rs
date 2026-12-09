//! Core helpers, Rust CE state bridge, and upgrade/disconnect walks for `custom_elements_d1n` (Phase D1n-1).

use super::blob_form_d1e::{call_global, get_prop, v8_str};
use super::convert::throw_type_error;
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use v8::Local;

pub(super) const CE_RESERVED: &[&str] = &[
    "annotation-xml",
    "color-profile",
    "font-face",
    "font-face-src",
    "font-face-uri",
    "font-face-format",
    "font-face-name",
    "missing-glyph",
];

// State array inside slot:
// 0: __ceUpgradeTarget (Value, initially null)
// 1: _ceRegObjects (Map: rid -> registry)
// 2: __ceBindsEver (bool)
// 3: origCreate (Document.prototype.createElement)
// 4: origNS (Document.prototype.createElementNS)
// 5: origShadow (Element.prototype.attachShadow)
pub(super) const ST_UPGRADE_TARGET: u32 = 0;
pub(super) const ST_REG_OBJECTS: u32 = 1;
pub(super) const ST_BINDS_EVER: u32 = 2;
pub(super) const ST_ORIG_CREATE: u32 = 3;
pub(super) const ST_ORIG_NS: u32 = 4;
pub(super) const ST_ORIG_SHADOW: u32 = 5;

#[inline]
pub(super) fn pack_data(slot: i32, op: i32) -> i32 {
    (slot << 6) | (op & 0x3F)
}

#[inline]
pub(super) fn unpack_slot(packed: i32) -> i32 {
    packed >> 6
}

#[inline]
pub(super) fn unpack_op(packed: i32) -> i32 {
    packed & 0x3F
}

pub(super) fn alloc_slot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    val: Local<v8::Value>,
) -> i32 {
    alloc_patch_slot(scope, global, val)
        .int32_value(scope)
        .unwrap_or(0)
}

pub(super) fn get_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    idx: i32,
) -> Option<Local<'s, v8::Value>> {
    let iv = v8::Integer::new(scope, idx);
    read_patch_slot(scope, iv.into())
}

pub(super) fn mk_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    data: i32,
) -> Local<'s, v8::Function> {
    let dv = v8::Integer::new(scope, data);
    make_native_fn(scope, cb, name, len, Some(dv.into())).unwrap()
}

pub(super) fn call_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = get_prop(scope, obj, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    f.call(scope, obj.into(), args)
}

pub(super) fn get_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    get_slot(scope, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(crate) fn is_valid_ce_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    let mut saw_hyphen = false;
    for c in chars {
        if c.is_ascii_uppercase() {
            return false;
        }
        if matches!(c, '\0' | '\t' | '\n' | '\u{000C}' | '\r' | ' ' | '/' | '>') {
            return false;
        }
        if c == '-' {
            saw_hyphen = true;
        }
    }
    saw_hyphen && !CE_RESERVED.contains(&name)
}

pub(super) fn is_constructor_ce(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    val: Local<v8::Value>,
) -> bool {
    if !val.is_function() {
        return false;
    }
    v8::tc_scope!(let tc, scope);
    let Some(refl) =
        get_prop(tc, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let Some(obj_ctor) = get_prop(tc, global, "Object") else {
        return false;
    };
    let empty = v8::Array::new(tc, 0);
    let ok = call_method(tc, refl, "construct", &[obj_ctor, empty.into(), val]).is_some();
    if tc.has_caught() {
        tc.reset();
        return false;
    }
    ok
}

pub(super) fn is_instance_of(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    val: Local<v8::Value>,
    ctor_name: &str,
) -> bool {
    let Ok(raw_obj) = Local::<v8::Object>::try_from(val) else {
        return false;
    };
    let Some(obj) = super::dispatch::unwrap_platform_proxy(scope, raw_obj) else {
        return false;
    };
    let Some(proto) = get_prop(scope, global, ctor_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let mut cur = obj.get_prototype(scope);
    while let Some(p) = cur {
        if p.is_null() {
            break;
        }
        if p.same_value(proto.into()) {
            return true;
        }
        cur = Local::<v8::Object>::try_from(p)
            .ok()
            .and_then(|o| o.get_prototype(scope));
    }
    false
}

pub(crate) fn ce_get(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    nid: i64,
) -> (bool, bool) {
    let cmd = v8_str(scope, "ce_query");
    let ns = v8_str(scope, &nid.to_string());
    if let Some(r) = call_global(scope, global, "_domParse", &[cmd.into(), ns.into()]) {
        if let Ok(outer) = Local::<v8::Array>::try_from(r) {
            if let Some(inner_v) = outer.get_index(scope, 0) {
                if let Ok(inner) = Local::<v8::Array>::try_from(inner_v) {
                    let up = inner
                        .get_index(scope, 0)
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    let conn = inner
                        .get_index(scope, 1)
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    return (up, conn);
                }
            }
        }
    }
    (false, false)
}

pub(super) fn ce_set(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    nid: i64,
    up: bool,
    conn: bool,
    rid: Option<i64>,
) {
    let mut payload = format!(
        "{}\0{}",
        if up { "1" } else { "0" },
        if conn { "1" } else { "0" }
    );
    if let Some(r) = rid {
        if r != 0 {
            payload.push('\0');
            payload.push_str(&r.to_string());
        }
    }
    let cmd = v8_str(scope, "ce_mark");
    let nv = v8::Number::new(scope, nid as f64);
    let pv = v8_str(scope, &payload);
    let _ = call_global(scope, global, "_dom", &[cmd.into(), nv.into(), pv.into()]);
}

pub(super) fn ce_registry_id(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    reg: Local<v8::Object>,
) -> i64 {
    if let Some(existing) = get_prop(scope, reg, "_ceRid") {
        if existing.boolean_value(scope) {
            return existing.number_value(scope).unwrap_or(0.0) as i64;
        }
    }
    let cmd = v8_str(scope, "ce_registry_alloc");
    let rid = call_global(scope, global, "_dom", &[cmd.into()])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0) as i64;
    let rv = v8::Number::new(scope, rid as f64);
    let key = v8_str(scope, "_ceRid");
    let _ = call_global(scope, global, "__def", &[reg.into(), key.into(), rv.into()]);
    if let Some(st) = get_state(scope, slot) {
        if let Some(map) = st
            .get_index(scope, ST_REG_OBJECTS)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, map, "set", &[rv.into(), reg.into()]);
        }
    }
    rid
}

pub(super) fn ce_set_upgraded(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    el: Local<v8::Object>,
    reg: Option<Local<v8::Object>>,
) {
    let nid = get_prop(scope, el, "_nid")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0) as i64;
    let (_, conn) = ce_get(scope, global, nid);
    let rid = reg.map(|r| ce_registry_id(scope, global, slot, r));
    ce_set(scope, global, nid, true, conn, rid);
}

pub(super) fn custom_registry_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ce = get_prop(scope, global, "customElements")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let reg =
        get_prop(scope, ce, "_registry").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let size = get_prop(scope, reg, "size")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if size > 0 {
        Some(reg)
    } else {
        None
    }
}

pub(super) fn ce_name_registered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
) -> bool {
    let Some(reg) = custom_registry_map(scope, global) else {
        return false;
    };
    let Some(ln) = get_prop(scope, el, "localName") else {
        return false;
    };
    call_method(scope, reg, "has", &[ln])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

pub(super) fn ce_get_binding<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    node: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let win_ce =
        get_prop(scope, global, "customElements").unwrap_or_else(|| v8::undefined(scope).into());
    let Ok(nobj) = Local::<v8::Object>::try_from(node) else {
        return win_ce;
    };
    if let Some(doc_cer) =
        get_prop(scope, nobj, "_customElementRegistry").filter(|v| v.is_object() && !v.is_null())
    {
        return doc_cer;
    }
    let fallback_ce = get_prop(scope, nobj, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|od| get_prop(scope, od, "_customElementRegistry"))
        .filter(|v| v.is_object() && !v.is_null())
        .unwrap_or(win_ce);
    let Some(nid_v) = get_prop(scope, nobj, "_nid").filter(|v| !v.is_null_or_undefined()) else {
        return fallback_ce;
    };
    let binds_ever = get_state(scope, slot)
        .and_then(|st| st.get_index(scope, ST_BINDS_EVER))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !binds_ever {
        return fallback_ce;
    }
    let cmd = v8_str(scope, "ce_bind_query");
    let r = call_global(scope, global, "_dom", &[cmd.into(), nid_v])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0) as i64;
    if r < 0 {
        return fallback_ce;
    }
    if r == 0 {
        return v8::null(scope).into();
    }
    if let Some(st) = get_state(scope, slot) {
        if let Some(map) = st
            .get_index(scope, ST_REG_OBJECTS)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let rv = v8::Number::new(scope, r as f64);
            if let Some(found) = call_method(scope, map, "get", &[rv.into()]) {
                if !found.is_undefined() {
                    return found;
                }
            }
        }
    }
    v8::null(scope).into()
}

pub(super) fn ce_bind(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    node: Local<v8::Value>,
    reg: Local<v8::Value>,
) {
    let Ok(nobj) = Local::<v8::Object>::try_from(node) else {
        return;
    };
    let Some(nid_v) = get_prop(scope, nobj, "_nid").filter(|v| !v.is_null_or_undefined()) else {
        return;
    };
    if let Some(st) = get_state(scope, slot) {
        let t = v8::Boolean::new(scope, true);
        st.set_index(scope, ST_BINDS_EVER, t.into());
    }
    let rid_str = if reg.is_null_or_undefined() {
        "0".to_string()
    } else if let Ok(robj) = Local::<v8::Object>::try_from(reg) {
        ce_registry_id(scope, global, slot, robj).to_string()
    } else {
        "0".to_string()
    };
    let cmd = v8_str(scope, "ce_bind");
    let rv = v8_str(scope, &rid_str);
    let _ = call_global(scope, global, "_dom", &[cmd.into(), nid_v, rv.into()]);
}

pub(super) fn upgrade_element(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot: i32,
    reg: Local<v8::Object>,
    el: Local<v8::Object>,
    cls: Local<v8::Value>,
) {
    let nid = get_prop(scope, el, "_nid")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0) as i64;
    if ce_get(scope, global, nid).0
        || get_prop(scope, el, "_ceFailed").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    ce_set_upgraded(scope, global, slot, el, Some(reg));
    v8::tc_scope!(let tc, scope);
    let orig_proto = el.get_prototype(tc);
    if let Ok(cls_obj) = Local::<v8::Object>::try_from(cls) {
        if let Some(proto) = get_prop(tc, cls_obj, "prototype") {
            let _ = el.set_prototype(tc, proto);
        }
        super::face_d1q::face_mark_if_needed(tc, global, el, cls_obj);
    }
    let prev = get_state(tc, slot)
        .and_then(|st| st.get_index(tc, ST_UPGRADE_TARGET))
        .unwrap_or_else(|| v8::null(tc).into());
    if let Some(st) = get_state(tc, slot) {
        st.set_index(tc, ST_UPGRADE_TARGET, el.into());
    }
    let mut ctor_err: Option<Local<v8::Value>> = None;
    {
        v8::tc_scope!(let inner_tc, tc);
        if let Some(refl) = get_prop(inner_tc, global, "Reflect")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let empty = v8::Array::new(inner_tc, 0);
            let _ = call_method(inner_tc, refl, "construct", &[cls, empty.into()]);
        }
        if inner_tc.has_caught() {
            ctor_err = inner_tc.exception();
            inner_tc.reset();
        }
    }
    if let Some(st) = get_state(tc, slot) {
        st.set_index(tc, ST_UPGRADE_TARGET, prev);
    }
    if let Some(ex) = ctor_err {
        ce_set(tc, global, nid, false, false, None);
        if let Some(op) = orig_proto {
            let _ = el.set_prototype(tc, op);
        }
        let bt = v8::Boolean::new(tc, true);
        super::htmlelem_core_d2::def_own_hidden(tc, el, "_ceFailed", bt.into());
        let _ = call_global(tc, global, "__diting_reportUncaughtError", &[ex]);
        if tc.has_caught() {
            tc.reset();
        }
        return;
    }

    let cmd = v8_str(tc, "ce_upgrade_attrs");
    let ns = v8_str(tc, &nid.to_string());
    if let Some(ua_v) = call_global(tc, global, "_domParse", &[cmd.into(), ns.into()]) {
        if let Ok(ua_arr) = Local::<v8::Array>::try_from(ua_v) {
            for i in 0..ua_arr.length() {
                if let Some(row) = ua_arr
                    .get_index(tc, i)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let a0 = row
                        .get_index(tc, 0)
                        .unwrap_or_else(|| v8::undefined(tc).into());
                    let a1 = row
                        .get_index(tc, 1)
                        .unwrap_or_else(|| v8::undefined(tc).into());
                    let a2 = row
                        .get_index(tc, 2)
                        .unwrap_or_else(|| v8::undefined(tc).into());
                    let a3 = row
                        .get_index(tc, 3)
                        .unwrap_or_else(|| v8::undefined(tc).into());
                    if get_prop(tc, global, "__diting_ceAttrInvoke")
                        .map(|v| v.is_function())
                        .unwrap_or(false)
                    {
                        let _ = call_global(
                            tc,
                            global,
                            "__diting_ceAttrInvoke",
                            &[el.into(), a0, a1, a2, a3],
                        );
                    }
                }
            }
        }
    }
    let connected = get_prop(tc, el, "isConnected")
        .map(|v| v.boolean_value(tc))
        .unwrap_or(false);
    if connected {
        ce_set(tc, global, nid, true, true, None);
        if get_prop(tc, el, "connectedCallback")
            .map(|v| v.is_function())
            .unwrap_or(false)
        {
            v8::tc_scope!(let cb_tc, tc);
            let _ = call_method(cb_tc, el, "connectedCallback", &[]);
            if cb_tc.has_caught() {
                cb_tc.reset();
            }
        }
    } else {
        ce_set_upgraded(tc, global, slot, el, Some(reg));
    }
    super::face_d1q::sync_face_form_one(tc, global, el);
    super::face_d1q::sync_face_disabled_one(tc, el);
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn ce_upgrade_from(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
    reg_v: Local<v8::Value>,
    name: &str,
) {
    let Ok(reg) = Local::<v8::Object>::try_from(reg_v) else {
        return;
    };
    let Some(map) =
        get_prop(scope, reg, "_registry").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let low = v8_str(scope, &name.to_ascii_lowercase());
    let Some(cls) = call_method(scope, map, "get", &[low.into()]) else {
        return;
    };
    if cls.boolean_value(scope) {
        let nid = get_prop(scope, el, "_nid")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0) as i64;
        if !ce_get(scope, global, nid).0 {
            let _ = call_method(scope, reg, "_upgradeElement", &[el.into(), cls]);
        }
    }
}

pub(super) fn ce_option<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    options: Local<'s, v8::Value>,
    fn_name: &str,
    iface: &str,
    dict: &str,
) -> Option<Option<Local<'s, v8::Value>>> {
    if options.is_null_or_undefined() {
        return Some(None);
    }
    let Ok(opt_obj) = Local::<v8::Object>::try_from(options) else {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{fn_name}' on '{iface}': The provided value is not of type '{dict}'."
            ),
        );
        return None;
    };
    let key = v8_str(scope, "customElementRegistry");
    if !opt_obj.has_own_property(scope, key.into()).unwrap_or(false) {
        return Some(None);
    }
    let v = get_prop(scope, opt_obj, "customElementRegistry")
        .unwrap_or_else(|| v8::undefined(scope).into());
    if v.is_null() || is_instance_of(scope, global, v, "CustomElementRegistry") {
        return Some(Some(v));
    }
    throw_type_error(
        scope,
        &format!(
            "Failed to execute '{fn_name}' on '{iface}': Failed to read the 'customElementRegistry' property from '{dict}': Failed to convert value to 'CustomElementRegistry'."
        ),
    );
    None
}

pub(super) fn fire_disconnected(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    el: Local<v8::Object>,
) {
    let nid = get_prop(scope, el, "_nid")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0) as i64;
    let (up, conn) = ce_get(scope, global, nid);
    if !conn {
        return;
    }
    ce_set(scope, global, nid, up, false, None);
    if get_prop(scope, el, "disconnectedCallback")
        .map(|v| v.is_function())
        .unwrap_or(false)
    {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, el, "disconnectedCallback", &[]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}
