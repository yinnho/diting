//! Phase D1k: Native `TextEncoder`, `TextDecoder`, `TextEncoderStream`, `TextDecoderStream`, `DecompressionStream`.
//!
//! Replaces: `text_codec.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::fetch_helpers_d1j::{read_bytes_from_val, vec_to_u8_array};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm};

pub(crate) fn text_codec_d1k_external_refs() -> [RawCb; 12] {
    [
        cb_te_ctor,
        cb_te_encoding,
        cb_te_encode,
        cb_te_encode_into,
        cb_td_ctor,
        cb_td_decode,
        cb_tes_ctor,
        cb_tds_ctor,
        cb_ds_ctor,
        cb_tes_transformer,
        cb_tds_transformer,
        cb_ds_transformer,
    ]
}

// =========================================================================
// Pure-Rust WHATWG UTF-8 encoder & maximal-subpart U+FFFD decoder
// =========================================================================

fn encode_utf8_from_utf16(u16s: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(u16s.len());
    let mut i = 0usize;
    while i < u16s.len() {
        let c = u16s[i] as u32;
        if c < 0x80 {
            out.push(c as u8);
        } else if c < 0x800 {
            out.push((0xC0 | (c >> 6)) as u8);
            out.push((0x80 | (c & 0x3F)) as u8);
        } else if !(0xD800..0xE000).contains(&c) {
            out.push((0xE0 | (c >> 12)) as u8);
            out.push((0x80 | ((c >> 6) & 0x3F)) as u8);
            out.push((0x80 | (c & 0x3F)) as u8);
        } else if c <= 0xDBFF
            && i + 1 < u16s.len()
            && (0xDC00..=0xDFFF).contains(&(u16s[i + 1] as u32))
        {
            let next = u16s[i + 1] as u32;
            let cp = 0x10000 + (((c & 0x3FF) << 10) | (next & 0x3FF));
            i += 1;
            out.push((0xF0 | (cp >> 18)) as u8);
            out.push((0x80 | ((cp >> 12) & 0x3F)) as u8);
            out.push((0x80 | ((cp >> 6) & 0x3F)) as u8);
            out.push((0x80 | (cp & 0x3F)) as u8);
        } else {
            out.extend_from_slice(&[0xEF, 0xBF, 0xBD]);
        }
        i += 1;
    }
    out
}

fn whatwg_utf8_decode_u16(bytes: &[u8], start: usize) -> Vec<u16> {
    let n = bytes.len();
    let mut i = start;
    let mut out = Vec::with_capacity(n.saturating_sub(start));
    while i < n {
        let c = bytes[i];
        i += 1;
        if c < 0x80 {
            out.push(c as u16);
            continue;
        }
        let (need, mut cp, mut lo, mut hi): (usize, u32, u8, u8) = match c {
            0xC2..=0xDF => (1, (c & 0x1F) as u32, 0x80, 0xBF),
            0xE0..=0xEF => (
                2,
                (c & 0x0F) as u32,
                if c == 0xE0 { 0xA0 } else { 0x80 },
                if c == 0xED { 0x9F } else { 0xBF },
            ),
            0xF0..=0xF4 => (
                3,
                (c & 0x07) as u32,
                if c == 0xF0 { 0x90 } else { 0x80 },
                if c == 0xF4 { 0x8F } else { 0xBF },
            ),
            _ => {
                out.push(0xFFFD);
                continue;
            }
        };
        let mut ok = true;
        for _ in 0..need {
            let b = if i < n { bytes[i] } else { 0 };
            if i >= n || b < lo || b > hi {
                ok = false;
                break;
            }
            lo = 0x80;
            hi = 0xBF;
            cp = (cp << 6) | ((b & 0x3F) as u32);
            i += 1;
        }
        if !ok {
            out.push(0xFFFD);
            continue;
        }
        if cp > 0xFFFF {
            let t = cp - 0x10000;
            out.push((0xD800 + (t >> 10)) as u16);
            out.push((0xDC00 + (t & 0x3FF)) as u16);
        } else {
            out.push(cp as u16);
        }
    }
    out
}

fn read_u16_units(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> Option<Vec<u16>> {
    let s = val.to_string(scope)?;
    let len = s.length();
    let mut buf = vec![0u16; len];
    if len > 0 {
        s.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    }
    Some(buf)
}

fn u16_to_v8_str<'s>(scope: &mut v8::PinScope<'s, '_>, units: &[u16]) -> Local<'s, v8::String> {
    v8::String::new_from_two_byte(scope, units, v8::NewStringType::Normal)
        .unwrap_or_else(|| v8_str(scope, ""))
}

use super::v8_util::read_slot_obj as read_wm;

// =========================================================================
// TextEncoder
// =========================================================================

fn read_lift_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if !this.is_object() {
        return None;
    }
    let wm = get_prop(scope, global, "__diting_liftSlots")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    wm_get(scope, wm, this).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn check_codec_brand<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Value>,
    expected: &str,
) -> Option<Local<'s, v8::Object>> {
    let slot = read_lift_slot(scope, global, this)?;
    let brand = get_prop(scope, slot, "_codecBrand")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))?;
    (brand == expected).then_some(slot)
}

unsafe extern "C" fn cb_te_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'TextEncoder': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if let Some(ds) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let bv = v8_str(scope, "TextEncoder");
        let ev = v8_str(scope, "utf-8");
        set_prop(scope, ds, "_codecBrand", bv.into());
        set_prop(scope, ds, "encoding", ev.into());
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_te_encoding(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let spec = args.data().to_rust_string_lossy(scope);
    let (iface, prop) = spec.split_once(':').unwrap_or(("TextEncoder", "encoding"));
    let Some(slot) = check_codec_brand(scope, global, args.this().into(), iface) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if let Some(v) = get_prop(scope, slot, prop) {
        rv.set(v);
    } else {
        rv.set(v8_str(scope, "utf-8").into());
    }
}

unsafe extern "C" fn cb_te_encode(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if check_codec_brand(scope, global, args.this().into(), "TextEncoder").is_none() {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let units = if args.length() == 0 || args.get(0).is_undefined() {
        Vec::new()
    } else {
        let Some(u) = read_u16_units(scope, args.get(0)) else {
            return;
        };
        u
    };
    let bytes = encode_utf8_from_utf16(&units);
    rv.set(vec_to_u8_array(scope, &bytes).into());
}

unsafe extern "C" fn cb_te_encode_into(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "TextEncoder",
        "encodeInto",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if check_codec_brand(scope, global, args.this().into(), "TextEncoder").is_none() {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let Some(units) = read_u16_units(scope, args.get(0)) else {
        return;
    };
    let Ok(dest) = Local::<v8::Uint8Array>::try_from(args.get(1)) else {
        throw_type_error(
            scope,
            "Failed to execute 'encodeInto' on 'TextEncoder': parameter 2 is not of type 'Uint8Array'.",
        );
        return;
    };
    let dest_off = dest.byte_offset();
    let dest_len = dest.byte_length();
    let detached = dest.buffer(scope).is_some_and(|ab| ab.was_detached());
    let cap = if detached { 0 } else { dest_len };

    let mut read_u16 = 0usize;
    let mut out_bytes = Vec::with_capacity(units.len().min(cap));
    let mut i = 0usize;
    while i < units.len() {
        let c = units[i] as u32;
        let mut tmp = [0u8; 4];
        let (u16_step, b_len) = if c < 0x80 {
            tmp[0] = c as u8;
            (1usize, 1usize)
        } else if c < 0x800 {
            tmp[0] = (0xC0 | (c >> 6)) as u8;
            tmp[1] = (0x80 | (c & 0x3F)) as u8;
            (1, 2)
        } else if !(0xD800..0xE000).contains(&c) {
            tmp[0] = (0xE0 | (c >> 12)) as u8;
            tmp[1] = (0x80 | ((c >> 6) & 0x3F)) as u8;
            tmp[2] = (0x80 | (c & 0x3F)) as u8;
            (1, 3)
        } else if c <= 0xDBFF
            && i + 1 < units.len()
            && (0xDC00..=0xDFFF).contains(&(units[i + 1] as u32))
        {
            let next = units[i + 1] as u32;
            let cp = 0x10000 + (((c & 0x3FF) << 10) | (next & 0x3FF));
            tmp[0] = (0xF0 | (cp >> 18)) as u8;
            tmp[1] = (0x80 | ((cp >> 12) & 0x3F)) as u8;
            tmp[2] = (0x80 | ((cp >> 6) & 0x3F)) as u8;
            tmp[3] = (0x80 | (cp & 0x3F)) as u8;
            (2, 4)
        } else {
            tmp[0] = 0xEF;
            tmp[1] = 0xBF;
            tmp[2] = 0xBD;
            (1, 3)
        };
        if out_bytes.len() + b_len > cap {
            break;
        }
        out_bytes.extend_from_slice(&tmp[..b_len]);
        read_u16 += u16_step;
        i += u16_step;
    }

    let written = out_bytes.len();
    if written > 0 {
        if let Some(ab) = dest.buffer(scope) {
            if !ab.was_detached() {
                let store = ab.get_backing_store();
                for (j, &b) in out_bytes.iter().enumerate() {
                    if let Some(cell) = store.get(dest_off + j) {
                        cell.set(b);
                    }
                }
            }
        } else if let Some(sab) = get_prop(scope, dest.into(), "buffer")
            .and_then(|v| Local::<v8::SharedArrayBuffer>::try_from(v).ok())
        {
            let store = sab.get_backing_store();
            for (j, &b) in out_bytes.iter().enumerate() {
                if let Some(cell) = store.get(dest_off + j) {
                    cell.set(b);
                }
            }
        }
    }
    let out = v8::Object::new(scope);
    let rv_n = v8::Number::new(scope, read_u16 as f64);
    let wv_n = v8::Number::new(scope, written as f64);
    set_prop(scope, out, "read", rv_n.into());
    set_prop(scope, out, "written", wv_n.into());
    rv.set(out.into());
}

// =========================================================================
// TextDecoder (WeakMap slot -> Array [pending Uint8Array, bomChecked bool])
// =========================================================================

unsafe extern "C" fn cb_td_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    const PRE: &str = "Failed to construct 'TextDecoder'";
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'TextDecoder': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let label = args.get(0);
    let name = if label.is_undefined() {
        "utf-8".to_string()
    } else {
        let Some(ls) = super::convert::dom_string(scope, label, PRE) else {
            return;
        };
        let lv = v8_str(scope, &ls);
        let resolved = get_prop(scope, global, "_OPS")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|ops| call_method(scope, ops, "op_encoding_for_label", &[lv.into()]))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope));
        match resolved {
            Some(n) if !n.is_empty() && n != "replacement" => n,
            _ => {
                let msg = v8_str(
                    scope,
                    &format!("{PRE}: The encoding label provided ('{ls}') is invalid."),
                );
                let err = v8::Exception::range_error(scope, msg);
                scope.throw_exception(err);
                return;
            }
        }
    };
    let opt_arg = args.get(1);
    let mut fatal = false;
    let mut ignore_bom = false;
    if !opt_arg.is_null_or_undefined() {
        if !opt_arg.is_object() && !opt_arg.is_function() {
            throw_type_error(
                scope,
                &format!("{PRE}: The provided value is not of type 'TextDecoderOptions'."),
            );
            return;
        }
        if let Ok(o) = Local::<v8::Object>::try_from(opt_arg) {
            let fk = v8_str(scope, "fatal");
            let Some(fv_raw) = o.get(scope, fk.into()) else {
                return;
            };
            if !fv_raw.is_undefined() {
                fatal = fv_raw.boolean_value(scope);
            }
            let ik = v8_str(scope, "ignoreBOM");
            let Some(iv_raw) = o.get(scope, ik.into()) else {
                return;
            };
            if !iv_raw.is_undefined() {
                ignore_bom = iv_raw.boolean_value(scope);
            }
        }
    }
    let this = args.this();
    if let Some(ds) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let bv = v8_str(scope, "TextDecoder");
        let nv = v8_str(scope, &name);
        let fv = v8::Boolean::new(scope, fatal);
        let ibv = v8::Boolean::new(scope, ignore_bom);
        set_prop(scope, ds, "_codecBrand", bv.into());
        set_prop(scope, ds, "encoding", nv.into());
        set_prop(scope, ds, "fatal", fv.into());
        set_prop(scope, ds, "ignoreBOM", ibv.into());
    }
    let _ = slot;
    rv.set(this.into());
}

unsafe extern "C" fn cb_td_decode(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(lift_slot) = check_codec_brand(scope, global, this.into(), "TextDecoder") else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let opt_v = args.get(1);
    let stream = if opt_v.is_null_or_undefined() {
        false
    } else if let Ok(o) = Local::<v8::Object>::try_from(opt_v) {
        let sk = v8_str(scope, "stream");
        let Some(sv) = o.get(scope, sk.into()) else {
            return;
        };
        sv.boolean_value(scope)
    } else {
        throw_type_error(
            scope,
            "Failed to execute 'decode' on 'TextDecoder': The provided value is not of type 'TextDecodeOptions'.",
        );
        return;
    };
    let input = args.get(0);
    let bytes = if input.is_undefined() {
        Vec::new()
    } else if input.is_array_buffer()
        || input.is_array_buffer_view()
        || input.is_shared_array_buffer()
    {
        read_bytes_from_val(scope, input)
    } else {
        throw_type_error(
            scope,
            "Failed to execute 'decode' on 'TextDecoder': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.",
        );
        return;
    };

    let wm_opt = read_wm(scope, global, slot);
    let st = wm_opt
        .and_then(|wm| wm_get(scope, wm, this.into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let has_active_stream = st
        .and_then(|s| s.get_index(scope, 1))
        .is_some_and(|v| v.boolean_value(scope));

    let encoding = get_prop(scope, lift_slot, "encoding")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "utf-8".to_string());
    let fatal = get_prop(scope, lift_slot, "fatal").is_some_and(|v| v.boolean_value(scope));
    let ignore_bom =
        get_prop(scope, lift_slot, "ignoreBOM").is_some_and(|v| v.boolean_value(scope));

    // Zero-allocation fast path for non-streaming, non-fatal UTF-8 when no
    // prior streaming state is active.
    if !stream && !has_active_stream && encoding == "utf-8" && !fatal {
        let off = if !ignore_bom
            && bytes.len() >= 3
            && bytes[0] == 0xEF
            && bytes[1] == 0xBB
            && bytes[2] == 0xBF
        {
            3
        } else {
            0
        };
        let units = whatwg_utf8_decode_u16(&bytes, off);
        rv.set(u16_to_v8_str(scope, &units).into());
        return;
    }

    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ev = v8_str(scope, &encoding);
    let bv = vec_to_u8_array(scope, &bytes);
    let fv = v8::Boolean::new(scope, fatal);
    let ibv = v8::Boolean::new(scope, ignore_bom);

    let (raw_opt, st_for_update) = if !stream && !has_active_stream {
        (
            call_method(
                scope,
                ops,
                "op_text_decode",
                &[ev.into(), bv.into(), fv.into(), ibv.into()],
            ),
            None,
        )
    } else {
        let (st_arr, dec_id) = if let Some(s) = st {
            let id = s
                .get_index(scope, 0)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(1);
            (Some(s), id)
        } else if let Some(wm) = wm_opt {
            let next_id = get_prop(scope, global, "__diting_tdSeq")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0)
                .wrapping_add(1)
                .max(1);
            let id_v = v8::Integer::new_from_unsigned(scope, next_id);
            set_prop(scope, global, "__diting_tdSeq", id_v.into());
            let s = v8::Array::new(scope, 2);
            let fl = v8::Boolean::new(scope, false);
            s.set_index(scope, 0, id_v.into());
            s.set_index(scope, 1, fl.into());
            wm_set(scope, wm, this.into(), s.into());
            (Some(s), next_id)
        } else {
            (None, 0)
        };
        let id_v = v8::Integer::new_from_unsigned(scope, dec_id);
        let sv = v8::Boolean::new(scope, stream);
        (
            call_method(
                scope,
                ops,
                "op_text_decoder_stream",
                &[
                    id_v.into(),
                    ev.into(),
                    bv.into(),
                    fv.into(),
                    ibv.into(),
                    sv.into(),
                ],
            ),
            st_arr,
        )
    };
    let Some(raw) = raw_opt else {
        return;
    };
    let rs = raw.to_rust_string_lossy(scope);
    let rsv = v8_str(scope, &rs);
    let Some(parsed) =
        v8::json::parse(scope, rsv).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ok = get_prop(scope, parsed, "ok").is_some_and(|v| v.boolean_value(scope));
    if let Some(s) = st_for_update {
        let act_v = v8::Boolean::new(scope, stream && ok);
        s.set_index(scope, 1, act_v.into());
    }
    if !ok {
        throw_type_error(
            scope,
            "Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid.",
        );
        return;
    }
    if let Some(val) = get_prop(scope, parsed, "v") {
        rv.set(val);
    }
}

// =========================================================================
// TextEncoderStream / TextDecoderStream / DecompressionStream
// =========================================================================

unsafe extern "C" fn cb_tes_transformer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let is_flush = ctx
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope));
    let Some(enc) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(pend_box) = ctx
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if is_flush {
        let Ok(ctrl) = Local::<v8::Object>::try_from(args.get(0)) else {
            return;
        };
        if let Some(pv) = pend_box.get_index(scope, 0) {
            if pv.boolean_value(scope) {
                if let Some(encoded) = call_method(scope, enc, "encode", &[pv]) {
                    let _ = call_method(scope, ctrl, "enqueue", &[encoded]);
                }
            }
        }
        return;
    }
    let Ok(ctrl) = Local::<v8::Object>::try_from(args.get(1)) else {
        return;
    };
    let mut units = pend_box
        .get_index(scope, 0)
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| read_u16_units(scope, v))
        .unwrap_or_default();
    let Some(chunk_units) = read_u16_units(scope, args.get(0)) else {
        return;
    };
    units.extend_from_slice(&chunk_units);
    let emp = v8_str(scope, "");
    pend_box.set_index(scope, 0, emp.into());
    if let Some(&last) = units.last() {
        if (0xD800..0xDC00).contains(&last) {
            let p_str = u16_to_v8_str(scope, &[last]);
            pend_box.set_index(scope, 0, p_str.into());
            units.pop();
        }
    }
    if !units.is_empty() {
        let s = u16_to_v8_str(scope, &units);
        if let Some(encoded) = call_method(scope, enc, "encode", &[s.into()]) {
            let _ = call_method(scope, ctrl, "enqueue", &[encoded]);
        }
    }
}

unsafe extern "C" fn cb_tes_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'TextEncoderStream': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let (Some(te_ctor), Some(ts_ctor)) = (
        get_prop(scope, global, "TextEncoder")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        get_prop(scope, global, "TransformStream")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(enc) = te_ctor.new_instance(scope, &[]) else {
        return;
    };
    let pend_box = v8::Array::new(scope, 1);
    let emp = v8_str(scope, "");
    pend_box.set_index(scope, 0, emp.into());

    let t_ctx = v8::Array::new(scope, 3);
    let fv = v8::Boolean::new(scope, false);
    t_ctx.set_index(scope, 0, fv.into());
    t_ctx.set_index(scope, 1, enc.into());
    t_ctx.set_index(scope, 2, pend_box.into());

    let f_ctx = v8::Array::new(scope, 3);
    let tv = v8::Boolean::new(scope, true);
    f_ctx.set_index(scope, 0, tv.into());
    f_ctx.set_index(scope, 1, enc.into());
    f_ctx.set_index(scope, 2, pend_box.into());

    let transformer = v8::Object::new(scope);
    let tf = mk_fn(scope, cb_tes_transformer, "transform", 2, t_ctx.into());
    let ff = mk_fn(scope, cb_tes_transformer, "flush", 1, f_ctx.into());
    set_prop(scope, transformer, "transform", tf.into());
    set_prop(scope, transformer, "flush", ff.into());

    let Some(ts) = ts_ctor.new_instance(scope, &[transformer.into()]) else {
        return;
    };
    let this = args.this();
    if let Some(es) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let bv = v8_str(scope, "TextEncoderStream");
        let ev = v8_str(scope, "utf-8");
        set_prop(scope, es, "_codecBrand", bv.into());
        set_prop(scope, es, "encoding", ev.into());
        if let Some(r) = get_prop(scope, ts, "readable") {
            set_prop(scope, es, "readable", r);
        }
        if let Some(w) = get_prop(scope, ts, "writable") {
            set_prop(scope, es, "writable", w);
        }
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_tds_transformer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let is_flush = ctx
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope));
    let Some(dec) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if is_flush {
        let Ok(ctrl) = Local::<v8::Object>::try_from(args.get(0)) else {
            return;
        };
        if let Some(out) = call_method(scope, dec, "decode", &[]) {
            if out.boolean_value(scope) {
                let _ = call_method(scope, ctrl, "enqueue", &[out]);
            }
        }
    } else {
        let Ok(ctrl) = Local::<v8::Object>::try_from(args.get(1)) else {
            return;
        };
        let opts = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        set_prop(scope, opts, "stream", tv.into());
        if let Some(out) = call_method(scope, dec, "decode", &[args.get(0), opts.into()]) {
            if out.boolean_value(scope) {
                let _ = call_method(scope, ctrl, "enqueue", &[out]);
            }
        }
    }
}

unsafe extern "C" fn cb_tds_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'TextDecoderStream': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let (Some(td_ctor), Some(ts_ctor)) = (
        get_prop(scope, global, "TextDecoder")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        get_prop(scope, global, "TransformStream")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(dec) = td_ctor.new_instance(scope, &[args.get(0), args.get(1)]) else {
        return;
    };
    let t_ctx = v8::Array::new(scope, 2);
    let fv = v8::Boolean::new(scope, false);
    t_ctx.set_index(scope, 0, fv.into());
    t_ctx.set_index(scope, 1, dec.into());

    let f_ctx = v8::Array::new(scope, 2);
    let tv = v8::Boolean::new(scope, true);
    f_ctx.set_index(scope, 0, tv.into());
    f_ctx.set_index(scope, 1, dec.into());

    let transformer = v8::Object::new(scope);
    let tf = mk_fn(scope, cb_tds_transformer, "transform", 2, t_ctx.into());
    let ff = mk_fn(scope, cb_tds_transformer, "flush", 1, f_ctx.into());
    set_prop(scope, transformer, "transform", tf.into());
    set_prop(scope, transformer, "flush", ff.into());

    let Some(ts) = ts_ctor.new_instance(scope, &[transformer.into()]) else {
        return;
    };
    let this = args.this();
    if let Some(ds2) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let bv = v8_str(scope, "TextDecoderStream");
        set_prop(scope, ds2, "_codecBrand", bv.into());
        for (src, k) in [
            (ts, "readable"),
            (ts, "writable"),
            (dec, "encoding"),
            (dec, "fatal"),
            (dec, "ignoreBOM"),
        ] {
            if let Some(v) = get_prop(scope, src, k) {
                set_prop(scope, ds2, k, v);
            }
        }
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_ds_transformer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let is_flush = ctx
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope));
    let Some(codec_id) = ctx.get_index(scope, 1) else {
        return;
    };
    let is_compress = ctx
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    let (ctrl, b64_in) = if !is_flush {
        let chunk = args.get(0);
        let is_shared_view = Local::<v8::ArrayBufferView>::try_from(chunk)
            .ok()
            .and_then(|v| v.buffer(scope))
            .is_some_and(|b| b.is_shared_array_buffer());
        if !(chunk.is_array_buffer() || (chunk.is_array_buffer_view() && !is_shared_view)) {
            throw_type_error(
                scope,
                "The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.",
            );
            return;
        }
        let Ok(ctrl) = Local::<v8::Object>::try_from(args.get(1)) else {
            return;
        };
        let bytes = read_bytes_from_val(scope, chunk);
        let b64: Local<v8::Value> = if bytes.is_empty() {
            v8_str(scope, "").into()
        } else {
            let u8a = vec_to_u8_array(scope, &bytes);
            match call_global(scope, global, "_bytesToBase64", &[u8a.into()]) {
                Some(v) => v,
                None => return,
            }
        };
        (ctrl, b64)
    } else {
        let Ok(ctrl) = Local::<v8::Object>::try_from(args.get(0)) else {
            return;
        };
        (ctrl, v8_str(scope, "").into())
    };

    let fin_v = v8::Boolean::new(scope, is_flush);
    let Some(res_v) = call_method(
        scope,
        ops,
        "op_codec_step",
        &[codec_id, b64_in, fin_v.into()],
    ) else {
        return;
    };
    let res_s = res_v.to_rust_string_lossy(scope);
    if let Some(payload) = res_s.strip_prefix("ok:") {
        if !payload.is_empty() {
            let pv = v8_str(scope, payload);
            if let Some(decoded) = call_global(scope, global, "_base64ToUint8Array", &[pv.into()]) {
                let _ = call_method(scope, ctrl, "enqueue", &[decoded]);
            }
        }
    } else if let Some(payload) = res_s.strip_prefix("ea:") {
        if !payload.is_empty() {
            let pv = v8_str(scope, payload);
            if let Some(decoded) = call_global(scope, global, "_base64ToUint8Array", &[pv.into()]) {
                let _ = call_method(scope, ctrl, "enqueue", &[decoded]);
            }
        }
        throw_type_error(scope, "Junk found after end of compressed data.");
    } else if is_compress {
        throw_type_error(scope, "The input cannot be compressed.");
    } else {
        throw_type_error(scope, "The input cannot be fully decompressed.");
    }
}

unsafe extern "C" fn cb_ds_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let is_compress = args.data().boolean_value(scope);
    let iface = if is_compress {
        "CompressionStream"
    } else {
        "DecompressionStream"
    };
    if !args.is_construct_call() {
        let msg = format!(
            "Failed to construct '{iface}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."
        );
        throw_type_error(scope, &msg);
        return;
    }
    if args.length() < 1 {
        let msg =
            format!("Failed to construct '{iface}': 1 argument required, but only 0 present.");
        throw_type_error(scope, &msg);
        return;
    }
    let Some(fmt_v) = args.get(0).to_string(scope) else {
        return;
    };
    let fmt = fmt_v.to_rust_string_lossy(scope);
    if !matches!(fmt.as_str(), "gzip" | "deflate" | "deflate-raw" | "brotli") {
        let msg = format!(
            "Failed to construct '{iface}': The provided value '{fmt}' is not a valid enum value of type CompressionFormat."
        );
        throw_type_error(scope, &msg);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let is_c_v = v8::Boolean::new(scope, is_compress);
    let codec_id = call_method(
        scope,
        ops,
        "op_codec_create",
        &[is_c_v.into(), fmt_v.into()],
    )
    .and_then(|v| v.uint32_value(scope))
    .unwrap_or(0);
    if codec_id == 0 {
        throw_type_error(scope, "Failed to allocate compression codec.");
        return;
    }
    let Some(ts_ctor) = get_prop(scope, global, "TransformStream")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let id_v = v8::Integer::new_from_unsigned(scope, codec_id);

    let t_ctx = v8::Array::new(scope, 3);
    let fv = v8::Boolean::new(scope, false);
    t_ctx.set_index(scope, 0, fv.into());
    t_ctx.set_index(scope, 1, id_v.into());
    t_ctx.set_index(scope, 2, is_c_v.into());

    let f_ctx = v8::Array::new(scope, 3);
    let tv = v8::Boolean::new(scope, true);
    f_ctx.set_index(scope, 0, tv.into());
    f_ctx.set_index(scope, 1, id_v.into());
    f_ctx.set_index(scope, 2, is_c_v.into());

    let transformer = v8::Object::new(scope);
    let tf = mk_fn(scope, cb_ds_transformer, "transform", 2, t_ctx.into());
    let ff = mk_fn(scope, cb_ds_transformer, "flush", 1, f_ctx.into());
    set_prop(scope, transformer, "transform", tf.into());
    set_prop(scope, transformer, "flush", ff.into());

    let Some(ts) = ts_ctor.new_instance(scope, &[transformer.into()]) else {
        return;
    };
    let this = args.this();
    if let Some(ds) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(r) = get_prop(scope, ts, "readable") {
            set_prop(scope, ds, "readable", r);
        }
        if let Some(w) = get_prop(scope, ts, "writable") {
            set_prop(scope, ds, "writable", w);
        }
    }
    rv.set(this.into());
}

pub fn install_text_codec(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let lock_proto =
        |scope: &mut v8::PinScope<'_, '_>, ctor: Local<v8::Function>, proto: Local<v8::Object>| {
            let pk = v8_str(scope, "prototype");
            let _ = ctor.define_own_property(
                scope,
                pk.into(),
                proto.into(),
                v8::PropertyAttribute::READ_ONLY
                    | v8::PropertyAttribute::DONT_ENUM
                    | v8::PropertyAttribute::DONT_DELETE,
            );
        };

    if get_prop(scope, global, "TextEncoder").is_none_or(|v| v.is_undefined()) {
        let ctor = mk_ctor(scope, cb_te_ctor, "TextEncoder", 0, undef);
        let proto = get_prop(scope, ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        let te_enc_tag = v8_str(scope, "TextEncoder:encoding");
        def_acc_data(
            scope,
            proto,
            "encoding",
            cb_te_encoding,
            None,
            Some(te_enc_tag.into()),
        );
        let f_enc = make_native_fn(scope, cb_te_encode, "encode", 1, None).unwrap();
        let f_into = make_native_fn(scope, cb_te_encode_into, "encodeInto", 2, None).unwrap();
        set_prop(scope, proto, "encode", f_enc.into());
        set_prop(scope, proto, "encodeInto", f_into.into());
        super::finalize_ladders::mark_self_arity(
            scope,
            f_into,
            "TextEncoder",
            "encodeInto",
            2,
            false,
        );
        lock_proto(scope, ctor, proto);
        set_prop(scope, global, "TextEncoder", ctor.into());
    }

    if get_prop(scope, global, "TextDecoder").is_none_or(|v| v.is_undefined()) {
        let wm = new_wm(scope, global).unwrap();
        let slot = alloc_patch_slot(scope, global, wm.into());
        let sv: Local<v8::Value> = v8::Integer::new(scope, slot).into();
        let ctor = mk_ctor(scope, cb_td_ctor, "TextDecoder", 2, sv);
        let proto = get_prop(scope, ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        for prop in ["encoding", "fatal", "ignoreBOM"] {
            let tag = v8_str(scope, &format!("TextDecoder:{prop}"));
            def_acc_data(scope, proto, prop, cb_te_encoding, None, Some(tag.into()));
        }
        let f_dec = mk_fn(scope, cb_td_decode, "decode", 2, sv);
        set_prop(scope, proto, "decode", f_dec.into());
        lock_proto(scope, ctor, proto);
        set_prop(scope, global, "TextDecoder", ctor.into());
    }

    if get_prop(scope, global, "TextEncoderStream").is_none_or(|v| v.is_undefined()) {
        let tes = mk_ctor(scope, cb_tes_ctor, "TextEncoderStream", 0, undef);
        let tes_p = get_prop(scope, tes.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        let tes_enc_tag = v8_str(scope, "TextEncoderStream:encoding");
        def_acc_data(
            scope,
            tes_p,
            "encoding",
            cb_te_encoding,
            None,
            Some(tes_enc_tag.into()),
        );
        lock_proto(scope, tes, tes_p);
        set_prop(scope, global, "TextEncoderStream", tes.into());

        let tds = mk_ctor(scope, cb_tds_ctor, "TextDecoderStream", 2, undef);
        let tds_p = get_prop(scope, tds.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        for prop in ["encoding", "fatal", "ignoreBOM"] {
            let tag = v8_str(scope, &format!("TextDecoderStream:{prop}"));
            def_acc_data(scope, tds_p, prop, cb_te_encoding, None, Some(tag.into()));
        }
        lock_proto(scope, tds, tds_p);
        set_prop(scope, global, "TextDecoderStream", tds.into());

        let fv = v8::Boolean::new(scope, false);
        let ds = mk_ctor(scope, cb_ds_ctor, "DecompressionStream", 1, fv.into());
        let tv = v8::Boolean::new(scope, true);
        let cs = mk_ctor(scope, cb_ds_ctor, "CompressionStream", 1, tv.into());
        for (ctor, name) in [(ds, "DecompressionStream"), (cs, "CompressionStream")] {
            if let Some(proto) = get_prop(scope, ctor.into(), "prototype")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let pk = v8_str(scope, "prototype");
                let _ = ctor.define_own_property(
                    scope,
                    pk.into(),
                    proto.into(),
                    v8::PropertyAttribute::READ_ONLY
                        | v8::PropertyAttribute::DONT_ENUM
                        | v8::PropertyAttribute::DONT_DELETE,
                );
            }
            set_prop(scope, global, name, ctor.into());
        }
    }
}
