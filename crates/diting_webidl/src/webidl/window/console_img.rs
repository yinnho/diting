//! Console argument preview formatter and ImageData/OffscreenCanvas/ImageBitmap.
//!
//! Replaces:
//! - `console_format.js`
//! - `image_bitmap.js`

use crate::webidl::core::v8_helpers::def_hidden_fn;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, priv_get, priv_get_fn, priv_set, prop_bool, prop_f64, prop_fn, prop_obj,
    prop_u32, webidl_cb,
};
use v8::{self, Local};

use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::define_method_on;
use crate::webidl::core::convert::{new_dom_exception, throw_dom_exception, throw_type_error};
use crate::webidl::core::value_families::is_instance_of_global;
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::{call_method, collect_iterable, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_peek, cb_fmt_val, cb_image_data_ctor, cb_offscreen_canvas_ctor, cb_oc_get_context,
    cb_oc_convert_to_blob, cb_oc_transfer_to_bitmap, cb_image_bitmap_ctor, cb_ib_close,
    cb_create_image_bitmap,
);

// ============================================================================
// 1. console_format.js
// ============================================================================

const FMT_DEPTH: i32 = 3;
const FMT_WIDTH: usize = 20;
const FMT_KEYS: usize = 15;
const FMT_MAX: i32 = 8192;

fn own_prop_desc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Value>,
    key: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let oc = prop_obj(scope, global, "Object")?;
    let res = call_method(scope, oc, "getOwnPropertyDescriptor", &[obj, key])?;
    as_obj(res)
}

enum PeekResult<'s> {
    Val(Local<'s, v8::Value>),
    Getter,
}

fn peek_value<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    key: Local<'_, v8::Value>,
) -> Option<PeekResult<'s>> {
    if let Some(d) = own_prop_desc(scope, global, val, key) {
        let vk = v8_str(scope, "value");
        if d.has(scope, vk.into()) == Some(true) {
            return d.get(scope, vk.into()).map(PeekResult::Val);
        }
        return Some(PeekResult::Getter);
    }
    let obj = val.to_object(scope)?;
    obj.get(scope, key).map(PeekResult::Val)
}

fn peek_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    key_name: &str,
) -> Option<String> {
    let k = v8_str(scope, key_name);
    match peek_value(scope, global, val, k.into())? {
        PeekResult::Val(v) if v.is_string() => {
            Some(v.to_string(scope)?.to_rust_string_lossy(scope))
        }
        _ => None,
    }
}

fn err_stack_safe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    native_stack_get: Option<Local<'_, v8::Value>>,
) -> Option<String> {
    let sk = v8_str(scope, "stack");
    let d = own_prop_desc(scope, global, val, sk.into())?;
    let vk = v8_str(scope, "value");
    if d.has(scope, vk.into()) == Some(true) {
        let v = d.get(scope, vk.into())?;
        if v.is_string() {
            return Some(v.to_string(scope)?.to_rust_string_lossy(scope));
        }
        return None;
    }
    let getter = get_prop(scope, d, "get")?;
    let nsg = native_stack_get?;
    if !getter.strict_equals(nsg) {
        return None;
    }
    // Check !Object.getOwnPropertyDescriptor(Error, "prepareStackTrace")
    if let Some(err_ctor) = get_prop(scope, global, "Error") {
        let pst = v8_str(scope, "prepareStackTrace");
        if own_prop_desc(scope, global, err_ctor, pst.into()).is_some() {
            return None;
        }
    }
    let gf = as_fn(getter)?;
    v8::tc_scope!(let tc, scope);
    let res = gf.call(tc, val, &[]);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    let v = res?;
    if v.is_string() {
        Some(v.to_string(tc)?.to_rust_string_lossy(tc))
    } else {
        None
    }
}

fn json_quote_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> String {
    if let Some(j) = prop_obj(scope, global, "JSON")
        && let Some(res) = call_method(scope, j, "stringify", &[val])
        && let Some(s) = res.to_string(scope)
    {
        return s.to_rust_string_lossy(scope);
    }
    let raw = val
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    format!("\"{raw}\"")
}

fn fmt_val_rec(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
    depth: i32,
    seen: Local<'_, v8::Object>,
    sentinel: Local<'_, v8::Value>,
    native_stack_get: Option<Local<'_, v8::Value>>,
) -> String {
    if v.is_null() {
        return "null".to_string();
    }
    if v.is_undefined() {
        return "undefined".to_string();
    }
    if v.is_string() {
        return if depth == 0 {
            v.to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default()
        } else {
            json_quote_str(scope, global, v)
        };
    }
    if v.is_number() || v.is_boolean() || v.is_big_int() || v.is_symbol() {
        if v.is_symbol() {
            if let Some(sc) = prop_fn(scope, global, "String") {
                let u = v8::undefined(scope);
                if let Some(r) = sc.call(scope, u.into(), &[v])
                    && let Some(s) = r.to_string(scope)
                {
                    return s.to_rust_string_lossy(scope);
                }
            }
            return "Symbol()".to_string();
        }
        return v
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
    }
    if v.is_function() {
        let name = as_obj(v)
            .and_then(|o| get_prop(scope, o, "name"))
            .filter(|x| x.boolean_value(scope))
            .and_then(|x| x.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        return if name.is_empty() {
            "[Function]".to_string()
        } else {
            format!("[Function: {name}]")
        };
    }

    let formatted: Option<String> = {
        v8::tc_scope!(let tc, scope);
        let res = fmt_obj_inner(tc, global, v, depth, seen, sentinel, native_stack_get);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            None
        } else {
            res
        }
    };
    formatted.unwrap_or_else(|| {
        v.to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "[object Object]".to_string())
    })
}

fn fmt_obj_inner(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'_, v8::Value>,
    depth: i32,
    seen: Local<'_, v8::Object>,
    sentinel: Local<'_, v8::Value>,
    native_stack_get: Option<Local<'_, v8::Value>>,
) -> Option<String> {
    // Error
    if is_instance_of_global(scope, global, v, "Error") {
        if let Some(st) = err_stack_safe(scope, global, v, native_stack_get)
            && !st.is_empty()
        {
            return Some(st);
        }
        let nm = peek_str(scope, global, v, "name").unwrap_or_else(|| "Error".to_string());
        let msg = peek_str(scope, global, v, "message").unwrap_or_default();
        return Some(if msg.is_empty() {
            nm
        } else {
            format!("{nm}: {msg}")
        });
    }

    // Element
    if is_instance_of_global(scope, global, v, "Element") {
        let tk = v8_str(scope, "tagName");
        let tag = match peek_value(scope, global, v, tk.into()) {
            Some(PeekResult::Val(x)) => x
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
                .unwrap_or_default(),
            _ => String::new(),
        };
        let mut s = format!("<{tag}");
        if let Some(eid) = peek_str(scope, global, v, "id")
            && !eid.is_empty()
        {
            s.push('#');
            s.push_str(&eid);
        }
        if let Some(ecl) = peek_str(scope, global, v, "className") {
            let cl = ecl.trim();
            if !cl.is_empty() {
                for tok in cl.split_whitespace() {
                    s.push('.');
                    s.push_str(tok);
                }
            }
        }
        s.push('>');
        return Some(s);
    }

    let seen_has = call_method(scope, seen, "has", &[v]).is_some_and(|x| x.boolean_value(scope));

    // Map
    if is_instance_of_global(scope, global, v, "Map") {
        if seen_has {
            return Some("[Circular]".to_string());
        }
        let obj = as_obj(v)?;
        let sz = prop_u32(scope, obj, "size").unwrap_or(0) as usize;
        if depth >= FMT_DEPTH {
            return Some(format!("Map({sz})"));
        }
        let _ = call_method(scope, seen, "add", &[v]);
        let mut items = Vec::new();
        if let Some(entries) = collect_iterable(scope, v) {
            for (n, pair_v) in entries.into_iter().enumerate() {
                if n >= FMT_WIDTH {
                    items.push(format!("\u{2026} +{} more", sz.saturating_sub(FMT_WIDTH)));
                    break;
                }
                if let Some(pair) = as_obj(pair_v) {
                    let k = pair
                        .get_index(scope, 0)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let val = pair
                        .get_index(scope, 1)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let fk = fmt_val_rec(
                        scope,
                        global,
                        k,
                        depth + 1,
                        seen,
                        sentinel,
                        native_stack_get,
                    );
                    let fv = fmt_val_rec(
                        scope,
                        global,
                        val,
                        depth + 1,
                        seen,
                        sentinel,
                        native_stack_get,
                    );
                    items.push(format!("{fk} => {fv}"));
                }
            }
        }
        let _ = call_method(scope, seen, "delete", &[v]);
        return Some(format!("Map({sz}) {{{}}}", items.join(", ")));
    }

    // Set
    if is_instance_of_global(scope, global, v, "Set") {
        if seen_has {
            return Some("[Circular]".to_string());
        }
        let obj = as_obj(v)?;
        let sz = prop_u32(scope, obj, "size").unwrap_or(0) as usize;
        if depth >= FMT_DEPTH {
            return Some(format!("Set({sz})"));
        }
        let _ = call_method(scope, seen, "add", &[v]);
        let mut items = Vec::new();
        if let Some(entries) = collect_iterable(scope, v) {
            for (n, elem) in entries.into_iter().enumerate() {
                if n >= FMT_WIDTH {
                    items.push(format!("\u{2026} +{} more", sz.saturating_sub(FMT_WIDTH)));
                    break;
                }
                items.push(fmt_val_rec(
                    scope,
                    global,
                    elem,
                    depth + 1,
                    seen,
                    sentinel,
                    native_stack_get,
                ));
            }
        }
        let _ = call_method(scope, seen, "delete", &[v]);
        return Some(format!("Set({sz}) {{{}}}", items.join(", ")));
    }

    // Array
    if v.is_array() {
        if seen_has {
            return Some("[Circular]".to_string());
        }
        let arr = as_arr(v)?;
        let len = arr.length() as usize;
        if depth >= FMT_DEPTH {
            return Some(format!("Array({len})"));
        }
        let _ = call_method(scope, seen, "add", &[v]);
        let take = len.min(FMT_WIDTH);
        let mut items = Vec::with_capacity(take + 1);
        for i in 0..take {
            let elem = arr
                .get_index(scope, i as u32)
                .unwrap_or_else(|| v8::undefined(scope).into());
            items.push(fmt_val_rec(
                scope,
                global,
                elem,
                depth + 1,
                seen,
                sentinel,
                native_stack_get,
            ));
        }
        if len > FMT_WIDTH {
            items.push(format!("\u{2026} +{} more", len - FMT_WIDTH));
        }
        let _ = call_method(scope, seen, "delete", &[v]);
        return Some(format!("[{}]", items.join(", ")));
    }

    // Plain object
    if seen_has {
        return Some("[Circular]".to_string());
    }
    let obj = as_obj(v)?;
    if depth >= FMT_DEPTH {
        let n = {
            v8::tc_scope!(let tc, scope);
            let k = obj.get_own_property_names(tc, v8::GetPropertyNamesArgs::default());
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                0
            } else {
                k.map(|a| a.length()).unwrap_or(0)
            }
        };
        return Some(format!("Object({n} keys)"));
    }
    let _ = call_method(scope, seen, "add", &[v]);
    let keys_opt = {
        v8::tc_scope!(let tc, scope);
        let k = obj.get_own_property_names(tc, v8::GetPropertyNamesArgs::default());
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            None
        } else {
            k
        }
    };
    let Some(keys) = keys_opt else {
        let _ = call_method(scope, seen, "delete", &[v]);
        return None;
    };
    let total = keys.length() as usize;
    let take = total.min(FMT_KEYS);
    let mut parts = Vec::with_capacity(take + 1);
    for i in 0..take {
        let Some(k) = keys.get_index(scope, i as u32) else {
            continue;
        };
        let ks = k
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let val_str = {
            v8::tc_scope!(let tc, scope);
            let pv = peek_value(tc, global, v, k);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                "[Getter threw]".to_string()
            } else {
                match pv {
                    Some(PeekResult::Getter) => "[Getter]".to_string(),
                    Some(PeekResult::Val(x)) => {
                        fmt_val_rec(tc, global, x, depth + 1, seen, sentinel, native_stack_get)
                    }
                    None => "undefined".to_string(),
                }
            }
        };
        parts.push(format!("{ks}: {val_str}"));
    }
    if total > FMT_KEYS {
        parts.push(format!("\u{2026} +{} more", total - FMT_KEYS));
    }
    let _ = call_method(scope, seen, "delete", &[v]);
    Some(format!("{{{}}}", parts.join(", ")))
}

webidl_cb!(fn cb_peek(scope, global, args, mut rv) {
    let sentinel = priv_get(scope, global, b"diting#s:fmt_sentinel")
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(res) = peek_value(scope, global, args.get(0), args.get(1)) {
        match res {
            PeekResult::Val(v) => rv.set(v),
            PeekResult::Getter => rv.set(sentinel),
        }
    }
});

webidl_cb!(fn cb_fmt_val(scope, global, args, mut rv) {
    let sentinel = priv_get(scope, global, b"diting#s:fmt_sentinel")
        .unwrap_or_else(|| v8::undefined(scope).into());
    let native_stack_get = priv_get(scope, global, b"diting#s:fmt_stack_get")
        .filter(|v| !v.is_undefined());
    let depth = args.get(1).int32_value(scope).unwrap_or(0);
    let seen = Local::<v8::Object>::try_from(args.get(2)).unwrap_or_else(|_| {
        prop_fn(scope, global, "WeakSet")
            .and_then(|c| c.new_instance(scope, &[]))
            .unwrap_or_else(|| v8::Object::new(scope))
    });
    let out = fmt_val_rec(
        scope,
        global,
        args.get(0),
        depth,
        seen,
        sentinel,
        native_stack_get,
    );
    rv.set(v8_str(scope, &out).into());
});

pub fn install_console_format(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let sym_desc = v8_str(scope, "getter");
    let sentinel = v8::Symbol::new(scope, Some(sym_desc));
    priv_set(scope, global, b"diting#s:fmt_sentinel", sentinel.into());

    let native_stack_get: Local<'_, v8::Value> = {
        v8::tc_scope!(let tc, scope);
        let g = prop_fn(tc, global, "Error")
            .and_then(|c| {
                let empty = v8_str(tc, "");
                c.new_instance(tc, &[empty.into()])
            })
            .and_then(|err| {
                let sk = v8_str(tc, "stack");
                own_prop_desc(tc, global, err.into(), sk.into())
            })
            .and_then(|d| get_prop(tc, d, "get"));
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            v8::undefined(tc).into()
        } else {
            g.unwrap_or_else(|| v8::undefined(tc).into())
        }
    };
    priv_set(scope, global, b"diting#s:fmt_stack_get", native_stack_get);

    let max_v = v8::Integer::new(scope, FMT_MAX);
    install_hidden_val(scope, global, "_FMT_MAX", max_v.into());
    def_hidden_fn(scope, global, "_peek", 2, cb_peek);
    def_hidden_fn(scope, global, "_fmtVal", 3, cb_fmt_val);
}

// ============================================================================
// 2. image_bitmap.js
// ============================================================================

use crate::webidl::fetch::fetch_helpers::encode_base64;

const MAX_IMAGE_DATA_BYTES: usize = 128 * 1024 * 1024;

webidl_cb!(fn cb_image_data_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'ImageData': Please use the 'new' operator.",
        );
        return;
    }
    if args.length() < 2 {
        throw_type_error(
            scope,
            "Failed to construct 'ImageData': 2 arguments required.",
        );
        return;
    }
    let this = args.this();
    let w_arg = args.get(0);
    let h_arg = args.get(1);
    const PRE: &str = "Failed to construct 'ImageData'";
    let enforce_ul = |sc: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>| -> Option<u32> {
        let n = crate::webidl::core::convert::unrestricted_double(sc, v, PRE)?;
        let t = n.trunc();
        if !n.is_finite() || t < 0.0 || t > u32::MAX as f64 {
            throw_type_error(
                sc,
                "Failed to construct 'ImageData': Value is outside the 'unsigned long' range.",
            );
            return None;
        }
        Some(t as u32)
    };
    let parse_color_space = |sc: &mut v8::PinScope<'_, '_>,
                             settings_v: Local<'_, v8::Value>|
     -> Option<String> {
        if settings_v.is_null_or_undefined() {
            return Some("srgb".to_string());
        }
        if !settings_v.is_object() && !settings_v.is_function() {
            throw_type_error(
                    sc,
                    "Failed to construct 'ImageData': The provided value is not of type 'ImageDataSettings'.",
                );
            return None;
        }
        let Some(so) = as_obj(settings_v) else {
            return Some("srgb".to_string());
        };
        let ck = v8_str(sc, "colorSpace");
        let cv = so.get(sc, ck.into())?;
        if cv.is_undefined() {
            return Some("srgb".to_string());
        }
        let cs = crate::webidl::core::convert::dom_string(sc, cv, PRE)?;
        if !matches!(cs.as_str(), "srgb" | "display-p3") {
            throw_type_error(
                    sc,
                    &format!(
                        "Failed to construct 'ImageData': Failed to read the 'colorSpace' property from 'ImageDataSettings': The provided value '{cs}' is not a valid enum value of type PredefinedColorSpace."
                    ),
                );
            return None;
        }
        Some(cs)
    };
    if w_arg.is_uint8_clamped_array() {
        let Some(sw) = enforce_ul(scope, h_arg) else {
            return;
        };
        let sh_opt = if args.length() >= 3 && !args.get(2).is_undefined() {
            let Some(h_in) = enforce_ul(scope, args.get(2)) else {
                return;
            };
            Some(h_in)
        } else {
            None
        };
        let settings_arg = if args.length() >= 4 {
            args.get(3)
        } else {
            v8::undefined(scope).into()
        };
        let Some(color_space) = parse_color_space(scope, settings_arg) else {
            return;
        };
        if sw == 0 {
            throw_dom_exception(
                scope,
                "Failed to construct 'ImageData': The source width is zero.",
                "IndexSizeError",
            );
            return;
        }
        let len = Local::<v8::ArrayBufferView>::try_from(w_arg)
            .map(|v| v.byte_length())
            .unwrap_or(0);
        if len == 0 || len % 4 != 0 {
            throw_dom_exception(
                scope,
                "Failed to construct 'ImageData': The input data length is not a nonzero multiple of 4.",
                "InvalidStateError",
            );
            return;
        }
        let pixels = len / 4;
        if pixels % (sw as usize) != 0 {
            throw_dom_exception(
                scope,
                "Failed to construct 'ImageData': The input data length is not a multiple of (4 * width).",
                "IndexSizeError",
            );
            return;
        }
        let calc_h = (pixels / (sw as usize)) as u32;
        let sh = if let Some(h_in) = sh_opt {
            if h_in != calc_h {
                throw_dom_exception(
                    scope,
                    "Failed to construct 'ImageData': The input data length is not equal to (4 * width * height).",
                    "IndexSizeError",
                );
                return;
            }
            h_in
        } else {
            calc_h
        };
        if let Some(is) =
            Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this))
        {
            let wv = v8::Integer::new_from_unsigned(scope, sw);
            let hv = v8::Integer::new_from_unsigned(scope, sh);
            let csv = v8_str(scope, &color_space);
            set_prop(scope, is, "width", wv.into());
            set_prop(scope, is, "height", hv.into());
            set_prop(scope, is, "data", w_arg);
            set_prop(scope, is, "colorSpace", csv.into());
        }
    } else {
        let (Some(sw), Some(sh)) = (enforce_ul(scope, w_arg), enforce_ul(scope, h_arg)) else {
            return;
        };
        let settings_arg = if args.length() >= 3 {
            args.get(2)
        } else {
            v8::undefined(scope).into()
        };
        let Some(color_space) = parse_color_space(scope, settings_arg) else {
            return;
        };
        if sw == 0 || sh == 0 {
            throw_dom_exception(
                scope,
                "Failed to construct 'ImageData': The source width or height is zero.",
                "IndexSizeError",
            );
            return;
        }
        let Some(byte_len) = (sw as usize)
            .checked_mul(sh as usize)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n <= MAX_IMAGE_DATA_BYTES)
        else {
            throw_dom_exception(
                scope,
                "Failed to construct 'ImageData': Requested ImageData size exceeds maximum.",
                "IndexSizeError",
            );
            return;
        };
        let ab = v8::ArrayBuffer::new(scope, byte_len);
        if let Some(is) =
            Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this))
        {
            let wv = v8::Integer::new_from_unsigned(scope, sw);
            let hv = v8::Integer::new_from_unsigned(scope, sh);
            let csv = v8_str(scope, &color_space);
            set_prop(scope, is, "width", wv.into());
            set_prop(scope, is, "height", hv.into());
            set_prop(scope, is, "colorSpace", csv.into());
            if let Some(arr) = v8::Uint8ClampedArray::new(scope, ab, 0, byte_len) {
                set_prop(scope, is, "data", arr.into());
            }
        }
    }
    rv.set(this.into());
});

webidl_cb!(fn cb_offscreen_canvas_ctor(scope, args, mut rv) {
    let this = args.this();
    set_prop(scope, this, "width", args.get(0));
    set_prop(scope, this, "height", args.get(1));
    rv.set(this.into());
});

webidl_cb!(fn cb_oc_get_context(scope, global, args, mut rv) {
    if let Some(f) = priv_get_fn(scope, global, b"diting#g:canvasGetContext")
    {
        let n = args.length();
        let mut argv = Vec::with_capacity(n as usize);
        for i in 0..n {
            argv.push(args.get(i));
        }
        if let Some(res) = f.call(scope, args.this().into(), &argv) {
            if args
                .get(0)
                .to_string(scope)
                .is_some_and(|s| s.to_rust_string_lossy(scope) == "2d")
                && let Some(ctx_obj) = as_obj(res)
                    && let Some(o2d_proto) =
                        prop_obj(scope, global, "OffscreenCanvasRenderingContext2D")
                            .and_then(|c| get_prop(scope, c, "prototype"))
                            .filter(|v| v.is_object())
                    {
                        let _ = ctx_obj.set_prototype(scope, o2d_proto);
                    }
            rv.set(res);
            return;
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_oc_convert_to_blob(scope, global, args, mut rv) {
    let opts_obj = (args.length() >= 1).then(|| as_obj(args.get(0))).flatten();
    let type_val = opts_obj
        .and_then(|o| get_prop(scope, o, "type"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let qual_val = opts_obj
        .and_then(|o| get_prop(scope, o, "quality"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let encoded = crate::webidl::canvas::canvas2d_elem::encode_canvas_bytes(
        scope,
        global,
        args.this(),
        type_val,
        qual_val,
    );
    let blob_val: Local<'_, v8::Value> = prop_fn(scope, global, "Blob")
        .and_then(|ctor| {
            if let Some(enc) = encoded {
                let (bytes, mime) = match enc {
                    crate::webidl::canvas::canvas2d_elem::EncodedCanvas::Jpeg(b) => {
                        (b, "image/jpeg")
                    }
                    crate::webidl::canvas::canvas2d_elem::EncodedCanvas::Png(b) => (b, "image/png"),
                };
                let u8a = crate::webidl::fetch::fetch_helpers::vec_to_u8_array(scope, &bytes);
                let parts = v8::Array::new_with_elements(scope, &[u8a.into()]);
                let bopts = v8::Object::new(scope);
                crate::webidl::core::v8_util::set_prop_str(scope, bopts, "type", mime);
                ctor.new_instance(scope, &[parts.into(), bopts.into()])
                    .map(Into::into)
            } else {
                let empty_s = v8_str(scope, "");
                let parts = v8::Array::new_with_elements(scope, &[empty_s.into()]);
                ctor.new_instance(scope, &[parts.into()]).map(Into::into)
            }
        })
        .unwrap_or_else(|| v8::Object::new(scope).into());
    if let Some(resolver) = v8::PromiseResolver::new(scope) {
        let _ = resolver.resolve(scope, blob_val);
        rv.set(resolver.get_promise(scope).into());
    }
});

webidl_cb!(fn cb_oc_transfer_to_bitmap(scope, mut rv) {
    rv.set(v8::Object::new(scope).into());
});

/// Allocate a raw `ImageBitmap` instance directly via its private native
/// allocator (zero JS constructor call, immune to `delete globalThis.ImageBitmap`).
pub(crate) fn alloc_image_bitmap_raw<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let proto = crate::dom_wrapper::get_priv_proto(scope, global, b"diting::imageBitmapProto")
        .or_else(|| {
            crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                .and_then(|tg| {
                    crate::dom_wrapper::get_priv_proto(scope, tg, b"diting::imageBitmapProto")
                })
        })
        .or_else(|| {
            prop_obj(scope, global, "ImageBitmap")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(as_obj)
        })?;
    crate::dom_wrapper::alloc_plain_instance(scope, proto)
}

webidl_cb!(fn cb_image_bitmap_ctor(scope, args) {
    if !args.is_construct_call() {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to construct 'ImageBitmap': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    crate::webidl::core::convert::throw_type_error(
        scope,
        "Failed to construct 'ImageBitmap': Illegal constructor",
    );
});

webidl_cb!(fn cb_ib_close(scope, args) {
    let this = args.this();
    crate::webidl::core::v8_util::set_priv_bool(
        scope,
        this,
        crate::webidl::worker::clone_helpers::PRIV_IB_DETACHED,
        true,
    );
    crate::webidl::core::v8_util::priv_delete(scope, this, b"diting#ib_rgba");
    if let Some(slot) =
        Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this))
    {
        let z = v8::Integer::new(scope, 0);
        set_prop(scope, slot, "width", z.into());
        set_prop(scope, slot, "height", z.into());
    }
});

fn ib_reject_with(
    scope: &mut v8::PinScope<'_, '_>,
    resolver: Local<'_, v8::PromiseResolver>,
    name: &str,
    msg: &str,
) {
    let exc = new_dom_exception(scope, msg, name);
    let _ = resolver.reject(scope, exc);
}

fn ib_mint_bitmap<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    w: f64,
    h: f64,
) -> Option<Local<'s, v8::Object>> {
    if w.is_nan() || w <= 0.0 || h.is_nan() || h <= 0.0 {
        return None;
    }
    let bmp = alloc_image_bitmap_raw(scope, global)?;
    if let Some(slot) = Some(crate::webidl::core::runtime_shims::ensure_lift_slot(
        scope, bmp,
    )) {
        let wv = v8::Number::new(scope, w);
        let hv = v8::Number::new(scope, h);
        set_prop(scope, slot, "width", wv.into());
        set_prop(scope, slot, "height", hv.into());
    }
    Some(bmp)
}

fn copy_canvas_rgba_to_bitmap(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    src_obj: Local<'_, v8::Object>,
    bmp: Local<'_, v8::Object>,
) {
    if let Some(existing) =
        crate::webidl::core::v8_util::priv_get(scope, src_obj, b"diting#ib_rgba")
            .filter(|v| v.is_uint8_array())
    {
        let bytes = crate::webidl::fetch::fetch_helpers::read_bytes_from_val(scope, existing);
        let u8a = crate::webidl::fetch::fetch_helpers::vec_to_u8_array(scope, &bytes);
        crate::webidl::core::v8_util::priv_set(scope, bmp, b"diting#ib_rgba", u8a.into());
        return;
    }
    let src_ab = if let Some(src_ctx) = prop_obj(scope, src_obj, "_ctx") {
        crate::webidl::canvas::canvas2d_raster::c2d_state(scope, global, src_ctx).and_then(
            |src_st| {
                get_prop(scope, src_st, "ab")
                    .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
            },
        )
    } else if let Some(gl_ctx) = prop_obj(scope, src_obj, "_glCtx") {
        crate::webidl::canvas::webgl_fb::webgl_framebuffer_bytes(scope, global, gl_ctx)
            .map(|(_, _, ab)| ab)
    } else {
        None
    };
    let Some(src_ab) = src_ab else {
        return;
    };
    let bytes: Vec<u8> = src_ab
        .get_backing_store()
        .iter()
        .map(std::cell::Cell::get)
        .collect();
    let u8a = crate::webidl::fetch::fetch_helpers::vec_to_u8_array(scope, &bytes);
    crate::webidl::core::v8_util::priv_set(scope, bmp, b"diting#ib_rgba", u8a.into());
}

fn ib_resolve_dims(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    resolver: Local<'_, v8::PromiseResolver>,
    w: f64,
    h: f64,
) {
    if let Some(bmp) = ib_mint_bitmap(scope, global, w, h) {
        let _ = resolver.resolve(scope, bmp.into());
    } else {
        ib_reject_with(
            scope,
            resolver,
            "InvalidStateError",
            "The source image could not be decoded",
        );
    }
}

webidl_cb!(fn cb_create_image_bitmap(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args_promise(
        scope,
        &mut rv,
        args.length(),
        1,
        "Window",
        "createImageBitmap",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let source = args.get(0);

    if let Some(src_obj) = as_obj(source)
        && let Some(ab_fn) = prop_fn(scope, src_obj, "arrayBuffer")
            && let Some(p_v) = ab_fn.call(scope, src_obj.into(), &[])
                && let Some(p_obj) = as_obj(p_v) {
                    let on_ok = v8::Function::builder(
                        |scope: &mut v8::PinScope<'_, '_>,
                         args: v8::FunctionCallbackArguments<'_>,
                         rv: v8::ReturnValue<'_>| {
                            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, mut rv| {
                                let global = scope.get_current_context().global(scope);
                                let buf_v = args.get(0);
                                let bytes: Vec<u8> =
                                    crate::webidl::core::v8_util::bytes_from_buffer_source(buf_v)
                                        .unwrap_or_default();
                                let b64 = encode_base64(&bytes);
                                let dims: Option<(f64, f64)> = {
                                    v8::tc_scope!(let tc, scope);
                                    let res = prop_obj(tc, global, "_OPS")
                                        .and_then(|ops| {
                                            let bv = v8_str(tc, &b64);
                                            call_method(tc, ops, "op_image_info", &[bv.into()])
                                        })
                                        .and_then(|v| {
                                            crate::webidl::core::v8_util::as_obj_or_parse_json(tc, v)
                                        })
                                        .and_then(|d| {
                                            let w = get_prop(tc, d, "width")?.number_value(tc)?;
                                            let h = get_prop(tc, d, "height")?.number_value(tc)?;
                                            Some((w, h))
                                        });
                                    if tc.has_caught() {
                                        diting_runtime::tc_reset_safe!(tc);
                                        None
                                    } else {
                                        res
                                    }
                                };
                                if let Some((w, h)) = dims
                                    && let Some(bmp) = ib_mint_bitmap(scope, global, w, h) {
                                        rv.set(bmp.into());
                                        return;
                                    }
                                let exc = new_dom_exception(
                                    scope,
                                    "The source image could not be decoded",
                                    "InvalidStateError",
                                );
                                scope.throw_exception(exc);
                            });
                        },
                    )
                    .build(scope);
                    let on_err = v8::Function::builder(
                        |scope: &mut v8::PinScope<'_, '_>,
                         args: v8::FunctionCallbackArguments<'_>,
                         rv: v8::ReturnValue<'_>| {
                            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, _args, _rv| {
                                let exc = new_dom_exception(
                                    scope,
                                    "The source image could not be decoded",
                                    "InvalidStateError",
                                );
                                scope.throw_exception(exc);
                            });
                        },
                    )
                    .build(scope);
                    if let (Some(on_ok), Some(on_err)) = (on_ok, on_err)
                        && let Some(chained) =
                            call_method(scope, p_obj, "then", &[on_ok.into(), on_err.into()])
                        {
                            rv.set(chained);
                            return;
                        }
                }

    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let promise = resolver.get_promise(scope);

    if let Some(src_obj) = as_obj(source) {
        // Live image-data sources
        if get_prop(scope, src_obj, "getContext").is_some_and(|v| v.is_function()) {
            let w = prop_f64(scope, src_obj, "width").unwrap_or(0.0);
            let h = prop_f64(scope, src_obj, "height").unwrap_or(0.0);
            if let Some(bmp) = ib_mint_bitmap(scope, global, w, h) {
                copy_canvas_rgba_to_bitmap(scope, global, src_obj, bmp);
                let _ = resolver.resolve(scope, bmp.into());
            } else {
                ib_reject_with(
                    scope,
                    resolver,
                    "InvalidStateError",
                    "The source image could not be decoded",
                );
            }
            rv.set(promise.into());
            return;
        }
        if get_prop(scope, src_obj, "close").is_some_and(|v| v.is_function())
            && get_prop(scope, src_obj, "width").is_some_and(|v| v.is_number())
        {
            let w = prop_f64(scope, src_obj, "width").unwrap_or(0.0);
            let h = prop_f64(scope, src_obj, "height").unwrap_or(0.0);
            if let Some(bmp) = ib_mint_bitmap(scope, global, w, h) {
                copy_canvas_rgba_to_bitmap(scope, global, src_obj, bmp);
                let _ = resolver.resolve(scope, bmp.into());
            } else {
                ib_reject_with(
                    scope,
                    resolver,
                    "InvalidStateError",
                    "The source image could not be decoded",
                );
            }
            rv.set(promise.into());
            return;
        }
        if prop_bool(scope, src_obj, "data")
            && get_prop(scope, src_obj, "width").is_some_and(|v| v.is_number())
        {
            let w = prop_f64(scope, src_obj, "width").unwrap_or(0.0);
            let h = prop_f64(scope, src_obj, "height").unwrap_or(0.0);
            if let Some(bmp) = ib_mint_bitmap(scope, global, w, h) {
                if let Some(data_v) = get_prop(scope, src_obj, "data") {
                    let bytes = crate::webidl::fetch::fetch_helpers::read_bytes_from_val(scope, data_v);
                    if !bytes.is_empty() {
                        let u8a = crate::webidl::fetch::fetch_helpers::vec_to_u8_array(scope, &bytes);
                        crate::webidl::core::v8_util::priv_set(scope, bmp, b"diting#ib_rgba", u8a.into());
                    }
                }
                let _ = resolver.resolve(scope, bmp.into());
            } else {
                ib_reject_with(
                    scope,
                    resolver,
                    "InvalidStateError",
                    "The source image could not be decoded",
                );
            }
            rv.set(promise.into());
            return;
        }
        if get_prop(scope, src_obj, "complete").is_some_and(|v| v.is_boolean())
            && get_prop(scope, src_obj, "naturalWidth").is_some_and(|v| v.is_number())
        {
            let nw = prop_f64(scope, src_obj, "naturalWidth").unwrap_or(0.0);
            let nh = prop_f64(scope, src_obj, "naturalHeight").unwrap_or(0.0);
            let w = if nw != 0.0 {
                nw
            } else {
                prop_f64(scope, src_obj, "width").unwrap_or(0.0)
            };
            let h = if nh != 0.0 {
                nh
            } else {
                prop_f64(scope, src_obj, "height").unwrap_or(0.0)
            };
            ib_resolve_dims(scope, global, resolver, w, h);
            rv.set(promise.into());
            return;
        }
    }

    ib_reject_with(
        scope,
        resolver,
        "TypeError",
        "The provided value is not of type (Blob or image data)",
    );
    rv.set(promise.into());
});

pub fn install_image_bitmap(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if get_prop(scope, global, "ImageData").is_none_or(|v| v.is_undefined())
        && let Some(ctor) = make_ctor(scope, cb_image_data_ctor, "ImageData", 2, None)
    {
        set_prop(scope, global, "ImageData", ctor.into());
    }
    if get_prop(scope, global, "OffscreenCanvas").is_none_or(|v| v.is_undefined())
        && let Some(ctor) = make_ctor(scope, cb_offscreen_canvas_ctor, "OffscreenCanvas", 2, None)
    {
        let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
        define_method_on(scope, proto, "getContext", cb_oc_get_context, 1, None);
        define_method_on(
            scope,
            proto,
            "convertToBlob",
            cb_oc_convert_to_blob,
            0,
            None,
        );
        define_method_on(
            scope,
            proto,
            "transferToImageBitmap",
            cb_oc_transfer_to_bitmap,
            0,
            None,
        );
        set_prop(scope, global, "OffscreenCanvas", ctor.into());
    }
    if get_prop(scope, global, "ImageBitmap").is_none_or(|v| v.is_undefined()) {
        if let Some(ctor) = make_ctor(scope, cb_image_bitmap_ctor, "ImageBitmap", 0, None) {
            let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
            define_method_on(scope, proto, "close", cb_ib_close, 0, None);
            crate::dom_wrapper::attach_plain_allocator(scope, proto);
            crate::dom_wrapper::store_priv_proto(scope, global, b"diting::imageBitmapProto", proto);
            set_prop(scope, global, "ImageBitmap", ctor.into());
        }
        if let Some(f) = make_native_fn(scope, cb_create_image_bitmap, "createImageBitmap", 1, None)
        {
            set_prop(scope, global, "createImageBitmap", f.into());
        }
    }
}
