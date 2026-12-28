//! Native Rust implementations of 4 async/observer/messaging JS files:
//! - `fetch_probe.js` (`__fetchKeySeq`, `__inflightFetches`, `__probeInflightFetches`,
//!   `__armFetchProbeHeartbeat`, `__diting_settle_quiet`)
//! - `filereader.js` (`FileReader`)
//! - `resize_observer.js` (`ResizeObserver`)
//! - `broadcastchannel.js` (`BroadcastChannel`)

use super::convert::{throw_dom_exception, throw_type_error};
use super::v8_util::{
    as_arr, as_fn, as_map, as_obj, idx_bool, idx_i32, idx_obj, istr, read_slot_arr, webidl_cb,
};
use super::value_families::{is_instance_of_global, reflect_construct};
use crate::webidl::core::v8_helpers::def_fn_ne;
use crate::webidl::core::v8_util::priv_get;
use crate::webidl::dom::dom_shims_core::install_hidden_val;
pub use crate::webidl::dom::resize_observer::install_resize_observer;
use crate::webidl::dom::resize_observer::{
    cb_ro_ctor, cb_ro_disconnect, cb_ro_fire_for, cb_ro_mo_cb, cb_ro_observe, cb_ro_unobserve,
    cb_roe_get, cb_roe_illegal_ctor, cb_ros_illegal_ctor,
};
use crate::webidl::finalize::finalize_window::make_native_fn;
pub use crate::webidl::streams::broadcast_channel::install_broadcastchannel;
use crate::webidl::streams::broadcast_channel::{
    cb_bc_close, cb_bc_ctor, cb_bc_deliver, cb_bc_fire, cb_bc_get_name, cb_bc_post_message,
};
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::{alloc_patch_slot, define_accessor, proto_of};
use v8::{Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_probe_inflight_fetches, cb_arm_fetch_probe, cb_fr_ctor, cb_fr_read_as,
    cb_fr_read_tick, cb_fr_abort, cb_fr_fire, cb_fr_ro_get, cb_fr_on_get, cb_fr_on_set,
    cb_ro_ctor, cb_ro_fire_for, cb_ro_observe,
    cb_ro_unobserve, cb_ro_disconnect, cb_bc_ctor,
    cb_bc_post_message, cb_bc_deliver, cb_bc_fire, cb_bc_close, cb_bc_get_name, cb_roe_illegal_ctor, cb_roe_get,
    cb_ros_illegal_ctor, cb_ro_mo_cb,
);

const PRIV_FR_BRAND: &[u8] = b"diting#fr_brand";

#[inline]
fn check_fr_brand(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>) -> bool {
    if priv_get(scope, this, PRIV_FR_BRAND).is_some() {
        true
    } else {
        throw_type_error(scope, "Illegal invocation");
        false
    }
}

webidl_cb!(fn cb_fr_ro_get(scope, args, mut rv) {
    let this = args.this();
    if !check_fr_brand(scope, this) {
        return;
    }
    let priv_k = args.data();
    if let Some(v) = this.get(scope, priv_k) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_fr_on_get(scope, args, mut rv) {
    let this = args.this();
    if !check_fr_brand(scope, this) {
        return;
    }
    let priv_k = args.data();
    if let Some(slot_o) = super::v8_util::priv_get_obj(
        scope,
        this,
        super::runtime_shims::PRIV_LIFT_SLOT,
    )
        && let Some(v) = slot_o.get(scope, priv_k) {
            rv.set(v);
        }
});

webidl_cb!(fn cb_fr_on_set(scope, args) {
    let this = args.this();
    if !check_fr_brand(scope, this) {
        return;
    }
    let priv_k = args.data();
    let val = args.get(0);
    let ks = priv_k.to_rust_string_lossy(scope);
    let ev_name = ks.strip_prefix("_on").filter(|n| !n.is_empty());
    let stored: Local<v8::Value> = if ev_name.is_some() && !val.is_object() {
        v8::null(scope).into()
    } else {
        val
    };
    let slot_o = super::runtime_shims::ensure_lift_slot(scope, this);
    let _ = slot_o.set(scope, priv_k, stored);
    if let Some(ev_name) = ev_name {
        crate::native::event_target::sync_on_handler_listener(scope, this, ev_name, stored);
    }
});

pub(crate) fn call_hide_own(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    target: Local<v8::Value>,
) {
    let hk = istr(scope, b"__hideOwn");
    if let Some(hf) = global.get(scope, hk.into()).and_then(as_fn) {
        let _ = hf.call(scope, global.into(), &[target]);
    }
}

pub(crate) fn call_def_hidden(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    target: Local<v8::Object>,
    key: &str,
    val: Local<v8::Value>,
) {
    let dk = istr(scope, b"__def");
    let ks = v8::String::new(scope, key).unwrap();
    if let Some(df) = global.get(scope, dk.into()).and_then(as_fn) {
        let _ = df.call(scope, global.into(), &[target.into(), ks.into(), val]);
    } else {
        let _ = target.define_own_property(scope, ks.into(), val, PropertyAttribute::DONT_ENUM);
    }
}

pub(crate) fn call_acc_helper(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    helper_name: &str,
    ctor: Local<v8::Function>,
    names: &[&str],
) {
    let hk = v8::String::new(scope, helper_name).unwrap();
    if let Some(hf) = global.get(scope, hk.into()).and_then(as_fn) {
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

fn call_fetch_take_control(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>, cmd: &str) {
    if scope.is_execution_terminating() {
        return;
    }
    let tk = istr(scope, b"op_fetch_take");
    let Some(ops) = crate::webidl::core::v8_util::ops_obj(scope, global) else {
        return;
    };
    let Some(take_fn) = ops.get(scope, tk.into()).and_then(as_fn) else {
        return;
    };
    let Some(arg) = v8::String::new(scope, cmd) else {
        return;
    };
    v8::tc_scope!(let tc, scope);
    let _ = take_fn.call(tc, ops.into(), &[arg.into()]);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// Acknowledge a normal JS `fetch()` settlement so the #226 watchdog-recovery
/// mirror drops its cloned JSON payload immediately instead of retaining it
/// for the realm's entire lifetime. Uses a NUL-prefixed control key on
/// `op_fetch_take` (`"\0<key>"` drops one key; `"\0"` clears & shrinks when
/// zero fetches remain in flight) so no response body is allocated in V8.
pub(crate) fn ack_fetch_settlement(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    key: Local<v8::Value>,
    now_empty: bool,
) {
    if now_empty {
        call_fetch_take_control(scope, global, "\0");
        return;
    }
    let k = key.to_rust_string_lossy(scope);
    if k.is_empty() {
        return;
    }
    let mut cmd = String::with_capacity(k.len() + 1);
    cmd.push('\0');
    cmd.push_str(&k);
    call_fetch_take_control(scope, global, &cmd);
}

fn clear_fetch_settlements(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    call_fetch_take_control(scope, global, "\0");
}

webidl_cb!(fn cb_probe_inflight_fetches(scope, global, _) -> Option<()> {
    let mk = istr(scope, b"__inflightFetches");
    let map = global.get(scope, mk.into()).and_then(as_map)?;
    if map.size() == 0 {
        clear_fetch_settlements(scope, global);
        return None;
    }
    let tk = istr(scope, b"op_fetch_take");
    let ops = crate::webidl::core::v8_util::ops_obj(scope, global)?;
    let take_fn = ops.get(scope, tk.into()).and_then(as_fn)?;
    let fsk = istr(scope, b"_fetchStage");
    let stage_fn = global.get(scope, fsk.into()).and_then(as_fn);
    let flat = map.as_array(scope);
    let pairs = flat.length() / 2;
    let rejk = istr(scope, b"rejectOuter");
    let resk = istr(scope, b"resolveOuter");
    for i in 0..pairs {
        let Some(key) = flat.get_index(scope, i * 2) else {
            continue;
        };
        let val_opt = {
            v8::tc_scope!(let tc, scope);
            let r = take_fn.call(tc, ops.into(), &[key]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                None
            } else {
                r
            }
        };
        let Some(val) = val_opt else {
            continue;
        };
        if val.is_null_or_undefined() {
            continue;
        }
        if let Ok(s) = Local::<v8::String>::try_from(val) {
            let raw = s.to_rust_string_lossy(scope);
            if raw.is_empty() {
                continue;
            }
            let ent = map.get(scope, key).and_then(as_obj);
            let _ = map.delete(scope, key);
            let Some(ent) = ent else {
                continue;
            };
            if raw.as_bytes()[0] == 0 {
                if let Some(sf) = stage_fn {
                    let tag = istr(scope, b"takerej");
                    let _ = sf.call(scope, global.into(), &[tag.into(), key]);
                }
                if let Some(rf) = ent.get(scope, rejk.into()).and_then(as_fn) {
                    let msg_s = if raw.len() > 1 {
                        &raw[1..]
                    } else {
                        "fetch settlement lost"
                    };
                    let ms = v8::String::new(scope, msg_s)
                        .unwrap_or_else(|| istr(scope, b"fetch failed"));
                    let err = v8::Exception::type_error(scope, ms);
                    let _ = rf.call(scope, ent.into(), &[err]);
                }
            } else {
                if let Some(sf) = stage_fn {
                    let tag = istr(scope, b"takeok");
                    let _ = sf.call(scope, global.into(), &[tag.into(), key]);
                }
                if let Some(rf) = ent.get(scope, resk.into()).and_then(as_fn) {
                    let _ = rf.call(scope, ent.into(), &[val]);
                }
            }
            continue;
        }
        let ent = map.get(scope, key).and_then(as_obj);
        let _ = map.delete(scope, key);
        let Some(ent) = ent else {
            continue;
        };
        if let Some(sf) = stage_fn {
            let tag = istr(scope, b"takeok");
            let _ = sf.call(scope, global.into(), &[tag.into(), key]);
        }
        if let Some(rf) = ent.get(scope, resk.into()).and_then(as_fn) {
            let _ = rf.call(scope, ent.into(), &[val]);
        }
    }
    if map.size() == 0 {
        clear_fetch_settlements(scope, global);
    }
});

webidl_cb!(fn cb_arm_fetch_probe(scope, global, args) -> Option<()> {
    let slot_idx = args.data().int32_value(scope).unwrap_or(-1);
    let cell = read_slot_arr(scope, global, slot_idx)?;
    let already = idx_bool(scope, cell, 0);
    if already {
        return None;
    }
    let sik = istr(scope, b"setInterval");
    let pk = istr(scope, b"__probeInflightFetches");
    if let (Some(sif), Some(pf)) = (
        global.get(scope, sik.into()).and_then(as_fn),
        global.get(scope, pk.into()),
    ) {
        let ms = v8::Integer::new(scope, 5000);
        if let Some(tid) = sif.call(scope, global.into(), &[pf, ms.into()]) {
            cell.set_index(scope, 0, tid);
        }
    }
});

pub(crate) fn inflight_fetches_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> u64 {
    let mk = istr(scope, b"__inflightFetches");
    global
        .get(scope, mk.into())
        .and_then(as_map)
        .map(|m| m.size() as u64)
        .unwrap_or(0)
}

pub(crate) fn pending_iframe_loads_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    priv_get(scope, global, b"diting#g:inflightIframes")
        .and_then(|v| v.number_value(scope))
        .is_some_and(|n| n.is_finite() && n > 0.0)
}

pub(crate) fn pending_parser_subresources_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    priv_get(scope, global, b"diting#g:inflightParserSubres")
        .and_then(|v| v.number_value(scope))
        .is_some_and(|n| n.is_finite() && n > 0.0)
}

pub(crate) fn settle_quiet_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    window_ms: f64,
) -> bool {
    let mk = istr(scope, b"__inflightFetches");
    if let Some(map) = global.get(scope, mk.into()).and_then(as_map) {
        if map.size() > 0 {
            return false;
        }
        clear_fetch_settlements(scope, global);
    }
    if pending_iframe_loads_native(scope, global)
        || pending_parser_subresources_native(scope, global)
    {
        return false;
    }
    if let Some(snap) = crate::webidl::perf::timer_belt::timer_belt_snapshot(scope, global) {
        if snap.depth != 0.0 || snap.armed || snap.qlen != 0 {
            return false;
        }
        if snap.heap_len == 0 {
            return true;
        }
        return match snap.armed_in {
            None => true,
            Some(armed_in) if armed_in.is_nan() => true,
            Some(armed_in) => armed_in > window_ms,
        };
    }
    let mtk = istr(scope, b"__MT_STATE");
    let Some(s) = global
        .get(scope, mtk.into())
        .and_then(as_fn)
        .and_then(|f| f.call(scope, global.into(), &[]))
        .and_then(as_obj)
    else {
        return false;
    };
    for flag in ["depth", "armed", "qlen"] {
        let k = v8::String::new(scope, flag).unwrap();
        if s.get(scope, k.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            return false;
        }
    }
    let wk = istr(scope, b"wheel");
    let Some(w) = s.get(scope, wk.into()).and_then(as_obj) else {
        return true;
    };
    let hk = istr(scope, b"heap");
    if !w
        .get(scope, hk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return true;
    }
    let ak = istr(scope, b"armedIn");
    match w.get(scope, ak.into()) {
        None => true,
        Some(v) if v.is_null_or_undefined() => true,
        Some(v) => match v.number_value(scope).filter(|n| !n.is_nan()) {
            Some(armed_in) => armed_in > window_ms,
            None => true,
        },
    }
}

pub(crate) fn probe_settle_state_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    soon_window_ms: f64,
) -> crate::SettleStateSnapshot {
    let dk = istr(scope, b"document");
    let rk = istr(scope, b"readyState");
    let ready_state_stage = global
        .get(scope, dk.into())
        .and_then(as_obj)
        .and_then(|doc| doc.get(scope, rk.into()))
        .filter(|v| v.is_string())
        .map(|v| match v.to_rust_string_lossy(scope).as_str() {
            "loading" => 0u8,
            "interactive" => 1u8,
            _ => 2u8,
        })
        .unwrap_or(2);
    let inflight_fetches = inflight_fetches_native(scope, global);
    if inflight_fetches == 0 {
        let mk = istr(scope, b"__inflightFetches");
        if global.get(scope, mk.into()).and_then(as_map).is_some() {
            clear_fetch_settlements(scope, global);
        }
    }
    let pending_iframe_loads = pending_iframe_loads_native(scope, global);
    let pending_parser_subres = pending_parser_subresources_native(scope, global);
    if let Some(snap) = crate::webidl::perf::timer_belt::timer_belt_snapshot(scope, global) {
        let base_quiet = inflight_fetches == 0
            && !pending_iframe_loads
            && !pending_parser_subres
            && snap.depth == 0.0
            && !snap.armed
            && snap.qlen == 0;
        let quiet_for = |win: f64| -> bool {
            if !base_quiet {
                return false;
            }
            if snap.heap_len == 0 {
                return true;
            }
            match snap.armed_in {
                None => true,
                Some(a) if a.is_nan() => true,
                Some(a) => a > win,
            }
        };
        return crate::SettleStateSnapshot {
            ready_state_stage,
            quiet_now: quiet_for(0.0),
            quiet_within_window: quiet_for(soon_window_ms),
            heap_len: snap.heap_len,
            intervals: snap.intervals,
            armed_in_ms: snap.armed_in,
            pending_iframe_loads,
            inflight_fetches,
            mt_depth: snap.depth,
            mt_armed: snap.armed,
            mt_qlen: snap.qlen,
        };
    }
    let quiet_now = settle_quiet_native(scope, global, 0.0);
    let quiet_within_window = if soon_window_ms == 0.0 {
        quiet_now
    } else {
        settle_quiet_native(scope, global, soon_window_ms)
    };
    crate::SettleStateSnapshot {
        ready_state_stage,
        quiet_now,
        quiet_within_window,
        heap_len: 0,
        intervals: 0,
        armed_in_ms: None,
        pending_iframe_loads,
        inflight_fetches,
        mt_depth: 0.0,
        mt_armed: false,
        mt_qlen: 0,
    }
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
}

// ---------------------------------------------------------------------------
// 2. filereader.js (FileReader)
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_fr_ctor(scope, global, args, mut rv) -> Option<()> {
    let nt = args.new_target();
    let inst_v = reflect_construct(scope, global, "EventTarget", &[], nt)?;
    let inst = as_obj(inst_v)?;
    super::v8_util::set_priv_bool(scope, inst, "diting#fr_brand", true);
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
    rv.set(inst.into());
});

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
    let pek = istr(scope, b"ProgressEvent");
    let dk = istr(scope, b"dispatchEvent");
    if let (Some(pc), Some(df)) = (
        global.get(scope, pek.into()).and_then(as_fn),
        this.get(scope, dk.into()).and_then(as_fn),
    ) {
        let ts = v8::String::new(scope, ev_type).unwrap();
        let init = v8::Object::new(scope);
        let lck = istr(scope, b"lengthComputable");
        let ldk = istr(scope, b"loaded");
        let tlk = istr(scope, b"total");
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
    let rsk = istr(scope, b"readyState");
    let sqk = istr(scope, b"_readSeq");
    this.get(scope, rsk.into())
        .and_then(|v| v.int32_value(scope))
        == Some(1)
        && this
            .get(scope, sqk.into())
            .and_then(|v| v.int32_value(scope))
            == Some(seq)
}

webidl_cb!(fn cb_fr_fire(scope, global, args) {
    let t = args.get(0).to_rust_string_lossy(scope);
    fr_fire(scope, global, args.this(), &t);
});

fn fr_schedule_step(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    pack: Local<v8::Array>,
    step: i32,
) {
    let next_pack = v8::Array::new(scope, 6);
    for i in 0..5 {
        let v = pack
            .get_index(scope, i)
            .unwrap_or_else(|| v8::undefined(scope).into());
        next_pack.set_index(scope, i, v);
    }
    let sv = v8::Integer::new(scope, step);
    next_pack.set_index(scope, 5, sv.into());
    let Some(cb) = v8::Function::builder_raw(cb_fr_read_tick)
        .data(next_pack.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    else {
        return;
    };
    let stk = istr(scope, b"setTimeout");
    if let Some(st_fn) = global.get(scope, stk.into()).and_then(as_fn) {
        let zero = v8::Integer::new(scope, 0);
        if st_fn
            .call(scope, global.into(), &[cb.into(), zero.into()])
            .is_some()
        {
            return;
        }
    }
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let p = res.get_promise(scope);
        let u = v8::undefined(scope);
        res.resolve(scope, u.into());
        let _ = p.then(scope, cb);
    }
}

fn fr_extract_mime_charset(mime: &str) -> Option<String> {
    for param in mime.split(';').skip(1) {
        let trimmed = param.trim();
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("charset") {
            let val = v.trim().trim_matches('"').trim_matches('\'').trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn fr_sniff_bom(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        Some("utf-16be")
    } else if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        Some("utf-16le")
    } else if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        Some("utf-8")
    } else {
        None
    }
}

fn fr_decode_text<'s>(
    tc: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    blob_v: Local<v8::Value>,
    bytes: Local<v8::Value>,
    enc_v: Local<v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let tdk = istr(tc, b"TextDecoder");
    let td_ctor = global.get(tc, tdk.into()).and_then(as_fn)?;
    let mut head = [0u8; 3];
    let mut head_len = 0usize;
    if let Ok(view) = Local::<v8::ArrayBufferView>::try_from(bytes) {
        let n = view.byte_length().min(3);
        head_len = view.copy_contents(&mut head[..n]);
    }
    let bom_enc = fr_sniff_bom(&head[..head_len]);
    let mut candidates: Vec<String> = Vec::with_capacity(4);
    if let Some(bom) = bom_enc {
        candidates.push(bom.to_string());
    }
    if !enc_v.is_undefined() && !enc_v.is_null() {
        let s = enc_v.to_rust_string_lossy(tc);
        if !s.is_empty() {
            candidates.push(s);
        }
    }
    if let Some(b_obj) = as_obj(blob_v) {
        let tk = istr(tc, b"type");
        if let Some(tv) = b_obj.get(tc, tk.into()).filter(|v| v.boolean_value(tc)) {
            let mime = tv.to_rust_string_lossy(tc);
            if let Some(cs) = fr_extract_mime_charset(&mime) {
                candidates.push(cs);
            }
        }
    }
    candidates.push("utf-8".to_string());

    for label in candidates {
        let enc_arg = v8::String::new(tc, &label).unwrap();
        let td_opt = {
            v8::tc_scope!(let inner_tc, tc);
            let td = td_ctor.new_instance(inner_tc, &[enc_arg.into()]);
            if inner_tc.has_caught() {
                diting_runtime::tc_reset_safe!(inner_tc);
                None
            } else {
                td
            }
        };
        if let Some(td) = td_opt {
            let dk = istr(tc, b"decode");
            let df = as_fn(td.get(tc, dk.into())?)?;
            return df.call(tc, td.into(), &[bytes]);
        }
    }
    None
}

webidl_cb!(fn cb_fr_read_tick(scope, args) -> Option<()> {
    let pack = as_arr(args.data())?;
    let this = idx_obj(scope, pack, 0)?;
    let seq = idx_i32(scope, pack, 4).unwrap_or(0);
    let step = idx_i32(scope, pack, 5).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let blob_v = pack
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let kind = idx_i32(scope, pack, 2).unwrap_or(0);
    let enc_v = pack
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let bytes: Local<v8::Value> = as_obj(blob_v)
        .and_then(|b| {
            let bk = istr(scope, b"_bytes");
            b.get(scope, bk.into()).filter(|v| v.boolean_value(scope))
        })
        .unwrap_or_else(|| {
            let uk = istr(scope, b"Uint8Array");
            global
                .get(scope, uk.into())
                .and_then(as_fn)
                .and_then(|c| {
                    let z = v8::Integer::new(scope, 0);
                    c.new_instance(scope, &[z.into()])
                })
                .map(Into::into)
                .unwrap_or_else(|| v8::undefined(scope).into())
        });
    let total = as_obj(blob_v)
        .and_then(|b| {
            let sk = istr(scope, b"size");
            b.get(scope, sk.into()).and_then(|v| v.uint32_value(scope))
        })
        .or_else(|| {
            as_obj(bytes).and_then(|u| {
                let lk = istr(scope, b"byteLength");
                u.get(scope, lk.into()).and_then(|v| v.uint32_value(scope))
            })
        })
        .unwrap_or(0);

    if step == 3 {
        let rsk = istr(scope, b"readyState");
        let sqk = istr(scope, b"_readSeq");
        let rs = this
            .get(scope, rsk.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let cur_seq = this
            .get(scope, sqk.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(-1);
        if rs != 1 && cur_seq == seq {
            let loaded = if rs == 2 { total } else { 0 };
            fr_fire_progress(scope, global, this, "loadend", true, loaded, total);
        }
        return None;
    }

    if !fr_seq_matches(scope, this, seq) {
        return None;
    }

    if step == 0 {
        fr_fire_progress(scope, global, this, "loadstart", true, 0, total);
        if !fr_seq_matches(scope, this, seq) {
            return None;
        }
        let next_step = if total > 0 { 1 } else { 2 };
        fr_schedule_step(scope, global, pack, next_step);
        return None;
    }

    if step == 1 {
        fr_fire_progress(scope, global, this, "progress", true, total, total);
        if !fr_seq_matches(scope, this, seq) {
            return None;
        }
        fr_schedule_step(scope, global, pack, 2);
        return None;
    }

    // step == 2: package data, transition readyState to DONE, fire load/error,
    // then schedule loadend in step 3.
    let mut had_error = false;
    {
        v8::tc_scope!(let tc, scope);
        let res_opt: Option<Local<v8::Value>> = match kind {
            0 => fr_decode_text(tc, global, blob_v, bytes, enc_v),
            1 => {
                let bk = istr(tc, b"_bytesToBinaryString");
                global
                    .get(tc, bk.into())
                    .and_then(as_fn)
                    .and_then(|f| f.call(tc, global.into(), &[bytes]))
            }
            2 => {
                let btype = as_obj(blob_v)
                    .and_then(|b| {
                        let tk = istr(tc, b"type");
                        b.get(tc, tk.into()).filter(|v| v.boolean_value(tc))
                    })
                    .map(|v| v.to_rust_string_lossy(tc))
                    .unwrap_or_else(|| "application/octet-stream".to_string());
                let bk = istr(tc, b"_bytesToBinaryString");
                let btoa_k = istr(tc, b"btoa");
                let bin = global
                    .get(tc, bk.into())
                    .and_then(as_fn)
                    .and_then(|f| f.call(tc, global.into(), &[bytes]));
                let b64 = bin.and_then(|bv| {
                    let bf = as_fn(global.get(tc, btoa_k.into())?)?;
                    bf.call(tc, global.into(), &[bv])
                });
                b64.and_then(|s| {
                    let url = format!("data:{btype};base64,{}", s.to_rust_string_lossy(tc));
                    v8::String::new(tc, &url).map(Into::into)
                })
            }
            _ => {
                let abk = istr(tc, b"_arrayBufferFromBytes");
                global
                    .get(tc, abk.into())
                    .and_then(as_fn)
                    .and_then(|f| f.call(tc, global.into(), &[bytes]))
            }
        };
        if tc.has_caught() {
            let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
            diting_runtime::tc_reset_safe!(tc);
            had_error = true;
            call_def_hidden(tc, global, this, "_error", exc);
        } else if let Some(val) = res_opt {
            call_def_hidden(tc, global, this, "_result", val);
        }
    }
    if !fr_seq_matches(scope, this, seq) {
        return None;
    }
    let two = v8::Integer::new(scope, 2);
    call_def_hidden(scope, global, this, "_readyState", two.into());
    if had_error {
        fr_fire_progress(scope, global, this, "error", true, 0, total);
    } else {
        fr_fire_progress(scope, global, this, "load", true, total, total);
    }
    fr_schedule_step(scope, global, pack, 3);
});

// kind: 0=text, 1=binary, 2=dataurl, 3=arraybuffer
webidl_cb!(fn cb_fr_read_as(scope, args) -> Option<()> {
    let this = args.this();
    if !check_fr_brand(scope, this) {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let meth = match kind {
        0 => "readAsText",
        1 => "readAsBinaryString",
        2 => "readAsDataURL",
        _ => "readAsArrayBuffer",
    };
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "FileReader", meth) {
        return None;
    }
    let blob_arg = args.get(0);
    if !blob_arg.is_object() || !is_instance_of_global(scope, global, blob_arg, "Blob") {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{meth}' on 'FileReader': parameter 1 is not of type 'Blob'."
            ),
        );
        return None;
    }
    let enc_arg: Local<v8::Value> =
        if kind == 0 && args.length() >= 2 && !args.get(1).is_undefined() {
            let s = args.get(1).to_string(scope)?;
            s.into()
        } else {
            v8::undefined(scope).into()
        };
    let rsk = istr(scope, b"readyState");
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
        return None;
    }
    let sqk = istr(scope, b"_readSeq");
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
    let pack = v8::Array::new(scope, 5);
    pack.set_index(scope, 0, this.into());
    pack.set_index(scope, 1, blob_arg);
    let kv = v8::Integer::new(scope, kind);
    pack.set_index(scope, 2, kv.into());
    pack.set_index(scope, 3, enc_arg);
    pack.set_index(scope, 4, seq_v.into());
    fr_schedule_step(scope, global, pack, 0);
});

webidl_cb!(fn cb_fr_abort(scope, args) {
    let this = args.this();
    if !check_fr_brand(scope, this) {
        return;
    }
    let rsk = istr(scope, b"readyState");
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
    let sqk = istr(scope, b"_readSeq");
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
    if this
        .get(scope, sqk.into())
        .and_then(|v| v.int32_value(scope))
        == Some(next_seq)
    {
        fr_fire_progress(scope, global, this, "loadend", false, 0, 0);
    }
});

pub fn install_filereader(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let fk = istr(scope, b"FileReader");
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
    let pk = istr(scope, b"prototype");
    let Some(proto) = ctor.get(scope, pk.into()).and_then(as_obj) else {
        return;
    };
    let _ = ctor.define_own_property(
        scope,
        pk.into(),
        proto.into(),
        PropertyAttribute::READ_ONLY
            | PropertyAttribute::DONT_ENUM
            | PropertyAttribute::DONT_DELETE,
    );
    if let (Some(et_ctor), Some(et_proto)) = (
        {
            let ek = istr(scope, b"EventTarget");
            global.get(scope, ek.into()).and_then(as_fn)
        },
        proto_of(scope, global, "EventTarget"),
    ) {
        let _ = proto.set_prototype(scope, et_proto.into());
        let _ = ctor.set_prototype(scope, et_ctor.into());
    }
    let _cb_d_0: v8::Local<v8::Value> = super::v8_util::istr(scope, b"FileReader").into();
    if let Some(tg) = make_native_fn(
        scope,
        super::v8_util::cb_ret_data,
        "get [Symbol.toStringTag]",
        0,
        Some(_cb_d_0),
    ) {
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
    def_fn_ne(scope, proto, "abort", 0, cb_fr_abort);
    def_fn_ne(scope, proto, "_fire", 1, cb_fr_fire);
    for (name, val) in [("EMPTY", 0), ("LOADING", 1), ("DONE", 2)] {
        let k = v8::String::new(scope, name).unwrap();
        let v = v8::Integer::new(scope, val);
        ctor.set(scope, k.into(), v.into());
        proto.set(scope, k.into(), v.into());
    }
    global.set(scope, fk.into(), ctor.into());
    let privs_set = super::v8_util::priv_get_set(scope, global, b"diting#g:accPrivs");
    for name in ["result", "error", "readyState"] {
        let priv_s = v8::String::new(scope, &format!("_{name}")).unwrap();
        if let Some(ps) = privs_set {
            let _ = ps.add(scope, priv_s.into());
        }
        if let Some(gf) = make_native_fn(
            scope,
            cb_fr_ro_get,
            &format!("get {name}"),
            0,
            Some(priv_s.into()),
        ) {
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, proto, k, Some(gf), None);
        }
    }
    for name in [
        "onloadstart",
        "onprogress",
        "onload",
        "onabort",
        "onerror",
        "onloadend",
    ] {
        let priv_s = v8::String::new(scope, &format!("_{name}")).unwrap();
        if let Some(ps) = privs_set {
            let _ = ps.add(scope, priv_s.into());
        }
        if let (Some(gf), Some(sf)) = (
            make_native_fn(
                scope,
                cb_fr_on_get,
                &format!("get {name}"),
                0,
                Some(priv_s.into()),
            ),
            make_native_fn(
                scope,
                cb_fr_on_set,
                &format!("set {name}"),
                1,
                Some(priv_s.into()),
            ),
        ) {
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, proto, k, Some(gf), Some(sf));
        }
    }
}
