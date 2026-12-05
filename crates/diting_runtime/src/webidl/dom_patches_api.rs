//! Native WebIDL DOM/HTML/CSS patch modules (Phase C3c-1).
//!
//! Replaces 4 `platform/` modules:
//! - `platform/ce_attr.impl.js` (`__diting_ceCapture`, `__diting_ceAttrInvoke`)
//! - `platform/nodelevel.impl.js` (`Node.prototype` prototype-chain dispatchers)
//! - `platform/htmlifaces.impl.js` (20 `HTML*Element` mints + descriptor borrows)
//! - `platform/cssnames.impl.js` (750 Chrome 157 camelCase CSS property names)

use super::convert::throw_type_error;
use super::finalize::{get_own_desc, get_proto, obj_helpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::value_families::{call_method, define_method_on, push_hide_list};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn dom_patches_external_refs() -> [RawCb; 5] {
    [
        cb_ce_capture,
        cb_ce_attr_invoke,
        cb_nodelevel_get,
        cb_nodelevel_set,
        cb_nodelevel_method,
    ]
}

// ---------------------------------------------------------------------------
// 1. Custom-element attribute reactions (ce_attr)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_ce_capture(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(defs_map) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let Ok(cls) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    let Some(proto) = cls
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ack = v8::String::new(scope, "attributeChangedCallback").unwrap();
    let Some(acc) = proto.get(scope, ack.into()) else {
        return;
    };
    if !acc.is_undefined() && !acc.is_function() {
        throw_type_error(
            scope,
            "Failed to execute 'define' on 'CustomElementRegistry': The \"attributeChangedCallback\" property of the provided constructor's prototype is not a function.",
        );
        return;
    }

    let out = v8::Array::new(scope, 0);
    if !acc.is_undefined() {
        let oak = v8::String::new(scope, "observedAttributes").unwrap();
        let Some(oa) = cls.get(scope, oak.into()) else {
            return;
        };
        if !oa.is_undefined() {
            let global = scope.get_current_context().global(scope);
            let ak = v8::String::new(scope, "Array").unwrap();
            let sk = v8::String::new(scope, "String").unwrap();
            let (Some(arr_ctor), Some(str_fn)) = (
                global
                    .get(scope, ak.into())
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                global.get(scope, sk.into()),
            ) else {
                return;
            };
            let Some(from_v) = call_method(scope, arr_ctor, "from", &[oa, str_fn]) else {
                return;
            };
            let Ok(from_arr) = Local::<v8::Array>::try_from(from_v) else {
                return;
            };
            let obs_set = v8::Set::new(scope);
            for i in 0..from_arr.length() {
                if let Some(item) = from_arr.get_index(scope, i) {
                    let _ = obs_set.add(scope, item);
                }
            }
            if obs_set.size() > 0 {
                let entry = v8::Array::new(scope, 2);
                entry.set_index(scope, 0, acc);
                entry.set_index(scope, 1, obs_set.into());
                let _ = defs_map.set(scope, cls.into(), entry.into());
                rv.set(obs_set.as_array(scope).into());
                return;
            }
        }
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_ce_attr_invoke(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(defs_map) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    if defs_map.size() == 0 {
        return;
    }
    let el = args.get(0);
    let global = scope.get_current_context().global(scope);
    let uk = v8::String::new(scope, "_ceUpgraded").unwrap();
    let upgraded = global
        .get(scope, uk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| f.call(scope, global.into(), &[el]))
        .is_some_and(|v| v.boolean_value(scope));
    if !upgraded {
        return;
    }
    let Ok(mut el_obj) = Local::<v8::Object>::try_from(el) else {
        return;
    };
    while let Ok(px) = Local::<v8::Proxy>::try_from(el_obj) {
        let Ok(t) = Local::<v8::Object>::try_from(px.get_target(scope)) else {
            return;
        };
        el_obj = t;
    }
    let Some(proto) = el_obj.get_prototype(scope) else {
        return;
    };
    let name = args.get(1);
    let old_val = args.get(2);
    let new_val = args.get(3);
    let ns_raw = args.get(4);

    let kv = defs_map.as_array(scope);
    let pk = v8::String::new(scope, "prototype").unwrap();
    let mut i = 0;
    while i + 1 < kv.length() {
        let (Some(cls_v), Some(entry_v)) = (kv.get_index(scope, i), kv.get_index(scope, i + 1))
        else {
            i += 2;
            continue;
        };
        i += 2;
        let Ok(cls) = Local::<v8::Object>::try_from(cls_v) else {
            continue;
        };
        let Some(cls_proto) = cls.get(scope, pk.into()) else {
            continue;
        };
        if !cls_proto.strict_equals(proto) {
            continue;
        }
        let Ok(entry) = Local::<v8::Array>::try_from(entry_v) else {
            continue;
        };
        let (Some(acc), Some(obs_set)) = (
            entry
                .get_index(scope, 0)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            entry
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
        ) else {
            continue;
        };
        if !obs_set.has(scope, name).unwrap_or(false) {
            continue;
        }
        let ns_v: Local<v8::Value> = if ns_raw.is_null_or_undefined() {
            v8::null(scope).into()
        } else {
            let s = ns_raw.to_rust_string_lossy(scope);
            if s.is_empty() {
                v8::null(scope).into()
            } else {
                v8::String::new(scope, &s).unwrap().into()
            }
        };
        v8::tc_scope!(let tc, scope);
        let _ = acc.call(tc, el, &[name, old_val, new_val, ns_v]);
        return;
    }
}

// ---------------------------------------------------------------------------
// 2. Node-level placement (nodelevel)
// ---------------------------------------------------------------------------

const NL_GETTERS: &[&str] = &[
    "nodeType",
    "nodeName",
    "parentNode",
    "parentElement",
    "firstChild",
    "lastChild",
    "previousSibling",
    "nextSibling",
    "childNodes",
    "ownerDocument",
    "isConnected",
];
const NL_ACCESSORS: &[&str] = &["nodeValue", "textContent"];
const NL_METHODS: &[&str] = &["cloneNode", "hasChildNodes"];
const NL_SUBCLASSES: &[&str] = &[
    "Text",
    "Comment",
    "CDATASection",
    "ProcessingInstruction",
    "Document",
    "DocumentFragment",
    "DocumentType",
    "ShadowRoot",
    "Attr",
];

/// Slot data layout for each lifted Node member: `[base_desc, map, cache_wm, node_proto]`.
fn nl_find_desc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let base_desc = Local::<v8::Object>::try_from(data.get_index(scope, 0)?).ok()?;
    let table = Local::<v8::Map>::try_from(data.get_index(scope, 1)?).ok()?;
    let cache = Local::<v8::Object>::try_from(data.get_index(scope, 2)?).ok()?;
    let np = data.get_index(scope, 3)?;

    let mut target = this;
    while let Ok(px) = Local::<v8::Proxy>::try_from(target) {
        let Ok(t) = Local::<v8::Object>::try_from(px.get_target(scope)) else {
            return Some(base_desc);
        };
        target = t;
    }
    let Some(proto) = target.get_prototype(scope) else {
        return Some(base_desc);
    };
    if !proto.is_object() || proto.is_null() {
        return Some(base_desc);
    }
    if let Some(hit) = wm_get(scope, cache, proto) {
        if !hit.is_undefined() {
            return if hit.is_null() {
                Some(base_desc)
            } else {
                Local::<v8::Object>::try_from(hit).ok()
            };
        }
    }
    let mut found: Option<Local<v8::Object>> = None;
    let mut cur = Some(proto);
    while let Some(p) = cur {
        if p.is_null() || p.strict_equals(np) {
            break;
        }
        if let Some(d) = table
            .get(scope, p)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            found = Some(d);
            break;
        }
        let Ok(po) = Local::<v8::Object>::try_from(p) else {
            break;
        };
        cur = po.get_prototype(scope);
    }
    let cached_val: Local<v8::Value> = found
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    wm_set(scope, cache, proto, cached_val);
    Some(found.unwrap_or(base_desc))
}

unsafe extern "C" fn cb_nodelevel_get(info: *const FunctionCallbackInfo) {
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
    let this = args.this();
    let Some(desc) = nl_find_desc(scope, data, this) else {
        return;
    };
    let gk = v8::String::new(scope, "get").unwrap();
    if let Some(gf) = desc
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(res) = gf.call(scope, this.into(), &[]) {
            rv.set(res);
        }
    }
}

unsafe extern "C" fn cb_nodelevel_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let Some(desc) = nl_find_desc(scope, data, this) else {
        return;
    };
    let sk = v8::String::new(scope, "set").unwrap();
    if let Some(sf) = desc
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = sf.call(scope, this.into(), &[args.get(0)]);
    }
}

unsafe extern "C" fn cb_nodelevel_method(info: *const FunctionCallbackInfo) {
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
    let this = args.this();
    let Some(desc) = nl_find_desc(scope, data, this) else {
        return;
    };
    let vk = v8::String::new(scope, "value").unwrap();
    if let Some(mf) = desc
        .get(scope, vk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mut call_args = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            call_args.push(args.get(i));
        }
        if let Some(res) = mf.call(scope, this.into(), &call_args) {
            rv.set(res);
        }
    }
}

// ---------------------------------------------------------------------------
// 3. HTML element interfaces (htmlifaces)
// ---------------------------------------------------------------------------

const HTML_IFACE_DEFS: &[(&str, &[&str])] = &[
    ("HTMLAreaElement", &["area"]),
    ("HTMLBaseElement", &["base"]),
    ("HTMLDListElement", &["dl"]),
    ("HTMLDirectoryElement", &["dir"]),
    ("HTMLEmbedElement", &["embed"]),
    ("HTMLFontElement", &["font"]),
    ("HTMLFrameElement", &["frame"]),
    ("HTMLMenuElement", &["menu"]),
    ("HTMLModElement", &["ins", "del"]),
    ("HTMLParamElement", &["param"]),
    ("HTMLQuoteElement", &["blockquote", "q"]),
    ("HTMLSourceElement", &["source"]),
    ("HTMLTimeElement", &["time"]),
    ("HTMLTitleElement", &["title"]),
    ("HTMLMapElement", &["map"]),
    ("HTMLMarqueeElement", &["marquee"]),
    ("HTMLMeterElement", &["meter"]),
    ("HTMLObjectElement", &["object"]),
    ("HTMLOutputElement", &["output"]),
    ("HTMLTrackElement", &["track"]),
];

// ---------------------------------------------------------------------------
// 4. Chrome 157 CSSStyleDeclaration 750 camelCase property names (cssnames)
// ---------------------------------------------------------------------------

const CSS_157_NAMES: &[&str] = &[
    "accentColor",
    "additiveSymbols",
    "alignContent",
    "alignItems",
    "alignSelf",
    "alignmentBaseline",
    "all",
    "anchorName",
    "anchorScope",
    "animation",
    "animationComposition",
    "animationDelay",
    "animationDirection",
    "animationDuration",
    "animationFillMode",
    "animationIterationCount",
    "animationName",
    "animationPlayState",
    "animationRange",
    "animationRangeEnd",
    "animationRangeStart",
    "animationTimeline",
    "animationTimingFunction",
    "animationTrigger",
    "appRegion",
    "appearance",
    "ascentOverride",
    "aspectRatio",
    "backdropFilter",
    "backfaceVisibility",
    "background",
    "backgroundAttachment",
    "backgroundBlendMode",
    "backgroundClip",
    "backgroundColor",
    "backgroundImage",
    "backgroundOrigin",
    "backgroundPosition",
    "backgroundPositionX",
    "backgroundPositionY",
    "backgroundRepeat",
    "backgroundSize",
    "basePalette",
    "baselineShift",
    "baselineSource",
    "blockSize",
    "border",
    "borderBlock",
    "borderBlockColor",
    "borderBlockEnd",
    "borderBlockEndColor",
    "borderBlockEndStyle",
    "borderBlockEndWidth",
    "borderBlockStart",
    "borderBlockStartColor",
    "borderBlockStartStyle",
    "borderBlockStartWidth",
    "borderBlockStyle",
    "borderBlockWidth",
    "borderBottom",
    "borderBottomColor",
    "borderBottomLeftRadius",
    "borderBottomRightRadius",
    "borderBottomStyle",
    "borderBottomWidth",
    "borderCollapse",
    "borderColor",
    "borderEndEndRadius",
    "borderEndStartRadius",
    "borderImage",
    "borderImageOutset",
    "borderImageRepeat",
    "borderImageSlice",
    "borderImageSource",
    "borderImageWidth",
    "borderInline",
    "borderInlineColor",
    "borderInlineEnd",
    "borderInlineEndColor",
    "borderInlineEndStyle",
    "borderInlineEndWidth",
    "borderInlineStart",
    "borderInlineStartColor",
    "borderInlineStartStyle",
    "borderInlineStartWidth",
    "borderInlineStyle",
    "borderInlineWidth",
    "borderLeft",
    "borderLeftColor",
    "borderLeftStyle",
    "borderLeftWidth",
    "borderRadius",
    "borderRight",
    "borderRightColor",
    "borderRightStyle",
    "borderRightWidth",
    "borderShape",
    "borderSpacing",
    "borderStartEndRadius",
    "borderStartStartRadius",
    "borderStyle",
    "borderTop",
    "borderTopColor",
    "borderTopLeftRadius",
    "borderTopRightRadius",
    "borderTopStyle",
    "borderTopWidth",
    "borderWidth",
    "bottom",
    "boxDecorationBreak",
    "boxShadow",
    "boxSizing",
    "breakAfter",
    "breakBefore",
    "breakInside",
    "bufferedRendering",
    "captionSide",
    "caretAnimation",
    "caretColor",
    "caretShape",
    "clear",
    "clip",
    "clipPath",
    "clipRule",
    "color",
    "colorInterpolation",
    "colorInterpolationFilters",
    "colorRendering",
    "colorScheme",
    "columnCount",
    "columnFill",
    "columnGap",
    "columnHeight",
    "columnRule",
    "columnRuleBreak",
    "columnRuleColor",
    "columnRuleInset",
    "columnRuleInsetCap",
    "columnRuleInsetCapEnd",
    "columnRuleInsetCapStart",
    "columnRuleInsetEnd",
    "columnRuleInsetJunction",
    "columnRuleInsetJunctionEnd",
    "columnRuleInsetJunctionStart",
    "columnRuleInsetStart",
    "columnRuleStyle",
    "columnRuleVisibilityItems",
    "columnRuleWidth",
    "columnSpan",
    "columnWidth",
    "columnWrap",
    "columns",
    "contain",
    "containIntrinsicBlockSize",
    "containIntrinsicHeight",
    "containIntrinsicInlineSize",
    "containIntrinsicSize",
    "containIntrinsicWidth",
    "container",
    "containerName",
    "containerType",
    "content",
    "contentVisibility",
    "cornerBlockEndShape",
    "cornerBlockStartShape",
    "cornerBottomLeftShape",
    "cornerBottomRightShape",
    "cornerBottomShape",
    "cornerEndEndShape",
    "cornerEndStartShape",
    "cornerInlineEndShape",
    "cornerInlineStartShape",
    "cornerLeftShape",
    "cornerRightShape",
    "cornerShape",
    "cornerStartEndShape",
    "cornerStartStartShape",
    "cornerTopLeftShape",
    "cornerTopRightShape",
    "cornerTopShape",
    "counterIncrement",
    "counterReset",
    "counterSet",
    "cursor",
    "cx",
    "cy",
    "d",
    "descentOverride",
    "direction",
    "display",
    "dominantBaseline",
    "dynamicRangeLimit",
    "emptyCells",
    "epubCaptionSide",
    "epubTextCombine",
    "epubTextEmphasis",
    "epubTextEmphasisColor",
    "epubTextEmphasisStyle",
    "epubTextOrientation",
    "epubTextTransform",
    "epubWordBreak",
    "epubWritingMode",
    "fallback",
    "fieldSizing",
    "fill",
    "fillOpacity",
    "fillRule",
    "filter",
    "flex",
    "flexBasis",
    "flexDirection",
    "flexFlow",
    "flexGrow",
    "flexLineCount",
    "flexShrink",
    "flexWrap",
    "float",
    "floodColor",
    "floodOpacity",
    "font",
    "fontDisplay",
    "fontFamily",
    "fontFeatureSettings",
    "fontKerning",
    "fontLanguageOverride",
    "fontOpticalSizing",
    "fontPalette",
    "fontSize",
    "fontSizeAdjust",
    "fontStretch",
    "fontStyle",
    "fontSynthesis",
    "fontSynthesisSmallCaps",
    "fontSynthesisStyle",
    "fontSynthesisWeight",
    "fontVariant",
    "fontVariantAlternates",
    "fontVariantCaps",
    "fontVariantEastAsian",
    "fontVariantEmoji",
    "fontVariantLigatures",
    "fontVariantNumeric",
    "fontVariantPosition",
    "fontVariationSettings",
    "fontWeight",
    "forcedColorAdjust",
    "frameSizing",
    "gap",
    "grid",
    "gridArea",
    "gridAutoColumns",
    "gridAutoFlow",
    "gridAutoRows",
    "gridColumn",
    "gridColumnEnd",
    "gridColumnGap",
    "gridColumnStart",
    "gridGap",
    "gridRow",
    "gridRowEnd",
    "gridRowGap",
    "gridRowStart",
    "gridTemplate",
    "gridTemplateAreas",
    "gridTemplateColumns",
    "gridTemplateRows",
    "height",
    "hyphenateCharacter",
    "hyphenateLimitChars",
    "hyphens",
    "imageOrientation",
    "imageRendering",
    "inherits",
    "initialLetter",
    "initialValue",
    "inlineSize",
    "inset",
    "insetBlock",
    "insetBlockEnd",
    "insetBlockStart",
    "insetInline",
    "insetInlineEnd",
    "insetInlineStart",
    "interactivity",
    "interestDelay",
    "interestDelayEnd",
    "interestDelayStart",
    "interpolateSize",
    "isolation",
    "justifyContent",
    "justifyItems",
    "justifySelf",
    "left",
    "letterSpacing",
    "lightingColor",
    "lineBreak",
    "lineGapOverride",
    "lineHeight",
    "listStyle",
    "listStyleImage",
    "listStylePosition",
    "listStyleType",
    "margin",
    "marginBlock",
    "marginBlockEnd",
    "marginBlockStart",
    "marginBottom",
    "marginInline",
    "marginInlineEnd",
    "marginInlineStart",
    "marginLeft",
    "marginRight",
    "marginTop",
    "marginTrim",
    "marker",
    "markerEnd",
    "markerMid",
    "markerStart",
    "mask",
    "maskClip",
    "maskComposite",
    "maskImage",
    "maskMode",
    "maskOrigin",
    "maskPosition",
    "maskRepeat",
    "maskSize",
    "maskType",
    "mathDepth",
    "mathShift",
    "mathStyle",
    "maxBlockSize",
    "maxHeight",
    "maxInlineSize",
    "maxWidth",
    "minBlockSize",
    "minHeight",
    "minInlineSize",
    "minWidth",
    "mixBlendMode",
    "navigation",
    "negative",
    "objectFit",
    "objectPosition",
    "objectViewBox",
    "offset",
    "offsetAnchor",
    "offsetDistance",
    "offsetPath",
    "offsetPosition",
    "offsetRotate",
    "opacity",
    "order",
    "orphans",
    "outline",
    "outlineColor",
    "outlineOffset",
    "outlineStyle",
    "outlineWidth",
    "overflow",
    "overflowAnchor",
    "overflowBlock",
    "overflowClipMargin",
    "overflowInline",
    "overflowWrap",
    "overflowX",
    "overflowY",
    "overlay",
    "overrideColors",
    "overscrollBehavior",
    "overscrollBehaviorBlock",
    "overscrollBehaviorInline",
    "overscrollBehaviorX",
    "overscrollBehaviorY",
    "pad",
    "padding",
    "paddingBlock",
    "paddingBlockEnd",
    "paddingBlockStart",
    "paddingBottom",
    "paddingInline",
    "paddingInlineEnd",
    "paddingInlineStart",
    "paddingLeft",
    "paddingRight",
    "paddingTop",
    "page",
    "pageBreakAfter",
    "pageBreakBefore",
    "pageBreakInside",
    "pageMarginSafety",
    "pageOrientation",
    "paintOrder",
    "perspective",
    "perspectiveOrigin",
    "placeContent",
    "placeItems",
    "placeSelf",
    "pointerEvents",
    "position",
    "positionAnchor",
    "positionArea",
    "positionTry",
    "positionTryFallbacks",
    "positionTryOrder",
    "positionVisibility",
    "prefix",
    "printColorAdjust",
    "quotes",
    "r",
    "range",
    "readingFlow",
    "readingOrder",
    "resize",
    "result",
    "right",
    "rotate",
    "rowGap",
    "rowRule",
    "rowRuleBreak",
    "rowRuleColor",
    "rowRuleInset",
    "rowRuleInsetCap",
    "rowRuleInsetCapEnd",
    "rowRuleInsetCapStart",
    "rowRuleInsetEnd",
    "rowRuleInsetJunction",
    "rowRuleInsetJunctionEnd",
    "rowRuleInsetJunctionStart",
    "rowRuleInsetStart",
    "rowRuleStyle",
    "rowRuleVisibilityItems",
    "rowRuleWidth",
    "rubyAlign",
    "rubyOverhang",
    "rubyPosition",
    "rule",
    "ruleBreak",
    "ruleColor",
    "ruleInset",
    "ruleInsetCap",
    "ruleInsetEnd",
    "ruleInsetJunction",
    "ruleInsetStart",
    "ruleOverlap",
    "ruleStyle",
    "ruleVisibilityItems",
    "ruleWidth",
    "rx",
    "ry",
    "scale",
    "scrollAxisLock",
    "scrollBehavior",
    "scrollInitialTarget",
    "scrollMargin",
    "scrollMarginBlock",
    "scrollMarginBlockEnd",
    "scrollMarginBlockStart",
    "scrollMarginBottom",
    "scrollMarginInline",
    "scrollMarginInlineEnd",
    "scrollMarginInlineStart",
    "scrollMarginLeft",
    "scrollMarginRight",
    "scrollMarginTop",
    "scrollMarkerGroup",
    "scrollPadding",
    "scrollPaddingBlock",
    "scrollPaddingBlockEnd",
    "scrollPaddingBlockStart",
    "scrollPaddingBottom",
    "scrollPaddingInline",
    "scrollPaddingInlineEnd",
    "scrollPaddingInlineStart",
    "scrollPaddingLeft",
    "scrollPaddingRight",
    "scrollPaddingTop",
    "scrollSnapAlign",
    "scrollSnapStop",
    "scrollSnapType",
    "scrollTargetGroup",
    "scrollTimeline",
    "scrollTimelineAxis",
    "scrollTimelineName",
    "scrollbarColor",
    "scrollbarGutter",
    "scrollbarWidth",
    "shapeImageThreshold",
    "shapeMargin",
    "shapeOutside",
    "shapeRendering",
    "size",
    "sizeAdjust",
    "speak",
    "speakAs",
    "src",
    "stopColor",
    "stopOpacity",
    "stroke",
    "strokeDasharray",
    "strokeDashoffset",
    "strokeLinecap",
    "strokeLinejoin",
    "strokeMiterlimit",
    "strokeOpacity",
    "strokeWidth",
    "suffix",
    "symbols",
    "syntax",
    "system",
    "tabSize",
    "tableLayout",
    "textAlign",
    "textAlignLast",
    "textAnchor",
    "textAutospace",
    "textBox",
    "textBoxEdge",
    "textBoxTrim",
    "textCombineUpright",
    "textDecoration",
    "textDecorationColor",
    "textDecorationInset",
    "textDecorationLine",
    "textDecorationSkipInk",
    "textDecorationStyle",
    "textDecorationThickness",
    "textEmphasis",
    "textEmphasisColor",
    "textEmphasisPosition",
    "textEmphasisStyle",
    "textFit",
    "textIndent",
    "textJustify",
    "textOrientation",
    "textOverflow",
    "textRendering",
    "textShadow",
    "textSizeAdjust",
    "textSpacingTrim",
    "textTransform",
    "textUnderlineOffset",
    "textUnderlinePosition",
    "textWrap",
    "textWrapMode",
    "textWrapStyle",
    "timelineScope",
    "timelineTrigger",
    "timelineTriggerActivationRange",
    "timelineTriggerActivationRangeEnd",
    "timelineTriggerActivationRangeStart",
    "timelineTriggerActiveRange",
    "timelineTriggerActiveRangeEnd",
    "timelineTriggerActiveRangeStart",
    "timelineTriggerName",
    "timelineTriggerSource",
    "top",
    "touchAction",
    "transform",
    "transformBox",
    "transformOrigin",
    "transformStyle",
    "transition",
    "transitionBehavior",
    "transitionDelay",
    "transitionDuration",
    "transitionProperty",
    "transitionTimingFunction",
    "translate",
    "triggerScope",
    "types",
    "unicodeBidi",
    "unicodeRange",
    "userSelect",
    "vectorEffect",
    "verticalAlign",
    "viewTimeline",
    "viewTimelineAxis",
    "viewTimelineInset",
    "viewTimelineName",
    "viewTransitionClass",
    "viewTransitionGroup",
    "viewTransitionName",
    "viewTransitionScope",
    "visibility",
    "webkitAlignContent",
    "webkitAlignItems",
    "webkitAlignSelf",
    "webkitAnimation",
    "webkitAnimationDelay",
    "webkitAnimationDirection",
    "webkitAnimationDuration",
    "webkitAnimationFillMode",
    "webkitAnimationIterationCount",
    "webkitAnimationName",
    "webkitAnimationPlayState",
    "webkitAnimationTimingFunction",
    "webkitAppRegion",
    "webkitAppearance",
    "webkitBackfaceVisibility",
    "webkitBackgroundClip",
    "webkitBackgroundOrigin",
    "webkitBackgroundSize",
    "webkitBorderAfter",
    "webkitBorderAfterColor",
    "webkitBorderAfterStyle",
    "webkitBorderAfterWidth",
    "webkitBorderBefore",
    "webkitBorderBeforeColor",
    "webkitBorderBeforeStyle",
    "webkitBorderBeforeWidth",
    "webkitBorderBottomLeftRadius",
    "webkitBorderBottomRightRadius",
    "webkitBorderEnd",
    "webkitBorderEndColor",
    "webkitBorderEndStyle",
    "webkitBorderEndWidth",
    "webkitBorderHorizontalSpacing",
    "webkitBorderImage",
    "webkitBorderRadius",
    "webkitBorderStart",
    "webkitBorderStartColor",
    "webkitBorderStartStyle",
    "webkitBorderStartWidth",
    "webkitBorderTopLeftRadius",
    "webkitBorderTopRightRadius",
    "webkitBorderVerticalSpacing",
    "webkitBoxAlign",
    "webkitBoxDecorationBreak",
    "webkitBoxDirection",
    "webkitBoxFlex",
    "webkitBoxOrdinalGroup",
    "webkitBoxOrient",
    "webkitBoxPack",
    "webkitBoxReflect",
    "webkitBoxShadow",
    "webkitBoxSizing",
    "webkitClipPath",
    "webkitColumnBreakAfter",
    "webkitColumnBreakBefore",
    "webkitColumnBreakInside",
    "webkitColumnCount",
    "webkitColumnGap",
    "webkitColumnRule",
    "webkitColumnRuleColor",
    "webkitColumnRuleStyle",
    "webkitColumnRuleWidth",
    "webkitColumnSpan",
    "webkitColumnWidth",
    "webkitColumns",
    "webkitFilter",
    "webkitFlex",
    "webkitFlexBasis",
    "webkitFlexDirection",
    "webkitFlexFlow",
    "webkitFlexGrow",
    "webkitFlexShrink",
    "webkitFlexWrap",
    "webkitFontFeatureSettings",
    "webkitFontSmoothing",
    "webkitHyphenateCharacter",
    "webkitJustifyContent",
    "webkitLineBreak",
    "webkitLineClamp",
    "webkitLocale",
    "webkitLogicalHeight",
    "webkitLogicalWidth",
    "webkitMarginAfter",
    "webkitMarginBefore",
    "webkitMarginEnd",
    "webkitMarginStart",
    "webkitMask",
    "webkitMaskBoxImage",
    "webkitMaskBoxImageOutset",
    "webkitMaskBoxImageRepeat",
    "webkitMaskBoxImageSlice",
    "webkitMaskBoxImageSource",
    "webkitMaskBoxImageWidth",
    "webkitMaskClip",
    "webkitMaskComposite",
    "webkitMaskImage",
    "webkitMaskOrigin",
    "webkitMaskPosition",
    "webkitMaskPositionX",
    "webkitMaskPositionY",
    "webkitMaskRepeat",
    "webkitMaskSize",
    "webkitMaxLogicalHeight",
    "webkitMaxLogicalWidth",
    "webkitMinLogicalHeight",
    "webkitMinLogicalWidth",
    "webkitOpacity",
    "webkitOrder",
    "webkitPaddingAfter",
    "webkitPaddingBefore",
    "webkitPaddingEnd",
    "webkitPaddingStart",
    "webkitPerspective",
    "webkitPerspectiveOrigin",
    "webkitPerspectiveOriginX",
    "webkitPerspectiveOriginY",
    "webkitPrintColorAdjust",
    "webkitRtlOrdering",
    "webkitRubyPosition",
    "webkitShapeImageThreshold",
    "webkitShapeMargin",
    "webkitShapeOutside",
    "webkitTapHighlightColor",
    "webkitTextCombine",
    "webkitTextDecorationsInEffect",
    "webkitTextEmphasis",
    "webkitTextEmphasisColor",
    "webkitTextEmphasisPosition",
    "webkitTextEmphasisStyle",
    "webkitTextFillColor",
    "webkitTextOrientation",
    "webkitTextSecurity",
    "webkitTextSizeAdjust",
    "webkitTextStroke",
    "webkitTextStrokeColor",
    "webkitTextStrokeWidth",
    "webkitTransform",
    "webkitTransformOrigin",
    "webkitTransformOriginX",
    "webkitTransformOriginY",
    "webkitTransformOriginZ",
    "webkitTransformStyle",
    "webkitTransition",
    "webkitTransitionDelay",
    "webkitTransitionDuration",
    "webkitTransitionProperty",
    "webkitTransitionTimingFunction",
    "webkitUserDrag",
    "webkitUserModify",
    "webkitUserSelect",
    "webkitWritingMode",
    "whiteSpace",
    "whiteSpaceCollapse",
    "widows",
    "width",
    "willChange",
    "windowDrag",
    "wordBreak",
    "wordSpacing",
    "wordWrap",
    "writingMode",
    "x",
    "y",
    "zIndex",
    "zoom",
];

// ---------------------------------------------------------------------------
// Top-level installer
// ---------------------------------------------------------------------------

pub fn install_dom_patches_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };

    // 1. ce_attr
    let defs_map = v8::Map::new(scope);
    let defs_slot = alloc_patch_slot(scope, global, defs_map.into());
    if let Some(f) = make_native_fn(
        scope,
        cb_ce_capture,
        "__diting_ceCapture",
        1,
        Some(defs_slot),
    ) {
        let k = v8::String::new(scope, "__diting_ceCapture").unwrap();
        let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        push_hide_list(scope, global, "__diting_ceCapture");
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_ce_attr_invoke,
        "__diting_ceAttrInvoke",
        5,
        Some(defs_slot),
    ) {
        let k = v8::String::new(scope, "__diting_ceAttrInvoke").unwrap();
        let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        push_hide_list(scope, global, "__diting_ceAttrInvoke");
    }

    // 2. nodelevel
    if let Some((_, np)) = get_proto(scope, global, "Node") {
        let all_names: Vec<(&str, u8)> = NL_GETTERS
            .iter()
            .map(|&n| (n, 0))
            .chain(NL_ACCESSORS.iter().map(|&n| (n, 1)))
            .chain(NL_METHODS.iter().map(|&n| (n, 2)))
            .collect();
        for (name, kind) in all_names {
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            let Some(base_desc) = get_own_desc(scope, &h, np, k) else {
                continue;
            };
            let table = v8::Map::new(scope);
            let Some(cache) = new_weak_map(scope, global) else {
                continue;
            };
            for &sub in NL_SUBCLASSES {
                let Some((_, sub_proto)) = get_proto(scope, global, sub) else {
                    continue;
                };
                if let Some(d) = get_own_desc(scope, &h, sub_proto, k) {
                    let _ = table.set(scope, sub_proto.into(), d.into());
                    let _ = sub_proto.delete(scope, k.into());
                }
            }
            let quad = v8::Array::new(scope, 4);
            quad.set_index(scope, 0, base_desc.into());
            quad.set_index(scope, 1, table.into());
            quad.set_index(scope, 2, cache.into());
            quad.set_index(scope, 3, np.into());
            let slot = alloc_patch_slot(scope, global, quad.into());
            match kind {
                0 => {
                    if let Some(gf) = make_native_fn(
                        scope,
                        cb_nodelevel_get,
                        &format!("get {name}"),
                        0,
                        Some(slot),
                    ) {
                        define_accessor(scope, &h, np, k, Some(gf), None, true, true);
                    }
                }
                1 => {
                    let gf = make_native_fn(
                        scope,
                        cb_nodelevel_get,
                        &format!("get {name}"),
                        0,
                        Some(slot),
                    );
                    let sf = make_native_fn(
                        scope,
                        cb_nodelevel_set,
                        &format!("set {name}"),
                        1,
                        Some(slot),
                    );
                    define_accessor(scope, &h, np, k, gf, sf, true, true);
                }
                _ => {
                    define_method_on(scope, np, name, 0, cb_nodelevel_method, Some(slot));
                }
            }
        }
    }

    // 3. htmlifaces
    let hik = v8::String::new(scope, "_htmlInterface").unwrap();
    if let Some(hi_fn) = global
        .get(scope, hik.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        for &(name, tags) in HTML_IFACE_DEFS {
            let nk = v8::String::new(scope, name).unwrap();
            if global
                .get(scope, nk.into())
                .is_some_and(|v| v.is_function())
            {
                continue;
            }
            let tag_arr = v8::Array::new(scope, tags.len() as i32);
            for (i, &t) in tags.iter().enumerate() {
                tag_arr.set_index(scope, i as u32, v8::String::new(scope, t).unwrap().into());
            }
            if let Some(ctor) = hi_fn.call(scope, global.into(), &[nk.into(), tag_arr.into()]) {
                let _ = global.define_own_property(
                    scope,
                    nk.into(),
                    ctor,
                    PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
    let copy_own = |sc: &mut v8::PinScope<'_, '_>,
                    dst_name: &str,
                    src_proto: Local<v8::Object>,
                    props: &[&str]| {
        let Some((_, dst_proto)) = get_proto(sc, global, dst_name) else {
            return;
        };
        let Some(hh) = obj_helpers(sc, global) else {
            return;
        };
        for &m in props {
            let mk: Local<Name> = v8::String::new(sc, m).unwrap().into();
            if dst_proto.has_own_property(sc, mk).unwrap_or(false) {
                continue;
            }
            if let Some(d) = get_own_desc(sc, &hh, src_proto, mk) {
                let _ = hh.def.call(
                    sc,
                    hh.object.into(),
                    &[dst_proto.into(), mk.into(), d.into()],
                );
            }
        }
    };
    if let Some((_, btn_proto)) = get_proto(scope, global, "HTMLButtonElement") {
        let cv_props = [
            "willValidate",
            "validity",
            "validationMessage",
            "checkValidity",
            "reportValidity",
            "setCustomValidity",
        ];
        for dst in [
            "HTMLObjectElement",
            "HTMLOutputElement",
            "HTMLFieldSetElement",
        ] {
            copy_own(scope, dst, btn_proto, &cv_props);
        }
        copy_own(scope, "HTMLObjectElement", btn_proto, &["form"]);
        copy_own(scope, "HTMLOutputElement", btn_proto, &["form", "labels"]);
        copy_own(scope, "HTMLMeterElement", btn_proto, &["labels"]);
    }
    if let Some((_, a_proto)) = get_proto(scope, global, "HTMLAnchorElement") {
        copy_own(
            scope,
            "HTMLAreaElement",
            a_proto,
            &[
                "href", "protocol", "username", "password", "host", "hostname", "port", "pathname",
                "search", "hash", "origin",
            ],
        );
    }

    // 4. cssnames
    let cnk = v8::String::new(scope, "__diting_cssNames").unwrap();
    if let Some(cn) = global
        .get(scope, cnk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let lk = v8::String::new(scope, "list").unwrap();
        let sk = v8::String::new(scope, "set").unwrap();
        let list_opt = cn
            .get(scope, lk.into())
            .and_then(|v| Local::<v8::Array>::try_from(v).ok());
        let set_opt = cn
            .get(scope, sk.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok());
        if let (Some(list), Some(set)) = (list_opt, set_opt) {
            let len_k = v8::String::new(scope, "length").unwrap();
            let _ = list.set(scope, len_k.into(), v8::Integer::new(scope, 0).into());
            for (i, &n) in CSS_157_NAMES.iter().enumerate() {
                let ns: Local<v8::Value> = v8::String::new(scope, n).unwrap().into();
                list.set_index(scope, i as u32, ns);
                let _ = set.add(scope, ns);
            }
        }
    }
}
