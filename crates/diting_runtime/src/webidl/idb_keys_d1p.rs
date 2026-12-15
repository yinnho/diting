//! Phase D1p: Native IndexedDB state, error faces, key validation/comparison/encoding,
//! key paths, and live `DOMStringList` Proxy.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, RawCb,
};

pub(crate) fn idb_keys_external_refs() -> [RawCb; 9] {
    [
        cb_idb_illegal_ctor,
        cb_strlist_item,
        cb_strlist_contains,
        cb_strlist_iter,
        cb_strlist_px_get,
        cb_strlist_px_has,
        cb_strlist_px_own_keys,
        cb_strlist_px_gopd,
        cb_idb_on_acc,
    ]
}

// Indices inside the `__diting_idb_st` Array:
pub(super) const WM_RQ: u32 = 0;
pub(super) const WM_TX: u32 = 1;
pub(super) const WM_DB: u32 = 2;
pub(super) const WM_OS: u32 = 3;
pub(super) const WM_IX: u32 = 4;
pub(super) const WM_CU: u32 = 5;
pub(super) const WM_KR: u32 = 6;
pub(super) const WM_RC: u32 = 7;
pub(super) const WM_FA: u32 = 8;
pub(super) const WM_PARENTS: u32 = 9;
pub(super) const MAP_REGISTRY: u32 = 10;
pub(super) const RX_IDENT: u32 = 11;

pub(super) const IDB_KEYERR: &str = "The parameter is not a valid key.";
pub(super) const IDB_DIRS: [&str; 4] = ["next", "nextunique", "prev", "prevunique"];

pub(super) fn idb_st<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    get_prop(scope, global, "__diting_idb_st").and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(super) fn idb_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    idb_st(scope, global)?
        .get_index(scope, idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) use super::convert::throw_type_error as throw_type_err;

pub(super) fn idb_err<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    msg: &str,
) -> Local<'s, v8::Value> {
    let m = if msg.is_empty() { name } else { msg };
    if let Some(ctor) = get_prop(scope, global, "DOMException")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mv = v8_str(scope, m);
        let nv = v8_str(scope, name);
        v8::tc_scope!(let tc, scope);
        if let Some(ex) = ctor.new_instance(tc, &[mv.into(), nv.into()]) {
            return ex.into();
        }
    }
    let mv = v8_str(scope, m);
    let err = v8::Exception::error(scope, mv);
    if let Ok(eo) = Local::<v8::Object>::try_from(err) {
        let nv = v8_str(scope, name);
        set_prop(scope, eo, "name", nv.into());
    }
    err
}

pub(super) fn idb_ex<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    meth: &str,
    iface: &str,
    msg: &str,
) -> Local<'s, v8::Value> {
    let full = format!("Failed to execute '{meth}' on '{iface}': {msg}");
    idb_err(scope, global, name, &full)
}

pub(super) fn throw_idb_err(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    msg: &str,
) {
    let e = idb_err(scope, global, name, msg);
    scope.throw_exception(e);
}

pub(super) fn throw_idb_ex(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    meth: &str,
    iface: &str,
    msg: &str,
) {
    let e = idb_ex(scope, global, name, meth, iface, msg);
    scope.throw_exception(e);
}

pub(super) fn idb_argc(
    scope: &mut v8::PinScope<'_, '_>,
    argc: i32,
    need: i32,
    meth: &str,
    iface: &str,
) -> bool {
    if argc < need {
        let plural = if need > 1 { "s" } else { "" };
        throw_type_err(
            scope,
            &format!(
                "Failed to execute '{meth}' on '{iface}': {need} argument{plural} required, but only {argc} present."
            ),
        );
        return false;
    }
    true
}

pub(super) fn idb_brand<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    wm_idx: u32,
    self_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if self_val.is_null_or_undefined() || (!self_val.is_object() && !self_val.is_function()) {
        throw_type_err(scope, "Illegal invocation");
        return None;
    }
    let Some(wm) = idb_wm(scope, global, wm_idx) else {
        throw_type_err(scope, "Illegal invocation");
        return None;
    };
    let Some(s) = wm_get(scope, wm, self_val).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        throw_type_err(scope, "Illegal invocation");
        return None;
    };
    Some(s)
}

pub(super) fn js_to_string(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> Option<String> {
    val.to_string(scope).map(|s| s.to_rust_string_lossy(scope))
}

pub(super) fn js_to_v8_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::String>> {
    val.to_string(scope)
}

pub(super) fn v8_str_utf16(scope: &mut v8::PinScope<'_, '_>, s: Local<'_, v8::String>) -> Vec<u16> {
    let mut buf = vec![0u16; s.length()];
    s.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    buf
}

pub(super) fn idb_enum(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    list: &[&str],
    type_name: &str,
    ctx: &str,
) -> Option<String> {
    let s = js_to_string(scope, val)?;
    if !list.contains(&s.as_str()) {
        throw_type_err(
            scope,
            &format!(
                "{ctx}The provided value '{s}' is not a valid enum value of type {type_name}."
            ),
        );
        return None;
    }
    Some(s)
}

pub(super) fn mint_proto_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface_name: &str,
) -> Option<Local<'s, v8::Object>> {
    let p = get_prop(scope, global, iface_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))?;
    let oc =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, oc, "create", &[p]).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn inherit_iface(
    scope: &mut v8::PinScope<'_, '_>,
    ctor: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    parent_ctor: Option<Local<'_, v8::Object>>,
) {
    if let Some(sup) = parent_ctor {
        let _ = ctor.set_prototype(scope, sup.into());
        if let Some(sup_p) = get_prop(scope, sup, "prototype") {
            let _ = proto.set_prototype(scope, sup_p);
        }
    }
}

pub(super) fn def_pub_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    len: i32,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    if let Some(f) = make_native_fn(scope, cb, name, len, data) {
        let k = v8_str(scope, name);
        let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
    }
}

pub(super) unsafe extern "C" fn cb_idb_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let name = if args.data().is_string() {
        args.data().to_rust_string_lossy(scope)
    } else {
        Local::<v8::Object>::try_from(args.new_target())
            .ok()
            .and_then(|o| get_prop(scope, o, "name"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "IDBRequest".to_string())
    };
    if !args.is_construct_call() {
        throw_type_err(
            scope,
            &format!("Class constructor {name} cannot be invoked without 'new'"),
        );
        return;
    }
    throw_type_err(
        scope,
        &format!("Failed to construct '{name}': Illegal constructor"),
    );
}

pub(super) unsafe extern "C" fn cb_idb_on_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let wm_idx = cfg
        .get_index(scope, 0)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let ev_type = cfg
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let is_set = cfg
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let Some(st) = idb_brand(scope, global, wm_idx, args.this().into()) else {
        return;
    };
    let Some(h) = get_prop(scope, st, "h").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set_null();
        return;
    };
    if is_set {
        let v = args.get(0);
        let store_v: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        set_prop(scope, h, &ev_type, store_v);
    } else {
        let cur = get_prop(scope, h, &ev_type).filter(|v| v.is_function());
        match cur {
            Some(f) => rv.set(f),
            None => rv.set_null(),
        }
    }
}

pub(super) fn install_idb_handlers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    wm_idx: u32,
    types: &[&str],
) {
    for &ty in types {
        let g_cfg = v8::Array::new(scope, 3);
        let wi = v8::Integer::new_from_unsigned(scope, wm_idx);
        let tv = v8_str(scope, ty);
        let fls = v8::Boolean::new(scope, false);
        let tru = v8::Boolean::new(scope, true);
        g_cfg.set_index(scope, 0, wi.into());
        g_cfg.set_index(scope, 1, tv.into());
        g_cfg.set_index(scope, 2, fls.into());
        let g_slot = alloc_patch_slot(scope, global, g_cfg.into());

        let s_cfg = v8::Array::new(scope, 3);
        s_cfg.set_index(scope, 0, wi.into());
        s_cfg.set_index(scope, 1, tv.into());
        s_cfg.set_index(scope, 2, tru.into());
        let s_slot = alloc_patch_slot(scope, global, s_cfg.into());

        let prop = format!("on{ty}");
        let gname = format!("get {prop}");
        let sname = format!("set {prop}");
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_idb_on_acc, &gname, 0, Some(g_slot)),
            make_native_fn(scope, cb_idb_on_acc, &sname, 1, Some(s_slot)),
        ) {
            def_acc_on(scope, global, proto, &prop, gf, Some(sf));
        }
    }
}

// ============================================================================
// Keys: validation, comparison, string encoding, cloning
// ============================================================================

fn is_binary_key(val: Local<'_, v8::Value>) -> bool {
    val.is_array_buffer() || val.is_array_buffer_view()
}

pub(super) fn idb_bytes(_scope: &mut v8::PinScope<'_, '_>, k: Local<'_, v8::Value>) -> Vec<u8> {
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(k) {
        let bs = ab.get_backing_store();
        return bs.iter().map(|c| c.get()).collect();
    }
    if let Ok(vw) = Local::<v8::ArrayBufferView>::try_from(k) {
        let len = vw.byte_length();
        let mut out = vec![0u8; len];
        let n = vw.copy_contents(&mut out);
        out.truncate(n);
        return out;
    }
    Vec::new()
}

pub(super) fn idb_rank(val: Local<'_, v8::Value>) -> u8 {
    if val.is_number() {
        0
    } else if val.is_date() {
        1
    } else if val.is_string() {
        2
    } else if val.is_array() {
        4
    } else if is_binary_key(val) {
        3
    } else {
        5
    }
}

const MAX_IDB_KEY_DEPTH: usize = 128;

pub(super) fn idb_valid_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    k: Local<'s, v8::Value>,
    seen: &mut Vec<Local<'s, v8::Array>>,
) -> bool {
    idb_valid_key_checked(scope, k, seen).unwrap_or(false)
}

pub(super) fn idb_valid_key_checked<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    k: Local<'s, v8::Value>,
    seen: &mut Vec<Local<'s, v8::Array>>,
) -> Result<bool, ()> {
    if k.is_number() {
        return Ok(k.number_value(scope).is_some_and(|n| !n.is_nan()));
    }
    if k.is_string() {
        return Ok(true);
    }
    if let Ok(dt) = Local::<v8::Date>::try_from(k) {
        return Ok(!dt.value_of().is_nan());
    }
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(k) {
        return Ok(!ab.was_detached());
    }
    if let Ok(vw) = Local::<v8::ArrayBufferView>::try_from(k) {
        return Ok(vw.buffer(scope).is_some_and(|ab| !ab.was_detached()));
    }
    if let Ok(arr) = Local::<v8::Array>::try_from(k) {
        if seen.len() >= MAX_IDB_KEY_DEPTH || seen.iter().any(|s| s.strict_equals(arr.into())) {
            return Ok(false);
        }
        seen.push(arr);
        let len = arr.length();
        for i in 0..len {
            let iv = v8::Integer::new_from_unsigned(scope, i);
            let (has_idx, has_err): (bool, Option<Local<v8::Value>>) = {
                v8::tc_scope!(let tc, scope);
                let r = arr.has(tc, iv.into()).unwrap_or(false);
                if tc.has_caught() {
                    let e = tc.exception();
                    tc.reset();
                    (false, e)
                } else {
                    (r, None)
                }
            };
            if let Some(ex) = has_err {
                seen.pop();
                scope.throw_exception(ex);
                return Err(());
            }
            if !has_idx {
                seen.pop();
                return Ok(false);
            }
            let (el_opt, get_err): (Option<Local<'s, v8::Value>>, Option<Local<v8::Value>>) = {
                v8::tc_scope!(let tc, scope);
                let r = arr.get_index(tc, i);
                if tc.has_caught() {
                    let e = tc.exception();
                    tc.reset();
                    (None, e)
                } else {
                    (r, None)
                }
            };
            if let Some(ex) = get_err {
                seen.pop();
                scope.throw_exception(ex);
                return Err(());
            }
            let Some(el) = el_opt else {
                seen.pop();
                return Ok(false);
            };
            match idb_valid_key_checked(scope, el, seen) {
                Ok(true) => {}
                Ok(false) => {
                    seen.pop();
                    return Ok(false);
                }
                Err(()) => {
                    seen.pop();
                    return Err(());
                }
            }
        }
        seen.pop();
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn idb_cmp(
    scope: &mut v8::PinScope<'_, '_>,
    a: Local<'_, v8::Value>,
    b: Local<'_, v8::Value>,
) -> i32 {
    idb_cmp_rec(scope, a, b, 0)
}

fn idb_cmp_rec(
    scope: &mut v8::PinScope<'_, '_>,
    a: Local<'_, v8::Value>,
    b: Local<'_, v8::Value>,
    depth: usize,
) -> i32 {
    if depth >= MAX_IDB_KEY_DEPTH {
        return 0;
    }
    let ra = idb_rank(a);
    let rb = idb_rank(b);
    if ra != rb {
        return if ra < rb { -1 } else { 1 };
    }
    match ra {
        0 => {
            let na = a.number_value(scope).unwrap_or(0.0);
            let nb = b.number_value(scope).unwrap_or(0.0);
            if na < nb {
                -1
            } else if na > nb {
                1
            } else {
                0
            }
        }
        1 => {
            let na = Local::<v8::Date>::try_from(a)
                .map(|d| d.value_of())
                .unwrap_or(0.0);
            let nb = Local::<v8::Date>::try_from(b)
                .map(|d| d.value_of())
                .unwrap_or(0.0);
            if na < nb {
                -1
            } else if na > nb {
                1
            } else {
                0
            }
        }
        2 => {
            // UTF-16 code-unit comparison (matches JS `<` / `>`)
            let sa = Local::<v8::String>::try_from(a).ok();
            let sb = Local::<v8::String>::try_from(b).ok();
            let (Some(sa), Some(sb)) = (sa, sb) else {
                return 0;
            };
            let mut va = vec![0u16; sa.length()];
            let mut vb = vec![0u16; sb.length()];
            sa.write_v2(scope, 0, &mut va, v8::WriteFlags::empty());
            sb.write_v2(scope, 0, &mut vb, v8::WriteFlags::empty());
            match va.cmp(&vb) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Greater => 1,
                std::cmp::Ordering::Equal => 0,
            }
        }
        3 => {
            let xa = idb_bytes(scope, a);
            let xb = idb_bytes(scope, b);
            match xa.cmp(&xb) {
                std::cmp::Ordering::Less => -1,
                std::cmp::Ordering::Greater => 1,
                std::cmp::Ordering::Equal => 0,
            }
        }
        4 => {
            let Ok(aa) = Local::<v8::Array>::try_from(a) else {
                return 0;
            };
            let Ok(ab) = Local::<v8::Array>::try_from(b) else {
                return 0;
            };
            let la = aa.length();
            let lb = ab.length();
            let n = la.min(lb);
            for i in 0..n {
                let ea = aa
                    .get_index(scope, i)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let eb = ab
                    .get_index(scope, i)
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let c = idb_cmp_rec(scope, ea, eb, depth + 1);
                if c != 0 {
                    return c;
                }
            }
            if la < lb {
                -1
            } else if la > lb {
                1
            } else {
                0
            }
        }
        _ => 0,
    }
}

pub(super) fn idb_enc(scope: &mut v8::PinScope<'_, '_>, k: Local<'_, v8::Value>) -> String {
    idb_enc_rec(scope, k, 0)
}

fn idb_enc_rec(scope: &mut v8::PinScope<'_, '_>, k: Local<'_, v8::Value>, depth: usize) -> String {
    if depth >= MAX_IDB_KEY_DEPTH {
        return String::new();
    }
    match idb_rank(k) {
        0 => {
            let n = k.number_value(scope).unwrap_or(0.0);
            let norm = if n == 0.0 { 0.0 } else { n };
            let nv = v8::Number::new(scope, norm);
            let s = nv
                .to_string(scope)
                .map(|x| x.to_rust_string_lossy(scope))
                .unwrap_or_else(|| norm.to_string());
            format!("n{s}")
        }
        1 => {
            let ms = Local::<v8::Date>::try_from(k)
                .map(|d| d.value_of())
                .unwrap_or(0.0);
            let norm = if ms == 0.0 { 0.0 } else { ms };
            let nv = v8::Number::new(scope, norm);
            let s = nv
                .to_string(scope)
                .map(|x| x.to_rust_string_lossy(scope))
                .unwrap_or_else(|| norm.to_string());
            format!("d{s}")
        }
        2 => format!("s{}", k.to_rust_string_lossy(scope)),
        3 => {
            let bs = idb_bytes(scope, k);
            let joined: Vec<String> = bs.into_iter().map(|b| b.to_string()).collect();
            format!("b{}", joined.join(","))
        }
        _ => {
            let mut items = Vec::new();
            if let Ok(arr) = Local::<v8::Array>::try_from(k) {
                for i in 0..arr.length() {
                    if let Some(el) = arr.get_index(scope, i) {
                        let es = idb_enc_rec(scope, el, depth + 1);
                        let v8e = v8_str(scope, &es);
                        if let Some(js) = v8::json::stringify(scope, v8e.into()) {
                            items.push(js.to_rust_string_lossy(scope));
                        }
                    }
                }
            }
            format!("a[{}]", items.join(","))
        }
    }
}

pub(super) fn idb_clone_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    k: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    idb_clone_key_rec(scope, k, 0)
}

fn idb_clone_key_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    k: Local<'s, v8::Value>,
    depth: usize,
) -> Local<'s, v8::Value> {
    if depth >= MAX_IDB_KEY_DEPTH {
        return k;
    }
    match idb_rank(k) {
        1 => {
            let ms = Local::<v8::Date>::try_from(k)
                .map(|d| d.value_of())
                .unwrap_or(0.0);
            v8::Date::new(scope, ms).map(|d| d.into()).unwrap_or(k)
        }
        3 => {
            let bs = idb_bytes(scope, k);
            let ab = v8::ArrayBuffer::new(scope, bs.len());
            let store = ab.get_backing_store();
            for (i, &b) in bs.iter().enumerate() {
                store[i].set(b);
            }
            ab.into()
        }
        4 => {
            if let Ok(arr) = Local::<v8::Array>::try_from(k) {
                let len = arr.length();
                let out = v8::Array::new(scope, len as i32);
                for i in 0..len {
                    if let Some(el) = arr.get_index(scope, i) {
                        let cl = idb_clone_key_rec(scope, el, depth + 1);
                        let ik = v8_str(scope, &i.to_string());
                        let _ = out.create_data_property(scope, ik.into(), cl);
                    }
                }
                return out.into();
            }
            k
        }
        _ => k,
    }
}

// ============================================================================
// Key paths
// ============================================================================

fn ident_test(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, part: &str) -> bool {
    if part.is_empty() {
        return false;
    }
    let Some(rx) = idb_st(scope, global)
        .and_then(|a| a.get_index(scope, RX_IDENT))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let pv = v8_str(scope, part);
    call_method(scope, rx, "test", &[pv.into()]).is_some_and(|v| v.boolean_value(scope))
}

fn valid_single_path(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    s: &str,
) -> bool {
    if s.is_empty() {
        return true;
    }
    s.split('.').all(|seg| ident_test(scope, global, seg))
}

pub(super) fn idb_valid_path(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    p: Local<'_, v8::Value>,
) -> bool {
    if p.is_string() {
        let s = p.to_rust_string_lossy(scope);
        return valid_single_path(scope, global, &s);
    }
    if let Ok(arr) = Local::<v8::Array>::try_from(p) {
        let len = arr.length();
        if len == 0 {
            return false;
        }
        for i in 0..len {
            let Some(el) = arr.get_index(scope, i) else {
                return false;
            };
            if !el.is_string() {
                return false;
            }
            let s = el.to_rust_string_lossy(scope);
            if !valid_single_path(scope, global, &s) {
                return false;
            }
        }
        return true;
    }
    false
}

pub(super) fn idb_extract<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kp: Local<'_, v8::Value>,
    value: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    idb_extract_rec(scope, global, kp, value, 0).ok().flatten()
}

pub(super) fn idb_extract_checked<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kp: Local<'_, v8::Value>,
    value: Local<'s, v8::Value>,
) -> Result<Option<Local<'s, v8::Value>>, ()> {
    idb_extract_rec(scope, global, kp, value, 0)
}

fn idb_extract_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kp: Local<'_, v8::Value>,
    value: Local<'s, v8::Value>,
    depth: usize,
) -> Result<Option<Local<'s, v8::Value>>, ()> {
    if depth >= MAX_IDB_KEY_DEPTH {
        return Ok(None);
    }
    if let Ok(arr) = Local::<v8::Array>::try_from(kp) {
        let len = arr.length();
        let out = v8::Array::new(scope, len as i32);
        for i in 0..len {
            let Some(sub) = arr.get_index(scope, i) else {
                return Ok(None);
            };
            let Some(k) = idb_extract_rec(scope, global, sub, value, depth + 1)? else {
                return Ok(None);
            };
            if k.is_undefined() {
                return Ok(None);
            }
            let ik = v8_str(scope, &i.to_string());
            let _ = out.create_data_property(scope, ik.into(), k);
        }
        return Ok(Some(out.into()));
    }
    let kp_str = kp.to_rust_string_lossy(scope);
    if kp_str.is_empty() {
        return Ok(Some(value));
    }
    let op_has = get_prop(scope, global, "Object")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|o| get_prop(scope, o, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| get_prop(scope, p, "hasOwnProperty"))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());

    let mut cur = value;
    for part in kp_str.split('.') {
        if cur.is_null_or_undefined() {
            return Ok(None);
        }
        if cur.is_string() && part == "length" {
            let slen = Local::<v8::String>::try_from(cur)
                .map(|s| s.length() as i32)
                .unwrap_or(0);
            cur = v8::Integer::new(scope, slen).into();
            continue;
        }
        if !cur.is_object() && !cur.is_function() {
            return Ok(None);
        }
        let Ok(obj) = Local::<v8::Object>::try_from(cur) else {
            return Ok(None);
        };
        let is_special = matches!(part, "size" | "type")
            && get_prop(scope, global, "Blob")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|c| cur.instance_of(scope, c).unwrap_or(false))
            || matches!(part, "name" | "lastModified")
                && get_prop(scope, global, "File")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .is_some_and(|c| cur.instance_of(scope, c).unwrap_or(false));
        let pk = v8_str(scope, part);
        if !is_special {
            let has_own = if let Some(hf) = op_has {
                hf.call(scope, obj.into(), &[pk.into()])
                    .is_some_and(|v| v.boolean_value(scope))
            } else {
                obj.has_own_property(scope, pk.into()).unwrap_or(false)
            };
            if !has_own {
                return Ok(None);
            }
        }
        let (got, err_opt): (Option<Local<'s, v8::Value>>, Option<Local<v8::Value>>) = {
            v8::tc_scope!(let tc, scope);
            let r = obj.get(tc, pk.into());
            if tc.has_caught() {
                let e = tc.exception();
                tc.reset();
                (None, e)
            } else {
                (r, None)
            }
        };
        if let Some(ex) = err_opt {
            scope.throw_exception(ex);
            return Err(());
        }
        let Some(next) = got else {
            return Ok(None);
        };
        cur = next;
    }
    if cur.is_undefined() {
        Ok(None)
    } else {
        Ok(Some(cur))
    }
}

pub(super) fn idb_can_inject(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kp: Local<'_, v8::Value>,
    value: Local<'_, v8::Value>,
) -> bool {
    if value.is_null_or_undefined() || !value.is_object() || value.is_function() {
        return false;
    }
    let Ok(mut o) = Local::<v8::Object>::try_from(value) else {
        return false;
    };
    let s = kp.to_rust_string_lossy(scope);
    let parts: Vec<&str> = s.split('.').collect();
    if parts.is_empty() {
        return false;
    }
    let op_has = get_prop(scope, global, "Object")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ob| get_prop(scope, ob, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| get_prop(scope, p, "hasOwnProperty"))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());

    for &part in &parts[..parts.len() - 1] {
        let pk = v8_str(scope, part);
        let has_own = if let Some(hf) = op_has {
            hf.call(scope, o.into(), &[pk.into()])
                .is_some_and(|v| v.boolean_value(scope))
        } else {
            o.has_own_property(scope, pk.into()).unwrap_or(false)
        };
        if !has_own {
            return true;
        }
        let Some(next) = o.get(scope, pk.into()) else {
            return false;
        };
        if next.is_null_or_undefined() || !next.is_object() || next.is_function() {
            return false;
        }
        let Ok(no) = Local::<v8::Object>::try_from(next) else {
            return false;
        };
        o = no;
    }
    true
}

pub(super) fn idb_inject(
    scope: &mut v8::PinScope<'_, '_>,
    kp: Local<'_, v8::Value>,
    value: Local<'_, v8::Value>,
    key: Local<'_, v8::Value>,
) -> bool {
    if value.is_null_or_undefined() || !value.is_object() || value.is_function() {
        return false;
    }
    let Ok(mut o) = Local::<v8::Object>::try_from(value) else {
        return false;
    };
    let s = kp.to_rust_string_lossy(scope);
    let parts: Vec<&str> = s.split('.').collect();
    for &part in &parts[..parts.len().saturating_sub(1)] {
        let pk = v8_str(scope, part);
        let has_own = o.has_own_property(scope, pk.into()).unwrap_or(false);
        let cur = if has_own {
            o.get(scope, pk.into())
                .unwrap_or_else(|| v8::undefined(scope).into())
        } else {
            v8::undefined(scope).into()
        };
        let next_v = if cur.is_undefined() {
            let sub = v8::Object::new(scope);
            let _ = o.create_data_property(scope, pk.into(), sub.into());
            sub.into()
        } else {
            cur
        };
        if next_v.is_null_or_undefined() || !next_v.is_object() || next_v.is_function() {
            return false;
        }
        let Ok(no) = Local::<v8::Object>::try_from(next_v) else {
            return false;
        };
        o = no;
    }
    if let Some(&last) = parts.last() {
        let lk = v8_str(scope, last);
        let _ = o.create_data_property(scope, lk.into(), key);
        return true;
    }
    false
}

// ============================================================================
// Live `DOMStringList` Proxy
// ============================================================================
// `view_desc` is an Array `[kind, owner_obj]`:
//   kind = 0: IDBTransaction (`t.mode === 'versionchange' ? t.rec.stores.keys() : t.scope`)
//   kind = 1: IDBDatabase (`d.rec.stores.keys()`)
//   kind = 2: IDBObjectStore (`s.srec.indexes.keys()`)

fn eval_strlist_view<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    desc: Local<'_, v8::Array>,
) -> Vec<Local<'s, v8::String>> {
    let kind = desc
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(owner) = desc.get_index(scope, 1) else {
        return Vec::new();
    };
    let mut names: Vec<Local<'s, v8::String>> = Vec::new();
    let push_s = |sc: &mut v8::PinScope<'s, '_>,
                  v: Local<'s, v8::Value>,
                  out: &mut Vec<Local<'s, v8::String>>| {
        if let Some(s) = v.to_string(sc) {
            out.push(s);
        }
    };
    match kind {
        0 => {
            if let Some(t) = idb_wm(scope, global, WM_TX)
                .and_then(|wm| wm_get(scope, wm, owner))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(fs) = get_prop(scope, t, "finalScope")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for i in 0..fs.length() {
                        if let Some(k) = fs.get_index(scope, i) {
                            push_s(scope, k, &mut names);
                        }
                    }
                } else {
                    let is_vc = get_prop(scope, t, "mode")
                        .is_some_and(|v| v.to_rust_string_lossy(scope) == "versionchange");
                    if is_vc {
                        if let Some(stores) = get_prop(scope, t, "rec")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|r| get_prop(scope, r, "stores"))
                            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                        {
                            let arr = stores.as_array(scope);
                            let mut i = 0;
                            while i < arr.length() {
                                if let Some(k) = arr.get_index(scope, i) {
                                    push_s(scope, k, &mut names);
                                }
                                i += 2;
                            }
                        }
                    } else if let Some(sc) =
                        get_prop(scope, t, "scope").and_then(|v| Local::<v8::Set>::try_from(v).ok())
                    {
                        let arr = sc.as_array(scope);
                        for i in 0..arr.length() {
                            if let Some(k) = arr.get_index(scope, i) {
                                push_s(scope, k, &mut names);
                            }
                        }
                    }
                }
            }
        }
        1 => {
            if let Some(d) = idb_wm(scope, global, WM_DB)
                .and_then(|wm| wm_get(scope, wm, owner))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(fs) = get_prop(scope, d, "finalStores")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for i in 0..fs.length() {
                        if let Some(k) = fs.get_index(scope, i) {
                            push_s(scope, k, &mut names);
                        }
                    }
                } else if let Some(stores) = get_prop(scope, d, "rec")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|r| get_prop(scope, r, "stores"))
                    .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                {
                    let arr = stores.as_array(scope);
                    let mut i = 0;
                    while i < arr.length() {
                        if let Some(k) = arr.get_index(scope, i) {
                            push_s(scope, k, &mut names);
                        }
                        i += 2;
                    }
                }
            }
        }
        2 => {
            if let Some(s) = idb_wm(scope, global, WM_OS)
                .and_then(|wm| wm_get(scope, wm, owner))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if !get_prop(scope, s, "deleted").is_some_and(|v| v.boolean_value(scope)) {
                    if let Some(ixs) = get_prop(scope, s, "srec")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|sr| get_prop(scope, sr, "indexes"))
                        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                    {
                        let arr = ixs.as_array(scope);
                        let mut i = 0;
                        while i < arr.length() {
                            if let Some(k) = arr.get_index(scope, i) {
                                push_s(scope, k, &mut names);
                            }
                            i += 2;
                        }
                    }
                }
            }
        }
        3 => {
            if let Ok(arr) = Local::<v8::Array>::try_from(owner) {
                for i in 0..arr.length() {
                    if let Some(v) = arr.get_index(scope, i) {
                        push_s(scope, v, &mut names);
                    }
                }
            }
            return names;
        }
        _ => {}
    }
    let mut keyed: Vec<(Vec<u16>, Local<'s, v8::String>)> = names
        .into_iter()
        .map(|s| (v8_str_utf16(scope, s), s))
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    keyed.into_iter().map(|(_, s)| s).collect()
}

fn parse_canonical_idx(s: &str) -> Option<usize> {
    if s == "0" {
        return Some(0);
    }
    let b = s.as_bytes();
    if b.is_empty() || b[0] == b'0' || !b.iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse::<usize>().ok()
}

unsafe extern "C" fn cb_strlist_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !idb_argc(scope, args.length(), 1, "item", "DOMStringList") {
        return;
    }
    let Some(idx_u) = args.get(0).uint32_value(scope) else {
        return;
    };
    let Ok(desc) = Local::<v8::Array>::try_from(args.data()) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let list = eval_strlist_view(scope, global, desc);
    let idx = idx_u as usize;
    if idx < list.len() {
        rv.set(list[idx].into());
    } else {
        rv.set_null();
    }
}

unsafe extern "C" fn cb_strlist_contains(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !idb_argc(scope, args.length(), 1, "contains", "DOMStringList") {
        return;
    }
    let Ok(desc) = Local::<v8::Array>::try_from(args.data()) else {
        rv.set_bool(false);
        return;
    };
    let Some(s) = js_to_v8_string(scope, args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let list = eval_strlist_view(scope, global, desc);
    rv.set_bool(list.iter().any(|x| x.strict_equals(s.into())));
}

unsafe extern "C" fn cb_strlist_iter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(desc) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let list = eval_strlist_view(scope, global, desc);
    let arr = v8::Array::new(scope, list.len() as i32);
    for (i, s) in list.into_iter().enumerate() {
        arr.set_index(scope, i as u32, s.into());
    }
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(it_fn) = arr
        .get(scope, sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(it) = it_fn.call(scope, arr.into(), &[]) {
            rv.set(it);
        }
    }
}

unsafe extern "C" fn cb_strlist_px_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(desc) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let t = args.get(0);
    let k = args.get(1);
    let r = args.get(2);
    let global = scope.get_current_context().global(scope);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        match ks.as_str() {
            "length" => {
                let n = eval_strlist_view(scope, global, desc).len();
                rv.set(v8::Integer::new_from_unsigned(scope, n as u32).into());
                return;
            }
            "item" => {
                if let Some(f) = ctx.get_index(scope, 1) {
                    rv.set(f);
                }
                return;
            }
            "contains" => {
                if let Some(f) = ctx.get_index(scope, 2) {
                    rv.set(f);
                }
                return;
            }
            _ => {
                if let Some(idx) = parse_canonical_idx(&ks) {
                    let list = eval_strlist_view(scope, global, desc);
                    if idx < list.len() {
                        rv.set(list[idx].into());
                    } else {
                        rv.set_undefined();
                    }
                    return;
                }
            }
        }
    } else if k.strict_equals(v8::Symbol::get_iterator(scope).into()) {
        if let Some(f) = ctx.get_index(scope, 3) {
            rv.set(f);
        }
        return;
    }
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(v) = call_method(scope, refl, "get", &[t, k, r]) {
            rv.set(v);
        }
    }
}

unsafe extern "C" fn cb_strlist_px_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(desc) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let t = args.get(0);
    let k = args.get(1);
    let global = scope.get_current_context().global(scope);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_idx(&ks) {
            let n = eval_strlist_view(scope, global, desc).len();
            rv.set_bool(idx < n);
            return;
        }
    }
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(v) = call_method(scope, refl, "has", &[t, k]) {
            rv.set(v);
        }
    }
}

unsafe extern "C" fn cb_strlist_px_own_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(desc) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let n = eval_strlist_view(scope, global, desc).len();
    let out = v8::Array::new(scope, n as i32);
    for i in 0..n {
        let sv = v8_str(scope, &i.to_string());
        out.set_index(scope, i as u32, sv.into());
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_strlist_px_gopd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(desc) = Local::<v8::Array>::try_from(args.data()) else {
        rv.set_undefined();
        return;
    };
    let k = args.get(1);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_idx(&ks) {
            let global = scope.get_current_context().global(scope);
            let list = eval_strlist_view(scope, global, desc);
            if idx < list.len() {
                let d = v8::Object::new(scope);
                let fls = v8::Boolean::new(scope, false);
                let tru = v8::Boolean::new(scope, true);
                set_prop(scope, d, "value", list[idx].into());
                set_prop(scope, d, "writable", fls.into());
                set_prop(scope, d, "enumerable", tru.into());
                set_prop(scope, d, "configurable", tru.into());
                rv.set(d.into());
                return;
            }
        }
    }
    rv.set_undefined();
}

pub(super) fn idb_str_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kind: i32,
    owner: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let target =
        mint_proto_obj(scope, global, "DOMStringList").unwrap_or_else(|| v8::Object::new(scope));
    let desc = v8::Array::new(scope, 2);
    let kv = v8::Integer::new(scope, kind);
    desc.set_index(scope, 0, kv.into());
    desc.set_index(scope, 1, owner);
    let snap = eval_strlist_view(scope, global, desc);
    let snap_arr = v8::Array::new(scope, snap.len() as i32);
    for (i, s) in snap.into_iter().enumerate() {
        snap_arr.set_index(scope, i as u32, s.into());
    }
    let kv3 = v8::Integer::new(scope, 3);
    desc.set_index(scope, 0, kv3.into());
    desc.set_index(scope, 1, snap_arr.into());

    // Note: runtime-minted functions (never snapshot-serialized), so `data` can hold `desc`.
    let item_fn = v8::Function::builder_raw(cb_strlist_item)
        .length(1)
        .data(desc.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)?;
    let contains_fn = v8::Function::builder_raw(cb_strlist_contains)
        .length(1)
        .data(desc.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)?;
    let iter_fn = v8::Function::builder_raw(cb_strlist_iter)
        .length(0)
        .data(desc.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)?;
    for (f, nm) in [
        (item_fn, "item"),
        (contains_fn, "contains"),
        (iter_fn, "[Symbol.iterator]"),
    ] {
        let nk: Local<Name> = v8_str(scope, "name").into();
        let nv = v8_str(scope, nm);
        let _ = f.define_own_property(
            scope,
            nk,
            nv.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        let _ = call_global(scope, global, "__diting_markNative", &[f.into()]);
    }

    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, desc.into());
    ctx.set_index(scope, 1, item_fn.into());
    ctx.set_index(scope, 2, contains_fn.into());
    ctx.set_index(scope, 3, iter_fn.into());

    let handler = v8::Object::new(scope);
    let f_get = v8::Function::builder_raw(cb_strlist_px_get)
        .data(ctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)?;
    let f_has = v8::Function::builder_raw(cb_strlist_px_has)
        .data(desc.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)?;
    let f_ok = v8::Function::builder_raw(cb_strlist_px_own_keys)
        .data(desc.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)?;
    let f_gopd = v8::Function::builder_raw(cb_strlist_px_gopd)
        .data(desc.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)?;
    set_prop(scope, handler, "get", f_get.into());
    set_prop(scope, handler, "has", f_has.into());
    set_prop(scope, handler, "ownKeys", f_ok.into());
    set_prop(scope, handler, "getOwnPropertyDescriptor", f_gopd.into());

    super::dispatch::new_platform_proxy(scope, target, handler).map(|p| p.into())
}

pub(super) fn install_idb_state(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let st = v8::Array::new(scope, 12);
    for i in 0..=9 {
        if let Some(wm) = new_weak_map(scope, global) {
            st.set_index(scope, i, wm.into());
        }
    }
    let reg_map = v8::Map::new(scope);
    st.set_index(scope, MAP_REGISTRY, reg_map.into());

    let pat = v8_str(scope, r"^[\p{ID_Start}$_][\p{ID_Continue}$\u200c\u200d]*$");
    if let Some(rx) = v8::RegExp::new(scope, pat, v8::RegExpCreationFlags::UNICODE) {
        st.set_index(scope, RX_IDENT, rx.into());
    }
    install_hidden_val(scope, global, "__diting_idb_st", st.into());

    if let Some(parents) = st.get_index(scope, WM_PARENTS) {
        install_hidden_val(scope, global, "__diting_etParents", parents);
    }
    let err_tap = v8::Object::new(scope);
    let z = v8::Integer::new(scope, 0);
    let nul = v8::null(scope);
    set_prop(scope, err_tap, "active", z.into());
    set_prop(scope, err_tap, "err", nul.into());
    install_hidden_val(scope, global, "__diting_etErrTap", err_tap.into());
}
