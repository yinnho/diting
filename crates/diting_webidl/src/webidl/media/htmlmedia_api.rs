//! Native Rust implementation of `VideoPlaybackQuality`, `HTMLMediaElement`,
//! `HTMLVideoElement`, `HTMLImageElement`, and `new Image()` emulation state
//! (Phase C3c-4a, replaces `platform/htmlmedia.impl.js`,
//! `platform/gen/htmlmedia.gen.js`, and `platform/imagestate.impl.js`).
//!
//! All snapshot-time callbacks pass ONLY Smi indices into `.data(...)` (never
//! heap JS objects), keeping V8 152 snapshot serialization safe.

use crate::webidl::core::convert::{dom_string, fail, throw_dom_exception};
use crate::webidl::core::v8_helpers::{rv_opt, set_istr};
use crate::webidl::core::value_families::{
    build_iface, define_method_on, is_instance_of_global, require_args, seal_iface,
};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot,
};
use crate::webidl::html::htmlelement_api::{
    get_own_desc, has_own, install_on_handler, reseat_proto,
};
use crate::webidl::html::reflect::{install_elem_reflector, to_uint32};
use v8::{Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_media_const, cb_chain_get, cb_chain_set, cb_media_get, cb_media_set, cb_media_call,
    cb_tt_length, cb_img_state_get, cb_img_state_dim_set, cb_img_state_src_set,
);

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_fn, idx_i32, istr, priv_get_obj, priv_set, webidl_cb,
};

const PRIV_HTML_MEDIA: &[u8] = b"diting#html_media";

use crate::webidl::core::v8_util::get_proto;

use crate::webidl::core::v8_util::object_create;

pub(crate) fn media_muted_state(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> (bool, bool) {
    if let Some(s) = priv_get_obj(scope, el, PRIV_HTML_MEDIA) {
        let ek = istr(scope, b"mutedExplicit");
        let explicit = s
            .get(scope, ek.into())
            .is_some_and(|v| v.boolean_value(scope));
        if explicit {
            let mk = istr(scope, b"muted");
            let muted = s
                .get(scope, mk.into())
                .is_some_and(|v| v.boolean_value(scope));
            return (muted, true);
        }
    }
    let has_attr = crate::webidl::svg::svg_values::el_get_attr(scope, el, "muted").is_some();
    (has_attr, false)
}

fn media_st<'s>(scope: &mut v8::PinScope<'s, '_>, el: Local<v8::Object>) -> Local<'s, v8::Object> {
    if let Some(s) = priv_get_obj(scope, el, PRIV_HTML_MEDIA) {
        return s;
    }
    let s = v8::Object::new(scope);
    let one: Local<v8::Value> = v8::Number::new(scope, 1.0).into();
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let fls: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let tru: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let nul: Local<v8::Value> = v8::null(scope).into();
    for (k, v) in [
        ("volume", one),
        ("muted", fls),
        ("preservesPitch", tru),
        ("defaultPlaybackRate", one),
        ("mediaKeys", nul),
        ("srcObject", nul),
        ("ttList", nul),
        ("tracks", nul),
        ("remote", nul),
        ("controlsList", nul),
        ("vfc", zero),
    ] {
        let ks = v8::String::new(scope, k).unwrap();
        s.set(scope, ks.into(), v);
    }
    priv_set(scope, el, PRIV_HTML_MEDIA, s.into());
    s
}

fn fmt_num(scope: &mut v8::PinScope<'_, '_>, n: f64) -> String {
    let global = scope.get_current_context().global(scope);
    let nk = istr(scope, b"Number");
    let pk = istr(scope, b"prototype");
    let tpk = istr(scope, b"toPrecision");
    let raw = global
        .get(scope, nk.into())
        .and_then(as_obj)
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(as_obj)
        .and_then(|p| p.get(scope, tpk.into()))
        .and_then(as_fn)
        .and_then(|f| {
            let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
            let six: Local<v8::Value> = v8::Integer::new(scope, 6).into();
            f.call(scope, nv, &[six])
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| format!("{n}"));
    if let Some(ei) = raw.find('e') {
        let mant = raw[..ei].trim_end_matches('0').trim_end_matches('.');
        format!("{mant}{}", &raw[ei..])
    } else if raw.contains('.') {
        raw.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        raw
    }
}

fn to_double(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, prop: &str) -> Option<f64> {
    let pre = format!("Failed to set the '{prop}' property on 'HTMLMediaElement'");
    if v.is_symbol() {
        fail(
            scope,
            "Cannot convert a Symbol value to a number",
            Some(&pre),
        );
        return None;
    }
    let n = v.number_value(scope)?;
    if !n.is_finite() {
        fail(
            scope,
            "The provided double value is non-finite.",
            Some(&pre),
        );
        return None;
    }
    Some(n)
}

fn make_dom_exc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    msg: &str,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let dk = istr(scope, b"DOMException");
    let ctor = as_fn(global.get(scope, dk.into())?)?;
    let m = v8::String::new(scope, msg).unwrap();
    let n = v8::String::new(scope, name).unwrap();
    ctor.new_instance(scope, &[m.into(), n.into()])
        .map(Into::into)
}

fn promise_resolve_undef<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Value>> {
    let r = v8::PromiseResolver::new(scope)?;
    let u = v8::undefined(scope);
    r.resolve(scope, u.into());
    Some(r.get_promise(scope).into())
}

fn promise_reject_dom<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    msg: &str,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let err = make_dom_exc(scope, msg, name)?;
    let r = v8::PromiseResolver::new(scope)?;
    r.reject(scope, err);
    Some(r.get_promise(scope).into())
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

// 0=null, 1="", 2=0
webidl_cb!(fn cb_media_const(scope, args, mut rv) {
    let v: Local<v8::Value> = match args.data().int32_value(scope).unwrap_or(0) {
        1 => v8::String::empty(scope).into(),
        2 => v8::Integer::new(scope, 0).into(),
        _ => v8::null(scope).into(),
    };
    rv.set(v);
});

webidl_cb!(fn cb_chain_get(scope, args, mut rv) {
    if let Some(f) = read_patch_slot(scope, args.data()).and_then(as_fn) {
        rv_opt(&mut rv, f.call(scope, args.this().into(), &[]));
    }
});

webidl_cb!(fn cb_chain_set(scope, args) {
    if let Some(f) = read_patch_slot(scope, args.data()).and_then(as_fn) {
        let _ = f.call(scope, args.this().into(), &[args.get(0)]);
    }
});

webidl_cb!(fn cb_tt_length(scope, args, mut rv) {
    if let Some(s) = as_obj(args.data()) {
        let tk = istr(scope, b"tracks");
        let len = s
            .get(scope, tk.into())
            .and_then(as_arr)
            .map(|a| a.length())
            .unwrap_or(0);
        rv
            .set(v8::Integer::new_from_unsigned(scope, len).into());
    }
});

fn ensure_text_tracks<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    s: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let ttk = istr(scope, b"ttList");
    if let Some(v) = s.get(scope, ttk.into()) {
        if !v.is_null_or_undefined() {
            return Some(v);
        }
    }
    let global = scope.get_current_context().global(scope);
    let h = obj_helpers(scope, global)?;
    let proto = get_proto(scope, global, "TextTrackList")?;
    let tracks = v8::Array::new(scope, 0);
    set_istr(scope, s, b"tracks", tracks.into());
    let list = object_create(scope, proto)?;
    let g = make_native_fn(scope, cb_tt_length, "get length", 0, Some(s.into()));
    let lk: Local<Name> = istr(scope, b"length").into();
    define_accessor(scope, &h, list, lk, g, None, true, true);
    s.set(scope, ttk.into(), list.into());
    Some(list.into())
}

// getter tags:
// 0=volume, 1=muted, 2=preservesPitch, 3=defaultPlaybackRate, 4=mediaKeys,
// 5=srcObject, 6=textTracks, 7=remote, 8=controlsList, 9=complete,
// 10=HTMLImageElement.x, 11=HTMLImageElement.y
webidl_cb!(fn cb_media_get(scope, args, mut rv) {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let el = args.this();
    if tag == 10 || tag == 11 {
        let global = scope.get_current_context().global(scope);
        if !is_instance_of_global(scope, global, el.into(), "HTMLImageElement") {
            crate::webidl::core::convert::illegal_invocation(scope);
            return;
        }
        let connected = crate::webidl::fetch::blob_form::get_prop(scope, el, "isConnected")
            .is_some_and(|v| v.boolean_value(scope));
        if !connected
            || crate::webidl::cssom::font_presence::display_none_rust(scope, global, el)
        {
            rv.set_int32(0);
            return;
        }
        let Some(nid) = crate::webidl::dom::domcore_node::nid_i32(scope, el) else {
            rv.set_int32(0);
            return;
        };
        let is_y = tag == 11;
        let coord = crate::layout_host::with_layout_host(scope, |h| {
            let mut val = if let Some(g) = h.local_geom(nid, None) {
                if is_y { g[1] } else { g[0] }
            } else {
                let r = h.layout_rect(nid, None)?;
                if is_y { r[1] } else { r[0] }
            };
            if !h.is_viewport_fixed(nid) {
                let (sx, sy) = h.scroll_pos(0, true);
                let sc = if is_y { sy } else { sx };
                if sc.is_finite() {
                    val -= sc;
                }
            }
            Some(val)
        })
        .flatten()
        .unwrap_or(0.0);
        let rounded = if coord.is_finite() { coord.round() as i32 } else { 0 };
        rv.set_int32(rounded);
        return;
    }
    if tag == 9 {
        rv.set_bool(true);
        return;
    }
    let s = media_st(scope, el);
    match tag {
        0..=5 => {
            if tag == 1 {
                let (muted, _) = media_muted_state(scope, el);
                rv.set_bool(muted);
                return;
            }
            let key = match tag {
                0 => "volume",
                2 => "preservesPitch",
                3 => "defaultPlaybackRate",
                4 => "mediaKeys",
                _ => "srcObject",
            };
            let ks = v8::String::new(scope, key).unwrap();
            rv_opt(&mut rv, s.get(scope, ks.into()));
        }
        6 => {
            rv_opt(&mut rv, ensure_text_tracks(scope, s));
        }
        7 => {
            let rk = istr(scope, b"remote");
            if let Some(v) = s.get(scope, rk.into()) {
                if !v.is_null_or_undefined() {
                    rv.set(v);
                    return;
                }
            }
            let global = scope.get_current_context().global(scope);
            if let Some(rp) = get_proto(scope, global, "RemotePlayback") {
                if let Some(r) = object_create(scope, rp) {
                    s.set(scope, rk.into(), r.into());
                    rv.set(r.into());
                }
            }
        }
        8 => {
            let ck = istr(scope, b"controlsList");
            if let Some(v) = s.get(scope, ck.into()) {
                if !v.is_null_or_undefined() {
                    rv.set(v);
                    return;
                }
            }
            let global = scope.get_current_context().global(scope);
            let dk = istr(scope, b"DOMTokenList");
            if let Some(ctor) = global.get(scope, dk.into()).and_then(as_fn) {
                let ak = istr(scope, b"controlslist");
                let sup = v8::Array::new(scope, 3);
                for (i, t) in ["nodownload", "nofullscreen", "noremoteplayback"]
                    .iter()
                    .enumerate()
                {
                    let tv = v8::String::new(scope, t).unwrap();
                    sup.set_index(scope, i as u32, tv.into());
                }
                if let Some(dtl) = ctor.new_instance(scope, &[el.into(), ak.into(), sup.into()]) {
                    s.set(scope, ck.into(), dtl.into());
                    rv.set(dtl.into());
                }
            }
        }
        _ => {}
    }
});

// setter tags: 0=volume, 1=muted, 2=preservesPitch, 3=defaultPlaybackRate,
// 4=mediaKeys, 5=srcObject, 8=controlsList
webidl_cb!(fn cb_media_set(scope, args) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let el = args.this();
    let v = args.get(0);
    match tag {
        0 => {
            let n = to_double(scope, v, "volume")?;
            if !(0.0..=1.0).contains(&n) {
                let ns = fmt_num(scope, n);
                throw_dom_exception(
                    scope,
                    &format!("Failed to set the 'volume' property on 'HTMLMediaElement': The volume provided ({ns}) is outside the range [0, 1]."),
                    "IndexSizeError",
                );
                return None;
            }
            let s = media_st(scope, el);
            let k = istr(scope, b"volume");
            let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
            s.set(scope, k.into(), nv);
        }
        1 => {
            let s = media_st(scope, el);
            let k = istr(scope, b"muted");
            let ek = istr(scope, b"mutedExplicit");
            let bv: Local<v8::Value> = v8::Boolean::new(scope, v.boolean_value(scope)).into();
            let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
            s.set(scope, k.into(), bv);
            s.set(scope, ek.into(), tr);
            crate::webidl::html::htmlelem_media_img::sync_media_dom_state(scope, el);
        }
        2 => {
            let s = media_st(scope, el);
            let k = istr(scope, b"preservesPitch");
            let bv: Local<v8::Value> = v8::Boolean::new(scope, v.boolean_value(scope)).into();
            s.set(scope, k.into(), bv);
        }
        3 => {
            let n = to_double(scope, v, "defaultPlaybackRate")?;
            if (0.0..=16.0).contains(&n) {
                let s = media_st(scope, el);
                let k = istr(scope, b"defaultPlaybackRate");
                let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
                s.set(scope, k.into(), nv);
            }
        }
        4 => {
            let s = media_st(scope, el);
            let k = istr(scope, b"mediaKeys");
            let mv: Local<v8::Value> = if v.is_undefined() {
                v8::null(scope).into()
            } else {
                v
            };
            s.set(scope, k.into(), mv);
        }
        5 => {
            let s = media_st(scope, el);
            let k = istr(scope, b"srcObject");
            if v.is_null_or_undefined() {
                let nv: Local<v8::Value> = v8::null(scope).into();
                s.set(scope, k.into(), nv);
                return None;
            }
            let global = scope.get_current_context().global(scope);
            let ok = is_instance_of_global(scope, global, v, "MediaStream")
                || is_instance_of_global(scope, global, v, "MediaSourceHandle");
            if !ok {
                fail(
                    scope,
                    "The provided value is not of type '(MediaSourceHandle or MediaStream)'.",
                    Some("Failed to set the 'srcObject' property on 'HTMLMediaElement'"),
                );
                return None;
            }
            s.set(scope, k.into(), v);
        }
        8 => {
            let val = dom_string(
                scope,
                v,
                "Failed to set the 'controlsList' property on 'HTMLMediaElement'",
            )?;
            let sk = istr(scope, b"setAttribute");
            if let Some(f) = el.get(scope, sk.into()).and_then(as_fn) {
                let a0 = istr(scope, b"controlslist");
                let a1 = v8::String::new(scope, &val).unwrap();
                let _ = f.call(scope, el.into(), &[a0.into(), a1.into()]);
            }
        }
        _ => {}
    }
});

// call tags:
// 0=addTextTrack(1), 1=captureStream(0), 2=setSinkId(1), 3=setMediaKeys(1),
// 4=getVideoPlaybackQuality(0), 5=requestVideoFrameCallback(1),
// 6=cancelVideoFrameCallback(1), 7=requestPictureInPicture(0), 8=decode(0)
webidl_cb!(fn cb_media_call(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let el = args.this();
    let global = scope.get_current_context().global(scope);
    match tag {
        0 => {
            let ctx = "Failed to execute 'addTextTrack' on 'HTMLMediaElement'";
            if !require_args(scope, args.length(), 1, ctx) {
                return None;
            }
            let ks = args.get(0).to_string(scope)?;
            let kind = ks.to_rust_string_lossy(scope);
            if !matches!(
                kind.as_str(),
                "subtitles" | "captions" | "descriptions" | "chapters" | "metadata"
            ) {
                fail(
                    scope,
                    &format!("The provided value '{kind}' is not a valid enum value of type TextTrackKind."),
                    Some(ctx),
                );
                return None;
            }
            let s = media_st(scope, el);
            let _ = ensure_text_tracks(scope, s);
            let tt_proto = get_proto(scope, global, "TextTrack")?;
            let tt = object_create(scope, tt_proto)?;
            let label = if args.get(1).is_undefined() {
                String::new()
            } else {
                args.get(1)
                    .to_string(scope)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            };
            let lang = if args.get(2).is_undefined() {
                String::new()
            } else {
                args.get(2)
                    .to_string(scope)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            };
            for (k, v) in [
                ("kind", kind.as_str()),
                ("label", label.as_str()),
                ("language", lang.as_str()),
                ("mode", "hidden"),
            ] {
                let kk = v8::String::new(scope, k).unwrap();
                let vv = v8::String::new(scope, v).unwrap();
                let _ =
                    tt.define_own_property(scope, kk.into(), vv.into(), PropertyAttribute::NONE);
            }
            let tk = istr(scope, b"tracks");
            if let Some(arr) = s.get(scope, tk.into()).and_then(as_arr) {
                let idx = arr.length();
                arr.set_index(scope, idx, tt.into());
            }
            rv.set(tt.into());
        }
        1 => {
            let mk = istr(scope, b"MediaStream");
            if let Some(ctor) = global.get(scope, mk.into()).and_then(as_fn) {
                rv_opt(&mut rv, ctor.new_instance(scope, &[]));
            }
        }
        2 => {
            if !crate::webidl::finalize::finalize_ladders::check_min_args_promise(
                scope,
                &mut rv,
                args.length(),
                1,
                "HTMLMediaElement",
                "setSinkId",
            ) {
                return None;
            }
            rv_opt(&mut rv, promise_reject_dom(
                scope,
                "No permission to use requested device",
                "SecurityError",
            ));
        }
        3 => {
            if !crate::webidl::finalize::finalize_ladders::check_min_args_promise(
                scope,
                &mut rv,
                args.length(),
                1,
                "HTMLMediaElement",
                "setMediaKeys",
            ) {
                return None;
            }
            let s = media_st(scope, el);
            let k = istr(scope, b"mediaKeys");
            let mv: Local<v8::Value> = if args.get(0).is_undefined() {
                v8::null(scope).into()
            } else {
                args.get(0)
            };
            s.set(scope, k.into(), mv);
            rv_opt(&mut rv, promise_resolve_undef(scope));
        }
        4 => {
            if let Some(vp) = get_proto(scope, global, "VideoPlaybackQuality") {
                rv_opt(&mut rv, object_create(scope, vp));
            }
        }
        5 => {
            if !require_args(
                scope,
                args.length(),
                1,
                "Failed to execute 'requestVideoFrameCallback' on 'HTMLVideoElement'",
            ) {
                return None;
            }
            let s = media_st(scope, el);
            let vk = istr(scope, b"vfc");
            let next = s
                .get(scope, vk.into())
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                + 1;
            let nv: Local<v8::Value> = v8::Integer::new(scope, next).into();
            s.set(scope, vk.into(), nv);
            rv.set(nv);
        }
        6 => {
            let _ = require_args(
                scope,
                args.length(),
                1,
                "Failed to execute 'cancelVideoFrameCallback' on 'HTMLVideoElement'",
            );
        }
        7 => {
            rv_opt(&mut rv, promise_reject_dom(
                scope,
                "Metadata for the video element are not loaded yet.",
                "InvalidStateError",
            ));
        }
        8 => {
            let gk = istr(scope, b"getAttribute");
            let (mut has_src, mut has_srcset) = (false, false);
            if let Some(gf) = el.get(scope, gk.into()).and_then(as_fn) {
                let a0 = istr(scope, b"src");
                let a1 = istr(scope, b"srcset");
                has_src = gf
                    .call(scope, el.into(), &[a0.into()])
                    .map(|v| !v.is_null())
                    .unwrap_or(false);
                has_srcset = gf
                    .call(scope, el.into(), &[a1.into()])
                    .map(|v| !v.is_null())
                    .unwrap_or(false);
            }
            let p = if !has_src && !has_srcset {
                promise_reject_dom(
                    scope,
                    "The source image cannot be decoded.",
                    "EncodingError",
                )
            } else {
                let st_rec = img_state_get_rec(scope, el);
                let is_complete = st_rec
                    .and_then(|st| crate::webidl::fetch::blob_form::get_prop(scope, st, "complete"))
                    .is_none_or(|v| v.boolean_value(scope));
                if is_complete {
                    let is_broken = st_rec
                        .and_then(|st| {
                            crate::webidl::fetch::blob_form::get_prop(scope, st, "broken")
                        })
                        .is_some_and(|v| v.boolean_value(scope));
                    if is_broken {
                        promise_reject_dom(
                            scope,
                            "The source image cannot be decoded.",
                            "EncodingError",
                        )
                    } else {
                        promise_resolve_undef(scope)
                    }
                } else {
                    let global = scope.get_current_context().global(scope);
                    let wr = crate::webidl::core::v8_util::prop_obj(scope, global, "Promise")
                        .and_then(|pc| {
                            crate::webidl::fetch::blob_form::call_method(
                                scope,
                                pc,
                                "withResolvers",
                                &[],
                            )
                        })
                        .and_then(crate::webidl::core::v8_util::as_obj);
                    if let Some(wr) = wr {
                        let prom =
                            crate::webidl::fetch::blob_form::get_prop(scope, wr, "promise");
                        let res_fn =
                            crate::webidl::core::v8_util::prop_fn(scope, wr, "resolve");
                        let rej_fn =
                            crate::webidl::core::v8_util::prop_fn(scope, wr, "reject");
                        if let (Some(prom), Some(res_f), Some(rej_f)) = (prom, res_fn, rej_fn) {
                            let opts = v8::Object::new(scope);
                            let tr = v8::Boolean::new(scope, true);
                            crate::webidl::fetch::blob_form::set_prop(
                                scope,
                                opts,
                                "once",
                                tr.into(),
                            );
                            let on_ok = v8::Function::builder(
                                |s: &mut v8::PinScope<'_, '_>,
                                 a: v8::FunctionCallbackArguments<'_>,
                                 rv: v8::ReturnValue<'_>| {
                                    diting_runtime::op_reg::guard_v8_fn(s, a, rv, |s, a, _| {
                                        if let Ok(f) = Local::<v8::Function>::try_from(a.data()) {
                                            let u = v8::undefined(s);
                                            let _ = f.call(s, u.into(), &[u.into()]);
                                        }
                                    });
                                },
                            )
                            .data(res_f.into())
                            .build(scope);
                            let on_err = v8::Function::builder(
                                |s: &mut v8::PinScope<'_, '_>,
                                 a: v8::FunctionCallbackArguments<'_>,
                                 rv: v8::ReturnValue<'_>| {
                                    diting_runtime::op_reg::guard_v8_fn(s, a, rv, |s, a, _| {
                                        if let Ok(f) = Local::<v8::Function>::try_from(a.data()) {
                                            let u = v8::undefined(s);
                                            let err = crate::webidl::core::convert::new_dom_exception(
                                                s,
                                                "The source image cannot be decoded.",
                                                "EncodingError",
                                            );
                                            let _ = f.call(s, u.into(), &[err]);
                                        }
                                    });
                                },
                            )
                            .data(rej_f.into())
                            .build(scope);
                            if let (Some(ok_f), Some(er_f)) = (on_ok, on_err) {
                                let lk = istr(scope, b"load");
                                let ek = istr(scope, b"error");
                                let _ = crate::webidl::fetch::blob_form::call_method(
                                    scope,
                                    el,
                                    "addEventListener",
                                    &[lk.into(), ok_f.into(), opts.into()],
                                );
                                let _ = crate::webidl::fetch::blob_form::call_method(
                                    scope,
                                    el,
                                    "addEventListener",
                                    &[ek.into(), er_f.into(), opts.into()],
                                );
                            }
                            Some(prom)
                        } else {
                            promise_resolve_undef(scope)
                        }
                    } else {
                        promise_resolve_undef(scope)
                    }
                }
            };
            rv_opt(&mut rv, p);
        }
        _ => {}
    }
});

// ---- imagestate.impl.js wrappers
fn img_state_get_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_obj(
        scope,
        this,
        crate::webidl::html::htmlelem_img_win::PRIV_IMG_STATE,
    )
}

fn is_broken_dim(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, dim_attr: &str) -> bool {
    let hak = istr(scope, b"hasAttribute");
    let Some(ha_fn) = el.get(scope, hak.into()).and_then(as_fn) else {
        return false;
    };
    let dk = v8::String::new(scope, dim_attr).unwrap();
    let has_dim = ha_fn
        .call(scope, el.into(), &[dk.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if has_dim {
        return false;
    }
    let ic = istr(scope, b"isConnected");
    if !el
        .get(scope, ic.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return false;
    }
    let gak = istr(scope, b"getAttribute");
    let has_src = el
        .get(scope, gak.into())
        .and_then(as_fn)
        .and_then(|f| {
            let sk = istr(scope, b"src");
            f.call(scope, el.into(), &[sk.into()])
        })
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !has_src {
        return false;
    }
    let ck = istr(scope, b"complete");
    if el
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return false;
    }
    let nwk = istr(scope, b"naturalWidth");
    el.get(scope, nwk.into())
        .and_then(|v| v.number_value(scope))
        == Some(0.0)
}

// img state get tags: 0=complete, 1=naturalWidth, 2=naturalHeight, 3=width, 4=height, 5=currentSrc
webidl_cb!(fn cb_img_state_get(scope, args, mut rv) -> Option<()> {
    let pair = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let tag = idx_i32(scope, pair, 0).unwrap_or(-1);
    let orig_get = idx_fn(scope, pair, 1)?;
    let el = args.this();
    match tag {
        0..=2 | 5 => {
            if let Some(q) = img_state_get_rec(scope, el) {
                let k = match tag {
                    0 => "complete",
                    1 => "naturalWidth",
                    2 => "naturalHeight",
                    _ => "currentSrc",
                };
                let ks = v8::String::new(scope, k).unwrap();
                if let Some(v) = q.get(scope, ks.into()) {
                    if !v.is_undefined() {
                        rv.set(v);
                        return None;
                    }
                }
            } else if tag == 0 {
                let gak = istr(scope, b"getAttribute");
                if let Some(gf) = el.get(scope, gak.into()).and_then(as_fn) {
                    let lk = istr(scope, b"loading");
                    let is_lazy = gf
                        .call(scope, el.into(), &[lk.into()])
                        .filter(|v| v.is_string())
                        .is_some_and(|v| v.to_rust_string_lossy(scope).trim().eq_ignore_ascii_case("lazy"));
                    if is_lazy {
                        let sk = istr(scope, b"src");
                        let ssk = istr(scope, b"srcset");
                        let has_src = gf
                            .call(scope, el.into(), &[sk.into()])
                            .filter(|v| v.is_string())
                            .is_some_and(|v| !v.to_rust_string_lossy(scope).trim().is_empty())
                            || gf
                                .call(scope, el.into(), &[ssk.into()])
                                .filter(|v| v.is_string())
                                .is_some_and(|v| !v.to_rust_string_lossy(scope).trim().is_empty());
                        if has_src {
                            rv.set_bool(false);
                            return None;
                        }
                    }
                }
            }
            rv_opt(&mut rv, orig_get.call(scope, el.into(), &[]));
        }
        3 | 4 => {
            let (dim_k, fld_k, nat_k) = if tag == 3 {
                ("width", "w", "naturalWidth")
            } else {
                ("height", "h", "naturalHeight")
            };
            let nat_ks = v8::String::new(scope, nat_k).unwrap();
            if let Some(q) = img_state_get_rec(scope, el) {
                let fk = v8::String::new(scope, fld_k).unwrap();
                if let Some(fv) = q.get(scope, fk.into()) {
                    if !fv.is_null() {
                        rv.set(fv);
                        return None;
                    }
                }
                let nat_v = el.get(scope, nat_ks.into());
                if let Some(nv) = nat_v {
                    if nv.boolean_value(scope) {
                        rv.set(nv);
                        return None;
                    }
                }
                let fallback = if is_broken_dim(scope, el, dim_k) {
                    16
                } else {
                    0
                };
                rv.set_int32(fallback);
                return None;
            }
            let hak = istr(scope, b"hasAttribute");
            let has_attr = el
                .get(scope, hak.into())
                .and_then(as_fn)
                .and_then(|f| {
                    let dk = v8::String::new(scope, dim_k).unwrap();
                    f.call(scope, el.into(), &[dk.into()])
                })
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !has_attr {
                if let Some(nv) = el.get(scope, nat_ks.into()) {
                    if nv.number_value(scope).unwrap_or(0.0) > 0.0 {
                        rv.set(nv);
                        return None;
                    }
                }
                if is_broken_dim(scope, el, dim_k) {
                    rv.set_int32(16);
                    return None;
                }
            }
            rv_opt(&mut rv, orig_get.call(scope, el.into(), &[]));
        }
        _ => {}
    }
});

webidl_cb!(fn cb_img_state_dim_set(scope, args) -> Option<()> {
    let pair = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let is_w = idx_i32(scope, pair, 0) == Some(3);
    let orig_set = idx_fn(scope, pair, 1);
    let el = args.this();
    let v = args.get(0);
    if let Some(q) = img_state_get_rec(scope, el) {
        let n = v.number_value(scope)?;
        let u = to_uint32(n);
        let fk = v8::String::new(scope, if is_w { "w" } else { "h" }).unwrap();
        let uv: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, u).into();
        q.set(scope, fk.into(), uv);
    } else if let Some(sf) = orig_set {
        let _ = sf.call(scope, el.into(), &[v]);
    }
});

webidl_cb!(fn cb_img_state_src_set(scope, args) {
    let el = args.this();
    if let Some(orig_set) = read_patch_slot(scope, args.data()).and_then(as_fn) {
        if orig_set.call(scope, el.into(), &[args.get(0)]).is_none() {
            return;
        }
    }
    if let Some(q) = img_state_get_rec(scope, el) {
        let lk = istr(scope, b"load");
        if let Some(lf) = q.get(scope, lk.into()).and_then(as_fn) {
            let _ = lf.call(scope, q.into(), &[]);
        }
    }
});

/// Install `VideoPlaybackQuality`, `HTMLMediaElement`/`HTMLVideoElement`/
/// `HTMLImageElement` members, and `imagestate` wrappers.
pub fn install_htmlmedia_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let _cb_d_0: v8::Local<v8::Value> =
        crate::webidl::core::v8_util::istr(scope, b"VideoPlaybackQuality").into();
    if let Some((ctor, proto)) = build_iface(
        scope,
        global,
        "VideoPlaybackQuality",
        0,
        crate::webidl::core::v8_util::cb_illegal_ctor_named,
        Some(_cb_d_0),
    ) {
        seal_iface(scope, ctor, proto);
    }

    let (Some(med), Some(vid), Some(img), Some(el)) = (
        get_proto(scope, global, "HTMLMediaElement"),
        get_proto(scope, global, "HTMLVideoElement"),
        get_proto(scope, global, "HTMLImageElement"),
        get_proto(scope, global, "Element"),
    ) else {
        return;
    };

    let gk = istr(scope, b"get");
    let sk = istr(scope, b"set");

    let add_const =
        |sc: &mut v8::PinScope<'_, '_>, proto: Local<v8::Object>, name: &str, c: i32| {
            if !has_own(sc, proto, name) {
                let d: Local<v8::Value> = v8::Integer::new(sc, c).into();
                let g = make_native_fn(sc, cb_media_const, &format!("get {name}"), 0, Some(d));
                let k: Local<Name> = v8::String::new(sc, name).unwrap().into();
                define_accessor(sc, &h, proto, k, g, None, true, true);
            }
        };
    let add_chain = |sc: &mut v8::PinScope<'_, '_>, proto: Local<v8::Object>, name: &str| {
        if !has_own(sc, proto, name) {
            if let Some(d) = get_own_desc(sc, &h, el, name) {
                if let (Some(dg), Some(ds)) = (
                    d.get(sc, gk.into()).and_then(as_fn),
                    d.get(sc, sk.into()).and_then(as_fn),
                ) {
                    let gs = alloc_patch_slot(sc, global, dg.into());
                    let ss = alloc_patch_slot(sc, global, ds.into());
                    let g = make_native_fn(sc, cb_chain_get, &format!("get {name}"), 0, Some(gs));
                    let s = make_native_fn(sc, cb_chain_set, &format!("set {name}"), 1, Some(ss));
                    let k: Local<Name> = v8::String::new(sc, name).unwrap().into();
                    define_accessor(sc, &h, proto, k, g, s, true, true);
                }
            }
        }
    };
    let add_refl = |sc: &mut v8::PinScope<'_, '_>,
                    proto: Local<v8::Object>,
                    iface: &str,
                    name: &str,
                    force: bool| {
        if force {
            let k = v8::String::new(sc, name).unwrap();
            let _ = proto.delete(sc, k.into());
        }
        if !has_own(sc, proto, name) {
            install_elem_reflector(sc, &h, proto, iface, name);
        }
    };
    let add_acc =
        |sc: &mut v8::PinScope<'_, '_>, proto: Local<v8::Object>, name: &str, tag: i32| {
            if !has_own(sc, proto, name) {
                let d: Local<v8::Value> = v8::Integer::new(sc, tag).into();
                let g = make_native_fn(sc, cb_media_get, &format!("get {name}"), 0, Some(d));
                let s = make_native_fn(sc, cb_media_set, &format!("set {name}"), 1, Some(d));
                let k: Local<Name> = v8::String::new(sc, name).unwrap().into();
                define_accessor(sc, &h, proto, k, g, s, true, true);
            }
        };
    let add_get =
        |sc: &mut v8::PinScope<'_, '_>, proto: Local<v8::Object>, name: &str, tag: i32| {
            if !has_own(sc, proto, name) {
                let d: Local<v8::Value> = v8::Integer::new(sc, tag).into();
                let g = make_native_fn(sc, cb_media_get, &format!("get {name}"), 0, Some(d));
                let k: Local<Name> = v8::String::new(sc, name).unwrap().into();
                define_accessor(sc, &h, proto, k, g, None, true, true);
            }
        };
    let add_fn = |sc: &mut v8::PinScope<'_, '_>,
                  proto: Local<v8::Object>,
                  name: &str,
                  len: i32,
                  tag: i32| {
        if !has_own(sc, proto, name) {
            let d: Local<v8::Value> = v8::Integer::new(sc, tag).into();
            define_method_on(sc, proto, name, len, cb_media_call, Some(d));
        }
    };

    // ---- HTMLMediaElement.prototype
    add_const(scope, med, "error", 0);
    add_chain(scope, med, "src");
    add_const(scope, med, "currentSrc", 1);
    add_refl(scope, med, "HTMLMediaElement", "crossOrigin", false);
    add_refl(scope, med, "HTMLMediaElement", "preload", false);
    if let Some(d) = get_own_desc(scope, &h, med, "duration") {
        let gf = d.get(scope, gk.into()).and_then(as_fn);
        let has_s = d
            .get(scope, sk.into())
            .map(|v| !v.is_undefined())
            .unwrap_or(false);
        if gf.is_some() && has_s {
            let k: Local<Name> = istr(scope, b"duration").into();
            define_accessor(scope, &h, med, k, gf, None, true, true);
        }
    }
    add_acc(scope, med, "defaultPlaybackRate", 3);
    add_refl(scope, med, "HTMLMediaElement", "autoplay", false);
    add_refl(scope, med, "HTMLMediaElement", "loop", false);
    add_acc(scope, med, "preservesPitch", 2);
    add_refl(scope, med, "HTMLMediaElement", "controls", false);
    add_acc(scope, med, "controlsList", 8);
    add_acc(scope, med, "volume", 0);
    add_acc(scope, med, "muted", 1);
    add_refl(scope, med, "HTMLMediaElement", "defaultMuted", false);
    add_get(scope, med, "textTracks", 6);
    add_const(scope, med, "webkitAudioDecodedByteCount", 2);
    add_const(scope, med, "webkitVideoDecodedByteCount", 2);
    for on in ["onencrypted", "onwaitingforkey"] {
        let k = v8::String::new(scope, on).unwrap();
        let _ = med.delete(scope, k.into());
        install_on_handler(scope, global, &h, med, on, true);
    }
    add_acc(scope, med, "srcObject", 5);
    add_fn(scope, med, "addTextTrack", 1, 0);
    add_fn(scope, med, "captureStream", 0, 1);
    add_const(scope, med, "sinkId", 1);
    add_get(scope, med, "remote", 7);
    add_refl(
        scope,
        med,
        "HTMLMediaElement",
        "disableRemotePlayback",
        false,
    );
    add_fn(scope, med, "setSinkId", 1, 2);
    add_get(scope, med, "mediaKeys", 4);
    add_fn(scope, med, "setMediaKeys", 1, 3);
    reseat_proto(
        scope,
        &h,
        med,
        &[
            "error",
            "src",
            "currentSrc",
            "crossOrigin",
            "networkState",
            "preload",
            "buffered",
            "readyState",
            "seeking",
            "currentTime",
            "duration",
            "paused",
            "defaultPlaybackRate",
            "playbackRate",
            "played",
            "seekable",
            "ended",
            "autoplay",
            "loop",
            "preservesPitch",
            "controls",
            "controlsList",
            "volume",
            "muted",
            "defaultMuted",
            "textTracks",
            "webkitAudioDecodedByteCount",
            "webkitVideoDecodedByteCount",
            "onencrypted",
            "onwaitingforkey",
            "srcObject",
            "NETWORK_EMPTY",
            "NETWORK_IDLE",
            "NETWORK_LOADING",
            "NETWORK_NO_SOURCE",
            "HAVE_NOTHING",
            "HAVE_METADATA",
            "HAVE_CURRENT_DATA",
            "HAVE_FUTURE_DATA",
            "HAVE_ENOUGH_DATA",
            "addTextTrack",
            "canPlayType",
            "captureStream",
            "load",
            "pause",
            "play",
            "loading",
            "sinkId",
            "remote",
            "disableRemotePlayback",
            "setSinkId",
            "constructor",
            "mediaKeys",
            "setMediaKeys",
        ],
    );

    // ---- HTMLVideoElement.prototype
    add_refl(scope, vid, "HTMLVideoElement", "width", false);
    add_refl(scope, vid, "HTMLVideoElement", "height", false);
    add_const(scope, vid, "videoWidth", 2);
    add_const(scope, vid, "videoHeight", 2);
    add_refl(scope, vid, "HTMLVideoElement", "poster", false);
    add_const(scope, vid, "webkitDecodedFrameCount", 2);
    add_const(scope, vid, "webkitDroppedFrameCount", 2);
    add_refl(scope, vid, "HTMLVideoElement", "playsInline", false);
    for on in ["onenterpictureinpicture", "onleavepictureinpicture"] {
        let k = v8::String::new(scope, on).unwrap();
        let _ = vid.delete(scope, k.into());
        install_on_handler(scope, global, &h, vid, on, true);
    }
    add_refl(
        scope,
        vid,
        "HTMLVideoElement",
        "disablePictureInPicture",
        false,
    );
    add_fn(scope, vid, "cancelVideoFrameCallback", 1, 6);
    add_fn(scope, vid, "getVideoPlaybackQuality", 0, 4);
    add_fn(scope, vid, "requestPictureInPicture", 0, 7);
    add_fn(scope, vid, "requestVideoFrameCallback", 1, 5);
    reseat_proto(
        scope,
        &h,
        vid,
        &[
            "width",
            "height",
            "videoWidth",
            "videoHeight",
            "poster",
            "webkitDecodedFrameCount",
            "webkitDroppedFrameCount",
            "playsInline",
            "onenterpictureinpicture",
            "onleavepictureinpicture",
            "disablePictureInPicture",
            "cancelVideoFrameCallback",
            "getVideoPlaybackQuality",
            "requestPictureInPicture",
            "requestVideoFrameCallback",
            "constructor",
        ],
    );

    // ---- HTMLImageElement.prototype
    add_refl(scope, img, "HTMLImageElement", "alt", false);
    add_refl(scope, img, "HTMLImageElement", "srcset", false);
    add_refl(scope, img, "HTMLImageElement", "sizes", true);
    add_refl(scope, img, "HTMLImageElement", "crossOrigin", false);
    add_refl(scope, img, "HTMLImageElement", "useMap", false);
    add_refl(scope, img, "HTMLImageElement", "isMap", false);
    add_refl(scope, img, "HTMLImageElement", "width", false);
    add_refl(scope, img, "HTMLImageElement", "height", false);
    add_const(scope, img, "naturalWidth", 2);
    add_const(scope, img, "naturalHeight", 2);
    add_get(scope, img, "complete", 9);
    add_const(scope, img, "currentSrc", 1);
    add_refl(scope, img, "HTMLImageElement", "referrerPolicy", false);
    add_refl(scope, img, "HTMLImageElement", "decoding", false);
    add_refl(scope, img, "HTMLImageElement", "fetchPriority", false);
    add_refl(scope, img, "HTMLImageElement", "loading", false);
    add_chain(scope, img, "name");
    add_refl(scope, img, "HTMLImageElement", "lowsrc", false);
    add_refl(scope, img, "HTMLImageElement", "align", false);
    add_refl(scope, img, "HTMLImageElement", "hspace", false);
    add_refl(scope, img, "HTMLImageElement", "vspace", false);
    add_refl(scope, img, "HTMLImageElement", "longDesc", false);
    add_refl(scope, img, "HTMLImageElement", "border", false);
    add_get(scope, img, "x", 10);
    add_get(scope, img, "y", 11);
    add_fn(scope, img, "decode", 0, 8);
    add_refl(scope, img, "HTMLImageElement", "browsingTopics", false);
    add_refl(scope, img, "HTMLImageElement", "attributionSrc", false);
    reseat_proto(
        scope,
        &h,
        img,
        &[
            "alt",
            "src",
            "srcset",
            "sizes",
            "crossOrigin",
            "useMap",
            "isMap",
            "width",
            "height",
            "naturalWidth",
            "naturalHeight",
            "complete",
            "currentSrc",
            "referrerPolicy",
            "decoding",
            "fetchPriority",
            "loading",
            "name",
            "lowsrc",
            "align",
            "hspace",
            "vspace",
            "longDesc",
            "border",
            "x",
            "y",
            "decode",
            "constructor",
            "browsingTopics",
            "attributionSrc",
        ],
    );

    // ---- imagestate.impl.js: wrap HTMLImageElement.prototype.{complete,
    // naturalWidth, naturalHeight, width, height, src} around __diting_imgState
    let ek = istr(scope, b"enumerable");
    let ck = istr(scope, b"configurable");
    for (name, tag) in [
        ("complete", 0),
        ("naturalWidth", 1),
        ("naturalHeight", 2),
        ("width", 3),
        ("height", 4),
        ("currentSrc", 5),
    ] {
        if let Some(d) = get_own_desc(scope, &h, img, name) {
            if let Some(orig_g) = d.get(scope, gk.into()).and_then(as_fn) {
                let enum_b = d
                    .get(scope, ek.into())
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(true);
                let cfg_b = d
                    .get(scope, ck.into())
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(true);
                let gp = v8::Array::new(scope, 2);
                let tv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
                gp.set_index(scope, 0, tv);
                gp.set_index(scope, 1, orig_g.into());
                let gslot = alloc_patch_slot(scope, global, gp.into());
                let new_g = make_native_fn(
                    scope,
                    cb_img_state_get,
                    &format!("get {name}"),
                    0,
                    Some(gslot),
                );
                let orig_s = d.get(scope, sk.into()).and_then(as_fn);
                let new_s = if tag == 3 || tag == 4 {
                    let sp = v8::Array::new(scope, 2);
                    sp.set_index(scope, 0, tv);
                    let sv: Local<v8::Value> = orig_s
                        .map(Into::into)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    sp.set_index(scope, 1, sv);
                    let sslot = alloc_patch_slot(scope, global, sp.into());
                    make_native_fn(
                        scope,
                        cb_img_state_dim_set,
                        &format!("set {name}"),
                        1,
                        Some(sslot),
                    )
                } else {
                    orig_s
                };
                let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
                define_accessor(scope, &h, img, k, new_g, new_s, enum_b, cfg_b);
            }
        }
    }
    if let Some(d) = get_own_desc(scope, &h, img, "src") {
        if let Some(orig_g) = d.get(scope, gk.into()).and_then(as_fn) {
            let enum_b = d
                .get(scope, ek.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(true);
            let cfg_b = d
                .get(scope, ck.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(true);
            let new_s = d.get(scope, sk.into()).and_then(as_fn).and_then(|os| {
                let sslot = alloc_patch_slot(scope, global, os.into());
                make_native_fn(scope, cb_img_state_src_set, "set src", 1, Some(sslot))
            });
            let k: Local<Name> = istr(scope, b"src").into();
            define_accessor(scope, &h, img, k, Some(orig_g), new_s, enum_b, cfg_b);
        }
    }
}
