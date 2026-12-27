//! Convert an existing DOM to Markdown without parsing HTML or modifying nodes.
//!
//! Implement [`Dom`] for your tree, then pass a borrowed tree and a root node to
//! [`convert`]. Traversal and formatting use explicit stacks, including code,
//! lists, quotes, and tables; DOM depth never becomes Rust call-stack depth.

use crate::{Dom, Options, machine};

/// A reusable converter. All per-document state lives inside [`Self::convert`].
#[derive(Clone, Debug, Default)]
pub struct Converter {
    options: Options,
}

impl Converter {
    pub fn new(options: Options) -> Self {
        Self { options }
    }

    /// Convert a subtree, borrowing the DOM for this call only.
    pub fn convert<D: Dom + ?Sized>(&self, dom: &D, root: D::NodeId) -> String {
        self.convert_with_mode(dom, root, false)
    }

    /// Convert a subtree in main-content reader mode (clean semantic tables).
    pub(crate) fn convert_reader<D: Dom + ?Sized>(&self, dom: &D, root: D::NodeId) -> String {
        self.convert_with_mode(dom, root, true)
    }

    fn convert_with_mode<D: Dom + ?Sized>(
        &self,
        dom: &D,
        root: D::NodeId,
        reader_tables: bool,
    ) -> String {
        let mut markdown = machine::convert_with_mode(dom, root, &self.options, reader_tables);
        if self.options.hoist_fences {
            markdown = crate::fences::hoist(&markdown);
        }
        if self.options.reference_links {
            markdown = crate::citations::fold_reference_links(&markdown).markdown;
        }
        markdown
    }
}

/// Convert a subtree using the default options.
pub fn convert<D: Dom + ?Sized>(dom: &D, root: D::NodeId) -> String {
    Converter::default().convert(dom, root)
}
