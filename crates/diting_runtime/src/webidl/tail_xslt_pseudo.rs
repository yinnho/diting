//! Native Rust implementation of `tail_members.js` Part 4 (Phase D1b):
//! `XSLTProcessor`, Chrome 157 `Iterator.prototype.{join, includes}`,
//! `CSSPseudoElement` + `Element.prototype.pseudo`, and the unified
//! `install_tail_members` entry point.

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::{illegal_invocation as illegal, throw_type_error as fail};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_canvas_range::install_tail_canvas_range;
use super::tail_chrome157::install_tail_chrome157;
use super::tail_dom_canvas::{
    alloc_pair_slot, alloc_patch_slot, as_obj, cb_enter, check_brand, def_m_i32,
    ensure_to_string_tag, get_fn, get_obj, install_tail_dom_canvas, new_wm, obj_create_proto,
    proto_of, require_args, seat_ctor_last, seat_proto_str, wm_get_obj,
};
use super::tail_media_css::install_tail_media_css;
use super::tail_transports::{def_wm_ro, install_tail_transports};
use super::tail_xr_events::install_tail_xr_events;
use super::v8_util::{ctx_obj, read_slot_arr, read_slot_obj};
use super::value_families::is_instance_of_global;
use v8::{FunctionCallbackInfo, Local};

pub(crate) fn tail_xslt_pseudo_external_refs() -> [RawCb; 3] {
    [cb_xslt_op, cb_iter_op, cb_elem_pseudo]
}

// ---------------------------------------------------------------------------
// 1. XSLTProcessor
// ---------------------------------------------------------------------------

fn xslt_use<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    wm_slot: i32,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !check_brand(scope, global, this.into(), "XSLTProcessor") {
        return None;
    }
    let wm = read_slot_obj(scope, global, wm_slot)?;
    if let Some(o) = wm_get_obj(scope, wm, this.into()) {
        return Some(o);
    }
    let rec = v8::Object::new(scope);
    let (nv, params) = (v8::null(scope), v8::Map::new(scope));
    set_prop(scope, rec, "sheet", nv.into());
    set_prop(scope, rec, "params", params.into());
    wm_set(scope, wm, this.into(), rec.into());
    Some(rec)
}

fn xslt_params<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    rec: Local<v8::Object>,
) -> Option<Local<'s, v8::Map>> {
    get_prop(scope, rec, "params").and_then(|v| Local::<v8::Map>::try_from(v).ok())
}

fn node_type_num(scope: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>) -> i32 {
    get_prop(scope, o, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

fn check_dom_node(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, method: &str) -> bool {
    if as_obj(v).is_some_and(|o| matches!(node_type_num(scope, o), 1..=11)) {
        return true;
    }
    fail(
        scope,
        &format!(
            "Failed to execute '{method}' on 'XSLTProcessor': parameter 1 is not of type 'Node'."
        ),
    );
    false
}

fn node_local_name(scope: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>) -> String {
    if let Some(s) = get_prop(scope, o, "localName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
    {
        return s;
    }
    let raw = get_prop(scope, o, "nodeName")
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    raw.rsplit_once(':')
        .map_or(raw.as_str(), |(_, tail)| tail)
        .to_string()
}

fn nodes_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(cn) = get_obj(scope, node, "content").and_then(|c| get_obj(scope, c, "childNodes"))
    {
        if get_prop(scope, cn, "length")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            > 0
        {
            return Some(cn);
        }
    }
    get_obj(scope, node, "childNodes")
}

fn xslt_select(
    scope: &mut v8::PinScope<'_, '_>,
    src: Option<Local<v8::Object>>,
    sel: &str,
) -> String {
    let Some(s) = src.filter(|_| !sel.is_empty()) else {
        return String::new();
    };
    let target = if node_local_name(scope, s) == sel {
        Some(s)
    } else {
        v8::String::new(scope, sel)
            .and_then(|ss| call_method(scope, s, "getElementsByTagName", &[ss.into()]))
            .and_then(as_obj)
            .and_then(|list| list.get_index(scope, 0))
            .and_then(as_obj)
    };
    target
        .and_then(|o| get_prop(scope, o, "textContent"))
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
fn xslt_fill<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'s, v8::Object>,
    ce_fn: Local<'s, v8::Function>,
    ct_fn: Local<'s, v8::Function>,
    src: Option<Local<'s, v8::Object>>,
    parent: Local<'s, v8::Object>,
    node: Local<'s, v8::Object>,
    ancestors: &mut Vec<Local<'s, v8::Object>>,
) {
    if ancestors.len() >= 64 || ancestors.iter().any(|a| a.strict_equals(node.into())) {
        return;
    }
    ancestors.push(node);
    let (Some(kids), Some(append_fn)) =
        (nodes_of(scope, node), get_fn(scope, parent, "appendChild"))
    else {
        ancestors.pop();
        return;
    };
    let len = get_prop(scope, kids, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(65536);
    for i in 0..len {
        let Some(c) = kids.get_index(scope, i).and_then(as_obj) else {
            continue;
        };
        match node_type_num(scope, c) {
            3 => {
                if let Some(dv) = get_prop(scope, c, "data") {
                    if !dv.to_rust_string_lossy(scope).trim().is_empty() {
                        if let Some(tn) = ct_fn.call(scope, doc.into(), &[dv]) {
                            let _ = append_fn.call(scope, parent.into(), &[tn]);
                        }
                    }
                }
            }
            1 => {
                let ln = node_local_name(scope, c);
                if ln == "value-of" {
                    let sk = v8_str(scope, "select");
                    let sel = call_method(scope, c, "getAttribute", &[sk.into()])
                        .filter(|v| !v.is_null_or_undefined())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let text = xslt_select(scope, src, &sel);
                    let Some(ts) = v8::String::new(scope, &text) else {
                        ancestors.pop();
                        return;
                    };
                    if let Some(tn) = ct_fn.call(scope, doc.into(), &[ts.into()]) {
                        let _ = append_fn.call(scope, parent.into(), &[tn]);
                    }
                } else {
                    let Some(lns) = v8::String::new(scope, &ln) else {
                        ancestors.pop();
                        return;
                    };
                    if let Some(elem) = ce_fn
                        .call(scope, doc.into(), &[lns.into()])
                        .and_then(as_obj)
                    {
                        xslt_fill(scope, doc, ce_fn, ct_fn, src, elem, c, ancestors);
                        let _ = append_fn.call(scope, parent.into(), &[elem.into()]);
                    }
                }
            }
            _ => {}
        }
    }
    ancestors.pop();
}

fn xslt_produce<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    sheet: Local<'s, v8::Object>,
    source: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let root = if node_type_num(scope, sheet) == 9 {
        get_obj(scope, sheet, "documentElement")?
    } else {
        sheet
    };
    if node_local_name(scope, root) != "stylesheet" {
        return None;
    }
    let root_kids = nodes_of(scope, root)?;
    let rlen = get_prop(scope, root_kids, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut tmpl = None;
    for i in 0..rlen {
        if let Some(c) = root_kids.get_index(scope, i).and_then(as_obj) {
            if node_type_num(scope, c) == 1 && node_local_name(scope, c) == "template" {
                tmpl = Some(c);
                break;
            }
        }
    }
    let tmpl = tmpl?;
    let src = if node_type_num(scope, source) == 9 {
        get_obj(scope, source, "documentElement")
    } else {
        Some(source)
    };
    let tmpl_kids = nodes_of(scope, tmpl)?;
    let tlen = get_prop(scope, tmpl_kids, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut elems = Vec::new();
    for i in 0..tlen {
        if let Some(c) = tmpl_kids.get_index(scope, i).and_then(as_obj) {
            if node_type_num(scope, c) == 1 {
                elems.push(c);
            }
        }
    }
    if elems.len() != 1 {
        return None;
    }
    let doc = get_obj(scope, global, "document")?;
    let (ce_fn, ct_fn) = (
        get_fn(scope, doc, "createElement")?,
        get_fn(scope, doc, "createTextNode")?,
    );
    let root_ln = node_local_name(scope, elems[0]);
    let lns = v8::String::new(scope, &root_ln)?;
    let out_el = ce_fn
        .call(scope, doc.into(), &[lns.into()])
        .and_then(as_obj)?;
    let mut ancestors = Vec::new();
    xslt_fill(
        scope,
        doc,
        ce_fn,
        ct_fn,
        src,
        out_el,
        elems[0],
        &mut ancestors,
    );
    let doc_out = v8::Object::new(scope);
    let nine = v8::Integer::new(scope, 9);
    set_prop(scope, doc_out, "nodeType", nine.into());
    set_prop(scope, doc_out, "documentElement", out_el.into());
    Some(doc_out)
}

fn param_key<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ns: Local<v8::Value>,
    name: Local<v8::Value>,
) -> Option<Local<'s, v8::String>> {
    let ns_s = if ns.is_null_or_undefined() {
        String::new()
    } else {
        ns.to_string(scope)?.to_rust_string_lossy(scope)
    };
    let nm_s = name.to_string(scope)?.to_rust_string_lossy(scope);
    v8::String::new(scope, &format!("{ns_s}\0{nm_s}"))
}

// Data = (wm_slot << 3) | op:
// 0=importStylesheet, 1=transformToDocument, 2=transformToFragment,
// 3=setParameter, 4=getParameter, 5=removeParameter, 6=clearParameters, 7=reset
unsafe extern "C" fn cb_xslt_op(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let Some(rec) = xslt_use(scope, global, packed >> 3, args.this()) else {
        return;
    };
    match packed & 7 {
        0 => {
            if require_args(scope, &args, 1, "importStylesheet", "XSLTProcessor")
                && check_dom_node(scope, args.get(0), "importStylesheet")
            {
                set_prop(scope, rec, "sheet", args.get(0));
            }
        }
        1 => {
            if !require_args(scope, &args, 1, "transformToDocument", "XSLTProcessor")
                || !check_dom_node(scope, args.get(0), "transformToDocument")
            {
                return;
            }
            let out = get_obj(scope, rec, "sheet")
                .zip(as_obj(args.get(0)))
                .and_then(|(sheet, src)| xslt_produce(scope, global, sheet, src));
            rv.set(out.map_or_else(|| v8::null(scope).into(), Into::into));
        }
        2 => {
            if !require_args(scope, &args, 2, "transformToFragment", "XSLTProcessor")
                || !check_dom_node(scope, args.get(0), "transformToFragment")
            {
                return;
            }
            let Some(owner) = as_obj(args.get(1)).filter(|&o| node_type_num(scope, o) == 9) else {
                fail(
                    scope,
                    "Failed to execute 'transformToFragment' on 'XSLTProcessor': parameter 2 is not of type 'Document'.",
                );
                return;
            };
            let de = get_obj(scope, rec, "sheet")
                .zip(as_obj(args.get(0)))
                .and_then(|(sheet, src)| xslt_produce(scope, global, sheet, src))
                .and_then(|made| get_obj(scope, made, "documentElement"));
            let (Some(de), Some(cf)) = (de, get_fn(scope, owner, "createDocumentFragment")) else {
                rv.set(v8::null(scope).into());
                return;
            };
            let Some(frag) = cf.call(scope, owner.into(), &[]).and_then(as_obj) else {
                return;
            };
            let tv = v8::Boolean::new(scope, true);
            if let Some(cloned) = call_method(scope, de, "cloneNode", &[tv.into()]) {
                let _ = call_method(scope, frag, "appendChild", &[cloned]);
            }
            rv.set(frag.into());
        }
        3 => {
            if require_args(scope, &args, 3, "setParameter", "XSLTProcessor") {
                if let (Some(k), Some(m)) = (
                    param_key(scope, args.get(0), args.get(1)),
                    xslt_params(scope, rec),
                ) {
                    let _ = m.set(scope, k.into(), args.get(2));
                }
            }
        }
        4 => {
            if !require_args(scope, &args, 2, "getParameter", "XSLTProcessor") {
                return;
            }
            let Some(k) = param_key(scope, args.get(0), args.get(1)) else {
                return;
            };
            let val = xslt_params(scope, rec)
                .and_then(|m| m.get(scope, k.into()))
                .filter(|v| !v.is_undefined())
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(val);
        }
        5 => {
            if require_args(scope, &args, 2, "removeParameter", "XSLTProcessor") {
                if let (Some(k), Some(m)) = (
                    param_key(scope, args.get(0), args.get(1)),
                    xslt_params(scope, rec),
                ) {
                    let _ = m.delete(scope, k.into());
                }
            }
        }
        6 | 7 => {
            if (packed & 7) == 7 {
                let nv = v8::null(scope);
                set_prop(scope, rec, "sheet", nv.into());
            }
            if let Some(m) = xslt_params(scope, rec) {
                m.clear();
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// 2. Chrome 157 Iterator.prototype.{join, includes}
// ---------------------------------------------------------------------------

fn iter_close_suppress(scope: &mut v8::PinScope<'_, '_>, iter: Local<'_, v8::Value>) {
    if let Some(obj) = as_obj(iter) {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, obj, "return", &[]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

fn iter_next_step<'s>(
    sub: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    nk: Local<'_, v8::String>,
    dk: Local<'_, v8::String>,
    vk: Local<'_, v8::String>,
) -> Option<Option<Local<'s, v8::Value>>> {
    let next_val = this.get(sub, nk.into())?;
    let Ok(next_fn) = Local::<v8::Function>::try_from(next_val) else {
        fail(sub, "this.next is not a function");
        return None;
    };
    let step_val = next_fn.call(sub, this.into(), &[])?;
    let Some(step) = as_obj(step_val) else {
        fail(sub, "Iterator result is not an object");
        return None;
    };
    if step.get(sub, dk.into())?.boolean_value(sub) {
        return Some(None);
    }
    Some(Some(step.get(sub, vk.into())?))
}

// Data: 0=Iterator.prototype.join, 1=Iterator.prototype.includes
unsafe extern "C" fn cb_iter_op(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv);
    let this = args.this();
    let (nk, dk, vk) = (
        v8_str(scope, "next"),
        v8_str(scope, "done"),
        v8_str(scope, "value"),
    );
    if args.data().int32_value(scope).unwrap_or(0) != 0 {
        let target = args.get(0);
        let mut steps = 0usize;
        loop {
            if (steps & 0x3ff) == 0 && scope.is_execution_terminating() {
                return;
            }
            steps += 1;
            v8::scope!(let sub, scope);
            match iter_next_step(sub, this, nk, dk, vk) {
                None => return,
                Some(None) => break,
                Some(Some(val)) if val.same_value_zero(target) => {
                    rv.set(v8::Boolean::new(sub, true).into());
                    return;
                }
                Some(Some(_)) => {}
            }
        }
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    }
    if !this.is_object() && !this.is_function() {
        fail(scope, "Iterator.prototype.join called on non-object");
        return;
    }
    let sep = if args.length() > 0 && !args.get(0).is_undefined() {
        let Some(s) = args.get(0).to_string(scope) else {
            iter_close_suppress(scope, this.into());
            return;
        };
        s.to_rust_string_lossy(scope)
    } else {
        ",".to_string()
    };
    const MAX_JOIN_BYTES: usize = 64 * 1024 * 1024;
    let (mut out, mut utf16_len, sep_u16, mut first, mut steps) = (
        String::new(),
        0usize,
        sep.encode_utf16().count(),
        true,
        0usize,
    );
    loop {
        if (steps & 0x3ff) == 0 && scope.is_execution_terminating() {
            return;
        }
        steps += 1;
        v8::scope!(let sub, scope);
        let val = match iter_next_step(sub, this, nk, dk, vk) {
            None => return,
            Some(None) => break,
            Some(Some(v)) => v,
        };
        let piece = if !val.is_null_or_undefined() {
            let v_res = {
                v8::tc_scope!(let tc, sub);
                match val.to_string(tc) {
                    Some(vs) => Ok(vs),
                    None => {
                        let ex = tc.exception();
                        tc.reset();
                        Err(ex)
                    }
                }
            };
            let vs = match v_res {
                Ok(vs) => vs,
                Err(ex) => {
                    iter_close_suppress(sub, this.into());
                    if let Some(e) = ex {
                        sub.throw_exception(e);
                    }
                    return;
                }
            };
            Some((vs.length(), vs.to_rust_string_lossy(sub)))
        } else {
            None
        };
        let add_u16 = (if first { 0 } else { sep_u16 }) + piece.as_ref().map_or(0, |(n, _)| *n);
        let add_bytes =
            (if first { 0 } else { sep.len() }) + piece.as_ref().map_or(0, |(_, s)| s.len());
        if utf16_len.saturating_add(add_u16) > v8::String::MAX_LENGTH
            || out.len().saturating_add(add_bytes) > MAX_JOIN_BYTES
        {
            iter_close_suppress(sub, this.into());
            let msg = v8_str(sub, "Invalid string length");
            let err = v8::Exception::range_error(sub, msg);
            sub.throw_exception(err);
            return;
        }
        if !first {
            out.push_str(&sep);
        }
        first = false;
        if let Some((_, ps)) = piece {
            out.push_str(&ps);
        }
        utf16_len += add_u16;
    }
    if let Some(res) = v8::String::new(scope, &out) {
        rv.set(res.into());
    } else {
        let msg = v8_str(scope, "Invalid string length");
        let err = v8::Exception::range_error(scope, msg);
        scope.throw_exception(err);
    }
}

// ---------------------------------------------------------------------------
// 3. CSSPseudoElement & Element.prototype.pseudo
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_elem_pseudo(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(pair) = read_slot_arr(scope, global, idx) else {
        illegal(scope);
        return;
    };
    let (Some(slots_wm), Some(cache_wm)) = (ctx_obj(scope, pair, 0), ctx_obj(scope, pair, 1))
    else {
        illegal(scope);
        return;
    };
    let parent = args.this();
    let on_el = is_instance_of_global(scope, global, parent.into(), "Element");
    let pseudo_rec = wm_get_obj(scope, slots_wm, parent.into());
    if !on_el && pseudo_rec.is_none() {
        illegal(scope);
        return;
    }
    if args.length() < 1 {
        let iface = if on_el { "Element" } else { "CSSPseudoElement" };
        fail(
            scope,
            &format!(
                "Failed to execute 'pseudo' on '{iface}': 1 argument required, but only 0 present."
            ),
        );
        return;
    }
    let Some(ts) = args.get(0).to_string(scope) else {
        return;
    };
    if !matches!(
        ts.to_rust_string_lossy(scope).as_str(),
        "::before" | "::after" | "::marker" | "::backdrop" | "::view-transition"
    ) {
        rv.set(v8::null(scope).into());
        return;
    }
    let map = wm_get(scope, cache_wm, parent.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .unwrap_or_else(|| {
            let m = v8::Map::new(scope);
            wm_set(scope, cache_wm, parent.into(), m.into());
            m
        });
    if let Some(cached) = map.get(scope, ts.into()).filter(|v| !v.is_undefined()) {
        rv.set(cached);
        return;
    }
    let Some(obj) =
        proto_of(scope, global, "CSSPseudoElement").and_then(|cp| obj_create_proto(scope, cp))
    else {
        return;
    };
    let element: Local<v8::Value> = if on_el {
        parent.into()
    } else {
        pseudo_rec
            .and_then(|r| get_prop(scope, r, "element"))
            .unwrap_or_else(|| parent.into())
    };
    let rec = v8::Object::new(scope);
    set_prop(scope, rec, "type", ts.into());
    set_prop(scope, rec, "element", element);
    set_prop(scope, rec, "parent", parent.into());
    wm_set(scope, slots_wm, obj.into(), rec.into());
    let _ = map.set(scope, ts.into(), obj.into());
    rv.set(obj.into());
}

// ---------------------------------------------------------------------------
// Unified entry point replacing `tail_members.js`
// ---------------------------------------------------------------------------

pub fn install_tail_members(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    install_tail_dom_canvas(scope, global, wm);
    install_tail_canvas_range(scope, global, wm);
    install_tail_media_css(scope, global, wm);
    install_tail_transports(scope, global, wm);
    install_tail_chrome157(scope, global);
    install_tail_xr_events(scope, global, wm);

    if let Some(xp) = proto_of(scope, global, "XSLTProcessor") {
        if let Some(xwm) = new_wm(scope, global) {
            let slot = alloc_patch_slot(scope, global, xwm.into());
            for (op, name, len) in [
                (0, "importStylesheet", 1),
                (1, "transformToDocument", 1),
                (2, "transformToFragment", 2),
                (3, "setParameter", 3),
                (4, "getParameter", 2),
                (5, "removeParameter", 2),
                (6, "clearParameters", 0),
                (7, "reset", 0),
            ] {
                def_m_i32(scope, xp, name, len, cb_xslt_op, (slot << 3) | op);
            }
            seat_proto_str(
                scope,
                xp,
                "clearParameters getParameter importStylesheet removeParameter reset setParameter transformToDocument transformToFragment constructor",
            );
        }
    }
    if let Some(ip) = proto_of(scope, global, "Iterator") {
        def_m_i32(scope, ip, "join", 1, cb_iter_op, 0);
        def_m_i32(scope, ip, "includes", 1, cb_iter_op, 1);
    }
    if let (Some(cp), Some(ep)) = (
        proto_of(scope, global, "CSSPseudoElement"),
        proto_of(scope, global, "Element"),
    ) {
        if let (Some(slots_wm), Some(cache_wm)) = (new_wm(scope, global), new_wm(scope, global)) {
            for name in ["type", "element", "parent"] {
                def_wm_ro(scope, global, cp, name, slots_wm, Some(name), None);
            }
            let pair_slot = alloc_pair_slot(scope, global, slots_wm.into(), cache_wm.into());
            def_m_i32(scope, cp, "pseudo", 1, cb_elem_pseudo, pair_slot);
            def_m_i32(scope, ep, "pseudo", 1, cb_elem_pseudo, pair_slot);
            seat_ctor_last(scope, global, cp);
            ensure_to_string_tag(scope, cp, "CSSPseudoElement");
        }
    }
}
