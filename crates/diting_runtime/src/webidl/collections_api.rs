//! Native WebIDL `HTMLCollection`, `HTMLOptionsCollection`, `HTMLFormControlsCollection`,
//! `RadioNodeList`, and `__diting_mkCollection` (Phase C3c-1).
//! Replaces `platform/collections.impl.js`.

use super::convert::{dom_string, fail, illegal_invocation, throw_type_error, unsigned_long};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::value_families::{
    build_iface, build_sub_iface, call_method, define_method_on, object_create, push_hide_list,
    require_args, seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn collections_external_refs() -> [RawCb; 20] {
    [
        cb_coll_illegal_ctor,
        cb_coll_len_get,
        cb_coll_item,
        cb_coll_named_item,
        cb_opt_len_set,
        cb_opt_sel_get,
        cb_opt_sel_set,
        cb_opt_add,
        cb_opt_remove,
        cb_radio_val_get,
        cb_radio_val_set,
        cb_ctrl_named_item,
        cb_coll_proxy_get,
        cb_coll_proxy_has,
        cb_coll_proxy_ownkeys,
        cb_coll_proxy_gopd,
        cb_coll_proxy_set,
        cb_coll_proxy_defprop,
        cb_coll_proxy_delprop,
        cb_coll_make,
    ]
}

const COLL_CTOR_NAMES: &[&str] = &[
    "HTMLCollection",
    "HTMLOptionsCollection",
    "RadioNodeList",
    "HTMLFormControlsCollection",
];

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

use super::v8_util::parse_array_index;

fn is_html_el(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    let nk = v8::String::new(scope, "namespaceURI").unwrap();
    match el.get(scope, nk.into()) {
        Some(v) if v.is_undefined() => true,
        Some(v) => v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml",
        None => false,
    }
}

fn el_attr_name(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> Option<String> {
    if !is_html_el(scope, el) {
        return None;
    }
    let k: Local<v8::Value> = v8::String::new(scope, "name").unwrap().into();
    let v = call_method(scope, el, "getAttribute", &[k])?;
    if v.is_null_or_undefined() {
        None
    } else {
        Some(v.to_rust_string_lossy(scope))
    }
}

fn lookup_single<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    if name.is_empty() {
        return None;
    }
    let idk = v8::String::new(scope, "id").unwrap();
    for i in 0..arr.length() {
        let Some(el_v) = arr.get_index(scope, i) else {
            continue;
        };
        let Ok(el) = Local::<v8::Object>::try_from(el_v) else {
            continue;
        };
        if let Some(id_v) = el.get(scope, idk.into()) {
            if id_v.is_string() && id_v.to_rust_string_lossy(scope) == name {
                return Some(el_v);
            }
        }
        if el_attr_name(scope, el).as_deref() == Some(name) {
            return Some(el_v);
        }
    }
    None
}

fn make_radio_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    owner: Option<Local<'_, v8::Value>>,
    name: &str,
    hits: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let cache_map = owner
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|o| super::dispatch::unwrap_platform_proxy(scope, o))
        .and_then(|raw_owner| {
            let pk_name = v8::String::new(scope, "diting:radio_list_cache")?;
            let pk = v8::Private::for_api(scope, Some(pk_name));
            if let Some(existing) = raw_owner
                .get_private(scope, pk)
                .and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
                return Some(existing);
            }
            let m = v8::Map::new(scope);
            raw_owner.set_private(scope, pk, m.into());
            Some(m)
        });
    let name_key = v8::String::new(scope, name);
    if let (Some(map), Some(nk)) = (cache_map, name_key) {
        if let Some(cached) = map.get(scope, nk.into()).filter(|v| !v.is_undefined()) {
            return Some(cached);
        }
    }
    let store_wm = Local::<v8::Object>::try_from(ctx.get_index(scope, 0)?).ok()?;
    let rp = Local::<v8::Object>::try_from(ctx.get_index(scope, 4)?).ok()?;
    let radios_wm = Local::<v8::Object>::try_from(ctx.get_index(scope, 5)?).ok()?;
    let handler = Local::<v8::Object>::try_from(ctx.get_index(scope, 6)?).ok()?;
    let o = object_create(scope, rp)?;
    let copy = v8::Array::new(scope, hits.len() as i32);
    for (i, &el) in hits.iter().enumerate() {
        copy.set_index(scope, i as u32, el);
    }
    let st = v8::Object::new(scope);
    let ak = v8::String::new(scope, "arr").unwrap();
    let kk = v8::String::new(scope, "kind").unwrap();
    let _ = st.set(scope, ak.into(), copy.into());
    let _ = st.set(
        scope,
        kk.into(),
        v8::String::new(scope, "radio").unwrap().into(),
    );
    if let Some(own) = owner.filter(|v| v.is_object()) {
        let ok = v8::String::new(scope, "owner").unwrap();
        let _ = st.set(scope, ok.into(), own);
        let spec = v8::Object::new(scope);
        let sp_kk = v8::String::new(scope, "kind").unwrap();
        let sp_a0 = v8::String::new(scope, "a0").unwrap();
        let _ = spec.set(
            scope,
            sp_kk.into(),
            v8::String::new(scope, "radioNodeList").unwrap().into(),
        );
        let _ = spec.set(
            scope,
            sp_a0.into(),
            v8::String::new(scope, name).unwrap().into(),
        );
        let spk = v8::String::new(scope, "liveSpec").unwrap();
        let _ = st.set(scope, spk.into(), spec.into());
    }
    wm_set(scope, store_wm, o.into(), st.into());
    wm_set(scope, radios_wm, o.into(), copy.into());
    if let Some(p) = super::dispatch::new_platform_proxy(scope, o, handler) {
        let pv: Local<v8::Value> = p.into();
        wm_set(scope, store_wm, pv, st.into());
        wm_set(scope, radios_wm, pv, copy.into());
        if let (Some(map), Some(nk)) = (cache_map, name_key) {
            let _ = map.set(scope, nk.into(), pv);
        }
        Some(pv)
    } else {
        Some(o.into())
    }
}

fn lookup_controls<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    owner: Option<Local<'_, v8::Value>>,
    arr: Local<'_, v8::Array>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    if name.is_empty() {
        return None;
    }
    let idk = v8::String::new(scope, "id").unwrap();
    let mut hits = Vec::new();
    for i in 0..arr.length() {
        let Some(el_v) = arr.get_index(scope, i) else {
            continue;
        };
        let Ok(el) = Local::<v8::Object>::try_from(el_v) else {
            continue;
        };
        let id_match = el
            .get(scope, idk.into())
            .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == name);
        if id_match || el_attr_name(scope, el).as_deref() == Some(name) {
            hits.push(el_v);
        }
    }
    match hits.len() {
        0 => None,
        1 => Some(hits[0]),
        _ => make_radio_list(scope, ctx, owner, name, &hits),
    }
}

fn supported_names(scope: &mut v8::PinScope<'_, '_>, arr: Local<v8::Array>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let idk = v8::String::new(scope, "id").unwrap();
    for i in 0..arr.length() {
        let Some(el) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if let Some(id_v) = el.get(scope, idk.into()) {
            if id_v.is_string() {
                let s = id_v.to_rust_string_lossy(scope);
                if !s.is_empty() && seen.insert(s.clone()) {
                    out.push(s);
                }
            }
        }
        if let Some(n) = el_attr_name(scope, el) {
            if !n.is_empty() && seen.insert(n.clone()) {
                out.push(n);
            }
        }
    }
    out
}

use super::v8_util::reflect_call;

/// Shared ctx layout: `[store_wm, hp, op, fp, rp, radios_wm, handler]`.
fn store_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    key: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let wm = Local::<v8::Object>::try_from(ctx.get_index(scope, 0)?).ok()?;
    Local::<v8::Object>::try_from(wm_get(scope, wm, key)?).ok()
}

fn slot_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let spk = v8::String::new(scope, "liveSpec").unwrap();
    if let Some(spec) = st
        .get(scope, spk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(arr) = super::live_collections::eval_live_spec(scope, st, spec) {
            return Some(arr);
        }
    }
    let lsk = v8::String::new(scope, "liveSel").unwrap();
    if let Some(sel) = st.get(scope, lsk.into()).filter(|v| v.is_string()) {
        let ok = v8::String::new(scope, "owner").unwrap();
        if let Some(owner) = st
            .get(scope, ok.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let global = scope.get_current_context().global(scope);
            let stamp = if super::domcore_node_d2::nid_val(scope, owner).is_number() {
                super::live_collections::live_cache_stamp(scope, global)
            } else {
                None
            };
            if let Some(s) = stamp {
                if let Some(cached) = super::live_collections::read_cached_array(scope, st, s) {
                    return Some(cached);
                }
            }
            if let Some(list) = call_method(scope, owner, "querySelectorAll", &[sel])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let lk = v8::String::new(scope, "length").unwrap();
                let len = list
                    .get(scope, lk.into())
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                let out = v8::Array::new(scope, len as i32);
                for i in 0..len {
                    if let Some(el) = list.get_index(scope, i) {
                        out.set_index(scope, i, el);
                    }
                }
                if let Some(s) = stamp {
                    super::live_collections::store_cached_array(scope, st, s, out);
                }
                return Some(out);
            }
        }
    }
    let k = v8::String::new(scope, "arr").unwrap();
    Local::<v8::Array>::try_from(st.get(scope, k.into())?).ok()
}

fn slot_find<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    target: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let st = store_slot(scope, ctx, target.into())?;
    let arr = slot_arr(scope, st)?;
    let kk = v8::String::new(scope, "kind").unwrap();
    let is_controls = st
        .get(scope, kk.into())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "controls");
    if is_controls {
        let ok = v8::String::new(scope, "owner").unwrap();
        let owner = st.get(scope, ok.into());
        lookup_controls(scope, ctx, owner, arr, name)
    } else {
        lookup_single(scope, arr, name)
    }
}

// ---------------------------------------------------------------------------
// Callbacks: Constructors & Prototype Members
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_coll_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let name = COLL_CTOR_NAMES
        .get(idx)
        .copied()
        .unwrap_or("HTMLCollection");
    fail(
        scope,
        "Illegal constructor",
        Some(&format!("Failed to construct '{name}'")),
    );
}

unsafe extern "C" fn cb_coll_len_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    let len = slot_arr(scope, st).map(|a| a.length()).unwrap_or(0);
    rv.set(v8::Integer::new_from_unsigned(scope, len).into());
}

unsafe extern "C" fn cb_coll_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'item' on 'HTMLCollection'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(idx_f) = unsigned_long(scope, args.get(0), PRE) else {
        return;
    };
    let idx = idx_f as u32;
    if let Some(arr) = slot_arr(scope, st) {
        if idx < arr.length() {
            if let Some(v) = arr.get_index(scope, idx) {
                if !v.is_null_or_undefined() {
                    rv.set(v);
                    return;
                }
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_coll_named_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'namedItem' on 'HTMLCollection'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(name) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let hit = slot_arr(scope, st).and_then(|a| lookup_single(scope, a, &name));
    rv.set(hit.unwrap_or_else(|| v8::null(scope).into()));
}

unsafe extern "C" fn cb_opt_len_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(n_f) = unsigned_long(
        scope,
        args.get(0),
        "Failed to set the 'length' property on 'HTMLOptionsCollection'",
    ) else {
        return;
    };
    let n = n_f as u32;
    if n > 100_000 {
        return;
    }
    let Some(arr) = slot_arr(scope, st) else {
        return;
    };
    let cur = arr.length();
    if n < cur {
        let pnk = v8::String::new(scope, "parentNode").unwrap();
        for i in (n..cur).rev() {
            if let Some(o) = arr
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(p) = o
                    .get(scope, pnk.into())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = call_method(scope, p, "removeChild", &[o.into()]);
                }
            }
        }
        let lk = v8::String::new(scope, "length").unwrap();
        let _ = arr.set(
            scope,
            lk.into(),
            v8::Integer::new_from_unsigned(scope, n).into(),
        );
    } else if n > cur {
        let ok = v8::String::new(scope, "owner").unwrap();
        let Some(sel) = st
            .get(scope, ok.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let odk = v8::String::new(scope, "ownerDocument").unwrap();
        let Some(doc) = sel
            .get(scope, odk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let opt_tag: Local<v8::Value> = v8::String::new(scope, "option").unwrap().into();
        for i in cur..n {
            if let Some(o) = call_method(scope, doc, "createElement", &[opt_tag]) {
                let _ = call_method(scope, sel, "appendChild", &[o]);
                arr.set_index(scope, i, o);
            }
        }
    }
}

unsafe extern "C" fn cb_opt_sel_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    let ok = v8::String::new(scope, "owner").unwrap();
    let sik = v8::String::new(scope, "selectedIndex").unwrap();
    if let Some(v) = st
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|sel| sel.get(scope, sik.into()))
    {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_opt_sel_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    let ok = v8::String::new(scope, "owner").unwrap();
    let sik = v8::String::new(scope, "selectedIndex").unwrap();
    if let Some(sel) = st
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = sel.set(scope, sik.into(), args.get(0));
    }
}

unsafe extern "C" fn cb_opt_add(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'add' on 'HTMLOptionsCollection'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let ok = v8::String::new(scope, "owner").unwrap();
    if let Some(sel) = st
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let before: Local<v8::Value> = if args.length() < 2 || args.get(1).is_undefined() {
            v8::null(scope).into()
        } else {
            args.get(1)
        };
        let _ = call_method(scope, sel, "add", &[args.get(0), before]);
    }
}

unsafe extern "C" fn cb_opt_remove(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'remove' on 'HTMLOptionsCollection'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(n) = args.get(0).int32_value(scope) else {
        return;
    };
    if n < 0 {
        return;
    }
    if let Some(arr) = slot_arr(scope, st) {
        if let Some(o) = arr
            .get_index(scope, n as u32)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let pnk = v8::String::new(scope, "parentNode").unwrap();
            if let Some(p) = o
                .get(scope, pnk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, p, "removeChild", &[o.into()]);
            }
        }
    }
}

fn is_radio_input(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    let lk = v8::String::new(scope, "localName").unwrap();
    let tk = v8::String::new(scope, "type").unwrap();
    el.get(scope, lk.into())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "input")
        && el
            .get(scope, tk.into())
            .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("radio"))
}

unsafe extern "C" fn cb_radio_val_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(items) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let ck = v8::String::new(scope, "checked").unwrap();
    let vk = v8::String::new(scope, "value").unwrap();
    for i in 0..items.length() {
        if let Some(el) = items
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if is_radio_input(scope, el)
                && el
                    .get(scope, ck.into())
                    .is_some_and(|v| v.boolean_value(scope))
            {
                if let Some(v) = el.get(scope, vk.into()) {
                    rv.set(v);
                    return;
                }
            }
        }
    }
    rv.set(v8::String::empty(scope).into());
}

unsafe extern "C" fn cb_radio_val_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(items) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(want) = dom_string(
        scope,
        args.get(0),
        "Failed to set the 'value' property on 'RadioNodeList'",
    ) else {
        return;
    };
    let vk = v8::String::new(scope, "value").unwrap();
    let ck = v8::String::new(scope, "checked").unwrap();
    for i in 0..items.length() {
        if let Some(el) = items
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if is_radio_input(scope, el)
                && el
                    .get(scope, vk.into())
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == want)
            {
                let _ = el.set(scope, ck.into(), v8::Boolean::new(scope, true).into());
                return;
            }
        }
    }
}

unsafe extern "C" fn cb_ctrl_named_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'namedItem' on 'HTMLFormControlsCollection'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(name) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let ok = v8::String::new(scope, "owner").unwrap();
    let owner = st.get(scope, ok.into());
    let hit = slot_arr(scope, st).and_then(|a| lookup_controls(scope, ctx, owner, a, &name));
    rv.set(hit.unwrap_or_else(|| v8::null(scope).into()));
}

// ---------------------------------------------------------------------------
// Proxy Traps & Factory
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_coll_proxy_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(t) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let k = args.get(1);
    let r = args.get(2);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(ctx) =
            read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if ks == "length" {
                if let Some(st) = store_slot(scope, ctx, t.into()) {
                    let kk = v8::String::new(scope, "kind").unwrap();
                    if st
                        .get(scope, kk.into())
                        .is_some_and(|v| v.to_rust_string_lossy(scope) == "radio")
                    {
                        let n = slot_arr(scope, st).map(|a| a.length()).unwrap_or(0);
                        rv.set(v8::Integer::new_from_unsigned(scope, n).into());
                        return;
                    }
                }
            }
            if let Some(idx) = parse_array_index(&ks) {
                let v = store_slot(scope, ctx, t.into())
                    .and_then(|s| slot_arr(scope, s))
                    .and_then(|a| a.get_index(scope, idx))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                rv.set(v);
                return;
            }
            if !t.has(scope, k).unwrap_or(false) {
                if let Some(hit) = slot_find(scope, ctx, t, &ks) {
                    rv.set(hit);
                    return;
                }
            }
        }
    }
    let recv = if r.is_undefined() { t.into() } else { r };
    if let Some(v) = reflect_call(scope, "get", &[t.into(), k, recv]) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_coll_proxy_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(t) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let k = args.get(1);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(ctx) =
            read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if let Some(idx) = parse_array_index(&ks) {
                let len = store_slot(scope, ctx, t.into())
                    .and_then(|s| slot_arr(scope, s))
                    .map(|a| a.length())
                    .unwrap_or(0);
                rv.set(v8::Boolean::new(scope, idx < len).into());
                return;
            }
            if t.has(scope, k).unwrap_or(false) {
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            }
            let found = slot_find(scope, ctx, t, &ks).is_some();
            rv.set(v8::Boolean::new(scope, found).into());
            return;
        }
    }
    if let Some(v) = reflect_call(scope, "has", &[t.into(), k]) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_coll_proxy_ownkeys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(t) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let out = v8::Array::new(scope, 0);
    let mut n = 0u32;
    if let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if let Some(arr) = store_slot(scope, ctx, t.into()).and_then(|s| slot_arr(scope, s)) {
            for i in 0..arr.length() {
                out.set_index(
                    scope,
                    n,
                    v8::String::new(scope, &i.to_string()).unwrap().into(),
                );
                n += 1;
            }
            for name in supported_names(scope, arr) {
                out.set_index(scope, n, v8::String::new(scope, &name).unwrap().into());
                n += 1;
            }
        }
    }
    if let Some(own) = reflect_call(scope, "ownKeys", &[t.into()])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..own.length() {
            if let Some(k) = own.get_index(scope, i) {
                out.set_index(scope, n, k);
                n += 1;
            }
        }
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_coll_proxy_gopd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(t) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let k = args.get(1);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(ctx) =
            read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if let Some(idx) = parse_array_index(&ks) {
                if let Some(arr) = store_slot(scope, ctx, t.into()).and_then(|s| slot_arr(scope, s))
                {
                    if idx < arr.length() {
                        if let Some(val) = arr.get_index(scope, idx) {
                            let d = v8::Object::new(scope);
                            let f: Local<v8::Value> = v8::Boolean::new(scope, false).into();
                            let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
                            for (p, v) in [
                                ("value", val),
                                ("writable", f),
                                ("enumerable", tr),
                                ("configurable", tr),
                            ] {
                                let pk = v8::String::new(scope, p).unwrap();
                                let _ = d.set(scope, pk.into(), v);
                            }
                            rv.set(d.into());
                            return;
                        }
                    }
                }
                rv.set(v8::undefined(scope).into());
                return;
            }
            if let Some(own) = reflect_call(scope, "getOwnPropertyDescriptor", &[t.into(), k]) {
                if !own.is_undefined() {
                    rv.set(own);
                    return;
                }
            }
            if let Some(val) = slot_find(scope, ctx, t, &ks) {
                let d = v8::Object::new(scope);
                let f: Local<v8::Value> = v8::Boolean::new(scope, false).into();
                let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
                for (p, v) in [
                    ("value", val),
                    ("writable", f),
                    ("enumerable", f),
                    ("configurable", tr),
                ] {
                    let pk = v8::String::new(scope, p).unwrap();
                    let _ = d.set(scope, pk.into(), v);
                }
                rv.set(d.into());
                return;
            }
            rv.set(v8::undefined(scope).into());
            return;
        }
    }
    if let Some(v) = reflect_call(scope, "getOwnPropertyDescriptor", &[t.into(), k]) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_coll_proxy_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(t) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let k = args.get(1);
    let v = args.get(2);
    let receiver = args.get(3);
    if let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|x| Local::<v8::Array>::try_from(x).ok())
    {
        let pk = v8::String::new(scope, "proxy").unwrap();
        let is_self = store_slot(scope, ctx, t.into())
            .and_then(|st| st.get(scope, pk.into()))
            .is_some_and(|p| p.strict_equals(receiver));
        if !is_self {
            if let Some(res) = reflect_call(scope, "set", &[t.into(), k, v, receiver]) {
                rv.set(res);
            }
            return;
        }
    }
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(ctx) =
            read_patch_slot(scope, args.data()).and_then(|x| Local::<v8::Array>::try_from(x).ok())
        {
            if let Some(idx) = parse_array_index(&ks) {
                let is_opts = t.get_prototype(scope).is_some_and(|proto| {
                    ctx.get_index(scope, 2)
                        .is_some_and(|p| p.strict_equals(proto))
                });
                if is_opts {
                    if let Some(st) = store_slot(scope, ctx, t.into()) {
                        let ok = v8::String::new(scope, "owner").unwrap();
                        if let Some(owner) = st
                            .get(scope, ok.into())
                            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                        {
                            if v.is_null() {
                                if let Some(arr) = slot_arr(scope, st) {
                                    if idx < arr.length() {
                                        if let Some(el) = arr
                                            .get_index(scope, idx)
                                            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                                        {
                                            let _ = call_method(scope, el, "remove", &[]);
                                        }
                                    }
                                }
                                rv.set(v8::Boolean::new(scope, true).into());
                                return;
                            }
                            if let Ok(opt_obj) = Local::<v8::Object>::try_from(v) {
                                let lnk = v8::String::new(scope, "localName").unwrap();
                                let is_opt = opt_obj
                                    .get(scope, lnk.into())
                                    .map(|x| x.to_rust_string_lossy(scope))
                                    .as_deref()
                                    == Some("option");
                                if is_opt {
                                    if let Some(arr) = slot_arr(scope, st) {
                                        let len = arr.length();
                                        if idx >= len {
                                            let doc = {
                                                let odk = v8::String::new(scope, "ownerDocument")
                                                    .unwrap();
                                                owner.get(scope, odk.into()).and_then(|x| {
                                                    Local::<v8::Object>::try_from(x).ok()
                                                })
                                            };
                                            if let Some(d) = doc {
                                                let opt_tag =
                                                    v8::String::new(scope, "option").unwrap();
                                                let pad = (idx - len).min(100_000);
                                                for _ in 0..pad {
                                                    if let Some(blank) = call_method(
                                                        scope,
                                                        d,
                                                        "createElement",
                                                        &[opt_tag.into()],
                                                    ) {
                                                        let _ = call_method(
                                                            scope,
                                                            owner,
                                                            "appendChild",
                                                            &[blank],
                                                        );
                                                    }
                                                }
                                            }
                                            let _ = call_method(scope, owner, "appendChild", &[v]);
                                        } else if let Some(existing) = arr
                                            .get_index(scope, idx)
                                            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                                        {
                                            let pnk = v8::String::new(scope, "parentNode").unwrap();
                                            if let Some(parent) = existing
                                                .get(scope, pnk.into())
                                                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                                            {
                                                let _ = call_method(
                                                    scope,
                                                    parent,
                                                    "replaceChild",
                                                    &[v, existing.into()],
                                                );
                                            }
                                        }
                                    }
                                    rv.set(v8::Boolean::new(scope, true).into());
                                    return;
                                }
                            }
                        }
                    }
                }
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            if !t.has(scope, k).unwrap_or(false) && slot_find(scope, ctx, t, &ks).is_some() {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
        }
    }
    if let Some(res) = reflect_call(scope, "set", &[t.into(), k, v, t.into()]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_coll_proxy_defprop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(t) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let k = args.get(1);
    let d = args.get(2);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if parse_array_index(&ks).is_some() {
            let iface = read_patch_slot(scope, args.data())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|ctx| {
                    let proto = t.get_prototype(scope)?;
                    if ctx
                        .get_index(scope, 1)
                        .is_some_and(|p| p.strict_equals(proto))
                    {
                        Some("HTMLCollection")
                    } else if ctx
                        .get_index(scope, 2)
                        .is_some_and(|p| p.strict_equals(proto))
                    {
                        Some("HTMLOptionsCollection")
                    } else {
                        Some("HTMLFormControlsCollection")
                    }
                })
                .unwrap_or("HTMLCollection");
            throw_type_error(
                scope,
                &format!(
                    "Failed to set an indexed property [{ks}] on '{iface}': Index property setter is not supported."
                ),
            );
            return;
        }
        if let Some(ctx) =
            read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if let Ok(kn) = Local::<v8::Name>::try_from(k) {
                if !t.has_own_property(scope, kn).unwrap_or(false)
                    && slot_find(scope, ctx, t, &ks).is_some()
                {
                    rv.set(v8::Boolean::new(scope, false).into());
                    return;
                }
            }
        }
    }
    if let Some(res) = reflect_call(scope, "defineProperty", &[t.into(), k, d]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_coll_proxy_delprop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(t) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let k = args.get(1);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(idx) = parse_array_index(&ks) {
            let len = read_patch_slot(scope, args.data())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|ctx| store_slot(scope, ctx, t.into()))
                .and_then(|s| slot_arr(scope, s))
                .map(|a| a.length())
                .unwrap_or(0);
            rv.set(v8::Boolean::new(scope, idx >= len).into());
            return;
        }
        if let Some(ctx) =
            read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if let Ok(kn) = Local::<v8::Name>::try_from(k) {
                if !t.has_own_property(scope, kn).unwrap_or(false)
                    && slot_find(scope, ctx, t, &ks).is_some()
                {
                    rv.set(v8::Boolean::new(scope, false).into());
                    return;
                }
            }
        }
    }
    if let Some(res) = reflect_call(scope, "deleteProperty", &[t.into(), k]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_coll_make(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (Some(store_wm), Some(handler)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 6)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let kind_s = if args.length() < 2 || args.get(1).is_null_or_undefined() {
        "collection".to_string()
    } else {
        args.get(1).to_rust_string_lossy(scope)
    };
    let proto_idx = match kind_s.as_str() {
        "options" => 2,
        "controls" => 3,
        _ => 1,
    };
    let Some(proto) = ctx
        .get_index(scope, proto_idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(t) = object_create(scope, proto) else {
        return;
    };
    let items_copy = v8::Array::new(scope, 0);
    if let Ok(items) = Local::<v8::Object>::try_from(args.get(0)) {
        let lk = v8::String::new(scope, "length").unwrap();
        let len = items
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(el) = items.get_index(scope, i) {
                items_copy.set_index(scope, i, el);
            }
        }
    }
    let owner: Local<v8::Value> = if args.length() < 3 || args.get(2).is_null_or_undefined() {
        v8::null(scope).into()
    } else {
        args.get(2)
    };
    let st = v8::Object::new(scope);
    let ak = v8::String::new(scope, "arr").unwrap();
    let ok = v8::String::new(scope, "owner").unwrap();
    let kk = v8::String::new(scope, "kind").unwrap();
    let _ = st.set(scope, ak.into(), items_copy.into());
    let _ = st.set(scope, ok.into(), owner);
    let _ = st.set(
        scope,
        kk.into(),
        v8::String::new(scope, &kind_s).unwrap().into(),
    );
    if args.length() >= 4 {
        let a3 = args.get(3);
        if a3.is_string() {
            let lsk = v8::String::new(scope, "liveSel").unwrap();
            let _ = st.set(scope, lsk.into(), a3);
        } else if a3.is_object() {
            let spk = v8::String::new(scope, "liveSpec").unwrap();
            let _ = st.set(scope, spk.into(), a3);
        }
    }
    wm_set(scope, store_wm, t.into(), st.into());
    if let Some(p) = super::dispatch::new_platform_proxy(scope, t, handler) {
        let pv: Local<v8::Value> = p.into();
        let pk = v8::String::new(scope, "proxy").unwrap();
        let _ = st.set(scope, pk.into(), pv);
        wm_set(scope, store_wm, pv, st.into());
        rv.set(pv);
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub fn install_collections_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let (Some(store_wm), Some(radios_wm)) =
        (new_weak_map(scope, global), new_weak_map(scope, global))
    else {
        return;
    };

    // ctx = [store_wm, hp, op, fp, rp, radios_wm, handler]
    let ctx = v8::Array::new(scope, 7);
    ctx.set_index(scope, 0, store_wm.into());
    ctx.set_index(scope, 5, radios_wm.into());
    let ctx_slot = alloc_patch_slot(scope, global, ctx.into());

    // HTMLCollection
    let t0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let Some((hc_ctor, hp)) = build_iface(
        scope,
        global,
        "HTMLCollection",
        0,
        cb_coll_illegal_ctor,
        Some(t0),
    ) else {
        return;
    };
    ctx.set_index(scope, 1, hp.into());
    if let Some(gf) = make_native_fn(scope, cb_coll_len_get, "get length", 0, Some(ctx_slot)) {
        let lk: Local<Name> = v8::String::new(scope, "length").unwrap().into();
        define_accessor(scope, &h, hp, lk, Some(gf), None, true, true);
    }
    define_method_on(scope, hp, "item", 1, cb_coll_item, Some(ctx_slot));
    define_method_on(
        scope,
        hp,
        "namedItem",
        1,
        cb_coll_named_item,
        Some(ctx_slot),
    );
    let ak = v8::String::new(scope, "Array").unwrap();
    let pk = v8::String::new(scope, "prototype").unwrap();
    let vk = v8::String::new(scope, "values").unwrap();
    if let Some(arr_values) = global
        .get(scope, ak.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| a.get(scope, pk.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| p.get(scope, vk.into()))
    {
        let sym: Local<Name> = v8::Symbol::get_iterator(scope).into();
        let _ = hp.define_own_property(scope, sym, arr_values, PropertyAttribute::DONT_ENUM);
    }
    seal_iface(scope, hc_ctor, hp);

    // HTMLOptionsCollection
    let t1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    if let Some((oc_ctor, op)) = build_sub_iface(
        scope,
        global,
        "HTMLOptionsCollection",
        0,
        "HTMLCollection",
        cb_coll_illegal_ctor,
        Some(t1),
    ) {
        ctx.set_index(scope, 2, op.into());
        let lg = make_native_fn(scope, cb_coll_len_get, "get length", 0, Some(ctx_slot));
        let ls = make_native_fn(scope, cb_opt_len_set, "set length", 1, Some(ctx_slot));
        let lk: Local<Name> = v8::String::new(scope, "length").unwrap().into();
        define_accessor(scope, &h, op, lk, lg, ls, true, true);
        let sg = make_native_fn(
            scope,
            cb_opt_sel_get,
            "get selectedIndex",
            0,
            Some(ctx_slot),
        );
        let ss = make_native_fn(
            scope,
            cb_opt_sel_set,
            "set selectedIndex",
            1,
            Some(ctx_slot),
        );
        let sk: Local<Name> = v8::String::new(scope, "selectedIndex").unwrap().into();
        define_accessor(scope, &h, op, sk, sg, ss, true, true);
        define_method_on(scope, op, "add", 1, cb_opt_add, Some(ctx_slot));
        define_method_on(scope, op, "remove", 1, cb_opt_remove, Some(ctx_slot));
        seal_iface(scope, oc_ctor, op);
    }

    // RadioNodeList
    let t2: Local<v8::Value> = v8::Integer::new(scope, 2).into();
    if let Some((rc_ctor, rp)) = build_sub_iface(
        scope,
        global,
        "RadioNodeList",
        0,
        "NodeList",
        cb_coll_illegal_ctor,
        Some(t2),
    ) {
        ctx.set_index(scope, 4, rp.into());
        let r_slot = alloc_patch_slot(scope, global, radios_wm.into());
        let vg = make_native_fn(scope, cb_radio_val_get, "get value", 0, Some(r_slot));
        let vs = make_native_fn(scope, cb_radio_val_set, "set value", 1, Some(r_slot));
        let vk: Local<Name> = v8::String::new(scope, "value").unwrap().into();
        define_accessor(scope, &h, rp, vk, vg, vs, true, true);
        seal_iface(scope, rc_ctor, rp);
    }

    // HTMLFormControlsCollection
    let t3: Local<v8::Value> = v8::Integer::new(scope, 3).into();
    if let Some((fc_ctor, fp)) = build_sub_iface(
        scope,
        global,
        "HTMLFormControlsCollection",
        0,
        "HTMLCollection",
        cb_coll_illegal_ctor,
        Some(t3),
    ) {
        ctx.set_index(scope, 3, fp.into());
        define_method_on(
            scope,
            fp,
            "namedItem",
            1,
            cb_ctrl_named_item,
            Some(ctx_slot),
        );
        seal_iface(scope, fc_ctor, fp);
    }

    // Shared proxy handler & __diting_mkCollection
    let handler = v8::Object::new(scope);
    for (tname, cb, len) in [
        ("get", cb_coll_proxy_get as RawCb, 3),
        ("has", cb_coll_proxy_has as RawCb, 2),
        ("ownKeys", cb_coll_proxy_ownkeys as RawCb, 1),
        ("getOwnPropertyDescriptor", cb_coll_proxy_gopd as RawCb, 2),
        ("set", cb_coll_proxy_set as RawCb, 4),
        ("defineProperty", cb_coll_proxy_defprop as RawCb, 3),
        ("deleteProperty", cb_coll_proxy_delprop as RawCb, 2),
    ] {
        if let Some(f) = make_native_fn(scope, cb, tname, len, Some(ctx_slot)) {
            let k = v8::String::new(scope, tname).unwrap();
            let _ = handler.set(scope, k.into(), f.into());
        }
    }
    ctx.set_index(scope, 6, handler.into());

    if let Some(mk_fn) = make_native_fn(
        scope,
        cb_coll_make,
        "__diting_mkCollection",
        3,
        Some(ctx_slot),
    ) {
        let k = v8::String::new(scope, "__diting_mkCollection").unwrap();
        let _ =
            global.define_own_property(scope, k.into(), mk_fn.into(), PropertyAttribute::DONT_ENUM);
        push_hide_list(scope, global, "__diting_mkCollection");
    }
}
