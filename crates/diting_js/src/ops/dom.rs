// DOM 命令 dispatch 脊柱：op_dom 分诊 + 写路径布局失效 + attachShadow — split out of the god file (ratchet, #75).

use diting_dom::tree::Node as DomNode;
use diting_dom::{AttachShadowError, DomTree, NodeData, NodeId, ShadowRootMode};
use diting_ops::diting_op;
use diting_runtime::op_glue::{EncodeError, ToV8Object};
use diting_runtime::state::OpState;

use super::dom_cmds::{
    dom_cmd_attr_state, dom_cmd_create, dom_cmd_document, dom_cmd_mutate, dom_cmd_tree,
};
#[cfg(feature = "screenshot")]
use super::dom_style::{
    attr_write_is_layout_inert, hit_test_point_impl, style_write_is_paint_only,
};
use super::dom_style::{dom_cmd_geometry, dom_cmd_scroll_style, dom_cmd_sheets};
use super::SharedState;

/// Shadow-including connectivity in one crossing (Phase 5 刀1): the JS
/// getter used to chain-walk parentNode hop by hop — each hop a memoized
/// edge read, making this the edge memo's hottest consumer — replicating
/// tree semantics in JS. The tree already knows the answer; one typed op
/// replaces the whole chain and nothing is cached anywhere.
#[diting_op]
pub(super) fn op_is_connected(state: &OpState, nid: i32) -> bool {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return false,
    };
    let nid = NodeId::new(nid.max(0) as u32);
    dom.shadow_including_root(nid)
        .and_then(|r| dom.with_node(r, |n| matches!(n.data, NodeData::Document)))
        .unwrap_or(false)
}

/// First ancestor element with a given local name in one crossing (Phase 5
/// 刀2): the form/select owner walks this replaces paid a parentNode edge
/// read PLUS a localName read per hop in JS — the #225 boot-wedge hot loop.
/// Same shape as the isConnected migration: the tree walks itself.
#[diting_op]
pub(super) fn op_ancestor_local_name(state: &OpState, nid: i32, #[string] local: String) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    let mut cur = dom
        .get_node(NodeId::new(nid.max(0) as u32))
        .and_then(|n| n.parent);
    while let Some(id) = cur {
        let step = dom.with_node(id, |n| match &n.data {
            diting_dom::NodeData::Element { name, .. } if name.local.as_ref() == local => {
                (true, None)
            }
            _ => (false, n.parent),
        });
        match step {
            Some((true, _)) => return id.raw() as i32,
            Some((false, parent)) => cur = parent,
            None => return -1,
        }
    }
    -1
}

/// Element.closest() in one crossing (Phase 5 刀2): the generic selector
/// chain-walk is the remaining parentNode consumer shape from the #225 hot
/// ring — a memoized edge read plus a matches_selector string crossing per
/// hop. The tree parses once and walks itself; :scope stays bound to the
/// closest() receiver (the binding Chrome gives `:has(> :scope)`) instead of
/// rebounding per ancestor as the emulation did. Parse/unsupported-selector
/// errors keep the legacy op_dom face's verdict: no match.
#[diting_op]
pub(super) fn op_closest_selector(state: &OpState, nid: i32, #[string] selector: String) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    dom.closest_selector(NodeId::new(nid.max(0) as u32), &selector)
        .ok()
        .flatten()
        .map(|id| id.raw() as i32)
        .unwrap_or(-1)
}

/// querySelector/querySelectorAll in one typed crossing each (Phase 5
/// continuation): the tree already owns the whole walk — the string op only
/// ever serialized the root nid + selector in and the id list out (JSON for
/// the -all shape, reparsed in JS). A negative root nid means the document
/// root, which is exactly what the legacy unscoped `query_selector` command
/// did; element/fragment receivers pass their own nid for the scoped walk.
/// Parse/unsupported-selector errors keep the legacy face's verdict: no
/// match / empty list.
fn query_root(dom: &DomTree, nid: i32) -> NodeId {
    if nid < 0 {
        dom.document()
    } else {
        NodeId::new(nid as u32)
    }
}

/// Element.matches() in one crossing: same family as closest/querySelector.
/// The tree binds `:scope` to the tested element itself; parse errors keep
/// the legacy string op's verdict (no match).
#[diting_op]
pub(super) fn op_matches_selector(state: &OpState, nid: i32, #[string] selector: String) -> bool {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return false,
    };
    dom.matches_selector(NodeId::new(nid.max(0) as u32), &selector)
        .unwrap_or(false)
}

#[diting_op]
pub(super) fn op_query_selector(state: &OpState, nid: i32, #[string] selector: String) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    dom.query_selector_from(query_root(dom, nid), &selector)
        .ok()
        .flatten()
        .map(|id| id.raw() as i32)
        .unwrap_or(-1)
}

#[diting_op]
#[object]
pub(super) fn op_query_selector_all(
    state: &OpState,
    nid: i32,
    #[string] selector: String,
) -> Result<NodeIdList, deno_error::JsErrorBox> {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return Ok(NodeIdList(Vec::new())),
    };
    Ok(NodeIdList(
        dom.query_selector_all_from(query_root(dom, nid), &selector)
            .unwrap_or_default()
            .iter()
            .map(|id| id.raw() as i32)
            .collect(),
    ))
}

/// Phase 5 刀17: free a detached component's arena slots. The JS-side
/// wrapper GC (weak cache + FinalizationRegistry) drives this: a detached
/// tree component whose members have no live wrappers can never be reached
/// again — new references cannot form from outside a detached component —
/// so its slots recycle. Safety rails, all cheap:
///   1. root must resolve (a dead/alien nid refuses),
///   2. root must have no parent (the component root, not a member),
///   3. root must not be the document node,
///   4. root must not be a shadow root (host-owned lifetime).
/// Reference liveness cannot be verified Rust-side, but connectivity can —
/// and the single-threaded JS caller makes the decision synchronously with
/// this call, so no re-attachment can interleave. Generation tagging makes
/// every side table safe even if a caller bug slips past the rails.
#[diting_op]
pub(super) fn op_free_subtree(state: &OpState, root: i32) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else { return 0 };
    let nid = NodeId::new(root.max(0) as u32);
    let Some(node) = dom.get_node(nid) else {
        return 0;
    };
    if node.parent.is_some() {
        return 0;
    }
    if nid == dom.document() || dom.is_shadow_root(nid) {
        return 0;
    }
    dom.remove(nid);
    1
}

#[diting_op]
pub(super) fn op_document_body(state: &OpState) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    let html = dom.children(dom.document()).into_iter().find(|id| {
        dom.with_node(*id, |n| match &n.data {
            NodeData::Element { name, .. } => {
                name.ns == diting_html5ever::ns!(html) && name.local.as_str() == "html"
            }
            _ => false,
        })
        .unwrap_or(false)
    });
    let Some(html) = html else {
        return -1;
    };
    for id in dom.children(html) {
        let hit = dom
            .with_node(id, |n| match &n.data {
                NodeData::Element { name, .. } => {
                    name.ns == diting_html5ever::ns!(html)
                        && matches!(name.local.as_str(), "body" | "frameset")
                }
                _ => false,
            })
            .unwrap_or(false);
        if hit {
            return id.raw() as i32;
        }
    }
    -1
}

fn tree_node<R>(
    state: &OpState,
    nid: i32,
    missing: impl FnOnce() -> R,
    read: impl FnOnce(&DomTree, &DomNode) -> R,
) -> R {
    if nid < 0 {
        return missing();
    }
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return missing(),
    };
    dom.with_node(NodeId::new(nid as u32), |n| read(dom, n))
        .unwrap_or_else(missing)
}

fn tree_edge(state: &OpState, nid: i32, pick: impl FnOnce(&DomNode) -> Option<NodeId>) -> i32 {
    tree_node(
        state,
        nid,
        || -1,
        |_, n| pick(n).map(|p| p.raw() as i32).unwrap_or(-1),
    )
}

/// Tree-edge reads in one typed crossing each (Phase 5 刀2): the string
/// multiplexer paid arg-stringify + parse + result-alloc + JS coercion per
/// access, which is what forced the parentNode edge memo into existence
/// (#225). parentNode's memo stays for now — hit cost still beats any
/// crossing — while the uncached child/sibling edges drop the string tax
/// directly. Fresh-binary probe: string edge reads cost ~1.7µs against
/// ~0.36-0.46µs for this typed shape.
#[diting_op]
pub(super) fn op_parent_node(state: &OpState, nid: i32) -> i32 {
    tree_edge(state, nid, |n| n.parent)
}

#[diting_op]
pub(super) fn op_first_child(state: &OpState, nid: i32) -> i32 {
    tree_edge(state, nid, |n| n.first_child)
}

#[diting_op]
pub(super) fn op_last_child(state: &OpState, nid: i32) -> i32 {
    tree_edge(state, nid, |n| n.last_child)
}

#[diting_op]
pub(super) fn op_next_sibling(state: &OpState, nid: i32) -> i32 {
    tree_edge(state, nid, |n| n.next_sibling)
}

#[diting_op]
pub(super) fn op_prev_sibling(state: &OpState, nid: i32) -> i32 {
    tree_edge(state, nid, |n| n.prev_sibling)
}

/// Leaf data reads in one typed crossing each (Phase 5 continuation): the
/// string path paid command parse plus JSON encode/decode for what is often
/// a fixed token. `_wrap` itself reads nodeType/tagName for every fresh
/// wrapper, so these are bootstrap-hot even when page script never touches
/// the getters directly.
#[diting_op]
pub(super) fn op_node_type(state: &OpState, nid: i32) -> i32 {
    tree_node(
        state,
        nid,
        || 0,
        |_, n| match &n.data {
            NodeData::Document => 9,
            NodeData::DocumentFragment => 11,
            NodeData::Element { .. } => 1,
            NodeData::Text { .. } => 3,
            NodeData::Comment { .. } => 8,
            NodeData::Doctype { .. } => 10,
            NodeData::ProcessingInstruction { .. } => 7,
        },
    )
}

fn dom_node_name(data: &NodeData) -> String {
    match data {
        NodeData::Document => "#document".to_string(),
        NodeData::DocumentFragment => "#document-fragment".to_string(),
        NodeData::Element { name, .. } => {
            if name.ns == diting_html5ever::ns!(html) {
                name.local.as_str().to_ascii_uppercase()
            } else {
                name.local.as_str().to_string()
            }
        }
        NodeData::Text { .. } => "#text".to_string(),
        NodeData::Comment { .. } => "#comment".to_string(),
        NodeData::Doctype { name, .. } => name.clone(),
        NodeData::ProcessingInstruction { target, .. } => target.clone(),
    }
}

#[diting_op]
#[string]
pub(super) fn op_node_name(state: &OpState, nid: i32) -> String {
    tree_node(state, nid, String::new, |_, n| dom_node_name(&n.data))
}

#[diting_op]
#[string]
pub(super) fn op_tag_name(state: &OpState, nid: i32) -> String {
    tree_node(state, nid, String::new, |_, n| {
        n.as_element()
            .map(|name| {
                if name.ns == diting_html5ever::ns!(html) {
                    name.local.as_str().to_ascii_uppercase()
                } else {
                    name.local.as_str().to_string()
                }
            })
            .unwrap_or_default()
    })
}

#[diting_op]
#[string]
pub(super) fn op_raw_tag_name(state: &OpState, nid: i32) -> String {
    tree_node(state, nid, String::new, |_, n| {
        n.as_element()
            .map(|name| name.local.as_str().to_string())
            .unwrap_or_default()
    })
}

#[diting_op]
#[string]
pub(super) fn op_text_content(state: &OpState, nid: i32) -> String {
    tree_node(state, nid, String::new, |dom, _| {
        dom.text_content(NodeId::new(nid.max(0) as u32))
    })
}

/// Nullable string return for attribute reads: absent (null) and
/// empty-valued ("") are different answers, and the op framework's string
/// channel has no Option shape — the object channel constructs either side
/// directly.
pub(super) struct NullableStr(Option<String>);

impl ToV8Object for NullableStr {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        match self.0 {
            Some(s) => {
                let v = v8::String::new(scope, &s).ok_or(EncodeError("str alloc"))?;
                Ok(v.into())
            }
            None => Ok(v8::null(scope).into()),
        }
    }
}

/// Attribute value read in one typed crossing (Phase 5 continuation):
/// getAttribute is the scraping workload's hottest read (href/src/data-*
/// extraction) and the string op paid a JSON encode + JS-side parse per
/// call. Exact-match only, same as the legacy command — case folding stays
/// in the JS face's retry, so the fast path never pays for it.
#[diting_op]
#[object]
pub(super) fn op_get_attribute(
    state: &OpState,
    nid: i32,
    #[string] name: String,
) -> Result<NullableStr, deno_error::JsErrorBox> {
    Ok(tree_node(
        state,
        nid,
        || NullableStr(None),
        |_, n| NullableStr(n.get_attribute(&name).map(|s| s.to_string())),
    ))
}

/// Element creation in one typed crossing: createElement is the framework
/// boot path's hottest mint (React/vdom render loops) and the string op
/// paid the round-trip serialization per node. Namespace mapping is exactly
/// the legacy command's: the XHTML namespace passes verbatim, anything else
/// (including the empty string for the null namespace) is taken as given.
#[diting_op]
pub(super) fn op_create_element(
    state: &OpState,
    #[string] name: String,
    #[string] ns: String,
) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    let ns = if ns == "http://www.w3.org/1999/xhtml" {
        diting_html5ever::ns!(html)
    } else {
        diting_html5ever::Namespace::from(ns.as_str())
    };
    dom.new_node(NodeData::Element {
        name: diting_html5ever::QualName::new(
            None,
            ns,
            diting_html5ever::LocalName::from(name.as_str()),
        ),
        attrs: vec![],
        template_contents: None,
        mathml_annotation_xml_integration_point: false,
        live_value: None,
        live_checked: None,
        live_indeterminate: false,
    })
    .raw() as i32
}

/// Text-node mint in one typed crossing: framework render loops create far
/// more text nodes than elements, and each one paid the string round trip.
/// The legacy command is a plain NodeData::Text mint with no fixups, so the
/// typed op is the same construction verbatim.
#[diting_op]
pub(super) fn op_create_text_node(state: &OpState, #[string] data: String) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    dom.new_node(NodeData::Text { contents: data }).raw() as i32
}

/// Comment mint in one typed crossing — same shape as the text op.
#[diting_op]
pub(super) fn op_create_comment_node(state: &OpState, #[string] data: String) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    dom.new_node(NodeData::Comment { contents: data }).raw() as i32
}

#[diting_op]
pub(super) fn op_create_processing_instruction(
    state: &OpState,
    #[string] target: String,
    #[string] data: String,
) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    dom.new_node(NodeData::ProcessingInstruction { target, data })
        .raw() as i32
}

#[diting_op]
pub(super) fn op_create_doctype(
    state: &OpState,
    #[string] name: String,
    #[string] public_id: String,
    #[string] system_id: String,
) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    dom.new_node(NodeData::Doctype {
        name,
        public_id,
        system_id,
    })
    .raw() as i32
}

#[diting_op]
#[string]
pub(super) fn op_doctype_info(state: &OpState, nid: i32) -> String {
    tree_node(state, nid, String::new, |_, n| match &n.data {
        NodeData::Doctype {
            name,
            public_id,
            system_id,
        } => format!("{name}\x1f{public_id}\x1f{system_id}"),
        _ => String::new(),
    })
}

/// setAttribute in one typed crossing (Phase 5 刀11): the mutation-storm
/// workload's hottest write (classList add/remove and style writes all
/// funnel through here — 4 ops per mutation-loop iteration in the census).
/// The pipeline is shared verbatim with the legacy string command; only the
/// wire changes: name/value/ns cross as separate typed strings instead of a
/// NUL-packed positional (which also fixes the fidelity leak of values that
/// themselves contain a NUL), and the outcome crosses as a direct v8 object
/// instead of a serde_json string the JS side re-parsed.
pub(crate) struct SetAttrOutcome(pub(crate) super::dom_cmds::SetAttrWrite);

impl ToV8Object for SetAttrOutcome {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let w = self.0;
        // Null-when-empty: the overwhelming write fires nothing (no observer
        // watching, no CE upgraded, no id/name/href semantics), and the
        // object+keystring construction measured SLOWER than the legacy
        // string round trip it replaced (0.7 vs 0.38µs). v8 null crosses
        // free and the JS guards already read it as the legacy "true" case.
        if w.nd.is_none() && w.ce.is_none() && !w.sh && !w.mo && w.sc.is_none() {
            return Ok(if w.conn {
                v8::Boolean::new(scope, true).into()
            } else {
                v8::null(scope).into()
            });
        }
        let obj = v8::Object::new(scope);
        let scv: v8::Local<v8::Value> = match &w.sc {
            Some(ids) => {
                let arr = v8::Array::new(scope, ids.len() as i32);
                for (i, id) in ids.iter().enumerate() {
                    let nv: v8::Local<v8::Value> = v8::Integer::new(scope, *id).into();
                    arr.set_index(scope, i as u32, nv)
                        .ok_or(EncodeError("array set"))?;
                }
                arr.into()
            }
            None => v8::null(scope).into(),
        };
        let sc_k = v8::String::new(scope, "sc").ok_or(EncodeError("key alloc"))?;
        obj.set(scope, sc_k.into(), scv)
            .ok_or(EncodeError("field set"))?;
        // nd: array of touched names or v8 null — JS gates on Array.isArray.
        let ndv: v8::Local<v8::Value> = match &w.nd {
            Some(names) => {
                let arr = v8::Array::new(scope, names.len() as i32);
                for (i, n) in names.iter().enumerate() {
                    let s = v8::String::new(scope, n).ok_or(EncodeError("str alloc"))?;
                    arr.set_index(scope, i as u32, s.into())
                        .ok_or(EncodeError("array set"))?;
                }
                arr.into()
            }
            None => v8::null(scope).into(),
        };
        // ce: positional [nid, local, old, new, ns] exactly as the legacy
        // json array — old/new/ns are v8 null when absent.
        let cev: v8::Local<v8::Value> = match &w.ce {
            Some(rec) => {
                let arr = v8::Array::new(scope, 5);
                let nv: v8::Local<v8::Value> = v8::Integer::new(scope, rec.nid).into();
                arr.set_index(scope, 0, nv)
                    .ok_or(EncodeError("array set"))?;
                let lv = v8::String::new(scope, &rec.local).ok_or(EncodeError("str alloc"))?;
                arr.set_index(scope, 1, lv.into())
                    .ok_or(EncodeError("array set"))?;
                for (idx, opt) in [(2u32, &rec.old), (3, &rec.new), (4, &rec.ns)] {
                    let v: v8::Local<v8::Value> = match opt {
                        Some(s) => {
                            let sv = v8::String::new(scope, s).ok_or(EncodeError("str alloc"))?;
                            sv.into()
                        }
                        None => v8::null(scope).into(),
                    };
                    arr.set_index(scope, idx, v)
                        .ok_or(EncodeError("array set"))?;
                }
                arr.into()
            }
            None => v8::null(scope).into(),
        };
        let shv: v8::Local<v8::Value> = v8::Boolean::new(scope, w.sh).into();
        let mov: v8::Local<v8::Value> = v8::Boolean::new(scope, w.mo).into();
        let cv: v8::Local<v8::Value> = v8::Boolean::new(scope, w.conn).into();
        for (name, v) in [
            ("nd", ndv),
            ("ce", cev),
            ("sh", shv),
            ("mo", mov),
            ("c", cv),
        ] {
            let key = v8::String::new(scope, name).ok_or(EncodeError("key alloc"))?;
            obj.set(scope, key.into(), v)
                .ok_or(EncodeError("field set"))?;
        }
        Ok(obj.into())
    }
}

#[diting_op]
#[object]
pub(super) fn op_set_attribute(
    state: &OpState,
    nid: i32,
    #[string] name: String,
    #[string] value: String,
    #[string] ns: String,
) -> Result<SetAttrOutcome, deno_error::JsErrorBox> {
    let nid = NodeId::new(nid.max(0) as u32);
    #[cfg(feature = "screenshot")]
    set_attr_layout_triage(state, nid, &name, &value, &ns);
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => {
            return Ok(SetAttrOutcome(super::dom_cmds::SetAttrWrite::default()));
        }
    };
    let ns_opt = if ns.is_empty() {
        None
    } else {
        Some(ns.as_str())
    };
    Ok(SetAttrOutcome(super::dom_cmds::set_attribute_impl(
        &gs, dom, nid, &name, &value, ns_opt,
    )))
}

/// removeAttribute in one typed crossing (Phase 5 刀13): symmetric to the
/// set_attribute migration — same payload shape, same null-when-empty
/// return, plus the remove-side layout triage (no style identity/paint
/// diff exists for removal: the legacy command skips that arm entirely).
/// `has_ns` reproduces the legacy wire's second-field presence exactly.
#[diting_op]
#[object]
pub(super) fn op_remove_attribute(
    state: &OpState,
    nid: i32,
    #[string] name: String,
    has_ns: bool,
    #[string] ns: String,
) -> Result<SetAttrOutcome, deno_error::JsErrorBox> {
    let nid = NodeId::new(nid.max(0) as u32);
    #[cfg(feature = "screenshot")]
    {
        // Remove-side triage: detached writes only invalidate iframe cache;
        // absent attrs skip; inert writes skip; class/id drop paint only.
        let gs = state.borrow::<SharedState>().clone();
        let gsr = gs.borrow();
        let connected = gsr.dom.as_ref().is_some_and(|d| d.is_connected(nid));
        if !connected {
            gsr.drop_iframe_layout();
        } else {
            let present = has_ns
                || gsr
                    .dom
                    .as_ref()
                    .and_then(|d| d.with_node(nid, |n| n.get_attribute(&name).is_some()))
                    .unwrap_or(false);
            if present {
                let inert = {
                    let names = gsr.attr_selector_names.borrow();
                    attr_write_is_layout_inert(&name, names.as_ref())
                };
                if !inert {
                    if name.eq_ignore_ascii_case("class") || name.eq_ignore_ascii_case("id") {
                        gsr.drop_paint_only();
                    } else {
                        gsr.drop_layout();
                    }
                }
            }
        }
    }
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => {
            return Ok(SetAttrOutcome(super::dom_cmds::SetAttrWrite::default()));
        }
    };
    let ns_opt = if ns.is_empty() {
        None
    } else {
        Some(ns.as_str())
    };
    Ok(SetAttrOutcome(super::dom_cmds::remove_attribute_impl(
        &gs, dom, nid, &name, has_ns, ns_opt,
    )))
}

/// characterData write in one typed crossing (Phase 5 刀13): React-style
/// text patching pays this per text update (the vdom census's hottest
/// remaining string op). The whole legacy payload was one bool — the MO
/// arm flag — so the typed return is the bare bool, no object at all.
#[diting_op]
pub(super) fn op_set_text_content(state: &OpState, nid: i32, #[string] text: String) -> bool {
    let nid = NodeId::new(nid.max(0) as u32);
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return false,
    };
    #[cfg(feature = "screenshot")]
    {
        if !dom.is_connected(nid) {
            gs.drop_iframe_layout();
        } else {
            let same = dom
                .with_node(nid, |n| match &n.data {
                    NodeData::Text { contents } => contents == &text,
                    _ => false,
                })
                .unwrap_or(false);
            if !same {
                gs.drop_layout();
            }
        }
    }
    super::dom_cmds::set_text_content_impl(&gs, dom, nid, &text)
}

/// Fast single-op path for simple `Element.textContent = "..."` writes.
#[diting_op]
pub(super) fn op_set_element_text_fast(state: &OpState, nid: i32, #[string] text: String) -> bool {
    let nid = NodeId::new(nid.max(0) as u32);
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return false;
    };
    super::dom_cmds::set_element_text_fast_impl(&gs, dom, nid, &text)
}

/// Per-node namespace read in one typed crossing: platform_bundle's isHtml
/// canon pays this per attribute operation through the namespaceURI getter.
/// Empty string crosses as-is — the null-namespace mapping stays in the JS
/// getter, exactly as the legacy command's wire.
#[diting_op]
#[object]
pub(super) fn op_namespace_uri(
    state: &OpState,
    nid: i32,
) -> Result<NullableStr, deno_error::JsErrorBox> {
    Ok(tree_node(
        state,
        nid,
        || NullableStr(None),
        // Null for non-elements exactly as the legacy command (as_element
        // gate) — the empty string is the element's own null namespace, a
        // different verdict the JS getter maps to null itself.
        |_, n| NullableStr(n.as_element().map(|name| name.ns.as_str().to_string())),
    ))
}

/// Document URL in one typed crossing: contentType derivation reads it per
/// isHtml verdict in the platform attr layer.
#[diting_op]
#[object]
pub(super) fn op_document_url_typed(
    state: &OpState,
) -> Result<NullableStr, deno_error::JsErrorBox> {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    Ok(NullableStr(Some(gs.document.url().to_string())))
}

/// Form control dirty value (`NodeData::Element::live_value`), single-sourced
/// in Rust so JS accessors, CSS selectors, and paint share one copy.
#[diting_op]
#[object]
pub(super) fn op_get_live_value(
    state: &OpState,
    nid: i32,
) -> Result<NullableStr, deno_error::JsErrorBox> {
    Ok(tree_node(
        state,
        nid,
        || NullableStr(None),
        |_, n| NullableStr(n.live_value().map(str::to_string)),
    ))
}

#[diting_op]
pub(super) fn op_set_live_value(state: &OpState, nid: i32, #[string] value: String) {
    let nid = NodeId::new(nid.max(0) as u32);
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    if let Some(dom) = &gs.dom {
        #[cfg(feature = "screenshot")]
        if dom.is_connected(nid) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        dom.with_node_mut(nid, |n| n.set_live_value(value));
        dom.note_live_change();
    }
}

/// Form control dirty checkedness (`-1` = unset, `0` = false, `1` = true).
#[diting_op]
pub(super) fn op_get_live_checked(state: &OpState, nid: i32) -> i32 {
    tree_node(
        state,
        nid,
        || -1,
        |_, n| match n.live_checked() {
            None => -1,
            Some(false) => 0,
            Some(true) => 1,
        },
    )
}

#[diting_op]
pub(super) fn op_set_live_checked(state: &OpState, nid: i32, checked: bool) {
    let nid = NodeId::new(nid.max(0) as u32);
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    if let Some(dom) = &gs.dom {
        #[cfg(feature = "screenshot")]
        if dom.is_connected(nid) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        dom.with_node_mut(nid, |n| n.set_live_checked(checked));
        dom.note_live_change();
    }
}

#[diting_op]
pub(super) fn op_get_live_indeterminate(state: &OpState, nid: i32) -> bool {
    tree_node(state, nid, || false, |_, n| n.live_indeterminate())
}

#[diting_op]
pub(super) fn op_set_live_indeterminate(state: &OpState, nid: i32, indeterminate: bool) {
    let nid = NodeId::new(nid.max(0) as u32);
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    if let Some(dom) = &gs.dom {
        #[cfg(feature = "screenshot")]
        if dom.is_connected(nid) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        dom.with_node_mut(nid, |n| n.set_live_indeterminate(indeterminate));
        dom.note_live_change();
    }
}

#[diting_op]
pub(super) fn op_set_popover_open(state: &OpState, nid: i32, open: bool) {
    let nid = NodeId::new(nid.max(0) as u32);
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    if let Some(dom) = &gs.dom {
        #[cfg(feature = "screenshot")]
        if dom.is_connected(nid) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        dom.set_popover_open(nid, open);
        dom.note_live_change();
    }
}

/// Single-source scroll offsets: viewport root lives in `SharedState::scroll_offset`
/// (screenshot) or `DomTree::scroll_offsets`, and element scrollers live in
/// `DomTree::scroll_offsets`. No JS `_scrollLeft`/`_scrollTop` mirror exists.
#[diting_op]
pub(super) fn op_get_scroll_x(state: &OpState, nid: i32, is_root: bool) -> f64 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    #[cfg(feature = "screenshot")]
    if is_root {
        return gs.scroll_offset.0 as f64;
    }
    #[cfg(not(feature = "screenshot"))]
    let _ = is_root;
    let Some(dom) = &gs.dom else {
        return 0.0;
    };
    dom.node_scroll(NodeId::new(nid.max(0) as u32))[0] as f64
}

#[diting_op]
pub(super) fn op_get_scroll_y(state: &OpState, nid: i32, is_root: bool) -> f64 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    #[cfg(feature = "screenshot")]
    if is_root {
        return gs.scroll_offset.1 as f64;
    }
    #[cfg(not(feature = "screenshot"))]
    let _ = is_root;
    let Some(dom) = &gs.dom else {
        return 0.0;
    };
    dom.node_scroll(NodeId::new(nid.max(0) as u32))[1] as f64
}

#[diting_op]
pub(super) fn op_set_scroll_x(state: &OpState, nid: i32, is_root: bool, x: f64) -> bool {
    let nx = if x.is_finite() && x > 0.0 {
        x as f32
    } else {
        0.0
    };
    let gs = state.borrow::<SharedState>().clone();
    #[cfg(feature = "screenshot")]
    if is_root {
        let mut gs = gs.borrow_mut();
        let changed = gs.scroll_offset.0 != nx;
        gs.scroll_offset.0 = nx;
        return changed;
    }
    #[cfg(not(feature = "screenshot"))]
    let _ = is_root;
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return false;
    };
    let id = NodeId::new(nid.max(0) as u32);
    let cur = dom.node_scroll(id);
    if cur[0] == nx {
        return false;
    }
    dom.set_node_scroll(id, nx, cur[1]);
    true
}

#[diting_op]
pub(super) fn op_set_scroll_y(state: &OpState, nid: i32, is_root: bool, y: f64) -> bool {
    let ny = if y.is_finite() && y > 0.0 {
        y as f32
    } else {
        0.0
    };
    let gs = state.borrow::<SharedState>().clone();
    #[cfg(feature = "screenshot")]
    if is_root {
        let mut gs = gs.borrow_mut();
        let changed = gs.scroll_offset.1 != ny;
        gs.scroll_offset.1 = ny;
        return changed;
    }
    #[cfg(not(feature = "screenshot"))]
    let _ = is_root;
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return false;
    };
    let id = NodeId::new(nid.max(0) as u32);
    let cur = dom.node_scroll(id);
    if cur[1] == ny {
        return false;
    }
    dom.set_node_scroll(id, cur[0], ny);
    true
}

/// getElementById in one typed crossing: the tree already resolves through
/// the id index in O(1); the string op only serialized the round trip.
#[diting_op]
pub(super) fn op_get_element_by_id(state: &OpState, #[string] id: String) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    dom.get_element_by_id(&id)
        .map(|n| n.raw() as i32)
        .unwrap_or(-1)
}

pub(super) struct NodeIdList(Vec<i32>);

impl ToV8Object for NodeIdList {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let elements = self
            .0
            .iter()
            .map(|nid| v8::Integer::new(scope, *nid).into())
            .collect::<Vec<v8::Local<v8::Value>>>();
        Ok(v8::Array::new_with_elements(scope, &elements).into())
    }
}

pub(super) struct NullableNodeIdList(Option<Vec<i32>>);

impl ToV8Object for NullableNodeIdList {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        match self.0 {
            Some(ids) => NodeIdList(ids).to_v8_object(scope),
            None => Ok(v8::null(scope).into()),
        }
    }
}

/// Native hit-test for `document.elementFromPoint` / `elementsFromPoint`.
/// Returns front-to-back matching element `NodeId`s when a layout run is
/// available (`screenshot` feature), or `null` to fall back to the JS grid.
#[diting_op]
#[object]
pub(super) fn op_hit_test_point(
    state: &OpState,
    x: f64,
    y: f64,
) -> Result<NullableNodeIdList, deno_error::JsErrorBox> {
    #[cfg(feature = "screenshot")]
    {
        let gs = state.borrow::<SharedState>().clone();
        let gs = gs.borrow();
        let Some(dom) = &gs.dom else {
            return Ok(NullableNodeIdList(None));
        };
        Ok(NullableNodeIdList(hit_test_point_impl(
            &gs, dom, x as f32, y as f32,
        )))
    }
    #[cfg(not(feature = "screenshot"))]
    {
        let _ = (state, x, y);
        Ok(NullableNodeIdList(None))
    }
}

fn child_id_list(state: &OpState, nid: i32, elements_only: bool) -> NodeIdList {
    tree_node(
        state,
        nid,
        || NodeIdList(Vec::new()),
        |dom, _| {
            let nid = NodeId::new(nid.max(0) as u32);
            NodeIdList(
                dom.children(nid)
                    .into_iter()
                    .filter(|id| {
                        !elements_only || dom.get_node(*id).map(|n| n.is_element()).unwrap_or(false)
                    })
                    .map(|id| id.raw() as i32)
                    .collect(),
            )
        },
    )
}

/// Child-list reads as direct v8 arrays (Phase 5 continuation): the scan-op
/// family already established that native object/array construction beats
/// JSON encode + JS parse once the payload is structured. The JS face still
/// owns wrapper identity (`_wrap` / `_wrapEl`); Rust only crosses the tree's
/// id list without serializing it through a string.
#[diting_op]
#[object]
pub(super) fn op_child_nodes(
    state: &OpState,
    nid: i32,
) -> Result<NodeIdList, deno_error::JsErrorBox> {
    Ok(child_id_list(state, nid, false))
}

#[diting_op]
#[object]
pub(super) fn op_element_children(
    state: &OpState,
    nid: i32,
) -> Result<NodeIdList, deno_error::JsErrorBox> {
    Ok(child_id_list(state, nid, true))
}

/// Zero-allocation element child/sibling queries (`childElementCount`,
/// `firstElementChild`, `lastElementChild`, `hasElementChild`,
/// `nextElementSibling`, `previousElementSibling`).
/// `mode`: 0=count, 1=first, 2=last, 3=has_any (0|1), 4=next_sib, 5=prev_sib.
#[diting_op]
pub(super) fn op_element_nav(state: &OpState, nid: i32, mode: i32) -> i32 {
    let default = if matches!(mode, 0 | 3) { 0 } else { -1 };
    if nid < 0 {
        return default;
    }
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let Some(dom) = &gs.dom else {
        return default;
    };
    let id = NodeId::new(nid as u32);
    match mode {
        0 => dom.child_element_count(id) as i32,
        1 => dom.first_element_child(id).map_or(-1, |n| n.raw() as i32),
        2 => dom.last_element_child(id).map_or(-1, |n| n.raw() as i32),
        3 => i32::from(dom.has_element_child(id)),
        4 => dom.next_element_sibling(id).map_or(-1, |n| n.raw() as i32),
        5 => dom.prev_element_sibling(id).map_or(-1, |n| n.raw() as i32),
        _ => default,
    }
}

/// Attach a native shadow root to a host element (`Element.prototype.attachShadow`).
/// Returns the root's node id, or -2 when the host already has a shadow root
/// (JS maps that to the spec's NotSupportedError) and -1 for any other failure
/// (missing DOM, non-element host, bad mode).
#[diting_op]
pub(super) fn op_shadow_attach(state: &OpState, host_nid: u32, #[string] mode: String) -> i32 {
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    let dom = match &gs.dom {
        Some(d) => d,
        None => return -1,
    };
    let mode = match mode.as_str() {
        "open" => ShadowRootMode::Open,
        "closed" => ShadowRootMode::Closed,
        _ => return -1,
    };
    match dom.attach_shadow_root(NodeId::new(host_nid), mode) {
        Ok(root) => root.raw() as i32,
        Err(AttachShadowError::HostAlreadyHasShadowRoot) => -2,
        Err(_) => -1,
    }
}

#[diting_op]
#[string]
pub(super) fn op_dom(
    state: &OpState,
    #[string] cmd: String,
    #[string] arg1: String,
    #[string] arg2: String,
) -> String {
    // Anti-panic boundary: a panic in a DOM op would unwind through deno_core
    // into V8's FFI frame, where V8_Fatal calls abort(3) and takes the whole
    // engine (and every CDP client) down. Catch it so one malformed selector or
    // inconsistent tree node degrades to a null result for that single call.
    // No per-call clone: on the happy path this is just a landing pad, so the
    // hot DOM path (querySelector/getAttribute/...) pays nothing measurable.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        op_dom_inner(state, cmd, arg1, arg2)
    }))
    .unwrap_or_else(|_| {
        tracing::error!("op_dom panicked; returning null");
        "null".to_string()
    })
}

pub(super) fn op_dom_inner(state: &OpState, cmd: String, arg1: String, arg2: String) -> String {
    // Font-metrics truth tables (font_tables.rs): pure data, no DOM or
    // shared state needed — answered before the no-dom guard so a canvas in
    // a DOM-less realm still measures.
    if cmd == "font_table" {
        return crate::font_tables::lookup(&arg1, &arg2);
    }
    // Title write goes to the shared document (the getter reads the same
    // cell), so it must happen before the immutable borrow below — and
    // before the `gs.dom` early return, since a document always has a
    // title even with an empty tree.
    if cmd == "set_document_title" {
        let gs = state.borrow::<SharedState>().clone();
        gs.borrow().document.set_title(&arg1);
        return "null".into();
    }
    #[cfg(feature = "screenshot")]
    drop_layout_on_write(state, &cmd, &arg1, &arg2);
    let (arg1, arg2) = match dom_cmd_mut_state(state, &cmd, arg1, arg2) {
        Ok(answer) => return answer,
        Err(args) => args,
    };
    let gs = state.borrow::<SharedState>().clone();
    let gs = gs.borrow();
    // The history seed answers without a DOM tree and must survive the
    // no-dom guard: bootstrap reads these to re-seed its history stack
    // before any page script runs (obscura#1105).
    if cmd == "history_pos" {
        return gs.document.history_pos().to_string();
    }
    if cmd == "history_total" {
        return gs.document.history_total().to_string();
    }
    if cmd == "nav_activation" {
        return gs.document.nav_activation();
    }
    if cmd == "history_urls" {
        return gs.document.history_urls();
    }
    let dom = match &gs.dom {
        Some(d) => d,
        None => return "null".to_string(),
    };

    dom_cmd_document(&gs, dom, &cmd, arg1, arg2)
        .or_else(|(arg1, arg2)| dom_cmd_tree(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_attr_state(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_mutate(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_create(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_sheets(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_geometry(&gs, dom, &cmd, arg1, arg2))
        .or_else(|(arg1, arg2)| dom_cmd_scroll_style(&gs, dom, &cmd, arg1, arg2))
        .unwrap_or_else(|_| "null".into())
}

/// Style/tree writes don't all bump the DomTree epoch (attribute-level
/// mutations don't allocate nodes), so the memoized layout run must be
/// dropped explicitly at the write commands — the bootstrap mirrors
/// this set as _DOM_MUTATION_COMMANDS for its getComputedStyle
/// snapshot epoch, and both sides see the same op_dom traffic through
/// the same choke point.
/// The set_attribute arm of drop_layout_on_write, factored for the typed op
/// (Phase 5 刀11): same decision chain — style byte-identity skips all
/// invalidation, transform/opacity-only style writes and class/id writes
/// drop paint but keep the solve, inert attributes skip unless a loaded
/// selector references the name, everything else drops layout. Runs
/// pre-write: the identity/paint diffs read the OLD attribute still on the
/// node. The value here is the clean typed argument — the legacy packed
/// wire's trailing NUL-namespace tail never corrupts the style compare.
#[cfg(feature = "screenshot")]
pub(super) fn set_attr_layout_triage(
    state: &OpState,
    nid: NodeId,
    name: &str,
    value: &str,
    ns: &str,
) {
    let gs = state.borrow::<SharedState>().clone();
    let gsr = gs.borrow();
    let connected = gsr.dom.as_ref().is_some_and(|d| d.is_connected(nid));
    if !connected {
        gsr.drop_iframe_layout();
        return;
    }
    let old = if ns.is_empty() {
        gsr.dom
            .as_ref()
            .and_then(|d| d.with_node(nid, |n| n.get_attribute(name).map(str::to_string)))
            .flatten()
    } else {
        None
    };
    if ns.is_empty() && old.as_deref() == Some(value) {
        return;
    }
    let paint_only = name.eq_ignore_ascii_case("style")
        && style_write_is_paint_only(old.as_deref(), Some(value));
    let inert = {
        let names = gsr.attr_selector_names.borrow();
        attr_write_is_layout_inert(name, names.as_ref())
    };
    let class_or_id = name.eq_ignore_ascii_case("class") || name.eq_ignore_ascii_case("id");
    if !inert {
        if paint_only || class_or_id {
            gsr.drop_paint_only();
        } else {
            gsr.drop_layout();
        }
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn drop_layout_on_write(state: &OpState, cmd: &str, arg1: &str, _arg2: &str) {
    if matches!(
        cmd,
        "set_inner_html" | "set_html_unsafe" | "set_contextual_fragment"
    ) {
        let gs = state.borrow::<SharedState>().clone();
        let gsr = gs.borrow();
        let connected = arg1
            .split(':')
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .map(NodeId::new)
            .is_some_and(|nid| gsr.dom.as_ref().is_some_and(|d| d.is_connected(nid)));
        if connected {
            gsr.drop_layout();
        } else {
            gsr.drop_iframe_layout();
        }
        return;
    }
    if matches!(
        cmd,
        "set_focused" | "set_selection" | "document_write_reset"
    ) {
        let gs = state.borrow::<SharedState>().clone();
        gs.borrow().drop_layout();
    }
}

/// `op_dom` commands that write shared state through a mutable borrow
/// (viewport, media env, root scroll, CSS clock, transition registry), so
/// they answer before the read-only borrow the families share.
#[cfg_attr(not(feature = "screenshot"), allow(unused_variables))]
pub(super) fn dom_cmd_mut_state(state: &OpState, cmd: &str, arg1: String, arg2: String) -> DomCmd {
    // Persona viewport: needs a mutable borrow, so it runs before the main
    // read-only `gs` alias below (same pattern as set_document_title).
    #[cfg(feature = "screenshot")]
    if cmd == "set_viewport" {
        let gs = state.borrow::<SharedState>().clone();
        let w = arg1.parse::<f32>().unwrap_or(1920.0);
        let h = arg2.parse::<f32>().unwrap_or(1000.0);
        if w.is_finite() && w > 0.0 && h.is_finite() && h > 0.0 {
            let mut gs = gs.borrow_mut();
            gs.viewport = (w, h);
            // Any rects memoized under the old ICB are stale now.
            gs.drop_layout();
        }
        return Ok("ok".into());
    }
    // Emulated media environment from CDP `Emulation.setEmulatedMedia`
    // (Playwright's page.emulateMedia). The bootstrap recomputes its
    // matchMedia tables first and then pushes the same pairs here, so the
    // cascade face and the script face flip together; @media arms re-parse
    // on the next layout run.
    #[cfg(feature = "screenshot")]
    if cmd == "set_media_env" {
        let gs = state.borrow::<SharedState>().clone();
        let features: Vec<(String, String)> = serde_json::from_str(&arg1).unwrap_or_default();
        let media_type = if arg2.eq_ignore_ascii_case("print") {
            diting_css::CssMediaType::Print
        } else {
            diting_css::CssMediaType::Screen
        };
        {
            let mut gs = gs.borrow_mut();
            gs.media_type = media_type;
            gs.media_overrides.features = features;
            gs.drop_layout();
        }
        return Ok("ok".into());
    }
    // CSS animation clock, driven by the video pump. Negative/NaN rejected;
    // t=0 (the pre-delay state) is a legal sample.
    #[cfg(feature = "screenshot")]
    if cmd == "set_css_time" {
        let gs = state.borrow::<SharedState>().clone();
        let t = arg1.parse::<f64>().unwrap_or(f64::NAN);
        if t.is_finite() && t >= 0.0 {
            let mut gs = gs.borrow_mut();
            if gs.css_time != Some(t) {
                gs.css_time = Some(t);
                gs.drop_paint_only();
            }
        }
        return Ok("ok".into());
    }
    // Transition registry (JS face detects the trigger and hands us the
    // before/after computed values). The a2 slot carries a JSON blob —
    // _domRaw only forwards two args. start=0 on the video timeline: page
    // scripts run once during settle, so a registered transition plays from
    // the pump's t=0. Live screenshots keep css_time=None and the sampler
    // no-ops (end state stands) — the settled-posture collapse.
    #[cfg(feature = "screenshot")]
    if cmd == "add_css_transition" {
        let gs = state.borrow::<SharedState>().clone();
        let Some(nid) = arg1.parse::<u32>().ok().map(NodeId::new) else {
            return Ok("ok".into());
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&arg2) else {
            return Ok("ok".into());
        };
        let Some(prop) = v
            .get("prop")
            .and_then(|x| x.as_str())
            .map(|s| s.to_ascii_lowercase())
        else {
            return Ok("ok".into());
        };
        let parse_val = |name: &str, s: &str| -> Option<diting_css::TransitionValue> {
            match name {
                "opacity" => s
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .map(|n| diting_css::TransitionValue::Opacity(n.clamp(0.0, 1.0))),
                "color" | "background-color" => diting_css::parse_color(s).map(|c| {
                    diting_css::TransitionValue::Color([
                        c.0 as f32, c.1 as f32, c.2 as f32, c.3 as f32,
                    ])
                }),
                // The computed snapshot is "none" or a `matrix(...)` string;
                // `none` maps to the identity-side arm of lerp_transform so
                // none↔matrix transitions still interpolate. A percentage
                // translate has no used value at snapshot time (the computed
                // table omits it) and fails to parse — no transition.
                "transform" => {
                    let s = s.trim();
                    if s == "none" || s.is_empty() {
                        Some(diting_css::TransitionValue::Transform(None))
                    } else {
                        diting_css::parse_transform(s)
                            .map(|t| diting_css::TransitionValue::Transform(Some(t)))
                    }
                }
                _ => None,
            }
        };
        let (Some(from), Some(to)) = (
            v.get("from")
                .and_then(|x| x.as_str())
                .and_then(|s| parse_val(&prop, s)),
            v.get("to")
                .and_then(|x| x.as_str())
                .and_then(|s| parse_val(&prop, s)),
        ) else {
            return Ok("ok".into());
        };
        let duration = (v.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32) / 1000.0;
        let delay = (v.get("delay").and_then(|x| x.as_f64()).unwrap_or(0.0) as f32) / 1000.0;
        if !duration.is_finite()
            || duration < 0.0
            || !delay.is_finite()
            || delay < 0.0
            || duration + delay <= 0.0
        {
            return Ok("ok".into());
        }
        let easing = v
            .get("easing")
            .and_then(|x| x.as_str())
            .and_then(diting_css::parse_easing_token)
            .unwrap_or(diting_css::Easing::CubicBezier(0.25, 0.1, 0.25, 1.0));
        let gs = gs.borrow_mut();
        let mut list = gs.css_transitions.borrow_mut();
        // A re-trigger on the same (node, property) replaces the pending
        // entry; the cap bounds a page that spams writes every frame.
        list.retain(|tr| !(tr.nid == nid.raw() as usize && tr.property == prop));
        if list.len() >= 256 {
            list.remove(0);
        }
        list.push(diting_css::CssTransition {
            nid: nid.raw() as usize,
            property: prop,
            from,
            to,
            start: 0.0,
            duration,
            delay,
            easing,
        });
        drop(list);
        gs.drop_paint_only();
        return Ok("ok".into());
    }
    Err((arg1, arg2))
}

/// One `op_dom` family's answer, or the args handed back: not this
/// family's command, the dispatcher tries the next one.
pub(crate) type DomCmd = Result<String, (String, String)>;

/// Node-id args that fail to parse must NOT silently become node 0 (the
/// document root) — a fake-receiver call like
/// `Element.prototype.setHTMLUnsafe.call({})` would otherwise wipe the
/// whole document. Mutating commands no-op on an invalid id.
pub(crate) fn parse_nid(s: &str) -> Option<NodeId> {
    s.parse::<u32>().ok().map(NodeId::new)
}
