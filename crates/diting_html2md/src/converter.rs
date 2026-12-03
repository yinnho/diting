use crate::{machine, Dom, Options};

/// Configurable HTML/DOM-to-Markdown converter.
#[derive(Clone, Debug, Default)]
pub struct Converter {
    options: Options,
}

impl Converter {
    pub fn new(options: Options) -> Self {
        Self { options }
    }

    pub fn convert<D: Dom + ?Sized>(&self, dom: &D, root: D::NodeId) -> String {
        crate::table::merge_split_header_tables(machine::convert(dom, root, &self.options))
    }
}

/// Convert `root` and its descendants to Markdown using default [`Options`].
pub fn convert<D: Dom + ?Sized>(dom: &D, root: D::NodeId) -> String {
    Converter::default().convert(dom, root)
}
