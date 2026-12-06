//! Phase D1l: Native HTML Table DOM API family (`HTMLTableElement`,
//! `HTMLTableRowElement`, `HTMLTableCellElement`, `HTMLTableSectionElement`,
//! `HTMLTableColElement`, `HTMLTableCaptionElement`).
//!
//! Replaces: `html_table.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_wrap_sel_d1h::{def_acc_data, mk_fn};
use super::finalize_window::RawCb;

pub(crate) fn html_table_d1l_external_refs() -> [RawCb; 5] {
    [
        cb_table_get,
        cb_table_set,
        cb_table_method,
        cb_row_get,
        cb_row_method,
    ]
}

fn collect_children<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let Some(ch) =
        get_prop(scope, el, "children").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return out;
    };
    let len = get_prop(scope, ch, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..len {
        if let Some(c) = ch
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            out.push(c);
        }
    }
    out
}

fn collect_array_like<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let len = get_prop(scope, obj, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    for i in 0..len {
        if let Some(c) = obj
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            out.push(c);
        }
    }
    out
}

fn local_name(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    get_prop(scope, el, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn mk_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    items: &[Local<'s, v8::Object>],
) -> Option<Local<'s, v8::Value>> {
    let arr = v8::Array::new(scope, items.len() as i32);
    for (i, &el) in items.iter().enumerate() {
        arr.set_index(scope, i as u32, el.into());
    }
    call_global(scope, global, "__diting_mkCollection", &[arr.into()])
}

fn parse_table_index(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> Option<i64> {
    if val.is_undefined() {
        return Some(-1);
    }
    let i = val.int32_value(scope)?;
    Some(i as i64)
}

fn insert_table_row<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    is_table: bool,
    idx_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let rows_obj = get_prop(scope, el, "rows").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let rows = rows_obj
        .map(|o| collect_array_like(scope, o))
        .unwrap_or_default();
    let index = parse_table_index(scope, idx_val)?;
    let owner = if is_table {
        "HTMLTableElement"
    } else {
        "HTMLTableSectionElement"
    };
    if index < -1 || index > rows.len() as i64 {
        let msg = format!(
            "Failed to execute 'insertRow' on '{owner}': The index provided ({index}) is out of range."
        );
        throw_dom_exception(scope, &msg, "IndexSizeError");
        return None;
    }
    let doc =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let tr_tag = v8_str(scope, "tr");
    let tr = call_method(scope, doc, "createElement", &[tr_tag.into()])?;
    if index == -1 || index == rows.len() as i64 {
        if is_table {
            let mut body: Option<Local<v8::Object>> = None;
            for c in collect_children(scope, el) {
                if local_name(scope, c) == "tbody" {
                    body = Some(c);
                }
            }
            let target_body = match body {
                Some(b) => b,
                None => {
                    let tb_tag = v8_str(scope, "tbody");
                    let b = call_method(scope, doc, "createElement", &[tb_tag.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                    let _ = call_method(scope, el, "appendChild", &[b.into()]);
                    b
                }
            };
            let _ = call_method(scope, target_body, "appendChild", &[tr]);
        } else {
            let _ = call_method(scope, el, "appendChild", &[tr]);
        }
    } else {
        let r = rows[index as usize];
        if let Some(p) =
            get_prop(scope, r, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, p, "insertBefore", &[tr, r.into()]);
        }
    }
    Some(tr)
}

fn delete_table_row(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    is_table: bool,
    argc: i32,
    idx_val: Local<'_, v8::Value>,
) {
    let owner = if is_table {
        "HTMLTableElement"
    } else {
        "HTMLTableSectionElement"
    };
    if argc < 1 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute 'deleteRow' on '{owner}': 1 argument required, but only 0 present."
            ),
        );
        return;
    }
    let Some(i32_idx) = idx_val.int32_value(scope) else {
        return;
    };
    let index = i32_idx as i64;
    let rows_obj = get_prop(scope, el, "rows").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let rows = rows_obj
        .map(|o| collect_array_like(scope, o))
        .unwrap_or_default();
    let row = if index == -1 {
        rows.last().copied()
    } else if index >= 0 && (index as usize) < rows.len() {
        Some(rows[index as usize])
    } else {
        None
    };
    let Some(r) = row else {
        let msg = format!(
            "Failed to execute 'deleteRow' on '{owner}': The index provided ({index}) is out of range."
        );
        throw_dom_exception(scope, &msg, "IndexSizeError");
        return;
    };
    let _ = call_method(scope, r, "remove", &[]);
}

unsafe extern "C" fn cb_table_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    match kind {
        // 0: caption, 1: tHead, 2: tFoot
        0..=2 => {
            let want = match kind {
                0 => "caption",
                1 => "thead",
                _ => "tfoot",
            };
            for c in collect_children(scope, this) {
                if local_name(scope, c) == want {
                    rv.set(c.into());
                    return;
                }
            }
            rv.set_null();
        }
        // 3: tBodies
        3 => {
            let items: Vec<_> = collect_children(scope, this)
                .into_iter()
                .filter(|&c| local_name(scope, c) == "tbody")
                .collect();
            if let Some(col) = mk_collection(scope, global, &items) {
                rv.set(col);
            }
        }
        // 4: HTMLTableElement.rows (HTML §4.9.1.1: thead trs, then direct trs &
        // tbody trs in tree order, then tfoot trs — strictly filtering `tr`).
        4 => {
            let children = collect_children(scope, this);
            let mut out = Vec::new();
            for &s in &children {
                if local_name(scope, s) == "thead" {
                    out.extend(
                        collect_children(scope, s)
                            .into_iter()
                            .filter(|&c| local_name(scope, c) == "tr"),
                    );
                }
            }
            for &s in &children {
                let ln = local_name(scope, s);
                if ln == "tr" {
                    out.push(s);
                } else if ln == "tbody" {
                    out.extend(
                        collect_children(scope, s)
                            .into_iter()
                            .filter(|&c| local_name(scope, c) == "tr"),
                    );
                }
            }
            for &s in &children {
                if local_name(scope, s) == "tfoot" {
                    out.extend(
                        collect_children(scope, s)
                            .into_iter()
                            .filter(|&c| local_name(scope, c) == "tr"),
                    );
                }
            }
            if let Some(col) = mk_collection(scope, global, &out) {
                rv.set(col);
            }
        }
        // 5: HTMLTableSectionElement.rows
        5 => {
            let items: Vec<_> = collect_children(scope, this)
                .into_iter()
                .filter(|&c| local_name(scope, c) == "tr")
                .collect();
            if let Some(col) = mk_collection(scope, global, &items) {
                rv.set(col);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_table_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let v = args.get(0);
    let vo = Local::<v8::Object>::try_from(v).ok();
    match kind {
        // 0: caption
        0 => {
            if !v.is_null() && !vo.is_some_and(|o| local_name(scope, o) == "caption") {
                throw_type_error(
                    scope,
                    "Failed to set the 'caption' property on 'HTMLTableElement': The provided value is not of type 'HTMLTableCaptionElement'.",
                );
                return;
            }
            if let Some(old) =
                get_prop(scope, this, "caption").and_then(|o| Local::<v8::Object>::try_from(o).ok())
            {
                let _ = call_method(scope, old, "remove", &[]);
            }
            if vo.is_some() {
                let first =
                    get_prop(scope, this, "firstChild").unwrap_or_else(|| v8::null(scope).into());
                let _ = call_method(scope, this, "insertBefore", &[v, first]);
            }
        }
        // 1: tHead
        1 => {
            if !v.is_null() && !vo.is_some_and(|o| local_name(scope, o) == "thead") {
                throw_dom_exception(
                    scope,
                    "Failed to set the 'tHead' property on 'HTMLTableElement': Not a thead element.",
                    "HierarchyRequestError",
                );
                return;
            }
            if let Some(old) =
                get_prop(scope, this, "tHead").and_then(|o| Local::<v8::Object>::try_from(o).ok())
            {
                let _ = call_method(scope, old, "remove", &[]);
            }
            if vo.is_some() {
                let ref_el = collect_children(scope, this)
                    .into_iter()
                    .find(|&c| {
                        let n = local_name(scope, c);
                        n != "caption" && n != "colgroup"
                    })
                    .map(Into::into)
                    .unwrap_or_else(|| v8::null(scope).into());
                let _ = call_method(scope, this, "insertBefore", &[v, ref_el]);
            }
        }
        // 2: tFoot
        2 => {
            if !v.is_null() && !vo.is_some_and(|o| local_name(scope, o) == "tfoot") {
                throw_dom_exception(
                    scope,
                    "Failed to set the 'tFoot' property on 'HTMLTableElement': Not a tfoot element.",
                    "HierarchyRequestError",
                );
                return;
            }
            if let Some(old) =
                get_prop(scope, this, "tFoot").and_then(|o| Local::<v8::Object>::try_from(o).ok())
            {
                let _ = call_method(scope, old, "remove", &[]);
            }
            if vo.is_some() {
                let _ = call_method(scope, this, "appendChild", &[v]);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_table_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    match kind {
        // 0: createTHead
        0 => {
            if let Some(h) = get_prop(scope, this, "tHead").filter(|v| v.boolean_value(scope)) {
                rv.set(h);
                return;
            }
            if let Some(doc) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let tag = v8_str(scope, "thead");
                if let Some(created) = call_method(scope, doc, "createElement", &[tag.into()]) {
                    let ref_el = collect_children(scope, this)
                        .into_iter()
                        .find(|&c| {
                            let n = local_name(scope, c);
                            n != "caption" && n != "colgroup"
                        })
                        .map(Into::into)
                        .unwrap_or_else(|| v8::null(scope).into());
                    let _ = call_method(scope, this, "insertBefore", &[created, ref_el]);
                    rv.set(created);
                }
            }
        }
        // 1: deleteTHead
        1 => {
            if let Some(h) =
                get_prop(scope, this, "tHead").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, h, "remove", &[]);
            }
        }
        // 2: createTFoot
        2 => {
            if let Some(f) = get_prop(scope, this, "tFoot").filter(|v| v.boolean_value(scope)) {
                rv.set(f);
                return;
            }
            if let Some(doc) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let tag = v8_str(scope, "tfoot");
                if let Some(created) = call_method(scope, doc, "createElement", &[tag.into()]) {
                    let _ = call_method(scope, this, "appendChild", &[created]);
                    rv.set(created);
                }
            }
        }
        // 3: deleteTFoot
        3 => {
            if let Some(f) =
                get_prop(scope, this, "tFoot").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, f, "remove", &[]);
            }
        }
        // 4: createTBody
        4 => {
            if let Some(doc) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let tag = v8_str(scope, "tbody");
                if let Some(created) = call_method(scope, doc, "createElement", &[tag.into()]) {
                    let _ = call_method(scope, this, "appendChild", &[created]);
                    rv.set(created);
                }
            }
        }
        // 5: createCaption
        5 => {
            if let Some(c) = get_prop(scope, this, "caption").filter(|v| v.boolean_value(scope)) {
                rv.set(c);
                return;
            }
            if let Some(doc) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let tag = v8_str(scope, "caption");
                if let Some(created) = call_method(scope, doc, "createElement", &[tag.into()]) {
                    let first = get_prop(scope, this, "firstChild")
                        .unwrap_or_else(|| v8::null(scope).into());
                    let _ = call_method(scope, this, "insertBefore", &[created, first]);
                    rv.set(created);
                }
            }
        }
        // 6: deleteCaption
        6 => {
            if let Some(c) =
                get_prop(scope, this, "caption").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, c, "remove", &[]);
            }
        }
        // 7: HTMLTableElement.insertRow
        7 => {
            if let Some(tr) = insert_table_row(scope, global, this, true, args.get(0)) {
                rv.set(tr);
            }
        }
        // 8: HTMLTableElement.deleteRow
        8 => delete_table_row(scope, this, true, args.length(), args.get(0)),
        // 9: HTMLTableSectionElement.insertRow
        9 => {
            if let Some(tr) = insert_table_row(scope, global, this, false, args.get(0)) {
                rv.set(tr);
            }
        }
        // 10: HTMLTableSectionElement.deleteRow
        10 => delete_table_row(scope, this, false, args.length(), args.get(0)),
        _ => {}
    }
}

unsafe extern "C" fn cb_row_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    match kind {
        // 0: HTMLTableRowElement.cells
        0 => {
            let items: Vec<_> = collect_children(scope, this)
                .into_iter()
                .filter(|&c| {
                    let n = local_name(scope, c);
                    n == "td" || n == "th"
                })
                .collect();
            if let Some(col) = mk_collection(scope, global, &items) {
                rv.set(col);
            }
        }
        // 1: HTMLTableRowElement.rowIndex
        1 => {
            let table = if get_prop(scope, this, "closest").is_some_and(|v| v.is_function()) {
                let ts = v8_str(scope, "table");
                call_method(scope, this, "closest", &[ts.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            } else {
                None
            };
            let Some(tbl) = table else {
                rv.set(v8::Integer::new(scope, -1).into());
                return;
            };
            let rows = get_prop(scope, tbl, "rows")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|o| collect_array_like(scope, o))
                .unwrap_or_default();
            let pos = rows
                .iter()
                .position(|r| r.strict_equals(this.into()))
                .map(|p| p as i32)
                .unwrap_or(-1);
            rv.set(v8::Integer::new(scope, pos).into());
        }
        // 2: HTMLTableRowElement.sectionRowIndex
        2 => {
            let Some(p) = get_prop(scope, this, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Integer::new(scope, -1).into());
                return;
            };
            if get_prop(scope, p, "children").is_none_or(|v| v.is_null_or_undefined()) {
                rv.set(v8::Integer::new(scope, -1).into());
                return;
            }
            let trs: Vec<_> = collect_children(scope, p)
                .into_iter()
                .filter(|&c| local_name(scope, c) == "tr")
                .collect();
            let pos = trs
                .iter()
                .position(|r| r.strict_equals(this.into()))
                .map(|p| p as i32)
                .unwrap_or(-1);
            rv.set(v8::Integer::new(scope, pos).into());
        }
        // 3: HTMLTableCellElement.cellIndex
        3 => {
            let Some(cells_obj) = get_prop(scope, this, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|p| get_prop(scope, p, "cells"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Integer::new(scope, -1).into());
                return;
            };
            let cells = collect_array_like(scope, cells_obj);
            let pos = cells
                .iter()
                .position(|c| c.strict_equals(this.into()))
                .map(|p| p as i32)
                .unwrap_or(-1);
            rv.set(v8::Integer::new(scope, pos).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_row_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if kind == 1 && args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'deleteCell' on 'HTMLTableRowElement': 1 argument required, but only 0 present.",
        );
        return;
    }
    let index = if kind == 1 {
        let Some(i32_idx) = args.get(0).int32_value(scope) else {
            return;
        };
        i32_idx as i64
    } else {
        let Some(idx) = parse_table_index(scope, args.get(0)) else {
            return;
        };
        idx
    };
    let cells = get_prop(scope, this, "cells")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| collect_array_like(scope, o))
        .unwrap_or_default();
    match kind {
        // 0: insertCell
        0 => {
            if index < -1 || index > cells.len() as i64 {
                let msg = format!(
                    "Failed to execute 'insertCell' on 'HTMLTableRowElement': The index provided ({index}) is out of range."
                );
                throw_dom_exception(scope, &msg, "IndexSizeError");
                return;
            }
            if let Some(doc) = get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let td = v8_str(scope, "td");
                if let Some(cell) = call_method(scope, doc, "createElement", &[td.into()]) {
                    if index == -1 || index == cells.len() as i64 {
                        let _ = call_method(scope, this, "appendChild", &[cell]);
                    } else {
                        let _ = call_method(
                            scope,
                            this,
                            "insertBefore",
                            &[cell, cells[index as usize].into()],
                        );
                    }
                    rv.set(cell);
                }
            }
        }
        // 1: deleteCell
        1 => {
            let cell = if index == -1 {
                cells.last().copied()
            } else if index >= 0 && (index as usize) < cells.len() {
                Some(cells[index as usize])
            } else {
                None
            };
            let Some(c) = cell else {
                let msg = format!(
                    "Failed to execute 'deleteCell' on 'HTMLTableRowElement': The index provided ({index}) is out of range."
                );
                throw_dom_exception(scope, &msg, "IndexSizeError");
                return;
            };
            let _ = call_method(scope, c, "remove", &[]);
        }
        _ => {}
    }
}

enum AttrSpec {
    Str(&'static str),
    NullEmpty(&'static str),
    Alias(&'static str, &'static str),
    Bool(&'static str),
    Ulong(&'static str, i32, i32, i32),
    Keywords(&'static str, &'static [&'static str]),
}

fn mint_table_iface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    tags: &[&str],
    specs: &[AttrSpec],
) -> Option<Local<'s, v8::Object>> {
    let tags_arr = v8::Array::new(scope, tags.len() as i32);
    for (i, &t) in tags.iter().enumerate() {
        let ts = v8_str(scope, t);
        tags_arr.set_index(scope, i as u32, ts.into());
    }
    let ns = v8_str(scope, name);
    let ctor_val = if specs.is_empty() {
        call_global(
            scope,
            global,
            "__diting_htmlInterface",
            &[ns.into(), tags_arr.into()],
        )?
    } else {
        let sp_arr = v8::Array::new(scope, specs.len() as i32);
        for (i, sp) in specs.iter().enumerate() {
            let entry: Local<v8::Value> = match *sp {
                AttrSpec::Str(s) => v8_str(scope, s).into(),
                AttrSpec::NullEmpty(n) => {
                    let o = v8::Object::new(scope);
                    let nv = v8_str(scope, n);
                    let tv = v8::Boolean::new(scope, true);
                    set_prop(scope, o, "name", nv.into());
                    set_prop(scope, o, "nullEmpty", tv.into());
                    o.into()
                }
                AttrSpec::Alias(n, a) => {
                    let o = v8::Object::new(scope);
                    let nv = v8_str(scope, n);
                    let av = v8_str(scope, a);
                    set_prop(scope, o, "name", nv.into());
                    set_prop(scope, o, "attr", av.into());
                    o.into()
                }
                AttrSpec::Bool(n) => {
                    let o = v8::Object::new(scope);
                    let nv = v8_str(scope, n);
                    let tv = v8::Boolean::new(scope, true);
                    set_prop(scope, o, "name", nv.into());
                    set_prop(scope, o, "boolean", tv.into());
                    o.into()
                }
                AttrSpec::Ulong(n, min, max, def) => {
                    let o = v8::Object::new(scope);
                    let nv = v8_str(scope, n);
                    let ul = v8::Array::new(scope, 3);
                    let v0 = v8::Integer::new(scope, min);
                    let v1 = v8::Integer::new(scope, max);
                    let v2 = v8::Integer::new(scope, def);
                    ul.set_index(scope, 0, v0.into());
                    ul.set_index(scope, 1, v1.into());
                    ul.set_index(scope, 2, v2.into());
                    set_prop(scope, o, "name", nv.into());
                    set_prop(scope, o, "ulong", ul.into());
                    o.into()
                }
                AttrSpec::Keywords(n, kws) => {
                    let o = v8::Object::new(scope);
                    let nv = v8_str(scope, n);
                    let ka = v8::Array::new(scope, kws.len() as i32);
                    for (j, &kw) in kws.iter().enumerate() {
                        let kv = v8_str(scope, kw);
                        ka.set_index(scope, j as u32, kv.into());
                    }
                    set_prop(scope, o, "name", nv.into());
                    set_prop(scope, o, "keywords", ka.into());
                    o.into()
                }
            };
            sp_arr.set_index(scope, i as u32, entry);
        }
        call_global(
            scope,
            global,
            "__diting_htmlInterface",
            &[ns.into(), tags_arr.into(), sp_arr.into()],
        )?
    };
    set_prop(scope, global, name, ctor_val);
    Local::<v8::Object>::try_from(ctor_val)
        .ok()
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|p| Local::<v8::Object>::try_from(p).ok())
}

fn def_ecw_val(
    scope: &mut v8::PinScope<'_, '_>,
    oc: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let desc = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "value", val);
    set_prop(scope, desc, "writable", tv.into());
    set_prop(scope, desc, "enumerable", tv.into());
    set_prop(scope, desc, "configurable", tv.into());
    let ks = v8_str(scope, name);
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[proto.into(), ks.into(), desc.into()],
    );
}

pub fn install_html_table(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let table_p = mint_table_iface(
        scope,
        global,
        "HTMLTableElement",
        &["table"],
        &[
            AttrSpec::Str("align"),
            AttrSpec::Str("border"),
            AttrSpec::Str("frame"),
            AttrSpec::Str("rules"),
            AttrSpec::Str("summary"),
            AttrSpec::Str("width"),
            AttrSpec::NullEmpty("bgColor"),
            AttrSpec::NullEmpty("cellPadding"),
            AttrSpec::NullEmpty("cellSpacing"),
        ],
    );
    let row_p = mint_table_iface(
        scope,
        global,
        "HTMLTableRowElement",
        &["tr"],
        &[
            AttrSpec::Str("align"),
            AttrSpec::Alias("ch", "char"),
            AttrSpec::Alias("chOff", "charoff"),
            AttrSpec::Str("vAlign"),
            AttrSpec::NullEmpty("bgColor"),
        ],
    );
    let cell_p = mint_table_iface(
        scope,
        global,
        "HTMLTableCellElement",
        &["td", "th"],
        &[
            AttrSpec::Str("align"),
            AttrSpec::Str("axis"),
            AttrSpec::Str("height"),
            AttrSpec::Str("width"),
            AttrSpec::Str("headers"),
            AttrSpec::Str("abbr"),
            AttrSpec::Alias("ch", "char"),
            AttrSpec::Alias("chOff", "charoff"),
            AttrSpec::Bool("noWrap"),
            AttrSpec::Str("vAlign"),
            AttrSpec::NullEmpty("bgColor"),
            AttrSpec::Ulong("colSpan", 1, 1000, 1),
            AttrSpec::Ulong("rowSpan", 0, 65534, 1),
            AttrSpec::Keywords("scope", &["row", "col", "rowgroup", "colgroup"]),
        ],
    );
    let sec_p = mint_table_iface(
        scope,
        global,
        "HTMLTableSectionElement",
        &["thead", "tbody", "tfoot"],
        &[
            AttrSpec::Str("align"),
            AttrSpec::Alias("ch", "char"),
            AttrSpec::Alias("chOff", "charoff"),
            AttrSpec::Str("vAlign"),
        ],
    );
    let _ = mint_table_iface(
        scope,
        global,
        "HTMLTableColElement",
        &["col", "colgroup"],
        &[
            AttrSpec::Str("align"),
            AttrSpec::Alias("ch", "char"),
            AttrSpec::Alias("chOff", "charoff"),
            AttrSpec::Str("vAlign"),
            AttrSpec::Str("width"),
            AttrSpec::Ulong("span", 1, 1000, 1),
        ],
    );
    let _ = mint_table_iface(scope, global, "HTMLTableCaptionElement", &["caption"], &[]);

    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    if let Some(tp) = table_p {
        for (name, k, rw) in [
            ("caption", 0, true),
            ("tHead", 1, true),
            ("tFoot", 2, true),
            ("tBodies", 3, false),
            ("rows", 4, false),
        ] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, k).into();
            def_acc_data(
                scope,
                tp,
                name,
                cb_table_get,
                if rw { Some(cb_table_set) } else { None },
                Some(dv),
            );
        }
        for (name, len, k) in [
            ("createTHead", 0, 0),
            ("deleteTHead", 0, 1),
            ("createTFoot", 0, 2),
            ("deleteTFoot", 0, 3),
            ("createTBody", 0, 4),
            ("createCaption", 0, 5),
            ("deleteCaption", 0, 6),
            ("insertRow", 1, 7),
            ("deleteRow", 1, 8),
        ] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, k).into();
            let f = mk_fn(scope, cb_table_method, name, len, dv);
            def_ecw_val(scope, oc, tp, name, f.into());
        }
    }

    if let Some(sp) = sec_p {
        let d5: Local<v8::Value> = v8::Integer::new(scope, 5).into();
        def_acc_data(scope, sp, "rows", cb_table_get, None, Some(d5));
        for (name, k) in [("insertRow", 9), ("deleteRow", 10)] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, k).into();
            let f = mk_fn(scope, cb_table_method, name, 1, dv);
            def_ecw_val(scope, oc, sp, name, f.into());
        }
    }

    if let Some(rp) = row_p {
        for (name, k) in [("cells", 0), ("rowIndex", 1), ("sectionRowIndex", 2)] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, k).into();
            def_acc_data(scope, rp, name, cb_row_get, None, Some(dv));
        }
        for (name, k) in [("insertCell", 0), ("deleteCell", 1)] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, k).into();
            let f = mk_fn(scope, cb_row_method, name, 1, dv);
            def_ecw_val(scope, oc, rp, name, f.into());
        }
    }

    if let Some(cp) = cell_p {
        let d3: Local<v8::Value> = v8::Integer::new(scope, 3).into();
        def_acc_data(scope, cp, "cellIndex", cb_row_get, None, Some(d3));
    }
}
