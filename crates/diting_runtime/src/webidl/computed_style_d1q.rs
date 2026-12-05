//! Phase D1q: Native `Window.getComputedStyle` with element + pseudo `WeakMap` snapshot
//! caches and `v8::Proxy`-backed `CSSStyleDeclaration` surface.
//!
//! Replaces `computed_style.js`.

use std::collections::HashSet;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::computed_style_norm_d1q::{
    columns_string, css_animation_shorthand, css_collapse4, css_computed_color,
    css_computed_keyword, css_expand4, css_pair, css_transition_shorthand, emphasis_style,
    font_synthesis_bits, is_computed_color_prop, is_css_wide_kw, is_len_unit_tok,
    is_rebuilt_shorthand, parse_border_edge, parse_columns, parse_text_decoration, prop_to_kebab,
};
use super::computed_style_tables_d1q::{default_kebab, COMPUTED_PROPS_KEBAB};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, new_weak_map, wm_get, wm_set, RawCb};

pub(crate) fn computed_style_external_refs() -> [RawCb; 9] {
    [
        cb_get_computed_style,
        cb_cs_lookup_fn,
        cb_cs_get_prop_val,
        cb_cs_get_prop_prio,
        cb_cs_item,
        cb_cs_px_get,
        cb_cs_px_own_keys,
        cb_cs_px_gopd,
        cb_cs_px_has,
    ]
}

fn normalize_pseudo_elt(
    scope: &mut v8::PinScope<'_, '_>,
    pseudo_val: Local<'_, v8::Value>,
) -> Result<Option<String>, ()> {
    if pseudo_val.is_null_or_undefined() {
        return Ok(None);
    }
    let Some(raw_js) = pseudo_val.to_string(scope) else {
        return Err(());
    };
    let raw = raw_js.to_rust_string_lossy(scope);
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Ok(None);
    }
    if s.starts_with("::") {
        return Ok(Some(s));
    }
    if matches!(
        s.as_str(),
        ":before" | ":after" | ":first-line" | ":first-letter"
    ) {
        return Ok(Some(format!(":{s}")));
    }
    let msg = v8_str(
        scope,
        &format!("Failed to execute 'getComputedStyle' on 'Window': '{raw}' is not a valid pseudo-element."),
    );
    let ex = v8::Exception::type_error(scope, msg);
    scope.throw_exception(ex);
    Err(())
}

fn get_snapshot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
) -> Local<'s, v8::Object> {
    let cacheable = (!el.is_null() && el.is_object()) || el.is_function();
    let st_arr = get_prop(scope, global, "__diting_cs_st")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());

    if let Some(pn) = pseudo_name {
        if cacheable {
            if let Some(ps_wm) = st_arr
                .and_then(|a| a.get_index(scope, 1))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let per_pseudo = match wm_get(scope, ps_wm, el)
                    .filter(|v| !v.is_undefined())
                    .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                {
                    Some(m) => m,
                    None => {
                        let m = v8::Map::new(scope);
                        wm_set(scope, ps_wm, el, m.into());
                        m
                    }
                };
                let pk = v8_str(scope, pn);
                if let Some(hit) = per_pseudo
                    .get(scope, pk.into())
                    .filter(|v| !v.is_undefined())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    return hit;
                }
                let snap = new_empty_snapshot(scope);
                let _ = per_pseudo.set(scope, pk.into(), snap.into());
                return snap;
            }
        }
        return new_empty_snapshot(scope);
    }

    if cacheable {
        if let Some(el_wm) = st_arr
            .and_then(|a| a.get_index(scope, 0))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(hit) = wm_get(scope, el_wm, el)
                .filter(|v| !v.is_undefined())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                return hit;
            }
            let snap = new_empty_snapshot(scope);
            wm_set(scope, el_wm, el, snap.into());
            return snap;
        }
    }
    new_empty_snapshot(scope)
}

fn new_empty_snapshot<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Object> {
    let snap = v8::Object::new(scope);
    let nul = v8::null(scope);
    let neg1 = v8::Number::new(scope, -1.0);
    set_prop(scope, snap, "rendered", nul.into());
    set_prop(scope, snap, "epoch", neg1.into());
    snap
}

fn refresh_rendered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
    pseudo_name: Option<&str>,
    snapshot: Local<'_, v8::Object>,
) {
    let now = call_global(scope, global, "_ditingEpochNow", &[])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let cur_ep = get_prop(scope, snapshot, "epoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    if cur_ep == now {
        return;
    }
    let nv = v8::Number::new(scope, now);
    let nul = v8::null(scope);
    set_prop(scope, snapshot, "epoch", nv.into());
    set_prop(scope, snapshot, "rendered", nul.into());

    let Some(el_o) = Local::<v8::Object>::try_from(el)
        .ok()
        .filter(|_| !el.is_null_or_undefined())
    else {
        return;
    };
    let Some(nid_v) = get_prop(scope, el_o, "_nid").filter(|v| !v.is_null_or_undefined()) else {
        return;
    };
    let nid = nid_v.int32_value(scope).unwrap_or(0);
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "computed_style");
    let ns = v8_str(tc, &nid.to_string());
    let ps = v8_str(tc, pseudo_name.unwrap_or(""));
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

fn dimension_for(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Value>,
    name: &str,
) -> Option<String> {
    let fld = match name {
        "width" | "inline-size" | "client-width" | "offset-width" => "width",
        "height" | "block-size" | "client-height" | "offset-height" => "height",
        "left" => "left",
        "top" => "top",
        "right" => "right",
        "bottom" => "bottom",
        _ => return None,
    };
    let el_o = Local::<v8::Object>::try_from(el)
        .ok()
        .filter(|_| !el.is_null_or_undefined())?;
    v8::tc_scope!(let tc, scope);
    let res = call_method(tc, el_o, "getBoundingClientRect", &[]);
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    let r_obj = res
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let fv = get_prop(tc, r_obj, fld).filter(|v| !v.is_null_or_undefined())?;
    let s = fv.to_string(tc)?.to_rust_string_lossy(tc);
    Some(format!("{s}px"))
}

fn read_inline_prop(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    prop: &str,
) -> String {
    if get_prop(scope, target, "getPropertyValue").is_none_or(|v| !v.is_function()) {
        return String::new();
    }
    let pv = v8_str(scope, prop);
    v8::tc_scope!(let tc, scope);
    let out = call_method(tc, target, "getPropertyValue", &[pv.into()])
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc))
        .unwrap_or_default();
    if tc.has_caught() {
        tc.reset();
    }
    out
}

fn rendered_own_prop(
    scope: &mut v8::PinScope<'_, '_>,
    snapshot: Local<'_, v8::Object>,
    key: &str,
) -> Option<String> {
    let rend = get_prop(scope, snapshot, "rendered")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let ks = v8_str(scope, key);
    if !rend.has_own_property(scope, ks.into()).unwrap_or(false) {
        return None;
    }
    rend.get(scope, ks.into())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
}

unsafe extern "C" fn cb_cs_lookup_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let arg0 = args.get(0);
    if !arg0.is_string() {
        rv.set(v8_str(scope, "").into());
        return;
    }
    let prop = arg0.to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    let val = lookup_prop(scope, global, ctx, &prop);
    rv.set(v8_str(scope, &val).into());
}

// `ctx` Array layout: [0: el, 1: target(style), 2: pseudoName_or_null, 3: snapshot, 4: lookup_fn]
fn lookup_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    raw_prop: &str,
) -> String {
    let el = ctx
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let Some(target) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return String::new();
    };
    let pseudo_opt = ctx
        .get_index(scope, 2)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    let pseudo_ref = pseudo_opt.as_deref();
    let Some(snapshot) = ctx
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return String::new();
    };

    refresh_rendered(scope, global, el, pseudo_ref, snapshot);
    let kebab = prop_to_kebab(raw_prop);
    if let Some(hit) = rendered_own_prop(scope, snapshot, &kebab) {
        return hit;
    }

    if pseudo_ref.is_none() && matches!(kebab.as_str(), "left" | "top" | "right" | "bottom") {
        if let Some(dim) = dimension_for(scope, el, &kebab) {
            return dim;
        }
    }

    if pseudo_ref.is_none() {
        if let Some(used_fn) = get_prop(scope, global, "__usedSize")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let kv = v8_str(scope, &kebab);
            let lfn = ctx
                .get_index(scope, 4)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let used_v = used_fn.call(scope, global.into(), &[el, kv.into(), lfn]);
            if let Some(uv) = used_v.filter(|v| !v.is_null_or_undefined()) {
                return uv
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
            }
        }
    }

    if pseudo_ref.is_none() {
        let inline_val = read_inline_prop(scope, target, raw_prop);
        if !inline_val.is_empty() && !is_css_wide_kw(&inline_val) && !is_rebuilt_shorthand(&kebab) {
            if is_computed_color_prop(&kebab) {
                if let Some(painted) = css_computed_color(&inline_val) {
                    return painted;
                }
            }
            if let Some(folded) = css_computed_keyword(&kebab, &inline_val) {
                return folded;
            }
            let caret_auto = kebab == "caret-color"
                && matches!(
                    inline_val.trim().to_ascii_lowercase().as_str(),
                    "auto" | "currentcolor"
                );
            if !caret_auto {
                return inline_val;
            }
        }
    }

    if pseudo_ref.is_some() {
        if matches!(
            kebab.as_str(),
            "width" | "inline-size" | "height" | "block-size"
        ) {
            return "auto".to_string();
        }
    } else if let Some(dim) = dimension_for(scope, el, &kebab) {
        return dim;
    }

    if matches!(
        kebab.as_str(),
        "-webkit-text-fill-color"
            | "-webkit-text-stroke-color"
            | "-webkit-text-emphasis-color"
            | "outline-color"
            | "text-decoration-color"
            | "text-emphasis-color"
            | "column-rule-color"
            | "border-block-start-color"
            | "border-block-end-color"
            | "border-inline-start-color"
            | "border-inline-end-color"
            | "row-rule-color"
            | "caret-color"
    ) {
        if pseudo_ref.is_none() {
            let specified = read_inline_prop(scope, target, &kebab);
            let low = specified.trim().to_ascii_lowercase();
            let follows = specified.is_empty()
                || is_css_wide_kw(&specified)
                || low == "currentcolor"
                || (kebab == "caret-color" && low == "auto");
            if !follows {
                return css_computed_color(&specified).unwrap_or(specified);
            }
        }
        return lookup_prop(scope, global, ctx, "color");
    }

    if kebab == "margin" || kebab == "padding" {
        let t = lookup_prop(scope, global, ctx, &format!("{kebab}-top"));
        let r = lookup_prop(scope, global, ctx, &format!("{kebab}-right"));
        let b = lookup_prop(scope, global, ctx, &format!("{kebab}-bottom"));
        let l = lookup_prop(scope, global, ctx, &format!("{kebab}-left"));
        let c = css_collapse4(&t, &r, &b, &l);
        if !c.is_empty() {
            return c;
        }
    }

    if matches!(
        kebab.as_str(),
        "border-top" | "border-right" | "border-bottom" | "border-left"
    ) {
        let side = &kebab[7..];
        let w = lookup_prop(scope, global, ctx, &format!("border-{side}-width"));
        let s = lookup_prop(scope, global, ctx, &format!("border-{side}-style"));
        let c = lookup_prop(scope, global, ctx, &format!("border-{side}-color"));
        if !w.is_empty() && !s.is_empty() && !c.is_empty() {
            return format!("{w} {s} {c}");
        }
    }

    if kebab == "border" {
        let one = |sc: &mut v8::PinScope<'_, '_>, side: &str| {
            let w = lookup_prop(sc, global, ctx, &format!("border-{side}-width"));
            let s = lookup_prop(sc, global, ctx, &format!("border-{side}-style"));
            let c = lookup_prop(sc, global, ctx, &format!("border-{side}-color"));
            if !w.is_empty() && !s.is_empty() && !c.is_empty() {
                format!("{w} {s} {c}")
            } else {
                String::new()
            }
        };
        let t = one(scope, "top");
        let r = one(scope, "right");
        let b = one(scope, "bottom");
        let l = one(scope, "left");
        return if !t.is_empty() && t == r && t == b && t == l {
            t
        } else {
            String::new()
        };
    }

    if kebab == "font" {
        let style = lookup_prop(scope, global, ctx, "font-style");
        let variant = lookup_prop(scope, global, ctx, "font-variant");
        let weight = lookup_prop(scope, global, ctx, "font-weight");
        let stretch = lookup_prop(scope, global, ctx, "font-stretch");
        let size = lookup_prop(scope, global, ctx, "font-size");
        let lh = lookup_prop(scope, global, ctx, "line-height");
        let family = lookup_prop(scope, global, ctx, "font-family");
        if !size.is_empty() && !family.is_empty() {
            let mut bits = Vec::new();
            if !style.is_empty() && style != "normal" {
                bits.push(style);
            }
            if !variant.is_empty() && variant != "normal" {
                bits.push(variant);
            }
            if !weight.is_empty() && weight != "400" && weight != "normal" {
                bits.push(weight);
            }
            if !stretch.is_empty() && stretch != "100%" && stretch != "normal" {
                bits.push(stretch);
            }
            bits.push(if !lh.is_empty() && lh != "normal" {
                format!("{size} / {lh}")
            } else {
                size
            });
            bits.push(family);
            return bits.join(" ");
        }
    }

    if kebab == "flex" {
        let g = lookup_prop(scope, global, ctx, "flex-grow");
        let s = lookup_prop(scope, global, ctx, "flex-shrink");
        let b = lookup_prop(scope, global, ctx, "flex-basis");
        if !g.is_empty() && !s.is_empty() && !b.is_empty() {
            return format!("{g} {s} {b}");
        }
    }

    if kebab == "flex-flow" {
        let d = lookup_prop(scope, global, ctx, "flex-direction");
        let w = lookup_prop(scope, global, ctx, "flex-wrap");
        if !d.is_empty() && !w.is_empty() {
            return format!("{d} {w}");
        }
    }

    if kebab == "list-style" {
        let t = lookup_prop(scope, global, ctx, "list-style-type");
        let p = lookup_prop(scope, global, ctx, "list-style-position");
        let i = lookup_prop(scope, global, ctx, "list-style-image");
        if !t.is_empty() && !p.is_empty() && !i.is_empty() {
            return format!("{p} {i} {t}");
        }
    }

    if kebab == "background" {
        let c = lookup_prop(scope, global, ctx, "background-color");
        let img = lookup_prop(scope, global, ctx, "background-image");
        let rep = lookup_prop(scope, global, ctx, "background-repeat");
        let att = lookup_prop(scope, global, ctx, "background-attachment");
        let pos = lookup_prop(scope, global, ctx, "background-position");
        let size = lookup_prop(scope, global, ctx, "background-size");
        let origin = lookup_prop(scope, global, ctx, "background-origin");
        let clip = lookup_prop(scope, global, ctx, "background-clip");
        if ![&c, &img, &rep, &att, &pos, &size, &origin, &clip]
            .iter()
            .any(|x| x.is_empty())
        {
            return format!("{c} {img} {rep} {att} {pos} / {size} {origin} {clip}");
        }
    }

    if kebab == "animation" {
        let dur = lookup_prop(scope, global, ctx, "animation-duration");
        let ease = lookup_prop(scope, global, ctx, "animation-timing-function");
        let delay = lookup_prop(scope, global, ctx, "animation-delay");
        let iter = lookup_prop(scope, global, ctx, "animation-iteration-count");
        let dir = lookup_prop(scope, global, ctx, "animation-direction");
        let fill = lookup_prop(scope, global, ctx, "animation-fill-mode");
        let play = lookup_prop(scope, global, ctx, "animation-play-state");
        let name = lookup_prop(scope, global, ctx, "animation-name");
        if ![&dur, &ease, &delay, &iter, &dir, &fill, &play, &name]
            .iter()
            .any(|x| x.is_empty())
        {
            return css_animation_shorthand(&dur, &ease, &delay, &iter, &dir, &fill, &play, &name);
        }
    }

    if kebab == "transition" {
        let prop = lookup_prop(scope, global, ctx, "transition-property");
        let dur = lookup_prop(scope, global, ctx, "transition-duration");
        let ease = lookup_prop(scope, global, ctx, "transition-timing-function");
        let delay = lookup_prop(scope, global, ctx, "transition-delay");
        let behavior = lookup_prop(scope, global, ctx, "transition-behavior");
        if ![&prop, &dur, &ease, &delay, &behavior]
            .iter()
            .any(|x| x.is_empty())
        {
            return css_transition_shorthand(&prop, &dur, &ease, &delay, &behavior);
        }
    }

    if matches!(
        kebab.as_str(),
        "margin-block" | "margin-inline" | "padding-block" | "padding-inline"
    ) {
        let axis = if kebab.ends_with("block") {
            "block"
        } else {
            "inline"
        };
        let kind = if kebab.starts_with("margin") {
            "margin"
        } else {
            "padding"
        };
        let a = lookup_prop(scope, global, ctx, &format!("{kind}-{axis}-start"));
        let b = lookup_prop(scope, global, ctx, &format!("{kind}-{axis}-end"));
        return css_pair(&a, &b);
    }

    if kebab == "inset" {
        let t = lookup_prop(scope, global, ctx, "top");
        let r = lookup_prop(scope, global, ctx, "right");
        let b = lookup_prop(scope, global, ctx, "bottom");
        let l = lookup_prop(scope, global, ctx, "left");
        return css_collapse4(&t, &r, &b, &l);
    }
    if kebab == "inset-block" {
        let t = lookup_prop(scope, global, ctx, "top");
        let b = lookup_prop(scope, global, ctx, "bottom");
        return css_pair(&t, &b);
    }
    if kebab == "inset-inline" {
        let l = lookup_prop(scope, global, ctx, "left");
        let r = lookup_prop(scope, global, ctx, "right");
        return css_pair(&l, &r);
    }

    if let Some(rest) =
        lookup_more_shorthands(scope, global, ctx, target, pseudo_ref, snapshot, &kebab)
    {
        return rest;
    }

    if kebab == "perspective-origin" {
        if let Some(el_o) = Local::<v8::Object>::try_from(el)
            .ok()
            .filter(|_| !el.is_null_or_undefined())
        {
            if let Some(nid_v) = get_prop(scope, el_o, "_nid").filter(|v| !v.is_null_or_undefined())
            {
                let nid = nid_v.int32_value(scope).unwrap_or(0);
                let geom_opt = {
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
                };
                if let Some((w, h)) = geom_opt {
                    let fmt = |n: f64| {
                        let r = ((n * 100.0) + 0.5).floor() / 100.0;
                        let rnd = (r + 0.5).floor();
                        if (r - rnd).abs() < 1e-6 {
                            format!("{}", rnd as i64)
                        } else {
                            format!("{r}")
                        }
                    };
                    return format!("{}px {}px", fmt(w / 2.0), fmt(h / 2.0));
                }
            }
        }
    }

    if let Some(d) = default_kebab(raw_prop) {
        return d.to_string();
    }
    if let Some(d) = default_kebab(&kebab) {
        return d.to_string();
    }
    if let Some(cp_fn) = get_prop(scope, global, "__customPropInitial")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let kv = v8_str(scope, &kebab);
        if let Some(cv) = cp_fn
            .call(scope, global.into(), &[kv.into()])
            .filter(|v| !v.is_null_or_undefined())
        {
            return cv
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
        }
    }
    String::new()
}

fn lookup_more_shorthands(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    target: Local<'_, v8::Object>,
    pseudo_ref: Option<&str>,
    snapshot: Local<'_, v8::Object>,
    kebab: &str,
) -> Option<String> {
    if matches!(
        kebab,
        "border-block-start" | "border-block-end" | "border-inline-start" | "border-inline-end"
    ) {
        let rd_edge = |sc: &mut v8::PinScope<'_, '_>, nm: &str| -> String {
            if pseudo_ref.is_some() {
                return String::new();
            }
            let spec = read_inline_prop(sc, target, nm);
            if spec.is_empty() || is_css_wide_kw(&spec) {
                return String::new();
            }
            let (w, s, c) = parse_border_edge(&spec);
            if !w.is_empty() && !s.is_empty() && !c.is_empty() {
                format!("{w} {s} {c}")
            } else {
                String::new()
            }
        };
        let own = rd_edge(scope, kebab);
        if !own.is_empty() {
            return Some(own);
        }
        let shared = rd_edge(
            scope,
            if kebab.contains("block") {
                "border-block"
            } else {
                "border-inline"
            },
        );
        if !shared.is_empty() {
            return Some(shared);
        }
        let w = lookup_prop(scope, global, ctx, &format!("{kebab}-width"));
        let s = lookup_prop(scope, global, ctx, &format!("{kebab}-style"));
        let c = lookup_prop(scope, global, ctx, &format!("{kebab}-color"));
        if !w.is_empty() && !s.is_empty() && !c.is_empty() {
            return Some(format!("{w} {s} {c}"));
        }
        return None;
    }

    if kebab == "border-block" || kebab == "border-inline" {
        if pseudo_ref.is_none() {
            let spec = read_inline_prop(scope, target, kebab);
            if !spec.is_empty() && !is_css_wide_kw(&spec) {
                let (w, s, c) = parse_border_edge(&spec);
                if !w.is_empty() && !s.is_empty() && !c.is_empty() {
                    return Some(format!("{w} {s} {c}"));
                }
            }
        }
        let axis = if kebab.ends_with("block") {
            "block"
        } else {
            "inline"
        };
        let a = lookup_prop(scope, global, ctx, &format!("border-{axis}-start"));
        let b = lookup_prop(scope, global, ctx, &format!("border-{axis}-end"));
        return Some(if !a.is_empty() && a == b {
            a
        } else {
            String::new()
        });
    }

    if kebab == "column-rule" || kebab == "row-rule" {
        let (mut width, mut style, mut color) = (String::new(), String::new(), String::new());
        if pseudo_ref.is_none() {
            let spec = read_inline_prop(scope, target, kebab);
            if !spec.is_empty() && !is_css_wide_kw(&spec) {
                (width, style, color) = parse_border_edge(&spec);
            }
        }
        if width.is_empty() {
            width = lookup_prop(scope, global, ctx, &format!("{kebab}-width"));
        }
        if style.is_empty() {
            style = lookup_prop(scope, global, ctx, &format!("{kebab}-style"));
        }
        if color.is_empty() {
            color = lookup_prop(scope, global, ctx, &format!("{kebab}-color"));
        }
        if !width.is_empty() && !color.is_empty() {
            return Some(if !style.is_empty() && style != "none" {
                format!("{width} {style} {color}")
            } else {
                format!("{width} {color}")
            });
        }
        return None;
    }

    if kebab == "scroll-margin" || kebab == "scroll-padding" {
        if pseudo_ref.is_none() {
            let spec = read_inline_prop(scope, target, kebab);
            if !spec.is_empty() && !is_css_wide_kw(&spec) {
                if let Some(sides) = css_expand4(&spec) {
                    return Some(css_collapse4(&sides[0], &sides[1], &sides[2], &sides[3]));
                }
            }
        }
        let t = lookup_prop(scope, global, ctx, &format!("{kebab}-top"));
        let r = lookup_prop(scope, global, ctx, &format!("{kebab}-right"));
        let b = lookup_prop(scope, global, ctx, &format!("{kebab}-bottom"));
        let l = lookup_prop(scope, global, ctx, &format!("{kebab}-left"));
        return Some(css_collapse4(&t, &r, &b, &l));
    }

    if kebab == "text-emphasis" {
        let (mut style, mut color) = (String::new(), String::new());
        if pseudo_ref.is_none() {
            let spec = read_inline_prop(scope, target, kebab);
            if !spec.is_empty() && !is_css_wide_kw(&spec) {
                let mut parts = Vec::new();
                for p in spec.split_whitespace() {
                    let low = p.to_ascii_lowercase();
                    if matches!(
                        low.as_str(),
                        "none"
                            | "dot"
                            | "circle"
                            | "double-circle"
                            | "triangle"
                            | "sesame"
                            | "filled"
                            | "open"
                    ) {
                        parts.push(low);
                    } else {
                        color = css_computed_color(p).unwrap_or_else(|| p.to_string());
                    }
                }
                style = emphasis_style(&parts.join(" "));
            }
        }
        if style.is_empty() {
            style = emphasis_style(&lookup_prop(scope, global, ctx, "text-emphasis-style"));
        }
        if color.is_empty() {
            color = lookup_prop(scope, global, ctx, "text-emphasis-color");
        }
        if !style.is_empty() && !color.is_empty() {
            return Some(format!("{style} {color}"));
        }
        return None;
    }

    if kebab == "text-wrap" {
        let (mut mode, mut tws) = (String::new(), String::new());
        if pseudo_ref.is_none() {
            let spec = read_inline_prop(scope, target, kebab);
            if !spec.is_empty() && !is_css_wide_kw(&spec) {
                for p in spec.to_ascii_lowercase().split_whitespace() {
                    if p == "wrap" || p == "nowrap" {
                        mode = p.to_string();
                    } else if matches!(p, "auto" | "balance" | "pretty" | "stable") {
                        tws = p.to_string();
                    }
                }
            }
        }
        if mode.is_empty() {
            mode = lookup_prop(scope, global, ctx, "text-wrap-mode");
        }
        if tws.is_empty() {
            tws = lookup_prop(scope, global, ctx, "text-wrap-style");
        }
        if !tws.is_empty() && tws != "auto" {
            return Some(tws);
        }
        if !mode.is_empty() {
            return Some(mode);
        }
        return None;
    }

    if kebab == "columns" {
        if rendered_own_prop(scope, snapshot, "column-width").is_none() && pseudo_ref.is_none() {
            let spec = read_inline_prop(scope, target, kebab);
            if !spec.is_empty() && !is_css_wide_kw(&spec) {
                let (w, c) = parse_columns(&spec);
                return Some(columns_string(&w, &c));
            }
        }
        let w = lookup_prop(scope, global, ctx, "column-width");
        let c = lookup_prop(scope, global, ctx, "column-count");
        return Some(columns_string(&w, &c));
    }

    if kebab == "font-synthesis" {
        if pseudo_ref.is_none() {
            let spec = read_inline_prop(scope, target, kebab);
            if !spec.is_empty() && !is_css_wide_kw(&spec) {
                let low = spec.trim().to_ascii_lowercase();
                if low == "none" {
                    return Some("none".to_string());
                }
                let on: HashSet<&str> = low.split_whitespace().collect();
                return Some(font_synthesis_bits(
                    if on.contains("weight") {
                        "auto"
                    } else {
                        "none"
                    },
                    if on.contains("style") { "auto" } else { "none" },
                    if on.contains("small-caps") {
                        "auto"
                    } else {
                        "none"
                    },
                ));
            }
        }
        let w = lookup_prop(scope, global, ctx, "font-synthesis-weight");
        let s = lookup_prop(scope, global, ctx, "font-synthesis-style");
        let sc = lookup_prop(scope, global, ctx, "font-synthesis-small-caps");
        return Some(font_synthesis_bits(&w, &s, &sc));
    }

    if kebab == "-webkit-text-stroke" {
        let (mut width, mut color) = (String::new(), String::new());
        if pseudo_ref.is_none() {
            let spec = read_inline_prop(scope, target, kebab);
            if !spec.is_empty() && !is_css_wide_kw(&spec) {
                for p in spec.split_whitespace() {
                    let low = p.to_ascii_lowercase();
                    if let Some(w) = match low.as_str() {
                        "thin" => Some("1px"),
                        "medium" => Some("3px"),
                        "thick" => Some("5px"),
                        _ => None,
                    } {
                        width = w.to_string();
                    } else if is_len_unit_tok(&low) {
                        width = if low == "0" {
                            "0px".to_string()
                        } else {
                            p.to_string()
                        };
                    } else {
                        color = css_computed_color(p).unwrap_or_else(|| p.to_string());
                    }
                }
            }
        }
        if width.is_empty() {
            width = lookup_prop(scope, global, ctx, "-webkit-text-stroke-width");
        }
        if color.is_empty() {
            color = lookup_prop(scope, global, ctx, "-webkit-text-stroke-color");
        }
        if !width.is_empty() && !color.is_empty() {
            return Some(format!("{width} {color}"));
        }
        return None;
    }

    if kebab == "offset" {
        let path = lookup_prop(scope, global, ctx, "offset-path");
        let dist = lookup_prop(scope, global, ctx, "offset-distance");
        let rot = lookup_prop(scope, global, ctx, "offset-rotate");
        if !path.is_empty() && !dist.is_empty() && !rot.is_empty() {
            return Some(format!("{path} {dist} {rot}"));
        }
        return None;
    }

    if kebab == "mask" || kebab == "-webkit-mask" {
        let img = lookup_prop(
            scope,
            global,
            ctx,
            if kebab == "mask" {
                "mask-image"
            } else {
                "-webkit-mask-image"
            },
        );
        return Some(if img.is_empty() || img == "none" {
            "none".to_string()
        } else {
            img
        });
    }

    if kebab == "text-decoration" {
        let (mut style, mut color, mut thick) = (String::new(), String::new(), String::new());
        if pseudo_ref.is_none() {
            let spec = read_inline_prop(scope, target, "text-decoration");
            if !spec.is_empty() && !is_css_wide_kw(&spec) {
                let (_, ps, pc, pt) = parse_text_decoration(&spec);
                style = ps;
                color = pc;
                thick = pt;
            }
        }
        if style.is_empty() {
            style = lookup_prop(scope, global, ctx, "text-decoration-style").to_ascii_lowercase();
        }
        if color.is_empty() {
            if let Some(sc) = rendered_own_prop(scope, snapshot, "text-decoration-color") {
                color = sc;
            } else if pseudo_ref.is_none() {
                let c = read_inline_prop(scope, target, "text-decoration-color");
                if !c.is_empty() && !is_css_wide_kw(&c) && !c.eq_ignore_ascii_case("currentcolor") {
                    color = css_computed_color(&c).unwrap_or(c);
                }
            }
        }
        if thick.is_empty() {
            thick = lookup_prop(scope, global, ctx, "text-decoration-thickness");
        }
        let line = lookup_prop(scope, global, ctx, "text-decoration-line");
        let mut bits = Vec::new();
        if !line.is_empty() && line != "none" {
            bits.push(line);
        }
        if !style.is_empty() && style != "solid" {
            bits.push(style);
        }
        if !color.is_empty() {
            bits.push(color);
        }
        if !thick.is_empty() && !thick.eq_ignore_ascii_case("auto") {
            bits.push(if thick == "0" {
                "0px".to_string()
            } else {
                thick
            });
        }
        return Some(if bits.is_empty() {
            "none".to_string()
        } else {
            bits.join(" ")
        });
    }

    if kebab == "gap" {
        let row = lookup_prop(scope, global, ctx, "row-gap");
        let col = lookup_prop(scope, global, ctx, "column-gap");
        if !row.is_empty() && !col.is_empty() {
            return Some(css_pair(&row, &col));
        }
        return None;
    }

    if kebab == "grid-area" {
        let rs = lookup_prop(scope, global, ctx, "grid-row-start");
        let cs = lookup_prop(scope, global, ctx, "grid-column-start");
        let re = lookup_prop(scope, global, ctx, "grid-row-end");
        let ce = lookup_prop(scope, global, ctx, "grid-column-end");
        if rs.is_empty() || cs.is_empty() || re.is_empty() || ce.is_empty() {
            return Some("auto".to_string());
        }
        let starts_num = rs
            .strip_prefix('-')
            .unwrap_or(&rs)
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_digit());
        if rs == cs && cs == re && re == ce && rs != "auto" && !rs.contains(' ') && !starts_num {
            return Some(rs);
        }
        let mut parts = vec![rs, cs, re, ce];
        while parts.len() > 1 && parts.last().is_some_and(|s| s == "auto") {
            parts.pop();
        }
        return Some(parts.join(" / "));
    }

    if kebab == "grid" {
        let names = [
            "grid-template-rows",
            "grid-template-columns",
            "grid-template-areas",
            "grid-auto-flow",
            "grid-auto-rows",
            "grid-auto-columns",
        ];
        let mut parts = Vec::with_capacity(6);
        for n in names {
            let v = lookup_prop(scope, global, ctx, n);
            if v.is_empty() {
                return None;
            }
            parts.push(v);
        }
        return Some(parts.join(" / "));
    }

    if let Some((a_nm, j_nm)) = match kebab {
        "place-content" => Some(("align-content", "justify-content")),
        "place-items" => Some(("align-items", "justify-items")),
        "place-self" => Some(("align-self", "justify-self")),
        _ => None,
    } {
        let a = lookup_prop(scope, global, ctx, a_nm);
        let j = lookup_prop(scope, global, ctx, j_nm);
        if !a.is_empty() && !j.is_empty() {
            return Some(css_pair(&a, &j));
        }
        return None;
    }

    if kebab == "border-image" {
        let src = lookup_prop(scope, global, ctx, "border-image-source");
        if src.is_empty() || src == "none" {
            return Some("none".to_string());
        }
        return None;
    }

    if kebab == "marker" {
        let s = lookup_prop(scope, global, ctx, "marker-start");
        let m = lookup_prop(scope, global, ctx, "marker-mid");
        let e = lookup_prop(scope, global, ctx, "marker-end");
        if !s.is_empty() && !m.is_empty() && !e.is_empty() {
            return Some(if s == m && m == e { s } else { String::new() });
        }
        return None;
    }

    if kebab == "outline" {
        if rendered_own_prop(scope, snapshot, "outline-style").is_none() && pseudo_ref.is_none() {
            let spec = read_inline_prop(scope, target, "outline");
            if !spec.is_empty() && !is_css_wide_kw(&spec) {
                let (mut width, mut style, mut color) =
                    (String::new(), String::new(), String::new());
                for p in spec.split_whitespace() {
                    if matches!(
                        p,
                        "none"
                            | "hidden"
                            | "dotted"
                            | "dashed"
                            | "solid"
                            | "double"
                            | "groove"
                            | "ridge"
                            | "inset"
                            | "outset"
                    ) {
                        style = p.to_string();
                    } else if let Some(w) = match p {
                        "thin" => Some("1px"),
                        "medium" => Some("3px"),
                        "thick" => Some("5px"),
                        _ => None,
                    } {
                        width = w.to_string();
                    } else if is_len_unit_tok(p) {
                        width = p.to_string();
                    } else {
                        color = css_computed_color(p).unwrap_or_else(|| p.to_string());
                    }
                }
                if color.is_empty() {
                    color = lookup_prop(scope, global, ctx, "outline-color");
                }
                if style.is_empty() {
                    style = lookup_prop(scope, global, ctx, "outline-style");
                }
                if width.is_empty() {
                    width = lookup_prop(scope, global, ctx, "outline-width");
                }
                if !color.is_empty() && !style.is_empty() && !width.is_empty() {
                    return Some(format!("{color} {style} {width}"));
                }
            }
        }
        let c = lookup_prop(scope, global, ctx, "outline-color");
        let s = lookup_prop(scope, global, ctx, "outline-style");
        let w = lookup_prop(scope, global, ctx, "outline-width");
        if !c.is_empty() && !s.is_empty() && !w.is_empty() {
            return Some(format!("{c} {s} {w}"));
        }
        return None;
    }

    None
}

// ============================================================================
// Proxy traps & method callbacks
// ============================================================================

unsafe extern "C" fn cb_cs_get_prop_val(info: *const FunctionCallbackInfo) {
    cb_cs_lookup_fn(info);
}

unsafe extern "C" fn cb_cs_get_prop_prio(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8_str(scope, "").into());
}

unsafe extern "C" fn cb_cs_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.get(0).uint32_value(scope).unwrap_or(u32::MAX) as usize;
    let s = COMPUTED_PROPS_KEBAB.get(idx).copied().unwrap_or("");
    rv.set(v8_str(scope, s).into());
}

fn parse_canonical_uint(s: &str) -> Option<usize> {
    if s == "0" {
        return Some(0);
    }
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<usize>().ok()
}

fn css_names_has(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prop: Local<'_, v8::Value>,
) -> bool {
    get_prop(scope, global, "__diting_cssNames")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|cn| get_prop(scope, cn, "set"))
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .and_then(|s| s.has(scope, prop))
        .unwrap_or(false)
}

unsafe extern "C" fn cb_cs_px_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);

    if prop.is_symbol() {
        if prop.strict_equals(v8::Symbol::get_to_primitive(scope).into()) {
            rv.set_undefined();
            return;
        }
        if prop.strict_equals(v8::Symbol::get_to_string_tag(scope).into()) {
            rv.set(v8_str(scope, "CSSStyleDeclaration").into());
            return;
        }
        if target.has(scope, prop).unwrap_or(false) {
            if let Some(v) = target.get(scope, prop) {
                rv.set(v);
            }
        }
        return;
    }

    let s = prop.to_rust_string_lossy(scope);
    match s.as_str() {
        "constructor" => {
            if let Some(c) = get_prop(scope, global, "CSSStyleDeclaration") {
                rv.set(c);
            }
            return;
        }
        "getPropertyValue" => {
            if let Some(f) = v8::Function::builder_raw(cb_cs_get_prop_val)
                .data(ctx.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                rv.set(f.into());
            }
            return;
        }
        "getPropertyPriority" => {
            if let Some(f) = v8::Function::builder_raw(cb_cs_get_prop_prio)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                rv.set(f.into());
            }
            return;
        }
        "item" => {
            if let Some(f) = v8::Function::builder_raw(cb_cs_item)
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                rv.set(f.into());
            }
            return;
        }
        "length" => {
            rv.set(v8::Integer::new_from_unsigned(scope, COMPUTED_PROPS_KEBAB.len() as u32).into());
            return;
        }
        "cssText" => {
            rv.set(v8_str(scope, "").into());
            return;
        }
        "parentRule" => {
            rv.set_null();
            return;
        }
        _ => {}
    }

    if !s.is_empty() && !s.contains('.') {
        if let Ok(n) = s.trim().parse::<f64>() {
            if n.is_finite()
                && n.fract() == 0.0
                && n >= 0.0
                && (n as usize) < COMPUTED_PROPS_KEBAB.len()
            {
                rv.set(v8_str(scope, COMPUTED_PROPS_KEBAB[n as usize]).into());
                return;
            }
        }
    }

    let val = lookup_prop(scope, global, ctx, &s);
    if !val.is_empty() {
        rv.set(v8_str(scope, &val).into());
        return;
    }
    if target.has(scope, prop).unwrap_or(false) {
        if let Some(v) = target.get(scope, prop) {
            rv.set(v);
        }
        return;
    }
    rv.set(v8_str(scope, &val).into());
}

unsafe extern "C" fn cb_cs_px_own_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let list_opt = get_prop(scope, global, "__diting_cssNames")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|cn| get_prop(scope, cn, "list"))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let extra_n = list_opt.map(|a| a.length()).unwrap_or(0);
    let base_n = COMPUTED_PROPS_KEBAB.len() as u32;
    let out = v8::Array::new(scope, (base_n + extra_n) as i32);
    for i in 0..base_n {
        let sv = v8_str(scope, &i.to_string());
        out.set_index(scope, i, sv.into());
    }
    if let Some(la) = list_opt {
        for j in 0..extra_n {
            if let Some(el) = la.get_index(scope, j) {
                out.set_index(scope, base_n + j, el);
            }
        }
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_cs_px_gopd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            if let Some(&kv) = COMPUTED_PROPS_KEBAB.get(idx) {
                let d = v8::Object::new(scope);
                set_str(scope, d, "value", kv);
                set_bool(scope, d, "writable", false);
                set_bool(scope, d, "enumerable", true);
                set_bool(scope, d, "configurable", true);
                rv.set(d.into());
            } else {
                rv.set_undefined();
            }
            return;
        }
        if css_names_has(scope, global, prop) {
            let val = lookup_prop(scope, global, ctx, &s);
            let d = v8::Object::new(scope);
            set_str(scope, d, "value", &val);
            set_bool(scope, d, "writable", true);
            set_bool(scope, d, "enumerable", !s.starts_with("epub"));
            set_bool(scope, d, "configurable", true);
            rv.set(d.into());
            return;
        }
    }
    if let Ok(nm) = Local::<Name>::try_from(prop) {
        if let Some(desc) = target.get_own_property_descriptor(scope, nm) {
            rv.set(desc);
        }
    }
}

unsafe extern "C" fn cb_cs_px_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            rv.set_bool(idx < COMPUTED_PROPS_KEBAB.len());
            return;
        }
        if css_names_has(scope, global, prop) {
            rv.set_bool(true);
            return;
        }
    }
    rv.set_bool(target.has(scope, prop).unwrap_or(false));
}

unsafe extern "C" fn cb_get_computed_style(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(pseudo_opt) = normalize_pseudo_elt(scope, args.get(1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let mut el = args.get(0);
    if !el.boolean_value(scope) {
        el = get_prop(scope, global, "document")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|d| get_prop(scope, d, "body"))
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::Object::new(scope).into());
    }
    let style = Local::<v8::Object>::try_from(el)
        .ok()
        .and_then(|eo| {
            get_prop(scope, eo, "style")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, eo, "_style").filter(|v| v.boolean_value(scope)))
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            call_global(scope, global, "_newCssDecl", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })
        .unwrap_or_else(|| v8::Object::new(scope));

    let snapshot = get_snapshot_obj(scope, global, el, pseudo_opt.as_deref());
    let ctx = v8::Array::new(scope, 5);
    ctx.set_index(scope, 0, el);
    ctx.set_index(scope, 1, style.into());
    let pv: Local<v8::Value> = match &pseudo_opt {
        Some(ps) => v8_str(scope, ps).into(),
        None => v8::null(scope).into(),
    };
    ctx.set_index(scope, 2, pv);
    ctx.set_index(scope, 3, snapshot.into());
    if let Some(lfn) = v8::Function::builder_raw(cb_cs_lookup_fn)
        .data(ctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        ctx.set_index(scope, 4, lfn.into());
    }

    let handler = v8::Object::new(scope);
    for (tname, tcb) in [
        ("get", cb_cs_px_get as RawCb),
        ("ownKeys", cb_cs_px_own_keys as RawCb),
        ("getOwnPropertyDescriptor", cb_cs_px_gopd as RawCb),
        ("has", cb_cs_px_has as RawCb),
    ] {
        if let Some(tf) = v8::Function::builder_raw(tcb)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            set_prop(scope, handler, tname, tf.into());
        }
    }
    if let Some(px) = v8::Proxy::new(scope, style, handler) {
        rv.set(px.into());
    }
}

pub fn install_computed_style(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let st = v8::Array::new(scope, 2);
    if let Some(wm0) = new_weak_map(scope, global) {
        st.set_index(scope, 0, wm0.into());
    }
    if let Some(wm1) = new_weak_map(scope, global) {
        st.set_index(scope, 1, wm1.into());
    }
    install_hidden_val(scope, global, "__diting_cs_st", st.into());

    if let Some(fn_v) = make_native_fn(scope, cb_get_computed_style, "getComputedStyle", 1, None) {
        set_prop(scope, global, "getComputedStyle", fn_v.into());
    }
}
