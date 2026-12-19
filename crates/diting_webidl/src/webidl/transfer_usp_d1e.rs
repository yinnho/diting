//! Phase D1e: DataTransfer and URLSearchParams.
//!
//! Replaces:
//! - `data_transfer.js`
//! - `url_search_params.js`

use v8::{self, Local};

use super::blob_form_d1e::{
    call_global, call_method, def_named_accessor, define_to_string_tag_getter, get_prop, set_prop,
    v8_str,
};
use super::convert::{throw_type_error, usv_string};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::make_native_fn;
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::define_method_on;
use super::v8_util::{as_arr, as_fn, as_obj, istr, prop_bool, prop_obj, prop_to_str, webidl_cb};
use crate::arena::{get_arena_handle, set_arena_handle, ArenaHandle};
use crate::realm_state::{ensure_realm_from_scope, realm_from_scope};
use std::collections::HashMap;

crate::webidl::v8_util::ext_refs!(=>
    cb_dt_ctor, cb_dt_drop_effect_get, cb_dt_drop_effect_set, cb_dt_effect_allowed_get,
    cb_dt_effect_allowed_set, cb_dt_types_get, cb_dt_files_get, cb_dt_items_get,
    cb_dt_set_drag_image, cb_hexv, cb_usp_ctor, cb_usp_decode, cb_usp_parse_string,
    cb_usp_set_from_string, cb_usp_notify, cb_usp_append, cb_usp_get, cb_usp_get_all,
    cb_usp_set, cb_usp_delete, cb_usp_has, cb_usp_sort, cb_usp_size_get, cb_usp_to_string,
    cb_usp_for_each, cb_usp_entries, cb_usp_keys, cb_usp_values, cb_usp_iter_next,
);

// ============================================================================
// 3. data_transfer.js
// ============================================================================

webidl_cb!(fn cb_dt_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor DataTransfer cannot be invoked without 'new'",
        );
        return;
    }
    let this = args.this();
    let arr = v8::Array::new(scope, 0);
    set_prop(scope, this, "_dtItems", arr.into());
    let none_s = v8_str(scope, "none");
    set_prop(scope, this, "_dropEffect", none_s.into());
    set_prop(scope, this, "_effectAllowed", none_s.into());
    rv.set(this.into());
});

webidl_cb!(fn cb_dt_drop_effect_get(scope, args, mut rv) {
    if let Some(v) = get_prop(scope, args.this(), "_dropEffect") {
        rv.set(v);
    }
});

webidl_cb!(fn cb_dt_drop_effect_set(scope, args) {
    if let Some(s) = args.get(0).to_string(scope) {
        let rs = s.to_rust_string_lossy(scope);
        if matches!(rs.as_str(), "none" | "copy" | "link" | "move") {
            set_prop(scope, args.this(), "_dropEffect", s.into());
        }
    }
});

webidl_cb!(fn cb_dt_effect_allowed_get(scope, args, mut rv) {
    if let Some(v) = get_prop(scope, args.this(), "_effectAllowed") {
        rv.set(v);
    }
});

webidl_cb!(fn cb_dt_effect_allowed_set(scope, args) {
    if let Some(s) = args.get(0).to_string(scope) {
        let rs = s.to_rust_string_lossy(scope);
        if matches!(
            rs.as_str(),
            "none"
                | "copy"
                | "copyLink"
                | "copyMove"
                | "link"
                | "linkMove"
                | "move"
                | "all"
                | "uninitialized"
        ) {
            set_prop(scope, args.this(), "_effectAllowed", s.into());
        }
    }
});

webidl_cb!(fn cb_dt_types_get(scope, args, mut rv) {
    if super::datatransfer_fs::dt_mode(scope, args.this()) == "disabled" {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    }
    let Some(items_v) = get_prop(scope, args.this(), "_dtItems") else {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    };
    let Some(items) = as_arr(items_v) else {
        rv.set(v8::Array::new(scope, 0).into());
        return;
    };
    let mut types: Vec<String> = Vec::new();
    let mut has_file = false;
    for i in 0..items.length() {
        if let Some(it_v) = items.get_index(scope, i) {
            if let Some(it) = as_obj(it_v) {
                let kind = prop_to_str(scope, it, "kind").unwrap_or_default();
                if kind == "string" {
                    let ty = prop_to_str(scope, it, "type").unwrap_or_default();
                    if !types.contains(&ty) {
                        types.push(ty);
                    }
                } else if kind == "file" {
                    has_file = true;
                }
            }
        }
    }
    if has_file && !types.iter().any(|s| s == "Files") {
        types.push("Files".to_string());
    }
    let vals: Vec<Local<'_, v8::Value>> = types.iter().map(|s| v8_str(scope, s).into()).collect();
    rv.set(v8::Array::new_with_elements(scope, &vals).into());
});

webidl_cb!(fn cb_dt_files_get(scope, global, args, mut rv) {
    let mut files: Vec<Local<'_, v8::Value>> = Vec::new();
    let mode = super::datatransfer_fs::dt_mode(scope, args.this());
    if mode != "disabled" && mode != "protected" {
        if let Some(items_v) = get_prop(scope, args.this(), "_dtItems") {
            if let Some(items) = as_arr(items_v) {
                for i in 0..items.length() {
                    if let Some(it_v) = items.get_index(scope, i) {
                        if let Some(it) = as_obj(it_v) {
                            let is_file = get_prop(scope, it, "kind")
                                .and_then(|v| v.to_string(scope))
                                .is_some_and(|s| s.to_rust_string_lossy(scope) == "file");
                            let is_dir = prop_bool(scope, it, "isDirectory");
                            if is_file && !is_dir {
                                if let Some(f) = get_prop(scope, it, "file") {
                                    if !f.is_null_or_undefined() {
                                        files.push(f);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let arr = v8::Array::new_with_elements(scope, &files);
    if let Some(fl) = call_global(scope, global, "_makeFileList", &[arr.into()]) {
        rv.set(fl);
    }
});

webidl_cb!(fn cb_dt_items_get(scope, args, mut rv) {
    let dt = args.this();
    if let Some(existing) = get_prop(scope, dt, "_dtItemsView") {
        if existing.boolean_value(scope) {
            rv.set(existing);
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(proxy) = super::datatransfer_fs::make_dt_items_view(scope, global, dt) {
        set_prop(scope, dt, "_dtItemsView", proxy.into());
        rv.set(proxy.into());
    }
});

webidl_cb!(fn cb_dt_set_drag_image(scope, args) {
    let _ = super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        3,
        "DataTransfer",
        "setDragImage",
    );
});

pub fn install_data_transfer(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if prop_bool(scope, global, "DataTransfer") {
        return;
    }
    let Some(ctor) = make_ctor(scope, cb_dt_ctor, "DataTransfer", 0, None) else {
        return;
    };
    let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
    def_named_accessor(
        scope,
        proto,
        "dropEffect",
        Some(cb_dt_drop_effect_get),
        Some(cb_dt_drop_effect_set),
    );
    def_named_accessor(
        scope,
        proto,
        "effectAllowed",
        Some(cb_dt_effect_allowed_get),
        Some(cb_dt_effect_allowed_set),
    );
    def_named_accessor(scope, proto, "types", Some(cb_dt_types_get), None);
    def_named_accessor(scope, proto, "files", Some(cb_dt_files_get), None);
    def_named_accessor(scope, proto, "items", Some(cb_dt_items_get), None);
    define_method_on(scope, proto, "setDragImage", cb_dt_set_drag_image, 0, None);
    define_to_string_tag_getter(scope, global, proto, "DataTransfer");
    set_prop(scope, global, "DataTransfer", ctor.into());
}

// ============================================================================
// 4. url_search_params.js
// ============================================================================

#[inline]
fn hexv_byte(c: u32) -> i32 {
    if (48..=57).contains(&c) {
        (c - 48) as i32
    } else if (65..=70).contains(&c) {
        (c - 55) as i32
    } else if (97..=102).contains(&c) {
        (c - 87) as i32
    } else {
        -1
    }
}

fn form_encode_str(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'*' | b'-' | b'.' | b'_') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn form_decode_str(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'+' {
            out.push(b' ');
            i += 1;
        } else if c == b'%' && i + 2 < bytes.len() {
            let a = hexv_byte(bytes[i + 1] as u32);
            let b = hexv_byte(bytes[i + 2] as u32);
            if a >= 0 && b >= 0 {
                out.push(((a << 4) | b) as u8);
                i += 3;
            } else {
                out.push(c);
                i += 1;
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

webidl_cb!(fn cb_hexv(scope, args, mut rv) {
    let n = args.get(0).number_value(scope).unwrap_or(-1.0);
    let res = if n.is_finite() && (0.0..=255.0).contains(&n) && n.fract() == 0.0 {
        hexv_byte(n as u32)
    } else {
        -1
    };
    rv.set_int32(res);
});

/// Native Rust backing state for `URLSearchParams` (stored in
/// `WebidlRealmState::url_search_params`; zero V8 nested `[k,v]` arrays).
#[derive(Clone, Debug, Default)]
pub(crate) struct UrlSearchParamsState {
    pub(crate) pairs: Vec<(String, String)>,
}

/// Native Rust backing state for a live `URLSearchParams` iterator.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UspIterState {
    pub(crate) usp: ArenaHandle,
    pub(crate) index: usize,
    pub(crate) kind: u8, // 0=entries, 1=keys, 2=values
    pub(crate) done: bool,
}

#[inline]
fn usp_handle_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:usp_h");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn usp_url_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:usp_url");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn usp_iter_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:usp_iter_h");
    v8::Private::for_api(scope, Some(k))
}

#[inline]
fn usp_handle(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> Option<ArenaHandle> {
    let pk = usp_handle_priv(scope);
    get_arena_handle(scope, this, pk)
}

#[inline]
fn usp_handle_checked(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> Option<ArenaHandle> {
    if let Some(h) = usp_handle(scope, this) {
        return Some(h);
    }
    throw_type_error(scope, "Illegal invocation");
    None
}

fn with_usp<R>(
    scope: &v8::PinScope<'_, '_>,
    h: ArenaHandle,
    f: impl FnOnce(&UrlSearchParamsState) -> R,
) -> Option<R> {
    let realm = realm_from_scope(scope)?;
    let arena = realm.url_search_params.borrow();
    arena.get(h).map(f)
}

fn with_usp_mut<R>(
    scope: &v8::PinScope<'_, '_>,
    h: ArenaHandle,
    f: impl FnOnce(&mut UrlSearchParamsState) -> R,
) -> Option<R> {
    let realm = realm_from_scope(scope)?;
    let mut arena = realm.url_search_params.borrow_mut();
    arena.get_mut(h).map(f)
}

pub(super) fn usp_bind_url(
    scope: &mut v8::PinScope<'_, '_>,
    sp: Local<'_, v8::Object>,
    url: Local<'_, v8::Object>,
) {
    let pk = usp_url_priv(scope);
    let _ = sp.set_private(scope, pk, url.into());
}

pub(super) fn usp_set_from_string_native(
    scope: &mut v8::PinScope<'_, '_>,
    sp: Local<'_, v8::Object>,
    raw: &str,
) {
    let Some(h) = usp_handle(scope, sp) else {
        return;
    };
    let mut pairs = Vec::new();
    usp_parse_into_vec(&mut pairs, raw);
    let _ = with_usp_mut(scope, h, |st| st.pairs = pairs);
}

fn usp_parse_into_vec(pairs: &mut Vec<(String, String)>, raw: &str) {
    let s = raw.strip_prefix('?').unwrap_or(raw);
    if s.is_empty() {
        return;
    }
    for pair in s.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.find('=') {
            None => (pair, ""),
            Some(i) => (&pair[..i], &pair[i + 1..]),
        };
        pairs.push((form_decode_str(k), form_decode_str(v)));
    }
}

fn usp_init_from_iterable(
    scope: &mut v8::PinScope<'_, '_>,
    pairs: &mut Vec<(String, String)>,
    init: Local<'_, v8::Value>,
    iter_fn_v: Local<'_, v8::Value>,
) -> bool {
    let Some(iter_fn) = as_fn(iter_fn_v) else {
        throw_type_error(
            scope,
            "Failed to construct 'URLSearchParams': The object must have a callable @@iterator property.",
        );
        return false;
    };
    let Some(iter_v) = iter_fn.call(scope, init, &[]) else {
        return false;
    };
    let Some(iter_obj) = as_obj(iter_v) else {
        throw_type_error(
            scope,
            "Result of the Symbol.iterator method is not an object",
        );
        return false;
    };
    let Some(next_v) = get_prop(scope, iter_obj, "next") else {
        return false;
    };
    let Some(next_fn) = as_fn(next_v) else {
        throw_type_error(scope, "The iterator's 'next' property is not callable.");
        return false;
    };
    const MAX_USP_PAIRS: usize = 65_536;
    let pre = "Failed to construct 'URLSearchParams'";
    let mut count = 0usize;
    loop {
        if (count & 0x3ff) == 0 && scope.is_execution_terminating() {
            return false;
        }
        if count >= MAX_USP_PAIRS {
            super::convert::throw_range_error(
                scope,
                "Failed to construct 'URLSearchParams': Sequence length exceeds maximum supported limit.",
            );
            return false;
        }
        count += 1;
        let Some(step_v) = next_fn.call(scope, iter_obj.into(), &[]) else {
            return false;
        };
        let Some(step) = as_obj(step_v) else {
            throw_type_error(scope, "Iterator result is not an object");
            return false;
        };
        let Some(done_v) = get_prop(scope, step, "done") else {
            return false;
        };
        if done_v.boolean_value(scope) {
            return true;
        }
        let Some(entry) = get_prop(scope, step, "value") else {
            return false;
        };
        let Some(pair_items) = super::convert::sequence(scope, entry, pre) else {
            return false;
        };
        if pair_items.len() != 2 {
            throw_type_error(
                scope,
                "Failed to construct 'URLSearchParams': Each query pair must be an iterable [name, value] tuple",
            );
            return false;
        }
        let Some(k_s) = usv_string(scope, pair_items[0], pre) else {
            return false;
        };
        let Some(v_s) = usv_string(scope, pair_items[1], pre) else {
            return false;
        };
        pairs.push((k_s, v_s));
    }
}

fn usp_init_from_record(
    scope: &mut v8::PinScope<'_, '_>,
    pairs: &mut Vec<(String, String)>,
    init_obj: Local<'_, v8::Object>,
) -> bool {
    let Some(keys) = init_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    else {
        return false;
    };
    let pre = "Failed to construct 'URLSearchParams'";
    let mut index_by_key: HashMap<String, usize> = HashMap::new();
    for i in 0..keys.length() {
        if let Some(k) = keys.get_index(scope, i) {
            let Some(k_s) = usv_string(scope, k, pre) else {
                return false;
            };
            let Some(v) = init_obj.get(scope, k) else {
                return false;
            };
            let Some(v_s) = usv_string(scope, v, pre) else {
                return false;
            };
            if let Some(&idx) = index_by_key.get(&k_s) {
                pairs[idx].1 = v_s;
            } else {
                index_by_key.insert(k_s.clone(), pairs.len());
                pairs.push((k_s, v_s));
            }
        }
    }
    true
}

fn usp_serialize_pairs(pairs: &[(String, String)]) -> String {
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(&form_encode_str(k));
        out.push('=');
        out.push_str(&form_encode_str(v));
    }
    out
}

fn usp_notify(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>, h: ArenaHandle) {
    let upk = usp_url_priv(scope);
    let url_v = this
        .get_private(scope, upk)
        .filter(|v| v.is_object())
        .or_else(|| get_prop(scope, this, "_url").filter(|v| v.is_object()));
    if let Some(u) = url_v.and_then(as_obj) {
        let s = with_usp(scope, h, |st| usp_serialize_pairs(&st.pairs)).unwrap_or_default();
        let sv = v8_str(scope, &s);
        let _ = call_method(scope, u, "_updateSearch", &[sv.into()]);
    }
}

webidl_cb!(fn cb_usp_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor URLSearchParams cannot be invoked without 'new'",
        );
        return;
    }
    let this = args.this();
    let mut pairs: Vec<(String, String)> = Vec::new();
    let init = args.get(0);
    if !init.is_undefined() {
        if let Some(init_obj) = as_obj(init) {
            let sym = v8::Symbol::get_iterator(scope);
            let Some(iter_prop) = init_obj.get(scope, sym.into()) else {
                return;
            };
            if !iter_prop.is_null_or_undefined() {
                if !usp_init_from_iterable(scope, &mut pairs, init, iter_prop) {
                    return;
                }
            } else if !usp_init_from_record(scope, &mut pairs, init_obj) {
                return;
            }
        } else {
            let Some(s) = usv_string(scope, init, "Failed to construct 'URLSearchParams'") else {
                return;
            };
            usp_parse_into_vec(&mut pairs, &s);
        }
    }
    if let Some(realm) = ensure_realm_from_scope(scope) {
        let h = realm
            .url_search_params
            .borrow_mut()
            .alloc(scope, this, UrlSearchParamsState { pairs });
        let pk = usp_handle_priv(scope);
        set_arena_handle(scope, this, pk, h);
    }
    rv.set(this.into());
});

webidl_cb!(fn cb_usp_decode(scope, args, mut rv) {
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let dec = form_decode_str(&s.to_rust_string_lossy(scope));
    rv.set(v8_str(scope, &dec).into());
});

webidl_cb!(fn cb_usp_parse_string(scope, args) {
    let Some(h) = usp_handle(scope, args.this()) else {
        return;
    };
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let raw = s.to_rust_string_lossy(scope);
    let _ = with_usp_mut(scope, h, |st| usp_parse_into_vec(&mut st.pairs, &raw));
});

webidl_cb!(fn cb_usp_set_from_string(scope, args) {
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let raw = s.to_rust_string_lossy(scope);
    usp_set_from_string_native(scope, args.this(), &raw);
});

webidl_cb!(fn cb_usp_notify(scope, args) {
    let this = args.this();
    if let Some(h) = usp_handle(scope, this) {
        usp_notify(scope, this, h);
    }
});

webidl_cb!(fn cb_usp_append(scope, args) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "URLSearchParams",
        "append",
    ) {
        return;
    }
    let this = args.this();
    let Some(h) = usp_handle_checked(scope, this) else {
        return;
    };
    let pre = "Failed to execute 'append' on 'URLSearchParams'";
    let Some(ks) = usv_string(scope, args.get(0), pre) else {
        return;
    };
    let Some(vs) = usv_string(scope, args.get(1), pre) else {
        return;
    };
    let _ = with_usp_mut(scope, h, |st| st.pairs.push((ks, vs)));
    usp_notify(scope, this, h);
});

webidl_cb!(fn cb_usp_get(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "URLSearchParams", "get") {
        return;
    }
    let Some(h) = usp_handle_checked(scope, args.this()) else {
        return;
    };
    let Some(ks) = usv_string(
        scope,
        args.get(0),
        "Failed to execute 'get' on 'URLSearchParams'",
    ) else {
        return;
    };
    let found = with_usp(scope, h, |st| {
        st.pairs
            .iter()
            .find(|(k, _)| k == &ks)
            .map(|(_, v)| v.clone())
    })
    .flatten();
    match found {
        Some(v) => rv.set(v8_str(scope, &v).into()),
        None => rv.set_null(),
    }
});

webidl_cb!(fn cb_usp_get_all(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "URLSearchParams",
        "getAll",
    ) {
        return;
    }
    let Some(h) = usp_handle_checked(scope, args.this()) else {
        return;
    };
    let Some(ks) = usv_string(
        scope,
        args.get(0),
        "Failed to execute 'getAll' on 'URLSearchParams'",
    ) else {
        return;
    };
    let matches: Vec<String> = with_usp(scope, h, |st| {
        st.pairs
            .iter()
            .filter(|(k, _)| k == &ks)
            .map(|(_, v)| v.clone())
            .collect()
    })
    .unwrap_or_default();
    let out: Vec<Local<'_, v8::Value>> = matches.iter().map(|v| v8_str(scope, v).into()).collect();
    rv.set(v8::Array::new_with_elements(scope, &out).into());
});

webidl_cb!(fn cb_usp_set(scope, args) {
    if !super::finalize_ladders::check_min_args(scope, args.length(), 2, "URLSearchParams", "set") {
        return;
    }
    let this = args.this();
    let Some(h) = usp_handle_checked(scope, this) else {
        return;
    };
    let pre = "Failed to execute 'set' on 'URLSearchParams'";
    let Some(ks) = usv_string(scope, args.get(0), pre) else {
        return;
    };
    let Some(vs) = usv_string(scope, args.get(1), pre) else {
        return;
    };
    let _ = with_usp_mut(scope, h, |st| {
        let mut replaced = false;
        let mut write_idx = 0usize;
        for read_idx in 0..st.pairs.len() {
            if st.pairs[read_idx].0 == ks {
                if !replaced {
                    st.pairs[read_idx].1 = vs.clone();
                    if write_idx != read_idx {
                        st.pairs.swap(write_idx, read_idx);
                    }
                    write_idx += 1;
                    replaced = true;
                }
            } else {
                if write_idx != read_idx {
                    st.pairs.swap(write_idx, read_idx);
                }
                write_idx += 1;
            }
        }
        st.pairs.truncate(write_idx);
        if !replaced {
            st.pairs.push((ks, vs));
        }
    });
    usp_notify(scope, this, h);
});

webidl_cb!(fn cb_usp_delete(scope, args) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "URLSearchParams",
        "delete",
    ) {
        return;
    }
    let this = args.this();
    let Some(h) = usp_handle_checked(scope, this) else {
        return;
    };
    let pre = "Failed to execute 'delete' on 'URLSearchParams'";
    let Some(ks) = usv_string(scope, args.get(0), pre) else {
        return;
    };
    let v_arg = args.get(1);
    let v_opt = if !v_arg.is_undefined() {
        let Some(vs) = usv_string(scope, v_arg, pre) else {
            return;
        };
        Some(vs)
    } else {
        None
    };
    let _ = with_usp_mut(scope, h, |st| {
        if let Some(ref vs) = v_opt {
            st.pairs.retain(|(k, v)| !(k == &ks && v == vs));
        } else {
            st.pairs.retain(|(k, _)| k != &ks);
        }
    });
    usp_notify(scope, this, h);
});

webidl_cb!(fn cb_usp_has(scope, args, mut rv) {
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "URLSearchParams", "has") {
        return;
    }
    let Some(h) = usp_handle_checked(scope, args.this()) else {
        return;
    };
    let pre = "Failed to execute 'has' on 'URLSearchParams'";
    let Some(ks) = usv_string(scope, args.get(0), pre) else {
        return;
    };
    let v_arg = args.get(1);
    let v_opt = if !v_arg.is_undefined() {
        let Some(vs) = usv_string(scope, v_arg, pre) else {
            return;
        };
        Some(vs)
    } else {
        None
    };
    let found = with_usp(scope, h, |st| match v_opt.as_deref() {
        Some(vs) => st.pairs.iter().any(|(k, v)| k == &ks && v == vs),
        None => st.pairs.iter().any(|(k, _)| k == &ks),
    })
    .unwrap_or(false);
    rv.set_bool(found);
});

webidl_cb!(fn cb_usp_sort(scope, args) {
    let this = args.this();
    let Some(h) = usp_handle_checked(scope, this) else {
        return;
    };
    let _ = with_usp_mut(scope, h, |st| {
        st.pairs.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    });
    usp_notify(scope, this, h);
});

webidl_cb!(fn cb_usp_size_get(scope, args, mut rv) {
    let Some(h) = usp_handle_checked(scope, args.this()) else {
        return;
    };
    let n = with_usp(scope, h, |st| st.pairs.len() as u32).unwrap_or(0);
    rv.set_uint32(n);
});

webidl_cb!(fn cb_usp_to_string(scope, args, mut rv) {
    let Some(h) = usp_handle_checked(scope, args.this()) else {
        return;
    };
    let s = with_usp(scope, h, |st| usp_serialize_pairs(&st.pairs)).unwrap_or_default();
    rv.set(v8_str(scope, &s).into());
});

webidl_cb!(fn cb_usp_for_each(scope, args) {
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "URLSearchParams",
        "forEach",
    ) {
        return;
    }
    let this = args.this();
    let Some(h) = usp_handle_checked(scope, this) else {
        return;
    };
    let Some(cb) = as_fn(args.get(0)) else {
        throw_type_error(scope, "callback is not a function");
        return;
    };
    let this_arg = args.get(1);
    let mut i = 0usize;
    loop {
        let pair_opt = with_usp(scope, h, |st| st.pairs.get(i).cloned()).flatten();
        let Some((k_s, v_s)) = pair_opt else {
            break;
        };
        let k = v8_str(scope, &k_s);
        let v = v8_str(scope, &v_s);
        if cb
            .call(scope, this_arg, &[v.into(), k.into(), this.into()])
            .is_none()
        {
            return;
        }
        i += 1;
    }
});

webidl_cb!(fn cb_usp_iter_next(scope, args, mut rv) {
    let this = args.this();
    let ipk = usp_iter_priv(scope);
    let Some(ih) = get_arena_handle(scope, this, ipk) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let Some(realm) = realm_from_scope(scope) else {
        return;
    };
    let (done, val_opt): (bool, Option<(u8, String, String)>) = {
        let mut iters = realm.usp_iters.borrow_mut();
        let Some(ist) = iters.get_mut(ih) else {
            throw_type_error(scope, "Illegal invocation");
            return;
        };
        if ist.done {
            (true, None)
        } else {
            let usps = realm.url_search_params.borrow();
            match usps.get(ist.usp).and_then(|u| u.pairs.get(ist.index)) {
                Some((k, v)) => {
                    ist.index += 1;
                    (false, Some((ist.kind, k.clone(), v.clone())))
                }
                None => {
                    ist.done = true;
                    (true, None)
                }
            }
        }
    };
    let res = v8::Object::new(scope);
    if done {
        let u = v8::undefined(scope);
        let t = v8::Boolean::new(scope, true);
        set_prop(scope, res, "value", u.into());
        set_prop(scope, res, "done", t.into());
    } else if let Some((kind, k_s, v_s)) = val_opt {
        let out_val: Local<'_, v8::Value> = match kind {
            1 => v8_str(scope, &k_s).into(),
            2 => v8_str(scope, &v_s).into(),
            _ => {
                let kv: Local<'_, v8::Value> = v8_str(scope, &k_s).into();
                let vv: Local<'_, v8::Value> = v8_str(scope, &v_s).into();
                v8::Array::new_with_elements(scope, &[kv, vv]).into()
            }
        };
        let f = v8::Boolean::new(scope, false);
        set_prop(scope, res, "value", out_val);
        set_prop(scope, res, "done", f.into());
    }
    rv.set(res.into());
});

fn make_usp_iterator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    usp_obj: Local<'_, v8::Object>,
    usp_h: ArenaHandle,
    kind: u8,
) -> Local<'s, v8::Object> {
    let iter = v8::Object::new(scope);
    let arr = v8::Array::new(scope, 0);
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(ip) = arr
        .get(scope, sym.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, arr.into(), &[]))
        .and_then(as_obj)
        .and_then(|it| it.get_prototype(scope))
        .and_then(as_obj)
        .and_then(|ap| ap.get_prototype(scope))
    {
        let _ = iter.set_prototype(scope, ip);
    }
    if let Some(realm) = ensure_realm_from_scope(scope) {
        let ih = realm.usp_iters.borrow_mut().alloc(
            scope,
            iter,
            UspIterState {
                usp: usp_h,
                index: 0,
                kind,
                done: false,
            },
        );
        let ipk = usp_iter_priv(scope);
        set_arena_handle(scope, iter, ipk, ih);
    }
    // Keep the parent URLSearchParams alive as long as the iterator is live.
    let keep_k = istr(scope, b"diting:usp_iter_owner");
    let keep_pk = v8::Private::for_api(scope, Some(keep_k));
    let _ = iter.set_private(scope, keep_pk, usp_obj.into());
    if let Some(next_fn) = make_native_fn(scope, cb_usp_iter_next, "next", 0, None) {
        set_prop(scope, iter, "next", next_fn.into());
    }
    iter
}

webidl_cb!(fn cb_usp_entries(scope, args, mut rv) {
    let this = args.this();
    let Some(h) = usp_handle_checked(scope, this) else {
        return;
    };
    rv.set(make_usp_iterator(scope, this, h, 0).into());
});

webidl_cb!(fn cb_usp_keys(scope, args, mut rv) {
    let this = args.this();
    let Some(h) = usp_handle_checked(scope, this) else {
        return;
    };
    rv.set(make_usp_iterator(scope, this, h, 1).into());
});

webidl_cb!(fn cb_usp_values(scope, args, mut rv) {
    let this = args.this();
    let Some(h) = usp_handle_checked(scope, this) else {
        return;
    };
    rv.set(make_usp_iterator(scope, this, h, 2).into());
});

pub fn install_url_search_params(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f_hex) = make_native_fn(scope, cb_hexv, "_hexv", 1, None) {
        install_hidden_val(scope, global, "_hexv", f_hex.into());
    }

    if prop_bool(scope, global, "URLSearchParams") {
        return;
    }
    let Some(ctor) = make_ctor(scope, cb_usp_ctor, "URLSearchParams", 0, None) else {
        return;
    };
    let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
    define_method_on(scope, proto, "_decode", cb_usp_decode, 1, None);
    define_method_on(scope, proto, "_parseString", cb_usp_parse_string, 1, None);
    define_method_on(
        scope,
        proto,
        "_setFromString",
        cb_usp_set_from_string,
        1,
        None,
    );
    define_method_on(scope, proto, "_notify", cb_usp_notify, 0, None);
    define_method_on(scope, proto, "append", cb_usp_append, 2, None);
    define_method_on(scope, proto, "get", cb_usp_get, 1, None);
    define_method_on(scope, proto, "getAll", cb_usp_get_all, 1, None);
    define_method_on(scope, proto, "set", cb_usp_set, 2, None);
    define_method_on(scope, proto, "delete", cb_usp_delete, 2, None);
    define_method_on(scope, proto, "has", cb_usp_has, 2, None);
    define_method_on(scope, proto, "sort", cb_usp_sort, 0, None);
    def_named_accessor(scope, proto, "size", Some(cb_usp_size_get), None);
    define_method_on(scope, proto, "toString", cb_usp_to_string, 0, None);
    define_method_on(scope, proto, "forEach", cb_usp_for_each, 2, None);
    define_method_on(scope, proto, "entries", cb_usp_entries, 0, None);
    define_method_on(scope, proto, "keys", cb_usp_keys, 0, None);
    define_method_on(scope, proto, "values", cb_usp_values, 0, None);

    if let Some(entries_fn) = get_prop(scope, proto, "entries") {
        let sym = v8::Symbol::get_iterator(scope);
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(entries_fn, true);
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = proto.define_property(scope, sym.into(), &desc);
    }

    {
        let pk = v8_str(scope, "prototype");
        let _ = ctor.define_own_property(
            scope,
            pk.into(),
            proto.into(),
            v8::PropertyAttribute::READ_ONLY
                | v8::PropertyAttribute::DONT_ENUM
                | v8::PropertyAttribute::DONT_DELETE,
        );
    }
    set_prop(scope, global, "URLSearchParams", ctor.into());
}
