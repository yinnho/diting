//! Native `TextEncoder`, `TextDecoder`, `TextEncoderStream`, `TextDecoderStream`, `DecompressionStream`.
//!
//! Replaces: `text_codec.js`

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::priv_get_u32;
use v8::{self, Local};

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::fetch::fetch_helpers::{read_bytes_from_val, vec_to_u8_array};
use crate::webidl::finalize::finalize_window::make_native_fn;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_te_ctor, cb_te_encoding, cb_te_encode, cb_te_encode_into, cb_td_ctor, cb_td_decode,
    cb_tes_ctor, cb_tds_ctor, cb_ds_ctor, cb_tes_transformer, cb_tds_transformer,
    cb_ds_transformer,
);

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

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_obj, idx_u32, priv_get, priv_get_obj, priv_set,
    prop_bool, prop_fn, prop_obj, prop_str, prop_str_lossy, set_prop_bool, set_prop_str, webidl_cb,
};

const PRIV_TEXT_DECODER: &[u8] = b"diting#text_decoder";

// =========================================================================
// TextEncoder
// =========================================================================

fn read_lift_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    as_obj(this)
        .and_then(|o| priv_get_obj(scope, o, crate::webidl::core::runtime_shims::PRIV_LIFT_SLOT))
}

fn check_codec_brand<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Value>,
    expected: &str,
) -> Option<Local<'s, v8::Object>> {
    let slot = read_lift_slot(scope, global, this)?;
    let brand = prop_str(scope, slot, "_codecBrand")?;
    (brand == expected).then_some(slot)
}

webidl_cb!(fn cb_te_ctor(scope, args, mut rv) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'TextEncoder': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let this = args.this();
    let ds = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this);
    let bv = v8_str(scope, "TextEncoder");
    let ev = v8_str(scope, "utf-8");
    set_prop(scope, ds, "_codecBrand", bv.into());
    set_prop(scope, ds, "encoding", ev.into());
    rv.set(this.into());
});

webidl_cb!(fn cb_te_encoding(scope, global, args, mut rv) {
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
});

webidl_cb!(fn cb_te_encode(scope, global, args, mut rv) -> Option<()> {
    if check_codec_brand(scope, global, args.this().into(), "TextEncoder").is_none() {
        throw_type_error(scope, "Illegal invocation");
        return None;
    }
    let units = if args.length() == 0 || args.get(0).is_undefined() {
        Vec::new()
    } else {
        let u = read_u16_units(scope, args.get(0))?;
        u
    };
    let bytes = encode_utf8_from_utf16(&units);
    rv.set(vec_to_u8_array(scope, &bytes).into());
});

webidl_cb!(fn cb_te_encode_into(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "TextEncoder",
        "encodeInto",
    ) {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    if check_codec_brand(scope, global, args.this().into(), "TextEncoder").is_none() {
        throw_type_error(scope, "Illegal invocation");
        return None;
    }
    let units = read_u16_units(scope, args.get(0))?;
    let Ok(dest) = Local::<v8::Uint8Array>::try_from(args.get(1)) else {
        throw_type_error(
            scope,
            "Failed to execute 'encodeInto' on 'TextEncoder': parameter 2 is not of type 'Uint8Array'.",
        );
        return None;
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
});

// =========================================================================
// TextDecoder (Private slot -> Array [decoder_id, active bool])
// =========================================================================

webidl_cb!(fn cb_td_ctor(scope, args, mut rv) -> Option<()> {
    const PRE: &str = "Failed to construct 'TextDecoder'";
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'TextDecoder': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let label = args.get(0);
    let name = if label.is_undefined() {
        "utf-8".to_string()
    } else {
        let ls = crate::webidl::core::convert::dom_string(scope, label, PRE)?;
        let lv = v8_str(scope, &ls);
        let resolved = prop_obj(scope, global, "_OPS")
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
                return None;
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
            return None;
        }
        if let Some(o) = as_obj(opt_arg) {
            let fk = v8_str(scope, "fatal");
            let fv_raw = o.get(scope, fk.into())?;
            if !fv_raw.is_undefined() {
                fatal = fv_raw.boolean_value(scope);
            }
            let ik = v8_str(scope, "ignoreBOM");
            let iv_raw = o.get(scope, ik.into())?;
            if !iv_raw.is_undefined() {
                ignore_bom = iv_raw.boolean_value(scope);
            }
        }
    }
    let this = args.this();
    if let Some(ds) =
        Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this))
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
    rv.set(this.into());
});

webidl_cb!(fn cb_td_decode(scope, args, mut rv) -> Option<()> {
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(lift_slot) = check_codec_brand(scope, global, this.into(), "TextDecoder") else {
        throw_type_error(scope, "Illegal invocation");
        return None;
    };
    let opt_v = args.get(1);
    let stream = if opt_v.is_null_or_undefined() {
        false
    } else if let Some(o) = as_obj(opt_v) {
        let sk = v8_str(scope, "stream");
        let sv = o.get(scope, sk.into())?;
        sv.boolean_value(scope)
    } else {
        throw_type_error(
            scope,
            "Failed to execute 'decode' on 'TextDecoder': The provided value is not of type 'TextDecodeOptions'.",
        );
        return None;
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
        return None;
    };

    let st = priv_get(scope, this, PRIV_TEXT_DECODER).and_then(as_arr);
    let has_active_stream = st
        .and_then(|s| s.get_index(scope, 1))
        .is_some_and(|v| v.boolean_value(scope));

    let encoding =
        prop_str_lossy(scope, lift_slot, "encoding").unwrap_or_else(|| "utf-8".to_string());
    let fatal = prop_bool(scope, lift_slot, "fatal");
    let ignore_bom = prop_bool(scope, lift_slot, "ignoreBOM");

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
        return None;
    }

    let ops = prop_obj(scope, global, "_OPS")?;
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
            let id = idx_u32(scope, s, 0).unwrap_or(1);
            (Some(s), id)
        } else {
            let next_id = priv_get_u32(scope, global, b"diting#g:tdSeq")
                .unwrap_or(0)
                .wrapping_add(1)
                .max(1);
            let id_v = v8::Integer::new_from_unsigned(scope, next_id);
            priv_set(scope, global, b"diting#g:tdSeq", id_v.into());
            let s = v8::Array::new(scope, 2);
            let fl = v8::Boolean::new(scope, false);
            s.set_index(scope, 0, id_v.into());
            s.set_index(scope, 1, fl.into());
            priv_set(scope, this, PRIV_TEXT_DECODER, s.into());
            (Some(s), next_id)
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
    let raw = raw_opt?;
    let parsed = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, raw)?;
    let ok = prop_bool(scope, parsed, "ok");
    if let Some(s) = st_for_update {
        let act_v = v8::Boolean::new(scope, stream && ok);
        s.set_index(scope, 1, act_v.into());
    }
    if !ok {
        throw_type_error(
            scope,
            "Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid.",
        );
        return None;
    }
    rv_opt(&mut rv, get_prop(scope, parsed, "v"));
});

// =========================================================================
// TextEncoderStream / TextDecoderStream / DecompressionStream
// =========================================================================

webidl_cb!(fn cb_tes_transformer(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let is_flush = idx_bool(scope, ctx, 0);
    let enc = idx_obj(scope, ctx, 1)?;
    let pend_box = idx_arr(scope, ctx, 2)?;
    if is_flush {
        let ctrl = as_obj(args.get(0))?;
        if let Some(pv) = pend_box.get_index(scope, 0) {
            if pv.boolean_value(scope) {
                if let Some(encoded) = call_method(scope, enc, "encode", &[pv]) {
                    let _ = call_method(scope, ctrl, "enqueue", &[encoded]);
                }
            }
        }
        return None;
    }
    let ctrl = as_obj(args.get(1))?;
    let mut units = pend_box
        .get_index(scope, 0)
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| read_u16_units(scope, v))
        .unwrap_or_default();
    let chunk_units = read_u16_units(scope, args.get(0))?;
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
});

webidl_cb!(fn cb_tes_ctor(scope, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'TextEncoderStream': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let (Some(te_ctor), Some(ts_ctor)) = (
        prop_fn(scope, global, "TextEncoder"),
        prop_fn(scope, global, "TransformStream"),
    ) else {
        return None;
    };
    let enc = te_ctor.new_instance(scope, &[])?;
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

    let ts = ts_ctor.new_instance(scope, &[transformer.into()])?;
    let this = args.this();
    if let Some(es) =
        Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this))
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
});

webidl_cb!(fn cb_tds_transformer(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let is_flush = idx_bool(scope, ctx, 0);
    let dec = idx_obj(scope, ctx, 1)?;
    if is_flush {
        let ctrl = as_obj(args.get(0))?;
        if let Some(out) = call_method(scope, dec, "decode", &[]) {
            if out.boolean_value(scope) {
                let _ = call_method(scope, ctrl, "enqueue", &[out]);
            }
        }
    } else {
        let ctrl = as_obj(args.get(1))?;
        let opts = v8::Object::new(scope);
        set_prop_bool(scope, opts, "stream", true);
        if let Some(out) = call_method(scope, dec, "decode", &[args.get(0), opts.into()]) {
            if out.boolean_value(scope) {
                let _ = call_method(scope, ctrl, "enqueue", &[out]);
            }
        }
    }
});

webidl_cb!(fn cb_tds_ctor(scope, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'TextDecoderStream': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let (Some(td_ctor), Some(ts_ctor)) = (
        prop_fn(scope, global, "TextDecoder"),
        prop_fn(scope, global, "TransformStream"),
    ) else {
        return None;
    };
    let dec = td_ctor.new_instance(scope, &[args.get(0), args.get(1)])?;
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

    let ts = ts_ctor.new_instance(scope, &[transformer.into()])?;
    let this = args.this();
    if let Some(ds2) =
        Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this))
    {
        set_prop_str(scope, ds2, "_codecBrand", "TextDecoderStream");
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
});

fn drop_tracked_codec(scope: &mut v8::PinScope<'_, '_>, codec_id: i32) {
    if codec_id <= 0 {
        return;
    }
    if let Some(st) = crate::realm_state::realm_from_scope(scope) {
        st.codec_weaks.borrow_mut().remove(&codec_id);
    }
}

fn drain_dead_codecs(scope: &mut v8::PinScope<'_, '_>, ops: Local<'_, v8::Object>) {
    let dead: Vec<i32> = crate::realm_state::realm_from_scope(scope)
        .map(|st| {
            let ids: Vec<i32> = st.dead_codec_ids.borrow_mut().drain(..).collect();
            if !ids.is_empty() {
                let mut weaks = st.codec_weaks.borrow_mut();
                for &id in &ids {
                    weaks.remove(&id);
                }
            }
            ids
        })
        .unwrap_or_default();
    for id in dead {
        let id_v = v8::Integer::new(scope, id);
        let _ = call_method(scope, ops, "op_codec_drop", &[id_v.into()]);
    }
}

fn track_codec_weak(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, codec_id: i32) {
    if codec_id <= 0 {
        return;
    }
    let Some(st) = crate::realm_state::ensure_realm_from_scope(scope) else {
        return;
    };
    let dead_queue = std::rc::Rc::clone(&st.dead_codec_ids);
    let weak = v8::Weak::with_finalizer(
        scope,
        obj,
        Box::new(move |_isolate: &mut v8::Isolate| {
            diting_runtime::op_reg::guard_v8_boundary((), || {
                if let Ok(mut q) = dead_queue.try_borrow_mut() {
                    q.push(codec_id);
                }
            });
        }),
    );
    st.codec_weaks.borrow_mut().insert(codec_id, weak);
}

webidl_cb!(fn cb_ds_transformer(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let mode = idx_u32(scope, ctx, 0);
    let codec_id = ctx.get_index(scope, 1)?;
    let codec_id_i32 = codec_id.int32_value(scope).unwrap_or(0);
    let is_compress = idx_bool(scope, ctx, 2);
    let ops = prop_obj(scope, global, "_OPS")?;

    if mode == Some(2) {
        drop_tracked_codec(scope, codec_id_i32);
        let _ = call_method(scope, ops, "op_codec_drop", &[codec_id]);
        return Some(());
    }
    let is_flush = mode == Some(1);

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
            return None;
        }
        let ctrl = as_obj(args.get(1))?;
        let bytes = read_bytes_from_val(scope, chunk);
        let b64: Local<v8::Value> = if bytes.is_empty() {
            v8_str(scope, "").into()
        } else {
            let u8a = vec_to_u8_array(scope, &bytes);
            call_global(scope, global, "_bytesToBase64", &[u8a.into()])?
        };
        (ctrl, b64)
    } else {
        let ctrl = as_obj(args.get(0))?;
        (ctrl, v8_str(scope, "").into())
    };

    let fin_v = v8::Boolean::new(scope, is_flush);
    let res_v = call_method(
        scope,
        ops,
        "op_codec_step",
        &[codec_id, b64_in, fin_v.into()],
    )?;
    let res_s = res_v.to_rust_string_lossy(scope);
    if is_flush || !res_s.starts_with("ok:") {
        drop_tracked_codec(scope, codec_id_i32);
    }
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
});

webidl_cb!(fn cb_ds_ctor(scope, args, mut rv) -> Option<()> {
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
        return None;
    }
    if args.length() < 1 {
        let msg =
            format!("Failed to construct '{iface}': 1 argument required, but only 0 present.");
        throw_type_error(scope, &msg);
        return None;
    }
    let fmt_v = args.get(0).to_string(scope)?;
    let fmt = fmt_v.to_rust_string_lossy(scope);
    if !matches!(fmt.as_str(), "gzip" | "deflate" | "deflate-raw" | "brotli") {
        let msg = format!(
            "Failed to construct '{iface}': The provided value '{fmt}' is not a valid enum value of type CompressionFormat."
        );
        throw_type_error(scope, &msg);
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let ops = prop_obj(scope, global, "_OPS")?;
    drain_dead_codecs(scope, ops);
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
        return None;
    }
    let id_v = v8::Integer::new_from_unsigned(scope, codec_id);
    let Some(ts_ctor) = prop_fn(scope, global, "TransformStream") else {
        let _ = call_method(scope, ops, "op_codec_drop", &[id_v.into()]);
        return None;
    };

    let t_ctx = v8::Array::new(scope, 3);
    t_ctx.set_index(scope, 0, v8::Integer::new(scope, 0).into());
    t_ctx.set_index(scope, 1, id_v.into());
    t_ctx.set_index(scope, 2, is_c_v.into());

    let f_ctx = v8::Array::new(scope, 3);
    f_ctx.set_index(scope, 0, v8::Integer::new(scope, 1).into());
    f_ctx.set_index(scope, 1, id_v.into());
    f_ctx.set_index(scope, 2, is_c_v.into());

    let c_ctx = v8::Array::new(scope, 3);
    c_ctx.set_index(scope, 0, v8::Integer::new(scope, 2).into());
    c_ctx.set_index(scope, 1, id_v.into());
    c_ctx.set_index(scope, 2, is_c_v.into());

    let transformer = v8::Object::new(scope);
    let tf = mk_fn(scope, cb_ds_transformer, "transform", 2, t_ctx.into());
    let ff = mk_fn(scope, cb_ds_transformer, "flush", 1, f_ctx.into());
    let cf = mk_fn(scope, cb_ds_transformer, "cancel", 1, c_ctx.into());
    set_prop(scope, transformer, "transform", tf.into());
    set_prop(scope, transformer, "flush", ff.into());
    set_prop(scope, transformer, "cancel", cf.into());

    let Some(ts) = ts_ctor.new_instance(scope, &[transformer.into()]) else {
        let _ = call_method(scope, ops, "op_codec_drop", &[id_v.into()]);
        return None;
    };
    let this = args.this();
    track_codec_weak(scope, this, codec_id as i32);
    if let Some(ds) =
        Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this))
    {
        if let Some(r) = get_prop(scope, ts, "readable") {
            set_prop(scope, ds, "readable", r);
        }
        if let Some(w) = get_prop(scope, ts, "writable") {
            set_prop(scope, ds, "writable", w);
        }
    }
    rv.set(this.into());
});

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
        let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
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
        lock_proto(scope, ctor, proto);
        set_prop(scope, global, "TextEncoder", ctor.into());
    }

    if get_prop(scope, global, "TextDecoder").is_none_or(|v| v.is_undefined()) {
        let ctor = mk_ctor(scope, cb_td_ctor, "TextDecoder", 2, undef);
        let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
        for prop in ["encoding", "fatal", "ignoreBOM"] {
            let tag = v8_str(scope, &format!("TextDecoder:{prop}"));
            def_acc_data(scope, proto, prop, cb_te_encoding, None, Some(tag.into()));
        }
        let f_dec = mk_fn(scope, cb_td_decode, "decode", 2, undef);
        set_prop(scope, proto, "decode", f_dec.into());
        lock_proto(scope, ctor, proto);
        set_prop(scope, global, "TextDecoder", ctor.into());
    }

    if get_prop(scope, global, "TextEncoderStream").is_none_or(|v| v.is_undefined()) {
        let tes = mk_ctor(scope, cb_tes_ctor, "TextEncoderStream", 0, undef);
        let tes_p = prop_obj(scope, tes.into(), "prototype").unwrap();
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
        let tds_p = prop_obj(scope, tds.into(), "prototype").unwrap();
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
            if let Some(proto) = prop_obj(scope, ctor.into(), "prototype") {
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
