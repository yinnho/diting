//! Native WebIDL `FontFaceSet` & `Document.prototype.fonts` (Phase C3b).

use super::fontface_api::match_css::{
    match_faces_css_fonts_4, parse_font_query, parse_stretch_range, parse_style_range,
    parse_unicode_ranges, parse_weight_range, strip_outer_quotes, validate_ff_desc, FaceCandidate,
    FaceStyle, FontQuery,
};
use super::fontface_api::{
    alloc_face_id, call_sync_ffs, create_promise_resolvers, rejected_illegal, rejected_promise,
    FF_DEFAULTS, PRIV_FF_ST,
};
use crate::webidl::core::convert::{
    dom_string, fail, illegal_invocation, new_dom_exception, throw_dom_exception,
};
use crate::webidl::core::v8_helpers::{rv_opt, set_istr};
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_map, as_obj, as_set, idx_arr, idx_i32, idx_obj, istr, priv_get, priv_get_obj,
    priv_get_val_obj, priv_has_val, priv_set, prop_obj, webidl_cb,
};
use crate::webidl::core::value_families::{
    build_sub_iface, call_method, define_method_on, object_create, require_args, seal_iface,
};
use crate::webidl::finalize::finalize_core::{get_proto, ObjHelpers};
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn};
use v8::{Local, Name, PropertyAttribute};

const PRIV_FFS_ST: &[u8] = b"diting#ffs_st";
const PRIV_DOC_FFS: &[u8] = b"diting#doc_ffs";

// ---------------------------------------------------------------------------
// FontFaceSet helpers
// ---------------------------------------------------------------------------

fn ffs_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_obj(scope, this, PRIV_FFS_ST)
}

fn ffs_faces_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Set>> {
    let fk = istr(scope, b"faces");
    as_set(st.get(scope, fk.into())?)
}

fn doc_nid_of_ffs(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) -> u32 {
    let dk = istr(scope, b"doc");
    let Some(doc) = st.get(scope, dk.into()).and_then(as_obj) else {
        return 0;
    };
    let Some(root) = prop_obj(scope, doc, "_root") else {
        return 0;
    };
    crate::dom_wrapper::dom_node_nid(scope, root)
        .filter(|&n| n > 0)
        .map(|n| n as u32)
        .unwrap_or(0)
}

fn doc_base_url_of_ffs(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) -> String {
    let dk = istr(scope, b"doc");
    let Some(doc) = st.get(scope, dk.into()).and_then(as_obj) else {
        return String::new();
    };
    if prop_obj(scope, doc, "_iframeEl").is_some() {
        return crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, doc);
    }
    String::new()
}

fn is_font_face(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    v.is_object() && !v.is_null() && !v.is_function() && priv_has_val(scope, v, PRIV_FF_ST)
}

/// Project live CSS `@font-face` rules for the owning document into `ffs_st.cssList`,
/// preserving JS `FontFace` identity across reads via `ffs_st.cssMap`.
fn refresh_css_faces(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ffs_st: Local<'_, v8::Object>,
) {
    let Some((_, ffp)) = get_proto(scope, global, "FontFace") else {
        return;
    };
    let doc_nid = doc_nid_of_ffs(scope, ffs_st);
    let base_hint = doc_base_url_of_ffs(scope, global, ffs_st);

    let Some(rules) =
        crate::layout_host::with_layout_host_ref(scope, |h| h.font_css_rules(doc_nid, &base_hint))
    else {
        return;
    };

    let cmk = istr(scope, b"cssMap");
    let Some(css_map) = ffs_st.get(scope, cmk.into()).and_then(as_map) else {
        return;
    };

    let new_list = v8::Array::new(scope, rules.len() as i32);
    let active_keys = v8::Set::new(scope);

    for (idx, rule) in rules.into_iter().enumerate() {
        let i = idx as u32;
        let key_v: Local<v8::Value> = v8::String::new(scope, &rule.key).unwrap().into();
        let _ = active_keys.add(scope, key_v);
        if let Some(existing) = css_map.get(scope, key_v) {
            if !existing.is_undefined() {
                new_list.set_index(scope, i, existing);
                continue;
            }
        }

        let Some(face_obj) = object_create(scope, ffp) else {
            continue;
        };
        let Some((loaded_v, resolve_v, reject_v)) = create_promise_resolvers(scope, global) else {
            continue;
        };
        let desc_obj = v8::Object::new(scope);
        for &(k, def_v) in FF_DEFAULTS {
            let ks = v8::String::new(scope, k).unwrap();
            let raw_val = rule
                .descriptors
                .iter()
                .find(|(dk, _)| *dk == k)
                .map(|(_, v)| v.as_str());
            let final_val = raw_val
                .and_then(|s| validate_ff_desc(k, s))
                .unwrap_or_else(|| def_v.to_string());
            let _ = desc_obj.set(
                scope,
                ks.into(),
                v8::String::new(scope, &final_val).unwrap().into(),
            );
        }
        let sources_arr = v8::Array::new(scope, rule.sources.len() as i32);
        for (si, (kind, val)) in rule.sources.into_iter().enumerate() {
            let pair = v8::Array::new(scope, 2);
            let kv = v8::String::new(scope, &kind).unwrap();
            let vv = v8::String::new(scope, &val).unwrap();
            pair.set_index(scope, 0, kv.into());
            pair.set_index(scope, 1, vv.into());
            sources_arr.set_index(scope, si as u32, pair.into());
        }
        let sources_v: Local<v8::Value> = sources_arr.into();
        let base_v: Local<v8::Value> = if rule.base_url.is_empty() {
            istr(scope, b"about:blank").into()
        } else {
            v8::String::new(scope, &rule.base_url).unwrap().into()
        };
        let face_id = alloc_face_id(scope);
        let owners = v8::Set::new(scope);
        let _ = owners.add(scope, ffs_st.into());

        let fst = v8::Object::new(scope);
        let pairs: [(&str, Local<v8::Value>); 12] = [
            ("id", v8::Number::new(scope, face_id as f64).into()),
            (
                "family",
                v8::String::new(scope, &rule.family).unwrap().into(),
            ),
            ("desc", desc_obj.into()),
            ("status", istr(scope, b"unloaded").into()),
            ("loaded", loaded_v),
            ("resolve", resolve_v),
            ("reject", reject_v),
            ("sources", sources_v),
            ("baseUrl", base_v),
            ("cssKey", key_v),
            ("owners", owners.into()),
            (
                "originClean",
                v8::Boolean::new(scope, rule.origin_clean).into(),
            ),
        ];
        for (k, v) in pairs {
            let ks = v8::String::new(scope, k).unwrap();
            let _ = fst.set(scope, ks.into(), v);
        }
        priv_set(scope, face_obj, PRIV_FF_ST, fst.into());
        let _ = css_map.set(scope, key_v, face_obj.into());
        new_list.set_index(scope, i, face_obj.into());
    }

    // Prune removed stylesheet rules from cssMap.
    let map_arr = css_map.as_array(scope);
    let mut j = 0u32;
    while j + 1 < map_arr.length() {
        if let Some(k) = map_arr.get_index(scope, j) {
            if active_keys.has(scope, k) == Some(false) {
                let _ = css_map.delete(scope, k);
            }
        }
        j += 2;
    }

    set_istr(scope, ffs_st, b"cssList", new_list.into());
}

fn all_faces_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ffs_st: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    refresh_css_faces(scope, global, ffs_st);
    let clk = istr(scope, b"cssList");
    let css_arr = ffs_st.get(scope, clk.into()).and_then(as_arr);
    let man_arr = ffs_faces_set(scope, ffs_st).map(|s| s.as_array(scope));
    let css_len = css_arr.map(|a| a.length()).unwrap_or(0);
    let man_len = man_arr.map(|a| a.length()).unwrap_or(0);
    let out = v8::Array::new(scope, (css_len + man_len) as i32);
    let mut idx = 0u32;
    if let Some(ca) = css_arr {
        for i in 0..ca.length() {
            if let Some(v) = ca.get_index(scope, i) {
                if !v.is_undefined() {
                    out.set_index(scope, idx, v);
                    idx += 1;
                }
            }
        }
    }
    if let Some(ma) = man_arr {
        for i in 0..ma.length() {
            if let Some(v) = ma.get_index(scope, i) {
                out.set_index(scope, idx, v);
                idx += 1;
            }
        }
    }
    out
}

fn matching_faces<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ffs_st: Local<'_, v8::Object>,
    query: &FontQuery,
    text: &str,
) -> Vec<Local<'s, v8::Value>> {
    let arr = all_faces_array(scope, global, ffs_st);
    let fk = istr(scope, b"family");
    let dk = istr(scope, b"desc");
    let wk = istr(scope, b"weight");
    let stk = istr(scope, b"stretch");
    let syk = istr(scope, b"style");
    let urk = istr(scope, b"unicodeRange");

    let mut js_faces: Vec<Local<'s, v8::Value>> = Vec::with_capacity(arr.length() as usize);
    let mut candidates: Vec<FaceCandidate> = Vec::with_capacity(arr.length() as usize);

    for i in 0..arr.length() {
        let Some(f) = arr.get_index(scope, i) else {
            continue;
        };
        let Some(fst) = priv_get_val_obj(scope, f, PRIV_FF_ST) else {
            continue;
        };
        let fam_raw = fst
            .get(scope, fk.into())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let desc = fst.get(scope, dk.into()).and_then(as_obj);
        let get_d = |scope: &mut v8::PinScope<'_, '_>, key: Local<v8::String>, def: &str| {
            desc.and_then(|d| d.get(scope, key.into()))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| def.to_string())
        };
        let w_s = get_d(scope, wk, "normal");
        let st_s = get_d(scope, stk, "normal");
        let sy_s = get_d(scope, syk, "normal");
        let ur_s = get_d(scope, urk, "U+0-10FFFF");

        let idx = js_faces.len();
        js_faces.push(f);
        candidates.push(FaceCandidate {
            idx,
            family: strip_outer_quotes(&fam_raw).to_ascii_lowercase(),
            weight: parse_weight_range(&w_s).unwrap_or((400.0, 400.0)),
            stretch: parse_stretch_range(&st_s).unwrap_or((100.0, 100.0)),
            style: parse_style_range(&sy_s).unwrap_or(FaceStyle::Normal),
            unicode_ranges: parse_unicode_ranges(&ur_s),
        });
    }

    let matched = match_faces_css_fonts_4(query, text, &candidates);
    matched.into_iter().map(|idx| js_faces[idx]).collect()
}

// ---------------------------------------------------------------------------
// FontFaceSet callbacks
// ---------------------------------------------------------------------------

webidl_cb!(pub(crate) fn cb_ffs_noop(_scope, _args) {});

fn ffs_has_any_loading(scope: &mut v8::PinScope<'_, '_>, ffs_st: Local<'_, v8::Object>) -> bool {
    let sk = istr(scope, b"status");
    let check_arr = |scope: &mut v8::PinScope<'_, '_>, arr: Local<'_, v8::Array>| -> bool {
        for i in 0..arr.length() {
            if let Some(f) = arr.get_index(scope, i) {
                if let Some(fst) = priv_get_val_obj(scope, f, PRIV_FF_ST) {
                    if fst
                        .get(scope, sk.into())
                        .is_some_and(|v| v.to_rust_string_lossy(scope) == "loading")
                    {
                        return true;
                    }
                }
            }
        }
        false
    };
    let clk = istr(scope, b"cssList");
    if let Some(ca) = ffs_st.get(scope, clk.into()).and_then(as_arr) {
        if check_arr(scope, ca) {
            return true;
        }
    }
    if let Some(faces) = ffs_faces_set(scope, ffs_st) {
        if check_arr(scope, faces.as_array(scope)) {
            return true;
        }
    }
    false
}

/// CSS Font Loading §4.2: transition `FontFaceSet.ready` between pending and
/// fulfilled whenever any member `FontFace` enters or leaves `"loading"`.
pub(crate) fn sync_ffs_ready_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ffs_st: Local<'_, v8::Object>,
) {
    let any_loading = ffs_has_any_loading(scope, ffs_st);
    let pk = istr(scope, b"readyPending");
    let is_pending = ffs_st
        .get(scope, pk.into())
        .is_some_and(|v| v.boolean_value(scope));
    if any_loading {
        if !is_pending {
            if let Some((ready_p, res_fn, _rej_fn)) = create_promise_resolvers(scope, global) {
                set_istr(scope, ffs_st, b"ready", ready_p);
                set_istr(scope, ffs_st, b"readyResolve", res_fn);
                let tv = v8::Boolean::new(scope, true);
                set_istr(scope, ffs_st, b"readyPending", tv.into());
            }
        }
    } else if is_pending {
        let fv = v8::Boolean::new(scope, false);
        set_istr(scope, ffs_st, b"readyPending", fv.into());
        let rrk = istr(scope, b"readyResolve");
        let fk = istr(scope, b"ffs");
        let ffs_v = ffs_st
            .get(scope, fk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        if let Some(res_fn) = ffs_st.get(scope, rrk.into()).and_then(as_fn) {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            set_istr(scope, ffs_st, b"readyResolve", undef);
            v8::tc_scope!(let tc, scope);
            let _ = res_fn.call(tc, undef, &[ffs_v]);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
}

pub(crate) fn sync_owners_ready_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ff_st: Local<'_, v8::Object>,
) {
    let ok = istr(scope, b"owners");
    if let Some(owners) = ff_st.get(scope, ok.into()).and_then(as_set) {
        let arr = owners.as_array(scope);
        for i in 0..arr.length() {
            if let Some(ffs_st) = idx_obj(scope, arr, i) {
                sync_ffs_ready_state(scope, global, ffs_st);
            }
        }
    }
}

/// Demand-load any unloaded CSS-connected `@font-face` rules whose family is
/// used by connected text-bearing elements in this `FontFaceSet`'s document.
pub(crate) fn demand_load_used_css_fonts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ffs_st: Local<'_, v8::Object>,
) {
    refresh_css_faces(scope, global, ffs_st);
    let clk = istr(scope, b"cssList");
    let Some(css_arr) = ffs_st.get(scope, clk.into()).and_then(as_arr) else {
        sync_ffs_ready_state(scope, global, ffs_st);
        return;
    };
    if css_arr.length() == 0 {
        sync_ffs_ready_state(scope, global, ffs_st);
        return;
    }
    // Fast-path: if every CSS-connected `@font-face` is already loading/loaded/error,
    // skip the expensive DOM + stylesheet `font_used_families` scan completely.
    let sk = istr(scope, b"status");
    let mut has_unloaded = false;
    for i in 0..css_arr.length() {
        let Some(face_v) = css_arr.get_index(scope, i) else {
            continue;
        };
        let Some(fst) = priv_get_val_obj(scope, face_v, PRIV_FF_ST) else {
            continue;
        };
        let status = fst
            .get(scope, sk.into())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if status == "unloaded" {
            has_unloaded = true;
            break;
        }
    }
    if !has_unloaded {
        sync_ffs_ready_state(scope, global, ffs_st);
        return;
    }
    let doc_nid = doc_nid_of_ffs(scope, ffs_st);
    let base_hint = doc_base_url_of_ffs(scope, global, ffs_st);
    let used = crate::layout_host::with_layout_host_ref(scope, |h| {
        h.font_used_families(doc_nid, &base_hint)
    })
    .unwrap_or_default();
    if !used.is_empty() {
        let used_set: std::collections::HashSet<String> = used.into_iter().collect();
        let fk = istr(scope, b"family");
        let noop_opt = make_native_fn(scope, cb_ffs_noop, "", 0, None);
        for i in 0..css_arr.length() {
            let Some(face_v) = css_arr.get_index(scope, i) else {
                continue;
            };
            let Some(face_obj) = as_obj(face_v) else {
                continue;
            };
            let Some(fst) = priv_get_val_obj(scope, face_v, PRIV_FF_ST) else {
                continue;
            };
            let status = fst
                .get(scope, sk.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if status != "unloaded" {
                continue;
            }
            let fam = fst
                .get(scope, fk.into())
                .map(|v| strip_outer_quotes(&v.to_rust_string_lossy(scope)).to_ascii_lowercase())
                .unwrap_or_default();
            if !used_set.contains(&fam) {
                continue;
            }
            v8::tc_scope!(let tc, scope);
            if let Some(p_v) = call_method(tc, face_obj, "load", &[]) {
                if let (Ok(pr), Some(noop)) = (Local::<v8::Promise>::try_from(p_v), noop_opt) {
                    let _ = pr.then2(tc, noop, noop);
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
    sync_ffs_ready_state(scope, global, ffs_st);
}

/// Ensure a document's `FontFaceSet` exists and trigger CSS `@font-face`
/// demand-loading for any used font families (e.g. after `<style>` or
/// `<link rel="stylesheet">` connects).
pub(crate) fn trigger_demand_font_loads_for_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) {
    let ffs_v = priv_get(scope, doc, PRIV_DOC_FFS).or_else(|| {
        let fk = istr(scope, b"fonts");
        v8::tc_scope!(let tc, scope);
        let v = doc.get(tc, fk.into());
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            v
        }
    });
    if let Some(ffs_obj) = ffs_v.and_then(as_obj) {
        if let Some(st) = ffs_state(scope, ffs_obj) {
            demand_load_used_css_fonts(scope, global, st);
        }
    }
}

webidl_cb!(pub(crate) fn cb_ffs_ready_get(scope, args, mut rv) {
    let Some(st) = ffs_state(scope, args.this()) else {
        rv_opt(&mut rv, rejected_illegal(scope));
        return;
    };
    let global = scope.get_current_context().global(scope);
    demand_load_used_css_fonts(scope, global, st);
    let rk = istr(scope, b"ready");
    rv_opt(&mut rv, st.get(scope, rk.into()));
});

webidl_cb!(pub(crate) fn cb_ffs_status_get(scope, args, mut rv) {
    let Some(st) = ffs_state(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    demand_load_used_css_fonts(scope, global, st);
    if ffs_has_any_loading(scope, st) {
        rv.set(istr(scope, b"loading").into());
    } else {
        rv.set(istr(scope, b"loaded").into());
    }
});

webidl_cb!(pub(crate) fn cb_ffs_size_get(scope, args, mut rv) {
    let Some(st) = ffs_state(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st);
    rv.set(v8::Integer::new_from_unsigned(scope, arr.length()).into());
});

webidl_cb!(pub(crate) fn cb_ffs_check(scope, args, mut rv) -> Option<()> {
    let Some(st) = ffs_state(scope, args.this()) else {
        illegal_invocation(scope);
        return None;
    };
    const PRE: &str = "Failed to execute 'check' on 'FontFaceSet'";
    if !require_args(scope, args.length(), 1, PRE) {
        return None;
    }
    let font_s = dom_string(scope, args.get(0), PRE)?;
    let text_s = if args.length() >= 2 && !args.get(1).is_undefined() {
        let s = dom_string(scope, args.get(1), PRE)?;
        s
    } else {
        " ".to_string()
    };
    let Some(query) = parse_font_query(&font_s) else {
        throw_dom_exception(
            scope,
            &format!("{PRE}: Could not resolve '{font_s}' as a font."),
            "SyntaxError",
        );
        return None;
    };
    let global = scope.get_current_context().global(scope);
    let sk = istr(scope, b"status");
    for f in matching_faces(scope, global, st, &query, &text_s) {
        if let Some(fst) = priv_get_val_obj(scope, f, PRIV_FF_ST) {
            if fst
                .get(scope, sk.into())
                .is_none_or(|v| v.to_rust_string_lossy(scope) != "loaded")
            {
                rv.set_bool(false);
                return None;
            }
        }
    }
    rv.set_bool(true);
});

fn dispatch_ffs_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
    fontfaces: Local<'_, v8::Array>,
) {
    v8::tc_scope!(let tc, scope);
    let tv = v8::String::new(tc, ev_type).unwrap();
    let ev_ctor_k = istr(tc, b"Event");
    let Some(ev) = global
        .get(tc, ev_ctor_k.into())
        .and_then(as_fn)
        .and_then(|c| c.new_instance(tc, &[tv.into()]))
    else {
        if tc.has_caught() {
            tc.reset();
        }
        return;
    };
    if let Some((_, ffs_ev_proto)) = get_proto(tc, global, "FontFaceSetLoadEvent") {
        let _ = ev.set_prototype(tc, ffs_ev_proto.into());
    }
    let ffk = istr(tc, b"fontfaces");
    let _ = ev.define_own_property(
        tc,
        ffk.into(),
        fontfaces.into(),
        PropertyAttribute::READ_ONLY,
    );
    let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

webidl_cb!(pub(crate) fn cb_ffs_load_return_hit(scope, args, mut rv) {
    let Some(ctx) = as_arr(args.data()) else {
        rv.set(args.data());
        return;
    };
    let mode = idx_i32(scope, ctx, 0).unwrap_or(0);
    let ffs_opt = idx_obj(scope, ctx, 1);
    let hit_opt = idx_arr(scope, ctx, 2);
    let global = scope.get_current_context().global(scope);
    if mode == 0 {
        if let (Some(ffs), Some(hit_arr)) = (ffs_opt, hit_opt) {
            if hit_arr.length() > 0 {
                dispatch_ffs_event(scope, global, ffs, "loadingdone", hit_arr);
            }
            rv.set(hit_arr.into());
        }
    } else {
        if let (Some(ffs), Some(hit_arr)) = (ffs_opt, hit_opt) {
            if hit_arr.length() > 0 {
                dispatch_ffs_event(scope, global, ffs, "loadingerror", hit_arr);
            }
        }
        scope.throw_exception(args.get(0));
    }
});

webidl_cb!(pub(crate) fn cb_ffs_load(scope, args, mut rv) {
    let this = args.this();
    let Some(st) = ffs_state(scope, this) else {
        rv_opt(&mut rv, rejected_illegal(scope));
        return;
    };
    const PRE: &str = "Failed to execute 'load' on 'FontFaceSet'";
    let (font_s, text_s) = {
        v8::tc_scope!(let tc, scope);
        if !require_args(tc, args.length(), 1, PRE) {
            if let Some(e) = tc.exception() {
                rv_opt(&mut rv, rejected_promise(tc, e));
            }
            return;
        }
        let Some(s) = dom_string(tc, args.get(0), PRE) else {
            if let Some(e) = tc.exception() {
                rv_opt(&mut rv, rejected_promise(tc, e));
            }
            return;
        };
        let t = if args.length() >= 2 && !args.get(1).is_undefined() {
            let Some(ts) = dom_string(tc, args.get(1), PRE) else {
                if let Some(e) = tc.exception() {
                    rv_opt(&mut rv, rejected_promise(tc, e));
                }
                return;
            };
            ts
        } else {
            " ".to_string()
        };
        (s, t)
    };
    let Some(query) = parse_font_query(&font_s) else {
        let exc = new_dom_exception(
            scope,
            &format!("{PRE}: Could not resolve '{font_s}' as a font."),
            "SyntaxError",
        );
        rv_opt(&mut rv, rejected_promise(scope, exc));
        return;
    };
    let global = scope.get_current_context().global(scope);
    let hit = matching_faces(scope, global, st, &query, &text_s);
    let hit_len = hit.len();
    let hit_arr = v8::Array::new(scope, hit_len as i32);
    let prom_arr = v8::Array::new(scope, hit_len as i32);
    for (i, f) in hit.into_iter().enumerate() {
        hit_arr.set_index(scope, i as u32, f);
        if let Some(fo) = as_obj(f) {
            if let Some(p) = call_method(scope, fo, "load", &[]) {
                prom_arr.set_index(scope, i as u32, p);
            }
        }
    }
    if hit_len > 0 {
        dispatch_ffs_event(scope, global, this, "loading", hit_arr);
    }
    let pk = istr(scope, b"Promise");
    let Some(p_ctor) = global.get(scope, pk.into()).and_then(as_obj) else {
        return;
    };
    let Some(all_v) = call_method(scope, p_ctor, "all", &[prom_arr.into()]) else {
        return;
    };
    let Ok(all_p) = Local::<v8::Promise>::try_from(all_v) else {
        return;
    };
    let ok_ctx = v8::Array::new(scope, 3);
    ok_ctx.set_index(scope, 0, v8::Integer::new(scope, 0).into());
    ok_ctx.set_index(scope, 1, this.into());
    ok_ctx.set_index(scope, 2, hit_arr.into());
    let err_ctx = v8::Array::new(scope, 3);
    err_ctx.set_index(scope, 0, v8::Integer::new(scope, 1).into());
    err_ctx.set_index(scope, 1, this.into());
    err_ctx.set_index(scope, 2, hit_arr.into());
    if let (Some(then_fn), Some(catch_fn)) = (
        v8::Function::builder_raw(cb_ffs_load_return_hit)
            .data(ok_ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
        v8::Function::builder_raw(cb_ffs_load_return_hit)
            .data(err_ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) {
        rv_opt(&mut rv, all_p.then2(scope, then_fn, catch_fn));
    }
});

webidl_cb!(pub(crate) fn cb_ffs_add(scope, args, mut rv) {
    let this = args.this();
    let Some(st) = ffs_state(scope, this) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'add' on 'FontFaceSet'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let f = args.get(0);
    if !is_font_face(scope, f) {
        fail(scope, "parameter 1 is not of type 'FontFace'.", Some(PRE));
        return;
    }
    if let Some(fst) = priv_get_val_obj(scope, f, PRIV_FF_ST) {
        let ckk = istr(scope, b"cssKey");
        if fst
            .get(scope, ckk.into())
            .is_some_and(|v| !v.is_null() && !v.is_undefined())
        {
            throw_dom_exception(
                scope,
                &format!("{PRE}: Cannot add a CSS-connected FontFace to a FontFaceSet."),
                "InvalidModificationError",
            );
            return;
        }
        let ok = istr(scope, b"owners");
        if let Some(owners) = fst.get(scope, ok.into()).and_then(as_set) {
            let _ = owners.add(scope, st.into());
        }
    }
    if let Some(faces) = ffs_faces_set(scope, st) {
        let _ = faces.add(scope, f);
    }
    call_sync_ffs(scope, st);
    rv.set(this.into());
});

webidl_cb!(pub(crate) fn cb_ffs_clear(scope, args) {
    let Some(st) = ffs_state(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    if let Some(faces) = ffs_faces_set(scope, st) {
        let arr = faces.as_array(scope);
        let ok = istr(scope, b"owners");
        for i in 0..arr.length() {
            if let Some(f) = arr.get_index(scope, i) {
                if let Some(fst) = priv_get_val_obj(scope, f, PRIV_FF_ST) {
                    if let Some(owners) = fst.get(scope, ok.into()).and_then(as_set) {
                        let _ = owners.delete(scope, st.into());
                    }
                }
            }
        }
        faces.clear();
    }
    call_sync_ffs(scope, st);
});

webidl_cb!(pub(crate) fn cb_ffs_delete(scope, args, mut rv) {
    let Some(st) = ffs_state(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'delete' on 'FontFaceSet'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let f = args.get(0);
    if !is_font_face(scope, f) {
        fail(scope, "parameter 1 is not of type 'FontFace'.", Some(PRE));
        return;
    }
    let deleted = ffs_faces_set(scope, st)
        .and_then(|faces| faces.delete(scope, f))
        .unwrap_or(false);
    if deleted {
        if let Some(fst) = priv_get_val_obj(scope, f, PRIV_FF_ST) {
            let ok = istr(scope, b"owners");
            if let Some(owners) = fst.get(scope, ok.into()).and_then(as_set) {
                let _ = owners.delete(scope, st.into());
            }
        }
        call_sync_ffs(scope, st);
    }
    rv.set_bool(deleted);
});

webidl_cb!(pub(crate) fn cb_ffs_entries(scope, args, mut rv) {
    let Some(st) = ffs_state(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st);
    let pairs = v8::Array::new(scope, arr.length() as i32);
    for i in 0..arr.length() {
        if let Some(f) = arr.get_index(scope, i) {
            let p = v8::Array::new(scope, 2);
            p.set_index(scope, 0, f);
            p.set_index(scope, 1, f);
            pairs.set_index(scope, i, p.into());
        }
    }
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(it_fn) = pairs.get(scope, sym.into()).and_then(as_fn) {
        rv_opt(&mut rv, it_fn.call(scope, pairs.into(), &[]));
    }
});

webidl_cb!(pub(crate) fn cb_ffs_foreach(scope, args) {
    let this = args.this();
    let Some(st) = ffs_state(scope, this) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'forEach' on 'FontFaceSet'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(cb) = as_fn(args.get(0)) else {
        fail(
            scope,
            "The callback provided as parameter 1 is not a function.",
            Some(PRE),
        );
        return;
    };
    let this_arg = args.get(1);
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st);
    for i in 0..arr.length() {
        if let Some(f) = arr.get_index(scope, i) {
            if cb.call(scope, this_arg, &[f, f, this.into()]).is_none() {
                return;
            }
        }
    }
});

webidl_cb!(pub(crate) fn cb_ffs_has(scope, args, mut rv) {
    let Some(st) = ffs_state(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'has' on 'FontFaceSet'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let f = args.get(0);
    if !is_font_face(scope, f) {
        fail(scope, "parameter 1 is not of type 'FontFace'.", Some(PRE));
        return;
    }
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st);
    let mut has = false;
    for i in 0..arr.length() {
        if arr.get_index(scope, i).is_some_and(|v| v.strict_equals(f)) {
            has = true;
            break;
        }
    }
    rv.set_bool(has);
});

webidl_cb!(pub(crate) fn cb_ffs_keys(scope, args, mut rv) {
    let Some(st) = ffs_state(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st);
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(it_fn) = arr.get(scope, sym.into()).and_then(as_fn) {
        rv_opt(&mut rv, it_fn.call(scope, arr.into(), &[]));
    }
});

webidl_cb!(pub(crate) fn cb_ffs_values(scope, args, mut rv) {
    let Some(st) = ffs_state(scope, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st);
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(it_fn) = arr.get(scope, sym.into()).and_then(as_fn) {
        rv_opt(&mut rv, it_fn.call(scope, arr.into(), &[]));
    }
});

webidl_cb!(pub(crate) fn cb_doc_fonts_get(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let is_doc =
        crate::webidl::core::value_families::is_instance_of_global(scope, global, this.into(), "Document")
            && get_proto(scope, global, "Document")
                .is_none_or(|(_, dp)| !this.strict_equals(dp.into()));
    if !is_doc {
        illegal_invocation(scope);
        return None;
    }
    if let Some(existing) = priv_get(scope, this, PRIV_DOC_FFS) {
        rv.set(existing);
        return None;
    }
    let (_, fp) = get_proto(scope, global, "FontFaceSet")?;
    let o = object_create(scope, fp)?;
    let resolver = v8::PromiseResolver::new(scope)?;
    let _ = resolver.resolve(scope, o.into());
    let ready_p = resolver.get_promise(scope);

    let handlers = v8::Array::new(scope, 3);
    for i in 0..3 {
        handlers.set_index(scope, i, v8::null(scope).into());
    }
    let st = v8::Object::new(scope);
    let pairs: [(&str, Local<v8::Value>); 9] = [
        ("doc", this.into()),
        ("ffs", o.into()),
        ("cssMap", v8::Map::new(scope).into()),
        ("cssList", v8::Array::new(scope, 0).into()),
        ("faces", v8::Set::new(scope).into()),
        ("h", handlers.into()),
        ("ready", ready_p.into()),
        ("readyPending", v8::Boolean::new(scope, false).into()),
        ("readyResolve", v8::undefined(scope).into()),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, ks.into(), v);
    }
    priv_set(scope, o, PRIV_FFS_ST, st.into());
    priv_set(scope, this, PRIV_DOC_FFS, o.into());
    rv.set(o.into());
});

pub(crate) fn install_fontfaceset(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
) {
    // --- FontFaceSet ---
    let _cb_d_0: v8::Local<v8::Value> =
        crate::webidl::core::v8_util::istr(scope, b"FontFaceSet").into();
    if let Some((ctor_obj, fp)) = build_sub_iface(
        scope,
        global,
        "FontFaceSet",
        0,
        "EventTarget",
        crate::webidl::core::v8_util::cb_illegal_ctor_named,
        Some(_cb_d_0),
    ) {
        crate::webidl::core::v8_util::install_priv_event_handlers(
            scope,
            h,
            fp,
            "diting#ffs_st",
            &["loading", "loadingdone", "loadingerror"],
        );
        if let Some(rg) = make_native_fn(scope, cb_ffs_ready_get, "get ready", 0, None) {
            let rk: Local<Name> = istr(scope, b"ready").into();
            define_accessor(scope, h, fp, rk, Some(rg), None, true, true);
        }
        if let Some(sg) = make_native_fn(scope, cb_ffs_status_get, "get status", 0, None) {
            let sk: Local<Name> = istr(scope, b"status").into();
            define_accessor(scope, h, fp, sk, Some(sg), None, true, true);
        }
        if let Some(zg) = make_native_fn(scope, cb_ffs_size_get, "get size", 0, None) {
            let zk: Local<Name> = istr(scope, b"size").into();
            define_accessor(scope, h, fp, zk, Some(zg), None, true, true);
        }
        define_method_on(scope, fp, "check", 1, cb_ffs_check, None);
        define_method_on(scope, fp, "load", 1, cb_ffs_load, None);
        define_method_on(scope, fp, "add", 1, cb_ffs_add, None);
        define_method_on(scope, fp, "clear", 0, cb_ffs_clear, None);
        define_method_on(scope, fp, "delete", 1, cb_ffs_delete, None);
        define_method_on(scope, fp, "entries", 0, cb_ffs_entries, None);
        define_method_on(scope, fp, "forEach", 1, cb_ffs_foreach, None);
        define_method_on(scope, fp, "has", 1, cb_ffs_has, None);
        define_method_on(scope, fp, "keys", 0, cb_ffs_keys, None);
        if let Some(vf) = make_native_fn(scope, cb_ffs_values, "values", 0, None) {
            let vk = istr(scope, b"values");
            let _ = fp.define_own_property(scope, vk.into(), vf.into(), PropertyAttribute::NONE);
            let sym: Local<Name> = v8::Symbol::get_iterator(scope).into();
            let _ = fp.define_own_property(scope, sym, vf.into(), PropertyAttribute::DONT_ENUM);
        }
        seal_iface(scope, ctor_obj, fp);

        // Document.prototype.fonts
        if let Some((_, doc_proto)) = get_proto(scope, global, "Document") {
            if let Some(gf) = make_native_fn(scope, cb_doc_fonts_get, "get fonts", 0, None) {
                let fk: Local<Name> = istr(scope, b"fonts").into();
                define_accessor(scope, h, doc_proto, fk, Some(gf), None, true, true);
            }
        }
    }
}
