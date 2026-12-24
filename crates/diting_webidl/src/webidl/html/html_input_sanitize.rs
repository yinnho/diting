//! HTML form owner (`form="id"`) resolution and `HTMLInputElement.value`
//! sanitization (`text`/`search`/`tel`/`password`, `url`, `email`, `number`,
//! `range`, `color`, and temporal states).
//!
//! Split out of `html_controls_d1n.rs` and shared with `htmlelem_form_iframe_d2.rs`.

use crate::webidl::core::v8_util::{
    as_obj, idx_obj, priv_delete, priv_get, priv_set, prop_bool, prop_i32, prop_obj, prop_str,
    prop_u32,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};
use v8::Local;

const PRIV_USER_EDITED: &[u8] = b"diting#user_edited";
const PRIV_BAD_INPUT: &[u8] = b"diting#bad_input";
const PRIV_FILE_LIST_CACHE: &[u8] = b"diting#file_list_cache";
pub(crate) const PRIV_RAW_EDIT_VAL: &[u8] = b"diting#rawEditVal";
const PRIV_FOCUS_BASELINE_VAL: &[u8] = b"diting#focusBaselineVal";
const PRIV_USER_DIRTY_FOCUS: &[u8] = b"diting#userDirtyFocus";

pub(crate) fn raw_edit_val(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<String> {
    priv_get(scope, el, PRIV_RAW_EDIT_VAL)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

fn is_change_on_blur_control(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let ln = get_prop(scope, el, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ln == "textarea" {
        return true;
    }
    if ln != "input" {
        return false;
    }
    let ty = get_prop(scope, el, "type")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_else(|| "text".to_string());
    !matches!(
        ty.as_str(),
        "button" | "submit" | "reset" | "image" | "checkbox" | "radio" | "file" | "hidden"
    )
}

pub(crate) fn record_focus_baseline(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    if !is_change_on_blur_control(scope, el) {
        return;
    }
    let cur = raw_edit_val(scope, el).unwrap_or_else(|| {
        get_prop(scope, el, "value")
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    });
    let sv = v8_str(scope, &cur);
    let fl = v8::Boolean::new(scope, false);
    priv_set(scope, el, PRIV_FOCUS_BASELINE_VAL, sv.into());
    priv_set(scope, el, PRIV_USER_DIRTY_FOCUS, fl.into());
}

pub(crate) fn maybe_fire_change_on_blur(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if !is_change_on_blur_control(scope, el) {
        return;
    }
    let dirty = priv_get(scope, el, PRIV_USER_DIRTY_FOCUS).is_some_and(|v| v.boolean_value(scope));
    if !dirty {
        return;
    }
    let fl = v8::Boolean::new(scope, false);
    priv_set(scope, el, PRIV_USER_DIRTY_FOCUS, fl.into());
    let cur = get_prop(scope, el, "value")
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let baseline = priv_get(scope, el, PRIV_FOCUS_BASELINE_VAL)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let sv = v8_str(scope, &cur);
    priv_set(scope, el, PRIV_FOCUS_BASELINE_VAL, sv.into());
    if cur == baseline {
        return;
    }
    if let Some(ev_ctor) = crate::webidl::core::v8_util::prop_fn(scope, global, "Event") {
        let init = v8::Object::new(scope);
        let tr = v8::Boolean::new(scope, true);
        let fl2 = v8::Boolean::new(scope, false);
        crate::webidl::fetch::blob_form::set_prop(scope, init, "bubbles", tr.into());
        crate::webidl::fetch::blob_form::set_prop(scope, init, "cancelable", fl2.into());
        crate::webidl::fetch::blob_form::set_prop(scope, init, "composed", fl2.into());
        let ck = v8_str(scope, "change");
        if let Some(ev) = ev_ctor.new_instance(scope, &[ck.into(), init.into()]) {
            let ev_v: Local<v8::Value> = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:markTrusted",
                &[ev.into()],
            )
            .unwrap_or_else(|| ev.into());
            let _ = call_method(scope, el, "dispatchEvent", &[ev_v]);
        }
    }
}

/// Normalize a user-typed `<input type=number>` string into `(live_value, bad_input)`:
/// - Leading `'+'` is accepted by browsers (`"+1e+1"` -> `"1e+1"`, `badInput = false`)
/// - Trailing `'.'` after digits (`"1."`, `"-1."`) is parsable (`"1"`, `badInput = false`)
/// - Unparsable incomplete exponents (`"1.e"`, `"123e"`) clear `value` and set `badInput = true`.
fn classify_user_number_edit(raw: &str) -> (String, bool) {
    if raw.is_empty() {
        return (String::new(), false);
    }
    let no_plus = raw.strip_prefix('+').unwrap_or(raw);
    if parse_html_float(no_plus).is_some() {
        return (no_plus.to_string(), false);
    }
    if let Some(before_dot) = no_plus.strip_suffix('.') {
        if !before_dot.contains('.')
            && !before_dot.contains(['e', 'E'])
            && parse_html_float(before_dot).is_some()
        {
            return (before_dot.to_string(), false);
        }
    }
    (String::new(), true)
}

pub(crate) fn mark_user_edit(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    raw_text: &str,
) {
    let tr = v8::Boolean::new(scope, true);
    priv_set(scope, el, PRIV_USER_EDITED, tr.into());
    priv_set(scope, el, PRIV_USER_DIRTY_FOCUS, tr.into());
    let is_input =
        get_prop(scope, el, "localName").is_some_and(|v| v.to_rust_string_lossy(scope) == "input");
    let ty = if is_input {
        get_prop(scope, el, "type")
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default()
    } else {
        String::new()
    };
    if ty == "number" {
        let rv = v8_str(scope, raw_text);
        priv_set(scope, el, PRIV_RAW_EDIT_VAL, rv.into());
        let (live_val, bad) = classify_user_number_edit(raw_text);
        if let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, el) {
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                d.set_live_value(nid_i, &live_val)
            });
        }
        let bv = v8::Boolean::new(scope, bad);
        priv_set(scope, el, PRIV_BAD_INPUT, bv.into());
        return;
    }
    if ty == "email" {
        let rv = v8_str(scope, raw_text);
        priv_set(scope, el, PRIV_RAW_EDIT_VAL, rv.into());
        let clean = sanitize_input_value_mode(scope, global, el, "email", raw_text);
        if let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, el) {
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                d.set_live_value(nid_i, &clean)
            });
        }
    }
    let bv = v8::Boolean::new(scope, false);
    priv_set(scope, el, PRIV_BAD_INPUT, bv.into());
}

pub(crate) fn clear_user_edit(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    priv_delete(scope, el, PRIV_USER_EDITED);
    priv_delete(scope, el, PRIV_BAD_INPUT);
    priv_delete(scope, el, PRIV_RAW_EDIT_VAL);
}

pub(crate) fn set_checked_clean_after_reset(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    clean: bool,
) {
    let key_s = v8_str(scope, "diting#checked-clean-after-reset");
    let pk = v8::Private::for_api(scope, Some(key_s));
    let bv = v8::Boolean::new(scope, clean);
    let _ = el.set_private(scope, pk, bv.into());
}

pub(crate) fn is_checked_clean_after_reset(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let key_s = v8_str(scope, "diting#checked-clean-after-reset");
    let pk = v8::Private::for_api(scope, Some(key_s));
    el.get_private(scope, pk)
        .is_some_and(|v| v.boolean_value(scope))
}

pub(crate) fn is_user_edited(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    priv_get(scope, el, PRIV_USER_EDITED).is_some_and(|v| v.boolean_value(scope))
}

pub(crate) fn is_bad_input(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    priv_get(scope, el, PRIV_BAD_INPUT).is_some_and(|v| v.boolean_value(scope))
}

pub(crate) fn sanitize_input_on_type_change(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    old_type: &str,
    new_type: &str,
) {
    if old_type == new_type {
        return;
    }
    clear_user_edit(scope, global, el);
    let is_val_mode = |t: &str| {
        !matches!(
            t,
            "hidden" | "submit" | "image" | "reset" | "button" | "checkbox" | "radio" | "file"
        )
    };
    let is_default_mode = |t: &str| {
        matches!(
            t,
            "hidden" | "submit" | "image" | "reset" | "button" | "checkbox" | "radio"
        )
    };
    let is_selectable = |t: &str| matches!(t, "text" | "search" | "url" | "tel" | "password");
    let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, el) else {
        return;
    };
    let vk = v8_str(scope, "value");
    let live_opt =
        crate::dom_direct::with_dom_tree_ref(scope, |d| d.get_live_value(nid_i)).flatten();
    let attr_opt = call_method(scope, el, "getAttribute", &[vk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    let mut final_val_for_sel: Option<String> = None;

    if is_val_mode(old_type) && is_default_mode(new_type) {
        // HTML §4.10.5 step 2: value mode -> default / default-on mode.
        let cur_val = live_opt.or(attr_opt).unwrap_or_default();
        if !cur_val.is_empty() {
            let sv = v8_str(scope, &cur_val);
            let _ = call_method(scope, el, "setAttribute", &[vk.into(), sv.into()]);
        }
        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.clear_live_value(nid_i));
    } else if !is_val_mode(old_type) && is_val_mode(new_type) {
        // HTML §4.10.5 step 3-4: default/default-on/file -> value mode.
        // Dirty value flag becomes false; for `file` -> value, clear value.
        if old_type == "file" {
            let clean = sanitize_input_value_mode(scope, global, el, new_type, "");
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                d.set_live_value(nid_i, &clean)
            });
            final_val_for_sel = Some(clean);
        } else {
            let base = attr_opt.unwrap_or_default();
            let clean = sanitize_input_value_mode(scope, global, el, new_type, &base);
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.clear_live_value(nid_i));
            final_val_for_sel = Some(clean);
        }
    } else if is_val_mode(old_type) && is_val_mode(new_type) {
        // HTML §4.10.5: value -> value preserves the dirty value flag! Only
        // rewrite `live_value` when already dirty; when non-dirty, keep
        // `live_value = None` so subsequent `setAttribute("value", ...)` or
        // type switches see dirty == false while the `value` getter sanitizes on read.
        if let Some(live) = live_opt {
            let clean = sanitize_input_value_mode(scope, global, el, new_type, &live);
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                d.set_live_value(nid_i, &clean)
            });
            final_val_for_sel = Some(clean);
        } else {
            let base = attr_opt.unwrap_or_default();
            let clean = sanitize_input_value_mode(scope, global, el, new_type, &base);
            final_val_for_sel = Some(clean);
        }
    } else if new_type == "file" {
        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.clear_live_value(nid_i));
    }

    // HTML §4.10.5 step 9: selection state transitions.
    let prev_sel = is_selectable(old_type);
    let now_sel = is_selectable(new_type);
    if !prev_sel && now_sel {
        crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, el, 0);
        crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, el, 0);
        crate::webidl::dom::dom_wrap_sel::sel_dir_set(scope, el, "none");
        let _ = call_global(scope, global, "_ns_mirrorSelection", &[el.into()]);
    } else if prev_sel && now_sel {
        if let Some(clean) = final_val_for_sel {
            let len = clean.encode_utf16().count() as u32;
            let s = crate::webidl::dom::dom_wrap_sel::sel_start_get(scope, el)
                .unwrap_or(0)
                .min(len);
            let e = crate::webidl::dom::dom_wrap_sel::sel_end_get(scope, el)
                .unwrap_or(0)
                .min(len);
            crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, el, s);
            crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, el, e);
            let _ = call_global(scope, global, "_ns_mirrorSelection", &[el.into()]);
        }
    }
}

/// HTML §4.10.10: mutating children of a non-dirty `<textarea>` clamps (or resets
/// to 0 on child removal / replacement like `textContent = ...`) its stored selection.
pub(crate) fn clamp_nondirty_textarea_selection(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    reset_zero: bool,
) {
    let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, el) else {
        return;
    };
    let is_nondirty_ta = crate::dom_direct::with_dom_tree_ref(scope, |d| {
        d.raw_tag_name(nid_i).eq_ignore_ascii_case("textarea") && d.get_live_value(nid_i).is_none()
    })
    .unwrap_or(false);
    if !is_nondirty_ta {
        return;
    }
    let max_len = if reset_zero {
        0u32
    } else {
        get_prop(scope, el, "value")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).encode_utf16().count() as u32)
            .unwrap_or(0)
    };
    let s = crate::webidl::dom::dom_wrap_sel::sel_start_get(scope, el)
        .unwrap_or(0)
        .min(max_len);
    let e = crate::webidl::dom::dom_wrap_sel::sel_end_get(scope, el)
        .unwrap_or(0)
        .min(max_len);
    crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, el, s);
    crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, el, e);
}

pub(crate) fn cache_file_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    set_val: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(v) = set_val {
        priv_set(scope, el, PRIV_FILE_LIST_CACHE, v);
        return Some(v);
    }
    priv_get(scope, el, PRIV_FILE_LIST_CACHE).filter(|v| v.is_object())
}

pub(crate) fn clear_cached_file_list(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    priv_delete(scope, el, PRIV_FILE_LIST_CACHE);
}

pub(crate) fn get_or_build_file_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(cached) = cache_file_list(scope, global, el, None) {
        return Some(cached);
    }
    let list = prop_obj(scope, global, "_fileInputs")
        .and_then(|fi| fi.get(scope, nid))
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    let fl = call_global(scope, global, "_makeFileList", &[list])?;
    cache_file_list(scope, global, el, Some(fl));
    Some(fl)
}

pub(crate) fn set_input_files_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
    v: Local<'s, v8::Value>,
    is_file_list: bool,
    is_file: bool,
) {
    let Some(fi) = prop_obj(scope, global, "_fileInputs") else {
        return;
    };
    if v.is_null() || v.is_undefined() {
        // HTML §4.10.5.3: setting `input.files = null` (or undefined) is a no-op
        // and MUST NOT clear the existing FileList.
        return;
    }
    if is_file {
        let arr = v8::Array::new(scope, 1);
        arr.set_index(scope, 0, v);
        let _ = fi.set(scope, nid, arr.into());
        clear_cached_file_list(scope, global, el);
        return;
    }
    let Some(vo) = as_obj(v) else {
        return;
    };
    let Some(lv) = get_prop(scope, vo, "length").filter(|x| x.is_number()) else {
        return;
    };
    const MAX_DENSE_FILES: u32 = 65_536;
    let len = lv.uint32_value(scope).unwrap_or(0);
    let out = v8::Array::new(scope, 0);
    let mut k = 0u32;
    let file_is_fn = get_prop(scope, global, "File")
        .map(|x| x.is_function())
        .unwrap_or(false);
    if len <= MAX_DENSE_FILES {
        for i in 0..len {
            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                break;
            }
            if let Some(item) = vo.get_index(scope, i) {
                if file_is_fn
                    && crate::webidl::core::value_families::is_instance_of_global(
                        scope, global, item, "File",
                    )
                {
                    out.set_index(scope, k, item);
                    k += 1;
                }
            }
        }
    } else if let Some(names) = vo.get_own_property_names(scope, Default::default()) {
        let mut idxs = Vec::new();
        for i in 0..names.length().min(MAX_DENSE_FILES) {
            if let Some(idx) = names
                .get_index(scope, i)
                .and_then(|v| {
                    crate::webidl::core::v8_util::parse_array_index(&v.to_rust_string_lossy(scope))
                })
                .filter(|&idx| idx < len)
            {
                idxs.push(idx);
            }
        }
        idxs.sort_unstable();
        for idx in idxs {
            if scope.is_execution_terminating() {
                break;
            }
            if let Some(item) = vo.get_index(scope, idx) {
                if file_is_fn
                    && crate::webidl::core::value_families::is_instance_of_global(
                        scope, global, item, "File",
                    )
                {
                    out.set_index(scope, k, item);
                    k += 1;
                }
            }
        }
    }
    let _ = fi.set(scope, nid, out.into());
    if is_file_list {
        let _ = cache_file_list(scope, global, el, Some(v));
    } else {
        clear_cached_file_list(scope, global, el);
    }
}

pub(crate) fn step_input_calc(
    value_before: Option<f64>,
    step_base: f64,
    allowed: f64,
    eff_min: f64,
    eff_max: f64,
    n: i64,
    is_down: bool,
) -> Option<f64> {
    if !allowed.is_finite() || allowed <= 0.0 {
        return None;
    }
    if eff_min.is_finite() && eff_max.is_finite() && eff_min > eff_max {
        return None;
    }
    let signed_n = if is_down { n.saturating_neg() } else { n };
    let dir_down = signed_n < 0;
    let abs_n = signed_n.unsigned_abs();
    let had_value = value_before.is_some();
    let mut val = value_before.unwrap_or(0.0);
    let q = (val - step_base) / allowed;
    let aligned = (q - q.round()).abs() <= 1e-9;
    if abs_n == 0 {
        if !aligned {
            val = step_base + q.round() * allowed;
        }
    } else if aligned {
        let delta = if dir_down {
            -(abs_n as f64) * allowed
        } else {
            (abs_n as f64) * allowed
        };
        val += delta;
    } else if !dir_down {
        let cand = step_base + ((val - step_base) / allowed).ceil() * allowed;
        let cand = if cand <= val + 1e-12 * allowed.abs().max(1.0) {
            cand + allowed
        } else {
            cand
        };
        let extra = (abs_n.saturating_sub(1)) as f64;
        val = cand + extra * allowed;
    } else {
        let cand = step_base + ((val - step_base) / allowed).floor() * allowed;
        let cand = if cand >= val - 1e-12 * allowed.abs().max(1.0) {
            cand - allowed
        } else {
            cand
        };
        let extra = (abs_n.saturating_sub(1)) as f64;
        val = cand - extra * allowed;
    }
    if eff_min.is_finite() && val < eff_min - 1e-12 * allowed.abs().max(1.0) {
        let k = ((eff_min - step_base) / allowed).ceil();
        val = step_base + k * allowed;
    }
    if eff_max.is_finite() && val > eff_max + 1e-12 * allowed.abs().max(1.0) {
        let k = ((eff_max - step_base) / allowed).floor();
        val = step_base + k * allowed;
    }
    // Verify a valid stepped value actually exists within [eff_min, eff_max].
    if eff_min.is_finite() && val < eff_min - 1e-9 * allowed.abs().max(1.0) {
        return None;
    }
    if eff_max.is_finite() && val > eff_max + 1e-9 * allowed.abs().max(1.0) {
        return None;
    }
    if had_value && abs_n > 0 {
        let orig = value_before.unwrap();
        if (!dir_down && val < orig) || (dir_down && val > orig) {
            return None;
        }
    }
    if val == 0.0 {
        val = 0.0;
    }
    Some(val)
}

pub(crate) fn apply_user_edit_length_and_bad_input(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    tag: &str,
    itype: &str,
    val: &str,
    is_mutable: bool,
) -> (bool, bool, bool) {
    let bad_input = tag == "input" && is_bad_input(scope, global, el);
    let check_len = is_mutable
        && !val.is_empty()
        && is_user_edited(scope, global, el)
        && (tag == "textarea"
            || matches!(
                itype,
                "text" | "search" | "url" | "tel" | "email" | "password"
            ));
    if !check_len {
        return (false, false, bad_input);
    }
    let u16_len = val.encode_utf16().count() as i32;
    let min_l = prop_i32(scope, el, "minLength").unwrap_or(-1);
    let max_l = prop_i32(scope, el, "maxLength").unwrap_or(-1);
    (
        min_l >= 0 && u16_len < min_l,
        max_l >= 0 && u16_len > max_l,
        bad_input,
    )
}

pub(crate) fn length_bad_input_message(
    bad_input: bool,
    too_short: bool,
    too_long: bool,
    zh: bool,
) -> Option<String> {
    if bad_input {
        Some(
            if zh {
                "请输入有效值。"
            } else {
                "Please enter a valid value."
            }
            .into(),
        )
    } else if too_short {
        Some(
            if zh {
                "请延长此文本。"
            } else {
                "Please lengthen this text."
            }
            .into(),
        )
    } else if too_long {
        Some(
            if zh {
                "请缩短此文本。"
            } else {
                "Please shorten this text."
            }
            .into(),
        )
    } else {
        None
    }
}

pub(crate) fn resolve_control_form_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctrl: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    // HTML §4.10.10: `HTMLOptionElement.form` delegates to its owning `<select>`
    // (parent `<select>`, or parent `<optgroup>` whose parent is `<select>`),
    // ignoring any `form` content attribute on `<option>` itself.
    let ln = prop_str(scope, ctrl, "localName").unwrap_or_default();
    if ln == "option" {
        // HTML §4.10.10 (customizable select): walk ancestors up to owning `<select>`,
        // stopping at nested `<option>`, `<hr>`, or a second `<optgroup>`.
        let mut seen_optgroup = false;
        let mut cur = prop_obj(scope, ctrl, "parentNode");
        for _ in 0..256 {
            let Some(p) = cur else {
                break;
            };
            let pln = get_prop(scope, p, "localName")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if pln == "select" {
                return resolve_control_form_owner(scope, global, p);
            }
            if pln == "option" || pln == "hr" {
                break;
            }
            if pln == "optgroup" {
                if seen_optgroup {
                    break;
                }
                seen_optgroup = true;
            }
            cur = prop_obj(scope, p, "parentNode");
        }
        return v8::null(scope).into();
    }
    let fk = v8_str(scope, "form");
    // HTML §4.10.18.3 ("Reset the form owner"):
    // Only honor the `form` content attribute when `ctrl` is connected!
    // When disconnected, ignore the `form` attribute and associate with the
    // nearest ancestor `<form>` element.
    let is_connected = if let Some(nid) =
        crate::dom_wrapper::dom_node_nid_opt(scope, ctrl).and_then(|v| v.int32_value(scope))
    {
        crate::dom_direct::with_dom_tree_ref(scope, |h| h.is_connected(nid)).unwrap_or(false)
    } else {
        prop_bool(scope, ctrl, "isConnected")
    };
    let has_form_attr = is_connected
        && get_prop(scope, ctrl, "hasAttribute").is_some_and(|v| v.is_function())
        && call_method(scope, ctrl, "hasAttribute", &[fk.into()])
            .is_some_and(|v| v.boolean_value(scope));
    if has_form_attr {
        let form_id = call_method(scope, ctrl, "getAttribute", &[fk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if form_id.is_empty() {
            return v8::null(scope).into();
        }
        let Some(root) = call_method(scope, ctrl, "getRootNode", &[]).and_then(as_obj) else {
            return v8::null(scope).into();
        };
        let is_html_form = |sc: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>| -> bool {
            // Query via `LayoutStyleHost` using `_nid` so we NEVER invoke `HTMLFormElement` Proxy
            // named-property traps (which call `form.elements` -> `resolve_control_form_owner`!).
            if let Some(enid) =
                crate::dom_wrapper::dom_node_nid_opt(sc, el).and_then(|v| v.int32_value(sc))
            {
                return crate::dom_direct::with_dom_tree_ref(sc, |h| {
                    h.namespace_uri(enid).as_deref() == Some("http://www.w3.org/1999/xhtml")
                        && h.raw_tag_name(enid).eq_ignore_ascii_case("form")
                })
                .unwrap_or(false);
            }
            false
        };
        if get_prop(scope, root, "getElementById").is_some_and(|v| v.is_function()) {
            let id_v = v8_str(scope, &form_id);
            if let Some(found) =
                call_method(scope, root, "getElementById", &[id_v.into()]).and_then(as_obj)
            {
                if is_html_form(scope, found) {
                    return found.into();
                }
            }
            return v8::null(scope).into();
        }
        let ik = v8_str(scope, "id");
        if get_prop(scope, root, "getAttribute").is_some_and(|v| v.is_function())
            && call_method(scope, root, "getAttribute", &[ik.into()])
                .filter(|v| !v.is_null_or_undefined())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == form_id)
        {
            return if is_html_form(scope, root) {
                root.into()
            } else {
                v8::null(scope).into()
            };
        }
        if get_prop(scope, root, "querySelectorAll").is_some_and(|v| v.is_function()) {
            let q = v8_str(scope, "[id]");
            if let Some(list) =
                call_method(scope, root, "querySelectorAll", &[q.into()]).and_then(as_obj)
            {
                let len = prop_u32(scope, list, "length").unwrap_or(0);
                for i in 0..len {
                    if let Some(cand) = idx_obj(scope, list, i) {
                        let cid = call_method(scope, cand, "getAttribute", &[ik.into()])
                            .filter(|v| !v.is_null_or_undefined())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        if cid == form_id {
                            return if is_html_form(scope, cand) {
                                cand.into()
                            } else {
                                v8::null(scope).into()
                            };
                        }
                    }
                }
            }
        }
        return v8::null(scope).into();
    }
    let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, ctrl) else {
        return v8::null(scope).into();
    };
    let a = crate::dom_direct::with_dom_tree_ref(scope, |d| {
        let pfo = d.parser_form_owner(nid_i);
        if pfo >= 0 {
            pfo
        } else {
            d.ancestor_local_name(nid_i, "form")
        }
    })
    .unwrap_or(-1);
    if a >= 0 {
        let av = v8::Integer::new(scope, a);
        if let Some(w) = Some::<Local<v8::Value>>(crate::webidl::dom::dom_wrap_sel::wrap_val_fast(
            scope,
            global,
            av.into(),
        )) {
            return w;
        }
    }
    v8::null(scope).into()
}

pub(crate) fn parse_html_float(s: &str) -> Option<f64> {
    if s.is_empty() || !s.is_ascii() {
        return None;
    }
    let b = s.as_bytes();
    let mut i = 0usize;
    if b[0] == b'-' {
        i += 1;
        if i >= b.len() {
            return None;
        }
    }
    let int_start = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let has_int = i > int_start;
    let mut has_frac = false;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        has_frac = i > frac_start;
        if !has_frac {
            return None;
        }
    }
    if !has_int && !has_frac {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != b.len() {
        return None;
    }
    s.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn strip_newlines(s: &str) -> String {
    s.chars().filter(|&c| c != '\r' && c != '\n').collect()
}

fn trim_html_ascii_ws(s: &str) -> &str {
    s.trim_matches(|c: char| matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' '))
}

/// HTML §4.10.5.1.5 email IDNA ToASCII conversion for a single address token.
fn sanitize_email_single(part: &str) -> String {
    let no_nl = strip_newlines(part);
    let trimmed = trim_html_ascii_ws(&no_nl);
    if let Some((local, domain)) = trimmed.split_once('@') {
        if !domain.is_empty()
            && !domain.contains('@')
            && !domain.is_ascii()
            && !domain.bytes().any(|b| {
                b <= 0x20 || matches!(b, b'%' | b'/' | b'?' | b'#' | b'\\' | b':' | b'[' | b']')
            })
        {
            if let Ok(url::Host::Domain(ascii_dom)) = url::Host::parse(domain) {
                return format!("{local}@{ascii_dom}");
            }
        }
    }
    trimmed.to_string()
}

/// HTML §2.3.5.5 normalized local date and time string: strip trailing fractional
/// zeros, and omit `:00` when seconds and fractional seconds are both zero.
pub(crate) fn normalize_datetime_local_frac(s: &str) -> String {
    let Some((date_part, time_part)) = s.split_once('T') else {
        return s.to_string();
    };
    if time_part.len() <= 5 || !time_part.is_char_boundary(5) {
        return s.to_string();
    }
    let hhmm = &time_part[..5];
    let rest = &time_part[5..];
    let Some(after_colon) = rest.strip_prefix(':') else {
        return s.to_string();
    };
    let (ss, frac_opt) = match after_colon.split_once('.') {
        Some((sec, frac)) => (sec, Some(frac)),
        None => (after_colon, None),
    };
    let frac_clean = frac_opt.map(|f| f.trim_end_matches('0')).unwrap_or("");
    if !frac_clean.is_empty() {
        format!("{date_part}T{hhmm}:{ss}.{frac_clean}")
    } else if ss != "00" {
        format!("{date_part}T{hhmm}:{ss}")
    } else {
        format!("{date_part}T{hhmm}")
    }
}

pub(crate) fn sanitize_input_value_mode(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    eff_type: &str,
    raw: &str,
) -> String {
    match eff_type {
        "text" | "search" | "tel" | "password" => strip_newlines(raw),
        "url" => {
            let no_nl = strip_newlines(raw);
            trim_html_ascii_ws(&no_nl).to_string()
        }
        "email" => {
            let mk = v8_str(scope, "multiple");
            let is_mult = call_method(scope, el, "hasAttribute", &[mk.into()])
                .is_some_and(|v| v.boolean_value(scope));
            if is_mult {
                raw.split(',')
                    .map(sanitize_email_single)
                    .collect::<Vec<_>>()
                    .join(",")
            } else {
                sanitize_email_single(raw)
            }
        }
        "number" => {
            if parse_html_float(raw).is_some() {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "range" => {
            let mink = v8_str(scope, "min");
            let maxk = v8_str(scope, "max");
            let stepk = v8_str(scope, "step");
            let min_raw = call_method(scope, el, "getAttribute", &[mink.into()])
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope));
            let max_raw = call_method(scope, el, "getAttribute", &[maxk.into()])
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope));
            let step_raw = call_method(scope, el, "getAttribute", &[stepk.into()])
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope));
            let min_n = min_raw.as_deref().and_then(parse_html_float).unwrap_or(0.0);
            let mut max_n = max_raw
                .as_deref()
                .and_then(parse_html_float)
                .unwrap_or(100.0);
            if max_n < min_n {
                max_n = min_n;
            }
            let mut n = parse_html_float(raw)
                .unwrap_or_else(|| min_n + (max_n - min_n) / 2.0)
                .clamp(min_n, max_n);
            let is_any = step_raw
                .as_deref()
                .is_some_and(|s| trim_html_ascii_ws(s).eq_ignore_ascii_case("any"));
            if !is_any {
                let step = step_raw
                    .as_deref()
                    .map(trim_html_ascii_ws)
                    .and_then(parse_html_float)
                    .filter(|&s| s > 0.0)
                    .unwrap_or(1.0);
                let base = min_raw.as_deref().and_then(parse_html_float).unwrap_or(0.0);
                let k = ((n - base) / step).floor();
                let lo = base + k * step;
                let hi = lo + step;
                let lo_in = lo >= min_n - 1e-12 && lo <= max_n + 1e-12;
                let hi_in = hi >= min_n - 1e-12 && hi <= max_n + 1e-12;
                n = match (lo_in, hi_in) {
                    (true, true) => {
                        if (hi - n) <= (n - lo) + 1e-12 {
                            hi.clamp(min_n, max_n)
                        } else {
                            lo.clamp(min_n, max_n)
                        }
                    }
                    (true, false) => lo.clamp(min_n, max_n),
                    (false, true) => hi.clamp(min_n, max_n),
                    (false, false) => n,
                };
            }
            if n == 0.0 {
                n = 0.0;
            }
            v8::Number::new(scope, n)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "50".to_string())
        }
        "color" => {
            if raw.is_ascii()
                && raw.len() == 7
                && raw.as_bytes()[0] == b'#'
                && raw.as_bytes()[1..].iter().all(|b| b.is_ascii_hexdigit())
            {
                raw.to_ascii_lowercase()
            } else {
                "#000000".to_string()
            }
        }
        "time" => {
            let b = raw.as_bytes();
            let valid_hhmm = b.len() >= 5
                && b[0].is_ascii_digit()
                && b[1].is_ascii_digit()
                && b[2] == b':'
                && b[3].is_ascii_digit()
                && b[4].is_ascii_digit()
                && raw[0..2].parse::<u32>().is_ok_and(|h| h <= 23)
                && raw[3..5].parse::<u32>().is_ok_and(|m| m <= 59);
            let ok = if !valid_hhmm {
                false
            } else if b.len() == 5 {
                true
            } else if b.len() >= 8
                && b[5] == b':'
                && b[6].is_ascii_digit()
                && b[7].is_ascii_digit()
                && raw[6..8].parse::<u32>().is_ok_and(|s| s <= 59)
            {
                if b.len() == 8 {
                    true
                } else {
                    b[8] == b'.'
                        && matches!(b.len(), 10..=12)
                        && b[9..].iter().all(|c| c.is_ascii_digit())
                }
            } else {
                false
            };
            if ok {
                raw.to_string()
            } else {
                String::new()
            }
        }
        "date" | "month" | "week" | "datetime-local" => {
            let ts = v8_str(scope, eff_type);
            let rs = v8_str(scope, raw);
            let s = call_global(
                scope,
                global,
                "_ns_sanitizeDateValue",
                &[ts.into(), rs.into()],
            )
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
            if eff_type == "datetime-local" && !s.is_empty() {
                normalize_datetime_local_frac(&s)
            } else {
                s
            }
        }
        _ => strip_newlines(raw),
    }
}
