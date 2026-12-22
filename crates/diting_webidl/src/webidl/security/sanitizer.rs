//! Sanitizer API.
//!
//! Replaces `sanitizer.js`.

use v8::{self, Local};

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::dom::dom_wrap_sel::{mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_sanitizer_ctor, cb_sanitizer_method, cb_sanitizer_get,
);

use crate::webidl::core::v8_util::{
    as_obj, as_str, idx_obj, priv_get_obj, priv_set, prop_arr, prop_bool, prop_fn, prop_obj,
    set_prop_bool, set_prop_str, webidl_cb,
};

const PRIV_SANITIZER: &[u8] = b"diting#sanitizer";

// ============================================================================
// 3. sanitizer.js
// ============================================================================

const NS_MATH: &str = "http://www.w3.org/1998/Math/MathML";
const NS_XHTML: &str = "http://www.w3.org/1999/xhtml";
const NS_SVG: &str = "http://www.w3.org/2000/svg";

const DEFAULT_ELEMENTS: &[(&str, &str, &[&str])] = &[
    ("math", NS_MATH, &[]),
    ("merror", NS_MATH, &[]),
    ("mfrac", NS_MATH, &[]),
    ("mi", NS_MATH, &[]),
    ("mmultiscripts", NS_MATH, &[]),
    ("mn", NS_MATH, &[]),
    (
        "mo",
        NS_MATH,
        &[
            "fence",
            "form",
            "largeop",
            "lspace",
            "maxsize",
            "minsize",
            "movablelimits",
            "rspace",
            "separator",
            "stretchy",
            "symmetric",
        ],
    ),
    ("mover", NS_MATH, &["accent"]),
    (
        "mpadded",
        NS_MATH,
        &["depth", "height", "lspace", "voffset", "width"],
    ),
    ("mphantom", NS_MATH, &[]),
    ("mprescripts", NS_MATH, &[]),
    ("mroot", NS_MATH, &[]),
    ("mrow", NS_MATH, &[]),
    ("ms", NS_MATH, &[]),
    ("mspace", NS_MATH, &["depth", "height", "width"]),
    ("msqrt", NS_MATH, &[]),
    ("mstyle", NS_MATH, &[]),
    ("msub", NS_MATH, &[]),
    ("msubsup", NS_MATH, &[]),
    ("msup", NS_MATH, &[]),
    ("mtable", NS_MATH, &[]),
    ("mtd", NS_MATH, &["columnspan", "rowspan"]),
    ("mtext", NS_MATH, &[]),
    ("mtr", NS_MATH, &[]),
    ("munder", NS_MATH, &["accentunder"]),
    ("munderover", NS_MATH, &["accent", "accentunder"]),
    ("semantics", NS_MATH, &[]),
    ("a", NS_XHTML, &["href", "hreflang", "type"]),
    ("abbr", NS_XHTML, &[]),
    ("address", NS_XHTML, &[]),
    ("article", NS_XHTML, &[]),
    ("aside", NS_XHTML, &[]),
    ("b", NS_XHTML, &[]),
    ("bdi", NS_XHTML, &[]),
    ("bdo", NS_XHTML, &[]),
    ("blockquote", NS_XHTML, &["cite"]),
    ("body", NS_XHTML, &[]),
    ("br", NS_XHTML, &[]),
    ("caption", NS_XHTML, &[]),
    ("cite", NS_XHTML, &[]),
    ("code", NS_XHTML, &[]),
    ("col", NS_XHTML, &["span"]),
    ("colgroup", NS_XHTML, &["span"]),
    ("data", NS_XHTML, &["value"]),
    ("dd", NS_XHTML, &[]),
    ("del", NS_XHTML, &["cite", "datetime"]),
    ("dfn", NS_XHTML, &[]),
    ("div", NS_XHTML, &[]),
    ("dl", NS_XHTML, &[]),
    ("dt", NS_XHTML, &[]),
    ("em", NS_XHTML, &[]),
    ("figcaption", NS_XHTML, &[]),
    ("figure", NS_XHTML, &[]),
    ("footer", NS_XHTML, &[]),
    ("h1", NS_XHTML, &[]),
    ("h2", NS_XHTML, &[]),
    ("h3", NS_XHTML, &[]),
    ("h4", NS_XHTML, &[]),
    ("h5", NS_XHTML, &[]),
    ("h6", NS_XHTML, &[]),
    ("head", NS_XHTML, &[]),
    ("header", NS_XHTML, &[]),
    ("hgroup", NS_XHTML, &[]),
    ("hr", NS_XHTML, &[]),
    ("html", NS_XHTML, &[]),
    ("i", NS_XHTML, &[]),
    ("ins", NS_XHTML, &["cite", "datetime"]),
    ("kbd", NS_XHTML, &[]),
    ("li", NS_XHTML, &["value"]),
    ("main", NS_XHTML, &[]),
    ("mark", NS_XHTML, &[]),
    ("menu", NS_XHTML, &[]),
    ("nav", NS_XHTML, &[]),
    ("ol", NS_XHTML, &["reversed", "start", "type"]),
    ("p", NS_XHTML, &[]),
    ("pre", NS_XHTML, &[]),
    ("q", NS_XHTML, &[]),
    ("rp", NS_XHTML, &[]),
    ("rt", NS_XHTML, &[]),
    ("ruby", NS_XHTML, &[]),
    ("s", NS_XHTML, &[]),
    ("samp", NS_XHTML, &[]),
    ("search", NS_XHTML, &[]),
    ("section", NS_XHTML, &[]),
    ("small", NS_XHTML, &[]),
    ("span", NS_XHTML, &[]),
    ("strong", NS_XHTML, &[]),
    ("sub", NS_XHTML, &[]),
    ("sup", NS_XHTML, &[]),
    ("table", NS_XHTML, &[]),
    ("tbody", NS_XHTML, &[]),
    ("td", NS_XHTML, &["colspan", "headers", "rowspan"]),
    ("tfoot", NS_XHTML, &[]),
    (
        "th",
        NS_XHTML,
        &["abbr", "colspan", "headers", "rowspan", "scope"],
    ),
    ("thead", NS_XHTML, &[]),
    ("time", NS_XHTML, &["datetime"]),
    ("title", NS_XHTML, &[]),
    ("tr", NS_XHTML, &[]),
    ("u", NS_XHTML, &[]),
    ("ul", NS_XHTML, &[]),
    ("var", NS_XHTML, &[]),
    ("wbr", NS_XHTML, &[]),
    ("a", NS_SVG, &["href", "hreflang", "type"]),
    ("circle", NS_SVG, &["cx", "cy", "pathLength", "r"]),
    ("defs", NS_SVG, &[]),
    ("desc", NS_SVG, &[]),
    ("ellipse", NS_SVG, &["cx", "cy", "pathLength", "rx", "ry"]),
    ("foreignObject", NS_SVG, &["height", "width", "x", "y"]),
    ("g", NS_SVG, &[]),
    ("line", NS_SVG, &["pathLength", "x1", "x2", "y1", "y2"]),
    (
        "marker",
        NS_SVG,
        &[
            "markerHeight",
            "markerUnits",
            "markerWidth",
            "orient",
            "preserveAspectRatio",
            "refX",
            "refY",
            "viewBox",
        ],
    ),
    ("metadata", NS_SVG, &[]),
    ("path", NS_SVG, &["d", "pathLength"]),
    ("polygon", NS_SVG, &["pathLength", "points"]),
    ("polyline", NS_SVG, &["pathLength", "points"]),
    (
        "rect",
        NS_SVG,
        &["height", "pathLength", "rx", "ry", "width", "x", "y"],
    ),
    (
        "svg",
        NS_SVG,
        &[
            "height",
            "preserveAspectRatio",
            "viewBox",
            "width",
            "x",
            "y",
        ],
    ),
    (
        "text",
        NS_SVG,
        &["dx", "dy", "lengthAdjust", "rotate", "textLength", "x", "y"],
    ),
    (
        "textPath",
        NS_SVG,
        &[
            "lengthAdjust",
            "method",
            "path",
            "side",
            "spacing",
            "startOffset",
            "textLength",
        ],
    ),
    ("title", NS_SVG, &[]),
    (
        "tspan",
        NS_SVG,
        &["dx", "dy", "lengthAdjust", "rotate", "textLength", "x", "y"],
    ),
];

#[rustfmt::skip]
const DEFAULT_ATTRIBUTES: &[&str] = &[
    "alignment-baseline", "baseline-shift", "clip-path", "clip-rule", "color",
    "color-interpolation", "cursor", "dir", "direction", "display", "displaystyle",
    "dominant-baseline", "fill", "fill-opacity", "fill-rule", "font-family", "font-size",
    "font-size-adjust", "font-stretch", "font-style", "font-variant", "font-weight", "lang",
    "letter-spacing", "marker-end", "marker-mid", "marker-start", "mathbackground", "mathcolor",
    "mathsize", "opacity", "paint-order", "pointer-events", "scriptlevel", "shape-rendering",
    "stop-color", "stop-opacity", "stroke", "stroke-dasharray", "stroke-dashoffset",
    "stroke-linecap", "stroke-linejoin", "stroke-miterlimit", "stroke-opacity", "stroke-width",
    "text-anchor", "text-decoration", "text-overflow", "text-rendering", "title", "transform",
    "transform-origin", "unicode-bidi", "vector-effect", "visibility", "white-space",
    "word-spacing", "writing-mode",
];

fn san_default_state<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Object> {
    let null_v = v8::null(scope);
    let elems = v8::Array::new(scope, DEFAULT_ELEMENTS.len() as i32);
    for (i, &(name, ns, attrs)) in DEFAULT_ELEMENTS.iter().enumerate() {
        let e = v8::Object::new(scope);
        let nv = v8_str(scope, name);
        let nsv = v8_str(scope, ns);
        let a_arr = v8::Array::new(scope, attrs.len() as i32);
        for (ai, &aname) in attrs.iter().enumerate() {
            let ao = v8::Object::new(scope);
            set_prop_str(scope, ao, "name", aname);
            set_prop(scope, ao, "namespace", null_v.into());
            a_arr.set_index(scope, ai as u32, ao.into());
        }
        set_prop(scope, e, "name", nv.into());
        set_prop(scope, e, "namespace", nsv.into());
        set_prop(scope, e, "attributes", a_arr.into());
        elems.set_index(scope, i as u32, e.into());
    }
    let attrs = v8::Array::new(scope, DEFAULT_ATTRIBUTES.len() as i32);
    for (i, &aname) in DEFAULT_ATTRIBUTES.iter().enumerate() {
        let ao = v8::Object::new(scope);
        set_prop_str(scope, ao, "name", aname);
        set_prop(scope, ao, "namespace", null_v.into());
        attrs.set_index(scope, i as u32, ao.into());
    }
    let st = v8::Object::new(scope);
    let fl = v8::Boolean::new(scope, false);
    let pi = v8::Array::new(scope, 0);
    let rep = v8::Array::new(scope, 0);
    set_prop(scope, st, "elements", elems.into());
    set_prop(scope, st, "attributes", attrs.into());
    set_prop(scope, st, "comments", fl.into());
    set_prop(scope, st, "dataAttributes", fl.into());
    set_prop(scope, st, "processingInstructions", pi.into());
    set_prop(scope, st, "replaced", rep.into());
    st
}

fn san_item_name_ns(
    scope: &mut v8::PinScope<'_, '_>,
    item: Local<'_, v8::Value>,
) -> (String, String) {
    if item.is_string() {
        return (item.to_rust_string_lossy(scope), NS_XHTML.to_string());
    }
    if let Some(obj) = as_obj(item) {
        let name = get_prop(scope, obj, "name")
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let ns = get_prop(scope, obj, "namespace")
            .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| NS_XHTML.to_string());
        return (name, ns);
    }
    (String::new(), NS_XHTML.to_string())
}

fn san_from_config<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    config_v: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    let st = san_default_state(scope);
    let Some(cfg) = as_obj(config_v) else {
        return st;
    };
    const MAX_SANITIZER_ITEMS: u32 = 16_384;
    if let Some(elems_in) = prop_arr(scope, cfg, "elements") {
        let n = elems_in.length().min(MAX_SANITIZER_ITEMS);
        let out = v8::Array::new(scope, 0);
        let mut out_len = 0u32;
        for i in 0..n {
            if let Some(it) = elems_in.get_index(scope, i) {
                let (nm, ns) = san_item_name_ns(scope, it);
                let o = v8::Object::new(scope);
                let nv = v8_str(scope, &nm);
                let nsv = v8_str(scope, &ns);
                let ra = v8::Array::new(scope, 0);
                set_prop(scope, o, "name", nv.into());
                set_prop(scope, o, "namespace", nsv.into());
                set_prop(scope, o, "removeAttributes", ra.into());
                out.set_index(scope, out_len, o.into());
                out_len += 1;
            }
        }
        set_prop(scope, st, "elements", out.into());
    }
    if let Some(rep_in) = prop_arr(scope, cfg, "replaceWithChildrenElements") {
        let n = rep_in.length().min(MAX_SANITIZER_ITEMS);
        let out = v8::Array::new(scope, 0);
        let mut out_len = 0u32;
        for i in 0..n {
            if let Some(it) = rep_in.get_index(scope, i) {
                let (nm, ns) = san_item_name_ns(scope, it);
                let o = v8::Object::new(scope);
                let nv = v8_str(scope, &nm);
                let nsv = v8_str(scope, &ns);
                set_prop(scope, o, "name", nv.into());
                set_prop(scope, o, "namespace", nsv.into());
                out.set_index(scope, out_len, o.into());
                out_len += 1;
            }
        }
        set_prop(scope, st, "replaced", out.into());
    }
    if let Some(rem_in) = prop_arr(scope, cfg, "removeElements") {
        let mut to_remove: Vec<(String, String)> = Vec::new();
        for i in 0..rem_in.length().min(MAX_SANITIZER_ITEMS) {
            if let Some(it) = rem_in.get_index(scope, i) {
                to_remove.push(san_item_name_ns(scope, it));
            }
        }
        for key in ["elements", "replaced"] {
            if let Some(arr) = prop_arr(scope, st, key) {
                let kept = v8::Array::new(scope, 0);
                let mut klen = 0u32;
                for i in 0..arr.length() {
                    if let Some(el) = arr.get_index(scope, i).and_then(as_obj) {
                        let nm = get_prop(scope, el, "name")
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let ns = get_prop(scope, el, "namespace")
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_else(|| NS_XHTML.to_string());
                        if !to_remove.iter().any(|(rn, rns)| rn == &nm && rns == &ns) {
                            kept.set_index(scope, klen, el.into());
                            klen += 1;
                        }
                    }
                }
                set_prop(scope, st, key, kept.into());
            }
        }
    }
    if let Some(rem_a) = prop_arr(scope, cfg, "removeAttributes") {
        let mut to_remove: Vec<String> = Vec::new();
        for i in 0..rem_a.length().min(MAX_SANITIZER_ITEMS) {
            if let Some(it) = rem_a.get_index(scope, i) {
                let (nm, _) = san_item_name_ns(scope, it);
                if !nm.is_empty() {
                    to_remove.push(nm);
                }
            }
        }
        if let Some(attrs) = prop_arr(scope, st, "attributes") {
            let kept = v8::Array::new(scope, 0);
            let mut klen = 0u32;
            for i in 0..attrs.length() {
                if let Some(ao) = attrs.get_index(scope, i).and_then(as_obj) {
                    let nm = get_prop(scope, ao, "name")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    if !to_remove.iter().any(|r| r == &nm) {
                        kept.set_index(scope, klen, ao.into());
                        klen += 1;
                    }
                }
            }
            set_prop(scope, st, "attributes", kept.into());
        }
    }
    let ck = v8_str(scope, "comments");
    let comments = if cfg.has(scope, ck.into()).unwrap_or(false) {
        prop_bool(scope, cfg, "comments")
    } else {
        false
    };
    let dk = v8_str(scope, "dataAttributes");
    let data_attrs = if cfg.has(scope, dk.into()).unwrap_or(false) {
        prop_bool(scope, cfg, "dataAttributes")
    } else {
        false
    };
    let cv = v8::Boolean::new(scope, comments);
    let dv = v8::Boolean::new(scope, data_attrs);
    set_prop(scope, st, "comments", cv.into());
    set_prop(scope, st, "dataAttributes", dv.into());
    st
}

fn san_use<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let Some(st) = priv_get_obj(scope, this, PRIV_SANITIZER) else {
        throw_type_error(scope, "Illegal invocation");
        return None;
    };
    Some(st)
}

fn san_filter_out_name<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
    name: &str,
) -> Local<'s, v8::Array> {
    let mut kept: Vec<Local<v8::Value>> = Vec::new();
    for i in 0..arr.length() {
        let Some(v) = arr.get_index(scope, i) else {
            continue;
        };
        let matches = as_obj(v)
            .and_then(|o| get_prop(scope, o, "name"))
            .map(|nv| nv.to_rust_string_lossy(scope) == name)
            .unwrap_or(false);
        if !matches {
            kept.push(v);
        }
    }
    let out = v8::Array::new(scope, kept.len() as i32);
    for (i, v) in kept.into_iter().enumerate() {
        out.set_index(scope, i as u32, v);
    }
    out
}

fn san_has_name(scope: &mut v8::PinScope<'_, '_>, arr: Local<'_, v8::Array>, name: &str) -> bool {
    for i in 0..arr.length() {
        if let Some(o) = idx_obj(scope, arr, i) {
            if get_prop(scope, o, "name")
                .map(|nv| nv.to_rust_string_lossy(scope) == name)
                .unwrap_or(false)
            {
                return true;
            }
        }
    }
    false
}

fn san_json_clone<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(json_obj) = prop_obj(scope, global, "JSON") {
        if let Some(s) = call_method(scope, json_obj, "stringify", &[val]).and_then(as_str) {
            if let Some(parsed) = v8::json::parse(scope, s) {
                return parsed;
            }
        }
    }
    val
}

webidl_cb!(fn cb_sanitizer_ctor(scope, args) {
    if args.new_target().is_undefined() {
        throw_type_error(
            scope,
            "Failed to construct 'Sanitizer': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let st = if args.length() > 0 && !args.get(0).is_undefined() {
        san_from_config(scope, args.get(0))
    } else {
        san_default_state(scope)
    };
    priv_set(scope, args.this(), PRIV_SANITIZER, st.into());
});

#[rustfmt::skip]
const SAN_METHODS: &[(&str, i32)] = &[
    ("allowElement", 1), ("removeElement", 1), ("replaceElementWithChildren", 1),
    ("allowAttribute", 1), ("removeAttribute", 1), ("allowProcessingInstruction", 1),
    ("removeProcessingInstruction", 1), ("setComments", 1), ("setDataAttributes", 1),
    ("removeUnsafe", 0),
];

webidl_cb!(fn cb_sanitizer_method(scope, args) -> Option<()> {
    let kind = args.data().int32_value(scope).unwrap_or(-1) as usize;
    let &(mname, min_args) = SAN_METHODS.get(kind)?;
    let st = san_use(scope, args.this())?;
    if args.length() < min_args {
        let plural = if min_args == 1 { "" } else { "s" };
        throw_type_error(
            scope,
            &format!(
                "Failed to execute '{mname}' on 'Sanitizer': {min_args} argument{plural} required, but only {} present.",
                args.length()
            ),
        );
        return None;
    }
    match kind {
        0 => {
            // allowElement
            let (name, _) = san_item_name_ns(scope, args.get(0));
            if let Some(rep) = prop_arr(scope, st, "replaced") {
                let filtered = san_filter_out_name(scope, rep, &name);
                set_prop(scope, st, "replaced", filtered.into());
            }
            if let Some(elems) = prop_arr(scope, st, "elements") {
                if !san_has_name(scope, elems, &name) {
                    let o = v8::Object::new(scope);
                    let nv = v8_str(scope, &name);
                    let nsv = v8_str(scope, NS_XHTML);
                    let ra = v8::Array::new(scope, 0);
                    set_prop(scope, o, "name", nv.into());
                    set_prop(scope, o, "namespace", nsv.into());
                    set_prop(scope, o, "removeAttributes", ra.into());
                    let idx = elems.length();
                    elems.set_index(scope, idx, o.into());
                }
            }
        }
        1 => {
            // removeElement
            let (name, _) = san_item_name_ns(scope, args.get(0));
            for field in ["replaced", "elements"] {
                if let Some(arr) = prop_arr(scope, st, field) {
                    let filtered = san_filter_out_name(scope, arr, &name);
                    set_prop(scope, st, field, filtered.into());
                }
            }
        }
        2 => {
            // replaceElementWithChildren
            let (name, ns) = san_item_name_ns(scope, args.get(0));
            if let Some(elems) = prop_arr(scope, st, "elements") {
                let filtered = san_filter_out_name(scope, elems, &name);
                set_prop(scope, st, "elements", filtered.into());
            }
            if let Some(rep) = prop_arr(scope, st, "replaced") {
                if !san_has_name(scope, rep, &name) {
                    let o = v8::Object::new(scope);
                    let nv = v8_str(scope, &name);
                    let nsv = v8_str(scope, &ns);
                    set_prop(scope, o, "name", nv.into());
                    set_prop(scope, o, "namespace", nsv.into());
                    let idx = rep.length();
                    rep.set_index(scope, idx, o.into());
                }
            }
        }
        3 => {
            // allowAttribute
            let (name, _) = san_item_name_ns(scope, args.get(0));
            if let Some(attrs) = prop_arr(scope, st, "attributes") {
                if !san_has_name(scope, attrs, &name) {
                    let o = v8::Object::new(scope);
                    let nv = v8_str(scope, &name);
                    let null_v = v8::null(scope);
                    set_prop(scope, o, "name", nv.into());
                    set_prop(scope, o, "namespace", null_v.into());
                    let idx = attrs.length();
                    attrs.set_index(scope, idx, o.into());
                }
            }
        }
        4 => {
            // removeAttribute
            let (name, _) = san_item_name_ns(scope, args.get(0));
            if let Some(attrs) = prop_arr(scope, st, "attributes") {
                let filtered = san_filter_out_name(scope, attrs, &name);
                set_prop(scope, st, "attributes", filtered.into());
            }
        }
        5 => {
            // allowProcessingInstruction
            let n = args.get(0).to_rust_string_lossy(scope);
            if let Some(pis) = prop_arr(scope, st, "processingInstructions") {
                let mut found = false;
                for i in 0..pis.length() {
                    if pis
                        .get_index(scope, i)
                        .map(|v| v.to_rust_string_lossy(scope) == n)
                        .unwrap_or(false)
                    {
                        found = true;
                        break;
                    }
                }
                if !found {
                    let nv = v8_str(scope, &n);
                    let idx = pis.length();
                    pis.set_index(scope, idx, nv.into());
                }
            }
        }
        6 => {
            // removeProcessingInstruction
            let n = args.get(0).to_rust_string_lossy(scope);
            if let Some(pis) = prop_arr(scope, st, "processingInstructions") {
                let mut kept: Vec<Local<v8::Value>> = Vec::new();
                for i in 0..pis.length() {
                    if let Some(v) = pis.get_index(scope, i) {
                        if v.to_rust_string_lossy(scope) != n {
                            kept.push(v);
                        }
                    }
                }
                let out = v8::Array::new(scope, kept.len() as i32);
                for (i, v) in kept.into_iter().enumerate() {
                    out.set_index(scope, i as u32, v);
                }
                set_prop(scope, st, "processingInstructions", out.into());
            }
        }
        7 => {
            // setComments
            let b = args.get(0).boolean_value(scope);
            set_prop_bool(scope, st, "comments", b);
        }
        8 => {
            // setDataAttributes
            let b = args.get(0).boolean_value(scope);
            set_prop_bool(scope, st, "dataAttributes", b);
        }
        9 => {
            // removeUnsafe (no-op after brand check)
        }
        _ => {}
    }
});

webidl_cb!(fn cb_sanitizer_get(scope, global, args, mut rv) -> Option<()> {
    let st = san_use(scope, args.this())?;
    let out = v8::Object::new(scope);
    if let Some(el) = get_prop(scope, st, "elements") {
        let c = san_json_clone(scope, global, el);
        set_prop(scope, out, "elements", c);
    }
    if let Some(at) = get_prop(scope, st, "attributes") {
        let c = san_json_clone(scope, global, at);
        set_prop(scope, out, "attributes", c);
    }
    if let Some(cm) = get_prop(scope, st, "comments") {
        set_prop(scope, out, "comments", cm);
    }
    if let Some(da) = get_prop(scope, st, "dataAttributes") {
        set_prop(scope, out, "dataAttributes", da);
    }
    if let Some(pi) = prop_arr(scope, st, "processingInstructions") {
        let copy = v8::Array::new(scope, pi.length() as i32);
        for i in 0..pi.length() {
            if let Some(v) = pi.get_index(scope, i) {
                copy.set_index(scope, i, v);
            }
        }
        set_prop(scope, out, "processingInstructions", copy.into());
    }
    if let Some(rep) = prop_arr(scope, st, "replaced") {
        if rep.length() > 0 {
            let c = san_json_clone(scope, global, rep.into());
            set_prop(scope, out, "replaceWithChildrenElements", c);
        }
    }
    rv.set(out.into());
});

pub fn install_sanitizer(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(prev) = prop_fn(scope, global, "Sanitizer") else {
        return;
    };
    let Some(proto) = prop_obj(scope, prev.into(), "prototype") else {
        return;
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let ctor = mk_ctor(scope, cb_sanitizer_ctor, "Sanitizer", 0, undef);
    set_prop(scope, ctor.into(), "prototype", proto.into());
    let ck = v8_str(scope, "constructor");
    let mut cd = v8::PropertyDescriptor::new_from_value_writable(ctor.into(), true);
    cd.set_enumerable(false);
    cd.set_configurable(true);
    let _ = proto.define_property(scope, ck.into(), &cd);
    let _ = call_global(scope, global, "_markNative", &[ctor.into()]);

    let sk = v8_str(scope, "Sanitizer");
    let mut sd = v8::PropertyDescriptor::new_from_value_writable(ctor.into(), true);
    sd.set_enumerable(false);
    sd.set_configurable(true);
    let _ = global.define_property(scope, sk.into(), &sd);

    for (idx, &(name, len)) in SAN_METHODS.iter().enumerate() {
        let dv: Local<v8::Value> = v8::Integer::new(scope, idx as i32).into();
        let f = mk_fn(scope, cb_sanitizer_method, name, len, dv);
        let _ = call_global(scope, global, "_markNative", &[f.into()]);
        let k = v8_str(scope, name);
        let mut d = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
        d.set_enumerable(true);
        d.set_configurable(true);
        let _ = proto.define_property(scope, k.into(), &d);
    }
    let f_get = mk_fn(scope, cb_sanitizer_get, "get", 0, undef);
    let _ = call_global(scope, global, "_markNative", &[f_get.into()]);
    let gk = v8_str(scope, "get");
    let mut gd = v8::PropertyDescriptor::new_from_value_writable(f_get.into(), true);
    gd.set_enumerable(true);
    gd.set_configurable(true);
    let _ = proto.define_property(scope, gk.into(), &gd);

    // Reorder Sanitizer.prototype to Chrome 157 order
    let want = v8::Array::new(scope, 12);
    for (i, name) in [
        "allowAttribute",
        "allowElement",
        "get",
        "removeAttribute",
        "removeElement",
        "removeUnsafe",
        "replaceElementWithChildren",
        "setComments",
        "setDataAttributes",
        "allowProcessingInstruction",
        "removeProcessingInstruction",
        "constructor",
    ]
    .iter()
    .enumerate()
    {
        let s = v8_str(scope, name);
        want.set_index(scope, i as u32, s.into());
    }
    let _ = call_global(
        scope,
        global,
        "__ditingReorderProto",
        &[proto.into(), want.into()],
    );
}
