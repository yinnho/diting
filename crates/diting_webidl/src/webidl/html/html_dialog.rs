//! Native `HTMLDialogElement` (`open`, `returnValue`, `closedBy`, `show`,
//! `showModal`, `close`, `requestClose`, toggle/close events, focus steps,
//! and modal-dialog layout sync via `_OPS.op_set_modal_dialog`).
//!
//! Split out of `htmlelem_svg_canvas_d2.rs` to stay under the 1,500-line cap.

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_i32, idx_obj, idx_str_lossy, idx_u32, priv_get_arr, priv_set,
    prop_arr, prop_bool, prop_fn, prop_i32, prop_obj, prop_str, prop_str_lossy, prop_u32,
    webidl_cb,
};
use v8::Local;

use super::htmlelem_core::{def_own_hidden, mint_and_bind};
use crate::webidl::crypto::crypto_keys::{set_bool, set_str};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{alloc_patch_slot, read_patch_slot};
use crate::webidl::svg::svg_values::{
    el_get_attr, el_has_attr, el_rm_attr, el_set_attr, svg_dacc, svg_dmth, svg_throw_dom,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_dialog_open_get, cb_dialog_open_set, cb_dialog_ret_get, cb_dialog_ret_set,
    cb_dialog_closedby_get, cb_dialog_closedby_set, cb_dialog_show, cb_dialog_show_modal,
    cb_dialog_close_mth, cb_dialog_timer_fire, cb_dialog_focus_guard, cb_hit_inert_target,
);

static ANY_MODAL_DIALOG_EVER: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn priv_arr_push_unique(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    key: &[u8],
    el: Local<'_, v8::Object>,
) {
    let arr = match priv_get_arr(scope, global, key) {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            priv_set(scope, global, key, a.into());
            a
        }
    };
    let len = arr.length();
    let mut kept = Vec::with_capacity(len as usize + 1);
    for i in 0..len {
        if let Some(v) = arr.get_index(scope, i)
            && !v.strict_equals(el.into())
        {
            kept.push(v);
        }
    }
    kept.push(el.into());
    let next = v8::Array::new(scope, kept.len() as i32);
    for (i, v) in kept.into_iter().enumerate() {
        next.set_index(scope, i as u32, v);
    }
    priv_set(scope, global, key, next.into());
}

fn priv_arr_remove_one(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    key: &[u8],
    el: Local<'_, v8::Object>,
) {
    let Some(arr) = priv_get_arr(scope, global, key) else {
        return;
    };
    let len = arr.length();
    if len == 0 {
        return;
    }
    let mut kept = Vec::with_capacity(len as usize);
    let mut removed = false;
    for i in 0..len {
        if let Some(v) = arr.get_index(scope, i) {
            if v.strict_equals(el.into()) {
                removed = true;
            } else {
                kept.push(v);
            }
        }
    }
    if removed {
        let next = v8::Array::new(scope, kept.len() as i32);
        for (i, v) in kept.into_iter().enumerate() {
            next.set_index(scope, i as u32, v);
        }
        priv_set(scope, global, key, next.into());
    }
}

fn push_modal_dialog(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    ANY_MODAL_DIALOG_EVER.store(true, std::sync::atomic::Ordering::Relaxed);
    priv_arr_push_unique(scope, global, b"diting#g:modalDialogs", el);
}

fn remove_modal_dialog(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    priv_arr_remove_one(scope, global, b"diting#g:modalDialogs", el);
}

/// Unified per-document stack of open closeable elements (`<dialog>` and
/// `popover="auto"`) in opening order, used by ESC close requests and light
/// dismiss. `moveBefore` preserves existing order without removing/re-appending.
pub(crate) fn push_open_closeable(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    priv_arr_push_unique(scope, global, b"diting#g:openCloseables", el);
}

pub(crate) fn remove_open_closeable(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if crate::webidl::core::v8_util::priv_get_bool(scope, global, b"diting#g:inMoveBefore") {
        return;
    }
    priv_arr_remove_one(scope, global, b"diting#g:openCloseables", el);
}

/// Remove any disconnected modal `<dialog>` from the top-layer modal stack
/// after a DOM removal so the document is immediately unblocked.
pub(crate) fn on_dialog_removed_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if crate::webidl::core::v8_util::priv_get_bool(scope, global, b"diting#g:inMoveBefore") {
        return;
    }
    crate::webidl::dom::docmisc_api::on_fullscreen_removed_subtree(scope, global);
    if let Some(carr) = priv_get_arr(scope, global, b"diting#g:openCloseables") {
        let clen = carr.length();
        let mut ckept = Vec::with_capacity(clen as usize);
        let mut cchanged = false;
        for i in 0..clen {
            let Some(v) = carr.get_index(scope, i) else {
                continue;
            };
            let keep = as_obj(v).is_some_and(|o| prop_bool(scope, o, "isConnected"));
            if keep {
                ckept.push(v);
            } else {
                cchanged = true;
            }
        }
        if cchanged {
            let next = v8::Array::new(scope, ckept.len() as i32);
            for (i, v) in ckept.into_iter().enumerate() {
                next.set_index(scope, i as u32, v);
            }
            priv_set(scope, global, b"diting#g:openCloseables", next.into());
        }
    }
    let Some(arr) = priv_get_arr(scope, global, b"diting#g:modalDialogs") else {
        return;
    };
    let len = arr.length();
    if len == 0 {
        return;
    }
    let mut kept = Vec::with_capacity(len as usize);
    let mut changed = false;
    let bf = v8::Boolean::new(scope, false);
    for i in 0..len {
        let Some(v) = arr.get_index(scope, i) else {
            continue;
        };
        let Some(dlg) = as_obj(v) else {
            changed = true;
            continue;
        };
        let connected = prop_bool(scope, dlg, "isConnected");
        if connected && el_has_attr(scope, dlg, "open") {
            kept.push(v);
        } else {
            changed = true;
            def_own_hidden(scope, dlg, "_dialogModal", bf.into());
            sync_modal_dialog_flag(scope, global, dlg, false);
        }
    }
    if changed {
        let next = v8::Array::new(scope, kept.len() as i32);
        for (i, v) in kept.into_iter().enumerate() {
            next.set_index(scope, i as u32, v);
        }
        priv_set(scope, global, b"diting#g:modalDialogs", next.into());
    }
}

/// Return `true` if `el` is inert (has an `[inert]` ancestor or lies outside the
/// document's top-most open modal `<dialog>`).
pub(crate) fn is_element_inert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        .filter(|&n| n >= 0)
        && let Some(has_inert) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let view = h.0.read_view();
            let mut cur = diting_dom::NodeId::new(nid as u32);
            for _ in 0..512 {
                let Some(node) = view.get(cur) else {
                    break;
                };
                if node.get_attribute("inert").is_some() {
                    return true;
                }
                let Some(p) = node.parent else {
                    break;
                };
                cur = p;
            }
            false
        })
    {
        if has_inert {
            return true;
        }
    } else {
        let mut cur: Option<Local<v8::Object>> = Some(el);
        for _ in 0..512 {
            let Some(o) = cur else {
                break;
            };
            if el_has_attr(scope, o, "inert") {
                return true;
            }
            cur = prop_obj(scope, o, "parentNode");
        }
    }
    if !ANY_MODAL_DIALOG_EVER.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    let el_doc = get_prop(scope, el, "ownerDocument");
    let check_arr = |sc: &mut v8::PinScope<'_, '_>, arr: Local<'_, v8::Array>| -> Option<bool> {
        for i in (0..arr.length()).rev() {
            let Some(dlg) = idx_obj(sc, arr, i) else {
                continue;
            };
            if !el_has_attr(sc, dlg, "open") || !prop_bool(sc, dlg, "isConnected") {
                continue;
            }
            let dlg_doc = get_prop(sc, dlg, "ownerDocument");
            let same_doc = match (el_doc, dlg_doc) {
                (Some(a), Some(b)) => a.strict_equals(b),
                _ => true,
            };
            if !same_doc {
                continue;
            }
            return Some(!(el.strict_equals(dlg.into()) || is_flat_tree_descendant(sc, dlg, el)));
        }
        None
    };
    if let Some(arr) = priv_get_arr(scope, global, b"diting#g:modalDialogs")
        && let Some(res) = check_arr(scope, arr)
    {
        return res;
    }
    if let Some(doc_o) = el_doc.and_then(as_obj)
        && let Some(win) = prop_obj(scope, doc_o, "defaultView")
        && !win.strict_equals(global.into())
        && let Some(arr) = priv_get_arr(scope, win, b"diting#g:modalDialogs")
        && let Some(res) = check_arr(scope, arr)
    {
        return res;
    }
    false
}

/// HTML §7.4.6.3: when scrolling to a URL fragment, auto-expand any closed
/// ancestor `<details>` elements (unless the target is inside the `<details>`'s
/// first direct `<summary>` child).
pub(crate) fn expand_details_for_fragment(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(hash_s) = prop_obj(scope, global, "location")
        .and_then(|l| get_prop(scope, l, "hash"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
    else {
        return;
    };
    let raw_id = hash_s.strip_prefix('#').unwrap_or(&hash_s);
    if raw_id.is_empty() {
        return;
    }
    let id_str = diting_dom::data_url::percent_decode_utf8(raw_id);
    let Some(doc) = prop_obj(scope, global, "document") else {
        return;
    };
    let id_v = v8_str(scope, &id_str);
    let target = call_method(scope, doc, "getElementById", &[id_v.into()])
        .and_then(as_obj)
        .or_else(|| {
            let escaped = id_str.replace('\\', "\\\\").replace('"', "\\\"");
            let sel = v8_str(scope, &format!("a[name=\"{escaped}\"]"));
            call_method(scope, doc, "querySelector", &[sel.into()]).and_then(as_obj)
        });
    let Some(target_el) = target else {
        return;
    };
    let mut cur = target_el;
    let mut to_open: Vec<Local<v8::Object>> = Vec::new();
    for _ in 0..512 {
        let Some(parent) = prop_obj(scope, cur, "parentNode") else {
            break;
        };
        let pln = prop_str(scope, parent, "localName").unwrap_or_default();
        if pln == "details" && !el_has_attr(scope, parent, "open") {
            let mut in_first_summary = false;
            if let Some(kids) = prop_obj(scope, parent, "children") {
                let len = prop_u32(scope, kids, "length").unwrap_or(0);
                for i in 0..len {
                    if let Some(k) = idx_obj(scope, kids, i) {
                        let kln = prop_str(scope, k, "localName").unwrap_or_default();
                        if kln == "summary" {
                            in_first_summary = k.strict_equals(cur.into());
                            break;
                        }
                    }
                }
            }
            if !in_first_summary {
                to_open.push(parent);
            }
        }
        cur = parent;
    }
    let tr = v8::Boolean::new(scope, true);
    let opened_any = !to_open.is_empty();
    for det in to_open.into_iter().rev() {
        set_prop(scope, det, "open", tr.into());
    }
    if opened_any {
        let _ = call_method(scope, target_el, "scrollIntoView", &[]);
    }
}

/// Called when `open` attribute is removed via `removeAttribute("open")` on a
/// `<dialog>` so modal state is cleared cleanly.
pub(crate) fn on_dialog_open_attr_removed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    remove_open_closeable(scope, global, el);
    if prop_bool(scope, el, "_dialogModal") {
        let bf = v8::Boolean::new(scope, false);
        def_own_hidden(scope, el, "_dialogModal", bf.into());
        remove_modal_dialog(scope, global, el);
        sync_modal_dialog_flag(scope, global, el, false);
    }
}

/// Register parser-opened `<dialog open>` elements in the open-closeable stack
/// and run HTML §6.6.6 "flush autofocus candidates" on initial document load.
pub(crate) fn run_dialog_and_autofocus_init(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let Some(doc) = prop_obj(tc, global, "document") else {
        return;
    };
    let dsel = v8_str(tc, "dialog[open]");
    if let Some(list) = call_method(tc, doc, "querySelectorAll", &[dsel.into()]).and_then(as_obj) {
        let len = prop_u32(tc, list, "length").unwrap_or(0);
        for i in 0..len {
            if let Some(dlg) = idx_obj(tc, list, i) {
                push_open_closeable(tc, global, dlg);
            }
        }
    }
    let cur = crate::webidl::core::v8_util::priv_get_obj(tc, global, b"diting#g:focused");
    if cur.is_some_and(|c| {
        let ln = prop_str_lossy(tc, c, "localName").unwrap_or_default();
        ln != "body" && ln != "html"
    }) {
        return;
    }
    let asel = v8_str(tc, "[autofocus]");
    if let Some(alist) = call_method(tc, doc, "querySelectorAll", &[asel.into()]).and_then(as_obj) {
        let len = prop_u32(tc, alist, "length").unwrap_or(0);
        for i in 0..len {
            let Some(cand) = idx_obj(tc, alist, i) else {
                continue;
            };
            if is_element_inert(tc, global, cand) || elem_is_unrendered_or_inert(tc, global, cand) {
                continue;
            }
            let target = if let Some(sr) = shadow_root_delegates(tc, cand) {
                resolve_focus_delegate(tc, global, sr, 1)
            } else if elem_focusability(tc, cand).0 {
                Some(cand)
            } else {
                None
            };
            if let Some(t) = target {
                let _ = call_method(tc, t, "focus", &[]);
                break;
            }
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

/// Close `dialog` as the result of `<form method="dialog">` submission.
pub(crate) fn dialog_close_from_form(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dialog: Local<'_, v8::Object>,
    result: Local<'_, v8::Value>,
) {
    dialog_close_impl(scope, global, dialog, result, true, None);
}

webidl_cb!(fn cb_dialog_focus_guard(scope, global, args) {
    let this = args.this();
    if is_element_inert(scope, global, this) {
        // HTML §4.10.4: `label.focus()` forwards focus to its labeled control
        // even when the `<label>` itself is inert, provided the control is not inert.
        let is_label = get_prop(scope, this, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "label");
        if is_label && !el_has_attr(scope, this, "tabindex")
            && let Some(ctrl) = prop_obj(scope, this, "control")
                && !is_element_inert(scope, global, ctrl) {
                    let _ = call_method(scope, ctrl, "focus", &[]);
                }
        return;
    }
    if let Some(orig) = read_patch_slot(scope, args.data()).and_then(as_fn) {
        let mut fwd = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            fwd.push(args.get(i));
        }
        let _ = orig.call(scope, this.into(), &fwd);
    }
});

fn sync_modal_dialog_flag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    is_modal: bool,
) {
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) else {
        return;
    };
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    let Some(fn_v) = prop_fn(scope, ops, "op_set_modal_dialog") else {
        return;
    };
    let nid_v = v8::Integer::new(scope, nid);
    let flag_v = v8::Boolean::new(scope, is_modal);
    let _ = fn_v.call(scope, ops.into(), &[nid_v.into(), flag_v.into()]);
    crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
}

fn mark_event_trusted<'s>(scope: &mut v8::PinScope<'s, '_>, ev: Local<'s, v8::Object>) {
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        let tr = v8::Boolean::new(scope, true);
        st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
    }
}

fn make_toggle_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ev_type: &str,
    old_st: &str,
    new_st: &str,
    cancelable: bool,
    source: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    let te = prop_fn(scope, global, "ToggleEvent")?;
    let init = v8::Object::new(scope);
    set_str(scope, init, "oldState", old_st);
    set_str(scope, init, "newState", new_st);
    if let Some(src) = source {
        set_prop(scope, init, "source", src.into());
    }
    if cancelable {
        set_bool(scope, init, "cancelable", true);
    }
    let tv = v8_str(scope, ev_type);
    let ev = te.new_instance(scope, &[tv.into(), init.into()])?;
    mark_event_trusted(scope, ev);
    Some(ev)
}

fn schedule_dialog_timer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    mode: i32,
    gen_id: u32,
) {
    let payload = v8::Array::new(scope, 3);
    payload.set_index(scope, 0, el.into());
    let mv = v8::Integer::new(scope, mode);
    payload.set_index(scope, 1, mv.into());
    let gv = v8::Integer::new_from_unsigned(scope, gen_id);
    payload.set_index(scope, 2, gv.into());
    if let Some(cb) = v8::Function::builder_raw(cb_dialog_timer_fire)
        .data(payload.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

/// HTML §4.11.4 "queue a dialog toggle event task" with coalescing.
fn queue_dialog_toggle_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    old_state: &str,
    new_state: &str,
    source: Option<Local<'_, v8::Object>>,
) {
    let (kept_old, next_gen) = if let Some(prev) = prop_arr(scope, el, "_dialogTogglePending") {
        let o = idx_str_lossy(scope, prev, 0).unwrap_or_else(|| old_state.to_string());
        let g = idx_u32(scope, prev, 2).unwrap_or(0).wrapping_add(1);
        (o, g)
    } else {
        (old_state.to_string(), 1)
    };
    let pending = v8::Array::new(scope, 4);
    let ov = v8_str(scope, &kept_old);
    let nv = v8_str(scope, new_state);
    let gv = v8::Integer::new_from_unsigned(scope, next_gen);
    let sv: Local<v8::Value> = source
        .map(|o| o.into())
        .unwrap_or_else(|| v8::null(scope).into());
    pending.set_index(scope, 0, ov.into());
    pending.set_index(scope, 1, nv.into());
    pending.set_index(scope, 2, gv.into());
    pending.set_index(scope, 3, sv);
    def_own_hidden(scope, el, "_dialogTogglePending", pending.into());
    schedule_dialog_timer(scope, global, el, 2, next_gen);
}

fn dialog_is_active_doc(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    if !prop_bool(scope, el, "isConnected") {
        return false;
    }
    let Some(doc) = prop_obj(scope, el, "ownerDocument") else {
        return false;
    };
    get_prop(scope, doc, "defaultView").is_some_and(|v| v.is_object())
}

fn elem_node_unrendered_or_inert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if el_has_attr(scope, el, "hidden") || el_has_attr(scope, el, "inert") {
        return true;
    }
    let ln = prop_str_lossy(scope, el, "localName").unwrap_or_default();
    if ln == "dialog" && !el_has_attr(scope, el, "open") {
        return true;
    }
    if let Some(st) = prop_obj(scope, el, "style")
        && prop_str_lossy(scope, st, "display")
            .is_some_and(|d| d.trim().eq_ignore_ascii_case("none"))
    {
        return true;
    }
    if let Some(gcs) = prop_fn(scope, global, "getComputedStyle")
        && let Some(cs) = gcs
            .call(scope, global.into(), &[el.into()])
            .and_then(as_obj)
    {
        let dk = v8_str(scope, "display");
        if call_method(scope, cs, "getPropertyValue", &[dk.into()])
            .map(|v| v.to_rust_string_lossy(scope))
            .is_some_and(|d| d.trim().eq_ignore_ascii_case("none"))
        {
            return true;
        }
    }
    false
}

fn elem_is_unrendered_or_inert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let mut cur = Some(el);
    for _ in 0..256 {
        let Some(node) = cur else {
            break;
        };
        let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);
        if nt == 1 && elem_node_unrendered_or_inert(scope, global, node) {
            return true;
        }
        cur = prop_obj(scope, node, "assignedSlot")
            .or_else(|| prop_obj(scope, node, "parentNode"))
            .or_else(|| prop_obj(scope, node, "host"));
    }
    false
}

pub(crate) fn is_flat_tree_descendant(
    scope: &mut v8::PinScope<'_, '_>,
    ancestor: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> bool {
    let mut cur = Some(node);
    for _ in 0..512 {
        let Some(o) = cur else {
            return false;
        };
        if o.strict_equals(ancestor.into()) {
            return true;
        }
        cur = prop_obj(scope, o, "assignedSlot")
            .or_else(|| prop_obj(scope, o, "parentNode"))
            .or_else(|| prop_obj(scope, o, "host"));
    }
    false
}

pub(crate) fn shadow_root_delegates<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let sr = get_prop(scope, el, "_shadowRoot")
        .or_else(|| get_prop(scope, el, "shadowRoot"))
        .and_then(as_obj)?;
    let delegates = prop_bool(scope, sr, "delegatesFocus");
    if delegates { Some(sr) } else { None }
}

fn push_children_rev<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent: Local<'_, v8::Object>,
    stack: &mut Vec<Local<'s, v8::Object>>,
) {
    if let Some(kids) = prop_obj(scope, parent, "children") {
        let len = prop_u32(scope, kids, "length").unwrap_or(0);
        for i in (0..len).rev() {
            if let Some(c) = idx_obj(scope, kids, i) {
                stack.push(c);
            }
        }
    }
}

pub(crate) fn resolve_focus_delegate<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    depth: u32,
) -> Option<Local<'s, v8::Object>> {
    if depth > 32 {
        return None;
    }
    // Pass 1: descendants with `autofocus` in this tree scope (delegating into
    // `delegatesFocus` shadow hosts when the host itself carries `autofocus`).
    let mut stack: Vec<Local<'s, v8::Object>> = Vec::new();
    push_children_rev(scope, root, &mut stack);
    while let Some(el) = stack.pop() {
        if elem_node_unrendered_or_inert(scope, global, el) {
            continue;
        }
        if el_has_attr(scope, el, "autofocus") {
            if let Some(sr) = shadow_root_delegates(scope, el) {
                if let Some(t) = resolve_focus_delegate(scope, global, sr, depth + 1) {
                    return Some(t);
                }
            } else if elem_focusability(scope, el).0 {
                return Some(el);
            }
        }
        push_children_rev(scope, el, &mut stack);
    }
    // Pass 2: first sequentially focusable descendant or `delegatesFocus` shadow host
    // in tree order within this tree scope.
    push_children_rev(scope, root, &mut stack);
    while let Some(el) = stack.pop() {
        if elem_node_unrendered_or_inert(scope, global, el) {
            continue;
        }
        if let Some(sr) = shadow_root_delegates(scope, el)
            && let Some(t) = resolve_focus_delegate(scope, global, sr, depth + 1)
        {
            return Some(t);
        }
        if elem_focusability(scope, el).1 {
            return Some(el);
        }
        push_children_rev(scope, el, &mut stack);
    }
    None
}

fn clear_focus_without_blur(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let prev = crate::webidl::core::v8_util::priv_get_obj(scope, global, b"diting#g:focused");
    let nl = v8::null(scope);
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:focused", nl.into());
    if let Some(el) = prev
        && let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el)
    {
        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| d.set_focused(nid, false));
    }
}

fn apply_focus_fixup_if_invalid(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(cur) = crate::webidl::core::v8_util::priv_get_obj(scope, global, b"diting#g:focused")
    else {
        return;
    };
    let connected = prop_bool(scope, cur, "isConnected");
    if !connected
        || is_element_inert(scope, global, cur)
        || elem_is_unrendered_or_inert(scope, global, cur)
    {
        clear_focus_without_blur(scope, global);
    }
}

pub(crate) fn elem_focusability(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> (bool, bool) {
    // Returns (is_focusable, is_sequentially_focusable).
    if el_has_attr(scope, el, "disabled") {
        return (false, false);
    }
    let ln = prop_str_lossy(scope, el, "localName").unwrap_or_default();
    if ln == "input"
        && el_get_attr(scope, el, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden"))
    {
        return (false, false);
    }
    if let Some(ti_raw) = el_get_attr(scope, el, "tabindex") {
        let trimmed = ti_raw.trim_matches(['\t', '\n', '\x0c', '\r', ' ']);
        if let Ok(n) = trimmed.parse::<i32>() {
            return (true, n >= 0);
        }
    }
    let native_focusable = match ln.as_str() {
        "button" | "input" | "select" | "textarea" | "iframe" | "summary" | "embed" | "object" => {
            true
        }
        "a" | "area" => el_has_attr(scope, el, "href"),
        "audio" | "video" => el_has_attr(scope, el, "controls"),
        _ => {
            el_get_attr(scope, el, "contenteditable")
                .is_some_and(|v| !v.eq_ignore_ascii_case("false"))
                || prop_bool(scope, el, "isContentEditable")
        }
    };
    (native_focusable, native_focusable)
}

fn focus_dialog_element_directly(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:focused")
        .is_some_and(|v| v.strict_equals(el.into()))
    {
        return;
    }
    let prev = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:focused")
        .filter(|v| v.boolean_value(scope));
    if let Some(p) = prev {
        let _ = call_global(scope, global, "_fireBlurFamily", &[p, el.into()]);
    }
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:focused", el.into());
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:clickTarget", el.into());
}

fn dialog_save_prev_focus(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dialog: Local<'_, v8::Object>,
) {
    let prev = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:focused")
        .filter(|v| v.is_object())
        .or_else(|| {
            prop_obj(scope, dialog, "ownerDocument")
                .and_then(|d| get_prop(scope, d, "activeElement"))
                .filter(|v| v.is_object())
        })
        .unwrap_or_else(|| v8::null(scope).into());
    def_own_hidden(scope, dialog, "_dialogPreviouslyFocused", prev);
}

fn dialog_focus_steps(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dialog: Local<'_, v8::Object>,
    is_modal: bool,
) {
    if !prop_bool(scope, dialog, "isConnected") {
        if is_modal {
            apply_focus_fixup_if_invalid(scope, global);
        }
        return;
    }
    if elem_is_unrendered_or_inert(scope, global, dialog) {
        if is_modal {
            apply_focus_fixup_if_invalid(scope, global);
        }
        return;
    }
    let target = if el_has_attr(scope, dialog, "autofocus") {
        dialog
    } else if let Some(t) = resolve_focus_delegate(scope, global, dialog, 0) {
        t
    } else {
        dialog
    };
    if target.strict_equals(dialog.into()) {
        if el_has_attr(scope, dialog, "tabindex") {
            let _ = call_method(scope, dialog, "focus", &[]);
        } else {
            focus_dialog_element_directly(scope, global, dialog);
        }
    } else {
        let _ = call_method(scope, target, "focus", &[]);
    }
}

fn dialog_restore_focus(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dialog: Local<'_, v8::Object>,
) {
    let prev = prop_obj(scope, dialog, "_dialogPreviouslyFocused");
    let nl = v8::null(scope);
    def_own_hidden(scope, dialog, "_dialogPreviouslyFocused", nl.into());
    let cur = crate::webidl::core::v8_util::priv_get_obj(scope, global, b"diting#g:focused");
    // HTML §4.11.4: only restore focus if the currently focused area is inside
    // the dialog (or no element / body is focused).
    let cur_inside = match cur {
        None => true,
        Some(c) => {
            let ln = prop_str_lossy(scope, c, "localName").unwrap_or_default();
            ln == "body" || ln == "html" || is_flat_tree_descendant(scope, dialog, c)
        }
    };
    if !cur_inside {
        return;
    }
    if let Some(p) = prev {
        let ln = prop_str_lossy(scope, p, "localName").unwrap_or_default();
        let connected = prop_bool(scope, p, "isConnected");
        if connected
            && ln != "body"
            && ln != "html"
            && !is_element_inert(scope, global, p)
            && !elem_is_unrendered_or_inert(scope, global, p)
        {
            let fopts = v8::Object::new(scope);
            set_bool(scope, fopts, "preventScroll", true);
            let _ = call_method(scope, p, "focus", &[fopts.into()]);
            return;
        }
    }
    // HTML §4.11.4 + §6.6.3: when there is no valid previously focused element
    // to restore, do not synchronously move focus; apply the focus fixup rule on
    // the next rendering update frame.
    if cur.is_some() {
        schedule_dialog_timer(scope, global, dialog, 3, 0);
    }
}

webidl_cb!(fn cb_dialog_timer_fire(scope, args) -> Option<()> {
    let arr = as_arr(args.data())?;
    let el = idx_obj(scope, arr, 0)?;
    let mode = idx_i32(scope, arr, 1).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    match mode {
        3 => {
            apply_focus_fixup_if_invalid(tc, global);
        }
        1 => {
            if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
                let init = v8::Object::new(tc);
                set_bool(tc, init, "bubbles", false);
                set_bool(tc, init, "cancelable", false);
                let tv = v8_str(tc, "close");
                if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into(), init.into()]) {
                    mark_event_trusted(tc, ev);
                    let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
                }
            }
        }
        _ => {
            let expected_gen = idx_u32(tc, arr, 2).unwrap_or(0);
            let pending = prop_arr(tc, el, "_dialogTogglePending")?;
            let cur_gen = idx_u32(tc, pending, 2).unwrap_or(0);
            if expected_gen != 0 && cur_gen != expected_gen {
                return None;
            }
            let old_s = idx_str_lossy(tc, pending, 0).unwrap_or_else(|| "closed".to_string());
            let new_s = idx_str_lossy(tc, pending, 1).unwrap_or_else(|| "open".to_string());
            let src = idx_obj(tc, pending, 3);
            let nl = v8::null(tc);
            def_own_hidden(tc, el, "_dialogTogglePending", nl.into());
            if let Some(ev) = make_toggle_event(tc, global, "toggle", &old_s, &new_s, false, src) {
                let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
            }
        }
    }
});

fn dialog_close_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    result: Local<'_, v8::Value>,
    fire_close: bool,
    source: Option<Local<'_, v8::Object>>,
) {
    let coerced_ret = if result.is_undefined() {
        None
    } else {
        let Some(rs) = result.to_string(scope) else {
            return;
        };
        Some(rs)
    };
    if !el_has_attr(scope, el, "open") {
        return;
    }
    if let Some(bev) = make_toggle_event(
        scope,
        global,
        "beforetoggle",
        "open",
        "closed",
        false,
        source,
    ) {
        let _ = call_method(scope, el, "dispatchEvent", &[bev.into()]);
    }
    if !el_has_attr(scope, el, "open") {
        return;
    }
    let bf = v8::Boolean::new(scope, false);
    def_own_hidden(scope, el, "_dialogModal", bf.into());
    el_rm_attr(scope, el, "open");
    remove_open_closeable(scope, global, el);
    remove_modal_dialog(scope, global, el);
    sync_modal_dialog_flag(scope, global, el, false);
    if let Some(rs) = coerced_ret {
        set_prop(scope, el, "_returnValue", rs.into());
    }
    dialog_restore_focus(scope, global, el);
    queue_dialog_toggle_event(scope, global, el, "open", "closed", source);
    if fire_close {
        schedule_dialog_timer(scope, global, el, 1, 0);
    }
}

webidl_cb!(fn cb_dialog_open_get(scope, args, mut rv) {
    rv.set_bool(el_has_attr(scope, args.this(), "open"));
});

webidl_cb!(fn cb_dialog_open_set(scope, args) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if args.get(0).boolean_value(scope) {
        if !el_has_attr(scope, this, "open") {
            el_set_attr(scope, this, "open", "");
            push_open_closeable(scope, global, this);
        }
    } else if el_has_attr(scope, this, "open") {
        set_bool(scope, this, "_dialogModal", false);
        el_rm_attr(scope, this, "open");
        remove_open_closeable(scope, global, this);
        remove_modal_dialog(scope, global, this);
        sync_modal_dialog_flag(scope, global, this, false);
    }
});

webidl_cb!(fn cb_dialog_ret_get(scope, args, mut rv) {
    let v = get_prop(scope, args.this(), "_returnValue")
        .filter(|x| !x.is_null_or_undefined())
        .unwrap_or_else(|| v8_str(scope, "").into());
    rv.set(v);
});

webidl_cb!(fn cb_dialog_ret_set(scope, args) -> Option<()> {
    let s_js = args.get(0).to_string(scope)?;
    def_own_hidden(scope, args.this(), "_returnValue", s_js.into());
});

pub(crate) fn dialog_effective_closedby(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> &'static str {
    let v = el_get_attr(scope, el, "closedby")
        .unwrap_or_default()
        .to_ascii_lowercase();
    match v.as_str() {
        "any" => "any",
        "closerequest" => "closerequest",
        "none" => "none",
        _ => {
            // HTML §4.11.4 `closedBy` resolved state: "auto" / missing / invalid
            // resolves to "closerequest" when modal, else "none".
            if prop_bool(scope, el, "_dialogModal") && el_has_attr(scope, el, "open") {
                "closerequest"
            } else {
                "none"
            }
        }
    }
}

webidl_cb!(fn cb_dialog_closedby_get(scope, args, mut rv) {
    let out = dialog_effective_closedby(scope, args.this());
    rv.set(v8_str(scope, out).into());
});

webidl_cb!(fn cb_dialog_closedby_set(scope, args) -> Option<()> {
    let s_js = args.get(0).to_string(scope)?;
    let s = s_js.to_rust_string_lossy(scope);
    el_set_attr(scope, args.this(), "closedby", &s);
});

webidl_cb!(fn cb_dialog_show(scope, args) {
    let this = args.this();
    if el_has_attr(scope, this, "open") {
        if prop_bool(scope, this, "_dialogModal") {
            svg_throw_dom(
                scope,
                "The dialog is already open as a modal dialog.",
                "InvalidStateError",
            );
        }
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(bev) =
        make_toggle_event(scope, global, "beforetoggle", "closed", "open", true, None)
    {
        let ok = call_method(scope, this, "dispatchEvent", &[bev.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
        if !ok {
            return;
        }
    }
    if el_has_attr(scope, this, "open") {
        return;
    }
    dialog_save_prev_focus(scope, global, this);
    el_set_attr(scope, this, "open", "");
    let bf = v8::Boolean::new(scope, false);
    def_own_hidden(scope, this, "_dialogModal", bf.into());
    push_open_closeable(scope, global, this);
    dialog_focus_steps(scope, global, this, false);
    queue_dialog_toggle_event(scope, global, this, "closed", "open", None);
});

fn dialog_show_modal_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    source: Option<Local<'_, v8::Object>>,
) {
    if el_has_attr(scope, this, "open") {
        if prop_bool(scope, this, "_dialogModal") {
            return;
        }
        svg_throw_dom(
            scope,
            "The dialog is already open as a non-modal dialog.",
            "InvalidStateError",
        );
        return;
    }
    if !dialog_is_active_doc(scope, this) {
        svg_throw_dom(
            scope,
            "The dialog is not connected to an active document.",
            "InvalidStateError",
        );
        return;
    }
    if get_prop(scope, this, "_popoverState")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "showing")
    {
        svg_throw_dom(
            scope,
            "The dialog is already open as a popover, and therefore cannot be opened as a modal dialog.",
            "InvalidStateError",
        );
        return;
    }
    if let Some(bev) = make_toggle_event(
        scope,
        global,
        "beforetoggle",
        "closed",
        "open",
        true,
        source,
    ) {
        let ok = call_method(scope, this, "dispatchEvent", &[bev.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
        if !ok {
            return;
        }
    }
    let pop_showing = get_prop(scope, this, "_popoverState")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "showing");
    if el_has_attr(scope, this, "open") || !dialog_is_active_doc(scope, this) || pop_showing {
        return;
    }
    dialog_save_prev_focus(scope, global, this);
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_dialogModal", bt.into());
    push_open_closeable(scope, global, this);
    push_modal_dialog(scope, global, this);
    sync_modal_dialog_flag(scope, global, this, true);
    el_set_attr(scope, this, "open", "");
    dialog_focus_steps(scope, global, this, true);
    queue_dialog_toggle_event(scope, global, this, "closed", "open", source);
}

pub(crate) fn dialog_request_close_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    result: Local<'_, v8::Value>,
    source: Option<Local<'_, v8::Object>>,
) {
    if !el_has_attr(scope, this, "open")
        || !dialog_is_active_doc(scope, this)
        || prop_bool(scope, this, "_dialogCancelFiring")
    {
        return;
    }
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_dialogCancelFiring", bt.into());
    let mut canceled = false;
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
            let init = v8::Object::new(tc);
            set_bool(tc, init, "bubbles", false);
            set_bool(tc, init, "cancelable", true);
            let tv = v8_str(tc, "cancel");
            if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into(), init.into()]) {
                mark_event_trusted(tc, ev);
                let _ = call_method(tc, this, "dispatchEvent", &[ev.into()]);
                if !tc.has_caught() {
                    canceled = prop_bool(tc, ev, "defaultPrevented");
                }
            }
        }
        if tc.has_caught() {
            let ex = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            ex
        } else {
            None
        }
    };
    set_bool(scope, this, "_dialogCancelFiring", false);
    if let Some(ex) = caught {
        scope.throw_exception(ex);
        return;
    }
    if !canceled && el_has_attr(scope, this, "open") && dialog_is_active_doc(scope, this) {
        dialog_close_impl(scope, global, this, result, true, source);
    }
}

/// Handle HTML invoker commands (`show-modal`, `close`, `request-close`)
/// targeted at an `<dialog>` with `source` preserved on `beforetoggle`/`toggle`.
pub(crate) fn dialog_invoke_command(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    dialog: Local<'_, v8::Object>,
    cmd: &str,
    source: Local<'_, v8::Object>,
) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    match cmd {
        "show-modal"
            if !el_has_attr(scope, dialog, "open") && dialog_is_active_doc(scope, dialog) =>
        {
            dialog_show_modal_impl(scope, global, dialog, Some(source));
        }
        "close" if el_has_attr(scope, dialog, "open") => {
            dialog_close_impl(scope, global, dialog, undef, true, Some(source));
        }
        "request-close" if el_has_attr(scope, dialog, "open") => {
            dialog_request_close_impl(scope, global, dialog, undef, Some(source));
        }
        _ => {}
    }
}

webidl_cb!(fn cb_dialog_show_modal(scope, args) {
    let global = scope.get_current_context().global(scope);
    dialog_show_modal_impl(scope, global, args.this(), None);
});

webidl_cb!(fn cb_dialog_close_mth(scope, args) {
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if mode == 0 {
        dialog_close_impl(scope, global, this, args.get(0), true, None);
        return;
    }
    dialog_request_close_impl(scope, global, this, args.get(0), None);
});

fn topmost_modal_dialog<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let arr = priv_get_arr(scope, global, b"diting#g:modalDialogs")?;
    for i in (0..arr.length()).rev() {
        let Some(dlg) = arr.get_index(scope, i).and_then(as_obj) else {
            continue;
        };
        if prop_bool(scope, dlg, "isConnected") && el_has_attr(scope, dlg, "open") {
            return Some(dlg);
        }
    }
    None
}

fn modal_backdrop_is_display_none(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    modal: Local<'_, v8::Object>,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let bp = v8_str(tc, "::backdrop");
    let cs_none = call_global(tc, global, "getComputedStyle", &[modal.into(), bp.into()])
        .and_then(as_obj)
        .and_then(|cs| get_prop(tc, cs, "display"))
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(tc) == "none");
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    if cs_none {
        return true;
    }
    let Some(doc) =
        prop_obj(tc, modal, "ownerDocument").or_else(|| prop_obj(tc, global, "document"))
    else {
        return false;
    };
    let Some(sheets) = prop_obj(tc, doc, "styleSheets") else {
        return false;
    };
    let slen = prop_u32(tc, sheets, "length").unwrap_or(0).min(64);
    let mut display_none = false;
    for i in 0..slen {
        let Some(sheet) = idx_obj(tc, sheets, i) else {
            continue;
        };
        let Some(rules) = prop_obj(tc, sheet, "cssRules") else {
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            continue;
        };
        let rlen = prop_u32(tc, rules, "length").unwrap_or(0).min(512);
        for j in 0..rlen {
            let Some(rule) = idx_obj(tc, rules, j) else {
                continue;
            };
            let Some(sel) = get_prop(tc, rule, "selectorText")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
            else {
                continue;
            };
            if !sel.contains("::backdrop") {
                continue;
            }
            let matched = sel.split(',').any(|part| {
                let p = part.trim();
                let Some(base) = p.strip_suffix("::backdrop") else {
                    return false;
                };
                let b = base.trim();
                if b.is_empty() || b == "*" {
                    return true;
                }
                let bv = v8_str(tc, b);
                let ok = call_method(tc, modal, "matches", &[bv.into()])
                    .is_some_and(|v| v.boolean_value(tc));
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                    false
                } else {
                    ok
                }
            });
            if !matched {
                continue;
            }
            if let Some(st) = prop_obj(tc, rule, "style")
                && let Some(disp) = get_prop(tc, st, "display")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(tc))
            {
                let d = disp.trim();
                if !d.is_empty() {
                    display_none = d.eq_ignore_ascii_case("none");
                }
            }
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
    display_none
}

webidl_cb!(fn cb_hit_inert_target(scope, global, args, mut rv) {
    let Some(el) = as_obj(args.get(0)) else {
        rv.set_null();
        return;
    };
    if !is_element_inert(scope, global, el) {
        rv.set_null();
        return;
    }
    let owner_doc = prop_obj(scope, el, "ownerDocument")
        .or_else(|| prop_obj(scope, global, "document"));
    if let Some(modal) = topmost_modal_dialog(scope, global)
        && !is_flat_tree_descendant(scope, modal, el) {
            if modal_backdrop_is_display_none(scope, global, modal) {
                if let Some(d) = owner_doc {
                    rv.set(d.into());
                } else {
                    rv.set_null();
                }
            } else {
                rv.set(modal.into());
            }
            return;
        }
    let mut cur = prop_obj(scope, el, "parentElement");
    for _ in 0..256 {
        let Some(p) = cur else {
            break;
        };
        if !is_element_inert(scope, global, p) {
            rv.set(p.into());
            return;
        }
        cur = prop_obj(scope, p, "parentElement");
    }
    if let Some(d) = owner_doc {
        rv.set(d.into());
    } else {
        rv.set_null();
    }
});

pub(crate) fn install_html_dialog(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    crate::webidl::core::v8_helpers::priv_set_fn(
        scope,
        global,
        b"diting#g:hitInertTarget",
        "hitInertTarget",
        1,
        cb_hit_inert_target,
    );
    if let Some((_, dg_proto)) =
        mint_and_bind(scope, global, "HTMLDialogElement", &["dialog"], None, None)
    {
        svg_dacc(
            scope,
            dg_proto,
            "open",
            cb_dialog_open_get,
            Some(cb_dialog_open_set),
            None,
        );
        svg_dacc(
            scope,
            dg_proto,
            "returnValue",
            cb_dialog_ret_get,
            Some(cb_dialog_ret_set),
            None,
        );
        svg_dacc(
            scope,
            dg_proto,
            "closedBy",
            cb_dialog_closedby_get,
            Some(cb_dialog_closedby_set),
            None,
        );
        svg_dmth(scope, dg_proto, "show", 0, cb_dialog_show, None);
        svg_dmth(scope, dg_proto, "showModal", 0, cb_dialog_show_modal, None);
        let m0 = v8::Integer::new(scope, 0);
        let m1 = v8::Integer::new(scope, 1);
        svg_dmth(
            scope,
            dg_proto,
            "close",
            1,
            cb_dialog_close_mth,
            Some(m0.into()),
        );
        svg_dmth(
            scope,
            dg_proto,
            "requestClose",
            1,
            cb_dialog_close_mth,
            Some(m1.into()),
        );
    }
    // Wrap focus() so inert elements and elements outside the top-most modal
    // `<dialog>` cannot receive focus.
    let fk = v8_str(scope, "focus");
    for ctor_name in ["HTMLElement", "Element"] {
        let Some(proto) = prop_obj(scope, global, ctor_name)
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj)
        else {
            continue;
        };
        if !proto.has_own_property(scope, fk.into()).unwrap_or(false) {
            continue;
        }
        let Some(orig_fn) = prop_fn(scope, proto, "focus") else {
            continue;
        };
        let slot = alloc_patch_slot(scope, global, orig_fn.into());
        let wrapped =
            crate::webidl::dom::dom_wrap_sel::mk_fn(scope, cb_dialog_focus_guard, "focus", 0, slot);
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(wrapped.into(), true);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let _ = proto.define_property(scope, fk.into(), &desc);
        let _ = call_global(scope, global, "_markNative", &[wrapped.into()]);
        break;
    }
}
