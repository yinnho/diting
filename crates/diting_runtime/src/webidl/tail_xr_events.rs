//! Native Rust implementation of `tail_members.js` XR/AI/Media elements & paint events (Phase D1b):
//! `<camera>`/`<microphone>`/`<usermedia>`, unminted Chrome 157 XR/AI/Nav faces,
//! and `CanvasPaintEvent`/`ElementGeometryUpdateEvent`/`ElementImage`.

use super::blob_form_d1e::{call_method, get_prop, v8_str};
use super::convert::{illegal_invocation as illegal, throw_type_error as fail};
use super::finalize_window::{make_native_fn, wm_set, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_patch_slot, as_obj, cb_enter, check_brand, def_m_i32, def_method_if_missing,
    def_ro_if_missing, def_rw_if_missing, ensure_to_string_tag, get_fn, get_obj,
    install_ctor_proto, install_on_handlers, new_wm, obj_create_proto, proto_of, read_patch_slot,
    reject_type_err, seat_proto_order, seat_proto_str,
};
use super::tail_transports::{def_brand_ro_const, def_wm_ro};
use super::v8_util::{read_slot_obj, rejected_promise};
use super::value_families::reflect_construct;
use v8::{FunctionCallbackInfo, Local, PropertyAttribute};

pub(crate) fn tail_xr_events_external_refs() -> [RawCb; 6] {
    [
        cb_um_ctor,
        cb_um_has_instance,
        cb_um_set_constraints,
        cb_unminted_illegal,
        cb_unminted_reject,
        cb_paint_event_ctor,
    ]
}

// (iface, tag, ro_nulls, on_handlers, seat_order)
const UM_SPECS: &[(&str, &str, &str, &str, &str)] = &[
    (
        "HTMLCameraElement",
        "camera",
        "error track",
        "cancel error track",
        "error oncancel onerror ontrack track setConstraints constructor",
    ),
    (
        "HTMLMicrophoneElement",
        "microphone",
        "error track",
        "cancel error track",
        "error oncancel onerror ontrack track setConstraints constructor",
    ),
    (
        "HTMLUserMediaElement",
        "usermedia",
        "stream error",
        "stream cancel error",
        "onstream stream error oncancel onerror setConstraints constructor",
    ),
];

// Data: 0..=2 => UM_SPECS[idx] (checks `new`), 3 => ElementImage (always Illegal constructor)
unsafe extern "C" fn cb_um_ctor(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    if idx == 3 {
        fail(
            scope,
            "Failed to construct 'ElementImage': Illegal constructor",
        );
        return;
    }
    let name = UM_SPECS.get(idx).map_or("HTMLCameraElement", |s| s.0);
    if !args.is_construct_call() {
        fail(
            scope,
            &format!("Failed to construct '{name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."),
        );
    } else {
        fail(
            scope,
            &format!("Failed to construct '{name}': Illegal constructor"),
        );
    }
}

unsafe extern "C" fn cb_um_has_instance(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv);
    let want_tag = UM_SPECS
        .get(args.data().int32_value(scope).unwrap_or(0) as usize)
        .map_or("", |s| s.1);
    let matched = as_obj(args.get(0)).is_some_and(|obj| {
        let tag_ok = get_prop(scope, obj, "tagName").is_some_and(|tv| {
            tv.is_string()
                && tv
                    .to_rust_string_lossy(scope)
                    .eq_ignore_ascii_case(want_tag)
        });
        let ns_ok = match get_prop(scope, obj, "namespaceURI") {
            None => true,
            Some(v) if v.is_undefined() => true,
            Some(v) => v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml",
        };
        tag_ok && ns_ok
    });
    rv.set(v8::Boolean::new(scope, matched).into());
}

unsafe extern "C" fn cb_um_set_constraints(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let cn = UM_SPECS.get(idx).map_or("HTMLCameraElement", |s| s.0);
    let global = scope.get_current_context().global(scope);
    if !check_brand(scope, global, args.this().into(), cn) {
        return;
    }
    let c = args.get(0);
    let is_dict_ok = c.is_undefined() || c.is_null() || c.is_object();
    if !is_dict_ok {
        let ty = if idx < 2 {
            "MediaTrackConstraintSet"
        } else {
            "HTMLMediaStreamConstraints"
        };
        fail(
            scope,
            &format!("Failed to execute 'setConstraints' on '{cn}': The provided value is not of type '{ty}'."),
        );
        return;
    }
    if idx >= 2 {
        if let Some(obj) = as_obj(c) {
            for key in ["video", "audio"] {
                if let Some(v) = get_prop(scope, obj, key) {
                    if !v.is_undefined() && !v.is_null() && !v.is_object() {
                        fail(
                            scope,
                            &format!("Failed to execute 'setConstraints' on 'HTMLUserMediaElement': Failed to read the '{key}' property from 'HTMLMediaStreamConstraints': The provided value is not of type 'MediaTrackConstraintSet'."),
                        );
                        return;
                    }
                }
            }
        }
    }
}

unsafe extern "C" fn cb_unminted_illegal(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    illegal(scope);
}

unsafe extern "C" fn cb_unminted_reject(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let p = read_patch_slot(scope, global, idx)
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .and_then(|ms| {
            let err = v8::Exception::type_error(scope, ms);
            rejected_promise(scope, err)
        })
        .or_else(|| reject_type_err(scope, "Illegal invocation"));
    if let Some(p) = p {
        rv.set(p);
    }
}

// Compact declarative specs: (iface, seat_plus_ctor, space-separated tagged members).
// Prefix tags: r: ro, w: rw, m<len>: sync illegal method, p<len>: rejecting promise method.
const UNMINTED_SPECS: &[(&str, bool, &str)] = &[
    ("TimelineTriggerRange", true, "r:timeline r:activationRangeStart r:activationRangeEnd r:activeRangeStart r:activeRangeEnd"),
    ("XRFrame", false, "r:detectedPlanes"),
    ("XRLayerEvent", true, "r:layer"),
    ("XRRenderState", false, "r:layers"),
    ("XRSubImage", true, "r:viewport"),
    ("XRSession", false, "r:maxRenderLayers p0:initiateRoomCapture"),
    ("XRCubeLayer", true, "w:space w:orientation w:onredraw"),
    ("XRQuadLayer", true, "w:space w:transform w:width w:height w:onredraw"),
    ("XRCylinderLayer", true, "w:space w:transform w:radius w:centralAngle w:aspectRatio w:onredraw"),
    ("XRPlane", true, "r:planeSpace r:polygon r:orientation r:lastChangedTime r:semanticLabel"),
    ("XRPlaneSet", true, "r:size m0:entries m1:forEach m1:has m0:keys m0:values"),
    ("XRProjectionLayer", true, "r:textureWidth r:textureHeight r:textureArrayLength r:ignoreDepthValues w:fixedFoveation w:deltaPose"),
    ("XRCompositionLayer", true, "r:layout w:blendTextureSourceAlpha w:forceMonoPresentation w:opacity r:mipLevels r:needsRedraw m0:destroy"),
    ("XREquirectLayer", true, "w:space w:transform w:radius w:centralHorizontalAngle w:upperVerticalAngle w:lowerVerticalAngle w:onredraw"),
    ("XRWebGLBinding", false, "r:nativeProjectionScaleFactor r:usesDepthValues m1:createCubeLayer m1:createCylinderLayer m1:createEquirectLayer m0:createProjectionLayer m1:createQuadLayer m2:getSubImage m2:getViewSubImage"),
    ("XRWebGLSubImage", true, "r:colorTexture r:depthStencilTexture r:motionVectorTexture r:imageIndex r:colorTextureWidth r:colorTextureHeight r:depthStencilTextureWidth r:depthStencilTextureHeight r:motionVectorTextureWidth r:motionVectorTextureHeight"),
    ("LanguageModel", true, "r:contextUsage r:contextWindow w:oncontextoverflow p1:append p0:clone m0:destroy p1:measureContextUsage p1:prompt m1:promptStreaming"),
    ("NavigationPrecommitController", false, "m1:addHandler"),
];

unsafe extern "C" fn cb_paint_event_ctor(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let name = if (packed & 1) != 0 {
        "ElementGeometryUpdateEvent"
    } else {
        "CanvasPaintEvent"
    };
    if args.length() < 1 {
        fail(
            scope,
            &format!("Failed to construct '{name}': 1 argument required, but only 0 present."),
        );
        return;
    }
    let t_arg = args.get(0);
    let type_s = if t_arg.is_null_or_undefined() {
        v8_str(scope, "null")
    } else {
        let Some(s) = t_arg.to_string(scope) else {
            return;
        };
        s
    };
    let Some(inst) = reflect_construct(scope, global, "Event", &[type_s.into()], args.new_target())
    else {
        return;
    };
    if let Some(wm) = read_slot_obj(scope, global, packed >> 1) {
        let arr = v8::Array::new(scope, 0);
        wm_set(scope, wm, inst, arr.into());
    }
    rv.set(inst);
}

pub(super) fn install_tail_xr_events(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    shared_wm: Local<v8::Object>,
) {
    if let (Some(map), Some(he_ctor), Some(he_proto)) = (
        get_obj(scope, global, "__diting_htmlTagMap"),
        get_fn(scope, global, "HTMLElement"),
        proto_of(scope, global, "HTMLElement"),
    ) {
        let nv: Local<v8::Value> = v8::null(scope).into();
        for (idx, &(name, tag, ro_nulls, handlers, seat)) in UM_SPECS.iter().enumerate() {
            let d = v8::Integer::new(scope, idx as i32);
            let (Some(ctor), Some(proto)) = (
                make_ctor(scope, cb_um_ctor, name, 1, Some(d.into())),
                obj_create_proto(scope, he_proto),
            ) else {
                continue;
            };
            crate::dom_wrapper::attach_dom_allocator(scope, proto);
            install_ctor_proto(scope, global, name, ctor, proto, he_ctor);
            if let Some(hi) = make_native_fn(
                scope,
                cb_um_has_instance,
                "[Symbol.hasInstance]",
                1,
                Some(d.into()),
            ) {
                let sym = v8::Symbol::get_has_instance(scope);
                let _ = ctor.define_own_property(
                    scope,
                    sym.into(),
                    hi.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
            }
            let ts = v8_str(scope, tag);
            let _ = call_method(scope, map, "set", &[ts.into(), ctor.into()]);
            for prop in ro_nulls.split_whitespace() {
                def_brand_ro_const(scope, global, name, prop, nv);
            }
            let h_list: Vec<&str> = handlers.split_whitespace().collect();
            install_on_handlers(scope, global, shared_wm, name, &h_list);
            def_m_i32(
                scope,
                proto,
                "setConstraints",
                0,
                cb_um_set_constraints,
                idx as i32,
            );
            seat_proto_str(scope, proto, seat);
        }
    }

    for &(iface, seat, members) in UNMINTED_SPECS {
        let Some(p) = proto_of(scope, global, iface) else {
            continue;
        };
        let mut seat_names: Vec<&str> = Vec::new();
        for entry in members.split_whitespace() {
            let Some((tag, name)) = entry.split_once(':') else {
                continue;
            };
            seat_names.push(name);
            match tag {
                "r" => def_ro_if_missing(scope, p, name, cb_unminted_illegal, None),
                "w" => def_rw_if_missing(
                    scope,
                    p,
                    name,
                    cb_unminted_illegal,
                    cb_unminted_illegal,
                    None,
                ),
                _ => {
                    let len = tag[1..].parse::<i32>().unwrap_or(0);
                    if tag.starts_with('m') {
                        def_method_if_missing(scope, p, name, len, cb_unminted_illegal, None);
                    } else if tag.starts_with('p') {
                        let ms = v8_str(
                            scope,
                            &format!("Failed to execute '{name}' on '{iface}': Illegal invocation"),
                        );
                        let slot = alloc_patch_slot(scope, global, ms.into());
                        def_m_i32(scope, p, name, len, cb_unminted_reject, slot);
                    }
                }
            }
        }
        if seat {
            seat_names.push("constructor");
            seat_proto_order(scope, p, &seat_names);
        }
    }

    if let (Some(ev_ctor), Some(ev_proto)) = (
        get_fn(scope, global, "Event"),
        proto_of(scope, global, "Event"),
    ) {
        for (bit, name, member) in [
            (0, "CanvasPaintEvent", "changedElements"),
            (1, "ElementGeometryUpdateEvent", "elements"),
        ] {
            let Some(pe_wm) = new_wm(scope, global) else {
                continue;
            };
            let wm_slot = alloc_patch_slot(scope, global, pe_wm.into());
            let ctor_d = v8::Integer::new(scope, (wm_slot << 1) | bit);
            let (Some(ctor), Some(proto)) = (
                make_ctor(scope, cb_paint_event_ctor, name, 1, Some(ctor_d.into())),
                obj_create_proto(scope, ev_proto),
            ) else {
                continue;
            };
            install_ctor_proto(scope, global, name, ctor, proto, ev_ctor);
            def_wm_ro(scope, global, proto, member, pe_wm, None, None);
            seat_proto_order(scope, proto, &[member, "constructor"]);
        }
    }
    let d3 = v8::Integer::new(scope, 3);
    if let Some(img_ctor) = make_ctor(scope, cb_um_ctor, "ElementImage", 0, Some(d3.into())) {
        if let Some(ip) = get_obj(scope, img_ctor.into(), "prototype") {
            ensure_to_string_tag(scope, ip, "ElementImage");
            let gk = v8_str(scope, "ElementImage");
            let _ = global.define_own_property(
                scope,
                gk.into(),
                img_ctor.into(),
                PropertyAttribute::DONT_ENUM,
            );
            def_method_if_missing(scope, ip, "close", 0, cb_unminted_illegal, None);
            seat_proto_str(scope, ip, "close constructor");
        }
    }
}
