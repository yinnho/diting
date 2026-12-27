//! Direct Rust-to-Rust `diting_dom::DomTree` access for `diting_webidl`.
//!
//! Because `diting_webidl` sits ABOVE `diting_dom`, pure DOM tree reads,
//! traversals, node allocations, selector queries, shadow/subtree queries, and
//! HTML serialization call `diting_dom::DomTree` directly via a single TLS
//! borrow (`ACTIVE_WEBIDL_REALM`) — ZERO `&dyn LayoutStyleHost` vtable dispatch and
//! ZERO `SharedState` (`RefCell<JsState>`) borrow!

mod collections;
mod state;
pub(crate) use collections::is_html_all_named_tag;

use std::sync::OnceLock;

use diting_dom::diting_html5ever::{self, LocalName, Namespace, QualName};
use diting_dom::tree::Node;
use diting_dom::{DomTree, NodeData, NodeId, ShadowRootMode};

use crate::layout_host::{DomAttrRow, DomShadowRootMeta, DomWrapMeta};

/// Zero-cost reference wrapper around [`DomTree`] exposing inherent direct DOM
/// methods so callers need no extra trait import and pay zero vtable dispatch.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(crate) struct DirectDom<'a>(pub(crate) &'a DomTree);

impl<'a> DirectDom<'a> {
    #[inline]
    fn with_node_or<R>(self, nid: i32, default: R, f: impl FnOnce(&Node) -> R) -> R {
        if nid < 0 {
            return default;
        }
        self.0
            .with_node(NodeId::new(nid as u32), f)
            .unwrap_or(default)
    }

    #[inline]
    fn node_edge(self, nid: i32, f: impl FnOnce(&Node) -> Option<NodeId>) -> i32 {
        self.with_node_or(nid, -1, |n| f(n).map_or(-1, |id| id.raw() as i32))
    }

    #[inline]
    fn query_root(self, nid: i32) -> NodeId {
        if nid < 0 {
            self.0.document()
        } else {
            NodeId::new(nid as u32)
        }
    }

    #[inline]
    pub(crate) fn node_type(self, nid: i32) -> i32 {
        self.with_node_or(nid, 0, |n| match &n.data {
            NodeData::Document => 9,
            NodeData::DocumentFragment => 11,
            NodeData::Element { .. } => 1,
            NodeData::Text { .. } => 3,
            NodeData::Comment { .. } => 8,
            NodeData::Doctype { .. } => 10,
            NodeData::ProcessingInstruction { .. } => 7,
        })
    }

    #[inline]
    pub(crate) fn parent_node(self, nid: i32) -> i32 {
        self.node_edge(nid, |n| n.parent)
    }

    #[inline]
    pub(crate) fn first_child(self, nid: i32) -> i32 {
        self.node_edge(nid, |n| n.first_child)
    }

    #[inline]
    pub(crate) fn last_child(self, nid: i32) -> i32 {
        self.node_edge(nid, |n| n.last_child)
    }

    #[inline]
    pub(crate) fn next_sibling(self, nid: i32) -> i32 {
        self.node_edge(nid, |n| n.next_sibling)
    }

    #[inline]
    pub(crate) fn prev_sibling(self, nid: i32) -> i32 {
        self.node_edge(nid, |n| n.prev_sibling)
    }

    #[inline]
    pub(crate) fn is_connected(self, nid: i32) -> bool {
        if nid < 0 {
            return false;
        }
        self.0.is_connected(NodeId::new(nid as u32))
    }

    #[inline]
    pub(crate) fn set_subdoc_root(self, nid: i32, active: bool) {
        if nid >= 0 {
            self.0.set_subdoc_root(NodeId::new(nid as u32), active);
        }
    }

    #[inline]
    pub(crate) fn is_detached_weak_candidate(self, nid: i32) -> bool {
        if nid < 0 {
            return false;
        }
        let id = NodeId::new(nid as u32);
        if self.0.is_connected(id)
            || (self.0.read_view().has_template_hosts()
                && self
                    .0
                    .is_host_including_inclusive_ancestor(id, self.0.document()))
        {
            return false;
        }
        !self
            .0
            .with_node(id, |n| {
                matches!(n.data, NodeData::Document)
                    || n.as_element()
                        .and_then(|e| e.local.as_str().rsplit(':').next())
                        .is_some_and(|l| l.eq_ignore_ascii_case("script"))
            })
            .unwrap_or(false)
    }

    #[inline]
    pub(crate) fn shadow_root_nid(self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        self.0
            .shadow_root(NodeId::new(nid as u32))
            .map(|r| r.raw() as i32)
            .unwrap_or(-1)
    }

    #[inline]
    pub(crate) fn shadow_host_nid(self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        self.0
            .shadow_host(NodeId::new(nid as u32))
            .map(|h| h.raw() as i32)
            .unwrap_or(-1)
    }

    #[inline]
    pub(crate) fn child_count(self, nid: i32) -> i32 {
        self.with_node_or(nid, 0, |n| n.child_count as i32)
    }

    pub(crate) fn child_nids(self, nid: i32) -> Vec<i32> {
        if nid < 0 {
            return Vec::new();
        }
        let id = NodeId::new(nid as u32);
        let view = self.0.read_view();
        let cap = view.node_slot_count();
        let mut out = Vec::new();
        let mut cur = view.get(id).and_then(|n| n.first_child);
        while let Some(cid) = cur {
            out.push(cid.raw() as i32);
            if out.len() > cap {
                break;
            }
            cur = view.get(cid).and_then(|n| n.next_sibling);
        }
        out
    }

    #[inline]
    pub(crate) fn dom_mutation_epoch(self) -> u64 {
        self.0.mutation_epoch()
    }

    pub(crate) fn probe_pre_insert(self, parent: i32, node: i32) -> Option<(bool, u8)> {
        if parent < 0 || node < 0 {
            return None;
        }
        let p = NodeId::new(parent as u32);
        let n = NodeId::new(node as u32);
        let view = self.0.read_view();
        view.get(p)?;
        let n_node = view.get(n)?;
        let node_type = match &n_node.data {
            NodeData::Element { .. } => 1u8,
            NodeData::Text { .. } => 3,
            NodeData::ProcessingInstruction { .. } => 7,
            NodeData::Comment { .. } => 8,
            NodeData::Document => 9,
            NodeData::Doctype { .. } => 10,
            NodeData::DocumentFragment => 11,
        };
        let is_ancestor = if p == n {
            true
        } else if !view.has_shadow_roots() && !view.has_template_hosts() {
            let cap = view.node_slot_count();
            let mut cur = view.get(p).and_then(|pn| pn.parent);
            let mut steps = 0usize;
            let mut found = false;
            while let Some(id) = cur {
                if id == n {
                    found = true;
                    break;
                }
                steps += 1;
                if steps > cap {
                    break;
                }
                cur = view.get(id).and_then(|x| x.parent);
            }
            found
        } else {
            drop(view);
            self.0.is_host_including_inclusive_ancestor(p, n)
        };
        Some((is_ancestor, node_type))
    }

    pub(crate) fn raw_tag_name(self, nid: i32) -> String {
        self.with_node_or(nid, String::new(), |n| {
            n.as_element()
                .map(|name| name.local.as_str().to_string())
                .unwrap_or_default()
        })
    }

    pub(crate) fn node_name(self, nid: i32) -> String {
        self.with_node_or(nid, String::new(), |n| match &n.data {
            NodeData::Document => "#document".to_string(),
            NodeData::DocumentFragment => "#document-fragment".to_string(),
            NodeData::Element { name, .. } => {
                let qn = match name.prefix.as_deref().filter(|p| !p.is_empty()) {
                    Some(p) => format!("{p}:{}", name.local),
                    None => name.local.as_str().to_string(),
                };
                if name.ns == diting_html5ever::ns!(html) {
                    qn.to_ascii_uppercase()
                } else {
                    qn
                }
            }
            NodeData::Text { .. } => "#text".to_string(),
            NodeData::Comment { .. } => "#comment".to_string(),
            NodeData::Doctype { name, .. } => name.clone(),
            NodeData::ProcessingInstruction { target, .. } => target.clone(),
        })
    }

    pub(crate) fn elem_prefix(self, nid: i32) -> Option<String> {
        self.with_node_or(nid, None, |n| {
            let name = n.as_element()?;
            if let Some(p) = name.prefix.as_deref().filter(|p| !p.is_empty()) {
                return Some(p.to_string());
            }
            name.local
                .as_str()
                .split_once(':')
                .filter(|(p, l)| !p.is_empty() && !l.is_empty())
                .map(|(p, _)| p.to_string())
        })
    }

    pub(crate) fn namespace_uri(self, nid: i32) -> Option<String> {
        self.with_node_or(nid, None, |n| {
            n.as_element().map(|name| name.ns.as_str().to_string())
        })
    }

    pub(crate) fn tag_name_for_doc(self, nid: i32, doc_is_html: bool) -> String {
        self.with_node_or(nid, String::new(), |n| {
            let Some(name) = n.as_element() else {
                return String::new();
            };
            let qn = match name.prefix.as_deref().filter(|p| !p.is_empty()) {
                Some(p) => format!("{p}:{}", name.local),
                None => name.local.as_str().to_string(),
            };
            if doc_is_html && name.ns == diting_html5ever::ns!(html) {
                qn.to_ascii_uppercase()
            } else {
                qn
            }
        })
    }

    pub(crate) fn wrap_meta(self, nid: i32) -> DomWrapMeta {
        self.with_node_or(nid, DomWrapMeta::default(), |n| match &n.data {
            NodeData::Element { name, .. } => {
                let raw_tag = match name.prefix.as_deref().filter(|p| !p.is_empty()) {
                    Some(p) => format!("{p}:{}", name.local),
                    None => name.local.as_str().to_string(),
                };
                DomWrapMeta {
                    node_type: 1,
                    is_html_ns: name.ns == diting_html5ever::ns!(html),
                    is_svg_ns: name.ns == diting_html5ever::ns!(svg),
                    is_mathml_ns: name.ns == diting_html5ever::ns!(mathml),
                    raw_tag,
                }
            }
            NodeData::Text { .. } => DomWrapMeta {
                node_type: 3,
                ..DomWrapMeta::default()
            },
            NodeData::Comment { .. } => DomWrapMeta {
                node_type: 8,
                ..DomWrapMeta::default()
            },
            NodeData::Document => DomWrapMeta {
                node_type: 9,
                ..DomWrapMeta::default()
            },
            NodeData::DocumentFragment => DomWrapMeta {
                node_type: 11,
                ..DomWrapMeta::default()
            },
            NodeData::Doctype { .. } => DomWrapMeta {
                node_type: 10,
                ..DomWrapMeta::default()
            },
            NodeData::ProcessingInstruction { .. } => DomWrapMeta {
                node_type: 7,
                ..DomWrapMeta::default()
            },
        })
    }

    #[inline]
    pub(crate) fn get_attribute(self, nid: i32, name: &str) -> Option<String> {
        self.with_node_or(nid, None, |n| n.get_attribute(name).map(str::to_string))
    }

    #[inline]
    pub(crate) fn get_attribute_ns(self, nid: i32, ns: &str, local: &str) -> Option<String> {
        self.with_node_or(nid, None, |n| {
            n.get_attribute_ns(ns, local).map(str::to_string)
        })
    }

    #[inline]
    pub(crate) fn has_attribute(self, nid: i32, name: &str) -> bool {
        self.with_node_or(nid, false, |n| n.get_attribute(name).is_some())
    }

    #[inline]
    pub(crate) fn has_attribute_ns(self, nid: i32, ns: &str, local: &str) -> bool {
        self.with_node_or(nid, false, |n| n.get_attribute_ns(ns, local).is_some())
    }

    pub(crate) fn attributes_info(self, nid: i32) -> Vec<DomAttrRow> {
        self.with_node_or(nid, Vec::new(), |n| {
            n.attrs()
                .map(|a| {
                    a.iter()
                        .map(|x| {
                            build_attr_row(
                                x.name.ns.as_str(),
                                x.name.prefix.as_deref(),
                                x.name.local.as_str(),
                                &x.value,
                            )
                        })
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    #[inline]
    pub(crate) fn attribute_count(self, nid: i32) -> usize {
        self.with_node_or(nid, 0, |n| n.attrs().map_or(0, |a| a.len()))
    }

    pub(crate) fn attribute_at(self, nid: i32, idx: usize) -> Option<DomAttrRow> {
        self.with_node_or(nid, None, |n| {
            n.attrs().and_then(|a| a.get(idx)).map(|x| {
                build_attr_row(
                    x.name.ns.as_str(),
                    x.name.prefix.as_deref(),
                    x.name.local.as_str(),
                    &x.value,
                )
            })
        })
    }

    pub(crate) fn attribute_by_qname(self, nid: i32, qname: &str) -> Option<DomAttrRow> {
        self.with_node_or(nid, None, |n| {
            n.attrs().and_then(|a| {
                a.iter().find_map(|x| {
                    let matches = match x.name.prefix.as_deref().filter(|p| !p.is_empty()) {
                        Some(p) => {
                            qname.len() == p.len() + 1 + x.name.local.len()
                                && qname.starts_with(p)
                                && qname.as_bytes()[p.len()] == b':'
                                && qname[p.len() + 1..] == *x.name.local
                        }
                        None => qname == &*x.name.local,
                    };
                    matches.then(|| {
                        build_attr_row(
                            x.name.ns.as_str(),
                            x.name.prefix.as_deref(),
                            x.name.local.as_str(),
                            &x.value,
                        )
                    })
                })
            })
        })
    }

    pub(crate) fn attribute_names(self, nid: i32) -> Vec<String> {
        self.with_node_or(nid, Vec::new(), |n| {
            n.attrs()
                .map(|a| {
                    a.iter()
                        .map(
                            |x| match x.name.prefix.as_deref().filter(|p| !p.is_empty()) {
                                Some(prefix) => format!("{prefix}:{}", x.name.local.as_str()),
                                None => x.name.local.as_str().to_string(),
                            },
                        )
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    #[inline]
    pub(crate) fn text_content(self, nid: i32) -> String {
        if nid < 0 {
            return String::new();
        }
        self.0.text_content(NodeId::new(nid as u32))
    }

    #[inline]
    pub(crate) fn get_element_by_id(self, id: &str) -> i32 {
        self.0.get_element_by_id(id).map_or(-1, |n| n.raw() as i32)
    }

    #[inline]
    pub(crate) fn document_is_quirks(self) -> bool {
        self.0.is_quirks()
    }

    #[inline]
    pub(crate) fn has_inline_style(self) -> bool {
        self.0.has_inline_style()
    }

    #[inline]
    pub(crate) fn create_known_html_element(self, tag_id: u8) -> i32 {
        if tag_id == 0 || usize::from(tag_id) > 111 {
            return -1;
        }
        let table = KNOWN_HTML_LOCAL_NAMES.get_or_init(|| {
            std::array::from_fn(|i| {
                let lower = crate::dom_wrapper::html_tag_pair((i + 1) as u8)
                    .map(|(lo, _)| lo)
                    .unwrap_or("");
                LocalName::from(lower)
            })
        });
        let local = table[(tag_id - 1) as usize].clone();
        let is_base = local.as_str() == "base";
        self.0.new_plain_html_element(local, is_base).raw() as i32
    }

    pub(crate) fn create_element(self, name: &str, ns: &str) -> i32 {
        self.create_element_qname(None, name, ns)
    }

    pub(crate) fn create_element_qname(self, prefix: Option<&str>, local: &str, ns: &str) -> i32 {
        let ns = if ns == "http://www.w3.org/1999/xhtml" {
            diting_html5ever::ns!(html)
        } else {
            Namespace::from(ns)
        };
        self.0
            .new_node(NodeData::Element {
                name: QualName::new(
                    prefix.map(diting_html5ever::Prefix::from),
                    ns,
                    LocalName::from(local),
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

    #[inline]
    pub(crate) fn create_text_node(self, data: &str) -> i32 {
        self.0
            .new_node(NodeData::Text {
                contents: data.to_string(),
            })
            .raw() as i32
    }

    #[inline]
    pub(crate) fn create_cdata_section(self, data: &str) -> i32 {
        let id = self.0.new_node(NodeData::Text {
            contents: data.to_string(),
        });
        self.0.mark_cdata(id);
        id.raw() as i32
    }

    #[inline]
    pub(crate) fn is_cdata(self, nid: i32) -> bool {
        nid >= 0 && self.0.is_cdata(NodeId::new(nid as u32))
    }

    #[inline]
    pub(crate) fn is_main_document(self, nid: i32) -> bool {
        nid >= 0 && NodeId::new(nid as u32) == self.0.document()
    }

    #[inline]
    pub(crate) fn serialize_xml(self, nid: i32) -> Option<String> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        self.0.get_node(id)?;
        Some(self.0.serialize_xml(id))
    }

    #[inline]
    pub(crate) fn create_comment_node(self, data: &str) -> i32 {
        self.0
            .new_node(NodeData::Comment {
                contents: data.to_string(),
            })
            .raw() as i32
    }

    #[inline]
    pub(crate) fn create_document_fragment(self) -> i32 {
        self.0.new_node(NodeData::DocumentFragment).raw() as i32
    }

    #[inline]
    pub(crate) fn create_document(self) -> i32 {
        self.0.new_node(NodeData::Document).raw() as i32
    }

    #[inline]
    pub(crate) fn create_processing_instruction(self, target: &str, data: &str) -> i32 {
        self.0
            .new_node(NodeData::ProcessingInstruction {
                target: target.to_string(),
                data: data.to_string(),
            })
            .raw() as i32
    }

    #[inline]
    pub(crate) fn create_doctype(self, name: &str, public_id: &str, system_id: &str) -> i32 {
        self.0
            .new_node(NodeData::Doctype {
                name: name.to_string(),
                public_id: public_id.to_string(),
                system_id: system_id.to_string(),
            })
            .raw() as i32
    }

    pub(crate) fn free_subtree(self, root: i32) -> bool {
        if root < 0 {
            return false;
        }
        let nid = NodeId::new(root as u32);
        let Some(node) = self.0.get_node(nid) else {
            return false;
        };
        if node.parent.is_some()
            || nid == self.0.document()
            || self.0.is_shadow_root(nid)
            || self.0.template_host(nid).is_some()
        {
            return false;
        }
        self.0.set_subdoc_root(nid, false);
        self.0.remove(nid);
        true
    }

    pub(crate) fn matches_selector(self, nid: i32, selector: &str) -> Result<bool, String> {
        self.0
            .matches_selector(NodeId::new(nid.max(0) as u32), selector)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn query_selector(self, root: i32, selector: &str) -> Result<i32, String> {
        self.0
            .query_selector_from(self.query_root(root), selector)
            .map(|opt| opt.map(|id| id.raw() as i32).unwrap_or(-1))
            .map_err(|e| e.to_string())
    }

    pub(crate) fn query_selector_all(self, root: i32, selector: &str) -> Result<Vec<i32>, String> {
        let ids = self
            .0
            .query_selector_all_from(self.query_root(root), selector)
            .map_err(|e| e.to_string())?;
        Ok(ids.iter().map(|id| id.raw() as i32).collect())
    }

    pub(crate) fn closest_selector(self, nid: i32, selector: &str) -> Result<i32, String> {
        self.0
            .closest_selector(NodeId::new(nid.max(0) as u32), selector)
            .map(|opt| opt.map(|id| id.raw() as i32).unwrap_or(-1))
            .map_err(|e| e.to_string())
    }

    pub(crate) fn shadow_root_meta(self, host_nid: i32) -> Option<DomShadowRootMeta> {
        if host_nid < 0 {
            return None;
        }
        let root = self.0.shadow_root(NodeId::new(host_nid as u32))?;
        let is_closed = matches!(
            self.0.shadow_root_info(root).map(|i| i.mode),
            Some(ShadowRootMode::Closed)
        );
        let flags = self.0.shadow_root_flags(root);
        Some(DomShadowRootMeta {
            root_nid: root.raw() as i32,
            is_closed,
            delegates_focus: flags.delegates_focus,
            clonable: flags.clonable,
            serializable: flags.serializable,
            manual_slots: flags.manual_slots,
        })
    }

    #[inline]
    pub(crate) fn shadow_host_of(self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        self.0
            .shadow_root_info(NodeId::new(nid as u32))
            .map_or(-1, |i| i.host.raw() as i32)
    }

    #[inline]
    pub(crate) fn tree_scope_root(self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        self.0
            .tree_scope_root(NodeId::new(nid as u32))
            .map_or(-1, |r| r.raw() as i32)
    }

    #[inline]
    pub(crate) fn shadow_including_root(self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        self.0
            .shadow_including_root(NodeId::new(nid as u32))
            .map_or(-1, |r| r.raw() as i32)
    }

    pub(crate) fn node_root(self, nid: i32) -> i32 {
        if nid < 0 {
            return 0;
        }
        let view = self.0.read_view();
        let cap = view.node_slot_count();
        let mut cur = NodeId::new(nid as u32);
        let mut steps = 0usize;
        while let Some(p) = view.get(cur).and_then(|x| x.parent) {
            cur = p;
            steps += 1;
            if steps > cap {
                break;
            }
        }
        cur.raw() as i32
    }

    #[inline]
    pub(crate) fn compare_order(self, a: i32, b: i32) -> i32 {
        self.0
            .compare_node_order(NodeId::new(a.max(0) as u32), NodeId::new(b.max(0) as u32))
    }

    #[inline]
    pub(crate) fn node_index(self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        self.0.child_index(NodeId::new(nid as u32)) as i32
    }

    #[inline]
    pub(crate) fn next_in_subtree(self, nid: i32, root: i32) -> i32 {
        if nid < 0 || root < 0 {
            return -1;
        }
        self.0
            .next_in_subtree(NodeId::new(root as u32), NodeId::new(nid as u32))
            .map_or(-1, |id| id.raw() as i32)
    }

    #[inline]
    pub(crate) fn prev_in_subtree(self, nid: i32, root: i32) -> i32 {
        if nid < 0 || root < 0 {
            return -1;
        }
        self.0
            .prev_in_subtree(NodeId::new(root as u32), NodeId::new(nid as u32))
            .map_or(-1, |id| id.raw() as i32)
    }

    #[inline]
    pub(crate) fn next_after_subtree(self, nid: i32, root: i32) -> i32 {
        if nid < 0 || root < 0 {
            return -1;
        }
        self.0
            .next_after_subtree(NodeId::new(root as u32), NodeId::new(nid as u32))
            .map_or(-1, |id| id.raw() as i32)
    }

    pub(crate) fn element_children(self, nid: i32) -> Vec<i32> {
        if nid < 0 {
            return Vec::new();
        }
        let id = NodeId::new(nid as u32);
        let view = self.0.read_view();
        let cap = view.node_slot_count();
        let mut out = Vec::new();
        let mut cur = view.get(id).and_then(|n| n.first_child);
        let mut steps = 0usize;
        while let Some(cid) = cur {
            steps += 1;
            if steps > cap {
                break;
            }
            if let Some(node) = view.get(cid) {
                if node.is_element() {
                    out.push(cid.raw() as i32);
                }
                cur = node.next_sibling;
            } else {
                break;
            }
        }
        out
    }

    pub(crate) fn element_nav(self, nid: i32, kind: i32) -> i32 {
        let default = if matches!(kind, 0 | 3) { 0 } else { -1 };
        if nid < 0 {
            return default;
        }
        let id = NodeId::new(nid as u32);
        match kind {
            0 => self.0.child_element_count(id) as i32,
            1 => self
                .0
                .first_element_child(id)
                .map_or(-1, |n| n.raw() as i32),
            2 => self.0.last_element_child(id).map_or(-1, |n| n.raw() as i32),
            3 => i32::from(self.0.has_element_child(id)),
            4 => self
                .0
                .next_element_sibling(id)
                .map_or(-1, |n| n.raw() as i32),
            5 => self
                .0
                .prev_element_sibling(id)
                .map_or(-1, |n| n.raw() as i32),
            _ => default,
        }
    }

    #[inline]
    pub(crate) fn template_contents(self, nid: i32) -> i32 {
        (nid >= 0)
            .then(|| self.0.template_contents(NodeId::new(nid as u32)))
            .flatten()
            .map_or(-1, |c| c.raw() as i32)
    }
    #[inline]
    pub(crate) fn template_contents_existing(self, nid: i32) -> i32 {
        (nid >= 0)
            .then(|| self.0.template_contents_existing(NodeId::new(nid as u32)))
            .flatten()
            .map_or(-1, |c| c.raw() as i32)
    }
    #[inline]
    pub(crate) fn template_host_nid(self, nid: i32) -> i32 {
        (nid >= 0)
            .then(|| self.0.template_host(NodeId::new(nid as u32)))
            .flatten()
            .map_or(-1, |h| h.raw() as i32)
    }

    pub(crate) fn doctype_info(self, nid: i32) -> Option<(String, String, String)> {
        self.with_node_or(nid, None, |n| match &n.data {
            NodeData::Doctype {
                name,
                public_id,
                system_id,
            } => Some((name.clone(), public_id.clone(), system_id.clone())),
            _ => None,
        })
    }

    #[inline]
    pub(crate) fn inner_html(self, nid: i32) -> String {
        if nid < 0 {
            return String::new();
        }
        self.0.inner_html(NodeId::new(nid as u32))
    }

    #[inline]
    pub(crate) fn outer_html(self, nid: i32) -> String {
        if nid < 0 {
            return String::new();
        }
        self.0.outer_html(NodeId::new(nid as u32))
    }

    pub(crate) fn get_html(
        self,
        nid: i32,
        serializable_shadow_roots: bool,
        shadow_root_nids: &[i32],
    ) -> String {
        if nid < 0 {
            return String::new();
        }
        let explicit: Vec<NodeId> = shadow_root_nids
            .iter()
            .filter(|&&n| n >= 0)
            .map(|&n| NodeId::new(n as u32))
            .collect();
        self.0.get_html(
            NodeId::new(nid as u32),
            serializable_shadow_roots,
            &explicit,
        )
    }

    #[inline]
    pub(crate) fn document_node_id(self) -> i32 {
        self.0.document().raw() as i32
    }

    pub(crate) fn document_element(self) -> i32 {
        let view = self.0.read_view();
        let cap = view.node_slot_count();
        let mut cur = view.get(self.0.document()).and_then(|n| n.first_child);
        let mut steps = 0usize;
        while let Some(cid) = cur {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(node) = view.get(cid) else {
                break;
            };
            if node.as_element().is_some() {
                return cid.raw() as i32;
            }
            cur = node.next_sibling;
        }
        -1
    }
    #[inline]
    pub(crate) fn tree(self) -> &'a DomTree {
        self.0
    }
}

static KNOWN_HTML_LOCAL_NAMES: OnceLock<[LocalName; 111]> = OnceLock::new();

fn build_attr_row(ns_s: &str, prefix: Option<&str>, local: &str, value: &str) -> DomAttrRow {
    let ns = (!ns_s.is_empty()).then(|| ns_s.to_string());
    let prefix = prefix.filter(|p| !p.is_empty()).map(str::to_string);
    let qname = match &prefix {
        Some(p) => format!("{p}:{local}"),
        None => local.to_string(),
    };
    DomAttrRow {
        ns,
        prefix,
        local: local.to_string(),
        qname,
        value: value.to_string(),
    }
}

// ============================================================================
// Fast TLS DomTree accessors (zero-Rc-clone for leaf calls)
// ============================================================================

/// Zero-`Rc`-clone, zero-`CallbackScope` fast path for V8 Fast API callbacks
/// holding an isolate address (`options.isolate_unchecked()`).
#[inline]
pub(crate) fn with_dom_tree_by_addr<R>(
    addr: usize,
    f: impl FnOnce(DirectDom<'_>) -> R,
) -> Option<R> {
    crate::realm_state::with_active_realm_addr(addr, |st| {
        let guard = st.dom_tree.borrow();
        guard.as_ref().map(|dom| f(DirectDom(dom)))
    })
    .flatten()
}

/// Zero-`Rc`-clone fast path for short, non-reentrant `DomTree` reads/mutations.
#[inline]
pub(crate) fn with_dom_tree_ref<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(DirectDom<'_>) -> R,
) -> Option<R> {
    let mut f_opt = Some(f);
    if let Some(res) = crate::realm_state::with_active_realm_ref(scope, |st| {
        let guard = st.dom_tree.borrow();
        guard
            .as_ref()
            .map(|dom| (f_opt.take().unwrap())(DirectDom(dom)))
    }) {
        return res;
    }
    let st = crate::realm_state::realm_from_scope(scope)?;
    let dom = st.dom_tree.borrow().clone()?;
    Some((f_opt.take().unwrap())(DirectDom(&dom)))
}

/// Clone the cheap `Rc`-backed [`DomTree`] handle before calling `f`, so no
/// `WebidlRealmState.dom_tree` borrow is held across `f`.
#[inline]
pub(crate) fn with_dom_tree<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(DirectDom<'_>) -> R,
) -> Option<R> {
    let dom = crate::realm_state::active_realm_fast(scope)
        .and_then(|st| st.dom_tree.borrow().clone())
        .or_else(|| {
            let st = crate::realm_state::realm_from_scope(scope)?;

            st.dom_tree.borrow().clone()
        })?;
    Some(f(DirectDom(&dom)))
}

/// Run a direct [`DomTree`] state mutation and, if it returned `Some(connected)`,
/// notify the host's layout cache invalidator (`invalidate_layout(connected)`).
#[inline]
pub(crate) fn mutate_dom_and_invalidate(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(DirectDom<'_>) -> Option<bool>,
) {
    if let Some(Some(conn)) = with_dom_tree_ref(scope, f) {
        let _ = crate::layout_host::with_layout_host_ref(scope, |h| h.invalidate_layout(conn));
    }
}

/// Same as [`mutate_dom_and_invalidate`], and also bumps the realm mutation epoch.
#[inline]
pub(crate) fn mutate_dom_and_invalidate_epoch(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(DirectDom<'_>) -> Option<bool>,
) {
    let conn = with_dom_tree_ref(scope, f).flatten();
    if let Some(c) = conn {
        let _ = crate::layout_host::with_layout_host_ref(scope, |h| h.invalidate_layout(c));
    }
    let _ = crate::dom_core::with_dom_core_ref(scope, |c| c.bump_mutation_epoch());
}
