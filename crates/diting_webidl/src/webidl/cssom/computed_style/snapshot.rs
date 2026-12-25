//! Direct `LayoutStyleHost` single-property fast path and full-snapshot refresh helpers
//! for `computed_style_d1q.rs`.

use crate::webidl::core::v8_util::set_prop_bool;
use v8::Local;

use super::{
    cs_elem_snapshot_definitely_empty, mark_cs_elem_snapshot_populated, rendered_own_prop,
};
use crate::webidl::core::bootstrap::current_mutation_epoch;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};

pub(super) enum FastPropOutcome {
    Hit(String),
    SnapshotFreshMiss,
    NeedsRefresh,
}

fn build_prop_arg2(prop: &str, arg2_base: &str, style_only: bool) -> String {
    let mut out = String::with_capacity(prop.len() + arg2_base.len() + 12);
    out.push_str(prop);
    if !arg2_base.is_empty() {
        if !arg2_base.starts_with('|') {
            out.push('|');
        }
        out.push_str(arg2_base);
    }
    if style_only {
        out.push_str("|style_only");
    }
    out
}

pub(super) fn el_nid_and_arg2(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
) -> Option<(u32, String)> {
    let el_o = Local::<v8::Object>::try_from(el)
        .ok()
        .filter(|_| !el.is_null_or_undefined())?;
    let nid_i = crate::dom_wrapper::dom_node_nid(scope, el_o)?;
    if nid_i < 0 {
        return None;
    }
    let has_iframes = crate::dom_wrapper::has_child_iframes(scope);
    let vp_suffix = if has_iframes {
        let nid_v: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
        let is_main_conn = crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(nid_i))
            .unwrap_or(false)
            || crate::webidl::dom::domcore_node::main_doc_connected_fast(scope, global, nid_v)
                .is_some();
        if !is_main_conn {
            get_prop(scope, el_o, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .filter(|d| get_prop(scope, *d, "_iframeEl").is_some_and(|v| v.is_object()))
                .and_then(|_| call_global(scope, global, "_ditingIframeViewport", &[el]))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ivp| get_prop(scope, ivp, "arg"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        } else {
            None
        }
    } else {
        None
    };
    let arg2 = match (pseudo_name, vp_suffix) {
        (Some(p), Some(vp)) => format!("{p}|vp={vp}"),
        (None, Some(vp)) => format!("|vp={vp}"),
        (Some(p), None) => p.to_string(),
        (None, None) => String::new(),
    };
    Some((nid_i as u32, arg2))
}

pub(crate) fn current_snapshot_epoch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> f64 {
    current_mutation_epoch(scope, global)
        + crate::webidl::anim::anim_custom_sync::current_anim_override_epoch(scope, global)
}

pub(super) fn try_fast_prop_lookup(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_ref: Option<&str>,
    snapshot: Local<'_, v8::Object>,
    kebab: &str,
    need_layout: bool,
) -> FastPropOutcome {
    // Fast path for unpopulated element snapshots: skip `current_snapshot_epoch`
    // and V8 `snapshot.epoch` / `snapshot.hasLayout` lookups completely and go
    // straight to the single-property Rust cascade lookup.
    let direct_ok = !kebab.is_empty()
        && !kebab.starts_with("--")
        && !kebab.starts_with('_')
        && kebab.bytes().all(|b| b.is_ascii_lowercase() || b == b'-');
    if direct_ok && pseudo_ref.is_none() {
        if let Some((nid, arg2_base)) = el_nid_and_arg2(scope, global, el, None) {
            if cs_elem_snapshot_definitely_empty(scope, nid) {
                let prop_arg2 = build_prop_arg2(kebab, &arg2_base, !need_layout);
                if let Some(val) = crate::layout_host::with_layout_host(scope, |h| {
                    h.computed_style_prop(nid as i32, &prop_arg2)
                }) {
                    if !val.is_empty() {
                        return FastPropOutcome::Hit(val);
                    }
                }
                return FastPropOutcome::NeedsRefresh;
            }
        }
    }
    let now = current_snapshot_epoch(scope, global);
    let cur_ep = get_prop(scope, snapshot, "epoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    if cur_ep == now {
        let has_layout =
            get_prop(scope, snapshot, "hasLayout").is_some_and(|v| v.boolean_value(scope));
        if !need_layout || has_layout {
            return match rendered_own_prop(scope, snapshot, kebab) {
                Some(hit) => FastPropOutcome::Hit(hit),
                None => FastPropOutcome::SnapshotFreshMiss,
            };
        }
    }
    if direct_ok {
        if let Some((nid, arg2_base)) = el_nid_and_arg2(scope, global, el, pseudo_ref) {
            let prop_arg2 = build_prop_arg2(kebab, &arg2_base, !need_layout);
            if let Some(val) = crate::layout_host::with_layout_host(scope, |h| {
                h.computed_style_prop(nid as i32, &prop_arg2)
            }) {
                if !val.is_empty() {
                    if cur_ep != now && cur_ep >= 0.0 {
                        let nul = v8::null(scope);
                        let neg1 = v8::Number::new(scope, -1.0);
                        let f = v8::Boolean::new(scope, false);
                        set_prop(scope, snapshot, "epoch", neg1.into());
                        set_prop(scope, snapshot, "rendered", nul.into());
                        set_prop(scope, snapshot, "customAll", f.into());
                        set_prop(scope, snapshot, "customKeys", nul.into());
                        set_prop(scope, snapshot, "hasLayout", f.into());
                    }
                    return FastPropOutcome::Hit(val);
                }
            }
        }
    }
    FastPropOutcome::NeedsRefresh
}

pub(super) fn call_custom_op(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
    op_name: &str,
    extra: Option<&str>,
) -> Option<String> {
    let (nid, arg2) = el_nid_and_arg2(scope, global, el, pseudo_name)?;
    if op_name == "op_dom_custom_prop" {
        let p = extra?;
        if p.starts_with("--") && !p.contains('|') && p.trim() == p {
            let prop_arg2 = build_prop_arg2(p, &arg2, true);
            if let Some(val) = crate::layout_host::with_layout_host(scope, |h| {
                h.computed_style_prop(nid as i32, &prop_arg2)
            }) {
                return Some(val);
            }
        }
        return crate::layout_host::with_layout_host(scope, |h| {
            h.dom_custom_prop_for(nid as i32, &arg2, p)
        });
    }
    None
}

fn hydrate_all_custom_props(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
    snapshot: Local<'_, v8::Object>,
) {
    if get_prop(scope, snapshot, "customAll").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let Some(rend) = get_prop(scope, snapshot, "rendered")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    set_prop_bool(scope, snapshot, "customAll", true);
    let Some((nid, arg2)) = el_nid_and_arg2(scope, global, el, pseudo_name) else {
        return;
    };
    let Some(entries) = crate::layout_host::with_layout_host(scope, |h| {
        h.dom_custom_props_all_for(nid as i32, &arg2)
    }) else {
        return;
    };
    if entries.is_empty() {
        return;
    }
    v8::tc_scope!(let tc, scope);
    for (k, v) in entries {
        if !tc.can_continue() {
            break;
        }
        let ks = v8_str(tc, &k);
        let vs = v8_str(tc, &v);
        let _ = rend.set(tc, ks.into(), vs.into());
    }
    if tc.has_caught() && tc.can_continue() {
        tc.reset();
    }
}

pub(crate) fn refresh_rendered_for_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) {
    let el = ctx
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let pseudo_opt = ctx
        .get_index(scope, 2)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    if let Some(snapshot) = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        refresh_rendered(scope, global, el, pseudo_opt.as_deref(), snapshot, false);
        hydrate_all_custom_props(scope, global, el, pseudo_opt.as_deref(), snapshot);
    }
}

pub(super) fn refresh_rendered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
    snapshot: Local<'_, v8::Object>,
    need_layout: bool,
) {
    let now = current_snapshot_epoch(scope, global);
    let cur_ep = get_prop(scope, snapshot, "epoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    let has_layout = get_prop(scope, snapshot, "hasLayout").is_some_and(|v| v.boolean_value(scope));
    if cur_ep == now && (!need_layout || has_layout) {
        return;
    }
    let nv = v8::Number::new(scope, now);
    let nul = v8::null(scope);
    let f = v8::Boolean::new(scope, false);
    let hl = v8::Boolean::new(scope, need_layout);
    set_prop(scope, snapshot, "epoch", nv.into());
    set_prop(scope, snapshot, "rendered", nul.into());
    set_prop(scope, snapshot, "customAll", f.into());
    set_prop(scope, snapshot, "customKeys", nul.into());
    set_prop(scope, snapshot, "hasLayout", hl.into());

    let Some((nid, mut arg2_str)) = el_nid_and_arg2(scope, global, el, pseudo_name) else {
        return;
    };
    if pseudo_name.is_none() {
        mark_cs_elem_snapshot_populated(scope, nid);
    }
    if !need_layout {
        arg2_str.push_str("|style_only");
    }
    if let Some(Some(entries)) = crate::layout_host::with_layout_host(scope, |h| {
        h.computed_style_entries(nid as i32, &arg2_str)
    }) {
        v8::tc_scope!(let tc, scope);
        let obj = v8::Object::new(tc);
        for (k, v) in entries {
            let ks = v8_str(tc, &k);
            let vs = v8_str(tc, &v);
            let _ = obj.set(tc, ks.into(), vs.into());
        }
        set_prop(tc, snapshot, "rendered", obj.into());
        if tc.has_caught() {
            tc.reset();
        }
    }
}

pub(super) fn perspective_origin_local_wh(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<(f64, f64)> {
    let g =
        crate::layout_host::with_layout_host_ref(scope, |h| h.local_geom(nid, None)).flatten()?;
    let (w, h) = (g[2], g[3]);
    (w.is_finite() && h.is_finite()).then_some((w, h))
}
