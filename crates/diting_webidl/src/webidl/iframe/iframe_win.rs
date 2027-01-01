//! Native WebIDL `_IframeWindow`, prototype links, and `__iframeBlankLoad`.
//! Replaces `crates/diting_js/js/iframe_realm.js` (together with `iframe_doc_d1n.rs`).

#[path = "iframe_win_tmpl.rs"]
mod iframe_win_tmpl;

use super::iframe_direct_win::{cb_iframe_win_event_get, cb_iframe_win_event_set};
use super::iframe_doc::install_iframe_doc_and_xo;
use super::iframe_nav::{make_frame_history, make_frame_location};
use super::iframe_win_methods::cb_iframe_win_method;
use super::iframe_win_native::{
    install_iframe_globals_native, install_lazy_iframe_fn, make_iframe_doc_ctor_proxy,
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
pub(super) const PRIV_IFRAME_LOC: &[u8] = b"diting#iframeLoc";
const PRIV_IFRAME_COI_GETTERS: &[u8] = b"diting#g:iframeCoiGetters";
const PRIV_IFRAME_FORCED_CACHE: &[u8] = b"diting#g:iframeForcedCache";
const PRIV_IFRAME_CENSUS_PLAN: &[u8] = b"diting#g:iframeCensusPlan";
pub(crate) const PRIV_TIMER_REALM_WIN: &[u8] = b"diting#timerRealmWin";
pub(crate) const PRIV_TIMER_OWNER_WIN: &[u8] = b"diting#timerOwnerWin";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_iframe_win_ctor, cb_iframe_win_vp, cb_iframe_win_eval, cb_iframe_win_function,
    cb_iframe_win_forced_get, cb_iframe_win_on_get, cb_iframe_win_on_set, cb_iframe_win_method,
    cb_iframe_win_name_get, cb_iframe_win_name_set, cb_iframe_win_loc_get, cb_iframe_win_loc_set,
    cb_post_msg_microtask, cb_iframe_blank_load, cb_iframe_blank_reset,
    cb_iframe_css_illegal_ctor, cb_iframe_win_event_get, cb_iframe_win_event_set,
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
    _global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    backing_win: Local<'_, v8::Object>,
) {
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
    let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
    desc.set_enumerable(true);
    desc.set_configurable(true);
    let nk = crate::webidl::core::v8_util::istr(scope, b"name");
    let _ = target.define_property(scope, nk.into(), &desc);
}

pub(crate) fn install_window_location_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    backing_win: Local<'_, v8::Object>,
) {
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
    let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
    desc.set_enumerable(true);
    desc.set_configurable(true);
    let lk = crate::webidl::core::v8_util::istr(scope, b"location");
    let _ = target.define_property(scope, lk.into(), &desc);
}

webidl_cb!(fn cb_iframe_win_vp(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let doc = idx_obj(scope, cfg, 0)?;
    let is_w = cfg
        .get_index(scope, 1)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    let is_outer = cfg
        .get_index(scope, 2)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if is_outer {
        // CSSOM View §4.1: `outerWidth`/`outerHeight` are the client window's
        // outer dimensions (matching `top.outerWidth`/`top.outerHeight`), not
        // the iframe's 300x150 CSS viewport box.
        if let Some(val) = get_prop(scope, global, if is_w { "outerWidth" } else { "outerHeight" })
        {
            rv.set(val);
            return Some(());
        }
    }
    if let Some(de) = get_prop(scope, doc, "documentElement")
        && let Some(ivp) =
            call_global(scope, global, "_ditingIframeViewport", &[de]).and_then(as_obj)
            && let Some(val) = get_prop(scope, ivp, if is_w { "w" } else { "h" }) {
                rv.set(val);
            }
});

pub(crate) use super::iframe_proxy::{eval_code_in_iframe_window, is_iframe_win_live};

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
webidl_cb!(pub(super) fn cb_iframe_win_forced_get(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let kind = idx_i32(scope, cfg, 1).unwrap_or(-1);
    match kind {
        0 => {
            if let Some(gf) = idx_fn(scope, cfg, 0)
                && let Some(r) = gf.call(scope, global.into(), &[]) {
                    rv.set(r);
                    return None;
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
webidl_cb!(pub(super) fn cb_iframe_win_on_get(scope, args, mut rv) {
    let key = args.data();
    let target = super::iframe_context::unwrap_iframe_win(scope, args.this());
    if let Some(m) = priv_get_obj(scope, target, PRIV_FRAME_ON)
        && let Some(v) = m.get(scope, key)
        && !v.is_undefined()
    {
        rv.set(v);
        return;
    }
    rv.set_null();
});

webidl_cb!(pub(super) fn cb_iframe_win_on_set(scope, args) {
    let key = args.data();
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
    let _ = m.set(scope, key, stored);
});

fn define_prop_from_desc_obj(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    kname: Local<'_, v8::Name>,
    d: Local<'_, v8::Object>,
) {
    let vk = crate::webidl::core::v8_util::istr(scope, b"value");
    let en = prop_bool(scope, d, "enumerable");
    let cf = prop_bool(scope, d, "configurable");
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let mut pd = if d.has(scope, vk.into()).unwrap_or(false) {
        let val = d.get(scope, vk.into()).unwrap_or(undef);
        v8::PropertyDescriptor::new_from_value_writable(val, prop_bool(scope, d, "writable"))
    } else {
        let gk = crate::webidl::core::v8_util::istr(scope, b"get");
        let sk = crate::webidl::core::v8_util::istr(scope, b"set");
        let g = d.get(scope, gk.into()).unwrap_or(undef);
        let s = d.get(scope, sk.into()).unwrap_or(undef);
        v8::PropertyDescriptor::new_from_get_set(g, s)
    };
    pd.set_enumerable(en);
    pd.set_configurable(cf);
    v8::tc_scope!(let tc, scope);
    let _ = target.define_property(tc, kname, &pd);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn get_cached_coi_getter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    coi: bool,
) -> Option<Local<'s, v8::Value>> {
    let idx = u32::from(coi);
    let arr = if let Some(a) = priv_get_arr(scope, global, PRIV_IFRAME_COI_GETTERS) {
        a
    } else {
        let a = v8::Array::new(scope, 2);
        for (i, flag) in [(0u32, false), (1u32, true)] {
            let cfg = v8::Array::new(scope, 2);
            let fv = v8::Boolean::new(scope, flag);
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
                crate::webidl::core::bootstrap::mark_native_direct(scope, gf.into(), None);
                a.set_index(scope, i, gf.into());
            }
        }
        priv_set(scope, global, PRIV_IFRAME_COI_GETTERS, a.into());
        a
    };
    arr.get_index(scope, idx).filter(|v| v.is_function())
}

fn install_forced_own_props_cached(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) {
    let cache = if let Some(c) = priv_get_arr(scope, global, PRIV_IFRAME_FORCED_CACHE) {
        c
    } else {
        let own_forced = [
            ("isSecureContext", 0i32),
            ("scrollX", 1),
            ("scrollY", 2),
            ("pageXOffset", 1),
            ("pageYOffset", 2),
        ];
        let c = v8::Array::new(scope, 0);
        let mut out_i = 0u32;
        let vk = crate::webidl::core::v8_util::istr(scope, b"value");
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        for (k, kind) in own_forced {
            let ks = v8_str(scope, k);
            let Some(d) = global
                .get_own_property_descriptor(scope, ks.into())
                .and_then(as_obj)
            else {
                continue;
            };
            let en = prop_bool(scope, d, "enumerable");
            let cf = prop_bool(scope, d, "configurable");
            let flags = i32::from(en) | (i32::from(cf) << 1);
            if d.has(scope, vk.into()).unwrap_or(false) {
                let entry = v8::Array::new(scope, 3);
                let tag0 = v8::Integer::new(scope, 0);
                entry.set_index(scope, 0, tag0.into());
                entry.set_index(scope, 1, ks.into());
                entry.set_index(scope, 2, d.into());
                c.set_index(scope, out_i, entry.into());
                out_i += 1;
            } else {
                let cfg = v8::Array::new(scope, 2);
                let orig_g = get_prop(scope, d, "get").unwrap_or_else(|| v8::null(scope).into());
                let kv = v8::Integer::new(scope, kind);
                cfg.set_index(scope, 0, orig_g);
                cfg.set_index(scope, 1, kv.into());
                let gn = format!("get {k}");
                if let Some(gf) =
                    make_native_fn(scope, cb_iframe_win_forced_get, &gn, 0, Some(cfg.into()))
                {
                    crate::webidl::core::bootstrap::mark_native_direct(scope, gf.into(), None);
                    let sf = get_prop(scope, d, "set").unwrap_or(undef);
                    let entry = v8::Array::new(scope, 5);
                    let tag1 = v8::Integer::new(scope, 1);
                    let fv = v8::Integer::new(scope, flags);
                    entry.set_index(scope, 0, tag1.into());
                    entry.set_index(scope, 1, ks.into());
                    entry.set_index(scope, 2, gf.into());
                    entry.set_index(scope, 3, sf);
                    entry.set_index(scope, 4, fv.into());
                    c.set_index(scope, out_i, entry.into());
                    out_i += 1;
                }
            }
        }
        priv_set(scope, global, PRIV_IFRAME_FORCED_CACHE, c.into());
        c
    };
    for i in 0..cache.length() {
        let Some(entry) = crate::webidl::core::v8_util::idx_arr(scope, cache, i) else {
            continue;
        };
        let Some(kv) = entry.get_index(scope, 1) else {
            continue;
        };
        let Ok(kname) = Local::<v8::Name>::try_from(kv) else {
            continue;
        };
        if this.has_own_property(scope, kname).unwrap_or(false) {
            continue;
        }
        match idx_i32(scope, entry, 0).unwrap_or(-1) {
            0 => {
                if let Some(d) = idx_obj(scope, entry, 2) {
                    define_prop_from_desc_obj(scope, this, kname, d);
                }
            }
            1 => {
                if let (Some(gf), Some(sf)) = (entry.get_index(scope, 2), entry.get_index(scope, 3))
                {
                    let flags = idx_i32(scope, entry, 4).unwrap_or(3);
                    let mut pd = v8::PropertyDescriptor::new_from_get_set(gf, sf);
                    pd.set_enumerable((flags & 1) != 0);
                    pd.set_configurable((flags & 2) != 0);
                    v8::tc_scope!(let tc, scope);
                    let _ = this.define_property(tc, kname, &pd);
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                }
            }
            _ => {}
        }
    }
}

fn install_census_parity_cached(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    same_origin_with_top: bool,
) {
    let frame_names_opt = priv_get_arr(scope, global, b"diting#g:frame_own_names");
    let plan_entries = if let Some(names) = frame_names_opt {
        let nlen = names.length();
        let cached = priv_get_arr(scope, global, PRIV_IFRAME_CENSUS_PLAN).and_then(|p| {
            let saved_len = p.get_index(scope, 0)?.uint32_value(scope)?;
            (saved_len == nlen).then(|| crate::webidl::core::v8_util::idx_arr(scope, p, 1))?
        });
        if let Some(entries) = cached {
            entries
        } else {
            let entries = v8::Array::new(scope, 0);
            let mut out_i = 0u32;
            let vk = crate::webidl::core::v8_util::istr(scope, b"value");
            let mut protos: Vec<Local<v8::Object>> = Vec::with_capacity(8);
            let mut cur = this.get_prototype(scope);
            for _ in 0..64 {
                let Some(po) = cur.and_then(as_obj) else {
                    break;
                };
                protos.push(po);
                cur = po.get_prototype(scope);
            }
            let mut kbuf = [0u8; 64];
            for i in 0..nlen {
                let Some(kv) = names.get_index(scope, i) else {
                    continue;
                };
                let Ok(kstr) = Local::<v8::String>::try_from(kv) else {
                    continue;
                };
                let kname: Local<v8::Name> = kstr.into();
                let owned;
                let ks: &str = match crate::dom_wrapper::v8_str_ascii_fast(scope, kstr, &mut kbuf) {
                    Some(s) => s,
                    None => {
                        owned = kstr.to_rust_string_lossy(scope);
                        &owned
                    }
                };
                if ks == "constructor"
                    || ks.starts_with('_')
                    || ks.contains("diting")
                    || ks.contains("Diting")
                    || crate::webidl::finalize::finalize_sweeps::is_ecmascript_intrinsic_global(ks)
                {
                    continue;
                }
                let is_so_sensitive = matches!(
                    ks,
                    "screen"
                        | "devicePixelRatio"
                        | "crypto"
                        | "console"
                        | "chrome"
                        | "navigator"
                        | "performance"
                );
                if !is_so_sensitive && this.has_own_property(scope, kname).unwrap_or(false) {
                    continue;
                }
                if ks.starts_with("on")
                    && !protos.iter().any(|po| {
                        po.get_own_property_descriptor(scope, kname)
                            .and_then(as_obj)
                            .is_some()
                    })
                    && let Some(md) = global
                        .get_own_property_descriptor(scope, kname)
                        .and_then(as_obj)
                    && !md.has(scope, vk.into()).unwrap_or(false)
                {
                    let gn = format!("get {ks}");
                    let sn = format!("set {ks}");
                    if let (Some(gf), Some(sf)) = (
                        make_native_fn(scope, cb_iframe_win_on_get, &gn, 0, Some(kv)),
                        make_native_fn(scope, cb_iframe_win_on_set, &sn, 1, Some(kv)),
                    ) {
                        crate::webidl::core::bootstrap::mark_native_direct(scope, gf.into(), None);
                        crate::webidl::core::bootstrap::mark_native_direct(scope, sf.into(), None);
                        let flags = i32::from(prop_bool(scope, md, "enumerable"))
                            | (i32::from(prop_bool(scope, md, "configurable")) << 1);
                        let row = v8::Array::new(scope, 5);
                        let t0 = v8::Integer::new(scope, 0);
                        let fv = v8::Integer::new(scope, flags);
                        row.set_index(scope, 0, t0.into());
                        row.set_index(scope, 1, kv);
                        row.set_index(scope, 2, gf.into());
                        row.set_index(scope, 3, sf.into());
                        row.set_index(scope, 4, fv.into());
                        entries.set_index(scope, out_i, row.into());
                        out_i += 1;
                        continue;
                    }
                }
                let row = v8::Array::new(scope, 3);
                let t1 = v8::Integer::new(scope, 1);
                let is_perf = v8::Integer::new(scope, i32::from(ks == "performance"));
                row.set_index(scope, 0, t1.into());
                row.set_index(scope, 1, kv);
                row.set_index(scope, 2, is_perf.into());
                entries.set_index(scope, out_i, row.into());
                out_i += 1;
            }
            let plan = v8::Array::new(scope, 2);
            let lv = v8::Integer::new_from_unsigned(scope, nlen);
            plan.set_index(scope, 0, lv.into());
            plan.set_index(scope, 1, entries.into());
            priv_set(scope, global, PRIV_IFRAME_CENSUS_PLAN, plan.into());
            entries
        }
    } else {
        let Some(names) = global.get_own_property_names(scope, Default::default()) else {
            return;
        };
        let mut protos: Vec<Local<v8::Object>> = Vec::with_capacity(8);
        let mut cur = this.get_prototype(scope);
        for _ in 0..64 {
            let Some(po) = cur.and_then(as_obj) else {
                break;
            };
            protos.push(po);
            cur = po.get_prototype(scope);
        }
        let vk = crate::webidl::core::v8_util::istr(scope, b"value");
        for i in 0..names.length() {
            let Some(kv) = names.get_index(scope, i) else {
                continue;
            };
            let Ok(kname) = Local::<v8::Name>::try_from(kv) else {
                continue;
            };
            let ks = kv.to_rust_string_lossy(scope);
            if ks == "constructor"
                || ks.starts_with('_')
                || ks.contains("diting")
                || ks.contains("Diting")
                || (!same_origin_with_top && ks == "performance")
                || crate::webidl::finalize::finalize_sweeps::is_ecmascript_intrinsic_global(&ks)
                || this.has_own_property(scope, kname).unwrap_or(false)
            {
                continue;
            }
            let desc_opt = protos.iter().find_map(|po| {
                po.get_own_property_descriptor(scope, kname)
                    .and_then(as_obj)
            });
            if let Some(d) = desc_opt {
                define_prop_from_desc_obj(scope, this, kname, d);
            } else if let Some(md) = global
                .get_own_property_descriptor(scope, kname)
                .and_then(as_obj)
            {
                if ks.starts_with("on") && !md.has(scope, vk.into()).unwrap_or(false) {
                    let gn = format!("get {ks}");
                    let sn = format!("set {ks}");
                    if let (Some(gf), Some(sf)) = (
                        make_native_fn(scope, cb_iframe_win_on_get, &gn, 0, Some(kv)),
                        make_native_fn(scope, cb_iframe_win_on_set, &sn, 1, Some(kv)),
                    ) {
                        crate::webidl::core::bootstrap::mark_native_direct(scope, gf.into(), None);
                        crate::webidl::core::bootstrap::mark_native_direct(scope, sf.into(), None);
                        let mut pd = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
                        pd.set_enumerable(prop_bool(scope, md, "enumerable"));
                        pd.set_configurable(prop_bool(scope, md, "configurable"));
                        v8::tc_scope!(let tc, scope);
                        let _ = this.define_property(tc, kname, &pd);
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                        }
                    }
                } else if let Some(val_fn) = md.get(scope, vk.into()).and_then(as_fn) {
                    let mut attrs = PropertyAttribute::NONE;
                    if !prop_bool(scope, md, "writable") {
                        attrs = attrs | PropertyAttribute::READ_ONLY;
                    }
                    if !prop_bool(scope, md, "enumerable") {
                        attrs = attrs | PropertyAttribute::DONT_ENUM;
                    }
                    if !prop_bool(scope, md, "configurable") {
                        attrs = attrs | PropertyAttribute::DONT_DELETE;
                    }
                    install_lazy_iframe_fn(scope, global, this, val_fn, kname, attrs);
                } else {
                    define_prop_from_desc_obj(scope, this, kname, md);
                }
            }
        }
        return;
    };

    let mut protos: Vec<Local<v8::Object>> = Vec::new();
    let vk = crate::webidl::core::v8_util::istr(scope, b"value");
    for i in 0..plan_entries.length() {
        let Some(row) = crate::webidl::core::v8_util::idx_arr(scope, plan_entries, i) else {
            continue;
        };
        let Some(kv) = row.get_index(scope, 1) else {
            continue;
        };
        let Ok(kname) = Local::<v8::Name>::try_from(kv) else {
            continue;
        };
        if this.has_own_property(scope, kname).unwrap_or(false) {
            continue;
        }
        match idx_i32(scope, row, 0).unwrap_or(-1) {
            0 => {
                if let (Some(gf), Some(sf)) = (row.get_index(scope, 2), row.get_index(scope, 3)) {
                    let flags = idx_i32(scope, row, 4).unwrap_or(3);
                    let mut pd = v8::PropertyDescriptor::new_from_get_set(gf, sf);
                    pd.set_enumerable((flags & 1) != 0);
                    pd.set_configurable((flags & 2) != 0);
                    v8::tc_scope!(let tc, scope);
                    let _ = this.define_property(tc, kname, &pd);
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                }
            }
            1 => {
                if !same_origin_with_top && idx_i32(scope, row, 2).unwrap_or(0) != 0 {
                    continue;
                }
                if protos.is_empty() {
                    let mut cur = this.get_prototype(scope);
                    for _ in 0..64 {
                        let Some(po) = cur.and_then(as_obj) else {
                            break;
                        };
                        protos.push(po);
                        cur = po.get_prototype(scope);
                    }
                }
                let desc_opt = protos.iter().find_map(|po| {
                    po.get_own_property_descriptor(scope, kname)
                        .and_then(as_obj)
                });
                if let Some(d) = desc_opt {
                    define_prop_from_desc_obj(scope, this, kname, d);
                } else if let Some(md) = global
                    .get_own_property_descriptor(scope, kname)
                    .and_then(as_obj)
                {
                    if let Some(val_fn) = md.get(scope, vk.into()).and_then(as_fn) {
                        let mut attrs = PropertyAttribute::NONE;
                        if !prop_bool(scope, md, "writable") {
                            attrs = attrs | PropertyAttribute::READ_ONLY;
                        }
                        if !prop_bool(scope, md, "enumerable") {
                            attrs = attrs | PropertyAttribute::DONT_ENUM;
                        }
                        if !prop_bool(scope, md, "configurable") {
                            attrs = attrs | PropertyAttribute::DONT_DELETE;
                        }
                        install_lazy_iframe_fn(scope, global, this, val_fn, kname, attrs);
                    } else {
                        define_prop_from_desc_obj(scope, this, kname, md);
                    }
                }
            }
            _ => {}
        }
    }
}

webidl_cb!(fn cb_iframe_win_ctor(scope, global, args, mut rv) {
    crate::dom_wrapper::mark_child_iframes_present(scope);
    let raw_this = args.this();
    let fast_pair = raw_this
        .get_prototype(scope)
        .and_then(as_obj)
        .and_then(|wp| iframe_win_tmpl::instantiate_iframe_win(scope, global, wp));
    let (this, fast_init) = match fast_pair {
        Some((obj, init)) => (obj, Some(init)),
        None => (raw_this, None),
    };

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
    let rid = super::iframe_proto::ensure_win_realm_id(scope, this);
    if let Some(dobj) = as_obj(doc) {
        super::iframe_doc::def_own_val(scope, global, dobj, "_win", this.into());
        super::iframe_proto::set_doc_realm_id(scope, dobj, rid);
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
    let parent_el_opt = super::iframe_nav::frame_el_of_win(scope, raw_parent_win);
    let parent_is_aux_tree = !parent_is_top
        && (prop_bool(scope, raw_parent_win, "__ditingAuxPopup")
            || parent_el_opt.is_some_and(|pe| prop_bool(scope, pe, "_isAuxPopup"))
            || prop_obj(scope, raw_parent_win, "top").is_some_and(|t| {
                super::iframe_proxy::unwrap_window_proxy_el(scope, global, t)
                    .is_some_and(|fe| prop_bool(scope, fe, "_isAuxPopup"))
                    || (!t.is_proxy() && prop_bool(scope, t, "__ditingAuxPopup"))
            }));
    let parent_face_opt = (!parent_is_top)
        .then(|| {
            parent_el_opt
                .and_then(|pe| super::iframe_proxy::frame_window_face_for(scope, global, pe))
        })
        .flatten();
    let parent_val: Local<v8::Value> = if parent_is_top {
        if same_origin_with_top {
            global.into()
        } else {
            super::iframe_proxy::top_xo_window_proxy(scope, global)
                .unwrap_or_else(|| global.into())
        }
    } else if same_origin_with_parent {
        if parent_is_aux_tree || same_origin_with_top {
            parent_face_opt.unwrap_or_else(|| raw_parent_win.into())
        } else {
            raw_parent_win.into()
        }
    } else {
        super::iframe_proxy::ensure_xo_window_proxy(scope, global, parent_el_opt, raw_parent_win)
            .unwrap_or_else(|| raw_parent_win.into())
    };
    let top_val: Local<v8::Value> = if parent_is_aux_tree {
        if prop_bool(scope, raw_parent_win, "__ditingAuxPopup")
            || parent_el_opt.is_some_and(|pe| prop_bool(scope, pe, "_isAuxPopup"))
        {
            parent_val
        } else {
            get_prop(scope, raw_parent_win, "top").unwrap_or(parent_val)
        }
    } else if same_origin_with_top {
        global.into()
    } else {
        super::iframe_proxy::top_xo_window_proxy(scope, global).unwrap_or_else(|| global.into())
    };
    set_prop(scope, this, "top", top_val);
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
        crate::webidl::perf::navigator_subs::install_iframe_navigator_with_locks(
            scope, global, this,
        );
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

    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    for (prop, gname, is_w, is_outer) in [
        (b"innerWidth" as &[u8], "get innerWidth", true, false),
        (b"innerHeight", "get innerHeight", false, false),
        (b"outerWidth", "get outerWidth", true, true),
        (b"outerHeight", "get outerHeight", false, true),
    ] {
        let cfg = v8::Array::new(scope, 3);
        cfg.set_index(scope, 0, doc);
        let bw = v8::Boolean::new(scope, is_w);
        cfg.set_index(scope, 1, bw.into());
        let bo = v8::Boolean::new(scope, is_outer);
        cfg.set_index(scope, 2, bo.into());
        if let Some(gf) = make_native_fn(scope, cb_iframe_win_vp, gname, 0, Some(cfg.into())) {
            crate::webidl::core::bootstrap::mark_native_direct(scope, gf.into(), None);
            let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), undef_v);
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let pk = crate::webidl::core::v8_util::istr(scope, prop);
            let _ = this.define_property(scope, pk.into(), &desc);
        }
    }

    let loc = make_frame_location(scope, global, this, owner_el);
    priv_set(scope, this, PRIV_IFRAME_LOC, loc.into());
    install_window_location_accessor(scope, global, this, this);
    let origin_s = super::iframe_nav::window_origin(scope, global, Some(this), "null");
    set_prop_str(scope, this, "origin", &origin_s);
    {
        let coi = super::iframe_nav::compute_iframe_coi(scope, global, owner_el, &origin_s);
        if let Some(perf_obj) = prop_obj(scope, this, "performance") {
            crate::webidl::perf::perf_api::set_perf_coi(scope, global, perf_obj, coi);
        }
        if let Some(gf) = get_cached_coi_getter(scope, global, coi) {
            let mut desc = v8::PropertyDescriptor::new_from_get_set(gf, undef_v);
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let ck = crate::webidl::core::v8_util::istr(scope, b"crossOriginIsolated");
            let _ = this.define_property(scope, ck.into(), &desc);
        }
    }
    if let Some(cer_ctor) = prop_fn(scope, global, "CustomElementRegistry")
        && let Some(fresh_cer) = cer_ctor.new_instance(scope, &[]) {
            set_prop(scope, fresh_cer, "_ownerDoc", doc);
            crate::webidl::dom::domcore_node::raise_foreign_doc_state(
                scope,
                global,
                crate::webidl::dom::domcore_node::FOREIGN_DOC_DETACHED,
            );
            set_prop(scope, this, "customElements", fresh_cer.into());
            if let Some(dobj) = as_obj(doc) {
                super::iframe_doc::def_own_val(
                    scope,
                    global,
                    dobj,
                    "_customElementRegistry",
                    fresh_cer.into(),
                );
            }
        }
    crate::webidl::storage::storage_api::install_window_storage_accessors(scope, global, this);
    if let Some(idb) =
        crate::webidl::storage::idb_factory::make_window_idb_factory(scope, global, this)
    {
        set_prop(scope, this, "indexedDB", idb.into());
    }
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

    if let Some(ref init) = fast_init {
        iframe_win_tmpl::finish_iframe_win_fast_props(scope, this, init, same_origin_with_top);
        if super::iframe_xo_parity::is_touch_enabled(scope, global) {
            super::iframe_xo_parity::install_win_touch_handlers(scope, this);
        }
    } else {
        {
            // Copy snapshot frame globals with per-iframe function/constructor
            // isolation so iframe realm patches (e.g. Symbol.hasInstance on
            // HTMLIFrameElement / Array) never mutate or recurse into host globals.
            if let Some(fg) = priv_get_arr(scope, global, b"diting#g:frame_globals") {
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
                    .and_then(as_obj)
                {
                    let sub_proto =
                        super::iframe_proto::win_child_proto(scope, global, this, main_proto);
                    super::iframe_proto::set_child_proto_ctor_if_not_busy(
                        scope,
                        sub_proto,
                        css_ctor.into(),
                    );
                    let pk = v8_str(scope, "prototype");
                    let _ = css_ctor.set(scope, pk.into(), sub_proto.into());
                }
                set_prop(scope, this, "CSSStyleSheet", css_ctor.into());
            }

            // Forced own properties + census parity (cached per realm on `global`).
            install_forced_own_props_cached(scope, global, this);
            install_census_parity_cached(scope, global, this, same_origin_with_top);
            if super::iframe_xo_parity::is_touch_enabled(scope, global) {
                super::iframe_xo_parity::install_win_touch_handlers(scope, this);
            }
        }

        for cname in ["Text", "Comment"] {
            if let Some(base_c) = prop_obj(scope, global, cname)
                && let Some(proxied) = make_iframe_doc_ctor_proxy(scope, global, base_c, this)
            {
                set_prop(scope, this, cname, proxied);
            }
        }
        let iframe_dp = crate::webidl::dom::domparser::make_iframe_domparser(scope, this);
        set_prop(scope, this, "DOMParser", iframe_dp.into());

        // Per-iframe CSSOM sub-realm constructors (`getComputedStyle-realm.html`,
        // `insertRule-across-context.html`, Zone.js isolation) backed by full
        // realm-local mirror prototypes so `Object.getPrototypeOf(style)` and
        // `rule.constructor` reflect the owning iframe's realm without sharing
        // parent-window WebIDL prototypes.
        let tr = v8::Boolean::new(scope, true);
        for css_iface in ["CSSStyleDeclaration", "CSSRule", "CSSStyleRule"] {
            if let Some(main_proto) = prop_obj(scope, global, css_iface)
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(as_obj)
                && let Some(sub_ctor) =
                    make_native_fn(scope, cb_iframe_css_illegal_ctor, css_iface, 0, None)
            {
                let sub_proto =
                    super::iframe_proto::win_child_proto(scope, global, this, main_proto);
                let ik = v8_str(scope, "_isChildRealmCtor");
                let _ = sub_ctor.define_own_property(
                    scope,
                    ik.into(),
                    tr.into(),
                    PropertyAttribute::READ_ONLY
                        | PropertyAttribute::DONT_ENUM
                        | PropertyAttribute::DONT_DELETE,
                );
                super::iframe_proto::set_child_proto_ctor_if_not_busy(
                    scope,
                    sub_proto,
                    sub_ctor.into(),
                );
                super::iframe_proto::mark_win_free_ctor(scope, sub_ctor.into(), sub_proto);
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

    // Isolate this iframe window, document, per-window singletons, and any
    // initial DOM nodes created during `_IframeDocument` construction onto
    // `this`'s realm-local WebIDL prototype mirrors.
    super::iframe_proto::reproto_host_obj_to_iframe(scope, global, this, this);
    if let Some(dobj) = as_obj(doc) {
        super::iframe_proto::reproto_host_obj_to_iframe(scope, global, this, dobj);
        super::iframe_proto::reproto_iframe_doc_initial_nodes(scope, global, this, dobj);
    }
    super::iframe_proto::reproto_host_obj_to_iframe(scope, global, this, loc);
    super::iframe_proto::reproto_host_obj_to_iframe(scope, global, this, hist);
    super::iframe_proto::reproto_host_obj_to_iframe(scope, global, this, fnav);
    if let Some(cer) = prop_obj(scope, this, "customElements") {
        super::iframe_proto::reproto_host_obj_to_iframe(scope, global, this, cer);
    }
    if let Some(idb) = prop_obj(scope, this, "indexedDB") {
        super::iframe_proto::reproto_host_obj_to_iframe(scope, global, this, idb);
    }

    rv.set(this.into());
});

webidl_cb!(pub(super) fn cb_iframe_css_illegal_ctor(scope) {
    crate::webidl::core::convert::throw_type_error(scope, "Illegal constructor");
});

webidl_cb!(pub(super) fn cb_post_msg_microtask(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let tag = idx_i32(scope, cfg, 0).unwrap_or(-1);
    let target_win = idx_obj(scope, cfg, 1)?;
    if !is_iframe_win_live(scope, target_win) {
        return None;
    }
    let is_xo = super::iframe_context::is_win_xo_or_sb(scope, target_win);
    let saved = super::iframe_nav::swap_incumbent_window(scope, global, target_win.into());
    let (caught, term) = {
        v8::tc_scope!(let tc, scope);
        let _xo_guard = crate::realm_state::enter_xo_child_guard(tc, is_xo);
        match tag {
            0 => {
                if let Some(ev) = cfg.get_index(tc, 2) {
                    let et =
                        super::iframe_proxy::event_target_for_iframe_win(tc, global, target_win);
                    let _ = call_method(tc, et, "dispatchEvent", &[ev]);
                }
            }
            1 => {
                if let Some(cb) = idx_fn(tc, cfg, 2) {
                    let argc = args.length().max(0) as usize;
                    let mut call_args = Vec::with_capacity(argc);
                    for i in 0..argc {
                        call_args.push(args.get(i as i32));
                    }
                    let recv = super::iframe_context::existing_child_global_for_win(tc, target_win)
                        .unwrap_or(target_win);
                    rv_opt(&mut rv, cb.call(tc, recv.into(), &call_args));
                }
            }
            2 => {
                if let Some(code_v) = cfg.get_index(tc, 2) {
                    let code_s = code_v
                        .to_string(tc)
                        .map(|s| s.to_rust_string_lossy(tc))
                        .unwrap_or_default();
                    let get_s = |s: &mut v8::PinScope<'_, '_>, idx: u32| -> String {
                        cfg.get_index(s, idx)
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(s))
                            .unwrap_or_default()
                    };
                    let base_url = get_s(tc, 3);
                    let nonce = get_s(tc, 4);
                    let credentials = get_s(tc, 5);
                    let referrer_policy = get_s(tc, 6);
                    let opaque_base = cfg
                        .get_index(tc, 7)
                        .is_some_and(|v| v.boolean_value(tc));
                    let host_opts = if !base_url.is_empty()
                        || !nonce.is_empty()
                        || !credentials.is_empty()
                        || !referrer_policy.is_empty()
                        || opaque_base
                    {
                        Some(diting_runtime::modules::ScriptHostOptions {
                            base_url: base_url.clone(),
                            nonce,
                            credentials,
                            referrer_policy,
                            opaque_base,
                        })
                    } else {
                        None
                    };
                    let url_opt = (!base_url.is_empty() && !opaque_base).then_some(base_url.as_str());
                    rv_opt(
                        &mut rv,
                        super::iframe_proxy::exec_script_in_iframe_window_with_options(
                            tc,
                            global,
                            target_win,
                            &code_s,
                            url_opt,
                            host_opts.as_ref(),
                        ),
                    );
                }
            }
            _ => {}
        }
        let t = tc.has_terminated() || tc.is_execution_terminating();
        let ex = if t {
            if tc.has_caught() {
                let _ = tc.rethrow();
            }
            None
        } else if tc.has_caught() {
            let e = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            e
        } else {
            None
        };
        (ex, t)
    };
    if !term {
        super::iframe_nav::restore_incumbent_window(scope, global, saved);
        if let Some(ex) = caught { scope.throw_exception(ex); }
    }
});

pub(crate) fn wrap_iframe_timer_cb<'s>(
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
        let captured = crate::document::capture_active_script_options(scope);
        let cfg = v8::Array::new(scope, 8);
        let k2 = v8::Integer::new(scope, 2);
        cfg.set_index(scope, 0, k2.into());
        cfg.set_index(scope, 1, win.into());
        cfg.set_index(scope, 2, code_v);
        if let Some(opts) = captured {
            let bu = v8_str(scope, &opts.base_url);
            let nc = v8_str(scope, &opts.nonce);
            let cr = v8_str(scope, &opts.credentials);
            let rp = v8_str(scope, &opts.referrer_policy);
            let op = v8::Boolean::new(scope, opts.opaque_base);
            cfg.set_index(scope, 3, bu.into());
            cfg.set_index(scope, 4, nc.into());
            cfg.set_index(scope, 5, cr.into());
            cfg.set_index(scope, 6, rp.into());
            cfg.set_index(scope, 7, op.into());
        }
        return make_native_fn(scope, cb_post_msg_microtask, "", 0, Some(cfg.into())).map(|f| {
            priv_set(scope, f.into(), PRIV_TIMER_REALM_WIN, win.into());
            priv_set(scope, f.into(), PRIV_TIMER_OWNER_WIN, win.into());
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
                priv_set(scope, f.into(), PRIV_TIMER_OWNER_WIN, win.into());
                let realm_w = cb_realm_win.unwrap_or_else(|| Local::new(scope, win));
                priv_set(scope, f.into(), PRIV_TIMER_REALM_WIN, realm_w.into());
                f.into()
            })
            .unwrap_or(cb),
    )
}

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
            diting_runtime::tc_reset_safe!(tc);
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
            diting_runtime::tc_reset_safe!(tc);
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
    if let Some(prev) = get_prop(scope, f, "_blankLoadedIn")
        && prev.strict_equals(parent) {
            return None;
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
            diting_runtime::tc_reset_safe!(tc);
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
        super::iframe_direct_win::install_iframe_win_event_accessor(scope, win_proto);
        seal_iface(scope, win_ctor, win_proto);
        let tag_sym = v8::Symbol::get_to_string_tag(scope);
        let win_tag = v8_str(scope, "Window");
        let _ = win_proto.define_own_property(
            scope,
            tag_sym.into(),
            win_tag.into(),
            PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
        );

        // Prototype chains: _IframeDocument -> HTMLDocument -> Document, Window -> EventTarget, _IframeWindow -> Window
        if let Some(dp) = prop_obj(scope, global, "HTMLDocument")
            .or_else(|| prop_obj(scope, global, "Document"))
            .and_then(|c| get_prop(scope, c, "prototype"))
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
