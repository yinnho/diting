//! Native WebIDL `_IframeWindow`, prototype links, and `__iframeBlankLoad`.
//! Replaces `crates/diting_js/js/iframe_realm.js` (together with `iframe_doc_d1n.rs`).

use super::iframe_doc::install_iframe_doc_and_xo;
use super::iframe_nav::{make_frame_history, make_frame_location};
use super::iframe_win_native::{
    install_iframe_globals_native, make_iframe_doc_ctor_proxy, wrap_iframe_fn_native,
};
use crate::webidl::core::v8_helpers::{def_hidden_fn, rv_opt};
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_fn, idx_i32, idx_obj, priv_get_arr, priv_get_obj, priv_set,
    prop_arr, prop_bool, prop_fn, prop_obj, set_prop_bool, set_prop_i32, set_prop_str, webidl_cb,
};
use crate::webidl::core::value_families::{build_iface, call_method, seal_iface};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, read_patch_slot};
use v8::{Local, PropertyAttribute};

const PRIV_FRAME_ON: &[u8] = b"diting#frameOn";
const PRIV_IFRAME_NAME: &[u8] = b"diting#iframeName";
const PRIV_IFRAME_LOC: &[u8] = b"diting#iframeLoc";
pub(crate) const PRIV_TIMER_REALM_WIN: &[u8] = b"diting#timerRealmWin";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_iframe_win_ctor, cb_iframe_win_vp, cb_iframe_win_eval, cb_iframe_win_function,
    cb_iframe_win_forced_get, cb_iframe_win_on_get, cb_iframe_win_on_set, cb_iframe_win_method,
    cb_iframe_win_name_get, cb_iframe_win_name_set, cb_iframe_win_loc_get, cb_iframe_win_loc_set,
    cb_post_msg_microtask, cb_iframe_blank_load, cb_iframe_blank_reset,
    cb_iframe_css_illegal_ctor,
);

webidl_cb!(fn cb_iframe_win_name_get(scope, args, mut rv) -> Option<()> {
    let win = read_patch_slot(scope, args.data()).and_then(as_obj)?;
    if let Some(v) = crate::webidl::core::v8_util::priv_get(scope, win, PRIV_IFRAME_NAME) {
        rv.set(v);
    } else {
        rv.set(v8_str(scope, "").into());
    }
});

webidl_cb!(fn cb_iframe_win_name_set(scope, args) -> Option<()> {
    let win = read_patch_slot(scope, args.data()).and_then(as_obj)?;
    let s = args.get(0).to_string(scope)?;
    priv_set(scope, win, PRIV_IFRAME_NAME, s.into());
});

webidl_cb!(fn cb_iframe_win_loc_get(scope, args, mut rv) -> Option<()> {
    let win = read_patch_slot(scope, args.data()).and_then(as_obj)?;
    if let Some(loc) = priv_get_obj(scope, win, PRIV_IFRAME_LOC) {
        rv.set(loc.into());
    }
});

webidl_cb!(fn cb_iframe_win_loc_set(scope, args) -> Option<()> {
    let win = read_patch_slot(scope, args.data()).and_then(as_obj)?;
    let v = args.get(0);
    if let Some(loc) = priv_get_obj(scope, win, PRIV_IFRAME_LOC) {
        set_prop(scope, loc, "href", v);
    }
});

pub(crate) fn install_window_name_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    backing_win: Local<'_, v8::Object>,
) {
    let Some(oc) = prop_obj(scope, global, "Object") else {
        return;
    };
    let bw = Local::new(scope, backing_win);
    let (Some(gf), Some(sf)) = (
        make_native_fn(
            scope,
            cb_iframe_win_name_get,
            "get name",
            0,
            Some(bw.into()),
        ),
        make_native_fn(
            scope,
            cb_iframe_win_name_set,
            "set name",
            1,
            Some(bw.into()),
        ),
    ) else {
        return;
    };
    let desc = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "get", gf.into());
    set_prop(scope, desc, "set", sf.into());
    set_prop(scope, desc, "enumerable", tr.into());
    set_prop(scope, desc, "configurable", tr.into());
    let nk = v8_str(scope, "name");
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[target.into(), nk.into(), desc.into()],
    );
}

pub(crate) fn install_window_location_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    backing_win: Local<'_, v8::Object>,
) {
    let Some(oc) = prop_obj(scope, global, "Object") else {
        return;
    };
    let bw = Local::new(scope, backing_win);
    let (Some(gf), Some(sf)) = (
        make_native_fn(
            scope,
            cb_iframe_win_loc_get,
            "get location",
            0,
            Some(bw.into()),
        ),
        make_native_fn(
            scope,
            cb_iframe_win_loc_set,
            "set location",
            1,
            Some(bw.into()),
        ),
    ) else {
        return;
    };
    let desc = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "get", gf.into());
    set_prop(scope, desc, "set", sf.into());
    set_prop(scope, desc, "enumerable", tr.into());
    set_prop(scope, desc, "configurable", tr.into());
    let lk = v8_str(scope, "location");
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[target.into(), lk.into(), desc.into()],
    );
}

webidl_cb!(fn cb_iframe_win_vp(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let doc = idx_obj(scope, cfg, 0)?;
    let is_w = cfg
        .get_index(scope, 1)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if let Some(de) = get_prop(scope, doc, "documentElement") {
        if let Some(ivp) =
            call_global(scope, global, "_ditingIframeViewport", &[de]).and_then(as_obj)
        {
            if let Some(val) = get_prop(scope, ivp, if is_w { "w" } else { "h" }) {
                rv.set(val);
            }
        }
    }
});

pub(crate) use super::iframe_proxy::{
    eval_code_in_iframe_window, exec_script_in_iframe_window, is_iframe_win_live,
};

// data: win
webidl_cb!(fn cb_iframe_win_eval(scope, global, args, mut rv) -> Option<()> {
    let code = args.get(0);
    let w = read_patch_slot(scope, args.data()).and_then(as_obj)?;
    rv_opt(&mut rv, eval_code_in_iframe_window(scope, global, w, code));
});

// data: win — `new iframeWindow.Function(p1, ..., body)` delegated directly
// into the iframe's real child `v8::Context` `Function` constructor.
webidl_cb!(fn cb_iframe_win_function(scope, global, args, mut rv) -> Option<()> {
    let w = read_patch_slot(scope, args.data()).and_then(as_obj)?;
    let n = args.length().max(0) as usize;
    let mut fn_args = Vec::with_capacity(n);
    for i in 0..n {
        fn_args.push(args.get(i as i32));
    }
    if let Some(res) = super::iframe_context::construct_function_in_child(scope, global, w, &fn_args) {
        rv.set(res);
    }
});

// data: [orig_getter_fn_or_null, kind_i32] (0=isSecureContext, 1=scrollX/pageXOffset, 2=scrollY/pageYOffset)
webidl_cb!(fn cb_iframe_win_forced_get(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let kind = idx_i32(scope, cfg, 1).unwrap_or(-1);
    match kind {
        0 => {
            if let Some(gf) = idx_fn(scope, cfg, 0) {
                if let Some(r) = gf.call(scope, global.into(), &[]) {
                    rv.set(r);
                    return None;
                }
            }
        }
        1 | 2 => {
            let this = super::iframe_context::unwrap_iframe_win(scope, args.this());
            if let Some(doc) = get_prop(scope, this, "document")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(as_obj)
            {
                let root = get_prop(scope, doc, "scrollingElement")
                    .filter(|v| v.is_object() && !v.is_null())
                    .or_else(|| get_prop(scope, doc, "documentElement"))
                    .and_then(as_obj);
                if let Some(r) = root {
                    let prop = if kind == 1 { "scrollLeft" } else { "scrollTop" };
                    if let Some(val) = get_prop(scope, r, prop) {
                        rv.set(val);
                        return None;
                    }
                }
            }
        }
        3 => {
            if let Some(v) = cfg.get_index(scope, 0) {
                rv.set(v);
                return None;
            }
        }
        _ => {}
    }
    rv.set_int32(0);
});

// data: prop_name (V8 String)
webidl_cb!(fn cb_iframe_win_on_get(scope, args, mut rv) {
    let k = args.data().to_rust_string_lossy(scope);
    let target = super::iframe_context::unwrap_iframe_win(scope, args.this());
    if let Some(m) = priv_get_obj(scope, target, PRIV_FRAME_ON) {
        if let Some(v) = get_prop(scope, m, &k) {
            if !v.is_undefined() {
                rv.set(v);
                return;
            }
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_iframe_win_on_set(scope, args) {
    let k = args.data().to_rust_string_lossy(scope);
    let target = super::iframe_context::unwrap_iframe_win(scope, args.this());
    let m = match priv_get_obj(scope, target, PRIV_FRAME_ON) {
        Some(obj) => obj,
        None => {
            let obj = v8::Object::new(scope);
            priv_set(scope, target, PRIV_FRAME_ON, obj.into());
            obj
        }
    };
    let v = args.get(0);
    let stored: Local<v8::Value> = if v.is_function() || (!v.is_null() && v.is_object()) {
        if v.is_function() {
            crate::native::event_target::stamp_incumbent_on_handler(scope, v);
        }
        v
    } else {
        v8::null(scope).into()
    };
    set_prop(scope, m, &k, stored);
});

webidl_cb!(fn cb_iframe_win_ctor(scope, global, args, mut rv) {
    let this = args.this();

    let doc = args.get(0);
    let url = args.get(1);
    let iframe_el_arg = args.get(2);
    let owner_el: Local<v8::Value> = if iframe_el_arg.boolean_value(scope) {
        iframe_el_arg
    } else if let Some(dobj) = as_obj(doc) {
        get_prop(scope, dobj, "_iframeEl")
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8::null(scope).into())
    } else {
        v8::null(scope).into()
    };

    set_prop(scope, this, "document", doc);
    if let Some(dobj) = as_obj(doc) {
        set_prop(scope, dobj, "_win", this.into());
    }
    crate::webidl::core::v8_util::priv_set(
        scope,
        this,
        super::iframe_nav::PRIV_FRAME_EL,
        owner_el,
    );
    set_prop(scope, this, "_url", url);
    set_prop(scope, this, "self", this.into());
    let raw_parent_win: Local<v8::Object> = as_obj(owner_el)
        .and_then(|o| get_prop(scope, o, "_parentWin"))
        .filter(|v| v.boolean_value(scope))
        .and_then(as_obj)
        .unwrap_or(global);
    let is_sb_opaque =
        as_obj(owner_el).is_some_and(|o| super::iframe_nav::is_sandboxed_opaque(scope, o));
    let url_s = url.to_rust_string_lossy(scope);
    let is_data_url = url_s
        .as_bytes()
        .get(..5)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"data:"));
    let inherits_origin =
        !is_sb_opaque && !is_data_url && super::iframe_nav::url_inherits_parent_origin(&url_s);
    let parent_is_top = raw_parent_win.strict_equals(global.into());
    let parent_same_with_top = if parent_is_top {
        true
    } else {
        prop_obj(scope, raw_parent_win, "top").is_some_and(|tv| tv.strict_equals(global.into()))
    };
    let this_origin = super::iframe_nav::window_origin(scope, global, Some(this), "");
    let top_origin = super::iframe_nav::window_origin(scope, global, None, "");
    let same_origin_with_top = if is_sb_opaque {
        false
    } else if inherits_origin {
        parent_same_with_top
    } else {
        !this_origin.is_empty() && this_origin != "null" && this_origin == top_origin
    };
    let same_origin_with_parent = if is_sb_opaque {
        false
    } else if parent_is_top {
        same_origin_with_top
    } else if inherits_origin {
        true
    } else {
        let po = super::iframe_nav::window_origin(scope, global, Some(raw_parent_win), "");
        !this_origin.is_empty() && this_origin != "null" && this_origin == po
    };
    let top_val: Local<v8::Value> = if same_origin_with_top {
        global.into()
    } else {
        super::iframe_proxy::top_xo_window_proxy(scope, global).unwrap_or_else(|| global.into())
    };
    set_prop(scope, this, "top", top_val);
    let parent_val: Local<v8::Value> = if parent_is_top {
        top_val
    } else if same_origin_with_parent {
        raw_parent_win.into()
    } else {
        let parent_el = super::iframe_nav::frame_el_of_win(scope, raw_parent_win);
        super::iframe_proxy::ensure_xo_window_proxy(scope, global, parent_el, raw_parent_win)
            .unwrap_or_else(|| raw_parent_win.into())
    };
    set_prop(scope, this, "parent", parent_val);
    set_prop(scope, this, "window", this.into());
    set_prop(scope, this, "frames", this.into());
    if !same_origin_with_parent {
        let nl = v8::null(scope);
        set_prop(scope, this, "frameElement", nl.into());
    } else {
        set_prop(scope, this, "frameElement", owner_el);
    }
    set_prop_i32(scope, this, "length", 0);
    let name_val: Local<v8::Value> = as_obj(owner_el)
        .filter(|o| {
            get_prop(scope, *o, "getAttribute")
                .map(|v| v.is_function())
                .unwrap_or(false)
        })
        .and_then(|o| {
            let nk = v8_str(scope, "name");
            call_method(scope, o, "getAttribute", &[nk.into()])
        })
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8_str(scope, "").into());
    priv_set(scope, this, PRIV_IFRAME_NAME, name_val);
    install_window_name_accessor(scope, global, this, this);
    set_prop_bool(scope, this, "closed", false);

    // Only copy live main-realm objects onto same-origin iframes. Cross-origin
    // and sandboxed iframes receive isolated child-realm `navigator`, `screen`,
    // `console`, `crypto`, and `performance` in `ensure_child_context_for_win`
    // so `navigator.constructor.constructor("return this")()` cannot escape to
    // the parent realm.
    if same_origin_with_top {
        for k in [
            "navigator",
            "screen",
            "devicePixelRatio",
            "crypto",
            "console",
            "chrome",
        ] {
            if let Some(v) = get_prop(scope, global, k) {
                set_prop(scope, this, k, v);
            }
        }
        if let Some(perf) = crate::webidl::perf::perf_api::create_iframe_performance(scope, global)
            .map(Into::into)
            .or_else(|| get_prop(scope, global, "performance"))
        {
            set_prop(scope, this, "performance", perf);
        }
    } else if let Some(dpr) = get_prop(scope, global, "devicePixelRatio")
        .filter(|v| v.is_number())
    {
        set_prop(scope, this, "devicePixelRatio", dpr);
    }

    let obj_ctor = prop_obj(scope, global, "Object");
    if let Some(oc) = obj_ctor {
        for (prop, is_w) in [
            ("innerWidth", true),
            ("innerHeight", false),
            ("outerWidth", true),
            ("outerHeight", false),
        ] {
            let cfg = v8::Array::new(scope, 2);
            cfg.set_index(scope, 0, doc);
            let bw = v8::Boolean::new(scope, is_w);
            cfg.set_index(scope, 1, bw.into());
            if let Some(gf) = make_native_fn(scope, cb_iframe_win_vp, "", 0, Some(cfg.into())) {
                let desc = v8::Object::new(scope);
                let tr = v8::Boolean::new(scope, true);
                set_prop(scope, desc, "get", gf.into());
                set_prop(scope, desc, "configurable", tr.into());
                let pk = v8_str(scope, prop);
                let _ = call_method(
                    scope,
                    oc,
                    "defineProperty",
                    &[this.into(), pk.into(), desc.into()],
                );
            }
        }
    }

    let loc = make_frame_location(scope, global, this, owner_el);
    priv_set(scope, this, PRIV_IFRAME_LOC, loc.into());
    install_window_location_accessor(scope, global, this, this);
    let origin_s = super::iframe_nav::window_origin(scope, global, Some(this), "null");
    set_prop_str(scope, this, "origin", &origin_s);
    if let Some(oc) = obj_ctor {
        let coi = super::iframe_nav::compute_iframe_coi(scope, global, owner_el, &origin_s);
        let cfg = v8::Array::new(scope, 2);
        let fv = v8::Boolean::new(scope, coi);
        let k3 = v8::Integer::new(scope, 3);
        cfg.set_index(scope, 0, fv.into());
        cfg.set_index(scope, 1, k3.into());
        if let Some(gf) = make_native_fn(
            scope,
            cb_iframe_win_forced_get,
            "get crossOriginIsolated",
            0,
            Some(cfg.into()),
        ) {
            let _ = call_global(scope, global, "_markNative", &[gf.into()]);
            let desc = v8::Object::new(scope);
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, desc, "get", gf.into());
            set_prop(scope, desc, "enumerable", tr.into());
            set_prop(scope, desc, "configurable", tr.into());
            let ck = v8_str(scope, "crossOriginIsolated");
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[this.into(), ck.into(), desc.into()],
            );
        }
    }
    if let Some(cer_ctor) = prop_fn(scope, global, "CustomElementRegistry") {
        if let Some(fresh_cer) = cer_ctor.new_instance(scope, &[]) {
            set_prop(scope, fresh_cer, "_ownerDoc", doc);
            crate::webidl::dom::domcore_node::raise_foreign_doc_state(
                scope,
                global,
                crate::webidl::dom::domcore_node::FOREIGN_DOC_DETACHED,
            );
            set_prop(scope, this, "customElements", fresh_cer.into());
            if let Some(dobj) = as_obj(doc) {
                set_prop(scope, dobj, "_customElementRegistry", fresh_cer.into());
            }
        }
    }
    crate::webidl::storage::storage_api::install_window_storage_accessors(scope, global, this);
    let hist = make_frame_history(scope, global, this);
    set_prop(scope, this, "history", hist.into());
    let fnav = super::iframe_nav_api::make_frame_navigation(scope, global, this, hist, owner_el);
    set_prop(scope, this, "navigation", fnav.into());
    crate::webidl::streams::streams_qs::install_queuing_strategies_on(scope, global, this);

    if let Some(ef) = make_native_fn(scope, cb_iframe_win_eval, "eval", 1, Some(this.into())) {
        set_prop(scope, this, "eval", ef.into());
    }
    if let Some(ff) = v8::Function::builder_raw(cb_iframe_win_function)
        .length(1)
        .data(this.into())
        .build(scope)
    {
        let fname = v8_str(scope, "Function");
        ff.set_name(fname);
        if let Some(fp) =
            prop_obj(scope, global, "Function").and_then(|f| get_prop(scope, f, "prototype"))
        {
            set_prop(scope, ff.into(), "prototype", fp);
        }
        set_prop(scope, this, "Function", ff.into());
    }

    if let Some(oc) = obj_ctor {
        // Copy snapshot frame globals with per-iframe function/constructor
        // isolation so iframe realm patches (e.g. Symbol.hasInstance on
        // HTMLIFrameElement / Array) never mutate or recurse into host globals.
        if let Some(fg) =
            priv_get_arr(scope, global, b"diting#g:frame_globals")
        {
            install_iframe_globals_native(scope, global, this, fg);
        }
        if let Some(dobj) = as_obj(doc) {
            let wm_v = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:ssWmSlot")
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let pair = v8::Array::new(scope, 2);
            let k0 = v8_str(scope, "0");
            let k1 = v8_str(scope, "1");
            let _ = pair.create_data_property(scope, k0.into(), wm_v);
            let _ = pair.create_data_property(scope, k1.into(), dobj.into());
            let css_ctor = crate::webidl::dom::dom_wrap_sel::mk_ctor(
                scope,
                crate::webidl::cssom::cssom_sheets::cb_css_stylesheet_ctor,
                "CSSStyleSheet",
                0,
                pair.into(),
            );
            if let Some(main_proto) = prop_obj(scope, global, "CSSStyleSheet")
                .and_then(|c| get_prop(scope, c, "prototype"))
            {
                let pk = v8_str(scope, "prototype");
                let _ = css_ctor.set(scope, pk.into(), main_proto);
            }
            set_prop(scope, this, "CSSStyleSheet", css_ctor.into());
        }

        // Forced own properties
        let own_forced = [
            "isSecureContext",
            "scrollX",
            "scrollY",
            "pageXOffset",
            "pageYOffset",
        ];
        for k in own_forced {
            let ks = v8_str(scope, k);
            if this.has_own_property(scope, ks.into()).unwrap_or(false) {
                continue;
            }
            let Some(d) = call_method(
                scope,
                oc,
                "getOwnPropertyDescriptor",
                &[global.into(), ks.into()],
            )
            .and_then(as_obj) else {
                continue;
            };
            let vk = v8_str(scope, "value");
            if d.has(scope, vk.into()).unwrap_or(false) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(
                    tc,
                    oc,
                    "defineProperty",
                    &[this.into(), ks.into(), d.into()],
                );
                if tc.has_caught() {
                    tc.reset();
                }
            } else {
                let kind = match k {
                    "isSecureContext" => 0,
                    "scrollX" | "pageXOffset" => 1,
                    "scrollY" | "pageYOffset" => 2,
                    _ => -1,
                };
                let cfg = v8::Array::new(scope, 2);
                let orig_g = get_prop(scope, d, "get").unwrap_or_else(|| v8::null(scope).into());
                let kv = v8::Integer::new(scope, kind);
                cfg.set_index(scope, 0, orig_g);
                cfg.set_index(scope, 1, kv.into());
                let gn = format!("get {k}");
                if let Some(gf) =
                    make_native_fn(scope, cb_iframe_win_forced_get, &gn, 0, Some(cfg.into()))
                {
                    let _ = call_global(scope, global, "_markNative", &[gf.into()]);
                    let nd = v8::Object::new(scope);
                    set_prop(scope, nd, "get", gf.into());
                    if let Some(s) = get_prop(scope, d, "set") {
                        set_prop(scope, nd, "set", s);
                    }
                    if let Some(en) = get_prop(scope, d, "enumerable") {
                        set_prop(scope, nd, "enumerable", en);
                    }
                    if let Some(cf) = get_prop(scope, d, "configurable") {
                        set_prop(scope, nd, "configurable", cf);
                    }
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(
                        tc,
                        oc,
                        "defineProperty",
                        &[this.into(), ks.into(), nd.into()],
                    );
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
        }

        // Census parity with main window's bootstrap own names
        let main_names =
            priv_get_arr(scope, global, b"diting#g:frame_own_names")
                .or_else(|| {
            call_method(scope, oc, "getOwnPropertyNames", &[global.into()]).and_then(as_arr)
        });
        if let Some(names) = main_names {
            for i in 0..names.length() {
                let Some(kv) = names.get_index(scope, i) else {
                    continue;
                };
                let ks = kv.to_rust_string_lossy(scope);
                if ks == "constructor"
                    || ks.starts_with('_')
                    || ks.contains("diting")
                    || ks.contains("Diting")
                    || crate::webidl::finalize::finalize_sweeps::is_ecmascript_intrinsic_global(&ks)
                {
                    continue;
                }
                let kname: Local<v8::Name> = v8_str(scope, &ks).into();
                if this.has_own_property(scope, kname).unwrap_or(false) {
                    continue;
                }
                let mut desc_opt: Option<Local<v8::Object>> = None;
                let mut cur = this.get_prototype(scope);
                for _ in 0..64 {
                    let Some(pv) = cur else {
                        break;
                    };
                    let Some(po) = as_obj(pv) else {
                        break;
                    };
                    if let Some(d) =
                        call_method(scope, oc, "getOwnPropertyDescriptor", &[po.into(), kv])
                            .and_then(as_obj)
                    {
                        desc_opt = Some(d);
                        break;
                    }
                    cur = po.get_prototype(scope);
                }
                if desc_opt.is_none() {
                    let Some(md) =
                        call_method(scope, oc, "getOwnPropertyDescriptor", &[global.into(), kv])
                            .and_then(as_obj)
                    else {
                        continue;
                    };
                    let vk = v8_str(scope, "value");
                    if ks.starts_with("on") && !md.has(scope, vk.into()).unwrap_or(false) {
                        let gn = format!("get {ks}");
                        let sn = format!("set {ks}");
                        if let (Some(gf), Some(sf)) = (
                            make_native_fn(scope, cb_iframe_win_on_get, &gn, 0, Some(kv)),
                            make_native_fn(scope, cb_iframe_win_on_set, &sn, 1, Some(kv)),
                        ) {
                            let _ = call_global(scope, global, "_markNative", &[gf.into()]);
                            let _ = call_global(scope, global, "_markNative", &[sf.into()]);
                            let nd = v8::Object::new(scope);
                            set_prop(scope, nd, "get", gf.into());
                            set_prop(scope, nd, "set", sf.into());
                            if let Some(en) = get_prop(scope, md, "enumerable") {
                                set_prop(scope, nd, "enumerable", en);
                            }
                            if let Some(cf) = get_prop(scope, md, "configurable") {
                                set_prop(scope, nd, "configurable", cf);
                            }
                            desc_opt = Some(nd);
                        }
                    } else if let Some(val_fn) =
                        get_prop(scope, md, "value").and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        if let Some(wrapped) = wrap_iframe_fn_native(scope, global, val_fn, this) {
                            let nd = v8::Object::new(scope);
                            set_prop(scope, nd, "value", wrapped);
                            for attr in ["writable", "enumerable", "configurable"] {
                                if let Some(av) = get_prop(scope, md, attr) {
                                    set_prop(scope, nd, attr, av);
                                }
                            }
                            desc_opt = Some(nd);
                        } else {
                            desc_opt = Some(md);
                        }
                    } else {
                        desc_opt = Some(md);
                    }
                }
                if let Some(d) = desc_opt {
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(tc, oc, "defineProperty", &[this.into(), kv, d.into()]);
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
        }
    }

    for cname in ["Text", "Comment"] {
        if let Some(base_c) = prop_obj(scope, global, cname) {
            if let Some(proxied) = make_iframe_doc_ctor_proxy(scope, base_c, this) {
                set_prop(scope, this, cname, proxied);
            }
        }
    }
    let iframe_dp = crate::webidl::dom::domparser::make_iframe_domparser(scope, this);
    set_prop(scope, this, "DOMParser", iframe_dp.into());

    // Per-iframe CSSOM sub-realm constructors (`getComputedStyle-realm.html`,
    // `insertRule-across-context.html`) so `Object.getPrototypeOf(style)` and
    // `rule.constructor` reflect the owning iframe's realm.
    for css_iface in ["CSSStyleDeclaration", "CSSRule", "CSSStyleRule"] {
        if let Some(main_proto) = prop_obj(scope, global, css_iface)
            .and_then(|c| get_prop(scope, c, "prototype"))
            .filter(|v| v.is_object())
        {
            if let Some(sub_ctor) =
                make_native_fn(scope, cb_iframe_css_illegal_ctor, css_iface, 0, None)
            {
                let sub_proto = v8::Object::new(scope);
                let _ = sub_proto.set_prototype(scope, main_proto);
                let ck = v8_str(scope, "constructor");
                let _ = sub_proto.define_own_property(
                    scope,
                    ck.into(),
                    sub_ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                let pk = v8_str(scope, "prototype");
                let _ = sub_ctor.define_own_property(
                    scope,
                    pk.into(),
                    sub_proto.into(),
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
                set_prop(scope, this, css_iface, sub_ctor.into());
            }
        }
    }

    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    rv.set(this.into());
});

webidl_cb!(fn cb_iframe_css_illegal_ctor(scope) {
    crate::webidl::core::convert::throw_type_error(scope, "Illegal constructor");
});

webidl_cb!(fn cb_post_msg_microtask(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let tag = idx_i32(scope, cfg, 0).unwrap_or(-1);
    let target_win = idx_obj(scope, cfg, 1)?;
    if !is_iframe_win_live(scope, target_win) {
        return None;
    }
    let is_xo = super::iframe_context::is_win_xo_or_sb(scope, target_win);
    let saved = super::iframe_nav::swap_incumbent_window(scope, global, target_win.into());
    {
        let _xo_guard = crate::realm_state::enter_xo_child_guard(scope, is_xo);
        match tag {
            0 => {
                if let Some(ev) = cfg.get_index(scope, 2) {
                    let et =
                        super::iframe_proxy::event_target_for_iframe_win(scope, global, target_win);
                    let _ = call_method(scope, et, "dispatchEvent", &[ev]);
                }
            }
            1 => {
                if let Some(cb) = idx_fn(scope, cfg, 2) {
                    let argc = args.length().max(0) as usize;
                    let mut call_args = Vec::with_capacity(argc);
                    for i in 0..argc {
                        call_args.push(args.get(i as i32));
                    }
                    let recv =
                        super::iframe_context::existing_child_global_for_win(scope, target_win)
                            .unwrap_or(target_win);
                    rv_opt(&mut rv, cb.call(scope, recv.into(), &call_args));
                }
            }
            2 => {
                if let Some(code_v) = cfg.get_index(scope, 2) {
                    let code_s = code_v
                        .to_string(scope)
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    rv_opt(
                        &mut rv,
                        super::iframe_proxy::exec_script_in_iframe_window(
                            scope,
                            global,
                            target_win,
                            &code_s,
                            None,
                        ),
                    );
                }
            }
            _ => {}
        }
    }
    super::iframe_nav::restore_incumbent_window(scope, global, saved);
});

fn wrap_iframe_timer_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
    cb: Local<'s, v8::Value>,
    allow_string_eval: bool,
) -> Option<Local<'s, v8::Value>> {
    if !cb.is_function() {
        if !allow_string_eval {
            return Some(cb);
        }
        let is_trusted_script = as_obj(cb)
            .and_then(|o| crate::webidl::html::html_insert::read_tt_kind(scope, o))
            == Some(1);
        let code_v: Local<v8::Value> = if is_trusted_script || cb.is_string() {
            cb
        } else {
            cb.to_string(scope)?.into()
        };
        let cfg = v8::Array::new(scope, 3);
        let k2 = v8::Integer::new(scope, 2);
        cfg.set_index(scope, 0, k2.into());
        cfg.set_index(scope, 1, win.into());
        cfg.set_index(scope, 2, code_v);
        return make_native_fn(scope, cb_post_msg_microtask, "", 0, Some(cfg.into())).map(|f| {
            priv_set(scope, f.into(), PRIV_TIMER_REALM_WIN, win.into());
            f.into()
        });
    }
    let cb_realm_win = as_fn(cb)
        .and_then(|cbf| cbf.get_creation_context(scope))
        .and_then(|ctx| super::iframe_context::win_for_child_global(scope, ctx.global(scope)));
    let cfg = v8::Array::new(scope, 3);
    let k1 = v8::Integer::new(scope, 1);
    cfg.set_index(scope, 0, k1.into());
    cfg.set_index(scope, 1, win.into());
    cfg.set_index(scope, 2, cb);
    Some(
        make_native_fn(scope, cb_post_msg_microtask, "", 0, Some(cfg.into()))
            .map(|f| {
                if let Some(rw) = cb_realm_win {
                    priv_set(scope, f.into(), PRIV_TIMER_REALM_WIN, rw.into());
                }
                f.into()
            })
            .unwrap_or(cb),
    )
}

// _IframeWindow prototype methods:
// 0: postMessage, 1: setTimeout, 2: clearTimeout, 3: setInterval, 4: clearInterval,
// 5: requestAnimationFrame, 6: getComputedStyle, 7: matchMedia, 8: getSelection,
// 9: fetch, 10: close, 11: focus/blur
webidl_cb!(fn cb_iframe_win_method(scope, global, args, mut rv) {
    let raw_this = args.this();
    let this = if raw_this.strict_equals(global.into()) {
        super::iframe_nav::active_incumbent_window(scope, global).unwrap_or(raw_this)
    } else {
        super::iframe_context::unwrap_iframe_win(scope, raw_this)
    };
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            // postMessage(data, targetOriginOrOptions, transfer)
            let rethrow_realm_exc = |scope: &mut v8::PinScope<'_, '_>, err: Local<v8::Value>| {
                if let Some(eo) = as_obj(err) {
                    let is_dom_ex = prop_obj(scope, global, "DOMException")
                        .is_some_and(|c| err.instance_of(scope, c).unwrap_or(false));
                    if is_dom_ex {
                        if let Some(child_ctor) = prop_fn(scope, this, "DOMException") {
                            let msg = get_prop(scope, eo, "message")
                                .unwrap_or_else(|| v8_str(scope, "").into());
                            let nm = get_prop(scope, eo, "name")
                                .unwrap_or_else(|| v8_str(scope, "Error").into());
                            if let Some(wrapped) = child_ctor.new_instance(scope, &[msg, nm]) {
                                scope.throw_exception(wrapped.into());
                                return;
                            }
                        }
                    }
                }
                scope.throw_exception(err);
            };
            let data = args.get(0);
            let opt_or_origin = args.get(1);
            let Some(t_str) = super::iframe_nav::parse_target_origin_arg(scope, opt_or_origin)
            else {
                return;
            };
            let transfer_arg = if args.length() >= 3 && !args.get(2).is_undefined() {
                args.get(2)
            } else if opt_or_origin.is_object() && !opt_or_origin.is_null() {
                match as_obj(opt_or_origin).and_then(|o| get_prop(scope, o, "transfer")) {
                    Some(v) => v,
                    None => return,
                }
            } else {
                v8::undefined(scope).into()
            };
            if !transfer_arg.is_undefined() {
                let iter_sym = v8::Symbol::get_iterator(scope);
                let is_iterable = as_obj(transfer_arg)
                    .and_then(|o| o.get(scope, iter_sym.into()))
                    .is_some_and(|m| m.is_function());
                if !is_iterable {
                    crate::webidl::core::convert::throw_type_error(
                        scope,
                        "Failed to execute 'postMessage' on 'Window': The provided value cannot be converted to a sequence.",
                    );
                    return;
                }
            }
            let req_origin_opt = if t_str != "*" && t_str != "/" {
                match url::Url::parse(&t_str) {
                    Ok(u) => Some(u.origin().ascii_serialization()),
                    Err(_) => {
                        let msg = format!(
                            "Failed to execute 'postMessage' on 'DOMWindow': Invalid target origin '{t_str}' in a call to 'postMessage'."
                        );
                        let exc = crate::webidl::core::convert::new_dom_exception(scope, &msg, "SyntaxError");
                        rethrow_realm_exc(scope, exc);
                        return;
                    }
                }
            } else {
                None
            };
            let (clone_res, clone_err) = {
                v8::tc_scope!(let tc, scope);
                let out = if !transfer_arg.is_undefined() {
                    crate::webidl::worker::clone_worker::structured_clone_with_transfer_ports(
                        tc,
                        global,
                        data,
                        Some(transfer_arg),
                        true,
                    )
                } else {
                    crate::webidl::worker::clone_worker::structured_clone_value(tc, global, data)
                        .map(|cloned| (cloned, v8::Array::new(tc, 0)))
                };
                if tc.has_caught() {
                    let caught = tc.exception();
                    tc.reset();
                    (None, caught)
                } else {
                    (out, None)
                }
            };
            if let Some(ex) = clone_err {
                rethrow_realm_exc(scope, ex);
                return;
            }
            let Some((cloned_data, ports_arr)) = clone_res else {
                return;
            };
            if !is_iframe_win_live(scope, this) {
                return;
            }
            let sender_win = super::iframe_nav::active_incumbent_window(scope, global);
            let sender_origin =
                super::iframe_nav::window_origin(scope, global, sender_win, "null");
            let target_origin = super::iframe_nav::window_origin(scope, global, Some(this), "");
            if t_str != "*" {
                if t_str == "/" {
                    if target_origin.is_empty()
                        || target_origin == "null"
                        || sender_origin == "null"
                        || target_origin != sender_origin
                    {
                        return;
                    }
                } else if let Some(req_origin) = req_origin_opt {
                    if req_origin.is_empty()
                        || req_origin == "null"
                        || target_origin == "null"
                        || req_origin != target_origin
                    {
                        return;
                    }
                }
            }
            if let Some(me_ctor) = prop_fn(scope, global, "MessageEvent") {
                let init = v8::Object::new(scope);
                let os = v8_str(scope, &sender_origin);
                let src_proxy = super::iframe_nav::window_proxy_for_receiver(
                    scope,
                    global,
                    sender_win,
                    Some(this),
                );
                if cloned_data.is_undefined() {
                    set_prop_bool(scope, init, "__rawUndefinedData", true);
                }
                set_prop(scope, init, "data", cloned_data);
                set_prop(scope, init, "origin", os.into());
                set_prop(scope, init, "source", src_proxy);
                set_prop(scope, init, "ports", ports_arr.into());
                let mt = v8_str(scope, "message");
                if let Some(ev) = me_ctor.new_instance(scope, &[mt.into(), init.into()]) {
                    if let Some(st) = crate::native::event::state_of(scope, ev) {
                        let tv = v8::Boolean::new(scope, true);
                        st.set_index(scope, crate::native::event::S_TRUSTED, tv.into());
                    }
                    let task_cfg = v8::Array::new(scope, 3);
                    let z = v8::Integer::new(scope, 0);
                    task_cfg.set_index(scope, 0, z.into());
                    task_cfg.set_index(scope, 1, this.into());
                    task_cfg.set_index(scope, 2, ev.into());
                    if let Some(cb) =
                        make_native_fn(scope, cb_post_msg_microtask, "", 0, Some(task_cfg.into()))
                    {
                        if let Some(res_p) = v8::PromiseResolver::new(scope) {
                            let p = res_p.get_promise(scope);
                            let u = v8::undefined(scope);
                            let _ = res_p.resolve(scope, u.into());
                            let _ = p.then(scope, cb);
                        }
                    }
                }
            }
        }
        1 | 3 => {
            let fn_name = if op == 1 { "setTimeout" } else { "setInterval" };
            let sink_name = if op == 1 {
                "Window setTimeout"
            } else {
                "Window setInterval"
            };
            let raw_cb = args.get(0);
            let checked_cb = if raw_cb.is_function() {
                raw_cb
            } else {
                match crate::webidl::security::csp_report::check_iframe_timer_csp(
                    scope, global, this, raw_cb, sink_name,
                ) {
                    Some(v) => v,
                    None => {
                        rv.set_int32(0);
                        return;
                    }
                }
            };
            let Some(wrapped) = wrap_iframe_timer_cb(scope, this, checked_cb, true) else {
                return;
            };
            let argc = args.length().max(1) as usize;
            let mut fargs = Vec::with_capacity(argc.max(2));
            fargs.push(wrapped);
            if argc >= 2 {
                for i in 1..argc {
                    fargs.push(args.get(i as i32));
                }
            } else {
                fargs.push(args.get(1));
            }
            rv_opt(&mut rv, call_global(scope, global, fn_name, &fargs));
        }
        2 => {
            let _ = call_global(scope, global, "clearTimeout", &[args.get(0)]);
        }
        4 => {
            let _ = call_global(scope, global, "clearInterval", &[args.get(0)]);
        }
        5 => {
            let Some(wrapped) = wrap_iframe_timer_cb(scope, this, args.get(0), false) else {
                return;
            };
            rv_opt(&mut rv, call_global(scope, global, "requestAnimationFrame", &[wrapped]));
        }
        6 => {
            if let Some(gcs) = prop_fn(scope, global, "getComputedStyle") {
                let recv = args.this();
                let res = if args.length() >= 2 {
                    gcs.call(scope, recv.into(), &[args.get(0), args.get(1)])
                } else {
                    gcs.call(scope, recv.into(), &[args.get(0)])
                };
                rv_opt(&mut rv, res);
            }
        }
        7 => {
            rv_opt(&mut rv, super::iframe_registry::iframe_match_media(scope, global, this, args.get(0)));
        }
        8 => {
            if let Some(doc) = get_prop(scope, this, "document") {
                rv_opt(&mut rv, call_global(scope, global, "_selectionFor", &[doc]));
            }
        }
        9 => {
            let saved = super::iframe_nav::swap_incumbent_window(scope, global, this.into());
            let r = call_global(scope, global, "fetch", &[args.get(0), args.get(1)]);
            super::iframe_nav::restore_incumbent_window(scope, global, saved);
            rv_opt(&mut rv, r);
        }
        10 => {
            if !prop_bool(scope, this, "closed") {
                dispatch_win_unload_events(scope, global, this);
            }
            set_prop_bool(scope, this, "closed", true);
            if let Some(cdp_h) = super::iframe_nav::frame_el_of_win(scope, this)
                .and_then(|fe| prop_obj(scope, fe, "_cdpPopupHandle"))
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, cdp_h, "close", &[]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
            crate::webidl::fetch::xhr_helpers::terminate_window_xhrs(scope, global, this);
            crate::webidl::streams::websocket::close_iframe_owned_websockets(scope, this);
            super::iframe_context::dispose_for_win_safe(scope, this);
        }
        11 => {}
        12 | 13 => {
            crate::webidl::window::window_console_scroll::do_window_scroll_on(
                scope,
                global,
                this,
                args.get(0),
                args.get(1),
                op == 13,
            );
        }
        14 | 15 => {
            // resizeTo(w, h) / resizeBy(dw, dh): clamp popup window dimensions to >= 1px
            let is_by = op == 15;
            let raw_w = args.get(0).number_value(scope).unwrap_or(0.0);
            let raw_h = args.get(1).number_value(scope).unwrap_or(0.0);
            if raw_w.is_finite() && raw_h.is_finite() {
                let is_popup = super::iframe_nav::frame_el_of_win(scope, this)
                    .and_then(|fe| get_prop(scope, fe, "_isAuxPopup"))
                    .is_some_and(|v| v.boolean_value(scope));
                if is_popup {
                    let cur_w = get_prop(scope, this, "outerWidth")
                        .and_then(|v| v.number_value(scope))
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .unwrap_or(600.0);
                    let cur_h = get_prop(scope, this, "outerHeight")
                        .and_then(|v| v.number_value(scope))
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .unwrap_or(450.0);
                    let nw = (if is_by { cur_w + raw_w } else { raw_w }).max(1.0);
                    let nh = (if is_by { cur_h + raw_h } else { raw_h }).max(1.0);
                    let wv = v8::Number::new(scope, nw);
                    let hv = v8::Number::new(scope, nh);
                    for (k, val) in [
                        ("outerWidth", wv),
                        ("innerWidth", wv),
                        ("outerHeight", hv),
                        ("innerHeight", hv),
                    ] {
                        let ks = v8_str(scope, k);
                        let _ = this.define_own_property(
                            scope,
                            ks.into(),
                            val.into(),
                            PropertyAttribute::NONE,
                        );
                    }
                }
            }
        }
        16 => {}
        17 => {
            // iframe.contentWindow.open(url, target, features)
            let raw_url = if args.length() >= 1 && !args.get(0).is_undefined() {
                args.get(0)
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let target = if args.length() >= 2 && !args.get(1).is_undefined() {
                args.get(1)
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let base_url = super::iframe_nav::window_base_url(scope, global, Some(this));
            let trimmed = raw_url.trim();
            let low = trimmed.to_ascii_lowercase();
            let is_local = trimmed.is_empty()
                || low == "about:blank"
                || low.starts_with("blob:")
                || low.starts_with("data:");
            if is_local {
                if let Some((aux_el, aux_proxy)) =
                    crate::webidl::perf::perf_popup::create_aux_popup_window(
                        scope, global, &target, true, None, None, None,
                    )
                {
                    if let Some(idoc) = prop_obj(scope, aux_el, "_iframeDoc") {
                        if !base_url.is_empty() && base_url != "about:blank" {
                            let bv = v8_str(scope, &base_url);
                            crate::webidl::html::htmlelem_core::def_own_hidden(
                                scope,
                                idoc,
                                "_fallbackBaseUrl",
                                bv.into(),
                            );
                        }
                    }
                    if let Some(iwin) = prop_obj(scope, aux_el, "_iframeWin") {
                        set_prop(scope, iwin, "opener", this.into());
                    }
                    if low.starts_with("blob:") || low.starts_with("data:") {
                        crate::webidl::html::htmlelem_iframe::load_iframe_src_impl(
                            scope, global, aux_el, trimmed, true,
                        );
                    }
                    rv.set(aux_proxy.into());
                    return;
                }
            }
            let resolved = if trimmed.is_empty() {
                String::new()
            } else {
                url::Url::parse(&base_url)
                    .ok()
                    .and_then(|b| b.join(trimmed).ok())
                    .or_else(|| url::Url::parse(trimmed).ok())
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| trimmed.to_string())
            };
            let uv = v8_str(scope, &resolved);
            let tv = v8_str(scope, &target);
            let fv = args.get(2);
            let saved = super::iframe_nav::swap_incumbent_window(scope, global, this.into());
            let r = call_global(scope, global, "open", &[uv.into(), tv.into(), fv]);
            super::iframe_nav::restore_incumbent_window(scope, global, saved);
            rv_opt(&mut rv, r);
        }
        _ => {}
    }
});

/// Dispatch trusted `pagehide` (`persisted: false`) and `unload` on an
/// iframe/aux-popup window (and any nested child iframes) during removal or
/// `close()` so `keepalive: true` fetches and `postMessage` notifications in
/// unload handlers execute per HTML §7.5.10.
pub(crate) fn dispatch_win_unload_events(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    dispatch_win_unload_events_inner(scope, global, win, 0);
}

fn dispatch_win_unload_events_inner(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    depth: u8,
) {
    if depth >= 8 {
        return;
    }
    if let Some(children) = prop_arr(scope, win, "__ditingFrames") {
        for i in 0..children.length() {
            if let Some(child_win) =
                idx_obj(scope, children, i).and_then(|fe| prop_obj(scope, fe, "_iframeWin"))
            {
                dispatch_win_unload_events_inner(scope, global, child_win, depth + 1);
            }
        }
    }
    let frame_el = if win.strict_equals(global.into()) {
        None
    } else {
        super::iframe_nav::frame_el_of_win(scope, win)
    };
    if let Some(fe) = frame_el {
        let tv = v8::Boolean::new(scope, true);
        crate::webidl::html::htmlelem_core::def_own_hidden(
            scope,
            fe,
            "_iframeUnloading",
            tv.into(),
        );
    }
    let is_xo = super::iframe_context::is_win_xo_or_sb(scope, win);
    let saved = super::iframe_nav::swap_incumbent_window(scope, global, win.into());
    {
        let _xo_guard = crate::realm_state::enter_xo_child_guard(scope, is_xo);
        v8::tc_scope!(let tc, scope);
        let win_et = if win.strict_equals(global.into()) {
            Local::new(tc, global)
        } else {
            super::iframe_proxy::event_target_for_iframe_win(tc, global, win)
        };
        if let Some(pte_ctor) =
            prop_fn(tc, global, "PageTransitionEvent").or_else(|| prop_fn(tc, global, "Event"))
        {
            let nm = v8_str(tc, "pagehide");
            let opts = v8::Object::new(tc);
            set_prop_bool(tc, opts, "persisted", false);
            if let Some(ev) = pte_ctor.new_instance(tc, &[nm.into(), opts.into()]) {
                if let Some(st) = crate::native::event::state_of(tc, ev) {
                    let tv = v8::Boolean::new(tc, true);
                    st.set_index(tc, crate::native::event::S_TRUSTED, tv.into());
                }
                let _ = call_method(tc, win_et, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
        if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
            let nm = v8_str(tc, "unload");
            if let Some(ev) = ev_ctor.new_instance(tc, &[nm.into()]) {
                if let Some(st) = crate::native::event::state_of(tc, ev) {
                    let tv = v8::Boolean::new(tc, true);
                    st.set_index(tc, crate::native::event::S_TRUSTED, tv.into());
                }
                let _ = call_method(tc, win_et, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    super::iframe_nav::restore_incumbent_window(scope, global, saved);
    if let Some(fe) = frame_el {
        let fl = v8::Boolean::new(scope, false);
        crate::webidl::html::htmlelem_core::def_own_hidden(
            scope,
            fe,
            "_iframeUnloading",
            fl.into(),
        );
    }
}

webidl_cb!(fn cb_iframe_blank_reset(scope, args) {
    if let Some(f) = read_patch_slot(scope, args.data()).and_then(as_obj) {
        let nl = v8::null(scope);
        crate::webidl::html::htmlelem_core::def_own_hidden(scope, f, "_blankLoadedIn", nl.into());
    }
});

webidl_cb!(fn cb_iframe_blank_load(scope, global, args) -> Option<()> {
    let f = as_obj(args.get(0))?;
    let parent = get_prop(scope, f, "parentNode").unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(prev) = get_prop(scope, f, "_blankLoadedIn") {
        if prev.strict_equals(parent) {
            return None;
        }
    }
    let bk = v8_str(scope, "_blankLoadedIn");
    let _ = call_global(scope, global, "__def", &[f.into(), bk.into(), parent]);
    if let Some(cb) = make_native_fn(scope, cb_iframe_blank_reset, "", 0, Some(f.into())) {
        let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
    }
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
            let ls = v8_str(tc, "load");
            if let Some(ev) = ev_ctor.new_instance(tc, &[ls.into()]) {
                let _ = call_method(tc, f, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            ex
        } else {
            None
        }
    };
    if let Some(ex) = caught {
        let _ = crate::webidl::core::v8_util::priv_call(
            scope,
            global,
            b"diting#g:reportUncaughtError",
            &[ex],
        );
    }
});

pub fn install_iframe_realm(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some((doc_ctor, doc_proto)) = install_iframe_doc_and_xo(scope, global) else {
        return;
    };

    if let Some((win_ctor, win_proto)) =
        build_iface(scope, global, "_IframeWindow", 3, cb_iframe_win_ctor, None)
    {
        let wname = v8_str(scope, "_IframeWindow");
        let _ = global.delete(scope, wname.into());

        let methods: [(&str, i32, i32); 21] = [
            ("postMessage", 2, 0),
            ("setTimeout", 2, 1),
            ("clearTimeout", 1, 2),
            ("setInterval", 2, 3),
            ("clearInterval", 1, 4),
            ("requestAnimationFrame", 1, 5),
            ("getComputedStyle", 1, 6),
            ("matchMedia", 1, 7),
            ("getSelection", 0, 8),
            ("fetch", 2, 9),
            ("close", 0, 10),
            ("focus", 0, 11),
            ("blur", 0, 11),
            ("scrollTo", 2, 12),
            ("scroll", 2, 12),
            ("scrollBy", 2, 13),
            ("resizeTo", 2, 14),
            ("resizeBy", 2, 15),
            ("moveTo", 2, 16),
            ("moveBy", 2, 16),
            ("open", 3, 17),
        ];
        for (name, len, op) in methods {
            let dv = v8::Integer::new(scope, op);
            if let Some(f) = make_native_fn(scope, cb_iframe_win_method, name, len, Some(dv.into()))
            {
                let k = v8_str(scope, name);
                let _ = win_proto.define_own_property(
                    scope,
                    k.into(),
                    f.into(),
                    PropertyAttribute::NONE,
                );
            }
        }
        seal_iface(scope, win_ctor, win_proto);
        let tag_sym = v8::Symbol::get_to_string_tag(scope);
        let win_tag = v8_str(scope, "Window");
        let _ = win_proto.define_own_property(
            scope,
            tag_sym.into(),
            win_tag.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );

        // Prototype chains: _IframeDocument -> Document, Window -> EventTarget, _IframeWindow -> Window
        if let Some(dp) =
            prop_obj(scope, global, "Document").and_then(|c| get_prop(scope, c, "prototype"))
        {
            let _ = doc_proto.set_prototype(scope, dp);
        }
        if let Some(wp) = prop_obj(scope, global, "Window")
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj)
        {
            if let Some(etp) =
                prop_obj(scope, global, "EventTarget").and_then(|c| get_prop(scope, c, "prototype"))
            {
                let _ = wp.set_prototype(scope, etp);
            }
            let _ = win_proto.set_prototype(scope, wp.into());
        }

        install_hidden_val(scope, global, "_IframeDocument", doc_ctor.into());
        install_hidden_val(scope, global, "_IframeWindow", win_ctor.into());
    }

    def_hidden_fn(scope, global, "__iframeBlankLoad", 1, cb_iframe_blank_load);
    super::iframe_registry::install_iframe_viewport_overrides(scope, global);
}
