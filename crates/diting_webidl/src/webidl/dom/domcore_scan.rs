//! Direct Rust post-scan reaction pipeline for native `Node` tree mutators.
//!
//! Consumes the bitmask (`k`) emitted by `ScanPayload::to_v8_object` so plain
//! leaf/subtree mutations short-circuit quiescent subsystems (Custom Elements,
//! iframes, named-access deltas, `<script>`/`<link>`/`<style>` prep, and
//! inactive CSS animation/transition tracking) without bouncing through V8
//! global function lookups.

use crate::webidl::core::v8_util::{
    as_arr, as_obj, istr, priv_call, priv_get_bool, priv_get_i32, prop_bool, prop_obj,
};
use v8::Local;

use super::domcore_node::{nid_val, sr_slot_arr};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

#[inline]
pub(crate) fn ce_ever_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    crate::dom_core::with_dom_core_ref(scope, |c| {
        c.ce_observed.borrow().values().any(|m| !m.is_empty()) || !c.ce_state.borrow().is_empty()
    })
    .unwrap_or_else(|| priv_get_bool(scope, global, b"diting#g:ceEver"))
}

#[inline]
fn has_iframe_docs_fast(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    priv_get_i32(scope, global, b"diting#g:iframeDocCount").unwrap_or(0) > 0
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

pub(crate) fn post_remove_scan_reactions_ex(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    node_w: Local<'_, v8::Value>,
    scan: Option<Local<'_, v8::Object>>,
    bits: i32,
    is_elem_known: bool,
) {
    if let Some(sc) = scan {
        let has_frames = sr_arr
            .and_then(|a| a.get_index(scope, 5))
            .and_then(as_arr)
            .map(|ir| {
                crate::webidl::iframe::iframe_registry::has_registered_frames_in_state(scope, ir)
            })
            .unwrap_or_else(|| {
                let lk = istr(scope, b"length");
                global
                    .get(scope, lk.into())
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0)
                    > 0
            })
            || has_iframe_docs_fast(scope, global);
        if has_frames {
            let _ = priv_call(scope, global, b"diting#g:pruneRemovedFrames", &[sc.into()]);
        }
        if (bits & 0x080) != 0 {
            let _ = call_global(
                scope,
                global,
                "__disconnectCustomElementsIn",
                &[node_w, sc.into()],
            );
        } else if ce_ever_fast(scope, global) {
            let nv: Local<v8::Value> = v8::null(scope).into();
            let _ = call_global(scope, global, "__disconnectCustomElementsIn", &[node_w, nv]);
        }
        if (bits & 0x200) != 0 {
            let k_nd = istr(scope, b"nd");
            if let Some(nd) = sc.get(scope, k_nd.into()) {
                let _ = call_global(scope, global, "_namedDelta", &[nd]);
            }
        }
    } else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        let _ = call_global(scope, global, "__disconnectCustomElementsIn", &[node_w, nv]);
    }
    let anim_st = sr_arr.and_then(|a| a.get_index(scope, 4)).and_then(as_arr);
    crate::webidl::anim::anim_lifecycle::cancel_anims_and_transitions_direct(
        scope,
        global,
        anim_st,
        node_w,
        scan,
        bits,
        is_elem_known,
    );
    crate::webidl::window::face::sync_face_after_dom_mutation(scope, global, node_w);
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
    crate::dom_direct::with_dom_tree_ref(scope, |h| {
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

fn handle_foreign_doc_ce_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    no: Local<'_, v8::Object>,
) {
    let Some(doc) = crate::webidl::window::face::foreign_connected_doc(scope, global, no) else {
        return;
    };
    if get_prop(scope, doc, "_customElementRegistry").is_some_and(|v| v.is_object() && !v.is_null())
    {
        let bt = v8::Boolean::new(scope, true);
        let _ = call_global(
            scope,
            global,
            "__upgradeCustomElementsIn",
            &[no.into(), bt.into()],
        );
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
