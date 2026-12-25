//! Read-only DOM to Markdown conversion with an iterative state machine.

mod anchors;
mod boilerplate;
mod chunks;
mod citations;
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

pub use boilerplate::{
    convert_main_content, full_markdown_len_upper_bound, has_main_landmark, prune_boilerplate,
    should_keep_pruned, Pruned,
};
pub use chunks::{chunk_markdown, MarkdownChunk, DEFAULT_CHUNK_MAX_CHARS};
pub use citations::{fold_reference_links, CitedMarkdown, LinkReference};
pub use converter::{convert, Converter};
pub use dom::{Dom, NodeKind};
pub use media::{parse_srcset, resource_url_attributes, SrcsetCandidate};
pub use options::Options;

#[cfg(test)]
mod copy_tests;
