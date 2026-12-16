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

// ============================================================================
// Single-activation click dispatch engine & active dispatch event stack
// ============================================================================

fn orig_post_click_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:orig_post_click",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

fn ev_dispatch_stack_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:ev_dispatch_stack",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

pub(super) fn push_active_dispatch_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
) {
    let pk = ev_dispatch_stack_priv(scope);
    let arr = match global
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            let _ = global.set_private(scope, pk, a.into());
            a
        }
    };
    let len = arr.length();
    arr.set_index(scope, len, ev.into());
}

pub(super) fn pop_active_dispatch_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let pk = ev_dispatch_stack_priv(scope);
    if let Some(arr) = global
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if arr.length() > 0 {
            let _ = super::blob_form_d1e::call_method(scope, arr.into(), "pop", &[]);
        }
    }
}

pub(super) fn peek_active_dispatch_ev<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = ev_dispatch_stack_priv(scope);
    let arr = global
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let len = arr.length();
    if len == 0 {
        return None;
    }
    arr.get_index(scope, len - 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActKind {
    Checkbox,
    Radio,
    Submit,
    Reset,
    Link,
    Summary,
    Label,
}

impl ActKind {
    fn as_str(self) -> &'static str {
        match self {
            ActKind::Checkbox => "checkbox",
            ActKind::Radio => "radio",
            ActKind::Submit => "submit",
            ActKind::Reset => "reset",
            ActKind::Link => "link",
            ActKind::Summary => "summary",
            ActKind::Label => "label",
        }
    }
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "checkbox" => Some(ActKind::Checkbox),
            "radio" => Some(ActKind::Radio),
            "submit" => Some(ActKind::Submit),
            "reset" => Some(ActKind::Reset),
            "link" => Some(ActKind::Link),
            "summary" => Some(ActKind::Summary),
            "label" => Some(ActKind::Label),
            _ => None,
        }
    }
}

fn el_tag_upper(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    super::blob_form_d1e::get_prop(scope, el, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_uppercase())
        .unwrap_or_default()
}

fn el_attr_str(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    let k = super::blob_form_d1e::v8_str(scope, name);
    super::blob_form_d1e::call_method(scope, el, "getAttribute", &[k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

fn el_has_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, name: &str) -> bool {
    let k = super::blob_form_d1e::v8_str(scope, name);
    super::blob_form_d1e::call_method(scope, el, "hasAttribute", &[k.into()])
        .is_some_and(|v| v.boolean_value(scope))
}

fn el_is_disabled(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    if el_has_attr(scope, el, "disabled") {
        return true;
    }
    super::blob_form_d1e::get_prop(scope, el, "disabled").is_some_and(|v| v.boolean_value(scope))
}

fn is_first_summary_of_details(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(par) = super::blob_form_d1e::get_prop(scope, el, "parentElement")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    if el_tag_upper(scope, par) != "DETAILS" {
        return false;
    }
    if let Some(kids) = super::blob_form_d1e::get_prop(scope, par, "children")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = super::blob_form_d1e::get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(k) = kids
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if el_tag_upper(scope, k) == "SUMMARY" {
                    return k.strict_equals(el.into());
                }
            }
        }
    }
    false
}

fn details_has_direct_summary(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    if let Some(kids) = super::blob_form_d1e::get_prop(scope, el, "children")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = super::blob_form_d1e::get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(k) = kids
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if el_tag_upper(scope, k) == "SUMMARY" {
                    return true;
                }
            }
        }
    }
    false
}

fn is_html_el(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    super::blob_form_d1e::get_prop(scope, el, "namespaceURI")
        .filter(|v| v.is_string())
        .is_none_or(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml")
}

fn classify_activation_el(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<ActKind> {
    if super::blob_form_d1e::get_prop(scope, el, "nodeType").and_then(|v| v.int32_value(scope))
        != Some(1)
    {
        return None;
    }
    let tag = el_tag_upper(scope, el);
    if !is_html_el(scope, el) {
        if tag == "A" && el_has_attr(scope, el, "href") {
            return Some(ActKind::Link);
        }
        return None;
    }
    match tag.as_str() {
        "INPUT" => {
            let ty = el_attr_str(scope, el, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            match ty.as_str() {
                "checkbox" => Some(ActKind::Checkbox),
                "radio" => Some(ActKind::Radio),
                "submit" | "image" => Some(ActKind::Submit),
                "reset" => Some(ActKind::Reset),
                _ => None,
            }
        }
        "BUTTON" => {
            let ty = el_attr_str(scope, el, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            match ty.as_str() {
                "reset" => Some(ActKind::Reset),
                "button" => None,
                _ => Some(ActKind::Submit),
            }
        }
        "A" | "AREA" if el_has_attr(scope, el, "href") => Some(ActKind::Link),
        "SUMMARY" if is_first_summary_of_details(scope, el) => Some(ActKind::Summary),
        "LABEL" => Some(ActKind::Label),
        _ => None,
    }
}

fn find_single_activation_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'s, v8::Object>,
    bubbles: bool,
    composed: bool,
) -> Option<(Local<'s, v8::Object>, ActKind)> {
    let mut cur: Option<Local<v8::Object>> = Some(target);
    let max_steps = if bubbles { 256 } else { 1 };
    for step in 0..max_steps {
        let Some(n) = cur else {
            break;
        };
        if let Some(kind) = classify_activation_el(scope, n) {
            return Some((n, kind));
        }
        if step == 0
            && is_html_el(scope, n)
            && el_tag_upper(scope, n) == "DETAILS"
            && !details_has_direct_summary(scope, n)
        {
            return Some((n, ActKind::Summary));
        }
        if !bubbles {
            break;
        }
        let next = super::blob_form_d1e::get_prop(scope, n, "parentNode")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| {
                if composed {
                    super::blob_form_d1e::get_prop(scope, n, "host")
                        .filter(|v| v.is_object() && !v.is_null())
                } else {
                    None
                }
            })
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        cur = next.filter(|p| !p.strict_equals(n.into()));
    }
    None
}

fn pre_click_flip_allowing_disabled<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    kind: ActKind,
) -> Option<Local<'s, v8::Value>> {
    if let Some(res) =
        super::blob_form_d1e::call_global(scope, global, "_preClickFlip", &[el.into()])
    {
        if !res.is_null_or_undefined() {
            return Some(res);
        }
    }
    if !matches!(kind, ActKind::Checkbox | ActKind::Radio) || !el_is_disabled(scope, el) {
        return None;
    }
    let old_checked = super::blob_form_d1e::get_prop(scope, el, "checked")
        .is_some_and(|v| v.boolean_value(scope));
    let old_ind = super::blob_form_d1e::get_prop(scope, el, "indeterminate")
        .is_some_and(|v| v.boolean_value(scope));
    let ops = super::domcore_node_d2::ops_obj(scope, global)?;
    let nid = super::blob_form_d1e::get_prop(scope, el, "_nid")?;
    let next_checked = if kind == ActKind::Radio {
        true
    } else {
        !old_checked
    };
    let bv = v8::Boolean::new(scope, next_checked);
    let _ = super::blob_form_d1e::call_method(scope, ops, "op_set_live_checked", &[nid, bv.into()]);
    let st = v8::Object::new(scope);
    let ty_s = super::blob_form_d1e::v8_str(scope, kind.as_str());
    let oc_v = v8::Boolean::new(scope, old_checked);
    let oi_v = v8::Boolean::new(scope, old_ind);
    let tr = v8::Boolean::new(scope, true);
    let nl = v8::null(scope);
    super::blob_form_d1e::set_prop(scope, st, "el", el.into());
    super::blob_form_d1e::set_prop(scope, st, "type", ty_s.into());
    super::blob_form_d1e::set_prop(scope, st, "oldChecked", oc_v.into());
    super::blob_form_d1e::set_prop(scope, st, "oldIndeterminate", oi_v.into());
    super::blob_form_d1e::set_prop(scope, st, "radioStates", nl.into());
    super::blob_form_d1e::set_prop(scope, st, "disabledPre", tr.into());
    Some(st.into())
}

pub(super) fn act_pre_click<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let ev = peek_active_dispatch_ev(scope, global)?;
    if !super::value_families::is_instance_of_global(scope, global, ev.into(), "MouseEvent") {
        return None;
    }
    let bubbles = super::blob_form_d1e::get_prop(scope, ev, "bubbles")
        .is_some_and(|v| v.boolean_value(scope));
    let composed = super::blob_form_d1e::get_prop(scope, ev, "composed")
        .is_some_and(|v| v.boolean_value(scope));
    let (act_el, kind) = find_single_activation_target(scope, target, bubbles, composed)?;
    let flip = if matches!(kind, ActKind::Checkbox | ActKind::Radio) {
        pre_click_flip_allowing_disabled(scope, global, act_el, kind)
    } else {
        None
    };
    let tok = v8::Object::new(scope);
    let ks = super::blob_form_d1e::v8_str(scope, kind.as_str());
    super::blob_form_d1e::set_prop(scope, tok, "actEl", act_el.into());
    super::blob_form_d1e::set_prop(scope, tok, "kind", ks.into());
    super::blob_form_d1e::set_prop(scope, tok, "target", target.into());
    if let Some(f) = flip {
        super::blob_form_d1e::set_prop(scope, tok, "flip", f);
    }
    Some(tok.into())
}

fn run_single_activation_behavior(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    act_el: Local<'_, v8::Object>,
    kind: ActKind,
    orig_target: Local<'_, v8::Object>,
) {
    match kind {
        ActKind::Checkbox | ActKind::Radio => {}
        ActKind::Submit => {
            if el_is_disabled(scope, act_el)
                || !super::blob_form_d1e::get_prop(scope, act_el, "isConnected")
                    .is_some_and(|v| v.boolean_value(scope))
            {
                return;
            }
            if !matches!(classify_activation_el(scope, act_el), Some(ActKind::Submit)) {
                return;
            }
            if let Some(form) = super::blob_form_d1e::get_prop(scope, act_el, "form")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if super::blob_form_d1e::get_prop(scope, form, "isConnected")
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    v8::tc_scope!(let tc, scope);
                    let _ = super::blob_form_d1e::call_method(
                        tc,
                        form,
                        "requestSubmit",
                        &[act_el.into()],
                    );
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
        }
        ActKind::Reset => {
            if el_is_disabled(scope, act_el) {
                return;
            }
            if let Some(form) = super::blob_form_d1e::get_prop(scope, act_el, "form")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = super::blob_form_d1e::call_method(scope, form, "reset", &[]);
            }
        }
        ActKind::Link => {
            let Some(href) = el_attr_str(scope, act_el, "href") else {
                return;
            };
            let trimmed = href.trim();
            if trimmed.is_empty() {
                return;
            }
            if el_tag_upper(scope, act_el) == "AREA" {
                if trimmed.len() >= 11 && trimmed[..11].eq_ignore_ascii_case("javascript:") {
                    let code = &trimmed[11..];
                    let code_v = super::blob_form_d1e::v8_str(scope, code);
                    v8::tc_scope!(let tc, scope);
                    let _ = super::blob_form_d1e::call_global(tc, global, "eval", &[code_v.into()]);
                    if tc.has_caught() {
                        tc.reset();
                    }
                    return;
                }
                let hv = super::blob_form_d1e::v8_str(scope, &href);
                let fl = v8::Boolean::new(scope, false);
                let tr = v8::Boolean::new(scope, true);
                let _ = super::blob_form_d1e::call_global(
                    scope,
                    global,
                    "__diting_locNav",
                    &[hv.into(), fl.into(), tr.into()],
                );
                return;
            }
            // Delegate `<a href>` (including `javascript:` URLs) to the wrapped
            // `_postClickActivation` so CSP `'unsafe-hashes'`, TrustedTypes,
            // `target="_blank"`, and `rel="opener"` semantics stay intact.
            let pk = orig_post_click_priv(scope);
            if let Some(orig_fn) = global
                .get_private(scope, pk)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = orig_fn.call(scope, global.into(), &[act_el.into()]);
            }
        }
        ActKind::Summary => {
            if el_tag_upper(scope, act_el) == "DETAILS" {
                let cur_open = super::blob_form_d1e::get_prop(scope, act_el, "open")
                    .is_some_and(|v| v.boolean_value(scope));
                let next_open = v8::Boolean::new(scope, !cur_open);
                super::blob_form_d1e::set_prop(scope, act_el, "open", next_open.into());
            } else {
                let _ = super::blob_form_d1e::call_global(
                    scope,
                    global,
                    "__summaryActivation",
                    &[act_el.into()],
                );
            }
        }
        ActKind::Label => {
            const INTERACTIVE_SEL: &str = "a[href],audio[controls],button,details,embed,iframe,img[usemap],input:not([type=hidden]),label,select,textarea,video[controls]";
            let sel_v = super::blob_form_d1e::v8_str(scope, INTERACTIVE_SEL);
            let mut cur: Option<Local<v8::Object>> = Some(orig_target);
            let mut blocked = false;
            for _ in 0..256 {
                let Some(n) = cur else {
                    break;
                };
                if n.strict_equals(act_el.into()) {
                    break;
                }
                if super::blob_form_d1e::get_prop(scope, n, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    == Some(1)
                    && is_html_el(scope, n)
                    && super::blob_form_d1e::call_method(scope, n, "matches", &[sel_v.into()])
                        .is_some_and(|v| v.boolean_value(scope))
                {
                    blocked = true;
                    break;
                }
                cur = super::blob_form_d1e::get_prop(scope, n, "parentNode")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            }
            if !blocked {
                if let Some(ctrl) = super::blob_form_d1e::get_prop(scope, act_el, "control")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if !ctrl.strict_equals(orig_target.into()) && !el_is_disabled(scope, ctrl) {
                        let _ = super::blob_form_d1e::call_method(scope, ctrl, "click", &[]);
                    }
                }
            }
        }
    }
}

pub(super) fn act_post_click(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
    tok_v: Local<'_, v8::Value>,
) -> Option<bool> {
    let Ok(tok) = Local::<v8::Object>::try_from(tok_v) else {
        return None;
    };
    let dp = super::blob_form_d1e::get_prop(scope, ev, "defaultPrevented")
        .is_some_and(|v| v.boolean_value(scope));
    let act_el = super::blob_form_d1e::get_prop(scope, tok, "actEl")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let kind_s = super::blob_form_d1e::get_prop(scope, tok, "kind")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let kind = ActKind::from_str(&kind_s)?;
    let orig_target = super::blob_form_d1e::get_prop(scope, tok, "target")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or(act_el);
    if let Some(flip) =
        super::blob_form_d1e::get_prop(scope, tok, "flip").filter(|v| v.boolean_value(scope))
    {
        if dp {
            if let Ok(fo) = Local::<v8::Object>::try_from(flip) {
                if super::blob_form_d1e::get_prop(scope, fo, "disabledPre")
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    if let (Some(ops), Some(nid)) = (
                        super::domcore_node_d2::ops_obj(scope, global),
                        super::blob_form_d1e::get_prop(scope, act_el, "_nid"),
                    ) {
                        let oc = super::blob_form_d1e::get_prop(scope, fo, "oldChecked")
                            .is_some_and(|v| v.boolean_value(scope));
                        let bv = v8::Boolean::new(scope, oc);
                        let _ = super::blob_form_d1e::call_method(
                            scope,
                            ops,
                            "op_set_live_checked",
                            &[nid, bv.into()],
                        );
                    }
                    return None;
                }
            }
            let _ =
                super::blob_form_d1e::call_global(scope, global, "_cancelPreClickFlip", &[flip]);
            return None;
        }
        // Only commit checkbox/radio if element is still checkbox/radio (not morphed to submit).
        if matches!(
            classify_activation_el(scope, act_el),
            Some(ActKind::Checkbox | ActKind::Radio)
        ) {
            let _ =
                super::blob_form_d1e::call_global(scope, global, "_commitPreClickFlip", &[flip]);
            if let Ok(fo) = Local::<v8::Object>::try_from(flip) {
                let el_checked = super::blob_form_d1e::get_prop(scope, act_el, "checked")
                    .is_some_and(|v| v.boolean_value(scope));
                let old_checked = super::blob_form_d1e::get_prop(scope, fo, "oldChecked")
                    .is_some_and(|v| v.boolean_value(scope));
                if el_checked != old_checked {
                    let dp2 = super::blob_form_d1e::get_prop(scope, ev, "defaultPrevented")
                        .is_some_and(|v| v.boolean_value(scope));
                    return Some(!dp2);
                }
            }
        }
        return None;
    }
    if dp {
        return None;
    }
    run_single_activation_behavior(scope, global, act_el, kind, orig_target);
    None
}

pub(super) unsafe extern "C" fn cb_post_click_activation_v2(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    if let Some((act_el, kind)) = find_single_activation_target(scope, target, true, true) {
        if !matches!(kind, ActKind::Checkbox | ActKind::Radio) {
            run_single_activation_behavior(scope, global, act_el, kind, target);
        }
    }
}

pub(super) fn install_click_activation_override(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(orig) = super::blob_form_d1e::get_prop(scope, global, "_postClickActivation")
        .filter(|v| v.is_function())
    {
        let priv_k = orig_post_click_priv(scope);
        let _ = global.set_private(scope, priv_k, orig);
        if let Some(f) = make_native_fn(
            scope,
            cb_post_click_activation_v2,
            "_postClickActivation",
            1,
            None,
        ) {
            let pk = v8::String::new(scope, "_postClickActivation").unwrap();
            let _ = global.define_own_property(
                scope,
                pk.into(),
                f.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }
}
