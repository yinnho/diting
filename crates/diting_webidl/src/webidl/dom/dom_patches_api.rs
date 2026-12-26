//! Native WebIDL DOM/HTML/CSS patch modules (Phase C3c-1).
//!
//! Replaces 4 `platform/` modules:
//! - `platform/ce_attr.impl.js` (`__diting_ceCapture`, `__diting_ceAttrInvoke`)
//! - `platform/nodelevel.impl.js` (`Node.prototype` prototype-chain dispatchers)
//! - `platform/htmlifaces.impl.js` (20 `HTML*Element` mints + descriptor borrows)
//! - `platform/cssnames.impl.js` (750 Chrome 157 camelCase CSS property names)

pub(crate) mod nodelevel;

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_map, as_obj, as_set, idx_fn, idx_set, istr, priv_get_obj, priv_set, webidl_cb,
};
use crate::webidl::finalize::finalize_core::{get_own_desc, get_proto, obj_helpers};
use crate::webidl::finalize::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot};
use nodelevel::{
    cb_nodelevel_get, cb_nodelevel_method, cb_nodelevel_set, install_owner_docs_hook_and_nodelevel,
};
use v8::{Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_ce_capture, cb_ce_attr_invoke, cb_nodelevel_get, cb_nodelevel_set, cb_nodelevel_method,
    cb_reflect_url_get, cb_reflect_url_set,
);

webidl_cb!(fn cb_reflect_url_get(scope, global, args, mut rv) {
    let attr = args.data().to_rust_string_lossy(scope);
    let Some(ak) = v8::String::new(scope, &attr) else {
        return;
    };
    let Some(raw) = crate::webidl::fetch::blob_form::call_method(
        scope,
        args.this(),
        "getAttribute",
        &[ak.into()],
    )
    .filter(|v| v.is_string())
    .map(|v| v.to_rust_string_lossy(scope)) else {
        rv.set(v8::String::empty(scope).into());
        return;
    };
    let base = crate::webidl::fetch::blob_form::get_prop(scope, args.this(), "baseURI")
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .or_else(|| {
            crate::webidl::core::v8_util::prop_obj(scope, global, "document")
                .and_then(|d| crate::webidl::fetch::blob_form::get_prop(scope, d, "baseURI"))
                .filter(|v| v.is_string() && v.boolean_value(scope))
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let resolved = url::Url::parse(raw.trim())
        .ok()
        .or_else(|| url::Url::parse(&base).ok().and_then(|b| b.join(raw.trim()).ok()))
        .map(|u| u.to_string())
        .unwrap_or(raw);
    if let Some(s) = v8::String::new(scope, &resolved) {
        rv.set(s.into());
    }
});

webidl_cb!(fn cb_reflect_url_set(scope, args) {
    let attr = args.data().to_rust_string_lossy(scope);
    let Some(ak) = v8::String::new(scope, &attr) else {
        return;
    };
    let val = args.get(0).to_rust_string_lossy(scope);
    let Some(vv) = v8::String::new(scope, &val) else {
        return;
    };
    let _ = crate::webidl::fetch::blob_form::call_method(
        scope,
        args.this(),
        "setAttribute",
        &[ak.into(), vv.into()],
    );
});

// ---------------------------------------------------------------------------
// 1. Custom-element attribute reactions (ce_attr)
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_ce_capture(scope, args, mut rv) -> Option<()> {
    let defs_map = read_patch_slot(scope, args.data()).and_then(as_map)?;
    let cls = as_obj(args.get(0))?;
    let pk = istr(scope, b"prototype");
    let proto = cls.get(scope, pk.into()).and_then(as_obj)?;
    let ack = istr(scope, b"attributeChangedCallback");
    let acc = proto.get(scope, ack.into())?;
    if !acc.is_undefined() && !acc.is_function() {
        throw_type_error(
            scope,
            "Failed to execute 'define' on 'CustomElementRegistry': The \"attributeChangedCallback\" property of the provided constructor's prototype is not a function.",
        );
        return None;
    }

    let out = v8::Array::new(scope, 0);
    if !acc.is_undefined() {
        let oak = istr(scope, b"observedAttributes");
        let oa = cls.get(scope, oak.into())?;
        if !oa.is_undefined() {
            let items = crate::webidl::fetch::blob_form::collect_iterable(scope, oa)?;
            let obs_set = v8::Set::new(scope);
            for item in items {
                let s = item.to_string(scope)?;
                let _ = obs_set.add(scope, s.into());
            }
            if obs_set.size() > 0 {
                let entry = v8::Array::new(scope, 2);
                entry.set_index(scope, 0, acc);
                entry.set_index(scope, 1, obs_set.into());
                let _ = defs_map.set(scope, cls.into(), entry.into());
                rv.set(obs_set.as_array(scope).into());
                return None;
            }
        }
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_ce_attr_invoke(scope, args) -> Option<()> {
    let defs_map = read_patch_slot(scope, args.data()).and_then(as_map)?;
    if defs_map.size() == 0 {
        return None;
    }
    let el = args.get(0);
    let global = scope.get_current_context().global(scope);
    let uk = istr(scope, b"_ceUpgraded");
    let upgraded = global
        .get(scope, uk.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, global.into(), &[el]))
        .is_some_and(|v| v.boolean_value(scope));
    if !upgraded {
        return None;
    }
    let raw_el = as_obj(el)?;
    let el_obj = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, raw_el)?;
    let proto = el_obj.get_prototype(scope)?;
    let name = args.get(1);
    let old_val = args.get(2);
    let new_val = args.get(3);
    let ns_raw = args.get(4);

    let kv = defs_map.as_array(scope);
    let pk = istr(scope, b"prototype");
    let mut i = 0;
    while i + 1 < kv.length() {
        let (Some(cls_v), Some(entry_v)) = (kv.get_index(scope, i), kv.get_index(scope, i + 1))
        else {
            i += 2;
            continue;
        };
        i += 2;
        let Some(cls) = as_obj(cls_v) else {
            continue;
        };
        let Some(cls_proto) = cls.get(scope, pk.into()) else {
            continue;
        };
        if !cls_proto.strict_equals(proto) {
            continue;
        }
        let Some(entry) = as_arr(entry_v) else {
            continue;
        };
        let (Some(acc), Some(obs_set)) = (idx_fn(scope, entry, 0), idx_set(scope, entry, 1)) else {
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
                v8::String::new(scope, &s)
                    .map(Into::into)
                    .unwrap_or_else(|| v8::String::empty(scope).into())
            }
        };
        v8::tc_scope!(let tc, scope);
        let _ = acc.call(tc, el, &[name, old_val, new_val, ns_v]);
        return None;
    }
});

// ---------------------------------------------------------------------------
// 3. HTML element interfaces (htmlifaces)
// ---------------------------------------------------------------------------

const HTML_IFACE_DEFS: &[(&str, &[&str])] = &[
    ("HTMLAreaElement", &["area"]),
    ("HTMLBaseElement", &["base"]),
    ("HTMLDataElement", &["data"]),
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

#[rustfmt::skip]
const CSS_157_NAMES: &[&str] = &[
    "accentColor", "additiveSymbols", "alignContent", "alignItems", "alignSelf",
    "alignmentBaseline", "all", "anchorName", "anchorScope", "animation",
    "animationComposition", "animationDelay", "animationDirection", "animationDuration",
    "animationFillMode", "animationIterationCount", "animationName", "animationPlayState",
    "animationRange", "animationRangeEnd", "animationRangeStart", "animationTimeline",
    "animationTimingFunction", "animationTrigger", "appRegion", "appearance", "ascentOverride",
    "aspectRatio", "backdropFilter", "backfaceVisibility", "background", "backgroundAttachment",
    "backgroundBlendMode", "backgroundClip", "backgroundColor", "backgroundImage",
    "backgroundOrigin", "backgroundPosition", "backgroundPositionX", "backgroundPositionY",
    "backgroundRepeat", "backgroundSize", "basePalette", "baselineShift", "baselineSource",
    "blockSize", "border", "borderBlock", "borderBlockColor", "borderBlockEnd",
    "borderBlockEndColor", "borderBlockEndStyle", "borderBlockEndWidth", "borderBlockStart",
    "borderBlockStartColor", "borderBlockStartStyle", "borderBlockStartWidth",
    "borderBlockStyle", "borderBlockWidth", "borderBottom", "borderBottomColor",
    "borderBottomLeftRadius", "borderBottomRightRadius", "borderBottomStyle",
    "borderBottomWidth", "borderCollapse", "borderColor", "borderEndEndRadius",
    "borderEndStartRadius", "borderImage", "borderImageOutset", "borderImageRepeat",
    "borderImageSlice", "borderImageSource", "borderImageWidth", "borderInline",
    "borderInlineColor", "borderInlineEnd", "borderInlineEndColor", "borderInlineEndStyle",
    "borderInlineEndWidth", "borderInlineStart", "borderInlineStartColor",
    "borderInlineStartStyle", "borderInlineStartWidth", "borderInlineStyle",
    "borderInlineWidth", "borderLeft", "borderLeftColor", "borderLeftStyle", "borderLeftWidth",
    "borderRadius", "borderRight", "borderRightColor", "borderRightStyle", "borderRightWidth",
    "borderShape", "borderSpacing", "borderStartEndRadius", "borderStartStartRadius",
    "borderStyle", "borderTop", "borderTopColor", "borderTopLeftRadius", "borderTopRightRadius",
    "borderTopStyle", "borderTopWidth", "borderWidth", "bottom", "boxDecorationBreak",
    "boxShadow", "boxSizing", "breakAfter", "breakBefore", "breakInside", "bufferedRendering",
    "captionSide", "caretAnimation", "caretColor", "caretShape", "clear", "clip", "clipPath",
    "clipRule", "color", "colorInterpolation", "colorInterpolationFilters", "colorRendering",
    "colorScheme", "columnCount", "columnFill", "columnGap", "columnHeight", "columnRule",
    "columnRuleBreak", "columnRuleColor", "columnRuleInset", "columnRuleInsetCap",
    "columnRuleInsetCapEnd", "columnRuleInsetCapStart", "columnRuleInsetEnd",
    "columnRuleInsetJunction", "columnRuleInsetJunctionEnd", "columnRuleInsetJunctionStart",
    "columnRuleInsetStart", "columnRuleStyle", "columnRuleVisibilityItems", "columnRuleWidth",
    "columnSpan", "columnWidth", "columnWrap", "columns", "contain",
    "containIntrinsicBlockSize", "containIntrinsicHeight", "containIntrinsicInlineSize",
    "containIntrinsicSize", "containIntrinsicWidth", "container", "containerName",
    "containerType", "content", "contentVisibility", "cornerBlockEndShape",
    "cornerBlockStartShape", "cornerBottomLeftShape", "cornerBottomRightShape",
    "cornerBottomShape", "cornerEndEndShape", "cornerEndStartShape", "cornerInlineEndShape",
    "cornerInlineStartShape", "cornerLeftShape", "cornerRightShape", "cornerShape",
    "cornerStartEndShape", "cornerStartStartShape", "cornerTopLeftShape", "cornerTopRightShape",
    "cornerTopShape", "counterIncrement", "counterReset", "counterSet", "cursor", "cx", "cy",
    "d", "descentOverride", "direction", "display", "dominantBaseline", "dynamicRangeLimit",
    "emptyCells", "epubCaptionSide", "epubTextCombine", "epubTextEmphasis",
    "epubTextEmphasisColor", "epubTextEmphasisStyle", "epubTextOrientation",
    "epubTextTransform", "epubWordBreak", "epubWritingMode", "fallback", "fieldSizing", "fill",
    "fillOpacity", "fillRule", "filter", "flex", "flexBasis", "flexDirection", "flexFlow",
    "flexGrow", "flexLineCount", "flexShrink", "flexWrap", "float", "floodColor",
    "floodOpacity", "font", "fontDisplay", "fontFamily", "fontFeatureSettings", "fontKerning",
    "fontLanguageOverride", "fontOpticalSizing", "fontPalette", "fontSize", "fontSizeAdjust",
    "fontStretch", "fontStyle", "fontSynthesis", "fontSynthesisSmallCaps", "fontSynthesisStyle",
    "fontSynthesisWeight", "fontVariant", "fontVariantAlternates", "fontVariantCaps",
    "fontVariantEastAsian", "fontVariantEmoji", "fontVariantLigatures", "fontVariantNumeric",
    "fontVariantPosition", "fontVariationSettings", "fontWeight", "forcedColorAdjust",
    "frameSizing", "gap", "grid", "gridArea", "gridAutoColumns", "gridAutoFlow", "gridAutoRows",
    "gridColumn", "gridColumnEnd", "gridColumnGap", "gridColumnStart", "gridGap", "gridRow",
    "gridRowEnd", "gridRowGap", "gridRowStart", "gridTemplate", "gridTemplateAreas",
    "gridTemplateColumns", "gridTemplateRows", "height", "hyphenateCharacter",
    "hyphenateLimitChars", "hyphens", "imageOrientation", "imageRendering", "inherits",
    "initialLetter", "initialValue", "inlineSize", "inset", "insetBlock", "insetBlockEnd",
    "insetBlockStart", "insetInline", "insetInlineEnd", "insetInlineStart", "interactivity",
    "interestDelay", "interestDelayEnd", "interestDelayStart", "interpolateSize", "isolation",
    "justifyContent", "justifyItems", "justifySelf", "left", "letterSpacing", "lightingColor",
    "lineBreak", "lineGapOverride", "lineHeight", "listStyle", "listStyleImage",
    "listStylePosition", "listStyleType", "margin", "marginBlock", "marginBlockEnd",
    "marginBlockStart", "marginBottom", "marginInline", "marginInlineEnd", "marginInlineStart",
    "marginLeft", "marginRight", "marginTop", "marginTrim", "marker", "markerEnd", "markerMid",
    "markerStart", "mask", "maskClip", "maskComposite", "maskImage", "maskMode", "maskOrigin",
    "maskPosition", "maskRepeat", "maskSize", "maskType", "mathDepth", "mathShift", "mathStyle",
    "maxBlockSize", "maxHeight", "maxInlineSize", "maxWidth", "minBlockSize", "minHeight",
    "minInlineSize", "minWidth", "mixBlendMode", "navigation", "negative", "objectFit",
    "objectPosition", "objectViewBox", "offset", "offsetAnchor", "offsetDistance", "offsetPath",
    "offsetPosition", "offsetRotate", "opacity", "order", "orphans", "outline", "outlineColor",
    "outlineOffset", "outlineStyle", "outlineWidth", "overflow", "overflowAnchor",
    "overflowBlock", "overflowClipMargin", "overflowInline", "overflowWrap", "overflowX",
    "overflowY", "overlay", "overrideColors", "overscrollBehavior", "overscrollBehaviorBlock",
    "overscrollBehaviorInline", "overscrollBehaviorX", "overscrollBehaviorY", "pad", "padding",
    "paddingBlock", "paddingBlockEnd", "paddingBlockStart", "paddingBottom", "paddingInline",
    "paddingInlineEnd", "paddingInlineStart", "paddingLeft", "paddingRight", "paddingTop",
    "page", "pageBreakAfter", "pageBreakBefore", "pageBreakInside", "pageMarginSafety",
    "pageOrientation", "paintOrder", "perspective", "perspectiveOrigin", "placeContent",
    "placeItems", "placeSelf", "pointerEvents", "position", "positionAnchor", "positionArea",
    "positionTry", "positionTryFallbacks", "positionTryOrder", "positionVisibility", "prefix",
    "printColorAdjust", "quotes", "r", "range", "readingFlow", "readingOrder", "resize",
    "result", "right", "rotate", "rowGap", "rowRule", "rowRuleBreak", "rowRuleColor",
    "rowRuleInset", "rowRuleInsetCap", "rowRuleInsetCapEnd", "rowRuleInsetCapStart",
    "rowRuleInsetEnd", "rowRuleInsetJunction", "rowRuleInsetJunctionEnd",
    "rowRuleInsetJunctionStart", "rowRuleInsetStart", "rowRuleStyle", "rowRuleVisibilityItems",
    "rowRuleWidth", "rubyAlign", "rubyOverhang", "rubyPosition", "rule", "ruleBreak",
    "ruleColor", "ruleInset", "ruleInsetCap", "ruleInsetEnd", "ruleInsetJunction",
    "ruleInsetStart", "ruleOverlap", "ruleStyle", "ruleVisibilityItems", "ruleWidth", "rx",
    "ry", "scale", "scrollAxisLock", "scrollBehavior", "scrollInitialTarget", "scrollMargin",
    "scrollMarginBlock", "scrollMarginBlockEnd", "scrollMarginBlockStart", "scrollMarginBottom",
    "scrollMarginInline", "scrollMarginInlineEnd", "scrollMarginInlineStart",
    "scrollMarginLeft", "scrollMarginRight", "scrollMarginTop", "scrollMarkerGroup",
    "scrollPadding", "scrollPaddingBlock", "scrollPaddingBlockEnd", "scrollPaddingBlockStart",
    "scrollPaddingBottom", "scrollPaddingInline", "scrollPaddingInlineEnd",
    "scrollPaddingInlineStart", "scrollPaddingLeft", "scrollPaddingRight", "scrollPaddingTop",
    "scrollSnapAlign", "scrollSnapStop", "scrollSnapType", "scrollTargetGroup",
    "scrollTimeline", "scrollTimelineAxis", "scrollTimelineName", "scrollbarColor",
    "scrollbarGutter", "scrollbarWidth", "shapeImageThreshold", "shapeMargin", "shapeOutside",
    "shapeRendering", "size", "sizeAdjust", "speak", "speakAs", "src", "stopColor",
    "stopOpacity", "stroke", "strokeDasharray", "strokeDashoffset", "strokeLinecap",
    "strokeLinejoin", "strokeMiterlimit", "strokeOpacity", "strokeWidth", "suffix", "symbols",
    "syntax", "system", "tabSize", "tableLayout", "textAlign", "textAlignLast", "textAnchor",
    "textAutospace", "textBox", "textBoxEdge", "textBoxTrim", "textCombineUpright",
    "textDecoration", "textDecorationColor", "textDecorationInset", "textDecorationLine",
    "textDecorationSkipInk", "textDecorationStyle", "textDecorationThickness", "textEmphasis",
    "textEmphasisColor", "textEmphasisPosition", "textEmphasisStyle", "textFit", "textIndent",
    "textJustify", "textOrientation", "textOverflow", "textRendering", "textShadow",
    "textSizeAdjust", "textSpacingTrim", "textTransform", "textUnderlineOffset",
    "textUnderlinePosition", "textWrap", "textWrapMode", "textWrapStyle", "timelineScope",
    "timelineTrigger", "timelineTriggerActivationRange", "timelineTriggerActivationRangeEnd",
    "timelineTriggerActivationRangeStart", "timelineTriggerActiveRange",
    "timelineTriggerActiveRangeEnd", "timelineTriggerActiveRangeStart", "timelineTriggerName",
    "timelineTriggerSource", "top", "touchAction", "transform", "transformBox",
    "transformOrigin", "transformStyle", "transition", "transitionBehavior", "transitionDelay",
    "transitionDuration", "transitionProperty", "transitionTimingFunction", "translate",
    "triggerScope", "types", "unicodeBidi", "unicodeRange", "userSelect", "vectorEffect",
    "verticalAlign", "viewTimeline", "viewTimelineAxis", "viewTimelineInset",
    "viewTimelineName", "viewTransitionClass", "viewTransitionGroup", "viewTransitionName",
    "viewTransitionScope", "visibility", "webkitAlignContent", "webkitAlignItems",
    "webkitAlignSelf", "webkitAnimation", "webkitAnimationDelay", "webkitAnimationDirection",
    "webkitAnimationDuration", "webkitAnimationFillMode", "webkitAnimationIterationCount",
    "webkitAnimationName", "webkitAnimationPlayState", "webkitAnimationTimingFunction",
    "webkitAppRegion", "webkitAppearance", "webkitBackfaceVisibility", "webkitBackgroundClip",
    "webkitBackgroundOrigin", "webkitBackgroundSize", "webkitBorderAfter",
    "webkitBorderAfterColor", "webkitBorderAfterStyle", "webkitBorderAfterWidth",
    "webkitBorderBefore", "webkitBorderBeforeColor", "webkitBorderBeforeStyle",
    "webkitBorderBeforeWidth", "webkitBorderBottomLeftRadius", "webkitBorderBottomRightRadius",
    "webkitBorderEnd", "webkitBorderEndColor", "webkitBorderEndStyle", "webkitBorderEndWidth",
    "webkitBorderHorizontalSpacing", "webkitBorderImage", "webkitBorderRadius",
    "webkitBorderStart", "webkitBorderStartColor", "webkitBorderStartStyle",
    "webkitBorderStartWidth", "webkitBorderTopLeftRadius", "webkitBorderTopRightRadius",
    "webkitBorderVerticalSpacing", "webkitBoxAlign", "webkitBoxDecorationBreak",
    "webkitBoxDirection", "webkitBoxFlex", "webkitBoxOrdinalGroup", "webkitBoxOrient",
    "webkitBoxPack", "webkitBoxReflect", "webkitBoxShadow", "webkitBoxSizing", "webkitClipPath",
    "webkitColumnBreakAfter", "webkitColumnBreakBefore", "webkitColumnBreakInside",
    "webkitColumnCount", "webkitColumnGap", "webkitColumnRule", "webkitColumnRuleColor",
    "webkitColumnRuleStyle", "webkitColumnRuleWidth", "webkitColumnSpan", "webkitColumnWidth",
    "webkitColumns", "webkitFilter", "webkitFlex", "webkitFlexBasis", "webkitFlexDirection",
    "webkitFlexFlow", "webkitFlexGrow", "webkitFlexShrink", "webkitFlexWrap",
    "webkitFontFeatureSettings", "webkitFontSmoothing", "webkitHyphenateCharacter",
    "webkitJustifyContent", "webkitLineBreak", "webkitLineClamp", "webkitLocale",
    "webkitLogicalHeight", "webkitLogicalWidth", "webkitMarginAfter", "webkitMarginBefore",
    "webkitMarginEnd", "webkitMarginStart", "webkitMask", "webkitMaskBoxImage",
    "webkitMaskBoxImageOutset", "webkitMaskBoxImageRepeat", "webkitMaskBoxImageSlice",
    "webkitMaskBoxImageSource", "webkitMaskBoxImageWidth", "webkitMaskClip",
    "webkitMaskComposite", "webkitMaskImage", "webkitMaskOrigin", "webkitMaskPosition",
    "webkitMaskPositionX", "webkitMaskPositionY", "webkitMaskRepeat", "webkitMaskSize",
    "webkitMaxLogicalHeight", "webkitMaxLogicalWidth", "webkitMinLogicalHeight",
    "webkitMinLogicalWidth", "webkitOpacity", "webkitOrder", "webkitPaddingAfter",
    "webkitPaddingBefore", "webkitPaddingEnd", "webkitPaddingStart", "webkitPerspective",
    "webkitPerspectiveOrigin", "webkitPerspectiveOriginX", "webkitPerspectiveOriginY",
    "webkitPrintColorAdjust", "webkitRtlOrdering", "webkitRubyPosition",
    "webkitShapeImageThreshold", "webkitShapeMargin", "webkitShapeOutside",
    "webkitTapHighlightColor", "webkitTextCombine", "webkitTextDecorationsInEffect",
    "webkitTextEmphasis", "webkitTextEmphasisColor", "webkitTextEmphasisPosition",
    "webkitTextEmphasisStyle", "webkitTextFillColor", "webkitTextOrientation",
    "webkitTextSecurity", "webkitTextSizeAdjust", "webkitTextStroke", "webkitTextStrokeColor",
    "webkitTextStrokeWidth", "webkitTransform", "webkitTransformOrigin",
    "webkitTransformOriginX", "webkitTransformOriginY", "webkitTransformOriginZ",
    "webkitTransformStyle", "webkitTransition", "webkitTransitionDelay",
    "webkitTransitionDuration", "webkitTransitionProperty", "webkitTransitionTimingFunction",
    "webkitUserDrag", "webkitUserModify", "webkitUserSelect", "webkitWritingMode", "whiteSpace",
    "whiteSpaceCollapse", "widows", "width", "willChange", "windowDrag", "wordBreak",
    "wordSpacing", "wordWrap", "writingMode", "x", "y", "zIndex", "zoom",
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
    priv_set(scope, global, b"diting#g:ceDefsMap", defs_map.into());
    let defs_slot = alloc_patch_slot(scope, global, defs_map.into());
    if let Some(f) = make_native_fn(scope, cb_ce_capture, "ceCapture", 1, Some(defs_slot)) {
        priv_set(scope, global, b"diting#g:ceCapture", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_ce_attr_invoke, "ceAttrInvoke", 5, Some(defs_slot)) {
        priv_set(scope, global, b"diting#g:ceAttrInvoke", f.into());
    }

    // 2. foreign-doc tracker hook & nodelevel
    install_owner_docs_hook_and_nodelevel(scope, global, &h);

    // 3. htmlifaces
    let hik = istr(scope, b"_htmlInterface");
    if let Some(hi_fn) = global.get(scope, hik.into()).and_then(as_fn) {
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
    if let Some((_, obj_proto)) = get_proto(scope, global, "HTMLObjectElement") {
        let obj_tag: Local<v8::Value> = v8::String::new(scope, "HTMLObjectElement").unwrap().into();
        crate::webidl::svg::svg_values::svg_dacc(
            scope,
            obj_proto,
            "contentDocument",
            crate::webidl::html::htmlelem_iframe::cb_iframe_content_doc_get,
            None,
            Some(obj_tag),
        );
        crate::webidl::svg::svg_values::svg_dacc(
            scope,
            obj_proto,
            "contentWindow",
            crate::webidl::html::htmlelem_iframe::cb_iframe_content_win_get,
            None,
            Some(obj_tag),
        );
    }
    for (iface, attr) in [("HTMLEmbedElement", "src"), ("HTMLObjectElement", "data")] {
        if let Some((_, proto)) = get_proto(scope, global, iface) {
            let av = v8::String::new(scope, attr).unwrap();
            let gname = format!("get {attr}");
            let sname = format!("set {attr}");
            if let (Some(gf), Some(sf)) = (
                make_native_fn(scope, cb_reflect_url_get, &gname, 0, Some(av.into())),
                make_native_fn(scope, cb_reflect_url_set, &sname, 1, Some(av.into())),
            ) {
                let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
                desc.set_enumerable(true);
                desc.set_configurable(true);
                let _ = proto.define_property(scope, av.into(), &desc);
            }
        }
    }

    // 4. cssnames
    if let Some(cn) = priv_get_obj(scope, global, b"diting#g:cssNames") {
        let lk = istr(scope, b"list");
        let sk = istr(scope, b"set");
        let list_opt = cn.get(scope, lk.into()).and_then(as_arr);
        let set_opt = cn.get(scope, sk.into()).and_then(as_set);
        if let (Some(list), Some(set)) = (list_opt, set_opt) {
            let len_k = istr(scope, b"length");
            let _ = list.set(scope, len_k.into(), v8::Integer::new(scope, 0).into());
            for (i, &n) in CSS_157_NAMES.iter().enumerate() {
                let ns: Local<v8::Value> = v8::String::new(scope, n).unwrap().into();
                list.set_index(scope, i as u32, ns);
                let _ = set.add(scope, ns);
            }
        }
    }
}
