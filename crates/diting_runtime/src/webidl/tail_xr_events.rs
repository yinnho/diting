//! Native Rust implementation of `tail_members.js` XR/AI/Media elements & paint events (Phase D1b):
//! `<camera>`/`<microphone>`/`<usermedia>`, unminted Chrome 157 XR/AI/Nav faces,
//! and `CanvasPaintEvent`/`ElementGeometryUpdateEvent`/`ElementImage`.

use super::convert::{illegal_invocation as illegal, throw_type_error as fail};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_patch_slot, def_method_if_missing, def_ro_if_missing, def_rw_if_missing,
    install_on_handlers, new_wm, obj_create_proto, proto_of, read_patch_slot, seat_proto_order,
};
use super::value_families::{is_instance_of_global, reflect_construct};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn tail_xr_events_external_refs() -> [RawCb; 10] {
    [
        cb_um_ctor,
        cb_um_has_instance,
        cb_um_ro_null,
        cb_um_set_constraints,
        cb_unminted_illegal,
        cb_unminted_reject,
        cb_paint_event_ctor,
        cb_paint_event_list_get,
        cb_elem_img_ctor,
        cb_elem_img_close,
    ]
}

// 5. <camera>, <microphone>, <usermedia>
// ---------------------------------------------------------------------------

const UM_NAMES: [&str; 3] = [
    "HTMLCameraElement",
    "HTMLMicrophoneElement",
    "HTMLUserMediaElement",
];
const UM_TAGS: [&str; 3] = ["camera", "microphone", "usermedia"];

unsafe extern "C" fn cb_um_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let name = UM_NAMES.get(idx).copied().unwrap_or("HTMLCameraElement");
    let global = scope.get_current_context().global(scope);
    let mk = v8::String::new(scope, "__diting_ctorMint").unwrap();
    let mint = global.get(scope, mk.into());
    let is_minted = args.length() >= 2
        && mint.is_some_and(|m| args.get(0).strict_equals(m))
        && args.get(1).is_number();
    if !is_minted {
        fail(
            scope,
            &format!("Failed to construct '{name}': Illegal constructor"),
        );
        return;
    }
    let nt = args.new_target();
    if let Some(inst) = reflect_construct(
        scope,
        global,
        "HTMLElement",
        &[args.get(0), args.get(1)],
        nt,
    ) {
        ReturnValue::from_function_callback_info(info).set(inst);
    }
}

unsafe extern "C" fn cb_um_has_instance(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let want_tag = UM_TAGS.get(idx).copied().unwrap_or("");
    let mut matched = false;
    if let Ok(obj) = Local::<v8::Object>::try_from(args.get(0)) {
        let tk = v8::String::new(scope, "tagName").unwrap();
        if let Some(tv) = obj.get(scope, tk.into()) {
            if tv.is_string()
                && tv
                    .to_rust_string_lossy(scope)
                    .eq_ignore_ascii_case(want_tag)
            {
                let nk = v8::String::new(scope, "namespaceURI").unwrap();
                let ns_ok = match obj.get(scope, nk.into()) {
                    None => true,
                    Some(v) if v.is_undefined() => true,
                    Some(v) => v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml",
                };
                matched = ns_ok;
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, matched).into());
}

unsafe extern "C" fn cb_um_ro_null(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let cn = UM_NAMES.get(idx).copied().unwrap_or("HTMLCameraElement");
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(scope, global, args.this().into(), cn) {
        illegal(scope);
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

unsafe extern "C" fn cb_um_set_constraints(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let cn = UM_NAMES.get(idx).copied().unwrap_or("HTMLCameraElement");
    let global = scope.get_current_context().global(scope);
    if !is_instance_of_global(scope, global, args.this().into(), cn) {
        illegal(scope);
        return;
    }
    let c = args.get(0);
    let is_dict_ok = c.is_undefined() || c.is_null() || c.is_object();
    if idx < 2 {
        if !is_dict_ok {
            fail(
                scope,
                &format!("Failed to execute 'setConstraints' on '{cn}': The provided value is not of type 'MediaTrackConstraintSet'."),
            );
        }
        return;
    }
    if !is_dict_ok {
        fail(
            scope,
            "Failed to execute 'setConstraints' on 'HTMLUserMediaElement': The provided value is not of type 'HTMLMediaStreamConstraints'.",
        );
        return;
    }
    if let Ok(obj) = Local::<v8::Object>::try_from(c) {
        for key in ["video", "audio"] {
            let kk = v8::String::new(scope, key).unwrap();
            if let Some(v) = obj.get(scope, kk.into()) {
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

// ---------------------------------------------------------------------------
// 6. Unminted-brand faces (TimelineTriggerRange, XR*, LanguageModel, NavPrecommit)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_unminted_illegal(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    illegal(scope);
}

unsafe extern "C" fn cb_unminted_reject(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let promise = resolver.get_promise(scope);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let msg_s = read_patch_slot(scope, global, idx)
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .unwrap_or_else(|| v8::String::new(scope, "Illegal invocation").unwrap());
    let err = v8::Exception::type_error(scope, msg_s);
    resolver.reject(scope, err);
    ReturnValue::from_function_callback_info(info).set(promise.into());
}

// ---------------------------------------------------------------------------
// 7. CanvasPaintEvent / ElementGeometryUpdateEvent / ElementImage
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_paint_event_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 1;
    let is_geo = (packed & 1) != 0;
    let name = if is_geo {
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
        v8::String::new(scope, "null").unwrap()
    } else {
        match t_arg.to_string(scope) {
            Some(s) => s,
            None => return,
        }
    };
    let global = scope.get_current_context().global(scope);
    let nt = args.new_target();
    let Some(inst) = reflect_construct(scope, global, "Event", &[type_s.into()], nt) else {
        return;
    };
    if let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let arr = v8::Array::new(scope, 0);
        wm_set(scope, wm, inst, arr.into());
    }
    ReturnValue::from_function_callback_info(info).set(inst);
}

unsafe extern "C" fn cb_paint_event_list_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(v) = wm_get(scope, wm, args.this().into()) else {
        illegal(scope);
        return;
    };
    if v.is_undefined() {
        illegal(scope);
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v);
}

unsafe extern "C" fn cb_elem_img_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    fail(
        scope,
        "Failed to construct 'ElementImage': Illegal constructor",
    );
}

unsafe extern "C" fn cb_elem_img_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    illegal(scope);
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

struct UnmintedIface<'a> {
    iface: &'a str,
    ro: &'a [&'a str],
    rw: &'a [&'a str],
    methods: &'a [(&'a str, i32)],
    rejects: &'a [(&'a str, i32)],
    seat: &'a [&'a str],
}

const UNMINTED_SPECS: &[UnmintedIface<'static>] = &[
    UnmintedIface {
        iface: "TimelineTriggerRange",
        ro: &[
            "timeline",
            "activationRangeStart",
            "activationRangeEnd",
            "activeRangeStart",
            "activeRangeEnd",
        ],
        rw: &[],
        methods: &[],
        rejects: &[],
        seat: &[
            "timeline",
            "activationRangeStart",
            "activationRangeEnd",
            "activeRangeStart",
            "activeRangeEnd",
            "constructor",
        ],
    },
    UnmintedIface {
        iface: "XRFrame",
        ro: &["detectedPlanes"],
        rw: &[],
        methods: &[],
        rejects: &[],
        seat: &[],
    },
    UnmintedIface {
        iface: "XRLayerEvent",
        ro: &["layer"],
        rw: &[],
        methods: &[],
        rejects: &[],
        seat: &["layer", "constructor"],
    },
    UnmintedIface {
        iface: "XRRenderState",
        ro: &["layers"],
        rw: &[],
        methods: &[],
        rejects: &[],
        seat: &[],
    },
    UnmintedIface {
        iface: "XRSubImage",
        ro: &["viewport"],
        rw: &[],
        methods: &[],
        rejects: &[],
        seat: &["viewport", "constructor"],
    },
    UnmintedIface {
        iface: "XRSession",
        ro: &["maxRenderLayers"],
        rw: &[],
        methods: &[],
        rejects: &[("initiateRoomCapture", 0)],
        seat: &[],
    },
    UnmintedIface {
        iface: "XRCubeLayer",
        ro: &[],
        rw: &["space", "orientation", "onredraw"],
        methods: &[],
        rejects: &[],
        seat: &["space", "orientation", "onredraw", "constructor"],
    },
    UnmintedIface {
        iface: "XRQuadLayer",
        ro: &[],
        rw: &["space", "transform", "width", "height", "onredraw"],
        methods: &[],
        rejects: &[],
        seat: &[
            "space",
            "transform",
            "width",
            "height",
            "onredraw",
            "constructor",
        ],
    },
    UnmintedIface {
        iface: "XRCylinderLayer",
        ro: &[],
        rw: &[
            "space",
            "transform",
            "radius",
            "centralAngle",
            "aspectRatio",
            "onredraw",
        ],
        methods: &[],
        rejects: &[],
        seat: &[
            "space",
            "transform",
            "radius",
            "centralAngle",
            "aspectRatio",
            "onredraw",
            "constructor",
        ],
    },
    UnmintedIface {
        iface: "XRPlane",
        ro: &[
            "planeSpace",
            "polygon",
            "orientation",
            "lastChangedTime",
            "semanticLabel",
        ],
        rw: &[],
        methods: &[],
        rejects: &[],
        seat: &[
            "planeSpace",
            "polygon",
            "orientation",
            "lastChangedTime",
            "semanticLabel",
            "constructor",
        ],
    },
    UnmintedIface {
        iface: "XRPlaneSet",
        ro: &["size"],
        rw: &[],
        methods: &[
            ("entries", 0),
            ("keys", 0),
            ("values", 0),
            ("forEach", 1),
            ("has", 1),
        ],
        rejects: &[],
        seat: &[
            "size",
            "entries",
            "forEach",
            "has",
            "keys",
            "values",
            "constructor",
        ],
    },
    UnmintedIface {
        iface: "XRProjectionLayer",
        ro: &[
            "textureWidth",
            "textureHeight",
            "textureArrayLength",
            "ignoreDepthValues",
        ],
        rw: &["fixedFoveation", "deltaPose"],
        methods: &[],
        rejects: &[],
        seat: &[
            "textureWidth",
            "textureHeight",
            "textureArrayLength",
            "ignoreDepthValues",
            "fixedFoveation",
            "deltaPose",
            "constructor",
        ],
    },
    UnmintedIface {
        iface: "XRCompositionLayer",
        ro: &["layout", "mipLevels", "needsRedraw"],
        rw: &[
            "blendTextureSourceAlpha",
            "forceMonoPresentation",
            "opacity",
        ],
        methods: &[("destroy", 0)],
        rejects: &[],
        seat: &[
            "layout",
            "blendTextureSourceAlpha",
            "forceMonoPresentation",
            "opacity",
            "mipLevels",
            "needsRedraw",
            "destroy",
            "constructor",
        ],
    },
    UnmintedIface {
        iface: "XREquirectLayer",
        ro: &[],
        rw: &[
            "space",
            "transform",
            "radius",
            "centralHorizontalAngle",
            "upperVerticalAngle",
            "lowerVerticalAngle",
            "onredraw",
        ],
        methods: &[],
        rejects: &[],
        seat: &[
            "space",
            "transform",
            "radius",
            "centralHorizontalAngle",
            "upperVerticalAngle",
            "lowerVerticalAngle",
            "onredraw",
            "constructor",
        ],
    },
    UnmintedIface {
        iface: "XRWebGLBinding",
        ro: &["nativeProjectionScaleFactor", "usesDepthValues"],
        rw: &[],
        methods: &[
            ("createCubeLayer", 1),
            ("createCylinderLayer", 1),
            ("createEquirectLayer", 1),
            ("createProjectionLayer", 0),
            ("createQuadLayer", 1),
            ("getSubImage", 2),
            ("getViewSubImage", 2),
        ],
        rejects: &[],
        seat: &[],
    },
    UnmintedIface {
        iface: "XRWebGLSubImage",
        ro: &[
            "colorTexture",
            "depthStencilTexture",
            "motionVectorTexture",
            "imageIndex",
            "colorTextureWidth",
            "colorTextureHeight",
            "depthStencilTextureWidth",
            "depthStencilTextureHeight",
            "motionVectorTextureWidth",
            "motionVectorTextureHeight",
        ],
        rw: &[],
        methods: &[],
        rejects: &[],
        seat: &[
            "colorTexture",
            "depthStencilTexture",
            "motionVectorTexture",
            "imageIndex",
            "colorTextureWidth",
            "colorTextureHeight",
            "depthStencilTextureWidth",
            "depthStencilTextureHeight",
            "motionVectorTextureWidth",
            "motionVectorTextureHeight",
            "constructor",
        ],
    },
    UnmintedIface {
        iface: "LanguageModel",
        ro: &["contextUsage", "contextWindow"],
        rw: &["oncontextoverflow"],
        methods: &[("destroy", 0), ("promptStreaming", 1)],
        rejects: &[
            ("append", 1),
            ("clone", 0),
            ("measureContextUsage", 1),
            ("prompt", 1),
        ],
        seat: &[
            "contextUsage",
            "contextWindow",
            "oncontextoverflow",
            "append",
            "clone",
            "destroy",
            "measureContextUsage",
            "prompt",
            "promptStreaming",
            "constructor",
        ],
    },
    UnmintedIface {
        iface: "NavigationPrecommitController",
        ro: &[],
        rw: &[],
        methods: &[("addHandler", 1)],
        rejects: &[],
        seat: &[],
    },
];

pub(super) fn install_tail_xr_events(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    shared_wm: Local<v8::Object>,
) {
    // 5. <camera>, <microphone>, <usermedia>
    {
        let mk = v8::String::new(scope, "__diting_htmlTagMap").unwrap();
        let hk = v8::String::new(scope, "HTMLElement").unwrap();
        if let (Some(map), Some(he_ctor), Some(he_proto)) = (
            global
                .get(scope, mk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            global
                .get(scope, hk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            proto_of(scope, global, "HTMLElement"),
        ) {
            let set_k = v8::String::new(scope, "set").unwrap();
            let map_set = map
                .get(scope, set_k.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
            for (idx, (&name, &tag)) in UM_NAMES.iter().zip(UM_TAGS.iter()).enumerate() {
                let d = v8::Integer::new(scope, idx as i32);
                let Some(ctor) = make_ctor(scope, cb_um_ctor, name, 1, Some(d.into())) else {
                    continue;
                };
                let Some(proto) = obj_create_proto(scope, he_proto) else {
                    continue;
                };
                let ck = v8::String::new(scope, "constructor").unwrap();
                let pk = v8::String::new(scope, "prototype").unwrap();
                let _ = proto.define_own_property(
                    scope,
                    ck.into(),
                    ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                let _ = ctor.define_own_property(
                    scope,
                    pk.into(),
                    proto.into(),
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
                let _ = ctor.set_prototype(scope, he_ctor.into());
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
                let tag_sym = v8::Symbol::get_to_string_tag(scope);
                let tv = v8::String::new(scope, name).unwrap();
                let _ = proto.define_own_property(
                    scope,
                    tag_sym.into(),
                    tv.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
                let gk = v8::String::new(scope, name).unwrap();
                let _ = global.define_own_property(
                    scope,
                    gk.into(),
                    ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                if let Some(sf) = map_set {
                    let ts = v8::String::new(scope, tag).unwrap();
                    let _ = sf.call(scope, map.into(), &[ts.into(), ctor.into()]);
                }
                if idx < 2 {
                    def_ro_if_missing(scope, proto, "error", cb_um_ro_null, Some(d.into()));
                    def_ro_if_missing(scope, proto, "track", cb_um_ro_null, Some(d.into()));
                    install_on_handlers(
                        scope,
                        global,
                        shared_wm,
                        name,
                        &["cancel", "error", "track"],
                    );
                    def_method_if_missing(
                        scope,
                        proto,
                        "setConstraints",
                        0,
                        cb_um_set_constraints,
                        Some(d.into()),
                    );
                    seat_proto_order(
                        scope,
                        proto,
                        &[
                            "error",
                            "oncancel",
                            "onerror",
                            "ontrack",
                            "track",
                            "setConstraints",
                            "constructor",
                        ],
                    );
                } else {
                    def_ro_if_missing(scope, proto, "stream", cb_um_ro_null, Some(d.into()));
                    def_ro_if_missing(scope, proto, "error", cb_um_ro_null, Some(d.into()));
                    install_on_handlers(
                        scope,
                        global,
                        shared_wm,
                        name,
                        &["stream", "cancel", "error"],
                    );
                    def_method_if_missing(
                        scope,
                        proto,
                        "setConstraints",
                        0,
                        cb_um_set_constraints,
                        Some(d.into()),
                    );
                    seat_proto_order(
                        scope,
                        proto,
                        &[
                            "onstream",
                            "stream",
                            "error",
                            "oncancel",
                            "onerror",
                            "setConstraints",
                            "constructor",
                        ],
                    );
                }
            }
        }
    }

    // 6. Unminted-brand faces
    for spec in UNMINTED_SPECS {
        let Some(p) = proto_of(scope, global, spec.iface) else {
            continue;
        };
        for &name in spec.ro {
            def_ro_if_missing(scope, p, name, cb_unminted_illegal, None);
        }
        for &name in spec.rw {
            def_rw_if_missing(
                scope,
                p,
                name,
                cb_unminted_illegal,
                cb_unminted_illegal,
                None,
            );
        }
        for &(name, len) in spec.methods {
            def_method_if_missing(scope, p, name, len, cb_unminted_illegal, None);
        }
        for &(name, len) in spec.rejects {
            let msg = format!(
                "Failed to execute '{name}' on '{}': Illegal invocation",
                spec.iface
            );
            let ms = v8::String::new(scope, &msg).unwrap();
            let slot = alloc_patch_slot(scope, global, ms.into());
            let data = v8::Integer::new(scope, slot);
            def_method_if_missing(scope, p, name, len, cb_unminted_reject, Some(data.into()));
        }
        if !spec.seat.is_empty() {
            seat_proto_order(scope, p, spec.seat);
        }
    }

    // 7. CanvasPaintEvent / ElementGeometryUpdateEvent / ElementImage
    if let (Some(ev_ctor), Some(ev_proto)) = (
        {
            let ek = v8::String::new(scope, "Event").unwrap();
            global
                .get(scope, ek.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        },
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
            let Some(ctor) = make_ctor(scope, cb_paint_event_ctor, name, 1, Some(ctor_d.into()))
            else {
                continue;
            };
            let Some(proto) = obj_create_proto(scope, ev_proto) else {
                continue;
            };
            let ck = v8::String::new(scope, "constructor").unwrap();
            let pk = v8::String::new(scope, "prototype").unwrap();
            let _ = proto.define_own_property(
                scope,
                ck.into(),
                ctor.into(),
                PropertyAttribute::DONT_ENUM,
            );
            let _ = ctor.define_own_property(
                scope,
                pk.into(),
                proto.into(),
                PropertyAttribute::READ_ONLY
                    | PropertyAttribute::DONT_ENUM
                    | PropertyAttribute::DONT_DELETE,
            );
            let _ = ctor.set_prototype(scope, ev_ctor.into());
            let tag_sym = v8::Symbol::get_to_string_tag(scope);
            let tv = v8::String::new(scope, name).unwrap();
            let _ = proto.define_own_property(
                scope,
                tag_sym.into(),
                tv.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
            );
            let wsmi = v8::Integer::new(scope, wm_slot);
            def_ro_if_missing(
                scope,
                proto,
                member,
                cb_paint_event_list_get,
                Some(wsmi.into()),
            );
            let gk = v8::String::new(scope, name).unwrap();
            let _ = global.define_own_property(
                scope,
                gk.into(),
                ctor.into(),
                PropertyAttribute::DONT_ENUM,
            );
            seat_proto_order(scope, proto, &[member, "constructor"]);
        }
    }
    if let Some(img_ctor) = make_ctor(scope, cb_elem_img_ctor, "ElementImage", 0, None) {
        let pk = v8::String::new(scope, "prototype").unwrap();
        if let Some(ip) = img_ctor
            .get(scope, pk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let tag_sym = v8::Symbol::get_to_string_tag(scope);
            let tv = v8::String::new(scope, "ElementImage").unwrap();
            let _ = ip.define_own_property(
                scope,
                tag_sym.into(),
                tv.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
            );
            let gk = v8::String::new(scope, "ElementImage").unwrap();
            let _ = global.define_own_property(
                scope,
                gk.into(),
                img_ctor.into(),
                PropertyAttribute::DONT_ENUM,
            );
            def_method_if_missing(scope, ip, "close", 0, cb_elem_img_close, None);
            seat_proto_order(scope, ip, &["close", "constructor"]);
        }
    }
}
