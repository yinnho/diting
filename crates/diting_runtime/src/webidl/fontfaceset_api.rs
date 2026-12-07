//! Native WebIDL `FontFaceSet` & `Document.prototype.fonts` (Phase C3b).

use super::convert::{dom_string, fail, illegal_invocation, throw_dom_exception};
use super::finalize::{get_proto, ObjHelpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set,
};
use super::fontface_api::{
    parse_font_families, rejected_illegal, rejected_promise, strip_outer_quotes,
};
use super::value_families::{
    build_sub_iface, call_method, define_method_on, object_create, require_args, seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

// ---------------------------------------------------------------------------
// FontFaceSet + Document.prototype.fonts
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

fn matching_faces<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    faces: Local<'_, v8::Set>,
    face_wm: Local<'_, v8::Object>,
    fams: &[String],
) -> Vec<Local<'s, v8::Value>> {
    let arr = faces.as_array(scope);
    let fk = v8::String::new(scope, "family").unwrap();
    let mut out = Vec::new();
    for i in 0..arr.length() {
        let Some(f) = arr.get_index(scope, i) else {
            continue;
        };
        let Some(fst) =
            wm_get(scope, face_wm, f).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let ff_fam = fst
            .get(scope, fk.into())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let cleaned = strip_outer_quotes(&ff_fam).to_ascii_lowercase();
        if fams.iter().any(|n| n.eq_ignore_ascii_case(&cleaned)) {
            out.push(f);
        }
    }
    out
}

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

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(wm), Some(face_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    if let Some(faces) = ffs_faces_set(scope, st) {
        let arr = faces.as_array(scope);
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
    }
    rv.set(v8::String::new(scope, "loaded").unwrap().into());
}

pub(super) unsafe extern "C" fn cb_ffs_size_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let sz = ffs_faces_set(scope, st).map(|s| s.size()).unwrap_or(0);
    rv.set(v8::Integer::new_from_unsigned(scope, sz as u32).into());
}

pub(super) unsafe extern "C" fn cb_ffs_check(info: *const FunctionCallbackInfo) {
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
    let (Some(wm), Some(face_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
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
    let Some(fams) = parse_font_families(&font_s) else {
        throw_dom_exception(
            scope,
            &format!("{PRE}: Could not resolve '{font_s}' as a font."),
            "SyntaxError",
        );
        return;
    };
    if let Some(faces) = ffs_faces_set(scope, st) {
        let sk = v8::String::new(scope, "status").unwrap();
        for f in matching_faces(scope, faces, face_wm, &fams) {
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

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        if let Some(p) = rejected_illegal(scope) {
            rv.set(p);
        }
        return;
    };
    let (Some(wm), Some(face_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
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
    let font_s = {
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
        s
    };
    let Some(fams) = parse_font_families(&font_s) else {
        let exc = super::convert::new_dom_exception(
            scope,
            &format!("{PRE}: Could not resolve '{font_s}' as a font."),
            "SyntaxError",
        );
        if let Some(p) = rejected_promise(scope, exc) {
            rv.set(p);
        }
        return;
    };
    let hit = match ffs_faces_set(scope, st) {
        Some(faces) => matching_faces(scope, faces, face_wm, &fams),
        None => Vec::new(),
    };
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
    let global = scope.get_current_context().global(scope);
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

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(wm), Some(face_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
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
    if let Some(faces) = ffs_faces_set(scope, st) {
        let _ = faces.add(scope, f);
    }
    rv.set(this.into());
}

pub(super) unsafe extern "C" fn cb_ffs_clear(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    if let Some(faces) = ffs_faces_set(scope, st) {
        faces.clear();
    }
}

pub(super) unsafe extern "C" fn cb_ffs_delete(info: *const FunctionCallbackInfo) {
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
    let (Some(wm), Some(face_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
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
    rv.set(v8::Boolean::new(scope, deleted).into());
}

pub(super) unsafe extern "C" fn cb_ffs_entries(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(faces) = ffs_faces_set(scope, st) else {
        return;
    };
    let arr = faces.as_array(scope);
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

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
    let Some(faces) = ffs_faces_set(scope, st) else {
        return;
    };
    let arr = faces.as_array(scope);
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

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(wm), Some(face_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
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
    let has = ffs_faces_set(scope, st)
        .and_then(|faces| faces.has(scope, f))
        .unwrap_or(false);
    rv.set(v8::Boolean::new(scope, has).into());
}

pub(super) unsafe extern "C" fn cb_ffs_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(faces) = ffs_faces_set(scope, st) else {
        return;
    };
    let arr = faces.as_array(scope);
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

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = ffs_state(scope, wm, args.this()) else {
        illegal_invocation(scope);
        return;
    };
    let Some(faces) = ffs_faces_set(scope, st) else {
        return;
    };
    if let Some(it) = call_method(scope, faces.into(), "values", &[]) {
        rv.set(it);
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
    let fk = v8::String::new(scope, "faces").unwrap();
    let hk = v8::String::new(scope, "h").unwrap();
    let rk = v8::String::new(scope, "ready").unwrap();
    let _ = st.set(scope, fk.into(), v8::Set::new(scope).into());
    let _ = st.set(scope, hk.into(), handlers.into());
    let _ = st.set(scope, rk.into(), ready_p.into());
    wm_set(scope, state_wm, o.into(), st.into());
    wm_set(scope, insts_wm, this.into(), o.into());
    rv.set(o.into());
}

pub(super) fn install_fontfaceset(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    face_wm: Local<v8::Object>,
    state_wm: Local<v8::Object>,
    insts_wm: Local<v8::Object>,
) {
    // --- FontFaceSet ---
    let state_slot = alloc_patch_slot(scope, global, state_wm.into());
    let dual = v8::Array::new(scope, 2);
    dual.set_index(scope, 0, state_wm.into());
    dual.set_index(scope, 1, face_wm.into());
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
        if let Some(rg) = make_native_fn(scope, cb_ffs_ready_get, "get ready", 0, Some(state_slot))
        {
            let rk: Local<Name> = v8::String::new(scope, "ready").unwrap().into();
            define_accessor(scope, h, fp, rk, Some(rg), None, true, true);
        }
        if let Some(sg) = make_native_fn(scope, cb_ffs_status_get, "get status", 0, Some(dual_slot))
        {
            let sk: Local<Name> = v8::String::new(scope, "status").unwrap().into();
            define_accessor(scope, h, fp, sk, Some(sg), None, true, true);
        }
        if let Some(zg) = make_native_fn(scope, cb_ffs_size_get, "get size", 0, Some(state_slot)) {
            let zk: Local<Name> = v8::String::new(scope, "size").unwrap().into();
            define_accessor(scope, h, fp, zk, Some(zg), None, true, true);
        }
        define_method_on(scope, fp, "check", 1, cb_ffs_check, Some(dual_slot));
        define_method_on(scope, fp, "load", 1, cb_ffs_load, Some(dual_slot));
        define_method_on(scope, fp, "add", 1, cb_ffs_add, Some(dual_slot));
        define_method_on(scope, fp, "clear", 0, cb_ffs_clear, Some(state_slot));
        define_method_on(scope, fp, "delete", 1, cb_ffs_delete, Some(dual_slot));
        define_method_on(scope, fp, "entries", 0, cb_ffs_entries, Some(state_slot));
        define_method_on(scope, fp, "forEach", 1, cb_ffs_foreach, Some(state_slot));
        define_method_on(scope, fp, "has", 1, cb_ffs_has, Some(dual_slot));
        define_method_on(scope, fp, "keys", 0, cb_ffs_keys, Some(state_slot));
        if let Some(vf) = make_native_fn(scope, cb_ffs_values, "values", 0, Some(state_slot)) {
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
