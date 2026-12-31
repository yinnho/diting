//! Wave 12C Pure-Native V8 158 Fast APIs (100% lazy-deopt safe):
//! - `Element.prototype.matches(selector)` (`FAST_EL_MATCHES`, `Bool` — pure-native!)
//! - `Node.prototype.contains(other)` (`FAST_NODE_CONTAINS`, `Bool` — pure-native!)
//! - `Element.prototype.hasAttribute(name)` (`FAST_EL_HAS_ATTR`, `Bool` — pure-native!)
//! - `Element.prototype.hasAttributes()` (`FAST_EL_HAS_ATTRS`, `Bool` — pure-native!)
//! - `DOMTokenList.prototype.contains(token)` (`FAST_DTL_CONTAINS`, `Bool` — pure-native!)
//! - `DOMRectReadOnly.prototype.{x,y,width,height,top,right,bottom,left}` &
//!   `DOMRect.prototype.{x,y,width,height}` (`Float64` — pure-native!)
//! - `Element.prototype.scrollTop` / `scrollLeft` setters, `scrollTo(x, y)` /
//!   `scroll(x, y)`, and `scrollBy(x, y)` (`Void` — 100% lazy-deopt safe!)

use std::borrow::Cow;
use std::mem::MaybeUninit;

use diting_dom::NodeId;
use v8::{Local, Name, PropertyDescriptor};

use super::copy_one_byte_off_heap;
use super::extra::own_data_prop_pure;
use crate::dom_wrapper::{
    DOM_BRAND_ELEMENT, DOM_BRAND_HTML, DOM_BRAND_MATHML, DOM_BRAND_SVG, dom_node_brand,
    dom_node_nid, dom_node_nid_and_brand, dom_node_nid_and_brand_fast, has_membrane_objects,
    v8_str_ascii_fast, with_fast_dom_tree, with_fast_dom_tree_iso,
};
use crate::native::builtin_registry::{BRAND_DOM_EXCEPTION, BRAND_RECT, BRAND_RECT_RO};
use crate::webidl::core::dispatch::{unwrap_membrane_only, unwrap_platform_proxy};
use crate::webidl::core::v8_util::{as_obj, istr, owner_doc_get, priv_get_fn, priv_set, webidl_cb};
use crate::webidl::fetch::blob_form::{call_method, get_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, make_native_fn, make_native_fn_fast,
    push_fast_cfunc_refs,
};

#[cfg(test)]
pub(crate) static FAST_HIT_COUNTS: [std::sync::atomic::AtomicUsize; 10] = [
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
];

#[cfg(test)]
pub(crate) fn dtl_contains_fast_hits() -> usize {
    FAST_HIT_COUNTS[4].load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn reset_dtl_contains_fast_hits() {
    FAST_HIT_COUNTS[4].store(0, std::sync::atomic::Ordering::Relaxed);
}

#[inline(always)]
fn bump_fast_hit(idx: usize) {
    #[cfg(test)]
    FAST_HIT_COUNTS[idx].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(test))]
    let _ = idx;
}

const PRIV_DOM_EXC_ALLOC: &[u8] = b"diting#g:domExcAlloc";

#[inline]
pub(super) fn throw_type_pure(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let m = v8_str(scope, msg);
    let err = v8::Exception::type_error(scope, m);
    scope.throw_exception(err);
}

#[inline]
fn decode_one_byte_cow(stable: &[u8]) -> Cow<'_, str> {
    if stable.is_ascii() {
        // SAFETY: ASCII is valid UTF-8.
        return Cow::Borrowed(unsafe { std::str::from_utf8_unchecked(stable) });
    }
    let mut s = String::with_capacity(stable.len() + 16);
    for &b in stable {
        s.push(b as char);
    }
    Cow::Owned(s)
}

/// Cache a pure-C++ 4-field `DOMException` allocator on `global` at boot time
/// (when `DOMException` is pristine) so non-Void Fast APIs can throw authentic
/// `DOMException` instances (`SyntaxError`, etc.) with ZERO user JS execution.
pub(crate) fn install_dom_exc_alloc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if priv_get_fn(scope, global, PRIV_DOM_EXC_ALLOC).is_some() {
        return;
    }
    let Some(de_ctor) = get_prop(scope, global, "DOMException").and_then(as_obj) else {
        return;
    };
    let pk = istr(scope, b"prototype");
    let Some(proto) = de_ctor.get(scope, pk.into()).and_then(as_obj) else {
        return;
    };
    let safe_fields = crate::webidl::core::install::safe_non_packed_field_count(4);
    let tmpl =
        v8::FunctionTemplate::builder_raw(crate::webidl::core::v8_util::cb_noop).build(scope);
    let cn = istr(scope, b"DOMException");
    tmpl.set_class_name(cn);
    tmpl.instance_template(scope)
        .set_internal_field_count(safe_fields);
    if let Some(f) = tmpl.get_function(scope) {
        let _ = f.set(scope, pk.into(), proto.into());
        priv_set(scope, global, PRIV_DOM_EXC_ALLOC, f.into());
    }
}

/// Throw a genuine `DOMException(msg, name)` without ever calling user JS or
/// reading author-mutable `globalThis.DOMException`. Returns `true` if the
/// cached C++ allocator threw an authentic `DOMException`.
#[inline]
pub(crate) fn try_throw_dom_exc_pure(
    scope: &mut v8::PinScope<'_, '_>,
    msg: &str,
    name: &str,
) -> bool {
    let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let alloc_fn = priv_get_fn(scope, top_g, PRIV_DOM_EXC_ALLOC);
    if let Some(alloc_fn) = alloc_fn
        && let Some(obj) = alloc_fn.new_instance(scope, &[])
    {
        let brand = v8::Integer::new(scope, i32::from(BRAND_DOM_EXCEPTION));
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        obj.set_internal_field(0, brand.into());
        obj.set_internal_field(1, mv.into());
        obj.set_internal_field(2, nv.into());
        scope.throw_exception(obj.into());
        return true;
    }
    false
}

/// Throw a genuine `DOMException(msg, name)` without ever calling user JS or
/// reading author-mutable `globalThis.DOMException`.
#[inline]
fn throw_dom_exc_pure(scope: &mut v8::PinScope<'_, '_>, msg: &str, name: &str) {
    if try_throw_dom_exc_pure(scope, msg, name) {
        return;
    }
    let m = v8_str(scope, &format!("{name}: {msg}"));
    let err = if name == "SyntaxError" {
        v8::Exception::syntax_error(scope, m)
    } else {
        v8::Exception::error(scope, m)
    };
    scope.throw_exception(err);
}

#[inline]
fn define_fast_method(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    name: &str,
    len: i32,
    slow: RawCb,
    fast: &'static SyncCFunction,
) {
    if let Some(f) = make_native_fn_fast(scope, slow, fast.as_slice(), name, len, None) {
        let mut desc = PropertyDescriptor::new_from_value_writable(f.into(), true);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<Name> = v8_str(scope, name).into();
        let _ = proto.define_property(scope, k, &desc);
    }
}

// ---------------------------------------------------------------------------
// 1. Element.prototype.matches(selector) (`FAST_EL_MATCHES` — `Type::Bool`)
//    CRITICAL V8 158 INVARIANT: ZERO user JS on EVERY path (including slow)!
// ---------------------------------------------------------------------------

#[inline]
fn pure_iframe_target_match(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    nid: i32,
) -> Option<bool> {
    let od = own_data_prop_pure(scope, target, b"_ownerDoc")
        .and_then(as_obj)
        .or_else(|| owner_doc_get(scope, target.into()).and_then(as_obj))?;
    let root = own_data_prop_pure(scope, od, b"_root").and_then(as_obj)?;
    let url_s = own_data_prop_pure(scope, od, b"_url")
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .map(|s| s.to_rust_string_lossy(scope))?;
    let (_, frag) = url_s.split_once('#')?;
    if frag.is_empty() {
        return Some(false);
    }
    let decoded = diting_dom::data_url::percent_decode_utf8(frag);
    if decoded.is_empty() {
        return Some(false);
    }
    let root_nid = dom_node_nid(scope, root).filter(|&n| n >= 0)?;
    let hit = with_fast_dom_tree(scope, |h| {
        let rid = NodeId::new(root_nid as u32);
        let tid = NodeId::new(nid as u32);
        let root_has =
            h.0.with_node(rid, |n| n.get_attribute("id") == Some(decoded.as_str()))
                .unwrap_or(false);
        if root_has {
            return rid == tid;
        }
        h.0.get_descendant_by_id_within(rid, &decoded) == Some(tid)
    })
    .unwrap_or(false);
    Some(hit)
}

#[inline]
fn eval_matches_pure_in_scope(scope: &mut v8::PinScope<'_, '_>, nid: i32, sel: &str) -> bool {
    if let Some(hit) = super::super::domcore_query_fast::matches_fast_in_scope(scope, nid, sel) {
        return hit;
    }
    let Some(res) = with_fast_dom_tree(scope, |h| h.matches_selector(nid, sel))
        .or_else(|| crate::dom_direct::with_dom_tree_ref(scope, |h| h.matches_selector(nid, sel)))
    else {
        return false;
    };
    match res {
        Ok(m) => m,
        Err(msg) => {
            throw_dom_exc_pure(scope, &msg, "SyntaxError");
            false
        }
    }
}

#[inline(never)]
fn fast_el_matches_slow(
    recv: Local<v8::Value>,
    bytes: &[u8],
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> bool {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
    let sel = decode_one_byte_cow(stable);
    v8::callback_scope!(unsafe scope, opts);
    let Ok(recv_obj) = Local::<v8::Object>::try_from(recv) else {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    };
    let Some((nid, brand)) = dom_node_nid_and_brand(scope, recv_obj) else {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    };
    if (brand & DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    }
    let target = unwrap_platform_proxy(scope, recv_obj).unwrap_or(recv_obj);
    if sel.as_bytes().contains(&b':') {
        let st = sel.trim();
        if st == ":root"
            && own_data_prop_pure(scope, target, b"_isIframeDocRoot").is_some_and(|v| v.is_true())
        {
            return true;
        }
        if st == ":target"
            && let Some(m) = pure_iframe_target_match(scope, target, nid)
        {
            return m;
        }
        if sel.contains(":popover-open") {
            let showing = own_data_prop_pure(scope, target, b"_popoverState")
                .and_then(|v| Local::<v8::String>::try_from(v).ok())
                .is_some_and(|s| {
                    let mut b = [0u8; 16];
                    v8_str_ascii_fast(scope, s, &mut b) == Some("showing")
                });
            let rest = sel.replace(":popover-open", "");
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                return showing;
            }
            let r = eval_matches_pure_in_scope(scope, nid, trimmed);
            return showing && r;
        }
    }
    eval_matches_pure_in_scope(scope, nid, &sel)
}

unsafe extern "C" fn fast_el_matches(
    recv: Local<v8::Value>,
    sel: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    bump_fast_hit(0);
    diting_runtime::op_reg::guard_v8_boundary(false, || {
        let (bytes, opts) = unsafe { ((&*sel).as_bytes(), &*options) };
        // fast-path: non-packed / proxy / pseudo / complex selectors fall back to `fast_el_matches_slow`.
        if let Ok(recv_obj) = Local::<v8::Object>::try_from(recv)
            && let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv_obj)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && bytes.is_ascii()
            && !bytes.contains(&b':')
        {
            // SAFETY: checked `bytes.is_ascii()` above.
            let sel_str = unsafe { std::str::from_utf8_unchecked(bytes) };
            let isolate = unsafe { opts.isolate_unchecked() };
            if let Some(hit) = with_fast_dom_tree_iso(isolate, |h| {
                super::super::domcore_query_fast::try_matches_selector_fast(
                    h.0,
                    NodeId::new(nid as u32),
                    sel_str,
                )
            })
            .flatten()
            {
                return hit;
            }
        }
        fast_el_matches_slow(recv, bytes, opts)
    })
}

define_fast_cfunc!(
    pub(crate) static FAST_EL_MATCHES: FAST_EL_MATCHES_INFO =
        fast_el_matches(V8Value, SeqOneByteString, CallbackOptions) -> Bool;
);

// ---------------------------------------------------------------------------
// 2. Node.prototype.contains(other) (`FAST_NODE_CONTAINS` — `Type::Bool`)
//    CRITICAL V8 158 INVARIANT: ZERO user JS on EVERY path (including slow)!
// ---------------------------------------------------------------------------

#[inline(always)]
fn dom_tree_contains_nid(dom: &diting_dom::DomTree, anc_nid: i32, desc_nid: i32) -> bool {
    if anc_nid == desc_nid {
        return true;
    }
    let rv = dom.read_view();
    let stop = NodeId::new(anc_nid as u32);
    let mut cur = NodeId::new(desc_nid as u32);
    for _ in 0..65_536 {
        let Some(p) = rv.get(cur).and_then(|n| n.parent) else {
            return false;
        };
        if p == stop {
            return true;
        }
        if p == cur {
            return false;
        }
        cur = p;
    }
    false
}

#[inline]
pub(super) fn is_pure_iframe_doc(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    // fast-path: user Proxy objects are never platform iframe documents.
    !obj.is_proxy()
        && dom_node_nid(scope, obj).is_none_or(|n| n < 0)
        && (crate::webidl::core::v8_util::priv_has(scope, obj, b"diting#iframeEl")
            || own_data_prop_pure(scope, obj, b"_iframeEl")
                .is_some_and(|v| v.is_object() && !v.is_null()))
}

#[inline]
fn node_contains_slow_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Value>,
    other: Local<'_, v8::Value>,
) -> bool {
    let Ok(raw_this) = Local::<v8::Object>::try_from(recv) else {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    };
    let this = unwrap_membrane_only(scope, raw_this).unwrap_or(raw_this);
    let this_brand = dom_node_brand(scope, this);
    let this_is_idoc = is_pure_iframe_doc(scope, this);
    if this_brand.is_none() && !this_is_idoc {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    }
    if other.is_null_or_undefined() {
        return false;
    }
    let Ok(o_raw) = Local::<v8::Object>::try_from(other) else {
        throw_type_pure(
            scope,
            "Failed to execute 'contains' on 'Node': parameter 1 is not of type 'Node'.",
        );
        return false;
    };
    let o = unwrap_membrane_only(scope, o_raw).unwrap_or(o_raw);
    let o_brand = dom_node_brand(scope, o);
    if o_brand.is_none() && !is_pure_iframe_doc(scope, o) {
        throw_type_pure(
            scope,
            "Failed to execute 'contains' on 'Node': parameter 1 is not of type 'Node'.",
        );
        return false;
    }
    let o_v: Local<v8::Value> = o.into();
    if o_v.strict_equals(this.into()) {
        return true;
    }
    if this_is_idoc {
        if own_data_prop_pure(scope, this, b"_doctype").is_some_and(|d| d.strict_equals(o_v)) {
            return true;
        }
        let Some(root) = own_data_prop_pure(scope, this, b"_root").and_then(as_obj) else {
            return false;
        };
        if root.strict_equals(o_v) {
            return true;
        }
        if let (Some(rn), Some(on)) = (
            dom_node_nid(scope, root).filter(|&n| n >= 0),
            dom_node_nid(scope, o).filter(|&n| n >= 0),
        ) {
            return with_fast_dom_tree(scope, |h| dom_tree_contains_nid(h.0, rn, on))
                .unwrap_or(false);
        }
        return false;
    }
    if let (Some(n1), Some(n2)) = (
        dom_node_nid(scope, this).filter(|&n| n >= 0),
        dom_node_nid(scope, o).filter(|&n| n >= 0),
    ) {
        return with_fast_dom_tree(scope, |h| dom_tree_contains_nid(h.0, n1, n2)).unwrap_or(false);
    }
    false
}

#[inline(never)]
fn fast_node_contains_slow(
    recv: Local<v8::Value>,
    other: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> bool {
    v8::callback_scope!(unsafe scope, opts);
    node_contains_slow_in_scope(scope, recv, other)
}

#[inline]
pub(crate) fn node_contains_cb_inner(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    if args.length() < 1 {
        throw_type_pure(
            scope,
            "Failed to execute 'contains' on 'Node': 1 argument required, but only 0 present.",
        );
        return;
    }
    let recv: Local<v8::Value> = args.this().into();
    let other = args.get(0);
    let res = node_contains_slow_in_scope(scope, recv, other);
    rv.set_bool(res);
}

webidl_cb!(pub(crate) fn cb_node_contains_native(scope, args, mut rv) {
    node_contains_cb_inner(scope, &args, &mut rv);
});

unsafe extern "C" fn fast_node_contains(
    recv: Local<v8::Value>,
    other: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    bump_fast_hit(1);
    diting_runtime::op_reg::guard_v8_boundary(false, || {
        let opts = unsafe { &*options };
        // fast-path: non-packed / proxy / non-Node receivers or args fall back to `fast_node_contains_slow`.
        if let Ok(recv_obj) = Local::<v8::Object>::try_from(recv)
            && let Some((n1, _)) = dom_node_nid_and_brand_fast(recv_obj)
            && n1 >= 0
        {
            if other.is_null_or_undefined() {
                return false;
            }
            if other.strict_equals(recv) {
                return true;
            }
            if let Ok(other_obj) = Local::<v8::Object>::try_from(other)
                && let Some((n2, _)) = dom_node_nid_and_brand_fast(other_obj)
                && n2 >= 0
            {
                if n1 == n2 {
                    return true;
                }
                let isolate = unsafe { opts.isolate_unchecked() };
                if let Some(found) =
                    with_fast_dom_tree_iso(isolate, |h| dom_tree_contains_nid(h.0, n1, n2))
                {
                    return found;
                }
            }
        }
        fast_node_contains_slow(recv, other, opts)
    })
}

define_fast_cfunc!(
    pub(crate) static FAST_NODE_CONTAINS: FAST_NODE_CONTAINS_INFO =
        fast_node_contains(V8Value, V8Value, CallbackOptions) -> Bool;
);

// ---------------------------------------------------------------------------
// 3. Element.prototype.hasAttribute(name) & hasAttributes() (`Type::Bool`)
//    CRITICAL V8 158 INVARIANT: ZERO user JS on EVERY path (including slow)!
// ---------------------------------------------------------------------------

#[inline]
fn has_attr_in_dom(h: crate::dom_direct::DirectDom<'_>, nid: i32, brand: i32, name: &str) -> bool {
    if !name.bytes().any(|b| b.is_ascii_uppercase()) {
        return h.has_attribute(nid, name);
    }
    let is_html = if (brand & DOM_BRAND_HTML) != 0 {
        true
    } else if (brand & (DOM_BRAND_SVG | DOM_BRAND_MATHML)) != 0 {
        false
    } else {
        h.wrap_meta(nid).is_html_ns
    };
    if is_html {
        if name.len() <= 128 && name.is_ascii() {
            let mut lbuf = [0u8; 128];
            for (dst, &src) in lbuf.iter_mut().zip(name.as_bytes()) {
                *dst = src.to_ascii_lowercase();
            }
            // SAFETY: lowercased ASCII is valid UTF-8.
            let lower = unsafe { std::str::from_utf8_unchecked(&lbuf[..name.len()]) };
            h.has_attribute(nid, lower)
        } else {
            h.has_attribute(nid, &name.to_ascii_lowercase())
        }
    } else {
        h.has_attribute(nid, name)
    }
}

#[inline(never)]
fn fast_el_has_attr_slow(
    recv: Local<v8::Value>,
    bytes: &[u8],
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> bool {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
    let name = decode_one_byte_cow(stable);
    v8::callback_scope!(unsafe scope, opts);
    let Ok(recv_obj) = Local::<v8::Object>::try_from(recv) else {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    };
    let Some((nid, brand)) = dom_node_nid_and_brand(scope, recv_obj) else {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    };
    if (brand & DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    }
    with_fast_dom_tree(scope, |h| has_attr_in_dom(h, nid, brand, &name)).unwrap_or(false)
}

unsafe extern "C" fn fast_el_has_attr(
    recv: Local<v8::Value>,
    name: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    bump_fast_hit(2);
    diting_runtime::op_reg::guard_v8_boundary(false, || {
        let (bytes, opts) = unsafe { ((&*name).as_bytes(), &*options) };
        // fast-path: non-packed / proxy / non-ASCII falls back to `fast_el_has_attr_slow`.
        if let Ok(recv_obj) = Local::<v8::Object>::try_from(recv)
            && let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv_obj)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && bytes.is_ascii()
        {
            // SAFETY: checked `bytes.is_ascii()` above.
            let n_s = unsafe { std::str::from_utf8_unchecked(bytes) };
            let isolate = unsafe { opts.isolate_unchecked() };
            if let Some(hit) =
                with_fast_dom_tree_iso(isolate, |h| has_attr_in_dom(h, nid, brand, n_s))
            {
                return hit;
            }
        }
        fast_el_has_attr_slow(recv, bytes, opts)
    })
}

define_fast_cfunc!(
    pub(crate) static FAST_EL_HAS_ATTR: FAST_EL_HAS_ATTR_INFO =
        fast_el_has_attr(V8Value, SeqOneByteString, CallbackOptions) -> Bool;
);

#[inline]
pub(crate) fn el_has_attr_cb_inner(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    if args.length() < 1 {
        throw_type_pure(
            scope,
            "Failed to execute 'hasAttribute' on 'Element': 1 argument required, but only 0 present.",
        );
        return;
    }
    let this = args.this();
    // fast-path: falls back to proxy-aware `dom_node_nid_and_brand`.
    let Some((nid, brand)) =
        dom_node_nid_and_brand_fast(this).or_else(|| dom_node_nid_and_brand(scope, this))
    else {
        throw_type_pure(scope, "Illegal invocation");
        return;
    };
    if (brand & DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        throw_type_pure(scope, "Illegal invocation");
        return;
    }
    let Some(n_js) = super::super::domcore_query_fast::direct::arg_as_v8_string(scope, args.get(0))
    else {
        return;
    };
    let mut sbuf = [0u8; 128];
    let owned: String;
    let name: &str = match v8_str_ascii_fast(scope, n_js, &mut sbuf) {
        Some(a) => a,
        None => {
            owned = n_js.to_rust_string_lossy(scope);
            &owned
        }
    };
    let has = with_fast_dom_tree(scope, |h| has_attr_in_dom(h, nid, brand, name)).unwrap_or(false);
    rv.set_bool(has);
}

webidl_cb!(pub(crate) fn cb_el_has_attr_native(scope, args, mut rv) {
    el_has_attr_cb_inner(scope, &args, &mut rv);
});

#[inline]
pub(crate) fn el_has_attrs_cb_inner(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    let this = args.this();
    // fast-path: falls back to proxy-aware `dom_node_nid_and_brand`.
    let Some((nid, brand)) =
        dom_node_nid_and_brand_fast(this).or_else(|| dom_node_nid_and_brand(scope, this))
    else {
        throw_type_pure(scope, "Illegal invocation");
        return;
    };
    if (brand & DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        throw_type_pure(scope, "Illegal invocation");
        return;
    }
    let has = with_fast_dom_tree(scope, |h| h.attribute_count(nid) > 0).unwrap_or(false);
    rv.set_bool(has);
}

webidl_cb!(pub(crate) fn cb_el_has_attrs_native(scope, args, mut rv) {
    el_has_attrs_cb_inner(scope, &args, &mut rv);
});

#[inline(never)]
fn fast_el_has_attrs_slow(
    recv: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> bool {
    v8::callback_scope!(unsafe scope, opts);
    let Ok(recv_obj) = Local::<v8::Object>::try_from(recv) else {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    };
    let Some((nid, brand)) = dom_node_nid_and_brand(scope, recv_obj) else {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    };
    if (brand & DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    }
    with_fast_dom_tree(scope, |h| h.attribute_count(nid) > 0).unwrap_or(false)
}

unsafe extern "C" fn fast_el_has_attrs(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    bump_fast_hit(3);
    diting_runtime::op_reg::guard_v8_boundary(false, || {
        let opts = unsafe { &*options };
        // fast-path: non-packed / proxy falls back to `fast_el_has_attrs_slow`.
        if let Ok(recv_obj) = Local::<v8::Object>::try_from(recv)
            && let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv_obj)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            if let Some(hit) = with_fast_dom_tree_iso(isolate, |h| h.attribute_count(nid) > 0) {
                return hit;
            }
        }
        fast_el_has_attrs_slow(recv, opts)
    })
}

define_fast_cfunc!(
    pub(crate) static FAST_EL_HAS_ATTRS: FAST_EL_HAS_ATTRS_INFO =
        fast_el_has_attrs(V8Value, CallbackOptions) -> Bool;
);

// ---------------------------------------------------------------------------
// 4. DOMTokenList.prototype.contains(token) (`FAST_DTL_CONTAINS` — `Type::Bool`)
//    CRITICAL V8 158 INVARIANT: ZERO user JS on EVERY path!
// ---------------------------------------------------------------------------

#[inline]
fn is_html_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0C | b'\r')
}

#[inline]
fn raw_attr_contains_token(raw: &str, tok: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && is_html_space(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !is_html_space(bytes[i]) {
            i += 1;
        }
        if start < i && &raw[start..i] == tok {
            return true;
        }
    }
    false
}

#[inline]
fn dtl_contains_nid_pure(scope: &v8::PinScope<'_, '_>, nid: i32, attr: &str, tok: &str) -> bool {
    with_fast_dom_tree(scope, |d| {
        let rv = d.0.read_view();
        let raw = rv
            .get(NodeId::new(nid as u32))
            .and_then(|n| match &n.data {
                diting_dom::NodeData::Element { attrs, .. } => attrs
                    .iter()
                    .find(|a| a.name.ns.is_empty() && &*a.name.local == attr)
                    .map(|a| a.value.as_str()),
                _ => None,
            })
            .unwrap_or("");
        raw_attr_contains_token(raw, tok)
    })
    .unwrap_or(false)
}

#[inline(never)]
fn fast_dtl_contains_slow(
    recv: Local<v8::Value>,
    bytes: &[u8],
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> bool {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
    let tok_s = decode_one_byte_cow(stable);
    v8::callback_scope!(unsafe scope, opts);
    let Ok(recv_obj) = Local::<v8::Object>::try_from(recv) else {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    };
    let Some((meta, _raw)) =
        super::super::dom_tokens_life::resolve_dtl_meta_and_raw(scope, recv_obj)
    else {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    };
    if tok_s.is_empty() || tok_s.bytes().any(is_html_space) {
        return false;
    }
    let Some(nid) = meta.owner_nid else {
        return false;
    };
    if meta.is_class_attr {
        return with_fast_dom_tree(scope, |d| {
            super::super::dom_tokens_life::dtl_raw_attr_contains(d.0, nid, "class", &tok_s)
        })
        .unwrap_or(false);
    }
    let Some(h) = meta.handle else {
        return false;
    };
    let Some(attr) = super::super::dom_tokens_life::with_dtl(scope, h, |s| s.attr.clone()) else {
        throw_type_pure(scope, "Illegal invocation");
        return false;
    };
    with_fast_dom_tree(scope, |d| {
        super::super::dom_tokens_life::dtl_raw_attr_contains(d.0, nid, &attr, &tok_s)
    })
    .unwrap_or(false)
}

unsafe extern "C" fn fast_dtl_contains(
    recv: Local<v8::Value>,
    tok: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    bump_fast_hit(4);
    diting_runtime::op_reg::guard_v8_boundary(false, || {
        let (bytes, opts) = unsafe { ((&*tok).as_bytes(), &*options) };
        // fast-path: non-packed / proxy / non-class / non-ASCII falls back to `fast_dtl_contains_slow`.
        if let Ok(recv_obj) = Local::<v8::Object>::try_from(recv)
            && let Some(meta) = super::super::dom_tokens_life::read_dtl_meta_fast(recv_obj)
            && bytes.is_ascii()
        {
            if bytes.is_empty() || bytes.iter().any(|&b| is_html_space(b)) {
                return false;
            }
            if meta.is_class_attr
                && let Some(nid) = meta.owner_nid
            {
                // SAFETY: checked `bytes.is_ascii()` above.
                let tok_s = unsafe { std::str::from_utf8_unchecked(bytes) };
                let isolate = unsafe { opts.isolate_unchecked() };
                if let Some(hit) = with_fast_dom_tree_iso(isolate, |d| {
                    super::super::dom_tokens_life::dtl_raw_attr_contains(d.0, nid, "class", tok_s)
                }) {
                    return hit;
                }
            }
        }
        fast_dtl_contains_slow(recv, bytes, opts)
    })
}

define_fast_cfunc!(
    pub(crate) static FAST_DTL_CONTAINS: FAST_DTL_CONTAINS_INFO =
        fast_dtl_contains(V8Value, SeqOneByteString, CallbackOptions) -> Bool;
);

#[inline]
pub(crate) fn dtl_contains_cb_inner(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "DOMTokenList",
        "contains",
    ) {
        return;
    }
    let Some((meta, raw)) =
        super::super::dom_tokens_life::resolve_dtl_meta_and_raw(scope, args.this())
    else {
        throw_type_pure(scope, "Illegal invocation");
        return;
    };
    let attr: Cow<'static, str> = if meta.is_class_attr {
        Cow::Borrowed("class")
    } else if let Some(h) = meta.handle
        && let Some(a) = super::super::dom_tokens_life::with_dtl(scope, h, |s| s.attr.clone())
    {
        Cow::Owned(a)
    } else {
        throw_type_pure(scope, "Illegal invocation");
        return;
    };
    let Some(ts) = Local::<v8::String>::try_from(args.get(0))
        .ok()
        .or_else(|| args.get(0).to_string(scope))
    else {
        return;
    };
    let mut ascii_buf = [0u8; 128];
    let mut cow_buf = [MaybeUninit::<u8>::uninit(); 128];
    let tok = if let Some(a) = v8_str_ascii_fast(scope, ts, &mut ascii_buf) {
        Cow::Borrowed(a)
    } else {
        ts.to_rust_cow_lossy(scope, &mut cow_buf)
    };
    if tok.is_empty() || tok.bytes().any(is_html_space) {
        rv.set_bool(false);
        return;
    }
    if let Some(nid) = meta.owner_nid {
        rv.set_bool(dtl_contains_nid_pure(scope, nid, &attr, &tok));
        return;
    }
    let Some(el) = super::super::dom_tokens_life::read_dtl_owner_fast(scope, raw) else {
        rv.set_bool(false);
        return;
    };
    let attr_v = v8_str(scope, &attr);
    let raw_s = call_method(scope, el, "getAttribute", &[attr_v.into()])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    rv.set_bool(raw_attr_contains_token(&raw_s, &tok));
}

webidl_cb!(pub(crate) fn cb_dtl_contains_native(scope, args, mut rv) {
    dtl_contains_cb_inner(scope, &args, &mut rv);
});

// ---------------------------------------------------------------------------
// 5. DOMRectReadOnly & DOMRect Getters (`Type::Float64` — 100% pure-native!)
// ---------------------------------------------------------------------------

#[inline]
fn rect_fmin(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

#[inline]
fn rect_fmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

#[inline]
fn rect_slot_f64(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, idx: usize) -> f64 {
    obj.get_internal_field(scope, idx)
        .and_then(|d| Local::<v8::Value>::try_from(d).ok())
        .and_then(|v| Local::<v8::Number>::try_from(v).ok())
        .map(|n| n.value())
        .unwrap_or(0.0)
}

/// Pure-native zero-`Vec`-alloc reader for `DOMRectReadOnly` / `DOMRect`
/// internal fields (brand in slot 0; `x, y, width, height` `v8::Number`s in
/// slots 1..=4). Returns `None` after throwing `TypeError("Illegal invocation")`.
#[inline]
fn read_domrect_field_pure(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Value>,
    min_brand: u16,
    max_brand: u16,
    mode: u8,
) -> Option<f64> {
    let Ok(obj) = Local::<v8::Object>::try_from(recv) else {
        throw_type_pure(scope, "Illegal invocation");
        return None;
    };
    let target = if obj.internal_field_count() == 5 && !has_membrane_objects(scope) {
        obj
    } else {
        let Some(u) = unwrap_platform_proxy(scope, obj) else {
            throw_type_pure(scope, "Illegal invocation");
            return None;
        };
        if u.internal_field_count() != 5 {
            throw_type_pure(scope, "Illegal invocation");
            return None;
        }
        u
    };
    let Some(brand) = target
        .get_internal_field(scope, 0)
        .and_then(|d| Local::<v8::Value>::try_from(d).ok())
        .and_then(|v| Local::<v8::Int32>::try_from(v).ok())
        .map(|i| i.value())
    else {
        throw_type_pure(scope, "Illegal invocation");
        return None;
    };
    if brand < i32::from(min_brand) || brand > i32::from(max_brand) {
        throw_type_pure(scope, "Illegal invocation");
        return None;
    }
    let val = match mode {
        0 => rect_slot_f64(scope, target, 1),
        1 => rect_slot_f64(scope, target, 2),
        2 => rect_slot_f64(scope, target, 3),
        3 => rect_slot_f64(scope, target, 4),
        4 => {
            let y = rect_slot_f64(scope, target, 2);
            let h = rect_slot_f64(scope, target, 4);
            rect_fmin(y, y + h)
        }
        5 => {
            let x = rect_slot_f64(scope, target, 1);
            let w = rect_slot_f64(scope, target, 3);
            rect_fmax(x, x + w)
        }
        6 => {
            let y = rect_slot_f64(scope, target, 2);
            let h = rect_slot_f64(scope, target, 4);
            rect_fmax(y, y + h)
        }
        _ => {
            let x = rect_slot_f64(scope, target, 1);
            let w = rect_slot_f64(scope, target, 3);
            rect_fmin(x, x + w)
        }
    };
    Some(val)
}

#[inline]
fn fast_domrect_get_common(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
    min_brand: u16,
    max_brand: u16,
    mode: u8,
) -> f64 {
    bump_fast_hit(5);
    diting_runtime::op_reg::guard_v8_boundary(0.0, || {
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        read_domrect_field_pure(scope, recv, min_brand, max_brand, mode).unwrap_or(0.0)
    })
}

static INFO_DOMRECT_F64_GET: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Float64.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

macro_rules! def_fast_domrect_get {
    ($($fn_name:ident => $stat_name:ident ($min_b:expr, $max_b:expr, $mode:expr)),* $(,)?) => {
        $(
            unsafe extern "C" fn $fn_name(
                recv: Local<v8::Value>,
                options: *mut v8::fast_api::FastApiCallbackOptions,
            ) -> f64 {
                fast_domrect_get_common(recv, options, $min_b, $max_b, $mode)
            }
            pub(crate) static $stat_name: SyncCFunction =
                SyncCFunction::new($fn_name as *const std::ffi::c_void, &INFO_DOMRECT_F64_GET);
        )*
    };
}

def_fast_domrect_get!(
    fast_domrect_ro_x_get => FAST_DOMRECT_RO_X_GET (BRAND_RECT_RO, BRAND_RECT, 0),
    fast_domrect_ro_y_get => FAST_DOMRECT_RO_Y_GET (BRAND_RECT_RO, BRAND_RECT, 1),
    fast_domrect_ro_w_get => FAST_DOMRECT_RO_W_GET (BRAND_RECT_RO, BRAND_RECT, 2),
    fast_domrect_ro_h_get => FAST_DOMRECT_RO_H_GET (BRAND_RECT_RO, BRAND_RECT, 3),
    fast_domrect_ro_top_get => FAST_DOMRECT_RO_TOP_GET (BRAND_RECT_RO, BRAND_RECT, 4),
    fast_domrect_ro_right_get => FAST_DOMRECT_RO_RIGHT_GET (BRAND_RECT_RO, BRAND_RECT, 5),
    fast_domrect_ro_bottom_get => FAST_DOMRECT_RO_BOTTOM_GET (BRAND_RECT_RO, BRAND_RECT, 6),
    fast_domrect_ro_left_get => FAST_DOMRECT_RO_LEFT_GET (BRAND_RECT_RO, BRAND_RECT, 7),
    fast_domrect_x_get => FAST_DOMRECT_X_GET (BRAND_RECT, BRAND_RECT, 0),
    fast_domrect_y_get => FAST_DOMRECT_Y_GET (BRAND_RECT, BRAND_RECT, 1),
    fast_domrect_w_get => FAST_DOMRECT_W_GET (BRAND_RECT, BRAND_RECT, 2),
    fast_domrect_h_get => FAST_DOMRECT_H_GET (BRAND_RECT, BRAND_RECT, 3),
);

#[inline]
pub(crate) fn domrect_get_cb_inner(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    let code = args.data().int32_value(scope).unwrap_or(0);
    let (min_b, max_b, mode) = if code >= 8 {
        (BRAND_RECT, BRAND_RECT, (code - 8) as u8)
    } else {
        (BRAND_RECT_RO, BRAND_RECT, code as u8)
    };
    if let Some(val) = read_domrect_field_pure(scope, args.this().into(), min_b, max_b, mode) {
        rv.set_double(val);
    }
}

webidl_cb!(pub(crate) fn cb_domrect_get(scope, args, mut rv) {
    domrect_get_cb_inner(scope, &args, &mut rv);
});

// ---------------------------------------------------------------------------
// 6. Element.prototype.scrollTop=/scrollLeft=/scrollTo/scrollBy (`Type::Void`)
// ---------------------------------------------------------------------------

/// Execute a scroll mutation helper inside `top_ctx` when invoked from a
/// `child_ctx` Fast API so lazy `top_global` registries (`PRIV_SCROLLED_ELS`,
/// scroll timer callbacks) never allocate objects in a dying iframe context.
#[inline]
fn run_scroll_in_top_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>),
) {
    let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let cur_g = scope.get_current_context().global(scope);
    if !cur_g.strict_equals(top_g.into())
        && let Some(top_ctx) = top_g.get_creation_context(scope)
    {
        let tscope = &mut v8::ContextScope::new(scope, top_ctx);
        f(tscope);
    } else {
        f(scope);
    }
}

unsafe extern "C" fn fast_el_scroll_top_set(
    recv: Local<v8::Value>,
    val: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_fast_hit(6);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let Ok(obj) = Local::<v8::Object>::try_from(recv) else {
            throw_type_pure(scope, "Illegal invocation");
            return;
        };
        run_scroll_in_top_ctx(scope, |sc| {
            super::super::domcore_elem_scroll::el_scroll_pos_set_f64(sc, obj, false, val);
        });
    });
}

unsafe extern "C" fn fast_el_scroll_left_set(
    recv: Local<v8::Value>,
    val: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_fast_hit(7);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let Ok(obj) = Local::<v8::Object>::try_from(recv) else {
            throw_type_pure(scope, "Illegal invocation");
            return;
        };
        run_scroll_in_top_ctx(scope, |sc| {
            super::super::domcore_elem_scroll::el_scroll_pos_set_f64(sc, obj, true, val);
        });
    });
}

unsafe extern "C" fn fast_el_scroll_to(
    recv: Local<v8::Value>,
    x: f64,
    y: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_fast_hit(8);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let Ok(obj) = Local::<v8::Object>::try_from(recv) else {
            throw_type_pure(scope, "Illegal invocation");
            return;
        };
        run_scroll_in_top_ctx(scope, |sc| {
            super::super::domcore_elem_scroll::el_scroll_to_f64(sc, obj, x, y);
        });
    });
}

unsafe extern "C" fn fast_el_scroll_by(
    recv: Local<v8::Value>,
    dx: f64,
    dy: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_fast_hit(9);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let Ok(obj) = Local::<v8::Object>::try_from(recv) else {
            throw_type_pure(scope, "Illegal invocation");
            return;
        };
        run_scroll_in_top_ctx(scope, |sc| {
            super::super::domcore_elem_scroll::el_scroll_by_f64(sc, obj, dx, dy);
        });
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_EL_SCROLL_TOP_SET: FAST_EL_SCROLL_TOP_SET_INFO =
        fast_el_scroll_top_set(V8Value, Float64, CallbackOptions) -> Void;
);
define_fast_cfunc!(
    pub(crate) static FAST_EL_SCROLL_LEFT_SET: FAST_EL_SCROLL_LEFT_SET_INFO =
        fast_el_scroll_left_set(V8Value, Float64, CallbackOptions) -> Void;
);
define_fast_cfunc!(
    pub(crate) static FAST_EL_SCROLL_TO: FAST_EL_SCROLL_TO_INFO =
        fast_el_scroll_to(V8Value, Float64, Float64, CallbackOptions) -> Void;
);
define_fast_cfunc!(
    pub(crate) static FAST_EL_SCROLL_BY: FAST_EL_SCROLL_BY_INFO =
        fast_el_scroll_by(V8Value, Float64, Float64, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// Prototype installers & external-reference registration
// ---------------------------------------------------------------------------

pub(crate) fn install_el_matches_fast(
    scope: &mut v8::PinScope<'_, '_>,
    ep: Local<'_, v8::Object>,
    cb_matches: RawCb,
) {
    define_fast_method(scope, ep, "matches", 1, cb_matches, &FAST_EL_MATCHES);
}

pub(crate) fn install_node_contains_fast(
    scope: &mut v8::PinScope<'_, '_>,
    np: Local<'_, v8::Object>,
) {
    define_fast_method(
        scope,
        np,
        "contains",
        1,
        cb_node_contains_native,
        &FAST_NODE_CONTAINS,
    );
}

pub(crate) fn install_el_has_attr_fast(
    scope: &mut v8::PinScope<'_, '_>,
    ep: Local<'_, v8::Object>,
) {
    define_fast_method(
        scope,
        ep,
        "hasAttribute",
        1,
        cb_el_has_attr_native,
        &FAST_EL_HAS_ATTR,
    );
    define_fast_method(
        scope,
        ep,
        "hasAttributes",
        0,
        cb_el_has_attrs_native,
        &FAST_EL_HAS_ATTRS,
    );
}

pub(crate) fn install_dtl_contains_fast(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
) {
    define_fast_method(
        scope,
        proto,
        "contains",
        1,
        cb_dtl_contains_native,
        &FAST_DTL_CONTAINS,
    );
}

pub(crate) fn install_el_scroll_fast_accessors(
    scope: &mut v8::PinScope<'_, '_>,
    ep: Local<'_, v8::Object>,
    cb_get: RawCb,
    cb_set: RawCb,
) {
    for (name, mode, fast_set) in [
        ("scrollTop", 0, &FAST_EL_SCROLL_TOP_SET),
        ("scrollLeft", 1, &FAST_EL_SCROLL_LEFT_SET),
    ] {
        let dv = v8::Integer::new(scope, mode);
        if let (Some(gfn), Some(sfn)) = (
            make_native_fn(scope, cb_get, &format!("get {name}"), 0, Some(dv.into())),
            make_native_fn_fast(
                scope,
                cb_set,
                fast_set.as_slice(),
                &format!("set {name}"),
                1,
                Some(dv.into()),
            ),
        ) {
            let mut desc = PropertyDescriptor::new_from_get_set(gfn.into(), sfn.into());
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let k: Local<Name> = v8_str(scope, name).into();
            let _ = ep.define_property(scope, k, &desc);
        }
    }
}

pub(crate) fn install_el_scroll_fast_methods(
    scope: &mut v8::PinScope<'_, '_>,
    ep: Local<'_, v8::Object>,
    cb_to: RawCb,
    cb_by: RawCb,
) {
    define_fast_method(scope, ep, "scrollTo", 0, cb_to, &FAST_EL_SCROLL_TO);
    define_fast_method(scope, ep, "scroll", 0, cb_to, &FAST_EL_SCROLL_TO);
    define_fast_method(scope, ep, "scrollBy", 0, cb_by, &FAST_EL_SCROLL_BY);
}

pub(crate) fn install_domrect_fast_getters(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let pk = istr(scope, b"prototype");
    if let Some(ro_proto) = get_prop(scope, global, "DOMRectReadOnly")
        .and_then(as_obj)
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(as_obj)
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        for (mode, name, fast_cf) in [
            (0, "x", &FAST_DOMRECT_RO_X_GET),
            (1, "y", &FAST_DOMRECT_RO_Y_GET),
            (2, "width", &FAST_DOMRECT_RO_W_GET),
            (3, "height", &FAST_DOMRECT_RO_H_GET),
            (4, "top", &FAST_DOMRECT_RO_TOP_GET),
            (5, "right", &FAST_DOMRECT_RO_RIGHT_GET),
            (6, "bottom", &FAST_DOMRECT_RO_BOTTOM_GET),
            (7, "left", &FAST_DOMRECT_RO_LEFT_GET),
        ] {
            let dv = v8::Integer::new(scope, mode);
            if let Some(gfn) = make_native_fn_fast(
                scope,
                cb_domrect_get,
                fast_cf.as_slice(),
                &format!("get {name}"),
                0,
                Some(dv.into()),
            ) {
                let mut desc = PropertyDescriptor::new_from_get_set(gfn.into(), undef);
                desc.set_enumerable(true);
                desc.set_configurable(true);
                let k: Local<Name> = v8_str(scope, name).into();
                let _ = ro_proto.define_property(scope, k, &desc);
            }
        }
    }
    if let Some(r_proto) = get_prop(scope, global, "DOMRect")
        .and_then(as_obj)
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(as_obj)
    {
        let sk = istr(scope, b"set");
        for (code, name, fast_cf) in [
            (8, "x", &FAST_DOMRECT_X_GET),
            (9, "y", &FAST_DOMRECT_Y_GET),
            (10, "width", &FAST_DOMRECT_W_GET),
            (11, "height", &FAST_DOMRECT_H_GET),
        ] {
            let k: Local<Name> = v8_str(scope, name).into();
            let existing_set = r_proto
                .get_own_property_descriptor(scope, k)
                .and_then(as_obj)
                .and_then(|d| d.get(scope, sk.into()))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let dv = v8::Integer::new(scope, code);
            if let Some(gfn) = make_native_fn_fast(
                scope,
                cb_domrect_get,
                fast_cf.as_slice(),
                &format!("get {name}"),
                0,
                Some(dv.into()),
            ) {
                let mut desc = PropertyDescriptor::new_from_get_set(gfn.into(), existing_set);
                desc.set_enumerable(true);
                desc.set_configurable(true);
                let _ = r_proto.define_property(scope, k, &desc);
            }
        }
    }
}

pub(crate) fn push_geom_fast_api_refs(refs: &mut Vec<RawCb>) {
    refs.push(cb_node_contains_native as RawCb);
    refs.push(cb_el_has_attr_native as RawCb);
    refs.push(cb_el_has_attrs_native as RawCb);
    refs.push(cb_dtl_contains_native as RawCb);
    refs.push(cb_domrect_get as RawCb);
    for cf in [
        &FAST_EL_MATCHES,
        &FAST_NODE_CONTAINS,
        &FAST_EL_HAS_ATTR,
        &FAST_EL_HAS_ATTRS,
        &FAST_DTL_CONTAINS,
        &FAST_DOMRECT_RO_X_GET,
        &FAST_DOMRECT_RO_Y_GET,
        &FAST_DOMRECT_RO_W_GET,
        &FAST_DOMRECT_RO_H_GET,
        &FAST_DOMRECT_RO_TOP_GET,
        &FAST_DOMRECT_RO_RIGHT_GET,
        &FAST_DOMRECT_RO_BOTTOM_GET,
        &FAST_DOMRECT_RO_LEFT_GET,
        &FAST_DOMRECT_X_GET,
        &FAST_DOMRECT_Y_GET,
        &FAST_DOMRECT_W_GET,
        &FAST_DOMRECT_H_GET,
        &FAST_EL_SCROLL_TOP_SET,
        &FAST_EL_SCROLL_LEFT_SET,
        &FAST_EL_SCROLL_TO,
        &FAST_EL_SCROLL_BY,
    ] {
        push_fast_cfunc_refs(refs, cf);
    }
}

#[cfg(test)]
mod fast_api_wave12c_tests {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;

    use crate::layout_host::{
        DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, DomSyncedFontFace,
        IframeVpLookup, LayoutStyleHost, RegisteredPropReply, WritePlacement,
    };

    struct ScrollableTestHost {
        scroll: RefCell<HashMap<i32, (f64, f64)>>,
    }

    impl ScrollableTestHost {
        fn new() -> Self {
            Self {
                scroll: RefCell::new(HashMap::new()),
            }
        }
    }

    impl LayoutStyleHost for ScrollableTestHost {
        fn scroll_pos(&self, nid: i32, _is_root: bool) -> (f64, f64) {
            self.scroll
                .borrow()
                .get(&nid)
                .copied()
                .unwrap_or((0.0, 0.0))
        }
        fn set_scroll_axis(&self, nid: i32, _is_root: bool, is_y: bool, val: f64) -> bool {
            let mut m = self.scroll.borrow_mut();
            let e = m.entry(nid).or_insert((0.0, 0.0));
            let slot = if is_y { &mut e.1 } else { &mut e.0 };
            let changed = (*slot - val).abs() > 1e-9;
            *slot = val;
            changed
        }
        fn has_layout_observers(&self) -> bool {
            false
        }
        fn invalidate_layout(&self, _: bool) {}
        fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
        fn csp_meta(&self, _: Option<&str>) -> bool {
            false
        }
        fn set_viewport(&self, _: f32, _: f32) {}
        fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
        fn document_base_url(&self) -> String {
            "https://example.test/".to_string()
        }
        fn document_write(&self, _: Option<&str>) -> Vec<WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
            RegisteredPropReply::Entries(Vec::new())
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
        fn layout_rect(&self, nid: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
            (nid > 0).then_some([10.0, 20.0, 200.0, 100.0])
        }
        fn cached_iframe_viewport(&self, _: i32) -> Option<IframeVpLookup> {
            Some(IframeVpLookup::MainDoc)
        }
        fn fast_elem_box_size(&self, nid: i32, mode: u8) -> Option<f64> {
            if nid <= 0 {
                return None;
            }
            match mode {
                0 => Some(200.0),
                1 => Some(100.0),
                5 => Some(180.0),
                6 => Some(80.0),
                _ => None,
            }
        }
        fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
            None
        }
        fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            Some([0.0, 0.0, 180.0, 80.0, 20.0, 10.0])
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            Some([600.0, 800.0])
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            Some((1280.0, 720.0))
        }
        fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
            DomFallbackBoxGeom::default()
        }
        fn is_viewport_fixed(&self, _: i32) -> bool {
            false
        }
        fn is_scroll_container(&self, _: i32, _: &str) -> bool {
            true
        }
        fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
            None
        }
        fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
            None
        }
        fn paint_order(&self) -> Vec<i32> {
            Vec::new()
        }
        fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
            None
        }
        fn observer_geom_stamp(&self) -> String {
            "0".to_string()
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn inner_text_style(&self, _: i32) -> Option<DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<DomFontCssRule> {
            Vec::new()
        }
    }

    fn boot_vm() -> Vm {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        crate::set_layout_host(&mut vm, Rc::new(ScrollableTestHost::new()));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::native::install(scope, g);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        vm
    }

    #[test]
    fn fast_api_wave12c_matches_contains_has_attr_domrect_scroll_turbofan() {
        for c in &super::FAST_HIT_COUNTS {
            c.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        let mut vm = boot_vm();
        let res = vm.eval_string(
                r#"
                (() => {
                    'use strict';
                    const root = document.createElement('div');
                    root.id = 'app';
                    root.className = 'todo-item active';
                    root.setAttribute('data-id', '42');
                    const child = document.createElement('span');
                    child.className = 'label';
                    const empty = document.createElement('p');
                    const form = document.createElement('form');
                    form.className = 'frm';
                    form.setAttribute('name', 'f1');
                    const detached = document.createElement('div');
                    root.appendChild(child);
                    document.body.appendChild(root);
                    document.body.appendChild(empty);
                    document.body.appendChild(form);

                    let trapFired = false;
                    const pxEl = new Proxy(root, {
                        get(t, k, r) { trapFired = true; return Reflect.get(t, k, r); },
                        getPrototypeOf() { trapFired = true; return Element.prototype; }
                    });
                    const badRectPx = new Proxy(new DOMRect(1, 2, 3, 4), {
                        get(t, k, r) { trapFired = true; return Reflect.get(t, k, r); }
                    });
                    const OrigDOMException = globalThis.DOMException;

                    const mFn = Element.prototype.matches;
                    const cFn = Node.prototype.contains;
                    const haFn = Element.prototype.hasAttribute;
                    const hasFn = Element.prototype.hasAttributes;
                    const dtlFn = DOMTokenList.prototype.contains;
                    const roX = Object.getOwnPropertyDescriptor(DOMRectReadOnly.prototype, 'x').get;
                    const mutX = Object.getOwnPropertyDescriptor(DOMRect.prototype, 'x').get;

                    // Dedicated hot wrapper functions so TurboFan compiles every call site
                    // to the V8 158 Fast API before we hit them with adversarial inputs.
                    function hotMatches(recv, sel) { return mFn.call(recv, sel); }
                    function hotContains(recv, arg) { return cFn.call(recv, arg); }
                    function hotHasAttr(recv, name) { return haFn.call(recv, name); }
                    function hotHasAttrs(recv) { return hasFn.call(recv); }
                    function hotDtlContains(recv, tok) { return dtlFn.call(recv, tok); }
                    function hotRoX(recv) { return roX.call(recv); }
                    function hotMutX(recv) { return mutX.call(recv); }

                    // 1. Hot 16,000-iteration TurboFan loops across ALL new Fast APIs
                    const rMut = new DOMRect(10, 20, 120, 40);
                    const rNeg = new DOMRectReadOnly(100, 50, -30, -10);
                    const rNan = new DOMRectReadOnly(NaN, 5, 10, 20);
                    let mHits = 0, cHits = 0, haHits = 0, hasHits = 0, dtlHits = 0;
                    let rectAcc = 0;
                    for (let i = 0; i < 16000; i++) {
                        if (hotMatches(root, '.todo-item')) mHits++;
                        if (root.matches('div.active')) mHits++;
                        if (root.matches('[data-id="42"]')) mHits++;
                        if (root.matches('span')) mHits += 1000;
                        if (hotContains(root, child)) cHits++;
                        if (root.contains(root)) cHits++;
                        if (root.contains(null)) cHits += 1000;
                        if (root.contains(detached)) cHits += 1000;
                        if (hotHasAttr(root, 'data-id')) haHits++;
                        if (root.hasAttribute('DATA-ID')) haHits++;
                        if (root.hasAttribute('missing')) haHits += 1000;
                        if (hotHasAttrs(root)) hasHits++;
                        if (empty.hasAttributes()) hasHits += 1000;
                        if (hotDtlContains(root.classList, 'active')) dtlHits++;
                        if (root.classList.contains('nope')) dtlHits += 1000;
                        rectAcc += hotRoX(rMut) + rMut.y + rMut.width + rMut.height
                            + rMut.top + rMut.right + rMut.bottom + rMut.left;
                        rectAcc += hotMutX(rMut) - rMut.x;
                        rectAcc += rNeg.top + rNeg.right + rNeg.bottom + rNeg.left;
                    }
                    if (mHits !== 48000) throw new Error('mHits=' + mHits);
                    if (cHits !== 32000) throw new Error('cHits=' + cHits);
                    if (haHits !== 32000) throw new Error('haHits=' + haHits);
                    if (hasHits !== 16000) throw new Error('hasHits=' + hasHits);
                    if (dtlHits !== 16000) throw new Error('dtlHits=' + dtlHits);
                    // rMut: 10+20+120+40 + 20+130+60+10 = 410; rNeg: 40+100+50+70 = 260 -> 670/iter
                    if (rectAcc !== 16000 * 670) throw new Error('rectAcc=' + rectAcc);
                    if (!Number.isNaN(rNan.x) || !Number.isNaN(rNan.left) || !Number.isNaN(rNan.right)) {
                        throw new Error('NaN DOMRect broken');
                    }
                    rMut.x = 25;
                    if (rMut.x !== 25 || rMut.left !== 25 || rMut.right !== 145) {
                        throw new Error('DOMRect mutation broken');
                    }

                    // 2. Platform Proxy (<form>), SVG case sensitivity, pseudo-classes, DTL edge cases, iframe contains
                    if (!form.matches('form.frm') || !document.body.contains(form) ||
                        !document.contains(child) ||
                        !form.hasAttribute('name') || !form.hasAttributes() ||
                        !form.classList.contains('frm') ||
                        root.classList.contains('') ||
                        root.classList.contains('todo-item active')) {
                        throw new Error('platform proxy / edge case failed');
                    }
                    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
                    svg.setAttribute('viewBox', '0 0 10 10');
                    if (!svg.hasAttribute('viewBox') || svg.hasAttribute('viewbox')) {
                        throw new Error('SVG case-sensitive hasAttribute failed');
                    }
                    const cb = document.createElement('input');
                    cb.type = 'checkbox';
                    cb.checked = true;
                    document.body.appendChild(cb);
                    if (!cb.matches(':checked') || !root.matches(':scope.active')) {
                        throw new Error('pseudo-class matches failed');
                    }
                    const ifr = document.createElement('iframe');
                    document.body.appendChild(ifr);
                    const idoc = ifr.contentDocument;
                    const ispan = idoc.createElement('span');
                    idoc.body.appendChild(ispan);
                    if (!idoc.contains(ispan) || idoc.contains(root)) {
                        throw new Error('iframe document.contains failed');
                    }
                    ifr.remove();

                    // 3. Adversarial Proxy / bad receiver / SyntaxError tests INSIDE
                    // TurboFan-compiled functions: poison `globalThis.DOMException`
                    // BEFORE the 25,000-iter loop so BOTH Ignition warmup AND TurboFan
                    // FAST_EL_MATCHES execute with `globalThis.DOMException` poisoned
                    // and ZERO user JS runs!
                    globalThis.DOMException = function() {
                        trapFired = true;
                        throw new Error('user DOMException must not run');
                    };
                    let synCaught = 0;
                    for (let i = 0; i < 25000; i++) {
                        try {
                            root.matches('div..bad[');
                            throw new Error('matches did not throw');
                        } catch (e) {
                            if (!(e instanceof OrigDOMException) || e.name !== 'SyntaxError' || e.code !== 12) {
                                throw new Error('matches[' + i + ']: expected DOMException SyntaxError, got ' + (e && e.name) + ' (' + (e && e.message) + ')');
                            }
                            synCaught++;
                        }
                    }
                    if (synCaught !== 25000) throw new Error('synCaught=' + synCaught);
                    if (trapFired) throw new Error('user DOMException ran inside FAST_EL_MATCHES!');
                    globalThis.DOMException = OrigDOMException;

                    // Hot 15,000-iteration adversarial Proxy / bad-receiver tests
                    // for EVERY non-Void Fast API (zero user JS / zero Proxy traps!).
                    const badCalls = [
                        () => hotMatches(pxEl, '.todo-item'),
                        () => hotMatches({}, '.todo-item'),
                        () => hotMatches(null, '.todo-item'),
                        () => hotContains(pxEl, child),
                        () => hotContains(root, pxEl),
                        () => hotContains(root, {}),
                        () => hotHasAttr(pxEl, 'id'),
                        () => hotHasAttrs(pxEl),
                        () => hotDtlContains(pxEl, 'active'),
                        () => hotRoX(badRectPx),
                        () => hotRoX(new DOMPoint(1, 2)),
                        () => hotMutX(rNeg),
                        () => hotMutX(42),
                    ];
                    for (let i = 0; i < 15000; i++) {
                        for (let j = 0; j < badCalls.length; j++) {
                            let got = '';
                            try { badCalls[j](); } catch (e) { got = e && e.name ? e.name : String(e); }
                            if (got !== 'TypeError') {
                                throw new Error('badCalls[' + j + ']: expected TypeError, got ' + got);
                            }
                            if (trapFired) {
                                throw new Error('adversarial JS/Proxy trap fired on badCalls[' + j + '] iter=' + i);
                            }
                        }
                    }

                    // 4. Scroll Type::Void Fast APIs (16,384+ iters in a clean function
                    // so earlier globalThis.DOMException mutation cannot deopt it!)
                    function runScrollHot(sc) {
                        for (let i = 0; i < 16384; i++) {
                            sc.scrollTop = i & 255;
                            sc.scrollLeft = i & 127;
                        }
                        if (sc.scrollTop !== 255 || sc.scrollLeft !== 127) {
                            throw new Error('scrollTop/Left=' + sc.scrollTop + ',' + sc.scrollLeft);
                        }
                        for (let i = 0; i < 16384; i++) {
                            sc.scrollTo(10, i & 255);
                        }
                        if (sc.scrollLeft !== 10 || sc.scrollTop !== 255) {
                            throw new Error('scrollTo=' + sc.scrollLeft + ',' + sc.scrollTop);
                        }
                        sc.scrollTo(0, 0);
                        for (let i = 0; i < 16384; i++) {
                            sc.scrollBy(0, (i & 1) ? -10 : 10);
                        }
                        if (sc.scrollTop !== 0) {
                            throw new Error('scrollBy=' + sc.scrollTop);
                        }
                        sc.scrollBy(25, 45);
                        if (sc.scrollLeft !== 25 || sc.scrollTop !== 45) {
                            throw new Error('scrollBy final=' + sc.scrollLeft + ',' + sc.scrollTop);
                        }
                    }
                    const scroller = document.createElement('div');
                    document.body.appendChild(scroller);
                    runScrollHot(scroller);
                    let stBad = '';
                    try {
                        Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop').set.call({}, 10);
                    } catch (e) {
                        stBad = e && e.name ? e.name : String(e);
                    }
                    if (stBad !== 'TypeError') throw new Error('scrollTop bad recv=' + stBad);

                    return 'OK';
                })()
                "#,
        );
        let counts: Vec<usize> = super::FAST_HIT_COUNTS
            .iter()
            .map(|c| c.load(std::sync::atomic::Ordering::Relaxed))
            .collect();
        eprintln!("FAST_HIT_COUNTS = {counts:?}");
        assert_eq!(res.unwrap(), "OK");
        for (i, &n) in counts.iter().enumerate() {
            assert!(
                n > 0,
                "Fast API slot {i} was NEVER invoked by TurboFan! counts={counts:?}"
            );
        }
    }

    #[test]
    fn document_fragment_and_document_query_selector_fast_path_and_perf() {
        let mut vm = boot_vm();
        let t0 = std::time::Instant::now();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    const tpl = document.createElement('template');
                    tpl.innerHTML =
                        '<li class="todo-item">' +
                          '<div class="view">' +
                            '<input class="toggle" type="checkbox">' +
                            '<label class="todo-label">Task</label>' +
                            '<button class="destroy"></button>' +
                          '</div>' +
                          '<input class="edit">' +
                        '</li>';
                    // Simulate TodoMVC-WebComponents: 700+ cloned template fragment queries
                    let found = 0;
                    for (let i = 0; i < 700; i++) {
                        const frag = tpl.content.cloneNode(true);
                        const li = frag.querySelector('.todo-item');
                        const tog = frag.querySelector('.toggle');
                        const lbl = frag.querySelector('label.todo-label');
                        const btn = frag.querySelector('.destroy');
                        const inp = frag.querySelector('input.edit');
                        const miss = frag.querySelector('.nonexistent');
                        if (!li || !tog || !lbl || !btn || !inp || miss !== null) {
                            throw new Error('fragment query mismatch at ' + i);
                        }
                        if (frag.querySelectorAll('input').length !== 2) {
                            throw new Error('fragment qsa input length');
                        }
                        found += 5;
                    }
                    if (found !== 3500) throw new Error('found=' + found);

                    // Main document.querySelector / querySelectorAll hit fast path too
                    const ul = document.createElement('ul');
                    ul.id = 'list-root';
                    ul.className = 'todo-list';
                    for (let i = 0; i < 20; i++) {
                        ul.appendChild(tpl.content.cloneNode(true));
                    }
                    document.body.appendChild(ul);
                    if (document.querySelector('#list-root') !== ul) throw new Error('doc #id');
                    if (document.querySelector('.todo-list') !== ul) throw new Error('doc .cls');
                    if (document.querySelectorAll('.todo-item').length !== 20) throw new Error('doc qsa');
                    if (ul.querySelector('label.todo-label').textContent !== 'Task') throw new Error('el tag.cls');

                    // ShadowRoot inherits DocumentFragment.prototype.querySelector*
                    const host = document.createElement('div');
                    document.body.appendChild(host);
                    const sr = host.attachShadow({ mode: 'open' });
                    sr.appendChild(tpl.content.cloneNode(true));
                    if (!sr.querySelector('.todo-item') || !sr.querySelector('label') ||
                        !sr.querySelector('.view > label') ||
                        sr.querySelectorAll('.toggle').length !== 1) {
                        throw new Error('shadowRoot query failed');
                    }
                    // DocumentFragment #id and SyntaxError validation
                    const idFrag = document.createDocumentFragment();
                    const idEl = document.createElement('span');
                    idEl.id = 'frag-id';
                    idFrag.appendChild(idEl);
                    if (idFrag.querySelector('#frag-id') !== idEl) {
                        throw new Error('frag #id query failed');
                    }
                    let qSyn = '';
                    try { idFrag.querySelector('div..bad'); } catch (e) { qSyn = e.name; }
                    if (qSyn !== 'SyntaxError') throw new Error('frag SyntaxError=' + qSyn);

                    // Child iframe DocumentFragment.querySelector*
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    const idoc = fr.contentDocument;
                    const itpl = idoc.createElement('template');
                    itpl.innerHTML = '<div class="row"><span class="cell">ok</span></div>';
                    for (let i = 0; i < 50; i++) {
                        const ifrag = itpl.content.cloneNode(true);
                        const cell = ifrag.querySelector('.cell');
                        if (!cell || cell.textContent !== 'ok') {
                            throw new Error('iframe frag query failed');
                        }
                    }

                    // DOMParser detached doc querySelector
                    const parsed = new DOMParser().parseFromString('<section><p class="dp">Hello</p></section>', 'text/html');
                    if (parsed.querySelector('.dp').textContent !== 'Hello') {
                        throw new Error('DOMParser query failed');
                    }

                    return 'OK';
                })()
                "#,
        );
        assert_eq!(res.unwrap(), "OK");
        eprintln!(
            "document_fragment_and_document_query_selector_fast_path_and_perf elapsed = {:?}",
            t0.elapsed()
        );
    }
}
