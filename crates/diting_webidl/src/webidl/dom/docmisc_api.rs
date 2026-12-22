//! Native WebIDL `Document` legacy/misc members, `CaretPosition`, & `FragmentDirective` (Phase C3c-1).
//! Replaces `platform/docmisc.impl.js`.

use crate::webidl::core::convert::{dom_string, fail, illegal_invocation};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::priv_call;
use crate::webidl::core::value_families::{
    build_iface, call_method, define_method_on, is_instance_of_global, object_create, require_args,
    seal_iface,
};
use crate::webidl::finalize::finalize_core::{get_proto, obj_helpers};
use crate::webidl::finalize::finalize_window::{define_accessor, make_native_fn, RawCb};
use v8::{Local, Name};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_dm_illegal_ctor, cb_dm_last_modified, cb_dm_live_coll_get, cb_dm_live_get,
    cb_dm_live_has, cb_dm_live_ownkeys, cb_dm_live_gopd, cb_dm_applets_get,
    cb_dm_design_mode_get, cb_dm_design_mode_set, cb_dm_color_get, cb_dm_color_set,
    cb_dm_const_get, cb_dm_noop_set, cb_dm_noop_method, cb_dm_caret_slot_get, cb_dm_caret_rect,
    cb_dm_caret_from_point, cb_dm_exit_fullscreen, cb_dm_unpart_cookie,
    cb_dm_frag_directive_get, cb_dm_privacy_method,
);

fn check_doc(scope: &mut v8::PinScope<'_, '_>, this: Local<v8::Object>) -> bool {
    let global = scope.get_current_context().global(scope);
    if is_instance_of_global(scope, global, this.into(), "Document") {
        return true;
    }
    illegal_invocation(scope);
    false
}

fn doc_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let dk = istr(scope, b"document");
    let bk = istr(scope, b"body");
    global
        .get(scope, dk.into())
        .and_then(as_obj)
        .and_then(|d| d.get(scope, bk.into()))
        .and_then(as_obj)
}

use crate::webidl::core::v8_util::{
    as_fn, as_obj, idx_arr, idx_obj, istr, priv_get, priv_get_arr, priv_set, reflect_call,
    webidl_cb,
};

const PRIV_DOCMISC_STATE: &[u8] = b"diting#s:docmisc";

fn dm_state<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Array>> {
    let global = scope.get_current_context().global(scope);
    priv_get_arr(scope, global, PRIV_DOCMISC_STATE)
}

fn live_sel_val<'s>(scope: &mut v8::PinScope<'s, '_>, tag: i32) -> Local<'s, v8::Value> {
    match tag {
        0 => istr(scope, b"embed").into(),
        _ => istr(scope, b"a[name]").into(),
    }
}

const PRIV_CARET_POS: &[u8] = b"diting#caret_pos";

fn fresh_live_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sel_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let dk = istr(scope, b"document");
    let doc = as_obj(global.get(scope, dk.into())?)?;
    let nodes = call_method(scope, doc, "querySelectorAll", &[sel_val])?;
    let coll = priv_call(scope, global, b"diting#g:mkCollection", &[nodes])?;
    as_obj(coll)
}

webidl_cb!(fn cb_dm_illegal_ctor(scope, args) {
    let name = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "CaretPosition"
    } else {
        "FragmentDirective"
    };
    fail(
        scope,
        "Illegal constructor",
        Some(&format!("Failed to construct '{name}'")),
    );
});

webidl_cb!(fn cb_dm_last_modified(scope, args, mut rv) -> Option<()> {
    if !check_doc(scope, args.this()) {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let dk = istr(scope, b"Date");
    let date_ctor = global.get(scope, dk.into()).and_then(as_fn)?;
    let d = {
        let lm_k = istr(scope, b"_lastModified");
        let parsed = args
            .this()
            .get(scope, lm_k.into())
            .filter(|v| v.is_string())
            .and_then(|lm_v| {
                let cand = date_ctor.new_instance(scope, &[lm_v])?;
                let ok = call_method(scope, cand, "getTime", &[])
                    .and_then(|t| t.number_value(scope))
                    .is_some_and(|t| t.is_finite());
                ok.then_some(cand)
            });
        match parsed {
            Some(p) => p,
            None => date_ctor.new_instance(scope, &[])?,
        }
    };
    let get_u = |sc: &mut v8::PinScope<'_, '_>, m: &str| -> i32 {
        call_method(sc, d, m, &[])
            .and_then(|v| v.int32_value(sc))
            .unwrap_or(0)
    };
    let mon = get_u(scope, "getMonth") + 1;
    let day = get_u(scope, "getDate");
    let year = get_u(scope, "getFullYear");
    let hrs = get_u(scope, "getHours");
    let min = get_u(scope, "getMinutes");
    let sec = get_u(scope, "getSeconds");
    let s = format!("{mon:02}/{day:02}/{year} {hrs:02}:{min:02}:{sec:02}");
    rv.set(v8::String::new(scope, &s).unwrap().into());
});

webidl_cb!(fn cb_dm_live_get(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(0);
    let sel = live_sel_val(scope, tag);
    let c = fresh_live_collection(scope, sel)?;
    let k = args.get(1);
    let v = reflect_call(scope, "get", &[c.into(), k])?;
    if let Some(f) = as_obj(v) {
        if v.is_function() {
            if let Some(bound) = call_method(scope, f, "bind", &[c.into()]) {
                rv.set(bound);
                return None;
            }
        }
    }
    rv.set(v);
});

webidl_cb!(fn cb_dm_live_has(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(0);
    let sel = live_sel_val(scope, tag);
    let c = fresh_live_collection(scope, sel)?;
    rv_opt(&mut rv, reflect_call(scope, "has", &[c.into(), args.get(1)]));
});

webidl_cb!(fn cb_dm_live_ownkeys(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(0);
    let sel = live_sel_val(scope, tag);
    let c = fresh_live_collection(scope, sel)?;
    rv_opt(&mut rv, reflect_call(scope, "ownKeys", &[c.into()]));
});

webidl_cb!(fn cb_dm_live_gopd(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(0);
    let sel = live_sel_val(scope, tag);
    let c = fresh_live_collection(scope, sel)?;
    if let Some(v) = reflect_call(scope, "getOwnPropertyDescriptor", &[c.into(), args.get(1)]) {
        if let Some(d) = as_obj(v) {
            let ck = istr(scope, b"configurable");
            let _ = d.set(scope, ck.into(), v8::Boolean::new(scope, true).into());
        }
        rv.set(v);
    }
});

webidl_cb!(fn cb_dm_live_coll_get(scope, args, mut rv) -> Option<()> {
    if !check_doc(scope, args.this()) {
        return None;
    }
    let tag = args.data().int32_value(scope).unwrap_or(0);
    let slot_idx = tag as u32;
    let cache = dm_state(scope).and_then(|st| idx_arr(scope, st, 0))?;
    if let Some(existing) = cache.get_index(scope, slot_idx) {
        if !existing.is_undefined() {
            rv.set(existing);
            return None;
        }
    }
    let global = scope.get_current_context().global(scope);
    let empty: Local<v8::Value> = v8::Array::new(scope, 0).into();
    let target_v = priv_call(scope, global, b"diting#g:mkCollection", &[empty])?;
    let target = as_obj(target_v)?;
    let tag_v: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    let handler = v8::Object::new(scope);
    for (tname, cb, len) in [
        ("get", cb_dm_live_get as RawCb, 2),
        ("has", cb_dm_live_has as RawCb, 2),
        ("ownKeys", cb_dm_live_ownkeys as RawCb, 0),
        ("getOwnPropertyDescriptor", cb_dm_live_gopd as RawCb, 2),
    ] {
        if let Some(f) = make_native_fn(scope, cb, tname, len, Some(tag_v)) {
            let k = v8::String::new(scope, tname).unwrap();
            let _ = handler.set(scope, k.into(), f.into());
        }
    }
    if let Some(proxy) = crate::webidl::core::dispatch::new_platform_proxy(scope, target, handler) {
        let pv: Local<v8::Value> = proxy.into();
        cache.set_index(scope, slot_idx, pv);
        rv.set(pv);
    }
});

webidl_cb!(fn cb_dm_applets_get(scope, args, mut rv) -> Option<()> {
    if !check_doc(scope, args.this()) {
        return None;
    }
    let cache = dm_state(scope).and_then(|st| idx_arr(scope, st, 0))?;
    if let Some(existing) = cache.get_index(scope, 2) {
        if !existing.is_undefined() {
            rv.set(existing);
            return None;
        }
    }
    let global = scope.get_current_context().global(scope);
    let empty: Local<v8::Value> = v8::Array::new(scope, 0).into();
    if let Some(c) = priv_call(scope, global, b"diting#g:mkCollection", &[empty]) {
        cache.set_index(scope, 2, c);
        rv.set(c);
    }
});

webidl_cb!(fn cb_dm_design_mode_get(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    if let Some(v) = dm_state(scope).and_then(|st| st.get_index(scope, 1)) {
        if !v.is_undefined() {
            rv.set(v);
            return;
        }
    }
    rv.set(istr(scope, b"off").into());
});

webidl_cb!(fn cb_dm_design_mode_set(scope, args) -> Option<()> {
    if !check_doc(scope, args.this()) {
        return None;
    }
    let s = dom_string(
        scope,
        args.get(0),
        "Failed to set the 'designMode' property on 'Document'",
    )?;
    let low = s.to_ascii_lowercase();
    if low == "on" || low == "off" {
        if let Some(st) = dm_state(scope) {
            st.set_index(scope, 1, v8::String::new(scope, &low).unwrap().into());
        }
    }
});

const COLOR_ATTRS: &[(&str, &str)] = &[
    ("fgColor", "text"),
    ("linkColor", "link"),
    ("vlinkColor", "vlink"),
    ("alinkColor", "alink"),
    ("bgColor", "bgcolor"),
];

webidl_cb!(fn cb_dm_color_get(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let Some(&(_, attr)) = COLOR_ATTRS.get(idx) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(b) = doc_body(scope, global) {
        let av: Local<v8::Value> = v8::String::new(scope, attr).unwrap().into();
        if let Some(v) = call_method(scope, b, "getAttribute", &[av]) {
            if !v.is_null() {
                rv.set(v);
                return;
            }
        }
    }
    rv.set(v8::String::empty(scope).into());
});

webidl_cb!(fn cb_dm_color_set(scope, args) -> Option<()> {
    if !check_doc(scope, args.this()) {
        return None;
    }
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let &(prop, attr) = COLOR_ATTRS.get(idx)?;
    let v = args.get(0);
    let s = if v.is_null() {
        String::new()
    } else {
        let pre = format!("Failed to set the '{prop}' property on 'Document'");

        dom_string(scope, v, &pre)?
    };
    let global = scope.get_current_context().global(scope);
    if let Some(b) = doc_body(scope, global) {
        let ak: Local<v8::Value> = v8::String::new(scope, attr).unwrap().into();
        let av: Local<v8::Value> = v8::String::new(scope, &s).unwrap().into();
        let _ = call_method(scope, b, "setAttribute", &[ak, av]);
    }
});

webidl_cb!(fn cb_dm_const_get(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    match args.data().int32_value(scope).unwrap_or(0) {
        0 => rv.set_bool(false),
        1 => rv.set_bool(true),
        3 => {
            let dk = istr(scope, b"documentElement");
            let de = args.this().get(scope, dk.into()).and_then(as_obj);
            if let Some(el) = de {
                let lnk = istr(scope, b"localName");
                let nsk = istr(scope, b"namespaceURI");
                let is_svg = el
                    .get(scope, lnk.into())
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == "svg")
                    && el.get(scope, nsk.into()).is_some_and(|v| {
                        v.to_rust_string_lossy(scope) == "http://www.w3.org/2000/svg"
                    });
                if is_svg {
                    rv.set(el.into());
                    return;
                }
            }
            rv.set_null();
        }
        _ => rv.set_null(),
    }
});

webidl_cb!(fn cb_dm_noop_set(scope, args) {
    let _ = check_doc(scope, args.this());
});

webidl_cb!(fn cb_dm_noop_method(scope, args) {
    let _ = check_doc(scope, args.this());
});

webidl_cb!(fn cb_dm_caret_slot_get(scope, args, mut rv) {
    let idx = args.data().uint32_value(scope).unwrap_or(0);
    let Some(pair) = priv_get(scope, args.this(), PRIV_CARET_POS).and_then(crate::webidl::core::v8_util::as_arr) else {
        illegal_invocation(scope);
        return;
    };
    rv_opt(&mut rv, pair.get_index(scope, idx));
});

webidl_cb!(fn cb_dm_caret_rect(scope, args, mut rv) {
    let Some(pair) = priv_get(scope, args.this(), PRIV_CARET_POS).and_then(crate::webidl::core::v8_util::as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let node = idx_obj(scope, pair, 0);
    let el = node.and_then(|n| {
        let ntk = istr(scope, b"nodeType");
        if n.get(scope, ntk.into()).and_then(|v| v.int32_value(scope)) == Some(1) {
            Some(n)
        } else {
            let pek = istr(scope, b"parentElement");
            n.get(scope, pek.into()).and_then(as_obj)
        }
    });
    if let Some(e) = el {
        if let Some(rect) = call_method(scope, e, "getBoundingClientRect", &[]) {
            let global = scope.get_current_context().global(scope);
            let dk = istr(scope, b"DOMRect");
            if let Some(dr) = global.get(scope, dk.into()).and_then(as_obj) {
                if let Some(out) = call_method(scope, dr, "fromRect", &[rect]) {
                    rv.set(out);
                    return;
                }
            }
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_dm_caret_from_point(scope, args, mut rv) -> Option<()> {
    if !check_doc(scope, args.this()) {
        return None;
    }
    const PRE: &str = "Failed to execute 'caretPositionFromPoint' on 'Document'";
    if !require_args(scope, args.length(), 2, PRE) {
        return None;
    }
    let x = args.get(0).number_value(scope)?;
    let y = args.get(1).number_value(scope)?;
    let global = scope.get_current_context().global(scope);
    let dk = istr(scope, b"document");
    let Some(doc) = global.get(scope, dk.into()).and_then(as_obj) else {
        rv.set_null();
        return None;
    };
    let xv: Local<v8::Value> = v8::Number::new(scope, x).into();
    let yv: Local<v8::Value> = v8::Number::new(scope, y).into();
    let el = call_method(scope, doc, "elementFromPoint", &[xv, yv])?;
    if el.is_null_or_undefined() {
        rv.set_null();
        return None;
    }
    let cp = dm_state(scope).and_then(|st| idx_obj(scope, st, 2))?;
    if let Some(c) = object_create(scope, cp) {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, el);
        pair.set_index(scope, 1, v8::Integer::new(scope, 0).into());
        priv_set(scope, c, PRIV_CARET_POS, pair.into());
        rv.set(c.into());
    }
});

webidl_cb!(fn cb_dm_exit_fullscreen(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    let msg = v8::String::new(
        scope,
        "Failed to execute 'exitFullscreen' on 'Document': Document not active",
    )
    .unwrap();
    let err = v8::Exception::type_error(scope, msg);
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let _ = res.reject(scope, err);
        rv.set(res.get_promise(scope).into());
    }
});

webidl_cb!(fn cb_dm_unpart_cookie(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let _ = res.resolve(scope, v8::Boolean::new(scope, true).into());
        rv.set(res.get_promise(scope).into());
    }
});

webidl_cb!(fn cb_dm_frag_directive_get(scope, args, mut rv) -> Option<()> {
    if !check_doc(scope, args.this()) {
        return None;
    }
    let st = dm_state(scope)?;
    if let Some(existing) = st.get_index(scope, 4) {
        if !existing.is_undefined() {
            rv.set(existing);
            return None;
        }
    }
    if let Some(fp) = idx_obj(scope, st, 3) {
        if let Some(fd) = object_create(scope, fp) {
            st.set_index(scope, 4, fd.into());
            rv.set(fd.into());
        }
    }
});

webidl_cb!(fn cb_dm_privacy_method(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    let name = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "hasPrivateToken"
    } else {
        "hasRedemptionRecord"
    };
    if args.length() < 1 {
        let pre = format!("Failed to execute '{name}' on 'Document'");
        let exc = {
            v8::tc_scope!(let tc, scope);
            fail(tc, "1 argument required, but only 0 present.", Some(&pre));
            tc.exception()
        };
        if let (Some(e), Some(res)) = (exc, v8::PromiseResolver::new(scope)) {
            let _ = res.reject(scope, e);
            rv.set(res.get_promise(scope).into());
        }
        return;
    }
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let _ = res.resolve(scope, v8::Boolean::new(scope, false).into());
        rv.set(res.get_promise(scope).into());
    }
});

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub fn install_docmisc_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some((_, doc_proto)) = get_proto(scope, global, "Document") else {
        return;
    };

    // [0: cache_arr(3), 1: designMode_str, 2: CaretPosition.prototype, 3: FragmentDirective.prototype, 4: cached_fd]
    let dm_st = v8::Array::new(scope, 5);
    let cache = v8::Array::new(scope, 3);
    dm_st.set_index(scope, 0, cache.into());
    dm_st.set_index(scope, 1, istr(scope, b"off").into());
    priv_set(scope, global, PRIV_DOCMISC_STATE, dm_st.into());

    // lastModified
    if let Some(gf) = make_native_fn(scope, cb_dm_last_modified, "get lastModified", 0, None) {
        let k: Local<Name> = istr(scope, b"lastModified").into();
        define_accessor(scope, &h, doc_proto, k, Some(gf), None, true, true);
    }

    // embeds & plugins (share cache slot 0)
    let emb_tag: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    for prop in ["embeds", "plugins"] {
        if let Some(gf) = make_native_fn(
            scope,
            cb_dm_live_coll_get,
            &format!("get {prop}"),
            0,
            Some(emb_tag),
        ) {
            let k: Local<Name> = v8::String::new(scope, prop).unwrap().into();
            define_accessor(scope, &h, doc_proto, k, Some(gf), None, true, true);
        }
    }

    // designMode
    let dmg = make_native_fn(scope, cb_dm_design_mode_get, "get designMode", 0, None);
    let dms = make_native_fn(scope, cb_dm_design_mode_set, "set designMode", 1, None);
    let dmk: Local<Name> = istr(scope, b"designMode").into();
    define_accessor(scope, &h, doc_proto, dmk, dmg, dms, true, true);

    // anchors (cache slot 1) & applets (cache slot 2)
    let anc_tag: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    if let Some(gf) = make_native_fn(scope, cb_dm_live_coll_get, "get anchors", 0, Some(anc_tag)) {
        let k: Local<Name> = istr(scope, b"anchors").into();
        define_accessor(scope, &h, doc_proto, k, Some(gf), None, true, true);
    }
    if let Some(gf) = make_native_fn(scope, cb_dm_applets_get, "get applets", 0, None) {
        let k: Local<Name> = istr(scope, b"applets").into();
        define_accessor(scope, &h, doc_proto, k, Some(gf), None, true, true);
    }

    // 5 legacy color attributes
    for (i, &(prop, _)) in COLOR_ATTRS.iter().enumerate() {
        let idx_v: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
        let gf = make_native_fn(
            scope,
            cb_dm_color_get,
            &format!("get {prop}"),
            0,
            Some(idx_v),
        );
        let sf = make_native_fn(
            scope,
            cb_dm_color_set,
            &format!("set {prop}"),
            1,
            Some(idx_v),
        );
        let k: Local<Name> = v8::String::new(scope, prop).unwrap().into();
        define_accessor(scope, &h, doc_proto, k, gf, sf, true, true);
    }

    // Idle state flags/accessors
    let v_false: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let v_true: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    let v_null: Local<v8::Value> = v8::Integer::new(scope, 2).into();
    let v_root_svg: Local<v8::Value> = v8::Integer::new(scope, 3).into();
    for (name, val, has_set) in [
        ("wasDiscarded", v_false, false),
        ("prerendering", v_false, false),
        ("fullscreenEnabled", v_true, true),
        ("fullscreen", v_false, true),
        ("rootElement", v_root_svg, false),
        ("pointerLockElement", v_null, false),
        ("fullscreenElement", v_null, true),
    ] {
        let gf = make_native_fn(scope, cb_dm_const_get, &format!("get {name}"), 0, Some(val));
        let sf = if has_set {
            make_native_fn(scope, cb_dm_noop_set, &format!("set {name}"), 1, None)
        } else {
            None
        };
        let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
        define_accessor(scope, &h, doc_proto, k, gf, sf, true, true);
    }
    define_method_on(
        scope,
        doc_proto,
        "captureEvents",
        0,
        cb_dm_noop_method,
        None,
    );

    // CaretPosition + caretPositionFromPoint
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    if let Some((ctor, cp)) = build_iface(
        scope,
        global,
        "CaretPosition",
        0,
        cb_dm_illegal_ctor,
        Some(zero),
    ) {
        for (i, m) in ["offsetNode", "offset"].iter().enumerate() {
            let iv: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
            if let Some(gf) = make_native_fn(
                scope,
                cb_dm_caret_slot_get,
                &format!("get {m}"),
                0,
                Some(iv),
            ) {
                let fk: Local<Name> = v8::String::new(scope, m).unwrap().into();
                define_accessor(scope, &h, cp, fk, Some(gf), None, true, true);
            }
        }
        define_method_on(scope, cp, "getClientRect", 0, cb_dm_caret_rect, None);
        seal_iface(scope, ctor, cp);

        dm_st.set_index(scope, 2, cp.into());
        define_method_on(
            scope,
            doc_proto,
            "caretPositionFromPoint",
            2,
            cb_dm_caret_from_point,
            None,
        );
    }

    define_method_on(scope, doc_proto, "clear", 0, cb_dm_noop_method, None);
    define_method_on(
        scope,
        doc_proto,
        "exitFullscreen",
        0,
        cb_dm_exit_fullscreen,
        None,
    );
    define_method_on(
        scope,
        doc_proto,
        "exitPointerLock",
        0,
        cb_dm_noop_method,
        None,
    );
    define_method_on(
        scope,
        doc_proto,
        "hasUnpartitionedCookieAccess",
        0,
        cb_dm_unpart_cookie,
        None,
    );
    define_method_on(
        scope,
        doc_proto,
        "releaseEvents",
        0,
        cb_dm_noop_method,
        None,
    );

    // FragmentDirective + fragmentDirective
    let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    if let Some((ctor, fp)) = build_iface(
        scope,
        global,
        "FragmentDirective",
        0,
        cb_dm_illegal_ctor,
        Some(one),
    ) {
        seal_iface(scope, ctor, fp);
        dm_st.set_index(scope, 3, fp.into());
        if let Some(gf) = make_native_fn(
            scope,
            cb_dm_frag_directive_get,
            "get fragmentDirective",
            0,
            None,
        ) {
            let k: Local<Name> = istr(scope, b"fragmentDirective").into();
            define_accessor(scope, &h, doc_proto, k, Some(gf), None, true, true);
        }
    }

    let z: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let o: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    define_method_on(
        scope,
        doc_proto,
        "hasPrivateToken",
        1,
        cb_dm_privacy_method,
        Some(z),
    );
    define_method_on(
        scope,
        doc_proto,
        "hasRedemptionRecord",
        1,
        cb_dm_privacy_method,
        Some(o),
    );
}
