//! Static WebIDL dictionary specs, conversions, and PointerEvent spherical math
//! for the UIEvent family (Phase C3c-2).

use super::convert::{dom_string, fail};
use super::value_families::is_instance_of_global;
use v8::Local;

#[derive(Clone, Copy)]
pub(crate) enum UiConv {
    Bool,
    Long,
    Ulong,
    Short,
    Ushort,
    Dtrunc,
    Double,
    Float,
    DomString,
    InputType,
    DomStringN,
    Window,
    EventTarget,
    InputDeviceCapabilities,
    DataTransferN,
}

#[derive(Clone, Copy)]
pub(crate) enum UiDefault {
    Bool(bool),
    Int(i32),
    Float(f64),
    EmptyStr,
    Null,
    Undef,
}

#[derive(Clone, Copy)]
pub(crate) struct UiField {
    pub name: &'static str,
    pub conv: UiConv,
    pub default: UiDefault,
}

#[derive(Clone, Copy)]
pub(crate) struct UiDict {
    pub dict_name: &'static str,
    /// Members MUST be in lexicographic WebIDL order.
    pub fields: &'static [UiField],
}

pub(crate) const DICT_UI: UiDict = UiDict {
    dict_name: "UIEventInit",
    fields: &[
        UiField {
            name: "detail",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "sourceCapabilities",
            conv: UiConv::InputDeviceCapabilities,
            default: UiDefault::Null,
        },
        UiField {
            name: "view",
            conv: UiConv::Window,
            default: UiDefault::Null,
        },
        UiField {
            name: "which",
            conv: UiConv::Ulong,
            default: UiDefault::Int(0),
        },
    ],
};

pub(crate) const DICT_MOD: UiDict = UiDict {
    dict_name: "EventModifierInit",
    fields: &[
        UiField {
            name: "altKey",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "ctrlKey",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "metaKey",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "modifierAltGraph",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "modifierCapsLock",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "modifierFn",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "modifierFnLock",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "modifierHyper",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "modifierNumLock",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "modifierOS",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "modifierScrollLock",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "modifierSuper",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "modifierSymbol",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "modifierSymbolLock",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "shiftKey",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
    ],
};

pub(crate) const DICT_MOUSE: UiDict = UiDict {
    dict_name: "MouseEventInit",
    fields: &[
        UiField {
            name: "button",
            conv: UiConv::Short,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "buttons",
            conv: UiConv::Ushort,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "clientX",
            conv: UiConv::Dtrunc,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "clientY",
            conv: UiConv::Dtrunc,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "movementX",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "movementY",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "relatedTarget",
            conv: UiConv::EventTarget,
            default: UiDefault::Null,
        },
        UiField {
            name: "screenX",
            conv: UiConv::Dtrunc,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "screenY",
            conv: UiConv::Dtrunc,
            default: UiDefault::Int(0),
        },
    ],
};

pub(crate) const DICT_MOUSEP: UiDict = UiDict {
    dict_name: "MouseEventInit",
    fields: &[
        UiField {
            name: "button",
            conv: UiConv::Short,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "buttons",
            conv: UiConv::Ushort,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "clientX",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "clientY",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "movementX",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "movementY",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "relatedTarget",
            conv: UiConv::EventTarget,
            default: UiDefault::Null,
        },
        UiField {
            name: "screenX",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "screenY",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
        },
    ],
};

pub(crate) const DICT_WHEEL: UiDict = UiDict {
    dict_name: "WheelEventInit",
    fields: &[
        UiField {
            name: "deltaMode",
            conv: UiConv::Ulong,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "deltaX",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "deltaY",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "deltaZ",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "momentum",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
    ],
};

pub(crate) const DICT_KEY: UiDict = UiDict {
    dict_name: "KeyboardEventInit",
    fields: &[
        UiField {
            name: "charCode",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "code",
            conv: UiConv::DomString,
            default: UiDefault::EmptyStr,
        },
        UiField {
            name: "isComposing",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "key",
            conv: UiConv::DomString,
            default: UiDefault::EmptyStr,
        },
        UiField {
            name: "keyCode",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "location",
            conv: UiConv::Ulong,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "repeat",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
    ],
};

pub(crate) const DICT_INPUT: UiDict = UiDict {
    dict_name: "InputEventInit",
    fields: &[
        UiField {
            name: "data",
            conv: UiConv::DomStringN,
            default: UiDefault::Null,
        },
        UiField {
            name: "dataTransfer",
            conv: UiConv::DataTransferN,
            default: UiDefault::Null,
        },
        UiField {
            name: "inputType",
            conv: UiConv::InputType,
            default: UiDefault::EmptyStr,
        },
        UiField {
            name: "isComposing",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
    ],
};

pub(crate) const DICT_FOCUS: UiDict = UiDict {
    dict_name: "FocusEventInit",
    fields: &[UiField {
        name: "relatedTarget",
        conv: UiConv::EventTarget,
        default: UiDefault::Null,
    }],
};

pub(crate) const DICT_COMP: UiDict = UiDict {
    dict_name: "CompositionEventInit",
    fields: &[UiField {
        name: "data",
        conv: UiConv::DomString,
        default: UiDefault::EmptyStr,
    }],
};

pub(crate) const DICT_POINTER: UiDict = UiDict {
    dict_name: "PointerEventInit",
    fields: &[
        UiField {
            name: "altitudeAngle",
            conv: UiConv::Double,
            default: UiDefault::Undef,
        },
        UiField {
            name: "azimuthAngle",
            conv: UiConv::Double,
            default: UiDefault::Undef,
        },
        UiField {
            name: "height",
            conv: UiConv::Double,
            default: UiDefault::Float(1.0),
        },
        UiField {
            name: "isPrimary",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
        },
        UiField {
            name: "persistentDeviceId",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "pointerId",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "pointerType",
            conv: UiConv::DomString,
            default: UiDefault::EmptyStr,
        },
        UiField {
            name: "pressure",
            conv: UiConv::Float,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "tangentialPressure",
            conv: UiConv::Float,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "tiltX",
            conv: UiConv::Long,
            default: UiDefault::Undef,
        },
        UiField {
            name: "tiltY",
            conv: UiConv::Long,
            default: UiDefault::Undef,
        },
        UiField {
            name: "twist",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
        },
        UiField {
            name: "width",
            conv: UiConv::Double,
            default: UiDefault::Float(1.0),
        },
    ],
};

pub(crate) const CLS_NAMES: &[&str] = &[
    "UIEvent",
    "MouseEvent",
    "WheelEvent",
    "KeyboardEvent",
    "InputEvent",
    "FocusEvent",
    "CompositionEvent",
    "PointerEvent",
];

pub(crate) fn chain_for(cls_id: usize) -> &'static [&'static UiDict] {
    match cls_id {
        0 => &[&DICT_UI],
        1 => &[&DICT_UI, &DICT_MOD, &DICT_MOUSE],
        2 => &[&DICT_UI, &DICT_MOD, &DICT_MOUSE, &DICT_WHEEL],
        3 => &[&DICT_UI, &DICT_MOD, &DICT_KEY],
        4 => &[&DICT_UI, &DICT_INPUT],
        5 => &[&DICT_UI, &DICT_FOCUS],
        6 => &[&DICT_UI, &DICT_COMP],
        7 => &[&DICT_UI, &DICT_MOD, &DICT_MOUSEP, &DICT_POINTER],
        _ => &[],
    }
}

/// 0 = ui, 1 = mouse, 2 = key
pub(crate) fn kind_for(cls_id: usize) -> i32 {
    match cls_id {
        1 | 2 | 7 => 1,
        3 => 2,
        _ => 0,
    }
}

const INPUT_TYPES: &[&str] = &[
    "insertText",
    "insertReplacementText",
    "insertLineBreak",
    "insertParagraph",
    "insertOrderedList",
    "insertUnorderedList",
    "insertHorizontalRule",
    "insertFromYank",
    "insertFromDrop",
    "insertFromPaste",
    "insertFromPasteAsQuotation",
    "insertTranspose",
    "insertCompositionText",
    "insertLink",
    "deleteWordBackward",
    "deleteWordForward",
    "deleteSoftLineBackward",
    "deleteSoftLineForward",
    "deleteEntireSoftLine",
    "deleteHardLineBackward",
    "deleteHardLineForward",
    "deleteByDrag",
    "deleteByCut",
    "deleteContent",
    "deleteContentBackward",
    "deleteContentForward",
    "historyUndo",
    "historyRedo",
    "formatBold",
    "formatItalic",
    "formatUnderline",
    "formatStrikeThrough",
    "formatSuperscript",
    "formatSubscript",
    "formatJustifyFull",
    "formatJustifyCenter",
    "formatJustifyRight",
    "formatJustifyLeft",
    "formatIndent",
    "formatOutdent",
    "formatRemove",
    "formatSetBlockTextDirection",
    "formatSetInlineTextDirection",
    "formatBackColor",
    "formatFontColor",
    "formatFontName",
];

pub(crate) fn wrap_int(n: f64, bits: u32, signed: bool) -> f64 {
    if !n.is_finite() {
        return 0.0;
    }
    let m = (1u64 << bits) as f64;
    let t = ((n.trunc() % m) + m) % m;
    if signed && t >= m / 2.0 {
        t - m
    } else {
        t
    }
}

fn num_or_throw(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, pre: &str) -> Option<f64> {
    if v.is_symbol() {
        fail(
            scope,
            "Cannot convert a Symbol value to a number",
            Some(pre),
        );
        return None;
    }
    v.number_value(scope)
}

pub(crate) fn default_to_js<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    d: UiDefault,
) -> Local<'s, v8::Value> {
    match d {
        UiDefault::Bool(b) => v8::Boolean::new(scope, b).into(),
        UiDefault::Int(i) => v8::Integer::new(scope, i).into(),
        UiDefault::Float(f) => v8::Number::new(scope, f).into(),
        UiDefault::EmptyStr => v8::String::new(scope, "").unwrap().into(),
        UiDefault::Null => v8::null(scope).into(),
        UiDefault::Undef => v8::undefined(scope).into(),
    }
}

pub(crate) fn conv_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    pre: &str,
) -> Option<Local<'s, v8::Value>> {
    if v.is_null_or_undefined() {
        return Some(v8::null(scope).into());
    }
    let global = scope.get_current_context().global(scope);
    if v.strict_equals(global.into()) {
        return Some(v);
    }
    if let Ok(o) = Local::<v8::Object>::try_from(v) {
        let wk = v8::String::new(scope, "window").unwrap();
        if let Some(w) = o.get(scope, wk.into()) {
            if w.strict_equals(v) {
                return Some(v);
            }
        }
    }
    fail(scope, "Failed to convert value to 'Window'.", Some(pre));
    None
}

pub(crate) fn conv_event_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    pre: &str,
) -> Option<Local<'s, v8::Value>> {
    if v.is_null_or_undefined() {
        return Some(v8::null(scope).into());
    }
    let global = scope.get_current_context().global(scope);
    if v.strict_equals(global.into()) || is_instance_of_global(scope, global, v, "EventTarget") {
        return Some(v);
    }
    fail(
        scope,
        "Failed to convert value to 'EventTarget'.",
        Some(pre),
    );
    None
}

pub(crate) fn convert_ui_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    conv: UiConv,
    v: Local<'s, v8::Value>,
    pre: &str,
) -> Option<Local<'s, v8::Value>> {
    match conv {
        UiConv::Bool => Some(v8::Boolean::new(scope, v.boolean_value(scope)).into()),
        UiConv::Long => {
            let n = num_or_throw(scope, v, pre)?;
            Some(v8::Number::new(scope, wrap_int(n, 32, true)).into())
        }
        UiConv::Ulong => {
            let n = num_or_throw(scope, v, pre)?;
            Some(v8::Number::new(scope, wrap_int(n, 32, false)).into())
        }
        UiConv::Short => {
            let n = num_or_throw(scope, v, pre)?;
            Some(v8::Number::new(scope, wrap_int(n, 16, true)).into())
        }
        UiConv::Ushort => {
            let n = num_or_throw(scope, v, pre)?;
            Some(v8::Number::new(scope, wrap_int(n, 16, false)).into())
        }
        UiConv::Dtrunc => {
            let n = num_or_throw(scope, v, pre)?;
            if !n.is_finite() {
                fail(scope, "The provided double value is non-finite.", Some(pre));
                return None;
            }
            let t = n.trunc();
            Some(v8::Number::new(scope, if t == 0.0 { 0.0 } else { t }).into())
        }
        UiConv::Double => {
            let n = num_or_throw(scope, v, pre)?;
            if !n.is_finite() {
                fail(scope, "The provided double value is non-finite.", Some(pre));
                return None;
            }
            Some(v8::Number::new(scope, n).into())
        }
        UiConv::Float => {
            let n = num_or_throw(scope, v, pre)?;
            let f = n as f32 as f64;
            if !n.is_finite() || !f.is_finite() {
                fail(scope, "The provided float value is non-finite.", Some(pre));
                return None;
            }
            Some(v8::Number::new(scope, f).into())
        }
        UiConv::DomString => {
            let s = dom_string(scope, v, pre)?;
            Some(v8::String::new(scope, &s).unwrap().into())
        }
        UiConv::InputType => {
            let s = dom_string(scope, v, pre)?;
            let kept = if INPUT_TYPES.contains(&s.as_str()) {
                s.as_str()
            } else {
                ""
            };
            Some(v8::String::new(scope, kept).unwrap().into())
        }
        UiConv::DomStringN => {
            if v.is_null_or_undefined() {
                Some(v8::null(scope).into())
            } else {
                let s = dom_string(scope, v, pre)?;
                Some(v8::String::new(scope, &s).unwrap().into())
            }
        }
        UiConv::Window => conv_window(scope, v, pre),
        UiConv::EventTarget => conv_event_target(scope, v, pre),
        UiConv::InputDeviceCapabilities => {
            if v.is_null_or_undefined() {
                return Some(v8::null(scope).into());
            }
            let global = scope.get_current_context().global(scope);
            if is_instance_of_global(scope, global, v, "InputDeviceCapabilities") {
                return Some(v);
            }
            fail(
                scope,
                "Failed to convert value to 'InputDeviceCapabilities'.",
                Some(pre),
            );
            None
        }
        UiConv::DataTransferN => {
            if v.is_null_or_undefined() {
                return Some(v8::null(scope).into());
            }
            let global = scope.get_current_context().global(scope);
            if is_instance_of_global(scope, global, v, "DataTransfer") {
                return Some(v);
            }
            fail(
                scope,
                "Failed to convert value to 'DataTransfer'.",
                Some(pre),
            );
            None
        }
    }
}

/// PointerEvent tilt (degrees) -> (altitudeAngle, azimuthAngle) in radians.
/// Matches Chrome's C++ libm arithmetic bit-for-bit.
pub(crate) fn tilt_to_spherical(tx: f64, ty: f64) -> (f64, f64) {
    let rad = std::f64::consts::PI / 180.0;
    let half_pi = std::f64::consts::FRAC_PI_2;
    if tx == 0.0 && ty == 0.0 {
        return (half_pi, 0.0);
    }
    if tx == 0.0 {
        let az = if ty > 0.0 { half_pi } else { 3.0 * half_pi };
        return (half_pi - (ty * rad).abs(), az);
    }
    if ty == 0.0 {
        let az = if tx < 0.0 { std::f64::consts::PI } else { 0.0 };
        return (half_pi - (tx * rad).abs(), az);
    }
    if tx.abs() == 90.0 || ty.abs() == 90.0 {
        return (0.0, 0.0);
    }
    let t_x = (tx * rad).sin() / (tx * rad).cos();
    let t_y = (ty * rad).sin() / (ty * rad).cos();
    let mut az = t_y.atan2(t_x);
    if az < 0.0 {
        az += std::f64::consts::TAU;
    }
    (1.0_f64.atan2((t_x * t_x + t_y * t_y).sqrt()), az)
}

fn js_round(v: f64) -> f64 {
    if v.is_nan() {
        return 0.0;
    }
    if !v.is_finite() {
        return v;
    }
    let f = v.floor();
    let r = if v - f >= 0.5 { f + 1.0 } else { f };
    if r == 0.0 {
        0.0
    } else {
        r
    }
}

/// PointerEvent (altitudeAngle, azimuthAngle) -> (tiltX, tiltY) in integer degrees.
pub(crate) fn spherical_to_tilt(alt: f64, az: f64) -> (f64, f64) {
    let deg = 180.0 / std::f64::consts::PI;
    let tan_alt = alt.tan();
    let fix = |v: f64| -> f64 {
        if v.is_nan() {
            0.0
        } else {
            js_round(v.atan() * deg)
        }
    };
    (fix(az.cos() / tan_alt), fix(az.sin() / tan_alt))
}
