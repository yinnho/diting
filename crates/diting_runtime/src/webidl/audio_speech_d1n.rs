//! Native WebIDL `OfflineAudioCompletionEvent`, `BiquadFilterNode`, `IIRFilterNode`,
//! and `speechSynthesis` (78 macOS+Google voices + utterance queue) (Phase D1n-2).
//! Replaces the second half of `crates/diting_js/js/audio.js` (together with `audio_ctx_d1n.rs`).

use super::audio_ctx_d1n::install_audio_contexts;
use super::audio_nodes_d1n::{def_acc_on, make_audio_node, make_audio_param, st_wm, ST_OAC_EV_BUF};
use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::value_families::{
    build_sub_iface, call_method, is_instance_of_global, reflect_construct, seal_iface,
};
use v8::{Local, PropertyAttribute};

pub(crate) fn audio_speech_d1n_external_refs() -> [RawCb; 8] {
    [
        cb_oac_ev_ctor,
        cb_oac_ev_buf_check,
        cb_oac_ev_rendered_buf,
        cb_biquad_ctor,
        cb_iir_ctor,
        cb_audio_filter_noop,
        cb_speech_method,
        cb_speech_timer,
    ]
}

const VOICES: &[(&str, &str, bool, bool)] = &[
    ("Alex", "en-US", true, true),
    ("Ava", "en-US", true, false),
    ("Ayumi", "ja-JP", true, false),
    ("Bad News", "en-US", true, false),
    ("Bahh", "en-US", true, false),
    ("Bells", "en-US", true, false),
    ("Boing", "en-US", true, false),
    ("Bruce", "en-US", true, false),
    ("Bubbles", "en-US", true, false),
    ("Carmit", "he-IL", true, false),
    ("Cellos", "en-US", true, false),
    ("Chan-yu", "zh-TW", true, false),
    ("Damayanti", "id-ID", true, false),
    ("Daniel", "en-GB", true, false),
    ("Deranged", "en-US", true, false),
    ("Diego", "es-AR", true, false),
    ("Ellen", "nl-BE", true, false),
    ("Fiona", "en-GB", true, false),
    ("Fred", "en-US", true, false),
    ("Good News", "en-US", true, false),
    ("Hesham", "ar-SA", true, false),
    ("Jester", "en-US", true, false),
    ("Joana", "pt-PT", true, false),
    ("Junior", "en-US", true, false),
    ("Kanya", "th-TH", true, false),
    ("Karen", "en-AU", true, false),
    ("Kathy", "en-US", true, false),
    ("Katja", "de-DE", true, false),
    ("Kyoko", "ja-JP", true, false),
    ("Laura", "sk-SK", true, false),
    ("Lekha", "hi-IN", true, false),
    ("Luciana", "pt-BR", true, false),
    ("Maged", "ar-SA", true, false),
    ("Mariska", "hu-HU", true, false),
    ("Mei-Jia", "zh-TW", true, false),
    ("Melina", "el-GR", true, false),
    ("Milena", "ru-RU", true, false),
    ("Moira", "en-IE", true, false),
    ("Monica", "es-ES", true, false),
    ("Nora", "nb-NO", true, false),
    ("Organ", "en-US", true, false),
    ("Paulina", "es-MX", true, false),
    ("Ralph", "en-US", true, false),
    ("Samantha", "en-US", true, false),
    ("Sara", "da-DK", true, false),
    ("Satu", "fi-FI", true, false),
    ("Sin-ji", "zh-HK", true, false),
    ("Tessa", "en-GB", true, false),
    ("Thomas", "fr-FR", true, false),
    ("Ting-Ting", "zh-CN", true, false),
    ("Tomas", "cs-CZ", true, false),
    ("Trinoids", "en-US", true, false),
    ("Veena", "en-IN", true, false),
    ("Victoria", "en-US", true, false),
    ("Whisper", "en-US", true, false),
    ("Xander", "nl-NL", true, false),
    ("Yelda", "tr-TR", true, false),
    ("Yuna", "ko-KR", true, false),
    ("Zosia", "pl-PL", true, false),
    ("Zuzana", "cs-CZ", true, false),
    ("Google US English", "en-US", false, false),
    ("Google UK English Female", "en-GB", false, false),
    ("Google UK English Male", "en-GB", false, false),
    ("Google Deutsch", "de-DE", false, false),
    ("Google español", "es-ES", false, false),
    ("Google français", "fr-FR", false, false),
    ("Google हिन्दी", "hi-IN", false, false),
    ("Google Bahasa Indonesia", "id-ID", false, false),
    ("Google italiano", "it-IT", false, false),
    ("Google 日本語", "ja-JP", false, false),
    ("Google 한국의", "ko-KR", false, false),
    ("Google Nederlands", "nl-NL", false, false),
    ("Google polski", "pl-PL", false, false),
    ("Google português do Brasil", "pt-BR", false, false),
    ("Google русский", "ru-RU", false, false),
    ("Google 普通话（中国大陆）", "zh-CN", false, false),
    ("Google 粤語（香港）", "zh-HK", false, false),
    ("Google闽南话（台湾）", "zh-TW", false, false),
];

unsafe extern "C" fn cb_audio_filter_noop(_info: *const v8::FunctionCallbackInfo) {}

webidl_cb!(fn cb_oac_ev_buf_check(scope, global, args, mut rv) {
    let raw = args.get(0);
    if !is_instance_of_global(scope, global, raw, "AudioBuffer") {
        if let Some(p_obj) = prop_obj(scope, global, "__diting_P") {
            let msg = v8_str(scope, "The provided value is not of type 'AudioBuffer'.");
            let _ = call_method(
                scope,
                p_obj,
                "fail",
                &[args.get(2), msg.into(), args.get(1)],
            );
        }
        return;
    }
    rv.set(raw);
});

webidl_cb!(fn cb_oac_ev_ctor(scope, global, args, mut rv) {
    let pre = "Failed to construct 'OfflineAudioCompletionEvent'";
    if args.new_target().is_undefined() {
        throw_type_error(
            scope,
            &format!(
                "{pre}: Please use the 'new' operator, this DOM object constructor cannot be called as a function."
            ),
        );
        return;
    }
    let Some(p_obj) = prop_obj(scope, global, "__diting_P") else {
        return;
    };
    let ctor_v = get_prop(scope, global, "OfflineAudioCompletionEvent")
        .unwrap_or_else(|| v8::undefined(scope).into());
    let pre_s = v8_str(scope, pre);
    let alen = v8::Integer::new(scope, args.length());
    let req2 = v8::Integer::new(scope, 2);
    if call_method(
        scope,
        p_obj,
        "args",
        &[pre_s.into(), alen.into(), req2.into(), ctor_v],
    )
    .is_none()
    {
        return;
    }
    let Some(conv) = prop_obj(scope, p_obj, "conv") else {
        return;
    };
    let Some(type_str) = call_method(
        scope,
        conv,
        "DOMString",
        &[args.get(0), pre_s.into(), ctor_v],
    ) else {
        return;
    };
    let Some(chk_fn) = make_native_fn(scope, cb_oac_ev_buf_check, "", 3, None) else {
        return;
    };
    let spec = v8::Array::new(scope, 4);
    let fl = v8::Boolean::new(scope, false);
    let tr = v8::Boolean::new(scope, true);
    let s_bool = v8_str(scope, "boolean");
    for (idx, name) in ["bubbles", "cancelable", "composed"].iter().enumerate() {
        let row = v8::Array::new(scope, 3);
        let ns = v8_str(scope, name);
        let o = v8::Object::new(scope);
        set_prop(scope, o, "def", fl.into());
        row.set_index(scope, 0, ns.into());
        row.set_index(scope, 1, s_bool.into());
        row.set_index(scope, 2, o.into());
        spec.set_index(scope, idx as u32, row.into());
    }
    let r3 = v8::Array::new(scope, 3);
    let s_rb = v8_str(scope, "renderedBuffer");
    let o3 = v8::Object::new(scope);
    set_prop(scope, o3, "req", tr.into());
    r3.set_index(scope, 0, s_rb.into());
    r3.set_index(scope, 1, chk_fn.into());
    r3.set_index(scope, 2, o3.into());
    spec.set_index(scope, 3, r3.into());

    let tname = v8_str(scope, "OfflineAudioCompletionEventInit");
    let Some(d) = call_method(
        scope,
        p_obj,
        "dict",
        &[pre_s.into(), args.get(1), tname.into(), spec.into(), ctor_v],
    )
    .and_then(as_obj) else {
        return;
    };
    let ev_init = v8::Object::new(scope);
    for k in ["bubbles", "cancelable", "composed"] {
        if let Some(v) = get_prop(scope, d, k) {
            set_prop(scope, ev_init, k, v);
        }
    }
    let Some(ev_v) = reflect_construct(
        scope,
        global,
        "Event",
        &[type_str, ev_init.into()],
        args.new_target(),
    ) else {
        return;
    };
    if let (Ok(ev_obj), Ok(nt_obj)) = (
        Local::<v8::Object>::try_from(ev_v),
        Local::<v8::Object>::try_from(args.new_target()),
    ) {
        if let Some(ntp) = get_prop(scope, nt_obj, "prototype") {
            let cur_p = ev_obj.get_prototype(scope);
            if !cur_p.map(|p| p.strict_equals(ntp)).unwrap_or(false) {
                let _ = ev_obj.set_prototype(scope, ntp);
            }
        }
    }
    if let (Some(wm), Some(rb)) = (
        st_wm(scope, args.data(), ST_OAC_EV_BUF),
        get_prop(scope, d, "renderedBuffer"),
    ) {
        wm_set(scope, wm, ev_v, rb);
    }
    rv.set(ev_v);
});

webidl_cb!(fn cb_oac_ev_rendered_buf(scope, args, mut rv) {
    let this_v: Local<v8::Value> = args.this().into();
    let Some(wm) = st_wm(scope, args.data(), ST_OAC_EV_BUF) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let has = call_method(scope, wm, "has", &[this_v])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !has {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if let Some(v) = wm_get(scope, wm, this_v) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_biquad_ctor(scope, global, args, mut rv) {
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'BiquadFilterNode': 1 argument required, but only 0 present.",
        );
        return;
    }
    let ctx = args.get(0);
    if !is_instance_of_global(scope, global, ctx, "BaseAudioContext") {
        throw_type_error(
            scope,
            "Failed to construct 'BiquadFilterNode': parameter 1 is not of type 'BaseAudioContext'.",
        );
        return;
    }
    let lp = v8_str(scope, "lowpass");
    let freq = make_audio_param(scope, global, 350.0, Some(0.0), Some(24000.0));
    let q = make_audio_param(scope, global, 1.0, None, None);
    let det = make_audio_param(scope, global, 0.0, None, None);
    let gain = make_audio_param(scope, global, 0.0, Some(-40.0), Some(40.0));
    let gfr = make_native_fn(scope, cb_audio_filter_noop, "getFrequencyResponse", 0, None).unwrap();
    if let Some(o) = make_audio_node(
        scope,
        global,
        args.data(),
        ctx,
        Some("BiquadFilterNode"),
        &[
            ("type", lp.into()),
            ("frequency", freq.into()),
            ("Q", q.into()),
            ("detune", det.into()),
            ("gain", gain.into()),
            ("getFrequencyResponse", gfr.into()),
        ],
    ) {
        rv.set(o.into());
    }
});

webidl_cb!(fn cb_iir_ctor(scope, global, args, mut rv) {
    let Some(p_obj) = prop_obj(scope, global, "__diting_P") else {
        return;
    };
    let iir_ctor =
        get_prop(scope, global, "IIRFilterNode").unwrap_or_else(|| v8::undefined(scope).into());
    let pre = v8_str(scope, "Failed to construct 'IIRFilterNode'");
    let alen = v8::Integer::new(scope, args.length());
    let req2 = v8::Integer::new(scope, 2);
    if call_method(
        scope,
        p_obj,
        "args",
        &[pre.into(), alen.into(), req2.into(), iir_ctor],
    )
    .is_none()
    {
        return;
    }
    let ctx = args.get(0);
    if !is_instance_of_global(scope, global, ctx, "BaseAudioContext") {
        let msg = v8_str(scope, "parameter 1 is not of type 'BaseAudioContext'.");
        let _ = call_method(scope, p_obj, "fail", &[iir_ctor, msg.into(), pre.into()]);
        return;
    }
    let spec = v8::Array::new(scope, 2);
    let tr = v8::Boolean::new(scope, true);
    let s_seq = v8_str(scope, "seq:double");
    for (idx, name) in ["feedback", "feedforward"].iter().enumerate() {
        let row = v8::Array::new(scope, 3);
        let ns = v8_str(scope, name);
        let o = v8::Object::new(scope);
        set_prop(scope, o, "req", tr.into());
        row.set_index(scope, 0, ns.into());
        row.set_index(scope, 1, s_seq.into());
        row.set_index(scope, 2, o.into());
        spec.set_index(scope, idx as u32, row.into());
    }
    let tname = v8_str(scope, "IIRFilterOptions");
    let Some(o) = call_method(
        scope,
        p_obj,
        "dict",
        &[pre.into(), args.get(1), tname.into(), spec.into(), iir_ctor],
    )
    .and_then(as_obj) else {
        return;
    };
    let Some(fb) = prop_arr(scope, o, "feedback") else {
        return;
    };
    let Some(ff) = prop_arr(scope, o, "feedforward") else {
        return;
    };
    let fb0 = idx_f64(scope, fb, 0).unwrap_or(f64::NAN);
    if fb0 == 0.0 {
        throw_dom_exception(
            scope,
            "Failed to construct 'IIRFilterNode': First feedback coefficient cannot be zero.",
            "InvalidStateError",
        );
        return;
    }
    let mut any_nonzero = false;
    for i in 0..ff.length() {
        let x = idx_f64(scope, ff, i).unwrap_or(0.0);
        if x != 0.0 {
            any_nonzero = true;
            break;
        }
    }
    if !any_nonzero {
        throw_dom_exception(
            scope,
            "Failed to construct 'IIRFilterNode': At least one feedforward coefficient must be non-zero.",
            "InvalidStateError",
        );
        return;
    }
    if let Some(n) = make_audio_node(
        scope,
        global,
        args.data(),
        ctx,
        Some("IIRFilterNode"),
        &[("feedforward", ff.into()), ("feedback", fb.into())],
    ) {
        rv.set(n.into());
    }
});

fn speech_lift<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ss: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    call_global(scope, global, "__diting_liftSlot", &[ss.into()]).and_then(as_obj)
}

use super::v8_util::{
    as_arr, as_obj, date_now as now_ms, idx_f64, idx_i32, idx_obj, idx_str_lossy, prop_arr,
    prop_bool, prop_f64, prop_fn, prop_obj, set_prop_bool, set_prop_f64, set_prop_str, webidl_cb,
};

fn speech_fire(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    u: Local<'_, v8::Object>,
    etype: &str,
    elapsed: f64,
    err: Option<&str>,
) {
    v8::tc_scope!(let tc, scope);
    let cname = if err.is_some() {
        "SpeechSynthesisErrorEvent"
    } else {
        "SpeechSynthesisEvent"
    };
    if let Some(ev_ctor) = prop_fn(tc, global, cname) {
        let init = v8::Object::new(tc);
        let z = v8::Integer::new(tc, 0);
        let et = v8::Number::new(tc, elapsed);
        let emp = v8_str(tc, "");
        set_prop(tc, init, "utterance", u.into());
        set_prop(tc, init, "charIndex", z.into());
        set_prop(tc, init, "charLength", z.into());
        set_prop(tc, init, "elapsedTime", et.into());
        set_prop(tc, init, "name", emp.into());
        if let Some(es) = err {
            set_prop_str(tc, init, "error", es);
        }
        let ts = v8_str(tc, etype);
        if let Some(ev) = ev_ctor.new_instance(tc, &[ts.into(), init.into()]) {
            let _ = call_method(tc, u, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

// speechSynthesis timers: [kind, ss, u?]
// 0=voiceschanged (40ms), 1=utterance start (0ms), 2=utterance end (left ms), 3=cancel error (0ms)
webidl_cb!(fn cb_speech_timer(scope, global, args) {
    let Some(cfg) = as_arr(args.data()) else {
        return;
    };
    let kind = idx_i32(scope, cfg, 0).unwrap_or(-1);
    let Some(ss) = idx_obj(scope, cfg, 1) else {
        return;
    };
    match kind {
        0 => {
            set_prop_bool(scope, ss, "_loaded", true);
            v8::tc_scope!(let tc, scope);
            if let Some(ec) = prop_fn(tc, global, "Event") {
                let vs = v8_str(tc, "voiceschanged");
                if let Some(ev) = ec.new_instance(tc, &[vs.into()]) {
                    if let Some(onvc) = prop_fn(tc, ss, "onvoiceschanged") {
                        let _ = onvc.call(tc, ss.into(), &[ev.into()]);
                    }
                    let _ = call_method(tc, ss, "dispatchEvent", &[ev.into()]);
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        }
        1 => {
            let Some(u) = idx_obj(scope, cfg, 2) else {
                return;
            };
            let cur = prop_obj(scope, ss, "_q").and_then(|q| get_prop(scope, q, "cur"));
            if !cur.map(|c| c.strict_equals(u.into())).unwrap_or(false) {
                return;
            }
            speech_fire(scope, global, u, "start", 0.0, None);
            let _ = call_method(scope, ss, "_arm", &[]);
        }
        2 => {
            let Some(u) = idx_obj(scope, cfg, 2) else {
                return;
            };
            let Some(q) = prop_obj(scope, ss, "_q") else {
                return;
            };
            let cur = get_prop(scope, q, "cur");
            if !cur.map(|c| c.strict_equals(u.into())).unwrap_or(false) {
                return;
            }
            let nl = v8::null(scope);
            set_prop(scope, q, "timer", nl.into());
            set_prop(scope, q, "cur", nl.into());
            let list_len = prop_arr(scope, q, "list").map(|a| a.length()).unwrap_or(0);
            if let Some(sl) = speech_lift(scope, global, ss) {
                let fl = v8::Boolean::new(scope, false);
                let pend = v8::Boolean::new(scope, list_len > 0);
                set_prop(scope, sl, "speaking", fl.into());
                set_prop(scope, sl, "pending", pend.into());
            }
            let left = prop_f64(scope, q, "left").unwrap_or(0.0);
            speech_fire(scope, global, u, "end", left / 1000.0, None);
            let _ = call_method(scope, ss, "_next", &[]);
        }
        3 => {
            if let Some(u) = idx_obj(scope, cfg, 2) {
                speech_fire(scope, global, u, "error", 0.0, Some("canceled"));
            }
        }
        _ => {}
    }
});

// speechSynthesis methods:
// 0=getVoices, 1=speak, 2=_fire, 3=_next, 4=_arm, 5=cancel, 6=pause, 7=resume
webidl_cb!(fn cb_speech_method(scope, global, args, mut rv) {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            // getVoices()
            let loaded = prop_bool(scope, this, "_loaded");
            if !loaded {
                let armed = prop_bool(scope, this, "_armTimer");
                if !armed {
                    set_prop_bool(scope, this, "_armTimer", true);
                    let cfg = v8::Array::new(scope, 2);
                    let k0 = v8::Integer::new(scope, 0);
                    cfg.set_index(scope, 0, k0.into());
                    cfg.set_index(scope, 1, this.into());
                    if let Some(cb) =
                        make_native_fn(scope, cb_speech_timer, "", 0, Some(cfg.into()))
                    {
                        let ms = v8::Integer::new(scope, 40);
                        let _ = call_global(scope, global, "setTimeout", &[cb.into(), ms.into()]);
                    }
                }
                rv.set(v8::Array::new(scope, 0).into());
                return;
            }
            let voices = match prop_arr(scope, this, "_voices") {
                Some(a) => a,
                None => {
                    let arr = v8::Array::new(scope, VOICES.len() as i32);
                    for (i, &(name, lang, local, def)) in VOICES.iter().enumerate() {
                        let ns = v8_str(scope, name);
                        let ls = v8_str(scope, lang);
                        let lb = v8::Boolean::new(scope, local);
                        let db = v8::Boolean::new(scope, def);
                        if let Some(v) = call_global(
                            scope,
                            global,
                            "__diting_speechVoice",
                            &[ns.into(), ls.into(), lb.into(), db.into()],
                        ) {
                            arr.set_index(scope, i as u32, v);
                        }
                    }
                    set_prop(scope, this, "_voices", arr.into());
                    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
                    arr
                }
            };
            if let Some(sl) = call_method(scope, voices.into(), "slice", &[]) {
                rv.set(sl);
            }
        }
        1 => {
            // speak(utterance)
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'speak' on 'SpeechSynthesis': 1 argument required, but only 0 present.",
                );
                return;
            }
            let u = args.get(0);
            let is_u = call_global(scope, global, "__diting_isUtterance", &[u])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !is_u {
                throw_type_error(
                    scope,
                    "Failed to execute 'speak' on 'SpeechSynthesis': parameter 1 is not of type 'SpeechSynthesisUtterance'.",
                );
                return;
            }
            let q = match prop_obj(scope, this, "_q") {
                Some(o) => o,
                None => {
                    let o = v8::Object::new(scope);
                    let list = v8::Array::new(scope, 0);
                    let nl = v8::null(scope);
                    let z = v8::Integer::new(scope, 0);
                    set_prop(scope, o, "list", list.into());
                    set_prop(scope, o, "cur", nl.into());
                    set_prop(scope, o, "timer", nl.into());
                    set_prop(scope, o, "t0", z.into());
                    set_prop(scope, o, "left", z.into());
                    set_prop(scope, this, "_q", o.into());
                    o
                }
            };
            let list = prop_arr(scope, q, "list").unwrap();
            let idx = list.length();
            list.set_index(scope, idx, u);
            let cur_truthy = prop_bool(scope, q, "cur");
            let new_len = list.length();
            let pend = new_len > if cur_truthy { 0 } else { 1 };
            if let Some(sl) = speech_lift(scope, global, this) {
                set_prop_bool(scope, sl, "pending", pend);
            }
            if !cur_truthy {
                let _ = call_method(scope, this, "_next", &[]);
            }
        }
        2 => {
            if let Some(u) = as_obj(args.get(0)) {
                let et = args.get(1).to_rust_string_lossy(scope);
                let extra = as_obj(args.get(2));
                let elapsed = extra
                    .and_then(|o| get_prop(scope, o, "elapsedTime"))
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let err = extra
                    .and_then(|o| get_prop(scope, o, "error"))
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope));
                speech_fire(scope, global, u, &et, elapsed, err.as_deref());
            }
        }
        3 => {
            // _next()
            let q = prop_obj(scope, this, "_q");
            let cur_truthy = q
                .and_then(|qo| get_prop(scope, qo, "cur"))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            let list = q
                .and_then(|qo| get_prop(scope, qo, "list"))
                .and_then(as_arr);
            if q.is_none() || cur_truthy || list.map(|l| l.length()).unwrap_or(0) == 0 {
                if let Some(sl) = speech_lift(scope, global, this) {
                    let fl = v8::Boolean::new(scope, false);
                    set_prop(scope, sl, "speaking", fl.into());
                    set_prop(scope, sl, "pending", fl.into());
                }
                return;
            }
            let q = q.unwrap();
            let list = list.unwrap();
            let Some(u) = call_method(scope, list.into(), "shift", &[]).and_then(as_obj) else {
                return;
            };
            set_prop(scope, q, "cur", u.into());
            if let Some(sl) = speech_lift(scope, global, this) {
                let tr = v8::Boolean::new(scope, true);
                let pend = v8::Boolean::new(scope, list.length() > 0);
                set_prop(scope, sl, "speaking", tr.into());
                set_prop(scope, sl, "pending", pend.into());
            }
            let rate = prop_f64(scope, u, "rate")
                .filter(|&r| r > 0.0)
                .unwrap_or(1.0);
            let text_len = get_prop(scope, u, "text")
                .map(|v| v.to_rust_string_lossy(scope).encode_utf16().count() as f64)
                .unwrap_or(0.0);
            let left = (text_len * 60.0 / rate).clamp(60.0, 5000.0);
            set_prop_f64(scope, q, "left", left);
            let cfg = v8::Array::new(scope, 3);
            let k1 = v8::Integer::new(scope, 1);
            cfg.set_index(scope, 0, k1.into());
            cfg.set_index(scope, 1, this.into());
            cfg.set_index(scope, 2, u.into());
            if let Some(cb) = make_native_fn(scope, cb_speech_timer, "", 0, Some(cfg.into())) {
                let z = v8::Integer::new(scope, 0);
                let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
            }
        }
        4 => {
            // _arm()
            let Some(q) = prop_obj(scope, this, "_q") else {
                return;
            };
            let Some(u) = prop_obj(scope, q, "cur") else {
                return;
            };
            if prop_bool(scope, this, "paused") {
                return;
            }
            let t0 = now_ms(scope, global);
            set_prop_f64(scope, q, "t0", t0);
            let left =
                get_prop(scope, q, "left").unwrap_or_else(|| v8::Integer::new(scope, 60).into());
            let cfg = v8::Array::new(scope, 3);
            let k2 = v8::Integer::new(scope, 2);
            cfg.set_index(scope, 0, k2.into());
            cfg.set_index(scope, 1, this.into());
            cfg.set_index(scope, 2, u.into());
            if let Some(cb) = make_native_fn(scope, cb_speech_timer, "", 0, Some(cfg.into())) {
                if let Some(tid) = call_global(scope, global, "setTimeout", &[cb.into(), left]) {
                    set_prop(scope, q, "timer", tid);
                }
            }
        }
        5 => {
            // cancel()
            let Some(q) = prop_obj(scope, this, "_q") else {
                return;
            };
            if let Some(tid) = get_prop(scope, q, "timer") {
                if tid.boolean_value(scope) {
                    let _ = call_global(scope, global, "clearTimeout", &[tid]);
                    let nl = v8::null(scope);
                    set_prop(scope, q, "timer", nl.into());
                }
            }
            let mut all = Vec::new();
            if let Some(cur) = get_prop(scope, q, "cur") {
                if cur.boolean_value(scope) {
                    all.push(cur);
                }
            }
            if let Some(list) = prop_arr(scope, q, "list") {
                for i in 0..list.length() {
                    if let Some(u) = list.get_index(scope, i) {
                        all.push(u);
                    }
                }
            }
            let nl = v8::null(scope);
            let empty = v8::Array::new(scope, 0);
            set_prop(scope, q, "cur", nl.into());
            set_prop(scope, q, "list", empty.into());
            if let Some(sl) = speech_lift(scope, global, this) {
                let fl = v8::Boolean::new(scope, false);
                set_prop(scope, sl, "speaking", fl.into());
                set_prop(scope, sl, "pending", fl.into());
                set_prop(scope, sl, "paused", fl.into());
            }
            let z = v8::Integer::new(scope, 0);
            for u in all {
                let cfg = v8::Array::new(scope, 3);
                let k3 = v8::Integer::new(scope, 3);
                cfg.set_index(scope, 0, k3.into());
                cfg.set_index(scope, 1, this.into());
                cfg.set_index(scope, 2, u);
                if let Some(cb) = make_native_fn(scope, cb_speech_timer, "", 0, Some(cfg.into())) {
                    let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
                }
            }
        }
        6 => {
            // pause()
            if prop_bool(scope, this, "paused") {
                return;
            }
            if let Some(sl) = speech_lift(scope, global, this) {
                set_prop_bool(scope, sl, "paused", true);
            }
            if let Some(q) = prop_obj(scope, this, "_q") {
                if let Some(cur) = prop_obj(scope, q, "cur") {
                    if let Some(tid) = get_prop(scope, q, "timer") {
                        if tid.boolean_value(scope) {
                            let _ = call_global(scope, global, "clearTimeout", &[tid]);
                            let nl = v8::null(scope);
                            set_prop(scope, q, "timer", nl.into());
                            let left = prop_f64(scope, q, "left").unwrap_or(0.0);
                            let t0 = prop_f64(scope, q, "t0").unwrap_or(0.0);
                            let rem = (left - (now_ms(scope, global) - t0)).max(0.0);
                            set_prop_f64(scope, q, "left", rem);
                        }
                    }
                    speech_fire(scope, global, cur, "pause", 0.0, None);
                }
            }
        }
        7 => {
            // resume()
            if !prop_bool(scope, this, "paused") {
                return;
            }
            if let Some(sl) = speech_lift(scope, global, this) {
                set_prop_bool(scope, sl, "paused", false);
            }
            if let Some(q) = prop_obj(scope, this, "_q") {
                if let Some(cur) = prop_obj(scope, q, "cur") {
                    speech_fire(scope, global, cur, "resume", 0.0, None);
                    let _ = call_method(scope, this, "_arm", &[]);
                }
            }
        }
        _ => {}
    }
});

pub fn install_audio_and_speech(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(slot) = install_audio_contexts(scope, global) else {
        return;
    };

    // OfflineAudioCompletionEvent extends Event
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "OfflineAudioCompletionEvent",
        2,
        "Event",
        cb_oac_ev_ctor,
        Some(slot),
    ) {
        if let Some(gf) = make_native_fn(
            scope,
            cb_oac_ev_rendered_buf,
            "get renderedBuffer",
            0,
            Some(slot),
        ) {
            def_acc_on(scope, global, proto, "renderedBuffer", gf, None);
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // BiquadFilterNode extends AudioNode
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "BiquadFilterNode",
        1,
        "AudioNode",
        cb_biquad_ctor,
        Some(slot),
    ) {
        seal_iface(scope, ctor, proto);
    }

    // IIRFilterNode extends AudioNode
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "IIRFilterNode",
        2,
        "AudioNode",
        cb_iir_ctor,
        Some(slot),
    ) {
        if let Some(f) =
            make_native_fn(scope, cb_audio_filter_noop, "getFrequencyResponse", 3, None)
        {
            let k = v8_str(scope, "getFrequencyResponse");
            let _ = proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
        seal_iface(scope, ctor, proto);
    }

    // EventTarget.prototype constructor-last ordering (matching audio.js P4 sweep)
    if let Some(etp) = prop_obj(scope, global, "EventTarget")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    {
        if let Some(names) = etp.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            let first = idx_str_lossy(scope, names, 0).unwrap_or_default();
            if first == "constructor" {
                if let Some(c) = get_prop(scope, etp, "constructor") {
                    let ck = v8_str(scope, "constructor");
                    let _ = etp.delete(scope, ck.into());
                    let _ =
                        etp.define_own_property(scope, ck.into(), c, PropertyAttribute::DONT_ENUM);
                }
            }
        }
    }

    // globalThis.speechSynthesis
    let ss = v8::Object::new(scope);
    let fl = v8::Boolean::new(scope, false);
    let nl = v8::null(scope);
    set_prop(scope, ss, "speaking", fl.into());
    set_prop(scope, ss, "pending", fl.into());
    set_prop(scope, ss, "paused", fl.into());
    set_prop(scope, ss, "_loaded", fl.into());
    set_prop(scope, ss, "onvoiceschanged", nl.into());
    for (name, len, op) in [
        ("getVoices", 0, 0),
        ("speak", 1, 1),
        ("_fire", 3, 2),
        ("_next", 0, 3),
        ("_arm", 0, 4),
        ("cancel", 0, 5),
        ("pause", 0, 6),
        ("resume", 0, 7),
    ] {
        let dv = v8::Integer::new(scope, op);
        if let Some(f) = make_native_fn(scope, cb_speech_method, name, len, Some(dv.into())) {
            set_prop(scope, ss, name, f.into());
        }
    }
    set_prop(scope, global, "speechSynthesis", ss.into());

    if let Some(ssu) = get_prop(scope, global, "SpeechSynthesisUtterance") {
        let _ = call_global(scope, global, "_markNative", &[ssu]);
    }
}
