//! DOM query, keyboard interaction handlers, UA helpers, and Blob URLs.
//!
//! Replaces:
//! - `dom_query.js`
//! - `interaction_handlers.js`
//! - `ua_helpers.js`
//! - `blob_urls.js`

use crate::webidl::core::v8_helpers::{def_hidden_fn, priv_set_fn};
use crate::webidl::core::v8_util::{priv_get, priv_get_arr, priv_set};
use v8::{self, Local};

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::value_families::is_instance_of_global;
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::finalize::finalize_window::make_native_fn;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_get_elements_by_class_name, cb_dialog_escape_close, cb_light_dismiss_down,
    cb_light_dismiss_up, cb_platform_from_ua,
    cb_uadata_platform_from_ua,
    cb_chrome_major_from_ua, cb_brand_list, cb_nearest_build, cb_create_object_url,
    cb_revoke_object_url, cb_webkit_request_fs, cb_fs_get_file, cb_fs_entry_to_url,
    cb_fs_entry_create_writer, cb_fs_entry_remove, cb_fs_writer_write, cb_fs_writer_fire_end,
);

// ============================================================================
// Small local helpers
// ============================================================================

use crate::webidl::fetch::blob_form::v8_str;

use crate::webidl::fetch::blob_form::get_prop;

use crate::webidl::fetch::blob_form::set_prop;

#[inline]
fn del_prop(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) {
    let _ = obj.delete(scope, key);
}

use crate::webidl::fetch::blob_form::call_method;

use crate::webidl::core::v8_util::{
    as_obj, prop_arr, prop_bool, prop_fn, prop_obj, prop_str, prop_u32, set_prop_str, webidl_cb,
};

// ============================================================================
// 1. dom_query.js
// ============================================================================

webidl_cb!(fn cb_get_elements_by_class_name(scope, global, args, mut rv) -> Option<()> {
    let root_val = args.get(0);
    let class_js = args.get(1).to_string(scope)?;
    let root = as_obj(root_val)?;
    if let Some(res) = crate::webidl::dom::live_collections::make_live_html_collection(
        scope,
        global,
        root,
        "className",
        Some(class_js.into()),
        None,
    ) {
        rv.set(res);
    }
});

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
}

// ============================================================================
// 2. interaction_handlers.js
// ============================================================================

fn is_open_popover_auto(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    get_prop(scope, el, "_popoverState")
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "showing")
        && get_prop(scope, el, "popover")
            .filter(|v| v.is_string())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "auto")
}

fn is_open_dialog_el(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let is_dialog = get_prop(scope, el, "localName")
        .and_then(|x| x.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "dialog");
    if !is_dialog {
        return false;
    }
    let open_k = v8_str(scope, "open");
    prop_fn(scope, el, "hasAttribute")
        .and_then(|f| f.call(scope, el.into(), &[open_k.into()]))
        .is_some_and(|r| r.boolean_value(scope))
}

fn point_inside_el_rect(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    x: f64,
    y: f64,
) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    v8::tc_scope!(let tc, scope);
    let Some(r) = call_method(tc, el, "getBoundingClientRect", &[]).and_then(as_obj) else {
        return false;
    };
    let mut num = |k: &str| {
        get_prop(tc, r, k)
            .and_then(|v| v.number_value(tc))
            .filter(|n| n.is_finite())
            .unwrap_or(0.0)
    };
    let left = num("left");
    let top = num("top");
    let right = num("right");
    let bottom = num("bottom");
    if right <= left && bottom <= top {
        return false;
    }
    x >= left && x <= right && y >= top && y <= bottom
}

fn topmost_open_closeable<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(arr) = priv_get_arr(scope, global, b"diting#g:openCloseables") {
        for i in (0..arr.length()).rev() {
            let Some(el) = arr.get_index(scope, i).and_then(as_obj) else {
                continue;
            };
            if !prop_bool(scope, el, "isConnected") {
                continue;
            }
            if is_open_popover_auto(scope, el) || is_open_dialog_el(scope, el) {
                return Some(el);
            }
        }
    }
    let doc = get_prop(scope, global, "document").and_then(as_obj)?;
    let sel = v8_str(scope, "dialog[open]");
    let all = call_method(scope, doc, "querySelectorAll", &[sel.into()]).and_then(as_obj)?;
    let len = prop_u32(scope, all, "length").unwrap_or(0);
    for i in (0..len).rev() {
        if let Some(item) = all.get_index(scope, i).and_then(as_obj)
            && prop_bool(scope, item, "isConnected")
        {
            return Some(item);
        }
    }
    None
}

webidl_cb!(fn cb_dialog_escape_close(scope, global, _, mut rv) {
    let Some(top) = topmost_open_closeable(scope, global) else {
        rv.set_bool(false);
        return;
    };
    if is_open_popover_auto(scope, top) {
        let _ = call_method(scope, top, "hidePopover", &[]);
        rv.set_bool(true);
        return;
    }
    if is_open_dialog_el(scope, top) {
        let cb = crate::webidl::html::html_dialog::dialog_effective_closedby(scope, top);
        if matches!(cb, "any" | "closerequest") {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            crate::webidl::html::html_dialog::dialog_request_close_impl(
                scope, global, top, undef, None,
            );
            rv.set_bool(true);
            return;
        }
    }
    rv.set_bool(false);
});

webidl_cb!(fn cb_light_dismiss_down(scope, global, args) {
    let info = v8::Array::new(scope, 3);
    info.set_index(scope, 0, args.get(0));
    info.set_index(scope, 1, args.get(1));
    info.set_index(scope, 2, args.get(2));
    priv_set(scope, global, b"diting#g:lightDismissDownInfo", info.into());
});

webidl_cb!(fn cb_light_dismiss_up(scope, global, args, mut rv) {
    let has_capture = args.get(3).boolean_value(scope);
    let down_info = priv_get_arr(scope, global, b"diting#g:lightDismissDownInfo");
    let nl = v8::null(scope);
    priv_set(scope, global, b"diting#g:lightDismissDownInfo", nl.into());
    if has_capture {
        rv.set_bool(false);
        return;
    }
    let up_target = as_obj(args.get(0));
    let ux = args.get(1).number_value(scope).unwrap_or(f64::NAN);
    let uy = args.get(2).number_value(scope).unwrap_or(f64::NAN);
    let down_target = down_info.and_then(|a| a.get_index(scope, 0)).and_then(as_obj);
    let dx = down_info
        .and_then(|a| a.get_index(scope, 1))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(ux);
    let dy = down_info
        .and_then(|a| a.get_index(scope, 2))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(uy);
    let mut dismissed_any = false;
    for _ in 0..64 {
        let Some(top) = topmost_open_closeable(scope, global) else {
            break;
        };
        if is_open_popover_auto(scope, top) {
            let up_in = up_target.is_some_and(|t| {
                crate::webidl::html::html_dialog::is_flat_tree_descendant(scope, top, t)
            });
            let down_in = down_target.is_some_and(|t| {
                crate::webidl::html::html_dialog::is_flat_tree_descendant(scope, top, t)
            });
            if !up_in && !down_in {
                let _ = call_method(scope, top, "hidePopover", &[]);
                dismissed_any = true;
                continue;
            }
            break;
        }
        if is_open_dialog_el(scope, top)
            && crate::webidl::html::html_dialog::dialog_effective_closedby(scope, top) == "any"
        {
            let mut target_strictly_inside =
                |t_opt: Option<Local<v8::Object>>, px: f64, py: f64| -> bool {
                    let Some(t) = t_opt else {
                        return point_inside_el_rect(scope, top, px, py);
                    };
                    if t.strict_equals(top.into()) {
                        return point_inside_el_rect(scope, top, px, py);
                    }
                    if crate::webidl::html::html_dialog::is_flat_tree_descendant(scope, top, t) {
                        return true;
                    }
                    point_inside_el_rect(scope, top, px, py)
                };
            if !target_strictly_inside(down_target, dx, dy)
                && !target_strictly_inside(up_target, ux, uy)
            {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                crate::webidl::html::html_dialog::dialog_request_close_impl(
                    scope, global, top, undef, None,
                );
                dismissed_any = true;
                // If cancel was defaultPrevented and dialog stayed open, stop looping.
                if is_open_dialog_el(scope, top) {
                    break;
                }
                continue;
            }
        }
        break;
    }
    rv.set_bool(dismissed_any);
});

pub fn install_interaction_handlers(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    priv_set_fn(
        scope,
        global,
        b"diting#g:dialogEscapeClose",
        "dialogEscapeClose",
        0,
        cb_dialog_escape_close,
    );
    priv_set_fn(
        scope,
        global,
        b"diting#g:handleCloseRequest",
        "handleCloseRequest",
        0,
        cb_dialog_escape_close,
    );
    priv_set_fn(
        scope,
        global,
        b"diting#g:lightDismissDown",
        "lightDismissDown",
        3,
        cb_light_dismiss_down,
    );
    priv_set_fn(
        scope,
        global,
        b"diting#g:lightDismissUp",
        "lightDismissUp",
        4,
        cb_light_dismiss_up,
    );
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
#[rustfmt::skip]
pub const DITING_FULL_BUILD: [(&str, &str); 30] = [
    ("130", "6723.116"), ("131", "6778.264"), ("132", "6834.159"), ("133", "6943.141"),
    ("134", "6998.165"), ("135", "7049.114"), ("136", "7103.113"), ("137", "7151.119"),
    ("138", "7204.183"), ("139", "7258.154"), ("140", "7339.207"), ("141", "7390.122"),
    ("142", "7444.175"), ("143", "7499.192"), ("144", "7559.133"), ("145", "7632.117"),
    ("146", "7680.165"), ("147", "7727.117"), ("148", "7778.178"), ("149", "7827.155"),
    ("150", "7871.124"), ("151", "7922.138"), ("152", "7977.82"), ("153", "8010.52"),
    ("154", "8037.92"), ("155", "8059.84"), ("156", "8078.73"), ("157", "8103.38"),
    ("158", "8127.2"), ("159", "8129.0"),
];

pub(crate) fn current_ua_string(scope: &mut v8::PinScope<'_, '_>) -> String {
    let global = scope.get_current_context().global(scope);
    priv_get(scope, global, b"diting#g:ua")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

pub(crate) fn ua_is_mobile(ua: &str) -> bool {
    ua.contains("Mobile")
        || ua.contains("iPhone")
        || (ua.contains("Android") && !ua.contains("Tablet"))
}

fn normalize_three_part_version(raw: &str) -> Option<String> {
    const ZERO: &str = "0";
    let mut parts = raw
        .split(['.', '_'])
        .take_while(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let major = parts.next()?;
    let minor = parts.next().unwrap_or(ZERO);
    let patch = parts.next().unwrap_or(ZERO);
    Some(format!("{major}.{minor}.{patch}"))
}

pub(crate) fn ua_android_version(ua: &str) -> Option<String> {
    let rest = ua.split("Android ").nth(1)?;
    let ver = rest
        .split([';', ')', ' '])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    normalize_three_part_version(ver)
}

pub(crate) fn ua_android_model(ua: &str) -> Option<String> {
    let start = ua.find('(')?;
    let end = ua[start + 1..].find(')')? + start + 1;
    let inner = &ua[start + 1..end];
    let mut after_android = false;
    for part in inner.split(';').map(str::trim) {
        if after_android {
            let model = part.split(" Build/").next().map(str::trim).unwrap_or("");
            if !model.is_empty() && model != "wv" && !model.eq_ignore_ascii_case("mobile") {
                return Some(model.to_string());
            }
        } else if part.starts_with("Android") {
            after_android = true;
        }
    }
    None
}

pub(crate) fn ua_ios_version(ua: &str) -> Option<String> {
    let rest = ua.split("OS ").nth(1)?;
    let ver = rest
        .split([' ', ';', ')'])
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    normalize_three_part_version(ver)
}

webidl_cb!(fn cb_platform_from_ua(scope, mut rv) {
    let ua = current_ua_string(scope);
    let out = if ua.contains("Windows") {
        "Win32"
    } else if ua.contains("iPad") {
        "iPad"
    } else if ua.contains("iPhone") {
        "iPhone"
    } else if ua.contains("Android") {
        "Linux armv8l"
    } else if ua.contains("Macintosh") || ua.contains("Mac OS X") {
        "MacIntel"
    } else {
        "Linux x86_64"
    };
    rv.set(v8_str(scope, out).into());
});

webidl_cb!(fn cb_uadata_platform_from_ua(scope, mut rv) {
    let ua = current_ua_string(scope);
    let out = if ua.contains("Windows") {
        "Windows"
    } else if ua.contains("iPhone") || ua.contains("iPad") {
        "iOS"
    } else if ua.contains("Android") {
        "Android"
    } else if ua.contains("Macintosh") || ua.contains("Mac OS X") {
        "macOS"
    } else {
        "Linux"
    };
    rv.set(v8_str(scope, out).into());
});

webidl_cb!(fn cb_chrome_major_from_ua(scope, mut rv) {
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
});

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

webidl_cb!(fn cb_brand_list(scope, args, mut rv) {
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
});

webidl_cb!(fn cb_nearest_build(scope, args, mut rv) {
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
});

pub fn install_ua_helpers(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let tbl = v8::Object::new(scope);
    for &(k, v) in &DITING_FULL_BUILD {
        set_prop_str(scope, tbl, k, v);
    }
    install_hidden_val(scope, global, "__DITING_FULL_BUILD", tbl.into());

    def_hidden_fn(scope, global, "__ditingBrandList", 1, cb_brand_list);
    if let Some(f) = make_native_fn(
        scope,
        cb_chrome_major_from_ua,
        "__ditingChromeMajorFromUA",
        0,
        None,
    ) {
        install_hidden_val(scope, global, "__ditingChromeMajorFromUA", f.into());
    }
    def_hidden_fn(scope, global, "__ditingNearestBuild", 1, cb_nearest_build);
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
    if let Some(m) = get_prop(scope, global, "Math")
        && let Some(m_obj) = as_obj(m)
        && let Some(r) = call_method(scope, m_obj, "random", &[])
        && let Some(n) = r.number_value(scope)
    {
        return n;
    }
    0.0
}

pub(crate) fn blob_caller_context(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (String, String) {
    let worker_origin = prop_obj(scope, global, "__ditingWinSlot")
        .and_then(|ws| get_prop(scope, ws, "self"))
        .filter(|s| s.is_object() && !s.strict_equals(global.into()))
        .and_then(as_obj)
        .and_then(|so| get_prop(scope, so, "origin"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    let (ctx_origin, ctx_part) =
        crate::webidl::worker::worker_core::context_partition_key(scope, global);
    if let Some(wo) = worker_origin {
        if wo == "null" && ctx_origin != "null" {
            return ("null".to_string(), "opaque:inline-worker".to_string());
        }
        return (wo, ctx_part);
    }
    let origin = if ctx_origin == "null" && ctx_part.starts_with("opaque:") {
        "null".to_string()
    } else if !ctx_origin.is_empty() && ctx_origin != "null" {
        ctx_origin
    } else {
        prop_obj(scope, global, "location")
            .and_then(|loc| get_prop(scope, loc, "origin"))
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty() && s != "null")
            .or_else(|| prop_str(scope, global, "origin").filter(|s| !s.is_empty() && s != "null"))
            .unwrap_or_else(|| "null".to_string())
    };
    (origin, ctx_part)
}

fn mint_blob_url<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    origin: &str,
) -> Local<'s, v8::String> {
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

const MAX_LOCAL_BLOB_OBJS: u32 = 512;

fn extract_blob_raw_bytes(
    scope: &mut v8::PinScope<'_, '_>,
    blob_obj: Local<'_, v8::Object>,
) -> Vec<u8> {
    get_prop(scope, blob_obj, "_bytes")
        .and_then(crate::webidl::core::v8_util::bytes_from_buffer_source)
        .unwrap_or_default()
}

webidl_cb!(fn cb_create_object_url(scope, global, args, mut rv) {
    if args.length() == 0 {
        throw_type_error(
            scope,
            "Failed to execute 'createObjectURL' on 'URL': 1 argument required, but only 0 present.",
        );
        return;
    }
    let blob_val = args.get(0);
    let (caller_origin, caller_part) = blob_caller_context(scope, global);
    if blob_val.is_object() && is_instance_of_global(scope, global, blob_val, "MediaSource") {
        let id = mint_blob_url(scope, global, &caller_origin);
        let ms_map = match prop_obj(scope, global, "__mediaSources") {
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
    let Some(blob_obj) = as_obj(blob_val) else {
        throw_type_error(
            scope,
            "Failed to execute 'createObjectURL' on 'URL': parameter 1 is not of type 'Blob'.",
        );
        return;
    };
    let is_blob = get_prop(scope, blob_obj, "text").is_some_and(|v| v.is_function());
    if !is_blob {
        throw_type_error(
            scope,
            "Failed to execute 'createObjectURL' on 'URL': parameter 1 is not of type 'Blob'.",
        );
        return;
    }

    let id = mint_blob_url(scope, global, &caller_origin);
    let id_rust = id.to_rust_string_lossy(scope);

    if let Some(objs) = prop_obj(scope, global, "__blobObjs") {
        let fifo = prop_arr(scope, global, "__blobFifo").unwrap_or_else(|| {
            let arr = v8::Array::new(scope, 0);
            install_hidden_val(scope, global, "__blobFifo", arr.into());
            arr
        });
        while fifo.length() >= MAX_LOCAL_BLOB_OBJS {
            let Some(evicted) = call_method(scope, fifo.into(), "shift", &[]) else {
                break;
            };
            if evicted.is_undefined() {
                break;
            }
            del_prop(scope, objs, evicted);
        }
        let len = fifo.length();
        fifo.set_index(scope, len, id.into());
        let _ = objs.set(scope, id.into(), blob_val);
    }

    let raw_bytes = extract_blob_raw_bytes(scope, blob_obj);
    let mime_rust = prop_str(scope, blob_obj, "type").unwrap_or_default();
    let owner_id = current_blob_owner_id(scope, global);
    crate::worker_bridge::blob_registry_insert_with_owner(
        scope,
        &id_rust,
        raw_bytes,
        &mime_rust,
        &caller_origin,
        &caller_part,
        &owner_id,
    );
    crate::webidl::security::csp_report::capture_blob_csp_for_url(scope, global, &id_rust);

    rv.set(id.into());
});

fn current_blob_owner_id(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    let wid_pk = crate::webidl::core::v8_util::priv_key(scope, "diting:worker_wid");
    if global.has_private(scope, wid_pk) == Some(true)
        && let Some(wid) = global
            .get_private(scope, wid_pk)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
        && !wid.is_empty()
    {
        return format!("worker:{wid}");
    }
    let inc = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
    if let Some(w) = inc.filter(|w| !w.strict_equals(global.into())) {
        let oid_pk = crate::webidl::core::v8_util::priv_key(scope, "diting:blob_owner_id");
        if w.has_private(scope, oid_pk) == Some(true)
            && let Some(existing) = w
                .get_private(scope, oid_pk)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        {
            return existing;
        }
        static IFRAME_BLOB_OWNER_SEQ: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(1);
        let id = format!(
            "iframe:{}",
            IFRAME_BLOB_OWNER_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let iv = v8_str(scope, &id);
        let _ = w.set_private(scope, oid_pk, iv.into());
        return id;
    }
    String::new()
}

pub(crate) fn revoke_blobs_for_window(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    let oid_pk = crate::webidl::core::v8_util::priv_key(scope, "diting:blob_owner_id");
    if win.has_private(scope, oid_pk) != Some(true) {
        return;
    }
    let Some(oid) = win
        .get_private(scope, oid_pk)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let revoked = crate::worker_bridge::blob_registry_remove_by_owner(scope, &oid);
    if !revoked.is_empty()
        && let Some(objs) = prop_obj(scope, global, "__blobObjs")
    {
        for u in &revoked {
            let uk = v8_str(scope, u);
            let _ = objs.delete(scope, uk.into());
        }
    }
}

webidl_cb!(fn cb_revoke_object_url(scope, global, args) {
    let url = args.get(0);
    let (caller_origin, caller_part) = blob_caller_context(scope, global);

    let mut allowed_local = true;
    if let Some(url_s) = url.to_string(scope) {
        let url_rust = url_s.to_rust_string_lossy(scope);
        if url_rust.contains('#') {
            allowed_local = false;
        }
        let url_orig = crate::worker_bridge::extract_blob_url_origin(&url_rust);
        if !crate::worker_bridge::blob_access_allowed(&url_orig, "", &caller_origin, "") {
            allowed_local = false;
        }
        if allowed_local {
            crate::worker_bridge::blob_registry_remove_for_context(
                scope,
                &url_rust,
                &caller_origin,
                &caller_part,
            );
        }
    }
    if allowed_local {
        if let Some(s) = get_prop(scope, global, "__blobObjs")
            && let Some(obj) = as_obj(s) {
                del_prop(scope, obj, url);
            }
        if let Some(s) = get_prop(scope, global, "__mediaSources")
            && let Some(obj) = as_obj(s) {
                del_prop(scope, obj, url);
            }
    }
});

fn fs_entry_url(scope: &mut v8::PinScope<'_, '_>, entry: Local<'_, v8::Object>) -> String {
    prop_str(scope, entry, "_fsUrl").unwrap_or_default()
}

webidl_cb!(fn cb_fs_entry_to_url(scope, args, mut rv) {
    let url = fs_entry_url(scope, args.this());
    rv.set(v8_str(scope, &url).into());
});

webidl_cb!(fn cb_fs_writer_fire_end(scope, args) {
    let Some(writer) = as_obj(args.data()) else {
        return;
    };
    if let Some(on_end) = get_prop(scope, writer, "onwriteend")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ev = v8::Object::new(scope);
        let t = v8_str(scope, "writeend");
        set_prop(scope, ev, "type", t.into());
        let _ = on_end.call(scope, writer.into(), &[ev.into()]);
    }
});

webidl_cb!(fn cb_fs_writer_write(scope, global, args) {
    let this = args.this();
    let url = prop_str(scope, this, "_fsUrl").unwrap_or_default();
    let blob_val = args.get(0);
    if !url.is_empty()
        && let Some(blob_obj) = as_obj(blob_val) {
            let (caller_origin, caller_part) = blob_caller_context(scope, global);
            if let Some(objs) = prop_obj(scope, global, "__blobObjs") {
                let uk = v8_str(scope, &url);
                let _ = objs.set(scope, uk.into(), blob_val);
            }
            let raw_bytes = extract_blob_raw_bytes(scope, blob_obj);
            let mime_rust = prop_str(scope, blob_obj, "type").unwrap_or_default();
            crate::worker_bridge::blob_registry_insert_for_context(
                scope,
                &url,
                raw_bytes,
                &mime_rust,
                &caller_origin,
                &caller_part,
            );
        }
    if let Some(cb) = make_native_fn(scope, cb_fs_writer_fire_end, "", 0, Some(this.into())) {
        let _ = crate::webidl::fetch::blob_form::call_global(
            scope,
            global,
            "queueMicrotask",
            &[cb.into()],
        );
    }
});

webidl_cb!(fn cb_fs_entry_create_writer(scope, args) {
    let this = args.this();
    let url = fs_entry_url(scope, this);
    let writer = v8::Object::new(scope);
    let uv = v8_str(scope, &url);
    set_prop(scope, writer, "_fsUrl", uv.into());
    if let Some(wf) = make_native_fn(scope, cb_fs_writer_write, "write", 1, None) {
        set_prop(scope, writer, "write", wf.into());
    }
    if let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) {
        let undef = v8::undefined(scope);
        let _ = cb.call(scope, undef.into(), &[writer.into()]);
    }
});

webidl_cb!(fn cb_fs_entry_remove(scope, global, args) {
    let url = fs_entry_url(scope, args.this());
    if !url.is_empty() {
        let (caller_origin, caller_part) = blob_caller_context(scope, global);
        crate::worker_bridge::blob_registry_remove_for_context(
            scope,
            &url,
            &caller_origin,
            &caller_part,
        );
        if let Some(objs) = prop_obj(scope, global, "__blobObjs") {
            let uk = v8_str(scope, &url);
            del_prop(scope, objs, uk.into());
        }
    }
    if let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) {
        let undef = v8::undefined(scope);
        let _ = cb.call(scope, undef.into(), &[]);
    }
});

webidl_cb!(fn cb_fs_get_file(scope, args) {
    let this = args.this();
    let base = prop_str(scope, this, "_fsBase").unwrap_or_default();
    let raw_name = args
        .get(0)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let name = raw_name.trim_start_matches('/');
    let url = format!("{base}/{name}");
    let entry = v8::Object::new(scope);
    let uv = v8_str(scope, &url);
    let nv = v8_str(scope, name);
    let fp = v8_str(scope, &format!("/{name}"));
    let tr = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, entry, "_fsUrl", uv.into());
    set_prop(scope, entry, "name", nv.into());
    set_prop(scope, entry, "fullPath", fp.into());
    set_prop(scope, entry, "isFile", tr.into());
    set_prop(scope, entry, "isDirectory", fl.into());
    if let Some(f) = make_native_fn(scope, cb_fs_entry_to_url, "toURL", 0, None) {
        set_prop(scope, entry, "toURL", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_fs_entry_create_writer, "createWriter", 1, None) {
        set_prop(scope, entry, "createWriter", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_fs_entry_remove, "remove", 1, None) {
        set_prop(scope, entry, "remove", f.into());
    }
    if let Ok(cb) = Local::<v8::Function>::try_from(args.get(2)) {
        let undef = v8::undefined(scope);
        let _ = cb.call(scope, undef.into(), &[entry.into()]);
    }
});

webidl_cb!(fn cb_webkit_request_fs(scope, global, args) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        3,
        "Window",
        "webkitRequestFileSystem",
    ) {
        return;
    }
    let kind = args.get(0).int32_value(scope).unwrap_or(0);
    let bucket = if kind == 1 { "persistent" } else { "temporary" };
    let (origin, _) = blob_caller_context(scope, global);
    let fs_base = format!("filesystem:{origin}/{bucket}");
    let root = v8::Object::new(scope);
    let bv = v8_str(scope, &fs_base);
    set_prop(scope, root, "_fsBase", bv.into());
    if let Some(gf) = make_native_fn(scope, cb_fs_get_file, "getFile", 2, None) {
        set_prop(scope, root, "getFile", gf.into());
    }
    let fs = v8::Object::new(scope);
    let fs_name = v8_str(scope, &format!("{origin}:{bucket}"));
    set_prop(scope, fs, "name", fs_name.into());
    set_prop(scope, fs, "root", root.into());
    if let Ok(cb) = Local::<v8::Function>::try_from(args.get(2)) {
        let undef = v8::undefined(scope);
        let _ = cb.call(scope, undef.into(), &[fs.into()]);
    }
});

pub fn install_blob_urls(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let null_v = v8::null(scope);
    set_prop(scope, global, "opener", null_v.into());

    if !prop_bool(scope, global, "__blobObjs") {
        let obj = v8::Object::new(scope);
        set_prop(scope, global, "__blobObjs", obj.into());
    }
    if let Some(url_v) = get_prop(scope, global, "URL")
        && let Some(url_obj) = as_obj(url_v)
    {
        if let Some(f) = make_native_fn(scope, cb_create_object_url, "createObjectURL", 1, None) {
            set_prop(scope, url_obj, "createObjectURL", f.into());
        }
        if let Some(f) = make_native_fn(scope, cb_revoke_object_url, "revokeObjectURL", 1, None) {
            set_prop(scope, url_obj, "revokeObjectURL", f.into());
        }
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_webkit_request_fs,
        "webkitRequestFileSystem",
        3,
        None,
    ) {
        set_prop(scope, global, "webkitRequestFileSystem", f.into());
    }
}
