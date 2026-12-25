//! XPath op bridge: the JS face (xpath face in the platform bundle) scans
//! prefixes via op_xpath_prefixes, resolves them JS-side (node resolvers go
//! through Node.lookupNamespaceURI, function/object resolvers are user JS),
//! then op_xpath_eval parses with the resolution map and evaluates over a
//! snapshot of the live tree. Stringly-typed per the house op style.

use std::cell::RefCell;
use std::collections::HashMap;

use diting_dom::NodeId;
use diting_ops::diting_op;
use diting_runtime::state::OpState;
use diting_xpath::{NamespaceResolver, SnapshotValue, evaluate_parsed_snapshot_xpath, parse};

use super::SharedState;
use crate::xpath_eval::{BackRef, build_snapshot};

/// Records every prefix the parser asks about, answering with a dummy
/// namespace so parse completes; the real resolutions come back from JS.
/// Cloneable so the parse can consume one copy while the caller keeps one.
#[derive(Clone)]
struct Collecting {
    seen: std::rc::Rc<RefCell<Vec<String>>>,
}
impl NamespaceResolver for Collecting {
    fn resolve_namespace_prefix(&self, prefix: &str) -> Option<String> {
        let mut seen = self.seen.borrow_mut();
        if !seen.iter().any(|p| p == prefix) {
            seen.push(prefix.to_string());
        }
        Some("urn:diting-collect".to_string())
    }
}

const MAX_XPATH_LEN: usize = 65_536;
const MAX_XPATH_DEPTH: usize = 64;
const MAX_XPATH_BINARY_OPS: usize = 512;
const MAX_XPATH_STEPS: usize = 64;
/// Cap chained multi-node expansion axes (`//`, `descendant::`, `ancestor::`,
/// `following::`, `preceding::`) per union branch so `//*//*//*...` cannot
/// blow up vendored `diting_xpath::eval` as O(N^k).
const MAX_XPATH_HEAVY_AXES_PER_BRANCH: usize = 8;

/// Reject pathologically deep, operator-chain, or multi-step exponential XPath
/// expressions before entering vendored `diting_xpath` so untrusted page JS
/// cannot overflow the call stack or trigger O(N^k) node-set OOM.
fn validate_xpath_complexity(expr: &str) -> Result<(), &'static str> {
    if expr.len() > MAX_XPATH_LEN {
        return Err("expression too long");
    }
    let bytes = expr.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut ops = 0usize;
    let mut steps = 0usize;
    let mut heavy_axes = 0usize;
    let mut quote: Option<u8> = None;
    'scan: while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' => {
                quote = Some(b);
                i += 1;
            }
            b'(' | b'[' => {
                depth += 1;
                if depth > MAX_XPATH_DEPTH {
                    return Err("nesting depth exceeded");
                }
                i += 1;
            }
            b')' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'/' => {
                steps += 1;
                if steps > MAX_XPATH_STEPS {
                    return Err("location path step limit exceeded");
                }
                if bytes.get(i + 1) == Some(&b'/') {
                    heavy_axes += 1;
                    if heavy_axes > MAX_XPATH_HEAVY_AXES_PER_BRANCH {
                        return Err("axis expansion complexity exceeded");
                    }
                    i += 2;
                } else {
                    i += 1;
                }
            }
            b'|' => {
                ops += 1;
                if ops > MAX_XPATH_BINARY_OPS {
                    return Err("expression complexity exceeded");
                }
                if depth == 0 {
                    heavy_axes = 0;
                }
                i += 1;
            }
            b'+' | b'-' | b'*' | b'=' | b'<' | b'>' => {
                ops += 1;
                if ops > MAX_XPATH_BINARY_OPS {
                    return Err("expression complexity exceeded");
                }
                i += 1;
            }
            b'a' | b'd' | b'f' | b'm' | b'o' | b'p' => {
                let prev_ident = i > 0
                    && (bytes[i - 1].is_ascii_alphanumeric()
                        || matches!(bytes[i - 1], b'_' | b'-' | b'.'));
                if !prev_ident {
                    for axis in [
                        b"descendant-or-self::".as_slice(),
                        b"descendant::".as_slice(),
                        b"ancestor-or-self::".as_slice(),
                        b"ancestor::".as_slice(),
                        b"following-sibling::".as_slice(),
                        b"following::".as_slice(),
                        b"preceding-sibling::".as_slice(),
                        b"preceding::".as_slice(),
                    ] {
                        let end = i + axis.len();
                        if bytes.get(i..end) == Some(axis) {
                            heavy_axes += 1;
                            if heavy_axes > MAX_XPATH_HEAVY_AXES_PER_BRANCH {
                                return Err("axis expansion complexity exceeded");
                            }
                            i = end;
                            continue 'scan;
                        }
                    }
                    for kw in [b"and".as_slice(), b"or", b"div", b"mod"] {
                        let end = i + kw.len();
                        let next_ident = end < bytes.len()
                            && (bytes[end].is_ascii_alphanumeric()
                                || matches!(bytes[end], b'_' | b'-' | b'.'));
                        if bytes.get(i..end) == Some(kw) && !next_ident {
                            ops += 1;
                            if ops > MAX_XPATH_BINARY_OPS {
                                return Err("expression complexity exceeded");
                            }
                            i = end;
                            continue 'scan;
                        }
                    }
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    Ok(())
}

use diting_runtime::op_glue::{
    EncodeError, ToV8Object, v8_set_bool, v8_set_f64, v8_set_str, v8_set_u32, v8_set_val,
    v8_str_array,
};

pub(super) enum XPathPrefixesReply {
    Ok(Vec<String>),
    Err(String),
}

impl ToV8Object for XPathPrefixesReply {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        match self {
            Self::Ok(pfs) => {
                let arr = v8_str_array(scope, &pfs);
                v8_set_val(scope, obj, "ok", arr.into());
            }
            Self::Err(msg) => v8_set_str(scope, obj, "err", &msg),
        }
        Ok(obj.into())
    }
}

pub(super) enum XPathNodeRef {
    StandaloneAttr,
    Node(u32),
    Attr(u32, String),
}

pub(super) enum XPathEvalReply {
    Boolean(bool),
    Number(f64),
    String(String),
    Nodes(Vec<XPathNodeRef>),
    Err {
        kind: &'static str,
        detail: Option<String>,
    },
}

impl XPathEvalReply {
    fn err(kind: &'static str) -> Self {
        Self::Err { kind, detail: None }
    }

    fn err_detail(kind: &'static str, detail: String) -> Self {
        Self::Err {
            kind,
            detail: Some(detail),
        }
    }
}

impl ToV8Object for XPathEvalReply {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        match self {
            Self::Err { kind, detail } => {
                v8_set_str(scope, obj, "err", kind);
                if let Some(d) = detail {
                    v8_set_str(scope, obj, "detail", &d);
                }
            }
            other => {
                let ok = v8::Object::new(scope);
                match other {
                    Self::Boolean(v) => {
                        v8_set_str(scope, ok, "kind", "boolean");
                        v8_set_bool(scope, ok, "v", v);
                    }
                    Self::Number(v) => {
                        v8_set_str(scope, ok, "kind", "number");
                        v8_set_f64(scope, ok, "v", v);
                    }
                    Self::String(v) => {
                        v8_set_str(scope, ok, "kind", "string");
                        v8_set_str(scope, ok, "v", &v);
                    }
                    Self::Nodes(nodes) => {
                        v8_set_str(scope, ok, "kind", "nodes");
                        let arr = v8::Array::new(scope, nodes.len() as i32);
                        for (i, n) in nodes.into_iter().enumerate() {
                            let item = v8::Object::new(scope);
                            match n {
                                XPathNodeRef::StandaloneAttr => {
                                    v8_set_bool(scope, item, "standalone_attr", true);
                                }
                                XPathNodeRef::Node(nid) => {
                                    v8_set_u32(scope, item, "nid", nid);
                                }
                                XPathNodeRef::Attr(owner, q) => {
                                    v8_set_u32(scope, item, "attr", owner);
                                    v8_set_str(scope, item, "name", &q);
                                }
                            }
                            let _ = arr.set_index(scope, i as u32, item.into());
                        }
                        v8_set_val(scope, ok, "nodes", arr.into());
                    }
                    Self::Err { .. } => unreachable!(),
                }
                v8_set_val(scope, obj, "ok", ok.into());
            }
        }
        Ok(obj.into())
    }
}

#[diting_op]
#[object]
pub(super) fn op_xpath_prefixes(state: &OpState, #[string] expr: String) -> XPathPrefixesReply {
    let _ = state;
    if let Err(detail) = validate_xpath_complexity(&expr) {
        return XPathPrefixesReply::Err(detail.to_string());
    }
    std::panic::catch_unwind(move || {
        let c = Collecting {
            seen: std::rc::Rc::new(RefCell::new(Vec::new())),
        };
        match parse(&expr, Some(c.clone()), true) {
            Ok(_) => XPathPrefixesReply::Ok(c.seen.borrow().clone()),
            Err(e) => XPathPrefixesReply::Err(format!("{e:?}")),
        }
    })
    .unwrap_or_else(|_| XPathPrefixesReply::Err("panic".to_string()))
}

#[derive(Clone)]
struct MapResolver {
    map: HashMap<String, String>,
}
impl NamespaceResolver for MapResolver {
    fn resolve_namespace_prefix(&self, prefix: &str) -> Option<String> {
        self.map.get(prefix).cloned()
    }
}

#[diting_op]
#[object]
pub(super) fn op_xpath_eval(
    state: &OpState,
    #[string] expr: String,
    ctx_nid: i32,
    #[from_v8] map: HashMap<String, String>,
    #[string] attr_name: String,
) -> XPathEvalReply {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        op_xpath_eval_inner(state, &expr, ctx_nid, map, &attr_name)
    }))
    .unwrap_or_else(|_| XPathEvalReply::err("panic"))
}

fn op_xpath_eval_inner(
    state: &OpState,
    expr: &str,
    ctx_nid: i32,
    map: HashMap<String, String>,
    attr_name: &str,
) -> XPathEvalReply {
    if let Err(detail) = validate_xpath_complexity(expr) {
        return XPathEvalReply::err_detail("syntax", detail.to_string());
    }
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return XPathEvalReply::err("no-dom");
    };
    let resolver = if map.is_empty() {
        None
    } else {
        Some(MapResolver { map })
    };
    let expr_parsed = match parse(expr, resolver, true) {
        Ok(e) => e,
        Err(diting_xpath::ParserError::FailedToResolveNamespacePrefix) => {
            return XPathEvalReply::err("namespace");
        }
        Err(e) => {
            return XPathEvalReply::err_detail("syntax", format!("{e:?}"));
        }
    };
    if ctx_nid == -2 {
        // Standalone Attr context node (ownerElement == null): build a 1-node
        // snapshot so `/` selects empty and `.`/`string(.)`/`name(.)` work.
        let (aname, aval) = attr_name.split_once('\0').unwrap_or((attr_name, ""));
        let (pfx, loc) = match aname.split_once(':') {
            Some((p, l)) => (Some(p.to_string()), l),
            None => (None, aname),
        };
        let mut b = diting_xpath::SnapshotBuilder::new();
        let aid = b.append_standalone_attribute(loc, aval, pfx, None);
        let snap = b.finish(aid);
        return format_xpath_result(
            evaluate_parsed_snapshot_xpath(&snap, &expr_parsed, aid),
            |ids| {
                ids.into_iter()
                    .filter(|&i| i == aid)
                    .map(|_| XPathNodeRef::StandaloneAttr)
                    .collect()
            },
        );
    }
    if ctx_nid < 0 {
        return XPathEvalReply::err("no-context");
    }
    let context = NodeId::new(ctx_nid as u32);
    // Snapshot cache: keyed on the tree's content-mutation epoch plus the
    // context's topmost ancestor (the snapshot root). A batch of evaluate
    // calls against an unmutated document shares one rebuild instead of
    // paying O(tree) per call.
    if attr_name == "\x01doc" {
        let Some(built) = crate::xpath_eval::build_snapshot_with_synthetic_doc(dom, context) else {
            return XPathEvalReply::err("no-context");
        };
        let doc_snap = built.root_snapshot_id;
        return format_xpath_result(
            evaluate_parsed_snapshot_xpath(&built.snapshot, &expr_parsed, doc_snap),
            |ids| {
                ids.iter()
                    .filter_map(|i| {
                        if *i == doc_snap {
                            return Some(XPathNodeRef::StandaloneAttr);
                        }
                        built.back.get(*i).cloned().flatten().map(|r| match r {
                            BackRef::Node(n) => XPathNodeRef::Node(n.raw()),
                            BackRef::Attr(owner, q) => XPathNodeRef::Attr(owner.raw(), q),
                        })
                    })
                    .collect()
            },
        );
    }
    let mut root = context;
    while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
        root = p;
    }
    let epoch = dom.mutation_epoch();
    let cached = gs
        .xpath_snapshot_cache
        .borrow()
        .as_ref()
        .filter(|(e, r, _)| *e == epoch && *r == root)
        .map(|(_, _, b)| b.clone());
    let built = match cached {
        Some(b) => b,
        None => {
            let Some(b) = build_snapshot(dom, context) else {
                return XPathEvalReply::err("no-context");
            };
            let b = std::rc::Rc::new(b);
            *gs.xpath_snapshot_cache.borrow_mut() = Some((epoch, root, b.clone()));
            b
        }
    };
    let ctx_snap = if attr_name.is_empty() {
        built.node_snap.get(&context).copied()
    } else {
        // attribute context: the context node is the attribute itself
        built
            .attr_snap
            .get(&(context, attr_name.to_string()))
            .copied()
    };
    let Some(ctx_snap) = ctx_snap else {
        return XPathEvalReply::err("no-context");
    };
    format_xpath_result(
        evaluate_parsed_snapshot_xpath(&built.snapshot, &expr_parsed, ctx_snap),
        |ids| {
            ids.iter()
                .filter_map(|i| built.back.get(*i).cloned().flatten())
                .map(|r| match r {
                    BackRef::Node(n) => XPathNodeRef::Node(n.raw()),
                    BackRef::Attr(owner, q) => XPathNodeRef::Attr(owner.raw(), q),
                })
                .collect()
        },
    )
}

fn format_xpath_result(
    res: Result<SnapshotValue, diting_xpath::SnapshotXPathEvaluationError>,
    map_nodes: impl FnOnce(Vec<usize>) -> Vec<XPathNodeRef>,
) -> XPathEvalReply {
    match res {
        Ok(SnapshotValue::Boolean(v)) => XPathEvalReply::Boolean(v),
        Ok(SnapshotValue::Number(v)) => XPathEvalReply::Number(v),
        Ok(SnapshotValue::String(v)) => XPathEvalReply::String(v),
        Ok(SnapshotValue::Nodes(ids)) => XPathEvalReply::Nodes(map_nodes(ids)),
        Err(e) => {
            // Chrome distinguishes type conversion failures ("Type conversion
            // failed while evaluating the expression.") from syntax errors;
            // both surface as SyntaxError but with different messages.
            let kind = if matches!(
                e,
                diting_xpath::SnapshotXPathEvaluationError::Evaluation(
                    diting_xpath::Error::NotANodeset
                )
            ) {
                "typeconv"
            } else {
                "eval"
            };
            XPathEvalReply::err_detail(kind, format!("{e:?}"))
        }
    }
}

#[cfg(test)]
mod round64_tests {
    use super::validate_xpath_complexity;

    #[test]
    fn round64_xpath_complexity_blocks_exponential_step_and_axis_bombs() {
        assert!(validate_xpath_complexity("//div[@id='main']/ul/li/a").is_ok());
        // Union of 10 branches with 1 `//` each is linear, not exponential.
        let union = (0..10)
            .map(|i| format!("//d{i}"))
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(validate_xpath_complexity(&union).is_ok());

        // Chained exponential axes in one branch must fail.
        assert!(validate_xpath_complexity(&"//*".repeat(9)).is_err());
        assert!(validate_xpath_complexity(&"descendant::*/".repeat(9)).is_err());
        // >64 location steps must fail.
        assert!(validate_xpath_complexity(&"/a".repeat(65)).is_err());
    }
}
