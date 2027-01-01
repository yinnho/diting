//! Cross-frame `scrollIntoView` propagation and connected-across-frames checks
//! (split partner of `domcore_elem_scroll.rs`).

use v8::Local;

use super::super::domcore_elem_box::{
    is_native_scroll_container, is_viewport_root, query_client_offset_geom,
};
use super::super::intersection_geom::{flat_tree_parent, implicit_root_viewport};
use super::{ScrollAlignCfg, promises, rect_quad, scroll_container_to_rect};
use crate::webidl::cssom::font_presence::is_iframe_doc_fast;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

/// True if `el` is connected to the top document or inside an iframe whose
/// ancestor `<iframe>` host chain reaches a connected document.
pub(crate) fn is_el_connected_any_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return true;
    }
    let mut cur = el;
    for _ in 0..16 {
        let Some(idoc) = call_global(scope, global, "_ditingIframeDoc", &[cur.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return false;
        };
        let Some(ife) =
            get_prop(scope, idoc, "_iframeEl").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return false;
        };
        if get_prop(scope, ife, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
            return true;
        }
        cur = ife;
    }
    false
}

fn doc_origin_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> String {
    let raw_url = get_prop(scope, doc, "_url")
        .or_else(|| get_prop(scope, doc, "URL"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        });
    if raw_url.is_empty()
        || raw_url == "about:blank"
        || raw_url == "about:srcdoc"
        || raw_url.starts_with("about:blank#")
        || raw_url.starts_with("about:srcdoc#")
    {
        return String::new();
    }
    url::Url::parse(&raw_url)
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|_| "null".to_string())
}

/// True iff `iframe_el` and its child `iframe_doc` are same-origin with
/// `iframe_el.ownerDocument` (respecting `<iframe sandbox>` without
/// `allow-same-origin`).
pub(crate) fn is_same_origin_with_parent_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iframe_el: Local<'_, v8::Object>,
    iframe_doc: Local<'_, v8::Object>,
) -> bool {
    let sk = v8_str(scope, "sandbox");
    let has_sandbox = call_method(scope, iframe_el, "hasAttribute", &[sk.into()])
        .is_some_and(|v| v.boolean_value(scope));
    if has_sandbox {
        let attr = call_method(scope, iframe_el, "getAttribute", &[sk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let allow_so = attr
            .split_whitespace()
            .any(|t| t.eq_ignore_ascii_case("allow-same-origin"));
        if !allow_so {
            return false;
        }
    }
    let child_origin = doc_origin_str(scope, global, iframe_doc);
    if child_origin.is_empty() {
        return true;
    }
    if child_origin == "null" {
        return false;
    }
    let parent_doc = get_prop(scope, iframe_el, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let Some(pdoc) = parent_doc else {
        return false;
    };
    let parent_origin = doc_origin_str(scope, global, pdoc);
    parent_origin.is_empty() || parent_origin == child_origin
}

/// Propagates `scrollIntoView({ container: "all" })` upward across same-origin
/// iframe boundaries (CSSOM View §6.2 "scroll a target into view").
#[allow(clippy::too_many_arguments)] // Cross-frame scrollIntoView propagation carrying rect, alignment, and behavior flags
pub(super) fn propagate_scroll_into_view_to_parent<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    mut cur_doc: Local<'s, v8::Object>,
    mut target_rect: (f64, f64, f64, f64),
    mut pending_shift: (f64, f64),
    sm: (f64, f64, f64, f64),
    block: &str,
    inline: &str,
    behavior: &str,
    grp_pair: Local<'s, v8::Value>,
    smooth_count: &mut i32,
) {
    // Apply child-frame smooth pending shift and scroll-margin once to obtain
    // the effective rect in `cur_doc`'s viewport coordinates.
    target_rect = (
        target_rect.0 - pending_shift.1 - sm.0,
        target_rect.1 - pending_shift.0 - sm.3,
        (target_rect.2 + sm.3 + sm.1).max(0.0),
        (target_rect.3 + sm.0 + sm.2).max(0.0),
    );
    pending_shift = (0.0, 0.0);

    for _ in 0..16 {
        let Some(iframe_el) = get_prop(scope, cur_doc, "_iframeEl")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        if !is_same_origin_with_parent_iframe(scope, global, iframe_el, cur_doc) {
            break;
        }
        // Fast pure-Rust path for 1-level iframes connected to the main document:
        // reuse `scroll_into_view_plan` for the enclosing `<iframe>` instead of
        // walking JS `containing_block_step` and scanning `styleSheets`.
        let main_plan_opt = super::super::domcore_node::nid_i32(scope, iframe_el)
            .filter(|&fnid| {
                crate::dom_direct::with_dom_tree(scope, |h| h.is_connected(fnid)) == Some(true)
            })
            .and_then(|fnid| {
                crate::layout_host::with_layout_host_ref(scope, |h| {
                    h.scroll_into_view_plan(fnid, None)
                })
                .flatten()
            });
        if let Some(pplan) = main_plan_opt {
            if !pplan.has_box {
                break;
            }
            let [it, il, _, _] = pplan.target_rect;
            let (ct_off, cl_off) = query_client_offset_geom(scope, global, iframe_el, false)
                .map(|g| (g[0], g[1]))
                .unwrap_or((0.0, 0.0));
            target_rect = (
                it + ct_off + target_rect.0,
                il + cl_off + target_rect.1,
                target_rect.2,
                target_rect.3,
            );
            let Some(parent_doc) = get_prop(scope, iframe_el, "ownerDocument")
                .filter(|v| v.is_object() && !v.is_null())
                .or_else(|| get_prop(scope, global, "document"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                break;
            };
            let Some(root) = get_prop(scope, parent_doc, "scrollingElement")
                .filter(|v| v.is_object() && !v.is_null())
                .or_else(|| get_prop(scope, parent_doc, "documentElement"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                break;
            };
            let skip_sp = !pplan.has_scroll_snap_box_css;
            for anc in &pplan.scroll_ancestors {
                let Some(node) =
                    super::super::dom_wrap_sel::wrap_el_nid_fast(scope, global, anc.nid)
                else {
                    continue;
                };
                if node.strict_equals(root.into()) || is_viewport_root(scope, node) {
                    continue;
                }
                let [ct, cl, cw, ch] = anc.scrollport;
                if cw > 0.0 || ch > 0.0 {
                    let cfg = ScrollAlignCfg {
                        is_root: false,
                        scrollport: (ct, cl, cw, ch),
                        sm: (0.0, 0.0, 0.0, 0.0),
                        pending_shift,
                        block,
                        inline,
                        behavior,
                    };
                    let (delta, started) = super::fast_walk::scroll_container_to_rect_opts(
                        scope,
                        global,
                        node,
                        target_rect,
                        &cfg,
                        Some(grp_pair),
                        skip_sp,
                        false,
                    );
                    if started {
                        *smooth_count += 1;
                        pending_shift.0 += delta.0;
                        pending_shift.1 += delta.1;
                    } else {
                        target_rect.0 -= delta.1;
                        target_rect.1 -= delta.0;
                    }
                }
            }
            if !pplan.hit_fixed {
                let (pvw, pvh) = pplan.viewport;
                let root_cfg = ScrollAlignCfg {
                    is_root: true,
                    scrollport: (0.0, 0.0, pvw, pvh),
                    sm: (0.0, 0.0, 0.0, 0.0),
                    pending_shift,
                    block,
                    inline,
                    behavior,
                };
                let (_, started) = super::fast_walk::scroll_container_to_rect_opts(
                    scope,
                    global,
                    root,
                    target_rect,
                    &root_cfg,
                    Some(grp_pair),
                    skip_sp,
                    !pplan.root_non_default_scroll,
                );
                if started {
                    *smooth_count += 1;
                }
            }
            break;
        }
        let Some((it, il, _iw, _ih)) = rect_quad(scope, iframe_el) else {
            break;
        };
        let (ct_off, cl_off) = query_client_offset_geom(scope, global, iframe_el, false)
            .map(|g| (g[0], g[1]))
            .unwrap_or((0.0, 0.0));
        // Transform target rect into parent document's viewport space.
        target_rect = (
            it + ct_off + target_rect.0,
            il + cl_off + target_rect.1,
            target_rect.2,
            target_rect.3,
        );

        let Some(parent_doc) = get_prop(scope, iframe_el, "ownerDocument")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, global, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        let doc_root = get_prop(scope, parent_doc, "documentElement")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let Some(root) = get_prop(scope, parent_doc, "scrollingElement")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| get_prop(scope, parent_doc, "documentElement"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };

        let mut hit_fixed = false;
        let mut cur = iframe_el;
        for _ in 0..1024 {
            let next_cb =
                promises::containing_block_step(scope, global, cur, doc_root, flat_tree_parent);
            let node = match next_cb {
                promises::ContainingBlock::Viewport => {
                    hit_fixed = true;
                    break;
                }
                promises::ContainingBlock::Root => break,
                promises::ContainingBlock::Element(anc) => anc,
            };
            if node.strict_equals(root.into()) {
                break;
            }
            if is_native_scroll_container(scope, global, node)
                && !is_viewport_root(scope, node)
                && let Some((bt, bl, bw, bh)) = rect_quad(scope, node)
            {
                let (ct, cl, cw, ch) =
                    if let Some(g) = query_client_offset_geom(scope, global, node, false) {
                        (bt + g[0], bl + g[1], g[2], g[3])
                    } else {
                        (bt, bl, bw, bh)
                    };
                if cw > 0.0 || ch > 0.0 {
                    let cfg = ScrollAlignCfg {
                        is_root: false,
                        scrollport: (ct, cl, cw, ch),
                        sm: (0.0, 0.0, 0.0, 0.0),
                        pending_shift,
                        block,
                        inline,
                        behavior,
                    };
                    let (delta, started) = scroll_container_to_rect(
                        scope,
                        global,
                        node,
                        target_rect,
                        &cfg,
                        Some(grp_pair),
                    );
                    if started {
                        *smooth_count += 1;
                        pending_shift.0 += delta.0;
                        pending_shift.1 += delta.1;
                    } else {
                        // Instant scroll moved target_rect in parent viewport space.
                        target_rect.0 -= delta.1;
                        target_rect.1 -= delta.0;
                    }
                }
            }
            cur = node;
        }

        if !hit_fixed {
            let (vw, vh) = if is_iframe_doc_fast(scope, global, root) {
                if let Some(ivp) =
                    call_global(scope, global, "_ditingIframeViewport", &[root.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let iw = get_prop(scope, ivp, "w")
                        .and_then(|v| v.number_value(scope))
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .unwrap_or(300.0);
                    let ih = get_prop(scope, ivp, "h")
                        .and_then(|v| v.number_value(scope))
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .unwrap_or(150.0);
                    (iw, ih)
                } else {
                    implicit_root_viewport(scope, global)
                }
            } else {
                implicit_root_viewport(scope, global)
            };
            let root_cfg = ScrollAlignCfg {
                is_root: true,
                scrollport: (0.0, 0.0, vw, vh),
                sm: (0.0, 0.0, 0.0, 0.0),
                pending_shift,
                block,
                inline,
                behavior,
            };
            let (delta, started) = scroll_container_to_rect(
                scope,
                global,
                root,
                target_rect,
                &root_cfg,
                Some(grp_pair),
            );
            if started {
                *smooth_count += 1;
                pending_shift.0 += delta.0;
                pending_shift.1 += delta.1;
            } else {
                target_rect.0 -= delta.1;
                target_rect.1 -= delta.0;
            }
        }
        target_rect.0 -= pending_shift.1;
        target_rect.1 -= pending_shift.0;
        pending_shift = (0.0, 0.0);
        cur_doc = parent_doc;
    }
}

const PRIV_SCROLLED_ELS: &[u8] = b"diting#s:scrolled_els";
const PRIV_SCROLLED_STAMP: &[u8] = b"diting#s:scrolled_stamp";

/// Track an element with a non-zero scroll offset so layout-shrink clamping
/// can run at the next animation frame (HTML "Update the rendering" + CSSOM View).
pub(super) fn track_scrolled_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let set = match crate::webidl::core::v8_util::priv_get(scope, global, PRIV_SCROLLED_ELS)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        Some(s) => s,
        None => {
            let s = v8::Set::new(scope);
            crate::webidl::core::v8_util::priv_set(scope, global, PRIV_SCROLLED_ELS, s.into());
            s
        }
    };
    let _ = set.add(scope, el.into());
    let empty = v8::String::empty(scope);
    crate::webidl::core::v8_util::priv_set(scope, global, PRIV_SCROLLED_STAMP, empty.into());
}

/// Re-clamps every tracked scrolled element against its current post-layout
/// scroll range before rAF callbacks execute, emitting `scroll` + `scrollend`
/// whenever layout shrinkage reduces an element's scroll offset.
pub(crate) fn clamp_tracked_scrollers_on_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(set) = crate::webidl::core::v8_util::priv_get(scope, global, PRIV_SCROLLED_ELS)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    if set.size() == 0 {
        return;
    }
    let stamp =
        crate::webidl::dom::intersection_api::observer_cache::current_io_stamp(scope, global);
    if !stamp.is_empty()
        && crate::webidl::core::v8_util::priv_get(scope, global, PRIV_SCROLLED_STAMP)
            .filter(|v| v.is_string())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == stamp)
    {
        return;
    }
    let arr = set.as_array(scope);
    let len = arr.length();
    if len == 0 {
        return;
    }
    let neg_x_pk = super::neg_scroll_key(scope, true);
    let neg_y_pk = super::neg_scroll_key(scope, false);
    let mut any_clamped = false;
    for i in 0..len {
        let Some(el) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if !is_el_connected_any_frame(scope, global, el) {
            let _ = set.delete(scope, el.into());
            continue;
        }
        let is_vp = is_viewport_root(scope, el);
        let storage = if is_vp {
            super::viewport_storage_el(scope, global, el)
        } else {
            el
        };
        let is_main_vp = is_vp && !is_iframe_doc_fast(scope, global, el);
        let (raw_pos_l, raw_pos_t) = crate::dom_wrapper::dom_node_nid(scope, storage)
            .and_then(|ni| {
                crate::layout_host::with_layout_host(scope, |h| h.scroll_pos(ni, is_main_vp))
            })
            .unwrap_or((0.0, 0.0));
        let raw_neg_l = el
            .get_private(scope, neg_x_pk)
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        let raw_neg_t = el
            .get_private(scope, neg_y_pk)
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        // Drop unscrolled elements in O(1) BEFORE checking layout boxes or
        // invoking getComputedStyle / scroll_max.
        if raw_pos_l == 0.0 && raw_pos_t == 0.0 && raw_neg_l == 0.0 && raw_neg_t == 0.0 {
            let _ = set.delete(scope, el.into());
            continue;
        }
        if !is_vp && super::has_no_layout_box(scope, global, el) {
            continue;
        }
        let cur_l = if raw_neg_l != 0.0 || raw_pos_l != 0.0 {
            if super::is_negative_scroll_axis(scope, global, el, true) {
                raw_neg_l
            } else {
                raw_pos_l
            }
        } else {
            0.0
        };
        let cur_t = if raw_neg_t != 0.0 || raw_pos_t != 0.0 {
            if super::is_negative_scroll_axis(scope, global, el, false) {
                raw_neg_t
            } else {
                raw_pos_t
            }
        } else {
            0.0
        };
        if cur_l == 0.0 && cur_t == 0.0 {
            let _ = set.delete(scope, el.into());
            continue;
        }
        let next_l = if cur_l != 0.0 {
            if let Some(mx) = super::scroll_max(scope, global, el, is_vp, true) {
                if cur_l > 0.0 {
                    cur_l.min(mx)
                } else {
                    cur_l.max(-mx)
                }
            } else {
                cur_l
            }
        } else {
            0.0
        };
        let next_t = if cur_t != 0.0 {
            if let Some(my) = super::scroll_max(scope, global, el, is_vp, false) {
                if cur_t > 0.0 {
                    cur_t.min(my)
                } else {
                    cur_t.max(-my)
                }
            } else {
                cur_t
            }
        } else {
            0.0
        };
        if (next_l - cur_l).abs() > 0.5 || (next_t - cur_t).abs() > 0.5 {
            any_clamped = true;
            if let Some(nid_i) = crate::dom_wrapper::dom_node_nid(scope, storage) {
                let mut changed = false;
                if (next_l - cur_l).abs() > 0.5 && cur_l >= 0.0 {
                    changed |= crate::layout_host::with_layout_host_ref(scope, |h| {
                        h.set_scroll_axis(nid_i, is_main_vp, false, next_l.max(0.0))
                    })
                    .unwrap_or(false);
                }
                if (next_t - cur_t).abs() > 0.5 && cur_t >= 0.0 {
                    changed |= crate::layout_host::with_layout_host_ref(scope, |h| {
                        h.set_scroll_axis(nid_i, is_main_vp, true, next_t.max(0.0))
                    })
                    .unwrap_or(false);
                }
                if changed {
                    super::fire_scroll(scope, global, el);
                }
            }
            if next_l.abs() < 0.5 && next_t.abs() < 0.5 {
                let _ = set.delete(scope, el.into());
            }
        }
    }
    if !any_clamped && !stamp.is_empty() && set.size() > 0 {
        let sv = crate::webidl::fetch::blob_form::v8_str(scope, &stamp);
        crate::webidl::core::v8_util::priv_set(scope, global, PRIV_SCROLLED_STAMP, sv.into());
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal scroll-clamp helper carries target, viewport flags, and read position"
)]
pub(super) fn clamp_pos_scroll_on_read<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    t: Local<'s, v8::Object>,
    is_vp: bool,
    is_x: bool,
    is_main_vp: bool,
    ni_opt: Option<i32>,
    pos_v: f64,
) -> f64 {
    if pos_v <= 0.0 {
        return pos_v;
    }
    let Some(mx) = super::scroll_max(scope, global, t, is_vp, is_x) else {
        return pos_v;
    };
    let clamped = pos_v.min(mx).max(0.0);
    if (clamped - pos_v).abs() > 1e-9 {
        if let Some(ni) = ni_opt {
            let _ = crate::layout_host::with_layout_host_ref(scope, |h| {
                h.set_scroll_axis(ni, is_main_vp, !is_x, clamped)
            });
        }
        return clamped;
    }
    pos_v
}

pub(super) fn clamp_neg_scroll_on_read<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    t: Local<'s, v8::Object>,
    is_vp: bool,
    is_x: bool,
    pk: Local<'_, v8::Private>,
    neg_v: f64,
) -> f64 {
    if neg_v >= 0.0 {
        return neg_v;
    }
    let Some(mx) = super::scroll_max(scope, global, t, is_vp, is_x) else {
        return neg_v;
    };
    let clamped = neg_v.max(-mx).min(0.0);
    if (clamped - neg_v).abs() > 1e-9 {
        let _ = t.set_private(scope, pk, v8::Number::new(scope, clamped).into());
        crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
        return clamped;
    }
    neg_v
}
