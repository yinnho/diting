//! Native WebIDL `Document` legacy/misc members, `CaretPosition`, & `FragmentDirective` (Phase C3c-1).
//! Replaces `platform/docmisc.impl.js`.

use super::convert::{dom_string, fail, illegal_invocation};
use super::finalize::{get_proto, obj_helpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::value_families::{
    build_iface, call_method, define_method_on, is_instance_of_global, object_create, require_args,
    seal_iface,
};
use v8::{Local, Name};

pub(crate) fn docmisc_external_refs() -> [RawCb; 22] {
    [
        cb_dm_illegal_ctor,
        cb_dm_last_modified,
        cb_dm_live_coll_get,
        cb_dm_live_get,
        cb_dm_live_has,
        cb_dm_live_ownkeys,
        cb_dm_live_gopd,
        cb_dm_applets_get,
        cb_dm_design_mode_get,
        cb_dm_design_mode_set,
        cb_dm_color_get,
        cb_dm_color_set,
        cb_dm_const_get,
        cb_dm_noop_set,
        cb_dm_noop_method,
        cb_dm_caret_slot_get,
        cb_dm_caret_rect,
        cb_dm_caret_from_point,
        cb_dm_exit_fullscreen,
        cb_dm_unpart_cookie,
        cb_dm_frag_directive_get,
        cb_dm_privacy_method,
    ]
}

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

use super::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_obj, idx_u32, istr, reflect_call, webidl_cb,
};

fn fresh_live_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sel_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let dk = istr(scope, b"document");
    let doc = as_obj(global.get(scope, dk.into())?)?;
    let nodes = call_method(scope, doc, "querySelectorAll", &[sel_val])?;
    let mk = istr(scope, b"__diting_mkCollection");
    let mk_fn = as_fn(global.get(scope, mk.into())?)?;
    let coll = mk_fn.call(scope, global.into(), &[nodes])?;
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

webidl_cb!(fn cb_dm_last_modified(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let dk = istr(scope, b"Date");
    let Some(date_ctor) = global.get(scope, dk.into()).and_then(as_fn) else {
        return;
    };
    let Some(d) = date_ctor.new_instance(scope, &[]) else {
        return;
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

webidl_cb!(fn cb_dm_live_get(scope, args, mut rv) {
    let Some(sel) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let Some(c) = fresh_live_collection(scope, sel) else {
        return;
    };
    let k = args.get(1);
    let Some(v) = reflect_call(scope, "get", &[c.into(), k]) else {
        return;
    };
    if let Some(f) = as_obj(v) {
        if v.is_function() {
            if let Some(bound) = call_method(scope, f, "bind", &[c.into()]) {
                rv.set(bound);
                return;
            }
        }
    }
    rv.set(v);
});

webidl_cb!(fn cb_dm_live_has(scope, args, mut rv) {
    let Some(sel) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let Some(c) = fresh_live_collection(scope, sel) else {
        return;
    };
    if let Some(v) = reflect_call(scope, "has", &[c.into(), args.get(1)]) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_dm_live_ownkeys(scope, args, mut rv) {
    let Some(sel) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let Some(c) = fresh_live_collection(scope, sel) else {
        return;
    };
    if let Some(v) = reflect_call(scope, "ownKeys", &[c.into()]) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_dm_live_gopd(scope, args, mut rv) {
    let Some(sel) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let Some(c) = fresh_live_collection(scope, sel) else {
        return;
    };
    if let Some(v) = reflect_call(scope, "getOwnPropertyDescriptor", &[c.into(), args.get(1)]) {
        if let Some(d) = as_obj(v) {
            let ck = istr(scope, b"configurable");
            let _ = d.set(scope, ck.into(), v8::Boolean::new(scope, true).into());
        }
        rv.set(v);
    }
});

webidl_cb!(fn cb_dm_live_coll_get(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let (Some(cache), Some(slot_idx), Some(sel_v)) = (
        idx_arr(scope, data, 0),
        idx_u32(scope, data, 1),
        data.get_index(scope, 2),
    ) else {
        return;
    };
    if let Some(existing) = cache.get_index(scope, slot_idx) {
        if !existing.is_undefined() {
            rv.set(existing);
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let mk = istr(scope, b"__diting_mkCollection");
    let Some(mk_fn) = global.get(scope, mk.into()).and_then(as_fn) else {
        return;
    };
    let empty: Local<v8::Value> = v8::Array::new(scope, 0).into();
    let Some(target_v) = mk_fn.call(scope, global.into(), &[empty]) else {
        return;
    };
    let Some(target) = as_obj(target_v) else {
        return;
    };
    let handler = v8::Object::new(scope);
    for (tname, cb, len) in [
        ("get", cb_dm_live_get as RawCb, 2),
        ("has", cb_dm_live_has as RawCb, 2),
        ("ownKeys", cb_dm_live_ownkeys as RawCb, 0),
        ("getOwnPropertyDescriptor", cb_dm_live_gopd as RawCb, 2),
    ] {
        if let Some(f) = make_native_fn(scope, cb, tname, len, Some(sel_v)) {
            let k = v8::String::new(scope, tname).unwrap();
            let _ = handler.set(scope, k.into(), f.into());
        }
    }
    if let Some(proxy) = super::dispatch::new_platform_proxy(scope, target, handler) {
        let pv: Local<v8::Value> = proxy.into();
        cache.set_index(scope, slot_idx, pv);
        rv.set(pv);
    }
});

webidl_cb!(fn cb_dm_applets_get(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    let Some(cache) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    if let Some(existing) = cache.get_index(scope, 2) {
        if !existing.is_undefined() {
            rv.set(existing);
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    let mk = istr(scope, b"__diting_mkCollection");
    if let Some(mk_fn) = global.get(scope, mk.into()).and_then(as_fn) {
        let empty: Local<v8::Value> = v8::Array::new(scope, 0).into();
        if let Some(c) = mk_fn.call(scope, global.into(), &[empty]) {
            cache.set_index(scope, 2, c);
            rv.set(c);
        }
    }
});

webidl_cb!(fn cb_dm_design_mode_get(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    if let Some(box_arr) = read_patch_slot(scope, args.data()).and_then(as_arr) {
        if let Some(v) = box_arr.get_index(scope, 0) {
            rv.set(v);
            return;
        }
    }
    rv.set(istr(scope, b"off").into());
});

webidl_cb!(fn cb_dm_design_mode_set(scope, args) {
    if !check_doc(scope, args.this()) {
        return;
    }
    let Some(s) = dom_string(
        scope,
        args.get(0),
        "Failed to set the 'designMode' property on 'Document'",
    ) else {
        return;
    };
    let low = s.to_ascii_lowercase();
    if low == "on" || low == "off" {
        if let Some(box_arr) = read_patch_slot(scope, args.data()).and_then(as_arr) {
            box_arr.set_index(scope, 0, v8::String::new(scope, &low).unwrap().into());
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

webidl_cb!(fn cb_dm_color_set(scope, args) {
    if !check_doc(scope, args.this()) {
        return;
    }
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let Some(&(prop, attr)) = COLOR_ATTRS.get(idx) else {
        return;
    };
    let v = args.get(0);
    let s = if v.is_null() {
        String::new()
    } else {
        let pre = format!("Failed to set the '{prop}' property on 'Document'");
        let Some(r) = dom_string(scope, v, &pre) else {
            return;
        };
        r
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
        0 => rv.set(v8::Boolean::new(scope, false).into()),
        1 => rv.set(v8::Boolean::new(scope, true).into()),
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
            rv.set(v8::null(scope).into());
        }
        _ => rv.set(v8::null(scope).into()),
    }
});

webidl_cb!(fn cb_dm_noop_set(scope, args) {
    let _ = check_doc(scope, args.this());
});

webidl_cb!(fn cb_dm_noop_method(scope, args) {
    let _ = check_doc(scope, args.this());
});

webidl_cb!(fn cb_dm_caret_slot_get(scope, args, mut rv) {
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = idx_obj(scope, data, 0) else {
        illegal_invocation(scope);
        return;
    };
    let idx = idx_u32(scope, data, 1).unwrap_or(0);
    let Some(pair) = wm_get(scope, wm, args.this().into()).and_then(as_arr) else {
        illegal_invocation(scope);
        return;
    };
    if let Some(v) = pair.get_index(scope, idx) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_dm_caret_rect(scope, args, mut rv) {
    let Some(wm) = read_patch_slot(scope, args.data()).and_then(as_obj) else {
        illegal_invocation(scope);
        return;
    };
    let Some(pair) = wm_get(scope, wm, args.this().into()).and_then(as_arr) else {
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
    rv.set(v8::null(scope).into());
});

webidl_cb!(fn cb_dm_caret_from_point(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    const PRE: &str = "Failed to execute 'caretPositionFromPoint' on 'Document'";
    if !require_args(scope, args.length(), 2, PRE) {
        return;
    }
    let Some(x) = args.get(0).number_value(scope) else {
        return;
    };
    let Some(y) = args.get(1).number_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let dk = istr(scope, b"document");
    let Some(doc) = global.get(scope, dk.into()).and_then(as_obj) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let xv: Local<v8::Value> = v8::Number::new(scope, x).into();
    let yv: Local<v8::Value> = v8::Number::new(scope, y).into();
    let Some(el) = call_method(scope, doc, "elementFromPoint", &[xv, yv]) else {
        return;
    };
    if el.is_null_or_undefined() {
        rv.set(v8::null(scope).into());
        return;
    }
    let Some(data) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let (Some(cp), Some(wm)) = (idx_obj(scope, data, 0), idx_obj(scope, data, 1)) else {
        return;
    };
    if let Some(c) = object_create(scope, cp) {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, el);
        pair.set_index(scope, 1, v8::Integer::new(scope, 0).into());
        wm_set(scope, wm, c.into(), pair.into());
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

webidl_cb!(fn cb_dm_frag_directive_get(scope, args, mut rv) {
    if !check_doc(scope, args.this()) {
        return;
    }
    let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    if let Some(existing) = pair.get_index(scope, 1) {
        if !existing.is_undefined() {
            rv.set(existing);
            return;
        }
    }
    if let Some(fp) = idx_obj(scope, pair, 0) {
        if let Some(fd) = object_create(scope, fp) {
            pair.set_index(scope, 1, fd.into());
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

    let cache = v8::Array::new(scope, 3);
    let cache_slot = alloc_patch_slot(scope, global, cache.into());
    let dm_box = v8::Array::new(scope, 1);
    dm_box.set_index(scope, 0, istr(scope, b"off").into());
    let dm_slot = alloc_patch_slot(scope, global, dm_box.into());

    // lastModified
    if let Some(gf) = make_native_fn(scope, cb_dm_last_modified, "get lastModified", 0, None) {
        let k: Local<Name> = istr(scope, b"lastModified").into();
        define_accessor(scope, &h, doc_proto, k, Some(gf), None, true, true);
    }

    // embeds & plugins (share cache slot 0)
    let emb_trip = v8::Array::new(scope, 3);
    emb_trip.set_index(scope, 0, cache.into());
    emb_trip.set_index(scope, 1, v8::Integer::new(scope, 0).into());
    emb_trip.set_index(scope, 2, istr(scope, b"embed").into());
    let emb_slot = alloc_patch_slot(scope, global, emb_trip.into());
    for prop in ["embeds", "plugins"] {
        if let Some(gf) = make_native_fn(
            scope,
            cb_dm_live_coll_get,
            &format!("get {prop}"),
            0,
            Some(emb_slot),
        ) {
            let k: Local<Name> = v8::String::new(scope, prop).unwrap().into();
            define_accessor(scope, &h, doc_proto, k, Some(gf), None, true, true);
        }
    }

    // designMode
    let dmg = make_native_fn(
        scope,
        cb_dm_design_mode_get,
        "get designMode",
        0,
        Some(dm_slot),
    );
    let dms = make_native_fn(
        scope,
        cb_dm_design_mode_set,
        "set designMode",
        1,
        Some(dm_slot),
    );
    let dmk: Local<Name> = istr(scope, b"designMode").into();
    define_accessor(scope, &h, doc_proto, dmk, dmg, dms, true, true);

    // anchors (cache slot 1) & applets (cache slot 2)
    let anc_trip = v8::Array::new(scope, 3);
    anc_trip.set_index(scope, 0, cache.into());
    anc_trip.set_index(scope, 1, v8::Integer::new(scope, 1).into());
    anc_trip.set_index(scope, 2, istr(scope, b"a[name]").into());
    let anc_slot = alloc_patch_slot(scope, global, anc_trip.into());
    if let Some(gf) = make_native_fn(scope, cb_dm_live_coll_get, "get anchors", 0, Some(anc_slot)) {
        let k: Local<Name> = istr(scope, b"anchors").into();
        define_accessor(scope, &h, doc_proto, k, Some(gf), None, true, true);
    }
    if let Some(gf) = make_native_fn(scope, cb_dm_applets_get, "get applets", 0, Some(cache_slot)) {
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
    if let Some(cps) = new_weak_map(scope, global) {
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
                let p = v8::Array::new(scope, 2);
                p.set_index(scope, 0, cps.into());
                p.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
                let sl = alloc_patch_slot(scope, global, p.into());
                if let Some(gf) = make_native_fn(
                    scope,
                    cb_dm_caret_slot_get,
                    &format!("get {m}"),
                    0,
                    Some(sl),
                ) {
                    let fk: Local<Name> = v8::String::new(scope, m).unwrap().into();
                    define_accessor(scope, &h, cp, fk, Some(gf), None, true, true);
                }
            }
            let cps_slot = alloc_patch_slot(scope, global, cps.into());
            define_method_on(
                scope,
                cp,
                "getClientRect",
                0,
                cb_dm_caret_rect,
                Some(cps_slot),
            );
            seal_iface(scope, ctor, cp);

            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, cp.into());
            pair.set_index(scope, 1, cps.into());
            let pslot = alloc_patch_slot(scope, global, pair.into());
            define_method_on(
                scope,
                doc_proto,
                "caretPositionFromPoint",
                2,
                cb_dm_caret_from_point,
                Some(pslot),
            );
        }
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
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, fp.into());
        let fd_slot = alloc_patch_slot(scope, global, pair.into());
        if let Some(gf) = make_native_fn(
            scope,
            cb_dm_frag_directive_get,
            "get fragmentDirective",
            0,
            Some(fd_slot),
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
