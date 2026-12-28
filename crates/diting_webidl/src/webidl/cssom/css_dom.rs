//! Native Rust implementations of 4 CSS/DOM/list JS files:
//! - `css_names.js` (`_cssCamelToKebab`, `_cssKebabToCamel`, `_CSS_PROPERTY_NAMES`, `_CSS_PROP_SET`, `__diting_cssNames`)
//! - `css_decl_door.js` (`_cssDeclAccepted`)
//! - `dataset_style.js` (`DOMStringMap`, `_domStringMapKey`, `_styleProxy`)
//! - `list_reflect.js` (`HTMLOListElement`, `HTMLLIElement`, `HTMLUListElement`, `_cssFontFamilyCanon`)

use crate::webidl::core::convert::throw_type_error as fail;
use crate::webidl::core::v8_helpers::{rv_opt, set_istr};
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_set, istr, priv_get, priv_key_bytes, priv_set, webidl_cb,
};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn};
use crate::webidl::html::htmlelement_api::get_own_desc;
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, proto_of, read_patch_slot,
};
use regex::Regex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use v8::{Local, Name};

static ANY_PAGE_RULE: AtomicBool = AtomicBool::new(false);

crate::webidl::core::v8_util::ext_refs!(=>
    cb_dom_string_map_ctor, cb_sp_get, cb_sp_set, cb_sp_has, cb_sp_own_keys, cb_sp_gopd,
    cb_list_long_get, cb_list_long_set, cb_list_str_get, cb_list_str_set, cb_list_bool_get,
    cb_list_bool_set, cb_page_desc_get, cb_page_desc_set,
);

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

pub(crate) fn camel_to_kebab(s: &str) -> String {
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
        if c == '-'
            && let Some(&next) = chars.peek()
            && next.is_ascii_lowercase()
        {
            chars.next();
            out.push(next.to_ascii_uppercase());
            continue;
        }
        out.push(c);
    }
    out
}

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
    priv_set(scope, global, b"diting#g:cssNames", holder.into());

    install_hidden_val(scope, global, "_CSS_PROPERTY_NAMES", list.into());
    install_hidden_val(scope, global, "_CSS_PROP_SET", set.into());
}

// ---------------------------------------------------------------------------
// 2. css_decl_door.js
// ---------------------------------------------------------------------------

#[rustfmt::skip]
fn is_css_length_prop(name: &str) -> bool {
    matches!(
        name,
        "left" | "right" | "top" | "bottom" | "inset" | "inset-inline" | "inset-inline-start"
        | "inset-inline-end" | "inset-block" | "inset-block-start" | "inset-block-end" | "width"
        | "height" | "min-width" | "min-height" | "max-width" | "max-height" | "inline-size"
        | "block-size" | "min-inline-size" | "min-block-size" | "max-inline-size"
        | "max-block-size" | "margin" | "margin-top" | "margin-right" | "margin-bottom"
        | "margin-left" | "margin-inline" | "margin-inline-start" | "margin-inline-end"
        | "margin-block" | "margin-block-start" | "margin-block-end" | "padding" | "padding-top"
        | "padding-right" | "padding-bottom" | "padding-left" | "padding-inline"
        | "padding-inline-start" | "padding-inline-end" | "padding-block"
        | "padding-block-start" | "padding-block-end" | "border-width" | "border-top-width"
        | "border-right-width" | "border-bottom-width" | "border-left-width" | "gap" | "row-gap"
        | "column-gap" | "grid-row-gap" | "grid-column-gap" | "text-indent" | "letter-spacing"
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

#[rustfmt::skip]
fn is_non_negative_css_length_prop(name: &str) -> bool {
    matches!(
        name,
        "width" | "height" | "min-width" | "min-height" | "max-width" | "max-height"
        | "inline-size" | "block-size" | "min-inline-size" | "min-block-size"
        | "max-inline-size" | "max-block-size" | "padding" | "padding-top" | "padding-right"
        | "padding-bottom" | "padding-left" | "padding-inline" | "padding-inline-start"
        | "padding-inline-end" | "padding-block" | "padding-block-start" | "padding-block-end"
        | "border-width" | "border-top-width" | "border-right-width" | "border-bottom-width"
        | "border-left-width" | "gap" | "row-gap" | "column-gap" | "grid-row-gap"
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
        return super::css_decl::helpers::is_valid_var_syntax(v);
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

pub(crate) fn fast_simple_canonical_selector(raw: &str) -> Option<String> {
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

pub(crate) fn css_decl_accepted_rust(name: &str, value: &str) -> bool {
    if name.is_empty() || name.starts_with("--") || !is_css_length_prop(name) {
        return true;
    }
    css_length_value_ok(value, !is_non_negative_css_length_prop(name))
}

// ---------------------------------------------------------------------------
// 3. dataset_style.js (DOMStringMap + _styleProxy)
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_dom_string_map_ctor(scope, global, args) {
    let key_slot = args.data().int32_value(scope).unwrap_or(-1);
    let ctor_global = if let Some(c) = args.this().get_creation_context(scope) {
        c.global(scope)
    } else {
        global
    };
    let ok = priv_get(scope, ctor_global, PRIV_DSM_KEY)
        .or_else(|| read_patch_slot(scope, ctor_global, key_slot))
        .map(|k| args.get(0).strict_equals(k))
        .unwrap_or(false);
    if !ok {
        fail(
            scope,
            "Failed to construct 'DOMStringMap': Illegal constructor",
        );
    }
});

fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn sp_pull<'s>(scope: &mut v8::PinScope<'s, '_>, t: Local<'s, v8::Object>) {
    super::css_decl::css_decl_pull(scope, t);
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
    if let Some(pset) = global.get(scope, psk.into()).and_then(as_set)
        && pset.has(scope, p) == Some(true)
    {
        return Some(ps.to_string());
    }
    // CSSOM dashed attributes (e.g. `style['font-size']`) and `-webkit-*` camelCase.
    if ps.contains('-')
        && !ps.starts_with("--")
        && ps == ps.to_ascii_lowercase()
        && super::css_decl::helpers::is_known_css_property(ps, None)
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
        if super::css_decl::helpers::is_known_css_property(&kebab, rk.as_deref()) {
            return Some(kebab);
        }
    }
    None
}

fn is_csp_cssom_wrapped(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> bool {
    let Some(proto) = super::css_decl::css_decl_proto(scope, global) else {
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
    let k = if name.is_ascii() {
        istr(scope, name.as_bytes())
    } else {
        v8::String::new(scope, name)?
    };
    obj.get(scope, k.into())
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
}

webidl_cb!(fn cb_sp_get(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    if p.is_symbol() {
        rv_opt(&mut rv, t.get(scope, p));
        return None;
    }
    let is_page = ANY_PAGE_RULE.load(Ordering::Relaxed)
        && t.has_own_property(scope, istr(scope, b"_ruleKind").into()) == Some(true)
        && get_prop_str(scope, t, "_ruleKind").as_deref() == Some("page");
    if let Ok(p_str) = Local::<v8::String>::try_from(p) {
        let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 128];
        let ps = p_str.to_rust_cow_lossy(scope, &mut buf);
        if is_page && ps.as_ref() == "cssFloat" {
            rv.set_undefined();
            return None;
        }
        if CSS_PROPERTY_NAMES.binary_search(&ps.as_ref()).is_ok()
            && super::css_decl::has_decl_state(scope, t)
        {
            if is_page
                && !super::css_decl::helpers::prop_allowed_in_rule_kind(
                    Some("page"),
                    &camel_to_kebab(ps.as_ref()),
                )
            {
                rv.set_undefined();
                return None;
            }
            let global = scope.get_current_context().global(scope);
            let out = super::css_decl::get_property_value_direct(scope, global, t, &ps);
            rv.set(out.into());
            return None;
        }
    }
    if t.has(scope, p) == Some(true) {
        rv_opt(&mut rv, t.get(scope, p));
        return None;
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
            rv.set_undefined();
            return None;
        }
        let ik = istr(scope, b"item");
        if let Some(itf) = t.get(scope, ik.into()).and_then(as_fn) {
            let iv = v8::Integer::new_from_unsigned(scope, idx);
            rv_opt(&mut rv, itf.call(scope, t.into(), &[iv.into()]));
        }
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let Some(css_key) = sp_is_css_idl_attr(scope, global, t, p, &ps) else {
        rv.set_undefined();
        return None;
    };
    if is_page && !super::css_decl::helpers::prop_allowed_in_rule_kind(Some("page"), &css_key) {
        rv.set_undefined();
        return None;
    }
    if super::css_decl::has_decl_state(scope, t) {
        let out = super::css_decl::get_property_value_direct(scope, global, t, &css_key);
        rv.set(out.into());
        return None;
    }
    let gk = istr(scope, b"getPropertyValue");
    if let Some(gf) = t.get(scope, gk.into()).and_then(as_fn) {
        let ckv = v8::String::new(scope, &css_key).unwrap();
        rv_opt(&mut rv, gf.call(scope, t.into(), &[ckv.into()]));
    }
});

webidl_cb!(fn cb_sp_set(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
    let v = args.get(2);
    if p.is_symbol() {
        t.set(scope, p, v);
        rv.set_bool(true);
        return None;
    }
    if let Ok(p_str) = Local::<v8::String>::try_from(p) {
        let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 128];
        let ps = p_str.to_rust_cow_lossy(scope, &mut buf);
        if ps.as_ref() == "cssText" {
            t.set(scope, p, v);
            rv.set_bool(true);
            return None;
        }
        if CSS_PROPERTY_NAMES.binary_search(&ps.as_ref()).is_ok()
            && super::css_decl::has_decl_state(scope, t)
        {
            let global = scope.get_current_context().global(scope);
            if !super::css_decl::decl_has_owner(scope, t)
                || !is_csp_cssom_wrapped(scope, global)
            {
                super::css_decl::set_property_direct(scope, global, t, &ps, v);
            } else {
                let spk = istr(scope, b"setProperty");
                if let Some(sf) = t.get(scope, spk.into()).and_then(as_fn) {
                    let _ = sf.call(scope, t.into(), &[p, v]);
                }
            }
            rv.set_bool(true);
            return None;
        }
    }
    let ps = p.to_rust_string_lossy(scope);
    if ps == "cssText" {
        t.set(scope, p, v);
        rv.set_bool(true);
        return None;
    }
    if is_digits(&ps) {
        rv.set_bool(true);
        return None;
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
        rv.set_bool(true);
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let Some(css_key) = sp_is_css_idl_attr(scope, global, t, p, &ps) else {
        let _ = t.set(scope, p, v);
        rv.set_bool(true);
        return None;
    };
    if super::css_decl::has_decl_state(scope, t)
        && (!super::css_decl::decl_has_owner(scope, t)
            || !is_csp_cssom_wrapped(scope, global))
    {
        super::css_decl::set_property_direct(scope, global, t, &css_key, v);
        rv.set_bool(true);
        return None;
    }
    let spk = istr(scope, b"setProperty");
    if let Some(sf) = t.get(scope, spk.into()).and_then(as_fn) {
        let ckv = v8::String::new(scope, &css_key).unwrap();
        let _ = sf.call(scope, t.into(), &[ckv.into(), v]);
    }
    rv.set_bool(true);
});

webidl_cb!(fn cb_sp_has(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let p = args.get(1);
if !p.is_string() {
        let hit = t.has(scope, p).unwrap_or(false);
        rv.set_bool(hit);
        return None;
    }
    if sp_in_proto(scope, t, p) {
        rv.set_bool(true);
        return None;
    }
    sp_pull(scope, t);
    let ps = p.to_rust_string_lossy(scope);
    let kebab = camel_to_kebab(&ps);
    if super::css_decl::with_decl_state(scope, t, |st| st.contains_key(&kebab))
        .unwrap_or(false)
    {
        rv.set_bool(true);
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let psk = istr(scope, b"_CSS_PROP_SET");
    if let Some(pset) = global.get(scope, psk.into()).and_then(as_set) {
        let camel = kebab_to_camel(&ps);
        let in_camel = v8::String::new(scope, &camel)
            .is_some_and(|cs| pset.has(scope, cs.into()) == Some(true));
        if pset.has(scope, p) == Some(true) || in_camel {
            rv.set_bool(true);
            return None;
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
    rv.set_bool(hit);
});

webidl_cb!(fn cb_sp_own_keys(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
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
            return None;
        }
        names.push(i.to_string());
    }
    let global = scope.get_current_context().global(scope);
    let pnk = istr(scope, b"_CSS_PROPERTY_NAMES");
    if let Some(arr) = global.get(scope, pnk.into()).and_then(as_arr) {
        let arr_len = arr.length().min(MAX_CSS_OWN_KEYS);
        for i in 0..arr_len {
            if (i & 1023) == 1023 && scope.is_execution_terminating() {
                return None;
            }
            if let Some(v) = arr.get_index(scope, i) {
                let s = v.to_rust_string_lossy(scope);
                if seen.insert(s.clone()) {
                    names.push(s);
                }
            }
        }
    }
    let extra_keys: Vec<String> = super::css_decl::with_decl_state(scope, t, |st| {
        st.entries
            .iter()
            .take(MAX_CSS_OWN_KEYS as usize)
            .map(|(k, _, _)| kebab_to_camel(k))
            .collect()
    })
    .unwrap_or_default();
    for camel in extra_keys {
        if seen.insert(camel.clone()) {
            names.push(camel);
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

webidl_cb!(fn cb_sp_gopd(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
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
        return None;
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
        if let Ok(idx) = ps.parse::<u32>()
            && idx < len {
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
                return None;
            }
    }
    let kebab = camel_to_kebab(&ps);
    let in_props = super::css_decl::with_decl_state(scope, t, |st| st.contains_key(&kebab))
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
        rv.set_undefined();
    }
});

const PRIV_STYLE_PROXY_HANDLER: &str = "diting:style_proxy_handler";

pub(crate) fn wrap_style_proxy_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    decl: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = priv_key_bytes(scope, PRIV_STYLE_PROXY_HANDLER.as_bytes());
    let handler = global.get_private(scope, pk).and_then(as_obj)?;
    crate::webidl::core::dispatch::new_platform_proxy(scope, decl, handler).map(Into::into)
}

pub(crate) const PRIV_DSM_CTOR: &[u8] = b"diting#g:dsmCtor";
pub(crate) const PRIV_DSM_KEY: &[u8] = b"diting#g:dsmKey";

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
            let _cb_d_0: v8::Local<v8::Value> =
                crate::webidl::core::v8_util::istr(scope, b"DOMStringMap").into();
            if let Some(tg) = make_native_fn(
                scope,
                crate::webidl::core::v8_util::cb_ret_data,
                "get [Symbol.toStringTag]",
                0,
                Some(_cb_d_0),
            ) {
                let sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
                define_accessor(scope, proto, sym, Some(tg), None);
            }
        }
        set_istr(scope, global, b"DOMStringMap", ctor.into());
        priv_set(scope, global, PRIV_DSM_CTOR, ctor.into());
    }
    install_hidden_val(scope, global, "_domStringMapKey", key_obj.into());
    priv_set(scope, global, PRIV_DSM_KEY, key_obj.into());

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
    let pk_h = priv_key_bytes(scope, PRIV_STYLE_PROXY_HANDLER.as_bytes());
    let _ = global.set_private(scope, pk_h, handler.into());
}

const PRIV_PAGE_DESC_PROTO: &str = "diting:css_page_desc_proto";

webidl_cb!(fn cb_page_desc_get(scope, args, mut rv) {
    let prop = args.data().to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    if let Some(raw) = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, args.this()) {
        let out = super::css_decl::get_property_value_direct(scope, global, raw, &prop);
        rv.set(out.into());
    } else {
        rv.set(v8::String::empty(scope).into());
    }
});

webidl_cb!(fn cb_page_desc_set(scope, args) {
    let prop = args.data().to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    if let Some(raw) = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, args.this()) {
        super::css_decl::set_property_direct(scope, global, raw, &prop, args.get(0));
    }
});

pub(crate) fn apply_page_descriptors_proto(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw: Local<'_, v8::Object>,
) {
    ANY_PAGE_RULE.store(true, Ordering::Relaxed);
    let pk = priv_key_bytes(scope, PRIV_PAGE_DESC_PROTO.as_bytes());
    let proto = if let Some(existing) = global.get_private(scope, pk).and_then(as_obj) {
        existing
    } else {
        let Some(base) = proto_of(scope, global, "CSSStyleDeclaration") else {
            return;
        };
        let p = v8::Object::with_prototype_and_properties(scope, base.into(), &[], &[]);
        const PAGE_PROPS: &[(&str, &str)] = &[
            ("margin", "margin"),
            ("page-orientation", "page-orientation"),
            ("pageOrientation", "page-orientation"),
            ("size", "size"),
            ("margin-left", "margin-left"),
            ("marginLeft", "margin-left"),
            ("margin-right", "margin-right"),
            ("marginRight", "margin-right"),
            ("margin-top", "margin-top"),
            ("marginTop", "margin-top"),
            ("margin-bottom", "margin-bottom"),
            ("marginBottom", "margin-bottom"),
        ];
        for &(js_name, css_name) in PAGE_PROPS {
            let dv: Local<v8::Value> = v8::String::new(scope, css_name).unwrap().into();
            let gf = make_native_fn(
                scope,
                cb_page_desc_get,
                &format!("get {js_name}"),
                0,
                Some(dv),
            );
            let sf = make_native_fn(
                scope,
                cb_page_desc_set,
                &format!("set {js_name}"),
                1,
                Some(dv),
            );
            let kn: Local<Name> = v8::String::new(scope, js_name).unwrap().into();
            define_accessor(scope, p, kn, gf, sf);
        }
        let _ = global.set_private(scope, pk, p.into());
        p
    };
    let _ = raw.set_prototype(scope, proto.into());
}

fn fast_iframe_base_uri(scope: &mut v8::PinScope<'_, '_>, rid: u32) -> Option<String> {
    if rid == 0 {
        return None;
    }
    let (_, Some(iwin)) = crate::dom_wrapper::lookup_creation_realm(scope, rid)? else {
        return None;
    };
    priv_get(scope, iwin, b"diting#iframeUrl")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "about:srcdoc" && s != "about:blank" && s.contains("://"))
}

pub(crate) fn decl_owner_base_uri(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<String> {
    // Fast path: when no `<base>` element exists in `DomTree`, resolve the
    // owning document's URL directly in Rust for main-document and live-iframe
    // elements (avoiding JS `owner.ownerDocument` + `doc.baseURI` getters on
    // every `el.style.<prop> = ...` mutation).
    if let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, owner)
        && nid >= 0
        && let Some(walk) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            if h.0.may_have_base() {
                return None;
            }
            if h.is_connected(nid) {
                return Some((true, -1i32));
            }
            let view = h.0.read_view();
            let has_shadow = view.has_shadow_roots();
            let mut cur = diting_dom::NodeId::new(nid as u32);
            for _ in 0..256 {
                if let Some(p) = view.get(cur).and_then(|n| n.parent) {
                    cur = p;
                    continue;
                }
                if has_shadow && let Some(host) = view.shadow_host(cur) {
                    cur = host;
                    continue;
                }
                break;
            }
            Some((false, cur.raw() as i32))
        })
        .flatten()
    {
        if walk.0 {
            if let Some(u) = crate::document::document_url(scope).filter(|s| !s.is_empty()) {
                return Some(u);
            }
        } else if crate::webidl::core::v8_util::owner_doc_get(scope, owner.into()).is_none() {
            if walk.1 >= 0 && crate::dom_wrapper::is_doc_root_nid(scope, walk.1) {
                if let Some(rid) = crate::dom_wrapper::iframe_root_realm_fast(scope, walk.1)
                    && let Some(u) = fast_iframe_base_uri(scope, rid)
                {
                    return Some(u);
                }
            } else {
                let rid = crate::dom_wrapper::node_creation_realm(scope, nid);
                if rid != 0 {
                    if let Some(u) = fast_iframe_base_uri(scope, rid) {
                        return Some(u);
                    }
                } else if matches!(
                    crate::dom_wrapper::cached_realm_doc_flags(scope),
                    Some((0, _))
                ) && let Some(u) =
                    crate::document::document_url(scope).filter(|s| !s.is_empty())
                {
                    return Some(u);
                }
            }
        }
    }
    let odk = istr(scope, b"ownerDocument");
    let doc = owner.get(scope, odk.into()).and_then(as_obj).or_else(|| {
        let global = scope.get_current_context().global(scope);
        let dk = istr(scope, b"document");
        global.get(scope, dk.into()).and_then(as_obj)
    })?;
    get_prop_str(scope, doc, "baseURI").or_else(|| get_prop_str(scope, doc, "URL"))
}

pub(crate) fn owner_style_has_url(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
) -> bool {
    if let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, owner)
        && nid >= 0
        && let Some(Some(s)) =
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.get_attribute_ns(nid, "", "style"))
    {
        return s
            .as_bytes()
            .windows(4)
            .any(|w| w.eq_ignore_ascii_case(b"url("));
    }
    false
}

pub(crate) fn inline_url_prop_resolved(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Value>,
    prop: &str,
) -> Option<String> {
    let eo = as_obj(el)?;
    let sk = istr(scope, b"_style");
    let style_obj = eo.get(scope, sk.into()).and_then(as_obj)?;
    super::css_decl::css_decl_pull(scope, style_obj);
    let (raw_val, saved_base) = super::css_decl::with_decl_state(scope, style_obj, |st| {
        let v = st.get(prop)?.to_string();
        let b = st.url_bases.get(prop)?.clone();
        Some((v, b))
    })
    .flatten()?;
    if raw_val.is_empty() || saved_base.is_empty() {
        return None;
    }
    Some(super::css_decl::serialize::resolve_css_urls_with_base(
        &raw_val,
        &saved_base,
    ))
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
    rv.set_int32(val);
});

webidl_cb!(fn cb_list_long_set(scope, args) -> Option<()> {
    let attr = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "start"
    } else {
        "value"
    };
    let num = args.get(0).number_value(scope)?;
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

webidl_cb!(fn cb_list_str_set(scope, args) -> Option<()> {
    let sv = args.get(0).to_string(scope)?;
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

#[rustfmt::skip]
fn is_generic_family(low: &str) -> bool {
    matches!(
        low,
        "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy" | "system-ui" | "ui-serif"
        | "ui-sans-serif" | "ui-monospace" | "ui-rounded" | "emoji" | "math" | "fangsong"
        | "inherit" | "initial" | "unset" | "revert" | "revert-layer" | "default"
    )
}

fn is_css_ident(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^(?:-?[_a-zA-Z\u0080-\uFFFF]|--)[_a-zA-Z0-9\u0080-\uFFFF-]*$").unwrap()
    });
    re.is_match(s)
}

pub(crate) fn canon_font_family(v: &str) -> Option<String> {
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
        let is_wide_kw = matches!(
            low.as_str(),
            "initial" | "inherit" | "unset" | "default" | "revert" | "revert-layer" | "revert-rule"
        );
        // CSS Fonts 4 / CSSOM: unquote a family-name iff it is a single-space-
        // separated sequence of valid CSS idents (no double spaces or leading/
        // trailing whitespace), and when single-word is neither a generic
        // keyword nor a CSS-wide/reserved keyword (`font-family-serialization-001.html`).
        let can_unquote_ident_seq = !name.is_empty()
            && !name.starts_with(' ')
            && !name.ends_with(' ')
            && !name.contains("  ")
            && name.split(' ').all(|w| !w.is_empty() && is_css_ident(w))
            && (name.contains(' ') || (!is_gen && !is_wide_kw));
        if (!quoted && is_gen) || can_unquote_ident_seq {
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
}
