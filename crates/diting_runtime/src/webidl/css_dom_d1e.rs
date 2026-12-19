//! Native Rust implementations of 4 CSS/DOM/list JS files (Phase D1e):
//! - `css_names.js` (`_cssCamelToKebab`, `_cssKebabToCamel`, `_CSS_PROPERTY_NAMES`, `_CSS_PROP_SET`, `__diting_cssNames`)
//! - `css_decl_door.js` (`_cssDeclAccepted`)
//! - `dataset_style.js` (`DOMStringMap`, `_domStringMapKey`, `_styleProxy`)
//! - `list_reflect.js` (`HTMLOListElement`, `HTMLLIElement`, `HTMLUListElement`, `_cssFontFamilyCanon`)

use super::convert::throw_type_error as fail;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize::obj_helpers;
use super::finalize_window::{make_native_fn, RawCb};
use super::htmlelement_api::get_own_desc;
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{alloc_patch_slot, define_accessor, proto_of, read_patch_slot};
use super::v8_util::{as_arr, as_fn, as_obj, as_set, istr, read_slot_obj, webidl_cb};
use regex::Regex;
use std::sync::OnceLock;
use v8::{Local, Name, PropertyAttribute};

pub(crate) fn css_dom_d1e_external_refs() -> [RawCb; 19] {
    [
        cb_css_camel_to_kebab,
        cb_css_kebab_to_camel,
        cb_css_decl_accepted,
        cb_dom_string_map_ctor,
        cb_dom_string_map_tag,
        cb_style_proxy,
        cb_sp_get,
        cb_sp_set,
        cb_sp_has,
        cb_sp_own_keys,
        cb_sp_gopd,
        cb_list_long_get,
        cb_list_long_set,
        cb_list_str_get,
        cb_list_str_set,
        cb_list_bool_get,
        cb_list_bool_set,
        cb_css_font_family_canon,
        cb_c1e_unused,
    ]
}

unsafe extern "C" fn cb_c1e_unused(_info: *const v8::FunctionCallbackInfo) {}

// ---------------------------------------------------------------------------
// 1. css_names.js
// ---------------------------------------------------------------------------

#[rustfmt::skip]
const CSS_PROPERTY_NAMES: &[&str] = &[
    "accentColor","alignContent","alignItems","alignSelf","all","animation","animationDelay",
    "animationDirection","animationDuration","animationFillMode","animationIterationCount",
    "animationName","animationPlayState","animationTimingFunction","appearance","aspectRatio",
    "backdropFilter","backfaceVisibility","background","backgroundAttachment","backgroundBlendMode",
    "backgroundClip","backgroundColor","backgroundImage","backgroundOrigin","backgroundPosition",
    "backgroundPositionX","backgroundPositionY","backgroundRepeat","backgroundSize","blockSize",
    "border","borderBlock","borderBlockColor","borderBlockEnd","borderBlockEndColor","borderBlockEndStyle",
    "borderBlockEndWidth","borderBlockStart","borderBlockStartColor","borderBlockStartStyle",
    "borderBlockStartWidth","borderBlockStyle","borderBlockWidth","borderBottom","borderBottomColor",
    "borderBottomLeftRadius","borderBottomRightRadius","borderBottomStyle","borderBottomWidth",
    "borderCollapse","borderColor","borderImage","borderImageOutset","borderImageRepeat",
    "borderImageSlice","borderImageSource","borderImageWidth","borderInline","borderInlineColor",
    "borderInlineEnd","borderInlineEndColor","borderInlineEndStyle","borderInlineEndWidth",
    "borderInlineStart","borderInlineStartColor","borderInlineStartStyle","borderInlineStartWidth",
    "borderInlineStyle","borderInlineWidth","borderLeft","borderLeftColor","borderLeftStyle",
    "borderLeftWidth","borderRadius","borderRight","borderRightColor","borderRightStyle",
    "borderRightWidth","borderSpacing","borderStyle","borderTop","borderTopColor","borderTopLeftRadius",
    "borderTopRightRadius","borderTopStyle","borderTopWidth","borderWidth","bottom","boxShadow",
    "boxSizing","breakAfter","breakBefore","breakInside","captionSide","caretColor","clear","clip",
    "clipPath","color","colorScheme","columnCount","columnFill","columnGap","columnRule","columnRuleColor",
    "columnRuleStyle","columnRuleWidth","columnSpan","columnWidth","columns","contain","container",
    "containerName","containerType","content","counterIncrement","counterReset","counterSet",
    "cursor","direction","display","emptyCells","filter","flex","flexBasis","flexDirection","flexFlow",
    "flexGrow","flexShrink","flexWrap","float","font","fontFamily","fontFeatureSettings","fontKerning",
    "fontOpticalSizing","fontSize","fontSizeAdjust","fontStretch","fontStyle","fontVariant",
    "fontVariantCaps","fontVariantLigatures","fontVariantNumeric","fontWeight","gap","grid","gridArea",
    "gridAutoColumns","gridAutoFlow","gridAutoRows","gridColumn","gridColumnEnd","gridColumnGap",
    "gridColumnStart","gridGap","gridRow","gridRowEnd","gridRowGap","gridRowStart","gridTemplate",
    "gridTemplateAreas","gridTemplateColumns","gridTemplateRows","height","hyphens","imageRendering",
    "inlineSize","inset","insetBlock","insetBlockEnd","insetBlockStart","insetInline","insetInlineEnd",
    "insetInlineStart","isolation","justifyContent","justifyItems","justifySelf","left","letterSpacing",
    "lineBreak","lineHeight","listStyle","listStyleImage","listStylePosition","listStyleType","margin",
    "marginBlock","marginBlockEnd","marginBlockStart","marginBottom","marginInline","marginInlineEnd",
    "marginInlineStart","marginLeft","marginRight","marginTop","mask","maxBlockSize","maxHeight",
    "maxInlineSize","maxWidth","minBlockSize","minHeight","minInlineSize","minWidth","mixBlendMode",
    "objectFit","objectPosition","offset","opacity","order","outline","outlineColor","outlineOffset",
    "outlineStyle","outlineWidth","overflow","overflowAnchor","overflowWrap","overflowX","overflowY",
    "overscrollBehavior","overscrollBehaviorBlock","overscrollBehaviorInline","overscrollBehaviorX",
    "overscrollBehaviorY","padding","paddingBlock","paddingBlockEnd","paddingBlockStart","paddingBottom",
    "paddingInline","paddingInlineEnd","paddingInlineStart","paddingLeft","paddingRight","paddingTop",
    "pageBreakAfter","pageBreakBefore","pageBreakInside","perspective","perspectiveOrigin","placeContent",
    "placeItems","placeSelf","pointerEvents","position","quotes","resize","right","rotate","rowGap",
    "scale","scrollBehavior","scrollMargin","scrollPadding","scrollSnapAlign","scrollSnapStop",
    "scrollSnapType","tabSize","tableLayout","textAlign","textAlignLast","textCombineUpright",
    "textDecoration","textDecorationColor","textDecorationLine","textDecorationSkipInk",
    "textDecorationStyle","textDecorationThickness","textEmphasis","textIndent","textJustify",
    "textOrientation","textOverflow","textRendering","textShadow","textTransform","textUnderlineOffset",
    "textUnderlinePosition","top","touchAction","transform","transformBox","transformOrigin",
    "transformStyle","transition","transitionDelay","transitionDuration","transitionProperty",
    "transitionTimingFunction","translate","unicodeBidi","userSelect","verticalAlign","visibility",
    "whiteSpace","width","willChange","wordBreak","wordSpacing","wordWrap","writingMode","zIndex","zoom",
];

pub(super) fn camel_to_kebab(s: &str) -> String {
    if s.starts_with("--") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn kebab_to_camel(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '-' {
            if let Some(&next) = chars.peek() {
                if next.is_ascii_lowercase() {
                    chars.next();
                    out.push(next.to_ascii_uppercase());
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

webidl_cb!(fn cb_css_camel_to_kebab(scope, args, mut rv) {
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let out = camel_to_kebab(&s.to_rust_string_lossy(scope));
    let vs = super::blob_form_d1e::v8_str(scope, &out);
    rv.set(vs.into());
});

webidl_cb!(fn cb_css_kebab_to_camel(scope, args, mut rv) {
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let out = kebab_to_camel(&s.to_rust_string_lossy(scope));
    let vs = super::blob_form_d1e::v8_str(scope, &out);
    rv.set(vs.into());
});

pub fn install_css_names(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let list = v8::Array::new(scope, CSS_PROPERTY_NAMES.len() as i32);
    let set = v8::Set::new(scope);
    for (i, &name) in CSS_PROPERTY_NAMES.iter().enumerate() {
        let s = v8::String::new(scope, name).unwrap();
        list.set_index(scope, i as u32, s.into());
        let _ = set.add(scope, s.into());
    }
    let holder = v8::Object::new(scope);
    let lk = istr(scope, b"list");
    let sk = istr(scope, b"set");
    holder.set(scope, lk.into(), list.into());
    holder.set(scope, sk.into(), set.into());
    let hk = istr(scope, b"__diting_cssNames");
    let _ = global.define_own_property(
        scope,
        hk.into(),
        holder.into(),
        PropertyAttribute::DONT_ENUM,
    );

    install_hidden_val(scope, global, "_CSS_PROPERTY_NAMES", list.into());
    install_hidden_val(scope, global, "_CSS_PROP_SET", set.into());
    if let Some(f) = make_native_fn(scope, cb_css_camel_to_kebab, "_cssCamelToKebab", 1, None) {
        install_hidden_val(scope, global, "_cssCamelToKebab", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_css_kebab_to_camel, "_cssKebabToCamel", 1, None) {
        install_hidden_val(scope, global, "_cssKebabToCamel", f.into());
    }
}

// ---------------------------------------------------------------------------
// 2. css_decl_door.js
// ---------------------------------------------------------------------------

fn is_css_length_prop(name: &str) -> bool {
    matches!(
        name,
        "left"
            | "right"
            | "top"
            | "bottom"
            | "inset"
            | "inset-inline"
            | "inset-inline-start"
            | "inset-inline-end"
            | "inset-block"
            | "inset-block-start"
            | "inset-block-end"
            | "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "inline-size"
            | "block-size"
            | "min-inline-size"
            | "min-block-size"
            | "max-inline-size"
            | "max-block-size"
            | "margin"
            | "margin-top"
            | "margin-right"
            | "margin-bottom"
            | "margin-left"
            | "margin-inline"
            | "margin-inline-start"
            | "margin-inline-end"
            | "margin-block"
            | "margin-block-start"
            | "margin-block-end"
            | "padding"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-inline"
            | "padding-inline-start"
            | "padding-inline-end"
            | "padding-block"
            | "padding-block-start"
            | "padding-block-end"
            | "border-width"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "gap"
            | "row-gap"
            | "column-gap"
            | "grid-row-gap"
            | "grid-column-gap"
            | "text-indent"
            | "letter-spacing"
            | "word-spacing"
    )
}

fn css_top_level_tokens(v: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth: i32 = 0;
    for ch in v.chars() {
        if ch == '(' || ch == '[' {
            depth += 1;
        } else if ch == ')' || ch == ']' {
            depth -= 1;
            if depth < 0 {
                return None;
            }
        }
        if depth == 0 && ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if depth != 0 {
        // CSS Syntax 3 §5.4.8: EOF auto-closes unclosed `var(...)` calls.
        let low = v.to_ascii_lowercase();
        if !low.contains("var(") {
            return None;
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    Some(out)
}

fn is_non_negative_css_length_prop(name: &str) -> bool {
    matches!(
        name,
        "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "inline-size"
            | "block-size"
            | "min-inline-size"
            | "min-block-size"
            | "max-inline-size"
            | "max-block-size"
            | "padding"
            | "padding-top"
            | "padding-right"
            | "padding-bottom"
            | "padding-left"
            | "padding-inline"
            | "padding-inline-start"
            | "padding-inline-end"
            | "padding-block"
            | "padding-block-start"
            | "padding-block-end"
            | "border-width"
            | "border-top-width"
            | "border-right-width"
            | "border-bottom-width"
            | "border-left-width"
            | "gap"
            | "row-gap"
            | "column-gap"
            | "grid-row-gap"
            | "grid-column-gap"
    )
}

fn css_length_value_ok(v: &str, allow_negative: bool) -> bool {
    static RE_KW: OnceLock<Regex> = OnceLock::new();
    static RE_LEN: OnceLock<Regex> = OnceLock::new();
    static RE_NUM: OnceLock<Regex> = OnceLock::new();
    static RE_FN: OnceLock<Regex> = OnceLock::new();
    let kw = RE_KW.get_or_init(|| {
        Regex::new(r"(?i)^(inherit|initial|unset|revert|auto|none|normal|thin|medium|thick)$")
            .unwrap()
    });
    let len = RE_LEN.get_or_init(|| {
        Regex::new(r"(?i)^[+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?(?:px|em|rem|%|vh|vw|vi|vb|vmin|vmax|svh|lvh|dvh|svw|lvw|dvw|ch|ex|q|mm|cm|in|pt|pc|lh|rlh)$").unwrap()
    });
    let num =
        RE_NUM.get_or_init(|| Regex::new(r"(?i)^[+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?$").unwrap());
    let fn_re = RE_FN.get_or_init(|| Regex::new(r"^[a-zA-Z-]+\(.*\)$").unwrap());
    if v.to_ascii_lowercase().contains("var(") {
        return super::css_decl_d1h::helpers::is_valid_var_syntax(v);
    }
    let Some(toks) = css_top_level_tokens(v) else {
        return false;
    };
    if toks.is_empty() {
        return false;
    }
    toks.iter().all(|t| {
        if kw.is_match(t) || fn_re.is_match(t) {
            return true;
        }
        if len.is_match(t) {
            if !allow_negative && t.starts_with('-') && !t.ends_with('%') {
                let num_part: String = t
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | 'e' | 'E'))
                    .collect();
                if num_part.parse::<f64>().is_ok_and(|n| n < 0.0) {
                    return false;
                }
            }
            return true;
        }
        num.is_match(t) && t.parse::<f64>().ok() == Some(0.0)
    })
}

pub(super) fn fast_simple_canonical_selector(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty()
        || !t.is_ascii()
        || t.bytes().any(|b| {
            matches!(
                b,
                b'[' | b']'
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b'~'
                    | b'|'
                    | b'&'
                    | b'\\'
                    | b'"'
                    | b'\''
                    | b'/'
                    | b'\t'
                    | b'\n'
                    | b'\r'
            )
        })
    {
        return None;
    }
    let is_ident = |s: &str| -> bool {
        let b = s.as_bytes();
        if b.is_empty() {
            return false;
        }
        let start = if b[0] == b'-' {
            if b.len() < 2 || !(b[1].is_ascii_alphabetic() || b[1] == b'_') {
                return false;
            }
            2
        } else if b[0].is_ascii_alphabetic() || b[0] == b'_' {
            1
        } else {
            return false;
        };
        b[start..]
            .iter()
            .all(|&c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    };
    let is_compound = |comp: &str| -> bool {
        if comp.is_empty() {
            return false;
        }
        let bytes = comp.as_bytes();
        let mut i = 0;
        if bytes[i].is_ascii_lowercase() {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_lowercase() || bytes[i].is_ascii_digit()) {
                i += 1;
            }
        }
        while i < bytes.len() {
            match bytes[i] {
                b'.' | b'#' => {
                    i += 1;
                    let s = i;
                    while i < bytes.len()
                        && (bytes[i].is_ascii_alphanumeric()
                            || bytes[i] == b'-'
                            || bytes[i] == b'_')
                    {
                        i += 1;
                    }
                    if !is_ident(&comp[s..i]) {
                        return false;
                    }
                }
                b':' => {
                    i += 1;
                    let s = i;
                    while i < bytes.len() && (bytes[i].is_ascii_lowercase() || bytes[i] == b'-') {
                        i += 1;
                    }
                    if !matches!(
                        &comp[s..i],
                        "hover"
                            | "focus"
                            | "active"
                            | "visited"
                            | "link"
                            | "disabled"
                            | "enabled"
                            | "checked"
                            | "first-child"
                            | "last-child"
                            | "empty"
                            | "root"
                    ) {
                        return false;
                    }
                }
                _ => return false,
            }
        }
        i == bytes.len()
    };
    let mut out = String::with_capacity(t.len());
    for (ci, part) in t.split(',').enumerate() {
        if ci > 0 {
            out.push_str(", ");
        }
        let p = part.trim();
        if p.is_empty() {
            return None;
        }
        for (gi, seg) in p.split('>').enumerate() {
            if gi > 0 {
                out.push_str(" > ");
            }
            let s = seg.trim();
            if s.is_empty() {
                return None;
            }
            for (wi, word) in s.split_ascii_whitespace().enumerate() {
                if !is_compound(word) {
                    return None;
                }
                if wi > 0 {
                    out.push(' ');
                }
                out.push_str(word);
            }
        }
    }
    Some(out)
}

pub(super) fn css_decl_accepted_rust(name: &str, value: &str) -> bool {
    if name.is_empty() || name.starts_with("--") || !is_css_length_prop(name) {
        return true;
    }
    css_length_value_ok(value, !is_non_negative_css_length_prop(name))
}

webidl_cb!(fn cb_css_decl_accepted(scope, args, mut rv) {
    let name_v = args.get(0);
    if !name_v.boolean_value(scope) {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    let name = name_v.to_rust_string_lossy(scope);
    if name.starts_with("--") || !is_css_length_prop(&name) {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    let Some(vs) = args.get(1).to_string(scope) else {
        return;
    };
    let ok = css_length_value_ok(
        &vs.to_rust_string_lossy(scope),
        !is_non_negative_css_length_prop(&name),
    );
    rv.set(v8::Boolean::new(scope, ok).into());
});

pub fn install_css_decl_door(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_css_decl_accepted, "_cssDeclAccepted", 2, None) {
        install_hidden_val(scope, global, "_cssDeclAccepted", f.into());
    }
}

// ---------------------------------------------------------------------------
// 3. dataset_style.js (DOMStringMap + _styleProxy)
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_dom_string_map_ctor(scope, global, args) {
    let key_slot = args.data().int32_value(scope).unwrap_or(-1);
    let ok = read_patch_slot(scope, global, key_slot)
        .map(|k| args.get(0).strict_equals(k))
        .unwrap_or(false);
    if !ok {
        fail(
            scope,
            "Failed to construct 'DOMStringMap': Illegal constructor",
        );
    }
});

webidl_cb!(fn cb_dom_string_map_tag(scope, mut rv) {
    let s = istr(scope, b"DOMStringMap");
    rv.set(s.into());
});

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn sp_pull<'s>(scope: &mut v8::PinScope<'s, '_>, t: Local<'s, v8::Object>) {
    super::css_decl_d1h::css_decl_pull(scope, t);
    let pk = istr(scope, b"_pull");
    if let Some(pf) = t.get(scope, pk.into()).and_then(as_fn) {
        let _ = pf.call(scope, t.into(), &[]);
    }
}

fn sp_in_proto(
    scope: &mut v8::PinScope<'_, '_>,
    t: Local<v8::Object>,
    p: Local<v8::Value>,
) -> bool {
    t.get_prototype(scope)
        .and_then(as_obj)
        .and_then(|pr| pr.has(scope, p))
        .unwrap_or(false)
}

fn sp_is_css_idl_attr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    t: Local<v8::Object>,
    p: Local<v8::Value>,
    ps: &str,
) -> Option<String> {
    if ps == "cssFloat" {
        return Some("float".to_string());
    }
    if CSS_PROPERTY_NAMES.binary_search(&ps).is_ok() {
        return Some(ps.to_string());
    }
    let psk = istr(scope, b"_CSS_PROP_SET");
    if let Some(pset) = global.get(scope, psk.into()).and_then(as_set) {
        if pset.has(scope, p) == Some(true) {
            return Some(ps.to_string());
        }
    }
    // CSSOM dashed attributes (e.g. `style['font-size']`) and `-webkit-*` camelCase.
    if ps.contains('-')
        && !ps.starts_with("--")
        && ps == ps.to_ascii_lowercase()
        && super::css_decl_d1h::helpers::is_known_css_property(ps, None)
    {
        return Some(ps.to_string());
    }
    let starts_lower = ps.as_bytes().first().is_some_and(u8::is_ascii_lowercase);
    if starts_lower || ps.starts_with("Webkit") {
        let rk = get_prop_str(scope, t, "_ruleKind");
        let kebab = if ps.starts_with("Webkit") {
            format!(
                "-{}",
                camel_to_kebab(&ps[..1].to_ascii_lowercase()).trim_start_matches('-')
            ) + &camel_to_kebab(&ps[1..])
        } else {
            camel_to_kebab(ps)
        };
        if super::css_decl_d1h::helpers::is_known_css_property(&kebab, rk.as_deref()) {
            return Some(kebab);
        }
    }
    None
}

fn is_csp_cssom_wrapped(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> bool {
    let Some(proto) = super::css_decl_d1h::css_decl_proto(scope, global) else {
        return false;
    };
    let k = istr(scope, b"__ditingCspCssomWrapped");
    proto
        .get(scope, k.into())
        .is_some_and(|v| v.boolean_value(scope))
}

fn get_prop_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<v8::Object>,
    name: &str,
) -> Option<String> {
    let k = v8::String::new(scope, name)?;
    obj.get(scope, k.into())
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
}

webidl_cb!(fn cb_sp_get(scope, args, mut rv) {
    let Some(t) = as_obj(args.get(0)) else {
        return;
    };
    let p = args.get(1);
    if p.is_symbol() {
        if let Some(v) = t.get(scope, p) {
            rv.set(v);
        }
        return;
    }
    if let Ok(p_str) = Local::<v8::String>::try_from(p) {
        let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 128];
        let ps = p_str.to_rust_cow_lossy(scope, &mut buf);
        if CSS_PROPERTY_NAMES.binary_search(&ps.as_ref()).is_ok()
            && super::css_decl_d1h::has_decl_state(scope, t)
        {
            let global = scope.get_current_context().global(scope);
            let out = super::css_decl_d1h::get_property_value_direct(scope, global, t, &ps);
            rv.set(out.into());
            return;
        }
    }
    if t.has(scope, p) == Some(true) {
        if let Some(v) = t.get(scope, p) {
            rv.set(v);
        }
        return;
    }
    let ps = p.to_rust_string_lossy(scope);
    if is_digits(&ps) {
        let lk = istr(scope, b"length");
        let len = t
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        let idx = ps.parse::<u32>().unwrap_or(u32::MAX);
        if idx >= len {
            rv.set(v8::undefined(scope).into());
            return;
        }
        let ik = istr(scope, b"item");
        if let Some(itf) = t.get(scope, ik.into()).and_then(as_fn) {
            let iv = v8::Integer::new_from_unsigned(scope, idx);
            if let Some(v) = itf.call(scope, t.into(), &[iv.into()]) {
                rv.set(v);
            }
        }
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(css_key) = sp_is_css_idl_attr(scope, global, t, p, &ps) else {
        rv.set(v8::undefined(scope).into());
        return;
    };
    if super::css_decl_d1h::has_decl_state(scope, t) {
        let out = super::css_decl_d1h::get_property_value_direct(scope, global, t, &css_key);
        rv.set(out.into());
        return;
    }
    let gk = istr(scope, b"getPropertyValue");
    if let Some(gf) = t.get(scope, gk.into()).and_then(as_fn) {
        let ckv = v8::String::new(scope, &css_key).unwrap();
        if let Some(v) = gf.call(scope, t.into(), &[ckv.into()]) {
            rv.set(v);
        }
    }
});

webidl_cb!(fn cb_sp_set(scope, args, mut rv) {
    let Some(t) = as_obj(args.get(0)) else {
        return;
    };
    let p = args.get(1);
    let v = args.get(2);
    if p.is_symbol() {
        t.set(scope, p, v);
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    if let Ok(p_str) = Local::<v8::String>::try_from(p) {
        let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 128];
        let ps = p_str.to_rust_cow_lossy(scope, &mut buf);
        if ps.as_ref() == "cssText" {
            t.set(scope, p, v);
            rv.set(v8::Boolean::new(scope, true).into());
            return;
        }
        if CSS_PROPERTY_NAMES.binary_search(&ps.as_ref()).is_ok()
            && super::css_decl_d1h::has_decl_state(scope, t)
        {
            let global = scope.get_current_context().global(scope);
            if !super::css_decl_d1h::decl_has_owner(scope, t)
                || !is_csp_cssom_wrapped(scope, global)
            {
                super::css_decl_d1h::set_property_direct(scope, global, t, &ps, v);
            } else {
                let spk = istr(scope, b"setProperty");
                if let Some(sf) = t.get(scope, spk.into()).and_then(as_fn) {
                    let _ = sf.call(scope, t.into(), &[p, v]);
                }
            }
            rv.set(v8::Boolean::new(scope, true).into());
            return;
        }
    }
    let ps = p.to_rust_string_lossy(scope);
    if ps == "cssText" {
        t.set(scope, p, v);
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    if is_digits(&ps) {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    if sp_in_proto(scope, t, p) {
        let global = scope.get_current_context().global(scope);
        if let Some(helpers) = obj_helpers(scope, global) {
            let sk = istr(scope, b"set");
            let mut cur = t.get_prototype(scope);
            while let Some(pv) = cur {
                let Some(po) = as_obj(pv) else {
                    break;
                };
                if let Some(desc) = get_own_desc(scope, &helpers, po, &ps) {
                    if let Some(sf) = desc.get(scope, sk.into()).and_then(as_fn) {
                        let _ = sf.call(scope, t.into(), &[v]);
                    }
                    break;
                }
                cur = po.get_prototype(scope);
            }
        }
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(css_key) = sp_is_css_idl_attr(scope, global, t, p, &ps) else {
        let _ = t.set(scope, p, v);
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    };
    if super::css_decl_d1h::has_decl_state(scope, t)
        && (!super::css_decl_d1h::decl_has_owner(scope, t)
            || !is_csp_cssom_wrapped(scope, global))
    {
        super::css_decl_d1h::set_property_direct(scope, global, t, &css_key, v);
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    let spk = istr(scope, b"setProperty");
    if let Some(sf) = t.get(scope, spk.into()).and_then(as_fn) {
        let ckv = v8::String::new(scope, &css_key).unwrap();
        let _ = sf.call(scope, t.into(), &[ckv.into(), v]);
    }
    rv.set(v8::Boolean::new(scope, true).into());
});

webidl_cb!(fn cb_sp_has(scope, args, mut rv) {
    let Some(t) = as_obj(args.get(0)) else {
        return;
    };
    let p = args.get(1);
if !p.is_string() {
        let hit = t.has(scope, p).unwrap_or(false);
        rv.set(v8::Boolean::new(scope, hit).into());
        return;
    }
    if sp_in_proto(scope, t, p) {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    sp_pull(scope, t);
    let ps = p.to_rust_string_lossy(scope);
    let kebab = camel_to_kebab(&ps);
    let pk = istr(scope, b"_props");
    if let Some(props) = t.get(scope, pk.into()).and_then(as_obj) {
        if let Some(kk) = v8::String::new(scope, &kebab) {
            if props.has(scope, kk.into()) == Some(true) {
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let psk = istr(scope, b"_CSS_PROP_SET");
    if let Some(pset) = global.get(scope, psk.into()).and_then(as_set) {
        let camel = kebab_to_camel(&ps);
        let in_camel = v8::String::new(scope, &camel)
            .is_some_and(|cs| pset.has(scope, cs.into()) == Some(true));
        if pset.has(scope, p) == Some(true) || in_camel {
            rv.set(v8::Boolean::new(scope, true).into());
            return;
        }
    }
    let hit = if is_digits(&ps) {
        let lk = istr(scope, b"length");
        let len = t
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        ps.parse::<u32>().map(|n| n < len).unwrap_or(false)
    } else {
        false
    };
    rv.set(v8::Boolean::new(scope, hit).into());
});

webidl_cb!(fn cb_sp_own_keys(scope, args, mut rv) {
    let Some(t) = as_obj(args.get(0)) else {
        return;
    };
    sp_pull(scope, t);
    const MAX_CSS_OWN_KEYS: u32 = 65_536;
    let lk = istr(scope, b"length");
    let n = t
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(MAX_CSS_OWN_KEYS);
    let mut seen = std::collections::HashSet::with_capacity(CSS_PROPERTY_NAMES.len() + 16);
    let mut names: Vec<String> =
        Vec::with_capacity((n as usize).min(4_096) + CSS_PROPERTY_NAMES.len() + 16);
    for i in 0..n {
        if (i & 1023) == 1023 && scope.is_execution_terminating() {
            return;
        }
        names.push(i.to_string());
    }
    let global = scope.get_current_context().global(scope);
    let pnk = istr(scope, b"_CSS_PROPERTY_NAMES");
    if let Some(arr) = global.get(scope, pnk.into()).and_then(as_arr) {
        let arr_len = arr.length().min(MAX_CSS_OWN_KEYS);
        for i in 0..arr_len {
            if (i & 1023) == 1023 && scope.is_execution_terminating() {
                return;
            }
            if let Some(v) = arr.get_index(scope, i) {
                let s = v.to_rust_string_lossy(scope);
                if seen.insert(s.clone()) {
                    names.push(s);
                }
            }
        }
    }
    let pk = istr(scope, b"_props");
    if let Some(props) = t.get(scope, pk.into()).and_then(as_obj) {
        if let Some(pkeys) =
            props.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            let pk_len = pkeys.length().min(MAX_CSS_OWN_KEYS);
            for i in 0..pk_len {
                if (i & 1023) == 1023 && scope.is_execution_terminating() {
                    return;
                }
                if let Some(k) = pkeys.get_index(scope, i) {
                    let camel = kebab_to_camel(&k.to_rust_string_lossy(scope));
                    if seen.insert(camel.clone()) {
                        names.push(camel);
                    }
                }
            }
        }
    }
    let out = v8::Array::new(scope, names.len() as i32);
    let mut out_idx = 0u32;
    for nm in &names {
        if let Some(s) = v8::String::new(scope, nm) {
            out.set_index(scope, out_idx, s.into());
            out_idx += 1;
        }
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_sp_gopd(scope, args, mut rv) {
    let Some(t) = as_obj(args.get(0)) else {
        return;
    };
    let p = args.get(1);
    let global = scope.get_current_context().global(scope);
if !p.is_string() {
        let rk = istr(scope, b"Reflect");
        let gk = istr(scope, b"getOwnPropertyDescriptor");
        if let Some(res) = global.get(scope, rk.into()).and_then(as_obj).and_then(|r| {
            let f = as_fn(r.get(scope, gk.into())?)?;
            f.call(scope, r.into(), &[t.into(), p])
        }) {
            rv.set(res);
        }
        return;
    }
    sp_pull(scope, t);
    let ps = p.to_rust_string_lossy(scope);
    let vk = istr(scope, b"value");
    let wk = istr(scope, b"writable");
    let ek = istr(scope, b"enumerable");
    let ck = istr(scope, b"configurable");
    if is_digits(&ps) {
        let lk = istr(scope, b"length");
        let len = t
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        if let Ok(idx) = ps.parse::<u32>() {
            if idx < len {
                let ik = istr(scope, b"item");
                let val = t
                    .get(scope, ik.into())
                    .and_then(as_fn)
                    .and_then(|f| {
                        let iv = v8::Integer::new_from_unsigned(scope, idx);
                        f.call(scope, t.into(), &[iv.into()])
                    })
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let desc = v8::Object::new(scope);
                let fv = v8::Boolean::new(scope, false);
                let tv = v8::Boolean::new(scope, true);
                desc.set(scope, vk.into(), val);
                desc.set(scope, wk.into(), fv.into());
                desc.set(scope, ek.into(), tv.into());
                desc.set(scope, ck.into(), tv.into());
                rv.set(desc.into());
                return;
            }
        }
    }
    let kebab = camel_to_kebab(&ps);
    let pk = istr(scope, b"_props");
    let in_props = t
        .get(scope, pk.into())
        .and_then(as_obj)
        .map(|pr| {
            v8::String::new(scope, &kebab).is_some_and(|kk| pr.has(scope, kk.into()) == Some(true))
        })
        .unwrap_or(false);
    let psk = istr(scope, b"_CSS_PROP_SET");
    let in_set = global
        .get(scope, psk.into())
        .and_then(as_set)
        .map(|pset| {
            let camel = kebab_to_camel(&ps);
            let in_camel = v8::String::new(scope, &camel)
                .is_some_and(|cs| pset.has(scope, cs.into()) == Some(true));
            pset.has(scope, p) == Some(true) || in_camel
        })
        .unwrap_or(false);
    if in_props || in_set {
        let gk = istr(scope, b"getPropertyValue");
        let val = t
            .get(scope, gk.into())
            .and_then(as_fn)
            .and_then(|f| f.call(scope, t.into(), &[p]))
            .unwrap_or_else(|| v8::String::empty(scope).into());
        let desc = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        let en = v8::Boolean::new(scope, !ps.starts_with("epub"));
        desc.set(scope, vk.into(), val);
        desc.set(scope, wk.into(), tv.into());
        desc.set(scope, ek.into(), en.into());
        desc.set(scope, ck.into(), tv.into());
        rv.set(desc.into());
    } else {
        rv.set(v8::undefined(scope).into());
    }
});

const PRIV_STYLE_PROXY_HANDLER: &str = "diting:style_proxy_handler";

pub(super) fn wrap_style_proxy_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    decl: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = istr(scope, PRIV_STYLE_PROXY_HANDLER.as_bytes());
    let pk = v8::Private::for_api(scope, Some(k));
    let handler = global.get_private(scope, pk).and_then(as_obj)?;
    super::dispatch::new_platform_proxy(scope, decl, handler).map(Into::into)
}

webidl_cb!(fn cb_style_proxy(scope, args, mut rv) {
    let Some(decl) = as_obj(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let h_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(handler) = read_slot_obj(scope, global, h_slot) else {
        return;
    };
    if let Some(proxy) = super::dispatch::new_platform_proxy(scope, decl, handler) {
        rv.set(proxy.into());
    }
});

pub fn install_dataset_style(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let key_obj = v8::Object::new(scope);
    let key_slot = alloc_patch_slot(scope, global, key_obj.into());
    let ksmi = v8::Integer::new(scope, key_slot);
    if let Some(ctor) = make_ctor(
        scope,
        cb_dom_string_map_ctor,
        "DOMStringMap",
        1,
        Some(ksmi.into()),
    ) {
        let pk = istr(scope, b"prototype");
        if let Some(proto) = ctor.get(scope, pk.into()).and_then(as_obj) {
            if let Some(tg) = make_native_fn(
                scope,
                cb_dom_string_map_tag,
                "get [Symbol.toStringTag]",
                0,
                None,
            ) {
                let sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
                define_accessor(scope, proto, sym, Some(tg), None);
            }
        }
        let dk = istr(scope, b"DOMStringMap");
        global.set(scope, dk.into(), ctor.into());
    }
    install_hidden_val(scope, global, "_domStringMapKey", key_obj.into());

    let handler = v8::Object::new(scope);
    for (name, cb, len) in [
        ("get", cb_sp_get as RawCb, 2),
        ("set", cb_sp_set as RawCb, 3),
        ("has", cb_sp_has as RawCb, 2),
        ("ownKeys", cb_sp_own_keys as RawCb, 1),
        ("getOwnPropertyDescriptor", cb_sp_gopd as RawCb, 2),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            let k = v8::String::new(scope, name).unwrap();
            handler.set(scope, k.into(), f.into());
        }
    }
    let pk_h = {
        let k = istr(scope, PRIV_STYLE_PROXY_HANDLER.as_bytes());
        v8::Private::for_api(scope, Some(k))
    };
    let _ = global.set_private(scope, pk_h, handler.into());
    let h_slot = alloc_patch_slot(scope, global, handler.into());
    let hsmi = v8::Integer::new(scope, h_slot);
    if let Some(sp) = make_native_fn(scope, cb_style_proxy, "_styleProxy", 1, Some(hsmi.into())) {
        install_hidden_val(scope, global, "_styleProxy", sp.into());
    }
}

// ---------------------------------------------------------------------------
// 4. list_reflect.js
// ---------------------------------------------------------------------------

// data: 0 = ("start", 1), 1 = ("value", 0)
webidl_cb!(fn cb_list_long_get(scope, args, mut rv) {
    let (attr, dflt) = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        ("start", 1i32)
    } else {
        ("value", 0i32)
    };
    let this = args.this();
    let gak = istr(scope, b"getAttribute");
    let ak = v8::String::new(scope, attr).unwrap();
    let raw = this
        .get(scope, gak.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, this.into(), &[ak.into()]))
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let trimmed = raw.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
    let mut end = 0;
    let bytes = trimmed.as_bytes();
    if end < bytes.len() && (bytes[end] == b'+' || bytes[end] == b'-') {
        end += 1;
    }
    let digits_start = end;
    while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
    }
    let val = if end > digits_start {
        trimmed[..end]
            .parse::<i64>()
            .ok()
            .filter(|&n| n >= i64::from(i32::MIN) && n <= i64::from(i32::MAX))
            .map(|n| n as i32)
            .unwrap_or(dflt)
    } else {
        dflt
    };
    rv.set(v8::Integer::new(scope, val).into());
});

webidl_cb!(fn cb_list_long_set(scope, args) {
    let attr = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "start"
    } else {
        "value"
    };
    let Some(num) = args.get(0).number_value(scope) else {
        return;
    };
    let n = if num.is_finite() {
        (num.trunc() as i64) as i32
    } else {
        0
    };
    let this = args.this();
    let sak = istr(scope, b"setAttribute");
    if let Some(sf) = this.get(scope, sak.into()).and_then(as_fn) {
        let ak = v8::String::new(scope, attr).unwrap();
        let vs = v8::String::new(scope, &n.to_string()).unwrap();
        let _ = sf.call(scope, this.into(), &[ak.into(), vs.into()]);
    }
});

webidl_cb!(fn cb_list_str_get(scope, args, mut rv) {
    let this = args.this();
    let gak = istr(scope, b"getAttribute");
    let ak = istr(scope, b"type");
    let v = this
        .get(scope, gak.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, this.into(), &[ak.into()]))
        .filter(|v| !v.is_null_or_undefined())
        .unwrap_or_else(|| v8::String::empty(scope).into());
    rv.set(v);
});

webidl_cb!(fn cb_list_str_set(scope, args) {
    let Some(sv) = args.get(0).to_string(scope) else {
        return;
    };
    let this = args.this();
    let sak = istr(scope, b"setAttribute");
    if let Some(sf) = this.get(scope, sak.into()).and_then(as_fn) {
        let ak = istr(scope, b"type");
        let _ = sf.call(scope, this.into(), &[ak.into(), sv.into()]);
    }
});

webidl_cb!(fn cb_list_bool_get(scope, args, mut rv) {
    let attr = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "reversed"
    } else {
        "compact"
    };
    let this = args.this();
    let hak = istr(scope, b"hasAttribute");
    let ak = v8::String::new(scope, attr).unwrap();
    let v = this
        .get(scope, hak.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, this.into(), &[ak.into()]))
        .unwrap_or_else(|| v8::Boolean::new(scope, false).into());
    rv.set(v);
});

webidl_cb!(fn cb_list_bool_set(scope, args) {
    let attr = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "reversed"
    } else {
        "compact"
    };
    let this = args.this();
    let ak = v8::String::new(scope, attr).unwrap();
    if args.get(0).boolean_value(scope) {
        let sak = istr(scope, b"setAttribute");
        if let Some(sf) = this.get(scope, sak.into()).and_then(as_fn) {
            let empty = v8::String::empty(scope);
            let _ = sf.call(scope, this.into(), &[ak.into(), empty.into()]);
        }
    } else {
        let rak = istr(scope, b"removeAttribute");
        if let Some(rf) = this.get(scope, rak.into()).and_then(as_fn) {
            let _ = rf.call(scope, this.into(), &[ak.into()]);
        }
    }
});

fn is_generic_family(low: &str) -> bool {
    matches!(
        low,
        "serif"
            | "sans-serif"
            | "monospace"
            | "cursive"
            | "fantasy"
            | "system-ui"
            | "ui-serif"
            | "ui-sans-serif"
            | "ui-monospace"
            | "ui-rounded"
            | "emoji"
            | "math"
            | "fangsong"
            | "inherit"
            | "initial"
            | "unset"
            | "revert"
            | "revert-layer"
            | "default"
    )
}

fn is_css_ident(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^(?:-?[_a-zA-Z\u0080-\uFFFF]|--)[_a-zA-Z0-9\u0080-\uFFFF-]*$").unwrap()
    });
    re.is_match(s)
}

pub(super) fn canon_font_family(v: &str) -> Option<String> {
    static RE_FUNC: OnceLock<Regex> = OnceLock::new();
    let fn_re = RE_FUNC.get_or_init(|| Regex::new(r"(?i)var\(|env\(|attr\(").unwrap());
    if fn_re.is_match(v) {
        return Some(v.to_string());
    }
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' {
                if let Some(nx) = chars.next() {
                    cur.push(nx);
                }
            } else if c == q {
                quote = None;
            }
        } else if c == '"' || c == '\'' {
            quote = Some(c);
            cur.push(c);
        } else if c == ',' {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    if quote.is_some() {
        return Some(v.to_string());
    }
    parts.push(cur);
    let mut out = Vec::with_capacity(parts.len());
    for raw in parts {
        let p = raw.trim();
        if p.is_empty() {
            return Some(v.to_string());
        }
        let (name, quoted) = if p.starts_with('"') || p.starts_with('\'') {
            let q = p.chars().next().unwrap();
            if !p.ends_with(q) || p.len() < 2 {
                return Some(v.to_string());
            }
            let inner = &p[1..p.len() - 1];
            let mut unesc = String::with_capacity(inner.len());
            let mut it = inner.chars();
            while let Some(c) = it.next() {
                if c == '\\' {
                    if let Some(nx) = it.next() {
                        unesc.push(nx);
                    } else {
                        unesc.push('\\');
                    }
                } else {
                    unesc.push(c);
                }
            }
            (unesc, true)
        } else {
            let words: Vec<&str> = p.split_whitespace().collect();
            if !words.iter().all(|w| is_css_ident(w)) {
                return None;
            }
            (words.join(" "), false)
        };
        let low = name.to_ascii_lowercase();
        let is_gen = is_generic_family(&low);
        if (!quoted && is_gen) || (is_css_ident(&name) && !(quoted && is_gen)) {
            out.push(name);
        } else {
            let mut esc = String::with_capacity(name.len() + 2);
            esc.push('"');
            for c in name.chars() {
                if c == '"' || c == '\\' {
                    esc.push('\\');
                }
                esc.push(c);
            }
            esc.push('"');
            out.push(esc);
        }
    }
    Some(out.join(", "))
}

webidl_cb!(fn cb_css_font_family_canon(scope, args, mut rv) {
    let v = args.get(0).to_rust_string_lossy(scope);
match canon_font_family(&v) {
        Some(s) => {
            if let Some(js) = v8::String::new(scope, &s) {
                rv.set(js.into());
            } else {
                rv.set(v8::null(scope).into());
            }
        }
        None => rv.set(v8::null(scope).into()),
    }
});

pub fn install_list_reflect(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let def_acc = |sc: &mut v8::PinScope<'_, '_>,
                   cn: &str,
                   name: &str,
                   g: RawCb,
                   s: RawCb,
                   d: Option<i32>| {
        let Some(p) = proto_of(sc, global, cn) else {
            return;
        };
        let dv = d.map(|i| v8::Integer::new(sc, i).into());
        let gf = make_native_fn(sc, g, &format!("get {name}"), 0, dv);
        let sf = make_native_fn(sc, s, &format!("set {name}"), 1, dv);
        let nk: Local<Name> = v8::String::new(sc, name).unwrap().into();
        define_accessor(sc, p, nk, gf, sf);
    };
    def_acc(
        scope,
        "HTMLOListElement",
        "start",
        cb_list_long_get,
        cb_list_long_set,
        Some(0),
    );
    def_acc(
        scope,
        "HTMLOListElement",
        "reversed",
        cb_list_bool_get,
        cb_list_bool_set,
        Some(0),
    );
    def_acc(
        scope,
        "HTMLOListElement",
        "type",
        cb_list_str_get,
        cb_list_str_set,
        None,
    );
    def_acc(
        scope,
        "HTMLOListElement",
        "compact",
        cb_list_bool_get,
        cb_list_bool_set,
        Some(1),
    );
    def_acc(
        scope,
        "HTMLLIElement",
        "value",
        cb_list_long_get,
        cb_list_long_set,
        Some(1),
    );
    def_acc(
        scope,
        "HTMLLIElement",
        "type",
        cb_list_str_get,
        cb_list_str_set,
        None,
    );
    def_acc(
        scope,
        "HTMLUListElement",
        "type",
        cb_list_str_get,
        cb_list_str_set,
        None,
    );
    def_acc(
        scope,
        "HTMLUListElement",
        "compact",
        cb_list_bool_get,
        cb_list_bool_set,
        Some(1),
    );
    if let Some(f) = make_native_fn(
        scope,
        cb_css_font_family_canon,
        "_cssFontFamilyCanon",
        1,
        None,
    ) {
        install_hidden_val(scope, global, "_cssFontFamilyCanon", f.into());
    }
}
