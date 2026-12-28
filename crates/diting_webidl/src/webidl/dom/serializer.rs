//! Native `XMLSerializer` delegating directly to `diting_dom::serialize`
//! (single source of truth for XML serialization) and detached `DOMParser`
//! stylesheet collection.

use crate::webidl::core::v8_util::{
    as_obj, idx_obj, prop_fn, prop_i32, prop_obj, prop_u32, webidl_cb,
};
use v8::{self, Local};

use super::dom_wrap_sel::{mk_ctor, mk_fn, wrap_nid_fast};
use super::domcore_node::nid_i32;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_xml_serializer_ctor, cb_xml_serialize_to_string,
);

const MAX_XML_SERIALIZE_DEPTH: usize = 128;

fn serialize_node_into(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    out: &mut String,
    depth: usize,
) {
    if depth >= MAX_XML_SERIALIZE_DEPTH || scope.is_execution_terminating() {
        return;
    }
    let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);
    let maybe_nid = nid_i32(scope, node);

    match nt {
        9 => {
            if let Some(nid) = maybe_nid
                && crate::dom_direct::with_dom_tree_ref(scope, |h| h.is_main_document(nid))
                    == Some(true)
                && let Some(s) =
                    crate::dom_direct::with_dom_tree_ref(scope, |h| h.serialize_xml(nid)).flatten()
            {
                out.push_str(&s);
                return;
            }
            // Detached/DOMParser/iframe Document or synthetic Document-like object:
            // walk childNodes if populated, otherwise doctype + documentElement.
            let kids = prop_obj(scope, node, "childNodes");
            let klen = kids
                .and_then(|k| get_prop(scope, k, "length"))
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0)
                .min(100_000);
            if klen > 0 {
                if let Some(k) = kids {
                    for i in 0..klen {
                        if let Some(ch) = idx_obj(scope, k, i) {
                            serialize_node_into(scope, ch, out, depth + 1);
                        }
                    }
                }
            } else {
                if let Some(dt) = prop_obj(scope, node, "doctype") {
                    serialize_node_into(scope, dt, out, depth + 1);
                }
                if let Some(de) = prop_obj(scope, node, "documentElement") {
                    serialize_node_into(scope, de, out, depth + 1);
                }
            }
        }
        10 => {
            if let Some(nid) = maybe_nid
                && let Some(s) =
                    crate::dom_direct::with_dom_tree_ref(scope, |h| h.serialize_xml(nid)).flatten()
            {
                out.push_str(&s);
                return;
            }
            let name = get_prop(scope, node, "name")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "html".to_string());
            let pub_id = get_prop(scope, node, "publicId")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let sys_id = get_prop(scope, node, "systemId")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            diting_dom::serialize::format_xml_doctype(&name, &pub_id, &sys_id, out);
        }
        _ => {
            if let Some(nid) = maybe_nid
                && let Some(s) =
                    crate::dom_direct::with_dom_tree_ref(scope, |h| h.serialize_xml(nid)).flatten()
            {
                out.push_str(&s);
                return;
            }
            // Minimal fallback for non-DomTree synthetic character/container objects.
            match nt {
                3 => {
                    let tc = get_prop(scope, node, "data")
                        .or_else(|| get_prop(scope, node, "textContent"))
                        .filter(|v| !v.is_null_or_undefined())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    diting_dom::serialize::escape_xml_text(&tc, out);
                }
                4 => {
                    let tc = get_prop(scope, node, "data")
                        .or_else(|| get_prop(scope, node, "textContent"))
                        .filter(|v| !v.is_null_or_undefined())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    out.push_str("<![CDATA[");
                    out.push_str(&tc);
                    out.push_str("]]>");
                }
                7 => {
                    let tgt = get_prop(scope, node, "target")
                        .filter(|v| !v.is_null_or_undefined())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let dat = get_prop(scope, node, "data")
                        .filter(|v| !v.is_null_or_undefined())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    out.push_str("<?");
                    out.push_str(&tgt);
                    out.push(' ');
                    out.push_str(&dat);
                    out.push_str("?>");
                }
                8 => {
                    let tc = get_prop(scope, node, "data")
                        .or_else(|| get_prop(scope, node, "textContent"))
                        .filter(|v| !v.is_null_or_undefined())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    out.push_str("<!--");
                    out.push_str(&tc);
                    out.push_str("-->");
                }
                11 => {
                    if let Some(kids) = prop_obj(scope, node, "childNodes") {
                        let klen = prop_u32(scope, kids, "length").unwrap_or(0).min(100_000);
                        for i in 0..klen {
                            if let Some(ch) = idx_obj(scope, kids, i) {
                                serialize_node_into(scope, ch, out, depth + 1);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

pub(crate) fn restore_xml_serializer_method(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(proto) = prop_obj(scope, global, "XMLSerializer")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    else {
        return;
    };
    let Some(ser_fn) = make_native_fn(
        scope,
        cb_xml_serialize_to_string,
        "serializeToString",
        1,
        None,
    ) else {
        return;
    };
    if let Some(oc) = prop_obj(scope, global, "Object") {
        let desc = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, desc, "value", ser_fn.into());
        set_prop(scope, desc, "writable", tv.into());
        set_prop(scope, desc, "enumerable", fl.into());
        set_prop(scope, desc, "configurable", tv.into());
        let ks = v8_str(scope, "serializeToString");
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[proto.into(), ks.into(), desc.into()],
        );
    }
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[ser_fn.into()],
    );
}

webidl_cb!(fn cb_xml_serializer_ctor(scope, args, mut rv) {
    rv.set(args.this().into());
});

webidl_cb!(fn cb_xml_serialize_to_string(scope, args, mut rv) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "XMLSerializer",
        "serializeToString",
    ) {
        return;
    }
    let Some(node) = as_obj(args.get(0)) else {
        rv.set(v8_str(scope, "").into());
        return;
    };
    let mut out = String::new();
    serialize_node_into(scope, node, &mut out, 0);
    rv.set(v8_str(scope, &out).into());
});

pub(crate) fn build_dp_stylesheets<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Object> {
    let sheets = v8::Array::new(scope, 0);
    let mut count = 0u32;
    let css_ctor = prop_fn(scope, global, "CSSStyleSheet");
    if let (Some(r), Some(ctor)) = (root, css_ctor) {
        let mut style_els: Vec<Local<v8::Object>> = Vec::new();
        if get_prop(scope, r, "localName")
            .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("style"))
        {
            style_els.push(r);
        }
        let sel = v8_str(scope, "style");
        if let Some(list) =
            call_method(scope, r, "querySelectorAll", &[sel.into()]).and_then(as_obj)
        {
            let len = prop_u32(scope, list, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(el) = idx_obj(scope, list, i) {
                    style_els.push(el);
                }
            }
        }
        for el in style_els {
            v8::tc_scope!(let tc, scope);
            let txt = get_prop(tc, el, "textContent")
                .filter(|v| !v.is_null_or_undefined())
                .unwrap_or_else(|| v8_str(tc, "").into());
            if let Some(sheet) = ctor.new_instance(tc, &[]) {
                let _ = call_method(tc, sheet, "replaceSync", &[txt]);
                if !tc.has_caught() {
                    sheets.set_index(tc, count, sheet.into());
                    count += 1;
                } else {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    }
    let ss = v8::Object::new(scope);
    for i in 0..count {
        if let Some(sh) = sheets.get_index(scope, i) {
            ss.set_index(scope, i, sh);
        }
    }
    let lv = v8::Integer::new_from_unsigned(scope, count);
    set_prop(scope, ss, "length", lv.into());
    let item = mk_fn(
        scope,
        super::domparser::cb_dp_ss_helper,
        "item",
        1,
        sheets.into(),
    );
    set_prop(scope, ss, "item", item.into());
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(arr_iter) = prop_obj(scope, global, "Array")
        .and_then(|a| get_prop(scope, a, "prototype"))
        .and_then(as_obj)
        .and_then(|p| p.get(scope, sym.into()))
    {
        ss.set(scope, sym.into(), arr_iter);
    }
    ss
}

pub fn install_serializer(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let ctor = mk_ctor(scope, cb_xml_serializer_ctor, "XMLSerializer", 0, undef);
    let proto = prop_obj(scope, ctor.into(), "prototype").unwrap();
    let ser_fn = make_native_fn(
        scope,
        cb_xml_serialize_to_string,
        "serializeToString",
        1,
        None,
    )
    .unwrap();
    if let Some(oc) = prop_obj(scope, global, "Object") {
        let desc = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, desc, "value", ser_fn.into());
        set_prop(scope, desc, "writable", tv.into());
        set_prop(scope, desc, "enumerable", fl.into());
        set_prop(scope, desc, "configurable", tv.into());
        let ks = v8_str(scope, "serializeToString");
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[proto.into(), ks.into(), desc.into()],
        );
    }
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[ctor.into()],
    );
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markNative",
        &[ser_fn.into()],
    );
    set_prop(scope, global, "XMLSerializer", ctor.into());
}

// ---------------------------------------------------------------------------
// Detached `DOMParser` fast tree walkers (single-borrow `DomReadView` fast path
// with JS fallback for synthetic nodes)
// ---------------------------------------------------------------------------

const MAX_DOMPARSER_WALK_DEPTH: usize = 256;

pub(super) fn walk_find_tag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'s, v8::Object>,
    tag: &str,
    is_html_doc: bool,
) -> Option<Local<'s, v8::Object>> {
    if let Some(root_nid) = crate::dom_wrapper::dom_node_nid(scope, node).filter(|&n| n >= 0) {
        let found = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            let rv = h.0.read_view();
            let cap = rv.node_slot_count();
            let mut stack: Vec<(diting_dom::NodeId, usize)> = Vec::with_capacity(16);
            stack.push((diting_dom::NodeId::new(root_nid as u32), 0));
            let mut steps = 0usize;
            while let Some((id, depth)) = stack.pop() {
                steps += 1;
                if steps > cap || depth >= MAX_DOMPARSER_WALK_DEPTH {
                    continue;
                }
                let Some(n) = rv.get(id) else {
                    continue;
                };
                if let Some(el) = n.as_element() {
                    let matched = if is_html_doc && el.ns == diting_dom::diting_html5ever::ns!(html)
                    {
                        el.prefix.is_none() && el.local.as_str().eq_ignore_ascii_case(tag)
                    } else {
                        super::live_collections_html::qualname_eq_str(el, tag)
                    };
                    if matched {
                        return Some(id.raw() as i32);
                    }
                }
                let mut c = n.last_child;
                let mut cs = 0usize;
                while let Some(cid) = c {
                    cs += 1;
                    if cs > cap {
                        break;
                    }
                    stack.push((cid, depth + 1));
                    c = rv.get(cid).and_then(|cn| cn.prev_sibling);
                }
            }
            None
        })
        .flatten();
        return found.and_then(|id| as_obj(wrap_nid_fast(scope, global, id)));
    }
    walk_find_tag_depth(scope, node, tag, 0)
}

fn walk_find_tag_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    tag: &str,
    depth: usize,
) -> Option<Local<'s, v8::Object>> {
    if depth >= MAX_DOMPARSER_WALK_DEPTH || scope.is_execution_terminating() {
        return None;
    }
    if prop_i32(scope, node, "nodeType") == Some(1)
        && get_prop(scope, node, "tagName").is_some_and(|v| v.to_rust_string_lossy(scope) == tag)
    {
        return Some(node);
    }
    let children = prop_obj(scope, node, "children")?;
    let len = prop_u32(scope, children, "length")
        .unwrap_or(0)
        .min(100_000);
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        if let Some(ch) = idx_obj(scope, children, i)
            && let Some(found) = walk_find_tag_depth(scope, ch, tag, depth + 1)
        {
            return Some(found);
        }
    }
    None
}

pub(super) fn walk_collect_by_name<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'s, v8::Object>,
    needle: &str,
    out: &mut Vec<Local<'s, v8::Object>>,
) {
    if let Some(root_nid) = crate::dom_wrapper::dom_node_nid(scope, node).filter(|&n| n >= 0) {
        let hits = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            let rv = h.0.read_view();
            let cap = rv.node_slot_count();
            let mut stack: Vec<(diting_dom::NodeId, usize)> = Vec::with_capacity(16);
            stack.push((diting_dom::NodeId::new(root_nid as u32), 0));
            let mut res = Vec::new();
            let mut steps = 0usize;
            while let Some((id, depth)) = stack.pop() {
                steps += 1;
                if steps > cap || depth >= MAX_DOMPARSER_WALK_DEPTH {
                    continue;
                }
                let Some(n) = rv.get(id) else {
                    continue;
                };
                if n.is_element() && n.get_attribute("name") == Some(needle) {
                    res.push(id.raw() as i32);
                }
                let mut c = n.last_child;
                let mut cs = 0usize;
                while let Some(cid) = c {
                    cs += 1;
                    if cs > cap {
                        break;
                    }
                    stack.push((cid, depth + 1));
                    c = rv.get(cid).and_then(|cn| cn.prev_sibling);
                }
            }
            res
        })
        .unwrap_or_default();
        for id in hits {
            if let Some(el) = as_obj(wrap_nid_fast(scope, global, id)) {
                out.push(el);
            }
        }
        return;
    }
    walk_collect_by_name_depth(scope, node, needle, out, 0);
}

fn walk_collect_by_name_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    needle: &str,
    out: &mut Vec<Local<'s, v8::Object>>,
    depth: usize,
) {
    if depth >= MAX_DOMPARSER_WALK_DEPTH || scope.is_execution_terminating() {
        return;
    }
    if prop_i32(scope, node, "nodeType") == Some(1)
        && get_prop(scope, node, "getAttribute").is_some_and(|v| v.is_function())
    {
        let nk = v8_str(scope, "name");
        if call_method(scope, node, "getAttribute", &[nk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == needle)
        {
            out.push(node);
        }
    }
    let Some(children) = prop_obj(scope, node, "children") else {
        return;
    };
    let len = prop_u32(scope, children, "length")
        .unwrap_or(0)
        .min(100_000);
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        if let Some(ch) = idx_obj(scope, children, i) {
            walk_collect_by_name_depth(scope, ch, needle, out, depth + 1);
        }
    }
}

pub(super) fn walk_find_id<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'s, v8::Object>,
    needle: &str,
) -> Option<Local<'s, v8::Object>> {
    if let Some(root_nid) = crate::dom_wrapper::dom_node_nid(scope, node).filter(|&n| n >= 0) {
        let found = crate::dom_direct::with_dom_tree_ref(scope, |h| {
            let rv = h.0.read_view();
            let cap = rv.node_slot_count();
            let mut stack: Vec<(diting_dom::NodeId, usize)> = Vec::with_capacity(16);
            stack.push((diting_dom::NodeId::new(root_nid as u32), 0));
            let mut steps = 0usize;
            while let Some((id, depth)) = stack.pop() {
                steps += 1;
                if steps > cap || depth >= MAX_DOMPARSER_WALK_DEPTH {
                    continue;
                }
                let Some(n) = rv.get(id) else {
                    continue;
                };
                if n.is_element() && n.get_attribute("id") == Some(needle) {
                    return Some(id.raw() as i32);
                }
                let mut c = n.last_child;
                let mut cs = 0usize;
                while let Some(cid) = c {
                    cs += 1;
                    if cs > cap {
                        break;
                    }
                    stack.push((cid, depth + 1));
                    c = rv.get(cid).and_then(|cn| cn.prev_sibling);
                }
            }
            None
        })
        .flatten();
        return found.and_then(|id| as_obj(wrap_nid_fast(scope, global, id)));
    }
    walk_find_id_depth(scope, node, needle, 0)
}

fn walk_find_id_depth<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'s, v8::Object>,
    needle: &str,
    depth: usize,
) -> Option<Local<'s, v8::Object>> {
    if depth >= MAX_DOMPARSER_WALK_DEPTH || scope.is_execution_terminating() {
        return None;
    }
    if prop_i32(scope, node, "nodeType") == Some(1)
        && get_prop(scope, node, "getAttribute").is_some_and(|v| v.is_function())
    {
        let idk = v8_str(scope, "id");
        if call_method(scope, node, "getAttribute", &[idk.into()])
            .filter(|v| !v.is_null_or_undefined())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == needle)
        {
            return Some(node);
        }
    }
    let children = prop_obj(scope, node, "children")?;
    let len = prop_u32(scope, children, "length")
        .unwrap_or(0)
        .min(100_000);
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        if let Some(ch) = idx_obj(scope, children, i)
            && let Some(found) = walk_find_id_depth(scope, ch, needle, depth + 1)
        {
            return Some(found);
        }
    }
    None
}
