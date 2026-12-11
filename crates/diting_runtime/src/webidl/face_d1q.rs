//! Form-Associated Custom Elements (FACE) lifecycle, form/label/validity/FormData
//! integration, and `adoptNode` custom-element reaction helpers.

use super::blob_form_d1e::{call_global, get_prop, v8_str};
use super::custom_elements_core_d1n::{ce_get, ce_set};
use super::form_data_d1e::form_data_push_pair;
use super::htmlelem_core_d2::def_own_hidden;
use super::value_families::call_method;
use v8::Local;

pub(crate) fn is_face(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let Some(target) = super::dispatch::unwrap_platform_proxy(scope, el) else {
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
    let k =
        v8::String::new_from_one_byte(scope, b"__diting_faceEver", v8::NewStringType::Internalized)
            .unwrap();
    global.get(scope, k.into()).is_some_and(|v| v.is_true())
}

pub(crate) fn dom_cmd_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cmd: &str,
    arg2: &str,
) {
    let Some(nid_v) = get_prop(scope, el, "_nid").filter(|v| v.is_number()) else {
        return;
    };
    let nid = nid_v.number_value(scope).unwrap_or(-1.0) as i64;
    if nid < 0 {
        return;
    }
    let c = v8_str(scope, cmd);
    let a1 = v8_str(scope, &nid.to_string());
    let a2 = v8_str(scope, arg2);
    let _ = call_global(scope, global, "_dom", &[c.into(), a1.into(), a2.into()]);
}

pub(crate) fn face_mark_if_needed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cls: Local<'_, v8::Object>,
) {
    let fa = get_prop(scope, cls, "formAssociated").is_some_and(|v| v.boolean_value(scope));
    if !fa {
        return;
    }
    let tru = v8::Boolean::new(scope, true);
    def_own_hidden(scope, el, "_isFace", tru.into());
    def_own_hidden(scope, global, "__diting_faceEver", tru.into());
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
    super::html_input_sanitize_d1n::resolve_control_form_owner(scope, global, el)
}

pub(crate) fn face_disabled(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let dk = v8_str(scope, "disabled");
    let has_dis = call_method(scope, el, "hasAttribute", &[dk.into()])
        .is_some_and(|v| v.boolean_value(scope));
    has_dis || super::form_validation_d1k::fieldset_disabled(scope, el)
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
            tc.reset();
        }
    }
}

pub(crate) fn sync_face_disabled_one(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    if !is_face(scope, el) {
        return;
    }
    let cur = face_disabled(scope, el);
    let prev = get_prop(scope, el, "_lastFaceDisabled").is_some_and(|v| v.boolean_value(scope));
    if cur == prev {
        return;
    }
    let bv = v8::Boolean::new(scope, cur);
    def_own_hidden(scope, el, "_lastFaceDisabled", bv.into());
    if get_prop(scope, el, "formDisabledCallback").is_some_and(|v| v.is_function()) {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, el, "formDisabledCallback", &[bv.into()]);
        if tc.has_caught() {
            tc.reset();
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
        let nt = get_prop(scope, root, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if nt == 1 {
            out.push(Local::new(scope, root));
        }
    }
    if get_prop(scope, root, "querySelectorAll").is_some_and(|v| v.is_function()) {
        let star = v8_str(scope, "*");
        if let Some(list) = call_method(scope, root, "querySelectorAll", &[star.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(scope, list, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(el) = list
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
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
    if let Some(list) = call_method(scope, scope_node, "querySelectorAll", &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let len = get_prop(scope, list, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(el) = list
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if is_face(scope, el) {
                    sync_face_form_one(scope, global, el);
                }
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
    let Ok(node) = Local::<v8::Object>::try_from(node_v) else {
        return;
    };
    let mut saw_form = false;
    let mut saw_legend = false;
    for el in walk_elements(scope, node, true) {
        let ln = get_prop(scope, el, "localName")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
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
        if let Some(doc) =
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            sync_attr_form_faces(scope, global, doc);
        }
        if let Some(root) = call_method(scope, node, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if get_prop(scope, root, "querySelectorAll").is_some_and(|v| v.is_function()) {
                sync_attr_form_faces(scope, global, root);
            }
        }
    }
    if saw_legend {
        let fs_sel = v8_str(scope, "fieldset");
        if let Some(fs) = call_method(scope, node, "closest", &[fs_sel.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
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
        let ln = get_prop(scope, el, "localName")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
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
        let ln = get_prop(scope, el, "localName")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if ln == "form" {
            if let Some(root) = call_method(scope, el, "getRootNode", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if get_prop(scope, root, "querySelectorAll").is_some_and(|v| v.is_function()) {
                    sync_attr_form_faces(scope, global, root);
                }
            }
        }
    }
}

pub(crate) fn face_append_form_data(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    d: Local<'_, v8::Array>,
) {
    if !is_face(scope, el) || face_disabled(scope, el) {
        return;
    }
    let dlk = v8_str(scope, "datalist");
    if call_method(scope, el, "closest", &[dlk.into()]).is_some_and(|v| !v.is_null_or_undefined()) {
        return;
    }
    if let Some(fd_arr) =
        get_prop(scope, el, "_faceFdEntries").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..fd_arr.length() {
            if let Some(pair) = fd_arr
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if let (Some(k), Some(v)) = (pair.get_index(scope, 0), pair.get_index(scope, 1)) {
                    form_data_push_pair(scope, d, k, v);
                }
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
    form_data_push_pair(scope, d, name_v, val);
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
    face_will_validate(scope, el)
        && get_prop(scope, el, "_faceInvalid").is_some_and(|v| v.boolean_value(scope))
}

pub(crate) fn face_labels<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let out = v8::Array::new(scope, 0);
    if is_face(scope, el) {
        let root = call_method(scope, el, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|r| get_prop(scope, *r, "querySelectorAll").is_some_and(|v| v.is_function()))
            .or_else(|| {
                get_prop(scope, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            });
        if let Some(root) = root {
            let sel = v8_str(scope, "label");
            if let Some(lbls) = call_method(scope, root, "querySelectorAll", &[sel.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, lbls, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                let mut idx = 0u32;
                for i in 0..len {
                    if let Some(lbl) = lbls.get_index(scope, i) {
                        if let Some(ctrl) = call_global(scope, global, "_labeledControl", &[lbl]) {
                            if ctrl.strict_equals(el.into()) {
                                out.set_index(scope, idx, lbl);
                                idx += 1;
                            }
                        }
                    }
                }
            }
        }
    }
    call_global(scope, global, "_nodeList", &[out.into()])
}

pub(crate) fn is_foreign_doc_connected(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    start: Local<'_, v8::Object>,
) -> bool {
    let mut top = start;
    for _ in 0..256 {
        let next = get_prop(scope, top, "parentNode")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        match next {
            Some(p) => top = p,
            None => break,
        }
    }
    let od = get_prop(scope, top, "_ownerDoc")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            let m = get_prop(scope, global, "__diting_ownerDocs")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
            call_method(scope, m, "get", &[top.into()])
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let Some(doc) = od else {
        return false;
    };
    if get_prop(scope, doc, "_root").is_some_and(|r| r.strict_equals(top.into())) {
        return true;
    }
    get_prop(scope, doc, "documentElement").is_some_and(|de| de.strict_equals(top.into()))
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
    let Ok(no) = Local::<v8::Object>::try_from(n_v) else {
        return n_v;
    };
    let ntype = get_prop(scope, no, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if ntype == 9 {
        super::convert::throw_dom_exception(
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
    if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        // Update ownerDocument for the node and all its descendants (including Text/Comment/PI).
        let mut stack = vec![no];
        while let Some(cur) = stack.pop() {
            let _ = call_method(scope, od, "set", &[cur.into(), new_doc.into()]);
            if let Some(cn) = get_prop(scope, cur, "childNodes")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, cn, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(ch) = cn
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        stack.push(ch);
                    }
                }
            }
        }
    }
    if let Some(p) =
        get_prop(scope, no, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, p, "removeChild", &[n_v]);
    } else if let Some(od_obj) = old_doc.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
        if get_prop(scope, od_obj, "documentElement").is_some_and(|de| de.strict_equals(n_v)) {
            let _ = call_method(scope, od_obj, "removeChild", &[n_v]);
        }
    }
    if let Some(old_d) = old_doc {
        if !old_d.strict_equals(new_doc.into()) {
            for el in nodes {
                let nid = get_prop(scope, el, "_nid")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(-1.0) as i64;
                if nid >= 0
                    && ce_get(scope, global, nid).0
                    && get_prop(scope, el, "adoptedCallback").is_some_and(|v| v.is_function())
                {
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(tc, el, "adoptedCallback", &[old_d, new_doc.into()]);
                    if tc.has_caught() {
                        tc.reset();
                    }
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
        let nid = get_prop(scope, el, "_nid")
            .and_then(|v| v.number_value(scope))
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
                    tc.reset();
                }
            }
        }
    }
}
