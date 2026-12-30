//! Native `v8::cppgc` (Oilpan) backing structs, WebIDL dictionary specs,
//! pure-Rust value conversions, and PointerEvent spherical math for the
//! UIEvent family (`UIEvent`, `MouseEvent`, `WheelEvent`, `KeyboardEvent`,
//! `InputEvent`, `FocusEvent`, `CompositionEvent`, `PointerEvent`).
//!
//! Zero V8 JS `Array` allocations: all primitive numbers, booleans, modifier
//! bitmasks, and lazy offsets live natively inside [`UiEventCppObj`] on V8's
//! unified `CppHeap`, while optional JS object/string references use
//! [`TracedSlot`] (`v8::TracedReference`) for cycle-safe unified GC tracing.

use std::cell::Cell;
use std::ffi::CStr;

use diting_runtime::vm::cppgc_bridge::TracedSlot;
use v8::Local;

use crate::webidl::core::convert::{dom_string, fail};
use crate::webidl::core::v8_helpers::js_round;
use crate::webidl::core::v8_util::{as_obj, istr};
use crate::webidl::core::value_families::is_instance_of_global;

// ---------------------------------------------------------------------------
// Class IDs & modifier bit constants
// ---------------------------------------------------------------------------

pub(crate) const CLS_UI: usize = 0;
pub(crate) const CLS_MOUSE: usize = 1;
pub(crate) const CLS_WHEEL: usize = 2;
pub(crate) const CLS_KEY: usize = 3;
pub(crate) const CLS_INPUT: usize = 4;
pub(crate) const CLS_FOCUS: usize = 5;
pub(crate) const CLS_COMP: usize = 6;
pub(crate) const CLS_POINTER: usize = 7;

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

// Modifier bit indices stored in `UiEventCppObj.mod_bits: Cell<u32>`.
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

/// 0 = ui, 1 = mouse (MouseEvent/WheelEvent/PointerEvent), 2 = key (KeyboardEvent)
#[inline]
pub(crate) const fn kind_for(cls_id: usize) -> u8 {
    match cls_id {
        CLS_MOUSE | CLS_WHEEL | CLS_POINTER => 1,
        CLS_KEY => 2,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Native CppHeap structs (`UiEventCppObj`)
// ---------------------------------------------------------------------------

pub(crate) struct MouseData {
    pub(crate) button: Cell<i16>,
    pub(crate) buttons: Cell<u16>,
    pub(crate) client_x: Cell<f64>,
    pub(crate) client_y: Cell<f64>,
    pub(crate) screen_x: Cell<f64>,
    pub(crate) screen_y: Cell<f64>,
    pub(crate) movement_x: Cell<i32>,
    pub(crate) movement_y: Cell<i32>,
}

impl Default for MouseData {
    #[inline]
    fn default() -> Self {
        Self {
            button: Cell::new(0),
            buttons: Cell::new(0),
            client_x: Cell::new(0.0),
            client_y: Cell::new(0.0),
            screen_x: Cell::new(0.0),
            screen_y: Cell::new(0.0),
            movement_x: Cell::new(0),
            movement_y: Cell::new(0),
        }
    }
}

pub(crate) struct WheelData {
    pub(crate) mouse: MouseData,
    pub(crate) delta_mode: Cell<u32>,
    pub(crate) delta_x: Cell<f64>,
    pub(crate) delta_y: Cell<f64>,
    pub(crate) delta_z: Cell<f64>,
    pub(crate) momentum: Cell<bool>,
}

impl Default for WheelData {
    #[inline]
    fn default() -> Self {
        Self {
            mouse: MouseData::default(),
            delta_mode: Cell::new(0),
            delta_x: Cell::new(0.0),
            delta_y: Cell::new(0.0),
            delta_z: Cell::new(0.0),
            momentum: Cell::new(false),
        }
    }
}

pub(crate) struct PointerData {
    pub(crate) mouse: MouseData,
    pub(crate) pointer_id: Cell<i32>,
    pub(crate) width: Cell<f64>,
    pub(crate) height: Cell<f64>,
    pub(crate) pressure: Cell<f64>,
    pub(crate) tilt_x: Cell<i32>,
    pub(crate) tilt_y: Cell<i32>,
    pub(crate) azimuth_angle: Cell<f64>,
    pub(crate) altitude_angle: Cell<f64>,
    pub(crate) tangential_pressure: Cell<f64>,
    pub(crate) twist: Cell<i32>,
    pub(crate) persistent_device_id: Cell<i32>,
    pub(crate) is_primary: Cell<bool>,
    pub(crate) pointer_type: TracedSlot<v8::Value>,
}

impl Default for PointerData {
    #[inline]
    fn default() -> Self {
        Self {
            mouse: MouseData::default(),
            pointer_id: Cell::new(0),
            width: Cell::new(1.0),
            height: Cell::new(1.0),
            pressure: Cell::new(0.0),
            tilt_x: Cell::new(0),
            tilt_y: Cell::new(0),
            azimuth_angle: Cell::new(0.0),
            altitude_angle: Cell::new(std::f64::consts::FRAC_PI_2),
            tangential_pressure: Cell::new(0.0),
            twist: Cell::new(0),
            persistent_device_id: Cell::new(0),
            is_primary: Cell::new(false),
            pointer_type: TracedSlot::empty(),
        }
    }
}

pub(crate) struct KeyboardData {
    pub(crate) key: TracedSlot<v8::Value>,
    pub(crate) code: TracedSlot<v8::Value>,
    pub(crate) location: Cell<u32>,
    pub(crate) char_code: Cell<i32>,
    pub(crate) key_code: Cell<i32>,
    pub(crate) repeat: Cell<bool>,
    pub(crate) is_composing: Cell<bool>,
}

impl Default for KeyboardData {
    #[inline]
    fn default() -> Self {
        Self {
            key: TracedSlot::empty(),
            code: TracedSlot::empty(),
            location: Cell::new(0),
            char_code: Cell::new(0),
            key_code: Cell::new(0),
            repeat: Cell::new(false),
            is_composing: Cell::new(false),
        }
    }
}

pub(crate) struct InputData {
    pub(crate) data: TracedSlot<v8::Value>,
    pub(crate) data_transfer: TracedSlot<v8::Value>,
    pub(crate) input_type: TracedSlot<v8::Value>,
    pub(crate) is_composing: Cell<bool>,
}

impl Default for InputData {
    #[inline]
    fn default() -> Self {
        Self {
            data: TracedSlot::empty(),
            data_transfer: TracedSlot::empty(),
            input_type: TracedSlot::empty(),
            is_composing: Cell::new(false),
        }
    }
}

pub(crate) struct CompositionData {
    pub(crate) data: TracedSlot<v8::Value>,
}

impl Default for CompositionData {
    #[inline]
    fn default() -> Self {
        Self {
            data: TracedSlot::empty(),
        }
    }
}

/// Subclass-specific payload for [`UiEventCppObj`]. The enum variant is fixed
/// at construction so `TracedSlot` addresses never move during concurrent
/// Oilpan marking.
pub(crate) enum UiEventExtra {
    Ui,
    Mouse(MouseData),
    Wheel(WheelData),
    Keyboard(KeyboardData),
    Input(InputData),
    Focus,
    Composition(CompositionData),
    Pointer(PointerData),
}

/// Garbage-collected Oilpan (`v8::cppgc`) backing object for `UIEvent` and all
/// 7 native subclasses, linked from `EventCppObj.ui` via `MemberSlot`.
pub(crate) struct UiEventCppObj {
    pub(crate) cls_id: u8,
    pub(crate) kind: u8,
    pub(crate) detail: Cell<i32>,
    pub(crate) mod_bits: Cell<u32>,
    pub(crate) lazy_off_nid: Cell<i32>,
    pub(crate) has_off: Cell<bool>,
    pub(crate) off_x: Cell<f64>,
    pub(crate) off_y: Cell<f64>,
    pub(crate) view: TracedSlot<v8::Value>,
    pub(crate) source_caps: TracedSlot<v8::Value>,
    pub(crate) related_target: TracedSlot<v8::Value>,
    pub(crate) extra: UiEventExtra,
}

// SAFETY: Every `TracedSlot` is visited in `trace`; `extra`'s variant is
// immutable after construction so all `TracedSlot` addresses stay pinned.
unsafe impl v8::cppgc::GarbageCollected for UiEventCppObj {
    fn trace(&self, visitor: &mut v8::cppgc::Visitor) {
        visitor.trace(&self.view);
        visitor.trace(&self.source_caps);
        visitor.trace(&self.related_target);
        match &self.extra {
            UiEventExtra::Pointer(p) => visitor.trace(&p.pointer_type),
            UiEventExtra::Keyboard(k) => {
                visitor.trace(&k.key);
                visitor.trace(&k.code);
            }
            UiEventExtra::Input(i) => {
                visitor.trace(&i.data);
                visitor.trace(&i.data_transfer);
                visitor.trace(&i.input_type);
            }
            UiEventExtra::Composition(c) => visitor.trace(&c.data),
            UiEventExtra::Ui
            | UiEventExtra::Mouse(_)
            | UiEventExtra::Wheel(_)
            | UiEventExtra::Focus => {}
        }
    }

    fn get_name(&self) -> &'static CStr {
        c"DitingUiEvent"
    }
}

impl UiEventCppObj {
    /// Construct default native state for UIEvent class `cls_id` (`0..=7`) with
    /// zero V8 heap allocations.
    #[inline]
    pub(crate) fn new_default(cls_id: usize) -> Self {
        let extra = match cls_id {
            CLS_MOUSE => UiEventExtra::Mouse(MouseData::default()),
            CLS_WHEEL => UiEventExtra::Wheel(WheelData::default()),
            CLS_KEY => UiEventExtra::Keyboard(KeyboardData::default()),
            CLS_INPUT => UiEventExtra::Input(InputData::default()),
            CLS_FOCUS => UiEventExtra::Focus,
            CLS_COMP => UiEventExtra::Composition(CompositionData::default()),
            CLS_POINTER => UiEventExtra::Pointer(PointerData::default()),
            _ => UiEventExtra::Ui,
        };
        Self {
            cls_id: cls_id as u8,
            kind: kind_for(cls_id),
            detail: Cell::new(0),
            mod_bits: Cell::new(0),
            lazy_off_nid: Cell::new(-1),
            has_off: Cell::new(false),
            off_x: Cell::new(0.0),
            off_y: Cell::new(0.0),
            view: TracedSlot::empty(),
            source_caps: TracedSlot::empty(),
            related_target: TracedSlot::empty(),
            extra,
        }
    }

    #[inline]
    pub(crate) fn is_mouse(&self) -> bool {
        self.kind == 1
    }

    #[inline]
    pub(crate) fn is_keyboard(&self) -> bool {
        self.kind == 2
    }

    #[inline]
    pub(crate) fn is_focus(&self) -> bool {
        self.cls_id as usize == CLS_FOCUS
    }

    #[inline]
    pub(crate) fn is_composition(&self) -> bool {
        self.cls_id as usize == CLS_COMP
    }

    #[inline]
    pub(crate) fn has_related_target(&self) -> bool {
        self.is_mouse() || self.is_focus()
    }

    #[inline]
    pub(crate) fn mouse_data(&self) -> Option<&MouseData> {
        match &self.extra {
            UiEventExtra::Mouse(m) => Some(m),
            UiEventExtra::Wheel(w) => Some(&w.mouse),
            UiEventExtra::Pointer(p) => Some(&p.mouse),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn wheel_data(&self) -> Option<&WheelData> {
        match &self.extra {
            UiEventExtra::Wheel(w) => Some(w),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn pointer_data(&self) -> Option<&PointerData> {
        match &self.extra {
            UiEventExtra::Pointer(p) => Some(p),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn keyboard_data(&self) -> Option<&KeyboardData> {
        match &self.extra {
            UiEventExtra::Keyboard(k) => Some(k),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn input_data(&self) -> Option<&InputData> {
        match &self.extra {
            UiEventExtra::Input(i) => Some(i),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn comp_data(&self) -> Option<&CompositionData> {
        match &self.extra {
            UiEventExtra::Composition(c) => Some(c),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn which_i32(&self) -> i32 {
        match &self.extra {
            UiEventExtra::Mouse(m) => i32::from(m.button.get()) + 1,
            UiEventExtra::Wheel(w) => i32::from(w.mouse.button.get()) + 1,
            UiEventExtra::Pointer(p) => i32::from(p.mouse.button.get()) + 1,
            UiEventExtra::Keyboard(k) => k.key_code.get(),
            _ => 0,
        }
    }

    #[inline]
    pub(crate) fn mod_bit(&self, bit: u32) -> bool {
        (self.mod_bits.get() & (1u32 << bit)) != 0
    }

    #[inline]
    pub(crate) fn set_offset(&self, x: f64, y: f64) {
        self.off_x.set(x);
        self.off_y.set(y);
        self.has_off.set(true);
    }

    #[inline]
    pub(crate) fn clear_offset(&self) {
        self.has_off.set(false);
    }
}

// ---------------------------------------------------------------------------
// Getter tags for slow-path callback `cb_uievent_slot_getter`
// ---------------------------------------------------------------------------

// Base UIEvent (any UiEventCppObj)
pub(crate) const G_UI_VIEW: i32 = 0;
pub(crate) const G_UI_DETAIL: i32 = 1;
pub(crate) const G_UI_SOURCE_CAPS: i32 = 2;

// MouseEvent (requires `is_mouse()`)
pub(crate) const G_MOUSE_SCREEN_X: i32 = 10;
pub(crate) const G_MOUSE_SCREEN_Y: i32 = 11;
pub(crate) const G_MOUSE_CLIENT_X: i32 = 12;
pub(crate) const G_MOUSE_CLIENT_Y: i32 = 13;
pub(crate) const G_MOUSE_BUTTON: i32 = 14;
pub(crate) const G_MOUSE_BUTTONS: i32 = 15;
pub(crate) const G_MOUSE_RELATED_TARGET: i32 = 16;
pub(crate) const G_MOUSE_MOVEMENT_X: i32 = 17;
pub(crate) const G_MOUSE_MOVEMENT_Y: i32 = 18;
pub(crate) const G_MOUSE_CTRL: i32 = 19;
pub(crate) const G_MOUSE_SHIFT: i32 = 20;
pub(crate) const G_MOUSE_ALT: i32 = 21;
pub(crate) const G_MOUSE_META: i32 = 22;

// WheelEvent (requires `is_wheel()`)
pub(crate) const G_WHEEL_DELTA_X: i32 = 30;
pub(crate) const G_WHEEL_DELTA_Y: i32 = 31;
pub(crate) const G_WHEEL_DELTA_Z: i32 = 32;
pub(crate) const G_WHEEL_DELTA_MODE: i32 = 33;
pub(crate) const G_WHEEL_MOMENTUM: i32 = 34;

// KeyboardEvent (requires `is_keyboard()`)
pub(crate) const G_KEY_KEY: i32 = 40;
pub(crate) const G_KEY_CODE: i32 = 41;
pub(crate) const G_KEY_LOCATION: i32 = 42;
pub(crate) const G_KEY_REPEAT: i32 = 43;
pub(crate) const G_KEY_IS_COMPOSING: i32 = 44;
pub(crate) const G_KEY_CHAR_CODE: i32 = 45;
pub(crate) const G_KEY_KEY_CODE: i32 = 46;
pub(crate) const G_KEY_CTRL: i32 = 47;
pub(crate) const G_KEY_SHIFT: i32 = 48;
pub(crate) const G_KEY_ALT: i32 = 49;
pub(crate) const G_KEY_META: i32 = 50;

// InputEvent (requires `is_input()`)
pub(crate) const G_INPUT_DATA: i32 = 60;
pub(crate) const G_INPUT_IS_COMPOSING: i32 = 61;
pub(crate) const G_INPUT_TYPE: i32 = 62;
pub(crate) const G_INPUT_DATA_TRANSFER: i32 = 63;

// FocusEvent (requires `is_focus()`)
pub(crate) const G_FOCUS_RELATED_TARGET: i32 = 70;

// CompositionEvent (requires `is_composition()`)
pub(crate) const G_COMP_DATA: i32 = 80;

// PointerEvent (requires `is_pointer()`)
pub(crate) const G_PTR_ID: i32 = 90;
pub(crate) const G_PTR_WIDTH: i32 = 91;
pub(crate) const G_PTR_HEIGHT: i32 = 92;
pub(crate) const G_PTR_PRESSURE: i32 = 93;
pub(crate) const G_PTR_TILT_X: i32 = 94;
pub(crate) const G_PTR_TILT_Y: i32 = 95;
pub(crate) const G_PTR_AZ_ANGLE: i32 = 96;
pub(crate) const G_PTR_ALT_ANGLE: i32 = 97;
pub(crate) const G_PTR_TANG_PRESSURE: i32 = 98;
pub(crate) const G_PTR_TWIST: i32 = 99;
pub(crate) const G_PTR_TYPE: i32 = 100;
pub(crate) const G_PTR_IS_PRIMARY: i32 = 101;
pub(crate) const G_PTR_PERSIST_DEV_ID: i32 = 102;

// ---------------------------------------------------------------------------
// Dictionary field descriptors (exact WebIDL lexicographic member order)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum UiFieldId {
    // UIEventInit
    Detail,
    SourceCapabilities,
    View,
    Which,
    // EventModifierInit
    ModBit(u32),
    // MouseEventInit (Mouse/Wheel = Dtrunc coords, Pointer = Double coords)
    MouseButton,
    MouseButtons,
    MouseClientX { trunc: bool },
    MouseClientY { trunc: bool },
    MouseMovementX,
    MouseMovementY,
    RelatedTarget,
    MouseScreenX { trunc: bool },
    MouseScreenY { trunc: bool },
    // WheelEventInit
    WheelDeltaMode,
    WheelDeltaX,
    WheelDeltaY,
    WheelDeltaZ,
    WheelMomentum,
    // KeyboardEventInit
    KeyCharCode,
    KeyCodeStr,
    KeyIsComposing,
    KeyKey,
    KeyKeyCode,
    KeyLocation,
    KeyRepeat,
    // InputEventInit
    InputData,
    InputDataTransfer,
    InputType,
    InputIsComposing,
    // CompositionEventInit
    CompData,
    // PointerEventInit
    PtrAltAngle,
    PtrAzAngle,
    PtrHeight,
    PtrIsPrimary,
    PtrPersistDevId,
    PtrId,
    PtrType,
    PtrPressure,
    PtrTangPressure,
    PtrTiltX,
    PtrTiltY,
    PtrTwist,
    PtrWidth,
}

#[derive(Clone, Copy)]
pub(crate) struct UiField {
    pub name: &'static [u8],
    pub id: UiFieldId,
}

#[derive(Clone, Copy)]
pub(crate) struct UiDict {
    pub dict_name: &'static str,
    /// Members MUST stay in lexicographic WebIDL order.
    pub fields: &'static [UiField],
}

pub(crate) const DICT_UI: UiDict = UiDict {
    dict_name: "UIEventInit",
    fields: &[
        UiField {
            name: b"detail",
            id: UiFieldId::Detail,
        },
        UiField {
            name: b"sourceCapabilities",
            id: UiFieldId::SourceCapabilities,
        },
        UiField {
            name: b"view",
            id: UiFieldId::View,
        },
        UiField {
            name: b"which",
            id: UiFieldId::Which,
        },
    ],
};

pub(crate) const DICT_MOD: UiDict = UiDict {
    dict_name: "EventModifierInit",
    fields: &[
        UiField {
            name: b"altKey",
            id: UiFieldId::ModBit(MOD_ALT),
        },
        UiField {
            name: b"ctrlKey",
            id: UiFieldId::ModBit(MOD_CTRL),
        },
        UiField {
            name: b"metaKey",
            id: UiFieldId::ModBit(MOD_META),
        },
        UiField {
            name: b"modifierAltGraph",
            id: UiFieldId::ModBit(MOD_ALT_GRAPH),
        },
        UiField {
            name: b"modifierCapsLock",
            id: UiFieldId::ModBit(MOD_CAPS_LOCK),
        },
        UiField {
            name: b"modifierFn",
            id: UiFieldId::ModBit(MOD_FN),
        },
        UiField {
            name: b"modifierFnLock",
            id: UiFieldId::ModBit(MOD_FN_LOCK),
        },
        UiField {
            name: b"modifierHyper",
            id: UiFieldId::ModBit(MOD_HYPER),
        },
        UiField {
            name: b"modifierNumLock",
            id: UiFieldId::ModBit(MOD_NUM_LOCK),
        },
        UiField {
            name: b"modifierOS",
            id: UiFieldId::ModBit(MOD_OS),
        },
        UiField {
            name: b"modifierScrollLock",
            id: UiFieldId::ModBit(MOD_SCROLL_LOCK),
        },
        UiField {
            name: b"modifierSuper",
            id: UiFieldId::ModBit(MOD_SUPER),
        },
        UiField {
            name: b"modifierSymbol",
            id: UiFieldId::ModBit(MOD_SYMBOL),
        },
        UiField {
            name: b"modifierSymbolLock",
            id: UiFieldId::ModBit(MOD_SYMBOL_LOCK),
        },
        UiField {
            name: b"shiftKey",
            id: UiFieldId::ModBit(MOD_SHIFT),
        },
    ],
};

pub(crate) const DICT_MOUSE: UiDict = UiDict {
    dict_name: "MouseEventInit",
    fields: &[
        UiField {
            name: b"button",
            id: UiFieldId::MouseButton,
        },
        UiField {
            name: b"buttons",
            id: UiFieldId::MouseButtons,
        },
        UiField {
            name: b"clientX",
            id: UiFieldId::MouseClientX { trunc: true },
        },
        UiField {
            name: b"clientY",
            id: UiFieldId::MouseClientY { trunc: true },
        },
        UiField {
            name: b"movementX",
            id: UiFieldId::MouseMovementX,
        },
        UiField {
            name: b"movementY",
            id: UiFieldId::MouseMovementY,
        },
        UiField {
            name: b"relatedTarget",
            id: UiFieldId::RelatedTarget,
        },
        UiField {
            name: b"screenX",
            id: UiFieldId::MouseScreenX { trunc: true },
        },
        UiField {
            name: b"screenY",
            id: UiFieldId::MouseScreenY { trunc: true },
        },
    ],
};

pub(crate) const DICT_MOUSEP: UiDict = UiDict {
    dict_name: "MouseEventInit",
    fields: &[
        UiField {
            name: b"button",
            id: UiFieldId::MouseButton,
        },
        UiField {
            name: b"buttons",
            id: UiFieldId::MouseButtons,
        },
        UiField {
            name: b"clientX",
            id: UiFieldId::MouseClientX { trunc: false },
        },
        UiField {
            name: b"clientY",
            id: UiFieldId::MouseClientY { trunc: false },
        },
        UiField {
            name: b"movementX",
            id: UiFieldId::MouseMovementX,
        },
        UiField {
            name: b"movementY",
            id: UiFieldId::MouseMovementY,
        },
        UiField {
            name: b"relatedTarget",
            id: UiFieldId::RelatedTarget,
        },
        UiField {
            name: b"screenX",
            id: UiFieldId::MouseScreenX { trunc: false },
        },
        UiField {
            name: b"screenY",
            id: UiFieldId::MouseScreenY { trunc: false },
        },
    ],
};

pub(crate) const DICT_WHEEL: UiDict = UiDict {
    dict_name: "WheelEventInit",
    fields: &[
        UiField {
            name: b"deltaMode",
            id: UiFieldId::WheelDeltaMode,
        },
        UiField {
            name: b"deltaX",
            id: UiFieldId::WheelDeltaX,
        },
        UiField {
            name: b"deltaY",
            id: UiFieldId::WheelDeltaY,
        },
        UiField {
            name: b"deltaZ",
            id: UiFieldId::WheelDeltaZ,
        },
        UiField {
            name: b"momentum",
            id: UiFieldId::WheelMomentum,
        },
    ],
};

pub(crate) const DICT_KEY: UiDict = UiDict {
    dict_name: "KeyboardEventInit",
    fields: &[
        UiField {
            name: b"charCode",
            id: UiFieldId::KeyCharCode,
        },
        UiField {
            name: b"code",
            id: UiFieldId::KeyCodeStr,
        },
        UiField {
            name: b"isComposing",
            id: UiFieldId::KeyIsComposing,
        },
        UiField {
            name: b"key",
            id: UiFieldId::KeyKey,
        },
        UiField {
            name: b"keyCode",
            id: UiFieldId::KeyKeyCode,
        },
        UiField {
            name: b"location",
            id: UiFieldId::KeyLocation,
        },
        UiField {
            name: b"repeat",
            id: UiFieldId::KeyRepeat,
        },
    ],
};

pub(crate) const DICT_INPUT: UiDict = UiDict {
    dict_name: "InputEventInit",
    fields: &[
        UiField {
            name: b"data",
            id: UiFieldId::InputData,
        },
        UiField {
            name: b"dataTransfer",
            id: UiFieldId::InputDataTransfer,
        },
        UiField {
            name: b"inputType",
            id: UiFieldId::InputType,
        },
        UiField {
            name: b"isComposing",
            id: UiFieldId::InputIsComposing,
        },
    ],
};

pub(crate) const DICT_FOCUS: UiDict = UiDict {
    dict_name: "FocusEventInit",
    fields: &[UiField {
        name: b"relatedTarget",
        id: UiFieldId::RelatedTarget,
    }],
};

pub(crate) const DICT_COMP: UiDict = UiDict {
    dict_name: "CompositionEventInit",
    fields: &[UiField {
        name: b"data",
        id: UiFieldId::CompData,
    }],
};

pub(crate) const DICT_POINTER: UiDict = UiDict {
    dict_name: "PointerEventInit",
    fields: &[
        UiField {
            name: b"altitudeAngle",
            id: UiFieldId::PtrAltAngle,
        },
        UiField {
            name: b"azimuthAngle",
            id: UiFieldId::PtrAzAngle,
        },
        UiField {
            name: b"height",
            id: UiFieldId::PtrHeight,
        },
        UiField {
            name: b"isPrimary",
            id: UiFieldId::PtrIsPrimary,
        },
        UiField {
            name: b"persistentDeviceId",
            id: UiFieldId::PtrPersistDevId,
        },
        UiField {
            name: b"pointerId",
            id: UiFieldId::PtrId,
        },
        UiField {
            name: b"pointerType",
            id: UiFieldId::PtrType,
        },
        UiField {
            name: b"pressure",
            id: UiFieldId::PtrPressure,
        },
        UiField {
            name: b"tangentialPressure",
            id: UiFieldId::PtrTangPressure,
        },
        UiField {
            name: b"tiltX",
            id: UiFieldId::PtrTiltX,
        },
        UiField {
            name: b"tiltY",
            id: UiFieldId::PtrTiltY,
        },
        UiField {
            name: b"twist",
            id: UiFieldId::PtrTwist,
        },
        UiField {
            name: b"width",
            id: UiFieldId::PtrWidth,
        },
    ],
};

pub(crate) fn chain_for(cls_id: usize) -> &'static [&'static UiDict] {
    match cls_id {
        CLS_UI => &[&DICT_UI],
        CLS_MOUSE => &[&DICT_UI, &DICT_MOD, &DICT_MOUSE],
        CLS_WHEEL => &[&DICT_UI, &DICT_MOD, &DICT_MOUSE, &DICT_WHEEL],
        CLS_KEY => &[&DICT_UI, &DICT_MOD, &DICT_KEY],
        CLS_INPUT => &[&DICT_UI, &DICT_INPUT],
        CLS_FOCUS => &[&DICT_UI, &DICT_FOCUS],
        CLS_COMP => &[&DICT_UI, &DICT_COMP],
        CLS_POINTER => &[&DICT_UI, &DICT_MOD, &DICT_MOUSEP, &DICT_POINTER],
        _ => &[],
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

// ---------------------------------------------------------------------------
// Pure-Rust WebIDL value conversions (zero V8 Number/Boolean boxing)
// ---------------------------------------------------------------------------

#[inline]
pub(crate) fn wrap_int(n: f64, bits: u32, signed: bool) -> f64 {
    if !n.is_finite() {
        return 0.0;
    }
    let m = (1u64 << bits) as f64;
    let t = ((n.trunc() % m) + m) % m;
    if signed && t >= m / 2.0 { t - m } else { t }
}

#[inline]
pub(crate) fn wrap_i32(n: f64) -> i32 {
    wrap_int(n, 32, true) as i32
}

#[inline]
pub(crate) fn wrap_u32(n: f64) -> u32 {
    wrap_int(n, 32, false) as u32
}

#[inline]
pub(crate) fn wrap_i16(n: f64) -> i16 {
    wrap_int(n, 16, true) as i16
}

#[inline]
pub(crate) fn wrap_u16(n: f64) -> u16 {
    wrap_int(n, 16, false) as u16
}

#[inline]
pub(crate) fn num_or_throw(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    pre: &str,
) -> Option<f64> {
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

#[inline]
pub(crate) fn dtrunc_or_throw(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    pre: &str,
) -> Option<f64> {
    let n = num_or_throw(scope, v, pre)?;
    if !n.is_finite() {
        fail(scope, "The provided double value is non-finite.", Some(pre));
        return None;
    }
    let t = n.trunc();
    Some(if t == 0.0 { 0.0 } else { t })
}

#[inline]
pub(crate) fn double_or_throw(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    pre: &str,
) -> Option<f64> {
    let n = num_or_throw(scope, v, pre)?;
    if !n.is_finite() {
        fail(scope, "The provided double value is non-finite.", Some(pre));
        return None;
    }
    Some(n)
}

#[inline]
pub(crate) fn float_or_throw(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    pre: &str,
) -> Option<f64> {
    let n = num_or_throw(scope, v, pre)?;
    let f = n as f32 as f64;
    if !n.is_finite() || !f.is_finite() {
        fail(scope, "The provided float value is non-finite.", Some(pre));
        return None;
    }
    Some(f)
}

/// Fast WebIDL `DOMString` keeping an already-`v8::String` value with zero
/// UTF-8 copy or re-allocation.
#[inline]
pub(crate) fn dom_string_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    pre: &str,
) -> Option<Local<'s, v8::Value>> {
    if v.is_string() {
        return Some(v);
    }
    let s = dom_string(scope, v, pre)?;
    Some(v8::String::new(scope, &s).unwrap().into())
}

pub(crate) fn input_type_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    pre: &str,
) -> Option<Option<Local<'s, v8::Value>>> {
    if let Ok(sv) = Local::<v8::String>::try_from(v) {
        let mut buf = [0u8; 64];
        if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, sv, &mut buf) {
            return Some(INPUT_TYPES.contains(&ascii).then_some(v));
        }
        let s = sv.to_rust_string_lossy(scope);
        return Some(INPUT_TYPES.contains(&s.as_str()).then_some(v));
    }
    let s = dom_string(scope, v, pre)?;
    if INPUT_TYPES.contains(&s.as_str()) {
        Some(Some(v8::String::new(scope, &s).unwrap().into()))
    } else {
        Some(None)
    }
}

pub(crate) fn conv_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    pre: &str,
) -> Option<Option<Local<'s, v8::Value>>> {
    if v.is_null_or_undefined() {
        return Some(None);
    }
    let global = scope.get_current_context().global(scope);
    if v.strict_equals(global.into()) {
        return Some(Some(v));
    }
    if let Some(o) = as_obj(v) {
        let wk = istr(scope, b"window");
        if let Some(w) = o.get(scope, wk.into())
            && w.strict_equals(v)
        {
            return Some(Some(v));
        }
    }
    fail(scope, "Failed to convert value to 'Window'.", Some(pre));
    None
}

pub(crate) fn conv_event_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    pre: &str,
) -> Option<Option<Local<'s, v8::Value>>> {
    if v.is_null_or_undefined() {
        return Some(None);
    }
    let global = scope.get_current_context().global(scope);
    if v.strict_equals(global.into()) || is_instance_of_global(scope, global, v, "EventTarget") {
        return Some(Some(v));
    }
    fail(
        scope,
        "Failed to convert value to 'EventTarget'.",
        Some(pre),
    );
    None
}

pub(crate) fn conv_input_dev_caps<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    pre: &str,
) -> Option<Option<Local<'s, v8::Value>>> {
    if v.is_null_or_undefined() {
        return Some(None);
    }
    let global = scope.get_current_context().global(scope);
    if is_instance_of_global(scope, global, v, "InputDeviceCapabilities") {
        return Some(Some(v));
    }
    fail(
        scope,
        "Failed to convert value to 'InputDeviceCapabilities'.",
        Some(pre),
    );
    None
}

pub(crate) fn conv_data_transfer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    pre: &str,
) -> Option<Option<Local<'s, v8::Value>>> {
    if v.is_null_or_undefined() {
        return Some(None);
    }
    let global = scope.get_current_context().global(scope);
    if is_instance_of_global(scope, global, v, "DataTransfer") {
        return Some(Some(v));
    }
    fail(
        scope,
        "Failed to convert value to 'DataTransfer'.",
        Some(pre),
    );
    None
}

/// Apply one dictionary member read from `init_obj` directly into `ui`.
/// Tracks optional PointerEvent tilt/angle presence so constructor post-pass
/// performs exact WebIDL spherical <-> tilt conversion.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_ui_dict_field<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ui: &UiEventCppObj,
    field: UiFieldId,
    raw: Local<'s, v8::Value>,
    fpre: &str,
    mod_bits: &mut u32,
    ptr_tx: &mut Option<i32>,
    ptr_ty: &mut Option<i32>,
    ptr_alt: &mut Option<f64>,
    ptr_az: &mut Option<f64>,
) -> Option<()> {
    if raw.is_undefined() {
        return Some(());
    }
    match field {
        UiFieldId::Detail => {
            ui.detail.set(wrap_i32(num_or_throw(scope, raw, fpre)?));
        }
        UiFieldId::SourceCapabilities => {
            if let Some(v) = conv_input_dev_caps(scope, raw, fpre)? {
                ui.source_caps.set(scope, Some(v));
            }
        }
        UiFieldId::View => {
            if let Some(v) = conv_window(scope, raw, fpre)? {
                ui.view.set(scope, Some(v));
            }
        }
        UiFieldId::Which => {
            let _ = wrap_u32(num_or_throw(scope, raw, fpre)?);
        }
        UiFieldId::ModBit(bit) => {
            if raw.boolean_value(scope) {
                *mod_bits |= 1u32 << bit;
            }
        }
        UiFieldId::MouseButton => {
            let v = wrap_i16(num_or_throw(scope, raw, fpre)?);
            if let Some(m) = ui.mouse_data() {
                m.button.set(v);
            }
        }
        UiFieldId::MouseButtons => {
            let v = wrap_u16(num_or_throw(scope, raw, fpre)?);
            if let Some(m) = ui.mouse_data() {
                m.buttons.set(v);
            }
        }
        UiFieldId::MouseClientX { trunc } => {
            let v = if trunc {
                dtrunc_or_throw(scope, raw, fpre)?
            } else {
                double_or_throw(scope, raw, fpre)?
            };
            if let Some(m) = ui.mouse_data() {
                m.client_x.set(v);
            }
        }
        UiFieldId::MouseClientY { trunc } => {
            let v = if trunc {
                dtrunc_or_throw(scope, raw, fpre)?
            } else {
                double_or_throw(scope, raw, fpre)?
            };
            if let Some(m) = ui.mouse_data() {
                m.client_y.set(v);
            }
        }
        UiFieldId::MouseMovementX => {
            let v = wrap_i32(num_or_throw(scope, raw, fpre)?);
            if let Some(m) = ui.mouse_data() {
                m.movement_x.set(v);
            }
        }
        UiFieldId::MouseMovementY => {
            let v = wrap_i32(num_or_throw(scope, raw, fpre)?);
            if let Some(m) = ui.mouse_data() {
                m.movement_y.set(v);
            }
        }
        UiFieldId::RelatedTarget => {
            if let Some(v) = conv_event_target(scope, raw, fpre)? {
                ui.related_target.set(scope, Some(v));
            }
        }
        UiFieldId::MouseScreenX { trunc } => {
            let v = if trunc {
                dtrunc_or_throw(scope, raw, fpre)?
            } else {
                double_or_throw(scope, raw, fpre)?
            };
            if let Some(m) = ui.mouse_data() {
                m.screen_x.set(v);
            }
        }
        UiFieldId::MouseScreenY { trunc } => {
            let v = if trunc {
                dtrunc_or_throw(scope, raw, fpre)?
            } else {
                double_or_throw(scope, raw, fpre)?
            };
            if let Some(m) = ui.mouse_data() {
                m.screen_y.set(v);
            }
        }
        UiFieldId::WheelDeltaMode => {
            let v = wrap_u32(num_or_throw(scope, raw, fpre)?);
            if let Some(w) = ui.wheel_data() {
                w.delta_mode.set(v);
            }
        }
        UiFieldId::WheelDeltaX => {
            let v = double_or_throw(scope, raw, fpre)?;
            if let Some(w) = ui.wheel_data() {
                w.delta_x.set(v);
            }
        }
        UiFieldId::WheelDeltaY => {
            let v = double_or_throw(scope, raw, fpre)?;
            if let Some(w) = ui.wheel_data() {
                w.delta_y.set(v);
            }
        }
        UiFieldId::WheelDeltaZ => {
            let v = double_or_throw(scope, raw, fpre)?;
            if let Some(w) = ui.wheel_data() {
                w.delta_z.set(v);
            }
        }
        UiFieldId::WheelMomentum => {
            if let Some(w) = ui.wheel_data() {
                w.momentum.set(raw.boolean_value(scope));
            }
        }
        UiFieldId::KeyCharCode => {
            let v = wrap_i32(num_or_throw(scope, raw, fpre)?);
            if let Some(k) = ui.keyboard_data() {
                k.char_code.set(v);
            }
        }
        UiFieldId::KeyCodeStr => {
            let s = dom_string_val(scope, raw, fpre)?;
            if let Some(k) = ui.keyboard_data() {
                k.code.set(scope, Some(s));
            }
        }
        UiFieldId::KeyIsComposing => {
            if let Some(k) = ui.keyboard_data() {
                k.is_composing.set(raw.boolean_value(scope));
            }
        }
        UiFieldId::KeyKey => {
            let s = dom_string_val(scope, raw, fpre)?;
            if let Some(k) = ui.keyboard_data() {
                k.key.set(scope, Some(s));
            }
        }
        UiFieldId::KeyKeyCode => {
            let v = wrap_i32(num_or_throw(scope, raw, fpre)?);
            if let Some(k) = ui.keyboard_data() {
                k.key_code.set(v);
            }
        }
        UiFieldId::KeyLocation => {
            let v = wrap_u32(num_or_throw(scope, raw, fpre)?);
            if let Some(k) = ui.keyboard_data() {
                k.location.set(v);
            }
        }
        UiFieldId::KeyRepeat => {
            if let Some(k) = ui.keyboard_data() {
                k.repeat.set(raw.boolean_value(scope));
            }
        }
        UiFieldId::InputData => {
            if !raw.is_null() {
                let s = dom_string_val(scope, raw, fpre)?;
                if let Some(i) = ui.input_data() {
                    i.data.set(scope, Some(s));
                }
            }
        }
        UiFieldId::InputDataTransfer => {
            if let Some(v) = conv_data_transfer(scope, raw, fpre)?
                && let Some(i) = ui.input_data()
            {
                i.data_transfer.set(scope, Some(v));
            }
        }
        UiFieldId::InputType => {
            if let Some(s) = input_type_val(scope, raw, fpre)?
                && let Some(i) = ui.input_data()
            {
                i.input_type.set(scope, Some(s));
            }
        }
        UiFieldId::InputIsComposing => {
            if let Some(i) = ui.input_data() {
                i.is_composing.set(raw.boolean_value(scope));
            }
        }
        UiFieldId::CompData => {
            let s = dom_string_val(scope, raw, fpre)?;
            if let Some(c) = ui.comp_data() {
                c.data.set(scope, Some(s));
            }
        }
        UiFieldId::PtrAltAngle => {
            *ptr_alt = Some(double_or_throw(scope, raw, fpre)?);
        }
        UiFieldId::PtrAzAngle => {
            *ptr_az = Some(double_or_throw(scope, raw, fpre)?);
        }
        UiFieldId::PtrHeight => {
            let v = double_or_throw(scope, raw, fpre)?;
            if let Some(p) = ui.pointer_data() {
                p.height.set(v);
            }
        }
        UiFieldId::PtrIsPrimary => {
            if let Some(p) = ui.pointer_data() {
                p.is_primary.set(raw.boolean_value(scope));
            }
        }
        UiFieldId::PtrPersistDevId => {
            let v = wrap_i32(num_or_throw(scope, raw, fpre)?);
            if let Some(p) = ui.pointer_data() {
                p.persistent_device_id.set(v);
            }
        }
        UiFieldId::PtrId => {
            let v = wrap_i32(num_or_throw(scope, raw, fpre)?);
            if let Some(p) = ui.pointer_data() {
                p.pointer_id.set(v);
            }
        }
        UiFieldId::PtrType => {
            let s = dom_string_val(scope, raw, fpre)?;
            if let Some(p) = ui.pointer_data() {
                p.pointer_type.set(scope, Some(s));
            }
        }
        UiFieldId::PtrPressure => {
            let v = float_or_throw(scope, raw, fpre)?;
            if let Some(p) = ui.pointer_data() {
                p.pressure.set(v);
            }
        }
        UiFieldId::PtrTangPressure => {
            let v = float_or_throw(scope, raw, fpre)?;
            if let Some(p) = ui.pointer_data() {
                p.tangential_pressure.set(v);
            }
        }
        UiFieldId::PtrTiltX => {
            *ptr_tx = Some(wrap_i32(num_or_throw(scope, raw, fpre)?));
        }
        UiFieldId::PtrTiltY => {
            *ptr_ty = Some(wrap_i32(num_or_throw(scope, raw, fpre)?));
        }
        UiFieldId::PtrTwist => {
            let v = wrap_i32(num_or_throw(scope, raw, fpre)?);
            if let Some(p) = ui.pointer_data() {
                p.twist.set(v);
            }
        }
        UiFieldId::PtrWidth => {
            let v = double_or_throw(scope, raw, fpre)?;
            if let Some(p) = ui.pointer_data() {
                p.width.set(v);
            }
        }
    }
    Some(())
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
