//! Built-in core WebIDL registry (Segment 0 of `diting_runtime::webidl`).
//!
//! Declares `DOMRectReadOnly`, `DOMRect`, `DOMPointReadOnly`, `DOMPoint`, and
//! `DOMException` as pure `'static` [`WebIdlRegistry`] metadata — replacing
//! the legacy pilot `native/{declare,geometry,exceptions}.rs`.

use crate::webidl::{
    CtorKind, IfaceDesc, IfaceFlags, MemberDesc, MemberHandler, MemberKey, SlotDefault, SlotDesc,
    SlotVal, WebIdlRegistry, attr_flags,
};
use v8::{FunctionCallbackArguments, Local, ReturnValue};

pub(crate) const BRAND_RECT_RO: u16 = 0x0D10;
pub(crate) const BRAND_RECT: u16 = 0x0D11;
pub(crate) const BRAND_POINT_RO: u16 = 0x0D20;
pub(crate) const BRAND_POINT: u16 = 0x0D21;
pub(crate) const BRAND_DOM_EXCEPTION: u16 = 0x0E01;
pub(crate) const BRAND_QUOTA_EXCEEDED: u16 = 0x0E02;

fn fmin(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.min(b)
    }
}

fn fmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else {
        a.max(b)
    }
}

fn dom_exception_code_of(name: &str) -> i32 {
    match name {
        "IndexSizeError" => 1,
        "HierarchyRequestError" => 3,
        "WrongDocumentError" => 4,
        "InvalidCharacterError" => 5,
        "NoModificationAllowedError" => 7,
        "NotFoundError" => 8,
        "NotSupportedError" => 9,
        "InUseAttributeError" => 10,
        "InvalidStateError" => 11,
        "SyntaxError" => 12,
        "InvalidModificationError" => 13,
        "NamespaceError" => 14,
        "InvalidAccessError" => 15,
        "TypeMismatchError" => 17,
        "SecurityError" => 18,
        "NetworkError" => 19,
        "AbortError" => 20,
        "URLMismatchError" => 21,
        "QuotaExceededError" => 22,
        "TimeoutError" => 23,
        "InvalidNodeTypeError" => 24,
        "DataCloneError" => 25,
        _ => 0,
    }
}

const RECT_SLOTS: &[SlotDesc] = &[
    SlotDesc {
        name: "x",
        default: SlotDefault::Num(0.0),
    },
    SlotDesc {
        name: "y",
        default: SlotDefault::Num(0.0),
    },
    SlotDesc {
        name: "width",
        default: SlotDefault::Num(0.0),
    },
    SlotDesc {
        name: "height",
        default: SlotDefault::Num(0.0),
    },
];

const POINT_SLOTS: &[SlotDesc] = &[
    SlotDesc {
        name: "x",
        default: SlotDefault::Num(0.0),
    },
    SlotDesc {
        name: "y",
        default: SlotDefault::Num(0.0),
    },
    SlotDesc {
        name: "z",
        default: SlotDefault::Num(0.0),
    },
    SlotDesc {
        name: "w",
        default: SlotDefault::Num(1.0),
    },
];

const DOM_EXCEPTION_SLOTS: &[SlotDesc] = &[
    SlotDesc {
        name: "message",
        default: SlotDefault::Str(""),
    },
    SlotDesc {
        name: "name",
        default: SlotDefault::Str("Error"),
    },
];

const fn m_slot(iface_id: u16, name: &'static str, slot_idx: u8, writable: bool) -> MemberDesc {
    MemberDesc {
        iface_id,
        key: MemberKey::Str(name),
        attrs: attr_flags::NONE,
        arity: 0,
        handler: MemberHandler::ValueSlot { slot_idx, writable },
    }
}

const fn m_derived(iface_id: u16, name: &'static str, f: fn(&[SlotVal]) -> SlotVal) -> MemberDesc {
    MemberDesc {
        iface_id,
        key: MemberKey::Str(name),
        attrs: attr_flags::NONE,
        arity: 0,
        handler: MemberHandler::DerivedSlot(f),
    }
}

const fn m_to_json(iface_id: u16) -> MemberDesc {
    MemberDesc {
        iface_id,
        key: MemberKey::Str("toJSON"),
        attrs: attr_flags::NONE,
        arity: 0,
        handler: MemberHandler::ToJson,
    }
}

const fn m_factory(
    iface_id: u16,
    name: &'static str,
    dict_name: &'static str,
    dict_slots: &'static [SlotDesc],
) -> MemberDesc {
    MemberDesc {
        iface_id,
        key: MemberKey::Str(name),
        attrs: attr_flags::NONE,
        arity: 0,
        handler: MemberHandler::StaticFactory {
            dict_name,
            dict_slots,
        },
    }
}

fn quota_parse_opt_double(
    scope: &mut v8::PinScope<'_, '_>,
    opts: Local<v8::Object>,
    key: &str,
) -> Option<Option<f64>> {
    let k = v8::String::new(scope, key).unwrap();
    let v = opts.get(scope, k.into())?;
    if v.is_null_or_undefined() {
        return Some(None);
    }
    if v.is_symbol() {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to construct 'QuotaExceededError': Cannot convert a Symbol value to a number",
        );
        return None;
    }
    let n = v.number_value(scope)?;
    if !n.is_finite() {
        crate::webidl::core::convert::throw_type_error(
            scope,
            &format!(
                "Failed to construct 'QuotaExceededError': The provided double value for '{key}' is non-finite."
            ),
        );
        return None;
    }
    if n < 0.0 {
        let msg = v8::String::new(
            scope,
            &format!("Failed to construct 'QuotaExceededError': '{key}' must be non-negative."),
        )
        .unwrap();
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
        return None;
    }
    Some(Some(n))
}

fn quota_exceeded_ctor<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    args: &FunctionCallbackArguments<'s>,
    iface: &'static IfaceDesc,
    _rv: &mut ReturnValue<'s, v8::Value>,
) {
    let msg_arg = args.get(0);
    let msg_str = if msg_arg.is_undefined() {
        String::new()
    } else if msg_arg.is_symbol() {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to construct 'QuotaExceededError': Cannot convert a Symbol value to a string",
        );
        return;
    } else {
        let Some(s) = msg_arg.to_string(scope) else {
            return;
        };
        s.to_rust_string_lossy(scope)
    };
    let mut quota_opt: Option<f64> = None;
    let mut req_opt: Option<f64> = None;
    let opts_arg = args.get(1);
    if !opts_arg.is_null_or_undefined() {
        let Ok(opts) = Local::<v8::Object>::try_from(opts_arg) else {
            crate::webidl::core::convert::throw_type_error(
                scope,
                "Failed to construct 'QuotaExceededError': The provided value is not of type 'QuotaExceededErrorOptions'.",
            );
            return;
        };
        let Some(q) = quota_parse_opt_double(scope, opts, "quota") else {
            return;
        };
        let Some(r) = quota_parse_opt_double(scope, opts, "requested") else {
            return;
        };
        if let (Some(qv), Some(rv_n)) = (q, r)
            && rv_n < qv
        {
            let msg = v8::String::new(
                    scope,
                    "Failed to construct 'QuotaExceededError': 'requested' must be greater than or equal to 'quota'.",
                )
                .unwrap();
            let err = v8::Exception::range_error(scope, msg);
            scope.throw_exception(err);
            return;
        }
        quota_opt = q;
        req_opt = r;
    }
    let this = args.this();
    let brand_v = v8::Integer::new(scope, i32::from(iface.brand_id));
    let msg_v = v8::String::new(scope, &msg_str).unwrap();
    let name_v = v8::String::new(scope, "QuotaExceededError").unwrap();
    let q_v: Local<v8::Value> = match quota_opt {
        Some(n) => v8::Number::new(scope, n).into(),
        None => v8::null(scope).into(),
    };
    let r_v: Local<v8::Value> = match req_opt {
        Some(n) => v8::Number::new(scope, n).into(),
        None => v8::null(scope).into(),
    };
    this.set_internal_field(0, brand_v.into());
    this.set_internal_field(1, msg_v.into());
    this.set_internal_field(2, name_v.into());
    this.set_internal_field(3, q_v.into());
    this.set_internal_field(4, r_v.into());
}

fn quota_slot_get<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    this: Local<'s, v8::Object>,
    idx: usize,
    rv: &mut ReturnValue<'s, v8::Value>,
) {
    let val = this
        .get_internal_field(scope, idx)
        .and_then(|d| Local::<v8::Value>::try_from(d).ok())
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
}

fn quota_get<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    this: Local<'s, v8::Object>,
    _iface: &'static IfaceDesc,
    _member: &'static MemberDesc,
    rv: &mut ReturnValue<'s, v8::Value>,
) {
    quota_slot_get(scope, this, 3, rv);
}

fn requested_get<'s, 'i>(
    scope: &mut v8::PinScope<'s, 'i>,
    this: Local<'s, v8::Object>,
    _iface: &'static IfaceDesc,
    _member: &'static MemberDesc,
    rv: &mut ReturnValue<'s, v8::Value>,
) {
    quota_slot_get(scope, this, 4, rv);
}

const fn m_const(iface_id: u16, name: &'static str, val: i32) -> MemberDesc {
    MemberDesc {
        iface_id,
        key: MemberKey::Str(name),
        attrs: attr_flags::CONST,
        arity: 0,
        handler: MemberHandler::ConstI32(val),
    }
}

const MEMBERS: &[MemberDesc] = &[
    // 0..9: DOMRectReadOnly.prototype (exact Chrome 157 order)
    m_slot(0, "x", 0, false),
    m_slot(0, "y", 1, false),
    m_slot(0, "width", 2, false),
    m_slot(0, "height", 3, false),
    m_derived(0, "top", |v| {
        SlotVal::Num(fmin(v[1].num(), v[1].num() + v[3].num()))
    }),
    m_derived(0, "right", |v| {
        SlotVal::Num(fmax(v[0].num(), v[0].num() + v[2].num()))
    }),
    m_derived(0, "bottom", |v| {
        SlotVal::Num(fmax(v[1].num(), v[1].num() + v[3].num()))
    }),
    m_derived(0, "left", |v| {
        SlotVal::Num(fmin(v[0].num(), v[0].num() + v[2].num()))
    }),
    m_to_json(0),
    // 9..10: DOMRectReadOnly statics
    m_factory(0, "fromRect", "DOMRectInit", RECT_SLOTS),
    // 10..14: DOMRect.prototype
    m_slot(1, "x", 0, true),
    m_slot(1, "y", 1, true),
    m_slot(1, "width", 2, true),
    m_slot(1, "height", 3, true),
    // 14..15: DOMRect statics
    m_factory(1, "fromRect", "DOMRectInit", RECT_SLOTS),
    // 15..20: DOMPointReadOnly.prototype
    m_slot(2, "x", 0, false),
    m_slot(2, "y", 1, false),
    m_slot(2, "z", 2, false),
    m_slot(2, "w", 3, false),
    m_to_json(2),
    // 20..21: DOMPointReadOnly statics
    m_factory(2, "fromPoint", "DOMPointInit", POINT_SLOTS),
    // 21..25: DOMPoint.prototype
    m_slot(3, "x", 0, true),
    m_slot(3, "y", 1, true),
    m_slot(3, "z", 2, true),
    m_slot(3, "w", 3, true),
    // 25..26: DOMPoint statics
    m_factory(3, "fromPoint", "DOMPointInit", POINT_SLOTS),
    // 26..54: DOMException.prototype (3 accessors + 25 legacy constants, exact Chrome order)
    m_derived(4, "code", |v| {
        SlotVal::Num(f64::from(dom_exception_code_of(v[1].str())))
    }),
    m_slot(4, "name", 1, false),
    m_slot(4, "message", 0, false),
    m_const(4, "INDEX_SIZE_ERR", 1),
    m_const(4, "DOMSTRING_SIZE_ERR", 2),
    m_const(4, "HIERARCHY_REQUEST_ERR", 3),
    m_const(4, "WRONG_DOCUMENT_ERR", 4),
    m_const(4, "INVALID_CHARACTER_ERR", 5),
    m_const(4, "NO_DATA_ALLOWED_ERR", 6),
    m_const(4, "NO_MODIFICATION_ALLOWED_ERR", 7),
    m_const(4, "NOT_FOUND_ERR", 8),
    m_const(4, "NOT_SUPPORTED_ERR", 9),
    m_const(4, "INUSE_ATTRIBUTE_ERR", 10),
    m_const(4, "INVALID_STATE_ERR", 11),
    m_const(4, "SYNTAX_ERR", 12),
    m_const(4, "INVALID_MODIFICATION_ERR", 13),
    m_const(4, "NAMESPACE_ERR", 14),
    m_const(4, "INVALID_ACCESS_ERR", 15),
    m_const(4, "VALIDATION_ERR", 16),
    m_const(4, "TYPE_MISMATCH_ERR", 17),
    m_const(4, "SECURITY_ERR", 18),
    m_const(4, "NETWORK_ERR", 19),
    m_const(4, "ABORT_ERR", 20),
    m_const(4, "URL_MISMATCH_ERR", 21),
    m_const(4, "QUOTA_EXCEEDED_ERR", 22),
    m_const(4, "TIMEOUT_ERR", 23),
    m_const(4, "INVALID_NODE_TYPE_ERR", 24),
    m_const(4, "DATA_CLONE_ERR", 25),
    // 54..79: DOMException statics (25 legacy constants on constructor)
    m_const(4, "INDEX_SIZE_ERR", 1),
    m_const(4, "DOMSTRING_SIZE_ERR", 2),
    m_const(4, "HIERARCHY_REQUEST_ERR", 3),
    m_const(4, "WRONG_DOCUMENT_ERR", 4),
    m_const(4, "INVALID_CHARACTER_ERR", 5),
    m_const(4, "NO_DATA_ALLOWED_ERR", 6),
    m_const(4, "NO_MODIFICATION_ALLOWED_ERR", 7),
    m_const(4, "NOT_FOUND_ERR", 8),
    m_const(4, "NOT_SUPPORTED_ERR", 9),
    m_const(4, "INUSE_ATTRIBUTE_ERR", 10),
    m_const(4, "INVALID_STATE_ERR", 11),
    m_const(4, "SYNTAX_ERR", 12),
    m_const(4, "INVALID_MODIFICATION_ERR", 13),
    m_const(4, "NAMESPACE_ERR", 14),
    m_const(4, "INVALID_ACCESS_ERR", 15),
    m_const(4, "VALIDATION_ERR", 16),
    m_const(4, "TYPE_MISMATCH_ERR", 17),
    m_const(4, "SECURITY_ERR", 18),
    m_const(4, "NETWORK_ERR", 19),
    m_const(4, "ABORT_ERR", 20),
    m_const(4, "URL_MISMATCH_ERR", 21),
    m_const(4, "QUOTA_EXCEEDED_ERR", 22),
    m_const(4, "TIMEOUT_ERR", 23),
    m_const(4, "INVALID_NODE_TYPE_ERR", 24),
    m_const(4, "DATA_CLONE_ERR", 25),
    // 79..81: QuotaExceededError.prototype
    MemberDesc {
        iface_id: 5,
        key: MemberKey::Str("quota"),
        attrs: attr_flags::NONE,
        arity: 0,
        handler: MemberHandler::NativeGet(quota_get),
    },
    MemberDesc {
        iface_id: 5,
        key: MemberKey::Str("requested"),
        attrs: attr_flags::NONE,
        arity: 0,
        handler: MemberHandler::NativeGet(requested_get),
    },
];

const IFACES: &[IfaceDesc] = &[
    IfaceDesc {
        name: "DOMRectReadOnly",
        brand_id: BRAND_RECT_RO,
        subtree_end: BRAND_RECT,
        parent: None,
        ctor: CtorKind::ValueSlots {
            arity: 0,
            slots: RECT_SLOTS,
        },
        internal_fields: 1 + RECT_SLOTS.len() as u8,
        flags: IfaceFlags::WINDOW_EXPOSED,
        proto_members: (0, 9),
        static_members: (9, 1),
        aliases: &[],
    },
    IfaceDesc {
        name: "DOMRect",
        brand_id: BRAND_RECT,
        subtree_end: BRAND_RECT,
        parent: Some(0),
        ctor: CtorKind::ValueSlots {
            arity: 0,
            slots: RECT_SLOTS,
        },
        internal_fields: 1 + RECT_SLOTS.len() as u8,
        flags: IfaceFlags::WINDOW_EXPOSED,
        proto_members: (10, 4),
        static_members: (14, 1),
        aliases: &[],
    },
    IfaceDesc {
        name: "DOMPointReadOnly",
        brand_id: BRAND_POINT_RO,
        subtree_end: BRAND_POINT,
        parent: None,
        ctor: CtorKind::ValueSlots {
            arity: 0,
            slots: POINT_SLOTS,
        },
        internal_fields: 1 + POINT_SLOTS.len() as u8,
        flags: IfaceFlags::WINDOW_EXPOSED,
        proto_members: (15, 5),
        static_members: (20, 1),
        aliases: &[],
    },
    IfaceDesc {
        name: "DOMPoint",
        brand_id: BRAND_POINT,
        subtree_end: BRAND_POINT,
        parent: Some(2),
        ctor: CtorKind::ValueSlots {
            arity: 0,
            slots: POINT_SLOTS,
        },
        internal_fields: 1 + POINT_SLOTS.len() as u8,
        flags: IfaceFlags::WINDOW_EXPOSED,
        proto_members: (21, 4),
        static_members: (25, 1),
        aliases: &[],
    },
    IfaceDesc {
        name: "DOMException",
        brand_id: BRAND_DOM_EXCEPTION,
        subtree_end: BRAND_QUOTA_EXCEEDED,
        parent: None,
        ctor: CtorKind::ValueSlots {
            arity: 0,
            slots: DOM_EXCEPTION_SLOTS,
        },
        // Must stay != `DOM_PACKED_FIELD_COUNT` (3), which is exclusively
        // reserved for 48-bit aligned-pointer DOM node wrappers (`dom_wrapper.rs`).
        internal_fields: 4,
        flags: IfaceFlags::WINDOW_EXPOSED.union(IfaceFlags::ERROR_LIKE),
        proto_members: (26, 28),
        static_members: (54, 25),
        aliases: &[],
    },
    IfaceDesc {
        name: "QuotaExceededError",
        brand_id: BRAND_QUOTA_EXCEEDED,
        subtree_end: BRAND_QUOTA_EXCEEDED,
        parent: Some(4),
        ctor: CtorKind::Custom {
            arity: 0,
            func: quota_exceeded_ctor,
        },
        internal_fields: 5,
        flags: IfaceFlags::WINDOW_EXPOSED,
        proto_members: (79, 2),
        static_members: (0, 0),
        aliases: &[],
    },
];

pub(crate) static REGISTRY: WebIdlRegistry = WebIdlRegistry {
    ifaces: IFACES,
    members: MEMBERS,
    window_order: &[],
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webidl::core::install::{
        RESERVED_PACKED_FIELD_COUNTS, is_reserved_packed_field_count, safe_non_packed_field_count,
    };

    #[test]
    fn no_non_dom_interface_collides_with_reserved_packed_field_counts() {
        for (i, &(name_a, count_a)) in RESERVED_PACKED_FIELD_COUNTS.iter().enumerate() {
            assert!(
                is_reserved_packed_field_count(count_a),
                "{name_a} ({count_a}) must be marked reserved"
            );
            for &(name_b, count_b) in &RESERVED_PACKED_FIELD_COUNTS[i + 1..] {
                assert_ne!(
                    count_a, count_b,
                    "{name_a} and {name_b} must have distinct internal-field counts"
                );
            }
        }
        assert!(is_reserved_packed_field_count(
            crate::webidl::canvas::canvas2d_raster::C2D_PACKED_FIELD_COUNT
        ));
        assert!(is_reserved_packed_field_count(
            crate::dom_wrapper::HC_PACKED_FIELD_COUNT
        ));
        assert_eq!(
            crate::webidl::canvas::canvas2d_raster::C2D_PACKED_FIELD_COUNT,
            6
        );
        assert_eq!(crate::dom_wrapper::HC_PACKED_FIELD_COUNT, 8);
        assert_eq!(safe_non_packed_field_count(1), 1);
        assert_eq!(safe_non_packed_field_count(2), 2);
        assert_eq!(safe_non_packed_field_count(3), 4);
        assert_eq!(safe_non_packed_field_count(4), 4);
        assert_eq!(safe_non_packed_field_count(5), 5);
        assert_eq!(safe_non_packed_field_count(6), 9);
        assert_eq!(safe_non_packed_field_count(7), 9);
        assert_eq!(safe_non_packed_field_count(8), 9);
        assert_eq!(safe_non_packed_field_count(9), 9);

        assert!(
            !is_reserved_packed_field_count(crate::native::matrix_conv::NFIELDS),
            "DOMMatrix NFIELDS ({}) must not collide with reserved packed field counts",
            crate::native::matrix_conv::NFIELDS
        );
        for (name, internal_fields) in IFACES.iter().map(|i| (i.name, i.internal_fields)).chain(
            crate::webapi::tables_gen::REGISTRY
                .ifaces
                .iter()
                .map(|i| (i.name, i.internal_fields)),
        ) {
            let count = usize::from(internal_fields.max(1));
            for &(reserved_name, reserved_count) in &RESERVED_PACKED_FIELD_COUNTS {
                assert_ne!(
                    count, reserved_count,
                    "interface '{name}' must not use {reserved_name} ({reserved_count})"
                );
            }
        }
    }
}
