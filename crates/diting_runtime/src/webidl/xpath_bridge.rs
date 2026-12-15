//! XPath evaluation bridge, document-order sorting, result coercion, and
//! MutationObserver version tracking (Phase C3c-2).

use super::convert::{new_dom_exception, throw_type_error};
use super::finalize_window::wm_set;
use super::value_families::{call_method, object_create};
use v8::Local;

pub(crate) use super::v8_util::ctx_obj;

pub(crate) fn is_iter(t: i32) -> bool {
    t == 4 || t == 5
}
pub(crate) fn is_snap(t: i32) -> bool {
    t == 6 || t == 7
}
pub(crate) fn is_one(t: i32) -> bool {
    t == 8 || t == 9
}

fn throw_syntax_err(scope: &mut v8::PinScope<'_, '_>, pre: &str, expr: &str) {
    let exc = new_dom_exception(
        scope,
        &format!("{pre}: The string '{expr}' is not a valid XPath expression."),
        "SyntaxError",
    );
    scope.throw_exception(exc);
}

fn throw_ns_err(scope: &mut v8::PinScope<'_, '_>, pre: &str, expr: &str) {
    let exc = new_dom_exception(
        scope,
        &format!("{pre}: The string '{expr}' contains unresolvable namespaces."),
        "NamespaceError",
    );
    scope.throw_exception(exc);
}

fn throw_conv_err(scope: &mut v8::PinScope<'_, '_>, pre: &str) {
    let exc = new_dom_exception(
        scope,
        &format!("{pre}: Type conversion failed while evaluating the expression."),
        "SyntaxError",
    );
    scope.throw_exception(exc);
}

pub(crate) fn sync_version(scope: &mut v8::PinScope<'_, '_>, ctx: Local<v8::Array>) -> i32 {
    let Some(st) = ctx_obj(scope, ctx, 0) else {
        return 0;
    };
    let vk = v8::String::new(scope, "version").unwrap();
    let mk = v8::String::new(scope, "mo").unwrap();
    let mut ver = st
        .get(scope, vk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let mo_v = st
        .get(scope, mk.into())
        .unwrap_or_else(|| v8::null(scope).into());
    let mo_obj = if mo_v.is_null() {
        let tc = std::pin::pin!(v8::TryCatch::new(scope));
        let mut tc = tc.init();
        let global = tc.get_current_context().global(&tc);
        let mok = v8::String::new(&tc, "MutationObserver").unwrap();
        let dk = v8::String::new(&tc, "document").unwrap();
        let created = (|| {
            let mo_ctor = Local::<v8::Function>::try_from(global.get(&tc, mok.into())?).ok()?;
            let noop = ctx.get_index(&tc, 6)?;
            let doc = global.get(&tc, dk.into())?;
            let inst = mo_ctor.new_instance(&tc, &[noop])?;
            let opts = v8::Object::new(&tc);
            let true_v: Local<v8::Value> = v8::Boolean::new(&tc, true).into();
            for opt in ["childList", "subtree", "attributes", "characterData"] {
                let ok = v8::String::new(&tc, opt).unwrap();
                opts.set(&tc, ok.into(), true_v);
            }
            call_method(&mut tc, inst, "observe", &[doc, opts.into()])?;
            Some(inst)
        })();
        if tc.has_caught() {
            tc.reset();
            st.set(&tc, mk.into(), v8::Boolean::new(&tc, false).into());
            None
        } else if let Some(inst) = created {
            st.set(&tc, mk.into(), inst.into());
            Some(inst)
        } else {
            st.set(&tc, mk.into(), v8::Boolean::new(&tc, false).into());
            None
        }
    } else if mo_v.is_object() {
        Local::<v8::Object>::try_from(mo_v).ok()
    } else {
        None
    };

    if let Some(mo) = mo_obj {
        if let Some(rs) = call_method(scope, mo, "takeRecords", &[])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if rs.length() > 0 {
                ver = ver.wrapping_add(1);
                st.set(scope, vk.into(), v8::Integer::new(scope, ver).into());
            }
        }
    }
    ver
}

fn build_index_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    maps: Local<'_, v8::Map>,
    root: Local<'_, v8::Object>,
) -> Local<'s, v8::Map> {
    if let Some(m) = maps
        .get(scope, root.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        return m;
    }
    let m = v8::Map::new(scope);
    let fk = v8::String::new(scope, "firstChild").unwrap();
    let nk = v8::String::new(scope, "nextSibling").unwrap();
    const MAX_ORDER_NODES: i32 = 262_144;
    let mut stack: Vec<Local<v8::Object>> = vec![root];
    let mut idx = 0i32;
    while let Some(n) = stack.pop() {
        if idx >= MAX_ORDER_NODES || ((idx & 0x3ff) == 0 && scope.is_execution_terminating()) {
            break;
        }
        if m.has(scope, n.into()).unwrap_or(false) {
            continue;
        }
        let _ = m.set(scope, n.into(), v8::Integer::new(scope, idx).into());
        idx += 1;
        let mut kids: Vec<Local<v8::Object>> = Vec::new();
        let mut cur = n.get(scope, fk.into());
        while let Some(cv) = cur {
            if kids.len() >= MAX_ORDER_NODES as usize
                || ((kids.len() & 0x3ff) == 0 && scope.is_execution_terminating())
            {
                break;
            }
            let Ok(co) = Local::<v8::Object>::try_from(cv) else {
                break;
            };
            if m.has(scope, co.into()).unwrap_or(false) {
                break;
            }
            kids.push(co);
            cur = co.get(scope, nk.into());
        }
        for k in kids.into_iter().rev() {
            stack.push(k);
        }
    }
    let _ = maps.set(scope, root.into(), m.into());
    m
}

fn root_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    start: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    let pk = v8::String::new(scope, "parentNode").unwrap();
    let mut r = start;
    let mut steps = 0usize;
    while let Some(po) = r
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if steps >= 16_384
            || po.strict_equals(r.into())
            || ((steps & 0x3ff) == 0 && scope.is_execution_terminating())
        {
            break;
        }
        steps += 1;
        r = po;
    }
    r
}

fn sort_doc_order<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    nodes: Local<'s, v8::Array>,
) -> Local<'s, v8::Array> {
    let len = nodes.length();
    if len <= 1 {
        return nodes;
    }
    let maps = v8::Map::new(scope);
    let root_ids = v8::Map::new(scope);
    let mut next_root_id = 1i32;
    let ntk = v8::String::new(scope, "nodeType").unwrap();
    let oek = v8::String::new(scope, "ownerElement").unwrap();

    let mut keyed: Vec<(u32, i32, i64)> = Vec::with_capacity(len as usize);
    for i in 0..len {
        let Some(no) = nodes
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            keyed.push((i, 0, -1));
            continue;
        };
        let nt = no
            .get(scope, ntk.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let (target, offset) = if nt == 2 {
            match no
                .get(scope, oek.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                Some(el) => (el, 32i64),
                None => {
                    keyed.push((i, 0, -1));
                    continue;
                }
            }
        } else {
            (no, 0i64)
        };
        let r = root_of(scope, target);
        let rid = if let Some(rv) = root_ids.get(scope, r.into()) {
            rv.int32_value(scope).unwrap_or(0)
        } else {
            let id = next_root_id;
            next_root_id += 1;
            let _ = root_ids.set(scope, r.into(), v8::Integer::new(scope, id).into());
            id
        };
        let im = build_index_map(scope, maps, r);
        let pos = im
            .get(scope, target.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0) as i64;
        keyed.push((i, rid, pos * 64 + offset));
    }

    keyed.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
    let out = v8::Array::new(scope, keyed.len() as i32);
    for (dst, (src, _, _)) in keyed.into_iter().enumerate() {
        if let Some(v) = nodes.get_index(scope, src) {
            out.set_index(scope, dst as u32, v);
        }
    }
    out
}

fn node_string_value(scope: &mut v8::PinScope<'_, '_>, n: Local<v8::Object>) -> String {
    let ntk = v8::String::new(scope, "nodeType").unwrap();
    let nt = n
        .get(scope, ntk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 2 {
        let vk = v8::String::new(scope, "value").unwrap();
        return n
            .get(scope, vk.into())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
    }
    if nt == 3 || nt == 8 {
        let dk = v8::String::new(scope, "data").unwrap();
        return n
            .get(scope, dk.into())
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
    }
    let fk = v8::String::new(scope, "firstChild").unwrap();
    let nk = v8::String::new(scope, "nextSibling").unwrap();
    let dk = v8::String::new(scope, "data").unwrap();
    let mut out = String::new();
    let mut stack: Vec<Local<v8::Object>> = vec![n];
    while let Some(cur) = stack.pop() {
        if !cur.strict_equals(n.into()) {
            let cnt = cur
                .get(scope, ntk.into())
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if cnt == 3 {
                if let Some(dv) = cur
                    .get(scope, dk.into())
                    .filter(|v| !v.is_null_or_undefined())
                {
                    out.push_str(&dv.to_rust_string_lossy(scope));
                }
                continue;
            }
            if cnt != 1 {
                continue;
            }
        }
        let mut kids: Vec<Local<v8::Object>> = Vec::new();
        let mut c = cur.get(scope, fk.into());
        while let Some(co) = c.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
            kids.push(co);
            c = co.get(scope, nk.into());
        }
        for k in kids.into_iter().rev() {
            stack.push(k);
        }
    }
    out
}

enum XPathOut<'s> {
    Number(f64),
    String(String),
    Bool(bool),
    Nodes(Local<'s, v8::Array>),
}

fn out_to_str(scope: &mut v8::PinScope<'_, '_>, out: &XPathOut<'_>) -> String {
    match out {
        XPathOut::String(s) => s.clone(),
        XPathOut::Number(n) => {
            if n.is_nan() {
                "NaN".to_string()
            } else if *n == 0.0 {
                "0".to_string()
            } else if !n.is_finite() {
                if *n > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
            } else {
                v8::Number::new(scope, *n)
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| n.to_string())
            }
        }
        XPathOut::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        XPathOut::Nodes(arr) => arr
            .get_index(scope, 0)
            .filter(|_| arr.length() > 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|o| node_string_value(scope, o))
            .unwrap_or_default(),
    }
}

fn out_to_number(scope: &mut v8::PinScope<'_, '_>, out: &XPathOut<'_>) -> f64 {
    match out {
        XPathOut::Number(n) => *n,
        XPathOut::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        _ => {
            let s = out_to_str(scope, out);
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return f64::NAN;
            }
            v8::String::new(scope, trimmed)
                .unwrap()
                .to_number(scope)
                .map(|n| n.value())
                .unwrap_or(f64::NAN)
        }
    }
}

fn make_result<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    out: XPathOut<'s>,
    want: u32,
    pre: &str,
) -> Option<Local<'s, v8::Value>> {
    let mut ty = if want > 9 { 0 } else { want as i32 };
    if ty == 0 {
        ty = match &out {
            XPathOut::Number(_) => 1,
            XPathOut::String(_) => 2,
            XPathOut::Bool(_) => 3,
            XPathOut::Nodes(_) => 4,
        };
    }
    let rp = ctx_obj(scope, ctx, 4)?;
    let r = object_create(scope, rp)?;
    let s = v8::Object::new(scope);
    let set_f = |sc: &mut v8::PinScope<'_, '_>, k: &str, v: Local<v8::Value>| {
        let sk = v8::String::new(sc, k).unwrap();
        s.set(sc, sk.into(), v);
    };
    set_f(scope, "type", v8::Integer::new(scope, ty).into());
    set_f(scope, "value", v8::null(scope).into());
    set_f(scope, "nodes", v8::Array::new(scope, 0).into());
    set_f(scope, "idx", v8::Integer::new(scope, 0).into());
    set_f(scope, "invalid", v8::Boolean::new(scope, false).into());
    set_f(scope, "version", v8::Integer::new(scope, 0).into());

    if ty == 1 || ty == 2 || ty == 3 {
        let val: Local<v8::Value> = if ty == 1 {
            let num = out_to_number(scope, &out);
            v8::Number::new(scope, num).into()
        } else if ty == 2 {
            let st = out_to_str(scope, &out);
            v8::String::new(scope, &st).unwrap().into()
        } else {
            let b = match &out {
                XPathOut::Bool(b) => *b,
                XPathOut::Number(n) => *n != 0.0 && !n.is_nan(),
                XPathOut::String(st) => !st.is_empty(),
                XPathOut::Nodes(arr) => arr.length() > 0,
            };
            v8::Boolean::new(scope, b).into()
        };
        set_f(scope, "value", val);
    } else {
        let XPathOut::Nodes(mut nodes) = out else {
            throw_type_error(
                scope,
                &format!(
                    "{pre}: The result is not a node set, and therefore cannot be converted to the desired type."
                ),
            );
            return None;
        };
        if ty == 5 || ty == 7 || ty == 9 {
            nodes = sort_doc_order(scope, nodes);
        }
        if ty == 8 || ty == 9 {
            let sliced = v8::Array::new(scope, i32::from(nodes.length() > 0));
            if nodes.length() > 0 {
                if let Some(first) = nodes.get_index(scope, 0) {
                    sliced.set_index(scope, 0, first);
                }
            }
            nodes = sliced;
        }
        set_f(scope, "nodes", nodes.into());
        if is_iter(ty) {
            let ver = sync_version(scope, ctx);
            set_f(scope, "version", v8::Integer::new(scope, ver).into());
        }
    }
    let res_wm = ctx_obj(scope, ctx, 1)?;
    wm_set(scope, res_wm, r.into(), s.into());
    Some(r.into())
}

fn global_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Function>> {
    let k = v8::String::new(scope, name).unwrap();
    global
        .get(scope, k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
}

fn wrap_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    list: Local<'_, v8::Array>,
    standalone_ctx: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Array> {
    let global = scope.get_current_context().global(scope);
    let out = v8::Array::new(scope, 0);
    let Some(wrap_fn) = global_fn(scope, global, "_wrap") else {
        return out;
    };
    let mk_attr_fn = global_fn(scope, global, "__diting_mkAttr");
    let lift_fn = global_fn(scope, global, "__diting_liftSlot");
    let nid_k = v8::String::new(scope, "nid").unwrap();
    let attr_k = v8::String::new(scope, "attr").unwrap();
    let sa_k = v8::String::new(scope, "standalone_attr").unwrap();
    let name_k = v8::String::new(scope, "name").unwrap();
    let oek = v8::String::new(scope, "ownerElement").unwrap();
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let mut dst = 0u32;

    for i in 0..list.length() {
        let Some(it) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if it
            .get(scope, sa_k.into())
            .is_some_and(|v| v.boolean_value(scope))
        {
            if let Some(sa) = standalone_ctx {
                out.set_index(scope, dst, sa.into());
                dst += 1;
            }
            continue;
        }
        if let Some(nid) = it.get(scope, nid_k.into()).filter(|v| !v.is_undefined()) {
            if let Some(n) = wrap_fn.call(scope, global.into(), &[nid]) {
                if n.boolean_value(scope) {
                    out.set_index(scope, dst, n);
                    dst += 1;
                }
            }
            continue;
        }
        let Some(attr_nid) = it.get(scope, attr_k.into()).filter(|v| !v.is_undefined()) else {
            continue;
        };
        let Some(owner_v) = wrap_fn.call(scope, global.into(), &[attr_nid]) else {
            continue;
        };
        let Ok(owner) = Local::<v8::Object>::try_from(owner_v) else {
            continue;
        };
        let Some(name_v) = it.get(scope, name_k.into()) else {
            continue;
        };
        let Some(val) = call_method(scope, owner, "getAttribute", &[name_v]) else {
            continue;
        };
        if val.is_null() {
            continue;
        }
        let (Some(mk_a), Some(lf)) = (mk_attr_fn, lift_fn) else {
            continue;
        };
        let Some(a) = mk_a.call(scope, global.into(), &[name_v, val, null_v, null_v]) else {
            continue;
        };
        if let Some(slot_o) = lf
            .call(scope, global.into(), &[a])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            slot_o.set(scope, oek.into(), owner_v);
        }
        out.set_index(scope, dst, a);
        dst += 1;
    }
    out
}

pub(crate) fn resolve_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    src: &str,
    resolver: Option<Local<'_, v8::Value>>,
    pre: &str,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let ops_k = v8::String::new(scope, "_OPS").unwrap();
    let ops = Local::<v8::Object>::try_from(global.get(scope, ops_k.into())?).ok()?;
    let src_js: Local<v8::Value> = v8::String::new(scope, src).unwrap().into();
    let raw_s = call_method(scope, ops, "op_xpath_prefixes", &[src_js])?.to_string(scope)?;
    let scanned = Local::<v8::Object>::try_from(v8::json::parse(scope, raw_s)?).ok()?;
    let err_k = v8::String::new(scope, "err").unwrap();
    if scanned
        .get(scope, err_k.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        throw_syntax_err(scope, pre, src);
        return None;
    }
    let ok_k = v8::String::new(scope, "ok").unwrap();
    let map = v8::Object::new(scope);
    if let Some(pfs) = scanned
        .get(scope, ok_k.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let lnu_k = v8::String::new(scope, "lookupNamespaceURI").unwrap();
        let report_fn = global_fn(scope, global, "__diting_reportUncaughtError");
        let report_err = |sc: &mut v8::PinScope<'_, '_>, err: Local<v8::Value>| {
            if let Some(rf) = report_fn {
                let _ = rf.call(sc, global.into(), &[err]);
            }
        };
        for i in 0..pfs.length() {
            let Some(pf) = pfs.get_index(scope, i) else {
                continue;
            };
            let Some(res) = resolver else {
                continue;
            };
            let uri_str: Option<String> = {
                v8::tc_scope!(let tc, scope);
                let call_val: Option<Local<v8::Value>> = if res.is_function() {
                    let rf = Local::<v8::Function>::try_from(res).ok()?;
                    let undef: Local<v8::Value> = v8::undefined(tc).into();
                    rf.call(tc, undef, &[pf])
                } else if res.is_object() {
                    let ro = Local::<v8::Object>::try_from(res).ok()?;
                    match ro.get(tc, lnu_k.into()) {
                        Some(prop) => {
                            if let Ok(lf) = Local::<v8::Function>::try_from(prop) {
                                lf.call(tc, ro.into(), &[pf])
                            } else {
                                let msg = v8::String::new(
                                    tc,
                                    "Property 'lookupNamespaceURI' is not callable.",
                                )
                                .unwrap();
                                let te = v8::Exception::type_error(tc, msg);
                                report_err(tc, te);
                                None
                            }
                        }
                        None => None,
                    }
                } else {
                    None
                };
                if tc.has_caught() {
                    let exc = tc.exception();
                    tc.reset();
                    if let Some(e) = exc {
                        report_err(tc, e);
                    }
                    None
                } else {
                    match call_val {
                        None => None,
                        Some(u) if u.is_null_or_undefined() => None,
                        Some(u) => match u.to_string(tc) {
                            Some(us) => Some(us.to_rust_string_lossy(tc)),
                            None => {
                                let exc = tc.exception();
                                tc.reset();
                                if let Some(e) = exc {
                                    report_err(tc, e);
                                }
                                None
                            }
                        },
                    }
                }
            };
            match uri_str {
                None => {
                    throw_ns_err(scope, pre, src);
                    return None;
                }
                Some(us) => {
                    let v = v8::String::new(scope, &us).unwrap();
                    map.set(scope, pf, v.into());
                }
            }
        }
    }
    Some(map)
}

pub(crate) fn run_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    src: &str,
    node: Local<'_, v8::Object>,
    ty: u32,
    pre: &str,
    resolver: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let map = resolve_map(scope, src, resolver, pre)?;
    let map_json = v8::json::stringify(scope, map.into())?;

    let nid_k = v8::String::new(scope, "_nid").unwrap();
    let raw_nid = node
        .get(scope, nid_k.into())
        .unwrap_or_else(|| v8::undefined(scope).into());
    let (cnid, aname): (Local<v8::Value>, String) = if !raw_nid.is_null_or_undefined() {
        (raw_nid, String::new())
    } else {
        let ntk = v8::String::new(scope, "nodeType").unwrap();
        let oek = v8::String::new(scope, "ownerElement").unwrap();
        let nk = v8::String::new(scope, "name").unwrap();
        let nt = node
            .get(scope, ntk.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if nt == 2 {
            let nm = node
                .get(scope, nk.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if let Some(oe) = node
                .get(scope, oek.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let onid = oe
                    .get(scope, nid_k.into())
                    .unwrap_or_else(|| v8::Integer::new(scope, -1).into());
                (onid, nm)
            } else {
                let vk = v8::String::new(scope, "value").unwrap();
                let val = node
                    .get(scope, vk.into())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                (v8::Integer::new(scope, -2).into(), format!("{nm}\0{val}"))
            }
        } else {
            (v8::Integer::new(scope, -1).into(), String::new())
        }
    };

    let global = scope.get_current_context().global(scope);
    let ops_k = v8::String::new(scope, "_OPS").unwrap();
    let ops = Local::<v8::Object>::try_from(global.get(scope, ops_k.into())?).ok()?;
    let src_js: Local<v8::Value> = v8::String::new(scope, src).unwrap().into();
    let aname_js: Local<v8::Value> = v8::String::new(scope, &aname).unwrap().into();
    let raw_s = call_method(
        scope,
        ops,
        "op_xpath_eval",
        &[src_js, cnid, map_json.into(), aname_js],
    )?
    .to_string(scope)?;
    let parsed = Local::<v8::Object>::try_from(v8::json::parse(scope, raw_s)?).ok()?;
    let err_k = v8::String::new(scope, "err").unwrap();
    if let Some(ev) = parsed
        .get(scope, err_k.into())
        .filter(|v| v.boolean_value(scope))
    {
        match ev.to_rust_string_lossy(scope).as_str() {
            "namespace" => throw_ns_err(scope, pre, src),
            "typeconv" => throw_conv_err(scope, pre),
            _ => throw_syntax_err(scope, pre, src),
        }
        return None;
    }
    let ok_k = v8::String::new(scope, "ok").unwrap();
    let ok = Local::<v8::Object>::try_from(parsed.get(scope, ok_k.into())?).ok()?;
    let kind_k = v8::String::new(scope, "kind").unwrap();
    let kind = ok.get(scope, kind_k.into())?.to_rust_string_lossy(scope);
    let vk = v8::String::new(scope, "v").unwrap();
    let nodes_k = v8::String::new(scope, "nodes").unwrap();
    let out = match kind.as_str() {
        "number" => {
            let v = ok.get(scope, vk.into())?;
            let n = if v.is_string() {
                match v.to_rust_string_lossy(scope).as_str() {
                    "#NaN" => f64::NAN,
                    "#Infinity" => f64::INFINITY,
                    _ => f64::NEG_INFINITY,
                }
            } else {
                v.number_value(scope).unwrap_or(f64::NAN)
            };
            XPathOut::Number(n)
        }
        "string" => XPathOut::String(
            ok.get(scope, vk.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default(),
        ),
        "boolean" => XPathOut::Bool(
            ok.get(scope, vk.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false),
        ),
        _ => {
            let raw_nodes = Local::<v8::Array>::try_from(ok.get(scope, nodes_k.into())?).ok()?;
            XPathOut::Nodes(wrap_nodes(scope, raw_nodes, Some(node)))
        }
    };
    make_result(scope, ctx, out, ty, pre)
}
