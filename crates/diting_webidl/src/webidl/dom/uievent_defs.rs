//! Static WebIDL dictionary specs, conversions, and PointerEvent spherical math
//! for the UIEvent family (Phase C3c-2).

use crate::webidl::core::convert::{dom_string, fail};
use crate::webidl::core::v8_util::{as_obj, istr};
use crate::webidl::core::value_families::is_instance_of_global;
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

// Packed `v8::Array` slot layout shared across all UIEvent subclasses.
pub(crate) const SLOT_KIND: u32 = 0;
pub(crate) const SLOT_VIEW: u32 = 1;
pub(crate) const SLOT_DETAIL: u32 = 2;
pub(crate) const SLOT_SOURCE_CAPS: u32 = 3;
pub(crate) const SLOT_WHICH: u32 = 4;
pub(crate) const SLOT_OFF_X: u32 = 5;
pub(crate) const SLOT_OFF_Y: u32 = 6;
pub(crate) const SLOT_LAZY_OFF_NID: u32 = 7;
pub(crate) const SLOT_MOD_BITS: u32 = 8;
pub(crate) const SLOT_RELATED_TARGET: u32 = 9;

// MouseEvent slots (cls 1, 2, 7)
pub(crate) const SLOT_MOUSE_BUTTON: u32 = 10;
pub(crate) const SLOT_MOUSE_BUTTONS: u32 = 11;
pub(crate) const SLOT_MOUSE_CLIENT_X: u32 = 12;
pub(crate) const SLOT_MOUSE_CLIENT_Y: u32 = 13;
pub(crate) const SLOT_MOUSE_MOVEMENT_X: u32 = 14;
pub(crate) const SLOT_MOUSE_MOVEMENT_Y: u32 = 15;
pub(crate) const SLOT_MOUSE_SCREEN_X: u32 = 16;
pub(crate) const SLOT_MOUSE_SCREEN_Y: u32 = 17;

// WheelEvent slots (cls 2)
pub(crate) const SLOT_WHEEL_DELTA_MODE: u32 = 18;
pub(crate) const SLOT_WHEEL_DELTA_X: u32 = 19;
pub(crate) const SLOT_WHEEL_DELTA_Y: u32 = 20;
pub(crate) const SLOT_WHEEL_DELTA_Z: u32 = 21;
pub(crate) const SLOT_WHEEL_MOMENTUM: u32 = 22;

// PointerEvent slots (cls 7)
pub(crate) const SLOT_PTR_ALT_ANGLE: u32 = 18;
pub(crate) const SLOT_PTR_AZ_ANGLE: u32 = 19;
pub(crate) const SLOT_PTR_HEIGHT: u32 = 20;
pub(crate) const SLOT_PTR_IS_PRIMARY: u32 = 21;
pub(crate) const SLOT_PTR_PERSIST_DEV_ID: u32 = 22;
pub(crate) const SLOT_PTR_ID: u32 = 23;
pub(crate) const SLOT_PTR_TYPE: u32 = 24;
pub(crate) const SLOT_PTR_PRESSURE: u32 = 25;
pub(crate) const SLOT_PTR_TANG_PRESSURE: u32 = 26;
pub(crate) const SLOT_PTR_TILT_X: u32 = 27;
pub(crate) const SLOT_PTR_TILT_Y: u32 = 28;
pub(crate) const SLOT_PTR_TWIST: u32 = 29;
pub(crate) const SLOT_PTR_WIDTH: u32 = 30;

// KeyboardEvent slots (cls 3)
pub(crate) const SLOT_KEY_CHAR_CODE: u32 = 10;
pub(crate) const SLOT_KEY_CODE: u32 = 11;
pub(crate) const SLOT_KEY_IS_COMPOSING: u32 = 12;
pub(crate) const SLOT_KEY_KEY: u32 = 13;
pub(crate) const SLOT_KEY_KEY_CODE: u32 = 14;
pub(crate) const SLOT_KEY_LOCATION: u32 = 15;
pub(crate) const SLOT_KEY_REPEAT: u32 = 16;

// InputEvent slots (cls 4)
pub(crate) const SLOT_INPUT_DATA: u32 = 10;
pub(crate) const SLOT_INPUT_DATA_TRANSFER: u32 = 11;
pub(crate) const SLOT_INPUT_TYPE: u32 = 12;
pub(crate) const SLOT_INPUT_IS_COMPOSING: u32 = 13;

// CompositionEvent slots (cls 6)
pub(crate) const SLOT_COMP_DATA: u32 = 10;

// Modifier bit indices stored in SLOT_MOD_BITS (u32 bitmask, tag = MOD_TAG_BASE + bit).
pub(crate) const MOD_TAG_BASE: i32 = 100;
pub(crate) const MOD_ALT: u32 = 0;
pub(crate) const MOD_CTRL: u32 = 1;
pub(crate) const MOD_META: u32 = 2;
pub(crate) const MOD_ALT_GRAPH: u32 = 3;
pub(crate) const MOD_CAPS_LOCK: u32 = 4;
pub(crate) const MOD_FN: u32 = 5;
pub(crate) const MOD_FN_LOCK: u32 = 6;
pub(crate) const MOD_HYPER: u32 = 7;
pub(crate) const MOD_NUM_LOCK: u32 = 8;
pub(crate) const MOD_OS: u32 = 9;
pub(crate) const MOD_SCROLL_LOCK: u32 = 10;
pub(crate) const MOD_SUPER: u32 = 11;
pub(crate) const MOD_SYMBOL: u32 = 12;
pub(crate) const MOD_SYMBOL_LOCK: u32 = 13;
pub(crate) const MOD_SHIFT: u32 = 14;

/// Number of packed array slots for each UIEvent class ID (`0..=7`).
pub(crate) fn slot_len_for(cls_id: usize) -> usize {
    match cls_id {
        0 => 8,  // UIEvent
        1 => 18, // MouseEvent
        2 => 23, // WheelEvent
        3 => 17, // KeyboardEvent
        4 => 14, // InputEvent
        5 => 10, // FocusEvent
        6 => 11, // CompositionEvent
        7 => 31, // PointerEvent
        _ => 8,
    }
}

/// Target storage inside the packed UIEvent `v8::Array`.
#[derive(Clone, Copy)]
pub(crate) enum UiTarget {
    Slot(u32),
    ModBit(u32),
}

#[derive(Clone, Copy)]
pub(crate) struct UiField {
    pub name: &'static str,
    pub conv: UiConv,
    pub default: UiDefault,
    pub target: UiTarget,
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
            target: UiTarget::Slot(SLOT_DETAIL),
        },
        UiField {
            name: "sourceCapabilities",
            conv: UiConv::InputDeviceCapabilities,
            default: UiDefault::Null,
            target: UiTarget::Slot(SLOT_SOURCE_CAPS),
        },
        UiField {
            name: "view",
            conv: UiConv::Window,
            default: UiDefault::Null,
            target: UiTarget::Slot(SLOT_VIEW),
        },
        UiField {
            name: "which",
            conv: UiConv::Ulong,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_WHICH),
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
            target: UiTarget::ModBit(MOD_ALT),
        },
        UiField {
            name: "ctrlKey",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_CTRL),
        },
        UiField {
            name: "metaKey",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_META),
        },
        UiField {
            name: "modifierAltGraph",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_ALT_GRAPH),
        },
        UiField {
            name: "modifierCapsLock",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_CAPS_LOCK),
        },
        UiField {
            name: "modifierFn",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_FN),
        },
        UiField {
            name: "modifierFnLock",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_FN_LOCK),
        },
        UiField {
            name: "modifierHyper",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_HYPER),
        },
        UiField {
            name: "modifierNumLock",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_NUM_LOCK),
        },
        UiField {
            name: "modifierOS",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_OS),
        },
        UiField {
            name: "modifierScrollLock",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_SCROLL_LOCK),
        },
        UiField {
            name: "modifierSuper",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_SUPER),
        },
        UiField {
            name: "modifierSymbol",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_SYMBOL),
        },
        UiField {
            name: "modifierSymbolLock",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_SYMBOL_LOCK),
        },
        UiField {
            name: "shiftKey",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::ModBit(MOD_SHIFT),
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
            target: UiTarget::Slot(SLOT_MOUSE_BUTTON),
        },
        UiField {
            name: "buttons",
            conv: UiConv::Ushort,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_BUTTONS),
        },
        UiField {
            name: "clientX",
            conv: UiConv::Dtrunc,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_CLIENT_X),
        },
        UiField {
            name: "clientY",
            conv: UiConv::Dtrunc,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_CLIENT_Y),
        },
        UiField {
            name: "movementX",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_MOVEMENT_X),
        },
        UiField {
            name: "movementY",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_MOVEMENT_Y),
        },
        UiField {
            name: "relatedTarget",
            conv: UiConv::EventTarget,
            default: UiDefault::Null,
            target: UiTarget::Slot(SLOT_RELATED_TARGET),
        },
        UiField {
            name: "screenX",
            conv: UiConv::Dtrunc,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_SCREEN_X),
        },
        UiField {
            name: "screenY",
            conv: UiConv::Dtrunc,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_SCREEN_Y),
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
            target: UiTarget::Slot(SLOT_MOUSE_BUTTON),
        },
        UiField {
            name: "buttons",
            conv: UiConv::Ushort,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_BUTTONS),
        },
        UiField {
            name: "clientX",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_CLIENT_X),
        },
        UiField {
            name: "clientY",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_CLIENT_Y),
        },
        UiField {
            name: "movementX",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_MOVEMENT_X),
        },
        UiField {
            name: "movementY",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_MOVEMENT_Y),
        },
        UiField {
            name: "relatedTarget",
            conv: UiConv::EventTarget,
            default: UiDefault::Null,
            target: UiTarget::Slot(SLOT_RELATED_TARGET),
        },
        UiField {
            name: "screenX",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_SCREEN_X),
        },
        UiField {
            name: "screenY",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_MOUSE_SCREEN_Y),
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
            target: UiTarget::Slot(SLOT_WHEEL_DELTA_MODE),
        },
        UiField {
            name: "deltaX",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_WHEEL_DELTA_X),
        },
        UiField {
            name: "deltaY",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_WHEEL_DELTA_Y),
        },
        UiField {
            name: "deltaZ",
            conv: UiConv::Double,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_WHEEL_DELTA_Z),
        },
        UiField {
            name: "momentum",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::Slot(SLOT_WHEEL_MOMENTUM),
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
            target: UiTarget::Slot(SLOT_KEY_CHAR_CODE),
        },
        UiField {
            name: "code",
            conv: UiConv::DomString,
            default: UiDefault::EmptyStr,
            target: UiTarget::Slot(SLOT_KEY_CODE),
        },
        UiField {
            name: "isComposing",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::Slot(SLOT_KEY_IS_COMPOSING),
        },
        UiField {
            name: "key",
            conv: UiConv::DomString,
            default: UiDefault::EmptyStr,
            target: UiTarget::Slot(SLOT_KEY_KEY),
        },
        UiField {
            name: "keyCode",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_KEY_KEY_CODE),
        },
        UiField {
            name: "location",
            conv: UiConv::Ulong,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_KEY_LOCATION),
        },
        UiField {
            name: "repeat",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::Slot(SLOT_KEY_REPEAT),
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
            target: UiTarget::Slot(SLOT_INPUT_DATA),
        },
        UiField {
            name: "dataTransfer",
            conv: UiConv::DataTransferN,
            default: UiDefault::Null,
            target: UiTarget::Slot(SLOT_INPUT_DATA_TRANSFER),
        },
        UiField {
            name: "inputType",
            conv: UiConv::InputType,
            default: UiDefault::EmptyStr,
            target: UiTarget::Slot(SLOT_INPUT_TYPE),
        },
        UiField {
            name: "isComposing",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::Slot(SLOT_INPUT_IS_COMPOSING),
        },
    ],
};

pub(crate) const DICT_FOCUS: UiDict = UiDict {
    dict_name: "FocusEventInit",
    fields: &[UiField {
        name: "relatedTarget",
        conv: UiConv::EventTarget,
        default: UiDefault::Null,
        target: UiTarget::Slot(SLOT_RELATED_TARGET),
    }],
};

pub(crate) const DICT_COMP: UiDict = UiDict {
    dict_name: "CompositionEventInit",
    fields: &[UiField {
        name: "data",
        conv: UiConv::DomString,
        default: UiDefault::EmptyStr,
        target: UiTarget::Slot(SLOT_COMP_DATA),
    }],
};

pub(crate) const DICT_POINTER: UiDict = UiDict {
    dict_name: "PointerEventInit",
    fields: &[
        UiField {
            name: "altitudeAngle",
            conv: UiConv::Double,
            default: UiDefault::Undef,
            target: UiTarget::Slot(SLOT_PTR_ALT_ANGLE),
        },
        UiField {
            name: "azimuthAngle",
            conv: UiConv::Double,
            default: UiDefault::Undef,
            target: UiTarget::Slot(SLOT_PTR_AZ_ANGLE),
        },
        UiField {
            name: "height",
            conv: UiConv::Double,
            default: UiDefault::Float(1.0),
            target: UiTarget::Slot(SLOT_PTR_HEIGHT),
        },
        UiField {
            name: "isPrimary",
            conv: UiConv::Bool,
            default: UiDefault::Bool(false),
            target: UiTarget::Slot(SLOT_PTR_IS_PRIMARY),
        },
        UiField {
            name: "persistentDeviceId",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_PTR_PERSIST_DEV_ID),
        },
        UiField {
            name: "pointerId",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_PTR_ID),
        },
        UiField {
            name: "pointerType",
            conv: UiConv::DomString,
            default: UiDefault::EmptyStr,
            target: UiTarget::Slot(SLOT_PTR_TYPE),
        },
        UiField {
            name: "pressure",
            conv: UiConv::Float,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_PTR_PRESSURE),
        },
        UiField {
            name: "tangentialPressure",
            conv: UiConv::Float,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_PTR_TANG_PRESSURE),
        },
        UiField {
            name: "tiltX",
            conv: UiConv::Long,
            default: UiDefault::Undef,
            target: UiTarget::Slot(SLOT_PTR_TILT_X),
        },
        UiField {
            name: "tiltY",
            conv: UiConv::Long,
            default: UiDefault::Undef,
            target: UiTarget::Slot(SLOT_PTR_TILT_Y),
        },
        UiField {
            name: "twist",
            conv: UiConv::Long,
            default: UiDefault::Int(0),
            target: UiTarget::Slot(SLOT_PTR_TWIST),
        },
        UiField {
            name: "width",
            conv: UiConv::Double,
            default: UiDefault::Float(1.0),
            target: UiTarget::Slot(SLOT_PTR_WIDTH),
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

#[rustfmt::skip]
const INPUT_TYPES: &[&str] = &[
    "insertText", "insertReplacementText", "insertLineBreak", "insertParagraph",
    "insertOrderedList", "insertUnorderedList", "insertHorizontalRule", "insertFromYank",
    "insertFromDrop", "insertFromPaste", "insertFromPasteAsQuotation", "insertTranspose",
    "insertCompositionText", "insertLink", "deleteWordBackward", "deleteWordForward",
    "deleteSoftLineBackward", "deleteSoftLineForward", "deleteEntireSoftLine",
    "deleteHardLineBackward", "deleteHardLineForward", "deleteByDrag", "deleteByCut",
    "deleteContent", "deleteContentBackward", "deleteContentForward", "historyUndo",
    "historyRedo", "formatBold", "formatItalic", "formatUnderline", "formatStrikeThrough",
    "formatSuperscript", "formatSubscript", "formatJustifyFull", "formatJustifyCenter",
    "formatJustifyRight", "formatJustifyLeft", "formatIndent", "formatOutdent", "formatRemove",
    "formatSetBlockTextDirection", "formatSetInlineTextDirection", "formatBackColor",
    "formatFontColor", "formatFontName",
];

pub(crate) fn wrap_int(n: f64, bits: u32, signed: bool) -> f64 {
    if !n.is_finite() {
        return 0.0;
    }
    let m = (1u64 << bits) as f64;
    let t = ((n.trunc() % m) + m) % m;
    if signed && t >= m / 2.0 { t - m } else { t }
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
    if let Some(o) = as_obj(v) {
        let wk = istr(scope, b"window");
        if let Some(w) = o.get(scope, wk.into())
            && w.strict_equals(v)
        {
            return Some(v);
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

use crate::webidl::core::v8_helpers::js_round;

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
