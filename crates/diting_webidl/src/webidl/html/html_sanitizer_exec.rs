//! Spec-accurate WICG Sanitizer API configuration normalization, validation,
//! and DOM tree sanitization for `html_insert.rs` / `html_insert_ext.rs`.

use v8::{self, Local};

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, prop_arr, prop_bool, prop_fn, prop_i32, prop_obj, prop_str_lossy,
    prop_u32, set_prop_bool, set_prop_str,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};

use super::html_insert_ext::{NS_SVG, NS_XHTML, elem_ns_str};

const URL_ATTRS: &[&str] = &["href", "cite", "src", "action", "formaction"];
const MAX_SANITIZE_DEPTH: usize = 256;
const MAX_CFG_ITEMS: u32 = 16_384;

fn is_unsafe_elem(local: &str, ns: &str) -> bool {
    if local == "script" && (ns == NS_XHTML || ns == NS_SVG) {
        return true;
    }
    ns == NS_XHTML && matches!(local, "iframe" | "object" | "embed" | "base" | "frame")
}

fn is_js_url(name: &str, value: &str) -> bool {
    if !URL_ATTRS.contains(&name) {
        return false;
    }
    let trimmed = value.trim_matches(|c: char| (c as u32) <= 0x20);
    let mut prefix = [0u8; 11];
    let mut n = 0usize;
    for b in trimmed.bytes() {
        if matches!(b, b'\t' | b'\n' | b'\r') {
            continue;
        }
        prefix[n] = b;
        n += 1;
        if n == 11 {
            break;
        }
    }
    n == 11 && prefix.eq_ignore_ascii_case(b"javascript:")
}

fn parse_name_ns(
    scope: &mut v8::PinScope<'_, '_>,
    item: Local<'_, v8::Value>,
    default_ns: &str,
) -> Option<(String, String)> {
    if item.is_string() {
        return Some((item.to_rust_string_lossy(scope), default_ns.to_string()));
    }
    let obj = as_obj(item)?;
    let name = get_prop(scope, obj, "name")
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))?;
    let ns = match get_prop(scope, obj, "namespace") {
        Some(v) if v.is_null() => String::new(),
        Some(v) if !v.is_undefined() => v.to_rust_string_lossy(scope),
        _ => default_ns.to_string(),
    };
    Some((name, ns))
}

fn make_name_ns_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    ns: &str,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    set_prop_str(scope, o, "name", name);
    set_prop_str(scope, o, "ns", ns);
    o
}

fn parse_attr_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let arr = as_arr(val)?;
    let n = arr.length().min(MAX_CFG_ITEMS);
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    for i in 0..n {
        if let Some(it) = arr.get_index(scope, i)
            && let Some((nm, ns)) = parse_name_ns(scope, it, "")
        {
            let o = make_name_ns_obj(scope, &nm, &ns);
            out.set_index(scope, oi, o.into());
            oi += 1;
        }
    }
    Some(out)
}

fn parse_elem_list_simple<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let arr = as_arr(val)?;
    let n = arr.length().min(MAX_CFG_ITEMS);
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    for i in 0..n {
        if let Some(it) = arr.get_index(scope, i)
            && let Some((nm, ns)) = parse_name_ns(scope, it, NS_XHTML)
        {
            let o = make_name_ns_obj(scope, &nm, &ns);
            out.set_index(scope, oi, o.into());
            oi += 1;
        }
    }
    Some(out)
}

fn arr_has_name_ns(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Option<Local<'_, v8::Array>>,
    want_name: &str,
    want_ns: &str,
) -> bool {
    let Some(a) = arr else {
        return false;
    };
    for i in 0..a.length() {
        if let Some(o) = idx_obj(scope, a, i)
            && prop_str_lossy(scope, o, "name").as_deref() == Some(want_name)
            && prop_str_lossy(scope, o, "ns").as_deref() == Some(want_ns)
        {
            return true;
        }
    }
    false
}

fn arr_overlap(
    scope: &mut v8::PinScope<'_, '_>,
    a: Option<Local<'_, v8::Array>>,
    b: Option<Local<'_, v8::Array>>,
) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    for i in 0..a.length() {
        if let Some(o) = idx_obj(scope, a, i) {
            let nm = prop_str_lossy(scope, o, "name").unwrap_or_default();
            let ns = prop_str_lossy(scope, o, "ns").unwrap_or_default();
            if arr_has_name_ns(scope, Some(b), &nm, &ns) {
                return true;
            }
        }
    }
    false
}

fn normalize_from_dict<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    dict: Local<'_, v8::Object>,
    safe: bool,
    pre: &str,
) -> Option<Local<'s, v8::Object>> {
    let has_defined = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> bool {
        let ks = v8_str(sc, k);
        dict.has(sc, ks.into()).unwrap_or(false)
            && dict.get(sc, ks.into()).is_some_and(|v| !v.is_undefined())
    };
    let has_elems = has_defined(scope, "elements");
    let has_rem_elems = has_defined(scope, "removeElements");
    if has_elems && has_rem_elems {
        throw_type_error(
            scope,
            &format!("{pre}SanitizerConfig cannot specify both 'elements' and 'removeElements'."),
        );
        return None;
    }
    let has_attrs = has_defined(scope, "attributes");
    let has_rem_attrs = has_defined(scope, "removeAttributes");
    if has_attrs && has_rem_attrs {
        throw_type_error(
            scope,
            &format!(
                "{pre}SanitizerConfig cannot specify both 'attributes' and 'removeAttributes'."
            ),
        );
        return None;
    }

    let out = v8::Object::new(scope);
    set_prop_bool(scope, out, "safe", safe);
    set_prop_str(scope, out, "mode", if has_elems { "allow" } else { "deny" });
    set_prop_str(
        scope,
        out,
        "attrMode",
        if has_attrs { "allow" } else { "deny" },
    );

    let mut elems_arr: Option<Local<v8::Array>> = None;
    if has_elems
        && let Some(ev) = get_prop(scope, dict, "elements")
        && let Some(arr) = as_arr(ev)
    {
        let n = arr.length().min(MAX_CFG_ITEMS);
        let ea = v8::Array::new(scope, 0);
        let mut oi = 0u32;
        for i in 0..n {
            let Some(it) = arr.get_index(scope, i) else {
                continue;
            };
            let Some((nm, ns)) = parse_name_ns(scope, it, NS_XHTML) else {
                continue;
            };
            let rec = make_name_ns_obj(scope, &nm, &ns);
            if let Some(io) = as_obj(it) {
                let ea_k = v8_str(scope, "attributes");
                let ra_k = v8_str(scope, "removeAttributes");
                let e_has_a = io.has(scope, ea_k.into()).unwrap_or(false)
                    && io
                        .get(scope, ea_k.into())
                        .is_some_and(|v| !v.is_undefined());
                let e_has_ra = io.has(scope, ra_k.into()).unwrap_or(false)
                    && io
                        .get(scope, ra_k.into())
                        .is_some_and(|v| !v.is_undefined());
                if e_has_a && e_has_ra {
                    throw_type_error(
                        scope,
                        &format!(
                            "{pre}SanitizerElementNamespaceWithAttributes cannot specify both 'attributes' and 'removeAttributes'."
                        ),
                    );
                    return None;
                }
                if e_has_a
                    && let Some(v) = get_prop(scope, io, "attributes")
                    && let Some(la) = parse_attr_list(scope, v)
                {
                    set_prop_bool(scope, rec, "hasAttrs", true);
                    set_prop(scope, rec, "attrs", la.into());
                }
                if e_has_ra
                    && let Some(v) = get_prop(scope, io, "removeAttributes")
                    && let Some(lra) = parse_attr_list(scope, v)
                {
                    set_prop_bool(scope, rec, "hasRemAttrs", true);
                    set_prop(scope, rec, "remAttrs", lra.into());
                }
            }
            ea.set_index(scope, oi, rec.into());
            oi += 1;
        }
        set_prop(scope, out, "elements", ea.into());
        elems_arr = Some(ea);
    }

    let mut rem_elems_arr: Option<Local<v8::Array>> = None;
    if has_rem_elems
        && let Some(rv) = get_prop(scope, dict, "removeElements")
        && let Some(ra) = parse_elem_list_simple(scope, rv)
    {
        set_prop(scope, out, "removeElements", ra.into());
        rem_elems_arr = Some(ra);
    }

    if has_defined(scope, "replaceWithChildrenElements")
        && let Some(rv) = get_prop(scope, dict, "replaceWithChildrenElements")
        && let Some(ra) = parse_elem_list_simple(scope, rv)
    {
        if arr_overlap(scope, Some(ra), elems_arr) || arr_overlap(scope, Some(ra), rem_elems_arr) {
            throw_type_error(
                scope,
                &format!(
                    "{pre}SanitizerConfig 'replaceWithChildrenElements' conflicts with 'elements'/'removeElements'."
                ),
            );
            return None;
        }
        set_prop(scope, out, "replaced", ra.into());
    }

    if has_attrs
        && let Some(av) = get_prop(scope, dict, "attributes")
        && let Some(aa) = parse_attr_list(scope, av)
    {
        set_prop(scope, out, "attributes", aa.into());
    }
    if has_rem_attrs
        && let Some(av) = get_prop(scope, dict, "removeAttributes")
        && let Some(aa) = parse_attr_list(scope, av)
    {
        set_prop(scope, out, "removeAttributes", aa.into());
    }

    let comments = if has_defined(scope, "comments") {
        prop_bool(scope, dict, "comments")
    } else {
        false
    };
    let data_attrs = if has_defined(scope, "dataAttributes") {
        prop_bool(scope, dict, "dataAttributes")
    } else {
        !has_attrs
    };
    set_prop_bool(scope, out, "comments", comments);
    set_prop_bool(scope, out, "dataAttributes", data_attrs);
    Some(out)
}

pub(super) fn default_norm_cfg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    safe: bool,
    pre: &str,
) -> Option<Local<'s, v8::Object>> {
    let ctor = prop_fn(scope, global, "Sanitizer")?;
    let san = ctor.new_instance(scope, &[])?;
    let g = call_method(scope, san, "get", &[]).and_then(as_obj)?;
    normalize_from_dict(scope, g, safe, pre)
}

pub(super) fn read_san_cfg<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    options: Local<'_, v8::Value>,
    safe: bool,
    method: &str,
    iface: &str,
) -> Result<Option<Local<'s, v8::Object>>, ()> {
    let pre = format!("Failed to execute '{method}' on '{iface}': ");
    if options.is_null_or_undefined() {
        return if safe {
            default_norm_cfg(scope, global, true, &pre)
                .map(Some)
                .ok_or(())
        } else {
            Ok(None)
        };
    }
    let Some(opts) = as_obj(options) else {
        throw_type_error(
            scope,
            &format!("{pre}The provided value is not of type 'SetHTMLOptions'."),
        );
        return Err(());
    };
    if opts.is_function() {
        throw_type_error(
            scope,
            &format!("{pre}The provided value is not of type 'SetHTMLOptions'."),
        );
        return Err(());
    }
    let sk = v8_str(scope, "sanitizer");
    let has_san = opts.has(scope, sk.into()).unwrap_or(false);
    let san = if has_san {
        opts.get(scope, sk.into())
            .unwrap_or_else(|| v8::undefined(scope).into())
    } else {
        v8::undefined(scope).into()
    };
    if san.is_undefined() {
        return if safe {
            default_norm_cfg(scope, global, true, &pre)
                .map(Some)
                .ok_or(())
        } else {
            Ok(None)
        };
    }
    if san.is_string() && san.to_rust_string_lossy(scope) == "default" {
        return default_norm_cfg(scope, global, safe, &pre)
            .map(Some)
            .ok_or(());
    }
    let is_san_inst = prop_obj(scope, global, "Sanitizer").is_some_and(|c| {
        c.is_function() && crate::webidl::dom::event_hooks::is_instance_of_ctor(scope, san, c)
    });
    if is_san_inst && let Some(so) = as_obj(san) {
        let Some(g) = call_method(scope, so, "get", &[]).and_then(as_obj) else {
            return Err(());
        };
        return normalize_from_dict(scope, g, safe, &pre)
            .map(Some)
            .ok_or(());
    }
    if san.is_object()
        && !san.is_function()
        && let Some(dict) = as_obj(san)
    {
        return normalize_from_dict(scope, dict, safe, &pre)
            .map(Some)
            .ok_or(());
    }
    let shown = san.to_rust_string_lossy(scope);
    throw_type_error(
        scope,
        &format!(
            "{pre}Failed to read the 'sanitizer' property from 'SetHTMLOptions': The provided value '{shown}' is not a valid enum value of type SanitizerPresets."
        ),
    );
    Err(())
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum ElemAction {
    Keep,
    Remove,
    ReplaceWithChildren,
}

fn elem_action(
    scope: &mut v8::PinScope<'_, '_>,
    cfg: Local<'_, v8::Object>,
    el_local: &str,
    el_ns: &str,
) -> ElemAction {
    let safe = prop_bool(scope, cfg, "safe");
    if safe && is_unsafe_elem(el_local, el_ns) {
        return ElemAction::Remove;
    }
    let rep_a = prop_arr(scope, cfg, "replaced");
    if arr_has_name_ns(scope, rep_a, el_local, el_ns) {
        return ElemAction::ReplaceWithChildren;
    }
    let mode = prop_str_lossy(scope, cfg, "mode").unwrap_or_default();
    if mode == "allow" {
        let el_a = prop_arr(scope, cfg, "elements");
        if arr_has_name_ns(scope, el_a, el_local, el_ns) {
            ElemAction::Keep
        } else {
            ElemAction::Remove
        }
    } else {
        let rem_a = prop_arr(scope, cfg, "removeElements");
        if arr_has_name_ns(scope, rem_a, el_local, el_ns) {
            ElemAction::Remove
        } else {
            ElemAction::Keep
        }
    }
}

fn attr_ok_norm(
    scope: &mut v8::PinScope<'_, '_>,
    cfg: Local<'_, v8::Object>,
    el_local: &str,
    el_ns: &str,
    aname: &str,
    attr_ns: &str,
    aval: &str,
) -> bool {
    let safe = prop_bool(scope, cfg, "safe");
    if safe {
        if aname.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("on")) {
            return false;
        }
        if is_js_url(aname, aval) {
            return false;
        }
    }
    let attr_mode = prop_str_lossy(scope, cfg, "attrMode").unwrap_or_default();
    let data_attrs = prop_bool(scope, cfg, "dataAttributes");
    let is_data = attr_ns.is_empty() && aname.len() > 5 && aname.starts_with("data-");

    if let Some(elems) = prop_arr(scope, cfg, "elements") {
        for i in 0..elems.length() {
            if let Some(rec) = idx_obj(scope, elems, i)
                && prop_str_lossy(scope, rec, "name").as_deref() == Some(el_local)
                && prop_str_lossy(scope, rec, "ns").as_deref() == Some(el_ns)
            {
                if prop_bool(scope, rec, "hasRemAttrs") {
                    let ra = prop_arr(scope, rec, "remAttrs");
                    if arr_has_name_ns(scope, ra, aname, attr_ns) {
                        return false;
                    }
                    break;
                }
                if prop_bool(scope, rec, "hasAttrs") {
                    let ea = prop_arr(scope, rec, "attrs");
                    if arr_has_name_ns(scope, ea, aname, attr_ns) {
                        return true;
                    }
                    if attr_mode == "allow" {
                        let ga = prop_arr(scope, cfg, "attributes");
                        if arr_has_name_ns(scope, ga, aname, attr_ns) {
                            return true;
                        }
                    }
                    return data_attrs && is_data;
                }
                break;
            }
        }
    }

    if attr_mode == "allow" {
        if data_attrs && is_data {
            return true;
        }
        let ga = prop_arr(scope, cfg, "attributes");
        arr_has_name_ns(scope, ga, aname, attr_ns)
    } else {
        let gra = prop_arr(scope, cfg, "removeAttributes");
        !arr_has_name_ns(scope, gra, aname, attr_ns)
    }
}

pub(super) fn cfg_allows_dsd(
    scope: &mut v8::PinScope<'_, '_>,
    cfg: Option<Local<'_, v8::Object>>,
    safe: bool,
) -> bool {
    let Some(c) = cfg else {
        return !safe;
    };
    if elem_action(scope, c, "template", NS_XHTML) != ElemAction::Keep {
        return false;
    }
    attr_ok_norm(scope, c, "template", NS_XHTML, "shadowrootmode", "", "open")
}

pub(super) fn snapshot_child_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    parent: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let Some(cn) = prop_obj(scope, parent, "childNodes") else {
        return out;
    };
    let len = prop_u32(scope, cn, "length").unwrap_or(0);
    for i in 0..len {
        if let Some(n) = idx_obj(scope, cn, i) {
            out.push(n);
        }
    }
    out
}

fn sanitize_node_norm(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Object>,
    keep_comments: bool,
    depth: usize,
) {
    if depth >= MAX_SANITIZE_DEPTH || scope.is_execution_terminating() {
        let _ = call_method(scope, node, "remove", &[]);
        return;
    }
    let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);
    if nt == 8 {
        if !keep_comments && !prop_bool(scope, cfg, "comments") {
            let _ = call_method(scope, node, "remove", &[]);
        }
        return;
    }
    if nt != 1 {
        return;
    }
    let ln = prop_str_lossy(scope, node, "localName").unwrap_or_default();
    let ns = elem_ns_str(scope, node);
    match elem_action(scope, cfg, &ln, &ns) {
        ElemAction::Remove => {
            let _ = call_method(scope, node, "remove", &[]);
            return;
        }
        ElemAction::ReplaceWithChildren => {
            let kids = snapshot_child_nodes(scope, node);
            let kid_vals: Vec<Local<v8::Value>> = kids.iter().map(|&k| k.into()).collect();
            let _ = call_method(scope, node, "replaceWith", &kid_vals);
            for kid in kids {
                sanitize_node_norm(scope, kid, cfg, false, depth + 1);
            }
            return;
        }
        ElemAction::Keep => {}
    }

    if let Some(attrs) = prop_obj(scope, node, "attributes") {
        let alen = prop_u32(scope, attrs, "length").unwrap_or(0).min(65_536);
        let mut to_remove: Vec<(String, String)> = Vec::new();
        for i in 0..alen {
            if let Some(attr) = idx_obj(scope, attrs, i) {
                let aname = prop_str_lossy(scope, attr, "localName")
                    .or_else(|| prop_str_lossy(scope, attr, "name"))
                    .unwrap_or_default();
                let ans = get_prop(scope, attr, "namespaceURI")
                    .filter(|v| !v.is_null_or_undefined())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let aval = prop_str_lossy(scope, attr, "value").unwrap_or_default();
                if !attr_ok_norm(scope, cfg, &ln, &ns, &aname, &ans, &aval) {
                    let full_name = prop_str_lossy(scope, attr, "name").unwrap_or(aname);
                    to_remove.push((ans, full_name));
                }
            }
        }
        for (ans, name) in to_remove {
            if ans.is_empty() {
                let ks = v8_str(scope, &name);
                let _ = call_method(scope, node, "removeAttribute", &[ks.into()]);
            } else {
                let nsv = v8_str(scope, &ans);
                let local = name.split_once(':').map_or(name.as_str(), |(_, l)| l);
                let ks = v8_str(scope, local);
                let _ = call_method(scope, node, "removeAttributeNS", &[nsv.into(), ks.into()]);
            }
        }
    }

    sanitize_children_norm_depth(scope, node, cfg, false, depth + 1);
    if ln == "template"
        && ns == NS_XHTML
        && let Some(content) = prop_obj(scope, node, "content")
    {
        sanitize_children_norm_depth(scope, content, cfg, false, depth + 1);
    }
    if let Some(sr) = prop_obj(scope, node, "shadowRoot") {
        sanitize_children_norm_depth(scope, sr, cfg, false, depth + 1);
    }
}

pub(super) fn sanitize_children_norm(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Object>,
    keep_comments: bool,
) {
    sanitize_children_norm_depth(scope, parent, cfg, keep_comments, 0);
}

fn sanitize_children_norm_depth(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Object>,
    keep_comments: bool,
    depth: usize,
) {
    for child in snapshot_child_nodes(scope, parent) {
        if scope.is_execution_terminating() {
            break;
        }
        sanitize_node_norm(scope, child, cfg, keep_comments, depth);
    }
}
