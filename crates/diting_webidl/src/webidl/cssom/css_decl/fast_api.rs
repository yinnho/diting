//! V8 158 `Type::Void` Fast API callbacks and zero-allocation hot-path helpers
//! for `CSSStyleDeclaration`:
//! - `CSSStyleDeclaration.prototype.setProperty(prop, val)` (2-arg overload)
//! - `CSSStyleDeclaration.prototype.setProperty(prop, val, priority)` (3-arg overload)
//! - `CSSStyleDeclaration.prototype.cssText` setter (`FAST_CSS_CSSTEXT_SET`)
//!
//! Safety contract:
//! - Every `SyncCFunctionInfo` returns `Type::Void` (100% lazy-deopt safe in V8 158).
//! - Every `SeqOneByteString` slice is copied off the V8 GC heap before any V8 scope/allocation.
//! - All 3 external references (`&CFunction`, `address()`, `type_info()`) per overload
//!   are registered via `push_css_fast_api_refs`.

use std::borrow::Cow;
use std::cell::Cell;

thread_local! {
    static PAINT_ONLY_PROP_HINT: Cell<bool> = const { Cell::new(false) };
}

#[inline]
pub(super) fn with_paint_only_prop_hint<R>(paint_only: bool, f: impl FnOnce() -> R) -> R {
    if !paint_only {
        return f();
    }
    struct Guard(bool);
    impl Drop for Guard {
        fn drop(&mut self) {
            PAINT_ONLY_PROP_HINT.with(|c| c.set(self.0));
        }
    }
    let prev = PAINT_ONLY_PROP_HINT.with(|c| c.replace(true));
    let _guard = Guard(prev);
    f()
}

use v8::{Local, Name, PropertyDescriptor};

use crate::arena::ArenaHandle;
use crate::dom_wrapper::{
    DOM_BRAND_ELEMENT, dom_node_nid_and_brand_fast, fast_ptrs_from_iso, v8_str_ascii_fast,
};
use crate::realm_state::realm_from_scope;
use crate::webidl::core::convert::illegal_invocation;
use crate::webidl::core::v8_util::istr;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, make_native_fn, make_native_fn_fast,
    push_fast_cfunc_refs,
};

use super::props_fast::{
    decl_attr_rev_clear, decl_attr_rev_matches, decl_attr_rev_stamp, decl_cache_clear,
    decl_cache_get, decl_cache_set, read_decl_meta_fast,
};
use super::{
    cb_css_decl_csstext_get, cb_css_decl_csstext_set, cb_css_decl_set_property, decl_owner_obj,
    decl_rule_kind, require_css_decl, serialize, set_property_resolved,
};

#[inline]
fn copy_one_byte_off_heap<'a>(
    bytes: &[u8],
    stack: &'a mut [u8],
    heap: &'a mut Vec<u8>,
) -> &'a [u8] {
    if bytes.len() <= stack.len() {
        stack[..bytes.len()].copy_from_slice(bytes);
        &stack[..bytes.len()]
    } else {
        heap.clear();
        heap.extend_from_slice(bytes);
        heap.as_slice()
    }
}

#[inline]
fn latin1_to_cow(bytes: &[u8]) -> Cow<'_, str> {
    if bytes.is_ascii() {
        // SAFETY: `bytes.is_ascii()` guarantees valid UTF-8.
        Cow::Borrowed(std::str::from_utf8(bytes).unwrap())
    } else {
        Cow::Owned(bytes.iter().map(|&b| b as char).collect())
    }
}

#[inline]
pub(super) fn with_realm_fast<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&crate::realm_state::WebidlRealmState) -> R,
) -> Option<R> {
    if let Some(fp) = fast_ptrs_from_iso(scope) {
        let rp = fp.realm_state.get();
        if !rp.is_null() {
            // SAFETY: `fp.alive` guarantees `WebidlRealmState` is live on this isolate.
            return Some(f(unsafe { &*rp }));
        }
    }
    let mut f_opt = Some(f);
    if let Some(res) =
        crate::realm_state::with_active_realm_ref(scope, |st| f_opt.take().unwrap()(st))
    {
        return Some(res);
    }
    realm_from_scope(scope).map(|r| f_opt.take().unwrap()(&r))
}

/// Check surrogate-attr & creation-realm state for `nid` without opening a
/// `PinScope`. Returns `None` ONLY when surrogate attributes are active
/// (requiring JS `setAttribute` UTF-16 sidecar sync), and `Some(has_cr)`
/// otherwise so iframe elements (e.g. Speedometer 3.1 `testFrame`) take the
/// direct Rust `DomCore::set_attribute` fast path.
#[inline]
pub(super) fn fast_style_attr_realm_state(isolate: &v8::Isolate, nid: i32) -> Option<bool> {
    let any_surr = crate::webidl::dom::domcore_elem_attr::any_surrogate_attr_ever();
    let has_surr_or_cr = if let Some(fp) = fast_ptrs_from_iso(isolate) {
        let w = fp.wrappers.get();
        if w.is_null() {
            return None;
        }
        // SAFETY: `fp.alive` guarantees `DomWrapperTable` is live on this isolate.
        unsafe { &*w }.borrow().has_surrogate_or_creation_realm(nid)
    } else {
        let addr = diting_runtime::isolate_identity(isolate);
        (any_surr && crate::dom_wrapper::has_surrogate_attrs_by_addr(addr))
            || crate::dom_wrapper::needs_attr_realm_slow_path_by_addr(addr, nid)
    };
    if has_surr_or_cr
        && any_surr
        && crate::dom_wrapper::has_surrogate_attrs_by_addr(diting_runtime::isolate_identity(
            isolate,
        ))
    {
        return None;
    }
    Some(has_surr_or_cr)
}

#[inline]
pub(super) fn contains_ascii_ci(haystack: &str, needle_lower: &[u8]) -> bool {
    haystack.len() >= needle_lower.len()
        && haystack
            .as_bytes()
            .windows(needle_lower.len())
            .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

#[inline]
pub(super) fn normalize_prop_name_cow(raw_k: &str) -> Cow<'_, str> {
    if !raw_k.is_empty()
        && !raw_k.starts_with("--")
        && raw_k
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'-' || b.is_ascii_digit())
    {
        return if raw_k == "-webkit-line-clamp" {
            Cow::Borrowed("line-clamp")
        } else {
            Cow::Borrowed(raw_k)
        };
    }
    let mut k = serialize::normalize_css_prop_name(raw_k, false);
    if k == "-webkit-line-clamp" {
        k = "line-clamp".to_string();
    }
    Cow::Owned(k)
}

/// Fast CSSOM serialization that avoids allocating a `HashMap` and `Vec` when
/// no entry can participate in shorthand merging or custom-ident escaping.
#[inline]
pub(super) fn serialize_css_props_fast(entries: &[(String, String, bool)]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    if entries.len() == 1 {
        let (k, v, imp) = &entries[0];
        if k.starts_with("--") {
            return serialize::serialize_css_props(entries);
        }
        let mut out = String::with_capacity(k.len() + v.len() + if *imp { 15 } else { 4 });
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        if *imp {
            out.push_str(" !important");
        }
        out.push(';');
        return out;
    }
    let mut inset_mask = 0u8;
    let mut margin_mask = 0u8;
    let mut padding_mask = 0u8;
    let mut pair_mask = 0u16;
    let mut tri_mask = 0u16;
    let mut needs_full = false;
    for (k, _, _) in entries {
        let ks = k.as_str();
        if ks.starts_with("--") || ks == "all" || ks.starts_with("border-") {
            needs_full = true;
            break;
        }
        match ks {
            "top" => inset_mask |= 1 << 0,
            "right" => inset_mask |= 1 << 1,
            "bottom" => inset_mask |= 1 << 2,
            "left" => inset_mask |= 1 << 3,
            "margin-top" => margin_mask |= 1 << 0,
            "margin-right" => margin_mask |= 1 << 1,
            "margin-bottom" => margin_mask |= 1 << 2,
            "margin-left" => margin_mask |= 1 << 3,
            "padding-top" => padding_mask |= 1 << 0,
            "padding-right" => padding_mask |= 1 << 1,
            "padding-bottom" => padding_mask |= 1 << 2,
            "padding-left" => padding_mask |= 1 << 3,
            "overflow-x" => pair_mask |= 1 << 0,
            "overflow-y" => pair_mask |= 1 << 1,
            "background-position-x" => pair_mask |= 1 << 2,
            "background-position-y" => pair_mask |= 1 << 3,
            "row-gap" => pair_mask |= 1 << 4,
            "column-gap" => pair_mask |= 1 << 5,
            "padding-inline-start" => pair_mask |= 1 << 6,
            "padding-inline-end" => pair_mask |= 1 << 7,
            "padding-block-start" => pair_mask |= 1 << 8,
            "padding-block-end" => pair_mask |= 1 << 9,
            "margin-inline-start" => pair_mask |= 1 << 10,
            "margin-inline-end" => pair_mask |= 1 << 11,
            "margin-block-start" => pair_mask |= 1 << 12,
            "margin-block-end" => pair_mask |= 1 << 13,
            "inset-inline-start" => pair_mask |= 1 << 14,
            "inset-inline-end" => pair_mask |= 1 << 15,
            "inset-block-start" | "inset-block-end" => {
                needs_full = true;
                break;
            }
            "flex-grow" => tri_mask |= 1 << 0,
            "flex-shrink" => tri_mask |= 1 << 1,
            "flex-basis" => tri_mask |= 1 << 2,
            "outline-width" => tri_mask |= 1 << 3,
            "outline-style" => tri_mask |= 1 << 4,
            "outline-color" => tri_mask |= 1 << 5,
            "list-style-position" => tri_mask |= 1 << 6,
            "list-style-image" => tri_mask |= 1 << 7,
            "list-style-type" => tri_mask |= 1 << 8,
            _ => {}
        }
    }
    let has_complete_pair = (pair_mask & 0b0000_0000_0000_0011) == 0b0000_0000_0000_0011
        || (pair_mask & 0b0000_0000_0000_1100) == 0b0000_0000_0000_1100
        || (pair_mask & 0b0000_0000_0011_0000) == 0b0000_0000_0011_0000
        || (pair_mask & 0b0000_0000_1100_0000) == 0b0000_0000_1100_0000
        || (pair_mask & 0b0000_0011_0000_0000) == 0b0000_0011_0000_0000
        || (pair_mask & 0b0000_1100_0000_0000) == 0b0000_1100_0000_0000
        || (pair_mask & 0b0011_0000_0000_0000) == 0b0011_0000_0000_0000
        || (pair_mask & 0b1100_0000_0000_0000) == 0b1100_0000_0000_0000;
    let has_complete_tri = (tri_mask & 0b000_000_111) == 0b000_000_111
        || (tri_mask & 0b000_111_000) == 0b000_111_000
        || (tri_mask & 0b111_000_000) == 0b111_000_000;
    if needs_full
        || inset_mask == 0b1111
        || margin_mask == 0b1111
        || padding_mask == 0b1111
        || has_complete_pair
        || has_complete_tri
    {
        return serialize::serialize_css_props(entries);
    }
    let cap: usize = entries
        .iter()
        .map(|(k, v, imp)| k.len() + v.len() + if *imp { 15 } else { 4 })
        .sum();
    let mut out = String::with_capacity(cap);
    for (i, (k, v, imp)) in entries.iter().enumerate() {
        if i > 0 {
            out.push_str("; ");
        }
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        if *imp {
            out.push_str(" !important");
        }
    }
    out.push(';');
    out
}

/// Sync an owned `CssDeclState` from its owning element's `style` attribute
/// using a single zero-allocation `DomTree` read when unchanged.
pub(super) fn pull_style_attr_with_handle(
    scope: &mut v8::PinScope<'_, '_>,
    raw: Local<'_, v8::Object>,
    handle: ArenaHandle,
    owner: Local<'_, v8::Object>,
) {
    // fast-path: non-DOM / proxy owners fall through to `getAttributeNS`/`getAttribute` below.
    let nid_opt = if !owner.is_proxy() {
        dom_node_nid_and_brand_fast(owner)
            .map(|(n, _)| n)
            .filter(|&n| n >= 0)
    } else {
        crate::dom_wrapper::dom_node_nid_and_brand(scope, owner)
            .map(|(n, _)| n)
            .filter(|&n| n >= 0)
    };
    if let Some(nid) = nid_opt {
        let sync_res: Option<(u64, u32, Option<Option<String>>)> =
            with_realm_fast(scope, |realm| {
                let dom_b = realm.dom_tree.borrow();
                let dom = dom_b.as_ref()?;
                let tree_id = dom.tree_id();
                let node_id = diting_dom::NodeId::new(nid as u32);
                let view = dom.read_view();
                let cur_rev = view.attr_rev(node_id);
                let decls = realm.css_decls.borrow();
                if let Some(st) = decls.get(handle)
                    && st.last_attr_dom_synced
                {
                    if decl_attr_rev_matches(raw, tree_id, cur_rev) {
                        return Some((tree_id, cur_rev, None));
                    }
                    let cur_attr = view
                        .get(node_id)
                        .and_then(|n| n.get_attribute_ns("", "style"));
                    if st.last_attr.as_deref() == cur_attr {
                        return Some((tree_id, cur_rev, None));
                    }
                    return Some((tree_id, cur_rev, Some(cur_attr.map(str::to_string))));
                }
                let cur_attr = view
                    .get(node_id)
                    .and_then(|n| n.get_attribute_ns("", "style"));
                Some((tree_id, cur_rev, Some(cur_attr.map(str::to_string))))
            })
            .flatten();
        if let Some((tree_id, cur_rev, changed_opt)) = sync_res {
            let Some(new_attr) = changed_opt else {
                decl_attr_rev_stamp(raw, tree_id, cur_rev);
                return;
            };
            let base_url = new_attr
                .as_deref()
                .filter(|s| contains_ascii_ci(s, b"url("))
                .and_then(|_| super::super::css_dom::decl_owner_base_uri(scope, owner));
            let _ = with_realm_fast(scope, |realm| {
                let mut decls = realm.css_decls.borrow_mut();
                if let Some(st) = decls.get_mut(handle) {
                    st.parse_css_str(
                        new_attr.as_deref().unwrap_or(""),
                        None,
                        false,
                        base_url.as_deref(),
                    );
                    st.last_attr = new_attr;
                    st.last_attr_dom_synced = true;
                }
            });
            decl_attr_rev_stamp(raw, tree_id, cur_rev);
            return;
        }
    }
    decl_attr_rev_clear(raw);
    let last_v = decl_cache_get(scope, raw);
    let nl = v8::null(scope);
    let sk = istr(scope, b"style");
    let Some(attr) = call_method(scope, owner, "getAttributeNS", &[nl.into(), sk.into()])
        .or_else(|| call_method(scope, owner, "getAttribute", &[sk.into()]))
    else {
        return;
    };
    if let Some(last) = last_v
        && attr.strict_equals(last)
    {
        return;
    }
    let base_url = super::super::css_dom::decl_owner_base_uri(scope, owner);
    let text = if attr.is_null_or_undefined() || !attr.boolean_value(scope) {
        String::new()
    } else {
        attr.to_rust_string_lossy(scope)
    };
    let _ = with_realm_fast(scope, |realm| {
        let mut decls = realm.css_decls.borrow_mut();
        if let Some(st) = decls.get_mut(handle) {
            st.parse_css_str(&text, None, false, base_url.as_deref());
            st.last_attr = None;
            st.last_attr_dom_synced = false;
        }
    });
    decl_cache_set(raw, attr);
}

/// Push an updated `CssDeclState` back to its owning element (direct Rust
/// `DomCore::set_attribute` when observer/CE-free, falling back to JS
/// `owner.setAttribute("style", text)` whenever MutationObserver, CustomElements,
/// creation realms, surrogates, or non-native owners are active) or notify its
/// owning CSS rule's stylesheet.
pub(super) fn push_style_attr_with_handle(
    scope: &mut v8::PinScope<'_, '_>,
    raw: Local<'_, v8::Object>,
    handle: ArenaHandle,
    owner_opt: Option<Local<'_, v8::Object>>,
) {
    let Some(owner) = owner_opt else {
        decl_cache_clear(scope, raw);
        if let Some(rule) = get_prop(scope, raw, "_parentRule")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(crate::webidl::core::v8_util::as_obj)
            && let Some(sheet) = get_prop(scope, rule, "parentStyleSheet")
                .filter(|v| !v.is_null_or_undefined())
                .and_then(crate::webidl::core::v8_util::as_obj)
        {
            let tr = v8::Boolean::new(scope, true);
            crate::webidl::dom::dom_shims_core::install_hidden_val(
                scope,
                sheet,
                "_cssomEdited",
                tr.into(),
            );
            let _ = call_method(scope, sheet, "_cssomChanged", &[]);
        }
        return;
    };
    let Some(text) = with_realm_fast(scope, |realm| {
        let decls = realm.css_decls.borrow();
        decls
            .get(handle)
            .map(|st| serialize_css_props_fast(&st.entries))
    })
    .flatten() else {
        return;
    };
    // Direct Rust `DomCore::set_attribute("style", text)` fast path — handles
    // main-document, iframe creation realms, MO, CE, and CSP marking directly
    // in Rust with ZERO JS `owner.setAttribute` callback bounce (falls back
    // only for non-ASCII/surrogate/membrane/non-native owners).
    // fast-path: falls back to `call_method(owner, "setAttribute", ...)` below.
    if !owner.is_proxy()
        && text.is_ascii()
        && !crate::dom_wrapper::has_membrane_objects(scope)
        && let Some((nid, brand)) = dom_node_nid_and_brand_fast(owner)
        && (brand & DOM_BRAND_ELEMENT) != 0
        && nid >= 0
        && let Some(has_cr) = fast_style_attr_realm_state(scope, nid)
        && let Some(Some((existed, doc_has_csp, tree_id, post_rev, w))) =
            with_realm_fast(scope, |realm| {
                let c = realm.dom_core.borrow();
                let dom_g = realm.dom_tree.borrow();
                let dom = dom_g.as_ref()?;
                let node_id = diting_dom::NodeId::new(nid as u32);
                let (existed, has_ns_style) = dom
                    .with_node(node_id, |n| {
                        let ex = !has_cr || n.get_attribute_ns("", "style").is_some();
                        let ns_s = n.attrs().is_some_and(|attrs| {
                            attrs
                                .iter()
                                .any(|a| !a.name.ns.is_empty() && a.name.local.as_str() == "style")
                        });
                        (ex, ns_s)
                    })
                    .unwrap_or((!has_cr, false));
                let host_g = realm.layout_host.borrow();
                let doc_has_csp = host_g.as_deref().is_some_and(|h| h.csp_meta(None));
                let paint_only_stop = PAINT_ONLY_PROP_HINT
                    .with(Cell::get)
                    .then(|| dom.snapshot_paint_only_layout_dirty(node_id))
                    .flatten();
                let w = if has_ns_style {
                    c.set_attribute_ns_strict(
                        dom,
                        host_g.as_deref(),
                        nid,
                        "style",
                        &text,
                        "",
                        false,
                    )
                } else {
                    c.set_attribute(dom, host_g.as_deref(), nid, "style", &text, "")
                };
                if let Some(stop_hops) = paint_only_stop {
                    dom.restore_paint_only_layout_dirty(node_id, stop_hops);
                }
                let post_rev = dom.attr_rev(node_id);
                Some((existed, doc_has_csp, dom.tree_id(), post_rev, w))
            })
    {
        let _ = with_realm_fast(scope, |realm| {
            let mut decls = realm.css_decls.borrow_mut();
            if let Some(st) = decls.get_mut(handle) {
                st.last_attr = Some(text);
                st.last_attr_dom_synced = true;
            }
        });
        decl_attr_rev_stamp(raw, tree_id, post_rev);
        if !existed {
            let rid =
                crate::webidl::dom::domcore_elem_attr::elem_doc_realm_id_fast(scope, owner, nid);
            crate::dom_wrapper::record_attr_creation_realm(scope, nid, "", "style", rid);
        }
        if doc_has_csp {
            crate::webidl::core::v8_util::priv_set_bool(
                scope,
                owner,
                b"diting#styleAttrChecked",
                true,
            );
            crate::webidl::core::v8_util::priv_set_bool(scope, owner, b"diting#clonedCssom", true);
        }
        if w.has_reactions() {
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            crate::webidl::dom::domcore_elem_attr::handle_dom_attr_write(
                scope, global, owner, &w, true,
            );
        }
        if w.conn {
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            if crate::webidl::anim::anim_transition::has_any_anim_or_transition_source(
                scope, global,
            ) {
                let _ = call_global(scope, global, "_scheduleAnimationCheck", &[owner.into()]);
                let _ = call_global(scope, global, "_scheduleTransitionCheck", &[owner.into()]);
            }
        }
        return;
    }
    let tv = v8_str(scope, &text);
    decl_cache_set(raw, tv.into());
    decl_attr_rev_clear(raw);
    let _ = with_realm_fast(scope, |realm| {
        let mut decls = realm.css_decls.borrow_mut();
        if let Some(st) = decls.get_mut(handle) {
            st.last_attr = Some(text);
            st.last_attr_dom_synced = true;
        }
    });
    let sk = istr(scope, b"style");
    let _cssom_guard = crate::webidl::security::csp_report::enter_cssom_style_guard();
    let _ = call_method(scope, owner, "setAttribute", &[sk.into(), tv.into()]);
}

#[inline]
pub(super) fn owner_may_be_iframe(owner: Local<'_, v8::Object>) -> bool {
    // fast-path: non-native/proxy elements conservatively return `true`.
    if owner.is_proxy() {
        return true;
    }
    let Some((_, brand)) = dom_node_nid_and_brand_fast(owner) else {
        return true;
    };
    let tag_id = crate::dom_wrapper::dom_brand_tag_id(brand);
    tag_id == 0 || crate::dom_wrapper::html_tag_pair(tag_id).map(|(l, _)| l) == Some("iframe")
}

pub(super) fn css_decl_csstext_set_with_handle(
    scope: &mut v8::PinScope<'_, '_>,
    raw: Local<'_, v8::Object>,
    handle: ArenaHandle,
    owner_opt: Option<Local<'_, v8::Object>>,
    text: &str,
) {
    let rk = if owner_opt.is_some() {
        None
    } else {
        decl_rule_kind(scope, raw)
    };
    if let Some(owner) = owner_opt {
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        if contains_ascii_ci(text, b"transition") {
            crate::webidl::anim::anim_transition::ensure_before_change_snapshot(
                scope, global, owner, false,
            );
        } else {
            crate::webidl::anim::anim_transition::ensure_before_change_snapshot_for_mutation(
                scope, global, owner,
            );
        }
    }
    let cur_base = if contains_ascii_ci(text, b"url(") {
        owner_opt.and_then(|o| super::super::css_dom::decl_owner_base_uri(scope, o))
    } else {
        None
    };
    let _ = with_realm_fast(scope, |realm| {
        let mut decls = realm.css_decls.borrow_mut();
        if let Some(st) = decls.get_mut(handle) {
            st.parse_css_str(text, rk, false, cur_base.as_deref());
        }
    });
    push_style_attr_with_handle(scope, raw, handle, owner_opt);
}

#[inline]
pub(super) fn read_v8_str_stack<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    stack: &'a mut [u8],
    owned: &'a mut String,
) -> &'a str {
    if let Ok(s) = Local::<v8::String>::try_from(val)
        && let Some(a) = v8_str_ascii_fast(scope, s, stack)
    {
        return a;
    }
    *owned = val.to_rust_string_lossy(scope);
    owned.as_str()
}

#[inline]
pub(super) fn read_csstext_val<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    stack_buf: &'a mut [u8; 256],
    owned: &'a mut String,
) -> &'a str {
    if val.is_null_or_undefined() {
        ""
    } else if let Ok(s) = Local::<v8::String>::try_from(val) {
        if s.length() == 0 {
            ""
        } else if let Some(a) = v8_str_ascii_fast(scope, s, stack_buf) {
            a
        } else {
            *owned = s.to_rust_string_lossy(scope);
            owned.as_str()
        }
    } else if !val.boolean_value(scope) {
        ""
    } else {
        *owned = val.to_rust_string_lossy(scope);
        owned.as_str()
    }
}

// ---------------------------------------------------------------------------
// 1. CSSStyleDeclaration.prototype.setProperty (2-arg & 3-arg Type::Void)
// ---------------------------------------------------------------------------

#[inline]
fn resolve_decl_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    recv: Local<'s, v8::Value>,
) -> Option<(Local<'s, v8::Object>, ArenaHandle)> {
    let Ok(this_obj) = Local::<v8::Object>::try_from(recv) else {
        illegal_invocation(scope);
        return None;
    };
    if let Some(meta) = read_decl_meta_fast(this_obj) {
        return Some((this_obj, meta.handle));
    }
    let raw = if this_obj.is_proxy() {
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this_obj)
    } else {
        Some(this_obj)
    };
    let Some(raw) = raw else {
        illegal_invocation(scope);
        return None;
    };
    if let Some(meta) = read_decl_meta_fast(raw) {
        return Some((raw, meta.handle));
    }
    // Non-native / unbacked receiver (e.g. `getComputedStyle(el)` called via
    // `CSSStyleDeclaration.prototype.setProperty.call(cs, ...)`, `{}` or
    // `Object.create(CSSStyleDeclaration.prototype)`): run standard brand check
    // (`require_css_decl` throws `Illegal invocation` for non-instances and
    // returns a state-less `raw` no-op for `getComputedStyle`).
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let _ = require_css_decl(scope, global, this_obj);
    None
}

#[cfg(test)]
pub(crate) static FAST_CSS_SET_PROP_HITS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
pub(crate) static FAST_CSS_CSSTEXT_HITS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[inline]
fn exec_fast_set_property(
    recv: Local<v8::Value>,
    prop_bytes: &[u8],
    val: Local<v8::Value>,
    prio_bytes: Option<&[u8]>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    let mut prop_stack = [0u8; 128];
    let mut prop_heap = Vec::new();
    let prop_stable = copy_one_byte_off_heap(prop_bytes, &mut prop_stack, &mut prop_heap);
    let mut prio_stack = [0u8; 32];
    let mut prio_heap = Vec::new();
    let prio_stable =
        prio_bytes.map(|b| copy_one_byte_off_heap(b, &mut prio_stack, &mut prio_heap));
    // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
    v8::callback_scope!(unsafe scope, opts);
    let Some((raw, handle)) = resolve_decl_fast(scope, recv) else {
        return;
    };
    let prop_name = latin1_to_cow(prop_stable);
    let prio_parsed = match prio_stable {
        None => Ok(false),
        Some(b"") => Ok(false),
        Some(b) if b.eq_ignore_ascii_case(b"important") => Ok(true),
        Some(_) => Err(()),
    };
    let owner_opt = decl_owner_obj(scope, raw);
    let paint_only = super::props_fast::is_paint_only_prop_name(&prop_name);
    with_paint_only_prop_hint(paint_only, || {
        set_property_resolved(scope, raw, handle, owner_opt, &prop_name, val, prio_parsed);
    });
}

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid handles, a non-null
// `FastApiOneByteString` matching `SeqOneByteString`, and a valid `options` ptr.
unsafe extern "C" fn fast_css_set_property_2(
    recv: Local<v8::Value>,
    prop: *const v8::fast_api::FastApiOneByteString,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    FAST_CSS_SET_PROP_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        // SAFETY: `prop` and `options` are non-null for the duration of this call.
        let (prop_bytes, opts) = unsafe { ((&*prop).as_bytes(), &*options) };
        exec_fast_set_property(recv, prop_bytes, val, None, opts);
    });
}

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid handles, non-null
// `FastApiOneByteString`s matching `SeqOneByteString`, and a valid `options` ptr.
unsafe extern "C" fn fast_css_set_property_3(
    recv: Local<v8::Value>,
    prop: *const v8::fast_api::FastApiOneByteString,
    val: Local<v8::Value>,
    prio: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    FAST_CSS_SET_PROP_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        // SAFETY: `prop`, `prio`, and `options` are non-null for the duration of this call.
        let (prop_bytes, prio_bytes, opts) =
            unsafe { ((&*prop).as_bytes(), (&*prio).as_bytes(), &*options) };
        exec_fast_set_property(recv, prop_bytes, val, Some(prio_bytes), opts);
    });
}

// ---------------------------------------------------------------------------
// 2. CSSStyleDeclaration.prototype.cssText setter (Type::Void)
// ---------------------------------------------------------------------------

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid handles and a
// non-null `FastApiCallbackOptions` pointer for the duration of the call.
unsafe extern "C" fn fast_css_csstext_set(
    recv: Local<v8::Value>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    FAST_CSS_CSSTEXT_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        // SAFETY: `options` is non-null and valid for this Fast API call.
        let opts = unsafe { &*options };
        // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
        v8::callback_scope!(unsafe scope, opts);
        let Some((raw, handle)) = resolve_decl_fast(scope, recv) else {
            return;
        };
        let mut stack_buf = [0u8; 256];
        let mut owned = String::new();
        let text = read_csstext_val(scope, val, &mut stack_buf, &mut owned);
        let owner_opt = decl_owner_obj(scope, raw);
        css_decl_csstext_set_with_handle(scope, raw, handle, owner_opt, text);
    });
}

// ---------------------------------------------------------------------------
// Static CFunctionInfo / CFunction descriptors (ALL Type::Void)
// ---------------------------------------------------------------------------

static INFO_SET_PROP_2: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::SeqOneByteString.as_info(),
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

static INFO_SET_PROP_3: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::SeqOneByteString.as_info(),
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::SeqOneByteString.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

#[repr(transparent)]
struct SyncCFunctionPair([v8::fast_api::CFunction; 2]);
// SAFETY: `CFunction` holds immutable static code & metadata pointers.
unsafe impl Sync for SyncCFunctionPair {}

static FAST_CSS_SET_PROPERTY_OVERLOADS: SyncCFunctionPair = SyncCFunctionPair([
    v8::fast_api::CFunction::new(
        fast_css_set_property_2 as *const std::ffi::c_void,
        &INFO_SET_PROP_2.0,
    ),
    v8::fast_api::CFunction::new(
        fast_css_set_property_3 as *const std::ffi::c_void,
        &INFO_SET_PROP_3.0,
    ),
]);

static INFO_CSSTEXT_SET: SyncCFunctionInfo = SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
    v8::fast_api::Type::Void.as_info(),
    &[
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::V8Value.as_info(),
        v8::fast_api::Type::CallbackOptions.as_info(),
    ],
    v8::fast_api::Int64Representation::Number,
));

pub(crate) static FAST_CSS_CSSTEXT_SET: SyncCFunction = SyncCFunction::new(
    fast_css_csstext_set as *const std::ffi::c_void,
    &INFO_CSSTEXT_SET,
);

// ---------------------------------------------------------------------------
// Installer & snapshot external-reference registration
// ---------------------------------------------------------------------------

// SAFETY: V8 invokes `FunctionCallback` with a valid `FunctionCallbackInfo`
// pointer for the duration of the call; the short-lived `callback_scope!` is
// dropped before forwarding `info` to `cb_css_decl_set_property`.
unsafe extern "C" fn cb_css_decl_set_property_with_hint(info: *const v8::FunctionCallbackInfo) {
    let paint_only = {
        // SAFETY: `info` is valid for this V8 callback invocation.
        let info_ref = unsafe { &*info };
        let args = v8::FunctionCallbackArguments::from_function_callback_info(info_ref);
        if args.length() >= 1
            && let Ok(ps) = v8::Local::<v8::String>::try_from(args.get(0))
        {
            // SAFETY: `info_ref` is valid for this V8 callback invocation.
            v8::callback_scope!(unsafe scope, info_ref);
            let mut stack_buf = [0u8; 64];
            v8_str_ascii_fast(scope, ps, &mut stack_buf)
                .is_some_and(super::props_fast::is_paint_only_prop_name)
        } else {
            false
        }
    };
    with_paint_only_prop_hint(paint_only, || {
        // SAFETY: `info` is valid for forwarding to `cb_css_decl_set_property`.
        unsafe { cb_css_decl_set_property(info) };
    });
}

pub(super) fn install_css_fast_set_property(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
) {
    if let Some(sp) = make_native_fn_fast(
        scope,
        cb_css_decl_set_property_with_hint,
        &FAST_CSS_SET_PROPERTY_OVERLOADS.0,
        "setProperty",
        2,
        None,
    ) {
        let mut desc = PropertyDescriptor::new_from_value_writable(sp.into(), true);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<Name> = istr(scope, b"setProperty").into();
        let _ = proto.define_property(scope, k, &desc);
    }
}

pub(super) fn install_css_fast_csstext(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
) {
    if let (Some(gfn), Some(sfn)) = (
        make_native_fn(scope, cb_css_decl_csstext_get, "get cssText", 0, None),
        make_native_fn_fast(
            scope,
            cb_css_decl_csstext_set,
            FAST_CSS_CSSTEXT_SET.as_slice(),
            "set cssText",
            1,
            None,
        ),
    ) {
        let mut desc = PropertyDescriptor::new_from_get_set(gfn.into(), sfn.into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<Name> = istr(scope, b"cssText").into();
        let _ = proto.define_property(scope, k, &desc);
    }
}

pub(super) fn push_css_fast_api_refs_inner(refs: &mut Vec<RawCb>) {
    refs.push(cb_css_decl_set_property_with_hint);
    for cfunc in &FAST_CSS_SET_PROPERTY_OVERLOADS.0 {
        // SAFETY: Identical to `push_fast_cfunc_refs`: registers `&CFunction`,
        // `address()`, and `type_info()` for each overload in the static pair.
        unsafe {
            refs.push(
                std::mem::transmute::<*const v8::fast_api::CFunction, RawCb>(
                    cfunc as *const v8::fast_api::CFunction,
                ),
            );
            refs.push(std::mem::transmute::<*const std::ffi::c_void, RawCb>(
                cfunc.address(),
            ));
            refs.push(std::mem::transmute::<
                *const v8::fast_api::CFunctionInfo,
                RawCb,
            >(
                cfunc.type_info() as *const v8::fast_api::CFunctionInfo
            ));
        }
    }
    push_fast_cfunc_refs(refs, &FAST_CSS_CSSTEXT_SET);
    crate::webidl::perf::perf_api::push_perf_fast_api_refs(refs);
}

#[cfg(test)]
mod tests {
    #[test]
    fn css_decl_fast_api_turbofan_15k_and_edge_cases() {
        let mut vm = diting_runtime::Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            crate::webidl::cssom::css_dom::install_css_names(scope, global);
            crate::webidl::cssom::css_dom::install_dataset_style(scope, global);
            super::super::install_css_style_decl(scope, global);
            let raw = super::super::create_decl_raw(scope, global, None).unwrap();
            let prox =
                crate::webidl::cssom::css_dom::wrap_style_proxy_direct(scope, global, raw).unwrap();
            let k_raw = v8::String::new(scope, "__rawStyle").unwrap();
            let k_prox = v8::String::new(scope, "__proxStyle").unwrap();
            let _ = global.set(scope, k_raw.into(), raw.into());
            let _ = global.set(scope, k_prox.into(), prox.into());
        });

        let res = vm
            .eval_string(
                r#"
            (() => {
                'use strict';
                const s = globalThis.__proxStyle;
                const r = globalThis.__rawStyle;

                // 1) 15,000-iteration TurboFan hot loop on setProperty (2-arg & 3-arg) and cssText
                function hotCssLoop(decl, n) {
                    for (let i = 0; i < n; i++) {
                        const px = (i & 63) + 'px';
                        decl.setProperty('width', px);
                        decl.setProperty('display', (i & 1) === 0 ? 'block' : 'none', '');
                        decl.setProperty('opacity', '0.5', 'important');
                        decl.transform = 'translateX(' + px + ')';
                        decl.cssText = 'width: ' + px + '; display: block;';
                    }
                }
                hotCssLoop(s, 15000);
                hotCssLoop(r, 15000);
                if (s.getPropertyValue('width') !== '23px' || s.getPropertyValue('display') !== 'block') {
                    throw new Error('post-loop s=' + s.cssText);
                }

                // 2) Priority, !important, invalid priority, empty/null removal, shorthands, var(), custom props
                s.cssText = '';
                if (s.cssText !== '' || s.length !== 0) throw new Error('clear failed: ' + s.cssText);

                s.setProperty('color', 'red', 'IMPORTANT');
                if (s.getPropertyValue('color') !== 'red' || s.getPropertyPriority('color') !== 'important') {
                    throw new Error('important failed');
                }
                s.setProperty('color', 'blue', 'bogus-prio'); // must ignore
                if (s.getPropertyValue('color') !== 'red') throw new Error('bogus prio mutated');
                s.setProperty('color', 'green !important'); // invalid in value arg
                if (s.getPropertyValue('color') !== 'red') throw new Error('value !important mutated');
                s.setProperty('color', '', 'bogus-prio'); // empty removes regardless of prio
                if (s.getPropertyValue('color') !== '') throw new Error('empty remove failed');

                s.setProperty('margin', '10px 20px');
                if (s.getPropertyValue('margin-top') !== '10px' || s.getPropertyValue('margin-right') !== '20px') {
                    throw new Error('shorthand expand failed: ' + s.cssText);
                }
                s.setProperty('margin', null);
                if (s.getPropertyValue('margin-top') !== '') throw new Error('null remove shorthand failed');

                s.setProperty('--café', '  42px  ');
                if (s.getPropertyValue('--café') !== '42px') throw new Error('latin1 custom prop failed');
                s.setProperty('--v', 'var(--x)');
                if (s.getPropertyValue('--v') !== 'var(--x)') throw new Error('var custom prop failed');

                // 3) Invalid receivers after TurboFan warmup (must throw TypeError, never crash)
                const sp = CSSStyleDeclaration.prototype.setProperty;
                const ctSet = Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype, 'cssText').set;
                const bads = [{}, null, undefined, 42, new Proxy(s, {})];
                for (let i = 0; i < 5000; i++) {
                    const b = bads[i % bads.length];
                    let t1 = false, t2 = false;
                    try { sp.call(b, 'width', '10px'); } catch (e) { t1 = e instanceof TypeError; }
                    try { ctSet.call(b, 'width: 10px'); } catch (e) { t2 = e instanceof TypeError; }
                    if (!t1 || !t2) throw new Error('bad receiver did not throw at ' + i);
                }
                // Arity check on setProperty (< 2 args falls back to slow path and throws TypeError)
                let arityThrew = false;
                try { s.setProperty('width'); } catch (e) { arityThrew = e instanceof TypeError; }
                if (!arityThrew) throw new Error('setProperty 1-arg must throw TypeError');

                return 'OK';
            })()
            "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
    }
}
