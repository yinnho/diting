//! Pure-Rust copy-on-write storage (`Option<Rc<NativeColdAttrs>>`) and V8 158
//! `Type::Void` Fast API setters for the 17 cold `CanvasRenderingContext2D`
//! state attributes (`lang`, `direction`, `fontKerning`, `fontStretch`,
//! `fontVariantCaps`, `letterSpacing`, `textRendering`, `wordSpacing`,
//! `filter`, `imageSmoothingQuality`, `shadowColor`, `imageSmoothingEnabled`,
//! `shadowOffsetX`, `shadowOffsetY`, `shadowBlur`, `miterLimit`,
//! `lineDashOffset`) plus `lineDash`.
//!
//! Storing these natively in `NativeC2dState` lets `save()` / `restore()`
//! snapshot and restore them via O(1) `Rc::clone` with ZERO `PRIV_C2D_ATTR`
//! V8 objects and ZERO `restore_attr_snap` / `v8::Object::Get` calls.

use std::borrow::Cow;
use std::rc::Rc;
use v8::Local;

use super::canvas_api::{
    cb_ctx_set_line_dash_impl, check_ctx_receiver, enum_allowed, get_or_init_ctx_state,
    is_css_length, is_valid_filter,
};
use super::canvas2d_raster::{c2d_id_fast, with_c2d_native, with_c2d_native_mut};
use crate::webidl::core::convert::boolean;
use crate::webidl::core::v8_util::istr;
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, push_fast_cfunc_refs,
};

#[derive(Clone, Debug)]
pub(crate) struct NativeColdAttrs {
    pub(crate) lang: Cow<'static, str>,
    pub(crate) direction: &'static str,
    pub(crate) font_kerning: &'static str,
    pub(crate) font_stretch: &'static str,
    pub(crate) font_variant_caps: &'static str,
    pub(crate) letter_spacing: Cow<'static, str>,
    pub(crate) text_rendering: &'static str,
    pub(crate) word_spacing: Cow<'static, str>,
    pub(crate) filter: Cow<'static, str>,
    pub(crate) image_smoothing_quality: &'static str,
    pub(crate) shadow_color: Cow<'static, str>,
    pub(crate) image_smoothing_enabled: bool,
    pub(crate) shadow_offset_x: f64,
    pub(crate) shadow_offset_y: f64,
    pub(crate) shadow_blur: f64,
    pub(crate) miter_limit: f64,
    pub(crate) line_dash_offset: f64,
    pub(crate) line_dash: Vec<f64>,
}

impl Default for NativeColdAttrs {
    fn default() -> Self {
        Self {
            lang: Cow::Borrowed("inherit"),
            direction: "inherit",
            font_kerning: "auto",
            font_stretch: "normal",
            font_variant_caps: "normal",
            letter_spacing: Cow::Borrowed("0px"),
            text_rendering: "auto",
            word_spacing: Cow::Borrowed("0px"),
            filter: Cow::Borrowed("none"),
            image_smoothing_quality: "low",
            shadow_color: Cow::Borrowed("rgba(0, 0, 0, 0)"),
            image_smoothing_enabled: true,
            shadow_offset_x: 0.0,
            shadow_offset_y: 0.0,
            shadow_blur: 0.0,
            miter_limit: 10.0,
            line_dash_offset: 0.0,
            line_dash: Vec::new(),
        }
    }
}

#[inline]
fn str_to_v8<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::Value> {
    if s.is_ascii() {
        v8::String::new_from_one_byte(scope, s.as_bytes(), v8::NewStringType::Normal)
            .unwrap_or_else(|| v8::String::empty(scope))
            .into()
    } else {
        v8::String::new(scope, s)
            .unwrap_or_else(|| v8::String::empty(scope))
            .into()
    }
}

pub(super) fn get_cold_attr_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    c2d_id: u64,
    idx: usize,
) -> Option<Local<'s, v8::Value>> {
    let cold_opt: Option<Option<Rc<NativeColdAttrs>>> =
        with_c2d_native(c2d_id, |ns| ns.cold_attrs.clone());
    let cold_ref = cold_opt?;
    let c = cold_ref.as_deref();
    let v: Local<'s, v8::Value> = match idx {
        0 => match c {
            Some(a) => str_to_v8(scope, &a.lang),
            None => istr(scope, b"inherit").into(),
        },
        1 => istr(scope, c.map_or("inherit", |a| a.direction).as_bytes()).into(),
        2 => istr(scope, c.map_or("auto", |a| a.font_kerning).as_bytes()).into(),
        3 => istr(scope, c.map_or("normal", |a| a.font_stretch).as_bytes()).into(),
        4 => istr(
            scope,
            c.map_or("normal", |a| a.font_variant_caps).as_bytes(),
        )
        .into(),
        5 => match c {
            Some(a) => str_to_v8(scope, &a.letter_spacing),
            None => istr(scope, b"0px").into(),
        },
        6 => istr(scope, c.map_or("auto", |a| a.text_rendering).as_bytes()).into(),
        7 => match c {
            Some(a) => str_to_v8(scope, &a.word_spacing),
            None => istr(scope, b"0px").into(),
        },
        8 => match c {
            Some(a) => str_to_v8(scope, &a.filter),
            None => istr(scope, b"none").into(),
        },
        9 => istr(
            scope,
            c.map_or("low", |a| a.image_smoothing_quality).as_bytes(),
        )
        .into(),
        10 => match c {
            Some(a) => str_to_v8(scope, &a.shadow_color),
            None => istr(scope, b"rgba(0, 0, 0, 0)").into(),
        },
        11 => v8::Boolean::new(scope, c.is_none_or(|a| a.image_smoothing_enabled)).into(),
        12 => v8::Number::new(scope, c.map_or(0.0, |a| a.shadow_offset_x)).into(),
        13 => v8::Number::new(scope, c.map_or(0.0, |a| a.shadow_offset_y)).into(),
        14 => v8::Number::new(scope, c.map_or(0.0, |a| a.shadow_blur)).into(),
        15 => v8::Number::new(scope, c.map_or(10.0, |a| a.miter_limit)).into(),
        16 => v8::Number::new(scope, c.map_or(0.0, |a| a.line_dash_offset)).into(),
        _ => return None,
    };
    Some(v)
}

#[inline]
fn set_cold_f64_by_id(c2d_id: u64, idx: usize, n: f64) -> bool {
    let valid = match idx {
        12 | 13 | 16 => n.is_finite(),
        14 => n.is_finite() && n >= 0.0,
        15 => n.is_finite() && n > 0.0,
        _ => false,
    };
    if !valid {
        return true;
    }
    let default: f64 = if idx == 15 { 10.0 } else { 0.0 };
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.cold_attrs.is_none() && n.to_bits() == default.to_bits() {
            return;
        }
        let a = Rc::make_mut(
            ns.cold_attrs
                .get_or_insert_with(|| Rc::new(NativeColdAttrs::default())),
        );
        match idx {
            12 => a.shadow_offset_x = n,
            13 => a.shadow_offset_y = n,
            14 => a.shadow_blur = n,
            15 => a.miter_limit = n,
            16 => a.line_dash_offset = n,
            _ => {}
        }
    })
    .is_some()
}

#[inline]
fn set_cold_bool_by_id(c2d_id: u64, b: bool) -> bool {
    with_c2d_native_mut(c2d_id, |ns| {
        if ns.cold_attrs.is_none() && b {
            return;
        }
        let a = Rc::make_mut(
            ns.cold_attrs
                .get_or_insert_with(|| Rc::new(NativeColdAttrs::default())),
        );
        a.image_smoothing_enabled = b;
    })
    .is_some()
}

pub(super) fn set_cold_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    c2d_id: u64,
    idx: usize,
    name: &str,
    v: Local<'_, v8::Value>,
) -> bool {
    if let Some(allowed) = enum_allowed(name) {
        let Some(s) = v.to_string(scope) else {
            return true;
        };
        let mut buf = [0u8; 32];
        let matched = if let Some(ascii) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut buf)
        {
            allowed.iter().copied().find(|&op| op == ascii)
        } else {
            let rs = s.to_rust_string_lossy(scope);
            allowed.iter().copied().find(|&op| op == rs)
        };
        let Some(val) = matched else {
            return true;
        };
        return with_c2d_native_mut(c2d_id, |ns| {
            let is_def = match idx {
                1 => val == "inherit",
                2 | 6 => val == "auto",
                3 | 4 => val == "normal",
                9 => val == "low",
                _ => false,
            };
            if ns.cold_attrs.is_none() && is_def {
                return;
            }
            let a = Rc::make_mut(
                ns.cold_attrs
                    .get_or_insert_with(|| Rc::new(NativeColdAttrs::default())),
            );
            match idx {
                1 => a.direction = val,
                2 => a.font_kerning = val,
                3 => a.font_stretch = val,
                4 => a.font_variant_caps = val,
                6 => a.text_rendering = val,
                9 => a.image_smoothing_quality = val,
                _ => {}
            }
        })
        .is_some();
    }
    match idx {
        0 => {
            let Some(s) = v.to_string(scope) else {
                return true;
            };
            let rs = s.to_rust_string_lossy(scope);
            with_c2d_native_mut(c2d_id, |ns| {
                if ns.cold_attrs.is_none() && rs == "inherit" {
                    return;
                }
                let a = Rc::make_mut(
                    ns.cold_attrs
                        .get_or_insert_with(|| Rc::new(NativeColdAttrs::default())),
                );
                a.lang = Cow::Owned(rs);
            })
            .is_some()
        }
        5 | 7 => {
            let Some(s) = v.to_string(scope) else {
                return true;
            };
            let rs = s.to_rust_string_lossy(scope);
            if !is_css_length(&rs) {
                return true;
            }
            with_c2d_native_mut(c2d_id, |ns| {
                if ns.cold_attrs.is_none() && rs == "0px" {
                    return;
                }
                let a = Rc::make_mut(
                    ns.cold_attrs
                        .get_or_insert_with(|| Rc::new(NativeColdAttrs::default())),
                );
                if idx == 5 {
                    a.letter_spacing = Cow::Owned(rs);
                } else {
                    a.word_spacing = Cow::Owned(rs);
                }
            })
            .is_some()
        }
        8 => {
            let Some(s) = v.to_string(scope) else {
                return true;
            };
            let trimmed = s.to_rust_string_lossy(scope).trim().to_string();
            if !is_valid_filter(&trimmed) {
                return true;
            }
            with_c2d_native_mut(c2d_id, |ns| {
                if ns.cold_attrs.is_none() && trimmed == "none" {
                    return;
                }
                let a = Rc::make_mut(
                    ns.cold_attrs
                        .get_or_insert_with(|| Rc::new(NativeColdAttrs::default())),
                );
                a.filter = Cow::Owned(trimmed);
            })
            .is_some()
        }
        10 => {
            let Some(s) = v.to_string(scope) else {
                return true;
            };
            let trimmed = s.to_rust_string_lossy(scope).trim().to_string();
            if trimmed.is_empty() {
                return true;
            }
            with_c2d_native_mut(c2d_id, |ns| {
                if ns.cold_attrs.is_none() && trimmed == "rgba(0, 0, 0, 0)" {
                    return;
                }
                let a = Rc::make_mut(
                    ns.cold_attrs
                        .get_or_insert_with(|| Rc::new(NativeColdAttrs::default())),
                );
                a.shadow_color = Cow::Owned(trimmed);
            })
            .is_some()
        }
        11 => {
            let b = boolean(scope, v);
            set_cold_bool_by_id(c2d_id, b)
        }
        12..=16 => match v.number_value(scope) {
            Some(n) => set_cold_f64_by_id(c2d_id, idx, n),
            None => true,
        },
        _ => false,
    }
}

pub(super) fn get_line_dash_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    c2d_id: u64,
) -> Option<Local<'s, v8::Array>> {
    let cold = with_c2d_native(c2d_id, |ns| ns.cold_attrs.clone())?;
    let Some(c) = cold else {
        return Some(v8::Array::new(scope, 0));
    };
    let out = v8::Array::new(scope, c.line_dash.len() as i32);
    for (i, &n) in c.line_dash.iter().enumerate() {
        out.set_index(scope, i as u32, v8::Number::new(scope, n).into());
    }
    Some(out)
}

#[inline]
pub(super) fn set_line_dash_native(c2d_id: u64, mut nums: Vec<f64>) -> bool {
    with_c2d_native_mut(c2d_id, |ns| {
        if nums.is_empty() {
            ns.has_line_dash = false;
            if let Some(ref mut rc) = ns.cold_attrs
                && !rc.line_dash.is_empty()
            {
                Rc::make_mut(rc).line_dash.clear();
            }
            return;
        }
        if nums.len() % 2 == 1 {
            let orig_len = nums.len();
            nums.reserve(orig_len);
            for i in 0..orig_len {
                let v = nums[i];
                nums.push(v);
            }
        }
        ns.has_line_dash = true;
        let a = Rc::make_mut(
            ns.cold_attrs
                .get_or_insert_with(|| Rc::new(NativeColdAttrs::default())),
        );
        a.line_dash = nums;
    })
    .is_some()
}

pub(super) fn set_cold_attr_legacy(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    name: &str,
    v: Local<'_, v8::Value>,
) -> Option<()> {
    let st = get_or_init_ctx_state(scope, this)?;
    let k = istr(scope, name.as_bytes());
    if let Some(allowed) = enum_allowed(name) {
        let s = v.to_string(scope)?;
        let rs = s.to_rust_string_lossy(scope);
        if allowed.contains(&rs.as_str()) {
            let _ = st.set(scope, k.into(), s.into());
            super::canvas2d_raster::bump_c2d_attr_ver(scope, this);
        }
        return None;
    }
    let mut changed = false;
    match name {
        "lang" => {
            if let Some(s) = v.to_string(scope) {
                let _ = st.set(scope, k.into(), s.into());
                changed = true;
            }
        }
        "letterSpacing" | "wordSpacing" => {
            let s = v.to_string(scope)?;
            let rs = s.to_rust_string_lossy(scope);
            if is_css_length(&rs) {
                let _ = st.set(scope, k.into(), s.into());
                changed = true;
            }
        }
        "filter" => {
            let s = v.to_string(scope)?;
            let trimmed = s.to_rust_string_lossy(scope).trim().to_string();
            if is_valid_filter(&trimmed) {
                let _ = st.set(
                    scope,
                    k.into(),
                    v8::String::new(scope, &trimmed).unwrap().into(),
                );
                changed = true;
            }
        }
        "shadowColor" => {
            let s = v.to_string(scope)?;
            let trimmed = s.to_rust_string_lossy(scope).trim().to_string();
            if !trimmed.is_empty() {
                let _ = st.set(
                    scope,
                    k.into(),
                    v8::String::new(scope, &trimmed).unwrap().into(),
                );
                changed = true;
            }
        }
        "imageSmoothingEnabled" => {
            let b = boolean(scope, v);
            let _ = st.set(scope, k.into(), v8::Boolean::new(scope, b).into());
            changed = true;
        }
        "shadowOffsetX" | "shadowOffsetY" | "lineDashOffset" => {
            if let Some(n) = v.number_value(scope)
                && n.is_finite()
            {
                let _ = st.set(scope, k.into(), v8::Number::new(scope, n).into());
                changed = true;
            }
        }
        "shadowBlur" => {
            if let Some(n) = v.number_value(scope)
                && n.is_finite()
                && n >= 0.0
            {
                let _ = st.set(scope, k.into(), v8::Number::new(scope, n).into());
                changed = true;
            }
        }
        "miterLimit" => {
            if let Some(n) = v.number_value(scope)
                && n.is_finite()
                && n > 0.0
            {
                let _ = st.set(scope, k.into(), v8::Number::new(scope, n).into());
                changed = true;
            }
        }
        _ => {}
    }
    if changed {
        super::canvas2d_raster::bump_c2d_attr_ver(scope, this);
    }
    None
}

// ---------------------------------------------------------------------------
// V8 158 Type::Void Fast API setters for hot cold-state attrs + setLineDash
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_cold_f64_slow(
    recv: Local<v8::Object>,
    idx: usize,
    n: f64,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    if !check_ctx_receiver(scope, recv) {
        return;
    }
    let name = super::canvas_api::STATE_ATTRS[idx];
    let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
    if let Some(id) = super::canvas2d_raster::c2d_id_of(scope, recv) {
        let _ = set_cold_attr_native(scope, id, idx, name, nv);
    } else {
        set_cold_attr_legacy(scope, recv, name, nv);
    }
}

#[inline]
fn fast_cold_f64_entry(
    recv: Local<v8::Object>,
    idx: usize,
    n: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if let Some(id) = c2d_id_fast(recv)
            && set_cold_f64_by_id(id, idx, n)
        {
            return;
        }
        fast_cold_f64_slow(recv, idx, n, unsafe { &*options });
    });
}

unsafe extern "C" fn fast_c2d_shadow_ox_set(
    recv: Local<v8::Object>,
    n: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_cold_f64_entry(recv, 12, n, options);
}

unsafe extern "C" fn fast_c2d_shadow_oy_set(
    recv: Local<v8::Object>,
    n: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_cold_f64_entry(recv, 13, n, options);
}

unsafe extern "C" fn fast_c2d_shadow_blur_set(
    recv: Local<v8::Object>,
    n: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_cold_f64_entry(recv, 14, n, options);
}

unsafe extern "C" fn fast_c2d_miter_limit_set(
    recv: Local<v8::Object>,
    n: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_cold_f64_entry(recv, 15, n, options);
}

unsafe extern "C" fn fast_c2d_line_dash_offset_set(
    recv: Local<v8::Object>,
    n: f64,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    fast_cold_f64_entry(recv, 16, n, options);
}

unsafe extern "C" fn fast_c2d_image_smoothing_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if let Some(id) = c2d_id_fast(recv) {
            if val.is_true() {
                let _ = set_cold_bool_by_id(id, true);
                return;
            }
            if val.is_false() || val.is_null_or_undefined() {
                let _ = set_cold_bool_by_id(id, false);
                return;
            }
        }
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        if !check_ctx_receiver(scope, recv) {
            return;
        }
        if let Some(id) = super::canvas2d_raster::c2d_id_of(scope, recv) {
            let _ = set_cold_attr_native(scope, id, 11, "imageSmoothingEnabled", val);
        } else {
            set_cold_attr_legacy(scope, recv, "imageSmoothingEnabled", val);
        }
    });
}

/// Zero-`CallbackScope` Fast API for `ctx.setLineDash([])` (the dominant call
/// in Chart.js draw loops); falls back cleanly for non-empty arrays / iterables.
unsafe extern "C" fn fast_c2d_set_line_dash(
    recv: Local<v8::Object>,
    arg: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        if let Some(id) = c2d_id_fast(recv)
            && let Ok(arr) = Local::<v8::Array>::try_from(arg)
            && arr.length() == 0
            && set_line_dash_native(id, Vec::new())
        {
            return;
        }
        let opts = unsafe { &*options };
        v8::callback_scope!(unsafe scope, opts);
        let _ = cb_ctx_set_line_dash_impl(scope, recv, arg);
    });
}

static INFO_COLD_1F64: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::Float64.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

static INFO_COLD_1VAL: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

pub(super) static FAST_C2D_SHADOW_OX_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_shadow_ox_set as *const std::ffi::c_void,
    &INFO_COLD_1F64,
);
pub(super) static FAST_C2D_SHADOW_OY_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_shadow_oy_set as *const std::ffi::c_void,
    &INFO_COLD_1F64,
);
pub(super) static FAST_C2D_SHADOW_BLUR_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_shadow_blur_set as *const std::ffi::c_void,
    &INFO_COLD_1F64,
);
pub(super) static FAST_C2D_MITER_LIMIT_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_miter_limit_set as *const std::ffi::c_void,
    &INFO_COLD_1F64,
);
pub(super) static FAST_C2D_LINE_DASH_OFFSET_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_line_dash_offset_set as *const std::ffi::c_void,
    &INFO_COLD_1F64,
);
pub(super) static FAST_C2D_IMAGE_SMOOTHING_SET: SyncCFunction = SyncCFunction::new(
    fast_c2d_image_smoothing_set as *const std::ffi::c_void,
    &INFO_COLD_1VAL,
);
pub(super) static FAST_C2D_SET_LINE_DASH: SyncCFunction = SyncCFunction::new(
    fast_c2d_set_line_dash as *const std::ffi::c_void,
    &INFO_COLD_1VAL,
);

#[inline]
pub(super) fn cold_attr_set_fast_cfunc(idx: usize) -> Option<&'static SyncCFunction> {
    match idx {
        11 => Some(&FAST_C2D_IMAGE_SMOOTHING_SET),
        12 => Some(&FAST_C2D_SHADOW_OX_SET),
        13 => Some(&FAST_C2D_SHADOW_OY_SET),
        14 => Some(&FAST_C2D_SHADOW_BLUR_SET),
        15 => Some(&FAST_C2D_MITER_LIMIT_SET),
        16 => Some(&FAST_C2D_LINE_DASH_OFFSET_SET),
        _ => None,
    }
}

pub(super) fn push_cold_attr_fast_api_refs(refs: &mut Vec<RawCb>) {
    for cf in [
        &FAST_C2D_SHADOW_OX_SET,
        &FAST_C2D_SHADOW_OY_SET,
        &FAST_C2D_SHADOW_BLUR_SET,
        &FAST_C2D_MITER_LIMIT_SET,
        &FAST_C2D_LINE_DASH_OFFSET_SET,
        &FAST_C2D_IMAGE_SMOOTHING_SET,
        &FAST_C2D_SET_LINE_DASH,
    ] {
        push_fast_cfunc_refs(refs, cf);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::atomic::Ordering;

    use crate::webidl::canvas::canvas_api::install_canvas_api;
    use crate::webidl::canvas::canvas_font::install_canvas_font;
    use crate::webidl::canvas::canvas2d_circle::{FastCircle, stroke_fast_circle};
    use crate::webidl::canvas::canvas2d_clip::C2dClip;
    use crate::webidl::canvas::canvas2d_draw::{C2D_DRAW_SLOW_HITS, C2D_PATH_SLOW_HITS};
    use crate::webidl::canvas::canvas2d_elem::install_canvas2d;
    use crate::webidl::canvas::canvas2d_fast_api::{C2D_DRAW_FAST_HITS, C2D_PATH_FAST_HITS};
    use crate::webidl::canvas::canvas2d_raster::{BlendStyle, c2d_id_fast, with_c2d_native};
    use crate::webidl::core::v8_util::priv_get_fn;
    use diting_runtime::vm::Vm;

    #[test]
    fn wave20c_cold_attrs_native_save_restore_and_fast_api_overloads() {
        crate::init_runtime();
        let mut vm = Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            install_canvas_font(scope, global);
            install_canvas2d(scope, global);
            install_canvas_api(scope, global);
            let get_ctx = priv_get_fn(scope, global, b"diting#g:canvasGetContext").unwrap();
            let canvas = v8::Object::new(scope);
            let wk = v8::String::new(scope, "width").unwrap();
            let hk = v8::String::new(scope, "height").unwrap();
            let _ = canvas.set(scope, wk.into(), v8::Integer::new(scope, 128).into());
            let _ = canvas.set(scope, hk.into(), v8::Integer::new(scope, 64).into());
            let mode = v8::String::new(scope, "2d").unwrap();
            let ctx_val = get_ctx.call(scope, canvas.into(), &[mode.into()]).unwrap();
            let ctx_obj = v8::Local::<v8::Object>::try_from(ctx_val).unwrap();
            let c2d_id = c2d_id_fast(ctx_obj).expect("packed c2d_id");
            let ck = v8::String::new(scope, "__ctx").unwrap();
            let _ = global.set(scope, ck.into(), ctx_val);

            let src = v8::String::new(
                scope,
                r#"
                (() => {
                    const c = __ctx;
                    // 1. Defaults + save/restore of cold attrs & lineDash
                    if (c.miterLimit !== 10 || c.lineDashOffset !== 0 || c.shadowBlur !== 0
                        || c.imageSmoothingEnabled !== true || c.getLineDash().length !== 0) {
                        throw new Error('cold attr defaults wrong');
                    }
                    c.save();
                    c.setLineDash([4, 2, 1]);
                    if (c.getLineDash().join(',') !== '4,2,1,4,2,1') {
                        throw new Error('odd setLineDash failed: ' + c.getLineDash().join(','));
                    }
                    c.lineDashOffset = 3.5;
                    c.miterLimit = 6;
                    c.shadowBlur = 4;
                    c.shadowOffsetX = 2;
                    c.shadowOffsetY = -1;
                    c.shadowColor = 'rgba(10, 20, 30, 0.5)';
                    c.imageSmoothingEnabled = false;
                    c.direction = 'rtl';
                    c.filter = 'blur(2px)';
                    // Invalid values must be ignored per spec
                    c.miterLimit = 0;
                    c.shadowBlur = -2;
                    c.lineDashOffset = NaN;
                    c.direction = 'invalid';
                    if (c.miterLimit !== 6 || c.shadowBlur !== 4 || c.lineDashOffset !== 3.5
                        || c.direction !== 'rtl' || c.filter !== 'blur(2px)') {
                        throw new Error('cold attr validation failed');
                    }
                    c.restore();
                    if (c.miterLimit !== 10 || c.lineDashOffset !== 0 || c.shadowBlur !== 0
                        || c.shadowOffsetX !== 0 || c.shadowOffsetY !== 0
                        || c.shadowColor !== 'rgba(0, 0, 0, 0)'
                        || c.imageSmoothingEnabled !== true
                        || c.direction !== 'inherit' || c.filter !== 'none'
                        || c.getLineDash().length !== 0) {
                        throw new Error('cold attr restore failed');
                    }

                    // 2. Hot Chart.js pattern: save + setLineDash([]) + lineDashOffset=0 + arc(..., undefined) + fill('evenodd') + setTransform() + restore
                    function hot(n) {
                        for (let i = 0; i < n; i++) {
                            c.save();
                            c.setLineDash([]);
                            c.lineDashOffset = 0;
                            c.miterLimit = 10;
                            c.shadowBlur = 0;
                            c.beginPath();
                            c.arc(40, 30, 6, 0, Math.PI * 2, undefined);
                            c.fill('evenodd');
                            c.stroke();
                            c.setTransform();
                            c.restore();
                        }
                    }
                    hot(8000);
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
            let script = v8::Script::compile(scope, src, None).unwrap();
            let out = script.run(scope).unwrap().to_rust_string_lossy(scope);
            assert_eq!(out, "ok");
            // Cold attrs live natively in Rust: `attr_ver` stays 0 so save/restore stay pure-Rust!
            assert_eq!(with_c2d_native(c2d_id, |ns| ns.attr_ver), Some(0));

            C2D_PATH_FAST_HITS.store(0, Ordering::Relaxed);
            C2D_PATH_SLOW_HITS.store(0, Ordering::Relaxed);
            C2D_DRAW_FAST_HITS.store(0, Ordering::Relaxed);
            C2D_DRAW_SLOW_HITS.store(0, Ordering::Relaxed);
            let hot_src = v8::String::new(
                scope,
                r#"
                (() => {
                    const c = __ctx;
                    function bench(n) {
                        for (let i = 0; i < n; i++) {
                            c.save();
                            c.setLineDash([]);
                            c.lineDashOffset = 0;
                            c.beginPath();
                            c.arc(40, 30, 5, 0, Math.PI * 2, undefined);
                            c.fill('evenodd');
                            c.stroke();
                            c.setTransform();
                            c.restore();
                        }
                    }
                    bench(12000);
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
            let hot_script = v8::Script::compile(scope, hot_src, None).unwrap();
            assert_eq!(
                hot_script.run(scope).unwrap().to_rust_string_lossy(scope),
                "ok"
            );
            assert!(
                C2D_PATH_FAST_HITS.load(Ordering::Relaxed) > 10_000,
                "arc(..., undefined) must hit V8 Fast API"
            );
            assert!(
                C2D_DRAW_FAST_HITS.load(Ordering::Relaxed) > 20_000,
                "fill('evenodd') / setTransform() / save() / restore() must hit V8 Fast API"
            );
            // Negative radius still throws IndexSizeError via slow fallback
            let err_src = v8::String::new(
                scope,
                r#"
                (() => {
                    try { __ctx.arc(10, 10, -1, 0, Math.PI * 2, undefined); return 'no-throw'; }
                    catch (e) { return e.name; }
                })()
                "#,
            )
            .unwrap();
            let err_script = v8::Script::compile(scope, err_src, None).unwrap();
            assert_eq!(
                err_script.run(scope).unwrap().to_rust_string_lossy(scope),
                "IndexSizeError"
            );
        });
    }

    #[test]
    fn wave20c_stroke_circle_rows_exact_pixel_parity() {
        let (w, h) = (96i32, 96i32);
        let m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        for &(cx, cy, r, lw, rgba, ga, clipped) in &[
            (48.3, 47.7, 6.0, 1.0, [20, 120, 220, 255], 1.0, false),
            (48.3, 47.7, 6.0, 2.0, [20, 120, 220, 180], 1.0, false),
            (48.3, 47.7, 6.0, 3.0, [20, 120, 220, 180], 0.6, false),
            (4.2, 4.7, 7.5, 2.0, [200, 40, 80, 255], 1.0, true),
            (4.2, 4.7, 7.5, 2.0, [200, 40, 80, 160], 1.0, true),
            (50.0, 50.0, 18.0, 4.0, [30, 200, 90, 255], 1.0, false),
        ] {
            let clip = if clipped {
                C2dClip::Rect {
                    x0: 2,
                    y0: 3,
                    x1: 60,
                    y1: 70,
                }
            } else {
                C2dClip::None
            };
            let fc = FastCircle {
                cx,
                cy,
                r,
                start: 0.0,
                end: std::f64::consts::TAU,
                ccw: false,
                closed: true,
            };
            let style = BlendStyle::new(rgba, ga);
            let buf_fast: Vec<Cell<u8>> = (0..(w * h * 4) as usize)
                .map(|i| Cell::new((i * 17) as u8))
                .collect();
            let buf_ref: Vec<Cell<u8>> = buf_fast.iter().map(|c| Cell::new(c.get())).collect();
            let touched = stroke_fast_circle(&buf_fast, &clip, w, h, fc, m, lw, style.as_ref());
            // Scalar reference matching analytic ring `[r_inner, r_outer]`
            let (bx0, by0, bx1, by1) = clip.rect_bounds(w, h).unwrap();
            let hw = lw.max(1.0) * 0.5;
            let r_outer = r + hw;
            let r_inner = (r - hw).max(0.0);
            let (ro2, ri2) = (r_outer * r_outer, r_inner * r_inner);
            let mut ref_touched = false;
            for py in by0..by1 {
                let dy = (py as f64 + 0.5) - cy;
                let dy2 = dy * dy;
                if dy2 >= ro2 {
                    continue;
                }
                let dx_out = (ro2 - dy2).sqrt();
                let lo = ((cx - 0.5 - dx_out).ceil().clamp(bx0 as f64, bx1 as f64)) as i32;
                let ro = ((cx - 0.5 + dx_out).ceil().clamp(bx0 as f64, bx1 as f64)) as i32;
                if dy2 < ri2 {
                    let dx_in = (ri2 - dy2).sqrt();
                    let li = ((cx - 0.5 - dx_in).ceil().clamp(bx0 as f64, bx1 as f64)) as i32;
                    let ri = ((cx - 0.5 + dx_in).ceil().clamp(bx0 as f64, bx1 as f64)) as i32;
                    if lo < li {
                        style.fill_span_unclipped(&buf_ref, w, h, py, lo, li);
                        ref_touched = true;
                    }
                    if ri < ro {
                        style.fill_span_unclipped(&buf_ref, w, h, py, ri, ro);
                        ref_touched = true;
                    }
                } else if lo < ro {
                    style.fill_span_unclipped(&buf_ref, w, h, py, lo, ro);
                    ref_touched = true;
                }
            }
            assert_eq!(touched, ref_touched);
            for (i, (a, b)) in buf_fast.iter().zip(buf_ref.iter()).enumerate() {
                assert_eq!(
                    a.get(),
                    b.get(),
                    "pixel byte mismatch at {i} for r={r} lw={lw} rgba={rgba:?} ga={ga} clipped={clipped}"
                );
            }
        }
    }
}
