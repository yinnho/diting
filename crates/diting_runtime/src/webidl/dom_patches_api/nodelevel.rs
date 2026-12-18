//! Hot-path `Node.prototype` prototype-chain dispatchers and
//! `__diting_ownerDocs.set` foreign-document tracker hook.

use super::super::finalize::{get_own_desc, get_proto, ObjHelpers};
use super::super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set,
};
use super::super::value_families::define_method_on;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

const NL_GETTERS: &[&str] = &[
    "nodeType",
    "nodeName",
    "parentNode",
    "parentElement",
    "firstChild",
    "lastChild",
    "previousSibling",
    "nextSibling",
    "childNodes",
    "ownerDocument",
    "isConnected",
];
const NL_ACCESSORS: &[&str] = &["nodeValue", "textContent"];
const NL_METHODS: &[&str] = &["cloneNode", "hasChildNodes"];
const NL_SUBCLASSES: &[&str] = &[
    "Text",
    "Comment",
    "CDATASection",
    "ProcessingInstruction",
    "Document",
    "DocumentFragment",
    "DocumentType",
    "ShadowRoot",
    "Attr",
];

#[inline]
fn dp_istr<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

#[inline]
fn dp_has_own(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, name: &[u8]) -> bool {
    let k = dp_istr(scope, name);
    obj.has_own_property(scope, k.into()) == Some(true)
}

pub(super) unsafe extern "C" fn cb_owner_docs_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(orig_set) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let key = args.get(0);
    let val = args.get(1);
    let Some(ret) = orig_set.call(scope, args.this().into(), &[key, val]) else {
        return;
    };
    rv.set(ret);
    if let Ok(doc_obj) = Local::<v8::Object>::try_from(val) {
        let global = scope.get_current_context().global(scope);
        let k_doc = dp_istr(scope, b"document");
        let is_main = global
            .get(scope, k_doc.into())
            .is_some_and(|md| !md.is_null_or_undefined() && val.strict_equals(md));
        if !is_main {
            let is_sr = super::super::domcore_node_d2::is_native_shadow_root(scope, global, key);
            let level = if !is_sr
                && (dp_has_own(scope, doc_obj, b"_iframeEl")
                    || dp_has_own(scope, doc_obj, b"_isInertTemplateDoc")
                    || (dp_has_own(scope, doc_obj, b"_root")
                        && !dp_has_own(scope, doc_obj, b"_detachedDoc")))
            {
                super::super::domcore_node_d2::FOREIGN_DOC_DETACHED
            } else {
                super::super::domcore_node_d2::FOREIGN_DOC_NATIVE
            };
            super::super::domcore_node_d2::raise_foreign_doc_state(scope, global, level);
        }
    }
}

/// Slot data layout for each lifted Node member:
/// `[base_entry, fn_table, fast_cache, node_proto, overflow_wm]`
/// where `base_entry` and cached values are:
/// - `i32` (`1..=13`): direct Rust fast-path tag into `domcore_node_d2::exec_node_getter_fast`
/// - `v8::Function`: callable override/base JS/native function
/// - `false`: override descriptor had no callable function for this slot (no-op)
#[inline(never)]
fn nl_resolve_entry_slow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Array>,
    fast_cache: Local<'_, v8::Map>,
    proto: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    const NL_FAST_CACHE_CAP: usize = 256;
    let use_overflow = fast_cache.size() >= NL_FAST_CACHE_CAP;
    if use_overflow {
        if let Some(wm) = data
            .get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(hit) = wm_get(scope, wm, proto) {
                if !hit.is_undefined() {
                    return Some(hit);
                }
            }
        }
    }
    let base_entry = data.get_index(scope, 0)?;
    let table = Local::<v8::Map>::try_from(data.get_index(scope, 1)?).ok()?;
    let np = data.get_index(scope, 3)?;
    let mut found: Option<Local<v8::Value>> = None;
    let mut cur = Some(proto);
    while let Some(p) = cur {
        if p.is_null() || p.strict_equals(np) {
            break;
        }
        if let Some(entry) = table.get(scope, p) {
            if !entry.is_undefined() {
                found = Some(entry);
                break;
            }
        }
        let Ok(po) = Local::<v8::Object>::try_from(p) else {
            break;
        };
        cur = po.get_prototype(scope);
    }
    let resolved = found.unwrap_or(base_entry);
    if use_overflow {
        if let Some(wm) = data
            .get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            wm_set(scope, wm, proto, resolved);
        }
    } else {
        let _ = fast_cache.set(scope, proto, resolved);
    }
    Some(resolved)
}

#[inline]
fn read_nl_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    idx_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    if !idx_val.is_int32() {
        return Local::<v8::Array>::try_from(Local::new(scope, idx_val)).ok();
    }
    let idx = idx_val.uint32_value(scope)?;
    let k = dp_istr(scope, b"__diting_patch_slots");
    let arr = Local::<v8::Array>::try_from(global.get(scope, k.into())?).ok()?;
    arr.get_index(scope, idx)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

#[inline]
fn nl_resolve_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let target = if this.is_proxy() {
        match super::super::dispatch::unwrap_platform_proxy(scope, this) {
            Some(t) => t,
            None => return data.get_index(scope, 0),
        }
    } else {
        Local::new(scope, this)
    };
    let Some(proto) = target.get_prototype(scope) else {
        return data.get_index(scope, 0);
    };
    if !proto.is_object() {
        return data.get_index(scope, 0);
    }
    let fast_cache = Local::<v8::Map>::try_from(data.get_index(scope, 2)?).ok()?;
    if let Some(hit) = fast_cache.get(scope, proto) {
        if !hit.is_undefined() {
            return Some(hit);
        }
    }
    nl_resolve_entry_slow(scope, data, fast_cache, proto)
}

pub(super) unsafe extern "C" fn cb_nodelevel_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let global = scope.get_current_context().global(scope);
    let Some(data) = read_nl_slot(scope, global, args.data()) else {
        return;
    };
    let this = args.this();
    let Some(entry) = nl_resolve_entry(scope, data, this) else {
        return;
    };
    if entry.is_int32() {
        if let Some(tag) = entry.int32_value(scope) {
            super::super::domcore_node_d2::exec_node_getter_fast(scope, global, this, tag, &mut rv);
        }
        return;
    }
    if let Ok(gf) = Local::<v8::Function>::try_from(entry) {
        if let Some(res) = gf.call(scope, this.into(), &[]) {
            rv.set(res);
        }
    }
}

pub(super) unsafe extern "C" fn cb_nodelevel_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let global = scope.get_current_context().global(scope);
    let Some(data) = read_nl_slot(scope, global, args.data()) else {
        return;
    };
    let this = args.this();
    let Some(entry) = nl_resolve_entry(scope, data, this) else {
        return;
    };
    if let Ok(sf) = Local::<v8::Function>::try_from(entry) {
        let _ = sf.call(scope, this.into(), &[args.get(0)]);
    }
}

pub(super) unsafe extern "C" fn cb_nodelevel_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let global = scope.get_current_context().global(scope);
    let Some(data) = read_nl_slot(scope, global, args.data()) else {
        return;
    };
    let this = args.this();
    let Some(entry) = nl_resolve_entry(scope, data, this) else {
        return;
    };
    if entry.is_int32() {
        if let Some(tag) = entry.int32_value(scope) {
            super::super::domcore_node_d2::exec_node_method_fast(scope, global, this, tag, &mut rv);
        }
        return;
    }
    if let Ok(mf) = Local::<v8::Function>::try_from(entry) {
        let len = args.length();
        let res = match len {
            0 => mf.call(scope, this.into(), &[]),
            1 => mf.call(scope, this.into(), &[args.get(0)]),
            2 => mf.call(scope, this.into(), &[args.get(0), args.get(1)]),
            _ => {
                let mut call_args = Vec::with_capacity(len as usize);
                for i in 0..len {
                    call_args.push(args.get(i));
                }
                mf.call(scope, this.into(), &call_args)
            }
        };
        if let Some(res) = res {
            rv.set(res);
        }
    }
}

fn nl_extract_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    desc: Local<'_, v8::Object>,
    field: &[u8],
    allow_tag: bool,
) -> Local<'s, v8::Value> {
    let fk = dp_istr(scope, field);
    let Some(fv) = desc.get(scope, fk.into()).filter(|v| v.is_function()) else {
        return v8::Boolean::new(scope, false).into();
    };
    if allow_tag {
        if let Ok(fo) = Local::<v8::Object>::try_from(fv) {
            let pk = super::super::domcore_node_d2::nl_tag_priv_key(scope);
            if let Some(tv) = fo.get_private(scope, pk).filter(|v| v.is_int32()) {
                return tv;
            }
        }
    }
    fv
}

fn nl_build_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    base_entry: Local<'_, v8::Value>,
    fn_table: Local<'_, v8::Map>,
    np: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let fast_cache = v8::Map::new(scope);
    let overflow_wm = new_weak_map(scope, global)?;
    let arr = v8::Array::new(scope, 5);
    arr.set_index(scope, 0, base_entry);
    arr.set_index(scope, 1, fn_table.into());
    arr.set_index(scope, 2, fast_cache.into());
    arr.set_index(scope, 3, np.into());
    arr.set_index(scope, 4, overflow_wm.into());
    Some(alloc_patch_slot(scope, global, arr.into()))
}

pub(super) fn install_owner_docs_hook_and_nodelevel(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    h: &ObjHelpers<'_>,
) {
    let od_k = dp_istr(scope, b"__diting_ownerDocs");
    if let Some(od) = global
        .get(scope, od_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let set_k = dp_istr(scope, b"set");
        if let Some(orig_set) = od
            .get(scope, set_k.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let set_slot = alloc_patch_slot(scope, global, orig_set.into());
            if let Some(wrap_set) =
                make_native_fn(scope, cb_owner_docs_set, "set", 2, Some(set_slot))
            {
                let _ = od.define_own_property(
                    scope,
                    set_k.into(),
                    wrap_set.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                super::super::domcore_node_d2::init_foreign_doc_state(scope, global);
            }
        }
    }

    let Some((_, np)) = get_proto(scope, global, "Node") else {
        return;
    };
    let all_names: Vec<(&str, u8)> = NL_GETTERS
        .iter()
        .map(|&n| (n, 0))
        .chain(NL_ACCESSORS.iter().map(|&n| (n, 1)))
        .chain(NL_METHODS.iter().map(|&n| (n, 2)))
        .collect();
    for (name, kind) in all_names {
        let k: Local<Name> = dp_istr(scope, name.as_bytes()).into();
        let Some(base_desc) = get_own_desc(scope, h, np, k) else {
            continue;
        };
        let primary_table = v8::Map::new(scope);
        let setter_table = if kind == 1 {
            Some(v8::Map::new(scope))
        } else {
            None
        };
        let primary_field: &[u8] = if kind == 2 { b"value" } else { b"get" };
        for &sub in NL_SUBCLASSES {
            let Some((_, sub_proto)) = get_proto(scope, global, sub) else {
                continue;
            };
            if let Some(d) = get_own_desc(scope, h, sub_proto, k) {
                let pe = nl_extract_entry(scope, d, primary_field, false);
                let _ = primary_table.set(scope, sub_proto.into(), pe);
                if let Some(st) = setter_table {
                    let se = nl_extract_entry(scope, d, b"set", false);
                    let _ = st.set(scope, sub_proto.into(), se);
                }
                let _ = sub_proto.delete(scope, k.into());
            }
        }
        if primary_table.size() == 0 {
            continue;
        }
        let base_primary = nl_extract_entry(scope, base_desc, primary_field, true);
        let Some(slot) = nl_build_slot(scope, global, base_primary, primary_table, np) else {
            continue;
        };
        match kind {
            0 => {
                if let Some(gf) = make_native_fn(
                    scope,
                    cb_nodelevel_get,
                    &format!("get {name}"),
                    0,
                    Some(slot),
                ) {
                    define_accessor(scope, h, np, k, Some(gf), None, true, true);
                }
            }
            1 => {
                let base_set = nl_extract_entry(scope, base_desc, b"set", false);
                let Some(set_slot) =
                    setter_table.and_then(|st| nl_build_slot(scope, global, base_set, st, np))
                else {
                    continue;
                };
                let gf = make_native_fn(
                    scope,
                    cb_nodelevel_get,
                    &format!("get {name}"),
                    0,
                    Some(slot),
                );
                let sf = make_native_fn(
                    scope,
                    cb_nodelevel_set,
                    &format!("set {name}"),
                    1,
                    Some(set_slot),
                );
                define_accessor(scope, h, np, k, gf, sf, true, true);
            }
            _ => {
                define_method_on(scope, np, name, 0, cb_nodelevel_method, Some(slot));
            }
        }
    }
}
