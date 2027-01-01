//! Native WebIDL `HTMLSelectElement`/`HTMLOptionElement`/`HTMLLabelElement`/selection helpers.
//! Split partner of `html_controls_d1n.rs`.

use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, idx_obj, priv_call, priv_get, priv_set, prop_bool, prop_i32, prop_obj, prop_str,
    prop_str_lossy, prop_u32, set_prop_bool, set_prop_str, slice_utf16, webidl_cb,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use v8::Local;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_select_opt_acc, cb_text_sel_acc, cb_option_factory, cb_fire_select_event,
    cb_fire_text_selchange, cb_queue_text_selchange,
    super::html_selectedcontent::cb_sc_microtask,
);

pub(crate) fn strip_collapse_ascii_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = true;
    for ch in s.chars() {
        if matches!(ch, ' ' | '\t' | '\n' | '\x0c' | '\r') {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn collect_option_text(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    out: &mut String,
) {
    collect_option_text_depth(scope, node, out, 0);
}

fn collect_option_text_depth(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    out: &mut String,
    depth: usize,
) {
    if depth >= 256 || scope.is_execution_terminating() {
        return;
    }
    let Some(cn) = prop_obj(scope, node, "childNodes") else {
        return;
    };
    let len = prop_u32(scope, cn, "length").unwrap_or(0).min(100_000);
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        let Some(child) = idx_obj(scope, cn, i) else {
            continue;
        };
        let nt = prop_i32(scope, child, "nodeType").unwrap_or(0);
        if nt == 3 {
            if let Some(dv) =
                get_prop(scope, child, "data").or_else(|| get_prop(scope, child, "nodeValue"))
                && !dv.is_null_or_undefined()
            {
                out.push_str(&dv.to_rust_string_lossy(scope));
            }
        } else if nt == 1 {
            let ln = prop_str_lossy(scope, child, "localName").unwrap_or_default();
            if ln == "script" || ln == "img" {
                let ns = prop_str(scope, child, "namespaceURI").unwrap_or_default();
                if ns == "http://www.w3.org/1999/xhtml"
                    || (ln == "script" && ns == "http://www.w3.org/2000/svg")
                {
                    continue;
                }
            }
            collect_option_text_depth(scope, child, out, depth + 1);
        }
    }
}

pub(crate) fn option_text_content(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> String {
    let mut raw = String::new();
    collect_option_text(scope, el, &mut raw);
    strip_collapse_ascii_ws(&raw)
}

fn is_option_disabled(scope: &mut v8::PinScope<'_, '_>, opt: Local<'_, v8::Object>) -> bool {
    if let Some(dis) = super::html_controls::is_option_disabled_dom(scope, opt) {
        return dis;
    }
    let dk = v8_str(scope, "disabled");
    if call_method(scope, opt, "hasAttribute", &[dk.into()]).is_some_and(|v| v.boolean_value(scope))
    {
        return true;
    }
    let mut cur = prop_obj(scope, opt, "parentNode");
    for _ in 0..256 {
        let Some(p) = cur else { break };
        let ln = prop_str_lossy(scope, p, "localName").unwrap_or_default();
        if matches!(ln.as_str(), "select" | "option" | "hr") {
            break;
        }
        if ln == "optgroup" {
            return call_method(scope, p, "hasAttribute", &[dk.into()])
                .is_some_and(|v| v.boolean_value(scope));
        }
        cur = prop_obj(scope, p, "parentNode");
    }
    false
}

pub(crate) fn collect_select_options_walk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent: Local<'_, v8::Object>,
    in_optgroup: bool,
    depth: usize,
    out: &mut Vec<Local<'s, v8::Object>>,
) {
    if depth >= 128 {
        return;
    }
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, parent).filter(|&n| n >= 0)
        && let Some(nids) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            let mut v = Vec::new();
            super::html_controls::collect_option_nids_rv(
                &rv,
                diting_dom::NodeId::new(nid as u32),
                in_optgroup,
                depth,
                &mut v,
            );
            v
        })
    {
        out.reserve(nids.len());
        let mut global_opt = None;
        for onid in nids {
            if let Some(w) = crate::dom_wrapper::wrapper_get_fast(scope, onid) {
                out.push(w);
            } else {
                let g =
                    *global_opt.get_or_insert_with(|| scope.get_current_context().global(scope));
                if let Some(o) = as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                    scope, g, onid,
                )) {
                    out.push(o);
                }
            }
        }
        return;
    }
    let Some(cn) = prop_obj(scope, parent, "childNodes") else {
        return;
    };
    let len = prop_u32(scope, cn, "length").unwrap_or(0);
    for i in 0..len {
        let Some(ch) = idx_obj(scope, cn, i) else {
            continue;
        };
        if prop_i32(scope, ch, "nodeType").unwrap_or(0) != 1 {
            continue;
        }
        match prop_str_lossy(scope, ch, "localName")
            .unwrap_or_default()
            .as_str()
        {
            "option" => out.push(ch),
            "select" | "hr" | "datalist" => {}
            "optgroup" if !in_optgroup => {
                collect_select_options_walk(scope, ch, true, depth + 1, out)
            }
            "optgroup" => {}
            _ => collect_select_options_walk(scope, ch, in_optgroup, depth + 1, out),
        }
    }
}

pub(crate) fn eval_select_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    select_el: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    collect_select_options_walk(scope, select_el, false, 0, &mut out);
    out
}

pub(crate) fn option_raw_selected(
    scope: &mut v8::PinScope<'_, '_>,
    opt: Local<'_, v8::Object>,
) -> bool {
    if let Some(s) = super::html_controls::own_prop_if_present(scope, opt, b"_selected") {
        return s.boolean_value(scope);
    }
    if let Some(s) = super::html_controls::own_prop_if_present(scope, opt, b"_initSelected") {
        return s.boolean_value(scope);
    }
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, opt).filter(|&n| n >= 0)
        && let Some(res) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            let n = rv.get(diting_dom::NodeId::new(nid as u32))?;
            Some(
                n.live_checked()
                    .unwrap_or_else(|| n.get_attribute("selected").is_some()),
            )
        })
        .flatten()
    {
        return res;
    }
    super::html_controls::dom_has_attr_fast(scope, opt, "selected")
}

fn eval_select_selected_from_opts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    select_el: Local<'_, v8::Object>,
    opts: &[Local<'s, v8::Object>],
) -> Vec<Local<'s, v8::Object>> {
    let mut sel: Vec<Local<v8::Object>> = opts
        .iter()
        .copied()
        .filter(|&o| option_raw_selected(scope, o))
        .collect();
    if !super::html_controls::dom_has_attr_fast(scope, select_el, "multiple") {
        if sel.len() > 1 {
            let last = *sel.last().unwrap();
            sel.clear();
            sel.push(last);
        } else if sel.is_empty() && !opts.is_empty() {
            let sel_empty =
                super::html_controls::own_prop_if_present(scope, select_el, b"_selEmpty")
                    .is_some_and(|v| v.is_true());
            let sz = prop_i32(scope, select_el, "size").unwrap_or(0);
            if !sel_empty
                && sz <= 1
                && let Some(&first_en) = opts.iter().find(|&&o| !is_option_disabled(scope, o))
            {
                sel.push(first_en);
            }
        }
    }
    sel
}

pub(crate) fn eval_select_selected_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    select_el: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let opts = eval_select_options(scope, select_el);
    eval_select_selected_from_opts(scope, select_el, &opts)
}

pub(crate) fn bump_select_epoch(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    crate::webidl::core::bootstrap::bump_mutation_epoch(scope, global);
}

pub(crate) fn sync_option_selected_attr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    is_set: bool,
) {
    let ln = prop_str_lossy(scope, el, "localName").unwrap_or_default();
    if ln != "option" {
        return;
    }
    let ik = v8_str(scope, "_initSelected");
    let had_init = el.has_own_property(scope, ik.into()) == Some(true);
    let _ = el.delete(scope, ik.into());
    if get_prop(scope, el, "_selected").is_some_and(|v| !v.is_undefined()) {
        return;
    }
    if had_init && let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.clear_live_state(nid));
    }
    let sel_parent = crate::dom_wrapper::dom_node_nid(scope, el)
        .and_then(|nid_i| {
            crate::dom_direct::with_dom_tree_ref(scope, |d| d.ancestor_local_name(nid_i, "select"))
        })
        .filter(|&a| a >= 0)
        .map(|a| crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, a))
        .and_then(as_obj);
    if let Some(p) = sel_parent {
        if is_set {
            let mk = v8_str(scope, "multiple");
            let mult = call_method(scope, p, "hasAttribute", &[mk.into()])
                .is_some_and(|v| v.boolean_value(scope));
            if !mult {
                let fl = v8::Boolean::new(scope, false);
                for o in eval_select_options(scope, p) {
                    if !o.strict_equals(el.into()) {
                        let _ = o.delete(scope, ik.into());
                        if get_prop(scope, o, "_selected").is_some_and(|v| !v.is_undefined()) {
                            set_prop(scope, o, "_selected", fl.into());
                        }
                    }
                }
            }
            set_prop_bool(scope, p, "_selEmpty", false);
        }
        let _ = call_global(scope, global, "_mirrorSelectLabel", &[p.into()]);
        bump_select_epoch(scope, global);
        super::html_selectedcontent::update_select_selectedcontents_sync(scope, p);
    }
}

fn select_display_size(scope: &mut v8::PinScope<'_, '_>, select_el: Local<'_, v8::Object>) -> u32 {
    let sk_sz = v8_str(scope, "size");
    call_method(scope, select_el, "getAttribute", &[sk_sz.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .and_then(|s| {
            let t = s.trim_start_matches(['\t', '\n', '\x0c', '\r', ' ']);
            let t = t.strip_prefix('+').unwrap_or(t);
            let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u32>().ok().filter(|&n| n >= 1)
        })
        .unwrap_or(1)
}

pub(crate) fn select_ask_for_reset_no_sc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    select_el: Local<'_, v8::Object>,
) {
    let mk = v8_str(scope, "multiple");
    let mult = call_method(scope, select_el, "hasAttribute", &[mk.into()])
        .is_some_and(|v| v.boolean_value(scope));
    if mult {
        let _ = call_global(scope, global, "_mirrorSelectLabel", &[select_el.into()]);
        return;
    }
    set_prop_bool(scope, select_el, "_selEmpty", false);
    let dsz = select_display_size(scope, select_el);
    if super::html_select_bulk::try_select_ask_for_reset_large(scope, global, select_el, dsz) {
        return;
    }
    let opts = eval_select_options(scope, select_el);
    let sel: Vec<Local<v8::Object>> = opts
        .iter()
        .copied()
        .filter(|&o| option_raw_selected(scope, o))
        .collect();
    if sel.len() > 1 {
        let sk = v8_str(scope, "_selected");
        let fl = v8::Boolean::new(scope, false);
        for &o in &sel[..sel.len() - 1] {
            let _ = call_global(scope, global, "__def", &[o.into(), sk.into(), fl.into()]);
            if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, o) {
                crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                    d.set_live_checked(nid, false)
                });
            }
        }
    } else if sel.is_empty() && dsz <= 1 {
        let tr = v8::Boolean::new(scope, true);
        let sk = v8_str(scope, "_selected");
        if let Some(&first_en) = opts.iter().find(|&&o| !is_option_disabled(scope, o)) {
            let _ = call_global(
                scope,
                global,
                "__def",
                &[first_en.into(), sk.into(), tr.into()],
            );
            if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, first_en) {
                crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                    d.set_live_checked(nid, true)
                });
            }
        }
    }
    let _ = call_global(scope, global, "_mirrorSelectLabel", &[select_el.into()]);
    bump_select_epoch(scope, global);
}

/// HTML §4.10.7 "ask for a reset" algorithm for `<select>`:
/// For a non-multiple `<select>`, ensures at most one option is selected
/// (keeping the last), and when display size <= 1 with none selected, selects
/// the first non-disabled option.
pub(crate) fn select_ask_for_reset(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    select_el: Local<'_, v8::Object>,
) {
    select_ask_for_reset_no_sc(scope, global, select_el);
}

pub(crate) fn sync_select_multiple_removed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let ln = prop_str_lossy(scope, el, "localName").unwrap_or_default();
    if ln != "select" {
        return;
    }
    // HTML §4.10.7: when `multiple` is removed, if multiple options were
    // selected, keep the FIRST selected option in tree order and deselect the rest.
    let opts = eval_select_options(scope, el);
    let sel: Vec<Local<v8::Object>> = opts
        .iter()
        .copied()
        .filter(|&o| option_raw_selected(scope, o))
        .collect();
    if sel.len() > 1 {
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, el, "_selEmpty", fl.into());
        let sk = v8_str(scope, "_selected");
        for &o in &sel[1..] {
            let _ = call_global(scope, global, "__def", &[o.into(), sk.into(), fl.into()]);
            if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, o) {
                crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                    d.set_live_checked(nid, false)
                });
            }
        }
        let _ = call_global(scope, global, "_mirrorSelectLabel", &[el.into()]);
        bump_select_epoch(scope, global);
        super::html_selectedcontent::update_select_selectedcontents_sync(scope, el);
        return;
    }
    select_ask_for_reset_no_sc(scope, global, el);
    super::html_selectedcontent::update_select_selectedcontents_sync(scope, el);
}

/// Fast-path DOM mutation hook called after `appendChild`/`insertBefore`/
/// `removeChild`/`replaceChild` on `parent`: if `parent` is a `<select>` or an
/// `<optgroup>` inside a `<select>`, apply HTML §4.10.7 reset semantics.
pub(crate) fn maybe_ask_select_reset(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    inserted_node: Option<Local<'_, v8::Object>>,
) {
    // Fast prototype gate: avoid invoking the `localName` getter / `_OPS` bridge
    // on every ordinary `appendChild`/`removeChild` (keeps leaf-mutation perf flat).
    let pk = v8::String::new_from_one_byte(scope, b"prototype", v8::NewStringType::Internalized)
        .unwrap();
    let sel_proto =
        v8::String::new_from_one_byte(scope, b"HTMLSelectElement", v8::NewStringType::Internalized)
            .and_then(|k| global.get(scope, k.into()))
            .and_then(as_obj)
            .and_then(|c| c.get(scope, pk.into()))
            .filter(|v| v.is_object());
    let og_proto = v8::String::new_from_one_byte(
        scope,
        b"HTMLOptGroupElement",
        v8::NewStringType::Internalized,
    )
    .and_then(|k| global.get(scope, k.into()))
    .and_then(as_obj)
    .and_then(|c| c.get(scope, pk.into()))
    .filter(|v| v.is_object());
    let is_select = sel_proto
        .is_some_and(|p| crate::webidl::dom::domcore_node::has_proto_fast(scope, parent, p));
    let is_optgroup = !is_select
        && og_proto
            .is_some_and(|p| crate::webidl::dom::domcore_node::has_proto_fast(scope, parent, p));
    let select_el = if is_select {
        parent
    } else if is_optgroup {
        let Some(p) = prop_obj(scope, parent, "parentNode") else {
            return;
        };
        if sel_proto
            .is_some_and(|sp| crate::webidl::dom::domcore_node::has_proto_fast(scope, p, sp))
        {
            p
        } else if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, parent) {
            let anc = crate::dom_direct::with_dom_tree_ref(scope, |d| {
                d.ancestor_local_name(nid, "select")
            })
            .unwrap_or(-1);
            if anc >= 0 {
                let Some(sel_o) = as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                    scope, global, anc,
                )) else {
                    return;
                };
                sel_o
            } else {
                return;
            }
        } else {
            return;
        }
    } else if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, parent) {
        let anc =
            crate::dom_direct::with_dom_tree_ref(scope, |d| d.ancestor_local_name(nid, "select"))
                .unwrap_or(-1);
        if anc >= 0 {
            let Some(sel_o) = as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                scope, global, anc,
            )) else {
                return;
            };
            sel_o
        } else {
            return;
        }
    } else {
        return;
    };
    let parent_in_og = is_optgroup;
    if let Some(ins) = inserted_node {
        let ins_s = Local::new(scope, ins);
        if let Some(win_opt) = super::html_selectedcontent::find_last_selected_opt_in_inserted(
            scope,
            ins_s,
            parent_in_og,
        ) {
            let mk = v8_str(scope, "multiple");
            let mult = call_method(scope, select_el, "hasAttribute", &[mk.into()])
                .is_some_and(|v| v.boolean_value(scope));
            if !mult {
                super::html_selectedcontent::deselect_other_options(
                    scope, global, select_el, win_opt,
                );
                if super::html_selectedcontent::select_opt_changed_from_last(
                    scope,
                    select_el,
                    Some(win_opt),
                ) {
                    super::html_selectedcontent::mark_select_sc_pending(scope, select_el);
                }
                return;
            }
        }
    }
    select_ask_for_reset_no_sc(scope, global, select_el);
    let new_sel = eval_select_selected_options(scope, select_el)
        .first()
        .copied();
    if super::html_selectedcontent::select_opt_changed_from_last(scope, select_el, new_sel) {
        if inserted_node.is_none() {
            super::html_selectedcontent::queue_select_selectedcontent_update(
                scope, global, select_el,
            );
        } else {
            super::html_selectedcontent::mark_select_sc_pending(scope, select_el);
        }
    }
}

fn sync_select_after_add(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    select_el: Local<'_, v8::Object>,
    added_item: Local<'_, v8::Value>,
) {
    let Some(item_obj) = as_obj(added_item) else {
        return;
    };
    let ln = prop_str_lossy(scope, item_obj, "localName").unwrap_or_default();
    let item_sel = ln == "option" && prop_bool(scope, item_obj, "selected");
    if item_sel {
        let mk = v8_str(scope, "multiple");
        let mult = call_method(scope, select_el, "hasAttribute", &[mk.into()])
            .is_some_and(|v| v.boolean_value(scope));
        if !mult {
            let ok = v8_str(scope, "option");
            if let Some(sibs) =
                call_method(scope, select_el, "querySelectorAll", &[ok.into()]).and_then(as_obj)
            {
                let len = prop_u32(scope, sibs, "length").unwrap_or(0);
                let fl = v8::Boolean::new(scope, false);
                for i in 0..len {
                    if let Some(s) = idx_obj(scope, sibs, i)
                        && !s.strict_equals(item_obj.into())
                    {
                        set_prop(scope, s, "_selected", fl.into());
                        if let Some(snid) = crate::dom_wrapper::dom_node_nid(scope, s) {
                            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                                d.set_live_checked(snid, false)
                            });
                        }
                    }
                }
            }
        }
        set_prop_bool(scope, select_el, "_selEmpty", false);
        let _ = call_global(scope, global, "_mirrorSelectLabel", &[select_el.into()]);
    } else {
        select_ask_for_reset(scope, global, select_el);
    }
}

webidl_cb!(pub(crate) fn cb_select_opt_acc(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            let raw_this =
                crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this).unwrap_or(this);
            if let Some(cached) =
                super::html_controls::own_prop_if_present(scope, raw_this, b"_optionsCol")
                    .filter(|v| v.is_object())
            {
                rv.set(cached);
                return None;
            }
            let empty = v8::Array::new(scope, 0);
            let kind = v8_str(scope, "options");
            let spec = v8::Object::new(scope);
            set_prop_str(scope, spec, "kind", "selectOptions");
            if let Some(col) = priv_call(
                scope,
                global,
                b"diting#g:mkCollection",
                &[empty.into(), kind.into(), raw_this.into(), spec.into()],
            ) {
                let ck = crate::webidl::core::v8_util::istr(scope, b"_optionsCol");
                let _ = raw_this.define_own_property(
                    scope,
                    ck.into(),
                    col,
                    v8::PropertyAttribute::DONT_ENUM,
                );
                rv.set(col);
            }
        }
        1 => {
            if !crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "HTMLSelectElement",
                "add",
            ) {
                return None;
            }
            let item = args.get(0);
            let before = if args.length() >= 2 {
                args.get(1)
            } else {
                v8::null(scope).into()
            };
            let ok_item = as_obj(item)
                .map(|o| {
                    let nt = prop_i32(scope, o, "nodeType").unwrap_or(0);
                    let ln = prop_str_lossy(scope, o, "localName").unwrap_or_default();
                    nt == 1 && (ln == "option" || ln == "optgroup")
                })
                .unwrap_or(false);
            if !ok_item {
                throw_type_error(
                    scope,
                    "Failed to execute 'add' on 'HTMLSelectElement': parameter 1 is not of type 'HTMLOptionElement' or 'HTMLOptGroupElement'.",
                );
                return None;
            }
            if let Some(item_obj) = as_obj(item)
                && (item_obj.strict_equals(this.into())
                    || call_method(scope, item_obj, "contains", &[this.into()])
                        .is_some_and(|v| v.boolean_value(scope)))
                {
                    throw_dom_exception(
                        scope,
                        "Failed to execute 'add' on 'HTMLSelectElement': The new child element contains the parent.",
                        "HierarchyRequestError",
                    );
                    return None;
                }
            if before.is_null() || before.is_undefined() {
                let _ = call_method(scope, this, "appendChild", &[item]);
                sync_select_after_add(scope, global, this, item);
                return None;
            }
            if let Some(before_obj) = as_obj(before) {
                let is_elem = prop_i32(scope, before_obj, "nodeType").unwrap_or(0) == 1;
                if is_elem {
                    let is_desc = !before.strict_equals(this.into())
                        && call_method(scope, this, "contains", &[before])
                            .is_some_and(|v| v.boolean_value(scope));
                    if !is_desc {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'add' on 'HTMLSelectElement': The node before which the new node is to be inserted is not a descendant of this node.",
                            "NotFoundError",
                        );
                        return None;
                    }
                    if before.strict_equals(item) {
                        return None;
                    }
                    let parent = prop_obj(scope, before_obj, "parentNode").unwrap_or(this);
                    let _ = call_method(scope, parent, "insertBefore", &[item, before]);
                    sync_select_after_add(scope, global, this, item);
                    return None;
                }
            }
            let idx = before.int32_value(scope)?;
            if idx < 0 {
                let _ = call_method(scope, this, "appendChild", &[item]);
                sync_select_after_add(scope, global, this, item);
                return None;
            }
            let ref_el = prop_obj(scope, this, "options")
                .and_then(|opts| opts.get_index(scope, idx as u32))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope));
            if let Some(ref_v) = ref_el {
                if ref_v.strict_equals(item) {
                    return None;
                }
                let parent = as_obj(ref_v)
                    .and_then(|o| get_prop(scope, o, "parentNode"))
                    .and_then(as_obj)
                    .unwrap_or(this);
                let _ = call_method(scope, parent, "insertBefore", &[item, ref_v]);
            } else {
                let _ = call_method(scope, this, "appendChild", &[item]);
            }
            sync_select_after_add(scope, global, this, item);
        }
        2 => {
            if let Some(idx) = super::html_selectedcontent::select_get_selected_index_fast(scope, this) {
                rv.set_int32(idx);
                return None;
            }
            let opts = eval_select_options(scope, this);
            let sel = eval_select_selected_from_opts(scope, this, &opts);
            if let Some(&first_sel) = sel.first()
                && let Some(i) = opts.iter().position(|&opt| opt.strict_equals(first_sel.into()))
            {
                rv.set_uint32(i as u32);
                return None;
            }
            rv.set_int32(-1);
        }
        3 => {
            let target_idx = args.get(0).int32_value(scope)?;
            if super::html_selectedcontent::select_set_selected_index_fast(
                scope, global, this, target_idx,
            ) {
                return None;
            }
            let mut matched = false;
            if let Some(opts) = prop_obj(scope, this, "options") {
                let len = prop_u32(scope, opts, "length").unwrap_or(0);
                for i in 0..len {
                    if let Some(opt) = idx_obj(scope, opts, i) {
                        let sel = target_idx >= 0 && (target_idx as u32) == i;
                        if sel {
                            matched = true;
                        }
                        set_prop_bool(scope, opt, "_selected", sel);
                        if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, opt) {
                            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                                d.set_live_checked(nid, sel)
                            });
                        }
                    }
                }
            }
            set_prop_bool(scope, this, "_selEmpty", !matched);
            let _ = call_global(scope, global, "_mirrorSelectLabel", &[this.into()]);
            bump_select_epoch(scope, global);
            super::html_selectedcontent::update_select_selectedcontents_sync(scope, this);
        }
        4 => {
            let raw_this =
                crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this).unwrap_or(this);
            if let Some(cached) =
                super::html_controls::own_prop_if_present(scope, raw_this, b"_selectedOptionsCol")
                    .filter(|v| v.is_object())
            {
                rv.set(cached);
                return None;
            }
            let empty = v8::Array::new(scope, 0);
            let kind = v8_str(scope, "collection");
            let spec = v8::Object::new(scope);
            set_prop_str(scope, spec, "kind", "selectedOptions");
            if let Some(col) = priv_call(
                scope,
                global,
                b"diting#g:mkCollection",
                &[empty.into(), kind.into(), raw_this.into(), spec.into()],
            ) {
                let ck = crate::webidl::core::v8_util::istr(scope, b"_selectedOptionsCol");
                let _ = raw_this.define_own_property(
                    scope,
                    ck.into(),
                    col,
                    v8::PropertyAttribute::DONT_ENUM,
                );
                rv.set(col);
            }
        }
        5 => {
            if let Some(val) = super::html_selectedcontent::select_get_value_fast(scope, this) {
                rv.set(v8_str(scope, &val).into());
                return None;
            }
            let sel = eval_select_selected_options(scope, this);
            if let Some(&first_sel) = sel.first()
                && let Some(val) = get_prop(scope, first_sel, "value")
            {
                rv.set(val);
                return None;
            }
            rv.set(v8_str(scope, "").into());
        }
        6 => {
            let wanted_js = args.get(0).to_string(scope)?;
            let mut buf = [0u8; 64];
            let owned: String;
            let wanted: &str =
                if let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, wanted_js, &mut buf) {
                    a
                } else {
                    owned = wanted_js.to_rust_string_lossy(scope);
                    &owned
                };
            if super::html_selectedcontent::select_set_value_fast(scope, global, this, wanted) {
                return None;
            }
            let opts = eval_select_options(scope, this);
            let sk = v8_str(scope, "_selected");
            let mut matched = false;
            for opt in opts {
                let opt_val = prop_str_lossy(scope, opt, "value").unwrap_or_default();
                let sel = !matched && opt_val == wanted;
                if sel {
                    matched = true;
                }
                let bv = v8::Boolean::new(scope, sel);
                let _ = call_global(scope, global, "__def", &[opt.into(), sk.into(), bv.into()]);
                if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, opt) {
                    crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                        d.set_live_checked(nid, sel)
                    });
                }
            }
            set_prop_bool(scope, this, "_selEmpty", !matched);
            let _ = call_global(scope, global, "_mirrorSelectLabel", &[this.into()]);
            bump_select_epoch(scope, global);
            super::html_selectedcontent::update_select_selectedcontents_sync(scope, this);
        }
        7 => {
            let txt = option_text_content(scope, this);
            rv.set(v8_str(scope, &txt).into());
        }
        8 => {
            set_prop(scope, this, "textContent", args.get(0));
        }
        9 => {
            if !crate::webidl::dom::domcore_elem_attr::any_surrogate_attr_ever()
                && let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, this).filter(|&n| n >= 0)
                && let Some(val) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                    super::html_selectedcontent::option_value_rv(
                        &h.0.read_view(),
                        diting_dom::NodeId::new(nid as u32),
                    )
                })
            {
                rv.set(v8_str(scope, &val).into());
                return None;
            }
            let nl = v8::null(scope);
            let vk = v8_str(scope, "value");
            if let Some(a) = call_method(scope, this, "getAttributeNS", &[nl.into(), vk.into()])
                && !a.is_null() {
                    rv.set(a);
                    return None;
                }
            let txt = option_text_content(scope, this);
            rv.set(v8_str(scope, &txt).into());
        }
        10 => {
            let s = args.get(0).to_rust_string_lossy(scope);
            let vk = v8_str(scope, "value");
            let sv = v8_str(scope, &s);
            let _ = call_method(scope, this, "setAttribute", &[vk.into(), sv.into()]);
        }
        11 => {
            // HTML §4.10.10: when inside a `<select>`, selectedness obeys the
            // select's single/multiple rules (duplicate `<option selected>` in a
            // single-select only selects the winning option; display size <= 1
            // defaults to the first enabled option when none explicitly selected).
            let sel_parent = crate::dom_wrapper::dom_node_nid(scope, this)
                .and_then(|nid_i| {
                    crate::dom_direct::with_dom_tree_ref(scope, |d| {
                        d.ancestor_local_name(nid_i, "select")
                    })
                })
                .filter(|&a| a >= 0)
                .map(|a| crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(scope, global, a))
                .and_then(as_obj);
            if let Some(p) = sel_parent {
                let sel = eval_select_selected_options(scope, p);
                rv.set_bool(sel.iter().any(|&o| o.strict_equals(this.into())));
                return None;
            }
            rv.set_bool(option_raw_selected(scope, this));
        }
        12 => {
            let v = args.get(0).boolean_value(scope);
            if super::html_selectedcontent::option_set_selected_fast(scope, global, this, v) {
                return None;
            }
            let sk = v8_str(scope, "_selected");
            let bv = v8::Boolean::new(scope, v);
            let _ = call_global(scope, global, "__def", &[this.into(), sk.into(), bv.into()]);
        }
        13 => {
            let fk = v8_str(scope, "for");
            let v = call_method(scope, this, "getAttribute", &[fk.into()])
                .filter(|x| x.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(v);
        }
        14 => {
            let s = args.get(0).to_rust_string_lossy(scope);
            let fk = v8_str(scope, "for");
            let sv = v8_str(scope, &s);
            let _ = call_method(scope, this, "setAttribute", &[fk.into(), sv.into()]);
        }
        15 => {
            rv_opt(&mut rv, call_global(scope, global, "_labeledControl", &[this.into()]));
        }
        16 => {
            const PRIV_DL_OPTS: &[u8] = b"diting:datalist_options";
            if let Some(cached) = priv_get(scope, this, PRIV_DL_OPTS)
                && cached.is_object() {
                    rv.set(cached);
                    return None;
                }
            let empty = v8::Array::new(scope, 0);
            let kind = v8_str(scope, "collection");
            let ok = v8_str(scope, "option");
            if let Some(col) = priv_call(
                scope,
                global,
                b"diting#g:mkCollection",
                &[empty.into(), kind.into(), this.into(), ok.into()],
            ) {
                priv_set(scope, this, PRIV_DL_OPTS, col);
                rv.set(col);
            }
        }
        17 => {
            let nl = v8::null(scope);
            let lk = v8_str(scope, "label");
            if let Some(a) = call_method(scope, this, "getAttributeNS", &[nl.into(), lk.into()])
                && !a.is_null() {
                    rv.set(a);
                    return None;
                }
            let txt = option_text_content(scope, this);
            rv.set(v8_str(scope, &txt).into());
        }
        18 => {
            let s = args.get(0).to_rust_string_lossy(scope);
            let lk = v8_str(scope, "label");
            let sv = v8_str(scope, &s);
            let _ = call_method(scope, this, "setAttribute", &[lk.into(), sv.into()]);
        }
        19 => {
            if args.length() == 0 {
                if let Some(el_rm) = prop_obj(scope, global, "Element")
                    .and_then(|c| get_prop(scope, c, "prototype"))
                    .and_then(as_obj)
                    .and_then(|p| get_prop(scope, p, "remove"))
                    .and_then(as_fn)
                {
                    let _ = el_rm.call(scope, this.into(), &[]);
                }
            } else if let Some(opts) = prop_obj(scope, this, "options") {
                let _ = call_method(scope, opts, "remove", &[args.get(0)]);
                select_ask_for_reset(scope, global, this);
            }
        }
        _ => {}
    }
});

fn throw_sel_type_err(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, method: &str) {
    let tk = v8_str(scope, "type");
    let ty = if get_prop(scope, el, "getAttribute")
        .map(|v| v.is_function())
        .unwrap_or(false)
    {
        call_method(scope, el, "getAttribute", &[tk.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_else(|| "text".to_string())
    } else {
        "text".to_string()
    };
    let msg = format!(
        "Failed to execute '{method}' on 'HTMLInputElement': The input element's type ('{ty}') does not support selection."
    );
    throw_dom_exception(scope, &msg, "InvalidStateError");
}

fn is_text_entry(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    if let Some(res) = super::html_controls::is_text_entry_dom(scope, this) {
        return res;
    }
    call_global(scope, global, "_ns_isTextEntry", &[this.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

use super::html_selectedcontent::mirror_selection_direct_opt as mirror_sel_opt;

#[inline]
fn text_entry_len_and_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<(Option<i32>, u32)> {
    if let Some((nid, fast)) = super::html_selectedcontent::text_entry_value_utf16_len_fast(
        scope,
        this,
        super::html_controls::any_raw_live_surr(),
    ) {
        return fast.map(|len| (Some(nid), len));
    }
    if !is_text_entry(scope, global, this) {
        return None;
    }
    let len = get_prop(scope, this, "value")
        .filter(|v| !v.is_null() && !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope).encode_utf16().count() as u32)
        .unwrap_or(0);
    Some((None, len))
}

// Text-entry selection accessors & methods:
// 0=get selectionStart, 1=set selectionStart, 2=get selectionEnd, 3=set selectionEnd,
// 4=get selectionDirection, 5=set selectionDirection, 6=setSelectionRange,
// 7=setRangeText, 8=select
webidl_cb!(pub(crate) fn cb_text_sel_acc(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let raw_op = args.data().int32_value(scope).unwrap_or(-1);
    let iface = if (raw_op & 16) != 0 {
        "HTMLTextAreaElement"
    } else {
        "HTMLInputElement"
    };
    let op = if raw_op >= 0 { raw_op & 15 } else { -1 };

    match op {
        0 => {
            let Some((_, len)) = text_entry_len_and_nid(scope, global, this) else {
                rv.set_null();
                return None;
            };
            let v = super::html_controls::sel_start_get_eff(scope, this, len)
                .unwrap_or(0)
                .min(len);
            rv.set_uint32(v);
        }
        1 => {
            let Some((nid, len)) = text_entry_len_and_nid(scope, global, this) else {
                throw_sel_type_err(scope, this, "selectionStart");
                return None;
            };
            let v = args.get(0);
            let n = if v.is_null_or_undefined() { 0 } else { v.uint32_value(scope)? };
            let old_s = super::html_controls::sel_start_get_eff(scope, this, len).unwrap_or(0).min(len);
            let old_e = super::html_controls::sel_end_get_eff(scope, this, len).unwrap_or(0).min(len);
            let clamped = n.min(len);
            crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, this, clamped);
            let new_e = if old_e < clamped {
                crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, this, clamped);
                clamped
            } else {
                old_e
            };
            super::html_controls::note_explicit_sel_write(scope, this);
            mirror_sel_opt(scope, this, nid, clamped, new_e);
            if (clamped, new_e) != (old_s, old_e) {
                queue_select_event(scope, global, this);
                queue_text_control_selectionchange(scope, global, this);
            }
        }
        2 => {
            let Some((_, len)) = text_entry_len_and_nid(scope, global, this) else {
                rv.set_null();
                return None;
            };
            let v = super::html_controls::sel_end_get_eff(scope, this, len)
                .unwrap_or(0)
                .min(len);
            rv.set_uint32(v);
        }
        3 => {
            let Some((nid, len)) = text_entry_len_and_nid(scope, global, this) else {
                throw_sel_type_err(scope, this, "selectionEnd");
                return None;
            };
            let v = args.get(0);
            let n = if v.is_null_or_undefined() { 0 } else { v.uint32_value(scope)? };
            let old_s = super::html_controls::sel_start_get_eff(scope, this, len).unwrap_or(0).min(len);
            let old_e = super::html_controls::sel_end_get_eff(scope, this, len).unwrap_or(0).min(len);
            let clamped = n.min(len);
            let new_s = if clamped < old_s {
                crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, this, clamped);
                clamped
            } else {
                old_s
            };
            crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, this, clamped);
            super::html_controls::note_explicit_sel_write(scope, this);
            mirror_sel_opt(scope, this, nid, new_s, clamped);
            if (new_s, clamped) != (old_s, old_e) {
                queue_select_event(scope, global, this);
                queue_text_control_selectionchange(scope, global, this);
            }
        }
        4 => {
            if !is_text_entry(scope, global, this) {
                rv.set_null();
                return None;
            }
            if let Some(v) = crate::webidl::dom::dom_wrap_sel::sel_dir_get(scope, this) {
                rv.set(v);
                return None;
            }
            rv.set(crate::webidl::core::v8_util::istr(scope, b"none").into());
        }
        5 => {
            if !is_text_entry(scope, global, this) {
                throw_sel_type_err(scope, this, "selectionDirection");
                return None;
            }
            let old_d = sel_dir_str(scope, this);
            let s = args.get(0).to_rust_string_lossy(scope);
            let dir = if s == "forward" || s == "backward" {
                s.as_str()
            } else {
                "none"
            };
            crate::webidl::dom::dom_wrap_sel::sel_dir_set(scope, this, dir);
            if dir != old_d.as_str() {
                queue_select_event(scope, global, this);
                queue_text_control_selectionchange(scope, global, this);
            }
        }
        6 => {
            // setSelectionRange(start, end, direction)
            if !crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                2,
                iface,
                "setSelectionRange",
            ) {
                return None;
            }
            let Some((nid, cur_len)) = text_entry_len_and_nid(scope, global, this) else {
                throw_sel_type_err(scope, this, "setSelectionRange");
                return None;
            };
            let raw_s = if args.get(0).is_null() || args.get(0).is_undefined() {
                0
            } else {
                args.get(0).uint32_value(scope)?
            };
            let raw_e = if args.get(1).is_null() || args.get(1).is_undefined() {
                0
            } else {
                args.get(1).uint32_value(scope)?
            };
            let ds_raw = if args.length() >= 3 && !args.get(2).is_undefined() {
                let js_s = args.get(2).to_string(scope)?;
                js_s.to_rust_string_lossy(scope)
            } else {
                String::new()
            };
            let old_s = super::html_controls::sel_start_get_eff(scope, this, cur_len).unwrap_or(0).min(cur_len);
            let old_e = super::html_controls::sel_end_get_eff(scope, this, cur_len).unwrap_or(0).min(cur_len);
            let old_d = sel_dir_str(scope, this);
            // HTML §4.10.5.2.9: clamp end to value length; if end < start, set start = end.
            let e = raw_e.min(cur_len);
            let s = raw_s.min(cur_len).min(e);
            let dir = if ds_raw == "forward" || ds_raw == "backward" {
                ds_raw.as_str()
            } else {
                "none"
            };
            crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, this, s);
            crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, this, e);
            if dir != "none" || old_d != "none" {
                crate::webidl::dom::dom_wrap_sel::sel_dir_set(scope, this, dir);
            }
            super::html_controls::note_explicit_sel_write(scope, this);
            mirror_sel_opt(scope, this, nid, s, e);
            if (s, e, dir) != (old_s, old_e, old_d.as_str()) {
                queue_select_event(scope, global, this);
                queue_text_control_selectionchange(scope, global, this);
            }
        }
        7 => {
            // setRangeText(replacement, start, end, selectMode)
            if !crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                iface,
                "setRangeText",
            ) {
                return None;
            }
            if !is_text_entry(scope, global, this) {
                throw_sel_type_err(scope, this, "setRangeText");
                return None;
            }
            let repl_js = args.get(0).to_string(scope)?;
            let repl = repl_js.to_rust_string_lossy(scope);
            let str_val = get_prop(scope, this, "value")
                .filter(|v| !v.is_null() && !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let val_len = str_val.encode_utf16().count() as u32;
            let raw_start = if args.get(1).is_undefined() {
                prop_u32(scope, this, "selectionStart").unwrap_or(0)
            } else {

                args.get(1).uint32_value(scope)?
            };
            let raw_end = if args.get(2).is_undefined() {
                prop_u32(scope, this, "selectionEnd").unwrap_or(0)
            } else {

                args.get(2).uint32_value(scope)?
            };
            let mode = if args.length() >= 4 && !args.get(3).is_undefined() {
                let ms = args.get(3).to_string(scope)?;
                let m = ms.to_rust_string_lossy(scope);
                if !matches!(m.as_str(), "select" | "start" | "end" | "preserve") {
                    throw_type_error(
                        scope,
                        &format!(
                            "Failed to execute 'setRangeText' on 'HTMLInputElement': The provided value '{m}' is not a valid enum value of type SelectionMode."
                        ),
                    );
                    return None;
                }
                m
            } else {
                "preserve".to_string()
            };
            if !args.get(1).is_undefined() && raw_start > raw_end {
                throw_dom_exception(
                    scope,
                    "The provided start value is greater than the provided end value.",
                    "IndexSizeError",
                );
                return None;
            }
            let start = raw_start.min(val_len);
            let end = raw_end.min(val_len);
            let repl_len = repl.encode_utf16().count() as u32;
            let old_start = super::html_controls::sel_start_get_eff(scope, this, val_len).unwrap_or(start).min(val_len);
            let old_end = super::html_controls::sel_end_get_eff(scope, this, val_len).unwrap_or(end).min(val_len);
            let old_dir = sel_dir_str(scope, this);
            let new_val = format!(
                "{}{}{}",
                slice_utf16(&str_val, 0, Some(start as usize)),
                repl,
                slice_utf16(&str_val, end as usize, None)
            );
            let new_len = new_val.encode_utf16().count() as u32;
            set_prop_str(scope, this, "value", &new_val);
            let (new_s, new_e, new_d) = match mode.as_str() {
                "select" => (start, start + repl_len, "none"),
                "start" => (start, start, "none"),
                "end" => (start + repl_len, start + repl_len, "none"),
                _ => {
                    // HTML §4.10.5.2.9 step 14.4 ("preserve"):
                    let delta = repl_len as i64 - (end as i64 - start as i64);
                    let ns = if old_start > end {
                        (old_start as i64 + delta).max(0) as u32
                    } else if old_start > start {
                        start
                    } else {
                        old_start
                    };
                    let ne = if old_end > end {
                        (old_end as i64 + delta).max(0) as u32
                    } else if old_end > start {
                        start + repl_len
                    } else {
                        old_end
                    };
                    (ns.min(new_len), ne.min(new_len), old_dir.as_str())
                }
            };
            crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, this, new_s);
            crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, this, new_e);
            crate::webidl::dom::dom_wrap_sel::sel_dir_set(scope, this, new_d);
            super::html_controls::note_explicit_sel_write(scope, this);
            let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
            if (new_s, new_e, new_d) != (old_start, old_end, old_dir.as_str()) {
                queue_select_event(scope, global, this);
                queue_text_control_selectionchange(scope, global, this);
            }
        }
        8 => {
            // select()
            let raw_or_val = super::html_input_sanitize::raw_edit_val(scope, this).or_else(|| {
                get_prop(scope, this, "value")
                    .filter(|v| !v.is_undefined() && !v.is_null())
                    .map(|v| v.to_rust_string_lossy(scope))
            })?;
            let len = raw_or_val.encode_utf16().count() as u32;
            let old_s = super::html_controls::sel_start_get_eff(scope, this, len).unwrap_or(0).min(len);
            let old_e = super::html_controls::sel_end_get_eff(scope, this, len).unwrap_or(0).min(len);
            let old_d = sel_dir_str(scope, this);
            crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, this, 0);
            crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, this, len);
            crate::webidl::dom::dom_wrap_sel::sel_dir_set(scope, this, "none");
            super::html_controls::note_explicit_sel_write(scope, this);
            super::html_selectedcontent::mirror_selection_direct(scope, this, 0, len);
            if (0, len, "none") != (old_s, old_e, old_d.as_str()) {
                queue_select_event(scope, global, this);
                queue_text_control_selectionchange(scope, global, this);
            }
        }
        _ => {}
    }
});

fn sel_dir_str(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> String {
    crate::webidl::dom::dom_wrap_sel::sel_dir_get(scope, this)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "none".to_string())
}

fn queue_select_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if prop_bool(scope, el, "_ditingSelectPending") {
        return;
    }
    set_prop_bool(scope, el, "_ditingSelectPending", true);
    if let Some(cb) = v8::Function::builder_raw(cb_fire_select_event)
        .data(el.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

pub(crate) fn queue_text_control_selectionchange(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if prop_bool(scope, el, "_ditingSelChangePending") {
        return;
    }
    set_prop_bool(scope, el, "_ditingSelChangePending", true);
    if let Some(cb) = v8::Function::builder_raw(cb_fire_text_selchange)
        .data(el.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

webidl_cb!(pub(crate) fn cb_queue_text_selchange(scope, global, args) -> Option<()> {
    let el = as_obj(args.get(0))?;
    queue_text_control_selectionchange(scope, global, el);
});

webidl_cb!(pub(crate) fn cb_fire_text_selchange(scope, global, args) -> Option<()> {
    let el = as_obj(args.data())?;
    set_prop_bool(scope, el, "_ditingSelChangePending", false);
    let in_shadow = crate::webidl::dom::event_hooks::is_in_shadow_tree(scope, el);
    let ev_ctor = crate::webidl::core::v8_util::prop_fn(scope, global, "Event")?;
    let ty = v8_str(scope, "selectionchange");
    let init = v8::Object::new(scope);
    let bub = v8::Boolean::new(scope, !in_shadow);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, init, "bubbles", bub.into());
    set_prop(scope, init, "cancelable", fl.into());
    let ev = ev_ctor.new_instance(scope, &[ty.into(), init.into()])?;
    let mk = crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:markTrusted");
    let ev_v: Local<v8::Value> = match mk {
        Some(m) => m.call(scope, global.into(), &[ev.into()]).unwrap_or(ev.into()),
        None => ev.into(),
    };
    let target = if in_shadow {
        prop_obj(scope, el, "ownerDocument")
            .or_else(|| prop_obj(scope, global, "document"))
            .unwrap_or(el)
    } else {
        el
    };
    let _ = call_method(scope, target, "dispatchEvent", &[ev_v]);
});

webidl_cb!(pub(crate) fn cb_fire_select_event(scope, global, args) -> Option<()> {
    let el = as_obj(args.data())?;
    set_prop_bool(scope, el, "_ditingSelectPending", false);
    let ev_ctor = crate::webidl::core::v8_util::prop_fn(scope, global, "Event")?;
    let ty = v8_str(scope, "select");
    let init = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, init, "bubbles", tr.into());
    set_prop(scope, init, "cancelable", fl.into());
    let ev = ev_ctor.new_instance(scope, &[ty.into(), init.into()])?;
    let mk = crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:markTrusted");
    let ev_v: Local<v8::Value> = match mk {
        Some(m) => m.call(scope, global.into(), &[ev.into()]).unwrap_or(ev.into()),
        None => ev.into(),
    };
    let _ = call_method(scope, el, "dispatchEvent", &[ev_v]);
});

webidl_cb!(pub(crate) fn cb_option_factory(scope, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to construct 'Option': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let doc = prop_obj(scope, global, "document")?;
    let ok = v8_str(scope, "option");
    let opt = call_method(scope, doc, "createElement", &[ok.into()]).and_then(as_obj)?;
    let text = args.get(0);
    if !text.is_undefined() {
        let ts = text.to_string(scope)?;
        if ts.length() > 0 {
            set_prop(scope, opt, "textContent", ts.into());
        }
    }
    let val = args.get(1);
    if !val.is_undefined() {
        let vs = val.to_string(scope)?;
        let vk = v8_str(scope, "value");
        let _ = call_method(scope, opt, "setAttribute", &[vk.into(), vs.into()]);
    }
    let def_sel = args.get(2).boolean_value(scope);
    let sel = args.get(3).boolean_value(scope);
    if def_sel {
        let sk = v8_str(scope, "selected");
        let emp = v8_str(scope, "");
        let _ = call_method(scope, opt, "setAttribute", &[sk.into(), emp.into()]);
    }
    if sel {
        let sk = v8_str(scope, "_initSelected");
        let tr = v8::Boolean::new(scope, true);
        let _ = call_global(scope, global, "__def", &[opt.into(), sk.into(), tr.into()]);
        if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, opt) {
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| d.set_live_checked(nid, true));
        }
    } else if def_sel {
        // HTML §4.10.10: `new Option(text, val, true)` sets `defaultSelected`
        // (`selected=""` attribute) and then sets selectedness to `selected`
        // (default `false`), leaving `opt.selected === false` without setting dirtiness.
        let sk = v8_str(scope, "_initSelected");
        let fl = v8::Boolean::new(scope, false);
        let _ = call_global(scope, global, "__def", &[opt.into(), sk.into(), fl.into()]);
        if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, opt) {
            crate::dom_direct::mutate_dom_and_invalidate(scope, |d| {
                d.set_live_checked(nid, false)
            });
        }
    }
    rv.set(opt.into());
});
