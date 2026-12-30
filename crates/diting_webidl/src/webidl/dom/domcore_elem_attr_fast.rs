//! Fast-path plain attribute writer, creation-realm fusion, `setAttributeNS`
//! direct implementation, and V8 Fast API `Element.prototype.setAttribute`
//! handler split out of [`super`] to keep both files well under the 1,500-line cap.

use std::borrow::Cow;
use std::mem::MaybeUninit;

use v8::Local;

use super::{
    any_surrogate_attr_ever, clear_raw_attr_surrogate, copy_bytes_off_heap,
    finish_attr_write_and_sheet, finish_class_name_write, handle_dom_attr_write,
    is_special_set_attr_checked, maybe_prepare_script_attr, maybe_trigger_live_frame_src,
    prop_str_lossy, resolve_elem_global_opt, schedule_anim_checks, set_element_attr_impl,
    sync_raw_attr_surrogate, v8_arg_to_str,
};
use crate::dom_core::mutate::try_fast_set_attr_exec;
use crate::dom_wrapper::{
    DOM_BRAND_ELEMENT, DOM_BRAND_SVG, PooledV8Str, cached_iframe_root_realm,
    dom_node_nid_and_brand_fast, has_creation_realms, record_attr_creation_realm,
    v8_str_ascii_fast,
};
use crate::layout_host::DomAttrWrite;
use crate::webidl::dom::dom_tokens_life::{with_dom_core_tree_host_fast, with_dom_tree_fast};
use crate::webidl::dom::domcore_node::nid_i32;
use crate::webidl::finalize::finalize_ladders::check_min_args;
use crate::webidl::finalize::finalize_window::{SyncCFunction, SyncCFunctionInfo};
use crate::webidl::security::trusted_types;

/// Tiered zero-heap V8 string reader for attribute values:
/// - `""` for empty strings
/// - 256-byte and 1024-byte ASCII stack buffers for ordinary attributes and
///   medium SVG `d="..."` paths (zero TLS, zero UTF-8 conversion)
/// - `PooledV8Str` thread-local reusable UTF-8 buffer for large SVG paths
///   (eliminating per-call heap allocations on 5KB–30KB SVG path writes).
#[inline]
pub(super) fn with_attr_val_str_fast<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    s: Local<'_, v8::String>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>, &str) -> R,
) -> R {
    let len = s.length();
    if len == 0 {
        return f(scope, "");
    }
    if s.is_onebyte() {
        if len <= 256 {
            let mut small = [0u8; 256];
            if let Some(a) = v8_str_ascii_fast(scope, s, &mut small) {
                return f(scope, a);
            }
        } else if len <= 1024 {
            let mut med = [0u8; 1024];
            if let Some(a) = v8_str_ascii_fast(scope, s, &mut med) {
                return f(scope, a);
            }
        }
    }
    let pooled = PooledV8Str::read(scope, s);
    f(scope, &pooled)
}

#[inline]
fn walk_root_info_in_view(view: &diting_dom::DomReadView<'_>, nid: i32) -> Option<i32> {
    let doc = view.document();
    let has_shadow = view.has_shadow_roots();
    let start = diting_dom::NodeId::new(nid as u32);
    let node = view.get(start)?;
    if node.parent.is_none() && !has_shadow {
        return (start == doc).then_some(0);
    }
    let mut cur = start;
    for _ in 0..512 {
        if cur == doc {
            return Some(0);
        }
        if let Some(p) = view.get(cur).and_then(|n| n.parent) {
            cur = p;
            continue;
        }
        if has_shadow && let Some(host) = view.shadow_host(cur) {
            cur = host;
            continue;
        }
        break;
    }
    let r = cur.raw() as i32;
    (r != nid).then_some(r)
}

#[inline]
fn resolve_doc_realm_id_from_root(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    root_info: Option<i32>,
) -> u32 {
    if root_info == Some(0) {
        return 0;
    }
    if let Some(root_nid) = root_info
        && let Some(rid) = cached_iframe_root_realm(scope, root_nid)
    {
        return rid;
    }
    if let Some(od) = crate::webidl::core::v8_util::owner_doc_get(scope, el.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return crate::webidl::iframe::iframe_proto::doc_realm_id(scope, od);
    }
    crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, el)
}

#[inline]
pub(crate) fn elem_doc_realm_id_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    nid: i32,
) -> u32 {
    if !has_creation_realms(scope) {
        return 0;
    }
    let root_info = with_dom_tree_fast(scope, |dom| {
        let view = dom.0.read_view();
        walk_root_info_in_view(&view, nid)
    })
    .flatten();
    resolve_doc_realm_id_from_root(scope, el, root_info)
}

/// Write a plain (non-special or `"class"`) null-namespace attribute from a
/// Rust `&str` slice, fusing:
/// 1. Same-value early-out when neither an attribute-observing MutationObserver
///    nor CustomElement is active (skipping `bump_mutation_epoch`,
///    `invalidate_attr_layout`, `DomTree` double borrow, creation-realm lookup,
///    and `finish_class_name_write`).
/// 2. Single-borrow `DomTree::set_plain_attr_fast` for plain/SVG/class writes
///    (eliminating the separate `DomReadView` borrow and second `attrs` scan on
///    every iframe/SVG or observer-free attribute write).
#[inline]
pub(super) fn write_plain_attr_str_with_realm(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    nid: i32,
    n_s: &str,
    val_str: &str,
    allow_same_val_noop: bool,
) -> Option<DomAttrWrite> {
    let check_realm = has_creation_realms(scope);
    let (existed, root_info, w) = with_dom_core_tree_host_fast(scope, |c, dom, h| {
        let has_mo = c.has_mo.get();
        let has_ce = c.has_ce.get();
        let is_ce_node = has_ce && c.ce_query(nid).0;
        let can_noop = allow_same_val_noop
            && !is_ce_node
            && n_s != "rel"
            && (!has_mo || !crate::dom_core::mo::mo_has_attribute_observer(c));
        let is_core_special = matches!(n_s, "id" | "name" | "slot" | "href" | "rel" | "style")
            || n_s.eq_ignore_ascii_case("style");
        if can_noop && !is_core_special {
            let is_class = n_s == "class" || n_s.eq_ignore_ascii_case("class");
            let has_obs = h.is_some_and(|host| host.has_layout_observers());
            let node_id = diting_dom::NodeId::new(nid.max(0) as u32);
            let (changed, existed, mutated, conn, root_info) =
                dom.set_plain_attr_fast(node_id, n_s, val_str, is_class, check_realm, !has_obs);
            if !changed {
                return (true, None, DomAttrWrite::default());
            }
            if mutated {
                c.bump_mutation_epoch();
                if has_obs && let Some(host) = h {
                    host.invalidate_attr_layout(nid, n_s, Some(val_str), None);
                }
                return (
                    existed,
                    root_info,
                    DomAttrWrite {
                        conn: is_class && conn,
                        ..DomAttrWrite::default()
                    },
                );
            }
            // Connected main-doc element with active layout observers: delegate
            // to `c.set_attribute` so pre-mutation layout triage inspects old value.
            return (
                existed,
                root_info,
                c.set_attribute(dom, h, nid, n_s, val_str, ""),
            );
        }
        let (existed, root_info) = if check_realm || can_noop {
            let view = dom.read_view();
            let node_id = diting_dom::NodeId::new(nid as u32);
            let old_opt = view.get(node_id).and_then(|n| n.get_attribute(n_s));
            if can_noop && old_opt == Some(val_str) {
                return (true, None, DomAttrWrite::default());
            }
            let ex = old_opt.is_some();
            let rinfo = if check_realm && !ex {
                walk_root_info_in_view(&view, nid)
            } else {
                None
            };
            (ex, rinfo)
        } else {
            (true, None)
        };
        (
            existed,
            root_info,
            c.set_attribute(dom, h, nid, n_s, val_str, ""),
        )
    })?;
    if check_realm && !existed {
        let rid = resolve_doc_realm_id_from_root(scope, this, root_info);
        record_attr_creation_realm(scope, nid, "", n_s, rid);
    }
    Some(w)
}

#[inline]
pub(super) fn write_plain_attr_with_realm(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    nid: i32,
    n_s: &str,
    val_s: Local<'_, v8::String>,
    allow_same_val_noop: bool,
) -> Option<DomAttrWrite> {
    with_attr_val_str_fast(scope, val_s, |scope, val_str| {
        write_plain_attr_str_with_realm(scope, this, nid, n_s, val_str, allow_same_val_noop)
    })
}

/// Direct Rust implementation of `Element.prototype.setAttributeNS`, called by
/// `cb_el_set_attr_ns`, `cb_tt_set_attr_ns_wrap`, and `FAST_EL_SET_ATTR_NS`'s
/// slow fallback (eliminating `orig.call` V8 trampoline bounce and arg Vec allocs).
pub(crate) fn set_element_attr_ns_direct(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    packed_hint: Option<(i32, i32)>,
    tt_case_sensitive: bool,
) -> Option<()> {
    if !check_min_args(scope, args.length(), 3, "Element", "setAttributeNS") {
        return None;
    }
    set_element_attr_ns_vals(
        scope,
        args.this(),
        args.get(0),
        args.get(1),
        args.get(2),
        packed_hint,
        tt_case_sensitive,
    )
}

pub(crate) fn set_element_attr_ns_vals(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    ns_arg: Local<'_, v8::Value>,
    name_arg: Local<'_, v8::Value>,
    v_arg: Local<'_, v8::Value>,
    packed_hint: Option<(i32, i32)>,
    tt_case_sensitive: bool,
) -> Option<()> {
    let ns_opt = if ns_arg.is_null_or_undefined() {
        None
    } else {
        let s = ns_arg.to_string(scope)?;
        let rs = s.to_rust_string_lossy(scope);
        (!rs.is_empty()).then_some(rs)
    };
    let n_s = v8_arg_to_str(scope, name_arg)?;
    let mut qn_ascii = [0u8; 128];
    let mut qn_buf = [MaybeUninit::<u8>::uninit(); 128];
    let qn_rust: Cow<'_, str> = if let Some(a) = v8_str_ascii_fast(scope, n_s, &mut qn_ascii) {
        Cow::Borrowed(a)
    } else {
        n_s.to_rust_cow_lossy(scope, &mut qn_buf)
    };
    let (norm_ns, _, local_name) =
        super::super::dom_names::validate_and_extract_attr(scope, ns_opt, &qn_rust)?;
    let local_has_upper = local_name.bytes().any(|b| b.is_ascii_uppercase());
    let local_lower: Cow<'_, str> = if local_has_upper {
        Cow::Owned(local_name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(local_name.as_str())
    };
    let needs_tt = !(tt_case_sensitive && local_has_upper)
        && (matches!(local_lower.as_ref(), "src" | "srcdoc" | "href")
            || local_lower.starts_with("on"))
        && !trusted_types::is_skip_attr_tt_check();
    let v_s = if !needs_tt {
        v8_arg_to_str(scope, v_arg)?
    } else {
        let global = scope.get_current_context().global(scope);
        trusted_types::check_element_attribute_tt(
            scope,
            global,
            this,
            &local_lower,
            norm_ns.as_deref(),
            v_arg,
        )?
    };
    let ns_str = norm_ns.as_deref().unwrap_or("");
    let nid_opt = packed_hint
        .map(|(n, _)| n)
        .or_else(|| nid_i32(scope, this))
        .filter(|&n| n >= 0);
    if norm_ns.is_none() {
        if !v_s.contains_only_onebyte() || any_surrogate_attr_ever() {
            sync_raw_attr_surrogate(scope, this, &qn_rust, v_s);
        }
        if any_surrogate_attr_ever() && local_lower.as_ref() != qn_rust.as_ref() {
            clear_raw_attr_surrogate(scope, this, &local_lower);
        }
    }
    let check_realm = has_creation_realms(scope);
    let (existed, root_info, w) = nid_opt.and_then(|nid| {
        with_attr_val_str_fast(scope, v_s, |scope, v_rust| {
            with_dom_core_tree_host_fast(scope, |c, dom, h| {
                let (existed, root_info) = if check_realm {
                    let view = dom.read_view();
                    let ex = view
                        .get(diting_dom::NodeId::new(nid as u32))
                        .and_then(|n| n.get_attribute_ns(ns_str, &local_name))
                        .is_some();
                    let rinfo = if !ex {
                        walk_root_info_in_view(&view, nid)
                    } else {
                        None
                    };
                    (ex, rinfo)
                } else {
                    (true, None)
                };
                (
                    existed,
                    root_info,
                    c.set_attribute_ns_strict(dom, h, nid, &qn_rust, v_rust, ns_str, false),
                )
            })
        })
    })?;
    if check_realm
        && !existed
        && let Some(nid) = nid_opt
    {
        let rid = resolve_doc_realm_id_from_root(scope, this, root_info);
        record_attr_creation_realm(scope, nid, ns_str, &local_name, rid);
    }
    let is_null_ns = norm_ns.is_none();
    let is_on_ci =
        is_null_ns && qn_rust.len() >= 2 && qn_rust.as_bytes()[..2].eq_ignore_ascii_case(b"on");
    let is_cls_sty = is_null_ns
        && (qn_rust.eq_ignore_ascii_case("class") || qn_rust.eq_ignore_ascii_case("style"));
    let is_src_doc = is_null_ns && matches!(local_lower.as_ref(), "src" | "srcdoc");
    let is_script_attr = (local_lower.as_ref() == "href"
        && (is_null_ns || norm_ns.as_deref() == Some("http://www.w3.org/1999/xlink")))
        || (local_lower.as_ref() == "src" && is_null_ns);
    if !w.has_reactions() && !is_on_ci && !(is_cls_sty && w.conn) && !is_src_doc && !is_script_attr
    {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, false);
    }
    if is_on_ci {
        let ln = qn_rust.to_ascii_lowercase();
        super::super::domcore_elem_query::invalidate_inline_handler(scope, global, this, &ln, true);
    }
    if is_cls_sty && w.conn {
        schedule_anim_checks(scope, global, this);
    }
    if is_src_doc {
        let _ =
            maybe_trigger_live_frame_src(scope, global, this, local_lower.as_ref() == "src", v_s);
    }
    if is_script_attr && prop_str_lossy(scope, this, "localName") == "script" {
        let want_ns = if local_lower.as_ref() == "src" {
            "http://www.w3.org/1999/xhtml"
        } else {
            "http://www.w3.org/2000/svg"
        };
        maybe_prepare_script_attr(scope, global, this, want_ns);
    }
    Some(())
}

#[inline(never)]
fn finish_fast_set_attr_cold(
    recv: Local<v8::Object>,
    nid: i32,
    bytes: &[u8],
    is_class: bool,
    existed: bool,
    w: &DomAttrWrite,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_bytes_off_heap(bytes, &mut stack, &mut heap);
    // SAFETY: `opts` originates from this active Fast API callback.
    v8::callback_scope!(unsafe scope, opts);
    if !existed && let Ok(n_s) = std::str::from_utf8(stable) {
        let rid = elem_doc_realm_id_fast(scope, recv, nid);
        record_attr_creation_realm(scope, nid, "", n_s, rid);
    }
    if is_class {
        if w.has_reactions() || w.conn || w.sh {
            finish_class_name_write(scope, recv, w);
        }
    } else if w.has_reactions() || w.sh {
        if let Some(ce) = &w.ce
            && w.nd.is_none()
            && !w.mo
            && w.sc.is_empty()
            && !w.sh
        {
            crate::webidl::dom::dom_patches_api::invoke_ce_attr_changed_direct(
                scope,
                None,
                recv,
                &ce.local,
                ce.old.as_deref(),
                ce.new.as_deref(),
                ce.ns.as_deref(),
                true,
            );
            return;
        }
        let global = resolve_elem_global_opt(scope, None, recv);
        finish_attr_write_and_sheet(scope, global, recv, w);
    }
}

#[inline(never)]
fn fast_el_set_attr_slow(
    recv: Local<v8::Object>,
    bytes: &[u8],
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_bytes_off_heap(bytes, &mut stack, &mut heap);
    // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
    v8::callback_scope!(unsafe scope, opts);
    let Some(name_s) = v8::String::new_from_one_byte(scope, stable, v8::NewStringType::Normal)
    else {
        return;
    };
    set_element_attr_impl(scope, None, recv, name_s.into(), val, true);
}

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid handles, a non-null
// `FastApiOneByteString` matching `SeqOneByteString`, and a valid `options` ptr.
unsafe extern "C" fn fast_el_set_attr(
    recv: Local<v8::Object>,
    name: *const v8::fast_api::FastApiOneByteString,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        // SAFETY: `name` and `options` are non-null and valid for the duration of the call.
        let (bytes, opts) = unsafe { ((&*name).as_bytes(), &*options) };
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && let Ok(n_s) = std::str::from_utf8(bytes)
            && !n_s.is_empty()
            && n_s.is_ascii()
            && {
                let allow_upper = (brand & DOM_BRAND_SVG) != 0;
                !n_s.bytes().any(|b| {
                    (!allow_upper && b.is_ascii_uppercase())
                        || matches!(
                            b,
                            b'\t' | b'\n' | 0x0C | b'\r' | b' ' | 0 | b'/' | b'=' | b'>'
                        )
                })
            }
            && {
                let has_upper =
                    (brand & DOM_BRAND_SVG) != 0 && n_s.bytes().any(|b| b.is_ascii_uppercase());
                !is_special_set_attr_checked(n_s, has_upper) || n_s == "class"
            }
            && !n_s.starts_with("aria-")
        {
            // SAFETY: `opts` belongs to the currently entered isolate on this thread.
            let isolate = unsafe { opts.isolate_unchecked() };
            if let Some((existed, w)) =
                try_fast_set_attr_exec(isolate, nid, n_s, val, any_surrogate_attr_ever())
            {
                let is_class = n_s == "class";
                if !existed || w.has_reactions() || w.sh || (is_class && w.conn) {
                    finish_fast_set_attr_cold(recv, nid, bytes, is_class, existed, &w, opts);
                }
                return;
            }
        }
        fast_el_set_attr_slow(recv, bytes, val, opts);
    });
}

static FAST_EL_SET_ATTR_INFO: SyncCFunctionInfo = {
    use v8::fast_api::{CFunctionInfo, Int64Representation, Type};
    SyncCFunctionInfo(CFunctionInfo::new(
        Type::Void.as_info(),
        &[
            Type::V8Value.as_info(),
            Type::SeqOneByteString.as_info(),
            Type::V8Value.as_info(),
            Type::CallbackOptions.as_info(),
        ],
        Int64Representation::Number,
    ))
};

pub(crate) static FAST_EL_SET_ATTR: SyncCFunction = SyncCFunction::new(
    fast_el_set_attr as *const std::ffi::c_void,
    &FAST_EL_SET_ATTR_INFO,
);
