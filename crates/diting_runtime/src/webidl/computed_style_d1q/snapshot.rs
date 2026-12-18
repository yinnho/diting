//! Direct `DomHost` single-property fast path and full-snapshot refresh helpers
//! for `computed_style_d1q.rs`.

use v8::Local;

use super::super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::super::bootstrap_d2::current_mutation_epoch;
use super::rendered_own_prop;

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
    let nid_v = get_prop(scope, el_o, "_nid").filter(|v| !v.is_null_or_undefined())?;
    let nid_i = nid_v.int32_value(scope).unwrap_or(0);
    if nid_i < 0 {
        return None;
    }
    let has_iframes =
        get_prop(scope, global, "__diting_iframeDocCount").is_some_and(|v| v.boolean_value(scope));
    let vp_suffix = if has_iframes {
        let is_main_conn = crate::dom_host::with_dom_host(scope, |h| h.is_connected(nid_i))
            .unwrap_or(false)
            || super::super::domcore_node_d2::main_doc_connected_fast(scope, global, nid_v)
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

pub(super) fn try_fast_prop_lookup(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_ref: Option<&str>,
    snapshot: Local<'_, v8::Object>,
    kebab: &str,
    need_layout: bool,
) -> FastPropOutcome {
    let now = current_mutation_epoch(scope, global);
    let cur_ep = get_prop(scope, snapshot, "epoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    let has_layout = get_prop(scope, snapshot, "hasLayout").is_some_and(|v| v.boolean_value(scope));
    if cur_ep == now && (!need_layout || has_layout) {
        return match rendered_own_prop(scope, snapshot, kebab) {
            Some(hit) => FastPropOutcome::Hit(hit),
            None => FastPropOutcome::SnapshotFreshMiss,
        };
    }
    if !kebab.is_empty()
        && !kebab.starts_with("--")
        && !kebab.starts_with('_')
        && kebab.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
    {
        if let Some((nid, arg2_base)) = el_nid_and_arg2(scope, global, el, pseudo_ref) {
            let prop_arg2 = build_prop_arg2(kebab, &arg2_base, !need_layout);
            if let Some(val) = crate::dom_host::with_dom_host(scope, |h| {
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
        if let Some(p) = extra {
            if p.starts_with("--") && !p.contains('|') && p.trim() == p {
                let prop_arg2 = build_prop_arg2(p, &arg2, true);
                if let Some(val) = crate::dom_host::with_dom_host(scope, |h| {
                    h.computed_style_prop(nid as i32, &prop_arg2)
                }) {
                    return Some(val);
                }
            }
        }
    }
    let ops =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    v8::tc_scope!(let tc, scope);
    let nv: Local<v8::Value> = v8::Integer::new_from_unsigned(tc, nid).into();
    let av: Local<v8::Value> = v8_str(tc, &arg2).into();
    let res = match extra {
        Some(p) => {
            let pv: Local<v8::Value> = v8_str(tc, p).into();
            call_method(tc, ops, op_name, &[nv, av, pv])
        }
        None => call_method(tc, ops, op_name, &[nv, av]),
    }
    .and_then(|v| Local::<v8::String>::try_from(v).ok())
    .map(|s| s.to_rust_string_lossy(tc));
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    res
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
    let t = v8::Boolean::new(scope, true);
    set_prop(scope, snapshot, "customAll", t.into());
    let Some(raw) = call_custom_op(
        scope,
        global,
        el,
        pseudo_name,
        "op_dom_custom_props_all",
        None,
    ) else {
        return;
    };
    if raw.is_empty() || raw == "{}" {
        return;
    }
    v8::tc_scope!(let tc, scope);
    let raw_js = v8_str(tc, &raw);
    if let Some(all_obj) =
        v8::json::parse(tc, raw_js).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(keys) = all_obj.get_own_property_names(tc, Default::default()) {
            for i in 0..keys.length() {
                if !tc.can_continue() {
                    break;
                }
                if let Some(k) = keys.get_index(tc, i) {
                    if let Some(v) = all_obj.get(tc, k) {
                        let _ = rend.set(tc, k, v);
                    }
                }
            }
        }
    }
    if tc.has_caught() && tc.can_continue() {
        tc.reset();
    }
}

pub(in super::super) fn refresh_rendered_for_ctx(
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
    let now = current_mutation_epoch(scope, global);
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
    set_prop(scope, snapshot, "hasLayout", hl.into());

    let Some((nid, mut arg2_str)) = el_nid_and_arg2(scope, global, el, pseudo_name) else {
        return;
    };
    if !need_layout {
        arg2_str.push_str("|style_only");
    }
    if let Some(txt) =
        crate::dom_host::with_dom_host(scope, |h| h.computed_style_json(nid as i32, &arg2_str))
    {
        if !txt.is_empty() && txt != "null" {
            v8::tc_scope!(let tc, scope);
            let raw_js = v8_str(tc, &txt);
            if let Some(parsed) = v8::json::parse(tc, raw_js) {
                set_prop(tc, snapshot, "rendered", parsed);
            }
            if tc.has_caught() {
                tc.reset();
            }
        }
        return;
    }
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "computed_style");
    let ns = v8_str(tc, &nid.to_string());
    let ps = v8_str(tc, &arg2_str);
    if let Some(raw_s) = call_global(tc, global, "_domRaw", &[cmd.into(), ns.into(), ps.into()])
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
    {
        let txt = raw_s.to_rust_string_lossy(tc);
        if !txt.is_empty() && txt != "null" {
            if let Some(parsed) = v8::json::parse(tc, raw_s) {
                set_prop(tc, snapshot, "rendered", parsed);
            }
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn perspective_origin_local_wh(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<(f64, f64)> {
    if let Some(raw) =
        crate::dom_host::with_dom_host(scope, |h| h.dom_raw("local_geom", &nid.to_string(), ""))
    {
        let inner = raw.trim().strip_prefix('[')?.strip_suffix(']')?;
        let mut parts = inner.split(',');
        let _x = parts.next()?;
        let _y = parts.next()?;
        let w = parts.next()?.trim().parse::<f64>().ok()?;
        let h = parts.next()?.trim().parse::<f64>().ok()?;
        return (w.is_finite() && h.is_finite()).then_some((w, h));
    }
    v8::tc_scope!(let tc, scope);
    let c = v8_str(tc, "local_geom");
    let ns = v8_str(tc, &nid.to_string());
    let es = v8_str(tc, "");
    let g = call_global(tc, global, "_domRaw", &[c.into(), ns.into(), es.into()])
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .filter(|s| {
            let t = s.to_rust_string_lossy(tc);
            !t.is_empty() && t != "null"
        })
        .and_then(|s| v8::json::parse(tc, s))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .filter(|a| a.length() >= 4)
        .and_then(|a| {
            let w = a.get_index(tc, 2)?.number_value(tc)?;
            let h = a.get_index(tc, 3)?.number_value(tc)?;
            Some((w, h))
        });
    if tc.has_caught() {
        tc.reset();
    }
    g
}
