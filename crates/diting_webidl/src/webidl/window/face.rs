//! Form-Associated Custom Elements (FACE) lifecycle, form/label/validity/FormData
//! integration, and `adoptNode` custom-element reaction helpers.

use crate::arena::ArenaHandle;
use crate::webidl::core::v8_util::{
    as_obj, idx_arr, idx_obj, priv_get_bool, priv_set_bool, prop_arr, prop_bool, prop_i32,
    prop_obj, prop_str_lossy, prop_u32,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::dom::custom_elements_core::{ce_get, ce_set};
use crate::webidl::fetch::blob_form::{call_global, get_prop, v8_str};
use crate::webidl::fetch::form_data::form_data_push_val;
use crate::webidl::html::htmlelem_core::def_own_hidden;
use v8::Local;

pub(crate) fn is_face(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let Some(target) = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el) else {
        return false;
    };
    let k = v8_str(scope, "_isFace");
    if target.has_own_property(scope, k.into()) != Some(true) {
        return false;
    }
    target
        .get(scope, k.into())
        .is_some_and(|v| v.boolean_value(scope))
}

#[inline]
fn face_ever(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    priv_get_bool(scope, global, b"diting#g:faceEver")
}

pub(crate) fn dom_cmd_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cmd: &str,
    arg2: &str,
) {
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0) else {
        return;
    };
    let _ = crate::dom_direct::with_dom_tree_ref(scope, |d| match cmd {
        "ce_state_add" => d.ce_state_add(nid, arg2.to_string()),
        "ce_state_del" => d.ce_state_del(nid, arg2),
        "ce_state_clear" => d.ce_state_clear(nid),
        "ce_face_mark" => d.ce_face_mark(nid, arg2 == "1"),
        "ce_validity_mark" => d.ce_validity_mark(nid, arg2 == "1"),
        _ => {}
    });
    if matches!(
        cmd,
        "ce_state_add" | "ce_state_del" | "ce_state_clear" | "ce_validity_mark"
    ) {
        crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
    }
}

pub(crate) fn face_mark_if_needed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cls: Local<'_, v8::Object>,
) {
    let fa = prop_bool(scope, cls, "formAssociated");
    if !fa {
        return;
    }
    let tru = v8::Boolean::new(scope, true);
    def_own_hidden(scope, el, "_isFace", tru.into());
    priv_set_bool(scope, global, b"diting#g:faceEver", true);
    dom_cmd_nid(scope, global, el, "ce_face_mark", "1");
}

pub(crate) fn face_form_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    if !is_face(scope, el) {
        return v8::null(scope).into();
    }
    crate::webidl::html::html_input_sanitize::resolve_control_form_owner(scope, global, el)
}

pub(crate) fn face_disabled(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let dk = v8_str(scope, "disabled");
    let has_dis = call_method(scope, el, "hasAttribute", &[dk.into()])
        .is_some_and(|v| v.boolean_value(scope));
    has_dis || crate::webidl::html::form_validation::fieldset_disabled(scope, el)
}

pub(crate) fn sync_face_form_one(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if !is_face(scope, el) {
        return;
    }
    let cur = face_form_owner(scope, global, el);
    let prev = get_prop(scope, el, "_lastFaceForm")
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    if cur.strict_equals(prev) {
        return;
    }
    def_own_hidden(scope, el, "_lastFaceForm", cur);
    if get_prop(scope, el, "formAssociatedCallback").is_some_and(|v| v.is_function()) {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, el, "formAssociatedCallback", &[cur]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

pub(crate) fn sync_face_disabled_one(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    if !is_face(scope, el) {
        return;
    }
    let cur = face_disabled(scope, el);
    let prev = prop_bool(scope, el, "_lastFaceDisabled");
    if cur == prev {
        return;
    }
    let bv = v8::Boolean::new(scope, cur);
    def_own_hidden(scope, el, "_lastFaceDisabled", bv.into());
    if get_prop(scope, el, "formDisabledCallback").is_some_and(|v| v.is_function()) {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, el, "formDisabledCallback", &[bv.into()]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

fn walk_elements<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'_, v8::Object>,
    include_root: bool,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    if include_root {
        let nt = prop_i32(scope, root, "nodeType").unwrap_or(0);
        if nt == 1 {
            out.push(Local::new(scope, root));
        }
    }
    if get_prop(scope, root, "querySelectorAll").is_some_and(|v| v.is_function()) {
        let star = v8_str(scope, "*");
        if let Some(list) =
            call_method(scope, root, "querySelectorAll", &[star.into()]).and_then(as_obj)
        {
            let len = prop_u32(scope, list, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(el) = idx_obj(scope, list, i) {
                    out.push(el);
                }
            }
        }
    }
    out
}

fn sync_attr_form_faces(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    scope_node: Local<'_, v8::Object>,
) {
    let sel = v8_str(scope, "[form]");
    if let Some(list) =
        call_method(scope, scope_node, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    {
        let len = prop_u32(scope, list, "length").unwrap_or(0);
        for i in 0..len {
            if let Some(el) = idx_obj(scope, list, i)
                && is_face(scope, el)
            {
                sync_face_form_one(scope, global, el);
            }
        }
    }
}

pub(crate) fn sync_face_after_dom_mutation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node_v: Local<'_, v8::Value>,
) {
    if !face_ever(scope, global) {
        return;
    }
    let Some(node) = as_obj(node_v) else {
        return;
    };
    let mut saw_form = false;
    let mut saw_legend = false;
    for el in walk_elements(scope, node, true) {
        let ln = prop_str_lossy(scope, el, "localName").unwrap_or_default();
        if ln == "form" {
            saw_form = true;
        } else if ln == "legend" {
            saw_legend = true;
        }
        if is_face(scope, el) {
            sync_face_form_one(scope, global, el);
            sync_face_disabled_one(scope, el);
        }
    }
    if saw_form {
        if let Some(doc) = prop_obj(scope, global, "document") {
            sync_attr_form_faces(scope, global, doc);
        }
        if let Some(root) = call_method(scope, node, "getRootNode", &[]).and_then(as_obj)
            && get_prop(scope, root, "querySelectorAll").is_some_and(|v| v.is_function())
        {
            sync_attr_form_faces(scope, global, root);
        }
    }
    if saw_legend {
        let fs_sel = v8_str(scope, "fieldset");
        if let Some(fs) = call_method(scope, node, "closest", &[fs_sel.into()]).and_then(as_obj) {
            for el in walk_elements(scope, fs, false) {
                if is_face(scope, el) {
                    sync_face_disabled_one(scope, el);
                }
            }
        }
    }
}

pub(crate) fn sync_face_after_attr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr_name: &str,
) {
    if !face_ever(scope, global) {
        return;
    }
    if attr_name.eq_ignore_ascii_case("disabled") {
        if is_face(scope, el) {
            sync_face_disabled_one(scope, el);
            return;
        }
        let ln = prop_str_lossy(scope, el, "localName").unwrap_or_default();
        if ln == "fieldset" {
            for desc in walk_elements(scope, el, false) {
                if is_face(scope, desc) {
                    sync_face_disabled_one(scope, desc);
                }
            }
        }
    } else if attr_name.eq_ignore_ascii_case("form") {
        if is_face(scope, el) {
            sync_face_form_one(scope, global, el);
        }
    } else if attr_name.eq_ignore_ascii_case("id") {
        let ln = prop_str_lossy(scope, el, "localName").unwrap_or_default();
        if ln == "form"
            && let Some(root) = call_method(scope, el, "getRootNode", &[]).and_then(as_obj)
            && get_prop(scope, root, "querySelectorAll").is_some_and(|v| v.is_function())
        {
            sync_attr_form_faces(scope, global, root);
        }
    }
}

pub(crate) fn face_append_form_data(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    fd_obj: Local<'_, v8::Object>,
    fd_h: ArenaHandle,
) {
    if !is_face(scope, el) || face_disabled(scope, el) {
        return;
    }
    let dlk = v8_str(scope, "datalist");
    if call_method(scope, el, "closest", &[dlk.into()]).is_some_and(|v| !v.is_null_or_undefined()) {
        return;
    }
    if let Some(fd_arr) = prop_arr(scope, el, "_faceFdEntries") {
        for i in 0..fd_arr.length() {
            if let Some(pair) = idx_arr(scope, fd_arr, i)
                && let (Some(k), Some(v)) = (pair.get_index(scope, 0), pair.get_index(scope, 1))
            {
                let ks = k
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                form_data_push_val(scope, fd_obj, fd_h, ks, v);
            }
        }
        return;
    }
    let Some(val) = get_prop(scope, el, "_faceVal").filter(|v| !v.is_null_or_undefined()) else {
        return;
    };
    let nk = v8_str(scope, "name");
    let Some(name_v) = call_method(scope, el, "getAttribute", &[nk.into()])
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    else {
        return;
    };
    let name_s = name_v
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    form_data_push_val(scope, fd_obj, fd_h, name_s, val);
}

pub(crate) fn face_will_validate(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    if !is_face(scope, el) || face_disabled(scope, el) {
        return false;
    }
    let dlk = v8_str(scope, "datalist");
    !call_method(scope, el, "closest", &[dlk.into()]).is_some_and(|v| !v.is_null_or_undefined())
}

pub(crate) fn face_is_invalid(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    face_will_validate(scope, el) && prop_bool(scope, el, "_faceInvalid")
}

pub(crate) fn face_labels<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let out = v8::Array::new(scope, 0);
    if is_face(scope, el) {
        let root = call_method(scope, el, "getRootNode", &[])
            .and_then(as_obj)
            .filter(|r| get_prop(scope, *r, "querySelectorAll").is_some_and(|v| v.is_function()))
            .or_else(|| prop_obj(scope, global, "document"));
        if let Some(root) = root {
            let sel = v8_str(scope, "label");
            if let Some(lbls) =
                call_method(scope, root, "querySelectorAll", &[sel.into()]).and_then(as_obj)
            {
                let len = prop_u32(scope, lbls, "length").unwrap_or(0);
                let mut idx = 0u32;
                for i in 0..len {
                    if let Some(lbl) = lbls.get_index(scope, i)
                        && let Some(ctrl) = call_global(scope, global, "_labeledControl", &[lbl])
                        && ctrl.strict_equals(el.into())
                    {
                        out.set_index(scope, idx, lbl);
                        idx += 1;
                    }
                }
            }
        }
    }
    call_global(scope, global, "_nodeList", &[out.into()])
}

pub(crate) fn foreign_connected_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    start: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut top = Local::new(scope, start);
    for _ in 0..256 {
        let next = get_prop(scope, top, "parentNode")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(as_obj)
            .or_else(|| {
                get_prop(scope, top, "host")
                    .filter(|v| v.is_object() && !v.is_null())
                    .and_then(as_obj)
            });
        match next {
            Some(p) => top = p,
            None => break,
        }
    }
    if prop_i32(scope, top, "nodeType") == Some(9) {
        return Some(top);
    }
    let od = get_prop(scope, top, "_ownerDoc")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
        .or_else(|| {
            crate::webidl::core::v8_util::owner_doc_get(scope, top.into())
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(as_obj)
        })?;
    if get_prop(scope, od, "_root").is_some_and(|r| r.strict_equals(top.into()))
        || get_prop(scope, od, "documentElement").is_some_and(|de| de.strict_equals(top.into()))
    {
        return Some(od);
    }
    None
}

pub(crate) fn is_foreign_doc_connected(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    start: Local<'_, v8::Object>,
) -> bool {
    foreign_connected_doc(scope, global, start).is_some()
}

pub(crate) fn adopt_node_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    new_doc: Local<'_, v8::Object>,
    n_v: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if !n_v.boolean_value(scope) {
        return v8::null(scope).into();
    }
    let Some(no) = as_obj(n_v) else {
        return n_v;
    };
    let ntype = prop_i32(scope, no, "nodeType").unwrap_or(0);
    if ntype == 9 {
        crate::webidl::core::convert::throw_dom_exception(
            scope,
            "Failed to execute 'adoptNode' on 'Document': The node provided is of type 'DOCUMENT_NODE', which may not be adopted.",
            "NotSupportedError",
        );
        return v8::undefined(scope).into();
    }
    let old_doc = get_prop(scope, no, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, global, "document"));
    let nodes = walk_elements(scope, no, true);
    // Update ownerDocument for the node and all its descendants (including Text/Comment/PI).
    let mut stack = vec![no];
    while let Some(cur) = stack.pop() {
        crate::webidl::core::v8_util::owner_doc_set(scope, global, cur.into(), new_doc.into());
        if let Some(cn) = prop_obj(scope, cur, "childNodes") {
            let len = prop_u32(scope, cn, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(ch) = idx_obj(scope, cn, i) {
                    stack.push(ch);
                }
            }
        }
    }
    if let Some(p) = prop_obj(scope, no, "parentNode") {
        let _ = call_method(scope, p, "removeChild", &[n_v]);
    } else if let Some(od_obj) = old_doc.and_then(as_obj)
        && get_prop(scope, od_obj, "documentElement").is_some_and(|de| de.strict_equals(n_v))
    {
        let _ = call_method(scope, od_obj, "removeChild", &[n_v]);
    }
    if let Some(old_d) = old_doc
        && !old_d.strict_equals(new_doc.into())
    {
        for el in nodes {
            let nid = crate::dom_wrapper::dom_node_nid(scope, el)
                .map(f64::from)
                .unwrap_or(-1.0) as i64;
            if nid >= 0
                && ce_get(scope, global, nid).0
                && get_prop(scope, el, "adoptedCallback").is_some_and(|v| v.is_function())
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, el, "adoptedCallback", &[old_d, new_doc.into()]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    }
    n_v
}

/// Fire `connectedCallback` on already-upgraded custom elements inserted into a
/// foreign document (`createHTMLDocument`) without upgrading un-upgraded nodes
/// (documents without a browsing context have no custom element registry).
pub(crate) fn connect_upgraded_ces_in_foreign_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
) {
    let nodes = walk_elements(scope, root, true);
    for el in nodes {
        let nid = crate::dom_wrapper::dom_node_nid(scope, el)
            .map(f64::from)
            .unwrap_or(-1.0) as i64;
        if nid < 0 {
            continue;
        }
        let (up, conn) = ce_get(scope, global, nid);
        if up && !conn {
            ce_set(scope, global, nid, true, true, None);
            if get_prop(scope, el, "connectedCallback").is_some_and(|v| v.is_function()) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, el, "connectedCallback", &[]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    }
}
