//! Native WebIDL HTML Form Controls DOM API family.
//! Replaces `crates/diting_js/js/html_controls.js` (together with `html_controls_sel_d1n.rs`).

pub(crate) use super::html_controls_label::compute_ctrl_labels;
use super::html_controls_label::{
    cb_ctrl_labels, cb_ctrl_len_acc, cb_label_form, parse_leading_pos_int, step_by,
};
use super::html_controls_sel::{
    cb_option_factory, cb_queue_text_selchange, cb_select_opt_acc, cb_text_sel_acc,
};
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{priv_call, priv_get};
use crate::webidl::core::value_families::{call_method, is_instance_of_global};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, make_native_fn_fast};
mod fast;
pub(crate) use fast::{
    FAST_INPUT_CHECKED_GET, any_raw_live_surr, flush_input_sel_at_end_to_priv, is_dom_radio_input,
    node_is_radio_input_match, normalize_valid_input_type_static, note_explicit_sel_write,
    note_input_reset_state, sel_end_get_eff, sel_start_get_eff,
};
use fast::{
    clear_checked_clean_after_reset_fast, clear_user_edit_if_present,
    is_checked_clean_after_reset_fast, note_raw_live_surr, note_user_edited_el,
    try_cb_input_acc_zero_tls, try_get_input_value_fast, try_set_input_checked_fast,
    try_set_input_value_ascii_fast,
};
use v8::{Local, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_ctrl_form, cb_ctrl_labels, cb_ctrl_len_acc, cb_input_acc, cb_input_step,
    cb_select_px_get, cb_select_px_set, cb_mark_user_edit,
);

use crate::webidl::core::v8_util::{
    as_obj, idx_obj, parse_array_index as parse_select_idx, prop_fn, prop_obj, prop_str_lossy,
    prop_u32, set_prop_str, webidl_cb,
};

#[inline]
fn select_prop_index_fast(
    scope: &mut v8::PinScope<'_, '_>,
    prop: Local<'_, v8::Value>,
) -> Option<u32> {
    let s = Local::<v8::String>::try_from(prop).ok()?;
    let mut buf = [0u8; 16];
    let ascii = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut buf)?;
    let first = *ascii.as_bytes().first()?;
    if !first.is_ascii_digit() {
        return None;
    }
    parse_select_idx(ascii)
}

#[inline]
fn is_self_proxy(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    receiver: Local<'_, v8::Value>,
) -> bool {
    Local::<v8::Proxy>::try_from(receiver)
        .ok()
        .is_some_and(|p| p.get_target(scope).strict_equals(target.into()))
}

webidl_cb!(fn cb_select_px_get(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    let receiver = args.get(2);
    if let Some(idx) = select_prop_index_fast(scope, prop) {
        if let Some(opts) = prop_obj(scope, target, "options")
            && let Some(v) = opts.get_index(scope, idx)
        {
            rv.set(v);
            return None;
        }
        rv.set_undefined();
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let rk = crate::webidl::core::v8_util::istr(scope, b"Reflect");
    let gk = crate::webidl::core::v8_util::istr(scope, b"get");
    if let Some(refl) = global.get(scope, rk.into()).and_then(as_obj)
        && let Some(gf) = refl
            .get(scope, gk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        rv_opt(&mut rv, gf.call(scope, refl.into(), &[target.into(), prop, receiver]));
    }
});

webidl_cb!(fn cb_select_px_set(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    let val = args.get(2);
    let receiver = args.get(3);
    if select_prop_index_fast(scope, prop).is_some()
        && let Some(opts) = prop_obj(scope, target, "options")
    {
        let ok = opts.set(scope, prop, val).unwrap_or(false);
        rv.set_bool(ok);
        return None;
    }
    if is_self_proxy(scope, target, receiver) {
        if let Some(ok) = target.set(scope, prop, val) {
            rv.set_bool(ok);
        }
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let rk = crate::webidl::core::v8_util::istr(scope, b"Reflect");
    let sk = crate::webidl::core::v8_util::istr(scope, b"set");
    if let Some(refl) = global.get(scope, rk.into()).and_then(as_obj)
        && let Some(sf) = refl
            .get(scope, sk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        rv_opt(&mut rv, sf.call(scope, refl.into(), &[target.into(), prop, val, receiver]));
    }
});

/// Pure-Rust `DomReadView` helpers shared with `html_controls_sel.rs` to avoid
/// per-node `v8::Object::Get` (`childNodes`, `localName`, `hasAttribute`).
pub(super) fn collect_option_nids_rv(
    rv: &diting_dom::DomReadView<'_>,
    parent: diting_dom::NodeId,
    in_optgroup: bool,
    depth: usize,
    out: &mut Vec<i32>,
) {
    if depth >= 128 {
        return;
    }
    let mut cur = rv.get(parent).and_then(|n| n.first_child);
    while let Some(cid) = cur {
        let Some(n) = rv.get(cid) else { break };
        cur = n.next_sibling;
        let diting_dom::NodeData::Element { name, .. } = &n.data else {
            continue;
        };
        match name.local.as_str() {
            "option" => out.push(cid.raw() as i32),
            "select" | "hr" | "datalist" => {}
            "optgroup" => {
                if !in_optgroup {
                    collect_option_nids_rv(rv, cid, true, depth + 1, out);
                }
            }
            _ => collect_option_nids_rv(rv, cid, in_optgroup, depth + 1, out),
        }
    }
}

pub(super) fn is_option_disabled_dom(
    scope: &mut v8::PinScope<'_, '_>,
    opt: Local<'_, v8::Object>,
) -> Option<bool> {
    let nid = crate::dom_wrapper::dom_node_nid(scope, opt).filter(|&n| n >= 0)?;
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let node = rv.get(diting_dom::NodeId::new(nid as u32))?;
        if node.get_attribute("disabled").is_some() {
            return Some(true);
        }
        let mut cur = node.parent;
        for _ in 0..256 {
            let p = rv.get(cur?)?;
            if let diting_dom::NodeData::Element { name, .. } = &p.data {
                match name.local.as_str() {
                    "select" | "option" | "hr" => return Some(false),
                    "optgroup" => return Some(p.get_attribute("disabled").is_some()),
                    _ => {}
                }
            }
            cur = p.parent;
        }
        Some(false)
    })
    .flatten()
}

pub(super) fn is_text_entry_dom(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<bool> {
    let nid = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0)?;
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let node = rv.get(diting_dom::NodeId::new(nid as u32))?;
        let diting_dom::NodeData::Element { name, .. } = &node.data else {
            return Some(false);
        };
        Some(match name.local.as_str() {
            "textarea" => true,
            "input" => {
                let raw = node.get_attribute("type").unwrap_or("");
                matches!(
                    normalize_valid_input_type_static(raw),
                    "text" | "search" | "url" | "tel" | "password"
                )
            }
            _ => false,
        })
    })
    .flatten()
}

#[inline]
pub(super) fn own_prop_if_present<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = crate::webidl::core::v8_util::istr(scope, name);
    (obj.has_own_property(scope, k.into()) == Some(true))
        .then(|| obj.get(scope, k.into()))
        .flatten()
        .filter(|v| !v.is_undefined())
}

#[inline]
pub(super) fn dom_has_attr_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
) -> bool {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0)
        && let Some(has) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            rv.get(diting_dom::NodeId::new(nid as u32))
                .is_some_and(|n| n.get_attribute(attr).is_some())
        })
    {
        return has;
    }
    let k = v8_str(scope, attr);
    call_method(scope, el, "hasAttribute", &[k.into()]).is_some_and(|v| v.boolean_value(scope))
}

pub(crate) fn input_type(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0)
        && let Some(res) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            let n = rv.get(diting_dom::NodeId::new(nid as u32))?;
            let diting_dom::NodeData::Element { name, .. } = &n.data else {
                return Some(String::new());
            };
            if name.local.as_str() != "input" {
                return Some(String::new());
            }
            let raw = n
                .get_attribute_ns("", "type")
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| "text".to_string());
            Some(raw)
        })
        .flatten()
    {
        return res;
    }
    let ln = prop_str_lossy(scope, el, "localName").unwrap_or_default();
    if ln != "input" {
        return String::new();
    }
    let nl: Local<v8::Value> = v8::null(scope).into();
    let tk = v8_str(scope, "type");
    call_method(scope, el, "getAttributeNS", &[nl, tk.into()])
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_else(|| "text".to_string())
}

use crate::webidl::core::bootstrap::bump_mutation_epoch;

#[rustfmt::skip]
pub(crate) fn is_valid_input_type(raw: &str) -> bool {
    matches!(
        raw,
        "hidden" | "text" | "search" | "tel" | "url" | "email" | "password" | "date" | "month"
        | "week" | "time" | "datetime-local" | "number" | "range" | "color" | "checkbox"
        | "radio" | "file" | "submit" | "image" | "reset" | "button"
    )
}

fn is_date_value_type(t: &str) -> bool {
    matches!(t, "date" | "month" | "week" | "time" | "datetime-local")
}

use super::html_input_sanitize::{
    clear_cached_file_list, get_or_build_file_list, is_checked_clean_after_reset, mark_user_edit,
    resolve_control_form_owner, sanitize_input_value_mode, set_input_files_value,
};

pub(crate) fn set_input_value_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
) -> Option<()> {
    if try_set_input_value_ascii_fast(scope, this, v) {
        return Some(());
    }
    // HTMLInputElement set value ([LegacyNullToEmptyString])
    let raw_v8_s: Option<Local<v8::String>> = if v.is_null() {
        None
    } else {
        Some(v.to_string(scope)?)
    };
    let raw_s = raw_v8_s
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let nid_opt = crate::dom_wrapper::dom_node_nid(scope, this).filter(|&n| n >= 0);
    let dom_snap = nid_opt.and_then(|nid_i| {
        crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let live = h.get_live_value(nid_i);
            let rv = h.0.read_view();
            let n = rv.get(diting_dom::NodeId::new(nid_i as u32))?;
            let diting_dom::NodeData::Element { name, .. } = &n.data else {
                return None;
            };
            let ln = name.local.as_str();
            let is_input = ln == "input";
            let itype = if !is_input {
                String::new()
            } else {
                n.get_attribute_ns("", "type")
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_else(|| "text".to_string())
            };
            let attr = live
                .is_none()
                .then(|| n.get_attribute("value").map(str::to_string));
            Some((ln == "textarea", is_input, itype, live, attr))
        })
        .flatten()
    });
    let (is_ta, is_inp, itype, live_opt, attr_opt) = match dom_snap {
        Some(x) => x,
        None => {
            let it = input_type(scope, this);
            let lv = nid_opt.and_then(|nid_i| {
                crate::dom_direct::with_dom_tree_ref(scope, |d| d.get_live_value(nid_i)).flatten()
            });
            (false, !it.is_empty(), it, lv, None)
        }
    };
    if itype == "file" {
        if raw_s.is_empty() {
            let nid = crate::dom_wrapper::dom_node_nid_val(scope, this);
            if let Some(fi) = prop_obj(scope, global, "_fileInputs") {
                let _ = fi.delete(scope, nid);
            }
            clear_cached_file_list(scope, global, this);
        } else {
            throw_dom_exception(
                scope,
                "Failed to set the 'value' property on 'HTMLInputElement': This input element accepts a filename, which may only be programmatically set to the empty string.",
                "InvalidStateError",
            );
        }
        return None;
    }
    clear_user_edit_if_present(scope, global, this);
    if matches!(
        itype.as_str(),
        "hidden" | "submit" | "image" | "reset" | "button" | "checkbox" | "radio"
    ) {
        let vk = v8_str(scope, "value");
        let sv: Local<v8::Value> = raw_v8_s
            .map(Into::into)
            .unwrap_or_else(|| v8_str(scope, "").into());
        let _ = call_method(scope, this, "setAttribute", &[vk.into(), sv]);
        return None;
    }
    if is_date_value_type(&itype) {
        let raw_js = v8_str(scope, &raw_s);
        let clean_s = sanitize_input_value_mode(scope, global, this, &itype, &raw_s);
        if clean_s.is_empty() {
            crate::webidl::dom::dom_wrap_sel::date_draft_set(scope, this, raw_js.into());
        } else {
            crate::webidl::dom::dom_wrap_sel::date_draft_delete(scope, this);
        }
        bump_mutation_epoch(scope, global);
        if let Some(nid_i) = nid_opt {
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                d.set_live_value(nid_i, &clean_s)
            });
        }
        let raw_len = raw_s.encode_utf16().count() as u32;
        crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, this, raw_len);
        crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, this, raw_len);
        note_explicit_sel_write(scope, this);
        let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
        return None;
    }
    let prev_raw = match live_opt {
        Some(s) => s,
        None => match attr_opt {
            Some(a) => a.unwrap_or_default(),
            None => {
                let vk = v8_str(scope, "value");
                call_method(scope, this, "getAttribute", &[vk.into()])
                    .filter(|x| !x.is_null() && !x.is_undefined())
                    .map(|x| x.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            }
        },
    };
    let is_plain_text_mode = matches!(itype.as_str(), "text" | "search" | "tel" | "password");
    let prev_val = if is_plain_text_mode && !prev_raw.bytes().any(|b| b == b'\r' || b == b'\n') {
        prev_raw
    } else {
        sanitize_input_value_mode(scope, global, this, &itype, &prev_raw)
    };
    let shown = if is_plain_text_mode && !raw_s.bytes().any(|b| b == b'\r' || b == b'\n') {
        raw_s
    } else {
        sanitize_input_value_mode(scope, global, this, &itype, &raw_s)
    };
    let raw_live_surr: Option<Local<v8::String>> = raw_v8_s.and_then(|js_s| {
        if js_s.contains_only_onebyte()
            || !matches!(
                itype.as_str(),
                "text" | "search" | "tel" | "password" | "url"
            )
            || !crate::webidl::dom::domcore_elem_attr::v8_str_has_unpaired_surrogate(scope, js_s)
        {
            return None;
        }
        let len = js_s.length();
        let mut u16s = vec![0u16; len];
        js_s.write_v2(scope, 0, &mut u16s, v8::WriteFlags::empty());
        u16s.retain(|&c| c != b'\r' as u16 && c != b'\n' as u16);
        v8::String::new_from_two_byte(scope, &u16s, v8::NewStringType::Normal)
    });
    if let Some(rs_v) = raw_live_surr {
        note_raw_live_surr();
        crate::webidl::core::v8_util::priv_set(scope, this, b"diting#rawLiveVal", rs_v.into());
    } else if any_raw_live_surr()
        && crate::webidl::core::v8_util::priv_get(scope, this, b"diting#rawLiveVal").is_some()
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        crate::webidl::core::v8_util::priv_set(scope, this, b"diting#rawLiveVal", undef);
    }
    bump_mutation_epoch(scope, global);
    if let Some(nid_i) = nid_opt {
        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.set_live_value(nid_i, &shown));
    }
    let is_te = is_ta
        || (is_inp
            && matches!(
                normalize_valid_input_type_static(&itype),
                "text" | "search" | "url" | "tel" | "password"
            ));
    if is_te && shown != prev_val {
        let len = shown.encode_utf16().count() as u32;
        crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, this, len);
        crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, this, len);
        crate::webidl::dom::dom_wrap_sel::sel_dir_set(scope, this, "none");
        note_explicit_sel_write(scope, this);
        if let Some(nid_i) = nid_opt {
            super::html_selectedcontent::mirror_selection_direct_nid(scope, nid_i, len, len);
        } else {
            super::html_selectedcontent::mirror_selection_direct(scope, this, len, len);
        }
    }
    Some(())
}

pub(crate) fn set_input_checked_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    checked: bool,
) {
    let nid_opt = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, this));
    if let Some(nid_i) = nid_opt.filter(|&n| n >= 0)
        && try_set_input_checked_fast(scope, this, nid_i, checked)
    {
        return;
    }
    bump_mutation_epoch(scope, global);
    clear_checked_clean_after_reset_fast(scope, this);
    if let Some(nid_i) = nid_opt {
        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.set_live_checked(nid_i, checked));
    }
    if checked {
        let tk = v8_str(scope, "type");
        let is_radio = call_method(scope, this, "getAttribute", &[tk.into()]).is_some_and(|v| {
            !v.is_null_or_undefined() && v.to_rust_string_lossy(scope).eq_ignore_ascii_case("radio")
        });
        if is_radio {
            let this_local = Local::new(scope, this);
            for m in super::form_validation::radio_group_members(scope, this_local) {
                if !m.strict_equals(this.into()) {
                    clear_checked_clean_after_reset_fast(scope, m);
                    if let Some(mnid) = crate::dom_wrapper::dom_node_nid(scope, m) {
                        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                            d.set_live_checked(mnid, false)
                        });
                    }
                }
            }
        }
    }
}

webidl_cb!(fn cb_ctrl_form(scope, global, args, mut rv) {
    rv.set(resolve_control_form_owner(scope, global, args.this()));
});

// HTMLInputElement accessors (0..=17)
crate::webidl::core::v8_util::webidl_fast_cb!(pub(crate) fn cb_input_acc(
    fast(iso, args, mut rv) { try_cb_input_acc_zero_tls(iso, &args, &mut rv) }
    slow(scope, args, mut rv) { let _ = cb_input_acc_slow(scope, args, rv); }
));

fn cb_input_acc_slow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'_, v8::Value>,
) -> Option<()> {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
                .map(|(n, _)| n)
                .or_else(|| crate::dom_wrapper::dom_node_nid(scope, this))
                .filter(|&n| n >= 0)
                && let Some(out) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                    let rv = h.0.read_view();
                    let n = rv.get(diting_dom::NodeId::new(nid as u32))?;
                    let raw = n.get_attribute_ns("", "type").unwrap_or("");
                    Some(normalize_valid_input_type_static(raw))
                })
                .flatten()
            {
                rv.set(crate::webidl::core::v8_util::istr(scope, out.as_bytes()).into());
                return None;
            }
            let nl: Local<v8::Value> = v8::null(scope).into();
            let tk = v8_str(scope, "type");
            let raw = call_method(scope, this, "getAttributeNS", &[nl, tk.into()])
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                .unwrap_or_else(|| "text".to_string());
            let out = normalize_valid_input_type_static(&raw);
            rv.set(crate::webidl::core::v8_util::istr(scope, out.as_bytes()).into());
        }
        1 => {
            let tk = v8_str(scope, "type");
            let _ = call_method(scope, this, "setAttribute", &[tk.into(), args.get(0)]);
        }
        2 => {
            // HTMLInputElement get value: zero-String-itype & zero-heap fast path for common types.
            let nid_opt = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
                .map(|(n, _)| n)
                .or_else(|| crate::dom_wrapper::dom_node_nid(scope, this))
                .filter(|&n| n >= 0);
            let no_surr = !crate::webidl::dom::domcore_elem_attr::any_surrogate_attr_ever();
            if let Some(fast_val) = try_get_input_value_fast(scope, nid_opt, no_surr) {
                rv.set(fast_val.into());
                return None;
            }
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            let dom_snap = nid_opt.and_then(|nid_i| {
                crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                    let live = h.get_live_value(nid_i);
                    let rv = h.0.read_view();
                    let n = rv.get(diting_dom::NodeId::new(nid_i as u32))?;
                    let diting_dom::NodeData::Element { name, .. } = &n.data else {
                        return None;
                    };
                    let itype = if name.local.as_str() != "input" {
                        String::new()
                    } else {
                        n.get_attribute_ns("", "type")
                            .filter(|s| !s.is_empty())
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_else(|| "text".to_string())
                    };
                    let attr = no_surr.then(|| n.get_attribute("value").map(str::to_string));
                    Some((itype, live, attr))
                })
                .flatten()
            });
            let (itype, live_opt, fast_attr_opt) = match dom_snap {
                Some((it, lv, fa)) => (it, lv, fa),
                None => {
                    let it = input_type(scope, this);
                    let lv = nid_opt.and_then(|nid_i| {
                        crate::dom_direct::with_dom_tree_ref(scope, |d| d.get_live_value(nid_i))
                            .flatten()
                    });
                    (it, lv, None)
                }
            };
            if itype == "file" {
                let nid = crate::dom_wrapper::dom_node_nid_val(scope, this);
                if let Some(fi) = prop_obj(scope, global, "_fileInputs")
                    && let Some(fs) = fi.get(scope, nid).and_then(as_obj)
                {
                    let len = prop_u32(scope, fs, "length").unwrap_or(0);
                    if len > 0
                        && let Some(f0) = idx_obj(scope, fs, 0)
                    {
                        let nm = prop_str_lossy(scope, f0, "name").unwrap_or_default();
                        rv.set(v8_str(scope, &format!("C:\\fakepath\\{nm}")).into());
                        return None;
                    }
                }
                rv.set(v8_str(scope, "").into());
                return None;
            }
            if matches!(
                itype.as_str(),
                "hidden" | "submit" | "image" | "reset" | "button"
            ) {
                if let Some(a_opt) = fast_attr_opt {
                    rv.set(v8_str(scope, a_opt.as_deref().unwrap_or("")).into());
                } else {
                    let vk = v8_str(scope, "value");
                    let attr = call_method(scope, this, "getAttribute", &[vk.into()])
                        .unwrap_or_else(|| v8::null(scope).into());
                    rv.set(if !attr.is_null() {
                        attr
                    } else {
                        v8_str(scope, "").into()
                    });
                }
                return None;
            }
            if itype == "checkbox" || itype == "radio" {
                if let Some(a_opt) = fast_attr_opt {
                    rv.set(v8_str(scope, a_opt.as_deref().unwrap_or("on")).into());
                } else {
                    let vk = v8_str(scope, "value");
                    let attr = call_method(scope, this, "getAttribute", &[vk.into()])
                        .unwrap_or_else(|| v8::null(scope).into());
                    rv.set(if !attr.is_null() {
                        attr
                    } else {
                        v8_str(scope, "on").into()
                    });
                }
                return None;
            }
            if let Some(live_s) = live_opt {
                if matches!(
                    itype.as_str(),
                    "text" | "search" | "tel" | "password" | "url"
                ) && let Some(raw_v) =
                    crate::webidl::core::v8_util::priv_get(scope, this, b"diting#rawLiveVal")
                        .filter(|v| v.is_string())
                {
                    rv.set(raw_v);
                    return None;
                }
                let clean = sanitize_input_value_mode(scope, global, this, &itype, &live_s);
                rv.set(v8_str(scope, &clean).into());
                return None;
            }
            let raw_attr = match fast_attr_opt {
                Some(a_opt) => a_opt.unwrap_or_default(),
                None => {
                    let vk = v8_str(scope, "value");
                    call_method(scope, this, "getAttribute", &[vk.into()])
                        .filter(|a| !a.is_null() && !a.is_undefined())
                        .map(|a| a.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                }
            };
            let clean = sanitize_input_value_mode(scope, global, this, &itype, &raw_attr);
            rv.set(v8_str(scope, &clean).into());
        }
        3 => {
            let val = args.get(0);
            if try_set_input_value_ascii_fast(scope, this, val) {
                return None;
            }
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            set_input_value_impl(scope, global, this, val);
        }
        4 => {
            if input_type(scope, this) != "file" {
                rv.set_null();
                return None;
            }
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            let nid = crate::dom_wrapper::dom_node_nid_val(scope, this);
            rv_opt(&mut rv, get_or_build_file_list(scope, global, this, nid));
        }
        5 => {
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            let v = args.get(0);
            let is_fl = is_instance_of_global(scope, global, v, "FileList");
            if !v.is_null() && !v.is_undefined() && !is_fl {
                throw_type_error(
                    scope,
                    "Failed to set the 'files' property on 'HTMLInputElement': Failed to convert value to 'FileList'.",
                );
                return None;
            }
            if input_type(scope, this) != "file" {
                return None;
            }
            let nid = crate::dom_wrapper::dom_node_nid_val(scope, this);
            set_input_files_value(scope, global, this, nid, v, is_fl, false);
        }
        6 => {
            // get valueAsNumber
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            let t = input_type(scope, this);
            let ok = prop_obj(scope, global, "_INPUT_NUM_TYPES")
                .and_then(|m| get_prop(scope, m, &t))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !ok {
                rv.set_double(f64::NAN);
                return None;
            }
            let ts = v8_str(scope, &t);
            let val_v = get_prop(scope, this, "value").unwrap_or_else(|| v8_str(scope, "").into());
            if t == "range" {
                let mink = v8_str(scope, "min");
                let maxk = v8_str(scope, "max");
                let min_a = call_method(scope, this, "getAttribute", &[mink.into()])
                    .unwrap_or_else(|| v8::null(scope).into());
                let max_a = call_method(scope, this, "getAttribute", &[maxk.into()])
                    .unwrap_or_else(|| v8::null(scope).into());
                let mut min_n =
                    call_global(scope, global, "_inputParseNumber", &[ts.into(), min_a])
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(f64::NAN);
                if min_n.is_nan() {
                    min_n = 0.0;
                }
                let mut max_n =
                    call_global(scope, global, "_inputParseNumber", &[ts.into(), max_a])
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(f64::NAN);
                if max_n.is_nan() {
                    max_n = 100.0;
                }
                if max_n < min_n {
                    max_n = min_n;
                }
                let v = call_global(scope, global, "_inputParseNumber", &[ts.into(), val_v])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(f64::NAN);
                let mut n = if v.is_nan() {
                    min_n + (max_n - min_n) / 2.0
                } else {
                    v
                };
                if n < min_n {
                    n = min_n;
                }
                if n > max_n {
                    n = max_n;
                }
                rv.set_double(n);
                return None;
            }
            rv_opt(
                &mut rv,
                call_global(scope, global, "_inputParseNumber", &[ts.into(), val_v]),
            );
        }
        7 => {
            // set valueAsNumber
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            let n = crate::webidl::core::convert::unrestricted_double(
                scope,
                args.get(0),
                "Failed to set the 'valueAsNumber' property on 'HTMLInputElement'",
            )?;
            if n.is_infinite() {
                throw_type_error(
                    scope,
                    "Failed to set the 'valueAsNumber' property on 'HTMLInputElement': The value provided is infinite.",
                );
                return None;
            }
            let t = input_type(scope, this);
            let ok = prop_obj(scope, global, "_INPUT_NUM_TYPES")
                .and_then(|m| get_prop(scope, m, &t))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !ok {
                throw_dom_exception(
                    scope,
                    "Failed to set the 'valueAsNumber' property on 'HTMLInputElement': This input element does not support Number values.",
                    "InvalidStateError",
                );
                return None;
            }
            if n.is_nan() {
                set_prop_str(scope, this, "value", "");
                return None;
            }
            let ts = v8_str(scope, &t);
            let nv = v8::Number::new(scope, n);
            if let Some(fmt) =
                call_global(scope, global, "_inputFormatNumber", &[ts.into(), nv.into()])
            {
                set_prop(scope, this, "value", fmt);
            }
        }
        8 => {
            // get valueAsDate
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            let t = input_type(scope, this);
            let ok = prop_obj(scope, global, "_INPUT_DATE_TYPES")
                .and_then(|m| get_prop(scope, m, &t))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !ok {
                rv.set_null();
                return None;
            }
            let ts = v8_str(scope, &t);
            let val_v = get_prop(scope, this, "value").unwrap_or_else(|| v8_str(scope, "").into());
            let n = call_global(scope, global, "_inputParseNumber", &[ts.into(), val_v])
                .and_then(|v| v.number_value(scope))
                .unwrap_or(f64::NAN);
            if n.is_nan() {
                rv.set_null();
                return None;
            }
            let date_ctor = prop_fn(scope, global, "Date")?;
            if t == "month" {
                let y = 1970.0 + (n / 12.0).floor();
                let mo = ((n % 12.0) + 12.0) % 12.0;
                let yv = v8::Number::new(scope, y);
                let mv = v8::Number::new(scope, mo);
                let dv = v8::Integer::new(scope, 1);
                if let Some(utc) = call_method(
                    scope,
                    date_ctor.into(),
                    "UTC",
                    &[yv.into(), mv.into(), dv.into()],
                ) {
                    rv_opt(&mut rv, date_ctor.new_instance(scope, &[utc]));
                }
                return None;
            }
            let nv = v8::Number::new(scope, n);
            rv_opt(&mut rv, date_ctor.new_instance(scope, &[nv.into()]));
        }
        9 => {
            // set valueAsDate
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            let d = args.get(0);
            if !d.is_null() && !d.is_undefined() && !is_instance_of_global(scope, global, d, "Date")
            {
                throw_type_error(
                    scope,
                    "Failed to set the 'valueAsDate' property on 'HTMLInputElement': Failed to convert value to 'object'.",
                );
                return None;
            }
            let t = input_type(scope, this);
            let ok = prop_obj(scope, global, "_INPUT_DATE_TYPES")
                .and_then(|m| get_prop(scope, m, &t))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !ok {
                throw_dom_exception(
                    scope,
                    "Failed to set the 'valueAsDate' property on 'HTMLInputElement': This input element does not support Date values.",
                    "InvalidStateError",
                );
                return None;
            }
            if d.is_null() || d.is_undefined() {
                set_prop_str(scope, this, "value", "");
                return None;
            }
            let dobj = as_obj(d)?;
            let ms = call_method(scope, dobj, "getTime", &[])
                .and_then(|v| v.number_value(scope))
                .unwrap_or(f64::NAN);
            if ms.is_nan() {
                set_prop_str(scope, this, "value", "");
                return None;
            }
            let ts = v8_str(scope, &t);
            let num_val = if t == "month" {
                let y = call_method(scope, dobj, "getUTCFullYear", &[])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(1970.0);
                let mo = call_method(scope, dobj, "getUTCMonth", &[])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                (y - 1970.0) * 12.0 + mo
            } else {
                ms
            };
            let nv = v8::Number::new(scope, num_val);
            if let Some(fmt) =
                call_global(scope, global, "_inputFormatNumber", &[ts.into(), nv.into()])
            {
                set_prop(scope, this, "value", fmt);
            }
        }
        10 => {
            let nid_opt = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
                .map(|(n, _)| n)
                .or_else(|| crate::dom_wrapper::dom_node_nid(scope, this))
                .filter(|&n| n >= 0);
            if let Some(nid_i) = nid_opt
                && let Some((live_chk, attr_chk)) =
                    crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
                        let rv = d.0.read_view();
                        rv.get(diting_dom::NodeId::new(nid_i as u32))
                            .map_or((None, false), |n| {
                                (n.live_checked(), n.get_attribute("checked").is_some())
                            })
                    })
            {
                let has = match live_chk {
                    Some(c)
                        if !(is_checked_clean_after_reset_fast(scope, this)
                            && is_checked_clean_after_reset(scope, this)) =>
                    {
                        c
                    }
                    _ => attr_chk,
                };
                rv.set_bool(has);
                return None;
            }
            let ck = v8_str(scope, "checked");
            let has = call_method(scope, this, "hasAttribute", &[ck.into()])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            rv.set_bool(has);
        }
        11 => {
            let checked = args.get(0).boolean_value(scope);
            let nid_opt = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
                .map(|(n, _)| n)
                .or_else(|| crate::dom_wrapper::dom_node_nid(scope, this));
            if let Some(nid_i) = nid_opt.filter(|&n| n >= 0)
                && try_set_input_checked_fast(scope, this, nid_i, checked)
            {
                return None;
            }
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            set_input_checked_impl(scope, global, this, checked);
        }
        12 => {
            let ind = crate::dom_wrapper::dom_node_nid(scope, this)
                .and_then(|nid_i| {
                    crate::dom_direct::with_dom_tree_ref(scope, |d| d.get_live_indeterminate(nid_i))
                })
                .unwrap_or(false);
            rv.set_bool(ind);
        }
        13 => {
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            bump_mutation_epoch(scope, global);
            let b = args.get(0).boolean_value(scope);
            if let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, this) {
                crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                    d.set_live_indeterminate(nid_i, b)
                });
            }
        }
        14 => {
            if let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, this).filter(|&n| n >= 0)
                && let Some(sz) = crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
                    let rv = d.0.read_view();
                    let s = rv
                        .get(diting_dom::NodeId::new(nid_i as u32))
                        .and_then(|n| n.get_attribute("size"));
                    s.and_then(parse_leading_pos_int)
                        .filter(|&p| (1..=2_147_483_647).contains(&p))
                        .map(|p| p as i32)
                        .unwrap_or(20)
                })
            {
                rv.set_int32(sz);
                return None;
            }
            let sk = v8_str(scope, "size");
            if let Some(v) = call_method(scope, this, "getAttribute", &[sk.into()])
                && !v.is_null()
                && !v.is_undefined()
            {
                let s = v.to_rust_string_lossy(scope);
                if let Some(p) = parse_leading_pos_int(&s)
                    && (1..=2_147_483_647).contains(&p)
                {
                    rv.set_int32(p as i32);
                    return None;
                }
            }
            rv.set_int32(20);
        }
        15 => {
            let n = args.get(0).uint32_value(scope).unwrap_or(0);
            if n == 0 {
                throw_dom_exception(
                    scope,
                    "Failed to set the 'size' property on 'HTMLInputElement': The value provided is 0, which is an invalid size.",
                    "IndexSizeError",
                );
                return None;
            }
            let shown = if n > 2_147_483_647 { 20 } else { n };
            let sk = v8_str(scope, "size");
            let sv = v8_str(scope, &shown.to_string());
            let _ = call_method(scope, this, "setAttribute", &[sk.into(), sv.into()]);
        }
        16 => {
            // textarea get value (API value: normalizes CRLF and CR to LF)
            let raw = if let Some(live) = crate::dom_wrapper::dom_node_nid(scope, this)
                .and_then(|nid_i| {
                    crate::dom_direct::with_dom_tree_ref(scope, |d| d.get_live_value(nid_i))
                })
                .flatten()
            {
                live
            } else {
                get_prop(scope, this, "defaultValue")
                    .filter(|v| !v.is_null_or_undefined())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            };
            let norm = raw.replace("\r\n", "\n").replace('\r', "\n");
            rv.set(v8_str(scope, &norm).into());
        }
        17 => {
            // textarea set value
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            let v = args.get(0);
            let shown = if v.is_null() {
                String::new()
            } else {
                let s = v.to_string(scope)?;
                s.to_rust_string_lossy(scope)
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
            };
            clear_user_edit_if_present(scope, global, this);
            let nid_opt = crate::dom_wrapper::dom_node_nid(scope, this);
            let prev_val = nid_opt
                .and_then(|nid_i| {
                    crate::dom_direct::with_dom_tree_ref(scope, |d| d.get_live_value(nid_i))
                })
                .flatten()
                .unwrap_or_else(|| {
                    get_prop(scope, this, "defaultValue")
                        .filter(|x| !x.is_null_or_undefined())
                        .map(|x| x.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                })
                .replace("\r\n", "\n")
                .replace('\r', "\n");
            bump_mutation_epoch(scope, global);
            if let Some(nid_i) = nid_opt {
                crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                    d.set_live_value(nid_i, &shown)
                });
            }
            if shown != prev_val {
                let len = shown.encode_utf16().count() as u32;
                crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, this, len);
                crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, this, len);
                crate::webidl::dom::dom_wrap_sel::sel_dir_set(scope, this, "none");
                note_explicit_sel_write(scope, this);
                let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
            }
        }
        _ => {}
    }
    Some(())
}

webidl_cb!(fn cb_mark_user_edit(scope, args) -> Option<()> {
    let el = as_obj(args.get(0))?;
    let raw = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let global = scope.get_current_context().global(scope);
    note_user_edited_el(scope, el);
    mark_user_edit(scope, global, el, &raw);
});

// 0=stepUp, 1=stepDown
webidl_cb!(fn cb_input_step(scope, global, args) -> Option<()> {
    let is_down = args.data().int32_value(scope).unwrap_or(0) != 0;
    let n: i64 = if args.get(0).is_undefined() {
        1
    } else {
        let prefix = if is_down {
            "Failed to execute 'stepDown' on 'HTMLInputElement'"
        } else {
            "Failed to execute 'stepUp' on 'HTMLInputElement'"
        };
        let v = crate::webidl::core::convert::long(scope, args.get(0), prefix)?;
        i64::from(v)
    };
    step_by(scope, global, args.this(), n, is_down);
});

// Select / Option / Label / DataList accessors & methods:
// 0=select.options, 1=select.add, 2=get select.selectedIndex, 3=set select.selectedIndex,
// 4=select.selectedOptions, 5=get select.value, 6=set select.value,
// 7=get option.text, 8=set option.text, 9=get option.value, 10=set option.value,
// 11=get option.selected, 12=set option.selected,
// 13=get label.htmlFor, 14=set label.htmlFor, 15=get label.control,
// 16=get datalist.options

fn def_acc(
    scope: &mut v8::PinScope<'_, '_>,
    oc: Local<v8::Object>,
    proto: Local<v8::Object>,
    name: &str,
    get: Local<v8::Function>,
    set: Option<Local<v8::Function>>,
) {
    let desc = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "get", get.into());
    if let Some(s) = set {
        set_prop(scope, desc, "set", s.into());
    }
    set_prop(scope, desc, "enumerable", tr.into());
    set_prop(scope, desc, "configurable", tr.into());
    let k = v8_str(scope, name);
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[proto.into(), k.into(), desc.into()],
    );
}

fn mint_html_iface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    tag: &str,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let ns = v8_str(scope, name);
    let tags = v8::Array::new(scope, 1);
    let ts = v8_str(scope, tag);
    tags.set_index(scope, 0, ts.into());
    let ctor = priv_call(
        scope,
        global,
        b"diting#g:htmlInterface",
        &[ns.into(), tags.into()],
    )
    .and_then(as_obj)?;
    set_prop(scope, global, name, ctor.into());
    let proto = prop_obj(scope, ctor, "prototype")?;
    Some((ctor, proto))
}

pub fn install_html_controls(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(oc) = prop_obj(scope, global, "Object") else {
        return;
    };
    let Some((_c_in, p_in)) = mint_html_iface(scope, global, "HTMLInputElement", "input") else {
        return;
    };
    let Some((_c_sel, p_sel)) = mint_html_iface(scope, global, "HTMLSelectElement", "select")
    else {
        return;
    };
    let Some((_c_opt, p_opt)) = mint_html_iface(scope, global, "HTMLOptionElement", "option")
    else {
        return;
    };
    let Some((_c_ta, p_ta)) = mint_html_iface(scope, global, "HTMLTextAreaElement", "textarea")
    else {
        return;
    };
    let Some((_c_btn, p_btn)) = mint_html_iface(scope, global, "HTMLButtonElement", "button")
    else {
        return;
    };
    let Some((_c_lbl, p_lbl)) = mint_html_iface(scope, global, "HTMLLabelElement", "label") else {
        return;
    };
    let _ = mint_html_iface(scope, global, "HTMLOptGroupElement", "optgroup");
    let _ = mint_html_iface(
        scope,
        global,
        "HTMLSelectedContentElement",
        "selectedcontent",
    );
    let Some((_c_fs, p_fs)) = mint_html_iface(scope, global, "HTMLFieldSetElement", "fieldset")
    else {
        return;
    };
    let _ = mint_html_iface(scope, global, "HTMLLegendElement", "legend");
    let Some((_c_dl, p_dl)) = mint_html_iface(scope, global, "HTMLDataListElement", "datalist")
    else {
        return;
    };
    let Some((_c_pr, p_pr)) = mint_html_iface(scope, global, "HTMLProgressElement", "progress")
    else {
        return;
    };

    let form_g = make_native_fn(scope, cb_ctrl_form, "get form", 0, None).unwrap();
    let labels_g = make_native_fn(scope, cb_ctrl_labels, "get labels", 0, None).unwrap();
    let d0 = v8::Integer::new(scope, 0);
    let d1 = v8::Integer::new(scope, 1);
    let d2 = v8::Integer::new(scope, 2);
    let d3 = v8::Integer::new(scope, 3);
    let maxl_g =
        make_native_fn(scope, cb_ctrl_len_acc, "get maxLength", 0, Some(d0.into())).unwrap();
    let maxl_s =
        make_native_fn(scope, cb_ctrl_len_acc, "set maxLength", 1, Some(d1.into())).unwrap();
    let minl_g =
        make_native_fn(scope, cb_ctrl_len_acc, "get minLength", 0, Some(d2.into())).unwrap();
    let minl_s =
        make_native_fn(scope, cb_ctrl_len_acc, "set minLength", 1, Some(d3.into())).unwrap();

    // HTMLInputElement
    def_acc(scope, oc, p_in, "form", form_g, None);
    def_acc(scope, oc, p_in, "labels", labels_g, None);
    def_acc(scope, oc, p_in, "maxLength", maxl_g, Some(maxl_s));
    def_acc(scope, oc, p_in, "minLength", minl_g, Some(minl_s));
    for (name, gop, sop) in [
        ("type", 0, 1),
        ("value", 2, 3),
        ("files", 4, 5),
        ("valueAsNumber", 6, 7),
        ("valueAsDate", 8, 9),
        ("checked", 10, 11),
        ("indeterminate", 12, 13),
        ("size", 14, 15),
    ] {
        let gv = v8::Integer::new(scope, gop);
        let sv = v8::Integer::new(scope, sop);
        let gn = format!("get {name}");
        let sn = format!("set {name}");
        let gf = match gop {
            10 => make_native_fn_fast(
                scope,
                cb_input_acc,
                FAST_INPUT_CHECKED_GET.as_slice(),
                &gn,
                0,
                Some(gv.into()),
            ),
            _ => make_native_fn(scope, cb_input_acc, &gn, 0, Some(gv.into())),
        };
        let sf = match sop {
            3 => make_native_fn_fast(
                scope,
                cb_input_acc,
                crate::webidl::dom::domcore_elem_fast_api::FAST_INPUT_VALUE_SET.as_slice(),
                &sn,
                1,
                Some(sv.into()),
            ),
            11 => make_native_fn_fast(
                scope,
                cb_input_acc,
                crate::webidl::dom::domcore_elem_fast_api::FAST_INPUT_CHECKED_SET.as_slice(),
                &sn,
                1,
                Some(sv.into()),
            ),
            _ => make_native_fn(scope, cb_input_acc, &sn, 1, Some(sv.into())),
        };
        if let (Some(gf), Some(sf)) = (gf, sf) {
            def_acc(scope, oc, p_in, name, gf, Some(sf));
        }
    }
    for (name, op) in [("stepUp", 0), ("stepDown", 1)] {
        let dv = v8::Integer::new(scope, op);
        if let Some(f) = make_native_fn(scope, cb_input_step, name, 0, Some(dv.into())) {
            let k = v8_str(scope, name);
            let _ = p_in.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            let _ = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:markNative",
                &[f.into()],
            );
        }
    }

    // HTMLSelectElement
    def_acc(scope, oc, p_sel, "form", form_g, None);
    def_acc(scope, oc, p_sel, "labels", labels_g, None);
    let s0 = v8::Integer::new(scope, 0);
    if let Some(gf) = make_native_fn(scope, cb_select_opt_acc, "get options", 0, Some(s0.into())) {
        def_acc(scope, oc, p_sel, "options", gf, None);
    }
    let s1 = v8::Integer::new(scope, 1);
    if let Some(f) = make_native_fn(scope, cb_select_opt_acc, "add", 1, Some(s1.into())) {
        let k = v8_str(scope, "add");
        let _ = p_sel.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        let _ = crate::webidl::core::v8_util::priv_call(
            scope,
            global,
            b"diting#g:markNative",
            &[f.into()],
        );
    }
    let s19 = v8::Integer::new(scope, 19);
    if let Some(f) = make_native_fn(scope, cb_select_opt_acc, "remove", 0, Some(s19.into())) {
        let k = v8_str(scope, "remove");
        let _ = p_sel.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        let _ = crate::webidl::core::v8_util::priv_call(
            scope,
            global,
            b"diting#g:markNative",
            &[f.into()],
        );
    }
    for (name, gop, sop) in [
        ("selectedIndex", 2, Some(3)),
        ("selectedOptions", 4, None),
        ("value", 5, Some(6)),
    ] {
        let gv = v8::Integer::new(scope, gop);
        let gn = format!("get {name}");
        if let Some(gf) = make_native_fn(scope, cb_select_opt_acc, &gn, 0, Some(gv.into())) {
            let sf = sop.and_then(|so| {
                let sv = v8::Integer::new(scope, so);
                let sn = format!("set {name}");
                make_native_fn(scope, cb_select_opt_acc, &sn, 1, Some(sv.into()))
            });
            def_acc(scope, oc, p_sel, name, gf, sf);
        }
    }

    // HTMLOptionElement
    def_acc(scope, oc, p_opt, "form", form_g, None);
    for (name, gop, sop) in [
        ("text", 7, 8),
        ("value", 9, 10),
        ("selected", 11, 12),
        ("label", 17, 18),
    ] {
        let gv = v8::Integer::new(scope, gop);
        let sv = v8::Integer::new(scope, sop);
        let gn = format!("get {name}");
        let sn = format!("set {name}");
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_select_opt_acc, &gn, 0, Some(gv.into())),
            make_native_fn(scope, cb_select_opt_acc, &sn, 1, Some(sv.into())),
        ) {
            def_acc(scope, oc, p_opt, name, gf, Some(sf));
        }
    }

    // HTMLTextAreaElement
    def_acc(scope, oc, p_ta, "form", form_g, None);
    def_acc(scope, oc, p_ta, "labels", labels_g, None);
    def_acc(scope, oc, p_ta, "maxLength", maxl_g, Some(maxl_s));
    def_acc(scope, oc, p_ta, "minLength", minl_g, Some(minl_s));
    let t16 = v8::Integer::new(scope, 16);
    let t17 = v8::Integer::new(scope, 17);
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_input_acc, "get value", 0, Some(t16.into())),
        make_native_fn(scope, cb_input_acc, "set value", 1, Some(t17.into())),
    ) {
        def_acc(scope, oc, p_ta, "value", gf, Some(sf));
    }

    // HTMLButtonElement / HTMLLabelElement / HTMLFieldSetElement / HTMLDataListElement / HTMLProgressElement
    def_acc(scope, oc, p_btn, "form", form_g, None);
    def_acc(scope, oc, p_btn, "labels", labels_g, None);
    let label_form_g = make_native_fn(scope, cb_label_form, "get form", 0, None).unwrap();
    def_acc(scope, oc, p_lbl, "form", label_form_g, None);
    let l13 = v8::Integer::new(scope, 13);
    let l14 = v8::Integer::new(scope, 14);
    let l15 = v8::Integer::new(scope, 15);
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_select_opt_acc, "get htmlFor", 0, Some(l13.into())),
        make_native_fn(scope, cb_select_opt_acc, "set htmlFor", 1, Some(l14.into())),
    ) {
        def_acc(scope, oc, p_lbl, "htmlFor", gf, Some(sf));
    }
    if let Some(gf) = make_native_fn(scope, cb_select_opt_acc, "get control", 0, Some(l15.into())) {
        def_acc(scope, oc, p_lbl, "control", gf, None);
    }
    def_acc(scope, oc, p_fs, "form", form_g, None);
    let l16 = v8::Integer::new(scope, 16);
    if let Some(gf) = make_native_fn(scope, cb_select_opt_acc, "get options", 0, Some(l16.into())) {
        def_acc(scope, oc, p_dl, "options", gf, None);
    }
    def_acc(scope, oc, p_pr, "labels", labels_g, None);

    // Text-entry selection APIs on HTMLInputElement & HTMLTextAreaElement
    for (proto, ta_flag) in [(p_in, 0), (p_ta, 16)] {
        for (name, gop, sop) in [
            ("selectionStart", 0, 1),
            ("selectionEnd", 2, 3),
            ("selectionDirection", 4, 5),
        ] {
            let gv = v8::Integer::new(scope, gop | ta_flag);
            let sv = v8::Integer::new(scope, sop | ta_flag);
            let gn = format!("get {name}");
            let sn = format!("set {name}");
            if let (Some(gf), Some(sf)) = (
                make_native_fn(scope, cb_text_sel_acc, &gn, 0, Some(gv.into())),
                make_native_fn(scope, cb_text_sel_acc, &sn, 1, Some(sv.into())),
            ) {
                def_acc(scope, oc, proto, name, gf, Some(sf));
            }
        }
        for (name, len, op) in [
            ("setSelectionRange", 2, 6),
            ("setRangeText", 1, 7),
            ("select", 0, 8),
        ] {
            let dv = v8::Integer::new(scope, op | ta_flag);
            if let Some(f) = make_native_fn(scope, cb_text_sel_acc, name, len, Some(dv.into())) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
                let _ = crate::webidl::core::v8_util::priv_call(
                    scope,
                    global,
                    b"diting#g:markNative",
                    &[f.into()],
                );
            }
        }
    }

    // Legacy `new Option(...)` factory
    let has_opt = get_prop(scope, global, "Option")
        .map(|v| !v.is_undefined())
        .unwrap_or(false);
    if !has_opt {
        let tmpl = v8::FunctionTemplate::builder_raw(cb_option_factory)
            .length(0)
            .build(scope);
        let oname = v8_str(scope, "Option");
        tmpl.set_class_name(oname);
        if let Some(ofn) = tmpl.get_function(scope) {
            ofn.set_name(oname);
            set_prop(scope, ofn.into(), "prototype", p_opt.into());
            set_prop(scope, global, "Option", ofn.into());
        }
    }

    // Hidden export `_selectIndexedProxy`
    let sel_px = v8::Object::new(scope);
    if let Some(gf) = make_native_fn(scope, cb_select_px_get, "get", 3, None) {
        set_prop(scope, sel_px, "get", gf.into());
    }
    if let Some(sf) = make_native_fn(scope, cb_select_px_set, "set", 4, None) {
        set_prop(scope, sel_px, "set", sf.into());
    }
    crate::webidl::core::dispatch::mark_platform_proxy_handler(scope, sel_px);
    install_hidden_val(scope, global, "_selectIndexedProxy", sel_px.into());
    super::htmlelem_core::push_hide_list(scope, global, "_selectIndexedProxy");

    // Hidden export `_htmlInterface` (copied from private `diting#g:htmlInterface`)
    if let Some(hi) = priv_get(scope, global, b"diting#g:htmlInterface") {
        install_hidden_val(scope, global, "_htmlInterface", hi);
    }
    if let Some(mf) = make_native_fn(scope, cb_mark_user_edit, "markUserEdit", 2, None) {
        crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:markUserEdit", mf.into());
    }
    if let Some(qf) = make_native_fn(
        scope,
        cb_queue_text_selchange,
        "queueTextSelChange",
        1,
        None,
    ) {
        crate::webidl::core::v8_util::priv_set(
            scope,
            global,
            b"diting#g:queueTextSelChange",
            qf.into(),
        );
    }
}
