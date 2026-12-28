//! `AudioWorkletGlobalScope` `WorkletPerformance` bindings and
//! `OfflineAudioContext.startRendering()` processor render-quantum driver.
//!
//! Split out of `worklet.rs` so each module stays focused and below the
//! god-file cap.

use v8::{Local, PropertyAttribute};

use super::worklet::{PRIV_AW_ID, worklet_reg};
use crate::webidl::core::convert::{illegal_invocation, throw_type_error};
use crate::webidl::core::v8_util::{as_fn, prop_obj, webidl_cb};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::security::trusted_types::priv_key;
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::obj_create_proto;

const PRIV_AW_PERF_INST: &str = "diting:aw_perf_inst";
const PRIV_AW_PERF_TO: &str = "diting:aw_perf_to";
const PRIV_AW_PERF_LAST: &str = "diting:aw_perf_last";
const PRIV_AW_PERF_COI: &str = "diting:aw_perf_coi";

webidl_cb!(fn cb_worklet_perf_ctor(scope, _args) {
    throw_type_error(scope, "Illegal constructor");
});

webidl_cb!(fn cb_worklet_perf_now(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let pk_to = priv_key(scope, PRIV_AW_PERF_TO);
    let Some(to) = this
        .get_private(scope, pk_to)
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
    else {
        illegal_invocation(scope);
        return None;
    };
    let pk_last = priv_key(scope, PRIV_AW_PERF_LAST);
    let last = this
        .get_private(scope, pk_last)
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let pk_coi = priv_key(scope, PRIV_AW_PERF_COI);
    let coi = this
        .get_private(scope, pk_coi)
        .is_some_and(|v| v.boolean_value(scope));
    let mut ms = crate::webidl::perf::perf_api::coarsen_elapsed_ms(
        crate::webidl::perf::perf_api::raw_epoch_ms_now() - to,
        coi,
    );
    if ms < last {
        ms = last;
    }
    let mv = v8::Number::new(scope, ms);
    let _ = this.set_private(scope, pk_last, mv.into());
    rv.set(mv.into());
});

webidl_cb!(fn cb_aw_perf_get(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    let pk = priv_key(scope, PRIV_AW_PERF_INST);
    let Some(p) = this.get_private(scope, pk).filter(|v| !v.is_undefined()) else {
        illegal_invocation(scope);
        return None;
    };
    rv.set(p);
});

webidl_cb!(fn cb_aw_perf_set(scope, args) -> Option<()> {
    let this = args.this();
    let pk = priv_key(scope, PRIV_AW_PERF_INST);
    if this.get_private(scope, pk).is_none_or(|v| v.is_undefined()) {
        illegal_invocation(scope);
        return None;
    }
    let k = v8_str(scope, "performance");
    let mut desc = v8::PropertyDescriptor::new_from_value_writable(args.get(0), true);
    desc.set_enumerable(true);
    desc.set_configurable(true);
    let _ = this.define_property(scope, k.into(), &desc);
});

/// Install W3C HR-Time `WorkletPerformance` and `[SameObject, Replaceable]`
/// `performance` on `AudioWorkletGlobalScope`.
pub(super) fn install_worklet_performance(
    wscope: &mut v8::PinScope<'_, '_>,
    wg: Local<'_, v8::Object>,
    owning_time_origin: f64,
    owning_coi: bool,
) {
    let Some(wp_ctor) = make_ctor(wscope, cb_worklet_perf_ctor, "WorkletPerformance", 0, None)
    else {
        return;
    };
    if let Some(wp_proto) = prop_obj(wscope, wp_ctor.into(), "prototype") {
        let tag_sym = v8::Symbol::get_to_string_tag(wscope);
        let tag_v = v8_str(wscope, "WorkletPerformance");
        let _ = wp_proto.define_own_property(
            wscope,
            tag_sym.into(),
            tag_v.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );
        if let Some(now_fn) = make_native_fn(wscope, cb_worklet_perf_now, "now", 0, None) {
            set_prop(wscope, wp_proto, "now", now_fn.into());
        }
        let perf_inst =
            obj_create_proto(wscope, wp_proto).unwrap_or_else(|| v8::Object::new(wscope));
        let pk_to = priv_key(wscope, PRIV_AW_PERF_TO);
        let pk_last = priv_key(wscope, PRIV_AW_PERF_LAST);
        let pk_coi = priv_key(wscope, PRIV_AW_PERF_COI);
        let to_v = v8::Number::new(wscope, owning_time_origin);
        let zero_v = v8::Number::new(wscope, 0.0);
        let coi_v = v8::Boolean::new(wscope, owning_coi);
        let _ = perf_inst.set_private(wscope, pk_to, to_v.into());
        let _ = perf_inst.set_private(wscope, pk_last, zero_v.into());
        let _ = perf_inst.set_private(wscope, pk_coi, coi_v.into());
        let pk_inst = priv_key(wscope, PRIV_AW_PERF_INST);
        let _ = wg.set_private(wscope, pk_inst, perf_inst.into());
        if let (Some(gf), Some(sf)) = (
            make_native_fn(wscope, cb_aw_perf_get, "get performance", 0, None),
            make_native_fn(wscope, cb_aw_perf_set, "set performance", 1, None),
        ) {
            let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let pk = v8_str(wscope, "performance");
            let _ = wg.define_property(wscope, pk.into(), &desc);
        }
    }
    let wk = v8_str(wscope, "WorkletPerformance");
    let _ = wg.define_own_property(
        wscope,
        wk.into(),
        wp_ctor.into(),
        PropertyAttribute::DONT_ENUM,
    );
}

/// Drive registered `AudioWorkletProcessor.prototype.process()` callbacks for
/// `num_quanta` 128-frame render quanta when `OfflineAudioContext.startRendering()` runs.
pub(crate) fn run_audio_worklet_processors(
    scope: &mut v8::PinScope<'_, '_>,
    audio_ctx: Local<'_, v8::Object>,
    num_quanta: u32,
    sample_rate: f64,
) {
    let Some(aw_obj) = prop_obj(scope, audio_ctx, "audioWorklet") else {
        return;
    };
    let pk = priv_key(scope, PRIV_AW_ID);
    let Some(aw_id) = aw_obj
        .get_private(scope, pk)
        .and_then(|v| v.number_value(scope))
        .map(|n| n as u64)
        .filter(|&n| n > 0)
    else {
        return;
    };
    let Some(reg) = worklet_reg(scope) else {
        return;
    };
    let (wctx_g, procs) = {
        let borrow = reg.borrow();
        let Some(realm) = borrow.audio_worklets.get(&aw_id) else {
            return;
        };
        if realm.active_processors.is_empty() {
            return;
        }
        (realm.context.clone(), realm.active_processors.clone())
    };
    let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
        sample_rate
    } else {
        44100.0
    };
    let mut alive = vec![true; procs.len()];
    {
        v8::scope!(let hs, scope);
        let wctx = Local::new(hs, &wctx_g);
        let wscope = &mut v8::ContextScope::new(hs, wctx);
        let wg = wctx.global(wscope);
        let sr_v = v8::Number::new(wscope, sr);
        set_prop(wscope, wg, "sampleRate", sr_v.into());
        for q in 0..num_quanta.clamp(1, 2048) {
            if !alive.iter().any(|&a| a) {
                break;
            }
            let frame = (q as f64) * 128.0;
            let cf_v = v8::Number::new(wscope, frame);
            let ct_v = v8::Number::new(wscope, frame / sr);
            set_prop(wscope, wg, "currentFrame", cf_v.into());
            set_prop(wscope, wg, "currentTime", ct_v.into());
            for (idx, pg) in procs.iter().enumerate() {
                if !alive[idx] {
                    continue;
                }
                let proc_obj = Local::new(wscope, pg);
                let Some(proc_fn) = get_prop(wscope, proc_obj, "process").and_then(as_fn) else {
                    alive[idx] = false;
                    continue;
                };
                let (ins, outs, params) = (
                    v8::Array::new(wscope, 0),
                    v8::Array::new(wscope, 0),
                    v8::Object::new(wscope),
                );
                v8::tc_scope!(let tc, wscope);
                let keep = proc_fn
                    .call(
                        tc,
                        proc_obj.into(),
                        &[ins.into(), outs.into(), params.into()],
                    )
                    .is_some_and(|v| v.boolean_value(tc));
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                    alive[idx] = false;
                } else if !keep {
                    alive[idx] = false;
                }
            }
        }
    }
    let mut borrow = reg.borrow_mut();
    if let Some(realm) = borrow.audio_worklets.get_mut(&aw_id) {
        let mut idx = 0usize;
        realm.active_processors.retain(|_| {
            let keep = alive.get(idx).copied().unwrap_or(true);
            idx += 1;
            keep
        });
    }
}
