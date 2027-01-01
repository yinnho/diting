//! Fast zero-`global` geometry getters, cached 5-field `DOMRect` allocator,
//! and warm-cache `getBoundingClientRect` + CSS transition snapshot gate split
//! out of `domcore_elem_box.rs` via `#[path = "domcore_elem_box_gbcr.rs"]`.

use std::cell::RefCell;
use std::fmt::Write as _;

use v8::Local;

use crate::webidl::cssom::font_presence::{clean_f32_coord, clean_rect4};
use crate::webidl::fetch::blob_form::get_prop;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BoxTagClass {
    Normal,
    HtmlOrBody,
    Option,
}

#[inline]
pub(super) fn classify_box_tag(scope: &v8::PinScope<'_, '_>, nid: i32) -> BoxTagClass {
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let Some(el) = rv
            .get(diting_dom::NodeId::new(nid as u32))
            .and_then(|n| n.as_element())
        else {
            return BoxTagClass::Normal;
        };
        let tag = el.local.as_str();
        if tag.eq_ignore_ascii_case("html") || tag.eq_ignore_ascii_case("body") {
            BoxTagClass::HtmlOrBody
        } else if tag.eq_ignore_ascii_case("option") {
            BoxTagClass::Option
        } else {
            BoxTagClass::Normal
        }
    })
    .unwrap_or(BoxTagClass::HtmlOrBody)
}

#[inline]
pub(super) fn classify_box_tag_fast(
    scope: &v8::PinScope<'_, '_>,
    nid: i32,
    tag_id: u8,
) -> BoxTagClass {
    // Packed KNOWN_HTML_TAG_ID: 13 = option, 22 = body, 23 = html.
    // Any other non-zero known HTML tag cannot be html/body/option (zero DomTree borrow!).
    if tag_id != 0 {
        return match tag_id {
            22 | 23 => BoxTagClass::HtmlOrBody,
            13 => BoxTagClass::Option,
            _ => BoxTagClass::Normal,
        };
    }
    classify_box_tag(scope, nid)
}

#[inline]
pub(super) fn check_elem_brand_nid_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    require_html: bool,
) -> Option<(Option<i32>, u8)> {
    if let Some((nid_raw, b)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) {
        let want = if require_html {
            crate::dom_wrapper::DOM_BRAND_HTML
        } else {
            crate::dom_wrapper::DOM_BRAND_ELEMENT
        };
        if (b & want) != 0 {
            let tag_id = crate::dom_wrapper::dom_brand_tag_id(b);
            return Some(((nid_raw >= 0).then_some(nid_raw), tag_id));
        }
        crate::webidl::core::convert::illegal_invocation(scope);
        return None;
    }
    super::fast::check_elem_brand_nid(scope, this, require_html).map(|nid| (nid, 0))
}

struct StackFmtBuf {
    buf: [u8; 64],
    len: usize,
}

impl StackFmtBuf {
    #[inline]
    fn new() -> Self {
        Self {
            buf: [0; 64],
            len: 0,
        }
    }

    #[inline]
    fn as_str(&self) -> &str {
        // SAFETY: Only valid UTF-8 written via `std::fmt::Write::write_str`.
        unsafe { std::str::from_utf8_unchecked(&self.buf[..self.len]) }
    }
}

impl std::fmt::Write for StackFmtBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let b = s.as_bytes();
        let avail = self.buf.len().saturating_sub(self.len);
        if b.len() > avail {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
        Ok(())
    }
}

#[inline]
fn format_op_ivp_stack(
    buf: &mut StackFmtBuf,
    op_nid: Option<i32>,
    ivp: Option<(f32, f32, bool)>,
) -> bool {
    if let Some(p) = op_nid
        && write!(buf, "{p}").is_err()
    {
        return false;
    }
    if let Some((w, h, no_scroll)) = ivp {
        let res = if no_scroll {
            write!(buf, "@{w},{h},noscroll")
        } else {
            write!(buf, "@{w},{h}")
        };
        if res.is_err() {
            return false;
        }
    }
    true
}

#[inline]
fn format_ivp_stack(buf: &mut StackFmtBuf, ivp: Option<(f32, f32, bool)>) -> bool {
    if let Some((w, h, no_scroll)) = ivp {
        let res = if no_scroll {
            write!(buf, "{w},{h},noscroll")
        } else {
            write!(buf, "{w},{h}")
        };
        if res.is_err() {
            return false;
        }
    }
    true
}

/// Zero-`CallbackScope`, zero-`OWNER`-TLS fast path for `cb_el_geom_get`
/// (modes `0..=8` on packed DOM elements, skipping `CallbackScope` & TLS on
/// cached `offsetWidth`/`offsetHeight`/`offsetTop`/`offsetLeft`/`clientWidth`/
/// `clientHeight`/`scrollWidth`/`scrollHeight` and null `offsetParent`).
#[inline]
pub(super) fn try_fast_geom_get_zero_tls(
    isolate: &v8::Isolate,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let Ok(mode_v) = Local::<v8::Int32>::try_from(args.data()) else {
        return false;
    };
    let mode = mode_v.value();
    let this = args.this();
    // fast-path: non-packed/proxy/wrong-brand receivers return false so slow throws/resolves.
    let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    let want = if mode <= 4 {
        crate::dom_wrapper::DOM_BRAND_HTML
    } else {
        crate::dom_wrapper::DOM_BRAND_ELEMENT
    };
    if (brand & want) == 0 || nid < 0 {
        return false;
    }
    let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(isolate) else {
        return false;
    };
    let ptr = fp.realm_state.get();
    if ptr.is_null() {
        return false;
    }
    // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
    let st = unsafe { &*ptr };
    let host_g = st.layout_host.borrow();
    let Some(h) = host_g.as_deref() else {
        return false;
    };
    let need_trans_snap = |nid_i: i32| -> bool {
        if st.has_trans_snap_bit(nid_i) {
            return false;
        }
        let connected = st
            .dom_tree
            .borrow()
            .as_ref()
            .is_some_and(|d| d.is_connected(diting_dom::NodeId::new(nid_i as u32)));
        connected && crate::webidl::anim::anim_trans_snap::sheet_may_have_transition_realm(st)
    };
    match mode {
        0 | 1 | 5 | 6 => {
            let Some(v) = h.fast_elem_box_size(nid, mode as u8) else {
                return false;
            };
            if mode <= 1 && need_trans_snap(nid) {
                return false;
            }
            rv.set_double(v);
            true
        }
        2 | 3 => {
            let Some(ivp_res) = h.cached_iframe_viewport(nid) else {
                return false;
            };
            let ivp = match ivp_res {
                crate::layout_host::IframeVpLookup::MainDoc => None,
                crate::layout_host::IframeVpLookup::CachedIframe {
                    w, h, no_scroll, ..
                } => Some((w, h, no_scroll)),
                crate::layout_host::IframeVpLookup::UncachedSubtree { .. } => return false,
            };
            let Some(op_res) = h.offset_parent_nid(nid, ivp) else {
                return false;
            };
            let mut buf = StackFmtBuf::new();
            if !format_op_ivp_stack(&mut buf, op_res, ivp) {
                return false;
            }
            let Some(g) = h.client_offset_geom(nid, buf.as_str()) else {
                return false;
            };
            if need_trans_snap(nid) {
                return false;
            }
            rv.set_double(if mode == 2 { g[4] } else { g[5] });
            true
        }
        4 => {
            let Some(ivp_res) = h.cached_iframe_viewport(nid) else {
                return false;
            };
            let ivp = match ivp_res {
                crate::layout_host::IframeVpLookup::MainDoc => None,
                crate::layout_host::IframeVpLookup::CachedIframe {
                    w, h, no_scroll, ..
                } => Some((w, h, no_scroll)),
                crate::layout_host::IframeVpLookup::UncachedSubtree { .. } => return false,
            };
            if matches!(h.offset_parent_nid(nid, ivp), Some(None)) {
                rv.set_null();
                return true;
            }
            false
        }
        7 | 8 => {
            let tag_id = crate::dom_wrapper::dom_brand_tag_id(brand);
            if tag_id == 0 || tag_id == 22 || tag_id == 23 {
                return false;
            }
            let Some(ivp_res) = h.cached_iframe_viewport(nid) else {
                return false;
            };
            let ivp = match ivp_res {
                crate::layout_host::IframeVpLookup::MainDoc => None,
                crate::layout_host::IframeVpLookup::CachedIframe {
                    w, h, no_scroll, ..
                } => Some((w, h, no_scroll)),
                crate::layout_host::IframeVpLookup::UncachedSubtree { .. } => return false,
            };
            let mut buf = StackFmtBuf::new();
            if !format_ivp_stack(&mut buf, ivp) {
                return false;
            }
            let Some(pair) = h.scroll_extent(nid, buf.as_str()) else {
                return false;
            };
            let z = h.css_zoom_in(nid, ivp);
            if (z - 1.0).abs() > 1e-6 {
                return false;
            }
            let chosen = if mode == 7 { pair[0] } else { pair[1] };
            rv.set_double(chosen.round().max(0.0));
            true
        }
        _ => false,
    }
}

/// Zero-`global` pure-Rust fast paths for `cb_el_geom_get` modes `0..=8` on
/// packed DOM elements. Returns `true` if `rv` was populated.
#[inline]
pub(super) fn try_fast_geom_get(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    tag_id: u8,
    mode: i32,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    match mode {
        0 | 1 | 5 | 6 => {
            if let Some(v) = crate::layout_host::with_layout_host_ref(scope, |h| {
                h.fast_elem_box_size(nid, mode as u8)
            })
            .flatten()
            {
                rv.set_double(v);
                return true;
            }
        }
        2 | 3 => {
            let fast_off = crate::layout_host::with_layout_host_ref(scope, |h| {
                let ivp = match h.cached_iframe_viewport(nid)? {
                    crate::layout_host::IframeVpLookup::MainDoc => None,
                    crate::layout_host::IframeVpLookup::CachedIframe {
                        w, h, no_scroll, ..
                    } => Some((w, h, no_scroll)),
                    crate::layout_host::IframeVpLookup::UncachedSubtree { .. } => return None,
                };
                let op_res = h.offset_parent_nid(nid, ivp)?;
                let mut buf = StackFmtBuf::new();
                if !format_op_ivp_stack(&mut buf, op_res, ivp) {
                    return None;
                }
                let g = h.client_offset_geom(nid, buf.as_str())?;
                Some(if mode == 2 { g[4] } else { g[5] })
            })
            .flatten();
            if let Some(n) = fast_off {
                rv.set_double(n);
                return true;
            }
        }
        4 => {
            let fast_op = crate::layout_host::with_layout_host_ref(scope, |h| {
                let ivp = match h.cached_iframe_viewport(nid)? {
                    crate::layout_host::IframeVpLookup::MainDoc => None,
                    crate::layout_host::IframeVpLookup::CachedIframe {
                        w, h, no_scroll, ..
                    } => Some((w, h, no_scroll)),
                    crate::layout_host::IframeVpLookup::UncachedSubtree { .. } => return None,
                };
                Some((ivp.is_some(), h.offset_parent_nid(nid, ivp)?))
            })
            .flatten();
            if let Some((is_iframe, op_opt)) = fast_op {
                match op_opt {
                    None => {
                        rv.set_null();
                        return true;
                    }
                    Some(pnid) => {
                        if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, pnid) {
                            rv.set(hit.into());
                            return true;
                        }
                        if !is_iframe {
                            let global = scope.get_current_context().global(scope);
                            if let Some(obj) =
                                super::super::dom_wrap_sel::wrap_el_nid_fast(scope, global, pnid)
                            {
                                rv.set(obj.into());
                                return true;
                            }
                        }
                    }
                }
            }
        }
        7 | 8 if classify_box_tag_fast(scope, nid, tag_id) != BoxTagClass::HtmlOrBody => {
            let axis_w = mode == 7;
            let fast_se = crate::layout_host::with_layout_host_ref(scope, |h| {
                let ivp = match h.cached_iframe_viewport(nid)? {
                    crate::layout_host::IframeVpLookup::MainDoc => None,
                    crate::layout_host::IframeVpLookup::CachedIframe {
                        w, h, no_scroll, ..
                    } => Some((w, h, no_scroll)),
                    crate::layout_host::IframeVpLookup::UncachedSubtree { .. } => return None,
                };
                let mut buf = StackFmtBuf::new();
                if !format_ivp_stack(&mut buf, ivp) {
                    return None;
                }
                let pair = h.scroll_extent(nid, buf.as_str())?;
                let chosen = if axis_w { pair[0] } else { pair[1] };
                let z = h.css_zoom_in(nid, ivp);
                if (z - 1.0).abs() <= 1e-6 {
                    Some(chosen.round().max(0.0))
                } else {
                    None
                }
            })
            .flatten();
            if let Some(n) = fast_se {
                rv.set_double(n);
                return true;
            }
        }
        _ => {}
    }
    false
}

const PRIV_DOM_RECT_ALLOC: &[u8] = b"diting#g:rectAlloc";

/// Fast native `DOMRect` constructor bypassing `global.DOMRect` lookup, JS
/// `cb_ctor` (`format!`, `Vec`, `4x conv_slot`, double `v8::Number` boxing)
/// via a per-realm cached 5-internal-field `cb_noop` allocator.
#[inline]
pub(super) fn new_dom_rect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Option<Local<'s, v8::Object>> {
    let fast_fn = crate::webidl::core::v8_util::priv_get_fn(scope, global, PRIV_DOM_RECT_ALLOC)
        .or_else(|| {
            let dr = get_prop(scope, global, "DOMRect")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            let safe_fields = crate::webidl::core::install::safe_non_packed_field_count(5);
            let probe = dr.new_instance(scope, &[])?;
            let is_native = probe.internal_field_count() == safe_fields
                && probe
                    .get_internal_field(scope, 0)
                    .and_then(|d| Local::<v8::Value>::try_from(d).ok())
                    .and_then(|v| v.int32_value(scope))
                    == Some(i32::from(crate::native::builtin_registry::BRAND_RECT));
            if !is_native {
                return None;
            }
            let pk = crate::webidl::core::v8_util::istr(scope, b"prototype");
            let proto = dr
                .get(scope, pk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            let tmpl = v8::FunctionTemplate::builder_raw(crate::webidl::core::v8_util::cb_noop)
                .build(scope);
            let cn = crate::webidl::core::v8_util::istr(scope, b"DOMRect");
            tmpl.set_class_name(cn);
            tmpl.instance_template(scope)
                .set_internal_field_count(safe_fields);
            let f = tmpl.get_function(scope)?;
            let _ = f.set(scope, pk.into(), proto.into());
            crate::webidl::core::v8_util::priv_set(scope, global, PRIV_DOM_RECT_ALLOC, f.into());
            Some(f)
        });
    if let Some(alloc_fn) = fast_fn {
        let obj = alloc_fn.new_instance(scope, &[])?;
        let brand = v8::Integer::new(
            scope,
            i32::from(crate::native::builtin_registry::BRAND_RECT),
        );
        let xv = v8::Number::new(scope, x);
        let yv = v8::Number::new(scope, y);
        let wv = v8::Number::new(scope, w);
        let hv = v8::Number::new(scope, h);
        obj.set_internal_field(0, brand.into());
        obj.set_internal_field(1, xv.into());
        obj.set_internal_field(2, yv.into());
        obj.set_internal_field(3, wv.into());
        obj.set_internal_field(4, hv.into());
        return Some(obj);
    }
    let ctor =
        get_prop(scope, global, "DOMRect").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let xv: Local<v8::Value> = v8::Number::new(scope, x).into();
    let yv: Local<v8::Value> = v8::Number::new(scope, y).into();
    let wv: Local<v8::Value> = v8::Number::new(scope, w).into();
    let hv: Local<v8::Value> = v8::Number::new(scope, h).into();
    ctor.new_instance(scope, &[xv, yv, wv, hv])
}

/// Cached per-stylesheet-epoch probe for whether ANY `<style>` element or
/// `ext_sheets` entry (including `<link>`, adopted, and CSSOM-edited sheets)
/// mentions `transition`, plus a 64-slot per-element no-transition memo keyed
/// by `(tree_id, layout_epoch, within_epoch, ext_rev, cssom_gen, nid)`.
struct GbcrTransCache {
    sheet_stamp: (u64, u64, u64, u64, u64),
    sheet_has_trans: bool,
    no_trans: [(u64, u64, u64, u64, u64, i32); 64],
}

impl Default for GbcrTransCache {
    fn default() -> Self {
        Self {
            sheet_stamp: (0, u64::MAX, u64::MAX, u64::MAX, u64::MAX),
            sheet_has_trans: true,
            no_trans: [(0, 0, 0, 0, 0, -1); 64],
        }
    }
}

thread_local! {
    static GBCR_TRANS_CACHE: RefCell<GbcrTransCache> = RefCell::new(GbcrTransCache::default());
}

const TRANS_WATCHED: [(&str, &str); 10] = [
    ("opacity", "1"),
    ("color", "rgb(0, 0, 0)"),
    ("background-color", "rgba(0, 0, 0, 0)"),
    ("transform", "none"),
    ("left", "auto"),
    ("top", "auto"),
    ("right", "auto"),
    ("bottom", "auto"),
    ("width", "auto"),
    ("height", "auto"),
];

/// Establish before-change transition style AFTER `layout_rect` has warmed the
/// element's real (main or iframe) layout cache, skipping the probe completely
/// when neither `this`'s inline `style` nor any stylesheet mentions `transition`
/// and passing `|vp=w,h` for iframes so we NEVER trigger a `(300, 150)` cascade.
pub(super) fn maybe_snapshot_gbcr_transition(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    nid_opt: Option<i32>,
    ivp: Option<(f32, f32, bool)>,
    fast_connected: bool,
) {
    let Some(nid) = nid_opt else {
        return;
    };
    if !fast_connected {
        if crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global)
            && crate::webidl::core::v8_util::priv_get_obj(
                scope,
                el,
                crate::webidl::anim::anim_lifecycle::PRIV_TRANS_LAST,
            )
            .is_none()
        {
            crate::webidl::anim::anim_transition::ensure_before_change_snapshot(
                scope, global, el, true,
            );
        }
        return;
    }
    let probe_info = crate::realm_state::with_active_realm_ref(scope, |st| {
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let tid = dom.tree_id();
        let within_ss = dom.within_stylesheet_epoch();
        let ss_ep = dom.stylesheet_epoch();
        let ext_rev = st.dom_core.borrow().ext_sheets.borrow().rev();
        let cssom_gen = st.cssom_anim_gen.get();
        let inline_has_trans = dom
            .with_node(diting_dom::NodeId::new(nid as u32), |n| {
                n.get_attribute("style").is_some_and(|s| {
                    crate::webidl::anim::anim_transition::contains_ascii_ci(s, "transition")
                        || crate::webidl::anim::anim_transition::contains_ascii_ci(s, "all")
                })
            })
            .unwrap_or(false);
        let sheet_has_trans = if inline_has_trans {
            true
        } else {
            let stamp = (tid, within_ss, ss_ep, ext_rev, cssom_gen);
            GBCR_TRANS_CACHE.with(|c| {
                let mut cache = c.borrow_mut();
                if cache.sheet_stamp == stamp {
                    return cache.sheet_has_trans;
                }
                let mut found = st
                    .dom_core
                    .borrow()
                    .ext_sheets
                    .borrow()
                    .values()
                    .any(|css| {
                        crate::webidl::anim::anim_transition::contains_ascii_ci(css, "transition")
                    });
                if !found && dom.stylesheet_elem_count() > 0 {
                    let n_slots = dom.read_view().node_slot_count();
                    for slot in 0..n_slots {
                        let Some(id) = dom.live_node_id_at_slot(slot) else {
                            continue;
                        };
                        let is_style = dom
                            .with_node(id, |n| {
                                n.as_element()
                                    .is_some_and(|q| q.local.as_str().eq_ignore_ascii_case("style"))
                            })
                            .unwrap_or(false);
                        if !is_style {
                            continue;
                        }
                        let rv = dom.read_view();
                        let mut c_opt = rv.get(id).and_then(|n| n.first_child);
                        while let Some(cid) = c_opt {
                            let Some(cn) = rv.get(cid) else { break };
                            if cn.text_content_of_text_node().is_some_and(|t| {
                                crate::webidl::anim::anim_transition::contains_ascii_ci(
                                    t,
                                    "transition",
                                )
                            }) {
                                found = true;
                                break;
                            }
                            c_opt = cn.next_sibling;
                        }
                        if found {
                            break;
                        }
                    }
                }
                cache.sheet_stamp = stamp;
                cache.sheet_has_trans = found;
                found
            })
        };
        Some((
            sheet_has_trans,
            (
                tid,
                dom.layout_epoch(),
                dom.within_epoch(),
                ext_rev,
                cssom_gen,
                nid,
            ),
        ))
    })
    .flatten();

    let Some((may_have_trans, elem_key)) = probe_info else {
        if crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(scope, global)
            && crate::webidl::core::v8_util::priv_get_obj(
                scope,
                el,
                crate::webidl::anim::anim_lifecycle::PRIV_TRANS_LAST,
            )
            .is_none()
        {
            crate::webidl::anim::anim_transition::ensure_before_change_snapshot(
                scope, global, el, true,
            );
        }
        return;
    };
    if !may_have_trans {
        return;
    }
    let slot_i = ((nid as u32).wrapping_mul(2654435761) as usize) & 63;
    if GBCR_TRANS_CACHE.with(|c| c.borrow().no_trans[slot_i] == elem_key) {
        return;
    }
    if crate::webidl::core::v8_util::priv_get_obj(
        scope,
        el,
        crate::webidl::anim::anim_lifecycle::PRIV_TRANS_LAST,
    )
    .is_some()
    {
        return;
    }
    let mut suffix = StackFmtBuf::new();
    let suffix_str = if let Some((iw, ih, no_scroll)) = ivp {
        let ok = if no_scroll {
            write!(suffix, "|style_only|vp={iw},{ih},noscroll").is_ok()
        } else {
            write!(suffix, "|style_only|vp={iw},{ih}").is_ok()
        };
        if ok { suffix.as_str() } else { "|style_only" }
    } else {
        "|style_only"
    };
    let mut dur_arg = StackFmtBuf::new();
    let dur_str = if write!(dur_arg, "transition-duration{suffix_str}").is_ok() {
        dur_arg.as_str()
    } else {
        "transition-duration|style_only"
    };
    let snap_vals = crate::layout_host::with_layout_host_ref(scope, |h| {
        let dur = h.computed_style_prop(nid, dur_str);
        if dur.is_empty()
            || dur == "0s"
            || !dur
                .split(',')
                .any(|d| crate::webidl::anim::anim_transition::css_seconds(d) > 0.0)
        {
            return None;
        }
        let mut out: [String; 10] = Default::default();
        for (slot, &(prop, _)) in out.iter_mut().zip(TRANS_WATCHED.iter()) {
            let mut arg = StackFmtBuf::new();
            let q = if write!(arg, "{prop}{suffix_str}").is_ok() {
                arg.as_str()
            } else {
                prop
            };
            *slot = h.computed_style_prop(nid, q);
        }
        Some(out)
    })
    .flatten();
    let Some(vals) = snap_vals else {
        GBCR_TRANS_CACHE.with(|c| c.borrow_mut().no_trans[slot_i] = elem_key);
        return;
    };
    let snap_obj = v8::Object::new(scope);
    for (&(p, def), v) in TRANS_WATCHED.iter().zip(vals.iter()) {
        crate::webidl::core::v8_util::set_prop_str(
            scope,
            snap_obj,
            p,
            if v.is_empty() { def } else { v.as_str() },
        );
    }
    crate::webidl::anim::anim_transition::clear_trans_inserted_for_el(scope, el);
    crate::webidl::core::v8_util::priv_set(
        scope,
        el,
        crate::webidl::anim::anim_lifecycle::PRIV_TRANS_LAST,
        snap_obj.into(),
    );
    crate::webidl::anim::anim_transition::mark_trans_snap_bit_for_el(scope, el, true);
}

#[inline]
pub(super) fn maybe_snapshot_offset_transition(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    nid: i32,
) {
    let may = crate::realm_state::with_active_realm_ref(scope, |st| {
        if st.has_trans_snap_bit(nid) {
            return false;
        }
        let connected = {
            let dom_g = st.dom_tree.borrow();
            dom_g
                .as_ref()
                .is_some_and(|d| d.is_connected(diting_dom::NodeId::new(nid as u32)))
        };
        connected && crate::webidl::anim::anim_trans_snap::sheet_may_have_transition_realm(st)
    })
    .unwrap_or(false);
    if may {
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        maybe_snapshot_gbcr_transition(scope, global, el, Some(nid), None, true);
    }
}

pub(super) enum FastGbcr {
    Rect((f64, f64, f64, f64), Option<(f32, f32, bool)>),
    IframeMiss((f32, f32, bool)),
    Fallback,
}

/// Single-hop `with_layout_host_ref` query for connected main-doc and cached
/// iframe `getBoundingClientRect` (zero `Rc` clone).
#[inline]
pub(super) fn query_fast_gbcr(
    scope: &v8::PinScope<'_, '_>,
    nid: i32,
    tag_cls: BoxTagClass,
) -> FastGbcr {
    crate::layout_host::with_layout_host_ref(scope, |h| match h.cached_iframe_viewport(nid) {
        Some(crate::layout_host::IframeVpLookup::CachedIframe {
            w: iw,
            h: ih,
            no_scroll,
            ..
        }) => {
            let ivp = (iw, ih, no_scroll);
            if let Some(r) = h.layout_rect(nid, Some(ivp)).map(clean_rect4) {
                FastGbcr::Rect(r, Some(ivp))
            } else {
                FastGbcr::IframeMiss(ivp)
            }
        }
        Some(crate::layout_host::IframeVpLookup::MainDoc) if tag_cls != BoxTagClass::HtmlOrBody => {
            let Some((mut x, mut y, w, bh)) = h.layout_rect(nid, None).map(clean_rect4) else {
                return FastGbcr::Fallback;
            };
            let (sx, sy) = h.scroll_pos(0, true);
            let (sx, sy) = (
                if sx.is_nan() {
                    0.0
                } else {
                    clean_f32_coord(sx)
                },
                if sy.is_nan() {
                    0.0
                } else {
                    clean_f32_coord(sy)
                },
            );
            if (sx != 0.0 || sy != 0.0) && !h.is_viewport_fixed(nid) {
                x -= sx;
                y -= sy;
            }
            FastGbcr::Rect((x, y, w, bh), None)
        }
        _ => FastGbcr::Fallback,
    })
    .unwrap_or(FastGbcr::Fallback)
}
