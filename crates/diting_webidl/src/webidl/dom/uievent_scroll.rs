//! Scroll-offset resolution for `MouseEvent.pageX/pageY` and lazy `offsetX/Y`.
//!
//! Reads cached scroll offsets straight from `DomTree::node_scroll` / `layout_host`
//! without triggering a synchronous layout flush on every `event.pageY` read
//! (matching Blink's `MouseEvent::pageY()`), while preserving cross-origin iframe
//! scroll attribution and negative-scroll (RTL / vertical-rl) fallback.

use super::uievent_defs::SLOT_VIEW;
use crate::webidl::core::v8_util::{as_obj, istr, priv_get};
use v8::Local;

const PRIV_NEG_SCROLL_X: &[u8] = b"__diting_neg_scroll_x";
const PRIV_NEG_SCROLL_Y: &[u8] = b"__diting_neg_scroll_y";

#[inline]
fn root_has_neg_scroll(scope: &mut v8::PinScope<'_, '_>, nid: i32, x: bool) -> bool {
    if nid < 0 {
        return false;
    }
    let Some(el) = crate::dom_wrapper::wrapper_get_fast(scope, nid) else {
        return false;
    };
    let key = if x {
        PRIV_NEG_SCROLL_X
    } else {
        PRIV_NEG_SCROLL_Y
    };
    priv_get(scope, el, key)
        .and_then(|v| v.number_value(scope))
        .is_some_and(|n| n.is_finite() && n != 0.0)
}

fn find_root_and_body_nids(tree: &diting_dom::DomTree, iframe_root_nid: Option<i32>) -> (i32, i32) {
    let view = tree.read_view();
    let doc_el = match iframe_root_nid {
        Some(rnid) if rnid >= 0 => Some(diting_dom::NodeId::new(rnid as u32)),
        Some(_) => None,
        None => {
            let mut cur = view.get(tree.document()).and_then(|n| n.first_child);
            let mut found = None;
            while let Some(cid) = cur {
                let Some(cn) = view.get(cid) else {
                    break;
                };
                if cn.as_element().is_some() {
                    found = Some(cid);
                    break;
                }
                cur = cn.next_sibling;
            }
            found
        }
    };
    let Some(root_id) = doc_el else {
        return (-1, -1);
    };
    let mut body_nid = -1i32;
    let mut cur = view.get(root_id).and_then(|n| n.first_child);
    while let Some(cid) = cur {
        let Some(cn) = view.get(cid) else {
            break;
        };
        if cn.as_element().is_some_and(|e| e.local.as_str() == "body") {
            body_nid = cid.raw() as i32;
            break;
        }
        cur = cn.next_sibling;
    }
    (root_id.raw() as i32, body_nid)
}

#[inline]
fn root_pair_scroll_val(
    scope: &mut v8::PinScope<'_, '_>,
    ifr_root: Option<i32>,
    x: bool,
) -> Option<f64> {
    let axis = usize::from(!x);
    let (doc_el, body_nid, de_v, bn_v) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let (de, bn) = find_root_and_body_nids(h.0, ifr_root);
        let de_v = if ifr_root.is_some() && de >= 0 {
            f64::from(h.0.node_scroll(diting_dom::NodeId::new(de as u32))[axis])
        } else {
            0.0
        };
        let bn_v = if bn >= 0 {
            f64::from(h.0.node_scroll(diting_dom::NodeId::new(bn as u32))[axis])
        } else {
            0.0
        };
        (de, bn, de_v, bn_v)
    })?;
    if root_has_neg_scroll(scope, doc_el, x) || root_has_neg_scroll(scope, body_nid, x) {
        return None;
    }
    let root_v = if ifr_root.is_none() {
        let (msx, msy) =
            crate::layout_host::with_layout_host_ref(scope, |h| h.scroll_pos(doc_el.max(0), true))?;
        if x { msx } else { msy }
    } else {
        de_v
    };
    let v = if root_v != 0.0 { root_v } else { bn_v };
    v.is_finite().then_some(v)
}

#[cold]
#[inline(never)]
fn scroll_offset_on_win(
    scope: &mut v8::PinScope<'_, '_>,
    win: Local<'_, v8::Object>,
    is_top: bool,
    x: bool,
) -> f64 {
    if is_top && let Some(v) = root_pair_scroll_val(scope, None, x) {
        return v;
    }
    let dk = istr(scope, b"document");
    let doc_opt = win.get(scope, dk.into()).and_then(as_obj);
    if !is_top && let Some(doc) = doc_opt {
        let dek = istr(scope, b"documentElement");
        if let Some(de) = doc.get(scope, dek.into()).and_then(as_obj)
            && let Some(de_nid) = crate::dom_wrapper::dom_node_nid(scope, de)
            && let Some(v) = root_pair_scroll_val(scope, Some(de_nid), x)
        {
            return v;
        }
    }
    let (k1, k2) = if x {
        (b"scrollX".as_slice(), b"pageXOffset".as_slice())
    } else {
        (b"scrollY".as_slice(), b"pageYOffset".as_slice())
    };
    for k in [k1, k2] {
        let sk = istr(scope, k);
        if let Some(v) = win.get(scope, sk.into())
            && v.is_number()
            && let Some(n) = v.number_value(scope)
            && n.is_finite()
        {
            if n != 0.0 {
                return n;
            }
            break;
        }
    }
    if let Some(doc) = doc_opt {
        let prop = istr(scope, if x { b"scrollLeft" } else { b"scrollTop" });
        for rk in [
            b"scrollingElement".as_slice(),
            b"documentElement".as_slice(),
        ] {
            let rks = istr(scope, rk);
            if let Some(r) = doc.get(scope, rks.into()).and_then(as_obj)
                && let Some(n) = r
                    .get(scope, prop.into())
                    .and_then(|v| v.number_value(scope))
                    .filter(|n| n.is_finite() && *n != 0.0)
            {
                return n;
            }
        }
    }
    0.0
}

#[cold]
#[inline(never)]
fn scroll_offset_js(scope: &mut v8::PinScope<'_, '_>, x: bool) -> f64 {
    let global = scope.get_current_context().global(scope);
    let (k1, k2) = if x {
        (b"scrollX".as_slice(), b"pageXOffset".as_slice())
    } else {
        (b"scrollY".as_slice(), b"pageYOffset".as_slice())
    };
    for k in [k1, k2] {
        let sk = istr(scope, k);
        if let Some(v) = global.get(scope, sk.into())
            && v.is_number()
            && let Some(n) = v.number_value(scope)
            && n.is_finite()
        {
            return n;
        }
    }
    0.0
}

/// Resolve the owning iframe `_IframeWindow` for an event (even when invoked
/// through `cb_xo_proto_fn_forward` where `scope.get_current_context()` is
/// `top_global`). Returns `Some(None)` when the event's `view` explicitly names
/// `top_global`, `Some(Some(iwin))` when owned by a child iframe, and `None`
/// to fall back to the current context's global.
fn event_owning_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    s: Local<'_, v8::Array>,
) -> Option<Option<Local<'s, v8::Object>>> {
    let this = Local::new(scope, this);
    let cur_global = scope.get_current_context().global(scope);
    let top_global =
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, cur_global)
            .unwrap_or(cur_global);
    if let Some(view_obj) = s.get_index(scope, SLOT_VIEW).and_then(as_obj) {
        let uw = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, view_obj);
        if uw.strict_equals(top_global.into()) {
            return Some(None);
        }
        return Some(Some(uw));
    }
    if let Some(st) = crate::native::event::state_of(scope, this)
        && let Some(tgt) = st
            .get_index(scope, crate::native::event::S_TARGET)
            .and_then(as_obj)
    {
        let ntk = istr(scope, b"nodeType");
        let doc_opt = if tgt
            .get(scope, ntk.into())
            .and_then(|v| v.int32_value(scope))
            == Some(9)
        {
            Some(tgt)
        } else {
            let odk = istr(scope, b"ownerDocument");
            let od2k = istr(scope, b"_ownerDoc");
            tgt.get(scope, odk.into())
                .and_then(as_obj)
                .or_else(|| tgt.get(scope, od2k.into()).and_then(as_obj))
        };
        if let Some(doc) = doc_opt {
            if let Some(ifr) = priv_get(scope, doc, b"diting#iframeEl").and_then(as_obj)
                && let Some(iwin) = priv_get(scope, ifr, b"diting#iframeWin").and_then(as_obj)
            {
                let uw = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, iwin);
                return Some(Some(uw));
            }
            let wk = istr(scope, b"_win");
            if let Some(w) = doc.get(scope, wk.into()).and_then(as_obj)
                && !w.strict_equals(top_global.into())
            {
                let uw = crate::webidl::iframe::iframe_context::unwrap_iframe_win(scope, w);
                return Some(Some(uw));
            }
        }
    }
    if let Some(iwin) =
        crate::webidl::iframe::iframe_context::object_iframe_win(scope, top_global, this)
    {
        return Some(Some(iwin));
    }
    let entered_diff = {
        let cur_ctx = scope.get_current_context();
        let entered = scope.get_entered_or_microtask_context();
        (entered != cur_ctx).then(|| v8::Global::new(scope, entered))
    };
    if let Some(eg) = entered_diff {
        let entered = Local::new(scope, &eg);
        let eg_global = entered.global(scope);
        if let Some(iwin) =
            crate::webidl::iframe::iframe_context::win_for_child_global(scope, eg_global)
        {
            return Some(Some(iwin));
        }
    }
    None
}

pub(super) fn scroll_offset_for_event(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    s: Local<'_, v8::Array>,
    x: bool,
) -> f64 {
    if crate::dom_wrapper::has_child_iframes(scope) {
        if let Some(rnid) = crate::dom_wrapper::single_iframe_root_nid(scope)
            && let Some(mv) = root_pair_scroll_val(scope, None, x)
            && let Some(iv) = root_pair_scroll_val(scope, Some(rnid), x)
            && mv == iv
        {
            return mv;
        }
        if let Some(owner) = event_owning_win(scope, this, s) {
            return match owner {
                Some(iwin) => scroll_offset_on_win(scope, iwin, false, x),
                None => {
                    let cur_g = scope.get_current_context().global(scope);
                    let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(
                        scope, cur_g,
                    )
                    .unwrap_or(cur_g);
                    if cur_g.strict_equals(top_g.into()) {
                        scroll_offset(scope, x)
                    } else {
                        scroll_offset_on_win(scope, top_g, true, x)
                    }
                }
            };
        }
    }
    scroll_offset(scope, x)
}

fn scroll_offset(scope: &mut v8::PinScope<'_, '_>, x: bool) -> f64 {
    let global = scope.get_current_context().global(scope);
    let is_child_iframe = crate::dom_wrapper::has_child_iframes(scope)
        && crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .is_some();
    if is_child_iframe {
        if let Some(rnid) = crate::dom_wrapper::single_iframe_root_nid(scope)
            && let Some(v) = root_pair_scroll_val(scope, Some(rnid), x)
        {
            return v;
        }
    } else if let Some(v) = root_pair_scroll_val(scope, None, x) {
        return v;
    }
    scroll_offset_js(scope, x)
}
