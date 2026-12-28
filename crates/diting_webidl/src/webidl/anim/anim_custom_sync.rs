//! Live WAAPI / `CSSTransition` `--*` custom-property override synchronization
//! into the single Rust cascade pass (`LayoutStyleHost::set_anim_custom_overrides`)
//! and `var()` resolution inside WAAPI keyframes.

use v8::Local;

use super::anim_interp::{
    PRIV_TRANS_BEFORE, el_nid, flush_ancestors_transitions, flush_pending_transitions, get_actx,
    get_or_init_set, is_in_flush, list_registered_prop_entries, sample_waapi_prop,
    sample_waapi_prop_inner, set_in_flush,
};
use super::anim_state::{eff_slot_of, is_relevant};
use crate::webidl::core::v8_util::{priv_get_obj, priv_key, priv_set, set_prop_f64};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};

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

fn current_reg_sheet_sig(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> u64 {
    let sep = crate::document::stylesheet_epoch(scope).unwrap_or_else(|| {
        crate::webidl::core::bootstrap::current_mutation_epoch(scope, global) as u64
    });
    let (cssom_gen, has_adopted) = crate::realm_state::with_active_realm_ref(scope, |st| {
        (st.cssom_anim_gen.get(), st.has_adopted_sheets.get())
    })
    .unwrap_or((0, true));
    let adopted_sig = if has_adopted {
        crate::dom_wrapper::cached_main_doc_fast(scope)
            .or_else(|| crate::webidl::core::v8_util::prop_obj(scope, global, "document"))
            .map_or(0u64, |doc| {
                super::anim_transition::adopted_sig_fast(scope, doc)
            })
    } else {
        0u64
    };
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in [sep, cssom_gen, adopted_sig] {
        h = (h ^ part).wrapping_mul(0x0100_0000_01b3);
    }
    // 53-bit exact-f64 non-MAX signature so it fits cleanly in V8 Number and
    // never collides with `u64::MAX` sentinel in `reg_sheet_checked_epoch`.
    ((h ^ (h >> 53)) & 0x001f_ffff_ffff_ffff).max(1)
}

/// Document-level cached snapshot of registered custom properties (`@property`
/// and `CSS.registerProperty`), rebuilt only when `(stylesheet_epoch, cssom_gen,
/// adoptedStyleSheets_sig, js_reg_len)` advances.
fn cached_doc_reg_snap<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> (f64, bool, bool, Option<Local<'s, v8::Object>>) {
    let sep = current_reg_sheet_sig(scope, global) as f64;
    let jlen = {
        let rk = priv_key(scope, "diting:css_reg_map");
        global
            .get_private(scope, rk)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
            .map_or(0.0, |m| m.size() as f64)
    };
    let ck = priv_key(scope, "diting:reg_snap_cache");
    if let Some(arr) = global
        .get_private(scope, ck)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let c_sep = arr
            .get_index(scope, 0)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(-1.0);
        let c_jlen = arr
            .get_index(scope, 1)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(-1.0);
        if c_sep == sep && c_jlen == jlen {
            let reg_gen = arr
                .get_index(scope, 2)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let has_any = arr
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope));
            let has_inh = arr
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope));
            let snap = arr
                .get_index(scope, 5)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            return (reg_gen, has_any, has_inh, snap);
        }
        let prev_gen = arr
            .get_index(scope, 2)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let next_gen = prev_gen + 1.0;
        let entries = list_registered_prop_entries(scope, global);
        let has_any = !entries.is_empty();
        let has_inh = entries.iter().any(|(_, _, inh, _)| *inh);
        let snap_opt = if has_any {
            let snap = v8::Object::new(scope);
            for (name, syn, _, init) in &entries {
                let pair = v8::Array::new(scope, 2);
                let iv: Local<v8::Value> = v8_str(scope, init).into();
                let sv: Local<v8::Value> = v8_str(scope, syn).into();
                pair.set_index(scope, 0, iv);
                pair.set_index(scope, 1, sv);
                let nk = v8_str(scope, name);
                let _ = snap.set(scope, nk.into(), pair.into());
            }
            Some(snap)
        } else {
            None
        };
        let sep_v: Local<v8::Value> = v8::Number::new(scope, sep).into();
        let jlen_v: Local<v8::Value> = v8::Number::new(scope, jlen).into();
        let gen_v: Local<v8::Value> = v8::Number::new(scope, next_gen).into();
        let any_v: Local<v8::Value> = v8::Boolean::new(scope, has_any).into();
        let inh_v: Local<v8::Value> = v8::Boolean::new(scope, has_inh).into();
        let snap_v: Local<v8::Value> = snap_opt
            .map(Into::into)
            .unwrap_or_else(|| v8::null(scope).into());
        arr.set_index(scope, 0, sep_v);
        arr.set_index(scope, 1, jlen_v);
        arr.set_index(scope, 2, gen_v);
        arr.set_index(scope, 3, any_v);
        arr.set_index(scope, 4, inh_v);
        arr.set_index(scope, 5, snap_v);
        return (next_gen, has_any, has_inh, snap_opt);
    }
    let entries = list_registered_prop_entries(scope, global);
    let has_any = !entries.is_empty();
    let has_inh = entries.iter().any(|(_, _, inh, _)| *inh);
    let snap_opt = if has_any {
        let snap = v8::Object::new(scope);
        for (name, syn, _, init) in &entries {
            let pair = v8::Array::new(scope, 2);
            let iv: Local<v8::Value> = v8_str(scope, init).into();
            let sv: Local<v8::Value> = v8_str(scope, syn).into();
            pair.set_index(scope, 0, iv);
            pair.set_index(scope, 1, sv);
            let nk = v8_str(scope, name);
            let _ = snap.set(scope, nk.into(), pair.into());
        }
        Some(snap)
    } else {
        None
    };
    let arr = v8::Array::new(scope, 6);
    let sep_v: Local<v8::Value> = v8::Number::new(scope, sep).into();
    let jlen_v: Local<v8::Value> = v8::Number::new(scope, jlen).into();
    let gen_v: Local<v8::Value> = v8::Number::new(scope, 1.0).into();
    let any_v: Local<v8::Value> = v8::Boolean::new(scope, has_any).into();
    let inh_v: Local<v8::Value> = v8::Boolean::new(scope, has_inh).into();
    let snap_v: Local<v8::Value> = snap_opt
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    arr.set_index(scope, 0, sep_v);
    arr.set_index(scope, 1, jlen_v);
    arr.set_index(scope, 2, gen_v);
    arr.set_index(scope, 3, any_v);
    arr.set_index(scope, 4, inh_v);
    arr.set_index(scope, 5, snap_v);
    let _ = global.set_private(scope, ck, arr.into());
    (1.0, has_any, has_inh, snap_opt)
}

fn seed_ancestors_registered_props(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let (reg_gen, has_any, has_inherited, Some(reg_snap)) = cached_doc_reg_snap(scope, global)
    else {
        return;
    };
    if !has_any {
        return;
    }
    let seeded_k = priv_key(scope, "diting:reg_seeded_gen");
    let el_gen = el
        .get_private(scope, seeded_k)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if el_gen == reg_gen {
        return;
    }
    let now_ep = crate::webidl::core::bootstrap::current_mutation_epoch(scope, global);
    let gen_v: Local<v8::Value> = v8::Number::new(scope, reg_gen).into();
    let max_depth = if has_inherited { 32 } else { 1 };
    let mut cur = Some(el);
    for _ in 0..max_depth {
        let Some(node) = cur else { break };
        let node_gen = node
            .get_private(scope, seeded_k)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        if node_gen == reg_gen {
            break;
        }
        let _ = node.set_private(scope, seeded_k, gen_v);
        if priv_get_obj(scope, node, PRIV_TRANS_BEFORE).is_none()
            && let Some(nid) = el_nid(scope, node)
        {
            let connected =
                crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(nid)).unwrap_or(false);
            if connected {
                let rec = v8::Object::new(scope);
                let vals = v8::Object::new(scope);
                set_prop(scope, rec, "vals", vals.into());
                set_prop(scope, rec, "baseRegSnap", reg_snap.into());
                set_prop_f64(scope, rec, "_epoch", now_ep);
                if let Some(overrides) = crate::layout_host::with_layout_host(scope, |h| {
                    h.dom_custom_props_all_for(nid, "|reg_only")
                }) {
                    for (prop, val) in overrides {
                        let pk = v8_str(scope, &prop);
                        let vv = v8_str(scope, &val);
                        let _ = vals.set(scope, pk.into(), vv.into());
                    }
                }
                priv_set(scope, node, PRIV_TRANS_BEFORE, rec.into());
                if let Some(seeded) = get_or_init_set(scope, global, "diting:trans_seeded_els") {
                    let _ = seeded.add(scope, node.into());
                    let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
                        st.has_waapi_or_reg_props.set(true);
                    });
                }
            }
        }
        if !has_inherited {
            break;
        }
        cur = get_prop(scope, node, "parentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
}

pub(crate) fn current_anim_override_epoch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> f64 {
    if let Some(ep) =
        crate::realm_state::with_active_realm_ref(scope, |st| st.anim_override_epoch.get() as f64)
    {
        return ep;
    }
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
    if crate::realm_state::with_active_realm_ref(scope, |st| {
        st.anim_override_epoch
            .set(st.anim_override_epoch.get().wrapping_add(1));
    })
    .is_some()
    {
        return;
    }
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
    // O(1) pure-Rust short-circuit when the realm has no pushed overrides, no
    // WAAPI animations / JS-registered custom properties / transition seeds,
    // and no `@property` rules in the current stylesheet epoch.
    if let Some((was_pushed_r, has_waapi, checked_ep, sheet_has_any)) =
        crate::realm_state::with_active_realm_ref(scope, |st| {
            (
                st.anim_custom_pushed.get(),
                st.has_waapi_or_reg_props.get(),
                st.reg_sheet_checked_epoch.get(),
                st.reg_sheet_has_any.get(),
            )
        })
        && !was_pushed_r
        && !has_waapi
    {
        let cur_sep = current_reg_sheet_sig(scope, global);
        let has_sheet_reg = if checked_ep == cur_sep {
            sheet_has_any
        } else {
            let any = !list_registered_prop_entries(scope, global).is_empty();
            let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
                st.reg_sheet_checked_epoch.set(cur_sep);
                st.reg_sheet_has_any.set(any);
            });
            any
        };
        if !has_sheet_reg {
            return false;
        }
    }
    let pushed_k = priv_key(scope, "diting:anim_custom_pushed");
    let was_pushed =
        crate::realm_state::with_active_realm_ref(scope, |st| st.anim_custom_pushed.get())
            .unwrap_or_else(|| {
                global
                    .get_private(scope, pushed_k)
                    .is_some_and(|v| v.boolean_value(scope))
            });
    // Clear any stale overrides BEFORE seeding/flushing transitions so
    // `flush_pending_transitions` reads pure underlying (non-animated) styles.
    if was_pushed {
        let _ = crate::layout_host::with_layout_host(scope, |h| {
            h.set_anim_custom_overrides(Vec::new())
        });
    }
    if let Some(el) = el_opt {
        seed_ancestors_registered_props(scope, global, el);
        flush_ancestors_transitions(scope, global, el);
    } else if let Some(seeded) = get_or_init_set(scope, global, "diting:trans_seeded_els")
        && seeded.size() > 0
    {
        flush_pending_transitions(scope, global, None);
    }
    let clear_pushed = |sc: &mut v8::PinScope<'_, '_>| {
        if was_pushed {
            let _ = crate::realm_state::with_active_realm_ref(sc, |st| {
                st.anim_custom_pushed.set(false);
            });
            let bv = v8::Boolean::new(sc, false);
            let _ = global.set_private(sc, pushed_k, bv.into());
            bump_anim_override_epoch(sc, global);
        }
    };
    // O(1) short-circuit when no pushed overrides exist and no live WAAPI /
    // CSSTransition animation targets any `--*` custom property: skip scanning
    // `actx[5]` on every `getComputedStyle(el).<prop>` lookup.
    if !was_pushed
        && crate::realm_state::with_active_realm_ref(scope, |st| {
            !st.has_live_custom_prop_anim.get()
        })
        .unwrap_or(false)
    {
        return false;
    }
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
    let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
        st.anim_custom_pushed.set(has_any);
    });
    let bv = v8::Boolean::new(scope, has_any);
    let _ = global.set_private(scope, pushed_k, bv.into());
    let _ = crate::layout_host::with_layout_host(scope, |h| h.set_anim_custom_overrides(grouped));
    set_in_flush(scope, global, false);
    if has_any || was_pushed {
        bump_anim_override_epoch(scope, global);
    }
    queried_sampled
}
