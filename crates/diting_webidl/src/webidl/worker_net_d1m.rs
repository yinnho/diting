//! Worker-scoped network & nested-worker constructor wrappers (`fetch`,
//! `Request`, `XMLHttpRequest`, `Worker`) so relative URLs resolve against
//! the worker's own post-redirect `self.location.href` and nested child
//! workers terminate when their parent closes or is terminated.

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::{mk_ctor, mk_fn};
use super::event_hooks_d1j::is_instance_of_ctor;
use super::v8_util::{
    as_arr, as_fn, as_obj, idx_fn, idx_obj, prop_arr, prop_fn, prop_obj, prop_str, webidl_cb,
};
use super::worker_d1m::call_method;
use base64::Engine as _;
use v8::{Local, PropertyAttribute};

pub(super) fn attach_worker_network_wrappers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    surf: Local<'_, v8::Object>,
    wid: &str,
    owner: Option<Local<'_, v8::Object>>,
) {
    super::worker_net_hooks_d1m::attach_worker_network_wrappers_native(
        scope, global, surf, wid, owner,
    );
}

/// Recursively terminates any nested child workers owned by `owner`.
pub(super) fn terminate_child_workers(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
) {
    let Some(children) = prop_arr(scope, owner, "_childWorkers") else {
        return;
    };
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, owner, "_childWorkers", empty.into());
    for i in 0..children.length() {
        if let Some(child) = idx_obj(scope, children, i) {
            let _ = call_method(scope, child, "terminate", &[]);
        }
    }
}

fn frs_read_bytes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    blob_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Uint8Array>> {
    let blob_ctor = prop_obj(scope, global, "Blob").filter(|c| c.is_function());
    let valid = as_obj(blob_val).is_some()
        && blob_ctor.is_none_or(|c| is_instance_of_ctor(scope, blob_val, c));
    if !valid {
        let m = v8_str(
            scope,
            "Failed to execute on 'FileReaderSync': parameter 1 is not of type 'Blob'.",
        );
        let te = v8::Exception::type_error(scope, m);
        scope.throw_exception(te);
        return None;
    }
    if let Some(bo) = as_obj(blob_val) {
        if let Some(b) =
            get_prop(scope, bo, "_bytes").and_then(|v| Local::<v8::Uint8Array>::try_from(v).ok())
        {
            return Some(b);
        }
    }
    let ab = v8::ArrayBuffer::new(scope, 0);
    v8::Uint8Array::new(scope, ab, 0, 0)
}

fn u8_array_to_vec(scope: &mut v8::PinScope<'_, '_>, arr: Local<'_, v8::Uint8Array>) -> Vec<u8> {
    let len = arr.byte_length();
    let mut out = vec![0u8; len];
    if len > 0 {
        let _ = arr.copy_contents(&mut out);
    }
    let _ = scope;
    out
}

webidl_cb!(fn cb_frs_ctor(scope, args) {
    if args.new_target().is_undefined() {
        let m = v8_str(
            scope,
            "Failed to construct 'FileReaderSync': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        let te = v8::Exception::type_error(scope, m);
        scope.throw_exception(te);
    }
});

webidl_cb!(fn cb_frs_read_as_array_buffer(scope, global, args, mut rv) {
    let Some(bytes) = frs_read_bytes(scope, global, args.get(0)) else {
        return;
    };
    let vec = u8_array_to_vec(scope, bytes);
    let store = v8::ArrayBuffer::new_backing_store_from_vec(vec).make_shared();
    let ab = v8::ArrayBuffer::with_backing_store(scope, &store);
    rv.set(ab.into());
});

webidl_cb!(fn cb_frs_read_as_binary_string(scope, global, args, mut rv) {
    let Some(bytes) = frs_read_bytes(scope, global, args.get(0)) else {
        return;
    };
    let vec = u8_array_to_vec(scope, bytes);
    let s = v8::String::new_from_one_byte(scope, &vec, v8::NewStringType::Normal)
        .unwrap_or_else(|| v8_str(scope, ""));
    rv.set(s.into());
});

webidl_cb!(fn cb_frs_read_as_text(scope, global, args, mut rv) {
    let Some(bytes) = frs_read_bytes(scope, global, args.get(0)) else {
        return;
    };
    let enc_arg = args.get(1);
    let label = if enc_arg.is_undefined() {
        "utf-8".to_string()
    } else {
        enc_arg.to_rust_string_lossy(scope)
    };
    if let Some(td_ctor) = prop_fn(scope, global, "TextDecoder") {
        let lv = v8_str(scope, &label);
        if let Some(td) = td_ctor.new_instance(scope, &[lv.into()]) {
            if let Some(decoded) = call_method(scope, td, "decode", &[bytes.into()]) {
                rv.set(decoded);
            }
            return;
        }
        return;
    }
    let vec = u8_array_to_vec(scope, bytes);
    let s = v8::String::new_from_one_byte(scope, &vec, v8::NewStringType::Normal)
        .unwrap_or_else(|| v8_str(scope, ""));
    rv.set(s.into());
});

webidl_cb!(fn cb_frs_read_as_data_url(scope, global, args, mut rv) {
    let blob_val = args.get(0);
    let Some(bytes) = frs_read_bytes(scope, global, blob_val) else {
        return;
    };
    let mime = as_obj(blob_val)
        .and_then(|bo| prop_str(scope, bo, "type"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "application/octet-stream".to_string());
    let vec = u8_array_to_vec(scope, bytes);
    let enc = base64::engine::general_purpose::STANDARD.encode(&vec);
    let url = format!("data:{mime};base64,{enc}");
    rv.set(v8_str(scope, &url).into());
});

fn ensure_file_reader_sync_ctor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Function> {
    if let Some(existing) = prop_fn(scope, global, "__diting_FileReaderSync") {
        return existing;
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let ctor = mk_ctor(scope, cb_frs_ctor, "FileReaderSync", 0, undef);
    if let Some(proto) = get_prop(scope, ctor.into(), "prototype").and_then(as_obj) {
        let m_ab = mk_fn(
            scope,
            cb_frs_read_as_array_buffer,
            "readAsArrayBuffer",
            1,
            undef,
        );
        let m_bs = mk_fn(
            scope,
            cb_frs_read_as_binary_string,
            "readAsBinaryString",
            1,
            undef,
        );
        let m_tx = mk_fn(scope, cb_frs_read_as_text, "readAsText", 1, undef);
        let m_du = mk_fn(scope, cb_frs_read_as_data_url, "readAsDataURL", 1, undef);
        for (name, f) in [
            ("readAsArrayBuffer", m_ab),
            ("readAsBinaryString", m_bs),
            ("readAsText", m_tx),
            ("readAsDataURL", m_du),
        ] {
            let k = v8_str(scope, name);
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
        let tag_sym = v8::Symbol::get_to_string_tag(scope);
        let tag_v = v8_str(scope, "FileReaderSync");
        let _ = proto.define_own_property(
            scope,
            tag_sym.into(),
            tag_v.into(),
            PropertyAttribute::DONT_ENUM | PropertyAttribute::READ_ONLY,
        );
    }
    let gk = v8_str(scope, "__diting_FileReaderSync");
    let _ = global.define_own_property(
        scope,
        gk.into(),
        ctor.into(),
        PropertyAttribute::DONT_ENUM | PropertyAttribute::READ_ONLY,
    );
    ctor
}

// Worker RAF state array: [0] surf, [1] rafSeq (i32), [2] lastTs (f64), [3] rafMap (v8::Map)
webidl_cb!(fn cb_worker_raf_fire(scope, global, args) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(st) = pack.get_index(scope, 0).and_then(as_arr) else {
        return;
    };
    let Some(id_v) = pack.get_index(scope, 1) else {
        return;
    };
    let Some(cb) = idx_fn(scope, pack, 2) else {
        return;
    };
    let Some(surf) = idx_obj(scope, st, 0) else {
        return;
    };
    if let Some(map) = st
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let _ = map.delete(scope, id_v);
    }
    let last_ts = st
        .get_index(scope, 2)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let mut now = prop_obj(scope, surf, "performance")
        .and_then(|p| {
            prop_fn(scope, p, "now")
                .and_then(|f| f.call(scope, p.into(), &[]))
                .and_then(|v| v.number_value(scope))
        })
        .or_else(|| {
            prop_obj(scope, global, "Date")
                .and_then(|d| call_method(scope, d, "now", &[]))
                .and_then(|v| v.number_value(scope))
        })
        .unwrap_or(0.0);
    if now.is_nan() || now <= last_ts {
        now = last_ts + 16.0;
    }
    let nv = v8::Number::new(scope, now);
    let _ = st.set_index(scope, 2, nv.into());
    let _ = cb.call(scope, surf.into(), &[nv.into()]);
});

webidl_cb!(fn cb_worker_raf(scope, global, args, mut rv) {
    let Some(st) = as_arr(args.data()) else {
        return;
    };
    let Some(surf) = idx_obj(scope, st, 0) else {
        return;
    };
    let Some(cb) = as_fn(args.get(0)) else {
        let m = v8_str(
            scope,
            "Failed to execute 'requestAnimationFrame' on 'DedicatedWorkerGlobalScope': parameter 1 is not of type 'Function'.",
        );
        let te = v8::Exception::type_error(scope, m);
        scope.throw_exception(te);
        return;
    };
    let seq = st
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        + 1;
    let id_v = v8::Integer::new(scope, seq);
    let _ = st.set_index(scope, 1, id_v.into());
    let Some(st_fn) = prop_fn(scope, surf, "setTimeout").or_else(|| prop_fn(scope, global, "setTimeout")) else {
        rv.set(id_v.into());
        return;
    };
    let pack = v8::Array::new(scope, 3);
    let _ = pack.set_index(scope, 0, st.into());
    let _ = pack.set_index(scope, 1, id_v.into());
    let _ = pack.set_index(scope, 2, cb.into());
    let fire = mk_fn(scope, cb_worker_raf_fire, "", 0, pack.into());
    let ms16 = v8::Integer::new(scope, 16);
    if let Some(tid) = st_fn.call(scope, surf.into(), &[fire.into(), ms16.into()]) {
        if let Some(map) = st
            .get_index(scope, 3)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let _ = map.set(scope, id_v.into(), tid);
        }
    }
    rv.set(id_v.into());
});

webidl_cb!(fn cb_worker_caf(scope, global, args) {
    let Some(st) = as_arr(args.data()) else {
        return;
    };
    let Some(surf) = idx_obj(scope, st, 0) else {
        return;
    };
    let Some(map) = st
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let id_v = args.get(0);
    if let Some(tid) = map.get(scope, id_v).filter(|v| !v.is_undefined()) {
        let _ = map.delete(scope, id_v);
        if let Some(ct_fn) =
            prop_fn(scope, surf, "clearTimeout").or_else(|| prop_fn(scope, global, "clearTimeout"))
        {
            let _ = ct_fn.call(scope, surf.into(), &[tid]);
        }
    }
});

webidl_cb!(fn cb_opaque_idb_deny(scope, args) {
    let method = args.data().to_rust_string_lossy(scope);
    super::convert::throw_dom_exception(
        scope,
        &format!(
            "Failed to execute '{method}' on 'IDBFactory': Access to the Indexed Database API is denied in this context."
        ),
        "SecurityError",
    );
});

webidl_cb!(fn cb_opaque_idb_databases(scope, global, _args, mut rv) {
    let msg = v8_str(
        scope,
        "Failed to execute 'databases' on 'IDBFactory': Access to the Indexed Database API is denied in this context.",
    );
    let err: Local<v8::Value> = prop_fn(scope, global, "DOMException")
        .and_then(|c| {
            let name = v8_str(scope, "SecurityError");
            c.new_instance(scope, &[msg.into(), name.into()])
        })
        .map(Local::<v8::Value>::from)
        .unwrap_or_else(|| v8::Exception::error(scope, msg));
    if let Some(prom) = prop_obj(scope, global, "Promise") {
        if let Some(rej) = call_method(scope, prom, "reject", &[err]) {
            rv.set(rej);
        }
    }
});

/// Installs worker-only / worker-scoped extra surface APIs:
/// - `FileReaderSync` (Worker-only interface)
/// - `requestAnimationFrame` / `cancelAnimationFrame` (DedicatedWorkerGlobalScope)
/// - Opaque-origin `indexedDB` SecurityError guard (`data:` workers)
pub(super) fn attach_worker_extra_surface(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    surf: Local<'_, v8::Object>,
    kind: &str,
    resolved_origin: &str,
) {
    let frs = ensure_file_reader_sync_ctor(scope, global);
    set_prop(scope, surf, "FileReaderSync", frs.into());

    if kind == "dedicated" {
        let st = v8::Array::new(scope, 4);
        let z_i = v8::Integer::new(scope, 0);
        let z_f = v8::Number::new(scope, 0.0);
        let map = v8::Map::new(scope);
        let _ = st.set_index(scope, 0, surf.into());
        let _ = st.set_index(scope, 1, z_i.into());
        let _ = st.set_index(scope, 2, z_f.into());
        let _ = st.set_index(scope, 3, map.into());
        let raf = mk_fn(scope, cb_worker_raf, "requestAnimationFrame", 1, st.into());
        let caf = mk_fn(scope, cb_worker_caf, "cancelAnimationFrame", 1, st.into());
        set_prop(scope, surf, "requestAnimationFrame", raf.into());
        set_prop(scope, surf, "cancelAnimationFrame", caf.into());
    }

    if resolved_origin == "null" {
        let orig_idb =
            prop_obj(scope, surf, "indexedDB").or_else(|| prop_obj(scope, global, "indexedDB"));
        let idb_proto = prop_obj(scope, global, "IDBFactory")
            .and_then(|c| get_prop(scope, c, "prototype"))
            .or_else(|| {
                prop_obj(scope, global, "Object").and_then(|o| get_prop(scope, o, "prototype"))
            })
            .unwrap_or_else(|| v8::null(scope).into());
        let opaque_idb = prop_obj(scope, global, "Object")
            .and_then(|o| call_method(scope, o, "create", &[idb_proto]))
            .and_then(as_obj)
            .unwrap_or_else(|| v8::Object::new(scope));
        let open_k = v8_str(scope, "open");
        let del_k = v8_str(scope, "deleteDatabase");
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let f_open = mk_fn(scope, cb_opaque_idb_deny, "open", 1, open_k.into());
        let f_del = mk_fn(scope, cb_opaque_idb_deny, "deleteDatabase", 1, del_k.into());
        let f_dbs = mk_fn(scope, cb_opaque_idb_databases, "databases", 0, undef);
        set_prop(scope, opaque_idb, "open", f_open.into());
        set_prop(scope, opaque_idb, "deleteDatabase", f_del.into());
        set_prop(scope, opaque_idb, "databases", f_dbs.into());
        if let Some(oidb) = orig_idb {
            if let Some(cmp) = prop_fn(scope, oidb, "cmp") {
                if let Some(bound) = call_method(scope, cmp.into(), "bind", &[oidb.into()]) {
                    set_prop(scope, opaque_idb, "cmp", bound);
                }
            }
        }
        let ik = v8_str(scope, "indexedDB");
        v8::tc_scope!(let tc, scope);
        let ok = surf
            .define_own_property(tc, ik.into(), opaque_idb.into(), PropertyAttribute::NONE)
            .unwrap_or(false);
        if tc.has_caught() {
            tc.reset();
        }
        if !ok {
            set_prop(tc, surf, "indexedDB", opaque_idb.into());
        }
    }
}

pub(super) fn record_worker_owned_ports(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
    ports: Local<'_, v8::Array>,
) {
    if ports.length() == 0 {
        return;
    }
    let list = prop_arr(scope, owner, "_ownedPorts").unwrap_or_else(|| {
        let a = v8::Array::new(scope, 0);
        set_prop(scope, owner, "_ownedPorts", a.into());
        a
    });
    for i in 0..ports.length() {
        if let Some(p) = ports.get_index(scope, i) {
            let len = list.length();
            list.set_index(scope, len, p);
        }
    }
}

pub(super) fn close_worker_owned_ports(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) {
    let Some(list) = prop_arr(scope, owner, "_ownedPorts") else {
        return;
    };
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, owner, "_ownedPorts", empty.into());
    for i in 0..list.length() {
        if let Some(p) = idx_obj(scope, list, i) {
            if !super::message_port_d1k::is_port_neutered(scope, global, p) {
                super::message_port_d1k::close_port_internal(scope, global, p);
            }
        }
    }
}

/// Clones a WebIDL `ImageData` per HTML StructuredSerialize.
pub(super) fn try_clone_imagedata<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'s, v8::Object>,
    value: Local<'s, v8::Value>,
    seen: Local<'_, v8::Map>,
) -> Option<Local<'s, v8::Value>> {
    let id_ctor = super::clone_helpers_d1h::sc_intrinsic_fn(scope, global, "ImageData")?;
    if !value.instance_of(scope, id_ctor.into()).unwrap_or(false) {
        return None;
    }
    let data_v = get_prop(scope, obj, "data")?;
    let w_v = get_prop(scope, obj, "width")?;
    let h_v = get_prop(scope, obj, "height")?;
    let u8c_ctor = super::clone_helpers_d1h::sc_intrinsic_fn(scope, global, "Uint8ClampedArray")?;
    let data_copy = u8c_ctor.new_instance(scope, &[data_v])?;
    let copy = id_ctor.new_instance(scope, &[data_copy.into(), w_v, h_v])?;
    let _ = seen.set(scope, value, copy.into());
    Some(copy.into())
}

/// Returns true if `obj` is a non-serializable WebIDL platform object
/// (`FormData`, `WorkerNavigator`, `WorkerLocation`, `Navigator`, `Location`,
/// `Worker`, `SharedWorker`, `XMLHttpRequest`, `MessageChannel`, `EventTarget`, etc.).
pub(crate) fn is_uncloneable_platform_obj(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    value: Local<'_, v8::Value>,
) -> bool {
    for ctor_name in [
        "FormData",
        "Navigator",
        "Location",
        "Worker",
        "SharedWorker",
        "XMLHttpRequest",
        "MessageChannel",
        "AbortController",
        "AbortSignal",
        "Event",
        "EventTarget",
        "PerformanceEntry",
        "PerformanceObserver",
        "PerformanceObserverEntryList",
    ] {
        if let Some(c) = super::clone_helpers_d1h::sc_intrinsic_obj(scope, global, ctor_name) {
            if value.instance_of(scope, c).unwrap_or(false) {
                return true;
            }
        }
    }
    let sym_tag = v8::Symbol::get_to_string_tag(scope);
    if let Some(tag_v) = obj.get(scope, sym_tag.into()).filter(|v| v.is_string()) {
        let tag = tag_v.to_rust_string_lossy(scope);
        if matches!(
            tag.as_str(),
            "WorkerNavigator"
                | "WorkerLocation"
                | "WorkerGlobalScope"
                | "DedicatedWorkerGlobalScope"
                | "SharedWorkerGlobalScope"
                | "ServiceWorkerGlobalScope"
                | "FormData"
                | "Navigator"
                | "Location"
                | "NavigatorUAData"
                | "Headers"
                | "Request"
                | "Response"
                | "URL"
                | "URLSearchParams"
                | "Performance"
                | "Crypto"
                | "SubtleCrypto"
                | "ReadableStream"
                | "WritableStream"
                | "TransformStream"
        ) {
            return true;
        }
    }
    false
}

const CDP_CONSOLE_METHODS: [(&str, &str); 5] = [
    ("log", "log"),
    ("info", "info"),
    ("warn", "warning"),
    ("error", "error"),
    ("debug", "debug"),
];

webidl_cb!(fn cb_cdp_console_capture(scope, args) {
    let Some(pack) = as_arr(args.data()) else {
        return;
    };
    let Some(logs) = pack.get_index(scope, 0).and_then(as_arr) else {
        return;
    };
    let Some(ty_v) = pack.get_index(scope, 1) else {
        return;
    };
    let arr = v8::Array::new(scope, args.length());
    for i in 0..args.length() {
        let _ = arr.set_index(scope, i as u32, args.get(i));
    }
    let entry = v8::Object::new(scope);
    set_prop(scope, entry, "type", ty_v);
    set_prop(scope, entry, "args", arr.into());
    let next = logs.length();
    let _ = logs.set_index(scope, next, entry.into());
});

fn cdp_restore_console(scope: &mut v8::PinScope<'_, '_>, state: Local<'_, v8::Array>) {
    let Some(console) = idx_obj(scope, state, 0) else {
        return;
    };
    let Some(saved) = state.get_index(scope, 1).and_then(as_arr) else {
        return;
    };
    for (i, (prop, _)) in CDP_CONSOLE_METHODS.iter().enumerate() {
        let v = saved
            .get_index(scope, i as u32)
            .unwrap_or_else(|| v8::undefined(scope).into());
        set_prop(scope, console, prop, v);
    }
}

fn cdp_pack_ok<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'_, v8::Array>,
    val: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    cdp_restore_console(scope, state);
    let logs = state
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    let obj = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, obj, "ok", tr.into());
    let is_undef = val.is_undefined();
    let uv = v8::Boolean::new(scope, is_undef);
    set_prop(scope, obj, "isUndefined", uv.into());
    if !is_undef {
        set_prop(scope, obj, "value", val);
    }
    set_prop(scope, obj, "logs", logs);
    v8::json::stringify(scope, obj.into())
        .map(Local::<v8::Value>::from)
        .unwrap_or_else(|| v8_str(scope, r#"{"ok":true,"isUndefined":true,"logs":[]}"#).into())
}

fn cdp_pack_err<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'_, v8::Array>,
    err: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    cdp_restore_console(scope, state);
    let logs = state
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    let msg = as_obj(err)
        .and_then(|o| get_prop(scope, o, "message"))
        .filter(|v| v.boolean_value(scope))
        .unwrap_or(err)
        .to_rust_string_lossy(scope);
    let obj = v8::Object::new(scope);
    let fl = v8::Boolean::new(scope, false);
    let mv = v8_str(scope, &msg);
    set_prop(scope, obj, "ok", fl.into());
    set_prop(scope, obj, "error", mv.into());
    set_prop(scope, obj, "logs", logs);
    v8::json::stringify(scope, obj.into())
        .map(Local::<v8::Value>::from)
        .unwrap_or_else(|| v8_str(scope, r#"{"ok":false,"error":"Error","logs":[]}"#).into())
}

webidl_cb!(fn cb_cdp_eval_pack_ok(scope, args, mut rv) {
    if let Some(state) = as_arr(args.data()) {
        let out = cdp_pack_ok(scope, state, args.get(0));
        rv.set(out);
    }
});

webidl_cb!(fn cb_cdp_eval_pack_err(scope, args, mut rv) {
    if let Some(state) = as_arr(args.data()) {
        let out = cdp_pack_err(scope, state, args.get(0));
        rv.set(out);
    }
});

/// Execute a CDP `Runtime.evaluate` / `Runtime.callFunctionOn` expression directly
/// inside the Dedicated Worker Isolate.
pub fn start_dedicated_worker_cdp_eval(
    scope: &mut v8::PinScope<'_, '_>,
    expr: &str,
    is_call: bool,
    args_json: &str,
    await_promise: bool,
) -> Result<Result<String, v8::Global<v8::Promise>>, String> {
    let global = scope.get_current_context().global(scope);
    let logs = v8::Array::new(scope, 0);
    let orig_console = prop_obj(scope, global, "console").unwrap_or_else(|| v8::Object::new(scope));
    let saved = v8::Array::new(scope, 5);
    for (i, (prop, log_ty)) in CDP_CONSOLE_METHODS.iter().enumerate() {
        let prev =
            get_prop(scope, orig_console, prop).unwrap_or_else(|| v8::undefined(scope).into());
        let _ = saved.set_index(scope, i as u32, prev);
        let cap_pack = v8::Array::new(scope, 2);
        let ty_v = v8_str(scope, log_ty);
        let _ = cap_pack.set_index(scope, 0, logs.into());
        let _ = cap_pack.set_index(scope, 1, ty_v.into());
        let cap_fn =
            super::dom_wrap_sel_d1h::mk_fn(scope, cb_cdp_console_capture, "", 0, cap_pack.into());
        set_prop(scope, orig_console, prop, cap_fn.into());
    }
    let state = v8::Array::new(scope, 3);
    let _ = state.set_index(scope, 0, orig_console.into());
    let _ = state.set_index(scope, 1, saved.into());
    let _ = state.set_index(scope, 2, logs.into());

    v8::tc_scope!(let tc, scope);
    let eval_res: Option<Local<v8::Value>> = if is_call {
        let aj = if args_json.is_empty() {
            "[]"
        } else {
            args_json
        };
        let aj_v = v8_str(tc, aj);
        let parsed_args = v8::json::parse(tc, aj_v).and_then(as_arr);
        if tc.has_caught() {
            None
        } else {
            let wrapped_src = format!("({expr})");
            let ws_v = v8_str(tc, &wrapped_src);
            let fn_val = diting_runtime::vm::code_cache::compile_classic_cached(
                tc,
                &wrapped_src,
                ws_v,
                None,
            )
            .and_then(|sc| sc.run(tc))
            .and_then(as_fn);
            if tc.has_caught() {
                None
            } else if let Some(f) = fn_val {
                let mut call_args = Vec::new();
                if let Some(arr) = parsed_args {
                    for i in 0..arr.length() {
                        if let Some(v) = arr.get_index(tc, i) {
                            call_args.push(v);
                        }
                    }
                }
                let recv = get_prop(tc, global, "self").unwrap_or(global.into());
                f.call(tc, recv, &call_args)
            } else {
                None
            }
        }
    } else {
        let ev_v = v8_str(tc, expr);
        diting_runtime::vm::code_cache::compile_classic_cached(tc, expr, ev_v, None)
            .and_then(|sc| sc.run(tc))
    };

    if tc.has_terminated() {
        tc.reset();
        cdp_restore_console(tc, state);
        return Err("Execution was terminated".to_string());
    }
    if tc.has_caught() {
        let ex = tc.exception().unwrap_or_else(|| v8_str(tc, "Error").into());
        tc.reset();
        let out = cdp_pack_err(tc, state, ex);
        return Ok(Ok(out.to_rust_string_lossy(tc)));
    }
    let res = eval_res.unwrap_or_else(|| v8::undefined(tc).into());
    if await_promise {
        if let Some(ro) = as_obj(res) {
            if prop_fn(tc, ro, "then").is_some() {
                if let Some(prom_ctor) = prop_obj(tc, global, "Promise") {
                    if let Some(p_obj) =
                        call_method(tc, prom_ctor, "resolve", &[res]).and_then(as_obj)
                    {
                        let on_ok = super::dom_wrap_sel_d1h::mk_fn(
                            tc,
                            cb_cdp_eval_pack_ok,
                            "",
                            1,
                            state.into(),
                        );
                        let on_err = super::dom_wrap_sel_d1h::mk_fn(
                            tc,
                            cb_cdp_eval_pack_err,
                            "",
                            1,
                            state.into(),
                        );
                        if let Some(chained) =
                            call_method(tc, p_obj, "then", &[on_ok.into(), on_err.into()])
                        {
                            if let Ok(prom) = Local::<v8::Promise>::try_from(chained) {
                                return Ok(Err(v8::Global::new(tc, prom)));
                            }
                            return Ok(Ok(chained.to_rust_string_lossy(tc)));
                        }
                    }
                }
            }
        }
    }
    let out = cdp_pack_ok(tc, state, res);
    Ok(Ok(out.to_rust_string_lossy(tc)))
}
