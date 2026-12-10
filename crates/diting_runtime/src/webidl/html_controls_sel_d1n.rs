//! Native WebIDL `HTMLSelectElement`/`HTMLOptionElement`/`HTMLLabelElement`/selection helpers (Phase D1n-2).
//! Split partner of `html_controls_d1n.rs`.

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::finalize_window::RawCb;
use super::html_controls_d1n::ops_obj;
use super::value_families::call_method;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(crate) fn html_controls_sel_d1n_external_refs() -> [RawCb; 3] {
    [cb_select_opt_acc, cb_text_sel_acc, cb_option_factory]
}

fn sync_select_after_add(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    select_el: Local<'_, v8::Object>,
    added_item: Local<'_, v8::Value>,
) {
    let Ok(item_obj) = Local::<v8::Object>::try_from(added_item) else {
        return;
    };
    let ln = get_prop(scope, item_obj, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let item_sel = ln == "option"
        && get_prop(scope, item_obj, "selected").is_some_and(|v| v.boolean_value(scope));
    if item_sel {
        let mk = v8_str(scope, "multiple");
        let mult = call_method(scope, select_el, "hasAttribute", &[mk.into()])
            .is_some_and(|v| v.boolean_value(scope));
        if !mult {
            let ok = v8_str(scope, "option");
            if let Some(sibs) = call_method(scope, select_el, "querySelectorAll", &[ok.into()])
                .and_then(|x| Local::<v8::Object>::try_from(x).ok())
            {
                let len = get_prop(scope, sibs, "length")
                    .and_then(|x| x.uint32_value(scope))
                    .unwrap_or(0);
                let fl = v8::Boolean::new(scope, false);
                let ops = ops_obj(scope, global);
                for i in 0..len {
                    if let Some(s) = sibs
                        .get_index(scope, i)
                        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                    {
                        if !s.strict_equals(item_obj.into()) {
                            set_prop(scope, s, "_selected", fl.into());
                            if let (Some(o), Some(snid)) = (ops, get_prop(scope, s, "_nid")) {
                                let _ = call_method(
                                    scope,
                                    o,
                                    "op_set_live_checked",
                                    &[snid, fl.into()],
                                );
                            }
                        }
                    }
                }
            }
        }
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, select_el, "_selEmpty", fl.into());
    }
    let _ = call_global(scope, global, "_mirrorSelectLabel", &[select_el.into()]);
}

pub(super) unsafe extern "C" fn cb_select_opt_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            let ok = v8_str(scope, "option");
            if let Some(list) = call_method(scope, this, "querySelectorAll", &[ok.into()]) {
                let kind = v8_str(scope, "options");
                if let Some(col) = call_global(
                    scope,
                    global,
                    "__diting_mkCollection",
                    &[list, kind.into(), this.into()],
                ) {
                    rv.set(col);
                }
            }
        }
        1 => {
            let item = args.get(0);
            let before = if args.length() >= 2 {
                args.get(1)
            } else {
                v8::null(scope).into()
            };
            let ok_item = Local::<v8::Object>::try_from(item)
                .ok()
                .map(|o| {
                    let nt = get_prop(scope, o, "nodeType")
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0);
                    let ln = get_prop(scope, o, "localName")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    nt == 1 && (ln == "option" || ln == "optgroup")
                })
                .unwrap_or(false);
            if !ok_item {
                throw_type_error(
                    scope,
                    "Failed to execute 'add' on 'HTMLSelectElement': parameter 1 is not of type 'HTMLOptionElement' or 'HTMLOptGroupElement'.",
                );
                return;
            }
            if before.is_null() || before.is_undefined() {
                let _ = call_method(scope, this, "appendChild", &[item]);
                sync_select_after_add(scope, global, this, item);
                return;
            }
            if let Ok(before_obj) = Local::<v8::Object>::try_from(before) {
                let is_elem = get_prop(scope, before_obj, "nodeType")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0)
                    == 1;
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
                        return;
                    }
                    if before.strict_equals(item) {
                        return;
                    }
                    let parent = get_prop(scope, before_obj, "parentNode")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .unwrap_or(this);
                    let _ = call_method(scope, parent, "insertBefore", &[item, before]);
                    sync_select_after_add(scope, global, this, item);
                    return;
                }
            }
            let Some(idx) = before.int32_value(scope) else {
                return;
            };
            if idx < 0 {
                let _ = call_method(scope, this, "appendChild", &[item]);
                sync_select_after_add(scope, global, this, item);
                return;
            }
            let ref_el = get_prop(scope, this, "options")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|opts| opts.get_index(scope, idx as u32))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope));
            if let Some(ref_v) = ref_el {
                if ref_v.strict_equals(item) {
                    return;
                }
                let parent = Local::<v8::Object>::try_from(ref_v)
                    .ok()
                    .and_then(|o| get_prop(scope, o, "parentNode"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap_or(this);
                let _ = call_method(scope, parent, "insertBefore", &[item, ref_v]);
            } else {
                let _ = call_method(scope, this, "appendChild", &[item]);
            }
            sync_select_after_add(scope, global, this, item);
        }
        2 => {
            if let Some(opts) =
                get_prop(scope, this, "options").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, opts, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(opt) = opts
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if get_prop(scope, opt, "selected")
                            .map(|v| v.boolean_value(scope))
                            .unwrap_or(false)
                        {
                            rv.set(v8::Integer::new_from_unsigned(scope, i).into());
                            return;
                        }
                    }
                }
                let mk = v8_str(scope, "multiple");
                let mult = call_method(scope, this, "hasAttribute", &[mk.into()])
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
                let sel_empty = get_prop(scope, this, "_selEmpty").is_some_and(|v| v.is_true());
                rv.set(
                    v8::Integer::new(
                        scope,
                        if len > 0 && !mult && !sel_empty {
                            0
                        } else {
                            -1
                        },
                    )
                    .into(),
                );
            }
        }
        3 => {
            let Some(target_idx) = args.get(0).int32_value(scope) else {
                return;
            };
            let mut matched = false;
            if let Some(opts) =
                get_prop(scope, this, "options").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, opts, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                let ops = ops_obj(scope, global);
                for i in 0..len {
                    if let Some(opt) = opts
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let sel = target_idx >= 0 && (target_idx as u32) == i;
                        if sel {
                            matched = true;
                        }
                        let bv = v8::Boolean::new(scope, sel);
                        set_prop(scope, opt, "_selected", bv.into());
                        if let (Some(o), Some(nid)) = (ops, get_prop(scope, opt, "_nid")) {
                            let _ = call_method(scope, o, "op_set_live_checked", &[nid, bv.into()]);
                        }
                    }
                }
            }
            let emp_v = v8::Boolean::new(scope, !matched);
            set_prop(scope, this, "_selEmpty", emp_v.into());
            let _ = call_global(scope, global, "_mirrorSelectLabel", &[this.into()]);
        }
        4 => {
            let filtered = v8::Array::new(scope, 0);
            let mut k = 0u32;
            if let Some(opts) =
                get_prop(scope, this, "options").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, opts, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                for i in 0..len {
                    if let Some(opt) = opts
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if get_prop(scope, opt, "selected")
                            .map(|v| v.boolean_value(scope))
                            .unwrap_or(false)
                        {
                            filtered.set_index(scope, k, opt.into());
                            k += 1;
                        }
                    }
                }
                if k == 0 && len > 0 {
                    let mk = v8_str(scope, "multiple");
                    let mult = call_method(scope, this, "hasAttribute", &[mk.into()])
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    let sel_empty = get_prop(scope, this, "_selEmpty").is_some_and(|v| v.is_true());
                    let sz = get_prop(scope, this, "size")
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0);
                    if !mult && !sel_empty && sz <= 1 {
                        let dk = v8_str(scope, "disabled");
                        let mut pick: Option<Local<v8::Object>> = None;
                        for i in 0..len {
                            if let Some(opt) = opts
                                .get_index(scope, i)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                let dis = call_method(scope, opt, "hasAttribute", &[dk.into()])
                                    .is_some_and(|v| v.boolean_value(scope));
                                if !dis {
                                    pick = Some(opt);
                                    break;
                                }
                            }
                        }
                        if pick.is_none() {
                            pick = opts
                                .get_index(scope, 0)
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                        }
                        if let Some(opt) = pick {
                            filtered.set_index(scope, 0, opt.into());
                        }
                    }
                }
            }
            if let Some(col) =
                call_global(scope, global, "__diting_mkCollection", &[filtered.into()])
            {
                rv.set(col);
            }
        }
        5 => {
            let ok = v8_str(scope, "option");
            if let Some(opts) = call_method(scope, this, "querySelectorAll", &[ok.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, opts, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                let vk = v8_str(scope, "value");
                for i in 0..len {
                    if let Some(opt) = opts
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if get_prop(scope, opt, "selected")
                            .map(|v| v.boolean_value(scope))
                            .unwrap_or(false)
                        {
                            let av = call_method(scope, opt, "getAttribute", &[vk.into()]);
                            if let Some(a) = av {
                                if !a.is_null() {
                                    rv.set(a);
                                    return;
                                }
                            }
                            if let Some(tc) = get_prop(scope, opt, "textContent") {
                                rv.set(tc);
                            }
                            return;
                        }
                    }
                }
                let mk = v8_str(scope, "multiple");
                let mult = call_method(scope, this, "hasAttribute", &[mk.into()])
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
                let sel_empty = get_prop(scope, this, "_selEmpty").is_some_and(|v| v.is_true());
                if len > 0 && !mult && !sel_empty {
                    if let Some(opt0) = opts
                        .get_index(scope, 0)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let av = call_method(scope, opt0, "getAttribute", &[vk.into()]);
                        if let Some(a) = av {
                            if !a.is_null() {
                                rv.set(a);
                                return;
                            }
                        }
                        if let Some(tc) = get_prop(scope, opt0, "textContent") {
                            rv.set(tc);
                            return;
                        }
                    }
                }
            }
            rv.set(v8_str(scope, "").into());
        }
        6 => {
            let Some(wanted_js) = args.get(0).to_string(scope) else {
                return;
            };
            let wanted = wanted_js.to_rust_string_lossy(scope);
            let ok = v8_str(scope, "option");
            let mut matched = false;
            if let Some(opts) = call_method(scope, this, "querySelectorAll", &[ok.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let len = get_prop(scope, opts, "length")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                let vk = v8_str(scope, "value");
                for i in 0..len {
                    if let Some(opt) = opts
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let opt_val = call_method(scope, opt, "getAttribute", &[vk.into()])
                            .filter(|v| !v.is_null())
                            .or_else(|| get_prop(scope, opt, "textContent"))
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let sel = !matched && opt_val == wanted;
                        if sel {
                            matched = true;
                        }
                        let eq = v8::Boolean::new(scope, sel);
                        set_prop(scope, opt, "selected", eq.into());
                    }
                }
            }
            let emp_v = v8::Boolean::new(scope, !matched);
            set_prop(scope, this, "_selEmpty", emp_v.into());
            let _ = call_global(scope, global, "_mirrorSelectLabel", &[this.into()]);
        }
        7 => {
            if let Some(tc) = get_prop(scope, this, "textContent") {
                rv.set(tc);
            }
        }
        8 => {
            set_prop(scope, this, "textContent", args.get(0));
        }
        9 => {
            let vk = v8_str(scope, "value");
            if let Some(a) = call_method(scope, this, "getAttribute", &[vk.into()]) {
                if !a.is_null() {
                    rv.set(a);
                    return;
                }
            }
            if let Some(tc) = get_prop(scope, this, "textContent") {
                rv.set(tc);
            }
        }
        10 => {
            let s = args.get(0).to_rust_string_lossy(scope);
            let vk = v8_str(scope, "value");
            let sv = v8_str(scope, &s);
            let _ = call_method(scope, this, "setAttribute", &[vk.into(), sv.into()]);
        }
        11 => {
            if let Some(s) = get_prop(scope, this, "_selected") {
                if !s.is_undefined() {
                    rv.set(s);
                    return;
                }
            }
            let sk = v8_str(scope, "selected");
            let has = call_method(scope, this, "hasAttribute", &[sk.into()])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, has).into());
        }
        12 => {
            let v = args.get(0).boolean_value(scope);
            let nid = get_prop(scope, this, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
            let ops = ops_obj(scope, global);
            let sel_parent = ops
                .and_then(|o| {
                    let sk = v8_str(scope, "select");
                    call_method(scope, o, "op_ancestor_local_name", &[nid, sk.into()])
                })
                .and_then(|a| a.int32_value(scope))
                .filter(|&a| a >= 0)
                .and_then(|a| {
                    let av = v8::Integer::new(scope, a);
                    call_global(scope, global, "_wrap", &[av.into()])
                })
                .and_then(|p| Local::<v8::Object>::try_from(p).ok());
            if v {
                if let Some(p) = sel_parent {
                    let mk = v8_str(scope, "multiple");
                    let mult = call_method(scope, p, "hasAttribute", &[mk.into()])
                        .map(|x| x.boolean_value(scope))
                        .unwrap_or(false);
                    if !mult {
                        let ok = v8_str(scope, "option");
                        if let Some(sibs) = call_method(scope, p, "querySelectorAll", &[ok.into()])
                            .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                        {
                            let len = get_prop(scope, sibs, "length")
                                .and_then(|x| x.uint32_value(scope))
                                .unwrap_or(0);
                            let fl = v8::Boolean::new(scope, false);
                            for i in 0..len {
                                if let Some(s) = sibs
                                    .get_index(scope, i)
                                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                                {
                                    if !s.strict_equals(this.into()) {
                                        set_prop(scope, s, "_selected", fl.into());
                                        if let (Some(o), Some(snid)) =
                                            (ops, get_prop(scope, s, "_nid"))
                                        {
                                            let _ = call_method(
                                                scope,
                                                o,
                                                "op_set_live_checked",
                                                &[snid, fl.into()],
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let sk = v8_str(scope, "_selected");
            let bv = v8::Boolean::new(scope, v);
            let _ = call_global(scope, global, "__def", &[this.into(), sk.into(), bv.into()]);
            if let Some(o) = ops {
                let _ = call_method(scope, o, "op_set_live_checked", &[nid, bv.into()]);
            }
            if let Some(p) = sel_parent {
                if v {
                    let fl = v8::Boolean::new(scope, false);
                    set_prop(scope, p, "_selEmpty", fl.into());
                }
                let _ = call_global(scope, global, "_mirrorSelectLabel", &[p.into()]);
            }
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
            if let Some(c) = call_global(scope, global, "_labeledControl", &[this.into()]) {
                rv.set(c);
            }
        }
        16 => {
            let empty = v8::Array::new(scope, 0);
            let kind = v8_str(scope, "collection");
            let ok = v8_str(scope, "option");
            if let Some(col) = call_global(
                scope,
                global,
                "__diting_mkCollection",
                &[empty.into(), kind.into(), this.into(), ok.into()],
            ) {
                rv.set(col);
            }
        }
        _ => {}
    }
}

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

fn wm_get_u32(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    el: Local<'_, v8::Object>,
) -> Option<u32> {
    let wm = get_prop(scope, global, name).and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let v = call_method(scope, wm, "get", &[el.into()])?;
    if v.is_undefined() || v.is_null() {
        None
    } else {
        v.uint32_value(scope)
    }
}

fn wm_set_u32(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    el: Local<'_, v8::Object>,
    val: u32,
) {
    if let Some(wm) =
        get_prop(scope, global, name).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let vv = v8::Integer::new_from_unsigned(scope, val);
        let _ = call_method(scope, wm, "set", &[el.into(), vv.into()]);
    }
}

fn slice_utf16(s: &str, start: usize, end: Option<usize>) -> String {
    let u: Vec<u16> = s.encode_utf16().collect();
    let a = start.min(u.len());
    let b = end.map(|e| e.min(u.len())).unwrap_or(u.len());
    if a >= b {
        String::new()
    } else {
        String::from_utf16_lossy(&u[a..b])
    }
}

fn is_text_entry(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    call_global(scope, global, "_ns_isTextEntry", &[this.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

// Text-entry selection accessors & methods:
// 0=get selectionStart, 1=set selectionStart, 2=get selectionEnd, 3=set selectionEnd,
// 4=get selectionDirection, 5=set selectionDirection, 6=setSelectionRange,
// 7=setRangeText, 8=select
pub(super) unsafe extern "C" fn cb_text_sel_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            if !is_text_entry(scope, global, this) {
                rv.set(v8::null(scope).into());
                return;
            }
            let v = wm_get_u32(scope, global, "_ns_selectionStart", this).unwrap_or(0);
            rv.set(v8::Integer::new_from_unsigned(scope, v).into());
        }
        1 => {
            if !is_text_entry(scope, global, this) {
                throw_sel_type_err(scope, this, "selectionStart");
                return;
            }
            let len = get_prop(scope, this, "value")
                .filter(|v| !v.is_null() && !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope).encode_utf16().count() as u32)
                .unwrap_or(0);
            let v = args.get(0);
            let n = if v.is_null() || v.is_undefined() {
                0
            } else {
                let Some(u) = v.uint32_value(scope) else {
                    return;
                };
                u
            };
            let clamped = n.min(len);
            let cur_end = wm_get_u32(scope, global, "_ns_selectionEnd", this).unwrap_or(0);
            wm_set_u32(scope, global, "_ns_selectionStart", this, clamped);
            if cur_end < clamped {
                wm_set_u32(scope, global, "_ns_selectionEnd", this, clamped);
            }
            let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
        }
        2 => {
            if !is_text_entry(scope, global, this) {
                rv.set(v8::null(scope).into());
                return;
            }
            let v = wm_get_u32(scope, global, "_ns_selectionEnd", this).unwrap_or(0);
            rv.set(v8::Integer::new_from_unsigned(scope, v).into());
        }
        3 => {
            if !is_text_entry(scope, global, this) {
                throw_sel_type_err(scope, this, "selectionEnd");
                return;
            }
            let len = get_prop(scope, this, "value")
                .filter(|v| !v.is_null() && !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope).encode_utf16().count() as u32)
                .unwrap_or(0);
            let v = args.get(0);
            let n = if v.is_null() || v.is_undefined() {
                0
            } else {
                let Some(u) = v.uint32_value(scope) else {
                    return;
                };
                u
            };
            wm_set_u32(scope, global, "_ns_selectionEnd", this, n.min(len));
            let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
        }
        4 => {
            if let Some(wm) = get_prop(scope, global, "_ns_selectionDir")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(v) = call_method(scope, wm, "get", &[this.into()]) {
                    if !v.is_undefined() && !v.is_null() {
                        rv.set(v);
                        return;
                    }
                }
            }
            rv.set(v8_str(scope, "none").into());
        }
        5 => {
            let s = args.get(0).to_rust_string_lossy(scope);
            let dir = if s == "forward" || s == "backward" {
                s.as_str()
            } else {
                "none"
            };
            if let Some(wm) = get_prop(scope, global, "_ns_selectionDir")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let ds = v8_str(scope, dir);
                let _ = call_method(scope, wm, "set", &[this.into(), ds.into()]);
            }
        }
        6 => {
            // setSelectionRange(start, end, direction)
            if args.length() < 2 {
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute 'setSelectionRange' on 'HTMLInputElement': 2 arguments required, but only {} present.",
                        args.length()
                    ),
                );
                return;
            }
            if !is_text_entry(scope, global, this) {
                throw_sel_type_err(scope, this, "setSelectionRange");
                return;
            }
            let raw_s = if args.get(0).is_null() || args.get(0).is_undefined() {
                0
            } else {
                let Some(u) = args.get(0).uint32_value(scope) else {
                    return;
                };
                u
            };
            let raw_e = if args.get(1).is_null() || args.get(1).is_undefined() {
                0
            } else {
                let Some(u) = args.get(1).uint32_value(scope) else {
                    return;
                };
                u
            };
            let ds_raw = if args.length() >= 3 && !args.get(2).is_undefined() {
                let Some(js_s) = args.get(2).to_string(scope) else {
                    return;
                };
                js_s.to_rust_string_lossy(scope)
            } else {
                String::new()
            };
            let cur_len = get_prop(scope, this, "value")
                .filter(|v| !v.is_null() && !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope).encode_utf16().count() as u32)
                .unwrap_or(0);
            let s = raw_s.min(cur_len);
            let e = raw_e.min(cur_len).max(s);
            let dir = if ds_raw == "forward" || ds_raw == "backward" {
                ds_raw.as_str()
            } else {
                "none"
            };
            wm_set_u32(scope, global, "_ns_selectionStart", this, s);
            wm_set_u32(scope, global, "_ns_selectionEnd", this, e);
            if let Some(wm) = get_prop(scope, global, "_ns_selectionDir")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let ds = v8_str(scope, dir);
                let _ = call_method(scope, wm, "set", &[this.into(), ds.into()]);
            }
            let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
        }
        7 => {
            // setRangeText(replacement, start, end, selectMode)
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'setRangeText' on 'HTMLInputElement': 1 argument required, but only 0 present.",
                );
                return;
            }
            if !is_text_entry(scope, global, this) {
                throw_sel_type_err(scope, this, "setRangeText");
                return;
            }
            let Some(repl_js) = args.get(0).to_string(scope) else {
                return;
            };
            let repl = repl_js.to_rust_string_lossy(scope);
            let str_val = get_prop(scope, this, "value")
                .filter(|v| !v.is_null() && !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let val_len = str_val.encode_utf16().count() as u32;
            let raw_start = if args.get(1).is_undefined() {
                get_prop(scope, this, "selectionStart")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0)
            } else {
                let Some(u) = args.get(1).uint32_value(scope) else {
                    return;
                };
                u
            };
            let raw_end = if args.get(2).is_undefined() {
                get_prop(scope, this, "selectionEnd")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0)
            } else {
                let Some(u) = args.get(2).uint32_value(scope) else {
                    return;
                };
                u
            };
            let mode = if args.length() >= 4 && !args.get(3).is_undefined() {
                let Some(ms) = args.get(3).to_string(scope) else {
                    return;
                };
                let m = ms.to_rust_string_lossy(scope);
                if !matches!(m.as_str(), "select" | "start" | "end" | "preserve") {
                    throw_type_error(
                        scope,
                        &format!(
                            "Failed to execute 'setRangeText' on 'HTMLInputElement': The provided value '{m}' is not a valid enum value of type SelectionMode."
                        ),
                    );
                    return;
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
                return;
            }
            let start = raw_start.min(val_len);
            let end = raw_end.min(val_len);
            let repl_len = repl.encode_utf16().count() as u32;
            let old_start = wm_get_u32(scope, global, "_ns_selectionStart", this).unwrap_or(start);
            let old_end = wm_get_u32(scope, global, "_ns_selectionEnd", this).unwrap_or(end);
            let new_val = format!(
                "{}{}{}",
                slice_utf16(&str_val, 0, Some(start as usize)),
                repl,
                slice_utf16(&str_val, end as usize, None)
            );
            let new_len = new_val.encode_utf16().count() as u32;
            let nv_js = v8_str(scope, &new_val);
            set_prop(scope, this, "value", nv_js.into());
            let set_dir_none = |sc: &mut v8::PinScope<'_, '_>| {
                if let Some(wm) = get_prop(sc, global, "_ns_selectionDir")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let ns = v8_str(sc, "none");
                    let _ = call_method(sc, wm, "set", &[this.into(), ns.into()]);
                }
            };
            match mode.as_str() {
                "select" => {
                    wm_set_u32(scope, global, "_ns_selectionStart", this, start);
                    wm_set_u32(scope, global, "_ns_selectionEnd", this, start + repl_len);
                    set_dir_none(scope);
                }
                "start" => {
                    wm_set_u32(scope, global, "_ns_selectionStart", this, start);
                    wm_set_u32(scope, global, "_ns_selectionEnd", this, start);
                    set_dir_none(scope);
                }
                "end" => {
                    wm_set_u32(scope, global, "_ns_selectionStart", this, start + repl_len);
                    wm_set_u32(scope, global, "_ns_selectionEnd", this, start + repl_len);
                    set_dir_none(scope);
                }
                _ => {
                    if old_start < end && old_end > start {
                        wm_set_u32(scope, global, "_ns_selectionStart", this, start);
                        wm_set_u32(scope, global, "_ns_selectionEnd", this, start + repl_len);
                    } else {
                        let shift = |p: u32| -> u32 {
                            if p > end {
                                (p as i64 + repl_len as i64 - (end as i64 - start as i64)).max(0)
                                    as u32
                            } else {
                                p
                            }
                        };
                        wm_set_u32(
                            scope,
                            global,
                            "_ns_selectionStart",
                            this,
                            shift(old_start).min(new_len),
                        );
                        wm_set_u32(
                            scope,
                            global,
                            "_ns_selectionEnd",
                            this,
                            shift(old_end).min(new_len),
                        );
                    }
                }
            }
            let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
        }
        8 => {
            // select()
            let Some(val) = get_prop(scope, this, "value") else {
                return;
            };
            if val.is_undefined() || val.is_null() {
                return;
            }
            let len = val.to_rust_string_lossy(scope).encode_utf16().count() as u32;
            wm_set_u32(scope, global, "_ns_selectionStart", this, 0);
            wm_set_u32(scope, global, "_ns_selectionEnd", this, len);
            if let Some(wm) = get_prop(scope, global, "_ns_selectionDir")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let ns = v8_str(scope, "none");
                let _ = call_method(scope, wm, "set", &[this.into(), ns.into()]);
            }
            let _ = call_global(scope, global, "_ns_mirrorSelection", &[this.into()]);
        }
        _ => {}
    }
}

pub(super) unsafe extern "C" fn cb_option_factory(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        super::convert::throw_type_error(
            scope,
            "Failed to construct 'Option': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ok = v8_str(scope, "option");
    let Some(opt) = call_method(scope, doc, "createElement", &[ok.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let text = args.get(0);
    if !text.is_undefined() {
        let Some(ts) = text.to_string(scope) else {
            return;
        };
        if ts.length() > 0 {
            set_prop(scope, opt, "textContent", ts.into());
        }
    }
    let val = args.get(1);
    if !val.is_undefined() {
        let Some(vs) = val.to_string(scope) else {
            return;
        };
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
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, opt, "selected", tr.into());
    } else if def_sel {
        // HTML §4.10.10: `new Option(text, val, true)` sets `defaultSelected`
        // (`selected=""` attribute) and then sets selectedness to `selected`
        // (default `false`), leaving `opt.selected === false`.
        let sk = v8_str(scope, "_selected");
        let fl = v8::Boolean::new(scope, false);
        let _ = call_global(scope, global, "__def", &[opt.into(), sk.into(), fl.into()]);
        if let (Some(o), Some(nid)) = (ops_obj(scope, global), get_prop(scope, opt, "_nid")) {
            let _ = call_method(scope, o, "op_set_live_checked", &[nid, fl.into()]);
        }
    }
    rv.set(opt.into());
}
