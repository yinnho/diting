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
};
use super::selection_text_d1n::{is_text_node, node_type, sel_cross_tree_range, sel_plain_text};
use super::value_families::{build_iface, call_method, is_instance_of_global, seal_iface};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn selection_d1n_external_refs() -> [RawCb; 5] {
    [
        cb_selection_ctor,
        cb_selection_getter,
        cb_selection_method,
        cb_selection_for,
        cb_get_selection,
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
    let ds = v8_str(scope, dir);
    set_prop(scope, this, "_direction", ds.into());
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

unsafe extern "C" fn cb_selection_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let mint = get_prop(scope, global, "__diting_ctorMint");
    let has_mint = args.is_construct_call()
        && mint.is_some_and(|m| !m.is_undefined() && args.get(1).strict_equals(m));
    if !has_mint {
        throw_type_error(
            scope,
            "Failed to construct 'Selection': Illegal constructor",
        );
        return;
    }
    let this = args.this();
    let nl = v8::null(scope);
    let none = v8_str(scope, "none");
    set_prop(scope, this, "_doc", args.get(0));
    set_prop(scope, this, "_range", nl.into());
    set_prop(scope, this, "_direction", none.into());
    let _ = call_global(scope, global, "__hideOwn", &[this.into()]);
    rv.set(this.into());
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

fn lift_composed_endpoint<'s>(
    sc: &mut v8::PinScope<'s, '_>,
    roots: &[Local<'_, v8::Object>],
    mut node: Local<'s, v8::Object>,
    mut offset: u32,
    end: bool,
) -> (Local<'s, v8::Object>, u32) {
    for _ in 0..64 {
        let has_grn = get_prop(sc, node, "getRootNode")
            .map(|v| v.is_function())
            .unwrap_or(false);
        if !has_grn {
            break;
        }
        let Some(root) = call_method(sc, node, "getRootNode", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        if node_type(sc, root) != 11 {
            break;
        }
        let Some(host) =
            get_prop(sc, root, "host").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        if roots.iter().any(|r| r.strict_equals(root.into())) {
            break;
        }
        let Some(par) =
            get_prop(sc, host, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        let mut idx: i32 = -1;
        if let Some(kids) =
            get_prop(sc, par, "childNodes").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let len = get_prop(sc, kids, "length")
                .and_then(|v| v.uint32_value(sc))
                .unwrap_or(0);
            for k in 0..len {
                if let Some(ch) = kids.get_index(sc, k) {
                    if ch.strict_equals(host.into()) {
                        idx = k as i32;
                        break;
                    }
                }
            }
        }
        node = par;
        offset = (idx + if end { 1 } else { 0 }) as u32;
    }
    (node, offset)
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
            let Some(rg) =
                get_prop(scope, this, "_range").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Array::new(scope, 0).into());
                return;
            };
            let Some(sc_n) = get_prop(scope, rg, "startContainer")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let sc_o = get_prop(scope, rg, "startOffset")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let Some(ec_n) = get_prop(scope, rg, "endContainer")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let ec_o = get_prop(scope, rg, "endOffset")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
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
            if rng_cmp(scope, global, an, ao, fn_obj, fo) <= 0 {
                let _ = call_method(scope, r, "setStart", &[an_v, ao_v.into()]);
                let _ = call_method(scope, r, "setEnd", &[fn_v, fo_v.into()]);
                sel_set_range(scope, global, sel_raw, this, r.into(), "forwards");
            } else {
                let _ = call_method(scope, r, "setStart", &[fn_v, fo_v.into()]);
                let _ = call_method(scope, r, "setEnd", &[an_v, ao_v.into()]);
                sel_set_range(scope, global, sel_raw, this, r.into(), "backwards");
            }
            if rng_root_nid(scope, global, an) != rng_root_nid(scope, global, fn_obj) {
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
                    super::selection_text_d1n::sel_modify_impl(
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
    if let Some(ctor) =
        get_prop(scope, global, "Selection").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mint = get_prop(scope, global, "__diting_ctorMint")
            .unwrap_or_else(|| v8::undefined(scope).into());
        if let Some(inst) = ctor.new_instance(scope, &[doc.into(), mint]) {
            set_prop(scope, doc, "_selection", inst.into());
            return inst.into();
        }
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
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let doc = get_prop(scope, global, "document").unwrap_or_else(|| v8::null(scope).into());
    let out = selection_for(scope, global, doc);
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
            }
        }
        seal_iface(scope, ctor, proto);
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
        super::convert::throw_type_error(scope, &msg);
        return None;
    }
    if !super::value_families::is_instance_of_global(scope, global, v, "Node") {
        let msg = format!(
            "Failed to construct 'StaticRange': Failed to read the '{name}' property from 'StaticRangeInit': Failed to convert value to 'Node'."
        );
        super::convert::throw_type_error(scope, &msg);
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
        super::convert::throw_type_error(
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
    let et = super::range_d1n::node_type(scope, ec);
    let st = super::range_d1n::node_type(scope, sc);
    if et == 10 || et == 2 || st == 10 || st == 2 {
        super::convert::throw_dom_exception(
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
            super::convert::throw_type_error(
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
        if super::range_d1n::node_type(scope, c) == 1 {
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
pub(super) fn bidi_visual_char_step(
    units: &[u16],
    cur_off: u32,
    go_right: bool,
    base_rtl: bool,
) -> Option<u32> {
    let n = units.len();
    if n == 0 {
        return None;
    }
    let has_rtl = units.iter().any(|&u| is_rtl_codeunit(u));
    if !has_rtl {
        return if go_right {
            (cur_off < n as u32).then_some(cur_off + 1)
        } else {
            (cur_off > 0).then_some(cur_off - 1)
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
    let mut pos: Option<usize> = None;
    for k in 0..=n {
        let left_match = k > 0 && vis[k - 1].1 == cur_off;
        let right_match = k < n && vis[k].0 == cur_off;
        if left_match && right_match {
            pos = Some(k);
            break;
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
        (k < n).then(|| vis[k].1)
    } else {
        (k > 0).then(|| vis[k - 1].0)
    }
}
