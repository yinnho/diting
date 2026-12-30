//! Fast-path box geometry, zoom, and iframe-viewport helpers split out of
//! `domcore_elem_box.rs` via `#[path = "domcore_elem_box_fast.rs"]`.

use std::fmt::Write as _;

use v8::Local;

use super::super::domcore_node::nid_i32;
use super::{
    MockBoxInfo, MockBoxWidth, format_iframe_vp_arg, is_mock_block_container_tag_checked,
    is_viewport_root, offset_parent_native, query_layout_rect_fast, query_local_rect_fast,
    query_mock_box_info, viewport_bar, win_dim,
};
use crate::webidl::cssom::font_presence::{
    clean_f32_coord, display_none_rust, font_box_wh, inline_px_rust, is_iframe_doc_fast,
};
use crate::webidl::fetch::blob_form::{call_global, get_prop};

/// Resolved iframe-viewport & fast-connectivity state for one element `nid`.
#[derive(Clone, Copy)]
pub(super) enum ResolvedIframeVp {
    /// Connected to the main document (`dom.is_connected(nid) == true`).
    MainDoc,
    /// Connected to a live iframe whose host `<iframe>` is connected to the main doc.
    CachedIframe((f32, f32, bool)),
    /// Uncached iframe subtree whose host `<iframe>` connectivity is `host_connected`.
    UncachedIframe {
        vp: (f32, f32, bool),
        host_connected: bool,
    },
    /// Detached or foreign document (not main-connected, not a live iframe).
    Other,
}

impl ResolvedIframeVp {
    #[inline]
    pub(super) fn vp(self) -> Option<(f32, f32, bool)> {
        match self {
            Self::CachedIframe(v) | Self::UncachedIframe { vp: v, .. } => Some(v),
            Self::MainDoc | Self::Other => None,
        }
    }

    #[inline]
    pub(super) fn is_fast_connected(self) -> bool {
        matches!(
            self,
            Self::MainDoc
                | Self::CachedIframe(_)
                | Self::UncachedIframe {
                    host_connected: true,
                    ..
                }
        )
    }
}

pub(super) fn check_elem_brand_nid(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    require_html: bool,
) -> Option<Option<i32>> {
    let want = if require_html {
        crate::dom_wrapper::DOM_BRAND_HTML
    } else {
        crate::dom_wrapper::DOM_BRAND_ELEMENT
    };
    if let Some((nid_raw, b)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, this)
        && (b & want) != 0
    {
        return Some((nid_raw >= 0).then_some(nid_raw));
    }
    crate::webidl::core::convert::illegal_invocation(scope);
    None
}

pub(super) fn resolve_iframe_vp_status(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid: i32,
) -> ResolvedIframeVp {
    match crate::layout_host::with_layout_host_ref(scope, |h| h.cached_iframe_viewport(nid))
        .flatten()
    {
        Some(crate::layout_host::IframeVpLookup::MainDoc) => return ResolvedIframeVp::MainDoc,
        Some(crate::layout_host::IframeVpLookup::CachedIframe {
            w, h, no_scroll, ..
        }) => return ResolvedIframeVp::CachedIframe((w, h, no_scroll)),
        Some(crate::layout_host::IframeVpLookup::UncachedSubtree { root_nid }) => {
            if !is_iframe_doc_fast(scope, global, el) {
                return ResolvedIframeVp::Other;
            }
            let Some(ivp) = call_global(scope, global, "_ditingIframeViewport", &[el.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return ResolvedIframeVp::Other;
            };
            let iw = get_prop(scope, ivp, "w")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(300.0) as f32;
            let ih = get_prop(scope, ivp, "h")
                .and_then(|v| v.number_value(scope))
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(150.0) as f32;
            let no_scroll = crate::webidl::core::v8_util::prop_bool(scope, ivp, "noScroll");
            let host_is_main_connected = get_prop(scope, el, "ownerDocument")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "_iframeEl"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|fe| nid_i32(scope, fe))
                .and_then(|fnid| crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(fnid)))
                == Some(true);
            if host_is_main_connected {
                crate::layout_host::with_layout_host_ref(scope, |h| {
                    h.store_iframe_viewport(root_nid, iw, ih, no_scroll);
                });
            }
            return ResolvedIframeVp::UncachedIframe {
                vp: (iw, ih, no_scroll),
                host_connected: host_is_main_connected,
            };
        }
        None => {}
    }
    if !is_iframe_doc_fast(scope, global, el) {
        return ResolvedIframeVp::Other;
    }
    let Some(ivp) = call_global(scope, global, "_ditingIframeViewport", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return ResolvedIframeVp::Other;
    };
    let iw = get_prop(scope, ivp, "w")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(300.0) as f32;
    let ih = get_prop(scope, ivp, "h")
        .and_then(|v| v.number_value(scope))
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(150.0) as f32;
    let no_scroll = crate::webidl::core::v8_util::prop_bool(scope, ivp, "noScroll");
    ResolvedIframeVp::UncachedIframe {
        vp: (iw, ih, no_scroll),
        host_connected: false,
    }
}

pub(super) fn query_node_css_zoom_with_ivp(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    ivp: Option<(f32, f32, bool)>,
) -> f64 {
    match crate::layout_host::with_layout_host_ref(scope, |h| h.css_zoom_in(nid, ivp)) {
        Some(z) if z.is_finite() && z > 0.0 => clean_f32_coord(z),
        _ => 1.0,
    }
}

/// CSSOM `currentCSSZoom`: check effective zoom FIRST via zero-clone
/// `LayoutStyleHost::css_zoom_in`. When zoom == `1.0` (99.99% of elements),
/// return `1.0` immediately without calling V8 `isConnected` or walking
/// ancestors with `has_display_none_in_chain`.
pub(super) fn query_current_css_zoom_with_ivp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid: i32,
    ivp: Option<(f32, f32, bool)>,
) -> f64 {
    let z = query_node_css_zoom_with_ivp(scope, nid, ivp);
    if (z - 1.0).abs() <= 1e-6 {
        return 1.0;
    }
    let conn = get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope));
    if !conn {
        return 1.0;
    }
    let hidden =
        crate::layout_host::with_layout_host_ref(scope, |h| h.has_display_none_chain_in(nid, ivp))
            .flatten()
            .unwrap_or_else(|| {
                super::super::intersection_geom::has_display_none_in_chain(scope, global, el)
            });
    if hidden {
        return 1.0;
    }
    z
}

pub(super) fn query_client_offset_geom_with_ivp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid: i32,
    ivp: Option<(f32, f32, bool)>,
    fast_connected: bool,
    need_offset_parent: bool,
) -> Option<[f64; 6]> {
    let mut op_arg = if need_offset_parent {
        let fast_op = if fast_connected {
            crate::layout_host::with_layout_host_ref(scope, |h| h.offset_parent_nid(nid, ivp))
                .flatten()
        } else {
            None
        };
        match fast_op {
            Some(Some(pnid)) => pnid.to_string(),
            Some(None) => String::new(),
            None => offset_parent_native(scope, global, el)
                .and_then(|o| nid_i32(scope, o))
                .map(|i| i.to_string())
                .unwrap_or_default(),
        }
    } else {
        String::new()
    };
    if let Some((iw, ih, no_scroll)) = ivp {
        op_arg.push('@');
        op_arg.push_str(&format_iframe_vp_arg(iw, ih, no_scroll));
    }
    crate::layout_host::with_layout_host_ref(scope, |h| h.client_offset_geom(nid, &op_arg))
        .flatten()
}

fn is_replaced_client_tag_name(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("img")
        || tag.eq_ignore_ascii_case("iframe")
        || tag.eq_ignore_ascii_case("input")
        || tag.eq_ignore_ascii_case("textarea")
        || tag.eq_ignore_ascii_case("select")
        || tag.eq_ignore_ascii_case("button")
        || tag.eq_ignore_ascii_case("canvas")
        || tag.eq_ignore_ascii_case("video")
        || tag.eq_ignore_ascii_case("audio")
        || tag.eq_ignore_ascii_case("svg")
        || tag.eq_ignore_ascii_case("object")
        || tag.eq_ignore_ascii_case("embed")
}

fn is_non_replaced_client_tag_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
) -> bool {
    if let Some(nid) = nid_opt
        && let Some(non_replaced) = crate::dom_direct::with_dom_tree(scope, |h| {
            let tag = h.raw_tag_name(nid);
            !tag.is_empty() && !is_replaced_client_tag_name(&tag)
        })
    {
        return non_replaced;
    }
    get_prop(scope, el, "localName")
        .filter(|v| v.is_string())
        .is_some_and(|v| {
            let ln = v.to_rust_string_lossy(scope);
            !is_replaced_client_tag_name(&ln)
        })
}

pub(super) fn is_display_none_with_ivp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
    ivp: Option<(f32, f32, bool)>,
) -> bool {
    if let Some(nid) = nid_opt
        && let Some(is_none) =
            crate::layout_host::with_layout_host_ref(scope, |h| h.is_display_none_in(nid, ivp))
                .flatten()
    {
        return is_none;
    }
    display_none_rust(scope, global, el)
}

pub(super) fn el_extent_with_ivp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
    ivp: Option<(f32, f32, bool)>,
    axis_w: bool,
    fallback: f64,
) -> f64 {
    let axis_k = if axis_w { "w" } else { "h" };
    if is_viewport_root(scope, el) {
        if let Some((iw, ih, _)) = ivp {
            return if axis_w { f64::from(iw) } else { f64::from(ih) };
        }
        return win_dim(scope, global, axis_w);
    }
    if is_display_none_with_ivp(scope, global, el, nid_opt, ivp) {
        return 0.0;
    }
    if let Some((fw, fh)) = font_box_wh(scope, global, el) {
        return if axis_w { fw } else { fh };
    }
    if let Some(nid) = nid_opt {
        if let Some(ivp_val) = ivp {
            let box_opt = crate::layout_host::with_layout_host_ref(scope, |h| {
                h.local_geom(nid, Some(ivp_val))
                    .map(|g| (g[2], g[3]))
                    .or_else(|| h.layout_rect(nid, Some(ivp_val)).map(|r| (r[2], r[3])))
            })
            .flatten();
            if let Some((w, h)) = box_opt {
                let n = if axis_w { w } else { h };
                if n.is_finite() {
                    let z = query_current_css_zoom_with_ivp(scope, global, el, nid, Some(ivp_val));
                    let unzoomed = if (z - 1.0).abs() > 1e-6 { n / z } else { n };
                    return unzoomed.round();
                }
            }
            for helper in ["_ditingLocalBox", "_ditingLayoutBox"] {
                if let Some(lb) = call_global(scope, global, helper, &[el.into()])
                    .filter(|v| v.boolean_value(scope))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    && let Some(n) = get_prop(scope, lb, axis_k).and_then(|v| v.number_value(scope))
                {
                    let z = query_current_css_zoom_with_ivp(scope, global, el, nid, Some(ivp_val));
                    let unzoomed = if (z - 1.0).abs() > 1e-6 { n / z } else { n };
                    return unzoomed.round();
                }
            }
        } else if let Some((_, _, w, h)) =
            query_local_rect_fast(scope, nid).or_else(|| query_layout_rect_fast(scope, nid))
        {
            let raw = if axis_w { w } else { h };
            let z = query_current_css_zoom_with_ivp(scope, global, el, nid, None);
            let unzoomed = if (z - 1.0).abs() > 1e-6 { raw / z } else { raw };
            return unzoomed.round();
        }
    }
    let eff_fallback = if axis_w
        && fallback == 100.0
        && is_mock_block_container_tag_checked(scope, global, el, false)
    {
        match query_mock_box_info(scope, el) {
            MockBoxInfo {
                width: MockBoxWidth::Explicit(px),
                ..
            } => px,
            MockBoxInfo {
                width: MockBoxWidth::Shrink,
                ..
            } => fallback,
            MockBoxInfo {
                width: MockBoxWidth::Block | MockBoxWidth::Unknown,
                ..
            } => (win_dim(scope, global, true) - 20.0).max(100.0),
        }
    } else {
        fallback
    };
    inline_px_rust(
        scope,
        global,
        el,
        if axis_w { "width" } else { "height" },
        eff_fallback,
    )
    .round()
}

#[inline]
fn known_detached_no_foreign(scope: &v8::PinScope<'_, '_>, nid: i32) -> bool {
    let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) else {
        return false;
    };
    if fp.foreign_doc_state.get() != 0 {
        return false;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| !h.is_connected(nid)).unwrap_or(false)
}

pub(super) fn cb_geom_offset_extent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
    axis_w: bool,
) -> f64 {
    if let Some(nid) = nid_opt
        && known_detached_no_foreign(scope, nid)
    {
        return 0.0;
    }
    let (ivp, fast_conn) = match nid_opt {
        Some(nid) => {
            let st = resolve_iframe_vp_status(scope, global, this, nid);
            (st.vp(), st.is_fast_connected())
        }
        None => (None, false),
    };
    let conn = fast_conn
        || get_prop(scope, this, "isConnected").is_some_and(|v| v.boolean_value(scope))
        || call_global(scope, global, "_ditingIframeDoc", &[this.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|d| get_prop(scope, d, "_iframeEl"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|ie| get_prop(scope, ie, "isConnected"))
            .is_some_and(|v| v.boolean_value(scope));
    if conn {
        el_extent_with_ivp(
            scope,
            global,
            this,
            nid_opt,
            ivp,
            axis_w,
            if axis_w { 100.0 } else { 20.0 },
        )
    } else {
        0.0
    }
}

pub(super) fn cb_geom_client_extent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
    axis_w: bool,
) -> f64 {
    let is_vp = is_viewport_root(scope, this);
    let (ivp, fast_conn) = match nid_opt {
        Some(nid) => {
            let st = resolve_iframe_vp_status(scope, global, this, nid);
            (st.vp(), st.is_fast_connected())
        }
        None => (None, false),
    };
    if is_vp {
        let base = el_extent_with_ivp(
            scope,
            global,
            this,
            nid_opt,
            ivp,
            axis_w,
            if axis_w { 100.0 } else { 20.0 },
        );
        return (base - viewport_bar(scope, global, this, axis_w)).max(0.0);
    }
    let is_non_replaced_inline = is_non_replaced_client_tag_fast(scope, this, nid_opt)
        && nid_opt
            .and_then(|nid| {
                crate::layout_host::with_layout_host_ref(scope, |h| h.is_inline_display(nid, ivp))
                    .flatten()
            })
            .unwrap_or_else(|| {
                call_global(scope, global, "getComputedStyle", &[this.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|cs| get_prop(scope, cs, "display"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .is_some_and(|d| d == "inline" || d == "inline list-item")
            });
    if is_non_replaced_inline {
        return 0.0;
    }
    if let Some(nid) = nid_opt
        && let Some(g) =
            query_client_offset_geom_with_ivp(scope, global, this, nid, ivp, fast_conn, false)
    {
        let val = if axis_w { g[2] } else { g[3] };
        if val > 0.0 {
            font_box_wh(scope, global, this)
                .map(|(fw, fh)| if axis_w { fw } else { fh })
                .unwrap_or(val)
        } else {
            0.0
        }
    } else {
        el_extent_with_ivp(
            scope,
            global,
            this,
            nid_opt,
            ivp,
            axis_w,
            if axis_w { 100.0 } else { 20.0 },
        )
    }
}

pub(super) fn cb_geom_scroll_extent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
    axis_w: bool,
) -> f64 {
    let this = Local::new(scope, this);
    let extent_el = super::viewport_storage_el(scope, global, this);
    let ext_nid = if extent_el.strict_equals(this.into()) {
        nid_opt
    } else {
        nid_i32(scope, extent_el)
    };
    if let Some(ni) = ext_nid {
        let ivp = resolve_iframe_vp_status(scope, global, extent_el, ni).vp();
        let mut stack_buf = [0u8; 48];
        let a2_owned: String;
        let a2_str: &str = match ivp {
            None => "",
            Some((w, h, no_scroll)) => {
                struct SliceW<'a>(&'a mut [u8], usize);
                impl std::fmt::Write for SliceW<'_> {
                    fn write_str(&mut self, s: &str) -> std::fmt::Result {
                        let b = s.as_bytes();
                        if self.1 + b.len() > self.0.len() {
                            return Err(std::fmt::Error);
                        }
                        self.0[self.1..self.1 + b.len()].copy_from_slice(b);
                        self.1 += b.len();
                        Ok(())
                    }
                }
                let mut sw = SliceW(&mut stack_buf, 0);
                let ok = if no_scroll {
                    write!(sw, "{w},{h},noscroll").is_ok()
                } else {
                    write!(sw, "{w},{h}").is_ok()
                };
                if ok {
                    let len = sw.1;
                    // SAFETY: Only valid UTF-8 written via `std::fmt::Write`.
                    unsafe { std::str::from_utf8_unchecked(&stack_buf[..len]) }
                } else {
                    a2_owned = format_iframe_vp_arg(w, h, no_scroll);
                    &a2_owned
                }
            }
        };
        if let Some(pair) =
            crate::layout_host::with_layout_host_ref(scope, |h| h.scroll_extent(ni, a2_str))
                .flatten()
        {
            let chosen = if axis_w { pair[0] } else { pair[1] };
            let z = query_current_css_zoom_with_ivp(scope, global, extent_el, ni, ivp);
            let unzoomed = if (z - 1.0).abs() > 1e-6 {
                chosen / z
            } else {
                chosen
            };
            return unzoomed.round().max(0.0);
        }
        return el_extent_with_ivp(
            scope,
            global,
            this,
            nid_opt,
            ivp,
            axis_w,
            if axis_w { 100.0 } else { 20.0 },
        );
    }
    super::el_extent(
        scope,
        global,
        this,
        axis_w,
        if axis_w { 100.0 } else { 20.0 },
    )
}
