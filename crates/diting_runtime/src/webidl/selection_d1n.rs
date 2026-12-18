//! Native WebIDL `Selection` and `getSelection` implementation (Phase D1n-1).
//! Replaces the Selection half of `crates/diting_js/js/range_selection.js`.

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_set, RawCb,
};
use super::range_d1n::{
    install_range_and_static_range, rng_check_offset, rng_cmp, rng_node_length, rng_root_nid,
    shadow_including_cmp,
};
pub(super) use super::range_mut_d1n::{
    bidi_visual_char_step, cb_static_range_ctor, paragraph_is_rtl,
};
use super::range_ops_d1n::{
    focus_editing_host_for, is_in_flattened_tree, lift_composed_endpoint, sel_cross_tree_range,
};
use super::selection_text_d1n::{is_text_node, node_type, sel_plain_text};
use super::value_families::{build_iface, call_method, is_instance_of_global, seal_iface};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn selection_d1n_external_refs() -> [RawCb; 6] {
    [
        cb_selection_ctor,
        cb_selection_getter,
        cb_selection_method,
        cb_selection_for,
        cb_get_selection,
        cb_doc_get_selection_v2,
    ]
}

fn sel_chk(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    let ok = is_instance_of_global(scope, global, this.into(), "Selection")
        && get_prop(scope, this, "_doc")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
    if !ok {
        throw_type_error(scope, "Illegal invocation");
    }
    ok
}

fn sel_in_doc(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    node: Local<'_, v8::Value>,
) -> bool {
    let Ok(start) = Local::<v8::Object>::try_from(node) else {
        return false;
    };
    let Some(doc) =
        get_prop(scope, this, "_doc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let has_contains = get_prop(scope, doc, "contains")
        .map(|v| v.is_function())
        .unwrap_or(false);
    let mut cur: Option<Local<v8::Object>> = Some(start);
    for _ in 0..256 {
        let Some(n) = cur else {
            break;
        };
        if has_contains
            && call_method(scope, doc, "contains", &[n.into()])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
        {
            return true;
        }
        let mut up =
            get_prop(scope, n, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if up.is_none() && node_type(scope, n) == 11 {
            up = get_prop(scope, n, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
        cur = up;
    }
    false
}

fn sel_range_key(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> Option<(i64, u32, i64, u32, String)> {
    let r = get_prop(scope, this, "_range").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let sc = get_prop(scope, r, "_sc")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| super::range_d1n::node_nid(scope, o))
        .unwrap_or(-1);
    let so = get_prop(scope, r, "_so")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let ec = get_prop(scope, r, "_ec")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| super::range_d1n::node_nid(scope, o))
        .unwrap_or(-1);
    let eo = get_prop(scope, r, "_eo")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let dir = get_prop(scope, this, "_direction")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    Some((sc, so, ec, eo, dir))
}

fn schedule_selectionchange(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) {
    let Some(doc) =
        get_prop(scope, this, "_doc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if get_prop(scope, doc, "_selChangePending").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, doc, "_selChangePending", tr.into());
    if let Some(cb) = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         _rv: v8::ReturnValue<'_>| {
            let global = scope.get_current_context().global(scope);
            let Ok(doc) = Local::<v8::Object>::try_from(args.data()) else {
                return;
            };
            let fl = v8::Boolean::new(scope, false);
            set_prop(scope, doc, "_selChangePending", fl.into());
            if let Some(ev_ctor) = get_prop(scope, global, "Event")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let nm = v8_str(scope, "selectionchange");
                if let Some(ev) = ev_ctor.new_instance(scope, &[nm.into()]) {
                    if let Some(st) = crate::native::event::state_of(scope, ev) {
                        let tr = v8::Boolean::new(scope, true);
                        let _ = st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
                    }
                    let _ = call_method(scope, doc, "dispatchEvent", &[ev.into()]);
                }
            }
        },
    )
    .data(doc.into())
    .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

pub(super) fn sel_composed_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:sel_composed",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

pub(super) fn sel_vis_k_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k =
        v8::String::new_from_one_byte(scope, b"diting:sel_vis_k", v8::NewStringType::Internalized)
            .unwrap();
    v8::Private::for_api(scope, Some(k))
}

fn range_sel_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k =
        v8::String::new_from_one_byte(scope, b"diting:range_sel", v8::NewStringType::Internalized)
            .unwrap();
    v8::Private::for_api(scope, Some(k))
}

pub(super) fn get_sel_composed<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sel: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, u32, Local<'s, v8::Object>, u32)> {
    let pk = sel_composed_priv(scope);
    let arr = sel
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let mut sn = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let mut so = arr
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut en = arr
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let mut eo = arr
        .get_index(scope, 3)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut updated = false;
    if let Some(sroot) = arr
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if !sel_in_doc(scope, sel, sn.into()) && sel_in_doc(scope, sel, sroot.into()) {
            sn = sroot;
            so = 0;
            updated = true;
        }
    }
    if let Some(eroot) = arr
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if !sel_in_doc(scope, sel, en.into()) && sel_in_doc(scope, sel, eroot.into()) {
            en = eroot;
            eo = 0;
            updated = true;
        }
    }
    if updated {
        arr.set_index(scope, 0, sn.into());
        arr.set_index(scope, 1, v8::Integer::new_from_unsigned(scope, so).into());
        arr.set_index(scope, 2, en.into());
        arr.set_index(scope, 3, v8::Integer::new_from_unsigned(scope, eo).into());
    }
    Some((sn, so, en, eo))
}

pub(super) fn set_sel_composed(
    scope: &mut v8::PinScope<'_, '_>,
    sel: Local<'_, v8::Object>,
    sn: Local<'_, v8::Object>,
    so: u32,
    en: Local<'_, v8::Object>,
    eo: u32,
) {
    let sroot = call_method(scope, sn, "getRootNode", &[])
        .filter(|v| v.is_object() && !v.is_null())
        .unwrap_or_else(|| v8::null(scope).into());
    let eroot = call_method(scope, en, "getRootNode", &[])
        .filter(|v| v.is_object() && !v.is_null())
        .unwrap_or_else(|| v8::null(scope).into());
    let arr = v8::Array::new(scope, 6);
    arr.set_index(scope, 0, sn.into());
    arr.set_index(scope, 1, v8::Integer::new_from_unsigned(scope, so).into());
    arr.set_index(scope, 2, en.into());
    arr.set_index(scope, 3, v8::Integer::new_from_unsigned(scope, eo).into());
    arr.set_index(scope, 4, sroot);
    arr.set_index(scope, 5, eroot);
    let pk = sel_composed_priv(scope);
    let _ = sel.set_private(scope, pk, arr.into());
}

pub(super) fn clear_sel_composed(scope: &mut v8::PinScope<'_, '_>, sel: Local<'_, v8::Object>) {
    let pk = sel_composed_priv(scope);
    let _ = sel.set_private(scope, pk, v8::null(scope).into());
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sync_selection_range_boundary(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    range: Local<'_, v8::Object>,
    is_start: bool,
    new_n: Local<'_, v8::Object>,
    new_o: u32,
    prev_other_opt: Option<Local<'_, v8::Object>>,
    prev_other_o: u32,
) {
    let rpk = range_sel_priv(scope);
    let Some(sel) = range
        .get_private(scope, rpk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if !get_prop(scope, sel, "_range").is_some_and(|r| r.strict_equals(range.into())) {
        return;
    }
    if !sel_in_doc(scope, sel, new_n.into()) {
        let nl = v8::null(scope);
        set_prop(scope, sel, "_range", nl.into());
        let none = v8_str(scope, "none");
        set_prop(scope, sel, "_direction", none.into());
        clear_sel_composed(scope, sel);
        return;
    }
    let existing = get_sel_composed(scope, sel);
    let other_opt = match (is_start, existing) {
        (true, Some((_, _, en, eo))) => Some((en, eo)),
        (false, Some((sn, so, _, _))) => Some((sn, so)),
        _ => prev_other_opt.map(|o| (o, prev_other_o)),
    };
    if let Some((other_n, other_o)) = other_opt {
        if rng_root_nid(scope, global, new_n) != rng_root_nid(scope, global, other_n) {
            if is_start {
                if shadow_including_cmp(scope, global, new_n, new_o, other_n, other_o) <= 0 {
                    set_sel_composed(scope, sel, new_n, new_o, other_n, other_o);
                } else {
                    set_sel_composed(scope, sel, new_n, new_o, new_n, new_o);
                }
            } else if shadow_including_cmp(scope, global, other_n, other_o, new_n, new_o) <= 0 {
                set_sel_composed(scope, sel, other_n, other_o, new_n, new_o);
            } else {
                set_sel_composed(scope, sel, new_n, new_o, new_n, new_o);
            }
            return;
        }
    }
    clear_sel_composed(scope, sel);
}

pub(super) fn sync_selection_range_reset(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    range: Local<'_, v8::Object>,
) {
    let rpk = range_sel_priv(scope);
    let Some(sel) = range
        .get_private(scope, rpk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if get_prop(scope, sel, "_range").is_some_and(|r| r.strict_equals(range.into())) {
        clear_sel_composed(scope, sel);
    }
}

fn sel_shadow_flag_priv<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8::String::new_from_one_byte(
        scope,
        b"diting:sel_has_shadow",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    v8::Private::for_api(scope, Some(k))
}

pub(super) fn sel_has_composed_or_shadow(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    let Some(sel) = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "_selection"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let pk = sel_composed_priv(scope);
    if sel
        .get_private(scope, pk)
        .is_some_and(|v| v.is_object() && !v.is_null())
    {
        return true;
    }
    let spk = sel_shadow_flag_priv(scope);
    sel.get_private(scope, spk).is_some_and(|v| v.is_true())
}

fn sel_set_range(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sel_raw: Option<Local<'_, v8::Object>>,
    this: Local<'_, v8::Object>,
    r: Local<'_, v8::Value>,
    dir: &str,
) {
    let prev_key = sel_range_key(scope, this);
    set_prop(scope, this, "_range", r);
    let mut in_shadow = false;
    if let Ok(ro) = Local::<v8::Object>::try_from(r) {
        let rpk = range_sel_priv(scope);
        let _ = ro.set_private(scope, rpk, this.into());
        if let Some(sc) =
            get_prop(scope, ro, "_sc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            in_shadow |= super::event_hooks_d1j::is_in_shadow_tree(scope, sc);
        }
        if !in_shadow {
            if let Some(ec) =
                get_prop(scope, ro, "_ec").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                in_shadow |= super::event_hooks_d1j::is_in_shadow_tree(scope, ec);
            }
        }
    }
    let spk = sel_shadow_flag_priv(scope);
    let _ = this.set_private(scope, spk, v8::Boolean::new(scope, in_shadow).into());
    let ds = v8_str(scope, dir);
    set_prop(scope, this, "_direction", ds.into());
    clear_sel_composed(scope, this);
    let vpk = sel_vis_k_priv(scope);
    let _ = this.set_private(scope, vpk, v8::null(scope).into());
    if let Some(wm) = sel_raw {
        let _ = call_method(scope, wm, "delete", &[this.into()]);
    }
    let next_key = sel_range_key(scope, this);
    if prev_key != next_key {
        schedule_selectionchange(scope, global, this);
    }
}

fn sel_anchor_or_focus<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    is_focus: bool,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Value>)> {
    let r = get_prop(scope, this, "_range").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let backwards = get_prop(scope, this, "_direction")
        .map(|v| v.to_rust_string_lossy(scope) == "backwards")
        .unwrap_or(false);
    let use_end = backwards ^ is_focus;
    if use_end {
        let c = get_prop(scope, r, "endContainer")?;
        let o = get_prop(scope, r, "endOffset")?;
        Some((c, o))
    } else {
        let c = get_prop(scope, r, "startContainer")?;
        let o = get_prop(scope, r, "startOffset")?;
        Some((c, o))
    }
}

pub(crate) fn mint_selection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let proto = crate::dom_wrapper::get_priv_proto(scope, global, b"diting::selectionProto")
        .or_else(|| {
            get_prop(scope, global, "Selection")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        })?;
    let inst = crate::dom_wrapper::alloc_plain_instance(scope, proto)?;
    let k_doc = v8_str(scope, "_doc");
    let k_range = v8_str(scope, "_range");
    let k_dir = v8_str(scope, "_direction");
    let nl = v8::null(scope);
    let none = v8_str(scope, "none");
    let _ = inst.define_own_property(scope, k_doc.into(), doc_val, PropertyAttribute::DONT_ENUM);
    let _ = inst.define_own_property(
        scope,
        k_range.into(),
        nl.into(),
        PropertyAttribute::DONT_ENUM,
    );
    let _ = inst.define_own_property(
        scope,
        k_dir.into(),
        none.into(),
        PropertyAttribute::DONT_ENUM,
    );
    Some(inst)
}

unsafe extern "C" fn cb_selection_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'Selection': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    throw_type_error(
        scope,
        "Failed to construct 'Selection': Illegal constructor",
    );
}

// Getters:
// 0: rangeCount, 1: isCollapsed, 2: type, 3: _anchor, 4: _focus,
// 5: anchorNode, 6: anchorOffset, 7: focusNode, 8: focusOffset,
// 9: direction, 10: baseNode, 11: baseOffset, 12: extentNode, 13: extentOffset
unsafe extern "C" fn cb_selection_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    if !matches!(op, 3 | 4) && !sel_chk(scope, global, this) {
        return;
    }
    match op {
        0 => {
            let has = get_prop(scope, this, "_range")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            rv.set(v8::Integer::new(scope, if has { 1 } else { 0 }).into());
        }
        1 => {
            let collapsed = match get_prop(scope, this, "_range")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                None => true,
                Some(r) => get_prop(scope, r, "collapsed")
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false),
            };
            rv.set(v8::Boolean::new(scope, collapsed).into());
        }
        2 => {
            let t = match get_prop(scope, this, "_range")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                None => "None",
                Some(r) => {
                    if get_prop(scope, r, "collapsed")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false)
                    {
                        "Caret"
                    } else {
                        "Range"
                    }
                }
            };
            rv.set(v8_str(scope, t).into());
        }
        3 | 4 => {
            if let Some((n, o)) = sel_anchor_or_focus(scope, this, op == 4) {
                let arr = v8::Array::new(scope, 2);
                arr.set_index(scope, 0, n);
                arr.set_index(scope, 1, o);
                rv.set(arr.into());
            } else {
                rv.set(v8::null(scope).into());
            }
        }
        5 => {
            if let Some((n, _)) = sel_anchor_or_focus(scope, this, false) {
                rv.set(n);
            } else {
                rv.set(v8::null(scope).into());
            }
        }
        6 => {
            if let Some((_, o)) = sel_anchor_or_focus(scope, this, false) {
                rv.set(o);
            } else {
                rv.set(v8::Integer::new(scope, 0).into());
            }
        }
        7 => {
            if let Some((n, _)) = sel_anchor_or_focus(scope, this, true) {
                rv.set(n);
            } else {
                rv.set(v8::null(scope).into());
            }
        }
        8 => {
            if let Some((_, o)) = sel_anchor_or_focus(scope, this, true) {
                rv.set(o);
            } else {
                rv.set(v8::Integer::new(scope, 0).into());
            }
        }
        9 => {
            if !sel_chk(scope, global, this) {
                return;
            }
            let dir = get_prop(scope, this, "_direction")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let out = match dir.as_str() {
                "backwards" => "backward",
                "forwards" => "forward",
                _ => "none",
            };
            rv.set(v8_str(scope, out).into());
        }
        10 => {
            if !sel_chk(scope, global, this) {
                return;
            }
            if let Some(v) = get_prop(scope, this, "anchorNode") {
                rv.set(v);
            }
        }
        11 => {
            if !sel_chk(scope, global, this) {
                return;
            }
            if let Some(v) = get_prop(scope, this, "anchorOffset") {
                rv.set(v);
            }
        }
        12 => {
            if !sel_chk(scope, global, this) {
                return;
            }
            if let Some(v) = get_prop(scope, this, "focusNode") {
                rv.set(v);
            }
        }
        13 => {
            if !sel_chk(scope, global, this) {
                return;
            }
            if let Some(v) = get_prop(scope, this, "focusOffset") {
                rv.set(v);
            }
        }
        _ => {}
    }
}

// Methods data: [sel_raw_slot, op_int]
// 0: _setRange, 1: _inDoc, 2: getComposedRanges, 3: getRangeAt, 4: addRange,
// 5: removeRange, 6: removeAllRanges, 7: empty, 8: collapse, 9: setPosition,
// 10: collapseToStart, 11: collapseToEnd, 12: extend, 13: setBaseAndExtent,
// 14: selectAllChildren, 15: containsNode, 16: deleteFromDocument, 17: toString, 18: modify
unsafe extern "C" fn cb_selection_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let sel_raw = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let op = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let arity_spec = match op {
        3 => Some(("getRangeAt", 1)),
        4 => Some(("addRange", 1)),
        5 => Some(("removeRange", 1)),
        8 => Some(("collapse", 1)),
        9 => Some(("setPosition", 1)),
        12 => Some(("extend", 1)),
        13 => Some(("setBaseAndExtent", 4)),
        14 => Some(("selectAllChildren", 1)),
        15 => Some(("containsNode", 1)),
        _ => None,
    };
    if let Some((mth, min_args)) = arity_spec {
        if !super::finalize_ladders::check_min_args(
            scope,
            args.length(),
            min_args,
            "Selection",
            mth,
        ) {
            return;
        }
    }
    if op >= 2 && !sel_chk(scope, global, this) {
        return;
    }

    match op {
        0 => {
            let dir = args.get(1).to_rust_string_lossy(scope);
            sel_set_range(scope, global, sel_raw, this, args.get(0), &dir);
        }
        1 => {
            let ok = sel_in_doc(scope, this, args.get(0));
            rv.set(v8::Boolean::new(scope, ok).into());
        }
        2 => {
            // getComposedRanges(options)
            if !sel_chk(scope, global, this) {
                return;
            }
            let mut roots: Vec<Local<v8::Object>> = Vec::new();
            let options = args.get(0);
            if !options.is_undefined() && !options.is_null() {
                if !options.is_object() && !options.is_function() {
                    throw_type_error(
                        scope,
                        "Failed to execute 'getComposedRanges' on 'Selection': The provided value is not of type 'GetComposedRangesOptions'.",
                    );
                    return;
                }
                if let Ok(opt_obj) = Local::<v8::Object>::try_from(options) {
                    if let Some(sr) = get_prop(scope, opt_obj, "shadowRoots") {
                        if !sr.is_undefined() {
                            let is_iter = if let Ok(sro) = Local::<v8::Object>::try_from(sr) {
                                let sym: Local<v8::Name> = v8::Symbol::get_iterator(scope).into();
                                sro.get(scope, sym.into())
                                    .map(|v| v.is_function())
                                    .unwrap_or(false)
                            } else {
                                false
                            };
                            if sr.is_null() || !sr.is_object() || !is_iter {
                                throw_type_error(
                                    scope,
                                    "Failed to execute 'getComposedRanges' on 'Selection': Failed to read the 'shadowRoots' property from 'GetComposedRangesOptions': The provided value cannot be converted to a sequence.",
                                );
                                return;
                            }
                            let Some(items) = super::blob_form_d1e::collect_iterable(scope, sr)
                            else {
                                return;
                            };
                            for item in items {
                                if !is_instance_of_global(scope, global, item, "ShadowRoot") {
                                    throw_type_error(
                                        scope,
                                        "Failed to execute 'getComposedRanges' on 'Selection': Failed to read the 'shadowRoots' property from 'GetComposedRangesOptions': Failed to convert value to 'ShadowRoot'.",
                                    );
                                    return;
                                }
                                if let Ok(ro) = Local::<v8::Object>::try_from(item) {
                                    roots.push(ro);
                                }
                            }
                        }
                    }
                }
            }
            let (sc_n, sc_o, ec_n, ec_o) = if let Some(comp) = get_sel_composed(scope, this) {
                comp
            } else {
                let Some(rg) = get_prop(scope, this, "_range")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    rv.set(v8::Array::new(scope, 0).into());
                    return;
                };
                let Some(sn) = get_prop(scope, rg, "startContainer")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    return;
                };
                let so = get_prop(scope, rg, "startOffset")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                let Some(en) = get_prop(scope, rg, "endContainer")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    return;
                };
                let eo = get_prop(scope, rg, "endOffset")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                (sn, so, en, eo)
            };
            let (a_n, a_o) = lift_composed_endpoint(scope, &roots, sc_n, sc_o, false);
            let (b_n, b_o) = lift_composed_endpoint(scope, &roots, ec_n, ec_o, true);
            let Some(sr_ctor) = get_prop(scope, global, "StaticRange")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let init = v8::Object::new(scope);
            let ao_v = v8::Integer::new_from_unsigned(scope, a_o);
            let bo_v = v8::Integer::new_from_unsigned(scope, b_o);
            set_prop(scope, init, "startContainer", a_n.into());
            set_prop(scope, init, "startOffset", ao_v.into());
            set_prop(scope, init, "endContainer", b_n.into());
            set_prop(scope, init, "endOffset", bo_v.into());
            if let Some(sr) = sr_ctor.new_instance(scope, &[init.into()]) {
                let out = v8::Array::new(scope, 1);
                out.set_index(scope, 0, sr.into());
                rv.set(out.into());
            }
        }
        3 => {
            // getRangeAt(i)
            const PRE: &str = "Failed to execute 'getRangeAt' on 'Selection'";
            if !super::value_families::require_args(scope, args.length(), 1, PRE) {
                return;
            }
            let Some(i_f) = super::convert::unsigned_long(scope, args.get(0), PRE) else {
                return;
            };
            let i = i_f as u32;
            let r = get_prop(scope, this, "_range").filter(|v| v.boolean_value(scope));
            if r.is_none() || i != 0 {
                throw_dom_exception(
                    scope,
                    "The index provided is out of range.",
                    "IndexSizeError",
                );
                return;
            }
            rv.set(r.unwrap());
        }
        4 => {
            // addRange(range)
            const PRE: &str = "Failed to execute 'addRange' on 'Selection'";
            if !super::value_families::require_args(scope, args.length(), 1, PRE) {
                return;
            }
            let Some(r) = super::convert::req_iface(scope, global, args.get(0), "Range", PRE, 1)
            else {
                return;
            };
            if get_prop(scope, this, "_range")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                return;
            }
            let sc = get_prop(scope, r, "startContainer").unwrap_or_else(|| v8::null(scope).into());
            let ec = get_prop(scope, r, "endContainer").unwrap_or_else(|| v8::null(scope).into());
            if !sel_in_doc(scope, this, sc) || !sel_in_doc(scope, this, ec) {
                return;
            }
            sel_set_range(scope, global, sel_raw, this, r.into(), "none");
        }
        5 => {
            // removeRange(range)
            const PRE: &str = "Failed to execute 'removeRange' on 'Selection'";
            if !super::value_families::require_args(scope, args.length(), 1, PRE) {
                return;
            }
            let r_val = args.get(0);
            if !is_instance_of_global(scope, global, r_val, "Range") {
                throw_type_error(
                    scope,
                    "Failed to execute 'removeRange' on 'Selection': parameter 1 is not a Range.",
                );
                return;
            }
            let cur = get_prop(scope, this, "_range");
            if cur.map(|c| c.strict_equals(r_val)).unwrap_or(false) {
                let nl = v8::null(scope);
                sel_set_range(scope, global, sel_raw, this, nl.into(), "none");
            } else {
                throw_dom_exception(scope, "The range was not found.", "NotFoundError");
            }
        }
        6 | 7 => {
            // removeAllRanges / empty
            let nl = v8::null(scope);
            sel_set_range(scope, global, sel_raw, this, nl.into(), "none");
        }
        8 | 9 => {
            // collapse / setPosition
            let pre = if op == 8 {
                "Failed to execute 'collapse' on 'Selection'"
            } else {
                "Failed to execute 'setPosition' on 'Selection'"
            };
            if !super::value_families::require_args(scope, args.length(), 1, pre) {
                return;
            }
            let node_v = args.get(0);
            let node_opt = if node_v.is_null_or_undefined() {
                None
            } else {
                let Some(n) = super::convert::req_iface(scope, global, node_v, "Node", pre, 1)
                else {
                    return;
                };
                Some(n)
            };
            let offset = if args.get(1).is_undefined() {
                0
            } else {
                let Some(o_f) = super::convert::unsigned_long(scope, args.get(1), pre) else {
                    return;
                };
                o_f as u32
            };
            let Some(node) = node_opt else {
                let nl = v8::null(scope);
                sel_set_range(scope, global, sel_raw, this, nl.into(), "none");
                return;
            };
            if node_type(scope, node) == 10 {
                throw_dom_exception(
                    scope,
                    "Cannot collapse selection into a DocumentType node.",
                    "InvalidNodeTypeError",
                );
                return;
            }
            if !rng_check_offset(scope, node, offset as f64) {
                return;
            }
            if !sel_in_doc(scope, this, node_v) {
                return;
            }
            let Some(rc) = get_prop(scope, global, "Range")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(r) = rc.new_instance(scope, &[]) else {
                return;
            };
            let ov = v8::Integer::new_from_unsigned(scope, offset);
            let _ = call_method(scope, r, "setStart", &[node.into(), ov.into()]);
            let _ = call_method(scope, r, "setEnd", &[node.into(), ov.into()]);
            sel_set_range(scope, global, sel_raw, this, r.into(), "none");
            focus_editing_host_for(scope, this, node);
        }
        10 | 11 => {
            // collapseToStart / collapseToEnd
            let Some(cur) =
                get_prop(scope, this, "_range").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                throw_dom_exception(
                    scope,
                    "There is no selection to collapse.",
                    "InvalidStateError",
                );
                return;
            };
            let Some(rc) = get_prop(scope, global, "Range")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(r) = rc.new_instance(scope, &[]) else {
                return;
            };
            let (ck, ok) = if op == 10 {
                ("startContainer", "startOffset")
            } else {
                ("endContainer", "endOffset")
            };
            if let (Some(c), Some(o)) = (get_prop(scope, cur, ck), get_prop(scope, cur, ok)) {
                let _ = call_method(scope, r, "setStart", &[c, o]);
                let _ = call_method(scope, r, "setEnd", &[c, o]);
                sel_set_range(scope, global, sel_raw, this, r.into(), "none");
            }
        }
        12 => {
            // extend(node, offset)
            const PRE: &str = "Failed to execute 'extend' on 'Selection'";
            if !super::value_families::require_args(scope, args.length(), 1, PRE) {
                return;
            }
            let node_v = args.get(0);
            let Some(node) = super::convert::req_iface(scope, global, node_v, "Node", PRE, 1)
            else {
                return;
            };
            let offset = if args.get(1).is_undefined() {
                0
            } else {
                let Some(o_f) = super::convert::unsigned_long(scope, args.get(1), PRE) else {
                    return;
                };
                o_f as u32
            };
            if !sel_in_doc(scope, this, node_v) {
                return;
            }
            if !get_prop(scope, this, "_range")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                throw_dom_exception(
                    scope,
                    "There is no selection to extend.",
                    "InvalidStateError",
                );
                return;
            }
            if !rng_check_offset(scope, node, offset as f64) {
                return;
            }
            let Some((an_v, ao_v)) = sel_anchor_or_focus(scope, this, false) else {
                return;
            };
            let Ok(an) = Local::<v8::Object>::try_from(an_v) else {
                return;
            };
            let ao = ao_v.uint32_value(scope).unwrap_or(0);
            let Some(rc) = get_prop(scope, global, "Range")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(r) = rc.new_instance(scope, &[]) else {
                return;
            };
            let ov = v8::Integer::new_from_unsigned(scope, offset);
            if rng_root_nid(scope, global, node) != rng_root_nid(scope, global, an) {
                let _ = call_method(scope, r, "setStart", &[node.into(), ov.into()]);
                let _ = call_method(scope, r, "setEnd", &[node.into(), ov.into()]);
                sel_set_range(scope, global, sel_raw, this, r.into(), "forwards");
                return;
            }
            if rng_cmp(scope, global, an, ao, node, offset) <= 0 {
                let _ = call_method(scope, r, "setStart", &[an_v, ao_v]);
                let _ = call_method(scope, r, "setEnd", &[node.into(), ov.into()]);
                sel_set_range(scope, global, sel_raw, this, r.into(), "forwards");
            } else {
                let _ = call_method(scope, r, "setStart", &[node.into(), ov.into()]);
                let _ = call_method(scope, r, "setEnd", &[an_v, ao_v]);
                sel_set_range(scope, global, sel_raw, this, r.into(), "backwards");
            }
        }
        13 => {
            // setBaseAndExtent(aN, aO, fN, fO)
            const PRE: &str = "Failed to execute 'setBaseAndExtent' on 'Selection'";
            if !super::value_families::require_args(scope, args.length(), 4, PRE) {
                return;
            }
            let an_v = args.get(0);
            let Some(an) = super::convert::req_iface(scope, global, an_v, "Node", PRE, 1) else {
                return;
            };
            let Some(ao_f) = super::convert::unsigned_long(scope, args.get(1), PRE) else {
                return;
            };
            let fn_v = args.get(2);
            let Some(fn_obj) = super::convert::req_iface(scope, global, fn_v, "Node", PRE, 3)
            else {
                return;
            };
            let Some(fo_f) = super::convert::unsigned_long(scope, args.get(3), PRE) else {
                return;
            };
            let ao = ao_f as u32;
            let fo = fo_f as u32;
            if ao > rng_node_length(scope, an) {
                throw_dom_exception(scope, "anchor offset out of range", "IndexSizeError");
                return;
            }
            if fo > rng_node_length(scope, fn_obj) {
                throw_dom_exception(scope, "focus offset out of range", "IndexSizeError");
                return;
            }
            if !sel_in_doc(scope, this, an_v) || !sel_in_doc(scope, this, fn_v) {
                let nl = v8::null(scope);
                sel_set_range(scope, global, sel_raw, this, nl.into(), "none");
                return;
            }
            let Some(rc) = get_prop(scope, global, "Range")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(r) = rc.new_instance(scope, &[]) else {
                return;
            };
            let ao_v = v8::Integer::new_from_unsigned(scope, ao);
            let fo_v = v8::Integer::new_from_unsigned(scope, fo);
            let cross_tree = rng_root_nid(scope, global, an) != rng_root_nid(scope, global, fn_obj);
            let cmp = if cross_tree {
                shadow_including_cmp(scope, global, an, ao, fn_obj, fo)
            } else {
                rng_cmp(scope, global, an, ao, fn_obj, fo)
            };
            let (sn, so, sn_v, so_v, en, eo, en_v, eo_v, dir) = if cmp <= 0 {
                (an, ao, an_v, ao_v, fn_obj, fo, fn_v, fo_v, "forwards")
            } else {
                (fn_obj, fo, fn_v, fo_v, an, ao, an_v, ao_v, "backwards")
            };
            let _ = call_method(scope, r, "setStart", &[sn_v, so_v.into()]);
            let _ = call_method(scope, r, "setEnd", &[en_v, eo_v.into()]);
            sel_set_range(scope, global, sel_raw, this, r.into(), dir);
            if cross_tree {
                set_sel_composed(scope, this, sn, so, en, eo);
                if let Some(wm) = sel_raw {
                    let raw = v8::Array::new(scope, 4);
                    raw.set_index(scope, 0, an_v);
                    raw.set_index(scope, 1, ao_v.into());
                    raw.set_index(scope, 2, fn_v);
                    raw.set_index(scope, 3, fo_v.into());
                    wm_set(scope, wm, this.into(), raw.into());
                }
            }
        }
        14 => {
            // selectAllChildren(node) — W3C Selection spec uses childNodes.length (0 for CharacterData).
            const PRE: &str = "Failed to execute 'selectAllChildren' on 'Selection'";
            let Some(node) = super::convert::req_node_arg(scope, global, &args, PRE) else {
                return;
            };
            let node_v: Local<v8::Value> = node.into();
            if node_type(scope, node) == 10 {
                throw_dom_exception(
                    scope,
                    "cannot selectAllChildren of a DocumentType",
                    "InvalidNodeTypeError",
                );
                return;
            }
            if !sel_in_doc(scope, this, node_v) {
                return;
            }
            let len = get_prop(scope, node, "childNodes")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|cn| get_prop(scope, cn, "length"))
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let Some(rc) = get_prop(scope, global, "Range")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return;
            };
            let Some(r) = rc.new_instance(scope, &[]) else {
                return;
            };
            let z = v8::Integer::new(scope, 0);
            let lv = v8::Integer::new_from_unsigned(scope, len);
            let _ = call_method(scope, r, "setStart", &[node_v, z.into()]);
            let _ = call_method(scope, r, "setEnd", &[node_v, lv.into()]);
            sel_set_range(scope, global, sel_raw, this, r.into(), "forwards");
        }
        15 => {
            // containsNode(node, allowPartial)
            const PRE: &str = "Failed to execute 'containsNode' on 'Selection'";
            let Some(node) = super::convert::req_node_arg(scope, global, &args, PRE) else {
                return;
            };
            let allow_partial = args.get(1).boolean_value(scope);
            let Some(r) =
                get_prop(scope, this, "_range").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            let Some(sc) = get_prop(scope, r, "startContainer")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            if !is_in_flattened_tree(scope, node) {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            if rng_root_nid(scope, global, node) != rng_root_nid(scope, global, sc) {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            let Some(ec) = get_prop(scope, r, "endContainer")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            };
            let so = get_prop(scope, r, "startOffset")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let eo = get_prop(scope, r, "endOffset")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let len = rng_node_length(scope, node);
            let hit = if allow_partial {
                rng_cmp(scope, global, node, len, sc, so) > 0
                    && rng_cmp(scope, global, node, 0, ec, eo) < 0
            } else {
                let (mut eff_sc, mut eff_so) = (sc, so);
                for _ in 0..64 {
                    if node_type(scope, eff_sc) != 1 {
                        break;
                    }
                    let Some(kids) = get_prop(scope, eff_sc, "childNodes")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        break;
                    };
                    let klen = get_prop(scope, kids, "length")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    if klen == 0 || eff_so >= klen {
                        break;
                    }
                    let Some(ch) = kids
                        .get_index(scope, eff_so)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        break;
                    };
                    eff_sc = ch;
                    eff_so = 0;
                }
                let (mut eff_ec, mut eff_eo) = (ec, eo);
                for _ in 0..64 {
                    if node_type(scope, eff_ec) != 1 || eff_eo == 0 {
                        break;
                    }
                    let Some(kids) = get_prop(scope, eff_ec, "childNodes")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        break;
                    };
                    let klen = get_prop(scope, kids, "length")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    if klen == 0 || eff_eo > klen {
                        break;
                    }
                    let Some(ch) = kids
                        .get_index(scope, eff_eo - 1)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        break;
                    };
                    eff_ec = ch;
                    eff_eo = rng_node_length(scope, eff_ec);
                }
                if is_text_node(scope, node) {
                    rng_cmp(scope, global, eff_sc, eff_so, node, 0) <= 0
                        && rng_cmp(scope, global, node, len, eff_ec, eff_eo) <= 0
                } else {
                    rng_cmp(scope, global, eff_sc, eff_so, node, 0) < 0
                        && rng_cmp(scope, global, node, len, eff_ec, eff_eo) < 0
                }
            };
            rv.set(v8::Boolean::new(scope, hit).into());
        }
        16 => {
            // deleteFromDocument()
            if let Some(r) =
                get_prop(scope, this, "_range").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, r, "deleteContents", &[]);
            }
        }
        17 => {
            // toString()
            let Some(r) =
                get_prop(scope, this, "_range").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8_str(scope, "").into());
                return;
            };
            let target = sel_raw
                .and_then(|wm| sel_cross_tree_range(scope, global, wm, this))
                .unwrap_or(r);
            let s = sel_plain_text(scope, global, target);
            rv.set(v8_str(scope, &s).into());
        }
        18 => {
            // modify(alter, direction, granularity)
            const PRE: &str = "Failed to execute 'modify' on 'Selection'";
            let alter = if args.get(0).is_undefined() {
                String::new()
            } else {
                let Some(s) = super::convert::dom_string(scope, args.get(0), PRE) else {
                    return;
                };
                s
            };
            let dir = if args.get(1).is_undefined() {
                String::new()
            } else {
                let Some(s) = super::convert::dom_string(scope, args.get(1), PRE) else {
                    return;
                };
                s
            };
            let gran = if args.get(2).is_undefined() {
                String::new()
            } else {
                let Some(s) = super::convert::dom_string(scope, args.get(2), PRE) else {
                    return;
                };
                s
            };
            let alter_lc = alter.to_ascii_lowercase();
            let dir_lc = dir.to_ascii_lowercase();
            let gran_lc = gran.to_ascii_lowercase();
            if let Some((fn_v, fo_v)) = sel_anchor_or_focus(scope, this, true) {
                if let Ok(fn_obj) = Local::<v8::Object>::try_from(fn_v) {
                    let cur_off = fo_v.uint32_value(scope).unwrap_or(0);
                    super::range_d1n::sel_modify_impl(
                        scope, global, this, fn_obj, cur_off, &alter_lc, &dir_lc, &gran_lc,
                    );
                }
            }
        }
        _ => {}
    }
}

fn selection_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc_val: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let Ok(doc) = Local::<v8::Object>::try_from(doc_val) else {
        return v8::null(scope).into();
    };
    if let Some(existing) = get_prop(scope, doc, "_selection") {
        if existing.boolean_value(scope) {
            return existing;
        }
    }
    if let Some(inst) = mint_selection(scope, global, doc.into()) {
        set_prop(scope, doc, "_selection", inst.into());
        return inst.into();
    }
    v8::null(scope).into()
}

unsafe extern "C" fn cb_selection_for(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let out = selection_for(scope, global, args.get(0));
    rv.set(out);
}

unsafe extern "C" fn cb_get_selection(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let is_win = this.strict_equals(global.into())
        || super::iframe_proxy_d1n::unwrap_window_proxy_el(scope, global, this).is_some()
        || get_prop(scope, this, "_isIframeWin").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, this, "frameElement").is_some_and(|v| v.is_object() && !v.is_null());
    if !is_win {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let doc = get_prop(scope, this, "document")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, global, "document"))
        .unwrap_or_else(|| v8::null(scope).into());
    let out = selection_for(scope, global, doc);
    rv.set(out);
}

pub(super) unsafe extern "C" fn cb_doc_get_selection_v2(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let is_doc = get_prop(scope, global, "document").is_some_and(|d| d.strict_equals(this.into()))
        || (is_instance_of_global(scope, global, this.into(), "Document")
            && crate::dom_wrapper::dom_node_nid(scope, this).is_some())
        || get_prop(scope, this, "_iframeEl").is_some_and(|v| v.is_object() && !v.is_null());
    if !is_doc {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    let has_view = get_prop(scope, this, "defaultView").is_some_and(|v| !v.is_null_or_undefined());
    if !has_view {
        rv.set(v8::null(scope).into());
        return;
    }
    let out = selection_for(scope, global, this.into());
    rv.set(out);
}

fn def_sel_getter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    proto: Local<v8::Object>,
    name: &str,
    op: i32,
) {
    let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let dv = v8::Integer::new(scope, op);
    let gn = format!("get {name}");
    if let Some(gf) = make_native_fn(scope, cb_selection_getter, &gn, 0, Some(dv.into())) {
        let desc = v8::Object::new(scope);
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, desc, "get", gf.into());
        set_prop(scope, desc, "enumerable", tr.into());
        set_prop(scope, desc, "configurable", tr.into());
        let k = v8_str(scope, name);
        let _ = call_method(
            scope,
            obj_ctor,
            "defineProperty",
            &[proto.into(), k.into(), desc.into()],
        );
    }
}

pub fn install_range_selection(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    install_range_and_static_range(scope, global);
    super::range_mut_d1n::install_range_mutations(scope, global);

    let Some(sel_raw) = new_weak_map(scope, global) else {
        return;
    };

    if let Some((ctor, proto)) = build_iface(scope, global, "Selection", 0, cb_selection_ctor, None)
    {
        for (name, op) in [
            ("rangeCount", 0),
            ("isCollapsed", 1),
            ("type", 2),
            ("_anchor", 3),
            ("_focus", 4),
            ("anchorNode", 5),
            ("anchorOffset", 6),
            ("focusNode", 7),
            ("focusOffset", 8),
            ("direction", 9),
            ("baseNode", 10),
            ("baseOffset", 11),
            ("extentNode", 12),
            ("extentOffset", 13),
        ] {
            def_sel_getter(scope, global, proto, name, op);
        }
        let methods: [(&str, i32, i32); 19] = [
            ("_setRange", 2, 0),
            ("_inDoc", 1, 1),
            ("getComposedRanges", 0, 2),
            ("getRangeAt", 1, 3),
            ("addRange", 1, 4),
            ("removeRange", 1, 5),
            ("removeAllRanges", 0, 6),
            ("empty", 0, 7),
            ("collapse", 1, 8),
            ("setPosition", 1, 9),
            ("collapseToStart", 0, 10),
            ("collapseToEnd", 0, 11),
            ("extend", 1, 12),
            ("setBaseAndExtent", 4, 13),
            ("selectAllChildren", 1, 14),
            ("containsNode", 1, 15),
            ("deleteFromDocument", 0, 16),
            ("toString", 0, 17),
            ("modify", 0, 18),
        ];
        for (name, len, op) in methods {
            let cfg = v8::Array::new(scope, 2);
            cfg.set_index(scope, 0, sel_raw.into());
            let ov = v8::Integer::new(scope, op);
            cfg.set_index(scope, 1, ov.into());
            let slot = alloc_patch_slot(scope, global, cfg.into());
            if let Some(f) = make_native_fn(scope, cb_selection_method, name, len, Some(slot)) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
                if matches!(op, 3..=5 | 8..=9 | 12..=15) {
                    super::finalize_ladders::mark_self_arity(
                        scope,
                        f,
                        "Selection",
                        name,
                        len as u8,
                        false,
                    );
                }
            }
        }
        seal_iface(scope, ctor, proto);
        crate::dom_wrapper::attach_plain_allocator(scope, proto);
        crate::dom_wrapper::store_priv_proto(scope, global, b"diting::selectionProto", proto);
        let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
    }

    if let Some(sf) = make_native_fn(scope, cb_selection_for, "_selectionFor", 1, None) {
        install_hidden_val(scope, global, "_selectionFor", sf.into());
    }
    if let Some(gs) = make_native_fn(scope, cb_get_selection, "getSelection", 0, None) {
        let _ = call_global(scope, global, "_markNative", &[gs.into()]);
        set_prop(scope, global, "getSelection", gs.into());
    }
}
