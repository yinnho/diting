//! Direct Rust post-scan reaction pipeline for native `Node` tree mutators.
//!
//! Consumes the bitmask (`k`) emitted by `ScanPayload::to_v8_object` so plain
//! leaf/subtree mutations short-circuit quiescent subsystems (Custom Elements,
//! iframes, named-access deltas, `<script>`/`<link>`/`<style>` prep, and
//! inactive CSS animation/transition tracking) without bouncing through V8
//! global function lookups.

#[path = "domcore_frag_fast.rs"]
pub(super) mod frag_fast;

use crate::webidl::core::v8_util::{
    as_arr, as_obj, istr, priv_call, priv_get_bool, prop_bool, prop_obj,
};
use v8::Local;

use super::domcore_node::{nid_val, sr_slot_arr};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

struct SmallStack<T: Copy> {
    inline: [T; 64],
    len: usize,
    overflow: Vec<T>,
}

impl<T: Copy> SmallStack<T> {
    #[inline(always)]
    fn with_one(first: T) -> Self {
        Self {
            inline: [first; 64],
            len: 1,
            overflow: Vec::new(),
        }
    }

    #[inline(always)]
    fn push(&mut self, v: T) {
        if self.len < 64 {
            self.inline[self.len] = v;
            self.len += 1;
        } else {
            self.overflow.push(v);
        }
    }

    #[inline(always)]
    fn pop(&mut self) -> Option<T> {
        if let Some(v) = self.overflow.pop() {
            Some(v)
        } else if self.len > 0 {
            self.len -= 1;
            Some(self.inline[self.len])
        } else {
            None
        }
    }
}

#[inline]
pub(crate) fn ce_ever_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, _, _| {
        if c.has_ce.get() {
            return true;
        }
        let obs = c.ce_observed.borrow();
        !obs.is_empty() && obs.values().any(|m| !m.is_empty())
    })
    .or_else(|| {
        crate::dom_core::with_dom_core_ref(scope, |c| {
            c.has_ce.get() || c.ce_observed.borrow().values().any(|m| !m.is_empty())
        })
    })
    .unwrap_or_else(|| priv_get_bool(scope, global, b"diting#g:ceEver"))
}

#[inline]
pub(super) fn has_iframe_docs_fast(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
) -> bool {
    crate::dom_wrapper::has_child_iframes(scope)
}

#[inline]
pub(crate) fn scan_bits_of(
    scope: &mut v8::PinScope<'_, '_>,
    sc: Local<'_, v8::Object>,
) -> Option<i32> {
    let kk = istr(scope, b"k");
    sc.get(scope, kk.into()).and_then(|v| v.int32_value(scope))
}

#[inline]
pub(crate) fn scan_has_bit(
    scope: &mut v8::PinScope<'_, '_>,
    scan_v: Local<'_, v8::Value>,
    mask: i32,
) -> bool {
    as_obj(scan_v)
        .and_then(|o| scan_bits_of(scope, o))
        .is_some_and(|b| (b & mask) != 0)
}

#[inline]
pub(crate) fn run_pre_script_exec_hooks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    node_o: Local<'_, v8::Object>,
    scan_v: Local<'_, v8::Value>,
) {
    if !scan_has_bit(scope, scan_v, 0x008) {
        return;
    }
    super::domcore_move_before::set_scan_els_flag(
        scope,
        global,
        scan_v,
        b"s",
        "_ditingNonParserScript",
        true,
    );
    if scan_has_bit(scope, scan_v, 0x10000) {
        crate::webidl::security::trusted_types_sinks::ext::pre_prepare_inserted_script_tt(
            scope, global, parent, node_o,
        );
    }
}

#[inline]
pub(crate) fn run_post_scan_csp_and_prefetch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node_v: Local<'_, v8::Value>,
    scan_v: Local<'_, v8::Value>,
) {
    let bits = as_obj(scan_v)
        .and_then(|o| scan_bits_of(scope, o))
        .unwrap_or(0);
    if (bits & 0x001) == 0 {
        return;
    }
    if (bits & 0x010) != 0 {
        if crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:scanPrefetchSubtree")
            .is_none()
        {
            crate::webidl::security::csp_report::ensure_ops_fetch_hooked(scope, global);
        }
        let _ = priv_call(scope, global, b"diting#g:scanPrefetchSubtree", &[node_v]);
    }
    if (bits & 0x10000) != 0 {
        let _ = priv_call(
            scope,
            global,
            b"diting#g:scanInsertedSubtreeForCsp",
            &[node_v],
        );
    }
}

pub(crate) fn sync_doc_base_uri(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some(doc_base) = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.is_string())
    {
        let base_s = doc_base.to_rust_string_lossy(scope);
        crate::document::sync_script_doc_base(scope, &base_s);
    }
}

/// Single pure-Rust pass over a DOM subtree checking whether it contains any
/// `<iframe>`/`<frame>` element or any custom-element candidate (hyphenated tag
/// name or `is` attribute). Returns `None` if `node_w` has no native `nid` or
/// is a `DocumentFragment`.
fn subtree_frame_and_ce_flags(
    scope: &mut v8::PinScope<'_, '_>,
    node_w: Local<'_, v8::Value>,
) -> Option<(bool, bool)> {
    let no = as_obj(node_w)?;
    let nid = crate::dom_wrapper::dom_node_nid(scope, no).filter(|&n| n >= 0)?;
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let has_shadow = rv.has_shadow_roots();
        let root = diting_dom::NodeId::new(nid as u32);
        let root_node = rv.get(root)?;
        if matches!(root_node.data, diting_dom::NodeData::DocumentFragment) {
            return None;
        }
        let check_el = |data: &diting_dom::NodeData, has_frame: &mut bool, has_ce: &mut bool| {
            if let diting_dom::NodeData::Element { name, attrs, .. } = data {
                let loc = name.local.as_str();
                if loc.eq_ignore_ascii_case("iframe") || loc.eq_ignore_ascii_case("frame") {
                    *has_frame = true;
                }
                if loc.contains('-') || attrs.iter().any(|a| a.name.local.as_str() == "is") {
                    *has_ce = true;
                }
            }
        };
        let mut has_frame = false;
        let mut has_ce = false;
        if root_node.first_child.is_none() && !(has_shadow && rv.shadow_root(root).is_some()) {
            check_el(&root_node.data, &mut has_frame, &mut has_ce);
            return Some((has_frame, has_ce));
        }
        let mut stack = SmallStack::with_one(root);
        let mut steps = 0usize;
        while let Some(id) = stack.pop() {
            steps += 1;
            if steps > 65_536 {
                return Some((true, true));
            }
            if let Some(node) = rv.get(id) {
                check_el(&node.data, &mut has_frame, &mut has_ce);
                if has_frame && has_ce {
                    return Some((true, true));
                }
                let mut c = node.first_child;
                while let Some(cid) = c {
                    if cid == id {
                        break;
                    }
                    stack.push(cid);
                    c = rv.get(cid).and_then(|n| n.next_sibling);
                }
            }
            if has_shadow && let Some(sr) = rv.shadow_root(id) {
                stack.push(sr);
            }
        }
        Some((has_frame, has_ce))
    })
    .flatten()
}

pub(crate) fn post_remove_scan_reactions_ex(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    node_w: Local<'_, v8::Value>,
    scan: Option<Local<'_, v8::Object>>,
    bits: i32,
    is_elem_known: bool,
) {
    let is_text_or_comment = !is_elem_known
        && as_obj(node_w)
            .and_then(crate::dom_wrapper::dom_node_brand_fast)
            .is_some_and(|b| {
                (b & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT))
                    != 0
            });
    let mut ce_ever_cached: Option<bool> = None;
    if let Some(sc) = scan {
        if !is_text_or_comment {
            let ce_active = (bits & 0x080) == 0
                && *ce_ever_cached.get_or_insert_with(|| ce_ever_fast(scope, global));
            let need_prune =
                if crate::webidl::iframe::iframe_context::has_registered_frames_fast(scope) {
                    let root_nid = as_obj(node_w)
                        .and_then(|no| {
                            crate::dom_wrapper::dom_node_nid_and_brand_fast(no)
                                .map(|(n, _)| n)
                                .or_else(|| crate::dom_wrapper::dom_node_nid(scope, no))
                        })
                        .filter(|&n| n >= 0);
                    crate::webidl::iframe::iframe_registry::any_registered_frame_in_removed_subtree(
                        scope, root_nid, None,
                    )
                } else {
                    false
                };
            if need_prune {
                crate::webidl::iframe::iframe_registry::prune_removed_frames_direct(
                    scope, global, sr_arr, sc,
                );
            }
            if (bits & 0x080) != 0 {
                let _ = call_global(
                    scope,
                    global,
                    "__disconnectCustomElementsIn",
                    &[node_w, sc.into()],
                );
            } else if ce_active
                && subtree_frame_and_ce_flags(scope, node_w).is_none_or(|(_, hc)| hc)
            {
                let nv: Local<v8::Value> = v8::null(scope).into();
                let _ = call_global(scope, global, "__disconnectCustomElementsIn", &[node_w, nv]);
            }
        }
        if (bits & 0x200) != 0 {
            let k_nd = istr(scope, b"nd");
            if let Some(nd) = sc.get(scope, k_nd.into()) {
                let _ = call_global(scope, global, "_namedDelta", &[nd]);
            }
        }
    } else if !is_text_or_comment
        && *ce_ever_cached.get_or_insert_with(|| ce_ever_fast(scope, global))
    {
        let nv: Local<v8::Value> = v8::null(scope).into();
        let _ = call_global(scope, global, "__disconnectCustomElementsIn", &[node_w, nv]);
    }
    if is_text_or_comment {
        return;
    }
    let anim_st = sr_arr.and_then(|a| a.get_index(scope, 4)).and_then(as_arr);
    if anim_st.is_none() || has_active_anims_or_transitions(scope, anim_st) {
        crate::webidl::anim::anim_lifecycle::cancel_anims_and_transitions_direct(
            scope,
            global,
            anim_st,
            node_w,
            scan,
            bits,
            is_elem_known,
        );
    }
    if *ce_ever_cached.get_or_insert_with(|| ce_ever_fast(scope, global)) {
        crate::webidl::window::face::sync_face_after_dom_mutation(scope, global, node_w);
    }
    if (bits & 0x8000) != 0
        && let Some(no) = as_obj(node_w)
    {
        super::dom_shims_events::on_details_inserted_subtree(scope, global, no, false);
    }
}

/// Pure-Rust check whether a native DOM subtree inserted inside a live iframe
/// contains any element requiring post-insert iframe scanning (`<iframe>`,
/// `<frame>`, `<script>`, `<link>`, `<style>`, `<object>`, `<embed>`, or a
/// shadow host). Returns `Some(false)` for plain elements/text inside or
/// outside an iframe, skipping JS `parentNode` walks AND `_scanSubtree` V8
/// allocations completely.
fn iframe_subtree_needs_insert_scan(
    scope: &mut v8::PinScope<'_, '_>,
    node_w: Local<'_, v8::Value>,
) -> Option<bool> {
    let no = as_obj(node_w)?;
    let nid = crate::dom_wrapper::dom_node_nid(scope, no).filter(|&n| n >= 0)?;
    if !crate::dom_wrapper::wrapper_is_in_live_iframe(scope, nid) {
        return Some(false);
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let has_shadow = rv.has_shadow_roots();
        let root = diting_dom::NodeId::new(nid as u32);
        let Some(root_node) = rv.get(root) else {
            return false;
        };
        // Fast leaf check (zero heap allocation for leaf elements / text nodes).
        if root_node.first_child.is_none() && !(has_shadow && rv.shadow_root(root).is_some()) {
            return root_node.as_element().is_some_and(|el| {
                matches!(
                    el.local.as_str(),
                    "iframe" | "frame" | "script" | "link" | "style" | "object" | "embed"
                ) || el.local.as_str().eq_ignore_ascii_case("iframe")
                    || el.local.as_str().eq_ignore_ascii_case("frame")
                    || el.local.as_str().eq_ignore_ascii_case("script")
                    || el.local.as_str().eq_ignore_ascii_case("link")
                    || el.local.as_str().eq_ignore_ascii_case("style")
                    || el.local.as_str().eq_ignore_ascii_case("object")
                    || el.local.as_str().eq_ignore_ascii_case("embed")
            });
        }
        let cap = rv.node_slot_count();
        let mut stack = vec![root];
        let mut steps = 0usize;
        while let Some(id) = stack.pop() {
            steps += 1;
            if steps > cap {
                return true;
            }
            let Some(node) = rv.get(id) else {
                continue;
            };
            if has_shadow && rv.shadow_root(id).is_some() {
                return true;
            }
            if let Some(el) = node.as_element() {
                let loc = el.local.as_str();
                if loc.eq_ignore_ascii_case("iframe")
                    || loc.eq_ignore_ascii_case("frame")
                    || loc.eq_ignore_ascii_case("script")
                    || loc.eq_ignore_ascii_case("link")
                    || loc.eq_ignore_ascii_case("style")
                    || loc.eq_ignore_ascii_case("object")
                    || loc.eq_ignore_ascii_case("embed")
                {
                    return true;
                }
            }
            let mut c = node.first_child;
            let mut cs = 0usize;
            while let Some(cid) = c {
                cs += 1;
                if cs > cap {
                    return true;
                }
                stack.push(cid);
                c = rv.get(cid).and_then(|n| n.next_sibling);
            }
        }
        false
    })
}

pub(crate) fn in_iframe_doc_root(
    scope: &mut v8::PinScope<'_, '_>,
    node_w: Local<'_, v8::Value>,
) -> bool {
    if let Some(no) = as_obj(node_w)
        && let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, no).filter(|&n| n >= 0)
        && crate::dom_wrapper::wrapper_is_in_live_iframe(scope, nid)
    {
        return true;
    }
    let mut cur = as_obj(node_w);
    for _ in 0..512 {
        let Some(n) = cur else { return false };
        if prop_bool(scope, n, "_isIframeDocRoot") {
            return true;
        }
        cur = get_prop(scope, n, "parentNode")
            .filter(|v| !v.is_null_or_undefined())
            .or_else(|| get_prop(scope, n, "host").filter(|v| !v.is_null_or_undefined()))
            .and_then(as_obj);
    }
    false
}

fn iframe_doc_host_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node_w: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur = as_obj(node_w);
    for _ in 0..512 {
        let n = cur?;
        if prop_bool(scope, n, "_isIframeDocRoot") {
            let d = prop_obj(scope, n, "_ownerDoc")?;
            if let Some(w) = prop_obj(scope, d, "_win") {
                return Some(w);
            }
            let ie = prop_obj(scope, d, "_iframeEl")?;
            if prop_obj(scope, ie, "_iframeDoc").is_some_and(|cur_d| cur_d.strict_equals(d.into()))
            {
                return prop_obj(scope, ie, "_iframeWin");
            }
            return None;
        }
        cur = get_prop(scope, n, "parentNode")
            .filter(|v| !v.is_null_or_undefined())
            .or_else(|| get_prop(scope, n, "host").filter(|v| !v.is_null_or_undefined()))
            .and_then(as_obj);
    }
    None
}

use crate::webidl::iframe::iframe_registry::frame_load_allowed as iframe_load_allowed;

pub(crate) fn register_iframes_in_host(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node_w: Local<'_, v8::Value>,
    scan_v: Local<'_, v8::Value>,
) {
    if has_iframe_docs_fast(scope, global) && in_iframe_doc_root(scope, node_w) {
        let Some(host_win) = iframe_doc_host_win(scope, node_w) else {
            return;
        };
        let Some(scan) = as_obj(scan_v) else {
            return;
        };
        let k_f = istr(scope, b"f");
        let Some(f_arr) = scan.get(scope, k_f.into()).and_then(as_arr) else {
            return;
        };
        if f_arr.length() == 0 {
            return;
        }
        let mut frames = Vec::with_capacity(f_arr.length() as usize);
        for i in 0..f_arr.length() {
            if let Some(nid_v) = f_arr.get_index(scope, i) {
                let nv = v8::Number::new(scope, nid_v.number_value(scope).unwrap_or(f64::NAN));
                if let Some(f) =
                    crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into())
                {
                    frames.push(f);
                }
            }
        }
        for f in frames {
            let _ = call_global(
                scope,
                global,
                "_registerIframe",
                &[f.into(), host_win.into()],
            );
            let sd_k = v8_str(scope, "srcdoc");
            if call_method(scope, f, "hasAttribute", &[sd_k.into()])
                .is_some_and(|v| v.boolean_value(scope))
            {
                let u = v8_str(scope, "about:srcdoc");
                let _ = priv_call(
                    scope,
                    global,
                    b"diting#g:loadIframeSrc",
                    &[f.into(), u.into()],
                );
                continue;
            }
            let src_k = v8_str(scope, "src");
            let s = call_method(scope, f, "getAttribute", &[src_k.into()])
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope));
            if let Some(src_s) = s.filter(|s| s != "about:blank") {
                if iframe_load_allowed(scope, global, f, &src_s) {
                    let sv = v8_str(scope, &src_s);
                    let _ = priv_call(
                        scope,
                        global,
                        b"diting#g:loadIframeSrc",
                        &[f.into(), sv.into()],
                    );
                }
            } else {
                let _ = call_global(scope, global, "__iframeBlankLoad", &[f.into()]);
            }
        }
        return;
    }
    let _ = call_global(scope, global, "_registerIframesIn", &[node_w, scan_v]);
}

fn prepare_iframe_inserted_scripts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sub: Local<'_, v8::Object>,
) {
    let k_s = istr(scope, b"s");
    let Some(s_arr) = sub.get(scope, k_s.into()).and_then(as_arr) else {
        return;
    };
    for i in 0..s_arr.length() {
        let Some(nv) = s_arr.get_index(scope, i) else {
            continue;
        };
        let n = nv.number_value(scope).unwrap_or(0.0);
        let num_v = v8::Number::new(scope, n);
        if let Some(script) =
            crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, num_v.into())
        {
            crate::webidl::iframe::iframe_scripts::prepare_iframe_dynamic_script(
                scope, global, script,
            );
        }
    }
}

pub(crate) fn handle_foreign_doc_ce_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    no: Local<'_, v8::Object>,
) {
    let Some(doc) = frag_fast::foreign_connected_doc_fast(scope, global, no) else {
        return;
    };
    if let Some(cer_obj) = get_prop(scope, doc, "_customElementRegistry").and_then(as_obj) {
        super::custom_elements::upgrade_or_connect_foreign_ce_subtree(scope, global, no, cer_obj);
    } else {
        crate::webidl::window::face::connect_upgraded_ces_in_foreign_doc(scope, global, no);
    }
}

pub(crate) fn post_insert_scan_reactions_ex(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    node_w: Local<'_, v8::Value>,
    scan_v: Local<'_, v8::Value>,
    is_elem_known: bool,
) {
    post_insert_scan_reactions_ex_opts(scope, global, sr_arr, node_w, scan_v, is_elem_known, true);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn post_insert_scan_reactions_ex_opts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    node_w: Local<'_, v8::Value>,
    scan_v: Local<'_, v8::Value>,
    is_elem_known: bool,
    run_details: bool,
) {
    if scan_v.is_int32() && scan_v.int32_value(scope) == Some(0) {
        if has_iframe_docs_fast(scope, global)
            && iframe_subtree_needs_insert_scan(scope, node_w)
                .unwrap_or_else(|| in_iframe_doc_root(scope, node_w))
            && let Some(no) = as_obj(node_w)
        {
            let nid = nid_val(scope, no);
            let k_f = istr(scope, b"f");
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(sub) =
                super::dom_tokens_life::run_scan_op(scope, global, 3, nid, undef, false, None)
                    .and_then(as_obj)
            {
                if sub
                    .get(scope, k_f.into())
                    .and_then(as_arr)
                    .is_some_and(|a| a.length() > 0)
                {
                    register_iframes_in_host(scope, global, node_w, sub.into());
                }
                let sub_bits = scan_bits_of(scope, sub).unwrap_or(0);
                if (sub_bits & 0x008) != 0 {
                    prepare_iframe_inserted_scripts(scope, global, sub);
                }
                if (sub_bits & 0x030) != 0 {
                    super::domhit_prep::prepare_inserted_subtree_direct(
                        scope,
                        global,
                        node_w,
                        sub,
                        (sub_bits & 0x030) | 0x001,
                        None,
                        is_elem_known,
                    );
                }
            }
        }
        if ce_ever_fast(scope, global)
            && subtree_frame_and_ce_flags(scope, node_w).is_none_or(|(_, hc)| hc)
            && let Some(no) = as_obj(node_w)
        {
            handle_foreign_doc_ce_insert(scope, global, no);
        }
        if priv_get_bool(scope, global, b"diting#g:shadowEver")
            && crate::dom_direct::with_dom_tree_ref(scope, |h| h.0.has_shadow_roots())
                .unwrap_or(true)
            && as_obj(node_w).is_some_and(|no| prop_bool(scope, no, "isConnected"))
        {
            super::domhit_prep::run_shadow_scripts_in_subtree(scope, global, node_w);
        }
        crate::webidl::window::face::sync_face_after_dom_mutation(scope, global, node_w);
        return;
    }
    let Some(sc) = as_obj(scan_v) else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        let _ = call_global(scope, global, "__prepareInsertedSubtree", &[node_w, nv]);
        return;
    };
    let Some(bits) = scan_bits_of(scope, sc) else {
        let k_s = istr(scope, b"s");
        if !sc.get(scope, k_s.into()).is_some_and(|v| v.is_array()) {
            let nv: Local<v8::Value> = v8::null(scope).into();
            let _ = call_global(scope, global, "__prepareInsertedSubtree", &[node_w, nv]);
            return;
        }
        let _ = call_global(
            scope,
            global,
            "__prepareInsertedSubtree",
            &[node_w, sc.into()],
        );
        return;
    };
    if (bits & 0x004) != 0 {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
    if (bits & 0x002) != 0 {
        let _ = call_global(scope, global, "__disconnectMovedElements", &[sc.into()]);
    }
    if (bits & 0x040) != 0 {
        register_iframes_in_host(scope, global, node_w, sc.into());
    } else if (bits & 0x001) == 0
        && has_iframe_docs_fast(scope, global)
        && iframe_subtree_needs_insert_scan(scope, node_w)
            .unwrap_or_else(|| in_iframe_doc_root(scope, node_w))
        && let Some(no) = as_obj(node_w)
    {
        let nid = nid_val(scope, no);
        let k_f = istr(scope, b"f");
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        if let Some(sub) =
            super::dom_tokens_life::run_scan_op(scope, global, 3, nid, undef, false, None)
                .and_then(as_obj)
        {
            if sub
                .get(scope, k_f.into())
                .and_then(as_arr)
                .is_some_and(|a| a.length() > 0)
            {
                register_iframes_in_host(scope, global, node_w, sub.into());
            }
            let sub_bits = scan_bits_of(scope, sub).unwrap_or(0);
            if (sub_bits & 0x008) != 0 {
                prepare_iframe_inserted_scripts(scope, global, sub);
            }
            if (sub_bits & 0x030) != 0 {
                super::domhit_prep::prepare_inserted_subtree_direct(
                    scope,
                    global,
                    node_w,
                    sub,
                    (sub_bits & 0x030) | 0x001,
                    None,
                    is_elem_known,
                );
            }
        }
    }
    if (bits & 0x200) != 0 {
        let k_nd = istr(scope, b"nd");
        if let Some(nd) = sc.get(scope, k_nd.into()) {
            let _ = call_global(scope, global, "_namedDelta", &[nd]);
        }
    }
    let anim_st = sr_arr.and_then(|a| a.get_index(scope, 4)).and_then(as_arr);
    super::domhit_prep::prepare_inserted_subtree_direct(
        scope,
        global,
        node_w,
        sc,
        bits,
        anim_st,
        is_elem_known,
    );
    if (bits & 0x001) == 0
        && ce_ever_fast(scope, global)
        && subtree_frame_and_ce_flags(scope, node_w).is_none_or(|(_, hc)| hc)
        && let Some(no) = as_obj(node_w)
    {
        handle_foreign_doc_ce_insert(scope, global, no);
    }
    crate::webidl::window::face::sync_face_after_dom_mutation(scope, global, node_w);
    if run_details
        && (bits & 0x8000) != 0
        && let Some(no) = as_obj(node_w)
    {
        super::dom_shims_events::on_details_inserted_subtree(scope, global, no, false);
    }
}

pub(crate) fn post_insert_scan_reactions(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node_w: Local<'_, v8::Value>,
    scan_v: Local<'_, v8::Value>,
) {
    let sr_arr = sr_slot_arr(scope, global);
    post_insert_scan_reactions_ex(scope, global, sr_arr, node_w, scan_v, false);
}

#[inline]
fn has_active_anims_or_transitions(
    scope: &mut v8::PinScope<'_, '_>,
    anim_st: Option<Local<'_, v8::Array>>,
) -> bool {
    anim_st.is_some_and(|st| {
        crate::webidl::anim::anim_lifecycle::st_map(
            scope,
            st,
            crate::webidl::anim::anim_lifecycle::ST_ANIM_TRACKED,
        )
        .is_some_and(|m| m.size() > 0)
            || crate::webidl::anim::anim_lifecycle::st_map(
                scope,
                st,
                crate::webidl::anim::anim_lifecycle::ST_TRANS_TRACKED,
            )
            .is_some_and(|m| m.size() > 0)
    })
}

/// Pure-Rust single-`DomReadView` probe checking whether a removed subtree
/// contains any `<input form=...>` element (skipping JS `querySelectorAll`
/// `"input[type=radio][form]"` on 99.99% of `removeChild` calls).
#[inline]
fn subtree_has_radio_form_input(scope: &mut v8::PinScope<'_, '_>, cnid: i32) -> bool {
    if cnid < 0 {
        return true;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let root = diting_dom::NodeId::new(cnid as u32);
        let Some(rn) = rv.get(root) else {
            return false;
        };
        if let diting_dom::NodeData::Element { name, attrs, .. } = &rn.data
            && str::eq_ignore_ascii_case(&name.local, "input")
            && attrs
                .iter()
                .any(|a| str::eq_ignore_ascii_case(&a.name.local, "form"))
        {
            return true;
        }
        if rn.first_child.is_none() {
            return false;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if let Some(n) = rv.get(id) {
                let mut ch = n.first_child;
                while let Some(cid) = ch {
                    if let Some(cn) = rv.get(cid) {
                        if let diting_dom::NodeData::Element { name, attrs, .. } = &cn.data {
                            if str::eq_ignore_ascii_case(&name.local, "input")
                                && attrs
                                    .iter()
                                    .any(|a| str::eq_ignore_ascii_case(&a.name.local, "form"))
                            {
                                return true;
                            }
                            if cn.first_child.is_some() {
                                stack.push(cid);
                            }
                        }
                        ch = cn.next_sibling;
                    } else {
                        break;
                    }
                }
            }
        }
        false
    })
    .unwrap_or(true)
}

#[inline]
fn subtree_has_frame_or_ce_by_nid(scope: &mut v8::PinScope<'_, '_>, nid: i32) -> (bool, bool) {
    if nid < 0 {
        return (true, true);
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let has_shadow = rv.has_shadow_roots();
        let root = diting_dom::NodeId::new(nid as u32);
        let Some(root_node) = rv.get(root) else {
            return (false, false);
        };
        let check_el = |data: &diting_dom::NodeData, hf: &mut bool, hc: &mut bool| {
            if let diting_dom::NodeData::Element { name, attrs, .. } = data {
                let loc = name.local.as_str();
                if loc.eq_ignore_ascii_case("iframe") || loc.eq_ignore_ascii_case("frame") {
                    *hf = true;
                }
                if loc.contains('-') || attrs.iter().any(|a| a.name.local.as_str() == "is") {
                    *hc = true;
                }
            }
        };
        let mut hf = false;
        let mut hc = false;
        if root_node.first_child.is_none() && !(has_shadow && rv.shadow_root(root).is_some()) {
            check_el(&root_node.data, &mut hf, &mut hc);
            return (hf, hc);
        }
        let mut stack = SmallStack::with_one(root);
        let mut steps = 0usize;
        while let Some(id) = stack.pop() {
            steps += 1;
            if steps > 65_536 {
                return (true, true);
            }
            if let Some(node) = rv.get(id) {
                check_el(&node.data, &mut hf, &mut hc);
                if hf && hc {
                    return (true, true);
                }
                let mut c = node.first_child;
                while let Some(cid) = c {
                    if cid == id {
                        break;
                    }
                    stack.push(cid);
                    c = rv.get(cid).and_then(|n| n.next_sibling);
                }
            }
            if has_shadow && let Some(sr) = rv.shadow_root(id) {
                stack.push(sr);
            }
        }
        (hf, hc)
    })
    .unwrap_or((true, true))
}

/// Pure-Rust classification for non-connected single-node inserts inside
/// iframes (`finish_single_insert_native`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IframeInsertClass {
    /// Zero special iframe elements and zero custom-element candidates.
    Plain,
    /// Zero special iframe elements (even inside shadow roots), only CE hooks.
    CeOnly,
    /// Contains `iframe|frame|script|link|style|object|embed` or exceeded cap.
    NeedsFullScan,
}

#[inline(always)]
fn is_iframe_special_tag(loc: &str) -> bool {
    (4..=6).contains(&loc.len())
        && (loc.eq_ignore_ascii_case("iframe")
            || loc.eq_ignore_ascii_case("frame")
            || loc.eq_ignore_ascii_case("script")
            || loc.eq_ignore_ascii_case("link")
            || loc.eq_ignore_ascii_case("style")
            || loc.eq_ignore_ascii_case("object")
            || loc.eq_ignore_ascii_case("embed"))
}

/// Zero-allocation single-pass classification for non-connected single-node
/// inserts inside iframes, optionally also reporting whether the light
/// non-`<template>` subtree contains any HTML Document named-item candidate
/// (`<embed|form|iframe|img|object>` with non-empty `name`/`id`).
///
/// Using an inline 64-slot stack avoids `mi_malloc_aligned` on virtually all
/// DOM subtrees and fuses `classify_iframe_insert` + `subtree_has_doc_named_candidate`
/// into one `DomReadView` walk.
#[cfg_attr(not(debug_assertions), inline(always))]
pub(crate) fn classify_iframe_insert_and_named_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cnid: i32,
    cbrand: i32,
    check_named: bool,
) -> (IframeInsertClass, bool) {
    if cnid < 0 {
        return (IframeInsertClass::NeedsFullScan, check_named);
    }
    if (cbrand & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT)) != 0
    {
        return (IframeInsertClass::Plain, false);
    }
    let check_frames = crate::dom_wrapper::has_child_iframes(scope);
    let check_ce = ce_ever_fast(scope, global);
    if !check_frames && !check_ce && !check_named {
        return (IframeInsertClass::Plain, false);
    }
    let check_is = check_ce && super::custom_elements_core::ce_extends_ever(scope, global);
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let has_shadow = rv.has_shadow_roots();
        let root = diting_dom::NodeId::new(cnid as u32);
        let Some(rn) = rv.get(root) else {
            return (IframeInsertClass::Plain, false);
        };
        let mut saw_ce = false;
        let mut saw_named = false;
        let check_node = |node: &diting_dom::tree::Node,
                          in_light_non_tpl: bool,
                          saw_ce: &mut bool,
                          saw_named: &mut bool|
         -> (bool, bool) {
            let mut is_html_tpl = false;
            if let diting_dom::NodeData::Element { name, attrs, .. } = &node.data {
                let loc = name.local.as_str();
                if check_frames && is_iframe_special_tag(loc) {
                    return (true, false);
                }
                if check_ce
                    && (loc.as_bytes().contains(&b'-')
                        || (check_is && attrs.iter().any(|a| a.name.local.as_str() == "is")))
                {
                    *saw_ce = true;
                }
                if in_light_non_tpl {
                    if check_named
                        && !*saw_named
                        && super::named_access::dom_node_is_doc_named_candidate(node, false)
                            .is_some()
                    {
                        *saw_named = true;
                    }
                    if loc == "template" && name.ns == diting_dom::diting_html5ever::ns!(html) {
                        is_html_tpl = true;
                    }
                }
            }
            (false, is_html_tpl)
        };
        if rn.first_child.is_none() && !(has_shadow && rv.shadow_root(root).is_some()) {
            let (needs_full, _) = check_node(rn, check_named, &mut saw_ce, &mut saw_named);
            if needs_full {
                return (IframeInsertClass::NeedsFullScan, check_named);
            }
            return (
                if saw_ce {
                    IframeInsertClass::CeOnly
                } else {
                    IframeInsertClass::Plain
                },
                saw_named,
            );
        }
        let cap = rv.node_slot_count().min(65_536);
        let mut stack = SmallStack::with_one((root, check_named));
        let mut steps = 0usize;
        while let Some((id, in_light_non_tpl)) = stack.pop() {
            steps += 1;
            if steps > cap {
                return (IframeInsertClass::NeedsFullScan, check_named);
            }
            if let Some(node) = rv.get(id) {
                let (needs_full, is_html_tpl) =
                    check_node(node, in_light_non_tpl, &mut saw_ce, &mut saw_named);
                if needs_full {
                    return (IframeInsertClass::NeedsFullScan, check_named);
                }
                let child_in_light = in_light_non_tpl && !is_html_tpl;
                let mut ch = node.first_child;
                while let Some(cid) = ch {
                    if cid == id {
                        break;
                    }
                    stack.push((cid, child_in_light));
                    ch = rv.get(cid).and_then(|n| n.next_sibling);
                }
            }
            if has_shadow && let Some(sr) = rv.shadow_root(id) {
                stack.push((sr, false));
            }
        }
        (
            if saw_ce {
                IframeInsertClass::CeOnly
            } else {
                IframeInsertClass::Plain
            },
            saw_named,
        )
    })
    .unwrap_or((IframeInsertClass::NeedsFullScan, check_named))
}

/// Fast pure-Rust classification for non-connected single-node inserts inside
/// iframes (`finish_single_insert_native`), traversing light children and
/// shadow roots in a single `DomReadView` pass so plain and CE-only subtrees
/// skip `encode_dom_scan_payload` and `post_insert_scan_reactions_ex`.
pub(crate) fn classify_iframe_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    c: Local<'_, v8::Object>,
) -> IframeInsertClass {
    // fast-path: falls back to proxy-aware `dom_node_nid_and_brand` on proxies/2-field wrappers.
    let Some((cnid, cbrand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(c)
        .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, c))
    else {
        return IframeInsertClass::NeedsFullScan;
    };
    classify_iframe_insert_and_named_nid(scope, global, cnid, cbrand, false).0
}

/// True iff at least one live `Range` is registered in `sr_arr[6]`.
/// Unlike `selection_text::has_live_ranges`, this ignores `diting#g:focused`
/// and pointer capture, so inserting detached nodes or appending fragments
/// stays on fast paths even when an `<input>` is focused.
#[inline]
pub(crate) fn has_live_range_entries(
    scope: &mut v8::PinScope<'_, '_>,
    sr_arr: Option<Local<'_, v8::Array>>,
) -> bool {
    sr_arr
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(crate::webidl::core::v8_util::as_map)
        .is_some_and(|m| m.size() > 0)
}

/// True iff removing/reparenting `c_nid` actually needs `adjust_ranges_for_pre_remove`:
/// live `Range`s exist, `diting#g:focused` lies inside `c_nid`'s shadow-including
/// subtree (checked in pure Rust via upward parent/shadow-host hops), or pointer
/// captures are active.
#[inline]
pub(crate) fn needs_pre_remove_for_child_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    c_nid: i32,
) -> bool {
    if has_live_range_entries(scope, sr_arr) {
        return true;
    }
    if let Some(focused) =
        crate::webidl::core::v8_util::priv_get_obj(scope, global, b"diting#g:focused")
    {
        let Some(fnid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(focused)
            .map(|(n, _)| n)
            .or_else(|| crate::dom_wrapper::dom_node_nid(scope, focused))
            .filter(|&n| n >= 0)
        else {
            return true;
        };
        let in_sub = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            let target = diting_dom::NodeId::new(c_nid as u32);
            let mut cur = diting_dom::NodeId::new(fnid as u32);
            let has_shadow = rv.has_shadow_roots();
            for _ in 0..4096 {
                if cur == target {
                    return true;
                }
                let next = rv
                    .get(cur)
                    .and_then(|n| n.parent)
                    .or_else(|| has_shadow.then(|| rv.shadow_host(cur)).flatten());
                match next {
                    Some(p) if p != cur => cur = p,
                    _ => return false,
                }
            }
            true
        })
        .unwrap_or(true);
        if in_sub {
            return true;
        }
    }
    super::events_handlers::has_active_pointer_captures(scope, global)
}

#[inline]
pub(crate) fn maybe_on_dialog_removed_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let has_fs = crate::dom_wrapper::cached_main_doc_fast(scope).is_none_or(|d| {
        crate::webidl::core::v8_util::priv_get(scope, d, b"diting#d:fullscreenEl")
            .is_some_and(|v| v.is_object())
    });
    if has_fs
        || (crate::webidl::html::html_dialog::has_any_open_closeable_or_modal_ever()
            && (crate::webidl::core::v8_util::priv_get_arr(
                scope,
                global,
                b"diting#g:openCloseables",
            )
            .is_some_and(|a| a.length() > 0)
                || crate::webidl::core::v8_util::priv_get_arr(
                    scope,
                    global,
                    b"diting#g:modalDialogs",
                )
                .is_some_and(|a| a.length() > 0)))
    {
        crate::webidl::html::html_dialog::on_dialog_removed_subtree(scope, global);
    }
}

/// Fast-path cross-document check before reparenting: uses pure-Rust
/// shadow-including root resolution so same-iframe Shadow DOM moves never
/// bounce through JS `ownerDocument` getters.
pub(crate) fn note_cross_doc_move_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
) {
    let fstate = crate::dom_wrapper::cached_realm_doc_flags(scope);
    if matches!(fstate, Some((0, _))) {
        return;
    }
    if fstate.is_none()
        && !priv_get_bool(scope, global, b"diting#g:hasForeignDoc")
        && !has_iframe_docs_fast(scope, global)
    {
        return;
    }
    let Some(dest_doc) = frag_fast::resolve_owning_doc_fast(scope, global, parent) else {
        return;
    };
    let Some(old_doc) = frag_fast::resolve_owning_doc_fast(scope, global, child) else {
        return;
    };
    if !old_doc.strict_equals(dest_doc.into()) {
        crate::webidl::iframe::iframe_scripts::mark_subtree_moved_between_docs(
            scope, global, child, old_doc, dest_doc,
        );
    }
}

/// Pure-Rust post-removal reactions for `Node.prototype.textContent = ...` slow
/// path, avoiding V8 `DomScanPayload` and wrapper allocations on doomed nodes
/// when no frames, custom elements, named deltas, or active animations exist.
pub(crate) fn finish_text_content_remove_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    cid: i32,
    payload: &crate::layout_host::DomScanPayload,
) {
    let bits = payload.bits();
    if (bits & !0x400) == 0 {
        let anim_st = sr_arr.and_then(|a| a.get_index(scope, 4)).and_then(as_arr);
        let need_anim = has_active_anims_or_transitions(scope, anim_st);
        let has_frame = !payload.e.is_empty()
            && crate::webidl::iframe::iframe_registry::any_registered_frame_in_removed_subtree(
                scope,
                Some(cid),
                Some(&payload.e),
            );
        if !need_anim && !has_frame {
            let need_ce = ce_ever_fast(scope, global);
            let has_ce = if need_ce
                && !payload.e.is_empty()
                && super::custom_elements_core::ce_extends_ever(scope, global)
            {
                subtree_has_frame_or_ce_by_nid(scope, cid).1
            } else {
                false
            };
            if !has_ce {
                return;
            }
        }
    }
    let scan_v = super::dom_tokens_life::encode_dom_scan_payload(scope, payload, 2);
    if let Ok(sc) = Local::<v8::Object>::try_from(scan_v) {
        let w = super::dom_wrap_sel::wrap_nid_fast(scope, global, cid);
        post_remove_scan_reactions_ex(scope, global, sr_arr, w, Some(sc), bits, false);
    }
}

/// Build a minimal null-prototype `{ e: [nid, ...] }` scan object on demand
/// ONLY when removing a registered frame or canceling active animations/transitions.
fn build_minimal_e_scan<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    e_nids: &[i32],
) -> Local<'s, v8::Object> {
    let arr = v8::Array::new(scope, e_nids.len() as i32);
    for (i, &nid) in e_nids.iter().enumerate() {
        let nv: Local<v8::Value> = v8::Integer::new(scope, nid).into();
        arr.set_index(scope, i as u32, nv);
    }
    let null_p: Local<v8::Value> = v8::null(scope).into();
    let names: [Local<v8::Name>; 1] = [istr(scope, b"e").into()];
    let vals: [Local<v8::Value>; 1] = [arr.into()];
    v8::Object::with_prototype_and_properties(scope, null_p, &names, &vals)
}

/// Unified pure-Rust post-removal pipeline for `Node.prototype.removeChild`:
/// handles ALL removal bits (`mo`, `ce`, `nd`, `select_parent`, `has_base`,
/// `has_dialog`, `has_link`, `has_details`) directly without ever calling
/// `encode_dom_scan_payload`, avoids `post_remove_scan_reactions_ex` overhead,
/// and short-circuits quiescent frames, custom elements, FACE, animations,
/// dialogs, textareas, and radio scans.
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_remove_child_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    this_kind: u8,
    this_tag_id: u8,
    c: Local<'_, v8::Object>,
    c_nid: i32,
    c_brand: i32,
    c_is_elem: bool,
    payload: &crate::layout_host::DomScanPayload,
) {
    let c_v: Local<v8::Value> = c.into();
    let bits = payload.bits();
    if (bits & 0x004) != 0 {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
    let has_frame = !payload.e.is_empty()
        && crate::webidl::iframe::iframe_registry::any_registered_frame_in_removed_subtree(
            scope,
            Some(c_nid),
            Some(&payload.e),
        );
    let anim_st = if c_is_elem {
        sr_arr.and_then(|a| a.get_index(scope, 4)).and_then(as_arr)
    } else {
        None
    };
    let need_anim = c_is_elem && has_active_anims_or_transitions(scope, anim_st);
    let min_e_scan = if need_anim && (bits & 0x400) != 0 {
        Some(build_minimal_e_scan(scope, &payload.e))
    } else {
        None
    };
    if has_frame {
        crate::webidl::iframe::iframe_registry::prune_removed_frames_nids(
            scope,
            global,
            sr_arr,
            Some(c_nid),
            &payload.e,
        );
    }
    let has_ce_bits = (bits & 0x080) != 0;
    let ce_ever = if c_is_elem || has_ce_bits {
        ce_ever_fast(scope, global)
    } else {
        false
    };
    if has_ce_bits {
        for &(nid_i, _) in &payload.ce {
            if nid_i >= 0 {
                super::custom_elements_core::fire_disconnected_nid(scope, global, nid_i);
            }
        }
    } else if ce_ever
        && !payload.e.is_empty()
        && super::custom_elements_core::ce_extends_ever(scope, global)
    {
        let _ = super::custom_elements::disconnect_custom_elements_in_nid(scope, global, c_nid);
    }
    if !payload.nd.is_empty() {
        let nd_arr = v8::Array::new(scope, payload.nd.len() as i32);
        for (i, name) in payload.nd.iter().enumerate() {
            let s = v8_str(scope, name);
            nd_arr.set_index(scope, i as u32, s.into());
        }
        let _ = call_global(scope, global, "_namedDelta", &[nd_arr.into()]);
    }
    if need_anim {
        crate::webidl::anim::anim_lifecycle::cancel_anims_and_transitions_direct(
            scope, global, anim_st, c_v, min_e_scan, bits, c_is_elem,
        );
    }
    if c_is_elem && ce_ever {
        crate::webidl::window::face::sync_face_after_dom_mutation(scope, global, c_v);
    }
    if (bits & 0x8000) != 0 {
        super::dom_shims_events::on_details_inserted_subtree(scope, global, c, false);
    }
    if this_tag_id == 0 || this_tag_id == 15 {
        crate::webidl::html::html_input_sanitize::clamp_nondirty_textarea_selection(
            scope, this, false,
        );
    }
    let c_tag_id = if c_brand != 0 {
        crate::dom_wrapper::dom_brand_tag_id(c_brand)
    } else {
        0
    };
    let skip_radio_walk =
        payload.e.len() <= 1 && c_tag_id != 0 && c_tag_id != crate::dom_wrapper::HTML_TAG_INPUT;
    if c_is_elem && !skip_radio_walk && subtree_has_radio_form_input(scope, c_nid) {
        crate::webidl::html::forms_act::enforce_radio_group_on_subtree_remove(scope, c);
    }
    if c_is_elem {
        maybe_on_dialog_removed_subtree(scope, global);
    }
    if (bits & 0x800) != 0 {
        crate::webidl::html::html_controls_sel::maybe_ask_select_reset(scope, global, this, None);
    }
    if (bits & 0x1000) != 0 {
        sync_doc_base_uri(scope, global);
    }
    if (bits & 0x2000) != 0 {
        crate::webidl::cssom::css_state::clear_modal_if_dialog(scope, global, c);
    }
    if (bits & 0x4000) != 0 {
        crate::webidl::cssom::css_state::on_link_removed(scope, global, c);
    }
    if c_is_elem
        && (c_tag_id == crate::dom_wrapper::HTML_TAG_STYLE
            || (c_tag_id == 0
                && super::domcore_node::elem_special_kind(scope, global, sr_arr, c)
                    == super::domcore_node::ELEM_KIND_STYLE))
    {
        crate::webidl::cssom::cssom_sheets::detach_style_sheet_obj(scope, global, c);
    }
    if this_kind == super::domcore_node::ELEM_KIND_STYLE {
        crate::webidl::cssom::cssom_sheets::detach_style_sheet_obj(scope, global, this);
    }
    if !matches!(
        crate::dom_wrapper::cached_realm_doc_flags(scope),
        Some((0, _))
    ) {
        super::named_access::sync_node_non_main_doc_for_children(scope, this, &[c]);
    }
}

/// Bulk-append all plain children of a native `DocumentFragment` (`cnid`) into
/// a native `Element` or `DocumentFragment` (`pnid`) in one Rust pass,
/// supporting both main-document (`FOREIGN_DOC_NONE`) and same-iframe
/// (`FOREIGN_DOC_DETACHED`) trees.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_append_fragment_bulk_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    pnid: i32,
    pbrand: i32,
    cnid: i32,
    cbrand: i32,
) -> bool {
    use crate::dom_wrapper::{
        DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT, drain_pending_gc,
        wrapper_promote_nids,
    };
    if pnid < 0 || cnid < 0 {
        return false;
    }
    if (pbrand & (DOM_BRAND_ELEMENT | DOM_BRAND_FRAGMENT)) == 0
        || (cbrand & DOM_BRAND_FRAGMENT) == 0
        || (cbrand & DOM_BRAND_SHADOW_ROOT) != 0
    {
        return false;
    }
    let fstate = super::domcore_node::foreign_doc_state(scope, global);
    if !matches!(
        fstate,
        Some(super::domcore_node::FOREIGN_DOC_NONE | super::domcore_node::FOREIGN_DOC_DETACHED)
    ) || has_live_range_entries(scope, sr_arr)
    {
        return false;
    }
    let foreign_kids = if fstate == Some(super::domcore_node::FOREIGN_DOC_DETACHED) {
        let Some(k) = fragment_bulk_same_doc_kids(scope, global, this, cnid) else {
            return false;
        };
        Some(k)
    } else {
        None
    };
    let Some(res) = crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
        c.append_fragment_bulk(dom, h, pnid, cnid)
    })
    .flatten() else {
        return false;
    };
    if !res.moved_any {
        return true;
    }
    let in_iframe = !res.conn
        && foreign_kids.is_some()
        && crate::dom_wrapper::wrapper_is_in_live_iframe(scope, pnid);
    if !res.promote_nids.is_empty() {
        wrapper_promote_nids(scope, &res.promote_nids, None);
    } else if in_iframe && let Some(ref kids) = foreign_kids {
        crate::dom_wrapper::wrapper_promote_subtrees(scope, kids);
    }
    if !res.nd.is_empty() {
        let arr = v8::Array::new(scope, res.nd.len() as i32);
        for (i, name) in res.nd.iter().enumerate() {
            let s = v8_str(scope, name);
            arr.set_index(scope, i as u32, s.into());
        }
        let _ = call_global(scope, global, "_namedDelta", &[arr.into()]);
    }
    if res.conn || in_iframe {
        let anim_st = sr_arr.and_then(|a| a.get_index(scope, 4)).and_then(as_arr);
        crate::webidl::anim::anim_lifecycle::schedule_anim_insert_direct(
            scope,
            global,
            anim_st,
            this.into(),
            (pbrand & DOM_BRAND_ELEMENT) != 0,
        );
    }
    crate::webidl::window::face::sync_face_after_dom_mutation(scope, global, this.into());
    drain_pending_gc(scope);
    true
}

fn fragment_bulk_same_doc_kids(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    frag_nid: i32,
) -> Option<Vec<i32>> {
    let dest_doc = crate::webidl::iframe::iframe_scripts::node_owning_doc(scope, global, this)?;
    let kids = crate::dom_direct::with_dom_tree_ref(scope, |h| h.child_nids(frag_nid))?;
    for &kid in &kids {
        if let Some(w) = crate::dom_wrapper::wrapper_get_fast(scope, kid)
            && let Some(od) = crate::webidl::core::v8_util::owner_doc_get(scope, w.into())
            && !od.strict_equals(dest_doc.into())
        {
            return None;
        }
    }
    Some(kids)
}
