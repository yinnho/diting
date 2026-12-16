//! WHATWG Streams Byte Streams: `ReadableByteStreamController`,
//! `ReadableStreamBYOBReader`, `ReadableStreamBYOBRequest`, pull-into
//! descriptors, `read(view, { min })` validation before `pull()`, and
//! `autoAllocateChunkSize`.
//!
//! Split out of `streams_d1k.rs` to stay under the 1,500-line cap.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::crypto_keys_d1p::as_resolver;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::event_hooks_d1j::is_instance_of_ctor;
use super::finalize_window::{wm_set, RawCb};
use super::streams_d1k::{
    ctrl_close_impl, ctrl_enqueue_impl, ctrl_error_impl, illegal_ctor_throw,
    init_reader_closed_resolver, mk_iter_res, rs_desired_size, rs_finalize_close, rs_from_aux,
    rs_pull_if_needed, rs_rec, st_wm,
};
use super::streams_qs_d1k::{
    construct_view, p_reject_native, p_to_promise, transfer_array_buffer,
    view_element_size_and_ctor,
};
use super::streams_reader_d1k::{cb_rs_reader_closed, reader_cache_closed};
use super::streams_ts_d1k::{reject_pending_byob, rs_has_error};

pub(crate) fn streams_byob_external_refs() -> [RawCb; 8] {
    [
        cb_byte_ctrl_ctor,
        cb_byte_ctrl_byob_req_get,
        cb_byte_ctrl_desired,
        cb_byte_ctrl_method,
        cb_byob_req_ctor,
        cb_byob_req_view_get,
        cb_byob_req_method,
        cb_byob_reader_ctor,
    ]
}

// Pull-into descriptor Array layout (len 10), stored in `rec[21]`:
// 0: buffer (ArrayBuffer, transferred)
// 1: bufferByteLength (u32)
// 2: byteOffset (u32)
// 3: byteLength (u32)
// 4: bytesFilled (u32)
// 5: minimumFill (u32 = min * elementSize)
// 6: elementSize (u32)
// 7: viewCtor (Function)
// 8: resolver (v8::PromiseResolver or null for autoAllocate)
// 9: readerType (i32: 0 = byob, 1 = autoAllocate for default reader)

fn byob_req_rec_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:byob_req_rec");
    v8::Private::for_api(scope, Some(k))
}

fn byob_req_view_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:byob_req_view");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn invalidate_byob_request(scope: &mut v8::PinScope<'_, '_>, rec: Local<'_, v8::Array>) {
    if let Some(req) = rec
        .get_index(scope, 23)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let nv = v8::null(scope);
        let rk = byob_req_rec_key(scope);
        let vk = byob_req_view_key(scope);
        let _ = req.set_private(scope, rk, nv.into());
        let _ = req.set_private(scope, vk, nv.into());
    }
    let nv = v8::null(scope);
    rec.set_index(scope, 23, nv.into());
}

fn drain_byte_queue_into(
    scope: &mut v8::PinScope<'_, '_>,
    rec: Local<'_, v8::Array>,
    dst_ab: Local<'_, v8::ArrayBuffer>,
    dst_offset: usize,
    max_bytes: usize,
) -> usize {
    let Some(q) = rec
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return 0;
    };
    if q.length() == 0 || max_bytes == 0 {
        return 0;
    }
    let mut copied = 0usize;
    let bs = dst_ab.get_backing_store();
    let mut prev_len = u32::MAX;
    while copied < max_bytes && q.length() > 0 {
        let qlen = q.length();
        if qlen >= prev_len || scope.is_execution_terminating() {
            break;
        }
        prev_len = qlen;
        let Some(head) = call_method(scope, q.into(), "shift", &[]) else {
            break;
        };
        if let Some(qs) = rec
            .get_index(scope, 14)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let _ = call_method(scope, qs.into(), "shift", &[]);
        }
        let head_abv = Local::<v8::ArrayBufferView>::try_from(head).ok();
        let orig_ab = head_abv.as_ref().and_then(|abv| abv.buffer(scope));
        let orig_off = head_abv.as_ref().map_or(0, |abv| abv.byte_offset());
        let chunk_bytes = if let Some(abv) = head_abv {
            let mut tmp = vec![0u8; abv.byte_length()];
            abv.copy_contents(&mut tmp);
            tmp
        } else {
            Vec::new()
        };
        let need = max_bytes - copied;
        let take = chunk_bytes.len().min(need);
        for (i, &b) in chunk_bytes[..take].iter().enumerate() {
            if dst_offset + copied + i < bs.len() {
                bs[dst_offset + copied + i].set(b);
            }
        }
        copied += take;
        if chunk_bytes.len() > take {
            let rem_len = chunk_bytes.len() - take;
            let rem_u8_opt = if let Some(ab) = orig_ab {
                v8::Uint8Array::new(scope, ab, orig_off + take, rem_len)
            } else {
                let rem = &chunk_bytes[take..];
                let rem_ab = v8::ArrayBuffer::new(scope, rem.len());
                let rbs = rem_ab.get_backing_store();
                for (i, &b) in rem.iter().enumerate() {
                    rbs[i].set(b);
                }
                v8::Uint8Array::new(scope, rem_ab, 0, rem.len())
            };
            if let Some(rem_u8) = rem_u8_opt {
                let _ = call_method(scope, q.into(), "unshift", &[rem_u8.into()]);
                if let Some(qs) = rec
                    .get_index(scope, 14)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let rsz = v8::Number::new(scope, rem_len as f64);
                    let _ = call_method(scope, qs.into(), "unshift", &[rsz.into()]);
                }
            }
        }
    }
    let cur_tot = rec
        .get_index(scope, 15)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let next_tot = if q.length() == 0 {
        0.0
    } else {
        (cur_tot - copied as f64).max(0.0)
    };
    rec.set_index(scope, 15, v8::Number::new(scope, next_tot).into());
    copied
}

fn commit_pull_into_descriptor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    desc: Local<'_, v8::Array>,
    done: bool,
) {
    let reader_type = desc
        .get_index(scope, 9)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(ab) = desc
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
    else {
        return;
    };
    let byte_offset = desc
        .get_index(scope, 2)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let bytes_filled = desc
        .get_index(scope, 4)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let elem_size = desc
        .get_index(scope, 6)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(1) as usize;
    let view_ctor = desc
        .get_index(scope, 7)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());

    if reader_type == 1 {
        // autoAllocate descriptor for a default reader.
        if bytes_filled > 0 {
            if let Some(u8v) = v8::Uint8Array::new(scope, ab, byte_offset, bytes_filled) {
                ctrl_enqueue_impl(scope, rec, u8v.into());
            }
        }
        return;
    }

    let Some(resolver) = desc.get_index(scope, 8).and_then(as_resolver) else {
        return;
    };
    let view_len = bytes_filled - (bytes_filled % elem_size.max(1));
    if !done && bytes_filled > view_len {
        let rem_len = bytes_filled - view_len;
        let src_bs = ab.get_backing_store();
        let mut rem_bytes = Vec::with_capacity(rem_len);
        for i in 0..rem_len {
            let idx = byte_offset + view_len + i;
            rem_bytes.push(if idx < src_bs.len() {
                src_bs[idx].get()
            } else {
                0
            });
        }
        let rem_ab = v8::ArrayBuffer::new(scope, rem_len);
        let rbs = rem_ab.get_backing_store();
        for (i, &b) in rem_bytes.iter().enumerate() {
            rbs[i].set(b);
        }
        if let Some(rem_u8) = v8::Uint8Array::new(scope, rem_ab, 0, rem_len) {
            if !try_fill_byob_from_enqueue(scope, global, rec, rem_u8.into()) {
                if let Some(q) = rec
                    .get_index(scope, 1)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let _ = call_method(scope, q.into(), "unshift", &[rem_u8.into()]);
                    if let Some(qs) = rec
                        .get_index(scope, 14)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        let rsz = v8::Number::new(scope, rem_len as f64);
                        let _ = call_method(scope, qs.into(), "unshift", &[rsz.into()]);
                    }
                    let cur = rec
                        .get_index(scope, 15)
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    rec.set_index(
                        scope,
                        15,
                        v8::Number::new(scope, cur + rem_len as f64).into(),
                    );
                }
            }
        }
    }
    let view_val = construct_view(
        scope,
        global,
        view_ctor,
        ab,
        byte_offset,
        view_len,
        elem_size,
    )
    .unwrap_or_else(|| v8::undefined(scope).into());
    let item = mk_iter_res(scope, view_val, done);
    if resolver.get_promise(scope).state() == v8::PromiseState::Pending {
        let _ = resolver.resolve(scope, item.into());
    }
}

/// Called from `ctrl_enqueue_impl` for byte streams when `rec[21]` has a
/// waiting BYOB pull-into descriptor. Returns `true` if `chunk` was fully
/// consumed by waiting BYOB descriptors.
pub(crate) fn try_fill_byob_from_enqueue(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    chunk: Local<'_, v8::Value>,
) -> bool {
    let Some(byob_q) = rec
        .get_index(scope, 21)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return false;
    };
    if byob_q.length() == 0 {
        return false;
    }
    if let Some(first_desc) = byob_q
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if first_desc
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
            .is_some_and(|ab| ab.was_detached())
        {
            throw_type_error(scope, "Cannot enqueue when BYOB request buffer is detached");
            return true;
        }
        if first_desc
            .get_index(scope, 9)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            == 1
        {
            // WHATWG ReadableByteStreamControllerEnqueue: discard autoAllocate descriptor
            // so caller's chunk is delivered directly without copying into the larger buffer.
            invalidate_byob_request(scope, rec);
            let _ = call_method(scope, byob_q.into(), "shift", &[]);
            return false;
        }
    }
    let Ok(abv) = Local::<v8::ArrayBufferView>::try_from(chunk) else {
        return false;
    };
    let mut data = vec![0u8; abv.byte_length()];
    abv.copy_contents(&mut data);
    let mut pos = 0usize;
    invalidate_byob_request(scope, rec);
    let mut to_commit: Vec<Local<v8::Array>> = Vec::new();

    while pos < data.len() && byob_q.length() > 0 {
        let Some(desc) = byob_q
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            break;
        };
        let Some(ab) = desc
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
        else {
            let _ = call_method(scope, byob_q.into(), "shift", &[]);
            continue;
        };
        let byte_offset = desc
            .get_index(scope, 2)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0) as usize;
        let byte_length = desc
            .get_index(scope, 3)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0) as usize;
        let mut filled = desc
            .get_index(scope, 4)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0) as usize;
        let min_fill = desc
            .get_index(scope, 5)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(1) as usize;
        let cap_left = byte_length.saturating_sub(filled);
        let take = (data.len() - pos).min(cap_left);
        let bs = ab.get_backing_store();
        for (i, &b) in data[pos..pos + take].iter().enumerate() {
            if byte_offset + filled + i < bs.len() {
                bs[byte_offset + filled + i].set(b);
            }
        }
        filled += take;
        pos += take;
        desc.set_index(
            scope,
            4,
            v8::Integer::new_from_unsigned(scope, filled as u32).into(),
        );
        if filled >= min_fill {
            let _ = call_method(scope, byob_q.into(), "shift", &[]);
            to_commit.push(desc);
        } else {
            break;
        }
    }
    invalidate_byob_request(scope, rec);
    for desc in to_commit {
        commit_pull_into_descriptor(scope, global, rec, desc, false);
    }

    if pos < data.len() {
        let rem = &data[pos..];
        let rem_ab = v8::ArrayBuffer::new(scope, rem.len());
        let rbs = rem_ab.get_backing_store();
        for (i, &b) in rem.iter().enumerate() {
            rbs[i].set(b);
        }
        if let Some(rem_u8) = v8::Uint8Array::new(scope, rem_ab, 0, rem.len()) {
            if let Some(q) = rec
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let len = q.length();
                q.set_index(scope, len, rem_u8.into());
                if let Some(qs) = rec
                    .get_index(scope, 14)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    qs.set_index(scope, len, v8::Number::new(scope, rem.len() as f64).into());
                }
                let cur_tot = rec
                    .get_index(scope, 15)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                rec.set_index(
                    scope,
                    15,
                    v8::Number::new(scope, cur_tot + rem.len() as f64).into(),
                );
            }
        }
    }
    rs_pull_if_needed(scope, global, rec);
    true
}

/// Settle pending BYOB pull-into descriptors on close.
pub(crate) fn settle_pending_byob_on_close(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    invalidate_byob_request(scope, rec);
    let Some(byob_q) = rec
        .get_index(scope, 21)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if byob_q.length() == 0 {
        return;
    }
    let fresh = v8::Array::new(scope, 0);
    rec.set_index(scope, 21, fresh.into());
    for i in 0..byob_q.length() {
        let Some(desc) = byob_q
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let filled = desc
            .get_index(scope, 4)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        if filled > 0 {
            commit_pull_into_descriptor(scope, global, rec, desc, false);
        } else {
            commit_pull_into_descriptor(scope, global, rec, desc, true);
        }
    }
}

/// If a byte stream has `autoAllocateChunkSize > 0` and a pending default read
/// with no pull-into descriptors yet, allocate a pull-into buffer before `pull()`.
pub(crate) fn maybe_setup_auto_allocate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    let Some(auto_sz) = rec
        .get_index(scope, 22)
        .filter(|v| v.is_number())
        .and_then(|v| v.uint32_value(scope))
        .filter(|&n| n > 0)
    else {
        return;
    };
    let has_pending_default = rec
        .get_index(scope, 6)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .is_some_and(|p| p.length() > 0);
    if !has_pending_default {
        return;
    }
    let Some(byob_q) = rec
        .get_index(scope, 21)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if byob_q.length() > 0 {
        return;
    }
    let ab = v8::ArrayBuffer::new(scope, auto_sz as usize);
    let u8_ctor = get_prop(scope, global, "Uint8Array").unwrap_or_else(|| v8::null(scope).into());
    let desc = v8::Array::new(scope, 10);
    desc.set_index(scope, 0, ab.into());
    desc.set_index(
        scope,
        1,
        v8::Integer::new_from_unsigned(scope, auto_sz).into(),
    );
    desc.set_index(scope, 2, v8::Integer::new(scope, 0).into());
    desc.set_index(
        scope,
        3,
        v8::Integer::new_from_unsigned(scope, auto_sz).into(),
    );
    desc.set_index(scope, 4, v8::Integer::new(scope, 0).into());
    desc.set_index(scope, 5, v8::Integer::new(scope, 1).into());
    desc.set_index(scope, 6, v8::Integer::new(scope, 1).into());
    desc.set_index(scope, 7, u8_ctor);
    desc.set_index(scope, 8, v8::null(scope).into());
    desc.set_index(scope, 9, v8::Integer::new(scope, 1).into());
    let len = byob_q.length();
    byob_q.set_index(scope, len, desc.into());
}

/// `ReadableStreamBYOBReader.prototype.read(view, options)` — validates `view`,
/// detached/non-transferable buffer, and `options.min` BEFORE calling `pull()`.
pub(crate) fn byob_reader_read<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<Local<'s, v8::Value>> {
    let view_val = args.get(0);
    if !view_val.is_array_buffer_view() {
        let msg = v8_str(
            scope,
            "Failed to execute 'read' on 'ReadableStreamBYOBReader': parameter 1 is not of type 'ArrayBufferView'.",
        );
        return p_reject_native(scope, v8::Exception::type_error(scope, msg)).map(Into::into);
    }
    let Ok(view) = Local::<v8::ArrayBufferView>::try_from(view_val) else {
        let msg = v8_str(scope, "Invalid ArrayBufferView");
        return p_reject_native(scope, v8::Exception::type_error(scope, msg)).map(Into::into);
    };
    let is_sab = Local::<v8::Object>::try_from(view_val)
        .ok()
        .and_then(|o| get_prop(scope, o, "buffer"))
        .is_some_and(|b| b.is_shared_array_buffer());
    if is_sab {
        let msg = v8_str(
            scope,
            "Failed to execute 'read' on 'ReadableStreamBYOBReader': view buffer cannot be a SharedArrayBuffer",
        );
        return p_reject_native(scope, v8::Exception::type_error(scope, msg)).map(Into::into);
    }
    let Some(ab) = view.buffer(scope) else {
        let msg = v8_str(scope, "Failed to execute 'read' on 'ReadableStreamBYOBReader': view has no transferable ArrayBuffer");
        return p_reject_native(scope, v8::Exception::type_error(scope, msg)).map(Into::into);
    };
    if ab.was_detached() {
        let msg = v8_str(
            scope,
            "Failed to execute 'read' on 'ReadableStreamBYOBReader': view's buffer is detached",
        );
        return p_reject_native(scope, v8::Exception::type_error(scope, msg)).map(Into::into);
    }
    let byte_offset = view.byte_offset();
    let byte_length = view.byte_length();
    if byte_length == 0 {
        let msg = v8_str(
            scope,
            "Failed to execute 'read' on 'ReadableStreamBYOBReader': view must have non-zero byteLength",
        );
        return p_reject_native(scope, v8::Exception::type_error(scope, msg)).map(Into::into);
    }

    let (elem_size, view_ctor) = view_element_size_and_ctor(scope, global, view_val);
    let view_elem_len = (byte_length / elem_size.max(1)) as u64;

    // Validate `options.min` BEFORE transferring buffer or invoking pull().
    let mut min_elems: u64 = 1;
    let opt_val = args.get(1);
    if !opt_val.is_undefined() && !opt_val.is_null() {
        if !opt_val.is_object() && !opt_val.is_function() {
            let msg = v8_str(
                scope,
                "Failed to execute 'read' on 'ReadableStreamBYOBReader': parameter 2 is not of type 'ReadableStreamBYOBReaderReadOptions'.",
            );
            return p_reject_native(scope, v8::Exception::type_error(scope, msg)).map(Into::into);
        }
        if let Ok(opt_obj) = Local::<v8::Object>::try_from(opt_val) {
            let min_raw = {
                v8::tc_scope!(let tc, scope);
                let mk = v8_str(tc, "min");
                let v = opt_obj.get(tc, mk.into());
                if tc.has_caught() {
                    let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(v)
                }
            };
            let min_raw = match min_raw {
                Ok(v) => v,
                Err(ex) => return p_reject_native(scope, ex).map(Into::into),
            };
            if let Some(mv) = min_raw.filter(|v| !v.is_undefined()) {
                let num_res = {
                    v8::tc_scope!(let tc, scope);
                    let n = mv.to_number(tc).map(|x| x.value());
                    if tc.has_caught() {
                        let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                        tc.reset();
                        Err(ex)
                    } else {
                        Ok(n.unwrap_or(f64::NAN))
                    }
                };
                let num = match num_res {
                    Ok(n) => n,
                    Err(ex) => return p_reject_native(scope, ex).map(Into::into),
                };
                if !num.is_finite() || num < 0.0 || num > 9_007_199_254_740_991.0 {
                    let msg = v8_str(scope, "Failed to execute 'read' on 'ReadableStreamBYOBReader': min is out of range");
                    return p_reject_native(scope, v8::Exception::type_error(scope, msg))
                        .map(Into::into);
                }
                min_elems = num.trunc() as u64;
                if min_elems == 0 {
                    let msg = v8_str(
                        scope,
                        "Failed to execute 'read' on 'ReadableStreamBYOBReader': min must be greater than 0",
                    );
                    return p_reject_native(scope, v8::Exception::type_error(scope, msg))
                        .map(Into::into);
                }
                if min_elems > view_elem_len {
                    let msg = v8_str(
                        scope,
                        "Failed to execute 'read' on 'ReadableStreamBYOBReader': min exceeds view length",
                    );
                    return p_reject_native(scope, v8::Exception::range_error(scope, msg))
                        .map(Into::into);
                }
            }
        }
    }

    // Mark stream disturbed.
    rec.set_index(scope, 10, v8::Boolean::new(scope, true).into());

    if rs_has_error(scope, rec) {
        let err = rec
            .get_index(scope, 3)
            .unwrap_or_else(|| v8::undefined(scope).into());
        return p_reject_native(scope, err).map(Into::into);
    }

    // Transfer buffer (rejects before pull() if non-transferable / detached).
    let ab_out = match transfer_array_buffer(scope, ab) {
        Ok(b) => b,
        Err(ex) => return p_reject_native(scope, ex).map(Into::into),
    };
    let buf_byte_len = ab_out.byte_length();

    let min_fill = (min_elems as usize).saturating_mul(elem_size);
    let max_aligned = byte_length - (byte_length % elem_size.max(1));

    // If closed already (and queue empty), return { value: 0-len view, done: true }.
    let queue_len = rec
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .map(|q| q.length())
        .unwrap_or(0);
    if queue_len == 0
        && rec
            .get_index(scope, 2)
            .is_some_and(|v| v.boolean_value(scope))
    {
        let zero_v = construct_view(scope, global, view_ctor, ab_out, byte_offset, 0, elem_size)
            .unwrap_or_else(|| v8::undefined(scope).into());
        let obj = mk_iter_res(scope, zero_v, true);
        return p_to_promise(scope, Some(obj.into())).map(Into::into);
    }

    let mut filled = 0usize;
    if queue_len > 0 {
        filled = drain_byte_queue_into(scope, rec, ab_out, byte_offset, max_aligned);
    }

    if filled >= min_fill {
        let ready_bytes = filled - (filled % elem_size.max(1));
        if ready_bytes < filled {
            // Put trailing partial element bytes back at front of queue.
            let tail_len = filled - ready_bytes;
            let rem_ab = v8::ArrayBuffer::new(scope, tail_len);
            let src_bs = ab_out.get_backing_store();
            let dst_bs = rem_ab.get_backing_store();
            for i in 0..tail_len {
                dst_bs[i].set(src_bs[byte_offset + ready_bytes + i].get());
            }
            if let (Some(rem_u8), Some(q)) = (
                v8::Uint8Array::new(scope, rem_ab, 0, tail_len),
                rec.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
            ) {
                let _ = call_method(scope, q.into(), "unshift", &[rem_u8.into()]);
                if let Some(qs) = rec
                    .get_index(scope, 14)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let _ = call_method(
                        scope,
                        qs.into(),
                        "unshift",
                        &[v8::Number::new(scope, tail_len as f64).into()],
                    );
                }
                let cur_tot = rec
                    .get_index(scope, 15)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                rec.set_index(
                    scope,
                    15,
                    v8::Number::new(scope, cur_tot + tail_len as f64).into(),
                );
            }
        }
        let out_v = construct_view(
            scope,
            global,
            view_ctor,
            ab_out,
            byte_offset,
            ready_bytes,
            elem_size,
        )
        .unwrap_or_else(|| v8::undefined(scope).into());
        let obj = mk_iter_res(scope, out_v, false);
        let q_now = rec
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .map(|q| q.length())
            .unwrap_or(0);
        if q_now == 0
            && rec
                .get_index(scope, 17)
                .is_some_and(|v| v.boolean_value(scope))
        {
            rs_finalize_close(scope, rec);
        } else {
            rs_pull_if_needed(scope, global, rec);
        }
        return p_to_promise(scope, Some(obj.into())).map(Into::into);
    }

    // Queue empty & closeRequested: resolve with whatever aligned bytes we got or done:true.
    let q_now = rec
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .map(|q| q.length())
        .unwrap_or(0);
    if q_now == 0
        && rec
            .get_index(scope, 17)
            .is_some_and(|v| v.boolean_value(scope))
    {
        if filled > 0 && !filled.is_multiple_of(elem_size.max(1)) {
            let msg = v8_str(scope, "Insufficient bytes to fill element");
            let err = v8::Exception::type_error(scope, msg);
            ctrl_error_impl(scope, rec, err);
            return p_reject_native(scope, err).map(Into::into);
        }
        rs_finalize_close(scope, rec);
        let out_v = construct_view(
            scope,
            global,
            view_ctor,
            ab_out,
            byte_offset,
            filled,
            elem_size,
        )
        .unwrap_or_else(|| v8::undefined(scope).into());
        let obj = mk_iter_res(scope, out_v, filled == 0);
        return p_to_promise(scope, Some(obj.into())).map(Into::into);
    }

    // Park pull-into descriptor and trigger pull().
    let resolver = v8::PromiseResolver::new(scope)?;
    let prom = resolver.get_promise(scope);
    let desc = v8::Array::new(scope, 10);
    desc.set_index(scope, 0, ab_out.into());
    desc.set_index(
        scope,
        1,
        v8::Integer::new_from_unsigned(scope, buf_byte_len as u32).into(),
    );
    desc.set_index(
        scope,
        2,
        v8::Integer::new_from_unsigned(scope, byte_offset as u32).into(),
    );
    desc.set_index(
        scope,
        3,
        v8::Integer::new_from_unsigned(scope, byte_length as u32).into(),
    );
    desc.set_index(
        scope,
        4,
        v8::Integer::new_from_unsigned(scope, filled as u32).into(),
    );
    desc.set_index(
        scope,
        5,
        v8::Integer::new_from_unsigned(scope, min_fill as u32).into(),
    );
    desc.set_index(
        scope,
        6,
        v8::Integer::new_from_unsigned(scope, elem_size as u32).into(),
    );
    desc.set_index(
        scope,
        7,
        view_ctor
            .map(Into::into)
            .unwrap_or_else(|| v8::null(scope).into()),
    );
    desc.set_index(scope, 8, resolver.into());
    desc.set_index(scope, 9, v8::Integer::new(scope, 0).into());
    if let Some(byob_q) = rec
        .get_index(scope, 21)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let len = byob_q.length();
        byob_q.set_index(scope, len, desc.into());
    }
    rs_pull_if_needed(scope, global, rec);
    Some(prom.into())
}

// =========================================================================
// ReadableByteStreamController / ReadableStreamBYOBRequest / BYOBReader CBs
// =========================================================================

unsafe extern "C" fn cb_byte_ctrl_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    illegal_ctor_throw(scope, &args);
}

unsafe extern "C" fn cb_byte_ctrl_desired(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some((_, rec)) = rs_from_aux(scope, global, slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    match rs_desired_size(scope, rec) {
        None => rv.set(v8::null(scope).into()),
        Some(d) => rv.set(v8::Number::new(scope, d).into()),
    }
}

unsafe extern "C" fn cb_byte_ctrl_byob_req_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some((_, rec)) = rs_from_aux(scope, global, slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if let Some(existing) = rec.get_index(scope, 23).filter(|v| v.is_object()) {
        rv.set(existing);
        return;
    }
    let Some(desc) = rec
        .get_index(scope, 21)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .filter(|q| q.length() > 0)
        .and_then(|q| q.get_index(scope, 0))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        rv.set(v8::null(scope).into());
        return;
    };
    let Some(ab) = desc
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
    else {
        rv.set(v8::null(scope).into());
        return;
    };
    let byte_offset = desc
        .get_index(scope, 2)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let byte_length = desc
        .get_index(scope, 3)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let filled = desc
        .get_index(scope, 4)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(u8v) = v8::Uint8Array::new(
        scope,
        ab,
        byte_offset + filled,
        byte_length.saturating_sub(filled),
    ) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let req = v8::Object::new(scope);
    if let Some(p) = get_prop(scope, global, "ReadableStreamBYOBRequest")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        req.set_prototype(scope, p);
    }
    let rk = byob_req_rec_key(scope);
    let vk = byob_req_view_key(scope);
    let _ = req.set_private(scope, rk, rec.into());
    let _ = req.set_private(scope, vk, u8v.into());
    rec.set_index(scope, 23, req.into());
    rv.set(req.into());
}

unsafe extern "C" fn cb_byte_ctrl_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    let Some((_, rec)) = rs_from_aux(scope, global, slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    match kind {
        0 => {
            if rec
                .get_index(scope, 2)
                .is_some_and(|v| v.boolean_value(scope))
                || rec
                    .get_index(scope, 17)
                    .is_some_and(|v| v.boolean_value(scope))
            {
                throw_type_error(
                    scope,
                    "Failed to execute 'close' on 'ReadableByteStreamController': Cannot close a closed or closing readable stream",
                );
                return;
            }
            if let Some(first_desc) = rec
                .get_index(scope, 21)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .filter(|q| q.length() > 0)
                .and_then(|q| q.get_index(scope, 0))
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let filled = first_desc
                    .get_index(scope, 4)
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0) as usize;
                let elem_sz = first_desc
                    .get_index(scope, 6)
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(1) as usize;
                if filled > 0 && !filled.is_multiple_of(elem_sz.max(1)) {
                    let msg = v8_str(scope, "Insufficient bytes to fill element");
                    let err = v8::Exception::type_error(scope, msg);
                    ctrl_error_impl(scope, rec, err);
                    scope.throw_exception(err);
                    return;
                }
            }
            ctrl_close_impl(scope, rec);
        }
        1 => {
            let chunk = args.get(0);
            if !chunk.is_array_buffer_view() {
                throw_type_error(
                    scope,
                    "Failed to execute 'enqueue' on 'ReadableByteStreamController': parameter 1 is not of type 'ArrayBufferView'.",
                );
                return;
            }
            let mut enq_val = chunk;
            if let Ok(abv) = Local::<v8::ArrayBufferView>::try_from(chunk) {
                let is_sab = Local::<v8::Object>::try_from(chunk)
                    .ok()
                    .and_then(|o| get_prop(scope, o, "buffer"))
                    .is_some_and(|b| b.is_shared_array_buffer());
                let ab_opt = abv.buffer(scope);
                if is_sab
                    || abv.byte_length() == 0
                    || ab_opt.is_none_or(|b| b.was_detached() || !b.is_detachable())
                {
                    throw_type_error(
                        scope,
                        "Failed to execute 'enqueue' on 'ReadableByteStreamController': chunk must have a non-empty transferable ArrayBuffer.",
                    );
                    return;
                }
                if rec
                    .get_index(scope, 21)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .filter(|q| q.length() > 0)
                    .and_then(|q| q.get_index(scope, 0))
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    .and_then(|d| d.get_index(scope, 0))
                    .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
                    .is_some_and(|b| b.was_detached())
                {
                    throw_type_error(scope, "Cannot enqueue when BYOB request buffer is detached");
                    return;
                }
                if let Some(ab) = ab_opt {
                    let orig_off = abv.byte_offset();
                    let orig_len = abv.byte_length();
                    match transfer_array_buffer(scope, ab) {
                        Ok(tab) => {
                            if let Some(u8v) = v8::Uint8Array::new(scope, tab, orig_off, orig_len) {
                                enq_val = u8v.into();
                            }
                        }
                        Err(ex) => {
                            scope.throw_exception(ex);
                            return;
                        }
                    }
                }
            }
            ctrl_enqueue_impl(scope, rec, enq_val);
        }
        2 => {
            let err = args.get(0);
            reject_pending_byob(scope, rec, err);
            ctrl_error_impl(scope, rec, err);
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_byob_req_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    illegal_ctor_throw(scope, &args);
}

unsafe extern "C" fn cb_byob_req_view_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let vk = byob_req_view_key(scope);
    let Some(v) = args
        .this()
        .get_private(scope, vk)
        .filter(|v| !v.is_undefined())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    rv.set(v);
}

unsafe extern "C" fn cb_byob_req_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let rk = byob_req_rec_key(scope);
    let Some(rec_v) = args
        .this()
        .get_private(scope, rk)
        .filter(|v| !v.is_undefined())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let Ok(rec) = Local::<v8::Array>::try_from(rec_v) else {
        throw_type_error(
            scope,
            "Cannot respond to an already-invalidated ReadableStreamBYOBRequest",
        );
        return;
    };
    let Some(byob_q) = rec
        .get_index(scope, 21)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .filter(|q| q.length() > 0)
    else {
        throw_type_error(scope, "No pending pull-into descriptor");
        return;
    };
    let Some(desc) = byob_q
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let buf_byte_len = desc
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let byte_offset = desc
        .get_index(scope, 2)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let byte_length = desc
        .get_index(scope, 3)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let filled = desc
        .get_index(scope, 4)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let min_fill = desc
        .get_index(scope, 5)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(1) as usize;
    let is_closed = rec
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope))
        || rec
            .get_index(scope, 17)
            .is_some_and(|v| v.boolean_value(scope));

    if kind == 0 {
        // respond(bytesWritten)
        if args.length() < 1 {
            throw_type_error(
                scope,
                "Failed to execute 'respond' on 'ReadableStreamBYOBRequest': 1 argument required.",
            );
            return;
        }
        let Some(num) = args.get(0).to_number(scope).map(|n| n.value()) else {
            return;
        };
        if !num.is_finite() || num < 0.0 || num > 9_007_199_254_740_991.0 {
            throw_type_error(scope, "bytesWritten is out of range");
            return;
        }
        let bw = num.trunc() as usize;
        if desc
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::ArrayBuffer>::try_from(v).ok())
            .is_some_and(|b| b.was_detached())
        {
            throw_type_error(scope, "BYOB request view buffer is detached");
            return;
        }
        if is_closed {
            if bw != 0 {
                throw_type_error(scope, "bytesWritten must be 0 for a closed stream");
                return;
            }
        } else if bw == 0 {
            throw_type_error(scope, "bytesWritten must be non-zero for an open stream");
            return;
        }
        if filled.saturating_add(bw) > byte_length {
            let msg = v8_str(scope, "bytesWritten exceeds view byteLength");
            let err = v8::Exception::range_error(scope, msg);
            scope.throw_exception(err);
            return;
        }
        invalidate_byob_request(scope, rec);
        let new_filled = filled + bw;
        desc.set_index(
            scope,
            4,
            v8::Integer::new_from_unsigned(scope, new_filled as u32).into(),
        );
        if is_closed {
            let _ = call_method(scope, byob_q.into(), "shift", &[]);
            commit_pull_into_descriptor(scope, global, rec, desc, true);
            settle_pending_byob_on_close(scope, global, rec);
        } else if new_filled >= min_fill {
            let _ = call_method(scope, byob_q.into(), "shift", &[]);
            commit_pull_into_descriptor(scope, global, rec, desc, false);
        }
        rs_pull_if_needed(scope, global, rec);
    } else {
        // respondWithNewView(view)
        if args.length() < 1 || !args.get(0).is_array_buffer_view() {
            throw_type_error(
                scope,
                "Failed to execute 'respondWithNewView' on 'ReadableStreamBYOBRequest': parameter 1 is not of type 'ArrayBufferView'.",
            );
            return;
        }
        let Ok(view) = Local::<v8::ArrayBufferView>::try_from(args.get(0)) else {
            return;
        };
        let is_sab = Local::<v8::Object>::try_from(args.get(0))
            .ok()
            .and_then(|o| get_prop(scope, o, "buffer"))
            .is_some_and(|b| b.is_shared_array_buffer());
        if is_sab {
            throw_type_error(scope, "view buffer cannot be a SharedArrayBuffer");
            return;
        }
        let Some(ab) = view.buffer(scope) else {
            throw_type_error(scope, "view has no transferable ArrayBuffer");
            return;
        };
        if ab.was_detached() {
            throw_type_error(scope, "view's buffer is detached");
            return;
        }
        let v_off = view.byte_offset();
        let v_len = view.byte_length();
        if is_closed {
            if v_len != 0 {
                throw_type_error(scope, "view byteLength must be 0 for a closed stream");
                return;
            }
        } else if v_len == 0 {
            throw_type_error(scope, "view byteLength must be non-zero for an open stream");
            return;
        }
        if v_off != byte_offset + filled {
            let msg = v8_str(scope, "New view byteOffset does not match pull-into offset");
            let err = v8::Exception::range_error(scope, msg);
            scope.throw_exception(err);
            return;
        }
        if ab.byte_length() != buf_byte_len {
            let msg = v8_str(
                scope,
                "New view buffer byteLength does not match pull-into buffer",
            );
            let err = v8::Exception::range_error(scope, msg);
            scope.throw_exception(err);
            return;
        }
        if filled.saturating_add(v_len) > byte_length {
            let msg = v8_str(
                scope,
                "view byteLength exceeds remaining pull-into capacity",
            );
            let err = v8::Exception::range_error(scope, msg);
            scope.throw_exception(err);
            return;
        }
        let transferred = match transfer_array_buffer(scope, ab) {
            Ok(b) => b,
            Err(ex) => {
                scope.throw_exception(ex);
                return;
            }
        };
        invalidate_byob_request(scope, rec);
        desc.set_index(scope, 0, transferred.into());
        let new_filled = filled + v_len;
        desc.set_index(
            scope,
            4,
            v8::Integer::new_from_unsigned(scope, new_filled as u32).into(),
        );
        if is_closed {
            let _ = call_method(scope, byob_q.into(), "shift", &[]);
            commit_pull_into_descriptor(scope, global, rec, desc, true);
            settle_pending_byob_on_close(scope, global, rec);
        } else if new_filled >= min_fill {
            let _ = call_method(scope, byob_q.into(), "shift", &[]);
            commit_pull_into_descriptor(scope, global, rec, desc, false);
        }
        rs_pull_if_needed(scope, global, rec);
    }
}

unsafe extern "C" fn cb_byob_reader_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamBYOBReader': Please use the 'new' operator.",
        );
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamBYOBReader': 1 argument required, but only 0 present.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let stream_val = args.get(0);
    let is_rs = get_prop(scope, global, "ReadableStream")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, stream_val, c));
    if !is_rs {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamBYOBReader': parameter 1 is not of type 'ReadableStream'.",
        );
        return;
    }
    let Ok(stream) = Local::<v8::Object>::try_from(stream_val) else {
        return;
    };
    let Some(rec) = rs_rec(scope, global, slot, stream) else {
        return;
    };
    if !rec
        .get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
    {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamBYOBReader': Cannot use a BYOB reader with a non-byte stream",
        );
        return;
    }
    if rec
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope))
    {
        throw_type_error(
            scope,
            "Failed to construct 'ReadableStreamBYOBReader': ReadableStreamBYOBReader constructor can only accept readable streams that are not yet locked to a reader",
        );
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 4, tv.into());
    init_reader_closed_resolver(scope, global, rec);
    let this = args.this();
    super::htmlelem_core_d2::def_own_hidden(scope, this, "_isByob", tv.into());
    reader_cache_closed(scope, this, rec);
    if let Some(wm_aux) = st_wm(scope, global, slot, 1) {
        wm_set(scope, wm_aux, this.into(), stream.into());
    }
    rv.set(this.into());
}

pub(crate) fn install_byob_interfaces<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    slot_v: Local<'s, v8::Value>,
    undef: Local<'s, v8::Value>,
    reader_method_cb: RawCb,
) {
    let mk_iface = |sc: &mut v8::PinScope<'s, '_>,
                    cb: RawCb,
                    name: &str,
                    len: i32,
                    data: Local<'s, v8::Value>| {
        let ctor = mk_ctor(sc, cb, name, len, data);
        let proto = get_prop(sc, ctor.into(), "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap();
        super::streams_qs_d1k::seal_ctor_proto(sc, global, ctor.into());
        set_prop(sc, global, name, ctor.into());
        let _ = call_global(sc, global, "_markNativeProto", &[proto.into()]);
        proto
    };

    let bc_proto = mk_iface(
        scope,
        cb_byte_ctrl_ctor,
        "ReadableByteStreamController",
        0,
        undef,
    );
    def_acc_data(
        scope,
        bc_proto,
        "byobRequest",
        cb_byte_ctrl_byob_req_get,
        None,
        Some(slot_v),
    );
    def_acc_data(
        scope,
        bc_proto,
        "desiredSize",
        cb_byte_ctrl_desired,
        None,
        Some(slot_v),
    );
    for (name, len, k) in [("close", 0, 0), ("enqueue", 1, 1), ("error", 1, 2)] {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | k).into();
        let f = mk_fn(scope, cb_byte_ctrl_method, name, len, d);
        set_prop(scope, bc_proto, name, f.into());
    }

    let req_proto = mk_iface(
        scope,
        cb_byob_req_ctor,
        "ReadableStreamBYOBRequest",
        0,
        undef,
    );
    def_acc_data(scope, req_proto, "view", cb_byob_req_view_get, None, None);
    for (name, len, k) in [("respond", 1, 0), ("respondWithNewView", 1, 1)] {
        let d: Local<v8::Value> = v8::Integer::new(scope, k).into();
        let f = mk_fn(scope, cb_byob_req_method, name, len, d);
        set_prop(scope, req_proto, name, f.into());
    }

    let rdr_proto = mk_iface(
        scope,
        cb_byob_reader_ctor,
        "ReadableStreamBYOBReader",
        1,
        slot_v,
    );
    for (name, len, k) in [("read", 1, 0), ("releaseLock", 0, 1), ("cancel", 0, 2)] {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | k).into();
        let f = mk_fn(scope, reader_method_cb, name, len, d);
        set_prop(scope, rdr_proto, name, f.into());
    }
    def_acc_data(
        scope,
        rdr_proto,
        "closed",
        cb_rs_reader_closed,
        None,
        Some(slot_v),
    );
}
