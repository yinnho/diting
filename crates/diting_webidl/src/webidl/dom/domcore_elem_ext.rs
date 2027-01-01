//! Native `Element` interaction (`click`, `focus`, `blur`), Popover API,
//! `attachInternals`, and `dataset` `v8::Proxy`.

use crate::webidl::core::v8_helpers::rv_opt;
use v8::Local;

use super::domcore_elem_attr::{
    get_element_attr_native, has_element_attr_native, remove_element_attr_native,
    set_element_attr_native,
};
use super::domcore_elem_box::install_element_box_and_mutators;
use super::domcore_elem_query::install_element_aria_and_shadow;
use super::domcore_node::nid_i32;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_bool, idx_obj, idx_u32, priv_get, priv_get_fn, priv_get_obj,
    priv_get_val_obj, priv_set, prop_bool, prop_fn, prop_obj, prop_str_lossy, prop_u32, webidl_cb,
};
use crate::webidl::crypto::crypto_keys::{set_bool, set_str};
use crate::webidl::cssom::css_dom::{PRIV_DSM_CTOR, PRIV_DSM_KEY};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, alloc_patch_slot, make_native_fn, read_patch_slot,
};
use crate::webidl::html::htmlelem_core::def_own_hidden;
use crate::webidl::svg::svg_lists::reflect_get;
use crate::webidl::svg::svg_values::{set_num, svg_dacc, svg_dmth, svg_throw_dom};

const PRIV_DATASET_ELEM: &[u8] = b"diting#dataset_elem";
const PRIV_DATASET_CACHE: &[u8] = b"diting#dataset_cache";
const PRIV_DATASET_HANDLER: &[u8] = b"diting#g:dataset_handler";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_el_click, cb_el_focus, cb_el_blur, cb_popover_get, cb_popover_set, cb_show_popover,
    cb_hide_popover, cb_toggle_popover, cb_popover_timer, cb_attach_internals, cb_dataset_get,
    cb_ds_px_get, cb_ds_px_set, cb_ds_px_has, cb_ds_px_del, cb_ds_px_keys, cb_ds_px_gopd,
    cb_ds_px_def,
);

// ---------- click / focus / blur --------------------------------------------

/// If CDP `Page.setInterceptFileChooserDialog` is armed on `global` (stored in
/// private slot `diting#g:fcIntercept`), queue `{ mode, backendNodeId }` into
/// `diting#g:fcQueue` (capped at 64 entries) using the native `DomTree` dense
/// backend ID table and return `true` so the caller suppresses default activation.
pub(crate) fn record_file_chooser_if_intercepted(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if !priv_get(scope, global, b"diting#g:fcIntercept").is_some_and(|v| v.boolean_value(scope)) {
        return false;
    }
    let mk = v8_str(scope, "multiple");
    let multiple = call_method(scope, el, "hasAttribute", &[mk.into()])
        .is_some_and(|v| v.boolean_value(scope));
    let bid = crate::dom_wrapper::dom_node_nid(scope, el)
        .and_then(|nid| {
            crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.0.ensure_backend_id(diting_dom::NodeId::new(nid as u32), 1)
            })
            .flatten()
        })
        .unwrap_or(0);
    let queue = match priv_get(scope, global, b"diting#g:fcQueue").and_then(as_arr) {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            priv_set(scope, global, b"diting#g:fcQueue", a.into());
            a
        }
    };
    let len = queue.length();
    if len < 64 {
        let item = v8::Object::new(scope);
        let mode_v = v8_str(
            scope,
            if multiple {
                "selectMultiple"
            } else {
                "selectSingle"
            },
        );
        let bid_v = v8::Integer::new(scope, bid);
        set_prop(scope, item, "mode", mode_v.into());
        set_prop(scope, item, "backendNodeId", bid_v.into());
        queue.set_index(scope, len, item.into());
    }
    true
}

/// Pure-Rust check of form-control disabled state and `<input type="file">`
/// directly in `DomTree` via `IsolateFastPtrs`, avoiding JS `_isFormControlDisabled`,
/// `tagName`, and `getAttribute("type")` calls on every `el.click()`.
/// Returns `Some((is_disabled, is_file_input))` for native DOM elements.
pub(crate) fn click_dom_preflight_fast(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
) -> Option<(bool, bool)> {
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let id = diting_dom::NodeId::new(nid as u32);
        let node = rv.get(id)?;
        let diting_dom::NodeData::Element { name, attrs, .. } = &node.data else {
            return Some((false, false));
        };
        let loc = name.local.as_str();
        let is_ctrl = loc.eq_ignore_ascii_case("input")
            || loc.eq_ignore_ascii_case("button")
            || loc.eq_ignore_ascii_case("select")
            || loc.eq_ignore_ascii_case("textarea");
        if !is_ctrl {
            return Some((false, false));
        }
        let has_disabled = attrs
            .iter()
            .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "disabled");
        if has_disabled {
            return Some((true, false));
        }
        // Check ancestor `<fieldset disabled>` excluding its first `<legend>` child.
        let mut child_id = id;
        let mut cur = node.parent;
        let mut depth = 0usize;
        while let Some(pid) = cur {
            depth += 1;
            if depth > 256 {
                break;
            }
            let Some(pnode) = rv.get(pid) else {
                break;
            };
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
                // Find first direct element child with localName == "legend".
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
    })
    .flatten()
}

fn handle_file_input_click(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    if record_file_chooser_if_intercepted(scope, global, this) {
        return true;
    }
    let fc_gen = prop_obj(scope, global, "__ditingFileChooser")
        .and_then(|o| get_prop(scope, o, "gen"))
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .map(|n| n + 1.0)
        .unwrap_or(1.0);
    let now = prop_obj(scope, global, "Date")
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let rec = v8::Object::new(scope);
    set_prop(scope, rec, "el", this.into());
    set_num(scope, rec, "at", now);
    set_num(scope, rec, "gen", fc_gen);
    set_prop(scope, global, "__ditingFileChooser", rec.into());
    false
}

fn dispatch_el_click_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) {
    let ev_opt = super::uievent_api::create_click_mouse_event_direct(scope, global).or_else(|| {
        let me_ctor = prop_fn(scope, global, "MouseEvent")?;
        let init = v8::Object::new(scope);
        let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        let bk = crate::webidl::core::v8_util::istr(scope, b"bubbles");
        let ck = crate::webidl::core::v8_util::istr(scope, b"cancelable");
        let _ = init.set(scope, bk.into(), tr);
        let _ = init.set(scope, ck.into(), tr);
        let ct = crate::webidl::core::v8_util::istr(scope, b"click");
        let ev = me_ctor.new_instance(scope, &[ct.into(), init.into()])?;
        let fk = crate::webidl::core::v8_util::istr(scope, b"diting:from_el_click");
        let pk = v8::Private::for_api(scope, Some(fk));
        let _ = ev.set_private(scope, pk, tr);
        Some(ev)
    });
    if let Some(ev) = ev_opt {
        let _ = crate::native::event_target::dispatch_maybe_direct(scope, global, this, ev);
    }
}

webidl_cb!(fn cb_el_click(scope, args) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    // Fast-path for packed native DOM elements: skip DomTree preflight completely
    // for known non-control HTML tags (div/span/a/li/label/etc.), and use pure-Rust
    // disabled/file check + Hidden-Class-preserving `in_click_nids` RAII guard.
    if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
        && (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
        && nid >= 0
    {
        let tag_id = crate::dom_wrapper::dom_brand_tag_id(brand);
        let preflight = if tag_id != 0 && !matches!(tag_id, 9 | 10 | 12 | 15) {
            Some((false, false))
        } else {
            click_dom_preflight_fast(scope, nid)
        };
        if let Some((is_disabled, is_file)) = preflight {
            if is_disabled {
                return;
            }
            if is_file && handle_file_input_click(scope, global, this) {
                return;
            }
            let Some(_click_guard) = crate::dom_wrapper::try_push_in_click(scope, nid) else {
                return;
            };
            dispatch_el_click_event(scope, global, this);
            return;
        }
    }
    // Slow fallback for non-packed / proxy / custom objects.
    if call_global(scope, global, "_isFormControlDisabled", &[this.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let is_input = get_prop(scope, this, "tagName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "INPUT");
    if is_input {
        let tk = v8_str(scope, "type");
        let is_file = call_method(scope, this, "getAttribute", &[tk.into()])
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| s.to_rust_string_lossy(scope).eq_ignore_ascii_case("file"));
        if is_file && handle_file_input_click(scope, global, this) {
            return;
        }
    }
    if prop_bool(scope, this, "_ditingInClick") {
        return;
    }
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_ditingInClick", bt.into());
    {
        v8::tc_scope!(let tc, scope);
        dispatch_el_click_event(tc, global, this);
        set_bool(tc, this, "_ditingInClick", false);
        if tc.has_caught() {
            tc.rethrow();
        }
    }
});

struct FocusPreflight {
    connected: bool,
    inert: bool,
    disabled: bool,
    has_shadow_root: bool,
    is_label: bool,
    has_tabindex_attr: bool,
    focusable: bool,
    needs_ce_check: bool,
    is_text_entry: bool,
}

fn focus_dom_preflight_fast(scope: &mut v8::PinScope<'_, '_>, nid: i32) -> Option<FocusPreflight> {
    let mut pf = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let has_any_sr = h.0.has_shadow_roots();
        let rv = h.0.read_view();
        let doc_id = rv.document();
        let id = diting_dom::NodeId::new(nid as u32);
        let node = rv.get(id)?;
        let diting_dom::NodeData::Element { name, attrs, .. } = &node.data else {
            return None;
        };
        let loc = name.local.as_str();
        let has_attr = |k: &str| {
            attrs
                .iter()
                .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == k)
        };
        let get_attr = |k: &str| -> Option<&str> {
            attrs
                .iter()
                .find(|a| a.name.ns.is_empty() && a.name.local.as_str() == k)
                .map(|a| a.value.as_str())
        };
        let has_disabled = has_attr("disabled");
        let is_ctrl = loc.eq_ignore_ascii_case("input")
            || loc.eq_ignore_ascii_case("button")
            || loc.eq_ignore_ascii_case("select")
            || loc.eq_ignore_ascii_case("textarea");
        // Single fused upward walk computing `connected`, `[inert]` ancestry, and
        // `<fieldset disabled>` ancestry in one `DomReadView` pass.
        let mut connected = false;
        let mut inert = has_attr("inert");
        let mut disabled = has_disabled;
        let mut crossed_shadow = false;
        let mut child_id = id;
        let mut cur = node.parent;
        let mut hops = 0usize;
        loop {
            let pid = match cur {
                Some(p) => p,
                None if has_any_sr => match rv.shadow_host(child_id) {
                    Some(host) => {
                        crossed_shadow = true;
                        host
                    }
                    None => break,
                },
                None => break,
            };
            if pid == doc_id {
                connected = true;
                break;
            }
            hops += 1;
            if hops > 512 {
                connected = h.is_connected(nid);
                break;
            }
            let Some(pnode) = rv.get(pid) else {
                break;
            };
            if let diting_dom::NodeData::Element {
                name: pname,
                attrs: pattrs,
                ..
            } = &pnode.data
            {
                if !inert
                    && pattrs
                        .iter()
                        .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "inert")
                {
                    inert = true;
                }
                if !crossed_shadow
                    && !disabled
                    && is_ctrl
                    && pname.local.as_str().eq_ignore_ascii_case("fieldset")
                    && pattrs
                        .iter()
                        .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "disabled")
                {
                    let mut first_legend = None;
                    let mut fc = pnode.first_child;
                    while let Some(cid) = fc {
                        let Some(cn) = rv.get(cid) else { break };
                        if let diting_dom::NodeData::Element { name: cname, .. } = &cn.data
                            && cname.local.as_str().eq_ignore_ascii_case("legend")
                        {
                            first_legend = Some(cid);
                            break;
                        }
                        fc = cn.next_sibling;
                    }
                    if first_legend != Some(child_id) {
                        disabled = true;
                    }
                }
            }
            child_id = pid;
            cur = pnode.parent;
        }
        let has_shadow_root = has_any_sr && rv.shadow_root(id).is_some();
        let is_label = loc == "label";
        let has_tabindex_attr = has_attr("tabindex");
        let (focusable, needs_ce_check) = if disabled
            || (loc == "input"
                && get_attr("type").is_some_and(|t| t.trim().eq_ignore_ascii_case("hidden")))
        {
            (false, false)
        } else if get_attr("tabindex").is_some_and(|ti| {
            ti.trim_matches(['\t', '\n', '\x0c', '\r', ' '])
                .parse::<i32>()
                .is_ok()
        }) {
            (true, false)
        } else {
            match loc {
                "button" | "input" | "select" | "textarea" | "iframe" | "summary" | "embed"
                | "object" => (true, false),
                "a" | "area" => (has_attr("href"), !has_attr("href")),
                "audio" | "video" => (has_attr("controls"), !has_attr("controls")),
                _ => {
                    if get_attr("contenteditable").is_some_and(|v| !v.eq_ignore_ascii_case("false"))
                    {
                        (true, false)
                    } else {
                        (false, true)
                    }
                }
            }
        };
        let is_text_entry = if loc.eq_ignore_ascii_case("textarea") {
            true
        } else if loc.eq_ignore_ascii_case("input") {
            let t = get_attr("type").unwrap_or("text");
            !(t.eq_ignore_ascii_case("button")
                || t.eq_ignore_ascii_case("submit")
                || t.eq_ignore_ascii_case("reset")
                || t.eq_ignore_ascii_case("image")
                || t.eq_ignore_ascii_case("checkbox")
                || t.eq_ignore_ascii_case("radio")
                || t.eq_ignore_ascii_case("range")
                || t.eq_ignore_ascii_case("color")
                || t.eq_ignore_ascii_case("file")
                || t.eq_ignore_ascii_case("hidden"))
        } else {
            get_attr("contenteditable").is_some_and(|v| {
                let t = v.trim();
                t.is_empty()
                    || t.eq_ignore_ascii_case("true")
                    || t.eq_ignore_ascii_case("plaintext-only")
            })
        };
        Some(FocusPreflight {
            connected,
            inert,
            disabled,
            has_shadow_root,
            is_label,
            has_tabindex_attr,
            focusable,
            needs_ce_check,
            is_text_entry,
        })
    })
    .flatten()?;
    if !pf.connected {
        pf.connected = crate::dom_wrapper::wrapper_is_in_live_iframe(scope, nid);
    }
    Some(pf)
}

fn dispatch_focus_family_direct<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'a, v8::Object>,
    rel: Local<'a, v8::Value>,
) {
    for (ev_type, bubbles) in [(b"focus".as_slice(), false), (b"focusin".as_slice(), true)] {
        let ev_opt = super::uievent_api::create_focus_event_direct(
            scope, global, ev_type, bubbles, true, rel,
        )
        .or_else(|| {
            let fe_ctor = prop_fn(scope, global, "FocusEvent")?;
            let init = v8::Object::new(scope);
            set_bool(scope, init, "bubbles", bubbles);
            set_bool(scope, init, "composed", true);
            set_prop(scope, init, "relatedTarget", rel);
            let ft = crate::webidl::core::v8_util::istr(scope, ev_type);
            fe_ctor.new_instance(scope, &[ft.into(), init.into()])
        });
        if let Some(ev) = ev_opt {
            let _ = crate::native::event_target::dispatch_maybe_direct(scope, global, this, ev);
        }
    }
}

webidl_cb!(fn cb_el_focus(scope, args) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    // fast-path: non-packed / custom objects fall through to the JS fallback branch below.
    let fast_nid = crate::dom_wrapper::dom_node_nid_and_brand_fast(this)
        .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, this))
        .filter(|&(nid, brand)| nid >= 0 && (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0)
        .map(|(nid, _)| nid);
    let fast_pf = fast_nid.and_then(|nid| focus_dom_preflight_fast(scope, nid));
    if let Some(ref pf) = fast_pf {
        let is_inert = pf.inert
            || (crate::webidl::html::html_dialog::has_any_modal_dialog_ever()
                && crate::webidl::html::html_dialog::is_element_inert_by_modal_dialog(
                    scope, global, this,
                ));
        if is_inert {
            // HTML §4.10.4: `label.focus()` forwards focus to its labeled control
            // even when the `<label>` itself is inert, provided the control is not inert.
            if pf.is_label
                && !pf.has_tabindex_attr
                && let Some(ctrl) = prop_obj(scope, this, "control")
                && !crate::webidl::html::html_dialog::is_element_inert(scope, global, ctrl)
            {
                let _ = call_method(scope, ctrl, "focus", &[]);
            }
            return;
        }
        if !pf.connected || pf.disabled {
            return;
        }
        if pf.has_shadow_root
            && let Some(sr) = crate::webidl::html::html_dialog::shadow_root_delegates(scope, this)
        {
            if let Some(target) =
                crate::webidl::html::html_dialog::resolve_focus_delegate(scope, global, sr, 0)
            {
                let _ = call_method(scope, target, "focus", &[args.get(0)]);
            }
            return;
        }
        if pf.is_label {
            let is_hidden = prop_obj(scope, this, "style")
                .and_then(|st| get_prop(scope, st, "display"))
                .map(|v| v.to_rust_string_lossy(scope))
                .is_some_and(|d| d.eq_ignore_ascii_case("none"));
            if !pf.focusable || is_hidden {
                if let Some(ctrl) = prop_obj(scope, this, "control") {
                    let _ = call_method(scope, ctrl, "focus", &[args.get(0)]);
                }
                return;
            }
        } else if !pf.focusable
            && (!pf.needs_ce_check || !prop_bool(scope, this, "isContentEditable"))
        {
            return;
        }
    } else {
        if crate::webidl::html::html_dialog::is_element_inert(scope, global, this) {
            let is_label = prop_str_lossy(scope, this, "localName").as_deref() == Some("label");
            if is_label
                && !crate::webidl::svg::svg_values::el_has_attr(scope, this, "tabindex")
                && let Some(ctrl) = prop_obj(scope, this, "control")
                && !crate::webidl::html::html_dialog::is_element_inert(scope, global, ctrl)
            {
                let _ = call_method(scope, ctrl, "focus", &[]);
            }
            return;
        }
        if !prop_bool(scope, this, "isConnected") {
            return;
        }
        if call_global(scope, global, "_isFormControlDisabled", &[this.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            return;
        }
        if let Some(sr) = crate::webidl::html::html_dialog::shadow_root_delegates(scope, this) {
            if let Some(target) =
                crate::webidl::html::html_dialog::resolve_focus_delegate(scope, global, sr, 0)
            {
                let _ = call_method(scope, target, "focus", &[args.get(0)]);
            }
            return;
        }
        if prop_str_lossy(scope, this, "localName").as_deref() == Some("label") {
            let tk = v8_str(scope, "tabindex");
            let has_valid_tabindex = call_method(scope, this, "getAttribute", &[tk.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .is_some_and(|s| {
                    let t = s.trim_start_matches([' ', '\t', '\n', '\x0c', '\r']);
                    let rest = t
                        .strip_prefix('-')
                        .or_else(|| t.strip_prefix('+'))
                        .unwrap_or(t);
                    rest.chars().next().is_some_and(|c| c.is_ascii_digit())
                });
            let is_hidden = prop_obj(scope, this, "style")
                .and_then(|st| get_prop(scope, st, "display"))
                .map(|v| v.to_rust_string_lossy(scope))
                .is_some_and(|d| d.eq_ignore_ascii_case("none"));
            if !has_valid_tabindex || is_hidden {
                if let Some(ctrl) = prop_obj(scope, this, "control") {
                    let _ = call_method(scope, ctrl, "focus", &[args.get(0)]);
                }
                return;
            }
        }
        if !crate::webidl::html::html_dialog::elem_focusability(scope, this).0 {
            return;
        }
    }
    let opt_arg = args.get(0);
    let explicit_fv = if args.length() > 0 && opt_arg.is_object() && !opt_arg.is_null() {
        as_obj(opt_arg)
            .and_then(|o| get_prop(scope, o, "focusVisible"))
            .filter(|v| !v.is_undefined())
            .map(|v| v.boolean_value(scope))
    } else {
        None
    };

    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:tiFocused", this.into());
    let prev_focused_raw =
        crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:focused");
    if prev_focused_raw.is_some_and(|v| v.strict_equals(this.into())) {
        if let (Some(fv), Some(nid)) = (
            explicit_fv,
            fast_nid.or_else(|| crate::dom_wrapper::dom_node_nid(scope, this)),
        ) {
            let wk = if !fv { -2 } else { -1 };
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                d.set_focus_visible(nid, true, fv, wk)
            });
        }
        return;
    }
    let prev_state: (i32, bool, bool) =
        crate::dom_direct::with_dom_tree_ref(scope, |d| d.focus_state())
            .unwrap_or((-1, false, true));
    let prev_focused = prev_focused_raw.filter(|v| v.boolean_value(scope));
    if let Some(prev) = prev_focused {
        let _ = call_global(scope, global, "_fireBlurFamily", &[prev, this.into()]);
        let still_conn = fast_nid
            .map(|nid| {
                crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.is_connected(nid))
                    .unwrap_or(false)
                    || crate::dom_wrapper::wrapper_is_in_live_iframe(scope, nid)
            })
            .unwrap_or_else(|| prop_bool(scope, this, "isConnected"));
        if !still_conn
            || crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:focused")
                .is_some_and(|v| v.is_object() && !v.is_null())
        {
            return;
        }
    }
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:focused", this.into());
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:clickTarget", this.into());
    crate::webidl::html::html_input_sanitize::record_focus_baseline(scope, this);
    let is_te = fast_pf
        .as_ref()
        .map(|pf| pf.is_text_entry)
        .unwrap_or_else(|| crate::webidl::cssom::adopted_sheets::is_text_entry_element(scope, this));
    if let Some(nid) = fast_nid.or_else(|| crate::dom_wrapper::dom_node_nid(scope, this)) {
        // Atomically set focused_node + :focus-visible state BEFORE synchronously
        // dispatching `focus` and `focusin` (single DomTree mutation + epoch bump!).
        let visible = match explicit_fv {
            Some(v) => v,
            None => {
                if prev_state.0 == nid {
                    prev_state.1 || is_te
                } else {
                    is_te || prev_state.2
                }
            }
        };
        let wk = if explicit_fv == Some(false) { -2 } else { -1 };
        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
            d.set_focus_visible(nid, true, visible, wk)
        });
    }

    if is_te && super::dom_wrap_sel::sel_start_get(scope, this).is_none() {
        let vlen = get_prop(scope, this, "value")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.length() as u32)
            .unwrap_or(0);
        super::dom_wrap_sel::sel_start_set(scope, this, vlen);
        super::dom_wrap_sel::sel_end_set(scope, this, vlen);
        crate::webidl::html::html_controls::note_explicit_sel_write(scope, this);
        let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
    }
    let rel = prev_focused.unwrap_or_else(|| v8::null(scope).into());
    dispatch_focus_family_direct(scope, global, this, rel);
    let prevent = args.length() > 0
        && as_obj(opt_arg)
            .and_then(|o| get_prop(scope, o, "preventScroll"))
            .is_some_and(|v| v.boolean_value(scope));
    if !prevent {
        v8::tc_scope!(let tc, scope);
        super::domcore_elem_scroll::fast_walk::scroll_into_view_for_focus(tc, global, this);
    }
});

webidl_cb!(fn cb_el_blur(scope, args) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:tiFocused")
        .is_some_and(|v| v.strict_equals(this.into()))
    {
        let nv = v8::null(scope).into();
        crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:tiFocused", nv);
    }
    if crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:focused").is_some_and(|v| v.strict_equals(this.into())) {
        let _ = call_global(scope, global, "_fireBlurFamily", &[this.into()]);
    }
});

// ---------- Popover API -----------------------------------------------------

fn find_popover_attr_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::String>, Local<'s, v8::Value>)> {
    let pk = v8_str(scope, "popover");
    let v = call_method(scope, el, "getAttribute", &[pk.into()])?;
    if !v.is_null() {
        return Some((pk, v));
    }
    let nid_i = nid_i32(scope, el)?;
    let names = crate::dom_direct::with_dom_tree_ref(scope, |h| h.attribute_names(nid_i))
        .unwrap_or_default();
    let name = names
        .into_iter()
        .find(|n| n.eq_ignore_ascii_case("popover"))?;
    let nv = v8_str(scope, &name);
    let hit = call_method(scope, el, "getAttribute", &[nv.into()])?;
    (!hit.is_null()).then_some((nv, hit))
}

fn is_popover_showing(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    get_prop(scope, el, "_popoverState")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "showing")
}

fn check_popover_validity(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    expected_showing: bool,
) -> Option<bool> {
    if get_prop(scope, el, "popover").is_none_or(|v| v.is_null()) {
        svg_throw_dom(
            scope,
            "Not supported on elements that don't have a valid value for the popover attribute",
            "NotSupportedError",
        );
        return None;
    }
    let showing = get_prop(scope, el, "_popoverState")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| s.to_rust_string_lossy(scope) == "showing");
    if (expected_showing && !showing) || (!expected_showing && showing) {
        return Some(false);
    }
    if !prop_bool(scope, el, "isConnected") {
        svg_throw_dom(
            scope,
            "Invalid on popover elements which aren't connected",
            "InvalidStateError",
        );
        return None;
    }
    Some(true)
}

fn make_pop_toggle_ev<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ev_type: &str,
    old_s: &str,
    new_s: &str,
    cancelable: bool,
) -> Option<Local<'s, v8::Object>> {
    let te = prop_fn(scope, global, "ToggleEvent")?;
    let init = v8::Object::new(scope);
    set_str(scope, init, "oldState", old_s);
    set_str(scope, init, "newState", new_s);
    if cancelable {
        set_bool(scope, init, "cancelable", true);
    }
    let tv = v8_str(scope, ev_type);
    te.new_instance(scope, &[tv.into(), init.into()])
}

fn bump_popover_toggle_gen(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> u32 {
    let cur = prop_u32(scope, el, "_popoverToggleGen").unwrap_or(0);
    let next = cur.wrapping_add(1).max(1);
    let nv = v8::Integer::new_from_unsigned(scope, next);
    def_own_hidden(scope, el, "_popoverToggleGen", nv.into());
    next
}

fn schedule_popover_toggle(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    opening: bool,
) {
    let gen_id = bump_popover_toggle_gen(scope, el);
    let arr = v8::Array::new(scope, 3);
    arr.set_index(scope, 0, el.into());
    let bv = v8::Boolean::new(scope, opening);
    arr.set_index(scope, 1, bv.into());
    let gv = v8::Integer::new_from_unsigned(scope, gen_id);
    arr.set_index(scope, 2, gv.into());
    if let Some(cb) = v8::Function::builder_raw(cb_popover_timer)
        .data(arr.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

webidl_cb!(fn cb_popover_timer(scope, args) -> Option<()> {
    let arr = as_arr(args.data())?;
    let el = idx_obj(scope, arr, 0)?;
    let expected_gen = idx_u32(scope, arr, 2).unwrap_or(0);
    let cur_gen = prop_u32(scope, el, "_popoverToggleGen").unwrap_or(0);
    if expected_gen != 0 && cur_gen != expected_gen {
        return None;
    }
    let opening = idx_bool(scope, arr, 1);
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    let (o, n) = if opening {
        ("closed", "open")
    } else {
        ("open", "closed")
    };
    if let Some(ev) = make_pop_toggle_ev(tc, global, "toggle", o, n, false) {
        let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
    }
});

fn sync_popover_open(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    open: bool,
) {
    if let Some(nid_i) = nid_i32(scope, el) {
        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.set_popover_open(nid_i, open));
    }
    crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
}

pub(crate) fn popover_type_maybe_changed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    prev_type: Local<'_, v8::Value>,
) {
    let new_type = get_prop(scope, el, "popover").unwrap_or_else(|| v8::null(scope).into());
    let showing = is_popover_showing(scope, el);
    if showing && !prev_type.strict_equals(new_type) {
        if let Some(bev) =
            make_pop_toggle_ev(scope, global, "beforetoggle", "open", "closed", false)
        {
            let _ = call_method(scope, el, "dispatchEvent", &[bev.into()]);
        }
        let hs = v8_str(scope, "hidden");
        def_own_hidden(scope, el, "_popoverState", hs.into());
        crate::webidl::html::html_dialog::remove_open_closeable(scope, global, el);
        sync_popover_open(scope, global, el, false);
        schedule_popover_toggle(scope, global, el, false);
    } else if !showing && new_type.is_null() && !prev_type.is_null() {
        let _ = bump_popover_toggle_gen(scope, el);
    }
}

webidl_cb!(fn cb_popover_get(scope, args, mut rv) {
    let Some((_, raw)) = find_popover_attr_key(scope, args.this()) else {
        rv.set_null();
        return;
    };
    let s = raw
        .to_string(scope)
        .map(|x| x.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    let out = match s.as_str() {
        "auto" | "hint" | "manual" => s.as_str(),
        "" => "auto",
        _ => "manual",
    };
    rv.set(v8_str(scope, out).into());
});

webidl_cb!(fn cb_popover_set(scope, args) -> Option<()> {
    let (this, v) = (args.this(), args.get(0));
    if v.is_null_or_undefined() {
        if let Some((k, _)) = find_popover_attr_key(scope, this) {
            let _ = call_method(scope, this, "removeAttribute", &[k.into()]);
        }
        return None;
    }
    let vs = v.to_string(scope)?;
    let pk = v8_str(scope, "popover");
    let _ = call_method(scope, this, "setAttribute", &[pk.into(), vs.into()]);
});

webidl_cb!(fn cb_show_popover(scope, args) {
    let this = args.this();
    if check_popover_validity(scope, this, false) != Some(true) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(bev) = make_pop_toggle_ev(scope, global, "beforetoggle", "closed", "open", true)
        && !call_method(scope, this, "dispatchEvent", &[bev.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            return;
        }
    if check_popover_validity(scope, this, false) != Some(true) {
        return;
    }
    let sh = v8_str(scope, "showing");
    def_own_hidden(scope, this, "_popoverState", sh.into());
    let is_auto = get_prop(scope, this, "popover")
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "auto");
    if is_auto {
        crate::webidl::html::html_dialog::push_open_closeable(scope, global, this);
    }
    sync_popover_open(scope, global, this, true);
    schedule_popover_toggle(scope, global, this, true);
});

webidl_cb!(fn cb_hide_popover(scope, args) {
    let this = args.this();
    if check_popover_validity(scope, this, true) != Some(true) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(bev) = make_pop_toggle_ev(scope, global, "beforetoggle", "open", "closed", false) {
        let _ = call_method(scope, this, "dispatchEvent", &[bev.into()]);
    }
    let hd = v8_str(scope, "hidden");
    def_own_hidden(scope, this, "_popoverState", hd.into());
    crate::webidl::html::html_dialog::remove_open_closeable(scope, global, this);
    sync_popover_open(scope, global, this, false);
    schedule_popover_toggle(scope, global, this, false);
});

webidl_cb!(fn cb_toggle_popover(scope, args, mut rv) {
    let this = args.this();
    let mut force = args.get(0);
    if let Some(oo) = as_obj(force) {
        force = get_prop(scope, oo, "force").unwrap_or_else(|| v8::undefined(scope).into());
    }
    let showing = is_popover_showing(scope, this);
    if showing && (force.is_null_or_undefined() || force.is_false()) {
        if call_method(scope, this, "hidePopover", &[]).is_none() {
            return;
        }
    } else if (force.is_null_or_undefined() || force.is_true())
        && call_method(scope, this, "showPopover", &[]).is_none()
    {
        return;
    }
    rv.set_bool(is_popover_showing(scope, this));
});

// ---------- attachInternals & dataset Proxy ---------------------------------

webidl_cb!(fn cb_attach_internals(scope, args, mut rv) {
    use super::custom_elements::ce_registry_store as ce_store;
    let (this, global) = (args.this(), scope.get_current_context().global(scope));
    let has_def = ce_store::ce_store_has_any_defs(scope)
        && (nid_i32(scope, this).is_some_and(|nid| {
            crate::dom_wrapper::with_fast_realm(scope, |st| {
                st.ce_registries.borrow().node_defs.contains_key(&nid)
            })
            .unwrap_or(false)
        }) || prop_obj(scope, global, "customElements")
            .and_then(|ce| ce_store::ce_registry_id_existing(scope, ce))
            .and_then(|rid| {
                let ln =
                    get_prop(scope, this, "localName").unwrap_or_else(|| v8_str(scope, "").into());
                ce_store::ce_get_ctor_by_v8_name(scope, rid, ln)
            })
            .is_some());
    if !has_def {
        svg_throw_dom(
            scope,
            "Failed to execute 'attachInternals' on 'HTMLElement': Unable to attach ElementInternals to non-custom elements.",
            "NotSupportedError",
        );
        return;
    }
    let isk = v8_str(scope, "is");
    if call_method(scope, this, "getAttribute", &[isk.into()])
        .is_some_and(|v| v.boolean_value(scope))
    {
        svg_throw_dom(
            scope,
            "Failed to execute 'attachInternals' on 'HTMLElement': Unable to attach ElementInternals to a customized built-in element.",
            "NotSupportedError",
        );
        return;
    }
    if prop_bool(scope, this, "_internalsAttached") {
        svg_throw_dom(
            scope,
            "Failed to execute 'attachInternals' on 'HTMLElement': ElementInternals for the specified element was already attached.",
            "NotSupportedError",
        );
        return;
    }
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_internalsAttached", bt.into());
    if let Some(ei_ctor) = prop_fn(scope, global, "ElementInternals") {
        rv_opt(&mut rv, ei_ctor.new_instance(scope, &[this.into()]));
    }
});

/// HTML §3.2.6.6: only ASCII uppercase `A..=Z` converts to `'-' + lower`;
/// non-ASCII code points pass through unchanged.
fn camel_to_data_attr(k: &str) -> String {
    let mut out = String::with_capacity(5 + k.len() + 4);
    out.push_str("data-");
    for c in k.chars() {
        if c.is_ascii_uppercase() {
            out.push('-');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn data_attr_to_camel(attr: &str) -> String {
    let rest = &attr[5..];
    let mut out = String::with_capacity(rest.len());
    let mut it = rest.chars().peekable();
    while let Some(c) = it.next() {
        if c == '-'
            && let Some(&nx) = it.peek()
            && nx.is_ascii_lowercase()
        {
            out.push(nx.to_ascii_uppercase());
            it.next();
            continue;
        }
        out.push(c);
    }
    out
}

fn has_hyphen_ascii_lower(s: &str) -> bool {
    let bytes = s.as_bytes();
    (0..bytes.len().saturating_sub(1))
        .any(|i| bytes[i] == b'-' && bytes[i + 1].is_ascii_lowercase())
}

fn validate_dataset_key(scope: &mut v8::PinScope<'_, '_>, key_str: &str) -> Option<String> {
    if has_hyphen_ascii_lower(key_str) {
        svg_throw_dom(
            scope,
            "Failed to set a named property on 'DOMStringMap': property name cannot contain a hyphen followed by a lowercase ASCII letter.",
            "SyntaxError",
        );
        return None;
    }
    let an = camel_to_data_attr(key_str);
    if an
        .bytes()
        .any(|b| b <= 0x20 || matches!(b, b'"' | b'\'' | b'>' | b'/' | b'=' | b'<' | b'&' | 0x7f))
    {
        svg_throw_dom(
            scope,
            "Failed to set a named property on 'DOMStringMap': not a valid XML Name.",
            "InvalidCharacterError",
        );
        return None;
    }
    Some(an)
}

fn ds_elem<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_val_obj(scope, target, PRIV_DATASET_ELEM)
}

fn ds_get_attr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if nid_i32(scope, el).is_some() {
        get_element_attr_native(scope, global, el, attr)
    } else {
        call_method(scope, el, "getAttribute", &[attr])
    }
}

fn ds_has_attr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr: Local<'_, v8::Value>,
) -> bool {
    if nid_i32(scope, el).is_some() {
        has_element_attr_native(scope, global, el, attr)
    } else {
        call_method(scope, el, "getAttribute", &[attr]).is_some_and(|x| !x.is_null())
    }
}

fn ds_set_attr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr: Local<'_, v8::Value>,
    val: Local<'_, v8::Value>,
) -> bool {
    if nid_i32(scope, el).is_some() {
        v8::tc_scope!(let tc, scope);
        set_element_attr_native(tc, global, el, attr, val);
        if tc.has_caught() {
            tc.rethrow();
            return false;
        }
        true
    } else {
        call_method(scope, el, "setAttribute", &[attr, val]).is_some()
    }
}

fn ds_rm_attr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr: Local<'_, v8::Value>,
) -> bool {
    if nid_i32(scope, el).is_some() {
        v8::tc_scope!(let tc, scope);
        remove_element_attr_native(tc, global, el, attr);
        if tc.has_caught() {
            tc.rethrow();
            return false;
        }
        true
    } else {
        call_method(scope, el, "removeAttribute", &[attr]).is_some()
    }
}

#[inline]
fn try_ds_px_get_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
    ks: Local<'_, v8::String>,
) -> Option<Option<Local<'s, v8::Value>>> {
    let (nid, brand) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)?;
    if nid < 0
        || (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0
        || crate::dom_wrapper::has_surrogate_attrs(scope)
    {
        return None;
    }
    let mut kbuf = [0u8; 48];
    let k_ascii = crate::dom_wrapper::v8_str_ascii_fast(scope, ks, &mut kbuf)?;
    if has_hyphen_ascii_lower(k_ascii) {
        return Some(None);
    }
    let mut abuf = [0u8; 104];
    abuf[..5].copy_from_slice(b"data-");
    let mut alen = 5usize;
    for &b in k_ascii.as_bytes() {
        if b.is_ascii_uppercase() {
            abuf[alen] = b'-';
            abuf[alen + 1] = b.to_ascii_lowercase();
            alen += 2;
        } else {
            abuf[alen] = b;
            alen += 1;
        }
    }
    let an = std::str::from_utf8(&abuf[..alen]).ok()?;
    let (mut vbuf, mut vlen, mut vheap) = ([0u8; 64], None, None);
    let hit = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        h.0.with_node(diting_dom::NodeId::new(nid as u32), |n| {
            let val = n.get_attribute_ns("", an)?;
            if val.len() <= vbuf.len() {
                vbuf[..val.len()].copy_from_slice(val.as_bytes());
                vlen = Some(val.len());
            } else {
                vheap = Some(val.to_string());
            }
            Some(())
        })
        .flatten()
        .is_some()
    })?;
    if !hit {
        return Some(None);
    }
    let s_v = if let Some(len) = vlen {
        v8_str(scope, std::str::from_utf8(&vbuf[..len]).unwrap_or(""))
    } else {
        v8_str(scope, vheap.as_deref().unwrap_or(""))
    };
    Some(Some(s_v.into()))
}

webidl_cb!(fn cb_ds_px_get(scope, args, mut rv) {
    let (target, k, receiver) = (args.get(0), args.get(1), args.get(2));
    if let Ok(ks) = Local::<v8::String>::try_from(k)
        && let Some(el) = ds_elem(scope, target)
    {
        if let Some(res) = try_ds_px_get_fast(scope, el, ks) {
            if let Some(v) = res {
                rv.set(v);
                return;
            }
        } else {
            let global = scope.get_current_context().global(scope);
            let key_str = ks.to_rust_string_lossy(scope);
            if !has_hyphen_ascii_lower(&key_str) {
                let attr = v8_str(scope, &camel_to_data_attr(&key_str));
                if let Some(v) = ds_get_attr(scope, global, el, attr.into()).filter(|x| !x.is_null()) {
                    rv.set(v);
                    return;
                }
            }
        }
    }
    if let Some(to) = as_obj(target) {
        let global = scope.get_current_context().global(scope);
        rv_opt(&mut rv, reflect_get(scope, global, to, k, receiver));
    }
});

webidl_cb!(fn cb_ds_px_set(scope, args, mut rv) {
    let target = args.get(0);
    let k = args.get(1);
    let v = args.get(2);
    let global = scope.get_current_context().global(scope);
    if !k.is_string() {
        if let Some(refl) = prop_obj(scope, global, "Reflect") {
            rv_opt(&mut rv, call_method(scope, refl, "set", &[target, k, v, args.get(3)]));
        }
        return;
    }
    if let (Some(el), Some(ks), Some(vs)) = (
        ds_elem(scope, target),
        k.to_string(scope),
        v.to_string(scope),
    ) {
        let key_str = ks.to_rust_string_lossy(scope);
        let Some(an) = validate_dataset_key(scope, &key_str) else {
            return;
        };
        let attr = v8_str(scope, &an);
        if !ds_set_attr(scope, global, el, attr.into(), vs.into()) {
            return;
        }
        rv.set_bool(true);
    }
});

webidl_cb!(fn cb_ds_px_def(scope, args, mut rv) {
    let target = args.get(0);
    let k = args.get(1);
    let desc_v = args.get(2);
    let global = scope.get_current_context().global(scope);
    if !k.is_string() {
        if let Some(refl) = prop_obj(scope, global, "Reflect") {
            rv_opt(
                &mut rv,
                call_method(scope, refl, "defineProperty", &[target, k, desc_v]),
            );
        }
        return;
    }
    let (Some(el), Some(desc)) = (ds_elem(scope, target), as_obj(desc_v)) else {
        rv.set_bool(false);
        return;
    };
    let has_get = get_prop(scope, desc, "get").is_some_and(|v| !v.is_undefined());
    let has_set = get_prop(scope, desc, "set").is_some_and(|v| !v.is_undefined());
    if has_get || has_set {
        rv.set_bool(false);
        return;
    }
    let Some(ks) = k.to_string(scope) else {
        return;
    };
    let key_str = ks.to_rust_string_lossy(scope);
    let Some(an) = validate_dataset_key(scope, &key_str) else {
        return;
    };
    let val = get_prop(scope, desc, "value").unwrap_or_else(|| v8::undefined(scope).into());
    let Some(vs) = val.to_string(scope) else {
        return;
    };
    let attr = v8_str(scope, &an);
    if !ds_set_attr(scope, global, el, attr.into(), vs.into()) {
        return;
    }
    rv.set_bool(true);
});

webidl_cb!(fn cb_ds_px_has(scope, args, mut rv) {
    let target = args.get(0);
    let k = args.get(1);
    let global = scope.get_current_context().global(scope);
    if k.is_string()
        && let (Some(el), Some(ks)) = (ds_elem(scope, target), k.to_string(scope))
    {
        let key_str = ks.to_rust_string_lossy(scope);
        if !has_hyphen_ascii_lower(&key_str) {
            let an = camel_to_data_attr(&key_str);
            let attr = v8_str(scope, &an);
            if ds_has_attr(scope, global, el, attr.into()) {
                rv.set_bool(true);
                return;
            }
        }
    }
    let ok = prop_obj(scope, global, "Reflect")
        .and_then(|r| call_method(scope, r, "has", &[target, k]))
        .is_some_and(|x| x.boolean_value(scope));
    rv.set_bool(ok);
});

webidl_cb!(fn cb_ds_px_del(scope, args, mut rv) {
    let target = args.get(0);
    let k = args.get(1);
    let global = scope.get_current_context().global(scope);
    if !k.is_string() {
        if let Some(refl) = prop_obj(scope, global, "Reflect") {
            rv_opt(&mut rv, call_method(scope, refl, "deleteProperty", &[target, k]));
        }
        return;
    }
    if let (Some(el), Some(ks)) = (ds_elem(scope, target), k.to_string(scope)) {
        let key_str = ks.to_rust_string_lossy(scope);
        if has_hyphen_ascii_lower(&key_str) {
            rv.set_bool(true);
            return;
        }
        let an = camel_to_data_attr(&key_str);
        let attr = v8_str(scope, &an);
        if !ds_rm_attr(scope, global, el, attr.into()) {
            return;
        }
        rv.set_bool(true);
    }
});

webidl_cb!(fn cb_ds_px_keys(scope, args, mut rv) {
    let out = v8::Array::new(scope, 0);
    if let Some(el) = ds_elem(scope, args.get(0))
        && let Some(nid_i) = nid_i32(scope, el)
    {
        let names = crate::dom_direct::with_dom_tree_ref(scope, |h| h.attribute_names(nid_i))
            .unwrap_or_default();
        let mut oi = 0u32;
        for s in names {
            if let Some(rest) = s.strip_prefix("data-")
                && !rest.bytes().any(|b| b.is_ascii_uppercase())
            {
                let cv = v8_str(scope, &data_attr_to_camel(&s));
                out.set_index(scope, oi, cv.into());
                oi += 1;
            }
        }
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_ds_px_gopd(scope, args, mut rv) {
    let target = args.get(0);
    let k = args.get(1);
    let global = scope.get_current_context().global(scope);
    if k.is_string()
        && let (Some(el), Some(ks)) = (ds_elem(scope, target), k.to_string(scope))
    {
        let key_str = ks.to_rust_string_lossy(scope);
        if !has_hyphen_ascii_lower(&key_str) {
            let an = camel_to_data_attr(&key_str);
            let attr = v8_str(scope, &an);
            if let Some(v) = ds_get_attr(scope, global, el, attr.into()).filter(|x| !x.is_null()) {
                let d = v8::Object::new(scope);
                set_prop(scope, d, "value", v);
                set_bool(scope, d, "writable", true);
                set_bool(scope, d, "enumerable", true);
                set_bool(scope, d, "configurable", true);
                rv.set(d.into());
                return;
            }
        }
    }
    if let Some(refl) = prop_obj(scope, global, "Reflect") {
        rv_opt(&mut rv, call_method(scope, refl, "getOwnPropertyDescriptor", &[target, k]));
    }
});

// data slot: `shared_handler_obj`
webidl_cb!(fn cb_dataset_get(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    if let Some(ds) = priv_get(scope, this, PRIV_DATASET_CACHE).filter(|v| !v.is_null_or_undefined())
    {
        rv.set(ds);
        return None;
    }
    let elem_global = if let Some(c) = this.get_creation_context(scope) {
        c.global(scope)
    } else {
        scope.get_current_context().global(scope)
    };
    let handler = priv_get_obj(scope, elem_global, PRIV_DATASET_HANDLER)
        .or_else(|| read_patch_slot(scope, args.data()).and_then(as_obj))?;
    let dsm_ctor = priv_get_fn(scope, elem_global, PRIV_DSM_CTOR)
        .or_else(|| prop_fn(scope, elem_global, "DOMStringMap"))?;
    let key = priv_get(scope, elem_global, PRIV_DSM_KEY)
        .or_else(|| get_prop(scope, elem_global, "_domStringMapKey"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let target = dsm_ctor.new_instance(scope, &[key])?;
    priv_set(scope, target, PRIV_DATASET_ELEM, this.into());
    if let Some(px) = crate::webidl::core::dispatch::new_platform_proxy(scope, target, handler) {
        priv_set(scope, this, PRIV_DATASET_CACHE, px.into());
        rv.set(px.into());
    }
});

pub(crate) fn install_element_ext(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ep: Local<'_, v8::Object>,
) {
    svg_dmth(scope, ep, "click", 0, cb_el_click, None);
    svg_dmth(scope, ep, "focus", 0, cb_el_focus, None);
    svg_dmth(scope, ep, "blur", 0, cb_el_blur, None);
    svg_dacc(
        scope,
        ep,
        "popover",
        cb_popover_get,
        Some(cb_popover_set),
        None,
    );
    svg_dmth(scope, ep, "showPopover", 0, cb_show_popover, None);
    svg_dmth(scope, ep, "hidePopover", 0, cb_hide_popover, None);
    svg_dmth(scope, ep, "togglePopover", 0, cb_toggle_popover, None);
    svg_dmth(scope, ep, "attachInternals", 0, cb_attach_internals, None);

    // dataset Proxy infrastructure
    let h = v8::Object::new(scope);
    for (tn, arity, cb) in [
        ("get", 3, cb_ds_px_get as RawCb),
        ("set", 4, cb_ds_px_set as RawCb),
        ("defineProperty", 3, cb_ds_px_def as RawCb),
        ("has", 2, cb_ds_px_has as RawCb),
        ("deleteProperty", 2, cb_ds_px_del as RawCb),
        ("ownKeys", 1, cb_ds_px_keys as RawCb),
        ("getOwnPropertyDescriptor", 2, cb_ds_px_gopd as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, tn, arity, None) {
            set_prop(scope, h, tn, f.into());
        }
    }
    priv_set(scope, global, PRIV_DATASET_HANDLER, h.into());
    let h_slot = alloc_patch_slot(scope, global, h.into());
    svg_dacc(scope, ep, "dataset", cb_dataset_get, None, Some(h_slot));

    install_element_box_and_mutators(scope, global, ep);
    install_element_aria_and_shadow(scope, global, ep);
}

#[cfg(test)]
mod tests {
    use super::focus_dom_preflight_fast;
    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;

    #[test]
    fn focus_preflight_fuses_connected_inert_shadow_and_fieldset_disabled() {
        let mut vm = Vm::new();
        let _realm = crate::attach_realm_state(&mut vm);
        let dom = DomTree::new();
        let dh = crate::dom_direct::DirectDom(&dom);
        let html_ns = "http://www.w3.org/1999/xhtml";
        let id = |n: i32| diting_dom::NodeId::new(n as u32);

        let doc = dom.document();
        let html = dh.create_element("html", html_ns);
        let body = dh.create_element("body", html_ns);
        let detached = dh.create_element("button", html_ns);
        let plain_btn = dh.create_element("button", html_ns);
        let div_tab = dh.create_element("div", html_ns);
        let inert_wrap = dh.create_element("div", html_ns);
        let inert_child = dh.create_element("input", html_ns);
        let inert_host = dh.create_element("div", html_ns);
        let shadow_btn = dh.create_element("button", html_ns);
        let fs = dh.create_element("fieldset", html_ns);
        let legend = dh.create_element("legend", html_ns);
        let legend_input = dh.create_element("input", html_ns);
        let fs_input = dh.create_element("input", html_ns);
        let fs_shadow_host = dh.create_element("fieldset", html_ns);
        let fs_shadow_input = dh.create_element("input", html_ns);

        dom.set_attribute_noted(id(div_tab), "tabindex", "0");
        dom.set_attribute_noted(id(inert_wrap), "inert", "");
        dom.set_attribute_noted(id(inert_host), "inert", "");
        dom.set_attribute_noted(id(fs), "disabled", "");
        dom.set_attribute_noted(id(fs_shadow_host), "disabled", "");

        dom.append_child(doc, id(html));
        dom.append_child(id(html), id(body));
        dom.append_child(id(body), id(plain_btn));
        dom.append_child(id(body), id(div_tab));
        dom.append_child(id(body), id(inert_wrap));
        dom.append_child(id(inert_wrap), id(inert_child));
        dom.append_child(id(body), id(inert_host));
        let sr1 = dh.shadow_attach(inert_host as u32, "open");
        assert!(sr1 >= 0);
        dom.append_child(id(sr1), id(shadow_btn));

        dom.append_child(id(body), id(fs));
        dom.append_child(id(fs), id(legend));
        dom.append_child(id(legend), id(legend_input));
        dom.append_child(id(fs), id(fs_input));

        dom.append_child(id(body), id(fs_shadow_host));
        let sr2 = dh.shadow_attach(fs_shadow_host as u32, "open");
        assert!(sr2 >= 0);
        dom.append_child(id(sr2), id(fs_shadow_input));

        crate::set_dom_tree(&mut vm, Some(dom));

        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);

            let pf_det = focus_dom_preflight_fast(scope, detached).unwrap();
            assert!(!pf_det.connected);
            assert!(!pf_det.inert);

            let pf_btn = focus_dom_preflight_fast(scope, plain_btn).unwrap();
            assert!(pf_btn.connected && pf_btn.focusable && !pf_btn.inert && !pf_btn.disabled);
            assert!(!pf_btn.has_tabindex_attr);

            let pf_tab = focus_dom_preflight_fast(scope, div_tab).unwrap();
            assert!(pf_tab.connected && pf_tab.focusable && pf_tab.has_tabindex_attr);

            let pf_inert = focus_dom_preflight_fast(scope, inert_child).unwrap();
            assert!(pf_inert.connected && pf_inert.inert);

            // `[inert]` propagates across shadow-host boundaries.
            let pf_sh_inert = focus_dom_preflight_fast(scope, shadow_btn).unwrap();
            assert!(pf_sh_inert.connected && pf_sh_inert.inert);

            // `<fieldset disabled>` disables non-legend controls, exempts first `<legend>`,
            // and does NOT cross shadow boundaries.
            let pf_leg = focus_dom_preflight_fast(scope, legend_input).unwrap();
            assert!(pf_leg.connected && !pf_leg.disabled && pf_leg.focusable);

            let pf_fs = focus_dom_preflight_fast(scope, fs_input).unwrap();
            assert!(pf_fs.connected && pf_fs.disabled && !pf_fs.focusable);

            let pf_fs_sh = focus_dom_preflight_fast(scope, fs_shadow_input).unwrap();
            assert!(pf_fs_sh.connected && !pf_fs_sh.disabled && pf_fs_sh.focusable);
        });
    }
}
