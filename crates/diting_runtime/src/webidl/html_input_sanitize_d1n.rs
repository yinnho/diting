//! HTML form owner (`form="id"`) resolution and `HTMLInputElement.value`
//! sanitization (`text`/`search`/`tel`/`password`, `url`, `email`, `number`,
//! `range`, `color`, and temporal states).
//!
//! Split out of `html_controls_d1n.rs` and shared with `htmlelem_form_iframe_d2.rs`.

use super::blob_form_d1e::{call_global, call_method, get_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{wm_get, wm_set};
use v8::Local;

fn ensure_provenance_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    if let Some(wm) = get_prop(scope, global, name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|_| true)
    {
        return Some(wm);
    }
    let wm_ctor =
        get_prop(scope, global, "WeakMap").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let wm = wm_ctor.new_instance(scope, &[])?;
    install_hidden_val(scope, global, name, wm.into());
    super::htmlelem_core_d2::push_hide_list(scope, global, name);
    Some(wm)
}

pub(super) fn mark_user_edit(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    raw_text: &str,
) {
    if let Some(wm) = ensure_provenance_wm(scope, global, "__diting_userEditedWm") {
        let tr = v8::Boolean::new(scope, true);
        wm_set(scope, wm, el.into(), tr.into());
    }
    let is_num = get_prop(scope, el, "localName")
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "input")
        && get_prop(scope, el, "type").is_some_and(|v| v.to_rust_string_lossy(scope) == "number");
    if let Some(bwm) = ensure_provenance_wm(scope, global, "__diting_badInputWm") {
        let bad = is_num && !raw_text.is_empty() && parse_html_float(raw_text).is_none();
        let bv = v8::Boolean::new(scope, bad);
        wm_set(scope, bwm, el.into(), bv.into());
    }
}

pub(crate) fn clear_user_edit(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    for name in ["__diting_userEditedWm", "__diting_badInputWm"] {
        if let Some(wm) =
            get_prop(scope, global, name).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, wm, "delete", &[el.into()]);
        }
    }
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

pub(super) fn is_checked_clean_after_reset(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let key_s = v8_str(scope, "diting#checked-clean-after-reset");
    let pk = v8::Private::for_api(scope, Some(key_s));
    el.get_private(scope, pk)
        .is_some_and(|v| v.boolean_value(scope))
}

pub(super) fn is_user_edited(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, global, "__diting_userEditedWm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, el.into()))
        .is_some_and(|v| v.boolean_value(scope))
}

pub(super) fn is_bad_input(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, global, "__diting_badInputWm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, el.into()))
        .is_some_and(|v| v.boolean_value(scope))
}

pub(super) fn sanitize_input_on_type_change(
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
    if !is_val_mode(old_type) || !is_val_mode(new_type) {
        return;
    }
    let Some(nid) = get_prop(scope, el, "_nid").filter(|v| !v.is_null_or_undefined()) else {
        return;
    };
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let Some(live) = call_method(scope, ops, "op_get_live_value", &[nid]) else {
        return;
    };
    if live.is_null() {
        return;
    }
    let live_s = live.to_rust_string_lossy(scope);
    let clean = sanitize_input_value_mode(scope, global, el, new_type, &live_s);
    let clean_js = v8_str(scope, &clean);
    let _ = call_method(scope, ops, "op_set_live_value", &[nid, clean_js.into()]);
}

pub(super) fn cache_file_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    set_val: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let wm = ensure_provenance_wm(scope, global, "__diting_fileListCacheWm")?;
    if let Some(v) = set_val {
        wm_set(scope, wm, el.into(), v);
        return Some(v);
    }
    wm_get(scope, wm, el.into()).filter(|v| v.is_object())
}

pub(crate) fn clear_cached_file_list(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if let Some(wm) = get_prop(scope, global, "__diting_fileListCacheWm")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, wm, "delete", &[el.into()]);
    }
}

pub(super) fn get_or_build_file_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(cached) = cache_file_list(scope, global, el, None) {
        return Some(cached);
    }
    let list = get_prop(scope, global, "_fileInputs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|fi| fi.get(scope, nid))
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    let fl = call_global(scope, global, "_makeFileList", &[list])?;
    cache_file_list(scope, global, el, Some(fl));
    Some(fl)
}

pub(super) fn set_input_files_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
    v: Local<'s, v8::Value>,
    is_file_list: bool,
    is_file: bool,
) {
    let Some(fi) =
        get_prop(scope, global, "_fileInputs").and_then(|x| Local::<v8::Object>::try_from(x).ok())
    else {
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
    let Ok(vo) = Local::<v8::Object>::try_from(v) else {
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
                    && super::value_families::is_instance_of_global(scope, global, item, "File")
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
                .and_then(|v| super::v8_util::parse_array_index(&v.to_rust_string_lossy(scope)))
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
                    && super::value_families::is_instance_of_global(scope, global, item, "File")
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

pub(super) fn step_input_calc(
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

pub(super) fn apply_user_edit_length_and_bad_input(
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
    let min_l = get_prop(scope, el, "minLength")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let max_l = get_prop(scope, el, "maxLength")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    (
        min_l >= 0 && u16_len < min_l,
        max_l >= 0 && u16_len > max_l,
        bad_input,
    )
}

pub(super) fn length_bad_input_message(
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

fn ops_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn resolve_control_form_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctrl: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    // HTML §4.10.10: `HTMLOptionElement.form` delegates to its owning `<select>`
    // (parent `<select>`, or parent `<optgroup>` whose parent is `<select>`),
    // ignoring any `form` content attribute on `<option>` itself.
    let ln = get_prop(scope, ctrl, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if ln == "option" {
        let is_select = |sc: &mut v8::PinScope<'_, '_>, o: Local<'_, v8::Object>| -> bool {
            get_prop(sc, o, "localName").is_some_and(|v| v.to_rust_string_lossy(sc) == "select")
        };
        let is_optgroup = |sc: &mut v8::PinScope<'_, '_>, o: Local<'_, v8::Object>| -> bool {
            get_prop(sc, o, "localName").is_some_and(|v| v.to_rust_string_lossy(sc) == "optgroup")
        };
        if let Some(p) =
            get_prop(scope, ctrl, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let sel = if is_select(scope, p) {
                Some(p)
            } else if is_optgroup(scope, p) {
                get_prop(scope, p, "parentNode")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .filter(|gp| is_select(scope, *gp))
            } else {
                None
            };
            if let Some(sel_el) = sel {
                return resolve_control_form_owner(scope, global, sel_el);
            }
        }
        return v8::null(scope).into();
    }
    let fk = v8_str(scope, "form");
    // HTML §4.10.18.3 ("Reset the form owner"):
    // Only honor the `form` content attribute when `ctrl` is connected!
    // When disconnected, ignore the `form` attribute and associate with the
    // nearest ancestor `<form>` element.
    let is_connected = if let (Some(ops), Some(nid)) = (
        ops_obj(scope, global),
        get_prop(scope, ctrl, "_nid").filter(|v| v.is_number()),
    ) {
        call_method(scope, ops, "op_is_connected", &[nid]).is_some_and(|v| v.boolean_value(scope))
    } else {
        get_prop(scope, ctrl, "isConnected").is_some_and(|v| v.boolean_value(scope))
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
        let Some(root) = call_method(scope, ctrl, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return v8::null(scope).into();
        };
        let is_html_form = |sc: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>| -> bool {
            // Query via `_OPS` using `_nid` so we NEVER invoke `HTMLFormElement` Proxy
            // named-property traps (which call `form.elements` -> `resolve_control_form_owner`!).
            if let (Some(ops), Some(enid)) = (
                ops_obj(sc, global),
                get_prop(sc, el, "_nid").filter(|v| v.is_number()),
            ) {
                let ns_ok = call_method(sc, ops, "op_namespace_uri", &[enid])
                    .filter(|v| v.is_string())
                    .is_some_and(|v| v.to_rust_string_lossy(sc) == "http://www.w3.org/1999/xhtml");
                if !ns_ok {
                    return false;
                }
                if let Some(tag_v) = call_method(sc, ops, "op_tag_name", &[enid]) {
                    return tag_v.to_rust_string_lossy(sc).eq_ignore_ascii_case("form");
                }
            }
            false
        };
        if get_prop(scope, root, "getElementById").is_some_and(|v| v.is_function()) {
            let id_v = v8_str(scope, &form_id);
            if let Some(found) = call_method(scope, root, "getElementById", &[id_v.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
            if let Some(list) = call_method(scope, root, "querySelectorAll", &[q.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, list, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(cand) = list
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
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
    let Some(nid) = get_prop(scope, ctrl, "_nid") else {
        return v8::null(scope).into();
    };
    let Some(ops) = ops_obj(scope, global) else {
        return v8::null(scope).into();
    };
    let a = call_method(scope, ops, "op_ancestor_local_name", &[nid, fk.into()])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if a >= 0 {
        let av = v8::Integer::new(scope, a);
        if let Some(w) = call_global(scope, global, "_wrap", &[av.into()]) {
            return w;
        }
    }
    v8::null(scope).into()
}

pub(super) fn parse_html_float(s: &str) -> Option<f64> {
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
pub(super) fn normalize_datetime_local_frac(s: &str) -> String {
    let Some((date_part, time_part)) = s.split_once('T') else {
        return s.to_string();
    };
    if time_part.len() <= 5 {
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

pub(super) fn sanitize_input_value_mode(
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
