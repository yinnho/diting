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

fn local_name(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    get_prop(scope, el, "localName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn owner_doc_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, el, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, global, "document"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn parse_table_index(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> Option<i64> {
    if val.is_undefined() {
        return Some(-1);
    }
    let i = val.int32_value(scope)?;
    Some(i as i64)
}

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";

fn is_html_ns(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    get_prop(scope, el, "namespaceURI")
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == HTML_NS)
}

fn is_html_tag(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>, tag: &str) -> bool {
    is_html_ns(scope, el) && local_name(scope, el) == tag
}

fn is_html_table_section(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    is_html_ns(scope, el) && matches!(local_name(scope, el).as_str(), "thead" | "tbody" | "tfoot")
}

fn create_html_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
    tag: &str,
) -> Option<Local<'s, v8::Value>> {
    let ns_v = v8_str(scope, HTML_NS);
    let tag_v = v8_str(scope, tag);
    if get_prop(scope, doc, "createElementNS").is_some_and(|v| v.is_function()) {
        call_method(scope, doc, "createElementNS", &[ns_v.into(), tag_v.into()])
    } else {
        call_method(scope, doc, "createElement", &[tag_v.into()])
    }
}

fn collect_table_tbodies<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    table: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    collect_children(scope, table)
        .into_iter()
        .filter(|&c| is_html_tag(scope, c, "tbody"))
        .collect()
}

fn collect_table_rows<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    table: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let children = collect_children(scope, table);
    let mut out = Vec::new();
    for &s in &children {
        if is_html_tag(scope, s, "thead") {
            out.extend(
                collect_children(scope, s)
                    .into_iter()
                    .filter(|&c| is_html_tag(scope, c, "tr")),
            );
        }
    }
    for &s in &children {
        if is_html_tag(scope, s, "tr") {
            out.push(s);
        } else if is_html_tag(scope, s, "tbody") {
            out.extend(
                collect_children(scope, s)
                    .into_iter()
                    .filter(|&c| is_html_tag(scope, c, "tr")),
            );
        }
    }
    for &s in &children {
        if is_html_tag(scope, s, "tfoot") {
            out.extend(
                collect_children(scope, s)
                    .into_iter()
                    .filter(|&c| is_html_tag(scope, c, "tr")),
            );
        }
    }
    out
}

fn collect_section_rows<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sec: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    collect_children(scope, sec)
        .into_iter()
        .filter(|&c| is_html_tag(scope, c, "tr"))
        .collect()
}

fn collect_row_cells<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    row: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    collect_children(scope, row)
        .into_iter()
        .filter(|&c| is_html_tag(scope, c, "td") || is_html_tag(scope, c, "th"))
        .collect()
}

fn eval_live_table_items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
    col_kind: i32,
) -> Vec<Local<'s, v8::Object>> {
    match col_kind {
        0 => collect_table_tbodies(scope, owner),
        1 => collect_table_rows(scope, owner),
        2 => collect_section_rows(scope, owner),
        3 => collect_row_cells(scope, owner),
        _ => Vec::new(),
    }
}

fn parse_col_index(s: &str) -> Option<u32> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) {
        return None;
    }
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let idx: u32 = s.parse().ok()?;
    (idx != u32::MAX).then_some(idx)
}

fn elem_attr_str(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
) -> String {
    let k = v8_str(scope, attr);
    call_method(scope, el, "getAttribute", &[k.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn find_named_item<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    items: &[Local<'s, v8::Object>],
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    if name.is_empty() {
        return None;
    }
    for &el in items {
        if elem_attr_str(scope, el, "id") == name {
            return Some(el);
        }
        if is_html_ns(scope, el) && elem_attr_str(scope, el, "name") == name {
            return Some(el);
        }
    }
    None
}

fn supported_named_keys(
    scope: &mut v8::PinScope<'_, '_>,
    items: &[Local<'_, v8::Object>],
) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for &el in items {
        let id = elem_attr_str(scope, el, "id");
        if !id.is_empty() && seen.insert(id.clone()) {
            out.push(id);
        }
        if is_html_ns(scope, el) {
            let nm = elem_attr_str(scope, el, "name");
            if !nm.is_empty() && seen.insert(nm.clone()) {
                out.push(nm);
            }
        }
    }
    out
}

fn get_or_create_live_table_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    col_kind: i32,
) -> Option<Local<'s, v8::Value>> {
    let priv_name = match col_kind {
        0 => "diting#tbl-tbodies",
        1 => "diting#tbl-rows",
        2 => "diting#sec-rows",
        _ => "diting#tr-cells",
    };
    let pk_name = v8_str(scope, priv_name);
    let pk = v8::Private::for_api(scope, Some(pk_name));
    if let Some(cached) = owner.get_private(scope, pk) {
        if cached.is_object() {
            return Some(cached);
        }
    }
    let hc_proto = get_prop(scope, global, "HTMLCollection")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let oc =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let target = call_method(scope, oc, "create", &[hc_proto.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let handler = v8::Object::new(scope);
    let mk_data = |sc: &mut v8::PinScope<'s, '_>, op: i32| -> Local<'s, v8::Value> {
        let a = v8::Array::new(sc, 3);
        let op_v = v8::Integer::new(sc, op);
        let ck_v = v8::Integer::new(sc, col_kind);
        a.set_index(sc, 0, op_v.into());
        a.set_index(sc, 1, owner.into());
        a.set_index(sc, 2, ck_v.into());
        a.into()
    };
    for (tname, arity, op) in [
        ("get", 3, 100),
        ("has", 2, 101),
        ("ownKeys", 1, 102),
        ("getOwnPropertyDescriptor", 2, 103),
    ] {
        let d = mk_data(scope, op);
        let f = mk_fn(scope, cb_table_method, tname, arity, d);
        set_prop(scope, handler, tname, f.into());
    }
    let proxy = v8::Proxy::new(scope, target, handler)?;
    let proxy_v: Local<v8::Value> = proxy.into();
    let _ = owner.set_private(scope, pk, proxy_v);
    Some(proxy_v)
}

fn handle_live_table_col_op(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments,
    rv: &mut ReturnValue<v8::Value>,
    cfg: Local<'_, v8::Array>,
) {
    let op = cfg
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(owner) = cfg
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let col_kind = cfg
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let items = eval_live_table_items(scope, owner, col_kind);
    let reflect =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok());

    match op {
        // 100: Proxy get(target, key, receiver)
        100 => {
            let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let k = args.get(1);
            let recv = args.get(2);
            let sym_iter = v8::Symbol::get_iterator(scope);
            if k.strict_equals(sym_iter.into()) {
                let d = v8::Array::new(scope, 3);
                let op_v = v8::Integer::new(scope, 106);
                let ck_v = v8::Integer::new(scope, col_kind);
                d.set_index(scope, 0, op_v.into());
                d.set_index(scope, 1, owner.into());
                d.set_index(scope, 2, ck_v.into());
                let f = mk_fn(scope, cb_table_method, "values", 0, d.into());
                rv.set(f.into());
                return;
            }
            if k.is_string() {
                let ks = k.to_rust_string_lossy(scope);
                if ks == "length" {
                    rv.set(v8::Integer::new_from_unsigned(scope, items.len() as u32).into());
                    return;
                }
                if ks == "item" {
                    let d = v8::Array::new(scope, 3);
                    let op_v = v8::Integer::new(scope, 104);
                    let ck_v = v8::Integer::new(scope, col_kind);
                    d.set_index(scope, 0, op_v.into());
                    d.set_index(scope, 1, owner.into());
                    d.set_index(scope, 2, ck_v.into());
                    let f = mk_fn(scope, cb_table_method, "item", 1, d.into());
                    rv.set(f.into());
                    return;
                }
                if ks == "namedItem" {
                    let d = v8::Array::new(scope, 3);
                    let op_v = v8::Integer::new(scope, 105);
                    let ck_v = v8::Integer::new(scope, col_kind);
                    d.set_index(scope, 0, op_v.into());
                    d.set_index(scope, 1, owner.into());
                    d.set_index(scope, 2, ck_v.into());
                    let f = mk_fn(scope, cb_table_method, "namedItem", 1, d.into());
                    rv.set(f.into());
                    return;
                }
                if let Some(idx) = parse_col_index(&ks) {
                    let val: Local<v8::Value> = items
                        .get(idx as usize)
                        .copied()
                        .map(Into::into)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    rv.set(val);
                    return;
                }
                if !target.has(scope, k).unwrap_or(false) {
                    if let Some(hit) = find_named_item(scope, &items, &ks) {
                        rv.set(hit.into());
                        return;
                    }
                }
            }
            if let Some(rf) = reflect {
                let r = if recv.is_undefined() {
                    target.into()
                } else {
                    recv
                };
                if let Some(v) = call_method(scope, rf, "get", &[target.into(), k, r]) {
                    rv.set(v);
                }
            }
        }
        // 101: Proxy has(target, key)
        101 => {
            let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let k = args.get(1);
            if k.is_string() {
                let ks = k.to_rust_string_lossy(scope);
                if let Some(idx) = parse_col_index(&ks) {
                    rv.set(v8::Boolean::new(scope, (idx as usize) < items.len()).into());
                    return;
                }
                if target.has(scope, k).unwrap_or(false) {
                    rv.set(v8::Boolean::new(scope, true).into());
                    return;
                }
                let found = find_named_item(scope, &items, &ks).is_some();
                rv.set(v8::Boolean::new(scope, found).into());
                return;
            }
            if let Some(rf) = reflect {
                if let Some(v) = call_method(scope, rf, "has", &[target.into(), k]) {
                    rv.set(v);
                }
            }
        }
        // 102: Proxy ownKeys(target)
        102 => {
            let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let out = v8::Array::new(scope, 0);
            let mut n = 0u32;
            for i in 0..items.len() {
                let is = v8_str(scope, &i.to_string());
                out.set_index(scope, n, is.into());
                n += 1;
            }
            for nm in supported_named_keys(scope, &items) {
                let ns = v8_str(scope, &nm);
                out.set_index(scope, n, ns.into());
                n += 1;
            }
            if let Some(rf) = reflect {
                if let Some(own) = call_method(scope, rf, "ownKeys", &[target.into()])
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for i in 0..own.length() {
                        if let Some(k) = own.get_index(scope, i) {
                            out.set_index(scope, n, k);
                            n += 1;
                        }
                    }
                }
            }
            rv.set(out.into());
        }
        // 103: Proxy getOwnPropertyDescriptor(target, key)
        103 => {
            let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let k = args.get(1);
            if k.is_string() {
                let ks = k.to_rust_string_lossy(scope);
                fn mk_desc<'s>(
                    sc: &mut v8::PinScope<'s, '_>,
                    val: Local<'_, v8::Value>,
                    enumerable: bool,
                ) -> Local<'s, v8::Value> {
                    let d = v8::Object::new(sc);
                    let f = v8::Boolean::new(sc, false);
                    let t = v8::Boolean::new(sc, true);
                    let e = v8::Boolean::new(sc, enumerable);
                    set_prop(sc, d, "value", val);
                    set_prop(sc, d, "writable", f.into());
                    set_prop(sc, d, "enumerable", e.into());
                    set_prop(sc, d, "configurable", t.into());
                    d.into()
                }
                if let Some(idx) = parse_col_index(&ks) {
                    if let Some(&el) = items.get(idx as usize) {
                        let d = mk_desc(scope, el.into(), true);
                        rv.set(d);
                    } else {
                        rv.set(v8::undefined(scope).into());
                    }
                    return;
                }
                if let Some(rf) = reflect {
                    if let Some(own) =
                        call_method(scope, rf, "getOwnPropertyDescriptor", &[target.into(), k])
                    {
                        if !own.is_undefined() {
                            rv.set(own);
                            return;
                        }
                    }
                }
                if let Some(hit) = find_named_item(scope, &items, &ks) {
                    let d = mk_desc(scope, hit.into(), false);
                    rv.set(d);
                    return;
                }
                rv.set(v8::undefined(scope).into());
                return;
            }
            if let Some(rf) = reflect {
                if let Some(v) =
                    call_method(scope, rf, "getOwnPropertyDescriptor", &[target.into(), k])
                {
                    rv.set(v);
                }
            }
        }
        // 104: item(index)
        104 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'item' on 'HTMLCollection': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(idx) = args.get(0).uint32_value(scope) else {
                return;
            };
            let val: Local<v8::Value> = items
                .get(idx as usize)
                .copied()
                .map(Into::into)
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(val);
        }
        // 105: namedItem(name)
        105 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'namedItem' on 'HTMLCollection': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(ns) = args.get(0).to_string(scope) else {
                return;
            };
            let name = ns.to_rust_string_lossy(scope);
            let val: Local<v8::Value> = find_named_item(scope, &items, &name)
                .map(Into::into)
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(val);
        }
        // 106: [Symbol.iterator]()
        106 => {
            let arr = v8::Array::new(scope, items.len() as i32);
            for (i, &el) in items.iter().enumerate() {
                arr.set_index(scope, i as u32, el.into());
            }
            let sym = v8::Symbol::get_iterator(scope);
            if let Some(iter_fn) = arr
                .get(scope, sym.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(it) = iter_fn.call(scope, arr.into(), &[]) {
                    rv.set(it);
                }
            }
        }
        _ => {}
    }
}

fn insert_table_row<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    is_table: bool,
    idx_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let rows = if is_table {
        collect_table_rows(scope, el)
    } else {
        collect_section_rows(scope, el)
    };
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
    let doc = owner_doc_of(scope, global, el)?;
    let tr = create_html_el(scope, doc, "tr")?;
    if is_table {
        if rows.is_empty() {
            let last_tbody = collect_table_tbodies(scope, el).pop();
            let target_body = match last_tbody {
                Some(b) => b,
                None => {
                    let b = create_html_el(scope, doc, "tbody")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                    let _ = call_method(scope, el, "appendChild", &[b.into()]);
                    b
                }
            };
            let _ = call_method(scope, target_body, "appendChild", &[tr]);
        } else if index == -1 || index == rows.len() as i64 {
            let last = *rows.last().unwrap();
            if let Some(p) = get_prop(scope, last, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, p, "appendChild", &[tr]);
            }
        } else {
            let r = rows[index as usize];
            if let Some(p) =
                get_prop(scope, r, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, p, "insertBefore", &[tr, r.into()]);
            }
        }
    } else if index == -1 || index == rows.len() as i64 {
        let _ = call_method(scope, el, "appendChild", &[tr]);
    } else {
        let r = rows[index as usize];
        let _ = call_method(scope, el, "insertBefore", &[tr, r.into()]);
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
    if !super::finalize_ladders::check_min_args(scope, argc, 1, owner, "deleteRow") {
        return;
    }
    let Some(i32_idx) = idx_val.int32_value(scope) else {
        return;
    };
    let index = i32_idx as i64;
    let rows = if is_table {
        collect_table_rows(scope, el)
    } else {
        collect_section_rows(scope, el)
    };
    if index < -1 || index >= rows.len() as i64 {
        let msg = format!(
            "Failed to execute 'deleteRow' on '{owner}': The index provided ({index}) is out of range."
        );
        throw_dom_exception(scope, &msg, "IndexSizeError");
        return;
    }
    if rows.is_empty() {
        return;
    }
    let r = if index == -1 {
        *rows.last().unwrap()
    } else {
        rows[index as usize]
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
                if is_html_tag(scope, c, want) {
                    rv.set(c.into());
                    return;
                }
            }
            rv.set_null();
        }
        // 3: tBodies (live HTMLCollection)
        3 => {
            if let Some(col) = get_or_create_live_table_collection(scope, global, this, 0) {
                rv.set(col);
            }
        }
        // 4: HTMLTableElement.rows (live HTMLCollection)
        4 => {
            if let Some(col) = get_or_create_live_table_collection(scope, global, this, 1) {
                rv.set(col);
            }
        }
        // 5: HTMLTableSectionElement.rows (live HTMLCollection)
        5 => {
            if let Some(col) = get_or_create_live_table_collection(scope, global, this, 2) {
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
            if !v.is_null_or_undefined() && !vo.is_some_and(|o| is_html_tag(scope, o, "caption")) {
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
            if !v.is_null_or_undefined() {
                if !vo.is_some_and(|o| is_html_table_section(scope, o)) {
                    throw_type_error(
                        scope,
                        "Failed to set the 'tHead' property on 'HTMLTableElement': The provided value is not of type 'HTMLTableSectionElement'.",
                    );
                    return;
                }
                if !vo.is_some_and(|o| is_html_tag(scope, o, "thead")) {
                    throw_dom_exception(
                        scope,
                        "Failed to set the 'tHead' property on 'HTMLTableElement': Not a thead element.",
                        "HierarchyRequestError",
                    );
                    return;
                }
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
                        !is_html_tag(scope, c, "caption") && !is_html_tag(scope, c, "colgroup")
                    })
                    .map(Into::into)
                    .unwrap_or_else(|| v8::null(scope).into());
                let _ = call_method(scope, this, "insertBefore", &[v, ref_el]);
            }
        }
        // 2: tFoot
        2 => {
            if !v.is_null_or_undefined() {
                if !vo.is_some_and(|o| is_html_table_section(scope, o)) {
                    throw_type_error(
                        scope,
                        "Failed to set the 'tFoot' property on 'HTMLTableElement': The provided value is not of type 'HTMLTableSectionElement'.",
                    );
                    return;
                }
                if !vo.is_some_and(|o| is_html_tag(scope, o, "tfoot")) {
                    throw_dom_exception(
                        scope,
                        "Failed to set the 'tFoot' property on 'HTMLTableElement': Not a tfoot element.",
                        "HierarchyRequestError",
                    );
                    return;
                }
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
    let global = scope.get_current_context().global(scope);
    if let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) {
        handle_live_table_col_op(scope, global, &args, &mut rv, cfg);
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    match kind {
        // 0: createTHead
        0 => {
            if let Some(h) = get_prop(scope, this, "tHead").filter(|v| v.boolean_value(scope)) {
                rv.set(h);
                return;
            }
            if let Some(doc) = owner_doc_of(scope, global, this) {
                if let Some(created) = create_html_el(scope, doc, "thead") {
                    let ref_el = collect_children(scope, this)
                        .into_iter()
                        .find(|&c| {
                            !is_html_tag(scope, c, "caption") && !is_html_tag(scope, c, "colgroup")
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
            if let Some(doc) = owner_doc_of(scope, global, this) {
                if let Some(created) = create_html_el(scope, doc, "tfoot") {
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
            if let Some(doc) = owner_doc_of(scope, global, this) {
                if let Some(created) = create_html_el(scope, doc, "tbody") {
                    if let Some(last_tb) = collect_table_tbodies(scope, this).pop() {
                        let ref_node = get_prop(scope, last_tb, "nextSibling")
                            .unwrap_or_else(|| v8::null(scope).into());
                        let _ = call_method(scope, this, "insertBefore", &[created, ref_node]);
                    } else {
                        let _ = call_method(scope, this, "appendChild", &[created]);
                    }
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
            if let Some(doc) = owner_doc_of(scope, global, this) {
                if let Some(created) = create_html_el(scope, doc, "caption") {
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
        // 0: HTMLTableRowElement.cells (live HTMLCollection)
        0 => {
            if let Some(col) = get_or_create_live_table_collection(scope, global, this, 3) {
                rv.set(col);
            }
        }
        // 1: HTMLTableRowElement.rowIndex
        1 => {
            let Some(p) = get_prop(scope, this, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Integer::new(scope, -1).into());
                return;
            };
            let tbl = if is_html_tag(scope, p, "table") {
                Some(p)
            } else if is_html_table_section(scope, p) {
                get_prop(scope, p, "parentNode")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .filter(|&gp| is_html_tag(scope, gp, "table"))
            } else {
                None
            };
            let Some(tbl) = tbl else {
                rv.set(v8::Integer::new(scope, -1).into());
                return;
            };
            let rows = collect_table_rows(scope, tbl);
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
            let rows = if is_html_tag(scope, p, "table") {
                collect_table_rows(scope, p)
            } else if is_html_table_section(scope, p) {
                collect_section_rows(scope, p)
            } else {
                rv.set(v8::Integer::new(scope, -1).into());
                return;
            };
            let pos = rows
                .iter()
                .position(|r| r.strict_equals(this.into()))
                .map(|p| p as i32)
                .unwrap_or(-1);
            rv.set(v8::Integer::new(scope, pos).into());
        }
        // 3: HTMLTableCellElement.cellIndex
        3 => {
            let Some(p) = get_prop(scope, this, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                rv.set(v8::Integer::new(scope, -1).into());
                return;
            };
            if !is_html_tag(scope, p, "tr") {
                rv.set(v8::Integer::new(scope, -1).into());
                return;
            }
            let cells = collect_row_cells(scope, p);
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
    if kind == 1
        && !super::finalize_ladders::check_min_args(
            scope,
            args.length(),
            1,
            "HTMLTableRowElement",
            "deleteCell",
        )
    {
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
    let cells = collect_row_cells(scope, this);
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
            if let Some(doc) = owner_doc_of(scope, global, this) {
                if let Some(cell) = create_html_el(scope, doc, "td") {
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
            if index < -1 || index >= cells.len() as i64 {
                let msg = format!(
                    "Failed to execute 'deleteCell' on 'HTMLTableRowElement': The index provided ({index}) is out of range."
                );
                throw_dom_exception(scope, &msg, "IndexSizeError");
                return;
            }
            if cells.is_empty() {
                return;
            }
            let c = if index == -1 {
                *cells.last().unwrap()
            } else {
                cells[index as usize]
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
            if k == 8 {
                super::finalize_ladders::mark_self_arity(
                    scope,
                    f,
                    "HTMLTableElement",
                    name,
                    1,
                    false,
                );
            }
            def_ecw_val(scope, oc, tp, name, f.into());
        }
    }

    if let Some(sp) = sec_p {
        let d5: Local<v8::Value> = v8::Integer::new(scope, 5).into();
        def_acc_data(scope, sp, "rows", cb_table_get, None, Some(d5));
        for (name, k) in [("insertRow", 9), ("deleteRow", 10)] {
            let dv: Local<v8::Value> = v8::Integer::new(scope, k).into();
            let f = mk_fn(scope, cb_table_method, name, 1, dv);
            if k == 10 {
                super::finalize_ladders::mark_self_arity(
                    scope,
                    f,
                    "HTMLTableSectionElement",
                    name,
                    1,
                    false,
                );
            }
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
            if k == 1 {
                super::finalize_ladders::mark_self_arity(
                    scope,
                    f,
                    "HTMLTableRowElement",
                    name,
                    1,
                    false,
                );
            }
            def_ecw_val(scope, oc, rp, name, f.into());
        }
    }

    if let Some(cp) = cell_p {
        let d3: Local<v8::Value> = v8::Integer::new(scope, 3).into();
        def_acc_data(scope, cp, "cellIndex", cb_row_get, None, Some(d3));
    }
}
