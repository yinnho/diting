//! Phase 9A: WAAPI -> `getComputedStyle` bridge, typed custom-property
//! interpolation (CSS Properties & Values 1 + Web Animations 1), and
//! synchronous `CSSTransition` generation/flushing.

use crate::webidl::core::v8_util::{
    priv_get_obj, priv_get_val_obj, priv_key, priv_set, set_prop_bool, set_prop_f64, set_prop_str,
    webidl_cb,
};
use v8::{Local, Name};

use super::anim_effect::{document_timeline, new_effect, pnow, PRIV_ANIM_SLOT};
use super::anim_math::{compute_timing_progress, ease, parse_keyframes, Timing};
use super::anim_state::{
    anim_changed, anim_current_time, do_cancel, eff_slot_of, get_f, get_str_opt, is_relevant,
    make_animation, play_state_of, set_null, set_opt_f, set_str, tl_now,
};
use super::anim_val::{
    anim_accumulate_iters, anim_compose, anim_lerp, can_smooth_lerp, format_computed_anim_val,
    parse_atom_for_type, parse_color_rgba, parse_for_syntax, parse_length_px, split_num_unit,
    split_top_commas, AnimVal,
};
use crate::webidl::core::convert::illegal_invocation;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn};

pub(super) const PRIV_TRANS_BEFORE: &[u8] = b"diting#trans_before";
const PRIV_TRANS_ACTIVE: &[u8] = b"diting#trans_active";

crate::webidl::core::v8_util::ext_refs!(
    cb_css_trans_prop_get,
    cb_css_trans_ev_microtask,
    cb_clear_trans_turn
);

const TRANS_WATCHED: [&str; 4] = ["opacity", "color", "background-color", "transform"];

// ============================================================================
// Private storage helpers on global
// ============================================================================

pub(super) fn get_actx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let k = priv_key(scope, "diting:anim_ctx");
    global
        .get_private(scope, k)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(super) fn get_or_init_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key_name: &str,
) -> Option<Local<'s, v8::Set>> {
    let k = priv_key(scope, key_name);
    if let Some(existing) = global
        .get_private(scope, k)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        return Some(existing);
    }
    let s = v8::Set::new(scope);
    let _ = global.set_private(scope, k, s.into());
    Some(s)
}

pub(super) fn is_in_flush(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    let k = priv_key(scope, "diting:anim_in_flush");
    global
        .get_private(scope, k)
        .is_some_and(|v| v.boolean_value(scope))
}

pub(super) fn set_in_flush(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: bool,
) {
    let k = priv_key(scope, "diting:anim_in_flush");
    let bv = v8::Boolean::new(scope, val);
    let _ = global.set_private(scope, k, bv.into());
}

// ============================================================================
// CSSTransition.prototype.transitionProperty getter + event microtask
// ============================================================================

webidl_cb!(fn cb_css_trans_prop_get(scope, args, mut rv) {
    let this_v: Local<v8::Value> = args.this().into();
    let Some(a) = this_v
        .is_object()
        .then(|| priv_get_val_obj(scope, this_v, PRIV_ANIM_SLOT))
        .flatten()
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(tp) = get_str_opt(scope, a, "transitionProperty") else {
        illegal_invocation(scope);
        return;
    };
    rv.set(v8_str(scope, &tp).into());
});

webidl_cb!(fn cb_clear_trans_turn(scope, args) -> Option<()> {
    let Ok(slot) = Local::<v8::Object>::try_from(args.data()) else {
        return None;
    };
    set_prop_bool(scope, slot, "createdInTurn", false);
});

webidl_cb!(fn cb_css_trans_ev_microtask(scope, args) -> Option<()> {
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return None;
    };
    let global = scope.get_current_context().global(scope);
    let (Some(el), Some(ev_type), Some(prop), Some(elapsed)) = (
        cfg.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        cfg.get_index(scope, 1)
            .map(|v| v.to_rust_string_lossy(scope)),
        cfg.get_index(scope, 2)
            .map(|v| v.to_rust_string_lossy(scope)),
        cfg.get_index(scope, 3).and_then(|v| v.number_value(scope)),
    ) else {
        return None;
    };
    v8::tc_scope!(let tc, scope);
    let ctor = get_prop(tc, global, "TransitionEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let init = v8::Object::new(tc);
    let tv = v8::Boolean::new(tc, true);
    set_prop(tc, init, "bubbles", tv.into());
    set_prop(tc, init, "composed", tv.into());
    set_prop_str(tc, init, "propertyName", &prop);
    set_prop_f64(tc, init, "elapsedTime", elapsed);
    set_prop_str(tc, init, "pseudoElement", "");
    let et = v8_str(tc, &ev_type);
    if let Some(ev) = ctor.new_instance(tc, &[et.into(), init.into()]) {
        let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
    }
});

pub(crate) fn install_css_transition_support(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some(ct_proto) = get_prop(scope, global, "CSSTransition")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let g = make_native_fn(
        scope,
        cb_css_trans_prop_get,
        "get transitionProperty",
        0,
        None,
    );
    let k: Local<Name> = v8_str(scope, "transitionProperty").into();
    define_accessor(scope, &h, ct_proto, k, g, None, true, true);
}

fn queue_transition_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
    prop: &str,
    elapsed: f64,
    delay_ms: Option<f64>,
) {
    let cfg = v8::Array::new(scope, 4);
    let et_v: Local<v8::Value> = v8_str(scope, ev_type).into();
    let pr_v: Local<v8::Value> = v8_str(scope, prop).into();
    let el_v: Local<v8::Value> = v8::Number::new(scope, elapsed).into();
    cfg.set_index(scope, 0, el.into());
    cfg.set_index(scope, 1, et_v);
    cfg.set_index(scope, 2, pr_v);
    cfg.set_index(scope, 3, el_v);
    let Some(cb) = make_native_fn(scope, cb_css_trans_ev_microtask, "", 0, Some(cfg.into())) else {
        return;
    };
    if let Some(ms) = delay_ms {
        let dv = v8::Number::new(scope, ms.max(0.0));
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), dv.into()]);
    } else {
        let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
    }
}

// ============================================================================
// Registered custom-property metadata lookup
// ============================================================================

#[derive(Clone, Debug)]
struct RegMeta {
    syntax: String,
    inherits: bool,
    initial: String,
}

fn lookup_reg_meta(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prop: &str,
) -> Option<RegMeta> {
    if !prop.starts_with("--") {
        return None;
    }
    if let Some(crate::layout_host::RegisteredPropReply::Info(Some((syntax, inherits, initial)))) =
        crate::layout_host::with_layout_host_ref(scope, |h| h.registered_prop_query(Some(prop)))
    {
        return Some(RegMeta {
            syntax: if syntax.is_empty() {
                "*".to_string()
            } else {
                syntax
            },
            inherits,
            initial,
        });
    }
    // Fallback to JS-side CSS.registerProperty map.
    let k = priv_key(scope, "diting:css_reg_map");
    let map = global
        .get_private(scope, k)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
    let p_js = v8_str(scope, prop);
    let entry = map
        .get(scope, p_js.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    Some(RegMeta {
        syntax: get_prop(scope, entry, "syntax")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "*".to_string()),
        inherits: get_prop(scope, entry, "inherits").is_some_and(|v| v.boolean_value(scope)),
        initial: get_prop(scope, entry, "initial")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default(),
    })
}

pub(super) fn list_registered_props(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(crate::layout_host::RegisteredPropReply::Names(names)) =
        crate::layout_host::with_layout_host_ref(scope, |h| h.registered_prop_query(None))
    {
        for s in names {
            if !out.contains(&s) {
                out.push(s);
            }
        }
    }
    let k = priv_key(scope, "diting:css_reg_map");
    if let Some(map) = global
        .get_private(scope, k)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let flat = map.as_array(scope);
        let mut i = 0u32;
        while i + 1 < flat.length() {
            if let Some(kv) = flat.get_index(scope, i) {
                let s = kv.to_rust_string_lossy(scope);
                if !out.contains(&s) {
                    out.push(s);
                }
            }
            i += 2;
        }
    }
    out
}

// ============================================================================
// Typed CSS value model, parsing, composition & interpolation
// ============================================================================

fn kebab_to_camel(prop: &str) -> String {
    if prop.starts_with("--") {
        return prop.to_string();
    }
    if prop == "float" {
        return "cssFloat".to_string();
    }
    let mut out = String::with_capacity(prop.len());
    let mut upper = false;
    for ch in prop.chars() {
        if ch == '-' {
            upper = true;
        } else if upper {
            out.push(ch.to_ascii_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn read_el_color(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<[f64; 4]> {
    let was = is_in_flush(scope, global);
    set_in_flush(scope, global, true);
    let out = {
        v8::tc_scope!(let tc, scope);
        call_global(tc, global, "getComputedStyle", &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|cs| {
                let ck = v8_str(tc, "color");
                call_method(tc, cs, "getPropertyValue", &[ck.into()])
            })
            .map(|v| v.to_rust_string_lossy(tc))
            .and_then(|s| parse_color_rgba(&s, None))
    };
    set_in_flush(scope, global, was);
    out
}

fn resolve_css_wide_kf(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    prop: &str,
    raw: &str,
    reg: Option<&RegMeta>,
) -> String {
    let low = raw.trim().to_ascii_lowercase();
    if low == "initial" {
        return reg.map(|r| r.initial.clone()).unwrap_or_default();
    }
    let read_parent = |sc: &mut v8::PinScope<'_, '_>| -> String {
        let Some(parent) =
            get_prop(sc, el, "parentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return reg.map(|r| r.initial.clone()).unwrap_or_default();
        };
        let was = is_in_flush(sc, global);
        set_in_flush(sc, global, true);
        let res = {
            v8::tc_scope!(let tc, sc);
            call_global(tc, global, "getComputedStyle", &[parent.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|cs| {
                    let pk = v8_str(tc, prop);
                    call_method(tc, cs, "getPropertyValue", &[pk.into()])
                })
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default()
        };
        set_in_flush(sc, global, was);
        if res.is_empty() {
            reg.map(|r| r.initial.clone()).unwrap_or_default()
        } else {
            res
        }
    };
    if low == "inherit" {
        return read_parent(scope);
    }
    if matches!(low.as_str(), "unset" | "revert" | "revert-layer") {
        if reg.is_some_and(|r| r.inherits) {
            return read_parent(scope);
        }
        return reg.map(|r| r.initial.clone()).unwrap_or_default();
    }
    raw.to_string()
}

fn read_el_font_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> diting_css::FontCtx {
    let mut ctx = diting_css::FontCtx::default();
    let parse_px = |s: &str| -> Option<f32> {
        let s = s.trim();
        let num = s.strip_suffix("px")?;
        num.trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    if let Some(nid) = el_nid(scope, el) {
        if let Some(fs) = crate::layout_host::with_layout_host(scope, |h| {
            h.computed_style_prop(nid, "font-size|style_only")
        })
        .and_then(|s| parse_px(&s))
        {
            ctx.own = fs;
        }
    }
    if let Some(root_nid) = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "documentElement"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|r| el_nid(scope, r))
    {
        if let Some(rfs) = crate::layout_host::with_layout_host(scope, |h| {
            h.computed_style_prop(root_nid, "font-size|style_only")
        })
        .and_then(|s| parse_px(&s))
        {
            ctx.root = rfs;
        }
    }
    if let Some(vw) = get_prop(scope, global, "innerWidth")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        ctx.viewport_w = vw as f32;
    }
    if let Some(vh) = get_prop(scope, global, "innerHeight")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        ctx.viewport_h = vh as f32;
    }
    ctx
}

fn parse_standard_or_custom(
    prop: &str,
    syntax_opt: Option<&str>,
    raw: &str,
    cur_color: Option<[f64; 4]>,
    fonts: &diting_css::FontCtx,
) -> Option<AnimVal> {
    if let Some(syn) = syntax_opt {
        return parse_for_syntax(syn, raw, cur_color, fonts);
    }
    if prop.starts_with("--") {
        return Some(AnimVal::Discrete(raw.trim().to_string()));
    }
    let t = raw.trim();
    if prop == "opacity" {
        return diting_css::eval_typed_dim(t, "<number>", fonts).map(|(n, _)| AnimVal::Number(n));
    }
    if prop == "color" || prop.ends_with("-color") {
        return parse_color_rgba(t, cur_color).map(AnimVal::Color);
    }
    if prop == "transform" {
        if t.eq_ignore_ascii_case("none") {
            return Some(AnimVal::TransformList(Vec::new()));
        }
        return parse_atom_for_type("transform-list", t, cur_color, fonts);
    }
    if let Some(px) = parse_length_px(t, fonts) {
        return Some(AnimVal::Length(px));
    }
    if let Some((n, "")) = split_num_unit(t) {
        return Some(AnimVal::Number(n));
    }
    Some(AnimVal::Discrete(t.to_string()))
}

pub(super) fn sample_waapi_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    pseudo: Option<&str>,
    prop: &str,
    underlying: &str,
) -> Option<String> {
    let mut visiting = vec![prop.to_string()];
    sample_waapi_prop_inner(scope, global, el, pseudo, prop, underlying, &mut visiting)
}

pub(super) fn sample_waapi_prop_inner(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    pseudo: Option<&str>,
    prop: &str,
    underlying: &str,
    visiting: &mut Vec<String>,
) -> Option<String> {
    let actx = get_actx(scope, global)?;
    let live = actx
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let len = live.length();
    if len == 0 {
        return None;
    }
    let camel = kebab_to_camel(prop);
    let mut matches: Vec<(u8, i32, Local<v8::Object>, Local<v8::Object>)> = Vec::new();
    for i in 0..len {
        let Some(a) = live
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if !is_relevant(scope, actx, a) {
            continue;
        }
        let Some(es) = eff_slot_of(scope, actx, a) else {
            continue;
        };
        let Some(tg) =
            get_prop(scope, es, "target").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if !tg.strict_equals(el.into()) {
            continue;
        }
        let ep = get_prop(scope, es, "pseudo")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope));
        if ep.as_deref() != pseudo {
            continue;
        }
        let is_trans =
            get_prop(scope, a, "isCssTransition").is_some_and(|v| v.boolean_value(scope));
        let prio = if is_trans { 0u8 } else { 1u8 };
        let seq = get_prop(scope, a, "seq")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        matches.push((prio, seq, a, es));
    }
    if matches.is_empty() {
        return None;
    }
    matches.sort_by_key(|(p, s, _, _)| (*p, *s));

    let reg = lookup_reg_meta(scope, global, prop);
    let syn_ref = reg.as_ref().map(|r| r.syntax.as_str());
    let needs_color = syn_ref.is_some_and(|s| s.contains("<color>"))
        || prop == "color"
        || prop.ends_with("-color");
    let mut cur_color_cache: Option<Option<[f64; 4]>> = None;
    let mut get_cur_color = |sc: &mut v8::PinScope<'_, '_>| -> Option<[f64; 4]> {
        if let Some(c) = cur_color_cache {
            return c;
        }
        // CSS Color 4 §4.4: `currentcolor` on `color` resolves against the
        // inherited/underlying color, never by re-sampling `el`'s own animated
        // `color` (which would recurse back into `sample_waapi_prop`).
        let c = if prop == "color" {
            parse_color_rgba(underlying, None)
        } else if needs_color {
            read_el_color(sc, global, el)
        } else {
            None
        };
        cur_color_cache = Some(c);
        c
    };

    let mut cur_str = underlying.to_string();
    let mut touched = false;
    let pk = v8_str(scope, "props");
    let cpk = v8_str(scope, "computed");
    let ek = v8_str(scope, "easing");
    let cmk = v8_str(scope, "composite");
    let prop_k = v8_str(scope, prop);
    let camel_k = v8_str(scope, &camel);

    for (_, _, a, es) in matches {
        let Some(kfs) =
            get_prop(scope, es, "keyframes").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let mut raw_kfs: Vec<(f64, String, String, String)> = Vec::new();
        for idx in 0..kfs.length() {
            let Some(item) = kfs
                .get_index(scope, idx)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let Some(props) = item
                .get(scope, pk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let val_opt = if props
                .has_own_property(scope, prop_k.into())
                .unwrap_or(false)
            {
                props.get(scope, prop_k.into())
            } else if camel != prop
                && props
                    .has_own_property(scope, camel_k.into())
                    .unwrap_or(false)
            {
                props.get(scope, camel_k.into())
            } else {
                None
            };
            let Some(val_v) = val_opt else { continue };
            let comp = item
                .get(scope, cpk.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let eas = item
                .get(scope, ek.into())
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "linear".to_string());
            let kf_comp = item
                .get(scope, cmk.into())
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "auto".to_string());
            raw_kfs.push((comp, val_v.to_rust_string_lossy(scope), eas, kf_comp));
        }
        if raw_kfs.is_empty() {
            continue;
        }
        let timing = get_prop(scope, es, "timing")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|o| Timing::from_js(scope, o))
            .unwrap_or_else(Timing::default_timing);
        let is_trans =
            get_prop(scope, a, "isCssTransition").is_some_and(|v| v.boolean_value(scope));
        let cur_time = if is_trans
            && get_f(scope, a, "hold").is_none()
            && (get_prop(scope, a, "createdInTurn").is_some_and(|v| v.boolean_value(scope))
                || get_f(scope, a, "createdWall").is_some_and(|cw| (pnow(scope) - cw).abs() < 16.0))
        {
            Some(0.0)
        } else {
            anim_current_time(scope, actx, a)
        };
        let rate = get_f(scope, a, "rate").unwrap_or(1.0);
        let (iter_opt, prog_opt) = compute_timing_progress(&timing, cur_time, rate);
        let Some(prog) = prog_opt else {
            continue;
        };
        let iter = iter_opt.unwrap_or(0.0);

        let eff_comp = get_str_opt(scope, es, "composite").unwrap_or_else(|| "replace".to_string());
        let iter_comp =
            get_str_opt(scope, es, "iterationComposite").unwrap_or_else(|| "replace".to_string());
        let needs_cur_color = needs_color
            && (cur_str.to_ascii_lowercase().contains("currentcolor")
                || raw_kfs
                    .iter()
                    .any(|(_, v, _, _)| v.to_ascii_lowercase().contains("currentcolor")));
        let cc = if needs_cur_color {
            get_cur_color(scope)
        } else {
            None
        };

        // Parse keyframes against current registration; drop invalid keyframes for typed custom props.
        let fonts = read_el_font_ctx(scope, global, el);
        let mut parsed_kfs: Vec<(f64, AnimVal, String, String)> = Vec::new();
        for (off, raw_v, eas, kfc) in raw_kfs {
            let resolved_wide = resolve_css_wide_kf(scope, global, el, prop, &raw_v, reg.as_ref());
            let Some(resolved_str) = super::anim_custom_sync::resolve_waapi_kf_vars(
                scope,
                global,
                el,
                pseudo,
                &resolved_wide,
                visiting,
            ) else {
                continue;
            };
            let Some(av) = parse_standard_or_custom(prop, syn_ref, &resolved_str, cc, &fonts)
            else {
                continue;
            };
            let eff_c = if kfc == "auto" { eff_comp.clone() } else { kfc };
            parsed_kfs.push((off, av, eas, eff_c));
        }
        if parsed_kfs.is_empty() {
            continue;
        }
        let underlying_av = parse_standard_or_custom(prop, syn_ref, &cur_str, cc, &fonts)
            .unwrap_or_else(|| AnimVal::Discrete(cur_str.clone()));

        // Insert neutral 0% / 100% keyframes if omitted.
        if parsed_kfs.first().is_some_and(|(o, _, _, _)| *o > 0.0) {
            parsed_kfs.insert(
                0,
                (
                    0.0,
                    underlying_av.clone(),
                    "linear".to_string(),
                    "replace".to_string(),
                ),
            );
        }
        if parsed_kfs.last().is_some_and(|(o, _, _, _)| *o < 1.0) {
            parsed_kfs.push((
                1.0,
                underlying_av.clone(),
                "linear".to_string(),
                "replace".to_string(),
            ));
        }

        // Apply iterationComposite ("accumulate") on raw keyframe values before effect composite.
        let iter_count = if iter_comp == "accumulate" && iter.is_finite() && iter >= 1.0 {
            (iter.floor() as u32).min(10_000)
        } else {
            0
        };
        let end_kf_val = parsed_kfs.last().map(|(_, v, _, _)| v.clone());
        let composed_kfs: Vec<(f64, AnimVal, String)> = parsed_kfs
            .into_iter()
            .map(|(off, mut val, eas, comp)| {
                if iter_count > 0 {
                    if let Some(ref end_v) = end_kf_val {
                        val = anim_accumulate_iters(&val, end_v, iter_count);
                    }
                }
                let final_v = match comp.as_str() {
                    "add" => anim_compose(&underlying_av, &val, true),
                    "accumulate" => anim_compose(&underlying_av, &val, false),
                    _ => val,
                };
                (off, final_v, eas)
            })
            .collect();

        let result_val = if composed_kfs.len() == 1 {
            composed_kfs[0].1.clone()
        } else if prog < composed_kfs[0].0 {
            let (o0, ref v0, ref e0) = composed_kfs[0];
            let (o1, ref v1, _) = composed_kfs[1];
            if (o1 - o0).abs() < 1e-12 {
                v0.clone()
            } else {
                let local = ease(e0, (prog - o0) / (o1 - o0));
                anim_lerp(v0, v1, local)
            }
        } else if prog > composed_kfs[composed_kfs.len() - 1].0 {
            let n = composed_kfs.len();
            let (o0, ref v0, ref e0) = composed_kfs[n - 2];
            let (o1, ref v1, _) = composed_kfs[n - 1];
            if (o1 - o0).abs() < 1e-12 {
                v1.clone()
            } else {
                let local = ease(e0, (prog - o0) / (o1 - o0));
                anim_lerp(v0, v1, local)
            }
        } else {
            let mut res = composed_kfs[composed_kfs.len() - 1].1.clone();
            for j in 0..composed_kfs.len() - 1 {
                let (o0, ref v0, ref e0) = composed_kfs[j];
                let (o1, ref v1, _) = composed_kfs[j + 1];
                if prog >= o0 && prog <= o1 {
                    let local = if (o1 - o0).abs() < 1e-12 {
                        1.0
                    } else {
                        ease(e0, (prog - o0) / (o1 - o0))
                    };
                    res = anim_lerp(v0, v1, local);
                    break;
                }
            }
            res
        };
        cur_str = format_computed_anim_val(prop, &result_val);
        touched = true;
    }

    touched.then_some(cur_str)
}

// ============================================================================
// Synchronous CSSTransition generation & flushing
// ============================================================================

fn css_seconds(raw: &str) -> f64 {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(ms) = s.strip_suffix("ms") {
        return ms.trim().parse::<f64>().unwrap_or(0.0) / 1000.0;
    }
    if let Some(sec) = s.strip_suffix('s') {
        return sec.trim().parse::<f64>().unwrap_or(0.0);
    }
    0.0
}

pub(super) fn el_nid(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> Option<i32> {
    crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0)
}

fn el_is_connected(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
) -> bool {
    if let Some(nid) = nid_opt {
        if crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(nid)).unwrap_or(false) {
            return true;
        }
    }
    get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope))
}

fn read_style_prop(
    scope: &mut v8::PinScope<'_, '_>,
    rend_opt: Option<Local<'_, v8::Object>>,
    nid_opt: Option<i32>,
    key: &str,
) -> String {
    if let Some(rend) = rend_opt {
        return read_rendered_str(scope, rend, key);
    }
    if let Some(nid) = nid_opt {
        let arg2 = format!("{key}|style_only");
        if let Some(val) =
            crate::layout_host::with_layout_host(scope, |h| h.computed_style_prop(nid, &arg2))
        {
            return val;
        }
    }
    String::new()
}

fn read_rendered_str(
    scope: &mut v8::PinScope<'_, '_>,
    rend: Local<'_, v8::Object>,
    key: &str,
) -> String {
    let ks = v8_str(scope, key);
    if !rend.has_own_property(scope, ks.into()).unwrap_or(false) {
        return String::new();
    }
    rend.get(scope, ks.into())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn cancel_active_transition(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<'_, v8::Array>,
    active_obj: Local<'_, v8::Object>,
    prop: &str,
) {
    let pk = v8_str(scope, prop);
    if let Some(old_slot) = active_obj
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        do_cancel(scope, actx, old_slot);
    }
    let _ = active_obj.delete(scope, pk.into());
}

#[allow(clippy::too_many_arguments)]
fn create_css_transition<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    actx: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    prop: &str,
    from_v: &str,
    to_v: &str,
    duration_s: f64,
    delay_s: f64,
    easing: &str,
    syntax: Option<&str>,
) -> Option<Local<'s, v8::Object>> {
    let ke_ctor = actx.get_index(scope, 7)?;
    let trans_ctor = get_prop(scope, global, "CSSTransition")
        .filter(|v| v.is_function())
        .or_else(|| actx.get_index(scope, 8))?;
    let dt = document_timeline(scope, actx)?;

    let kf0 = v8::Object::new(scope);
    let kf1 = v8::Object::new(scope);
    let key_name = kebab_to_camel(prop);
    let from_js: Local<v8::Value> = v8_str(scope, from_v).into();
    let to_js: Local<v8::Value> = v8_str(scope, to_v).into();
    set_prop(scope, kf0, &key_name, from_js);
    set_prop(scope, kf1, &key_name, to_js);
    let kf_arr = v8::Array::new(scope, 2);
    kf_arr.set_index(scope, 0, kf0.into());
    kf_arr.set_index(scope, 1, kf1.into());
    let kfs = parse_keyframes(scope, kf_arr.into(), "CSSTransition", 1)?;

    let timing = Timing {
        delay: delay_s * 1000.0,
        direction: "normal".to_string(),
        duration_auto: false,
        duration: (duration_s * 1000.0).max(0.0),
        easing: easing.to_string(),
        end_delay: 0.0,
        fill: "none".to_string(),
        iteration_start: 0.0,
        iterations: 1.0,
    };
    let eff = new_effect(
        scope,
        actx,
        ke_ctor,
        el.into(),
        kfs,
        &timing,
        "replace",
        None,
    )?;
    let anim = make_animation(scope, actx, trans_ctor, eff, dt)?;
    let a = priv_get_val_obj(scope, anim, PRIV_ANIM_SLOT)?;

    set_prop_bool(scope, a, "isCssTransition", true);
    set_str(scope, a, "transitionProperty", prop);
    set_str(scope, a, "transitionTarget", to_v);
    if let Some(syn) = syntax {
        set_str(scope, a, "transitionSyntax", syn);
    }
    let now = tl_now(scope, actx, a).unwrap_or_else(|| pnow(scope));
    set_opt_f(scope, a, "startTime", Some(now));
    set_null(scope, a, "hold");
    let wall = pnow(scope);
    set_opt_f(scope, a, "createdWall", Some(wall));
    set_prop_bool(scope, a, "createdInTurn", true);
    if let Some(cb) = make_native_fn(scope, cb_clear_trans_turn, "", 0, Some(a.into())) {
        let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
    }
    anim_changed(scope, actx, a);

    // Queue transitionrun / transitionstart / transitionend events.
    queue_transition_event(scope, global, el, "transitionrun", prop, 0.0, None);
    let active_elapsed = if delay_s < 0.0 {
        (-delay_s).min(duration_s).max(0.0)
    } else {
        0.0
    };
    if delay_s <= 0.0 {
        queue_transition_event(
            scope,
            global,
            el,
            "transitionstart",
            prop,
            active_elapsed,
            None,
        );
    } else {
        queue_transition_event(
            scope,
            global,
            el,
            "transitionstart",
            prop,
            0.0,
            Some(delay_s * 1000.0),
        );
    }
    let end_ms = ((duration_s + delay_s) * 1000.0).max(0.0);
    queue_transition_event(
        scope,
        global,
        el,
        "transitionend",
        prop,
        duration_s,
        Some(end_ms),
    );
    Some(a)
}

fn flush_transitions_for_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    snap_hint: Option<Local<'_, v8::Object>>,
) {
    if is_in_flush(scope, global) {
        return;
    }
    let nid_opt = el_nid(scope, el);
    if !el_is_connected(scope, el, nid_opt) {
        return;
    }
    let Some(actx) = get_actx(scope, global) else {
        return;
    };
    let Some(before_rec) = priv_get_obj(scope, el, PRIV_TRANS_BEFORE) else {
        return;
    };
    let now_ep = crate::webidl::core::bootstrap::current_mutation_epoch(scope, global);
    let last_ep = get_prop(scope, before_rec, "_epoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    if last_ep == now_ep {
        return;
    }
    set_in_flush(scope, global, true);
    set_prop_f64(scope, before_rec, "_epoch", now_ep);

    let rend_opt = snap_hint
        .and_then(|s| get_prop(scope, s, "rendered"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let has_host =
        nid_opt.is_some() && crate::layout_host::with_layout_host(scope, |_| true).unwrap_or(false);
    if rend_opt.is_none() && !has_host {
        set_in_flush(scope, global, false);
        return;
    }

    let prop_raw = read_style_prop(scope, rend_opt, nid_opt, "transition-property");
    if rend_opt.is_none() && prop_raw.is_empty() {
        set_in_flush(scope, global, false);
        return;
    }

    let active_obj = match priv_get_obj(scope, el, PRIV_TRANS_ACTIVE) {
        Some(o) => o,
        None => {
            let o = v8::Object::new(scope);
            priv_set(scope, el, PRIV_TRANS_ACTIVE, o.into());
            o
        }
    };
    let vals_obj = match get_prop(scope, before_rec, "vals")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(o) => o,
        None => {
            set_in_flush(scope, global, false);
            return;
        }
    };

    let dur_raw = read_style_prop(scope, rend_opt, nid_opt, "transition-duration");
    let del_raw = read_style_prop(scope, rend_opt, nid_opt, "transition-delay");
    let ease_raw = read_style_prop(scope, rend_opt, nid_opt, "transition-timing-function");
    let beh_raw = read_style_prop(scope, rend_opt, nid_opt, "transition-behavior");

    let tprops: Vec<String> = if prop_raw.is_empty() {
        vec!["all".to_string()]
    } else {
        split_top_commas(&prop_raw)
            .into_iter()
            .map(|s| s.to_string())
            .collect()
    };
    let durs: Vec<f64> = if dur_raw.is_empty() {
        vec![0.0]
    } else {
        split_top_commas(&dur_raw)
            .into_iter()
            .map(css_seconds)
            .collect()
    };
    let dels: Vec<f64> = if del_raw.is_empty() {
        vec![0.0]
    } else {
        split_top_commas(&del_raw)
            .into_iter()
            .map(css_seconds)
            .collect()
    };
    let eases: Vec<String> = if ease_raw.is_empty() {
        vec!["ease".to_string()]
    } else {
        split_top_commas(&ease_raw)
            .into_iter()
            .map(|s| s.to_string())
            .collect()
    };
    let behs: Vec<String> = if beh_raw.is_empty() {
        vec!["normal".to_string()]
    } else {
        split_top_commas(&beh_raw)
            .into_iter()
            .map(|s| s.to_ascii_lowercase())
            .collect()
    };

    let spec_for = |prop: &str| -> Option<(f64, f64, String, bool)> {
        if tprops.iter().any(|p| p.eq_ignore_ascii_case("none")) && tprops.len() == 1 {
            return None;
        }
        let idx = tprops
            .iter()
            .rposition(|p| p == prop || p.eq_ignore_ascii_case("all"))?;
        let dur = durs[idx % durs.len().max(1)];
        let del = dels[idx % dels.len().max(1)];
        if dur.max(0.0) + del <= 0.0 {
            return None;
        }
        let eas = eases[idx % eases.len().max(1)].clone();
        let allow_disc = behs[idx % behs.len().max(1)] == "allow-discrete";
        Some((dur, del, eas, allow_disc))
    };

    // Cancel any existing active transitions that are no longer matched by
    // transition-property, have combined duration <= 0, or whose @property was removed/retyped.
    if let Some(akeys) =
        active_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    {
        for i in 0..akeys.length() {
            let Some(kv) = akeys.get_index(scope, i) else {
                continue;
            };
            let p = kv.to_rust_string_lossy(scope);
            let Some(slot) = active_obj
                .get(scope, kv)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let ps = play_state_of(scope, actx, slot);
            if ps == "idle" || ps == "finished" {
                let _ = active_obj.delete(scope, kv);
                continue;
            }
            let drop_it = if spec_for(&p).is_none() {
                true
            } else if p.starts_with("--") {
                let old_syn = get_str_opt(scope, slot, "transitionSyntax");
                let cur_meta = lookup_reg_meta(scope, global, &p);
                match (old_syn, cur_meta) {
                    (Some(os), Some(cm)) => os != cm.syntax,
                    (Some(_), None) => true,
                    _ => false,
                }
            } else {
                false
            };
            if drop_it {
                cancel_active_transition(scope, actx, active_obj, &p);
            }
        }
    }

    // Collect custom-property (`--*`) candidates for synchronous `CSSTransition`
    // generation. Standard `TRANS_WATCHED` properties remain owned by
    // `anim_transition_d1n.rs` so native transition registration & cancel timing stay intact.
    let mut candidates: Vec<String> = Vec::new();
    let has_all = tprops.iter().any(|p| p.eq_ignore_ascii_case("all"));
    if has_all {
        for p in list_registered_props(scope, global) {
            if p.starts_with("--") && !candidates.contains(&p) {
                candidates.push(p);
            }
        }
        if let Some(vkeys) =
            vals_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            for i in 0..vkeys.length() {
                if let Some(kv) = vkeys.get_index(scope, i) {
                    let s = kv.to_rust_string_lossy(scope);
                    if s.starts_with("--") && !candidates.contains(&s) {
                        candidates.push(s);
                    }
                }
            }
        }
    } else {
        for p in &tprops {
            if p.starts_with("--") && !candidates.contains(p) {
                candidates.push(p.clone());
            }
        }
    }

    if !candidates.is_empty() {
        let cc = parse_color_rgba(&read_style_prop(scope, rend_opt, nid_opt, "color"), None);
        for prop in candidates {
            let pk = v8_str(scope, &prop);
            let after_v = read_style_prop(scope, rend_opt, nid_opt, &prop);
            let had_before = vals_obj.has_own_property(scope, pk.into()).unwrap_or(false);
            let before_v = if had_before {
                vals_obj
                    .get(scope, pk.into())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            } else {
                // Seed untracked property so future mutations see it.
                let av_js = v8_str(scope, &after_v);
                let _ = vals_obj.set(scope, pk.into(), av_js.into());
                continue;
            };

            let Some((dur, del, eas, allow_disc)) = spec_for(&prop) else {
                let av_js = v8_str(scope, &after_v);
                let _ = vals_obj.set(scope, pk.into(), av_js.into());
                continue;
            };

            // If an active transition exists and targets the SAME after_v, keep it running.
            if let Some(existing_slot) = active_obj
                .get(scope, pk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if get_str_opt(scope, existing_slot, "transitionTarget").as_deref()
                    == Some(after_v.as_str())
                {
                    continue;
                }
            }

            let reg = lookup_reg_meta(scope, global, &prop);
            let syn_ref = reg.as_ref().map(|r| r.syntax.as_str());
            let cur_syn_s = syn_ref.unwrap_or("");
            let syns_obj = match get_prop(scope, before_rec, "syns")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                Some(o) => o,
                None => {
                    let o = v8::Object::new(scope);
                    set_prop(scope, before_rec, "syns", o.into());
                    o
                }
            };
            let had_syn = syns_obj.has_own_property(scope, pk.into()).unwrap_or(false);
            let prev_syn_s = if had_syn {
                syns_obj
                    .get(scope, pk.into())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let cur_syn_js = v8_str(scope, cur_syn_s);
            let _ = syns_obj.set(scope, pk.into(), cur_syn_js.into());
            // CSS Properties & Values 1: registering or re-registering a custom
            // property must not trigger a CSS transition.
            if prop.starts_with("--") && had_syn && prev_syn_s != cur_syn_s {
                let av_js = v8_str(scope, &after_v);
                let _ = vals_obj.set(scope, pk.into(), av_js.into());
                continue;
            }
            if before_v == after_v {
                continue;
            }

            // Determine if transition should start (smoothly interpolable or allow-discrete).
            let is_custom = prop.starts_with("--");
            let can_start = if is_custom {
                match syn_ref {
                    None | Some("*") => allow_disc && !before_v.is_empty() && !after_v.is_empty(),
                    Some(syn) => {
                        let fonts = read_el_font_ctx(scope, global, el);
                        let pa = parse_for_syntax(syn, &before_v, cc, &fonts);
                        let pb = parse_for_syntax(syn, &after_v, cc, &fonts);
                        match (pa, pb) {
                            (Some(va), Some(vb)) => {
                                if can_smooth_lerp(&va, &vb) {
                                    true
                                } else {
                                    allow_disc
                                }
                            }
                            _ => false,
                        }
                    }
                }
            } else {
                TRANS_WATCHED.contains(&prop.as_str()) || allow_disc
            };

            // Cancel any previous active transition for this property before starting a new one.
            if active_obj
                .has_own_property(scope, pk.into())
                .unwrap_or(false)
            {
                cancel_active_transition(scope, actx, active_obj, &prop);
            }

            if can_start {
                if let Some(new_slot) = create_css_transition(
                    scope, global, actx, el, &prop, &before_v, &after_v, dur, del, &eas, syn_ref,
                ) {
                    let _ = active_obj.set(scope, pk.into(), new_slot.into());
                }
            }
            // Update stored before-change snapshot to current animated or final value.
            let cur_now = sample_waapi_prop(scope, global, el, None, &prop, &after_v)
                .unwrap_or_else(|| after_v.clone());
            let cv_js = v8_str(scope, &cur_now);
            let _ = vals_obj.set(scope, pk.into(), cv_js.into());
        }
    }
    set_in_flush(scope, global, false);
}

pub(crate) fn flush_pending_transitions(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_opt: Option<Local<'_, v8::Object>>,
) {
    if is_in_flush(scope, global) {
        return;
    }
    if let Some(el) = target_opt {
        flush_transitions_for_el(scope, global, el, None);
        return;
    }
    let now_ep = crate::webidl::core::bootstrap::current_mutation_epoch(scope, global);
    let fl_k = priv_key(scope, "diting:trans_flushed_epoch");
    let last_fl = global
        .get_private(scope, fl_k)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    if last_fl == now_ep {
        return;
    }
    let nv = v8::Number::new(scope, now_ep);
    let _ = global.set_private(scope, fl_k, nv.into());
    let Some(seeded) = get_or_init_set(scope, global, "diting:trans_seeded_els") else {
        return;
    };
    let arr = seeded.as_array(scope);
    for i in 0..arr.length() {
        let Some(el) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let nid_opt = el_nid(scope, el);
        if !el_is_connected(scope, el, nid_opt) {
            let _ = seeded.delete(scope, el.into());
            continue;
        }
        flush_transitions_for_el(scope, global, el, None);
    }
}

pub(crate) fn seed_before_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    prop: &str,
    val: &str,
) {
    if is_in_flush(scope, global) {
        return;
    }
    let nid_opt = el_nid(scope, el);
    if !el_is_connected(scope, el, nid_opt) {
        return;
    }
    let now_ep = crate::webidl::core::bootstrap::current_mutation_epoch(scope, global);
    let rec = match priv_get_obj(scope, el, PRIV_TRANS_BEFORE) {
        Some(r) => r,
        None => {
            let r = v8::Object::new(scope);
            let vals = v8::Object::new(scope);
            set_prop(scope, r, "vals", vals.into());
            set_prop_f64(scope, r, "_epoch", now_ep);
            priv_set(scope, el, PRIV_TRANS_BEFORE, r.into());
            if let Some(seeded) = get_or_init_set(scope, global, "diting:trans_seeded_els") {
                let _ = seeded.add(scope, el.into());
            }
            r
        }
    };
    if let Some(vals) =
        get_prop(scope, rec, "vals").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let pk = v8_str(scope, prop);
        let vv = v8_str(scope, val);
        let _ = vals.set(scope, pk.into(), vv.into());
    }
    if prop.starts_with("--") {
        let syns = match get_prop(scope, rec, "syns")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            Some(o) => o,
            None => {
                let o = v8::Object::new(scope);
                set_prop(scope, rec, "syns", o.into());
                o
            }
        };
        let pk = v8_str(scope, prop);
        if !syns.has_own_property(scope, pk.into()).unwrap_or(false) {
            let syn_s = lookup_reg_meta(scope, global, prop)
                .map(|r| r.syntax)
                .unwrap_or_default();
            let sv = v8_str(scope, &syn_s);
            let _ = syns.set(scope, pk.into(), sv.into());
        }
    }
}

/// Entry point called from `computed_style_d1q::lookup_prop`.
/// Flushes pending CSS transitions for `el`, samples live WAAPI / CSSTransition
/// animations on top of `underlying`, and updates `el`'s before-change snapshot.
pub(crate) fn flush_and_sample(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el_val: Local<'_, v8::Value>,
    pseudo: Option<&str>,
    prop: &str,
    underlying: &str,
    snapshot: Local<'_, v8::Object>,
) -> Option<String> {
    let el = Local::<v8::Object>::try_from(el_val).ok()?;
    if pseudo.is_none() {
        flush_transitions_for_el(scope, global, el, Some(snapshot));
    }
    let sampled = sample_waapi_prop(scope, global, el, pseudo, prop, underlying);
    if pseudo.is_none() {
        let final_v = sampled.as_deref().unwrap_or(underlying);
        seed_before_prop(scope, global, el, prop, final_v);
    }
    sampled
}
