//! Cross-realm `top_global` / patch-slot helpers for WebIDL callbacks and
//! Fast API slow paths that may execute while V8 is entered in an iframe
//! `child_ctx` (e.g. `CanvasRenderingContext2D`, `Node.prototype.textContent`,
//! or cross-realm DOM/scroll/CSSOM accessors).

use crate::dom_wrapper::{
    iframe_fast_has_win_free_ctor_proto, iframe_fast_is_clean_host_fn,
    iframe_fast_mark_realm_disposed, iframe_fast_proto_map_for_win,
    iframe_fast_record_clean_host_fn,
};
use crate::webidl::core::v8_util::{
    as_fn, as_obj, idx_arr, idx_obj, istr, priv_get, priv_get_arr, priv_key_bytes, prop_fn,
    prop_i32, prop_obj,
};
use crate::webidl::fetch::blob_form::get_prop;
use crate::webidl::finalize::finalize_window::read_patch_slot;
use v8::{Local, PropertyAttribute};

use super::iframe_proto::{
    PRIV_CHILD_PROTO_MAP, PRIV_CHILD_PROTO_PACKS, PRIV_PROTO_HAS_WIN_FREE_CTOR, PRIV_WIN_FREE_CTOR,
    host_proto_of, win_realm_id,
};

/// Resolve the top-level realm global from `scope`, avoiding extra lookups
/// whenever no child iframes exist in the current isolate.
#[inline]
pub(crate) fn top_global_of<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Object> {
    let cur_g = scope.get_current_context().global(scope);
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return cur_g;
    }
    super::iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g)
}

/// Read a `top_global` patch-slot entry safely even when `scope` is entered in
/// an iframe `child_ctx`.
#[inline]
pub(crate) fn read_top_patch_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    idx_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if !idx_val.is_int32() {
        return Some(Local::new(scope, idx_val));
    }
    let cur_g = scope.get_current_context().global(scope);
    let top_g = top_global_of(scope);
    if cur_g.strict_equals(top_g.into()) {
        return read_patch_slot(scope, idx_val);
    }
    let top_ctx = top_g.get_creation_context(scope)?;
    let tscope = &mut v8::ContextScope::new(scope, top_ctx);
    read_patch_slot(tscope, idx_val)
}

/// Find registered descendant `<iframe>` / `<frame>` elements under `root_nid`
/// (excluding `root_nid`). Uses the pure-Rust `IframeContextRegistry` fast path
/// when `< 32` NID-backed frames exist (zero V8 calls / `Set::as_array` allocs).
pub(crate) fn collect_descendant_iframe_nids(
    scope: &mut v8::PinScope<'_, '_>,
    top_g: Local<'_, v8::Object>,
    root_nid: i32,
) -> Vec<i32> {
    let fast_nids = super::iframe_context::with_registered_frames_fast(scope, |nids, non_nid| {
        (non_nid == 0 && nids.len() < 32).then(|| nids.to_vec())
    })
    .flatten();
    let reg_nids_opt = fast_nids.or_else(|| {
        let ir_st = crate::webidl::dom::domcore_node::sr_slot_arr(scope, top_g)
            .and_then(|a| a.get_index(scope, 5))
            .and_then(crate::webidl::core::v8_util::as_arr)?;
        let fregs = crate::webidl::core::v8_util::idx_set(scope, ir_st, 1)?;
        if fregs.size() == 0 {
            return Some(Vec::new());
        }
        let regs_arr = fregs.as_array(scope);
        let mut reg_nids: Vec<i32> = Vec::new();
        for ri in 0..regs_arr.length() {
            let Some(reg) = idx_arr(scope, regs_arr, ri) else {
                continue;
            };
            for i in 0..reg.length() {
                if reg_nids.len() >= 32 {
                    return None;
                }
                if let Some(f) = idx_obj(scope, reg, i)
                    && let Some(fnid) = crate::dom_wrapper::dom_node_nid(scope, f)
                    && fnid >= 0
                {
                    reg_nids.push(fnid);
                }
            }
        }
        Some(reg_nids)
    });
    if let Some(reg_nids) = reg_nids_opt {
        if reg_nids.is_empty() {
            return Vec::new();
        }
        let target = diting_dom::NodeId::new(root_nid as u32);
        return crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            let mut out = Vec::new();
            for fnid in reg_nids {
                let mut cur = rv
                    .get(diting_dom::NodeId::new(fnid as u32))
                    .and_then(|n| n.parent);
                for _ in 0..256 {
                    let Some(p) = cur else { break };
                    if p == target {
                        out.push(fnid);
                        break;
                    }
                    cur = rv.get(p).and_then(|n| n.parent);
                }
            }
            out
        })
        .unwrap_or_default();
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let Some(first) = rv
            .get(diting_dom::NodeId::new(root_nid as u32))
            .and_then(|n| n.first_child)
        else {
            return Vec::new();
        };
        let cap = rv.node_slot_count();
        let mut stack = Vec::with_capacity(16);
        let mut cur = Some(first);
        while let Some(cid) = cur {
            if stack.len() >= cap {
                break;
            }
            stack.push(cid);
            cur = rv.get(cid).and_then(|n| n.next_sibling);
        }
        let mut out = Vec::new();
        let mut steps = 0usize;
        while let Some(id) = stack.pop() {
            steps += 1;
            if steps > cap {
                break;
            }
            if let Some(node) = rv.get(id)
                && let diting_dom::NodeData::Element { name, .. } = &node.data
            {
                let loc = name.local.as_str();
                if loc.eq_ignore_ascii_case("iframe") || loc.eq_ignore_ascii_case("frame") {
                    out.push(id.raw() as i32);
                }
                let mut c = node.first_child;
                while let Some(cid) = c {
                    stack.push(cid);
                    c = rv.get(cid).and_then(|n| n.next_sibling);
                }
            }
        }
        out
    })
    .unwrap_or_default()
}

#[rustfmt::skip]
pub(super) const CHILD_BOUND_HOT: &[&str] = &[
    "addEventListener", "removeEventListener", "dispatchEvent", "postMessage",
    "setTimeout", "clearTimeout", "setInterval", "clearInterval",
    "requestAnimationFrame", "cancelAnimationFrame", "getComputedStyle",
];

#[rustfmt::skip]
pub(super) const CHILD_BOUND_LAZY: &[&str] = &[
    "when", "matchMedia", "getSelection", "fetch", "close", "focus", "blur",
    "scrollTo", "scroll", "scrollBy", "reportError", "queueMicrotask",
    "structuredClone", "atob", "btoa", "createImageBitmap",
    "requestIdleCallback", "cancelIdleCallback", "open", "stop", "print",
];

fn cb_child_bound_method_lazy(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    let Some(win) = as_obj(args.data()) else {
        return;
    };
    let holder = args.holder();
    let Some(child_ctx) = holder.get_creation_context(scope) else {
        return;
    };
    let cscope = &mut v8::ContextScope::new(scope, child_ctx);
    let Some(orig_fn) = win.get(cscope, key.into()).and_then(as_fn) else {
        return;
    };
    let len = prop_i32(cscope, orig_fn.into(), "length").unwrap_or(0);
    let tmpl = v8::FunctionTemplate::builder_raw(super::iframe_context::cb_child_method_forward)
        .data(orig_fn.into())
        .length(len)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(cscope);
    tmpl.remove_prototype();
    if let Some(f) = tmpl.get_function(cscope) {
        if let Ok(name_s) = Local::<v8::String>::try_from(key) {
            f.set_name(name_s);
        }
        crate::webidl::core::bootstrap::mark_native_direct(cscope, f.into(), None);
        rv.set(f.into());
    }
}

/// Install cold `Window`/`EventTarget` child-bound forwarders as V8 lazy data
/// properties on `child_proto` so same-origin iframe startup avoids eagerly
/// materializing ~11 lazy `win` Proxy wrappers and ~21 `FunctionTemplate`s.
pub(super) fn install_lazy_child_bound_methods(
    scope: &mut v8::PinScope<'_, '_>,
    child_proto: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    for &mname in CHILD_BOUND_LAZY {
        let name_v = istr(tc, mname.as_bytes());
        if win.has(tc, name_v.into()) != Some(true) {
            if tc.has_caught() {
                crate::webidl::core::v8_util::tc_reset_safe!(tc);
            }
            continue;
        }
        let _ = child_proto.set_lazy_data_property_with_data(
            tc,
            name_v.into(),
            cb_child_bound_method_lazy,
            win.into(),
            PropertyAttribute::NONE,
            v8::SideEffectType::HasNoSideEffect,
            v8::SideEffectType::HasSideEffect,
        );
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
        }
    }
}

struct FastScrubCtx<'s> {
    obj_ctor: Local<'s, v8::Object>,
    define_prop: Option<Local<'s, v8::Function>>,
    top_ctx_opt: Option<Local<'s, v8::Context>>,
    k_ctor: Local<'s, v8::String>,
    k_value: Local<'s, v8::String>,
    k_get: Local<'s, v8::String>,
    k_set: Local<'s, v8::String>,
    k_writable: Local<'s, v8::String>,
    k_enum: Local<'s, v8::String>,
    k_cfg: Local<'s, v8::String>,
    pk_fn_realm_win: Local<'s, v8::Private>,
    pk_disposed: Local<'s, v8::Private>,
}

#[inline]
fn is_on_event_key(scope: &v8::PinScope<'_, '_>, k: Local<'_, v8::Name>) -> bool {
    let Ok(s) = Local::<v8::String>::try_from(k) else {
        return false;
    };
    let mut buf = [0u8; 48];
    let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut buf) else {
        return false;
    };
    a.len() > 2 && a.starts_with("on") && a.bytes().all(|b| b.is_ascii_lowercase())
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn fast_desc_retains_dying_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    sc: &FastScrubCtx<'_>,
    fv: Local<'_, v8::Value>,
    win: Local<'_, v8::Object>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    rid: u32,
) -> bool {
    let Some(fv_obj) = as_obj(fv) else {
        return false;
    };
    if iframe_fast_is_clean_host_fn(scope, fv_obj) {
        return false;
    }
    if fv_obj.is_function() && !fv_obj.is_proxy() {
        let cctx = fv_obj.get_creation_context(scope);
        if child_ctx_opt.is_some_and(|cc| cctx.is_some_and(|c| c == cc)) {
            return true;
        }
        if sc
            .top_ctx_opt
            .is_some_and(|tcx| cctx.is_some_and(|c| c == tcx))
        {
            let Some(rw_obj) = fv_obj
                .get_private(scope, sc.pk_fn_realm_win)
                .filter(|v| !v.is_undefined())
                .and_then(as_obj)
            else {
                iframe_fast_record_clean_host_fn(scope, fv_obj);
                return false;
            };
            return rw_obj.strict_equals(win.into())
                || rw_obj
                    .get_private(scope, sc.pk_disposed)
                    .is_some_and(|v| !v.is_undefined() && v.boolean_value(scope));
        }
    }
    super::iframe_cleanup::is_val_from_iframe(scope, top_global, fv, Some(win), child_ctx_opt)
        || old_doc_opt.is_some_and(|d| fv_obj.strict_equals(d.into()))
        || (rid != 0
            && crate::dom_wrapper::dom_node_nid(scope, fv_obj)
                .filter(|&n| n >= 0)
                .is_some_and(|nid| crate::dom_wrapper::node_creation_realm(scope, nid) == rid))
}

#[inline]
fn restore_accessor_desc(
    scope: &mut v8::PinScope<'_, '_>,
    sc: &FastScrubCtx<'_>,
    cp: Local<'_, v8::Object>,
    k: Local<'_, v8::Value>,
    k_name: Local<'_, v8::Name>,
    hdesc: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let undef: Local<v8::Value> = v8::undefined(tc).into();
    let hget = hdesc.get(tc, sc.k_get.into()).unwrap_or(undef);
    let hset = hdesc.get(tc, sc.k_set.into()).unwrap_or(undef);
    let mut pdesc = v8::PropertyDescriptor::new_from_get_set(hget, hset);
    if let Some(ev) = hdesc.get(tc, sc.k_enum.into()) {
        pdesc.set_enumerable(ev.boolean_value(tc));
    }
    if let Some(cv) = hdesc.get(tc, sc.k_cfg.into()) {
        pdesc.set_configurable(cv.boolean_value(tc));
    }
    let restored = cp.define_property(tc, k_name, &pdesc) == Some(true);
    if !restored && let Some(def_fn) = sc.define_prop {
        let _ = def_fn.call(tc, sc.obj_ctor.into(), &[cp.into(), k, hdesc.into()]);
    }
    if tc.has_caught() {
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
}

/// Zero-`DescriptorArray::SortImpl` prototype scrubber: when frameworks like
/// Angular's `zone.js` patch 100+ `on*` accessors on `Document.prototype` /
/// `HTMLElement.prototype` / `SVGElement.prototype`, V8's `define_property`
/// accessor redefinition and `delete` trigger `OptimizeAsPrototype` ->
/// `MigrateSlowToFast` -> `DescriptorArray::SortImpl(N)` on EVERY key
/// (~10ms/iframe). Overwriting bulk `on*` accessors (`> 8`) via
/// `define_own_property(k, null, NONE)` hits V8's `TransitionToDataProperty`
/// (0.00ms, zero `SortImpl`), severs 100% of `cp -> child_ctx` GC cycles,
/// preserves `el.on* === null`, and keeps exact native descriptors for all
/// non-`on*` accessors and small patches.
#[allow(clippy::too_many_arguments)]
fn scrub_child_proto_iframe_props_fast(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    sc: &FastScrubCtx<'_>,
    cp: Local<'_, v8::Object>,
    host_proto_opt: Option<Local<'_, v8::Object>>,
    win: Local<'_, v8::Object>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    rid: u32,
) {
    let Some(keys) = cp.get_own_property_names(
        scope,
        v8::GetPropertyNamesArgs {
            property_filter: v8::PropertyFilter::ALL_PROPERTIES,
            ..Default::default()
        },
    ) else {
        return;
    };
    let n = keys.length();
    if n == 0 {
        return;
    }
    let check = |tc: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>| -> bool {
        v.is_object()
            && fast_desc_retains_dying_iframe(
                tc,
                top_global,
                sc,
                v,
                win,
                child_ctx_opt,
                old_doc_opt,
                rid,
            )
    };
    v8::tc_scope!(let tc, scope);
    let mut on_accessors: Vec<(Local<v8::Value>, Local<v8::Name>, Local<v8::Object>)> = Vec::new();
    let mut other_accessors: Vec<(Local<v8::Value>, Local<v8::Name>, Local<v8::Object>)> =
        Vec::new();
    let mut to_delete: Vec<(Local<v8::Value>, Local<v8::Name>)> = Vec::new();
    for idx in 0..n {
        let Some(k) = keys.get_index(tc, idx) else {
            continue;
        };
        if k.strict_equals(sc.k_ctor.into()) {
            continue;
        }
        let Ok(k_name) = Local::<v8::Name>::try_from(k) else {
            continue;
        };
        let desc_opt = cp.get_own_property_descriptor(tc, k_name).and_then(as_obj);
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            continue;
        }
        let Some(desc) = desc_opt else { continue };
        let retains = if let Some(gv) = desc.get(tc, sc.k_get.into())
            && !gv.is_undefined()
        {
            check(tc, gv)
                || desc
                    .get(tc, sc.k_set.into())
                    .is_some_and(|sv| check(tc, sv))
        } else if let Some(vv) = desc.get(tc, sc.k_value.into())
            && !vv.is_undefined()
        {
            check(tc, vv)
        } else {
            desc.get(tc, sc.k_set.into())
                .is_some_and(|sv| check(tc, sv))
        };
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
        }
        if !retains {
            continue;
        }
        let host_desc_opt = host_proto_opt.and_then(|hp| {
            let d = hp.get_own_property_descriptor(tc, k_name).and_then(as_obj);
            if tc.has_caught() {
                crate::webidl::core::v8_util::tc_reset_safe!(tc);
                None
            } else {
                d
            }
        });
        if let Some(hdesc) = host_desc_opt {
            let hget = hdesc.get(tc, sc.k_get.into());
            let hset = hdesc.get(tc, sc.k_set.into());
            let is_data =
                hget.is_none_or(|v| v.is_undefined()) && hset.is_none_or(|v| v.is_undefined());
            if is_data {
                let mut restored = false;
                if let Some(hval) = hdesc.get(tc, sc.k_value.into()) {
                    let mut attrs = PropertyAttribute::NONE;
                    if hdesc
                        .get(tc, sc.k_writable.into())
                        .is_some_and(|v| !v.boolean_value(tc))
                    {
                        attrs = attrs | PropertyAttribute::READ_ONLY;
                    }
                    if hdesc
                        .get(tc, sc.k_enum.into())
                        .is_some_and(|v| !v.boolean_value(tc))
                    {
                        attrs = attrs | PropertyAttribute::DONT_ENUM;
                    }
                    if hdesc
                        .get(tc, sc.k_cfg.into())
                        .is_some_and(|v| !v.boolean_value(tc))
                    {
                        attrs = attrs | PropertyAttribute::DONT_DELETE;
                    }
                    restored = cp.define_own_property(tc, k_name, hval, attrs) == Some(true);
                }
                if !restored && let Some(def_fn) = sc.define_prop {
                    let _ = def_fn.call(tc, sc.obj_ctor.into(), &[cp.into(), k, hdesc.into()]);
                }
                if tc.has_caught() {
                    crate::webidl::core::v8_util::tc_reset_safe!(tc);
                }
            } else if is_on_event_key(tc, k_name) {
                on_accessors.push((k, k_name, hdesc));
            } else {
                other_accessors.push((k, k_name, hdesc));
            }
        } else {
            to_delete.push((k, k_name));
        }
    }
    for (k, k_name, hdesc) in other_accessors {
        restore_accessor_desc(tc, sc, cp, k, k_name, hdesc);
    }
    if on_accessors.len() > 8 {
        let nl: Local<v8::Value> = v8::null(tc).into();
        for (k, k_name, hdesc) in on_accessors {
            let cleared =
                cp.define_own_property(tc, k_name, nl, PropertyAttribute::NONE) == Some(true);
            if tc.has_caught() {
                crate::webidl::core::v8_util::tc_reset_safe!(tc);
            }
            if !cleared {
                restore_accessor_desc(tc, sc, cp, k, k_name, hdesc);
            }
        }
    } else {
        for (k, k_name, hdesc) in on_accessors {
            restore_accessor_desc(tc, sc, cp, k, k_name, hdesc);
        }
    }
    if to_delete.len() > 8 {
        let undef: Local<v8::Value> = v8::undefined(tc).into();
        for (k, k_name) in to_delete {
            let cleared = cp.define_own_property(tc, k_name, undef, PropertyAttribute::DONT_ENUM)
                == Some(true);
            if tc.has_caught() {
                crate::webidl::core::v8_util::tc_reset_safe!(tc);
            }
            if !cleared {
                let _ = cp.delete(tc, k);
                if tc.has_caught() {
                    crate::webidl::core::v8_util::tc_reset_safe!(tc);
                }
            }
        }
    } else {
        for (k, _) in to_delete {
            let _ = cp.delete(tc, k);
            if tc.has_caught() {
                crate::webidl::core::v8_util::tc_reset_safe!(tc);
            }
        }
    }
}

/// Fast zero-`SortImpl` replacement for `clear_child_proto_map` used during
/// iframe disposal (`iframe_context::dispose_for_win_depth`).
pub(super) fn clear_child_proto_map_fast(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
) {
    let cur_g = scope.get_current_context().global(scope);
    let top_global =
        super::iframe_context::top_global_for_child_global(scope, cur_g).unwrap_or(cur_g);
    if !cur_g.strict_equals(top_global.into())
        && let Some(top_ctx) = top_global.get_creation_context(scope)
    {
        let top_scope = &mut v8::ContextScope::new(scope, top_ctx);
        clear_child_proto_map_fast_in_top(top_scope, top_global, win);
        return;
    }
    clear_child_proto_map_fast_in_top(scope, top_global, win);
}

fn clear_child_proto_map_fast_in_top(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    let Some(map) = iframe_fast_proto_map_for_win(scope, win) else {
        super::iframe_proto::clear_child_proto_map(scope, win);
        return;
    };
    let rid = win_realm_id(scope, win);
    let nl: Local<v8::Value> = v8::null(scope).into();
    if map.size() > 0 {
        let obj_ctor = prop_obj(scope, top_global, "Object");
        let top_obj_proto = obj_ctor.and_then(|c| get_prop(scope, c, "prototype"));
        let top_err_proto =
            prop_obj(scope, top_global, "Error").and_then(|c| get_prop(scope, c, "prototype"));
        let child_ctx_opt = super::iframe_context::existing_child_context_for_win(scope, win);
        let old_doc_opt = prop_obj(scope, win, "document");
        let ck = istr(scope, b"constructor");
        let scrub_ctx = obj_ctor.map(|oc| FastScrubCtx {
            obj_ctor: oc,
            define_prop: prop_fn(scope, oc, "defineProperty"),
            top_ctx_opt: top_global.get_creation_context(scope),
            k_ctor: ck,
            k_value: istr(scope, b"value"),
            k_get: istr(scope, b"get"),
            k_set: istr(scope, b"set"),
            k_writable: istr(scope, b"writable"),
            k_enum: istr(scope, b"enumerable"),
            k_cfg: istr(scope, b"configurable"),
            pk_fn_realm_win: priv_key_bytes(scope, super::iframe_win_native::PRIV_FN_REALM_WIN),
            pk_disposed: priv_key_bytes(scope, super::iframe_context::PRIV_IFRAME_DISPOSED),
        });
        let kv = map.as_array(scope);
        v8::tc_scope!(let tc, scope);
        let mut i = 0u32;
        while i + 1 < kv.length() {
            let host_v = kv.get_index(tc, i);
            let cp_opt = idx_obj(tc, kv, i + 1);
            i += 2;
            let Some(cp) = cp_opt else {
                continue;
            };
            let host_proto_opt = host_v.and_then(as_obj);
            if let Some(cur_p) = cp.get_prototype(tc)
                && !cur_p.is_null_or_undefined()
                && !top_obj_proto.is_some_and(|op| cur_p.strict_equals(op))
                && !top_err_proto.is_some_and(|ep| cur_p.strict_equals(ep))
            {
                let parent_in_map = host_proto_of(tc, cur_p)
                    .and_then(|hp| map.get(tc, hp.into()))
                    .is_some_and(|mapped| mapped.strict_equals(cur_p));
                if !parent_in_map {
                    let is_err_root = host_proto_opt
                        .and_then(|ho| ho.get_prototype(tc))
                        .is_some_and(|hp| top_err_proto.is_some_and(|ep| hp.strict_equals(ep)));
                    let target_proto = if is_err_root {
                        top_err_proto.or(top_obj_proto).unwrap_or(nl)
                    } else {
                        top_obj_proto.unwrap_or(nl)
                    };
                    if !cur_p.strict_equals(target_proto) {
                        let _ = cp.set_prototype(tc, target_proto);
                        if tc.has_caught() {
                            crate::webidl::core::v8_util::tc_reset_safe!(tc);
                        }
                    }
                }
            }
            let mut keep_ctor = iframe_fast_has_win_free_ctor_proto(tc, cp).unwrap_or_else(|| {
                priv_get(tc, cp, PRIV_PROTO_HAS_WIN_FREE_CTOR).is_some_and(|v| v.boolean_value(tc))
            });
            if !keep_ctor && let Some(hp) = host_proto_opt {
                for cname in [
                    b"DOMException" as &[u8],
                    b"MessageEvent",
                    b"Blob",
                    b"CSSStyleDeclaration",
                    b"CSSRule",
                    b"CSSStyleRule",
                ] {
                    let ck_n = istr(tc, cname);
                    if top_global
                        .get(tc, ck_n.into())
                        .and_then(as_obj)
                        .and_then(|c| c.get(tc, istr(tc, b"prototype").into()))
                        .is_some_and(|p| p.strict_equals(hp.into()))
                    {
                        let _ = win.get(tc, ck_n.into());
                        if tc.has_caught() {
                            crate::webidl::core::v8_util::tc_reset_safe!(tc);
                        }
                        keep_ctor = iframe_fast_has_win_free_ctor_proto(tc, cp).unwrap_or(false);
                        break;
                    }
                }
            }
            let keep_ctor = keep_ctor && {
                let ok = cp
                    .get(tc, ck.into())
                    .and_then(as_obj)
                    .is_some_and(|co| priv_get(tc, co, PRIV_WIN_FREE_CTOR).is_some());
                if tc.has_caught() {
                    crate::webidl::core::v8_util::tc_reset_safe!(tc);
                    false
                } else {
                    ok
                }
            };
            if let Some(ref sc) = scrub_ctx {
                scrub_child_proto_iframe_props_fast(
                    tc,
                    top_global,
                    sc,
                    cp,
                    host_proto_opt,
                    win,
                    child_ctx_opt,
                    old_doc_opt,
                    rid,
                );
            }
            if !keep_ctor && cp.has_own_property(tc, ck.into()) == Some(true) {
                let _ = cp.delete(tc, ck.into());
                if tc.has_caught() {
                    crate::webidl::core::v8_util::tc_reset_safe!(tc);
                }
            }
        }
    }
    if let Some(packs) = priv_get_arr(scope, win, PRIV_CHILD_PROTO_PACKS) {
        for i in 0..packs.length() {
            if let Some(pack) = idx_arr(scope, packs, i) {
                for j in 0..4 {
                    let _ = pack.set_index(scope, j, nl);
                }
            }
        }
        let ppk = priv_key_bytes(scope, PRIV_CHILD_PROTO_PACKS);
        let _ = win.delete_private(scope, ppk);
    }
    let pk = priv_key_bytes(scope, PRIV_CHILD_PROTO_MAP);
    let _ = win.delete_private(scope, pk);
    if rid != 0 {
        iframe_fast_mark_realm_disposed(scope, rid);
        crate::dom_wrapper::mark_creation_realm_disposed(scope, rid);
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::sync::atomic::Ordering;

    use diting_dom::DomTree;

    use crate::webidl::core::v8_util::{priv_set, prop_obj};
    use crate::webidl::cssom::css_decl;
    use crate::webidl::dom::domcore_elem_attr::FAST_EL_SET_ATTR_HITS;
    use crate::webidl::dom::domcore_elem_fast_api as dfa;
    use crate::webidl::perf::perf_api::FAST_PERF_NOW_HITS;
    use crate::webidl::security::trusted_types_sinks::ext as tt;

    fn boot_full_vm_ex(with_mock_csp: bool) -> diting_runtime::Vm {
        crate::init_runtime();
        let mut vm = diting_runtime::Vm::new();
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
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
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
        });
        if with_mock_csp {
            vm.eval_string(
                r#"
                globalThis.__mockOps = {
                    op_fetch_url: () => null,
                    op_csp_check_policy: (reqJson, _a, kind) => {
                        if (kind !== '__csp_check_iframe__') return '';
                        const req = JSON.parse(reqJson);
                        const hasTt = (req.metaPolicies || []).some((p) => p.includes('require-trusted-types-for'));
                        const isTt = req.kind === 'tt-sink' && hasTt;
                        return JSON.stringify({ blocked: isTt, ttEnforced: isTt, ttReportOnly: false, violations: [] });
                    },
                };
                "#,
            )
            .unwrap();
        }
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            if with_mock_csp && let Some(ops) = prop_obj(scope, g, "__mockOps") {
                priv_set(scope, g, crate::webidl::core::v8_util::PRIV_OPS, ops.into());
            }
            crate::webidl::run_diting_init(scope, g, true);
            if with_mock_csp {
                crate::webidl::security::csp_report::ensure_ops_fetch_hooked(scope, g);
            }
        });
        vm
    }

    #[derive(Clone, Copy)]
    struct HitSnapshot {
        perf_now: usize,
        node_type: usize,
        is_connected: usize,
        node_value_set: usize,
        text_content_set: u64,
        node_contains: usize,
        has_child_nodes: usize,
        class_name_set: usize,
        id_set: usize,
        set_attr: usize,
        set_attr_ns: usize,
        rm_attr: usize,
        rm_attr_ns: usize,
        has_attr: usize,
        has_attrs: usize,
        matches: usize,
        child_elem_count: usize,
        append: usize,
        remove: usize,
        cd_data_set: usize,
        input_checked_set: usize,
        input_value_set: usize,
        dtl_add: usize,
        dtl_remove: usize,
        dtl_contains: usize,
        dtl_length: usize,
        css_set_prop: usize,
        css_csstext: usize,
        css_hot_prop: usize,
        domrect: usize,
    }

    fn snap_hits() -> HitSnapshot {
        let dtl = dfa::dtl_hit_counts();
        HitSnapshot {
            perf_now: FAST_PERF_NOW_HITS.load(Ordering::Relaxed),
            node_type: dfa::EXTRA_FAST_HIT_COUNTS[6].load(Ordering::Relaxed),
            is_connected: dfa::EXTRA_FAST_HIT_COUNTS[7].load(Ordering::Relaxed),
            node_value_set: dfa::CORE_FAST_HIT_COUNTS[3].load(Ordering::Relaxed),
            text_content_set: tt::TT_TC_FAST_HITS.load(Ordering::Relaxed),
            node_contains: dfa::GEOM_FAST_HIT_COUNTS[1].load(Ordering::Relaxed),
            has_child_nodes: dfa::CORE_FAST_HIT_COUNTS[4].load(Ordering::Relaxed),
            class_name_set: dfa::CORE_FAST_HIT_COUNTS[0].load(Ordering::Relaxed),
            id_set: dfa::CORE_FAST_HIT_COUNTS[1].load(Ordering::Relaxed),
            set_attr: FAST_EL_SET_ATTR_HITS.load(Ordering::Relaxed),
            set_attr_ns: dfa::EXTRA_FAST_HIT_COUNTS[0].load(Ordering::Relaxed),
            rm_attr: dfa::CORE_FAST_HIT_COUNTS[2].load(Ordering::Relaxed),
            rm_attr_ns: dfa::EXTRA_FAST_HIT_COUNTS[1].load(Ordering::Relaxed),
            has_attr: dfa::GEOM_FAST_HIT_COUNTS[2].load(Ordering::Relaxed),
            has_attrs: dfa::GEOM_FAST_HIT_COUNTS[3].load(Ordering::Relaxed),
            matches: dfa::GEOM_FAST_HIT_COUNTS[0].load(Ordering::Relaxed),
            child_elem_count: dfa::CORE_FAST_HIT_COUNTS[5].load(Ordering::Relaxed),
            append: dfa::CORE_FAST_HIT_COUNTS[6].load(Ordering::Relaxed),
            remove: dfa::EXTRA_FAST_HIT_COUNTS[2].load(Ordering::Relaxed),
            cd_data_set: dfa::EXTRA_FAST_HIT_COUNTS[3].load(Ordering::Relaxed),
            input_checked_set: dfa::EXTRA_FAST_HIT_COUNTS[4].load(Ordering::Relaxed),
            input_value_set: dfa::EXTRA_FAST_HIT_COUNTS[5].load(Ordering::Relaxed),
            dtl_add: dtl[0],
            dtl_remove: dtl[1],
            dtl_contains: dfa::dtl_contains_fast_hits(),
            dtl_length: dtl[2],
            css_set_prop: css_decl::fast_api::FAST_CSS_SET_PROP_HITS.load(Ordering::Relaxed),
            css_csstext: css_decl::fast_api::FAST_CSS_CSSTEXT_HITS.load(Ordering::Relaxed),
            css_hot_prop: css_decl::props_fast::FAST_HOT_PROP_HITS.load(Ordering::Relaxed),
            domrect: dfa::GEOM_FAST_HIT_COUNTS[5].load(Ordering::Relaxed),
        }
    }

    #[test]
    fn top_realm_fast_api_hit_rates_including_wave17a_additions() {
        let mut vm = boot_full_vm_ex(false);
        let setup = vm
            .eval_string(
                r#"
                (() => {
                    globalThis.__bench = function(n) {
                        const doc = document;
                        const parent = doc.createElement('div');
                        doc.body.appendChild(parent);
                        const el = doc.createElement('div');
                        el.className = 'seed';
                        const child = doc.createElement('span');
                        parent.appendChild(el);
                        parent.appendChild(child);
                        const txt = doc.createTextNode('init');
                        el.appendChild(txt);
                        const svg = doc.createElementNS('http://www.w3.org/2000/svg', 'circle');
                        parent.appendChild(svg);
                        const inp = doc.createElement('input');
                        inp.type = 'text';
                        parent.appendChild(inp);
                        const chk = doc.createElement('input');
                        chk.type = 'checkbox';
                        parent.appendChild(chk);
                        const cl = el.classList;
                        const st = el.style;
                        const rect = new DOMRect(1, 2, 30, 40);
                        const mov = doc.createElement('b');

                        let acc = 0;
                        for (let i = 0; i < n; i++) {
                            acc += performance.now() >= 0 ? 1 : 0;
                            acc += el.nodeType;
                            acc += el.isConnected ? 1 : 0;
                            txt.nodeValue = (i & 1) ? 'a' : 'b';
                            child.textContent = (i & 1) ? 'x' : 'y';
                            acc += parent.contains(el) ? 1 : 0;
                            acc += parent.hasChildNodes() ? 1 : 0;
                            el.className = (i & 1) ? 'foo bar' : 'foo baz';
                            el.id = (i & 1) ? 'id1' : 'id2';
                            svg.setAttribute('cx', (i & 63) + 0.5);
                            svg.setAttribute('aria-label', (i & 1) ? 'x-axis' : 'y-axis');
                            el.setAttributeNS(null, 'data-ns', (i & 1) ? '1' : '2');
                            acc += el.hasAttribute('data-ns') ? 1 : 0;
                            acc += el.hasAttributes() ? 1 : 0;
                            acc += el.matches('.foo') ? 1 : 0;
                            el.removeAttribute('data-rm');
                            el.removeAttributeNS(null, 'data-ns');
                            acc += parent.childElementCount;
                            parent.append(mov);
                            mov.remove();
                            txt.data = (i & 1) ? 'd1' : 'd2';
                            chk.checked = (i & 1) === 0;
                            acc += chk.checked ? 1 : 0;
                            inp.value = (i & 1) ? 'v1' : 'v2';
                            cl.add('tok');
                            acc += cl.contains('tok') ? 1 : 0;
                            acc += cl.length;
                            cl.remove('tok');
                            st.setProperty('width', (i & 31) + 'px');
                            st.cssText = 'display: block;';
                            st.display = (i & 1) ? 'block' : 'none';
                            acc += rect.x + rect.width;
                        }
                        parent.remove();
                        return acc > 0 ? 'OK' : 'BAD';
                    };
                    globalThis.__bench(5000);
                    return 'READY';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(setup, "READY");

        const N: usize = 6_000;
        let before = snap_hits();
        let res = vm.eval_string(&format!("globalThis.__bench({N})")).unwrap();
        let after = snap_hits();
        assert_eq!(res, "OK");

        let rows: [(&str, usize, usize); 29] = [
            ("Performance.now", after.perf_now - before.perf_now, N),
            ("Node.nodeType", after.node_type - before.node_type, N),
            (
                "Node.isConnected",
                after.is_connected - before.is_connected,
                N,
            ),
            (
                "Node.nodeValue=",
                after.node_value_set - before.node_value_set,
                N,
            ),
            (
                "Node.textContent=",
                (after.text_content_set - before.text_content_set) as usize,
                N,
            ),
            (
                "Node.contains",
                after.node_contains - before.node_contains,
                N,
            ),
            (
                "Node.hasChildNodes",
                after.has_child_nodes - before.has_child_nodes,
                N,
            ),
            (
                "Element.className=",
                after.class_name_set - before.class_name_set,
                N,
            ),
            ("Element.id=", after.id_set - before.id_set, N),
            (
                "Element.setAttribute(flt+ar)",
                after.set_attr - before.set_attr,
                2 * N,
            ),
            (
                "Element.setAttributeNS",
                after.set_attr_ns - before.set_attr_ns,
                N,
            ),
            ("Element.removeAttribute", after.rm_attr - before.rm_attr, N),
            (
                "Element.removeAttributeNS",
                after.rm_attr_ns - before.rm_attr_ns,
                N,
            ),
            ("Element.hasAttribute", after.has_attr - before.has_attr, N),
            (
                "Element.hasAttributes",
                after.has_attrs - before.has_attrs,
                N,
            ),
            ("Element.matches", after.matches - before.matches, N),
            (
                "Element.childElementCount",
                after.child_elem_count - before.child_elem_count,
                N,
            ),
            ("Element.append", after.append - before.append, N),
            ("Element.remove", after.remove - before.remove, N),
            (
                "CharacterData.data=",
                after.cd_data_set - before.cd_data_set,
                N,
            ),
            (
                "HTMLInputElement.checked=",
                after.input_checked_set - before.input_checked_set,
                N,
            ),
            (
                "HTMLInputElement.value=",
                after.input_value_set - before.input_value_set,
                N,
            ),
            ("DOMTokenList.add", after.dtl_add - before.dtl_add, N),
            (
                "DOMTokenList.remove",
                after.dtl_remove - before.dtl_remove,
                N,
            ),
            (
                "DOMTokenList.contains",
                after.dtl_contains - before.dtl_contains,
                N,
            ),
            (
                "DOMTokenList.length",
                after.dtl_length - before.dtl_length,
                N,
            ),
            (
                "CSSStyleDecl.setProperty",
                after.css_set_prop - before.css_set_prop,
                N,
            ),
            (
                "CSSStyleDecl.cssText=",
                after.css_csstext - before.css_csstext,
                N,
            ),
            (
                "CSSStyleDecl.display=",
                after.css_hot_prop - before.css_hot_prop,
                N,
            ),
        ];
        let mut failed = Vec::new();
        for (label, hits, expected) in rows {
            eprintln!("  {label:<28} {hits:>6}/{expected}");
            if hits < (expected * 80) / 100 {
                failed.push(format!("{label}: {hits}/{expected}"));
            }
        }
        let rect_hits = after.domrect - before.domrect;
        eprintln!("  {:<28} {:>6}/{}", "DOMRect.x+width", rect_hits, 2 * N);
        if rect_hits < (2 * N * 80) / 100 {
            failed.push(format!("DOMRect: {rect_hits}/{}", 2 * N));
        }
        assert!(failed.is_empty(), "low Fast API hit rates: {failed:?}");
    }

    #[test]
    fn iframe_dom_svg_observers_scroll_and_trusted_types_parity() {
        let mut vm = boot_full_vm_ex(true);
        let res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    const iw = fr.contentWindow;
                    const idoc = fr.contentDocument;

                    const inner = iw.eval(`
                        (() => {
                            const div = document.createElement('div');
                            document.body.appendChild(div);

                            // SVG float setAttribute parity against JS String(f)
                            const svg = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
                            for (const v of [0, -0, 1, -42, 0.5, 123.456789, 0.1 + 0.2, 1e-6, 1e-7, 1e15, 1e21, NaN, Infinity]) {
                                svg.setAttribute('cx', v);
                                if (svg.getAttribute('cx') !== String(v)) {
                                    throw new Error('float setAttribute mismatch for ' + v + ': got ' + svg.getAttribute('cx'));
                                }
                            }
                            if (svg.namespaceURI !== 'http://www.w3.org/2000/svg') throw new Error('svg ns mismatch');
                            if (div.namespaceURI !== 'http://www.w3.org/1999/xhtml') throw new Error('html ns mismatch');

                            // Cached Attr detachment on removeAttribute
                            div.setAttribute('data-det', '1');
                            const attrNode = div.getAttributeNode('data-det');
                            if (!attrNode || attrNode.ownerElement !== div) throw new Error('attrNode missing');
                            div.removeAttribute('data-det');
                            if (attrNode.ownerElement !== null) throw new Error('cached Attr not detached!');

                            // MutationObserver records inside iframe
                            const records = [];
                            const mo = new MutationObserver((rs) => { for (const r of rs) records.push(r.type + ':' + (r.attributeName || '')); });
                            mo.observe(div, { attributes: true, childList: true, characterData: true, subtree: true });
                            div.setAttribute('data-mo', 'v1');
                            div.className = 'c1';
                            div.classList.add('c2');
                            div.style.display = 'flex';
                            const sp = document.createElement('span');
                            div.append(sp);
                            const tx = document.createTextNode('hi');
                            sp.appendChild(tx);
                            tx.nodeValue = 'bye';
                            sp.remove();
                            for (const r of mo.takeRecords()) records.push(r.type + ':' + (r.attributeName || ''));
                            mo.disconnect();
                            if (!records.includes('attributes:data-mo') || !records.includes('attributes:class')
                                || !records.includes('attributes:style') || !records.includes('childList:')
                                || !records.includes('characterData:')) {
                                throw new Error('missing MO records: ' + JSON.stringify(records));
                            }

                            // Detached SVG append + childElementCount + hasChildNodes inside iframe
                            const g = document.createElementNS('http://www.w3.org/2000/svg', 'g');
                            for (let i = 0; i < 100; i++) {
                                const p = document.createElementNS('http://www.w3.org/2000/svg', 'path');
                                p.setAttribute('d', 'M0,0L' + i + ',' + (i + 0.5));
                                g.append(p);
                            }
                            if (g.childElementCount !== 100 || !g.hasChildNodes()) {
                                throw new Error('detached svg append failed: ' + g.childElementCount);
                            }

                            // Iframe scrollTop writes resolve top_global cleanly without throwing
                            document.documentElement.scrollTop = 0;
                            div.scrollTop = 0;

                            // Trusted Types test harness prepared before meta CSP
                            globalThis.__runTtTest = function() {
                                const sc = document.createElement('script');
                                let errAttr = 'NO_THROW';
                                try {
                                    sc.setAttribute('src', 'https://evil.test/x.js');
                                } catch (e) {
                                    errAttr = (e && e.name) + ':' + (e && e.message);
                                }
                                let errAttrNs = 'NO_THROW';
                                try {
                                    sc.setAttributeNS(null, 'src', 'https://evil.test/y.js');
                                } catch (e) {
                                    errAttrNs = (e && e.name) + ':' + (e && e.message);
                                }
                                sc.setAttributeNS(null, 'SRC', 'https://ok.test/upper.js');
                                if (sc.getAttributeNS(null, 'SRC') !== 'https://ok.test/upper.js') {
                                    throw new Error('uppercase setAttributeNS should succeed');
                                }
                                const isTe = (s) => s.startsWith('TypeError:') && s.includes('requires');
                                if (!isTe(errAttr) || !isTe(errAttrNs)) {
                                    throw new Error('TT enforcement missed: ' + JSON.stringify({ errAttr, errAttrNs }));
                                }
                                return 'TT_OK';
                            };
                            return 'INNER_OK';
                        })()
                    `);
                    if (inner !== 'INNER_OK') throw new Error('inner=' + inner);

                    const meta = idoc.createElement('meta');
                    meta.setAttribute('http-equiv', 'Content-Security-Policy');
                    meta.setAttribute('content', "require-trusted-types-for 'script'");
                    idoc.head.appendChild(meta);
                    const ttOut = iw.__runTtTest();
                    fr.remove();
                    return ttOut;
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "TT_OK");
    }
}
