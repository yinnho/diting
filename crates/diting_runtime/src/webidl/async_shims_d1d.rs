//! Native Rust implementations of 4 async/observer/messaging JS files (Phase D1d):
//! - `fetch_probe.js` (`__fetchKeySeq`, `__inflightFetches`, `__probeInflightFetches`,
//!   `__armFetchProbeHeartbeat`, `__diting_settle_quiet`)
//! - `filereader.js` (`FileReader`)
//! - `resize_observer.js` (`ResizeObserver`)
//! - `broadcastchannel.js` (`BroadcastChannel`)

use super::broadcast_channel_d1d::{
    cb_bc_close, cb_bc_ctor, cb_bc_deliver, cb_bc_fire, cb_bc_post_message, cb_ro_ctor,
    cb_ro_disconnect, cb_ro_fire_for, cb_ro_microtask, cb_ro_observe, cb_ro_timer, cb_ro_unobserve,
};
pub use super::broadcast_channel_d1d::{install_broadcastchannel, install_resize_observer};
use super::convert::throw_dom_exception;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{alloc_patch_slot, define_accessor, proto_of, read_patch_slot};
use super::value_families::reflect_construct;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn async_shims_d1d_external_refs() -> [RawCb; 21] {
    [
        cb_probe_inflight_fetches,
        cb_arm_fetch_probe,
        cb_settle_quiet,
        cb_fr_ctor,
        cb_fr_tag,
        cb_fr_read_as,
        cb_fr_read_tick,
        cb_fr_abort,
        cb_fr_fire,
        cb_ro_ctor,
        cb_ro_fire_for,
        cb_ro_observe,
        cb_ro_microtask,
        cb_ro_timer,
        cb_ro_unobserve,
        cb_ro_disconnect,
        cb_bc_ctor,
        cb_bc_post_message,
        cb_bc_deliver,
        cb_bc_fire,
        cb_bc_close,
    ]
}

pub(super) fn call_hide_own(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    target: Local<v8::Value>,
) {
    let hk = v8::String::new(scope, "__hideOwn").unwrap();
    if let Some(hf) = global
        .get(scope, hk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = hf.call(scope, global.into(), &[target]);
    }
}

pub(super) fn call_def_hidden(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    target: Local<v8::Object>,
    key: &str,
    val: Local<v8::Value>,
) {
    let dk = v8::String::new(scope, "__def").unwrap();
    let ks = v8::String::new(scope, key).unwrap();
    if let Some(df) = global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = df.call(scope, global.into(), &[target.into(), ks.into(), val]);
    } else {
        let _ = target.define_own_property(scope, ks.into(), val, PropertyAttribute::DONT_ENUM);
    }
}

pub(super) fn call_acc_helper(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    helper_name: &str,
    ctor: Local<v8::Function>,
    names: &[&str],
) {
    let hk = v8::String::new(scope, helper_name).unwrap();
    if let Some(hf) = global
        .get(scope, hk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let arr = v8::Array::new(scope, names.len() as i32);
        for (i, &n) in names.iter().enumerate() {
            let s = v8::String::new(scope, n).unwrap();
            arr.set_index(scope, i as u32, s.into());
        }
        let _ = hf.call(scope, global.into(), &[ctor.into(), arr.into()]);
    }
}

// ---------------------------------------------------------------------------
// 1. fetch_probe.js
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_probe_inflight_fetches(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let mk = v8::String::new(scope, "__inflightFetches").unwrap();
    let Some(map) = global
        .get(scope, mk.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    if map.size() == 0 {
        return;
    }
    let ok = v8::String::new(scope, "_OPS").unwrap();
    let tk = v8::String::new(scope, "op_fetch_take").unwrap();
    let Some(ops) = global
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(take_fn) = ops
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let fsk = v8::String::new(scope, "_fetchStage").unwrap();
    let stage_fn = global
        .get(scope, fsk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let flat = map.as_array(scope);
    let pairs = flat.length() / 2;
    let rejk = v8::String::new(scope, "rejectOuter").unwrap();
    let resk = v8::String::new(scope, "resolveOuter").unwrap();
    for i in 0..pairs {
        let Some(key) = flat.get_index(scope, i * 2) else {
            continue;
        };
        let raw_opt = {
            v8::tc_scope!(let tc, scope);
            let r = take_fn
                .call(tc, ops.into(), &[key])
                .map(|v| v.to_rust_string_lossy(tc));
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                r
            }
        };
        let Some(raw) = raw_opt else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        let ent = map
            .get(scope, key)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let _ = map.delete(scope, key);
        let Some(ent) = ent else {
            continue;
        };
        if raw.as_bytes()[0] == 0 {
            if let Some(sf) = stage_fn {
                let tag = v8::String::new(scope, "takerej").unwrap();
                let _ = sf.call(scope, global.into(), &[tag.into(), key]);
            }
            if let Some(rf) = ent
                .get(scope, rejk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let msg_s = if raw.len() > 1 {
                    &raw[1..]
                } else {
                    "fetch settlement lost"
                };
                let ms = v8::String::new(scope, msg_s).unwrap();
                let err = v8::Exception::type_error(scope, ms);
                let _ = rf.call(scope, ent.into(), &[err]);
            }
        } else {
            if let Some(sf) = stage_fn {
                let tag = v8::String::new(scope, "takeok").unwrap();
                let _ = sf.call(scope, global.into(), &[tag.into(), key]);
            }
            if let Some(rf) = ent
                .get(scope, resk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let rs = v8::String::new(scope, &raw).unwrap();
                let _ = rf.call(scope, ent.into(), &[rs.into()]);
            }
        }
    }
}

unsafe extern "C" fn cb_arm_fetch_probe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot_idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(cell) =
        read_patch_slot(scope, global, slot_idx).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let already = cell
        .get_index(scope, 0)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if already {
        return;
    }
    let sik = v8::String::new(scope, "setInterval").unwrap();
    let pk = v8::String::new(scope, "__probeInflightFetches").unwrap();
    if let (Some(sif), Some(pf)) = (
        global
            .get(scope, sik.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        global.get(scope, pk.into()),
    ) {
        let ms = v8::Integer::new(scope, 5000);
        if let Some(tid) = sif.call(scope, global.into(), &[pf, ms.into()]) {
            cell.set_index(scope, 0, tid);
        }
    }
}

unsafe extern "C" fn cb_settle_quiet(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let mk = v8::String::new(scope, "__inflightFetches").unwrap();
    if let Some(map) = global
        .get(scope, mk.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        if map.size() > 0 {
            rv.set(v8::Boolean::new(scope, false).into());
            return;
        }
    }
    let ifk = v8::String::new(scope, "__diting_inflightIframes").unwrap();
    if global
        .get(scope, ifk.into())
        .and_then(|v| v.number_value(scope))
        .is_some_and(|n| n.is_finite() && n > 0.0)
    {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    }
    let mtk = v8::String::new(scope, "__MT_STATE").unwrap();
    let Some(s) = global
        .get(scope, mtk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| f.call(scope, global.into(), &[]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    for flag in ["depth", "armed", "qlen"] {
        let k = v8::String::new(scope, flag).unwrap();
        if s.get(scope, k.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            rv.set(v8::Boolean::new(scope, false).into());
            return;
        }
    }
    let wk = v8::String::new(scope, "wheel").unwrap();
    let Some(w) = s
        .get(scope, wk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    };
    let hk = v8::String::new(scope, "heap").unwrap();
    if !w
        .get(scope, hk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    let ak = v8::String::new(scope, "armedIn").unwrap();
    let quiet = match w.get(scope, ak.into()) {
        None => true,
        Some(v) if v.is_null_or_undefined() => true,
        Some(v) => {
            let win = args
                .get(0)
                .number_value(scope)
                .filter(|n| !n.is_nan())
                .unwrap_or(0.0);
            match v.number_value(scope).filter(|n| !n.is_nan()) {
                Some(armed_in) => armed_in > win,
                None => true,
            }
        }
    };
    rv.set(v8::Boolean::new(scope, quiet).into());
}

pub fn install_fetch_probe(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let z = v8::Integer::new(scope, 0);
    let map = v8::Map::new(scope);
    install_hidden_val(scope, global, "__fetchKeySeq", z.into());
    install_hidden_val(scope, global, "__inflightFetches", map.into());
    if let Some(pf) = make_native_fn(
        scope,
        cb_probe_inflight_fetches,
        "__probeInflightFetches",
        0,
        None,
    ) {
        install_hidden_val(scope, global, "__probeInflightFetches", pf.into());
    }
    let cell = v8::Array::new(scope, 1);
    let slot = alloc_patch_slot(scope, global, cell.into());
    let smi = v8::Integer::new(scope, slot);
    if let Some(af) = make_native_fn(
        scope,
        cb_arm_fetch_probe,
        "__armFetchProbeHeartbeat",
        0,
        Some(smi.into()),
    ) {
        install_hidden_val(scope, global, "__armFetchProbeHeartbeat", af.into());
    }
    if let Some(sq) = make_native_fn(scope, cb_settle_quiet, "__diting_settle_quiet", 1, None) {
        let k = v8::String::new(scope, "__diting_settle_quiet").unwrap();
        global.set(scope, k.into(), sq.into());
    }
}

// ---------------------------------------------------------------------------
// 2. filereader.js (FileReader)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_fr_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let nt = args.new_target();
    let Some(inst_v) = reflect_construct(scope, global, "EventTarget", &[], nt) else {
        return;
    };
    let Ok(inst) = Local::<v8::Object>::try_from(inst_v) else {
        return;
    };
    let nv = v8::null(scope);
    let z = v8::Integer::new(scope, 0);
    call_def_hidden(scope, global, inst, "_result", nv.into());
    call_def_hidden(scope, global, inst, "_error", nv.into());
    call_def_hidden(scope, global, inst, "_readyState", z.into());
    call_def_hidden(scope, global, inst, "_readSeq", z.into());
    for h in [
        "onloadstart",
        "onprogress",
        "onload",
        "onabort",
        "onerror",
        "onloadend",
    ] {
        let hk = v8::String::new(scope, h).unwrap();
        inst.set(scope, hk.into(), nv.into());
    }
    call_hide_own(scope, global, inst.into());
    ReturnValue::from_function_callback_info(info).set(inst.into());
}

unsafe extern "C" fn cb_fr_tag(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let s = v8::String::new(scope, "FileReader").unwrap();
    ReturnValue::from_function_callback_info(info).set(s.into());
}

fn fr_fire(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    this: Local<v8::Object>,
    ev_type: &str,
) {
    fr_fire_progress(scope, global, this, ev_type, false, 0, 0);
}

fn fr_fire_progress(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    this: Local<v8::Object>,
    ev_type: &str,
    length_computable: bool,
    loaded: u32,
    total: u32,
) {
    let pek = v8::String::new(scope, "ProgressEvent").unwrap();
    let dk = v8::String::new(scope, "dispatchEvent").unwrap();
    if let (Some(pc), Some(df)) = (
        global
            .get(scope, pek.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        this.get(scope, dk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        let ts = v8::String::new(scope, ev_type).unwrap();
        let init = v8::Object::new(scope);
        let lck = v8::String::new(scope, "lengthComputable").unwrap();
        let ldk = v8::String::new(scope, "loaded").unwrap();
        let tlk = v8::String::new(scope, "total").unwrap();
        let lc_v = v8::Boolean::new(scope, length_computable);
        let ld_v = v8::Number::new(scope, f64::from(loaded));
        let tl_v = v8::Number::new(scope, f64::from(total));
        init.set(scope, lck.into(), lc_v.into());
        init.set(scope, ldk.into(), ld_v.into());
        init.set(scope, tlk.into(), tl_v.into());
        if let Some(ev) = pc.new_instance(scope, &[ts.into(), init.into()]) {
            let _ = df.call(scope, this.into(), &[ev.into()]);
        }
    }
}

fn fr_seq_matches(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>, seq: i32) -> bool {
    let rsk = v8::String::new(scope, "readyState").unwrap();
    let sqk = v8::String::new(scope, "_readSeq").unwrap();
    this.get(scope, rsk.into())
        .and_then(|v| v.int32_value(scope))
        == Some(1)
        && this
            .get(scope, sqk.into())
            .and_then(|v| v.int32_value(scope))
            == Some(seq)
}

unsafe extern "C" fn cb_fr_fire(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let t = args.get(0).to_rust_string_lossy(scope);
    fr_fire(scope, global, args.this(), &t);
}

unsafe extern "C" fn cb_fr_read_tick(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(pack) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(this) = pack
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let seq = pack
        .get_index(scope, 4)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if !fr_seq_matches(scope, this, seq) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let blob_v = pack
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let kind = pack
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let enc_v = pack
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let bytes: Local<v8::Value> = Local::<v8::Object>::try_from(blob_v)
        .ok()
        .and_then(|b| {
            let bk = v8::String::new(scope, "_bytes").unwrap();
            b.get(scope, bk.into()).filter(|v| v.boolean_value(scope))
        })
        .unwrap_or_else(|| {
            let uk = v8::String::new(scope, "Uint8Array").unwrap();
            global
                .get(scope, uk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| {
                    let z = v8::Integer::new(scope, 0);
                    c.new_instance(scope, &[z.into()])
                })
                .map(Into::into)
                .unwrap_or_else(|| v8::undefined(scope).into())
        });
    let total = Local::<v8::Object>::try_from(blob_v)
        .ok()
        .and_then(|b| {
            let sk = v8::String::new(scope, "size").unwrap();
            b.get(scope, sk.into()).and_then(|v| v.uint32_value(scope))
        })
        .or_else(|| {
            Local::<v8::Object>::try_from(bytes).ok().and_then(|u| {
                let lk = v8::String::new(scope, "byteLength").unwrap();
                u.get(scope, lk.into()).and_then(|v| v.uint32_value(scope))
            })
        })
        .unwrap_or(0);
    fr_fire_progress(scope, global, this, "loadstart", true, 0, total);
    if !fr_seq_matches(scope, this, seq) {
        return;
    }
    let mut had_error = false;
    {
        v8::tc_scope!(let tc, scope);
        let res_opt: Option<Local<v8::Value>> = match kind {
            0 => {
                // text
                let tdk = v8::String::new(tc, "TextDecoder").unwrap();
                let enc_arg = if enc_v.boolean_value(tc) {
                    enc_v
                } else {
                    v8::String::new(tc, "utf-8").unwrap().into()
                };
                global
                    .get(tc, tdk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|c| c.new_instance(tc, &[enc_arg]))
                    .and_then(|td| {
                        let dk = v8::String::new(tc, "decode").unwrap();
                        let df = Local::<v8::Function>::try_from(td.get(tc, dk.into())?).ok()?;
                        df.call(tc, td.into(), &[bytes])
                    })
            }
            1 => {
                // binary
                let bk = v8::String::new(tc, "_bytesToBinaryString").unwrap();
                global
                    .get(tc, bk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|f| f.call(tc, global.into(), &[bytes]))
            }
            2 => {
                // dataurl
                let btype = Local::<v8::Object>::try_from(blob_v)
                    .ok()
                    .and_then(|b| {
                        let tk = v8::String::new(tc, "type").unwrap();
                        b.get(tc, tk.into()).filter(|v| v.boolean_value(tc))
                    })
                    .map(|v| v.to_rust_string_lossy(tc))
                    .unwrap_or_else(|| "application/octet-stream".to_string());
                let bk = v8::String::new(tc, "_bytesToBinaryString").unwrap();
                let btoa_k = v8::String::new(tc, "btoa").unwrap();
                let bin = global
                    .get(tc, bk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|f| f.call(tc, global.into(), &[bytes]));
                let b64 = bin.and_then(|bv| {
                    let bf =
                        Local::<v8::Function>::try_from(global.get(tc, btoa_k.into())?).ok()?;
                    bf.call(tc, global.into(), &[bv])
                });
                b64.map(|s| {
                    let url = format!("data:{btype};base64,{}", s.to_rust_string_lossy(tc));
                    v8::String::new(tc, &url).unwrap().into()
                })
            }
            _ => {
                // arraybuffer
                let abk = v8::String::new(tc, "_arrayBufferFromBytes").unwrap();
                global
                    .get(tc, abk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|f| f.call(tc, global.into(), &[bytes]))
            }
        };
        if tc.has_caught() {
            let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            tc.reset();
            had_error = true;
            call_def_hidden(tc, global, this, "_error", exc);
        } else if let Some(val) = res_opt {
            call_def_hidden(tc, global, this, "_result", val);
        }
    }
    if !fr_seq_matches(scope, this, seq) {
        return;
    }
    if had_error {
        let two = v8::Integer::new(scope, 2);
        call_def_hidden(scope, global, this, "_readyState", two.into());
        fr_fire_progress(scope, global, this, "error", true, 0, total);
        fr_fire_progress(scope, global, this, "loadend", true, 0, total);
        return;
    }
    fr_fire_progress(scope, global, this, "progress", true, total, total);
    if !fr_seq_matches(scope, this, seq) {
        return;
    }
    let two = v8::Integer::new(scope, 2);
    call_def_hidden(scope, global, this, "_readyState", two.into());
    fr_fire_progress(scope, global, this, "load", true, total, total);
    fr_fire_progress(scope, global, this, "loadend", true, total, total);
}

// kind: 0=text, 1=binary, 2=dataurl, 3=arraybuffer
unsafe extern "C" fn cb_fr_read_as(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let rsk = v8::String::new(scope, "readyState").unwrap();
    if this
        .get(scope, rsk.into())
        .and_then(|v| v.int32_value(scope))
        == Some(1)
    {
        throw_dom_exception(
            scope,
            "The object is already busy reading Blobs.",
            "InvalidStateError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let sqk = v8::String::new(scope, "_readSeq").unwrap();
    let next_seq = this
        .get(scope, sqk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        .wrapping_add(1);
    let seq_v = v8::Integer::new(scope, next_seq);
    let one = v8::Integer::new(scope, 1);
    let nv = v8::null(scope);
    call_def_hidden(scope, global, this, "_readSeq", seq_v.into());
    call_def_hidden(scope, global, this, "_readyState", one.into());
    call_def_hidden(scope, global, this, "_result", nv.into());
    call_def_hidden(scope, global, this, "_error", nv.into());
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let pack = v8::Array::new(scope, 5);
    pack.set_index(scope, 0, this.into());
    pack.set_index(scope, 1, args.get(0));
    let kv = v8::Integer::new(scope, kind);
    pack.set_index(scope, 2, kv.into());
    pack.set_index(scope, 3, args.get(1));
    pack.set_index(scope, 4, seq_v.into());
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let p = res.get_promise(scope);
        let u = v8::undefined(scope);
        res.resolve(scope, u.into());
        if let Some(cb) = v8::Function::builder_raw(cb_fr_read_tick)
            .data(pack.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let _ = p.then(scope, cb);
        }
    }
}

unsafe extern "C" fn cb_fr_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let rsk = v8::String::new(scope, "readyState").unwrap();
    let rs = this
        .get(scope, rsk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let nv = v8::null(scope);
    if rs != 1 {
        call_def_hidden(scope, global, this, "_result", nv.into());
        return;
    }
    let sqk = v8::String::new(scope, "_readSeq").unwrap();
    let next_seq = this
        .get(scope, sqk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        .wrapping_add(1);
    let seq_v = v8::Integer::new(scope, next_seq);
    let two = v8::Integer::new(scope, 2);
    call_def_hidden(scope, global, this, "_readSeq", seq_v.into());
    call_def_hidden(scope, global, this, "_readyState", two.into());
    call_def_hidden(scope, global, this, "_result", nv.into());
    fr_fire_progress(scope, global, this, "abort", false, 0, 0);
    fr_fire_progress(scope, global, this, "loadend", false, 0, 0);
}

pub fn install_filereader(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let fk = v8::String::new(scope, "FileReader").unwrap();
    if global
        .get(scope, fk.into())
        .map(|v| !v.is_undefined())
        .unwrap_or(false)
    {
        return;
    }
    let Some(ctor) = make_ctor(scope, cb_fr_ctor, "FileReader", 0, None) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    let Some(proto) = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let (Some(et_ctor), Some(et_proto)) = (
        {
            let ek = v8::String::new(scope, "EventTarget").unwrap();
            global
                .get(scope, ek.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        },
        proto_of(scope, global, "EventTarget"),
    ) {
        let _ = proto.set_prototype(scope, et_proto.into());
        let _ = ctor.set_prototype(scope, et_ctor.into());
    }
    if let Some(tg) = make_native_fn(scope, cb_fr_tag, "get [Symbol.toStringTag]", 0, None) {
        let sym: Local<Name> = v8::Symbol::get_to_string_tag(scope).into();
        define_accessor(scope, proto, sym, Some(tg), None);
    }
    for (kind, name, len) in [
        (0, "readAsText", 2),
        (2, "readAsDataURL", 1),
        (3, "readAsArrayBuffer", 1),
        (1, "readAsBinaryString", 1),
    ] {
        let d = v8::Integer::new(scope, kind);
        if let Some(f) = make_native_fn(scope, cb_fr_read_as, name, len, Some(d.into())) {
            let k = v8::String::new(scope, name).unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
    if let Some(f) = make_native_fn(scope, cb_fr_abort, "abort", 0, None) {
        let k = v8::String::new(scope, "abort").unwrap();
        let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }
    if let Some(f) = make_native_fn(scope, cb_fr_fire, "_fire", 1, None) {
        let k = v8::String::new(scope, "_fire").unwrap();
        let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }
    for (name, val) in [("EMPTY", 0), ("LOADING", 1), ("DONE", 2)] {
        let k = v8::String::new(scope, name).unwrap();
        let v = v8::Integer::new(scope, val);
        ctor.set(scope, k.into(), v.into());
        proto.set(scope, k.into(), v.into());
    }
    global.set(scope, fk.into(), ctor.into());
    call_acc_helper(
        scope,
        global,
        "__accRo",
        ctor,
        &["result", "error", "readyState"],
    );
    call_acc_helper(
        scope,
        global,
        "__acc",
        ctor,
        &[
            "onloadstart",
            "onprogress",
            "onload",
            "onabort",
            "onerror",
            "onloadend",
        ],
    );
}
