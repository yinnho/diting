//! Shadow-tree retargeting, composed-path filtering, and passive-target checks
//! split out of `event_hooks.rs`.

use super::event_hooks::any_shadow_roots;
use super::events_handlers::target_is_fully_active;
use crate::webidl::core::v8_util::{as_obj, evx_get, prop_i32, prop_obj};
use crate::webidl::fetch::blob_form::{get_prop, v8_str};
use v8::{self, Local};

pub(super) fn shadow_host_of_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !any_shadow_roots(scope) {
        return None;
    }
    if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(obj) {
        if (brand & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) == 0 {
            return None;
        }
        let host_nid = crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.shadow_host_of(nid))?;
        if host_nid < 0 {
            return None;
        }
        return crate::dom_wrapper::wrapper_get_fast(scope, host_nid).or_else(|| {
            let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            as_obj(super::dom_wrap_sel::wrap_nid_fast(scope, top_g, host_nid))
        });
    }
    if let Some(nid) = super::domcore_node::nid_i32(scope, obj) {
        let host_nid = crate::dom_direct::with_dom_tree_ref(scope, |h| h.shadow_host_of(nid))?;
        if host_nid >= 0 {
            return crate::dom_wrapper::wrapper_get_fast(scope, host_nid).or_else(|| {
                let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
                as_obj(super::dom_wrap_sel::wrap_nid_fast(scope, top_g, host_nid))
            });
        }
        return None;
    }
    if super::domcore_node::is_native_shadow_root(scope, global, obj.into()) {
        return prop_obj(scope, obj, "_host");
    }
    None
}

fn tree_scope_root_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if node.strict_equals(global.into()) {
        if let Some(doc) = prop_obj(scope, global, "document") {
            return doc;
        }
        return node;
    }
    let mut cur = node;
    for _ in 0..4096 {
        if shadow_host_of_obj(scope, global, cur).is_some() {
            return cur;
        }
        let Some(pn) = get_prop(scope, cur, "parentNode")
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .and_then(as_obj)
        else {
            return cur;
        };
        cur = pn;
    }
    cur
}

fn can_access_shadow_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    current_target: Local<'s, v8::Object>,
    shadow_root: Local<'_, v8::Object>,
) -> bool {
    let mut cur_root = tree_scope_root_obj(scope, global, current_target);
    for _ in 0..256 {
        if cur_root.strict_equals(shadow_root.into()) {
            return true;
        }
        let Some(host) = shadow_host_of_obj(scope, global, cur_root) else {
            return false;
        };
        cur_root = tree_scope_root_obj(scope, global, host);
    }
    false
}

pub(crate) fn path_has_shadow_root(
    scope: &mut v8::PinScope<'_, '_>,
    path: &[Local<'_, v8::Object>],
) -> bool {
    let has_sr = any_shadow_roots(scope);
    let has_if = crate::dom_wrapper::has_child_iframes(scope);
    if !has_sr && !has_if {
        return false;
    }
    let global = scope.get_current_context().global(scope);
    path.iter().any(|o| {
        // fast-path: packed DOM brand checks ShadowRoot bit directly; non-packed
        // objects fall back to `shadow_host_of_obj`.
        if let Some((_, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(*o) {
            if has_sr && (brand & crate::dom_wrapper::DOM_BRAND_SHADOW_ROOT) != 0 {
                return true;
            }
            return has_if && !target_is_fully_active(scope, global, *o);
        }
        (has_sr && shadow_host_of_obj(scope, global, *o).is_some())
            || (has_if && !target_is_fully_active(scope, global, *o))
    })
}

pub(crate) fn retarget_for_current<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    orig_target: Local<'s, v8::Object>,
    current_target: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if !any_shadow_roots(scope) {
        return orig_target;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(retargeted) =
        super::domcore_node_query::dom_retarget_nid_fast(scope, global, orig_target, current_target)
    {
        let Some(res_nid) = retargeted else {
            return orig_target;
        };
        if let Some(obj) = crate::dom_wrapper::wrapper_get_fast(scope, res_nid).or_else(|| {
            let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            as_obj(super::dom_wrap_sel::wrap_nid_fast(scope, top_g, res_nid))
        }) {
            return obj;
        }
    }
    let mut candidate = orig_target;
    for _ in 0..256 {
        let root = tree_scope_root_obj(scope, global, candidate);
        let Some(host) = shadow_host_of_obj(scope, global, root) else {
            return candidate;
        };
        if can_access_shadow_root(scope, global, current_target, root) {
            return candidate;
        }
        candidate = host;
    }
    candidate
}

pub(crate) fn retarget_value_for_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ev_obj: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(vo) = as_obj(val) else {
        return val;
    };
    if val.is_null() {
        return val;
    }
    let anchor = get_prop(scope, ev_obj, "currentTarget")
        .filter(|v| !v.is_null_or_undefined())
        .or_else(|| get_prop(scope, ev_obj, "target").filter(|v| !v.is_null_or_undefined()));
    let Some(ct) = anchor.and_then(as_obj) else {
        return val;
    };
    retarget_for_current(scope, vo, ct).into()
}

pub(crate) fn is_in_shadow_tree<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'s, v8::Object>,
) -> bool {
    if !any_shadow_roots(scope) {
        return false;
    }
    if let Some(in_sr) = super::domcore_node_query::dom_is_in_shadow_tree_fast(scope, obj) {
        return in_sr;
    }
    let nt = prop_i32(scope, obj, "nodeType").unwrap_or(0);
    if nt == 0 {
        return false;
    }
    let global = scope.get_current_context().global(scope);
    let root = tree_scope_root_obj(scope, global, obj);
    shadow_host_of_obj(scope, global, root).is_some()
}

pub(crate) fn is_default_passive_target(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    ty_str: &str,
) -> bool {
    if !matches!(ty_str, "touchstart" | "touchmove" | "wheel" | "mousewheel") {
        return false;
    }
    let global = scope.get_current_context().global(scope);
    if target.strict_equals(global.into()) {
        return true;
    }
    let fe_k = v8_str(scope, "frameElement");
    let u_k = v8_str(scope, "_url");
    if target.has_own_property(scope, fe_k.into()) == Some(true)
        && target.has_own_property(scope, u_k.into()) == Some(true)
    {
        return true;
    }
    let nt = prop_i32(scope, target, "nodeType").unwrap_or(0);
    if nt == 9 {
        return true;
    }
    if nt == 1 {
        let doc_opt = prop_obj(scope, target, "ownerDocument")
            .or_else(|| prop_obj(scope, global, "document"));
        if let Some(doc) = doc_opt
            && (get_prop(scope, doc, "documentElement")
                .is_some_and(|de| de.strict_equals(target.into()))
                || get_prop(scope, doc, "body").is_some_and(|b| b.strict_equals(target.into())))
        {
            return true;
        }
    }
    false
}

pub(crate) fn set_event_related_target(
    scope: &mut v8::PinScope<'_, '_>,
    ev_obj: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let global = scope.get_current_context().global(scope);
    if let Some(s) = evx_get(scope, ev_obj.into()) {
        let rk = v8_str(scope, "relatedTarget");
        if s.has_own_property(scope, rk.into()) == Some(true) {
            let _ = s.set(scope, rk.into(), val);
        }
    }
    super::uievent_api::set_internal_uievent_related_target(scope, global, ev_obj, val);
}

pub(crate) fn pre_dispatch_retarget_related<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ev_obj: Local<'_, v8::Object>,
    target: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let rel_from_evx = evx_get(scope, ev_obj.into())
        .and_then(|s| get_prop(scope, s, "relatedTarget"))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj);
    let rel_obj = rel_from_evx
        .or_else(|| super::uievent_api::internal_uievent_related_target(scope, global, ev_obj))?;
    if !is_in_shadow_tree(scope, rel_obj) {
        return None;
    }
    Some(retarget_for_current(scope, rel_obj, target))
}

pub(crate) fn visible_composed_path_for_current<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    path: &[Local<'s, v8::Object>],
    current_target: Local<'s, v8::Object>,
) -> Local<'s, v8::Array> {
    if !any_shadow_roots(scope) {
        let elems: Vec<Local<v8::Value>> = path.iter().map(|o| (*o).into()).collect();
        return v8::Array::new_with_elements(scope, &elems);
    }
    let global = scope.get_current_context().global(scope);
    let mut hidden_closed_roots: Vec<Local<'s, v8::Object>> = Vec::new();
    for &entry in path {
        if let Some(hidden) = super::domcore_node_query::dom_entry_is_hidden_closed_sr_fast(
            scope,
            global,
            entry,
            current_target,
        ) {
            if hidden {
                hidden_closed_roots.push(entry);
            }
            continue;
        }
        if shadow_host_of_obj(scope, global, entry).is_some() {
            let is_closed = super::domcore_node::nid_i32(scope, entry)
                .filter(|&n| n >= 0)
                .and_then(|nid| {
                    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                        h.0.shadow_root_info(diting_dom::NodeId::new(nid as u32))
                            .map(|info| matches!(info.mode, diting_dom::ShadowRootMode::Closed))
                    })
                    .flatten()
                })
                .unwrap_or_else(|| {
                    get_prop(scope, entry, "_mode")
                        .is_some_and(|v| v.to_rust_string_lossy(scope) == "closed")
                });
            if is_closed && !can_access_shadow_root(scope, global, current_target, entry) {
                hidden_closed_roots.push(entry);
            }
        }
    }
    if hidden_closed_roots.is_empty() {
        let elems: Vec<Local<v8::Value>> = path.iter().map(|o| (*o).into()).collect();
        return v8::Array::new_with_elements(scope, &elems);
    }
    let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(path.len());
    'outer: for &entry in path {
        let mut r = tree_scope_root_obj(scope, global, entry);
        for _ in 0..256 {
            if hidden_closed_roots
                .iter()
                .any(|cr| r.strict_equals((*cr).into()))
            {
                continue 'outer;
            }
            let Some(host) = shadow_host_of_obj(scope, global, r) else {
                break;
            };
            r = tree_scope_root_obj(scope, global, host);
        }
        elems.push(entry.into());
    }
    v8::Array::new_with_elements(scope, &elems)
}

pub(super) fn light_tree_contains(
    scope: &mut v8::PinScope<'_, '_>,
    ancestor: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    if let Some(found) =
        super::domcore_node_query::dom_light_tree_contains_fast(scope, ancestor, node)
    {
        return found;
    }
    let mut cur = Some(node);
    for _ in 0..4096 {
        let Some(c) = cur else {
            return false;
        };
        if c.strict_equals(ancestor.into()) {
            return true;
        }
        cur = get_prop(scope, c, "parentNode")
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .and_then(as_obj);
    }
    false
}
