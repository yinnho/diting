//! Parsed fragments and template documents.
//!
//! `fragment_root` is the node whose children are the fragment as written.
//! `template_contents` is the separate document behind a `<template>`.

use super::{DomTree, NodeData, NodeId};

impl DomTree {
    /// The node whose children are a parsed fragment's top-level nodes: the
    /// synthetic root `<html>` element html5ever wraps a fragment in, or the
    /// document if there is none. Importing this node's children reproduces the
    /// fragment as written.
    ///
    /// This must NOT descend into a synthesized `<body>`. A `<body>` child of
    /// the root only appears when the fragment is parsed in the `<html>`
    /// context (documentElement.innerHTML), where html5ever's "before head"
    /// mode synthesizes both `<head>` and `<body>`; returning the body there
    /// dropped the head siblings. Every other element context leaves the
    /// parsed content directly under the root, so it is unaffected.
    pub fn fragment_root(&self) -> NodeId {
        let doc = self.document();
        for child in self.children(doc) {
            if let Some(n) = self.get_node(child)
                && n.as_element()
                    .map(|name| name.local.as_str() == "html")
                    .unwrap_or(false)
            {
                return child;
            }
        }
        doc
    }

    /// Bind `contents_id` as the `template_contents` DocumentFragment of
    /// `host_id` and record the reverse host edge for cycle detection.
    pub(crate) fn set_template_contents(&self, host_id: NodeId, contents_id: NodeId) -> bool {
        let mut inner = self.inner.borrow_mut();
        let mut prev_contents = None;
        let bound = if let Some(Some(node)) = inner.nodes.get_mut(host_id.index()) {
            if let NodeData::Element {
                template_contents, ..
            } = &mut node.data
            {
                prev_contents = template_contents.replace(contents_id);
                true
            } else {
                false
            }
        } else {
            false
        };
        if bound {
            if let Some(old) = prev_contents
                && old != contents_id
                && inner.template_hosts_by_contents.get(&old) == Some(&host_id)
            {
                inner.template_hosts_by_contents.remove(&old);
            }
            inner
                .template_hosts_by_contents
                .insert(contents_id, host_id);
        }
        bound
    }

    /// Return the template contents document for a `<template>` element,
    /// allocating one on demand for created templates — `.content` must be
    /// usable whether or not the parser pre-created it.
    ///
    /// Returns `None` for a non-element node.
    pub fn template_contents(&self, node_id: NodeId) -> Option<NodeId> {
        {
            let inner = self.inner.borrow();
            let node = inner.nodes.get(node_id.index())?.as_ref()?;
            match &node.data {
                NodeData::Element {
                    template_contents, ..
                } => {
                    if let Some(existing) = *template_contents {
                        return Some(existing);
                    }
                }
                _ => return None,
            }
        }

        // Borrow released above: `new_node` takes its own mutable borrow.
        // Matches what the tree sink allocates for a parsed template.
        let contents = self.new_node(NodeData::DocumentFragment);
        self.set_template_contents(node_id, contents)
            .then_some(contents)
    }

    /// Return the existing `template_contents` DocumentFragment of `node_id`
    /// without allocating one on demand.
    #[inline]
    pub fn template_contents_existing(&self, node_id: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        let node = inner.nodes.get(node_id.index())?.as_ref()?;
        match &node.data {
            NodeData::Element {
                template_contents, ..
            } => *template_contents,
            _ => None,
        }
    }

    /// Return the `<template>` host element owning `contents_id`, if any.
    #[inline]
    pub fn template_host(&self, contents_id: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        inner.template_hosts_by_contents.get(&contents_id).copied()
    }

    /// Detach `template_contents` ownership from `host_id` (used when
    /// Declarative Shadow DOM transfers ownership of `contents` to a shadow
    /// host before removing the `<template>` element).
    pub(crate) fn take_template_contents_ownership(&self, host_id: NodeId) -> Option<NodeId> {
        let mut inner = self.inner.borrow_mut();
        let taken = inner
            .nodes
            .get_mut(host_id.index())
            .and_then(|n| n.as_mut())
            .and_then(|node| match &mut node.data {
                NodeData::Element {
                    template_contents, ..
                } => template_contents.take(),
                _ => None,
            });
        if let Some(cid) = taken
            && inner.template_hosts_by_contents.get(&cid) == Some(&host_id)
        {
            inner.template_hosts_by_contents.remove(&cid);
        }
        taken
    }
}
