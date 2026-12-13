//! Phase D1j: Native WebCodecs `VideoFrame`.
//!
//! Replaces: `videoframe.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::event_hooks_d1j::is_instance_of_ctor;
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm};

pub(crate) fn videoframe_d1j_external_refs() -> [RawCb; 4] {
    [cb_vf_ctor, cb_vf_getter, cb_vf_method, cb_vf_copy_then]
}

// =========================================================================
// VideoFrame (videoframe.js)
// =========================================================================
// WeakMap slot stores a 17-element JS Array per VideoFrame instance:
//  0: fmt (String)
//  1: ts (Number)
//  2: dur (Number | Null)
//  3: cw (u32)
//  4: ch (u32)
//  5: vw (u32)
//  6: vh (u32)
//  7: dw (u32)
//  8: dh (u32)
//  9: rot (i32)
// 10: flip (Boolean)
// 11: cs (Object {fullRange, matrix, primaries, transfer})
// 12: bytes (Uint8Array)
// 13: closed (Boolean)
// 14: cr (DOMRectReadOnly | Null)
// 15: vr (DOMRectReadOnly | Null)
// 16: vcs (VideoColorSpace | Null)

#[derive(Clone, Copy)]
struct VfPlane {
    o: usize,
    s: usize,
    n: usize,
}

const MAX_VF_BYTES: usize = 256 * 1024 * 1024;

fn vf_planes_checked(fmt: &str, w: usize, h: usize) -> Option<Vec<VfPlane>> {
    let c2w = w.div_ceil(2);
    let c2h = h.div_ceil(2);
    let y = w.checked_mul(h)?;
    let planes = match fmt {
        "I420" => {
            let c = c2w.checked_mul(c2h)?;
            let o2 = y.checked_add(c)?;
            o2.checked_add(c)?;
            vec![
                VfPlane { o: 0, s: w, n: y },
                VfPlane { o: y, s: c2w, n: c },
                VfPlane {
                    o: o2,
                    s: c2w,
                    n: c,
                },
            ]
        }
        "I420A" => {
            let c = c2w.checked_mul(c2h)?;
            let o2 = y.checked_add(c)?;
            let o3 = o2.checked_add(c)?;
            o3.checked_add(y)?;
            vec![
                VfPlane { o: 0, s: w, n: y },
                VfPlane { o: y, s: c2w, n: c },
                VfPlane {
                    o: o2,
                    s: c2w,
                    n: c,
                },
                VfPlane { o: o3, s: w, n: y },
            ]
        }
        "I422" => {
            let c = c2w.checked_mul(h)?;
            let o2 = y.checked_add(c)?;
            o2.checked_add(c)?;
            vec![
                VfPlane { o: 0, s: w, n: y },
                VfPlane { o: y, s: c2w, n: c },
                VfPlane {
                    o: o2,
                    s: c2w,
                    n: c,
                },
            ]
        }
        "I444" => {
            let o2 = y.checked_mul(2)?;
            o2.checked_add(y)?;
            vec![
                VfPlane { o: 0, s: w, n: y },
                VfPlane { o: y, s: w, n: y },
                VfPlane { o: o2, s: w, n: y },
            ]
        }
        "NV12" => {
            let uv = w.checked_mul(c2h)?;
            y.checked_add(uv)?;
            vec![VfPlane { o: 0, s: w, n: y }, VfPlane { o: y, s: w, n: uv }]
        }
        _ => {
            let s = w.checked_mul(4)?;
            let n = y.checked_mul(4)?;
            vec![VfPlane { o: 0, s, n }]
        }
    };
    let total = planes.last().and_then(|p| p.o.checked_add(p.n))?;
    if total > MAX_VF_BYTES {
        return None;
    }
    Some(planes)
}

fn vf_ul(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<'_, v8::Value>,
    member: &str,
    init: &str,
) -> Option<u32> {
    let num = v.to_number(scope)?.value();
    let n = num.trunc();
    if n.is_nan() || n < 0.0 || n > 4_294_967_295.0 {
        let msg = format!(
            "Failed to construct 'VideoFrame': Failed to read the '{member}' property from '{init}': Value is outside the 'unsigned long' value range."
        );
        throw_type_error(scope, &msg);
        return None;
    }
    Some(n as u32)
}

fn vf_ull(
    scope: &mut v8::PinScope<'_, '_>,
    v: Local<'_, v8::Value>,
    member: &str,
    init: &str,
) -> Option<f64> {
    let num = v.to_number(scope)?.value();
    let n = num.trunc();
    if n.is_nan() || n < 0.0 {
        let msg = format!(
            "Failed to construct 'VideoFrame': Failed to read the '{member}' property from '{init}': Value is outside the 'unsigned long long' value range."
        );
        throw_type_error(scope, &msg);
        return None;
    }
    Some(n)
}

pub(super) use super::v8_util::read_slot_obj as vf_wm;

fn vf_guard<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let wm = vf_wm(scope, global, slot)?;
    let arr = wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok());
    if arr.is_none() {
        throw_type_error(scope, "Illegal invocation");
    }
    arr
}

fn vf_view_bytes(val: Local<'_, v8::Value>) -> Option<Vec<u8>> {
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
        let store = ab.get_backing_store();
        return Some(store.iter().map(|c| c.get()).collect());
    }
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(val) {
        let mut buf = vec![0u8; view.byte_length()];
        if !buf.is_empty() {
            view.copy_contents(&mut buf);
        }
        return Some(buf);
    }
    None
}

fn vf_make_u8<'s>(scope: &mut v8::PinScope<'s, '_>, data: &[u8]) -> Local<'s, v8::Uint8Array> {
    let ab = v8::ArrayBuffer::new(scope, data.len());
    if !data.is_empty() {
        let store = ab.get_backing_store();
        for (i, &b) in data.iter().enumerate() {
            store[i].set(b);
        }
    }
    v8::Uint8Array::new(scope, ab, 0, data.len()).unwrap()
}

fn vf_default_cs<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Object> {
    let cs = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let m = v8_str(scope, "rgb");
    let p = v8_str(scope, "bt709");
    let tr = v8_str(scope, "iec61966-2-1");
    set_prop(scope, cs, "fullRange", tv.into());
    set_prop(scope, cs, "matrix", m.into());
    set_prop(scope, cs, "primaries", p.into());
    set_prop(scope, cs, "transfer", tr.into());
    cs
}

fn vf_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p) = call_method(scope, pctor, "reject", &[err]) {
            return p;
        }
    }
    err
}

fn vf_dom_exc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) -> Local<'s, v8::Value> {
    if let Some(ctor) = get_prop(scope, global, "DOMException")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        if let Some(ex) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            return ex.into();
        }
    }
    let mv = v8_str(scope, msg);
    v8::Exception::error(scope, mv)
}

unsafe extern "C" fn cb_vf_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(scope,
            "Failed to construct 'VideoFrame': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() == 0 {
        throw_type_error(
            scope,
            "Failed to construct 'VideoFrame': 1 argument required, but only 0 present.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) = vf_wm(scope, global, slot) else {
        return;
    };

    const SRC: &str = "Failed to construct 'VideoFrame': The provided value is not of type '(CSSImageValue or HTMLCanvasElement or HTMLImageElement or HTMLVideoElement or ImageBitmap or OffscreenCanvas or SVGImageElement or VideoFrame)'.";
    let image = args.get(0);
    let options = args.get(1);

    let img_names = [
        "HTMLCanvasElement",
        "HTMLImageElement",
        "HTMLVideoElement",
        "ImageBitmap",
        "OffscreenCanvas",
        "SVGImageElement",
    ];
    let vf_ctor =
        get_prop(scope, global, "VideoFrame").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let is_vf = vf_ctor.is_some_and(|c| is_instance_of_ctor(scope, image, c));
    let is_img = is_vf
        || (image.is_object()
            && !image.is_null()
            && img_names.iter().any(|n| {
                get_prop(scope, global, n)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, image, c))
            }));
    let is_buf = image.is_array_buffer() || image.is_array_buffer_view();
    if !is_img && !is_buf {
        throw_type_error(scope, SRC);
        return;
    }

    let (opts, init_name): (Option<Local<v8::Object>>, &str) = if is_buf {
        if options.is_undefined() {
            throw_type_error(scope, SRC);
            return;
        }
        let Ok(o) = Local::<v8::Object>::try_from(options) else {
            throw_type_error(scope,
                "Failed to construct 'VideoFrame': The provided value is not of type 'VideoFrameBufferInit'.",
            );
            return;
        };
        if o.is_null() {
            throw_type_error(scope,
                "Failed to construct 'VideoFrame': The provided value is not of type 'VideoFrameBufferInit'.",
            );
            return;
        }
        (Some(o), "VideoFrameBufferInit")
    } else {
        let o = Local::<v8::Object>::try_from(options)
            .ok()
            .filter(|o| !o.is_null());
        (o, "VideoFrameInit")
    };

    let fmt: String;
    let ts: f64;
    let mut dur: Option<f64> = None;
    let mut cw: u32;
    let mut ch: u32;
    let vw: u32;
    let vh: u32;
    let dw: u32;
    let dh: u32;
    let mut rot: i32 = 0;
    let mut flip: bool = false;
    let mut cs = vf_default_cs(scope);
    let bytes: Local<v8::Uint8Array>;

    if is_vf {
        let Ok(img_obj) = Local::<v8::Object>::try_from(image) else {
            return;
        };
        let Some(src_arr) =
            wm_get(scope, wm, img_obj.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            throw_type_error(scope, SRC);
            return;
        };
        if src_arr
            .get_index(scope, 13)
            .is_some_and(|v| v.boolean_value(scope))
        {
            throw_dom_exception(
                scope,
                "Failed to construct 'VideoFrame': Cannot clone closed VideoFrame.",
                "InvalidStateError",
            );
            return;
        }
        fmt = src_arr
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        cw = src_arr
            .get_index(scope, 3)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        ch = src_arr
            .get_index(scope, 4)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        vw = src_arr
            .get_index(scope, 5)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        vh = src_arr
            .get_index(scope, 6)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        dw = src_arr
            .get_index(scope, 7)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        dh = src_arr
            .get_index(scope, 8)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        rot = src_arr
            .get_index(scope, 9)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        flip = src_arr
            .get_index(scope, 10)
            .is_some_and(|v| v.boolean_value(scope));
        if let Some(scs) = src_arr
            .get_index(scope, 11)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            cs = scs;
        }
        bytes = src_arr
            .get_index(scope, 12)
            .and_then(|v| Local::<v8::Uint8Array>::try_from(v).ok())
            .unwrap_or_else(|| vf_make_u8(scope, &[]));
        ts = if let Some(tv) = opts
            .and_then(|o| get_prop(scope, o, "timestamp"))
            .filter(|v| !v.is_undefined())
        {
            match tv.to_number(scope) {
                Some(n) => n.value().trunc(),
                None => return,
            }
        } else {
            src_arr
                .get_index(scope, 1)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0)
        };
        if let Some(dv) = opts
            .and_then(|o| get_prop(scope, o, "duration"))
            .filter(|v| !v.is_undefined())
        {
            let Some(d) = vf_ull(scope, dv, "duration", init_name) else {
                return;
            };
            dur = Some(d);
        } else {
            dur = src_arr
                .get_index(scope, 2)
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| v.number_value(scope));
        }
    } else if is_buf {
        let o = opts.unwrap();
        let Some(ch_v) = get_prop(scope, o, "codedHeight").filter(|v| !v.is_undefined()) else {
            throw_type_error(scope,
                "Failed to construct 'VideoFrame': Failed to read the 'codedHeight' property from 'VideoFrameBufferInit': Required member is undefined.",
            );
            return;
        };
        let Some(ch_u) = vf_ul(scope, ch_v, "codedHeight", init_name) else {
            return;
        };
        ch = ch_u;
        let Some(cw_v) = get_prop(scope, o, "codedWidth").filter(|v| !v.is_undefined()) else {
            throw_type_error(scope,
                "Failed to construct 'VideoFrame': Failed to read the 'codedWidth' property from 'VideoFrameBufferInit': Required member is undefined.",
            );
            return;
        };
        let Some(cw_u) = vf_ul(scope, cw_v, "codedWidth", init_name) else {
            return;
        };
        cw = cw_u;
        let Some(fmt_v) = get_prop(scope, o, "format").filter(|v| !v.is_undefined()) else {
            throw_type_error(scope,
                "Failed to construct 'VideoFrame': Failed to read the 'format' property from 'VideoFrameBufferInit': Required member is undefined.",
            );
            return;
        };
        fmt = fmt_v.to_rust_string_lossy(scope);
        if !matches!(
            fmt.as_str(),
            "I420" | "I420A" | "I422" | "I444" | "NV12" | "RGBA" | "RGBX" | "BGRA" | "BGRX"
        ) {
            let msg = format!(
                "Failed to construct 'VideoFrame': Failed to read the 'format' property from 'VideoFrameBufferInit': The provided value '{fmt}' is not a valid enum value of type VideoPixelFormat."
            );
            throw_type_error(scope, &msg);
            return;
        }
        if cw == 0 {
            throw_type_error(
                scope,
                "Failed to construct 'VideoFrame': codedWidth must be nonzero.",
            );
            return;
        }
        if ch == 0 {
            throw_type_error(
                scope,
                "Failed to construct 'VideoFrame': codedHeight must be nonzero.",
            );
            return;
        }
        let view = vf_view_bytes(image).unwrap_or_default();
        if let Some(vr) = get_prop(scope, o, "visibleRect")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let rd = |scope: &mut v8::PinScope<'_, '_>, k: &str| -> Option<i64> {
                let v = get_prop(scope, vr, k);
                let num = match v {
                    Some(x) if !x.is_undefined() => x.to_number(scope)?.value(),
                    _ => 0.0,
                };
                if !num.is_finite() || num < (i64::MIN as f64) || num >= (i64::MAX as f64) {
                    throw_type_error(
                        scope,
                        "Failed to construct 'VideoFrame': Invalid visibleRect.",
                    );
                    return None;
                }
                Some(num.floor() as i64)
            };
            let (Some(rx), Some(ry), Some(rw), Some(rh)) = (
                rd(scope, "x"),
                rd(scope, "y"),
                rd(scope, "width"),
                rd(scope, "height"),
            ) else {
                return;
            };
            if rx < 0 {
                throw_type_error(
                    scope,
                    "Failed to construct 'VideoFrame': Invalid visibleRect. x cannot be negative.",
                );
                return;
            }
            if ry < 0 {
                throw_type_error(
                    scope,
                    "Failed to construct 'VideoFrame': Invalid visibleRect. y cannot be negative.",
                );
                return;
            }
            let sx = (rx - (rx % 2)) as usize;
            let sy = (ry - (ry % 2)) as usize;
            if rw == 0 {
                throw_type_error(
                    scope,
                    "Failed to construct 'VideoFrame': Invalid visibleRect. width must be nonzero.",
                );
                return;
            }
            if rh == 0 {
                throw_type_error(scope,
                    "Failed to construct 'VideoFrame': Invalid visibleRect. height must be nonzero.",
                );
                return;
            }
            let rwu = rw.max(0) as usize;
            let rhu = rh.max(0) as usize;
            let sx_end = sx.saturating_add(rwu);
            if sx_end > cw as usize {
                let msg = format!(
                    "Failed to construct 'VideoFrame': Invalid visibleRect. right {sx_end} exceeds codedWidth {cw}."
                );
                throw_type_error(scope, &msg);
                return;
            }
            let sy_end = sy.saturating_add(rhu);
            if sy_end > ch as usize {
                let msg = format!(
                    "Failed to construct 'VideoFrame': Invalid visibleRect. bottom {sy_end} exceeds codedHeight {ch}."
                );
                throw_type_error(scope, &msg);
                return;
            }
            vw = rwu as u32;
            vh = rhu as u32;
            let (Some(src_p), Some(dst_p)) = (
                vf_planes_checked(&fmt, cw as usize, ch as usize),
                vf_planes_checked(&fmt, vw as usize, vh as usize),
            ) else {
                throw_type_error(
                    scope,
                    "Failed to construct 'VideoFrame': data is not large enough.",
                );
                return;
            };
            let need_p = src_p.last().map(|p| p.o + p.n).unwrap_or(0);
            if view.len() < need_p {
                throw_type_error(
                    scope,
                    "Failed to construct 'VideoFrame': data is not large enough.",
                );
                return;
            }
            let out_len = dst_p.last().map(|p| p.o + p.n).unwrap_or(0);
            let mut out = vec![0u8; out_len];
            let packed = matches!(fmt.as_str(), "RGBA" | "RGBX" | "BGRA" | "BGRX");
            for i in 0..dst_p.len() {
                let sub = !packed && i > 0 && fmt != "I444" && fmt != "NV12";
                let x_off = if packed {
                    sx * 4
                } else if sub {
                    sx >> 1
                } else {
                    sx
                };
                let y_off = if sub { sy >> 1 } else { sy };
                let rows = dst_p[i].n.checked_div(dst_p[i].s).unwrap_or(0);
                for r in 0..rows {
                    let from = src_p[i].o + x_off + (y_off + r) * src_p[i].s;
                    let to = dst_p[i].o + r * dst_p[i].s;
                    let len = dst_p[i].s;
                    if from + len <= view.len() && to + len <= out.len() {
                        out[to..to + len].copy_from_slice(&view[from..from + len]);
                    }
                }
            }
            bytes = vf_make_u8(scope, &out);
            cw = vw;
            ch = vh;
        } else {
            vw = cw;
            vh = ch;
            let Some(planes) = vf_planes_checked(&fmt, cw as usize, ch as usize) else {
                throw_type_error(
                    scope,
                    "Failed to construct 'VideoFrame': data is not large enough.",
                );
                return;
            };
            let need = planes.last().map(|p| p.o + p.n).unwrap_or(0);
            if view.len() < need {
                throw_type_error(
                    scope,
                    "Failed to construct 'VideoFrame': data is not large enough.",
                );
                return;
            }
            bytes = vf_make_u8(scope, &view[..need]);
        }
        let has_dw = get_prop(scope, o, "displayWidth").is_some_and(|v| !v.is_undefined());
        let has_dh = get_prop(scope, o, "displayHeight").is_some_and(|v| !v.is_undefined());
        if has_dw || has_dh {
            if !has_dw {
                throw_type_error(scope,
                    "Failed to construct 'VideoFrame': displayHeight specified without displayWidth.",
                );
                return;
            }
            if !has_dh {
                throw_type_error(scope,
                    "Failed to construct 'VideoFrame': displayWidth specified without displayHeight.",
                );
                return;
            }
            let dw_prop = get_prop(scope, o, "displayWidth").unwrap();
            let Some(dwu) = vf_ul(scope, dw_prop, "displayWidth", init_name) else {
                return;
            };
            let dh_prop = get_prop(scope, o, "displayHeight").unwrap();
            let Some(dhu) = vf_ul(scope, dh_prop, "displayHeight", init_name) else {
                return;
            };
            dw = dwu;
            dh = dhu;
        } else {
            dw = vw;
            dh = vh;
        }
        let Some(ts_v) = get_prop(scope, o, "timestamp").filter(|v| !v.is_undefined()) else {
            throw_type_error(
                scope,
                "Failed to construct 'VideoFrame': VideoFrameInit must provide timestamp",
            );
            return;
        };
        let Some(ts_n) = ts_v.to_number(scope) else {
            return;
        };
        ts = ts_n.value().trunc();
        if let Some(dv) = get_prop(scope, o, "duration").filter(|v| !v.is_undefined()) {
            let Some(d) = vf_ull(scope, dv, "duration", init_name) else {
                return;
            };
            dur = Some(d);
        }
    } else {
        let Some(ts_v) = opts
            .and_then(|o| get_prop(scope, o, "timestamp"))
            .filter(|v| !v.is_undefined())
        else {
            throw_type_error(
                scope,
                "Failed to construct 'VideoFrame': VideoFrameInit must provide timestamp",
            );
            return;
        };
        let Some(ts_n) = ts_v.to_number(scope) else {
            return;
        };
        ts = ts_n.value().trunc();
        if let Some(dv) = opts
            .and_then(|o| get_prop(scope, o, "duration"))
            .filter(|v| !v.is_undefined())
        {
            let Some(d) = vf_ull(scope, dv, "duration", init_name) else {
                return;
            };
            dur = Some(d);
        }
        let alpha_discard = opts
            .and_then(|o| get_prop(scope, o, "alpha"))
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "discard");
        fmt = if alpha_discard { "BGRX" } else { "BGRA" }.to_string();
        let Ok(img_obj) = Local::<v8::Object>::try_from(image) else {
            return;
        };
        cw = get_prop(scope, img_obj, "width")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        ch = get_prop(scope, img_obj, "height")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        if cw == 0 {
            throw_type_error(
                scope,
                "Failed to construct 'VideoFrame': codedWidth must be nonzero.",
            );
            return;
        }
        if ch == 0 {
            throw_type_error(
                scope,
                "Failed to construct 'VideoFrame': codedHeight must be nonzero.",
            );
            return;
        }
        vw = cw;
        vh = ch;
        dw = cw;
        dh = ch;
        const MAX_VIDEO_FRAME_BYTES: usize = 64 * 1024 * 1024;
        let Some(byte_len) = (cw as usize)
            .checked_mul(ch as usize)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n <= MAX_VIDEO_FRAME_BYTES)
        else {
            throw_type_error(
                scope,
                "Failed to construct 'VideoFrame': Requested frame size exceeds maximum.",
            );
            return;
        };
        let mut bgra = vec![0u8; byte_len];
        if get_prop(scope, img_obj, "getContext").is_some_and(|v| v.is_function()) {
            let s2d = v8_str(scope, "2d");
            if let Some(ctx) = call_method(scope, img_obj, "getContext", &[s2d.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if get_prop(scope, ctx, "getImageData").is_some_and(|v| v.is_function()) {
                    let z = v8::Integer::new(scope, 0);
                    let wc = v8::Integer::new_from_unsigned(scope, cw);
                    let hc = v8::Integer::new_from_unsigned(scope, ch);
                    if let Some(idata) = call_method(
                        scope,
                        ctx,
                        "getImageData",
                        &[z.into(), z.into(), wc.into(), hc.into()],
                    )
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if let Some(d_val) = get_prop(scope, idata, "data") {
                            if let Some(rgba) = vf_view_bytes(d_val) {
                                let px = ((cw as usize) * (ch as usize)).min(rgba.len() / 4);
                                for i in 0..px {
                                    bgra[i * 4] = rgba[i * 4 + 2];
                                    bgra[i * 4 + 1] = rgba[i * 4 + 1];
                                    bgra[i * 4 + 2] = rgba[i * 4];
                                    bgra[i * 4 + 3] = rgba[i * 4 + 3];
                                }
                            }
                        }
                    }
                }
            }
        }
        bytes = vf_make_u8(scope, &bgra);
    }

    if let Some(rv_val) = opts
        .and_then(|o| get_prop(scope, o, "rotation"))
        .filter(|v| !v.is_undefined())
    {
        if let Some(n) = rv_val.to_number(scope).map(|x| x.value().trunc()) {
            let mut best = 0i32;
            for k in [0i32, 90, 180, 270] {
                if (k as f64 - n).abs() <= (best as f64 - n).abs() {
                    best = k;
                }
            }
            rot = best;
        }
    }
    if let Some(fv) = opts
        .and_then(|o| get_prop(scope, o, "flip"))
        .filter(|v| !v.is_undefined())
    {
        flip = fv.boolean_value(scope);
    }
    if let Some(c) = opts
        .and_then(|o| get_prop(scope, o, "colorSpace"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|o| !o.is_null())
    {
        let ncs = v8::Object::new(scope);
        let fr = match get_prop(scope, c, "fullRange") {
            Some(v) if !v.is_null_or_undefined() => v.boolean_value(scope),
            _ => true,
        };
        let frv = v8::Boolean::new(scope, fr);
        let mat = get_prop(scope, c, "matrix")
            .filter(|v| !v.is_null_or_undefined())
            .unwrap_or_else(|| v8_str(scope, "rgb").into());
        let pri = get_prop(scope, c, "primaries")
            .filter(|v| !v.is_null_or_undefined())
            .unwrap_or_else(|| v8_str(scope, "bt709").into());
        let tra = get_prop(scope, c, "transfer")
            .filter(|v| !v.is_null_or_undefined())
            .unwrap_or_else(|| v8_str(scope, "iec61966-2-1").into());
        set_prop(scope, ncs, "fullRange", frv.into());
        set_prop(scope, ncs, "matrix", mat);
        set_prop(scope, ncs, "primaries", pri);
        set_prop(scope, ncs, "transfer", tra);
        cs = ncs;
    }

    let rec = v8::Array::new(scope, 17);
    let fv_s = v8_str(scope, &fmt);
    let tsv = v8::Number::new(scope, ts);
    let durv: Local<v8::Value> = match dur {
        Some(d) => v8::Number::new(scope, d).into(),
        None => v8::null(scope).into(),
    };
    let cwv = v8::Integer::new_from_unsigned(scope, cw);
    let chv = v8::Integer::new_from_unsigned(scope, ch);
    let vwv = v8::Integer::new_from_unsigned(scope, vw);
    let vhv = v8::Integer::new_from_unsigned(scope, vh);
    let dwv = v8::Integer::new_from_unsigned(scope, dw);
    let dhv = v8::Integer::new_from_unsigned(scope, dh);
    let rotv = v8::Integer::new(scope, rot);
    let flipv = v8::Boolean::new(scope, flip);
    let closedv = v8::Boolean::new(scope, false);
    let nv = v8::null(scope);
    rec.set_index(scope, 0, fv_s.into());
    rec.set_index(scope, 1, tsv.into());
    rec.set_index(scope, 2, durv);
    rec.set_index(scope, 3, cwv.into());
    rec.set_index(scope, 4, chv.into());
    rec.set_index(scope, 5, vwv.into());
    rec.set_index(scope, 6, vhv.into());
    rec.set_index(scope, 7, dwv.into());
    rec.set_index(scope, 8, dhv.into());
    rec.set_index(scope, 9, rotv.into());
    rec.set_index(scope, 10, flipv.into());
    rec.set_index(scope, 11, cs.into());
    rec.set_index(scope, 12, bytes.into());
    rec.set_index(scope, 13, closedv.into());
    rec.set_index(scope, 14, nv.into());
    rec.set_index(scope, 15, nv.into());
    rec.set_index(scope, 16, nv.into());

    let this = args.this();
    wm_set(scope, wm, this.into(), rec.into());
    rv.set(this.into());
}

unsafe extern "C" fn cb_vf_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 4, packed & 15);
    let global = scope.get_current_context().global(scope);
    let Some(rec) = vf_guard(scope, global, slot, args.this()) else {
        return;
    };
    let closed = rec
        .get_index(scope, 13)
        .is_some_and(|v| v.boolean_value(scope));
    match kind {
        0 => rv.set(if closed {
            v8::null(scope).into()
        } else {
            rec.get_index(scope, 0)
                .unwrap_or_else(|| v8::null(scope).into())
        }),
        1 => rv.set(
            rec.get_index(scope, 1)
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
        ),
        2 => rv.set(
            rec.get_index(scope, 2)
                .unwrap_or_else(|| v8::null(scope).into()),
        ),
        3..=9 => {
            if closed {
                rv.set(v8::Integer::new(scope, 0).into());
            } else {
                rv.set(
                    rec.get_index(scope, kind as u32)
                        .unwrap_or_else(|| v8::Integer::new(scope, 0).into()),
                );
            }
        }
        10 => {
            if closed {
                rv.set(v8::Boolean::new(scope, false).into());
            } else {
                rv.set(
                    rec.get_index(scope, 10)
                        .unwrap_or_else(|| v8::Boolean::new(scope, false).into()),
                );
            }
        }
        11 | 12 => {
            if closed {
                rv.set(v8::null(scope).into());
                return;
            }
            let cache_i = if kind == 11 { 14 } else { 15 };
            if let Some(c) = rec.get_index(scope, cache_i).filter(|v| !v.is_null()) {
                rv.set(c);
                return;
            }
            let wi = if kind == 11 { 3 } else { 5 };
            let hi = if kind == 11 { 4 } else { 6 };
            let w = rec
                .get_index(scope, wi)
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let h = rec
                .get_index(scope, hi)
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            if let Some(ctor) = get_prop(scope, global, "DOMRectReadOnly")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let z = v8::Integer::new(scope, 0);
                if let Some(r) = ctor.new_instance(scope, &[z.into(), z.into(), w, h]) {
                    rec.set_index(scope, cache_i, r.into());
                    rv.set(r.into());
                }
            }
        }
        13 => {
            let Some(vcs_ctor) = get_prop(scope, global, "VideoColorSpace")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            if closed {
                let init = v8::Object::new(scope);
                let nv = v8::null(scope);
                set_prop(scope, init, "fullRange", nv.into());
                set_prop(scope, init, "matrix", nv.into());
                set_prop(scope, init, "primaries", nv.into());
                set_prop(scope, init, "transfer", nv.into());
                if let Some(v) = vcs_ctor.new_instance(scope, &[init.into()]) {
                    rv.set(v.into());
                }
                return;
            }
            if let Some(c) = rec.get_index(scope, 16).filter(|v| !v.is_null()) {
                rv.set(c);
                return;
            }
            let cs = rec
                .get_index(scope, 11)
                .unwrap_or_else(|| vf_default_cs(scope).into());
            if let Some(v) = vcs_ctor.new_instance(scope, &[cs]) {
                rec.set_index(scope, 16, v.into());
                rv.set(v.into());
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_vf_copy_then(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(out), Some(src), Some(planes_arr)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
    ) else {
        return;
    };
    let len = planes_arr.length();
    let res = v8::Array::new(scope, len as i32);
    for i in 0..len {
        if let Some(po) = planes_arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let o = po
                .get_index(scope, 0)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let s = po
                .get_index(scope, 1)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let n = po
                .get_index(scope, 2)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let vo = v8::Integer::new_from_unsigned(scope, o);
            let ve = v8::Integer::new_from_unsigned(scope, o.saturating_add(n));
            if let Some(sub) = call_method(scope, src, "subarray", &[vo.into(), ve.into()]) {
                let _ = call_method(scope, out, "set", &[sub, vo.into()]);
            }
            let item = v8::Object::new(scope);
            let vs = v8::Integer::new_from_unsigned(scope, s);
            set_prop(scope, item, "offset", vo.into());
            set_prop(scope, item, "stride", vs.into());
            res.set_index(scope, i, item.into());
        }
    }
    rv.set(res.into());
}

unsafe extern "C" fn cb_vf_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 3, packed & 7);
    let global = scope.get_current_context().global(scope);
    let Some(rec) = vf_guard(scope, global, slot, args.this()) else {
        return;
    };
    let closed = rec
        .get_index(scope, 13)
        .is_some_and(|v| v.boolean_value(scope));
    match kind {
        // 0: allocationSize()
        0 => {
            if closed {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'allocationSize' on 'VideoFrame': VideoFrame is closed.",
                    "InvalidStateError",
                );
                return;
            }
            let fmt = rec
                .get_index(scope, 0)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let vw = rec
                .get_index(scope, 5)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let vh = rec
                .get_index(scope, 6)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let sz = vf_planes_checked(&fmt, vw as usize, vh as usize)
                .and_then(|p| p.last().map(|x| x.o + x.n))
                .unwrap_or(0);
            rv.set(v8::Number::new(scope, sz as f64).into());
        }
        // 1: metadata()
        1 => {
            if closed {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'metadata' on 'VideoFrame': VideoFrame is closed.",
                    "InvalidStateError",
                );
                return;
            }
            rv.set(v8::Object::new(scope).into());
        }
        // 2: clone()
        2 => {
            if closed {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'clone' on 'VideoFrame': Cannot clone closed VideoFrame.",
                    "InvalidStateError",
                );
                return;
            }
            let Some(wm) = vf_wm(scope, global, slot) else {
                return;
            };
            let c = v8::Object::new(scope);
            if let Some(p) = get_prop(scope, global, "VideoFrame")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ctor| get_prop(scope, ctor, "prototype"))
            {
                c.set_prototype(scope, p);
            }
            let nrec = v8::Array::new(scope, 17);
            for i in 0..13 {
                if let Some(v) = rec.get_index(scope, i) {
                    nrec.set_index(scope, i, v);
                }
            }
            let fv = v8::Boolean::new(scope, false);
            let nv = v8::null(scope);
            nrec.set_index(scope, 13, fv.into());
            nrec.set_index(scope, 14, nv.into());
            nrec.set_index(scope, 15, nv.into());
            nrec.set_index(scope, 16, nv.into());
            wm_set(scope, wm, c.into(), nrec.into());
            rv.set(c.into());
        }
        // 3: copyTo(dst)
        3 => {
            let dst = args.get(0);
            if !dst.is_array_buffer()
                && !dst.is_shared_array_buffer()
                && !dst.is_array_buffer_view()
            {
                let msg = v8_str(
                    scope,
                    "Failed to execute 'copyTo' on 'VideoFrame': The provided value is not of type '([AllowShared] ArrayBuffer or [AllowShared] ArrayBufferView)'.",
                );
                let err = v8::Exception::type_error(scope, msg);
                rv.set(vf_reject(scope, global, err));
                return;
            }
            if closed {
                let err = vf_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'copyTo' on 'VideoFrame': Cannot copy closed VideoFrame.",
                    "InvalidStateError",
                );
                rv.set(vf_reject(scope, global, err));
                return;
            }
            let fmt = rec
                .get_index(scope, 0)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let vw = rec
                .get_index(scope, 5)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let vh = rec
                .get_index(scope, 6)
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let Some(planes) = vf_planes_checked(&fmt, vw as usize, vh as usize) else {
                let msg = v8_str(
                    scope,
                    "Failed to execute 'copyTo' on 'VideoFrame': destination is not large enough.",
                );
                let err = v8::Exception::type_error(scope, msg);
                rv.set(vf_reject(scope, global, err));
                return;
            };
            let need = planes.last().map(|p| p.o + p.n).unwrap_or(0);
            let (dst_len, buf_val, byte_off) = if let Ok(ab) =
                Local::<v8::ArrayBuffer>::try_from(dst)
            {
                if ab.was_detached() {
                    let msg = v8_str(
                        scope,
                        "Failed to execute 'copyTo' on 'VideoFrame': Cannot copy to a detached ArrayBuffer.",
                    );
                    let err = v8::Exception::type_error(scope, msg);
                    rv.set(vf_reject(scope, global, err));
                    return;
                }
                (ab.byte_length(), dst, 0usize)
            } else if let Ok(sab) = Local::<v8::SharedArrayBuffer>::try_from(dst) {
                (sab.byte_length(), dst, 0usize)
            } else if let Ok(v) = Local::<v8::ArrayBufferView>::try_from(dst) {
                if let Some(ab) = v.buffer(scope) {
                    if ab.was_detached() {
                        let msg = v8_str(
                            scope,
                            "Failed to execute 'copyTo' on 'VideoFrame': Cannot copy to a detached ArrayBuffer.",
                        );
                        let err = v8::Exception::type_error(scope, msg);
                        rv.set(vf_reject(scope, global, err));
                        return;
                    }
                }
                let bv = Local::<v8::Object>::try_from(dst)
                    .ok()
                    .and_then(|o| get_prop(scope, o, "buffer"))
                    .unwrap_or(dst);
                (v.byte_length(), bv, v.byte_offset())
            } else {
                (0, dst, 0)
            };
            if dst_len < need {
                let msg = v8_str(
                    scope,
                    "Failed to execute 'copyTo' on 'VideoFrame': destination is not large enough.",
                );
                let err = v8::Exception::type_error(scope, msg);
                rv.set(vf_reject(scope, global, err));
                return;
            }
            let Some(u8_ctor) = get_prop(scope, global, "Uint8Array")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let off_v = v8::Number::new(scope, byte_off as f64);
            let len_v = v8::Number::new(scope, need as f64);
            let out_res = {
                v8::tc_scope!(let tc, scope);
                match u8_ctor.new_instance(tc, &[buf_val, off_v.into(), len_v.into()]) {
                    Some(arr) => Ok(arr),
                    None => {
                        let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                        tc.reset();
                        Err(ex)
                    }
                }
            };
            let out = match out_res {
                Ok(arr) => arr,
                Err(ex) => {
                    rv.set(vf_reject(scope, global, ex));
                    return;
                }
            };
            let src = rec
                .get_index(scope, 12)
                .unwrap_or_else(|| vf_make_u8(scope, &[]).into());
            let parr = v8::Array::new(scope, planes.len() as i32);
            for (i, p) in planes.iter().enumerate() {
                let item = v8::Array::new(scope, 3);
                let vo = v8::Integer::new_from_unsigned(scope, p.o as u32);
                let vs = v8::Integer::new_from_unsigned(scope, p.s as u32);
                let vn = v8::Integer::new_from_unsigned(scope, p.n as u32);
                item.set_index(scope, 0, vo.into());
                item.set_index(scope, 1, vs.into());
                item.set_index(scope, 2, vn.into());
                parr.set_index(scope, i as u32, item.into());
            }
            if let Some(pctor) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(pr) = call_method(scope, pctor, "resolve", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let ctx = v8::Array::new(scope, 3);
                    ctx.set_index(scope, 0, out.into());
                    ctx.set_index(scope, 1, src);
                    ctx.set_index(scope, 2, parr.into());
                    let cb = mk_fn(scope, cb_vf_copy_then, "", 0, ctx.into());
                    if let Some(res) = call_method(scope, pr, "then", &[cb.into()]) {
                        rv.set(res);
                    }
                }
            }
        }
        // 4: close()
        4 => {
            let tv = v8::Boolean::new(scope, true);
            let nv = v8::null(scope);
            rec.set_index(scope, 13, tv.into());
            rec.set_index(scope, 14, nv.into());
            rec.set_index(scope, 15, nv.into());
            rec.set_index(scope, 16, nv.into());
        }
        _ => {}
    }
}

pub fn install_videoframe(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let wm = new_wm(scope, global).unwrap();
    let slot = alloc_patch_slot(scope, global, wm.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let ctor = mk_ctor(scope, cb_vf_ctor, "VideoFrame", 2, slot_v);
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();

    let getters = [
        ("format", 0),
        ("timestamp", 1),
        ("duration", 2),
        ("codedWidth", 3),
        ("codedHeight", 4),
        ("displayWidth", 7),
        ("displayHeight", 8),
        ("rotation", 9),
        ("flip", 10),
        ("codedRect", 11),
        ("visibleRect", 12),
        ("colorSpace", 13),
    ];
    for (name, kind) in getters {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 4) | kind).into();
        def_acc_data(scope, proto, name, cb_vf_getter, None, Some(d));
    }

    let methods = [
        ("allocationSize", 0, 0),
        ("metadata", 0, 1),
        ("clone", 0, 2),
        ("copyTo", 1, 3),
        ("close", 0, 4),
    ];
    for (name, len, kind) in methods {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 3) | kind).into();
        let f = mk_fn(scope, cb_vf_method, name, len, d);
        set_prop(scope, proto, name, f.into());
    }
    set_prop(scope, global, "VideoFrame", ctor.into());
}
