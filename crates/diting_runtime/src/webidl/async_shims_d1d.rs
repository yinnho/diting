//! Native Rust implementations of 4 async/observer/messaging JS files (Phase D1d):
//! - `fetch_probe.js` (`__fetchKeySeq`, `__inflightFetches`, `__probeInflightFetches`,
//!   `__armFetchProbeHeartbeat`, `__diting_settle_quiet`)
//! - `filereader.js` (`FileReader`)
//! - `resize_observer.js` (`ResizeObserver`)
//! - `broadcastchannel.js` (`BroadcastChannel`)

use super::convert::throw_dom_exception;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, new_wm, proto_of, read_patch_slot,
};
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

fn call_hide_own(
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

fn call_def_hidden(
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

fn call_acc_helper(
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
        if let Some(ev) = pc.new_instance(scope, &[ts.into()]) {
            let _ = df.call(scope, this.into(), &[ev.into()]);
        }
    }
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
    let rsk = v8::String::new(scope, "readyState").unwrap();
    if this
        .get(scope, rsk.into())
        .and_then(|v| v.int32_value(scope))
        != Some(1)
    {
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
            call_def_hidden(tc, global, this, "_error", exc);
        } else if let Some(val) = res_opt {
            call_def_hidden(tc, global, this, "_result", val);
        }
    }
    let two = v8::Integer::new(scope, 2);
    call_def_hidden(scope, global, this, "_readyState", two.into());
    fr_fire(scope, global, this, "progress");
    fr_fire(scope, global, this, "load");
    fr_fire(scope, global, this, "loadend");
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
    let one = v8::Integer::new(scope, 1);
    let nv = v8::null(scope);
    call_def_hidden(scope, global, this, "_readyState", one.into());
    call_def_hidden(scope, global, this, "_result", nv.into());
    call_def_hidden(scope, global, this, "_error", nv.into());
    fr_fire(scope, global, this, "loadstart");
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let pack = v8::Array::new(scope, 4);
    pack.set_index(scope, 0, this.into());
    pack.set_index(scope, 1, args.get(0));
    let kv = v8::Integer::new(scope, kind);
    pack.set_index(scope, 2, kv.into());
    pack.set_index(scope, 3, args.get(1));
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
    let was_reading = this
        .get(scope, rsk.into())
        .and_then(|v| v.int32_value(scope))
        == Some(1);
    let global = scope.get_current_context().global(scope);
    let z = v8::Integer::new(scope, 0);
    let nv = v8::null(scope);
    call_def_hidden(scope, global, this, "_readyState", z.into());
    call_def_hidden(scope, global, this, "_result", nv.into());
    if was_reading {
        fr_fire(scope, global, this, "abort");
        fr_fire(scope, global, this, "loadend");
    }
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

// ---------------------------------------------------------------------------
// 3. resize_observer.js (ResizeObserver)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_ro_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let k0 = v8::String::new(scope, "_callback").unwrap();
    let k1 = v8::String::new(scope, "_targets").unwrap();
    let k2 = v8::String::new(scope, "_connected").unwrap();
    let k3 = v8::String::new(scope, "_fireCount").unwrap();
    let k4 = v8::String::new(scope, "_sent").unwrap();
    let k5 = v8::String::new(scope, "_pending").unwrap();
    let k6 = v8::String::new(scope, "_queued").unwrap();
    let k7 = v8::String::new(scope, "_burstArmed").unwrap();
    let targets = v8::Set::new(scope);
    let pending = v8::Set::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    let z = v8::Integer::new(scope, 0);
    this.set(scope, k0.into(), args.get(0));
    this.set(scope, k1.into(), targets.into());
    this.set(scope, k2.into(), tv.into());
    this.set(scope, k3.into(), z.into());
    this.set(scope, k5.into(), pending.into());
    this.set(scope, k6.into(), fv.into());
    this.set(scope, k7.into(), fv.into());
    if let Some(sent) = new_wm(scope, global) {
        this.set(scope, k4.into(), sent.into());
    }
    call_hide_own(scope, global, this.into());
}

fn ro_build_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sent: Option<Local<v8::Object>>,
    target: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let gbcr_k = v8::String::new(scope, "getBoundingClientRect").unwrap();
    let rect = target
        .get(scope, gbcr_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| f.call(scope, target.into(), &[]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let num_or = |sc: &mut v8::PinScope<'_, '_>, name: &str, def: f64| -> f64 {
        rect.and_then(|r| {
            let k = v8::String::new(sc, name).unwrap();
            let v = r.get(sc, k.into())?;
            if !v.is_number() {
                return None;
            }
            v.number_value(sc).filter(|n| !n.is_nan())
        })
        .unwrap_or(def)
    };
    let rx = num_or(scope, "x", 0.0);
    let ry = num_or(scope, "y", 0.0);
    let rw = num_or(scope, "width", 100.0);
    let rh = num_or(scope, "height", 20.0);
    let rtop = num_or(scope, "top", 0.0);
    let rleft = num_or(scope, "left", 0.0);
    let rbottom = num_or(scope, "bottom", rh);
    let rright = num_or(scope, "right", rw);
    let key = format!("{rw}x{rh}");
    if let Some(wm) = sent {
        if let Some(prev) = wm_get(scope, wm, target.into()) {
            if prev.is_string() && prev.to_rust_string_lossy(scope) == key {
                return None;
            }
        }
        let ks = v8::String::new(scope, &key).unwrap();
        wm_set(scope, wm, target.into(), ks.into());
    }
    let cr = v8::Object::new(scope);
    for (k, v) in [
        ("x", rx),
        ("y", ry),
        ("width", rw),
        ("height", rh),
        ("top", rtop),
        ("left", rleft),
        ("bottom", rbottom),
        ("right", rright),
    ] {
        let ks = v8::String::new(scope, k).unwrap();
        let nv = v8::Number::new(scope, v);
        cr.set(scope, ks.into(), nv.into());
    }
    fn mk_box<'s>(sc: &mut v8::PinScope<'s, '_>, rh: f64, rw: f64) -> Local<'s, v8::Array> {
        let arr = v8::Array::new(sc, 1);
        let b = v8::Object::new(sc);
        let k0 = v8::String::new(sc, "blockSize").unwrap();
        let k1 = v8::String::new(sc, "inlineSize").unwrap();
        let v0 = v8::Number::new(sc, rh);
        let v1 = v8::Number::new(sc, rw);
        b.set(sc, k0.into(), v0.into());
        b.set(sc, k1.into(), v1.into());
        arr.set_index(sc, 0, b.into());
        arr
    }
    let entry = v8::Object::new(scope);
    let tk = v8::String::new(scope, "target").unwrap();
    let crk = v8::String::new(scope, "contentRect").unwrap();
    let bbk = v8::String::new(scope, "borderBoxSize").unwrap();
    let cbk = v8::String::new(scope, "contentBoxSize").unwrap();
    let dbk = v8::String::new(scope, "devicePixelContentBoxSize").unwrap();
    let b1 = mk_box(scope, rh, rw);
    let b2 = mk_box(scope, rh, rw);
    let b3 = mk_box(scope, rh, rw);
    entry.set(scope, tk.into(), target.into());
    entry.set(scope, crk.into(), cr.into());
    entry.set(scope, bbk.into(), b1.into());
    entry.set(scope, cbk.into(), b2.into());
    entry.set(scope, dbk.into(), b3.into());
    Some(entry)
}

fn ro_fire_batch(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    targets: &[Local<v8::Object>],
) {
    if targets.is_empty() {
        return;
    }
    let ck = v8::String::new(scope, "_connected").unwrap();
    if !this
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let sk = v8::String::new(scope, "_sent").unwrap();
    let sent = this
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let records = v8::Array::new(scope, 0);
    let mut count = 0u32;
    for &target in targets {
        if let Some(entry) = ro_build_entry(scope, sent, target) {
            records.set_index(scope, count, entry.into());
            count += 1;
        }
    }
    if count == 0 {
        return;
    }
    let cbk_name = v8::String::new(scope, "_callback").unwrap();
    let Some(cb) = this
        .get(scope, cbk_name.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    let _ = cb.call(tc, this.into(), &[records.into(), this.into()]);
    if tc.has_caught() {
        let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
        tc.reset();
        let rk = v8::String::new(tc, "__diting_reportUncaughtError").unwrap();
        if let Some(rf) = global
            .get(tc, rk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = rf.call(tc, global.into(), &[exc]);
        }
    }
}

unsafe extern "C" fn cb_ro_fire_for(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(arr) = Local::<v8::Array>::try_from(args.get(0)) {
        let mut batch = Vec::with_capacity(arr.length() as usize);
        for i in 0..arr.length() {
            if let Some(el) = arr
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                batch.push(el);
            }
        }
        ro_fire_batch(scope, args.this(), &batch);
    }
}

unsafe extern "C" fn cb_ro_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ro) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let qk = v8::String::new(scope, "_queued").unwrap();
    let fv = v8::Boolean::new(scope, false);
    ro.set(scope, qk.into(), fv.into());
    let pk = v8::String::new(scope, "_pending").unwrap();
    let tk = v8::String::new(scope, "_targets").unwrap();
    let (Some(pending), Some(targets)) = (
        ro.get(scope, pk.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
        ro.get(scope, tk.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
    ) else {
        return;
    };
    let arr = pending.as_array(scope);
    pending.clear();
    let mut batch = Vec::with_capacity(arr.length() as usize);
    for i in 0..arr.length() {
        if let Some(el) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if targets.has(scope, el.into()) == Some(true) {
                batch.push(el);
            }
        }
    }
    ro_fire_batch(scope, ro, &batch);
}

unsafe extern "C" fn cb_ro_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ro) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let bk = v8::String::new(scope, "_burstArmed").unwrap();
    let fv = v8::Boolean::new(scope, false);
    ro.set(scope, bk.into(), fv.into());
    let ck = v8::String::new(scope, "_connected").unwrap();
    let tk = v8::String::new(scope, "_targets").unwrap();
    let fk = v8::String::new(scope, "_fireCount").unwrap();
    let connected = ro
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let Some(targets) = ro
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let fc = ro
        .get(scope, fk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(16);
    if !connected || targets.size() == 0 || fc >= 16 {
        return;
    }
    let next = v8::Integer::new(scope, fc + 1);
    ro.set(scope, fk.into(), next.into());
    let arr = targets.as_array(scope);
    let mut batch = Vec::with_capacity(arr.length() as usize);
    for i in 0..arr.length() {
        if let Some(el) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            batch.push(el);
        }
    }
    ro_fire_batch(scope, ro, &batch);
}

unsafe extern "C" fn cb_ro_observe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !super::value_families::is_instance_of_global(scope, global, this.into(), "ResizeObserver") {
        super::convert::illegal_invocation(scope);
        return;
    }
    if args.length() < 1 {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'observe' on 'ResizeObserver': 1 argument required, but only 0 present.",
        );
        return;
    }
    let arg0 = args.get(0);
    if !super::value_families::is_instance_of_global(scope, global, arg0, "Element") {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'observe' on 'ResizeObserver': parameter 1 is not of type 'Element'.",
        );
        return;
    }
    let Ok(el) = Local::<v8::Object>::try_from(arg0) else {
        return;
    };
    let ck = v8::String::new(scope, "_connected").unwrap();
    let tv = v8::Boolean::new(scope, true);
    this.set(scope, ck.into(), tv.into());
    let tk = v8::String::new(scope, "_targets").unwrap();
    let Some(targets) = this
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    if targets.has(scope, el.into()) == Some(true) {
        return;
    }
    let _ = targets.add(scope, el.into());
    let pk = v8::String::new(scope, "_pending").unwrap();
    if let Some(pending) = this
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = pending.add(scope, el.into());
    }
    let qk = v8::String::new(scope, "_queued").unwrap();
    let already_queued = this
        .get(scope, qk.into())
        .is_some_and(|v| v.boolean_value(scope));
    if !already_queued {
        this.set(scope, qk.into(), tv.into());
        if let Some(res) = v8::PromiseResolver::new(scope) {
            let p = res.get_promise(scope);
            let u = v8::undefined(scope);
            res.resolve(scope, u.into());
            if let Some(cb) = v8::Function::builder_raw(cb_ro_microtask)
                .data(this.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let _ = p.then(scope, cb);
            }
        }
    }
    let bk = v8::String::new(scope, "_burstArmed").unwrap();
    let burst_armed = this
        .get(scope, bk.into())
        .is_some_and(|v| v.boolean_value(scope));
    if !burst_armed {
        this.set(scope, bk.into(), tv.into());
        let stk = v8::String::new(scope, "setTimeout").unwrap();
        if let Some(stf) = global
            .get(scope, stk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(tcb) = v8::Function::builder_raw(cb_ro_timer)
                .data(this.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let d = v8::Integer::new(scope, 120);
                let _ = stf.call(scope, global.into(), &[tcb.into(), d.into()]);
            }
        }
    }
}

unsafe extern "C" fn cb_ro_unobserve(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !super::value_families::is_instance_of_global(scope, global, this.into(), "ResizeObserver") {
        super::convert::illegal_invocation(scope);
        return;
    }
    if args.length() < 1 {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'unobserve' on 'ResizeObserver': 1 argument required, but only 0 present.",
        );
        return;
    }
    let el = args.get(0);
    if !super::value_families::is_instance_of_global(scope, global, el, "Element") {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'unobserve' on 'ResizeObserver': parameter 1 is not of type 'Element'.",
        );
        return;
    }
    let tk = v8::String::new(scope, "_targets").unwrap();
    if let Some(targets) = this
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = targets.delete(scope, el);
    }
    let pk = v8::String::new(scope, "_pending").unwrap();
    if let Some(pending) = this
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = pending.delete(scope, el);
    }
    let sk = v8::String::new(scope, "_sent").unwrap();
    if let Some(sent) = this
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let dk = v8::String::new(scope, "delete").unwrap();
        if let Some(df) = sent
            .get(scope, dk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = df.call(scope, sent.into(), &[el]);
        }
    }
}

unsafe extern "C" fn cb_ro_disconnect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !super::value_families::is_instance_of_global(scope, global, this.into(), "ResizeObserver") {
        super::convert::illegal_invocation(scope);
        return;
    }
    let ck = v8::String::new(scope, "_connected").unwrap();
    let fv = v8::Boolean::new(scope, false);
    this.set(scope, ck.into(), fv.into());
    let tk = v8::String::new(scope, "_targets").unwrap();
    if let Some(targets) = this
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        targets.clear();
    }
    let pk = v8::String::new(scope, "_pending").unwrap();
    if let Some(pending) = this
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        pending.clear();
    }
    let k4 = v8::String::new(scope, "_sent").unwrap();
    if let Some(sent) = new_wm(scope, global) {
        this.set(scope, k4.into(), sent.into());
    }
}

pub fn install_resize_observer(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(ctor) = make_ctor(scope, cb_ro_ctor, "ResizeObserver", 1, None) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    if let Some(proto) = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for (name, cb, len) in [
            ("_fireFor", cb_ro_fire_for as RawCb, 1),
            ("observe", cb_ro_observe as RawCb, 1),
            ("unobserve", cb_ro_unobserve as RawCb, 1),
            ("disconnect", cb_ro_disconnect as RawCb, 0),
        ] {
            if let Some(f) = make_native_fn(scope, cb, name, len, None) {
                let k = v8::String::new(scope, name).unwrap();
                let _ = proto.define_own_property(
                    scope,
                    k.into(),
                    f.into(),
                    PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
    let gk = v8::String::new(scope, "ResizeObserver").unwrap();
    global.set(scope, gk.into(), ctor.into());
}

// ---------------------------------------------------------------------------
// 4. broadcastchannel.js (BroadcastChannel)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_bc_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let Some(name_s) = args.get(0).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    call_def_hidden(scope, global, this, "_name", name_s.into());
    let nv = v8::null(scope);
    let fv = v8::Boolean::new(scope, false);
    let k0 = v8::String::new(scope, "onmessage").unwrap();
    let k1 = v8::String::new(scope, "onmessageerror").unwrap();
    let k2 = v8::String::new(scope, "_closed").unwrap();
    this.set(scope, k0.into(), nv.into());
    this.set(scope, k1.into(), nv.into());
    this.set(scope, k2.into(), fv.into());
    let reg_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(reg) =
        read_patch_slot(scope, global, reg_slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let set = match reg
            .get(scope, name_s.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
            Some(s) => s,
            None => {
                let s = v8::Set::new(scope);
                let _ = reg.set(scope, name_s.into(), s.into());
                s
            }
        };
        let _ = set.add(scope, this.into());
    }
    call_hide_own(scope, global, this.into());
}

fn bc_fire(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ch: Local<v8::Object>,
    data: Local<v8::Value>,
) {
    v8::tc_scope!(let tc, scope);
    let mk = v8::String::new(tc, "MessageEvent").unwrap();
    let dk = v8::String::new(tc, "dispatchEvent").unwrap();
    if let (Some(mc), Some(df)) = (
        global
            .get(tc, mk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        ch.get(tc, dk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        let init = v8::Object::new(tc);
        let datak = v8::String::new(tc, "data").unwrap();
        init.set(tc, datak.into(), data);
        let mt = v8::String::new(tc, "message").unwrap();
        if let Some(ev) = mc.new_instance(tc, &[mt.into(), init.into()]) {
            let _ = df.call(tc, ch.into(), &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_bc_fire(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    bc_fire(scope, global, args.this(), args.get(0));
}

unsafe extern "C" fn cb_bc_deliver(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(ch) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ck = v8::String::new(scope, "_closed").unwrap();
    if ch
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let msg = pair
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let global = scope.get_current_context().global(scope);
    bc_fire(scope, global, ch, msg);
}

unsafe extern "C" fn cb_bc_post_message(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let ck = v8::String::new(scope, "_closed").unwrap();
    if this
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        throw_dom_exception(
            scope,
            "Failed to execute 'postMessage' on 'BroadcastChannel': the channel is closed.",
            "InvalidStateError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let reg_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(reg) =
        read_patch_slot(scope, global, reg_slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let nk = v8::String::new(scope, "name").unwrap();
    let Some(name_v) = this.get(scope, nk.into()) else {
        return;
    };
    let Some(set) = reg
        .get(scope, name_v)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let rmk = v8::String::new(scope, "_runAsMacrotask").unwrap();
    let Some(run_mt) = global
        .get(scope, rmk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let msg = args.get(0);
    let Some(first_clone) = super::clone_worker_d1h::structured_clone_value(scope, global, msg)
    else {
        return;
    };
    let arr = set.as_array(scope);
    let mut used_first = false;
    for i in 0..arr.length() {
        let Some(ch) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if ch.strict_equals(this.into()) {
            continue;
        }
        if ch
            .get(scope, ck.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            continue;
        }
        let payload = if !used_first {
            used_first = true;
            first_clone
        } else {
            super::clone_worker_d1h::structured_clone_value(scope, global, first_clone)
                .unwrap_or(first_clone)
        };
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, ch.into());
        pair.set_index(scope, 1, payload);
        if let Some(cb) = v8::Function::builder_raw(cb_bc_deliver)
            .data(pair.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let _ = run_mt.call(scope, global.into(), &[cb.into()]);
        }
    }
}

unsafe extern "C" fn cb_bc_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let ck = v8::String::new(scope, "_closed").unwrap();
    if this
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    this.set(scope, ck.into(), tv.into());
    let global = scope.get_current_context().global(scope);
    let reg_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(reg) =
        read_patch_slot(scope, global, reg_slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let nk = v8::String::new(scope, "name").unwrap();
    let Some(name_v) = this.get(scope, nk.into()) else {
        return;
    };
    if let Some(set) = reg
        .get(scope, name_v)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = set.delete(scope, this.into());
        if set.size() == 0 {
            let _ = reg.delete(scope, name_v);
        }
    }
}

pub fn install_broadcastchannel(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let bk = v8::String::new(scope, "BroadcastChannel").unwrap();
    if global
        .get(scope, bk.into())
        .map(|v| !v.is_undefined())
        .unwrap_or(false)
    {
        return;
    }
    let reg = v8::Map::new(scope);
    let reg_slot = alloc_patch_slot(scope, global, reg.into());
    let rsmi = v8::Integer::new(scope, reg_slot);
    let Some(ctor) = make_ctor(scope, cb_bc_ctor, "BroadcastChannel", 1, Some(rsmi.into())) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    if let Some(proto) = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(f) = make_native_fn(
            scope,
            cb_bc_post_message,
            "postMessage",
            1,
            Some(rsmi.into()),
        ) {
            let k = v8::String::new(scope, "postMessage").unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
        if let Some(f) = make_native_fn(scope, cb_bc_fire, "_fire", 1, None) {
            let k = v8::String::new(scope, "_fire").unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
        if let Some(f) = make_native_fn(scope, cb_bc_close, "close", 0, Some(rsmi.into())) {
            let k = v8::String::new(scope, "close").unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
    global.set(scope, bk.into(), ctor.into());
    call_acc_helper(scope, global, "__accRo", ctor, &["name"]);
    call_acc_helper(
        scope,
        global,
        "__acc",
        ctor,
        &["onmessage", "onmessageerror"],
    );
}
