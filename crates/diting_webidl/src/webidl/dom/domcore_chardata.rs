//! Native `Node` tail methods (`getRootNode`, `normalize`, `isEqualNode`,
//! `isSameNode`, `lookupNamespaceURI`, `lookupPrefix`, `isDefaultNamespace`),
//! `CharacterData`, `Text`, `Comment`, `CDATASection`, `ProcessingInstruction`,
//! and `_isValidPITarget`.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::webidl_cb;
use v8::Local;

use super::dom_shims_core::install_hidden_val;
use super::dom_wrap_sel::wrap_nid_fast;
use super::domcore_node::{cb_dom_nid_ctor, nid_i32, v8_text_str, wrap_node};
use super::domcore_node_ns::{
    cb_node_is_default_ns, cb_node_is_equal_node, cb_node_is_same_node, cb_node_lookup_ns_uri,
    cb_node_lookup_prefix,
};
use crate::webidl::core::bootstrap::bump_mutation_epoch;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, make_native_fn_fast};
use std::sync::atomic::{AtomicBool, Ordering};

static ANY_CD_U16_SURROGATE_EVER: AtomicBool = AtomicBool::new(false);

#[inline(always)]
pub(crate) fn any_cd_u16_surrogate_ever() -> bool {
    ANY_CD_U16_SURROGATE_EVER.load(Ordering::Relaxed)
}
use crate::webidl::html::htmlelem_core::{build_elem_sub_ctor, push_hide_list};
use crate::webidl::svg::svg_values::{svg_dacc, svg_dmth, svg_throw_dom, svg_throw_type};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_pi_ctor, cb_node_get_root_node, cb_node_normalize, cb_node_is_equal_node,
    cb_node_is_same_node, cb_node_lookup_ns_uri, cb_node_lookup_prefix, cb_node_is_default_ns,
    cb_cd_data_get, cb_cd_data_set, cb_cd_length_get, cb_cd_substring_data, cb_cd_append_data,
    cb_cd_insert_data, cb_cd_delete_data, cb_cd_replace_data, cb_const_str_get,
    cb_text_split_text, cb_leaf_clone_node, cb_cdata_pi_val_get,
    cb_cdata_pi_val_set, cb_pi_target_get, cb_is_valid_pi_target,
);

webidl_cb!(fn cb_pi_ctor(scope, args) {
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Failed to construct 'ProcessingInstruction': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    svg_throw_type(
        scope,
        "Failed to construct 'ProcessingInstruction': Illegal constructor",
    );
});

webidl_cb!(fn cb_node_get_root_node(scope, args, mut rv) {
    let composed = Local::<v8::Object>::try_from(args.get(0))
        .ok()
        .and_then(|o| get_prop(scope, o, "composed"))
        .is_some_and(|v| v.boolean_value(scope));
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if let Some(nid) = nid_i32(scope, this) {
        let rn = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            if composed {
                h.shadow_including_root(nid)
            } else {
                h.tree_scope_root(nid)
            }
        })
        .unwrap_or(-1);
        if rn >= 0 {
            let nv = v8::Integer::new(scope, rn);
            let w = wrap_node(scope, global, nv.into());
            if w.boolean_value(scope) {
                // Inside a child `<iframe>`, `_root` (`<html>`) is detached in
                // the shared DOM arena with `_isIframeDocRoot = true` and
                // `_ownerDoc = _IframeDocument`. Return `_ownerDoc` as the
                // document root so `el.getRootNode() === document` is true.
                if let Ok(w_obj) = Local::<v8::Object>::try_from(w)
                    && get_prop(scope, w_obj, "_isIframeDocRoot")
                        .is_some_and(|v| v.boolean_value(scope))
                        && let Some(od) = get_prop(scope, w_obj, "_ownerDoc")
                            .filter(|v| !v.is_null_or_undefined())
                        {
                            rv.set(od);
                            return;
                        }
                rv.set(w);
                return;
            }
        }
    }
    rv.set(this.into());
});

webidl_cb!(fn cb_node_normalize(scope, args) {
    let this = args.this();
    const MAX_NORMALIZE_STEPS: usize = 262_144;
    let mut child_opt =
        get_prop(scope, this, "firstChild").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let mut steps = 0usize;
    while let Some(child) = child_opt {
        if steps >= MAX_NORMALIZE_STEPS
            || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
        {
            break;
        }
        steps += 1;
        let next = get_prop(scope, child, "nextSibling")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|n| !n.strict_equals(child.into()));
        let ct = get_prop(scope, child, "nodeType")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if ct == 3 {
            let cur_data = get_prop(scope, child, "data")
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if cur_data.is_empty() {
                let _ = call_method(scope, this, "removeChild", &[child.into()]);
                child_opt = next;
                continue;
            }
            let mut sibs: Vec<(Local<v8::Object>, Local<v8::String>)> = Vec::new();
            let mut sib_opt = next;
            while let Some(sib) = sib_opt {
                if steps >= MAX_NORMALIZE_STEPS
                    || sib.strict_equals(child.into())
                    || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
                {
                    sib_opt = None;
                    break;
                }
                steps += 1;
                if get_prop(scope, sib, "nodeType").and_then(|v| v.int32_value(scope)) != Some(3) {
                    break;
                }
                let after = get_prop(scope, sib, "nextSibling")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .filter(|n| !n.strict_equals(sib.into()) && !n.strict_equals(child.into()));
                let sdata = get_prop(scope, sib, "data")
                    .and_then(|v| v.to_string(scope))
                    .unwrap_or_else(|| v8_str(scope, ""));
                sibs.push((sib, sdata));
                sib_opt = after;
            }
            if !sibs.is_empty() {
                let global = scope.get_current_context().global(scope);
                let mut cur_len = get_prop(scope, child, "data")
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.length() as u32)
                    .unwrap_or(0);
                for (sib, sv) in sibs {
                    let slen = sv.length() as u32;
                    if slen > 0 {
                        replace_character_data_impl(scope, global, child, cur_len as usize, 0, sv);
                        let sib_idx = super::range::rng_node_index(scope, global, sib);
                        super::selection_text::adjust_ranges_for_normalize_merge(
                            scope, global, this, child, sib, sib_idx, cur_len,
                        );
                        cur_len = cur_len.saturating_add(slen);
                    }
                    let _ = call_method(scope, this, "removeChild", &[sib.into()]);
                }
            }
            child_opt = sib_opt;
            continue;
        } else if ct == 1 || ct == 11 {
            let _ = call_method(scope, child, "normalize", &[]);
        }
        child_opt = next;
    }
});

// ---------- CharacterData / Text / Comment / CDATASection / PI --------------

fn cd_u16_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(scope, b"diting#cd-u16", v8::NewStringType::Internalized)
        .unwrap();
    v8::Private::for_api(scope, Some(k))
}

fn has_unpaired_surrogate(u16s: &[u16]) -> bool {
    let mut i = 0;
    while i < u16s.len() {
        let u = u16s[i];
        if (0xD800..=0xDBFF).contains(&u) {
            if i + 1 < u16s.len() && (0xDC00..=0xDFFF).contains(&u16s[i + 1]) {
                i += 2;
                continue;
            }
            return true;
        }
        if (0xDC00..=0xDFFF).contains(&u) {
            return true;
        }
        i += 1;
    }
    false
}

pub(crate) fn sync_cd_u16_slot(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    sv: Local<'_, v8::String>,
) {
    let pk = cd_u16_key(scope);
    let len = sv.length();
    if len > 0 {
        let mut buf = vec![0u16; len];
        sv.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
        if has_unpaired_surrogate(&buf) {
            ANY_CD_U16_SURROGATE_EVER.store(true, Ordering::Relaxed);
            let _ = this.set_private(scope, pk, sv.into());
            return;
        }
    }
    let _ = this.delete_private(scope, pk);
}

fn read_cd_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::String> {
    let pk = cd_u16_key(scope);
    if let Some(v) = this.get_private(scope, pk)
        && let Ok(s) = Local::<v8::String>::try_from(v)
    {
        return s;
    }
    if let Some(nid) = nid_i32(scope, this).filter(|&n| n >= 0)
        && let Some(s) = crate::dom_direct::with_dom_tree(scope, |h| h.text_content(nid))
    {
        return v8_text_str(scope, &s);
    }
    v8::String::empty(scope)
}

fn utf16_slice_js<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    u16s: &[u16],
    start: usize,
    end: usize,
) -> Local<'s, v8::String> {
    let s = start.min(u16s.len());
    let e = end.clamp(s, u16s.len());
    v8::String::new_from_two_byte(scope, &u16s[s..e], v8::NewStringType::Normal)
        .unwrap_or_else(|| v8_str(scope, ""))
}

webidl_cb!(fn cb_cd_data_get(scope, args, mut rv) {
    let pk = cd_u16_key(scope);
    if let Some(v) = args.this().get_private(scope, pk)
        && v.is_string() {
            rv.set(v);
            return;
        }
    super::domcore_node::hotpath::node_text_content_get_impl_lazy(scope, args.this(), None, &mut rv);
});

pub(crate) fn set_character_data_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    sv: Local<'_, v8::String>,
) {
    bump_mutation_epoch(scope, global);
    sync_cd_u16_slot(scope, this, sv);
    if let Some(nid_i) = nid_i32(scope, this) {
        let s = sv.to_rust_string_lossy(scope);
        if crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.set_text_content(dom, h, nid_i, &s)
        })
        .unwrap_or(false)
        {
            let _ = call_global(scope, global, "__moArm", &[]);
        }
        if crate::webidl::core::v8_util::prop_i32(scope, this, "nodeType") == Some(3)
            && let Some(parent) =
                get_prop(scope, this, "parentNode").and_then(crate::webidl::core::v8_util::as_obj)
            && super::domcore_node::is_script_elem_fast(scope, global, parent)
        {
            super::domcore_node::notify_element_children_changed(scope, global, parent);
        }
    }
}

pub(crate) fn replace_character_data_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    offset: usize,
    count: usize,
    ins: Local<'_, v8::String>,
) {
    bump_mutation_epoch(scope, global);
    let nid_i = nid_i32(scope, this);
    let ds = read_cd_string(scope, this);
    let old_len = ds.length();
    let off = offset.min(old_len);
    let actual_count = count.min(old_len - off);
    let ins_len = ins.length();
    let next_js = if off == 0 && actual_count == old_len {
        ins
    } else {
        let mut buf = vec![0u16; old_len];
        ds.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
        let mut out = Vec::with_capacity(old_len - actual_count + ins_len);
        out.extend_from_slice(&buf[..off]);
        if ins_len > 0 {
            let start = out.len();
            out.resize(start + ins_len, 0u16);
            ins.write_v2(scope, 0, &mut out[start..], v8::WriteFlags::empty());
        }
        out.extend_from_slice(&buf[off + actual_count..]);
        v8::String::new_from_two_byte(scope, &out, v8::NewStringType::Normal)
            .unwrap_or_else(|| v8_str(scope, ""))
    };
    sync_cd_u16_slot(scope, this, next_js);
    if let Some(id) = nid_i {
        let next_s = next_js.to_rust_string_lossy(scope);
        if crate::dom_core::with_dom_core_tree_host(scope, |c, dom, h| {
            c.set_text_content(dom, h, id, &next_s)
        })
        .unwrap_or(false)
        {
            let _ = call_global(scope, global, "__moArm", &[]);
        }
        super::range::adjust_ranges_for_replace_data(
            scope,
            global,
            id,
            off as u32,
            actual_count as u32,
            ins_len as u32,
        );
        if crate::webidl::core::v8_util::prop_i32(scope, this, "nodeType") == Some(3)
            && let Some(parent) =
                get_prop(scope, this, "parentNode").and_then(crate::webidl::core::v8_util::as_obj)
            && super::domcore_node::is_script_elem_fast(scope, global, parent)
        {
            super::domcore_node::notify_element_children_changed(scope, global, parent);
        }
    }
}

pub(crate) fn replace_character_data_all(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    sv: Local<'_, v8::String>,
) {
    replace_character_data_impl(scope, global, this, 0, usize::MAX, sv);
}

pub(crate) fn cd_data_set_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> Option<()> {
    let sv = if val.is_null() {
        v8_str(scope, "")
    } else {
        val.to_string(scope)?
    };
    replace_character_data_all(scope, global, this, sv);
    Some(())
}

webidl_cb!(fn cb_cd_data_set(scope, global, args) -> Option<()> {
    cd_data_set_impl(scope, global, args.this(), args.get(0))?;
});

webidl_cb!(fn cb_cd_length_get(scope, args, mut rv) {
    let len = get_prop(scope, args.this(), "data")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.length() as u32)
        .unwrap_or(0);
    rv.set_uint32(len);
});

fn to_uint32_clamped(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> Option<usize> {
    v.uint32_value(scope).map(|u| u as usize)
}

fn check_cd_offset(scope: &mut v8::PinScope<'_, '_>, off: usize, len: usize, mth: &str) -> bool {
    if off > len {
        svg_throw_dom(
            scope,
            &format!(
                "Failed to execute '{mth}' on 'CharacterData': The offset {off} is greater than the node's length ({len})."
            ),
            "IndexSizeError",
        );
        return false;
    }
    true
}

webidl_cb!(fn cb_cd_substring_data(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "CharacterData",
        "substringData",
    ) {
        return None;
    }
    let ds = get_prop(scope, args.this(), "data").and_then(|v| v.to_string(scope))?;
    let off = to_uint32_clamped(scope, args.get(0))?;
    let cnt = to_uint32_clamped(scope, args.get(1))?;
    if !check_cd_offset(scope, off, ds.length(), "substringData") {
        return None;
    }
    let mut buf = vec![0u16; ds.length()];
    ds.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    let out = utf16_slice_js(scope, &buf, off, off.saturating_add(cnt));
    rv.set(out.into());
});

webidl_cb!(fn cb_cd_append_data(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "CharacterData",
        "appendData",
    ) {
        return None;
    }
    let this = args.this();
    let d0 = get_prop(scope, this, "data").and_then(|v| v.to_string(scope))?;
    let s = args.get(0).to_string(scope)?;
    let global = scope.get_current_context().global(scope);
    replace_character_data_impl(scope, global, this, d0.length(), 0, s);
});

webidl_cb!(fn cb_cd_insert_data(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "CharacterData",
        "insertData",
    ) {
        return None;
    }
    let this = args.this();
    let ds = get_prop(scope, this, "data").and_then(|v| v.to_string(scope))?;
    let off = to_uint32_clamped(scope, args.get(0))?;
    let ins = args.get(1).to_string(scope)?;
    if !check_cd_offset(scope, off, ds.length(), "insertData") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    replace_character_data_impl(scope, global, this, off, 0, ins);
});

webidl_cb!(fn cb_cd_delete_data(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "CharacterData",
        "deleteData",
    ) {
        return None;
    }
    let this = args.this();
    let ds = get_prop(scope, this, "data").and_then(|v| v.to_string(scope))?;
    let off = to_uint32_clamped(scope, args.get(0))?;
    let cnt = to_uint32_clamped(scope, args.get(1))?;
    if !check_cd_offset(scope, off, ds.length(), "deleteData") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let emp = v8_str(scope, "");
    replace_character_data_impl(scope, global, this, off, cnt, emp);
});

webidl_cb!(fn cb_cd_replace_data(scope, args) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        3,
        "CharacterData",
        "replaceData",
    ) {
        return None;
    }
    let this = args.this();
    let ds = get_prop(scope, this, "data").and_then(|v| v.to_string(scope))?;
    let off = to_uint32_clamped(scope, args.get(0))?;
    let cnt = to_uint32_clamped(scope, args.get(1))?;
    let ins = args.get(2).to_string(scope)?;
    if !check_cd_offset(scope, off, ds.length(), "replaceData") {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    replace_character_data_impl(scope, global, this, off, cnt, ins);
});

webidl_cb!(pub(crate) fn cb_const_str_get(scope, args, mut rv) {
    let d = args.data();
    if d.is_string() {
        rv.set(d);
    } else if let Some(s) = crate::webidl::finalize::finalize_window::read_patch_slot(scope, d) {
        rv.set(s);
    }
});

pub(crate) use crate::webidl::core::v8_util::cb_ret_data as cb_const_int_get;

webidl_cb!(fn cb_text_split_text(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Text", "splitText") {
        return None;
    }
    let this = args.this();
    let ds = get_prop(scope, this, "data").and_then(|v| v.to_string(scope))?;
    let off = to_uint32_clamped(scope, args.get(0))?;
    if off > ds.length() {
        svg_throw_dom(
            scope,
            &format!(
                "Failed to execute 'splitText' on 'Text': The offset {off} is larger than the Text node's length."
            ),
            "IndexSizeError",
        );
        return None;
    }
    let mut buf = vec![0u16; ds.length()];
    ds.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    let hv = utf16_slice_js(scope, &buf, 0, off);
    let tv = utf16_slice_js(scope, &buf, off, buf.len());
    let global = scope.get_current_context().global(scope);
    set_character_data_raw(scope, global, this, hv);
    let tv_s = tv.to_rust_string_lossy(scope);
    let new_nid_i = crate::dom_direct::with_dom_tree(scope, |h| h.create_text_node(&tv_s))?;
    let new_w = wrap_nid_fast(scope, global, new_nid_i);
    let parent_opt =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let parent_with_idx = parent_opt.map(|p| {
        let idx = super::range::rng_node_index(scope, global, this);
        (p, idx)
    });
    if let Ok(new_obj) = Local::<v8::Object>::try_from(new_w) {
        sync_cd_u16_slot(scope, new_obj, tv);
        super::selection_text::adjust_ranges_for_split_text(
            scope,
            global,
            this,
            off as u32,
            new_obj,
            parent_with_idx,
        );
    }
    if let Some(parent) = parent_opt {
        let ref_n = get_prop(scope, this, "nextSibling").unwrap_or_else(|| v8::null(scope).into());
        let _ = call_method(scope, parent, "insertBefore", &[new_w, ref_n]);
    }
    rv.set(new_w);
});

// data: i32 mode (0=Text, 1=Comment, 2=CDATASection, 3=PI)
webidl_cb!(fn cb_leaf_clone_node(scope, args, mut rv) {
    let this = args.this();
    let data_v = get_prop(scope, this, "data").unwrap_or_else(|| v8_str(scope, "").into());
    let global = scope.get_current_context().global(scope);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    match mode {
        0 | 1 => {
            if let Some(doc) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let m = if mode == 0 {
                    "createTextNode"
                } else {
                    "createComment"
                };
                if let Some(res) = call_method(scope, doc, m, &[data_v]) {
                    if let (Ok(ro), Ok(ds)) = (
                        Local::<v8::Object>::try_from(res),
                        Local::<v8::String>::try_from(data_v),
                    ) {
                        sync_cd_u16_slot(scope, ro, ds);
                    }
                    rv.set(res);
                }
            }
        }
        2 => {
            let data_s = data_v.to_rust_string_lossy(scope);
            if let Some(nid_i) =
                crate::dom_direct::with_dom_tree(scope, |h| h.create_cdata_section(&data_s))
                && let Some(inst) = super::dom_wrap_sel::mint_cdata(scope, global, nid_i) {
                    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, inst);
                    rv.set(inst.into());
                }
        }
        _ => {
            let tgt = get_prop(scope, this, "_target").unwrap_or_else(|| v8_str(scope, "").into());
            let tgt_s = tgt.to_rust_string_lossy(scope);
            let data_s = data_v.to_rust_string_lossy(scope);
            if let Some(nid_i) = crate::dom_direct::with_dom_tree(scope, |h| {
                h.create_processing_instruction(&tgt_s, &data_s)
            })
                && let Some(inst) = super::dom_wrap_sel::mint_pi(scope, global, nid_i, tgt) {
                    crate::dom_wrapper::wrapper_insert_weak(scope, nid_i, inst);
                    rv.set(inst.into());
                }
        }
    }
});

webidl_cb!(fn cb_cdata_pi_val_get(scope, args, mut rv) {
    if args.data().int32_value(scope) == Some(1) {
        // Text.prototype.wholeText: concatenate all contiguous Text/CDATASection siblings.
        let mut first = args.this();
        for _ in 0..4096 {
            let Some(prev) = get_prop(scope, first, "previousSibling")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                break;
            };
            let nt = get_prop(scope, prev, "nodeType")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if nt == 3 || nt == 4 {
                first = prev;
            } else {
                break;
            }
        }
        let mut out = String::new();
        let mut cur = Some(first);
        for _ in 0..4096 {
            let Some(node) = cur else {
                break;
            };
            let nt = get_prop(scope, node, "nodeType")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if nt != 3 && nt != 4 {
                break;
            }
            if let Some(d) = get_prop(scope, node, "data").filter(|v| v.is_string()) {
                out.push_str(&d.to_rust_string_lossy(scope));
            }
            cur = get_prop(scope, node, "nextSibling")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
        rv.set(v8_str(scope, &out).into());
        return;
    }
    rv_opt(&mut rv, get_prop(scope, args.this(), "data"));
});

webidl_cb!(fn cb_cdata_pi_val_set(scope, args) {
    set_prop(scope, args.this(), "data", args.get(0));
});

webidl_cb!(fn cb_pi_target_get(scope, args, mut rv) {
    rv_opt(&mut rv, get_prop(scope, args.this(), "_target"));
});

fn is_xml_name_start_char(c: char) -> bool {
    let u = c as u32;
    c.is_ascii_alphabetic()
        || c == '_'
        || c == ':'
        || (0x00C0..=0x00D6).contains(&u)
        || (0x00D8..=0x00F6).contains(&u)
        || (0x00F8..=0x02FF).contains(&u)
        || (0x0370..=0x037D).contains(&u)
        || (0x037F..=0x1FFF).contains(&u)
        || (0x200C..=0x200D).contains(&u)
        || (0x2070..=0x218F).contains(&u)
        || (0x2C00..=0x2FEF).contains(&u)
        || (0x3001..=0xD7FF).contains(&u)
        || (0xF900..=0xFDCF).contains(&u)
        || (0xFDF0..=0xFFFD).contains(&u)
        || (0x10000..=0xEFFFF).contains(&u)
}

fn is_xml_name_char(c: char) -> bool {
    let u = c as u32;
    is_xml_name_start_char(c)
        || c.is_ascii_digit()
        || c == '.'
        || c == '-'
        || u == 0x00B7
        || (0x0300..=0x036F).contains(&u)
        || (0x203F..=0x2040).contains(&u)
}

/// Validate a V8 string as an XML 1.0 (5th Ed.) `Name` for
/// `Document.createProcessingInstruction`, rejecting lone UTF-16 surrogates
/// (which `to_rust_string_lossy` would replace with valid `U+FFFD`).
pub(crate) fn is_valid_pi_target_v8(
    scope: &mut v8::PinScope<'_, '_>,
    js_str: Local<'_, v8::String>,
) -> bool {
    let len = js_str.length();
    if len == 0 {
        return false;
    }
    let mut buf = vec![0u16; len];
    js_str.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    let mut iter = std::char::decode_utf16(buf.iter().copied());
    let Some(Ok(first)) = iter.next() else {
        return false;
    };
    if !is_xml_name_start_char(first) {
        return false;
    }
    for res in iter {
        match res {
            Ok(c) if is_xml_name_char(c) => {}
            _ => return false,
        }
    }
    true
}

pub(crate) fn validate_pi_args_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    target_arg: Local<'_, v8::Value>,
    data_arg: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::String>, Local<'s, v8::String>)> {
    let tv = target_arg.to_string(scope)?;
    let sv = data_arg.to_string(scope)?;
    if !is_valid_pi_target_v8(scope, tv) {
        svg_throw_dom(
            scope,
            "Invalid processing instruction target",
            "InvalidCharacterError",
        );
        return None;
    }
    if sv.to_rust_string_lossy(scope).contains("?>") {
        svg_throw_dom(
            scope,
            "Processing instruction data must not contain '?>'",
            "InvalidCharacterError",
        );
        return None;
    }
    Some((tv, sv))
}

webidl_cb!(fn cb_is_valid_pi_target(scope, args, mut rv) {
    let arg = args.get(0);
    if !arg.is_string() {
        rv.set_bool(false);
        return;
    }
    let ok = arg
        .to_string(scope)
        .is_some_and(|s| is_valid_pi_target_v8(scope, s));
    rv.set_bool(ok);
});

pub(crate) fn install_node_tail_and_chardata(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node_ctor: Local<'_, v8::Function>,
    np: Local<'_, v8::Object>,
) {
    svg_dmth(scope, np, "getRootNode", 0, cb_node_get_root_node, None);
    svg_dmth(scope, np, "normalize", 0, cb_node_normalize, None);
    svg_dmth(scope, np, "isEqualNode", 1, cb_node_is_equal_node, None);
    svg_dmth(scope, np, "isSameNode", 1, cb_node_is_same_node, None);
    svg_dmth(
        scope,
        np,
        "lookupNamespaceURI",
        1,
        cb_node_lookup_ns_uri,
        None,
    );
    svg_dmth(scope, np, "lookupPrefix", 1, cb_node_lookup_prefix, None);
    svg_dmth(
        scope,
        np,
        "isDefaultNamespace",
        1,
        cb_node_is_default_ns,
        None,
    );

    // CharacterData extends Node
    let cd_ns = v8_str(scope, "CharacterData");
    let (cd_ctor, cdp) = build_elem_sub_ctor(
        scope,
        global,
        "CharacterData",
        node_ctor,
        cb_dom_nid_ctor,
        Some(cd_ns.into()),
    )
    .unwrap();
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_cd_data_get, "get data", 0, None),
        make_native_fn_fast(
            scope,
            cb_cd_data_set,
            super::domcore_elem_fast_api::FAST_CD_DATA_SET.as_slice(),
            "set data",
            1,
            None,
        ),
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<v8::Name> = v8_str(scope, "data").into();
        let _ = cdp.define_property(scope, k, &desc);
    }
    svg_dacc(scope, cdp, "length", cb_cd_length_get, None, None);
    svg_dmth(scope, cdp, "substringData", 2, cb_cd_substring_data, None);
    svg_dmth(scope, cdp, "appendData", 1, cb_cd_append_data, None);
    svg_dmth(scope, cdp, "insertData", 2, cb_cd_insert_data, None);
    svg_dmth(scope, cdp, "deleteData", 2, cb_cd_delete_data, None);
    svg_dmth(scope, cdp, "replaceData", 3, cb_cd_replace_data, None);

    // Text extends CharacterData
    let tx_ns = v8_str(scope, "Text");
    let (tx_ctor, txp) = build_elem_sub_ctor(
        scope,
        global,
        "Text",
        cd_ctor,
        cb_dom_nid_ctor,
        Some(tx_ns.into()),
    )
    .unwrap();
    let tn_s = v8_str(scope, "#text");
    svg_dacc(
        scope,
        txp,
        "nodeName",
        cb_const_str_get,
        None,
        Some(tn_s.into()),
    );
    let i3 = v8::Integer::new(scope, 3);
    svg_dacc(
        scope,
        txp,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i3.into()),
    );
    let wt_flag = v8::Integer::new(scope, 1);
    svg_dacc(
        scope,
        txp,
        "wholeText",
        cb_cdata_pi_val_get,
        None,
        Some(wt_flag.into()),
    );
    svg_dmth(scope, txp, "splitText", 1, cb_text_split_text, None);
    svg_dmth(
        scope,
        txp,
        "cloneNode",
        0,
        cb_leaf_clone_node,
        Some(v8::Integer::new(scope, 0).into()),
    );

    // Comment extends CharacterData
    let cm_ns = v8_str(scope, "Comment");
    let (cm_ctor, cmp) = build_elem_sub_ctor(
        scope,
        global,
        "Comment",
        cd_ctor,
        cb_dom_nid_ctor,
        Some(cm_ns.into()),
    )
    .unwrap();
    let cn_s = v8_str(scope, "#comment");
    svg_dacc(
        scope,
        cmp,
        "nodeName",
        cb_const_str_get,
        None,
        Some(cn_s.into()),
    );
    let i8 = v8::Integer::new(scope, 8);
    svg_dacc(
        scope,
        cmp,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i8.into()),
    );
    svg_dmth(
        scope,
        cmp,
        "cloneNode",
        0,
        cb_leaf_clone_node,
        Some(v8::Integer::new(scope, 1).into()),
    );

    // CDATASection extends Text
    let cd_s = v8_str(scope, "CDATASection");
    let (cdata_ctor, cdatap) = build_elem_sub_ctor(
        scope,
        global,
        "CDATASection",
        tx_ctor,
        cb_dom_nid_ctor,
        Some(cd_s.into()),
    )
    .unwrap();
    let cdn_s = v8_str(scope, "#cdata-section");
    svg_dacc(
        scope,
        cdatap,
        "nodeName",
        cb_const_str_get,
        None,
        Some(cdn_s.into()),
    );
    let i4 = v8::Integer::new(scope, 4);
    svg_dacc(
        scope,
        cdatap,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i4.into()),
    );
    svg_dacc(
        scope,
        cdatap,
        "nodeValue",
        cb_cdata_pi_val_get,
        Some(cb_cdata_pi_val_set),
        None,
    );
    svg_dmth(
        scope,
        cdatap,
        "cloneNode",
        0,
        cb_leaf_clone_node,
        Some(v8::Integer::new(scope, 2).into()),
    );

    // ProcessingInstruction extends CharacterData
    let (pi_ctor, pip) = build_elem_sub_ctor(
        scope,
        global,
        "ProcessingInstruction",
        cd_ctor,
        cb_pi_ctor,
        None,
    )
    .unwrap();
    svg_dacc(scope, pip, "target", cb_pi_target_get, None, None);
    svg_dacc(scope, pip, "nodeName", cb_pi_target_get, None, None);
    let i7 = v8::Integer::new(scope, 7);
    svg_dacc(
        scope,
        pip,
        "nodeType",
        cb_const_int_get,
        None,
        Some(i7.into()),
    );
    svg_dacc(
        scope,
        pip,
        "nodeValue",
        cb_cdata_pi_val_get,
        Some(cb_cdata_pi_val_set),
        None,
    );
    svg_dmth(
        scope,
        pip,
        "cloneNode",
        0,
        cb_leaf_clone_node,
        Some(v8::Integer::new(scope, 3).into()),
    );

    set_prop(scope, global, "CharacterData", cd_ctor.into());
    set_prop(scope, global, "Text", tx_ctor.into());
    set_prop(scope, global, "Comment", cm_ctor.into());
    set_prop(scope, global, "CDATASection", cdata_ctor.into());
    set_prop(scope, global, "ProcessingInstruction", pi_ctor.into());

    if let Some(vpi) = make_native_fn(scope, cb_is_valid_pi_target, "_isValidPITarget", 1, None) {
        install_hidden_val(scope, global, "_isValidPITarget", vpi.into());
        push_hide_list(scope, global, "_isValidPITarget");
    }
}
