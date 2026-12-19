//! Native WebIDL `SpeechRecognition` API & installer (Phase C3b).

use super::convert::{
    boolean, dom_string, fail, illegal_invocation, new_dom_exception, sequence,
    throw_dom_exception, unsigned_long,
};
use super::finalize::obj_helpers;
use super::finalize_window::{define_accessor, make_native_fn};
use super::notification_api::call_event_state_trusted;
use super::speech_types::{
    cb_cce_ctor, cb_cce_get, cb_sg_ctor, cb_sg_src_get, cb_sg_src_set, cb_sg_weight_get,
    cb_sg_weight_set, cb_sgl_add_str, cb_sgl_add_uri, cb_sgl_ctor, cb_sgl_item, cb_sgl_len_get,
    cb_sre_ctor, cb_sre_get, cb_sree_ctor, cb_sree_get, rejected_promise, resolved_promise,
    PRIV_SGL,
};
use super::v8_util::{
    as_arr, as_fn, as_obj, idx_obj, istr, priv_get_obj, priv_has_val, priv_set_val, webidl_cb,
};
use super::value_families::{
    build_iface, build_sub_iface, call_method, define_method_on, reflect_construct, require_args,
    require_new, seal_iface,
};
use v8::{FunctionCallbackArguments, Local, Name, PropertyAttribute};

const PRIV_SR: &[u8] = b"diting#speech_rec";

crate::webidl::v8_util::ext_refs!(=>
    cb_sg_ctor, cb_sg_src_get, cb_sg_src_set, cb_sg_weight_get, cb_sg_weight_set, cb_sgl_ctor,
    cb_sgl_len_get, cb_sgl_add_str, cb_sgl_add_uri, cb_sgl_item, cb_sree_ctor, cb_sree_get,
    cb_sre_ctor, cb_sre_get, cb_sr_ctor, cb_sr_prop_get, cb_sr_prop_set, cb_sr_start,
    cb_sr_stop_or_abort, cb_sr_fire_start, cb_sr_fire_end, cb_sr_available, cb_sr_install,
    cb_cce_ctor, cb_cce_get,
);

// ---------------------------------------------------------------------------
// SpeechRecognition
// ---------------------------------------------------------------------------

const SR_HANDLERS: &[&str] = &[
    "audiostart",
    "soundstart",
    "speechstart",
    "speechend",
    "soundend",
    "audioend",
    "result",
    "nomatch",
    "error",
    "start",
    "end",
];

const SR_PROPS: &[&str] = &[
    "grammars",
    "lang",
    "continuous",
    "interimResults",
    "maxAlternatives",
    "unspokenPunctuation",
    "quality",
    "processLocally",
    "phrases",
];

webidl_cb!(fn cb_sr_ctor(scope, args, mut rv) {
    const PRE: &str = "Failed to construct 'SpeechRecognition'";
    if !require_new(scope, &args, PRE) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(r) = reflect_construct(scope, global, "EventTarget", &[], args.new_target()) else {
        return;
    };
    let glk = istr(scope, b"SpeechGrammarList");
    let grammars: Local<v8::Value> = global
        .get(scope, glk.into())
        .and_then(as_fn)
        .and_then(|c| c.new_instance(scope, &[]))
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());

    let handlers = v8::Array::new(scope, SR_HANDLERS.len() as i32);
    for i in 0..SR_HANDLERS.len() {
        handlers.set_index(scope, i as u32, v8::null(scope).into());
    }
    let st = v8::Object::new(scope);
    let pairs: [(&str, Local<v8::Value>); 12] = [
        ("grammars", grammars),
        ("lang", v8::String::empty(scope).into()),
        ("continuous", v8::Boolean::new(scope, false).into()),
        ("interimResults", v8::Boolean::new(scope, false).into()),
        ("maxAlternatives", v8::Integer::new(scope, 1).into()),
        ("unspokenPunctuation", v8::Boolean::new(scope, false).into()),
        ("quality", istr(scope, b"command").into()),
        ("processLocally", v8::Boolean::new(scope, false).into()),
        ("phrases", v8::Array::new(scope, 0).into()),
        ("h", handlers.into()),
        ("started", v8::Boolean::new(scope, false).into()),
        ("timer", v8::null(scope).into()),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, ks.into(), v);
    }
    priv_set_val(scope, r, PRIV_SR, st.into());
    rv.set(r);
});

webidl_cb!(fn cb_sr_prop_get(scope, args, mut rv) {
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let Some(&prop) = SR_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_SR) else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, prop).unwrap();
    if let Some(v) = st.get(scope, k.into()) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_sr_prop_set(scope, args) {
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let Some(&prop) = SR_PROPS.get(idx) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_SR) else {
        illegal_invocation(scope);
        return;
    };
    let v = args.get(0);
    let pre = format!("Failed to set the '{prop}' property on 'SpeechRecognition'");
    let k = v8::String::new(scope, prop).unwrap();
    match prop {
        "grammars" => {
            if !v.is_object() || v.is_null() || v.is_function() || !priv_has_val(scope, v, PRIV_SGL)
            {
                fail(
                    scope,
                    "Failed to convert value to 'SpeechGrammarList'.",
                    Some(&pre),
                );
                return;
            }
            let _ = st.set(scope, k.into(), v);
        }
        "lang" => {
            let Some(s) = dom_string(scope, v, &pre) else {
                return;
            };
            let _ = st.set(scope, k.into(), v8::String::new(scope, &s).unwrap().into());
        }
        "continuous" | "interimResults" | "unspokenPunctuation" | "processLocally" => {
            let b = boolean(scope, v);
            let _ = st.set(scope, k.into(), v8::Boolean::new(scope, b).into());
        }
        "maxAlternatives" => {
            let Some(n) = unsigned_long(scope, v, &pre) else {
                return;
            };
            let _ = st.set(scope, k.into(), v8::Number::new(scope, n).into());
        }
        "quality" => {
            let Some(s) = dom_string(scope, v, &pre) else {
                return;
            };
            if matches!(s.as_str(), "command" | "dictation" | "conversation") {
                let _ = st.set(scope, k.into(), v8::String::new(scope, &s).unwrap().into());
            }
        }
        "phrases" => {
            let Some(items) = sequence(scope, v, &pre) else {
                return;
            };
            let global = scope.get_current_context().global(scope);
            let pk = istr(scope, b"__diting_isSpeechPhrase");
            let is_phrase = global.get(scope, pk.into()).and_then(as_fn);
            let arr = v8::Array::new(scope, items.len() as i32);
            for (i, item) in items.into_iter().enumerate() {
                let ok = item.is_object()
                    && !item.is_null()
                    && !item.is_function()
                    && is_phrase
                        .and_then(|f| f.call(scope, global.into(), &[item]))
                        .is_some_and(|r| r.boolean_value(scope));
                if !ok {
                    fail(
                        scope,
                        "Failed to convert value to 'SpeechRecognitionPhrase'.",
                        Some(&pre),
                    );
                    return;
                }
                arr.set_index(scope, i as u32, item);
            }
            let _ = st.set(scope, k.into(), arr.into());
        }
        _ => {}
    }
});

webidl_cb!(fn cb_sr_fire_start(scope, args) {
    let Some(pair) = as_arr(args.data()) else {
        return;
    };
    let (Some(r), Some(st)) = (idx_obj(scope, pair, 0), idx_obj(scope, pair, 1)) else {
        return;
    };
    let tk = istr(scope, b"timer");
    let sk = istr(scope, b"started");
    let _ = st.set(scope, tk.into(), v8::null(scope).into());

    let global = scope.get_current_context().global(scope);
    let ek = istr(scope, b"SpeechRecognitionErrorEvent");
    if let Some(ec) = global.get(scope, ek.into()).and_then(as_fn) {
        let init = v8::Object::new(scope);
        let errk = istr(scope, b"error");
        let _ = init.set(scope, errk.into(), istr(scope, b"not-allowed").into());
        let ev_t: Local<v8::Value> = istr(scope, b"error").into();
        if let Some(ev) = ec.new_instance(scope, &[ev_t, init.into()]) {
            call_event_state_trusted(scope, global, ev.into());
            let _ = call_method(scope, r, "dispatchEvent", &[ev.into()]);
        }
    }
    let _ = st.set(scope, sk.into(), v8::Boolean::new(scope, false).into());
    let evk = istr(scope, b"Event");
    if let Some(evc) = global.get(scope, evk.into()).and_then(as_fn) {
        let end_t: Local<v8::Value> = istr(scope, b"end").into();
        if let Some(ev) = evc.new_instance(scope, &[end_t]) {
            call_event_state_trusted(scope, global, ev.into());
            let _ = call_method(scope, r, "dispatchEvent", &[ev.into()]);
        }
    }
});

webidl_cb!(fn cb_sr_fire_end(scope, args) {
    let Some(pair) = as_arr(args.data()) else {
        return;
    };
    let (Some(r), Some(st)) = (idx_obj(scope, pair, 0), idx_obj(scope, pair, 1)) else {
        return;
    };
    let tk = istr(scope, b"timer");
    let sk = istr(scope, b"started");
    let _ = st.set(scope, tk.into(), v8::null(scope).into());
    let _ = st.set(scope, sk.into(), v8::Boolean::new(scope, false).into());
    let global = scope.get_current_context().global(scope);
    let evk = istr(scope, b"Event");
    if let Some(evc) = global.get(scope, evk.into()).and_then(as_fn) {
        let end_t: Local<v8::Value> = istr(scope, b"end").into();
        if let Some(ev) = evc.new_instance(scope, &[end_t]) {
            call_event_state_trusted(scope, global, ev.into());
            let _ = call_method(scope, r, "dispatchEvent", &[ev.into()]);
        }
    }
});

webidl_cb!(fn cb_sr_start(scope, args) {
    let this = args.this();
    let Some(st) = priv_get_obj(scope, this, PRIV_SR) else {
        illegal_invocation(scope);
        return;
    };
    let sk = istr(scope, b"started");
    if st
        .get(scope, sk.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        throw_dom_exception(
            scope,
            "Failed to execute 'start' on 'SpeechRecognition': recognition has already started.",
            "InvalidStateError",
        );
        return;
    }
    let _ = st.set(scope, sk.into(), v8::Boolean::new(scope, true).into());
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, this.into());
    pair.set_index(scope, 1, st.into());
    if let Some(f) = v8::Function::builder_raw(cb_sr_fire_start)
        .data(pair.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let global = scope.get_current_context().global(scope);
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        if let Some(tid) = call_method(scope, global, "setTimeout", &[f.into(), zero]) {
            let tk = istr(scope, b"timer");
            let _ = st.set(scope, tk.into(), tid);
        }
    }
});

webidl_cb!(fn cb_sr_stop_or_abort(scope, args) {
    let this = args.this();
    let Some(st) = priv_get_obj(scope, this, PRIV_SR) else {
        illegal_invocation(scope);
        return;
    };
    let sk = istr(scope, b"started");
    if !st
        .get(scope, sk.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let tk = istr(scope, b"timer");
    if let Some(tid) = st.get(scope, tk.into()) {
        if !tid.is_null() && !tid.is_undefined() {
            let _ = call_method(scope, global, "clearTimeout", &[tid]);
        }
    }
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, this.into());
    pair.set_index(scope, 1, st.into());
    if let Some(f) = v8::Function::builder_raw(cb_sr_fire_end)
        .data(pair.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        if let Some(tid) = call_method(scope, global, "setTimeout", &[f.into(), zero]) {
            let _ = st.set(scope, tk.into(), tid);
        }
    }
});

const LOCAL_LANGS: &[&str] = &[
    "en", "zh", "es", "fr", "de", "ja", "ko", "it", "pt", "ru", "ar", "hi", "nl", "pl", "tr", "sv",
];

fn parse_sr_options(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments,
    method: &str,
) -> Option<(Vec<String>, bool)> {
    let pre = format!("Failed to execute '{method}' on 'SpeechRecognition'");
    if !require_args(scope, args.length(), 1, &pre) {
        return None;
    }
    let o_v = args.get(0);
    if o_v.is_null_or_undefined() || (!o_v.is_object() && !o_v.is_function()) {
        fail(
            scope,
            "The provided value is not of type 'SpeechRecognitionOptions'.",
            Some(&pre),
        );
        return None;
    }
    let o = as_obj(o_v)?;
    let lk = istr(scope, b"langs");
    let lv = o.get(scope, lk.into())?;
    let lp = format!("{pre}: Failed to read the 'langs' property from 'SpeechRecognitionOptions'");
    if lv.is_undefined() {
        fail(scope, "Required member is undefined.", Some(&lp));
        return None;
    }
    let raw_items = sequence(scope, lv, &lp)?;
    let mut langs = Vec::with_capacity(raw_items.len());
    for item in raw_items {
        let s = dom_string(scope, item, &lp)?;
        langs.push(s);
    }
    if langs.is_empty() {
        fail(scope, "Langs array cannot be empty.", Some(&pre));
        return None;
    }
    let pk = istr(scope, b"processLocally");
    let local = o.get(scope, pk.into()).is_some_and(|v| boolean(scope, v));
    Some((langs, local))
}

fn sr_availability(langs: &[String], local: bool) -> &'static str {
    if !local {
        return "available";
    }
    let all_known = langs.iter().all(|l| {
        let base = l.split('-').next().unwrap_or("").to_ascii_lowercase();
        LOCAL_LANGS.contains(&base.as_str())
    });
    if all_known {
        "downloadable"
    } else {
        "unavailable"
    }
}

webidl_cb!(fn cb_sr_available(scope, args, mut rv) {
    let (langs, local) = {
        v8::tc_scope!(let tc, scope);
        match parse_sr_options(tc, &args, "available") {
            Some(v) => v,
            None => {
                if let Some(e) = tc.exception() {
                    if let Some(p) = rejected_promise(tc, e) {
                        rv.set(p);
                    }
                }
                return;
            }
        }
    };
    let avail = sr_availability(&langs, local);
    let val: Local<v8::Value> = v8::String::new(scope, avail).unwrap().into();
    if let Some(p) = resolved_promise(scope, val) {
        rv.set(p);
    }
});

webidl_cb!(fn cb_sr_install(scope, args, mut rv) {
    let (langs, local) = {
        v8::tc_scope!(let tc, scope);
        match parse_sr_options(tc, &args, "install") {
            Some(v) => v,
            None => {
                if let Some(e) = tc.exception() {
                    if let Some(p) = rejected_promise(tc, e) {
                        rv.set(p);
                    }
                }
                return;
            }
        }
    };
    if sr_availability(&langs, local) == "downloadable" {
        let exc = new_dom_exception(
            scope,
            "Failed to execute 'install' on 'SpeechRecognition': Requires handling a user gesture when availability is \"downloadable\".",
            "NotAllowedError",
        );
        if let Some(p) = rejected_promise(scope, exc) {
            rv.set(p);
        }
        return;
    }
    let val: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    if let Some(p) = resolved_promise(scope, val) {
        rv.set(p);
    }
});

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

fn alias_global(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    alias: &str,
    ctor: Local<v8::Object>,
) {
    let k = v8::String::new(scope, alias).unwrap();
    let _ = global.define_own_property(scope, k.into(), ctor.into(), PropertyAttribute::DONT_ENUM);
}

pub fn install_speech_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };

    // SpeechGrammar
    if let Some((ctor, gp)) = build_iface(scope, global, "SpeechGrammar", 0, cb_sg_ctor, None) {
        let sg = make_native_fn(scope, cb_sg_src_get, "get src", 0, None);
        let ss = make_native_fn(scope, cb_sg_src_set, "set src", 1, None);
        let sk: Local<Name> = istr(scope, b"src").into();
        define_accessor(scope, &h, gp, sk, sg, ss, true, true);
        let wg = make_native_fn(scope, cb_sg_weight_get, "get weight", 0, None);
        let ws = make_native_fn(scope, cb_sg_weight_set, "set weight", 1, None);
        let wk: Local<Name> = istr(scope, b"weight").into();
        define_accessor(scope, &h, gp, wk, wg, ws, true, true);
        seal_iface(scope, ctor, gp);
        alias_global(scope, global, "webkitSpeechGrammar", ctor);
    }

    // SpeechGrammarList
    if let Some((ctor, lp)) = build_iface(scope, global, "SpeechGrammarList", 0, cb_sgl_ctor, None)
    {
        if let Some(gf) = make_native_fn(scope, cb_sgl_len_get, "get length", 0, None) {
            let lk: Local<Name> = istr(scope, b"length").into();
            define_accessor(scope, &h, lp, lk, Some(gf), None, true, true);
        }
        define_method_on(scope, lp, "addFromString", 1, cb_sgl_add_str, None);
        define_method_on(scope, lp, "addFromUri", 1, cb_sgl_add_uri, None);
        define_method_on(scope, lp, "item", 1, cb_sgl_item, None);
        seal_iface(scope, ctor, lp);
        alias_global(scope, global, "webkitSpeechGrammarList", ctor);
    }

    // SpeechRecognitionErrorEvent
    if let Some((ctor, eep)) = build_sub_iface(
        scope,
        global,
        "SpeechRecognitionErrorEvent",
        1,
        "Event",
        cb_sree_ctor,
        None,
    ) {
        for (i, m) in ["error", "message"].iter().enumerate() {
            let iv: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
            if let Some(gf) = make_native_fn(scope, cb_sree_get, &format!("get {m}"), 0, Some(iv)) {
                let fk: Local<Name> = v8::String::new(scope, m).unwrap().into();
                define_accessor(scope, &h, eep, fk, Some(gf), None, true, true);
            }
        }
        seal_iface(scope, ctor, eep);
        alias_global(scope, global, "webkitSpeechRecognitionError", ctor);
    }

    // SpeechRecognitionEvent
    if let Some((ctor, rep)) = build_sub_iface(
        scope,
        global,
        "SpeechRecognitionEvent",
        1,
        "Event",
        cb_sre_ctor,
        None,
    ) {
        for (i, m) in ["resultIndex", "results"].iter().enumerate() {
            let iv: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
            if let Some(gf) = make_native_fn(scope, cb_sre_get, &format!("get {m}"), 0, Some(iv)) {
                let fk: Local<Name> = v8::String::new(scope, m).unwrap().into();
                define_accessor(scope, &h, rep, fk, Some(gf), None, true, true);
            }
        }
        seal_iface(scope, ctor, rep);
        alias_global(scope, global, "webkitSpeechRecognitionEvent", ctor);
    }

    // SpeechRecognition
    if let Some((ctor, rp)) = build_sub_iface(
        scope,
        global,
        "SpeechRecognition",
        0,
        "EventTarget",
        cb_sr_ctor,
        None,
    ) {
        for (i, &prop) in SR_PROPS[..5].iter().enumerate() {
            let iv: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
            let g = make_native_fn(scope, cb_sr_prop_get, &format!("get {prop}"), 0, Some(iv));
            let s = make_native_fn(scope, cb_sr_prop_set, &format!("set {prop}"), 1, Some(iv));
            let fk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
            define_accessor(scope, &h, rp, fk, g, s, true, true);
        }
        super::v8_util::install_priv_event_handlers(
            scope,
            &h,
            rp,
            "diting#speech_rec",
            SR_HANDLERS,
        );
        define_method_on(scope, rp, "abort", 0, cb_sr_stop_or_abort, None);
        define_method_on(scope, rp, "start", 0, cb_sr_start, None);
        define_method_on(scope, rp, "stop", 0, cb_sr_stop_or_abort, None);
        for (offset, &prop) in SR_PROPS[5..].iter().enumerate() {
            let idx = 5 + offset;
            let iv: Local<v8::Value> = v8::Integer::new(scope, idx as i32).into();
            let g = make_native_fn(scope, cb_sr_prop_get, &format!("get {prop}"), 0, Some(iv));
            let s = make_native_fn(scope, cb_sr_prop_set, &format!("set {prop}"), 1, Some(iv));
            let fk: Local<Name> = v8::String::new(scope, prop).unwrap().into();
            define_accessor(scope, &h, rp, fk, g, s, true, true);
        }
        seal_iface(scope, ctor, rp);

        if let Some(af) = make_native_fn(scope, cb_sr_available, "available", 1, None) {
            let ak = istr(scope, b"available");
            let _ = ctor.define_own_property(scope, ak.into(), af.into(), PropertyAttribute::NONE);
        }
        if let Some(inf) = make_native_fn(scope, cb_sr_install, "install", 1, None) {
            let ik = istr(scope, b"install");
            let _ = ctor.define_own_property(scope, ik.into(), inf.into(), PropertyAttribute::NONE);
        }
        alias_global(scope, global, "webkitSpeechRecognition", ctor);
    }

    // ClipboardChangeEvent
    if let Some((ctor, cp)) = build_sub_iface(
        scope,
        global,
        "ClipboardChangeEvent",
        0,
        "Event",
        cb_cce_ctor,
        None,
    ) {
        for (i, m) in ["types", "changeId"].iter().enumerate() {
            let iv: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
            if let Some(gf) = make_native_fn(scope, cb_cce_get, &format!("get {m}"), 0, Some(iv)) {
                let fk: Local<Name> = v8::String::new(scope, m).unwrap().into();
                define_accessor(scope, &h, cp, fk, Some(gf), None, true, true);
            }
        }
        seal_iface(scope, ctor, cp);
    }
}
