//! Concrete [`diting_runtime::dom_host::DomHost`] implementation backed by
//! [`SharedState`], allowing hot `diting_runtime::webidl` callbacks to call
//! directly into Rust DOM / style / layout logic without traversing
//! `global._OPS` + `v8::Function::Call`.

use std::cell::Cell;

use diting_dom::{NodeData, NodeId, ShadowRootMode};
use diting_runtime::dom_host::{
    DomAttrRow, DomAttrWrite, DomBulkInsertResult, DomCeAttrRecord, DomHost, DomHtmlWrite,
    DomIoStyleProps, DomMoBatch, DomMoObserve, DomMoRecord, DomNamedBatchItem, DomScanPayload,
    DomShadowRootMeta, DomWrapMeta,
};

use super::SharedState;

pub(crate) struct JsDomHost {
    shared: SharedState,
    js_mutation_epoch: Cell<u64>,
}

impl JsDomHost {
    pub(crate) fn new(shared: SharedState) -> Self {
        Self {
            shared,
            js_mutation_epoch: Cell::new(0),
        }
    }

    #[inline]
    fn with_dom_or<R>(
        &self,
        default: R,
        f: impl FnOnce(&super::JsState, &diting_dom::DomTree) -> R,
    ) -> R {
        let gs = self.shared.borrow();
        match &gs.dom {
            Some(dom) => f(&gs, dom),
            None => default,
        }
    }

    #[inline]
    fn with_nid_or<R>(
        &self,
        nid: i32,
        default: R,
        f: impl FnOnce(&super::JsState, &diting_dom::DomTree, NodeId) -> R,
    ) -> R {
        if nid < 0 {
            return default;
        }
        self.with_dom_or(default, |gs, dom| f(gs, dom, NodeId::new(nid as u32)))
    }

    #[inline]
    fn with_node_or<R>(
        &self,
        nid: i32,
        default: R,
        f: impl FnOnce(&diting_dom::tree::Node) -> R,
    ) -> R {
        if nid < 0 {
            return default;
        }
        let gs = self.shared.borrow();
        gs.dom
            .as_ref()
            .and_then(|dom| dom.with_node(NodeId::new(nid as u32), f))
            .unwrap_or(default)
    }

    #[inline]
    fn node_edge(
        &self,
        nid: i32,
        f: impl FnOnce(&diting_dom::tree::Node) -> Option<NodeId>,
    ) -> i32 {
        self.with_node_or(nid, -1, |n| f(n).map_or(-1, |id| id.raw() as i32))
    }

    #[inline]
    fn drop_layout_for_nid(gs: &super::JsState, dom: &diting_dom::DomTree, id: NodeId) {
        #[cfg(feature = "screenshot")]
        if dom.is_connected(id) {
            gs.drop_layout();
        } else {
            gs.drop_iframe_layout();
        }
        #[cfg(not(feature = "screenshot"))]
        let _ = (gs, dom, id);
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
        sc: w.sc.unwrap_or_default(),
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

impl DomHost for JsDomHost {
    fn node_type(&self, nid: i32) -> i32 {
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

    fn parent_node(&self, nid: i32) -> i32 {
        self.node_edge(nid, |n| n.parent)
    }

    fn first_child(&self, nid: i32) -> i32 {
        self.node_edge(nid, |n| n.first_child)
    }

    fn last_child(&self, nid: i32) -> i32 {
        self.node_edge(nid, |n| n.last_child)
    }

    fn next_sibling(&self, nid: i32) -> i32 {
        self.node_edge(nid, |n| n.next_sibling)
    }

    fn prev_sibling(&self, nid: i32) -> i32 {
        self.node_edge(nid, |n| n.prev_sibling)
    }

    fn is_connected(&self, nid: i32) -> bool {
        self.with_nid_or(nid, false, |_, dom, id| dom.is_connected(id))
    }

    fn child_count(&self, nid: i32) -> i32 {
        self.with_node_or(nid, 0, |n| n.child_count as i32)
    }

    fn child_nids(&self, nid: i32) -> Vec<i32> {
        self.with_nid_or(nid, Vec::new(), |_, dom, id| {
            let view = dom.read_view();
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
        })
    }

    fn scroll_x(&self, nid: i32, is_root: bool) -> f64 {
        super::dom::get_scroll_axis_shared(&self.shared, nid, is_root, false)
    }

    fn scroll_y(&self, nid: i32, is_root: bool) -> f64 {
        super::dom::get_scroll_axis_shared(&self.shared, nid, is_root, true)
    }

    fn mutation_epoch(&self) -> u64 {
        self.js_mutation_epoch.get()
    }

    fn bump_mutation_epoch(&self) {
        self.js_mutation_epoch
            .set(self.js_mutation_epoch.get().wrapping_add(1));
    }

    fn dom_mutation_epoch(&self) -> u64 {
        self.with_dom_or(0, |_, dom| dom.mutation_epoch())
    }

    fn has_mutation_observers(&self) -> bool {
        super::dom_cmds_scan::mo_watching(&self.shared.borrow())
    }

    fn probe_pre_insert(&self, parent: i32, node: i32) -> Option<(bool, u8)> {
        if parent < 0 || node < 0 {
            return None;
        }
        let gs = self.shared.borrow();
        let dom = gs.dom.as_ref()?;
        let p = NodeId::new(parent as u32);
        let n = NodeId::new(node as u32);
        let view = dom.read_view();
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
        } else if !view.has_shadow_roots() {
            // Fast non-shadow upward walk without a second RefCell borrow.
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
            dom.is_host_including_inclusive_ancestor(p, n)
        };
        Some((is_ancestor, node_type))
    }

    fn raw_tag_name(&self, nid: i32) -> String {
        self.with_node_or(nid, String::new(), |n| {
            n.as_element()
                .map(|name| name.local.as_str().to_string())
                .unwrap_or_default()
        })
    }

    fn node_name(&self, nid: i32) -> String {
        self.with_node_or(nid, String::new(), |n| match &n.data {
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
    }

    fn namespace_uri(&self, nid: i32) -> Option<String> {
        self.with_node_or(nid, None, |n| {
            n.as_element().map(|name| name.ns.as_str().to_string())
        })
    }

    fn tag_name_for_doc(&self, nid: i32, doc_is_html: bool) -> String {
        self.with_node_or(nid, String::new(), |n| {
            let Some(name) = n.as_element() else {
                return String::new();
            };
            if doc_is_html && name.ns == diting_html5ever::ns!(html) {
                name.local.as_str().to_ascii_uppercase()
            } else {
                name.local.as_str().to_string()
            }
        })
    }

    fn wrap_meta(&self, nid: i32) -> DomWrapMeta {
        self.with_node_or(nid, DomWrapMeta::default(), |n| match &n.data {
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
    }

    fn get_attribute(&self, nid: i32, name: &str) -> Option<String> {
        self.with_node_or(nid, None, |n| n.get_attribute(name).map(str::to_string))
    }

    fn has_attribute(&self, nid: i32, name: &str) -> bool {
        self.with_node_or(nid, false, |n| n.get_attribute(name).is_some())
    }

    fn attributes_info(&self, nid: i32) -> Vec<DomAttrRow> {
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

    fn attribute_count(&self, nid: i32) -> usize {
        self.with_node_or(nid, 0, |n| n.attrs().map_or(0, |a| a.len()))
    }

    fn attribute_at(&self, nid: i32, idx: usize) -> Option<DomAttrRow> {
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

    fn attribute_by_qname(&self, nid: i32, qname: &str) -> Option<DomAttrRow> {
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

    fn text_content(&self, nid: i32) -> String {
        self.with_nid_or(nid, String::new(), |_, dom, id| dom.text_content(id))
    }

    fn get_element_by_id(&self, id: &str) -> i32 {
        self.with_dom_or(-1, |_, dom| {
            dom.get_element_by_id(id).map_or(-1, |n| n.raw() as i32)
        })
    }

    fn document_url(&self) -> String {
        self.shared.borrow().document.url().to_string()
    }

    fn document_is_quirks(&self) -> bool {
        self.with_dom_or(false, |_, dom| dom.is_quirks())
    }

    fn create_element(&self, name: &str, ns: &str) -> i32 {
        super::dom::create_element_shared(&self.shared, name, ns)
    }

    fn create_known_html_element(&self, tag_id: u8) -> i32 {
        super::dom::create_known_html_element_shared(&self.shared, tag_id)
    }

    fn create_text_node(&self, data: &str) -> i32 {
        self.with_dom_or(-1, |_, dom| {
            dom.new_node(NodeData::Text {
                contents: data.to_string(),
            })
            .raw() as i32
        })
    }

    fn create_comment_node(&self, data: &str) -> i32 {
        self.with_dom_or(-1, |_, dom| {
            dom.new_node(NodeData::Comment {
                contents: data.to_string(),
            })
            .raw() as i32
        })
    }

    fn create_document_fragment(&self) -> i32 {
        self.with_dom_or(-1, |_, dom| {
            dom.new_node(NodeData::DocumentFragment).raw() as i32
        })
    }

    fn set_attribute(&self, nid: i32, name: &str, value: &str, ns: &str) -> DomAttrWrite {
        self.bump_mutation_epoch();
        convert_attr_write(super::dom::set_attribute_shared(
            &self.shared,
            nid,
            name,
            value,
            ns,
        ))
    }

    fn remove_attribute(&self, nid: i32, name: &str, has_ns: bool, ns: &str) -> DomAttrWrite {
        self.bump_mutation_epoch();
        convert_attr_write(super::dom::remove_attribute_shared(
            &self.shared,
            nid,
            name,
            has_ns,
            ns,
        ))
    }

    fn set_text_content(&self, nid: i32, text: &str) -> bool {
        self.bump_mutation_epoch();
        super::dom::set_text_content_shared(&self.shared, nid, text)
    }

    fn set_element_text_fast(&self, nid: i32, text: &str) -> bool {
        self.set_element_text_fast_checked(nid, text, &|_| true)
    }

    fn set_element_text_fast_checked(
        &self,
        nid: i32,
        text: &str,
        is_live: &dyn Fn(i32) -> bool,
    ) -> bool {
        let ok = self.with_nid_or(nid, false, |gs, dom, id| {
            super::dom_cmds::set_element_text_fast_checked_impl(gs, dom, id, text, is_live)
        });
        if ok {
            self.bump_mutation_epoch();
        }
        ok
    }

    fn has_css_anim_or_transition(&self) -> bool {
        self.with_dom_or(true, |gs, dom| {
            if dom.stylesheet_elem_count() > 0
                || dom.has_inline_style()
                || dom.has_shadow_roots()
                || !gs.ext_sheets.borrow().is_empty()
            {
                return true;
            }
            #[cfg(feature = "screenshot")]
            if !gs.css_transitions.borrow().is_empty() {
                return true;
            }
            false
        })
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
        self.with_nid_or(root, false, |_, dom, nid| {
            let Some(node) = dom.get_node(nid) else {
                return false;
            };
            if node.parent.is_some() || nid == dom.document() || dom.is_shadow_root(nid) {
                return false;
            }
            dom.remove(nid);
            true
        })
    }

    fn scan_append(&self, parent: i32, child: i32, batch: bool) -> DomScanPayload {
        self.bump_mutation_epoch();
        convert_scan_payload(super::dom_cmds_scan::scan_append_shared(
            &self.shared,
            parent,
            child,
            batch,
        ))
    }

    fn scan_insert_before(&self, new_node: i32, ref_node: i32, batch: bool) -> DomScanPayload {
        self.bump_mutation_epoch();
        convert_scan_payload(super::dom_cmds_scan::scan_insert_before_shared(
            &self.shared,
            new_node,
            ref_node,
            batch,
        ))
    }

    fn scan_remove(&self, child: i32, expected_parent: i32, batch: bool) -> Option<DomScanPayload> {
        let res =
            super::dom_cmds_scan::scan_remove_shared(&self.shared, child, expected_parent, batch)
                .map(convert_scan_payload);
        if res.is_some() {
            self.bump_mutation_epoch();
        }
        res
    }

    fn scan_subtree(&self, nid: i32) -> DomScanPayload {
        convert_scan_payload(super::dom_cmds_scan::scan_subtree_shared(&self.shared, nid))
    }

    fn append_fragment_bulk(&self, parent: i32, frag: i32) -> Option<DomBulkInsertResult> {
        let res = super::dom_cmds_scan::append_fragment_bulk_shared(&self.shared, parent, frag)?;
        if res.moved_any {
            self.bump_mutation_epoch();
        }
        Some(res)
    }

    fn append_child_detached_fast(&self, parent: i32, child: i32, allow_reparent: bool) -> bool {
        let ok = super::dom_cmds_scan::append_child_detached_fast_shared(
            &self.shared,
            parent,
            child,
            allow_reparent,
        );
        if ok {
            self.bump_mutation_epoch();
        }
        ok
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
            self.with_nid_or(nid, String::new(), |gs, dom, id| {
                super::dom_style_snap::computed_style_prop_str(gs, dom, id, arg2)
            })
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
            self.with_nid_or(nid, "null".to_string(), |gs, dom, id| {
                super::dom_style_snap::computed_style_snapshot_json(gs, dom, id, arg2)
            })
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
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::dom_style::layout_rect_vals(gs, dom, id)
                    .map(|[x, y, w, h]| [f64::from(x), f64::from(y), f64::from(w), f64::from(h)])
            })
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
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::dom_style::client_offset_geom_vals(gs, dom, Some(id), arg2)
            })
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
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::dom_style::viewport_bars_vals(gs, dom, Some(id), arg2)
            })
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
            self.with_nid_or(nid, None, |gs, dom, id| {
                super::dom_style::scroll_extent_vals(gs, dom, Some(id), arg2)
            })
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
            self.with_dom_or(None, super::dom_style::implicit_root_viewport_vals)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            None
        }
    }

    fn css_zoom(&self, nid: i32) -> f64 {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, 1.0, super::dom_style_snap::css_zoom_val)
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

    // --- Typed Shadow / Tree / Subtree / Order queries (Wave 5C-1) ---
    fn shadow_root_of(&self, nid: i32) -> i32 {
        self.with_nid_or(nid, -1, |_, dom, id| {
            dom.shadow_root(id).map_or(-1, |r| r.raw() as i32)
        })
    }

    fn shadow_root_meta(&self, host_nid: i32) -> Option<DomShadowRootMeta> {
        self.with_nid_or(host_nid, None, |_, dom, id| {
            let root = dom.shadow_root(id)?;
            let is_closed = matches!(
                dom.shadow_root_info(root).map(|i| i.mode),
                Some(ShadowRootMode::Closed)
            );
            let flags = dom.shadow_root_flags(root);
            Some(DomShadowRootMeta {
                root_nid: root.raw() as i32,
                is_closed,
                delegates_focus: flags.delegates_focus,
                clonable: flags.clonable,
                serializable: flags.serializable,
                manual_slots: flags.manual_slots,
            })
        })
    }

    fn shadow_host_of(&self, nid: i32) -> i32 {
        self.with_nid_or(nid, -1, |_, dom, id| {
            dom.shadow_root_info(id).map_or(-1, |i| i.host.raw() as i32)
        })
    }

    fn tree_scope_root(&self, nid: i32) -> i32 {
        self.with_nid_or(nid, -1, |_, dom, id| {
            dom.tree_scope_root(id).map_or(-1, |r| r.raw() as i32)
        })
    }

    fn shadow_including_root(&self, nid: i32) -> i32 {
        self.with_nid_or(nid, -1, |_, dom, id| {
            dom.shadow_including_root(id).map_or(-1, |r| r.raw() as i32)
        })
    }

    fn shadow_including_elements(&self, root_nid: i32, filter: &str) -> Vec<i32> {
        self.with_dom_or(Vec::new(), |_, dom| {
            let root = if root_nid < 0 {
                dom.document()
            } else {
                NodeId::new(root_nid as u32)
            };
            super::dom_scan::shadow_including_elements_filtered(dom, root, filter)
                .into_iter()
                .map(|id| id.raw() as i32)
                .collect()
        })
    }

    fn node_root(&self, nid: i32) -> i32 {
        self.with_nid_or(nid, nid.max(0), |_, dom, mut cur| {
            while let Some(p) = dom.get_node(cur).and_then(|x| x.parent) {
                cur = p;
            }
            cur.raw() as i32
        })
    }

    fn compare_order(&self, a: i32, b: i32) -> i32 {
        self.with_dom_or(0, |_, dom| {
            let na = NodeId::new(a.max(0) as u32);
            let nb = NodeId::new(b.max(0) as u32);
            super::node_order::compare_node_order(dom, na, nb)
        })
    }

    fn next_in_subtree(&self, nid: i32, root: i32) -> i32 {
        if nid < 0 || root < 0 {
            return -1;
        }
        self.with_dom_or(-1, |_, dom| {
            dom.next_in_subtree(NodeId::new(root as u32), NodeId::new(nid as u32))
                .map_or(-1, |id| id.raw() as i32)
        })
    }

    fn prev_in_subtree(&self, nid: i32, root: i32) -> i32 {
        if nid < 0 || root < 0 {
            return -1;
        }
        self.with_dom_or(-1, |_, dom| {
            dom.prev_in_subtree(NodeId::new(root as u32), NodeId::new(nid as u32))
                .map_or(-1, |id| id.raw() as i32)
        })
    }

    fn next_after_subtree(&self, nid: i32, root: i32) -> i32 {
        if nid < 0 || root < 0 {
            return -1;
        }
        self.with_dom_or(-1, |_, dom| {
            dom.next_after_subtree(NodeId::new(root as u32), NodeId::new(nid as u32))
                .map_or(-1, |id| id.raw() as i32)
        })
    }

    fn element_children(&self, nid: i32) -> Vec<i32> {
        self.with_nid_or(nid, Vec::new(), |_, dom, id| {
            dom.children(id)
                .into_iter()
                .filter(|cid| dom.get_node(*cid).is_some_and(|n| n.is_element()))
                .map(|cid| cid.raw() as i32)
                .collect()
        })
    }

    fn element_nav(&self, nid: i32, kind: i32) -> i32 {
        let default = if matches!(kind, 0 | 3) { 0 } else { -1 };
        self.with_nid_or(nid, default, |_, dom, id| match kind {
            0 => dom.child_element_count(id) as i32,
            1 => dom.first_element_child(id).map_or(-1, |n| n.raw() as i32),
            2 => dom.last_element_child(id).map_or(-1, |n| n.raw() as i32),
            3 => i32::from(dom.has_element_child(id)),
            4 => dom.next_element_sibling(id).map_or(-1, |n| n.raw() as i32),
            5 => dom.prev_element_sibling(id).map_or(-1, |n| n.raw() as i32),
            _ => default,
        })
    }

    // --- Typed Attributes / Cloning / Template / Doctype / HTML ---
    fn attribute_names(&self, nid: i32) -> Vec<String> {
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

    fn clone_node(&self, nid: i32, deep: bool) -> i32 {
        self.with_nid_or(nid, -1, |gs, dom, source| {
            match dom.clone_node(source, deep) {
                Some(cloned) => {
                    super::script_start::propagate_script_start_state(
                        dom,
                        source,
                        cloned,
                        &gs.already_started_scripts,
                    );
                    cloned.raw() as i32
                }
                None => -1,
            }
        })
    }

    fn template_contents(&self, nid: i32) -> i32 {
        self.with_nid_or(nid, -1, |_, dom, id| {
            dom.template_contents(id).map_or(-1, |c| c.raw() as i32)
        })
    }

    fn doctype_info(&self, nid: i32) -> Option<(String, String, String)> {
        self.with_node_or(nid, None, |n| match &n.data {
            NodeData::Doctype {
                name,
                public_id,
                system_id,
            } => Some((name.clone(), public_id.clone(), system_id.clone())),
            _ => None,
        })
    }

    fn inner_html(&self, nid: i32) -> String {
        self.with_nid_or(nid, String::new(), |_, dom, id| dom.inner_html(id))
    }

    fn outer_html(&self, nid: i32) -> String {
        self.with_nid_or(nid, String::new(), |_, dom, id| dom.outer_html(id))
    }

    fn get_html(
        &self,
        nid: i32,
        serializable_shadow_roots: bool,
        shadow_root_nids: &[i32],
    ) -> String {
        self.with_nid_or(nid, String::new(), |_, dom, id| {
            let explicit: Vec<NodeId> = shadow_root_nids
                .iter()
                .filter(|&&n| n >= 0)
                .map(|&n| NodeId::new(n as u32))
                .collect();
            dom.get_html(id, serializable_shadow_roots, &explicit)
        })
    }

    fn set_inner_html(&self, nid: i32, html: &str, allow_dsd: bool) -> DomHtmlWrite {
        if nid < 0 {
            return DomHtmlWrite::default();
        }
        let target = NodeId::new(nid as u32);
        let out = self.with_dom_or(DomHtmlWrite::default(), |gs, dom| {
            Self::drop_layout_for_nid(gs, dom, target);
            let (nd, sc) =
                super::dom_cmds::set_inner_html_impl(gs, dom, target, html, allow_dsd, None);
            DomHtmlWrite { nd, sc }
        });
        self.bump_mutation_epoch();
        out
    }

    // --- Typed Document metadata / Write stream / Script / State ---
    fn create_document(&self) -> i32 {
        self.with_dom_or(-1, |_, dom| dom.new_node(NodeData::Document).raw() as i32)
    }

    fn document_node_id(&self) -> i32 {
        self.with_dom_or(-1, |_, dom| dom.document().raw() as i32)
    }

    fn document_element(&self) -> i32 {
        self.with_dom_or(-1, |_, dom| {
            for cid in dom.children(dom.document()) {
                if let Some(n) = dom.get_node(cid) {
                    if n.as_element()
                        .is_some_and(|name| name.local.as_str() == "html")
                    {
                        return cid.raw() as i32;
                    }
                }
            }
            -1
        })
    }

    fn document_referrer(&self) -> String {
        self.shared.borrow().document.referrer()
    }

    fn document_base_url(&self) -> String {
        let gs = self.shared.borrow();
        match &gs.dom {
            Some(dom) => super::dom_cmds::document_base_url_impl(&gs, dom),
            None => gs.document.url(),
        }
    }

    fn document_encoding(&self) -> String {
        self.shared.borrow().document.encoding()
    }

    fn document_content_type(&self) -> String {
        self.shared.borrow().document.content_type()
    }

    fn set_document_title(&self, title: &str) {
        self.shared.borrow().document.set_title(title);
    }

    fn document_write(&self, html: &str) -> Vec<(i32, i32)> {
        self.with_dom_or(Vec::new(), |gs, dom| {
            gs.pending_write_nav.set(true);
            let mut slot = gs.write_stream.borrow_mut();
            let stream = slot.get_or_insert_with(crate::write_stream::DocumentWriteStream::new);
            stream
                .write(html, dom)
                .iter()
                .map(|p| {
                    (
                        p.parent.map_or(0, |id| id.raw() as i32),
                        p.node.raw() as i32,
                    )
                })
                .collect()
        })
    }

    fn document_write_reset(&self) {
        {
            let gs = self.shared.borrow();
            #[cfg(feature = "screenshot")]
            gs.drop_layout();
            gs.pending_write_nav.set(true);
            *gs.write_stream.borrow_mut() = None;
        }
        self.bump_mutation_epoch();
    }

    fn current_script_nid(&self) -> i32 {
        let gs = self.shared.borrow();
        let slot = *gs.current_script.borrow();
        slot as i32
    }

    fn mark_script_started(&self, nid: i32) -> bool {
        self.with_nid_or(nid, false, |gs, dom, id| {
            if !super::script_start::node_is_script(dom, id) {
                return false;
            }
            gs.already_started_scripts.borrow_mut().insert(id);
            true
        })
    }

    // --- Typed Named Access ---
    fn named_lookup(&self, name: &str) -> Vec<i32> {
        self.with_dom_or(Vec::new(), |gs, dom| {
            let mut reg = gs.named_reg.borrow_mut();
            reg.ensure_primed(dom);
            reg.lookup(dom, name, false)
                .into_iter()
                .map(|(n, _)| n.raw() as i32)
                .collect()
        })
    }

    fn named_lookup_ex(&self, name: &str, doc: bool) -> Vec<(i32, bool)> {
        self.with_dom_or(Vec::new(), |gs, dom| {
            let mut reg = gs.named_reg.borrow_mut();
            reg.ensure_primed(dom);
            reg.lookup(dom, name, doc)
                .into_iter()
                .map(|(n, via)| (n.raw() as i32, via == "name"))
                .collect()
        })
    }

    fn named_prime(&self) -> (Vec<String>, Vec<String>) {
        self.with_dom_or((Vec::new(), Vec::new()), |gs, dom| {
            let mut reg = gs.named_reg.borrow_mut();
            reg.ensure_primed(dom);
            (reg.all_window_names(dom), reg.all_document_names(dom))
        })
    }

    fn named_resolve_batch(&self, names: &[String]) -> Vec<DomNamedBatchItem> {
        self.with_dom_or(Vec::new(), |gs, dom| {
            let mut reg = gs.named_reg.borrow_mut();
            reg.ensure_primed(dom);
            names
                .iter()
                .map(|name| {
                    let has_window = !reg.lookup(dom, name, false).is_empty();
                    let doc_matches = reg
                        .lookup(dom, name, true)
                        .into_iter()
                        .map(|(nid, via)| (nid.raw() as i32, via == "name"))
                        .collect();
                    DomNamedBatchItem {
                        has_window,
                        doc_matches,
                    }
                })
                .collect()
        })
    }

    // --- Typed Live / Popover / Focus state ---
    fn set_live_value(&self, nid: i32, value: &str) {
        self.with_nid_or(nid, (), |gs, dom, id| {
            Self::drop_layout_for_nid(gs, dom, id);
            dom.with_node_mut(id, |n| n.set_live_value(value.to_string()));
            dom.note_live_change();
        });
    }

    fn set_popover_open(&self, nid: i32, open: bool) {
        self.with_nid_or(nid, (), |gs, dom, id| {
            Self::drop_layout_for_nid(gs, dom, id);
            dom.set_popover_open(id, open);
            dom.note_live_change();
        });
    }

    fn focus_state(&self) -> (i32, bool, bool) {
        self.with_dom_or((-1, false, true), |_, dom| {
            let focused = dom.focused_node();
            let fid = focused.map_or(-1, |n| n.index() as i32);
            let vis = focused.is_some_and(|n| dom.is_focus_visible(n));
            (fid, vis, dom.last_input_was_keyboard())
        })
    }

    fn set_focus_visible(&self, nid: i32, focused: bool, visible: bool, was_kbd: i32) {
        self.with_dom_or((), |gs, dom| {
            super::dom_state::set_focus_visible_impl(gs, dom, nid, focused, visible, was_kbd);
        });
        self.bump_mutation_epoch();
    }

    // --- Typed Custom Elements state ---
    fn ce_registry_alloc(&self) -> u32 {
        let gs = self.shared.borrow();
        let id = gs.ce_next_registry.get();
        gs.ce_next_registry.set(id + 1);
        id
    }

    fn ce_define_observed(&self, rid: u32, name: &str, observed: &[String]) {
        let gs = self.shared.borrow();
        gs.ce_observed
            .borrow_mut()
            .entry(rid)
            .or_default()
            .insert(name.to_string(), observed.to_vec());
    }

    fn ce_query(&self, nid: i32) -> (bool, bool, u32) {
        if nid < 0 {
            return (false, false, 0);
        }
        let gs = self.shared.borrow();
        let st = gs
            .ce_state
            .borrow()
            .get(&NodeId::new(nid as u32))
            .copied()
            .unwrap_or_default();
        (st.upgraded, st.connected, st.registry)
    }

    fn ce_mark(&self, nid: i32, upgraded: bool, connected: bool, rid: Option<u32>) {
        self.with_nid_or(nid, (), |gs, dom, id| {
            super::dom_cmds::ce_mark_impl(gs, dom, id, upgraded, connected, rid);
        });
        self.bump_mutation_epoch();
    }

    fn ce_bind(&self, nid: i32, rid: u32) {
        if nid < 0 {
            return;
        }
        let gs = self.shared.borrow();
        gs.ce_node_reg
            .borrow_mut()
            .insert(NodeId::new(nid as u32), rid);
    }

    fn ce_bind_query(&self, nid: i32) -> i64 {
        if nid < 0 {
            return -1;
        }
        let gs = self.shared.borrow();
        let out = gs
            .ce_node_reg
            .borrow()
            .get(&NodeId::new(nid as u32))
            .copied()
            .map_or(-1, i64::from);
        out
    }

    fn ce_upgrade_attrs(&self, nid: i32) -> Vec<(String, String, Option<String>)> {
        self.with_nid_or(nid, Vec::new(), |gs, dom, id| {
            super::dom_cmds::ce_upgrade_attrs_impl(gs, dom, id)
        })
    }

    // --- Typed CSS custom & registered properties ---
    fn dom_custom_prop(&self, nid: i32, name: &str) -> String {
        self.dom_custom_prop_for(nid, "", name)
    }

    fn dom_custom_props_all(&self, nid: i32) -> Vec<(String, String)> {
        self.dom_custom_props_all_for(nid, "")
    }

    fn dom_custom_prop_for(&self, nid: i32, arg2: &str, name: &str) -> String {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, String::new(), |gs, dom, id| {
                super::dom_style::dom_custom_prop_for_impl(gs, dom, id, arg2, name)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2, name);
            String::new()
        }
    }

    fn dom_custom_props_all_for(&self, nid: i32, arg2: &str) -> Vec<(String, String)> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, Vec::new(), |gs, dom, id| {
                super::dom_style::dom_custom_props_all_for_impl(gs, dom, id, arg2)
            })
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = (nid, arg2);
            Vec::new()
        }
    }

    fn registered_prop_info(&self, name: &str) -> Option<(String, bool, String)> {
        let gs = self.shared.borrow();
        super::dom_style::registered_prop_info_impl(&gs, name)
    }

    fn registered_prop_names(&self) -> Vec<String> {
        let gs = self.shared.borrow();
        super::dom_style::registered_prop_names_impl(&gs)
    }

    fn local_geom(&self, nid: i32) -> Option<[f64; 10]> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, super::dom_style::local_geom_vals)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = nid;
            None
        }
    }

    fn inner_text(&self, nid: i32) -> Option<String> {
        #[cfg(feature = "screenshot")]
        {
            self.with_nid_or(nid, None, super::inner_text::inner_text_native)
        }
        #[cfg(not(feature = "screenshot"))]
        {
            let _ = nid;
            None
        }
    }

    fn assigned_nodes(&self, nid: i32) -> Option<Vec<i32>> {
        self.with_nid_or(nid, None, |_, dom, id| {
            dom.assigned_nodes(id)
                .map(|ids| ids.into_iter().map(|n| n.raw() as i32).collect())
        })
    }

    fn push_script_ctx(&self, base_url: &str, nonce: &str) {
        let gs = self.shared.borrow();
        crate::module_loader::script_ctx_push(&gs.import_map, base_url, nonce);
    }

    fn pop_script_ctx(&self) {
        let gs = self.shared.borrow();
        crate::module_loader::script_ctx_pop(&gs.import_map);
    }

    fn register_script_ctx(&self, url: &str, base_url: &str, nonce: &str) {
        let gs = self.shared.borrow();
        crate::module_loader::script_ctx_reg(&gs.import_map, url, base_url, nonce);
    }

    fn mo_new(&self) -> i32 {
        super::mo::mo_new(&self.shared.borrow())
    }

    fn mo_observe(&self, moid: u32, target: u32, opts: DomMoObserve) -> i32 {
        super::mo::mo_observe(&self.shared.borrow(), moid, target, opts)
    }

    fn mo_disconnect(&self, moid: u32) -> i32 {
        super::mo::mo_disconnect(&self.shared.borrow(), moid)
    }

    fn mo_notify(
        &self,
        kind: &str,
        target: u32,
        added: &[i32],
        removed: &[i32],
        attr_name: Option<&str>,
        old_value: Option<&str>,
        prev: i32,
        next: i32,
    ) -> bool {
        super::mo::mo_notify(
            &self.shared.borrow(),
            kind,
            target,
            added,
            removed,
            attr_name,
            old_value,
            prev,
            next,
        )
    }

    fn mo_flush_drain(&self) -> Vec<DomMoBatch> {
        super::mo::mo_flush_drain(&self.shared.borrow())
    }

    fn mo_take_records(&self, moid: u32) -> Vec<DomMoRecord> {
        super::mo::mo_take_records(&self.shared.borrow(), moid)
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
        let script = r#"
        async () => {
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

        let script = r#"
        async () => {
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

    #[tokio::test(flavor = "current_thread")]
    async fn wave5a_native_nodelist_and_bulk_fragment_contracts() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            "<!doctype html><html><body><div id='root'></div><label for='i1'>L</label><input id='i1' name='n1'></body></html>",
        ));
        rt.set_url("https://example.com/");
        let script = r#"
        async () => {
            'use strict';
            const root = document.getElementById('root');
            const nl = root.childNodes;
            const sameIdentity = (root.childNodes === nl);
            const isInst = nl instanceof NodeList;
            const tagStr = Object.prototype.toString.call(nl);

            // Empty NodeList checks
            const emptyLen = nl.length;
            const emptyIn0 = 0 in nl;
            const emptyKeys = Object.keys(nl);

            // Bulk append 200 divs (including one with id for named-access delta)
            const frag = document.createDocumentFragment();
            for (let i = 0; i < 200; i++) {
                const d = document.createElement('div');
                d.className = 'c' + i;
                d.setAttribute('data-i', String(i));
                d.textContent = 't' + i;
                if (i === 5) d.id = 'bulkHit5';
                frag.appendChild(d);
            }
            const retFrag = root.appendChild(frag);
            const fragEmptyAfter = frag.childNodes.length === 0;
            const lenAfter = nl.length;
            const namedHit = document.getElementById('bulkHit5') === nl[5] && window.bulkHit5 === nl[5];

            // Indexed access, item(), in, Object.keys, GOPD, iterators
            const item0Match = nl.item(0) === nl[0] && nl[0].textContent === 't0';
            const itemOob = nl.item(999) === null && nl[999] === undefined;
            const in0 = 0 in nl;
            const in200 = 200 in nl;
            const keysLen = Object.keys(nl).length;
            const d0 = Object.getOwnPropertyDescriptor(nl, '0');
            const d0Ok = d0 && d0.value === nl[0] && d0.writable === false && d0.enumerable === true && d0.configurable === true;
            const dOob = Object.getOwnPropertyDescriptor(nl, '999') === undefined;
            let forOfCount = 0;
            for (const x of nl) { if (x.nodeType === 1) forOfCount++; }
            let forEachCount = 0;
            nl.forEach((x, idx) => { if (x === nl[idx]) forEachCount++; });
            const keysIter = [...nl.keys()].length;
            const valsIter = [...nl.values()].length;
            const entsIter = [...nl.entries()][1][0] === 1 && [...nl.entries()][1][1] === nl[1];

            // Strict mode mutation rejections + Reflect false returns
            let setThrew = false;
            try { nl[0] = document.createElement('span'); } catch (e) { setThrew = e instanceof TypeError; }
            let defThrew = false;
            try { Object.defineProperty(nl, '0', { value: 1 }); } catch (e) { defThrew = e instanceof TypeError; }
            let delThrew = false;
            try { delete nl[0]; } catch (e) { delThrew = e instanceof TypeError; }
            const reflSet = Reflect.set(nl, 0, 1);
            const reflDef = Reflect.defineProperty(nl, 0, { value: 1 });
            const reflDel = Reflect.deleteProperty(nl, 0);

            // Live labels & getElementsByName NodeLists
            const i1 = document.getElementById('i1');
            const labelsOk = i1.labels instanceof NodeList && i1.labels.length === 1 && i1.labels[0].tagName === 'LABEL';
            const byName = document.getElementsByName('n1');
            const byNameOk = byName instanceof NodeList && byName.length === 1 && byName[0] === i1;

            // Tag/nodeType fast paths across HTML, prefixed HTML NS, SVG, Text, Comment, XML doc
            const div0 = nl[0];
            const prefHtml = document.createElementNS('http://www.w3.org/1999/xhtml', 'x:div');
            const svgEl = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
            const txt = document.createTextNode('hi');
            const cmt = document.createComment('c');
            const xmlDoc = document.implementation.createDocument(null, 'root', null);
            const xmlDiv = xmlDoc.createElementNS('http://www.w3.org/1999/xhtml', 'div');
            const tagsOk = div0.tagName === 'DIV' && div0.nodeName === 'DIV' && div0.localName === 'div' && div0.nodeType === 1
                && prefHtml.tagName === 'X:DIV' && prefHtml.localName === 'div'
                && svgEl.tagName === 'svg' && svgEl.nodeType === 1
                && txt.nodeType === 3 && txt.nodeName === '#text'
                && cmt.nodeType === 8 && cmt.nodeName === '#comment'
                && xmlDiv.tagName === 'div' && xmlDiv.localName === 'div';

            // MutationObserver bail-out on fragment bulk insert
            const moAdded = [];
            const mo = new MutationObserver(recs => {
                for (const r of recs) moAdded.push(r.addedNodes.length);
            });
            mo.observe(root, { childList: true });
            const f2 = document.createDocumentFragment();
            f2.appendChild(document.createElement('span'));
            f2.appendChild(document.createElement('p'));
            root.appendChild(f2);
            await Promise.resolve();
            mo.disconnect();

            // Script bail-out on fragment bulk insert
            window.__fragScriptRan = 0;
            const f3 = document.createDocumentFragment();
            const sc = document.createElement('script');
            sc.textContent = 'window.__fragScriptRan = 42;';
            f3.appendChild(sc);
            root.appendChild(f3);

            // Hierarchy cycle check on fragment bulk insert
            let cycleThrew = false;
            try {
                const f4 = document.createDocumentFragment();
                const outer = document.createElement('div');
                const inner = document.createElement('div');
                outer.appendChild(inner);
                f4.appendChild(outer);
                inner.appendChild(f4);
            } catch (e) {
                cycleThrew = e.name === 'HierarchyRequestError';
            }

            // Text nodeValue setter still works through nodelevel fast path
            txt.nodeValue = 'updated';
            div0.nodeValue = 'ignored';

            return {
                sameIdentity, isInst, tagStr, emptyLen, emptyIn0, emptyKeysLen: emptyKeys.length,
                retFragEq: retFrag === frag, fragEmptyAfter, lenAfter, namedHit,
                item0Match, itemOob, in0, in200, keysLen, d0Ok, dOob,
                forOfCount, forEachCount, keysIter, valsIter, entsIter,
                setThrew, defThrew, delThrew, reflSet, reflDef, reflDel,
                labelsOk, byNameOk, tagsOk, moAdded,
                fragScriptRan: window.__fragScriptRan, cycleThrew,
                txtVal: txt.nodeValue, div0Val: div0.nodeValue,
            };
        }"#;
        let res = rt
            .call_function_on_remote(script, None, &[], true, true)
            .await
            .unwrap();
        let v = res.value.unwrap();
        assert_eq!(v["sameIdentity"], true, "{v}");
        assert_eq!(v["isInst"], true, "{v}");
        assert_eq!(v["tagStr"], "[object NodeList]", "{v}");
        assert_eq!(v["emptyLen"], 0, "{v}");
        assert_eq!(v["emptyIn0"], false, "{v}");
        assert_eq!(v["emptyKeysLen"], 0, "{v}");
        assert_eq!(v["retFragEq"], true, "{v}");
        assert_eq!(v["fragEmptyAfter"], true, "{v}");
        assert_eq!(v["lenAfter"], 200, "{v}");
        assert_eq!(v["namedHit"], true, "{v}");
        assert_eq!(v["item0Match"], true, "{v}");
        assert_eq!(v["itemOob"], true, "{v}");
        assert_eq!(v["in0"], true, "{v}");
        assert_eq!(v["in200"], false, "{v}");
        assert_eq!(v["keysLen"], 200, "{v}");
        assert_eq!(v["d0Ok"], true, "{v}");
        assert_eq!(v["dOob"], true, "{v}");
        assert_eq!(v["forOfCount"], 200, "{v}");
        assert_eq!(v["forEachCount"], 200, "{v}");
        assert_eq!(v["keysIter"], 200, "{v}");
        assert_eq!(v["valsIter"], 200, "{v}");
        assert_eq!(v["entsIter"], true, "{v}");
        assert_eq!(v["setThrew"], true, "{v}");
        assert_eq!(v["defThrew"], true, "{v}");
        assert_eq!(v["delThrew"], true, "{v}");
        assert_eq!(v["reflSet"], false, "{v}");
        assert_eq!(v["reflDef"], false, "{v}");
        assert_eq!(v["reflDel"], false, "{v}");
        assert_eq!(v["labelsOk"], true, "{v}");
        assert_eq!(v["byNameOk"], true, "{v}");
        assert_eq!(v["tagsOk"], true, "{v}");
        assert_eq!(v["moAdded"], serde_json::json!([2]), "{v}");
        assert_eq!(v["fragScriptRan"], 42, "{v}");
        assert_eq!(v["cycleThrew"], true, "{v}");
        assert_eq!(v["txtVal"], "updated", "{v}");
        assert_eq!(v["div0Val"], serde_json::Value::Null, "{v}");
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore]
    async fn wave5a_dom_hotpath_microbench() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            "<!doctype html><html><body><div id='root'></div></body></html>",
        ));
        rt.set_url("https://example.com/");
        let script = r#"
        () => {
            function bench(rounds, fn) {
                const samples = [];
                for (let r = 0; r < rounds; r++) {
                    const t0 = performance.now();
                    fn();
                    samples.push(performance.now() - t0);
                }
                samples.sort((a, b) => a - b);
                return Number(samples[Math.floor(samples.length / 2)].toFixed(3));
            }
            const root = document.getElementById('root');
            const N = 1500;
            let divs = [];
            let frag;

            // Warmup
            for (let w = 0; w < 2; w++) {
                root.textContent = '';
                frag = document.createDocumentFragment();
                for (let i = 0; i < 200; i++) {
                    const d = document.createElement('div');
                    d.className = 'card';
                    d.setAttribute('data-id', String(i));
                    d.textContent = 'item ' + i;
                    frag.appendChild(d);
                }
                root.appendChild(frag);
            }

            const createElement_1500 = bench(7, () => {
                divs = new Array(N);
                for (let i = 0; i < N; i++) divs[i] = document.createElement('div');
            });
            const className_1500 = bench(7, () => {
                for (let i = 0; i < N; i++) divs[i].className = 'card item-' + i;
            });
            const setAttribute_1500 = bench(7, () => {
                for (let i = 0; i < N; i++) divs[i].setAttribute('data-id', String(i));
            });
            const textContent_1500 = bench(7, () => {
                for (let i = 0; i < N; i++) divs[i].textContent = 'item ' + i;
            });
            const frag_append_samples = [];
            for (let r = 0; r < 7; r++) {
                const ds = new Array(N);
                for (let i = 0; i < N; i++) {
                    const d = document.createElement('div');
                    d.textContent = 'item ' + i;
                    ds[i] = d;
                }
                const f = document.createDocumentFragment();
                const t0 = performance.now();
                for (let i = 0; i < N; i++) f.appendChild(ds[i]);
                frag_append_samples.push(performance.now() - t0);
            }
            frag_append_samples.sort((a, b) => a - b);
            const frag_append_1500 = Number(frag_append_samples[3].toFixed(3));
            const root_appendFrag = bench(7, () => {
                root.textContent = '';
                frag = document.createDocumentFragment();
                for (let i = 0; i < N; i++) {
                    const d = document.createElement('div');
                    frag.appendChild(d);
                }
                const t0 = performance.now();
                root.appendChild(frag);
                return performance.now() - t0;
            });
            // Measure root_appendFrag net directly:
            const root_appendFrag_samples = [];
            for (let r = 0; r < 7; r++) {
                root.textContent = '';
                const f = document.createDocumentFragment();
                for (let i = 0; i < N; i++) {
                    const d = document.createElement('div');
                    d.className = 'card';
                    d.textContent = 'item ' + i;
                    f.appendChild(d);
                }
                const t0 = performance.now();
                root.appendChild(f);
                root_appendFrag_samples.push(performance.now() - t0);
            }
            root_appendFrag_samples.sort((a, b) => a - b);
            const root_appendFrag_net = Number(root_appendFrag_samples[3].toFixed(3));

            // Fresh nodes for first-access childNodes_len_1500 + warm childNodes_len_1500
            const cn_first_samples = [];
            for (let r = 0; r < 7; r++) {
                const ds = new Array(N);
                for (let i = 0; i < N; i++) {
                    const d = document.createElement('div');
                    d.textContent = 'x';
                    ds[i] = d;
                }
                let s = 0;
                const t0 = performance.now();
                for (let i = 0; i < N; i++) s += ds[i].childNodes.length;
                cn_first_samples.push(performance.now() - t0);
                if (s !== N) throw new Error('bad s');
            }
            cn_first_samples.sort((a, b) => a - b);
            const childNodes_len_1500 = Number(cn_first_samples[3].toFixed(3));

            const kids = [];
            for (let c = root.firstChild; c; c = c.nextSibling) kids.push(c);
            const nextSibling_7500 = bench(7, () => {
                let n = 0;
                for (let k = 0; k < 5; k++) {
                    for (let c = root.firstChild; c; c = c.nextSibling) n++;
                }
                if (n !== 7500) throw new Error('bad ns ' + n);
            });
            const nodeType_7500 = bench(7, () => {
                let s = 0;
                for (let k = 0; k < 5; k++) {
                    for (let i = 0; i < N; i++) s += kids[i].nodeType;
                }
                if (s !== 7500) throw new Error('bad nt');
            });
            const tagName_7500 = bench(7, () => {
                let s = 0;
                for (let k = 0; k < 5; k++) {
                    for (let i = 0; i < N; i++) s += kids[i].tagName.length;
                }
                if (s !== 22500) throw new Error('bad tn');
            });
            return {
                childNodes_len_1500,
                root_appendFrag_net,
                frag_append_1500,
                className_1500,
                textContent_1500,
                setAttribute_1500,
                createElement_1500,
                nextSibling_7500,
                nodeType_7500,
                tagName_7500,
            };
        }"#;
        let res = rt
            .call_function_on_remote(script, None, &[], true, false)
            .await
            .unwrap();
        println!("WAVE5A_BENCH={}", res.value.unwrap());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn wave6a_fast_api_and_hotpath_edge_cases() {
        let mut rt = JsRuntime::new();
        rt.set_dom(diting_dom::parse_html(
            "<!doctype html><html><body><div id='root'></div></body></html>",
        ));
        rt.set_url("https://example.com/");
        let script = r#"
        async () => {
            'use strict';
            const root = document.getElementById('root');
            const el = document.createElement('div');
            root.appendChild(el);

            // Warm V8 TurboFan / Maglev Fast API ICs on all 7 fast bindings.
            function warmLoop(n) {
                let acc = 0;
                const nl = el.childNodes;
                for (let i = 0; i < n; i++) {
                    el.className = 'c-' + i;
                    el.setAttribute('data-k', 'v-' + i);
                    el.textContent = 't-' + i;
                    acc += el.nodeType;
                    acc += el.isConnected ? 1 : 0;
                    acc += el.hasAttribute('data-k') ? 1 : 0;
                    acc += nl.length;
                }
                return acc;
            }
            const warmAcc = warmLoop(4000);
            if (warmAcc !== 4000 * 4) throw new Error('warmAcc=' + warmAcc);

            // 1) setAttribute arity & non-string / UTF-8 / >256B values after JIT warmup
            let oneArgThrew = false;
            try { el.setAttribute('only-name'); } catch (e) { oneArgThrew = e instanceof TypeError; }
            if (!oneArgThrew) throw new Error('setAttribute 1-arg must throw TypeError');

            el.setAttribute('data-u', undefined);
            el.setAttribute('data-n', null);
            el.setAttribute('data-num', 42);
            const utf8Val = 'héllo-🌍-中文';
            const longVal = 'x'.repeat(400);
            el.setAttribute('data-utf8', utf8Val);
            el.setAttribute('data-long', longVal);
            if (el.getAttribute('data-u') !== 'undefined') throw new Error('attr undef');
            if (el.getAttribute('data-n') !== 'null') throw new Error('attr null');
            if (el.getAttribute('data-num') !== '42') throw new Error('attr num');
            if (el.getAttribute('data-utf8') !== utf8Val) throw new Error('attr utf8');
            if (el.getAttribute('data-long') !== longVal) throw new Error('attr long');
            if (!el.hasAttribute('data-utf8') || el.hasAttribute('data-missing')) {
                throw new Error('hasAttribute mismatch');
            }

            // 2) className edge cases (UTF-8, >256B, null/undefined/number/empty)
            el.className = utf8Val;
            if (el.className !== utf8Val) throw new Error('className utf8');
            el.className = longVal;
            if (el.className !== longVal) throw new Error('className long');
            el.className = null;
            if (el.className !== 'null') throw new Error('className null');
            el.className = '';
            if (el.className !== '') throw new Error('className empty');

            // 3) textContent edge cases + live Text wrapper preservation (must NOT mutate live wrapper)
            el.textContent = 'before';
            const liveText = el.firstChild;
            el.textContent = 'after';
            if (liveText.nodeValue !== 'before') throw new Error('live text mutated in place!');
            if (el.textContent !== 'after') throw new Error('textContent after');
            el.textContent = utf8Val;
            if (el.textContent !== utf8Val) throw new Error('textContent utf8');
            el.textContent = longVal;
            if (el.textContent !== longVal) throw new Error('textContent long');
            el.textContent = null;
            if (el.textContent !== '' || el.childNodes.length !== 0) throw new Error('textContent null');
            el.textContent = undefined;
            if (el.textContent !== '' || el.childNodes.length !== 0) throw new Error('textContent undef');

            // 4) MutationObserver must still see className, setAttribute, and textContent mutations
            const recs = [];
            const mo = new MutationObserver(list => {
                for (const r of list) recs.push(r.type + ':' + (r.attributeName || '') + ':' + (r.oldValue || ''));
            });
            el.className = 'old-c';
            el.textContent = 'old-t';
            mo.observe(el, { attributes: true, attributeOldValue: true, childList: true });
            el.className = 'new-c';
            el.setAttribute('data-mo', '1');
            el.textContent = 'new-t';
            await Promise.resolve();
            mo.disconnect();
            if (recs.length < 3 || !recs.some(r => r === 'attributes:class:old-c')
                || !recs.some(r => r.startsWith('attributes:data-mo:'))
                || !recs.some(r => r.startsWith('childList:'))) {
                throw new Error('MO missed fast mutation: ' + JSON.stringify(recs));
            }

            // 5) Non-DOM / wrong-internal-field / Proxy receivers on Fast API getters & methods
            //    (must never crash or misread non-DOM internal fields as packed DOM pointers).
            const ntGet = Object.getOwnPropertyDescriptor(Node.prototype, 'nodeType').get;
            const icGet = Object.getOwnPropertyDescriptor(Node.prototype, 'isConnected').get;
            const cnSet = Object.getOwnPropertyDescriptor(Element.prototype, 'className').set;
            const tcSet = Object.getOwnPropertyDescriptor(Node.prototype, 'textContent').set;
            const nlLenGet = Object.getOwnPropertyDescriptor(NodeList.prototype, 'length').get;
            const badReceivers = [
                {},
                Object.create(Node.prototype),
                Object.create(Element.prototype),
                Object.create(NodeList.prototype),
                new URL('https://example.com/'),
            ];
            for (const bad of badReceivers) {
                if (ntGet.call(bad) !== 0) throw new Error('bad nodeType');
                if (icGet.call(bad) !== false) throw new Error('bad isConnected');
                try { cnSet.call(bad, 'x'); } catch (_) {}
                try { tcSet.call(bad, 'x'); } catch (_) {}
                try { Element.prototype.setAttribute.call(bad, 'a', 'b'); } catch (_) {}
                try { Element.prototype.hasAttribute.call(bad, 'a'); } catch (_) {}
                let nlThrew = false;
                try { nlLenGet.call(bad); } catch (e) { nlThrew = e instanceof TypeError; }
                if (!nlThrew) throw new Error('NodeList.length on invalid receiver must throw TypeError');
            }
            // User Proxy does NOT forward internal slots (WebIDL) and must not crash;
            // platform Proxy (HTMLFormElement) MUST unwrap cleanly across all fast paths.
            const px = new Proxy(el, {});
            if (ntGet.call(px) !== 0 || icGet.call(px) !== false) {
                throw new Error('user Proxy unexpectedly bypassed internal slot check');
            }
            const form = document.createElement('form');
            root.appendChild(form);
            form.className = 'fc';
            form.setAttribute('data-f', '1');
            form.textContent = 'ft';
            if (form.nodeType !== 1 || form.isConnected !== true
                || !form.hasAttribute('data-f') || form.className !== 'fc'
                || form.textContent !== 'ft' || form.childNodes.length !== 1) {
                throw new Error('platform Proxy (form) failed');
            }
            const detached = document.createElement('span');
            if (detached.nodeType !== 1 || detached.isConnected !== false) {
                throw new Error('detached span check failed');
            }
            const txt = document.createTextNode('hi');
            const cmt = document.createComment('c');
            const frag = document.createDocumentFragment();
            if (txt.nodeType !== 3 || cmt.nodeType !== 8 || frag.nodeType !== 11 || document.nodeType !== 9) {
                throw new Error('leaf nodeType check failed');
            }

            // 6) O(1) child_count & childNodes.length accuracy across mutations
            const box = document.createElement('div');
            const bnl = box.childNodes;
            if (box.childNodes !== bnl || bnl.length !== 0) throw new Error('box empty');
            const a = document.createElement('p');
            const b = document.createElement('span');
            const c = document.createElement('em');
            box.appendChild(a);
            box.appendChild(b);
            box.insertBefore(c, b);
            if (bnl.length !== 3 || box.firstChild !== a || a.nextSibling !== c || c.nextSibling !== b) {
                throw new Error('box insertBefore');
            }
            box.removeChild(c);
            if (bnl.length !== 2) throw new Error('box removeChild');
            box.textContent = '';
            if (bnl.length !== 0) throw new Error('box clear');

            // 7) window.document fast getter identity
            if (window.document !== document) throw new Error('window.document mismatch');

            return 'OK';
        }"#;
        let res = rt
            .call_function_on_remote(script, None, &[], true, true)
            .await
            .unwrap();
        assert_eq!(res.value.unwrap(), serde_json::json!("OK"));
    }
}
