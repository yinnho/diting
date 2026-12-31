//! WHATWG HTML `<selectedcontent>` (`HTMLSelectedContentElement`) mirroring,
//! cloning (omitting `<script>`, `<frame>`, `<iframe>`, `<embed>`, `<object>`),
//! post-connection ordering, and deduplicated microtask update queue.

mod fast;
pub(crate) use fast::{
    mirror_selection_direct, mirror_selection_direct_nid, mirror_selection_direct_opt,
    option_set_selected_fast, option_value_rv, select_get_selected_index_fast,
    select_get_value_fast, select_set_selected_index_fast, select_set_value_fast,
    text_entry_value_utf16_len_fast,
};

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use v8::{self, Local};

use crate::webidl::core::v8_util::{
    as_obj, idx_obj, priv_get, priv_set, prop_bool, prop_i32, prop_obj, prop_str_lossy, prop_u32,
    set_prop_bool, set_prop_str, webidl_cb,
};
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};

use super::html_controls_sel::{
    bump_select_epoch, collect_select_options_walk, eval_select_options,
    eval_select_selected_options, option_raw_selected, select_ask_for_reset_no_sc,
};

static SELECTEDCONTENT_EVER_SEEN: AtomicBool = AtomicBool::new(false);

#[inline(always)]
pub(crate) fn note_selectedcontent_seen() {
    if !SELECTEDCONTENT_EVER_SEEN.load(Ordering::Relaxed) {
        SELECTEDCONTENT_EVER_SEEN.store(true, Ordering::Relaxed);
    }
}

#[inline(always)]
pub(crate) fn has_any_selectedcontent_ever() -> bool {
    SELECTEDCONTENT_EVER_SEEN.load(Ordering::Relaxed)
}

type SelectScCacheEntry = ((u64, u64, i32), bool);

#[derive(Default)]
struct SelectHasScCache {
    next: usize,
    entries: [Option<SelectScCacheEntry>; 4],
}

thread_local! {
    static SELECT_HAS_SC_CACHE: RefCell<SelectHasScCache> =
        RefCell::new(SelectHasScCache::default());
}

fn select_has_sc_fast(
    scope: &mut v8::PinScope<'_, '_>,
    raw_sel: Local<'_, v8::Object>,
) -> Option<bool> {
    let nid = crate::dom_wrapper::dom_node_nid_unwrapped(scope, raw_sel).filter(|&n| n >= 0)?;
    let key = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        (h.0.tree_id(), h.0.structure_epoch(), nid)
    })?;
    if let Some(hit) = SELECT_HAS_SC_CACHE.with(|c| {
        c.borrow()
            .entries
            .iter()
            .flatten()
            .find(|&&(k, _)| k == key)
            .map(|&(_, v)| v)
    }) {
        return Some(hit);
    }
    let has_sc = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let root = diting_dom::NodeId::new(nid as u32);
        let Some(first) = rv.get(root).and_then(|n| n.first_child) else {
            return false;
        };
        let mut stack = vec![first];
        let mut visited = 0usize;
        while let Some(cur) = stack.pop() {
            visited += 1;
            if visited > 50_000 {
                return true;
            }
            let Some(node) = rv.get(cur) else { continue };
            if let Some(next_sib) = node.next_sibling {
                stack.push(next_sib);
            }
            if let diting_dom::NodeData::Element { name, .. } = &node.data
                && name.ns == diting_dom::diting_html5ever::ns!(html)
            {
                let l = name.local.as_str();
                if l == "selectedcontent" {
                    return true;
                }
                if l == "select" {
                    continue;
                }
            }
            if let Some(ch) = node.first_child {
                stack.push(ch);
            }
        }
        false
    })?;
    SELECT_HAS_SC_CACHE.with(|c| {
        let mut cache = c.borrow_mut();
        let slot = cache.next & 3;
        cache.next = cache.next.wrapping_add(1);
        cache.entries[slot] = Some((key, has_sc));
    });
    Some(has_sc)
}

const NS_XHTML: &str = "http://www.w3.org/1999/xhtml";
const NS_SVG: &str = "http://www.w3.org/2000/svg";

const PRIV_SC_PENDING: &[u8] = b"diting#scPending";
const PRIV_SC_QUEUED: &[u8] = b"diting#scQueued";
const PRIV_SC_MOVED_Q: &[u8] = b"diting#scMovedQ";
const PRIV_SC_HYDRATED: &[u8] = b"diting#scHydrated";
const PRIV_SC_BATCH_GEN: &[u8] = b"diting#scBatchGen";
const PRIV_SC_ACTIVE_BATCH: &[u8] = b"diting#scActiveBatch";
const PRIV_SC_LAST_SEL: &[u8] = b"diting#scLastSel";

pub(crate) fn deselect_other_options(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    select_el: Local<'_, v8::Object>,
    winner: Local<'_, v8::Object>,
) {
    let fl = v8::Boolean::new(scope, false);
    let sk = v8_str(scope, "_selected");
    for o in eval_select_options(scope, select_el) {
        if !o.strict_equals(winner.into()) {
            let _ = call_global(scope, global, "__def", &[o.into(), sk.into(), fl.into()]);
            if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, o) {
                crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                    d.set_live_checked(nid, false)
                });
            }
        }
    }
    set_prop(scope, select_el, "_selEmpty", fl.into());
    let _ = call_global(scope, global, "_mirrorSelectLabel", &[select_el.into()]);
    bump_select_epoch(scope, global);
}

pub(crate) fn find_last_selected_opt_in_inserted<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ins: Local<'s, v8::Object>,
    parent_in_optgroup: bool,
) -> Option<Local<'s, v8::Object>> {
    if prop_i32(scope, ins, "nodeType") != Some(1) {
        return None;
    }
    let iln = prop_str_lossy(scope, ins, "localName").unwrap_or_default();
    if iln == "selectedcontent" {
        note_selectedcontent_seen();
        return None;
    }
    if iln == "option" {
        return option_raw_selected(scope, ins).then_some(ins);
    }
    if iln == "select" || iln == "hr" || iln == "datalist" {
        return None;
    }
    if !has_any_selectedcontent_ever()
        && let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, ins).filter(|&n| n >= 0)
    {
        let _ = dom_subtree_has_sc_or_option(scope, nid);
    }
    let in_og = if iln == "optgroup" {
        if parent_in_optgroup {
            return None;
        }
        true
    } else {
        parent_in_optgroup
    };
    let mut opts = Vec::new();
    collect_select_options_walk(scope, ins, in_og, 0, &mut opts);
    opts.into_iter()
        .rev()
        .find(|&o| option_raw_selected(scope, o))
}

pub(crate) fn sync_select_after_wrapper_inner_html(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    select_el: Local<'_, v8::Object>,
    wrapper: Local<'_, v8::Object>,
) {
    let mk = v8_str(scope, "multiple");
    let mult = call_method(scope, select_el, "hasAttribute", &[mk.into()])
        .is_some_and(|v| v.boolean_value(scope));
    if !mult && !wrapper.strict_equals(select_el.into()) {
        let mut opts = Vec::new();
        collect_select_options_walk(scope, wrapper, false, 0, &mut opts);
        if let Some(win) = opts
            .into_iter()
            .rev()
            .find(|&o| option_raw_selected(scope, o))
        {
            deselect_other_options(scope, global, select_el, win);
            return;
        }
    }
    select_ask_for_reset_no_sc(scope, global, select_el);
}

/// Begin/end a shared multi-node post-connection batch (used by `append(...)` /
/// DocumentFragment insertion so sibling `<selectedcontent>` + `<option>` nodes
/// share one batch generation and update `<selectedcontent>` once).
pub(crate) fn begin_multi_insert_select_steps(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    inserted: &[(Local<'_, v8::Value>, Local<'_, v8::Value>, bool)],
) -> i32 {
    let mut last_ins_elem: Option<Local<v8::Object>> = None;
    let mut any_sel_bit = false;
    for &(k_v, scan_v, k_is_elem) in inserted {
        if crate::webidl::dom::domcore_scan::scan_has_bit(scope, scan_v, 0x800) {
            any_sel_bit = true;
            if k_is_elem && let Some(ko) = as_obj(k_v) {
                let ko = Local::new(scope, ko);
                if find_last_selected_opt_in_inserted(scope, ko, false).is_some() {
                    last_ins_elem = Some(ko);
                }
            }
        }
    }
    if any_sel_bit {
        super::html_controls_sel::maybe_ask_select_reset(scope, global, parent, last_ins_elem);
    }
    let prev = priv_get(scope, global, PRIV_SC_ACTIVE_BATCH)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let batch_gen = next_batch_gen(scope, global);
    let gv = v8::Integer::new(scope, batch_gen);
    priv_set(scope, global, PRIV_SC_ACTIVE_BATCH, gv.into());
    prev
}

pub(crate) fn end_multi_insert_batch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prev_gen: i32,
) {
    let pv = v8::Integer::new(scope, prev_gen);
    priv_set(scope, global, PRIV_SC_ACTIVE_BATCH, pv.into());
}

pub(crate) fn record_select_last_opt(
    scope: &mut v8::PinScope<'_, '_>,
    select_el: Local<'_, v8::Object>,
    opt: Option<Local<'_, v8::Object>>,
) {
    let val: Local<v8::Value> = opt
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    priv_set(scope, select_el, PRIV_SC_LAST_SEL, val);
}

pub(crate) fn select_opt_changed_from_last(
    scope: &mut v8::PinScope<'_, '_>,
    select_el: Local<'_, v8::Object>,
    new_opt: Option<Local<'_, v8::Object>>,
) -> bool {
    if !has_any_selectedcontent_ever() {
        return false;
    }
    let prev = priv_get(scope, select_el, PRIV_SC_LAST_SEL);
    let Some(prev_v) = prev else {
        // Never recorded yet: record now and report changed only if we have a selection.
        record_select_last_opt(scope, select_el, new_opt);
        return new_opt.is_some();
    };
    let prev_opt = if prev_v.is_object() && !prev_v.is_null() {
        as_obj(prev_v)
    } else {
        None
    };
    let changed = match (prev_opt, new_opt) {
        (None, None) => false,
        (Some(a), Some(b)) => !a.strict_equals(b.into()),
        _ => true,
    };
    if changed {
        record_select_last_opt(scope, select_el, new_opt);
    }
    changed
}

fn elem_local_and_ns(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> (String, String) {
    let ln = prop_str_lossy(scope, el, "localName").unwrap_or_default();
    let ns = get_prop(scope, el, "namespaceURI")
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| NS_XHTML.to_string());
    (ln, ns)
}

fn is_html_tag(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, tag: &str) -> bool {
    if prop_i32(scope, el, "nodeType") != Some(1) {
        return false;
    }
    let (ln, ns) = elem_local_and_ns(scope, el);
    ln == tag && ns == NS_XHTML
}

fn has_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, attr: &str) -> bool {
    let k = v8_str(scope, attr);
    call_method(scope, el, "hasAttribute", &[k.into()]).is_some_and(|v| v.boolean_value(scope))
}

/// Returns the single owning `<select>` ancestor of a `<selectedcontent>` if it
/// is enabled (exact count of ancestor `<select>` elements == 1, and NO ancestor
/// `<selectedcontent>` elements).
pub(crate) fn active_select_for_selectedcontent<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    note_selectedcontent_seen();
    let mut found: Option<Local<'s, v8::Object>> = None;
    let mut cur = prop_obj(scope, sc, "parentNode");
    for _ in 0..512 {
        let Some(p) = cur else {
            break;
        };
        if prop_i32(scope, p, "nodeType") == Some(1) {
            let (ln, ns) = elem_local_and_ns(scope, p);
            if ns == NS_XHTML {
                if ln == "selectedcontent" {
                    return None;
                }
                if ln == "select" {
                    if found.is_some() {
                        // Nested inside >1 <select>: disabled per spec.
                        return None;
                    }
                    found = Some(p);
                }
            }
        }
        cur = prop_obj(scope, p, "parentNode");
    }
    found
}

fn select_has_disabling_ancestor(
    scope: &mut v8::PinScope<'_, '_>,
    select_el: Local<'_, v8::Object>,
) -> bool {
    let mut cur = prop_obj(scope, select_el, "parentNode");
    for _ in 0..512 {
        let Some(p) = cur else {
            break;
        };
        if prop_i32(scope, p, "nodeType") == Some(1) {
            let (ln, ns) = elem_local_and_ns(scope, p);
            if ns == NS_XHTML && (ln == "select" || ln == "selectedcontent") {
                return true;
            }
        }
        cur = prop_obj(scope, p, "parentNode");
    }
    false
}

fn collect_active_sc_walk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent: Local<'_, v8::Object>,
    depth: usize,
    out: &mut Vec<Local<'s, v8::Object>>,
) {
    if depth >= 128 || scope.is_execution_terminating() {
        return;
    }
    let Some(cn) = prop_obj(scope, parent, "childNodes") else {
        return;
    };
    let len = prop_u32(scope, cn, "length").unwrap_or(0).min(100_000);
    for i in 0..len {
        let Some(ch) = idx_obj(scope, cn, i) else {
            continue;
        };
        if prop_i32(scope, ch, "nodeType") != Some(1) {
            continue;
        }
        let (ln, ns) = elem_local_and_ns(scope, ch);
        if ns == NS_XHTML {
            if ln == "selectedcontent" {
                note_selectedcontent_seen();
                out.push(ch);
                // Do NOT descend into <selectedcontent>: nested ones are disabled.
                continue;
            }
            if ln == "select" {
                // Do NOT descend into nested <select>: its descendants have >1 ancestor <select>.
                continue;
            }
        }
        collect_active_sc_walk(scope, ch, depth + 1, out);
    }
}

pub(crate) fn collect_active_selectedcontents<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    select_el: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    if select_has_disabling_ancestor(scope, select_el) {
        return Vec::new();
    }
    let mut out = Vec::new();
    collect_active_sc_walk(scope, select_el, 0, &mut out);
    out
}

/// HTML §4.10.10 "clone an option into a selectedcontent": omit HTML/SVG
/// `<script>`, and HTML `<frame>`, `<iframe>`, `<embed>`, `<object>`.
fn is_omitted_in_selectedcontent(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
) -> bool {
    if prop_i32(scope, node, "nodeType") != Some(1) {
        return false;
    }
    let (ln, ns) = elem_local_and_ns(scope, node);
    if ln == "script" && (ns == NS_XHTML || ns == NS_SVG) {
        return true;
    }
    ns == NS_XHTML && matches!(ln.as_str(), "frame" | "iframe" | "embed" | "object")
}

fn clone_node_filtered<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
    depth: usize,
) -> Option<Local<'s, v8::Object>> {
    if depth >= 128 || scope.is_execution_terminating() {
        return None;
    }
    if is_omitted_in_selectedcontent(scope, node) {
        return None;
    }
    let fl = v8::Boolean::new(scope, false);
    let cloned = call_method(scope, node, "cloneNode", &[fl.into()]).and_then(as_obj)?;
    let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);
    if nt == 1 {
        // Clone clonable shadow root if present (omitting prohibited elements inside it too).
        if let Some(sr) =
            prop_obj(scope, node, "_shadowRoot").or_else(|| prop_obj(scope, node, "shadowRoot"))
            && prop_bool(scope, sr, "clonable")
        {
            let init = v8::Object::new(scope);
            let mode = prop_str_lossy(scope, sr, "mode").unwrap_or_else(|| "open".to_string());
            set_prop_str(scope, init, "mode", &mode);
            let df = prop_bool(scope, sr, "delegatesFocus");
            let sa =
                prop_str_lossy(scope, sr, "slotAssignment").unwrap_or_else(|| "named".to_string());
            let ser = prop_bool(scope, sr, "serializable");
            set_prop_bool(scope, init, "delegatesFocus", df);
            set_prop_str(scope, init, "slotAssignment", &sa);
            set_prop_bool(scope, init, "clonable", true);
            set_prop_bool(scope, init, "serializable", ser);
            if let Some(new_sr) =
                call_method(scope, cloned, "attachShadow", &[init.into()]).and_then(as_obj)
                && let Some(sr_cn) = prop_obj(scope, sr, "childNodes")
            {
                let slen = prop_u32(scope, sr_cn, "length").unwrap_or(0).min(100_000);
                for i in 0..slen {
                    if let Some(ch) = idx_obj(scope, sr_cn, i)
                        && let Some(cch) = clone_node_filtered(scope, ch, depth + 1)
                    {
                        let _ = call_method(scope, new_sr, "appendChild", &[cch.into()]);
                    }
                }
            }
        }
        // Clone template contents if `<template>`.
        let (ln, ns) = elem_local_and_ns(scope, node);
        if ln == "template"
            && ns == NS_XHTML
            && let Some(src_c) = prop_obj(scope, node, "content")
            && let Some(dst_c) = prop_obj(scope, cloned, "content")
            && let Some(cn) = prop_obj(scope, src_c, "childNodes")
        {
            let len = prop_u32(scope, cn, "length").unwrap_or(0).min(100_000);
            for i in 0..len {
                if let Some(ch) = idx_obj(scope, cn, i)
                    && let Some(cch) = clone_node_filtered(scope, ch, depth + 1)
                {
                    let _ = call_method(scope, dst_c, "appendChild", &[cch.into()]);
                }
            }
        }
        // Clone light-tree children.
        if let Some(cn) = prop_obj(scope, node, "childNodes") {
            let len = prop_u32(scope, cn, "length").unwrap_or(0).min(100_000);
            for i in 0..len {
                if let Some(ch) = idx_obj(scope, cn, i)
                    && let Some(cch) = clone_node_filtered(scope, ch, depth + 1)
                {
                    let _ = call_method(scope, cloned, "appendChild", &[cch.into()]);
                }
            }
        }
    }
    Some(cloned)
}

fn clone_option_into_sc(
    scope: &mut v8::PinScope<'_, '_>,
    sc: Local<'_, v8::Object>,
    selected_opt: Option<Local<'_, v8::Object>>,
) {
    let mut vals: Vec<Local<v8::Value>> = Vec::new();
    if let Some(opt) = selected_opt
        && let Some(cn) = prop_obj(scope, opt, "childNodes")
    {
        let len = prop_u32(scope, cn, "length").unwrap_or(0).min(100_000);
        for i in 0..len {
            if let Some(ch) = idx_obj(scope, cn, i)
                && let Some(cch) = clone_node_filtered(scope, ch, 0)
            {
                vals.push(cch.into());
            }
        }
    }
    let _ = call_method(scope, sc, "replaceChildren", &vals);
}

fn next_batch_gen(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> i32 {
    let active = priv_get(scope, global, PRIV_SC_ACTIVE_BATCH)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if active > 0 {
        return active;
    }
    let cur = priv_get(scope, global, PRIV_SC_BATCH_GEN)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = cur.wrapping_add(1).max(1);
    let nv = v8::Integer::new(scope, next);
    priv_set(scope, global, PRIV_SC_BATCH_GEN, nv.into());
    next
}

/// Synchronously update all active descendant `<selectedcontent>` elements of
/// `select_el` to mirror its currently selected `<option>`.
pub(crate) fn update_select_selectedcontents_sync(
    scope: &mut v8::PinScope<'_, '_>,
    select_el: Local<'_, v8::Object>,
) {
    if !has_any_selectedcontent_ever() {
        return;
    }
    let raw_sel =
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, select_el).unwrap_or(select_el);
    if select_has_sc_fast(scope, raw_sel) == Some(false) {
        return;
    }
    let fl = v8::Boolean::new(scope, false);
    priv_set(scope, select_el, PRIV_SC_PENDING, fl.into());
    priv_set(scope, select_el, PRIV_SC_QUEUED, fl.into());
    let sel_opt = eval_select_selected_options(scope, select_el)
        .first()
        .copied();
    record_select_last_opt(scope, select_el, sel_opt);
    if has_attr(scope, select_el, "multiple") {
        return;
    }
    let scs = collect_active_selectedcontents(scope, select_el);
    if scs.is_empty() {
        return;
    }
    for sc in scs {
        let tr = v8::Boolean::new(scope, true);
        priv_set(scope, sc, PRIV_SC_HYDRATED, tr.into());
        priv_set(scope, sc, PRIV_SC_MOVED_Q, fl.into());
        clone_option_into_sc(scope, sc, sel_opt);
    }
}

fn schedule_microtask_cb(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    data: Local<'_, v8::Value>,
) {
    let Some(prom_ctor) = prop_obj(scope, global, "Promise") else {
        return;
    };
    let Some(resolved) = call_method(scope, prom_ctor, "resolve", &[]).and_then(as_obj) else {
        return;
    };
    let data_s = Local::new(scope, data);
    let cb = mk_fn(scope, cb_sc_microtask, "", 0, data_s);
    let _ = call_method(scope, resolved, "then", &[cb.into()]);
}

/// Queue a deduplicated microtask to update `select_el`'s descendant
/// `<selectedcontent>` elements (also sets `PRIV_SC_PENDING` so a subsequent
/// synchronous `<option>`/`<selectedcontent>` post-connection step can flush it).
pub(crate) fn queue_select_selectedcontent_update(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    select_el: Local<'_, v8::Object>,
) {
    if !has_any_selectedcontent_ever() {
        return;
    }
    let raw_sel =
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, select_el).unwrap_or(select_el);
    if select_has_sc_fast(scope, raw_sel) == Some(false) {
        return;
    }
    if has_attr(scope, select_el, "multiple") {
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    priv_set(scope, select_el, PRIV_SC_PENDING, tr.into());
    if priv_get(scope, select_el, PRIV_SC_QUEUED).is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    priv_set(scope, select_el, PRIV_SC_QUEUED, tr.into());
    let payload = v8::Array::new(scope, 2);
    let kind = v8::Integer::new(scope, 0);
    payload.set_index(scope, 0, kind.into());
    payload.set_index(scope, 1, select_el.into());
    schedule_microtask_cb(scope, global, payload.into());
}

/// Queue a deduplicated microtask after `moveBefore` moves a `<selectedcontent>`:
/// resolves its current `<select>` when the microtask runs (per WHATWG spec).
pub(crate) fn queue_moved_selectedcontent_update(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sc: Local<'_, v8::Object>,
) {
    note_selectedcontent_seen();
    if priv_get(scope, sc, PRIV_SC_MOVED_Q).is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    priv_set(scope, sc, PRIV_SC_MOVED_Q, tr.into());
    let payload = v8::Array::new(scope, 2);
    let kind = v8::Integer::new(scope, 1);
    payload.set_index(scope, 0, kind.into());
    payload.set_index(scope, 1, sc.into());
    schedule_microtask_cb(scope, global, payload.into());
}

webidl_cb!(pub(crate) fn cb_sc_microtask(scope, args) {
    let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = arr
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(target) = idx_obj(scope, arr, 1) else {
        return;
    };
    let fl = v8::Boolean::new(scope, false);
    if kind == 0 {
        // Select-level queued update.
        let still_pending =
            priv_get(scope, target, PRIV_SC_PENDING).is_some_and(|v| v.boolean_value(scope));
        priv_set(scope, target, PRIV_SC_QUEUED, fl.into());
        if still_pending {
            update_select_selectedcontents_sync(scope, target);
        }
    } else if kind == 1 {
        // Moved <selectedcontent> queued update.
        let still_q =
            priv_get(scope, target, PRIV_SC_MOVED_Q).is_some_and(|v| v.boolean_value(scope));
        priv_set(scope, target, PRIV_SC_MOVED_Q, fl.into());
        if !still_q {
            return;
        }
        if let Some(sel) = active_select_for_selectedcontent(scope, target) {
            update_select_selectedcontents_sync(scope, sel);
        }
    }
});

/// Mark a `<select>` as having a pending selectedcontent update without yet
/// queuing a microtask (used during option insertion before post-connection steps).
pub(crate) fn mark_select_sc_pending(
    scope: &mut v8::PinScope<'_, '_>,
    select_el: Local<'_, v8::Object>,
) {
    if !has_any_selectedcontent_ever() {
        return;
    }
    if !has_attr(scope, select_el, "multiple") {
        let tr = v8::Boolean::new(scope, true);
        priv_set(scope, select_el, PRIV_SC_PENDING, tr.into());
    }
}

/// Fast Rust `DomTree` check: does `root_nid` equal or contain any
/// `<selectedcontent>` or `<option>` element?
pub(crate) fn dom_subtree_has_sc_or_option(
    scope: &mut v8::PinScope<'_, '_>,
    root_nid: i32,
) -> (bool, bool) {
    let res = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let dom = &h.0;
        let root = diting_dom::NodeId::new(root_nid as u32);
        let mut has_sc = false;
        let mut has_opt = false;
        dom.with_node(root, |n| {
            if let Some(name) = n.as_element()
                && name.ns == diting_dom::diting_html5ever::ns!(html)
            {
                let l: &str = name.local.as_ref();
                if l == "selectedcontent" {
                    has_sc = true;
                } else if l == "option" {
                    has_opt = true;
                }
            }
        });
        let first_kids = dom.children(root);
        if first_kids.is_empty() {
            return (has_sc, has_opt);
        }
        let mut stack: Vec<diting_dom::NodeId> = Vec::with_capacity(first_kids.len());
        stack.extend(first_kids.iter().rev().copied());
        let mut visited = 1usize;
        while let Some(nid) = stack.pop() {
            visited += 1;
            if visited > 50_000 {
                break;
            }
            dom.with_node(nid, |n| {
                if let Some(name) = n.as_element()
                    && name.ns == diting_dom::diting_html5ever::ns!(html)
                {
                    let l: &str = name.local.as_ref();
                    if l == "selectedcontent" {
                        has_sc = true;
                    } else if l == "option" {
                        has_opt = true;
                    }
                }
            });
            if has_sc && has_opt {
                break;
            }
            for &k in dom.children(nid).iter().rev() {
                stack.push(k);
            }
        }
        (has_sc, has_opt)
    })
    .unwrap_or((false, false));
    if res.0 {
        note_selectedcontent_seen();
    }
    res
}

/// Lazy initial hydration for parser-created `<select>` / `<selectedcontent>`
/// elements on their very first JS wrapper creation while connected.
pub(crate) fn maybe_hydrate_parser_node(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    raw_tag: &str,
) {
    if raw_tag != "selectedcontent" && raw_tag != "select" {
        return;
    }
    if raw_tag == "selectedcontent" {
        note_selectedcontent_seen();
    }
    if priv_get(scope, el, PRIV_SC_HYDRATED).is_some() {
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    priv_set(scope, el, PRIV_SC_HYDRATED, tr.into());
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0) else {
        return;
    };
    let is_conn =
        crate::dom_direct::with_dom_tree_ref(scope, |h| h.is_connected(nid)).unwrap_or(false);
    if !is_conn {
        if raw_tag == "select" && !has_any_selectedcontent_ever() {
            let _ = dom_subtree_has_sc_or_option(scope, nid);
        }
        return;
    }
    if raw_tag == "selectedcontent" {
        if let Some(sel) = active_select_for_selectedcontent(scope, el) {
            let sel_hyd = priv_get(scope, sel, PRIV_SC_HYDRATED).is_some();
            if !sel_hyd {
                priv_set(scope, sel, PRIV_SC_HYDRATED, tr.into());
                update_select_selectedcontents_sync(scope, sel);
            }
        }
    } else {
        let (has_sc, _) = dom_subtree_has_sc_or_option(scope, nid);
        if has_sc {
            update_select_selectedcontents_sync(scope, el);
        }
    }
    let _ = global;
}

/// Run post-connection step for a single `<selectedcontent>` element.
pub(crate) fn post_connect_selectedcontent(
    scope: &mut v8::PinScope<'_, '_>,
    sc: Local<'_, v8::Object>,
    batch_gen: i32,
) {
    note_selectedcontent_seen();
    if !prop_bool(scope, sc, "isConnected") {
        return;
    }
    if priv_get(scope, sc, PRIV_SC_BATCH_GEN).and_then(|v| v.int32_value(scope)) == Some(batch_gen)
    {
        return;
    }
    if let Some(sel) = active_select_for_selectedcontent(scope, sc) {
        update_select_selectedcontents_sync(scope, sel);
        // Mark all active <selectedcontent>s of `sel` as updated in this batch
        // so sibling/later nodes in the same insertion batch don't double-clone.
        let gv = v8::Integer::new(scope, batch_gen);
        for s in collect_active_selectedcontents(scope, sel) {
            priv_set(scope, s, PRIV_SC_BATCH_GEN, gv.into());
        }
    }
}

/// Run post-connection step for a single `<option>` element.
pub(crate) fn post_connect_option(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    opt: Local<'_, v8::Object>,
    batch_gen: i32,
) {
    if !prop_bool(scope, opt, "isConnected") {
        return;
    }
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, opt).filter(|&n| n >= 0) else {
        return;
    };
    let sel_nid =
        crate::dom_direct::with_dom_tree_ref(scope, |d| d.ancestor_local_name(nid, "select"))
            .unwrap_or(-1);
    if sel_nid < 0 {
        return;
    }
    let Some(sel) = as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
        scope, global, sel_nid,
    )) else {
        return;
    };
    let pending = priv_get(scope, sel, PRIV_SC_PENDING).is_some_and(|v| v.boolean_value(scope));
    if pending {
        update_select_selectedcontents_sync(scope, sel);
        let gv = v8::Integer::new(scope, batch_gen);
        for s in collect_active_selectedcontents(scope, sel) {
            priv_set(scope, s, PRIV_SC_BATCH_GEN, gv.into());
        }
    }
}

/// Run `<script>`, `<selectedcontent>`, and `<option>` post-connection steps in
/// exact document tree order for a newly-connected subtree.
pub(crate) fn run_interleaved_post_connect(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root_nid: i32,
    scripts: &[Local<'_, v8::Object>],
    frames: &[Local<'_, v8::Object>],
    no_csp_v: Local<'_, v8::Value>,
) -> bool {
    let (has_sc, has_opt) = dom_subtree_has_sc_or_option(scope, root_nid);
    if !has_sc && !has_opt {
        return false;
    }
    let items: Vec<(i32, u8)> = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let dom = &h.0;
        let mut out = Vec::new();
        let mut stack = vec![diting_dom::NodeId(root_nid as u32)];
        let mut visited = 0usize;
        while let Some(nid) = stack.pop() {
            visited += 1;
            if visited > 50_000 {
                break;
            }
            let kind = dom
                .with_node(nid, |n| {
                    n.as_element().and_then(|name| {
                        let l = name.local.as_ref();
                        if name.ns == diting_dom::diting_html5ever::ns!(html) {
                            match l {
                                "selectedcontent" => Some(1u8),
                                "option" => Some(2u8),
                                "script" => Some(3u8),
                                _ => None,
                            }
                        } else if name.ns == diting_dom::diting_html5ever::ns!(svg) && l == "script"
                        {
                            Some(3u8)
                        } else {
                            None
                        }
                    })
                })
                .flatten();
            if let Some(k) = kind {
                out.push((nid.0 as i32, k));
            }
            for &k in dom.children(nid).iter().rev() {
                stack.push(k);
            }
        }
        out
    })
    .unwrap_or_default();
    let batch_gen = next_batch_gen(scope, global);
    let fl = v8::Boolean::new(scope, false);
    let mut ran_scripts = std::collections::HashSet::new();
    for (nid, kind) in items {
        let num_v = v8::Number::new(scope, nid as f64);
        let Some(el) =
            crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, num_v.into())
        else {
            continue;
        };
        match kind {
            1 => post_connect_selectedcontent(scope, el, batch_gen),
            2 => post_connect_option(scope, global, el, batch_gen),
            3 => {
                ran_scripts.insert(nid);
                if !frames.is_empty() {
                    for &fr in frames {
                        let precedes =
                            call_method(scope, fr, "compareDocumentPosition", &[el.into()])
                                .and_then(|v| v.int32_value(scope))
                                .is_some_and(|p| (p & 4) != 0);
                        if precedes {
                            set_prop(scope, fr, "_ditingIframePending", fl.into());
                        }
                    }
                }
                if prop_bool(scope, el, "isConnected") {
                    let _ = crate::webidl::fetch::blob_form::call_global(
                        scope,
                        global,
                        "__prepareInsertedScript",
                        &[el.into(), no_csp_v],
                    );
                }
            }
            _ => {}
        }
    }
    // Run any scripts from `scripts` not visited (e.g. shadow or detached-replaced).
    for &script in scripts {
        if let Some(snid) = crate::dom_wrapper::dom_node_nid(scope, script)
            && ran_scripts.contains(&snid)
        {
            continue;
        }
        if prop_bool(scope, script, "isConnected") {
            let _ = crate::webidl::fetch::blob_form::call_global(
                scope,
                global,
                "__prepareInsertedScript",
                &[script.into(), no_csp_v],
            );
        }
    }
    true
}

/// Run `<selectedcontent>` and `<option>` post-connection steps in tree order
/// for a newly-connected subtree (when no `<script>` interleaving was needed).
pub(crate) fn run_post_connect_subtree_sc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
) {
    let Some(root_nid) = crate::dom_wrapper::dom_node_nid(scope, root).filter(|&n| n >= 0) else {
        return;
    };
    let (has_sc, has_opt) = dom_subtree_has_sc_or_option(scope, root_nid);
    if !has_sc && !has_opt {
        return;
    }
    let items: Vec<(i32, u8)> = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let dom = &h.0;
        let mut out = Vec::new();
        let mut stack = vec![diting_dom::NodeId(root_nid as u32)];
        let mut visited = 0usize;
        while let Some(nid) = stack.pop() {
            visited += 1;
            if visited > 50_000 {
                break;
            }
            let kind = dom
                .with_node(nid, |n| {
                    n.as_element().and_then(|name| {
                        if name.ns != diting_dom::diting_html5ever::ns!(html) {
                            return None;
                        }
                        match name.local.as_ref() {
                            "selectedcontent" => Some(1u8),
                            "option" => Some(2u8),
                            _ => None,
                        }
                    })
                })
                .flatten();
            if let Some(k) = kind {
                out.push((nid.0 as i32, k));
            }
            for &k in dom.children(nid).iter().rev() {
                stack.push(k);
            }
        }
        out
    })
    .unwrap_or_default();
    if items.is_empty() {
        return;
    }
    let batch_gen = next_batch_gen(scope, global);
    for (nid, kind) in items {
        let num_v = v8::Number::new(scope, nid as f64);
        let Some(el) =
            crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, num_v.into())
        else {
            continue;
        };
        if kind == 1 {
            post_connect_selectedcontent(scope, el, batch_gen);
        } else {
            post_connect_option(scope, global, el, batch_gen);
        }
    }
}

/// Handle `moveBefore` moving `node` from `old_parent` to `new_parent`:
/// - Moving a `<selectedcontent>` into a different `<select>` queues a microtask
///   update on that `<selectedcontent>`.
/// - Moving an ancestor of `<select>` does NOT change any option/selectedcontent's
///   nearest `<select>` so does nothing.
pub(crate) fn on_move_before_selectedcontent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    old_parent: Option<Local<'_, v8::Object>>,
    new_parent: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) {
    if prop_i32(scope, node, "nodeType") != Some(1) {
        return;
    }
    let nearest_select =
        |sc: &mut v8::PinScope<'_, '_>, start: Option<Local<'_, v8::Object>>| -> Option<i32> {
            let obj = start?;
            if is_html_tag(sc, obj, "select") {
                return crate::dom_wrapper::dom_node_nid(sc, obj);
            }
            let nid = crate::dom_wrapper::dom_node_nid(sc, obj)?;
            let anc =
                crate::dom_direct::with_dom_tree_ref(sc, |d| d.ancestor_local_name(nid, "select"))
                    .unwrap_or(-1);
            if anc >= 0 { Some(anc) } else { None }
        };
    let old_sel = nearest_select(scope, old_parent);
    let new_sel = nearest_select(scope, Some(new_parent));
    if old_sel == new_sel {
        return;
    }
    if is_html_tag(scope, node, "selectedcontent") {
        queue_moved_selectedcontent_update(scope, global, node);
    }
}

/// Called from `setAttribute` / `removeAttribute` for `"size"` on `<select>` or
/// `"disabled"` on `<option>` / `<optgroup>`. Only updates `<selectedcontent>`
/// when the attribute change actually changes the selected `<option>`!
pub(crate) fn on_select_related_attr_mutated(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr_name: &str,
    prev_sel_opt: Option<Local<'_, v8::Object>>,
) {
    let ln = prop_str_lossy(scope, el, "localName").unwrap_or_default();
    let sel = if attr_name == "size" && ln == "select" {
        Some(el)
    } else if attr_name == "disabled" && (ln == "option" || ln == "optgroup") {
        crate::dom_wrapper::dom_node_nid(scope, el)
            .and_then(|nid| {
                crate::dom_direct::with_dom_tree_ref(scope, |d| {
                    d.ancestor_local_name(nid, "select")
                })
            })
            .filter(|&a| a >= 0)
            .and_then(|a| {
                as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                    scope, global, a,
                ))
            })
    } else {
        None
    };
    let Some(select_el) = sel else {
        return;
    };
    // Re-evaluate select reset if needed, then compare selected option.
    super::html_controls_sel::select_ask_for_reset_no_sc(scope, global, select_el);
    let new_sel_opt = eval_select_selected_options(scope, select_el)
        .first()
        .copied();
    let changed = match (prev_sel_opt, new_sel_opt) {
        (None, None) => false,
        (Some(a), Some(b)) => !a.strict_equals(b.into()),
        _ => true,
    };
    if changed {
        update_select_selectedcontents_sync(scope, select_el);
    }
}

/// Snapshot current selected option of the owning `<select>` before mutating
/// `"size"` or `"disabled"` attribute (so we know if selectedness actually changed).
pub(crate) fn snapshot_select_opt_before_attr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr_name: &str,
) -> Option<Local<'s, v8::Object>> {
    if attr_name != "size" && attr_name != "disabled" {
        return None;
    }
    let ln = prop_str_lossy(scope, el, "localName").unwrap_or_default();
    let sel = if attr_name == "size" && ln == "select" {
        Some(Local::new(scope, el))
    } else if attr_name == "disabled" && (ln == "option" || ln == "optgroup") {
        crate::dom_wrapper::dom_node_nid(scope, el)
            .and_then(|nid| {
                crate::dom_direct::with_dom_tree_ref(scope, |d| {
                    d.ancestor_local_name(nid, "select")
                })
            })
            .filter(|&a| a >= 0)
            .and_then(|a| {
                as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                    scope, global, a,
                ))
            })
    } else {
        None
    };
    let select_el = sel?;
    eval_select_selected_options(scope, select_el)
        .first()
        .copied()
}

/// After `innerHTML` on `target`, reconcile `<select>` option selectedness (for
/// `select.innerHTML = ...` or wrapper `.innerHTML = '<option selected>...'`)
/// and hydrate connected `<selectedcontent>` descendants.
pub(crate) fn on_inner_html_select_sync(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) {
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, target).filter(|&n| n >= 0) else {
        return;
    };
    // 1. If `target` is a `<select>` or inside a `<select>`, handle newly parsed
    //    selected `<option>` children inside `target`.
    let target_is_sel = is_html_tag(scope, target, "select");
    let anc_sel_nid = if target_is_sel {
        nid
    } else {
        crate::dom_direct::with_dom_tree_ref(scope, |d| d.ancestor_local_name(nid, "select"))
            .unwrap_or(-1)
    };
    if anc_sel_nid >= 0 {
        let sel_el = if target_is_sel {
            Some(target)
        } else {
            as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                scope,
                global,
                anc_sel_nid,
            ))
        };
        if let Some(sel) = sel_el {
            sync_select_after_wrapper_inner_html(scope, global, sel, target);
            if prop_bool(scope, sel, "isConnected") {
                update_select_selectedcontents_sync(scope, sel);
            }
        }
    }
    // 2. If `target` is connected and contains newly-parsed `<select>` + `<selectedcontent>`,
    //    run post-connection updates for them.
    if prop_bool(scope, target, "isConnected") {
        run_post_connect_subtree_sc(scope, global, target);
    }
}
