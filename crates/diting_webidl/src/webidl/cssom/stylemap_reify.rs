//! CSS Typed OM 1 / CSS Properties & Values 1 reification & validation helpers
//! for `StylePropertyMapReadOnly`, `StylePropertyMap`, and
//! `CSSStyleValue.parse` / `parseAll`.

use v8::{self, Local};

use crate::layout_host::RegisteredPropReply;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, object_create, priv_set, prop_fn, prop_obj, set_prop_str, PRIV_TOM_STATE,
};
use crate::webidl::dom::event_hooks::is_instance_of_ctor;
use crate::webidl::fetch::blob_form::{call_method, get_prop, v8_str};
use diting_css::props_syntax::{parse_single_ident, parse_syntax, Alt};

/// Create a `CSSStyleValue` (or subclass: `CSSUnparsedValue`, `CSSImageValue`,
/// `CSSTransformValue`) backed by the real global prototype and `PRIV_TOM_STATE`
/// so `instanceof`, `.constructor`, and `.toString()` match CSS Typed OM 1.
pub(crate) fn mk_style_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface_name: &str,
    raw: &str,
) -> Option<Local<'s, v8::Value>> {
    let proto = prop_obj(scope, global, iface_name)
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let obj = object_create(scope, proto)?;
    let rec = v8::Object::new(scope);
    set_prop_str(scope, rec, "src", raw);
    priv_set(scope, obj, PRIV_TOM_STATE, rec.into());
    Some(obj.into())
}

pub(crate) fn is_style_value_instance(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
) -> bool {
    if !v.is_object() {
        return false;
    }
    prop_obj(scope, global, "CSSStyleValue")
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, v, c))
}

pub(crate) fn is_unparsed_value_instance(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
) -> bool {
    if !v.is_object() {
        return false;
    }
    prop_obj(scope, global, "CSSUnparsedValue")
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, v, c))
}

pub(crate) fn parse_css_unit_val(s: &str) -> Option<(f64, &'static str)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut has_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
    }
    if !has_digit {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let save = i;
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            i = save;
        }
    }
    let num: f64 = s[..i].parse().ok()?;
    if !num.is_finite() {
        return None;
    }
    let rest = &s[i..];
    if rest.is_empty() {
        return Some((num, "number"));
    }
    if rest == "%" {
        return Some((num, "percent"));
    }
    let unit = match rest.to_ascii_lowercase().as_str() {
        "px" => "px",
        "em" => "em",
        "rem" => "rem",
        "vh" => "vh",
        "vw" => "vw",
        "vmin" => "vmin",
        "vmax" => "vmax",
        "cm" => "cm",
        "mm" => "mm",
        "in" => "in",
        "pt" => "pt",
        "pc" => "pc",
        "q" => "q",
        "ch" => "ch",
        "ex" => "ex",
        "lh" => "lh",
        "rlh" => "rlh",
        "deg" => "deg",
        "rad" => "rad",
        "grad" => "grad",
        "turn" => "turn",
        "s" => "s",
        "ms" => "ms",
        "hz" => "hz",
        "khz" => "khz",
        "dpi" => "dpi",
        "dpcm" => "dpcm",
        "dppx" => "dppx",
        "x" => "dppx",
        "fr" => "fr",
        _ => return None,
    };
    Some((num, unit))
}

fn new_unit_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    num: f64,
    unit: &str,
) -> Option<Local<'s, v8::Value>> {
    let ctor = prop_fn(scope, global, "CSSUnitValue")?;
    let nv = v8::Number::new(scope, num);
    let uv = v8_str(scope, unit);
    v8::tc_scope!(let tc, scope);
    let inst = ctor.new_instance(tc, &[nv.into(), uv.into()])?;
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    Some(inst.into())
}

fn new_keyword_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kw: &str,
) -> Option<Local<'s, v8::Value>> {
    let ctor = prop_fn(scope, global, "CSSKeywordValue")?;
    let sv = v8_str(scope, kw);
    v8::tc_scope!(let tc, scope);
    let inst = ctor.new_instance(tc, &[sv.into()])?;
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    Some(inst.into())
}

fn parse_numeric_math<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    raw: &str,
) -> Option<Local<'s, v8::Value>> {
    let cnv = prop_obj(scope, global, "CSSNumericValue")?;
    let sv = v8_str(scope, raw);
    v8::tc_scope!(let tc, scope);
    let out = call_method(tc, cnv, "parse", &[sv.into()])?;
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    Some(out)
}

fn split_top_ws(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start: Option<usize> = None;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => {
                quote = Some(b);
                if start.is_none() {
                    start = Some(i);
                }
            }
            b'(' => {
                depth += 1;
                if start.is_none() {
                    start = Some(i);
                }
            }
            b')' => depth = (depth - 1).max(0),
            c if depth == 0 && c.is_ascii_whitespace() => {
                if let Some(st) = start.take() {
                    out.push(&s[st..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
        i += 1;
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

fn unit_matches_type(ty: &str, unit: &str) -> bool {
    match ty {
        "length" => matches!(
            unit,
            "px" | "em"
                | "rem"
                | "vh"
                | "vw"
                | "vmin"
                | "vmax"
                | "cm"
                | "mm"
                | "in"
                | "pt"
                | "pc"
                | "q"
                | "ch"
                | "ex"
                | "lh"
                | "rlh"
        ),
        "percentage" => unit == "percent",
        "length-percentage" => unit == "percent" || unit_matches_type("length", unit),
        "number" | "integer" => unit == "number",
        "angle" => matches!(unit, "deg" | "rad" | "grad" | "turn"),
        "time" => matches!(unit, "s" | "ms"),
        "resolution" => matches!(unit, "dpi" | "dpcm" | "dppx"),
        _ => false,
    }
}

fn reify_typed_atom<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ty: &str,
    item: &str,
) -> Option<Local<'s, v8::Value>> {
    let t = item.trim();
    if t.is_empty() {
        return None;
    }
    match ty {
        "length" | "angle" | "time" | "resolution" | "percentage" | "number" | "integer" => {
            let (num, unit) = parse_css_unit_val(t)?;
            if !unit_matches_type(ty, unit) {
                return None;
            }
            new_unit_val(scope, global, num, unit)
        }
        "length-percentage" => {
            if let Some((num, unit)) = parse_css_unit_val(t) {
                if unit_matches_type("length-percentage", unit) {
                    return new_unit_val(scope, global, num, unit);
                }
            }
            if t.len() >= 6 && t.as_bytes()[..5].eq_ignore_ascii_case(b"calc(") && t.ends_with(')')
            {
                return parse_numeric_math(scope, global, t);
            }
            None
        }
        "custom-ident" => {
            let id = parse_single_ident(t)?;
            new_keyword_val(scope, global, &id)
        }
        "image" => {
            let low = t.to_ascii_lowercase();
            let ok = (low.starts_with("url(")
                || low.contains("-gradient(")
                || low.starts_with("image-set(")
                || low.starts_with("cross-fade("))
                && t.ends_with(')');
            ok.then(|| mk_style_value(scope, global, "CSSImageValue", t))
                .flatten()
        }
        "transform-list" => (t.contains('(') && t.ends_with(')'))
            .then(|| mk_style_value(scope, global, "CSSTransformValue", t))
            .flatten(),
        "url" => {
            let low = t.to_ascii_lowercase();
            (low.starts_with("url(") && t.ends_with(')'))
                .then(|| mk_style_value(scope, global, "CSSStyleValue", t))
                .flatten()
        }
        "color" => {
            let ok = diting_css::parse_color(t).is_some()
                || t.to_ascii_lowercase().starts_with("color(")
                || t.to_ascii_lowercase().starts_with("oklab(")
                || t.to_ascii_lowercase().starts_with("oklch(")
                || t.to_ascii_lowercase().starts_with("lab(")
                || t.to_ascii_lowercase().starts_with("lch(");
            ok.then(|| mk_style_value(scope, global, "CSSStyleValue", t))
                .flatten()
        }
        "transform-function" | "string" => mk_style_value(scope, global, "CSSStyleValue", t),
        _ => None,
    }
}

fn reify_custom_computed_with_alts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    alts: &[Alt],
    raw: &str,
) -> Option<Vec<Local<'s, v8::Value>>> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    for alt in alts {
        match alt {
            Alt::Literal { ident, mult: ' ' } => {
                if parse_single_ident(t).as_deref() == Some(ident.as_str()) {
                    return new_keyword_val(scope, global, ident).map(|v| vec![v]);
                }
            }
            Alt::Literal { ident, mult: '+' } => {
                let items = split_top_ws(t);
                if !items.is_empty()
                    && items
                        .iter()
                        .all(|it| parse_single_ident(it).as_deref() == Some(ident.as_str()))
                {
                    let vals: Option<Vec<_>> = items
                        .iter()
                        .map(|_| new_keyword_val(scope, global, ident))
                        .collect();
                    if vals.is_some() {
                        return vals;
                    }
                }
            }
            Alt::Literal { ident, .. } => {
                let items = diting_css::split_top_level_commas(t);
                if !items.is_empty()
                    && items
                        .iter()
                        .all(|it| parse_single_ident(it.trim()).as_deref() == Some(ident.as_str()))
                {
                    let vals: Option<Vec<_>> = items
                        .iter()
                        .map(|_| new_keyword_val(scope, global, ident))
                        .collect();
                    if vals.is_some() {
                        return vals;
                    }
                }
            }
            Alt::Typed { ty, mult: ' ' } => {
                if let Some(v) = reify_typed_atom(scope, global, ty, t) {
                    return Some(vec![v]);
                }
            }
            Alt::Typed { ty, mult: '+' } => {
                let items = split_top_ws(t);
                if !items.is_empty() {
                    let vals: Option<Vec<_>> = items
                        .iter()
                        .map(|it| reify_typed_atom(scope, global, ty, it))
                        .collect();
                    if vals.is_some() {
                        return vals;
                    }
                }
            }
            Alt::Typed { ty, .. } => {
                let items = diting_css::split_top_level_commas(t);
                if !items.is_empty() {
                    let vals: Option<Vec<_>> = items
                        .iter()
                        .map(|it| reify_typed_atom(scope, global, ty, it.trim()))
                        .collect();
                    if vals.is_some() {
                        return vals;
                    }
                }
            }
        }
    }
    None
}

fn is_color_prop(prop_lc: &str) -> bool {
    matches!(
        prop_lc,
        "color"
            | "background-color"
            | "fill"
            | "stroke"
            | "flood-color"
            | "lighting-color"
            | "stop-color"
            | "caret-color"
            | "accent-color"
            | "outline-color"
            | "column-rule-color"
            | "text-decoration-color"
            | "text-emphasis-color"
            | "text-fill-color"
            | "text-stroke-color"
    ) || prop_lc.ends_with("-color")
}

fn is_css_keyword(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() || s.starts_with("--") {
        return false;
    }
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '-' || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Reify a property's value (specified or computed) into its CSS Typed OM
/// `sequence<CSSStyleValue>` list.
pub(crate) fn reify_prop_values<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    prop: &str,
    val: Local<'_, v8::Value>,
    is_computed: bool,
) -> Vec<Local<'s, v8::Value>> {
    let raw = val.to_rust_string_lossy(scope);
    if prop.starts_with("--") {
        if !is_computed {
            return mk_style_value(scope, global, "CSSUnparsedValue", &raw)
                .into_iter()
                .collect();
        }
        // Computed custom property: consult live registration syntax.
        let reg_syntax = crate::layout_host::with_layout_host(scope, |h| {
            match h.registered_prop_query(Some(prop)) {
                RegisteredPropReply::Info(Some((syn, _, _))) => Some(syn),
                _ => None,
            }
        })
        .flatten();
        if let Some(syn) = reg_syntax {
            if let Some(Some(alts)) = parse_syntax(&syn) {
                if let Some(vals) = reify_custom_computed_with_alts(scope, global, &alts, &raw) {
                    return vals;
                }
            }
        }
        return mk_style_value(scope, global, "CSSUnparsedValue", &raw)
            .into_iter()
            .collect();
    }

    let trimmed = raw.trim();
    let prop_lc = prop.to_ascii_lowercase();
    if is_computed && !trimmed.is_empty() && !is_color_prop(&prop_lc) {
        if let Some((num, unit)) = parse_css_unit_val(trimmed) {
            if let Some(uv) = new_unit_val(scope, global, num, unit) {
                return vec![uv];
            }
        } else if is_css_keyword(trimmed) {
            if let Some(kv) = new_keyword_val(scope, global, trimmed) {
                return vec![kv];
            }
        }
    }
    mk_style_value(scope, global, "CSSStyleValue", &raw)
        .into_iter()
        .collect()
}

/// Convert a JS `v8::Array` into a live JS Array Iterator (`arr[Symbol.iterator]()`).
pub(crate) fn array_to_iterator<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'s, v8::Array>,
) -> Local<'s, v8::Value> {
    let iter_sym = v8::Symbol::get_iterator(scope);
    if let Some(iter_fn) = arr.get(scope, iter_sym.into()).and_then(as_fn) {
        if let Some(it) = iter_fn.call(scope, arr.into(), &[]) {
            return it;
        }
    }
    arr.into()
}
