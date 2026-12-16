// dom_cmd 六族：document/query/tree/attr_state/mutate/create — split out of the god file (ratchet, #75).

use diting_dom::{DomTree, NodeData, NodeId, ShadowRootMode};

use super::dom::{parse_nid, DomCmd};
use super::node_order::{compare_node_order, node_child_index};
use super::referrer::resolve_referrer_policy_from;
use super::script_start::{mark_script_subtree_started, propagate_script_start_state};
use super::state::CeNodeState;
use super::JsState;

/// One attribute write's structured outcome — the shared return shape of the
/// legacy string command and the typed op (Phase 5 刀11). `ce` carries the
/// reaction record as plain fields rather than the legacy json positional
/// array; the string command re-packs it positionally for its own wire.
#[derive(Default)]
pub(crate) struct SetAttrWrite {
    pub nd: Option<Vec<String>>,
    pub ce: Option<CeAttrRecord>,
    pub sh: bool,
    pub mo: bool,
    pub sc: Option<Vec<i32>>,
    /// True when the element is connected (main document or connected shadow tree)
    /// and the attribute can affect CSS animations/transitions (`class`/`style`).
    pub conn: bool,
}

pub(crate) struct CeAttrRecord {
    pub nid: i32,
    pub local: String,
    pub old: Option<String>,
    pub new: Option<String>,
    pub ns: Option<String>,
}

/// The attribute-write pipeline both wires share: the mutation itself, the
/// id index, the CE reaction hit test, the MutationObserver record and the
/// named-registry delta, in the legacy order — the MO capture reads the same
/// pre-write value the CE reaction captured, and the named refresh runs
/// after the write landed.
pub(crate) fn set_attribute_impl(
    gs: &JsState,
    dom: &DomTree,
    node_id: NodeId,
    name: &str,
    value: &str,
    ns: Option<&str>,
) -> SetAttrWrite {
    let mut out = SetAttrWrite::default();
    // The write stamps exactly what changed (class tokens, id, attribute
    // name): the incremental matcher re-matches only the rules that read
    // those. A namespaced write stores the namespace on the attribute
    // itself — it is DOM state the tree owns (clones, serialization and
    // custom-element upgrade enumeration all read it back).
    let track_slots =
        ns.is_none() && (name == "slot" || name == "name") && dom.read_view().has_shadow_roots();
    let slot_roots = if track_slots {
        let mut r = vec![node_id];
        if let Some(p) = dom.with_node(node_id, |n| n.parent).flatten() {
            r.push(p);
        }
        r
    } else {
        Vec::new()
    };
    let slot_before = if track_slots {
        super::dom_scan::snapshot_affected_shadow_slots(dom, &slot_roots)
    } else {
        Vec::new()
    };
    let old = match ns {
        Some(ns) => dom.set_attribute_ns_noted(node_id, ns, name, value),
        None => dom.set_attribute_noted(node_id, name, value),
    };
    if track_slots {
        let sc = super::dom_scan::diff_shadow_slots(dom, slot_before, &slot_roots);
        if !sc.is_empty() {
            out.sc = Some(sc);
        }
    }
    if ns.is_none_or(str::is_empty) && name == "id" {
        dom.update_id_index(node_id, old.as_deref(), Some(value));
    }
    out.ce = ce_attr_reaction_impl(gs, dom, node_id, name, old.as_deref(), Some(value), ns);
    // MutationObserver: every setAttribute write is a record, value-changed
    // or not (the attribute write itself is the mutation). The old value is
    // the same capture the CE reaction above already paid for.
    let mo_ns = ns.filter(|s| !s.is_empty());
    let mo_local = if mo_ns.is_some() {
        name.split_once(':').map(|(_, l)| l).unwrap_or(name)
    } else {
        name
    };
    out.mo = super::mo::mo_emit_with_ns(
        gs,
        dom,
        "attributes",
        node_id,
        &[],
        &[],
        Some(mo_local),
        mo_ns,
        old.clone(),
        None,
        None,
    );
    // Named registry: id/name writes re-evaluate membership for connected
    // elements — the delta drives the JS getter layer.
    if name == "id" || name == "name" {
        let mut reg = gs.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        let nd = reg.refresh_attr(dom, node_id);
        if !nd.is_empty() {
            out.nd = Some(nd.touched);
        }
    }
    // Sheet-link reentry (HTML §the-link-element: "whenever an href is set,
    // changed… run these steps"): an href/rel write on a connected LINK
    // restarts its fetch — the connectivity and tag triage are tree facts,
    // so the flag is computed here rather than re-decided in JS.
    if (name == "href" || name == "rel") && super::dom_scan::shadow_conn(dom, node_id) {
        let is_link = dom
            .with_node(node_id, |n| {
                matches!(&n.data, diting_dom::NodeData::Element { name, .. } if name.local.as_str() == "link")
            })
            .unwrap_or(false);
        if is_link {
            out.sh = true;
        }
    }
    if name.eq_ignore_ascii_case("class") || name.eq_ignore_ascii_case("style") {
        out.conn = super::dom_scan::shadow_conn(dom, node_id);
    }
    out
}

/// The structured twin of ce_attr_reaction: same hit test, fields instead
/// of the positional json array.
fn ce_attr_reaction_impl(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    qname: &str,
    old: Option<&str>,
    new: Option<&str>,
    ns: Option<&str>,
) -> Option<CeAttrRecord> {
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
    hit.then(|| CeAttrRecord {
        nid: nid.raw() as i32,
        local: local.to_string(),
        old: old.map(str::to_string),
        new: new.map(str::to_string),
        ns: ns.map(str::to_string),
    })
}

/// Pre-mutation capture of a moved node's removal context for the
/// mutation-observer childList records: [old parent, prev sibling, next
/// sibling], siblings null at the ends. A move is a spec remove+insert
/// pair and Chrome emits the removal record at the old parent before the
/// insertion record — but the remove half happens inside the mutation op,
/// invisible to JS, so the data must be captured before it. None when the
/// node is parentless (a fresh insert, not a move).
/// `op_dom` family: document-level reads: ids, title/url/referrer, base url, doctype.
pub(crate) fn dom_cmd_document(
    gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        "document_node_id" => dom.document().raw().to_string(),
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
            // `may_have_base` is the O(1) negative: no <base> was ever
            // allocated, so skip the full-tree `base[href]` scan.
            let base = if dom.may_have_base() {
                dom.query_selector("base[href]")
                    .ok()
                    .flatten()
                    .and_then(|nid| {
                        dom.get_node(nid)
                            .and_then(|n| n.get_attribute("href").map(|v| v.to_string()))
                    })
            } else {
                None
            };
            let doc_url = gs.document.url();
            let folded = base.and_then(|href| {
                let doc = url::Url::parse(&doc_url).ok()?;
                let u = doc.join(&href).ok()?;
                gs.csp
                    .borrow()
                    .allows_base_uri(Some(&doc), &u)
                    .then(|| u.to_string())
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
                        return Ok(cid.raw().to_string());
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
                            "nodeId": cid.raw(),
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

/// `op_dom` family: node identity and tree/shadow navigation.
pub(crate) fn dom_cmd_tree(
    _gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        "next_in_subtree" => {
            let root = NodeId::new(arg1.parse::<u32>().unwrap_or(0));
            let current = NodeId::new(arg2.parse::<u32>().unwrap_or(0));
            dom.next_in_subtree(root, current)
                .map(|id| id.raw().to_string())
                .unwrap_or("-1".into())
        }
        "next_after_subtree" => {
            let root = NodeId::new(arg1.parse::<u32>().unwrap_or(0));
            let current = NodeId::new(arg2.parse::<u32>().unwrap_or(0));
            dom.next_after_subtree(root, current)
                .map(|id| id.raw().to_string())
                .unwrap_or("-1".into())
        }
        "prev_in_subtree" => {
            let root = NodeId::new(arg1.parse::<u32>().unwrap_or(0));
            let current = NodeId::new(arg2.parse::<u32>().unwrap_or(0));
            dom.prev_in_subtree(root, current)
                .map(|id| id.raw().to_string())
                .unwrap_or("-1".into())
        }
        // Root of the local tree scope: ordinary parents only, so a shadow
        // descendant resolves to its ShadowRoot (getRootNode default).
        "tree_scope_root" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.tree_scope_root(NodeId::new(nid))
                .map(|id| id.raw().to_string())
                .unwrap_or("-1".into())
        }
        // Topmost root after crossing ShadowRoot-to-host edges
        // (getRootNode({ composed: true })).
        "shadow_including_root" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.shadow_including_root(NodeId::new(nid))
                .map(|id| id.raw().to_string())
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
                    let flags = dom.shadow_root_flags(root);
                    format!(
                        "{}|{}|{}|{}|{}|{}",
                        root.raw(),
                        mode,
                        u8::from(flags.delegates_focus),
                        u8::from(flags.clonable),
                        u8::from(flags.serializable),
                        if flags.manual_slots {
                            "manual"
                        } else {
                            "named"
                        }
                    )
                }
                None => "-1".into(),
            }
        }
        "shadow_host_of" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.shadow_root_info(NodeId::new(nid))
                .map(|i| i.host.raw().to_string())
                .unwrap_or("-1".into())
        }
        "set_shadow_flags" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let mut parts = arg2.split('|');
            let flags = diting_dom::ShadowRootFlags {
                delegates_focus: parts.next() == Some("1"),
                clonable: parts.next() == Some("1"),
                serializable: parts.next() == Some("1"),
                manual_slots: parts.next() == Some("1"),
            };
            dom.set_shadow_root_flags(NodeId::new(nid), flags);
            "true".into()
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
                    (host.raw() as usize, root.raw() as usize, m)
                })
                .collect();
            hosts.sort();
            serde_json::to_string(&hosts).unwrap_or_else(|_| "[]".to_string())
        }
        "shadow_including_elements" => {
            let root = arg1
                .parse::<u32>()
                .ok()
                .map(NodeId::new)
                .unwrap_or_else(|| dom.document());
            let elems: Vec<u32> =
                super::dom_scan::shadow_including_elements_filtered(dom, root, &arg2)
                    .into_iter()
                    .map(|id| id.raw())
                    .collect();
            serde_json::to_string(&elems).unwrap_or_else(|_| "[]".to_string())
        }
        "assigned_slot" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.assigned_slot(NodeId::new(nid))
                .map(|id| id.raw().to_string())
                .unwrap_or("-1".into())
        }
        "assigned_slot_open" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.assigned_slot_open(NodeId::new(nid))
                .map(|id| id.raw().to_string())
                .unwrap_or("-1".into())
        }
        "assigned_nodes" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            match dom.assigned_nodes(NodeId::new(nid)) {
                Some(ids) => {
                    serde_json::to_string(&ids.iter().map(|id| id.raw()).collect::<Vec<_>>())
                        .unwrap_or("[]".into())
                }
                None => "null".into(),
            }
        }
        "assign_manual_slot" => {
            let slot_nid = arg1.parse::<u32>().unwrap_or(0);
            let nodes: Vec<NodeId> = arg2
                .split(',')
                .filter_map(|p| p.trim().parse::<u32>().ok())
                .map(NodeId::new)
                .collect();
            let changed = dom.assign_manual_slot(NodeId::new(slot_nid), &nodes);
            serde_json::to_string(&changed.into_iter().map(|id| id.raw()).collect::<Vec<_>>())
                .unwrap_or("[]".into())
        }
        "slots_of_host" => {
            let host_nid = arg1.parse::<u32>().unwrap_or(0);
            let rows: Vec<(u32, Vec<u32>)> = dom
                .shadow_root(NodeId::new(host_nid))
                .map(|sr| {
                    dom.slots_in_shadow_root(sr)
                        .into_iter()
                        .map(|s| {
                            let assigned = dom
                                .assigned_nodes(s)
                                .unwrap_or_default()
                                .into_iter()
                                .map(|id| id.raw())
                                .collect();
                            (s.raw(), assigned)
                        })
                        .collect()
                })
                .unwrap_or_default();
            serde_json::to_string(&rows).unwrap_or("[]".into())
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
    _gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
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
                    .map(
                        |a| match a.name.prefix.as_deref().filter(|p| !p.is_empty()) {
                            Some(prefix) => {
                                format!("{}:{}", prefix, a.name.local.as_str())
                            }
                            None => a.name.local.as_str().to_string(),
                        },
                    )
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
        "has_attributes" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let has = dom
                .with_node(NodeId::new(nid), |n| {
                    n.attrs().is_some_and(|a| !a.is_empty())
                })
                .unwrap_or(false);
            if has { "1" } else { "0" }.to_string()
        }
        "attributes_info" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let rows: Vec<_> = dom
                .get_node(NodeId::new(nid))
                .and_then(|n| {
                    n.attrs().map(|a| {
                        a.iter()
                            .map(|x| {
                                let ns_s = x.name.ns.as_str();
                                let ns_opt = (!ns_s.is_empty()).then(|| ns_s.to_string());
                                let pfx = x
                                    .name
                                    .prefix
                                    .as_deref()
                                    .filter(|p| !p.is_empty())
                                    .map(|p| p.to_string());
                                let local = x.name.local.as_str().to_string();
                                let qname = match &pfx {
                                    Some(p) => format!("{p}:{local}"),
                                    None => local.clone(),
                                };
                                (ns_opt, pfx, local, qname, x.value.clone())
                            })
                            .collect()
                    })
                })
                .unwrap_or_default();
            serde_json::to_string(&rows).unwrap_or("[]".into())
        }
        "attribute_names" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let names: Vec<String> = dom
                .get_node(NodeId::new(nid))
                .map(|n| {
                    n.attrs()
                        .map(|a| {
                            a.iter()
                                .map(
                                    |x| match x.name.prefix.as_deref().filter(|p| !p.is_empty()) {
                                        // A namespaced attribute enumerates under
                                        // its qualified name (prefix:local); a
                                        // plain one carries the full name in local
                                        // already.
                                        Some(prefix) => {
                                            format!("{}:{}", prefix, x.name.local.as_str())
                                        }
                                        None => x.name.local.as_str().to_string(),
                                    },
                                )
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            serde_json::to_string(&names).unwrap_or("[]".into())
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
        "get_html" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            let (ser_s, roots_s) = arg2.split_once('|').unwrap_or((&arg2, ""));
            let serializable = ser_s == "1";
            let explicit: Vec<NodeId> = roots_s
                .split(',')
                .filter_map(|p| p.trim().parse::<u32>().ok())
                .map(NodeId::new)
                .collect();
            serde_json::to_string(&dom.get_html(NodeId::new(nid), serializable, &explicit))
                .unwrap_or("\"\"".into())
        }
        "outer_html" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            serde_json::to_string(&dom.outer_html(NodeId::new(nid))).unwrap_or("\"\"".into())
        }
        // Insertion with the bookkeeping scan folded into the same crossing:
        // one preorder walk in Rust categorizes everything the JS insertion
        // pipeline used to pay a scoped querySelectorAll per family for
        // (scripts/links/styles/iframes/named bearers), plus the
        // shadow-including connectivity verdict the sub-preps re-walked the
        // parent chain per call for. Leaf subtrees scan in nanoseconds, so
        // the element_children probe gates the JS side used to need are
        // unnecessary here — the walk itself is the fast path.
        // Removal mirror of the insertion scan: everything the JS removal
        // pipeline walked the subtree for, in the same crossing as the
        // detach. `e` is every element nid (preorder) — custom-element
        // disconnect and the animation/transition cancels iterate lists,
        // not tree edges; `n` carries named bearers WITH their raw attr
        // values so the untrack side computes exact registry names without
        // a single getAttribute round-trip. The subtree's internal edges
        // survive detachment, so scanning after the remove sees the same
        // shape the legacy pre-removal walk did.
        "set_inner_html" | "set_html_unsafe" | "set_contextual_fragment" => {
            let allow_dsd = cmd == "set_html_unsafe";
            let is_contextual = cmd == "set_contextual_fragment";
            let (target_s, ctx_s) = if is_contextual {
                arg1.split_once(':')
                    .map_or((arg1.as_str(), None), |(t, c)| (t, Some(c)))
            } else {
                (arg1.as_str(), None)
            };
            let target = match parse_nid(target_s) {
                Some(id) => id,
                None => return Ok("false".into()),
            };
            let children = dom.children(target);
            let mut nd = {
                let mut reg = gs.named_reg.borrow_mut();
                reg.ensure_primed(dom);
                let mut d = super::named_reg::NamedDelta::default();
                for child in &children {
                    d.merge(reg.unregister_subtree(dom, *child));
                }
                d
            };
            let slot_before = super::dom_scan::snapshot_affected_shadow_slots(dom, &[target]);
            for child in children {
                dom.detach(child);
            }
            invalidate_style_elem_cssom(gs, dom, target);
            let is_html_elem = !is_contextual
                && dom
                    .with_node(target, |node| match &node.data {
                        NodeData::Element { name, .. } => {
                            name.local.as_str().eq_ignore_ascii_case("html")
                                && &*name.ns == "http://www.w3.org/1999/xhtml"
                        }
                        _ => false,
                    })
                    .unwrap_or(false);
            if !arg2.is_empty() || is_html_elem {
                let fragment = if is_contextual {
                    let ctx_name = ctx_s.and_then(parse_nid).and_then(|cid| {
                        dom.with_node(cid, |node| match &node.data {
                            NodeData::Element { name, .. }
                                if !name.local.as_str().eq_ignore_ascii_case("html") =>
                            {
                                Some(name.clone())
                            }
                            _ => None,
                        })
                        .flatten()
                    });
                    match ctx_name {
                        Some(name) => {
                            diting_dom::parse_fragment_without_dsd_with_context(&arg2, name)
                        }
                        None => diting_dom::parse_fragment_without_dsd(&arg2),
                    }
                } else {
                    let target_context = dom.with_node(target, |node| match &node.data {
                        NodeData::Element { name, .. } => Some(Ok(name.clone())),
                        NodeData::DocumentFragment => Some(Err(())),
                        _ => None,
                    });
                    match (target_context.flatten(), allow_dsd) {
                        (Some(Ok(name)), true) => {
                            diting_dom::parse_fragment_with_context(&arg2, name)
                        }
                        (Some(Ok(name)), false) => {
                            diting_dom::parse_fragment_without_dsd_with_context(&arg2, name)
                        }
                        (Some(Err(())), true) => diting_dom::parse_template_fragment(&arg2),
                        (Some(Err(())), false) => {
                            diting_dom::parse_template_fragment_without_dsd(&arg2)
                        }
                        (None, true) => diting_dom::parse_fragment(&arg2),
                        (None, false) => diting_dom::parse_fragment_without_dsd(&arg2),
                    }
                };
                let import_root = fragment.fragment_root();
                dom.import_children_from(target, &fragment, import_root);
                if !allow_dsd && !is_contextual {
                    // innerHTML-created scripts are inert per spec — mark them
                    // started so a later move/clone never executes them.
                    // Range.createContextualFragment explicitly unsets "already
                    // started" per DOM Parsing §createContextualFragment step 5.
                    for child in dom.children(target) {
                        mark_script_subtree_started(gs, child);
                    }
                }
            }
            {
                let mut reg = gs.named_reg.borrow_mut();
                for child in dom.children(target) {
                    nd.merge(reg.register_subtree(dom, child));
                }
            }
            let sc = super::dom_scan::diff_shadow_slots(dom, slot_before, &[target]);
            if nd.is_empty() && sc.is_empty() {
                "true".into()
            } else {
                serde_json::to_string(&serde_json::json!({
                    "nd": nd.touched,
                    "sc": sc,
                }))
                .unwrap_or_else(|_| "true".into())
            }
        }
        "parse_detached_html" | "parse_detached_html_unsafe" => {
            let target = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            let allow_dsd = cmd == "parse_detached_html_unsafe";
            for child in dom.children(target) {
                dom.detach(child);
            }
            let parsed = diting_dom::parse_html_with_options(&arg2, false, allow_dsd);
            let mut doctype_info: Option<[String; 3]> = None;
            let mut parsed_html: Option<NodeId> = None;
            for child in parsed.children(parsed.document()) {
                parsed.with_node(child, |n| match &n.data {
                    NodeData::Doctype {
                        name,
                        public_id,
                        system_id,
                    } if doctype_info.is_none() => {
                        doctype_info = Some([name.clone(), public_id.clone(), system_id.clone()]);
                    }
                    NodeData::Element { name, .. }
                        if parsed_html.is_none()
                            && name.local.as_str().eq_ignore_ascii_case("html") =>
                    {
                        parsed_html = Some(child);
                    }
                    _ => {}
                });
            }
            if let Some(src_html) = parsed_html {
                let src_attrs = parsed
                    .with_node(src_html, |n| match &n.data {
                        NodeData::Element { attrs, .. } => attrs.clone(),
                        _ => Vec::new(),
                    })
                    .unwrap_or_default();
                dom.with_node_mut(target, |n| {
                    if let NodeData::Element { attrs, .. } = &mut n.data {
                        *attrs = src_attrs;
                    }
                });
                dom.import_children_from(target, &parsed, src_html);
                mark_script_subtree_started(gs, target);
            }
            serde_json::to_string(&serde_json::json!({
                "dt": doctype_info,
                "quirks": parsed.is_quirks(),
            }))
            .unwrap_or("null".into())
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
                        placement.parent.map_or(0, |id| id.raw() as i32),
                        placement.node.raw() as i32,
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
        _ => return Err((arg1, arg2)),
    })
}

/// Attribute removal pipeline shared by the legacy string command and the
/// typed op (Phase 5 刀13): presence capture doubles as the MO emission
/// gate (Chrome fires nothing when removing an absent attribute), the CE
/// reaction hit test reads the same capture, and id/name removal re-keys
/// the named registries. `has_ns` distinguishes removeAttribute (qualified
/// name, ns-agnostic) from removeAttributeNS ((namespace, localName) pair)
/// exactly as the legacy wire's second-field presence did.
pub(crate) fn remove_attribute_impl(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    name: &str,
    has_ns: bool,
    ns: Option<&str>,
) -> SetAttrWrite {
    let old = dom.get_node(nid).and_then(|n| {
        if has_ns {
            n.get_attribute_ns(ns.unwrap_or(""), name)
                .map(|s| s.to_string())
        } else {
            n.get_attribute(name).map(|s| s.to_string())
        }
    });
    let track_slots =
        !has_ns && (name == "slot" || name == "name") && dom.read_view().has_shadow_roots();
    let slot_roots = if track_slots {
        let mut r = vec![nid];
        if let Some(p) = dom.with_node(nid, |n| n.parent).flatten() {
            r.push(p);
        }
        r
    } else {
        Vec::new()
    };
    let slot_before = if track_slots {
        super::dom_scan::snapshot_affected_shadow_slots(dom, &slot_roots)
    } else {
        Vec::new()
    };
    let mut removed_plain_id = false;
    dom.with_node_mut(nid, |n| {
        if let NodeData::Element { attrs, .. } = &mut n.data {
            if has_ns {
                let want_ns = ns.unwrap_or("");
                if let Some(pos) = attrs
                    .iter()
                    .position(|a| a.name.local.as_str() == name && a.name.ns.as_str() == want_ns)
                {
                    if want_ns.is_empty() && name == "id" {
                        removed_plain_id = true;
                    }
                    attrs.remove(pos);
                }
            } else if let Some(pos) = attrs.iter().position(|a| a.qualified_name_eq(name)) {
                if attrs[pos].name.ns.is_empty() && attrs[pos].name.local.as_str() == "id" {
                    removed_plain_id = true;
                }
                attrs.remove(pos);
            }
        }
    });
    if removed_plain_id {
        dom.update_id_index(nid, old.as_deref(), None);
    }
    let sc_out = if track_slots {
        let sc = super::dom_scan::diff_shadow_slots(dom, slot_before, &slot_roots);
        (!sc.is_empty()).then_some(sc)
    } else {
        None
    };
    // `Some("")` stands in for a present attribute whose value the
    // qualified-name read missed (namespaced): presence changed.
    dom.note_attr_change(nid, name, Some(old.as_deref().unwrap_or("")), None);
    let ce = old
        .is_some()
        .then(|| ce_attr_reaction_impl(gs, dom, nid, name, old.as_deref(), None, ns))
        .flatten();
    // Chrome fires nothing when removing an absent attribute — the presence
    // capture doubles as the emission gate.
    let mo_ns = if has_ns {
        ns.filter(|s| !s.is_empty())
    } else {
        None
    };
    let mo = old.is_some()
        && super::mo::mo_emit_with_ns(
            gs,
            dom,
            "attributes",
            nid,
            &[],
            &[],
            Some(name),
            mo_ns,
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
    let conn = (name.eq_ignore_ascii_case("class") || name.eq_ignore_ascii_case("style"))
        && super::dom_scan::shadow_conn(dom, nid);
    SetAttrWrite {
        nd: nd_out,
        ce,
        sh: false,
        mo,
        sc: sc_out,
        conn,
    }
}

/// characterData write pipeline shared by the legacy string command and the
/// typed op: capture the pre-write contents only when an observer watches
/// (the capture is the record's oldValue), mutate, note the :empty-relevant
/// text change, emit. Returns the MO arm flag — the whole payload.
/// Drop any CSSOM `\0style:{nid}` override and layout cache when a `<style>`
/// element's DOM children or characterData mutate after `sheet.insertRule`.
pub(super) fn invalidate_style_elem_cssom(gs: &JsState, dom: &DomTree, elem_nid: NodeId) {
    let is_style = dom
        .with_node(elem_nid, |n| {
            n.as_element()
                .is_some_and(|e| str::eq_ignore_ascii_case(&e.local, "style"))
        })
        .unwrap_or(false);
    if is_style {
        gs.ext_sheets
            .borrow_mut()
            .remove(&format!("\u{0}style:{}", elem_nid.raw()));
        #[cfg(feature = "screenshot")]
        {
            gs.drop_layout();
        }
    }
}

pub(crate) fn set_text_content_impl(gs: &JsState, dom: &DomTree, nid: NodeId, text: &str) -> bool {
    let watching = super::dom_cmds_scan::mo_watching(gs);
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
            *contents = text.to_string();
        }
        NodeData::Comment { contents } => {
            *contents = text.to_string();
        }
        NodeData::ProcessingInstruction { data, .. } => {
            *data = text.to_string();
        }
        _ => {}
    });
    // Text data feeds :empty on the parent; mutating text inside <style>
    // invalidates any stale CSSOM rule override and cached layout.
    dom.note_text_change(nid);
    if let Some(parent) = dom.with_node(nid, |n| n.parent).flatten() {
        invalidate_style_elem_cssom(gs, dom, parent);
    }
    watching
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
        )
}

/// Fast single-op path for `Element.textContent = "..."` when no
/// MutationObserver is watching, no shadow roots exist, the element is not
/// `<style>`/`<script>`, and all existing children (if any) are plain `Text`
/// nodes. Replaces three bridge crossings + temporary V8 arrays with one op;
/// returns `false` so callers fall back to the full DOM removal/insert path
/// for any complex case.
pub(crate) fn set_element_text_fast_impl(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    text: &str,
) -> bool {
    if super::dom_cmds_scan::mo_watching(gs) || dom.read_view().has_shadow_roots() {
        return false;
    }
    let is_simple_elem = dom
        .with_node(nid, |n| match &n.data {
            NodeData::Element { name, .. } => {
                let local = name.local.as_str();
                local != "style" && local != "script"
            }
            _ => false,
        })
        .unwrap_or(false);
    if !is_simple_elem {
        return false;
    }
    let old_children = dom.children(nid);
    for &cid in &old_children {
        let is_text = dom
            .with_node(cid, |n| matches!(n.data, NodeData::Text { .. }))
            .unwrap_or(false);
        if !is_text {
            return false;
        }
    }
    for cid in old_children {
        dom.detach(cid);
    }
    if !text.is_empty() {
        let tn = dom.new_node(NodeData::Text {
            contents: text.to_string(),
        });
        dom.append_child(nid, tn);
    }
    #[cfg(feature = "screenshot")]
    {
        if dom.is_connected(nid) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
    }
    true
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
        "create_document_fragment" => dom.new_node(NodeData::DocumentFragment).raw().to_string(),
        // DOMParser/createHTMLDocument synthesize real documents — their
        // elements ARE connected in spec terms (the shadow-including root
        // is a Document), unlike fragments. The CE adopt-document
        // semantics keyed off this distinction.
        "create_document" => dom.new_node(NodeData::Document).raw().to_string(),
        "clone_node" => {
            let nid = match arg1.parse::<u32>() {
                Ok(n) => n,
                Err(_) => return Ok("-1".into()),
            };
            let source = NodeId::new(nid);
            match dom.clone_node(source, arg2 == "true") {
                Some(cloned) => {
                    propagate_script_start_state(dom, source, cloned, &gs.already_started_scripts);
                    cloned.raw().to_string()
                }
                None => "-1".into(),
            }
        }
        "template_contents" => {
            let nid = arg1.parse::<u32>().unwrap_or(0);
            dom.template_contents(NodeId::new(nid))
                .map(|id| id.raw().to_string())
                .unwrap_or("-1".into())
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
            let nids: Vec<i32> = matches.iter().map(|(n, _)| n.raw() as i32).collect();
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
                "w": reg.all_window_names(dom),
                "d": reg.all_document_names(dom),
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
                dom.set_custom_element_defined(nid, up);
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
        "ce_state_add" => {
            if let Some(nid) = parse_nid(&arg1) {
                dom.add_custom_state(nid, arg2);
            }
            "true".into()
        }
        "ce_state_del" => {
            if let Some(nid) = parse_nid(&arg1) {
                dom.delete_custom_state(nid, &arg2);
            }
            "true".into()
        }
        "ce_state_clear" => {
            if let Some(nid) = parse_nid(&arg1) {
                dom.clear_custom_states(nid);
            }
            "true".into()
        }
        "ce_face_mark" => {
            if let Some(nid) = parse_nid(&arg1) {
                dom.set_form_associated(nid, arg2 == "1");
            }
            "true".into()
        }
        "ce_validity_mark" => {
            if let Some(nid) = parse_nid(&arg1) {
                dom.set_custom_invalid(nid, arg2 == "1");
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
            cur.raw().to_string()
        }
        "script_ctx_push" => {
            crate::module_loader::script_ctx_push(&gs.import_map, &arg1, &arg2);
            String::new()
        }
        "script_ctx_pop" => {
            crate::module_loader::script_ctx_pop(&gs.import_map);
            String::new()
        }
        "script_ctx_reg" => {
            let (base, nonce) = arg2.split_once('\0').unwrap_or((&arg2, ""));
            crate::module_loader::script_ctx_reg(&gs.import_map, &arg1, base, nonce);
            String::new()
        }
        "script_ctx_sync_doc_base" => {
            crate::module_loader::script_ctx_set_doc_base(&gs.import_map, &arg1);
            String::new()
        }
        _ => return Err((arg1, arg2)),
    })
}
