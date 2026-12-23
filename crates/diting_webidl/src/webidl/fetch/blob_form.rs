//! Blob, File, and FormData (+ shared collection/iterable helpers).
//!
//! Replaces:
//! - `blob_file.js`
//! - `form_data.js`

use crate::webidl::core::v8_util::{
    as_fn, as_obj, idx_u32, istr, priv_get, priv_set, set_prop_str, webidl_cb,
};
use v8::{self, Local, Name};

pub(crate) use super::form_data::cb_call_entries;
pub use super::form_data::install_form_data;
use super::form_data::{
    cb_fd_append, cb_fd_delete, cb_fd_entries, cb_fd_for_each, cb_fd_get, cb_fd_get_all, cb_fd_has,
    cb_fd_iter_next, cb_fd_keys, cb_fd_set, cb_fd_values, cb_form_data_ctor,
};
use crate::arena::{get_arena_handle, set_arena_handle, ArenaHandle};
use crate::realm_state::{ensure_realm_from_scope, realm_from_scope};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::value_families::is_instance_of_global;
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::{define_accessor, define_method_on};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_const_tag_get, cb_bytes_to_binary_string, cb_blob_ctor, cb_blob_size_get, cb_blob_type_get,
    cb_blob_bytes_get, cb_blob_bytes_set, cb_blob_slice, cb_blob_text, cb_blob_array_buffer,
    cb_blob_bytes, cb_file_ctor, cb_file_name_get, cb_file_last_modified_get, cb_form_data_ctor,
    cb_fd_append, cb_fd_set, cb_fd_delete, cb_fd_get, cb_fd_get_all, cb_fd_has, cb_fd_entries,
    cb_fd_keys, cb_fd_values, cb_call_entries, cb_fd_for_each, cb_fd_iter_next,
);

/// Native Rust backing state for `Blob` and `File` (stored in
/// `WebidlRealmState::blobs`; zero `WeakMap`s, lazy `Uint8Array`).
#[derive(Clone, Debug, Default)]
pub(crate) struct BlobState {
    pub(crate) bytes: Vec<u8>,
    pub(crate) mime: String,
    pub(crate) file_name: Option<String>,
    pub(crate) last_modified: f64,
}

#[inline]
fn blob_handle_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:blob_h");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn blob_handle(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<ArenaHandle> {
    let pk = blob_handle_priv(scope);
    get_arena_handle(scope, obj, pk)
}

fn with_blob<R>(
    scope: &v8::PinScope<'_, '_>,
    h: ArenaHandle,
    f: impl FnOnce(&BlobState) -> R,
) -> Option<R> {
    let realm = realm_from_scope(scope)?;
    let arena = realm.blobs.borrow();
    arena.get(h).map(f)
}

fn with_blob_mut<R>(
    scope: &v8::PinScope<'_, '_>,
    h: ArenaHandle,
    f: impl FnOnce(&mut BlobState) -> R,
) -> Option<R> {
    let realm = realm_from_scope(scope)?;
    let mut arena = realm.blobs.borrow_mut();
    arena.get_mut(h).map(f)
}

#[inline]
pub(crate) fn is_blob_instance(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    blob_handle(scope, obj).is_some()
}

/// Fast Rust read of a `Blob`/`File`'s bytes directly from `NativeArena<BlobState>`
/// without allocating a V8 `Uint8Array` (falls back to `_bytes` property if needed).
pub(crate) fn blob_bytes_copy(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Vec<u8> {
    if let Some(h) = blob_handle(scope, obj) {
        if let Some(bytes) = with_blob(scope, h, |st| st.bytes.clone()) {
            return bytes;
        }
    }
    if let Some(bv) = get_prop(scope, obj, "_bytes") {
        if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(bv) {
            return copy_uint8_view_bytes(view);
        }
    }
    Vec::new()
}

// ============================================================================
// Shared local helpers
// ============================================================================

#[inline]
pub(crate) fn v8_str<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    if s.len() <= 32 && s.is_ascii() {
        v8::String::new_from_one_byte(scope, s.as_bytes(), v8::NewStringType::Internalized).unwrap()
    } else if let Some(st) = v8::String::new(scope, s) {
        st
    } else {
        let msg = istr(scope, b"Invalid string length");
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
        v8::String::empty(scope)
    }
}

#[inline]
fn is_iframe_url_host(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> bool {
    crate::webidl::core::v8_util::priv_has(scope, obj, b"diting#iframeUrl")
        || crate::webidl::core::v8_util::priv_has(scope, obj, b"diting#iframeEl")
        || crate::webidl::core::v8_util::priv_has(scope, obj, b"diting#iframeFrameEl")
}

#[inline]
pub(crate) fn get_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    if name == "_OPS" {
        return crate::webidl::core::v8_util::ops_obj(scope, obj).map(Into::into);
    }
    if let Some(pk) = crate::webidl::core::v8_util::internal_priv_key(name) {
        return crate::webidl::core::v8_util::priv_get(scope, obj, pk);
    }
    if name == "_url" && is_iframe_url_host(scope, obj) {
        return crate::webidl::core::v8_util::priv_get(scope, obj, b"diting#iframeUrl");
    }
    let k = v8_str(scope, name);
    obj.get(scope, k.into())
}

#[inline]
pub(crate) fn set_prop(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    if let Some(pk) = crate::webidl::core::v8_util::internal_priv_key(name) {
        crate::webidl::core::v8_util::priv_set(scope, obj, pk, val);
        return;
    }
    if name == "_url" && is_iframe_url_host(scope, obj) {
        crate::webidl::core::v8_util::priv_set(scope, obj, b"diting#iframeUrl", val);
        return;
    }
    let k = v8_str(scope, name);
    let _ = obj.set(scope, k.into(), val);
}

#[inline]
pub(crate) fn call_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    recv: Local<'_, v8::Object>,
    name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = get_prop(scope, recv, name)?;
    let func = as_fn(f)?;
    func.call(scope, recv.into(), args)
}

#[inline]
pub(crate) fn call_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = get_prop(scope, global, name)?;
    let func = as_fn(f)?;
    func.call(scope, global.into(), args)
}

#[inline]
fn promise_resolve<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return v8::undefined(scope).into();
    };
    let _ = resolver.resolve(scope, val);
    resolver.get_promise(scope).into()
}

#[inline]
fn promise_reject_illegal<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Value> {
    let msg = v8_str(scope, "Illegal invocation");
    let err = v8::Exception::type_error(scope, msg);
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return v8::undefined(scope).into();
    };
    let _ = resolver.reject(scope, err);
    resolver.get_promise(scope).into()
}

#[inline]
fn is_blob_this(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    blob_handle(scope, this).is_some()
}

pub(crate) fn def_named_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<v8::Object>,
    name: &str,
    getter: Option<RawCb>,
    setter: Option<RawCb>,
) {
    let g = getter.and_then(|cb| {
        let gn = format!("get {name}");
        make_native_fn(scope, cb, &gn, 0, None)
    });
    let s = setter.and_then(|cb| {
        let sn = format!("set {name}");
        make_native_fn(scope, cb, &sn, 1, None)
    });
    let k: Local<Name> = v8_str(scope, name).into();
    define_accessor(scope, proto, k, g, s);
}

pub(crate) fn define_to_string_tag_getter(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<v8::Object>,
    proto: Local<v8::Object>,
    tag: &'static str,
) {
    let sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
    let tag_v = v8_str(scope, tag);
    if let Some(getter) = make_native_fn(
        scope,
        cb_const_tag_get,
        "get [Symbol.toStringTag]",
        0,
        Some(tag_v.into()),
    ) {
        let mut desc =
            v8::PropertyDescriptor::new_from_get_set(getter.into(), v8::undefined(scope).into());
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = proto.define_property(scope, sym, &desc);
    }
}

webidl_cb!(fn cb_const_tag_get(scope, args, mut rv) {
    rv.set(args.data());
});

/// Collect all values from a JS iterable (`val[Symbol.iterator]()`), capped at
/// `max_items` items (throwing `RangeError` if exceeded). Returns `None` if an
/// exception was thrown during iteration.
pub(crate) fn collect_iterable_capped<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    max_items: usize,
) -> Option<Vec<Local<'s, v8::Value>>> {
    let obj = val.to_object(scope)?;
    let sym = v8::Symbol::get_iterator(scope);
    let iter_fn_v = obj.get(scope, sym.into())?;
    let Some(iter_fn) = as_fn(iter_fn_v) else {
        throw_type_error(scope, "The provided value is not iterable");
        return None;
    };
    let iter_v = iter_fn.call(scope, val, &[])?;
    let Some(iter_obj) = as_obj(iter_v) else {
        throw_type_error(
            scope,
            "Result of the Symbol.iterator method is not an object",
        );
        return None;
    };
    let next_v = get_prop(scope, iter_obj, "next")?;
    let Some(next_fn) = as_fn(next_v) else {
        throw_type_error(scope, "The iterator's 'next' property is not callable.");
        return None;
    };
    let mut items = Vec::new();
    loop {
        if (items.len() & 0x3ff) == 0 && scope.is_execution_terminating() {
            return None;
        }
        if items.len() >= max_items {
            crate::webidl::core::convert::throw_range_error(
                scope,
                "Sequence length exceeds maximum supported limit.",
            );
            return None;
        }
        let step_v = next_fn.call(scope, iter_obj.into(), &[])?;
        let Some(step) = as_obj(step_v) else {
            throw_type_error(scope, "Iterator result is not an object");
            return None;
        };
        let done = get_prop(scope, step, "done")?.boolean_value(scope);
        if done {
            break;
        }
        let item = get_prop(scope, step, "value")?;
        items.push(item);
    }
    Some(items)
}

/// Collect all values from a JS iterable (`val[Symbol.iterator]()`).
/// Returns `None` if an exception was thrown during iteration.
pub(crate) fn collect_iterable<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Vec<Local<'s, v8::Value>>> {
    collect_iterable_capped(scope, val, 65_536)
}

pub(crate) fn has_symbol_iterator(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> bool {
    if val.is_null_or_undefined() {
        return false;
    }
    let Some(obj) = val.to_object(scope) else {
        return false;
    };
    let sym = v8::Symbol::get_iterator(scope);
    obj.get(scope, sym.into()).is_some_and(|v| v.is_function())
}

fn uint8_array_from_slice<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: &[u8],
) -> Local<'s, v8::Uint8Array> {
    crate::webidl::core::v8_util::uint8_array_from_slice(scope, data)
}

pub(crate) fn copy_uint8_view_bytes(view: Local<'_, v8::ArrayBufferView>) -> Vec<u8> {
    crate::webidl::core::v8_util::bytes_from_buffer_source(view.into()).unwrap_or_default()
}

pub(crate) fn copy_array_buffer_bytes(ab: Local<'_, v8::ArrayBuffer>) -> Vec<u8> {
    crate::webidl::core::v8_util::bytes_from_buffer_source(ab.into()).unwrap_or_default()
}

fn read_blob_bytes(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> Vec<u8> {
    blob_bytes_copy(scope, obj)
}

// ============================================================================
// 1. blob_file.js
// ============================================================================

enum BlobPart {
    Bytes(Vec<u8>),
    Str(String),
}

fn convert_blob_part(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    p: Local<'_, v8::Value>,
) -> Option<BlobPart> {
    if p.is_object() && is_instance_of_global(scope, global, p, "Blob") {
        let obj = Local::<v8::Object>::try_from(p).unwrap();
        return Some(BlobPart::Bytes(read_blob_bytes(scope, obj)));
    }
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(p) {
        return Some(BlobPart::Bytes(copy_array_buffer_bytes(ab)));
    }
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(p) {
        return Some(BlobPart::Bytes(copy_uint8_view_bytes(view)));
    }
    let s = p.to_string(scope)?;
    Some(BlobPart::Str(s.to_rust_string_lossy(scope)))
}

fn normalize_native_endings(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

fn init_blob_instance(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    parts_val: Local<'_, v8::Value>,
    opts_val: Local<'_, v8::Value>,
    parts_required: bool,
) -> bool {
    let opts_obj = if opts_val.is_null_or_undefined() {
        v8::Object::new(scope)
    } else if let Some(o) = as_obj(opts_val) {
        o
    } else {
        throw_type_error(
            scope,
            "Failed to construct 'Blob': parameter 2 ('options') is not an object.",
        );
        return false;
    };

    // Spec left-to-right conversion: parts first (ToString side effects),
    // then opts.endings (read once), then opts.type (read once).
    let mut conv: Vec<BlobPart> = Vec::new();
    if !parts_val.is_undefined() || parts_required {
        if !parts_val.is_object() {
            throw_type_error(
                scope,
                "Failed to construct 'Blob': The provided value cannot be converted to a sequence.",
            );
            return false;
        }
        let parts_obj = Local::<v8::Object>::try_from(parts_val).unwrap();
        let iter_sym = v8::Symbol::get_iterator(scope);
        let Some(iter_fn_v) = parts_obj.get(scope, iter_sym.into()) else {
            return false;
        };
        let Some(iter_fn) = as_fn(iter_fn_v) else {
            throw_type_error(
                scope,
                "Failed to construct 'Blob': The provided value cannot be converted to a sequence.",
            );
            return false;
        };
        let Some(iter_v) = iter_fn.call(scope, parts_val, &[]) else {
            return false;
        };
        let Some(iter_obj) = as_obj(iter_v) else {
            throw_type_error(
                scope,
                "Failed to construct 'Blob': Iterator result is not an object.",
            );
            return false;
        };
        let Some(next_v) = get_prop(scope, iter_obj, "next") else {
            return false;
        };
        let Some(next_fn) = as_fn(next_v) else {
            throw_type_error(
                scope,
                "Failed to construct 'Blob': Iterator 'next' is not callable.",
            );
            return false;
        };
        const MAX_BLOB_PARTS: usize = 65_536;
        const MAX_BLOB_BYTES: usize = 256 * 1024 * 1024;
        let mut approx_bytes = 0usize;
        loop {
            if (conv.len() & 0x3ff) == 0 && scope.is_execution_terminating() {
                return false;
            }
            if conv.len() >= MAX_BLOB_PARTS {
                crate::webidl::core::convert::throw_range_error(
                    scope,
                    "Failed to construct 'Blob': Sequence length exceeds maximum supported limit.",
                );
                return false;
            }
            let Some(step_v) = next_fn.call(scope, iter_obj.into(), &[]) else {
                return false;
            };
            let Some(step_obj) = as_obj(step_v) else {
                throw_type_error(
                    scope,
                    "Failed to construct 'Blob': Iterator result is not an object.",
                );
                return false;
            };
            let Some(done_v) = get_prop(scope, step_obj, "done") else {
                return false;
            };
            if done_v.boolean_value(scope) {
                break;
            }
            let Some(val) = get_prop(scope, step_obj, "value") else {
                return false;
            };
            let Some(cp) = convert_blob_part(scope, global, val) else {
                return false;
            };
            let part_len = match &cp {
                BlobPart::Bytes(b) => b.len(),
                BlobPart::Str(s) => s.len(),
            };
            approx_bytes = approx_bytes.saturating_add(part_len);
            if approx_bytes > MAX_BLOB_BYTES {
                crate::webidl::core::convert::throw_range_error(
                    scope,
                    "Failed to construct 'Blob': Blob size exceeds maximum supported limit.",
                );
                return false;
            }
            conv.push(cp);
        }
    }

    let Some(endings_raw) = get_prop(scope, opts_obj, "endings") else {
        return false;
    };
    let endings = if endings_raw.is_undefined() {
        "transparent".to_string()
    } else {
        let Some(s) = endings_raw.to_string(scope) else {
            return false;
        };
        s.to_rust_string_lossy(scope)
    };
    if endings != "transparent" && endings != "native" {
        let msg = format!(
            "Failed to construct 'Blob': The provided value '{endings}' is not a valid enum value of type EndingType."
        );
        throw_type_error(scope, &msg);
        return false;
    }
    let native = endings == "native";

    let mut combined: Vec<u8> = Vec::new();
    for part in conv {
        match part {
            BlobPart::Bytes(b) => combined.extend_from_slice(&b),
            BlobPart::Str(s) => {
                if native {
                    combined.extend_from_slice(normalize_native_endings(&s).as_bytes());
                } else {
                    combined.extend_from_slice(s.as_bytes());
                }
            }
        }
    }
    let Some(type_raw) = get_prop(scope, opts_obj, "type") else {
        return false;
    };
    let t_str = if type_raw.is_undefined() {
        String::new()
    } else {
        let Some(s) = type_raw.to_string(scope) else {
            return false;
        };
        s.to_rust_string_lossy(scope)
    };
    let clean_type = if t_str.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        t_str.to_ascii_lowercase()
    } else {
        String::new()
    };
    if let Some(realm) = ensure_realm_from_scope(scope) {
        let h = realm.blobs.borrow_mut().alloc(
            scope,
            this,
            BlobState {
                bytes: combined,
                mime: clean_type,
                file_name: None,
                last_modified: 0.0,
            },
        );
        let pk = blob_handle_priv(scope);
        set_arena_handle(scope, this, pk, h);
    }
    true
}

webidl_cb!(fn cb_blob_size_get(scope, args, mut rv) {
    let Some(h) = blob_handle(scope, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let sz = with_blob(scope, h, |st| st.bytes.len() as f64).unwrap_or(0.0);
    rv.set_double(sz);
});

webidl_cb!(fn cb_blob_type_get(scope, args, mut rv) {
    let Some(h) = blob_handle(scope, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let mime = with_blob(scope, h, |st| st.mime.clone()).unwrap_or_default();
    rv.set(v8_str(scope, &mime).into());
});

webidl_cb!(fn cb_blob_bytes_get(scope, args, mut rv) {
    let Some(h) = blob_handle(scope, args.this()) else {
        rv.set_undefined();
        return;
    };
    let bytes = with_blob(scope, h, |st| st.bytes.clone()).unwrap_or_default();
    rv.set(uint8_array_from_slice(scope, &bytes).into());
});

webidl_cb!(fn cb_blob_bytes_set(scope, args) {
    let this = args.this();
    let val = args.get(0);
    if let Some(h) = blob_handle(scope, this) {
        let new_bytes = if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(val) {
            copy_uint8_view_bytes(view)
        } else if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
            copy_array_buffer_bytes(ab)
        } else {
            Vec::new()
        };
        let _ = with_blob_mut(scope, h, |st| st.bytes = new_bytes);
        return;
    }
    let k = istr(scope, b"_bytes");
    let _ = this.define_own_property(scope, k.into(), val, v8::PropertyAttribute::DONT_ENUM);
});

webidl_cb!(fn cb_file_name_get(scope, args, mut rv) {
    let Some(h) = blob_handle(scope, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let Some(name) = with_blob(scope, h, |st| st.file_name.clone()).flatten() else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    rv.set(v8_str(scope, &name).into());
});

webidl_cb!(fn cb_file_last_modified_get(scope, args, mut rv) {
    let Some(h) = blob_handle(scope, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let Some(lm) = with_blob(scope, h, |st| st.file_name.is_some().then_some(st.last_modified))
        .flatten()
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    rv.set_double(lm);
});

webidl_cb!(fn cb_bytes_to_binary_string(scope, args, mut rv) {
    let val = args.get(0);
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(val) {
        let bytes = copy_uint8_view_bytes(view);
        let s = v8::String::new_from_one_byte(scope, &bytes, v8::NewStringType::Normal)
            .unwrap_or_else(|| v8_str(scope, ""));
        rv.set(s.into());
        return;
    }
    if let Some(obj) = as_obj(val) {
        let len = get_prop(scope, obj, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(64 * 1024 * 1024);
        let mut units: Vec<u16> = Vec::with_capacity((len as usize).min(65_536));
        for i in 0..len {
            if (i & 1023) == 1023 && scope.is_execution_terminating() {
                break;
            }
            let b = idx_u32(scope, obj, i).unwrap_or(0) as u16;
            units.push(b);
        }
        let s = v8::String::new_from_two_byte(scope, &units, v8::NewStringType::Normal)
            .unwrap_or_else(|| v8_str(scope, ""));
        rv.set(s.into());
        return;
    }
    rv.set(v8_str(scope, "").into());
});

webidl_cb!(fn cb_blob_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor Blob cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if init_blob_instance(scope, global, this, args.get(0), args.get(1), false) {
        rv.set(this.into());
    }
});

webidl_cb!(fn cb_blob_slice(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    if !is_blob_this(scope, global, this) {
        throw_type_error(scope, "Illegal invocation");
        return None;
    }

    let len = get_prop(scope, this, "size")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let start_v = args.get(0);
    let s = if start_v.is_undefined() {
        0.0
    } else {
        let mut sn = start_v.number_value(scope)?;
        if sn.is_nan() {
            sn = 0.0;
        } else if sn.is_finite() {
            sn = sn.round_ties_even();
        }
        if sn < 0.0 {
            (len + sn).max(0.0)
        } else {
            sn.min(len)
        }
    };
    let end_v = args.get(1);
    let mut e = if end_v.is_undefined() {
        len
    } else {
        let mut en = end_v.number_value(scope)?;
        if en.is_nan() {
            en = 0.0;
        } else if en.is_finite() {
            en = en.round_ties_even();
        }
        if en < 0.0 {
            (len + en).max(0.0)
        } else {
            en.min(len)
        }
    };
    if e < s {
        e = s;
    }
    let ct = args.get(2);
    let clean_ct = if ct.is_undefined() {
        String::new()
    } else {
        let cs = ct.to_string(scope)?;
        let raw_ct = cs.to_rust_string_lossy(scope);
        if raw_ct.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
            raw_ct.to_ascii_lowercase()
        } else {
            String::new()
        }
    };
    let bytes = read_blob_bytes(scope, this);
    let si = (s.max(0.0) as usize).min(bytes.len());
    let ei = (e.max(0.0) as usize).min(bytes.len());
    let sliced = if si <= ei { &bytes[si..ei] } else { &[] };

    let blob_ctor_v = priv_get(scope, global, b"diting#s:blob_ctor")
        .or_else(|| get_prop(scope, global, "Blob"));
    let blob_ctor_v = blob_ctor_v?;
    let blob_ctor = as_fn(blob_ctor_v)?;
    let empty_arr = v8::Array::new(scope, 0);
    let opts = v8::Object::new(scope);
    set_prop_str(scope, opts, "type", &clean_ct);
    let out_obj = blob_ctor.new_instance(scope, &[empty_arr.into(), opts.into()])?;
    if let Some(oh) = blob_handle(scope, out_obj) {
        let sliced_vec = sliced.to_vec();
        let _ = with_blob_mut(scope, oh, |st| st.bytes = sliced_vec);
    }
    rv.set(out_obj.into());
});

webidl_cb!(fn cb_blob_text(scope, global, args, mut rv) {
    let this = args.this();
    if !is_blob_this(scope, global, this) {
        rv.set(promise_reject_illegal(scope));
        return;
    }
    let bytes = read_blob_bytes(scope, this);
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    let decoded = String::from_utf8_lossy(slice);
    let s = v8_str(scope, &decoded);
    rv.set(promise_resolve(scope, s.into()));
});

webidl_cb!(fn cb_blob_array_buffer(scope, global, args, mut rv) {
    let this = args.this();
    if !is_blob_this(scope, global, this) {
        rv.set(promise_reject_illegal(scope));
        return;
    }
    let bytes = read_blob_bytes(scope, this);
    let ab = v8::ArrayBuffer::new(scope, bytes.len());
    if !bytes.is_empty() {
        let bs = ab.get_backing_store();
        for (i, &b) in bytes.iter().enumerate() {
            bs[i].set(b);
        }
    }
    rv.set(promise_resolve(scope, ab.into()));
});

webidl_cb!(fn cb_blob_bytes(scope, global, args, mut rv) {
    let this = args.this();
    if !is_blob_this(scope, global, this) {
        rv.set(promise_reject_illegal(scope));
        return;
    }
    let bytes = read_blob_bytes(scope, this);
    let u8_copy = uint8_array_from_slice(scope, &bytes);
    rv.set(promise_resolve(scope, u8_copy.into()));
});

webidl_cb!(fn cb_file_ctor(scope, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor File cannot be invoked without 'new'",
        );
        return None;
    }
    if args.length() < 2 {
        let msg = format!(
            "Failed to construct 'File': 2 arguments required, but only {} present.",
            args.length()
        );
        throw_type_error(scope, &msg);
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let opts_v = args.get(2);
    let opts_obj = if opts_v.is_null_or_undefined() {
        v8::Object::new(scope)
    } else if let Some(o) = as_obj(opts_v) {
        o
    } else {
        throw_type_error(
            scope,
            "Failed to construct 'File': parameter 3 ('options') is not an object.",
        );
        return None;
    };
    if !init_blob_instance(scope, global, this, args.get(0), opts_obj.into(), true) {
        return None;
    }
    let name_s = args.get(1).to_string(scope)?;
    let name_rs = name_s.to_rust_string_lossy(scope);
    let lm_raw = get_prop(scope, opts_obj, "lastModified")?;
    let lm_f64 = if !lm_raw.is_undefined() {
        let n = lm_raw.number_value(scope)?;
        if n.is_nan() { 0.0 } else { n.trunc() }
    } else {
        get_prop(scope, global, "Date")
            .and_then(as_obj)
            .and_then(|d| call_method(scope, d, "now", &[]))
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0)
    };
    if let Some(h) = blob_handle(scope, this) {
        let _ = with_blob_mut(scope, h, |st| {
            st.file_name = Some(name_rs);
            st.last_modified = lm_f64;
        });
    }
    rv.set(this.into());
});

pub fn install_blob_file(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f_bin) = make_native_fn(
        scope,
        cb_bytes_to_binary_string,
        "_bytesToBinaryString",
        1,
        None,
    ) {
        install_hidden_val(scope, global, "_bytesToBinaryString", f_bin.into());
    }

    if !get_prop(scope, global, "Blob").is_some_and(|v| v.boolean_value(scope)) {
        if let Some(blob_ctor) = make_ctor(scope, cb_blob_ctor, "Blob", 2, None) {
            priv_set(scope, global, b"diting#s:blob_ctor", blob_ctor.into());
            let blob_slot_v: Local<v8::Value> = v8::undefined(scope).into();
            let blob_proto = get_prop(scope, blob_ctor.into(), "prototype")
                .and_then(as_obj)
                .unwrap();
            let pk = istr(scope, b"prototype");
            let _ = blob_ctor.define_own_property(
                scope,
                pk.into(),
                blob_proto.into(),
                v8::PropertyAttribute::READ_ONLY
                    | v8::PropertyAttribute::DONT_ENUM
                    | v8::PropertyAttribute::DONT_DELETE,
            );
            define_to_string_tag_getter(scope, global, blob_proto, "Blob");
            def_named_accessor(scope, blob_proto, "size", Some(cb_blob_size_get), None);
            def_named_accessor(scope, blob_proto, "type", Some(cb_blob_type_get), None);
            if let (Some(g), Some(s)) = (
                make_native_fn(scope, cb_blob_bytes_get, "get _bytes", 0, None),
                make_native_fn(scope, cb_blob_bytes_set, "set _bytes", 1, None),
            ) {
                let mut desc = v8::PropertyDescriptor::new_from_get_set(g.into(), s.into());
                desc.set_enumerable(false);
                desc.set_configurable(true);
                let k: Local<Name> = istr(scope, b"_bytes").into();
                let _ = blob_proto.define_property(scope, k, &desc);
            }
            define_method_on(
                scope,
                blob_proto,
                "slice",
                cb_blob_slice,
                3,
                Some(blob_slot_v),
            );
            define_method_on(scope, blob_proto, "text", cb_blob_text, 0, None);
            define_method_on(
                scope,
                blob_proto,
                "arrayBuffer",
                cb_blob_array_buffer,
                0,
                None,
            );
            define_method_on(scope, blob_proto, "bytes", cb_blob_bytes, 0, None);
            set_prop(scope, global, "Blob", blob_ctor.into());
        }
    }

    if !get_prop(scope, global, "File").is_some_and(|v| v.boolean_value(scope)) {
        if let Some(file_ctor) = make_ctor(scope, cb_file_ctor, "File", 3, None) {
            let file_proto = get_prop(scope, file_ctor.into(), "prototype")
                .and_then(as_obj)
                .unwrap();
            let pk = istr(scope, b"prototype");
            let _ = file_ctor.define_own_property(
                scope,
                pk.into(),
                file_proto.into(),
                v8::PropertyAttribute::READ_ONLY
                    | v8::PropertyAttribute::DONT_ENUM
                    | v8::PropertyAttribute::DONT_DELETE,
            );
            if let Some(blob_ctor_v) = get_prop(scope, global, "Blob") {
                if let Some(blob_ctor_obj) = as_obj(blob_ctor_v) {
                    let _ = file_ctor.set_prototype(scope, blob_ctor_v);
                    if let Some(blob_proto) = get_prop(scope, blob_ctor_obj, "prototype") {
                        let _ = file_proto.set_prototype(scope, blob_proto);
                    }
                }
            }
            define_to_string_tag_getter(scope, global, file_proto, "File");
            def_named_accessor(scope, file_proto, "name", Some(cb_file_name_get), None);
            def_named_accessor(
                scope,
                file_proto,
                "lastModified",
                Some(cb_file_last_modified_get),
                None,
            );
            set_prop(scope, global, "File", file_ctor.into());
        }
    }
}
