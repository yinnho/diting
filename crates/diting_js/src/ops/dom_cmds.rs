// dom_cmd 六族：document/query/tree/attr_state/mutate/create — split out of the god file (ratchet, #75).

use diting_dom::{DomTree, NodeData, NodeId, ShadowRootMode};

use super::dom::{parse_nid, DomCmd};
use super::dom_scan::{scan_families, scan_insertion, scan_removal, shadow_conn};
use super::node_order::{compare_node_order, node_child_index};
use super::referrer::resolve_referrer_policy_from;
use super::script_start::{mark_script_subtree_started, propagate_script_start_state};
use super::state::CeNodeState;
use super::JsState;

/// Decide whether an attribute write is a custom-element attribute reaction.
/// Rust owns the observed-attribute hit test and the old/new values; JS only
/// resolves the author callback object when draining the returned record.
fn ce_attr_reaction(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    qname: &str,
    old: Option<&str>,
    new: Option<&str>,
    ns: Option<&str>,
) -> Option<serde_json::Value> {
    let st = gs.ce_state.borrow().get(&nid).copied()?;
    if !st.upgraded || st.registry == 0 {
        return None;
    }
    let tag = dom.with_node(nid, |node| match &node.data {
        NodeData::Element { name, .. } => Some(name.local.to_string()),
        _ => None,
    })??;
    let local = qname
        .rsplit_once(':')
        .map(|(_, local)| local)
        .unwrap_or(qname);
    let hit = gs
        .ce_observed
        .borrow()
        .get(&st.registry)
        .and_then(|defs| defs.get(&tag))
        .is_some_and(|observed| observed.iter().any(|name| name == local));
    hit.then(|| serde_json::json!([nid.index() as i32, local, old, new, ns]))
}

/// Pre-mutation capture of a moved node's removal context for the
/// mutation-observer childList records: [old parent, prev sibling, next
/// sibling], siblings null at the ends. A move is a spec remove+insert
/// pair and Chrome emits the removal record at the old parent before the
/// insertion record — but the remove half happens inside the mutation op,
/// invisible to JS, so the data must be captured before it. None when the
/// node is parentless (a fresh insert, not a move).
/// Batch-flag suffix on a scan op's last argument (`nid\0b`): composite
/// mutations (fragment inserts, replaceChild, multi-node append/prepend)
/// suppress the per-step records — the JS orchestrator emits the single
/// combined record itself. The suppression rides the same crossing.
fn split_batch_arg(arg: &str) -> (&str, bool) {
    match arg.split_once('\0') {
        Some((nid, "b")) => (nid, true),
        _ => (arg, false),
    }
}

/// True when any observer is registered — the mutation ops gate their
/// pre-mutation capture on it so the unwatched fast path pays nothing.
fn mo_watching(gs: &JsState) -> bool {
    !gs.mo_registry.borrow().observers.is_empty()
}

/// Emit the move removal + insertion childList records of one scan-driven
/// insertion, in the spec order (removal at the old parent first). The mv
/// json is the pre-mutation capture move_removal_context made; insertion
/// siblings read post-mutation — the record's neighbours are the new ones.
fn mo_emit_insertion(
    gs: &JsState,
    dom: &DomTree,
    parent: NodeId,
    child: NodeId,
    mv: &Option<serde_json::Value>,
) -> bool {
    if !mo_watching(gs) {
        return false;
    }
    let mut matched = false;
    if let Some(arr) = mv.as_ref().and_then(|v| v.as_array()) {
        if arr.len() == 3 {
            let old_parent = NodeId::new(arr[0].as_u64().unwrap_or(0) as u32);
            let mv_prev = arr[1].as_u64().map(|x| NodeId::new(x as u32));
            let mv_next = arr[2].as_u64().map(|x| NodeId::new(x as u32));
            matched |= super::mo::mo_emit(
                gs,
                dom,
                "childList",
                old_parent,
                &[],
                &[child],
                None,
                None,
                mv_prev,
                mv_next,
            );
        }
    }
    let (prev, next) = dom
        .get_node(child)
        .map(|n| (n.prev_sibling, n.next_sibling))
        .unwrap_or((None, None));
    matched |= super::mo::mo_emit(
        gs,
        dom,
        "childList",
        parent,
        &[child],
        &[],
        None,
        None,
        prev,
        next,
    );
    matched
}

/// Inject the arming flag into a scan payload (`{"s":…}` shape): `mo` tells
/// JS records were queued this crossing, so it arms the microtask flush.
fn payload_with_mo(payload: String, matched: bool) -> String {
    if matched && payload.starts_with('{') {
        let mut out = payload;
        out.insert_str(1, "\"mo\":true,");
        out
    } else {
        payload
    }
}

fn move_removal_context(dom: &DomTree, nid: NodeId) -> Option<serde_json::Value> {
    dom.get_node(nid).and_then(|n| {
        n.parent.map(|old_parent| {
            serde_json::json!([
                old_parent.index() as i32,
                n.prev_sibling.map(|s| s.index() as i32),
                n.next_sibling.map(|s| s.index() as i32),
            ])
        })
    })
}

/// `op_dom` family: document-level reads: ids, title/url/referrer, base url, doctype.
pub(crate) fn dom_cmd_document(
    gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        "document_node_id" => dom.document().index().to_string(),
        "document_title" => serde_json::to_string(&gs.document.title()).unwrap_or("\"\"".into()),
        "document_referrer" => {
            serde_json::to_string(&gs.document.referrer()).unwrap_or("\"\"".into())
        }
        "document_url" => serde_json::to_string(&gs.document.url()).unwrap_or("\"\"".into()),
        // Document referrer policy (Referrer Policy §"Determine request's
        // Referrer Policy"): header-delivered policy beats every <meta
        // name=referrer>; "" = no policy (callers apply the spec default).
        "document_referrer_policy" => {
            let policy = resolve_referrer_policy_from(gs, dom);
            serde_json::to_string(&policy).unwrap_or("\"\"".into())
        }
        // Document BASE url (HTML §document-base-url): the document URL with
        // the first <base href> folded in. This is what relative URL
        // resolution (anchor/area href, form action, iframe src, fetch) must
        // resolve against — upstream obscura #658. document.URL and origin
        // checks stay on the plain "document_url".
        "document_base_url" => {
            let base = dom
                .query_selector("base[href]")
                .ok()
                .flatten()
                .and_then(|nid| {
                    dom.get_node(nid)
                        .and_then(|n| n.get_attribute("href").map(|v| v.to_string()))
                });
            let doc_url = gs.document.url();
            let folded = base.and_then(|href| {
                url::Url::parse(&doc_url)
                    .ok()
                    .and_then(|doc| doc.join(&href).ok())
                    .map(|u| u.to_string())
            });
            serde_json::to_string(&folded.unwrap_or(doc_url)).unwrap_or("\"\"".into())
        }
        "document_encoding" => {
            serde_json::to_string(&gs.document.encoding()).unwrap_or("\"UTF-8\"".into())
        }
        "document_content_type" => {
            serde_json::to_string(&gs.document.content_type()).unwrap_or("\"\"".into())
        }
        "document_element" => {
            for cid in dom.children(dom.document()) {
                if let Some(n) = dom.get_node(cid) {
                    if n.as_element()
                        .map(|name| name.local.as_str() == "html")
                        .unwrap_or(false)
                    {
                        return Ok(cid.index().to_string());
                    }
                }
            }
            "-1".into()
        }
        "document_doctype" => {
            for cid in dom.children(dom.document()) {
                if let Some(n) = dom.get_node(cid) {
                    if let diting_dom::NodeData::Doctype {
                        name,
                        public_id,
                        system_id,
                    } = &n.data
                    {
                        return Ok(serde_json::json!({
                            "name": name,
                            "publicId": public_id,
                            "systemId": system_id,
                            "nodeId": cid.index(),
                        })
                        .to_string());
                    }
                }
            }
            "null".into()
        }
        _ => return Err((arg1, arg2)),
    })
}

/// `op_dom` family: selector queries and matching.
pub(crate) fn dom_cmd_query(
    _gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        "get_element_by_id" => dom
            .get_element_by_id(&arg1)
            .map(|id| id.index().to_string())
            .unwrap_or("-1".into()),
        "query_selector" => dom
            .query_selector(&arg1)
            .ok()
            .flatten()
            .map(|id| id.index().to_string())
            .unwrap_or("-1".into()),
        "query_selector_all" => {
            let ids: Vec<i32> = dom
                .query_selector_all(&arg1)
                .ok()
                .map(|ids| ids.iter().map(|id| id.index() as i32).collect())
                .unwrap_or_default();
            serde_json::to_string(&ids).unwrap_or("[]".into())
        }
        "query_selector_scoped" => {
            let root_nid = arg1.parse::<u32>().unwrap_or(0);
            dom.query_selector_from(NodeId::new(root_nid), &arg2)
                .ok()
                .flatten()
                .map(|id| id.index().to_string())
                .unwrap_or("-1".into())
        }
        "query_selector_all_scoped" => {
            let root_nid = arg1.parse::<u32>().unwrap_or(0);
            let ids: Vec<i32> = dom
                .query_selector_all_from(NodeId::new(root_nid), &arg2)
                .ok()
                .map(|ids| ids.iter().map(|id| id.index() as i32).collect())
                .unwrap_or_default();
            serde_json::to_string(&ids).unwrap_or("[]".into())
        }
        // Single-element match with `:scope` bound to the element itself
        // (Element.matches semantics). "0" on a parse error, mirroring how the
        // query ops return empty results rather than surfacing the error.
        "matches_selector" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            if dom
                .matches_selector(NodeId::new(nid), &arg2)
                .unwrap_or(false)
            {
                "1".into()
            } else {
                "0".into()
            }
        }
        _ => return Err((arg1, arg2)),
    })
}

/// `op_dom` family: node identity and tree/shadow navigation.
pub(crate) fn dom_cmd_tree(
    _gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        "node_type" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.get_node(NodeId::new(nid))
                .map(|n| match &n.data {
                    NodeData::Document => "9",
                    NodeData::DocumentFragment => "11",
                    NodeData::Element { .. } => "1",
                    NodeData::Text { .. } => "3",
                    NodeData::Comment { .. } => "8",
                    NodeData::Doctype { .. } => "10",
                    NodeData::ProcessingInstruction { .. } => "7",
                })
                .unwrap_or("0")
                .into()
        }
        "node_name" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let name: String = dom
                .get_node(NodeId::new(nid))
                .map(|n| match &n.data {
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
                })
                .unwrap_or_default();
            serde_json::to_string(&name).unwrap_or("\"\"".into())
        }
        "text_content" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            serde_json::to_string(&dom.text_content(NodeId::new(nid))).unwrap_or("\"\"".into())
        }
        "parent_node" | "first_child" | "last_child" | "next_sibling" | "prev_sibling" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.get_node(NodeId::new(nid))
                .and_then(|n| match cmd {
                    "parent_node" => n.parent,
                    "first_child" => n.first_child,
                    "last_child" => n.last_child,
                    "next_sibling" => n.next_sibling,
                    "prev_sibling" => n.prev_sibling,
                    _ => None,
                })
                .map(|id| id.index().to_string())
                .unwrap_or("-1".into())
        }
        "next_in_subtree" => {
            let root = NodeId::new(arg1.parse::<u32>().unwrap_or(0));
            let current = NodeId::new(arg2.parse::<u32>().unwrap_or(0));
            dom.next_in_subtree(root, current)
                .map(|id| id.index().to_string())
                .unwrap_or("-1".into())
        }
        "next_after_subtree" => {
            let root = NodeId::new(arg1.parse::<u32>().unwrap_or(0));
            let current = NodeId::new(arg2.parse::<u32>().unwrap_or(0));
            dom.next_after_subtree(root, current)
                .map(|id| id.index().to_string())
                .unwrap_or("-1".into())
        }
        "prev_in_subtree" => {
            let root = NodeId::new(arg1.parse::<u32>().unwrap_or(0));
            let current = NodeId::new(arg2.parse::<u32>().unwrap_or(0));
            dom.prev_in_subtree(root, current)
                .map(|id| id.index().to_string())
                .unwrap_or("-1".into())
        }
        // Root of the local tree scope: ordinary parents only, so a shadow
        // descendant resolves to its ShadowRoot (getRootNode default).
        "tree_scope_root" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.tree_scope_root(NodeId::new(nid))
                .map(|id| id.index().to_string())
                .unwrap_or("-1".into())
        }
        // Topmost root after crossing ShadowRoot-to-host edges
        // (getRootNode({ composed: true })).
        "shadow_including_root" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.shadow_including_root(NodeId::new(nid))
                .map(|id| id.index().to_string())
                .unwrap_or("-1".into())
        }
        // The shadow root a host carries, as "root_index|mode" (or "-1").
        // The JS shadowRoot getter consults this for roots the parser
        // attached (declarative shadow DOM) — those never ran attachShadow,
        // so the wrapper-side cache is cold.
        "shadow_root_of" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            match dom.shadow_root(NodeId::new(nid)) {
                Some(root) => {
                    let mode = match dom.shadow_root_info(root).map(|i| i.mode) {
                        Some(ShadowRootMode::Closed) => "closed",
                        _ => "open",
                    };
                    format!("{}|{}", root.index(), mode)
                }
                None => "-1".into(),
            }
        }
        // Every shadow root in the tree as JSON [[host, root, mode], ...].
        // #95's hit-test pierce consumes the whole table in one call — the
        // engine's own registry, so closed roots are indistinguishable from
        // open ones here and page JS cannot forge entries.
        "shadow_hosts" => {
            let mut hosts: Vec<(usize, usize, &str)> = dom
                .shadow_hosts()
                .into_iter()
                .map(|(host, root, mode)| {
                    let m = if matches!(mode, ShadowRootMode::Closed) {
                        "closed"
                    } else {
                        "open"
                    };
                    (host.index(), root.index(), m)
                })
                .collect();
            hosts.sort();
            serde_json::to_string(&hosts).unwrap_or_else(|_| "[]".to_string())
        }
        "assigned_slot" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.assigned_slot(NodeId::new(nid))
                .map(|id| id.index().to_string())
                .unwrap_or("-1".into())
        }
        "assigned_nodes" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            // "null" vs "[]": a slot outside any shadow tree has no
            // assignment AND no fallback; a slot inside one that nothing is
            // assigned to serves its fallback children (the JS side reads
            // the distinction).
            match dom.assigned_nodes(NodeId::new(nid)) {
                Some(ids) => {
                    serde_json::to_string(&ids.iter().map(|id| id.index()).collect::<Vec<_>>())
                        .unwrap_or("[]".into())
                }
                None => "null".into(),
            }
        }
        "child_nodes" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let ids: Vec<i32> = dom
                .children(NodeId::new(nid))
                .iter()
                .map(|id| id.index() as i32)
                .collect();
            serde_json::to_string(&ids).unwrap_or("[]".into())
        }
        "tag_name" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let name = dom.get_node(NodeId::new(nid)).and_then(|n| n.as_element().map(|name|
                // HTML elements read uppercase (Chrome tagName convention);
                // XML-namespace elements keep their source case.
                if name.ns == diting_html5ever::ns!(html) { name.local.as_str().to_ascii_uppercase() } else { name.local.as_str().to_string() }
            )).unwrap_or_default();
            serde_json::to_string(&name).unwrap_or("\"\"".into())
        }
        // True per-node namespace from the tree (parsed SVG children inherit
        // theirs from the html5ever foreign-content parse; create_element
        // records what the caller passed). The JS-side namespaceURI getter
        // reads this — a JS-only heuristic used to report XHTML for every
        // parsed <path>/<g>/... (#28).
        "namespace_uri" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let ns = dom
                .get_node(NodeId::new(nid))
                .and_then(|n| n.as_element().map(|name| name.ns.as_str().to_string()));
            serde_json::to_string(&ns).unwrap_or("null".into())
        }
        _ => return Err((arg1, arg2)),
    })
}

/// `op_dom` family: attributes and live form/interaction state.
pub(crate) fn dom_cmd_attr_state(
    gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        "get_attribute" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let val = dom
                .get_node(NodeId::new(nid))
                .and_then(|n| n.get_attribute(&arg2).map(|s| s.to_string()));
            serde_json::to_string(&val).unwrap_or("null".into())
        }
        // Namespace reads now that the tree owns attribute namespaces
        // (刀4): arg2 for the pair lookups is "ns\0local" with an empty ns
        // standing for the null namespace. get_attribute_ns is the value
        // read, attr_qname_ns the reverse (namespace, local) -> qualified
        // name the Attr bookkeeping detaches by, attr_ns_of the forward
        // qualified-name -> namespace the Attr object carries.
        "get_attribute_ns" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let mut parts = arg2.split('\0');
            let (ns, local) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let val = dom
                .get_node(NodeId::new(nid))
                .and_then(|n| n.get_attribute_ns(ns, local).map(|s| s.to_string()));
            serde_json::to_string(&val).unwrap_or("null".into())
        }
        "attr_qname_ns" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let mut parts = arg2.split('\0');
            let (ns, local) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let qname = dom.get_node(NodeId::new(nid)).and_then(|n| {
                n.attrs()?
                    .iter()
                    .find(|a| a.name.ns.as_str() == ns && a.name.local.as_str() == local)
                    .map(|a| match &a.name.prefix {
                        Some(prefix) => {
                            format!("{}:{}", prefix.as_str(), a.name.local.as_str())
                        }
                        None => a.name.local.as_str().to_string(),
                    })
            });
            serde_json::to_string(&qname).unwrap_or("null".into())
        }
        "attr_ns_of" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let ns = dom.get_node(NodeId::new(nid)).and_then(|n| {
                n.attrs()?
                    .iter()
                    .find(|a| a.qualified_name_eq(&arg2))
                    .and_then(|a| {
                        let ns = a.name.ns.as_str();
                        (!ns.is_empty()).then(|| ns.to_string())
                    })
            });
            serde_json::to_string(&ns).unwrap_or("null".into())
        }
        "attribute_names" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let names: Vec<String> = dom
                .get_node(NodeId::new(nid))
                .map(|n| {
                    n.attrs()
                        .map(|a| {
                            a.iter()
                                .map(|x| match &x.name.prefix {
                                    // A namespaced attribute enumerates under
                                    // its qualified name (prefix:local); a
                                    // plain one carries the full name in local
                                    // already.
                                    Some(prefix) => {
                                        format!("{}:{}", prefix.as_str(), x.name.local.as_str())
                                    }
                                    None => x.name.local.as_str().to_string(),
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            serde_json::to_string(&names).unwrap_or("[]".into())
        }
        "set_attribute" => {
            let node_id = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            let mut nd_out = None;
            let mut ce = None;
            let mut sh = false;
            let mut mo_attr = false;
            let mut parts = arg2.split('\0');
            if let (Some(name), Some(value)) = (parts.next(), parts.next()) {
                let ns = parts.next().filter(|v| !v.is_empty());
                // The write stamps exactly what changed (class tokens, id,
                // attribute name): the incremental matcher re-matches only
                // the rules that read those. A namespaced write stores the
                // namespace on the attribute itself — it is DOM state the
                // tree owns (clones, serialization and custom-element
                // upgrade enumeration all read it back).
                let old = match ns {
                    Some(ns) => dom.set_attribute_ns_noted(node_id, ns, name, value),
                    None => dom.set_attribute_noted(node_id, name, value),
                };
                if name == "id" {
                    dom.update_id_index(node_id, old.as_deref(), Some(value));
                }
                ce = ce_attr_reaction(gs, dom, node_id, name, old.as_deref(), Some(value), ns);
                // MutationObserver: every setAttribute write is a record,
                // value-changed or not (the attribute write itself is the
                // mutation). The old value is the same capture the CE
                // reaction above already paid for.
                mo_attr = super::mo::mo_emit(
                    gs,
                    dom,
                    "attributes",
                    node_id,
                    &[],
                    &[],
                    Some(name),
                    old.clone(),
                    None,
                    None,
                );
                // Named registry: id/name writes re-evaluate membership for
                // connected elements — the delta drives the JS getter layer.
                if name == "id" || name == "name" {
                    let mut reg = gs.named_reg.borrow_mut();
                    reg.ensure_primed(dom);
                    let nd = reg.refresh_attr(dom, node_id);
                    if !nd.is_empty() {
                        nd_out = Some(nd.touched);
                    }
                }
                // Sheet-link reentry (HTML §the-link-element: "whenever an
                // href is set, changed… run these steps"): an href/rel write
                // on a connected LINK restarts its fetch — the connectivity
                // and tag triage are tree facts, so the flag is computed
                // here rather than re-decided in JS.
                if (name == "href" || name == "rel") && super::dom_scan::shadow_conn(dom, node_id) {
                    let is_link = dom
                        .with_node(node_id, |n| {
                            matches!(&n.data, diting_dom::NodeData::Element { name, .. } if name.local.as_str() == "link")
                        })
                        .unwrap_or(false);
                    if is_link {
                        sh = true;
                    }
                }
            }
            if nd_out.is_none() && ce.is_none() && !sh && !mo_attr {
                "true".into()
            } else {
                serde_json::to_string(&serde_json::json!({
                    "nd": nd_out,
                    "ce": ce,
                    "sh": sh,
                    "mo": mo_attr,
                }))
                .unwrap_or_else(|_| "true".into())
            }
        }
        // The form-control dirty value mirrored from the bootstrap's value
        // setter (see NodeData::Element::live_value). Not an attribute on
        // purpose: getAttribute/outerHTML must keep showing the ORIGINAL
        // value attribute like Chrome, while paint reads this instead.
        "set_live_value" => {
            let node_id = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            dom.with_node_mut(node_id, |n| n.set_live_value(arg2.to_string()));
            dom.note_live_change();
            "true".into()
        }
        // The checkable-input dirty checkedness mirror, same posture as
        // set_live_value: paint reads it to draw the checkbox/radio widget
        // state, while getAttribute/outerHTML keep showing only the parsed
        // `checked` attribute like Chrome.
        "set_live_checked" | "set_live_indeterminate" => {
            let node_id = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            dom.with_node_mut(node_id, |n| {
                if cmd == "set_live_checked" {
                    n.set_live_checked(arg2 == "1")
                } else {
                    n.set_live_indeterminate(arg2 == "1")
                }
            });
            dom.note_live_change();
            "true".into()
        }
        // Focus mirror (blitz#839): the bootstrap's focus()/blur() keep the
        // JS-side __diting_focused global for activeElement, and this op
        // mirrors the same fact into the tree so :focus/:focus-within/
        // :focus-visible selectors match on the next style run. arg2 "0"
        // clears (the JS side passes the node it is blurring; a blur when
        // some OTHER node holds focus must not steal it away).
        "set_focused" => {
            let node_id = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            if arg2 == "1" {
                dom.set_focused_node(Some(node_id));
            } else if dom.focused_node() == Some(node_id) {
                dom.set_focused_node(None);
            }
            "true".into()
        }
        // Hover/active mirrors (#152): the interaction layer's hover
        // transitions and press/release builders keep JS-side markers and
        // mirror the same facts into the tree so :hover/:active match on
        // the next style run. Same identity guard as set_focused's clear
        // arm — a stale blur/clear for a node that no longer holds the
        // state must not steal it.
        "set_hover" => {
            let node_id = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            if arg2 == "1" {
                dom.set_hovered_node(Some(node_id));
            } else if dom.hovered_node() == Some(node_id) {
                dom.set_hovered_node(None);
            }
            "true".into()
        }
        "set_active" => {
            let node_id = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            if arg2 == "1" {
                dom.set_active_node(Some(node_id));
            } else if dom.active_node() == Some(node_id) {
                dom.set_active_node(None);
            }
            "true".into()
        }
        // Fragment for :target. arg1 is location.hash without the leading
        // '#', still percent-encoded; the tree decodes it. Empty clears.
        "set_css_target" => {
            dom.set_css_target(&arg1);
            "true".into()
        }
        // Selection mirror (caret batch): the bootstrap's selection APIs
        // keep (start, end) in WeakMaps for JS reads; this op mirrors the
        // same record into the tree so paint can resolve the caret at
        // collect time. arg2 is "start,end" — the JS numbers verbatim;
        // paint clamps to the value's char count (UTF-16 vs chars diverge
        // on astral text, accepted).
        "set_selection" => {
            let node_id = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            let Some((start, end)) = arg2.split_once(',') else {
                return Ok("false".into());
            };
            let (Ok(start), Ok(end)) = (start.trim().parse::<usize>(), end.trim().parse::<usize>())
            else {
                return Ok("false".into());
            };
            dom.set_selection(Some((node_id, start, end)));
            "true".into()
        }
        _ => return Err((arg1, arg2)),
    })
}

/// `op_dom` family: serialization and tree mutation (innerHTML, append/insert/remove, document.write).
pub(crate) fn dom_cmd_mutate(
    gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        "inner_html" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            serde_json::to_string(&dom.inner_html(NodeId::new(nid))).unwrap_or("\"\"".into())
        }
        "outer_html" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            serde_json::to_string(&dom.outer_html(NodeId::new(nid))).unwrap_or("\"\"".into())
        }
        "append_child" => {
            let (parent, child) = match (parse_nid(&arg1), parse_nid(&arg2)) {
                (Some(p), Some(c)) => (p, c),
                _ => return Ok("false".into()),
            };
            dom.append_child(parent, child);
            "true".into()
        }
        // Insertion with the bookkeeping scan folded into the same crossing:
        // one preorder walk in Rust categorizes everything the JS insertion
        // pipeline used to pay a scoped querySelectorAll per family for
        // (scripts/links/styles/iframes/named bearers), plus the
        // shadow-including connectivity verdict the sub-preps re-walked the
        // parent chain per call for. Leaf subtrees scan in nanoseconds, so
        // the element_children probe gates the JS side used to need are
        // unnecessary here — the walk itself is the fast path.
        "append_child_scan" => {
            let (child_arg, batch) = split_batch_arg(&arg2);
            let (parent, child) = match (parse_nid(&arg1), parse_nid(&child_arg.to_string())) {
                (Some(p), Some(c)) => (p, c),
                _ => return Ok("false".into()),
            };
            let moved_conn = shadow_conn(dom, child);
            let mv = move_removal_context(dom, child);
            // Named registry (Phase 1): strip the moving subtree's membership
            // pre-mutation, re-evaluate post-mutation — moves, reparenting
            // into shadow trees and plain inserts all fall out of the pair.
            let mut nd = {
                let mut reg = gs.named_reg.borrow_mut();
                reg.ensure_primed(dom);
                reg.unregister_subtree(dom, child)
            };
            dom.append_child(parent, child);
            nd.merge(gs.named_reg.borrow_mut().register_subtree(dom, child));
            let mo = !batch && mo_emit_insertion(gs, dom, parent, child, &mv);
            let payload = scan_insertion(
                dom,
                parent,
                child,
                moved_conn,
                &nd,
                &gs.ce_state.borrow(),
                mv,
            );
            payload_with_mo(payload, mo)
        }
        "insert_before_scan" => {
            let (ref_arg, batch) = split_batch_arg(&arg2);
            let (new_node, ref_node) = match (parse_nid(&arg1), parse_nid(&ref_arg.to_string())) {
                (Some(n), Some(r)) => (n, r),
                _ => return Ok("false".into()),
            };
            let moved_conn = shadow_conn(dom, new_node);
            let mv = move_removal_context(dom, new_node);
            let mut nd = {
                let mut reg = gs.named_reg.borrow_mut();
                reg.ensure_primed(dom);
                reg.unregister_subtree(dom, new_node)
            };
            dom.insert_before(ref_node, new_node);
            nd.merge(gs.named_reg.borrow_mut().register_subtree(dom, new_node));
            let parent = dom
                .get_node(ref_node)
                .and_then(|n| n.parent)
                .unwrap_or(ref_node);
            let mo = !batch && mo_emit_insertion(gs, dom, parent, new_node, &mv);
            let payload = scan_insertion(
                dom,
                parent,
                new_node,
                moved_conn,
                &nd,
                &gs.ce_state.borrow(),
                mv,
            );
            payload_with_mo(payload, mo)
        }
        "remove_child" => {
            let child = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            dom.remove_child(child);
            "true".into()
        }
        // Removal mirror of the insertion scan: everything the JS removal
        // pipeline walked the subtree for, in the same crossing as the
        // detach. `e` is every element nid (preorder) — custom-element
        // disconnect and the animation/transition cancels iterate lists,
        // not tree edges; `n` carries named bearers WITH their raw attr
        // values so the untrack side computes exact registry names without
        // a single getAttribute round-trip. The subtree's internal edges
        // survive detachment, so scanning after the remove sees the same
        // shape the legacy pre-removal walk did.
        "remove_child_scan" => {
            let child = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            let batch = arg2 == "b";
            // Removal record context is pre-removal: parent, neighbours.
            let watching = mo_watching(gs);
            let (rm_parent, rm_prev, rm_next) = if watching {
                dom.get_node(child)
                    .map(|n| (n.parent, n.prev_sibling, n.next_sibling))
                    .unwrap_or((None, None, None))
            } else {
                (None, None, None)
            };
            {
                let mut reg = gs.named_reg.borrow_mut();
                reg.ensure_primed(dom);
            }
            dom.remove_child(child);
            let mo = watching
                && !batch
                && rm_parent
                    .map(|p| {
                        super::mo::mo_emit(
                            gs,
                            dom,
                            "childList",
                            p,
                            &[],
                            &[child],
                            None,
                            None,
                            rm_prev,
                            rm_next,
                        )
                    })
                    .unwrap_or(false);
            // The subtree's internal edges survive detachment, so the strip
            // walks the same nodes the pre-removal tree had.
            let nd = gs.named_reg.borrow_mut().unregister_subtree(dom, child);
            let payload = scan_removal(dom, child, &nd, &gs.ce_state.borrow());
            payload_with_mo(payload, mo)
        }
        // Standalone subtree scan for insertion paths whose mutation is not
        // a single append/insert (innerHTML import, parser-driven
        // construction): same payload shape as the insertion scan. Lets
        // every insertion pipeline caller retire its querySelectorAll
        // fallback.
        "scan_subtree" => {
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("{}".into()),
            };
            let conn = dom
                .shadow_including_root(nid)
                .map(|r| {
                    dom.with_node(r, |n| matches!(n.data, NodeData::Document))
                        .unwrap_or(false)
                })
                .unwrap_or(false);
            scan_families(
                dom,
                nid,
                conn,
                false,
                &super::named_reg::NamedDelta::default(),
                &gs.ce_state.borrow(),
                None,
            )
        }
        "insert_before" => {
            let (new_node, ref_node) = match (parse_nid(&arg1), parse_nid(&arg2)) {
                (Some(n), Some(r)) => (n, r),
                _ => return Ok("false".into()),
            };
            dom.insert_before(ref_node, new_node);
            "true".into()
        }
        "remove_attribute" => {
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            let mut parts = arg2.split('\0');
            let name = parts.next().unwrap_or_default();
            // removeAttributeNS always sends the second field (empty for a
            // null namespace); removeAttribute never does. The two match
            // differently: plain removal is by qualified name (ns-agnostic),
            // NS removal by (namespace, localName).
            let raw_ns = parts.next();
            let ns = raw_ns.filter(|v| !v.is_empty());
            let old = dom.get_node(nid).and_then(|n| {
                if raw_ns.is_some() {
                    n.get_attribute_ns(ns.unwrap_or(""), name)
                        .map(|s| s.to_string())
                } else {
                    n.get_attribute(name).map(|s| s.to_string())
                }
            });
            dom.with_node_mut(nid, |n| {
                if let NodeData::Element { attrs, .. } = &mut n.data {
                    if raw_ns.is_some() {
                        let want_ns = ns.unwrap_or("");
                        attrs.retain(|a| {
                            !(a.name.local.as_str() == name && a.name.ns.as_str() == want_ns)
                        });
                    } else {
                        attrs.retain(|a| !a.qualified_name_eq(name));
                    }
                }
            });
            // `Some("")` stands in for a present attribute whose value the
            // qualified-name read missed (namespaced): presence changed.
            dom.note_attr_change(nid, name, Some(old.as_deref().unwrap_or("")), None);
            let ce = old
                .is_some()
                .then(|| ce_attr_reaction(gs, dom, nid, name, old.as_deref(), None, ns))
                .flatten();
            // Chrome fires nothing when removing an absent attribute — the
            // presence capture doubles as the emission gate.
            let mo_attr = old.is_some()
                && super::mo::mo_emit(
                    gs,
                    dom,
                    "attributes",
                    nid,
                    &[],
                    &[],
                    Some(name),
                    old.clone(),
                    None,
                    None,
                );
            let mut nd_out = None;
            if name == "id" || name == "name" {
                let mut reg = gs.named_reg.borrow_mut();
                reg.ensure_primed(dom);
                let nd = reg.refresh_attr(dom, nid);
                if !nd.is_empty() {
                    nd_out = Some(nd.touched);
                }
            }
            if nd_out.is_none() && ce.is_none() && !mo_attr {
                "true".into()
            } else {
                serde_json::to_string(&serde_json::json!({
                    "nd": nd_out,
                    "ce": ce,
                    "mo": mo_attr,
                }))
                .unwrap_or_else(|_| "true".into())
            }
        }
        "set_inner_html" => {
            let target = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            let children = dom.children(target);
            // Named registry: strip every wiped child's subtree membership.
            // The host keeps its own bearers — only descendants leave.
            let mut nd = {
                let mut reg = gs.named_reg.borrow_mut();
                reg.ensure_primed(dom);
                let mut d = super::named_reg::NamedDelta::default();
                for child in &children {
                    d.merge(reg.unregister_subtree(dom, *child));
                }
                d
            };
            for child in children {
                dom.detach(child);
            }
            if !arg2.is_empty() {
                let context_name = dom
                    .with_node(target, |node| match &node.data {
                        NodeData::Element { name, .. } => Some(name.clone()),
                        _ => None,
                    })
                    .flatten();
                let fragment = match context_name {
                    Some(name) => diting_dom::parse_fragment_with_context(&arg2, name),
                    None => diting_dom::parse_fragment(&arg2),
                };
                let import_root = fragment.fragment_root();
                dom.import_children_from(target, &fragment, import_root);
                // innerHTML-created scripts are inert per spec — mark them
                // started so a later move/clone never executes them.
                for child in dom.children(target) {
                    mark_script_subtree_started(gs, child);
                }
            }
            // Re-evaluate membership for whatever children the target holds
            // now — replacement content registers, an empty write does not.
            {
                let mut reg = gs.named_reg.borrow_mut();
                for child in dom.children(target) {
                    nd.merge(reg.register_subtree(dom, child));
                }
            }
            if nd.is_empty() {
                "true".into()
            } else {
                serde_json::to_string(&serde_json::json!({
                    "nd": nd.touched
                }))
                .unwrap_or_else(|_| "true".into())
            }
        }
        // document.write() feeds the document's input stream, so the calls
        // share one parser and one tokenizer state. Returns the nodes that
        // became complete with this call as [[parent, node], …], parents
        // before children; a `parent` of 0 means the node belongs at the
        // insertion point, which the JS caller knows. Nothing is inserted
        // here: insertion must go through Node.appendChild on the JS side,
        // which also reports the mutation and runs written scripts.
        "document_write" => {
            gs.pending_write_nav.set(true);
            let mut slot = gs.write_stream.borrow_mut();
            let stream = slot.get_or_insert_with(crate::write_stream::DocumentWriteStream::new);
            let pairs: Vec<[i32; 2]> = stream
                .write(&arg2, dom)
                .iter()
                .map(|placement| {
                    [
                        placement.parent.map_or(0, |id| id.index() as i32),
                        placement.node.index() as i32,
                    ]
                })
                .collect();
            serde_json::to_string(&pairs).unwrap_or("[]".into())
        }
        // document.open() discards what the input stream holds and starts a
        // new document. Same load signal as document.write: setContent can
        // open and then write an empty string.
        "document_write_reset" => {
            gs.pending_write_nav.set(true);
            *gs.write_stream.borrow_mut() = None;
            "true".into()
        }
        "set_text_content" => {
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            // characterData record: the old value is the pre-write contents.
            // Only character-data node kinds mutate here — element text
            // replacement goes through child swaps, a different record type.
            let watching = mo_watching(gs);
            let old_text = if watching {
                dom.get_node(nid).and_then(|n| match &n.data {
                    NodeData::Text { contents } => Some(contents.clone()),
                    NodeData::Comment { contents } => Some(contents.clone()),
                    NodeData::ProcessingInstruction { data, .. } => Some(data.clone()),
                    _ => None,
                })
            } else {
                None
            };
            dom.with_node_mut(nid, |n| match &mut n.data {
                NodeData::Text { contents } => {
                    *contents = arg2.clone();
                }
                NodeData::Comment { contents } => {
                    *contents = arg2.clone();
                }
                NodeData::ProcessingInstruction { data, .. } => {
                    *data = arg2.clone();
                }
                _ => {}
            });
            // Text data feeds :empty on the parent.
            dom.note_text_change(nid);
            let mo = watching
                && old_text.is_some()
                && super::mo::mo_emit(
                    gs,
                    dom,
                    "characterData",
                    nid,
                    &[],
                    &[],
                    None,
                    old_text,
                    None,
                    None,
                );
            serde_json::to_string(&serde_json::json!({ "mo": mo }))
                .unwrap_or_else(|_| "true".into())
        }
        _ => return Err((arg1, arg2)),
    })
}

/// `op_dom` family: node creation, cloning and structural predicates.
pub(crate) fn dom_cmd_create(
    gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        "create_document_fragment" => dom.new_node(NodeData::DocumentFragment).index().to_string(),
        // DOMParser/createHTMLDocument synthesize real documents — their
        // elements ARE connected in spec terms (the shadow-including root
        // is a Document), unlike fragments. The CE adopt-document
        // semantics keyed off this distinction.
        "create_document" => dom.new_node(NodeData::Document).index().to_string(),
        "clone_node" => {
            let nid = match arg1.parse::<u32>() {
                Ok(n) => n,
                Err(_) => return Ok("-1".into()),
            };
            let source = NodeId::new(nid);
            match dom.clone_node(source, arg2 == "true") {
                Some(cloned) => {
                    propagate_script_start_state(dom, source, cloned, &gs.already_started_scripts);
                    cloned.index().to_string()
                }
                None => "-1".into(),
            }
        }
        "template_contents" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.template_contents(NodeId::new(nid))
                .map(|id| id.index().to_string())
                .unwrap_or("-1".into())
        }
        "create_element" => {
            // arg2 records a namespace on the node. The HTML path passes the
            // XHTML namespace explicitly (keeping tag_name/node_name's
            // uppercase convention); DOMParser's XML tree builder passes the
            // xmlns-resolved namespace, and an empty string is the null
            // namespace — what XML semantics require for elements with no
            // xmlns in scope. Serialization keys off this distinction: HTML
            // void elements self-close, XML elements always keep their
            // closing tag and text children.
            let ns = if arg2 == "http://www.w3.org/1999/xhtml" {
                diting_html5ever::ns!(html)
            } else {
                diting_html5ever::Namespace::from(arg2.as_str())
            };
            dom.new_node(NodeData::Element {
                name: diting_html5ever::QualName::new(
                    None,
                    ns,
                    diting_html5ever::LocalName::from(arg1.as_str()),
                ),
                attrs: vec![],
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            })
            .index()
            .to_string()
        }
        "create_text_node" => dom
            .new_node(NodeData::Text {
                contents: arg1.clone(),
            })
            .index()
            .to_string(),
        "create_comment_node" => dom
            .new_node(NodeData::Comment {
                contents: arg1.clone(),
            })
            .index()
            .to_string(),
        "create_processing_instruction" => {
            // arg1 = target, arg2 = data
            dom.new_node(NodeData::ProcessingInstruction {
                target: arg1.clone(),
                data: arg2.clone(),
            })
            .index()
            .to_string()
        }
        "create_doctype" => {
            // arg1 = name, arg2 = public_id. system_id stored only in the
            // JS wrapper since neither current WPT test reads it back from
            // the underlying tree.
            dom.new_node(NodeData::Doctype {
                name: arg1.clone(),
                public_id: arg2.clone(),
                system_id: String::new(),
            })
            .index()
            .to_string()
        }
        "pi_target" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let val = dom
                .get_node(NodeId::new(nid))
                .and_then(|n| match &n.data {
                    NodeData::ProcessingInstruction { target, .. } => Some(target.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            serde_json::to_string(&val).unwrap_or("\"\"".into())
        }
        "doctype_name" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let val = dom
                .get_node(NodeId::new(nid))
                .and_then(|n| match &n.data {
                    NodeData::Doctype { name, .. } => Some(name.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            serde_json::to_string(&val).unwrap_or("\"\"".into())
        }
        "doctype_public_id" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let val = dom
                .get_node(NodeId::new(nid))
                .and_then(|n| match &n.data {
                    NodeData::Doctype { public_id, .. } => Some(public_id.clone()),
                    _ => None,
                })
                .unwrap_or_default();
            serde_json::to_string(&val).unwrap_or("\"\"".into())
        }
        "element_children" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let ids: Vec<i32> = dom
                .children(NodeId::new(nid))
                .iter()
                .filter(|&&id| dom.get_node(id).map(|n| n.is_element()).unwrap_or(false))
                .map(|id| id.index() as i32)
                .collect();
            serde_json::to_string(&ids).unwrap_or("[]".into())
        }
        "has_child_nodes" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.get_node(NodeId::new(nid))
                .map(|n| n.first_child.is_some())
                .unwrap_or(false)
                .to_string()
        }
        "contains" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let other = arg2.parse::<u32>().unwrap_or(0);
            dom.descendants(NodeId::new(nid))
                .contains(&NodeId::new(other))
                .to_string()
        }
        // Index of a node among its parent's children. Walks prev siblings in
        // Rust, avoiding the per-step JS->op round trips a Range comparison
        // would otherwise make.
        "node_index" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            node_child_index(dom, NodeId::new(nid)).to_string()
        }
        // Document (preorder) tree order of two nodes: -1 if a precedes b, 1 if
        // a follows b, 0 if equal. Used by the Range boundary-point algorithms.
        // Phase 1 named-access resolution: the registry (ops/named_reg.rs)
        // is the single owner. Response: m = tree-ordered bearer nids,
        // via = per-match id|name (iframe-by-name unboxes to the
        // WindowProxy JS-side; id matches stay elements). Empty object =
        // unknown name. Second arg "doc" selects the document registry.
        "named_lookup" => {
            let mut reg = gs.named_reg.borrow_mut();
            reg.ensure_primed(dom);
            let matches = reg.lookup(dom, &arg1, arg2.trim() == "doc");
            if matches.is_empty() {
                return Ok("{}".into());
            }
            let nids: Vec<i32> = matches.iter().map(|(n, _)| n.index() as i32).collect();
            let vias: Vec<&str> = matches.iter().map(|(_, v)| *v).collect();
            serde_json::to_string(&serde_json::json!({ "m": nids, "via": vias }))
                .unwrap_or("{}".into())
        }
        // Boot-time getter install list: every window-registry name present
        // right now. Parser-built trees never produce deltas, so the JS
        // layer primes its getters from this once per document.
        "named_prime" => {
            let mut reg = gs.named_reg.borrow_mut();
            reg.ensure_primed(dom);
            serde_json::to_string(&serde_json::json!({
                "w": reg.all_window_names(),
                "d": reg.all_document_names(),
            }))
            .unwrap_or("{}".into())
        }
        "ce_registry_alloc" => {
            let id = gs.ce_next_registry.get();
            gs.ce_next_registry.set(id + 1);
            id.to_string()
        }
        "ce_define_observed" => {
            if let Ok(rid) = arg1.trim().parse::<u32>() {
                let mut parts = arg2.split('\0');
                if let Some(name) = parts.next() {
                    let observed: Vec<String> = parts
                        .filter(|v| !v.is_empty())
                        .map(str::to_string)
                        .collect();
                    gs.ce_observed
                        .borrow_mut()
                        .entry(rid)
                        .or_default()
                        .insert(name.to_string(), observed);
                }
            }
            "true".into()
        }
        // Phase 2 刀1: custom-element state channel. ce_query takes a
        // comma-separated nid list and returns [[upgraded, connected, registry], …]
        // positionally — scan-driven reaction paths batch-read state in one
        // crossing instead of per-element expando lookups. ce_mark writes
        // one nid's state: arg2 is "up\0conn" as 0/1 flags plus an optional
        // registry id; absent means preserve the upgrading registry already
        // recorded for the node.
        "ce_query" => {
            let states = gs.ce_state.borrow();
            let out: Vec<serde_json::Value> = arg1
                .split(',')
                .filter(|s| !s.is_empty())
                .map(|s| {
                    let nid = NodeId::new(s.trim().parse::<u32>().unwrap_or(u32::MAX));
                    let st = states.get(&nid).copied().unwrap_or_default();
                    serde_json::json!([st.upgraded, st.connected, st.registry])
                })
                .collect();
            serde_json::to_string(&out).unwrap_or("[]".into())
        }
        "ce_mark" => {
            if let Some(nid) = parse_nid(&arg1) {
                let mut parts = arg2.split('\0');
                let up = parts.next() == Some("1");
                let conn = parts.next() == Some("1");
                let rid = parts.next().and_then(|v| v.parse::<u32>().ok());
                let mut states = gs.ce_state.borrow_mut();
                if !up && !conn {
                    states.remove(&nid);
                } else {
                    let old = states.get(&nid).copied().unwrap_or_default();
                    states.insert(
                        nid,
                        CeNodeState {
                            upgraded: up,
                            connected: conn,
                            registry: rid.unwrap_or(old.registry),
                        },
                    );
                }
            }
            "true".into()
        }
        // Node -> registry association (Phase 2 刀4). ce_bind writes:
        // arg2 is the registry id, or "0" for an explicit null binding.
        // ce_bind_query reads: -1 absent (inherit the window registry),
        // 0 explicit null, positive = the bound registry id. Absence is
        // the default so the map stays empty on ordinary pages.
        "ce_bind" => {
            if let Some(nid) = parse_nid(&arg1) {
                if let Ok(rid) = arg2.trim().parse::<u32>() {
                    gs.ce_node_reg.borrow_mut().insert(nid, rid);
                }
            }
            "true".into()
        }
        "ce_bind_query" => {
            let out = parse_nid(&arg1)
                .and_then(|nid| gs.ce_node_reg.borrow().get(&nid).copied())
                .map(|rid| rid as i64)
                .unwrap_or(-1);
            out.to_string()
        }
        // Upgrade-time attribute reactions, enumerated lazily at drain
        // time: one [localName, null, value, namespace] per observed
        // attribute currently present, in attribute-list order. The
        // enumeration must happen after the author constructor ran —
        // constructor code can add or remove attributes — so the scan
        // cannot carry it; Rust still owns the hit test against the
        // upgrading registry's captured observed list plus the exact
        // values, and JS only invokes the callbacks in order.
        "ce_upgrade_attrs" => {
            let out = parse_nid(&arg1).and_then(|nid| {
                let st = gs.ce_state.borrow().get(&nid).copied()?;
                if !st.upgraded || st.registry == 0 {
                    return None;
                }
                dom.with_node(nid, |node| {
                    if let NodeData::Element { name, attrs, .. } = &node.data {
                        gs.ce_observed
                            .borrow()
                            .get(&st.registry)
                            .and_then(|defs| defs.get(name.local.as_str()))
                            .cloned()
                            .map(|list| {
                                attrs
                                    .iter()
                                    .filter(|at| list.iter().any(|o| o == at.name.local.as_str()))
                                    .map(|at| {
                                        let ns = at.name.ns.as_str();
                                        serde_json::json!([
                                            at.name.local.as_str(),
                                            serde_json::Value::Null,
                                            at.value,
                                            if ns.is_empty() {
                                                serde_json::Value::Null
                                            } else {
                                                serde_json::Value::String(ns.to_string())
                                            },
                                        ])
                                    })
                                    .collect::<Vec<_>>()
                            })
                    } else {
                        None
                    }
                })
                .flatten()
            });
            serde_json::to_string(&out.unwrap_or_default()).unwrap_or("[]".into())
        }
        // Node removal recycles nothing by itself, but detached subtrees
        // lose the connection half of every CE state they hold — the scan
        // consumer drives those transitions through ce_mark.
        "compare_order" => {
            let a = NodeId::new(arg1.parse::<u32>().unwrap_or(0));
            let b = NodeId::new(arg2.parse::<u32>().unwrap_or(0));
            compare_node_order(dom, a, b).to_string()
        }
        // Root (topmost ancestor) of a node, in one op rather than an O(depth)
        // walk of parentNode ops from JS.
        "node_root" => {
            let mut cur = NodeId::new(arg1.parse::<u32>().unwrap_or(0));
            while let Some(p) = dom.get_node(cur).and_then(|x| x.parent) {
                cur = p;
            }
            cur.index().to_string()
        }
        _ => return Err((arg1, arg2)),
    })
}
