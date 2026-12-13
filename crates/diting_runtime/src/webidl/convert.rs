//! WebIDL value conversions and Chrome-shaped error construction.
//!
//! Single conversion substrate shared by all native WebIDL interfaces.
//! Every fallible conversion returns `None` with the V8 exception already
//! pending on `scope`, preserving exact Chrome 157 error wording, getter
//! side-effect ordering, and enumerable `message` descriptor shape.

use v8::Local;

/// Build a V8 string for an error message without ever panicking on oversized
/// strings (e.g. a formatted message embedding a 500 MB JS string) or isolate
/// termination.
fn safe_err_v8_str<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    if let Some(v) = v8::String::new(scope, s) {
        return v;
    }
    let mut end = s.len().min(1024);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    v8::String::new(scope, &s[..end]).unwrap_or_else(|| v8::String::empty(scope))
}

/// Throw a Chrome-shaped `TypeError`: constructed with the undecorated
/// `message`, then redefined as an enumerable own property carrying
/// `"<prefix>: <message>"` when `prefix` is provided (matches Blink's
/// `ExceptionState::ThrowTypeError`).
pub fn fail(scope: &mut v8::PinScope<'_, '_>, message: &str, prefix: Option<&str>) {
    let m = safe_err_v8_str(scope, message);
    let e = v8::Exception::type_error(scope, m);
    if let Some(prefix) = prefix {
        if let Ok(obj) = Local::<v8::Object>::try_from(e) {
            let decorated = if prefix.is_empty() {
                message.to_string()
            } else {
                format!("{prefix}: {message}")
            };
            let key = safe_err_v8_str(scope, "message");
            let val = safe_err_v8_str(scope, &decorated);
            obj.define_own_property(scope, key.into(), val.into(), v8::PropertyAttribute::NONE);
        }
    }
    scope.throw_exception(e);
}

/// Throw a plain `TypeError` whose message is already fully formatted
/// (no enumerable redefinition — matches Blink direct `TypeError` throws
/// such as `Illegal invocation` and `Illegal constructor`).
pub fn throw_type_error(scope: &mut v8::PinScope<'_, '_>, message: &str) {
    let m = safe_err_v8_str(scope, message);
    let e = v8::Exception::type_error(scope, m);
    scope.throw_exception(e);
}

pub fn throw_range_error(scope: &mut v8::PinScope<'_, '_>, message: &str) {
    let m = safe_err_v8_str(scope, message);
    let e = v8::Exception::range_error(scope, m);
    scope.throw_exception(e);
}

pub(crate) fn req_iface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'s, v8::Value>,
    iface: &str,
    pre: &str,
    param_idx: u32,
) -> Option<Local<'s, v8::Object>> {
    if v.is_object() && super::value_families::is_instance_of_global(scope, global, v, iface) {
        return Local::<v8::Object>::try_from(v).ok();
    }
    fail(
        scope,
        &format!("parameter {param_idx} is not of type '{iface}'."),
        Some(pre),
    );
    None
}

pub(crate) fn req_node_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'s>,
    pre: &str,
) -> Option<Local<'s, v8::Object>> {
    if !super::value_families::require_args(scope, args.length(), 1, pre) {
        return None;
    }
    req_iface(scope, global, args.get(0), "Node", pre, 1)
}

pub(crate) fn req_node_off_arg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &v8::FunctionCallbackArguments<'s>,
    pre: &str,
) -> Option<(Local<'s, v8::Object>, u32)> {
    if !super::value_families::require_args(scope, args.length(), 2, pre) {
        return None;
    }
    let n = req_iface(scope, global, args.get(0), "Node", pre, 1)?;
    let o = unsigned_long(scope, args.get(1), pre)? as u32;
    Some((n, o))
}

pub fn illegal_invocation(scope: &mut v8::PinScope<'_, '_>) {
    fail(scope, "Illegal invocation", None);
}

pub fn illegal_constructor(scope: &mut v8::PinScope<'_, '_>) {
    throw_type_error(scope, "Illegal constructor");
}

/// Construct a `DOMException(message, name)` via the current realm's
/// `globalThis.DOMException` constructor, falling back to `Error` if the
/// realm has not installed `DOMException` yet.
pub fn new_dom_exception<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    message: &str,
    name: &str,
) -> Local<'s, v8::Value> {
    let global = scope.get_current_context().global(scope);
    let key = safe_err_v8_str(scope, "DOMException");
    let msg_v: Local<v8::Value> = safe_err_v8_str(scope, message).into();
    let name_v: Local<v8::Value> = safe_err_v8_str(scope, name).into();
    if let Some(ctor_v) = global.get(scope, key.into()) {
        if let Ok(ctor) = Local::<v8::Function>::try_from(ctor_v) {
            if let Some(obj) = ctor.new_instance(scope, &[msg_v, name_v]) {
                if name == "QuotaExceededError" {
                    let qk = safe_err_v8_str(scope, "QuotaExceededError");
                    let pk = safe_err_v8_str(scope, "prototype");
                    if let Some(q_proto) = global
                        .get(scope, qk.into())
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|qc| qc.get(scope, pk.into()))
                        .filter(|p| p.is_object())
                    {
                        let _ = obj.set_prototype(scope, q_proto);
                    }
                }
                return obj.into();
            }
        }
    }
    let fallback = safe_err_v8_str(scope, &format!("{name}: {message}"));
    v8::Exception::error(scope, fallback)
}

pub fn throw_dom_exception(scope: &mut v8::PinScope<'_, '_>, message: &str, name: &str) {
    let exc = new_dom_exception(scope, message, name);
    scope.throw_exception(exc);
}

fn symbol_guard(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    kind: &str,
    prefix: &str,
) -> bool {
    if v.is_symbol() {
        fail(
            scope,
            &format!("Cannot convert a Symbol value to a {kind}"),
            Some(prefix),
        );
        return true;
    }
    false
}

/// WebIDL `DOMString`: Symbol throws; everything else converts via `ToString`.
pub fn dom_string(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<String> {
    if symbol_guard(scope, v, "string", prefix) {
        return None;
    }
    let s = v.to_string(scope)?;
    Some(s.to_rust_string_lossy(scope))
}

/// WebIDL `USVString`: converts to string and replaces unpaired UTF-16
/// surrogates with U+FFFD (Rust `to_rust_string_lossy` performs exactly this).
pub fn usv_string(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<String> {
    dom_string(scope, v, prefix)
}

/// WebIDL `ByteString`: rejects any code unit > 0xFF with TypeError.
pub fn byte_string(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<String> {
    let s = dom_string(scope, v, prefix)?;
    if s.chars().any(|c| (c as u32) > 0xFF) {
        fail(
            scope,
            "String contains non ISO-8859-1 code point.",
            Some(prefix),
        );
        return None;
    }
    Some(s)
}

/// WebIDL `boolean`.
pub fn boolean(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>) -> bool {
    v.boolean_value(scope)
}

fn to_uint_mod(n: f64, modulo: f64) -> f64 {
    if !n.is_finite() || n == 0.0 {
        return 0.0;
    }
    n.trunc().rem_euclid(modulo)
}

/// WebIDL `octet` (0..=255, modular).
pub fn octet(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, prefix: &str) -> Option<u8> {
    if symbol_guard(scope, v, "number", prefix) {
        return None;
    }
    let n = v.number_value(scope)?;
    Some(to_uint_mod(n, 256.0) as u8)
}

/// WebIDL `short` (i16, modular).
pub fn short(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, prefix: &str) -> Option<i16> {
    if symbol_guard(scope, v, "number", prefix) {
        return None;
    }
    let n = v.number_value(scope)?;
    let u = to_uint_mod(n, 65536.0) as u32;
    Some(if u >= 32768 {
        (u as i32 - 65536) as i16
    } else {
        u as i16
    })
}

/// WebIDL `unsigned short` (u16, modular).
pub fn unsigned_short(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<u16> {
    if symbol_guard(scope, v, "number", prefix) {
        return None;
    }
    let n = v.number_value(scope)?;
    Some(to_uint_mod(n, 65536.0) as u16)
}

/// WebIDL `long` (i32, modular).
pub fn long(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, prefix: &str) -> Option<i32> {
    if symbol_guard(scope, v, "number", prefix) {
        return None;
    }
    let n = v.number_value(scope)?;
    let u = to_uint_mod(n, 4294967296.0) as i64;
    Some(if u >= 2147483648 {
        (u - 4294967296) as i32
    } else {
        u as i32
    })
}

/// WebIDL `unsigned long` (u32, returned as `f64` for compatibility with
/// existing slot/dict callers, or convert via `as u32`).
pub fn unsigned_long(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<f64> {
    if symbol_guard(scope, v, "number", prefix) {
        return None;
    }
    let n = v.number_value(scope)?;
    Some(to_uint_mod(n, 4294967296.0))
}

/// WebIDL `[EnforceRange] unsigned long` (u32, rejects non-finite and out-of-range).
pub fn enforce_range_unsigned_long(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<u32> {
    if symbol_guard(scope, v, "number", prefix) {
        return None;
    }
    let n = v.number_value(scope)?;
    let t = n.trunc();
    if !n.is_finite() || t < 0.0 || t > f64::from(u32::MAX) {
        fail(
            scope,
            "Value is outside the 'unsigned long' value range.",
            Some(prefix),
        );
        return None;
    }
    Some(t as u32)
}

/// WebIDL `long long` (i64, modular).
pub fn long_long(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<i64> {
    if symbol_guard(scope, v, "number", prefix) {
        return None;
    }
    let n = v.number_value(scope)?;
    if !n.is_finite() || n == 0.0 {
        return Some(0);
    }
    // WebIDL ConvertToInt(x, 64, signed)
    let t = n.trunc();
    let two64 = 18446744073709551616.0_f64;
    let two63 = 9223372036854775808.0_f64;
    let m = t.rem_euclid(two64);
    Some(if m >= two63 {
        (m - two64) as i64
    } else {
        m as i64
    })
}

/// WebIDL `unsigned long long` (u64, modular).
pub fn unsigned_long_long(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<u64> {
    if symbol_guard(scope, v, "number", prefix) {
        return None;
    }
    let n = v.number_value(scope)?;
    if !n.is_finite() || n == 0.0 {
        return Some(0);
    }
    let two64 = 18446744073709551616.0_f64;
    Some(n.trunc().rem_euclid(two64) as u64)
}

/// WebIDL `unrestricted double`: NaN/Infinity pass through.
pub fn unrestricted_double(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<f64> {
    if symbol_guard(scope, v, "number", prefix) {
        return None;
    }
    v.number_value(scope)
}

/// WebIDL `double` (restricted): non-finite throws TypeError.
pub fn double(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, prefix: &str) -> Option<f64> {
    let n = unrestricted_double(scope, v, prefix)?;
    if !n.is_finite() {
        fail(
            scope,
            "The provided double value is non-finite.",
            Some(prefix),
        );
        return None;
    }
    Some(n)
}

/// WebIDL `unrestricted float`: rounds to f32, NaN/Infinity pass through.
pub fn unrestricted_float(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<f32> {
    unrestricted_double(scope, v, prefix).map(|n| n as f32)
}

/// WebIDL `float` (restricted): rejects non-finite before and after f32 narrowing.
pub fn float(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, prefix: &str) -> Option<f32> {
    let n = unrestricted_double(scope, v, prefix)?;
    let f = n as f32;
    if !n.is_finite() || !f.is_finite() {
        fail(
            scope,
            "The provided float value is non-finite.",
            Some(prefix),
        );
        return None;
    }
    Some(f)
}

/// WebIDL enumeration conversion: checks membership in `valid` and throws
/// Chrome's exact enum rejection message on miss.
pub fn enum_str<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    enum_name: &str,
    valid: &[&'a str],
    prefix: &str,
) -> Option<&'a str> {
    let s = dom_string(scope, v, prefix)?;
    if let Some(&hit) = valid.iter().find(|&&cand| cand == s) {
        return Some(hit);
    }
    fail(
        scope,
        &format!("The provided value '{s}' is not a valid enum value of type {enum_name}."),
        Some(prefix),
    );
    None
}

/// WebIDL nullable wrapper `T?`: `null` or `undefined` maps to `Some(None)`.
pub fn nullable<T>(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>, Local<v8::Value>) -> Option<T>,
) -> Option<Option<T>> {
    if v.is_null_or_undefined() {
        return Some(None);
    }
    f(scope, v).map(Some)
}

/// WebIDL `sequence<T>` container extraction: enforces object + `@@iterator`
/// and propagates getter/iterator exceptions.
pub fn sequence<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<v8::Value>,
    prefix: &str,
) -> Option<Vec<Local<'s, v8::Value>>> {
    let obj = if (v.is_object() || v.is_function()) && !v.is_null() {
        Local::<v8::Object>::try_from(v).ok()
    } else {
        None
    };
    let Some(obj) = obj else {
        fail(
            scope,
            "The provided value cannot be converted to a sequence.",
            Some(prefix),
        );
        return None;
    };
    let sym = v8::Symbol::get_iterator(scope);
    let iter_fn = obj.get(scope, sym.into())?;
    if !iter_fn.is_function() {
        fail(
            scope,
            "The provided value cannot be converted to a sequence.",
            Some(prefix),
        );
        return None;
    }
    let iter_fn = Local::<v8::Function>::try_from(iter_fn).ok()?;
    let recv: Local<v8::Value> = obj.into();
    let iter = iter_fn.call(scope, recv, &[])?;
    let Ok(iter) = Local::<v8::Object>::try_from(iter) else {
        fail(
            scope,
            "Result of the Symbol.iterator method is not an object",
            Some(prefix),
        );
        return None;
    };
    let next_key = v8::String::new(scope, "next").unwrap();
    let next = iter.get(scope, next_key.into())?;
    let Ok(next) = Local::<v8::Function>::try_from(next) else {
        fail(
            scope,
            "The iterator's 'next' property is not callable.",
            Some(prefix),
        );
        return None;
    };
    let value_key = v8::String::new(scope, "value").unwrap();
    let done_key = v8::String::new(scope, "done").unwrap();
    let iter_recv: Local<v8::Value> = iter.into();
    const MAX_WEBIDL_SEQUENCE_LEN: usize = 65_536;
    let mut out = Vec::new();
    loop {
        if (out.len() & 0x3ff) == 0 && scope.is_execution_terminating() {
            return None;
        }
        if out.len() >= MAX_WEBIDL_SEQUENCE_LEN {
            throw_range_error(
                scope,
                &format!("{prefix}: Sequence length exceeds maximum supported limit."),
            );
            return None;
        }
        let step = next.call(scope, iter_recv, &[])?;
        let Ok(step) = Local::<v8::Object>::try_from(step) else {
            fail(scope, "Iterator result is not an object", Some(prefix));
            return None;
        };
        let done = step.get(scope, done_key.into())?;
        if done.boolean_value(scope) {
            break;
        }
        let item = step.get(scope, value_key.into())?;
        out.push(item);
    }
    Some(out)
}

/// One dictionary member descriptor for [`dict`].
pub struct DictMember {
    pub name: &'static str,
    pub kind: DictKind,
    pub required: bool,
}

#[derive(Clone, Copy)]
pub enum DictKind {
    Double,
    UnrestrictedDouble,
    DomString,
    UsvString,
    Long,
    UnsignedLong,
    Boolean,
}

pub enum DictVal {
    Num(f64),
    Int(i32),
    Str(String),
    Bool(bool),
    /// Member absent (undefined) — WebIDL "not present".
    Absent,
}

/// WebIDL dictionary expansion in caller-supplied Chrome read order.
pub fn dict(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<v8::Value>,
    dict_name: &str,
    members: &[DictMember],
    prefix: &str,
) -> Option<Vec<DictVal>> {
    let mut out = Vec::with_capacity(members.len());
    if v.is_undefined() || v.is_null() {
        for m in members {
            if m.required {
                fail(
                    scope,
                    &format!(
                        "Failed to read the '{}' property from '{dict_name}': Required member is undefined.",
                        m.name
                    ),
                    Some(prefix),
                );
                return None;
            }
            out.push(DictVal::Absent);
        }
        return Some(out);
    }
    let Ok(obj) = Local::<v8::Object>::try_from(v) else {
        fail(
            scope,
            &format!("The provided value is not of type '{dict_name}'."),
            Some(prefix),
        );
        return None;
    };
    for m in members {
        let key = v8::String::new(scope, m.name).unwrap();
        let raw = obj.get(scope, key.into())?;
        if raw.is_undefined() {
            if m.required {
                fail(
                    scope,
                    &format!(
                        "Failed to read the '{}' property from '{dict_name}': Required member is undefined.",
                        m.name
                    ),
                    Some(prefix),
                );
                return None;
            }
            out.push(DictVal::Absent);
            continue;
        }
        let tail = format!(
            "{prefix}: Failed to read the '{}' property from '{dict_name}'",
            m.name
        );
        let val = match m.kind {
            DictKind::Double => double(scope, raw, &tail).map(DictVal::Num),
            DictKind::UnrestrictedDouble => {
                unrestricted_double(scope, raw, &tail).map(DictVal::Num)
            }
            DictKind::DomString => dom_string(scope, raw, &tail).map(DictVal::Str),
            DictKind::UsvString => usv_string(scope, raw, &tail).map(DictVal::Str),
            DictKind::Long => long(scope, raw, &tail).map(DictVal::Int),
            DictKind::UnsignedLong => unsigned_long(scope, raw, &tail).map(DictVal::Num),
            DictKind::Boolean => Some(DictVal::Bool(boolean(scope, raw))),
        }?;
        out.push(val);
    }
    Some(out)
}
