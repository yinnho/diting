//! Declarative native WebIDL `Event` subclass engine (Phase C1).
//!
//! Replaces 9 generated `platform/gen/*event*.gen.js` modules (`AnimationEvent`,
//! `CharacterBoundsUpdateEvent`, `ContentVisibilityAutoStateChangeEvent`,
//! `HashChangeEvent`, `MediaQueryListEvent`, `PageTransitionEvent`,
//! `ProgressEvent`, `TextUpdateEvent`, `TransitionEvent`) with a single
//! data-driven Rust table and 2 fixed raw V8 callbacks.
//!
//! All callbacks obey the V8 152 snapshot invariant: `CallHandlerInfo::data`
//! carries only Smi indices (into `globalThis.__diting_patch_slots`).

use super::convert::{dom_string, double, fail, illegal_invocation, unsigned_long, usv_string};
use super::finalize::{get_proto, obj_helpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

#[derive(Clone, Copy)]
pub enum EventFieldType {
    DomString,
    UsvString,
    Boolean,
    Double,
    UnsignedShort,
    UnsignedLong,
    CspDisposition,
    NullConst,
    NullableAny,
}

#[derive(Clone, Copy)]
pub struct EventFieldSpec {
    pub name: &'static str,
    pub ty: EventFieldType,
}

pub struct EventSubclassSpec {
    pub name: &'static str,
    pub parent: &'static str,
    pub init_dict: &'static str,
    /// Fields in exact Chrome prototype getter order.
    pub fields: &'static [EventFieldSpec],
}

pub static EVENT_SUBCLASSES: &[EventSubclassSpec] = &[
    EventSubclassSpec {
        name: "AnimationEvent",
        parent: "Event",
        init_dict: "AnimationEventInit",
        fields: &[
            EventFieldSpec {
                name: "animationName",
                ty: EventFieldType::UsvString,
            },
            EventFieldSpec {
                name: "elapsedTime",
                ty: EventFieldType::Double,
            },
            EventFieldSpec {
                name: "pseudoElement",
                ty: EventFieldType::UsvString,
            },
            EventFieldSpec {
                name: "pseudoTarget",
                ty: EventFieldType::NullConst,
            },
            EventFieldSpec {
                name: "animation",
                ty: EventFieldType::NullConst,
            },
        ],
    },
    EventSubclassSpec {
        name: "CharacterBoundsUpdateEvent",
        parent: "Event",
        init_dict: "CharacterBoundsUpdateEventInit",
        fields: &[
            EventFieldSpec {
                name: "rangeStart",
                ty: EventFieldType::UnsignedLong,
            },
            EventFieldSpec {
                name: "rangeEnd",
                ty: EventFieldType::UnsignedLong,
            },
        ],
    },
    EventSubclassSpec {
        name: "ContentVisibilityAutoStateChangeEvent",
        parent: "Event",
        init_dict: "ContentVisibilityAutoStateChangeEventInit",
        fields: &[EventFieldSpec {
            name: "skipped",
            ty: EventFieldType::Boolean,
        }],
    },
    EventSubclassSpec {
        name: "DragEvent",
        parent: "MouseEvent",
        init_dict: "DragEventInit",
        fields: &[EventFieldSpec {
            name: "dataTransfer",
            ty: EventFieldType::NullableAny,
        }],
    },
    EventSubclassSpec {
        name: "HashChangeEvent",
        parent: "Event",
        init_dict: "HashChangeEventInit",
        fields: &[
            EventFieldSpec {
                name: "oldURL",
                ty: EventFieldType::UsvString,
            },
            EventFieldSpec {
                name: "newURL",
                ty: EventFieldType::UsvString,
            },
        ],
    },
    EventSubclassSpec {
        name: "MediaQueryListEvent",
        parent: "Event",
        init_dict: "MediaQueryListEventInit",
        fields: &[
            EventFieldSpec {
                name: "media",
                ty: EventFieldType::UsvString,
            },
            EventFieldSpec {
                name: "matches",
                ty: EventFieldType::Boolean,
            },
        ],
    },
    EventSubclassSpec {
        name: "PageTransitionEvent",
        parent: "Event",
        init_dict: "PageTransitionEventInit",
        fields: &[EventFieldSpec {
            name: "persisted",
            ty: EventFieldType::Boolean,
        }],
    },
    EventSubclassSpec {
        name: "ProgressEvent",
        parent: "Event",
        init_dict: "ProgressEventInit",
        fields: &[
            EventFieldSpec {
                name: "lengthComputable",
                ty: EventFieldType::Boolean,
            },
            EventFieldSpec {
                name: "loaded",
                ty: EventFieldType::Double,
            },
            EventFieldSpec {
                name: "total",
                ty: EventFieldType::Double,
            },
        ],
    },
    EventSubclassSpec {
        name: "SecurityPolicyViolationEvent",
        parent: "Event",
        init_dict: "SecurityPolicyViolationEventInit",
        fields: &[
            EventFieldSpec {
                name: "documentURI",
                ty: EventFieldType::UsvString,
            },
            EventFieldSpec {
                name: "referrer",
                ty: EventFieldType::UsvString,
            },
            EventFieldSpec {
                name: "blockedURI",
                ty: EventFieldType::UsvString,
            },
            EventFieldSpec {
                name: "violatedDirective",
                ty: EventFieldType::DomString,
            },
            EventFieldSpec {
                name: "effectiveDirective",
                ty: EventFieldType::DomString,
            },
            EventFieldSpec {
                name: "originalPolicy",
                ty: EventFieldType::DomString,
            },
            EventFieldSpec {
                name: "disposition",
                ty: EventFieldType::CspDisposition,
            },
            EventFieldSpec {
                name: "sourceFile",
                ty: EventFieldType::UsvString,
            },
            EventFieldSpec {
                name: "statusCode",
                ty: EventFieldType::UnsignedShort,
            },
            EventFieldSpec {
                name: "lineNumber",
                ty: EventFieldType::UnsignedLong,
            },
            EventFieldSpec {
                name: "columnNumber",
                ty: EventFieldType::UnsignedLong,
            },
            EventFieldSpec {
                name: "sample",
                ty: EventFieldType::DomString,
            },
        ],
    },
    EventSubclassSpec {
        name: "TextUpdateEvent",
        parent: "Event",
        init_dict: "TextUpdateEventInit",
        fields: &[
            EventFieldSpec {
                name: "updateRangeStart",
                ty: EventFieldType::UnsignedLong,
            },
            EventFieldSpec {
                name: "updateRangeEnd",
                ty: EventFieldType::UnsignedLong,
            },
            EventFieldSpec {
                name: "text",
                ty: EventFieldType::DomString,
            },
            EventFieldSpec {
                name: "selectionStart",
                ty: EventFieldType::UnsignedLong,
            },
            EventFieldSpec {
                name: "selectionEnd",
                ty: EventFieldType::UnsignedLong,
            },
        ],
    },
    EventSubclassSpec {
        name: "ToolActivatedEvent",
        parent: "Event",
        init_dict: "ToolActivatedEventInit",
        fields: &[EventFieldSpec {
            name: "toolName",
            ty: EventFieldType::DomString,
        }],
    },
    EventSubclassSpec {
        name: "ToolCancelEvent",
        parent: "Event",
        init_dict: "ToolCancelEventInit",
        fields: &[EventFieldSpec {
            name: "toolName",
            ty: EventFieldType::DomString,
        }],
    },
    EventSubclassSpec {
        name: "TransitionEvent",
        parent: "Event",
        init_dict: "TransitionEventInit",
        fields: &[
            EventFieldSpec {
                name: "propertyName",
                ty: EventFieldType::UsvString,
            },
            EventFieldSpec {
                name: "elapsedTime",
                ty: EventFieldType::Double,
            },
            EventFieldSpec {
                name: "pseudoElement",
                ty: EventFieldType::UsvString,
            },
            EventFieldSpec {
                name: "pseudoTarget",
                ty: EventFieldType::NullConst,
            },
            EventFieldSpec {
                name: "animation",
                ty: EventFieldType::NullConst,
            },
        ],
    },
];

pub(crate) fn event_sub_external_refs() -> [RawCb; 2] {
    [cb_event_sub_ctor, cb_event_sub_getter]
}

unsafe extern "C" fn cb_event_sub_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let spec_idx = data
        .get_index(scope, 0)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(spec) = EVENT_SUBCLASSES.get(spec_idx) else {
        return;
    };
    let Some(wm) = data
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    let ctx = format!("Failed to construct '{}'", spec.name);
    if !args.is_construct_call() {
        fail(
            scope,
            "Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
            Some(&ctx),
        );
        return;
    }
    if args.length() < 1 {
        fail(
            scope,
            "1 argument required, but only 0 present.",
            Some(&ctx),
        );
        return;
    }

    let Some(type_str) = dom_string(scope, args.get(0), &ctx) else {
        return;
    };
    let init = args.get(1);
    let init_obj = if init.is_undefined() || init.is_null() {
        None
    } else if init.is_object() || init.is_function() {
        Local::<v8::Object>::try_from(init).ok()
    } else {
        fail(
            scope,
            &format!("The provided value is not of type '{}'.", spec.init_dict),
            Some(&ctx),
        );
        return;
    };

    // Delegate base construction through Reflect.construct(Parent, [t, init], new.target).
    let global = scope.get_current_context().global(scope);
    let ek = v8::String::new(scope, spec.parent).unwrap();
    let rk = v8::String::new(scope, "Reflect").unwrap();
    let ck = v8::String::new(scope, "construct").unwrap();
    let (Some(event_ctor), Some(reflect)) = (
        global
            .get(scope, ek.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        global
            .get(scope, rk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(construct_fn) = reflect
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let ev_args = v8::Array::new(scope, 2);
    ev_args.set_index(scope, 0, v8::String::new(scope, &type_str).unwrap().into());
    ev_args.set_index(
        scope,
        1,
        init_obj
            .map(Into::into)
            .unwrap_or_else(|| v8::undefined(scope).into()),
    );
    let Some(self_v) = construct_fn.call(
        scope,
        reflect.into(),
        &[event_ctor.into(), ev_args.into(), args.new_target()],
    ) else {
        return;
    };

    // Read init dictionary fields in exact WebIDL alphabetical order.
    let mut order: Vec<usize> = (0..spec.fields.len()).collect();
    order.sort_by_key(|&i| spec.fields[i].name);

    let vals = v8::Array::new(scope, spec.fields.len() as i32);
    for idx in order {
        let field = &spec.fields[idx];
        if matches!(field.ty, EventFieldType::NullConst) {
            vals.set_index(scope, idx as u32, v8::null(scope).into());
            continue;
        }
        let raw = if let Some(io) = init_obj {
            let fk = v8::String::new(scope, field.name).unwrap();
            let Some(v) = io.get(scope, fk.into()) else {
                return;
            };
            v
        } else {
            v8::undefined(scope).into()
        };
        let fprefix = format!(
            "{ctx}: Failed to read the '{}' property from '{}'",
            field.name, spec.init_dict
        );
        let converted: Local<v8::Value> = match field.ty {
            EventFieldType::DomString => {
                if raw.is_undefined() {
                    v8::String::empty(scope).into()
                } else {
                    let Some(s) = dom_string(scope, raw, &fprefix) else {
                        return;
                    };
                    v8::String::new(scope, &s).unwrap().into()
                }
            }
            EventFieldType::UsvString => {
                if raw.is_undefined() {
                    v8::String::empty(scope).into()
                } else {
                    let Some(s) = usv_string(scope, raw, &fprefix) else {
                        return;
                    };
                    v8::String::new(scope, &s).unwrap().into()
                }
            }
            EventFieldType::Boolean => {
                let b = if raw.is_undefined() {
                    false
                } else {
                    raw.boolean_value(scope)
                };
                v8::Boolean::new(scope, b).into()
            }
            EventFieldType::Double => {
                let n = if raw.is_undefined() {
                    0.0
                } else {
                    let Some(n) = double(scope, raw, &fprefix) else {
                        return;
                    };
                    n
                };
                v8::Number::new(scope, n).into()
            }
            EventFieldType::UnsignedShort => {
                let n = if raw.is_undefined() {
                    0u32
                } else {
                    let Some(n) = unsigned_long(scope, raw, &fprefix) else {
                        return;
                    };
                    (n as u32) & 0xFFFF
                };
                v8::Integer::new_from_unsigned(scope, n).into()
            }
            EventFieldType::UnsignedLong => {
                let n = if raw.is_undefined() {
                    0.0
                } else {
                    let Some(n) = unsigned_long(scope, raw, &fprefix) else {
                        return;
                    };
                    n
                };
                v8::Number::new(scope, n).into()
            }
            EventFieldType::CspDisposition => {
                if raw.is_undefined() {
                    v8::String::new(scope, "enforce").unwrap().into()
                } else {
                    let Some(s) = dom_string(scope, raw, &fprefix) else {
                        return;
                    };
                    if s != "enforce" && s != "report" {
                        fail(
                            scope,
                            &format!(
                                "The provided value '{s}' is not a valid enum value of type SecurityPolicyViolationEventDisposition."
                            ),
                            Some(&fprefix),
                        );
                        return;
                    }
                    v8::String::new(scope, &s).unwrap().into()
                }
            }
            EventFieldType::NullConst => v8::null(scope).into(),
            EventFieldType::NullableAny => {
                if raw.is_undefined() {
                    v8::null(scope).into()
                } else {
                    raw
                }
            }
        };
        vals.set_index(scope, idx as u32, converted);
    }

    wm_set(scope, wm, self_v, vals.into());
    rv.set(self_v);
}

unsafe extern "C" fn cb_event_sub_getter(info: *const FunctionCallbackInfo) {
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
    let field_idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(vals) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if let Some(val) = vals.get_index(scope, field_idx) {
        rv.set(val);
    }
}

/// Install all declarative `Event` subclasses onto `globalThis`.
pub fn install_event_subclasses(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let tag_sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();

    for (spec_idx, spec) in EVENT_SUBCLASSES.iter().enumerate() {
        let Some((parent_ctor, parent_proto)) = get_proto(scope, global, spec.parent) else {
            continue;
        };
        let Some(wm) = new_weak_map(scope, global) else {
            continue;
        };
        let ctor_data = v8::Array::new(scope, 2);
        ctor_data.set_index(scope, 0, v8::Integer::new(scope, spec_idx as i32).into());
        ctor_data.set_index(scope, 1, wm.into());
        let ctor_slot = alloc_patch_slot(scope, global, ctor_data.into());

        let name_s = v8::String::new(scope, spec.name).unwrap();
        let tmpl = v8::FunctionTemplate::builder_raw(cb_event_sub_ctor)
            .data(ctor_slot)
            .length(1)
            .build(scope);
        tmpl.set_class_name(name_s);
        tmpl.read_only_prototype();
        let Some(ctor_fn) = tmpl.get_function(scope) else {
            continue;
        };
        ctor_fn.set_name(name_s);
        let ctor_obj: Local<v8::Object> = ctor_fn.into();
        let _ = ctor_obj.set_prototype(scope, parent_ctor.into());

        let pk = v8::String::new(scope, "prototype").unwrap();
        let Some(proto) = ctor_obj
            .get(scope, pk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let _ = proto.set_prototype(scope, parent_proto.into());

        for (fi, field) in spec.fields.iter().enumerate() {
            let gdata = v8::Array::new(scope, 2);
            gdata.set_index(scope, 0, wm.into());
            gdata.set_index(scope, 1, v8::Integer::new(scope, fi as i32).into());
            let gslot = alloc_patch_slot(scope, global, gdata.into());
            let gname = format!("get {}", field.name);
            if let Some(gf) = make_native_fn(scope, cb_event_sub_getter, &gname, 0, Some(gslot)) {
                let fk: Local<Name> = v8::String::new(scope, field.name).unwrap().into();
                define_accessor(scope, &h, proto, fk, Some(gf), None, true, true);
            }
        }

        let _ = proto.define_own_property(
            scope,
            tag_sym,
            name_s.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        let _ = global.define_own_property(
            scope,
            name_s.into(),
            ctor_obj.into(),
            PropertyAttribute::DONT_ENUM,
        );
    }
}
