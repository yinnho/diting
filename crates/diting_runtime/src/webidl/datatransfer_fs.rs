//! Native WebIDL `DataTransferItem`, `DataTransferItemList`, and File & Directory
//! Entries API (`FileSystemEntry`, `FileSystemFileEntry`, `FileSystemDirectoryEntry`,
//! `FileSystemDirectoryReader`) backing `DataTransfer.prototype.items` and
//! `DataTransferItem.prototype.webkitGetAsEntry`.

use v8::{self, Local, PropertyAttribute};

use super::blob_form_d1e::{
    call_global, call_method, def_named_accessor, define_to_string_tag_getter, get_prop, set_prop,
    v8_str,
};
use super::convert::{throw_dom_exception, throw_type_error};
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::define_method_on;
use super::value_families::is_instance_of_global;

pub(crate) fn datatransfer_fs_external_refs() -> [RawCb; 22] {
    [
        cb_illegal_ctor,
        cb_dti_kind_get,
        cb_dti_type_get,
        cb_dti_get_as_file,
        cb_dti_get_as_string,
        cb_dti_webkit_get_as_entry,
        cb_dtil_length_get,
        cb_dtil_item,
        cb_dtil_add,
        cb_dtil_remove,
        cb_dtil_clear,
        cb_dtil_proxy_get,
        cb_dtil_proxy_gopd,
        cb_fse_is_file_get,
        cb_fse_is_dir_get,
        cb_fse_name_get,
        cb_fse_full_path_get,
        cb_fse_filesystem_get,
        cb_fsfe_file,
        cb_fsde_create_reader,
        cb_fsdr_read_entries,
        cb_invoke_callback_pair,
    ]
}

// ---- Helpers ---------------------------------------------------------------

pub(super) fn dt_mode(scope: &mut v8::PinScope<'_, '_>, dt: Local<'_, v8::Object>) -> String {
    get_prop(scope, dt, "_dtMode")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "readwrite".to_string())
}

fn dt_normalize_type(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "text" => "text/plain".to_string(),
        "url" => "text/uri-list".to_string(),
        _ => lower,
    }
}

fn unwrap_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Ok(p) = Local::<v8::Proxy>::try_from(obj) {
        if let Some(t) = as_obj(p.get_target(scope)) {
            return t;
        }
    }
    obj
}

use super::v8_util::{
    as_arr, as_fn, as_obj, priv_key, prop_bool, prop_fn, prop_obj, prop_to_str, set_prop_i32,
    set_prop_str, webidl_cb,
};

fn create_with_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface_name: &str,
) -> Local<'s, v8::Object> {
    let obj = v8::Object::new(scope);
    if let Some(ctor_v) = get_prop(scope, global, iface_name) {
        if let Some(ctor_obj) = as_obj(ctor_v) {
            if let Some(proto_v) = get_prop(scope, ctor_obj, "prototype") {
                let _ = obj.set_prototype(scope, proto_v);
            }
        }
    }
    obj
}

fn to_webidl_ulong(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> Option<u32> {
    if v.is_symbol() || v.is_big_int() {
        throw_type_error(scope, "Cannot convert value to unsigned long.");
        return None;
    }
    let n = v.number_value(scope)?;
    if !n.is_finite() || n == 0.0 {
        return Some(0);
    }
    let t = n.trunc();
    let m = t.rem_euclid(4294967296.0);
    Some(m as u32)
}

webidl_cb!(fn cb_illegal_ctor(scope) {
    throw_type_error(scope, "Illegal constructor");
});

webidl_cb!(fn cb_invoke_callback_pair(scope, args) {
    if let Some(pair) = as_arr(args.data()) {
        if let (Some(f_v), Some(arg_v)) = (pair.get_index(scope, 0), pair.get_index(scope, 1)) {
            if let Some(f) = as_fn(f_v) {
                let u = v8::undefined(scope);
                let _ = f.call(scope, u.into(), &[arg_v]);
            }
        }
    }
});

fn queue_callback_with_arg(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Value>,
    arg: Local<'_, v8::Value>,
) {
    let pair = v8::Array::new_with_elements(scope, &[cb, arg]);
    if let Some(task) = v8::Function::builder_raw(cb_invoke_callback_pair)
        .data(pair.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let _ = call_global(scope, global, "queueMicrotask", &[task.into()]);
    }
}

// ---- DataTransferItem ------------------------------------------------------

pub(super) fn get_or_make_dt_item_face<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    dt: Local<'_, v8::Object>,
    backing: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(existing) = get_prop(scope, backing, "_face") {
        if let Some(obj) = as_obj(existing) {
            return obj;
        }
    }
    let face = create_with_proto(scope, global, "DataTransferItem");
    let k_dt = priv_key(scope, "__diting_dti_dt");
    let k_back = priv_key(scope, "__diting_dti_backing");
    let _ = face.set_private(scope, k_dt, dt.into());
    let _ = face.set_private(scope, k_back, backing.into());
    set_prop(scope, backing, "_face", face.into());
    face
}

fn dti_active_backing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>, String)> {
    let k_dt = priv_key(scope, "__diting_dti_dt");
    let k_back = priv_key(scope, "__diting_dti_backing");
    let dt = as_obj(this.get_private(scope, k_dt)?)?;
    let backing = as_obj(this.get_private(scope, k_back)?)?;
    let mode = dt_mode(scope, dt);
    if mode == "disabled" {
        return None;
    }
    let items_v = get_prop(scope, dt, "_dtItems")?;
    let items = as_arr(items_v)?;
    let mut found = false;
    for i in 0..items.length() {
        if let Some(it) = items.get_index(scope, i) {
            if it.strict_equals(backing.into()) {
                found = true;
                break;
            }
        }
    }
    if !found {
        return None;
    }
    Some((dt, backing, mode))
}

webidl_cb!(fn cb_dti_kind_get(scope, args, mut rv) {
    if let Some((_, backing, _)) = dti_active_backing(scope, args.this()) {
        if let Some(v) = get_prop(scope, backing, "kind") {
            rv.set(v);
            return;
        }
    }
    rv.set(v8_str(scope, "").into());
});

webidl_cb!(fn cb_dti_type_get(scope, args, mut rv) {
    if let Some((_, backing, _)) = dti_active_backing(scope, args.this()) {
        if let Some(v) = get_prop(scope, backing, "type") {
            rv.set(v);
            return;
        }
    }
    rv.set(v8_str(scope, "").into());
});

webidl_cb!(fn cb_dti_get_as_file(scope, args, mut rv) {
    if let Some((_, backing, mode)) = dti_active_backing(scope, args.this()) {
        if mode != "protected" {
            let is_file = get_prop(scope, backing, "kind")
                .and_then(|v| v.to_string(scope))
                .is_some_and(|s| s.to_rust_string_lossy(scope) == "file");
            let is_dir = prop_bool(scope, backing, "isDirectory");
            if is_file && !is_dir {
                if let Some(f) = get_prop(scope, backing, "file") {
                    if !f.is_null_or_undefined() {
                        rv.set(f);
                        return;
                    }
                }
            }
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_dti_get_as_string(scope, args) {
    let cb_v = args.get(0);
    if !cb_v.is_function() {
        return;
    }
    if let Some((_, backing, mode)) = dti_active_backing(scope, args.this()) {
        if mode != "protected" {
            let is_str = get_prop(scope, backing, "kind")
                .and_then(|v| v.to_string(scope))
                .is_some_and(|s| s.to_rust_string_lossy(scope) == "string");
            if is_str {
                let data_v =
                    get_prop(scope, backing, "data").unwrap_or_else(|| v8_str(scope, "").into());
                let global = scope.get_current_context().global(scope);
                queue_callback_with_arg(scope, global, cb_v, data_v);
            }
        }
    }
});

webidl_cb!(fn cb_dti_webkit_get_as_entry(scope, global, args, mut rv) {
    let Some((_, backing, mode)) = dti_active_backing(scope, args.this()) else {
        rv.set_null();
        return;
    };
    if mode == "protected" {
        rv.set_null();
        return;
    }
    let is_file_kind = get_prop(scope, backing, "kind")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "file");
    if !is_file_kind {
        rv.set_null();
        return;
    }
    if let Some(cached) = get_prop(scope, backing, "_entry") {
        if cached.is_object() {
            rv.set(cached);
            return;
        }
    }
    let is_dir = prop_bool(scope, backing, "isDirectory");
    let entry_opt = if is_dir {
        prop_obj(scope, backing, "dirSpec").map(|spec| materialize_dir_entry(scope, global, spec))
    } else {
        prop_obj(scope, backing, "file").map(|file_obj| {
            let name = prop_to_str(scope, file_obj, "name").unwrap_or_default();
            let full_path = format!("/{name}");
            make_fs_file_entry(scope, global, &name, &full_path, file_obj)
        })
    };
    if let Some(entry) = entry_opt {
        set_prop(scope, backing, "_entry", entry.into());
        rv.set(entry.into());
    } else {
        rv.set_null();
    }
});

// ---- DataTransferItemList --------------------------------------------------

fn dtil_dt<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let target = unwrap_proxy(scope, this);
    let k_dt = priv_key(scope, "__diting_dtil_dt");
    let v = target.get_private(scope, k_dt)?;
    as_obj(v)
}

webidl_cb!(fn cb_dtil_length_get(scope, args, mut rv) {
    if let Some(dt) = dtil_dt(scope, args.this()) {
        if dt_mode(scope, dt) != "disabled" {
            if let Some(items_v) = get_prop(scope, dt, "_dtItems") {
                if let Some(items) = as_arr(items_v) {
                    rv.set_uint32(items.length());
                    return;
                }
            }
        }
    }
    rv.set_uint32(0);
});

webidl_cb!(fn cb_dtil_item(scope, args, mut rv) {
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'item' on 'DataTransferItemList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(idx) = to_webidl_ulong(scope, args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(dt) = dtil_dt(scope, args.this()) {
        if dt_mode(scope, dt) != "disabled" {
            if let Some(items_v) = get_prop(scope, dt, "_dtItems") {
                if let Some(items) = as_arr(items_v) {
                    if idx < items.length() {
                        if let Some(it_v) = items.get_index(scope, idx) {
                            if let Some(it) = as_obj(it_v) {
                                rv.set(get_or_make_dt_item_face(scope, global, dt, it).into());
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_dtil_add(scope, args, mut rv) {
    let Some(dt) = dtil_dt(scope, args.this()) else {
        rv.set_null();
        return;
    };
    let Some(items_v) = get_prop(scope, dt, "_dtItems") else {
        rv.set_null();
        return;
    };
    let Some(items) = as_arr(items_v) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    let argc = args.length();
    if argc == 0 {
        rv.set_null();
        return;
    }
    let a = args.get(0);
    let b = args.get(1);
    let is_readwrite = dt_mode(scope, dt) == "readwrite";

    if argc == 1 {
        if a.is_object() && is_instance_of_global(scope, global, a, "File") {
            if !is_readwrite {
                rv.set_null();
                return;
            }
            let it = v8::Object::new(scope);
            set_prop_str(scope, it, "kind", "file");
            let ty = as_obj(a)
                .and_then(|o| get_prop(scope, o, "type"))
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            set_prop(scope, it, "type", ty);
            set_prop(scope, it, "file", a);
            let idx = items.length();
            let _ = items.set_index(scope, idx, it.into());
            rv.set(get_or_make_dt_item_face(scope, global, dt, it).into());
            return;
        }
        if !a.is_string() {
            rv.set_null();
            return;
        }
    }

    // String overload: add(DOMString data, DOMString type) (or 1-arg string -> text/plain)
    let Some(data_s) = a.to_string(scope) else {
        return;
    };
    let norm_type = if argc == 1 {
        "text/plain".to_string()
    } else {
        let Some(type_s) = b.to_string(scope) else {
            return;
        };
        dt_normalize_type(&type_s.to_rust_string_lossy(scope))
    };
    if !is_readwrite {
        rv.set_null();
        return;
    }
    for i in 0..items.length() {
        if let Some(existing_v) = items.get_index(scope, i) {
            if let Some(existing) = as_obj(existing_v) {
                let kind = prop_to_str(scope, existing, "kind").unwrap_or_default();
                let ty = prop_to_str(scope, existing, "type").unwrap_or_default();
                if kind == "string" && ty == norm_type {
                    throw_dom_exception(
                        scope,
                        &format!("An item already exists for type '{norm_type}'."),
                        "NotSupportedError",
                    );
                    return;
                }
            }
        }
    }
    let it = v8::Object::new(scope);
    let k_str = v8_str(scope, "string");
    let ty_v8 = v8_str(scope, &norm_type);
    set_prop(scope, it, "kind", k_str.into());
    set_prop(scope, it, "type", ty_v8.into());
    set_prop(scope, it, "data", data_s.into());
    let idx = items.length();
    let _ = items.set_index(scope, idx, it.into());
    rv.set(get_or_make_dt_item_face(scope, global, dt, it).into());
});

webidl_cb!(fn cb_dtil_remove(scope, args) {
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'remove' on 'DataTransferItemList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(idx) = to_webidl_ulong(scope, args.get(0)) else {
        return;
    };
    let Some(dt) = dtil_dt(scope, args.this()) else {
        return;
    };
    if dt_mode(scope, dt) != "readwrite" {
        return;
    }
    if let Some(items_v) = get_prop(scope, dt, "_dtItems") {
        if let Some(items) = as_arr(items_v) {
            if idx < items.length() {
                let i_v = v8::Integer::new_from_unsigned(scope, idx);
                let one = v8::Integer::new(scope, 1);
                let _ = call_method(scope, items.into(), "splice", &[i_v.into(), one.into()]);
            }
        }
    }
});

webidl_cb!(fn cb_dtil_clear(scope, args) {
    let Some(dt) = dtil_dt(scope, args.this()) else {
        return;
    };
    if dt_mode(scope, dt) != "readwrite" {
        return;
    }
    if let Some(items_v) = get_prop(scope, dt, "_dtItems") {
        if let Some(items) = as_obj(items_v) {
            set_prop_i32(scope, items, "length", 0);
        }
    }
});

fn dtil_item_at<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'s, v8::Object>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    let dt = dtil_dt(scope, target)?;
    if dt_mode(scope, dt) == "disabled" {
        return None;
    }
    let items = as_arr(get_prop(scope, dt, "_dtItems")?)?;
    if idx >= items.length() {
        return None;
    }
    let it = as_obj(items.get_index(scope, idx)?)?;
    let global = scope.get_current_context().global(scope);
    Some(get_or_make_dt_item_face(scope, global, dt, it))
}

webidl_cb!(fn cb_dtil_proxy_get(scope, args, mut rv) {
    let Some(target) = as_obj(args.get(0)) else {
        return;
    };
    let key = args.get(1);
    if let Ok(ks_v) = Local::<v8::String>::try_from(key) {
        let ks = ks_v.to_rust_string_lossy(scope);
        if let Some(idx) = super::v8_util::parse_array_index(&ks) {
            match dtil_item_at(scope, target, idx) {
                Some(face) => rv.set(face.into()),
                None => rv.set_undefined(),
            }
            return;
        }
    }
    if let Some(v) = target.get(scope, key) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_dtil_proxy_gopd(scope, args, mut rv) {
    let Some(target) = as_obj(args.get(0)) else {
        return;
    };
    let key = args.get(1);
    if let Ok(ks_v) = Local::<v8::String>::try_from(key) {
        let ks = ks_v.to_rust_string_lossy(scope);
        if let Some(idx) = super::v8_util::parse_array_index(&ks) {
            if let Some(face) = dtil_item_at(scope, target, idx) {
                let desc = v8::Object::new(scope);
                let t = v8::Boolean::new(scope, true);
                let f = v8::Boolean::new(scope, false);
                set_prop(scope, desc, "value", face.into());
                set_prop(scope, desc, "writable", f.into());
                set_prop(scope, desc, "enumerable", t.into());
                set_prop(scope, desc, "configurable", t.into());
                rv.set(desc.into());
            } else {
                rv.set_undefined();
            }
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(reflect_v) = get_prop(scope, global, "Reflect") {
        if let Some(reflect) = as_obj(reflect_v) {
            if let Some(d) = call_method(
                scope,
                reflect,
                "getOwnPropertyDescriptor",
                &[target.into(), key],
            ) {
                rv.set(d);
                return;
            }
        }
    }
    rv.set_undefined();
});

pub(super) fn make_dt_items_view<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    dt: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let target = create_with_proto(scope, global, "DataTransferItemList");
    let k_dt = priv_key(scope, "__diting_dtil_dt");
    let _ = target.set_private(scope, k_dt, dt.into());

    let handler = v8::Object::new(scope);
    let get_fn = make_native_fn(scope, cb_dtil_proxy_get, "get", 3, None)?;
    let gopd_fn = make_native_fn(
        scope,
        cb_dtil_proxy_gopd,
        "getOwnPropertyDescriptor",
        2,
        None,
    )?;
    set_prop(scope, handler, "get", get_fn.into());
    set_prop(scope, handler, "getOwnPropertyDescriptor", gopd_fn.into());
    super::dispatch::new_platform_proxy(scope, target, handler).map(Into::into)
}

// ---- FileSystemEntry / FileSystemFileEntry / FileSystemDirectoryEntry ------

fn make_fs_file_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    full_path: &str,
    file_obj: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let entry = create_with_proto(scope, global, "FileSystemFileEntry");
    let k_is_file = priv_key(scope, "__diting_fse_isFile");
    let k_is_dir = priv_key(scope, "__diting_fse_isDir");
    let k_name = priv_key(scope, "__diting_fse_name");
    let k_path = priv_key(scope, "__diting_fse_fullPath");
    let k_fs = priv_key(scope, "__diting_fse_fs");
    let k_file = priv_key(scope, "__diting_fsfe_file");

    let t = v8::Boolean::new(scope, true);
    let f = v8::Boolean::new(scope, false);
    let name_v = v8_str(scope, name);
    let path_v = v8_str(scope, full_path);
    let fs_obj = v8::Object::new(scope);
    set_prop_str(scope, fs_obj, "name", "isolated");

    let _ = entry.set_private(scope, k_is_file, t.into());
    let _ = entry.set_private(scope, k_is_dir, f.into());
    let _ = entry.set_private(scope, k_name, name_v.into());
    let _ = entry.set_private(scope, k_path, path_v.into());
    let _ = entry.set_private(scope, k_fs, fs_obj.into());
    let _ = entry.set_private(scope, k_file, file_obj.into());
    entry
}

fn materialize_dir_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    spec: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let name = prop_to_str(scope, spec, "name").unwrap_or_default();
    let full_path = get_prop(scope, spec, "fullPath")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| format!("/{name}"));

    let children_arr = v8::Array::new(scope, 0);
    if let Some(raw_children) = get_prop(scope, spec, "children") {
        if let Some(arr) = as_arr(raw_children) {
            let mut out_idx = 0u32;
            for i in 0..arr.length() {
                let Some(child_v) = arr.get_index(scope, i) else {
                    continue;
                };
                let Some(child_spec) = as_obj(child_v) else {
                    continue;
                };
                let is_dir = prop_bool(scope, child_spec, "isDirectory");
                let child_entry = if is_dir {
                    materialize_dir_entry(scope, global, child_spec)
                } else {
                    let cname = prop_to_str(scope, child_spec, "name").unwrap_or_default();
                    let cpath = get_prop(scope, child_spec, "fullPath")
                        .filter(|v| !v.is_null_or_undefined())
                        .and_then(|v| v.to_string(scope))
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_else(|| format!("{full_path}/{cname}"));
                    let file_obj = prop_obj(scope, child_spec, "file")
                        .unwrap_or_else(|| make_file_from_spec(scope, global, child_spec, &cname));
                    make_fs_file_entry(scope, global, &cname, &cpath, file_obj)
                };
                let _ = children_arr.set_index(scope, out_idx, child_entry.into());
                out_idx += 1;
            }
        }
    }

    let entry = create_with_proto(scope, global, "FileSystemDirectoryEntry");
    let k_is_file = priv_key(scope, "__diting_fse_isFile");
    let k_is_dir = priv_key(scope, "__diting_fse_isDir");
    let k_name = priv_key(scope, "__diting_fse_name");
    let k_path = priv_key(scope, "__diting_fse_fullPath");
    let k_fs = priv_key(scope, "__diting_fse_fs");
    let k_children = priv_key(scope, "__diting_fsde_children");

    let t = v8::Boolean::new(scope, true);
    let f = v8::Boolean::new(scope, false);
    let name_v = v8_str(scope, &name);
    let path_v = v8_str(scope, &full_path);
    let fs_obj = v8::Object::new(scope);
    set_prop_str(scope, fs_obj, "name", "isolated");

    let _ = entry.set_private(scope, k_is_file, f.into());
    let _ = entry.set_private(scope, k_is_dir, t.into());
    let _ = entry.set_private(scope, k_name, name_v.into());
    let _ = entry.set_private(scope, k_path, path_v.into());
    let _ = entry.set_private(scope, k_fs, fs_obj.into());
    let _ = entry.set_private(scope, k_children, children_arr.into());
    entry
}

fn make_file_from_spec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    spec: Local<'_, v8::Object>,
    name: &str,
) -> Local<'s, v8::Object> {
    let data = get_prop(scope, spec, "data").unwrap_or_else(|| v8_str(scope, "").into());
    let parts = v8::Array::new_with_elements(scope, &[data]);
    let name_v = v8_str(scope, name);
    let opts = v8::Object::new(scope);
    if let Some(ty) = get_prop(scope, spec, "type").filter(|v| !v.is_null_or_undefined()) {
        set_prop(scope, opts, "type", ty);
    }
    if let Some(lm) = get_prop(scope, spec, "lastModified").filter(|v| !v.is_null_or_undefined()) {
        set_prop(scope, opts, "lastModified", lm);
    }
    if let Some(file_ctor) = prop_fn(scope, global, "File") {
        if let Some(f) = file_ctor.new_instance(scope, &[parts.into(), name_v.into(), opts.into()])
        {
            return f;
        }
    }
    v8::Object::new(scope)
}

webidl_cb!(fn cb_fse_is_file_get(scope, args, mut rv) {
    let k = priv_key(scope, "__diting_fse_isFile");
    if let Some(v) = args.this().get_private(scope, k) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_fse_is_dir_get(scope, args, mut rv) {
    let k = priv_key(scope, "__diting_fse_isDir");
    if let Some(v) = args.this().get_private(scope, k) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_fse_name_get(scope, args, mut rv) {
    let k = priv_key(scope, "__diting_fse_name");
    if let Some(v) = args.this().get_private(scope, k) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_fse_full_path_get(scope, args, mut rv) {
    let k = priv_key(scope, "__diting_fse_fullPath");
    if let Some(v) = args.this().get_private(scope, k) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_fse_filesystem_get(scope, args, mut rv) {
    let k = priv_key(scope, "__diting_fse_fs");
    if let Some(v) = args.this().get_private(scope, k) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_fsfe_file(scope, args) {
    let cb = args.get(0);
    if !cb.is_function() {
        return;
    }
    let k = priv_key(scope, "__diting_fsfe_file");
    if let Some(file_v) = args.this().get_private(scope, k) {
        let global = scope.get_current_context().global(scope);
        queue_callback_with_arg(scope, global, cb, file_v);
    }
});

webidl_cb!(fn cb_fsde_create_reader(scope, global, args, mut rv) {
    let reader = create_with_proto(scope, global, "FileSystemDirectoryReader");
    let k_children = priv_key(scope, "__diting_fsde_children");
    let k_entries = priv_key(scope, "__diting_fsdr_entries");
    let k_offset = priv_key(scope, "__diting_fsdr_offset");
    let entries = args
        .this()
        .get_private(scope, k_children)
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    let zero = v8::Integer::new(scope, 0);
    let _ = reader.set_private(scope, k_entries, entries);
    let _ = reader.set_private(scope, k_offset, zero.into());
    rv.set(reader.into());
});

webidl_cb!(fn cb_fsdr_read_entries(scope, args) {
    let cb = args.get(0);
    if !cb.is_function() {
        return;
    }
    let this = args.this();
    let k_entries = priv_key(scope, "__diting_fsdr_entries");
    let k_offset = priv_key(scope, "__diting_fsdr_offset");
    let offset = this
        .get_private(scope, k_offset)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let batch = v8::Array::new(scope, 0);
    let mut new_offset = offset;
    if let Some(entries_v) = this.get_private(scope, k_entries) {
        if let Some(entries) = as_arr(entries_v) {
            let total = entries.length();
            let end = (offset.saturating_add(100)).min(total);
            for (out_i, src_i) in (offset..end).enumerate() {
                if let Some(e) = entries.get_index(scope, src_i) {
                    let _ = batch.set_index(scope, out_i as u32, e);
                }
            }
            new_offset = end;
        }
    }
    let next_off = v8::Integer::new_from_unsigned(scope, new_offset);
    let _ = this.set_private(scope, k_offset, next_off.into());
    let global = scope.get_current_context().global(scope);
    queue_callback_with_arg(scope, global, cb, batch.into());
});

// ---- Installer -------------------------------------------------------------

fn install_fs_iface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &'static str,
    parent: Option<&str>,
) -> Option<Local<'s, v8::Object>> {
    let ctor = make_ctor(scope, cb_illegal_ctor, name, 0, None)?;
    let proto = prop_obj(scope, ctor.into(), "prototype")?;
    if let Some(pname) = parent {
        if let Some(pctor_v) = get_prop(scope, global, pname) {
            if let Some(pctor_obj) = as_obj(pctor_v) {
                let _ = ctor.set_prototype(scope, pctor_v);
                if let Some(pproto) = get_prop(scope, pctor_obj, "prototype") {
                    let _ = proto.set_prototype(scope, pproto);
                }
            }
        }
    }
    define_to_string_tag_getter(scope, global, proto, name);
    let k = v8_str(scope, name);
    let _ = global.define_own_property(scope, k.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
    Some(proto)
}

pub fn install_datatransfer_fs(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    // 1. Wire DataTransferItem.prototype
    if let Some(dti_proto) = prop_obj(scope, global, "DataTransferItem")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        def_named_accessor(scope, dti_proto, "kind", Some(cb_dti_kind_get), None);
        def_named_accessor(scope, dti_proto, "type", Some(cb_dti_type_get), None);
        define_method_on(scope, dti_proto, "getAsFile", cb_dti_get_as_file, 0, None);
        define_method_on(
            scope,
            dti_proto,
            "getAsString",
            cb_dti_get_as_string,
            1,
            None,
        );
        define_method_on(
            scope,
            dti_proto,
            "webkitGetAsEntry",
            cb_dti_webkit_get_as_entry,
            0,
            None,
        );
    }

    // 2. Wire DataTransferItemList.prototype
    if let Some(dtil_proto) = prop_obj(scope, global, "DataTransferItemList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        def_named_accessor(scope, dtil_proto, "length", Some(cb_dtil_length_get), None);
        define_method_on(scope, dtil_proto, "item", cb_dtil_item, 1, None);
        define_method_on(scope, dtil_proto, "add", cb_dtil_add, 1, None);
        define_method_on(scope, dtil_proto, "remove", cb_dtil_remove, 1, None);
        define_method_on(scope, dtil_proto, "clear", cb_dtil_clear, 0, None);
    }

    // 3. Install FileSystemEntry hierarchy
    if !prop_bool(scope, global, "FileSystemEntry") {
        if let Some(fse_proto) = install_fs_iface(scope, global, "FileSystemEntry", None) {
            def_named_accessor(scope, fse_proto, "isFile", Some(cb_fse_is_file_get), None);
            def_named_accessor(
                scope,
                fse_proto,
                "isDirectory",
                Some(cb_fse_is_dir_get),
                None,
            );
            def_named_accessor(scope, fse_proto, "name", Some(cb_fse_name_get), None);
            def_named_accessor(
                scope,
                fse_proto,
                "fullPath",
                Some(cb_fse_full_path_get),
                None,
            );
            def_named_accessor(
                scope,
                fse_proto,
                "filesystem",
                Some(cb_fse_filesystem_get),
                None,
            );
        }
    }
    if !prop_bool(scope, global, "FileSystemFileEntry") {
        if let Some(fsfe_proto) = install_fs_iface(
            scope,
            global,
            "FileSystemFileEntry",
            Some("FileSystemEntry"),
        ) {
            define_method_on(scope, fsfe_proto, "file", cb_fsfe_file, 1, None);
        }
    }
    if !prop_bool(scope, global, "FileSystemDirectoryEntry") {
        if let Some(fsde_proto) = install_fs_iface(
            scope,
            global,
            "FileSystemDirectoryEntry",
            Some("FileSystemEntry"),
        ) {
            define_method_on(
                scope,
                fsde_proto,
                "createReader",
                cb_fsde_create_reader,
                0,
                None,
            );
        }
    }
    if !prop_bool(scope, global, "FileSystemDirectoryReader") {
        if let Some(fsdr_proto) = install_fs_iface(scope, global, "FileSystemDirectoryReader", None)
        {
            define_method_on(
                scope,
                fsdr_proto,
                "readEntries",
                cb_fsdr_read_entries,
                1,
                None,
            );
        }
    }
}
