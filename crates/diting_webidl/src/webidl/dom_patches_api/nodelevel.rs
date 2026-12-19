//! Hot-path `Node.prototype` prototype-chain dispatchers and
//! `__diting_ownerDocs.set` foreign-document tracker hook.

use super::super::finalize::{get_own_desc, get_proto, ObjHelpers};
use super::super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, make_native_fn_fast, new_weak_map,
    read_patch_slot, wm_get, wm_set, RawCb,
};
use super::super::v8_util::{as_arr, as_fn, as_map, as_obj, idx_obj, istr as dp_istr, webidl_cb};
use super::super::value_families::define_method_on;
use v8::{Local, Name, PropertyAttribute};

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
fn dp_has_own(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, name: &[u8]) -> bool {
    let k = dp_istr(scope, name);
    obj.has_own_property(scope, k.into()) == Some(true)
}

webidl_cb!(pub(super) fn cb_owner_docs_set(scope, args, mut rv) {
    let Some(orig_set) = read_patch_slot(scope, args.data()).and_then(as_fn) else {
        return;
    };
    let key = args.get(0);
    let val = args.get(1);
    let Some(ret) = orig_set.call(scope, args.this().into(), &[key, val]) else {
        return;
    };
    rv.set(ret);
    if let Some(doc_obj) = as_obj(val) {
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
});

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
        if let Some(wm) = idx_obj(scope, data, 4) {
            if let Some(hit) = wm_get(scope, wm, proto) {
                if !hit.is_undefined() {
                    return Some(hit);
                }
            }
        }
    }
    let base_entry = data.get_index(scope, 0)?;
    let table = as_map(data.get_index(scope, 1)?)?;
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
        let Some(po) = as_obj(p) else {
            break;
        };
        cur = po.get_prototype(scope);
    }
    let resolved = found.unwrap_or(base_entry);
    if use_overflow {
        if let Some(wm) = idx_obj(scope, data, 4) {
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
    _global: Local<'_, v8::Object>,
    idx_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    if !idx_val.is_int32() {
        return as_arr(Local::new(scope, idx_val));
    }
    let idx = idx_val.int32_value(scope)? & 0xF_FFFF;
    let slot_v = v8::Integer::new(scope, idx);
    read_patch_slot(scope, slot_v.into()).and_then(as_arr)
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
    let fast_cache = as_map(data.get_index(scope, 2)?)?;
    if let Some(hit) = fast_cache.get(scope, proto) {
        if !hit.is_undefined() {
            return Some(hit);
        }
    }
    nl_resolve_entry_slow(scope, data, fast_cache, proto)
}

webidl_cb!(pub(super) fn cb_nodelevel_get(scope, args, mut rv) {
    let this = args.this();
    let data_v = args.data();
    if data_v.is_int32() {
        if let Some(packed) = data_v.int32_value(scope) {
            let tag = packed >> 20;
            if tag > 0 {
                if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, this)
                {
                    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
                        if tag == 1 {
                            rv.set_int32(1);
                            return;
                        }
                        super::super::domcore_node_d2::exec_node_getter_fast_lazy(
                            scope, this, nid, brand, tag, &mut rv,
                        );
                        return;
                    }
                }
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let Some(data) = read_nl_slot(scope, global, data_v) else {
        return;
    };
    let Some(entry) = nl_resolve_entry(scope, data, this) else {
        return;
    };
    if entry.is_int32() {
        if let Some(tag) = entry.int32_value(scope) {
            super::super::domcore_node_d2::exec_node_getter_fast(scope, global, this, tag, &mut rv);
        }
        return;
    }
    if let Some(gf) = as_fn(entry) {
        if let Some(res) = gf.call(scope, this.into(), &[]) {
            rv.set(res);
        }
    }
});

webidl_cb!(pub(super) fn cb_nodelevel_set(scope, args) {
    let this = args.this();
    let data_v = args.data();
    if data_v.is_int32() {
        if let Some(packed) = data_v.int32_value(scope) {
            let tag = packed >> 20;
            if tag > 0 {
                if let Some(brand) = crate::dom_wrapper::dom_node_brand(scope, this) {
                    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
                        if tag == 15 {
                            super::super::domcore_node_d2::node_text_content_set_impl(
                                scope,
                                this,
                                args.get(0),
                            );
                        }
                        return;
                    }
                }
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let Some(data) = read_nl_slot(scope, global, data_v) else {
        return;
    };
    let Some(entry) = nl_resolve_entry(scope, data, this) else {
        return;
    };
    if entry.is_int32() {
        match entry.int32_value(scope) {
            Some(15) => {
                super::super::domcore_node_d2::node_text_content_set_impl(
                    scope,
                    this,
                    args.get(0),
                );
            }
            Some(16) => {
                super::super::domcore_node_d2::node_value_set_impl(scope, this, args.get(0));
            }
            _ => {}
        }
        return;
    }
    if let Some(sf) = as_fn(entry) {
        let _ = sf.call(scope, this.into(), &[args.get(0)]);
    }
});

webidl_cb!(pub(super) fn cb_nodelevel_method(scope, args, mut rv) {
    let this = args.this();
    let data_v = args.data();
    if data_v.is_int32() {
        if let Some(packed) = data_v.int32_value(scope) {
            let tag = packed >> 20;
            if tag == 14
                && crate::dom_wrapper::dom_node_brand(scope, this)
                    .is_some_and(|b| (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0)
            {
                let global = scope.get_current_context().global(scope);
                super::super::domcore_node_d2::exec_node_method_fast(
                    scope, global, this, tag, &mut rv,
                );
                return;
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let Some(data) = read_nl_slot(scope, global, data_v) else {
        return;
    };
    let Some(entry) = nl_resolve_entry(scope, data, this) else {
        return;
    };
    if entry.is_int32() {
        if let Some(tag) = entry.int32_value(scope) {
            super::super::domcore_node_d2::exec_node_method_fast(scope, global, this, tag, &mut rv);
        }
        return;
    }
    if let Some(mf) = as_fn(entry) {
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
});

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
        if let Some(fo) = as_obj(fv) {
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
    let slot = alloc_patch_slot(scope, global, arr.into());
    if base_entry.is_int32() {
        if let (Some(tag), Some(slot_idx)) =
            (base_entry.int32_value(scope), slot.int32_value(scope))
        {
            if (1..=31).contains(&tag) && (0..=0xF_FFFF).contains(&slot_idx) {
                return Some(v8::Integer::new(scope, (tag << 20) | slot_idx).into());
            }
        }
    }
    Some(slot)
}

pub(super) fn install_owner_docs_hook_and_nodelevel(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    h: &ObjHelpers<'_>,
) {
    let od_k = dp_istr(scope, b"__diting_ownerDocs");
    if let Some(od) = global.get(scope, od_k.into()).and_then(as_obj) {
        let set_k = dp_istr(scope, b"set");
        if let Some(orig_set) = od.get(scope, set_k.into()).and_then(as_fn) {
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
        let base_tag = base_primary
            .is_int32()
            .then(|| base_primary.int32_value(scope))
            .flatten();
        let specialized_get: Option<RawCb> = match (name, base_tag) {
            ("nodeType", Some(1)) => Some(super::super::domcore_node_d2::cb_nl_node_type_get),
            ("isConnected", Some(4)) => Some(super::super::domcore_node_d2::cb_nl_is_connected_get),
            ("parentNode", Some(5)) => Some(super::super::domcore_node_d2::cb_nl_parent_node_get),
            ("childNodes", Some(7)) => Some(super::super::domcore_node_d2::cb_nl_child_nodes_get),
            ("firstChild", Some(8)) => Some(super::super::domcore_node_d2::cb_nl_first_child_get),
            ("lastChild", Some(9)) => Some(super::super::domcore_node_d2::cb_nl_last_child_get),
            ("nextSibling", Some(10)) => {
                Some(super::super::domcore_node_d2::cb_nl_next_sibling_get)
            }
            ("previousSibling", Some(11)) => {
                Some(super::super::domcore_node_d2::cb_nl_prev_sibling_get)
            }
            ("textContent", Some(12)) => {
                Some(super::super::domcore_node_d2::cb_nl_text_content_get)
            }
            _ => None,
        };
        let fast_get_cfunc: Option<&'static super::super::finalize_window::SyncCFunction> =
            match (name, base_tag) {
                ("nodeType", Some(1)) => {
                    Some(&super::super::domcore_node_d2::FAST_NL_NODE_TYPE_GET)
                }
                ("isConnected", Some(4)) => {
                    Some(&super::super::domcore_node_d2::FAST_NL_IS_CONNECTED_GET)
                }
                _ => None,
            };
        let get_cb = specialized_get.unwrap_or(cb_nodelevel_get);
        match kind {
            0 => {
                let gf = if let Some(cf) = fast_get_cfunc {
                    make_native_fn_fast(
                        scope,
                        get_cb,
                        cf.as_slice(),
                        &format!("get {name}"),
                        0,
                        Some(slot),
                    )
                } else {
                    make_native_fn(scope, get_cb, &format!("get {name}"), 0, Some(slot))
                };
                if let Some(gf) = gf {
                    define_accessor(scope, h, np, k, Some(gf), None, true, true);
                }
            }
            1 => {
                let base_set = nl_extract_entry(scope, base_desc, b"set", true);
                let Some(set_slot) =
                    setter_table.and_then(|st| nl_build_slot(scope, global, base_set, st, np))
                else {
                    continue;
                };
                let gf = make_native_fn(scope, get_cb, &format!("get {name}"), 0, Some(slot));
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
