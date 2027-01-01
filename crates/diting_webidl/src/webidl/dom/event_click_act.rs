//! Single-activation click dispatch engine & active dispatch event stack.
//!
//! Split from `event_subclasses.rs` so click pre-/post-activation behavior
//! (`<input>`, `<button>`, `<a>`, `<summary>`, `<label>`, `commandfor`) stays
//! modular and under the god-file cap.

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_obj, istr, priv_key_bytes, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::{Local, PropertyAttribute};

#[inline]
fn orig_post_click_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    priv_key_bytes(scope, b"diting:orig_post_click")
}

#[inline]
fn ev_dispatch_stack_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    priv_key_bytes(scope, b"diting:ev_dispatch_stack")
}

#[inline]
fn from_el_click_fast(scope: &mut v8::PinScope<'_, '_>, ev: Local<'_, v8::Object>) -> bool {
    if super::uievent_scroll::is_active_el_click_ev(scope, ev) {
        return true;
    }
    let pk = priv_key_bytes(scope, b"diting:from_el_click");
    ev.get_private(scope, pk)
        .is_some_and(|v| v.boolean_value(scope))
}

#[inline]
fn is_checked_clean_after_reset_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    if crate::dom_wrapper::with_fast_realm(scope, |st| {
        !st.dom_core.borrow().has_checked_clean_after_reset.get()
    }) == Some(true)
    {
        return false;
    }
    let pk = priv_key_bytes(scope, b"diting#checked-clean-after-reset");
    el.get_private(scope, pk).is_some_and(|v| v.is_true())
}

#[inline]
fn set_checked_clean_after_reset_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    clean: bool,
) {
    if !clean
        && crate::dom_wrapper::with_fast_realm(scope, |st| {
            !st.dom_core.borrow().has_checked_clean_after_reset.get()
        }) == Some(true)
    {
        return;
    }
    if clean {
        let _ = crate::dom_wrapper::with_fast_realm(scope, |st| {
            st.dom_core.borrow().has_checked_clean_after_reset.set(true);
        });
    }
    let pk = priv_key_bytes(scope, b"diting#checked-clean-after-reset");
    let bv = v8::Boolean::new(scope, clean);
    let _ = el.set_private(scope, pk, bv.into());
}

pub(crate) fn push_active_dispatch_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
) {
    let pk = ev_dispatch_stack_priv(scope);
    let arr = match global.get_private(scope, pk).and_then(as_arr) {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            let _ = global.set_private(scope, pk, a.into());
            a
        }
    };
    let len = arr.length();
    arr.set_index(scope, len, ev.into());
}

pub(crate) fn pop_active_dispatch_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let pk = ev_dispatch_stack_priv(scope);
    if let Some(arr) = global.get_private(scope, pk).and_then(as_arr)
        && arr.length() > 0
    {
        let _ = crate::webidl::fetch::blob_form::call_method(scope, arr.into(), "pop", &[]);
    }
}

pub(crate) fn peek_active_dispatch_ev<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = ev_dispatch_stack_priv(scope);
    let arr = global.get_private(scope, pk).and_then(as_arr)?;
    let len = arr.length();
    if len == 0 {
        return None;
    }
    idx_obj(scope, arr, len - 1)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActKind {
    Checkbox,
    Radio,
    Submit,
    Reset,
    File,
    Command,
    Link,
    Summary,
    Label,
}

impl ActKind {
    fn as_str(self) -> &'static str {
        match self {
            ActKind::Checkbox => "checkbox",
            ActKind::Radio => "radio",
            ActKind::Submit => "submit",
            ActKind::Reset => "reset",
            ActKind::File => "file",
            ActKind::Command => "command",
            ActKind::Link => "link",
            ActKind::Summary => "summary",
            ActKind::Label => "label",
        }
    }
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "checkbox" => Some(ActKind::Checkbox),
            "radio" => Some(ActKind::Radio),
            "submit" => Some(ActKind::Submit),
            "reset" => Some(ActKind::Reset),
            "file" => Some(ActKind::File),
            "command" => Some(ActKind::Command),
            "link" => Some(ActKind::Link),
            "summary" => Some(ActKind::Summary),
            "label" => Some(ActKind::Label),
            _ => None,
        }
    }
}

fn el_tag_upper(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    get_prop(scope, el, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_uppercase())
        .unwrap_or_default()
}

fn el_attr_str(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
) -> Option<String> {
    let k = v8_str(scope, name);
    call_method(scope, el, "getAttribute", &[k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

fn el_has_attr(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, name: &str) -> bool {
    let k = v8_str(scope, name);
    call_method(scope, el, "hasAttribute", &[k.into()]).is_some_and(|v| v.boolean_value(scope))
}

fn el_is_disabled(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    el_has_attr(scope, el, "disabled")
        || get_prop(scope, el, "disabled").is_some_and(|v| v.boolean_value(scope))
}

fn is_first_summary_of_details(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(par) = get_prop(scope, el, "parentElement").and_then(as_obj) else {
        return false;
    };
    if el_tag_upper(scope, par) != "DETAILS" {
        return false;
    }
    if let Some(kids) = get_prop(scope, par, "children").and_then(as_obj) {
        let len = get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(k) = idx_obj(scope, kids, i)
                && el_tag_upper(scope, k) == "SUMMARY"
            {
                return k.strict_equals(el.into());
            }
        }
    }
    false
}

fn details_has_direct_summary(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    if let Some(kids) = get_prop(scope, el, "children").and_then(as_obj) {
        let len = get_prop(scope, kids, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(k) = idx_obj(scope, kids, i)
                && el_tag_upper(scope, k) == "SUMMARY"
            {
                return true;
            }
        }
    }
    false
}

fn is_html_el(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    get_prop(scope, el, "namespaceURI")
        .filter(|v| v.is_string())
        .is_none_or(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml")
}

/// Pure-Rust activation classification on a `DomTree` node inside a single `DomReadView`.
fn classify_dom_node(
    rv: &diting_dom::DomReadView<'_>,
    id: diting_dom::NodeId,
    is_target: bool,
) -> Option<ActKind> {
    let node = rv.get(id)?;
    let diting_dom::NodeData::Element { name, attrs, .. } = &node.data else {
        return None;
    };
    let is_html = name.ns == diting_dom::diting_html5ever::ns!(html);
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
    if !is_html {
        if loc.eq_ignore_ascii_case("a") && has_attr("href") {
            return Some(ActKind::Link);
        }
        return None;
    }
    match loc {
        "input" => match get_attr("type") {
            Some(t) if t.eq_ignore_ascii_case("checkbox") => Some(ActKind::Checkbox),
            Some(t) if t.eq_ignore_ascii_case("radio") => Some(ActKind::Radio),
            Some(t) if t.eq_ignore_ascii_case("submit") || t.eq_ignore_ascii_case("image") => {
                Some(ActKind::Submit)
            }
            Some(t) if t.eq_ignore_ascii_case("reset") => Some(ActKind::Reset),
            Some(t) if t.eq_ignore_ascii_case("file") => Some(ActKind::File),
            _ => None,
        },
        "button" => match get_attr("type") {
            Some(t) if t.eq_ignore_ascii_case("reset") => Some(ActKind::Reset),
            Some(t) if t.eq_ignore_ascii_case("submit") => Some(ActKind::Submit),
            Some(t) if t.eq_ignore_ascii_case("button") => {
                if has_attr("commandfor") || has_attr("command") {
                    Some(ActKind::Command)
                } else {
                    None
                }
            }
            _ => {
                if has_attr("commandfor") || has_attr("command") {
                    Some(ActKind::Command)
                } else {
                    Some(ActKind::Submit)
                }
            }
        },
        "a" | "area" if has_attr("href") => Some(ActKind::Link),
        "summary" => {
            let pid = node.parent?;
            let pnode = rv.get(pid)?;
            if let diting_dom::NodeData::Element { name: pn, .. } = &pnode.data
                && pn.ns == diting_dom::diting_html5ever::ns!(html)
                && pn.local.as_str() == "details"
            {
                let mut c = pnode.first_child;
                while let Some(cid) = c {
                    if let Some(cn) = rv.get(cid) {
                        if let diting_dom::NodeData::Element { name: cn_name, .. } = &cn.data
                            && cn_name.local.as_str() == "summary"
                        {
                            return (cid == id).then_some(ActKind::Summary);
                        }
                        c = cn.next_sibling;
                    } else {
                        break;
                    }
                }
            }
            None
        }
        "label" => Some(ActKind::Label),
        "details" if is_target => {
            let mut c = node.first_child;
            while let Some(cid) = c {
                if let Some(cn) = rv.get(cid) {
                    if let diting_dom::NodeData::Element { name: cn_name, .. } = &cn.data
                        && cn_name.local.as_str() == "summary"
                    {
                        return None;
                    }
                    c = cn.next_sibling;
                } else {
                    break;
                }
            }
            Some(ActKind::Summary)
        }
        _ => None,
    }
}

fn classify_activation_el(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<ActKind> {
    // Fast-path via DomTree for packed native elements (falls back below for proxies/non-packed).
    if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        && nid >= 0
    {
        if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
            return None;
        }
        if let Some(res) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            classify_dom_node(&rv, diting_dom::NodeId::new(nid as u32), false)
        }) {
            return res;
        }
    }
    if crate::webidl::fetch::blob_form::get_prop(scope, el, "nodeType")
        .and_then(|v| v.int32_value(scope))
        != Some(1)
    {
        return None;
    }
    let tag = el_tag_upper(scope, el);
    if !is_html_el(scope, el) {
        if tag == "A" && el_has_attr(scope, el, "href") {
            return Some(ActKind::Link);
        }
        return None;
    }
    match tag.as_str() {
        "INPUT" => {
            let ty = el_attr_str(scope, el, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            match ty.as_str() {
                "checkbox" => Some(ActKind::Checkbox),
                "radio" => Some(ActKind::Radio),
                "submit" | "image" => Some(ActKind::Submit),
                "reset" => Some(ActKind::Reset),
                "file" => Some(ActKind::File),
                _ => None,
            }
        }
        "BUTTON" => {
            let ty = el_attr_str(scope, el, "type")
                .unwrap_or_default()
                .to_ascii_lowercase();
            match ty.as_str() {
                "reset" => Some(ActKind::Reset),
                "submit" => Some(ActKind::Submit),
                "button" => {
                    if el_has_attr(scope, el, "commandfor") || el_has_attr(scope, el, "command") {
                        Some(ActKind::Command)
                    } else {
                        None
                    }
                }
                _ => {
                    if el_has_attr(scope, el, "commandfor") || el_has_attr(scope, el, "command") {
                        Some(ActKind::Command)
                    } else {
                        Some(ActKind::Submit)
                    }
                }
            }
        }
        "A" | "AREA" if el_has_attr(scope, el, "href") => Some(ActKind::Link),
        "SUMMARY" if is_first_summary_of_details(scope, el) => Some(ActKind::Summary),
        "LABEL" => Some(ActKind::Label),
        _ => None,
    }
}

fn find_single_activation_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'s, v8::Object>,
    bubbles: bool,
    composed: bool,
) -> Option<(Local<'s, v8::Object>, ActKind)> {
    // Pure-Rust DomTree ancestor walk fast-path (zero V8 property gets per ancestor).
    if let Some((start_nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(target)
        && start_nid >= 0
        && let Some(found) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            let mut cur = Some(diting_dom::NodeId::new(start_nid as u32));
            let max_steps = if bubbles { 256 } else { 1 };
            for step in 0..max_steps {
                let Some(id) = cur else {
                    break;
                };
                if let Some(kind) = classify_dom_node(&rv, id, step == 0) {
                    return Some((id.raw() as i32, kind));
                }
                if !bubbles {
                    break;
                }
                let Some(node) = rv.get(id) else {
                    break;
                };
                cur = node
                    .parent
                    .or_else(|| if composed { rv.shadow_host(id) } else { None });
            }
            None
        })
    {
        return found.and_then(|(nid, kind)| {
            if nid == start_nid {
                Some((target, kind))
            } else if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, nid) {
                Some((hit, kind))
            } else {
                as_obj(super::dom_wrap_sel::wrap_nid_fast(scope, global, nid)).map(|o| (o, kind))
            }
        });
    }
    let mut cur: Option<Local<v8::Object>> = Some(target);
    let max_steps = if bubbles { 256 } else { 1 };
    for step in 0..max_steps {
        let Some(n) = cur else {
            break;
        };
        if let Some(kind) = classify_activation_el(scope, n) {
            return Some((n, kind));
        }
        if step == 0
            && is_html_el(scope, n)
            && el_tag_upper(scope, n) == "DETAILS"
            && !details_has_direct_summary(scope, n)
        {
            return Some((n, ActKind::Summary));
        }
        if !bubbles {
            break;
        }
        let next = crate::webidl::fetch::blob_form::get_prop(scope, n, "parentNode")
            .filter(|v| v.is_object() && !v.is_null())
            .or_else(|| {
                if composed {
                    crate::webidl::fetch::blob_form::get_prop(scope, n, "host")
                        .filter(|v| v.is_object() && !v.is_null())
                } else {
                    None
                }
            })
            .and_then(as_obj);
        cur = next.filter(|p| !p.strict_equals(n.into()));
    }
    None
}

fn is_in_disabled_fieldset(
    rv: &diting_dom::DomReadView<'_>,
    id: diting_dom::NodeId,
    parent: Option<diting_dom::NodeId>,
) -> bool {
    let mut child_id = id;
    let mut cur = parent;
    for _ in 0..256 {
        let Some(pid) = cur else {
            break;
        };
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
            let mut first_legend = None;
            let mut fc = pnode.first_child;
            while let Some(cid) = fc {
                let Some(cn) = rv.get(cid) else {
                    break;
                };
                if let diting_dom::NodeData::Element { name: cname, .. } = &cn.data
                    && cname.local.as_str().eq_ignore_ascii_case("legend")
                {
                    first_legend = Some(cid);
                    break;
                }
                fc = cn.next_sibling;
            }
            if first_legend != Some(child_id) {
                return true;
            }
        }
        child_id = pid;
        cur = pnode.parent;
    }
    false
}

/// Pure-Rust checkbox pre-click flip directly on `DomTree`, fusing disabled
/// preflight, live-checked/indeterminate read, epoch bump, and layout
/// invalidation into a single zero-TLS `with_dom_core_tree_host_fast` borrow.
fn checkbox_pre_click_native_direct(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<(i32, bool, bool)> {
    let nid = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        .filter(|&n| n >= 0)?;
    let clean_after_reset = is_checked_clean_after_reset_fast(scope, el);
    let (old_checked, old_ind) =
        crate::dom_core::mutate::with_dom_core_tree_host_fast(scope, |c, dom, h| {
            let has_checked_attr = {
                let rv = dom.read_view();
                let id = diting_dom::NodeId::new(nid as u32);
                let node = rv.get(id)?;
                let diting_dom::NodeData::Element { attrs, .. } = &node.data else {
                    return None;
                };
                if attrs
                    .iter()
                    .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "disabled")
                    || is_in_disabled_fieldset(&rv, id, node.parent)
                {
                    return None;
                }
                attrs
                    .iter()
                    .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "checked")
            };
            let dd = crate::dom_direct::DirectDom(dom);
            let old_checked = if !clean_after_reset {
                let lc = dd.get_live_checked(nid);
                if lc >= 0 { lc == 1 } else { has_checked_attr }
            } else {
                has_checked_attr
            };
            let old_ind = dd.get_live_indeterminate(nid);
            c.bump_mutation_epoch();
            let conn = dd.set_live_checked(nid, !old_checked);
            if old_ind {
                dd.set_live_indeterminate(nid, false);
            }
            if let Some(conn) = conn
                && let Some(host) = h
            {
                host.invalidate_layout(conn);
            }
            Some((old_checked, old_ind))
        })
        .flatten()?;
    if clean_after_reset {
        set_checked_clean_after_reset_fast(scope, el, false);
    }
    Some((nid, old_checked, old_ind))
}

fn checkbox_cancel_native_direct(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    nid: i32,
    oc: bool,
    oi: bool,
) {
    set_checked_clean_after_reset_fast(scope, el, false);
    let _ = crate::dom_core::mutate::with_dom_core_tree_host_fast(scope, |c, dom, h| {
        c.bump_mutation_epoch();
        let dd = crate::dom_direct::DirectDom(dom);
        let conn = dd.set_live_checked(nid, oc);
        dd.set_live_indeterminate(nid, oi);
        if let Some(conn) = conn
            && let Some(host) = h
        {
            host.invalidate_layout(conn);
        }
    });
}

fn dispatch_checkbox_commit_events(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    for (ename, composed) in [(b"input".as_slice(), true), (b"change".as_slice(), false)] {
        v8::tc_scope!(let tc, scope);
        let ek = istr(tc, ename);
        let ev_opt = crate::native::event::create_native_event_direct(
            tc, global, ek, true, false, composed, true,
        )
        .or_else(|| {
            let ev_ctor = crate::webidl::core::v8_util::prop_fn(tc, global, "Event")?;
            let init = v8::Object::new(tc);
            let tr: Local<v8::Value> = v8::Boolean::new(tc, true).into();
            let k_bub = istr(tc, b"bubbles");
            let _ = init.set(tc, k_bub.into(), tr);
            if composed {
                let k_comp = istr(tc, b"composed");
                let _ = init.set(tc, k_comp.into(), tr);
            }
            let ev = ev_ctor.new_instance(tc, &[ek.into(), init.into()])?;
            if let Some(st) = crate::native::event::state_of(tc, ev) {
                st.set_index(tc, crate::native::event::S_TRUSTED, tr);
            }
            Some(ev)
        });
        if let Some(ev) = ev_opt {
            let _ = crate::native::event_target::dispatch_maybe_direct(tc, global, el, ev);
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

fn pre_click_flip_allowing_disabled<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    kind: ActKind,
) -> Option<Local<'s, v8::Value>> {
    if let Some(res) = call_global(scope, global, "_preClickFlip", &[el.into()])
        && !res.is_null_or_undefined()
    {
        return Some(res);
    }
    if !matches!(kind, ActKind::Checkbox | ActKind::Radio) || !el_is_disabled(scope, el) {
        return None;
    }
    let old_checked = get_prop(scope, el, "checked").is_some_and(|v| v.boolean_value(scope));
    let old_ind = get_prop(scope, el, "indeterminate").is_some_and(|v| v.boolean_value(scope));
    let nid = crate::dom_wrapper::dom_node_nid(scope, el)?;
    let next_checked = if kind == ActKind::Radio {
        true
    } else {
        !old_checked
    };
    crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.set_live_checked(nid, next_checked));
    let st = v8::Object::new(scope);
    let ty_s = v8_str(scope, kind.as_str());
    let oc_v = v8::Boolean::new(scope, old_checked);
    let oi_v = v8::Boolean::new(scope, old_ind);
    let tr = v8::Boolean::new(scope, true);
    let nl = v8::null(scope);
    set_prop(scope, st, "el", el.into());
    set_prop(scope, st, "type", ty_s.into());
    set_prop(scope, st, "oldChecked", oc_v.into());
    set_prop(scope, st, "oldIndeterminate", oi_v.into());
    set_prop(scope, st, "radioStates", nl.into());
    set_prop(scope, st, "disabledPre", tr.into());
    Some(st.into())
}

enum ClickFlip<'s> {
    NativeCheckbox {
        nid: i32,
        old_checked: bool,
        old_ind: bool,
    },
    JsFlip(Local<'s, v8::Value>),
}

/// Stack-allocated click activation token passed directly from pre-dispatch to
/// post-dispatch in Rust (zero V8 Object allocations for native clicks).
pub(crate) struct ClickActToken<'s> {
    act_el: Local<'s, v8::Object>,
    kind: ActKind,
    orig_target: Local<'s, v8::Object>,
    flip: Option<ClickFlip<'s>>,
}

pub(crate) fn act_pre_click_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'s, v8::Object>,
    ev: Local<'_, v8::Object>,
    bubbles: bool,
    composed: bool,
) -> Option<ClickActToken<'s>> {
    if !super::uievent_api::is_mouse_event_fast(scope, ev)
        && !from_el_click_fast(scope, ev)
        && !crate::webidl::core::value_families::is_instance_of_global(
            scope,
            global,
            ev.into(),
            "MouseEvent",
        )
    {
        return None;
    }
    let (act_el, kind) = find_single_activation_target(scope, global, target, bubbles, composed)?;
    let flip = if kind == ActKind::Checkbox {
        if let Some((nid, old_checked, old_ind)) = checkbox_pre_click_native_direct(scope, act_el) {
            Some(ClickFlip::NativeCheckbox {
                nid,
                old_checked,
                old_ind,
            })
        } else {
            pre_click_flip_allowing_disabled(scope, global, act_el, kind).map(ClickFlip::JsFlip)
        }
    } else if kind == ActKind::Radio {
        pre_click_flip_allowing_disabled(scope, global, act_el, kind).map(ClickFlip::JsFlip)
    } else {
        None
    };
    Some(ClickActToken {
        act_el,
        kind,
        orig_target: target,
        flip,
    })
}

pub(crate) fn act_pre_click<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let ev = peek_active_dispatch_ev(scope, global)?;
    if !super::uievent_api::is_mouse_event_fast(scope, ev)
        && !from_el_click_fast(scope, ev)
        && !crate::webidl::core::value_families::is_instance_of_global(
            scope,
            global,
            ev.into(),
            "MouseEvent",
        )
    {
        return None;
    }
    let (bubbles, composed) = if let Some(st) = crate::native::event::state_of(scope, ev) {
        let b = st
            .get_index(scope, crate::native::event::S_BUBBLES)
            .is_some_and(|v| v.boolean_value(scope));
        let c = st
            .get_index(scope, crate::native::event::S_COMPOSED)
            .is_some_and(|v| v.boolean_value(scope));
        (b, c)
    } else {
        let b = get_prop(scope, ev, "bubbles").is_some_and(|v| v.boolean_value(scope));
        let c = get_prop(scope, ev, "composed").is_some_and(|v| v.boolean_value(scope));
        (b, c)
    };
    let (act_el, kind) = find_single_activation_target(scope, global, target, bubbles, composed)?;
    let flip = if matches!(kind, ActKind::Checkbox | ActKind::Radio) {
        pre_click_flip_allowing_disabled(scope, global, act_el, kind)
    } else {
        None
    };
    let tok = v8::Object::new(scope);
    let ks = v8_str(scope, kind.as_str());
    set_prop(scope, tok, "actEl", act_el.into());
    set_prop(scope, tok, "kind", ks.into());
    set_prop(scope, tok, "target", target.into());
    if let Some(f) = flip {
        set_prop(scope, tok, "flip", f);
    }
    Some(tok.into())
}

fn run_single_activation_behavior(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    act_el: Local<'_, v8::Object>,
    kind: ActKind,
    orig_target: Local<'_, v8::Object>,
    ev_opt: Option<Local<'_, v8::Object>>,
) {
    match kind {
        ActKind::Checkbox | ActKind::Radio => {}
        ActKind::File => {
            if !el_is_disabled(scope, act_el)
                && matches!(classify_activation_el(scope, act_el), Some(ActKind::File))
            {
                maybe_consume_picker_activation(scope, global, act_el);
                let _ = crate::webidl::dom::domcore_elem_ext::record_file_chooser_if_intercepted(
                    scope, global, act_el,
                );
            }
        }
        ActKind::Submit => {
            // fast-path: non-packed / proxy elements fall through to the JS fallback checks below.
            if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(act_el)
                && nid >= 0
                && (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) != 0
                && let Some(skip) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                    let rv = h.0.read_view();
                    let id = diting_dom::NodeId::new(nid as u32);
                    let Some(node) = rv.get(id) else {
                        return true;
                    };
                    let diting_dom::NodeData::Element { attrs, .. } = &node.data else {
                        return true;
                    };
                    if attrs
                        .iter()
                        .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "disabled")
                    {
                        return true;
                    }
                    if classify_dom_node(&rv, id, false) != Some(ActKind::Submit) {
                        return true;
                    }
                    let has_form_attr = attrs
                        .iter()
                        .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "form");
                    if !has_form_attr {
                        let mut cur = node.parent;
                        let mut found_form = false;
                        for _ in 0..256 {
                            let Some(pid) = cur else {
                                break;
                            };
                            let Some(pn) = rv.get(pid) else {
                                break;
                            };
                            if let diting_dom::NodeData::Element { name, .. } = &pn.data
                                && name.ns == diting_dom::diting_html5ever::ns!(html)
                                && name.local.as_str() == "form"
                            {
                                found_form = true;
                                break;
                            }
                            cur = pn.parent;
                        }
                        if !found_form {
                            return true;
                        }
                    }
                    false
                })
                && skip
            {
                return;
            }
            if el_is_disabled(scope, act_el)
                || !crate::webidl::fetch::blob_form::get_prop(scope, act_el, "isConnected")
                    .is_some_and(|v| v.boolean_value(scope))
            {
                return;
            }
            if !matches!(classify_activation_el(scope, act_el), Some(ActKind::Submit)) {
                return;
            }
            if let Some(form) =
                crate::webidl::fetch::blob_form::get_prop(scope, act_el, "form").and_then(as_obj)
                && crate::webidl::fetch::blob_form::get_prop(scope, form, "isConnected")
                    .is_some_and(|v| v.boolean_value(scope))
            {
                let is_img_input = el_tag_upper(scope, act_el) == "INPUT"
                    && el_attr_str(scope, act_el, "type")
                        .is_some_and(|t| t.eq_ignore_ascii_case("image"));
                if is_img_input && let Some(ev) = ev_opt {
                    let from_el_click = from_el_click_fast(scope, ev);
                    let is_mouse_ev = crate::webidl::core::value_families::is_instance_of_global(
                        scope,
                        global,
                        ev.into(),
                        "MouseEvent",
                    );
                    if is_mouse_ev && !from_el_click {
                        let cx = get_prop(scope, ev, "clientX")
                            .and_then(|v| v.number_value(scope))
                            .filter(|n| n.is_finite())
                            .unwrap_or(0.0);
                        let cy = get_prop(scope, ev, "clientY")
                            .and_then(|v| v.number_value(scope))
                            .filter(|n| n.is_finite())
                            .unwrap_or(0.0);
                        let (left, top) = {
                            v8::tc_scope!(let tc, scope);
                            let rect = call_method(tc, act_el, "getBoundingClientRect", &[])
                                .and_then(as_obj);
                            if tc.has_caught() {
                                diting_runtime::tc_reset_safe!(tc);
                            }
                            rect.map(|r| {
                                let l = get_prop(tc, r, "left")
                                    .and_then(|v| v.number_value(tc))
                                    .filter(|n| n.is_finite())
                                    .unwrap_or(0.0);
                                let t = get_prop(tc, r, "top")
                                    .and_then(|v| v.number_value(tc))
                                    .filter(|n| n.is_finite())
                                    .unwrap_or(0.0);
                                (l, t)
                            })
                            .unwrap_or((0.0, 0.0))
                        };
                        let (ox_f, oy_f) = match (
                            get_prop(scope, ev, "offsetX")
                                .and_then(|v| v.number_value(scope))
                                .filter(|n| n.is_finite()),
                            get_prop(scope, ev, "offsetY")
                                .and_then(|v| v.number_value(scope))
                                .filter(|n| n.is_finite()),
                        ) {
                            (Some(ox), Some(oy)) => (ox, oy),
                            _ => (cx - left, cy - top),
                        };
                        let xy_s = format!("{},{}", ox_f.floor() as i64, oy_f.floor() as i64);
                        let xyv = v8_str(scope, &xy_s);
                        set_prop(scope, act_el, "_ditingLastClickXY", xyv.into());
                        let dx_s = crate::webidl::svg::svg_values::fmt_num(scope, ox_f);
                        let dy_s = crate::webidl::svg::svg_values::fmt_num(scope, oy_f);
                        let dxy_v = v8_str(scope, &format!("{dx_s},{dy_s}"));
                        set_prop(scope, act_el, "_ditingLastDialogClickXY", dxy_v.into());
                    }
                }
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, form, "requestSubmit", &[act_el.into()]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
                if is_img_input {
                    let undef = v8::undefined(tc);
                    set_prop(tc, act_el, "_ditingLastClickXY", undef.into());
                    set_prop(tc, act_el, "_ditingLastDialogClickXY", undef.into());
                }
            }
        }
        ActKind::Reset => {
            if el_is_disabled(scope, act_el) {
                return;
            }
            if let Some(form) = get_prop(scope, act_el, "form").and_then(as_obj) {
                let _ = call_method(scope, form, "reset", &[]);
            }
        }
        ActKind::Command => {
            if el_is_disabled(scope, act_el) {
                return;
            }
            let target = get_prop(scope, act_el, "commandForElement")
                .and_then(as_obj)
                .or_else(|| {
                    let id = el_attr_str(scope, act_el, "commandfor")?;
                    if id.is_empty() {
                        return None;
                    }
                    let root = call_method(scope, act_el, "getRootNode", &[])
                        .and_then(as_obj)
                        .or_else(|| get_prop(scope, act_el, "ownerDocument").and_then(as_obj))?;
                    let id_v = v8_str(scope, &id);
                    call_method(scope, root, "getElementById", &[id_v.into()]).and_then(as_obj)
                });
            let Some(target) = target else {
                return;
            };
            let cmd = get_prop(scope, act_el, "command")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
                .or_else(|| el_attr_str(scope, act_el, "command").map(|s| s.to_ascii_lowercase()))
                .unwrap_or_default();
            if cmd.is_empty() {
                return;
            }
            let mut allow_default = true;
            if let Some(ce_ctor) = get_prop(scope, global, "CommandEvent")
                .or_else(|| get_prop(scope, global, "Event"))
                .and_then(as_fn)
            {
                let init = v8::Object::new(scope);
                let tr = v8::Boolean::new(scope, true);
                let cv = v8_str(scope, &cmd);
                set_prop(scope, init, "cancelable", tr.into());
                set_prop(scope, init, "source", act_el.into());
                set_prop(scope, init, "command", cv.into());
                let ty = v8_str(scope, "command");
                v8::tc_scope!(let tc, scope);
                if let Some(cev) = ce_ctor.new_instance(tc, &[ty.into(), init.into()]) {
                    if let Some(st) = crate::native::event::state_of(tc, cev) {
                        let t2 = v8::Boolean::new(tc, true);
                        st.set_index(tc, crate::native::event::S_TRUSTED, t2.into());
                    }
                    if let Some(r) = call_method(tc, target, "dispatchEvent", &[cev.into()]) {
                        allow_default = r.boolean_value(tc);
                    }
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            if !allow_default {
                return;
            }
            let target_tag = el_tag_upper(scope, target);
            if target_tag == "DIALOG"
                && matches!(cmd.as_str(), "show-modal" | "close" | "request-close")
            {
                crate::webidl::html::html_dialog::dialog_invoke_command(
                    scope, global, target, &cmd, act_el,
                );
            } else if matches!(
                cmd.as_str(),
                "toggle-popover" | "show-popover" | "hide-popover"
            ) {
                let opts = v8::Object::new(scope);
                set_prop(scope, opts, "source", act_el.into());
                let mth = match cmd.as_str() {
                    "toggle-popover" => "togglePopover",
                    "show-popover" => "showPopover",
                    _ => "hidePopover",
                };
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, target, mth, &[opts.into()]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
        ActKind::Link => {
            let Some(href) = el_attr_str(scope, act_el, "href") else {
                return;
            };
            if href.trim().is_empty() {
                return;
            }
            let pk = orig_post_click_priv(scope);
            if let Some(orig_fn) = global.get_private(scope, pk).and_then(as_fn) {
                let _ = orig_fn.call(scope, global.into(), &[act_el.into()]);
            }
        }
        ActKind::Summary => {
            if el_tag_upper(scope, act_el) == "DETAILS" {
                let cur_open =
                    get_prop(scope, act_el, "open").is_some_and(|v| v.boolean_value(scope));
                let next_open = v8::Boolean::new(scope, !cur_open);
                set_prop(scope, act_el, "open", next_open.into());
            } else {
                let _ = call_global(scope, global, "__summaryActivation", &[act_el.into()]);
            }
        }
        ActKind::Label => {
            const INTERACTIVE_SEL: &str = "a[href],area[href],audio[controls],button,details,embed,iframe,img[usemap],input:not([type=hidden]),label,select,textarea,video[controls]";
            let sel_v = v8_str(scope, INTERACTIVE_SEL);
            let mut cur: Option<Local<v8::Object>> = Some(orig_target);
            let mut blocked = false;
            for _ in 0..256 {
                let Some(n) = cur else {
                    break;
                };
                if n.strict_equals(act_el.into()) {
                    break;
                }
                if get_prop(scope, n, "nodeType").and_then(|v| v.int32_value(scope)) == Some(1)
                    && is_html_el(scope, n)
                    && call_method(scope, n, "matches", &[sel_v.into()])
                        .is_some_and(|v| v.boolean_value(scope))
                {
                    blocked = true;
                    break;
                }
                cur = get_prop(scope, n, "parentNode").and_then(as_obj);
            }
            if !blocked
                && let Some(ctrl) = get_prop(scope, act_el, "control").and_then(as_obj)
                && !ctrl.strict_equals(orig_target.into())
                && !el_is_disabled(scope, ctrl)
            {
                if let Some(orig_ev) = ev_opt {
                    let is_trusted = get_prop(scope, orig_ev, "isTrusted")
                        .is_some_and(|v| v.boolean_value(scope));
                    let is_ptr = crate::webidl::core::value_families::is_instance_of_global(
                        scope,
                        global,
                        orig_ev.into(),
                        "PointerEvent",
                    );
                    let ctor_name = if is_ptr { "PointerEvent" } else { "MouseEvent" };
                    if let Some(ctor) = get_prop(scope, global, ctor_name).and_then(as_fn) {
                        let init = v8::Object::new(scope);
                        let tr = v8::Boolean::new(scope, true);
                        set_prop(scope, init, "bubbles", tr.into());
                        set_prop(scope, init, "cancelable", tr.into());
                        set_prop(scope, init, "composed", tr.into());
                        for k in [
                            "view",
                            "detail",
                            "screenX",
                            "screenY",
                            "clientX",
                            "clientY",
                            "ctrlKey",
                            "shiftKey",
                            "altKey",
                            "metaKey",
                            "button",
                            "buttons",
                            "pointerId",
                            "pointerType",
                            "isPrimary",
                            "width",
                            "height",
                            "pressure",
                        ] {
                            if let Some(v) = get_prop(scope, orig_ev, k)
                                && !v.is_undefined()
                            {
                                set_prop(scope, init, k, v);
                            }
                        }
                        let ck = v8_str(scope, "click");
                        if let Some(fwd) = ctor.new_instance(scope, &[ck.into(), init.into()]) {
                            if is_trusted
                                && let Some(st) = crate::native::event::state_of(scope, fwd)
                            {
                                st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
                            }
                            let _ = call_method(scope, ctrl, "dispatchEvent", &[fwd.into()]);
                            return;
                        }
                    }
                }
                let _ = call_method(scope, ctrl, "click", &[]);
            }
        }
    }
}

fn maybe_consume_picker_activation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if el_tag_upper(scope, el) != "INPUT" || el_is_disabled(scope, el) {
        return;
    }
    let ty = el_attr_str(scope, el, "type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(
        ty.as_str(),
        "color" | "date" | "datetime-local" | "file" | "month" | "time" | "week"
    ) {
        return;
    }
    let fl = v8::Boolean::new(scope, false);
    if let Some(ua) = get_prop(scope, el, "ownerDocument")
        .and_then(as_obj)
        .and_then(|d| get_prop(scope, d, "defaultView"))
        .and_then(as_obj)
        .and_then(|w| get_prop(scope, w, "navigator"))
        .and_then(as_obj)
        .and_then(|n| get_prop(scope, n, "userActivation"))
        .and_then(as_obj)
    {
        set_prop(scope, ua, "_isActive", fl.into());
    }
    if let Some(ua) = get_prop(scope, global, "navigator")
        .and_then(as_obj)
        .and_then(|n| get_prop(scope, n, "userActivation"))
        .and_then(as_obj)
    {
        set_prop(scope, ua, "_isActive", fl.into());
    }
    if let Some(ua) =
        crate::webidl::core::v8_util::priv_get_obj(scope, global, b"diting#g:userActivation")
    {
        set_prop(scope, ua, "_isActive", fl.into());
    }
}

fn post_click_no_token(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
    dp: bool,
) {
    if dp {
        return;
    }
    let ev_l = Local::new(scope, ev);
    let Some(ev_target) = crate::native::event::state_of(scope, ev_l)
        .and_then(|st| st.get_index(scope, crate::native::event::S_TARGET))
        .and_then(as_obj)
        .or_else(|| get_prop(scope, ev, "target").and_then(as_obj))
    else {
        return;
    };
    // fast-path: non-packed / proxy targets fall back to `el_tag_upper` in the `else` arm.
    let is_input_or_btn = if let Some((nid, brand)) =
        crate::dom_wrapper::dom_node_nid_and_brand_fast(ev_target)
        && nid >= 0
    {
        if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
            false
        } else {
            crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                let rv = h.0.read_view();
                matches!(
                    rv.get(diting_dom::NodeId::new(nid as u32)).map(|n| &n.data),
                    Some(diting_dom::NodeData::Element { name, .. })
                        if name.local.as_str().eq_ignore_ascii_case("input")
                            || name.local.as_str().eq_ignore_ascii_case("button")
                )
            })
            .unwrap_or(false)
        }
    } else {
        matches!(el_tag_upper(scope, ev_target).as_str(), "INPUT" | "BUTTON")
    };
    if is_input_or_btn {
        maybe_consume_picker_activation(scope, global, ev_target);
        if let Some(new_kind @ (ActKind::Submit | ActKind::Reset | ActKind::File)) =
            classify_activation_el(scope, ev_target)
        {
            run_single_activation_behavior(scope, global, ev_target, new_kind, ev_target, Some(ev));
        }
    }
}

fn finish_js_flip_post(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
    act_el: Local<'_, v8::Object>,
    orig_target: Local<'_, v8::Object>,
    flip: Local<'_, v8::Value>,
    dp: bool,
) -> Option<bool> {
    if dp {
        if let Some(fo) = as_obj(flip)
            && get_prop(scope, fo, "disabledPre").is_some_and(|v| v.boolean_value(scope))
        {
            if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, act_el) {
                let oc = get_prop(scope, fo, "oldChecked").is_some_and(|v| v.boolean_value(scope));
                crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                    d.set_live_checked(nid, oc)
                });
            }
            return None;
        }
        let _ = call_global(scope, global, "_cancelPreClickFlip", &[flip]);
        return None;
    }
    match classify_activation_el(scope, act_el) {
        Some(ActKind::Checkbox | ActKind::Radio) => {
            let _ = call_global(scope, global, "_commitPreClickFlip", &[flip]);
            if let Some(fo) = as_obj(flip) {
                let el_checked =
                    get_prop(scope, act_el, "checked").is_some_and(|v| v.boolean_value(scope));
                let old_checked =
                    get_prop(scope, fo, "oldChecked").is_some_and(|v| v.boolean_value(scope));
                if el_checked != old_checked {
                    let dp2 = get_prop(scope, ev, "defaultPrevented")
                        .is_some_and(|v| v.boolean_value(scope));
                    return Some(!dp2);
                }
            }
        }
        Some(new_kind @ (ActKind::Submit | ActKind::Reset | ActKind::File)) => {
            run_single_activation_behavior(scope, global, act_el, new_kind, orig_target, Some(ev));
        }
        _ => {
            maybe_consume_picker_activation(scope, global, act_el);
        }
    }
    None
}

pub(crate) fn act_post_click_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
    dp: bool,
    tok_opt: Option<ClickActToken<'_>>,
) -> Option<bool> {
    let Some(tok) = tok_opt else {
        post_click_no_token(scope, global, ev, dp);
        return None;
    };
    let ClickActToken {
        act_el,
        kind,
        orig_target,
        flip,
    } = tok;
    if let Some(f) = flip {
        match f {
            ClickFlip::NativeCheckbox {
                nid,
                old_checked,
                old_ind,
            } => {
                if dp {
                    checkbox_cancel_native_direct(scope, act_el, nid, old_checked, old_ind);
                    return None;
                }
                let clean_after_reset = is_checked_clean_after_reset_fast(scope, act_el);
                let post = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                    let (cur_kind, has_checked_attr, connected) = {
                        let rv = h.0.read_view();
                        let id = diting_dom::NodeId::new(nid as u32);
                        let cur_kind = classify_dom_node(&rv, id, false);
                        if matches!(cur_kind, Some(ActKind::Checkbox | ActKind::Radio)) {
                            let has_attr = rv.get(id).is_some_and(|n| {
                                matches!(
                                    &n.data,
                                    diting_dom::NodeData::Element { attrs, .. }
                                        if attrs.iter().any(|a| a.name.ns.is_empty()
                                            && a.name.local.as_str() == "checked")
                                )
                            });
                            (cur_kind, has_attr, rv.is_connected(id))
                        } else {
                            (cur_kind, false, false)
                        }
                    };
                    if matches!(cur_kind, Some(ActKind::Checkbox | ActKind::Radio)) {
                        let cur_checked = if !clean_after_reset {
                            let lc = h.get_live_checked(nid);
                            if lc >= 0 { lc == 1 } else { has_checked_attr }
                        } else {
                            has_checked_attr
                        };
                        (cur_kind, cur_checked, connected)
                    } else {
                        (cur_kind, old_checked, false)
                    }
                });
                let (cur_kind, cur_checked, connected) = match post {
                    Some(v) => v,
                    None => (classify_activation_el(scope, act_el), old_checked, false),
                };
                match cur_kind {
                    Some(ActKind::Checkbox | ActKind::Radio) => {
                        if cur_checked != old_checked {
                            if connected
                                || crate::dom_wrapper::wrapper_is_in_live_iframe(scope, nid)
                            {
                                dispatch_checkbox_commit_events(scope, global, act_el);
                            }
                            let ev_l = Local::new(scope, ev);
                            let dp2 = crate::native::event::state_of(scope, ev_l)
                                .and_then(|st| {
                                    st.get_index(scope, crate::native::event::S_PREVENTED)
                                })
                                .is_some_and(|v| v.is_true());
                            return Some(!dp2);
                        }
                    }
                    Some(new_kind @ (ActKind::Submit | ActKind::Reset | ActKind::File)) => {
                        run_single_activation_behavior(
                            scope,
                            global,
                            act_el,
                            new_kind,
                            orig_target,
                            Some(ev),
                        );
                    }
                    _ => {
                        maybe_consume_picker_activation(scope, global, act_el);
                    }
                }
                return None;
            }
            ClickFlip::JsFlip(fv) => {
                return finish_js_flip_post(scope, global, ev, act_el, orig_target, fv, dp);
            }
        }
    }
    if dp {
        return None;
    }
    let is_input = if let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(act_el)
        && nid >= 0
    {
        crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            matches!(
                rv.get(diting_dom::NodeId::new(nid as u32)).map(|n| &n.data),
                Some(diting_dom::NodeData::Element { name, .. })
                    if name.local.as_str().eq_ignore_ascii_case("input")
            )
        })
        .unwrap_or(false)
    } else {
        el_tag_upper(scope, act_el) == "INPUT"
    };
    let eff_kind = if is_input {
        maybe_consume_picker_activation(scope, global, act_el);
        classify_activation_el(scope, act_el).unwrap_or(kind)
    } else {
        kind
    };
    run_single_activation_behavior(scope, global, act_el, eff_kind, orig_target, Some(ev));
    None
}

pub(crate) fn act_post_click(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev: Local<'_, v8::Object>,
    tok_v: Local<'_, v8::Value>,
) -> Option<bool> {
    let dp = get_prop(scope, ev, "defaultPrevented").is_some_and(|v| v.boolean_value(scope));
    let Some(tok) = as_obj(tok_v) else {
        post_click_no_token(scope, global, ev, dp);
        return None;
    };
    let act_el = get_prop(scope, tok, "actEl").and_then(as_obj)?;
    let kind_s = get_prop(scope, tok, "kind")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let kind = ActKind::from_str(&kind_s)?;
    let orig_target = get_prop(scope, tok, "target")
        .and_then(as_obj)
        .unwrap_or(act_el);
    if let Some(flip) = get_prop(scope, tok, "flip").filter(|v| v.boolean_value(scope)) {
        return finish_js_flip_post(scope, global, ev, act_el, orig_target, flip, dp);
    }
    if dp {
        return None;
    }
    let eff_kind = if el_tag_upper(scope, act_el) == "INPUT" {
        maybe_consume_picker_activation(scope, global, act_el);
        classify_activation_el(scope, act_el).unwrap_or(kind)
    } else {
        kind
    };
    run_single_activation_behavior(scope, global, act_el, eff_kind, orig_target, Some(ev));
    None
}

webidl_cb!(pub(crate) fn cb_post_click_activation_v2(scope, global, args) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let ev_opt = as_obj(args.get(1));
    if let Some((act_el, kind)) = find_single_activation_target(scope, global, target, true, true)
        && !matches!(kind, ActKind::Checkbox | ActKind::Radio) {
            run_single_activation_behavior(scope, global, act_el, kind, target, ev_opt);
        }
});

pub(crate) fn install_click_activation_override(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(orig) = get_prop(scope, global, "_postClickActivation").filter(|v| v.is_function())
    {
        let priv_k = orig_post_click_priv(scope);
        let _ = global.set_private(scope, priv_k, orig);
        if let Some(f) = make_native_fn(
            scope,
            cb_post_click_activation_v2,
            "_postClickActivation",
            1,
            None,
        ) {
            let pk = istr(scope, b"_postClickActivation");
            let _ = global.define_own_property(
                scope,
                pk.into(),
                f.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }
}
