//! split partner of `domcore_elem_box.rs`:
//! `scrollTop` / `scrollLeft` accessors, `scrollIntoView`, `scrollTo`, `scroll`,
//! `scrollBy`, writing-mode/RTL logical-axis mapping, `scroll-margin`,
//! `scroll-padding`, flat-tree traversal, and `scroll`/`scrollend` event dispatch.

pub(crate) mod cross_frame;
pub(crate) mod fast_walk;
pub(crate) mod promises;

use fast_walk::{ScrollAlignCfg, scroll_container_to_rect};

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{set_prop_bool, webidl_cb};
use v8::Local;

use super::domcore_elem_box::{
    el_extent, el_scroll_extent, is_native_scroll_container, is_viewport_root,
    query_client_offset_geom, root_scroller, viewport_bar, viewport_storage_el, win_dim,
};
use super::domcore_node::nid_val;
use super::intersection_geom::{cs_str, has_display_none_in_chain};
use crate::webidl::crypto::crypto_keys::set_bool;
use crate::webidl::cssom::font_presence::is_iframe_doc_fast;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::html::htmlelem_core::def_own_hidden;
use crate::webidl::svg::svg_values::set_num;

fn scroll_max<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
    is_root: bool,
    axis_w: bool,
) -> Option<f64> {
    if is_root {
        let sc = viewport_storage_el(scope, global, el);
        let ext = el_scroll_extent(scope, global, sc, axis_w)?;
        let base = if is_iframe_doc_fast(scope, global, el) {
            el_extent(scope, global, el, axis_w, 0.0)
        } else {
            win_dim(scope, global, axis_w)
        };
        let cli = (base - viewport_bar(scope, global, sc, axis_w)).max(0.0);
        return Some((ext - cli).max(0.0));
    }
    if !is_native_scroll_container(scope, global, el) {
        return None;
    }
    let ext = el_scroll_extent(scope, global, el, axis_w)?;
    let cli = crate::dom_wrapper::dom_node_nid(scope, el)
        .and_then(|nid| {
            crate::layout_host::with_layout_host_ref(scope, |h| {
                h.fast_elem_box_size(nid, if axis_w { 5 } else { 6 })
            })
            .flatten()
        })
        .or_else(|| {
            query_client_offset_geom(scope, global, el, false)
                .map(|g| if axis_w { g[2] } else { g[3] })
        })
        .unwrap_or_else(|| el_extent(scope, global, el, axis_w, 0.0));
    Some((ext - cli).max(0.0))
}

#[inline]
fn stack_style_only_arg<'a>(buf: &'a mut [u8; 40], prop: &str) -> Option<&'a str> {
    const SUFFIX: &[u8] = b"|style_only";
    let n = prop.len();
    if n + SUFFIX.len() > buf.len() {
        return None;
    }
    buf[..n].copy_from_slice(prop.as_bytes());
    buf[n..n + SUFFIX.len()].copy_from_slice(SUFFIX);
    // SAFETY: `prop` is valid UTF-8 and `SUFFIX` is ASCII.
    Some(unsafe { std::str::from_utf8_unchecked(&buf[..n + SUFFIX.len()]) })
}

#[inline]
fn stack_iframe_style_only_arg<'a>(
    buf: &'a mut [u8; 96],
    prop: &str,
    w: f32,
    h: f32,
    no_scroll: bool,
) -> Option<&'a str> {
    use std::io::Write;
    let mut cur = std::io::Cursor::new(&mut buf[..]);
    let res = if no_scroll {
        write!(cur, "{prop}|vp={w},{h},noscroll|style_only")
    } else {
        write!(cur, "{prop}|vp={w},{h}|style_only")
    };
    if res.is_err() {
        return None;
    }
    let len = cur.position() as usize;
    std::str::from_utf8(&buf[..len]).ok()
}

#[derive(Clone, Copy)]
enum ScrollStyleTarget {
    Main(i32),
    Iframe(i32, f32, f32, bool),
}

#[cfg_attr(not(debug_assertions), inline(always))]
fn resolve_scroll_style_target(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<ScrollStyleTarget> {
    let nid = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        .filter(|&n| n >= 0)?;
    if crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.is_connected(nid)) == Some(true) {
        return Some(ScrollStyleTarget::Main(nid));
    }
    let (w, h, no_scroll) = super::domcore_elem_box::resolve_iframe_vp_cached(scope, global, el)?;
    Some(ScrollStyleTarget::Iframe(nid, w, h, no_scroll))
}

#[cfg_attr(not(debug_assertions), inline(always))]
fn query_scroll_style_prop(
    scope: &v8::PinScope<'_, '_>,
    target: ScrollStyleTarget,
    prop: &str,
) -> Option<String> {
    let val = match target {
        ScrollStyleTarget::Main(nid) => {
            let mut buf = [0u8; 40];
            let arg = stack_style_only_arg(&mut buf, prop)?;
            crate::layout_host::with_layout_host_ref(scope, |h| h.computed_style_prop(nid, arg))?
        }
        ScrollStyleTarget::Iframe(nid, w, h, no_scroll) => {
            let mut buf = [0u8; 96];
            let arg = stack_iframe_style_only_arg(&mut buf, prop, w, h, no_scroll)?;
            crate::layout_host::with_layout_host_ref(scope, |lh| lh.computed_style_prop(nid, arg))?
        }
    };
    (!val.is_empty()).then_some(val)
}

fn writing_mode_and_rtl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> (String, bool) {
    if let Some(target) = resolve_scroll_style_target(scope, global, el)
        && let Some(wm) = query_scroll_style_prop(scope, target, "writing-mode")
        && let Some(dir) = query_scroll_style_prop(scope, target, "direction")
    {
        return (wm, dir == "rtl");
    }
    let Some(cs) = call_global(scope, global, "getComputedStyle", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return ("horizontal-tb".to_string(), false);
    };
    let wm = cs_str(scope, cs, "writingMode");
    let dir = cs_str(scope, cs, "direction");
    let wm = if wm.is_empty() {
        "horizontal-tb".to_string()
    } else {
        wm
    };
    (wm, dir == "rtl")
}

/// Pure derivation of `(neg_x, neg_y)` negative scroll axes from `(writing_mode, is_rtl)`.
pub(super) fn negative_axes_from_wm(wm: &str, is_rtl: bool) -> (bool, bool) {
    let neg_x = if matches!(wm, "vertical-rl" | "sideways-rl") {
        true
    } else if wm.is_empty() || wm == "horizontal-tb" {
        is_rtl
    } else {
        false
    };
    let neg_y = match wm {
        "vertical-rl" | "vertical-lr" | "sideways-rl" => is_rtl,
        "sideways-lr" => !is_rtl,
        _ => false,
    };
    (neg_x, neg_y)
}

/// True iff the CSSOM scroll coordinate on `axis_x` runs in `[-max, 0]` rather
/// than `[0, max]` (RTL horizontal-tb, vertical-rl/sideways-rl X, sideways-lr Y,
/// or vertical/sideways-rl RTL Y).
#[cfg_attr(not(debug_assertions), inline(always))]
fn is_negative_scroll_axis(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    axis_x: bool,
) -> bool {
    // Pure-Rust `LayoutStyleHost` path: avoids allocating a JS `CSSStyleDeclaration`
    // via `getComputedStyle(el)` on every scrollTop/scrollLeft read/write.
    if let Some(target) = resolve_scroll_style_target(scope, global, el)
        && let Some(wm) = query_scroll_style_prop(scope, target, "writing-mode")
    {
        if !axis_x && wm == "horizontal-tb" {
            return false;
        }
        if axis_x {
            if matches!(wm.as_str(), "vertical-rl" | "sideways-rl") {
                return true;
            }
            if matches!(wm.as_str(), "vertical-lr" | "sideways-lr") {
                return false;
            }
        }
        if let Some(dir) = query_scroll_style_prop(scope, target, "direction") {
            let (nx, ny) = negative_axes_from_wm(&wm, dir == "rtl");
            return if axis_x { nx } else { ny };
        }
    }
    let Some(cs) = call_global(scope, global, "getComputedStyle", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let wm = cs_str(scope, cs, "writingMode");
    let is_rtl = cs_str(scope, cs, "direction") == "rtl";
    let (nx, ny) = negative_axes_from_wm(&wm, is_rtl);
    if axis_x { nx } else { ny }
}

fn neg_scroll_key<'s>(scope: &mut v8::PinScope<'s, '_>, axis_x: bool) -> Local<'s, v8::Private> {
    let k = v8_str(
        scope,
        if axis_x {
            "__diting_neg_scroll_x"
        } else {
            "__diting_neg_scroll_y"
        },
    );
    v8::Private::for_api(scope, Some(k))
}

fn has_no_layout_box(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let nid_opt = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el));
    let main_connected = nid_opt.is_some_and(|nid| {
        nid >= 0
            && crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.is_connected(nid)) == Some(true)
    });
    if !main_connected && !cross_frame::is_el_connected_any_frame(scope, global, el) {
        return true;
    }
    if let Some(nid) = nid_opt {
        let ivp = if main_connected {
            None
        } else {
            super::domcore_elem_box::resolve_iframe_vp_cached(scope, global, el)
        };
        if let Some(hidden) = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.has_display_none_chain_in(nid, ivp)
        })
        .flatten()
        {
            return hidden;
        }
    }
    has_display_none_in_chain(scope, global, el)
}

#[inline]
fn is_scroll_suppressed(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let k = crate::webidl::core::v8_util::istr(scope, b"_scrollSuppress");
    el.has_own_property(scope, k.into()) == Some(true)
        && el
            .get(scope, k.into())
            .is_some_and(|x| x.boolean_value(scope))
}

fn is_explicitly_unscrollable_box(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if is_viewport_root(scope, el) || is_native_scroll_container(scope, global, el) {
        return false;
    }
    // Respect explicit inline `overflow: visible/clip`, and non-empty laid-out
    // boxes that are not scroll containers (CSSOM View `dom-element-scroll.html`),
    // while keeping bare empty synthetic `<div>` elements backwards-compatible
    // with legacy event-coalescing tests.
    let has_explicit_overflow = get_prop(scope, el, "style")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|st| {
            let o = cs_str(scope, st, "overflow");
            let ox = cs_str(scope, st, "overflowX");
            let oy = cs_str(scope, st, "overflowY");
            matches!(o.as_str(), "visible" | "clip")
                || matches!(ox.as_str(), "visible" | "clip")
                || matches!(oy.as_str(), "visible" | "clip")
        })
        .unwrap_or(false);
    if has_explicit_overflow {
        return true;
    }
    if query_client_offset_geom(scope, global, el, false).is_some_and(|g| g[2] > 0.0 && g[3] > 0.0)
    {
        return true;
    }
    get_prop(scope, el, "firstChild").is_some_and(|v| !v.is_null_or_undefined())
}

fn scroll_pending_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "__diting_scroll_pending");
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn fire_scroll(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    super::intersection_api::schedule_intersection_recheck(scope, global);
    let pk = scroll_pending_key(scope);
    if el
        .get_private(scope, pk)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    let _ = el.set_private(scope, pk, tv.into());
    if let Some(cb) = v8::Function::builder_raw(cb_fire_scroll_timer)
        .data(el.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

webidl_cb!(pub(crate) fn cb_fire_scroll_timer(scope, args) -> Option<()> {
    let Ok(el) = Local::<v8::Object>::try_from(args.data()) else {
        return None;
    };
    let pk = scroll_pending_key(scope);
    let fv = v8::Boolean::new(scope, false);
    let _ = el.set_private(scope, pk, fv.into());
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let ev_ctor = get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let is_root = is_viewport_root(scope, el);
    let target = if is_root {
        get_prop(scope, el, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, global, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap_or(el)
    } else {
        el
    };
    let bubbles = is_root;
    {
        v8::tc_scope!(let tc, scope);
        let i1 = v8::Object::new(tc);
        set_bool(tc, i1, "bubbles", bubbles);
        let s1 = v8_str(tc, "scroll");
        if let Some(ev) = ev_ctor.new_instance(tc, &[s1.into(), i1.into()]) {
            let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
        }
    }
    {
        v8::tc_scope!(let tc, scope);
        let i2 = v8::Object::new(tc);
        set_bool(tc, i2, "bubbles", bubbles);
        let s2 = v8_str(tc, "scrollend");
        if let Some(ev) = ev_ctor.new_instance(tc, &[s2.into(), i2.into()]) {
            let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
        }
    }
});

fn resolve_scroll_target_and_vp<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
) -> (Local<'s, v8::Object>, bool, Local<'s, v8::Value>) {
    let is_vp = is_viewport_root(scope, el);
    let storage = if is_vp {
        viewport_storage_el(scope, global, el)
    } else {
        el
    };
    let s_nid = nid_val(scope, storage);
    (el, is_vp, s_nid)
}

const TAG_ID_BODY: u8 = 22;
const TAG_ID_HTML: u8 = 23;

fn is_element_receiver(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> bool {
    crate::dom_wrapper::dom_node_nid_and_brand(scope, obj)
        .is_some_and(|(_, b)| (b & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0)
}

#[inline]
fn fast_non_vp_elem_nid(obj: Local<'_, v8::Object>) -> Option<i32> {
    // fast-path: non-packed / proxy / html / body falls back to slow path in callers.
    let (nid, brand) = crate::dom_wrapper::dom_node_nid_and_brand_fast(obj)?;
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        return None;
    }
    let tag_id = crate::dom_wrapper::dom_brand_tag_id(brand);
    (tag_id != 0 && tag_id != TAG_ID_BODY && tag_id != TAG_ID_HTML).then_some(nid)
}

// mode: 0 = scrollTop (y), 1 = scrollLeft (x)
webidl_cb!(pub(crate) fn cb_el_scroll_pos_get(scope, args, mut rv) {
    let this = args.this();
    let is_x = args.data().int32_value(scope).unwrap_or(0) != 0;
    if let Some(ni) = fast_non_vp_elem_nid(this) {
        let pk = neg_scroll_key(scope, is_x);
        let neg_v = this
            .get_private(scope, pk)
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        let pos_v = crate::layout_host::with_layout_host_ref(scope, |h| {
            let (x, y) = h.scroll_pos(ni, false);
            if is_x { x } else { y }
        })
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
        if neg_v == 0.0 && pos_v == 0.0 {
            rv.set_int32(0);
            return;
        }
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        if has_no_layout_box(scope, global, this) {
            rv.set_int32(0);
            return;
        }
        if is_negative_scroll_axis(scope, global, this, is_x) {
            rv.set_double(cross_frame::clamp_neg_scroll_on_read(
                scope, global, this, false, is_x, pk, neg_v,
            ));
            return;
        }
        rv.set_double(cross_frame::clamp_pos_scroll_on_read(
            scope, global, this, false, is_x, false, Some(ni), pos_v,
        ));
        return;
    }
    if !is_element_receiver(scope, this) {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    }
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let (t, is_vp, nid) = resolve_scroll_target_and_vp(scope, global, this);
    let pk = neg_scroll_key(scope, is_x);
    let neg_v = t
        .get_private(scope, pk)
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let ni_opt = if nid.is_null_or_undefined() {
        None
    } else {
        nid.int32_value(scope)
    };
    let is_main_vp = is_vp && !is_iframe_doc_fast(scope, global, t);
    let pos_v = ni_opt
        .and_then(|ni| {
            crate::layout_host::with_layout_host_ref(scope, |h| {
                let (x, y) = h.scroll_pos(ni, is_main_vp);
                if is_x { x } else { y }
            })
        })
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    // Unscrolled element on both positive and negative tracks always yields 0,
    // regardless of display:none, disconnected state, or RTL/writing-mode.
    if neg_v == 0.0 && pos_v == 0.0 {
        rv.set_int32(0);
        return;
    }
    if !is_vp && has_no_layout_box(scope, global, t) {
        rv.set_int32(0);
        return;
    }
    if is_negative_scroll_axis(scope, global, t, is_x) {
        rv.set_double(cross_frame::clamp_neg_scroll_on_read(
            scope, global, t, is_vp, is_x, pk, neg_v,
        ));
        return;
    }
    rv.set_double(cross_frame::clamp_pos_scroll_on_read(
        scope, global, t, is_vp, is_x, is_main_vp, ni_opt, pos_v,
    ));
});

pub(crate) fn el_scroll_pos_set_f64(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    is_x: bool,
    v: f64,
) {
    let this = Local::new(scope, this);
    let fast_nid = fast_non_vp_elem_nid(this);
    if fast_nid.is_none() && !is_element_receiver(scope, this) {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    }
    // Zero-global no-op exit for writing 0/NaN/Inf to an unscrolled non-viewport element.
    if let Some(ni) = fast_nid
        && (!v.is_finite() || v == 0.0)
        && !is_smooth_active(scope, this)
    {
        let pk = neg_scroll_key(scope, is_x);
        let neg_v = this
            .get_private(scope, pk)
            .and_then(|x| x.number_value(scope))
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        if neg_v == 0.0 {
            let pos_v = crate::layout_host::with_layout_host_ref(scope, |h| {
                let (x, y) = h.scroll_pos(ni, false);
                if is_x { x } else { y }
            })
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
            if pos_v == 0.0 {
                return;
            }
        }
    }
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let target = root_scroller(scope, global, this);
    if !target.strict_equals(this.into()) {
        let suppressed =
            get_prop(scope, this, "_scrollSuppress").is_some_and(|x| x.boolean_value(scope));
        let prev_sup = if suppressed {
            let prev =
                get_prop(scope, target, "_scrollSuppress").is_some_and(|x| x.boolean_value(scope));
            set_prop_bool(scope, target, "_scrollSuppress", true);
            Some(prev)
        } else {
            None
        };
        let nv_js = v8::Number::new(scope, if v.is_finite() { v } else { 0.0 });
        set_prop(
            scope,
            target,
            if is_x { "scrollLeft" } else { "scrollTop" },
            nv_js.into(),
        );
        if let Some(prev) = prev_sup {
            set_prop_bool(scope, target, "_scrollSuppress", prev);
        }
        return;
    }
    let is_vp = fast_nid.is_none() && is_viewport_root(scope, this);
    // Writing `0` (or NaN/Inf, which clamps to 0) to an already-unscrolled
    // element with no active smooth scroll is a guaranteed no-op on both
    // positive and negative scroll axes — skip getComputedStyle & forced layout.
    if (!v.is_finite() || v == 0.0) && !is_smooth_active(scope, this) {
        let pk = neg_scroll_key(scope, is_x);
        let neg_v = this
            .get_private(scope, pk)
            .and_then(|x| x.number_value(scope))
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        if neg_v == 0.0 {
            let storage = if is_vp {
                viewport_storage_el(scope, global, this)
            } else {
                this
            };
            let is_main_vp = is_vp && !is_iframe_doc_fast(scope, global, this);
            let pos_v = crate::dom_wrapper::dom_node_nid(scope, storage)
                .and_then(|ni| {
                    crate::layout_host::with_layout_host_ref(scope, |h| {
                        let (x, y) = h.scroll_pos(ni, is_main_vp);
                        if is_x { x } else { y }
                    })
                })
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
            if pos_v == 0.0 {
                return;
            }
        }
    }
    if !is_vp
        && (has_no_layout_box(scope, global, this)
            || is_explicitly_unscrollable_box(scope, global, this))
    {
        return;
    }
    let pre_suppress = is_scroll_suppressed(scope, this);
    if !pre_suppress && should_smooth_scroll(scope, global, this, "auto") {
        let _ = perform_scroll_to_coords_inner(
            scope,
            global,
            this,
            if is_x { Some(v) } else { None },
            if is_x { None } else { Some(v) },
            "auto",
            None,
            false,
        );
        return;
    }
    if is_negative_scroll_axis(scope, global, this, is_x) {
        let nv = if v.is_finite() && v < 0.0 {
            let mx = scroll_max(scope, global, this, is_vp, is_x).unwrap_or(0.0);
            v.max(-mx)
        } else {
            0.0
        };
        let pk = neg_scroll_key(scope, is_x);
        let prev = this
            .get_private(scope, pk)
            .and_then(|x| x.number_value(scope))
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        let _ = this.set_private(scope, pk, v8::Number::new(scope, nv).into());
        if (nv - prev).abs() > 1e-9 {
            crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
            if !pre_suppress {
                fire_scroll(scope, global, this);
            }
        }
        return;
    }
    let mut nv = if v.is_finite() && v > 0.0 { v } else { 0.0 };
    if nv > 0.0
        && let Some(mx) = scroll_max(scope, global, this, is_vp, is_x)
    {
        nv = nv.min(mx);
    }
    let nid_i = if let Some(ni) = fast_nid {
        ni
    } else {
        let storage = if is_vp {
            viewport_storage_el(scope, global, this)
        } else {
            this
        };
        let Some(ni) = crate::dom_wrapper::dom_node_nid(scope, storage) else {
            return;
        };
        ni
    };
    let is_main_vp = is_vp && !is_iframe_doc_fast(scope, global, this);
    let changed = crate::layout_host::with_layout_host_ref(scope, |h| {
        h.set_scroll_axis(nid_i, is_main_vp, !is_x, nv)
    })
    .unwrap_or(false);
    if nv > 0.0 {
        cross_frame::track_scrolled_el(scope, global, this);
    }
    if !pre_suppress {
        cancel_smooth_scroll(scope, this);
    }
    if changed && !pre_suppress {
        fire_scroll(scope, global, this);
    }
}

webidl_cb!(pub(crate) fn cb_el_scroll_pos_set(scope, args) -> Option<()> {
    let this = args.this();
    if fast_non_vp_elem_nid(this).is_none() && !is_element_receiver(scope, this) {
        crate::webidl::core::convert::illegal_invocation(scope);
        return None;
    }
    let is_x = args.data().int32_value(scope).unwrap_or(0) != 0;
    let v = args.get(0).number_value(scope)?;
    el_scroll_pos_set_f64(scope, this, is_x, v);
});

fn smooth_gen_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "__diting_smooth_gen");
    v8::Private::for_api(scope, Some(k))
}

fn bump_smooth_gen(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> i32 {
    let pk = smooth_gen_key(scope);
    let cur = el
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = cur.wrapping_add(1);
    let nv = v8::Integer::new(scope, next);
    let _ = el.set_private(scope, pk, nv.into());
    next
}

fn smooth_active_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "__diting_smooth_active");
    v8::Private::for_api(scope, Some(k))
}

fn is_smooth_active(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let ak = smooth_active_key(scope);
    el.get_private(scope, ak)
        .is_some_and(|v| v.boolean_value(scope))
}

fn set_smooth_active(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, on: bool) {
    let ak = smooth_active_key(scope);
    let bv = v8::Boolean::new(scope, on);
    let _ = el.set_private(scope, ak, bv.into());
}

pub(crate) fn cancel_smooth_scroll(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    let pk = smooth_gen_key(scope);
    if el
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        != 0
    {
        let _ = bump_smooth_gen(scope, el);
    }
    set_smooth_active(scope, el, false);
    promises::clear_smooth_target(scope, el);
    promises::settle_smooth_resolvers(scope, el, true);
}

pub(crate) fn should_smooth_scroll(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    scroller: Local<'_, v8::Object>,
    behavior: &str,
) -> bool {
    match behavior {
        "smooth" => true,
        "instant" => false,
        _ => {
            // CSSOM View: viewport `scroll-behavior` comes ONLY from the root
            // `<html>` element (never propagated from `<body>`).
            let styled_el = if is_viewport_root(scope, scroller) {
                get_prop(scope, scroller, "ownerDocument")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .or_else(|| {
                        get_prop(scope, global, "document")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    })
                    .and_then(|d| get_prop(scope, d, "documentElement"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap_or(scroller)
            } else {
                scroller
            };
            promises::has_smooth_scroll_behavior_elem(scope, global, styled_el)
        }
    }
}

fn clamp_scroll_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    scroller: Local<'s, v8::Object>,
    is_vp: bool,
    axis_x: bool,
    raw: f64,
) -> f64 {
    if is_negative_scroll_axis(scope, global, scroller, axis_x) {
        let mx = scroll_max(scope, global, scroller, is_vp, axis_x).unwrap_or(0.0);
        if raw.is_finite() && raw < 0.0 {
            raw.max(-mx)
        } else {
            0.0
        }
    } else {
        let mut nv = if raw.is_finite() && raw > 0.0 {
            raw
        } else {
            0.0
        };
        if let Some(mx) = scroll_max(scope, global, scroller, is_vp, axis_x) {
            nv = nv.min(mx);
        }
        nv
    }
}

fn dispatch_scroll_event_only(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_name: &str,
) {
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let is_root = is_viewport_root(scope, el);
    let target = if is_root {
        get_prop(scope, el, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, global, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap_or(el)
    } else {
        el
    };
    v8::tc_scope!(let tc, scope);
    let init = v8::Object::new(tc);
    set_bool(tc, init, "bubbles", is_root);
    let nm = v8_str(tc, ev_name);
    if let Some(ev) = ev_ctor.new_instance(tc, &[nm.into(), init.into()]) {
        let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
    }
}

#[allow(clippy::too_many_arguments)]
fn schedule_smooth_scroll(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    scroller: Local<'_, v8::Object>,
    sx: f64,
    sy: f64,
    tx: f64,
    ty: f64,
    step: u32,
    gen_id: i32,
) {
    let st = v8::Array::new(scope, 7);
    st.set_index(scope, 0, scroller.into());
    st.set_index(scope, 1, v8::Number::new(scope, sx).into());
    st.set_index(scope, 2, v8::Number::new(scope, sy).into());
    st.set_index(scope, 3, v8::Number::new(scope, tx).into());
    st.set_index(scope, 4, v8::Number::new(scope, ty).into());
    st.set_index(scope, 5, v8::Integer::new_from_unsigned(scope, step).into());
    st.set_index(scope, 6, v8::Integer::new(scope, gen_id).into());
    if let Some(cb) = v8::Function::builder_raw(cb_smooth_scroll_tick)
        .data(st.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
        && call_global(scope, global, "requestAnimationFrame", &[cb.into()]).is_none()
    {
        let ms = v8::Integer::new(scope, 16);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), ms.into()]);
    }
}

webidl_cb!(pub(crate) fn cb_smooth_scroll_tick(scope, args) -> Option<()> {
    let Ok(st) = Local::<v8::Array>::try_from(args.data()) else {
        return None;
    };
    let scroller = st
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let gen_id = st
        .get_index(scope, 6)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let pk = smooth_gen_key(scope);
    let cur_gen = scroller
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if cur_gen != gen_id {
        return None;
    }
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    if promises::is_scroller_detached(scope, global, scroller) {
        set_smooth_active(scope, scroller, false);
        promises::clear_smooth_target(scope, scroller);
        promises::settle_smooth_resolvers(scope, scroller, true);
        return None;
    }
    let sx = st
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let sy = st
        .get_index(scope, 2)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let tx = st
        .get_index(scope, 3)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let ty = st
        .get_index(scope, 4)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let step = st
        .get_index(scope, 5)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    const FRACS: [f64; 3] = [0.35, 0.75, 1.0];
    let frac = FRACS.get(step as usize).copied().unwrap_or(1.0);
    let nx = if frac >= 1.0 {
        tx
    } else {
        sx + (tx - sx) * frac
    };
    let ny = if frac >= 1.0 {
        ty
    } else {
        sy + (ty - sy) * frac
    };
    let t_bool = v8::Boolean::new(scope, true);
    def_own_hidden(scope, scroller, "_scrollSuppress", t_bool.into());
    set_num(scope, scroller, "scrollLeft", nx);
    set_num(scope, scroller, "scrollTop", ny);
    set_bool(scope, scroller, "_scrollSuppress", false);
    super::intersection_api::schedule_intersection_recheck(scope, global);
    dispatch_scroll_event_only(scope, global, scroller, "scroll");
    let post_gen = scroller
        .get_private(scope, pk)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if post_gen != gen_id {
        return None;
    }
    if (step as usize) + 1 < FRACS.len() {
        schedule_smooth_scroll(scope, global, scroller, sx, sy, tx, ty, step + 1, gen_id);
    } else {
        set_smooth_active(scope, scroller, false);
        promises::clear_smooth_target(scope, scroller);
        dispatch_scroll_event_only(scope, global, scroller, "scrollend");
        promises::settle_smooth_resolvers(scope, scroller, false);
    }
});

fn snap_near_int(v: f64) -> f64 {
    let r = v.round();
    if (v - r).abs() <= 1e-3 { r } else { v }
}

/// Pure-Rust check that `el` is currently unscrolled (`(0, 0)` on both positive
/// and negative scroll tracks) with no own JS `scrollLeft`/`scrollTop` override.
/// Never reads `getComputedStyle` or forces a style/layout flush.
fn is_unscrolled_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
    is_vp: bool,
) -> bool {
    let sl_k = v8_str(scope, "scrollLeft");
    let st_k = v8_str(scope, "scrollTop");
    if el.has_own_property(scope, sl_k.into()).unwrap_or(true)
        || el.has_own_property(scope, st_k.into()).unwrap_or(true)
    {
        return false;
    }
    let pk_x = neg_scroll_key(scope, true);
    if el
        .get_private(scope, pk_x)
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
        != 0.0
    {
        return false;
    }
    let pk_y = neg_scroll_key(scope, false);
    if el
        .get_private(scope, pk_y)
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0)
        != 0.0
    {
        return false;
    }
    let storage = if is_vp {
        viewport_storage_el(scope, global, el)
    } else {
        el
    };
    let Some(ni) = crate::dom_wrapper::dom_node_nid(scope, storage) else {
        return false;
    };
    let is_main_vp = is_vp && !is_iframe_doc_fast(scope, global, el);
    let (px, py) =
        crate::layout_host::with_layout_host_ref(scope, |h| h.scroll_pos(ni, is_main_vp))
            .unwrap_or((0.0, 0.0));
    (!px.is_finite() || px == 0.0) && (!py.is_finite() || py == 0.0)
}

#[allow(clippy::too_many_arguments)]
fn perform_scroll_to_coords_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
    left_num: Option<f64>,
    top_num: Option<f64>,
    behavior: &str,
    group_entry: Option<Local<'s, v8::Value>>,
    need_promise: bool,
) -> (Option<Local<'s, v8::Promise>>, (f64, f64), bool) {
    if left_num.is_none() && top_num.is_none() {
        // CSSOM View: a no-op scrollTo({}) / scrollBy({}) with neither axis
        // specified must not interrupt an ongoing smooth scroll.
        let p = if need_promise && group_entry.is_none() {
            promises::make_resolved_scroll_promise(scope, false)
        } else {
            None
        };
        return (p, (0.0, 0.0), false);
    }
    let root = root_scroller(scope, global, this);
    let is_vp = fast_non_vp_elem_nid(root).is_none() && is_viewport_root(scope, root);
    // Fast no-op exit for `scrollTo(0, 0)` on an already-unscrolled viewport or
    // element with no active smooth scroll (hot path in SPA routers such as
    // Next.js/Nuxt). Checked BEFORE `has_no_layout_box` /
    // `is_explicitly_unscrollable_box` because both paths return the identical
    // resolved promise with zero scroll events or side effects, avoiding a
    // forced full style+layout flush.
    if left_num.is_none_or(|v| !v.is_finite() || v == 0.0)
        && top_num.is_none_or(|v| !v.is_finite() || v == 0.0)
        && !is_smooth_active(scope, root)
        && is_unscrolled_fast(scope, global, root, is_vp)
    {
        let p = if need_promise && group_entry.is_none() {
            promises::make_resolved_scroll_promise(scope, false)
        } else {
            None
        };
        return (p, (0.0, 0.0), false);
    }
    if !is_vp
        && (has_no_layout_box(scope, global, root)
            || is_explicitly_unscrollable_box(scope, global, root))
    {
        let p = if need_promise && group_entry.is_none() {
            promises::make_resolved_scroll_promise(scope, false)
        } else {
            None
        };
        return (p, (0.0, 0.0), false);
    }
    let bl = get_prop(scope, root, "scrollLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let bt = get_prop(scope, root, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    // Fast no-op exit for `scrollTo(0, 0)` on an already-unscrolled viewport/element
    // with no active smooth scroll (hot path in SPA routers such as Nuxt/Vue Router).
    if bl == 0.0
        && bt == 0.0
        && left_num.is_none_or(|v| !v.is_finite() || v == 0.0)
        && top_num.is_none_or(|v| !v.is_finite() || v == 0.0)
        && !is_smooth_active(scope, root)
    {
        let p = if need_promise && group_entry.is_none() {
            promises::make_resolved_scroll_promise(scope, false)
        } else {
            None
        };
        return (p, (0.0, 0.0), false);
    }
    if should_smooth_scroll(scope, global, root, behavior) {
        let tx = snap_near_int(
            left_num
                .map(|lv| clamp_scroll_target(scope, global, root, is_vp, true, lv))
                .unwrap_or(bl),
        );
        let ty = snap_near_int(
            top_num
                .map(|tv| clamp_scroll_target(scope, global, root, is_vp, false, tv))
                .unwrap_or(bt),
        );
        if (tx - bl).abs() > 1e-6 || (ty - bt).abs() > 1e-6 {
            let same_ongoing = is_smooth_active(scope, root)
                && promises::matches_active_smooth_target(scope, root, tx, ty);
            if !same_ongoing {
                if is_smooth_active(scope, root) {
                    promises::settle_smooth_resolvers(scope, root, true);
                }
                let gen_id = bump_smooth_gen(scope, root);
                set_smooth_active(scope, root, true);
                promises::set_smooth_target(scope, root, tx, ty);
                schedule_smooth_scroll(scope, global, root, bl, bt, tx, ty, 0, gen_id);
            }
            if let Some(ge) = group_entry {
                promises::push_smooth_entry(scope, root, ge);
                return (None, (tx - bl, ty - bt), true);
            }
            if need_promise
                && let Some((promise, res_fn)) = promises::new_deferred_promise(scope, global)
            {
                promises::push_smooth_entry(scope, root, res_fn.into());
                return (Some(promise), (tx - bl, ty - bt), true);
            }
            return (None, (tx - bl, ty - bt), true);
        } else if is_smooth_active(scope, root) {
            cancel_smooth_scroll(scope, root);
            let t_bool = v8::Boolean::new(scope, true);
            def_own_hidden(scope, root, "_scrollSuppress", t_bool.into());
            set_num(scope, root, "scrollLeft", tx);
            set_num(scope, root, "scrollTop", ty);
            set_bool(scope, root, "_scrollSuppress", false);
            dispatch_scroll_event_only(scope, global, root, "scrollend");
        }
        let p = if need_promise && group_entry.is_none() {
            promises::make_resolved_scroll_promise(scope, false)
        } else {
            None
        };
        return (p, (0.0, 0.0), false);
    }
    let was_smooth = is_smooth_active(scope, root);
    cancel_smooth_scroll(scope, root);
    let t_bool = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_scrollSuppress", t_bool.into());
    if let Some(lv) = left_num {
        set_num(scope, this, "scrollLeft", snap_near_int(lv));
    }
    if let Some(tv) = top_num {
        set_num(scope, this, "scrollTop", snap_near_int(tv));
    }
    set_bool(scope, this, "_scrollSuppress", false);
    let al = get_prop(scope, root, "scrollLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let at = get_prop(scope, root, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    if al != bl || at != bt {
        fire_scroll(scope, global, this);
    } else if was_smooth {
        dispatch_scroll_event_only(scope, global, root, "scrollend");
    }
    let p = if need_promise && group_entry.is_none() {
        promises::make_resolved_scroll_promise(scope, false)
    } else {
        None
    };
    (p, (al - bl, at - bt), false)
}

pub(crate) fn perform_scroll_to_coords_ex<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
    left_num: Option<f64>,
    top_num: Option<f64>,
    behavior: &str,
    group_entry: Option<Local<'s, v8::Value>>,
) -> (Option<Local<'s, v8::Promise>>, (f64, f64), bool) {
    let need_promise = group_entry.is_none();
    perform_scroll_to_coords_inner(
        scope,
        global,
        this,
        left_num,
        top_num,
        behavior,
        group_entry,
        need_promise,
    )
}

pub(crate) fn el_scroll_to_f64(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    x: f64,
    y: f64,
) {
    let this = Local::new(scope, this);
    if fast_non_vp_elem_nid(this).is_none() && !is_element_receiver(scope, this) {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    }
    let left = if x.is_finite() { x } else { 0.0 };
    let top = if y.is_finite() { y } else { 0.0 };
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let _ = perform_scroll_to_coords_inner(
        scope,
        global,
        this,
        Some(left),
        Some(top),
        "auto",
        None,
        false,
    );
}

pub(crate) fn el_scroll_by_f64(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    dx: f64,
    dy: f64,
) {
    let this = Local::new(scope, this);
    let fast_nid = fast_non_vp_elem_nid(this);
    if fast_nid.is_none() && !is_element_receiver(scope, this) {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    }
    let dl = if dx.is_finite() { dx } else { 0.0 };
    let dt = if dy.is_finite() { dy } else { 0.0 };
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let root = root_scroller(scope, global, this);
    let (bl, bt) = if let Some(ni) = fast_nid
        && root.strict_equals(this.into())
        && is_unscrolled_fast(scope, global, root, false)
    {
        if dl == 0.0 && dt == 0.0 && !is_smooth_active(scope, root) {
            return;
        }
        let _ = ni;
        (0.0, 0.0)
    } else {
        let bl = get_prop(scope, root, "scrollLeft")
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        let bt = get_prop(scope, root, "scrollTop")
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        (bl, bt)
    };
    let _ = perform_scroll_to_coords_inner(
        scope,
        global,
        this,
        Some(bl + dl),
        Some(bt + dt),
        "auto",
        None,
        false,
    );
}

pub(crate) fn perform_scroll_to_coords<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'s, v8::Object>,
    left_num: Option<f64>,
    top_num: Option<f64>,
    behavior: &str,
) -> Option<Local<'s, v8::Promise>> {
    perform_scroll_to_coords_ex(scope, global, this, left_num, top_num, behavior, None).0
}

pub(super) fn rect_quad(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<(f64, f64, f64, f64)> {
    let r = call_method(scope, el, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let top = get_prop(scope, r, "top")?.number_value(scope)?;
    let left = get_prop(scope, r, "left")?.number_value(scope)?;
    let w = get_prop(scope, r, "width")?.number_value(scope)?;
    let h = get_prop(scope, r, "height")?.number_value(scope)?;
    Some((top, left, w, h))
}

webidl_cb!(pub(crate) fn cb_el_scroll_into_view(scope, args, mut rv) {
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    if !is_element_receiver(scope, this) {
        rv_opt(
            &mut rv,
            promises::make_type_error_rejected_promise(scope, "Illegal invocation"),
        );
        return;
    }
    let arg = args.get(0);
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:clickTarget", this.into());

    let opts = (!arg.is_null() && arg.is_object())
        .then(|| Local::<v8::Object>::try_from(arg).ok())
        .flatten();
    let mut block = if arg.is_false() {
        "end".to_string()
    } else {
        "start".to_string()
    };
    let mut inline = "nearest".to_string();
    let mut container = "all".to_string();
    let mut behavior = "auto".to_string();
    if let Some(o) = opts {
        const PRE: &str = "Failed to execute 'scrollIntoView' on 'Element'";
        v8::tc_scope!(let tc, scope);
        for (prop, allowed, dst) in [
            (
                "behavior",
                &["auto", "instant", "smooth"][..],
                &mut behavior,
            ),
            (
                "block",
                &["start", "center", "end", "nearest"][..],
                &mut block,
            ),
            (
                "inline",
                &["start", "center", "end", "nearest"][..],
                &mut inline,
            ),
            ("container", &["all", "nearest"][..], &mut container),
        ] {
            let pk = v8_str(tc, prop);
            let Some(v) = o.get(tc, pk.into()) else {
                if let Some(exc) = tc.exception() {
                    diting_runtime::tc_reset_safe!(tc);
                    rv_opt(&mut rv, promises::make_rejected_promise(tc, exc));
                }
                return;
            };
            if !v.is_undefined() {
                let Some(s) = v.to_string(tc) else {
                    if let Some(exc) = tc.exception() {
                        diting_runtime::tc_reset_safe!(tc);
                        rv_opt(&mut rv, promises::make_rejected_promise(tc, exc));
                    }
                    return;
                };
                let val = s.to_rust_string_lossy(tc);
                if !allowed.contains(&val.as_str()) {
                    let msg = format!("{PRE}: Failed to read the '{prop}' property from 'ScrollIntoViewOptions': The provided value '{val}' is not a valid enum value.");
                    rv_opt(&mut rv, promises::make_type_error_rejected_promise(tc, &msg));
                    return;
                }
                *dst = val;
            }
        }
    }

    rv_opt(
        &mut rv,
        fast_walk::execute_scroll_into_view(
            scope, global, this, &block, &inline, &container, &behavior,
        ),
    );
});

webidl_cb!(pub(crate) fn cb_el_scroll_to(scope, args, mut rv) {
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    if !is_element_receiver(scope, this) {
        rv_opt(
            &mut rv,
            promises::make_type_error_rejected_promise(scope, "Illegal invocation"),
        );
        return;
    }
    let (left_num, top_num, behavior) =
        match promises::eval_scroll_coords(scope, &args, "Element", "scrollTo") {
            Ok(v) => v,
            Err(exc) => {
                if let Some(e) = exc {
                    rv_opt(&mut rv, promises::make_rejected_promise(scope, e));
                }
                return;
            }
        };
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    rv_opt(&mut rv, perform_scroll_to_coords(scope, global, this, left_num, top_num, &behavior));
});

webidl_cb!(pub(crate) fn cb_el_scroll_by(scope, args, mut rv) {
    if scope.is_execution_terminating() {
        return;
    }
    let this = args.this();
    if !is_element_receiver(scope, this) {
        rv_opt(
            &mut rv,
            promises::make_type_error_rejected_promise(scope, "Illegal invocation"),
        );
        return;
    }
    let (dl, dt, behavior) = match promises::eval_scroll_coords(scope, &args, "Element", "scrollBy")
    {
        Ok(v) => v,
        Err(exc) => {
            if let Some(e) = exc {
                rv_opt(&mut rv, promises::make_rejected_promise(scope, e));
            }
            return;
        }
    };
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let root = root_scroller(scope, global, this);
    let bl = get_prop(scope, root, "scrollLeft")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let bt = get_prop(scope, root, "scrollTop")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let left_num = dl.map(|d| bl + d);
    let top_num = dt.map(|d| bt + d);
    rv_opt(&mut rv, perform_scroll_to_coords(scope, global, this, left_num, top_num, &behavior));
});

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout_host::{
        AnimCustomOverrides, DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle,
        DomIoStyleProps, DomSyncedFontFace, LayoutStyleHost, RegisteredPropReply, WritePlacement,
    };
    use diting_runtime::vm::Vm;
    use std::cell::Cell;
    use std::rc::Rc;

    struct ScrollAxisMockHost {
        wm: &'static str,
        dir: &'static str,
        dir_queries: Cell<u32>,
        wm_queries: Cell<u32>,
    }

    impl LayoutStyleHost for ScrollAxisMockHost {
        fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
            (0.0, 0.0)
        }
        fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
            false
        }
        fn has_layout_observers(&self) -> bool {
            false
        }
        fn invalidate_layout(&self, _: bool) {}
        fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
        fn csp_meta(&self, _: Option<&str>) -> bool {
            false
        }
        fn set_viewport(&self, _: f32, _: f32) {}
        fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
        fn document_base_url(&self) -> String {
            String::new()
        }
        fn document_write(&self, _: Option<&str>) -> Vec<WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, arg2: &str) -> String {
            let prop = arg2.split('|').next().unwrap_or("");
            match prop {
                "writing-mode" => {
                    self.wm_queries.set(self.wm_queries.get() + 1);
                    self.wm.to_string()
                }
                "direction" => {
                    self.dir_queries.set(self.dir_queries.get() + 1);
                    self.dir.to_string()
                }
                _ => String::new(),
            }
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
            RegisteredPropReply::Info(None)
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn set_anim_custom_overrides(&self, _: AnimCustomOverrides) -> bool {
            false
        }
        fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
        fn layout_rect(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
            None
        }
        fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
            None
        }
        fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            None
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            None
        }
        fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
            DomFallbackBoxGeom::default()
        }
        fn is_viewport_fixed(&self, _: i32) -> bool {
            false
        }
        fn is_scroll_container(&self, _: i32, _: &str) -> bool {
            false
        }
        fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
            None
        }
        fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
            None
        }
        fn paint_order(&self) -> Vec<i32> {
            Vec::new()
        }
        fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
            None
        }
        fn observer_geom_stamp(&self) -> String {
            String::new()
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn inner_text_style(&self, _: i32) -> Option<DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<DomFontCssRule> {
            Vec::new()
        }
    }

    #[test]
    fn wave21a_negative_scroll_axis_direct_layout_host_rtl_and_vertical_rl() {
        for &(wm, dir, exp_x, exp_y, exp_dir_on_y) in &[
            ("horizontal-tb", "ltr", false, false, false),
            ("horizontal-tb", "rtl", true, false, false),
            ("vertical-rl", "ltr", true, false, true),
            ("vertical-rl", "rtl", true, true, true),
            ("vertical-lr", "ltr", false, false, true),
            ("vertical-lr", "rtl", false, true, true),
            ("sideways-rl", "ltr", true, false, true),
            ("sideways-rl", "rtl", true, true, true),
            ("sideways-lr", "ltr", false, true, true),
            ("sideways-lr", "rtl", false, false, true),
        ] {
            let mut vm = Vm::new();
            let realm = crate::attach_realm_state(&mut vm);
            let dom = diting_dom::DomTree::new();
            let doc = dom.document();
            let div = dom.new_node(diting_dom::NodeData::Element {
                name: diting_dom::diting_html5ever::QualName::new(
                    None,
                    diting_dom::diting_html5ever::ns!(html),
                    diting_dom::diting_html5ever::LocalName::from("div"),
                ),
                attrs: Vec::new(),
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            });
            dom.append_child(doc, div);
            let div_nid = div.raw() as i32;
            crate::set_dom_tree(&mut vm, Some(dom));
            let host = Rc::new(ScrollAxisMockHost {
                wm,
                dir,
                dir_queries: Cell::new(0),
                wm_queries: Cell::new(0),
            });
            realm.set_layout_host(host.clone());

            vm.with_scope(|scope| {
                crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
                let global = scope.get_current_context().global(scope);
                // Poison JS `getComputedStyle` so any fallback call panics via JS throw.
                let src = v8::String::new(
                    scope,
                    "globalThis.getComputedStyle = () => { throw new Error('must not call JS getComputedStyle'); };",
                )
                .unwrap();
                let sc = v8::Script::compile(scope, src, None).unwrap();
                let _ = sc.run(scope).unwrap();

                let proto = v8::Object::new(scope);
                let el = crate::dom_wrapper::alloc_dom_node_packed(
                    scope,
                    proto,
                    div_nid,
                    crate::dom_wrapper::DOM_BRAND_ELEMENT | crate::dom_wrapper::DOM_BRAND_HTML,
                )
                .unwrap();

                // Verify Y-axis (scrollTop) never queries `direction` under `horizontal-tb`.
                host.dir_queries.set(0);
                assert_eq!(
                    is_negative_scroll_axis(scope, global, el, false),
                    exp_y,
                    "Y axis mismatch for wm={wm} dir={dir}"
                );
                assert_eq!(
                    host.dir_queries.get() > 0,
                    exp_dir_on_y,
                    "unexpected direction query count for Y axis wm={wm} dir={dir}"
                );

                // Verify X-axis (scrollLeft) matches spec for all writing modes & RTL.
                assert_eq!(
                    is_negative_scroll_axis(scope, global, el, true),
                    exp_x,
                    "X axis mismatch for wm={wm} dir={dir}"
                );

                // Verify writing_mode_and_rtl also avoids JS getComputedStyle.
                let (got_wm, got_rtl) = writing_mode_and_rtl(scope, global, el);
                assert_eq!(got_wm, wm);
                assert_eq!(got_rtl, dir == "rtl");
                assert!(host.wm_queries.get() >= 3);
            });
        }
    }
}
