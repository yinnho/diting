//! Scroll-offset resolution for `MouseEvent.pageX/pageY` and lazy `offsetX/Y`.
//!
//! Reads cached scroll offsets straight from `DomTree::node_scroll` / `layout_host`
//! without triggering a synchronous layout flush on every `event.pageY` read
//! (matching Blink's `MouseEvent::pageY()`), while preserving cross-origin iframe
//! scroll attribution and negative-scroll (RTL / vertical-rl) fallback.

use super::uievent_defs::{UiDict, UiEventCppObj, UiField, apply_ui_dict_field};
use crate::webidl::core::v8_util::{as_obj, istr, priv_get, priv_key_bytes};
use v8::Local;

pub(super) static OBJ_PROTO_CLEAN_KEY_COUNT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

/// Standard ECMAScript `Object.prototype` non-enumerable own string keys.
/// None of these collide with any `EventInit` / `UIEventInit` / `MouseEventInit` /
/// `KeyboardEventInit` / `PointerEventInit` dictionary member, so verifying `po`
/// contains only a subset of these keys lazily initializes `OBJ_PROTO_CLEAN_KEY_COUNT`
/// safely even when booting from a prebaked V8 snapshot (where `install_uievent_api`
/// ran at build time in a separate process).
#[inline]
fn is_std_object_proto_key(k: &str) -> bool {
    matches!(
        k,
        "constructor"
            | "__defineGetter__"
            | "__defineSetter__"
            | "hasOwnProperty"
            | "__lookupGetter__"
            | "__lookupSetter__"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toString"
            | "valueOf"
            | "__proto__"
            | "toLocaleString"
    )
}

#[inline]
fn is_clean_object_proto(scope: &mut v8::PinScope<'_, '_>, po: Local<'_, v8::Object>) -> bool {
    if !po.get_prototype(scope).is_some_and(|p| p.is_null()) {
        return false;
    }
    let Some(enum_names) = po.get_own_property_names(scope, own_enum_non_sym_args()) else {
        return false;
    };
    if enum_names.length() != 0 {
        return false;
    }
    let Some(all_names) = po.get_own_property_names(scope, own_non_sym_args()) else {
        return false;
    };
    let all_len = all_names.length();
    let base_cnt = OBJ_PROTO_CLEAN_KEY_COUNT.load(std::sync::atomic::Ordering::Relaxed);
    if base_cnt != 0 {
        return all_len == base_cnt;
    }
    if all_len > 16 {
        return false;
    }
    let mut kbuf = [0u8; 32];
    for i in 0..all_len {
        let Some(kv) = all_names.get_index(scope, i) else {
            return false;
        };
        let Ok(ks) = Local::<v8::String>::try_from(kv) else {
            return false;
        };
        let Some(k) = crate::dom_wrapper::v8_str_ascii_fast(scope, ks, &mut kbuf) else {
            return false;
        };
        if !is_std_object_proto_key(k) {
            return false;
        }
    }
    OBJ_PROTO_CLEAN_KEY_COUNT.store(all_len, std::sync::atomic::Ordering::Relaxed);
    true
}

type PlainDictInfo<'s> = (
    Local<'s, v8::Array>,
    Local<'s, v8::Value>,
    Option<Local<'s, v8::Object>>,
);

/// Single-scan snapshot of a plain dictionary object literal (`{ bubbles: true,
/// cancelable: true }`, `{ key: "Enter", bubbles: true }`, etc.) shared between
/// `EventInit` (`init_event_from_dict_on_obj`) and `apply_ui_dict_chain`.
pub(crate) struct PlainDictSnap<'s> {
    pub(crate) own_keys: Local<'s, v8::Array>,
    pub(crate) klen: u32,
    pub(crate) proto_v: Local<'s, v8::Value>,
    pub(crate) proto_o: Option<Local<'s, v8::Object>>,
    /// Bitmask for `EventInit` + `view` + `detail`:
    /// `1<<0 = bubbles`, `1<<1 = cancelable`, `1<<2 = composed`, `1<<3 = view`, `1<<4 = detail`.
    pub(crate) ev_mask: u8,
    /// Bitmask of `UIEvent` chain fields present in `own_keys`.
    pub(crate) ui_mask: u64,
}

/// Check whether `io`'s prototype chain is guaranteed free of custom dictionary
/// properties (`null` or an unmodified `Object.prototype`), returning the own
/// string keys array of `io` when safe to use bitmask-filtered dictionary reads.
#[inline]
fn try_own_keys_for_plain_dict<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    io: Local<'_, v8::Object>,
) -> Option<PlainDictInfo<'s>> {
    if io.is_proxy() {
        return None;
    }
    let proto_v = io.get_prototype(scope)?;
    let proto_o = if !proto_v.is_null() {
        let po = as_obj(proto_v)?;
        if !is_clean_object_proto(scope, po) {
            return None;
        }
        Some(po)
    } else {
        None
    };
    Some((
        io.get_own_property_names(scope, own_non_sym_args())?,
        proto_v,
        proto_o,
    ))
}

#[inline]
fn own_non_sym_args() -> v8::GetPropertyNamesArgs {
    v8::GetPropertyNamesArgs {
        mode: v8::KeyCollectionMode::OwnOnly,
        property_filter: v8::PropertyFilter::SKIP_SYMBOLS,
        index_filter: v8::IndexFilter::SkipIndices,
        key_conversion: v8::KeyConversionMode::KeepNumbers,
    }
}

#[inline]
fn own_enum_non_sym_args() -> v8::GetPropertyNamesArgs {
    v8::GetPropertyNamesArgs {
        mode: v8::KeyCollectionMode::OwnOnly,
        property_filter: v8::PropertyFilter::ONLY_ENUMERABLE | v8::PropertyFilter::SKIP_SYMBOLS,
        index_filter: v8::IndexFilter::SkipIndices,
        key_conversion: v8::KeyConversionMode::KeepNumbers,
    }
}

#[inline]
pub(crate) fn plain_dict_keys_unchanged(
    scope: &mut v8::PinScope<'_, '_>,
    io: Local<'_, v8::Object>,
    orig_keys: Local<'_, v8::Array>,
    orig_len: u32,
    proto_v: Local<'_, v8::Value>,
    proto_o: Option<Local<'_, v8::Object>>,
) -> bool {
    if !io
        .get_prototype(scope)
        .is_some_and(|p| p.strict_equals(proto_v))
    {
        return false;
    }
    if let Some(po) = proto_o {
        let base_cnt = OBJ_PROTO_CLEAN_KEY_COUNT.load(std::sync::atomic::Ordering::Relaxed);
        if base_cnt == 0
            || po
                .get_own_property_names(scope, own_enum_non_sym_args())
                .is_none_or(|a| a.length() != 0)
            || po
                .get_own_property_names(scope, own_non_sym_args())
                .is_none_or(|a| a.length() != base_cnt)
        {
            return false;
        }
    }
    let Some(cur_keys) = io.get_own_property_names(scope, own_non_sym_args()) else {
        return false;
    };
    if cur_keys.length() != orig_len {
        return false;
    }
    for i in 0..orig_len {
        let (Some(a), Some(b)) = (orig_keys.get_index(scope, i), cur_keys.get_index(scope, i))
        else {
            return false;
        };
        if !a.strict_equals(b) {
            return false;
        }
    }
    true
}

/// Scan `io`'s own string keys ONCE for both `EventInit` (`bubbles`, `cancelable`,
/// `composed`, `view`) and an optional `UIEvent` dictionary chain. Returns `None`
/// for proxies, modified `Object.prototype`, custom prototype chains, or non-ASCII keys.
pub(crate) fn scan_plain_dict_snap<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    io: Local<'_, v8::Object>,
    chain: &[&UiDict],
) -> Option<PlainDictSnap<'s>> {
    let (own_keys, proto_v, proto_o) = try_own_keys_for_plain_dict(scope, io)?;
    let klen = own_keys.length();
    let mut ev_mask = 0u8;
    let mut ui_mask = 0u64;
    let mut key_buf = [0u8; 48];
    for i in 0..klen {
        let Some(kv) = own_keys.get_index(scope, i) else {
            continue;
        };
        let Ok(ks) = Local::<v8::String>::try_from(kv) else {
            continue;
        };
        if ks.length() > key_buf.len() {
            continue;
        }
        let a = crate::dom_wrapper::v8_str_ascii_fast(scope, ks, &mut key_buf)?;
        match a {
            "bubbles" => ev_mask |= 1 << 0,
            "cancelable" => ev_mask |= 1 << 1,
            "composed" => ev_mask |= 1 << 2,
            "detail" => {
                ev_mask |= 1 << 4;
                if !chain.is_empty()
                    && let Some(flat_idx) = find_chain_field_index(chain, b"detail")
                {
                    ui_mask |= 1u64 << flat_idx;
                }
            }
            "view" => {
                ev_mask |= 1 << 3;
                if let Some(flat_idx) = find_chain_field_index(chain, b"view") {
                    ui_mask |= 1u64 << flat_idx;
                }
            }
            _ => {
                if !chain.is_empty()
                    && let Some(flat_idx) = find_chain_field_index(chain, a.as_bytes())
                {
                    ui_mask |= 1u64 << flat_idx;
                }
            }
        }
    }
    Some(PlainDictSnap {
        own_keys,
        klen,
        proto_v,
        proto_o,
        ev_mask,
        ui_mask,
    })
}

pub(crate) fn elem_is_disabled_in_view(
    rv: &diting_dom::DomReadView<'_>,
    nid: i32,
) -> Option<(bool, bool)> {
    let id = diting_dom::NodeId::new(nid as u32);
    let node = rv.get(id)?;
    let diting_dom::NodeData::Element { name, attrs, .. } = &node.data else {
        return None;
    };
    let loc = name.local.as_str();
    let is_ctrl = loc.eq_ignore_ascii_case("input")
        || loc.eq_ignore_ascii_case("button")
        || loc.eq_ignore_ascii_case("select")
        || loc.eq_ignore_ascii_case("textarea");
    if !is_ctrl {
        return Some((false, false));
    }
    if attrs
        .iter()
        .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "disabled")
    {
        return Some((true, false));
    }
    let mut child_id = id;
    let mut cur = node.parent;
    for _ in 0..256 {
        let Some(pid) = cur else { break };
        let Some(pnode) = rv.get(pid) else { break };
        if let diting_dom::NodeData::Element {
            name: pname,
            attrs: pattrs,
            ..
        } = &pnode.data
            && pname.local.as_str().eq_ignore_ascii_case("fieldset")
            && pattrs
                .iter()
                .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "disabled")
        {
            let mut first_legend = None;
            let mut fc = pnode.first_child;
            while let Some(cid) = fc {
                if let Some(cn) = rv.get(cid) {
                    if let diting_dom::NodeData::Element { name: cname, .. } = &cn.data
                        && cname.local.as_str().eq_ignore_ascii_case("legend")
                    {
                        first_legend = Some(cid);
                        break;
                    }
                    fc = cn.next_sibling;
                } else {
                    break;
                }
            }
            if first_legend != Some(child_id) {
                return Some((true, false));
            }
        }
        child_id = pid;
        cur = pnode.parent;
    }
    let is_file = loc.eq_ignore_ascii_case("input")
        && attrs.iter().any(|a| {
            a.name.ns.is_empty()
                && a.name.local.as_str() == "type"
                && a.value.eq_ignore_ascii_case("file")
        });
    Some((false, is_file))
}

/// Zero-`CallbackScope`, zero-TLS early exit for `cb_el_click`: handles
/// re-entrant `el.click()` (`in_click_nids`) and disabled form controls
/// (`<button disabled>`, `<input disabled>`, `<fieldset disabled>` ancestor)
/// without entering `CallbackScope` or touching TLS.
#[inline]
pub(crate) fn try_el_click_noop_zero_tls(
    iso: &v8::Isolate,
    args: &v8::FunctionCallbackArguments<'_>,
) -> bool {
    let this = args.this();
    // fast-path: non-packed / proxy / active clicks return false so `cb_el_click` slow dispatches.
    let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        return false;
    }
    let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(iso) else {
        return false;
    };
    if fp.in_click_nids.borrow().contains(&nid) {
        return true;
    }
    let tag_id = crate::dom_wrapper::dom_brand_tag_id(brand);
    if tag_id != 0 && !matches!(tag_id, 9 | 10 | 12 | 15) {
        return false;
    }
    let rp = fp.realm_state.get();
    if rp.is_null() {
        return false;
    }
    // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
    let st = unsafe { &*rp };
    let dom_g = st.dom_tree.borrow();
    let Some(dom) = dom_g.as_ref() else {
        return false;
    };
    let rv = dom.read_view();
    matches!(elem_is_disabled_in_view(&rv, nid), Some((true, _)))
}

/// Per-isolate active `el.click()` event pointer stack so `el.click()` does not
/// need `ev.set_private("diting:from_el_click")` (saving a `LookupInRegularHolder`
/// + V8 Map transition on every `el.click()`).
struct ElClickEvStack(std::rc::Rc<std::cell::RefCell<Vec<usize>>>);

pub(crate) struct ActiveElClickGuard {
    stack: std::rc::Rc<std::cell::RefCell<Vec<usize>>>,
    ptr: usize,
}

impl Drop for ActiveElClickGuard {
    fn drop(&mut self) {
        let mut s = self.stack.borrow_mut();
        if s.last() == Some(&self.ptr) {
            let _ = s.pop();
        } else if let Some(pos) = s.iter().rposition(|&p| p == self.ptr) {
            s.remove(pos);
        }
    }
}

#[inline]
pub(crate) fn enter_el_click_ev_guard(
    scope: &mut v8::PinScope<'_, '_>,
    ev: Local<'_, v8::Object>,
) -> Option<ActiveElClickGuard> {
    let ptr = crate::native::event::state_of(scope, ev).map(|h| h.as_ref() as *const _ as usize)?;
    let stack = if let Some(slot) = scope.get_slot::<ElClickEvStack>() {
        std::rc::Rc::clone(&slot.0)
    } else {
        let rc = std::rc::Rc::new(std::cell::RefCell::new(Vec::with_capacity(4)));
        scope.set_slot(ElClickEvStack(std::rc::Rc::clone(&rc)));
        rc
    };
    stack.borrow_mut().push(ptr);
    Some(ActiveElClickGuard { stack, ptr })
}

#[inline]
pub(crate) fn is_active_el_click_ev(
    scope: &mut v8::PinScope<'_, '_>,
    ev: Local<'_, v8::Object>,
) -> bool {
    let stack = match scope.get_slot::<ElClickEvStack>() {
        Some(slot) if !slot.0.borrow().is_empty() => std::rc::Rc::clone(&slot.0),
        _ => return false,
    };
    crate::native::event::state_of(scope, ev)
        .is_some_and(|h| stack.borrow().contains(&(h.as_ref() as *const _ as usize)))
}

#[inline]
fn find_chain_field_index(chain: &[&UiDict], key: &[u8]) -> Option<usize> {
    let mut base = 0usize;
    for dict in chain {
        if let Ok(pos) = dict.fields.binary_search_by(|f| f.name.cmp(key)) {
            return Some(base + pos);
        }
        base += dict.fields.len();
    }
    None
}

#[inline]
fn field_at_flat_index(
    chain: &[&'static UiDict],
    mut idx: usize,
) -> Option<(&'static UiDict, UiField)> {
    for &dict in chain {
        if idx < dict.fields.len() {
            return Some((dict, dict.fields[idx]));
        }
        idx -= dict.fields.len();
    }
    None
}

/// Apply all dictionary fields from `io` onto `ui` in exact WebIDL lexicographic
/// order, skipping absent properties on plain object literals (`{ bubbles: true,
/// cancelable: true }`, `{ bubbles: true, key: "Enter", keyCode: 13 }`) via a
/// `u64` bitmask over `io`'s own string keys (avoiding 26–41 absent `Object::Get`
/// calls per UIEvent construction).
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_ui_dict_chain<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ui: &UiEventCppObj,
    name: &str,
    chain: &[&'static UiDict],
    io: Local<'s, v8::Object>,
    pre_snap: Option<PlainDictSnap<'s>>,
    mod_bits: &mut u32,
    ptr_tx: &mut Option<i32>,
    ptr_ty: &mut Option<i32>,
    ptr_alt: &mut Option<f64>,
    ptr_az: &mut Option<f64>,
) -> Option<()> {
    let mut fallback_from: Option<usize> = Some(0);
    let snap_opt = pre_snap.or_else(|| scan_plain_dict_snap(scope, io, chain));
    if let Some(snap) = snap_opt {
        fallback_from = None;
        let mut mask = snap.ui_mask;
        while mask != 0 {
            let bit = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let Some((dict, field)) = field_at_flat_index(chain, bit) else {
                break;
            };
            let fk = istr(scope, field.name);
            let raw = io.get(scope, fk.into())?;
            if !raw.is_undefined() {
                let fname = std::str::from_utf8(field.name).unwrap_or("");
                let fpre = format!(
                    "Failed to construct '{name}': Failed to read the '{fname}' property from '{}'",
                    dict.dict_name
                );
                apply_ui_dict_field(
                    scope, ui, field.id, raw, &fpre, mod_bits, ptr_tx, ptr_ty, ptr_alt, ptr_az,
                )?;
            }
            if !plain_dict_keys_unchanged(
                scope,
                io,
                snap.own_keys,
                snap.klen,
                snap.proto_v,
                snap.proto_o,
            ) {
                fallback_from = Some(bit + 1);
                break;
            }
        }
    }
    if let Some(start_flat) = fallback_from {
        let mut flat = 0usize;
        for dict in chain {
            for field in dict.fields {
                let cur = flat;
                flat += 1;
                if cur < start_flat {
                    continue;
                }
                let fk = istr(scope, field.name);
                let raw = io.get(scope, fk.into())?;
                if raw.is_undefined() {
                    continue;
                }
                let fname = std::str::from_utf8(field.name).unwrap_or("");
                let fpre = format!(
                    "Failed to construct '{name}': Failed to read the '{fname}' property from '{}'",
                    dict.dict_name
                );
                apply_ui_dict_field(
                    scope, ui, field.id, raw, &fpre, mod_bits, ptr_tx, ptr_ty, ptr_alt, ptr_az,
                )?;
            }
        }
    }
    Some(())
}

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
    if !is_top
        && let Some(rid) = crate::dom_wrapper::iframe_fast_win_realm_id(scope, win)
        && let Some(doc) = crate::dom_wrapper::iframe_fast_doc_for_rid(scope, rid)
        && let Some(de_nid) = crate::dom_wrapper::iframe_fast_doc_root_nid(scope, doc)
        && let Some(v) = root_pair_scroll_val(scope, Some(de_nid), x)
    {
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
    ui: &UiEventCppObj,
) -> Option<Option<Local<'s, v8::Object>>> {
    let this = Local::new(scope, this);
    let cur_global = scope.get_current_context().global(scope);
    let top_global =
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, cur_global)
            .unwrap_or(cur_global);
    if let Some(view_obj) = ui.view.get(scope).and_then(as_obj) {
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
        // fast-path: packed DOM wrappers resolve owning document without `nodeType`/`ownerDocument` `Object::Get`;
        // non-packed / proxy targets fall back to the JS property path below.
        let doc_opt = if !tgt.is_proxy()
            && let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(tgt)
        {
            if (brand & crate::dom_wrapper::DOM_BRAND_DOCUMENT) != 0 {
                Some(tgt)
            } else {
                let pk = priv_key_bytes(scope, crate::webidl::core::v8_util::PRIV_OWNER_DOC);
                tgt.get_private(scope, pk)
                    .and_then(as_obj)
                    .or_else(|| {
                        let rid = crate::dom_wrapper::node_creation_realm(scope, nid);
                        (rid != 0)
                            .then(|| crate::dom_wrapper::iframe_fast_doc_for_rid(scope, rid))
                            .flatten()
                    })
                    .or_else(|| {
                        let odk = istr(scope, b"ownerDocument");
                        tgt.get(scope, odk.into()).and_then(as_obj)
                    })
            }
        } else {
            let ntk = istr(scope, b"nodeType");
            if tgt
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
            }
        };
        if let Some(doc) = doc_opt {
            if let Some(iwin) = crate::dom_wrapper::iframe_fast_doc_win(scope, doc) {
                return Some(Some(iwin));
            }
            if crate::dom_wrapper::cached_main_doc_fast(scope)
                .is_some_and(|md| doc.strict_equals(md.into()))
            {
                return Some(None);
            }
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
    ui: &UiEventCppObj,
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
        if let Some(owner) = event_owning_win(scope, this, ui) {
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

#[cfg(test)]
mod wave25b_uievent_tests {
    use std::rc::Rc;

    fn boot_full_dom_vm() -> diting_runtime::Vm {
        crate::init_runtime();
        let mut vm = diting_runtime::Vm::new();
        let dom = diting_dom::DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::native::event::install(scope, g);
            crate::native::event_target::install(scope, g);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        vm
    }

    #[test]
    fn wave25b_uievent_bitmask_dict_fast_path_and_mutation_fallbacks() {
        let mut vm = boot_full_dom_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // 1. No init / EventInit-only plain object (0 UIEvent field reads)
                    const m0 = new MouseEvent('click');
                    if (m0.bubbles || m0.clientX !== 0 || m0.altKey) throw new Error('m0');
                    const m1 = new MouseEvent('click', { bubbles: true, cancelable: true });
                    if (!m1.bubbles || !m1.cancelable || m1.clientX !== 0 || m1.ctrlKey) throw new Error('m1');

                    // 2. Common plain object with UI/Mouse/Key fields
                    const k1 = new KeyboardEvent('keydown', {
                        bubbles: true, key: 'Enter', code: 'Enter', keyCode: 13, shiftKey: true, repeat: true,
                    });
                    if (!k1.bubbles || k1.key !== 'Enter' || k1.code !== 'Enter' || k1.keyCode !== 13 || !k1.shiftKey || !k1.repeat) {
                        throw new Error('k1');
                    }

                    // 3. Object.create(null) dict
                    const nulInit = Object.assign(Object.create(null), { clientX: 77, button: 2 });
                    const mNul = new MouseEvent('mousedown', nulInit);
                    if (mNul.clientX !== 77 || mNul.button !== 2) throw new Error('mNul');

                    // 4. Getter adds a later lexicographic property mid-read -> mutation fallback catches ctrlKey
                    const mut1 = {
                        get altKey() { this.ctrlKey = true; return true; },
                    };
                    const mMut1 = new MouseEvent('click', mut1);
                    if (!mMut1.altKey || !mMut1.ctrlKey) throw new Error('mut1');

                    // 5. Getter swaps keys keeping own property length constant -> key identity check catches ctrlKey
                    const mut2 = {
                        placeholder: 1,
                        get altKey() { delete this.placeholder; this.ctrlKey = true; return true; },
                    };
                    const mMut2 = new MouseEvent('click', mut2);
                    if (!mMut2.altKey || !mMut2.ctrlKey) throw new Error('mut2');

                    // 6. valueOf side-effect adds a later property mid-conversion
                    const mut3 = {
                        clientX: { valueOf() { mut3.clientY = 55; return 12; } },
                    };
                    const mMut3 = new MouseEvent('click', mut3);
                    if (mMut3.clientX !== 12 || mMut3.clientY !== 55) throw new Error('mut3');

                    // 7. Getter mutates prototype chain mid-read
                    const mut4 = {
                        get altKey() { Object.setPrototypeOf(this, { shiftKey: true }); return true; },
                    };
                    const mMut4 = new MouseEvent('click', mut4);
                    if (!mMut4.altKey || !mMut4.shiftKey) throw new Error('mut4');

                    // 8. Proxy init dict falls back to full WebIDL order
                    const pInit = new Proxy({ clientX: 33 }, {
                        get(t, k, r) { return k === 'ctrlKey' ? true : Reflect.get(t, k, r); },
                    });
                    const mProxy = new MouseEvent('click', pInit);
                    if (mProxy.clientX !== 33 || !mProxy.ctrlKey) throw new Error('mProxy');

                    // 9. Object.prototype pollution bypasses plain-dict fast path cleanly
                    Object.prototype.metaKey = true;
                    try {
                        const mPoll = new MouseEvent('click', { bubbles: true });
                        if (!mPoll.metaKey) throw new Error('mPoll');
                    } finally {
                        delete Object.prototype.metaKey;
                    }
                    const mClean = new MouseEvent('click', { bubbles: true });
                    if (mClean.metaKey) throw new Error('mClean after delete');

                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
    }

    #[test]
    fn wave25d_apply_ui_dict_chain_snapshot_zero_base_cnt_and_event_init() {
        let mut vm = boot_full_dom_vm();
        // Simulate prebaked V8 snapshot boot where `install_uievent_api` ran in a
        // separate build process and `OBJ_PROTO_CLEAN_KEY_COUNT` starts at 0.
        super::OBJ_PROTO_CLEAN_KEY_COUNT.store(0, std::sync::atomic::Ordering::Relaxed);
        let res = vm
            .eval_string(
                r#"
                (() => {
                    // 1. Plain EventInit + UIEventInit literals lazily recover OBJ_PROTO_CLEAN_KEY_COUNT
                    const m = new MouseEvent('click', { bubbles: true, cancelable: true, clientX: 42 });
                    if (!m.bubbles || !m.cancelable || m.composed || m.clientX !== 42 || m.clientY !== 0) {
                        throw new Error('mouse-plain');
                    }
                    const k = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, ctrlKey: true });
                    if (!k.bubbles || k.cancelable || k.key !== 'Enter' || !k.ctrlKey || k.altKey) {
                        throw new Error('key-plain');
                    }
                    const ev = new Event('ping', { cancelable: true });
                    if (ev.bubbles || !ev.cancelable || ev.composed) {
                        throw new Error('ev-plain');
                    }
                    const cev = new CustomEvent('custom', { bubbles: true, detail: { ok: 7 } });
                    if (!cev.bubbles || cev.cancelable || cev.detail.ok !== 7) {
                        throw new Error('cev-plain');
                    }

                    // 2. Getter on EventInit (`bubbles`) mutates later EventInit + UIEventInit keys
                    const mutEv = {
                        get bubbles() {
                            this.cancelable = true;
                            this.clientX = 88;
                            return true;
                        },
                    };
                    const mMut = new MouseEvent('click', mutEv);
                    if (!mMut.bubbles || !mMut.cancelable || mMut.clientX !== 88) {
                        throw new Error('ev-getter-mut:' + mMut.bubbles + ',' + mMut.cancelable + ',' + mMut.clientX);
                    }

                    // 3. Getter on CustomEvent `bubbles` adds `detail`
                    const mutCev = {
                        get bubbles() {
                            this.detail = 'late';
                            return true;
                        },
                    };
                    const cMut = new CustomEvent('x', mutCev);
                    if (!cMut.bubbles || cMut.detail !== 'late') {
                        throw new Error('cev-getter-mut');
                    }

                    // 4. Child iframe plain dict literal (iframe Object.prototype)
                    const ifr = document.createElement('iframe');
                    document.body.appendChild(ifr);
                    const iw = ifr.contentWindow;
                    const im = new iw.MouseEvent('click', { bubbles: true, cancelable: true, button: 1 });
                    if (!im.bubbles || !im.cancelable || im.button !== 1) {
                        throw new Error('iframe-mouse');
                    }

                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
        assert!(
            super::OBJ_PROTO_CLEAN_KEY_COUNT.load(std::sync::atomic::Ordering::Relaxed) > 0,
            "lazy clean Object.prototype check must populate OBJ_PROTO_CLEAN_KEY_COUNT after snapshot boot"
        );
    }
}
