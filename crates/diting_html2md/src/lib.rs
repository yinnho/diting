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
mod main_content;
mod main_content_prune;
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
    Pruned, convert_main_content, full_markdown_len_upper_bound, has_main_landmark,
    prune_boilerplate, should_keep_pruned,
};
pub use chunks::{DEFAULT_CHUNK_MAX_CHARS, MarkdownChunk, chunk_cited_markdown, chunk_markdown};
pub use citations::{CitedMarkdown, LinkReference, fold_reference_links, format_reference_line};
pub use converter::{Converter, convert};
pub use dom::{Dom, NodeKind};
pub use media::{SrcsetCandidate, parse_srcset, resource_url_attributes};
pub use options::Options;

#[cfg(test)]
mod copy_tests;
