//! Native WebIDL `FontFaceSet` & `Document.prototype.fonts` (Phase C3b).

use super::blob_form_d1e::call_global;
use super::convert::{
    dom_string, fail, illegal_invocation, new_dom_exception, throw_dom_exception,
};
use super::finalize::{get_proto, ObjHelpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set,
};
use super::fontface_api::match_css::{
    match_faces_css_fonts_4, parse_font_query, parse_stretch_range, parse_style_range,
    parse_unicode_ranges, parse_weight_range, strip_outer_quotes, validate_ff_desc, FaceCandidate,
    FaceStyle, FontQuery,
};
use super::fontface_api::{
    alloc_face_id, call_sync_ffs, create_promise_resolvers, rejected_illegal, rejected_promise,
    FF_DEFAULTS,
};
use super::value_families::{
    build_sub_iface, call_method, define_method_on, object_create, require_args, seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

// ---------------------------------------------------------------------------
// FontFaceSet helpers
// ---------------------------------------------------------------------------

pub(super) unsafe extern "C" fn cb_ffs_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    fail(
        scope,
        "Illegal constructor",
        Some("Failed to construct 'FontFaceSet'"),
    );
}

fn read_dual<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot_val: Local<'_, v8::Value>,
) -> Option<(
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
    Local<'s, v8::Array>,
)> {
    let data =
        read_patch_slot(scope, slot_val).and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let wm = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let face_wm = data
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let cfg = data
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    Some((wm, face_wm, cfg))
}

fn cfg_helpers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cfg: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    cfg.get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn cfg_ff_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cfg: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    cfg.get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn ffs_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn ffs_faces_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Set>> {
    let fk = v8::String::new(scope, "faces").unwrap();
    Local::<v8::Set>::try_from(st.get(scope, fk.into())?).ok()
}

fn doc_nid_of_ffs(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) -> u32 {
    let dk = v8::String::new(scope, "doc").unwrap();
    let Some(doc) = st
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return 0;
    };
    let rk = v8::String::new(scope, "_root").unwrap();
    let Some(root) = doc
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return 0;
    };
    let nk = v8::String::new(scope, "_nid").unwrap();
    root.get(scope, nk.into())
        .and_then(|v| v.int32_value(scope))
        .filter(|&n| n > 0)
        .map(|n| n as u32)
        .unwrap_or(0)
}

fn is_font_face(
    scope: &mut v8::PinScope<'_, '_>,
    face_wm: Local<v8::Object>,
    v: Local<v8::Value>,
) -> bool {
    v.is_object()
        && !v.is_null()
        && !v.is_function()
        && wm_get(scope, face_wm, v).is_some_and(|x| !x.is_undefined())
}

/// Project live CSS `@font-face` rules for the owning document into `ffs_st.cssList`,
/// preserving JS `FontFace` identity across reads via `ffs_st.cssMap`.
fn refresh_css_faces(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ffs_st: Local<'_, v8::Object>,
    face_wm: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Array>,
) {
    let Some(helpers) = cfg_helpers(scope, cfg) else {
        return;
    };
    let Some(ffp) = cfg_ff_proto(scope, cfg) else {
        return;
    };
    let doc_nid = doc_nid_of_ffs(scope, ffs_st);

    let rules_json = {
        v8::tc_scope!(let tc, scope);
        let cmd = v8::String::new(tc, "font_css_rules").unwrap();
        let a1 = v8::String::new(tc, &doc_nid.to_string()).unwrap();
        let a2 = v8::String::new(tc, "").unwrap();
        let raw = call_global(tc, global, "_domRaw", &[cmd.into(), a1.into(), a2.into()])
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
            .and_then(|s| v8::json::parse(tc, s))
            .and_then(|v| Local::<v8::Array>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            raw
        }
    };
    let Some(rules) = rules_json else {
        return;
    };

    let cmk = v8::String::new(scope, "cssMap").unwrap();
    let Some(css_map) = ffs_st
        .get(scope, cmk.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };

    let new_list = v8::Array::new(scope, rules.length() as i32);
    let active_keys = v8::Set::new(scope);
    let kk = v8::String::new(scope, "key").unwrap();
    let fam_k = v8::String::new(scope, "family").unwrap();
    let src_k = v8::String::new(scope, "sources").unwrap();
    let base_k = v8::String::new(scope, "baseUrl").unwrap();

    for i in 0..rules.length() {
        let Some(rule) = rules
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(key_v) = rule.get(scope, kk.into()) else {
            continue;
        };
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
        let fam = rule
            .get(scope, fam_k.into())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let desc_obj = v8::Object::new(scope);
        for &(k, def_v) in FF_DEFAULTS {
            let ks = v8::String::new(scope, k).unwrap();
            let raw_val = rule
                .get(scope, ks.into())
                .filter(|v| !v.is_undefined() && !v.is_null())
                .map(|v| v.to_rust_string_lossy(scope));
            let final_val = raw_val
                .as_deref()
                .and_then(|s| validate_ff_desc(k, s))
                .unwrap_or_else(|| def_v.to_string());
            let _ = desc_obj.set(
                scope,
                ks.into(),
                v8::String::new(scope, &final_val).unwrap().into(),
            );
        }
        let sources_v = rule
            .get(scope, src_k.into())
            .unwrap_or_else(|| v8::Array::new(scope, 0).into());
        let base_v = rule
            .get(scope, base_k.into())
            .unwrap_or_else(|| v8::String::new(scope, "about:blank").unwrap().into());
        let face_id = alloc_face_id(scope, helpers);
        let owners = v8::Set::new(scope);
        let _ = owners.add(scope, ffs_st.into());

        let fst = v8::Object::new(scope);
        let pairs: [(&str, Local<v8::Value>); 11] = [
            ("id", v8::Number::new(scope, face_id as f64).into()),
            ("family", v8::String::new(scope, &fam).unwrap().into()),
            ("desc", desc_obj.into()),
            ("status", v8::String::new(scope, "unloaded").unwrap().into()),
            ("loaded", loaded_v),
            ("resolve", resolve_v),
            ("reject", reject_v),
            ("sources", sources_v),
            ("baseUrl", base_v),
            ("cssKey", key_v),
            ("owners", owners.into()),
        ];
        for (k, v) in pairs {
            let ks = v8::String::new(scope, k).unwrap();
            let _ = fst.set(scope, ks.into(), v);
        }
        wm_set(scope, face_wm, face_obj.into(), fst.into());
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

    let clk = v8::String::new(scope, "cssList").unwrap();
    let _ = ffs_st.set(scope, clk.into(), new_list.into());
}

fn all_faces_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ffs_st: Local<'_, v8::Object>,
    face_wm: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Array>,
) -> Local<'s, v8::Array> {
    refresh_css_faces(scope, global, ffs_st, face_wm, cfg);
    let clk = v8::String::new(scope, "cssList").unwrap();
    let css_arr = ffs_st
        .get(scope, clk.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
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
    face_wm: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Array>,
    query: &FontQuery,
    text: &str,
) -> Vec<Local<'s, v8::Value>> {
    let arr = all_faces_array(scope, global, ffs_st, face_wm, cfg);
    let fk = v8::String::new(scope, "family").unwrap();
    let dk = v8::String::new(scope, "desc").unwrap();
    let wk = v8::String::new(scope, "weight").unwrap();
    let stk = v8::String::new(scope, "stretch").unwrap();
    let syk = v8::String::new(scope, "style").unwrap();
    let urk = v8::String::new(scope, "unicodeRange").unwrap();

    let mut js_faces: Vec<Local<'s, v8::Value>> = Vec::with_capacity(arr.length() as usize);
    let mut candidates: Vec<FaceCandidate> = Vec::with_capacity(arr.length() as usize);

    for i in 0..arr.length() {
        let Some(f) = arr.get_index(scope, i) else {
            continue;
        };
        let Some(fst) =
            wm_get(scope, face_wm, f).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let fam_raw = fst
            .get(scope, fk.into())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let desc = fst
            .get(scope, dk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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

pub(super) unsafe extern "C" fn cb_ffs_handler_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let kh = v8::String::new(scope, "h").unwrap();
    if let Some(val) = st
        .get(scope, kh.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, idx))
    {
        rv.set(val);
    }
}

pub(super) unsafe extern "C" fn cb_ffs_handler_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let kh = v8::String::new(scope, "h").unwrap();
    if let Some(arr) = st
        .get(scope, kh.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let v = args.get(0);
        let next: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        arr.set_index(scope, idx, next);
    }
}

pub(super) unsafe extern "C" fn cb_ffs_ready_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, _, _)) = read_dual(scope, args.data()) else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    let rk = v8::String::new(scope, "ready").unwrap();
    if let Some(r) = st.get(scope, rk.into()) {
        rv.set(r);
    }
}

pub(super) unsafe extern "C" fn cb_ffs_status_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st, face_wm, cfg);
    let sk = v8::String::new(scope, "status").unwrap();
    for i in 0..arr.length() {
        if let Some(f) = arr.get_index(scope, i) {
            if let Some(fst) =
                wm_get(scope, face_wm, f).and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if fst
                    .get(scope, sk.into())
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == "loading")
                {
                    rv.set(v8::String::new(scope, "loading").unwrap().into());
                    return;
                }
            }
        }
    }
    rv.set(v8::String::new(scope, "loaded").unwrap().into());
}

pub(super) unsafe extern "C" fn cb_ffs_size_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st, face_wm, cfg);
    rv.set(v8::Integer::new_from_unsigned(scope, arr.length()).into());
}

pub(super) unsafe extern "C" fn cb_ffs_check(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'check' on 'FontFaceSet'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(font_s) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let text_s = if args.length() >= 2 && !args.get(1).is_undefined() {
        let Some(s) = dom_string(scope, args.get(1), PRE) else {
            return;
        };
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
        return;
    };
    let global = scope.get_current_context().global(scope);
    let sk = v8::String::new(scope, "status").unwrap();
    for f in matching_faces(scope, global, st, face_wm, cfg, &query, &text_s) {
        if let Some(fst) =
            wm_get(scope, face_wm, f).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if fst
                .get(scope, sk.into())
                .is_none_or(|v| v.to_rust_string_lossy(scope) != "loaded")
            {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
        }
    }
    rv.set(v8::Boolean::new(scope, true).into());
}

fn dispatch_ffs_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
    fontfaces: Local<'_, v8::Array>,
) {
    v8::tc_scope!(let tc, scope);
    let tv = v8::String::new(tc, ev_type).unwrap();
    let ev_ctor_k = v8::String::new(tc, "Event").unwrap();
    let Some(ev) = global
        .get(tc, ev_ctor_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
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
    let ffk = v8::String::new(tc, "fontfaces").unwrap();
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

pub(super) unsafe extern "C" fn cb_ffs_load_return_hit(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        rv.set(args.data());
        return;
    };
    let mode = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let ffs_opt = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let hit_opt = ctx
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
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
}

pub(super) unsafe extern "C" fn cb_ffs_load(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    let this = args.this();
    let Some(st) = ffs_state(scope, wm, this) else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    const PRE: &str = "Failed to execute 'load' on 'FontFaceSet'";
    let (font_s, text_s) = {
        v8::tc_scope!(let tc, scope);
        if !require_args(tc, args.length(), 1, PRE) {
            if let Some(e) = tc.exception() {
                if let Some(p) = rejected_promise(tc, e) {
                    rv.set(p);
                }
            }
            return;
        }
        let Some(s) = dom_string(tc, args.get(0), PRE) else {
            if let Some(e) = tc.exception() {
                if let Some(p) = rejected_promise(tc, e) {
                    rv.set(p);
                }
            }
            return;
        };
        let t = if args.length() >= 2 && !args.get(1).is_undefined() {
            let Some(ts) = dom_string(tc, args.get(1), PRE) else {
                if let Some(e) = tc.exception() {
                    if let Some(p) = rejected_promise(tc, e) {
                        rv.set(p);
                    }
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
        if let Some(p) = rejected_promise(scope, exc) {
            rv.set(p);
        }
        return;
    };
    let global = scope.get_current_context().global(scope);
    let hit = matching_faces(scope, global, st, face_wm, cfg, &query, &text_s);
    let hit_len = hit.len();
    let hit_arr = v8::Array::new(scope, hit_len as i32);
    let prom_arr = v8::Array::new(scope, hit_len as i32);
    for (i, f) in hit.into_iter().enumerate() {
        hit_arr.set_index(scope, i as u32, f);
        if let Ok(fo) = Local::<v8::Object>::try_from(f) {
            if let Some(p) = call_method(scope, fo, "load", &[]) {
                prom_arr.set_index(scope, i as u32, p);
            }
        }
    }
    if hit_len > 0 {
        dispatch_ffs_event(scope, global, this, "loading", hit_arr);
    }
    let pk = v8::String::new(scope, "Promise").unwrap();
    let Some(p_ctor) = global
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
        if let Some(res_p) = all_p.then2(scope, then_fn, catch_fn) {
            rv.set(res_p.into());
        }
    }
}

pub(super) unsafe extern "C" fn cb_ffs_add(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(st) = ffs_state(scope, wm, this) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'add' on 'FontFaceSet'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let f = args.get(0);
    if !is_font_face(scope, face_wm, f) {
        fail(scope, "parameter 1 is not of type 'FontFace'.", Some(PRE));
        return;
    }
    if let Some(fst) = wm_get(scope, face_wm, f).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let ckk = v8::String::new(scope, "cssKey").unwrap();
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
        let ok = v8::String::new(scope, "owners").unwrap();
        if let Some(owners) = fst
            .get(scope, ok.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
            let _ = owners.add(scope, st.into());
        }
    }
    if let Some(faces) = ffs_faces_set(scope, st) {
        let _ = faces.add(scope, f);
    }
    if let Some(helpers) = cfg_helpers(scope, cfg) {
        call_sync_ffs(scope, helpers, st);
    }
    rv.set(this.into());
}

pub(super) unsafe extern "C" fn cb_ffs_clear(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    if let Some(faces) = ffs_faces_set(scope, st) {
        let arr = faces.as_array(scope);
        let ok = v8::String::new(scope, "owners").unwrap();
        for i in 0..arr.length() {
            if let Some(f) = arr.get_index(scope, i) {
                if let Some(fst) =
                    wm_get(scope, face_wm, f).and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(owners) = fst
                        .get(scope, ok.into())
                        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                    {
                        let _ = owners.delete(scope, st.into());
                    }
                }
            }
        }
        faces.clear();
    }
    if let Some(helpers) = cfg_helpers(scope, cfg) {
        call_sync_ffs(scope, helpers, st);
    }
}

pub(super) unsafe extern "C" fn cb_ffs_delete(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'delete' on 'FontFaceSet'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let f = args.get(0);
    if !is_font_face(scope, face_wm, f) {
        fail(scope, "parameter 1 is not of type 'FontFace'.", Some(PRE));
        return;
    }
    let deleted = ffs_faces_set(scope, st)
        .and_then(|faces| faces.delete(scope, f))
        .unwrap_or(false);
    if deleted {
        if let Some(fst) =
            wm_get(scope, face_wm, f).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let ok = v8::String::new(scope, "owners").unwrap();
            if let Some(owners) = fst
                .get(scope, ok.into())
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            {
                let _ = owners.delete(scope, st.into());
            }
        }
        if let Some(helpers) = cfg_helpers(scope, cfg) {
            call_sync_ffs(scope, helpers, st);
        }
    }
    rv.set(v8::Boolean::new(scope, deleted).into());
}

pub(super) unsafe extern "C" fn cb_ffs_entries(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st, face_wm, cfg);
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
    if let Some(it_fn) = pairs
        .get(scope, sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(it) = it_fn.call(scope, pairs.into(), &[]) {
            rv.set(it);
        }
    }
}

pub(super) unsafe extern "C" fn cb_ffs_foreach(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(st) = ffs_state(scope, wm, this) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'forEach' on 'FontFaceSet'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) else {
        fail(
            scope,
            "The callback provided as parameter 1 is not a function.",
            Some(PRE),
        );
        return;
    };
    let this_arg = args.get(1);
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st, face_wm, cfg);
    for i in 0..arr.length() {
        if let Some(f) = arr.get_index(scope, i) {
            if cb.call(scope, this_arg, &[f, f, this.into()]).is_none() {
                return;
            }
        }
    }
}

pub(super) unsafe extern "C" fn cb_ffs_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    const PRE: &str = "Failed to execute 'has' on 'FontFaceSet'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let f = args.get(0);
    if !is_font_face(scope, face_wm, f) {
        fail(scope, "parameter 1 is not of type 'FontFace'.", Some(PRE));
        return;
    }
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st, face_wm, cfg);
    let mut has = false;
    for i in 0..arr.length() {
        if arr.get_index(scope, i).is_some_and(|v| v.strict_equals(f)) {
            has = true;
            break;
        }
    }
    rv.set(v8::Boolean::new(scope, has).into());
}

pub(super) unsafe extern "C" fn cb_ffs_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st, face_wm, cfg);
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(it_fn) = arr
        .get(scope, sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(it) = it_fn.call(scope, arr.into(), &[]) {
            rv.set(it);
        }
    }
}

pub(super) unsafe extern "C" fn cb_ffs_values(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some((wm, face_wm, cfg)) = read_dual(scope, args.data()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let global = scope.get_current_context().global(scope);
    let arr = all_faces_array(scope, global, st, face_wm, cfg);
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(it_fn) = arr
        .get(scope, sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(it) = it_fn.call(scope, arr.into(), &[]) {
            rv.set(it);
        }
    }
}

pub(super) unsafe extern "C" fn cb_doc_fonts_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(fp), Some(state_wm), Some(insts_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let is_doc =
        super::value_families::is_instance_of_global(scope, global, this.into(), "Document")
            && get_proto(scope, global, "Document")
                .is_none_or(|(_, dp)| !this.strict_equals(dp.into()));
    if !is_doc {
        illegal_invocation(scope);
        return;
    }
    if let Some(existing) = wm_get(scope, insts_wm, this.into()) {
        if !existing.is_undefined() {
            rv.set(existing);
            return;
        }
    }
    let Some(o) = object_create(scope, fp) else {
        return;
    };
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let _ = resolver.resolve(scope, o.into());
    let ready_p = resolver.get_promise(scope);

    let handlers = v8::Array::new(scope, 3);
    for i in 0..3 {
        handlers.set_index(scope, i, v8::null(scope).into());
    }
    let st = v8::Object::new(scope);
    let pairs: [(&str, Local<v8::Value>); 6] = [
        ("doc", this.into()),
        ("cssMap", v8::Map::new(scope).into()),
        ("cssList", v8::Array::new(scope, 0).into()),
        ("faces", v8::Set::new(scope).into()),
        ("h", handlers.into()),
        ("ready", ready_p.into()),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, ks.into(), v);
    }
    wm_set(scope, state_wm, o.into(), st.into());
    wm_set(scope, insts_wm, this.into(), o.into());
    rv.set(o.into());
}

pub(super) fn install_fontfaceset(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    cfg: Local<v8::Array>,
    face_wm: Local<v8::Object>,
    state_wm: Local<v8::Object>,
    insts_wm: Local<v8::Object>,
) {
    // --- FontFaceSet ---
    let dual = v8::Array::new(scope, 3);
    dual.set_index(scope, 0, state_wm.into());
    dual.set_index(scope, 1, face_wm.into());
    dual.set_index(scope, 2, cfg.into());
    let dual_slot = alloc_patch_slot(scope, global, dual.into());

    if let Some((ctor_obj, fp)) = build_sub_iface(
        scope,
        global,
        "FontFaceSet",
        0,
        "EventTarget",
        cb_ffs_illegal_ctor,
        None,
    ) {
        for (i, ev) in ["loading", "loadingdone", "loadingerror"]
            .iter()
            .enumerate()
        {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, state_wm.into());
            pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
            let slot = alloc_patch_slot(scope, global, pair.into());
            let prop = format!("on{ev}");
            let g = make_native_fn(
                scope,
                cb_ffs_handler_get,
                &format!("get {prop}"),
                0,
                Some(slot),
            );
            let s = make_native_fn(
                scope,
                cb_ffs_handler_set,
                &format!("set {prop}"),
                1,
                Some(slot),
            );
            let pk: Local<Name> = v8::String::new(scope, &prop).unwrap().into();
            define_accessor(scope, h, fp, pk, g, s, true, true);
        }
        if let Some(rg) = make_native_fn(scope, cb_ffs_ready_get, "get ready", 0, Some(dual_slot)) {
            let rk: Local<Name> = v8::String::new(scope, "ready").unwrap().into();
            define_accessor(scope, h, fp, rk, Some(rg), None, true, true);
        }
        if let Some(sg) = make_native_fn(scope, cb_ffs_status_get, "get status", 0, Some(dual_slot))
        {
            let sk: Local<Name> = v8::String::new(scope, "status").unwrap().into();
            define_accessor(scope, h, fp, sk, Some(sg), None, true, true);
        }
        if let Some(zg) = make_native_fn(scope, cb_ffs_size_get, "get size", 0, Some(dual_slot)) {
            let zk: Local<Name> = v8::String::new(scope, "size").unwrap().into();
            define_accessor(scope, h, fp, zk, Some(zg), None, true, true);
        }
        define_method_on(scope, fp, "check", 1, cb_ffs_check, Some(dual_slot));
        define_method_on(scope, fp, "load", 1, cb_ffs_load, Some(dual_slot));
        define_method_on(scope, fp, "add", 1, cb_ffs_add, Some(dual_slot));
        define_method_on(scope, fp, "clear", 0, cb_ffs_clear, Some(dual_slot));
        define_method_on(scope, fp, "delete", 1, cb_ffs_delete, Some(dual_slot));
        define_method_on(scope, fp, "entries", 0, cb_ffs_entries, Some(dual_slot));
        define_method_on(scope, fp, "forEach", 1, cb_ffs_foreach, Some(dual_slot));
        define_method_on(scope, fp, "has", 1, cb_ffs_has, Some(dual_slot));
        define_method_on(scope, fp, "keys", 0, cb_ffs_keys, Some(dual_slot));
        if let Some(vf) = make_native_fn(scope, cb_ffs_values, "values", 0, Some(dual_slot)) {
            let vk = v8::String::new(scope, "values").unwrap();
            let _ = fp.define_own_property(scope, vk.into(), vf.into(), PropertyAttribute::NONE);
            let sym: Local<Name> = v8::Symbol::get_iterator(scope).into();
            let _ = fp.define_own_property(scope, sym, vf.into(), PropertyAttribute::DONT_ENUM);
        }
        seal_iface(scope, ctor_obj, fp);

        // Document.prototype.fonts
        if let Some((_, doc_proto)) = get_proto(scope, global, "Document") {
            let trip = v8::Array::new(scope, 3);
            trip.set_index(scope, 0, fp.into());
            trip.set_index(scope, 1, state_wm.into());
            trip.set_index(scope, 2, insts_wm.into());
            let dslot = alloc_patch_slot(scope, global, trip.into());
            if let Some(gf) = make_native_fn(scope, cb_doc_fonts_get, "get fonts", 0, Some(dslot)) {
                let fk: Local<Name> = v8::String::new(scope, "fonts").unwrap().into();
                define_accessor(scope, h, doc_proto, fk, Some(gf), None, true, true);
            }
        }
    }
}
