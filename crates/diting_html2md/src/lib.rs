//! Read-only DOM to Markdown conversion with an iterative state machine.

mod anchors;
mod boilerplate;
mod content;
mod converter;
mod dom;
mod fences;
mod form;
mod html_fallback;
mod machine;
mod math;
mod mathml;
mod media;
mod options;
mod output;
mod structure;
mod table;
mod visibility;
mod writer;

pub use boilerplate::{convert_main_content, prune_boilerplate, Pruned};
pub use converter::{convert, Converter};
pub use dom::{Dom, NodeKind};
pub use media::{parse_srcset, resource_url_attributes, SrcsetCandidate};
pub use options::Options;

#[cfg(test)]
mod copy_tests;
