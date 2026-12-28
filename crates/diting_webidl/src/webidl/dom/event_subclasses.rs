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

use crate::webidl::core::convert::{
    dom_string, double, fail, illegal_invocation, unsigned_long, usv_string,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{as_arr, as_fn, as_obj, istr, webidl_cb};
use crate::webidl::finalize::finalize_core::{get_proto, obj_helpers};
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn};
use v8::{Local, Name, PropertyAttribute};

pub(crate) use super::event_click_act::{
    ClickActToken, act_post_click, act_post_click_direct, act_pre_click, act_pre_click_direct,
    cb_post_click_activation_v2, install_click_activation_override, pop_active_dispatch_ev,
    push_active_dispatch_ev,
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

crate::webidl::core::v8_util::ext_refs!(cb_event_sub_ctor, cb_event_sub_getter);

fn ev_sub_priv_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    spec_idx: usize,
) -> Local<'s, v8::Private> {
    let name = format!("diting#evsub_{spec_idx}");
    let ks = v8::String::new_from_one_byte(scope, name.as_bytes(), v8::NewStringType::Internalized)
        .unwrap();
    v8::Private::for_api(scope, Some(ks))
}

webidl_cb!(fn cb_event_sub_ctor(scope, args, mut rv) -> Option<()> {
    let spec_idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let spec = EVENT_SUBCLASSES.get(spec_idx)?;

    let ctx = format!("Failed to construct '{}'", spec.name);
    if !args.is_construct_call() {
        fail(
            scope,
            "Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
            Some(&ctx),
        );
        return None;
    }
    if args.length() < 1 {
        fail(
            scope,
            "1 argument required, but only 0 present.",
            Some(&ctx),
        );
        return None;
    }

    let type_str = dom_string(scope, args.get(0), &ctx)?;
    let init = args.get(1);
    let init_obj = if init.is_undefined() || init.is_null() {
        None
    } else if init.is_object() || init.is_function() {
        as_obj(init)
    } else {
        fail(
            scope,
            &format!("The provided value is not of type '{}'.", spec.init_dict),
            Some(&ctx),
        );
        return None;
    };

    // Delegate base construction through Reflect.construct(Parent, [t, init], new.target).
    let global = scope.get_current_context().global(scope);
    let ek = v8::String::new(scope, spec.parent).unwrap();
    let rk = istr(scope, b"Reflect");
    let ck = istr(scope, b"construct");
    let (Some(event_ctor), Some(reflect)) = (
        global.get(scope, ek.into()).and_then(as_fn),
        global.get(scope, rk.into()).and_then(as_obj),
    ) else {
        return None;
    };
    let construct_fn = reflect.get(scope, ck.into()).and_then(as_fn)?;
    let ev_args = v8::Array::new(scope, 2);
    ev_args.set_index(scope, 0, v8::String::new(scope, &type_str).unwrap().into());
    ev_args.set_index(
        scope,
        1,
        init_obj
            .map(Into::into)
            .unwrap_or_else(|| v8::undefined(scope).into()),
    );
    let self_v = construct_fn.call(
        scope,
        reflect.into(),
        &[event_ctor.into(), ev_args.into(), args.new_target()],
    )?;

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

            io.get(scope, fk.into())?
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
                    let s = dom_string(scope, raw, &fprefix)?;
                    v8::String::new(scope, &s).unwrap().into()
                }
            }
            EventFieldType::UsvString => {
                if raw.is_undefined() {
                    v8::String::empty(scope).into()
                } else {
                    let s = usv_string(scope, raw, &fprefix)?;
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

                    double(scope, raw, &fprefix)?
                };
                v8::Number::new(scope, n).into()
            }
            EventFieldType::UnsignedShort => {
                let n = if raw.is_undefined() {
                    0u32
                } else {
                    let n = unsigned_long(scope, raw, &fprefix)?;
                    (n as u32) & 0xFFFF
                };
                v8::Integer::new_from_unsigned(scope, n).into()
            }
            EventFieldType::UnsignedLong => {
                let n = if raw.is_undefined() {
                    0.0
                } else {

                    unsigned_long(scope, raw, &fprefix)?
                };
                v8::Number::new(scope, n).into()
            }
            EventFieldType::CspDisposition => {
                if raw.is_undefined() {
                    istr(scope, b"enforce").into()
                } else {
                    let s = dom_string(scope, raw, &fprefix)?;
                    if s != "enforce" && s != "report" {
                        fail(
                            scope,
                            &format!(
                                "The provided value '{s}' is not a valid enum value of type SecurityPolicyViolationEventDisposition."
                            ),
                            Some(&fprefix),
                        );
                        return None;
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

    if let Some(self_obj) = as_obj(self_v) {
        let pk = ev_sub_priv_key(scope, spec_idx);
        let _ = self_obj.set_private(scope, pk, vals.into());
    }
    rv.set(self_v);
});

webidl_cb!(fn cb_event_sub_getter(scope, args, mut rv) {
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    if packed < 0 {
        illegal_invocation(scope);
        return;
    }
    let spec_idx = (packed >> 8) as usize;
    let field_idx = (packed & 0xFF) as u32;
    let pk = ev_sub_priv_key(scope, spec_idx);
    let Some(vals) = args.this().get_private(scope, pk).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    rv_opt(&mut rv, vals.get_index(scope, field_idx));
});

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
        let ctor_data: Local<v8::Value> = v8::Integer::new(scope, spec_idx as i32).into();

        let name_s = v8::String::new(scope, spec.name).unwrap();
        let tmpl = v8::FunctionTemplate::builder_raw(cb_event_sub_ctor)
            .data(ctor_data)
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

        let pk = istr(scope, b"prototype");
        let Some(proto) = ctor_obj.get(scope, pk.into()).and_then(as_obj) else {
            continue;
        };
        let _ = proto.set_prototype(scope, parent_proto.into());

        for (fi, field) in spec.fields.iter().enumerate() {
            let gdata: Local<v8::Value> =
                v8::Integer::new(scope, ((spec_idx as i32) << 8) | (fi as i32)).into();
            let gname = format!("get {}", field.name);
            if let Some(gf) = make_native_fn(scope, cb_event_sub_getter, &gname, 0, Some(gdata)) {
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
