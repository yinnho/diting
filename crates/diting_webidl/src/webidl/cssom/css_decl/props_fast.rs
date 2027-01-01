//! Packed 9-internal-field layout and 46+1 V8 158 `Type::Void` Fast API CSS
//! property setters for `CSSStyleDeclaration` (`el.style.<prop> = val` and
//! `el.style.cssFloat = val`).
//!
//! Works together with `props_tmpl.rs` (native `ObjectTemplate`, zero-closure
//! `set_native_data_property`, `IndexedPropertyHandler`, and `@page` handler).

#[path = "fast_parse.rs"]
mod fast_parse;

#[inline]
pub(super) fn is_paint_only_prop_name(raw: &str) -> bool {
    if raw.len() > 24 || !raw.is_ascii() {
        return false;
    }
    if !raw.bytes().any(|b| b.is_ascii_uppercase()) {
        return fast_parse::is_paint_only_css_prop(raw);
    }
    let mut buf = [0u8; 24];
    for (dst, &b) in buf.iter_mut().zip(raw.as_bytes()) {
        *dst = b.to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..raw.len()]).is_ok_and(fast_parse::is_paint_only_css_prop)
}

#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

use v8::{Local, Name, PropertyDescriptor};

use crate::arena::ArenaHandle;
use crate::dom_core::mutate::fmt_i32_ascii;
use crate::dom_wrapper::{
    DOM_BRAND_ELEMENT, DOM_PTR_TAG, dom_brand_tag_id, dom_node_nid_and_brand_fast,
    fast_ptrs_from_iso, html_tag_pair, v8_str_ascii_fast,
};
use crate::webidl::core::convert::illegal_invocation;
use crate::webidl::core::v8_helpers::rv_str;
use crate::webidl::core::v8_util::{as_obj, istr, webidl_cb};
use crate::webidl::cssom::css_rules_keyframes::{format_css_color_read_value, split_css_important};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    SyncCFunction, SyncCFunctionInfo, make_native_fn, make_native_fn_fast,
};

use super::fast_api::{
    contains_ascii_ci, fast_style_attr_realm_state, pull_style_attr_with_handle,
    serialize_css_props_fast, with_realm_fast,
};
use super::{helpers, mutate_known_standard_prop, require_css_decl, set_property_resolved};

// ============================================================================
// 1. Packed 9-internal-field layout (globally disjoint from counts 2,3,4,5,6,7,8,10,18)
// ============================================================================

/// Exclusive internal-field count for native `CSSStyleDeclaration` instances:
/// - field 0: aligned-pointer (`DOM_PTR_TAG`) packing magic, flags, rule_kind, and `ArenaHandle`
/// - field 1: aligned-pointer (`DOM_PTR_TAG`) packing `owner_nid << 1` (or 0)
/// - field 2: `v8::Value` owning `Element` or `null`
/// - field 3: `v8::Value` cache (`last_attr` for slow owners or cached `cssText` for rules)
/// - field 4: aligned-pointer (`DOM_PTR_TAG`) packing last synced `(tree_id_low, attr_rev)` or 0
/// - fields 5..=8: unused (keeps count `9` disjoint from all other native wrappers)
pub(super) const CSS_DECL_FIELD_COUNT: usize = 9;

/// 3-bit magic in bits `45..=47` of field 0 (disjoint from DOM `0b101` & HC `0b111`).
const CSS_DECL_ALIGNED_MAGIC: usize = 0b100;
const CSS_DECL_HAS_OWNER_BIT: usize = 1 << 35;
const CSS_DECL_HAS_FAST_NID_BIT: usize = 1 << 36;
const CSS_DECL_OWNER_MAY_BE_IFRAME_BIT: usize = 1 << 37;
const CSS_DECL_SYNC_VALID_BIT: usize = 1 << 46;

#[inline(always)]
fn pack_decl_attr_rev(tree_id: u64, attr_rev: u32) -> usize {
    CSS_DECL_SYNC_VALID_BIT | (((tree_id as usize) & 0x1FFF) << 33) | ((attr_rev as usize) << 1)
}

#[inline(always)]
pub(super) fn decl_attr_rev_matches(
    raw: Local<'_, v8::Object>,
    tree_id: u64,
    attr_rev: u32,
) -> bool {
    if raw.is_proxy() || raw.internal_field_count() != CSS_DECL_FIELD_COUNT {
        return false;
    }
    // SAFETY: slot 4 holds `0` or a 2-byte-aligned packed `(tree_id, attr_rev)`
    // stamped under `DOM_PTR_TAG` by `stamp_decl_fields` / `decl_attr_rev_stamp`.
    let p4 = unsafe { raw.get_aligned_pointer_from_internal_field(4, DOM_PTR_TAG) as usize };
    p4 == pack_decl_attr_rev(tree_id, attr_rev)
}

#[inline(always)]
pub(super) fn decl_attr_rev_stamp(raw: Local<'_, v8::Object>, tree_id: u64, attr_rev: u32) {
    if !raw.is_proxy() && raw.internal_field_count() == CSS_DECL_FIELD_COUNT {
        let p4 = pack_decl_attr_rev(tree_id, attr_rev);
        raw.set_aligned_pointer_in_internal_field(4, p4 as *const std::ffi::c_void, DOM_PTR_TAG);
    }
}

#[inline(always)]
pub(super) fn decl_attr_rev_clear(raw: Local<'_, v8::Object>) {
    if !raw.is_proxy() && raw.internal_field_count() == CSS_DECL_FIELD_COUNT {
        raw.set_aligned_pointer_in_internal_field(4, std::ptr::null(), DOM_PTR_TAG);
    }
}

pub(super) const RK_NONE: u8 = 0;
pub(super) const RK_STYLE: u8 = 1;
pub(super) const RK_STYLE_EXT: u8 = 2;
pub(super) const RK_PAGE: u8 = 3;
pub(super) const RK_KEYFRAME: u8 = 4;
pub(super) const RK_FONT_FACE: u8 = 5;
pub(super) const RK_PROPERTY: u8 = 6;
pub(super) const RK_COUNTER_STYLE: u8 = 7;
pub(super) const RK_FONT_PALETTE: u8 = 8;
pub(super) const RK_VIEW_TRANSITION: u8 = 9;

#[inline]
pub(super) fn rule_kind_to_code(rk: Option<&str>) -> u8 {
    match rk {
        Some("style") => RK_STYLE,
        Some("style-ext") => RK_STYLE_EXT,
        Some("page") => RK_PAGE,
        Some("keyframe") => RK_KEYFRAME,
        Some("font-face") => RK_FONT_FACE,
        Some("property") => RK_PROPERTY,
        Some("counter-style") => RK_COUNTER_STYLE,
        Some("font-palette-values") => RK_FONT_PALETTE,
        Some("view-transition") => RK_VIEW_TRANSITION,
        _ => RK_NONE,
    }
}

#[inline]
pub(super) fn rule_kind_from_code(code: u8) -> Option<&'static str> {
    match code {
        RK_STYLE => Some("style"),
        RK_STYLE_EXT => Some("style-ext"),
        RK_PAGE => Some("page"),
        RK_KEYFRAME => Some("keyframe"),
        RK_FONT_FACE => Some("font-face"),
        RK_PROPERTY => Some("property"),
        RK_COUNTER_STYLE => Some("counter-style"),
        RK_FONT_PALETTE => Some("font-palette-values"),
        RK_VIEW_TRANSITION => Some("view-transition"),
        _ => None,
    }
}

#[derive(Clone, Copy)]
pub(super) struct DeclFastMeta {
    pub(super) handle: ArenaHandle,
    pub(super) rule_kind: u8,
    pub(super) has_owner: bool,
    pub(super) owner_nid: Option<i32>,
    pub(super) owner_may_be_iframe: bool,
}

#[inline(always)]
fn pack_decl_field0(
    handle: ArenaHandle,
    rule_kind: u8,
    has_owner: bool,
    has_fast_nid: bool,
    owner_may_be_iframe: bool,
) -> usize {
    let mut p = (CSS_DECL_ALIGNED_MAGIC << 45)
        | (((rule_kind as usize) & 0xF) << 31)
        | (((handle.raw() as u32 as usize) & 0x3FFF_FFFF) << 1);
    if has_owner {
        p |= CSS_DECL_HAS_OWNER_BIT;
    }
    if has_fast_nid {
        p |= CSS_DECL_HAS_FAST_NID_BIT;
    }
    if owner_may_be_iframe {
        p |= CSS_DECL_OWNER_MAY_BE_IFRAME_BIT;
    }
    p
}

#[inline(always)]
pub(super) fn read_decl_meta_fast(obj: Local<'_, v8::Object>) -> Option<DeclFastMeta> {
    // fast-path: proxies / non-native objects fall back to `require_css_decl`.
    if obj.is_proxy() || obj.internal_field_count() != CSS_DECL_FIELD_COUNT {
        return None;
    }
    // SAFETY: `CSS_DECL_FIELD_COUNT` (9) is reserved exclusively for native
    // `CSSStyleDeclaration` instances stamped with `DOM_PTR_TAG` in slots 0..=1.
    let packed = unsafe { obj.get_aligned_pointer_from_internal_field(0, DOM_PTR_TAG) as usize };
    if (packed >> 45) != CSS_DECL_ALIGNED_MAGIC {
        return None;
    }
    let raw_h = ((packed >> 1) & 0x3FFF_FFFF) as i32;
    let handle = ArenaHandle::from_raw(raw_h)?;
    let rule_kind = ((packed >> 31) & 0xF) as u8;
    let has_owner = (packed & CSS_DECL_HAS_OWNER_BIT) != 0;
    let owner_may_be_iframe = (packed & CSS_DECL_OWNER_MAY_BE_IFRAME_BIT) != 0;
    let owner_nid = if (packed & CSS_DECL_HAS_FAST_NID_BIT) != 0 {
        // SAFETY: slot 1 holds `(owner_nid as u32 as usize) << 1` under `DOM_PTR_TAG`.
        let p1 = unsafe { obj.get_aligned_pointer_from_internal_field(1, DOM_PTR_TAG) as usize };
        Some((p1 >> 1) as u32 as i32)
    } else {
        None
    };
    Some(DeclFastMeta {
        handle,
        rule_kind,
        has_owner,
        owner_nid,
        owner_may_be_iframe,
    })
}

pub(super) fn stamp_decl_fields(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    handle: ArenaHandle,
    rule_kind: u8,
    owner: Option<Local<'_, v8::Value>>,
) {
    let owner_v: Local<v8::Value> = match owner {
        Some(v) if !v.is_null_or_undefined() => v,
        _ => v8::null(scope).into(),
    };
    let has_owner = !owner_v.is_null();
    // fast-path: proxy / non-native owners leave `owner_nid = None` and fall
    // back to JS `getAttribute` / `setAttribute` in pull/push helpers.
    let (owner_nid, owner_may_be_iframe) = match as_obj(owner_v) {
        Some(o) if !o.is_proxy() => {
            if let Some((nid, brand)) = dom_node_nid_and_brand_fast(o)
                && (brand & DOM_BRAND_ELEMENT) != 0
                && nid >= 0
            {
                let tag_id = dom_brand_tag_id(brand);
                let may_iframe =
                    tag_id == 0 || html_tag_pair(tag_id).map(|(l, _)| l) == Some("iframe");
                (Some(nid), may_iframe)
            } else {
                (None, true)
            }
        }
        Some(_) => (None, true),
        None => (None, false),
    };
    let f0 = pack_decl_field0(
        handle,
        rule_kind,
        has_owner,
        owner_nid.is_some(),
        owner_may_be_iframe,
    );
    let f1 = owner_nid.map_or(0usize, |n| ((n as u32) as usize) << 1);
    obj.set_aligned_pointer_in_internal_field(0, f0 as *const std::ffi::c_void, DOM_PTR_TAG);
    obj.set_aligned_pointer_in_internal_field(1, f1 as *const std::ffi::c_void, DOM_PTR_TAG);
    obj.set_internal_field(2, owner_v.into());
    let init_cache: Local<v8::Value> = if has_owner {
        v8::null(scope).into()
    } else {
        v8::undefined(scope).into()
    };
    obj.set_internal_field(3, init_cache.into());
    obj.set_aligned_pointer_in_internal_field(4, std::ptr::null(), DOM_PTR_TAG);
}

#[inline]
pub(super) fn decl_owner_obj_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if raw.is_proxy() || raw.internal_field_count() != CSS_DECL_FIELD_COUNT {
        return None;
    }
    let data = raw.get_internal_field(scope, 2)?;
    let val = Local::<v8::Value>::try_from(data).ok()?;
    if val.is_null_or_undefined() {
        return None;
    }
    as_obj(val)
}

#[inline]
pub(super) fn decl_cache_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    if raw.is_proxy() || raw.internal_field_count() != CSS_DECL_FIELD_COUNT {
        return None;
    }
    let data = raw.get_internal_field(scope, 3)?;
    Local::<v8::Value>::try_from(data).ok()
}

#[inline]
pub(super) fn decl_cache_set(raw: Local<'_, v8::Object>, val: Local<'_, v8::Value>) {
    if !raw.is_proxy() && raw.internal_field_count() == CSS_DECL_FIELD_COUNT {
        raw.set_internal_field(3, val.into());
    }
}

#[inline]
pub(super) fn decl_cache_clear(scope: &mut v8::PinScope<'_, '_>, raw: Local<'_, v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    decl_cache_set(raw, undef);
}

#[inline]
fn finish_rule_decl_write(scope: &mut v8::PinScope<'_, '_>, raw: Local<'_, v8::Object>) {
    decl_cache_clear(scope, raw);
    if let Some(rule) = get_prop(scope, raw, "_parentRule")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
        && let Some(sheet) = get_prop(scope, rule, "parentStyleSheet")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(as_obj)
    {
        let tr = v8::Boolean::new(scope, true);
        crate::webidl::dom::dom_shims_core::install_hidden_val(
            scope,
            sheet,
            "_cssomEdited",
            tr.into(),
        );
        let _ = call_method(scope, sheet, "_cssomChanged", &[]);
    }
}

// ============================================================================
// 2. Top 46 hot CSS properties + `cssFloat` V8 158 `Type::Void` Fast API setters
// ============================================================================

#[cfg(test)]
pub(crate) static FAST_HOT_PROP_HITS: AtomicUsize = AtomicUsize::new(0);

pub(super) static INFO_HOT_PROP_SET: SyncCFunctionInfo =
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        v8::fast_api::Type::Void.as_info(),
        &[
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::V8Value.as_info(),
            v8::fast_api::Type::CallbackOptions.as_info(),
        ],
        v8::fast_api::Int64Representation::Number,
    ));

pub(super) struct HotCssPropDesc {
    pub(super) js_name: &'static str,
    pub(super) kebab: &'static str,
    pub(super) fast_cfunc: &'static SyncCFunction,
}

macro_rules! define_hot_css_props {
    ($( ($fn_name:ident, $cf_name:ident, $js:literal, $kebab:literal) ),* $(,)?) => {
        $(
            // SAFETY: V8 TurboFan invokes Fast API callbacks with valid `Local`
            // handles and a non-null `FastApiCallbackOptions` pointer.
            unsafe extern "C" fn $fn_name(
                recv: Local<v8::Value>,
                val: Local<v8::Value>,
                options: *mut v8::fast_api::FastApiCallbackOptions,
            ) {
                diting_runtime::op_reg::guard_v8_boundary((), || {
                    // SAFETY: `options` is non-null for the duration of this call.
                    let opts = unsafe { &*options };
                    exec_fast_hot_prop_set(recv, $kebab, val, opts);
                });
            }

            static $cf_name: SyncCFunction = SyncCFunction::new(
                $fn_name as *const std::ffi::c_void,
                &INFO_HOT_PROP_SET,
            );
        )*

        pub(super) static HOT_CSS_PROPS: &[HotCssPropDesc] = &[
            $(
                HotCssPropDesc {
                    js_name: $js,
                    kebab: $kebab,
                    fast_cfunc: &$cf_name,
                },
            )*
        ];
    };
}

#[rustfmt::skip]
define_hot_css_props!(
    (fast_set_display, CF_DISPLAY, "display", "display"),
    (fast_set_width, CF_WIDTH, "width", "width"),
    (fast_set_height, CF_HEIGHT, "height", "height"),
    (fast_set_left, CF_LEFT, "left", "left"),
    (fast_set_top, CF_TOP, "top", "top"),
    (fast_set_right, CF_RIGHT, "right", "right"),
    (fast_set_bottom, CF_BOTTOM, "bottom", "bottom"),
    (fast_set_transform, CF_TRANSFORM, "transform", "transform"),
    (fast_set_opacity, CF_OPACITY, "opacity", "opacity"),
    (fast_set_visibility, CF_VISIBILITY, "visibility", "visibility"),
    (fast_set_color, CF_COLOR, "color", "color"),
    (fast_set_bg_color, CF_BG_COLOR, "backgroundColor", "background-color"),
    (fast_set_position, CF_POSITION, "position", "position"),
    (fast_set_margin, CF_MARGIN, "margin", "margin"),
    (fast_set_margin_top, CF_MARGIN_TOP, "marginTop", "margin-top"),
    (fast_set_margin_right, CF_MARGIN_RIGHT, "marginRight", "margin-right"),
    (fast_set_margin_bottom, CF_MARGIN_BOTTOM, "marginBottom", "margin-bottom"),
    (fast_set_margin_left, CF_MARGIN_LEFT, "marginLeft", "margin-left"),
    (fast_set_padding, CF_PADDING, "padding", "padding"),
    (fast_set_padding_top, CF_PADDING_TOP, "paddingTop", "padding-top"),
    (fast_set_padding_right, CF_PADDING_RIGHT, "paddingRight", "padding-right"),
    (fast_set_padding_bottom, CF_PADDING_BOTTOM, "paddingBottom", "padding-bottom"),
    (fast_set_padding_left, CF_PADDING_LEFT, "paddingLeft", "padding-left"),
    (fast_set_font_size, CF_FONT_SIZE, "fontSize", "font-size"),
    (fast_set_font_weight, CF_FONT_WEIGHT, "fontWeight", "font-weight"),
    (fast_set_z_index, CF_Z_INDEX, "zIndex", "z-index"),
    (fast_set_cursor, CF_CURSOR, "cursor", "cursor"),
    (fast_set_overflow, CF_OVERFLOW, "overflow", "overflow"),
    (fast_set_overflow_x, CF_OVERFLOW_X, "overflowX", "overflow-x"),
    (fast_set_overflow_y, CF_OVERFLOW_Y, "overflowY", "overflow-y"),
    (fast_set_pointer_events, CF_POINTER_EVENTS, "pointerEvents", "pointer-events"),
    (fast_set_background, CF_BACKGROUND, "background", "background"),
    (fast_set_border, CF_BORDER, "border", "border"),
    (fast_set_border_color, CF_BORDER_COLOR, "borderColor", "border-color"),
    (fast_set_flex, CF_FLEX, "flex", "flex"),
    (fast_set_min_width, CF_MIN_WIDTH, "minWidth", "min-width"),
    (fast_set_max_width, CF_MAX_WIDTH, "maxWidth", "max-width"),
    (fast_set_min_height, CF_MIN_HEIGHT, "minHeight", "min-height"),
    (fast_set_max_height, CF_MAX_HEIGHT, "maxHeight", "max-height"),
    (fast_set_transition, CF_TRANSITION, "transition", "transition"),
    (fast_set_box_sizing, CF_BOX_SIZING, "boxSizing", "box-sizing"),
    (fast_set_text_align, CF_TEXT_ALIGN, "textAlign", "text-align"),
    (fast_set_white_space, CF_WHITE_SPACE, "whiteSpace", "white-space"),
    (fast_set_line_height, CF_LINE_HEIGHT, "lineHeight", "line-height"),
    (fast_set_fill, CF_FILL, "fill", "fill"),
    (fast_set_stroke, CF_STROKE, "stroke", "stroke"),
);

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid `Local` handles
// and a non-null `FastApiCallbackOptions` pointer.
unsafe extern "C" fn fast_set_css_float(
    recv: Local<v8::Value>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        // SAFETY: `options` is non-null for the duration of this call.
        let opts = unsafe { &*options };
        exec_fast_hot_prop_set(recv, "float", val, opts);
    });
}

pub(crate) static FAST_CSS_FLOAT_SET: SyncCFunction = SyncCFunction::new(
    fast_set_css_float as *const std::ffi::c_void,
    &INFO_HOT_PROP_SET,
);

struct FastPostWrite {
    need_anim_check: bool,
    need_iframe_resize: bool,
    clear_rule_cache: bool,
    need_cr_record: bool,
    need_csp_mark: bool,
    attr_write: Option<crate::layout_host::DomAttrWrite>,
}

enum FastSetOutcome {
    Done,
    NeedPostWrite(FastPostWrite),
}

#[inline]
fn mutate_hot_prop_with_fast_path(
    st: &mut super::CssDeclState,
    kebab: &'static str,
    is_empty_remove: bool,
    v_str: &str,
) -> bool {
    match fast_parse::try_mutate_hot_prop_fast(st, kebab, is_empty_remove, v_str) {
        fast_parse::FastPropMutation::Changed => true,
        fast_parse::FastPropMutation::Unchanged => false,
        fast_parse::FastPropMutation::Fallback => {
            mutate_known_standard_prop(st, kebab, is_empty_remove, v_str, None)
        }
    }
}

/// Zero-`PinScope`, zero-`get_private`, zero-`camel_to_kebab`, zero-`is_known_css_property`
/// hot setter path for compile-time-known standard CSS properties.
#[inline]
fn try_hot_prop_set_no_scope(
    isolate: &v8::Isolate,
    raw: Local<v8::Object>,
    meta: DeclFastMeta,
    kebab: &'static str,
    val: Local<v8::Value>,
) -> Option<FastSetOutcome> {
    let mut stack_buf = [0u8; 256];
    let mut i32_buf = [0u8; 16];
    let (is_empty_remove, v_str): (bool, &str) = if val.is_null() {
        (true, "")
    } else if val.is_undefined() {
        return Some(FastSetOutcome::Done);
    } else if let Ok(s) = Local::<v8::String>::try_from(val) {
        if s.length() == 0 {
            (true, "")
        } else {
            (false, v8_str_ascii_fast(isolate, s, &mut stack_buf)?)
        }
    } else if let Ok(i) = Local::<v8::Int32>::try_from(val) {
        (false, fmt_i32_ascii(i.value(), &mut i32_buf))
    } else {
        return None;
    };

    if !is_empty_remove {
        if v_str.len() >= 10 && v_str.as_bytes().contains(&b'!') && split_css_important(v_str).1 {
            return Some(FastSetOutcome::Done);
        }
        if v_str.len() >= 4 && v_str.as_bytes().contains(&b'(') && contains_ascii_ci(v_str, b"url(")
        {
            return None;
        }
    }

    let fp = fast_ptrs_from_iso(isolate)?;
    let rp = fp.realm_state.get();
    if rp.is_null() {
        return None;
    }
    // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate.
    let realm = unsafe { &*rp };

    if !meta.has_owner {
        let changed = {
            let mut decls = realm.css_decls.borrow_mut();
            let st = decls.get_mut(meta.handle)?;
            mutate_hot_prop_with_fast_path(st, kebab, is_empty_remove, v_str)
        };
        if !changed {
            return Some(FastSetOutcome::Done);
        }
        return Some(FastSetOutcome::NeedPostWrite(FastPostWrite {
            need_anim_check: false,
            need_iframe_resize: false,
            clear_rule_cache: true,
            need_cr_record: false,
            need_csp_mark: false,
            attr_write: None,
        }));
    }

    let nid = meta.owner_nid?;
    if fp.has_membrane() {
        return None;
    }
    if crate::webidl::anim::anim_transition::is_transition_watched_prop(kebab)
        && crate::webidl::anim::anim_transition::may_need_mutation_trans_snap_realm(realm, nid)
    {
        return None;
    }
    let has_cr = fast_style_attr_realm_state(isolate, nid)?;
    let node_id = diting_dom::NodeId::new(nid as u32);

    let (existed, has_ns_style, tree_id, attr_text_opt): (bool, bool, u64, Option<String>) = {
        let dom_b = realm.dom_tree.borrow();
        let dom = dom_b.as_ref()?;
        let tree_id = dom.tree_id();
        let view = dom.read_view();
        let cur_rev = view.attr_rev(node_id);
        let node_ref = view.get(node_id);
        let has_ns_style = node_ref.is_some_and(|n| {
            n.attrs().is_some_and(|attrs| {
                attrs
                    .iter()
                    .any(|a| !a.name.ns.is_empty() && a.name.local.as_str() == "style")
            })
        });

        let mut decls = realm.css_decls.borrow_mut();
        let st = decls.get_mut(meta.handle)?;
        let synced_fast = st.last_attr_dom_synced && decl_attr_rev_matches(raw, tree_id, cur_rev);
        let existed = if synced_fast {
            !has_cr || st.last_attr.is_some()
        } else {
            let cur_attr = node_ref.and_then(|n| n.get_attribute_ns("", "style"));
            let ex = !has_cr || cur_attr.is_some();
            if !(st.last_attr_dom_synced && st.last_attr.as_deref() == cur_attr) {
                if cur_attr.is_some_and(|a| contains_ascii_ci(a, b"url(")) {
                    return None;
                }
                st.parse_css_str(cur_attr.unwrap_or(""), None, false, None);
                st.last_attr = cur_attr.map(str::to_string);
                st.last_attr_dom_synced = true;
            }
            decl_attr_rev_stamp(raw, tree_id, cur_rev);
            ex
        };
        if !st
            .entries
            .iter()
            .all(|(k, v, _)| k.is_ascii() && v.is_ascii())
        {
            return None;
        }
        if !mutate_hot_prop_with_fast_path(st, kebab, is_empty_remove, v_str) {
            return Some(FastSetOutcome::Done);
        }
        (
            existed,
            has_ns_style,
            tree_id,
            Some(serialize_css_props_fast(&st.entries)),
        )
    };

    let text = attr_text_opt?;
    let paint_only = fast_parse::is_paint_only_css_prop(kebab);
    let (doc_has_csp, post_rev, w) = {
        let core = realm.dom_core.borrow();
        let dom_g = realm.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let host_g = realm.layout_host.borrow();
        let has_csp = host_g.as_deref().is_some_and(|h| h.csp_meta(None));
        let paint_only_stop = paint_only
            .then(|| dom.snapshot_paint_only_layout_dirty(node_id))
            .flatten();
        let w = if has_ns_style {
            core.set_attribute_ns_strict(dom, host_g.as_deref(), nid, "style", &text, "", false)
        } else {
            core.set_attribute(dom, host_g.as_deref(), nid, "style", &text, "")
        };
        if let Some(stop_hops) = paint_only_stop {
            dom.restore_paint_only_layout_dirty(node_id, stop_hops);
        }
        let post_rev = dom.attr_rev(node_id);
        (has_csp, post_rev, w)
    };

    {
        let mut decls = realm.css_decls.borrow_mut();
        if let Some(st) = decls.get_mut(meta.handle) {
            st.last_attr = Some(text);
            st.last_attr_dom_synced = true;
        }
    }
    decl_attr_rev_stamp(raw, tree_id, post_rev);

    let need_iframe_resize = meta.owner_may_be_iframe && (kebab == "width" || kebab == "height");
    let has_react = w.has_reactions();
    if !w.conn && !need_iframe_resize && existed && !doc_has_csp && !has_react {
        return Some(FastSetOutcome::Done);
    }
    Some(FastSetOutcome::NeedPostWrite(FastPostWrite {
        need_anim_check: w.conn,
        need_iframe_resize,
        clear_rule_cache: false,
        need_cr_record: !existed,
        need_csp_mark: doc_has_csp,
        attr_write: has_react.then_some(w),
    }))
}

#[inline]
fn finish_fast_hot_prop_post_write(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    meta: DeclFastMeta,
    post: FastPostWrite,
) {
    if post.clear_rule_cache {
        finish_rule_decl_write(scope, obj);
    } else if let Some(owner) = decl_owner_obj_fast(scope, obj) {
        if post.need_cr_record
            && let Some(nid) = meta.owner_nid
        {
            let rid =
                crate::webidl::dom::domcore_elem_attr::elem_doc_realm_id_fast(scope, owner, nid);
            crate::dom_wrapper::record_attr_creation_realm(scope, nid, "", "style", rid);
        }
        if post.need_csp_mark {
            crate::webidl::core::v8_util::priv_set_bool(
                scope,
                owner,
                b"diting#styleAttrChecked",
                true,
            );
            crate::webidl::core::v8_util::priv_set_bool(scope, owner, b"diting#clonedCssom", true);
        }
        if let Some(ref w) = post.attr_write {
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            crate::webidl::dom::domcore_elem_attr::handle_dom_attr_write(
                scope, global, owner, w, true,
            );
        }
        if post.need_anim_check {
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            if crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(
                scope, global,
            ) {
                let _ = call_global(scope, global, "_scheduleAnimationCheck", &[owner.into()]);
                let _ = call_global(scope, global, "_scheduleTransitionCheck", &[owner.into()]);
            }
        }
        if post.need_iframe_resize
            && get_prop(scope, owner, "_iframeDoc").is_some_and(|v| v.is_object())
        {
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            crate::webidl::html::htmlelem_img_srcset::on_iframe_viewport_resized(
                scope, global, owner,
            );
        }
    }
}

#[inline]
fn exec_fast_hot_prop_set(
    recv: Local<v8::Value>,
    kebab: &'static str,
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    FAST_HOT_PROP_HITS.fetch_add(1, Ordering::Relaxed);

    if kebab != "transition"
        && let Ok(obj) = Local::<v8::Object>::try_from(recv)
        && let Some(meta) = read_decl_meta_fast(obj)
        && meta.rule_kind == RK_NONE
    {
        // SAFETY: `opts` belongs to the currently entered isolate on this thread.
        let isolate = unsafe { opts.isolate_unchecked() };
        if let Some(outcome) = try_hot_prop_set_no_scope(isolate, obj, meta, kebab, val) {
            match outcome {
                FastSetOutcome::Done => return,
                FastSetOutcome::NeedPostWrite(post) => {
                    // SAFETY: `opts` originates from an active V8 Fast API callback.
                    v8::callback_scope!(unsafe scope, opts);
                    finish_fast_hot_prop_post_write(scope, obj, meta, post);
                    return;
                }
            }
        }
    }
    fast_hot_prop_set_slow(recv, kebab, val, opts);
}

#[inline(never)]
fn fast_hot_prop_set_slow(
    recv: Local<v8::Value>,
    kebab: &'static str,
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
    v8::callback_scope!(unsafe scope, opts);
    hot_prop_set_in_scope(scope, recv, kebab, val);
}

fn hot_prop_set_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Value>,
    kebab: &'static str,
    val: Local<'_, v8::Value>,
) {
    let Ok(this_obj) = Local::<v8::Object>::try_from(recv) else {
        illegal_invocation(scope);
        return;
    };
    let (raw, meta_opt) = if let Some(m) = read_decl_meta_fast(this_obj) {
        (this_obj, Some(m))
    } else {
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        let Some(r) = require_css_decl(scope, global, this_obj) else {
            return;
        };
        let m = read_decl_meta_fast(r);
        (r, m)
    };
    let Some(meta) = meta_opt else {
        let kv = v8_str(scope, kebab);
        let _ = call_method(scope, this_obj, "setProperty", &[kv.into(), val]);
        return;
    };
    if meta.rule_kind == RK_NONE
        && kebab != "transition"
        && let Some(outcome) = try_hot_prop_set_no_scope(scope, raw, meta, kebab, val)
    {
        match outcome {
            FastSetOutcome::Done => return,
            FastSetOutcome::NeedPostWrite(post) => {
                finish_fast_hot_prop_post_write(scope, raw, meta, post);
                return;
            }
        }
    }
    if meta.rule_kind == RK_PAGE && !helpers::prop_allowed_in_rule_kind(Some("page"), kebab) {
        return;
    }
    let owner_opt = decl_owner_obj_fast(scope, raw);
    super::fast_api::with_paint_only_prop_hint(fast_parse::is_paint_only_css_prop(kebab), || {
        set_property_resolved(scope, raw, meta.handle, owner_opt, kebab, val, Ok(false));
    });
}

fn hot_prop_get_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Object>,
    kebab: &str,
    is_css_float: bool,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    let (raw, meta_opt) = if let Some(m) = read_decl_meta_fast(recv) {
        (recv, Some(m))
    } else {
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        let Some(r) = require_css_decl(scope, global, recv) else {
            return;
        };
        let m = read_decl_meta_fast(r);
        (r, m)
    };
    let Some(meta) = meta_opt else {
        let kv = v8_str(scope, kebab);
        if let Some(res) = call_method(scope, recv, "getPropertyValue", &[kv.into()]) {
            rv.set(res);
        } else {
            rv.set(v8::String::empty(scope).into());
        }
        return;
    };
    if meta.rule_kind == RK_PAGE
        && (is_css_float || !helpers::prop_allowed_in_rule_kind(Some("page"), kebab))
    {
        rv.set_undefined();
        return;
    }
    read_prop_value_into_rv(scope, raw, meta, kebab, rv);
}

#[inline]
pub(super) fn read_prop_value_into_rv(
    scope: &mut v8::PinScope<'_, '_>,
    raw: Local<'_, v8::Object>,
    meta: DeclFastMeta,
    kebab: &str,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) {
    if meta.has_owner
        && let Some(owner) = decl_owner_obj_fast(scope, raw)
    {
        pull_style_attr_with_handle(scope, raw, meta.handle, owner);
    }
    let raw_val = with_realm_fast(scope, |realm| {
        realm
            .css_decls
            .borrow()
            .get(meta.handle)
            .map(|st| st.read_prop_value(kebab))
    })
    .flatten()
    .unwrap_or_default();
    if raw_val.is_empty() {
        rv.set(v8::String::empty(scope).into());
        return;
    }
    if kebab == "color" || kebab.ends_with("-color") {
        let formatted = format_css_color_read_value(kebab, &raw_val);
        rv_str(rv, scope, &formatted);
    } else {
        rv_str(rv, scope, &raw_val);
    }
}

webidl_cb!(pub(super) fn cb_css_hot_prop_get(scope, args, mut rv) {
    let idx = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let Some(desc) = HOT_CSS_PROPS.get(idx) else {
        rv.set(v8::String::empty(scope).into());
        return;
    };
    hot_prop_get_in_scope(scope, args.this(), desc.kebab, false, &mut rv);
});

webidl_cb!(pub(super) fn cb_css_hot_prop_set(scope, args) {
    let idx = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let Some(desc) = HOT_CSS_PROPS.get(idx) else {
        return;
    };
    hot_prop_set_in_scope(scope, args.this().into(), desc.kebab, args.get(0));
});

webidl_cb!(pub(super) fn cb_css_decl_cssfloat_get(scope, args, mut rv) {
    hot_prop_get_in_scope(scope, args.this(), "float", true, &mut rv);
});

webidl_cb!(pub(crate) fn cb_css_decl_cssfloat_set(scope, args) {
    hot_prop_set_in_scope(scope, args.this().into(), "float", args.get(0));
});

pub(super) fn install_css_fast_cssfloat(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
) {
    if let (Some(gfn), Some(sfn)) = (
        make_native_fn(scope, cb_css_decl_cssfloat_get, "get cssFloat", 0, None),
        make_native_fn_fast(
            scope,
            cb_css_decl_cssfloat_set,
            FAST_CSS_FLOAT_SET.as_slice(),
            "set cssFloat",
            1,
            None,
        ),
    ) {
        let mut desc = PropertyDescriptor::new_from_get_set(gfn.into(), sfn.into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<Name> = istr(scope, b"cssFloat").into();
        let _ = proto.define_property(scope, k, &desc);
    }
}

// ============================================================================
// 3. Unit tests (TurboFan Fast API hit proof, DOM sync, edge cases, snapshot)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[test]
    fn css_props_fast_api_15k_turbofan_dom_sync_and_edge_cases() {
        crate::init_runtime();
        let mut vm = diting_runtime::Vm::new();
        let dom = diting_dom::DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        let div =
            dom.new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("div"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, body);
        dom.append_child(body, div);
        let div_nid = div.raw() as i32;
        let core = Rc::new(crate::DomCore::new());
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, core);

        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::cssom::css_dom::install_css_names(scope, global);
            crate::webidl::cssom::css_dom::install_dataset_style(scope, global);
            super::super::install_css_style_decl(scope, global);

            let tmpl = v8::FunctionTemplate::builder(
                |_s: &mut v8::PinScope<'_, '_>,
                 _a: v8::FunctionCallbackArguments<'_>,
                 _r: v8::ReturnValue<'_, v8::Value>| {},
            )
            .build(scope);
            tmpl.instance_template(scope)
                .set_internal_field_count(crate::dom_wrapper::DOM_PACKED_FIELD_COUNT);
            let el_obj = tmpl
                .get_function(scope)
                .unwrap()
                .new_instance(scope, &[])
                .unwrap();
            crate::dom_wrapper::stamp_dom_packed(
                el_obj,
                Some(div_nid),
                crate::dom_wrapper::DOM_BRAND_NODE
                    | crate::dom_wrapper::DOM_BRAND_ELEMENT
                    | crate::dom_wrapper::DOM_BRAND_HTML,
            );
            let style = super::super::create_decl_raw(scope, global, Some(el_obj.into())).unwrap();
            let k_style = v8::String::new(scope, "__elStyle").unwrap();
            let _ = global.set(scope, k_style.into(), style.into());

            let base_proto = super::super::css_decl_proto(scope, global).unwrap();
            let iframe_proto =
                v8::Object::with_prototype_and_properties(scope, base_proto.into(), &[], &[]);
            let iframe_style = super::super::create_decl_raw(scope, global, None).unwrap();
            let _ = iframe_style.set_prototype(scope, iframe_proto.into());
            let k_if = v8::String::new(scope, "__iframeStyle").unwrap();
            let _ = global.set(scope, k_if.into(), iframe_style.into());

            let dummy_rule = v8::Object::new(scope);
            let page_style = super::super::create_rule_decl_fast(
                scope,
                global,
                "margin: 10px; size: A4;",
                dummy_rule,
                "page",
            )
            .unwrap();
            let k_page = v8::String::new(scope, "__pageStyle").unwrap();
            let _ = global.set(scope, k_page.into(), page_style.into());
        });

        let before_hits = FAST_HOT_PROP_HITS.load(Ordering::Relaxed);
        let res = vm
            .eval_string(
                r#"
            (() => {
                'use strict';
                const s = globalThis.__elStyle;
                const ifs = globalThis.__iframeStyle;
                const ps = globalThis.__pageStyle;

                if (!(s instanceof CSSStyleDeclaration)) throw new Error('instanceof failed');
                if (Object.getPrototypeOf(s) !== CSSStyleDeclaration.prototype) {
                    throw new Error('proto mismatch');
                }
                if (Object.prototype.hasOwnProperty.call(s, 'cssFloat')) {
                    throw new Error('cssFloat must live on prototype, not own');
                }
                if (!('cssFloat' in s)) throw new Error('cssFloat missing from proto');

                function hotPropsLoop(decl, n) {
                    for (let i = 0; i < n; i++) {
                        const px = (i & 63) + 'px';
                        decl.display = (i & 1) === 0 ? 'block' : 'none';
                        decl.transform = 'translateX(' + px + ')';
                        decl.width = px;
                        decl.opacity = (i & 1) === 0 ? '1' : '0.5';
                        decl.backgroundColor = (i & 1) === 0 ? 'red' : 'blue';
                        decl.cssFloat = (i & 1) === 0 ? 'left' : 'right';
                    }
                }
                hotPropsLoop(s, 15000);
                hotPropsLoop(ifs, 15000);
                if (s.display !== 'none' || s.width !== '23px' || s.opacity !== '0.5'
                    || s.backgroundColor !== 'blue' || s.transform !== 'translateX(23px)'
                    || s.cssFloat !== 'right' || s.float !== 'right') {
                    throw new Error('post-loop mismatch: ' + s.cssText);
                }

                for (let i = 0; i < 4000; i++) {
                    s.setProperty('height', (i & 31) + 'px');
                    s.cssText = 'display: flex; width: ' + (i & 31) + 'px;';
                }
                if (s.display !== 'flex' || s.width !== '31px') {
                    throw new Error('post-csstext mismatch: ' + s.cssText);
                }

                s.cssText = '';
                s['background-color'] = 'rgb(1, 2, 3)';
                s.webkitTransform = 'scale(2)';
                if (s.backgroundColor !== 'rgb(1, 2, 3)' || s['background-color'] !== 'rgb(1, 2, 3)') {
                    throw new Error('dashed bg-color failed: ' + s.cssText);
                }
                if (s.getPropertyValue('-webkit-transform') !== 'scale(2)'
                    || s.webkitTransform !== 'scale(2)'
                    || s.WebkitTransform !== 'scale(2)') {
                    throw new Error('webkitTransform failed: ' + s.cssText);
                }
                if (s.length !== 2 || s[0] !== 'background-color' || s[1] !== '-webkit-transform'
                    || s[2] !== undefined || s[99] !== undefined) {
                    throw new Error('indexed access failed: len=' + s.length + ' [0]=' + s[0]);
                }
                if (!(0 in s) || (99 in s)) throw new Error('index `in` failed');
                if (!('color' in s) || !('object-fit' in s) || !('background-color' in s)) {
                    throw new Error('named `in` failed');
                }
                const keys = Object.keys(s);
                if (!keys.includes('0') || !keys.includes('1')
                    || !keys.includes('color') || !keys.includes('display')
                    || !keys.includes('fontSize') || keys.includes('background-color')) {
                    throw new Error('Object.keys failed');
                }
                const d0 = Object.getOwnPropertyDescriptor(s, '0');
                if (!d0 || d0.value !== 'background-color' || d0.writable !== false
                    || d0.enumerable !== true || d0.configurable !== true) {
                    throw new Error('idx descriptor failed: ' + JSON.stringify(d0));
                }

                s.cssText = 'color: red !important;';
                s.color = 'green !important';
                if (s.color !== 'red' || s.getPropertyPriority('color') !== 'important') {
                    throw new Error('!important in value mutated');
                }
                s.color = undefined;
                if (s.color !== 'red') throw new Error('undefined mutated');
                s.color = null;
                if (s.color !== '' || s.length !== 0) throw new Error('null remove failed');
                s.display = 'grid';
                s.display = '';
                if (s.display !== '') throw new Error('empty remove failed');

                if (ps.margin !== '10px' || ps.size !== 'a4'
                    || ps.display !== undefined || ps.cssFloat !== undefined) {
                    throw new Error('page rule mismatch: margin=' + ps.margin
                        + ' size=' + ps.size + ' disp=' + ps.display + ' fl=' + ps.cssFloat);
                }
                ps['page-orientation'] = 'rotate-left';
                if (ps.pageOrientation !== 'rotate-left') {
                    throw new Error('pageOrientation set failed: ' + ps.pageOrientation);
                }

                const dispDesc = Object.getOwnPropertyDescriptor(s, 'display');
                const floatDesc = Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype, 'cssFloat');
                const bads = [{}, null, undefined, 42, new Proxy(s, {})];
                for (let i = 0; i < 3000; i++) {
                    const b = bads[i % bads.length];
                    let t1 = false, t2 = false, t3 = false;
                    try { dispDesc.set.call(b, 'none'); } catch (e) { t1 = e instanceof TypeError; }
                    try { dispDesc.get.call(b); } catch (e) { t2 = e instanceof TypeError; }
                    try { floatDesc.set.call(b, 'left'); } catch (e) { t3 = e instanceof TypeError; }
                    if (!t1 || !t2 || !t3) {
                        throw new Error('invalid receiver failed at i=' + i + ' ' + [t1, t2, t3]);
                    }
                }
                s.display = 'inline-block';
                return 'OK';
            })()
            "#,
            )
            .unwrap();
        assert_eq!(res, "OK");

        let fast_hits = FAST_HOT_PROP_HITS.load(Ordering::Relaxed) - before_hits;
        eprintln!("[Track 12A] V8 158 TurboFan Fast API hot CSS prop hits = {fast_hits}");
        assert!(
            fast_hits > 10_000,
            "expected V8 158 TurboFan Fast API hits > 10,000 on hot CSS property setters, got {fast_hits}"
        );

        let style_attr = vm.with_scope(|scope| {
            crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.get_attribute_ns(div_nid, "", "style")
            })
            .flatten()
        });
        assert_eq!(
            style_attr.as_deref(),
            Some("display: inline-block;"),
            "DomTree style attribute must stay synced after Fast API writes"
        );
    }

    #[test]
    fn css_decl_snapshot_roundtrip() {
        crate::init_runtime();
        let hooks: &[(&str, diting_runtime::SnapshotHook)] = &[("", |cs, global| {
            crate::webidl::cssom::css_dom::install_css_names(cs, global);
            crate::webidl::cssom::css_dom::install_dataset_style(cs, global);
            super::super::install_css_style_decl(cs, global);
            super::super::props_tmpl::warm_templates_for_snapshot_test(cs, global);
        })];
        let bytes = diting_runtime::vm::create_snapshot_with_hooks(&[], &[], hooks);
        assert!(!bytes.is_empty());
        let blob: &'static [u8] = Box::leak(bytes.into_boxed_slice());
        let mut vm = diting_runtime::vm::Vm::from_snapshot(blob).expect("restore snapshot");
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let style = super::super::create_decl_raw(scope, global, None).unwrap();
            let k = v8::String::new(scope, "__snapStyle").unwrap();
            let _ = global.set(scope, k.into(), style.into());
        });
        let out = vm
            .eval_string(
                r#"
                (() => {
                    const s = globalThis.__snapStyle;
                    for (let i = 0; i < 6000; i++) {
                        s.display = (i & 1) ? 'block' : 'none';
                        s.width = (i & 15) + 'px';
                    }
                    return [
                        s instanceof CSSStyleDeclaration,
                        s.display,
                        s.width,
                        s[0],
                        s[1],
                        s.length,
                        s['background-color'] = 'red',
                        s.backgroundColor,
                    ].join('|');
                })()
                "#,
            )
            .unwrap();
        assert_eq!(out, "true|block|15px|display|width|2|red|red");
    }

    #[test]
    fn wave25a_css_parser_fast_paths_and_attr_rev_sync_exact_cssom_parity() {
        crate::init_runtime();
        let mut vm = diting_runtime::Vm::new();
        let dom = diting_dom::DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        let div =
            dom.new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("div"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, body);
        dom.append_child(body, div);
        let div_nid = div.raw() as i32;
        let dom_ref = dom.clone();
        let core = Rc::new(crate::DomCore::new());
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, core);

        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::cssom::css_dom::install_css_names(scope, global);
            crate::webidl::cssom::css_dom::install_dataset_style(scope, global);
            super::super::install_css_style_decl(scope, global);

            let tmpl = v8::FunctionTemplate::builder(
                |_s: &mut v8::PinScope<'_, '_>,
                 _a: v8::FunctionCallbackArguments<'_>,
                 _r: v8::ReturnValue<'_, v8::Value>| {},
            )
            .build(scope);
            tmpl.instance_template(scope)
                .set_internal_field_count(crate::dom_wrapper::DOM_PACKED_FIELD_COUNT);
            let el_obj = tmpl
                .get_function(scope)
                .unwrap()
                .new_instance(scope, &[])
                .unwrap();
            crate::dom_wrapper::stamp_dom_packed(
                el_obj,
                Some(div_nid),
                crate::dom_wrapper::DOM_BRAND_NODE
                    | crate::dom_wrapper::DOM_BRAND_ELEMENT
                    | crate::dom_wrapper::DOM_BRAND_HTML,
            );
            let style = super::super::create_decl_raw(scope, global, Some(el_obj.into())).unwrap();
            let k_style = v8::String::new(scope, "__elStyle").unwrap();
            let _ = global.set(scope, k_style.into(), style.into());
        });

        // Exercise Ignition (non-TurboFan single-call `cb_css_hot_prop_set`) first!
        let res = vm
            .eval_string(
                r#"
            (() => {
                'use strict';
                const s = globalThis.__elStyle;
                const check = (cond, msg) => { if (!cond) throw new Error(msg + ' | cssText=' + s.cssText); };

                // 1. display keywords, case folding, whitespace, empty remove, invalid no-op, !important reject.
                for (const kw of ['none', 'block', 'inline', 'inline-block', 'flex', 'grid', 'contents', 'table']) {
                    s.display = kw;
                    check(s.display === kw, 'display ' + kw);
                }
                s.display = '  BLOCK  ';
                check(s.display === 'block', 'display uppercase trim');
                s.display = 'not-a-display';
                check(s.display === 'block', 'invalid display must be no-op');
                s.display = 'none !important';
                check(s.display === 'block', '!important in value must be rejected');
                s.display = '';
                check(s.display === '' && s.cssText === '', 'empty remove');

                // 2. visibility, position, overflow, pointerEvents.
                s.visibility = 'hidden';
                s.visibility = 'bogus';
                check(s.visibility === 'hidden', 'visibility');
                s.position = 'absolute';
                s.position = 'floating';
                check(s.position === 'absolute', 'position');
                s.overflow = 'hidden';
                check(s.overflow === 'hidden' && s.overflowX === 'hidden' && s.overflowY === 'hidden', 'overflow shorthand');
                s.overflow = 'auto scroll';
                check(s.overflow === 'auto scroll', 'overflow 2-value fallback');
                s.pointerEvents = 'none';
                check(s.pointerEvents === 'none', 'pointerEvents');
                s.cssText = '';

                // 3. Lengths, negative rejection on width/padding, numeric normalization fallback, inset merge.
                s.display = 'inline';
                s.left = '120px';
                s.top = '45.5px';
                check(s.cssText === 'display: inline; left: 120px; top: 45.5px;', 'non-merged inset serialize');
                s.left = '-12px';
                check(s.left === '-12px', 'negative left allowed');
                s.left = '-0px';
                check(s.left === '0px', '-0px normalizes via fallback');
                s.left = '.5px';
                check(s.left === '0.5px', '.5px normalizes via fallback');
                s.left = '0';
                check(s.left === '0', 'unitless zero length');
                s.left = '123';
                check(s.left === '0', 'unitless nonzero length rejected');
                s.width = '80%';
                s.width = '-10px';
                check(s.width === '80%', 'negative width rejected');
                s.paddingLeft = '6px';
                s.paddingLeft = '-4px';
                check(s.paddingLeft === '6px', 'negative padding rejected');
                s.marginTop = '-8px';
                check(s.marginTop === '-8px', 'negative margin allowed');
                s.cssText = '';
                s.top = '1px';
                s.right = '2px';
                s.bottom = '3px';
                s.left = '4px';
                check(s.cssText === 'inset: 1px 2px 3px 4px;', 'full 4-side inset shorthand merge');

                // 4. opacity & zIndex.
                s.cssText = '';
                s.opacity = '0.5';
                check(s.opacity === '0.5', 'opacity fast');
                s.opacity = '0.50';
                check(s.opacity === '0.5', 'opacity trailing zero fallback');
                s.opacity = 'abc';
                check(s.opacity === '0.5', 'opacity invalid rejected');
                s.zIndex = '42';
                check(s.zIndex === '42', 'zIndex fast');
                s.zIndex = '-7';
                check(s.zIndex === '-7', 'zIndex negative fast');
                s.zIndex = 'auto';
                check(s.zIndex === 'auto', 'zIndex auto fast');
                s.zIndex = '1.5';
                check(s.zIndex === 'auto', 'zIndex float rejected');

                // 5. !important preservation & normal overwrite.
                s.cssText = 'display: block !important;';
                s.display = 'none !important';
                check(s.display === 'block' && s.getPropertyPriority('display') === 'important', '!important preserved');
                s.display = 'inline';
                check(s.display === 'inline' && s.getPropertyPriority('display') === '', 'normal overwrite clears priority');

                s.cssText = '';
                s.display = 'inline';
                s.left = '12px';
                s.top = '34px';
                return s.cssText;
            })()
            "#,
            )
            .unwrap();
        assert_eq!(res, "display: inline; left: 12px; top: 34px;");

        // Verify DomTree `style` attribute matches CSSOM bit-for-bit.
        let attr1 = vm.with_scope(|scope| {
            crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.get_attribute_ns(div_nid, "", "style")
            })
            .flatten()
        });
        assert_eq!(
            attr1.as_deref(),
            Some("display: inline; left: 12px; top: 34px;")
        );

        // Simulate external `setAttribute("style", ...)` + unrelated `setAttribute("id", ...)`
        // to prove internal field 4 `attr_rev` cache invalidates and re-syncs cleanly!
        dom_ref.set_attribute_fast(div, "style", "display: flex; color: red;", false, false);
        dom_ref.set_attribute_fast(div, "id", "target", false, false);
        let res2 = vm
            .eval_string(
                r#"
            (() => {
                const s = globalThis.__elStyle;
                if (s.display !== 'flex' || s.color !== 'red') {
                    throw new Error('external style attr not pulled: ' + s.cssText);
                }
                s.left = '9px';
                return s.cssText;
            })()
            "#,
            )
            .unwrap();
        assert_eq!(res2, "display: flex; color: red; left: 9px;");
        let attr2 = vm.with_scope(|scope| {
            crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.get_attribute_ns(div_nid, "", "style")
            })
            .flatten()
        });
        assert_eq!(
            attr2.as_deref(),
            Some("display: flex; color: red; left: 9px;")
        );
    }

    #[test]
    fn wave25_s2a_paint_only_transform_skips_layout_dirty_and_preserves_cssom_parity() {
        use diting_dom::tree::{DIRTY_ALL_MASK, DIRTY_LAYOUT_MASK, DIRTY_STYLE_SELF};
        crate::init_runtime();
        let mut vm = diting_runtime::Vm::new();
        let dom = diting_dom::DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        let div =
            dom.new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("div"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, body);
        dom.append_child(body, div);
        let div_nid = div.raw() as i32;
        let dom_ref = dom.clone();
        let doc = dom_ref.document();
        let core = Rc::new(crate::DomCore::new());
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, core);

        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::cssom::css_dom::install_css_names(scope, global);
            crate::webidl::cssom::css_dom::install_dataset_style(scope, global);
            super::super::install_css_style_decl(scope, global);

            let tmpl = v8::FunctionTemplate::builder(
                |_s: &mut v8::PinScope<'_, '_>,
                 _a: v8::FunctionCallbackArguments<'_>,
                 _r: v8::ReturnValue<'_, v8::Value>| {},
            )
            .build(scope);
            tmpl.instance_template(scope)
                .set_internal_field_count(crate::dom_wrapper::DOM_PACKED_FIELD_COUNT);
            let el_obj = tmpl
                .get_function(scope)
                .unwrap()
                .new_instance(scope, &[])
                .unwrap();
            crate::dom_wrapper::stamp_dom_packed(
                el_obj,
                Some(div_nid),
                crate::dom_wrapper::DOM_BRAND_NODE
                    | crate::dom_wrapper::DOM_BRAND_ELEMENT
                    | crate::dom_wrapper::DOM_BRAND_HTML,
            );
            let style = super::super::create_decl_raw(scope, global, Some(el_obj.into())).unwrap();
            let k_style = v8::String::new(scope, "__elStyle").unwrap();
            let _ = global.set(scope, k_style.into(), style.into());
        });

        // Warm DomTree match cache so `set_attribute_fast` runs `stamp_attr_dirty_direct`.
        let _ = dom_ref.rule_match_sets_incremental(&["div"], 1);

        // 1. Paint-only writes (`transform`, `opacity`, `visibility`, `color`,
        //    `backgroundColor`, `setProperty('transform', ...)`) must NEVER stamp
        //    `DIRTY_LAYOUT_MASK` while stamping `DIRTY_STYLE_SELF` and preserving
        //    exact CSSOM serialization.
        for (js, expected_css) in [
            (
                "__elStyle.transform = 'translate(120px, -45.5px)'",
                "transform: translate(120px, -45.5px);",
            ),
            (
                "__elStyle.transform = 'translate3d(10px, 20px, 0px)'",
                "transform: translate3d(10px, 20px, 0px);",
            ),
            ("__elStyle.transform = 'none'", "transform: none;"),
            (
                "__elStyle.setProperty('transform', 'translate(5px, 6px)')",
                "transform: translate(5px, 6px);",
            ),
            (
                "__elStyle.opacity = '0.75'",
                "transform: translate(5px, 6px); opacity: 0.75;",
            ),
            (
                "__elStyle.visibility = 'hidden'",
                "transform: translate(5px, 6px); opacity: 0.75; visibility: hidden;",
            ),
            (
                "__elStyle.color = 'red'",
                "transform: translate(5px, 6px); opacity: 0.75; visibility: hidden; color: red;",
            ),
            (
                "__elStyle.backgroundColor = 'blue'",
                "transform: translate(5px, 6px); opacity: 0.75; visibility: hidden; color: red; background-color: blue;",
            ),
        ] {
            dom_ref.clear_dirty_subtree(doc, DIRTY_ALL_MASK);
            let got = vm
                .eval_string(&format!("(() => {{ {js}; return __elStyle.cssText; }})()"))
                .unwrap();
            assert_eq!(got, expected_css, "CSSOM parity mismatch for {js}");
            assert!(
                !dom_ref.has_dirty_in_subtree(doc, DIRTY_LAYOUT_MASK),
                "paint-only write `{js}` must NOT stamp DIRTY_LAYOUT_MASK"
            );
            assert_ne!(
                dom_ref.dirty_bits(div) & DIRTY_STYLE_SELF,
                0,
                "paint-only write `{js}` must stamp DIRTY_STYLE_SELF"
            );
        }

        // 2. Layout-affecting writes (`left`, `width`) MUST still stamp DIRTY_LAYOUT_MASK.
        for js in ["__elStyle.left = '12px'", "__elStyle.width = '200px'"] {
            dom_ref.clear_dirty_subtree(doc, DIRTY_ALL_MASK);
            let _ = vm.eval_string(&format!("(() => {{ {js}; }})()")).unwrap();
            assert!(
                dom_ref.has_dirty_in_subtree(doc, DIRTY_LAYOUT_MASK),
                "layout write `{js}` MUST stamp DIRTY_LAYOUT_MASK"
            );
        }

        // 3. `font-variant` longhands (including `font-variant-alternates`,
        //    `font-variant-east-asian`, `font-variant-position`, `font-variant-emoji`)
        //    must be exposed as dashed & camelCase properties on `CSSStyleDeclaration`.
        let fv_ok = vm
            .eval_string(
                "(() => { \
                    __elStyle.cssText = ''; \
                    __elStyle.fontVariant = 'normal'; \
                    return [ \
                        __elStyle['font-variant-alternates'], \
                        __elStyle['font-variant-east-asian'], \
                        __elStyle['font-variant-position'], \
                        __elStyle['font-variant-emoji'], \
                        __elStyle.fontVariantAlternates \
                    ].join('|'); \
                })()",
            )
            .unwrap();
        assert_eq!(fv_ok, "normal|normal|normal|normal|normal");

        // 4. Namespaced `style` attribute placed BEFORE the null-namespace `style`
        //    attribute must never clobber CSSOM reads or writes on `el.style`.
        dom_ref.with_node_mut(div, |n| n.remove_attribute_ns("", "style"));
        dom_ref.note_attr_change(div, "style", None, None);
        dom_ref.set_attribute_ns_noted(div, "https://example.com/attributes", "style", "before");
        dom_ref.set_attribute_ns_noted(div, "", "style", "color: green");
        dom_ref.set_attribute_ns_noted(div, "https://example.com/attributes", "style", "after");
        let ns_color = vm
            .eval_string("(() => { return __elStyle.color; })()")
            .unwrap();
        assert_eq!(ns_color, "green");
        let _ = vm
            .eval_string("(() => { __elStyle.backgroundColor = 'blue'; })()")
            .unwrap();
        let ns_attr_val = dom_ref
            .with_node(div, |n| {
                n.get_attribute_ns("https://example.com/attributes", "style")
                    .map(str::to_string)
            })
            .flatten();
        let null_attr_val = dom_ref
            .with_node(div, |n| n.get_attribute_ns("", "style").map(str::to_string))
            .flatten();
        assert_eq!(ns_attr_val.as_deref(), Some("after"));
        assert_eq!(
            null_attr_val.as_deref(),
            Some("color: green; background-color: blue;")
        );
    }
}
