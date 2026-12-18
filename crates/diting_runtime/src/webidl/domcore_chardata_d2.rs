//! Phase D2b: Native `Node` tail methods (`getRootNode`, `normalize`, `isEqualNode`,
//! `isSameNode`, `lookupNamespaceURI`, `lookupPrefix`, `isDefaultNamespace`),
//! `CharacterData`, `Text`, `Comment`, `CDATASection`, `ProcessingInstruction`,
//! and `_isValidPITarget`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::bootstrap_d2::{bump_mutation_epoch, hide_own_underscore_props};
use super::dom_shims_d1c::install_hidden_val;
use super::domcore_node_d2::{
    cb_dom_nid_ctor, cb_node_text_content_get, dom_checked, nid_val, ops_obj, wrap_node,
};
use super::domcore_node_ns_d2::{
    cb_node_is_default_ns, cb_node_is_equal_node, cb_node_is_same_node, cb_node_lookup_ns_uri,
    cb_node_lookup_prefix,
};
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::htmlelem_core_d2::{build_elem_sub_ctor, def_own_hidden, push_hide_list};
use super::svg_values_d1q::{svg_dacc, svg_dmth, svg_throw_dom, svg_throw_type};

pub(crate) fn domcore_chardata_external_refs() -> [RawCb; 24] {
    [
        cb_pi_ctor,
        cb_node_get_root_node,
        cb_node_normalize,
        cb_node_is_equal_node,
        cb_node_is_same_node,
        cb_node_lookup_ns_uri,
        cb_node_lookup_prefix,
        cb_node_is_default_ns,
        cb_cd_data_get,
        cb_cd_data_set,
        cb_cd_length_get,
        cb_cd_substring_data,
        cb_cd_append_data,
        cb_cd_insert_data,
        cb_cd_delete_data,
        cb_cd_replace_data,
        cb_const_str_get,
        cb_const_int_get,
        cb_text_split_text,
        cb_leaf_clone_node,
        cb_cdata_pi_val_get,
        cb_cdata_pi_val_set,
        cb_pi_target_get,
        cb_is_valid_pi_target,
    ]
}

unsafe extern "C" fn cb_pi_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        svg_throw_type(
            scope,
            "Class constructor ProcessingInstruction cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mint = get_prop(scope, global, "__diting_ctorMint");
    let is_minted = args.length() >= 3 && mint.is_some_and(|m| args.get(0).strict_equals(m));
    if !is_minted {
        svg_throw_type(scope, "Illegal constructor");
        return;
    }
    let this = args.this();
    def_own_hidden(scope, this, "_nid", args.get(1));
    def_own_hidden(scope, this, "_target", args.get(2));
    hide_own_underscore_props(scope, this);
}

unsafe extern "C" fn cb_node_get_root_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let composed = Local::<v8::Object>::try_from(args.get(0))
        .ok()
        .and_then(|o| get_prop(scope, o, "composed"))
        .is_some_and(|v| v.boolean_value(scope));
    let cmd = if composed {
        "shadow_including_root"
    } else {
        "tree_scope_root"
    };
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let a1 = nid_val(scope, this);
    let Some(rn_s) = dom_checked(scope, global, cmd, a1, None) else {
        return;
    };
    let rn = rn_s.number_value(scope).unwrap_or(-1.0);
    if rn >= 0.0 {
        let nv = v8::Number::new(scope, rn);
        let w = wrap_node(scope, global, nv.into());
        if w.boolean_value(scope) {
            rv.set(w);
            return;
        }
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_node_normalize(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
                        let sib_idx = super::range_d1n::rng_node_index(scope, global, sib);
                        super::selection_text_d1n::adjust_ranges_for_normalize_merge(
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
}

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
            let _ = this.set_private(scope, pk, sv.into());
            return;
        }
    }
    let _ = this.delete_private(scope, pk);
}

fn read_cd_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::String> {
    let pk = cd_u16_key(scope);
    if let Some(v) = this.get_private(scope, pk) {
        if let Ok(s) = Local::<v8::String>::try_from(v) {
            return s;
        }
    }
    let nid = nid_val(scope, this);
    ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_text_content", &[nid]))
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .unwrap_or_else(|| v8_str(scope, ""))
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

unsafe extern "C" fn cb_cd_data_get(info: *const FunctionCallbackInfo) {
    {
        let info_ref = unsafe { &*info };
        let parts = info_ref.get_parts();
        let args = FunctionCallbackArguments::from_function_callback_info_parts(info_ref, &parts);
        let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info_ref);
        v8::callback_scope!(unsafe scope, info_ref);
        let pk = cd_u16_key(scope);
        if let Some(v) = args.this().get_private(scope, pk) {
            if v.is_string() {
                rv.set(v);
                return;
            }
        }
    }
    unsafe { cb_node_text_content_get(info) };
}

pub(crate) fn set_character_data_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    sv: Local<'_, v8::String>,
) {
    bump_mutation_epoch(scope, global);
    sync_cd_u16_slot(scope, this, sv);
    let nid = nid_val(scope, this);
    if let Some(ops) = ops_obj(scope, global) {
        if call_method(scope, ops, "op_set_text_content", &[nid, sv.into()])
            .is_some_and(|r| r.boolean_value(scope))
        {
            let _ = call_global(scope, global, "__moArm", &[]);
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
    let nid = nid_val(scope, this);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let ds = read_cd_string(scope, global, this);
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
    if call_method(scope, ops, "op_set_text_content", &[nid, next_js.into()])
        .is_some_and(|r| r.boolean_value(scope))
    {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
    if nid.is_number() {
        if let Some(nid_i) = nid.int32_value(scope) {
            super::range_d1n::adjust_ranges_for_replace_data(
                scope,
                global,
                nid_i,
                off as u32,
                actual_count as u32,
                ins_len as u32,
            );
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

unsafe extern "C" fn cb_cd_data_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let val = args.get(0);
    let sv = if val.is_null() {
        v8_str(scope, "")
    } else {
        let Some(s) = val.to_string(scope) else {
            return;
        };
        s
    };
    replace_character_data_all(scope, global, args.this(), sv);
}

unsafe extern "C" fn cb_cd_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let len = get_prop(scope, args.this(), "data")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.length() as u32)
        .unwrap_or(0);
    rv.set(v8::Integer::new_from_unsigned(scope, len).into());
}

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

unsafe extern "C" fn cb_cd_substring_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "CharacterData",
        "substringData",
    ) {
        return;
    }
    let Some(ds) = get_prop(scope, args.this(), "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    let Some(off) = to_uint32_clamped(scope, args.get(0)) else {
        return;
    };
    let Some(cnt) = to_uint32_clamped(scope, args.get(1)) else {
        return;
    };
    if !check_cd_offset(scope, off, ds.length(), "substringData") {
        return;
    }
    let mut buf = vec![0u16; ds.length()];
    ds.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    let out = utf16_slice_js(scope, &buf, off, off.saturating_add(cnt));
    rv.set(out.into());
}

unsafe extern "C" fn cb_cd_append_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "CharacterData",
        "appendData",
    ) {
        return;
    }
    let this = args.this();
    let Some(d0) = get_prop(scope, this, "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    replace_character_data_impl(scope, global, this, d0.length(), 0, s);
}

unsafe extern "C" fn cb_cd_insert_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "CharacterData",
        "insertData",
    ) {
        return;
    }
    let this = args.this();
    let Some(ds) = get_prop(scope, this, "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    let Some(off) = to_uint32_clamped(scope, args.get(0)) else {
        return;
    };
    let Some(ins) = args.get(1).to_string(scope) else {
        return;
    };
    if !check_cd_offset(scope, off, ds.length(), "insertData") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    replace_character_data_impl(scope, global, this, off, 0, ins);
}

unsafe extern "C" fn cb_cd_delete_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        2,
        "CharacterData",
        "deleteData",
    ) {
        return;
    }
    let this = args.this();
    let Some(ds) = get_prop(scope, this, "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    let Some(off) = to_uint32_clamped(scope, args.get(0)) else {
        return;
    };
    let Some(cnt) = to_uint32_clamped(scope, args.get(1)) else {
        return;
    };
    if !check_cd_offset(scope, off, ds.length(), "deleteData") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let emp = v8_str(scope, "");
    replace_character_data_impl(scope, global, this, off, cnt, emp);
}

unsafe extern "C" fn cb_cd_replace_data(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        3,
        "CharacterData",
        "replaceData",
    ) {
        return;
    }
    let this = args.this();
    let Some(ds) = get_prop(scope, this, "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    let Some(off) = to_uint32_clamped(scope, args.get(0)) else {
        return;
    };
    let Some(cnt) = to_uint32_clamped(scope, args.get(1)) else {
        return;
    };
    let Some(ins) = args.get(2).to_string(scope) else {
        return;
    };
    if !check_cd_offset(scope, off, ds.length(), "replaceData") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    replace_character_data_impl(scope, global, this, off, cnt, ins);
}

pub(crate) unsafe extern "C" fn cb_const_str_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(s) = read_patch_slot(scope, args.data()) {
        rv.set(s);
    }
}

pub(crate) unsafe extern "C" fn cb_const_int_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    rv.set(args.data());
}

unsafe extern "C" fn cb_text_split_text(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Text", "splitText") {
        return;
    }
    let this = args.this();
    let Some(ds) = get_prop(scope, this, "data").and_then(|v| v.to_string(scope)) else {
        return;
    };
    let Some(off) = to_uint32_clamped(scope, args.get(0)) else {
        return;
    };
    if off > ds.length() {
        svg_throw_dom(
            scope,
            &format!(
                "Failed to execute 'splitText' on 'Text': The offset {off} is larger than the Text node's length."
            ),
            "IndexSizeError",
        );
        return;
    }
    let mut buf = vec![0u16; ds.length()];
    ds.write_v2(scope, 0, &mut buf, v8::WriteFlags::empty());
    let hv = utf16_slice_js(scope, &buf, 0, off);
    let tv = utf16_slice_js(scope, &buf, off, buf.len());
    let global = scope.get_current_context().global(scope);
    set_character_data_raw(scope, global, this, hv);
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let Some(new_nid) = call_method(scope, ops, "op_create_text_node", &[tv.into()]) else {
        return;
    };
    let new_w = wrap_node(scope, global, new_nid);
    let parent_opt =
        get_prop(scope, this, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let parent_with_idx = parent_opt.map(|p| {
        let idx = super::range_d1n::rng_node_index(scope, global, this);
        (p, idx)
    });
    if let Ok(new_obj) = Local::<v8::Object>::try_from(new_w) {
        sync_cd_u16_slot(scope, new_obj, tv);
        super::selection_text_d1n::adjust_ranges_for_split_text(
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
}

// data slot: [mode: 0=Text, 1=Comment, 2=CDATASection, 3=PI; ctor_opt]
unsafe extern "C" fn cb_leaf_clone_node(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let data_v = get_prop(scope, this, "data").unwrap_or_else(|| v8_str(scope, "").into());
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let mode = cfg
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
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
            if let (Some(ops), Some(ctor)) = (
                ops_obj(scope, global),
                cfg.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                if let Some(nid) = call_method(scope, ops, "op_create_text_node", &[data_v]) {
                    let mint = get_prop(scope, global, "__diting_ctorMint")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    if let Some(inst) = ctor.new_instance(scope, &[mint, nid]) {
                        rv.set(inst.into());
                    }
                }
            }
        }
        _ => {
            if let (Some(ops), Some(ctor)) = (
                ops_obj(scope, global),
                cfg.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                let tgt =
                    get_prop(scope, this, "_target").unwrap_or_else(|| v8_str(scope, "").into());
                if let Some(nid) = call_method(scope, ops, "op_create_text_node", &[data_v]) {
                    let mint = get_prop(scope, global, "__diting_ctorMint")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    if let Some(inst) = ctor.new_instance(scope, &[mint, nid, tgt]) {
                        rv.set(inst.into());
                    }
                }
            }
        }
    }
}

unsafe extern "C" fn cb_cdata_pi_val_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
    if let Some(v) = get_prop(scope, args.this(), "data") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_cdata_pi_val_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    set_prop(scope, args.this(), "data", args.get(0));
}

unsafe extern "C" fn cb_pi_target_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(v) = get_prop(scope, args.this(), "_target") {
        rv.set(v);
    }
}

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

unsafe extern "C" fn cb_is_valid_pi_target(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let arg = args.get(0);
    if !arg.is_string() {
        rv.set_bool(false);
        return;
    }
    let ok = arg
        .to_string(scope)
        .is_some_and(|s| is_valid_pi_target_v8(scope, s));
    rv.set_bool(ok);
}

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
    super::finalize_ladders::mark_proto_self_arity_batch(
        scope,
        np,
        "Node",
        &[
            ("isEqualNode", 1, false),
            ("isSameNode", 1, false),
            ("lookupNamespaceURI", 1, false),
            ("lookupPrefix", 1, false),
            ("isDefaultNamespace", 1, false),
        ],
    );

    // CharacterData extends Node
    let cd_ns = v8_str(scope, "CharacterData");
    let cdslot = alloc_patch_slot(scope, global, cd_ns.into());
    let (cd_ctor, cdp) = build_elem_sub_ctor(
        scope,
        global,
        "CharacterData",
        node_ctor,
        cb_dom_nid_ctor,
        Some(cdslot),
    )
    .unwrap();
    svg_dacc(
        scope,
        cdp,
        "data",
        cb_cd_data_get,
        Some(cb_cd_data_set),
        None,
    );
    svg_dacc(scope, cdp, "length", cb_cd_length_get, None, None);
    svg_dmth(scope, cdp, "substringData", 2, cb_cd_substring_data, None);
    svg_dmth(scope, cdp, "appendData", 1, cb_cd_append_data, None);
    svg_dmth(scope, cdp, "insertData", 2, cb_cd_insert_data, None);
    svg_dmth(scope, cdp, "deleteData", 2, cb_cd_delete_data, None);
    svg_dmth(scope, cdp, "replaceData", 3, cb_cd_replace_data, None);
    super::finalize_ladders::mark_proto_self_arity_batch(
        scope,
        cdp,
        "CharacterData",
        &[
            ("substringData", 2, false),
            ("appendData", 1, false),
            ("insertData", 2, false),
            ("deleteData", 2, false),
            ("replaceData", 3, false),
        ],
    );

    // Text extends CharacterData
    let tx_ns = v8_str(scope, "Text");
    let txslot = alloc_patch_slot(scope, global, tx_ns.into());
    let (tx_ctor, txp) = build_elem_sub_ctor(
        scope,
        global,
        "Text",
        cd_ctor,
        cb_dom_nid_ctor,
        Some(txslot),
    )
    .unwrap();
    let tn_s = v8_str(scope, "#text");
    let tn_slot = alloc_patch_slot(scope, global, tn_s.into());
    svg_dacc(
        scope,
        txp,
        "nodeName",
        cb_const_str_get,
        None,
        Some(tn_slot),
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
    super::finalize_ladders::mark_proto_self_arity(scope, txp, "Text", "splitText", 1, false);
    {
        let a = v8::Array::new(scope, 1);
        let z = v8::Integer::new(scope, 0);
        a.set_index(scope, 0, z.into());
        let s = alloc_patch_slot(scope, global, a.into());
        svg_dmth(scope, txp, "cloneNode", 0, cb_leaf_clone_node, Some(s));
    }

    // Comment extends CharacterData
    let cm_ns = v8_str(scope, "Comment");
    let cmslot = alloc_patch_slot(scope, global, cm_ns.into());
    let (cm_ctor, cmp) = build_elem_sub_ctor(
        scope,
        global,
        "Comment",
        cd_ctor,
        cb_dom_nid_ctor,
        Some(cmslot),
    )
    .unwrap();
    let cn_s = v8_str(scope, "#comment");
    let cn_slot = alloc_patch_slot(scope, global, cn_s.into());
    svg_dacc(
        scope,
        cmp,
        "nodeName",
        cb_const_str_get,
        None,
        Some(cn_slot),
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
    {
        let a = v8::Array::new(scope, 1);
        let o = v8::Integer::new(scope, 1);
        a.set_index(scope, 0, o.into());
        let s = alloc_patch_slot(scope, global, a.into());
        svg_dmth(scope, cmp, "cloneNode", 0, cb_leaf_clone_node, Some(s));
    }

    // CDATASection extends Text
    let cd_s = v8_str(scope, "CDATASection");
    let cds_slot = alloc_patch_slot(scope, global, cd_s.into());
    let (cdata_ctor, cdatap) = build_elem_sub_ctor(
        scope,
        global,
        "CDATASection",
        tx_ctor,
        cb_dom_nid_ctor,
        Some(cds_slot),
    )
    .unwrap();
    let cdn_s = v8_str(scope, "#cdata-section");
    let cdn_slot = alloc_patch_slot(scope, global, cdn_s.into());
    svg_dacc(
        scope,
        cdatap,
        "nodeName",
        cb_const_str_get,
        None,
        Some(cdn_slot),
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
    {
        let a = v8::Array::new(scope, 2);
        let m2 = v8::Integer::new(scope, 2);
        a.set_index(scope, 0, m2.into());
        a.set_index(scope, 1, cdata_ctor.into());
        let s = alloc_patch_slot(scope, global, a.into());
        svg_dmth(scope, cdatap, "cloneNode", 0, cb_leaf_clone_node, Some(s));
    }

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
    {
        let a = v8::Array::new(scope, 2);
        let m3 = v8::Integer::new(scope, 3);
        a.set_index(scope, 0, m3.into());
        a.set_index(scope, 1, pi_ctor.into());
        let s = alloc_patch_slot(scope, global, a.into());
        svg_dmth(scope, pip, "cloneNode", 0, cb_leaf_clone_node, Some(s));
    }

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
