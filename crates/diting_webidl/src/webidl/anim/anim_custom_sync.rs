//! Live WAAPI / `CSSTransition` `--*` custom-property override synchronization
//! into the single Rust cascade pass (`LayoutStyleHost::set_anim_custom_overrides`)
//! and `var()` resolution inside WAAPI keyframes.

use v8::Local;

use super::anim_interp::{
    el_nid, flush_pending_transitions, get_actx, get_or_init_set, is_in_flush,
    list_registered_props, sample_waapi_prop, sample_waapi_prop_inner, seed_before_prop,
    set_in_flush, PRIV_TRANS_BEFORE,
};
use super::anim_state::{eff_slot_of, is_relevant};
use crate::webidl::core::v8_util::{priv_get_obj, priv_key};
use crate::webidl::fetch::blob_form::{get_prop, v8_str};

pub(super) fn resolve_waapi_kf_vars(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    pseudo: Option<&str>,
    raw: &str,
    visiting: &mut Vec<String>,
) -> Option<String> {
    if !raw
        .as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"var("))
    {
        return Some(raw.to_string());
    }
    let mut custom = diting_css::CustomProps::new();
    let mut refs: Vec<String> = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i + 2 < bytes.len() {
        if bytes[i] == b'-' && bytes[i + 1] == b'-' {
            let start = i;
            i += 2;
            while i < bytes.len()
                && !bytes[i].is_ascii_whitespace()
                && !matches!(
                    bytes[i],
                    b')' | b',' | b'(' | b'[' | b']' | b'{' | b'}' | b';' | b':'
                )
            {
                i += 1;
            }
            if i > start + 2 {
                let nm = &raw[start..i];
                if !refs.iter().any(|r| r == nm) {
                    refs.push(nm.to_string());
                }
            }
        } else {
            i += 1;
        }
    }
    let nid_opt = el_nid(scope, el);
    for dep in refs {
        if visiting.iter().any(|v| v == &dep) {
            continue;
        }
        let base_dep = nid_opt
            .and_then(|nid| {
                let arg2 = format!("{dep}|style_only");
                crate::layout_host::with_layout_host(scope, |h| h.computed_style_prop(nid, &arg2))
            })
            .unwrap_or_default();
        visiting.push(dep.clone());
        let sampled = sample_waapi_prop_inner(scope, global, el, pseudo, &dep, &base_dep, visiting);
        visiting.pop();
        let val = sampled.unwrap_or(base_dep);
        if !val.is_empty() {
            custom.insert(dep, val);
        }
    }
    diting_css::substitute_vars(raw, &custom, 0)
}

fn seed_ancestors_registered_props(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let reg_props = list_registered_props(scope, global);
    if reg_props.is_empty() {
        return;
    }
    let mut cur = Some(el);
    for _ in 0..32 {
        let Some(node) = cur else { break };
        if priv_get_obj(scope, node, PRIV_TRANS_BEFORE).is_none() {
            if let Some(nid) = el_nid(scope, node) {
                for prop in &reg_props {
                    let arg2 = format!("{prop}|style_only");
                    let val = crate::layout_host::with_layout_host(scope, |h| {
                        h.computed_style_prop(nid, &arg2)
                    })
                    .unwrap_or_default();
                    seed_before_prop(scope, global, node, prop, &val);
                }
            }
        }
        cur = get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
}

pub(crate) fn current_anim_override_epoch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> f64 {
    let k = priv_key(scope, "diting:anim_ov_epoch");
    global
        .get_private(scope, k)
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
}

pub(crate) fn bump_anim_override_epoch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let k = priv_key(scope, "diting:anim_ov_epoch");
    let cur = current_anim_override_epoch(scope, global);
    let next = v8::Number::new(scope, cur + 1.0);
    let _ = global.set_private(scope, k, next.into());
}

/// Synchronize live WAAPI / `CSSTransition` `--*` custom-property values into
/// the Rust cascade host BEFORE `lookup_prop_base` reads computed styles so
/// standard properties (`margin-left: var(--x)`, `background: linear-gradient(var(--a), ...)`)
/// and inherited descendants resolve animated custom properties in one pass.
///
/// Returns `true` when `(el_opt, queried_kebab)` was itself sampled and injected
/// into the Rust cascade overrides, so `lookup_prop` must not sample WAAPI a
/// second time on top of the already-animated value.
pub(crate) fn sync_live_custom_anim_overrides(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el_opt: Option<Local<'_, v8::Object>>,
    queried_kebab: &str,
) -> bool {
    if is_in_flush(scope, global) {
        return false;
    }
    let pushed_k = priv_key(scope, "diting:anim_custom_pushed");
    let was_pushed = global
        .get_private(scope, pushed_k)
        .is_some_and(|v| v.boolean_value(scope));
    // Clear any stale overrides BEFORE seeding/flushing transitions so
    // `flush_pending_transitions` reads pure underlying (non-animated) styles.
    if was_pushed {
        let _ = crate::layout_host::with_layout_host(scope, |h| {
            h.set_anim_custom_overrides(Vec::new())
        });
    }
    if let Some(el) = el_opt {
        seed_ancestors_registered_props(scope, global, el);
    }
    if let Some(seeded) = get_or_init_set(scope, global, "diting:trans_seeded_els") {
        if seeded.size() > 0 {
            flush_pending_transitions(scope, global, None);
        }
    }
    let clear_pushed = |sc: &mut v8::PinScope<'_, '_>| {
        if was_pushed {
            let bv = v8::Boolean::new(sc, false);
            let _ = global.set_private(sc, pushed_k, bv.into());
            bump_anim_override_epoch(sc, global);
        }
    };
    let Some(actx) = get_actx(scope, global) else {
        clear_pushed(scope);
        return false;
    };
    let Some(live) = actx
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        clear_pushed(scope);
        return false;
    };
    let len = live.length();
    if len == 0 {
        clear_pushed(scope);
        return false;
    }
    set_in_flush(scope, global, true);
    let pk = v8_str(scope, "props");
    let mut pairs: Vec<(Local<v8::Object>, i32, String)> = Vec::new();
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
        if get_prop(scope, es, "pseudo").is_some_and(|v| v.is_string()) {
            continue;
        }
        let Some(tg) =
            get_prop(scope, es, "target").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(nid) = el_nid(scope, tg) else {
            continue;
        };
        let Some(kfs) =
            get_prop(scope, es, "keyframes").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        for j in 0..kfs.length() {
            let Some(props) = kfs
                .get_index(scope, j)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|item| item.get(scope, pk.into()))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let Some(names) =
                props.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            else {
                continue;
            };
            for k in 0..names.length() {
                let Some(nv) = names.get_index(scope, k) else {
                    continue;
                };
                let p = nv.to_rust_string_lossy(scope);
                if p.starts_with("--") && !pairs.iter().any(|(_, n, pr)| *n == nid && pr == &p) {
                    pairs.push((tg, nid, p));
                }
            }
        }
    }
    if pairs.is_empty() {
        set_in_flush(scope, global, false);
        clear_pushed(scope);
        return false;
    }
    let queried_nid = el_opt.and_then(|el| el_nid(scope, el));
    let mut queried_sampled = false;
    let mut grouped: crate::layout_host::AnimCustomOverrides = Vec::new();
    for (tg, nid, prop) in pairs {
        let arg2 = format!("{prop}|style_only");
        let underlying =
            crate::layout_host::with_layout_host(scope, |h| h.computed_style_prop(nid, &arg2))
                .unwrap_or_default();
        if let Some(val) = sample_waapi_prop(scope, global, tg, None, &prop, &underlying) {
            if queried_nid == Some(nid) && queried_kebab == prop {
                queried_sampled = true;
            }
            let opt_v = (!val.is_empty()).then_some(val);
            if let Some((_, list)) = grouped.iter_mut().find(|(n, _)| *n == nid) {
                list.push((prop, opt_v));
            } else {
                grouped.push((nid, vec![(prop, opt_v)]));
            }
        }
    }
    let has_any = !grouped.is_empty();
    let bv = v8::Boolean::new(scope, has_any);
    let _ = global.set_private(scope, pushed_k, bv.into());
    let _ = crate::layout_host::with_layout_host(scope, |h| h.set_anim_custom_overrides(grouped));
    set_in_flush(scope, global, false);
    if has_any || was_pushed {
        bump_anim_override_epoch(scope, global);
    }
    queried_sampled
}
