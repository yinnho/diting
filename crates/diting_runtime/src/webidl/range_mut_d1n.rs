//! Split from `selection_d1n.rs`: `StaticRange` ctor + bidi helpers, plus
//! WHATWG DOM §5.5 spec-compliant `Range` mutation methods (`insertNode`,
//! `surroundContents`, `cloneContents`, `extractContents`, `deleteContents`).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{illegal_invocation, req_node_arg, throw_dom_exception, throw_type_error};
use super::domcore_chardata_d2::{replace_character_data_impl, set_character_data_raw};
use super::domcore_node_d2::throw_dom_in_node_realm;
use super::domcore_node_tree_d2::check_pre_insert_valid;
use super::finalize_window::{make_native_fn, RawCb};
use super::range_d1n::{
    common_ancestor, node_type, range_realm_priv, register_live_range_node, rng_kid_list,
    rng_node_index, rng_same,
};
use super::value_families::{call_method, is_instance_of_global};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn range_mut_d1n_external_refs() -> [RawCb; 5] {
    [
        cb_range_insert_node,
        cb_range_surround_contents,
        cb_range_clone_contents,
        cb_range_extract_contents,
        cb_range_delete_contents,
    ]
}

fn check_range_receiver(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    let ok = is_instance_of_global(scope, global, this.into(), "Range")
        && get_prop(scope, this, "_sc").is_some_and(|v| v.is_object());
    if !ok {
        illegal_invocation(scope);
    }
    ok
}

fn throw_dom_in_range_realm(
    scope: &mut v8::PinScope<'_, '_>,
    range: Local<'_, v8::Object>,
    fallback: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) {
    let pk = range_realm_priv(scope);
    if let Some(w) = range
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(ctor) =
            get_prop(scope, w, "DOMException").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let mv = v8_str(scope, msg);
            let nv = v8_str(scope, name);
            if let Some(ex) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
                scope.throw_exception(ex.into());
                return;
            }
        }
    }
    throw_dom_in_node_realm(scope, fallback, msg, name);
}

fn check_pre_insert_in_range_realm(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    range: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    ref_node: Option<Local<'_, v8::Object>>,
    parent_is_elem: bool,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let ok = check_pre_insert_valid(
        tc,
        global,
        parent,
        node,
        ref_node,
        parent_is_elem,
        false,
        "insertNode",
    );
    if ok {
        return true;
    }
    if tc.has_caught() {
        let ex = tc.exception();
        let pk = range_realm_priv(tc);
        if let (Some(ex_v), Some(w)) = (
            ex,
            range
                .get_private(tc, pk)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            if let Ok(eo) = Local::<v8::Object>::try_from(ex_v) {
                let nm = get_prop(tc, eo, "name")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(tc));
                let ms = get_prop(tc, eo, "message")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(tc))
                    .unwrap_or_default();
                if let (Some(n), Some(ctor)) = (
                    nm,
                    get_prop(tc, w, "DOMException")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                ) {
                    tc.reset();
                    let mv = v8_str(tc, &ms);
                    let nv = v8_str(tc, &n);
                    if let Some(rex) = ctor.new_instance(tc, &[mv.into(), nv.into()]) {
                        tc.throw_exception(rex.into());
                        tc.rethrow();
                        return false;
                    }
                }
            }
        }
        tc.rethrow();
    }
    false
}

fn read_bounds<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, u32, Local<'s, v8::Object>, u32)> {
    let sc = get_prop(scope, this, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let ec = get_prop(scope, this, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let so = get_prop(scope, this, "_so")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let eo = get_prop(scope, this, "_eo")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    Some((sc, so, ec, eo))
}

fn set_range_collapsed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    range: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    off: u32,
) {
    let ov = v8::Integer::new_from_unsigned(scope, off);
    set_prop(scope, range, "_sc", node.into());
    set_prop(scope, range, "_so", ov.into());
    set_prop(scope, range, "_ec", node.into());
    set_prop(scope, range, "_eo", ov.into());
    register_live_range_node(scope, global, range, node.into());
}

fn set_range_end_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    range: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    off: u32,
) {
    let ov = v8::Integer::new_from_unsigned(scope, off);
    set_prop(scope, range, "_ec", node.into());
    set_prop(scope, range, "_eo", ov.into());
    register_live_range_node(scope, global, range, node.into());
}

fn slice_cd_js<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
    start: usize,
    end: Option<usize>,
) -> Local<'s, v8::String> {
    let Some(ds) = get_prop(scope, node, "data").and_then(|v| v.to_string(scope)) else {
        return v8_str(scope, "");
    };
    let len = ds.length();
    let mut buf = vec![0u16; len];
    ds.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    let s = start.min(len);
    let e = end.unwrap_or(len).clamp(s, len);
    v8::String::new_from_two_byte(scope, &buf[s..e], v8::NewStringType::Normal)
        .unwrap_or_else(|| v8_str(scope, ""))
}

fn clone_cd_with_slice<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
    start: usize,
    end: Option<usize>,
) -> Option<Local<'s, v8::Object>> {
    let sub = slice_cd_js(scope, node, start, end);
    let fl = v8::Boolean::new(scope, false);
    let cloned = call_method(scope, node, "cloneNode", &[fl.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    set_character_data_raw(scope, global, cloned, sub);
    Some(cloned)
}

fn collect_ancestor_chain<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    mut cur: Local<'s, v8::Object>,
    stop: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut chain = Vec::new();
    for _ in 0..4096 {
        if rng_same(scope, cur.into(), stop.into()) {
            break;
        }
        chain.push(cur);
        let Some(p) =
            get_prop(scope, cur, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        cur = p;
    }
    chain
}

fn node_or_descendant_is_doctype(
    scope: &mut v8::PinScope<'_, '_>,
    root: Local<'_, v8::Object>,
) -> bool {
    let mut stack = vec![root];
    let mut steps = 0usize;
    while let Some(cur) = stack.pop() {
        steps += 1;
        if steps > 16_384 {
            break;
        }
        if node_type(scope, cur) == 10 {
            return true;
        }
        for k in rng_kid_list(scope, cur) {
            stack.push(k);
        }
    }
    false
}

fn is_chardata_nt(nt: i32) -> bool {
    matches!(nt, 3 | 4 | 7 | 8)
}

// ---------------------------------------------------------------------------
// Range.prototype.cloneContents / extractContents (WHATWG DOM §5.5)
// ---------------------------------------------------------------------------

fn range_extract_or_clone<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    range: Local<'_, v8::Object>,
    extract: bool,
) -> Option<Local<'s, v8::Object>> {
    let mth = if extract {
        "extractContents"
    } else {
        "cloneContents"
    };
    let (sc, so, ec, eo) = read_bounds(scope, range)?;
    let doc = get_prop(scope, sc, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            if node_type(scope, sc) == 9 {
                Some(sc)
            } else {
                None
            }
        })
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })?;
    let frag = call_method(scope, doc, "createDocumentFragment", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if rng_same(scope, sc.into(), ec.into()) && so == eo {
        return Some(frag);
    }

    // Same container fast-path.
    if rng_same(scope, sc.into(), ec.into()) {
        let st = node_type(scope, sc);
        if is_chardata_nt(st) {
            if let Some(cl) = clone_cd_with_slice(scope, global, sc, so as usize, Some(eo as usize))
            {
                let _ = call_method(scope, frag, "appendChild", &[cl.into()]);
            }
            if extract {
                let emp = v8_str(scope, "");
                replace_character_data_impl(
                    scope,
                    global,
                    sc,
                    so as usize,
                    eo.saturating_sub(so) as usize,
                    emp,
                );
                set_range_collapsed(scope, global, range, sc, so);
            }
            return Some(frag);
        }
        let kids = rng_kid_list(scope, sc);
        let s_idx = (so as usize).min(kids.len());
        let e_idx = (eo as usize).min(kids.len());
        for &n in &kids[s_idx..e_idx] {
            if node_type(scope, n) == 10 {
                throw_dom_in_range_realm(
                    scope,
                    range,
                    sc,
                    &format!("Failed to execute '{mth}' on 'Range': A DocumentType node cannot be extracted or cloned into a DocumentFragment."),
                    "HierarchyRequestError",
                );
                return None;
            }
        }
        for &n in &kids[s_idx..e_idx] {
            if extract {
                call_method(scope, frag, "appendChild", &[n.into()])?;
            } else {
                let tr = v8::Boolean::new(scope, true);
                if let Some(cl) = call_method(scope, n, "cloneNode", &[tr.into()]) {
                    let _ = call_method(scope, frag, "appendChild", &[cl]);
                }
            }
        }
        if extract {
            set_range_collapsed(scope, global, range, sc, so);
        }
        return Some(frag);
    }

    let common = common_ancestor(scope, sc, ec)?;
    let sc_chain = collect_ancestor_chain(scope, sc, common);
    let ec_chain = collect_ancestor_chain(scope, ec, common);
    let first_partial = sc_chain.last().copied();
    let last_partial = ec_chain.last().copied();

    // Check for any contained DocumentType BEFORE mutating the tree (DOM §5.5).
    let common_kids = rng_kid_list(scope, common);
    let mid_start = match first_partial {
        Some(fp) => common_kids
            .iter()
            .position(|&c| rng_same(scope, c.into(), fp.into()))
            .map(|p| p + 1)
            .unwrap_or(common_kids.len()),
        None => (so as usize).min(common_kids.len()),
    };
    let mid_end = match last_partial {
        Some(lp) => common_kids
            .iter()
            .position(|&c| rng_same(scope, c.into(), lp.into()))
            .unwrap_or(0),
        None => (eo as usize).min(common_kids.len()),
    };
    let middle_kids: Vec<Local<v8::Object>> = if mid_start < mid_end && mid_end <= common_kids.len()
    {
        common_kids[mid_start..mid_end].to_vec()
    } else {
        Vec::new()
    };
    for &ch in &middle_kids {
        if node_or_descendant_is_doctype(scope, ch) {
            throw_dom_in_range_realm(
                scope,
                range,
                sc,
                &format!("Failed to execute '{mth}' on 'Range': A DocumentType node cannot be extracted or cloned into a DocumentFragment."),
                "HierarchyRequestError",
            );
            return None;
        }
    }

    // Compute collapse point BEFORE mutating the DOM tree.
    let (collapse_node, collapse_off) = if let Some(fp) = first_partial {
        (common, rng_node_index(scope, global, fp) + 1)
    } else {
        (sc, so)
    };

    let move_or_clone = |sc_in: &mut v8::PinScope<'s, '_>,
                         dst: Local<'_, v8::Object>,
                         ch: Local<'_, v8::Object>|
     -> bool {
        if extract {
            call_method(sc_in, dst, "appendChild", &[ch.into()]).is_some()
        } else {
            let tr = v8::Boolean::new(sc_in, true);
            if let Some(cl) = call_method(sc_in, ch, "cloneNode", &[tr.into()]) {
                call_method(sc_in, dst, "appendChild", &[cl]).is_some()
            } else {
                false
            }
        }
    };

    // 1. Left partially-contained subtree (sc up to first_partial).
    if !sc_chain.is_empty() {
        let st = node_type(scope, sc);
        let mut cur_opt: Option<Local<v8::Object>> = if is_chardata_nt(st) {
            let cl = clone_cd_with_slice(scope, global, sc, so as usize, None);
            if extract {
                let emp = v8_str(scope, "");
                replace_character_data_impl(scope, global, sc, so as usize, usize::MAX, emp);
            }
            cl
        } else {
            let fl = v8::Boolean::new(scope, false);
            let cloned = call_method(scope, sc, "cloneNode", &[fl.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if let Some(cl) = cloned {
                let kids = rng_kid_list(scope, sc);
                let s_i = (so as usize).min(kids.len());
                for &k in &kids[s_i..] {
                    if !move_or_clone(scope, cl, k) {
                        return None;
                    }
                }
            }
            cloned
        };
        for idx in 1..sc_chain.len() {
            let prev = sc_chain[idx - 1];
            let anc = sc_chain[idx];
            let fl = v8::Boolean::new(scope, false);
            if let Some(anc_cl) = call_method(scope, anc, "cloneNode", &[fl.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(c) = cur_opt {
                    let _ = call_method(scope, anc_cl, "appendChild", &[c.into()]);
                }
                let kids = rng_kid_list(scope, anc);
                if let Some(pos) = kids
                    .iter()
                    .position(|&k| rng_same(scope, k.into(), prev.into()))
                {
                    for &k in &kids[(pos + 1)..] {
                        if !move_or_clone(scope, anc_cl, k) {
                            return None;
                        }
                    }
                }
                cur_opt = Some(anc_cl);
            }
        }
        if let Some(c) = cur_opt {
            let _ = call_method(scope, frag, "appendChild", &[c.into()]);
        }
    }

    // 2. Fully-contained middle children of common ancestor.
    for ch in middle_kids {
        if !move_or_clone(scope, frag, ch) {
            return None;
        }
    }

    // 3. Right partially-contained subtree (ec up to last_partial).
    if !ec_chain.is_empty() {
        let et = node_type(scope, ec);
        let mut cur_opt: Option<Local<v8::Object>> = if is_chardata_nt(et) {
            let cl = clone_cd_with_slice(scope, global, ec, 0, Some(eo as usize));
            if extract {
                let emp = v8_str(scope, "");
                replace_character_data_impl(scope, global, ec, 0, eo as usize, emp);
            }
            cl
        } else {
            let fl = v8::Boolean::new(scope, false);
            let cloned = call_method(scope, ec, "cloneNode", &[fl.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if let Some(cl) = cloned {
                let kids = rng_kid_list(scope, ec);
                let e_i = (eo as usize).min(kids.len());
                for &k in &kids[..e_i] {
                    if !move_or_clone(scope, cl, k) {
                        return None;
                    }
                }
            }
            cloned
        };
        for idx in 1..ec_chain.len() {
            let prev = ec_chain[idx - 1];
            let anc = ec_chain[idx];
            let fl = v8::Boolean::new(scope, false);
            if let Some(anc_cl) = call_method(scope, anc, "cloneNode", &[fl.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let kids = rng_kid_list(scope, anc);
                if let Some(pos) = kids
                    .iter()
                    .position(|&k| rng_same(scope, k.into(), prev.into()))
                {
                    for &k in &kids[..pos] {
                        if !move_or_clone(scope, anc_cl, k) {
                            return None;
                        }
                    }
                }
                if let Some(c) = cur_opt {
                    let _ = call_method(scope, anc_cl, "appendChild", &[c.into()]);
                }
                cur_opt = Some(anc_cl);
            }
        }
        if let Some(c) = cur_opt {
            let _ = call_method(scope, frag, "appendChild", &[c.into()]);
        }
    }

    if extract {
        set_range_collapsed(scope, global, range, collapse_node, collapse_off);
    }
    Some(frag)
}

// ---------------------------------------------------------------------------
// Range.prototype.deleteContents (WHATWG DOM §5.5 — never clones, allows DOCTYPE)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_range_delete_contents(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !check_range_receiver(scope, global, this) {
        return;
    }
    let Some((sc, so, ec, eo)) = read_bounds(scope, this) else {
        return;
    };
    if rng_same(scope, sc.into(), ec.into()) && so == eo {
        return;
    }
    if rng_same(scope, sc.into(), ec.into()) {
        if is_chardata_nt(node_type(scope, sc)) {
            let emp = v8_str(scope, "");
            replace_character_data_impl(
                scope,
                global,
                sc,
                so as usize,
                eo.saturating_sub(so) as usize,
                emp,
            );
        } else {
            let kids = rng_kid_list(scope, sc);
            let s_idx = (so as usize).min(kids.len());
            let e_idx = (eo as usize).min(kids.len());
            for &ch in &kids[s_idx..e_idx] {
                let _ = call_method(scope, sc, "removeChild", &[ch.into()]);
            }
        }
        set_range_collapsed(scope, global, this, sc, so);
        return;
    }
    let Some(common) = common_ancestor(scope, sc, ec) else {
        return;
    };
    let sc_chain = collect_ancestor_chain(scope, sc, common);
    let ec_chain = collect_ancestor_chain(scope, ec, common);
    let first_partial = sc_chain.last().copied();
    let last_partial = ec_chain.last().copied();
    let (collapse_node, collapse_off) = if let Some(fp) = first_partial {
        (common, rng_node_index(scope, global, fp) + 1)
    } else {
        (sc, so)
    };

    let mut to_remove: Vec<(Local<v8::Object>, Local<v8::Object>)> = Vec::new();
    // Collect left side children to remove.
    if !sc_chain.is_empty() {
        if !is_chardata_nt(node_type(scope, sc)) {
            let kids = rng_kid_list(scope, sc);
            let s_i = (so as usize).min(kids.len());
            for &k in &kids[s_i..] {
                to_remove.push((sc, k));
            }
        }
        for idx in 1..sc_chain.len() {
            let prev = sc_chain[idx - 1];
            let anc = sc_chain[idx];
            let kids = rng_kid_list(scope, anc);
            if let Some(pos) = kids
                .iter()
                .position(|&k| rng_same(scope, k.into(), prev.into()))
            {
                for &k in &kids[(pos + 1)..] {
                    to_remove.push((anc, k));
                }
            }
        }
    }
    // Collect middle children of common ancestor.
    let common_kids = rng_kid_list(scope, common);
    let mid_start = match first_partial {
        Some(fp) => common_kids
            .iter()
            .position(|&c| rng_same(scope, c.into(), fp.into()))
            .map(|p| p + 1)
            .unwrap_or(common_kids.len()),
        None => (so as usize).min(common_kids.len()),
    };
    let mid_end = match last_partial {
        Some(lp) => common_kids
            .iter()
            .position(|&c| rng_same(scope, c.into(), lp.into()))
            .unwrap_or(0),
        None => (eo as usize).min(common_kids.len()),
    };
    if mid_start < mid_end && mid_end <= common_kids.len() {
        for &k in &common_kids[mid_start..mid_end] {
            to_remove.push((common, k));
        }
    }
    // Collect right side children to remove.
    if !ec_chain.is_empty() {
        for idx in (1..ec_chain.len()).rev() {
            let prev = ec_chain[idx - 1];
            let anc = ec_chain[idx];
            let kids = rng_kid_list(scope, anc);
            if let Some(pos) = kids
                .iter()
                .position(|&k| rng_same(scope, k.into(), prev.into()))
            {
                for &k in &kids[..pos] {
                    to_remove.push((anc, k));
                }
            }
        }
        if !is_chardata_nt(node_type(scope, ec)) {
            let kids = rng_kid_list(scope, ec);
            let e_i = (eo as usize).min(kids.len());
            for &k in &kids[..e_i] {
                to_remove.push((ec, k));
            }
        }
    }

    // Mutate start/end CharacterData and remove collected child nodes.
    if !sc_chain.is_empty() && is_chardata_nt(node_type(scope, sc)) {
        let emp = v8_str(scope, "");
        replace_character_data_impl(scope, global, sc, so as usize, usize::MAX, emp);
    }
    for (p, ch) in to_remove {
        let _ = call_method(scope, p, "removeChild", &[ch.into()]);
    }
    if !ec_chain.is_empty() && is_chardata_nt(node_type(scope, ec)) {
        let emp = v8_str(scope, "");
        replace_character_data_impl(scope, global, ec, 0, eo as usize, emp);
    }
    set_range_collapsed(scope, global, this, collapse_node, collapse_off);
}

unsafe extern "C" fn cb_range_clone_contents(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !check_range_receiver(scope, global, this) {
        return;
    }
    if let Some(frag) = range_extract_or_clone(scope, global, this, false) {
        rv.set(frag.into());
    }
}

unsafe extern "C" fn cb_range_extract_contents(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !check_range_receiver(scope, global, this) {
        return;
    }
    if let Some(frag) = range_extract_or_clone(scope, global, this, true) {
        rv.set(frag.into());
    }
}

// ---------------------------------------------------------------------------
// Range.prototype.insertNode (WHATWG DOM §5.5)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_range_insert_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Range", "insertNode") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !check_range_receiver(scope, global, this) {
        return;
    }
    let Some(node) = req_node_arg(
        scope,
        global,
        &args,
        "Failed to execute 'insertNode' on 'Range'",
    ) else {
        return;
    };
    let Some((sc, so, _ec, _eo)) = read_bounds(scope, this) else {
        return;
    };
    let sc_nt = node_type(scope, sc);
    let sc_parent_opt =
        get_prop(scope, sc, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    // Step 1: ProcessingInstruction, Comment, detached Text/CDATASection, or node === sc.
    if sc_nt == 7
        || sc_nt == 8
        || ((sc_nt == 3 || sc_nt == 4) && sc_parent_opt.is_none())
        || rng_same(scope, sc.into(), node.into())
    {
        throw_dom_in_range_realm(
            scope,
            this,
            sc,
            "Failed to execute 'insertNode' on 'Range': The node cannot be inserted at the specified point in the hierarchy.",
            "HierarchyRequestError",
        );
        return;
    }
    // Steps 2-5: Determine referenceNode and parent.
    let is_text_sc = sc_nt == 3 || sc_nt == 4;
    let mut ref_node: Option<Local<v8::Object>> = if is_text_sc {
        Some(sc)
    } else {
        get_prop(scope, sc, "childNodes")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|cn| cn.get_index(scope, so))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let parent = if let Some(rn) = ref_node {
        get_prop(scope, rn, "parentNode")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap_or(sc)
    } else {
        sc
    };
    let parent_nt = node_type(scope, parent);
    if !matches!(parent_nt, 1 | 9 | 11) {
        throw_dom_in_range_realm(
            scope,
            this,
            sc,
            "Failed to execute 'insertNode' on 'Range': This node type does not support children.",
            "HierarchyRequestError",
        );
        return;
    }
    // Step 6: Ensure pre-insertion validity BEFORE splitting text!
    if !check_pre_insert_in_range_realm(scope, global, this, parent, node, ref_node, parent_nt == 1)
    {
        return;
    }
    // Step 7: Split Text startContainer.
    if is_text_sc {
        let so_v = v8::Integer::new_from_unsigned(scope, so);
        let Some(split_v) = call_method(scope, sc, "splitText", &[so_v.into()]) else {
            return;
        };
        ref_node = Local::<v8::Object>::try_from(split_v).ok();
    }
    // Step 8: If node === referenceNode, advance referenceNode to nextSibling.
    if ref_node.is_some_and(|rn| rng_same(scope, node.into(), rn.into())) {
        ref_node = get_prop(scope, node, "nextSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    // Step 9: Remove node from its current parent (if any) before measuring newOffset.
    if let Some(old_p) =
        get_prop(scope, node, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if call_method(scope, old_p, "removeChild", &[node.into()]).is_none() {
            return;
        }
    }
    // Steps 10-11: Compute newOffset.
    let base_off = match ref_node {
        Some(rn) => rng_node_index(scope, global, rn),
        None => rng_kid_list(scope, parent).len() as u32,
    };
    let node_nt = node_type(scope, node);
    let added_len = if node_nt == 11 {
        rng_kid_list(scope, node).len() as u32
    } else {
        1
    };
    let new_offset = base_off.saturating_add(added_len);
    // Step 12: Pre-insert node into parent before referenceNode.
    let ref_v: Local<v8::Value> = ref_node
        .map(|o| o.into())
        .unwrap_or_else(|| v8::null(scope).into());
    if call_method(scope, parent, "insertBefore", &[node.into(), ref_v]).is_none() {
        return;
    }
    // Step 13: If range is collapsed, set range's end to (parent, newOffset).
    if let Some((cur_sc, cur_so, cur_ec, cur_eo)) = read_bounds(scope, this) {
        if rng_same(scope, cur_sc.into(), cur_ec.into()) && cur_so == cur_eo {
            set_range_end_raw(scope, global, this, parent, new_offset);
        }
    }
}

// ---------------------------------------------------------------------------
// Range.prototype.surroundContents (WHATWG DOM §5.5)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_range_surround_contents(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Range",
        "surroundContents",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !check_range_receiver(scope, global, this) {
        return;
    }
    let Some(new_parent) = req_node_arg(
        scope,
        global,
        &args,
        "Failed to execute 'surroundContents' on 'Range'",
    ) else {
        return;
    };
    let Some((sc, _so, ec, _eo)) = read_bounds(scope, this) else {
        return;
    };
    // Step 1: Reject any partially-contained non-Text node with InvalidStateError.
    if !rng_same(scope, sc.into(), ec.into()) {
        if let Some(common) = common_ancestor(scope, sc, ec) {
            let sc_chain = collect_ancestor_chain(scope, sc, common);
            let ec_chain = collect_ancestor_chain(scope, ec, common);
            for n in sc_chain.into_iter().chain(ec_chain) {
                let nt = node_type(scope, n);
                if nt != 3 && nt != 4 {
                    throw_dom_in_range_realm(
                        scope,
                        this,
                        sc,
                        "Failed to execute 'surroundContents' on 'Range': The Range has partially selected a non-Text node.",
                        "InvalidStateError",
                    );
                    return;
                }
            }
        }
    }
    // Step 2: Reject Document, DocumentType, DocumentFragment (including ShadowRoot).
    let np_nt = node_type(scope, new_parent);
    if matches!(np_nt, 9..=11) {
        throw_dom_in_range_realm(
            scope,
            this,
            sc,
            "Failed to execute 'surroundContents' on 'Range': The node provided is of a type that cannot surround contents.",
            "InvalidNodeTypeError",
        );
        return;
    }
    // Step 3: Extract contents.
    let Some(frag) = range_extract_or_clone(scope, global, this, true) else {
        return;
    };
    // Step 4: Remove all children of newParent.
    for ch in rng_kid_list(scope, new_parent) {
        let _ = call_method(scope, new_parent, "removeChild", &[ch.into()]);
    }
    // Step 5: Insert newParent into range.
    if call_method(scope, this, "insertNode", &[new_parent.into()]).is_none() {
        return;
    }
    // Step 6: Append extracted fragment into newParent.
    if call_method(scope, new_parent, "appendChild", &[frag.into()]).is_none() {
        return;
    }
    // Step 7: Select newParent in range.
    let _ = call_method(scope, this, "selectNode", &[new_parent.into()]);
}

pub(crate) fn install_range_mutations(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(rp) = get_prop(scope, global, "Range")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    for (name, len, cb) in [
        ("insertNode", 1, cb_range_insert_node as RawCb),
        ("surroundContents", 1, cb_range_surround_contents as RawCb),
        ("cloneContents", 0, cb_range_clone_contents as RawCb),
        ("extractContents", 0, cb_range_extract_contents as RawCb),
        ("deleteContents", 0, cb_range_delete_contents as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, None) {
            let k: Local<Name> = v8_str(scope, name).into();
            let _ = rp.define_own_property(scope, k, f.into(), PropertyAttribute::NONE);
            if len > 0 {
                super::finalize_ladders::mark_self_arity(scope, f, "Range", name, len as u8, false);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// StaticRange ctor & bidi helpers (moved out of selection_d1n.rs)
// ---------------------------------------------------------------------------

fn read_static_range_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    init: Option<Local<'_, v8::Object>>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let v = init
        .and_then(|io| get_prop(scope, io, name))
        .unwrap_or_else(|| v8::undefined(scope).into());
    if v.is_undefined() {
        let msg = format!(
            "Failed to construct 'StaticRange': Failed to read the '{name}' property from 'StaticRangeInit': Required member is undefined."
        );
        throw_type_error(scope, &msg);
        return None;
    }
    if !is_instance_of_global(scope, global, v, "Node") {
        let msg = format!(
            "Failed to construct 'StaticRange': Failed to read the '{name}' property from 'StaticRangeInit': Failed to convert value to 'Node'."
        );
        throw_type_error(scope, &msg);
        return None;
    }
    Local::<v8::Object>::try_from(v).ok()
}

pub(super) unsafe extern "C" fn cb_static_range_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'StaticRange': 1 argument required, but only 0 present.",
        );
        return;
    }
    let init = Local::<v8::Object>::try_from(args.get(0)).ok();
    // Chrome 145 dict ladder: endContainer BEFORE startContainer.
    let Some(ec) = read_static_range_node(scope, global, init, "endContainer") else {
        return;
    };
    let Some(sc) = read_static_range_node(scope, global, init, "startContainer") else {
        return;
    };
    let et = node_type(scope, ec);
    let st = node_type(scope, sc);
    if et == 10 || et == 2 || st == 10 || st == 2 {
        throw_dom_exception(
            scope,
            "Failed to construct 'StaticRange': Neither startContainer nor endContainer can be a DocumentType or Attribute node.",
            "InvalidNodeTypeError",
        );
        return;
    }
    let pre = "Failed to construct 'StaticRange'";
    let read_req_offset = |sc: &mut v8::PinScope<'_, '_>, name: &str| -> Option<u32> {
        let v = init
            .and_then(|io| get_prop(sc, io, name))
            .unwrap_or_else(|| v8::undefined(sc).into());
        if v.is_undefined() {
            throw_type_error(
                sc,
                &format!(
                    "{pre}: Failed to read the '{name}' property from 'StaticRangeInit': Required member is undefined."
                ),
            );
            return None;
        }
        super::convert::unsigned_long(sc, v, pre).map(|n| n as u32)
    };
    let Some(so) = read_req_offset(scope, "startOffset") else {
        return;
    };
    let Some(eo) = read_req_offset(scope, "endOffset") else {
        return;
    };
    let this = args.this();
    let so_v = v8::Integer::new_from_unsigned(scope, so);
    let eo_v = v8::Integer::new_from_unsigned(scope, eo);
    set_prop(scope, this, "_sc", sc.into());
    set_prop(scope, this, "_so", so_v.into());
    set_prop(scope, this, "_ec", ec.into());
    set_prop(scope, this, "_eo", eo_v.into());
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    rv.set(this.into());
}

fn is_rtl_codeunit(u: u16) -> bool {
    matches!(u, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

fn is_ltr_codeunit(u: u16) -> bool {
    matches!(
        u,
        0x0041..=0x005A
            | 0x0061..=0x007A
            | 0x00C0..=0x02AF
            | 0x0370..=0x058F
            | 0x0900..=0x1FFF
            | 0x2C00..=0xD7FF
    )
}

pub(super) fn paragraph_is_rtl(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    units: &[u16],
) -> bool {
    let mut cur = Some(node);
    for _ in 0..64 {
        let Some(c) = cur else {
            break;
        };
        if node_type(scope, c) == 1 {
            if let Some(d) = get_prop(scope, c, "dir")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            {
                match d.as_str() {
                    "rtl" => return true,
                    "ltr" => return false,
                    "auto" => {
                        for &u in units {
                            if is_rtl_codeunit(u) {
                                return true;
                            }
                            if is_ltr_codeunit(u) {
                                return false;
                            }
                        }
                        return false;
                    }
                    _ => {}
                }
            }
        }
        cur = get_prop(scope, c, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    false
}

/// Visual character step (`go_right = true` for `"right"`, `false` for `"left"`)
/// within a single UTF-16 text buffer using simplified UAX #9 run reordering.
/// Returns `(new_logical_offset, new_visual_slot_k)` so consecutive visual steps
/// resolve ambiguous bidi run boundaries accurately.
pub(super) fn bidi_visual_char_step(
    units: &[u16],
    cur_off: u32,
    go_right: bool,
    base_rtl: bool,
    prev_vis_k: Option<usize>,
) -> Option<(u32, usize)> {
    let n = units.len();
    if n == 0 {
        return None;
    }
    let has_rtl = units.iter().any(|&u| is_rtl_codeunit(u));
    if !has_rtl {
        return if go_right {
            (cur_off < n as u32).then_some((cur_off + 1, (cur_off + 1) as usize))
        } else {
            (cur_off > 0).then_some((cur_off - 1, (cur_off - 1) as usize))
        };
    }
    let mut char_rtl = vec![base_rtl; n];
    let strong: Vec<Option<bool>> = units
        .iter()
        .map(|&u| {
            if is_rtl_codeunit(u) {
                Some(true)
            } else if is_ltr_codeunit(u) {
                Some(false)
            } else {
                None
            }
        })
        .collect();
    for i in 0..n {
        if let Some(r) = strong[i] {
            char_rtl[i] = r;
        } else {
            let prev = (0..i).rev().find_map(|j| strong[j]);
            let next = ((i + 1)..n).find_map(|j| strong[j]);
            char_rtl[i] = match (prev, next) {
                (Some(p), Some(nx)) if p == nx => p,
                _ => base_rtl,
            };
        }
    }
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    let mut i = 0;
    while i < n {
        let r = char_rtl[i];
        let s = i;
        while i < n && char_rtl[i] == r {
            i += 1;
        }
        runs.push((s, i, r));
    }
    if base_rtl {
        runs.reverse();
    }
    let mut vis: Vec<(u32, u32)> = Vec::with_capacity(n);
    for (s, e, is_rtl) in runs {
        if is_rtl {
            for idx in (s..e).rev() {
                vis.push(((idx + 1) as u32, idx as u32));
            }
        } else {
            for idx in s..e {
                vis.push((idx as u32, (idx + 1) as u32));
            }
        }
    }
    let mut pos: Option<usize> = prev_vis_k.filter(|&k| k <= n);
    if pos.is_none() {
        for k in 0..=n {
            let left_match = k > 0 && vis[k - 1].1 == cur_off;
            let right_match = k < n && vis[k].0 == cur_off;
            if left_match && right_match {
                pos = Some(k);
                break;
            }
        }
    }
    if pos.is_none() {
        for k in 0..=n {
            if (go_right && k < n && vis[k].0 == cur_off)
                || (!go_right && k > 0 && vis[k - 1].1 == cur_off)
            {
                pos = Some(k);
                break;
            }
        }
    }
    if pos.is_none() {
        for k in 0..=n {
            if (k > 0 && vis[k - 1].1 == cur_off) || (k < n && vis[k].0 == cur_off) {
                pos = Some(k);
                break;
            }
        }
    }
    let k = pos?;
    if go_right {
        (k < n).then(|| (vis[k].1, k + 1))
    } else {
        (k > 0).then(|| (vis[k - 1].0, k - 1))
    }
}
