//! Concrete [`diting_runtime::dom_host::DomHost`] implementation backed by
//! [`SharedState`], allowing hot `diting_runtime::webidl` callbacks to call
//! directly into Rust DOM / style / layout logic without traversing
//! `global._OPS` + `v8::Function::Call`.

use diting_dom::{NodeData, NodeId};
use diting_runtime::dom_host::{
    DomAttrRow, DomAttrWrite, DomCeAttrRecord, DomHost, DomIoStyleProps, DomScanPayload,
    DomWrapMeta,
};

use super::SharedState;

pub(crate) struct JsDomHost {
    shared: SharedState,
}

impl JsDomHost {
    pub(crate) fn new(shared: SharedState) -> Self {
        Self { shared }
    }
}

fn convert_scan_payload(p: super::dom_scan::ScanPayload) -> DomScanPayload {
    DomScanPayload {
        conn: p.conn,
        moved_conn: p.moved_conn,
        mo: p.mo,
        s: p.s,
        l: p.l,
        y: p.y,
        f: p.f,
        e: p.e,
        a: p.a,
        ce: p.ce,
        dce: p.dce,
        nd: p.nd,
        sc: p.sc,
        select_parent: p.select_parent,
        has_base: p.has_base,
        has_dialog: p.has_dialog,
        has_link: p.has_link,
        has_details: p.has_details,
        has_csp: p.has_csp,
    }
}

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

fn convert_attr_write(w: super::dom_cmds::SetAttrWrite) -> DomAttrWrite {
    DomAttrWrite {
        nd: w.nd,
        ce: w.ce.map(|r| DomCeAttrRecord {
            nid: r.nid,
            local: r.local,
            old: r.old,
            new: r.new,
            ns: r.ns,
        }),
        sh: w.sh,
        mo: w.mo,
        conn: w.conn,
    }
}

#[inline]
fn query_root(dom: &diting_dom::DomTree, nid: i32) -> NodeId {
    if nid < 0 {
        dom.document()
    } else {
        NodeId::new(nid as u32)
    }
}

#[cfg(feature = "screenshot")]
fn is_svg_descendant(dom: &diting_dom::DomTree, nid: NodeId) -> bool {
    let mut cur = Some(nid);
    for _ in 0..64 {
        let Some(id) = cur else { break };
        let next = dom.with_node(id, |n| {
            let is_svg = n
                .as_element()
                .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("svg"));
            (is_svg, n.parent)
        });
        match next {
            Some((true, _)) => return true,
            Some((false, p)) => cur = p,
            None => break,
        }
    }
    false
}

impl DomHost for JsDomHost {
    fn node_type(&self, nid: i32) -> i32 {
        if nid < 0 {
            return 0;
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return 0;
        };
        dom.with_node(NodeId::new(nid as u32), |n| match &n.data {
            NodeData::Document => 9,
            NodeData::DocumentFragment => 11,
            NodeData::Element { .. } => 1,
            NodeData::Text { .. } => 3,
            NodeData::Comment { .. } => 8,
            NodeData::Doctype { .. } => 10,
            NodeData::ProcessingInstruction { .. } => 7,
        })
        .unwrap_or(0)
    }

    fn parent_node(&self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return -1;
        };
        dom.with_node(NodeId::new(nid as u32), |n| {
            n.parent.map(|p| p.raw() as i32).unwrap_or(-1)
        })
        .unwrap_or(-1)
    }

    fn first_child(&self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return -1;
        };
        dom.with_node(NodeId::new(nid as u32), |n| {
            n.first_child.map(|c| c.raw() as i32).unwrap_or(-1)
        })
        .unwrap_or(-1)
    }

    fn last_child(&self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return -1;
        };
        dom.with_node(NodeId::new(nid as u32), |n| {
            n.last_child.map(|c| c.raw() as i32).unwrap_or(-1)
        })
        .unwrap_or(-1)
    }

    fn next_sibling(&self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return -1;
        };
        dom.with_node(NodeId::new(nid as u32), |n| {
            n.next_sibling.map(|c| c.raw() as i32).unwrap_or(-1)
        })
        .unwrap_or(-1)
    }

    fn prev_sibling(&self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return -1;
        };
        dom.with_node(NodeId::new(nid as u32), |n| {
            n.prev_sibling.map(|c| c.raw() as i32).unwrap_or(-1)
        })
        .unwrap_or(-1)
    }

    fn is_connected(&self, nid: i32) -> bool {
        if nid < 0 {
            return false;
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return false;
        };
        dom.is_connected(NodeId::new(nid as u32))
    }

    fn child_count(&self, nid: i32) -> i32 {
        if nid < 0 {
            return 0;
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return 0;
        };
        dom.children(NodeId::new(nid as u32)).len() as i32
    }

    fn scroll_x(&self, nid: i32, is_root: bool) -> f64 {
        let gs = self.shared.borrow();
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

    fn scroll_y(&self, nid: i32, is_root: bool) -> f64 {
        let gs = self.shared.borrow();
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

    fn raw_tag_name(&self, nid: i32) -> String {
        if nid < 0 {
            return String::new();
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return String::new();
        };
        dom.with_node(NodeId::new(nid as u32), |n| {
            n.as_element()
                .map(|name| name.local.as_str().to_string())
                .unwrap_or_default()
        })
        .unwrap_or_default()
    }

    fn node_name(&self, nid: i32) -> String {
        if nid < 0 {
            return String::new();
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return String::new();
        };
        dom.with_node(NodeId::new(nid as u32), |n| match &n.data {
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
        .unwrap_or_default()
    }

    fn namespace_uri(&self, nid: i32) -> Option<String> {
        if nid < 0 {
            return None;
        }
        let gs = self.shared.borrow();
        let dom = gs.dom.as_ref()?;
        dom.with_node(NodeId::new(nid as u32), |n| {
            n.as_element().map(|name| name.ns.as_str().to_string())
        })
        .flatten()
    }

    fn tag_name_for_doc(&self, nid: i32, doc_is_html: bool) -> String {
        if nid < 0 {
            return String::new();
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return String::new();
        };
        dom.with_node(NodeId::new(nid as u32), |n| {
            let Some(name) = n.as_element() else {
                return String::new();
            };
            if doc_is_html && name.ns == diting_html5ever::ns!(html) {
                name.local.as_str().to_ascii_uppercase()
            } else {
                name.local.as_str().to_string()
            }
        })
        .unwrap_or_default()
    }

    fn wrap_meta(&self, nid: i32) -> DomWrapMeta {
        if nid < 0 {
            return DomWrapMeta::default();
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return DomWrapMeta::default();
        };
        dom.with_node(NodeId::new(nid as u32), |n| match &n.data {
            NodeData::Element { name, .. } => DomWrapMeta {
                node_type: 1,
                is_html_ns: name.ns == diting_html5ever::ns!(html),
                is_svg_ns: name.ns == diting_html5ever::ns!(svg),
                is_mathml_ns: name.ns == diting_html5ever::ns!(mathml),
                raw_tag: name.local.as_str().to_string(),
            },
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
        .unwrap_or_default()
    }

    fn get_attribute(&self, nid: i32, name: &str) -> Option<String> {
        if nid < 0 {
            return None;
        }
        let gs = self.shared.borrow();
        let dom = gs.dom.as_ref()?;
        dom.with_node(NodeId::new(nid as u32), |n| {
            n.get_attribute(name).map(str::to_string)
        })
        .flatten()
    }

    fn attributes_info(&self, nid: i32) -> Vec<DomAttrRow> {
        if nid < 0 {
            return Vec::new();
        }
        let gs = self.shared.borrow();
        let Some(dom) = gs.dom.as_ref() else {
            return Vec::new();
        };
        dom.with_node(NodeId::new(nid as u32), |n| {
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
        .unwrap_or_default()
    }

    fn attribute_count(&self, nid: i32) -> usize {
        if nid < 0 {
            return 0;
        }
        let gs = self.shared.borrow();
        let Some(dom) = gs.dom.as_ref() else {
            return 0;
        };
        dom.with_node(NodeId::new(nid as u32), |n| {
            n.attrs().map_or(0, |a| a.len())
        })
        .unwrap_or(0)
    }

    fn attribute_at(&self, nid: i32, idx: usize) -> Option<DomAttrRow> {
        if nid < 0 {
            return None;
        }
        let gs = self.shared.borrow();
        let dom = gs.dom.as_ref()?;
        dom.with_node(NodeId::new(nid as u32), |n| {
            n.attrs().and_then(|a| a.get(idx)).map(|x| {
                build_attr_row(
                    x.name.ns.as_str(),
                    x.name.prefix.as_deref(),
                    x.name.local.as_str(),
                    &x.value,
                )
            })
        })
        .flatten()
    }

    fn attribute_by_qname(&self, nid: i32, qname: &str) -> Option<DomAttrRow> {
        if nid < 0 {
            return None;
        }
        let gs = self.shared.borrow();
        let dom = gs.dom.as_ref()?;
        dom.with_node(NodeId::new(nid as u32), |n| {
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
        .flatten()
    }

    fn text_content(&self, nid: i32) -> String {
        if nid < 0 {
            return String::new();
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return String::new();
        };
        dom.text_content(NodeId::new(nid as u32))
    }

    fn get_element_by_id(&self, id: &str) -> i32 {
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return -1;
        };
        dom.get_element_by_id(id)
            .map(|n| n.raw() as i32)
            .unwrap_or(-1)
    }

    fn document_url(&self) -> String {
        self.shared.borrow().document.url().to_string()
    }

    fn document_is_quirks(&self) -> bool {
        let gs = self.shared.borrow();
        gs.dom.as_ref().is_some_and(diting_dom::DomTree::is_quirks)
    }

    fn create_element(&self, name: &str, ns: &str) -> i32 {
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return -1;
        };
        let ns = if ns == "http://www.w3.org/1999/xhtml" {
            diting_html5ever::ns!(html)
        } else {
            diting_html5ever::Namespace::from(ns)
        };
        dom.new_node(NodeData::Element {
            name: diting_html5ever::QualName::new(
                None,
                ns,
                diting_html5ever::LocalName::from(name),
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

    fn create_text_node(&self, data: &str) -> i32 {
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return -1;
        };
        dom.new_node(NodeData::Text {
            contents: data.to_string(),
        })
        .raw() as i32
    }

    fn create_comment_node(&self, data: &str) -> i32 {
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return -1;
        };
        dom.new_node(NodeData::Comment {
            contents: data.to_string(),
        })
        .raw() as i32
    }

    fn create_document_fragment(&self) -> i32 {
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return -1;
        };
        dom.new_node(NodeData::DocumentFragment).raw() as i32
    }

    fn set_attribute(&self, nid: i32, name: &str, value: &str, ns: &str) -> DomAttrWrite {
        convert_attr_write(super::dom::set_attribute_shared(
            &self.shared,
            nid,
            name,
            value,
            ns,
        ))
    }

    fn remove_attribute(&self, nid: i32, name: &str, has_ns: bool, ns: &str) -> DomAttrWrite {
        convert_attr_write(super::dom::remove_attribute_shared(
            &self.shared,
            nid,
            name,
            has_ns,
            ns,
        ))
    }

    fn set_text_content(&self, nid: i32, text: &str) -> bool {
        let nid = NodeId::new(nid.max(0) as u32);
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return false;
        };
        #[cfg(feature = "screenshot")]
        {
            if !dom.is_connected(nid) {
                gs.drop_iframe_layout();
            } else {
                let same = dom
                    .with_node(nid, |n| match &n.data {
                        NodeData::Text { contents } => contents == text,
                        _ => false,
                    })
                    .unwrap_or(false);
                if !same {
                    gs.drop_layout();
                }
            }
        }
        super::dom_cmds::set_text_content_impl(&gs, dom, nid, text)
    }

    fn set_element_text_fast(&self, nid: i32, text: &str) -> bool {
        let nid = NodeId::new(nid.max(0) as u32);
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return false;
        };
        super::dom_cmds::set_element_text_fast_impl(&gs, dom, nid, text)
    }

    fn dom_raw(&self, cmd: &str, arg1: &str, arg2: &str) -> String {
        super::dom::op_dom_shared_catch(
            &self.shared,
            cmd.to_string(),
            arg1.to_string(),
            arg2.to_string(),
        )
    }

    fn free_subtree(&self, root: i32) -> bool {
        if root < 0 {
            return false;
        }
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return false;
        };
        let nid = NodeId::new(root as u32);
        let Some(node) = dom.get_node(nid) else {
            return false;
        };
        if node.parent.is_some() || nid == dom.document() || dom.is_shadow_root(nid) {
            return false;
        }
        dom.remove(nid);
        true
    }

    fn scan_append(&self, parent: i32, child: i32, batch: bool) -> DomScanPayload {
        convert_scan_payload(super::dom_cmds_scan::scan_append_shared(
            &self.shared,
            parent,
            child,
            batch,
        ))
    }

    fn scan_insert_before(&self, new_node: i32, ref_node: i32, batch: bool) -> DomScanPayload {
        convert_scan_payload(super::dom_cmds_scan::scan_insert_before_shared(
            &self.shared,
            new_node,
            ref_node,
            batch,
        ))
    }

    fn scan_remove(&self, child: i32, expected_parent: i32, batch: bool) -> Option<DomScanPayload> {
        super::dom_cmds_scan::scan_remove_shared(&self.shared, child, expected_parent, batch)
            .map(convert_scan_payload)
    }

    fn scan_subtree(&self, nid: i32) -> DomScanPayload {
        convert_scan_payload(super::dom_cmds_scan::scan_subtree_shared(&self.shared, nid))
    }

    fn matches_selector(&self, nid: i32, selector: &str) -> Result<bool, String> {
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return Ok(false);
        };
        dom.matches_selector(NodeId::new(nid.max(0) as u32), selector)
            .map_err(|e| e.to_string())
    }

    fn query_selector(&self, root: i32, selector: &str) -> Result<i32, String> {
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return Ok(-1);
        };
        dom.query_selector_from(query_root(dom, root), selector)
            .map(|opt| opt.map(|id| id.raw() as i32).unwrap_or(-1))
            .map_err(|e| e.to_string())
    }

    fn query_selector_all(&self, root: i32, selector: &str) -> Result<Vec<i32>, String> {
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return Ok(Vec::new());
        };
        let ids = dom
            .query_selector_all_from(query_root(dom, root), selector)
            .map_err(|e| e.to_string())?;
        Ok(ids.iter().map(|id| id.raw() as i32).collect())
    }

    fn closest_selector(&self, nid: i32, selector: &str) -> Result<i32, String> {
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return Ok(-1);
        };
        dom.closest_selector(NodeId::new(nid.max(0) as u32), selector)
            .map(|opt| opt.map(|id| id.raw() as i32).unwrap_or(-1))
            .map_err(|e| e.to_string())
    }

    fn computed_style_prop(&self, nid: i32, arg2: &str) -> String {
        #[cfg(feature = "screenshot")]
        {
            if nid < 0 {
                return String::new();
            }
            let gs = self.shared.borrow();
            let Some(dom) = &gs.dom else {
                return String::new();
            };
            super::dom_style_snap::computed_style_prop_str(&gs, dom, NodeId::new(nid as u32), arg2)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            String::new()
        }
    }

    fn computed_style_json(&self, nid: i32, arg2: &str) -> String {
        #[cfg(feature = "screenshot")]
        {
            if nid < 0 {
                return "null".to_string();
            }
            let gs = self.shared.borrow();
            let Some(dom) = &gs.dom else {
                return "null".to_string();
            };
            super::dom_style_snap::computed_style_snapshot_json(
                &gs,
                dom,
                NodeId::new(nid as u32),
                arg2,
            )
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            "null".to_string()
        }
    }

    fn io_style_props(&self, nid: i32) -> Option<DomIoStyleProps> {
        #[cfg(feature = "screenshot")]
        {
            if nid < 0 {
                return None;
            }
            let gs = self.shared.borrow();
            let dom = gs.dom.as_ref()?;
            let id = NodeId::new(nid as u32);
            // Fall back to JS getComputedStyle for detached/iframe nodes.
            if !dom.is_connected(id) {
                return None;
            }
            let epoch = dom.layout_epoch();
            let layout_fresh = gs
                .layout_cache
                .borrow()
                .as_ref()
                .is_some_and(|(e, _)| *e == epoch)
                && !gs.layout_burst_borrowed.get();
            if !layout_fresh {
                super::layout_run::ensure_styles_needed(&gs, dom, epoch, Some(id));
            }
            let extract = |s: &diting_css::ComputedStyle| -> DomIoStyleProps {
                let get = |prop: &str| {
                    super::cssom_value::computed_style_value(s, prop, None, None)
                        .unwrap_or_default()
                };
                DomIoStyleProps {
                    transform: get("transform"),
                    position: get("position"),
                    overflow_x: get("overflow-x"),
                    overflow_y: get("overflow-y"),
                    clip_path: get("clip-path"),
                }
            };
            if let Some(res) =
                gs.layout_cache.borrow().as_ref().and_then(|(e, run)| {
                    (*e == epoch).then(|| run.2.get(&id).map(extract)).flatten()
                })
            {
                return Some(res);
            }
            let out = gs.style_cache.borrow().as_ref().and_then(|(e, styles)| {
                (*e == epoch)
                    .then(|| styles.get(&id).map(extract))
                    .flatten()
            });
            out
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = nid;
            None
        }
    }

    fn layout_rect(&self, nid: i32) -> Option<[f64; 4]> {
        #[cfg(feature = "screenshot")]
        {
            if nid < 0 {
                return None;
            }
            let gs = self.shared.borrow();
            if !gs.layout_policy.uses_real_layout() {
                return None;
            }
            let dom = gs.dom.as_ref()?;
            let id = NodeId::new(nid as u32);
            let epoch = dom.layout_epoch();
            super::layout_run::ensure_layout_run(&gs, dom, epoch);
            let read_rect = || {
                gs.layout_cache
                    .borrow()
                    .as_ref()
                    .map(|(e, (m, _, styles, ..))| {
                        if *e == epoch {
                            let r = m.get(&id).copied();
                            let missing_borrowed = r.is_none()
                                && gs.layout_burst_borrowed.get()
                                && !styles.contains_key(&id)
                                && dom.is_connected(id);
                            (r, true, missing_borrowed)
                        } else {
                            (None, false, false)
                        }
                    })
                    .unwrap_or((None, false, false))
            };
            let (mut rect, mut has_epoch, mut missing_in_borrowed) = read_rect();
            if rect.is_none() && !gs.layout_paint_ready.get() && is_svg_descendant(dom, id) {
                super::layout_run::ensure_paint_layout_run(&gs, dom, epoch);
                (rect, has_epoch, missing_in_borrowed) = read_rect();
            }
            match rect {
                Some([x, y, w, h]) => {
                    let sh = *super::hit_test::sticky_shifts(&gs, dom)
                        .get(&id)
                        .unwrap_or(&[0.0, 0.0]);
                    Some([
                        f64::from(x + sh[0]),
                        f64::from(y + sh[1]),
                        f64::from(w),
                        f64::from(h),
                    ])
                }
                None if has_epoch && !missing_in_borrowed => Some([0.0, 0.0, 0.0, 0.0]),
                None => None,
            }
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = nid;
            None
        }
    }

    fn client_offset_geom(&self, nid: i32, arg2: &str) -> Option<[f64; 6]> {
        #[cfg(feature = "screenshot")]
        {
            if nid < 0 {
                return None;
            }
            let gs = self.shared.borrow();
            let dom = gs.dom.as_ref()?;
            super::dom_style::client_offset_geom_vals(&gs, dom, Some(NodeId::new(nid as u32)), arg2)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            None
        }
    }

    fn viewport_bars(&self, nid: i32, arg2: &str) -> Option<[f64; 6]> {
        #[cfg(feature = "screenshot")]
        {
            if nid < 0 {
                return None;
            }
            let gs = self.shared.borrow();
            let dom = gs.dom.as_ref()?;
            super::dom_style::viewport_bars_vals(&gs, dom, Some(NodeId::new(nid as u32)), arg2)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            None
        }
    }

    fn scroll_extent(&self, nid: i32, arg2: &str) -> Option<[f64; 2]> {
        #[cfg(feature = "screenshot")]
        {
            if nid < 0 {
                return None;
            }
            let gs = self.shared.borrow();
            let dom = gs.dom.as_ref()?;
            super::dom_style::scroll_extent_vals(&gs, dom, Some(NodeId::new(nid as u32)), arg2)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            None
        }
    }

    fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
        #[cfg(feature = "screenshot")]
        {
            let gs = self.shared.borrow();
            let dom = gs.dom.as_ref()?;
            super::dom_style::implicit_root_viewport_vals(&gs, dom)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            None
        }
    }

    fn css_zoom(&self, nid: i32) -> f64 {
        #[cfg(feature = "screenshot")]
        {
            if nid < 0 {
                return 1.0;
            }
            let gs = self.shared.borrow();
            let Some(dom) = &gs.dom else {
                return 1.0;
            };
            let id = NodeId::new(nid as u32);
            let epoch = dom.layout_epoch();
            super::layout_run::ensure_styles_needed(&gs, dom, epoch, Some(id));
            let zoom = gs
                .layout_cache
                .borrow()
                .as_ref()
                .and_then(|(e, run)| {
                    (*e == epoch)
                        .then(|| run.2.get(&id).map(|s| s.zoom_accum))
                        .flatten()
                })
                .or_else(|| {
                    gs.style_cache.borrow().as_ref().and_then(|(e, styles)| {
                        (*e == epoch)
                            .then(|| styles.get(&id).map(|s| s.zoom_accum))
                            .flatten()
                    })
                });
            match zoom {
                Some(z) if z.is_finite() && z > 0.0 => f64::from(z),
                _ => 1.0,
            }
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = nid;
            1.0
        }
    }

    fn observer_geom_stamp(&self) -> String {
        let gs = self.shared.borrow();
        super::mo::observer_geom_stamp(&gs)
    }

    fn stylesheet_epoch(&self) -> u64 {
        let gs = self.shared.borrow();
        let Some(dom) = &gs.dom else {
            return 0;
        };
        // Pack (tree_slot: 21 bits, non-zero) | (ext_len: 12 bits) | (dom_ep: 20 bits)
        // into 53 bits so every value is exact in IEEE-754 f64 (V8 Number),
        // replacing the DomTree via set_dom() yields a distinct epoch, and
        // async external stylesheet loads into ext_sheets invalidate cleanly.
        let tree_slot = (dom.tree_id().wrapping_sub(1) % 0x001f_ffff) + 1;
        let ext_len = (gs.ext_sheets.borrow().len() as u64) & 0x0fff;
        let dom_ep = dom.stylesheet_epoch() & 0x000f_ffff;
        (tree_slot << 32) | (ext_len << 20) | dom_ep
    }

    fn has_inline_style(&self) -> bool {
        let gs = self.shared.borrow();
        gs.dom
            .as_ref()
            .is_some_and(diting_dom::DomTree::has_inline_style)
    }

    fn anim_candidate_selectors(&self) -> Option<(String, String)> {
        #[cfg(feature = "screenshot")]
        {
            let gs = self.shared.borrow();
            let dom = gs.dom.as_ref()?;
            super::anim_selectors::extract_anim_candidate_selectors(&gs, dom)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::JsRuntime;

    #[test]
    fn js_dom_host_stylesheet_epoch_distinguishes_trees_and_ext_sheets() {
        let state = std::rc::Rc::new(std::cell::RefCell::new(super::super::JsState::new()));
        let host = JsDomHost::new(state.clone());
        assert_eq!(host.stylesheet_epoch(), 0);
        assert!(!host.has_inline_style());

        let dom1 = diting_dom::parse_html("<html><body><div id='a'></div></body></html>");
        state.borrow_mut().dom = Some(dom1);
        let ep1 = host.stylesheet_epoch();
        assert_ne!(ep1, 0);
        assert!(!host.has_inline_style());

        // Adding an external stylesheet entry bumps stylesheet_epoch.
        state.borrow().ext_sheets.borrow_mut().insert(
            "https://example.com/a.css".to_string(),
            ".a{color:red}".to_string(),
        );
        let ep_ext = host.stylesheet_epoch();
        assert_ne!(ep_ext, ep1);

        // Replacing the DomTree with a fresh tree yields a distinct stylesheet_epoch.
        let dom2 =
            diting_dom::parse_html("<html><body><div style='color:blue'>hi</div></body></html>");
        state.borrow_mut().dom = Some(dom2);
        let ep2 = host.stylesheet_epoch();
        assert_ne!(ep2, ep1);
        assert_ne!(ep2, ep_ext);
        assert!(host.has_inline_style());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn anim_sweep_skips_dom_scans_on_normal_mutations_and_handles_dynamic_sheets() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            "<html><head><style>.plain { color: red; }</style></head><body><div id='root'></div></body></html>",
        ));
        rt.set_url("http://example.com/anim-cache");

        // 1. Warm the candidate selector once, then spy on document.querySelector /
        //    document.querySelectorAll across 30 separate microtask mutations: ZERO
        //    style/link/[style] scans should occur.
        let script = r#"async () => {
            const root = document.getElementById('root');
            const seed = document.createElement('div');
            root.appendChild(seed);
            await Promise.resolve();
            await new Promise(r => setTimeout(r, 10));

            let qsStyleCalls = 0;
            let qsaStyleCalls = 0;
            const origQs = document.querySelector.bind(document);
            const origQsa = document.querySelectorAll.bind(document);
            document.querySelector = function(sel) {
                if (String(sel).includes('style')) qsStyleCalls++;
                return origQs(sel);
            };
            document.querySelectorAll = function(sel) {
                if (String(sel).includes('style')) qsaStyleCalls++;
                return origQsa(sel);
            };

            for (let i = 0; i < 30; i++) {
                const el = document.createElement('div');
                el.className = 'item-' + i;
                el.textContent = 'row ' + i;
                root.appendChild(el);
                await Promise.resolve();
            }
            await new Promise(r => setTimeout(r, 15));

            // Restoring original query methods before dynamic stylesheet checks.
            document.querySelector = origQs;
            document.querySelectorAll = origQsa;
            return { qsStyleCalls, qsaStyleCalls };
        }"#;
        let res = rt
            .call_function_on_remote(script, None, &[], true, true)
            .await
            .unwrap();
        assert_eq!(
            res.value.unwrap(),
            serde_json::json!({ "qsStyleCalls": 0, "qsaStyleCalls": 0 }),
            "normal DOM mutations must trigger ZERO stylesheet / [style] scans"
        );
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test(flavor = "current_thread")]
    async fn anim_sweep_reacts_to_dynamic_style_text_cssom_adopted_inline_and_removal() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            "<html><head></head><body></body></html>",
        ));
        rt.set_url("http://example.com/anim-dynamic");

        let script = r#"async () => {
            const wait = (ms) => new Promise(r => setTimeout(r, ms));
            const starts = [];
            const cancels = [];
            const trans = [];
            document.body.addEventListener('animationstart', (e) => starts.push(e.animationName));
            document.body.addEventListener('animationcancel', (e) => cancels.push(e.animationName));
            document.body.addEventListener('transitionend', (e) => trans.push(e.propertyName));

            // 1. Start with NO stylesheets and NO inline styles: gate is false.
            const plain = document.createElement('div');
            plain.className = 'dyn1';
            document.body.appendChild(plain);
            await wait(25);

            // 2. Dynamically insert <style>: gate flips false -> true and .dyn1 starts!
            const st = document.createElement('style');
            st.textContent = '@keyframes k1{from{opacity:0}to{opacity:1}} .dyn1{animation:k1 30ms linear}';
            document.head.appendChild(st);
            await wait(60);

            // 3. Edit style.textContent in place to define a new animation class.
            st.textContent = '@keyframes k2{from{opacity:0}to{opacity:1}} .dyn2{animation:k2 30ms linear}';
            const el2 = document.createElement('div');
            el2.className = 'dyn2';
            document.body.appendChild(el2);
            await wait(60);

            // 3b. Edit style.firstChild.data in place (same text node mutated via characterData).
            st.firstChild.data = '@keyframes k2b{from{opacity:0}to{opacity:1}} .dyn2b{animation:k2b 30ms linear}';
            const el2b = document.createElement('div');
            el2b.className = 'dyn2b';
            document.body.appendChild(el2b);
            await wait(60);

            // 4. style.appendChild(Text) adds a new rule.
            st.appendChild(document.createTextNode(' @keyframes k3{from{opacity:0}to{opacity:1}} .dyn3{animation:k3 30ms linear}'));
            const el3 = document.createElement('div');
            el3.className = 'dyn3';
            document.body.appendChild(el3);
            await wait(60);

            // 5. CSSOM sheet.insertRule + sheet.deleteRule.
            const idx = st.sheet.insertRule('.dyn4{animation:k3 30ms linear}', st.sheet.cssRules.length);
            const el4 = document.createElement('div');
            el4.className = 'dyn4';
            document.body.appendChild(el4);
            await wait(60);
            st.sheet.deleteRule(idx);
            const el4b = document.createElement('div');
            el4b.className = 'dyn4';
            document.body.appendChild(el4b);
            await wait(40);

            // 6. Remove <style> while a long animation is active -> cancels it!
            st.textContent = '@keyframes klong{from{opacity:0}to{opacity:1}} .klong{animation:klong 500ms linear}';
            const elLong = document.createElement('div');
            elLong.className = 'klong';
            document.body.appendChild(elLong);
            await wait(30);
            st.remove();
            // Trigger a microtask sweep after removing the last stylesheet.
            const nudge = document.createElement('span');
            document.body.appendChild(nudge);
            await wait(40);

            // 7. document.adoptedStyleSheets = [sheetA], swap to pre-built [sheetB] (same rule count!), then [].
            const adoptedA = new CSSStyleSheet();
            adoptedA.replaceSync('@keyframes kadA{from{opacity:0}to{opacity:1}} .kadA{animation:kadA 30ms linear}');
            const adoptedB = new CSSStyleSheet();
            adoptedB.replaceSync('@keyframes kadB{from{opacity:0}to{opacity:1}} .kadB{animation:kadB 30ms linear}');
            document.adoptedStyleSheets = [adoptedA];
            const elAdA = document.createElement('div');
            elAdA.className = 'kadA';
            document.body.appendChild(elAdA);
            await wait(60);
            document.adoptedStyleSheets = [adoptedB];
            const elAdB = document.createElement('div');
            elAdB.className = 'kadB';
            document.body.appendChild(elAdB);
            await wait(60);
            document.adoptedStyleSheets = [];
            const elAd2 = document.createElement('div');
            elAd2.className = 'kadB';
            document.body.appendChild(elAd2);
            await wait(40);

            // 8. Inline el.style.animation and el.style.transition on a document with no stylesheets.
            const elInline = document.createElement('div');
            document.body.appendChild(elInline);
            await wait(20);
            elInline.style.animation = 'kinline 30ms linear';
            elInline.style.transition = 'opacity 40ms linear';
            elInline.style.opacity = '1';
            await wait(20);
            elInline.style.opacity = '0';
            await wait(100);

            return { starts, cancels, trans };
        }"#;
        let res = rt
            .call_function_on_remote(script, None, &[], true, true)
            .await
            .unwrap();
        let v = res.value.unwrap();
        assert_eq!(
            v["starts"],
            serde_json::json!(["k1", "k2", "k2b", "k3", "k3", "klong", "kadA", "kadB", "kinline"]),
            "all dynamic stylesheet, characterData, CSSOM, adoptedStyleSheets swap, and inline animation starts must fire: {v}"
        );
        assert_eq!(
            v["cancels"],
            serde_json::json!(["klong"]),
            "removing all stylesheets must cancel active animations: {v}"
        );
        assert_eq!(
            v["trans"],
            serde_json::json!(["opacity"]),
            "inline el.style.transition must fire transitionend without stylesheets: {v}"
        );
    }
}
