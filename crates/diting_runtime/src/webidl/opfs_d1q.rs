//! Origin Private File System (OPFS): `navigator.storage.getDirectory()`,
//! `FileSystemHandle`, `FileSystemDirectoryHandle`, `FileSystemFileHandle`,
//! `FileSystemWritableFileStream`, plus `structuredClone` / `MessagePort`
//! handle capability cloning.
//!
//! Path-based virtual filesystem scoped per origin (stored in a realm patch
//! slot). Handles are capability objects referencing `(origin, path, kind)` so
//! removing an entry causes `getFile()` to reject with `NotFoundError` and
//! recreating the same path revives existing handles (matching Chrome OPFS).

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::new_dom_exception;
use super::finalize_window::{make_native_fn, RawCb};
use super::storage_api::storage_origin;
use super::tail_dom_canvas::{alloc_patch_slot, proto_of, read_patch_slot};

pub(crate) fn opfs_d1q_external_refs() -> [RawCb; 8] {
    [
        cb_storage_get_directory,
        cb_fs_handle_kind,
        cb_fs_handle_name,
        cb_fs_is_same_entry,
        cb_fs_dir_method,
        cb_fs_file_method,
        cb_fs_writable_method,
        cb_fs_iter_next,
    ]
}

// Realm patch slot holds an Object:
//   roots: Map<origin_str, { dirs: Set<path>, files: Map<path, Uint8Array> }>
//   slot_id: stored on handle objects as hidden `_opfsSlot`? No: keep global slot index in `args.data()`.

fn get_opfs_root_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Map>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
}

fn origin_store<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    roots: Local<'_, v8::Map>,
    origin: &str,
) -> Local<'s, v8::Object> {
    let ok = v8_str(scope, origin);
    if let Some(existing) = roots
        .get(scope, ok.into())
        .filter(|v| !v.is_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return existing;
    }
    let st = v8::Object::new(scope);
    let dirs = v8::Set::new(scope);
    let root_path = v8_str(scope, "");
    let _ = dirs.add(scope, root_path.into());
    let files = v8::Map::new(scope);
    set_prop(scope, st, "dirs", dirs.into());
    set_prop(scope, st, "files", files.into());
    let _ = roots.set(scope, ok.into(), st.into());
    st
}

fn p_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let res = v8::PromiseResolver::new(scope)?;
    res.resolve(scope, val);
    Some(res.get_promise(scope).into())
}

fn p_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    err: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let res = v8::PromiseResolver::new(scope)?;
    res.reject(scope, err);
    Some(res.get_promise(scope).into())
}

fn p_reject_dom<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    msg: &str,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let err = new_dom_exception(scope, msg, name);
    p_reject(scope, err)
}

const MAX_OPFS_ENTRY_NAME_BYTES: usize = 512;
const MAX_OPFS_PATH_BYTES: usize = 4096;

fn valid_entry_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_OPFS_ENTRY_NAME_BYTES
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

fn join_path(parent: &str, child: &str) -> Option<String> {
    let joined = if parent.is_empty() {
        child.to_string()
    } else {
        format!("{parent}/{child}")
    };
    (joined.len() <= MAX_OPFS_PATH_BYTES).then_some(joined)
}

fn base_name(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

fn set_opfs_priv(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
    val: Local<'_, v8::Value>,
) {
    let pk = super::v8_util::priv_key(scope, key);
    let _ = obj.set_private(scope, pk, val);
}

fn get_opfs_priv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> Option<Local<'s, v8::Value>> {
    let pk = super::v8_util::priv_key(scope, key);
    if obj.has_private(scope, pk) != Some(true) {
        return None;
    }
    obj.get_private(scope, pk)
}

fn mint_handle<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    proto_name: &str,
    origin: &str,
    path: &str,
    kind: &str,
) -> Option<Local<'s, v8::Object>> {
    let proto = proto_of(scope, global, proto_name)?;
    let obj = v8::Object::with_prototype_and_properties(scope, proto.into(), &[], &[]);
    let ov = v8_str(scope, origin);
    let pv = v8_str(scope, path);
    let kv = v8_str(scope, kind);
    let nv = v8_str(scope, base_name(path));
    set_opfs_priv(scope, obj, "diting:opfs_origin", ov.into());
    set_opfs_priv(scope, obj, "diting:opfs_path", pv.into());
    set_opfs_priv(scope, obj, "diting:opfs_kind", kv.into());
    set_opfs_priv(scope, obj, "diting:opfs_name", nv.into());
    Some(obj)
}

pub(crate) fn mint_opfs_handle_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    origin: &str,
    path: &str,
    kind: &str,
) -> Option<Local<'s, v8::Value>> {
    let proto_name = if kind == "directory" {
        "FileSystemDirectoryHandle"
    } else {
        "FileSystemFileHandle"
    };
    mint_handle(scope, global, proto_name, origin, path, kind).map(Into::into)
}

pub(crate) fn read_opfs_handle_meta(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<(String, String, String)> {
    let origin = get_opfs_priv(scope, obj, "diting:opfs_origin")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))?;
    let path = get_opfs_priv(scope, obj, "diting:opfs_path")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))?;
    let kind = get_opfs_priv(scope, obj, "diting:opfs_kind")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))?;
    Some((origin, path, kind))
}

pub(crate) fn try_clone_opfs_handle<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let (origin, path, kind) = read_opfs_handle_meta(scope, obj)?;
    mint_opfs_handle_value(scope, global, &origin, &path, &kind)
}

fn handle_meta(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<(String, String, String)> {
    read_opfs_handle_meta(scope, obj)
}

fn get_dirs_files<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Set>, Local<'s, v8::Map>)> {
    let dirs = get_prop(scope, st, "dirs").and_then(|v| Local::<v8::Set>::try_from(v).ok())?;
    let files = get_prop(scope, st, "files").and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
    Some((dirs, files))
}

fn u8_bytes_from_v8(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Vec<u8>> {
    if val.is_string() {
        return Some(val.to_rust_string_lossy(scope).into_bytes());
    }
    if let Some(bytes) = super::v8_util::bytes_from_buffer_source(val) {
        return Some(bytes);
    }
    if let Ok(obj) = Local::<v8::Object>::try_from(val) {
        if let Some(bv) = get_prop(scope, obj, "_bytes") {
            // Blob/File `_bytes` is a direct buffer source; never recurse on
            // arbitrary cyclic `{ _bytes: self }` objects.
            if let Some(bytes) = super::v8_util::bytes_from_buffer_source(bv) {
                return Some(bytes);
            }
            if bv.is_string() {
                return Some(bv.to_rust_string_lossy(scope).into_bytes());
            }
        }
    }
    None
}

fn v8_u8_from_slice<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: &[u8],
) -> Option<Local<'s, v8::Uint8Array>> {
    Some(super::v8_util::uint8_array_from_slice(scope, data))
}

unsafe extern "C" fn cb_storage_get_directory(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let origin = storage_origin(scope, global)
        .or_else(|| {
            get_prop(scope, global, "origin")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty() && s != "null")
        })
        .unwrap_or_else(|| "null".to_string());
    if origin == "null" {
        if let Some(p) = p_reject_dom(
            scope,
            "Storage directory access is denied in an opaque origin.",
            "SecurityError",
        ) {
            rv.set(p);
        }
        return;
    }
    if let Some(shared) = crate::worker_bridge::shared_opfs_of(scope) {
        if !shared.ensure_origin(&origin) {
            if let Some(p) = p_reject_dom(
                scope,
                "OPFS origin storage quota exceeded.",
                "QuotaExceededError",
            ) {
                rv.set(p);
            }
            return;
        }
    } else if let Some(roots) = get_opfs_root_slot(scope, global, slot) {
        let _ = origin_store(scope, roots, &origin);
    }
    if let Some(h) = mint_handle(
        scope,
        global,
        "FileSystemDirectoryHandle",
        &origin,
        "",
        "directory",
    ) {
        if let Some(p) = p_resolve(scope, h.into()) {
            rv.set(p);
        }
    }
}

unsafe extern "C" fn cb_fs_handle_kind(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(v) = get_opfs_priv(scope, args.this(), "diting:opfs_kind") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_fs_handle_name(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(v) = get_opfs_priv(scope, args.this(), "diting:opfs_name") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_fs_is_same_entry(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let same = handle_meta(scope, args.this())
        .zip(
            Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|o| handle_meta(scope, o)),
        )
        .is_some_and(|(a, b)| a == b);
    let bv = v8::Boolean::new(scope, same);
    if let Some(p) = p_resolve(scope, bv.into()) {
        rv.set(p);
    }
}

unsafe extern "C" fn cb_fs_iter_next(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let idx = get_prop(scope, this, "_idx")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let items = get_prop(scope, this, "_items").and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let res = v8::Object::new(scope);
    if let Some(arr) = items {
        if idx < arr.length() {
            let next_i = v8::Integer::new_from_unsigned(scope, idx + 1);
            set_prop(scope, this, "_idx", next_i.into());
            let val = arr
                .get_index(scope, idx)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let fls = v8::Boolean::new(scope, false);
            set_prop(scope, res, "value", val);
            set_prop(scope, res, "done", fls.into());
            if let Some(p) = p_resolve(scope, res.into()) {
                rv.set(p);
            }
            return;
        }
    }
    let tru = v8::Boolean::new(scope, true);
    let undef = v8::undefined(scope);
    set_prop(scope, res, "value", undef.into());
    set_prop(scope, res, "done", tru.into());
    if let Some(p) = p_resolve(scope, res.into()) {
        rv.set(p);
    }
}

// packed data: (slot << 4) | op
// op: 0=getDirectoryHandle, 1=getFileHandle, 2=removeEntry, 3=resolve, 4=entries, 5=keys, 6=values
unsafe extern "C" fn cb_fs_dir_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, op) = (packed >> 4, packed & 15);
    let global = scope.get_current_context().global(scope);
    let Some((origin, dir_path, _)) = handle_meta(scope, args.this()) else {
        if let Some(p) = p_reject_dom(
            scope,
            "Invalid FileSystemDirectoryHandle.",
            "InvalidStateError",
        ) {
            rv.set(p);
        }
        return;
    };
    let shared_opt = crate::worker_bridge::shared_opfs_of(scope);
    let local_df = if shared_opt.is_none() {
        let Some(roots) = get_opfs_root_slot(scope, global, slot) else {
            return;
        };
        let st = origin_store(scope, roots, &origin);
        get_dirs_files(scope, st)
    } else {
        None
    };
    if shared_opt.is_none() && local_df.is_none() {
        return;
    }
    let dir_exists = if let Some(ref shared) = shared_opt {
        shared
            .with_origin_read(&origin, |d| d.dirs.contains(&dir_path))
            .unwrap_or(false)
    } else if let Some((dirs, _)) = local_df {
        let dp_v = v8_str(scope, &dir_path);
        dirs.has(scope, dp_v.into()).unwrap_or(false)
    } else {
        false
    };
    if !dir_exists && op != 3 {
        if let Some(p) = p_reject_dom(scope, "Directory not found.", "NotFoundError") {
            rv.set(p);
        }
        return;
    }

    match op {
        0 | 1 => {
            let name = args.get(0).to_rust_string_lossy(scope);
            if !valid_entry_name(&name) {
                let msg = v8_str(scope, "Name is not allowed.");
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = p_reject(scope, err) {
                    rv.set(p);
                }
                return;
            }
            let create = Local::<v8::Object>::try_from(args.get(1))
                .ok()
                .and_then(|o| get_prop(scope, o, "create"))
                .is_some_and(|v| v.boolean_value(scope));
            let Some(target) = join_path(&dir_path, &name) else {
                if let Some(p) = p_reject_dom(
                    scope,
                    "OPFS path length exceeds limit.",
                    "QuotaExceededError",
                ) {
                    rv.set(p);
                }
                return;
            };
            let (is_dir, is_file) = if let Some(ref shared) = shared_opt {
                shared
                    .with_origin_read(&origin, |d| {
                        (d.dirs.contains(&target), d.files.contains_key(&target))
                    })
                    .unwrap_or((false, false))
            } else if let Some((dirs, files)) = local_df {
                let tv = v8_str(scope, &target);
                (
                    dirs.has(scope, tv.into()).unwrap_or(false),
                    files.has(scope, tv.into()).unwrap_or(false),
                )
            } else {
                (false, false)
            };
            if op == 0 {
                if is_file {
                    if let Some(p) =
                        p_reject_dom(scope, "A file exists at this path.", "TypeMismatchError")
                    {
                        rv.set(p);
                    }
                    return;
                }
                if !is_dir {
                    if !create {
                        if let Some(p) =
                            p_reject_dom(scope, "Directory not found.", "NotFoundError")
                        {
                            rv.set(p);
                        }
                        return;
                    }
                    if let Some(ref shared) = shared_opt {
                        match shared.with_origin_write(&origin, |d| d.insert_dir(target.clone())) {
                            Some(Ok(())) => {}
                            Some(Err(msg)) => {
                                if let Some(p) = p_reject_dom(scope, msg, "QuotaExceededError") {
                                    rv.set(p);
                                }
                                return;
                            }
                            None => {
                                if let Some(p) = p_reject_dom(
                                    scope,
                                    "OPFS origin storage quota exceeded.",
                                    "QuotaExceededError",
                                ) {
                                    rv.set(p);
                                }
                                return;
                            }
                        }
                    } else if let Some((dirs, _)) = local_df {
                        if dirs.size() >= crate::worker_bridge::MAX_OPFS_DIRS_PER_ORIGIN {
                            if let Some(p) = p_reject_dom(
                                scope,
                                "OPFS directory quota exceeded.",
                                "QuotaExceededError",
                            ) {
                                rv.set(p);
                            }
                            return;
                        }
                        let tv = v8_str(scope, &target);
                        let _ = dirs.add(scope, tv.into());
                    }
                }
                if let Some(h) = mint_handle(
                    scope,
                    global,
                    "FileSystemDirectoryHandle",
                    &origin,
                    &target,
                    "directory",
                ) {
                    if let Some(p) = p_resolve(scope, h.into()) {
                        rv.set(p);
                    }
                }
            } else {
                if is_dir {
                    if let Some(p) = p_reject_dom(
                        scope,
                        "A directory exists at this path.",
                        "TypeMismatchError",
                    ) {
                        rv.set(p);
                    }
                    return;
                }
                if !is_file {
                    if !create {
                        if let Some(p) = p_reject_dom(scope, "File not found.", "NotFoundError") {
                            rv.set(p);
                        }
                        return;
                    }
                    if let Some(ref shared) = shared_opt {
                        match shared.with_origin_write(&origin, |d| {
                            d.insert_file(target.clone(), std::sync::Arc::from([]))
                        }) {
                            Some(Ok(())) => {}
                            Some(Err(msg)) => {
                                if let Some(p) = p_reject_dom(scope, msg, "QuotaExceededError") {
                                    rv.set(p);
                                }
                                return;
                            }
                            None => {
                                if let Some(p) = p_reject_dom(
                                    scope,
                                    "OPFS origin storage quota exceeded.",
                                    "QuotaExceededError",
                                ) {
                                    rv.set(p);
                                }
                                return;
                            }
                        }
                    } else if let Some((_, files)) = local_df {
                        if files.size() >= crate::worker_bridge::MAX_OPFS_FILES_PER_ORIGIN {
                            if let Some(p) = p_reject_dom(
                                scope,
                                "OPFS file count quota exceeded.",
                                "QuotaExceededError",
                            ) {
                                rv.set(p);
                            }
                            return;
                        }
                        let tv = v8_str(scope, &target);
                        if let Some(empty) = v8_u8_from_slice(scope, &[]) {
                            let _ = files.set(scope, tv.into(), empty.into());
                        }
                    }
                }
                if let Some(h) = mint_handle(
                    scope,
                    global,
                    "FileSystemFileHandle",
                    &origin,
                    &target,
                    "file",
                ) {
                    if let Some(p) = p_resolve(scope, h.into()) {
                        rv.set(p);
                    }
                }
            }
        }
        2 => {
            // removeEntry(name, { recursive })
            let name = args.get(0).to_rust_string_lossy(scope);
            if !valid_entry_name(&name) {
                let msg = v8_str(scope, "Name is not allowed.");
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = p_reject(scope, err) {
                    rv.set(p);
                }
                return;
            }
            let recursive = Local::<v8::Object>::try_from(args.get(1))
                .ok()
                .and_then(|o| get_prop(scope, o, "recursive"))
                .is_some_and(|v| v.boolean_value(scope));
            let Some(target) = join_path(&dir_path, &name) else {
                if let Some(p) = p_reject_dom(scope, "Entry not found.", "NotFoundError") {
                    rv.set(p);
                }
                return;
            };
            if let Some(ref shared) = shared_opt {
                let outcome = shared.with_origin_write(&origin, |d| {
                    if d.remove_file(&target) {
                        return Ok(());
                    }
                    if !d.dirs.contains(&target) {
                        return Err(("Entry not found.", "NotFoundError"));
                    }
                    let prefix = format!("{target}/");
                    let has_children = d.dirs.iter().any(|k| k.starts_with(&prefix))
                        || d.files.keys().any(|k| k.starts_with(&prefix));
                    if !recursive && has_children {
                        return Err((
                            "The object can not be modified in this way.",
                            "InvalidModificationError",
                        ));
                    }
                    d.remove_subtree(&target, &prefix);
                    Ok(())
                });
                match outcome {
                    Some(Ok(())) => {
                        let undef = v8::undefined(scope);
                        if let Some(p) = p_resolve(scope, undef.into()) {
                            rv.set(p);
                        }
                    }
                    Some(Err((msg, code))) => {
                        if let Some(p) = p_reject_dom(scope, msg, code) {
                            rv.set(p);
                        }
                    }
                    None => {}
                }
                return;
            }
            let Some((dirs, files)) = local_df else {
                return;
            };
            let tv = v8_str(scope, &target);
            if files.has(scope, tv.into()).unwrap_or(false) {
                let _ = files.delete(scope, tv.into());
                let undef = v8::undefined(scope);
                if let Some(p) = p_resolve(scope, undef.into()) {
                    rv.set(p);
                }
                return;
            }
            if !dirs.has(scope, tv.into()).unwrap_or(false) {
                if let Some(p) = p_reject_dom(scope, "Entry not found.", "NotFoundError") {
                    rv.set(p);
                }
                return;
            }
            let prefix = format!("{target}/");
            let mut child_dirs = Vec::new();
            let d_arr = dirs.as_array(scope);
            for i in 0..d_arr.length() {
                if let Some(v) = d_arr.get_index(scope, i) {
                    let s = v.to_rust_string_lossy(scope);
                    if s.starts_with(&prefix) {
                        child_dirs.push(v);
                    }
                }
            }
            let mut child_files = Vec::new();
            let f_arr = files.as_array(scope);
            let mut i = 0;
            while i < f_arr.length() {
                if let Some(k) = f_arr.get_index(scope, i) {
                    let s = k.to_rust_string_lossy(scope);
                    if s.starts_with(&prefix) {
                        child_files.push(k);
                    }
                }
                i += 2;
            }
            if !recursive && (!child_dirs.is_empty() || !child_files.is_empty()) {
                if let Some(p) = p_reject_dom(
                    scope,
                    "The object can not be modified in this way.",
                    "InvalidModificationError",
                ) {
                    rv.set(p);
                }
                return;
            }
            for k in child_files {
                let _ = files.delete(scope, k);
            }
            for k in child_dirs {
                let _ = dirs.delete(scope, k);
            }
            let _ = dirs.delete(scope, tv.into());
            let undef = v8::undefined(scope);
            if let Some(p) = p_resolve(scope, undef.into()) {
                rv.set(p);
            }
        }
        3 => {
            // resolve(possibleDescendant)
            let Some((o2, p2, _)) = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|o| handle_meta(scope, o))
            else {
                let nul = v8::null(scope);
                if let Some(p) = p_resolve(scope, nul.into()) {
                    rv.set(p);
                }
                return;
            };
            if o2 != origin {
                let nul = v8::null(scope);
                if let Some(p) = p_resolve(scope, nul.into()) {
                    rv.set(p);
                }
                return;
            }
            let rel = if p2 == dir_path {
                Some("")
            } else if dir_path.is_empty() {
                Some(p2.as_str())
            } else {
                p2.strip_prefix(&format!("{dir_path}/"))
            };
            let val: Local<v8::Value> = match rel {
                Some("") => v8::Array::new(scope, 0).into(),
                Some(r) => {
                    let parts: Vec<Local<v8::Value>> =
                        r.split('/').map(|s| v8_str(scope, s).into()).collect();
                    v8::Array::new_with_elements(scope, &parts).into()
                }
                None => v8::null(scope).into(),
            };
            if let Some(p) = p_resolve(scope, val) {
                rv.set(p);
            }
        }
        4..=6 => {
            // entries / keys / values async iterable
            let prefix = if dir_path.is_empty() {
                String::new()
            } else {
                format!("{dir_path}/")
            };
            let mut entries: Vec<(String, Local<v8::Value>)> = Vec::new();
            if let Some(ref shared) = shared_opt {
                let raw_list = shared
                    .with_origin_read(&origin, |d| {
                        let mut out = Vec::new();
                        for s in &d.dirs {
                            if !s.is_empty() && s.starts_with(&prefix) {
                                let rest = &s[prefix.len()..];
                                if !rest.is_empty() && !rest.contains('/') {
                                    out.push((rest.to_string(), s.clone(), true));
                                }
                            }
                        }
                        for s in d.files.keys() {
                            if s.starts_with(&prefix) {
                                let rest = &s[prefix.len()..];
                                if !rest.is_empty() && !rest.contains('/') {
                                    out.push((rest.to_string(), s.clone(), false));
                                }
                            }
                        }
                        out
                    })
                    .unwrap_or_default();
                for (rest, full_path, is_d) in raw_list {
                    let (p_nm, k_nm) = if is_d {
                        ("FileSystemDirectoryHandle", "directory")
                    } else {
                        ("FileSystemFileHandle", "file")
                    };
                    if let Some(h) = mint_handle(scope, global, p_nm, &origin, &full_path, k_nm) {
                        entries.push((rest, h.into()));
                    }
                }
            } else if let Some((dirs, files)) = local_df {
                let d_arr = dirs.as_array(scope);
                for i in 0..d_arr.length() {
                    if let Some(v) = d_arr.get_index(scope, i) {
                        let s = v.to_rust_string_lossy(scope);
                        if !s.is_empty() && s.starts_with(&prefix) {
                            let rest = &s[prefix.len()..];
                            if !rest.is_empty() && !rest.contains('/') {
                                if let Some(h) = mint_handle(
                                    scope,
                                    global,
                                    "FileSystemDirectoryHandle",
                                    &origin,
                                    &s,
                                    "directory",
                                ) {
                                    entries.push((rest.to_string(), h.into()));
                                }
                            }
                        }
                    }
                }
                let f_arr = files.as_array(scope);
                let mut i = 0;
                while i < f_arr.length() {
                    if let Some(k) = f_arr.get_index(scope, i) {
                        let s = k.to_rust_string_lossy(scope);
                        if s.starts_with(&prefix) {
                            let rest = &s[prefix.len()..];
                            if !rest.is_empty() && !rest.contains('/') {
                                if let Some(h) = mint_handle(
                                    scope,
                                    global,
                                    "FileSystemFileHandle",
                                    &origin,
                                    &s,
                                    "file",
                                ) {
                                    entries.push((rest.to_string(), h.into()));
                                }
                            }
                        }
                    }
                    i += 2;
                }
            }
            let out = v8::Array::new(scope, entries.len() as i32);
            for (idx, (nm, h)) in entries.into_iter().enumerate() {
                let item: Local<v8::Value> = match op {
                    4 => {
                        let n_v = v8_str(scope, &nm);
                        v8::Array::new_with_elements(scope, &[n_v.into(), h]).into()
                    }
                    5 => v8_str(scope, &nm).into(),
                    _ => h,
                };
                out.set_index(scope, idx as u32, item);
            }
            let iter = v8::Object::new(scope);
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, iter, "_items", out.into());
            set_prop(scope, iter, "_idx", z.into());
            if let Some(next_fn) = make_native_fn(scope, cb_fs_iter_next, "next", 0, None) {
                set_prop(scope, iter, "next", next_fn.into());
            }
            let self_fn = v8::Function::builder(
                |_: &mut v8::PinScope<'_, '_>,
                 args: v8::FunctionCallbackArguments<'_>,
                 mut rv: v8::ReturnValue<'_>| {
                    rv.set(args.this().into());
                },
            )
            .build(scope);
            if let Some(sf) = self_fn {
                let sym = v8::Symbol::get_async_iterator(scope);
                let _ = iter.set(scope, sym.into(), sf.into());
            }
            rv.set(iter.into());
        }
        _ => {}
    }
}

// packed data: (slot << 4) | op  (0 = getFile, 1 = createWritable)
unsafe extern "C" fn cb_fs_file_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, op) = (packed >> 4, packed & 15);
    let global = scope.get_current_context().global(scope);
    let Some((origin, path, _)) = handle_meta(scope, args.this()) else {
        if let Some(p) = p_reject_dom(scope, "Invalid FileSystemFileHandle.", "InvalidStateError") {
            rv.set(p);
        }
        return;
    };
    let stored_opt: Option<Vec<u8>> =
        if let Some(shared) = crate::worker_bridge::shared_opfs_of(scope) {
            shared
                .with_origin_read(&origin, |d| d.files.get(&path).map(|b| b.to_vec()))
                .flatten()
        } else {
            let Some(roots) = get_opfs_root_slot(scope, global, slot) else {
                return;
            };
            let st = origin_store(scope, roots, &origin);
            let Some((_, files)) = get_dirs_files(scope, st) else {
                return;
            };
            let pv = v8_str(scope, &path);
            if files.has(scope, pv.into()).unwrap_or(false) {
                Some(
                    files
                        .get(scope, pv.into())
                        .and_then(|v| u8_bytes_from_v8(scope, v))
                        .unwrap_or_default(),
                )
            } else {
                None
            }
        };
    let Some(stored) = stored_opt else {
        if let Some(p) = p_reject_dom(
            scope,
            "A requested file or directory could not be found at the time an operation was processed.",
            "NotFoundError",
        ) {
            rv.set(p);
        }
        return;
    };
    let pv = v8_str(scope, &path);

    if op == 0 {
        let Some(u8_copy) = v8_u8_from_slice(scope, &stored) else {
            return;
        };
        let Some(file_ctor) =
            get_prop(scope, global, "File").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            return;
        };
        let parts_arr = v8::Array::new_with_elements(scope, &[u8_copy.into()]);
        let nm = v8_str(scope, base_name(&path));
        if let Some(f) = file_ctor.new_instance(scope, &[parts_arr.into(), nm.into()]) {
            if let Some(p) = p_resolve(scope, f.into()) {
                rv.set(p);
            }
        }
    } else {
        let keep = Local::<v8::Object>::try_from(args.get(0))
            .ok()
            .and_then(|o| get_prop(scope, o, "keepExistingData"))
            .is_some_and(|v| v.boolean_value(scope));
        let init_bytes = if keep { stored } else { Vec::new() };
        let Some(u8_buf) = v8_u8_from_slice(scope, &init_bytes) else {
            return;
        };
        let Some(proto) = proto_of(scope, global, "FileSystemWritableFileStream") else {
            return;
        };
        let w_box = v8::Array::new(scope, 1);
        let sink = v8::Object::new(scope);
        for (mname, sop) in [("close", 3), ("abort", 4)] {
            let ctx = v8::Array::new(scope, 2);
            let pv_op = v8::Integer::new(scope, (slot << 4) | sop);
            ctx.set_index(scope, 0, pv_op.into());
            ctx.set_index(scope, 1, w_box.into());
            if let Some(f) =
                make_native_fn(scope, cb_fs_writable_method, mname, 0, Some(ctx.into()))
            {
                set_prop(scope, sink, mname, f.into());
            }
        }
        let w = get_prop(scope, global, "WritableStream")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|ctor| ctor.new_instance(scope, &[sink.into()]))
            .inspect(|ws| {
                let _ = ws.set_prototype(scope, proto.into());
            })
            .unwrap_or_else(|| {
                v8::Object::with_prototype_and_properties(scope, proto.into(), &[], &[])
            });
        w_box.set_index(scope, 0, w.into());
        let ov = v8_str(scope, &origin);
        let z = v8::Integer::new(scope, 0);
        let fls = v8::Boolean::new(scope, false);
        for (k, v) in [
            ("diting:opfs_origin", ov.into()),
            ("diting:opfs_path", pv.into()),
            ("diting:opfs_buf", u8_buf.into()),
            ("diting:opfs_pos", z.into()),
            ("diting:opfs_closed", fls.into()),
        ] {
            set_opfs_priv(scope, w, k, v);
        }
        if let Some(p) = p_resolve(scope, w.into()) {
            rv.set(p);
        }
    }
}

// packed data: (slot << 4) | op  (0=write, 1=seek, 2=truncate, 3=close, 4=abort)
unsafe extern "C" fn cb_fs_writable_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let (packed, this) = if let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) {
        let pk = ctx
            .get_index(scope, 0)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let Some(w) = ctx
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .and_then(|b| b.get_index(scope, 0))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        (pk, w)
    } else {
        (args.data().int32_value(scope).unwrap_or(0), args.this())
    };
    let (slot, op) = (packed >> 4, packed & 15);
    let global = scope.get_current_context().global(scope);
    if get_opfs_priv(scope, this, "diting:opfs_origin").is_none() {
        let msg = v8_str(scope, "Invalid FileSystemWritableFileStream.");
        let err = v8::Exception::type_error(scope, msg);
        if let Some(p) = p_reject(scope, err) {
            rv.set(p);
        }
        return;
    }
    if get_opfs_priv(scope, this, "diting:opfs_closed").is_some_and(|v| v.boolean_value(scope)) {
        let msg = v8_str(scope, "Writable stream is closed.");
        let err = v8::Exception::type_error(scope, msg);
        if let Some(p) = p_reject(scope, err) {
            rv.set(p);
        }
        return;
    }
    let mut buf = get_opfs_priv(scope, this, "diting:opfs_buf")
        .and_then(|v| u8_bytes_from_v8(scope, v))
        .unwrap_or_default();
    let mut pos = get_opfs_priv(scope, this, "diting:opfs_pos")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;

    match op {
        0 => {
            // write(data | { type, data, position, size })
            let arg = args.get(0);
            let mut mode = "write".to_string();
            let mut data_val = arg;
            let mut opt_pos: Option<usize> = None;
            let mut opt_size: Option<usize> = None;
            if let Ok(o) = Local::<v8::Object>::try_from(arg) {
                if let Some(tv) = get_prop(scope, o, "type").filter(|v| v.is_string()) {
                    let ts = tv.to_rust_string_lossy(scope);
                    if matches!(ts.as_str(), "write" | "seek" | "truncate") {
                        mode = ts;
                        if let Some(dv) = get_prop(scope, o, "data") {
                            data_val = dv;
                        }
                        if let Some(pv) =
                            get_prop(scope, o, "position").and_then(|v| v.uint32_value(scope))
                        {
                            opt_pos = Some(pv as usize);
                        }
                        if let Some(sv) =
                            get_prop(scope, o, "size").and_then(|v| v.uint32_value(scope))
                        {
                            opt_size = Some(sv as usize);
                        }
                    }
                }
            }
            const MAX_OPFS_FILE_BYTES: usize = 64 * 1024 * 1024;
            match mode.as_str() {
                "seek" => {
                    if let Some(p) = opt_pos {
                        pos = p;
                    }
                }
                "truncate" => {
                    let sz = opt_size.unwrap_or(0);
                    if sz > MAX_OPFS_FILE_BYTES {
                        let err = new_dom_exception(
                            scope,
                            "Requested OPFS file size exceeds quota.",
                            "QuotaExceededError",
                        );
                        if let Some(p) = p_reject(scope, err) {
                            rv.set(p);
                        }
                        return;
                    }
                    buf.resize(sz, 0);
                    if pos > sz {
                        pos = sz;
                    }
                }
                _ => {
                    if let Some(p) = opt_pos {
                        pos = p;
                    }
                    let chunk = u8_bytes_from_v8(scope, data_val).unwrap_or_default();
                    let Some(end) = pos
                        .checked_add(chunk.len())
                        .filter(|&e| e <= MAX_OPFS_FILE_BYTES)
                    else {
                        let err = new_dom_exception(
                            scope,
                            "Requested OPFS write exceeds quota.",
                            "QuotaExceededError",
                        );
                        if let Some(p) = p_reject(scope, err) {
                            rv.set(p);
                        }
                        return;
                    };
                    if end > buf.len() {
                        buf.resize(end, 0);
                    }
                    buf[pos..end].copy_from_slice(&chunk);
                    pos = end;
                }
            }
            if let Some(u8_buf) = v8_u8_from_slice(scope, &buf) {
                set_opfs_priv(scope, this, "diting:opfs_buf", u8_buf.into());
            }
            let pv = v8::Integer::new_from_unsigned(scope, pos as u32);
            set_opfs_priv(scope, this, "diting:opfs_pos", pv.into());
            let undef = v8::undefined(scope);
            if let Some(p) = p_resolve(scope, undef.into()) {
                rv.set(p);
            }
        }
        1 => {
            // seek(position)
            let new_pos = args.get(0).uint32_value(scope).unwrap_or(0);
            let pv = v8::Integer::new_from_unsigned(scope, new_pos);
            set_opfs_priv(scope, this, "diting:opfs_pos", pv.into());
            let undef = v8::undefined(scope);
            if let Some(p) = p_resolve(scope, undef.into()) {
                rv.set(p);
            }
        }
        2 => {
            // truncate(size)
            const MAX_OPFS_FILE_BYTES: usize = 64 * 1024 * 1024;
            let sz = args.get(0).uint32_value(scope).unwrap_or(0) as usize;
            if sz > MAX_OPFS_FILE_BYTES {
                let err = new_dom_exception(
                    scope,
                    "Requested OPFS file size exceeds quota.",
                    "QuotaExceededError",
                );
                if let Some(p) = p_reject(scope, err) {
                    rv.set(p);
                }
                return;
            }
            buf.resize(sz, 0);
            if pos > sz {
                pos = sz;
            }
            if let Some(u8_buf) = v8_u8_from_slice(scope, &buf) {
                set_opfs_priv(scope, this, "diting:opfs_buf", u8_buf.into());
            }
            let pv = v8::Integer::new_from_unsigned(scope, pos as u32);
            set_opfs_priv(scope, this, "diting:opfs_pos", pv.into());
            let undef = v8::undefined(scope);
            if let Some(p) = p_resolve(scope, undef.into()) {
                rv.set(p);
            }
        }
        3 => {
            // close(): commit atomically to origin store
            let tru = v8::Boolean::new(scope, true);
            set_opfs_priv(scope, this, "diting:opfs_closed", tru.into());
            let origin = get_opfs_priv(scope, this, "diting:opfs_origin")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let path = get_opfs_priv(scope, this, "diting:opfs_path")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if let Some(shared) = crate::worker_bridge::shared_opfs_of(scope) {
                let arc_buf: std::sync::Arc<[u8]> = buf.into();
                match shared.with_origin_write(&origin, |d| d.insert_file(path.clone(), arc_buf)) {
                    Some(Ok(())) => {}
                    Some(Err(msg)) => {
                        if let Some(p) = p_reject_dom(scope, msg, "QuotaExceededError") {
                            rv.set(p);
                        }
                        return;
                    }
                    None => {
                        if let Some(p) = p_reject_dom(
                            scope,
                            "OPFS origin storage quota exceeded.",
                            "QuotaExceededError",
                        ) {
                            rv.set(p);
                        }
                        return;
                    }
                }
            } else if let Some(roots) = get_opfs_root_slot(scope, global, slot) {
                let st = origin_store(scope, roots, &origin);
                if let Some((_, files)) = get_dirs_files(scope, st) {
                    let pv = v8_str(scope, &path);
                    if let Some(u8_buf) = v8_u8_from_slice(scope, &buf) {
                        let _ = files.set(scope, pv.into(), u8_buf.into());
                    }
                }
            }
            let undef = v8::undefined(scope);
            if let Some(p) = p_resolve(scope, undef.into()) {
                rv.set(p);
            }
        }
        4 => {
            let tru = v8::Boolean::new(scope, true);
            set_opfs_priv(scope, this, "diting:opfs_closed", tru.into());
            let undef = v8::undefined(scope);
            if let Some(p) = p_resolve(scope, undef.into()) {
                rv.set(p);
            }
        }
        _ => {}
    }
}

fn def_method(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    arity: i32,
    cb: RawCb,
    data: i32,
) {
    let dv = v8::Integer::new(scope, data);
    if let Some(f) = make_native_fn(scope, cb, name, arity, Some(dv.into())) {
        let k = v8_str(scope, name);
        let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        let _ = call_global(scope, global, "__diting_markNative", &[f.into()]);
    }
}

pub fn install_opfs(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let roots = v8::Map::new(scope);
    let slot = alloc_patch_slot(scope, global, roots.into());

    if let Some(sm_p) = proto_of(scope, global, "StorageManager") {
        def_method(
            scope,
            global,
            sm_p,
            "getDirectory",
            0,
            cb_storage_get_directory,
            slot,
        );
    }

    if let Some(fsh_p) = proto_of(scope, global, "FileSystemHandle") {
        if let Some(oc) =
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            for (name, cb) in [
                ("kind", cb_fs_handle_kind as RawCb),
                ("name", cb_fs_handle_name as RawCb),
            ] {
                if let Some(gf) = make_native_fn(scope, cb, &format!("get {name}"), 0, None) {
                    let desc = v8::Object::new(scope);
                    let tv = v8::Boolean::new(scope, true);
                    set_prop(scope, desc, "get", gf.into());
                    set_prop(scope, desc, "enumerable", tv.into());
                    set_prop(scope, desc, "configurable", tv.into());
                    let k = v8_str(scope, name);
                    let _ = call_method(
                        scope,
                        oc,
                        "defineProperty",
                        &[fsh_p.into(), k.into(), desc.into()],
                    );
                }
            }
        }
        def_method(
            scope,
            global,
            fsh_p,
            "isSameEntry",
            1,
            cb_fs_is_same_entry,
            slot,
        );
    }

    if let Some(dir_p) = proto_of(scope, global, "FileSystemDirectoryHandle") {
        for (name, arity, op) in [
            ("getDirectoryHandle", 1, 0),
            ("getFileHandle", 1, 1),
            ("removeEntry", 1, 2),
            ("resolve", 1, 3),
            ("entries", 0, 4),
            ("keys", 0, 5),
            ("values", 0, 6),
        ] {
            def_method(
                scope,
                global,
                dir_p,
                name,
                arity,
                cb_fs_dir_method,
                (slot << 4) | op,
            );
        }
    }

    if let Some(file_p) = proto_of(scope, global, "FileSystemFileHandle") {
        def_method(
            scope,
            global,
            file_p,
            "getFile",
            0,
            cb_fs_file_method,
            slot << 4,
        );
        def_method(
            scope,
            global,
            file_p,
            "createWritable",
            0,
            cb_fs_file_method,
            (slot << 4) | 1,
        );
    }

    if let Some(w_p) = proto_of(scope, global, "FileSystemWritableFileStream") {
        for (name, arity, op) in [("write", 1, 0), ("seek", 1, 1), ("truncate", 1, 2)] {
            def_method(
                scope,
                global,
                w_p,
                name,
                arity,
                cb_fs_writable_method,
                (slot << 4) | op,
            );
        }
    }
}
