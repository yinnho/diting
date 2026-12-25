//! WAI-ARIA AccName 1.2 accessible-name and `aria-describedby` computation.

use v8::Local;

use super::super::subresource_boot::{
    call_method, el_get_attr, el_has_attr, get_obj, get_prop, get_str_opt, s_val,
};
use super::dom_role::{
    effective_visibility, flat_children, get_style, is_block_el, is_content_vis_hidden,
    is_display_none_self, is_inert_self, is_labelable_tag, is_name_from_content_role, is_skip_tag,
    node_type, norm_ascii, tag_upper,
};
use super::{MAX_ID_REFS, MAX_TEXT_DEPTH, MAX_TEXT_LEN, MAX_TEXT_NODES};

#[derive(Default)]
struct TextAcc {
    text: String,
    need_space: bool,
}

fn ends_ascii_ws(s: &str) -> bool {
    s.as_bytes()
        .last()
        .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
}

fn starts_ascii_ws(s: &str) -> bool {
    s.as_bytes()
        .first()
        .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
}

fn append_piece(acc: &mut TextAcc, text: &str, pad_before: bool, pad_after: bool) {
    if acc.text.len() >= MAX_TEXT_LEN {
        return;
    }
    if text.is_empty() {
        if pad_before && !acc.text.is_empty() && !ends_ascii_ws(&acc.text) {
            acc.need_space = true;
        }
        return;
    }
    if (pad_before || acc.need_space)
        && !acc.text.is_empty()
        && !ends_ascii_ws(&acc.text)
        && !starts_ascii_ws(text)
    {
        acc.text.push(' ');
    }
    let rem = MAX_TEXT_LEN.saturating_sub(acc.text.len());
    if text.len() > rem {
        let mut cut = rem;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        acc.text.push_str(&text[..cut]);
    } else {
        acc.text.push_str(text);
    }
    acc.need_space = pad_after;
}

pub(super) struct NameEnv<'s> {
    pub(super) global: Local<'s, v8::Object>,
    pub(super) doc: Local<'s, v8::Object>,
    pub(super) outer_root: Local<'s, v8::Object>,
    pub(super) consumed_text: Local<'s, v8::Set>,
    pub(super) nodes_budget: usize,
}

pub(super) fn resolve_by_ids(
    scope: &mut v8::PinScope<'_, '_>,
    env: &mut NameEnv<'_>,
    el: Local<'_, v8::Object>,
    attr: &str,
) -> String {
    let Some(ids) = el_get_attr(scope, el, attr).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let root = {
        v8::tc_scope!(let tc, scope);
        let r = call_method(tc, el, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            r
        }
    }
    .unwrap_or(env.doc);
    let norm = norm_ascii(&ids);
    let mut parts = Vec::new();
    let mut total_len = 0usize;
    for part in norm.split(' ').take(MAX_ID_REFS) {
        if env.nodes_budget >= MAX_TEXT_NODES || total_len >= MAX_TEXT_LEN {
            break;
        }
        if part.is_empty() {
            continue;
        }
        let target = {
            v8::tc_scope!(let tc, scope);
            let pv = s_val(tc, part);
            let t = call_method(tc, root, "getElementById", &[pv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .or_else(|| {
                    let pv2 = s_val(tc, part);
                    call_method(tc, env.doc, "getElementById", &[pv2.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                });
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                t
            }
        };
        if let Some(target) = target {
            let visited = v8::Set::new(scope);
            let raw = text_alt(scope, env, target, true, true, visited, false, 0);
            let t = norm_ascii(&raw);
            if !t.is_empty() {
                total_len += t.len() + 1;
                parts.push(t);
            }
        }
    }
    parts.join(" ")
}

#[allow(clippy::too_many_arguments)]
fn text_from_descendants(
    scope: &mut v8::PinScope<'_, '_>,
    env: &mut NameEnv<'_>,
    el: Local<'_, v8::Object>,
    in_labelled_by: bool,
    include_hidden: bool,
    visited: Local<'_, v8::Set>,
    inherited_vis_hidden: bool,
    unrendered: bool,
    depth: usize,
) -> String {
    if depth >= MAX_TEXT_DEPTH || env.nodes_budget >= MAX_TEXT_NODES {
        return String::new();
    }
    let kids = flat_children(scope, el);
    let mut acc = TextAcc::default();
    let is_unrendered = if unrendered {
        true
    } else if include_hidden && node_type(scope, el) == 1 {
        let st = get_style(scope, env.global, el);
        is_display_none_self(scope, el, st)
    } else {
        false
    };
    for c in kids {
        if env.nodes_budget >= MAX_TEXT_NODES || acc.text.len() >= MAX_TEXT_LEN {
            break;
        }
        env.nodes_budget += 1;
        let nt = node_type(scope, c);
        if nt == 3 {
            if !in_labelled_by && env.consumed_text.has(scope, c.into()).unwrap_or(false) {
                continue;
            }
            if !include_hidden && inherited_vis_hidden {
                continue;
            }
            if in_labelled_by {
                v8::tc_scope!(let tc, scope);
                let contains = call_method(tc, env.outer_root, "contains", &[c.into()])
                    .is_some_and(|v| v.boolean_value(tc));
                if tc.has_caught() {
                    tc.reset();
                } else if contains {
                    let _ = env.consumed_text.add(tc, c.into());
                }
            }
            if let Some(tv) = get_str_opt(scope, c, "nodeValue").filter(|s| !s.is_empty()) {
                append_piece(&mut acc, &tv, false, false);
            }
            continue;
        }
        if nt != 1 {
            continue;
        }
        let ctag = tag_upper(scope, c);
        if is_skip_tag(&ctag) {
            continue;
        }
        if ctag == "SLOT" {
            let scs = get_style(scope, env.global, c);
            let svis = effective_visibility(scope, c, scs, inherited_vis_hidden);
            let st = text_from_descendants(
                scope,
                env,
                c,
                in_labelled_by,
                include_hidden,
                visited,
                svis,
                is_unrendered,
                depth + 1,
            );
            if !st.is_empty() {
                append_piece(&mut acc, &st, false, false);
            }
            continue;
        }
        let cs = get_style(scope, env.global, c);
        if !include_hidden
            && (is_display_none_self(scope, c, cs)
                || is_inert_self(scope, c)
                || el_get_attr(scope, c, "aria-hidden").as_deref() == Some("true"))
        {
            continue;
        }
        let blk = is_unrendered || is_block_el(scope, c, cs);
        let cvis_hidden = if include_hidden {
            false
        } else {
            effective_visibility(scope, c, cs, inherited_vis_hidden)
        };
        let cv_hidden = !include_hidden && is_content_vis_hidden(scope, c, cs);
        if visited.has(scope, c.into()).unwrap_or(false) {
            continue;
        }
        if cvis_hidden {
            if !cv_hidden {
                let sub = text_from_descendants(
                    scope,
                    env,
                    c,
                    in_labelled_by,
                    false,
                    visited,
                    true,
                    is_unrendered,
                    depth + 1,
                );
                if !sub.is_empty() {
                    append_piece(&mut acc, &sub, true, true);
                }
            }
            continue;
        }
        let (piece_text, from_attr) = text_alt_child(
            scope,
            env,
            c,
            in_labelled_by,
            include_hidden,
            visited,
            cvis_hidden,
            cv_hidden,
            is_unrendered,
            depth + 1,
        );
        if !piece_text.is_empty() {
            let pad = from_attr || blk;
            append_piece(&mut acc, &piece_text, pad, pad);
        } else if blk {
            append_piece(&mut acc, "", true, true);
        }
    }
    acc.text
}

#[allow(clippy::too_many_arguments)]
fn text_alt_child(
    scope: &mut v8::PinScope<'_, '_>,
    env: &mut NameEnv<'_>,
    el: Local<'_, v8::Object>,
    in_labelled_by: bool,
    include_hidden: bool,
    visited: Local<'_, v8::Set>,
    vis_hidden: bool,
    cv_hidden: bool,
    unrendered: bool,
    depth: usize,
) -> (String, bool) {
    if depth >= MAX_TEXT_DEPTH || env.nodes_budget >= MAX_TEXT_NODES {
        return (String::new(), false);
    }
    if !in_labelled_by && el_has_attr(scope, el, "aria-labelledby") {
        let lb = resolve_by_ids(scope, env, el, "aria-labelledby");
        if !lb.is_empty() {
            return (lb, true);
        }
    }
    if let Some(al) = el_get_attr(scope, el, "aria-label") {
        let n = norm_ascii(&al);
        if !n.is_empty() {
            return (n, true);
        }
    }
    let tag = tag_upper(scope, el);
    if (tag == "IMG" || tag == "AREA") && el_has_attr(scope, el, "alt") {
        let alt = norm_ascii(&el_get_attr(scope, el, "alt").unwrap_or_default());
        return (alt, true);
    }
    if tag == "INPUT" {
        let tp = el_get_attr(scope, el, "type")
            .unwrap_or_else(|| "text".to_string())
            .to_ascii_lowercase();
        let val = if matches!(tp.as_str(), "button" | "submit" | "reset") {
            get_str_opt(scope, el, "value")
                .filter(|s| !s.is_empty())
                .or_else(|| el_get_attr(scope, el, "value"))
                .unwrap_or_default()
        } else {
            get_str_opt(scope, el, "value").unwrap_or_default()
        };
        return (norm_ascii(&val), true);
    }
    if tag == "BR" {
        return (" ".to_string(), false);
    }
    if !cv_hidden {
        let _ = visited.add(scope, el.into());
        let sub = text_from_descendants(
            scope,
            env,
            el,
            in_labelled_by,
            include_hidden,
            visited,
            vis_hidden,
            unrendered,
            depth + 1,
        );
        let _ = visited.delete(scope, el.into());
        if !sub.is_empty() {
            return (sub, false);
        }
    }
    if in_labelled_by {
        if let Some(ttl) = el_get_attr(scope, el, "title") {
            let n = norm_ascii(&ttl);
            if !n.is_empty() {
                return (n, true);
            }
        }
    }
    (String::new(), false)
}

#[allow(clippy::too_many_arguments)]
fn text_alt(
    scope: &mut v8::PinScope<'_, '_>,
    env: &mut NameEnv<'_>,
    node: Local<'_, v8::Object>,
    in_labelled_by: bool,
    include_hidden: bool,
    visited: Local<'_, v8::Set>,
    inherited_vis_hidden: bool,
    depth: usize,
) -> String {
    if depth >= MAX_TEXT_DEPTH || env.nodes_budget >= MAX_TEXT_NODES {
        return String::new();
    }
    let nt = node_type(scope, node);
    if nt == 3 {
        return get_str_opt(scope, node, "nodeValue").unwrap_or_default();
    }
    if nt != 1 {
        return String::new();
    }
    if !in_labelled_by && el_has_attr(scope, node, "aria-labelledby") {
        let lb = resolve_by_ids(scope, env, node, "aria-labelledby");
        if !lb.is_empty() {
            return lb;
        }
    }
    if let Some(al) = el_get_attr(scope, node, "aria-label") {
        let n = norm_ascii(&al);
        if !n.is_empty() {
            return n;
        }
    }
    let tag = tag_upper(scope, node);
    if tag == "IMG" && el_has_attr(scope, node, "alt") {
        return norm_ascii(&el_get_attr(scope, node, "alt").unwrap_or_default());
    }
    if tag == "INPUT" {
        let val = get_str_opt(scope, node, "value")
            .filter(|s| !s.is_empty())
            .or_else(|| el_get_attr(scope, node, "value"))
            .unwrap_or_default();
        return norm_ascii(&val);
    }
    let sub = text_from_descendants(
        scope,
        env,
        node,
        in_labelled_by,
        include_hidden,
        visited,
        inherited_vis_hidden,
        false,
        depth + 1,
    );
    if !norm_ascii(&sub).is_empty() {
        return sub;
    }
    if let Some(ttl) = el_get_attr(scope, node, "title") {
        let n = norm_ascii(&ttl);
        if !n.is_empty() {
            return n;
        }
    }
    String::new()
}

/// Clear the per-pass `label[for]` index attached to `doc` during AX tree builds.
pub(super) fn clear_label_for_cache(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) {
    let pk_name = s_val(scope, "diting#axLabelCache");
    let pk = v8::Private::for_api(scope, Some(pk_name));
    let _ = doc.delete_private(scope, pk);
}

fn lookup_labels_for_id<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    id: &str,
) -> Option<Local<'s, v8::Array>> {
    let pk_name = s_val(scope, "diting#axLabelCache");
    let pk = v8::Private::for_api(scope, Some(pk_name));
    let root_map = doc
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .unwrap_or_else(|| {
            let m = v8::Map::new(scope);
            let _ = doc.set_private(scope, pk, m.into());
            m
        });
    let id_map = if let Some(existing) = root_map
        .get(scope, root.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        existing
    } else {
        let m = v8::Map::new(scope);
        let labels = {
            v8::tc_scope!(let tc, scope);
            let qv = s_val(tc, "label[for]");
            let list = call_method(tc, root, "querySelectorAll", &[qv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .or_else(|| {
                    let qv2 = s_val(tc, "label[for]");
                    call_method(tc, doc, "querySelectorAll", &[qv2.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                });
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                list
            }
        };
        if let Some(labels) = labels {
            let len = get_prop(scope, labels, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(lbl) = labels
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(for_id) = el_get_attr(scope, lbl, "for").filter(|s| !s.is_empty()) {
                        let fk = s_val(scope, &for_id);
                        let bucket = m
                            .get(scope, fk.into())
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                            .unwrap_or_else(|| {
                                let a = v8::Array::new(scope, 0);
                                let _ = m.set(scope, fk.into(), a.into());
                                a
                            });
                        let blen = bucket.length();
                        let _ = bucket.set_index(scope, blen, lbl.into());
                    }
                }
            }
        }
        let _ = root_map.set(scope, root.into(), m.into());
        m
    };
    let ik = s_val(scope, id);
    id_map
        .get(scope, ik.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn label_for_control(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> String {
    let tag = tag_upper(scope, el);
    if !is_labelable_tag(&tag) {
        return String::new();
    }
    let root = {
        v8::tc_scope!(let tc, scope);
        let r = call_method(tc, el, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            r
        }
    }
    .unwrap_or(doc);
    if let Some(id) = el_get_attr(scope, el, "id").filter(|s| !s.is_empty()) {
        if let Some(labels) = lookup_labels_for_id(scope, doc, root, &id) {
            let len = labels.length();
            let mut parts = Vec::new();
            for i in 0..len {
                if let Some(lbl) = labels
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let visited = v8::Set::new(scope);
                    let _ = visited.add(scope, el.into());
                    let consumed = v8::Set::new(scope);
                    let mut env = NameEnv {
                        global,
                        doc,
                        outer_root: lbl,
                        consumed_text: consumed,
                        nodes_budget: 0,
                    };
                    let raw = text_from_descendants(
                        scope, &mut env, lbl, false, false, visited, false, false, 0,
                    );
                    let t = norm_ascii(&raw);
                    if !t.is_empty() {
                        parts.push(t);
                    }
                }
            }
            if !parts.is_empty() {
                return parts.join(" ");
            }
        }
    }
    let mut cur = get_obj(scope, el, "parentElement");
    let mut guard = 0;
    while let Some(p) = cur {
        guard += 1;
        if guard > 128 {
            break;
        }
        if tag_upper(scope, p) == "LABEL" {
            let visited = v8::Set::new(scope);
            let _ = visited.add(scope, el.into());
            let consumed = v8::Set::new(scope);
            let mut env = NameEnv {
                global,
                doc,
                outer_root: p,
                consumed_text: consumed,
                nodes_budget: 0,
            };
            let raw =
                text_from_descendants(scope, &mut env, p, false, false, visited, false, false, 0);
            return norm_ascii(&raw);
        }
        cur = get_obj(scope, p, "parentElement");
    }
    String::new()
}

/// Compute AccName 1.2 accessible name `(value, source)` — shared by CDP
/// `Accessibility.*` and `/state` / `/snapshot`.
pub(crate) fn compute_accessible_name(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    role: &str,
    cv_hidden: bool,
) -> (String, &'static str) {
    let consumed = v8::Set::new(scope);
    let mut env = NameEnv {
        global,
        doc,
        outer_root: el,
        consumed_text: consumed,
        nodes_budget: 0,
    };
    let by_ids = resolve_by_ids(scope, &mut env, el, "aria-labelledby");
    if !by_ids.is_empty() {
        return (by_ids, "relatedElement");
    }
    if let Some(al) = el_get_attr(scope, el, "aria-label") {
        let n = norm_ascii(&al);
        if !n.is_empty() {
            return (n, "attribute");
        }
    }
    let tag = tag_upper(scope, el);
    if is_labelable_tag(&tag) {
        let lbl = label_for_control(scope, global, doc, el);
        if !lbl.is_empty() {
            return (lbl, "relatedElement");
        }
    }
    if (tag == "IMG"
        || tag == "AREA"
        || (tag == "INPUT"
            && el_get_attr(scope, el, "type")
                .unwrap_or_default()
                .eq_ignore_ascii_case("image")))
        && el_has_attr(scope, el, "alt")
    {
        return (
            norm_ascii(&el_get_attr(scope, el, "alt").unwrap_or_default()),
            "attribute",
        );
    }
    if tag == "INPUT" {
        let tp = el_get_attr(scope, el, "type")
            .unwrap_or_else(|| "text".to_string())
            .to_ascii_lowercase();
        if matches!(tp.as_str(), "button" | "submit" | "reset") {
            let v = get_str_opt(scope, el, "value")
                .filter(|s| !s.is_empty())
                .or_else(|| el_get_attr(scope, el, "value").filter(|s| !s.is_empty()))
                .unwrap_or_else(|| {
                    if tp == "submit" {
                        "Submit".to_string()
                    } else if tp == "reset" {
                        "Reset".to_string()
                    } else {
                        String::new()
                    }
                });
            let n = norm_ascii(&v);
            if !n.is_empty() {
                return (n, "attribute");
            }
        }
        if let Some(ph) = el_get_attr(scope, el, "placeholder") {
            let n = norm_ascii(&ph);
            if !n.is_empty() {
                return (n, "placeholder");
            }
        }
    }
    if tag == "TEXTAREA" {
        if let Some(ph) = el_get_attr(scope, el, "placeholder") {
            let n = norm_ascii(&ph);
            if !n.is_empty() {
                return (n, "placeholder");
            }
        }
    }
    if tag == "FIELDSET" || tag == "TABLE" {
        let child_sel = if tag == "FIELDSET" {
            "legend"
        } else {
            "caption"
        };
        let sub_el = {
            v8::tc_scope!(let tc, scope);
            let sv = s_val(tc, child_sel);
            let r = call_method(tc, el, "querySelector", &[sv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if tc.has_caught() {
                tc.reset();
                None
            } else {
                r
            }
        };
        if let Some(sub_el) = sub_el {
            let visited = v8::Set::new(scope);
            let c2 = v8::Set::new(scope);
            let mut env2 = NameEnv {
                global,
                doc,
                outer_root: sub_el,
                consumed_text: c2,
                nodes_budget: 0,
            };
            let raw = text_from_descendants(
                scope, &mut env2, sub_el, false, false, visited, false, false, 0,
            );
            let n = norm_ascii(&raw);
            if !n.is_empty() {
                return (n, "relatedElement");
            }
        }
    }
    if is_name_from_content_role(role) && !cv_hidden {
        let visited = v8::Set::new(scope);
        let raw =
            text_from_descendants(scope, &mut env, el, false, false, visited, false, false, 0);
        let n = norm_ascii(&raw);
        if !n.is_empty() {
            return (n, "contents");
        }
    }
    if let Some(ttl) = el_get_attr(scope, el, "title") {
        let n = norm_ascii(&ttl);
        if !n.is_empty() {
            return (n, "title");
        }
    }
    (String::new(), "")
}
