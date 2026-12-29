//! Screen/VisualViewport and CDP emulation knobs.
//!
//! Replaces `screen_viewport.js` and `cdp_emulation.js`.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{priv_call, priv_get, priv_get_bool};
use v8::{self, Local};

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_illegal_ctor, cb_scr_getter, cb_scr_orient_type_get, cb_scr_orient_angle_get,
    cb_scr_onchange_get, cb_scr_onchange_set, cb_screen_apply, cb_screen_override,
    cb_vv_slot_get, cb_vv_page_get, cb_vv_on_get, cb_vv_on_set, cb_make_visual_viewport,
    cb_vp_metric_get, cb_vp_metric_set, cb_win_vp_dim_get, cb_install_vp_accessors,
    cb_cdp_set_persona, cb_cdp_emulation_dispatch,
);

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_f64, priv_get_obj, priv_set, prop_arr, prop_fn, prop_obj,
    read_slot_obj, set_prop_bool, set_prop_i32, webidl_cb,
};

const PRIV_SCREEN: &[u8] = b"diting#screen";
pub(crate) const PRIV_VISUAL_VIEWPORT: &[u8] = b"diting#visual_viewport";
const PRIV_VV_HANDLERS: &[u8] = b"diting#vv_handlers";

use crate::webidl::core::v8_util::define_hidden_live_accessor;

// ============================================================================
// 2. screen_viewport.js
// ============================================================================

#[rustfmt::skip]
const SCR_KEYS: &[&str] = &[
    "width", "height", "availWidth", "availHeight", "colorDepth", "pixelDepth", "availTop",
    "availLeft", "isExtended", "orientation",
];

const VV_KEYS: &[&str] = &["offsetLeft", "offsetTop", "scale", "width", "height"];
const VP_METRIC_KEYS: &[&str] = &["__vpW", "__vpH", "__vpOW", "__vpOH"];

webidl_cb!(fn cb_illegal_ctor(scope, args) {
    let nt_name = as_obj(args.new_target())
        .and_then(|o| get_prop(scope, o, "name"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "?".to_string());
    throw_type_error(
        scope,
        &format!("Failed to construct '{nt_name}': Illegal constructor"),
    );
});

webidl_cb!(fn cb_scr_getter(scope, global, args, mut rv) {
    if !priv_get_bool(scope, args.this(), PRIV_SCREEN) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = packed >> 4;
    let idx = (packed & 0xF) as usize;
    let Some(&key) = SCR_KEYS.get(idx) else {
        return;
    };
    if let Some(store) = read_slot_obj(scope, global, slot)
        .and_then(|st| get_prop(scope, st, "store"))
        .and_then(as_obj)
    {
        rv_opt(&mut rv, get_prop(scope, store, key));
    }
});

webidl_cb!(fn cb_scr_orient_type_get(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let val = read_slot_obj(scope, global, slot)
        .and_then(|st| get_prop(scope, st, "store"))
        .and_then(as_obj)
        .and_then(|store| get_prop(scope, store, "orientType"))
        .unwrap_or_else(|| v8_str(scope, "landscape-primary").into());
    rv.set(val);
});

webidl_cb!(fn cb_scr_orient_angle_get(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let val = read_slot_obj(scope, global, slot)
        .and_then(|st| get_prop(scope, st, "store"))
        .and_then(as_obj)
        .and_then(|store| get_prop(scope, store, "orientAngle"))
        .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
    rv.set(val);
});

webidl_cb!(fn cb_scr_onchange_get(scope, args, mut rv) {
    let v = get_prop(scope, args.this(), "_onchange")
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(v);
});

webidl_cb!(fn cb_scr_onchange_set(scope, args) {
    let val = args.get(0);
    let coerced: Local<v8::Value> = if val.is_function() {
        val
    } else {
        v8::null(scope).into()
    };
    let k = v8_str(scope, "_onchange");
    let _ =
        args.this()
            .define_own_property(scope, k.into(), coerced, v8::PropertyAttribute::DONT_ENUM);
    crate::native::event_target::sync_on_handler_listener(scope, args.this(), "change", coerced);
});

fn scr_set_panel(
    scope: &mut v8::PinScope<'_, '_>,
    store: Local<'_, v8::Object>,
    w: f64,
    h: f64,
    free: f64,
) {
    let wv = v8::Number::new(scope, w);
    let hv = v8::Number::new(scope, h);
    let fv = v8::Number::new(scope, free);
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, store, "width", wv.into());
    set_prop(scope, store, "height", hv.into());
    set_prop(scope, store, "availWidth", wv.into());
    set_prop(scope, store, "availHeight", fv.into());
    set_prop(scope, store, "availTop", z.into());
    set_prop(scope, store, "availLeft", z.into());
}

webidl_cb!(fn cb_screen_apply(scope, global, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let st = read_slot_obj(scope, global, slot)?;
    let store = prop_obj(scope, st, "store")?;
    let sw = args.get(0).number_value(scope).unwrap_or(1920.0);
    let sh = args.get(1).number_value(scope).unwrap_or(1080.0);
    let mobile = args.get(2).boolean_value(scope);
    let avail_h = if mobile { sh } else { sh - 40.0 };
    scr_set_panel(scope, store, sw, sh, avail_h);
    let orient_s = if sw >= sh {
        "landscape-primary"
    } else {
        "portrait-primary"
    };
    let ov = v8_str(scope, orient_s);
    set_prop(scope, store, "orientType", ov.into());
    set_prop_i32(scope, store, "orientAngle", 0);
    set_prop(scope, st, "ownOrient", ov.into());
    set_prop_bool(scope, st, "ownMobile", mobile);
    let own = v8::Array::new(scope, 2);
    let sw_v = v8::Number::new(scope, sw);
    let sh_v = v8::Number::new(scope, sh);
    own.set_index(scope, 0, sw_v.into());
    own.set_index(scope, 1, sh_v.into());
    set_prop(scope, st, "own", own.into());
});

webidl_cb!(fn cb_screen_override(scope, global, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let st = read_slot_obj(scope, global, slot)?;
    let store = prop_obj(scope, st, "store")?;
    if !args.get(0).is_undefined() {
        let w = args.get(0).number_value(scope).unwrap_or(0.0);
        let h = args.get(1).number_value(scope).unwrap_or(0.0);
        scr_set_panel(scope, store, w, h, h);
    } else if let Some(own) = prop_arr(scope, st, "own") {
        let ow = idx_f64(scope, own, 0).unwrap_or(1920.0);
        let oh = idx_f64(scope, own, 1).unwrap_or(1080.0);
        let own_mobile = get_prop(scope, st, "ownMobile")
            .is_some_and(|v| v.boolean_value(scope));
        scr_set_panel(scope, store, ow, oh, if own_mobile { oh } else { oh - 40.0 });
    }
    let t_arg = args.get(2);
    let has_t = !t_arg.is_null_or_undefined() && t_arg.boolean_value(scope);
    let t_val = if has_t {
        t_arg
    } else {
        get_prop(scope, st, "ownOrient")
            .unwrap_or_else(|| v8_str(scope, "landscape-primary").into())
    };
    set_prop(scope, store, "orientType", t_val);
    let ang = if has_t {
        let a = args.get(3);
        if !a.is_null_or_undefined() && a.boolean_value(scope) {
            a
        } else {
            v8::Integer::new(scope, 0).into()
        }
    } else {
        v8::Integer::new(scope, 0).into()
    };
    set_prop(scope, store, "orientAngle", ang);
});

webidl_cb!(fn cb_vv_slot_get(scope, args, mut rv) {
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_VISUAL_VIEWPORT) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let idx = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let Some(&key) = VV_KEYS.get(idx) else {
        return;
    };
    let default_num = if key == "scale" { 1.0 } else { 0.0 };
    let val = get_prop(scope, st, key)
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or_else(|| v8::Number::new(scope, default_num).into());
    rv.set(val);
});

webidl_cb!(fn cb_vv_page_get(scope, global, args, mut rv) {
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_VISUAL_VIEWPORT) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let is_top = args.data().int32_value(scope).unwrap_or(0) != 0;
    let scroll_prop = if is_top { "scrollY" } else { "scrollX" };
    let off_prop = if is_top { "offsetTop" } else { "offsetLeft" };
    let scroll = get_prop(scope, global, scroll_prop)
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let off = get_prop(scope, st, off_prop)
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    rv.set(v8::Number::new(scope, scroll + off).into());
});

const VV_EVENTS: &[&str] = &["resize", "scroll", "scrollend"];

webidl_cb!(fn cb_vv_on_get(scope, args, mut rv) {
    let this = args.this();
    if priv_get_obj(scope, this, PRIV_VISUAL_VIEWPORT).is_none() {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let Some(&ev) = VV_EVENTS.get(idx) else {
        rv.set_null();
        return;
    };
    let val = priv_get_obj(scope, this, PRIV_VV_HANDLERS)
        .and_then(|h| get_prop(scope, h, ev))
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(val);
});

webidl_cb!(fn cb_vv_on_set(scope, args) {
    let this = args.this();
    if priv_get_obj(scope, this, PRIV_VISUAL_VIEWPORT).is_none() {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let Some(&ev) = VV_EVENTS.get(idx) else {
        return;
    };
    let val = args.get(0);
    let coerced: Local<v8::Value> = if val.is_function() {
        val
    } else {
        v8::null(scope).into()
    };
    let bag = match priv_get_obj(scope, this, PRIV_VV_HANDLERS) {
        Some(o) => o,
        None => {
            let o = v8::Object::new(scope);
            priv_set(scope, this, PRIV_VV_HANDLERS, o.into());
            o
        }
    };
    set_prop(scope, bag, ev, coerced);
    crate::native::event_target::sync_on_handler_listener(scope, this, ev, coerced);
});

fn make_vv_instance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    w: Local<'s, v8::Value>,
    h: Local<'s, v8::Value>,
) -> Local<'s, v8::Object> {
    let vv_proto =
        prop_obj(scope, global, "VisualViewport").and_then(|c| get_prop(scope, c, "prototype"));
    let vv = v8::Object::new(scope);
    if let Some(p) = vv_proto {
        let _ = vv.set_prototype(scope, p);
    }
    let st = v8::Object::new(scope);
    let z = v8::Integer::new(scope, 0);
    let one = v8::Integer::new(scope, 1);
    set_prop(scope, st, "width", w);
    set_prop(scope, st, "height", h);
    set_prop(scope, st, "offsetLeft", z.into());
    set_prop(scope, st, "offsetTop", z.into());
    set_prop(scope, st, "scale", one.into());
    priv_set(scope, vv, PRIV_VISUAL_VIEWPORT, st.into());
    vv
}

fn vv_align_delta(start: f64, size: f64, vp_start: f64, vp_size: f64, mode: &str) -> f64 {
    match mode {
        "start" => start - vp_start,
        "end" => (start + size) - (vp_start + vp_size),
        "center" => (start + size * 0.5) - (vp_start + vp_size * 0.5),
        _ => {
            let end = start + size;
            let vp_end = vp_start + vp_size;
            if start < vp_start && end < vp_end {
                if size > vp_size {
                    end - vp_end
                } else {
                    start - vp_start
                }
            } else if end > vp_end && start > vp_start {
                if size > vp_size {
                    start - vp_start
                } else {
                    end - vp_end
                }
            } else {
                0.0
            }
        }
    }
}

fn dispatch_vv_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    vv: Local<'_, v8::Object>,
    ev_type: &str,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(ev_ctor) =
        get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(tc, ev_type);
        if let Some(ev) = ev_ctor.new_instance(tc, &[ty.into()]) {
            let _ = call_method(tc, vv, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// Scroll the visual viewport (`offsetLeft`/`offsetTop`) when pinch-zoomed
/// (`scale > 1.0`) so `target_rect` (layout-viewport `(top, left, width, height)`)
/// is brought into view per CSSOM View `scrollIntoView()`.
pub(crate) fn scroll_visual_viewport_to_rect(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_rect: (f64, f64, f64, f64),
    block: &str,
    inline: &str,
) {
    let Some(vv) = prop_obj(scope, global, "visualViewport") else {
        return;
    };
    let Some(st) = priv_get_obj(scope, vv, PRIV_VISUAL_VIEWPORT) else {
        return;
    };
    let scale = get_prop(scope, st, "scale")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(1.0);
    if scale <= 1.0 + 1e-6 {
        return;
    }
    let vw = get_prop(scope, global, "innerWidth")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(1280.0);
    let vh = get_prop(scope, global, "innerHeight")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(720.0);
    let vv_w = get_prop(scope, st, "width")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(vw / scale);
    let vv_h = get_prop(scope, st, "height")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(vh / scale);
    let off_x = get_prop(scope, st, "offsetLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let off_y = get_prop(scope, st, "offsetTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let max_ox = (vw - vv_w).max(0.0);
    let max_oy = (vh - vv_h).max(0.0);
    let (et, el, ew, eh) = target_rect;
    let new_ox = (off_x + vv_align_delta(el, ew, off_x, vv_w, inline)).clamp(0.0, max_ox);
    let new_oy = (off_y + vv_align_delta(et, eh, off_y, vv_h, block)).clamp(0.0, max_oy);
    if (new_ox - off_x).abs() > 1e-4 || (new_oy - off_y).abs() > 1e-4 {
        let nx = v8::Number::new(scope, new_ox);
        let ny = v8::Number::new(scope, new_oy);
        set_prop(scope, st, "offsetLeft", nx.into());
        set_prop(scope, st, "offsetTop", ny.into());
        dispatch_vv_event(scope, global, vv, "scroll");
    }
}

/// Apply a native 2-finger pinch-zoom gesture to `window.visualViewport`,
/// updating `scale`, `width`, `height`, `offsetLeft`, `offsetTop`, and firing
/// `"resize"` / `"scroll"` events on `visualViewport` when changed.
pub fn update_visual_viewport_pinch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    is_start: bool,
    p1: (f64, f64),
    p2: (f64, f64),
) {
    let Some(vv) = prop_obj(scope, global, "visualViewport") else {
        return;
    };
    let Some(st) = priv_get_obj(scope, vv, PRIV_VISUAL_VIEWPORT) else {
        return;
    };
    let vw = get_prop(scope, global, "innerWidth")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(1280.0);
    let vh = get_prop(scope, global, "innerHeight")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(720.0);
    let cur_scale = get_prop(scope, st, "scale")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(1.0);
    let cur_ox = get_prop(scope, st, "offsetLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let cur_oy = get_prop(scope, st, "offsetTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);

    let dist = (p2.0 - p1.0).hypot(p2.1 - p1.1);
    let mid_x = (p1.0 + p2.0) * 0.5;
    let mid_y = (p1.1 + p2.1) * 0.5;

    let base_key = b"diting#s:pinch_base";
    let base_obj = priv_get_obj(scope, global, base_key);
    if is_start || base_obj.is_none() {
        let b = v8::Object::new(scope);
        let d_v = v8::Number::new(scope, dist);
        let mx_v = v8::Number::new(scope, mid_x);
        let my_v = v8::Number::new(scope, mid_y);
        let sc_v = v8::Number::new(scope, cur_scale);
        let ox_v = v8::Number::new(scope, cur_ox);
        let oy_v = v8::Number::new(scope, cur_oy);
        set_prop(scope, b, "dist", d_v.into());
        set_prop(scope, b, "midX", mx_v.into());
        set_prop(scope, b, "midY", my_v.into());
        set_prop(scope, b, "scale", sc_v.into());
        set_prop(scope, b, "offX", ox_v.into());
        set_prop(scope, b, "offY", oy_v.into());
        priv_set(scope, global, base_key, b.into());
        if is_start {
            return;
        }
    }
    let Some(b) = priv_get_obj(scope, global, base_key) else {
        return;
    };
    let init_dist = get_prop(scope, b, "dist")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let init_mid_x = get_prop(scope, b, "midX")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(mid_x);
    let init_mid_y = get_prop(scope, b, "midY")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(mid_y);
    let base_scale = get_prop(scope, b, "scale")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(1.0);
    let base_ox = get_prop(scope, b, "offX")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let base_oy = get_prop(scope, b, "offY")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);

    if dist <= 1.0 {
        return;
    }
    let new_scale = if init_dist < 1.0 {
        (base_scale * (1.0 + dist / 150.0)).clamp(1.0, 4.0)
    } else {
        (base_scale * (dist / init_dist)).clamp(1.0, 4.0)
    };
    let new_w = vw / new_scale;
    let new_h = vh / new_scale;
    let anchor_x = base_ox + init_mid_x / base_scale;
    let anchor_y = base_oy + init_mid_y / base_scale;
    let new_ox = (anchor_x - mid_x / new_scale).clamp(0.0, (vw - new_w).max(0.0));
    let new_oy = (anchor_y - mid_y / new_scale).clamp(0.0, (vh - new_h).max(0.0));

    let resized = (new_scale - cur_scale).abs() > 1e-4;
    let scrolled = (new_ox - cur_ox).abs() > 1e-4 || (new_oy - cur_oy).abs() > 1e-4;
    if resized || scrolled {
        let sc_v = v8::Number::new(scope, new_scale);
        let w_v = v8::Number::new(scope, new_w);
        let h_v = v8::Number::new(scope, new_h);
        let ox_v = v8::Number::new(scope, new_ox);
        let oy_v = v8::Number::new(scope, new_oy);
        set_prop(scope, st, "scale", sc_v.into());
        set_prop(scope, st, "width", w_v.into());
        set_prop(scope, st, "height", h_v.into());
        set_prop(scope, st, "offsetLeft", ox_v.into());
        set_prop(scope, st, "offsetTop", oy_v.into());
        if resized {
            dispatch_vv_event(scope, global, vv, "resize");
        }
        if scrolled {
            dispatch_vv_event(scope, global, vv, "scroll");
        }
    }
}

webidl_cb!(fn cb_make_visual_viewport(scope, global, args, mut rv) {
    let vv = make_vv_instance(scope, global, args.get(0), args.get(1));
    rv.set(vv.into());
});

webidl_cb!(fn cb_vp_metric_get(scope, global, args, mut rv) {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = packed >> 4;
    let idx = (packed & 0xF) as usize;
    let Some(&key) = VP_METRIC_KEYS.get(idx) else {
        return;
    };
    rv_opt(&mut rv, read_slot_obj(scope, global, slot).and_then(|st| get_prop(scope, st, key)));
});

webidl_cb!(fn cb_vp_metric_set(scope, global, args) {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = packed >> 4;
    let idx = (packed & 0xF) as usize;
    let Some(&key) = VP_METRIC_KEYS.get(idx) else {
        return;
    };
    if let Some(st) = read_slot_obj(scope, global, slot) {
        set_prop(scope, st, key, args.get(0));
    }
});

webidl_cb!(fn cb_win_vp_dim_get(scope, global, args, mut rv) {
    let this = args.this();
    if !this.strict_equals(global.into())
        && !crate::webidl::core::value_families::is_instance_of_global(
            scope,
            global,
            this.into(),
            "Window",
        )
    {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = packed >> 4;
    let idx = (packed & 0xF) as usize;
    let Some(&key) = VP_METRIC_KEYS.get(idx) else {
        return;
    };
    rv_opt(&mut rv, read_slot_obj(scope, global, slot).and_then(|st| get_prop(scope, st, key)));
});

webidl_cb!(fn cb_install_vp_accessors(scope, global, args) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    for (idx, prop) in ["innerWidth", "innerHeight", "outerWidth", "outerHeight"]
        .iter()
        .enumerate()
    {
        v8::tc_scope!(let tc, scope);
        let packed = v8::Integer::new(tc, (slot << 4) | (idx as i32));
        let g = mk_fn(tc, cb_win_vp_dim_get, prop, 0, packed.into());
        let k = v8_str(tc, prop);
        let mut d = v8::PropertyDescriptor::new_from_get_set(g.into(), v8::undefined(tc).into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let _ = global.define_property(tc, k.into(), &d);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
});

pub fn install_screen_viewport(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    // Screen store
    let orient = v8::Object::new(scope);
    let lp = v8_str(scope, "landscape-primary");
    let z = v8::Integer::new(scope, 0);

    let store = v8::Object::new(scope);
    let n1920 = v8::Integer::new(scope, 1920);
    let n1080 = v8::Integer::new(scope, 1080);
    let n1040 = v8::Integer::new(scope, 1040);
    let n24 = v8::Integer::new(scope, 24);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, store, "width", n1920.into());
    set_prop(scope, store, "height", n1080.into());
    set_prop(scope, store, "availWidth", n1920.into());
    set_prop(scope, store, "availHeight", n1040.into());
    set_prop(scope, store, "colorDepth", n24.into());
    set_prop(scope, store, "pixelDepth", n24.into());
    set_prop(scope, store, "availTop", z.into());
    set_prop(scope, store, "availLeft", z.into());
    set_prop(scope, store, "isExtended", fl.into());
    set_prop(scope, store, "orientation", orient.into());
    set_prop(scope, store, "orientType", lp.into());
    set_prop(scope, store, "orientAngle", z.into());

    let scr_state = v8::Object::new(scope);
    let null_v = v8::null(scope);
    set_prop(scope, scr_state, "store", store.into());
    set_prop(scope, scr_state, "own", null_v.into());
    set_prop(scope, scr_state, "ownOrient", lp.into());
    let scr_slot = alloc_patch_slot(scope, global, scr_state.into());
    let scr_slot_v: Local<v8::Value> = v8::Integer::new(scope, scr_slot).into();

    let so_ctor = mk_ctor(scope, cb_illegal_ctor, "ScreenOrientation", 0, undef);
    if let Some(sop) = prop_obj(scope, so_ctor.into(), "prototype") {
        def_acc_data(
            scope,
            sop,
            "type",
            cb_scr_orient_type_get,
            None,
            Some(scr_slot_v),
        );
        def_acc_data(
            scope,
            sop,
            "angle",
            cb_scr_orient_angle_get,
            None,
            Some(scr_slot_v),
        );
        def_acc_data(
            scope,
            sop,
            "onchange",
            cb_scr_onchange_get,
            Some(cb_scr_onchange_set),
            None,
        );
        let _ = orient.set_prototype(scope, sop.into());
    }
    set_prop(scope, global, "ScreenOrientation", so_ctor.into());

    let scr_ctor = mk_ctor(scope, cb_illegal_ctor, "Screen", 0, undef);
    let scr_proto = prop_obj(scope, scr_ctor.into(), "prototype");
    if let Some(sp) = scr_proto {
        let pk = v8_str(scope, "prototype");
        let _ = scr_ctor.define_own_property(
            scope,
            pk.into(),
            sp.into(),
            v8::PropertyAttribute::READ_ONLY
                | v8::PropertyAttribute::DONT_ENUM
                | v8::PropertyAttribute::DONT_DELETE,
        );
        for (idx, k) in SCR_KEYS.iter().enumerate() {
            let packed: Local<v8::Value> =
                v8::Integer::new(scope, (scr_slot << 4) | (idx as i32)).into();
            def_acc_data(scope, sp, k, cb_scr_getter, None, Some(packed));
        }
        let tag_sym = v8::Symbol::get_to_string_tag(scope);
        let tag_v = v8_str(scope, "Screen");
        let _ = call_global(
            scope,
            global,
            "__def",
            &[sp.into(), tag_sym.into(), tag_v.into()],
        );
        // onchange + Chrome prototype order
        let oc_k = v8_str(scope, "onchange");
        if !sp.has_own_property(scope, oc_k.into()).unwrap_or(false) {
            def_acc_data(
                scope,
                sp,
                "onchange",
                cb_scr_onchange_get,
                Some(cb_scr_onchange_set),
                None,
            );
        }
        let order = v8::Array::new(scope, 12);
        for (i, name) in [
            "availWidth",
            "availHeight",
            "width",
            "height",
            "colorDepth",
            "pixelDepth",
            "availLeft",
            "availTop",
            "orientation",
            "constructor",
            "onchange",
            "isExtended",
        ]
        .iter()
        .enumerate()
        {
            let s = v8_str(scope, name);
            order.set_index(scope, i as u32, s.into());
        }
        let _ = call_global(
            scope,
            global,
            "__ditingReorderProto",
            &[sp.into(), order.into()],
        );
    }
    set_prop(scope, global, "Screen", scr_ctor.into());

    let screen_obj = v8::Object::new(scope);
    if let Some(sp) = scr_proto {
        let _ = screen_obj.set_prototype(scope, sp.into());
    }
    priv_set(
        scope,
        screen_obj,
        PRIV_SCREEN,
        v8::Boolean::new(scope, true).into(),
    );
    set_prop(scope, global, "screen", screen_obj.into());

    let f_apply = mk_fn(scope, cb_screen_apply, "screenApply", 2, scr_slot_v);
    let f_override = mk_fn(scope, cb_screen_override, "screenOverride", 4, scr_slot_v);
    priv_set(scope, global, b"diting#g:screenApply", f_apply.into());
    priv_set(scope, global, b"diting#g:screenOverride", f_override.into());

    // VisualViewport (v8::Private-backed — ZERO own properties on visualViewport!)
    let vv_ctor = mk_ctor(scope, cb_illegal_ctor, "VisualViewport", 0, undef);
    if let Some(et_ctor) = prop_obj(scope, global, "EventTarget") {
        let _ = vv_ctor.set_prototype(scope, et_ctor.into());
    }
    if let Some(vp) = prop_obj(scope, vv_ctor.into(), "prototype") {
        let pk = v8_str(scope, "prototype");
        let _ = vv_ctor.define_own_property(
            scope,
            pk.into(),
            vp.into(),
            v8::PropertyAttribute::READ_ONLY
                | v8::PropertyAttribute::DONT_ENUM
                | v8::PropertyAttribute::DONT_DELETE,
        );
        if let Some(et_proto) =
            prop_obj(scope, global, "EventTarget").and_then(|et| get_prop(scope, et, "prototype"))
        {
            let _ = vp.set_prototype(scope, et_proto);
        }
        for (idx, key) in VV_KEYS.iter().enumerate() {
            let d: Local<v8::Value> = v8::Integer::new(scope, idx as i32).into();
            def_acc_data(scope, vp, key, cb_vv_slot_get, None, Some(d));
        }
        let d0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        let d1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        def_acc_data(scope, vp, "pageLeft", cb_vv_page_get, None, Some(d0));
        def_acc_data(scope, vp, "pageTop", cb_vv_page_get, None, Some(d1));
        for (idx, prop) in ["onresize", "onscroll", "onscrollend"].iter().enumerate() {
            let d: Local<v8::Value> = v8::Integer::new(scope, idx as i32).into();
            def_acc_data(scope, vp, prop, cb_vv_on_get, Some(cb_vv_on_set), Some(d));
        }
    }
    set_prop(scope, global, "VisualViewport", vv_ctor.into());

    let f_mk_vv = mk_fn(
        scope,
        cb_make_visual_viewport,
        "makeVisualViewport",
        2,
        undef,
    );
    priv_set(
        scope,
        global,
        b"diting#g:makeVisualViewport",
        f_mk_vv.into(),
    );

    let n1000 = v8::Integer::new(scope, 1000);
    let vv_inst = make_vv_instance(scope, global, n1920.into(), n1000.into());
    set_prop(scope, global, "visualViewport", vv_inst.into());

    set_prop_i32(scope, global, "devicePixelRatio", 1);

    // Viewport metrics backing store + hidden live accessors + installViewportAccessors
    let vp_state = v8::Object::new(scope);
    set_prop(scope, vp_state, "__vpW", n1920.into());
    set_prop(scope, vp_state, "__vpH", n1000.into());
    set_prop(scope, vp_state, "__vpOW", n1920.into());
    set_prop(scope, vp_state, "__vpOH", n1080.into());
    let vp_slot = alloc_patch_slot(scope, global, vp_state.into());
    let vp_slot_v: Local<v8::Value> = v8::Integer::new(scope, vp_slot).into();

    for (idx, name) in VP_METRIC_KEYS.iter().enumerate() {
        let packed: Local<v8::Value> =
            v8::Integer::new(scope, (vp_slot << 4) | (idx as i32)).into();
        define_hidden_live_accessor(
            scope,
            global,
            name,
            cb_vp_metric_get,
            cb_vp_metric_set,
            packed,
        );
    }

    let f_inst_vp = mk_fn(
        scope,
        cb_install_vp_accessors,
        "installViewportAccessors",
        0,
        vp_slot_v,
    );
    priv_set(
        scope,
        global,
        b"diting#g:installViewportAccessors",
        f_inst_vp.into(),
    );

    set_prop(scope, global, "scrollX", z.into());
    set_prop(scope, global, "scrollY", z.into());
    set_prop(scope, global, "pageXOffset", z.into());
    set_prop(scope, global, "pageYOffset", z.into());
}

// ============================================================================
// 3. cdp_emulation.js
// ============================================================================

fn cdp_touch_max(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    if let Some(v) = priv_get(scope, global, b"diting#g:touch_points")
        && v.is_number()
    {
        let n = v.number_value(scope).unwrap_or(0.0);
        if n > 0.0 {
            return n;
        }
    }
    0.0
}

fn cdp_dispatch_resize_and_mq_flush(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    {
        v8::tc_scope!(let tc, scope);
        if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
            let rk = v8_str(tc, "resize");
            if let Some(ev) = ev_ctor.new_instance(tc, &[rk.into()]) {
                let _ = call_method(tc, global, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    {
        v8::tc_scope!(let tc, scope);
        let _ = priv_call(tc, global, b"diting#g:mqFlush", &[]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

const TOUCH_EVENT_HANDLERS: &[&str] =
    &["ontouchstart", "ontouchmove", "ontouchend", "ontouchcancel"];

fn sync_touch_event_handlers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    enabled: bool,
) {
    let mut targets: Vec<Local<'_, v8::Object>> = Vec::with_capacity(3);
    targets.push(global);
    for ctor_name in ["Document", "HTMLElement"] {
        if let Some(proto) = prop_obj(scope, global, ctor_name)
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj)
        {
            targets.push(proto);
        }
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    for target in targets {
        for &name in TOUCH_EVENT_HANDLERS {
            let k = v8_str(scope, name);
            if enabled {
                if target.has_own_property(scope, k.into()) != Some(true) {
                    let _ = target.define_own_property(
                        scope,
                        k.into(),
                        null_v,
                        v8::PropertyAttribute::NONE,
                    );
                }
            } else if target.has_own_property(scope, k.into()) == Some(true) {
                let _ = target.delete(scope, k.into());
            }
        }
    }
}

fn cdp_set_persona_impl(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let ua_mobile = crate::webidl::perf::dom_ua::ua_is_mobile(
        &crate::webidl::perf::dom_ua::current_ua_string(scope),
    );
    let k_scr = v8_str(scope, "screen");
    let scr = call_global(scope, global, "_fp", &[k_scr.into()]).and_then(as_arr);
    let sw = scr
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1920.0);
    let sh = scr
        .and_then(|a| a.get_index(scope, 1))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1080.0);
    let sw_v = v8::Number::new(scope, sw);
    let sh_v = v8::Number::new(scope, sh);
    let vp_h_num = if ua_mobile { sh } else { sh - 80.0 };
    let sh_vp_v = v8::Number::new(scope, vp_h_num);
    let mob_v = v8::Boolean::new(scope, ua_mobile);
    let _ = priv_call(
        scope,
        global,
        b"diting#g:screenApply",
        &[sw_v.into(), sh_v.into(), mob_v.into()],
    );
    if let Some(vv) = priv_call(
        scope,
        global,
        b"diting#g:makeVisualViewport",
        &[sw_v.into(), sh_vp_v.into()],
    ) {
        set_prop(scope, global, "visualViewport", vv);
    }
    let k_dpr = v8_str(scope, "dpr");
    let dpr_v = call_global(scope, global, "_fp", &[k_dpr.into()])
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or_else(|| v8::Integer::new(scope, if sw >= 2560.0 { 2 } else { 1 }).into());
    set_prop(scope, global, "devicePixelRatio", dpr_v);
    set_prop(scope, global, "__vpW", sw_v.into());
    set_prop(scope, global, "__vpH", sh_vp_v.into());
    set_prop(scope, global, "__vpOW", sw_v.into());
    set_prop(scope, global, "__vpOH", sh_v.into());
    let vp_w = sw_v.number_value(scope).unwrap_or(1920.0) as f32;
    let vp_h = sh_vp_v.number_value(scope).unwrap_or(1000.0) as f32;
    let _ = crate::layout_host::with_layout_host_ref(scope, |h| h.set_viewport(vp_w, vp_h));
    let plat = call_global(scope, global, "_fpPlatform", &[])
        .unwrap_or_else(|| v8::undefined(scope).into());
    let cur_hw = priv_get(scope, global, b"diting#g:hw");
    let cur_plat = priv_get(scope, global, b"diting#g:hw_plat");
    let need_draw = cur_hw.map(|v| v.is_undefined()).unwrap_or(true)
        || cur_plat.map(|p| !p.strict_equals(plat)).unwrap_or(true);
    if need_draw {
        let khw = v8_str(scope, "hw");
        let kmem = v8_str(scope, "mem");
        if let Some(hw) = call_global(scope, global, "_fp", &[khw.into()]) {
            priv_set(scope, global, b"diting#g:hw", hw);
        }
        if let Some(mem) = call_global(scope, global, "_fp", &[kmem.into()]) {
            priv_set(scope, global, b"diting#g:mem", mem);
        }
        priv_set(scope, global, b"diting#g:hw_plat", plat);
    }
    let hw_k = v8_str(scope, "hardwareConcurrency");
    let hw_v =
        priv_get(scope, global, b"diting#g:hw").unwrap_or_else(|| v8::undefined(scope).into());
    let _ = priv_call(scope, global, b"diting#g:navSet", &[hw_k.into(), hw_v]);
    let mem_k = v8_str(scope, "deviceMemory");
    let mem_v =
        priv_get(scope, global, b"diting#g:mem").unwrap_or_else(|| v8::undefined(scope).into());
    let _ = priv_call(scope, global, b"diting#g:navSet", &[mem_k.into(), mem_v]);
    let pdf_k = v8_str(scope, "pdfViewerEnabled");
    let pdf_v = v8::Boolean::new(scope, !ua_mobile);
    let _ = priv_call(
        scope,
        global,
        b"diting#g:navSet",
        &[pdf_k.into(), pdf_v.into()],
    );
    let tm = cdp_touch_max(scope, global);
    let is_mob = priv_get_bool(scope, global, b"diting#g:mq_mobile") || ua_mobile;
    let mtp = if tm > 0.0 {
        tm
    } else if is_mob {
        5.0
    } else {
        0.0
    };
    let mtp_k = v8_str(scope, "maxTouchPoints");
    let mtp_v = v8::Number::new(scope, mtp);
    let _ = priv_call(
        scope,
        global,
        b"diting#g:navSet",
        &[mtp_k.into(), mtp_v.into()],
    );
    sync_touch_event_handlers(scope, global, ua_mobile);
}

webidl_cb!(fn cb_cdp_set_persona(scope, global, _) {
    cdp_set_persona_impl(scope, global);
});

// Dispatch tag in args.data(): 0=setViewport, 1=clearViewport, 2=setTouch, 3=setMediaFeatures, 4=setFpSeed
webidl_cb!(fn cb_cdp_emulation_dispatch(scope, global, args) {
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    match kind {
        0 => {
            // __diting_setViewport(w, h, mobile, dpr)
            let w = args.get(0);
            let h = args.get(1);
            let mobile = args.get(2).boolean_value(scope);
            let dpr = args.get(3);
            set_prop(scope, global, "__vpW", w);
            set_prop(scope, global, "__vpH", h);
            set_prop(scope, global, "__vpOW", w);
            set_prop(scope, global, "__vpOH", h);
            if dpr.is_number() {
                let dv = dpr.number_value(scope).unwrap_or(0.0);
                if dv > 0.0 {
                    set_prop(scope, global, "devicePixelRatio", dpr);
                } else if dv == 0.0 {
                    let k_dpr = v8_str(scope, "dpr");
                    let sw = prop_obj(scope, global, "screen")
                        .and_then(|s| get_prop(scope, s, "width"))
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(1920.0);
                    let fallback = call_global(scope, global, "_fp", &[k_dpr.into()])
                        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                        .unwrap_or_else(|| {
                            v8::Integer::new(scope, if sw >= 2560.0 { 2 } else { 1 }).into()
                        });
                    set_prop(scope, global, "devicePixelRatio", fallback);
                }
            }
            if let Some(vv) =
                priv_call(scope, global, b"diting#g:makeVisualViewport", &[w, h])
            {
                set_prop(scope, global, "visualViewport", vv);
            }
            let mq_mob = if mobile {
                get_prop(scope, global, "_MQ_MOBILE_TABLE")
                    .unwrap_or_else(|| v8::null(scope).into())
            } else {
                v8::null(scope).into()
            };
            priv_set(scope, global, b"diting#g:mq_mobile", mq_mob);
            let _ = priv_call(scope, global, b"diting#g:mqRecompute", &[]);
            let tm = cdp_touch_max(scope, global);
            let mtp = if tm > 0.0 {
                tm
            } else if mobile {
                5.0
            } else {
                0.0
            };
            let mtp_k = v8_str(scope, "maxTouchPoints");
            let mtp_v = v8::Number::new(scope, mtp);
            let _ = priv_call(
                scope,
                global,
                b"diting#g:navSet",
                &[mtp_k.into(), mtp_v.into()],
            );
            let vp_w = w.number_value(scope).unwrap_or(1920.0) as f32;
            let vp_h = h.number_value(scope).unwrap_or(1000.0) as f32;
            let _ = crate::layout_host::with_layout_host_ref(scope, |host| host.set_viewport(vp_w, vp_h));
            cdp_dispatch_resize_and_mq_flush(scope, global);
        }
        1 => {
            // __diting_clearViewport()
            let null_v = v8::null(scope);
            priv_set(scope, global, b"diting#g:mq_mobile", null_v.into());
            let _ = priv_call(scope, global, b"diting#g:mqRecompute", &[]);
            cdp_set_persona_impl(scope, global);
            cdp_dispatch_resize_and_mq_flush(scope, global);
        }
        2 => {
            // __diting_setTouch(enabled, maxPoints)
            let enabled = args.get(0).boolean_value(scope);
            let max_pts = args.get(1).number_value(scope).unwrap_or(0.0);
            let mq_t = if enabled {
                get_prop(scope, global, "_MQ_TOUCH_TABLE").unwrap_or_else(|| v8::null(scope).into())
            } else {
                v8::null(scope).into()
            };
            priv_set(scope, global, b"diting#g:mq_touch", mq_t);
            let tp_val: Local<v8::Value> = if enabled {
                v8::Number::new(scope, if max_pts > 0.0 { max_pts } else { 1.0 }).into()
            } else {
                v8::null(scope).into()
            };
            priv_set(scope, global, b"diting#g:touch_points", tp_val);
            let _ = priv_call(scope, global, b"diting#g:mqRecompute", &[]);
            let mtp_v: Local<v8::Value> = if enabled {
                tp_val
            } else {
                let is_mob = priv_get_bool(scope, global, b"diting#g:mq_mobile")
                    || crate::webidl::perf::dom_ua::ua_is_mobile(
                        &crate::webidl::perf::dom_ua::current_ua_string(scope),
                    );
                v8::Integer::new(scope, if is_mob { 5 } else { 0 }).into()
            };
            let mtp_k = v8_str(scope, "maxTouchPoints");
            let _ = priv_call(
                scope,
                global,
                b"diting#g:navSet",
                &[mtp_k.into(), mtp_v],
            );
            v8::tc_scope!(let tc, scope);
            let _ = priv_call(tc, global, b"diting#g:mqFlush", &[]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
        3 => {
            // __diting_setMediaFeatures(featuresJson, mediaType)
            let fj = args.get(0);
            let mt = args.get(1);
            let pairs_arr: Option<Local<v8::Array>> = {
                v8::tc_scope!(let tc, scope);
                let parsed = fj
                    .to_string(tc)
                    .and_then(|s| v8::json::parse(tc, s))
                    .and_then(as_arr);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                    None
                } else {
                    parsed
                }
            };
            let emu = v8::Object::new(scope);
            let mut rust_features: Vec<(String, String)> = Vec::new();
            let mut count = 0usize;
            if let Some(pairs) = pairs_arr {
                for i in 0..pairs.length() {
                    let Some(pair) = idx_arr(scope, pairs, i) else {
                        continue;
                    };
                    if pair.length() < 2 {
                        continue;
                    }
                    let raw_name = pair
                        .get_index(scope, 0)
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let raw_val = pair
                        .get_index(scope, 1)
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    rust_features.push((raw_name.clone(), raw_val.clone()));
                    let name = raw_name.to_lowercase();
                    let val = raw_val.to_lowercase();
                    if name.is_empty() {
                        continue;
                    }
                    let inner = v8::Object::new(scope);
                    set_prop_bool(scope, inner, &val, true);
                    set_prop(scope, emu, &name, inner.into());
                    count += 1;
                }
            }
            let emu_v: Local<v8::Value> = if count > 0 {
                emu.into()
            } else {
                v8::null(scope).into()
            };
            priv_set(scope, global, b"diting#g:mq_emulated", emu_v);
            let is_print = mt.is_string() && mt.to_rust_string_lossy(scope) == "print";
            let mt_str = if is_print { "print" } else { "screen" };
            let mt_v = v8_str(scope, mt_str);
            priv_set(scope, global, b"diting#g:mq_media_type", mt_v.into());
            let _ = crate::layout_host::with_layout_host_ref(scope, |h| {
                h.set_media_env(rust_features, is_print);
            });
            let _ = priv_call(scope, global, b"diting#g:mqRecompute", &[]);
            v8::tc_scope!(let tc, scope);
            let _ = priv_call(tc, global, b"diting#g:mqFlush", &[]);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
        4 => {
            // __diting_setFpSeed(s)
            let s = args.get(0).int32_value(scope).unwrap_or(0);
            let sv = v8::Integer::new(scope, s);
            let null_v = v8::null(scope);
            let undef = v8::undefined(scope);
            set_prop(scope, global, "_fpSeed", sv.into());
            set_prop(scope, global, "_fpCache", null_v.into());
            priv_set(scope, global, b"diting#g:hw", undef.into());
            priv_set(scope, global, b"diting#g:mem", undef.into());
            priv_set(scope, global, b"diting#g:hw_plat", undef.into());
            cdp_set_persona_impl(scope, global);
        }
        _ => {}
    }
});

pub fn install_cdp_emulation(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let f_persona = mk_fn(scope, cb_cdp_set_persona, "setPersona", 0, undef);
    priv_set(scope, global, b"diting#g:setPersona", f_persona.into());

    for (tag, priv_k, fn_name, len) in [
        (0, &b"diting#g:setViewport"[..], "setViewport", 4),
        (1, &b"diting#g:clearViewport"[..], "clearViewport", 0),
        (2, &b"diting#g:setTouch"[..], "setTouch", 2),
        (3, &b"diting#g:setMediaFeatures"[..], "setMediaFeatures", 2),
        (4, &b"diting#g:setFpSeed"[..], "setFpSeed", 1),
    ] {
        let d: Local<v8::Value> = v8::Integer::new(scope, tag).into();
        let f = mk_fn(scope, cb_cdp_emulation_dispatch, fn_name, len, d);
        priv_set(scope, global, priv_k, f.into());
    }
}
