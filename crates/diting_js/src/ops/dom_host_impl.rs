//! Concrete [`diting_runtime::dom_host::DomHost`] implementation backed by
//! [`SharedState`], allowing hot `diting_runtime::webidl` callbacks to call
//! directly into Rust DOM / style / layout logic without traversing
//! `global._OPS` + `v8::Function::Call`.

use diting_dom::{NodeData, NodeId};
use diting_runtime::dom_host::{
    DomAttrWrite, DomCeAttrRecord, DomHost, DomIoStyleProps, DomWrapMeta,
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
}
