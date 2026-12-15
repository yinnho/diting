//! Phase 9A DOM/CSS live-state hooks:
//! - `:user-valid` / `:user-invalid` user-interacted bit tracking on
//!   `input`/`change`/`blur`/`requestSubmit`/`submit`/`reset`.
//! - `<dialog>:modal` disconnect clearing on `Node.prototype.removeChild`.
//! - `HTMLLinkElement.disabled` HTML spec "explicitly enabled" flag &
//!   `cloneNode` isolation (wired alongside `cssom_sheets_d1h.rs`).

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::cssom_sheets_d1h::call_dom_state_op;
use super::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

type RawCb = unsafe extern "C" fn(*const FunctionCallbackInfo);

pub(crate) fn css_state_d2_external_refs() -> [RawCb; 4] {
    [
        cb_form_request_submit_hook,
        cb_form_reset_hook,
        cb_ffv_map_set,
        cb_win_scroll_hook,
    ]
}

fn is_form_control_el(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let tag = get_prop(scope, el, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(tag.as_str(), "input" | "textarea" | "select") {
        return true;
    }
    // Form-associated custom element
    get_prop(scope, el, "_internalsAttached").is_some_and(|v| v.boolean_value(scope))
}

fn set_user_interacted_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    interacted: bool,
) {
    let Some(nid) = get_prop(scope, el, "_nid").and_then(|v| v.int32_value(scope)) else {
        return;
    };
    let nv = v8::Integer::new(scope, nid);
    let bv = v8::Boolean::new(scope, interacted);
    let _ = call_dom_state_op(
        scope,
        global,
        "op_set_user_interacted",
        &[nv.into(), bv.into()],
    );
}

fn set_form_controls_interacted(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    form: Local<'_, v8::Object>,
    interacted: bool,
) {
    let Some(els) =
        get_prop(scope, form, "elements").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let len = get_prop(scope, els, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let fl = v8::Boolean::new(scope, false);
    for i in 0..len {
        let Some(ctrl) = els
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if is_form_control_el(scope, ctrl) {
            if !interacted {
                set_prop(scope, ctrl, "_ditingPendingUserInteract", fl.into());
            }
            set_user_interacted_el(scope, global, ctrl, interacted);
        }
    }
}

/// Called from `cssom_sheets_d1h::cb_dispatch_event_state_hook` BEFORE the
/// event runs so `:user-valid`/`:user-invalid` reflect live interactions.
pub(super) fn on_dispatch_event_pre(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    etype: &str,
) {
    match etype {
        "input" => {
            if !is_form_control_el(scope, target) {
                return;
            }
            let tag = get_prop(scope, target, "tagName")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                .unwrap_or_default();
            let immediate = if tag == "select" {
                true
            } else if tag == "input" {
                let tk = v8_str(scope, "type");
                let t = call_method(scope, target, "getAttribute", &[tk.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                    .unwrap_or_else(|| "text".into());
                matches!(
                    t.as_str(),
                    "checkbox" | "radio" | "file" | "color" | "range"
                )
            } else {
                false
            };
            if immediate {
                set_user_interacted_el(scope, global, target, true);
            } else {
                let tr = v8::Boolean::new(scope, true);
                set_prop(scope, target, "_ditingPendingUserInteract", tr.into());
            }
        }
        "change" => {
            if is_form_control_el(scope, target) {
                let fl = v8::Boolean::new(scope, false);
                set_prop(scope, target, "_ditingPendingUserInteract", fl.into());
                set_user_interacted_el(scope, global, target, true);
            }
        }
        "blur" | "focusout" => {
            if get_prop(scope, target, "_ditingPendingUserInteract")
                .is_some_and(|v| v.boolean_value(scope))
            {
                let fl = v8::Boolean::new(scope, false);
                set_prop(scope, target, "_ditingPendingUserInteract", fl.into());
                set_user_interacted_el(scope, global, target, true);
            }
        }
        "submit" => {
            let tag = get_prop(scope, target, "tagName")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
                .unwrap_or_default();
            if tag == "form" {
                set_form_controls_interacted(scope, global, target, true);
            }
        }
        _ => {}
    }
}

/// Called from `cssom_sheets_d1h::cb_dispatch_event_state_hook` AFTER the
/// event runs (e.g. non-canceled `"reset"`).
pub(super) fn on_dispatch_event_post(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    etype: &str,
    not_canceled: bool,
) {
    if etype == "reset" && not_canceled {
        let tag = get_prop(scope, target, "tagName")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        if tag == "form" {
            set_form_controls_interacted(scope, global, target, false);
        }
    }
}

unsafe extern "C" fn cb_form_request_submit_hook(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let Some(orig) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let tag = get_prop(scope, this, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if tag == "form" {
        set_form_controls_interacted(scope, global, this, true);
    }
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    if let Some(res) = orig.call(scope, this.into(), &argv) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_form_reset_hook(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let Some(orig) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    if let Some(res) = orig.call(scope, this.into(), &argv) {
        rv.set(res);
    }
    let tag = get_prop(scope, this, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if tag == "form" {
        set_form_controls_interacted(scope, global, this, false);
    }
}

pub(super) fn clear_modal_if_dialog(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) {
    let tag = get_prop(scope, node, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if tag == "dialog" {
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, node, "_dialogModal", fl.into());
        set_prop(scope, node, "_isModal", fl.into());
        if let Some(nid) = get_prop(scope, node, "_nid").and_then(|v| v.int32_value(scope)) {
            let nv = v8::Integer::new(scope, nid);
            let _ = call_dom_state_op(
                scope,
                global,
                "op_set_modal_dialog",
                &[nv.into(), fl.into()],
            );
        }
    }
    if get_prop(scope, node, "querySelectorAll").is_some_and(|v| v.is_function()) {
        let q = v8_str(scope, "dialog");
        if let Some(list) = call_method(scope, node, "querySelectorAll", &[q.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, list, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let fl = v8::Boolean::new(scope, false);
            for i in 0..len {
                if let Some(dlg) = list
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    set_prop(scope, dlg, "_dialogModal", fl.into());
                    set_prop(scope, dlg, "_isModal", fl.into());
                    if let Some(nid) =
                        get_prop(scope, dlg, "_nid").and_then(|v| v.int32_value(scope))
                    {
                        let nv = v8::Integer::new(scope, nid);
                        let _ = call_dom_state_op(
                            scope,
                            global,
                            "op_set_modal_dialog",
                            &[nv.into(), fl.into()],
                        );
                    }
                }
            }
        }
    }
}

// ============================================================================
// Phase 9A: HTMLLinkElement "explicitly enabled" WeakSet + CSSFontFeatureValuesMap
// ============================================================================

fn ensure_link_enabled_ws<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(ws) = get_prop(scope, global, "__diting_linkExplicitlyEnabledWs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(ws);
    }
    let ctor =
        get_prop(scope, global, "WeakSet").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let ws = ctor.new_instance(scope, &[])?;
    super::dom_shims_d1c::install_hidden_val(
        scope,
        global,
        "__diting_linkExplicitlyEnabledWs",
        ws.into(),
    );
    Some(ws)
}

pub(super) fn mark_link_explicitly_enabled(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if let Some(ws) = ensure_link_enabled_ws(scope, global) {
        let _ = call_method(scope, ws, "add", &[el.into()]);
    }
    if let Some(nid) = get_prop(scope, el, "_nid").and_then(|v| v.int32_value(scope)) {
        v8::tc_scope!(let tc, scope);
        let cmd = v8_str(tc, "ext_sheet_put");
        let k = v8_str(tc, &format!("\u{0}link_en:{nid}"));
        let v = v8_str(tc, "1");
        let _ = call_global(tc, global, "_domRaw", &[cmd.into(), k.into(), v.into()]);
    }
}

pub(super) fn is_link_explicitly_enabled(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, global, "__diting_linkExplicitlyEnabledWs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ws| call_method(scope, ws, "has", &[el.into()]))
        .is_some_and(|v| v.boolean_value(scope))
}

pub(super) fn unclaim_link_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if let Some(nid) = get_prop(scope, el, "_nid").and_then(|v| v.int32_value(scope)) {
        v8::tc_scope!(let tc, scope);
        let cmd = v8_str(tc, "ext_sheet_put");
        let k = v8_str(tc, &format!("\u{0}link_unclaim:{nid}"));
        let e = v8_str(tc, "");
        let _ = call_global(tc, global, "_domRaw", &[cmd.into(), k.into(), e.into()]);
    }
}

pub(super) fn on_link_removed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) {
    let tag = get_prop(scope, node, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    if tag == "link" {
        unclaim_link_nid(scope, global, node);
        super::cssom_sheets_d1h::detach_link_sheet_obj(scope, global, node);
    }
    if get_prop(scope, node, "querySelectorAll").is_some_and(|v| v.is_function()) {
        let q = v8_str(scope, "link");
        if let Some(list) = call_method(scope, node, "querySelectorAll", &[q.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, list, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(lk) = list
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    unclaim_link_nid(scope, global, lk);
                    super::cssom_sheets_d1h::detach_link_sheet_obj(scope, global, lk);
                }
            }
        }
    }
}

unsafe extern "C" fn cb_ffv_map_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(key_js) = args.get(0).to_string(scope) else {
        return;
    };
    let val = args.get(1);
    let arr = if val.is_number() {
        let a = v8::Array::new(scope, 1);
        let n = val.uint32_value(scope).unwrap_or(0);
        let nv = v8::Integer::new_from_unsigned(scope, n);
        a.set_index(scope, 0, nv.into());
        a
    } else if let Ok(src) = Local::<v8::Array>::try_from(val) {
        let len = src.length();
        let a = v8::Array::new(scope, len as i32);
        for i in 0..len {
            let n = src
                .get_index(scope, i)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let nv = v8::Integer::new_from_unsigned(scope, n);
            a.set_index(scope, i, nv.into());
        }
        a
    } else if let Ok(obj) = Local::<v8::Object>::try_from(val) {
        let len = get_prop(scope, obj, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        let a = v8::Array::new(scope, len as i32);
        for i in 0..len {
            let n = obj
                .get_index(scope, i)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let nv = v8::Integer::new_from_unsigned(scope, n);
            a.set_index(scope, i, nv.into());
        }
        a
    } else {
        let a = v8::Array::new(scope, 1);
        let n = val.uint32_value(scope).unwrap_or(0);
        let nv = v8::Integer::new_from_unsigned(scope, n);
        a.set_index(scope, 0, nv.into());
        a
    };
    if let Some(map_set) = get_prop(scope, global, "Map")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| get_prop(scope, p, "set"))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = map_set.call(scope, this.into(), &[key_js.into(), arr.into()]);
    }
    rv.set(this.into());
}

fn new_ffv_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let map_ctor =
        get_prop(scope, global, "Map").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let m = map_ctor.new_instance(scope, &[])?;
    let set_fn = super::v8_util::mk_i32_fn(scope, cb_ffv_map_set, "set", 2, 0);
    let k = v8_str(scope, "set");
    let mut d = v8::PropertyDescriptor::new_from_value_writable(set_fn.into(), true);
    d.set_enumerable(false);
    d.set_configurable(true);
    let _ = m.define_property(scope, k.into(), &d);
    Some(m)
}

pub(super) fn populate_ffv_maps(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    data: Local<'_, v8::Object>,
    body: &str,
) {
    let map_names = [
        ("annotation", "annotation"),
        ("ornaments", "ornaments"),
        ("stylistic", "stylistic"),
        ("swash", "swash"),
        ("character-variant", "characterVariant"),
        ("styleset", "styleset"),
    ];
    let mut maps = std::collections::HashMap::new();
    for &(_, prop) in &map_names {
        if let Some(m) = new_ffv_map(scope, global) {
            set_prop(scope, data, prop, m.into());
            maps.insert(prop, m);
        }
    }
    for sub in &super::css_rules_parse_d1m::scan_css(body) {
        if !sub.block || !sub.head.starts_with('@') {
            continue;
        }
        let Some((bname, _)) = super::css_rules_parse_d1m::parse_at_head(&sub.head) else {
            continue;
        };
        let Some(&(_, prop)) = map_names.iter().find(|&&(css_k, _)| css_k == bname) else {
            continue;
        };
        let Some(&m) = maps.get(prop) else {
            continue;
        };
        for decl in &super::css_rules_parse_d1m::scan_css(&sub.body) {
            if decl.block {
                continue;
            }
            let Some((dk, dv)) = decl.head.split_once(':') else {
                continue;
            };
            let fk = dk.trim();
            if fk.is_empty() {
                continue;
            }
            let nums: Vec<u32> = dv
                .split_whitespace()
                .filter_map(|t| t.parse::<u32>().ok())
                .collect();
            if nums.is_empty() {
                continue;
            }
            let arr = v8::Array::new(scope, nums.len() as i32);
            for (i, &n) in nums.iter().enumerate() {
                let nv = v8::Integer::new_from_unsigned(scope, n);
                arr.set_index(scope, i as u32, nv.into());
            }
            let fkv = v8_str(scope, fk);
            let _ = call_method(scope, m, "set", &[fkv.into(), arr.into()]);
        }
    }
}

fn resolve_import_abs_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent_sheet: Local<'_, v8::Value>,
    raw_href: &str,
) -> String {
    if raw_href.is_empty() {
        return String::new();
    }
    v8::tc_scope!(let tc, scope);
    let base = Local::<v8::Object>::try_from(parent_sheet)
        .ok()
        .and_then(|ps| get_prop(tc, ps, "href"))
        .filter(|v| v.is_string() && v.boolean_value(tc))
        .or_else(|| {
            get_prop(tc, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(tc, d, "baseURI"))
                .filter(|v| v.is_string() && v.boolean_value(tc))
        })
        .or_else(|| {
            get_prop(tc, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(tc, l, "href"))
                .filter(|v| v.is_string() && v.boolean_value(tc))
        })
        .unwrap_or_else(|| v8_str(tc, "about:blank").into());
    let rv = v8_str(tc, raw_href);
    let res = get_prop(tc, global, "URL")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(tc, &[rv.into(), base]))
        .and_then(|u| get_prop(tc, u, "href"))
        .map(|v| v.to_rust_string_lossy(tc));
    if tc.has_caught() {
        tc.reset();
        raw_href.to_string()
    } else {
        res.unwrap_or_else(|| raw_href.to_string())
    }
}

fn lookup_import_css_body(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    abs_href: &str,
) -> Option<String> {
    if abs_href
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
    {
        return super::script_prep_d1l::decode_data_text_url_rust(abs_href).ok();
    }
    let bodies = call_global(scope, global, "_extSheetBodies", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let ak = v8_str(scope, abs_href);
    bodies
        .get(scope, ak.into())
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

pub(super) fn get_or_build_import_sheet<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    rule_this: Local<'_, v8::Object>,
    d: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(st) = get_prop(scope, d, "supportsText").filter(|v| v.is_string()) {
        let cond = st.to_rust_string_lossy(scope);
        let cond_t = cond.trim();
        let cond_lo = cond_t.to_ascii_lowercase();
        let eval_supports = !cond_t.is_empty()
            && (cond_t.contains(':')
                || cond_t.starts_with('(')
                || cond_lo.starts_with("not ")
                || cond_lo.starts_with("not(")
                || cond_lo.starts_with("selector(")
                || cond_lo.starts_with("font-"));
        if eval_supports {
            let query = if cond_t.starts_with('(')
                || cond_lo.starts_with("not ")
                || cond_lo.starts_with("not(")
                || cond_lo.starts_with("selector(")
                || cond_lo.starts_with("font-")
            {
                cond_t.to_string()
            } else {
                format!("({cond_t})")
            };
            let supported = get_prop(scope, global, "CSS")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|css_obj| {
                    let qv = v8_str(scope, &query);
                    call_method(scope, css_obj, "supports", &[qv.into()])
                })
                .is_none_or(|v| v.boolean_value(scope));
            if !supported {
                return v8::null(scope).into();
            }
        }
    }
    if let Some(cached) = get_prop(scope, d, "importSheet") {
        if cached.is_object() {
            return cached;
        }
    }
    let shared_media =
        match get_prop(scope, d, "mediaObj").and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
            Some(mo) => mo,
            None => {
                let mt = get_prop(scope, d, "mediaInit")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let mo = super::css_rules_d1m::make_media_list(scope, global, slot, &mt);
                set_prop(scope, d, "mediaObj", mo.into());
                mo
            }
        };
    let parent_sheet = get_prop(scope, d, "sheet").unwrap_or_else(|| v8::null(scope).into());
    let raw_href = get_prop(scope, d, "href")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let abs_href = resolve_import_abs_url(scope, global, parent_sheet, &raw_href);
    if let Some(ctor) = get_prop(scope, global, "CSSStyleSheet")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(imp_sheet) = ctor.new_instance(scope, &[]) {
            let fl = v8::Boolean::new(scope, false);
            let ck = v8_str(scope, "_constructed");
            let _ = imp_sheet.define_own_property(
                scope,
                ck.into(),
                fl.into(),
                v8::PropertyAttribute::DONT_ENUM,
            );
            let href_v = v8_str(scope, &abs_href);
            super::cssom_sheets_d1h::set_sheet_import_links(
                scope,
                global,
                imp_sheet,
                parent_sheet,
                href_v.into(),
                shared_media.into(),
            );
            if let Some(cs) = call_global(scope, global, "__diting_liftSlot", &[imp_sheet.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                set_prop(scope, cs, "ownerRule", rule_this.into());
            }
            if let Some(css_body) = lookup_import_css_body(scope, global, &abs_href) {
                let parsed = super::css_rules_d1m::parse_rule_list(
                    scope,
                    global,
                    slot,
                    &css_body,
                    imp_sheet.into(),
                );
                super::css_rules_d1m::set_sheet_rules(scope, global, slot, imp_sheet, parsed);
            }
            set_prop(scope, d, "importSheet", imp_sheet.into());
            return imp_sheet.into();
        }
    }
    v8::null(scope).into()
}

fn wrap_proto_method_local(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctor_name: &str,
    method_name: &str,
    arity: i32,
    cb: RawCb,
) {
    let Some(proto) = get_prop(scope, global, ctor_name)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig) =
        get_prop(scope, proto, method_name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let slot = alloc_patch_slot(scope, global, orig.into());
    let wrapped = super::v8_util::mk_i32_fn(scope, cb, method_name, arity, slot);
    let k = v8_str(scope, method_name);
    let mut d = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
    d.set_configurable(true);
    d.set_enumerable(true);
    let _ = proto.define_property(scope, k.into(), &d);
    let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
}

pub(super) fn install_phase9a_state_hooks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    wrap_proto_method_local(
        scope,
        global,
        "HTMLFormElement",
        "requestSubmit",
        0,
        cb_form_request_submit_hook,
    );
    wrap_proto_method_local(
        scope,
        global,
        "HTMLFormElement",
        "reset",
        0,
        cb_form_reset_hook,
    );
    wrap_window_scroll_smooth(scope, global);
}

fn wrap_window_scroll_smooth(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    for &(name, is_by) in &[("scroll", false), ("scrollTo", false), ("scrollBy", true)] {
        let k = v8_str(scope, name);
        let mut owner: Option<Local<v8::Object>> = None;
        let mut cur: Option<Local<v8::Object>> = Some(global);
        for _ in 0..8 {
            let Some(obj) = cur else { break };
            if obj.has_own_property(scope, k.into()).unwrap_or(false) {
                owner = Some(obj);
                break;
            }
            cur = obj
                .get_prototype(scope)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
        let Some(target_obj) = owner else {
            continue;
        };
        let Some(orig) =
            get_prop(scope, target_obj, name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            continue;
        };
        let pack = v8::Array::new(scope, 2);
        pack.set_index(scope, 0, orig.into());
        pack.set_index(scope, 1, v8::Boolean::new(scope, is_by).into());
        let slot = alloc_patch_slot(scope, global, pack.into());
        let wrapped = super::v8_util::mk_i32_fn(scope, cb_win_scroll_hook, name, 2, slot);
        let mut d = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
        d.set_configurable(true);
        d.set_enumerable(true);
        let _ = target_obj.define_property(scope, k.into(), &d);
        let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
    }
}

unsafe extern "C" fn cb_win_scroll_hook(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(pack) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig) = pack
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let is_by = pack
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope));
    let this = args.this();
    let mut behavior = "auto".to_string();
    let mut left_num: Option<f64> = None;
    let mut top_num: Option<f64> = None;
    let mut parsed_ok = false;
    if args.length() == 1 {
        let a0 = args.get(0);
        if a0.is_object() && !a0.is_null() {
            if let Ok(o) = Local::<v8::Object>::try_from(a0) {
                if let Some(bv) = get_prop(scope, o, "behavior").filter(|v| !v.is_undefined()) {
                    behavior = bv.to_rust_string_lossy(scope);
                }
                if let Some(lv) = get_prop(scope, o, "left").filter(|v| !v.is_undefined()) {
                    if let Some(n) = lv.number_value(scope) {
                        left_num = Some(if n.is_finite() { n } else { 0.0 });
                    }
                }
                if let Some(tv) = get_prop(scope, o, "top").filter(|v| !v.is_undefined()) {
                    if let Some(n) = tv.number_value(scope) {
                        top_num = Some(if n.is_finite() { n } else { 0.0 });
                    }
                }
                parsed_ok = matches!(behavior.as_str(), "auto" | "instant" | "smooth");
            }
        }
    } else if args.length() >= 2 {
        if let (Some(lx), Some(ty)) = (
            args.get(0).number_value(scope),
            args.get(1).number_value(scope),
        ) {
            left_num = Some(if lx.is_finite() { lx } else { 0.0 });
            top_num = Some(if ty.is_finite() { ty } else { 0.0 });
            parsed_ok = true;
        }
    }
    if parsed_ok {
        let doc = get_prop(scope, this, "document")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .or_else(|| {
                get_prop(scope, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
        if let Some(root) = doc
            .and_then(|d| {
                get_prop(scope, d, "scrollingElement")
                    .filter(|v| v.is_object() && !v.is_null())
                    .or_else(|| get_prop(scope, d, "documentElement"))
            })
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if super::domcore_elem_scroll_d2::should_smooth_scroll(scope, global, root, &behavior) {
                let (l_tgt, t_tgt) = if is_by {
                    let bl = get_prop(scope, root, "scrollLeft")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let bt = get_prop(scope, root, "scrollTop")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    (left_num.map(|d| bl + d), top_num.map(|d| bt + d))
                } else {
                    (left_num, top_num)
                };
                super::domcore_elem_scroll_d2::perform_scroll_to_coords(
                    scope, global, root, l_tgt, t_tgt, &behavior,
                );
                return;
            }
        }
    }
    let mut argv = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        argv.push(args.get(i));
    }
    let _ = orig.call(scope, this.into(), &argv);
}
