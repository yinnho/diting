//! Direct live form, focus, shadow, custom-element, and selector-state
//! operations over [`DirectDom`] (split out of `dom_direct.rs`).

use diting_dom::{AttachShadowError, NodeData, NodeId, ShadowRootFlags, ShadowRootMode};

use super::DirectDom;

impl<'a> DirectDom<'a> {
    pub(crate) fn hidden_nonce(self, nid: i32) -> Option<String> {
        (nid >= 0)
            .then(|| self.0.hidden_nonce(NodeId::new(nid as u32)))
            .flatten()
    }

    pub(crate) fn hide_nonce_if_present(self, nid: i32) {
        if nid >= 0 {
            self.0.hide_nonce_if_present(NodeId::new(nid as u32));
        }
    }

    pub(crate) fn hide_nonces_in_subtree(self, nid: i32) {
        if nid < 0 {
            return;
        }
        for desc in self.0.descendants(NodeId::new(nid as u32)) {
            self.0.hide_nonce_if_present(desc);
        }
    }

    pub(crate) fn parser_form_owner(self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        self.0
            .parser_form_owner(NodeId::new(nid as u32))
            .map(|id| id.raw() as i32)
            .unwrap_or(-1)
    }

    pub(crate) fn ancestor_local_name(self, nid: i32, local: &str) -> i32 {
        if nid < 0 {
            return -1;
        }
        let view = self.0.read_view();
        let mut cur = view.get(NodeId::new(nid as u32)).and_then(|n| n.parent);
        let cap = view.node_slot_count();
        let mut steps = 0usize;
        while let Some(id) = cur {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(n) = view.get(id) else {
                return -1;
            };
            if let NodeData::Element { name, .. } = &n.data
                && name.local.as_str() == local
            {
                return id.raw() as i32;
            }
            cur = n.parent;
        }
        -1
    }

    #[inline]
    pub(crate) fn get_live_value(self, nid: i32) -> Option<String> {
        self.with_node_or(nid, None, |n| n.live_value().map(str::to_string))
    }

    pub(crate) fn set_live_value(self, nid: i32, value: &str) -> Option<bool> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        let conn = self.0.is_connected(id);
        self.0
            .with_node_mut(id, |n| n.set_live_value(value.to_string()));
        self.0.note_live_change_for(id);
        Some(conn)
    }

    pub(crate) fn clear_live_value(self, nid: i32) -> Option<bool> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        let conn = self.0.is_connected(id);
        self.0.with_node_mut(id, |n| n.clear_live_value());
        self.0.note_live_change_for(id);
        Some(conn)
    }

    #[inline]
    pub(crate) fn get_live_checked(self, nid: i32) -> i32 {
        self.with_node_or(nid, -1, |n| match n.live_checked() {
            None => -1,
            Some(false) => 0,
            Some(true) => 1,
        })
    }

    pub(crate) fn set_live_checked(self, nid: i32, checked: bool) -> Option<bool> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        let conn = self.0.is_connected(id);
        self.0.with_node_mut(id, |n| n.set_live_checked(checked));
        self.0.note_live_change_for(id);
        Some(conn)
    }

    #[inline]
    pub(crate) fn get_live_indeterminate(self, nid: i32) -> bool {
        self.with_node_or(nid, false, |n| n.live_indeterminate())
    }

    pub(crate) fn set_live_indeterminate(self, nid: i32, indeterminate: bool) -> Option<bool> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        let conn = self.0.is_connected(id);
        self.0
            .with_node_mut(id, |n| n.set_live_indeterminate(indeterminate));
        self.0.note_live_change_for(id);
        Some(conn)
    }

    pub(crate) fn clear_live_state(self, nid: i32) -> Option<bool> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        let conn = self.0.is_connected(id);
        self.0.with_node_mut(id, |n| {
            if let NodeData::Element {
                live_value,
                live_checked,
                ..
            } = &mut n.data
            {
                *live_value = None;
                *live_checked = None;
            }
        });
        self.0.note_live_change_for(id);
        Some(conn)
    }

    pub(crate) fn set_popover_open(self, nid: i32, open: bool) -> Option<bool> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        let conn = self.0.is_connected(id);
        self.0.set_popover_open(id, open);
        self.0.note_live_change_for(id);
        Some(conn)
    }

    pub(crate) fn focus_state(self) -> (i32, bool, bool) {
        let focused = self.0.focused_node();
        let fid = focused.map_or(-1, |n| n.index() as i32);
        let vis = focused.is_some_and(|n| self.0.is_focus_visible(n));
        (fid, vis, self.0.last_input_was_keyboard())
    }

    pub(crate) fn set_focus_visible(
        self,
        nid: i32,
        focused: bool,
        visible: bool,
        was_kbd: i32,
    ) -> Option<bool> {
        let explicit_false = was_kbd == -2;
        let wk_opt = (was_kbd >= 0).then_some(was_kbd != 0);
        if nid < 0 && focused {
            if let Some(wk) = wk_opt {
                if wk
                    && let Some(cur) = self.0.focused_node()
                    && !self.0.is_focus_visible(cur)
                {
                    let conn = self.0.is_connected(cur);
                    self.0.set_focus_visible(Some(cur), true, Some(true));
                    return Some(conn);
                }
                self.0.set_last_input_was_keyboard(wk);
            }
            return None;
        }
        let target = if focused && nid >= 0 {
            let id = NodeId::new(nid as u32);
            if !self.0.has_node(id) {
                return None;
            }
            Some(id)
        } else {
            None
        };
        let conn = target.is_none_or(|id| self.0.is_connected(id));
        self.0
            .set_focus_visible_ex(target, visible, wk_opt, explicit_false);
        Some(conn)
    }

    pub(crate) fn set_fullscreen_node(self, nid: i32) -> Option<bool> {
        let target = (nid >= 0).then(|| NodeId::new(nid as u32));
        let conn = target.is_none_or(|id| self.0.is_connected(id));
        self.0.set_fullscreen_node(target);
        Some(conn)
    }

    pub(crate) fn set_media_state_flags(self, nid: i32, bits: u8) -> Option<bool> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        let conn = self.0.is_connected(id);
        self.0.set_media_state_flags(id, bits);
        Some(conn)
    }

    pub(crate) fn set_focused(self, nid: i32, on: bool) -> Option<bool> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        let conn = self.0.is_connected(id);
        if on {
            self.0.set_focused_node(Some(id));
        } else if self.0.focused_node() == Some(id) {
            self.0.set_focused_node(None);
        }
        Some(conn)
    }

    pub(crate) fn set_hover(self, nid: i32, on: bool) -> Option<bool> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        let conn = self.0.is_connected(id);
        if on {
            self.0.set_hovered_node(Some(id));
        } else if self.0.hovered_node() == Some(id) {
            self.0.set_hovered_node(None);
        }
        Some(conn)
    }

    pub(crate) fn set_active_flag(self, nid: i32, on: bool) -> Option<bool> {
        self.set_active_flag_mode(nid, on, false)
    }

    pub(crate) fn set_active_flag_mode(self, nid: i32, on: bool, self_only: bool) -> Option<bool> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        let conn = self.0.is_connected(id);
        if on {
            self.0.set_active_node_mode(Some(id), self_only);
        } else if self.0.active_node() == Some(id) || self.0.active_control() == Some(id) {
            self.0.set_active_node(None);
        }
        Some(conn)
    }

    pub(crate) fn set_active_node(self, nid: i32) -> Option<bool> {
        let target = if nid >= 0 {
            let id = NodeId::new(nid as u32);
            if !self.0.has_node(id) {
                return None;
            }
            Some(id)
        } else {
            None
        };
        let conn = target.is_none_or(|id| self.0.is_connected(id));
        self.0.set_active_node(target);
        Some(conn)
    }

    pub(crate) fn set_active_control(self, nid: i32) -> Option<bool> {
        let target = if nid >= 0 {
            let id = NodeId::new(nid as u32);
            if !self.0.has_node(id) {
                return None;
            }
            Some(id)
        } else {
            None
        };
        let conn = target.is_none_or(|id| self.0.is_connected(id));
        self.0.set_active_control(target);
        Some(conn)
    }

    pub(crate) fn set_hovered_node(self, nid: i32) -> Option<bool> {
        let target = if nid >= 0 {
            let id = NodeId::new(nid as u32);
            if !self.0.has_node(id) {
                return None;
            }
            Some(id)
        } else {
            None
        };
        let conn = target.is_none_or(|id| self.0.is_connected(id));
        self.0.set_hovered_node(target);
        Some(conn)
    }

    pub(crate) fn is_picker_open(self, nid: i32) -> bool {
        nid >= 0 && self.0.is_picker_open(NodeId::new(nid as u32))
    }

    pub(crate) fn set_open_picker(self, nid: i32) -> Option<bool> {
        let target = if nid >= 0 {
            let id = NodeId::new(nid as u32);
            if !self.0.has_node(id) {
                return None;
            }
            Some(id)
        } else {
            None
        };
        let conn = target.is_none_or(|id| self.0.is_connected(id));
        self.0.set_open_picker(target);
        Some(conn)
    }

    pub(crate) fn set_user_interacted(self, nid: i32, interacted: bool) -> Option<bool> {
        if nid < 0 {
            return None;
        }
        let id = NodeId::new(nid as u32);
        if interacted && !self.0.has_node(id) {
            return None;
        }
        let conn = self.0.is_connected(id);
        self.0.set_user_interacted(id, interacted);
        Some(conn)
    }

    pub(crate) fn set_css_target(self, fragment: &str) -> Option<bool> {
        self.0.set_css_target(fragment);
        Some(true)
    }

    pub(crate) fn set_selection(self, nid: i32, start: usize, end: usize) {
        if nid >= 0 {
            self.0
                .set_selection(Some((NodeId::new(nid as u32), start, end)));
        }
    }

    pub(crate) fn shadow_attach(self, host_nid: u32, mode: &str) -> i32 {
        let mode = match mode {
            "open" => ShadowRootMode::Open,
            "closed" => ShadowRootMode::Closed,
            _ => return -1,
        };
        match self.0.attach_shadow_root(NodeId::new(host_nid), mode) {
            Ok(root) => root.raw() as i32,
            Err(AttachShadowError::HostAlreadyHasShadowRoot) => -2,
            Err(_) => -1,
        }
    }

    pub(crate) fn set_shadow_flags(
        self,
        nid: u32,
        delegates_focus: bool,
        clonable: bool,
        serializable: bool,
        manual_slots: bool,
    ) {
        self.0.set_shadow_root_flags(
            NodeId::new(nid),
            ShadowRootFlags {
                delegates_focus,
                clonable,
                serializable,
                manual_slots,
            },
        );
    }

    pub(crate) fn shadow_hosts(self) -> Vec<(u32, u32, bool)> {
        let mut hosts: Vec<(u32, u32, bool)> = self
            .0
            .shadow_hosts()
            .into_iter()
            .map(|(host, root, mode)| {
                (
                    host.raw(),
                    root.raw(),
                    matches!(mode, ShadowRootMode::Closed),
                )
            })
            .collect();
        hosts.sort();
        hosts
    }

    #[inline]
    pub(crate) fn assigned_slot(self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        self.0
            .assigned_slot(NodeId::new(nid as u32))
            .map_or(-1, |id| id.raw() as i32)
    }

    #[inline]
    pub(crate) fn assigned_slot_open(self, nid: i32) -> i32 {
        if nid < 0 {
            return -1;
        }
        self.0
            .assigned_slot_open(NodeId::new(nid as u32))
            .map_or(-1, |id| id.raw() as i32)
    }

    pub(crate) fn assigned_nodes(self, nid: i32) -> Option<Vec<i32>> {
        if nid < 0 {
            return None;
        }
        self.0
            .assigned_nodes(NodeId::new(nid as u32))
            .map(|ids| ids.into_iter().map(|n| n.raw() as i32).collect())
    }

    pub(crate) fn assign_manual_slot(self, slot_nid: u32, nodes: &[u32]) -> Vec<u32> {
        let ids: Vec<NodeId> = nodes.iter().copied().map(NodeId::new).collect();
        self.0
            .assign_manual_slot(NodeId::new(slot_nid), &ids)
            .into_iter()
            .map(|id| id.raw())
            .collect()
    }

    pub(crate) fn shadow_including_elements(self, root_nid: i32, filter: &str) -> Vec<i32> {
        enum FilterKind<'f> {
            All,
            Custom,
            Exact(&'f str),
        }
        let kind = if filter.is_empty() {
            FilterKind::All
        } else if filter == "*" {
            FilterKind::Custom
        } else {
            FilterKind::Exact(filter)
        };
        let view = self.0.read_view();
        let root = if root_nid < 0 {
            view.document()
        } else {
            NodeId::new(root_nid as u32)
        };
        let has_shadow = view.has_shadow_roots();
        let cap = view.node_slot_count().saturating_add(1);
        let mut out = Vec::new();
        let mut stack = Vec::with_capacity(32);
        stack.push(root);
        let mut steps = 0usize;
        while let Some(nid) = stack.pop() {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(node) = view.get(nid) else {
                continue;
            };
            if let NodeData::Element { name, .. } = &node.data {
                let matched = match kind {
                    FilterKind::All => true,
                    FilterKind::Custom => {
                        name.local.as_str().contains('-')
                            && name.ns == diting_dom::diting_html5ever::ns!(html)
                    }
                    FilterKind::Exact(target) => {
                        name.local.as_str() == target
                            && name.ns == diting_dom::diting_html5ever::ns!(html)
                    }
                };
                if matched {
                    out.push(nid.raw() as i32);
                }
            }
            // Push light children from last_child backwards via prev_sibling so
            // they pop in document order, then push shadow_root last so it pops
            // before light children (matching shadow-including tree order).
            let mut ch = node.last_child;
            let mut csteps = 0usize;
            while let Some(cid) = ch {
                csteps += 1;
                if csteps > cap || cid == nid {
                    break;
                }
                stack.push(cid);
                ch = view.get(cid).and_then(|c| c.prev_sibling);
            }
            if has_shadow && let Some(shadow_root) = view.shadow_root(nid) {
                stack.push(shadow_root);
            }
        }
        out
    }

    pub(crate) fn ce_state_add(self, nid: i32, state: String) {
        if nid >= 0 {
            self.0.add_custom_state(NodeId::new(nid as u32), state);
        }
    }

    pub(crate) fn ce_state_del(self, nid: i32, state: &str) {
        if nid >= 0 {
            self.0.delete_custom_state(NodeId::new(nid as u32), state);
        }
    }

    pub(crate) fn ce_state_clear(self, nid: i32) {
        if nid >= 0 {
            self.0.clear_custom_states(NodeId::new(nid as u32));
        }
    }

    pub(crate) fn ce_face_mark(self, nid: i32, on: bool) {
        if nid >= 0 {
            self.0.set_form_associated(NodeId::new(nid as u32), on);
        }
    }

    pub(crate) fn ce_validity_mark(self, nid: i32, invalid: bool) {
        if nid >= 0 {
            self.0.set_custom_invalid(NodeId::new(nid as u32), invalid);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_dom::DomTree;
    use diting_dom::diting_html5ever::{LocalName, QualName, ns};

    fn mk_el(dom: &DomTree, html_ns: bool, tag: &str) -> NodeId {
        let ns_atom = if html_ns { ns!(html) } else { ns!(svg) };
        dom.new_node(NodeData::Element {
            name: QualName::new(None, ns_atom, LocalName::from(tag)),
            attrs: Vec::new(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        })
    }

    #[test]
    fn shadow_including_elements_preserves_order_and_namespace_filters() {
        let dom = DomTree::new();
        let doc = dom.document();
        let host = mk_el(&dom, true, "my-host");
        let light_a = mk_el(&dom, true, "div");
        let light_b = mk_el(&dom, true, "my-leaf");
        let svg_custom = mk_el(&dom, false, "svg-custom");
        dom.append_child(doc, host);
        dom.append_child(host, light_a);
        dom.append_child(host, light_b);
        dom.append_child(host, svg_custom);

        let sr = dom
            .attach_shadow_root(host, ShadowRootMode::Open)
            .expect("attach_shadow_root");
        let shadow_div = mk_el(&dom, true, "div");
        let shadow_ce = mk_el(&dom, true, "x-inner");
        dom.append_child(sr, shadow_div);
        dom.append_child(sr, shadow_ce);

        let dd = DirectDom(&dom);
        // Shadow-including tree order: host -> shadow tree -> light children.
        assert_eq!(
            dd.shadow_including_elements(host.raw() as i32, ""),
            vec![
                host.raw() as i32,
                shadow_div.raw() as i32,
                shadow_ce.raw() as i32,
                light_a.raw() as i32,
                light_b.raw() as i32,
                svg_custom.raw() as i32,
            ]
        );
        // Custom-element filter `*`: HTML namespace + hyphenated tag only.
        assert_eq!(
            dd.shadow_including_elements(host.raw() as i32, "*"),
            vec![
                host.raw() as i32,
                shadow_ce.raw() as i32,
                light_b.raw() as i32
            ]
        );
        // Exact tag filter: HTML namespace `div` in shadow-including order.
        assert_eq!(
            dd.shadow_including_elements(host.raw() as i32, "div"),
            vec![shadow_div.raw() as i32, light_a.raw() as i32]
        );
        // Ancestor lookup via single DomReadView.
        assert_eq!(
            dd.ancestor_local_name(light_a.raw() as i32, "my-host"),
            host.raw() as i32
        );
        assert_eq!(dd.ancestor_local_name(light_a.raw() as i32, "section"), -1);
    }
}
