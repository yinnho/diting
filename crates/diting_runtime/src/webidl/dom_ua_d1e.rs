//! Phase D1e: DOM query, keyboard interaction handlers, UA helpers, and Blob URLs.
//!
//! Replaces:
//! - `dom_query.js`
//! - `interaction_handlers.js`
//! - `ua_helpers.js`
//! - `blob_urls.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
use super::value_families::is_instance_of_global;

pub(crate) fn dom_ua_d1e_external_refs() -> [RawCb; 12] {
    [
        cb_get_elements_by_class_name,
        cb_parser_script_hidden,
        cb_parser_visible_ids,
        cb_dialog_escape_close,
        cb_tab_navigate,
        cb_platform_from_ua,
        cb_uadata_platform_from_ua,
        cb_chrome_major_from_ua,
        cb_brand_list,
        cb_nearest_build,
        cb_create_object_url,
        cb_revoke_object_url,
    ]
}

// ============================================================================
// Small local helpers
// ============================================================================

#[inline]
fn v8_str<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> Local<'s, v8::String> {
    v8::String::new(scope, s).unwrap()
}

#[inline]
fn get_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let k = v8_str(scope, name);
    obj.get(scope, k.into())
}

#[inline]
fn set_prop(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, name);
    let _ = obj.set(scope, k.into(), val);
}

#[inline]
fn del_prop(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) {
    let _ = obj.delete(scope, key);
}

#[inline]
fn call_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    recv: Local<'_, v8::Object>,
    name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = get_prop(scope, recv, name)?;
    let func = Local::<v8::Function>::try_from(f).ok()?;
    func.call(scope, recv.into(), args)
}

#[inline]
fn call_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = get_prop(scope, global, name)?;
    let func = Local::<v8::Function>::try_from(f).ok()?;
    func.call(scope, global.into(), args)
}

#[inline]
fn is_ascii_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0C | b'\r')
}

fn split_ascii_ws(s: &str) -> Vec<&str> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && is_ascii_ws(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !is_ascii_ws(bytes[i]) {
            i += 1;
        }
        if start < i {
            out.push(&s[start..i]);
        }
    }
    out
}

fn is_simple_css_ident(s: &str) -> bool {
    let mut it = s.bytes();
    let Some(first) = it.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_' || first == b'-') {
        return false;
    }
    it.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn js_parse_int_10(s: &str) -> Option<i64> {
    let s = s.trim_start();
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut idx = 0;
    let neg = if bytes[0] == b'-' {
        idx = 1;
        true
    } else if bytes[0] == b'+' {
        idx = 1;
        false
    } else {
        false
    };
    let start = idx;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    if idx == start {
        return None;
    }
    let mut val: i64 = 0;
    for &b in &bytes[start..idx] {
        val = val.saturating_mul(10).saturating_add((b - b'0') as i64);
    }
    Some(if neg { -val } else { val })
}

// ============================================================================
// 1. dom_query.js
// ============================================================================

fn map_lookup_idx(
    scope: &mut v8::PinScope<'_, '_>,
    map_val: Local<'_, v8::Value>,
    key: Local<'_, v8::Value>,
) -> Option<f64> {
    let v = if let Ok(m) = Local::<v8::Map>::try_from(map_val) {
        m.get(scope, key)?
    } else if let Ok(obj) = Local::<v8::Object>::try_from(map_val) {
        call_method(scope, obj, "get", &[key])?
    } else {
        return None;
    };
    if v.is_undefined() {
        None
    } else {
        v.number_value(scope)
    }
}

unsafe extern "C" fn cb_get_elements_by_class_name(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);

    let root_val = args.get(0);
    let class_str = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let tokens = split_ascii_ws(&class_str);
    if tokens.is_empty() {
        let empty = v8::Array::new(scope, 0);
        if let Some(res) = call_global(scope, global, "__diting_mkCollection", &[empty.into()]) {
            rv.set(res);
        }
        return;
    }
    let Ok(root) = Local::<v8::Object>::try_from(root_val) else {
        return;
    };
    if tokens.len() == 1 && is_simple_css_ident(tokens[0]) {
        let sel = format!(".{}", tokens[0]);
        let sel_v = v8_str(scope, &sel);
        let Some(q) = call_method(scope, root, "querySelectorAll", &[sel_v.into()]) else {
            return;
        };
        if let Some(res) = call_global(scope, global, "__diting_mkCollection", &[q]) {
            rv.set(res);
        }
        return;
    }
    let star = v8_str(scope, "*");
    let Some(all_val) = call_method(scope, root, "querySelectorAll", &[star.into()]) else {
        return;
    };
    let Ok(all_obj) = Local::<v8::Object>::try_from(all_val) else {
        return;
    };
    let len = get_prop(scope, all_obj, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut matched: Vec<Local<'_, v8::Value>> = Vec::new();
    let class_k = v8_str(scope, "class");
    for i in 0..len {
        let Some(el_val) = all_obj.get_index(scope, i) else {
            continue;
        };
        let cls_str = if let Ok(el_obj) = Local::<v8::Object>::try_from(el_val) {
            if let Some(ga) = get_prop(scope, el_obj, "getAttribute") {
                if let Ok(ga_fn) = Local::<v8::Function>::try_from(ga) {
                    ga_fn
                        .call(scope, el_obj.into(), &[class_k.into()])
                        .filter(|v| !v.is_null_or_undefined())
                        .and_then(|v| v.to_string(scope))
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                } else {
                    String::new()
                }
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let el_tokens = split_ascii_ws(&cls_str);
        if tokens.iter().all(|t| el_tokens.contains(t)) {
            matched.push(el_val);
        }
    }
    let arr = v8::Array::new_with_elements(scope, &matched);
    if let Some(res) = call_global(scope, global, "__diting_mkCollection", &[arr.into()]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_parser_script_hidden(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);

    let Some(ceil_v) = get_prop(scope, global, "__parserScriptCeiling") else {
        rv.set_bool(false);
        return;
    };
    if ceil_v.is_null_or_undefined() {
        rv.set_bool(false);
        return;
    }
    let ceil = ceil_v.number_value(scope).unwrap_or(-1.0);
    if ceil < 0.0 {
        rv.set_bool(false);
        return;
    }
    let Some(map_v) = get_prop(scope, global, "__parserScriptIdx") else {
        rv.set_bool(false);
        return;
    };
    if !map_v.boolean_value(scope) {
        rv.set_bool(false);
        return;
    }
    let hidden = map_lookup_idx(scope, map_v, args.get(0)).is_some_and(|idx| idx > ceil);
    rv.set_bool(hidden);
}

unsafe extern "C" fn cb_parser_visible_ids(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);

    let ids_val = args.get(0);
    let ceil_v = get_prop(scope, global, "__parserScriptCeiling");
    let map_v = get_prop(scope, global, "__parserScriptIdx");
    let Some(ceil_v) = ceil_v else {
        rv.set(ids_val);
        return;
    };
    if ceil_v.is_null_or_undefined() {
        rv.set(ids_val);
        return;
    }
    let ceil = ceil_v.number_value(scope).unwrap_or(-1.0);
    let Some(map_v) = map_v else {
        rv.set(ids_val);
        return;
    };
    if ceil < 0.0 || !map_v.boolean_value(scope) {
        rv.set(ids_val);
        return;
    }
    let Ok(ids_obj) = Local::<v8::Object>::try_from(ids_val) else {
        rv.set(ids_val);
        return;
    };
    let len = get_prop(scope, ids_obj, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut out: Vec<Local<'_, v8::Value>> = Vec::with_capacity(len as usize);
    for i in 0..len {
        let Some(id_v) = ids_obj.get_index(scope, i) else {
            continue;
        };
        let visible = match map_lookup_idx(scope, map_v, id_v) {
            None => true,
            Some(idx) => idx <= ceil,
        };
        if visible {
            out.push(id_v);
        }
    }
    let arr = v8::Array::new_with_elements(scope, &out);
    rv.set(arr.into());
}

pub fn install_dom_query(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f1) = make_native_fn(
        scope,
        cb_get_elements_by_class_name,
        "_getElementsByClassName",
        2,
        None,
    ) {
        install_hidden_val(scope, global, "_getElementsByClassName", f1.into());
    }
    if let Some(f2) = make_native_fn(
        scope,
        cb_parser_script_hidden,
        "_parserScriptHidden",
        1,
        None,
    ) {
        install_hidden_val(scope, global, "_parserScriptHidden", f2.into());
    }
    if let Some(f3) = make_native_fn(scope, cb_parser_visible_ids, "_parserVisibleIds", 1, None) {
        install_hidden_val(scope, global, "_parserVisibleIds", f3.into());
    }
}

// ============================================================================
// 2. interaction_handlers.js
// ============================================================================

unsafe extern "C" fn cb_dialog_escape_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);

    let Some(doc_v) = get_prop(scope, global, "document") else {
        rv.set_bool(false);
        return;
    };
    let Ok(doc) = Local::<v8::Object>::try_from(doc_v) else {
        rv.set_bool(false);
        return;
    };
    let mut cur = get_prop(scope, doc, "activeElement");
    let mut dlg: Option<Local<'_, v8::Object>> = None;
    let open_k = v8_str(scope, "open");
    while let Some(v) = cur {
        let Ok(el) = Local::<v8::Object>::try_from(v) else {
            break;
        };
        let is_dialog = get_prop(scope, el, "localName")
            .and_then(|x| x.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "dialog");
        if is_dialog {
            let has_open = get_prop(scope, el, "hasAttribute")
                .and_then(|f| Local::<v8::Function>::try_from(f).ok())
                .and_then(|f| f.call(scope, el.into(), &[open_k.into()]))
                .is_some_and(|r| r.boolean_value(scope));
            let is_modal =
                get_prop(scope, el, "_dialogModal").is_some_and(|r| r.boolean_value(scope));
            if has_open && is_modal {
                dlg = Some(el);
                break;
            }
        }
        cur = get_prop(scope, el, "parentElement");
    }
    if dlg.is_none() {
        let sel = v8_str(scope, "dialog[open]");
        if let Some(all_v) = call_method(scope, doc, "querySelectorAll", &[sel.into()]) {
            if let Ok(all) = Local::<v8::Object>::try_from(all_v) {
                let len = get_prop(scope, all, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in (0..len).rev() {
                    if let Some(item_v) = all.get_index(scope, i) {
                        if let Ok(item) = Local::<v8::Object>::try_from(item_v) {
                            if get_prop(scope, item, "_dialogModal")
                                .is_some_and(|r| r.boolean_value(scope))
                            {
                                dlg = Some(item);
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    let Some(dlg_obj) = dlg else {
        rv.set_bool(false);
        return;
    };
    let Some(rc_v) = get_prop(scope, dlg_obj, "requestClose") else {
        rv.set_bool(false);
        return;
    };
    let Ok(rc_fn) = Local::<v8::Function>::try_from(rc_v) else {
        rv.set_bool(false);
        return;
    };
    let _ = rc_fn.call(scope, dlg_obj.into(), &[]);
    rv.set_bool(true);
}

fn is_element_hidden(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let mut cur = Some(el);
    while let Some(n) = cur {
        let nt = get_prop(scope, n, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if nt != 1 {
            break;
        }
        if let Some(cs_v) = call_global(scope, global, "getComputedStyle", &[n.into()]) {
            if let Ok(cs) = Local::<v8::Object>::try_from(cs_v) {
                let disp = get_prop(scope, cs, "display")
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let vis = get_prop(scope, cs, "visibility")
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if disp == "none" || vis == "hidden" {
                    return true;
                }
            }
        }
        cur =
            get_prop(scope, n, "parentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    false
}

unsafe extern "C" fn cb_tab_navigate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let shift = args.get(0).boolean_value(scope);

    let Some(doc_v) = get_prop(scope, global, "document") else {
        rv.set_bool(false);
        return;
    };
    let Ok(doc) = Local::<v8::Object>::try_from(doc_v) else {
        rv.set_bool(false);
        return;
    };
    let sel = v8_str(
        scope,
        "a[href], area[href], button, input, select, textarea, iframe, [tabindex]",
    );
    let nodes_val = {
        v8::tc_scope!(let tc, scope);
        let r = call_method(tc, doc, "querySelectorAll", &[sel.into()]);
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            r
        }
    };
    let Some(nodes_val) = nodes_val else {
        rv.set_bool(false);
        return;
    };
    let Ok(nodes) = Local::<v8::Object>::try_from(nodes_val) else {
        rv.set_bool(false);
        return;
    };
    let len = get_prop(scope, nodes, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);

    let mut positives: Vec<(i64, u32, Local<'_, v8::Object>)> = Vec::new();
    let mut naturals: Vec<Local<'_, v8::Object>> = Vec::new();
    let ti_k = v8_str(scope, "tabindex");

    for i in 0..len {
        let Some(el_v) = nodes.get_index(scope, i) else {
            continue;
        };
        let Ok(el) = Local::<v8::Object>::try_from(el_v) else {
            continue;
        };
        if call_global(scope, global, "_isFormControlDisabled", &[el.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let tag = get_prop(scope, el, "tagName")
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if tag == "INPUT" {
            let ty = get_prop(scope, el, "type")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
                .unwrap_or_default();
            if ty == "hidden" {
                continue;
            }
        }
        let mut ti: Option<i64> = None;
        if let Some(raw) = call_method(scope, el, "getAttribute", &[ti_k.into()]) {
            if !raw.is_null_or_undefined() {
                if let Some(raw_s) = raw.to_string(scope) {
                    ti = js_parse_int_10(&raw_s.to_rust_string_lossy(scope));
                }
            }
        }
        if ti == Some(-1) {
            continue;
        }
        if is_element_hidden(scope, global, el) {
            continue;
        }
        if matches!(ti, Some(t) if t > 0) {
            positives.push((ti.unwrap(), i, el));
        } else {
            naturals.push(el);
        }
    }
    positives.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut order: Vec<Local<'_, v8::Object>> =
        Vec::with_capacity(positives.len() + naturals.len());
    for (_, _, el) in positives {
        order.push(el);
    }
    order.extend(naturals);
    if order.is_empty() {
        rv.set_bool(false);
        return;
    }
    let cur = get_prop(scope, global, "__diting_focused");
    let mut idx: isize = -1;
    if let Some(cur_v) = cur {
        for (i, el) in order.iter().enumerate() {
            if el.strict_equals(cur_v) {
                idx = i as isize;
                break;
            }
        }
    }
    let n = order.len();
    let next = if idx == -1 {
        if shift {
            n - 1
        } else {
            0
        }
    } else if shift {
        ((idx as usize) + n - 1) % n
    } else {
        ((idx as usize) + 1) % n
    };
    let _ = call_method(scope, order[next], "focus", &[]);
    rv.set_bool(true);
}

pub fn install_interaction_handlers(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f1) = make_native_fn(
        scope,
        cb_dialog_escape_close,
        "__diting_dialogEscapeClose",
        0,
        None,
    ) {
        set_prop(scope, global, "__diting_dialogEscapeClose", f1.into());
    }
    if let Some(f2) = make_native_fn(scope, cb_tab_navigate, "__diting_tabNavigate", 1, None) {
        set_prop(scope, global, "__diting_tabNavigate", f2.into());
    }
}

// ============================================================================
// 3. ua_helpers.js
// ============================================================================

const GREASE_CHARS: [&str; 11] = [" ", "(", ":", "-", ".", "/", ")", ";", "=", "?", "_"];
const GREASE_VERS: [&str; 3] = ["8", "99", "24"];
const ORD3: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];

// Real build.patch per Chrome major, taken from Google's Chrome for Testing known-good
// list (tools/webplatform/chrome/cft-builds.json; tools/webplatform/check_versions.py
// checks every entry in this table).
pub const DITING_FULL_BUILD: [(&str, &str); 30] = [
    ("130", "6723.116"),
    ("131", "6778.264"),
    ("132", "6834.159"),
    ("133", "6943.141"),
    ("134", "6998.165"),
    ("135", "7049.114"),
    ("136", "7103.113"),
    ("137", "7151.119"),
    ("138", "7204.183"),
    ("139", "7258.154"),
    ("140", "7339.207"),
    ("141", "7390.122"),
    ("142", "7444.175"),
    ("143", "7499.192"),
    ("144", "7559.133"),
    ("145", "7632.117"),
    ("146", "7680.165"),
    ("147", "7727.117"),
    ("148", "7778.178"),
    ("149", "7827.155"),
    ("150", "7871.124"),
    ("151", "7922.138"),
    ("152", "7977.82"),
    ("153", "8010.52"),
    ("154", "8037.92"),
    ("155", "8059.84"),
    ("156", "8078.73"),
    ("157", "8103.38"),
    ("158", "8127.2"),
    ("159", "8129.0"),
];

fn current_ua_string(scope: &mut v8::PinScope<'_, '_>) -> String {
    let global = scope.get_current_context().global(scope);
    get_prop(scope, global, "__diting_ua")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

unsafe extern "C" fn cb_platform_from_ua(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let ua = current_ua_string(scope);
    let out = if ua.contains("Windows") {
        "Win32"
    } else if ua.contains("Macintosh") || ua.contains("Mac OS X") {
        "MacIntel"
    } else if ua.contains("iPhone") || ua.contains("iPad") {
        "iPhone"
    } else if ua.contains("Android") {
        "Linux armv8l"
    } else {
        "Linux x86_64"
    };
    rv.set(v8_str(scope, out).into());
}

unsafe extern "C" fn cb_uadata_platform_from_ua(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let ua = current_ua_string(scope);
    let out = if ua.contains("Windows") {
        "Windows"
    } else if ua.contains("Macintosh") || ua.contains("Mac OS X") {
        "macOS"
    } else if ua.contains("Android") {
        "Android"
    } else {
        "Linux"
    };
    rv.set(v8_str(scope, out).into());
}

unsafe extern "C" fn cb_chrome_major_from_ua(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let ua = current_ua_string(scope);
    let major = ua
        .find("Chrome/")
        .and_then(|pos| {
            let rest = &ua[pos + "Chrome/".len()..];
            let end = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            if end > 0 {
                Some(&rest[..end])
            } else {
                None
            }
        })
        .unwrap_or("157");
    rv.set(v8_str(scope, major).into());
}

fn make_brand_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    brand: &str,
    version: &str,
) -> Local<'s, v8::Value> {
    let obj = v8::Object::new(scope);
    let b = v8_str(scope, brand);
    let v = v8_str(scope, version);
    set_prop(scope, obj, "brand", b.into());
    set_prop(scope, obj, "version", v.into());
    obj.into()
}

unsafe extern "C" fn cb_brand_list(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);

    let maj = args.get(0).number_value(scope).unwrap_or(157.0) as i64;
    let maj_s = maj.to_string();
    let c0 = GREASE_CHARS[maj.rem_euclid(11) as usize];
    let c1 = GREASE_CHARS[(maj + 1).rem_euclid(11) as usize];
    let grease_brand = format!("Not{c0}A{c1}Brand");
    let grease_ver = GREASE_VERS[maj.rem_euclid(3) as usize];

    let list = [
        make_brand_obj(scope, &grease_brand, grease_ver),
        make_brand_obj(scope, "Chromium", &maj_s),
        make_brand_obj(scope, "Google Chrome", &maj_s),
    ];
    let o = ORD3[maj.rem_euclid(6) as usize];
    let out = v8::Array::new(scope, 3);
    for i in 0..3 {
        let _ = out.set_index(scope, o[i] as u32, list[i]);
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_nearest_build(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);

    let maj = args.get(0).number_value(scope).unwrap_or(f64::NAN);
    let mut best: Option<&str> = None;
    let mut best_d = f64::INFINITY;
    for &(k, v) in &DITING_FULL_BUILD {
        if let Ok(kn) = k.parse::<f64>() {
            let d = (kn - maj).abs();
            if d < best_d {
                best_d = d;
                best = Some(v);
            }
        }
    }
    match best {
        Some(b) => rv.set(v8_str(scope, b).into()),
        None => rv.set_null(),
    }
}

pub fn install_ua_helpers(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let tbl = v8::Object::new(scope);
    for &(k, v) in &DITING_FULL_BUILD {
        let val = v8_str(scope, v);
        set_prop(scope, tbl, k, val.into());
    }
    install_hidden_val(scope, global, "__DITING_FULL_BUILD", tbl.into());

    if let Some(f) = make_native_fn(scope, cb_brand_list, "__ditingBrandList", 1, None) {
        install_hidden_val(scope, global, "__ditingBrandList", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_chrome_major_from_ua,
        "__ditingChromeMajorFromUA",
        0,
        None,
    ) {
        install_hidden_val(scope, global, "__ditingChromeMajorFromUA", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_nearest_build, "__ditingNearestBuild", 1, None) {
        install_hidden_val(scope, global, "__ditingNearestBuild", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_platform_from_ua,
        "__ditingPlatformFromUA",
        0,
        None,
    ) {
        install_hidden_val(scope, global, "__ditingPlatformFromUA", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_uadata_platform_from_ua,
        "__ditingUADataPlatformFromUA",
        0,
        None,
    ) {
        install_hidden_val(scope, global, "__ditingUADataPlatformFromUA", f.into());
    }
}

// ============================================================================
// 4. blob_urls.js
// ============================================================================

fn js_math_random(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    if let Some(m) = get_prop(scope, global, "Math") {
        if let Ok(m_obj) = Local::<v8::Object>::try_from(m) {
            if let Some(r) = call_method(scope, m_obj, "random", &[]) {
                if let Some(n) = r.number_value(scope) {
                    return n;
                }
            }
        }
    }
    0.0
}

fn mint_blob_url<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::String> {
    let worker_origin = get_prop(scope, global, "__ditingWinSlot")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ws| get_prop(scope, ws, "self"))
        .filter(|s| s.is_object() && !s.strict_equals(global.into()))
        .and_then(|s| Local::<v8::Object>::try_from(s).ok())
        .and_then(|so| get_prop(scope, so, "origin"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    let origin = worker_origin.unwrap_or_else(|| {
        get_prop(scope, global, "location")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|loc| get_prop(scope, loc, "origin"))
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "null".to_string())
    });

    const HEX: &[u8; 16] = b"0123456789abcdef";
    const VAR: &[u8; 4] = b"89ab";
    let mut u = String::with_capacity(36);
    while u.len() < 36 {
        match u.len() {
            8 | 13 | 18 | 23 => u.push('-'),
            14 => u.push('4'),
            19 => {
                let idx = (js_math_random(scope, global) * 4.0)
                    .floor()
                    .clamp(0.0, 3.0) as usize;
                u.push(VAR[idx] as char);
            }
            _ => {
                let idx = (js_math_random(scope, global) * 16.0)
                    .floor()
                    .clamp(0.0, 15.0) as usize;
                u.push(HEX[idx] as char);
            }
        }
    }
    let full = format!("blob:{origin}/{u}");
    v8_str(scope, &full)
}

unsafe extern "C" fn cb_create_object_url(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);

    if args.length() == 0 {
        throw_type_error(
            scope,
            "Failed to execute 'createObjectURL' on 'URL': 1 argument required, but only 0 present.",
        );
        return;
    }
    let blob_val = args.get(0);
    if blob_val.is_object() && is_instance_of_global(scope, global, blob_val, "MediaSource") {
        let id = mint_blob_url(scope, global);
        let ms_map = match get_prop(scope, global, "__mediaSources")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            Some(m) => m,
            None => {
                let m = v8::Object::new(scope);
                set_prop(scope, global, "__mediaSources", m.into());
                m
            }
        };
        let _ = ms_map.set(scope, id.into(), blob_val);
        rv.set(id.into());
        return;
    }
    let Ok(blob_obj) = Local::<v8::Object>::try_from(blob_val) else {
        throw_type_error(
            scope,
            "Failed to execute 'createObjectURL' on 'URL': parameter 1 is not of type 'Blob'.",
        );
        return;
    };
    let text_fn =
        get_prop(scope, blob_obj, "text").and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let Some(text_fn) = text_fn else {
        throw_type_error(
            scope,
            "Failed to execute 'createObjectURL' on 'URL': parameter 1 is not of type 'Blob'.",
        );
        return;
    };

    let id = mint_blob_url(scope, global);
    if let Some(objs_v) = get_prop(scope, global, "__blobObjs") {
        if let Ok(objs) = Local::<v8::Object>::try_from(objs_v) {
            let _ = objs.set(scope, id.into(), blob_val);
        }
    }

    let mut stored_sync = false;
    {
        v8::tc_scope!(let tc, scope);
        let bytes_val = match get_prop(tc, blob_obj, "_bytes") {
            Some(b) if b.is_uint8_array() => {
                if let (Some(td_ctor), Some(store)) = (
                    get_prop(tc, global, "TextDecoder")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                    get_prop(tc, global, "__blobStore")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ) {
                    let utf8 = v8_str(tc, "utf-8");
                    if let Some(td) = td_ctor.new_instance(tc, &[utf8.into()]) {
                        if let Some(txt) = call_method(tc, td, "decode", &[b]) {
                            let _ = store.set(tc, id.into(), txt);
                            stored_sync = true;
                        }
                    }
                }
                b
            }
            _ => {
                let ab = v8::ArrayBuffer::new(tc, 0);
                v8::Uint8Array::new(tc, ab, 0, 0).unwrap().into()
            }
        };
        if let Some(ops_v) = get_prop(tc, global, "_OPS") {
            if let Ok(ops) = Local::<v8::Object>::try_from(ops_v) {
                let ty_str = get_prop(tc, blob_obj, "type")
                    .filter(|v| v.boolean_value(tc))
                    .and_then(|v| v.to_string(tc))
                    .unwrap_or_else(|| v8_str(tc, ""));
                let _ = call_method(
                    tc,
                    ops,
                    "op_blob_register",
                    &[id.into(), bytes_val, ty_str.into()],
                );
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }

    if !stored_sync {
        if let Some(prom_v) = text_fn.call(scope, blob_obj.into(), &[]) {
            if let Ok(prom_obj) = Local::<v8::Object>::try_from(prom_v) {
                if let Some(then_cb) = v8::Function::builder(
                    |scope: &mut v8::PinScope<'_, '_>,
                     args: v8::FunctionCallbackArguments<'_>,
                     _rv: v8::ReturnValue<'_>| {
                        let id_val = args.data();
                        let text_val = args.get(0);
                        let global = scope.get_current_context().global(scope);
                        if let Some(store_v) = get_prop(scope, global, "__blobStore") {
                            if let Ok(store) = Local::<v8::Object>::try_from(store_v) {
                                let _ = store.set(scope, id_val, text_val);
                            }
                        }
                    },
                )
                .data(id.into())
                .build(scope)
                {
                    let _ = call_method(scope, prom_obj, "then", &[then_cb.into()]);
                }
            }
        }
    }
    rv.set(id.into());
}

unsafe extern "C" fn cb_revoke_object_url(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let url = args.get(0);

    if let Some(s) = get_prop(scope, global, "__blobStore") {
        if let Ok(obj) = Local::<v8::Object>::try_from(s) {
            del_prop(scope, obj, url);
        }
    }
    if let Some(s) = get_prop(scope, global, "__blobObjs") {
        if let Ok(obj) = Local::<v8::Object>::try_from(s) {
            del_prop(scope, obj, url);
        }
    }
    if let Some(s) = get_prop(scope, global, "__mediaSources") {
        if let Ok(obj) = Local::<v8::Object>::try_from(s) {
            del_prop(scope, obj, url);
        }
    }
    {
        v8::tc_scope!(let tc, scope);
        if let Some(ops_v) = get_prop(tc, global, "_OPS") {
            if let Ok(ops) = Local::<v8::Object>::try_from(ops_v) {
                let _ = call_method(tc, ops, "op_blob_revoke", &[url]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
}

pub fn install_blob_urls(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let null_v = v8::null(scope);
    set_prop(scope, global, "opener", null_v.into());

    if !get_prop(scope, global, "__blobStore").is_some_and(|v| v.boolean_value(scope)) {
        let obj = v8::Object::new(scope);
        set_prop(scope, global, "__blobStore", obj.into());
    }
    if !get_prop(scope, global, "__blobObjs").is_some_and(|v| v.boolean_value(scope)) {
        let obj = v8::Object::new(scope);
        set_prop(scope, global, "__blobObjs", obj.into());
    }
    if let Some(url_v) = get_prop(scope, global, "URL") {
        if let Ok(url_obj) = Local::<v8::Object>::try_from(url_v) {
            if let Some(f) = make_native_fn(scope, cb_create_object_url, "createObjectURL", 1, None)
            {
                set_prop(scope, url_obj, "createObjectURL", f.into());
            }
            if let Some(f) = make_native_fn(scope, cb_revoke_object_url, "revokeObjectURL", 1, None)
            {
                set_prop(scope, url_obj, "revokeObjectURL", f.into());
            }
        }
    }
}
