//! Form control semantics and pre/post click activation machinery.
//!
//! Replaces:
//! - `form_controls.js`
//! - `form_activation.js`

use crate::webidl::core::v8_util::{priv_call, priv_get_bool, priv_get_fn};
use v8::{self, Local};

use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_is_submit_button, cb_labeled_control, cb_dispatch_trusted_click,
    cb_is_form_control_disabled, cb_fire_blur_family, cb_pre_click_flip,
    cb_cancel_pre_click_flip, cb_commit_pre_click_flip, cb_post_click_activation,
);

crate::webidl::core::v8_util::ext_refs!(pub(crate) RESET_EXTERNAL_REFS => cb_form_reset_v2);

const LABELABLE_SELECTOR: &str =
    "button,input:not([type=hidden]),meter,output,progress,select,textarea";

use crate::webidl::core::v8_util::{
    as_fn, as_obj, as_str, idx_arr, idx_bool, idx_obj, prop_arr, prop_bool, prop_f64, prop_fn,
    prop_i32, prop_obj, prop_str, prop_to_str, prop_u32, read_slot_obj, set_prop_bool,
    set_prop_str, webidl_cb,
};

pub(crate) fn elem_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    let k = v8_str(scope, name);
    call_method(scope, el, "getAttribute", &[k.into()])
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
}

pub(crate) fn elem_has_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    let k = v8_str(scope, name);
    call_method(scope, el, "hasAttribute", &[k.into()]).is_some_and(|v| v.boolean_value(scope))
}

fn elem_tag(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    prop_str(scope, el, "tagName").unwrap_or_default()
}

// ============================================================================
// 1. form_controls.js
// ============================================================================

fn is_submit_button_impl(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    let Some(el) = as_obj(v) else {
        return false;
    };
    let Some(ln_v) = get_prop(scope, el, "localName").filter(|v| v.is_string()) else {
        return false;
    };
    let ln = ln_v.to_rust_string_lossy(scope);
    let ty = elem_attr(scope, el, "type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if ln == "button" {
        if ty == "submit" {
            return true;
        }
        if ty == "reset" || ty == "button" {
            return false;
        }
        if elem_has_attr(scope, el, "command") || elem_has_attr(scope, el, "commandfor") {
            return false;
        }
        let parent_is_select = prop_obj(scope, el, "parentElement")
            .and_then(|p| get_prop(scope, p, "localName"))
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "select");
        return !parent_is_select;
    }
    if ln == "input" {
        return ty == "submit" || ty == "image";
    }
    false
}

fn is_reset_button_impl(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    let Some(el) = as_obj(v) else {
        return false;
    };
    if is_form_control_disabled_impl(scope, el) {
        return false;
    }
    let Some(ln_v) = get_prop(scope, el, "localName").filter(|v| v.is_string()) else {
        return false;
    };
    let ln = ln_v.to_rust_string_lossy(scope);
    let ty = elem_attr(scope, el, "type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    (ln == "button" || ln == "input") && ty == "reset"
}

fn labeled_control_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    v: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(label) = as_obj(v) else {
        return v8::null(scope).into();
    };
    if elem_tag(scope, label) != "LABEL" {
        return v8::null(scope).into();
    }
    if let Some(for_id) = elem_attr(scope, label, "for") {
        if for_id.is_empty() {
            return v8::null(scope).into();
        }
        // HTML §4.10.4: search the label's root (tree order), NOT ownerDocument,
        // so disconnected labels don't match document elements and ShadowRoot
        // labels find controls inside their shadow tree.
        let root_opt = call_method(scope, label, "getRootNode", &[]).and_then(as_obj);
        let fk = v8_str(scope, &for_id);
        let el = root_opt.and_then(|root| {
            if get_prop(scope, root, "getElementById").is_some_and(|v| v.is_function()) {
                call_method(scope, root, "getElementById", &[fk.into()]).and_then(as_obj)
            } else {
                let mut stack = vec![root];
                let mut steps = 0usize;
                while let Some(cur) = stack.pop() {
                    steps += 1;
                    if steps > 16_384 {
                        break;
                    }
                    if prop_i32(scope, cur, "nodeType") == Some(1)
                        && elem_attr(scope, cur, "id").as_deref() == Some(for_id.as_str())
                    {
                        return Some(cur);
                    }
                    if let Some(kids) = prop_obj(scope, cur, "children") {
                        let len = prop_u32(scope, kids, "length").unwrap_or(0);
                        for i in (0..len).rev() {
                            if let Some(k) = idx_obj(scope, kids, i) {
                                stack.push(k);
                            }
                        }
                    }
                }
                None
            }
        });
        if let Some(target) = el {
            let sel = v8_str(scope, LABELABLE_SELECTOR);
            let ok = crate::webidl::window::face::is_face(scope, target)
                || call_method(scope, target, "matches", &[sel.into()])
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
            if ok {
                return target.into();
            }
        }
        return v8::null(scope).into();
    }
    let sel = v8_str(scope, LABELABLE_SELECTOR);
    if priv_get_bool(scope, global, b"diting#g:faceEver") {
        let star = v8_str(scope, "*");
        if let Some(all) =
            call_method(scope, label, "querySelectorAll", &[star.into()]).and_then(as_obj)
        {
            let len = prop_u32(scope, all, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(cand) = idx_obj(scope, all, i)
                    && (crate::webidl::window::face::is_face(scope, cand)
                        || call_method(scope, cand, "matches", &[sel.into()])
                            .is_some_and(|v| v.boolean_value(scope)))
                {
                    return cand.into();
                }
            }
        }
        return v8::null(scope).into();
    }
    call_method(scope, label, "querySelector", &[sel.into()])
        .unwrap_or_else(|| v8::null(scope).into())
}

fn first_legend<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    fieldset: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let kids = prop_obj(scope, fieldset, "children")?;
    let len = prop_u32(scope, kids, "length").unwrap_or(0);
    for i in 0..len {
        if let Some(k) = idx_obj(scope, kids, i)
            && elem_tag(scope, k).eq_ignore_ascii_case("LEGEND")
        {
            return Some(k);
        }
    }
    None
}

pub(crate) fn fieldset_disabled(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let mut cur = el;
    for _ in 0..256 {
        let Some(p) = prop_obj(scope, cur, "parentNode") else {
            break;
        };
        let ptag = elem_tag(scope, p);
        if ptag.is_empty() {
            break;
        }
        if ptag.eq_ignore_ascii_case("FIELDSET") && elem_has_attr(scope, p, "disabled") {
            let is_first_legend = elem_tag(scope, cur).eq_ignore_ascii_case("LEGEND")
                && first_legend(scope, p)
                    .map(|fl| fl.strict_equals(cur.into()))
                    .unwrap_or(false);
            if !is_first_legend {
                return true;
            }
        }
        cur = p;
    }
    false
}

fn is_form_control_disabled_impl(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let t = elem_tag(scope, el);
    if !matches!(t.as_str(), "INPUT" | "BUTTON" | "SELECT" | "TEXTAREA") {
        return false;
    }
    if elem_has_attr(scope, el, "disabled") || prop_bool(scope, el, "disabled") {
        return true;
    }
    fieldset_disabled(scope, el)
}

fn node_is_radio_input_match(n: &diting_dom::tree::Node, require_form_attr: bool) -> bool {
    let diting_dom::NodeData::Element { name, attrs, .. } = &n.data else {
        return false;
    };
    if !name.local.as_str().eq_ignore_ascii_case("input") {
        return false;
    }
    let (mut is_radio, mut has_form) = (false, !require_form_attr);
    for a in attrs.iter().filter(|a| a.name.ns.is_empty()) {
        if a.name.local.as_str().eq_ignore_ascii_case("type") {
            is_radio = a.value.trim().eq_ignore_ascii_case("radio");
        } else if require_form_attr && a.name.local.as_str().eq_ignore_ascii_case("form") {
            has_form = true;
        }
    }
    is_radio && has_form
}

fn subtree_has_radio_input(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    require_form_attr: bool,
    include_self: bool,
) -> bool {
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0) else {
        return true;
    };
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let root = diting_dom::NodeId::new(nid as u32);
        let Some(rn) = rv.get(root) else {
            return false;
        };
        if include_self && node_is_radio_input_match(rn, require_form_attr) {
            return true;
        }
        if rn.first_child.is_none() {
            return false;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let mut ch = rv.get(id).and_then(|n| n.first_child);
            while let Some(cid) = ch {
                let Some(cn) = rv.get(cid) else {
                    break;
                };
                if matches!(cn.data, diting_dom::NodeData::Element { .. }) {
                    if node_is_radio_input_match(cn, require_form_attr) {
                        return true;
                    }
                    if cn.first_child.is_some() {
                        stack.push(cid);
                    }
                }
                ch = cn.next_sibling;
            }
        }
        false
    })
    .unwrap_or(true)
}

pub(crate) fn enforce_radio_group_exclusivity(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0)
        && crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            rv.get(diting_dom::NodeId::new(nid as u32))
                .is_some_and(|n| node_is_radio_input_match(n, false))
        }) == Some(false)
    {
        return;
    }
    if !elem_tag(scope, el).eq_ignore_ascii_case("INPUT") {
        return;
    }
    let is_radio =
        elem_attr(scope, el, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("radio"));
    if !is_radio || !prop_bool(scope, el, "checked") {
        return;
    }
    let name = elem_attr(scope, el, "name").unwrap_or_default();
    if name.is_empty() {
        return;
    }
    let el_form = get_prop(scope, el, "form").unwrap_or_else(|| v8::null(scope).into());
    let search_root = if let Some(fo) = as_obj(el_form) {
        call_method(scope, fo, "getRootNode", &[]).and_then(as_obj)
    } else {
        call_method(scope, el, "getRootNode", &[]).and_then(as_obj)
    };
    let Some(root) = search_root
        .filter(|r| get_prop(scope, *r, "querySelectorAll").is_some_and(|v| v.is_function()))
    else {
        return;
    };
    let fl = v8::Boolean::new(scope, false);
    if !root.strict_equals(el.into()) && elem_tag(scope, root).eq_ignore_ascii_case("INPUT") {
        let r_radio =
            elem_attr(scope, root, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("radio"));
        if r_radio && elem_attr(scope, root, "name").as_deref() == Some(name.as_str()) {
            let r_form = get_prop(scope, root, "form").unwrap_or_else(|| v8::null(scope).into());
            let same_form = if el_form.is_null_or_undefined() && r_form.is_null_or_undefined() {
                true
            } else {
                el_form.strict_equals(r_form)
            };
            if same_form && prop_bool(scope, root, "checked") {
                set_prop(scope, root, "checked", fl.into());
            }
        }
    }
    let sel = v8_str(scope, "input");
    let Some(all) = call_method(scope, root, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        return;
    };
    let len = prop_u32(scope, all, "length").unwrap_or(0);
    for i in 0..len {
        let Some(r) = idx_obj(scope, all, i) else {
            continue;
        };
        if r.strict_equals(el.into()) {
            continue;
        }
        let r_radio =
            elem_attr(scope, r, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("radio"));
        if !r_radio || elem_attr(scope, r, "name").as_deref() != Some(name.as_str()) {
            continue;
        }
        let r_form = get_prop(scope, r, "form").unwrap_or_else(|| v8::null(scope).into());
        let same_form = if el_form.is_null_or_undefined() && r_form.is_null_or_undefined() {
            true
        } else {
            el_form.strict_equals(r_form)
        };
        if same_form && prop_bool(scope, r, "checked") {
            set_prop(scope, r, "checked", fl.into());
        }
    }
}

/// HTML §4.10.5.1.16: insertion-triggered radio group exclusivity only applies
/// when the inserted radio has a form owner or is connected (NOT when inserted
/// into a disconnected ownerless subtree like a detached `<div>`).
pub(crate) fn enforce_radio_group_exclusivity_on_insert(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) {
    let has_form = get_prop(scope, el, "form").is_some_and(|v| v.is_object() && !v.is_null());
    if !has_form && !prop_bool(scope, el, "isConnected") {
        return;
    }
    enforce_radio_group_exclusivity(scope, el);
}

pub(crate) fn enforce_radio_group_on_inner_html(
    scope: &mut v8::PinScope<'_, '_>,
    container: Local<'_, v8::Object>,
) {
    if !subtree_has_radio_input(scope, container, false, false) {
        return;
    }
    let q = v8_str(scope, "input[type=radio]");
    let Some(list) =
        call_method(scope, container, "querySelectorAll", &[q.into()]).and_then(as_obj)
    else {
        return;
    };
    let len = prop_u32(scope, list, "length").unwrap_or(0);
    for i in (0..len).rev() {
        if let Some(r) = idx_obj(scope, list, i)
            && prop_bool(scope, r, "checked")
        {
            enforce_radio_group_exclusivity_on_insert(scope, r);
        }
    }
}

pub(crate) fn enforce_radio_group_for_form_id_change(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0)
        && crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            rv.get(diting_dom::NodeId::new(nid as u32))
                .is_some_and(|n| {
                    matches!(
                        &n.data,
                        diting_dom::NodeData::Element { name, .. }
                            if name.local.as_str().eq_ignore_ascii_case("form")
                    )
                })
        }) == Some(false)
    {
        return;
    }
    if !elem_tag(scope, el).eq_ignore_ascii_case("FORM") {
        return;
    }
    let Some(root) = call_method(scope, el, "getRootNode", &[])
        .and_then(as_obj)
        .filter(|r| get_prop(scope, *r, "querySelectorAll").is_some_and(|v| v.is_function()))
    else {
        return;
    };
    if !subtree_has_radio_input(scope, root, true, false) {
        return;
    }
    let q = v8_str(scope, "input[type=radio][form]");
    let Some(list) = call_method(scope, root, "querySelectorAll", &[q.into()]).and_then(as_obj)
    else {
        return;
    };
    let len = prop_u32(scope, list, "length").unwrap_or(0);
    for i in 0..len {
        if let Some(r) = idx_obj(scope, list, i)
            && prop_bool(scope, r, "checked")
        {
            enforce_radio_group_exclusivity(scope, r);
        }
    }
}

/// When a subtree is disconnected, a `<input type=radio form="...">` inside an
/// ancestor `<form>` loses its `form="id"` association and falls back to that
/// ancestor `<form>`, so it must uncheck other checked radios in that `<form>`.
pub(crate) fn enforce_radio_group_on_subtree_remove(
    scope: &mut v8::PinScope<'_, '_>,
    root: Local<'_, v8::Object>,
) {
    if !subtree_has_radio_input(scope, root, true, true) {
        return;
    }
    if elem_tag(scope, root).eq_ignore_ascii_case("INPUT")
        && elem_has_attr(scope, root, "form")
        && prop_bool(scope, root, "checked")
        && get_prop(scope, root, "form").is_some_and(|v| v.is_object() && !v.is_null())
    {
        enforce_radio_group_exclusivity(scope, root);
        return;
    }
    if !get_prop(scope, root, "querySelectorAll").is_some_and(|v| v.is_function()) {
        return;
    }
    let q = v8_str(scope, "input[type=radio][form]");
    let Some(list) = call_method(scope, root, "querySelectorAll", &[q.into()]).and_then(as_obj)
    else {
        return;
    };
    let len = prop_u32(scope, list, "length").unwrap_or(0);
    for i in 0..len {
        if let Some(r) = idx_obj(scope, list, i)
            && prop_bool(scope, r, "checked")
            && get_prop(scope, r, "form").is_some_and(|v| v.is_object() && !v.is_null())
        {
            enforce_radio_group_exclusivity(scope, r);
        }
    }
}

webidl_cb!(fn cb_is_submit_button(scope, args, mut rv) {
    let ok = is_submit_button_impl(scope, args.get(0));
    rv.set_bool(ok);
});

webidl_cb!(fn cb_labeled_control(scope, global, args, mut rv) {
    let res = labeled_control_impl(scope, global, args.get(0));
    rv.set(res);
});

webidl_cb!(fn cb_is_form_control_disabled(scope, args, mut rv) {
    let ok = Local::<v8::Object>::try_from(args.get(0))
        .map(|el| is_form_control_disabled_impl(scope, el))
        .unwrap_or(false);
    rv.set_bool(ok);
});

webidl_cb!(fn cb_fire_blur_family(scope, global, args) -> Option<()> {
    let null_v = v8::null(scope);
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:focused", null_v.into());
    crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:spaceActiveEl", null_v.into());
    let el = as_obj(args.get(0))?;
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        crate::dom_direct::mutate_dom_and_invalidate_epoch(scope, |d| {
            d.set_focused(nid, false);
            d.set_active_flag(nid, false)
        });
    }
    super::html_input_sanitize::maybe_fire_change_on_blur(scope, global, el);
    let rel: Local<v8::Value> = if args.length() >= 2 && !args.get(1).is_undefined() {
        args.get(1)
    } else {
        v8::null(scope).into()
    };
    if let Some(fe_ctor) = prop_fn(scope, global, "FocusEvent") {
        let tr = v8::Boolean::new(scope, true);
        let fl = v8::Boolean::new(scope, false);
        let bk = v8_str(scope, "blur");
        let init1 = v8::Object::new(scope);
        set_prop(scope, init1, "bubbles", fl.into());
        set_prop(scope, init1, "composed", tr.into());
        set_prop(scope, init1, "relatedTarget", rel);
        if let Some(ev1) = fe_ctor.new_instance(scope, &[bk.into(), init1.into()]) {
            let _ = call_method(scope, el, "dispatchEvent", &[ev1.into()]);
        }
        let fk = v8_str(scope, "focusout");
        let init = v8::Object::new(scope);
        set_prop(scope, init, "bubbles", tr.into());
        set_prop(scope, init, "composed", tr.into());
        set_prop(scope, init, "relatedTarget", rel);
        if let Some(ev2) = fe_ctor.new_instance(scope, &[fk.into(), init.into()]) {
            let _ = call_method(scope, el, "dispatchEvent", &[ev2.into()]);
        }
    }
});

webidl_cb!(fn cb_dispatch_trusted_click(scope, global, args, mut rv) {
    let Some(target) = as_obj(args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    if prop_bool(scope, target, "_ditingClickInProgress") {
        rv.set_bool(true);
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, target, "_ditingClickInProgress", tr.into());

    let event = args.get(1);
    if elem_tag(scope, target) == "INPUT"
        && elem_attr(scope, target, "type").is_some_and(|t| t.eq_ignore_ascii_case("image"))
        && let Some(ev_o) = as_obj(event) {
            let cx = prop_f64(scope, ev_o, "clientX")
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let cy = prop_f64(scope, ev_o, "clientY")
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let (left, top) = {
                v8::tc_scope!(let tc, scope);
                call_method(tc, target, "getBoundingClientRect", &[])
                    .and_then(as_obj)
                    .map(|r| {
                        let l = prop_f64(tc, r, "left")
                            .filter(|n| n.is_finite())
                            .unwrap_or(0.0);
                        let t = prop_f64(tc, r, "top")
                            .filter(|n| n.is_finite())
                            .unwrap_or(0.0);
                        (l, t)
                    })
                    .unwrap_or((0.0, 0.0))
            };
            let (ox_f, oy_f) = match (
                prop_f64(scope, ev_o, "offsetX").filter(|v| v.is_finite()),
                prop_f64(scope, ev_o, "offsetY").filter(|v| v.is_finite()),
            ) {
                (Some(ox), Some(oy)) => (ox, oy),
                _ => (cx - left, cy - top),
            };
            let ox = ox_f.floor() as i64;
            let oy = oy_f.floor() as i64;
            set_prop_str(scope, target, "_ditingLastClickXY", &format!("{ox},{oy}"));
            let dx_s = crate::webidl::svg::svg_values::fmt_num(scope, ox_f);
            let dy_s = crate::webidl::svg::svg_values::fmt_num(scope, oy_f);
            set_prop_str(
                scope,
                target,
                "_ditingLastDialogClickXY",
                &format!("{dx_s},{dy_s}"),
            );
        }
    let triple = args.get(2).boolean_value(scope);
    let mut result = false;
    let mut threw: Option<Local<v8::Value>> = None;
    {
        v8::tc_scope!(let tc, scope);
        let flip = call_global(tc, global, "_preClickFlip", &[target.into()]);
        if !tc.has_caught() {
            let not_cancelled = call_method(tc, target, "dispatchEvent", &[event])
                .map(|v| v.boolean_value(tc))
                .unwrap_or(false);
            if !tc.has_caught() {
                if !not_cancelled {
                    if let Some(fv) = flip {
                        let _ = call_global(tc, global, "_cancelPreClickFlip", &[fv]);
                    }
                    result = false;
                } else {
                    let flip_changed = flip.and_then(as_obj).and_then(|fo| {
                        let fel = prop_obj(tc, fo, "el")?;
                        let fel_type = elem_attr(tc, fel, "type")
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        if !matches!(fel_type.as_str(), "checkbox" | "radio") {
                            return None;
                        }
                        let cur = prop_bool(tc, fel, "checked");
                        let old = prop_bool(tc, fo, "oldChecked");
                        if cur != old {
                            Some(fel)
                        } else {
                            None
                        }
                    });
                    if let Some(fel) = flip_changed {
                        let connected = prop_bool(tc, fel, "isConnected");
                        if connected {
                            let mk = crate::webidl::core::v8_util::priv_get_fn(tc, global, b"diting#g:markTrusted");
                            if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
                                for ename in ["input", "change"] {
                                    v8::tc_scope!(let tc2, tc);
                                    let ek = v8_str(tc2, ename);
                                    let init = v8::Object::new(tc2);
                                    let t2 = v8::Boolean::new(tc2, true);
                                    set_prop(tc2, init, "bubbles", t2.into());
                                    if ename == "input" {
                                        set_prop(tc2, init, "composed", t2.into());
                                    }
                                    if let Some(ev) =
                                        ev_ctor.new_instance(tc2, &[ek.into(), init.into()])
                                    {
                                        let ev_v: Local<v8::Value> = match mk {
                                            Some(m) => m
                                                .call(tc2, global.into(), &[ev.into()])
                                                .unwrap_or(ev.into()),
                                            None => ev.into(),
                                        };
                                        let _ = call_method(tc2, fel, "dispatchEvent", &[ev_v]);
                                    }
                                    if tc2.has_caught() {
                                        diting_runtime::tc_reset_safe!(tc2);
                                    }
                                }
                            }
                        }
                        result = true;
                    } else {
                        let activated = call_global(
                            tc,
                            global,
                            "_postClickActivation",
                            &[target.into(), event],
                        )
                        .map(|v| v.boolean_value(tc))
                        .unwrap_or(false);
                        if !tc.has_caught() && !activated && triple {
                            let tag = elem_tag(tc, target);
                            if tag == "INPUT" || tag == "TEXTAREA" {
                                let len = get_prop(tc, target, "value")
                                    .filter(|v| v.is_string())
                                    .and_then(as_str)
                                    .map(|s| s.length() as i32)
                                    .unwrap_or(0);
                                let z = v8::Integer::new(tc, 0);
                                let lv = v8::Integer::new(tc, len);
                                if prop_fn(tc, target, "setSelectionRange").is_some() {
                                    let _ = call_method(
                                        tc,
                                        target,
                                        "setSelectionRange",
                                        &[z.into(), lv.into()],
                                    );
                                } else {
                                    set_prop(tc, target, "selectionStart", z.into());
                                    set_prop(tc, target, "selectionEnd", lv.into());
                                }
                            }
                        }
                        result = true;
                    }
                }
            }
        }
        if tc.has_caught() {
            threw = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    set_prop(scope, target, "_ditingClickInProgress", fl.into());
    if let Some(ex) = threw {
        scope.throw_exception(ex);
        return;
    }
    rv.set_bool(result);
});

// ============================================================================
// 2. form_activation.js
// ============================================================================

fn activation_native_set(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cache: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    prop: &str,
    value: bool,
) {
    let val_v = v8::Boolean::new(scope, value);
    let cached = get_prop(scope, cache, prop);
    let setter_opt: Option<Local<v8::Function>> = match cached {
        Some(v) if !v.is_undefined() => as_fn(v),
        _ => {
            let pk = v8_str(scope, prop);
            let obj_ctor = prop_obj(scope, global, "Object");
            let mut found: Option<Local<v8::Function>> = None;
            if let Some(oc) = obj_ctor {
                let c_proto = prop_obj(scope, el, "constructor")
                    .and_then(|c| get_prop(scope, c, "prototype"));
                let hi_proto = prop_obj(scope, global, "HTMLInputElement")
                    .and_then(|c| get_prop(scope, c, "prototype"));
                for p in [c_proto, hi_proto].into_iter().flatten() {
                    if let Some(s) =
                        call_method(scope, oc, "getOwnPropertyDescriptor", &[p, pk.into()])
                            .and_then(as_obj)
                            .and_then(|d| get_prop(scope, d, "set"))
                            .and_then(as_fn)
                    {
                        found = Some(s);
                        break;
                    }
                }
            }
            let store_v: Local<v8::Value> = match found {
                Some(f) => f.into(),
                None => v8::Boolean::new(scope, false).into(),
            };
            set_prop(scope, cache, prop, store_v);
            found
        }
    };
    if let Some(setter) = setter_opt {
        let _ = setter.call(scope, el.into(), &[val_v.into()]);
    } else {
        set_prop(scope, el, prop, val_v.into());
    }
}

webidl_cb!(fn cb_pre_click_flip(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(cache) = read_slot_obj(scope, global, slot) else {
        rv.set_null();
        return;
    };
    let Some(el) = as_obj(args.get(0)) else {
        rv.set_null();
        return;
    };
    if elem_tag(scope, el) != "INPUT" || is_form_control_disabled_impl(scope, el) {
        rv.set_null();
        return;
    }
    let ty = elem_attr(scope, el, "type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if ty != "checkbox" && ty != "radio" {
        rv.set_null();
        return;
    }
    let old_checked = prop_bool(scope, el, "checked");
    let st = v8::Object::new(scope);
    let ty_v = v8_str(scope, &ty);
    let oc_v = v8::Boolean::new(scope, old_checked);
    let fl = v8::Boolean::new(scope, false);
    let nl = v8::null(scope);
    set_prop(scope, st, "el", el.into());
    set_prop(scope, st, "type", ty_v.into());
    set_prop(scope, st, "oldChecked", oc_v.into());
    set_prop(scope, st, "oldIndeterminate", fl.into());
    set_prop(scope, st, "radioStates", nl.into());

    if ty == "radio" {
        let name = elem_attr(scope, el, "name").unwrap_or_default();
        if !name.is_empty() {
            let states = v8::Array::new(scope, 0);
            let mut s_idx = 0u32;
            let el_form =
                get_prop(scope, el, "form").unwrap_or_else(|| v8::undefined(scope).into());
            let search_root = if let Some(fo) = as_obj(el_form) {
                call_method(scope, fo, "getRootNode", &[]).and_then(as_obj)
            } else {
                call_method(scope, el, "getRootNode", &[]).and_then(as_obj)
            };
            let inp_sel = v8_str(scope, "input");
            if let Some(all) = search_root
                .filter(|r| {
                    get_prop(scope, *r, "querySelectorAll").is_some_and(|v| v.is_function())
                })
                .and_then(|d| call_method(scope, d, "querySelectorAll", &[inp_sel.into()]))
                .and_then(as_obj)
            {
                let len = prop_u32(scope, all, "length").unwrap_or(0);
                for i in 0..len {
                    let Some(r) = idx_obj(scope, all, i) else {
                        continue;
                    };
                    if !elem_attr(scope, r, "type")
                        .unwrap_or_default()
                        .eq_ignore_ascii_case("radio")
                    {
                        continue;
                    }
                    let r_name = elem_attr(scope, r, "name").unwrap_or_default();
                    let r_form =
                        get_prop(scope, r, "form").unwrap_or_else(|| v8::undefined(scope).into());
                    if r_name != name || !r_form.strict_equals(el_form) {
                        continue;
                    }
                    let rc = prop_bool(scope, r, "checked");
                    let pair = v8::Array::new(scope, 2);
                    let rcv = v8::Boolean::new(scope, rc);
                    pair.set_index(scope, 0, r.into());
                    pair.set_index(scope, 1, rcv.into());
                    states.set_index(scope, s_idx, pair.into());
                    s_idx += 1;
                    if !r.strict_equals(el.into()) {
                        activation_native_set(scope, global, cache, r, "checked", false);
                    }
                }
            }
            set_prop(scope, st, "radioStates", states.into());
        }
        activation_native_set(scope, global, cache, el, "checked", true);
    } else {
        activation_native_set(scope, global, cache, el, "checked", !old_checked);
        let old_ind = prop_bool(scope, el, "indeterminate");
        set_prop_bool(scope, st, "oldIndeterminate", old_ind);
        activation_native_set(scope, global, cache, el, "indeterminate", false);
    }
    rv.set(st.into());
});

webidl_cb!(fn cb_cancel_pre_click_flip(scope, global, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let cache = read_slot_obj(scope, global, slot)?;
    let st = as_obj(args.get(0))?;
    if let Some(states) = prop_arr(scope, st, "radioStates") {
        for i in 0..states.length() {
            if let Some(pair) = idx_arr(scope, states, i)
                && let Some(r) = idx_obj(scope, pair, 0) {
                    let was = idx_bool(scope, pair, 1);
                    activation_native_set(scope, global, cache, r, "checked", was);
                }
        }
    } else if let Some(el) = prop_obj(scope, st, "el") {
        let oc = prop_bool(scope, st, "oldChecked");
        activation_native_set(scope, global, cache, el, "checked", oc);
        let is_cb = get_prop(scope, st, "type")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope) == "checkbox")
            .unwrap_or(false);
        if is_cb {
            let oi = prop_bool(scope, st, "oldIndeterminate");
            activation_native_set(scope, global, cache, el, "indeterminate", oi);
        }
    }
});

webidl_cb!(fn cb_commit_pre_click_flip(scope, global, args) -> Option<()> {
    let st = as_obj(args.get(0))?;
    let el = prop_obj(scope, st, "el")?;
    let cur = prop_bool(scope, el, "checked");
    let old = prop_bool(scope, st, "oldChecked");
    if cur == old {
        return None;
    }
    if !prop_bool(scope, el, "isConnected") {
        return None;
    }
    if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
        for ename in ["input", "change"] {
            v8::tc_scope!(let tc, scope);
            let ek = v8_str(tc, ename);
            let init = v8::Object::new(tc);
            let tr = v8::Boolean::new(tc, true);
            set_prop(tc, init, "bubbles", tr.into());
            if ename == "input" {
                set_prop(tc, init, "composed", tr.into());
            }
            if let Some(ev) = ev_ctor.new_instance(tc, &[ek.into(), init.into()]) {
                if let Some(st) = crate::native::event::state_of(tc, ev) {
                    let t_tr = v8::Boolean::new(tc, true);
                    st.set_index(tc, crate::native::event::S_TRUSTED, t_tr.into());
                }
                let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }
});

webidl_cb!(fn cb_post_click_activation(scope, global, args, mut rv) {
    let Some(el) = as_obj(args.get(0)) else {
        rv.set_null();
        return;
    };
    if call_global(scope, global, "__summaryActivation", &[el.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        let s = v8_str(scope, "summary");
        rv.set(s.into());
        return;
    }
    let tag = elem_tag(scope, el);
    // HTML §4.11.1: a `<details>` element with no direct `<summary>` child uses
    // an implicit UA-generated summary; clicking the `<details>` toggles `open`.
    if tag == "DETAILS" {
        let mut has_direct_summary = false;
        if let Some(kids) = prop_obj(scope, el, "children") {
            let len = prop_u32(scope, kids, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(k) = idx_obj(scope, kids, i)
                    && elem_tag(scope, k) == "SUMMARY" {
                        has_direct_summary = true;
                        break;
                    }
            }
        }
        if !has_direct_summary {
            let cur_open = prop_bool(scope, el, "open");
            set_prop_bool(scope, el, "open", !cur_open);
            let s = v8_str(scope, "summary");
            rv.set(s.into());
            return;
        }
    }
    // HTML §4.10.4: walk from target up to nearest <label>; if any element
    // on the path (including target, excluding the <label> itself) is interactive
    // content, do not activate the <label>'s control.
    const INTERACTIVE_SEL: &str = "a[href],area[href],audio[controls],button,details,embed,iframe,img[usemap],input:not([type=hidden]),label,select,textarea,video[controls]";
    let inter_sel_v = v8_str(scope, INTERACTIVE_SEL);
    let label_host = if tag == "LABEL" {
        Some(el)
    } else {
        let mut found_label: Option<Local<v8::Object>> = None;
        let mut blocked = false;
        let mut cur = Some(el);
        for _ in 0..256 {
            let Some(node) = cur else {
                break;
            };
            if elem_tag(scope, node) == "LABEL" {
                found_label = Some(node);
                break;
            }
            let is_html_ns = get_prop(scope, node, "namespaceURI")
                .filter(|v| v.is_string())
                .is_none_or(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml");
            if is_html_ns
                && call_method(scope, node, "matches", &[inter_sel_v.into()])
                    .is_some_and(|v| v.boolean_value(scope))
            {
                blocked = true;
                break;
            }
            cur = prop_obj(scope, node, "parentElement");
        }
        if blocked {
            None
        } else {
            found_label
        }
    };
    if let Some(lh) = label_host {
        let ctrl_v = labeled_control_impl(scope, global, lh.into());
        if let Some(ctrl) = as_obj(ctrl_v)
            && !ctrl.strict_equals(el.into()) && !is_form_control_disabled_impl(scope, ctrl) {
                let _ = call_method(scope, ctrl, "click", &[]);
                let s = v8_str(scope, "label");
                rv.set(s.into());
                return;
            }
    }
    let link = if tag.eq_ignore_ascii_case("a") || tag.eq_ignore_ascii_case("area") {
        Some(el)
    } else {
        let ak = v8_str(scope, "a[href],area[href]");
        call_method(scope, el, "closest", &[ak.into()]).and_then(as_obj)
    };
    if let Some(a) = link
        && let Some(href) = elem_attr(scope, a, "href")
            && !href.is_empty() && !href.starts_with("javascript:") {
                let hv = v8_str(scope, &href);
                if elem_has_attr(scope, a, "download") {
                    let resolved = {
                        v8::tc_scope!(let tc, scope);
                        let base = prop_obj(tc, global, "location")
                            .and_then(|l| get_prop(tc, l, "href"))
                            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(tc))
                            .unwrap_or_else(|| v8_str(tc, "about:blank").into());
                        let res = prop_fn(tc, global, "URL")
                            .and_then(|c| c.new_instance(tc, &[hv.into(), base]))
                            .and_then(|u| get_prop(tc, u, "href"))
                            .map(|v| v.to_rust_string_lossy(tc));
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                            href.clone()
                        } else {
                            res.unwrap_or_else(|| href.clone())
                        }
                    };
                    let dl = elem_attr(scope, a, "download").unwrap_or_default();
                    if let Some(ops) = prop_obj(scope, global, "_OPS") {
                        let res_v = v8_str(scope, &resolved);
                        let dv = v8_str(scope, &format!("DOWNLOAD:{dl}"));
                        let empty = v8_str(scope, "");
                        let _ = call_method(
                            scope,
                            ops,
                            "op_navigate",
                            &[res_v.into(), dv.into(), empty.into()],
                        );
                    }
                } else {
                    let target_attr = elem_attr(scope, a, "target").unwrap_or_default();
                    let target_trim = target_attr.trim();
                    let mut iframe_target: Option<Local<v8::Object>> = None;
                    if !target_trim.is_empty() {
                        let tl = target_trim.to_ascii_lowercase();
                        if !matches!(tl.as_str(), "_self" | "_top" | "_parent") {
                            iframe_target = super::htmlelem_form_iframe::find_named_iframe_element(
                                scope,
                                global,
                                target_trim,
                            );
                        }
                    }
                    if iframe_target.is_none()
                        && (target_trim.is_empty() || target_trim.eq_ignore_ascii_case("_self"))
                    {
                        iframe_target = prop_obj(scope, a, "ownerDocument")
                            .and_then(|d| get_prop(scope, d, "defaultView"))
                            .and_then(as_obj)
                            .and_then(|w| get_prop(scope, w, "frameElement"))
                            .and_then(as_obj);
                    }
                    if let Some(iframe_el) = iframe_target {
                        let resolved = {
                            v8::tc_scope!(let tc, scope);
                            let base = prop_obj(tc, a, "ownerDocument")
                                .and_then(|d| {
                                    get_prop(tc, d, "baseURI")
                                        .filter(|v| v.is_string() && v.boolean_value(tc))
                                        .or_else(|| {
                                            get_prop(tc, d, "_url")
                                                .filter(|v| v.is_string() && v.boolean_value(tc))
                                        })
                                })
                                .or_else(|| {
                                    prop_obj(tc, iframe_el, "_iframeWin")
                                        .and_then(|w| get_prop(tc, w, "_url"))
                                        .filter(|v| v.is_string() && v.boolean_value(tc))
                                })
                                .or_else(|| {
                                    prop_obj(tc, global, "document")
                                        .and_then(|d| get_prop(tc, d, "baseURI"))
                                        .filter(|v| v.is_string() && v.boolean_value(tc))
                                })
                                .unwrap_or_else(|| {
                                    prop_obj(tc, global, "location")
                                        .and_then(|l| get_prop(tc, l, "href"))
                                        .unwrap_or_else(|| v8_str(tc, "about:blank").into())
                                });
                            let res = prop_fn(tc, global, "URL")
                                .and_then(|c| c.new_instance(tc, &[hv.into(), base]))
                                .and_then(|u| get_prop(tc, u, "href"))
                                .map(|v| v.to_rust_string_lossy(tc));
                            if tc.has_caught() {
                                diting_runtime::tc_reset_safe!(tc);
                                href.clone()
                            } else {
                                res.unwrap_or_else(|| href.clone())
                            }
                        };
                        let cur_iframe_url = prop_obj(scope, iframe_el, "_iframeWin")
                            .and_then(|w| get_prop(scope, w, "_url"))
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let same_doc_frag = resolved.contains('#')
                            && !cur_iframe_url.is_empty()
                            && resolved.split('#').next() == cur_iframe_url.split('#').next();
                        if same_doc_frag {
                            let res_v = v8_str(scope, &resolved);
                            if let Some(iwin) = prop_obj(scope, iframe_el, "_iframeWin") {
                                set_prop(scope, iwin, "_url", res_v.into());
                                if let Some(idoc) = prop_obj(scope, iframe_el, "_iframeDoc") {
                                    set_prop(scope, idoc, "_url", res_v.into());
                                    crate::webidl::window::window_shims::loc_scroll_to_fragment_on(
                                        scope, global, idoc, &resolved, false,
                                    );
                                }
                                if cur_iframe_url != resolved
                                    && let Some(hc_ctor) = prop_fn(scope, global, "HashChangeEvent")
                                        .or_else(|| prop_fn(scope, global, "Event"))
                                    {
                                        let ty = v8_str(scope, "hashchange");
                                        let init = v8::Object::new(scope);
                                        let ou = v8_str(scope, &cur_iframe_url);
                                        set_prop(scope, init, "oldURL", ou.into());
                                        set_prop(scope, init, "newURL", res_v.into());
                                        if let Some(ev) =
                                            hc_ctor.new_instance(scope, &[ty.into(), init.into()])
                                        {
                                            let win_et =
                                                crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(
                                                    scope, global, iwin,
                                                );
                                            let _ =
                                                call_method(scope, win_et, "dispatchEvent", &[ev.into()]);
                                        }
                                    }
                            }
                        } else {
                            let ini_win = prop_obj(scope, a, "ownerDocument")
                                .and_then(|d| prop_obj(scope, d, "defaultView"))
                                .unwrap_or_else(|| Local::new(scope, global));
                            crate::webidl::html::htmlelem_core::def_own_hidden(
                                scope,
                                iframe_el,
                                "_ditingNavInitiatorWin",
                                ini_win.into(),
                            );
                            let res_v = v8_str(scope, &resolved);
                            let tr = v8::Boolean::new(scope, true);
                            let _ = priv_call(
                                scope,
                                global,
                                b"diting#g:loadIframeSrc",
                                &[iframe_el.into(), res_v.into(), tr.into()],
                            );
                        }
                    } else if !target_trim.is_empty()
                        && !target_trim.eq_ignore_ascii_case("_self")
                        && !target_trim.eq_ignore_ascii_case("_top")
                        && !target_trim.eq_ignore_ascii_case("_parent")
                    {
                        let rel_raw = elem_attr(scope, a, "rel").unwrap_or_default();
                        let rel_tokens: Vec<String> = rel_raw
                            .split_ascii_whitespace()
                            .map(|t| t.to_ascii_lowercase())
                            .collect();
                        let has_noreferrer = rel_tokens.iter().any(|t| t == "noreferrer");
                        let has_noopener = has_noreferrer
                            || rel_tokens.iter().any(|t| t == "noopener")
                            || (target_trim.eq_ignore_ascii_case("_blank")
                                && !rel_tokens.iter().any(|t| t == "opener"));
                        let mut feats = Vec::new();
                        if has_noreferrer {
                            feats.push("noreferrer");
                        }
                        if has_noopener {
                            feats.push("noopener");
                        }
                        let feats_s = feats.join(",");
                        let owner_win = prop_obj(scope, a, "ownerDocument")
                            .and_then(|d| prop_obj(scope, d, "defaultView"));
                        let resolved = {
                            v8::tc_scope!(let tc, scope);
                            let base = prop_obj(tc, a, "ownerDocument")
                                .and_then(|d| {
                                    get_prop(tc, d, "baseURI")
                                        .filter(|v| v.is_string() && v.boolean_value(tc))
                                        .or_else(|| {
                                            get_prop(tc, d, "_url")
                                                .filter(|v| v.is_string() && v.boolean_value(tc))
                                        })
                                })
                                .unwrap_or_else(|| {
                                    prop_obj(tc, global, "location")
                                        .and_then(|l| get_prop(tc, l, "href"))
                                        .unwrap_or_else(|| v8_str(tc, "about:blank").into())
                                });
                            let res = prop_fn(tc, global, "URL")
                                .and_then(|c| c.new_instance(tc, &[hv.into(), base]))
                                .and_then(|u| get_prop(tc, u, "href"))
                                .map(|v| v.to_rust_string_lossy(tc));
                            if tc.has_caught() {
                                diting_runtime::tc_reset_safe!(tc);
                                href.clone()
                            } else {
                                res.unwrap_or_else(|| href.clone())
                            }
                        };
                        let uv = v8_str(scope, &resolved);
                        let tv = v8_str(scope, target_trim);
                        let fv = v8_str(scope, &feats_s);
                        if let Some(ow) = owner_win.filter(|w| !w.strict_equals(global.into())) {
                            let _ = call_method(scope, ow, "open", &[uv.into(), tv.into(), fv.into()]);
                        } else {
                            let _ = call_global(scope, global, "open", &[uv.into(), tv.into(), fv.into()]);
                        }
                    } else if priv_get_fn(scope, global, b"diting#g:locNav").is_some() {
                        let fl = v8::Boolean::new(scope, false);
                        let tr = v8::Boolean::new(scope, true);
                        let _ = priv_call(
                            scope,
                            global,
                            b"diting#g:locNav",
                            &[hv.into(), fl.into(), tr.into()],
                        );
                    } else if let Some(loc) = prop_obj(scope, global, "location") {
                        let _ = call_method(scope, loc, "assign", &[hv.into()]);
                    }
                }
                let s = v8_str(scope, "link");
                rv.set(s.into());
                return;
            }
    if is_submit_button_impl(scope, el.into()) {
        let fk = v8_str(scope, "form");
        let owner_form = get_prop(scope, el, "form")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(as_obj)
            .or_else(|| call_method(scope, el, "closest", &[fk.into()]).and_then(as_obj));
        if let Some(form) = owner_form {
            if prop_fn(scope, form, "requestSubmit").is_some() {
                let _ = call_method(scope, form, "requestSubmit", &[el.into()]);
            } else if prop_fn(scope, form, "submit").is_some() {
                let _ = call_method(scope, form, "submit", &[]);
            }
            let s = v8_str(scope, "submit");
            rv.set(s.into());
            return;
        }
    }
    if is_reset_button_impl(scope, el.into()) {
        let owner_form = get_prop(scope, el, "form")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(as_obj);
        if let Some(form) = owner_form {
            if get_prop(scope, form, "reset").is_some_and(|v| v.is_function()) {
                let _ = call_method(scope, form, "reset", &[]);
            }
            let s = v8_str(scope, "reset");
            rv.set(s.into());
            return;
        }
    }
    if tag == "INPUT"
        && elem_attr(scope, el, "type").is_some_and(|t| t.trim().eq_ignore_ascii_case("file"))
        && !is_form_control_disabled_impl(scope, el)
        && crate::webidl::dom::domcore_elem_ext::record_file_chooser_if_intercepted(
            scope, global, el,
        )
    {
        let s = v8_str(scope, "file");
        rv.set(s.into());
        return;
    }
    rv.set_null();
});

webidl_cb!(
    /// HTML §4.10.18.7 `HTMLFormElement.prototype.reset()`: fires a cancelable
    /// trusted `reset` event and resets every associated control's dirty value,
    /// dirty checkedness, and `<select>` option selectedness flags cleanly.
    pub(crate) fn cb_form_reset_v2(scope, args) {
        let this = args.this();
        if elem_tag(scope, this) != "FORM" {
            crate::webidl::core::convert::illegal_invocation(scope);
            return;
        }
        let global = scope.get_current_context().global(scope);
        let Some(ev_ctor) = prop_fn(scope, global, "Event") else {
            return;
        };
        let init = v8::Object::new(scope);
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, init, "bubbles", tr.into());
        set_prop(scope, init, "cancelable", tr.into());
        let tv = v8_str(scope, "reset");
        let Some(ev) = ev_ctor.new_instance(scope, &[tv.into(), init.into()]) else {
            return;
        };
        if let Some(st) = crate::native::event::state_of(scope, ev) {
            st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
        }
        let ok = call_method(scope, this, "dispatchEvent", &[ev.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
        if !ok {
            return;
        }
        let Some(els) = prop_obj(scope, this, "elements") else {
            return;
        };
        let len = prop_u32(scope, els, "length").unwrap_or(0);
        let clear_live = |sc: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>| {
            if let Some(nid) = crate::dom_wrapper::dom_node_nid(sc, obj) {
                crate::dom_direct::mutate_dom_and_invalidate(sc, |d| d.clear_live_state(nid));
            }
        };
        let sel_k = v8_str(scope, "_selected");
        let init_sel_k = v8_str(scope, "_initSelected");
        for i in 0..len {
            let Some(f) = idx_obj(scope, els, i) else {
                continue;
            };
            if crate::webidl::window::face::is_face(scope, f) {
                if get_prop(scope, f, "formResetCallback").is_some_and(|v| v.is_function()) {
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(tc, f, "formResetCallback", &[]);
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                }
                continue;
            }
            let tag = prop_to_str(scope, f, "localName").unwrap_or_default();
            if tag == "select" {
                if let Some(opts) = prop_obj(scope, f, "options") {
                    let olen = prop_u32(scope, opts, "length").unwrap_or(0);
                    for j in 0..olen {
                        if let Some(o) = idx_obj(scope, opts, j) {
                            let _ = o.delete(scope, sel_k.into());
                            let _ = o.delete(scope, init_sel_k.into());
                            clear_live(scope, o);
                        }
                    }
                }
                super::html_controls_sel::select_ask_for_reset(scope, global, f);
                super::html_selectedcontent::update_select_selectedcontents_sync(scope, f);
                continue;
            }
            if tag == "input" {
                super::html_input_sanitize::clear_user_edit(scope, global, f);
                crate::webidl::dom::dom_wrap_sel::date_draft_delete(scope, f);
                let ftype = elem_attr(scope, f, "type")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if ftype == "file" {
                    if let (Some(fi), Some(nid)) = (
                        prop_obj(scope, global, "_fileInputs"),
                        crate::dom_wrapper::dom_node_nid_opt(scope, f),
                    ) {
                        let _ = fi.delete(scope, nid);
                    }
                    super::html_input_sanitize::clear_cached_file_list(scope, global, f);
                }
                clear_live(scope, f);
                if matches!(ftype.as_str(), "checkbox" | "radio") {
                    let ck = v8_str(scope, "checked");
                    let def_checked = call_method(scope, f, "hasAttribute", &[ck.into()])
                        .is_some_and(|v| v.boolean_value(scope));
                    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, f) {
                        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                            d.set_live_checked(nid, def_checked)
                        });
                    }
                    super::html_input_sanitize::set_checked_clean_after_reset(scope, f, true);
                }
                continue;
            }
            if tag == "textarea" {
                super::html_input_sanitize::clear_user_edit(scope, global, f);
                clear_live(scope, f);
                continue;
            }
            if tag == "output" {
                let dv = get_prop(scope, f, "defaultValue")
                    .filter(|v| !v.is_null_or_undefined())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                set_prop(scope, f, "_resetOutput", tr.into());
                set_prop_str(scope, f, "defaultValue", &dv);
            }
        }
        crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
    }
);

pub fn install_form_controls(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let f_sub = mk_fn(scope, cb_is_submit_button, "_isSubmitButton", 1, undef);
    let f_lbl = mk_fn(scope, cb_labeled_control, "_labeledControl", 1, undef);
    let f_click = mk_fn(
        scope,
        cb_dispatch_trusted_click,
        "dispatchTrustedClick",
        3,
        undef,
    );
    let f_dis = mk_fn(
        scope,
        cb_is_form_control_disabled,
        "_isFormControlDisabled",
        1,
        undef,
    );
    let f_blur = mk_fn(scope, cb_fire_blur_family, "_fireBlurFamily", 1, undef);
    let lbl_sel = v8_str(scope, LABELABLE_SELECTOR);

    crate::webidl::core::v8_util::priv_set(
        scope,
        global,
        b"diting#g:dispatchTrustedClick",
        f_click.into(),
    );
    crate::webidl::core::v8_util::cdp_ns_set(scope, global, "dispatchTrustedClick", f_click.into());
    install_hidden_val(scope, global, "_LABELABLE", lbl_sel.into());
    install_hidden_val(scope, global, "_fireBlurFamily", f_blur.into());
    install_hidden_val(scope, global, "_isFormControlDisabled", f_dis.into());
    install_hidden_val(scope, global, "_isSubmitButton", f_sub.into());
    install_hidden_val(scope, global, "_labeledControl", f_lbl.into());
}

pub fn install_form_activation(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let cache = v8::Object::new(scope);
    let slot = alloc_patch_slot(scope, global, cache.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let f_pre = mk_fn(scope, cb_pre_click_flip, "_preClickFlip", 1, slot_v);
    let f_can = mk_fn(
        scope,
        cb_cancel_pre_click_flip,
        "_cancelPreClickFlip",
        1,
        slot_v,
    );
    let f_com = mk_fn(
        scope,
        cb_commit_pre_click_flip,
        "_commitPreClickFlip",
        1,
        undef,
    );
    let f_post = mk_fn(
        scope,
        cb_post_click_activation,
        "_postClickActivation",
        1,
        undef,
    );

    install_hidden_val(scope, global, "_cancelPreClickFlip", f_can.into());
    install_hidden_val(scope, global, "_commitPreClickFlip", f_com.into());
    install_hidden_val(scope, global, "_postClickActivation", f_post.into());
    install_hidden_val(scope, global, "_preClickFlip", f_pre.into());
}
