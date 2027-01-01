//! Hot-path `Node.prototype` prototype-chain dispatchers and foreign-document
//! fast-path tracker initialization.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{as_arr, as_fn, as_map, as_obj, istr as dp_istr, webidl_cb};
use crate::webidl::core::value_families::define_method_on;
use crate::webidl::finalize::finalize_core::{ObjHelpers, get_own_desc, get_proto};
use crate::webidl::finalize::finalize_window::{
    RawCb, alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot,
};
use v8::{Local, Name};

#[rustfmt::skip]
const NL_GETTERS: &[&str] = &[
    "nodeType", "nodeName", "parentNode", "parentElement", "firstChild", "lastChild",
    "previousSibling", "nextSibling", "childNodes", "ownerDocument", "isConnected",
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

/// Slot data layout for each lifted Node member:
/// `[base_entry, fn_table, fast_cache, node_proto, overflow_priv_key_str]`
/// where `base_entry` and cached values are:
/// - `i32` (`1..=13`): direct Rust fast-path tag into `domcore_node_d2::exec_node_getter_fast`
/// - `v8::Function`: callable override/base JS/native function
/// - `false`: override descriptor had no callable function for this slot (no-op)
#[inline(never)]
pub(crate) fn nl_resolve_entry_slow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Array>,
    fast_cache: Local<'_, v8::Map>,
    proto: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    const NL_FAST_CACHE_CAP: usize = 256;
    let np = data.get_index(scope, 3)?;
    let top_ctx = as_obj(np).and_then(|o| o.get_creation_context(scope));
    let is_foreign_proto = |sc: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>| -> bool {
        as_obj(v)
            .and_then(|o| o.get_creation_context(sc))
            .zip(top_ctx)
            .is_some_and(|(vc, tc)| vc != tc)
    };
    let is_child_proto = is_foreign_proto(scope, proto)
        || crate::webidl::iframe::iframe_proto::host_proto_of(scope, proto).is_some();
    let use_overflow = is_child_proto || fast_cache.size() >= NL_FAST_CACHE_CAP;
    if use_overflow
        && let (Some(po), Some(ks)) = (
            as_obj(proto),
            data.get_index(scope, 4)
                .and_then(|v| Local::<v8::String>::try_from(v).ok()),
        )
    {
        let pk = v8::Private::for_api(scope, Some(ks));
        if let Some(hit) = po.get_private(scope, pk)
            && !hit.is_undefined()
        {
            return Some(hit);
        }
    }
    let base_entry = data.get_index(scope, 0)?;
    let table = as_map(data.get_index(scope, 1)?)?;
    let mut found: Option<Local<v8::Value>> = None;
    let mut saw_child_proto = is_child_proto;
    let mut cur = Some(proto);
    while let Some(p) = cur {
        if p.is_null() || crate::webidl::iframe::iframe_proto::proto_matches(scope, p, np) {
            break;
        }
        if !saw_child_proto && is_foreign_proto(scope, p) {
            saw_child_proto = true;
        }
        if let Some(entry) = table.get(scope, p)
            && !entry.is_undefined()
        {
            found = Some(entry);
            break;
        }
        if let Some(hp) = crate::webidl::iframe::iframe_proto::host_proto_of(scope, p) {
            saw_child_proto = true;
            if let Some(entry) = table.get(scope, hp.into())
                && !entry.is_undefined()
            {
                found = Some(entry);
                break;
            }
        }
        let Some(po) = as_obj(p) else {
            break;
        };
        if po.is_proxy() {
            break;
        }
        cur = po.get_prototype(scope);
    }
    let resolved = found.unwrap_or(base_entry);
    if use_overflow || saw_child_proto {
        if let (Some(po), Some(ks)) = (
            as_obj(proto),
            data.get_index(scope, 4)
                .and_then(|v| Local::<v8::String>::try_from(v).ok()),
        ) {
            let pk = v8::Private::for_api(scope, Some(ks));
            let _ = po.set_private(scope, pk, resolved);
        }
    } else {
        let _ = fast_cache.set(scope, proto, resolved);
    }
    Some(resolved)
}

#[inline]
pub(crate) fn read_nl_slot<'s>(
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
        match crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this) {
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
    if let Some(hit) = fast_cache.get(scope, proto)
        && !hit.is_undefined()
    {
        return Some(hit);
    }
    nl_resolve_entry_slow(scope, data, fast_cache, proto)
}

/// Zero-`CallbackScope`, zero-TLS fast path for `cb_nodelevel_get`:
/// handles `nodeType`, `nodeValue` (null on Element), null relational links
/// (`parentNode`, `parentElement`, `firstChild`, `lastChild`, `nextSibling`,
/// `previousSibling`), empty `textContent`, and `isConnected` directly via
/// `IsolateFastPtrs`.
#[inline]
fn try_nodelevel_get_zero_tls(
    iso: &v8::Isolate,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let data_v = args.data();
    if !data_v.is_int32() {
        return false;
    }
    // SAFETY: `data_v.is_int32()` verified directly above.
    let tag = unsafe { Local::<v8::Int32>::cast_unchecked(data_v) }.value() >> 20;
    if tag <= 0 {
        return false;
    }
    // fast-path: non-packed / proxy / non-primitive-result receivers return false so slow runs.
    let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(args.this()) else {
        return false;
    };
    let is_elem = (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0;
    let is_tc =
        (brand & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT)) != 0
            && (brand & crate::dom_wrapper::DOM_BRAND_CDATA) == 0;
    if !is_elem && !is_tc {
        return false;
    }
    match tag {
        1 => {
            let nt = crate::dom_wrapper::dom_brand_to_node_type(brand);
            if nt != 0 {
                rv.set_int32(nt);
                return true;
            }
            false
        }
        4 if nid >= 0 => {
            if let Some(res) =
                crate::webidl::dom::domcore_node::nl_fast::try_is_connected_iso_fast(iso, nid)
            {
                rv.set_bool(res);
                return true;
            }
            false
        }
        5 => crate::webidl::dom::domcore_node::nl_fast::try_nl_rel_null_zero_tls_nid(
            iso, nid, brand, 4, rv,
        ),
        6 => {
            if nid < 0 {
                return false;
            }
            let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(iso) else {
                return false;
            };
            let rp = fp.realm_state.get();
            if rp.is_null() {
                return false;
            }
            // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
            let st = unsafe { &*rp };
            let Ok(dom_g) = st.dom_tree.try_borrow() else {
                return false;
            };
            let Some(dom) = dom_g.as_ref() else {
                return false;
            };
            let view = dom.read_view();
            let Some(node) = view.get(diting_dom::NodeId::new(nid as u32)) else {
                return false;
            };
            let parent_is_not_elem = match node.parent {
                None => true,
                Some(pid) => view.get(pid).is_none_or(|p| !p.is_element()),
            };
            if parent_is_not_elem {
                rv.set_null();
                return true;
            }
            false
        }
        8 => crate::webidl::dom::domcore_node::nl_fast::try_nl_rel_null_zero_tls_nid(
            iso, nid, brand, 0, rv,
        ),
        9 => crate::webidl::dom::domcore_node::nl_fast::try_nl_rel_null_zero_tls_nid(
            iso, nid, brand, 1, rv,
        ),
        10 => crate::webidl::dom::domcore_node::nl_fast::try_nl_rel_null_zero_tls_nid(
            iso, nid, brand, 2, rv,
        ),
        11 => crate::webidl::dom::domcore_node::nl_fast::try_nl_rel_null_zero_tls_nid(
            iso, nid, brand, 3, rv,
        ),
        12 => crate::webidl::dom::domcore_node::nl_fast::try_nl_text_empty_zero_tls_nid(
            iso, nid, brand, rv,
        ),
        13 => {
            if is_elem {
                rv.set_null();
                return true;
            }
            crate::webidl::dom::domcore_node::nl_fast::try_nl_text_empty_zero_tls_nid(
                iso, nid, brand, rv,
            )
        }
        _ => false,
    }
}

crate::webidl::core::v8_util::webidl_fast_cb!(pub(super) fn cb_nodelevel_get(
    fast(iso, args, mut rv) {
        try_nodelevel_get_zero_tls(iso, &args, &mut rv)
    }
    slow(scope, args, mut rv) {
        let this = args.this();
        let data_v = args.data();
        if data_v.is_int32() {
            // SAFETY: `data_v.is_int32()` verified directly above (avoids V8
            // `GetCurrentContext` + `ToInt32` inside `Value::int32_value`).
            let packed = unsafe { Local::<v8::Int32>::cast_unchecked(data_v) }.value();
            let tag = packed >> 20;
            if tag > 0
                // fast-path: non-packed/proxy receivers fall through to `dom_node_nid_and_brand`.
                && let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
                    .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, this))
            {
                if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
                    if tag == 1 {
                        rv.set_int32(1);
                        return;
                    }
                    crate::webidl::dom::domcore_node::exec_node_getter_fast_lazy(
                        scope, this, nid, brand, tag, &mut rv,
                    );
                    return;
                }
                // Text (excluding CDATASection) and Comment do not override `nodeValue`,
                // `parentNode`, `parentElement`, `firstChild`, `lastChild`, `nextSibling`,
                // `previousSibling`, or `textContent` on their prototypes.
                if (brand
                    & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT))
                    != 0
                    && (brand & crate::dom_wrapper::DOM_BRAND_CDATA) == 0
                    && matches!(tag, 1 | 3 | 5 | 6 | 8..=13)
                {
                    crate::webidl::dom::domcore_node::exec_node_getter_fast_lazy(
                        scope, this, nid, brand, tag, &mut rv,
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
                crate::webidl::dom::domcore_node::exec_node_getter_fast(
                    scope, global, this, tag, &mut rv,
                );
            }
            return;
        }
        if let Some(gf) = as_fn(entry) {
            rv_opt(&mut rv, gf.call(scope, this.into(), &[]));
        }
    }
));

pub(crate) fn nodelevel_set_from_data(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    data_v: Local<'_, v8::Value>,
    val: Local<'_, v8::Value>,
) {
    if data_v.is_int32()
        && let Some(packed) = data_v.int32_value(scope)
    {
        let tag = packed >> 20;
        if tag > 0
            && let Some(brand) = crate::dom_wrapper::dom_node_brand(scope, this)
        {
            if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0 {
                if tag == 15 {
                    crate::webidl::dom::domcore_node::node_text_content_set_impl(scope, this, val);
                }
                return;
            }
            if (brand
                & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT))
                != 0
                && (brand & crate::dom_wrapper::DOM_BRAND_CDATA) == 0
            {
                match tag {
                    15 => {
                        crate::webidl::dom::domcore_node::node_text_content_set_impl(
                            scope, this, val,
                        );
                        return;
                    }
                    16 => {
                        crate::webidl::dom::domcore_node::node_value_set_impl(scope, this, val);
                        return;
                    }
                    _ => {}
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
                crate::webidl::dom::domcore_node::node_text_content_set_impl(scope, this, val);
            }
            Some(16) => {
                crate::webidl::dom::domcore_node::node_value_set_impl(scope, this, val);
            }
            _ => {}
        }
        return;
    }
    if let Some(sf) = as_fn(entry) {
        let _ = sf.call(scope, this.into(), &[val]);
    }
}

/// Zero-`CallbackScope`, zero-TLS fast path for `cb_nodelevel_set`:
/// handles `nodeValue = val` on Element (spec no-op) and plain ASCII / empty
/// `textContent = val` on non-script/style/textarea Elements directly via
/// `IsolateFastPtrs` when no detached live wrappers need GC demotion.
#[inline]
fn try_nodelevel_set_zero_tls(iso: &v8::Isolate, args: &v8::FunctionCallbackArguments<'_>) -> bool {
    let data_v = args.data();
    if !data_v.is_int32() {
        return false;
    }
    // SAFETY: `data_v.is_int32()` verified directly above.
    let tag = unsafe { Local::<v8::Int32>::cast_unchecked(data_v) }.value() >> 20;
    if tag <= 0 {
        return false;
    }
    let this = args.this();
    // fast-path: non-packed / proxy / non-element receivers return false so slow runs.
    let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        return false;
    }
    if tag == 16 {
        // Setting `Element.prototype.nodeValue` is a spec no-op.
        return true;
    }
    if tag != 15 {
        return false;
    }
    let tid = crate::dom_wrapper::dom_brand_tag_id(brand);
    if tid == crate::dom_wrapper::HTML_TAG_SCRIPT
        || tid == crate::dom_wrapper::HTML_TAG_STYLE
        || tid == crate::dom_wrapper::HTML_TAG_TEXTAREA
    {
        return false;
    }
    let val = args.get(0);
    let mut small = [0u8; 256];
    let mut ibuf = [0u8; 16];
    let text_str: &str = if val.is_null_or_undefined() {
        ""
    } else if let Ok(s) = Local::<v8::String>::try_from(val) {
        let len = s.length();
        if len == 0 {
            ""
        } else if !s.is_onebyte() || len > small.len() {
            return false;
        } else {
            let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(iso, s, &mut small) else {
                return false;
            };
            a
        }
    } else if let Ok(iv) = Local::<v8::Int32>::try_from(val) {
        crate::dom_core::mutate::fmt_i32_ascii(iv.value(), &mut ibuf)
    } else {
        return false;
    };
    let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(iso) else {
        return false;
    };
    let rp = fp.realm_state.get();
    if rp.is_null() {
        return false;
    }
    // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
    let st = unsafe { &*rp };
    let Ok(dom_g) = st.dom_tree.try_borrow() else {
        return false;
    };
    let Some(dom) = dom_g.as_ref() else {
        return false;
    };
    if tid == 0
        && dom.with_node(diting_dom::NodeId::new(nid as u32), |n| {
            matches!(
                &n.data,
                diting_dom::NodeData::Element { name, .. }
                    if !name.local.as_str().eq_ignore_ascii_case("script")
                        && !name.local.as_str().eq_ignore_ascii_case("style")
                        && !name.local.as_str().eq_ignore_ascii_case("textarea")
            )
        }) != Some(true)
    {
        return false;
    }
    let core_g = st.dom_core.borrow();
    let wrappers_g = st.dom_wrappers.borrow();
    let host_g = st.layout_host.borrow();
    let mut detached = Vec::new();
    let (ok, _) = crate::webidl::dom::domcore_node::try_set_element_text_or_noop(
        core_g.as_ref(),
        dom,
        host_g.as_deref(),
        nid,
        tid,
        text_str,
        &|cid| wrappers_g.is_live_ref(cid),
        false,
        &mut detached,
    );
    ok
}

crate::webidl::core::v8_util::webidl_fast_cb!(pub(super) fn cb_nodelevel_set(
    fast(iso, args) {
        try_nodelevel_set_zero_tls(iso, &args)
    }
    slow(scope, args) {
        nodelevel_set_from_data(scope, args.this(), args.data(), args.get(0));
    }
));

webidl_cb!(pub(super) fn cb_nodelevel_method(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let data_v = args.data();
    if data_v.is_int32()
        && let Some(packed) = data_v.int32_value(scope) {
            let tag = packed >> 20;
            if tag == 14
                && crate::dom_wrapper::dom_node_brand(scope, this)
                    .is_some_and(|b| (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0)
            {
                let global = scope.get_current_context().global(scope);
                crate::webidl::dom::domcore_node::exec_node_method_fast(
                    scope, global, this, tag, &mut rv,
                );
                return None;
            }
        }
    let global = scope.get_current_context().global(scope);
    let data = read_nl_slot(scope, global, data_v)?;
    let entry = nl_resolve_entry(scope, data, this)?;
    if entry.is_int32() {
        if let Some(tag) = entry.int32_value(scope) {
            crate::webidl::dom::domcore_node::exec_node_method_fast(scope, global, this, tag, &mut rv);
        }
        return None;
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
        rv_opt(&mut rv, res);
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
    if allow_tag && let Some(fo) = as_obj(fv) {
        let pk = crate::webidl::dom::domcore_node::nl_tag_priv_key(scope);
        if let Some(tv) = fo.get_private(scope, pk).filter(|v| v.is_int32()) {
            return tv;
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
    overflow_key: &str,
    const_nt_map: Option<Local<'_, v8::Map>>,
) -> Option<Local<'s, v8::Value>> {
    let fast_cache = v8::Map::new(scope);
    let ov_key = v8::String::new_from_one_byte(
        scope,
        overflow_key.as_bytes(),
        v8::NewStringType::Internalized,
    )?;
    let arr = v8::Array::new(scope, if const_nt_map.is_some() { 6 } else { 5 });
    arr.set_index(scope, 0, base_entry);
    arr.set_index(scope, 1, fn_table.into());
    arr.set_index(scope, 2, fast_cache.into());
    arr.set_index(scope, 3, np.into());
    arr.set_index(scope, 4, ov_key.into());
    if let Some(m) = const_nt_map {
        arr.set_index(scope, 5, m.into());
    }
    let slot = alloc_patch_slot(scope, global, arr.into());
    if base_entry.is_int32()
        && let (Some(tag), Some(slot_idx)) =
            (base_entry.int32_value(scope), slot.int32_value(scope))
        && (1..=31).contains(&tag)
        && (0..=0xF_FFFF).contains(&slot_idx)
    {
        return Some(v8::Integer::new(scope, (tag << 20) | slot_idx).into());
    }
    Some(slot)
}

pub(super) fn install_owner_docs_hook_and_nodelevel(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    h: &ObjHelpers<'_>,
) {
    crate::webidl::dom::domcore_node::init_foreign_doc_state(scope, global);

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
        let const_nt_map = (name == "nodeType").then(|| v8::Map::new(scope));
        for &sub in NL_SUBCLASSES {
            let Some((_, sub_proto)) = get_proto(scope, global, sub) else {
                continue;
            };
            if let Some(d) = get_own_desc(scope, h, sub_proto, k) {
                let pe = nl_extract_entry(scope, d, primary_field, false);
                let _ = primary_table.set(scope, sub_proto.into(), pe);
                if let Some(nt_map) = const_nt_map {
                    let nt_const: i32 = match sub {
                        "Attr" => 2,
                        "Text" => 3,
                        "CDATASection" => 4,
                        "ProcessingInstruction" => 7,
                        "Comment" => 8,
                        "Document" => 9,
                        _ => 0,
                    };
                    if nt_const != 0 {
                        let iv: Local<v8::Value> = v8::Integer::new(scope, nt_const).into();
                        let _ = nt_map.set(scope, sub_proto.into(), iv);
                    }
                }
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
        let ov_prim = format!("diting#nl_ov_{name}_{kind}");
        let Some(slot) = nl_build_slot(
            scope,
            global,
            base_primary,
            primary_table,
            np,
            &ov_prim,
            const_nt_map,
        ) else {
            continue;
        };
        let base_tag = base_primary
            .is_int32()
            .then(|| base_primary.int32_value(scope))
            .flatten();
        let specialized_get: Option<RawCb> = match (name, base_tag) {
            ("nodeType", Some(1)) => Some(crate::webidl::dom::domcore_node::cb_nl_node_type_get),
            ("isConnected", Some(4)) => {
                Some(crate::webidl::dom::domcore_node::cb_nl_is_connected_get)
            }
            ("parentNode", Some(5)) => {
                Some(crate::webidl::dom::domcore_node::cb_nl_parent_node_get)
            }
            ("childNodes", Some(7)) => {
                Some(crate::webidl::dom::domcore_node::cb_nl_child_nodes_get)
            }
            ("firstChild", Some(8)) => {
                Some(crate::webidl::dom::domcore_node::cb_nl_first_child_get)
            }
            ("lastChild", Some(9)) => Some(crate::webidl::dom::domcore_node::cb_nl_last_child_get),
            ("nextSibling", Some(10)) => {
                Some(crate::webidl::dom::domcore_node::cb_nl_next_sibling_get)
            }
            ("previousSibling", Some(11)) => {
                Some(crate::webidl::dom::domcore_node::cb_nl_prev_sibling_get)
            }
            ("textContent", Some(12)) => {
                Some(crate::webidl::dom::domcore_node::cb_nl_text_content_get)
            }
            ("nodeValue", Some(13)) => Some(crate::webidl::dom::domcore_node::cb_nl_node_value_get),
            _ => None,
        };
        let get_cb = specialized_get.unwrap_or(cb_nodelevel_get);
        match kind {
            0 => {
                let fast_cf = match (name, base_tag) {
                    ("nodeType", Some(1)) => {
                        Some(&crate::webidl::dom::domcore_elem_fast_api::FAST_NODE_TYPE_GET)
                    }
                    ("isConnected", Some(4)) => {
                        Some(&crate::webidl::dom::domcore_elem_fast_api::FAST_NODE_IS_CONNECTED_GET)
                    }
                    _ => None,
                };
                let gf = if let Some(cf) = fast_cf {
                    crate::webidl::finalize::finalize_window::make_native_fn_fast(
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
                let ov_set = format!("diting#nl_ov_set_{name}");
                let Some(set_slot) = setter_table
                    .and_then(|st| nl_build_slot(scope, global, base_set, st, np, &ov_set, None))
                else {
                    continue;
                };
                let gf = make_native_fn(scope, get_cb, &format!("get {name}"), 0, Some(slot));
                let sf = if name == "nodeValue" && base_set.int32_value(scope) == Some(16) {
                    crate::webidl::finalize::finalize_window::make_native_fn_fast(
                        scope,
                        cb_nodelevel_set,
                        crate::webidl::dom::domcore_elem_fast_api::FAST_NODE_VALUE_SET.as_slice(),
                        "set nodeValue",
                        1,
                        Some(set_slot),
                    )
                } else {
                    make_native_fn(
                        scope,
                        cb_nodelevel_set,
                        &format!("set {name}"),
                        1,
                        Some(set_slot),
                    )
                };
                define_accessor(scope, h, np, k, gf, sf, true, true);
            }
            _ => {
                if name == "hasChildNodes" && base_tag == Some(14) {
                    if let Some(mf) = crate::webidl::finalize::finalize_window::make_native_fn_fast(
                        scope,
                        cb_nodelevel_method,
                        crate::webidl::dom::domcore_elem_fast_api::FAST_NODE_HAS_CHILD_NODES
                            .as_slice(),
                        name,
                        0,
                        Some(slot),
                    ) {
                        let mut desc =
                            v8::PropertyDescriptor::new_from_value_writable(mf.into(), true);
                        desc.set_enumerable(true);
                        desc.set_configurable(true);
                        let _ = np.define_property(scope, k, &desc);
                    }
                } else {
                    define_method_on(scope, np, name, 0, cb_nodelevel_method, Some(slot));
                }
            }
        }
    }
}
