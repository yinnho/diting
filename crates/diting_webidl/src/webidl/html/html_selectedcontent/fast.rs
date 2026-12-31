//! Fast pure-Rust `<select>` / `<option>` and text-selection helpers split out
//! of `html_selectedcontent.rs` to stay well under the 1,500-line ratchet cap.

use v8::{self, Local, PropertyAttribute};

use crate::webidl::core::v8_util::{as_obj, istr};
use crate::webidl::fetch::blob_form::call_global;

use super::super::html_controls::{
    collect_option_nids_rv, normalize_valid_input_type_static, own_prop_if_present,
};
use super::super::html_controls_label::parse_leading_pos_int;
use super::super::html_controls_sel::{
    bump_select_epoch, select_ask_for_reset_no_sc, strip_collapse_ascii_ws,
};
use super::update_select_selectedcontents_sync;

fn collect_option_text_rv(
    rv: &diting_dom::DomReadView<'_>,
    parent: diting_dom::NodeId,
    depth: usize,
    out: &mut String,
) {
    if depth >= 256 {
        return;
    }
    let mut cur = rv.get(parent).and_then(|n| n.first_child);
    while let Some(cid) = cur {
        let Some(node) = rv.get(cid) else { break };
        cur = node.next_sibling;
        match &node.data {
            diting_dom::NodeData::Text { contents: t } => out.push_str(t),
            diting_dom::NodeData::Element { name, .. } => {
                let ln = name.local.as_str();
                if (ln == "script" || ln == "img")
                    && (name.ns == diting_dom::diting_html5ever::ns!(html)
                        || (ln == "script" && name.ns == diting_dom::diting_html5ever::ns!(svg)))
                {
                    continue;
                }
                collect_option_text_rv(rv, cid, depth + 1, out);
            }
            _ => {}
        }
    }
}

pub(crate) fn option_value_rv(rv: &diting_dom::DomReadView<'_>, oid: diting_dom::NodeId) -> String {
    if let Some(attr) = rv.get(oid).and_then(|n| n.get_attribute_ns("", "value")) {
        return attr.to_string();
    }
    let mut raw = String::new();
    collect_option_text_rv(rv, oid, 0, &mut raw);
    strip_collapse_ascii_ws(&raw)
}

fn option_disabled_rv(rv: &diting_dom::DomReadView<'_>, oid: diting_dom::NodeId) -> bool {
    let Some(node) = rv.get(oid) else {
        return false;
    };
    if node.get_attribute("disabled").is_some() {
        return true;
    }
    let mut cur = node.parent;
    for _ in 0..256 {
        let Some(p) = cur.and_then(|pid| rv.get(pid)) else {
            break;
        };
        if let diting_dom::NodeData::Element { name, .. } = &p.data {
            match name.local.as_str() {
                "select" | "option" | "hr" => return false,
                "optgroup" => return p.get_attribute("disabled").is_some(),
                _ => {}
            }
        }
        cur = p.parent;
    }
    false
}

#[inline]
fn def_hidden_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &[u8],
    val: bool,
) {
    let k = istr(scope, key);
    let bv = v8::Boolean::new(scope, val);
    let _ = obj.define_own_property(scope, k.into(), bv.into(), PropertyAttribute::DONT_ENUM);
}

#[inline]
fn resolve_opt_sel(
    scope: &mut v8::PinScope<'_, '_>,
    oid: i32,
    live_chk: i8,
    attr_sel: bool,
) -> bool {
    if let Some(w) = crate::dom_wrapper::wrapper_get_fast(scope, oid) {
        if let Some(v) = own_prop_if_present(scope, w, b"_selected") {
            return v.boolean_value(scope);
        }
        if let Some(v) = own_prop_if_present(scope, w, b"_initSelected") {
            return v.boolean_value(scope);
        }
    }
    if live_chk >= 0 {
        live_chk != 0
    } else {
        attr_sel
    }
}

fn find_selected_opt_idx_fast(
    scope: &mut v8::PinScope<'_, '_>,
    raw_sel: Local<'_, v8::Object>,
    sel_nid: i32,
) -> Option<(Option<usize>, Vec<i32>)> {
    let (is_mult, sz, rows) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let sel_id = diting_dom::NodeId::new(sel_nid as u32);
        let sel_node = rv.get(sel_id)?;
        let mult = sel_node.get_attribute("multiple").is_some();
        let sz = sel_node
            .get_attribute("size")
            .and_then(parse_leading_pos_int)
            .filter(|&p| p <= 2_147_483_647)
            .unwrap_or(0) as i32;
        let mut nids = Vec::new();
        collect_option_nids_rv(&rv, sel_id, false, 0, &mut nids);
        let rows: Vec<(i32, i8, bool, bool)> = nids
            .iter()
            .filter_map(|&onid| {
                let oid = diting_dom::NodeId::new(onid as u32);
                let n = rv.get(oid)?;
                let lc = match n.live_checked() {
                    Some(true) => 1i8,
                    Some(false) => 0i8,
                    None => -1i8,
                };
                Some((
                    onid,
                    lc,
                    n.get_attribute("selected").is_some(),
                    option_disabled_rv(&rv, oid),
                ))
            })
            .collect();
        Some((mult, sz, rows))
    })
    .flatten()?;
    let nids: Vec<i32> = rows.iter().map(|&(id, _, _, _)| id).collect();
    let (mut first_sel, mut last_sel) = (None, None);
    for (idx, &(onid, lc, attr_sel, _)) in rows.iter().enumerate() {
        if resolve_opt_sel(scope, onid, lc, attr_sel) {
            if first_sel.is_none() {
                first_sel = Some(idx);
                if is_mult {
                    return Some((first_sel, nids));
                }
            }
            last_sel = Some(idx);
        }
    }
    let chosen = if is_mult {
        first_sel
    } else if last_sel.is_some() {
        last_sel
    } else {
        let sel_empty =
            own_prop_if_present(scope, raw_sel, b"_selEmpty").is_some_and(|v| v.is_true());
        (!sel_empty && sz <= 1)
            .then(|| rows.iter().position(|&(_, _, _, dis)| !dis))
            .flatten()
    };
    Some((chosen, nids))
}

pub(crate) fn select_get_selected_index_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> Option<i32> {
    let raw_sel = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this).unwrap_or(this);
    let sel_nid = crate::dom_wrapper::dom_node_nid_unwrapped(scope, raw_sel).filter(|&n| n >= 0)?;
    Some(
        find_selected_opt_idx_fast(scope, raw_sel, sel_nid)?
            .0
            .map_or(-1, |i| i as i32),
    )
}

pub(crate) fn select_get_value_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> Option<String> {
    if crate::webidl::dom::domcore_elem_attr::any_surrogate_attr_ever() {
        return None;
    }
    let raw_sel = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this).unwrap_or(this);
    let sel_nid = crate::dom_wrapper::dom_node_nid_unwrapped(scope, raw_sel).filter(|&n| n >= 0)?;
    let (chosen, nids) = find_selected_opt_idx_fast(scope, raw_sel, sel_nid)?;
    let Some(idx) = chosen else {
        return Some(String::new());
    };
    let onid = *nids.get(idx)?;
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        option_value_rv(&h.0.read_view(), diting_dom::NodeId::new(onid as u32))
    })
}

fn finish_select_mutation_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_sel: Local<'_, v8::Object>,
    sel_nid: i32,
    opt_nids: &[i32],
    chosen_idx: Option<usize>,
) {
    let label = chosen_idx
        .and_then(|ci| opt_nids.get(ci).copied())
        .and_then(|cid| {
            crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
                d.get_attribute(cid, "label")
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| d.text_content(cid))
                    .trim()
                    .to_string()
            })
        })
        .unwrap_or_default();
    for (i, &onid) in opt_nids.iter().enumerate() {
        if let Some(w) = crate::dom_wrapper::wrapper_get_fast(scope, onid) {
            def_hidden_bool(scope, w, b"_selected", chosen_idx == Some(i));
        }
    }
    def_hidden_bool(scope, raw_sel, b"_selEmpty", chosen_idx.is_none());
    crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
        let mut any_conn = false;
        for (i, &onid) in opt_nids.iter().enumerate() {
            if let Some(c) = d.set_live_checked(onid, chosen_idx == Some(i)) {
                any_conn |= c;
            }
        }
        if let Some(c) = d.set_live_value(sel_nid, &label) {
            any_conn |= c;
        }
        Some(any_conn)
    });
    bump_select_epoch(scope, global);
    update_select_selectedcontents_sync(scope, raw_sel);
}

pub(crate) fn select_set_selected_index_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    target_idx: i32,
) -> bool {
    let raw_sel = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this).unwrap_or(this);
    let Some(sel_nid) =
        crate::dom_wrapper::dom_node_nid_unwrapped(scope, raw_sel).filter(|&n| n >= 0)
    else {
        return false;
    };
    let Some(opt_nids) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let mut nids = Vec::new();
        collect_option_nids_rv(
            &h.0.read_view(),
            diting_dom::NodeId::new(sel_nid as u32),
            false,
            0,
            &mut nids,
        );
        nids
    }) else {
        return false;
    };
    let chosen_idx =
        (target_idx >= 0 && (target_idx as usize) < opt_nids.len()).then_some(target_idx as usize);
    finish_select_mutation_fast(scope, global, raw_sel, sel_nid, &opt_nids, chosen_idx);
    true
}

pub(crate) fn select_set_value_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    wanted: &str,
) -> bool {
    if crate::webidl::dom::domcore_elem_attr::any_surrogate_attr_ever() {
        return false;
    }
    let raw_sel = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this).unwrap_or(this);
    let Some(sel_nid) =
        crate::dom_wrapper::dom_node_nid_unwrapped(scope, raw_sel).filter(|&n| n >= 0)
    else {
        return false;
    };
    let Some((opt_nids, chosen_idx)) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let mut nids = Vec::new();
        collect_option_nids_rv(
            &rv,
            diting_dom::NodeId::new(sel_nid as u32),
            false,
            0,
            &mut nids,
        );
        let found = nids
            .iter()
            .position(|&onid| option_value_rv(&rv, diting_dom::NodeId::new(onid as u32)) == wanted);
        (nids, found)
    }) else {
        return false;
    };
    finish_select_mutation_fast(scope, global, raw_sel, sel_nid, &opt_nids, chosen_idx);
    true
}

pub(crate) fn option_set_selected_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    opt: Local<'_, v8::Object>,
    v: bool,
) -> bool {
    let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, opt).filter(|&n| n >= 0) else {
        return false;
    };
    let Some((sel_nid, is_mult, sib_nids)) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let sel_nid = h.ancestor_local_name(nid, "select");
        if sel_nid < 0 {
            return (sel_nid, false, Vec::new());
        }
        let rv = h.0.read_view();
        let sel_id = diting_dom::NodeId::new(sel_nid as u32);
        let is_mult = rv
            .get(sel_id)
            .is_some_and(|n| n.get_attribute("multiple").is_some());
        let mut nids = Vec::new();
        if v && !is_mult {
            collect_option_nids_rv(&rv, sel_id, false, 0, &mut nids);
        }
        (sel_nid, is_mult, nids)
    }) else {
        return false;
    };
    if sel_nid < 0 {
        def_hidden_bool(scope, opt, b"_selected", v);
        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.set_live_checked(nid, v));
        return true;
    }
    let sel_obj = as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
        scope, global, sel_nid,
    ));
    if v && !is_mult
        && let Some(ci) = sib_nids.iter().position(|&id| id == nid)
        && let Some(so) = sel_obj
    {
        let raw_sel = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, so).unwrap_or(so);
        finish_select_mutation_fast(scope, global, raw_sel, sel_nid, &sib_nids, Some(ci));
        return true;
    }
    def_hidden_bool(scope, opt, b"_selected", v);
    crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.set_live_checked(nid, v));
    if let Some(so) = sel_obj {
        let raw_sel = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, so).unwrap_or(so);
        if v {
            def_hidden_bool(scope, raw_sel, b"_selEmpty", false);
            let _ = call_global(scope, global, "_mirrorSelectLabel", &[raw_sel.into()]);
            bump_select_epoch(scope, global);
        } else {
            select_ask_for_reset_no_sc(scope, global, raw_sel);
        }
        update_select_selectedcontents_sync(scope, raw_sel);
    }
    true
}

/// Single-borrow pure-Rust check for `cb_text_sel_acc`:
/// `Some((nid, None))` = non-text-entry, `Some((nid, Some(u16_len)))` = text-entry + length,
/// `None` = fallback. Returning `nid` avoids a second `SlowGetAlignedPointer` in
/// `mirror_selection_direct_nid`.
pub(crate) fn text_entry_value_utf16_len_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    any_raw_live_surr: bool,
) -> Option<(i32, Option<u32>)> {
    let (nid, brand) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el).map(|n| (n, 0)))?;
    if nid < 0 {
        return None;
    }
    if brand != 0 {
        if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
            return Some((nid, None));
        }
        if (brand & crate::dom_wrapper::DOM_BRAND_HTML) != 0 {
            let tid = crate::dom_wrapper::dom_brand_tag_id(brand);
            if tid != 0
                && let Some((lo, _)) = crate::dom_wrapper::html_tag_pair(tid)
                && lo != "input"
                && lo != "textarea"
            {
                return Some((nid, None));
            }
        }
    }
    if any_raw_live_surr || crate::webidl::dom::domcore_elem_attr::any_surrogate_attr_ever() {
        return None;
    }
    let len_opt = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let node = rv.get(diting_dom::NodeId::new(nid as u32))?;
        let diting_dom::NodeData::Element { name, .. } = &node.data else {
            return Some(None);
        };
        match name.local.as_str() {
            "input" => {
                let eff = normalize_valid_input_type_static(
                    node.get_attribute_ns("", "type").unwrap_or(""),
                );
                if !matches!(eff, "text" | "search" | "url" | "tel" | "password") {
                    return Some(None);
                }
                let raw = node
                    .live_value()
                    .or_else(|| node.get_attribute("value"))
                    .unwrap_or("");
                let len = if raw.is_ascii() {
                    raw.bytes().filter(|&b| b != b'\r' && b != b'\n').count() as u32
                } else {
                    raw.chars()
                        .filter(|&c| c != '\r' && c != '\n')
                        .map(|c| c.len_utf16() as u32)
                        .sum()
                };
                Some(Some(len))
            }
            "textarea" => {
                let count = |s: &str| -> u32 {
                    let (mut n, mut prev_cr) = (0u32, false);
                    for ch in s.chars() {
                        if prev_cr && ch == '\n' {
                            prev_cr = false;
                            continue;
                        }
                        prev_cr = ch == '\r';
                        n += ch.len_utf16() as u32;
                    }
                    n
                };
                if let Some(lv) = node.live_value() {
                    return Some(Some(count(lv)));
                }
                let mut raw = String::new();
                let mut cur = node.first_child;
                while let Some(cid) = cur {
                    let Some(cn) = rv.get(cid) else { break };
                    if let diting_dom::NodeData::Text { contents: t } = &cn.data {
                        raw.push_str(t);
                    }
                    cur = cn.next_sibling;
                }
                Some(Some(count(&raw)))
            }
            _ => Some(None),
        }
    })
    .flatten()?;
    Some((nid, len_opt))
}

#[inline]
pub(crate) fn mirror_selection_direct_nid(
    scope: &mut v8::PinScope<'_, '_>,
    nid: i32,
    s: u32,
    e: u32,
) {
    if nid >= 0 {
        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
            d.set_selection(nid, s as usize, e as usize);
            Some(true)
        });
    }
}

#[inline]
pub(crate) fn mirror_selection_direct_opt(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    nid: Option<i32>,
    s: u32,
    e: u32,
) {
    match nid {
        Some(n) => mirror_selection_direct_nid(scope, n, s, e),
        None => mirror_selection_direct(scope, el, s, e),
    }
}

#[inline]
pub(crate) fn mirror_selection_direct(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    s: u32,
    e: u32,
) {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el))
        .filter(|&n| n >= 0)
    {
        mirror_selection_direct_nid(scope, nid, s, e);
    }
}
